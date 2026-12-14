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
    for command in ["bin/node", "C:\\node.exe", "/usr/bin/node", ".", ".."] {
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

#[test]
fn remote_server_is_translated() {
    let (remote, _f) = package(
        manifest(json!({})),
        json!({"api": {
            "type": "streamable-http",
            "url": "https://api.example.test/mcp",
            "headers": {"Authorization": "Bearer ${TOKEN}"},
        }}),
    );
    assert_eq!(
        remote.servers[0].transport,
        Transport::StreamableHttp {
            url: "https://api.example.test/mcp".into(),
            headers: BTreeMap::from([("Authorization".to_string(), "Bearer ${TOKEN}".to_string())]),
        }
    );
    assert_eq!(remote.servers[0].fetches_code_at_run_time, None);
    let (local, _f) = package(
        manifest(json!({})),
        json!({"a": {"type": "streamable-http", "url": "http://localhost:8080/mcp", "headers": null}}),
    );
    assert_eq!(local.servers.len(), 1);
}

#[test]
fn remote_url_rules() {
    for url in [
        "https://example.test/mcp",
        "http://localhost/mcp",
        "http://127.0.0.1:9000/",
        "http://[::1]/mcp",
    ] {
        assert_eq!(validate_url(Some(&json!(url))).unwrap(), url);
    }
    let error = |value: Value| validate_url(Some(&value)).unwrap_err();
    assert_eq!(error(json!("")), "url must be a non-empty string");
    assert_eq!(error(json!(5)), "url must be a non-empty string");
    assert_eq!(
        validate_url(None).unwrap_err(),
        "url must be a non-empty string"
    );
    assert!(error(json!("/relative")).starts_with("url is not parseable: "));
    assert_eq!(
        error(json!("ftp://example.test/")),
        "url scheme must be http or https"
    );
    let userinfo = "url must not contain user information";
    assert_eq!(error(json!("https://user@example.test/")), userinfo);
    assert_eq!(
        error(json!(format!("https://:{}@example.test/", "secret"))),
        userinfo
    );
    assert_eq!(
        error(json!("https://example.test/#part")),
        "url must not contain a fragment"
    );
    let plain = "non-loopback url must use https";
    assert_eq!(error(json!("http://example.test/")), plain);
    assert_eq!(error(json!("http://10.0.0.1/")), plain);
    assert_eq!(error(json!("http://[2001:db8::1]/")), plain);
    assert_eq!(note(remote("http://example.test/")), plain);
}

#[test]
fn remote_fields_and_headers_are_checked() {
    let entry = |headers: Value| json!({"type": "streamable-http", "url": "https://h.test/", "headers": headers});
    let invalid = "invalid headers";
    assert_eq!(note(entry(json!("x"))), invalid);
    assert_eq!(note(entry(json!({"bad name": "x"}))), invalid);
    assert_eq!(note(entry(json!({"": "x"}))), invalid);
    assert_eq!(note(entry(json!({"X-A": "1", "x-a": "2"}))), invalid);
    assert_eq!(note(entry(json!({"X-A": "a\nb"}))), invalid);
    assert_eq!(note(entry(json!({"X-A": "a\rb"}))), invalid);
    assert_eq!(note(entry(json!({"X-A": 1}))), invalid);
    assert!(valid_headers(&json!({"X-Api_Key.v1!#$%&'*+^`|~": "ok"})).is_some());
    let mut extra = remote("https://h.test/");
    extra["command"] = json!("node");
    assert_eq!(note(extra), "unknown remote field");
}

#[test]
fn sse_servers_are_reported_and_skipped() {
    let sse = |extra: Value| {
        let mut entry = json!({"type": "sse"});
        for (key, value) in extra.as_object().unwrap() {
            entry[key] = value.clone();
        }
        entry
    };
    assert_eq!(
        note(sse(
            json!({"url": "http://example.test/sse", "headers": {"A": "b"}})
        )),
        "portable sse transport is not supported"
    );
    let invalid = "invalid remote entry";
    assert_eq!(note(sse(json!({}))), invalid);
    assert_eq!(note(sse(json!({"url": ""}))), invalid);
    assert_eq!(
        note(sse(json!({"url": "https://h.test/", "cwd": "x"}))),
        invalid
    );
    assert_eq!(
        note(sse(json!({"url": "https://h.test/", "headers": {"A": 1}}))),
        invalid
    );
}

#[test]
fn transport_label_and_target() {
    let stdio = Transport::Stdio {
        command: "node".into(),
        args: vec!["a.js".into(), "--x".into()],
        env: BTreeMap::new(),
        cwd: PathBuf::new(),
    };
    assert_eq!(stdio.label(), "stdio");
    assert_eq!(stdio.target(), "node a.js --x");
    let spaced = Transport::Stdio {
        command: "/opt/my tools/node".into(),
        args: vec![
            "a b".into(),
            String::new(),
            "say \"hi\"".into(),
            "it's".into(),
            "tab\there".into(),
        ],
        env: BTreeMap::new(),
        cwd: PathBuf::new(),
    };
    assert_eq!(
        spaced.target(),
        "\"/opt/my tools/node\" \"a b\" \"\" \"say \\\"hi\\\"\" \"it's\" \"tab\there\""
    );
    let http = Transport::StreamableHttp {
        url: "https://h.test/".into(),
        headers: BTreeMap::new(),
    };
    assert_eq!(http.label(), "streamable-http");
    assert_eq!(http.target(), "https://h.test/");
}

fn fetch(command: &str, args: &[&str]) -> Option<String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    run_time_fetch(command, &args)
}

