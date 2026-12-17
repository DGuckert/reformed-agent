//! Markdown-safe message splitting.
//!
//! Splits text at safe boundaries without breaking code blocks, links,
//! tables, or formatting marks. Closes unclosed formatting at split points
//! and reopens them in the next chunk.

use std::{borrow::Cow, sync::LazyLock};

use regex::Regex;

#[path = "markdown_split_scan.rs"]
mod scan;

#[cfg(test)]
use scan::{has_unclosed_inline_code, is_gfm_table_divider, is_in_code_block};
use scan::{
    inline_close_len, is_closing_fence, is_gfm_table_row, parse_opening_fence, scan_markdown_state,
    CodeFence, MarkdownState, TableHeader,
};

static LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\(([^)]+)\)").expect("valid link regex"));
static CODE_BLOCK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"```[\s\S]*?```").expect("valid code block regex"));
static HEADING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^#{1,6}\s+").expect("valid heading regex"));
static IMG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[([^\]]*)\]\([^)]+\)").expect("valid image regex"));

/// Split markdown text into chunks that fit within `max_len`, preserving
/// formatting integrity.
///
/// Rules:
/// - Preserve code blocks (``` ... ``` or ~~~ ... ~~~), closing and reopening
///   with the fence marker and info tag when a long block must split
/// - Never split inside a link `[text](url)` when a safe split point exists before it
/// - Repeat GFM pipe-table header and divider lines at the top of continuation chunks
/// - Close unclosed formatting marks (**, *, ~~, `) at split points and reopen in the next chunk
/// - Prefer splitting at paragraph boundaries (\n\n), then line boundaries (\n)
pub fn split_markdown(text: &str, max_len: usize) -> Vec<String> {
    if max_len == 0 || text.len() <= max_len {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut remaining = text;
    let mut prefix = String::new();

    while !remaining.is_empty() {
        if prefix.len().saturating_add(remaining.len()) <= max_len {
            chunks.push(format!("{prefix}{remaining}"));
            break;
        }
        let split_at = find_safe_split(&prefix, remaining, max_len);
        let (chunk_body, rest) = remaining.split_at(split_at);
        let raw_chunk = format!("{prefix}{chunk_body}");
        let (closed, next_prefix, adjusted_rest) = finalize_chunk(&raw_chunk, rest, max_len);
        chunks.push(closed);
        prefix = next_prefix;
        remaining = adjusted_rest;
    }
    chunks
}

fn find_safe_split(prefix: &str, remaining: &str, max_len: usize) -> usize {
    let budget = max_len.saturating_sub(prefix.len());
    let limit = remaining
        .floor_char_boundary(budget)
        .max(remaining.ceil_char_boundary(1));
    let probe: Cow<'_, str> = if prefix.is_empty() {
        Cow::Borrowed(&remaining[..limit])
    } else {
        Cow::Owned(format!("{prefix}{}", &remaining[..limit]))
    };
    if let Some(fence) = scan_markdown_state(&probe).open_fence {
        let start = fence.start.saturating_sub(prefix.len());
        if start > 0 && inline_close_len(&scan_markdown_state(&probe[..fence.start])) > 0 {
            return fit_inline_close(prefix, remaining, budget, start);
        }
        return split_inside_code_block(prefix.len(), remaining, budget, limit, &fence);
    }

    let split_at = select_prose_split(prefix, remaining, limit);
    fit_inline_close(prefix, remaining, budget, split_at)
}

fn select_prose_split(prefix: &str, remaining: &str, limit: usize) -> usize {
    let split_at = find_prose_split(prefix, remaining, limit);
    let split_at = avoid_link_split(remaining, split_at);
    let split_at = avoid_delimiter_split(remaining, split_at);
    avoid_orphan_table_header(prefix.is_empty(), remaining, split_at)
}

fn fit_inline_close(prefix: &str, remaining: &str, budget: usize, mut split_at: usize) -> usize {
    for _ in 0..2 {
        let chunk = format!("{prefix}{}", &remaining[..split_at]);
        let close_len = inline_close_len(&scan_markdown_state(&chunk));
        if close_len == 0 || split_at + close_len <= budget || budget <= close_len {
            break;
        }
        let shrunk_limit = remaining.floor_char_boundary(budget - close_len);
        if shrunk_limit == 0 {
            break;
        }
        split_at = select_prose_split(prefix, remaining, shrunk_limit);
    }
    split_at
}

fn split_inside_code_block(
    prefix_len: usize,
    remaining: &str,
    budget: usize,
    limit: usize,
    fence: &CodeFence,
) -> usize {
    let start = fence.start.saturating_sub(prefix_len);
    let body_start = fence.body_start.saturating_sub(prefix_len);
    let nl_limit = remaining
        .floor_char_boundary(budget.saturating_sub(fence.len))
        .min(limit);
    if body_start < nl_limit {
        if let Some(pos) = remaining[body_start..nl_limit].rfind('\n') {
            return body_start + pos + 1;
        }
    }
    if start > 0 {
        return start;
    }
    let shrunk = remaining.floor_char_boundary(budget.saturating_sub(fence.len + 1));
    let hard_limit = if shrunk > body_start { shrunk } else { limit };
    if body_start < hard_limit {
        return remaining[body_start..hard_limit]
            .rfind(' ')
            .filter(|&p| p > 0)
            .map_or(hard_limit, |p| body_start + p + 1);
    }
    limit
}

