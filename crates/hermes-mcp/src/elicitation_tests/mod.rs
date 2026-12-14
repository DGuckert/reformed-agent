use super::*;

mod answers;
mod schema;
mod values;

fn request(schema: Value) -> Result<ElicitationRequest, String> {
    parse_request(
        "notes",
        &json!({"message": "Book a table", "requestedSchema": schema}),
    )
}

fn one_field(spec: Value) -> Result<ElicitationField, String> {
    request(json!({"type": "object", "properties": {"value": spec}}))
        .map(|mut request| request.fields.remove(0))
}

fn field(spec: Value) -> ElicitationField {
    one_field(spec).expect("valid field")
}

fn option(value: &str, label: &str) -> ChoiceOption {
    ChoiceOption {
        value: value.into(),
        label: label.into(),
    }
}

fn request_without_fields() -> ElicitationRequest {
    request(json!({"type": "object", "properties": {}})).expect("empty form")
}
