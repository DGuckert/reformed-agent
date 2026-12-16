//! Shell-aware fork-bomb detector (`:(){ :|:& };:` and whitespace/continuation variants).

use std::iter::Peekable;
use std::str::Chars;

#[derive(Debug, PartialEq, Eq)]
enum Tok {
    Word(String),
    Op(char),
}

fn consume_line_continuation(chars: &mut Peekable<Chars<'_>>) -> bool {
    match chars.peek().copied() {
        Some('\n') => {
            chars.next();
            true
        }
        Some('\r') => {
            let mut look = chars.clone();
            look.next();
            if look.peek() == Some(&'\n') {
                chars.next();
                chars.next();
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn push_word(current: &mut String, tokens: &mut Vec<Tok>) {
    if !current.is_empty() {
        tokens.push(Tok::Word(std::mem::take(current)));
    }
}

fn scan_double_quoted_token(
    chars: &mut Peekable<Chars<'_>>,
    current: &mut String,
    nested: &mut Vec<Tok>,
) {
    let mut non_empty = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if !consume_line_continuation(chars) {
                    let _ = chars.next();
                    non_empty = true;
                }
            }
            '"' => break,
            '$' => {
                while chars.peek() == Some(&'\\') {
                    let mut look = chars.clone();
                    look.next();
                    if consume_line_continuation(&mut look) {
                        *chars = look;
                    } else {
                        break;
                    }
                }
                if chars.peek() == Some(&'(') {
                    chars.next();
                    nested.push(Tok::Op(';'));
                    scan_tokens_into(chars, nested, Some(')'));
                    nested.push(Tok::Op(';'));
                }
                non_empty = true;
            }
            '`' => {
                nested.push(Tok::Op(';'));
                scan_tokens_into(chars, nested, Some('`'));
                nested.push(Tok::Op(';'));
                non_empty = true;
            }
            _ => non_empty = true,
        }
    }
    if non_empty {
        current.push('_');
    }
}

fn scan_tokens_into(chars: &mut Peekable<Chars<'_>>, tokens: &mut Vec<Tok>, stop_at: Option<char>) {
    let mut current = String::new();
    let mut nested = Vec::new();
    let mut paren_depth: usize = usize::from(stop_at == Some(')'));
    while let Some(ch) = chars.next() {
        match ch {
            '#' if current.is_empty() => {
                for inner in chars.by_ref() {
                    if inner == '\n' {
                        tokens.push(Tok::Op('\n'));
                        break;
                    }
                    if stop_at == Some('`') && inner == '`' {
                        tokens.extend(nested);
                        return;
                    }
                }
            }
            '\\' => {
                if !consume_line_continuation(chars) {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
            }
            '\'' => {
                let mut non_empty = false;
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        break;
                    }
                    non_empty = true;
                }
                if non_empty {
                    current.push('_');
                }
            }
            '"' => scan_double_quoted_token(chars, &mut current, &mut nested),
            '<' | '>' if chars.peek() == Some(&'(') => {
                chars.next();
                current.push(ch);
                nested.push(Tok::Op(';'));
                scan_tokens_into(chars, &mut nested, Some(')'));
                nested.push(Tok::Op(';'));
            }
            '(' if paren_depth > 0 => {
                paren_depth += 1;
                push_word(&mut current, tokens);
                tokens.push(Tok::Op('('));
            }
            ')' if paren_depth > 0 => {
                paren_depth -= 1;
                push_word(&mut current, tokens);
                if paren_depth == 0 {
                    tokens.extend(nested);
                    return;
                }
                tokens.push(Tok::Op(')'));
            }
            c if stop_at == Some(c) && paren_depth == 0 => {
                push_word(&mut current, tokens);
                tokens.extend(nested);
                return;
            }
            '`' => {
                nested.push(Tok::Op(';'));
                scan_tokens_into(chars, &mut nested, Some('`'));
                nested.push(Tok::Op(';'));
                current.push('_');
            }
            ';' | '&' | '|' | '\n' | '(' | ')' | '{' | '}' | '<' | '>' => {
                push_word(&mut current, tokens);
                tokens.push(Tok::Op(ch));
            }
            c if c.is_whitespace() => push_word(&mut current, tokens),
            _ => current.push(ch),
        }
    }
    push_word(&mut current, tokens);
    tokens.extend(nested);
}

fn is_cmd_boundary(tok: &Tok) -> bool {
    matches!(tok, Tok::Op(';' | '&' | '|' | '\n' | '(' | '{'))
}

fn body_has_recursive_colon_pipe(body: &[Tok]) -> bool {
    for i in 0..body.len() {
        let at_cmd = i == 0 || is_cmd_boundary(&body[i - 1]);
        if at_cmd
            && body[i] == Tok::Word(":".to_string())
            && body.get(i + 1) == Some(&Tok::Op('|'))
            && body.get(i + 2) == Some(&Tok::Word(":".to_string()))
        {
            return true;
        }
    }
    false
}

pub(super) fn is_fork_bomb(command: &str) -> bool {
    let mut tokens = Vec::new();
    scan_tokens_into(&mut command.chars().peekable(), &mut tokens, None);
    for i in 0..tokens.len() {
        let at_cmd = i == 0 || is_cmd_boundary(&tokens[i - 1]);
        if !at_cmd || tokens[i] != Tok::Word(":".to_string()) {
            continue;
        }
        if tokens.get(i + 1) != Some(&Tok::Op('(')) || tokens.get(i + 2) != Some(&Tok::Op(')')) {
            continue;
        }
        let after_parens = &tokens[i + 3..];
        let Some(offset) = after_parens.iter().position(|t| *t != Tok::Op('\n')) else {
            continue;
        };
        let Some((Tok::Op('{'), rest)) = after_parens[offset..].split_first() else {
            continue;
        };
        if let Some(end) = rest.iter().position(|t| *t == Tok::Op('}')) {
            if body_has_recursive_colon_pipe(&rest[..end]) {
                return true;
            }
        }
    }
    false
}