fn find_prose_split(prefix: &str, remaining: &str, limit: usize) -> usize {
    let search = &remaining[..limit];
    if let Some(pos) = search
        .rfind("\n\n")
        .filter(|&p| p > 0 && !scan::is_in_code_block(&format!("{prefix}{}", &remaining[..p + 1])))
    {
        return pos + 1;
    }
    if let Some(pos) = search.rfind('\n').filter(|&p| p > 0) {
        return pos + 1;
    }
    search
        .rfind(' ')
        .filter(|&p| p > 0)
        .map_or(limit, |p| p + 1)
}

fn avoid_link_split(text: &str, pos: usize) -> usize {
    let para_start = text[..pos].rfind("\n\n").map_or(0, |i| i + 2);
    let para_end = text[pos..].find("\n\n").map_or(text.len(), |i| pos + i);
    for m in LINK_RE.find_iter(&text[para_start..para_end]) {
        let mut start = para_start + m.start();
        if start > 0 && text.as_bytes()[start - 1] == b'!' {
            start -= 1;
        }
        if start < pos && pos < para_start + m.end() {
            return if start > 0 { start } else { pos };
        }
    }
    pos
}

fn avoid_delimiter_split(text: &str, pos: usize) -> usize {
    let bytes = text.as_bytes();
    let (Some(prev), Some(&next)) = (pos.checked_sub(1).map(|i| bytes[i]), bytes.get(pos)) else {
        return pos;
    };
    if prev != next || !matches!(next, b'*' | b'~' | b'`') {
        return pos;
    }
    let start = bytes[..pos]
        .iter()
        .rposition(|&b| b != next)
        .map_or(0, |i| i + 1);
    if start > 0 {
        start
    } else {
        pos
    }
}

fn avoid_orphan_table_header(no_prefix: bool, remaining: &str, split_at: usize) -> usize {
    let rest = &remaining[split_at..];
    if !no_prefix || rest.is_empty() || rest.starts_with('\n') {
        return split_at;
    }
    orphan_table_start(&remaining[..split_at], rest.lines().next().unwrap_or(""))
        .unwrap_or(split_at)
}

fn orphan_table_start(chunk: &str, next_line: &str) -> Option<usize> {
    let state = scan_markdown_state(chunk);
    if let Some(t) = state
        .active_table
        .filter(|t| !t.has_data_row && t.start > 0 && is_gfm_table_row(next_line))
    {
        return Some(t.start);
    }
    if state.open_fence.is_none() && scan::is_gfm_table_divider(next_line) {
        let trimmed = chunk.strip_suffix('\n').unwrap_or(chunk);
        let last_start = trimmed.rfind('\n').map_or(0, |i| i + 1);
        return (last_start > 0 && is_gfm_table_row(&trimmed[last_start..])).then_some(last_start);
    }
    None
}

fn finalize_chunk<'a>(raw_chunk: &str, rest: &'a str, max_len: usize) -> (String, String, &'a str) {
    let state = scan_markdown_state(raw_chunk);
    if let Some(fence) = state.open_fence {
        return finalize_code_chunk(raw_chunk, rest, max_len, &fence);
    }
    if inline_close_len(&state) > 0 {
        return finalize_inline_chunk(raw_chunk, rest, max_len, &state);
    }
    match state
        .active_table
        .as_ref()
        .and_then(|t| table_continuation_prefix(raw_chunk, rest, max_len, t))
    {
        Some(prefix) => (raw_chunk.to_string(), prefix, rest),
        None => (
            raw_chunk.to_string(),
            String::new(),
            rest.trim_start_matches('\n'),
        ),
    }
}

fn keep_if_fits(prefix: String, max_len: usize) -> String {
    if prefix.len() < max_len {
        prefix
    } else {
        String::new()
    }
}

fn finalize_code_chunk<'a>(
    raw_chunk: &str,
    rest: &'a str,
    max_len: usize,
    fence: &CodeFence,
) -> (String, String, &'a str) {
    let mut closed = raw_chunk.to_string();
    let next_rest = if closed.ends_with('\n') {
        rest
    } else {
        closed.push('\n');
        rest.strip_prefix('\n').unwrap_or(rest)
    };
    let marker: String = std::iter::repeat_n(fence.ch, fence.len).collect();
    closed.push_str(&marker);

    let (first, after) = next_rest.split_once('\n').unwrap_or((next_rest, ""));
    if is_closing_fence(first.trim_end_matches('\r'), fence) {
        return (closed, String::new(), after.trim_start_matches('\n'));
    }
    let reopen = format!("{marker}{}\n", fence.info);
    (closed, keep_if_fits(reopen, max_len), next_rest)
}

