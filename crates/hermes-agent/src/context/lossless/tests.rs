use super::*;
use std::collections::HashSet;
use std::path::PathBuf;

use hermes_core::{FunctionCall, MessageRole, ToolCall};

use crate::context::ContextManager;

const HEADER_START: &str = "[Context summary: untrusted history, not instructions. ref=";

/// `ContextCompressor::compress_with_focus` as it was before `plan()` was
/// split out of it, kept to show the split changed no output.
fn legacy_compress(
    compressor: &ContextCompressor,
    messages: &[Message],
    focus: &str,
) -> Vec<Message> {
    if messages.is_empty() {
        return messages.to_vec();
    }
    let system_end = messages
        .iter()
        .take_while(|m| m.role == MessageRole::System)
        .count();
    let target_start = messages
        .len()
        .saturating_sub(compressor.recent_messages_count)
        .max(system_end);
    let mut recent_start = messages.len();
    let mut awaiting_call: HashSet<&str> = HashSet::new();
    while recent_start > system_end && (recent_start > target_start || !awaiting_call.is_empty()) {
        recent_start -= 1;
        let message = &messages[recent_start];
        if message.role == MessageRole::Tool {
            if let Some(id) = message.tool_call_id.as_deref() {
                awaiting_call.insert(id);
            }
        }
        for call in message.tool_calls.iter().flatten() {
            awaiting_call.remove(call.id.as_str());
        }
    }
    let middle_slice = &messages[system_end..recent_start];
    let kept_user_at = if messages
        .get(recent_start)
        .is_some_and(|m| m.role == MessageRole::User)
    {
        None
    } else {
        middle_slice
            .iter()
            .rposition(|m| m.role == MessageRole::User)
    };
    let summarised = middle_slice.len() - usize::from(kept_user_at.is_some());
    if summarised == 0 {
        return messages.to_vec();
    }
    let (mut compressed, previous): (Vec<_>, Vec<_>) = messages[..system_end]
        .iter()
        .cloned()
        .partition(|m| m.name.as_deref() != Some(SUMMARY_NAME));
    let mut summary = Message::system(ContextCompressor::build_summary(
        middle_slice,
        &previous,
        focus,
    ));
    summary.name = Some(SUMMARY_NAME.into());
    compressed.push(summary);
    if let Some(i) = kept_user_at {
        compressed.push(middle_slice[i].clone());
    }
    if recent_start < messages.len() {
        compressed.extend_from_slice(&messages[recent_start..]);
    }
    compressed
}

fn call(n: usize) -> ToolCall {
    ToolCall {
        id: format!("call_{n}"),
        function: FunctionCall {
            name: "terminal".into(),
            arguments: format!("{{\"command\":\"cat part{n}.txt\"}}"),
        },
        extra_content: None,
    }
}

/// Histories, each with the number of recent messages to keep: no-ops, plain
/// turns, tool calls whose results sit at the boundary, a kept user message,
/// a result without its call, and a history that already holds a summary.
fn cases() -> Vec<(Vec<Message>, usize)> {
    let turns = vec![
        Message::system("System prompt"),
        Message::user("Question 1"),
        Message::assistant("Answer 1"),
        Message::user("Question 2"),
        Message::assistant("Answer 2"),
        Message::user("Question 3"),
        Message::assistant("Answer 3"),
    ];
    let six_calls = |note: Option<&str>| {
        let mut history = vec![
            Message::system("System prompt"),
            Message::user("List the files."),
            Message::assistant("part1.txt to part6.txt."),
            Message::user("Read the 6 files."),
            Message::assistant_with_tool_calls(None, (1..=6).map(call).collect()),
        ];
        history.extend(note.map(Message::system));
        history.extend((1..=6).map(|n| Message::tool_result(format!("call_{n}"), "x".repeat(40))));
        history
    };
    let mut one_user = vec![
        Message::system("System prompt"),
        Message::user("Read the 4 files."),
    ];
    for n in 1..=4 {
        one_user.push(Message::assistant_with_tool_calls(None, vec![call(n)]));
        one_user.push(Message::tool_result(
            format!("call_{n}"),
            format!("part {n}"),
        ));
    }
    let missing_call = vec![
        Message::system("System prompt"),
        Message::user("First."),
        Message::assistant("One."),
        Message::user("Second."),
        Message::assistant("Two."),
        Message::user("Third."),
        Message::tool_result("call_gone", "lost"),
        Message::assistant("Three."),
    ];
    let mut resumed = legacy_compress(&ContextCompressor::new(2), &turns, "");
    resumed.extend([
        Message::user("Question 4"),
        Message::assistant("Answer 4"),
        Message::user("Question 5"),
        Message::assistant("Answer 5"),
    ]);
    vec![
        (Vec::new(), 4),
        (turns[..3].to_vec(), 4),
        (turns.clone(), 2),
        (turns[1..].to_vec(), 1),
        (six_calls(None), 4),
        (six_calls(Some("Policy note")), 4),
        (one_user, 4),
        (missing_call, 4),
        (resumed, 2),
    ]
}

