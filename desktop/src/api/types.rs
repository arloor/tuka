use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsResponse {
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    #[serde(default)]
    pub default_model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub name: String,
    #[serde(default)]
    pub chat_model: Option<ChatModel>,
    #[serde(default)]
    pub supports_images: bool,
    #[serde(default)]
    pub supports_files: bool,
}

/// Only the ID and effort travel back on run_sse. Empty strings reset the
/// session to the provider's configured defaults; omission inherits state.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChatModel {
    pub id: String,
    pub thinking_level: String,
    #[serde(default, skip_serializing)]
    pub catalog_provider: String,
    #[serde(
        default,
        skip_serializing,
        deserialize_with = "deserialize_null_default"
    )]
    pub thinking_levels: Vec<String>,
}

pub const TASK_PREVIEW_LIMIT: usize = 8;
pub const PROJECT_TASK_PREVIEW_LIMIT: usize = 6;
pub const FLAT_TASK_PREVIEW_LIMIT: usize = 20;
pub const GROUPED_GLOBAL_PREVIEW_LIMIT: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListItem {
    #[serde(default)]
    pub project_id: String,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub model: String,
    pub updated_at: String,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub workspace_roots: Vec<String>,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub model: String,
    pub updated_at: String,
    #[serde(default)]
    pub event_count: i64,
    #[serde(default)]
    pub preview: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListResponse {
    #[serde(default)]
    pub sessions: Vec<SessionListItem>,
    #[serde(default)]
    pub next_cursor: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QuestionItem {
    pub id: String,
    #[serde(default)]
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub placeholder: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingQuestion {
    pub request_id: String,
    pub session_id: String,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub invocation_id: String,
    #[serde(default)]
    pub call_id: String,
    #[serde(default)]
    pub questions: Vec<QuestionItem>,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QuestionAnswer {
    pub question_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub custom_text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerQuestionRequest {
    pub status: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<QuestionAnswer>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SteerMessage {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub enum SteerRunOutcome {
    Queued(SteerMessage),
    NotRunning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteSessionOutcome {
    Deleted,
    NotFound,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImageDimension {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EarlyToolResult {
    pub invocation_id: String,
    pub call_id: String,
    pub name: String,
    pub result: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetailResponse {
    pub session: SessionSummary,
    #[serde(default)]
    pub chat_model: Option<ChatModel>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub events: Vec<EventView>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub image_dimensions: std::collections::HashMap<String, ImageDimension>,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub pending_question: Option<PendingQuestion>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub early_tool_results: Vec<EarlyToolResult>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub pending_steers: Vec<SteerMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunEventsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub events: Vec<EventView>,
    #[serde(default, alias = "cursor")]
    pub next_cursor: u64,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub pending_question: Option<PendingQuestion>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub early_tool_results: Vec<EarlyToolResult>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub pending_steers: Vec<SteerMessage>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EventPart {
    #[serde(rename = "type")]
    pub part_type: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub call_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub args: Option<Value>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub data: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct CacheAnomalyView {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct UsageView {
    #[serde(default)]
    pub input_tokens: i32,
    #[serde(default)]
    pub output_tokens: i32,
    #[serde(default)]
    pub thinking_tokens: i32,
    #[serde(default)]
    pub cached_tokens: i32,
    #[serde(default)]
    pub cache_write_tokens: i64,
    #[serde(default)]
    pub total_tokens: i32,
    #[serde(default)]
    pub estimated_input_tokens: i32,
    #[serde(default)]
    pub provider_window_tokens: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cache_anomalies: Vec<CacheAnomalyView>,
}

impl UsageView {
    pub fn has_tokens(&self) -> bool {
        self.total_tokens > 0
            || self.estimated_input_tokens > 0
            || self.provider_window_tokens > 0
            || !self.cache_anomalies.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ErrorView {
    #[serde(default)]
    pub previous_model: String,
    #[serde(default)]
    pub previous_thinking_level: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EventView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub response_id: String,
    #[serde(default)]
    pub invocation_id: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub partial: bool,
    #[serde(default)]
    pub reset: bool,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub parts: Vec<EventPart>,
    #[serde(default)]
    pub usage: Option<UsageView>,
    #[serde(default)]
    pub error: Option<ErrorView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSSEEvent {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub is_new: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaObject {
    pub id: String,
    pub uri: String,
    pub url: String,
    pub mime_type: String,
    pub size: i64,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRef {
    pub name: String,
    pub mime_type: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSSERequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_model: Option<ChatModel>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<AttachmentRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<AttachmentRef>,
}

#[derive(Debug, Clone)]
pub enum RunStreamMessage {
    Session(SessionSSEEvent),
    Event(EventView),
    Done,
    Error(ErrorView),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    #[allow(dead_code)] // Preserve the daemon response field.
    pub timestamp: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCatalog {
    pub default_model: String,
    #[serde(default)]
    pub refresh_after_seconds: Option<u64>,
    pub models: Vec<ProviderModel>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModel {
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub token_limits: TokenLimits,
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub thinking_levels: Vec<String>,
    pub default_thinking: String,
    pub inferred: bool,
}

impl ProviderCatalog {
    pub fn model(&self, id: &str) -> Option<&ProviderModel> {
        self.models
            .iter()
            .find(|model| model.id == id)
            .or_else(|| self.models.iter().find(|model| model.matches_id(id)))
    }
}

impl ProviderModel {
    pub fn matches_id(&self, id: &str) -> bool {
        self.id == id || self.aliases.iter().any(|alias| alias == id)
    }

    pub fn context_label(&self) -> Option<String> {
        let tokens = self
            .token_limits
            .input_token_limit
            .max(self.token_limits.context_window);
        (tokens > 0).then(|| format!("{}K", tokens / 1000))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    #[serde(default)]
    pub default_model: String,
    #[serde(default)]
    pub oauth_model: String,
    #[serde(default)]
    pub oauth_default_model: String,
    #[serde(default)]
    pub oauth_thinking_level: String,
    #[serde(default)]
    pub oauth_thinking_levels: Vec<String>,

    #[serde(default)]
    pub thinking_level: String,
    #[serde(default)]
    pub thinking_levels: Vec<String>,
    #[serde(default)]
    pub auth_mode: String,
    #[serde(default)]
    pub has_api_key: bool,
    #[serde(default)]
    pub api_key_masked: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub credentials_file: String,
    #[serde(default)]
    pub max_input_tokens: i64,
    #[serde(default)]
    pub max_output_tokens: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FeishuSettingsView {
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub has_app_secret: bool,
    #[serde(default)]
    pub app_secret_masked: String,
    #[serde(default)]
    pub allow_unbound_dm: bool,
    #[serde(default)]
    pub allowed_group_chat_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_memory_idle_seconds")]
    pub idle_seconds: i32,
}

pub(crate) const fn default_memory_idle_seconds() -> i32 {
    60
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            model: String::new(),
            idle_seconds: default_memory_idle_seconds(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ContextSettings {
    #[serde(default)]
    pub trigger_ratio: f64,
    #[serde(default)]
    pub event_retention_size: i32,
    #[serde(default)]
    pub idle_compaction_enabled: bool,
    #[serde(default)]
    pub idle_compaction_minutes: i32,
    #[serde(default)]
    pub idle_compaction_min_tokens: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RemoteAccessSettingsView {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub addr: String,
    #[serde(default)]
    pub has_token: bool,
    #[serde(default)]
    pub token_masked: String,
    #[serde(default)]
    pub public_base_url: String,
    #[serde(default)]
    pub allowed_origins: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRuntimeStatus {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub addr: String,
    #[serde(default)]
    pub bound_addr: String,
    #[serde(default)]
    pub public_base_url: String,
    #[serde(default)]
    pub last_error: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTokenReveal {
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    #[allow(dead_code)] // Preserve the daemon response field.
    pub addr: String,
    #[serde(default)]
    #[allow(dead_code)] // Preserve the daemon response field.
    pub public_base_url: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub connect_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OpenAiOAuthAccount {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub plan_usage_granted: bool,
    #[serde(default)]
    pub sub: String,
    #[serde(default)]
    pub chatgpt_account_id: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub plan_type: String,
    #[serde(default)]
    pub expires_at: String,
    #[serde(default)]
    pub needs_reauth: bool,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub updated_at: String,
}

impl OpenAiOAuthAccount {
    pub fn display_label(&self) -> String {
        if !self.email.trim().is_empty() {
            self.email.trim().to_string()
        } else if !self.name.trim().is_empty() {
            self.name.trim().to_string()
        } else {
            "ChatGPT 账号".to_string()
        }
    }

    pub fn is_ready(&self) -> bool {
        self.plan_usage_granted && !self.needs_reauth
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OpenAiOAuthStatus {
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub plan_usage_granted: bool,
    #[serde(default)]
    pub active_account_id: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub plan_type: String,
    #[serde(default)]
    pub expires_at: String,
    #[serde(default)]
    pub needs_reauth: bool,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub pending_mode: String,
    #[serde(default)]
    pub pending_account_id: String,
    #[serde(default)]
    pub flow_id: String,
    #[serde(default)]
    pub flow_expires_at: String,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub restart_required: bool,
    #[serde(default)]
    pub silent: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub accounts: Vec<OpenAiOAuthAccount>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StartOpenAiOAuthResponse {
    #[serde(default)]
    pub flow_id: String,
    #[serde(default)]
    pub authorize_url: String,
    #[serde(default)]
    pub expires_at: String,
    #[serde(default)]
    pub status: OpenAiOAuthStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PublicSettings {
    #[serde(default)]
    pub default_model: String,
    #[serde(default)]
    pub workspace_dir: String,
    #[serde(default)]
    pub data_dir: String,
    #[serde(default)]
    pub deepseek: ProviderView,
    #[serde(default)]
    pub openai: ProviderView,
    #[serde(default)]
    pub grok: ProviderView,
    #[serde(default)]
    pub gemini: ProviderView,
    #[serde(default)]
    pub google_ai_studio: ProviderView,
    #[serde(default)]
    pub use_google_ai_studio: bool,
    #[serde(default, rename = "openAiOAuth")]
    pub open_ai_oauth: Option<OpenAiOAuthStatus>,
    #[serde(default)]
    pub feishu: FeishuSettingsView,
    #[serde(default)]
    pub memory: MemorySettings,
    #[serde(default)]
    pub context: ContextSettings,
    #[serde(default)]
    pub remote_access: RemoteAccessSettingsView,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FeishuBindStatus {
    #[serde(default)]
    pub bound: bool,
    #[serde(default)]
    pub open_id: String,
    #[serde(default)]
    pub bound_at: String,
    #[serde(default)]
    pub pending: Vec<PendingPairingCode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPairingCode {
    pub code: String,
    pub open_id: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FeishuRuntimeStatus {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleView {
    pub id: i64,
    pub name: String,
    pub prompt: String,
    pub schedule_kind: String,
    pub time_of_day: String,
    #[serde(default)]
    pub weekday: Option<i32>,
    pub timezone: String,
    pub enabled: bool,
    #[serde(default)]
    pub schedule_label: String,
    #[serde(default)]
    pub last_status: String,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub last_session_id: String,
    #[serde(default)]
    pub next_run_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleDraft {
    pub name: String,
    pub prompt: String,
    pub schedule_kind: String,
    pub time_of_day: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekday: Option<i32>,
    pub timezone: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySourceView {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub event_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntryView {
    pub path: String,
    #[serde(default, alias = "title")]
    pub name: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub sources: Vec<MemorySourceView>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MemoryFileView {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySearchMatch {
    pub path: String,
    #[serde(default)]
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub roots: Vec<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorkspaceContext {
    pub roots: Vec<String>,
    pub instructions: Vec<WorkspaceInstruction>,
    pub skills: Vec<WorkspaceSkill>,
    pub warnings: Vec<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct WorkspaceInstruction {
    pub path: String,
    pub scope: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct WorkspaceSkill {
    pub name: String,
    pub description: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFileChange {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub staged: bool,
    #[serde(default)]
    pub added: i32,
    #[serde(default)]
    pub removed: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitStatus {
    #[serde(default)]
    pub is_repo: bool,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    #[allow(dead_code)] // Preserve the daemon response field.
    pub dirty: bool,
    #[serde(default)]
    pub ahead: i32,
    #[serde(default)]
    pub behind: i32,
    #[serde(default)]
    pub files: Vec<GitFileChange>,
    #[serde(default)]
    pub total_added: i32,
    #[serde(default)]
    pub total_removed: i32,
    #[serde(default)]
    pub error: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitDiff {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub diff: String,
    #[serde(default)]
    pub truncated: bool,
}

#[cfg(test)]
mod tests {
    use super::{
        ModelsResponse, OpenAiOAuthStatus, ProviderCatalog, ProviderView, PublicSettings,
        RunEventsResponse,
    };

    #[test]
    fn catalog_limits_and_switch_error_decode() {
        let catalog: super::ProviderCatalog = serde_json::from_str(
            r#"{"defaultModel":"large","models":[{"id":"large","defaultThinking":"high","inferred":false,"tokenLimits":{"contextWindow":500000}},{"id":"small","defaultThinking":"low","inferred":true,"tokenLimits":{"inputTokenLimit":131072}}]}"#,
        ).unwrap();
        assert_eq!(catalog.models[0].token_limits.context_window, 500000);
        assert_eq!(catalog.models[1].token_limits.input_token_limit, 131072);
        let error: super::ErrorView = serde_json::from_str(
            r#"{"code":"model_switch_context_exceeded","previousModel":"large","previousThinkingLevel":"low","targetModel":"small"}"#,
        ).unwrap();
        assert_eq!(error.previous_model, "large");
        assert_eq!(error.previous_thinking_level, "low");
    }

    #[test]
    fn model_catalog_matches_daemon_object_response() {
        let response: ModelsResponse = serde_json::from_str(
            r#"{
            "defaultModel":"deepseek",
            "models":[
                {"name":"deepseek","supportsImages":true,"supportsFiles":false},
                {"name":"openai","supportsImages":true,"supportsFiles":true},
                {"name":"gemini","supportsImages":true,"supportsFiles":true}
            ]
        }"#,
        )
        .unwrap();
        assert_eq!(response.default_model, "deepseek");
        assert_eq!(
            response
                .models
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>(),
            vec!["deepseek", "openai", "gemini"]
        );
        assert!(response.models[0].supports_images);
        assert!(!response.models[0].supports_files);
        assert!(response.models[1].supports_files);
        assert!(response.models[2].supports_images);
        assert!(response.models[2].supports_files);
    }

    #[test]
    fn public_settings_deserializes_gcp_gemini_fields() {
        let settings: PublicSettings = serde_json::from_str(
            r#"{
            "defaultModel":"gemini",
            "gemini":{
                "hasApiKey":false,
                "model":"gemini-4-hydrogen",
                "project":"my-gcp-project",
                "location":"global",
                "credentialsFile":"/path/to/sa.json"
            }
        }"#,
        )
        .unwrap();
        assert_eq!(settings.default_model, "gemini");
        assert_eq!(settings.gemini.model, "gemini-4-hydrogen");
        assert_eq!(settings.gemini.project, "my-gcp-project");
        assert_eq!(settings.gemini.location, "global");
        assert_eq!(settings.gemini.credentials_file, "/path/to/sa.json");
        assert!(!settings.use_google_ai_studio);
        assert!(!settings.google_ai_studio.has_api_key);
    }

    #[test]
    fn public_settings_deserializes_ai_studio_separately_from_vertex_ai() {
        let settings: PublicSettings = serde_json::from_str(
            r#"{
                "useGoogleAiStudio": true,
                "googleAiStudio": {"hasApiKey": true, "model": "studio-model"},
                "gemini": {"project": "vertex-project", "model": "vertex-model"}
            }"#,
        )
        .unwrap();
        assert!(settings.use_google_ai_studio);
        assert!(settings.google_ai_studio.has_api_key);
        assert_eq!(settings.google_ai_studio.model, "studio-model");
        assert_eq!(settings.gemini.project, "vertex-project");
        assert_eq!(settings.gemini.model, "vertex-model");
    }

    #[test]
    fn public_settings_deserializes_openai_oauth_status() {
        let settings: PublicSettings = serde_json::from_str(
            r#"{
                "openai": {"authMode": "chatgpt_oauth", "model": "gpt-6.2-sol"},
                "openAiOAuth": {
                    "connected": true,
                    "planUsageGranted": true,
                    "email": "alice@example.com",
                    "planType": "pro"
                }
            }"#,
        )
        .unwrap();
        assert_eq!(settings.openai.auth_mode, "chatgpt_oauth");
        assert_eq!(settings.openai.model, "gpt-6.2-sol");
        let oauth = settings.open_ai_oauth.expect("openAiOAuth should deserialize");
        assert!(oauth.connected);
        assert!(oauth.plan_usage_granted);
        assert_eq!(oauth.email, "alice@example.com");
        assert_eq!(oauth.plan_type, "pro");
        assert!(oauth.accounts.is_empty());
    }

    #[test]
    fn openai_oauth_status_deserializes_multi_account_list() {
        let status: OpenAiOAuthStatus = serde_json::from_str(
            r#"{
                "connected": true,
                "planUsageGranted": true,
                "activeAccountId": "acct-2",
                "email": "bob@example.com",
                "planType": "plus",
                "pendingMode": "add",
                "accounts": [
                    {
                        "id": "acct-1",
                        "active": false,
                        "planUsageGranted": true,
                        "chatgptAccountId": "ws-1",
                        "email": "alice@example.com",
                        "planType": "pro"
                    },
                    {
                        "id": "acct-2",
                        "active": true,
                        "planUsageGranted": true,
                        "chatgptAccountId": "ws-2",
                        "email": "bob@example.com",
                        "planType": "plus"
                    }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(status.active_account_id, "acct-2");
        assert_eq!(status.pending_mode, "add");
        assert_eq!(status.accounts.len(), 2);
        assert!(status.accounts[1].active);
        assert_eq!(status.accounts[0].chatgpt_account_id, "ws-1");
        assert_eq!(status.accounts[1].display_label(), "bob@example.com");
    }

    #[test]
    fn provider_models_decode_aliases_and_context() {
        let catalog: ProviderCatalog = serde_json::from_value(serde_json::json!({
            "defaultModel": "latest",
            "models": [
                {"id":"snapshot","aliases":["latest","exact"],"tokenLimits":{"contextWindow":1048576},"defaultThinking":"high","inferred":false},
                {"id":"exact","tokenLimits":{"inputTokenLimit":400000},"defaultThinking":"auto","inferred":true}
            ]
        })).unwrap();
        assert!(catalog.models[0].matches_id("latest"));
        assert!(!catalog.models[0].matches_id("missing"));
        assert_eq!(catalog.model("latest").unwrap().id, "snapshot");
        assert_eq!(catalog.model("exact").unwrap().id, "exact");
        assert_eq!(catalog.models[0].context_label().as_deref(), Some("1048K"));
        assert_eq!(catalog.models[1].context_label().as_deref(), Some("400K"));
        assert!(catalog.models[1].aliases.is_empty());
    }

    #[test]
    fn provider_view_decodes_independent_oauth_tuning_and_offline_metadata() {
        let view: ProviderView = serde_json::from_value(serde_json::json!({
            "model":"api-model", "defaultModel":"api-default", "thinkingLevel":"low", "thinkingLevels":["low","high"],
            "oauthModel":"oauth-model", "oauthDefaultModel":"oauth-default", "oauthThinkingLevel":"auto", "oauthThinkingLevels":["high","xhigh"]
        })).unwrap();
        assert_eq!(view.model, "api-model");
        assert_eq!(view.default_model, "api-default");
        assert_eq!(view.thinking_level, "low");
        assert_eq!(view.thinking_levels, ["low", "high"]);
        assert_eq!(view.oauth_model, "oauth-model");
        assert_eq!(view.oauth_default_model, "oauth-default");
        assert_eq!(view.oauth_thinking_level, "auto");
        assert_eq!(view.oauth_thinking_levels, ["high", "xhigh"]);
    }

    #[test]
    fn empty_model_catalog_is_valid() {
        let response: ModelsResponse =
            serde_json::from_str(r#"{"defaultModel":"","models":[]}"#).unwrap();
        assert!(response.models.is_empty());
    }

    #[test]
    fn run_events_response_deserializes_next_cursor() {
        let response: RunEventsResponse = serde_json::from_str(
            r#"{"events":[],"nextCursor":42,"running":true}"#,
        )
        .unwrap();
        assert_eq!(response.next_cursor, 42);
        assert!(response.running);
    }

    #[test]
    fn public_settings_deserializes_idle_compaction_context_fields() {
        let settings: PublicSettings = serde_json::from_str(
            r#"{
                "defaultModel": "openai",
                "context": {
                    "triggerRatio": 0.9,
                    "eventRetentionSize": 10,
                    "idleCompactionEnabled": true,
                    "idleCompactionMinutes": 25,
                    "idleCompactionMinTokens": 60000
                }
            }"#,
        )
        .unwrap();
        assert!(settings.context.idle_compaction_enabled);
        assert_eq!(settings.context.idle_compaction_minutes, 25);
        assert_eq!(settings.context.idle_compaction_min_tokens, 60_000);
    }

    #[test]
    fn run_events_response_accepts_null_events_and_steers() {
        let response: RunEventsResponse = serde_json::from_str(
            r#"{"events":null,"nextCursor":42,"running":true,"pendingSteers":null}"#,
        )
        .unwrap();
        assert!(response.events.is_empty());
        assert!(response.pending_steers.is_empty());
        assert_eq!(response.next_cursor, 42);
        assert!(response.running);
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenLimits {
    #[serde(default)]
    pub input_token_limit: u64,
    #[serde(default)]
    pub context_window: u64,
}
