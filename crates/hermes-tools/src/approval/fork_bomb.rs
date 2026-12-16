//! Recognise a recursive colon pipeline in a function body. The shared lexer
//! handles quoted data, comments, nested substitutions and continued pipes.

use super::{wrappers::reserved, Frame, Op, Token, Word};

fn colon(word: &Word) -> bool {
    !word.computed && word.value == ":"
}

fn body<'a>(text: &str, rest: &'a [Token]) -> Option<&'a [Token]> {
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
    matches!(first, Some(Token::Word(word)) if !word.quoted && !word.computed && word.value == "{")
        .then_some(after.as_slice())
}

pub(super) fn detected(text: &str, tokens: &[Token]) -> bool {
    let mut command_start = true;
    let mut depth = 0;
    let mut recursive = false;
    let mut tokens = tokens.iter();
    while let Some(token) = tokens.next() {
        match token {
            Token::Word(word) if command_start && colon(word) => {
                let rest = tokens.as_slice();
                if let Some(inner) = body(text, rest) {
                    depth += 1;
                    tokens = inner.iter();
                    continue;
                }
                if depth > 0
                    && matches!(rest, [Token::Op { op: Op::Pipe, .. }, Token::Word(rhs), ..] if colon(rhs))
                {
                    recursive = true;
                }
                command_start = false;
            }
            Token::Word(word) if command_start && !word.quoted && !word.computed && depth > 0 => {
                match word.value.as_str() {
                    "{" => depth += 1,
                    "}" => {
                        depth -= 1;
                        if depth == 0 && recursive {
                            return true;
                        }
                    }
                    _ => {}
                }
                command_start = reserved(word);
            }
            Token::Word(word) => command_start &= reserved(word),
            Token::Op {
                op: Op::Terminator | Op::Pipe,
                ..
            }
            | Token::Open { .. } => {
                command_start = true;
            }
            _ => command_start = false,
        }
    }
    false
}
