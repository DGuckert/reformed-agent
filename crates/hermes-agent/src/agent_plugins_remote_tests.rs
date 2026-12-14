// Remote server, run time fetch, skill and working folder tests.
// Split from `agent_plugins_tests.rs`; included into the same module.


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
