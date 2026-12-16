impl App {
    /// Append a UI-only message anchored to the current conversation size.
    pub fn push_ui_message(&mut self, message: hermes_core::Message) {
        self.ui_messages.push(UiTranscriptMessage {
            insert_at: self.messages.len(),
            message,
        });
    }

    /// Append a UI-only user transcript line.
    pub fn push_ui_user(&mut self, text: impl Into<String>) {
        self.push_ui_message(hermes_core::Message::user(text.into()));
    }

    /// Append a UI-only assistant transcript line.
    pub fn push_ui_assistant(&mut self, text: impl Into<String>) {
        self.push_ui_message(hermes_core::Message::assistant(text.into()));
    }

    /// Build the merged transcript for TUI rendering.
    ///
    /// This includes durable conversation history and UI-only events in
    /// chronological order, while preserving model-facing context purity.
    pub fn transcript_messages(&self) -> Vec<hermes_core::Message> {
        let mut merged = Vec::with_capacity(self.messages.len() + self.ui_messages.len());
        for idx in 0..=self.messages.len() {
            for ui in self.ui_messages.iter().filter(|m| m.insert_at == idx) {
                merged.push(ui.message.clone());
            }
            if idx < self.messages.len() {
                merged.push(self.messages[idx].clone());
            }
        }
        merged
    }

    fn prune_ui_after_current_messages(&mut self) {
        let cap = self.messages.len();
        self.ui_messages.retain(|m| m.insert_at <= cap);
    }

    /// Add what one agent run spent to the session's running total, which
    /// seeds the next run's cost guard. Call once for every run, whether or
    /// not its result is applied.
    pub fn count_run_cost(&mut self, result: &hermes_core::AgentResult) {
        let run_cost = result
            .session_cost_usd
            .or_else(|| result.usage.as_ref().and_then(|usage| usage.estimated_cost))
            .filter(|cost| cost.is_finite() && *cost >= 0.0);
        if let Some(run_cost) = run_cost {
            self.session_cost_usd += run_cost;
        }
    }

    /// The cost guard's note when it ended the last run, if it did.
    pub fn cost_guard_note(&self) -> Option<&str> {
        let last = self.messages.last()?;
        (last.role == hermes_core::MessageRole::System)
            .then_some(last.content.as_deref()?)
            .filter(|text| text.starts_with("Cost guard tripped"))
    }

    /// Apply the finalized messages returned by an agent run. Its cost is
    /// counted separately, by [`Self::count_run_cost`].
    pub fn apply_agent_result(&mut self, result: hermes_core::AgentResult) {
        let usage = result.usage.clone();
        self.last_usage = usage.clone();
        if let Some(usage) = usage {
            self.session_usage = Some(merge_usage_stats(self.session_usage.take(), &usage));
        }
        self.messages = result.messages;
        self.prune_ui_after_current_messages();
    }

    /// Apply finalized messages and persist the session snapshot.
    pub fn apply_agent_result_and_persist(
        &mut self,
        mut result: hermes_core::AgentResult,
    ) -> Result<(), AgentError> {
        let compressed = std::mem::take(&mut result.compressed_transcripts);
        self.apply_agent_result(result);
        self.persist_compressed_session_snapshot(&compressed).map(|_| ())
    }

    /// Count background jobs currently queued/running.
    pub fn running_background_job_count(&self) -> usize {
        let jobs_dir = hermes_config::hermes_home().join("background_jobs");
        let mut active = 0usize;
        let entries = match std::fs::read_dir(jobs_dir) {
            Ok(entries) => entries,
            Err(_) => return 0,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|v| v.to_str()) != Some("json") {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
                continue;
            };
            let status = value
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if matches!(status, "queued" | "running") {
                active += 1;
            }
        }
        active
    }

    /// Count sub-agent lineage files still marked as started.
    pub fn active_subagent_count(&self) -> usize {
        let subagents_dir = hermes_config::hermes_home().join("subagents");
        let mut active = 0usize;
        let entries = match std::fs::read_dir(subagents_dir) {
            Ok(entries) => entries,
            Err(_) => return 0,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|v| v.to_str()) != Some("json") {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
                continue;
            };
            let status = value
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if matches!(status, "started" | "running" | "background_pending") {
                active += 1;
            }
        }
        active
    }

    fn prune_session_snapshot_entry(
        entry: &SessionSnapshotEntry,
        total_bytes: &mut u64,
    ) -> Result<(), AgentError> {
        match std::fs::remove_file(&entry.path) {
            Ok(()) => {
                *total_bytes = total_bytes.saturating_sub(entry.size_bytes);
                Ok(())
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(AgentError::Io(format!(
                "Failed to prune session snapshot {}: {}",
                entry.path.display(),
                err
            ))),
        }
    }

    fn enforce_session_snapshot_guardrails(
        sessions_dir: &Path,
        preserve_path: &Path,
    ) -> Result<(), AgentError> {
        // An interactive save may prune any other snapshot, one-shot snapshots
        // first, so one-shot runs do not shorten interactive retention. A
        // one-shot save prunes only one-shot snapshots, itself last, so it never
        // evicts an interactive snapshot; when that cannot meet a limit, its own
        // snapshot is removed and the caller reports it. sessions.db is untouched.
        let preserve = preserve_path.to_path_buf();
        let oneshot_save = is_oneshot_snapshot_path(preserve_path);
        let prunable = |entry: &SessionSnapshotEntry| {
            if oneshot_save {
                is_oneshot_snapshot_path(&entry.path)
            } else {
                entry.path != preserve
            }
        };
        let mut entries = list_session_snapshot_entries(sessions_dir);
        // Oldest first within each group, from list_session_snapshot_entries;
        // the new snapshot goes last whatever the other files' dates.
        entries.sort_by_key(|entry| {
            (
                entry.path == preserve,
                !is_oneshot_snapshot_path(&entry.path),
            )
        });
        let mut total_bytes = entries.iter().map(|e| e.size_bytes).sum::<u64>();

        let max_files = snapshot_max_files();
        if max_files > 0 {
            while entries.len() > max_files {
                let Some(idx) = entries.iter().position(&prunable) else {
                    break;
                };
                let removed = entries.remove(idx);
                Self::prune_session_snapshot_entry(&removed, &mut total_bytes)?;
            }
        }

        let max_total_bytes = snapshot_max_total_bytes();
        if max_total_bytes > 0 {
            while total_bytes > max_total_bytes {
                let Some(idx) = entries.iter().position(&prunable) else {
                    break;
                };
                let removed = entries.remove(idx);
                Self::prune_session_snapshot_entry(&removed, &mut total_bytes)?;
            }
        }

        let min_free_bytes = snapshot_min_free_bytes();
        if min_free_bytes > 0 {
            if let Some(mut free_bytes) = available_disk_space_bytes(sessions_dir) {
                while free_bytes < min_free_bytes {
                    let Some(idx) = entries.iter().position(&prunable) else {
                        break;
                    };
                    let removed = entries.remove(idx);
                    Self::prune_session_snapshot_entry(&removed, &mut total_bytes)?;
                    free_bytes = available_disk_space_bytes(sessions_dir).unwrap_or(free_bytes);
                }
                if free_bytes < min_free_bytes && !oneshot_save {
                    return Err(AgentError::Io(format!(
                        "Session snapshot write blocked by disk guardrail: free={} bytes, required_min={} bytes (dir={})",
                        free_bytes,
                        min_free_bytes,
                        sessions_dir.display()
                    )));
                }
            }
        }
        Ok(())
    }

    /// Get a serializable snapshot of the current session info.
    pub fn session_info(&self) -> SessionInfo {
        SessionInfo {
            session_id: self.session_id.clone(),
            model: self.current_model.clone(),
            personality: self.current_personality.clone(),
            message_count: self.messages.len(),
            created_at: hermes_core::time::now_rfc3339(),
        }
    }

    /// Persist a JSON session snapshot to `<state_root>/sessions`.
    ///
    /// When `name_override` is provided, that value is used as the file stem.
    /// Otherwise the active `session_id` is used, and a non-empty session is
    /// also written to `sessions.db` so `session_search` can find it.
    pub fn persist_session_snapshot(
        &self,
        name_override: Option<&str>,
    ) -> Result<PathBuf, AgentError> {
        self.save_session(name_override, &[])
    }

    /// Persist the session after compressions replaced the turns in
    /// `compressed` (oldest first), keeping those turns searchable in
    /// `sessions.db`.
    pub fn persist_compressed_session_snapshot(
        &self,
        compressed: &[Vec<hermes_core::Message>],
    ) -> Result<PathBuf, AgentError> {
        self.save_session(None, compressed)
    }

    fn save_session(
        &self,
        name_override: Option<&str>,
        compressed: &[Vec<hermes_core::Message>],
    ) -> Result<PathBuf, AgentError> {
        let stem = name_override
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(self.session_id.as_str());
        if is_oneshot_session_id(stem) {
            return Err(AgentError::Config(format!(
                "Session names of the form '{ONESHOT_SESSION_ID_PREFIX}<uuid>' are reserved for one-shot runs."
            )));
        }
        let path = write_session_snapshot(
            &self.state_root,
            stem,
            &self.session_info(),
            None,
            self.session_cwd.as_deref(),
            &self.messages,
        )?;
        if name_override.is_none() && !self.messages.is_empty() {
            if let Err(err) = SessionPersistence::new(&self.state_root)
                .persist_session_after_compression(
                    &self.session_id,
                    compressed,
                    &self.messages,
                    Some(&self.current_model),
                    None,
                    None,
                )
            {
                tracing::warn!(
                    "session {} not written to sessions.db: {}",
                    self.session_id,
                    err
                );
            }
        }
        Ok(path)
    }
}

