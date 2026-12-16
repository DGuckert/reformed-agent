/// Handle `hermes mcp [action] [--server ...]`.
pub async fn handle_cli_mcp(
    action: Option<String>,
    name: Option<String>,
    server: Option<String>,
    url: Option<String>,
    command: Option<String>,
    parallel_tools: bool,
) -> Result<(), hermes_core::AgentError> {
    let config_dir = hermes_config::hermes_home();
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let mcp_auth_path = config_dir.join("mcp_auth.json");
    let selected = name.clone().or(server.clone());

    match action.as_deref().unwrap_or("list") {
        "sentrux" | "setup-sentrux" | "sentrux-setup" => {
            let sentrux_present = upsert_sentrux_mcp_profile(&config_dir)?;
            if sentrux_present {
                println!(
                    "Detected '{}' on PATH. Configuring {} MCP profile...",
                    SENTRUX_MCP_COMMAND, SENTRUX_MCP_SERVER_NAME
                );
            } else {
                println!(
                    "Warning: '{}' is not currently on PATH. Adding MCP config anyway.",
                    SENTRUX_MCP_COMMAND
                );
                println!(
                    "Install sentrux, then run `hermes mcp test {}` to verify transport reachability.",
                    SENTRUX_MCP_SERVER_NAME
                );
            }

            println!(
                "Configured MCP server '{}' in:\n  - {}\n  - {}",
                SENTRUX_MCP_SERVER_NAME,
                mcp_config_path.display(),
                config_dir.join("config.yaml").display()
            );
            println!(
                "Runtime hint: use `/mcp` in-session to confirm, and `hermes mcp test {}` for transport checks.",
                SENTRUX_MCP_SERVER_NAME
            );
        }
        "sentrux-status" => {
            let (binary_on_path, from_json, from_yaml) = sentrux_mcp_status(&config_dir);
            println!(
                "Sentrux MCP status:\n  - binary_on_path: {}\n  - in_mcp_servers.json: {}\n  - in_config.yaml: {}",
                if binary_on_path { "yes" } else { "no" },
                yes_no(from_json),
                yes_no(from_yaml)
            );
        }
        "sentrux-remove" => {
            remove_sentrux_mcp_profile(&config_dir)?;
            println!(
                "Removed '{}' MCP profile from JSON + YAML config surfaces.",
                SENTRUX_MCP_SERVER_NAME
            );
        }
        "reliquary" | "setup-reliquary" | "reliquary-setup" => {
            let reliquary_present = upsert_reliquary_mcp_profile(&config_dir)?;
            let (rel_path, cfg_path) = reliquary_mcp_paths(&config_dir);
            if reliquary_present {
                println!(
                    "Detected '{}' on PATH. Configuring {} MCP profile...",
                    RELIQUARY_MCP_COMMAND, RELIQUARY_MCP_SERVER_NAME
                );
            } else {
                println!(
                    "Warning: '{}' is not currently on PATH. Adding MCP config anyway.",
                    RELIQUARY_MCP_COMMAND
                );
                println!(
                    "Install the standalone reliquary executable, run `reliquary setup`, then run `hermes mcp test {}`.",
                    RELIQUARY_MCP_SERVER_NAME
                );
            }

            println!(
                "Configured MCP server '{}' in:\n  - {}\n  - {}",
                RELIQUARY_MCP_SERVER_NAME,
                mcp_config_path.display(),
                config_dir.join("config.yaml").display()
            );
            println!(
                "Local paths (not bundled; memory_context_retrieval requires a configured local runtime):\n  - rel: {}\n  - config: {}",
                rel_path.display(),
                cfg_path.display()
            );
            println!(
                "Runtime hint: use `/mcp` in-session to confirm, and `hermes mcp test {}` for transport checks.",
                RELIQUARY_MCP_SERVER_NAME
            );
        }
        "reliquary-status" => {
            let (binary_on_path, json_status, yaml_status) = reliquary_mcp_status(&config_dir);
            let (rel_path, cfg_path) = reliquary_mcp_paths(&config_dir);
            println!(
                "Reliquary MCP status:\n  - binary_on_path: {}\n  - in_mcp_servers.json: {}\n  - in_config.yaml: {}\n  - rel_path: {}\n  - config_path: {}\n  - preset_parallel_tool_calls: off",
                yes_no(binary_on_path),
                json_status,
                yaml_status,
                rel_path.display(),
                cfg_path.display()
            );
        }
        "reliquary-remove" => {
            remove_reliquary_mcp_profile(&config_dir)?;
            println!(
                "Removed '{}' MCP profile from JSON + YAML config surfaces.",
                RELIQUARY_MCP_SERVER_NAME
            );
        }
        "unreal-engine" | "setup-unreal" | "unreal-setup" => {
            upsert_unreal_mcp_profile(&config_dir)?;
            println!(
                "Configured MCP server '{}' in:\n  - {}\n  - {}",
                UNREAL_MCP_SERVER_NAME,
                mcp_config_path.display(),
                config_dir.join("config.yaml").display()
            );
            println!(
                "Before connecting: open Unreal Editor 5.8+, enable Epic's Unreal MCP plugin, and start its local server at {}.",
                UNREAL_MCP_URL
            );
            println!(
                "Runtime hint: use `/mcp` in-session to confirm, and `hermes mcp test {}` after the editor server is running.",
                UNREAL_MCP_SERVER_NAME
            );
        }
        "unreal-engine-status" => {
            let (from_json, from_yaml) = unreal_mcp_status(&config_dir);
            println!(
                "Unreal Engine MCP status:\n  - url: {}\n  - in_mcp_servers.json: {}\n  - in_config.yaml: {}\n  - parallel_tool_calls: off",
                UNREAL_MCP_URL,
                yes_no(from_json),
                yes_no(from_yaml)
            );
        }
        "unreal-engine-remove" => {
            remove_unreal_mcp_profile(&config_dir)?;
            println!(
                "Removed '{}' MCP profile from JSON + YAML config surfaces.",
                UNREAL_MCP_SERVER_NAME
            );
        }
        "list" => {
            let Some(config) = load_mcp_config_if_exists(&mcp_config_path)? else {
                println!("No MCP servers configured ({})", mcp_config_path.display());
                println!("Add one with `hermes mcp add --server <name-or-url>`.");
                return Ok(());
            };
            if config.servers.is_empty() {
                println!("No MCP servers configured.");
            } else {
                for warning in config.warnings() {
                    println!("Warning: {warning}");
                }
                println!("MCP servers ({}):", mcp_config_path.display());
                for entry in &config.servers {
                    println!(
                        "  • {} — {}  [{}; enabled:{}; parallel_tool_calls:{}; keepalive:{}]",
                        crate::mcp_config::redact_display(&entry.name),
                        entry.transport_display(),
                        entry.transport_kind().as_str(),
                        if entry.enabled { "on" } else { "off" },
                        if entry.supports_parallel_tool_calls {
                            "on"
                        } else {
                            "off"
                        },
                        entry
                            .keepalive_interval
                            .map(|secs| format!("{secs}s"))
                            .unwrap_or_else(|| "default".to_string())
                    );
                }
            }
        }
        "add" => {
            let (entry_name, entry, yaml_command, yaml_url, yaml_parallel) = if let Some(name) =
                name.as_deref().map(str::trim).filter(|s| !s.is_empty())
            {
                let entry = if let Some(url) = url.clone().filter(|v| !v.trim().is_empty()) {
                    serde_json::json!({
                        "url": url,
                        "enabled": true,
                        "supports_parallel_tool_calls": parallel_tools
                    })
                } else if let Some(command) = command.clone().filter(|v| !v.trim().is_empty()) {
                    serde_json::json!({
                        "command": command,
                        "enabled": true,
                        "supports_parallel_tool_calls": parallel_tools
                    })
                } else {
                    return Err(hermes_core::AgentError::Config(
                        "mcp add with positional name requires --url or --command".into(),
                    ));
                };
                (
                    name.to_string(),
                    entry,
                    command.clone().filter(|v| !v.trim().is_empty()),
                    url.clone().filter(|v| !v.trim().is_empty()),
                    parallel_tools,
                )
            } else {
                let srv = server
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        hermes_core::AgentError::Config(
                            "Missing server. Usage: hermes mcp add <name> --url <url> | --command <cmd> [--parallel-tools] (legacy: --server <name-or-url>)".into(),
                        )
                    })?;
                let entry = serde_json::json!({
                    "url": srv,
                    "enabled": true,
                    "supports_parallel_tool_calls": parallel_tools
                });
                let yaml_url = Some(srv.to_string());
                (srv.to_string(), entry, None, yaml_url, parallel_tools)
            };
            println!(
                "Adding MCP server: {}",
                crate::mcp_config::redact_display(&entry_name)
            );
            let mut servers: serde_json::Value = if mcp_config_path.exists() {
                let content = tokio::fs::read_to_string(&mcp_config_path)
                    .await
                    .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
                serde_json::from_str(&content).unwrap_or(serde_json::json!({}))
            } else {
                serde_json::json!({})
            };
            if let Some(obj) = servers.as_object_mut() {
                obj.insert(entry_name.clone(), entry);
            }
            let json = serde_json::to_string_pretty(&servers)
                .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
            tokio::fs::write(&mcp_config_path, json)
                .await
                .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
            update_yaml_mcp_server(
                &config_dir,
                &entry_name,
                yaml_command,
                yaml_url,
                yaml_parallel,
                None,
                false,
            )?;
            // A legacy `--server <url>` entry is named after its URL.
            let shown_name = crate::mcp_config::redact_display(&entry_name);
            println!(
                "MCP server '{}' added to {}",
                shown_name,
                mcp_config_path.display()
            );
            println!(
                "Synced MCP server '{}' into {}",
                shown_name,
                config_dir.join("config.yaml").display()
            );
        }
        "remove" => {
            let srv = selected.clone().ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing server name. Usage: hermes mcp remove <name>".into(),
                )
            })?;
            if !mcp_config_path.exists() {
                println!("No MCP config to modify.");
                return Ok(());
            }
            let content = tokio::fs::read_to_string(&mcp_config_path)
                .await
                .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
            let mut servers: serde_json::Value =
                serde_json::from_str(&content).unwrap_or(serde_json::json!({}));
            if let Some(obj) = servers.as_object_mut() {
                if obj.remove(&srv).is_some() {
                    let json = serde_json::to_string_pretty(&servers)
                        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
                    tokio::fs::write(&mcp_config_path, json)
                        .await
                        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
                    update_yaml_mcp_server(&config_dir, &srv, None, None, false, None, true)?;
                    println!("MCP server '{}' removed.", crate::mcp_config::redact_display(&srv));
                    if mcp_auth_path.exists() {
                        let raw = tokio::fs::read_to_string(&mcp_auth_path)
                            .await
                            .unwrap_or_default();
                        let mut auth: serde_json::Value =
                            serde_json::from_str(&raw).unwrap_or(serde_json::json!({}));
                        if let Some(auth_obj) = auth.as_object_mut() {
                            auth_obj.remove(&srv);
                            let out = serde_json::to_string_pretty(&auth).unwrap_or_default();
                            let _ = tokio::fs::write(&mcp_auth_path, out).await;
                        }
                    }
                } else {
                    println!("MCP server '{}' not found.", crate::mcp_config::redact_display(&srv));
                }
            }
        }
        "serve" => {
            use hermes_skills::{FileSkillStore, SkillManager};
            use hermes_tools::ToolRegistry;

            eprintln!("Starting Reformed Agent as MCP server on stdio...");

            let config = hermes_config::load_config(None)
                .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
            let tool_registry = Arc::new(ToolRegistry::new());
            let terminal_backend = crate::terminal_backend::build_terminal_backend(&config);
            let skill_store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
            let skill_provider: Arc<dyn hermes_core::SkillProvider> =
                Arc::new(SkillManager::new(skill_store));
            hermes_tools::register_builtin_tools(&tool_registry, terminal_backend, skill_provider);

            let mcp_server = hermes_mcp::McpServer::new(tool_registry);
            let transport = Box::new(hermes_mcp::ServerStdioTransport::new());
            mcp_server
                .start(transport)
                .await
                .map_err(|e| hermes_core::AgentError::Io(format!("MCP server error: {}", e)))?;
        }
        "test" => {
            let srv = selected.clone().ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing server name. Usage: hermes mcp test <name>".into(),
                )
            })?;
            println!(
                "Testing MCP server: {}...",
                crate::mcp_config::redact_display(&srv)
            );
            let Some(config) = load_mcp_config_if_exists(&mcp_config_path)? else {
                println!("No MCP config found.");
                return Ok(());
            };
            match config.get(&srv) {
                Some(entry) => {
                    for warning in &entry.warnings {
                        println!("Warning: {warning}");
                    }
                    println!("  Server: {}", crate::mcp_config::redact_display(&srv));
                    println!("  Transport: {}", entry.transport_kind().as_str());
                    println!("  Target: {}", entry.transport_display());
                    println!("  Enabled: {}", entry.enabled);
                    println!(
                        "  Parallel tool calls: {}",
                        if entry.supports_parallel_tool_calls {
                            "on"
                        } else {
                            "off"
                        }
                    );
                    println!(
                        "  Keepalive interval: {}",
                        entry
                            .keepalive_interval
                            .map(|secs| format!("{secs}s"))
                            .unwrap_or_else(|| "default".to_string())
                    );
                    if entry.transport_kind() == McpTransportKind::Http {
                        let url = entry.url.as_deref().unwrap_or_default();
                        match reqwest::Client::new()
                            .get(url)
                            .timeout(std::time::Duration::from_secs(5))
                            .send()
                            .await
                        {
                            Ok(resp) => println!("  Status: {} (reachable)", resp.status()),
                            // The error would otherwise print the unredacted URL.
                            Err(e) => println!("  Status: unreachable ({})", e.without_url()),
                        }
                    } else {
                        println!("  Status: stdio transport (not testable via HTTP)");
                    }
                }
                None => println!(
                    "Server '{}' not found in MCP config.",
                    crate::mcp_config::redact_display(&srv)
                ),
            }
        }
        "configure" => {
            let srv = selected.clone().ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing server name. Usage: hermes mcp configure <name>".into(),
                )
            })?;
            let Some(config) = load_mcp_config_if_exists(&mcp_config_path)? else {
                println!("No MCP config found. Add a server first with `hermes mcp add`.");
                return Ok(());
            };
            match config.get(&srv) {
                Some(entry) => {
                    for warning in &entry.warnings {
                        println!("Warning: {warning}");
                    }
                    println!(
                        "Current config for '{}':",
                        crate::mcp_config::redact_display(&srv)
                    );
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&entry.redacted()).unwrap_or_default()
                    );
                    println!("\nEdit {} to modify settings.", mcp_config_path.display());
                }
                None => println!(
                    "Server '{}' not found.",
                    crate::mcp_config::redact_display(&srv)
                ),
            }
        }
        "login" => {
            let srv = selected.clone().ok_or_else(|| {
                hermes_core::AgentError::Config(
                    "Missing server name. Usage: hermes mcp login <name>".into(),
                )
            })?;
            if !mcp_config_path.exists() {
                return Err(hermes_core::AgentError::Config(format!(
                    "No MCP config found at {}",
                    mcp_config_path.display()
                )));
            }
            let configured = load_mcp_config(&mcp_config_path)?.get(&srv).is_some();
            if !configured {
                return Err(hermes_core::AgentError::Config(format!(
                    "MCP server '{}' is not configured",
                    crate::mcp_config::redact_display(&srv)
                )));
            }

            let env_key = format!("MCP_{}_TOKEN", srv.to_uppercase().replace('-', "_"));
            let token_from_env = std::env::var(&env_key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
            let token = if let Some(v) = token_from_env {
                v
            } else {
                use std::io::{self, Write};
                print!("Token for '{}': ", crate::mcp_config::redact_display(&srv));
                let _ = io::stdout().flush();
                let mut buf = String::new();
                io::stdin()
                    .read_line(&mut buf)
                    .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
                buf.trim().to_string()
            };
            if token.is_empty() {
                return Err(hermes_core::AgentError::Config(
                    "Empty token; aborting mcp login".into(),
                ));
            }
            let mut auth: serde_json::Value = if mcp_auth_path.exists() {
                let raw = tokio::fs::read_to_string(&mcp_auth_path)
                    .await
                    .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
                serde_json::from_str(&raw).unwrap_or(serde_json::json!({}))
            } else {
                serde_json::json!({})
            };
            if let Some(obj) = auth.as_object_mut() {
                obj.insert(
                    srv.clone(),
                    serde_json::json!({
                        "token": token,
                        "updated_at": hermes_core::time::now_rfc3339(),
                    }),
                );
            }
            tokio::fs::write(
                &mcp_auth_path,
                serde_json::to_string_pretty(&auth)
                    .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?,
            )
            .await
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
            println!(
                "Stored MCP auth token for '{}' in {}",
                crate::mcp_config::redact_display(&srv),
                mcp_auth_path.display()
            );
        }
        other => {
            println!("MCP action '{}' is not recognized.", other);
            println!(
                "Available actions: list, add, remove, serve, test, configure, login, sentrux, sentrux-status, sentrux-remove, reliquary, reliquary-status, reliquary-remove, unreal-engine, unreal-engine-status, unreal-engine-remove"
            );
        }
    }
    Ok(())
}