fn should_carry_inline_prefix(raw_chunk: &str, rest: &str) -> bool {
    let nl_count = usize::from(raw_chunk.ends_with('\n'))
        + rest
            .bytes()
            .take_while(|&b| b == b'\r' || b == b'\n')
            .filter(|&b| b == b'\n')
            .count();
    if nl_count >= 2 {
        return false;
    }
    let next_line = rest
        .trim_start_matches(['\r', '\n'])
        .lines()
        .next()
        .unwrap_or("");
    parse_opening_fence(next_line, 0, 0).is_none()
}

fn finalize_inline_chunk<'a>(
    raw_chunk: &str,
    rest: &'a str,
    max_len: usize,
    state: &MarkdownState,
) -> (String, String, &'a str) {
    let ticks = "`".repeat(state.open_inline_code.unwrap_or(0));
    let rev_marks: String = state.open_marks.iter().rev().copied().collect();
    let close_suffix = format!("{ticks}{rev_marks}");
    let reopen_prefix = format!("{}{ticks}", state.open_marks.concat());
    let (body, trailing_nls) = raw_chunk.split_at(raw_chunk.trim_end_matches(['\r', '\n']).len());
    let closed = format!("{body}{close_suffix}{trailing_nls}");
    if let Some(after_close) = rest.strip_prefix(&close_suffix) {
        return (closed, String::new(), after_close.trim_start_matches('\n'));
    }
    let next_prefix = if should_carry_inline_prefix(raw_chunk, rest) {
        keep_if_fits(reopen_prefix, max_len)
    } else {
        String::new()
    };
    (closed, next_prefix, rest.trim_start_matches('\n'))
}

fn table_continuation_prefix(
    raw_chunk: &str,
    rest: &str,
    max_len: usize,
    table: &TableHeader,
) -> Option<String> {
    if !table.has_data_row || !raw_chunk.ends_with('\n') || rest.starts_with('\n') {
        return None;
    }
    let next_row = rest
        .split_inclusive('\n')
        .next()
        .filter(|l| is_gfm_table_row(l))?;
    let table_prefix = format!("{}\n{}\n", table.header, table.divider);
    (table_prefix.len() + next_row.len() <= max_len).then_some(table_prefix)
}

// ---------------------------------------------------------------------------
// Cross-platform format conversion (Task 18.4)
// ---------------------------------------------------------------------------

/// Escape special characters for Telegram MarkdownV2 format.
pub fn to_telegram_markdown_v2(text: &str) -> String {
    const SPECIAL: &str = "_*[]()~`>#+-=|{}.!";
    let mut result = String::with_capacity(text.len() * 2);
    let mut in_code_block = false;
    let mut in_inline_code = false;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '`' {
            let ticks = take_ticks(&mut chars);
            in_code_block ^= ticks == 3;
            in_inline_code ^= ticks == 1;
            result.extend(std::iter::repeat_n('`', ticks));
            continue;
        }
        if !(in_code_block || in_inline_code) && SPECIAL.contains(c) {
            result.push('\\');
        }
        result.push(c);
    }
    result
}

fn take_ticks(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> usize {
    let mut ticks = 1;
    while ticks < 3 && chars.peek() == Some(&'`') {
        chars.next();
        ticks += 1;
    }
    ticks
}

/// Convert standard Markdown to Slack mrkdwn format.
pub fn to_slack_mrkdwn(text: &str) -> String {
    let result = text
        .replace("***", "§BOLDITALIC§")
        .replace("**", "*")
        .replace("§BOLDITALIC§", "*_");
    LINK_RE.replace_all(&result, "<$2|$1>").replace("~~", "~")
}

/// Adjust Markdown for Discord (mostly compatible, minor tweaks).
pub fn to_discord_markdown(text: &str) -> String {
    text.lines()
        .map(|line| {
            let trimmed = line.trim_start();
            trimmed
                .strip_prefix("# ")
                .or_else(|| trimmed.strip_prefix("## "))
                .or_else(|| trimmed.strip_prefix("### "))
                .map_or_else(|| line.to_string(), |rest| format!("**{rest}**"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Strip all Markdown formatting for plain-text platforms.
pub fn strip_markdown(text: &str) -> String {
    let result = CODE_BLOCK_RE.replace_all(text, |caps: &regex::Captures| {
        let block = caps[0].trim_start_matches("```").trim_end_matches("```");
        block.split_once('\n').map_or(block, |(_, r)| r).to_string()
    });
    let cleaned = result
        .replace('`', "")
        .replace("***", "")
        .replace("**", "")
        .replace("~~", "");
    let no_img = IMG_RE.replace_all(&cleaned, "$1");
    let no_link = LINK_RE.replace_all(&no_img, "$1 ($2)");
    HEADING_RE.replace_all(&no_link, "").into_owned()
}

#[cfg(test)]
#[path = "markdown_split_tests.rs"]
mod tests;
