//! Source guard banning non-test production `std::env::set_var` and
//! `std::env::remove_var` calls (including aliased imports) across `crates/`.
//!
//! Production code must mutate runtime overrides via `hermes_core::runtime_env`
//! instead of mutating the OS process environment in a multithreaded process.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

const THIS_FILE: &str = "crates/hermes-source-parity-tests/tests/runtime_env_source_guard.rs";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn is_test_only_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("/tests/")
        || lower.ends_with("_tests.rs")
        || lower.ends_with("/tests.rs")
        || lower.ends_with("_coverage_gen.rs")
        || lower.contains("test_helpers")
        || lower.contains("test_env")
        || lower.ends_with("tests_core.rs")
        || lower.ends_with("command_contracts.rs")
}

fn production_rust_files(root: &Path) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "crates",
        ])
        .output()
        .expect("run git ls-files");
    assert!(output.status.success(), "git ls-files failed: {output:?}");
    String::from_utf8(output.stdout)
        .expect("git paths are UTF-8")
        .split('\0')
        .filter(|path| {
            !path.is_empty()
                && path.ends_with(".rs")
                && *path != THIS_FILE
                && !is_test_only_path(path)
        })
        .map(str::to_owned)
        .collect()
}

#[derive(Default)]
struct ScanState {
    in_line_comment: bool,
    block_comment_depth: u32,
    raw_string_hashes: Option<usize>,
    in_string: bool,
    skip_pending: bool,
    brace_depth: u32,
}

impl ScanState {
    fn in_non_code(&self) -> bool {
        self.in_line_comment
            || self.block_comment_depth > 0
            || self.raw_string_hashes.is_some()
            || self.in_string
    }

    fn is_skipping(&self) -> bool {
        self.skip_pending || self.brace_depth > 0
    }
}

fn try_start_raw_string(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
    if !prev_ok || i + 1 >= bytes.len() {
        return None;
    }
    let r_pos = if bytes[i] == b'r' {
        i
    } else if (bytes[i] == b'b' || bytes[i] == b'c') && bytes[i + 1] == b'r' {
        i + 1
    } else {
        return None;
    };
    let mut hashes = 0usize;
    let mut j = r_pos + 1;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    (j < bytes.len() && bytes[j] == b'"').then_some((hashes, j + 1))
}

fn char_literal_len(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes[i] != b'\'' {
        return None;
    }
    if i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
        return Some(4);
    }
    if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
        return Some(3);
    }
    None
}

fn push_bytes(out: &mut Vec<u8>, slice: &[u8], blank: bool) {
    for &b in slice {
        out.push(if blank && b != b'\n' { b' ' } else { b });
    }
}

fn step_non_code(bytes: &[u8], i: &mut usize, st: &mut ScanState, out: &mut Vec<u8>) -> bool {
    if st.in_line_comment {
        let b = bytes[*i];
        if b == b'\n' {
            st.in_line_comment = false;
        }
        out.push(if b == b'\n' { b'\n' } else { b' ' });
        *i += 1;
        return true;
    }
    if let Some(hashes) = st.raw_string_hashes {
        if bytes[*i] == b'"'
            && *i + hashes < bytes.len()
            && bytes[*i + 1..=*i + hashes].iter().all(|&b| b == b'#')
        {
            push_bytes(out, &bytes[*i..=*i + hashes], true);
            st.raw_string_hashes = None;
            *i += 1 + hashes;
        } else {
            push_bytes(out, &bytes[*i..=*i], true);
            *i += 1;
        }
        return true;
    }
    if st.in_string {
        let len = if bytes[*i] == b'\\' && *i + 1 < bytes.len() {
            2
        } else {
            if bytes[*i] == b'"' {
                st.in_string = false;
            }
            1
        };
        push_bytes(out, &bytes[*i..*i + len], true);
        *i += len;
        return true;
    }
    if st.block_comment_depth > 0 {
        let len = if *i + 1 < bytes.len() && bytes[*i] == b'/' && bytes[*i + 1] == b'*' {
            st.block_comment_depth += 1;
            2
        } else if *i + 1 < bytes.len() && bytes[*i] == b'*' && bytes[*i + 1] == b'/' {
            st.block_comment_depth -= 1;
            2
        } else {
            1
        };
        push_bytes(out, &bytes[*i..*i + len], true);
        *i += len;
        return true;
    }
    false
}

fn enter_literal_or_comment(
    bytes: &[u8],
    i: &mut usize,
    st: &mut ScanState,
    out: &mut Vec<u8>,
) -> bool {
    if *i + 1 < bytes.len() && bytes[*i] == b'/' && bytes[*i + 1] == b'/' {
        st.in_line_comment = true;
        push_bytes(out, &bytes[*i..*i + 2], true);
        *i += 2;
        return true;
    }
    if *i + 1 < bytes.len() && bytes[*i] == b'/' && bytes[*i + 1] == b'*' {
        st.block_comment_depth = 1;
        push_bytes(out, &bytes[*i..*i + 2], true);
        *i += 2;
        return true;
    }
    if let Some((hashes, next)) = try_start_raw_string(bytes, *i) {
        st.raw_string_hashes = Some(hashes);
        push_bytes(out, &bytes[*i..next], true);
        *i = next;
        return true;
    }
    if bytes[*i] == b'"' {
        st.in_string = true;
        push_bytes(out, &bytes[*i..=*i], true);
        *i += 1;
        return true;
    }
    if let Some(len) = char_literal_len(bytes, *i) {
        push_bytes(out, &bytes[*i..*i + len], true);
        *i += len;
        return true;
    }
    false
}