fn command_on_path(command: &str) -> bool {
    if command.trim().is_empty() {
        return false;
    }
    if is_node_family_command(command) && find_node_executable(command).is_some() {
        return true;
    }
    let candidate = Path::new(command);
    if candidate.components().count() > 1 {
        return candidate.exists();
    }
    std::env::var_os("PATH").is_some_and(|path_var| {
        std::env::split_paths(&path_var)
            .map(|p| p.join(command))
            .any(|p| p.exists())
    })
}

fn is_node_family_command(command: &str) -> bool {
    let base = command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(command)
        .trim()
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "node" | "node.exe" | "npm" | "npm.cmd" | "npm.exe" | "npx" | "npx.cmd" | "npx.exe"
    )
}

fn sentrux_entry() -> serde_json::Value {
    serde_json::json!({
        "command": SENTRUX_MCP_COMMAND,
        "args": [SENTRUX_MCP_ARG],
        "enabled": true,
        "supports_parallel_tool_calls": true
    })
}

fn reliquary_mcp_paths(config_dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = config_dir.join("reliquary");
    (dir.join("workspace.rel"), dir.join("reliquary.cfg"))
}

fn reliquary_mcp_entry(rel_path: &Path, cfg_path: &Path) -> serde_json::Value {
    serde_json::json!({
        "command": RELIQUARY_MCP_COMMAND,
        "args": [
            "mcp",
            "--rel",
            rel_path.to_string_lossy(),
            "--config",
            cfg_path.to_string_lossy()
        ],
        "enabled": true,
        "supports_parallel_tool_calls": false
    })
}

