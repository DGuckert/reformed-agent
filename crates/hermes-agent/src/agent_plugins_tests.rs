use super::*;
use serde_json::json;
use std::fs;
use tempfile::TempDir;

#[path = "agent_plugins_paths_tests.rs"]
mod paths;

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    data: PathBuf,
}

fn fixture(manifest: Value, mcp: Option<Value>) -> Fixture {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("demo");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("plugin.json"), manifest.to_string()).unwrap();
    if let Some(mcp) = mcp {
        fs::write(root.join("mcp.json"), mcp.to_string()).unwrap();
    }
    let data = tmp.path().join("data");
    Fixture {
        _tmp: tmp,
        root,
        data,
    }
}

fn manifest(extra: Value) -> Value {
    let mut base = json!({"$schema": PLUGIN_SCHEMA_V1, "name": "demo"});
    for (key, value) in extra.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

fn mcp(servers: Value) -> Value {
    json!({"$schema": MCP_SCHEMA_V1, "mcpServers": servers})
}

fn fatal(manifest: Value) -> String {
    let f = fixture(manifest, None);
    load(&f.root, &f.data).unwrap_err()
}

fn package(manifest: Value, servers: Value) -> (Package, Fixture) {
    let f = fixture(manifest, Some(mcp(servers)));
    (load(&f.root, &f.data).unwrap(), f)
}

/// The diagnostics of a package with these `mcp.json` servers.
fn notes(servers: Value) -> Vec<(String, String)> {
    let (package, _f) = package(manifest(json!({})), servers);
    package
        .diagnostics
        .into_iter()
        .map(|d| (d.scope, d.message))
        .collect()
}

fn note(server: Value) -> String {
    let notes = notes(json!({ "srv": server }));
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0].0, "mcp:srv");
    notes[0].1.clone()
}

fn stdio(command: &str) -> Value {
    json!({"type": "stdio", "command": command})
}

fn remote(url: &str) -> Value {
    json!({"type": "streamable-http", "url": url})
}

#[test]
fn minimal_package_loads_with_defaults() {
    let f = fixture(manifest(json!({})), None);
    let package = load(&f.root, &f.data).unwrap();
    assert_eq!(
        package,
        Package {
            name: "demo".into(),
            version: String::new(),
            description: String::new(),
            root: f.root.clone(),
            data_root: f.data.clone(),
            servers: Vec::new(),
            skill_count: 0,
            diagnostics: Vec::new(),
            fingerprint: fingerprint(&f.root).unwrap(),
        }
    );
    assert!(is_package(&f.root));
    assert!(!is_package(&f.data));
}

#[test]
fn full_manifest_keeps_its_fields_and_drops_unknown_ones() {
    let f = fixture(
        manifest(json!({
            "version": "1.2.0",
            "description": "Demo package",
            "homepage": "https://example.test",
            "repository": "https://example.test/repo",
            "license": "MIT",
            "keywords": ["a", "b"],
            "author": {"name": "A", "email": "a@example.test", "url": "https://example.test"},
            "zeta": 1,
            "alpha": true,
        })),
        None,
    );
    let package = load(&f.root, &f.data).unwrap();
    assert_eq!(package.version, "1.2.0");
    assert_eq!(package.description, "Demo package");
    assert_eq!(
        package.diagnostics,
        vec![
            manifest_note("ignored unknown top-level field: alpha".into()),
            manifest_note("ignored unknown top-level field: zeta".into()),
        ]
    );
}

#[test]
fn load_reports_why_a_package_is_refused() {
    let f = fixture(json!({"name": "demo"}), None);
    assert_eq!(
        load(&f.root, &f.data).unwrap_err(),
        "plugin.json declares an unsupported or missing Agent Plugins schema"
    );
}

#[test]
fn manifest_schema_must_be_v1() {
    let message = "plugin.json declares an unsupported or missing Agent Plugins schema";
    assert_eq!(fatal(json!({"name": "demo"})), message);
    assert_eq!(
        fatal(manifest(json!({"$schema": "https://x.test/s.json"}))),
        message
    );
}

