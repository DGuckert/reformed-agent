// ---------------------------------------------------------------------------
// Agent Plugins v1 portable packages: their MCP servers at start-up, the
// report `reformed plugins enable` prints, their rows in `plugins list`, and
// `reformed plugins trust|untrust <plugin> <server>`.
// ---------------------------------------------------------------------------

use hermes_agent::agent_plugins::{
    self as agent_plugins, load::EnabledServer, trust as package_trust_store, PackageServer,
    Transport as PackageTransport,
};

/// The MCP servers of enabled packages, ready to connect after the
/// config.yaml servers named in `config_names`, and the warnings to log.
/// Only those the user trusts at the plugin's recorded commit start; names
/// clash as the MCP client sanitises them.
pub fn enabled_package_servers(
    hermes_home: &Path,
    config_names: &[String],
) -> (Vec<(String, hermes_mcp::McpServerConfig)>, Vec<String>) {
    let same_name = |name: &str| hermes_mcp::sanitize_mcp_name_component(name.trim());
    let (servers, warnings) =
        agent_plugins::load::enabled_servers(hermes_home, config_names, &same_name);
    let configs = servers
        .iter()
        .map(|enabled| (enabled.server.name.clone(), package_mcp_config(enabled)))
        .collect();
    (configs, warnings)
}

fn package_mcp_config(enabled: &EnabledServer) -> hermes_mcp::McpServerConfig {
    let server = &enabled.server;
    let mut config = match &server.transport {
        PackageTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            let mut config = hermes_mcp::McpServerConfig::stdio(command.clone(), args.clone());
            config.env = env.clone().into_iter().collect();
            config.pass_env = enabled.pass_env.clone();
            config.cwd = Some(cwd.clone());
            config
        }
        PackageTransport::StreamableHttp { url, headers } => {
            let mut config = hermes_mcp::McpServerConfig::http(url.clone());
            config.headers = headers.clone().into_iter().collect();
            config.modern_http = Some(true);
            config
        }
    };
    // Trusted by the user; a package that asks for approval on every call
    // (`trust: untrusted`) still gets it.
    config.untrusted = server.policy.asks_approval;
    config.timeout = server.policy.timeout.map(|seconds| seconds.ceil() as u64);
    if server.policy.has_costs() {
        let costs = server
            .policy
            .costs
            .iter()
            .map(|(tool, cost)| (tool.clone(), cost.high))
            .collect();
        config.spend_budget = Some(Arc::new(hermes_mcp::boundary::SpendBudget::new(
            costs,
            server.policy.spend_limit,
            server.policy.cost_unit.clone(),
        )));
    }
    config
}

/// What a package server runs and may cost, indented under its heading,
/// which says whether the user trusts it.
fn package_server_details(server: &PackageServer, trusted: bool) -> Vec<String> {
    let mut lines = vec![format!(
        "  MCP server '{}' ({}, {}): {}",
        shown(&server.name),
        server.transport.label(),
        if trusted { "Trusted" } else { "Not trusted" },
        shown(&server.transport.target())
    )];
    let references: std::collections::BTreeMap<String, Vec<String>> =
        agent_plugins::load::references(&server.transport)
            .into_iter()
            .collect();
    let (what, names, env) = match &server.transport {
        PackageTransport::Stdio { env, .. } => ("env", env.keys(), true),
        PackageTransport::StreamableHttp { headers, .. } => ("headers", headers.keys(), false),
    };
    let names: Vec<String> = names
        .map(|name| match references.get(name) {
            Some(variables) => {
                let variables: Vec<String> = variables
                    .iter()
                    .map(|variable| format!("${{{}}}", shown(variable)))
                    .collect();
                format!("{} <- {}", shown(name), variables.join(" "))
            }
            // The sandbox drops a secret-named key it is not forwarding.
            None if env && hermes_mcp::transport::is_sensitive_env_key(name) => {
                format!("{} (dropped at start)", shown(name))
            }
            None => shown(name),
        })
        .collect();
    if !names.is_empty() {
        lines.push(format!("    {what} (names only): {}", names.join(", ")));
    }
    if let Some(reason) = &server.fetches_code_at_run_time {
        lines.push(format!("    \u{26a0} {reason}"));
    }
    let policy = &server.policy;
    let unit = shown(&policy.cost_unit);
    if !policy.costs.is_empty() {
        let costs: Vec<String> = policy
            .costs
            .iter()
            .map(|(tool, cost)| {
                let amount = if cost.low == cost.high {
                    format!("{}", cost.high)
                } else {
                    format!("{}-{}", cost.low, cost.high)
                };
                let note = if cost.note.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", shown(&cost.note))
                };
                format!("{} {amount} {unit}{note}", shown(tool))
            })
            .collect();
        lines.push(format!("    costs: {}", costs.join("; ")));
    }
    lines.push(if policy.spend_limit > 0.0 {
        format!("    spend limit: {} {unit}", policy.spend_limit)
    } else {
        "    spend limit: none".to_string()
    });
    lines.push(match policy.timeout {
        Some(seconds) => {
            let asked = seconds.ceil() as u64;
            let used = asked.min(hermes_mcp::client::MAX_MCP_CALL_TIMEOUT_SECS);
            if asked > used {
                format!("    timeout: {used}s (the package asks for {seconds}s; {used}s is the most allowed)")
            } else {
                format!("    timeout: {used}s")
            }
        }
        None => "    timeout: default".to_string(),
    });
    if policy.declares_app {
        lines.push(
            "    It declares app, requires or liveness checks, which Reformed Agent does not run."
                .to_string(),
        );
    }
    if policy.asks_approval {
        lines.push(
            "    The package asks for approval on every call to it (`trust: untrusted`): each call is refused where none can be given, even once you trust it."
                .to_string(),
        );
    }
    lines
}

