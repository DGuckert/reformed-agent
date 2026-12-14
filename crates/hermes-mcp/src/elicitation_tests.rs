use super::*;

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

#[test]
fn a_restricted_schema_becomes_typed_fields() {
    let request = parse_request(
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
    .expect("valid request");

    assert_eq!(request.server_name, "notes");
    assert_eq!(request.message, "Book a table");
    let by_name = |name: &str| {
        request
            .fields
            .iter()
            .find(|field| field.name == name)
            .expect("field")
            .clone()
    };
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
    assert_eq!(by_name("name").label(), "Your name");
    assert_eq!(by_name("seats").label(), "seats");

    let empty = request_without_fields();
    assert!(empty.fields.is_empty());
}

fn request_without_fields() -> ElicitationRequest {
    request(json!({"type": "object", "properties": {}})).expect("empty form")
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

#[test]
fn fields_outside_the_restricted_form_are_refused() {
    let refused = |spec: Value, expected: &str| {
        let err = one_field(spec).expect_err(expected);
        assert!(err.contains(expected), "{err} should mention {expected}");
        assert!(err.starts_with("property 'value'"), "{err}");
    };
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
    let err = one_field(json!({"type": "string", "format": "password"})).unwrap_err();
    assert!(err.contains("looks like a secret"), "{err}");
}

#[test]
fn text_formats_follow_the_specification() {
    let cases = [
        (TextFormat::Email, "a@b.co", true),
        (TextFormat::Email, "ab.co", false),
        (TextFormat::Email, "@b.co", false),
        (TextFormat::Email, "a@b@c.co", false),
        (TextFormat::Email, "a@bco", false),
        (TextFormat::Email, "a@.co", false),
        (TextFormat::Email, "a@co.", false),
        (TextFormat::Email, "a b@c.co", false),
        (TextFormat::Email, "", false),
        (TextFormat::Uri, "https://example.com", true),
        (TextFormat::Uri, "mailto:a@b.co", true),
        (TextFormat::Uri, "1http://x", false),
        (TextFormat::Uri, "ht_tp://x", false),
        (TextFormat::Uri, "https:", false),
        (TextFormat::Uri, "noscheme", false),
        (TextFormat::Date, "2024-02-29", true),
        (TextFormat::Date, "2000-02-29", true),
        (TextFormat::Date, "2023-02-28", true),
        (TextFormat::Date, "2023-02-29", false),
        (TextFormat::Date, "1900-02-29", false),
        (TextFormat::Date, "2026-04-30", true),
        (TextFormat::Date, "2026-04-31", false),
        (TextFormat::Date, "2026-12-31", true),
        (TextFormat::Date, "2026-13-01", false),
        (TextFormat::Date, "2026-00-10", false),
        (TextFormat::Date, "2026-01-00", false),
        (TextFormat::Date, "2026/01/01", false),
        (TextFormat::Date, "2026-01/01", false),
        (TextFormat::Date, "+026-01-01", false),
        (TextFormat::Date, "2026-0a-01", false),
        (TextFormat::Date, "2026-01-0a", false),
        (TextFormat::Date, "2026-01-011", false),
        (TextFormat::Date, "２０２6-01-01", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00Z", true),
        (TextFormat::DateTime, "2026-12-14t09:30:00z", true),
        (TextFormat::DateTime, "2026-12-14T09:30:00.125+10:00", true),
        (
            TextFormat::DateTime,
            "2026-12-14T09:30:00.123456789012Z",
            true,
        ),
        (TextFormat::DateTime, "2026-12-14T23:59:60-05:30", true),
        (TextFormat::DateTime, "2026-12-14T24:00:00Z", false),
        (TextFormat::DateTime, "2026-12-14T09:60:00Z", false),
        (TextFormat::DateTime, "2026-12-14T09:30:61Z", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00", false),
        (TextFormat::DateTime, "2026-12-14T09:30:0Z", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00.Z", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00x5Z", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00+1000", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00+24:00", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00+10:60", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00+10-00", false),
        (TextFormat::DateTime, "2026-12-14T09-30:00Z", false),
        (TextFormat::DateTime, "2026-12-14T09:30-00Z", false),
        (TextFormat::DateTime, "2026-12-14 09:30:00Z", false),
        (TextFormat::DateTime, "2026-12-14", false),
        (TextFormat::DateTime, "2026-12-14T09", false),
        (TextFormat::DateTime, "2026-12-14T09Z", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00é10:00", false),
        (TextFormat::Date, "é01-01-01", false),
        (TextFormat::DateTime, "2026-13-14T09:30:00Z", false),
        (TextFormat::DateTime, "2026-12-14T09:30:00Ｚ", false),
    ];
    for (format, text, expected) in cases {
        assert_eq!(format.matches(text), expected, "{} {text}", format.name());
    }
}

#[test]
fn values_are_checked_against_their_field() {
    let name =
        field(json!({"type": "string", "minLength": 2, "maxLength": 3, "pattern": "^[a-z]+$"}));
    assert_eq!(name.check(&json!(5)), Err("must be text".into()));
    assert!(name.check(&json!("ab")).is_ok());
    assert!(name.check(&json!("abc")).is_ok());
    assert_eq!(
        name.check(&json!("a")),
        Err("must be at least 2 characters".into())
    );
    assert_eq!(
        name.check(&json!("abcd")),
        Err("must be at most 3 characters".into())
    );
    assert_eq!(
        name.check(&json!("AB")),
        Err("does not match the pattern ^[a-z]+$".into())
    );
    let email = field(json!({"type": "string", "format": "email"}));
    assert_eq!(
        email.check(&json!("nobody")),
        Err("is not a valid email".into())
    );
    assert!(email.check(&json!("a@b.co")).is_ok());

    let seats = field(json!({"type": "integer", "minimum": 1, "maximum": 8}));
    assert_eq!(seats.check(&json!("4")), Err("must be a number".into()));
    assert_eq!(
        seats.check(&json!(2.5)),
        Err("must be a whole number".into())
    );
    assert!(seats.check(&json!(1)).is_ok());
    assert!(seats.check(&json!(8.0)).is_ok());
    assert_eq!(seats.check(&json!(0)), Err("must be at least 1".into()));
    assert_eq!(seats.check(&json!(9)), Err("must be at most 8".into()));
    let budget = field(json!({"type": "number", "minimum": 0.5}));
    assert!(budget.check(&json!(0.5)).is_ok());
    assert!(budget.check(&json!(2.25)).is_ok());

    let outside = field(json!({"type": "boolean"}));
    assert!(outside.check(&json!(true)).is_ok());
    assert_eq!(
        outside.check(&json!("yes")),
        Err("must be yes or no".into())
    );

    let size = field(json!({"type": "string", "enum": ["s", "l"]}));
    assert!(size.check(&json!("s")).is_ok());
    assert_eq!(
        size.check(&json!("m")),
        Err("is not one of the choices".into())
    );
    assert_eq!(
        size.check(&json!(1)),
        Err("is not one of the choices".into())
    );

    let extras = field(
        json!({"type": "array", "items": {"enum": ["a", "b", "c"]}, "minItems": 1, "maxItems": 2}),
    );
    assert_eq!(
        extras.check(&json!("a")),
        Err("must be a list of choices".into())
    );
    assert!(extras.check(&json!(["a"])).is_ok());
    assert!(extras.check(&json!(["a", "b"])).is_ok());
    assert_eq!(
        extras.check(&json!([])),
        Err("needs at least 1 choices".into())
    );
    assert_eq!(
        extras.check(&json!(["a", "b", "c"])),
        Err("allows at most 2 choices".into())
    );
    for picked in [json!(["d"]), json!([1])] {
        assert_eq!(
            extras.check(&picked),
            Err("includes something that is not one of the choices".into())
        );
    }
}

#[test]
fn answers_are_checked_against_the_whole_request() {
    let request = request(json!({
        "type": "object",
        "properties": {"seats": {"type": "integer"}, "note": {"type": "string"}},
        "required": ["seats"]
    }))
    .unwrap();
    let content = |value: Value| value.as_object().unwrap().clone();
    assert!(request.check_answer(&content(json!({"seats": 2}))).is_ok());
    assert!(request
        .check_answer(&content(json!({"seats": 2, "note": "window"})))
        .is_ok());
    assert_eq!(
        request.check_answer(&content(json!({"seats": 2, "card": "x"}))),
        Err("'card' was not requested".into())
    );
    assert_eq!(
        request.check_answer(&content(json!({"note": "window"}))),
        Err("'seats' is required".into())
    );
    assert_eq!(
        request.check_answer(&content(json!({"seats": "two"}))),
        Err("'seats' must be a number".into())
    );
}

#[test]
fn typed_answers_are_read_for_each_kind_of_field() {
    let required = field(json!({"type": "string", "format": "email"}));
    let required = ElicitationField {
        required: true,
        ..required
    };
    assert_eq!(
        required.parse_answer("  "),
        Err("an answer is required".into())
    );
    assert_eq!(required.parse_answer(" a@b.co "), Ok(Some(json!("a@b.co"))));
    assert_eq!(
        required.parse_answer("nobody"),
        Err("is not a valid email".into())
    );
    let optional = field(json!({"type": "string"}));
    assert_eq!(optional.parse_answer(""), Ok(None));
    let defaulted = field(json!({"type": "boolean", "default": true}));
    assert_eq!(defaulted.parse_answer(""), Ok(Some(json!(true))));

    let seats = field(json!({"type": "integer", "maximum": 8}));
    assert_eq!(seats.parse_answer("4"), Ok(Some(json!(4))));
    assert_eq!(
        seats.parse_answer("4.5"),
        Err("'4.5' is not a whole number".into())
    );
    assert_eq!(seats.parse_answer("9"), Err("must be at most 8".into()));
    let budget = field(json!({"type": "number"}));
    assert_eq!(budget.parse_answer("2.5"), Ok(Some(json!(2.5))));
    assert_eq!(
        budget.parse_answer("lots"),
        Err("'lots' is not a number".into())
    );
    assert_eq!(
        budget.parse_answer("NaN"),
        Err("'NaN' is not a number".into())
    );

    let outside = field(json!({"type": "boolean"}));
    for (text, expected) in [
        ("y", true),
        ("Yes", true),
        ("TRUE", true),
        ("n", false),
        ("no", false),
        ("False", false),
    ] {
        assert_eq!(
            outside.parse_answer(text),
            Ok(Some(json!(expected))),
            "{text}"
        );
    }
    assert_eq!(
        outside.parse_answer("maybe"),
        Err("'maybe' is not yes or no".into())
    );

    let size = field(
        json!({"type": "string", "enum": ["2", "1", "lg"], "enumNames": ["Two", "One", "Large"]}),
    );
    assert_eq!(size.parse_answer("1"), Ok(Some(json!("1"))));
    assert_eq!(size.parse_answer("3"), Ok(Some(json!("lg"))));
    assert_eq!(size.parse_answer("large"), Ok(Some(json!("lg"))));
    assert_eq!(size.parse_answer("LG"), Ok(Some(json!("lg"))));
    for text in ["0", "4", "medium"] {
        assert_eq!(
            size.parse_answer(text),
            Err(format!("'{text}' is not one of the choices"))
        );
    }

    let extras = field(
        json!({"type": "array", "items": {"enum": ["bread", "water", "oil"]}, "maxItems": 2}),
    );
    assert_eq!(
        extras.parse_answer("1, Water,,"),
        Ok(Some(json!(["bread", "water"])))
    );
    assert_eq!(
        extras.parse_answer("bread, salt"),
        Err("'salt' is not one of the choices".into())
    );
    assert_eq!(
        extras.parse_answer("1,2,3"),
        Err("allows at most 2 choices".into())
    );
}

#[test]
fn responses_become_spec_results() {
    let content = json!({"seats": 2}).as_object().unwrap().clone();
    assert_eq!(
        ElicitationResponse::Accept(content).into_result(),
        json!({"action": "accept", "content": {"seats": 2}})
    );
    assert_eq!(
        ElicitationResponse::Decline.into_result(),
        json!({"action": "decline"})
    );
    assert_eq!(
        ElicitationResponse::Cancel.into_result(),
        json!({"action": "cancel"})
    );
}
