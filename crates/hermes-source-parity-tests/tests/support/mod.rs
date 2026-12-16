use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use syn::ext::IdentExt;
use syn::{Expr, Item, Lit, LitStr, Meta};

pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn canonical_rust_source_path(file: &str) -> &str {
    match file {
        "crates/hermes-cli/src/commands.rs" => "crates/hermes-cli/src/commands/mod.rs",
        _ => file,
    }
}

/// Resolve each manifest source once, even when many cases cite the same suite.
#[derive(Default)]
pub struct RustTests(BTreeMap<String, BTreeSet<String>>);

impl RustTests {
    pub fn contains(&mut self, file: &str, name: &str) -> bool {
        self.0
            .entry(canonical_rust_source_path(file).to_owned())
            .or_insert_with_key(|file| {
                let path = repo_root().join(file);
                let parent = path.parent().expect("source directory");
                // The manifests also name two include! fragments directly.
                // Their inline modules start beside the fragment.
                let included = matches!(
                    file.as_str(),
                    "crates/hermes-cli/src/main/tests.rs"
                        | "crates/hermes-cli/src/commands/command_tests.rs"
                );
                let target = parent.ends_with("src/bin")
                    || parent.ends_with("tests")
                        && parent
                            .parent()
                            .is_some_and(|dir| dir.join("Cargo.toml").is_file());
                let directory = if included
                    || target
                    || matches!(
                        path.file_name().and_then(|s| s.to_str()),
                        Some("lib.rs" | "main.rs" | "mod.rs")
                    ) {
                    parent.to_path_buf()
                } else {
                    path.with_extension("")
                };
                let mut tests = SourceTests::default();
                tests.read(&path, &directory);
                tests.names
            })
            .contains(name)
    }
}

#[derive(Default)]
struct SourceTests {
    names: BTreeSet<String>,
    seen: BTreeSet<PathBuf>,
}

impl SourceTests {
    fn read(&mut self, path: &Path, directory: &Path) {
        let path = path
            .canonicalize()
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        if !self.seen.insert(path.clone()) {
            return;
        }
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        let file =
            syn::parse_file(&source).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        let parent = path.parent().expect("source directory");
        self.visit(parent, directory, parent, file.items);
    }

    fn visit(&mut self, parent: &Path, directory: &Path, attribute_dir: &Path, items: Vec<Item>) {
        for item in items {
            match item {
                Item::Fn(function) if function.attrs.iter().any(is_test) => {
                    self.names.insert(function.sig.ident.unraw().to_string());
                }
                Item::Macro(item) if item.mac.path.is_ident("include") => {
                    if let Ok(target) = syn::parse2::<LitStr>(item.mac.tokens) {
                        self.read_literal(&parent.join(target.value()));
                    }
                }
                Item::Mod(module) => {
                    let name = module.ident.unraw().to_string();
                    let explicit = module.attrs.iter().find_map(module_path);
                    let child = match &explicit {
                        Some(target) => attribute_dir.join(target),
                        None => directory.join(name),
                    };
                    if let Some((_, items)) = module.content {
                        // include! remains relative to the file, mod follows the inline directory.
                        self.visit(parent, &child, &child, items);
                    } else if explicit.is_some() {
                        self.read_literal(&child);
                    } else {
                        let source = child.with_extension("rs");
                        if source.is_file() {
                            self.read(&source, &child);
                        } else {
                            self.read(&child.join("mod.rs"), &child);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn read_literal(&mut self, file: &Path) {
        self.read(file, file.parent().expect("literal source directory"));
    }
}

fn is_test(attribute: &syn::Attribute) -> bool {
    let path = attribute.path();
    path.is_ident("test")
        || (path.segments.len() == 2
            && path.segments[0].ident == "tokio"
            && path.segments[1].ident == "test")
}

fn module_path(attribute: &syn::Attribute) -> Option<String> {
    let Meta::NameValue(value) = &attribute.meta else {
        return None;
    };
    let Expr::Lit(expr) = &value.value else {
        return None;
    };
    match &expr.lit {
        Lit::Str(path) if value.path.is_ident("path") => Some(path.value()),
        _ => None,
    }
}