/// Whether the user trusts a server of `package`, installed in `folder` (the
/// plugins folder `key`), at the commit recorded for it.
fn trusted_servers(
    hermes_home: &Path,
    folder: &Path,
    key: &str,
    package: &agent_plugins::Package,
) -> impl Fn(&str) -> bool {
    use hermes_agent::plugin_provenance::{self as provenance, PluginState};
    let checked = provenance::check_hashed(
        &provenance::load(hermes_home),
        folder,
        &package.name,
        || Some(package.fingerprint.clone()),
    );
    let commit = checked
        .entry
        .and_then(|entry| entry.commit)
        .filter(|_| checked.state == PluginState::Verified);
    let grants = package_trust_store::load_grants(hermes_home).unwrap_or_default();
    let key = key.to_string();
    move |server: &str| package_trust_store::is_granted(&grants, &key, server, commit.as_deref())
}

/// What `reformed plugins enable` says about the package in `folder`, if it
/// is one.
fn enabled_package_report(hermes_home: &Path, folder: &Path) -> Vec<String> {
    if !agent_plugins::is_package(folder) {
        return Vec::new();
    }
    let key = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let data = agent_plugins::data_dir(hermes_home, &key);
    let package = match agent_plugins::load(folder, &data) {
        Ok(package) => package,
        Err(why) => {
            return vec![format!(
                "Plugin package '{}' is not valid and will not load: {}",
                shown(&key),
                shown(&why)
            )]
        }
    };
    let version = if package.version.is_empty() {
        String::new()
    } else {
        format!(" v{}", shown(&package.version))
    };
    let mut lines = vec![
        format!(
            "Plugin package '{}'{version}: {} MCP server(s), {} skill(s).",
            shown(&package.name),
            package.servers.len(),
            package.skill_count
        ),
        "  Skills from packages are not loaded yet.".to_string(),
    ];
    let trusted = trusted_servers(hermes_home, folder, &key, &package);
    for server in &package.servers {
        let trusted = trusted(&server.name);
        lines.extend(package_server_details(server, trusted));
        if !trusted {
            lines.push(format!(
                "    Not started until you review it and run `reformed plugins trust {} {}`.",
                shown(&key),
                shown(&server.name)
            ));
        }
    }
    for note in &package.diagnostics {
        lines.push(format!(
            "  note: {}: {}",
            shown(&note.scope),
            shown(&note.message)
        ));
    }
    lines
}

/// Print the package report for the plugin whose `.disabled` marker was
/// just removed.
fn print_enabled_package(marker: &Path) {
    let folder = marker.parent().unwrap_or(marker);
    for line in enabled_package_report(&hermes_config::hermes_home(), folder) {
        println!("{line}");
    }
}

/// Rows for `plugins list` for the portable packages among the home's
/// plugins (those with `plugin.json` and no `plugin.yaml`).
fn package_surface_rows(
    record: &hermes_agent::plugin_provenance::LoadedRecord,
    listings: &[Listing],
) -> Vec<PluginSurfaceEntry> {
    use hermes_agent::plugin_provenance::{check, plain_dir, present};
    let home = hermes_config::hermes_home();
    listings
        .iter()
        .filter(|(_, source, _)| *source == PluginSurfaceSource::User)
        .flat_map(|(_, _, (entries, _))| entries)
        .filter(|path| {
            plain_dir(path)
                && agent_plugins::is_package(path)
                && !present(&path.join("plugin.yaml"))
        })
        .map(|path| {
            let key = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (name, version, description) =
                match agent_plugins::load(path, &agent_plugins::data_dir(&home, &key)) {
                    Ok(package) => (package.name, package.version, package.description),
                    Err(why) => (key, String::new(), format!("not valid: {why}")),
                };
            PluginSurfaceEntry {
                provenance: check(record, path, &name),
                name,
                version,
                description,
                kind: Some("portable package".to_string()),
                source: PluginSurfaceSource::User,
                path: Some(path.clone()),
                enabled: !present(&path.join(".disabled")),
            }
        })
        .collect()
}

