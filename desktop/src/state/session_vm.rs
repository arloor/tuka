use crate::api::types::{ErrorView, EventPart, EventView, UsageView};
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::state::patch::{FileOp, PatchFile, applied_change};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, PartialEq, Eq)]
pub enum WorkCommand<'a> {
    Plan(&'a str),
    Approve { ticket: &'a str, note: &'a str },
    Keep(Option<&'a str>),
}

impl<'a> WorkCommand<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        fn split_word(text: &str) -> (&str, &str) {
            let text = text.trim();
            let end = text.find(char::is_whitespace).unwrap_or(text.len());
            (&text[..end], text[end..].trim_start())
        }

        let (command, rest) = split_word(text);
        let (ticket, note) = split_word(rest);
        let valid_ticket = || {
            ticket.len() == 36
                && ticket.bytes().enumerate().all(|(i, byte)| match i {
                    8 | 13 | 18 | 23 => byte == b'-',
                    _ => byte.is_ascii_hexdigit(),
                })
        };
        match command {
            "/plan" => Some(Self::Plan(rest)),
            "/approve" if valid_ticket() => Some(Self::Approve { ticket, note }),
            "/keep" if rest.is_empty() => Some(Self::Keep(None)),
            "/keep" if note.is_empty() && valid_ticket() => Some(Self::Keep(Some(ticket))),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactStatus {
    Pending,
    Approved,
    Kept,
    Historical,
    Current,
}

pub struct WorkDocument<'a> {
    pub file_path: Option<&'a str>,
    pub file: Option<&'a str>,
    pub artifact_id: Option<&'a str>,
    pub unavailable: bool,
    pub source: Option<&'a str>,
    pub key: String,
    pub kind: &'a str,
    pub title: &'a str,
    pub markdown: &'a str,
    pub revision: u64,
    pub ticket: Option<&'a str>,
    pub status: ArtifactStatus,
}

impl<'a> WorkDocument<'a> {
    pub fn from_call(call: &'a ToolCallItem) -> Option<Self> {
        if call.name != "write_artifact" {
            return None;
        }
        let args = call.args.as_ref()?;
        let result = call.result.as_ref()?;
        let kind = args["type"].as_str()?;
        if !matches!(kind, "implementation_plan" | "walkthrough") {
            return None;
        }
        let id = result["work_id"].as_str()?;
        let revision = result["revision"].as_u64()?;
        let ticket = match WorkCommand::parse(result["approval"].as_str().unwrap_or("")) {
            Some(WorkCommand::Approve { ticket, note: "" }) if kind == "implementation_plan" => {
                Some(ticket)
            }
            _ => None,
        };
        Some(Self {
            file_path: result["file_path"].as_str(),
            file: result["file"].as_str(),
            artifact_id: result["artifact_id"].as_str(),
            source: result["source"].as_str(),
            unavailable: result["file_unavailable"].as_bool().unwrap_or(false),
            key: format!("{id}:{kind}:{revision}"),
            kind,
            revision,
            ticket,
            title: args["title"].as_str()?,
            markdown: args["content"].as_str()?,
            status: ArtifactStatus::Current,
        })
    }

    pub fn is_plan(&self) -> bool {
        self.kind == "implementation_plan"
    }
}

#[derive(Default)]
pub struct WorkArtifacts<'a> {
    pub documents: Vec<WorkDocument<'a>>,
    pub todos: Option<&'a [Value]>,
}

impl<'a> WorkArtifacts<'a> {
    pub fn pending(&self) -> Option<&WorkDocument<'a>> {
        self.documents
            .iter()
            .find(|doc| doc.status == ArtifactStatus::Pending)
    }
}

