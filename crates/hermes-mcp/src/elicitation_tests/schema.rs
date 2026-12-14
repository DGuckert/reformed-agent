use super::*;

fn booking() -> ElicitationRequest {
    parse_request(
        "notes",
        &json!({
            "message": "Book\u{202E} a table",
            "requestedSchema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "title": "Booking",
                "properties": {
                    "name": {"type": "string", "title": "Your name", "description": "As on\u{200B} the booking",
                             "minLength": 2, "maxLength": 20, "pattern": "^[A-Za-z ]+$"},
                    "email": {"type": "string", "format": "email", "default": "a@b.co"},
                    "seats": {"type": "integer", "minimum": 1, "maximum": 8},
                    "budget": {"type": "number", "minimum": 0.5},
                    "outside": {"type": "boolean", "default": false},
                    "size": {"type": "string", "enum": ["s", "l"], "enumNames": ["Small", "Large"]},
                    "room": {"type": "string", "oneOf": [{"const": "a", "title": "Atrium"}, {"const": "b"}]},
                    "extras": {"type": "array", "items": {"type": "string", "enum": ["bread", "water"]},
                               "minItems": 1, "maxItems": 2},
                    "courses": {"type": "array", "items": {"anyOf": [{"const": "e", "title": "Entree"}]}}
                },
                "required": ["name", "seats"]
            }
        }),
    )
    .expect("valid request")
}

fn by_name(name: &str) -> ElicitationField {
    booking()
        .fields
        .into_iter()
        .find(|field| field.name == name)
        .expect("field")
}

#[test]
fn a_restricted_schema_becomes_typed_fields() {
    let request = booking();
    assert_eq!(request.server_name, "notes");
    assert_eq!(request.message, "Book a table");
    assert_eq!(
        by_name("name"),
        ElicitationField {
            name: "name".into(),
            title: Some("Your name".into()),
            description: Some("As on the booking".into()),
            required: true,
            default: None,
            kind: FieldKind::Text {
                min_length: Some(2),
                max_length: Some(20),
                format: None,
                pattern: Some("^[A-Za-z ]+$".into()),
            },
        }
    );
    let email = by_name("email");
    assert_eq!(email.default, Some(json!("a@b.co")));
    assert!(!email.required);
    assert!(matches!(
        email.kind,
        FieldKind::Text {
            format: Some(TextFormat::Email),
            ..
        }
    ));
    assert_eq!(by_name("name").label(), "Your name");
    assert_eq!(by_name("seats").label(), "seats");
    assert!(request_without_fields().fields.is_empty());
}

#[test]
fn numbers_and_booleans_keep_their_limits() {
    assert_eq!(
        by_name("seats").kind,
        FieldKind::Number {
            integer: true,
            minimum: Some(1.0),
            maximum: Some(8.0)
        }
    );
    assert!(by_name("seats").required);
    assert_eq!(
        by_name("budget").kind,
        FieldKind::Number {
            integer: false,
            minimum: Some(0.5),
            maximum: None
        }
    );
    assert_eq!(by_name("outside").kind, FieldKind::Boolean);
}

#[test]
fn choices_keep_their_values_and_labels() {
    assert_eq!(
        by_name("size").kind,
        FieldKind::Choice(vec![option("s", "Small"), option("l", "Large")])
    );
    assert_eq!(
        by_name("room").kind,
        FieldKind::Choice(vec![option("a", "Atrium"), option("b", "b")])
    );
    assert_eq!(
        by_name("extras").kind,
        FieldKind::MultiChoice {
            options: vec![option("bread", "bread"), option("water", "water")],
            min_items: Some(1),
            max_items: Some(2),
        }
    );
    assert_eq!(
        by_name("courses").kind,
        FieldKind::MultiChoice {
            options: vec![option("e", "Entree")],
            min_items: None,
            max_items: None,
        }
    );
}