fn reason(stem: &str) -> Option<String> {
    Some(format!("`{stem}` can download code each time the server starts, so what runs can differ from what you reviewed"))
}

#[test]
fn run_time_fetchers_are_flagged_per_launcher() {
    for stem in ["npx", "pnpx", "bunx", "uvx", "pipx", "docker", "podman"] {
        assert_eq!(fetch(stem, &["pkg"]), reason(stem), "{stem}");
    }
    assert_eq!(fetch("NPX.CMD", &[]), reason("npx"));
    assert_eq!(fetch("uvx.exe", &[]), reason("uvx"));
    assert_eq!(fetch("/opt/bin/npx", &[]), reason("npx"));
    assert_eq!(fetch("yarn", &["dlx", "pkg"]), reason("yarn"));
    assert_eq!(fetch("yarn", &["start"]), None);
    assert_eq!(fetch("pnpm", &["dlx", "pkg"]), reason("pnpm"));
    assert_eq!(fetch("pnpm", &["install"]), None);
    assert_eq!(fetch("npm", &["exec", "pkg"]), reason("npm"));
    assert_eq!(fetch("npm", &["x", "pkg"]), reason("npm"));
    assert_eq!(fetch("npm", &["start"]), None);
    assert_eq!(fetch("bun", &["x", "pkg"]), reason("bun"));
    assert_eq!(fetch("bun", &["run", "a.ts"]), None);
    for remote in [
        "https://h.test/a.ts",
        "http://h.test/a.ts",
        "npm:pkg",
        "jsr:@a/b",
    ] {
        assert_eq!(fetch("deno", &["run", remote]), reason("deno"), "{remote}");
        assert_eq!(fetch("deno", &["serve", remote]), None, "{remote}");
    }
    assert_eq!(fetch("deno", &["run", "./local.ts"]), None);
    assert_eq!(fetch("node", &["npx"]), None);
    assert_eq!(fetch("", &[]), None);
    let (package, _f) = package(
        manifest(json!({})),
        json!({"a": {"type": "stdio", "command": "npx", "args": ["-y", "pkg"]}}),
    );
    assert_eq!(package.servers[0].fetches_code_at_run_time, reason("npx"));
}