const ONESHOT_SESSION_ID_PREFIX: &str = "oneshot-";
const BACKGROUND_SESSION_ID_PREFIXES: &[&str] = &[
    "cronjob-",
    "cron-",
    "delegate-",
    "subagent-",
    "kanban-",
];
const BACKGROUND_SESSION_SOURCES: &[&str] = &[
    "oneshot",
    "cron",
    "cronjob",
    "delegate",
    "delegated",
    "subagent",
    "kanban",
    "tool",
];

/// Whether `id` names a one-shot run (`hermes -z`, `chat "<q>"`): the
/// `oneshot-` prefix and a UUID, as `save_oneshot_session` assigns. Other
/// names with the prefix stay ordinary sessions, as they were before.
pub fn is_oneshot_session_id(id: &str) -> bool {
    id.strip_prefix(ONESHOT_SESSION_ID_PREFIX)
        .is_some_and(|rest| Uuid::parse_str(rest).is_ok())
}

/// Whether `id` belongs to a background or automated run (`oneshot-<uuid>`,
/// `cronjob-*`, `cron-*`, `delegate-*`, `subagent-*`, `kanban-*`) that
/// `--resume latest` and bare `/resume` should skip.
pub fn is_background_session_id(id: &str) -> bool {
    if is_oneshot_session_id(id) {
        return true;
    }
    let lower = id.trim().to_ascii_lowercase();
    BACKGROUND_SESSION_ID_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// Whether a snapshot `source` or `platform` tag denotes a non-interactive
/// background run.
pub fn is_background_session_source(source: &str) -> bool {
    let lower = source.trim().to_ascii_lowercase();
    BACKGROUND_SESSION_SOURCES.contains(&lower.as_str())
}

/// Whether a snapshot file belongs to a one-shot run.
pub fn is_oneshot_snapshot_path(path: &Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(is_oneshot_session_id)
}

/// Whether a snapshot file name belongs to a non-interactive background run.
pub fn is_non_interactive_snapshot_path(path: &Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(is_background_session_id)
}

/// Keep spaces in path components, including at the end of a directory name.
pub fn snapshot_cwd(doc: &Value) -> Option<&str> {
    recorded_cwd(doc.get("cwd").and_then(Value::as_str), doc.get("session_info"))
}

fn recorded_cwd<'a>(cwd: Option<&'a str>, info: Option<&'a Value>) -> Option<&'a str> {
    [cwd, info.and_then(|v| v.get("cwd")).and_then(Value::as_str)]
        .into_iter()
        .flatten()
        .find(|cwd| !cwd.trim().is_empty())
}

/// Read one saved message using the same rules for selection and both resume commands.
pub fn resume_snapshot_message(item: &Value) -> Option<hermes_core::Message> {
    let role = item
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or("user")
        .trim()
        .to_ascii_lowercase();
    let content = item
        .get("content")
        .or_else(|| item.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut message = match role.as_str() {
        "system" => (!content.is_empty()).then(|| hermes_core::Message::system(content)),
        "assistant" => {
            let tool_calls = item.get("tool_calls").and_then(|value| {
                serde_json::from_value::<Vec<hermes_core::ToolCall>>(value.clone()).ok()
            });
            match tool_calls.filter(|calls| !calls.is_empty()) {
                Some(calls) => Some(hermes_core::Message::assistant_with_tool_calls(
                    (!content.is_empty()).then_some(content),
                    calls,
                )),
                None => (!content.is_empty()).then(|| hermes_core::Message::assistant(content)),
            }
        }
        "tool" => {
            let supplied_id = item.get("tool_call_id").and_then(|v| v.as_str());
            let has_text = item
                .get("content")
                .is_some_and(serde_json::Value::is_string);
            (!content.is_empty() || (has_text && supplied_id.is_some_and(|id| !id.is_empty())))
                .then(|| {
                    hermes_core::Message::tool_result(supplied_id.unwrap_or("tool_call"), content)
                })
        }
        _ => (!content.is_empty()).then(|| hermes_core::Message::user(content)),
    }?;
    message.name = item.get("name").and_then(Value::as_str).map(str::to_owned);
    message.reasoning_content = item
        .get("reasoning_content")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(message)
}

// Validate only as far as the first usable message. A startup snapshot may
// contain an empty array, but an array of unusable records is not a session.
fn snapshot_has_messages<'de, D: serde::Deserializer<'de>>(de: D) -> Result<bool, D::Error> {
    struct Messages;
    impl<'de> serde::de::Visitor<'de> for Messages {
        type Value = bool;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an array of session messages")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
            let mut empty = true;
            while let Some(item) = seq.next_element::<Value>()? {
                empty = false;
                if resume_snapshot_message(&item).is_some() {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    return Ok(true);
                }
            }
            if empty {
                Ok(false)
            } else {
                Err(serde::de::Error::custom("no usable messages"))
            }
        }
    }
    de.deserialize_seq(Messages)
}

/// Metadata for selecting saved sessions without allocating their transcripts.
pub struct SessionFileSummary {
    pub session_id: Option<String>,
    pub canonical: bool,
    background: bool,
    cwd: Option<String>,
    nonempty: bool,
}

pub fn session_file_summary(path: &Path) -> Option<SessionFileSummary> {
    read_snapshot(path).map(|(summary, _)| summary)
}

fn read_snapshot(path: &Path) -> Option<(SessionFileSummary, Vec<u8>)> {
    #[derive(serde::Deserialize)]
    struct Header {
        #[serde(default)]
        session_info: Value,
        source: Option<String>,
        platform: Option<String>,
        cwd: Option<String>,
        #[serde(deserialize_with = "snapshot_has_messages")]
        messages: bool,
    }

    let raw = std::fs::read(path).ok()?;
    let header: Header = serde_json::from_slice(&raw).ok()?;
    let info = &header.session_info;
    let session_id = info
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let canonical = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .zip(session_id)
        .is_some_and(|(stem, id)| stem.trim().eq_ignore_ascii_case(id));
    let background = session_id.map_or_else(
        || is_non_interactive_snapshot_path(path),
        is_background_session_id,
    )
        || [
            header.source.as_deref(),
            header.platform.as_deref(),
            info.get("source").and_then(Value::as_str),
            info.get("platform").and_then(Value::as_str),
        ]
        .into_iter()
        .flatten()
        .any(is_background_session_source);
    let summary = SessionFileSummary {
        session_id: session_id.map(str::to_owned),
        canonical,
        background,
        cwd: recorded_cwd(header.cwd.as_deref(), Some(info)).map(str::to_owned),
        nonempty: header.messages,
    };
    Some((summary, raw))
}

/// Return the exact bytes that passed automatic resume selection.
pub fn read_interactive_snapshot(
    path: &Path,
    workspace: Option<&Path>,
    require_nonempty: bool,
) -> Option<(SessionFileSummary, Vec<u8>)> {
    if is_oneshot_snapshot_path(path) {
        return None;
    }
    let (summary, raw) = read_snapshot(path)?;
    if summary.background || (require_nonempty && !(summary.canonical && summary.nonempty)) {
        return None;
    }
    if let (Some(dir), Some(cwd)) = (workspace, summary.cwd.as_deref()) {
        if !snapshot_cwd_matches(cwd, dir) {
            return None;
        }
    }
    Some((summary, raw))
}

/// Prefer populated canonical sessions. Within each group, prefer the
/// current workspace over untagged history. Never switch workspaces.
pub fn latest_interactive_snapshot<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    workspace: Option<&Path>,
    require_nonempty: bool,
) -> Option<usize> {
    let mut best = None;
    for (index, path) in paths.into_iter().enumerate() {
        let Some((summary, _)) = read_interactive_snapshot(path, workspace, require_nonempty) else {
            continue;
        };
        let legacy = workspace.is_some() && summary.cwd.is_none();
        let populated = summary.canonical && summary.nonempty;
        if populated && !legacy {
            return Some(index);
        }
        let rank = (!populated, legacy, !summary.canonical);
        if best.is_none_or(|(previous, _)| rank < previous) {
            best = Some((rank, index));
        }
    }
    best.map(|(_, index)| index)
}