fn unreal_mcp_entry() -> serde_json::Value {
    serde_json::json!({
        "url": UNREAL_MCP_URL,
        "enabled": true,
        "supports_parallel_tool_calls": false,
        "keepalive_interval": 10
    })
}

fn update_yaml_mcp_server(
    config_dir: &Path,
    name: &str,
    command: Option<String>,
    url: Option<String>,
    supports_parallel_tool_calls: bool,
    keepalive_interval: Option<u64>,
    remove: bool,
) -> Result<(), hermes_core::AgentError> {
    let cfg_path = config_dir.join("config.yaml");
    let (mut cfg, edit) = hermes_config::UserConfigEdit::open(&cfg_path)
        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
    cfg.mcp_servers.retain(|entry| entry.name != name);
    if !remove {
        cfg.mcp_servers.push(hermes_config::McpServerEntry {
            name: name.to_string(),
            command,
            stdio_mode: None,
            modern_http: None,
            url,
            // Re-adding a server redefines it: headers written for its old
            // target are not carried to a new one.
            headers: Default::default(),
            supports_parallel_tool_calls,
            keepalive_interval,
            allowed_tools: None,
            denied_tools: Vec::new(),
        });
        cfg.mcp_servers.sort_by(|a, b| a.name.cmp(&b.name));
    }
    edit.save(&cfg)
        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))
}