#[test]
fn manifest_name_follows_v1_constraints() {
    for good in ["a", "0", "a.b-c", "demo2", &"a".repeat(64)] {
        assert!(valid_plugin_name(good), "{good}");
    }
    for bad in [
        "",
        "A",
        "-a",
        "a-",
        ".a",
        "a.",
        "a--b",
        "a..b",
        "a_b",
        "a b",
        "é",
        &"a".repeat(65),
    ] {
        assert!(!valid_plugin_name(bad), "{bad}");
    }
    let message = "plugin.json name does not satisfy v1 constraints";
    assert_eq!(fatal(manifest(json!({"name": "Bad"}))), message);
    assert_eq!(fatal(manifest(json!({"name": 5}))), message);
    assert_eq!(fatal(json!({"$schema": PLUGIN_SCHEMA_V1})), message);
}

#[test]
fn manifest_text_fields_must_be_strings() {
    for field in [
        "version",
        "description",
        "homepage",
        "repository",
        "license",
    ] {
        assert_eq!(
            fatal(manifest(json!({ field: 1 }))),
            format!("plugin.json {field} must be a string")
        );
    }
}

#[test]
fn manifest_keywords_and_author_are_checked() {
    let keywords = "plugin.json keywords must be an array of strings";
    assert_eq!(fatal(manifest(json!({"keywords": "a"}))), keywords);
    assert_eq!(fatal(manifest(json!({"keywords": ["a", 1]}))), keywords);
    assert_eq!(
        fatal(manifest(json!({"author": "A"}))),
        "plugin.json author must be an object"
    );
    let author = "plugin.json author may contain only string name, email, and url fields";
    assert_eq!(fatal(manifest(json!({"author": {"role": "x"}}))), author);
    assert_eq!(fatal(manifest(json!({"author": {"name": 1}}))), author);
}

#[test]
fn manifest_extensions_must_hold_objects() {
    let f = fixture(manifest(json!({"extensions": "x"})), None);
    assert_eq!(
        load(&f.root, &f.data).unwrap().diagnostics,
        vec![manifest_note("ignored non-object extensions field".into())]
    );
    assert_eq!(
        fatal(manifest(json!({"extensions": {"other.vendor": 1}}))),
        "plugin.json extension namespace values must be objects"
    );
    let f = fixture(
        manifest(json!({"extensions": {"other.vendor": {"x": 1}}})),
        None,
    );
    assert!(load(&f.root, &f.data).unwrap().diagnostics.is_empty());
}

#[test]
fn plugin_json_must_be_a_readable_object_within_the_size_cap() {
    let f = fixture(manifest(json!({})), None);
    fs::remove_file(f.root.join("plugin.json")).unwrap();
    assert_eq!(
        load(&f.root, &f.data).unwrap_err(),
        "plugin.json must be a regular file in the plugin folder"
    );
    fs::write(f.root.join("plugin.json"), "[]").unwrap();
    assert_eq!(
        load(&f.root, &f.data).unwrap_err(),
        "plugin.json must contain a JSON object"
    );
    fs::write(f.root.join("plugin.json"), "{").unwrap();
    assert!(load(&f.root, &f.data)
        .unwrap_err()
        .starts_with("plugin.json is not valid readable JSON: "));
    fs::write(f.root.join("plugin.json"), [0xff, 0xfe, 0x00]).unwrap();
    assert!(load(&f.root, &f.data)
        .unwrap_err()
        .starts_with("plugin.json is not valid readable JSON: "));
    // Padded with spaces to exactly the cap, which is read, then one past it.
    let body = manifest(json!({})).to_string();
    let exact = body.clone() + &" ".repeat(MAX_JSON_BYTES - body.len());
    fs::write(f.root.join("plugin.json"), &exact).unwrap();
    assert_eq!(load(&f.root, &f.data).unwrap().name, "demo");
    fs::write(f.root.join("plugin.json"), format!("{exact} ")).unwrap();
    assert_eq!(
        load(&f.root, &f.data).unwrap_err(),
        "plugin.json is larger than 1048576 bytes"
    );
    let bom = format!("\u{feff}{}", manifest(json!({})));
    fs::write(f.root.join("plugin.json"), bom).unwrap();
    assert_eq!(load(&f.root, &f.data).unwrap().name, "demo");
}

