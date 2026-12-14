use super::*;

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
    ];
    for (format, text, expected) in cases {
        assert_eq!(format.matches(text), expected, "{} {text}", format.name());
    }
}

#[test]
fn dates_and_times_follow_the_specification() {
    let cases = [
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
}

#[test]
fn booleans_and_choices_are_checked_against_their_field() {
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