pub fn todo_progress(items: &[Value]) -> (usize, usize) {
    (
        items
            .iter()
            .filter(|item| item["status"] == "completed")
            .count(),
        items.len(),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageAttachmentView {
    pub name: String,
    pub mime_type: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileAttachmentView {
    pub name: String,
    pub mime_type: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallItem {
    pub invocation_id: String,
    pub call_id: String,
    pub name: String,
    pub args: Option<Value>,
    pub patch_files: Vec<PatchFile>,
    pub result: Option<Value>,
    pub completed: bool,
}

impl ToolCallItem {
    fn from_part(invocation_id: &str, part: &EventPart) -> Self {
        let patch_files = if part.name == "apply_patch" {
            part.args
                .as_ref()
                .and_then(|args| args.get("patch"))
                .and_then(Value::as_str)
                .map(PatchFile::parse)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Self {
            invocation_id: invocation_id.into(),
            call_id: part.call_id.clone(),
            name: part.name.clone(),
            args: part.args.clone(),
            patch_files,
            result: None,
            completed: false,
        }
    }

    /// Returns true when the recorded tool result indicates a user-initiated
    /// stop/interruption rather than an unexpected tool execution error.
    pub fn is_interrupted_result(&self) -> bool {
        let Some(res) = &self.result else {
            return false;
        };
        if res
            .get("error_code")
            .and_then(|v| v.as_str())
            .is_some_and(|code| code.eq_ignore_ascii_case("cancelled"))
        {
            return true;
        }
        if res
            .get("stop_reason")
            .and_then(|v| v.as_str())
            .is_some_and(|reason| {
                reason.eq_ignore_ascii_case("cancelled")
                    || reason.eq_ignore_ascii_case("user_steer")
                    || reason.eq_ignore_ascii_case("human_takeover")
            })
        {
            return true;
        }
        let Some(err) = res.get("error").and_then(|v| v.as_str()) else {
            return false;
        };
        let lower = err.trim().to_ascii_lowercase();
        lower.starts_with("interrupted:")
            || lower.starts_with("aborted:")
            || lower.contains(": cancelled:")
            || lower.contains("subagent cancelled")
            || lower.contains("request was cancelled")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchedFileItem {
    pub path: String,
    pub op: FileOp,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostedToolStatusItem {
    pub call_id: String,
    pub name: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompactionStatusItem {
    pub call_id: String,
    pub status: String,
    pub summary: String,
    pub trigger: Option<String>,
    pub budget_before: Option<i32>,
    pub budget_after: Option<i32>,
    pub event_count: Option<u64>,
}

impl CompactionStatusItem {
    pub fn from_part(part: &EventPart) -> Self {
        let obj = part.result.as_ref().and_then(Value::as_object);
        let read_i32 = |key: &str| {
            obj.and_then(|map| map.get(key))
                .and_then(Value::as_i64)
                .filter(|&v| v > 0)
                .and_then(|v| i32::try_from(v).ok())
        };
        let read_u64 = |key: &str| {
            obj.and_then(|map| map.get(key))
                .and_then(Value::as_u64)
                .filter(|&v| v > 0)
        };
        let trigger = obj
            .and_then(|map| map.get("trigger"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        Self {
            call_id: part.call_id.clone(),
            status: part.status.clone(),
            summary: part.text.clone(),
            trigger,
            budget_before: read_i32("budgetBefore"),
            budget_after: read_i32("budgetAfter"),
            event_count: read_u64("eventCount"),
        }
    }
}

/// Ordered content segment within a single model response (`DisplayTurn`),
/// preserving interleaved `thinking` / `hosted_tool_status` / `tool_call` / `text`
/// ordering emitted by the provider and daemon projector.
#[derive(Debug, Clone)]
pub enum TurnSegment {
    HostedTools(std::ops::Range<usize>),
    Thinking(IncrementalMarkdownDoc),
    ToolCalls(std::ops::Range<usize>),
    Text(IncrementalMarkdownDoc),
}

#[derive(Debug, Clone)]
pub struct DisplayTurn {
    pub key: String,
    pub event_id: String,
    pub response_id: String,
    pub invocation_id: String,
    pub author: String,
    pub partial: bool,
    pub timestamp: String,
    /// Plain text for user turns (user bubbles are rendered as selectable text, not Markdown).
    pub user_text: String,
    pub images: Vec<ImageAttachmentView>,
    pub files: Vec<FileAttachmentView>,
    pub tool_calls: Vec<ToolCallItem>,
    pub hosted_tools: Vec<HostedToolStatusItem>,
    pub compaction: Option<CompactionStatusItem>,
    /// Ordered segments within an assistant turn (single parsed representation for Markdown/thinking).
    pub segments: Vec<TurnSegment>,
    pub usage: Option<UsageView>,
    pub error: Option<ErrorView>,
}

impl DisplayTurn {
    fn new(event: &EventView, key: String) -> Self {
        Self {
            key,
            event_id: event.id.clone(),
            response_id: event.response_id.clone(),
            invocation_id: event.invocation_id.clone(),
            author: event.author.clone(),
            partial: event.partial,
            timestamp: event.timestamp.clone(),
            user_text: String::new(),
            images: Vec::new(),
            files: Vec::new(),
            tool_calls: Vec::new(),
            hosted_tools: Vec::new(),
            compaction: None,
            segments: Vec::new(),
            usage: event.usage.clone(),
            error: event.error.clone(),
        }
    }

    pub fn thinking_key(&self, index: usize) -> String {
        format!("think:{}:{index}", self.invocation_id)
    }

    pub fn segment_thinking_key(&self, turn_idx: usize, seg_idx: usize) -> String {
        if seg_idx == 0 {
            self.thinking_key(turn_idx)
        } else {
            format!("think:{}:{turn_idx}:seg{seg_idx}", self.invocation_id)
        }
    }

    pub fn segment_element_id(&self, turn_idx: usize, seg_idx: usize) -> String {
        if seg_idx == 0 {
            format!("turn:{turn_idx}:{}", self.key)
        } else {
            format!("turn:{turn_idx}:{}:seg{seg_idx}", self.key)
        }
    }

    pub fn has_text(&self) -> bool {
        if self.is_user() {
            !self.user_text.is_empty()
        } else {
            self.segments.iter().any(
                |seg| matches!(seg, TurnSegment::Text(doc) if !doc.raw_text().trim().is_empty()),
            )
        }
    }

    pub fn has_thinking(&self) -> bool {
        self.segments.iter().any(
            |seg| matches!(seg, TurnSegment::Thinking(doc) if !doc.raw_text().trim().is_empty()),
        )
    }

    pub fn is_compaction(&self) -> bool {
        self.compaction.is_some()
    }

    #[cfg(test)]
    pub fn raw_text(&self) -> String {
        if self.is_user() {
            return self.user_text.clone();
        }
        let mut out = String::new();
        for seg in &self.segments {
            if let TurnSegment::Text(doc) = seg {
                out.push_str(doc.raw_text());
            }
        }
        out
    }

    #[cfg(test)]
    pub fn raw_thinking(&self) -> String {
        let mut out = String::new();
        for seg in &self.segments {
            if let TurnSegment::Thinking(doc) = seg {
                out.push_str(doc.raw_text());
            }
        }
        out
    }

    /// Returns all visible prose across this turn's text segments for response-level copy.
    pub fn full_response_text(&self) -> String {
        if self.is_user() {
            return self.user_text.clone();
        }
        let mut out = String::new();
        for seg in &self.segments {
            if let TurnSegment::Text(doc) = seg {
                let text = doc.raw_text();
                if text.trim().is_empty() {
                    continue;
                }
                if !out.is_empty() && !out.ends_with('\n') && !text.starts_with('\n') {
                    out.push_str("\n\n");
                }
                out.push_str(text);
            }
        }
        out
    }

    pub fn is_user(&self) -> bool {
        self.author == "user"
    }
}

/// Read-only ViewModel for a single conversation session, derived purely from
/// ADK/Tuka `EventView` records in arrival/replay order.
///
/// Follows `references/frontend-interaction-model.md`:
/// - Canonical event ID deduplication (partial chunks may share the same ID)
/// - Partial deltas accumulate per `responseId`; `reset=true` drops only the
///   in-flight partial preview for that `responseId`
/// - Non-partial canonical snapshots replace matching `responseId` previews in place
/// - Tool calls & responses pair by `(invocationId, callId)`
/// - Provider-hosted tool statuses update in place by `callId`
#[derive(Debug, Clone, Default)]
pub struct SessionViewModel {
    pub session_id: String,
    pub title: String,
    pub model: String,
    pub source: String,
    pub running: bool,
    pub workspace_roots: Vec<String>,
    pub turns: Vec<DisplayTurn>,
    seen_event_ids: HashSet<String>,
    work_mode: Option<bool>,
    /// Maps `(invocation_id, call_id)` -> `(turn_index, tool_index)` for pairing tool results.
    tool_index: HashMap<(String, String), (usize, usize)>,
    /// Maps `response_id` -> index in `turns` of the active partial preview.
    partial_by_response: HashMap<String, usize>,
    /// Monotonic revision bumped on every mutation to `turns` or tool results.
    revision: u64,
}

impl SessionViewModel {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Self::default()
        }
    }

    /// Rebuilds the ViewModel from an authoritative persisted session snapshot.
    pub fn from_replay(
        session_id: String,
        title: String,
        model: String,
        source: String,
        running: bool,
        events: &[EventView],
    ) -> Self {
        let mut vm = Self {
            session_id,
            title,
            model,
            source,
            running,
            ..Self::default()
        };
        for event in events {
            vm.apply_event(event);
        }
        vm
    }

    /// Drops any unfinished local partial previews before reconnecting via `run_events`.
    pub fn drop_partial_previews(&mut self) {
        let before = self.turns.len();
        self.turns.retain(|t| !t.partial);
        self.partial_by_response.clear();
        self.rebuild_tool_index();
        if self.turns.len() != before {
            self.bump_revision();
        }
    }

    /// Returns files modified or written by the agent during this session in order of first touch.
    pub fn touched_files(&self) -> Vec<TouchedFileItem> {
        let mut order: Vec<String> = Vec::new();
        let mut stats: HashMap<String, (FileOp, usize)> = HashMap::new();
        let mut record = |path: &str, op| {
            let path = path.trim();
            if path.is_empty() {
                return;
            }
            if let Some(entry) = stats.get_mut(path) {
                entry.0 = op;
                entry.1 += 1;
            } else {
                order.push(path.to_string());
                stats.insert(path.to_string(), (op, 1));
            }
        };
        for turn in &self.turns {
            for tc in &turn.tool_calls {
                match tc.name.as_str() {
                    "Edit" | "Write" => {
                        if let Some(path) = tc.args.as_ref().and_then(|a| a.get("path")?.as_str()) {
                            record(
                                path,
                                if tc.name == "Write" {
                                    FileOp::Write
                                } else {
                                    FileOp::Edit
                                },
                            );
                        }
                    }
                    "apply_patch" => {
                        if let Some(changes) = tc
                            .result
                            .as_ref()
                            .and_then(|r| r.get("changes")?.as_array())
                        {
                            for (path, op) in changes.iter().filter_map(applied_change) {
                                record(path, op);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        order
            .into_iter()
            .filter_map(|path| {
                stats
                    .remove(&path)
                    .map(|(op, count)| TouchedFileItem { path, op, count })
            })
            .collect()
    }

    /// Aggregates token usage across all turns in this session.
    #[cfg(test)]
    pub fn total_usage(&self) -> UsageView {
        let mut total = UsageView::default();
        for turn in &self.turns {
            if let Some(u) = &turn.usage {
                total.input_tokens += u.input_tokens;
                total.output_tokens += u.output_tokens;
                total.thinking_tokens += u.thinking_tokens;
                total.cached_tokens += u.cached_tokens;
                total.cache_write_tokens += u.cache_write_tokens;
                total.total_tokens += u.total_tokens;
            }
        }
        total
    }

    /// Replay the mode indicator. Authorization always belongs to the daemon.
    pub fn reviewing_plan(&self) -> bool {
        if let Some(mode) = self.work_mode {
            return mode;
        }
        self.turns
            .iter()
            .rev()
            .filter(|turn| turn.is_user())
            .find_map(|turn| match turn.user_text.split_whitespace().next() {
                Some("/plan") => Some(true),
                Some("/approve" | "/keep") => Some(false),
                _ => None,
            })
            .unwrap_or(false)
    }

    pub fn work_artifacts(&self) -> WorkArtifacts<'_> {
        use ArtifactStatus::*;
        let mut artifacts = WorkArtifacts::default();
        let mut by_id = HashMap::new();
        let mut latest_plan: Option<usize> = None;
        let mut latest_walkthrough: Option<usize> = None;
        let mut pending: Option<usize> = None;
        let mut reviewing = false;
        for turn in &self.turns {
            if turn.is_user() {
                if let Some(WorkCommand::Approve { ticket, .. }) =
                    WorkCommand::parse(&turn.user_text)
                    && let Some(doc) = artifacts.documents.iter_mut().find(|d| {
                        d.artifact_id.is_some() && d.ticket == Some(ticket) && d.status == Pending
                    })
                {
                    doc.status = Approved;
                }
                let pending_ticket = pending.and_then(|index| artifacts.documents[index].ticket);
                let status = match WorkCommand::parse(&turn.user_text) {
                    Some(WorkCommand::Plan(_)) => {
                        reviewing = true;
                        Some(Historical)
                    }
                    Some(WorkCommand::Approve { ticket, .. }) if pending_ticket == Some(ticket) => {
                        reviewing = false;
                        Some(Approved)
                    }
                    Some(WorkCommand::Keep(ticket))
                        if reviewing && (ticket.is_none() || pending_ticket == ticket) =>
                    {
                        reviewing = false;
                        artifacts.todos = None;
                        Some(Kept)
                    }
                    _ => None,
                };
                if let Some(status) = status
                    && let Some(index) = pending.take()
                {
                    if status != Historical || artifacts.documents[index].artifact_id.is_none() {
                        artifacts.documents[index].status = status;
                    }
                }
            }
            for call in &turn.tool_calls {
                if call.name == "update_todos"
                    && call.result.as_ref().is_some_and(|result| {
                        result["work_id"].is_string() && result["revision"].is_u64()
                    })
                    && let Some(items) =
                        call.args.as_ref().and_then(|args| args["todos"].as_array())
                {
                    artifacts.todos = Some(items);
                }
                let Some(mut doc) = WorkDocument::from_call(call) else {
                    continue;
                };
                let index = artifacts.documents.len();
                let latest = if doc.is_plan() {
                    pending = doc.ticket.map(|_| index);
                    if pending.is_some() {
                        reviewing = true;
                        doc.status = Pending;
                    }
                    &mut latest_plan
                } else {
                    &mut latest_walkthrough
                };
                if let Some(previous) = if let Some(id) = doc.artifact_id {
                    by_id.insert(id, index)
                } else {
                    latest.replace(index)
                } {
                    artifacts.documents[previous].status = Historical;
                }
                artifacts.documents.push(doc);
            }
        }
        artifacts.documents.reverse();
        artifacts
    }

    /// Counts total tool invocations across the session.
    pub fn tool_call_count(&self) -> usize {
        self.turns.iter().map(|t| t.tool_calls.len()).sum()
    }

    /// Returns a live human-readable activity description for the currently running task.
    pub fn active_status_label(&self) -> String {
        if !self.running {
            return String::new();
        }
        for turn in self.turns.iter().rev() {
            if turn.is_user() {
                break;
            }
            if let Some(comp) = &turn.compaction {
                if comp.status == "compacting" {
                    return "正在压缩上下文…".into();
                }
            }
            if let Some(tc) = turn.tool_calls.iter().rev().find(|c| !c.completed) {
                if tc.name == "ask_user" {
                    return "正在等待你的回复…".into();
                }
                if tc.name == "update_todos" {
                    return tc
                        .args
                        .as_ref()
                        .and_then(|args| args["todos"].as_array())
                        .map(|items| {
                            let (done, total) = todo_progress(items);
                            format!("正在更新任务清单 · {done}/{total}")
                        })
                        .unwrap_or_else(|| "正在更新任务清单…".into());
                }
                let target = tc
                    .args
                    .as_ref()
                    .and_then(|a| {
                        a.get("command")
                            .or_else(|| a.get("task"))
                            .or_else(|| a.get("path"))
                            .or_else(|| a.get("pattern"))
                            .or_else(|| a.get("query"))
                            .or_else(|| a.get("url"))
                            .and_then(|v| v.as_str())
                    })
                    .unwrap_or("");
                let short: String = target.chars().take(48).collect();
                let verb = match tc.name.as_str() {
                    "shell" | "bash" | "bash_session" => "正在执行命令",
                    "browser_agent" => "正在使用浏览器子代理",
                    "computer_agent" => "正在使用桌面操控子代理",
                    "Edit" => "正在编辑文件",
                    "apply_patch" => "正在应用补丁",
                    "Write" => "正在写入文件",
                    "Read" => "正在读取文件",
                    "Grep" => "正在检索代码",
                    "Glob" => "正在查找文件",
                    "write_artifact" => "正在保存工作产物",
                    "read_artifact" => "正在读取工作产物",
                    other => other,
                };
                return if short.is_empty() {
                    format!("{verb}…")
                } else {
                    format!("{verb}: {short}")
                };
            }
            if turn.partial {
                if turn.has_text() {
                    return "正在撰写结论与代码说明…".into();
                }
                if turn.has_thinking() {
                    return "正在推理与规划改动…".into();
                }
            }
        }
        "正在分析任务与仓库上下文…".into()
    }

    pub fn apply_event(&mut self, event: &EventView) {
        // ADK reuses the final event ID for every delta in a streamed response.
        // Only canonical snapshots enter the dedup set; otherwise the first
        // thinking token suppresses all remaining deltas and the final answer.
        if !event.id.is_empty() {
            if self.seen_event_ids.contains(&event.id) {
                self.reconcile_stored_compaction(event);
                self.bump_revision();
                return;
            }
            if !event.partial {
                self.seen_event_ids.insert(event.id.clone());
            }
        }

        if event.author == "system"
            && let Some(mode) = event.parts.iter().find(|p| p.part_type == "work_mode")
        {
            self.work_mode = Some(mode.status == "plan");
            self.bump_revision();
            return;
        }
        if event.author == "user"
            && event
                .parts
                .iter()
                .any(|p| p.part_type == "text" && WorkCommand::parse(&p.text).is_some())
        {
            self.work_mode = None;
        }
        // Stream retry reset: remove ONLY the partial preview with the same responseId.
        if event.reset && event.partial {
            if !event.response_id.is_empty() {
                self.drop_partial_response(&event.response_id);
                self.bump_revision();
            }
            return;
        }

        // Tool results attach to their originating tool_call by (invocationId, callId).
        let is_pure_tool_response = !event.partial
            && !event.parts.is_empty()
            && event.parts.iter().all(|p| p.part_type == "tool_result")
            && event.error.is_none();

        if is_pure_tool_response {
            self.apply_tool_results(&event.invocation_id, &event.parts);
            self.bump_revision();
            return;
        }

        if event.partial {
            self.apply_partial(event);
        } else {
            self.apply_canonical(event);
        }
        self.bump_revision();
    }

    fn reconcile_stored_compaction(&mut self, event: &EventView) {
        if event.partial || event.response_id.is_empty() {
            return;
        }
        let Some(part) = event
            .parts
            .iter()
            .find(|part| part.part_type == "compaction" && part.status == "completed")
        else {
            return;
        };
        let Some(turn) = self.turns.iter_mut().find(|turn| {
            turn.event_id == event.id
                && turn
                    .compaction
                    .as_ref()
                    .is_some_and(|c| c.status == "completed")
        }) else {
            return;
        };

        // Keep the persisted turn in place; replay links it to the live attempt.
        turn.response_id.clone_from(&event.response_id);
        if !event.invocation_id.is_empty() {
            turn.invocation_id.clone_from(&event.invocation_id);
        }
        if let Some(stored) = turn.compaction.as_mut() {
            let live = CompactionStatusItem::from_part(part);
            if stored.summary.is_empty() {
                stored.summary = live.summary;
            }
            stored.trigger = live.trigger.or(stored.trigger.take());
            stored.budget_before = live.budget_before.or(stored.budget_before);
            stored.budget_after = live.budget_after.or(stored.budget_after);
            stored.event_count = live.event_count.or(stored.event_count);
        }
        self.drop_partial_response(&event.response_id);
    }

    fn drop_partial_response(&mut self, response_id: &str) {
        if let Some(idx) = self.partial_by_response.remove(response_id)
            && self.turns.get(idx).is_some_and(|turn| turn.partial)
        {
            self.turns.remove(idx);
            self.rebuild_indices();
        }
    }

    fn apply_partial(&mut self, event: &EventView) {
        if !event.response_id.is_empty()
            && event
                .parts
                .iter()
                .any(|part| part.part_type == "compaction")
            && self.turns.iter().any(|turn| {
                !turn.partial && turn.response_id == event.response_id && turn.is_compaction()
            })
        {
            return;
        }
        let resp_key = response_identity(event);
        if let Some(&idx) = self.partial_by_response.get(&resp_key) {
            if idx < self.turns.len() && self.turns[idx].partial {
                let turn = &mut self.turns[idx];
                apply_parts_incremental(turn, &event.parts);
                if event.usage.is_some() {
                    turn.usage = event.usage.clone();
                }
                if event.error.is_some() {
                    turn.error = event.error.clone();
                }
                return;
            }
        }
        let mut turn = DisplayTurn::new(event, format!("partial:{resp_key}"));
        apply_parts_incremental(&mut turn, &event.parts);
        let idx = self.turns.len();
        self.turns.push(turn);
        self.partial_by_response.insert(resp_key, idx);
    }

    fn apply_canonical(&mut self, event: &EventView) {
        let resp_key = response_identity(event);
        let mut canonical = DisplayTurn::new(
            event,
            if !event.id.is_empty() {
                format!("event:{}", event.id)
            } else {
                format!("canonical:{resp_key}:{}", self.turns.len())
            },
        );
        canonical.partial = false;

        enum PendingSegment {
            HostedTools(std::ops::Range<usize>),
            Thinking(String),
            ToolCalls(std::ops::Range<usize>),
            Text(String),
        }

        let mut tool_results_inline = Vec::new();
        let mut raw_segments: Vec<PendingSegment> = Vec::new();
        let is_user = canonical.is_user();
        for part in &event.parts {
            match part.part_type.as_str() {
                "thinking" => {
                    if !is_user && !part.text.is_empty() {
                        if let Some(PendingSegment::Thinking(buf)) = raw_segments.last_mut() {
                            buf.push_str(&part.text);
                        } else {
                            raw_segments.push(PendingSegment::Thinking(part.text.clone()));
                        }
                    }
                }
                "text" => {
                    if !part.text.is_empty() {
                        if is_user {
                            canonical.user_text.push_str(&part.text);
                        } else if let Some(PendingSegment::Text(buf)) = raw_segments.last_mut() {
                            buf.push_str(&part.text);
                        } else {
                            raw_segments.push(PendingSegment::Text(part.text.clone()));
                        }
                    }
                }
                "image" => canonical.images.push(ImageAttachmentView {
                    name: part.name.clone(),
                    mime_type: part.mime_type.clone(),
                    url: part.url.clone(),
                }),
                "file" => canonical.files.push(FileAttachmentView {
                    name: part.name.clone(),
                    mime_type: part.mime_type.clone(),
                    url: part.url.clone(),
                }),
                "tool_call" => {
                    let tool_idx = canonical.tool_calls.len();
                    canonical
                        .tool_calls
                        .push(ToolCallItem::from_part(&event.invocation_id, part));
                    if let Some(PendingSegment::ToolCalls(range)) = raw_segments.last_mut()
                        && range.end == tool_idx
                        && part.name != "write_artifact"
                        && canonical.tool_calls[range.start].name != "write_artifact"
                    {
                        range.end += 1;
                    } else {
                        raw_segments.push(PendingSegment::ToolCalls(tool_idx..tool_idx + 1));
                    }
                }
                "tool_result" => tool_results_inline.push(part.clone()),
                "hosted_tool_status" => {
                    let prev_len = canonical.hosted_tools.len();
                    upsert_hosted_tool(&mut canonical.hosted_tools, part);
                    if canonical.hosted_tools.len() > prev_len {
                        if let Some(PendingSegment::HostedTools(range)) = raw_segments.last_mut() {
                            if range.end == prev_len {
                                range.end += 1;
                            } else {
                                raw_segments
                                    .push(PendingSegment::HostedTools(prev_len..prev_len + 1));
                            }
                        } else {
                            raw_segments.push(PendingSegment::HostedTools(prev_len..prev_len + 1));
                        }
                    }
                }
                "compaction" => {
                    canonical.compaction = Some(CompactionStatusItem::from_part(part));
                }
                _ => {}
            }
        }
        canonical.segments = raw_segments
            .into_iter()
            .map(|seg| match seg {
                PendingSegment::HostedTools(range) => TurnSegment::HostedTools(range),
                PendingSegment::Thinking(text) => {
                    TurnSegment::Thinking(IncrementalMarkdownDoc::from_complete(&text))
                }
                PendingSegment::ToolCalls(range) => TurnSegment::ToolCalls(range),
                PendingSegment::Text(text) => {
                    TurnSegment::Text(IncrementalMarkdownDoc::from_complete(&text))
                }
            })
            .collect();

        // Replace matching partial preview in place if present.
        if let Some(prev_idx) = self.partial_by_response.remove(&resp_key) {
            if prev_idx < self.turns.len() && self.turns[prev_idx].partial {
                // Preserve hosted tool completion indicators and their streamed
                // position relative to prose when canonical omits them.
                reconcile_hosted_tool_segments(&mut canonical, &self.turns[prev_idx]);
                self.turns[prev_idx] = canonical;
                self.register_turn_tools(prev_idx);
                if !tool_results_inline.is_empty() {
                    self.apply_tool_results(&event.invocation_id, &tool_results_inline);
                }
                return;
            }
        }

        let has_visible = canonical.has_thinking()
            || canonical.has_text()
            || !canonical.images.is_empty()
            || !canonical.files.is_empty()
            || !canonical.tool_calls.is_empty()
            || !canonical.hosted_tools.is_empty()
            || canonical.compaction.is_some()
            || canonical.error.is_some();

        let has_assistant_usage =
            !canonical.is_user() && canonical.usage.as_ref().is_some_and(UsageView::has_tokens);
        if has_visible || has_assistant_usage {
            let idx = self.turns.len();
            self.turns.push(canonical);
            self.register_turn_tools(idx);
        }
        if !tool_results_inline.is_empty() {
            self.apply_tool_results(&event.invocation_id, &tool_results_inline);
        }
    }

    /// Applies an early per-tool completion notification emitted while sibling
    /// parallel tool calls (such as browser_agent/computer_agent) are still running.
    /// The subsequent canonical merged tool_result event overwrites with full data.
    pub fn apply_early_tool_result(
        &mut self,
        invocation_id: &str,
        call_id: &str,
        result: Option<serde_json::Value>,
    ) -> bool {
        if call_id.is_empty() {
            return false;
        }
        if !invocation_id.is_empty() {
            let key = (invocation_id.to_string(), call_id.to_string());
            if let Some(&(turn_idx, tool_idx)) = self.tool_index.get(&key) {
                if let Some(turn) = self.turns.get_mut(turn_idx) {
                    if let Some(tool) = turn.tool_calls.get_mut(tool_idx) {
                        if !tool.completed {
                            if result.is_some() {
                                tool.result = result;
                            }
                            tool.completed = true;
                            self.bump_revision();
                            return true;
                        }
                        return false;
                    }
                }
            }
        }
        for turn in self.turns.iter_mut().rev() {
            for tool in turn.tool_calls.iter_mut() {
                if tool.call_id == call_id {
                    if !tool.completed {
                        if result.is_some() {
                            tool.result = result;
                        }
                        tool.completed = true;
                        self.bump_revision();
                        return true;
                    }
                    return false;
                }
            }
        }
        false
    }

    fn apply_tool_results(&mut self, invocation_id: &str, parts: &[EventPart]) {
        for part in parts {
            if part.part_type != "tool_result" {
                continue;
            }
            let key = (invocation_id.to_string(), part.call_id.clone());
            if let Some(&(turn_idx, tool_idx)) = self.tool_index.get(&key) {
                if let Some(turn) = self.turns.get_mut(turn_idx) {
                    if let Some(tool) = turn.tool_calls.get_mut(tool_idx) {
                        tool.result = part.result.clone();
                        tool.completed = true;
                    }
                }
            } else {
                // Fallback scan by call_id if invocation_id was omitted in a fixture.
                'outer: for turn in self.turns.iter_mut().rev() {
                    for tool in turn.tool_calls.iter_mut() {
                        if !part.call_id.is_empty() && tool.call_id == part.call_id {
                            tool.result = part.result.clone();
                            tool.completed = true;
                            break 'outer;
                        }
                    }
                }
            }
        }
    }

    fn register_turn_tools(&mut self, turn_idx: usize) {
        if let Some(turn) = self.turns.get(turn_idx) {
            for (tool_idx, tool) in turn.tool_calls.iter().enumerate() {
                if !tool.call_id.is_empty() {
                    self.tool_index.insert(
                        (tool.invocation_id.clone(), tool.call_id.clone()),
                        (turn_idx, tool_idx),
                    );
                }
            }
        }
    }

    fn rebuild_indices(&mut self) {
        self.partial_by_response.clear();
        for (idx, turn) in self.turns.iter().enumerate() {
            if turn.partial {
                let key = if !turn.response_id.is_empty() {
                    turn.response_id.clone()
                } else {
                    format!("{}|{}", turn.invocation_id, turn.author)
                };
                self.partial_by_response.insert(key, idx);
            }
        }
        self.rebuild_tool_index();
    }

    fn rebuild_tool_index(&mut self) {
        self.tool_index.clear();
        for (turn_idx, turn) in self.turns.iter().enumerate() {
            for (tool_idx, tool) in turn.tool_calls.iter().enumerate() {
                if !tool.call_id.is_empty() {
                    self.tool_index.insert(
                        (tool.invocation_id.clone(), tool.call_id.clone()),
                        (turn_idx, tool_idx),
                    );
                }
            }
        }
    }
}

fn response_identity(event: &EventView) -> String {
    if !event.response_id.is_empty() {
        event.response_id.clone()
    } else {
        format!("{}|{}", event.invocation_id, event.author)
    }
}

fn apply_parts_incremental(turn: &mut DisplayTurn, parts: &[EventPart]) {
    let is_user = turn.is_user();
    for part in parts {
        match part.part_type.as_str() {
            "thinking" => {
                if !is_user && !part.text.is_empty() {
                    if let Some(TurnSegment::Thinking(doc)) = turn.segments.last_mut() {
                        doc.push_delta(&part.text);
                    } else {
                        let mut doc = IncrementalMarkdownDoc::new();
                        doc.push_delta(&part.text);
                        turn.segments.push(TurnSegment::Thinking(doc));
                    }
                }
            }
            "text" => {
                if !part.text.is_empty() {
                    if is_user {
                        turn.user_text.push_str(&part.text);
                    } else if let Some(TurnSegment::Text(doc)) = turn.segments.last_mut() {
                        doc.push_delta(&part.text);
                    } else {
                        let mut doc = IncrementalMarkdownDoc::new();
                        doc.push_delta(&part.text);
                        turn.segments.push(TurnSegment::Text(doc));
                    }
                }
            }
            "hosted_tool_status" => {
                let prev_len = turn.hosted_tools.len();
                upsert_hosted_tool(&mut turn.hosted_tools, part);
                if turn.hosted_tools.len() > prev_len {
                    if let Some(TurnSegment::HostedTools(range)) = turn.segments.last_mut() {
                        if range.end == prev_len {
                            range.end += 1;
                        } else {
                            turn.segments
                                .push(TurnSegment::HostedTools(prev_len..prev_len + 1));
                        }
                    } else {
                        turn.segments
                            .push(TurnSegment::HostedTools(prev_len..prev_len + 1));
                    }
                }
            }
            "compaction" => {
                turn.compaction = Some(CompactionStatusItem::from_part(part));
            }
            "tool_call" => {
                let tool_idx = turn.tool_calls.len();
                turn.tool_calls
                    .push(ToolCallItem::from_part(&turn.invocation_id, part));
                if let Some(TurnSegment::ToolCalls(range)) = turn.segments.last_mut()
                    && range.end == tool_idx
                    && part.name != "write_artifact"
                    && turn.tool_calls[range.start].name != "write_artifact"
                {
                    range.end += 1;
                } else {
                    turn.segments
                        .push(TurnSegment::ToolCalls(tool_idx..tool_idx + 1));
                }
            }
            _ => {}
        }
    }
}

fn reconcile_hosted_tool_segments(canonical: &mut DisplayTurn, prev: &DisplayTurn) {
    if !canonical.hosted_tools.is_empty() || prev.hosted_tools.is_empty() {
        return;
    }
    canonical.hosted_tools = prev.hosted_tools.clone();

    let mut prev_hosted_positions = Vec::new();
    let mut thinking_before = 0usize;
    let mut tools_before = 0usize;
    let mut text_bytes_before = 0usize;
    let mut saw_non_hosted = false;
    for seg in &prev.segments {
        match seg {
            TurnSegment::HostedTools(range) if !range.is_empty() => {
                prev_hosted_positions.push((
                    range.clone(),
                    saw_non_hosted,
                    thinking_before,
                    tools_before,
                    text_bytes_before,
                ));
            }
            TurnSegment::Thinking(doc) if !doc.raw_text().is_empty() => {
                thinking_before += 1;
                saw_non_hosted = true;
            }
            TurnSegment::ToolCalls(range) if !range.is_empty() => {
                tools_before += range.len();
                saw_non_hosted = true;
            }
            TurnSegment::Text(doc) if !doc.raw_text().is_empty() => {
                text_bytes_before += doc.raw_text().len();
                saw_non_hosted = true;
            }
            _ => {}
        }
    }

    if prev_hosted_positions.is_empty() {
        canonical
            .segments
            .insert(0, TurnSegment::HostedTools(0..canonical.hosted_tools.len()));
        return;
    }

    let mut leading_inserted = 0usize;
    for (range, saw_non_hosted, want_thinking, want_tools, want_text_bytes) in prev_hosted_positions
    {
        if !saw_non_hosted {
            canonical
                .segments
                .insert(leading_inserted, TurnSegment::HostedTools(range));
            leading_inserted += 1;
            continue;
        }
        // Insert only at whole segment boundaries so we never split inside a Markdown
        // link, fenced code block, or citation-rewritten paragraph.
        let mut cur_thinking = 0usize;
        let mut cur_tools = 0usize;
        let mut cur_text_bytes = 0usize;
        let mut insert_at = canonical.segments.len();

        for (idx, seg) in canonical.segments.iter().enumerate() {
            if cur_thinking >= want_thinking
                && cur_tools >= want_tools
                && cur_text_bytes >= want_text_bytes
            {
                insert_at = idx;
                break;
            }
            match seg {
                TurnSegment::Thinking(doc) if !doc.raw_text().is_empty() => {
                    cur_thinking += 1;
                }
                TurnSegment::ToolCalls(r) => {
                    cur_tools += r.len();
                }
                TurnSegment::Text(doc) if !doc.raw_text().is_empty() => {
                    cur_text_bytes += doc.raw_text().len();
                }
                _ => {}
            }
        }

        canonical
            .segments
            .insert(insert_at, TurnSegment::HostedTools(range));
    }
}

fn upsert_hosted_tool(list: &mut Vec<HostedToolStatusItem>, part: &EventPart) {
    if let Some(existing) = list.iter_mut().find(|item| item.call_id == part.call_id) {
        existing.status = part.status.clone();
        if !part.name.is_empty() {
            existing.name = part.name.clone();
        }
    } else {
        list.push(HostedToolStatusItem {
            call_id: part.call_id.clone(),
            name: part.name.clone(),
            status: part.status.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_event(
        id: &str,
        resp_id: &str,
        inv_id: &str,
        author: &str,
        partial: bool,
        reset: bool,
        parts: Vec<EventPart>,
    ) -> EventView {
        EventView {
            id: id.into(),
            response_id: resp_id.into(),
            invocation_id: inv_id.into(),
            author: author.into(),
            partial,
            reset,
            timestamp: "2026-12-03T00:00:00Z".into(),
            parts,
            usage: None,
            error: None,
        }
    }

    fn text_part(t: &str) -> EventPart {
        EventPart {
            part_type: "text".into(),
            text: t.into(),
            name: String::new(),
            call_id: String::new(),
            status: String::new(),
            args: None,
            result: None,
            data: String::new(),
            url: String::new(),
            mime_type: String::new(),
            width: 0,
            height: 0,
        }
    }

    fn thinking_part(t: &str) -> EventPart {
        EventPart {
            part_type: "thinking".into(),
            text: t.into(),
            ..text_part("")
        }
    }

    #[test]
    fn streams_shared_event_id_through_reset_and_canonical_snapshot() {
        let mut vm = SessionViewModel::new("shared-id");
        for part in [
            thinking_part("The"),
            thinking_part(" user"),
            text_part("你"),
            text_part("好"),
        ] {
            vm.apply_event(&make_event(
                "e1",
                "R1",
                "inv1",
                "assistant",
                true,
                false,
                vec![part],
            ));
        }
        assert_eq!(vm.turns.len(), 1);
        assert_eq!(vm.turns[0].raw_thinking(), "The user");
        assert_eq!(vm.turns[0].raw_text(), "你好");

        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            true,
            vec![],
        ));
        assert!(vm.turns.is_empty());
        for text in ["哈", "哈"] {
            vm.apply_event(&make_event(
                "e1",
                "R1",
                "inv1",
                "assistant",
                true,
                false,
                vec![text_part(text)],
            ));
        }
        assert_eq!(vm.turns[0].raw_text(), "哈哈");

        let canonical = make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            false,
            false,
            vec![thinking_part("完整思考"), text_part("完整回答")],
        );
        vm.apply_event(&canonical);
        vm.apply_event(&canonical);
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("迟到片段")],
        ));
        assert_eq!(vm.turns.len(), 1);
        assert!(!vm.turns[0].partial);
        assert_eq!(vm.turns[0].raw_thinking(), "完整思考");
        assert_eq!(vm.turns[0].raw_text(), "完整回答");
    }

    #[test]
    fn handles_partial_reset_retry_canonical_replacement_and_dedup() {
        let mut live = SessionViewModel::new("s1");

        let user_ev = make_event(
            "e1",
            "",
            "inv1",
            "user",
            false,
            false,
            vec![text_part("你好")],
        );
        live.apply_event(&user_ev);
        // Duplicate event ID must be ignored.
        live.apply_event(&user_ev);

        // First attempt produces partial draft, then resets on retry.
        live.apply_event(&make_event(
            "p1",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            false,
            vec![text_part("失败草稿")],
        ));
        assert_eq!(live.turns.len(), 2);
        assert_eq!(live.turns[1].raw_text(), "失败草稿");

        live.apply_event(&make_event(
            "r1",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            true,
            vec![],
        ));
        assert_eq!(
            live.turns.len(),
            1,
            "reset must drop only the partial preview and keep user turn"
        );

        // Second attempt streams hosted search status + thinking + text, then canonical snapshot.
        live.apply_event(&make_event(
            "p2",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws_1".into(),
                status: "searching".into(),
                ..text_part("")
            }],
        ));
        live.apply_event(&make_event(
            "p3",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            false,
            vec![
                EventPart {
                    part_type: "hosted_tool_status".into(),
                    name: "web_search".into(),
                    call_id: "ws_1".into(),
                    status: "completed".into(),
                    ..text_part("")
                },
                thinking_part("分析中"),
                text_part("重新"),
            ],
        ));
        live.apply_event(&make_event(
            "p4",
            "R1",
            "inv1",
            "tuka_general_agent",
            true,
            false,
            vec![text_part("生成成功")],
        ));

        let canonical = make_event(
            "c1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![thinking_part("分析中"), text_part("重新生成成功")],
        );
        live.apply_event(&canonical);

        assert_eq!(live.turns.len(), 2);
        assert!(!live.turns[1].partial);
        assert_eq!(live.turns[1].raw_thinking(), "分析中");
        assert_eq!(live.turns[1].raw_text(), "重新生成成功");
        assert_eq!(live.turns[1].hosted_tools.len(), 1);
        assert_eq!(live.turns[1].hosted_tools[0].status, "completed");

        // Replay equivalence against persisted non-partial events.
        let replay = SessionViewModel::from_replay(
            "s1".into(),
            "测试".into(),
            "deepseek".into(),
            "".into(),
            false,
            &[user_ev, canonical],
        );
        assert_eq!(replay.turns.len(), live.turns.len());
        assert_eq!(replay.turns[1].raw_text(), live.turns[1].raw_text());
        assert_eq!(replay.turns[1].raw_thinking(), live.turns[1].raw_thinking());
    }

    #[test]
    fn work_artifacts_replay_versions_reviews_and_latest_todo_snapshot() {
        let first = "11111111-2222-4333-8444-555555555555";
        let second = "11111111-2222-4333-8444-666666666666";
        let mut vm = SessionViewModel::new("artifacts");
        let doc = |rev, kind, ticket: Option<&str>| {
            let id = format!("{kind}-{rev}");
            let args = json!({"type":kind,"title":"Title","content":"# Full Markdown"});
            let mut result = json!({"work_id":"w","revision":rev,"file_path":format!("/测试 files/v{rev}.md")});
            if let Some(ticket) = ticket {
                result["approval"] = json!(format!("/approve {ticket}"));
            }
            make_event(
                &id,
                &id,
                &id,
                "assistant",
                false,
                false,
                vec![
                    EventPart {
                        part_type: "tool_call".into(),
                        name: "write_artifact".into(),
                        call_id: id.clone(),
                        args: Some(args),
                        ..text_part("")
                    },
                    EventPart {
                        part_type: "tool_result".into(),
                        name: "write_artifact".into(),
                        call_id: id.clone(),
                        result: Some(result),
                        ..text_part("")
                    },
                ],
            )
        };
        let user = |id: &str, text: &str| {
            make_event(id, id, id, "user", false, false, vec![text_part(text)])
        };
        vm.apply_event(&user("start", "/plan task"));
        vm.apply_event(&doc(1, "implementation_plan", Some(first)));
        assert_eq!(vm.work_artifacts().pending().unwrap().ticket, Some(first));

        assert_eq!(vm.work_artifacts().pending().unwrap().file_path, Some("/测试 files/v1.md"));
        let mut exited = SessionViewModel::new("exit");
        exited.apply_event(&user("start", "/plan task"));
        exited.apply_event(&make_event("mode", "mode", "mode", "system", false, false,
            vec![EventPart { part_type: "work_mode".into(), status: "auto".into(), ..text_part("") }]));
        assert!(!exited.reviewing_plan());
        vm.apply_event(&user("feedback", "Revise the verification steps"));
        assert!(vm.work_artifacts().pending().is_some());
        vm.apply_event(&doc(2, "implementation_plan", Some(second)));
        vm.apply_event(&user("stale", &format!("/approve {first} stale")));
        let artifacts = vm.work_artifacts();
        assert_eq!(artifacts.pending().unwrap().revision, 2);
        assert_eq!(artifacts.documents[1].status, ArtifactStatus::Historical);

        let mut restarted = vm.clone();
        restarted.apply_event(&user("restart", "/plan another request"));
        assert!(restarted.work_artifacts().pending().is_none());
        assert_eq!(
            restarted.work_artifacts().documents[0].status,
            ArtifactStatus::Historical
        );

        for (id, revision, status) in [("t1", 1, "pending"), ("t2", 2, "completed")] {
            vm.apply_event(&make_event(
                id,
                id,
                id,
                "assistant",
                false,
                false,
                vec![
                    EventPart {
                        part_type: "tool_call".into(),
                        name: "update_todos".into(),
                        call_id: id.into(),
                        args: Some(json!({"todos":[{"content":"Test","status":status}]})),
                        ..text_part("")
                    },
                    EventPart {
                        part_type: "tool_result".into(),
                        name: "update_todos".into(),
                        call_id: id.into(),
                        result: Some(json!({"work_id":"w","revision":revision})),
                        ..text_part("")
                    },
                ],
            ));
        }
        let mut stale_keep = vm.clone();
        stale_keep.apply_event(&user("keep", &format!("/keep {first}")));
        assert!(stale_keep.work_artifacts().todos.is_some());
        assert!(stale_keep.work_artifacts().pending().is_some());

        for command in ["/keep".to_string(), format!("/keep {second}")] {
            let mut kept = vm.clone();
            kept.apply_event(&user("keep", &command));
            let artifacts = kept.work_artifacts();
            assert!(artifacts.pending().is_none());
            assert!(artifacts.todos.is_none());
            assert_eq!(artifacts.documents[0].status, ArtifactStatus::Kept);
        }

        vm.apply_event(&user("approve", &format!("/approve {second} add tests")));
        vm.apply_event(&doc(1, "walkthrough", None));
        let artifacts = vm.work_artifacts();
        assert!(artifacts.pending().is_none());
        assert_eq!(
            artifacts
                .documents
                .iter()
                .map(|doc| doc.status)
                .collect::<Vec<_>>(),
            [
                ArtifactStatus::Current,
                ArtifactStatus::Approved,
                ArtifactStatus::Historical
            ]
        );
        assert_eq!(todo_progress(artifacts.todos.unwrap()), (1, 1));
    }

    #[test]
    fn plan_review_follows_user_commands_only() {
        let mut vm = SessionViewModel::new("review");
        for (id, author, text, expected) in [
            ("a", "user", "/plan task", true),
            ("b", "assistant", "/approve ticket", true),
            ("c", "user", "change the plan", true),
            ("d", "user", "/keep ticket", false),
            ("e", "user", "/planet", false),
            ("f", "user", "/plan", true),
            ("g", "user", "/approve current", false),
        ] {
            vm.apply_event(&make_event(
                id,
                id,
                id,
                author,
                false,
                false,
                vec![text_part(text)],
            ));
            assert_eq!(vm.reviewing_plan(), expected, "{text}");
        }
    }

    #[test]
    fn pairs_parallel_tool_calls_by_invocation_and_call_id() {
        let mut vm = SessionViewModel::new("s2");
        vm.apply_event(&make_event(
            "tc1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![
                EventPart {
                    part_type: "tool_call".into(),
                    name: "Read".into(),
                    call_id: "call_a".into(),
                    args: Some(json!({"path": "a.txt"})),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_call".into(),
                    name: "Read".into(),
                    call_id: "call_b".into(),
                    args: Some(json!({"path": "b.txt"})),
                    ..text_part("")
                },
            ],
        ));
        // Results arrive out of order.
        vm.apply_event(&make_event(
            "tr1",
            "R2",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_result".into(),
                name: "Read".into(),
                call_id: "call_b".into(),
                result: Some(json!({"content": "B"})),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "tr2",
            "R3",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_result".into(),
                name: "Read".into(),
                call_id: "call_a".into(),
                result: Some(json!({"content": "A"})),
                ..text_part("")
            }],
        ));
        assert_eq!(vm.turns.len(), 1);
        assert_eq!(
            vm.turns[0].tool_calls[0].result,
            Some(json!({"content": "A"}))
        );
        assert_eq!(
            vm.turns[0].tool_calls[1].result,
            Some(json!({"content": "B"}))
        );
        assert!(vm.turns[0].tool_calls.iter().all(|c| c.completed));
    }

    #[test]
    fn summarizes_touched_files_usage_and_active_status() {
        let mut vm = SessionViewModel::new("s3");
        vm.running = true;
        let mut tc_ev = make_event(
            "e1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![
                EventPart {
                    part_type: "tool_call".into(),
                    name: "Edit".into(),
                    call_id: "c1".into(),
                    args: Some(
                        json!({"path": "src/main.rs", "old_string": "a", "new_string": "b"}),
                    ),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_call".into(),
                    name: "Write".into(),
                    call_id: "c2".into(),
                    args: Some(json!({"path": "src/new.rs", "content": "fn f() {}"})),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_call".into(),
                    name: "shell".into(),
                    call_id: "c3".into(),
                    args: Some(json!({"command": "cargo test --offline"})),
                    ..text_part("")
                },
            ],
        );
        tc_ev.usage = Some(UsageView {
            input_tokens: 100,
            output_tokens: 50,
            cached_tokens: 20,
            total_tokens: 150,
            ..UsageView::default()
        });
        vm.apply_event(&tc_ev);

        assert_eq!(vm.tool_call_count(), 3);
        assert_eq!(vm.total_usage().total_tokens, 150);
        assert!(vm.active_status_label().contains("cargo test"));

        let touched = vm.touched_files();
        assert_eq!(touched.len(), 2);
        assert_eq!(touched[0].path, "src/main.rs");
        assert_eq!(touched[0].op, FileOp::Edit);
        assert_eq!(touched[1].path, "src/new.rs");
        assert_eq!(touched[1].op, FileOp::Write);
    }

    #[test]
    fn ask_user_tool_reports_waiting_status_until_completed() {
        let mut vm = SessionViewModel::new("s-ask");
        vm.running = true;
        let call_ev = make_event(
            "e1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_call".into(),
                name: "ask_user".into(),
                call_id: "c-ask".into(),
                args: Some(json!({"questions": [{"id": "q1", "question": "Proceed?"}]})),
                ..text_part("")
            }],
        );
        vm.apply_event(&call_ev);
        assert_eq!(vm.active_status_label(), "正在等待你的回复…");

        let resp_ev = make_event(
            "e2",
            "R2",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![EventPart {
                part_type: "tool_result".into(),
                name: "ask_user".into(),
                call_id: "c-ask".into(),
                result: Some(json!({"status": "answered"})),
                ..text_part("")
            }],
        );
        vm.apply_event(&resp_ev);
        assert_ne!(vm.active_status_label(), "正在等待你的回复…");
    }

    #[test]
    fn interrupted_tool_results_are_distinguished_from_failures() {
        let make_tc = |result: Value| ToolCallItem {
            invocation_id: "inv1".into(),
            call_id: "c1".into(),
            name: "browser_agent".into(),
            args: None,
            patch_files: Vec::new(),
            result: Some(result),
            completed: true,
        };
        assert!(make_tc(json!({
            "error": "interrupted: the turn was stopped before this tool returned; its outcome is unknown and it may have partially run"
        }))
        .is_interrupted_result());
        assert!(
            make_tc(json!({
                "error": "aborted: tool call has no recorded result"
            }))
            .is_interrupted_result()
        );
        assert!(
            make_tc(json!({
                "error": "browser_agent: cancelled: browser subagent cancelled",
                "error_code": "cancelled"
            }))
            .is_interrupted_result()
        );
        assert!(
            make_tc(json!({
                "partial": true,
                "stop_reason": "cancelled",
                "summary": "interrupted by user steering"
            }))
            .is_interrupted_result()
        );
        assert!(
            !make_tc(json!({
                "error": "navigation failed: net::ERR_CONNECTION_REFUSED"
            }))
            .is_interrupted_result()
        );
    }

    #[test]
    fn early_tool_result_marks_parallel_tool_completed_before_canonical_merge() {
        let mut vm = SessionViewModel::new("s-parallel");
        vm.running = true;

        let call_ev = make_event(
            "e1",
            "R1",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![
                EventPart {
                    part_type: "tool_call".into(),
                    name: "inspect_image".into(),
                    call_id: "c-img".into(),
                    args: Some(json!({"path": "/tmp/shot-112.png"})),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_call".into(),
                    name: "browser_agent".into(),
                    call_id: "c-br".into(),
                    args: Some(json!({"task": "check version page"})),
                    ..text_part("")
                },
            ],
        );
        vm.apply_event(&call_ev);
        assert!(!vm.turns[0].tool_calls[0].completed);
        assert!(!vm.turns[0].tool_calls[1].completed);

        // inspect_image finishes early while browser_agent is still running.
        assert!(vm.apply_early_tool_result(
            "inv1",
            "c-img",
            Some(json!({"description": "menus in expected order"})),
        ));
        assert!(vm.turns[0].tool_calls[0].completed);
        assert_eq!(
            vm.turns[0].tool_calls[0].result,
            Some(json!({"description": "menus in expected order"}))
        );
        assert!(!vm.turns[0].tool_calls[1].completed);

        // Duplicate early notification is a no-op once completed.
        assert!(!vm.apply_early_tool_result(
            "inv1",
            "c-img",
            Some(json!({"description": "stale"}))
        ));

        // Later ADK canonical merged tool_result updates both calls cleanly.
        let merged_resp = make_event(
            "e2",
            "R2",
            "inv1",
            "tuka_general_agent",
            false,
            false,
            vec![
                EventPart {
                    part_type: "tool_result".into(),
                    name: "inspect_image".into(),
                    call_id: "c-img".into(),
                    result: Some(json!({"description": "canonical image description"})),
                    ..text_part("")
                },
                EventPart {
                    part_type: "tool_result".into(),
                    name: "browser_agent".into(),
                    call_id: "c-br".into(),
                    result: Some(json!({"summary": "checked"})),
                    ..text_part("")
                },
            ],
        );
        vm.apply_event(&merged_resp);
        assert!(vm.turns[0].tool_calls[0].completed);
        assert_eq!(
            vm.turns[0].tool_calls[0].result,
            Some(json!({"description": "canonical image description"}))
        );
        assert!(vm.turns[0].tool_calls[1].completed);
        assert_eq!(
            vm.turns[0].tool_calls[1].result,
            Some(json!({"summary": "checked"}))
        );
    }

    #[test]
    fn preserves_interleaved_text_thinking_and_tool_segments_for_streaming_and_canonical() {
        let mut live = SessionViewModel::new("order-live");
        live.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("第一段上半"), text_part("部分。")],
        ));
        live.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "tool_call".into(),
                name: "ask_user".into(),
                call_id: "c-mid".into(),
                ..text_part("")
            }],
        ));
        live.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("第二段正文。")],
        ));
        assert_eq!(live.turns[0].segments.len(), 3);
        assert!(
            matches!(&live.turns[0].segments[0], TurnSegment::Text(doc) if doc.raw_text() == "第一段上半部分。")
        );
        assert!(matches!(
            &live.turns[0].segments[1],
            TurnSegment::ToolCalls(range) if *range == (0..1)
        ));
        assert!(
            matches!(&live.turns[0].segments[2], TurnSegment::Text(doc) if doc.raw_text() == "第二段正文。")
        );

        let canonical = make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            false,
            false,
            vec![
                thinking_part("先核对来源。"),
                text_part("第一段上半部分。"),
                EventPart {
                    part_type: "tool_call".into(),
                    name: "ask_user".into(),
                    call_id: "c-mid".into(),
                    ..text_part("")
                },
                thinking_part("继续分析。"),
                text_part("第二段正文。"),
            ],
        );
        live.apply_event(&canonical);
        assert_eq!(live.turns[0].segments.len(), 5);
        assert!(
            matches!(&live.turns[0].segments[0], TurnSegment::Thinking(doc) if doc.raw_text() == "先核对来源。")
        );
        assert!(
            matches!(&live.turns[0].segments[1], TurnSegment::Text(doc) if doc.raw_text() == "第一段上半部分。")
        );
        assert!(matches!(
            &live.turns[0].segments[2],
            TurnSegment::ToolCalls(range) if *range == (0..1)
        ));
        assert!(
            matches!(&live.turns[0].segments[3], TurnSegment::Thinking(doc) if doc.raw_text() == "继续分析。")
        );
        assert!(
            matches!(&live.turns[0].segments[4], TurnSegment::Text(doc) if doc.raw_text() == "第二段正文。")
        );
        assert_eq!(
            live.turns[0].full_response_text(),
            "第一段上半部分。\n\n第二段正文。"
        );
    }

    #[test]
    fn preserves_streamed_hosted_tool_position_when_canonical_omits_it() {
        // Case 1: hosted tool arrived AFTER streamed prose, final event omits hosted_tool_status.
        let mut after_prose = SessionViewModel::new("hosted-after-prose");
        after_prose.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("我先联网核对一下。")],
        ));
        after_prose.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws1".into(),
                status: "completed".into(),
                ..text_part("")
            }],
        ));
        after_prose.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            false,
            false,
            vec![text_part("我先联网核对一下。")],
        ));
        assert_eq!(after_prose.turns[0].segments.len(), 2);
        assert!(
            matches!(&after_prose.turns[0].segments[0], TurnSegment::Text(doc) if doc.raw_text() == "我先联网核对一下。")
        );
        assert!(matches!(
            &after_prose.turns[0].segments[1],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));

        // Case 2: when canonical omits hosted_tool_status and merges text into one Markdown block
        // (e.g., an older daemon), reconciliation inserts at a whole segment boundary instead of
        // splitting inside a Markdown link or fenced code block.
        let mut mid_markdown = SessionViewModel::new("hosted-mid-markdown");
        mid_markdown.apply_event(&make_event(
            "e2",
            "R2",
            "inv2",
            "assistant",
            true,
            false,
            vec![text_part("请查看 [文档")],
        ));
        mid_markdown.apply_event(&make_event(
            "e2",
            "R2",
            "inv2",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws2".into(),
                status: "completed".into(),
                ..text_part("")
            }],
        ));
        mid_markdown.apply_event(&make_event(
            "e2",
            "R2",
            "inv2",
            "assistant",
            true,
            false,
            vec![text_part("](https://example.com) 说明。")],
        ));
        mid_markdown.apply_event(&make_event(
            "e2",
            "R2",
            "inv2",
            "assistant",
            false,
            false,
            vec![text_part("请查看 [文档](https://example.com) 说明。")],
        ));
        assert_eq!(mid_markdown.turns[0].segments.len(), 2);
        assert!(
            matches!(&mid_markdown.turns[0].segments[0], TurnSegment::Text(doc) if doc.raw_text() == "请查看 [文档](https://example.com) 说明。")
        );
        assert!(matches!(
            &mid_markdown.turns[0].segments[1],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));

        // Case 3: when canonical carries ordered hosted_tool_status parts (from updated daemon),
        // both live completion and session reload preserve the exact segment sequence.
        let canonical_ordered = make_event(
            "e3",
            "R3",
            "inv3",
            "assistant",
            false,
            false,
            vec![
                text_part("先搜索。"),
                EventPart {
                    part_type: "hosted_tool_status".into(),
                    name: "web_search".into(),
                    call_id: "ws3".into(),
                    status: "completed".into(),
                    ..text_part("")
                },
                text_part("搜索结果如下。"),
            ],
        );
        let replayed = SessionViewModel::from_replay(
            "hosted-ordered-replay".into(),
            String::new(),
            String::new(),
            String::new(),
            false,
            &[canonical_ordered],
        );
        assert_eq!(replayed.turns[0].segments.len(), 3);
        assert!(
            matches!(&replayed.turns[0].segments[0], TurnSegment::Text(doc) if doc.raw_text() == "先搜索。")
        );
        assert!(matches!(
            &replayed.turns[0].segments[1],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));
        assert!(
            matches!(&replayed.turns[0].segments[2], TurnSegment::Text(doc) if doc.raw_text() == "搜索结果如下。")
        );
    }

    #[test]
    fn streaming_hosted_tool_update_does_not_split_open_text_segment() {
        let mut vm = SessionViewModel::new("stream-hosted-update-mid-text");
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws-mid".into(),
                status: "searching".into(),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("请查看 [文档")],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws-mid".into(),
                status: "completed".into(),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part(
                "](https://example.com)\n\n```rust\nfn main() {}\n```",
            )],
        ));

        assert_eq!(vm.turns.len(), 1);
        assert_eq!(vm.turns[0].segments.len(), 2);
        assert!(matches!(
            &vm.turns[0].segments[0],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));
        assert!(matches!(
            &vm.turns[0].segments[1],
            TurnSegment::Text(doc)
                if doc.raw_text() == "请查看 [文档](https://example.com)\n\n```rust\nfn main() {}\n```"
        ));
        assert_eq!(vm.turns[0].hosted_tools[0].status, "completed");
    }

    #[test]
    fn streaming_text_after_new_hosted_tool_starts_new_segment() {
        let mut vm = SessionViewModel::new("stream-preamble-hosted-answer");
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("先补几条来源。")],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws-1".into(),
                status: "searching".into(),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![EventPart {
                part_type: "hosted_tool_status".into(),
                name: "web_search".into(),
                call_id: "ws-1".into(),
                status: "completed".into(),
                ..text_part("")
            }],
        ));
        vm.apply_event(&make_event(
            "e1",
            "R1",
            "inv1",
            "assistant",
            true,
            false,
            vec![text_part("最终对比结果如下。")],
        ));

        assert_eq!(vm.turns.len(), 1);
        assert_eq!(vm.turns[0].segments.len(), 3);
        assert!(matches!(
            &vm.turns[0].segments[0],
            TurnSegment::Text(doc) if doc.raw_text() == "先补几条来源。"
        ));
        assert!(matches!(
            &vm.turns[0].segments[1],
            TurnSegment::HostedTools(range) if *range == (0..1)
        ));
        assert!(matches!(
            &vm.turns[0].segments[2],
            TurnSegment::Text(doc) if doc.raw_text() == "最终对比结果如下。"
        ));
    }

    #[test]
    fn live_compaction_replaces_in_place_and_updates_active_status() {
        let mut vm = SessionViewModel::default();
        vm.running = true;
        vm.apply_event(&make_event(
            "compaction:inv1:1",
            "compaction:inv1:1",
            "inv1",
            "system",
            true,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: "compaction:inv1:1".into(),
                status: "compacting".into(),
                result: Some(serde_json::json!({"budgetBefore": 162000, "eventCount": 14})),
                ..text_part("")
            }],
        ));
        assert_eq!(vm.turns.len(), 1);
        assert_eq!(vm.active_status_label(), "正在压缩上下文…");
        assert_eq!(
            vm.turns[0].compaction.as_ref().map(|c| c.status.as_str()),
            Some("compacting")
        );

        vm.apply_event(&make_event(
            "persisted-compact-id",
            "compaction:inv1:1",
            "inv1",
            "system",
            false,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: "compaction:inv1:1".into(),
                status: "completed".into(),
                text: "summary handoff".into(),
                result: Some(serde_json::json!({
                    "budgetBefore": 162000,
                    "budgetAfter": 24000,
                    "eventCount": 14
                })),
                ..text_part("")
            }],
        ));
        assert_eq!(vm.turns.len(), 1);
        assert!(!vm.turns[0].partial);
        assert_eq!(vm.turns[0].event_id, "persisted-compact-id");
        let comp = vm.turns[0].compaction.as_ref().expect("compaction status");
        assert_eq!(comp.status, "completed");
        assert_eq!(comp.summary, "summary handoff");
        assert_eq!(comp.budget_before, Some(162000));
        assert_eq!(comp.budget_after, Some(24000));
        assert_eq!(comp.event_count, Some(14));
    }

    #[test]
    fn replayed_compaction_completion_reconciles_with_history() {
        let persisted_id = "persisted-compaction";
        let attempt_id = "compaction:run:1";
        let mut stored = make_event(
            persisted_id,
            "",
            "stored-invocation",
            "system",
            false,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: persisted_id.into(),
                status: "completed".into(),
                text: "stored summary".into(),
                ..text_part("")
            }],
        );
        stored.timestamp = "2026-12-08T15:21:55.694212Z".into();
        let after = make_event(
            "after",
            "after-response",
            "run",
            "assistant",
            false,
            false,
            vec![text_part("after compaction")],
        );
        let mut vm = SessionViewModel::from_replay(
            "session".into(),
            String::new(),
            String::new(),
            String::new(),
            true,
            &[stored.clone(), after],
        );
        let mut started = make_event(
            attempt_id,
            attempt_id,
            "run",
            "system",
            true,
            false,
            vec![EventPart {
                part_type: "compaction".into(),
                call_id: attempt_id.into(),
                status: "compacting".into(),
                ..text_part("")
            }],
        );
        let mut completed = stored.clone();
        completed.invocation_id = started.invocation_id.clone();
        completed.response_id = attempt_id.into();
        completed.timestamp = "2026-12-08T15:21:55.7304969Z".into();
        completed.parts[0].call_id = attempt_id.into();
        completed.parts[0].text.clear();
        completed.parts[0].result =
            Some(serde_json::json!({"budgetBefore": 217100, "budgetAfter": 43000}));

        vm.apply_event(&started);
        vm.apply_event(&completed);

        assert_eq!(
            vm.turns
                .iter()
                .map(|turn| turn.event_id.as_str())
                .collect::<Vec<_>>(),
            [persisted_id, "after"]
        );
        assert_eq!(vm.turns[0].timestamp, stored.timestamp);
        let comp = vm.turns[0].compaction.as_ref().unwrap();
        assert_eq!(comp.status, "completed");
        assert_eq!(comp.summary, "stored summary");
        assert_eq!(comp.budget_before, Some(217100));
        assert_eq!(comp.budget_after, Some(43000));
        assert_ne!(vm.active_status_label(), "正在压缩上下文…");

        vm.apply_event(&started);
        assert_eq!(vm.turns.len(), 2);
        let next_attempt = "compaction:run:2".to_string();
        started.id = next_attempt.clone();
        started.response_id = next_attempt.clone();
        started.parts[0].call_id = next_attempt;
        vm.apply_event(&started);
        assert_eq!(vm.turns.len(), 3);
        assert_eq!(vm.active_status_label(), "正在压缩上下文…");
    }

    #[test]
    fn idle_compaction_part_parses_trigger_and_token_budgets() {
        let part = EventPart {
            part_type: "compaction".into(),
            call_id: "ev-idle-1".into(),
            status: "completed".into(),
            text: "## Handoff\nIdle summary".into(),
            result: Some(serde_json::json!({
                "trigger": "idle",
                "budgetBefore": 248500,
                "budgetAfter": 14500,
                "eventCount": 18
            })),
            ..text_part("")
        };
        let item = CompactionStatusItem::from_part(&part);
        assert_eq!(item.trigger.as_deref(), Some("idle"));
        assert_eq!(item.budget_before, Some(248_500));
        assert_eq!(item.budget_after, Some(14_500));
        assert_eq!(item.event_count, Some(18));
    }
}
