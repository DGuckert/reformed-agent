use serde_json::{Map, Value};

use super::secret::looks_secret;
use super::{ChoiceOption, ElicitationField, ElicitationRequest, FieldKind, TextFormat};
use crate::boundary::sanitize_model_text;

const ANNOTATIONS: &[&str] = &["type", "title", "description", "default"];

fn check_keys(map: &Map<String, Value>, extra: &[&str], what: &str) -> Result<(), String> {
    match map
        .keys()
        .find(|key| !ANNOTATIONS.contains(&key.as_str()) && !extra.contains(&key.as_str()))
    {
        Some(key) => Err(format!(
            "{what} uses '{key}', which form elicitation does not allow"
        )),
        None => Ok(()),
    }
}

fn text_of(map: &Map<String, Value>, key: &str, what: &str) -> Result<Option<String>, String> {
    map.get(key)
        .map(|value| {
            value
                .as_str()
                .map(sanitize_model_text)
                .ok_or_else(|| format!("{what}.{key} must be text"))
        })
        .transpose()
}

/// Text checked against the person's answer exactly as the server sent it,
/// refused if it holds characters that cannot be shown.
fn exact_text_of(
    map: &Map<String, Value>,
    key: &str,
    what: &str,
) -> Result<Option<String>, String> {
    let text = map
        .get(key)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| format!("{what}.{key} must be text"))
        })
        .transpose()?;
    if text.is_some_and(|text| sanitize_model_text(text) != text) {
        return Err(format!("{what}.{key} has hidden or control characters"));
    }
    Ok(text.map(str::to_string))
}

fn count_of(map: &Map<String, Value>, key: &str, what: &str) -> Result<Option<u64>, String> {
    map.get(key)
        .map(|value| {
            value
                .as_u64()
                .ok_or_else(|| format!("{what}.{key} must be a whole number"))
        })
        .transpose()
}

fn number_of(map: &Map<String, Value>, key: &str, what: &str) -> Result<Option<f64>, String> {
    map.get(key)
        .map(|value| {
            value
                .as_f64()
                .ok_or_else(|| format!("{what}.{key} must be a number"))
        })
        .transpose()
}

/// The choices in `map`: plain `enum` values, labelled by `enumNames` when
/// given, else the `const`/`title` entries under `titled`.
fn options_of(
    map: &Map<String, Value>,
    titled: &str,
    what: &str,
) -> Result<Vec<ChoiceOption>, String> {
    let options = match map.get("enum") {
        Some(values) => enum_options(map, values, what)?,
        None => titled_options(map, titled, what)?,
    };
    if options.is_empty() {
        return Err(format!("{what} offers no choices"));
    }
    Ok(options)
}

fn enum_options(
    map: &Map<String, Value>,
    values: &Value,
    what: &str,
) -> Result<Vec<ChoiceOption>, String> {
    let values = values
        .as_array()
        .ok_or_else(|| format!("{what}.enum must be a list"))?;
    let names = match map.get("enumNames") {
        None => None,
        Some(Value::Array(names)) if names.len() == values.len() => Some(names),
        Some(_) => return Err(format!("{what}.enumNames must name each enum value")),
    };
    values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let value = value
                .as_str()
                .ok_or_else(|| format!("{what}.enum values must be text"))?;
            let label = match names {
                Some(names) => names[i]
                    .as_str()
                    .ok_or_else(|| format!("{what}.enumNames must be text"))?,
                None => value,
            };
            Ok(ChoiceOption {
                value: value.to_string(),
                label: sanitize_model_text(label),
            })
        })
        .collect()
}

fn titled_options(
    map: &Map<String, Value>,
    titled: &str,
    what: &str,
) -> Result<Vec<ChoiceOption>, String> {
    map.get(titled)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{what}.{titled} must be a list"))?
        .iter()
        .map(|choice| {
            let choice = choice
                .as_object()
                .ok_or_else(|| format!("{what}.{titled} entries must be objects"))?;
            check_keys(choice, &["const"], &format!("{what}.{titled}"))?;
            let value = choice
                .get("const")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{what}.{titled} entries need a text const"))?;
            let label = text_of(choice, "title", what)?;
            Ok(ChoiceOption {
                value: value.to_string(),
                label: label.unwrap_or_else(|| sanitize_model_text(value)),
            })
        })
        .collect()
}

fn text_kind(spec: &Map<String, Value>, what: &str) -> Result<FieldKind, String> {
    let format = match spec.get("format") {
        None => None,
        Some(format) => Some(
            [
                TextFormat::Email,
                TextFormat::Uri,
                TextFormat::Date,
                TextFormat::DateTime,
            ]
            .into_iter()
            .find(|known| format.as_str() == Some(known.name()))
            .ok_or_else(|| format!("{what} has an unsupported format {format}"))?,
        ),
    };
    let pattern = exact_text_of(spec, "pattern", what)?;
    if let Some(Err(err)) = pattern.as_deref().map(regex::Regex::new) {
        return Err(format!("{what} has an unusable pattern: {err}"));
    }
    Ok(FieldKind::Text {
        min_length: count_of(spec, "minLength", what)?,
        max_length: count_of(spec, "maxLength", what)?,
        format,
        pattern,
    })
}

