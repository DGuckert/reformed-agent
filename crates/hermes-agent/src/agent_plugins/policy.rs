//! The Hermes extension's per-server policy in `plugin.json`:
//! `extensions."com.nousresearch.hermes".servers.<name>` with `trust`,
//! `timeout`, `costs`, `spend_limit` and `cost_unit`. `app`, `requires` and
//! `liveness` are accepted but not checked. A malformed policy fails the
//! package: a budget the author declared is never dropped whilst the server
//! still spends.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::Diagnostic;

pub(super) const HERMES_EXTENSION: &str = "com.nousresearch.hermes";
const DECLARATION_KEYS: [&str; 8] = [
    "app",
    "requires",
    "liveness",
    "trust",
    "timeout",
    "costs",
    "spend_limit",
    "cost_unit",
];
const DEFAULT_UNIT: &str = "credits";

/// What one call to a tool costs: a fixed amount, or a range.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCost {
    pub low: f64,
    pub high: f64,
    pub note: String,
}

/// What a package declares for one server.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerPolicy {
    /// `trust: untrusted`: the package asks for approval on every call.
    pub asks_approval: bool,
    /// Seconds to wait for a tool call; positive and finite.
    pub timeout: Option<f64>,
    pub costs: BTreeMap<String, ToolCost>,
    /// Zero for no limit.
    pub spend_limit: f64,
    pub cost_unit: String,
    /// `app`, `requires` or `liveness` is declared; none is checked.
    pub declares_app: bool,
}

impl Default for ServerPolicy {
    fn default() -> Self {
        Self {
            asks_approval: false,
            timeout: None,
            costs: BTreeMap::new(),
            spend_limit: 0.0,
            cost_unit: DEFAULT_UNIT.into(),
            declares_app: false,
        }
    }
}

impl ServerPolicy {
    /// Whether any call can cost something, so a budget has anything to count.
    pub fn has_costs(&self) -> bool {
        self.costs.values().any(|cost| cost.high > 0.0)
    }
}

/// The declared policy of each server named in `hermes` (the extension
/// object), which must each name an entry of `mcp.json`.
pub(super) fn server_policies(
    hermes: &Map<String, Value>,
    mcp_servers: &Map<String, Value>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<BTreeMap<String, ServerPolicy>, String> {
    let servers = match hermes.get("servers") {
        None => return Ok(BTreeMap::new()),
        Some(Value::Object(servers)) => servers,
        Some(_) => {
            return Err(format!(
                "extension '{HERMES_EXTENSION}'.servers must be an object"
            ))
        }
    };
    let mut policies = BTreeMap::new();
    for (name, raw) in servers {
        if !mcp_servers.contains_key(name) {
            return Err(format!(
                "server declaration '{name}' has no matching mcp.json server"
            ));
        }
        let raw = raw
            .as_object()
            .ok_or_else(|| format!("server declaration '{name}' must be an object"))?;
        let unknown: BTreeSet<&str> = raw
            .keys()
            .map(String::as_str)
            .filter(|key| !DECLARATION_KEYS.contains(key))
            .collect();
        if !unknown.is_empty() {
            diagnostics.push(Diagnostic {
                scope: format!("server:{name}"),
                message: format!(
                    "ignored unknown keys: {}",
                    unknown.into_iter().collect::<Vec<_>>().join(", ")
                ),
            });
        }
        policies.insert(name.clone(), policy(name, raw)?);
    }
    Ok(policies)
}

fn policy(name: &str, raw: &Map<String, Value>) -> Result<ServerPolicy, String> {
    let at = format!("server declaration '{name}'");
    let declares = |key: &str| raw.contains_key(key);
    if declares("liveness") && !declares("app") && !declares("requires") {
        return Err(format!("{at} has liveness without app or requires"));
    }
    if raw
        .get("liveness")
        .is_some_and(|liveness| !liveness.is_object())
    {
        return Err(format!("{at} liveness must be an object"));
    }
    let asks_approval = match raw.get("trust") {
        None => false,
        Some(value) => match value.as_str() {
            Some("untrusted") => true,
            Some("full") => false,
            _ => {
                return Err(format!(
                    "{at} trust must be 'untrusted' or 'full', not {value}"
                ))
            }
        },
    };
    // JSON numbers are finite, and `true` is not a number.
    let timeout = match raw.get("timeout") {
        None => None,
        Some(value) => Some(
            value
                .as_f64()
                .filter(|seconds| *seconds > 0.0)
                .ok_or_else(|| format!("{at} timeout must be positive seconds"))?,
        ),
    };
    let costs: BTreeMap<String, ToolCost> = match raw.get("costs") {
        None => BTreeMap::new(),
        Some(Value::Object(costs)) => costs
            .iter()
            .map(|(tool, cost)| {
                if tool.is_empty() {
                    return Err(format!("{at} costs keys must be non-empty MCP tool names"));
                }
                Ok((
                    tool.clone(),
                    parse_cost(cost, &format!("{at} cost of '{tool}'"))?,
                ))
            })
            .collect::<Result<_, String>>()?,
        Some(_) => {
            return Err(format!(
                "{at} costs must be an object mapping MCP tool names to costs"
            ))
        }
    };
    let spend_limit = match raw.get("spend_limit") {
        None => 0.0,
        Some(value) => number(value, &format!("{at} spend_limit"))?,
    };
    let cost_unit = match raw.get("cost_unit") {
        None => DEFAULT_UNIT.to_string(),
        Some(value) => value
            .as_str()
            .map(str::trim)
            .filter(|unit| !unit.is_empty() && unit.len() <= 32)
            .ok_or_else(|| format!("{at} cost_unit must be a short non-empty label, not {value}"))?
            .to_string(),
    };
    Ok(ServerPolicy {
        asks_approval,
        timeout,
        costs,
        spend_limit,
        cost_unit,
        declares_app: ["app", "requires", "liveness"].into_iter().any(declares),
    })
}

fn number(value: &Value, at: &str) -> Result<f64, String> {
    value
        .as_f64()
        .filter(|amount| *amount >= 0.0)
        .ok_or_else(|| format!("{at} must be a non-negative number, not {value}"))
}

/// A number, `[min, max]`, or `{"credits": number or range, "note": "..."}`.
fn parse_cost(value: &Value, at: &str) -> Result<ToolCost, String> {
    let (value, note) = match value {
        Value::Object(cost) => {
            let shape = cost.contains_key("credits")
                && cost.keys().all(|key| key == "credits" || key == "note");
            if !shape {
                return Err(format!(
                    "{at} must be a number, [min, max], or {{\"credits\": ..., \"note\": \"...\"}}"
                ));
            }
            let note = match cost.get("note") {
                None => "",
                Some(note) => note
                    .as_str()
                    .ok_or_else(|| format!("{at} note must be a string"))?,
            };
            (&cost["credits"], note.trim().to_string())
        }
        other => (other, String::new()),
    };
    if let Value::Array(range) = value {
        let [low, high] = range.as_slice() else {
            return Err(format!("{at} range must be [min, max]"));
        };
        let (low, high) = (number(low, at)?, number(high, at)?);
        if low > high {
            return Err(format!("{at} range must be [min, max] with min <= max"));
        }
        return Ok(ToolCost { low, high, note });
    }
    let amount = number(value, at)?;
    Ok(ToolCost {
        low: amount,
        high: amount,
        note,
    })
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
