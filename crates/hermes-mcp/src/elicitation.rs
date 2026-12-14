//! MCP form elicitation: a server's `elicitation/create` request asks the
//! person using the client for a few values.
//!
//! A client declares the capability only when an [`ElicitationCallback`] is
//! installed, and one belongs only where a person can answer. Requests are
//! held to the specification's restricted schema (a flat object of primitive
//! fields), fields that look like secrets are refused, and an accepted answer
//! is checked against the request before it is sent back.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::boundary::sanitize_model_text;

/// How long a person has to answer before the request is cancelled. It is
/// shorter than the default `tools/call` timeout, so a server still hears
/// `cancel` within the call that asked.
pub const ELICITATION_TIMEOUT_SECS: u64 = 120;

/// Asks a person to answer one request. Install one only where a person can
/// answer: its presence makes the client declare the capability.
pub type ElicitationCallback = Arc<
    dyn Fn(ElicitationRequest) -> Pin<Box<dyn Future<Output = ElicitationResponse> + Send>>
        + Send
        + Sync,
>;

/// A person's answer to one request.
#[derive(Debug, Clone, PartialEq)]
pub enum ElicitationResponse {
    /// The person submitted these values.
    Accept(Map<String, Value>),
    /// The person refused.
    Decline,
    /// The person dismissed the request without choosing, or it timed out.
    Cancel,
}

impl ElicitationResponse {
    pub(crate) fn into_result(self) -> Value {
        match self {
            Self::Accept(content) => json!({"action": "accept", "content": content}),
            Self::Decline => json!({"action": "decline"}),
            Self::Cancel => json!({"action": "cancel"}),
        }
    }
}

/// One `elicitation/create` request, checked and ready to show.
#[derive(Debug, Clone, PartialEq)]
pub struct ElicitationRequest {
    /// The server's configured name, never a name the server supplies.
    pub server_name: String,
    pub message: String,
    pub fields: Vec<ElicitationField>,
}

/// One requested value.
#[derive(Debug, Clone, PartialEq)]
pub struct ElicitationField {
    /// The property name the answer is sent under, exactly as requested.
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub required: bool,
    pub default: Option<Value>,
    pub kind: FieldKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    Text {
        min_length: Option<u64>,
        max_length: Option<u64>,
        format: Option<TextFormat>,
        pattern: Option<String>,
    },
    Number {
        integer: bool,
        minimum: Option<f64>,
        maximum: Option<f64>,
    },
    Boolean,
    Choice(Vec<ChoiceOption>),
    MultiChoice {
        options: Vec<ChoiceOption>,
        min_items: Option<u64>,
        max_items: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceOption {
    /// The value sent back.
    pub value: String,
    /// The text shown for it.
    pub label: String,
}

/// The string formats the specification allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Email,
    Uri,
    Date,
    DateTime,
}

impl TextFormat {
    pub fn name(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Uri => "uri",
            Self::Date => "date",
            Self::DateTime => "date-time",
        }
    }

    fn matches(self, text: &str) -> bool {
        if text.is_empty() || text.chars().any(char::is_whitespace) {
            return false;
        }
        match self {
            Self::Email => text.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty()
                    && !domain.contains('@')
                    && domain
                        .char_indices()
                        .any(|(i, c)| c == '.' && i > 0 && i + 1 < domain.len())
            }),
            Self::Uri => text.split_once(':').is_some_and(|(scheme, rest)| {
                scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                    && scheme
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
                    && !rest.is_empty()
            }),
            Self::Date => valid_date(text),
            Self::DateTime => text
                .split_once(['T', 't'])
                .is_some_and(|(date, time)| valid_date(date) && valid_time(time)),
        }
    }
}

/// A run of ASCII digits as a number.
fn digits(text: &str) -> Option<u32> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// An RFC 3339 `full-date`, such as `2026-02-28`.
fn valid_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    // With dashes at 4 and 7, every slice below falls between characters.
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let (Some(year), Some(month), Some(day)) =
        (digits(&text[..4]), digits(&text[5..7]), digits(&text[8..]))
    else {
        return false;
    };
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    (1..=days).contains(&day)
}

/// An RFC 3339 `full-time`, such as `09:30:00.5+10:00`.
fn valid_time(text: &str) -> bool {
    if !text.is_ascii() {
        return false;
    }
    let below = |text: &str, limit: u32| digits(text).is_some_and(|n| n < limit);
    let (clock, offset_ok) = match text.strip_suffix(['Z', 'z']) {
        Some(clock) => (clock, true),
        None => match text.len().checked_sub(6).map(|at| text.split_at(at)) {
            Some((clock, offset)) => {
                let offset_ok = offset.starts_with(['+', '-'])
                    && offset.as_bytes()[3] == b':'
                    && below(&offset[1..3], 24)
                    && below(&offset[4..], 60);
                (clock, offset_ok)
            }
            None => return false,
        },
    };
    let (hms, fraction) = clock.split_at(clock.len().min(8));
    offset_ok
        && hms.len() == 8
        && hms.as_bytes()[2] == b':'
        && hms.as_bytes()[5] == b':'
        && below(&hms[..2], 24)
        && below(&hms[3..5], 60)
        && below(&hms[6..], 61)
        && (fraction.is_empty()
            || fraction.strip_prefix('.').is_some_and(|fraction| {
                !fraction.is_empty() && fraction.bytes().all(|b| b.is_ascii_digit())
            }))
}