/// Returns whether a snapshot's recorded `cwd` refers to `workspace`.
pub fn snapshot_cwd_matches(recorded: &str, workspace: &Path) -> bool {
    if recorded.trim().is_empty() {
        return false;
    }
    let rec_path = Path::new(recorded);
    if rec_path == workspace {
        return true;
    }
    if let (Ok(a), Ok(b)) = (rec_path.canonicalize(), workspace.canonicalize()) {
        return a == b;
    }
    #[cfg(windows)]
    {
        recorded.eq_ignore_ascii_case(&workspace.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// The session id to save under after resuming the snapshot of session `id`.
/// A one-shot run is finished, so resuming one starts a new session and its
/// own snapshot and `sessions.db` row stay as saved.
pub fn resumed_session_id(id: &str) -> String {
    if is_oneshot_session_id(id) {
        Uuid::new_v4().to_string()
    } else {
        id.to_string()
    }
}

/// Write `<state_root>/sessions/<stem>.json`, then apply the snapshot limits.
fn write_session_snapshot(
    state_root: &Path,
    stem: &str,
    session_info: &SessionInfo,
    source: Option<&str>,
    session_cwd: Option<&str>,
    messages: &[hermes_core::Message],
) -> Result<PathBuf, AgentError> {
    let sessions_dir = state_root.join("sessions");
    std::fs::create_dir_all(&sessions_dir).map_err(|e| {
        AgentError::Io(format!(
            "Failed to create sessions dir {}: {}",
            sessions_dir.display(),
            e
        ))
    })?;
    let path = sessions_dir.join(format!("{stem}.json"));
    let mut payload = serde_json::json!({
        "session_info": session_info,
        "messages": messages.iter().map(|m| {
            serde_json::json!({
                "role": format!("{:?}", m.role),
                "content": m.content.as_deref().unwrap_or(""),
                "tool_call_id": m.tool_call_id,
                "tool_calls": m.tool_calls,
                "name": m.name,
                "reasoning_content": m.reasoning_content,
            })
        }).collect::<Vec<_>>(),
    });
    if let Some(source) = source {
        payload["source"] = Value::from(source);
    }
    if let Some(cwd) = session_cwd {
        payload["cwd"] = Value::from(cwd);
    } else if let Ok(cwd) = std::env::current_dir() {
        payload["cwd"] = Value::from(cwd.to_string_lossy().into_owned());
    }
    let json = serde_json::to_string_pretty(&payload)
        .map_err(|e| AgentError::Config(format!("Failed to serialize session snapshot: {e}")))?;
    std::fs::write(&path, json).map_err(|e| {
        AgentError::Io(format!(
            "Failed to write session snapshot {}: {}",
            path.display(),
            e
        ))
    })?;
    App::enforce_session_snapshot_guardrails(&sessions_dir, &path)?;
    Ok(path)
}

/// Save a finished one-shot run as a session: a `sessions.db` row (platform
/// `oneshot`, no title) for `session_search`, then a snapshot for `sessions list`.
/// Returns whether the snapshot was kept: it is not when only interactive
/// snapshots could be pruned to meet the snapshot limits.
pub fn save_oneshot_session(
    state_root: &Path,
    model: &str,
    personality: Option<String>,
    messages: &[hermes_core::Message],
    compressed: &[Vec<hermes_core::Message>],
) -> Result<bool, AgentError> {
    let session_id = format!("{ONESHOT_SESSION_ID_PREFIX}{}", Uuid::new_v4());
    SessionPersistence::new(state_root).persist_session_after_compression(
        &session_id,
        compressed,
        messages,
        Some(model),
        Some("oneshot"),
        None,
    )?;
    let session_info = SessionInfo {
        session_id: session_id.clone(),
        model: model.to_string(),
        personality,
        message_count: messages.len(),
        created_at: hermes_core::time::now_rfc3339(),
    };
    let path = write_session_snapshot(
        state_root,
        &session_id,
        &session_info,
        Some("oneshot"),
        None,
        messages,
    )?;
    Ok(path.exists())
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "session_snapshots_coverage_gen.rs"]
mod coverage_gen_app_app_impl_interaction_session_snapshots;
