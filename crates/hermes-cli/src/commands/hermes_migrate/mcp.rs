//! Convert Hermes' named MCP servers into the two files read by the Rust CLI.
//! Never include a parser diagnostic, a server name or a value in a report.

use super::{open_regular, present, Run};
use crate::mcp_config::parse_mcp_config_json;
use serde_yaml::{Mapping, Value};
use std::io::{self, Read};

const RECORDS: &str = "mcp_servers.json";
const CONFIG: &str = "config.yaml";

impl Run<'_> {
    pub(super) fn config(&mut self) -> io::Result<()> {
        let mut bytes = Vec::new();
        open_regular(&self.from.join(CONFIG))?
            .take(super::MAX_DOCUMENT_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > super::MAX_DOCUMENT_BYTES {
            self.problem("config.yaml: larger than 64 MiB".into());
            return Ok(());
        }
        let records = match convert(&mut bytes) {
            Ok(records) => records,
            Err(reason) => {
                self.problem(format!("config.yaml: {reason}"));
                return Ok(());
            }
        };
        let target = self.to.join(RECORDS);
        if records.is_some() && present(&target) {
            self.problem(
                "config.yaml: mcp_servers.json already exists. Use a new home or merge the server settings manually.".into(),
            );
            return Ok(());
        }
        if let Some(writer) = self.writer.as_deref_mut() {
            if let Some(json) = &records {
                writer.write_new(json.as_bytes(), &target)?;
            }
            writer.write_new(&bytes, &self.to.join(CONFIG))?;
        }
        let action = self.copied();
        self.line(if records.is_some() {
            format!("config.yaml: {action} with named mcp_servers as a list and launch settings in mcp_servers.json")
        } else {
            format!("config.yaml: {action}")
        });
        Ok(())
    }
}

/// Leave native configurations byte-identical. A map needs both a YAML entry
/// for discovery and a matching JSON record for arguments, environment and state.
fn convert(bytes: &mut Vec<u8>) -> Result<Option<String>, &'static str> {
    let mut yaml: Value = serde_yaml::from_slice(bytes).map_err(|_| "invalid YAML")?;
    let Some(servers) = yaml.get_mut("mcp_servers") else {
        return Ok(None);
    };
    let Value::Mapping(named) = servers else {
        return if servers.is_sequence() || servers.is_null() {
            Ok(None)
        } else {
            Err("mcp_servers must be a map or a list")
        };
    };
    let mut entries = Vec::with_capacity(named.len());
    let mut records = Mapping::new();
    for (name, server) in std::mem::take(named) {
        let (entry, record) = split_server(&name, server)?;
        entries.push(entry);
        records.insert(name, record);
    }
    *servers = Value::Sequence(entries);
    *bytes = serde_yaml::to_string(&yaml)
        .map_err(|_| "could not convert mcp_servers")?
        .into_bytes();
    if records.is_empty() {
        return Ok(None);
    }
    let json =
        serde_json::to_string_pretty(&records).map_err(|_| "invalid mcp_servers settings")?;
    // YAML expands references at load time, but JSON launch records do not.
    // A disagreement can even make the runtime ignore an enabled: false flag.
    if json.contains("${") {
        return Err("mcp_servers uses environment references outside HTTP headers. Configure those servers manually.");
    }
    parse_mcp_config_json(&json).map_err(|_| "invalid mcp_servers launch settings")?;
    Ok(Some(json))
}

fn split_server(name: &Value, mut server: Value) -> Result<(Value, Value), &'static str> {
    let Some(id) = name.as_str() else {
        return Err("mcp_servers names must be text");
    };
    if id.trim() != id || id.is_empty() || id == "servers" {
        return Err("mcp_servers has a blank, padded or reserved name");
    }
    let Some(fields) = server.as_mapping_mut() else {
        return Err("each mcp_servers entry must be a map");
    };
    if fields.get("enabled").is_some_and(|value| !value.is_bool()) {
        return Err("mcp_servers enabled must be true or false");
    }
    let http = fields.contains_key("url");
    if http == fields.contains_key("command") {
        return Err("each mcp_servers entry needs exactly one command or URL");
    }
    for key in fields.keys() {
        match key.as_str() {
            Some("enabled" | "supports_parallel_tool_calls" | "keepalive_interval") => (),
            Some("url" | "headers" | "modern_http") if http => (),
            Some("command" | "args" | "env" | "stdio_mode") if !http => (),
            _ => return Err(
                "mcp_servers has unsupported options. Review the server settings before importing.",
            ),
        }
    }
    let mut record = fields.clone();
    record.remove("headers");
    for key in ["args", "env", "enabled"] {
        fields.remove(key);
    }
    fields.insert(Value::from("name"), name.clone());
    serde_yaml::from_value::<hermes_config::McpServerEntry>(server.clone())
        .map_err(|_| "invalid mcp_servers connection settings")?;
    Ok((server, Value::Mapping(record)))
}
