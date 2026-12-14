//! Source guard banning non-test production `std::env::set_var` and
//! `std::env::remove_var` calls across `crates/`.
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
struct LexState {
    block_comment_depth: u32,
    raw_string_hashes: Option<usize>,
    in_string: bool,
}

fn try_start_raw_string(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
    if !prev_ok || bytes[i] != b'r' || i + 1 >= bytes.len() {
        return None;
    }
    let mut hashes = 0usize;
    let mut j = i + 1;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    (j < bytes.len() && bytes[j] == b'"').then_some((hashes, j + 1))
}

fn skip_char_literal(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes[i] != b'\'' {
        return None;
    }
    if i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
        return Some(i + 4);
    }
    if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
        return Some(i + 3);
    }
    None
}

fn advance_multiline_state(bytes: &[u8], i: &mut usize, lex: &mut LexState) -> bool {
    if let Some(hashes) = lex.raw_string_hashes {
        if bytes[*i] == b'"'
            && *i + hashes < bytes.len()
            && bytes[*i + 1..=*i + hashes].iter().all(|&b| b == b'#')
        {
            lex.raw_string_hashes = None;
            *i += 1 + hashes;
        } else {
            *i += 1;
        }
        return true;
    }
    if lex.in_string {
        if bytes[*i] == b'\\' {
            *i += 2;
        } else if bytes[*i] == b'"' {
            lex.in_string = false;
            *i += 1;
        } else {
            *i += 1;
        }
        return true;
    }
    if lex.block_comment_depth > 0 {
        if *i + 1 < bytes.len() && bytes[*i] == b'/' && bytes[*i + 1] == b'*' {
            lex.block_comment_depth += 1;
            *i += 2;
        } else if *i + 1 < bytes.len() && bytes[*i] == b'*' && bytes[*i + 1] == b'/' {
            lex.block_comment_depth -= 1;
            *i += 2;
        } else {
            *i += 1;
        }
        return true;
    }
    false
}

/// Counts `{` / `}` braces on a single Rust source line while skipping
/// line comments, block comments, string literals, multi-line raw strings, and char literals.
fn count_code_braces(line: &str, lex: &mut LexState) -> (i32, i32) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut opens = 0i32;
    let mut closes = 0i32;

    while i < bytes.len() {
        if advance_multiline_state(bytes, &mut i, lex) {
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            lex.block_comment_depth += 1;
            i += 2;
            continue;
        }
        if let Some((hashes, next)) = try_start_raw_string(bytes, i) {
            lex.raw_string_hashes = Some(hashes);
            i = next;
            continue;
        }
        if bytes[i] == b'"' {
            lex.in_string = true;
            i += 1;
            continue;
        }
        if let Some(next) = skip_char_literal(bytes, i) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'{' => opens += 1,
            b'}' => closes += 1,
            _ => {}
        }
        i += 1;
    }
    (opens, closes)
}

/// Scans `text` for production `env::set_var` / `env::remove_var` calls,
/// skipping only `#[cfg(test)]` items/blocks (string/comment/brace-depth aware)
/// so production code after an inline `#[cfg(test)] mod tests { ... }` is still checked.
fn find_mutations_in_source(path: &str, text: &str, pattern: &Regex) -> Vec<String> {
    let mut found = Vec::new();
    let mut in_cfg_test = false;
    let mut waiting_for_item = false;
    let mut brace_depth: i32 = 0;
    let mut lex = LexState::default();

    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        let (opens, closes) = count_code_braces(line, &mut lex);
        if !in_cfg_test && !waiting_for_item && trimmed.starts_with("#[cfg(test)]") {
            waiting_for_item = true;
            continue;
        }
        if waiting_for_item {
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            if opens > 0 {
                brace_depth = opens - closes;
                waiting_for_item = false;
                in_cfg_test = brace_depth > 0;
            } else if trimmed.ends_with(';') {
                waiting_for_item = false;
            }
            continue;
        }
        if in_cfg_test {
            brace_depth += opens - closes;
            if brace_depth <= 0 {
                in_cfg_test = false;
                brace_depth = 0;
            }
            continue;
        }
        if trimmed.starts_with("//") {
            continue;
        }
        if pattern.is_match(trimmed) {
            found.push(format!("{path}:{}: {trimmed}", index + 1));
        }
    }
    found
}

fn find_production_env_mutations(root: &Path, files: &[String]) -> Vec<String> {
    let pattern = Regex::new(r"\b(?:std::)?env::(?:set_var|remove_var)\s*\(").unwrap();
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
fn guard_catches_production_mutation_after_inline_cfg_test_with_brace_literals() {
    let pattern = Regex::new(r"\b(?:std::)?env::(?:set_var|remove_var)\s*\(").unwrap();
    let sample = r##"
#[cfg(test)]
mod tests {
    const OPEN: &str = "{";
    const RAW: &str = r#"
        { multiline raw brace
    "#;
    const CH: char = '{';
    // comment with {
    /* block { comment */
    #[test]
    fn allowed_in_test() {
        std::env::set_var("ALLOWED_IN_TEST", OPEN);
    }
}

pub fn production_after_tests() {
    std::env::set_var("FORBIDDEN_IN_PROD", "1");
}
"##;
    let hits = find_mutations_in_source("sample.rs", sample, &pattern);
    assert_eq!(hits.len(), 1, "expected exactly 1 hit: {hits:?}");
    assert!(hits[0].contains("FORBIDDEN_IN_PROD"));
}
