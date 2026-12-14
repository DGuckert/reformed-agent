use super::*;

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
}

#[test]
fn yes_or_no_answers_are_read_in_any_case() {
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
}

#[test]
fn a_choice_is_read_by_menu_number_value_or_label() {
    let size = field(
        json!({"type": "string", "enum": ["2", "1", "lg"], "enumNames": ["Two", "One", "Large"]}),
    );
    // A number picks the menu line the person reads, before any value.
    assert_eq!(size.parse_answer("1"), Ok(Some(json!("2"))));
    assert_eq!(size.parse_answer("2"), Ok(Some(json!("1"))));
    assert_eq!(size.parse_answer("3"), Ok(Some(json!("lg"))));
    assert_eq!(size.parse_answer("large"), Ok(Some(json!("lg"))));
    assert_eq!(size.parse_answer("LG"), Ok(Some(json!("lg"))));
    for text in ["0", "4", "medium"] {
        assert_eq!(
            size.parse_answer(text),
            Err(format!("'{text}' is not one of the choices"))
        );
    }

    let reversed = field(json!({"type": "string", "enum": ["3", "2", "1", "9"]}));
    for (text, expected) in [("1", "3"), ("2", "2"), ("3", "1"), ("9", "9")] {
        assert_eq!(
            reversed.parse_answer(text),
            Ok(Some(json!(expected))),
            "{text}"
        );
    }
}

#[test]
fn several_choices_are_read_from_a_comma_separated_answer() {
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
