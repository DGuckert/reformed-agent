//! Recognise a recursive colon pipeline in a function body. The shared lexer
//! handles quoted data, comments, nested substitutions and continued pipes.

use super::{wrappers::reserved, Frame, Op, Token, Word};

fn colon(word: &Word) -> bool {
    !word.computed && word.value == ":"
}

#[derive(PartialEq)]
enum End {
    Brace,
    Frame,
}

fn body<'a>(text: &str, rest: &'a [Token]) -> Option<(End, &'a [Token])> {
    let [Token::Open {
        frame: Frame::Subshell,
        ..
    }, Token::Close, after @ ..] = rest
    else {
        return None;
    };
    let mut after = after.iter();
    let first = after.find(|token| {
        !matches!(token, Token::Op { op: Op::Terminator, at } if text[*at..].starts_with('\n'))
    });
    let end = match first? {
        Token::Word(word) if !word.quoted && !word.computed && word.value == "{" => End::Brace,
        Token::Open {
            frame: Frame::Subshell,
            arith: false,
            ..
        } => End::Frame,
        _ => return None,
    };
    Some((end, after.as_slice()))
}

fn skip_redirects(mut rest: &[Token]) -> &[Token] {
    while let [Token::Op {
        op: Op::Redirect | Op::HereDoc | Op::HereString,
        ..
    }, Token::Word(_), tail @ ..] = rest
    {
        rest = tail;
    }
    rest
}

pub(super) fn detected(text: &str, tokens: &[Token]) -> bool {
    let mut command_start = true;
    let mut ends = Vec::new();
    let mut recursive = false;
    let mut tokens = tokens.iter();
    while let Some(token) = tokens.next() {
        match token {
            Token::Word(word) if command_start && colon(word) => {
                let rest = tokens.as_slice();
                if let Some((end, inner)) = body(text, rest) {
                    ends.push(end);
                    tokens = inner.iter();
                    continue;
                }
                if !ends.is_empty() {
                    if let [Token::Op { op: Op::Pipe, .. }, right @ ..] = skip_redirects(rest) {
                        recursive |=
                            matches!(skip_redirects(right), [Token::Word(rhs), ..] if colon(rhs));
                    }
                }
                command_start = false;
            }
            Token::Word(word)
                if command_start && !word.quoted && !word.computed && !ends.is_empty() =>
            {
                match word.value.as_str() {
                    "{" => ends.push(End::Brace),
                    "}" if ends.last() == Some(&End::Brace) => {
                        ends.pop();
                    }
                    _ => {}
                }
                command_start = reserved(word);
            }
            Token::Word(word) => command_start &= reserved(word),
            Token::Op {
                op: Op::Terminator | Op::Pipe,
                ..
            } => command_start = true,
            Token::Open { .. } => {
                if !ends.is_empty() {
                    ends.push(End::Frame);
                }
                command_start = true;
            }
            Token::Close if ends.last() == Some(&End::Frame) => {
                ends.pop();
                command_start =
                    matches!(tokens.as_slice(), [Token::Word(next), ..] if next.value == "}");
            }
            _ => command_start = false,
        }
        if recursive && ends.is_empty() {
            return true;
        }
    }
    false
}

#[test]
fn recursive_pipeline_scope_and_redirects() {
    // Use inert, distinct names in the source. Only the token values seen by
    // this classifier stand in for the special command.
    let classified = |text: &str| {
        let mut tokens = super::complete_tokens(text, false).unwrap();
        for token in &mut tokens {
            if let Token::Word(word) = token {
                if matches!(word.value.as_str(), "example" | "left" | "right") {
                    word.value = ":".into();
                }
            }
        }
        detected(text, &tokens)
    };
    assert!(!classified("example() (echo ok); left | right"));
    assert!(!classified("example() { echo left | right; }"));
    assert!(!classified("example() { left > right; }"));
    assert!(classified("example() (left | right)"));
    assert!(classified("example() { left 2> log | right; }"));
    assert!(classified("example() { (left | right) }"));
}
