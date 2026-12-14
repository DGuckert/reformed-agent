use serde_json::{Map, Value};

use super::{ChoiceOption, ElicitationField, ElicitationRequest, FieldKind};
use crate::boundary::sanitize_model_text;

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
                check_length(text, *min_length, *max_length)?;
                if let Some(format) = format.filter(|format| !format.matches(text)) {
                    return Err(format!("is not a valid {}", format.name()));
                }
                match pattern.as_deref() {
                    Some(pattern)
                        if !regex::Regex::new(pattern).is_ok_and(|re| re.is_match(text)) =>
                    {
                        Err(format!("does not match the pattern {pattern}"))
                    }
                    _ => Ok(()),
                }
            }
            FieldKind::Number {
                integer,
                minimum,
                maximum,
            } => check_number(value, *integer, *minimum, *maximum),
            FieldKind::Boolean => value.as_bool().map(drop).ok_or("must be yes or no".into()),
            FieldKind::Choice(options) => value
                .as_str()
                .filter(|value| options.iter().any(|option| option.value == *value))
                .map(drop)
                .ok_or("is not one of the choices".into()),
            FieldKind::MultiChoice {
                options,
                min_items,
                max_items,
            } => check_picks(value, options, *min_items, *max_items),
        }
    }

    /// Read one typed answer. A blank answer takes the default, if any, and
    /// is otherwise an error for a required field and no value for others.
    /// A choice may be given by its menu number, value or label, in that
    /// order; several choices are separated by commas.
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
            FieldKind::Number { integer, .. } => number_answer(text, *integer)?,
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

fn number_answer(text: &str, integer: bool) -> Result<Value, String> {
    if integer {
        return text
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| format!("'{text}' is not a whole number"));
    }
    text.parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
        .map(Value::Number)
        .ok_or_else(|| format!("'{text}' is not a number"))
}

fn check_length(text: &str, min: Option<u64>, max: Option<u64>) -> Result<(), String> {
    let length = text.chars().count() as u64;
    if let Some(min) = min.filter(|min| length < *min) {
        return Err(format!("must be at least {min} characters"));
    }
    if let Some(max) = max.filter(|max| length > *max) {
        return Err(format!("must be at most {max} characters"));
    }
    Ok(())
}

fn check_number(
    value: &Value,
    integer: bool,
    minimum: Option<f64>,
    maximum: Option<f64>,
) -> Result<(), String> {
    let number = value.as_f64().ok_or("must be a number")?;
    if integer && number.fract() != 0.0 {
        return Err("must be a whole number".into());
    }
    if let Some(min) = minimum.filter(|min| number < *min) {
        return Err(format!("must be at least {min}"));
    }
    if let Some(max) = maximum.filter(|max| number > *max) {
        return Err(format!("must be at most {max}"));
    }
    Ok(())
}

fn check_picks(
    value: &Value,
    options: &[ChoiceOption],
    min_items: Option<u64>,
    max_items: Option<u64>,
) -> Result<(), String> {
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
    Ok(())
}

/// The choice `text` names: the menu line with that number first, as the
/// person reads the menu, then a value, then a label or value in any case.
fn pick<'a>(options: &'a [ChoiceOption], text: &str) -> Result<&'a ChoiceOption, String> {
    text.parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|i| options.get(i))
        .or_else(|| options.iter().find(|option| option.value == text))
        .or_else(|| {
            options.iter().find(|option| {
                option.label.eq_ignore_ascii_case(text) || option.value.eq_ignore_ascii_case(text)
            })
        })
        .ok_or_else(|| format!("'{text}' is not one of the choices"))
}
