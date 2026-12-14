//! Single-pass O(n) HTML comment, raw-text (`<script>`/`<style>`), and tag stripper.

const DQUOTE: u8 = 0x22;
const SQUOTE: u8 = 0x27;

fn is_html_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c')
}

fn is_tag_delim(byte: u8) -> bool {
    byte == b'>' || byte == b'/' || is_html_ws(byte)
}

fn raw_text_tag(after_lt: &[u8]) -> Option<&'static [u8]> {
    for tag in [b"script".as_slice(), b"style".as_slice()] {
        if after_lt.len() > tag.len()
            && after_lt[..tag.len()].eq_ignore_ascii_case(tag)
            && is_tag_delim(after_lt[tag.len()])
        {
            return Some(tag);
        }
    }
    None
}

fn skip_comment(bytes: &[u8], start: usize) -> usize {
    let body = start + 4;
    if bytes.get(body) == Some(&b'>') {
        return body + 1;
    }
    if bytes.get(body..body + 2) == Some(b"->") {
        return body + 2;
    }
    (body..bytes.len())
        .find_map(|j| {
            let rest = &bytes[j..];
            if rest.starts_with(b"-->") {
                Some(j + 3)
            } else if rest.starts_with(b"--!>") {
                Some(j + 4)
            } else {
                None
            }
        })
        .unwrap_or(bytes.len())
}

#[derive(Clone, Copy)]
enum AttrState {
    TagName,
    BeforeName,
    Name,
    BeforeValue,
    Unquoted,
    Quoted(u8),
}

fn attr_name_next(ch: u8) -> AttrState {
    match ch {
        b'=' => AttrState::BeforeValue,
        b'/' => AttrState::BeforeName,
        _ => AttrState::Name,
    }
}

fn attr_before_value_next(ch: u8, ws: bool) -> AttrState {
    if ch == DQUOTE || ch == SQUOTE {
        return AttrState::Quoted(ch);
    }
    if ws {
        AttrState::BeforeValue
    } else {
        AttrState::Unquoted
    }
}

fn when_or(cond: bool, yes: AttrState, no: AttrState) -> AttrState {
    if cond {
        yes
    } else {
        no
    }
}

fn next_attr_state(state: AttrState, ch: u8, ws: bool) -> AttrState {
    let sep = ws || ch == b'/';
    match state {
        AttrState::Quoted(q) => when_or(ch == q, AttrState::BeforeName, state),
        AttrState::TagName => when_or(sep, AttrState::BeforeName, state),
        AttrState::BeforeName => when_or(sep, AttrState::BeforeName, AttrState::Name),
        AttrState::Name => attr_name_next(ch),
        AttrState::BeforeValue => attr_before_value_next(ch, ws),
        AttrState::Unquoted => when_or(ws, AttrState::BeforeName, state),
    }
}

/// Tag scan following the HTML tokenizer's tag and attribute states: only an
/// `=` after an attribute name starts a value, and `=` or quotes inside an
/// unquoted value or a name stay literal (`<p data-x=a='b>` ends at `>`).
fn skip_tag(bytes: &[u8], start: usize) -> (usize, bool) {
    let mut state = AttrState::TagName;
    // The `/` of an end tag belongs to `</`, not to the tag name.
    let name_start = start + 1 + usize::from(bytes.get(start + 1) == Some(&b'/'));
    for (j, &ch) in bytes.iter().enumerate().skip(name_start) {
        if !matches!(state, AttrState::Quoted(_)) && ch == b'>' {
            return (j + 1, true);
        }
        state = next_attr_state(state, ch, is_html_ws(ch));
    }
    (bytes.len(), false)
}

/// `<!x`, `<?x` and `</` before a non-letter open a bogus comment, which ends at
/// the first `>` with no quote handling.
fn skip_bogus_comment(bytes: &[u8], start: usize) -> usize {
    bytes[start..]
        .iter()
        .position(|&b| b == b'>')
        .map_or(bytes.len(), |p| start + p + 1)
}

fn is_bogus_comment_start(after_lt: &[u8]) -> bool {
    match after_lt {
        [b'!' | b'?', ..] => true,
        [b'/', rest @ ..] => !rest.first().is_some_and(u8::is_ascii_alphabetic),
        _ => false,
    }
}