#[test]
fn values_sent_back_are_the_servers_exact_text() {
    let exact = "l\u{202E}g \u{200B}";
    for spec in [
        json!({"type": "string", "enum": [exact], "default": exact}),
        json!({"type": "string", "oneOf": [{"const": exact}], "default": exact}),
    ] {
        let choice = field(spec);
        assert_eq!(choice.kind, FieldKind::Choice(vec![option(exact, "lg ")]));
        for typed in ["1", ""] {
            let answer = choice.parse_answer(typed).unwrap().unwrap();
            let content = Map::from_iter([("value".to_string(), answer)]);
            let sent = ElicitationResponse::Accept(content).into_result();
            assert_eq!(
                sent["content"]["value"].as_str().unwrap().as_bytes(),
                exact.as_bytes()
            );
        }
    }
}

#[test]
fn requests_outside_the_restricted_form_are_refused() {
    let refused = |params: Value, expected: &str| {
        let err = parse_request("notes", &params).expect_err(expected);
        assert!(err.contains(expected), "{err} should mention {expected}");
    };
    refused(json!({}), "no message");
    refused(json!({"message": "m"}), "no requestedSchema");
    let schema = |schema: Value| json!({"message": "m", "requestedSchema": schema});
    refused(
        schema(json!({"type": "object", "properties": {}, "additionalProperties": false})),
        "uses 'additionalProperties'",
    );
    refused(
        schema(json!({"type": "array", "properties": {}})),
        "type object",
    );
    refused(schema(json!({"properties": {}})), "type object");
    refused(
        schema(json!({"type": "object"})),
        "properties must be an object",
    );
    let props = json!({"a": {"type": "string"}});
    refused(
        schema(json!({"type": "object", "properties": props, "required": "a"})),
        "required must be a list",
    );
    refused(
        schema(json!({"type": "object", "properties": props, "required": ["b"]})),
        "names \"b\", which is not a property",
    );
    refused(
        schema(json!({"type": "object", "properties": props, "required": [1]})),
        "names 1",
    );
}

fn refused(spec: Value, expected: &str) {
    let err = one_field(spec).expect_err(expected);
    assert!(err.contains(expected), "{err} should mention {expected}");
    assert!(err.starts_with("property 'value'"), "{err}");
}

#[test]
fn fields_outside_the_restricted_form_are_refused() {
    refused(json!(1), "must be a schema object");
    refused(json!({"type": "string", "title": 5}), "title must be text");
    refused(
        json!({"type": "string", "description": 5}),
        "description must be text",
    );
    refused(
        json!({"type": "object", "properties": {}}),
        "must have type string",
    );
    refused(json!({"title": "No type"}), "must have type string");
    refused(
        json!({"type": "string", "properties": {}}),
        "uses 'properties'",
    );
    refused(
        json!({"type": "string", "format": "phone"}),
        "unsupported format \"phone\"",
    );
    refused(
        json!({"type": "string", "format": 3}),
        "unsupported format 3",
    );
    refused(
        json!({"type": "string", "pattern": 5}),
        "pattern must be text",
    );
    refused(
        json!({"type": "string", "pattern": "("}),
        "unusable pattern",
    );
    refused(
        json!({"type": "string", "pattern": "^a\u{202E}b$"}),
        "pattern has hidden or control characters",
    );
    refused(
        json!({"type": "string", "minLength": -1}),
        "minLength must be a whole number",
    );
    refused(
        json!({"type": "string", "maxLength": 1.5}),
        "maxLength must be a whole number",
    );
    refused(
        json!({"type": "number", "multipleOf": 2}),
        "uses 'multipleOf'",
    );
}