fn upsert_sentrux_mcp_profile(config_dir: &Path) -> Result<bool, hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let mut servers: serde_json::Value = if mcp_config_path.exists() {
        let content = std::fs::read_to_string(&mcp_config_path)
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
        serde_json::from_str(&content).unwrap_or(serde_json::json!({}))
    } else {
        serde_json::json!({})
    };
    if let Some(obj) = servers.as_object_mut() {
        obj.insert(SENTRUX_MCP_SERVER_NAME.to_string(), sentrux_entry());
    }
    let json = serde_json::to_string_pretty(&servers)
        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
    std::fs::write(&mcp_config_path, json)
        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    update_yaml_mcp_server(
        config_dir,
        SENTRUX_MCP_SERVER_NAME,
        Some(format!("{SENTRUX_MCP_COMMAND} {SENTRUX_MCP_ARG}")),
        None,
        true,
        None,
        false,
    )?;
    Ok(command_on_path(SENTRUX_MCP_COMMAND))
}

type RawMcpServersObject = (String, serde_json::Map<String, serde_json::Value>);

fn read_mcp_servers_object(
    mcp_config_path: &Path,
) -> Result<Option<RawMcpServersObject>, hermes_core::AgentError> {
    let content = match std::fs::read_to_string(mcp_config_path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(hermes_core::AgentError::Io(e.to_string())),
    };
    let parsed: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| hermes_core::AgentError::Config(format!("invalid mcp_servers.json: {e}")))?;
    match parsed {
        serde_json::Value::Object(map) => Ok(Some((content, map))),
        _ => Err(hermes_core::AgentError::Config(
            "mcp_servers.json root must be a JSON object".into(),
        )),
    }
}