impl ElicitationRequest {
    /// Check an accepted answer: no unrequested fields, every required field
    /// present, and every value valid for its field.
    pub fn check_answer(&self, content: &Map<String, Value>) -> Result<(), String> {
        if let Some(name) = content
            .keys()
            .find(|name| !self.fields.iter().any(|field| &field.name == *name))
        {
            return Err(format!("'{name}' was not requested"));
        }
        for field in &self.fields {
            match content.get(&field.name) {
                Some(value) => field
                    .check(value)
                    .map_err(|err| format!("'{}' {err}", field.name))?,
                None if field.required => return Err(format!("'{}' is required", field.name)),
                None => {}
            }
        }
        Ok(())
    }
}

impl ElicitationField {
    /// The text to show for this field: its title, else its name.
    pub fn label(&self) -> String {
        self.title
            .clone()
            .unwrap_or_else(|| sanitize_model_text(&self.name))
    }

    /// Check one value against this field's type and limits.
    pub fn check(&self, value: &Value) -> Result<(), String> {
        match &self.kind {
            FieldKind::Text {
                min_length,
                max_length,
                format,
                pattern,
            } => {
                let text = value.as_str().ok_or("must be text")?;
                let length = text.chars().count() as u64;
                if let Some(min) = min_length.filter(|min| length < *min) {
                    return Err(format!("must be at least {min} characters"));
                }
                if let Some(max) = max_length.filter(|max| length > *max) {
                    return Err(format!("must be at most {max} characters"));
                }
                if let Some(format) = format.filter(|format| !format.matches(text)) {
                    return Err(format!("is not a valid {}", format.name()));
                }
                if let Some(pattern) = pattern
                    .as_deref()
                    .filter(|pattern| !regex::Regex::new(pattern).is_ok_and(|re| re.is_match(text)))
                {
                    return Err(format!("does not match the pattern {pattern}"));
                }
            }
            FieldKind::Number {
                integer,
                minimum,
                maximum,
            } => {
                let number = value.as_f64().ok_or("must be a number")?;
                if *integer && number.fract() != 0.0 {
                    return Err("must be a whole number".into());
                }
                if let Some(min) = minimum.filter(|min| number < *min) {
                    return Err(format!("must be at least {min}"));
                }
                if let Some(max) = maximum.filter(|max| number > *max) {
                    return Err(format!("must be at most {max}"));
                }
            }
            FieldKind::Boolean => {
                value.as_bool().ok_or("must be yes or no")?;
            }
            FieldKind::Choice(options) => {
                value
                    .as_str()
                    .filter(|value| options.iter().any(|option| option.value == *value))
                    .ok_or("is not one of the choices")?;
            }
            FieldKind::MultiChoice {
                options,
                min_items,
                max_items,
            } => {
                let picked = value.as_array().ok_or("must be a list of choices")?;
                if !picked.iter().all(|item| {
                    item.as_str()
                        .is_some_and(|item| options.iter().any(|option| option.value == item))
                }) {
                    return Err("includes something that is not one of the choices".into());
                }
                let count = picked.len() as u64;
                if let Some(min) = min_items.filter(|min| count < *min) {
                    return Err(format!("needs at least {min} choices"));
                }
                if let Some(max) = max_items.filter(|max| count > *max) {
                    return Err(format!("allows at most {max} choices"));
                }
            }
        }
        Ok(())
    }

    /// Read one typed answer. A blank answer takes the default, if any, and
    /// is otherwise an error for a required field and no value for others.
    /// A choice may be given by its number, value or label; several choices
    /// are separated by commas.
    pub fn parse_answer(&self, text: &str) -> Result<Option<Value>, String> {
        let text = text.trim();
        if text.is_empty() {
            return match (&self.default, self.required) {
                (Some(default), _) => Ok(Some(default.clone())),
                (None, true) => Err("an answer is required".into()),
                (None, false) => Ok(None),
            };
        }
        let value = match &self.kind {
            FieldKind::Text { .. } => Value::String(text.to_string()),
            FieldKind::Number { integer: true, .. } => text
                .parse::<i64>()
                .map(Value::from)
                .map_err(|_| format!("'{text}' is not a whole number"))?,
            FieldKind::Number { .. } => text
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .ok_or_else(|| format!("'{text}' is not a number"))?,
            FieldKind::Boolean => match text.to_ascii_lowercase().as_str() {
                "y" | "yes" | "true" => Value::Bool(true),
                "n" | "no" | "false" => Value::Bool(false),
                _ => return Err(format!("'{text}' is not yes or no")),
            },
            FieldKind::Choice(options) => Value::String(pick(options, text)?.value.clone()),
            FieldKind::MultiChoice { options, .. } => Value::Array(
                text.split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(|part| {
                        pick(options, part).map(|option| Value::String(option.value.clone()))
                    })
                    .collect::<Result<_, _>>()?,
            ),
        };
        self.check(&value)?;
        Ok(Some(value))
    }
}