#[test]
fn number_and_array_fields_outside_the_restricted_form_are_refused() {
    refused(
        json!({"type": "integer", "minimum": "1"}),
        "minimum must be a number",
    );
    refused(
        json!({"type": "number", "maximum": true}),
        "maximum must be a number",
    );
    refused(json!({"type": "boolean", "enum": [true]}), "uses 'enum'");
    refused(
        json!({"type": "array", "uniqueItems": true, "items": {"enum": ["a"]}}),
        "uses 'uniqueItems'",
    );
    refused(json!({"type": "array"}), "items must be a schema object");
    refused(
        json!({"type": "array", "items": {"type": "string", "enum": ["a"], "pattern": "x"}}),
        "items uses 'pattern'",
    );
    refused(
        json!({"type": "array", "items": {"type": "number", "enum": ["1"]}}),
        "items must be text choices",
    );
    refused(
        json!({"type": "array", "items": {"enum": ["a"]}, "minItems": "1"}),
        "minItems must be a whole number",
    );
    refused(
        json!({"type": "array", "items": {"enum": ["a"]}, "maxItems": -2}),
        "maxItems must be a whole number",
    );
    refused(
        json!({"type": "array", "items": {"type": "string"}}),
        "items.anyOf must be a list",
    );
    refused(
        json!({"type": "string", "enum": "a"}),
        "enum must be a list",
    );
    refused(
        json!({"type": "string", "enum": ["a", "b"], "enumNames": ["A"]}),
        "enumNames must name each enum value",
    );
}

#[test]
fn choice_fields_outside_the_restricted_form_are_refused() {
    refused(
        json!({"type": "string", "enum": ["a"], "enumNames": "A"}),
        "enumNames must name each enum value",
    );
    refused(
        json!({"type": "string", "enum": [1]}),
        "enum values must be text",
    );
    refused(
        json!({"type": "string", "enum": ["a"], "enumNames": [1]}),
        "enumNames must be text",
    );
    refused(json!({"type": "string", "enum": []}), "offers no choices");
    refused(
        json!({"type": "string", "oneOf": {}}),
        "oneOf must be a list",
    );
    refused(
        json!({"type": "string", "oneOf": [1]}),
        "entries must be objects",
    );
    refused(
        json!({"type": "string", "oneOf": [{"const": "a", "pattern": "x"}]}),
        "oneOf uses 'pattern'",
    );
    refused(
        json!({"type": "string", "oneOf": [{"title": "A"}]}),
        "need a text const",
    );
    refused(
        json!({"type": "string", "oneOf": [{"const": "a", "title": 1}]}),
        "title must be text",
    );
    refused(
        json!({"type": "integer", "default": 1.5}),
        "default that must be a whole number",
    );
    refused(
        json!({"type": "string", "enum": ["a"], "default": "b"}),
        "default that is not one of",
    );
}

#[test]
fn fields_that_look_like_secrets_are_refused() {
    for name in [
        "password",
        "userPassword",
        "api_key",
        "apiKey",
        "APIKey",
        "x-auth-token",
        "Client Secret",
        "card number",
        "cvv",
        "OTP code",
        "access_key_id",
        "passphrase",
        "auth2Token",
        "Bank PIN",
        "One-time code",
        "onetime_code",
        "TOTP",
        "MFA code",
        "2FA code",
        "Seed phrase",
        "recovery_code",
    ] {
        let err = request(json!({"type": "object", "properties": {name: {"type": "string"}}}))
            .expect_err(name);
        assert!(err.contains("looks like a secret"), "{name}: {err}");
    }
    for name in [
        "username",
        "email",
        "seats",
        "keyboard",
        "api",
        "tokenizer",
        "Key",
    ] {
        assert!(
            request(json!({"type": "object", "properties": {name: {"type": "string"}}})).is_ok(),
            "{name} should be allowed"
        );
    }
    let err = one_field(json!({"type": "string", "title": "Your password"})).unwrap_err();
    assert!(err.contains("looks like a secret"), "{err}");
    let err = one_field(json!({"type": "string", "description": "Your API key"})).unwrap_err();
    assert!(err.contains("looks like a secret"), "{err}");
    assert!(one_field(json!({"type": "string", "description": "Your keyboard layout"})).is_ok());
    let err = one_field(json!({"type": "string", "format": "password"})).unwrap_err();
    assert!(err.contains("looks like a secret"), "{err}");
}