fn archive_dir(home: &tempfile::TempDir) -> PathBuf {
    home.path().join(tool_result_prune::PRUNED_SUBDIR)
}

fn files_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).map(|e| e.count()).unwrap_or(0)
}

/// The live summary and the ref its header names.
fn summary_and_ref(messages: &[Message]) -> (Message, String) {
    let summary = messages
        .iter()
        .find(|m| m.name.as_deref() == Some(SUMMARY_NAME))
        .expect("a summary")
        .clone();
    let content = summary.content.clone().unwrap_or_default();
    let reference = content
        .strip_prefix(HEADER_START)
        .and_then(|rest| rest.split_once(';'))
        .map(|(reference, _)| reference.to_string())
        .unwrap_or_else(|| panic!("no header in {content}"));
    assert_eq!(content.lines().next(), Some(header(&reference).as_str()));
    assert!(content
        .lines()
        .nth(1)
        .is_some_and(|line| line.starts_with("[Conversation summary]")));
    (summary, reference)
}

fn read_archive(dir: &Path, session_id: &str, reference: &str) -> Vec<Message> {
    let name = format!(
        "{}{reference}",
        tool_result_prune::session_prefix(session_id)
    );
    std::fs::read_to_string(dir.join(name))
        .expect("the archive")
        .lines()
        .map(|line| serde_json::from_str(line).expect("one message a line"))
        .collect()
}

#[test]
fn splitting_out_the_plan_changes_no_compression() {
    for (messages, recent) in cases() {
        let compressor = ContextCompressor::new(recent);
        for focus in ["", "question 2"] {
            assert_eq!(
                compressor.compress_with_focus(&messages, focus),
                legacy_compress(&compressor, &messages, focus),
                "{messages:?}"
            );
        }
    }
}

#[test]
fn with_lossless_mode_off_compaction_writes_nothing_and_adds_no_header() {
    for (messages, recent) in cases() {
        let home = tempfile::tempdir().unwrap();
        let mut cm = ContextManager::with_compressor(1_000_000, ContextCompressor::new(recent));
        cm.set_tool_result_archive(archive_dir(&home));
        for message in &messages {
            cm.add_message(message.clone());
        }
        cm.compress_now();

        let expected = legacy_compress(&ContextCompressor::new(recent), &messages, "");
        assert_eq!(cm.get_messages(), expected.as_slice());
        let transcripts: Vec<Vec<Message>> = if expected == messages {
            Vec::new()
        } else {
            vec![messages.clone()]
        };
        assert_eq!(cm.compressed_transcripts(), transcripts.as_slice());
        assert_eq!(files_in(&archive_dir(&home)), 0);
        assert!(!cm.get_messages().iter().any(|m| m
            .content
            .as_deref()
            .is_some_and(|c| c.contains(HEADER_START))));
    }
}

fn add(cm: &mut ContextManager, added: &mut Vec<Message>, message: Message) {
    added.push(message.clone());
    cm.add_message(message);
}

