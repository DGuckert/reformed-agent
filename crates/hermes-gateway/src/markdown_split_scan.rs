//! Lexical markdown state scanner for `markdown_split`.

pub(super) struct CodeFence {
    pub ch: char,
    pub len: usize,
    pub info: String,
    pub start: usize,
    pub body_start: usize,
}

pub(super) struct TableHeader {
    pub start: usize,
    pub header: String,
    pub divider: String,
    pub has_data_row: bool,
}

#[derive(Default)]
pub(super) struct MarkdownState {
    pub open_fence: Option<CodeFence>,
    pub open_inline_code: Option<usize>,
    pub open_marks: Vec<&'static str>,
    pub active_table: Option<TableHeader>,
}

pub(super) fn inline_close_len(state: &MarkdownState) -> usize {
    state.open_inline_code.unwrap_or(0) + state.open_marks.iter().map(|m| m.len()).sum::<usize>()
}

pub(super) fn is_in_code_block(text: &str) -> bool {
    scan_markdown_state(text).open_fence.is_some()
}

#[cfg(test)]
pub(super) fn has_unclosed_inline_code(text: &str) -> bool {
    scan_markdown_state(text).open_inline_code.is_some()
}

pub(super) fn scan_markdown_state(text: &str) -> MarkdownState {
    let mut state = MarkdownState::default();
    let mut prev_line: Option<(usize, &str)> = None;
    let mut offset = 0;
    for raw_line in text.split_inclusive('\n') {
        let line_end = offset + raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        state.scan_line(
            &mut prev_line,
            offset,
            line_end,
            line,
            raw_line.ends_with('\n'),
        );
        offset = line_end;
    }
    state
}

impl MarkdownState {
    fn scan_line<'a>(
        &mut self,
        prev_line: &mut Option<(usize, &'a str)>,
        line_start: usize,
        line_end: usize,
        line: &'a str,
        line_ended: bool,
    ) {
        if let Some(open) = &self.open_fence {
            if is_closing_fence(line, open) {
                self.open_fence = None;
            }
            return;
        }
        if let Some(fence) = parse_opening_fence(line, line_start, line_end) {
            *self = MarkdownState {
                open_fence: Some(fence),
                ..Default::default()
            };
            *prev_line = None;
            return;
        }
        self.update_table(prev_line, line_start, line);
        if self.active_table.is_some() {
            if !line_ended {
                let tail = line.rsplit_once('|').map_or(line, |(_, cell)| cell);
                self.scan_inline(tail);
            }
            return;
        }
        self.scan_inline(line);
    }

    fn update_table<'a>(
        &mut self,
        prev_line: &mut Option<(usize, &'a str)>,
        line_start: usize,
        line: &'a str,
    ) {
        if let Some(table) = self.active_table.as_mut() {
            if is_gfm_table_row(line) {
                table.has_data_row = true;
                *prev_line = None;
                return;
            }
            self.active_table = None;
        }
        if let Some((start, header)) = prev_line.filter(|_| is_gfm_table_divider(line)) {
            self.active_table = Some(TableHeader {
                start,
                header: header.to_string(),
                divider: line.to_string(),
                has_data_row: false,
            });
            self.open_marks.clear();
            self.open_inline_code = None;
            *prev_line = None;
            return;
        }
        *prev_line = is_gfm_table_row(line).then_some((line_start, line));
    }

    fn scan_inline(&mut self, line: &str) {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if self.open_inline_code.is_some() {
                i = advance_inline_code(bytes, i, &mut self.open_inline_code);
                continue;
            }
            match bytes[i] {
                b'\\' => i += usize::from(i + 1 < bytes.len()) + 1,
                b'`' => {
                    let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                    self.open_inline_code = Some(run);
                    i += run;
                }
                b'*' | b'~' => i = consume_emphasis(bytes, i, &mut self.open_marks),
                _ => i += 1,
            }
        }
    }
}

pub(super) fn parse_fence_run(line: &str) -> Option<(char, usize, &str)> {
    let indent = line.bytes().take(3).take_while(|&b| b == b' ').count();
    let rest = &line[indent..];
    let first = *rest.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = rest.bytes().take_while(|&b| b == first).count();
    (count >= 3).then_some((first as char, count, &rest[count..]))
}

pub(super) fn parse_opening_fence(
    line: &str,
    start: usize,
    body_start: usize,
) -> Option<CodeFence> {
    let (ch, len, rest) = parse_fence_run(line)?;
    if ch == '`' && rest.contains('`') {
        return None;
    }
    Some(CodeFence {
        ch,
        len,
        info: rest.trim().to_string(),
        start,
        body_start,
    })
}

pub(super) fn is_closing_fence(line: &str, open: &CodeFence) -> bool {
    parse_fence_run(line)
        .is_some_and(|(ch, len, rest)| ch == open.ch && len >= open.len && rest.trim().is_empty())
}

pub(super) fn is_gfm_table_row(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty() && trimmed.contains('|')
}

pub(super) fn is_gfm_table_divider(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return false;
    }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner.split('|').all(|cell| {
        let cell = cell.trim();
        let core = cell.strip_prefix(':').unwrap_or(cell);
        let core = core.strip_suffix(':').unwrap_or(core);
        !core.is_empty() && core.bytes().all(|b| b == b'-')
    })
}

fn advance_inline_code(bytes: &[u8], i: usize, open_inline_code: &mut Option<usize>) -> usize {
    if bytes[i] != b'`' {
        return i + 1;
    }
    let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
    if Some(run) == *open_inline_code {
        *open_inline_code = None;
    }
    i + run
}

fn consume_emphasis(bytes: &[u8], i: usize, open_marks: &mut Vec<&'static str>) -> usize {
    let doubled = bytes.get(i + 1) == Some(&bytes[i]);
    if bytes[i] == b'~' {
        if doubled {
            toggle_mark(open_marks, "~~");
        }
        return i + usize::from(doubled) + 1;
    }
    let len = usize::from(doubled) + 1;
    if !is_isolated_delim(bytes, i, i + len) {
        toggle_mark(open_marks, if doubled { "**" } else { "*" });
    }
    i + len
}

fn is_isolated_delim(bytes: &[u8], start: usize, end: usize) -> bool {
    let prev_ws = start == 0 || bytes[start - 1].is_ascii_whitespace();
    let next_ws = end >= bytes.len() || bytes[end].is_ascii_whitespace();
    prev_ws && next_ws
}

fn toggle_mark(open_marks: &mut Vec<&'static str>, mark: &'static str) {
    if let Some(pos) = open_marks.iter().rposition(|&m| m == mark) {
        open_marks.remove(pos);
    } else {
        open_marks.push(mark);
    }
}