/// Blanks out `#[cfg(test)]` items/blocks byte-by-byte with `' '` while
/// preserving `\n` (exact line numbers) and any production code on the same
/// line after a test block's closing `}`.
fn strip_cfg_test_blocks(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut st = ScanState::default();
    let mut i = 0;

    while i < bytes.len() {
        if st.in_non_code() && step_non_code(bytes, &mut i, &mut st, &mut out) {
            continue;
        }
        if enter_literal_or_comment(bytes, &mut i, &mut st, &mut out) {
            continue;
        }
        if !st.is_skipping() && bytes[i..].starts_with(b"#[cfg(test)]") {
            st.skip_pending = true;
            push_bytes(&mut out, &bytes[i..i + 12], true);
            i += 12;
            continue;
        }
        let b = bytes[i];
        let blank_this = st.is_skipping();
        if st.skip_pending {
            if b == b'{' {
                st.skip_pending = false;
                st.brace_depth = 1;
            } else if b == b';' {
                st.skip_pending = false;
            }
        } else if st.brace_depth > 0 {
            if b == b'{' {
                st.brace_depth += 1;
            } else if b == b'}' {
                st.brace_depth -= 1;
            }
        }
        out.push(if blank_this && b != b'\n' { b' ' } else { b });
        i += 1;
    }
    String::from_utf8(out).expect("valid UTF-8")
}

fn mutation_pattern() -> Regex {
    Regex::new(
        r"(?s)(?:\b[A-Za-z_][A-Za-z0-9_]*\s*::\s*(?:set_var|remove_var)\s*\(|\buse\s+[^;]*\benv\s*::[^;]*\b(?:set_var|remove_var)\b)",
    )
    .unwrap()
}

fn find_mutations_in_source(path: &str, text: &str, pattern: &Regex) -> Vec<String> {
    let stripped = strip_cfg_test_blocks(text);
    let mut found = Vec::new();
    for m in pattern.find_iter(&stripped) {
        let line_no = stripped[..m.start()]
            .bytes()
            .filter(|&b| b == b'\n')
            .count()
            + 1;
        let line = stripped.lines().nth(line_no - 1).unwrap_or("").trim();
        if line.starts_with("//") {
            continue;
        }
        let snippet = m.as_str().split_whitespace().collect::<Vec<_>>().join(" ");
        found.push(format!("{path}:{line_no}: {snippet} :: {line}"));
    }
    found
}

fn find_production_env_mutations(root: &Path, files: &[String]) -> Vec<String> {
    let pattern = mutation_pattern();
    let mut found = Vec::new();
    for path in files {
        let bytes = match fs::read(root.join(path)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => panic!("could not read {path}: {error}"),
        };
        let text = String::from_utf8_lossy(&bytes);
        found.extend(find_mutations_in_source(path, &text, &pattern));
    }
    found
}

#[test]
fn production_rust_uses_no_process_env_mutation() {
    let root = repo_root();
    let files = production_rust_files(&root);
    let found = find_production_env_mutations(&root, &files);
    assert!(
        found.is_empty(),
        "Production std::env::set_var/remove_var detected (use hermes_core::runtime_env instead):\n{}",
        found.join("\n")
    );
}

#[test]
fn guard_catches_same_line_trailing_code_comment_semicolons_and_aliases() {
    let pattern = mutation_pattern();
    let sample = r##"
#[cfg(test)]
// comment with ; must not clear skip_pending
mod tests {
    const OPEN: &str = "{";
    const RAW: &str = r#"
        { multiline raw brace
    "#;
    const CH: char = '{';
    fn allowed_in_test() {
        std::env::set_var("ALLOWED_IN_TEST", OPEN);
    }
} fn same_line_after() { std::env::set_var("SAME_LINE_PROD", "1"); }

use std::env as process_env;
use std::env::{
    set_var as sv,
};
pub fn aliased_prod() {
    let _in_string = "std::env::set_var(\"NOT_CODE\", \"1\")";
    let _in_byte_raw = br#"std::env::set_var("IN_BYTE_RAW", "1")"#;
    // std::env::set_var("IN_COMMENT", "1");
    /* std::env::remove_var("IN_BLOCK_COMMENT"); */
    process_env::set_var("ALIASED_PROD", "1");
    sv("IMPORTED_ALIAS", "1");
}
"##;
    let hits = find_mutations_in_source("sample.rs", sample, &pattern);
    assert_eq!(hits.len(), 3, "expected 3 hits: {hits:?}");
    assert!(hits.iter().any(|h| h.contains("same_line_after")));
    assert!(hits.iter().any(|h| h.contains("use std::env::{ set_var")));
    assert!(hits.iter().any(|h| h.contains("process_env::set_var")));
}
