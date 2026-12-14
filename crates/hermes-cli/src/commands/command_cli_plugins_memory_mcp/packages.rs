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
/// Each starts untrusted unless the user trusts it at the plugin's recorded
/// commit.
pub fn enabled_package_servers(
    hermes_home: &Path,
    config_names: &[String],
) -> (Vec<(String, hermes_mcp::McpServerConfig)>, Vec<String>) {
    let (servers, warnings) = agent_plugins::load::enabled_servers(hermes_home, config_names);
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
    config.untrusted = !enabled.trusted;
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

/// What a package server runs and may cost, indented under its heading.
fn package_server_details(server: &PackageServer) -> Vec<String> {
    let mut lines = vec![format!(
        "  MCP server '{}' ({}): {}",
        shown(&server.name),
        server.transport.label(),
        shown(&server.transport.target())
    )];
    let (what, names) = match &server.transport {
        PackageTransport::Stdio { env, .. } => ("env", env.keys()),
        PackageTransport::StreamableHttp { headers, .. } => ("headers", headers.keys()),
    };
    let names: Vec<String> = names.map(|name| shown(name.as_str())).collect();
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
        Some(seconds) => format!("    timeout: {seconds}s"),
        None => "    timeout: default".to_string(),
    });
    if policy.declares_app {
        lines.push(
            "    It declares app, requires or liveness checks, which Reformed Agent does not run."
                .to_string(),
        );
    }
    lines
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
    let package = match agent_plugins::load_package(folder, &data) {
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
    for server in &package.servers {
        lines.extend(package_server_details(server));
        lines.push(format!(
            "    Starts untrusted: every tool call is refused until you run `reformed plugins trust {} {}`.",
            shown(&key),
            shown(&server.name)
        ));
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
                match agent_plugins::load_package(path, &agent_plugins::data_dir(&home, &key)) {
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
    let (p, s) = (shown(&plugin), shown(&server));
    if !grant {
        let removed = package_trust_store::revoke(hermes_home, &plugin, &server).map_err(refuse)?;
        return Ok(vec![if removed {
            format!("Removed trust in MCP server '{s}' of plugin package '{p}'; its tool calls are refused again.")
        } else {
            format!("MCP server '{s}' of plugin package '{p}' was not trusted.")
        }]);
    }
    let mut parts = Path::new(&plugin).components();
    let single = matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(part)), None) if part == plugin.as_str()
    );
    let folder = hermes_home.join("plugins").join(&plugin);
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
    let package =
        agent_plugins::load_package(&folder, &agent_plugins::data_dir(hermes_home, &plugin))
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
    let provenance = hermes_agent::plugin_provenance::check(&record, &folder, &package.name);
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
    let mut lines = vec![format!(
        "Trusting MCP server '{s}' of plugin package '{p}':"
    )];
    lines.extend(package_server_details(found));
    if found.policy.asks_approval {
        lines.push(
            "  \u{26a0} The package asks for approval on every call to this server; trusting it lets every call run without asking."
                .to_string(),
        );
    }
    package_trust_store::grant(hermes_home, &plugin, &server, &commit).map_err(refuse)?;
    lines.push(format!(
        "Trusted at commit {}: its tool calls now run without asking. An update to the plugin drops this grant; `reformed plugins untrust {p} {s}` removes it.",
        &commit[..12]
    ));
    Ok(lines)
}

#[cfg(test)]
#[path = "packages_tests.rs"]
mod packages_tests;