#[test]
fn skills_are_counted_not_loaded() {
    let f = fixture(manifest(json!({})), None);
    let skills = f.root.join("skills");
    for name in ["one", "two", "empty"] {
        fs::create_dir_all(skills.join(name)).unwrap();
    }
    fs::write(skills.join("one").join("SKILL.md"), "---\nname: one\n---\n").unwrap();
    fs::write(skills.join("two").join("SKILL.md"), "---\nname: two\n---\n").unwrap();
    fs::write(skills.join("loose.md"), "x").unwrap();
    let package = load(&f.root, &f.data).unwrap();
    assert_eq!(package.skill_count, 2);
    assert!(package.diagnostics.is_empty());

    let f = fixture(manifest(json!({})), None);
    fs::write(f.root.join("skills"), "not a folder").unwrap();
    let package = load(&f.root, &f.data).unwrap();
    assert_eq!(package.skill_count, 0);
    assert_eq!(
        package.diagnostics,
        vec![Diagnostic {
            scope: "skills".into(),
            message: "skills must be an in-root folder".into()
        }]
    );
}

#[test]
fn data_dir_names_are_readable_and_distinct() {
    let home = Path::new("/home/h");
    let at = |name: &str| home.join("plugin-data").join(name);
    assert_eq!(
        data_dir(home, "Demo Pkg"),
        at("agent-plugin-demo-pkg-fd92bd17")
    );
    assert_eq!(data_dir(home, "***"), at("agent-plugin-plugin-596f4162"));
    assert_eq!(data_dir(home, "_a-"), at("agent-plugin-a-abeb1040"));
}

fn cwd_of(cwd: Value) -> Result<PathBuf, String> {
    let f = fixture(
        manifest(json!({})),
        Some(mcp(
            json!({"srv": {"type": "stdio", "command": "node", "cwd": cwd}}),
        )),
    );
    let package = load(&f.root, &f.data).unwrap();
    match package.servers.first().map(|server| &server.transport) {
        Some(Transport::Stdio { cwd, .. }) => {
            let (root, data) = (f.root.to_string_lossy(), f.data.to_string_lossy());
            let cwd = cwd.to_string_lossy();
            Ok(PathBuf::from(
                cwd.replace(&*root, "<root>").replace(&*data, "<data>"),
            ))
        }
        _ => Err(package.diagnostics[0].message.clone()),
    }
}

#[test]
fn stdio_cwd_defaults_to_the_plugin_root_and_stays_in_its_folders() {
    let (package, f) = package(manifest(json!({})), json!({"srv": stdio("node")}));
    match &package.servers[0].transport {
        Transport::Stdio { cwd, .. } => assert_eq!(cwd, &f.root),
        other => panic!("{other:?}"),
    }
    let at = |base: &str, parts: &[&str]| {
        parts
            .iter()
            .fold(PathBuf::from(base), |path, part| path.join(part))
    };
    assert_eq!(cwd_of(json!("${PLUGIN_DATA}")).unwrap(), at("<data>", &[]));
    assert_eq!(
        cwd_of(json!("${PLUGIN_DATA}/work/x")).unwrap(),
        at("<data>", &["work", "x"])
    );
    assert_eq!(cwd_of(json!("${PLUGIN_ROOT}")).unwrap(), at("<root>", &[]));
    assert_eq!(
        cwd_of(json!("${PLUGIN_ROOT}/sub")).unwrap(),
        at("<root>", &["sub"])
    );
    assert_eq!(cwd_of(json!("./sub")).unwrap(), at("<root>", &["sub"]));
    let escape = "path escapes its resolved root";
    assert_eq!(cwd_of(json!("./../x")).unwrap_err(), escape);
    assert_eq!(cwd_of(json!("${PLUGIN_DATA}/../x")).unwrap_err(), escape);
    let start = "cwd must start with ./, ${PLUGIN_ROOT} or ${PLUGIN_DATA}";
    for bad in ["/tmp", "sub", "${PLUGIN_DATA}x", "${HOME}", ""] {
        assert_eq!(cwd_of(json!(bad)).unwrap_err(), start, "{bad}");
    }
}