fn skip_raw_text(bytes: &[u8], from: usize, tag: &[u8]) -> usize {
    (from..bytes.len())
        .find(|&j| {
            bytes[j..]
                .strip_prefix(b"</")
                .and_then(|rest| rest.split_at_checked(tag.len()))
                .is_some_and(|(name, rest)| {
                    name.eq_ignore_ascii_case(tag) && rest.first().is_some_and(|&b| is_tag_delim(b))
                })
        })
        .map_or(bytes.len(), |j| skip_tag(bytes, j).0)
}

/// Strips HTML comments, `<script>`/`<style>` raw-text blocks, and tags in a
/// single O(n) pass, replacing each stripped markup token with a single space.
pub fn strip_html_to_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    // Markup before `text_start` has been consumed; iterating over `<`
    // positions (not a hand-advanced index) guarantees the scan ends.
    let mut text_start = 0usize;
    for i in (0..bytes.len()).filter(|&i| bytes[i] == b'<') {
        if i < text_start {
            continue;
        }
        let next = if bytes[i..].starts_with(b"<!--") {
            skip_comment(bytes, i)
        } else if is_bogus_comment_start(&bytes[i + 1..]) {
            skip_bogus_comment(bytes, i)
        } else if bytes
            .get(i + 1)
            .is_some_and(|&c| c.is_ascii_alphabetic() || c == b'/')
        {
            let raw_tag = raw_text_tag(&bytes[i + 1..]);
            let (after_open, closed) = skip_tag(bytes, i);
            match (raw_tag, closed) {
                (Some(tag), true) => skip_raw_text(bytes, after_open, tag),
                _ => after_open,
            }
        } else {
            continue;
        };
        out.push_str(&input[text_start..i]);
        out.push(' ');
        text_start = next;
    }
    out.push_str(&input[text_start..]);
    out
}

/// Strips HTML markup via [`strip_html_to_text`] and collapses runs of
/// whitespace to single spaces, trimming leading and trailing whitespace.
pub fn strip_html_to_normalized_text(input: &str) -> String {
    let stripped = strip_html_to_text(input);
    let mut normalized = String::with_capacity(stripped.len());
    for word in stripped.split_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tags_scripts_styles_and_collapses_whitespace() {
        let html =
            " \n<p>Read <b>the docs</b></p>\t<SCRIPT type='text/javascript'>ignore()</SCRIPT>\
             <STYLE>.hidden { color: red; }</STYLE>\n <a href='/guide'>café guide</a>  ";
        assert_eq!(
            strip_html_to_normalized_text(html),
            "Read the docs café guide"
        );
        assert_eq!(strip_html_to_normalized_text("<style>hidden</style>"), "");
    }

    #[test]
    fn handles_comments_bogus_comments_and_attribute_quotes() {
        assert_eq!(
            strip_html_to_normalized_text("a<!-->b<!--->c<!-- mid -->d<!-- bang --!>e"),
            "a b c d e"
        );
        assert_eq!(
            strip_html_to_normalized_text("a<?xml version='1'?>b<!DOCTYPE html>c</1>d"),
            "a b c d"
        );
        assert_eq!(
            strip_html_to_normalized_text(
                r#"<div title="a>b" data-x=a='b data-y = 'c>d'>ok</div>"#
            ),
            "ok"
        );
        assert_eq!(
            strip_html_to_normalized_text("1 < 2 and 3 > 2"),
            "1 < 2 and 3 > 2"
        );
        assert_eq!(strip_html_to_normalized_text("keep <!-- unclosed"), "keep");
        assert_eq!(
            strip_html_to_normalized_text("keep <script>unclosed"),
            "keep"
        );
        assert_eq!(strip_html_to_normalized_text("keep <div unclosed"), "keep");
        // A `/` after an attribute name ends the name, so a following `=`
        // starts a new attribute name rather than a quoted value.
        assert_eq!(
            strip_html_to_normalized_text(r#"<p a/=">">ok</p>"#),
            r#"">ok"#
        );
    }
}