/// `reformed plugins <action> ...`: `trust|untrust <plugin> <server>` here,
/// every other action in [`handle_cli_plugins`], which takes no server.
pub async fn handle_cli_plugins_command(
    action: Option<String>,
    name: Option<String>,
    server: Option<String>,
    git_ref: Option<String>,
    allow_untrusted_git_host: bool,
    local: bool,
) -> Result<(), hermes_core::AgentError> {
    match action.as_deref() {
        Some(verb @ ("trust" | "untrust")) => {
            handle_cli_plugin_package_trust(verb == "trust", name, server)
        }
        _ if server.is_some() => Err(hermes_core::AgentError::Config(
            "Only `reformed plugins trust|untrust <plugin> <server>` takes a server name.".into(),
        )),
        _ => handle_cli_plugins(action, name, git_ref, allow_untrusted_git_host, local).await,
    }
}

/// `reformed plugins trust|untrust <plugin> <server>`.
pub fn handle_cli_plugin_package_trust(
    grant: bool,
    plugin: Option<String>,
    server: Option<String>,
) -> Result<(), hermes_core::AgentError> {
    for line in package_trust_lines(&hermes_config::hermes_home(), grant, plugin, server)? {
        println!("{line}");
    }
    Ok(())
}

fn package_trust_lines(
    hermes_home: &Path,
    grant: bool,
    plugin: Option<String>,
    server: Option<String>,
) -> Result<Vec<String>, hermes_core::AgentError> {
    let refuse = |why: String| hermes_core::AgentError::Config(why);
    let verb = if grant { "trust" } else { "untrust" };
    let (Some(plugin), Some(server)) = (plugin, server) else {
        return Err(refuse(format!(
            "Usage: reformed plugins {verb} <plugin> <server>"
        )));
    };
    // The folder's own name, which the loader matches grants against, even
    // where the file system ignores letter case: an exact match first.
    let plugins = hermes_home.join("plugins");
    let plugin = std::fs::read_dir(&plugins)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|folder| folder.eq_ignore_ascii_case(&plugin))
        .min_by_key(|folder| *folder != plugin)
        .unwrap_or(plugin);
    let (p, s) = (shown(&plugin), shown(&server));
    if !grant {
        let removed = package_trust_store::revoke(hermes_home, &plugin, &server).map_err(refuse)?;
        return Ok(vec![if removed {
            format!("Removed trust in MCP server '{s}' of plugin package '{p}'; it does not start from the next session.")
        } else {
            format!("MCP server '{s}' of plugin package '{p}' was not trusted.")
        }]);
    }
    let mut parts = Path::new(&plugin).components();
    let single = matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(part)), None) if part == plugin.as_str()
    );
    let folder = plugins.join(&plugin);
    if !single
        || !hermes_agent::plugin_provenance::plain_dir(&folder)
        || !agent_plugins::is_package(&folder)
    {
        return Err(refuse(format!("No plugin package '{p}' is installed.")));
    }
    if hermes_agent::plugin_provenance::present(&folder.join(".disabled")) {
        return Err(refuse(format!(
            "Plugin package '{p}' is disabled; run `reformed plugins enable {p}` first."
        )));
    }
    let package = agent_plugins::load(&folder, &agent_plugins::data_dir(hermes_home, &plugin))
        .map_err(|why| {
            refuse(format!(
                "Plugin package '{p}' is not valid: {}",
                shown(&why)
            ))
        })?;
    let Some(found) = package
        .servers
        .iter()
        .find(|candidate| candidate.name == server)
    else {
        return Err(refuse(format!(
            "Plugin package '{p}' has no MCP server '{s}' that can start."
        )));
    };
    let record = hermes_agent::plugin_provenance::load(hermes_home);
    let provenance =
        hermes_agent::plugin_provenance::check_hashed(&record, &folder, &package.name, || {
            Some(package.fingerprint.clone())
        });
    if provenance.state != hermes_agent::plugin_provenance::PluginState::Verified {
        return Err(refuse(format!(
            "Plugin package '{p}' cannot be trusted until it is verified: {}",
            provenance.describe(&package.name, &folder)
        )));
    }
    let Some(commit) = provenance.entry.and_then(|entry| entry.commit) else {
        return Err(refuse(format!(
            "Plugin package '{p}' has no recorded commit, so a grant could not be tied to the version you reviewed; reinstall it from its source."
        )));
    };
    let grants = package_trust_store::load_grants(hermes_home).map_err(refuse)?;
    let now = package_trust_store::is_granted(&grants, &plugin, &server, Some(commit.as_str()));
    let mut lines = vec![format!(
        "Trusting MCP server '{s}' of plugin package '{p}':"
    )];
    lines.extend(package_server_details(found, now));
    package_trust_store::grant(hermes_home, &plugin, &server, &commit).map_err(refuse)?;
    lines.push(format!(
        "Trusted at commit {}: it starts from the next session. An update to the plugin drops this grant; `reformed plugins untrust {p} {s}` removes it. Edits made after a session starts take effect only in a new session and are not checked until then.",
        &commit[..12]
    ));
    Ok(lines)
}

#[cfg(test)]
#[path = "packages_tests.rs"]
mod packages_tests;