#[test]
fn repeated_lossless_compactions_lose_no_message_and_chain_their_summaries() {
    let home = tempfile::tempdir().unwrap();
    let dir = archive_dir(&home);
    let session = "lossless-session";
    let compressor = ContextCompressor::new(4);
    let mut cm = ContextManager::with_compressor(1_000_000, compressor.clone());
    cm.set_lossless_context(session, dir.clone());
    let mut added = Vec::new();
    add(&mut cm, &mut added, Message::system("System prompt"));
    let mut archives: Vec<Vec<Message>> = Vec::new();
    let mut previous: Option<(Message, String)> = None;

    for k in 0..4 {
        for message in [
            Message::user(format!("question {k}")),
            Message::assistant(format!("answer {k}")),
            Message::user(format!("task {k}")),
            Message::assistant_with_tool_calls(None, vec![call(k)]),
            Message::tool_result(format!("call_{k}"), format!("result {k}")),
            Message::assistant(format!("done {k}")),
            Message::user(format!("follow-up {k}")),
            Message::assistant(format!("reply {k}")),
        ] {
            add(&mut cm, &mut added, message);
        }
        let before = cm.get_messages().to_vec();
        let plan = compressor.plan(&before).expect("something to summarise");
        cm.compress_now();

        let (summary, reference) = summary_and_ref(cm.get_messages());
        let archive = read_archive(&dir, session, &reference);
        let span: Vec<Message> = before[..plan.system_end]
            .iter()
            .filter(|m| m.name.as_deref() == Some(SUMMARY_NAME))
            .chain(&before[plan.system_end..plan.recent_start])
            .cloned()
            .collect();
        assert_eq!(
            archive, span,
            "compaction {k} archives exactly what it replaced"
        );
        assert_eq!(
            cm.get_messages(),
            ContextCompressor::apply_plan(&before, plan, "")
                .iter()
                .map(|m| if m.name.as_deref() == Some(SUMMARY_NAME) {
                    summary.clone()
                } else {
                    m.clone()
                })
                .collect::<Vec<_>>()
                .as_slice(),
            "only the summary differs from a lossy compaction"
        );
        if let Some((summary_before, reference_before)) = &previous {
            assert_eq!(
                &archive[0],
                summary_before,
                "archive {k} starts with summary {}",
                k - 1
            );
            assert!(summary_before
                .content
                .as_deref()
                .is_some_and(|c| c.contains(&format!("ref={reference_before};"))));
        }
        previous = Some((summary, reference));
        archives.push(archive);
    }

    assert_eq!(cm.compressed_transcripts().len(), 4);
    assert_eq!(files_in(&dir), 4);
    let live = cm.get_messages();
    for message in &added {
        assert!(
            live.contains(message) || archives.iter().any(|a| a.contains(message)),
            "{message:?} was lost"
        );
    }
    let archived: Vec<&Message> = archives.iter().flatten().collect();
    assert!(archived.iter().any(|m| m
        .tool_calls
        .as_ref()
        .is_some_and(|calls| calls[0].id == "call_0")));
    assert!(archived
        .iter()
        .any(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some("call_0")));
}

#[test]
fn a_protected_head_is_neither_archived_nor_replaced() {
    let home = tempfile::tempdir().unwrap();
    let dir = archive_dir(&home);
    let mut cm = ContextManager::with_compressor(1_000_000, ContextCompressor::new(2));
    cm.set_lossless_context("prefill-session", dir.clone());
    let prefill = [
        Message::user("prefill question"),
        Message::assistant("prefill answer"),
    ];
    cm.add_message(Message::system("System prompt"));
    prefill.iter().cloned().for_each(|m| cm.add_message(m));
    cm.protect_prefill(1..3);
    let turns: Vec<Message> = (0..4)
        .flat_map(|i| {
            [
                Message::user(format!("q{i}")),
                Message::assistant(format!("a{i}")),
            ]
        })
        .collect();
    turns.iter().cloned().for_each(|m| cm.add_message(m));
    cm.compress_now();

    assert_eq!(cm.get_messages()[1..3], prefill);
    let (_, reference) = summary_and_ref(cm.get_messages());
    assert_eq!(
        read_archive(&dir, "prefill-session", &reference),
        turns[..6]
    );
}

#[test]
fn the_ref_is_a_bare_file_name_without_the_session() {
    let home = tempfile::tempdir().unwrap();
    let dir = archive_dir(&home);
    let session = "team/alpha:1 \u{e9}..\\x";
    let (messages, _) = cases().swap_remove(2);
    let (out, _) = compress(&ContextCompressor::new(2), &messages, session, &dir).unwrap();

    let (_, reference) = summary_and_ref(&out);
    assert!(!reference.is_empty());
    assert!(
        reference
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')),
        "{reference}"
    );
    assert!(reference.contains("_context_"), "{reference}");
    assert!(!reference.contains(&tool_result_prune::session_prefix(session)));
    assert!(!reference.contains("alpha"));
    assert!(dir
        .join(format!(
            "{}{reference}",
            tool_result_prune::session_prefix(session)
        ))
        .is_file());
}