#[test]
fn plugin_root_must_be_a_folder() {
    let f = fixture(manifest(json!({})), None);
    let message = "the plugin folder must be a folder, not a link";
    assert_eq!(
        load(&f.root.join("plugin.json"), &f.data).unwrap_err(),
        message
    );
    assert_eq!(load(&f.root.join("absent"), &f.data).unwrap_err(), message);
}

#[cfg(unix)]
#[test]
fn a_link_anywhere_in_the_package_refuses_it() {
    let f = fixture(manifest(json!({})), None);
    std::os::unix::fs::symlink("/etc/hostname", f.root.join("escape")).unwrap();
    assert!(load(&f.root, &f.data)
        .unwrap_err()
        .starts_with("the plugin folder cannot be read safely: "));
    let other = TempDir::new().unwrap();
    let link = other.path().join("linked");
    std::os::unix::fs::symlink(&f.root, &link).unwrap();
    assert_eq!(
        load(&link, &f.data).unwrap_err(),
        "the plugin folder must be a folder, not a link"
    );
}

#[test]
fn mcp_json_faults_are_one_diagnostic_and_the_package_still_loads() {
    let cases = [
        (
            json!({"mcpServers": {}}),
            "mcp.json has an invalid top-level shape",
        ),
        (
            json!({"$schema": MCP_SCHEMA_V1, "mcpServers": {}, "x": 1}),
            "mcp.json has an invalid top-level shape",
        ),
        (
            json!({"$schema": "https://x.test/s.json", "mcpServers": {}}),
            "mcp.json declares an unsupported schema",
        ),
        (
            json!({"$schema": MCP_SCHEMA_V1, "mcpServers": []}),
            "mcpServers must be an object",
        ),
        (json!([]), "mcp.json must contain a JSON object"),
    ];
    for (file, message) in cases {
        let f = fixture(manifest(json!({})), Some(file));
        let package = load(&f.root, &f.data).unwrap();
        assert!(package.servers.is_empty());
        assert_eq!(
            package.diagnostics,
            vec![Diagnostic {
                scope: "mcp".into(),
                message: message.into()
            }]
        );
    }
    let f = fixture(manifest(json!({})), None);
    fs::create_dir(f.root.join("mcp.json")).unwrap();
    let package = load(&f.root, &f.data).unwrap();
    assert_eq!(
        package.diagnostics[0].message,
        "mcp.json must be a regular file in the plugin folder"
    );
}

#[test]
fn stdio_server_is_translated_with_placeholders_expanded() {
    let (package, f) = package(
        manifest(json!({})),
        json!({"tool": {
            "type": "stdio",
            "command": "node",
            "args": ["${PLUGIN_ROOT}/server.js", "--data", "${PLUGIN_DATA}", "${HOME}"],
            "env": {"MODE": "fast", "CACHE": "${PLUGIN_DATA}/cache", "KEY": "${API_KEY}"},
        }}),
    );
    let root = f.root.to_string_lossy().into_owned();
    let data = f.data.to_string_lossy().into_owned();
    assert_eq!(
        package.servers,
        vec![PackageServer {
            name: "tool".into(),
            transport: Transport::Stdio {
                command: "node".into(),
                args: vec![
                    format!("{root}/server.js"),
                    "--data".into(),
                    data.clone(),
                    "${HOME}".into(),
                ],
                env: BTreeMap::from([
                    ("CACHE".to_string(), format!("{data}/cache")),
                    ("KEY".to_string(), "${API_KEY}".to_string()),
                    ("MODE".to_string(), "fast".to_string()),
                    ("PLUGIN_DATA".to_string(), data),
                    ("PLUGIN_ROOT".to_string(), root),
                ]),
                cwd: f.root.clone(),
            },
            policy: ServerPolicy::default(),
            fetches_code_at_run_time: None,
        }]
    );
    assert!(package.diagnostics.is_empty());
}

