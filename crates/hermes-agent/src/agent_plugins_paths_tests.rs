//! Paths a package names: drive prefixes, names the fingerprint leaves out,
//! and server names with surrounding space.

use super::*;

#[test]
fn a_part_with_a_drive_or_colon_never_leaves_the_root_on_any_platform() {
    let root = Path::new("/r");
    let escape = "path escapes its resolved root";
    for relative in ["x/C:Windows/System32", "C:x", "x/c:", "a:b", "x/..\\C:y"] {
        assert_eq!(scoped(root, relative).unwrap_err(), escape, "{relative}");
    }
    assert_eq!(scoped(root, "x/y").unwrap(), root.join("x").join("y"));
    assert_eq!(note(stdio("./x/C:Windows/cmd.exe")), escape);
    assert_eq!(cwd_of(json!("./x/C:Windows")).unwrap_err(), escape);
    assert_eq!(cwd_of(json!("${PLUGIN_DATA}/D:x")).unwrap_err(), escape);
}

#[test]
fn commands_and_working_folders_the_fingerprint_leaves_out_are_refused() {
    let hidden = "path names a file the plugin's fingerprint does not cover";
    for command in [
        "./.git/hooks/run",
        "./.GIT/x",
        "./.Git",
        "./.disabled",
        "./bin/.DS_Store",
        "./thumbs.db",
        "./sub/Desktop.ini",
        "./x/../.git/y",
    ] {
        assert_eq!(note(stdio(command)), hidden, "{command}");
    }
    for cwd in ["./.git", "${PLUGIN_ROOT}/.git/hooks", "./.disabled"] {
        assert_eq!(cwd_of(json!(cwd)).unwrap_err(), hidden, "{cwd}");
    }
    // Only the top `.disabled` file and git's own top folder are left out.
    let (package, _f) = package(
        manifest(json!({})),
        json!({
            "a": stdio("./.disabled/run"),
            "b": stdio("./sub/.git/run"),
            "c": stdio("./.github/run"),
        }),
    );
    assert_eq!(package.servers.len(), 3, "{:?}", package.diagnostics);
    // The data folder is not fingerprinted, so its names are not refused.
    assert!(cwd_of(json!("${PLUGIN_DATA}/.git")).is_ok());
}

#[test]
fn server_names_are_trimmed_and_a_blank_one_is_refused() {
    let (package, _f) = package(
        manifest(json!({})),
        json!({" spaced ": stdio("node"), " ": stdio("node")}),
    );
    let names: Vec<&str> = package.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["spaced"]);
    assert_eq!(
        package.diagnostics,
        vec![Diagnostic {
            scope: "mcp: ".into(),
            message: "invalid server entry".into()
        }]
    );
}

#[test]
fn the_fingerprint_is_the_folder_as_it_was_read() {
    let f = fixture(
        manifest(json!({})),
        Some(mcp(json!({"srv": stdio("node")}))),
    );
    let package = load(&f.root, &f.data).unwrap();
    assert_eq!(package.fingerprint, fingerprint(&f.root).unwrap());
    fs::write(f.root.join("extra.txt"), "edited").unwrap();
    assert_ne!(package.fingerprint, fingerprint(&f.root).unwrap());
}