fn string_kind(spec: &Map<String, Value>, what: &str) -> Result<FieldKind, String> {
    check_keys(
        spec,
        &[
            "minLength",
            "maxLength",
            "pattern",
            "format",
            "enum",
            "enumNames",
            "oneOf",
        ],
        what,
    )?;
    if spec.contains_key("enum") || spec.contains_key("oneOf") {
        Ok(FieldKind::Choice(options_of(spec, "oneOf", what)?))
    } else {
        text_kind(spec, what)
    }
}

fn array_kind(spec: &Map<String, Value>, what: &str) -> Result<FieldKind, String> {
    check_keys(spec, &["items", "minItems", "maxItems"], what)?;
    let items_what = format!("{what}.items");
    let items = spec
        .get("items")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{items_what} must be a schema object"))?;
    check_keys(items, &["enum", "enumNames", "anyOf"], &items_what)?;
    if items.get("type").is_some_and(|kind| kind != "string") {
        return Err(format!("{items_what} must be text choices"));
    }
    Ok(FieldKind::MultiChoice {
        options: options_of(items, "anyOf", &items_what)?,
        min_items: count_of(spec, "minItems", what)?,
        max_items: count_of(spec, "maxItems", what)?,
    })
}

fn kind_of(spec: &Map<String, Value>, what: &str) -> Result<FieldKind, String> {
    match spec.get("type").and_then(Value::as_str) {
        Some("string") => string_kind(spec, what),
        Some(kind @ ("number" | "integer")) => {
            check_keys(spec, &["minimum", "maximum"], what)?;
            Ok(FieldKind::Number {
                integer: kind == "integer",
                minimum: number_of(spec, "minimum", what)?,
                maximum: number_of(spec, "maximum", what)?,
            })
        }
        Some("boolean") => {
            check_keys(spec, &[], what)?;
            Ok(FieldKind::Boolean)
        }
        Some("array") => array_kind(spec, what),
        _ => Err(format!(
            "{what} must have type string, number, integer, boolean or array"
        )),
    }
}

fn parse_field(name: &str, spec: &Value, required: bool) -> Result<ElicitationField, String> {
    let what = format!("property '{}'", sanitize_model_text(name));
    let spec = spec
        .as_object()
        .ok_or_else(|| format!("{what} must be a schema object"))?;
    let title = text_of(spec, "title", &what)?;
    let description = text_of(spec, "description", &what)?;
    if [Some(name), title.as_deref(), description.as_deref()]
        .into_iter()
        .flatten()
        .any(looks_secret)
        || spec.get("format").and_then(Value::as_str) == Some("password")
    {
        return Err(format!(
            "{what} looks like a secret; form elicitation must not ask for passwords, tokens or keys"
        ));
    }
    let field = ElicitationField {
        name: name.to_string(),
        title,
        description,
        required,
        default: spec.get("default").cloned(),
        kind: kind_of(spec, &what)?,
    };
    if let Some(default) = &field.default {
        field
            .check(default)
            .map_err(|err| format!("{what} has a default that {err}"))?;
    }
    Ok(field)
}

/// Read `elicitation/create` params from `server_name` into a request,
/// refusing a schema outside the restricted form and any field that looks
/// like a secret.
pub(crate) fn parse_request(
    server_name: &str,
    params: &Value,
) -> Result<ElicitationRequest, String> {
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .ok_or("the request has no message")?;
    let schema = params
        .get("requestedSchema")
        .and_then(Value::as_object)
        .ok_or("the request has no requestedSchema object")?;
    let what = "requestedSchema";
    check_keys(schema, &["$schema", "properties", "required"], what)?;
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err("requestedSchema must have type object".into());
    }
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or("requestedSchema.properties must be an object")?;
    let required = match schema.get("required") {
        None => Vec::new(),
        Some(Value::Array(names)) => names
            .iter()
            .map(|name| {
                name.as_str()
                    .filter(|name| properties.contains_key(*name))
                    .ok_or_else(|| {
                        format!("requestedSchema.required names {name}, which is not a property")
                    })
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("requestedSchema.required must be a list".into()),
    };
    let fields = properties
        .iter()
        .map(|(name, spec)| parse_field(name, spec, required.contains(&name.as_str())))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ElicitationRequest {
        server_name: server_name.to_string(),
        message: sanitize_model_text(message),
        fields,
    })
}