#[test]
fn relative_commands_stay_inside_the_plugin_root() {
    let (package, f) = package(
        manifest(json!({})),
        json!({"a": stdio("./bin/server"), "b": stdio("./x/../bin/other"), "c": stdio("./../escape")}),
    );
    let commands: Vec<String> = package
        .servers
        .iter()
        .map(|server| match &server.transport {
            Transport::Stdio { command, .. } => command.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        commands,
        vec![
            f.root
                .join("bin")
                .join("server")
                .to_string_lossy()
                .into_owned(),
            f.root
                .join("bin")
                .join("other")
                .to_string_lossy()
                .into_owned(),
        ]
    );
    assert_eq!(
        package.diagnostics,
        vec![Diagnostic {
            scope: "mcp:c".into(),
            message: "path escapes its resolved root".into()
        }]
    );
    assert_eq!(
        scoped(Path::new("/r"), "./a").unwrap(),
        Path::new("/r").join("a")
    );
    assert!(scoped(Path::new("/r"), "/abs").is_err());
}

#[test]
fn stdio_command_must_be_one_bare_token() {
    let empty = "command must be a non-empty executable token";
    assert_eq!(note(stdio("")), empty);
    assert_eq!(note(stdio("a\u{0}b")), empty);
    assert_eq!(note(json!({"type": "stdio"})), empty);
    assert_eq!(note(json!({"type": "stdio", "command": 1})), empty);
    assert_eq!(
        note(stdio("node server.js")),
        "command must contain one executable token"
    );
    let bare = "command must be a bare executable or begin with ./";
    for command in [
        "bin/node",
        "C:\\node.exe",
        "C:node.exe",
        "/usr/bin/node",
        ".",
        "..",
    ] {
        assert_eq!(note(stdio(command)), bare, "{command}");
    }
}

#[test]
fn stdio_fields_are_checked() {
    let entry = |extra: Value| {
        let mut entry = stdio("node");
        for (key, value) in extra.as_object().unwrap() {
            entry[key] = value.clone();
        }
        entry
    };
    assert_eq!(note(entry(json!({"shell": true}))), "unknown stdio field");
    let args = "args must be an array of strings";
    assert_eq!(note(entry(json!({"args": "x"}))), args);
    assert_eq!(note(entry(json!({"args": ["x", 1]}))), args);
    let env = "env must map string keys to string values";
    assert_eq!(note(entry(json!({"env": []}))), env);
    assert_eq!(note(entry(json!({"env": {"A": 1}}))), env);
    let reserved = "PLUGIN_ROOT and PLUGIN_DATA are reserved";
    assert_eq!(note(entry(json!({"env": {"PLUGIN_ROOT": "x"}}))), reserved);
    assert_eq!(note(entry(json!({"env": {"PLUGIN_DATA": "x"}}))), reserved);
    let lower = notes(json!({"srv": entry(json!({"env": {"plugin_data": "x"}}))}));
    assert_eq!(lower.len(), usize::from(cfg!(windows)));
    assert_eq!(note(entry(json!({"cwd": 1}))), "cwd must be a string");
}

#[test]
fn server_entries_need_a_name_an_object_and_a_known_type() {
    assert_eq!(note(json!("node")), "invalid server entry");
    assert_eq!(
        notes(json!({"": stdio("node")})),
        vec![("mcp:".to_string(), "invalid server entry".to_string())]
    );
    assert_eq!(
        note(json!({"type": "websocket"})),
        "unknown MCP server type"
    );
    assert_eq!(note(json!({"command": "node"})), "unknown MCP server type");
}

#[test]
fn a_bad_entry_is_skipped_and_its_valid_siblings_load() {
    let (package, _f) = package(
        manifest(json!({})),
        json!({"bad": stdio(""), "good": stdio("node")}),
    );
    assert_eq!(package.servers.len(), 1);
    assert_eq!(package.servers[0].name, "good");
    assert_eq!(package.diagnostics.len(), 1);
    assert_eq!(package.diagnostics[0].scope, "mcp:bad");
}

include!("agent_plugins_remote_tests.rs");