fn write_mcp_servers_with_yaml_rollback(
    mcp_config_path: &Path,
    previous: Option<&str>,
    servers: &serde_json::Map<String, serde_json::Value>,
    update_yaml: impl FnOnce() -> Result<(), hermes_core::AgentError>,
) -> Result<(), hermes_core::AgentError> {
    let json = serde_json::to_string_pretty(&serde_json::Value::Object(servers.clone()))
        .expect("serializing JSON object cannot fail");
    std::fs::write(mcp_config_path, json)
        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    if let Err(err) = update_yaml() {
        let rollback = match previous {
            Some(raw) => std::fs::write(mcp_config_path, raw),
            None => std::fs::remove_file(mcp_config_path),
        };
        if let Err(rb_err) = rollback {
            return Err(hermes_core::AgentError::Io(format!(
                "{err} (and failed to restore mcp_servers.json: {rb_err})"
            )));
        }
        return Err(err);
    }
    Ok(())
}

fn upsert_reliquary_mcp_profile(config_dir: &Path) -> Result<bool, hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let (rel_path, cfg_path) = reliquary_mcp_paths(config_dir);
    let rel_str = rel_path.to_string_lossy();
    let cfg_str = cfg_path.to_string_lossy();
    if rel_str.chars().any(char::is_whitespace) || cfg_str.chars().any(char::is_whitespace) {
        return Err(hermes_core::AgentError::Config(
            "Reliquary MCP paths cannot contain whitespace because config.yaml splits command strings on whitespace; use a whitespace-free HERMES_HOME or configure mcp_servers.json directly".into(),
        ));
    }
    let (previous, mut servers) = match read_mcp_servers_object(&mcp_config_path)? {
        Some((raw, map)) => (Some(raw), map),
        None => (None, serde_json::Map::new()),
    };
    servers.insert(
        RELIQUARY_MCP_SERVER_NAME.to_string(),
        reliquary_mcp_entry(&rel_path, &cfg_path),
    );
    write_mcp_servers_with_yaml_rollback(&mcp_config_path, previous.as_deref(), &servers, || {
        update_yaml_mcp_server(
            config_dir,
            RELIQUARY_MCP_SERVER_NAME,
            Some(format!(
                "{RELIQUARY_MCP_COMMAND} mcp --rel {rel_str} --config {cfg_str}"
            )),
            None,
            false,
            None,
            false,
        )
    })?;
    Ok(command_on_path(RELIQUARY_MCP_COMMAND))
}

