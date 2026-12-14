//! A single passage from the verified snapshot, independent of transcript limits.
use super::{Role, SavedChat, Speaker};

const MAX_EXCERPT: usize = 512;

impl SavedChat {
    pub(crate) fn matched_message(
        &self,
        query: &str,
        mut cancelled: impl FnMut() -> bool,
    ) -> Option<(Role, String)> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return None;
        }
        // Mirror the catalogue allowance. Never search the saved history again on repaint.
        let mut left = 16 * 1024 * 1024_usize;
        for message in self.messages.iter().rev() {
            if cancelled() {
                return None;
            }
            let text = &message.content;
            left = left.checked_sub(text.len().max(1024))?;
            let lower = text.to_lowercase();
            let Some(start) = lower.find(&needle) else {
                continue;
            };
            if cancelled() {
                return None;
            }
            let role = match message.role {
                Speaker::User => Role::User,
                Speaker::Assistant => Role::Assistant,
            };
            return Some((
                role,
                excerpt(text, lower.len(), start, start + needle.len())?,
            ));
        }
        None
    }
}

// Lowercasing can change byte lengths or expand a single letter into several characters.
// Map both ends back to complete original characters, even for a partial expansion.
fn original_span(
    chars: impl Iterator<Item = char>,
    start: usize,
    end: usize,
) -> Option<(usize, usize)> {
    let mut offset = 0;
    let mut original = 0;
    let mut from = None;
    for c in chars {
        for lower in c.to_lowercase() {
            offset += lower.len_utf8();
        }
        if offset > start {
            from.get_or_insert(original);
        }
        original += c.len_utf8();
        if offset >= end {
            return Some((from?, original));
        }
    }
    None
}

fn near_start(start: usize, lower_len: usize, end: usize) -> bool {
    start <= lower_len - end
}

fn excerpt(text: &str, lower_len: usize, start: usize, end: usize) -> Option<String> {
    // Map from the nearer edge. A hit at the end of a large message should
    // not require another walk through its entire Unicode prefix.
    let (first, last) = if text.is_ascii() {
        (start, end)
    } else if near_start(start, lower_len, end) {
        original_span(text.chars(), start, end)?
    } else {
        let (from, to) = original_span(text.chars().rev(), lower_len - end, lower_len - start)?;
        (text.len() - to, text.len() - from)
    };
    let spare = MAX_EXCERPT.checked_sub(last - first)?;
    let side = (spare.saturating_sub("……".len()) / 2).min(96);
    let from = text.ceil_char_boundary(first.saturating_sub(side));
    let to = text.floor_char_boundary((last + side).min(text.len()));
    let mut result = String::new();
    if from != 0 && side != 0 {
        result.push('…');
    }
    result.push_str(&text[from..to]);
    if to != text.len() && side != 0 {
        result.push('…');
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn saved(content: &str) -> SavedChat {
        serde_json::from_value(json!({
            "session_id":"a","replay_epoch":"e","last_sequence":2,
            "pending":[],"running":false,"message_count":2,"messages":[
                {"session_id":"a","role":"user","content":"Older 50%_off"},
                {"session_id":"a","role":"assistant","content":content}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn newest_literal_hit_keeps_the_original_text_and_speaker() {
        let chat = saved("New 50%_OFF");
        assert_eq!(
            chat.matched_message(" 50%_off ", || false),
            Some((Role::Assistant, "New 50%_OFF".into()))
        );
        assert_eq!(
            chat.matched_message("OLDER", || false),
            Some((Role::User, "Older 50%_off".into()))
        );
        assert!(chat.matched_message("50__off", || false).is_none());
        assert!(chat.matched_message("  ", || false).is_none());
    }

    #[test]
    fn folded_offsets_and_clipped_context_preserve_whole_characters() {
        let content = format!("{}İstanbul KÉ ΣΟΣ{}", "旅".repeat(64), "🌊".repeat(48));
        let chat = saved(&content);
        for query in ["i", "\u{307}STANBUL", "ké σος"] {
            let (role, text) = chat.matched_message(query, || false).unwrap();
            assert_eq!(role, Role::Assistant);
            assert!(text.starts_with('…') && text.ends_with('…'));
            assert!(text.contains("İstanbul KÉ ΣΟΣ"));
            assert!(text.len() <= MAX_EXCERPT);
        }
        let exact = "🌊".repeat(128);
        let full = saved(&format!("prefix {exact} suffix"));
        assert_eq!(full.matched_message(&exact, || false).unwrap().1, exact);
        assert!(full
            .matched_message(&format!("{exact} s"), || false)
            .is_none());
    }

    #[test]
    fn map_a_partial_expansion_and_a_shorter_lowercase_from_either_end() {
        let padding = "Kİ".repeat(180);
        for (prefix, suffix) in [("", padding.as_str()), (padding.as_str(), "")] {
            let content = format!("{prefix}ΩİK日{suffix}");
            let chat = saved(&content);
            let (_, text) = chat.matched_message("\u{307}k日", || false).unwrap();
            assert!(text.contains("ΩİK日"));
            assert_eq!(text.starts_with('…'), !prefix.is_empty());
            assert_eq!(text.ends_with('…'), !suffix.is_empty());
        }
        assert!(original_span("".chars(), 0, 1).is_none());
    }

    #[test]
    fn stop_before_another_row_or_mapping_a_large_match_if_the_window_has_moved_on() {
        let chat = saved("New");
        for query in ["Older", "New"] {
            let mut checks = 0;
            let result = chat.matched_message(query, || {
                checks += 1;
                checks == 2
            });
            assert!(result.is_none());
            assert_eq!(checks, 2);
        }
    }

    #[test]
    fn charge_text_and_short_rows_before_reading_an_older_hit() {
        let mut chat = saved("");
        let older = chat.messages.remove(0);
        chat.messages
            .resize_with(16 * 1024 - 1, || super::super::SavedMessage {
                session_id: "a".into(),
                role: Speaker::User,
                content: String::new(),
            });
        chat.messages.insert(0, older);
        assert!(chat.matched_message("older", || false).is_some());
        chat.messages[1].content = "x".repeat(1025);
        assert!(chat.matched_message("older", || false).is_none());
    }

    #[test]
    fn near_start_chooses_the_shorter_edge() {
        assert!(near_start(5, 10, 5));
        assert!(!near_start(5, 10, 6));
    }

    #[test]
    fn excerpt_divides_spare_budget_between_both_sides() {
        // Match length = MAX_EXCERPT - 66 -> spare = 66, spare - 6 = 60, side = 30 (< 96).
        // If `/ 2` were mutated to `* 2`, side would clamp to 96 and the excerpt would
        // exceed MAX_EXCERPT.
        let hit = "M".repeat(MAX_EXCERPT - 66);
        let pad = "a".repeat(120);
        let text = format!("{pad}{hit}{pad}");
        let out = excerpt(&text, text.len(), pad.len(), pad.len() + hit.len()).unwrap();
        assert!(out.len() <= MAX_EXCERPT, "excerpt too long: {}", out.len());
    }
}