fn pick<'a>(options: &'a [ChoiceOption], text: &str) -> Result<&'a ChoiceOption, String> {
    let by_number = || {
        text.parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| options.get(i))
    };
    options
        .iter()
        .find(|option| option.value == text)
        .or_else(by_number)
        .or_else(|| {
            options.iter().find(|option| {
                option.label.eq_ignore_ascii_case(text) || option.value.eq_ignore_ascii_case(text)
            })
        })
        .ok_or_else(|| format!("'{text}' is not one of the choices"))
}

/// Words that mark a field as a secret, matched against each word of a
/// field's name and title and against each pair of adjacent words.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "passcode",
    "secret",
    "token",
    "apikey",
    "accesskey",
    "privatekey",
    "secretkey",
    "credential",
    "credentials",
    "otp",
    "cvv",
    "cvc",
    "cardnumber",
];

/// Whether `text` names a secret, such as `password`, `apiKey` or
/// `x-auth-token`.
fn looks_secret(text: &str) -> bool {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut previous_lower = false;
    for c in text.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && previous_lower) {
            words.push(std::mem::take(&mut word));
        }
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        }
        previous_lower = c.is_lowercase() || c.is_numeric();
    }
    words.push(word);
    words.retain(|word| !word.is_empty());
    let pairs = words.windows(2).map(|pair| pair.concat());
    words
        .iter()
        .cloned()
        .chain(pairs)
        .any(|word| SECRET_WORDS.contains(&word.as_str()))
}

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
    let options = if let Some(values) = map.get("enum") {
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
            .collect::<Result<Vec<_>, String>>()?
    } else {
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
            .collect::<Result<Vec<_>, String>>()?
    };
    if options.is_empty() {
        return Err(format!("{what} offers no choices"));
    }
    Ok(options)
}

fn parse_field(name: &str, spec: &Value, required: bool) -> Result<ElicitationField, String> {
    let what = format!("property '{}'", sanitize_model_text(name));
    let spec = spec
        .as_object()
        .ok_or_else(|| format!("{what} must be a schema object"))?;
    let title = text_of(spec, "title", &what)?;
    if looks_secret(name)
        || title.as_deref().is_some_and(looks_secret)
        || spec.get("format").and_then(Value::as_str) == Some("password")
    {
        return Err(format!(
            "{what} looks like a secret; form elicitation must not ask for passwords, tokens or keys"
        ));
    }
    let kind = match spec.get("type").and_then(Value::as_str) {
        Some("string") => {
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
                &what,
            )?;
            if spec.contains_key("enum") || spec.contains_key("oneOf") {
                FieldKind::Choice(options_of(spec, "oneOf", &what)?)
            } else {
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
                let pattern = text_of(spec, "pattern", &what)?;
                if let Some(Err(err)) = pattern.as_deref().map(regex::Regex::new) {
                    return Err(format!("{what} has an unusable pattern: {err}"));
                }
                FieldKind::Text {
                    min_length: count_of(spec, "minLength", &what)?,
                    max_length: count_of(spec, "maxLength", &what)?,
                    format,
                    pattern,
                }
            }
        }
        Some(kind @ ("number" | "integer")) => {
            check_keys(spec, &["minimum", "maximum"], &what)?;
            FieldKind::Number {
                integer: kind == "integer",
                minimum: number_of(spec, "minimum", &what)?,
                maximum: number_of(spec, "maximum", &what)?,
            }
        }
        Some("boolean") => {
            check_keys(spec, &[], &what)?;
            FieldKind::Boolean
        }
        Some("array") => {
            check_keys(spec, &["items", "minItems", "maxItems"], &what)?;
            let items_what = format!("{what}.items");
            let items = spec
                .get("items")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{items_what} must be a schema object"))?;
            check_keys(items, &["enum", "enumNames", "anyOf"], &items_what)?;
            if items.get("type").is_some_and(|kind| kind != "string") {
                return Err(format!("{items_what} must be text choices"));
            }
            FieldKind::MultiChoice {
                options: options_of(items, "anyOf", &items_what)?,
                min_items: count_of(spec, "minItems", &what)?,
                max_items: count_of(spec, "maxItems", &what)?,
            }
        }
        _ => {
            return Err(format!(
                "{what} must have type string, number, integer, boolean or array"
            ))
        }
    };
    let field = ElicitationField {
        name: name.to_string(),
        title,
        description: text_of(spec, "description", &what)?,
        required,
        default: spec.get("default").cloned(),
        kind,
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

#[cfg(test)]
#[path = "elicitation_tests.rs"]
mod tests;