fn upsert_unreal_mcp_profile(config_dir: &Path) -> Result<(), hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let mut servers: serde_json::Value = if mcp_config_path.exists() {
        let content = std::fs::read_to_string(&mcp_config_path)
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
        serde_json::from_str(&content).unwrap_or(serde_json::json!({}))
    } else {
        serde_json::json!({})
    };
    if let Some(obj) = servers.as_object_mut() {
        obj.insert(UNREAL_MCP_SERVER_NAME.to_string(), unreal_mcp_entry());
    }
    let json = serde_json::to_string_pretty(&servers)
        .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
    std::fs::write(&mcp_config_path, json)
        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    update_yaml_mcp_server(
        config_dir,
        UNREAL_MCP_SERVER_NAME,
        None,
        Some(UNREAL_MCP_URL.to_string()),
        false,
        Some(10),
        false,
    )
}

fn remove_sentrux_mcp_profile(config_dir: &Path) -> Result<(), hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    if mcp_config_path.exists() {
        let content = std::fs::read_to_string(&mcp_config_path)
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
        let mut servers: serde_json::Value =
            serde_json::from_str(&content).unwrap_or(serde_json::json!({}));
        if let Some(obj) = servers.as_object_mut() {
            obj.remove(SENTRUX_MCP_SERVER_NAME);
        }
        let json = serde_json::to_string_pretty(&servers)
            .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
        std::fs::write(&mcp_config_path, json)
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    }
    update_yaml_mcp_server(
        config_dir,
        SENTRUX_MCP_SERVER_NAME,
        None,
        None,
        false,
        None,
        true,
    )
}