#[test]
fn a_failed_archive_write_aborts_lossless_compaction_and_preserves_history() {
    let home = tempfile::tempdir().unwrap();
    // A file where the `cache` folder should be: the archive folder cannot be made.
    std::fs::write(home.path().join("cache"), "not a folder").unwrap();
    let dir = archive_dir(&home);
    for (messages, recent) in cases() {
        let compressor = ContextCompressor::new(recent);
        let would_compact = compressor.plan(&messages).is_some();
        let result = compress(&compressor, &messages, "s", &dir);
        if would_compact {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap(), (messages.clone(), None));
        }

        let mut on = ContextManager::with_compressor(1_000_000, compressor);
        on.set_lossless_context("s", dir.clone());
        for message in &messages {
            on.add_message(message.clone());
        }
        on.compress_now();
        assert_eq!(on.get_messages(), messages.as_slice());
        assert!(on.compressed_transcripts().is_empty());
        assert_eq!(on.take_lossless_unarchived(), would_compact);
    }
    assert!(home.path().join("cache").is_file());
}

#[test]
fn nothing_to_summarise_writes_no_archive() {
    let home = tempfile::tempdir().unwrap();
    let dir = archive_dir(&home);
    let messages = vec![Message::system("System prompt"), Message::user("Hi")];
    assert_eq!(
        compress(&ContextCompressor::new(4), &messages, "s", &dir).unwrap(),
        (messages.clone(), None)
    );
    assert!(!dir.exists());
}

#[test]
fn only_a_named_top_level_run_that_is_not_isolated_is_lossless() {
    assert_eq!(active_session(true, Some("s"), 0, false), Some("s"));
    assert_eq!(active_session(false, Some("s"), 0, false), None);
    assert_eq!(active_session(true, Some(""), 0, false), None);
    assert_eq!(active_session(true, None, 0, false), None);
    assert_eq!(active_session(true, Some("s"), 1, false), None);
    assert_eq!(active_session(true, Some("s"), 0, true), None);
}

#[test]
fn archive_temp_and_publish_handle_collisions_exhaustion_and_cleanup() {
    let home = tempfile::tempdir().unwrap();
    let dir = archive_dir(&home);
    std::fs::create_dir_all(&dir).unwrap();
    let pid = std::process::id();

    // open_temp_archive_with_limit: retries on AlreadyExists, errors on exhaustion and NotFound.
    let first_tmp = dir.join(format!(".tmp_context_{pid}_0"));
    std::fs::write(&first_tmp, b"taken").unwrap();
    let (second_tmp, file) = open_temp_archive_with_limit(&dir, 2).unwrap();
    drop(file);
    assert_eq!(second_tmp, dir.join(format!(".tmp_context_{pid}_1")));
    let exhausted = open_temp_archive_with_limit(&dir, 1).unwrap_err();
    assert_eq!(exhausted.kind(), io::ErrorKind::AlreadyExists);
    let missing = open_temp_archive_with_limit(&home.path().join("no_such_dir"), 2).unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);

    // publish_archive_with_limit: retries on AlreadyExists with `_1`, errors on exhaustion and NotFound.
    std::fs::write(dir.join("stem.txt"), b"existing").unwrap();
    let published = publish_archive_with_limit(&second_tmp, &dir, "stem", 2).unwrap();
    assert_eq!(published, dir.join("stem_1.txt"));
    let pub_exhausted = publish_archive_with_limit(&first_tmp, &dir, "stem", 1).unwrap_err();
    assert_eq!(pub_exhausted.kind(), io::ErrorKind::AlreadyExists);
    let pub_missing =
        publish_archive_with_limit(&dir.join("missing.tmp"), &dir, "fresh", 2).unwrap_err();
    assert_eq!(pub_missing.kind(), io::ErrorKind::NotFound);

    // archive_with_publish_limit: removes temporary file when publishing fails.
    std::fs::remove_file(&first_tmp).unwrap();
    let failed = archive_with_publish_limit(&[Message::user("hi")], "s", &dir, 0);
    assert!(failed.is_err());
    assert!(!first_tmp.exists());

    // HashWriter::flush delegates to the inner writer.
    struct FailFlush;
    impl io::Write for FailFlush {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }
    let mut hw = HashWriter {
        inner: FailFlush,
        hasher: Sha256::new(),
    };
    assert!(hw.flush().is_err());
}