fn remove_reliquary_mcp_profile(config_dir: &Path) -> Result<(), hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    if let Some((previous, mut servers)) = read_mcp_servers_object(&mcp_config_path)? {
        servers.remove(RELIQUARY_MCP_SERVER_NAME);
        return write_mcp_servers_with_yaml_rollback(
            &mcp_config_path,
            Some(&previous),
            &servers,
            || {
                update_yaml_mcp_server(
                    config_dir,
                    RELIQUARY_MCP_SERVER_NAME,
                    None,
                    None,
                    false,
                    None,
                    true,
                )
            },
        );
    }
    update_yaml_mcp_server(
        config_dir,
        RELIQUARY_MCP_SERVER_NAME,
        None,
        None,
        false,
        None,
        true,
    )
}

fn remove_unreal_mcp_profile(config_dir: &Path) -> Result<(), hermes_core::AgentError> {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    if mcp_config_path.exists() {
        let content = std::fs::read_to_string(&mcp_config_path)
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
        let mut servers: serde_json::Value =
            serde_json::from_str(&content).unwrap_or(serde_json::json!({}));
        if let Some(obj) = servers.as_object_mut() {
            obj.remove(UNREAL_MCP_SERVER_NAME);
        }
        let json = serde_json::to_string_pretty(&servers)
            .map_err(|e| hermes_core::AgentError::Config(e.to_string()))?;
        std::fs::write(&mcp_config_path, json)
            .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    }
    update_yaml_mcp_server(
        config_dir,
        UNREAL_MCP_SERVER_NAME,
        None,
        None,
        false,
        None,
        true,
    )
}

fn sentrux_mcp_status(config_dir: &Path) -> (bool, bool, bool) {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let from_json = std::fs::read_to_string(&mcp_config_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get(SENTRUX_MCP_SERVER_NAME).cloned())
        .is_some();
    let from_yaml = hermes_config::load_user_config_file(&config_dir.join("config.yaml"))
        .ok()
        .map(|cfg| {
            cfg.mcp_servers
                .iter()
                .any(|entry| entry.name == SENTRUX_MCP_SERVER_NAME)
        })
        .unwrap_or(false);
    (command_on_path(SENTRUX_MCP_COMMAND), from_json, from_yaml)
}

fn reliquary_mcp_status(config_dir: &Path) -> (bool, &'static str, &'static str) {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let json_status = match read_mcp_servers_object(&mcp_config_path) {
        Ok(Some((_, map))) if map.contains_key(RELIQUARY_MCP_SERVER_NAME) => "yes",
        Ok(_) => "no",
        Err(_) => "error",
    };
    let yaml_path = config_dir.join("config.yaml");
    let yaml_status = match std::fs::read_to_string(&yaml_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "no",
        Err(_) => "error",
        Ok(_) => match hermes_config::load_user_config_file(&yaml_path) {
            Ok(cfg)
                if cfg
                    .mcp_servers
                    .iter()
                    .any(|entry| entry.name == RELIQUARY_MCP_SERVER_NAME) =>
            {
                "yes"
            }
            Ok(_) => "no",
            Err(_) => "error",
        },
    };
    (
        command_on_path(RELIQUARY_MCP_COMMAND),
        json_status,
        yaml_status,
    )
}

fn unreal_mcp_status(config_dir: &Path) -> (bool, bool) {
    let mcp_config_path = config_dir.join("mcp_servers.json");
    let from_json = std::fs::read_to_string(&mcp_config_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get(UNREAL_MCP_SERVER_NAME).cloned())
        .is_some();
    let from_yaml = hermes_config::load_user_config_file(&config_dir.join("config.yaml"))
        .ok()
        .map(|cfg| {
            cfg.mcp_servers
                .iter()
                .any(|entry| entry.name == UNREAL_MCP_SERVER_NAME)
        })
        .unwrap_or(false);
    (from_json, from_yaml)
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "mcp_commands_coverage_gen.rs"]
mod coverage_gen_commands_command_cli_plugins_memory_mcp_mcp_commands;
