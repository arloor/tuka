use crate::api::client::{ApiClient, MAX_MEDIA_BYTES, SessionHttpTiming, SessionListQuery};
use crate::api::types::*;
use crate::autostart::AutostartStatus;
use crate::macos_permissions::{self, MacOsPermissionStatus};
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::sidecar::SidecarManager;
use crate::state::message_queue::MessageQueue;
use crate::state::session_vm::{SessionViewModel, ToolCallItem, WorkArtifacts, WorkCommand};
use crate::tray::TrayHandle;
use crate::ui::a11y::{
    a11y_alert, a11y_heading, a11y_heading_with, a11y_label, a11y_label_with, a11y_status,
    is_activation_key, named_id,
};
use crate::ui::chat_view::{
    ChatEmptyStateContext, ChatTimelineCallbacks, ReplyUsage, SubagentCompactionStatus,
    SubagentLiveStats, TimelinePlanCache, abbreviate_home, format_short_url,
    normalize_screenshot_path_key, render_chat_timeline, render_empty_workbench,
    render_usage_compact_pill, split_filename_dir, toggle_activity_override,
};
use crate::ui::clipboard_image::{
    ClipboardPasteOutcome, PastedImagePayload, is_paste_keystroke, next_pasted_image_name,
    resolve_clipboard_paste,
};
use crate::ui::image_cache::{
    RAW_URI_BYTES_BUDGET, RawBytesCache, SESSION_WARM_THUMBNAIL_BUDGET_BYTES, TukaImageCache,
    lookup_image_dimensions, probe_local_image_dimensions, record_image_dimensions,
};
use crate::ui::image_viewer::{
    ImageGallerySource, ImagePreviewItem, ImageViewerCallbacks, ImageViewerState, OnPreviewImage,
    collect_conversation_images, collect_subagent_images_with_steps, render_image_viewer_overlay,
    subagent_step_shot_key,
};
use crate::ui::markdown_view::{render_compact_markdown_doc, render_unified_diff_view};
use crate::ui::memory_view::{
    MEMORY_MAX_FILES, MemoryDocState, MemoryEditTarget, MemoryForm, MemoryFormField,
    MemoryPanelCallbacks, MemoryPanelProps, MemoryWorkspaceState, build_memory_content,
    clear_memory_inputs, hydrate_memory_inputs, memory_form_from_file, memory_form_from_inputs,
    memory_path_for_name, pick_next_memory_after_delete, render_memory_panel, validate_memory_form,
};
use crate::ui::model_icons::{ModelProvider, model_display_name, model_logo_icon};
use crate::ui::preferences::{
    DesktopPreferences, ProjectSortOrder, SidebarGroupBy, UI_SCALE_PRESETS, UiTextSmoothing,
    normalize_ui_scale_pct,
};
use crate::ui::qr::encode_qr;
use crate::ui::question_panel::{QuestionDraft, QuestionPanelCallbacks, render_question_panel};
use crate::ui::selectable_text::{begin_render_frame, selectable_text};
use crate::ui::settings_view::*;
use crate::ui::sidebar_model::{
    self, TaskFilter, TaskListScope, main_list_pinned_filter, parse_rfc3339_unix_secs,
};
use crate::ui::spinner::Spinner;
use crate::ui::theme::typography;
use crate::updater::{
    UpdateManager, UpdatePhase, UpdateReleaseInfo, UpdateSettings, UpdateSnapshot,
    format_bytes_human,
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, ObjectFit, Orientation, ParentElement as _,
    Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled,
    StyledImage as _, Subscription, Window, actions, div, img, px,
};
use gpui_base::{GlobalState, TextSelection};
use gpui_component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_component::input::{
    Escape as InputEscape, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    ActiveTheme, Disableable as _, Icon, Side, Sizable as _, StyledExt, ThemeMode, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit_assets::IconName;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod chat_models;
pub(crate) mod work_panel;
use work_panel::OnWorkAction;

/// Coalescing interval for high-frequency partial SSE streaming deltas (~20 fps).
/// First token and non-partial/control events still flush immediately with 0 ms delay.
const STREAM_UI_FLUSH_INTERVAL: Duration = Duration::from_millis(50);
/// Polling interval for `attach_running_session_stream` while the window is occluded/hidden.
const HIDDEN_RUN_POLL_INTERVAL: Duration = Duration::from_secs(2);

actions!(
    tuka,
    [
        NewTask,
        FocusTaskSearch,
        ToggleSidebar,
        ToggleInspector,
        CloseInspector,
        OpenSettings,
        NavigateBack,
        NavigateForward,
        SaveDocument,
        CancelRun
    ]
);

#[derive(Debug, Clone, PartialEq, Eq)]
enum NavEntry {
    Home { project_id: String },
    Session(String),
    Settings(SettingsTab),
    Projects(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePage {
    Chat,
    Settings,
    Projects,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectorTab {
    Changes,
    Context,
    Touched,
    Artifacts,
}

impl InspectorTab {
    const ALL: [Self; 4] = [Self::Changes, Self::Context, Self::Touched, Self::Artifacts];

    fn index(self) -> usize {
        Self::ALL.iter().position(|tab| *tab == self).unwrap()
    }

    fn adjacent(self, forward: bool) -> Self {
        let step = if forward { 1 } else { Self::ALL.len() - 1 };
        Self::ALL[(self.index() + step) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PendingAttachment {
    media: MediaObject,
    is_image: bool,
}

#[derive(Default)]
struct SessionReplayTiming {
    http: SessionHttpTiming,
    json_decode: Option<Duration>,
    replay: Option<Duration>,
    seed_images: Option<Duration>,
    finished_at: Option<Instant>,
}

/// Lightweight UI state preserved across window close-to-tray destruction and reopen.
#[derive(Clone, Default)]
pub struct WindowReopenState {
    pub(crate) session_id: String,
    pub(crate) selected_project: String,
    pub(crate) composer_key: String,
    pub(crate) composer_text: String,
    pub(crate) pending_attachments: Vec<PendingAttachment>,
    pub(crate) drafts: HashMap<String, (String, Vec<PendingAttachment>)>,
}

#[derive(Clone, PartialEq, Eq)]
enum BannerAction {
    ApproveFeishu(String),
    Reply(String),
    Unarchive(String),
}

#[derive(Clone)]
enum DeleteTarget {
    Session(String),
    Project(String),
    Schedule(i64),
    Memory { path: String, revision: String },
}

#[derive(Default)]
struct TaskList {
    page: SessionListResponse,
    show_all: bool,
    loading: Option<gpui::Task<()>>,
    generation: u64,
    initial_load_logged: bool,
}

pub struct TukaApp {
    rt: tokio::runtime::Handle,
    sidecar: SidecarManager,
    api: ApiClient,
    updater: UpdateManager,
    update_snapshot: UpdateSnapshot,
    update_banner_dismissed_tag: Option<String>,
    macos_translocation_banner_visible: bool,
    auto_check_updates: bool,
    auto_download_updates: bool,
    skipped_update_version: Option<String>,
    focus_handle: FocusHandle,
    window_handle: gpui::AnyWindowHandle,
    opened_at: Instant,
    preferences: DesktopPreferences,
    preferences_path: PathBuf,
    preferences_save: Option<gpui::Task<()>>,

    active_page: ActivePage,
    settings_tab: SettingsTab,
    macos_permissions: MacOsPermissionStatus,
    floating_bar_generation: u64,
    floating_bar_task: Option<gpui::Task<()>>,
    permission_guide_open: bool,
    permission_guide_dismissed: bool,
    permission_guide_focus: FocusHandle,
    permission_restart_highlighted: bool,
    settings_tab_focus: Vec<FocusHandle>,
    is_dark: bool,
    ui_scale_pct: u16,
    ui_text_smoothing: UiTextSmoothing,
    sidebar_visible: bool,
    search_visible: bool,
    inspector_visible: bool,
    inspector_tab: InspectorTab,
    inspector_tab_focus: [FocusHandle; InspectorTab::ALL.len()],
    last_viewport_width: f32,
    diff_fullscreen: bool,
    nav_history: Vec<NavEntry>,
    nav_index: usize,
    nav_suppress_record: bool,

    // Catalog & Chat state
    models: Vec<String>,
    models_loading: bool,
    models_error: Option<String>,
    default_model: String,
    default_model_draft: Option<String>,
    selected_model: String,
    chat_models: chat_models::ChatModels,
    task_lists: HashMap<TaskListScope, TaskList>,
    deleting_sessions: HashSet<String>,
    running_sessions: HashSet<String>,
    active_session_cache: HashMap<String, SessionListItem>,
    active_meta_inflight: HashSet<String>,
    archived_active_sessions: HashSet<String>,
    cancelling_sessions: HashSet<String>,
    browser_bridge_connected: Option<bool>,
    browser_bridge_status_unavailable: bool,
    browser_guide_expanded: bool,
    update_quarantine_tip_expanded: bool,
    global_reconnecting: bool,
    pending_steers: HashMap<String, Vec<SteerMessage>>,
    message_queue: MessageQueue,
    pending_questions: HashMap<String, PendingQuestion>,
    question_drafts: HashMap<String, QuestionDraft>,
    question_focus: FocusHandle,
    active_question_focus: Option<String>,
    task_filter: TaskFilter,
    sidebar_group_by: SidebarGroupBy,
    sidebar_project_sort: ProjectSortOrder,
    sidebar_show_pinned_section: bool,
    sidebar_float_active_tasks: bool,
    sidebar_hide_empty_projects: bool,
    collapsed_sections: BTreeSet<String>,
    pinned_projects: BTreeSet<String>,
    pending_read: Option<String>,
    view_epoch: u64,
    run_stream_gen: u64,
    session_loading: bool,
    loading_session_id: Option<String>,
    settings_saving: bool,
    settings_saving_inline: bool,
    gemini_mode_draft: Option<bool>,
    openai_oauth_mode_draft: Option<bool>,
    openai_oauth_busy: bool,
    openai_oauth_authorize_url: Option<String>,
    current_vm: SessionViewModel,
    run_notices: HashMap<String, (String, bool)>,
    expanded_thinking: HashSet<String>,
    work: work_panel::WorkPanel,
    expanded_tools: HashSet<String>,
    activity_overrides: HashMap<String, bool>,
    expanded_skills: HashSet<String>,
    pending_attachments: Vec<PendingAttachment>,
    uploading_attachments: usize,
    attachment_focus: Option<String>,
    pasted_image_seq: u64,
    composer_session: String,
    drafts: HashMap<String, (String, Vec<PendingAttachment>)>,
    reset_composer: bool,
    pending_composer_insert: Option<String>,
    timeline_scroll: ScrollHandle,
    follow_output: bool,
    timeline_scrollbar_used: Rc<std::cell::Cell<bool>>,
    timeline_plan_cache: TimelinePlanCache,
    window_visible: bool,
    window_visible_flag: Arc<AtomicBool>,
    window_visible_notify: Arc<tokio::sync::Notify>,
    hidden_ui_dirty: bool,
    hidden_refresh_sessions: bool,
    hidden_refresh_git: bool,
    hidden_refresh_mgmt: bool,

    // Projects, Workspace & Git inspector state
    projects: Vec<Project>,
    selected_project: String,
    collapsed_projects: BTreeSet<String>,
    agent_steps: AgentSteps,
    agent_status: AgentStatus,
    agent_usage: HashMap<(String, String, String), ReplyUsage>,
    agent_compaction: HashMap<(String, String, String), SubagentCompactionStatus>,
    selected_agent: Option<(String, String, String)>,
    workspace_context: WorkspaceContext,
    workspace_loading: bool,
    context_request: u64,
    git_status: WorkspaceGitStatus,
    git_loading: bool,
    git_request: u64,
    selected_diff_path: String,
    selected_diff: Option<WorkspaceGitDiff>,
    diff_loading: bool,
    diff_request: u64,
    project_edit_id: String,
    pending_project_name: Option<String>,
    project_roots: Vec<String>,
    project_name: Entity<InputState>,
    project_saving: bool,

    // Management data
    settings: PublicSettings,
    autostart_status: AutostartStatus,
    feishu_status: FeishuRuntimeStatus,
    feishu_bind: FeishuBindStatus,
    schedules: Vec<ScheduleView>,
    schedule_draft_kind: String,
    schedule_weekday: i32,
    schedule_validation: Option<String>,
    keys_to_clear: HashSet<String>,
    memories: Vec<MemoryEntryView>,
    memories_version: u64,
    memory_workspace: MemoryWorkspaceState,
    memory_request: u64,
    memory_list_request: u64,
    memory_search_request: u64,
    memory_search_task: Option<gpui::Task<()>>,
    allow_unbound_dm_draft: bool,
    remote_status: RemoteRuntimeStatus,
    remote_enabled_draft: bool,
    remote_revealed: Option<RemoteTokenReveal>,
    remote_qr_image: Option<std::sync::Arc<gpui::Image>>,

    // Inputs
    search_input: Entity<InputState>,
    composer_input: Entity<TextareaState>,
    settings_inputs: SettingsInputs,

    // Feedback banner & image lightbox
    banner_message: Option<String>,
    action_banners: Vec<(String, BannerAction)>,
    toast: Option<String>,
    toast_timer: Option<gpui::Task<()>>,
    copied_seq: u64,
    image_viewer: Option<ImageViewerState>,
    image_feedback: Option<String>,
    image_viewer_focus: FocusHandle,
    image_viewer_focus_pending: bool,
    image_viewer_return_focus: Option<FocusHandle>,
    image_raw_bytes: RawBytesCache,
    session_image_cache: Entity<TukaImageCache>,
    session_image_cache_scope: String,
    subagent_image_cache: Entity<TukaImageCache>,
    subagent_image_cache_scope: Option<(String, String, String)>,
    viewer_image_cache: Entity<TukaImageCache>,
    viewer_prewarm_until: Option<std::time::Instant>,
    viewer_prewarm_cleanup: Option<gpui::Task<()>>,
    pending_viewer_open: Option<gpui::Task<()>>,
    pending_viewer_open_seq: u64,
    bg_tokio_tasks: Vec<tokio::task::JoinHandle<()>>,
    _bg_tasks: Vec<gpui::Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for TukaApp {
    fn drop(&mut self) {
        if self.floating_bar_task.take().is_some() {
            macos_permissions::hide_floating_drag_bar();
        }
        for handle in self.bg_tokio_tasks.drain(..) {
            handle.abort();
        }
    }
}

impl TukaApp {
    pub fn new(
        rt: tokio::runtime::Handle,
        sidecar: SidecarManager,
        api: ApiClient,
        updater: UpdateManager,
        preferences: DesktopPreferences,
        preferences_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索对话与任务…"));
        let composer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 7)
                .submit_on_enter(true)
                .placeholder("输入任务指令，粘贴图片、代码或报错信息…")
        });
        let settings_inputs = SettingsInputs::new(window, cx);
        let project_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder("留空则自动使用主目录名称（如 tuka）")
        });

        let mut subs = Vec::new();
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.macos_permissions.supported {
                this.cancel_floating_drag_bar();
                this.refresh_macos_permissions(cx);
            } else {
                cx.notify();
            }
        }));
        subs.push(cx.subscribe_in(
            &project_name,
            window,
            |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => {
                    if this.active_page == ActivePage::Projects
                        && !this.project_saving
                        && !this.project_roots.is_empty()
                    {
                        this.save_project(cx);
                    }
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &search_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                    this.task_lists.remove(&TaskListScope::Search);
                    this.refresh_sessions(cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &composer_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                cx.notify();
                if let InputEvent::PressEnter { shift, secondary } = event {
                    if !shift {
                        this.submit_current_message(*secondary, window, cx);
                    }
                }
            },
        ));

        // Subscribe only to InputEvent::Change instead of cx.observe(...) so cursor blinking
        // (~2Hz) and selection/caret movement never trigger full-window TukaApp re-renders.
        for input in [
            &settings_inputs.deepseek_key,
            &settings_inputs.deepseek_base,
            &settings_inputs.openai_key,
            &settings_inputs.openai_base,
            &settings_inputs.openai_model,
            &settings_inputs.openai_oauth_model,
            &settings_inputs.grok_key,
            &settings_inputs.grok_base,
            &settings_inputs.grok_model,
            &settings_inputs.google_ai_studio_key,
            &settings_inputs.google_ai_studio_model,
            &settings_inputs.gemini_key,
            &settings_inputs.gemini_base,
            &settings_inputs.gemini_model,
            &settings_inputs.gemini_project,
            &settings_inputs.gemini_location,
            &settings_inputs.gemini_credentials_file,
            &settings_inputs.feishu_app_id,
            &settings_inputs.feishu_app_secret,
            &settings_inputs.feishu_allowed_groups,
            &settings_inputs.sched_name,
            &settings_inputs.sched_time,
        ] {
            subs.push(
                cx.subscribe_in(input, window, |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change)
                        && this.active_page == ActivePage::Settings
                    {
                        cx.notify();
                    }
                },
            ));
        }
        for input in [
            &settings_inputs.memory_name,
            &settings_inputs.memory_summary,
            &settings_inputs.memory_scope,
        ] {
            subs.push(cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.memory_workspace
                            .recompute_edit_metrics(&this.settings_inputs, cx);
                        if this.active_page == ActivePage::Settings
                            && this.settings_tab == SettingsTab::Memory
                        {
                            cx.notify();
                        }
                    }
                },
            ));
        }
        subs.push(cx.subscribe_in(
            &settings_inputs.memory_search,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.on_memory_search_changed(cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &settings_inputs.memory_idle_seconds,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if this.active_page == ActivePage::Settings
                        && this.settings_tab == SettingsTab::Memory
                    {
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. }
                    if this.active_page == ActivePage::Settings
                        && this.settings_tab == SettingsTab::Memory =>
                {
                    this.save_memory_idle_seconds(window, cx);
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &settings_inputs.memory_editor,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.memory_workspace
                        .recompute_edit_metrics(&this.settings_inputs, cx);
                    if this.active_page == ActivePage::Settings
                        && this.settings_tab == SettingsTab::Memory
                    {
                        cx.notify();
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &settings_inputs.sched_prompt,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change)
                    && this.active_page == ActivePage::Settings
                {
                    cx.notify();
                }
            },
        ));

        let focus_handle = cx.focus_handle();
        let image_viewer_focus = cx.focus_handle();
        let image_raw_bytes = RawBytesCache::new(RAW_URI_BYTES_BUDGET);
        let session_image_cache = TukaImageCache::new_thumbnail(image_raw_bytes.clone(), cx);
        let subagent_image_cache = TukaImageCache::new_thumbnail(image_raw_bytes.clone(), cx);
        let viewer_image_cache =
            TukaImageCache::new_windowed_full_res(3, image_raw_bytes.clone(), cx);
        subs.push(cx.observe_window_bounds(window, |_, _, cx| cx.notify()));
        subs.push(
            cx.observe_window_visibility(window, |this, visibility, _, cx| {
            this.handle_window_visibility_change(visibility.is_visible(), cx);
            }),
        );
        let window_visible = window.is_visible();
        let window_visible_flag = Arc::new(AtomicBool::new(window_visible));
        let window_visible_notify = Arc::new(tokio::sync::Notify::new());
        let update_snapshot = updater.snapshot();
        let auto_check_updates = preferences.auto_check_updates;
        let auto_download_updates = preferences.auto_download_updates;
        let skipped_update_version = preferences.skipped_update_version.clone();
        let mut app = Self {
            rt,
            sidecar,
            api,
            updater,
            update_snapshot,
            update_banner_dismissed_tag: None,
            macos_translocation_banner_visible:
                crate::updater::is_running_from_translocated_macos_app(),
            auto_check_updates,
            auto_download_updates,
            skipped_update_version,
            focus_handle,
            window_handle: window.window_handle(),
            opened_at: Instant::now(),
            active_page: ActivePage::Chat,
            settings_tab: SettingsTab::Models,
            macos_permissions: macos_permissions::check_permissions(),
            floating_bar_generation: 0,
            floating_bar_task: None,
            permission_guide_open: false,
            permission_guide_dismissed: false,
            permission_guide_focus: cx.focus_handle(),
            permission_restart_highlighted: false,
            settings_tab_focus: SettingsTab::all()
                .iter()
                .map(|_| cx.focus_handle())
                .collect(),
            is_dark: cx.theme().mode.is_dark(),
            ui_scale_pct: normalize_ui_scale_pct(preferences.ui_scale_pct),
            ui_text_smoothing: preferences.ui_text_smoothing,
            sidebar_visible: preferences.sidebar_visible,
            search_visible: false,
            inspector_visible: preferences.inspector_visible,
            inspector_tab: InspectorTab::Changes,
            inspector_tab_focus: InspectorTab::ALL.map(|_| cx.focus_handle()),
            last_viewport_width: 1360.0,
            diff_fullscreen: false,
            nav_history: vec![NavEntry::Home {
                project_id: String::new(),
            }],
            nav_index: 0,
            nav_suppress_record: false,
            models: Vec::new(),
            models_loading: true,
            models_error: None,
            default_model: String::new(),
            default_model_draft: None,
            selected_model: String::new(),
            chat_models: Default::default(),
            task_lists: HashMap::new(),
            deleting_sessions: HashSet::new(),
            running_sessions: HashSet::new(),
            active_session_cache: HashMap::new(),
            active_meta_inflight: HashSet::new(),
            archived_active_sessions: HashSet::new(),
            cancelling_sessions: HashSet::new(),
            browser_bridge_connected: None,
            browser_bridge_status_unavailable: false,
            browser_guide_expanded: false,
            update_quarantine_tip_expanded: false,
            global_reconnecting: false,
            pending_steers: HashMap::new(),
            message_queue: MessageQueue::default(),
            pending_questions: HashMap::new(),
            question_drafts: HashMap::new(),
            question_focus: cx.focus_handle(),
            active_question_focus: None,
            task_filter: TaskFilter::Active,
            sidebar_group_by: preferences.sidebar_group_by,
            sidebar_project_sort: preferences.sidebar_project_sort,
            sidebar_show_pinned_section: preferences.sidebar_show_pinned_section,
            sidebar_float_active_tasks: preferences.sidebar_float_active_tasks,
            sidebar_hide_empty_projects: preferences.sidebar_hide_empty_projects,
            collapsed_sections: preferences.sidebar_collapsed_sections.clone(),
            pinned_projects: preferences.sidebar_pinned_projects.clone(),
            pending_read: None,
            view_epoch: 0,
            run_stream_gen: 0,
            session_loading: false,
            loading_session_id: None,
            settings_saving: false,
            settings_saving_inline: false,
            gemini_mode_draft: None,
            openai_oauth_mode_draft: None,
            openai_oauth_busy: false,
            openai_oauth_authorize_url: None,
            current_vm: SessionViewModel::default(),
            run_notices: HashMap::new(),
            expanded_thinking: HashSet::new(),
            work: Default::default(),
            expanded_tools: HashSet::new(),
            activity_overrides: HashMap::new(),
            expanded_skills: HashSet::new(),
            pending_attachments: Vec::new(),
            uploading_attachments: 0,
            attachment_focus: None,
            pasted_image_seq: 0,
            composer_session: String::new(),
            drafts: HashMap::new(),
            reset_composer: false,
            pending_composer_insert: None,
            timeline_scroll: ScrollHandle::new(),
            follow_output: true,
            timeline_scrollbar_used: Rc::new(std::cell::Cell::new(false)),
            timeline_plan_cache: TimelinePlanCache::default(),
            window_visible,
            window_visible_flag,
            window_visible_notify,
            hidden_ui_dirty: false,
            hidden_refresh_sessions: false,
            hidden_refresh_git: false,
            hidden_refresh_mgmt: false,
            projects: Vec::new(),
            selected_project: String::new(),
            collapsed_projects: preferences.sidebar_collapsed_projects.clone(),
            agent_steps: HashMap::new(),
            agent_status: HashMap::new(),
            agent_usage: HashMap::new(),
            agent_compaction: HashMap::new(),
            selected_agent: None,
            workspace_context: WorkspaceContext::default(),
            workspace_loading: false,
            context_request: 0,
            git_status: WorkspaceGitStatus::default(),
            git_loading: false,
            git_request: 0,
            selected_diff_path: String::new(),
            selected_diff: None,
            diff_loading: false,
            diff_request: 0,
            project_edit_id: String::new(),
            pending_project_name: None,
            project_roots: Vec::new(),
            project_name,
            project_saving: false,
            settings: PublicSettings::default(),
            autostart_status: crate::autostart::status(),
            feishu_status: FeishuRuntimeStatus::default(),
            feishu_bind: FeishuBindStatus::default(),
            schedules: Vec::new(),
            schedule_draft_kind: "daily".into(),
            schedule_weekday: 1,
            schedule_validation: None,
            keys_to_clear: HashSet::new(),
            memories: Vec::new(),
            memories_version: 0,
            memory_workspace: MemoryWorkspaceState::new(),
            memory_request: 0,
            memory_list_request: 0,
            memory_search_request: 0,
            memory_search_task: None,
            allow_unbound_dm_draft: false,
            remote_status: RemoteRuntimeStatus::default(),
            remote_enabled_draft: false,
            remote_revealed: None,
            remote_qr_image: None,
            search_input,
            composer_input,
            settings_inputs,
            banner_message: None,
            action_banners: Vec::new(),
            toast: None,
            toast_timer: None,
            copied_seq: 0,
            image_viewer: None,
            image_feedback: None,
            image_viewer_focus,
            image_viewer_focus_pending: false,
            image_viewer_return_focus: None,
            image_raw_bytes,
            session_image_cache,
            session_image_cache_scope: String::new(),
            subagent_image_cache,
            subagent_image_cache_scope: None,
            viewer_image_cache,
            viewer_prewarm_until: None,
            viewer_prewarm_cleanup: None,
            pending_viewer_open: None,
            pending_viewer_open_seq: 0,
            preferences,
            preferences_path,
            preferences_save: None,
            bg_tokio_tasks: Vec::new(),
            _bg_tasks: Vec::new(),
            _subscriptions: subs,
        };

        let copy_target = cx.entity().downgrade();
        cx.set_global(CopyFeedback {
            target: copy_target,
            copied_key: None,
        });
        app.composer_input.focus_handle(cx).focus(window, cx);
        app.bootstrap_data(window, cx);
        app.start_global_event_listener(cx);
        if app.macos_permissions.supported {
            let initial_permissions = app.macos_permissions.clone();
            app.rt.spawn_blocking(move || {
                macos_permissions::record_observed_permissions(&initial_permissions);
            });
        }
        let mut update_rx = app.updater.subscribe();
        let update_watch_task = cx.spawn(async move |this, cx| {
            loop {
                if update_rx.changed().await.is_err() {
                    break;
                }
                let next = update_rx.borrow_and_update().clone();
                if this
                    .update(cx, |this, cx| {
                        if this.update_snapshot != next {
                            this.update_snapshot = next;
                            this.notify_if_visible(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        app._bg_tasks.push(update_watch_task);
        let clock_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                if this
                    .update(cx, |this, cx| this.notify_if_visible(cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        app._bg_tasks.push(clock_task);
        app
    }

    fn notify_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.window_visible {
            cx.notify();
        } else {
            self.hidden_ui_dirty = true;
        }
    }

    fn refresh_sessions_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.window_visible {
            self.refresh_sessions(cx);
        } else {
            self.hidden_refresh_sessions = true;
        }
    }

    fn refresh_git_status_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.window_visible {
            self.refresh_git_status(cx);
        } else {
            self.hidden_refresh_git = true;
        }
    }

    fn refresh_management_tabs_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.window_visible {
            self.refresh_management_tabs(cx);
        } else {
            self.hidden_refresh_mgmt = true;
        }
    }

    fn handle_window_visibility_change(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.window_visible == visible {
            return;
        }
        self.window_visible = visible;
        self.window_visible_flag.store(visible, Ordering::Relaxed);
        if visible {
            self.window_visible_notify.notify_waiters();
            if std::mem::take(&mut self.hidden_refresh_sessions) {
                self.refresh_sessions(cx);
            }
            if std::mem::take(&mut self.hidden_refresh_git) {
                self.refresh_git_status(cx);
            }
            if std::mem::take(&mut self.hidden_refresh_mgmt) {
                self.refresh_management_tabs(cx);
            }
            if std::mem::take(&mut self.hidden_ui_dirty) {
                cx.notify();
            }
        }
    }

    fn current_preferences(&self, window: &Window) -> DesktopPreferences {
        let mut next = self.preferences.clone();
        next.dark = self.is_dark;
        next.ui_scale_pct = self.ui_scale_pct;
        next.ui_text_smoothing = self.ui_text_smoothing;
        next.sidebar_visible = self.sidebar_visible;
        next.inspector_visible = self.inspector_visible;
        next.auto_check_updates = self.auto_check_updates;
        next.auto_download_updates = self.auto_download_updates;
        next.skipped_update_version = self.skipped_update_version.clone();
        next.sidebar_group_by = self.sidebar_group_by;
        next.sidebar_project_sort = self.sidebar_project_sort;
        next.sidebar_show_pinned_section = self.sidebar_show_pinned_section;
        next.sidebar_float_active_tasks = self.sidebar_float_active_tasks;
        next.sidebar_hide_empty_projects = self.sidebar_hide_empty_projects;
        next.sidebar_collapsed_projects = self.collapsed_projects.clone();
        next.sidebar_collapsed_sections = self.collapsed_sections.clone();
        next.sidebar_pinned_projects = self.pinned_projects.clone();
        next.capture_bounds(window.window_bounds());
        next
    }

    pub fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        if self.confirm_discard(|this, window, cx| this.request_quit(window, cx), cx) {
            return;
        }
        self.save_window_preferences(window, false);
        cx.quit();
    }

    pub fn confirm_close(&self, cx: &mut Context<Self>) -> bool {
        self.confirm_discard(|this, window, cx| this.request_quit(window, cx), cx)
    }

    pub fn save_window_preferences(&mut self, window: &Window, show_tray_hint: bool) -> bool {
        let mut next = self.current_preferences(window);
        let show_hint = show_tray_hint && !next.tray_hint_shown;
        next.tray_hint_shown |= show_hint;
        self.preferences = next;
        self.preferences_save = None;
        if let Err(error) = self.preferences.save(&self.preferences_path) {
            tracing::warn!(%error, "saving desktop UI preferences failed");
        }
        show_hint
    }

    /// Releases decoded image caches and raw URI bytes when the window is hidden or dismissed to
    /// the system tray/menu bar so background memory stays minimal.
    pub fn release_background_caches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_pending_viewer_open();
        self.image_viewer = None;
        self.image_viewer_focus_pending = false;
        self.viewer_image_cache
            .update(cx, |cache, cx| cache.clear(window, cx));
        self.subagent_image_cache
            .update(cx, |cache, cx| cache.clear(window, cx));
        self.session_image_cache
            .update(cx, |cache, cx| cache.clear(window, cx));
        self.image_raw_bytes.clear();
        self.subagent_image_cache_scope = None;
        cx.notify();
    }

    /// Captures lightweight session & draft state before destroying the window on close-to-tray.
    pub fn capture_reopen_state(&self, cx: &App) -> WindowReopenState {
        WindowReopenState {
            session_id: self.current_vm.session_id.clone(),
            selected_project: self.selected_project.clone(),
            composer_key: self.current_composer_key(),
            composer_text: self.composer_input.read(cx).value().to_string(),
            pending_attachments: self.pending_attachments.clone(),
            drafts: self.drafts.clone(),
        }
    }

    /// Restores session & draft state when reopening the window from the tray/menu bar/Dock.
    pub fn restore_reopen_state(
        &mut self,
        state: WindowReopenState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_project = state.selected_project;
        self.drafts = state.drafts;
        self.composer_session = state.composer_key;
        self.pending_attachments = state.pending_attachments;
        if !state.composer_text.is_empty() {
            self.composer_input
                .update(cx, |s, cx| s.set_value(state.composer_text, window, cx));
        }
        if !state.session_id.is_empty() {
            self.reload_session(state.session_id, None, cx);
        }
    }

    fn set_banner(&mut self, msg: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        if is_error {
            self.toast = None;
            self.toast_timer = None;
            self.banner_message = Some(msg.into());
        } else {
            self.toast = Some(msg.into());
            self.toast_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(3500))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.toast = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    fn queue_action_banner(&mut self, message: String, action: BannerAction) {
        if let Some((existing, _)) = self
            .action_banners
            .iter_mut()
            .find(|(_, pending)| pending == &action)
        {
            *existing = message;
        } else {
            self.action_banners.push((message, action));
        }
    }

    fn open_banner_action(
        &mut self,
        action: BannerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.action_banners
            .retain(|(_, pending)| pending != &action);
        match action {
            BannerAction::ApproveFeishu(code) => {
                self.open_settings_tab(SettingsTab::Feishu, cx);
                self.settings_inputs
                    .feishu_pairing_code
                    .update(cx, |s, cx| s.set_value(code, window, cx));
            }
            BannerAction::Reply(session) => self.load_session(session, cx),
            BannerAction::Unarchive(session) => {
                self.update_navigation(session, json!({"archived": false}), cx)
            }
        }
        cx.notify();
    }

    fn copy_with_feedback(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_seq = self.copied_seq.wrapping_add(1);
        let seq = self.copied_seq;
        cx.global_mut::<CopyFeedback>().copied_key = Some(key);
        cx.notify();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let _ = rt
                .spawn(async { tokio::time::sleep(Duration::from_millis(1800)).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.copied_seq == seq {
                    cx.global_mut::<CopyFeedback>().copied_key = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn thumbnail_cache(&self, source: ImageGallerySource) -> &Entity<TukaImageCache> {
        match source {
            ImageGallerySource::Session => &self.session_image_cache,
            ImageGallerySource::Subagent => &self.subagent_image_cache,
        }
    }

    fn prewarm_preview_image(
        &mut self,
        source: gpui::ImageSource,
        gallery_source: ImageGallerySource,
        cx: &mut Context<Self>,
    ) {
        if self.image_viewer.is_some() {
            return;
        }
        let gpui::ImageSource::Resource(resource) = source else {
            return;
        };
        if self
            .thumbnail_cache(gallery_source)
            .read(cx)
            .peek_full_res(&resource)
            .is_some()
        {
            return;
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(1200);
        self.viewer_prewarm_until = Some(deadline);
        self.viewer_image_cache
            .update(cx, |cache, cx| cache.prewarm_single(&resource, cx));
        // If the user cancels the click (drags off thumbnail without opening the lightbox),
        // release the prewarmed full-resolution image promptly after the grace window expires.
        self.viewer_prewarm_cleanup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1300))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.image_viewer.is_none()
                    && this
                        .viewer_prewarm_until
                        .is_some_and(|until| std::time::Instant::now() >= until)
                {
                    this.viewer_prewarm_until = None;
                    this.viewer_image_cache
                        .update(cx, |cache, cx| cache.clear_deferred(cx));
                }
            });
        }));
    }

    fn cancel_pending_viewer_open(&mut self) {
        self.pending_viewer_open = None;
        self.pending_viewer_open_seq = self.pending_viewer_open_seq.wrapping_add(1);
    }

    fn present_image_viewer(&mut self, state: ImageViewerState, cx: &mut Context<Self>) {
        self.viewer_prewarm_until = None;
        self.viewer_prewarm_cleanup = None;
        self.image_viewer = Some(state);
        self.image_feedback = None;
        self.image_viewer_focus_pending = true;
        cx.notify();
    }

    fn open_image_viewer(
        &mut self,
        items: Vec<ImagePreviewItem>,
        index: usize,
        gallery_source: ImageGallerySource,
        cx: &mut Context<Self>,
    ) {
        const LIGHTBOX_WAIT_BEFORE_OPEN_MS: u64 = 120;

        let Some(state) = ImageViewerState::open(items, index) else {
            return;
        };
        let state = state.with_gallery_source(gallery_source);
        self.cancel_pending_viewer_open();

        // Open immediately if a lightbox is already mounted or the image is already in memory.
        if self.image_viewer.is_some() {
            self.present_image_viewer(state, cx);
            return;
        }
        let Some(gpui::ImageSource::Resource(resource)) = state.current().map(|c| &c.source) else {
            self.present_image_viewer(state, cx);
            return;
        };

        if self
            .thumbnail_cache(gallery_source)
            .read(cx)
            .peek_full_res(resource)
            .is_some()
        {
            self.present_image_viewer(state, cx);
            return;
        }

        // Ensure full-res decode is in flight (reusing any MouseDown prewarm) and subscribe to
        // its completion. If already decoded, present immediately with zero delay.
        let wait_rx = self.viewer_image_cache.update(cx, |cache, cx| {
            cache.prewarm_single_and_subscribe(resource, cx)
        });
        let Some(rx) = wait_rx else {
            self.present_image_viewer(state, cx);
            return;
        };

        // Wait-before-Open: hold on the conversation view for up to ~120ms so large local/4K
        // images finish decoding before the dark backdrop appears; if still loading at the cap,
        // open the lightbox anyway so slow remote images stay responsive with a Spinner.
        self.viewer_prewarm_until = None;
        self.viewer_prewarm_cleanup = None;
        let seq = self.pending_viewer_open_seq;
        let expected_epoch = self.view_epoch;
        let expected_session_id = self.current_vm.session_id.clone();
        self.pending_viewer_open = Some(cx.spawn(async move |this, cx| {
            let timer = std::pin::pin!(
                cx.background_executor()
                    .timer(Duration::from_millis(LIGHTBOX_WAIT_BEFORE_OPEN_MS))
            );
            let superseded = matches!(
                futures_util::future::select(rx, timer).await,
                futures_util::future::Either::Left((Err(_), _))
            );
            let _ = this.update(cx, |this, cx| {
                if this.pending_viewer_open_seq != seq {
                    return;
                }
                this.pending_viewer_open = None;
                if superseded
                    || this.view_epoch != expected_epoch
                    || this.current_vm.session_id != expected_session_id
                {
                    return;
                }
                this.present_image_viewer(state, cx);
            });
        }));
    }

    fn open_conversation_image(
        &mut self,
        clicked_key: String,
        fallback: ImagePreviewItem,
        cx: &mut Context<Self>,
    ) {
        let workspace_root = self
            .current_vm
            .workspace_roots
            .first()
            .or_else(|| self.workspace_context.roots.first())
            .map(String::as_str)
            .unwrap_or("");
        let items = collect_conversation_images(
            &self.current_vm,
            workspace_root,
            &self.api,
            &self.expanded_thinking,
        );
        if let Some(idx) = items.iter().position(|it| it.key == clicked_key) {
            self.open_image_viewer(items, idx, ImageGallerySource::Session, cx);
        } else {
            self.open_image_viewer(vec![fallback], 0, ImageGallerySource::Session, cx);
        }
    }

    fn open_gallery_image(
        &mut self,
        items: Vec<ImagePreviewItem>,
        clicked_key: String,
        fallback: ImagePreviewItem,
        gallery_source: ImageGallerySource,
        cx: &mut Context<Self>,
    ) {
        if let Some(idx) = items.iter().position(|it| it.key == clicked_key) {
            self.open_image_viewer(items, idx, gallery_source, cx);
        } else {
            self.open_image_viewer(vec![fallback], 0, gallery_source, cx);
        }
    }

    fn close_image_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_pending_viewer_open();
        if self.image_viewer.take().is_some() {
            self.image_viewer_focus_pending = false;
            self.viewer_prewarm_until = None;
            self.viewer_prewarm_cleanup = None;
            self.viewer_image_cache
                .update(cx, |cache, cx| cache.clear(window, cx));
            self.image_viewer_return_focus
                .take()
                .unwrap_or_else(|| self.focus_handle.clone())
                .focus(window, cx);
            cx.notify();
        }
    }

    fn sync_image_caches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let viewer_resource = self
            .image_viewer
            .as_ref()
            .and_then(ImageViewerState::current_resource);
        let viewer_gallery = self
            .image_viewer
            .as_ref()
            .map(|viewer| viewer.gallery_source);
        for gallery in [ImageGallerySource::Session, ImageGallerySource::Subagent] {
            let resource = viewer_resource
                .as_ref()
                .filter(|_| viewer_gallery == Some(gallery));
            self.thumbnail_cache(gallery).update(cx, |cache, cx| {
                cache.pin_full_res(resource);
                cache.begin_frame(window, cx);
            });
        }
        self.viewer_image_cache
            .update(cx, |cache, cx| cache.begin_frame(window, cx));

        let current_sid = self.current_vm.session_id.as_str();
        if self.session_image_cache_scope != current_sid {
            let promoted_draft_to_running = self.session_image_cache_scope.is_empty()
                && !current_sid.is_empty()
                && self.current_vm.running;
            if !promoted_draft_to_running {
                self.session_image_cache.update(cx, |cache, cx| {
                    cache.trim_to_budget(SESSION_WARM_THUMBNAIL_BUDGET_BYTES, window, cx)
                });
                self.image_raw_bytes.clear();
            }
            self.session_image_cache_scope = current_sid.to_owned();
        }

        let viewer_uses_subagent = self
            .image_viewer
            .as_ref()
            .is_some_and(|v| v.gallery_source == ImageGallerySource::Subagent);
        let subagent_scope = if self.inspector_visible {
            self.selected_agent
                .as_ref()
                .filter(|(sid, _, _)| sid == &self.current_vm.session_id)
                .cloned()
        } else {
            None
        };
        if !viewer_uses_subagent && self.subagent_image_cache_scope != subagent_scope {
            self.subagent_image_cache
                .update(cx, |cache, cx| cache.clear(window, cx));
            self.subagent_image_cache_scope = subagent_scope;
        }

        if let Some(viewer) = &mut self.image_viewer {
            let gallery_source = viewer.gallery_source;
            let (current_ready, neighbors, keep, hold_thumb_resource) = {
                let thumb_cache = match gallery_source {
                    ImageGallerySource::Session => self.session_image_cache.read(cx),
                    ImageGallerySource::Subagent => self.subagent_image_cache.read(cx),
                };
                let current_ready = viewer_resource.as_ref().is_none_or(|res| {
                    thumb_cache.peek_full_res(res).is_some()
                        || matches!(
                            self.viewer_image_cache.read(cx).peek_result(res),
                            Some(Ok(_))
                        )
                });
                if current_ready && let Some(cur) = viewer.current() {
                    viewer.last_displayed_source = Some(cur.source.clone());
                }
                let neighbors: Vec<_> = viewer
                    .prefetch_neighbors()
                    .into_iter()
                    .filter(|res| thumb_cache.peek_full_res(res).is_none())
                    .collect();
                let keep: Vec<_> = viewer
                    .retained_resources(current_ready)
                    .into_iter()
                    .filter(|res| thumb_cache.peek_full_res(res).is_none())
                    .collect();
                let hold_thumb_resource = if !current_ready {
                    match &viewer.last_displayed_source {
                        Some(gpui::ImageSource::Resource(res))
                            if thumb_cache.peek_full_res(res).is_some() =>
                        {
                            Some(res.clone())
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                (current_ready, neighbors, keep, hold_thumb_resource)
            };
            if let Some(hold_res) = hold_thumb_resource {
                self.thumbnail_cache(gallery_source)
                    .update(cx, |cache, _| cache.touch(&hold_res));
            }
            self.viewer_image_cache.update(cx, |cache, cx| {
                cache.retain_only(&keep, window, cx);
                if current_ready {
                    for neighbor in &neighbors {
                        cache.prefetch(neighbor, window, cx);
                    }
                }
            });
        } else {
            let prewarm_active = self.pending_viewer_open.is_some()
                || self
                    .viewer_prewarm_until
                    .is_some_and(|until| std::time::Instant::now() < until);
            if !prewarm_active {
                self.viewer_prewarm_until = None;
                if !self.viewer_image_cache.read(cx).is_empty() {
                    self.viewer_image_cache
                        .update(cx, |cache, cx| cache.clear(window, cx));
                }
            }
        }
    }

    fn transfer_preview_image(
        &mut self,
        item: ImagePreviewItem,
        save: bool,
        cx: &mut Context<Self>,
    ) {
        let title = item.title;
        let source = match item.source {
            gpui::ImageSource::Image(image) => Ok(image),
            gpui::ImageSource::Resource(
                resource @ (gpui::Resource::Path(_) | gpui::Resource::Uri(_)),
            ) => Err(resource),
            _ => {
                self.image_feedback = Some("图片源暂不可导出".into());
                cx.notify();
                return;
            }
        };
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let image = match source {
                        Ok(image) => image,
                        Err(gpui::Resource::Uri(uri)) => {
                            api.download_preview_image(uri.as_ref()).await?
                        }
                        Err(gpui::Resource::Path(path)) => {
                            let image = tokio::task::spawn_blocking(move || {
                                anyhow::ensure!(
                                    std::fs::metadata(&path)?.len() <= MAX_MEDIA_BYTES as u64,
                                    "图片超过 50 MiB"
                                );
                                let format = match path
                                    .extension()
                                    .and_then(|ext| ext.to_str())
                                    .unwrap_or("")
                                    .to_ascii_lowercase()
                                    .as_str()
                                {
                                    "png" => gpui::ImageFormat::Png,
                                    "jpeg" | "jpg" => gpui::ImageFormat::Jpeg,
                                    "gif" => gpui::ImageFormat::Gif,
                                    "webp" => gpui::ImageFormat::Webp,
                                    "bmp" => gpui::ImageFormat::Bmp,
                                    "tif" | "tiff" => gpui::ImageFormat::Tiff,
                                    _ => anyhow::bail!("不支持此图片格式"),
                                };
                                Ok::<_, anyhow::Error>(gpui::Image::from_bytes(
                                    format,
                                    std::fs::read(path)?,
                                ))
                            })
                            .await??;
                            std::sync::Arc::new(image)
                        }
                        _ => anyhow::bail!("图片源暂不可导出"),
                    };
                    if save {
                        tokio::task::spawn_blocking(move || {
                            let Some((_, extension)) =
                                crate::ui::clipboard_image::supported_clipboard_image_spec(
                                    image.format,
                                )
                            else {
                                anyhow::bail!("不支持此图片格式");
                            };
                            let title = Path::new(&title)
                                .file_stem()
                                .and_then(|part| part.to_str())
                                .filter(|part| !part.is_empty())
                                .unwrap_or("tuka-image");
                            if let Some(path) = rfd::FileDialog::new()
                                .set_title("另存图片")
                                .set_file_name(format!("{title}.{extension}"))
                                .add_filter("图片", &[extension])
                                .save_file()
                            {
                                std::fs::write(path, &image.bytes)?;
                                return Ok(Some((None, "图片已保存")));
                            }
                            Ok(None)
                        })
                        .await?
                    } else {
                        Ok(Some((Some(image), "图片已复制")))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(Some((image, message)))) => {
                    if let Some(image) = image {
                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                    }
                    this.set_banner(message, false, cx);
                    this.image_feedback = Some(message.into());
                    cx.notify();
                }
                Ok(Ok(None)) => {}
                Ok(Err(err)) => {
                    this.image_feedback = Some(format!("图片操作失败：{err}"));
                    cx.notify();
                }
                Err(_) => {
                    this.image_feedback = Some("图片操作未完成".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_external_image_target(&self, target: String, cx: &mut App) {
        if let Ok(url) = reqwest::Url::parse(&target)
            && matches!(url.scheme(), "http" | "https")
        {
            if !url
                .query_pairs()
                .any(|(key, _)| key.eq_ignore_ascii_case("token"))
            {
                cx.open_url(url.as_str());
            }
        } else {
            self.open_in_finder(target);
        }
    }

    fn bootstrap_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_projects(cx);
        self.refresh_workspace(cx);
        self.refresh_models(cx);
        self.refresh_sessions(cx);
        self.refresh_pending_questions(cx);
        self.refresh_settings_and_feishu(window, cx);
    }

    fn refresh_pending_questions(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.list_pending_questions().await })
                .await;
            if let Ok(Ok(questions)) = res {
                let _ = this.update(cx, |this, cx| {
                    this.pending_questions.clear();
                    let mut live_req_ids = HashSet::new();
                    for q in questions {
                        live_req_ids.insert(q.request_id.clone());
                        let session_id = q.session_id.clone();
                        this.pending_questions.insert(session_id.clone(), q);
                        this.ensure_active_session_metadata(session_id, cx);
                    }
                    let active_ids: HashSet<_> = this
                        .running_sessions
                        .iter()
                        .chain(this.pending_questions.keys())
                        .cloned()
                        .collect();
                    this.active_session_cache
                        .retain(|id, _| active_ids.contains(id));
                    this.active_meta_inflight
                        .retain(|id| active_ids.contains(id));
                    this.archived_active_sessions
                        .retain(|id| active_ids.contains(id));
                    this.question_drafts
                        .retain(|req_id, _| live_req_ids.contains(req_id));
                    this.refresh_sessions_if_visible(cx);
                });
            }
        })
        .detach();
    }

    fn apply_synced_default_model(&mut self, next_raw: &str) {
        let next = next_raw.trim().to_ascii_lowercase();
        if next.is_empty() {
            return;
        }
        if !self.models.is_empty() && !self.models.contains(&next) {
            return;
        }
        let prev_default = self.default_model.clone();
        self.default_model = next.clone();
        self.settings.default_model = next.clone();
        if self.default_model_draft.as_deref() == Some(next.as_str()) {
            self.default_model_draft = None;
        }
        if self.current_vm.session_id.is_empty()
            && !self.current_vm.running
            && self.selected_model != next
            && (self.selected_model.is_empty()
                || (!self.models.is_empty() && !self.models.contains(&self.selected_model))
                || (self.selected_model == prev_default && !self.chat_models.dirty))
        {
            self.chat_models.restore(None);
            self.selected_model = next;
        }
    }

    fn refresh_models(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        let window_id = self.window_handle.window_id();
        let opened_at = self.opened_at;
        let queued_at = Instant::now();
        self.models_loading = true;
        self.models_error = None;
        cx.notify();
        let fetch_task = rt.spawn(async move {
            let request_at = Instant::now();
            let result = api.list_models().await;
            (result, request_at, Instant::now())
        });
        cx.spawn(async move |this, cx| {
            let response = fetch_task.await;
            let (result, request_times) = match response {
                Ok((result, start, end)) => (Ok(result), Some((start, end))),
                Err(err) => (Err(err), None),
            };
            let ok = matches!(&result, Ok(Ok(_)));
            let apply_at = Instant::now();
            let applied = this.update(cx, |this, cx| {
                this.models_loading = false;
                match result {
                    Ok(Ok(resp)) => {
                        this.chat_models.defaults = resp
                            .models
                            .iter()
                            .filter_map(|model| Some((model.name.clone(), model.chat_model.clone()?)))
                            .collect();
                        this.sync_chat_catalogs(cx);
                        this.models = resp.models.into_iter().map(|model| model.name).collect();
                        let next_default = if this.models.contains(&resp.default_model) {
                            resp.default_model
                        } else {
                            this.models.first().cloned().unwrap_or_default()
                        };
                        if next_default.is_empty() {
                            this.default_model.clear();
                            if this.current_vm.session_id.is_empty() {
                                this.selected_model.clear();
                                this.chat_models.restore(None);
                            }
                        } else {
                            this.apply_synced_default_model(&next_default);
                        }
                    }
                    Ok(Err(err)) => {
                        this.models_error = Some(err.to_string());
                        this.set_banner(format!("模型列表加载失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.models_error = Some(err.to_string());
                        this.set_banner(format!("模型列表加载失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
            let done_at = Instant::now();
            rt.spawn_blocking(move || {
                tracing::info!(
                    target: "tuka::bootstrap",
                    operation = "models",
                    ?window_id,
                    ok,
                    applied = applied.is_ok(),
                    window_age_ms = (done_at - opened_at).as_millis(),
                    total_ms = (done_at - queued_at).as_millis(),
                    request_queue_ms = ?request_times.map(|(start, _)| (start - queued_at).as_millis()),
                    request_ms = ?request_times.map(|(start, end)| (end - start).as_millis()),
                    gpui_queue_ms = ?request_times.map(|(_, end)| (apply_at - end).as_millis()),
                    gpui_update_ms = (done_at - apply_at).as_millis(),
                    "desktop_bootstrap"
                );
            });
        })
        .detach();
    }

    fn apply_session_title_locally(&mut self, session_id: &str, title: &str) {
        if session_id.is_empty() || title.is_empty() {
            return;
        }
        for list in self.task_lists.values_mut() {
            for item in &mut list.page.sessions {
                if item.id == session_id {
                    item.title = title.to_string();
                }
            }
        }
        if let Some(item) = self.active_session_cache.get_mut(session_id) {
            item.title = title.to_string();
        }
    }

    fn refresh_sessions(&mut self, cx: &mut Context<Self>) {
        let active_ids: HashSet<_> = self
            .running_sessions
            .iter()
            .chain(self.pending_questions.keys())
            .cloned()
            .collect();
        self.active_session_cache
            .retain(|id, _| active_ids.contains(id));
        self.active_meta_inflight
            .retain(|id| active_ids.contains(id));
        self.archived_active_sessions
            .retain(|id| active_ids.contains(id));
        for id in active_ids {
            self.ensure_active_session_metadata(id, cx);
        }
        let query = self.search_input.read(cx).value().trim().to_owned();
        if !query.is_empty() {
            self.refresh_task_list(TaskListScope::Search, query, cx);
            return;
        }
        if self.sidebar_show_pinned_section
            && matches!(self.task_filter, TaskFilter::Active | TaskFilter::Unread)
        {
            self.refresh_task_list(TaskListScope::Pinned, String::new(), cx);
        }
        if self.sidebar_group_by == SidebarGroupBy::Project {
            let projects: Vec<_> = std::iter::once(String::new())
                .chain(self.projects.iter().map(|project| project.id.clone()))
                .collect();
            for id in projects {
                self.refresh_task_list(TaskListScope::Project(id), String::new(), cx);
            }
        } else {
            self.refresh_task_list(TaskListScope::Global, String::new(), cx);
            }
        }

    fn ensure_active_session_metadata(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.active_session_cache.contains_key(&session_id)
            || self.active_meta_inflight.contains(&session_id)
            || self.archived_active_sessions.contains(&session_id)
            || self
                .task_lists
                .values()
                .any(|list| list.page.sessions.iter().any(|item| item.id == session_id))
        {
            return;
        }
        self.active_meta_inflight.insert(session_id.clone());
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let request_id = session_id.clone();
            let result = rt
                .spawn(async move { api.get_session(&request_id, None).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.active_meta_inflight.remove(&session_id);
                if let Ok(Ok(detail)) = result
                    && (this.running_sessions.contains(&session_id)
                        || this.pending_questions.contains_key(&session_id))
                {
                    let session = detail.session;
                    this.active_session_cache.insert(
                        session_id.clone(),
                        SessionListItem {
                            project_id: session.project_id,
                            id: session.id,
                            title: session.title,
                            source: session.source,
                            model: session.model,
                            updated_at: session.updated_at,
                            unread: false,
                            pinned: false,
                            archived: false,
                        },
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_session_locally(&mut self, session_id: &str, cx: &mut Context<Self>) {
        prune_session_from_task_lists(&mut self.task_lists, session_id);
        self.running_sessions.remove(session_id);
        self.active_session_cache.remove(session_id);
        self.active_meta_inflight.remove(session_id);
        self.archived_active_sessions.remove(session_id);
        self.cancelling_sessions.remove(session_id);
        self.pending_steers.remove(session_id);
        self.message_queue.clear_session(session_id);
        if let Some(old) = self.pending_questions.remove(session_id) {
            self.question_drafts.remove(&old.request_id);
        }
        self.run_notices.remove(session_id);
        self.chat_models.rejected.remove(session_id);
        self.chat_models.switch_back.remove(session_id);
        self.drafts.remove(session_id);
        self.action_banners.retain(
            |(_, action)| {
                !matches!(action, BannerAction::Reply(session) | BannerAction::Unarchive(session) if session == session_id)
            },
        );
        self.agent_steps.retain(|(sid, _, _), _| sid != session_id);
        self.agent_status.retain(|(sid, _, _), _| sid != session_id);
        self.agent_usage.retain(|(sid, _, _), _| sid != session_id);
        self.agent_compaction
            .retain(|(sid, _, _), _| sid != session_id);
        if self
            .selected_agent
            .as_ref()
            .is_some_and(|(sid, _, _)| sid == session_id)
        {
            self.selected_agent = None;
        }
        let fallback_project = self.selected_project.clone();
        prune_nav_history_for_session(
            &mut self.nav_history,
            &mut self.nav_index,
            session_id,
            &fallback_project,
        );

        let affects_current = self.current_vm.session_id == session_id
            || self.loading_session_id.as_deref() == Some(session_id);
        if affects_current {
            if self.active_page == ActivePage::Chat {
                self.start_new_chat(cx);
                return;
            }
            self.view_epoch += 1;
            self.session_loading = false;
            self.loading_session_id = None;
            self.work = Default::default();
            self.current_vm = SessionViewModel::default();
            self.chat_models.restore(None);
            self.pending_read = None;
        }
        cx.notify();
    }

    fn refresh_task_list(&mut self, scope: TaskListScope, query: String, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        let filter = self.task_filter;
        let project = match &scope {
            TaskListScope::Project(id) => Some(id.clone()),
            _ => None,
        };
        let pinned = match &scope {
            TaskListScope::Pinned => Some(true),
            TaskListScope::Search => None,
            TaskListScope::Global | TaskListScope::Project(_) => {
                main_list_pinned_filter(filter, self.sidebar_show_pinned_section)
            }
        };
        let limit_override = match &scope {
            TaskListScope::Global => match self.sidebar_group_by {
                SidebarGroupBy::Time | SidebarGroupBy::Status => Some(GROUPED_GLOBAL_PREVIEW_LIMIT),
                SidebarGroupBy::Flat => Some(FLAT_TASK_PREVIEW_LIMIT),
                SidebarGroupBy::Project => None,
            },
            _ => None,
        };
        let list = self.task_lists.entry(scope.clone()).or_default();
        let log_initial_load = query.is_empty()
            && (scope == TaskListScope::Global
                || matches!(&scope, TaskListScope::Project(id) if id.is_empty()))
            && !list.initial_load_logged;
        let window_id = self.window_handle.window_id();
        let opened_at = self.opened_at;
        let queued_at = Instant::now();
        let expanded = list.show_all || scope == TaskListScope::Pinned;
        list.generation = list.generation.wrapping_add(1);
        let generation = list.generation;
        let immediate_fetch = query.is_empty().then(|| {
            let api = api.clone();
            let request_project = project.clone();
            rt.spawn(async move {
                let request_at = Instant::now();
                let result = api
                    .list_sessions(SessionListQuery {
                        project: request_project.as_deref(),
                        unread: filter == TaskFilter::Unread,
                        archived: filter == TaskFilter::Archived,
                        pinned,
                        expanded,
                        limit_override,
                        ..Default::default()
                    })
                    .await;
                (result, request_at, Instant::now())
            })
        });
        list.loading = Some(cx.spawn(async move |this, cx| {
            let response = if let Some(fetch_task) = immediate_fetch {
                fetch_task.await
            } else {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let request_project = project.clone();
                rt.spawn(async move {
                    let request_at = Instant::now();
                    let result = api
                        .list_sessions(SessionListQuery {
                            query: &query,
                            project: request_project.as_deref(),
                            unread: filter == TaskFilter::Unread,
                            archived: filter == TaskFilter::Archived,
                            pinned,
                            expanded,
                            limit_override,
                        })
                        .await;
                    (result, request_at, Instant::now())
                })
                .await
            };
            let (res, request_times) = match response {
                Ok((result, start, end)) => (Ok(result), Some((start, end))),
                Err(err) => (Err(err), None),
            };
            let ok = matches!(&res, Ok(Ok(_)));
            let apply_at = Instant::now();
            let applied = this.update(cx, |this, cx| {
                let deleting = this.deleting_sessions.clone();
                let Some(list) = this.task_lists.get_mut(&scope) else {
                    return false;
                };
                if list.generation != generation {
                    return false;
                }
                list.loading = None;
                list.initial_load_logged |= log_initial_load;
                match res {
                    Ok(Ok(mut page)) => {
                        if !deleting.is_empty() {
                            page.sessions.retain(|item| !deleting.contains(&item.id));
                        }
                        list.page = page;
                    }
                    Ok(Err(err)) => this.set_banner(format!("加载任务列表失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("加载任务列表失败：{err}"), true, cx),
                }
                cx.notify();
                true
            });
            if log_initial_load && matches!(applied, Ok(true)) {
                let done_at = Instant::now();
                rt.spawn_blocking(move || {
                    tracing::info!(
                        target: "tuka::bootstrap",
                        operation = "session_list",
                        ?window_id,
                        generation,
                        ok,
                        window_age_ms = (done_at - opened_at).as_millis(),
                        total_ms = (done_at - queued_at).as_millis(),
                        request_queue_ms = ?request_times.map(|(start, _)| (start - queued_at).as_millis()),
                        request_ms = ?request_times.map(|(start, end)| (end - start).as_millis()),
                        gpui_queue_ms = ?request_times.map(|(_, end)| (apply_at - end).as_millis()),
                        gpui_update_ms = (done_at - apply_at).as_millis(),
                        "desktop_bootstrap"
                    );
                });
            }
        }));
        cx.notify();
    }

    fn set_task_filter(&mut self, filter: TaskFilter, cx: &mut Context<Self>) {
        if self.task_filter != filter {
            self.task_filter = filter;
            self.task_lists.clear();
        }
        self.refresh_sessions(cx);
    }

    fn toggle_task_list(&mut self, scope: TaskListScope, cx: &mut Context<Self>) {
        let Some(list) = self.task_lists.get_mut(&scope) else {
            return;
        };
        list.show_all = !list.show_all;
        if list.show_all && (list.loading.is_some() || !list.page.next_cursor.is_empty()) {
            let query = if scope == TaskListScope::Search {
                self.search_input.read(cx).value().trim().to_owned()
            } else {
                String::new()
            };
            self.refresh_task_list(scope, query, cx);
        }
        cx.notify();
    }

    fn toggle_project(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.collapsed_projects.remove(id) {
            self.collapsed_projects.insert(id.to_owned());
        }
        cx.notify();
    }

    fn update_navigation(&mut self, id: String, patch: serde_json::Value, cx: &mut Context<Self>) {
        let archived_change = patch.get("archived").and_then(|value| value.as_bool());
        let was_suppressed = self.archived_active_sessions.contains(&id);
        match archived_change {
            Some(true)
                if self.running_sessions.contains(&id)
                    || self.pending_questions.contains_key(&id) =>
            {
                self.archived_active_sessions.insert(id.clone());
            }
            Some(false) => {
                self.archived_active_sessions.remove(&id);
            }
            _ => {}
        }
        cx.notify();
        let api = self.api.clone();
        let rt = self.rt.clone();
        let request_id = id.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.update_navigation(&request_id, patch).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(())) => this.refresh_sessions(cx),
                    Ok(Err(err)) => {
                        if was_suppressed {
                            this.archived_active_sessions.insert(id.clone());
                        } else {
                            this.archived_active_sessions.remove(&id);
                        }
                        if archived_change == Some(true) {
                            this.action_banners.retain(
                                |(_, action)| {
                                    !matches!(action, BannerAction::Unarchive(session) if session == &id)
                                },
                            );
                        }
                        this.set_banner(format!("更新任务状态失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        if was_suppressed {
                            this.archived_active_sessions.insert(id.clone());
                        } else {
                            this.archived_active_sessions.remove(&id);
                        }
                        if archived_change == Some(true) {
                            this.action_banners.retain(
                                |(_, action)| {
                                    !matches!(action, BannerAction::Unarchive(session) if session == &id)
                                },
                            );
                        }
                        this.set_banner(format!("更新任务状态失败：{err}"), true, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn set_session_unread(&mut self, id: String, unread: bool, cx: &mut Context<Self>) {
        if unread && self.current_vm.session_id == id {
            self.pending_read = None;
        }
        self.update_navigation(id, json!({"unread": unread}), cx);
    }

    fn request_toggle_archive(
        &mut self,
        id: String,
        title: String,
        archived: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if archived {
            self.action_banners.retain(
                |(_, action)| !matches!(action, BannerAction::Unarchive(session) if session == &id),
            );
            self.update_navigation(id, json!({"archived": false}), cx);
            return;
        }
        if !self.running_sessions.contains(&id) && !self.pending_questions.contains_key(&id) {
            self.update_navigation(id.clone(), json!({"archived": true}), cx);
            self.queue_action_banner(
                format!(
                    "已归档「{}」",
                    if title.is_empty() {
                        "新对话"
                    } else {
                        &title
                    }
                ),
                BannerAction::Unarchive(id),
            );
            cx.notify();
            return;
        }

        cx.notify();
        let entity = cx.entity().downgrade();
        let archived_title = if title.is_empty() {
            "新对话".to_string()
        } else {
            title
        };
        window.defer(cx, move |window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            window.open_alert_dialog(cx, move |alert, _, _| {
                let entity = entity.clone();
                let id = id.clone();
                let archived_title = archived_title.clone();
                alert
                    .title("归档进行中的任务？")
                    .description(
                        "该任务仍在运行或等待回复，归档后将从活跃列表隐藏，可随时在「已归档」筛选中恢复。",
                    )
                    .confirm()
                    .ok_text("归档")
                    .cancel_text("取消")
                    .on_ok(move |_, _, cx| {
                        let id = id.clone();
                        let archived_title = archived_title.clone();
                        let _ = entity.update(cx, |this, cx| {
                            this.update_navigation(id.clone(), json!({"archived": true}), cx);
                            this.queue_action_banner(
                                format!("已归档「{archived_title}」"),
                                BannerAction::Unarchive(id),
                            );
                            cx.notify();
                        });
                        true
                    })
            });
        });
    }

    fn refresh_settings_and_feishu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let s = api.get_settings().await?;
                    let f_stat = api.get_feishu_status().await.unwrap_or_default();
                    let f_bind = api.get_feishu_bind().await.unwrap_or_default();
                    let r_stat = api.get_remote_status().await.unwrap_or_default();
                    Ok::<_, anyhow::Error>((s, f_stat, f_bind, r_stat))
                })
                .await;
            if let Ok(Ok((settings, f_stat, f_bind, r_stat))) = res {
                let _ = this.update_in(cx, |this, window, cx| {
                    let clean_sources: Vec<_> = MODEL_SOURCES
                        .into_iter()
                        .filter(|source| {
                            !this.settings_inputs.provider_dirty(
                                source,
                                &this.settings,
                                &this.keys_to_clear,
                                cx,
                            )
                        })
                        .collect();
                    this.settings_inputs.hydrate_model_sources(
                        &settings,
                        &clean_sources,
                        window,
                        cx,
                    );
                    if !this.settings_inputs.context_dirty(&this.settings, cx) {
                        this.settings_inputs.hydrate_context(&settings, window, cx);
                    }
                    if !this.settings_inputs.feishu_dirty(&this.settings, cx)
                        && this.allow_unbound_dm_draft == this.settings.feishu.allow_unbound_dm
                    {
                        this.settings_inputs.hydrate_feishu(&settings, window, cx);
                        this.allow_unbound_dm_draft = settings.feishu.allow_unbound_dm;
                    }
                    if !this.settings_inputs.remote_dirty(&this.settings, cx)
                        && this.remote_enabled_draft == this.settings.remote_access.enabled
                    {
                        this.settings_inputs.hydrate_remote(&settings, window, cx);
                        this.remote_enabled_draft = settings.remote_access.enabled;
                    }
                    if this
                        .settings_inputs
                        .memory_idle_seconds
                        .read(cx)
                        .value()
                        .trim()
                        == this.settings.memory.idle_seconds.to_string()
                    {
                        this.settings_inputs.hydrate_memory(&settings, window, cx);
                    }
                    let synced_default = settings.default_model.clone();
                    this.settings = settings;
                    this.apply_synced_default_model(&synced_default);
                    if this.active_page == ActivePage::Settings
                        && this.settings_tab == SettingsTab::Models
                    {
                        this.prefill_provider_models(cx);
                    }
                    this.feishu_status = f_stat;
                    this.feishu_bind = f_bind;
                    this.remote_status = r_stat;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn apply_memories_list(
        &mut self,
        memories: Vec<MemoryEntryView>,
        cx: &mut Context<Self>,
    ) -> bool {
        let list_changed = self.memories != memories;
        if list_changed {
            self.memories = memories;
            self.memories_version = self.memories_version.wrapping_add(1);
        }
        let mut refresh_viewing_path: Option<String> = None;
        let mut reset_deleted = false;
        if let Some(active_path) = self.memory_workspace.active_path().map(str::to_string) {
            if let Some(updated) = self.memories.iter().find(|e| e.path == active_path).cloned() {
                if let MemoryDocState::Viewing { revision, .. } = &self.memory_workspace.doc
                    && !updated.revision.is_empty()
                    && updated.revision != *revision
                {
                    refresh_viewing_path = Some(updated.path.clone());
                }
                self.memory_workspace.sync_entry_metadata(&updated);
            } else if !self.memory_workspace.is_editing() {
                reset_deleted = true;
            }
        }
        if reset_deleted {
            self.memory_workspace.doc = MemoryDocState::Empty;
        }
        let mut state_changed = list_changed || reset_deleted;
        if let Some(path) = refresh_viewing_path {
            self.fetch_memory_file(path, false, cx);
            state_changed = true;
        } else if self.active_page == ActivePage::Settings
            && self.settings_tab == SettingsTab::Memory
            && self.settings.memory.enabled
            && matches!(self.memory_workspace.doc, MemoryDocState::Empty)
            && !self.memories.is_empty()
        {
            self.auto_select_first_memory(cx);
            state_changed = true;
        }
        state_changed
    }

    fn refresh_memories(&mut self, cx: &mut Context<Self>) {
        self.memory_list_request = self.memory_list_request.wrapping_add(1);
        let memory_request = self.memory_list_request;
        self.memory_workspace.refreshing = true;
        if self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Memory {
            cx.notify();
        }
        // Dispatch immediately on tokio so the first hop never waits behind ForegroundExecutor.
        let api = self.api.clone();
        let task = self.rt.spawn(async move { api.list_memories().await });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.memory_list_request != memory_request {
                    return;
                }
                let was_refreshing = std::mem::replace(&mut this.memory_workspace.refreshing, false);
                match res {
                    Ok(Ok(memories)) => {
                        let changed = this.apply_memories_list(memories, cx);
                        if changed || was_refreshing {
                            cx.notify();
                        }
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("刷新长期记忆失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("刷新长期记忆失败：{err}"), true, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn refresh_management_tabs(&mut self, cx: &mut Context<Self>) {
        self.memory_list_request = self.memory_list_request.wrapping_add(1);
        let memory_request = self.memory_list_request;
        // Dispatch immediately on tokio and fetch all four endpoints concurrently.
        let api = self.api.clone();
        let task = self.rt.spawn(async move {
            let (schedules, memories, f_bind, f_stat) = tokio::join!(
                api.list_schedules(),
                api.list_memories(),
                api.get_feishu_bind(),
                api.get_feishu_status(),
            );
            (
                schedules.unwrap_or_default(),
                memories.unwrap_or_default(),
                f_bind.unwrap_or_default(),
                f_stat.unwrap_or_default(),
            )
        });
        cx.spawn(async move |this, cx| {
            if let Ok((schedules, memories, f_bind, f_stat)) = task.await {
                let _ = this.update(cx, |this, cx| {
                    let mut changed = false;
                    if this.schedules != schedules {
                        this.schedules = schedules;
                        changed = true;
                    }
                    if this.memory_list_request == memory_request {
                        if this.memory_workspace.refreshing {
                            this.memory_workspace.refreshing = false;
                            changed = true;
                        }
                        if this.apply_memories_list(memories, cx) {
                            changed = true;
                        }
                    }
                    if this.feishu_bind != f_bind {
                        this.feishu_bind = f_bind;
                        changed = true;
                    }
                    if this.feishu_status != f_stat {
                        this.feishu_status = f_stat;
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn start_global_event_listener(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let rt = self.rt.clone();
        let (tx, rx) = async_channel::bounded::<GlobalEvent>(64);

        let control_api = api.clone();
        let control_tx = tx.clone();
        let bridge_visible = self.window_visible_flag.clone();
        let bridge_wake = self.window_visible_notify.clone();
        let bridge_handle = rt.spawn(async move {
            let mut previous = None;
            loop {
                if !bridge_visible.load(Ordering::Relaxed) {
                    let notified = bridge_wake.notified();
                    if !bridge_visible.load(Ordering::Relaxed) {
                        notified.await;
                    }
                    continue;
                }
                let (kind, payload) = match control_api.browser_bridge_connected().await {
                    Ok(v) => ("browser_bridge_status", json!(v)),
                    Err(_) => ("browser_bridge_status_unavailable", serde_json::json!({})),
                };
                if previous.as_ref() != Some(&(kind, payload.clone())) {
                    previous = Some((kind, payload.clone()));
                    let event = GlobalEvent {
                        event_type: kind.to_string(),
                        payload,
                        timestamp: String::new(),
                    };
                    if control_tx.send(event).await.is_err() {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        let events_handle = rt.spawn(async move {
            loop {
                let _ = api.subscribe_global_events(tx.clone()).await;
                if tx
                    .send(GlobalEvent {
                        event_type: "global_disconnected".into(),
                        payload: json!(null),
                        timestamp: String::new(),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
                let sidecar_check = sidecar.clone();
                if let Ok(Ok(Some(new_ep))) =
                    tokio::task::spawn_blocking(move || sidecar_check.ensure_running()).await
                {
                    tracing::warn!(
                        base_url = %new_ep.base_url,
                        "respawned exited tukad sidecar and updated desktop API endpoint"
                    );
                    api.update_endpoint(new_ep);
                } else {
                    api.update_endpoint(sidecar.endpoint());
                }
            }
        });
        self.bg_tokio_tasks.push(bridge_handle);
        self.bg_tokio_tasks.push(events_handle);

        let listener_task = cx.spawn(async move |this, cx| {
            while let Ok(evt) = rx.recv().await {
                if this
                    .update(cx, |this, cx| {
                    let mut changed = false;
                    if !matches!(
                        evt.event_type.as_str(),
                        "browser_bridge_status" | "browser_bridge_status_unavailable" | "global_disconnected"
                    ) && this.global_reconnecting
                    {
                        this.global_reconnecting = false;
                        changed = true;
                    }
                    match evt.event_type.as_str() {
                        "global_disconnected" => {
                            if this.global_reconnecting {
                                return;
                            }
                            this.global_reconnecting = true;
                            changed = true;
                        }
                        "browser_bridge_status" => {
                            let connected = evt.payload.as_bool();
                            if this.browser_bridge_connected == connected
                                && !this.browser_bridge_status_unavailable
                            {
                                return;
                            }
                            this.browser_bridge_connected = connected;
                            this.browser_bridge_status_unavailable = false;
                            changed = true;
                        }
                        "browser_bridge_status_unavailable" => {
                            if this.browser_bridge_status_unavailable {
                                return;
                            }
                            this.browser_bridge_status_unavailable = true;
                            changed = true;
                        }

                        "browser_agent_progress" | "computer_agent_progress" => {
                            let field = |key: &str| {
                                evt.payload.get(key).and_then(serde_json::Value::as_str)
                            };
                            if evt.event_type == "computer_agent_progress"
                                && let Some(action) = field("action")
                            {
                                this.maybe_prompt_macos_permissions_for_text(action, cx);
                            }
                            if let (Some(sid), Some(inv), Some(call), Some(step), Some(action)) = (
                                field("sessionId"),
                                field("invocationId"),
                                field("callId"),
                                evt.payload["step"].as_u64(),
                                field("action"),
                            ) {
                                let screenshot_path = field("screenshotPath")
                                    .or_else(|| field("screenshot_path"))
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(PathBuf::from);
                                apply_agent_progress(
                                    &mut this.agent_steps,
                                    &mut this.agent_status,
                                    (sid.into(), inv.into(), call.into()),
                                    step,
                                    action,
                                    screenshot_path,
                                );
                                if this.current_vm.session_id == sid {
                                    changed = true;
                                }
                            }
                        }
                        "browser_agent_usage" | "computer_agent_usage" => {
                            let field = |key: &str| {
                                evt.payload.get(key).and_then(serde_json::Value::as_str)
                            };
                            if let (Some(sid), Some(inv), Some(call), Some(usage)) = (
                                field("sessionId"),
                                field("invocationId"),
                                field("callId"),
                                evt.payload
                                    .get("usage")
                                    .and_then(ReplyUsage::from_subagent_usage_json),
                            ) {
                                this.agent_usage
                                    .insert((sid.into(), inv.into(), call.into()), usage);
                                if this.current_vm.session_id == sid {
                                    changed = true;
                                }
                            }
                        }
                        "browser_agent_compaction" | "computer_agent_compaction" => {
                            let field = |key: &str| {
                                evt.payload.get(key).and_then(serde_json::Value::as_str)
                            };
                            if let (Some(sid), Some(inv), Some(call), Some(compaction)) = (
                                field("sessionId"),
                                field("invocationId"),
                                field("callId"),
                                evt.payload
                                    .get("compaction")
                                    .and_then(SubagentCompactionStatus::from_json),
                            ) {
                                this.agent_compaction
                                    .insert((sid.into(), inv.into(), call.into()), compaction);
                                if this.current_vm.session_id == sid {
                                    changed = true;
                                }
                            }
                        }
                        "tool_completed" => {
                            let field = |key: &str| {
                                evt.payload.get(key).and_then(serde_json::Value::as_str)
                            };
                            let result = evt.payload.get("result");
                            if this.macos_permissions.supported && let Some(result) = result {
                                this.maybe_prompt_macos_permissions_for_text(&result.to_string(), cx);
                            }
                            if let (Some(sid), Some(call_id)) =
                                (field("sessionId"), field("callId"))
                            {
                                if this.current_vm.session_id == sid {
                                    let inv = field("invocationId").unwrap_or("");
                                    if this.current_vm
                                        .apply_early_tool_result(inv, call_id, result.cloned())
                                    {
                                        changed = true;
                                    }
                                }
                            }
                        }
                        "feishu_status" => {
                            let state = evt
                                .payload
                                .get("state")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let err = evt
                                .payload
                                .get("error")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let next = FeishuRuntimeStatus { state, error: err };
                            if this.feishu_status != next {
                                this.feishu_status = next;
                                changed = true;
                            }
                        }
                        "default_model_updated" => {
                            if let Some(dm) = evt
                                .payload
                                .get("defaultModel")
                                .and_then(|v| v.as_str())
                            {
                                this.apply_synced_default_model(dm);
                                changed = true;
                            }
                        }
                        "remote_status" => {
                            if let Ok(status) =
                                serde_json::from_value::<RemoteRuntimeStatus>(evt.payload.clone())
                                && this.remote_status != status
                            {
                                this.remote_status = status;
                                changed = true;
                            }
                        }
                        "openai_oauth_updated" => {
                            let status_val = evt
                                .payload
                                .get("status")
                                .cloned()
                                .unwrap_or_else(|| evt.payload.clone());
                            if let Ok(status) =
                                serde_json::from_value::<OpenAiOAuthStatus>(status_val)
                            {
                                let restart_required = evt
                                    .payload
                                    .get("restartRequired")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(status.restart_required);
                                let was_busy = this.openai_oauth_busy;
                                let is_silent = status.silent;
                                if !is_silent {
                                    this.openai_oauth_busy = false;
                                    if !status.pending {
                                        this.openai_oauth_authorize_url = None;
                                    }
                                }
                                let ready = status.connected
                                    && status.plan_usage_granted
                                    && !status.needs_reauth;
                                let last_err = status.last_error.clone();
                                let active_label = if !status.email.trim().is_empty() {
                                    status.email.trim().to_string()
                                } else if !status.name.trim().is_empty() {
                                    status.name.trim().to_string()
                                } else {
                                    String::new()
                                };
                                this.set_oauth_status(status);
                                changed = true;
                                if !was_busy && !is_silent {
                                    if ready {
                                        this.settings.openai.auth_mode =
                                            "chatgpt_oauth".to_string();
                                        this.openai_oauth_mode_draft = None;
                                        if restart_required {
                                            this.restart_sidecar_for_openai_oauth(cx);
                                        } else {
                                            this.refresh_models(cx);
                                            if !active_label.is_empty() {
                                                this.set_banner(
                                                    format!(
                                                        "ChatGPT 订阅授权已更新，当前账号：{active_label}"
                                                    ),
                                                    false,
                                                    cx,
                                                );
                                            } else {
                                                this.set_banner(
                                                    "ChatGPT 订阅授权已更新并就绪",
                                                    false,
                                                    cx,
                                                );
                                            }
                                        }
                                    } else if !last_err.is_empty() {
                                        this.set_banner(last_err, true, cx);
                                    }
                                }
                            }
                        }
                        "feishu_bind_request" => {
                            let code = evt
                                .payload
                                .get("code")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            this.queue_action_banner(
                                format!("收到飞书配对请求，配对码 {code}"),
                                BannerAction::ApproveFeishu(code.to_owned()),
                            );
                            this.refresh_management_tabs_if_visible(cx);
                            changed = true;
                        }
                        "run_started" => {
                            if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str())
                            {
                                this.running_sessions.insert(sid.to_string());
                                this.ensure_active_session_metadata(sid.to_string(), cx);
                                if this.current_vm.session_id == sid
                                    && !this.current_vm.running
                                    && !this.session_loading
                                {
                                    this.attach_running_session_stream(sid.to_string(), cx);
                                }
                            }
                            this.refresh_sessions_if_visible(cx);
                            changed = true;
                        }
                        "work_mode_changed" => {
                            if evt.payload["sessionId"].as_str() == Some(this.current_vm.session_id.as_str())
                                && let Ok(event) = serde_json::from_value(evt.payload["event"].clone())
                            {
                                this.current_vm.apply_event(&event);
                                changed = true;
                            }
                        }
                        "session_title_updated" => {
                            if let (Some(sid), Some(title)) = (
                                evt.payload.get("sessionId").and_then(|v| v.as_str()),
                                evt.payload.get("title").and_then(|v| v.as_str()),
                            ) {
                                let title = title.trim();
                                if !sid.is_empty() && !title.is_empty() {
                                    if this.current_vm.session_id == sid {
                                        this.current_vm.title = title.to_string();
                                    }
                                    this.apply_session_title_locally(sid, title);
                                }
                            }
                            this.refresh_sessions_if_visible(cx);
                            changed = true;
                        }
                        "session_deleted" => {
                            if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str())
                            {
                                this.deleting_sessions.remove(sid);
                                this.remove_session_locally(sid, cx);
                            }
                            this.refresh_sessions_if_visible(cx);
                            changed = true;
                        }
                        "run_finished" | "session_updated" => {
                            if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str())
                            {
                                this.running_sessions.remove(sid);
                                if evt.event_type == "run_finished" {
                                    this.cancelling_sessions.remove(sid);
                                    this.pending_steers.remove(sid);
                                    this.action_banners.retain(|(_, action)| {
                                        !matches!(action, BannerAction::Reply(session) if session == sid)
                                    });
                                    this.send_next_queued_message(sid.to_string(), cx);
                                    if let Some(old) = this.pending_questions.remove(sid) {
                                        this.question_drafts.remove(&old.request_id);
                                    }
                                    if this.current_vm.session_id == sid && !this.session_loading {
                                        this.current_vm.running = false;
                                        this.reload_session(sid.to_string(), None, cx);
                                    }
                                } else if this.current_vm.session_id == sid
                                    && !this.current_vm.running
                                    && !this.session_loading
                                {
                                    this.reload_session(sid.to_string(), None, cx);
                                }
                                if !this.running_sessions.contains(sid)
                                    && !this.pending_questions.contains_key(sid)
                                {
                                    this.active_session_cache.remove(sid);
                                    this.active_meta_inflight.remove(sid);
                                    this.archived_active_sessions.remove(sid);
                                }
                            }
                            this.refresh_sessions_if_visible(cx);
                            this.refresh_git_status_if_visible(cx);
                            changed = true;
                        }
                        "run_steered" => {
                            if let Some(raw_s) = evt.payload.get("steer") {
                                if let Ok(steer) =
                                    serde_json::from_value::<SteerMessage>(raw_s.clone())
                                {
                                    let sid = steer.session_id.clone();
                                    let entry = this.pending_steers.entry(sid).or_default();
                                    if !entry.iter().any(|m| m.id == steer.id) {
                                        entry.push(steer);
                                        changed = true;
                                    }
                                }
                            }
                        }
                        "run_steer_delivered" => {
                            if let Some(sid) = evt.payload.get("sessionId").and_then(|v| v.as_str())
                            {
                                let ids: HashSet<String> = evt
                                    .payload
                                    .get("ids")
                                    .and_then(|v| v.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|v| v.as_str().map(String::from))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if let Some(queue) = this.pending_steers.get_mut(sid) {
                                    let before = queue.len();
                                    if ids.is_empty() {
                                        queue.clear();
                                    } else {
                                        queue.retain(|m| !ids.contains(&m.id));
                                    }
                                    if queue.is_empty() {
                                        this.pending_steers.remove(sid);
                                    }
                                    if before > 0 {
                                        changed = true;
                                    }
                                }
                            }
                        }
                        "user_question_requested" => {
                            if let Some(raw_q) = evt.payload.get("question") {
                                if let Ok(pq) =
                                    serde_json::from_value::<PendingQuestion>(raw_q.clone())
                                {
                                    let sid = pq.session_id.clone();
                                    this.pending_questions.insert(sid.clone(), pq);
                                    this.ensure_active_session_metadata(sid.clone(), cx);
                                    changed = true;
                                    if this.current_vm.session_id != sid
                                        || this.active_page != ActivePage::Chat
                                    {
                                        let title = this
                                            .task_lists
                                            .values()
                                            .flat_map(|tasks| &tasks.page.sessions)
                                            .find(|s| s.id == sid)
                                            .map(|s| s.title.as_str())
                                            .filter(|t| !t.trim().is_empty())
                                            .unwrap_or("后台任务");
                                        this.queue_action_banner(
                                            format!("任务「{title}」正在等待你的回复"),
                                            BannerAction::Reply(sid),
                                        );
                                    }
                                }
                            }
                        }
                        "user_question_resolved" => {
                            let sid = evt
                                .payload
                                .get("sessionId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let req_id = evt
                                .payload
                                .get("requestId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if !sid.is_empty() {
                                let should_remove = this
                                    .pending_questions
                                    .get(sid)
                                    .map(|q| req_id.is_empty() || q.request_id == req_id)
                                    .unwrap_or(false);
                                if should_remove {
                                    this.action_banners.retain(|(_, action)| {
                                        !matches!(action, BannerAction::Reply(session) if session == sid)
                                    });
                                    if let Some(old) = this.pending_questions.remove(sid) {
                                        this.question_drafts.remove(&old.request_id);
                                    }
                                    if !this.running_sessions.contains(sid) {
                                        this.active_session_cache.remove(sid);
                                        this.active_meta_inflight.remove(sid);
                                        this.archived_active_sessions.remove(sid);
                                    }
                                    changed = true;
                                }
                            } else if !req_id.is_empty()
                                && this.question_drafts.remove(req_id).is_some()
                            {
                                changed = true;
                            }
                        }
                        "schedule_finished" => {
                            let name = evt
                                .payload
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("定时任务");
                            let status = evt
                                .payload
                                .get("status")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            this.set_banner(
                                format!("定时任务「{name}」已结束（{status}）"),
                                status == "error",
                                cx,
                            );
                            this.refresh_sessions_if_visible(cx);
                            this.refresh_management_tabs_if_visible(cx);
                            changed = true;
                        }
                        _ => {}
                    }
                    if changed {
                        this.notify_if_visible(cx);
                    }
                })
                .is_err()
                {
                    break;
                }
            }
        });
        self._bg_tasks.push(listener_task);
    }

    fn record_nav(&mut self, entry: NavEntry) {
        if self.nav_suppress_record {
            return;
        }
        push_nav_entry(&mut self.nav_history, &mut self.nav_index, entry);
    }

    fn can_go_back(&self) -> bool {
        self.nav_index > 0
    }

    fn can_go_forward(&self) -> bool {
        self.nav_index + 1 < self.nav_history.len()
    }

    fn is_dirty(&self, cx: &App) -> bool {
        if self.active_page != ActivePage::Settings {
            return false;
        }
        match self.settings_tab {
            SettingsTab::Models => {
                self.model_settings_dirty(cx)
                    || self.settings_inputs.context_dirty(&self.settings, cx)
                    || self.default_model_draft.is_some()
                    || self.gemini_mode_draft.is_some()
                    || self.openai_oauth_mode_draft.is_some()
            }
            SettingsTab::RemoteAccess => {
                self.settings_inputs.remote_dirty(&self.settings, cx)
                    || self.remote_enabled_draft != self.settings.remote_access.enabled
            }
            SettingsTab::Feishu => {
                self.settings_inputs.feishu_dirty(&self.settings, cx)
                    || self.allow_unbound_dm_draft != self.settings.feishu.allow_unbound_dm
            }
            SettingsTab::Memory => {
                self.memory_workspace.is_dirty() || self.is_memory_idle_dirty(cx)
            }
            SettingsTab::Schedules => {
                !self.settings_inputs.sched_name.read(cx).value().is_empty()
                    || !self
                        .settings_inputs
                        .sched_prompt
                        .read(cx)
                        .value()
                        .is_empty()
                    || self.settings_inputs.sched_time.read(cx).value().as_str() != "09:00"
                    || self.schedule_draft_kind != "daily"
            }
            SettingsTab::Browser | SettingsTab::Workspace => false,
        }
    }

    // Navigation can also start from global actions and callbacks without a
    // Window argument. Defer the dialog until the current entity update ends.
    fn confirm_discard(
        &self,
        next: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_dirty(cx) || self.settings_saving || self.memory_workspace.saving {
            return false;
        }
        let handle = self.window_handle;
        let entity = cx.entity().downgrade();
        let next = Rc::new(next);
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                if window.has_active_dialog(cx) {
                    return;
                }
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let entity = entity.clone();
                    let next = next.clone();
                    alert
                        .title("放弃未保存的修改？")
                        .description("离开后，此表单中的修改将被丢弃。")
                        .confirm()
                        .ok_text("放弃修改")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("继续编辑")
                        .on_ok(move |_, window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.discard_settings_draft(window, cx);
                                next(this, window, cx);
                            });
                            true
                        })
                });
            });
        });
        true
    }

    fn discard_settings_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.settings_tab {
            SettingsTab::Models => {
                self.default_model_draft = None;
                self.gemini_mode_draft = None;
                self.openai_oauth_mode_draft = None;
                self.keys_to_clear.clear();
                self.settings_inputs.pickers.clear();
                self.settings_inputs
                    .hydrate_models(&self.settings, window, cx);
                self.settings_inputs
                    .hydrate_context(&self.settings, window, cx);
            }
            SettingsTab::RemoteAccess => {
                self.remote_enabled_draft = self.settings.remote_access.enabled;
                self.settings_inputs
                    .hydrate_remote(&self.settings, window, cx);
            }
            SettingsTab::Feishu => {
                self.allow_unbound_dm_draft = self.settings.feishu.allow_unbound_dm;
                self.settings_inputs
                    .hydrate_feishu(&self.settings, window, cx);
            }
            SettingsTab::Memory => {
                self.settings_inputs
                    .hydrate_memory(&self.settings, window, cx);
                self.discard_memory_edit(window, cx);
            }
            SettingsTab::Schedules => self.reset_schedule_form(window, cx),
            SettingsTab::Browser | SettingsTab::Workspace => {}
        }
    }

    fn reset_schedule_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.schedule_draft_kind = "daily".into();
        self.schedule_weekday = 1;
        self.schedule_validation = None;
        self.settings_inputs
            .sched_name
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.settings_inputs
            .sched_prompt
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.settings_inputs
            .sched_time
            .update(cx, |s, cx| s.set_value("09:00", window, cx));
    }

    fn navigate_back(&mut self, cx: &mut Context<Self>) {
        if self.can_go_back() && !self.confirm_discard(|this, _, cx| this.navigate_back(cx), cx) {
            self.nav_index -= 1;
            self.apply_nav_entry(self.nav_history[self.nav_index].clone(), cx);
        }
    }

    fn navigate_forward(&mut self, cx: &mut Context<Self>) {
        if self.can_go_forward()
            && !self.confirm_discard(|this, _, cx| this.navigate_forward(cx), cx)
        {
            self.nav_index += 1;
            self.apply_nav_entry(self.nav_history[self.nav_index].clone(), cx);
        }
    }

    fn apply_nav_entry(&mut self, entry: NavEntry, cx: &mut Context<Self>) {
        self.nav_suppress_record = true;
        match entry {
            NavEntry::Home { project_id } => {
                if self.session_loading
                    || !self.current_vm.session_id.is_empty()
                    || self.selected_project != project_id
                {
                    self.selected_project = project_id;
                    self.start_new_chat(cx);
                } else {
                    self.active_page = ActivePage::Chat;
                    cx.notify();
                }
            }
            NavEntry::Session(sid)
                if self.current_vm.session_id == sid && !self.session_loading =>
            {
                self.active_page = ActivePage::Chat;
                cx.notify();
            }
            NavEntry::Session(sid) => self.load_session(sid, cx),
            NavEntry::Settings(tab) => self.open_settings_tab(tab, cx),
            NavEntry::Projects(id) => {
                let project = self.projects.iter().find(|p| p.id == id).cloned();
                self.show_project_editor(project, cx);
            }
        }
        self.nav_suppress_record = false;
    }

    fn return_to_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_discard(|this, window, cx| this.return_to_chat(window, cx), cx) {
            return;
        }
        self.active_page = ActivePage::Chat;
        let entry = if self.current_vm.session_id.is_empty() {
            NavEntry::Home {
                project_id: self.selected_project.clone(),
            }
        } else {
            NavEntry::Session(self.current_vm.session_id.clone())
        };
        self.record_nav(entry);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn refresh_macos_permissions(&mut self, cx: &mut Context<Self>) {
        let status = macos_permissions::check_permissions();
        let changed = status != self.macos_permissions;
        self.permission_restart_highlighted |=
            status.missing_count() < self.macos_permissions.missing_count();
        self.macos_permissions = status.clone();
        if changed && status.supported {
            self.rt.spawn_blocking(move || {
                macos_permissions::record_observed_permissions(&status);
            });
        }
        cx.notify();
    }

    fn maybe_prompt_macos_permissions_for_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.macos_permissions.supported
            || !macos_permissions::payload_indicates_macos_permission_error(text)
        {
            return;
        }
        self.refresh_macos_permissions(cx);
        if !self.macos_permissions.all_granted() && !self.permission_guide_dismissed {
            self.permission_guide_open = true;
            cx.notify();
        }
    }

    fn cancel_floating_drag_bar(&mut self) {
        self.floating_bar_generation = self.floating_bar_generation.wrapping_add(1);
        self.floating_bar_task = None;
        macos_permissions::hide_floating_drag_bar();
    }

    fn open_macos_permission_settings(
        &mut self,
        pane: macos_permissions::PermissionPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use macos_permissions::{PermissionPane, StaleTccCleanupOutcome};

        self.refresh_macos_permissions(cx);
        self.cancel_floating_drag_bar();
        if self.macos_permissions.is_pane_granted(pane) {
            macos_permissions::open_settings_pane(pane);
            return;
        }
        if pane == PermissionPane::ScreenRecording {
            self.permission_restart_highlighted = true;
            cx.notify();
        }
        let app_path = self.macos_permissions.app_bundle_path.clone();
        let rt = self.rt.clone();
        let generation = self.floating_bar_generation;
        self.floating_bar_task = Some(cx.spawn_in(window, async move |this, cx| {
            let app_path_for_cleanup = app_path.clone();
            let cleanup = rt
                .spawn_blocking(move || {
                    macos_permissions::prepare_ungranted_pane_before_open(
                        pane,
                        app_path_for_cleanup.as_deref(),
                    )
                })
                .await;
            let Ok(Some(app_path)) = this.update_in(cx, |this, _, cx| {
                if this.floating_bar_generation != generation {
                    return None;
                }
                match cleanup {
                    Ok(Ok(StaleTccCleanupOutcome::ClearedAfterSignatureChange)) => {
                        this.set_banner(
                            format!(
                                "检测到应用签名变更，已自动清除「{}」旧授权冲突记录。",
                                pane.label_zh()
                            ),
                            false,
                            cx,
                        );
                    }
                    Ok(Ok(
                        StaleTccCleanupOutcome::ClearedInitial | StaleTccCleanupOutcome::Unchanged,
                    )) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(%err, "auto-clearing stale macOS TCC entry failed");
                    }
                    Err(err) => {
                        tracing::warn!(%err, "joining stale macOS TCC cleanup task failed");
                    }
                }
                macos_permissions::open_settings_pane(pane);
                this.refresh_macos_permissions(cx);
                if this.macos_permissions.is_pane_granted(pane) {
                    return None;
                }
                app_path
            }) else {
                return;
            };
            let executor = cx.background_executor().clone();
            let still_pending = |this: &Self| {
                this.floating_bar_generation == generation
                    && !macos_permissions::check_permissions().is_pane_granted(pane)
            };
            let mut settings_visible = false;
            for delay in [120, 120, 150, 200, 250, 300, 350, 450] {
                executor.timer(Duration::from_millis(delay)).await;
                match this.update_in(cx, |this, window, _| {
                    if !still_pending(this) {
                        return None;
                    }
                    // Keep waiting while System Settings is still cold-launching and Tuka is active.
                    Some(
                        !window.is_window_active()
                            && macos_permissions::is_system_settings_window_visible(),
                    )
                }) {
                    Ok(Some(true)) => {
                        settings_visible = true;
                        break;
                    }
                    Ok(Some(false)) => {}
                    _ => return,
                }
            }
            if !settings_visible {
                return;
            }
            executor.timer(Duration::from_millis(180)).await;
            let Ok(Some(initial_tuka_in_list)) = this.update_in(cx, |this, window, _| {
                if !still_pending(this)
                    || window.is_window_active()
                    || !macos_permissions::is_system_settings_window_visible()
                {
                    return None;
                }
                macos_permissions::show_floating_drag_bar(&app_path, pane);
                macos_permissions::is_floating_drag_bar_visible().then(|| {
                    if pane == PermissionPane::ScreenRecording {
                        macos_permissions::system_settings_top_list_tuka_state()
                    } else {
                        None
                    }
                })
            }) else {
                return;
            };

            for _ in 0..450 {
                executor.timer(Duration::from_millis(650)).await;
                match this.update_in(cx, |this, window, cx| {
                    if this.floating_bar_generation != generation
                        || !macos_permissions::is_floating_drag_bar_visible()
                    {
                        return None;
                    }
                    if window.is_window_active()
                        || !macos_permissions::is_system_settings_window_visible()
                    {
                        macos_permissions::hide_floating_drag_bar();
                        return None;
                    }
                    if pane == PermissionPane::Accessibility
                        && macos_permissions::check_permissions().accessibility
                    {
                        this.refresh_macos_permissions(cx);
                        macos_permissions::show_floating_drag_bar_granted(pane);
                        return Some(true);
                    }
                    if pane == PermissionPane::ScreenRecording
                        && let Some(current) =
                            macos_permissions::system_settings_top_list_tuka_state()
                        && ((!initial_tuka_in_list.is_some_and(|state| state.present)
                            && current.present)
                            || (!initial_tuka_in_list.is_some_and(|state| state.enabled)
                                && current.enabled))
                    {
                        macos_permissions::hide_floating_drag_bar();
                        return None;
                    }
                    if !macos_permissions::is_floating_drag_bar_dragging() {
                        macos_permissions::reposition_floating_drag_bar();
                    }
                    macos_permissions::is_floating_drag_bar_visible().then_some(false)
                }) {
                    Ok(Some(true)) => {
                        executor.timer(Duration::from_millis(1100)).await;
                        let fade = this.update_in(cx, |this, window, _| {
                            if this.floating_bar_generation != generation
                                || !macos_permissions::is_floating_drag_bar_visible()
                            {
                                return false;
                            }
                            if window.is_window_active()
                                || !macos_permissions::is_system_settings_window_visible()
                            {
                                macos_permissions::hide_floating_drag_bar();
                                return false;
                            }
                            macos_permissions::fade_out_floating_drag_bar();
                            true
                        });
                        if !matches!(fade, Ok(true)) {
                            return;
                        }
                        executor
                            .timer(Duration::from_millis(
                                macos_permissions::FLOATING_BAR_FADE_MS,
                            ))
                            .await;
                        break;
                    }
                    Ok(Some(false)) => {}
                    _ => return,
                }
            }
            let _ = this.update_in(cx, |this, _, _| {
                if this.floating_bar_generation == generation {
                    macos_permissions::hide_floating_drag_bar();
                }
            });
        }));
    }

    fn reset_macos_permissions(&mut self, cx: &mut Context<Self>) {
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn_blocking(macos_permissions::reset_stale_permissions)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.permission_restart_highlighted = true;
                this.refresh_macos_permissions(cx);
                match res {
                    Ok(Ok(())) => this.set_banner(
                        "已撤销 Tuka 权限授权，如需继续使用请点击「打开设置」重新授权。",
                        false,
                        cx,
                    ),
                    Ok(Err(err)) => this.set_banner(format!("撤销授权失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("撤销授权失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn relaunch_macos_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_discard(Self::relaunch_macos_app, cx) {
            return;
        }
        self.cancel_floating_drag_bar();
        if macos_permissions::relaunch_app(self.macos_permissions.app_bundle_path.as_deref()) {
            self.save_window_preferences(window, false);
            cx.quit();
        } else {
            self.set_banner("无法重启 Tuka", true, cx);
        }
    }

    fn dismiss_permission_guide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.permission_guide_open = false;
        self.permission_guide_dismissed = true;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn render_macos_permissions(
        &self,
        id_prefix: &'static str,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        render_macos_permissions_content(
            id_prefix,
            &self.macos_permissions,
            self.permission_restart_highlighted,
            Self::open_macos_permission_settings,
            Self::refresh_macos_permissions,
            Self::reset_macos_permissions,
            Self::relaunch_macos_app,
            cx,
        )
    }

    fn render_permission_guide(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if !window.has_active_dialog(cx)
            && !self.permission_guide_focus.contains_focused(window, cx)
        {
            self.permission_guide_focus.focus(window, cx);
        }

        let granted = self.macos_permissions.all_granted();
        let title = if granted {
            "权限已就绪"
        } else {
            "需要 macOS 桌面操控权限"
        };
        let theme = cx.theme();
        let title_color = if granted {
            theme.success
        } else {
            theme.foreground
        };
        let icon = if granted {
            IconName::Check
        } else {
            IconName::Shield
        };

        div()
            .id("macos-permission-guide")
            .role(Role::Dialog)
            .aria_label(title)
            .track_focus(&self.permission_guide_focus)
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .occlude()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(gpui::black().opacity(0.55))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.dismiss_permission_guide(window, cx);
                        }),
                    ),
            )
            .child(
                v_flex()
                    .id("macos-permission-guide-card")
                    .occlude()
                    .w_full()
                    .max_w(px(560.))
                    .max_h_full()
                    .overflow_y_scroll()
                    .p_4()
                    .gap_4()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .shadow_lg()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_color(title_color)
                            .child(Icon::new(icon).small())
                            .child(div().flex_1().font_semibold().child(title))
                            .child(
                                Button::new("close-permission-guide")
                                    .ghost()
                                    .small()
                                    .icon(IconName::X)
                                    .label("关闭")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.dismiss_permission_guide(window, cx);
                                    })),
                            ),
                    )
                    .child(self.render_macos_permissions("modal", cx))
                    .child(
                        h_flex().justify_end().child(
                            Button::new("defer-permission-guide")
                                .secondary()
                                .small()
                                .label("稍后处理")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.dismiss_permission_guide(window, cx);
                                })),
                        ),
                    ),
            )
    }

    fn open_settings_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        if tab == SettingsTab::Workspace && self.macos_permissions.supported {
            self.refresh_macos_permissions(cx);
        }
        if self.active_page == ActivePage::Settings && self.settings_tab == tab {
            return;
        }
        if self.confirm_discard(move |this, _, cx| this.open_settings_tab(tab, cx), cx) {
            return;
        }
        self.active_page = ActivePage::Settings;
        self.settings_tab = tab;
        self.autostart_status = crate::autostart::status();
        self.record_nav(NavEntry::Settings(tab));
        if tab == SettingsTab::Models {
            self.prefill_provider_models(cx);
            self.refresh_models(cx);
        }
        if tab == SettingsTab::Memory {
            self.memory_workspace
                .list_scroll
                .set_offset(gpui::point(px(0.), px(0.)));
            if self.settings.memory.enabled
                && matches!(self.memory_workspace.doc, MemoryDocState::Empty)
            {
                self.auto_select_first_memory(cx);
            }
            self.refresh_memories(cx);
        } else {
            self.refresh_management_tabs(cx);
        }
        cx.notify();
    }

    pub fn open_updates_from_external(&mut self, cx: &mut Context<Self>) {
        self.open_settings_tab(SettingsTab::Workspace, cx);
        if !self.update_snapshot.is_busy()
            && !matches!(
                self.update_snapshot.phase,
                UpdatePhase::ReadyToInstall { .. }
            )
        {
            self.updater.trigger_manual_check();
        }
    }

    fn sync_updater_settings(&self) {
        self.updater.update_settings(UpdateSettings {
            auto_check: self.auto_check_updates,
            auto_download: self.auto_download_updates,
            skipped_version: self.skipped_update_version.clone(),
        });
    }

    fn set_auto_check_updates(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.auto_check_updates = enabled;
        self.sync_updater_settings();
        self.set_banner(
            if enabled {
                "已开启自动检查更新"
            } else {
                "已关闭自动检查更新（仍可随时手动检查）"
            },
            false,
            cx,
        );
        cx.notify();
    }

    fn set_auto_download_updates(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.auto_download_updates = enabled;
        self.sync_updater_settings();
        if enabled
            && self.update_snapshot.can_auto_install
            && let UpdatePhase::Available { release } = &self.update_snapshot.phase
        {
            self.updater.trigger_download(release.clone());
        }
        self.set_banner(
            if enabled {
                "已开启自动后台下载更新"
            } else {
                "已关闭自动后台下载更新"
            },
            false,
            cx,
        );
        cx.notify();
    }

    fn set_skipped_update_version(&mut self, version: Option<String>, cx: &mut Context<Self>) {
        self.skipped_update_version = version.clone();
        self.sync_updater_settings();
        if let Some(ver) = version {
            self.set_banner(format!("已跳过 v{ver} 的顶部提醒"), false, cx);
        } else {
            self.update_banner_dismissed_tag = None;
            self.set_banner("已恢复此版本的更新提醒", false, cx);
        }
        cx.notify();
    }

    fn trigger_manual_update_check(&mut self, cx: &mut Context<Self>) {
        self.update_banner_dismissed_tag = None;
        self.updater.trigger_manual_check();
        cx.notify();
    }

    fn request_install_update(
        &mut self,
        release: UpdateReleaseInfo,
        downloaded_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel_for_discard = release.clone();
        let path_for_discard = downloaded_path.clone();
        if self.confirm_discard(
            move |this, window, cx| {
                this.request_install_update(
                    rel_for_discard.clone(),
                    path_for_discard.clone(),
                    window,
                    cx,
                )
            },
            cx,
        ) {
            return;
        }

        if !self.running_sessions.is_empty() {
            let entity = cx.entity().downgrade();
            let ver = release.version.clone();
            if window.has_active_dialog(cx) {
                return;
            }
            window.open_alert_dialog(cx, move |alert, _, _| {
                let entity = entity.clone();
                let release = release.clone();
                let downloaded_path = downloaded_path.clone();
                alert
                    .title(format!("确认重启并安装 Tuka v{ver}？"))
                    .description("当前仍有正在执行的对话任务，立即安装更新将退出并重启 Tuka。")
                    .confirm()
                    .ok_text("重启并安装")
                    .ok_variant(ButtonVariant::Primary)
                    .cancel_text("稍后再说")
                    .on_ok(move |_, window, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.execute_install_update(
                                release.clone(),
                                downloaded_path.clone(),
                                window,
                                cx,
                            );
                        });
                        true
                    })
            });
            return;
        }

        self.execute_install_update(release, downloaded_path, window, cx);
    }

    fn execute_install_update(
        &mut self,
        release: UpdateReleaseInfo,
        downloaded_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_window_preferences(window, false);
        let updater = self.updater.clone();
        let task = self.rt.spawn(async move {
            match downloaded_path {
                Some(path) => updater.launch_installer_for_path(release, path).await,
                None => updater.download_and_launch_installer(release).await,
            }
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |this, cx| match outcome {
                Ok(Ok(())) => {
                    cx.quit();
                }
                Ok(Err(err)) => {
                    this.set_banner(format!("安装更新失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("更新安装任务异常中止：{err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn render_macos_translocation_banner(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        if !self.macos_translocation_banner_visible {
            return None;
        }
        let theme = cx.theme();
        let is_dark = self.is_dark;
        Some(
            h_flex()
                .id("macos-translocation-banner")
                .accessibility_id("tuka.macos.translocation.banner")
                .role(Role::Status)
                .items_center()
                .gap_2()
                .px_4()
                .py_2()
                .bg(theme.warning.opacity(if is_dark { 0.16 } else { 0.12 }))
                .border_b_1()
                .border_color(theme.warning.opacity(if is_dark { 0.34 } else { 0.28 }))
                .child(
                    Icon::new(IconName::CircleAlert)
                        .xsmall()
                        .text_color(theme.warning),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .child("当前正从 macOS 临时隔离路径运行，无法自动解除隔离或应用内更新。请将 Tuka.app 拖入「应用程序」后重新打开，并在「系统设置 → 隐私与安全性」点击一次「仍要打开」。"),
                )
                .child(
                    Button::new("macos-translocation-open-applications")
                        .accessibility_id("tuka.macos.translocation.open-applications")
                        .secondary()
                        .xsmall()
                        .icon(Icon::new(IconName::FolderOpen).xsmall())
                        .label("打开应用程序目录")
                        .on_click(cx.listener(|this, _, _, _| {
                            this.open_in_finder("/Applications".to_string());
                        })),
                )
                .child(
                    Button::new("macos-translocation-dismiss")
                        .accessibility_id("tuka.macos.translocation.dismiss")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::X).xsmall())
                        .tooltip("暂时隐藏")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.macos_translocation_banner_visible = false;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_update_banner(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let can_auto_install = self.update_snapshot.can_auto_install;

        match &self.update_snapshot.phase {
            UpdatePhase::ReadyToInstall {
                release,
                downloaded_path,
            } if can_auto_install => {
                if self.skipped_update_version.as_deref() == Some(release.version.as_str())
                    || self.update_banner_dismissed_tag.as_deref()
                        == Some(release.tag_name.as_str())
                {
                    return None;
                }
                let rel = release.clone();
                let path = downloaded_path.clone();
                let tag = release.tag_name.clone();
                let msg = format!(
                    "Tuka v{} 已下载并校验就绪，点击「立即重启并安装」完成升级",
                    release.version
                );
                Some(
                    h_flex()
                        .id("update-banner")
                        .accessibility_id("tuka.update.banner")
                        .role(Role::Status)
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .bg(theme.success.opacity(if is_dark { 0.16 } else { 0.11 }))
                        .border_b_1()
                        .border_color(theme.success.opacity(0.28))
                        .child(
                            Icon::new(IconName::Download)
                                .xsmall()
                                .text_color(theme.success),
                        )
                        .child(div().flex_1().min_w_0().text_sm().child(msg))
                        .child(
                            Button::new("update-banner-install")
                                .primary()
                                .xsmall()
                                .label("立即重启并安装")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.request_install_update(
                                        rel.clone(),
                                        Some(path.clone()),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("update-banner-details")
                                .secondary()
                                .xsmall()
                                .label("查看详情")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_settings_tab(SettingsTab::Workspace, cx);
                                })),
                        )
                        .child(
                            Button::new("update-banner-dismiss")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::X).xsmall())
                                .tooltip("稍后提醒")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_banner_dismissed_tag = Some(tag.clone());
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                )
            }
            UpdatePhase::Downloading {
                release,
                downloaded_bytes,
                total_bytes,
            } => {
                if self.update_banner_dismissed_tag.as_deref() == Some(release.tag_name.as_str()) {
                    return None;
                }
                let progress = match total_bytes.filter(|t| *t > 0) {
                    Some(total) => format!(
                        "{:.0}% ({} / {})",
                        ((*downloaded_bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0),
                        format_bytes_human(*downloaded_bytes),
                        format_bytes_human(total)
                    ),
                    None => format_bytes_human(*downloaded_bytes),
                };
                let tag = release.tag_name.clone();
                Some(
                    h_flex()
                        .id("update-banner")
                        .accessibility_id("tuka.update.banner")
                        .role(Role::Status)
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .bg(theme.info.opacity(if is_dark { 0.16 } else { 0.11 }))
                        .border_b_1()
                        .border_color(theme.info.opacity(0.25))
                        .child(Spinner::new().xsmall().color(theme.primary))
                        .child(div().flex_1().min_w_0().text_sm().child(format!(
                            "正在后台下载 Tuka v{}… {}",
                            release.version, progress
                        )))
                        .child(
                            Button::new("update-banner-progress-details")
                                .secondary()
                                .xsmall()
                                .label("查看进度")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_settings_tab(SettingsTab::Workspace, cx);
                                })),
                        )
                        .child(
                            Button::new("update-banner-dismiss")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::X).xsmall())
                                .tooltip("隐藏横幅（后台继续下载）")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_banner_dismissed_tag = Some(tag.clone());
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                )
            }
            UpdatePhase::Available { release } => {
                if self.skipped_update_version.as_deref() == Some(release.version.as_str())
                    || self.update_banner_dismissed_tag.as_deref()
                        == Some(release.tag_name.as_str())
                {
                    return None;
                }
                let rel = release.clone();
                let ver_skip = release.version.clone();
                let tag = release.tag_name.clone();
                let url = release.html_url.clone();
                let msg = format!(
                    "发现新版本 Tuka v{}（当前 v{}）",
                    release.version, self.update_snapshot.current_version
                );
                let mut bar = h_flex()
                    .id("update-banner")
                    .accessibility_id("tuka.update.banner")
                    .role(Role::Status)
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .bg(theme.info.opacity(if is_dark { 0.16 } else { 0.11 }))
                    .border_b_1()
                    .border_color(theme.info.opacity(0.25))
                    .child(
                        Icon::new(IconName::Download)
                            .xsmall()
                            .text_color(theme.primary),
                    )
                    .child(div().flex_1().min_w_0().text_sm().child(msg));
                if can_auto_install {
                    bar = bar
                        .child(
                            Button::new("update-banner-download-install")
                                .primary()
                                .xsmall()
                                .label("下载并安装")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.request_install_update(rel.clone(), None, window, cx);
                                })),
                        )
                        .child(
                            Button::new("update-banner-details")
                                .secondary()
                                .xsmall()
                                .label("查看详情")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_settings_tab(SettingsTab::Workspace, cx);
                                })),
                        );
                } else {
                    bar = bar.child(
                        Button::new("update-banner-open-release")
                            .secondary()
                            .xsmall()
                            .label("打开发布页")
                            .on_click(move |_, _, cx| {
                                cx.open_url(&url);
                            }),
                    );
                }
                Some(
                    bar.child(
                        Button::new("update-banner-skip")
                            .ghost()
                            .xsmall()
                            .label("跳过")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_skipped_update_version(Some(ver_skip.clone()), cx);
                            })),
                    )
                    .child(
                        Button::new("update-banner-dismiss")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .tooltip("稍后提醒")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.update_banner_dismissed_tag = Some(tag.clone());
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
                )
            }
            UpdatePhase::Installing { release } => Some(
                h_flex()
                    .id("update-banner")
                    .accessibility_id("tuka.update.banner")
                    .role(Role::Status)
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .bg(theme.info.opacity(if is_dark { 0.16 } else { 0.11 }))
                    .border_b_1()
                    .border_color(theme.info.opacity(0.25))
                    .child(Spinner::new().xsmall().color(theme.primary))
                    .child(div().flex_1().min_w_0().text_sm().child(format!(
                        "正在启动 Tuka v{} 更新安装程序，即将退出并重启…",
                        release.version
                    )))
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    pub fn toggle_autostart(&mut self, enabled: bool, cx: &mut Context<Self>) {
        match crate::autostart::set_enabled(enabled) {
            Ok(status) => {
                let actual = status.enabled;
                self.autostart_status = status;
                if let Some(tray) = cx.try_global::<TrayHandle>() {
                    tray.set_autostart_checked(actual);
                }
                if actual {
                    self.set_banner("已开启开机自启动（登录后将在托盘静默运行）", false, cx);
                } else {
                    self.set_banner("已关闭开机自启动", false, cx);
                }
            }
            Err(err) => {
                let status = crate::autostart::status();
                let actual = status.enabled;
                self.autostart_status = status;
                if let Some(tray) = cx.try_global::<TrayHandle>() {
                    tray.set_autostart_checked(actual);
                }
                self.set_banner(format!("更新开机自启动失败：{err}"), true, cx);
            }
        }
        cx.notify();
    }

    fn new_task_from_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_discard(
            |this, window, cx| this.new_task_from_sidebar(window, cx),
            cx,
        ) {
            return;
        }
        self.start_new_chat(cx);
        self.composer_input.focus_handle(cx).focus(window, cx);
    }

    fn start_new_chat(&mut self, cx: &mut Context<Self>) {
        if self.confirm_discard(|this, _, cx| this.start_new_chat(cx), cx) {
            return;
        }
        self.view_epoch += 1;
        self.session_loading = false;
        self.loading_session_id = None;
        self.expanded_thinking.clear();
        self.expanded_tools.clear();
        self.work = Default::default();
        self.activity_overrides.clear();
        self.active_page = ActivePage::Chat;
        self.current_vm = SessionViewModel::default();
        self.chat_models.restore(None);
        self.pending_read = None;
        self.selected_model = self.default_model.clone();
        self.selected_diff_path.clear();
        self.selected_diff = None;
        self.diff_fullscreen = false;
        self.cancel_pending_viewer_open();
        self.image_viewer = None;
        self.image_viewer_focus_pending = false;
        self.session_image_cache
            .update(cx, |cache, cx| cache.clear_deferred(cx));
        self.subagent_image_cache
            .update(cx, |cache, cx| cache.clear_deferred(cx));
        self.viewer_image_cache
            .update(cx, |cache, cx| cache.clear_deferred(cx));
        self.image_raw_bytes.clear();
        self.session_image_cache_scope.clear();
        self.subagent_image_cache_scope = None;
        if self.composer_session.is_empty() {
            self.reset_composer = true;
        }
        self.banner_message = None;
        self.record_nav(NavEntry::Home {
            project_id: self.selected_project.clone(),
        });
        self.refresh_workspace(cx);
        cx.notify();
    }

    fn load_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        let load_started_at = Instant::now();
        if self.deleting_sessions.contains(&session_id) {
            return;
        }
        let target = session_id.clone();
        if self.confirm_discard(move |this, _, cx| this.load_session(target.clone(), cx), cx) {
            return;
        }
        self.active_page = ActivePage::Chat;
        self.diff_fullscreen = false;
        self.cancel_pending_viewer_open();
        self.image_viewer = None;
        self.image_viewer_focus_pending = false;
        self.viewer_image_cache
            .update(cx, |cache, cx| cache.clear_deferred(cx));
        self.record_nav(NavEntry::Session(session_id.clone()));
        if should_skip_redundant_session_load(
            self.session_loading,
            self.loading_session_id.as_deref(),
            &session_id,
        ) {
            cx.notify();
            return;
        }
        self.reload_session(session_id, Some(load_started_at), cx);
    }

    fn reload_session(
        &mut self,
        session_id: String,
        load_started_at: Option<Instant>,
        cx: &mut Context<Self>,
    ) {
        let started_at = load_started_at.unwrap_or_else(Instant::now);
        let trigger = if load_started_at.is_some() {
            "navigation"
        } else {
            "reload"
        };
        self.view_epoch += 1;
        let epoch = self.view_epoch;
        self.session_loading = true;
        let loading_at = Instant::now();
        self.loading_session_id = Some(session_id.clone());
        cx.notify();
        let api = self.api.clone();
        let rt = self.rt.clone();
        let request_id = format!("{:032x}", rand::random::<u128>());
        let requested_id = session_id.clone();
        let http_request_id = request_id.clone();
        let fetch_task = rt.spawn(async move {
            let mut timing = SessionReplayTiming::default();
            let detail = api
                .get_session(&session_id, Some((&http_request_id, &mut timing.http)))
                .await;
            if timing.http.response_bytes.is_some() {
                timing.json_decode = timing.http.finished_at.map(|at| at.elapsed());
            }
            let result = detail.map(|detail| {
                let primary_root = detail
                    .session
                    .workspace_roots
                    .first()
                    .map(String::as_str)
                    .unwrap_or("");
                let replay_started_at = Instant::now();
                let mut vm = SessionViewModel::from_replay(
                    detail.session.id.clone(),
                    detail.session.title.clone(),
                    detail.session.model.clone(),
                    detail.session.source.clone(),
                    detail.running,
                    &detail.events,
                );
                vm.workspace_roots = detail.session.workspace_roots.clone();
                let seed_started_at = Instant::now();
                timing.replay = Some(seed_started_at - replay_started_at);
                seed_session_image_dimensions(&detail, &vm, primary_root, &api);
                timing.seed_images = Some(seed_started_at.elapsed());
                (detail, vm)
            });
            timing.finished_at = Some(Instant::now());
            (result, timing)
        });
        cx.spawn(async move |this, cx| {
            let res = fetch_task.await;
            let (result, timing) = match res {
                Ok((result, timing)) => (Ok(result), timing),
                Err(err) => (Err(err), SessionReplayTiming::default()),
            };
            let event_count = match &result {
                Ok(Ok((detail, _))) => Some(detail.events.len()),
                _ => None,
            };
            let apply_started_at = Instant::now();
            let updated = this.update(cx, |this, cx| {
                if this.view_epoch != epoch {
                    return "superseded";
                }
                this.session_loading = false;
                this.loading_session_id = None;
                match result {
                    Ok(Ok((detail, vm))) => {
                        let sid = detail.session.id.clone();
                        let is_running = detail.running;
                        this.banner_message = None;
                        if this.current_vm.session_id != sid {
                            this.work = Default::default();
                            this.follow_output = true;
                        }
                        if this.current_vm.session_id != sid || !this.chat_models.dirty {
                            this.chat_models.restore(detail.chat_model);
                        }
                        this.selected_model = detail.session.model.clone();
                        this.selected_project = detail.session.project_id.clone();
                        this.pending_read = Some(detail.session.updated_at);
                        this.current_vm = vm;
                        for item in &detail.early_tool_results {
                            this.current_vm.apply_early_tool_result(
                                &item.invocation_id,
                                &item.call_id,
                                item.result.clone(),
                            );
                        }
                        if let Some(pq) = detail.pending_question {
                            this.pending_questions.insert(sid.clone(), pq);
                        } else if let Some(old) = this.pending_questions.remove(&sid) {
                            this.question_drafts.remove(&old.request_id);
                        }
                        if detail.pending_steers.is_empty() {
                            this.pending_steers.remove(&sid);
                        } else {
                            this.pending_steers
                                .insert(sid.clone(), detail.pending_steers);
                        }
                        if !is_running {
                            this.running_sessions.remove(&sid);
                            this.cancelling_sessions.remove(&sid);
                            this.send_next_queued_message(sid.clone(), cx);
                        }
                        this.refresh_workspace(cx);
                        if is_running {
                            this.running_sessions.insert(sid.clone());
                            this.attach_running_session_stream(sid, cx);
                        }
                        cx.notify();
                        "applied"
                    }
                    Ok(Err(err)) => {
                        if err.to_string().contains("会话不存在") {
                            this.remove_session_locally(&requested_id, cx);
                            this.refresh_sessions(cx);
                        }
                        this.set_banner(format!("加载会话失败：{err}"), true, cx);
                        "request_error"
                    }
                    Err(err) => {
                        this.set_banner(format!("加载会话失败：{err}"), true, cx);
                        "task_error"
                    }
                }
            });
            let applied_at = Instant::now();
            let outcome = updated.unwrap_or("view_closed");
            let total = applied_at - started_at;
            let finished_unix_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            rt.spawn_blocking(move || {
                let http = timing.http;
                let request_queue_ms = http.started_at.map(|at| (at - loading_at).as_millis());
                let request_start_ms = http.started_at.map(|at| (at - started_at).as_millis());
                let request_end_ms = http.finished_at.map(|at| (at - started_at).as_millis());
                let http_ms = http
                    .started_at
                    .zip(http.finished_at)
                    .map(|(start, end)| (end - start).as_millis());
                let gpui_queue_ms = timing
                    .finished_at
                    .map(|at| (apply_started_at - at).as_millis());
                macro_rules! log_session_load {
                    ($level:expr) => {
                        tracing::event!(
                            target: "tuka::session_load",
                            $level,
                            request_id,
                            session_id = requested_id,
                            trigger,
                            outcome,
                            event_count = ?event_count,
                            finished_unix_ms,
                            total_ms = total.as_millis(),
                            set_loading_ms = (loading_at - started_at).as_millis(),
                            ?request_queue_ms,
                            ?request_start_ms,
                            ?request_end_ms,
                            ?http_ms,
                            http_status = ?http.status,
                            response_bytes = ?http.response_bytes,
                            json_decode_ms = ?timing.json_decode.map(|time| time.as_millis()),
                            replay_ms = ?timing.replay.map(|time| time.as_millis()),
                            seed_images_ms = ?timing.seed_images.map(|time| time.as_millis()),
                            ?gpui_queue_ms,
                            gpui_update_ms = (applied_at - apply_started_at).as_millis(),
                            "session_load"
                        )
                    };
                }
                if total > Duration::from_millis(200) {
                    log_session_load!(tracing::Level::WARN);
                } else {
                    log_session_load!(tracing::Level::INFO);
                }
            });
        })
        .detach();
    }

    // GPUI stores the scrolled distance as a negative offset. Leave a small
    // tolerance so minor layout shifts don't break live following.
    fn near_timeline_end(&self) -> bool {
        self.timeline_scroll.max_offset().y + self.timeline_scroll.offset().y <= px(2.)
    }

    fn attach_running_session_stream(&mut self, session_id: String, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        let visible_flag = self.window_visible_flag.clone();
        let visible_wake = self.window_visible_notify.clone();
        self.current_vm.running = true;
        self.current_vm.drop_partial_previews();
        let epoch = self.view_epoch;
        self.run_stream_gen += 1;
        let stream_gen = self.run_stream_gen;

        cx.spawn(async move |this, cx| {
            let mut cursor = 0u64;
            let mut consecutive_errors = 0u32;
            loop {
                let api_step = api.clone();
                let sid_step = session_id.clone();
                let res = rt
                    .spawn(async move { api_step.get_run_events(&sid_step, cursor).await })
                    .await;
                let page = match res {
                    Ok(Ok(page)) => {
                        consecutive_errors = 0;
                        page
                    }
                    Ok(Err(err)) => {
                        consecutive_errors += 1;
                        tracing::warn!(
                            session_id = %session_id,
                            cursor,
                            consecutive_errors,
                            %err,
                            "get_run_events poll failed"
                        );
                        if consecutive_errors >= 4 {
                            let _ = this.update(cx, |this, cx| {
                                if this.view_epoch != epoch
                                    || this.run_stream_gen != stream_gen
                                    || this.current_vm.session_id != session_id
                                {
                                    return;
                                }
                                this.current_vm.running = false;
                                this.running_sessions.remove(&session_id);
                                this.cancelling_sessions.remove(&session_id);
                                this.reload_session(session_id.clone(), None, cx);
                                cx.notify();
                            });
                            return;
                        }
                        rt.spawn(async { tokio::time::sleep(Duration::from_millis(400)).await })
                            .await
                            .ok();
                        continue;
                    }
                    Err(err) => {
                        consecutive_errors += 1;
                        tracing::warn!(
                            session_id = %session_id,
                            cursor,
                            consecutive_errors,
                            %err,
                            "get_run_events poll task failed"
                        );
                        if consecutive_errors >= 4 {
                            let _ = this.update(cx, |this, cx| {
                                if this.view_epoch != epoch
                                    || this.run_stream_gen != stream_gen
                                    || this.current_vm.session_id != session_id
                                {
                                    return;
                                }
                                this.current_vm.running = false;
                                this.running_sessions.remove(&session_id);
                                this.cancelling_sessions.remove(&session_id);
                                this.reload_session(session_id.clone(), None, cx);
                                cx.notify();
                            });
                            return;
                        }
                        rt.spawn(async { tokio::time::sleep(Duration::from_millis(400)).await })
                            .await
                            .ok();
                        continue;
                    }
                };
                let reset_preview = page.next_cursor < cursor && !page.events.is_empty();
                cursor = page.next_cursor;
                let still_running = page.running;
                let pending_steers = page.pending_steers;
                let keep_going = this
                    .update(cx, |this, cx| {
                        if this.view_epoch != epoch
                            || this.run_stream_gen != stream_gen
                            || this.current_vm.session_id != session_id
                        {
                            return false;
                        }
                        let mut changed = reset_preview || !page.events.is_empty();
                        if reset_preview {
                            this.current_vm.drop_partial_previews();
                        }
                        for ev in &page.events {
                            seed_event_image_dimensions(ev, &this.api);
                            this.current_vm.apply_event(ev);
                        }
                        for item in &page.early_tool_results {
                            changed |= this.current_vm.apply_early_tool_result(
                                &item.invocation_id,
                                &item.call_id,
                                item.result.clone(),
                            );
                        }
                        if this.current_vm.running != still_running {
                            this.current_vm.running = still_running;
                            changed = true;
                        }
                        if let Some(pq) = page.pending_question {
                            if this.pending_questions.get(&session_id) != Some(&pq) {
                                this.pending_questions.insert(session_id.clone(), pq);
                                changed = true;
                            }
                        } else if let Some(old) = this.pending_questions.remove(&session_id) {
                            this.question_drafts.remove(&old.request_id);
                            changed = true;
                        }
                        if pending_steers.is_empty() {
                            if this.pending_steers.remove(&session_id).is_some() {
                                changed = true;
                            }
                        } else if this.pending_steers.get(&session_id) != Some(&pending_steers) {
                            this.pending_steers
                                .insert(session_id.clone(), pending_steers);
                            changed = true;
                        }
                        if changed {
                            this.notify_if_visible(cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
                if !still_running {
                    let _ = this.update(cx, |this, cx| {
                        if this.view_epoch != epoch || this.run_stream_gen != stream_gen {
                            return;
                        }
                        this.running_sessions.remove(&session_id);
                        this.cancelling_sessions.remove(&session_id);
                        this.pending_steers.remove(&session_id);
                        this.reload_session(session_id.clone(), None, cx);
                        this.refresh_git_status_if_visible(cx);
                    });
                    return;
                }
                let vf = visible_flag.clone();
                let vw = visible_wake.clone();
                rt.spawn(async move {
                    if vf.load(Ordering::Relaxed) {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    } else {
                        let notified = vw.notified();
                        if !vf.load(Ordering::Relaxed) {
                            tokio::select! {
                                _ = tokio::time::sleep(HIDDEN_RUN_POLL_INTERVAL) => {}
                                _ = notified => {}
                            }
                        }
                    }
                })
                .await
                .ok();
            }
        })
        .detach();
    }

    fn send_current_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_current_message(false, window, cx);
    }

    fn submit_current_message(&mut self, steer: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_loading
            || self
                .pending_questions
                .contains_key(&self.current_vm.session_id)
            || self.uploading_attachments > 0
            || self.models_loading
            || self.models_error.is_some()
            || self.models.is_empty()
        {
            return;
        }
        let message = self.composer_input.read(cx).value().trim().to_string();
        let sid = self.current_vm.session_id.clone();
        if self.current_vm.running || !self.message_queue.messages(&sid).is_empty() {
            if message.is_empty() && self.pending_attachments.is_empty() {
                return;
            }
            if sid.is_empty() {
                self.set_banner("会话初始化中，请稍候再加入队列", false, cx);
                return;
            }
            if steer && self.current_vm.running && !self.pending_attachments.is_empty() {
                self.set_banner(
                    "实时引导暂不支持附件，请按 Enter 将消息和附件一起排队",
                    false,
                    cx,
                );
                return;
            }
            let mut request = RunSSERequest {
                session_id: Some(sid.clone()),
                project_id: None,
                model: None,
                chat_model: self.chat_models.queued_selection(&self.selected_model),
                message,
                images: Vec::new(),
                files: Vec::new(),
            };
            for att in self.pending_attachments.drain(..) {
                let item = AttachmentRef {
                    name: att.media.name,
                    mime_type: att.media.mime_type,
                    url: att.media.uri,
                };
                if att.is_image {
                    request.images.push(item);
                } else {
                    request.files.push(item);
                }
            }
            let Some(id) = self.message_queue.push(request) else {
                return;
            };
            self.composer_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            if steer && self.current_vm.running {
                self.steer_queued_message(sid, id, cx);
            } else if !self.current_vm.running {
                self.message_queue.resume(&sid);
                self.send_next_queued_message(sid, cx);
            }
            cx.notify();
            return;
        }
        if message.is_empty() && self.pending_attachments.is_empty() {
            return;
        }
        self.composer_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.dispatch_message(message, cx);
    }

    fn edit_queued_message(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let sid = self.current_vm.session_id.clone();
        if self.session_loading || self.pending_questions.contains_key(&sid) {
            return;
        }
        let Some(request) = self.message_queue.take_for_edit(&sid, id) else {
            return;
        };
        self.restore_request(request, window, cx);
    }
    fn restore_request(
        &mut self,
        request: RunSSERequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(choice) = request.chat_model {
            self.chat_models.select(choice);
        }
        if !request.message.is_empty() {
            let draft = self.composer_input.read(cx).value().to_string();
            let text = if draft.is_empty() {
                request.message
            } else {
                format!("{draft}\n{}", request.message)
            };
            self.composer_input
                .update(cx, |s, cx| s.set_value(text, window, cx));
        }
        let target = self.current_composer_key();
        for file in request.images.into_iter().chain(request.files) {
            self.push_attachment_for_key(
                &target,
                MediaObject {
                    id: file.url.clone(),
                    uri: file.url.clone(),
                    url: file.url,
                    name: file.name,
                    mime_type: file.mime_type,
                    size: 0,
                    width: 0,
                    height: 0,
                },
            );
        }
        self.composer_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn steer_queued_message(&mut self, sid: String, id: usize, cx: &mut Context<Self>) {
        if self.pending_questions.contains_key(&sid) {
            return;
        }
        let Some(request) = self.message_queue.begin(&sid, id) else {
            return;
        };
        if !request.images.is_empty() || !request.files.is_empty() {
            self.message_queue.retry(&sid, id);
            self.set_banner(
                "实时引导暂不支持附件；此消息会在当前任务结束后发送",
                false,
                cx,
            );
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let sid_req = sid.clone();
        let msg_req = request.message;
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.steer_run(&sid_req, &msg_req).await })
                .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(SteerRunOutcome::Queued(steer))) => {
                    this.message_queue.remove(&sid, id);
                    if this.current_vm.session_id == sid {
                        this.follow_output = true;
                    }
                    let entry = this.pending_steers.entry(sid.clone()).or_default();
                    if !entry.iter().any(|m| m.id == steer.id) {
                        entry.push(steer);
                    }
                    if !this.running_sessions.contains(&sid) {
                        this.send_next_queued_message(sid, cx);
                    }
                    cx.notify();
                }
                Ok(Ok(SteerRunOutcome::NotRunning)) => {
                    // Preserve the original session and FIFO order if the run just ended.
                    this.message_queue.retry(&sid, id);
                    this.send_next_queued_message(sid, cx);
                }
                Ok(Err(err)) => {
                    this.message_queue.retry(&sid, id);
                    this.message_queue.pause(&sid);
                    this.set_banner(
                        format!("发送实时引导失败，消息保留在队列中：{err}"),
                        true,
                        cx,
                    );
                }
                Err(err) => {
                    this.message_queue.retry(&sid, id);
                    this.message_queue.pause(&sid);
                    this.set_banner(
                        format!("发送实时引导失败，消息保留在队列中：{err}"),
                        true,
                        cx,
                    );
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn send_next_queued_message(&mut self, sid: String, cx: &mut Context<Self>) {
        let Some(id) = self.message_queue.next(&sid) else {
            return;
        };
        self.send_queued_message(sid, id, cx);
    }

    fn send_queued_message(&mut self, sid: String, id: usize, cx: &mut Context<Self>) {
        if self.pending_questions.contains_key(&sid) {
            return;
        }
        let Some(request) = self.message_queue.begin_idle(&sid, id) else {
            return;
        };
        let rt = self.rt.clone();
        let api = self.api.clone();
        let sid_req = sid.clone();
        let mut restore = Some(request.clone());
        let (tx, rx) = async_channel::bounded::<RunStreamMessage>(256);
        self.rt.spawn(async move {
            let result = async {
                // A finish notification or session snapshot can race with a new run.
                if api.get_run_events(&sid_req, 0).await?.running {
                    let _ = tx
                        .send(RunStreamMessage::Error(ErrorView {
                            previous_model: String::new(),
                            previous_thinking_level: String::new(),
                            code: "queue_wait".into(),
                            message: String::new(),
                            retryable: true,
                        }))
                        .await;
                    return Ok(());
                }
                api.run_sse(request, tx.clone()).await
            }
            .await;
            if let Err(err) = result {
                let _ = tx
                    .send(RunStreamMessage::Error(ErrorView {
                        previous_model: String::new(),
                        previous_thinking_level: String::new(),
                        code: "queue_send_failed".into(),
                        message: format!("发送排队消息失败：{err}"),
                        retryable: true,
                    }))
                    .await;
            }
        });
        cx.spawn(async move |this, cx| {
            let mut accepted = false;
            let mut done = false;
            let mut failed = false;
            let mut waiting = false;
            while let Ok(msg) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    match msg {
                        RunStreamMessage::Session(_) if !accepted => {
                            accepted = true;
                            this.message_queue.remove(&sid, id);
                            this.running_sessions.insert(sid.clone());
                            if this.current_vm.session_id == sid {
                                this.reload_session(sid.clone(), None, cx);
                            }
                        }
                        RunStreamMessage::Done => done = true,
                        RunStreamMessage::Error(err) => {
                            failed = true;
                            if accepted && err.code == "model_switch_context_exceeded" {
                                if let Some(mut req) = restore.take() {
                                    req.chat_model = None;
                                    this.message_queue.push(req);
                                    this.running_sessions.remove(&sid);
                                }
                            }
                            waiting |= err.code == "queue_wait" || err.code == "session_busy";
                            if !waiting {
                                this.message_queue.pause(&sid);
                                this.set_banner(err.message, true, cx);
                            }
                        }
                        _ => {}
                    }
                    cx.notify();
                });
            }
            if waiting {
                let _ = rt
                    .spawn(async { tokio::time::sleep(Duration::from_millis(400)).await })
                    .await;
            }
            let _ = this.update(cx, |this, cx| {
                if !done && !failed {
                    this.message_queue.pause(&sid);
                    this.set_banner("排队消息的连接提前结束，请检查会话后继续队列", true, cx);
                }
                this.message_queue.finish_run(&sid);
                if !accepted {
                    this.message_queue.retry(&sid, id);
                }
                if (done && !failed) || waiting {
                    this.send_next_queued_message(sid, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn dispatch_message(&mut self, message: String, cx: &mut Context<Self>) {
        if self.current_vm.running
            || self.session_loading
            || self.models_loading
            || self.models_error.is_some()
            || self.models.is_empty()
        {
            return;
        }

        let mut images = Vec::new();
        let mut files = Vec::new();
        for att in self.pending_attachments.drain(..) {
            let item = AttachmentRef {
                name: att.media.name,
                mime_type: att.media.mime_type,
                url: att.media.uri,
            };
            if att.is_image {
                images.push(item);
            } else {
                files.push(item);
            }
        }

        self.dispatch_message_with_attachments(message, images, files, cx);
    }

    fn dispatch_message_with_attachments(
        &mut self,
        message: String,
        images: Vec<AttachmentRef>,
        files: Vec<AttachmentRef>,
        cx: &mut Context<Self>,
    ) {
        let session_id_opt = if self.current_vm.session_id.is_empty() {
            None
        } else {
            Some(self.current_vm.session_id.clone())
        };
        let model_opt = if session_id_opt.is_none() && !self.selected_model.is_empty() {
            Some(self.selected_model.clone())
        } else {
            None
        };

        let req = RunSSERequest {
            project_id: if self.selected_project.is_empty() {
                None
            } else {
                Some(self.selected_project.clone())
            },
            session_id: session_id_opt,
            message,
            model: model_opt,
            chat_model: self.chat_models.selection.clone(),
            images,
            files,
        };

        self.start_run_request(req, cx);
    }

    fn retry_turn(&mut self, index: usize, cx: &mut Context<Self>) {
        let sid = self.current_vm.session_id.clone();
        if self.current_vm.running
            || self.session_loading
            || sid.is_empty()
            || self.pending_questions.contains_key(&sid)
            || self.running_sessions.contains(&sid)
        {
            return;
        }
        let Some(turn) = self
            .current_vm
            .turns
            .iter()
            .take(index.saturating_add(1))
            .rev()
            .find(|turn| turn.is_user())
        else {
            return;
        };
        let images = turn
            .images
            .iter()
            .filter(|image| !image.url.is_empty())
            .map(|image| AttachmentRef {
                name: image.name.clone(),
                mime_type: image.mime_type.clone(),
                url: image.url.clone(),
            })
            .collect();
        let files = turn
            .files
            .iter()
            .map(|file| AttachmentRef {
                name: file.name.clone(),
                mime_type: file.mime_type.clone(),
                url: file.url.clone(),
            })
            .collect();
        let request = RunSSERequest {
            project_id: None,
            session_id: Some(sid),
            model: None,
            chat_model: self.chat_models.selection.clone(),
            message: turn.user_text.clone(),
            images,
            files,
        };
        self.start_run_request(request, cx);
    }

    fn start_run_request(&mut self, req: RunSSERequest, cx: &mut Context<Self>) {
        self.chat_models.dirty = false;
        self.run_notices.remove(&self.current_vm.session_id);
        self.chat_models
            .switch_back
            .remove(&self.current_vm.session_id);
        let mut restore = Some(req.clone());
        self.current_vm.running = true;
        self.follow_output = true;
        let epoch = self.view_epoch;
        self.run_stream_gen += 1;
        let stream_gen = self.run_stream_gen;
        self.banner_message = None;
        cx.notify();

        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let rt = self.rt.clone();
        let (tx, rx) = async_channel::bounded::<RunStreamMessage>(256);

        rt.spawn(async move {
            let sidecar_check = sidecar.clone();
            match tokio::task::spawn_blocking(move || sidecar_check.ensure_running()).await {
                Ok(Ok(Some(new_ep))) => api.update_endpoint(new_ep),
                Ok(Ok(None)) => api.update_endpoint(sidecar.endpoint()),
                Ok(Err(err)) => {
                    let _ = tx
                        .send(RunStreamMessage::Error(ErrorView {
 previous_model:String::new(),previous_thinking_level:String::new(),
                            code: "sidecar_unavailable".into(),
                            message: format!("本地引擎未运行且自动恢复失败：{err}"),
                            retryable: true,
                        }))
                        .await;
                    return;
                }
                Err(err) => {
                    let _ = tx
                        .send(RunStreamMessage::Error(ErrorView {
 previous_model:String::new(),previous_thinking_level:String::new(),
                            code: "sidecar_unavailable".into(),
                            message: format!("检查本地引擎状态失败：{err}"),
                            retryable: true,
                        }))
                        .await;
                    return;
                }
            }
            if let Err(err) = api.run_sse(req, tx.clone()).await {
                let err_detail = format!("{err:#}");
                let sidecar_check = sidecar.clone();
                let message = match tokio::task::spawn_blocking(move || sidecar_check.ensure_running()).await {
                    Ok(Ok(Some(new_ep))) => {
                        tracing::warn!(
                            base_url = %new_ep.base_url,
                            error = %err_detail,
                            "tukad exited during run_sse; respawned sidecar and updated endpoint"
                        );
                        api.update_endpoint(new_ep);
                        format!(
                            "本地引擎意外退出并已自动重启，请重新发送或继续当前会话（底层错误：{err_detail}）"
                        )
                    }
                    Ok(Ok(None)) => {
                        tracing::warn!(error = %err_detail, "run_sse stream failed");
                        format!("与本地引擎的流式连接中断（{err_detail}），请重试或刷新会话查看最新状态。")
                    }
                    Ok(Err(recover_err)) => {
                        tracing::error!(
                            error = %err_detail,
                            recover_error = %recover_err,
                            "run_sse failed and tukad recovery failed"
                        );
                        format!(
                            "本地引擎连接中断且自动恢复失败：{recover_err}（底层错误：{err_detail}）"
                        )
                    }
                    Err(join_err) => {
                        tracing::error!(
                            error = %err_detail,
                            join_error = %join_err,
                            "run_sse failed and sidecar check task panicked"
                        );
                        format!(
                            "与本地引擎的流式连接中断（{err_detail}；引擎状态检查失败：{join_err}）"
                        )
                    }
                };
                let _ = tx
                    .send(RunStreamMessage::Error(ErrorView {
 previous_model:String::new(),previous_thinking_level:String::new(),
                        code: "transport_error".into(),
                        message,
                        retryable: true,
                    }))
                    .await;
            }
        });

        cx.spawn(async move |this, cx| {
            let mut pending: Vec<RunStreamMessage> = Vec::new();
            let mut last_flush: Option<Instant> = None;
            let mut channel_closed = false;

            while !channel_closed || !pending.is_empty() {
                if pending.is_empty() {
                    match rx.recv().await {
                        Ok(msg) => pending.push(msg),
                        Err(_) => break,
                    }
                }
                loop {
                    match rx.try_recv() {
                        Ok(msg) => pending.push(msg),
                        Err(async_channel::TryRecvError::Empty) => break,
                        Err(async_channel::TryRecvError::Closed) => {
                            channel_closed = true;
                            break;
                        }
                    }
                }

                let has_urgent = pending.iter().any(|m| !is_coalesceable_stream_msg(m));
                let flush_due = channel_closed
                    || has_urgent
                    || last_flush.is_none_or(|t| t.elapsed() >= STREAM_UI_FLUSH_INTERVAL);

                if !flush_due {
                    let remaining = STREAM_UI_FLUSH_INTERVAL
                        .saturating_sub(last_flush.expect("checked above").elapsed());
                    let recv_fut = std::pin::pin!(rx.recv());
                    let timer_fut = std::pin::pin!(cx.background_executor().timer(remaining));
                    match futures_util::future::select(recv_fut, timer_fut).await {
                        futures_util::future::Either::Left((Ok(msg), _)) => {
                            pending.push(msg);
                            continue;
                        }
                        futures_util::future::Either::Left((Err(_), _)) => {
                            channel_closed = true;
                        }
                        futures_util::future::Either::Right((_, _)) => {}
                    }
                    loop {
                        match rx.try_recv() {
                            Ok(msg) => pending.push(msg),
                            Err(async_channel::TryRecvError::Empty) => break,
                            Err(async_channel::TryRecvError::Closed) => {
                                channel_closed = true;
                                break;
                            }
                        }
                    }
                }

                let batch = std::mem::take(&mut pending);
                last_flush = Some(Instant::now());
                let _ = this.update(cx, |this, cx| {
                    for msg in &batch {
                        if let RunStreamMessage::Error(e) = msg
                            && e.code == "model_switch_context_exceeded"
                            && let Some(mut req) = restore.take()
                            && let Some(sid) = req.session_id.clone()
                        {
                            req.chat_model = None;
                            match WorkCommand::parse(&req.message) {
                                Some(WorkCommand::Approve { note, .. }) => {
                                    req.message = note.to_owned()
                                }
                                Some(WorkCommand::Keep(_)) => req.message.clear(),
                                _ => {}
                            }
                            this.message_queue.pause(&sid);
                            this.running_sessions.remove(&sid);
                            this.chat_models.rejected.insert(sid.clone(), req);
                            this.chat_models.switch_back.insert(
                                sid.clone(),
                                ChatModel {
                                    id: e.previous_model.clone(),
                                    thinking_level: e.previous_thinking_level.clone(),
                                    ..Default::default()
                                },
                            );
                            this.run_notices.insert(sid, (e.message.clone(), false));
                        }
                    }
                    if this.view_epoch != epoch || this.run_stream_gen != stream_gen {
                        return;
                    }
                    for msg in batch {
                        match msg {
                            RunStreamMessage::Session(ev) => {
                                let title_only_update = !ev.session_id.is_empty()
                                    && this.current_vm.session_id == ev.session_id
                                    && !ev.is_new;
                                if !ev.session_id.is_empty() {
                                    if this.current_vm.session_id.is_empty() {
                                        this.composer_session = ev.session_id.clone();
                                    }
                                    this.current_vm.session_id = ev.session_id.clone();
                                    this.running_sessions.insert(ev.session_id.clone());
                                }
                                if !ev.title.is_empty() {
                                    this.current_vm.title = ev.title.clone();
                                    this.apply_session_title_locally(&ev.session_id, &ev.title);
                                }
                                if !ev.model.is_empty() {
                                    this.current_vm.model = ev.model.clone();
                                    this.selected_model = ev.model;
                                }
                                this.refresh_sessions_if_visible(cx);
                                if !title_only_update {
                                    this.refresh_workspace(cx);
                                }
                            }
                            RunStreamMessage::Event(ev) => {
                                seed_event_image_dimensions(&ev, &this.api);
                                if this.macos_permissions.supported {
                                    for part in &ev.parts {
                                        if part.part_type == "tool_result"
                                            && let Some(result) = &part.result
                                        {
                                            this.maybe_prompt_macos_permissions_for_text(
                                                &result.to_string(),
                                                cx,
                                            );
                                        }
                                    }
                                }
                                this.current_vm.apply_event(&ev);
                            }
                            RunStreamMessage::Done => {
                                this.current_vm.running = false;
                                let sid = this.current_vm.session_id.clone();
                                this.running_sessions.remove(&sid);
                                this.cancelling_sessions.remove(&sid);
                                this.pending_steers.remove(&sid);
                                if let Some(old) = this.pending_questions.remove(&sid) {
                                    this.question_drafts.remove(&old.request_id);
                                }
                                if !sid.is_empty() && !this.session_loading {
                                    this.reload_session(sid, None, cx);
                                }
                                this.refresh_sessions_if_visible(cx);
                                this.refresh_git_status_if_visible(cx);
                            }
                            RunStreamMessage::Error(err) => {
                                this.current_vm.running = false;
                                let sid = this.current_vm.session_id.clone();
                                let was_cancelled = err.code == "cancelled";
                                let stale_plan = err.code == "invalid_work_command";
                                if (stale_plan || err.code == "sidecar_unavailable")
                                    && let Some(req) = restore.as_ref()
                                    && let Some(WorkCommand::Approve { note, .. }) =
                                        WorkCommand::parse(&req.message)
                                    && !note.is_empty()
                                {
                                    this.pending_composer_insert = Some(note.to_owned());
                                }
                                this.running_sessions.remove(&sid);
                                this.cancelling_sessions.remove(&sid);
                                this.pending_steers.remove(&sid);
                                if let Some(old) = this.pending_questions.remove(&sid) {
                                    this.question_drafts.remove(&old.request_id);
                                }
                                if (was_cancelled || stale_plan)
                                    && !sid.is_empty()
                                    && !this.session_loading
                                {
                                    this.reload_session(sid, None, cx);
                                }
                                this.run_notices.insert(
                                    this.current_vm.session_id.clone(),
                                    (
                                        if was_cancelled {
                                            "任务已停止".into()
                                        } else {
                                            err.message
                                        },
                                        was_cancelled,
                                    ),
                                );
                                this.refresh_sessions_if_visible(cx);
                                this.refresh_git_status_if_visible(cx);
                            }
                        }
                    }
                    this.notify_if_visible(cx);
                });
            }
            let _ = this.update(cx, |this, cx| {
                if this.view_epoch == epoch
                    && this.run_stream_gen == stream_gen
                    && this.current_vm.running
                {
                    this.current_vm.running = false;
                    let sid = this.current_vm.session_id.clone();
                    this.running_sessions.remove(&sid);
                    this.cancelling_sessions.remove(&sid);
                    this.pending_steers.remove(&sid);
                    if !sid.is_empty() && !this.session_loading {
                        this.reload_session(sid, None, cx);
                    }
                    this.refresh_git_status_if_visible(cx);
                    this.notify_if_visible(cx);
                }
            });
        })
        .detach();
    }

    /// Computes responsive `(sidebar_width, inspector_width, agent_detail_width)` from the
    /// current viewport width so the central conversation pane always retains generous width.
    fn pane_widths(&self) -> (f32, f32, f32) {
        let vw = self.last_viewport_width.max(960.0);
        if vw >= 1440.0 {
            (276.0, 356.0, 420.0)
        } else if vw >= 1160.0 {
            (252.0, 324.0, 368.0)
        } else {
            let insp = (vw * 0.36).clamp(284.0, 324.0);
            let agent = (vw * 0.39).clamp(304.0, 356.0);
            (236.0, insp, agent)
        }
    }

    fn is_compact_viewport(&self) -> bool {
        self.last_viewport_width > 0.0 && self.last_viewport_width < 1140.0
    }

    fn open_inspector_responsive(&mut self) {
        self.inspector_visible = true;
        if self.is_compact_viewport() {
            self.sidebar_visible = false;
        }
    }

    fn toggle_inspector_responsive(&mut self) {
        let mut state = RightSidebarState {
            on_chat_page: self.active_page == ActivePage::Chat,
            compact_viewport: self.is_compact_viewport(),
            sidebar_visible: self.sidebar_visible,
            inspector_visible: self.inspector_visible,
            has_selected_agent: self.selected_agent.is_some(),
            diff_fullscreen: self.diff_fullscreen,
            has_selected_diff: !self.selected_diff_path.is_empty(),
        };
        if state.toggle() {
            self.sidebar_visible = state.sidebar_visible;
            self.inspector_visible = state.inspector_visible;
        }
    }

    fn close_inspector(&mut self) -> bool {
        let mut state = RightSidebarState {
            on_chat_page: self.active_page == ActivePage::Chat,
            compact_viewport: self.is_compact_viewport(),
            sidebar_visible: self.sidebar_visible,
            inspector_visible: self.inspector_visible,
            has_selected_agent: self.selected_agent.is_some(),
            diff_fullscreen: self.diff_fullscreen,
            has_selected_diff: !self.selected_diff_path.is_empty(),
        };
        if !state.close() {
            return false;
        }
        self.inspector_visible = false;
        self.selected_agent = None;
        self.diff_fullscreen = false;
        self.selected_diff_path.clear();
        self.selected_diff = None;
        true
    }

    fn restore_focus_after_inspector_hide(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composer_input.focus_handle(cx).is_focused(window)
            && !self.search_input.focus_handle(cx).is_focused(window)
        {
            self.focus_handle.focus(window, cx);
        }
    }

    fn toggle_sidebar_responsive(&mut self) {
        if self.sidebar_visible {
            self.sidebar_visible = false;
        } else {
            self.sidebar_visible = true;
            if self.is_compact_viewport() {
                self.inspector_visible = false;
            }
        }
    }

    fn cancel_current_run(&mut self, cx: &mut Context<Self>) {
        let sid = self.current_vm.session_id.clone();
        if sid.is_empty() {
            return;
        }
        self.message_queue.pause(&sid);
        self.cancelling_sessions.insert(sid.clone());
        self.set_banner("正在停止当前任务…", false, cx);
        let api = self.api.clone();
        let rt = self.rt.clone();
        let epoch = self.view_epoch;
        let sid_req = sid.clone();
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.cancel_run(&sid_req).await })
                .await;
            match res {
                Ok(Ok(())) => {
                    // Reconcile shortly afterwards in case the SSE stream missed
                    // the final cancelled frame so the UI can never stay stuck.
                    let api_check = { this.update(cx, |this, _| this.api.clone()).ok() };
                    if let Some(api_check) = api_check {
                        rt.spawn(async { tokio::time::sleep(Duration::from_millis(1200)).await })
                            .await
                            .ok();
                        let sid_check = sid.clone();
                        let detail = rt
                            .spawn(async move { api_check.get_session(&sid_check, None).await })
                            .await;
                        if let Ok(Ok(detail)) = detail {
                            if !detail.running {
                                let _ = this.update(cx, |this, cx| {
                                    if this.view_epoch == epoch
                                        && this.current_vm.session_id == sid
                                        && this.current_vm.running
                                    {
                                        this.current_vm.running = false;
                                        this.running_sessions.remove(&sid);
                                        this.cancelling_sessions.remove(&sid);
                                        this.pending_steers.remove(&sid);
                                        this.reload_session(sid.clone(), None, cx);
                                        this.run_notices
                                            .insert(sid.clone(), ("任务已停止".into(), true));
                                        cx.notify();
                                    }
                                });
                            }
                        }
                    }
                }
                Ok(Err(err)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.cancelling_sessions.remove(&sid);
                        this.set_banner(format!("停止任务失败：{err}"), true, cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        this.cancelling_sessions.remove(&sid);
                        this.set_banner(format!("停止任务失败：{err}"), true, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.permission_guide_open && !window.has_active_dialog(cx) {
            self.dismiss_permission_guide(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.image_viewer.is_none() && self.pending_viewer_open.is_some() {
            self.cancel_pending_viewer_open();
            self.viewer_image_cache
                .update(cx, |cache, cx| cache.clear(window, cx));
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.active_page == ActivePage::Settings
            && self.settings_tab == SettingsTab::Memory
            && !window.has_active_dialog(cx)
            && self.image_viewer.is_none()
            && self.memory_workspace.is_editing()
        {
            self.cancel_memory_edit(window, cx);
            cx.stop_propagation();
            return;
        }
        let action = escape_action(
            self.image_viewer.is_some() || window.has_active_dialog(cx),
            self.diff_fullscreen || self.search_visible || self.active_page != ActivePage::Chat,
            TextSelection::has_selection(window, cx),
            false,
            self.pending_questions
                .contains_key(&self.current_vm.session_id),
            self.current_vm.running,
        );
        match action {
            EscapeAction::Overlay if self.image_viewer.is_some() => {
                self.close_image_viewer(window, cx)
            }
            EscapeAction::Overlay => window.close_dialog(cx),
            EscapeAction::Page if self.diff_fullscreen => self.diff_fullscreen = false,
            EscapeAction::Page if self.search_visible => {
                self.search_visible = false;
                self.search_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.task_lists.remove(&TaskListScope::Search);
                self.refresh_sessions(cx);
                self.focus_handle.focus(window, cx);
            }
            EscapeAction::Page => self.return_to_chat(window, cx),
            EscapeAction::Selection => TextSelection::clear(window, cx),
            EscapeAction::Inspector => {
                self.close_inspector();
                self.restore_focus_after_inspector_hide(window, cx);
            }
            EscapeAction::Question => self.focus_handle.focus(window, cx),
            EscapeAction::Stop => self.cancel_current_run(cx),
            EscapeAction::None => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn sync_question_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_page != ActivePage::Chat || self.session_loading || self.diff_fullscreen {
            self.active_question_focus = None;
            return;
        }
        let Some(pending) = self
            .pending_questions
            .get(&self.current_vm.session_id)
            .cloned()
        else {
            self.active_question_focus = None;
            return;
        };
        let needs_focus = self.active_question_focus.as_ref() != Some(&pending.request_id)
            && self.image_viewer.is_none()
            && !window.has_active_dialog(cx);
        if self.question_drafts.contains_key(&pending.request_id) {
            if needs_focus {
                self.active_question_focus = Some(pending.request_id);
                self.focus_question(window, cx);
            }
            return;
        }
        let total = pending.questions.len();
        let mut custom_inputs = HashMap::with_capacity(total);
        let mut subscriptions = Vec::with_capacity(total);

        for q in &pending.questions {
            let placeholder = if !q.placeholder.trim().is_empty() {
                q.placeholder.clone()
            } else if q.options.is_empty() {
                "输入你的回答…".to_string()
            } else {
                "其他 / 补充说明（可选）…".to_string()
            };
            let input_entity = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let request_id = pending.request_id.clone();
            let sub = cx.subscribe_in(
                &input_entity,
                window,
                move |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        shift: false,
                        secondary,
                    } if this.active_question_focus.as_ref() == Some(&request_id) => {
                        this.advance_question(*secondary, cx);
                    }
                    _ => {}
                },
            );
            subscriptions.push(sub);
            custom_inputs.insert(q.id.clone(), input_entity);
        }

        self.question_drafts.insert(
            pending.request_id.clone(),
            QuestionDraft {
                active_index: 0,
                selections: HashMap::new(),
                custom_inputs,
                _subscriptions: subscriptions,
                submitting: false,
            },
        );
        if needs_focus {
            self.active_question_focus = Some(pending.request_id);
            self.focus_question(window, cx);
        }
    }

    fn focus_question(&self, window: &mut Window, cx: &mut App) {
        let text_focus = self
            .pending_questions
            .get(&self.current_vm.session_id)
            .and_then(|pending| {
                let draft = self.question_drafts.get(&pending.request_id)?;
                let question = pending.questions.get(draft.active_index)?;
                if draft.submitting || !question.options.is_empty() {
                    return None;
                }
                draft
                    .custom_inputs
                    .get(&question.id)
                    .map(|input| input.focus_handle(cx))
            });
        text_focus
            .as_ref()
            .unwrap_or(&self.question_focus)
            .focus(window, cx);
    }

    fn advance_question(&mut self, submit: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_questions.get(&self.current_vm.session_id) else {
            return;
        };
        let Some(draft) = self.question_drafts.get(&pending.request_id) else {
            return;
        };
        if draft.submitting {
            return;
        }
        if submit || draft.active_index + 1 >= pending.questions.len() {
            self.submit_current_question(cx);
        } else {
            self.select_question_tab(draft.active_index + 1, cx);
        }
    }

    fn select_question_tab(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_questions.get(&self.current_vm.session_id) else {
            return;
        };
        if let Some(draft) = self.question_drafts.get_mut(&pending.request_id) {
            if !draft.submitting && idx < pending.questions.len() {
                draft.active_index = idx;
                self.active_question_focus = None;
                cx.notify();
            }
        }
    }

    fn toggle_question_option(
        &mut self,
        question_id: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self
            .pending_questions
            .get(&self.current_vm.session_id)
            .cloned()
        else {
            return;
        };
        let Some(question) = pending.questions.iter().find(|q| q.id == question_id) else {
            return;
        };
        if let Some(draft) = self.question_drafts.get_mut(&pending.request_id) {
            if draft.submitting {
                return;
            }
            draft.toggle_option(question, &label);
            cx.notify();
        }
    }

    fn submit_current_question(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self
            .pending_questions
            .get(&self.current_vm.session_id)
            .cloned()
        else {
            return;
        };
        let Some(draft) = self.question_drafts.get(&pending.request_id) else {
            return;
        };
        if !draft.can_submit(&pending, cx) {
            return;
        }
        let answers = draft.build_answers(&pending, cx);
        if answers.is_empty() {
            return;
        }
        if let Some(draft_mut) = self.question_drafts.get_mut(&pending.request_id) {
            draft_mut.submitting = true;
        }
        cx.notify();

        let sid = pending.session_id.clone();
        let req_id = pending.request_id.clone();
        let api = self.api.clone();
        let rt = self.rt.clone();
        let payload = AnswerQuestionRequest {
            status: "answered".into(),
            answers,
            reason: String::new(),
        };
        cx.spawn(async move |this, cx| {
            let sid_call = sid.clone();
            let req_call = req_id.clone();
            let res = rt
                .spawn(async move { api.answer_question(&sid_call, &req_call, payload).await })
                .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(())) => {
                    if this
                        .pending_questions
                        .get(&sid)
                        .map(|q| q.request_id == req_id)
                        .unwrap_or(false)
                    {
                        this.pending_questions.remove(&sid);
                    }
                    this.question_drafts.remove(&req_id);
                    cx.notify();
                }
                Ok(Err(err)) => {
                    if let Some(draft) = this.question_drafts.get_mut(&req_id) {
                        draft.submitting = false;
                    }
                    this.set_banner(format!("提交回复失败：{err}"), true, cx);
                }
                Err(err) => {
                    if let Some(draft) = this.question_drafts.get_mut(&req_id) {
                        draft.submitting = false;
                    }
                    this.set_banner(format!("提交回复失败：{err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn dismiss_current_question(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self
            .pending_questions
            .get(&self.current_vm.session_id)
            .cloned()
        else {
            return;
        };
        if let Some(draft_mut) = self.question_drafts.get_mut(&pending.request_id) {
            if draft_mut.submitting {
                return;
            }
            draft_mut.submitting = true;
        }
        cx.notify();

        let sid = pending.session_id.clone();
        let req_id = pending.request_id.clone();
        let api = self.api.clone();
        let rt = self.rt.clone();
        let payload = AnswerQuestionRequest {
            status: "dismissed".into(),
            answers: Vec::new(),
            reason: "用户选择跳过，由 Agent 自行决定并继续".into(),
        };
        cx.spawn(async move |this, cx| {
            let sid_call = sid.clone();
            let req_call = req_id.clone();
            let res = rt
                .spawn(async move { api.answer_question(&sid_call, &req_call, payload).await })
                .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(())) => {
                    if this
                        .pending_questions
                        .get(&sid)
                        .map(|q| q.request_id == req_id)
                        .unwrap_or(false)
                    {
                        this.pending_questions.remove(&sid);
                    }
                    this.question_drafts.remove(&req_id);
                    cx.notify();
                }
                Ok(Err(err)) => {
                    if let Some(draft) = this.question_drafts.get_mut(&req_id) {
                        draft.submitting = false;
                    }
                    this.set_banner(format!("跳过提问失败：{err}"), true, cx);
                }
                Err(err) => {
                    if let Some(draft) = this.question_drafts.get_mut(&req_id) {
                        draft.submitting = false;
                    }
                    this.set_banner(format!("跳过提问失败：{err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn current_composer_key(&self) -> String {
        if self.current_vm.session_id.is_empty() {
            format!("project:{}", self.selected_project)
        } else {
            self.current_vm.session_id.clone()
        }
    }

    fn push_attachment_for_key(&mut self, target_key: &str, media: MediaObject) {
        let is_image = media.mime_type.starts_with("image/");
        let attachment = PendingAttachment { media, is_image };
        if self.composer_session == target_key {
            self.pending_attachments.push(attachment);
        } else {
            self.drafts
                .entry(target_key.to_string())
                .or_default()
                .1
                .push(attachment);
        }
    }

    fn handle_clipboard_paste(
        &mut self,
        item: Option<&ClipboardItem>,
        cx: &mut Context<Self>,
    ) -> bool {
        match resolve_clipboard_paste(item) {
            ClipboardPasteOutcome::Images(PastedImagePayload::Bytes {
                bytes,
                mime_type,
                extension,
            }) => {
                self.pasted_image_seq += 1;
                let filename = next_pasted_image_name(self.pasted_image_seq, extension);
                self.upload_pasted_image_bytes(bytes, filename, mime_type, cx);
                true
            }
            ClipboardPasteOutcome::Images(PastedImagePayload::Files(paths)) => {
                self.import_pasted_image_paths(paths, cx);
                true
            }
            ClipboardPasteOutcome::UnsupportedImageFormat(_) => {
                self.set_banner(
                    "暂不支持粘贴该图片格式，仅支持 PNG、JPEG、WebP、GIF、BMP 或 TIFF",
                    true,
                    cx,
                );
                true
            }
            ClipboardPasteOutcome::PassThroughText => false,
        }
    }

    fn upload_pasted_image_bytes(
        &mut self,
        bytes: Vec<u8>,
        filename: String,
        mime_type: &'static str,
        cx: &mut Context<Self>,
    ) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        let target_key = self.current_composer_key();
        self.uploading_attachments += 1;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move { api.upload_media_bytes(bytes, &filename, mime_type).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.uploading_attachments = this.uploading_attachments.saturating_sub(1);
                match res {
                    Ok(Ok(media)) => {
                        this.push_attachment_for_key(&target_key, media);
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("图片粘贴失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("图片粘贴失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_pasted_image_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let target_key = self.current_composer_key();
        let count = paths.len();
        self.uploading_attachments += count;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let results = rt
                .spawn(async move {
                    let mut out = Vec::with_capacity(paths.len());
                    for path in paths {
                        out.push(api.import_local_media(&path).await);
                    }
                    out
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.uploading_attachments = this.uploading_attachments.saturating_sub(count);
                match results {
                    Ok(items) => {
                        let mut first_err = None;
                        for res in items {
                            match res {
                                Ok(media) => this.push_attachment_for_key(&target_key, media),
                                Err(err) => {
                                    if first_err.is_none() {
                                        first_err = Some(err);
                                    }
                                }
                            }
                        }
                        if let Some(err) = first_err {
                            this.set_banner(format!("图片粘贴失败：{err}"), true, cx);
                        }
                    }
                    Err(err) => {
                        this.set_banner(format!("图片粘贴失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_attachment(&mut self, cx: &mut Context<Self>) {
        let rt = self.rt.clone();
        let target = self.current_composer_key();
        cx.spawn(async move |this, cx| {
            let paths = rt
                .spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("选择本地图片或文档")
                        .pick_files()
                })
                .await
                .ok()
                .flatten();
            let _ = this.update(cx, |this, cx| {
                if let Some(paths) = paths {
                    this.import_attachments(paths, target, cx);
                } else {
                    this.attachment_focus = Some(target);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn import_attachments(&mut self, paths: Vec<PathBuf>, target: String, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        self.uploading_attachments += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let mut imported = Vec::new();
                    let mut errors = Vec::new();
                    for path in paths {
                        match api.import_local_media(&path).await {
                            Ok(media) => imported.push(media),
                            Err(err) => errors.push(format!("{}：{err}", path.display())),
                        }
                    }
                    (imported, errors)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.uploading_attachments = this.uploading_attachments.saturating_sub(1);
                match result {
                    Ok((items, errors)) => {
                        for media in items {
                            this.push_attachment_for_key(&target, media);
                        }
                        if !errors.is_empty() {
                            this.set_banner(
                                format!("附件导入失败：{}", errors.join("；")),
                                true,
                                cx,
                            );
                        }
                    }
                    Err(err) => this.set_banner(format!("附件导入失败：{err}"), true, cx),
                }
                this.attachment_focus = Some(target);
                cx.notify();
            });
        })
        .detach();
    }

    fn rename_session(
        &mut self,
        sid: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.deleting_sessions.contains(&sid) {
            return;
        }
        cx.notify();
        let entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
            window.open_alert_dialog(cx, move |alert, _, _| {
                let field = input.clone();
                let entity = entity.clone();
                let sid = sid.clone();
                alert
                    .title("重命名对话")
                    .child(Input::new(&input).aria_label("对话名称"))
                    .confirm()
                    .ok_text("保存")
                    .cancel_text("取消")
                    .on_ok(move |_, _, cx| {
                        let name = field.read(cx).value().trim().to_owned();
                        if name.is_empty() {
                            return false;
                        }
                        let sid = sid.clone();
                        let _ = entity.update(cx, |this, cx| {
                            let api = this.api.clone();
                            let rt = this.rt.clone();
                            cx.spawn(async move |this, cx| {
                                let updated_name = name.clone();
                                let result = rt
                                    .spawn(async move {
                                        api.rename_session(&sid, &name).await.map(|_| sid)
                                    })
                                    .await;
                                let _ = this.update(cx, |this, cx| match result {
                                    Ok(Ok(sid)) => {
                                        if this.current_vm.session_id == sid {
                                            this.current_vm.title = updated_name;
                                        }
                                        this.refresh_sessions(cx);
                                        this.set_banner("对话已重命名", false, cx);
                                    }
                                    Ok(Err(err)) => {
                                        this.set_banner(format!("重命名失败：{err}"), true, cx)
                                    }
                                    Err(err) => {
                                        this.set_banner(format!("重命名失败：{err}"), true, cx)
                                    }
                                });
                            })
                            .detach();
                        });
                        true
                    })
            });
        });
    }

    fn copy_session_id(&mut self, session_id: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(session_id.clone()));
        self.set_banner(format!("已复制会话 ID：{session_id}"), false, cx);
    }

    fn export_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let md = match rt
                .spawn(async move { api.export_session_markdown(&session_id).await })
                .await
            {
                Ok(Ok(md)) => md,
                Ok(Err(err)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.set_banner(format!("导出失败：{err}"), true, cx)
                    });
                    return;
                }
                Err(_) => return,
            };
            let dest = rt
                .spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("导出会话为 Markdown")
                        .set_file_name("tuka-conversation.md")
                        .save_file()
                })
                .await
                .ok()
                .flatten();
            if let Some(path) = dest {
                if let Err(err) = std::fs::write(&path, md) {
                    let _ = this.update(cx, |this, cx| {
                        this.set_banner(format!("写入文件失败：{err}"), true, cx)
                    });
                } else {
                    let _ = this.update(cx, |this, cx| {
                        this.set_banner(format!("已导出到 {}", path.display()), false, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn default_use_openai_oauth(&self) -> bool {
        if self.settings.openai.auth_mode.is_empty()
            && let Some(model) = self.chat_models.defaults.get("openai")
        {
            return model.catalog_provider == "openaiOAuth";
        }
        default_use_openai_oauth(&self.settings)
    }

    fn default_use_google_ai_studio(&self) -> bool {
        if let Some(model) = self.chat_models.defaults.get("gemini") {
            return model.catalog_provider == "googleAiStudio";
        }
        default_use_google_ai_studio(&self.settings)
    }

    fn restart_sidecar_for_openai_oauth(&mut self, cx: &mut Context<Self>) {
        if self.settings_saving {
            return;
        }
        let sidecar = self.sidecar.clone();
        let api = self.api.clone();
        let rt = self.rt.clone();
        let handle = self.window_handle;
        self.set_banner(
            "ChatGPT 订阅授权成功，正在重启本地引擎启用 OpenAI…",
            false,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let new_ep = tokio::task::spawn_blocking(move || sidecar.restart()).await??;
                    api.update_endpoint(new_ep);
                    let updated = api.get_settings().await.ok();
                    Ok::<_, anyhow::Error>(updated)
                })
                .await;
            let mut should_refresh_window = false;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(updated)) => {
                    if let Some(settings) = updated {
                        this.settings = settings;
                    }
                    this.refresh_models(cx);
                    should_refresh_window = true;
                    this.set_banner("ChatGPT 订阅授权成功，OpenAI 已就绪", false, cx);
                    cx.notify();
                }
                Ok(Err(err)) => {
                    this.set_banner(format!("重启本地引擎失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("重启本地引擎失败：{err}"), true, cx);
                }
            });
            if should_refresh_window {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.refresh_settings_and_feishu(window, cx);
                    });
                });
            }
        })
        .detach();
    }

    fn start_openai_oauth(
        &mut self,
        add_account: bool,
        account_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.openai_oauth_busy {
            return;
        }
        self.openai_oauth_busy = true;
        cx.notify();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    api.start_openai_oauth(add_account, account_id.as_deref())
                        .await
                })
                .await;
            let _ = this.update_in(cx, |this, _window, cx| {
                this.openai_oauth_busy = false;
                match res {
                    Ok(Ok(started)) => {
                        let has_existing = !started.status.accounts.is_empty();
                        this.settings.open_ai_oauth = Some(started.status);
                        this.openai_oauth_authorize_url = Some(started.authorize_url.clone());
                        if !started.authorize_url.is_empty() {
                            cx.open_url(&started.authorize_url);
                        }
                        this.set_banner(
                            if add_account && has_existing {
                                "已在系统浏览器打开 ChatGPT 登录页以添加新账号（也可复制链接到其他浏览器完成登录）"
                            } else {
                                "已在系统浏览器打开 ChatGPT 登录页，请在浏览器中完成授权"
                            },
                            false,
                            cx,
                        );
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("发起 ChatGPT 登录失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("发起 ChatGPT 登录失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn switch_openai_oauth_account(
        &mut self,
        account_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.openai_oauth_busy || account_id.trim().is_empty() {
            return;
        }
        self.openai_oauth_busy = true;
        cx.notify();
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let (status, restart_required) =
                        api.switch_openai_oauth_account(&account_id).await?;
                    if restart_required {
                        let new_ep =
                            tokio::task::spawn_blocking(move || sidecar.restart()).await??;
                        api.update_endpoint(new_ep);
                    }
                    Ok::<_, anyhow::Error>((status, restart_required))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.openai_oauth_busy = false;
                match res {
                    Ok(Ok((status, restarted))) => {
                        let label = if !status.email.trim().is_empty() {
                            status.email.trim().to_string()
                        } else if !status.name.trim().is_empty() {
                            status.name.trim().to_string()
                        } else {
                            "ChatGPT 账号".to_string()
                        };
                        let ready =
                            status.connected && status.plan_usage_granted && !status.needs_reauth;
                        this.set_oauth_status(status);
                        if ready {
                            this.settings.openai.auth_mode = "chatgpt_oauth".to_string();
                            this.openai_oauth_mode_draft = None;
                        }
                        if restarted {
                            this.refresh_models(cx);
                            this.refresh_settings_and_feishu(window, cx);
                            this.set_banner(
                                format!("已切换 ChatGPT 账号至 {label}，本地引擎已重启"),
                                false,
                                cx,
                            );
                        } else {
                            this.set_banner(format!("已切换 ChatGPT 账号至 {label}"), false, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("切换 ChatGPT 账号失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("切换 ChatGPT 账号失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_openai_oauth(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.openai_oauth_busy {
            return;
        }
        self.openai_oauth_busy = true;
        cx.notify();
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move { api.cancel_openai_oauth().await })
                .await;
            let _ = this.update_in(cx, |this, _window, cx| {
                this.openai_oauth_busy = false;
                this.openai_oauth_authorize_url = None;
                match res {
                    Ok(Ok(status)) => {
                        this.set_oauth_status(status);
                        this.set_banner("已取消 ChatGPT 登录授权", false, cx);
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("取消登录失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("取消登录失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn logout_openai_oauth(
        &mut self,
        account_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.openai_oauth_busy {
            return;
        }
        self.openai_oauth_busy = true;
        cx.notify();
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    let (status, restart_required) = api
                        .logout_openai_oauth(account_id.as_deref(), false)
                        .await?;
                    if restart_required {
                        let new_ep =
                            tokio::task::spawn_blocking(move || sidecar.restart()).await??;
                        api.update_endpoint(new_ep);
                    }
                    Ok::<_, anyhow::Error>((status, restart_required))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.openai_oauth_busy = false;
                this.openai_oauth_authorize_url = None;
                match res {
                    Ok(Ok((status, restarted))) => {
                        let remaining_active = if status.connected {
                            if !status.email.trim().is_empty() {
                                Some(status.email.trim().to_string())
                            } else if !status.name.trim().is_empty() {
                                Some(status.name.trim().to_string())
                            } else {
                                Some("其他 ChatGPT 账号".to_string())
                            }
                        } else {
                            None
                        };
                        this.set_oauth_status(status);
                        if restarted {
                            this.refresh_models(cx);
                            this.refresh_settings_and_feishu(window, cx);
                            this.set_banner("已退出 ChatGPT 订阅登录，本地引擎已重启", false, cx);
                        } else if let Some(next_label) = remaining_active {
                            this.set_banner(
                                format!("已退出该 ChatGPT 账号，当前使用：{next_label}"),
                                false,
                                cx,
                            );
                        } else {
                            this.set_banner("已退出 ChatGPT 订阅登录", false, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        this.set_banner(format!("退出 ChatGPT 登录失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.set_banner(format!("退出 ChatGPT 登录失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_oauth_status(&mut self, status: OpenAiOAuthStatus) {
        if self.settings.open_ai_oauth.as_ref().map(|s| &s.active_account_id)
            != Some(&status.active_account_id)
        {
            self.settings_inputs.pickers.remove("openaiOAuth");
            self.chat_models.invalidate("openaiOAuth");
        }
        self.settings.open_ai_oauth = Some(status);
    }

    fn model_sources(&self) -> [&'static str; 4] {
        active_model_sources(
            self.openai_oauth_mode_draft
                .unwrap_or_else(|| self.default_use_openai_oauth()),
            self.gemini_mode_draft
                .unwrap_or_else(|| self.default_use_google_ai_studio()),
        )
    }

    fn model_settings_dirty(&self, cx: &App) -> bool {
        let sources = self.model_sources();
        self.settings_inputs.models_dirty(
            &self.settings,
            sources[1] == "openaiOAuth",
            sources[3] == "googleAiStudio",
            &self.keys_to_clear,
            cx,
        ) || self.gemini_mode_draft.is_some()
            || self.openai_oauth_mode_draft.is_some()
    }

    fn prefill_provider_models(&mut self, cx: &mut Context<Self>) {
        self.sync_chat_catalogs(cx);
        for source in self
            .model_sources()
            .into_iter()
            .filter(|source| *source != "deepseek")
        {
            if self
                .settings_inputs
                .pickers
                .get(source)
                .is_none_or(|picker| picker.catalog.is_none() && picker.error.is_none())
                && !self.chat_models.workers.contains_key(source)
                && self.settings_inputs.will_be_configured(
                    source,
                    &self.settings,
                    &self.keys_to_clear,
                    false,
                    cx,
                )
                && !self
                    .settings_inputs
                    .provider_connection_dirty(source, &self.settings, cx)
            {
                self.fetch_provider_models(source, true, cx);
            }
        }
    }

    fn fetch_provider_models(
        &mut self,
        provider: &'static str,
        prefer_cache: bool,
        cx: &mut Context<Self>,
    ) {
        let inputs = &mut self.settings_inputs;
        let connection = inputs.provider_connection_id(provider, &self.settings, cx);
        let key = inputs.provider_key(provider, cx).trim().to_owned();
        let patch = inputs.provider_patch(provider, &self.settings, &self.keys_to_clear, cx);
        let base_url = patch
            .get("baseUrl")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let picker = inputs.pickers.entry(provider).or_default();
        if picker.pending.is_some() {
            return;
        }
        if (connection.is_some() && key.is_empty())
            || (key.is_empty() && self.keys_to_clear.contains(provider))
            || base_url.as_deref() == Some("")
        {
            if !prefer_cache {
                picker.error = Some("请先保存连接设置（或填写新 API Key）再拉取模型".into());
                cx.notify();
            }
            return;
        }
        inputs.catalog_generation += 1;
        let generation = inputs.catalog_generation;
        picker.pending = Some(generation);
        picker.error = None;
        let api = self.api.clone();
        let task = self.rt.spawn(async move {
            api.discover_models(provider, &key, base_url.as_deref(), prefer_cache)
                .await
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let current_connection =
                    this.settings_inputs
                        .provider_connection_id(provider, &this.settings, cx);
                let Some(picker) = this.settings_inputs.pickers.get_mut(provider) else {
                    return;
                };
                if picker.pending != Some(generation) {
                    return;
                }
                picker.pending = None;
                if connection == current_connection {
                    match result {
                        Ok(Ok(catalog)) => {
                            let catalog = Arc::new(catalog);
                            if let Some(connection) = connection {
                                picker.preview = Some((connection, catalog));
                            } else {
                                picker.catalog = Some(catalog.clone());
                                if this.chat_models.workers.contains_key(provider) {
                                    this.chat_models.failed.remove(provider);
                                    this.chat_models
                                        .catalogs
                                        .insert(provider.to_owned(), catalog);
                                }
                            }
                        }
                        Ok(Err(err)) if !prefer_cache => picker.error = Some(err.to_string()),
                        Err(_) if !prefer_cache => picker.error = Some("模型列表请求已中止".into()),
                        _ => {}
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save_default_model_fast(&mut self, dm: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_saving {
            return;
        }
        if dm == self.default_model {
            self.default_model_draft = None;
        } else if self.models.contains(&dm) && !self.model_settings_dirty(cx) {
            self.apply_settings_update(json!({"defaultModel": dm}), window, cx);
        } else {
            self.default_model_draft = Some(dm);
        }
        cx.notify();
    }

    fn save_models_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_model_changes = self.model_settings_dirty(cx) || self.default_model_draft.is_some();
        let context_dirty = self.settings_inputs.context_dirty(&self.settings, cx);
        if !has_model_changes && context_dirty {
            self.save_idle_compaction_settings(None, window, cx);
            return;
        }
        let sources = self.model_sources();
        let inputs = &self.settings_inputs;
        let providers = ["deepseek", "openai", "grok", "gemini"];
        let available = std::array::from_fn::<_, 4, _>(|index| {
            let source = sources[index];
            let running = self
                .chat_models
                .defaults
                .get(providers[index])
                .is_some_and(|model| model.catalog_provider == source);
            inputs.will_be_configured(source, &self.settings, &self.keys_to_clear, running, cx)
        });
        if self.gemini_mode_draft == Some(true) && !available[3] {
            self.set_banner("请先填写 Google AI Studio API Key", true, cx);
            return;
        }
        let mut provider_changes = serde_json::Map::new();
        for source in MODEL_SOURCES {
            let mut patch = inputs.provider_patch(source, &self.settings, &self.keys_to_clear, cx);
            let oauth = source == "openaiOAuth";
            if !sources.contains(&source) {
                patch.remove(if oauth {
                    "oauthThinkingLevel"
                } else {
                    "thinkingLevel"
                });
            }
            if !patch.is_empty() {
                let entry = provider_changes
                    .entry(if oauth { "openai" } else { source })
                    .or_insert_with(|| json!({}));
                entry.as_object_mut().unwrap().extend(patch);
            }
        }
        let mut payload = serde_json::Value::Object(provider_changes);
        if let Some(use_oauth) = self.openai_oauth_mode_draft {
            if payload.get("openai").is_none() {
                payload["openai"] = json!({});
            }
            payload["openai"]["authMode"] = json!(if use_oauth {
                "chatgpt_oauth"
            } else {
                "api_key"
            });
        }
        if let Some(use_studio) = self.gemini_mode_draft.or_else(|| {
            (sources[3] == "googleAiStudio"
                && !self.settings.use_google_ai_studio
                && payload.get("googleAiStudio").is_some())
            .then_some(true)
        }) {
            payload["useGoogleAiStudio"] = json!(use_studio);
        }
        let wanted = self
            .default_model_draft
            .as_deref()
            .unwrap_or(&self.default_model);
        let fallback = providers
            .iter()
            .position(|provider| *provider == wanted)
            .filter(|index| !available[*index])
            .and_then(|_| {
                providers
                    .into_iter()
                    .zip(available)
                    .find_map(|(provider, configured)| configured.then_some(provider))
            });
        if let Some(default) = fallback {
            payload["defaultModel"] = json!(default);
        } else if let Some(default) = &self.default_model_draft {
            if !providers
                .into_iter()
                .zip(available)
                .any(|(provider, configured)| provider == default && configured)
            {
                self.set_banner("请先配置默认模型凭据", true, cx);
                return;
            }
            payload["defaultModel"] = json!(default);
        }
        let provider_changes = payload
            .as_object()
            .is_some_and(|fields| fields.keys().any(|key| key != "defaultModel"));
        if has_model_changes && context_dirty {
            let minutes = self
                .settings_inputs
                .idle_compaction_minutes
                .read(cx)
                .value();
            let min_tokens = self
                .settings_inputs
                .idle_compaction_min_tokens
                .read(cx)
                .value();
            let (minutes, min_tokens) =
                match parse_idle_compaction_parameters(minutes.as_ref(), min_tokens.as_ref()) {
                    Ok(parameters) => parameters,
                    Err(message) => {
                        self.set_banner(message, true, cx);
                        return;
                    }
                };
            payload["context"] = json!({
                "idleCompactionEnabled": self.settings.context.idle_compaction_enabled,
                "idleCompactionMinutes": minutes,
                "idleCompactionMinTokens": min_tokens,
            });
        }
        if payload.as_object().is_some_and(|fields| fields.is_empty()) {
            self.set_banner("当前没有未保存的模型配置修改", false, cx);
            return;
        }
        if provider_changes && (self.current_vm.running || !self.running_sessions.is_empty()) {
            let entity = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let entity = entity.clone();
                let payload = payload.clone();
                alert
                    .title("保存模型设置？")
                    .description("修改模型或密钥可能重启本地引擎，并中断正在运行的任务。")
                    .confirm()
                    .ok_text("保存设置")
                    .cancel_text("继续编辑")
                    .on_ok(move |_, window, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.apply_settings_update(payload.clone(), window, cx)
                        });
                        true
                    })
            });
        } else {
            self.apply_settings_update(payload, window, cx);
        }
    }

    fn save_idle_compaction_settings(
        &mut self,
        enabled_override: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if enabled_override == Some(false) {
            let payload = json!({
                "context": {
                    "idleCompactionEnabled": false,
                }
            });
            self.apply_settings_update(payload, window, cx);
            return;
        }
        let minutes = self
            .settings_inputs
            .idle_compaction_minutes
            .read(cx)
            .value();
        let min_tokens = self
            .settings_inputs
            .idle_compaction_min_tokens
            .read(cx)
            .value();
        let (minutes, min_tokens) =
            match parse_idle_compaction_parameters(minutes.as_ref(), min_tokens.as_ref()) {
                Ok(parameters) => parameters,
                Err(message) => {
                    self.set_banner(message, true, cx);
                    return;
                }
            };
        let enabled = enabled_override.unwrap_or(self.settings.context.idle_compaction_enabled);
        let payload = json!({
            "context": {
                "idleCompactionEnabled": enabled,
                "idleCompactionMinutes": minutes,
                "idleCompactionMinTokens": min_tokens,
            }
        });
        self.apply_settings_update(payload, window, cx);
    }

    fn save_feishu_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let groups: Vec<String> = self
            .settings_inputs
            .feishu_allowed_groups
            .read(cx)
            .value()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let payload = json!({
            "feishu": {
                "appId": self.settings_inputs.feishu_app_id.read(cx).value().to_string(),
                "appSecret": self.settings_inputs.feishu_app_secret.read(cx).value().to_string(),
                "allowUnboundDm": self.allow_unbound_dm_draft,
                "allowedGroupChatIds": groups,
                "hasAllowedGroups": true,
            }
        });
        self.apply_settings_update(payload, window, cx);
    }

    fn save_remote_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let addr = self
            .settings_inputs
            .remote_addr
            .read(cx)
            .value()
            .trim()
            .to_string();
        let public_base_url = self
            .settings_inputs
            .remote_public_url
            .read(cx)
            .value()
            .trim()
            .to_string();
        let origins: Vec<String> = self
            .settings_inputs
            .remote_allowed_origins
            .read(cx)
            .value()
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let payload = json!({
            "remoteAccess": {
                "enabled": self.remote_enabled_draft,
                "addr": addr,
                "publicBaseUrl": public_base_url,
                "allowedOrigins": origins,
                "hasAllowedOrigins": true,
            }
        });
        self.apply_settings_update(payload, window, cx);
    }

    fn fetch_remote_pairing(&mut self, rotate: bool, window: &mut Window, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = rt
                .spawn(async move {
                    if rotate {
                        api.rotate_remote_token().await
                    } else {
                        api.reveal_remote_token().await
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match res {
                Ok(Ok(info)) => {
                    let qr = encode_qr(&info.connect_url).map(|m| m.to_gpui_image(5));
                    this.remote_revealed = Some(info);
                    this.remote_qr_image = qr;
                    this.refresh_settings_and_feishu(window, cx);
                    this.set_banner(
                        if rotate {
                            "已重置远程访问 Token，旧设备将立即失效"
                        } else {
                            "已生成配对二维码"
                        },
                        false,
                        cx,
                    );
                }
                Ok(Err(err)) => {
                    this.set_banner(format!("获取远程凭据失败：{err}"), true, cx);
                }
                Err(err) => {
                    this.set_banner(format!("获取远程凭据失败：{err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn apply_settings_update(
        &mut self,
        payload: serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_saving {
            return;
        }
        let default_changed = payload.get("defaultModel").is_some();
        let openai = payload.get("openai");
        let openai_patch = openai.and_then(serde_json::Value::as_object);
        let openai_mode_changed = openai.is_some_and(|patch| patch.get("authMode").is_some());
        let gemini_mode_changed = payload.get("useGoogleAiStudio").is_some();
        let saved_sources: Vec<_> = [
            ("deepseek", payload.get("deepseek").is_some()),
            (
                "openai",
                openai_patch.is_some_and(|fields| {
                    fields
                        .keys()
                        .any(|key| key != "authMode" && !key.starts_with("oauth"))
                }),
            ),
            (
                "openaiOAuth",
                openai_patch
                    .is_some_and(|fields| fields.keys().any(|key| key.starts_with("oauth"))),
            ),
            ("grok", payload.get("grok").is_some()),
            ("gemini", payload.get("gemini").is_some()),
            ("googleAiStudio", payload.get("googleAiStudio").is_some()),
        ]
        .into_iter()
        .filter_map(|(source, saved)| saved.then_some(source))
        .collect();
        let saved_models = !saved_sources.is_empty() || openai_mode_changed || gemini_mode_changed;
        let default_only =
            default_changed && payload.as_object().is_some_and(|fields| fields.len() == 1);
        let fallback_default = default_changed
            && saved_models
            && self.default_model_draft.as_deref() != payload["defaultModel"].as_str();
        let saved_context = payload.get("context").is_some();
        let saved_memory_enabled = payload
            .get("memory")
            .and_then(|memory| memory.get("enabled"))
            .is_some();
        let saved_memory_idle = payload
            .get("memory")
            .and_then(|memory| memory.get("idleSeconds"))
            .is_some();
        let saved_feishu = payload.get("feishu").is_some();
        let saved_remote = payload.get("remoteAccess").is_some();
        let memory_only = (saved_memory_enabled || saved_memory_idle)
            && !saved_models
            && !saved_context
            && !saved_feishu
            && !saved_remote;
        self.settings_saving = true;
        self.settings_saving_inline = default_only;
        if !memory_only && !default_only {
            self.focus_handle.focus(window, cx);
        }
        self.set_banner("正在保存设置…", false, cx);
        let api = self.api.clone();
        let sidecar = self.sidecar.clone();
        // Dispatch immediately on tokio so settings updates do not queue behind ForegroundExecutor.
        let task = self.rt.spawn(async move {
            let sidecar_check = sidecar.clone();
            if let Some(new_ep) =
                tokio::task::spawn_blocking(move || sidecar_check.ensure_running()).await??
            {
                api.update_endpoint(new_ep);
            } else {
                api.update_endpoint(sidecar.endpoint());
            }
            let (updated, restart) = api.update_settings(payload).await?;
            if restart {
                let new_ep = tokio::task::spawn_blocking(move || sidecar.restart()).await??;
                api.update_endpoint(new_ep);
            }
            Ok::<_, anyhow::Error>((updated, restart))
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            match res {
                Ok(Ok((updated, restarted))) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.settings_saving = false;
                        this.settings_saving_inline = false;
                        if default_changed {
                            this.default_model_draft = None;
                        }
                        if gemini_mode_changed {
                            this.gemini_mode_draft = None;
                        }
                        if openai_mode_changed {
                            this.openai_oauth_mode_draft = None;
                        }
                        if saved_models {
                            for source in &saved_sources {
                                this.keys_to_clear.remove(*source);
                                this.settings_inputs.pickers.remove(source);
                                this.chat_models.invalidate(source);
                            }
                            this.settings_inputs.hydrate_model_sources(
                                &updated,
                                &saved_sources,
                                window,
                                cx,
                            );
                        }
                        if saved_context {
                            this.settings_inputs.hydrate_context(&updated, window, cx);
                        }
                        if saved_memory_idle {
                            this.settings_inputs.hydrate_memory(&updated, window, cx);
                        }
                        if saved_feishu {
                            this.settings_inputs.hydrate_feishu(&updated, window, cx);
                            this.allow_unbound_dm_draft = updated.feishu.allow_unbound_dm;
                        }
                        if saved_remote {
                            this.settings_inputs.hydrate_remote(&updated, window, cx);
                            this.remote_enabled_draft = updated.remote_access.enabled;
                            this.remote_revealed = None;
                            this.remote_qr_image = None;
                        }
                        if default_changed && !restarted {
                            this.apply_synced_default_model(&updated.default_model);
                        }
                        this.settings = updated;
                        if !this.settings.memory.enabled {
                            if !this.memories.is_empty() {
                                this.memories.clear();
                                this.memories_version = this.memories_version.wrapping_add(1);
                            }
                            this.memory_search_task = None;
                            this.memory_workspace.clear_remote_search();
                            this.memory_workspace
                                .reset(&this.settings_inputs, window, cx);
                        }
                        if memory_only && !restarted {
                            if saved_memory_enabled && this.settings.memory.enabled {
                                this.refresh_memories(cx);
                            }
                        } else if !default_only || restarted {
                            this.refresh_models(cx);
                            this.refresh_settings_and_feishu(window, cx);
                            if saved_memory_enabled || restarted {
                                this.refresh_management_tabs(cx);
                            }
                        }
                        this.set_banner(
                            if fallback_default {
                                "配置已保存，已切换到可用的默认模型"
                            } else if default_only {
                                "默认模型已切换"
                            } else if restarted {
                                "配置已保存，本地引擎已重启并生效"
                            } else if saved_memory_idle && !saved_models && !saved_context {
                                "静默提炼等待已保存并实时生效"
                            } else if saved_memory_enabled && !saved_models && !saved_context {
                                if this.settings.memory.enabled {
                                    "长期记忆已启用"
                                } else {
                                    "长期记忆已关闭"
                                }
                            } else if saved_context && !saved_models {
                                if this.settings.context.idle_compaction_enabled {
                                    "闲时自动压缩已启用并实时生效"
                                } else {
                                    "闲时自动压缩已关闭"
                                }
                            } else {
                                "配置已保存"
                            },
                            false,
                            cx,
                        );
                    });
                }
                Ok(Err(err)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.settings_saving = false;
                        this.settings_saving_inline = false;
                        this.set_banner(format!("保存配置失败：{err}"), true, cx);
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        this.settings_saving = false;
                        this.settings_saving_inline = false;
                        this.set_banner(format!("保存未完成：{err}"), true, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn apply_appearance(&self, window: &mut Window, cx: &mut Context<Self>) {
        crate::ui::theme::apply(
            if self.is_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            self.ui_scale_pct,
            self.ui_text_smoothing,
            window,
            cx,
        );
    }

    fn set_theme(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_dark = dark;
        self.apply_appearance(window, cx);
        cx.notify();
    }

    fn set_ui_scale(&mut self, ui_scale_pct: u16, window: &mut Window, cx: &mut Context<Self>) {
        self.ui_scale_pct = normalize_ui_scale_pct(ui_scale_pct);
        self.apply_appearance(window, cx);
        cx.notify();
    }

    fn set_ui_text_smoothing(
        &mut self,
        smoothing: UiTextSmoothing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ui_text_smoothing = smoothing;
        self.apply_appearance(window, cx);
        cx.notify();
    }

    fn open_in_finder(&self, path: String) {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(path).spawn();
        }
        #[cfg(target_os = "windows")]
        {
            let normalized = path.replace('/', "\\");
            let _ = std::process::Command::new("explorer.exe")
                .arg(normalized)
                .spawn();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("xdg-open").arg(path).spawn();
        }
    }

    fn open_in_terminal(&self, path: String) {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open")
                .args(["-a", "Terminal", &path])
                .spawn();
        }
        #[cfg(target_os = "windows")]
        {
            let normalized = path.replace('/', "\\");
            if std::process::Command::new("wt.exe")
                .args(["-d", &normalized])
                .spawn()
                .is_ok()
            {
                return;
            }
            let _ = std::process::Command::new("cmd.exe")
                .args(["/c", "start", "", "/D", &normalized, "pwsh.exe"])
                .spawn()
                .or_else(|_| {
                    std::process::Command::new("cmd.exe")
                        .args(["/c", "start", "", "/D", &normalized, "powershell.exe"])
                        .spawn()
                });
        }
    }

    fn confirm_delete(
        &mut self,
        target: DeleteTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let DeleteTarget::Session(ref id) = target
            && self.deleting_sessions.contains(id)
        {
            return;
        }
        let project_name_for_dialog = match &target {
            DeleteTarget::Project(id) => self
                .projects
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.name.clone()),
            _ => None,
        };
        let title = match &target {
            DeleteTarget::Project(_) => match &project_name_for_dialog {
                Some(name) if !name.is_empty() => format!("删除项目「{name}」？"),
                _ => "删除此项目？".to_string(),
            },
            _ => "确认删除？".to_string(),
        };
        let description = match &target {
            DeleteTarget::Session(_) => "任务和执行记录将被删除，已保存的 Artifact 文件仍保留。",
            DeleteTarget::Project(_) => {
                "此项目将从项目列表中移除，本地代码文件不受影响；已有历史对话会保留目录快照。"
            }
            DeleteTarget::Schedule(_) => "任务将停止调度，已有对话结果会保留。",
            DeleteTarget::Memory { .. } => "此记忆文件将被删除，无法恢复。",
        };
        // Trigger a re-render and defer dialog creation until after the invoking
        // DropdownMenu/ContextMenu has finished dismissing in the current event pass.
        cx.notify();
        let entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            window.open_alert_dialog(cx, move |alert, _, _| {
                let target = target.clone();
                let entity = entity.clone();
                let project_name_done = project_name_for_dialog.clone();
                alert
                    .title(title.clone())
                    .description(description)
                    .confirm()
                    .ok_text("删除")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("取消")
                    .on_ok(move |_, window, cx| {
                        let target = target.clone();
                        let project_name_done = project_name_done.clone();
                        let _ = entity.update(cx, |this, cx| {
                            if matches!(target, DeleteTarget::Memory { .. }) {
                                if this.memory_workspace.saving {
                                    return;
                                }
                                this.memory_workspace.saving = true;
                                cx.notify();
                            }
                            if let DeleteTarget::Session(ref id) = target {
                                if !this.deleting_sessions.insert(id.clone()) {
                                    return;
                                }
                                prune_session_from_task_lists(&mut this.task_lists, id);
                                let affects_current = this.current_vm.session_id == *id
                                    || this.loading_session_id.as_deref() == Some(id.as_str());
                                if affects_current {
                                    if this.active_page == ActivePage::Chat {
                                        this.start_new_chat(cx);
                                    } else {
                                        this.view_epoch += 1;
                                        this.session_loading = false;
                                        this.loading_session_id = None;
                                        this.current_vm = SessionViewModel::default();
                                        this.chat_models.restore(None);
                                        this.pending_read = None;
                                    }
                                }
                                cx.notify();
                            }
                            let api = this.api.clone();
                            let rt = this.rt.clone();
                            let request = target.clone();
                            cx.spawn_in(window, async move |this, cx| {
                                let result = rt
                                    .spawn(async move {
                                        match request {
                                            DeleteTarget::Session(id) => {
                                                api.delete_session(&id).await.map(|_| ())
                                            }
                                            DeleteTarget::Project(id) => {
                                                api.delete_project(&id).await
                                            }
                                            DeleteTarget::Schedule(id) => {
                                                api.delete_schedule(id).await
                                            }
                                            DeleteTarget::Memory { path, revision } => {
                                                api.delete_memory_file(&path, &revision).await
                                            }
                                        }
                                    })
                                    .await;
                                let _ = this.update_in(cx, |this, window, cx| {
                                    if let DeleteTarget::Session(ref id) = target {
                                        this.deleting_sessions.remove(id);
                                    }
                                    if matches!(target, DeleteTarget::Memory { .. }) {
                                        this.memory_workspace.saving = false;
                                    }
                                    match result {
                                        Ok(Ok(())) => {
                                            let mut banner = "已删除".to_string();
                                            let is_memory_delete =
                                                matches!(target, DeleteTarget::Memory { .. });
                                            match target {
                                                DeleteTarget::Session(id) => {
                                                    this.remove_session_locally(&id, cx);
                                                    this.banner_message = None;
                                                }
                                                DeleteTarget::Project(id) => {
                                                    this.projects.retain(|p| p.id != id);
                                                    for entry in &mut this.nav_history {
                                                        if let NavEntry::Home { project_id } = entry
                                                            && project_id == &id
                                                        {
                                                            project_id.clear();
                                                        }
                                                    }
                                                    let was_selected = this.selected_project == id;
                                                    if was_selected {
                                                        this.selected_project.clear();
                                                    }
                                                    this.collapsed_projects.remove(&id);
                                                    this.pinned_projects.remove(&id);
                                                    this.task_lists.remove(
                                                        &TaskListScope::Project(id.clone()),
                                                    );
                                                    if this.active_page == ActivePage::Projects
                                                        && this.project_edit_id == id
                                                    {
                                                        this.project_edit_id.clear();
                                                        this.project_roots.clear();
                                                        this.return_to_chat(window, cx);
                                                    }
                                                    this.refresh_projects(cx);
                                                    if was_selected {
                                                        if !this.current_vm.running {
                                                            this.start_new_chat(cx);
                                                        } else {
                                                            this.refresh_workspace(cx);
                                                        }
                                                    }
                                                    if let Some(name) = project_name_done.as_deref()
                                                        && !name.is_empty()
                                                    {
                                                        banner = format!("已删除项目「{name}」");
                                                    }
                                                }
                                                DeleteTarget::Memory { path, .. } => {
                                                    let query = this
                                                        .settings_inputs
                                                        .memory_search
                                                        .read(cx)
                                                        .value();
                                                    let trimmed = query.trim();
                                                    let extra = if !trimmed.is_empty()
                                                        && this.memory_workspace.remote_search_query
                                                            == trimmed
                                                        && !this
                                                            .memory_workspace
                                                            .remote_search_paths
                                                            .is_empty()
                                                    {
                                                        Some(
                                                            &this
                                                                .memory_workspace
                                                                .remote_search_paths,
                                                        )
                                                    } else {
                                                        None
                                                    };
                                                    let next_path = pick_next_memory_after_delete(
                                                        &this.memories,
                                                        &path,
                                                        &this.memory_workspace.category_filter,
                                                        trimmed,
                                                        extra,
                                                    );
                                                    this.memories
                                                        .retain(|entry| entry.path != path);
                                                    this.memories_version =
                                                        this.memories_version.wrapping_add(1);
                                                    if this.memory_workspace.active_path()
                                                        == Some(path.as_str())
                                                    {
                                                        this.memory_workspace.reset(
                                                            &this.settings_inputs,
                                                            window,
                                                            cx,
                                                        );
                                                        if let Some(next) = next_path {
                                                            this.fetch_memory_file(next, true, cx);
                                                        }
                                                    }
                                                }
                                                _ => {}
                                            }
                                            if is_memory_delete {
                                                this.refresh_memories(cx);
                                            } else {
                                                this.refresh_sessions(cx);
                                                this.refresh_management_tabs(cx);
                                            }
                                            this.set_banner(banner, false, cx);
                                        }
                                        Ok(Err(err)) => {
                                            if matches!(target, DeleteTarget::Session(_)) {
                                                this.refresh_sessions(cx);
                                            }
                                            this.set_banner(format!("删除失败：{err}"), true, cx)
                                        }
                                        Err(err) => {
                                            if matches!(target, DeleteTarget::Session(_)) {
                                                this.refresh_sessions(cx);
                                            }
                                            this.set_banner(format!("删除未完成：{err}"), true, cx)
                                        }
                                    }
                                });
                            })
                            .detach();
                        });
                        true
                    })
            });
        });
    }

    fn refresh_projects(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let result = rt.spawn(async move { api.list_projects().await }).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(projects)) => {
                    let removed = this.projects.iter().filter(|previous| {
                        !projects.iter().any(|project| project.id == previous.id)
                    });
                    for project in removed {
                        this.collapsed_projects.remove(&project.id);
                        this.pinned_projects.remove(&project.id);
                        this.task_lists
                            .remove(&TaskListScope::Project(project.id.clone()));
                    }
                    this.projects = projects;
                    if this.sidebar_group_by == SidebarGroupBy::Project
                        && this.search_input.read(cx).value().trim().is_empty()
                    {
                        this.refresh_sessions(cx);
                    } else {
                        cx.notify();
                    }
                }
                Ok(Err(err)) => this.set_banner(format!("加载项目失败：{err}"), true, cx),
                Err(err) => this.set_banner(format!("加载项目失败：{err}"), true, cx),
            });
        })
        .detach();
    }

    fn refresh_workspace(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        let project = self.selected_project.clone();
        let session = self.current_vm.session_id.clone();
        self.context_request += 1;
        let request = self.context_request;
        self.workspace_loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { api.workspace_context(&project, &session).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.context_request != request {
                    return;
                }
                this.workspace_loading = false;
                match result {
                    Ok(Ok(context)) => {
                        this.workspace_context = context;
                        cx.notify();
                    }
                    Ok(Err(err)) => this.set_banner(format!("加载工作区失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("加载工作区失败：{err}"), true, cx),
                }
            });
        })
        .detach();
        self.refresh_git_status(cx);
    }

    fn refresh_git_status(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let rt = self.rt.clone();
        let project = self.selected_project.clone();
        let session = self.current_vm.session_id.clone();
        self.git_request += 1;
        let request = self.git_request;
        self.git_loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { api.workspace_git_status(&project, &session).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.git_request != request {
                    return;
                }
                this.git_loading = false;
                if let Ok(Ok(status)) = result {
                    let active_diff_exists = !this.selected_diff_path.is_empty()
                        && status
                            .files
                            .iter()
                            .any(|f| f.path == this.selected_diff_path);
                    this.git_status = status;
                    if active_diff_exists {
                        let p = this.selected_diff_path.clone();
                        this.load_file_diff(p, cx);
                    } else if !this.selected_diff_path.is_empty() {
                        this.selected_diff_path.clear();
                        this.selected_diff = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_file_diff(&mut self, file_path: String, cx: &mut Context<Self>) {
        let cleaned = file_path.trim().to_string();
        if cleaned.is_empty() {
            return;
        }
        // Normalize absolute path inside git root down to repo-relative path when possible.
        let rel = if !self.git_status.root.is_empty() {
            let root_norm = self
                .git_status
                .root
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_string();
            let cleaned_norm = cleaned.replace('\\', "/");
            let prefix = format!("{root_norm}/");
            #[cfg(target_os = "windows")]
            let stripped = if cleaned_norm
                .to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
            {
                Some(cleaned_norm[prefix.len()..].to_string())
            } else {
                None
            };
            #[cfg(not(target_os = "windows"))]
            let stripped = cleaned_norm.strip_prefix(&prefix).map(ToString::to_string);
            stripped.unwrap_or(cleaned_norm)
        } else {
            cleaned.replace('\\', "/")
        };

        self.inspector_visible = true;
        self.selected_agent = None;
        self.inspector_tab = InspectorTab::Changes;
        self.selected_diff_path = rel.clone();
        self.diff_loading = true;
        self.diff_request += 1;
        let request = self.diff_request;
        let api = self.api.clone();
        let rt = self.rt.clone();
        let project = self.selected_project.clone();
        let session = self.current_vm.session_id.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { api.workspace_git_diff(&project, &session, &rel).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.diff_request != request {
                    return;
                }
                this.diff_loading = false;
                match result {
                    Ok(Ok(diff)) => {
                        this.selected_diff = Some(diff);
                    }
                    Ok(Err(err)) => {
                        this.selected_diff = None;
                        this.set_banner(format!("读取 Diff 失败：{err}"), true, cx);
                    }
                    Err(err) => {
                        this.selected_diff = None;
                        this.set_banner(format!("读取 Diff 失败：{err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_project(&mut self, project: Option<Project>, _: &mut Window, cx: &mut Context<Self>) {
        let target = project.clone();
        if self.confirm_discard(
            move |this, _, cx| this.show_project_editor(target.clone(), cx),
            cx,
        ) {
            return;
        }
        self.show_project_editor(project, cx);
    }

    fn show_project_editor(&mut self, project: Option<Project>, cx: &mut Context<Self>) {
        if self.project_saving {
            return;
        }
        let (id, name, roots) = project.map(|p| (p.id, p.name, p.roots)).unwrap_or_default();
        self.record_nav(NavEntry::Projects(id.clone()));
        self.project_edit_id = id;
        self.project_roots = roots;
        self.pending_project_name = Some(name);
        self.active_page = ActivePage::Projects;
        cx.notify();
    }

    fn pick_project_folders(&mut self, cx: &mut Context<Self>) {
        let rt = self.rt.clone();
        let edit_id = self.project_edit_id.clone();
        cx.spawn(async move |this, cx| {
            let selected = rt
                .spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("选择工作区文件夹（可多选）")
                        .pick_folders()
                })
                .await
                .ok()
                .flatten();
            if let Some(paths) = selected {
                let _ = this.update(cx, |this, cx| {
                    if this.project_edit_id != edit_id || this.active_page != ActivePage::Projects {
                        return;
                    }
                    for path in paths {
                        let path = path.to_string_lossy().into_owned();
                        if !this.project_roots.contains(&path) {
                            this.project_roots.push(path);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Antigravity-style one-step workspace addition: immediately open the native
    /// folder picker, derive a readable name from the chosen folder automatically,
    /// deduplicate against existing projects, and switch straight into the workspace.
    fn quick_add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_discard(|this, window, cx| this.quick_add_project(window, cx), cx) {
            return;
        }
        if self.project_saving {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        cx.spawn_in(window, async move |this, cx| {
            let selected = rt
                .spawn_blocking(|| {
                    rfd::FileDialog::new()
                        .set_title("打开本地文件夹作为项目（可多选）")
                        .pick_folders()
                })
                .await
                .ok()
                .flatten();
            let Some(paths) = selected else {
                return;
            };
            let mut roots = Vec::new();
            for path in paths {
                let s = path.to_string_lossy().into_owned();
                if !s.trim().is_empty() && !roots.contains(&s) {
                    roots.push(s);
                }
            }
            if roots.is_empty() {
                return;
            }
            let next_action = this
                .update_in(cx, |this, window, cx| {
                    if let Some(existing) =
                        find_existing_project_by_roots(&this.projects, &roots).cloned()
                    {
                        this.collapsed_projects.remove(&existing.id);
                        this.selected_project = existing.id.clone();
                        if !this.current_vm.running {
                            this.start_new_chat(cx);
                        } else {
                            this.return_to_chat(window, cx);
                            this.refresh_workspace(cx);
                        }
                        this.composer_input.focus_handle(cx).focus(window, cx);
                        this.set_banner(
                            format!("已切换到现有项目「{}」", existing.name),
                            false,
                            cx,
                        );
                        return None;
                    }
                    if this.project_saving {
                        return None;
                    }
                    let name = suggest_unique_project_name(&roots, &this.projects, "");
                    this.project_saving = true;
                    cx.notify();
                    Some((name, roots))
                })
                .ok()
                .flatten();
            let Some((name, roots)) = next_action else {
                return;
            };
            let result = rt
                .spawn(async move { api.save_project("", &name, &roots).await })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.project_saving = false;
                match result {
                    Ok(Ok(project)) => {
                        let project_name = project.name.clone();
                        this.collapsed_projects.remove(&project.id);
                        this.selected_project = project.id.clone();
                        if !this.projects.iter().any(|p| p.id == project.id) {
                            this.projects.push(project);
                            this.projects.sort_by(|a, b| a.name.cmp(&b.name));
                        }
                        this.refresh_projects(cx);
                        if !this.current_vm.running {
                            this.start_new_chat(cx);
                        } else {
                            this.return_to_chat(window, cx);
                            this.refresh_workspace(cx);
                        }
                        this.composer_input.focus_handle(cx).focus(window, cx);
                        this.set_banner(format!("已打开项目「{project_name}」"), false, cx);
                    }
                    Ok(Err(err)) => this.set_banner(format!("添加项目失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("添加项目失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    /// Antigravity-style "Add Folder to Workspace": directly appends picked folders
    /// to an existing project without navigating away from the current conversation.
    fn append_folders_to_project(&mut self, project: Project, cx: &mut Context<Self>) {
        if self.project_saving {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let title = format!("向「{}」添加文件夹（可多选）", project.name);
        cx.spawn(async move |this, cx| {
            let selected = rt
                .spawn_blocking(move || rfd::FileDialog::new().set_title(title).pick_folders())
                .await
                .ok()
                .flatten();
            let Some(paths) = selected else {
                return;
            };
            let mut merged = project.roots.clone();
            let mut existing_canonical: HashSet<String> =
                merged.iter().map(|r| canonical_root_key(r)).collect();
            let mut added_count = 0usize;
            for path in paths {
                let s = path.to_string_lossy().into_owned();
                if s.trim().is_empty() {
                    continue;
                }
                let key = canonical_root_key(&s);
                if existing_canonical.insert(key) {
                    merged.push(s);
                    added_count += 1;
                }
            }
            if added_count == 0 {
                let _ = this.update(cx, |this, cx| {
                    this.set_banner("所选目录已在当前项目中", false, cx);
                });
                return;
            }
            let pid = project.id.clone();
            let pname = project.name.clone();
            let proceed = this
                .update(cx, |this, cx| {
                    if this.project_saving {
                        return false;
                    }
                    this.project_saving = true;
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !proceed {
                return;
            }
            let result = rt
                .spawn(async move { api.save_project(&pid, &pname, &merged).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.project_saving = false;
                match result {
                    Ok(Ok(updated)) => {
                        if let Some(slot) = this.projects.iter_mut().find(|p| p.id == updated.id) {
                            *slot = updated.clone();
                        }
                        if this.active_page == ActivePage::Projects
                            && this.project_edit_id == updated.id
                        {
                            this.project_roots = updated.roots.clone();
                        }
                        if this.selected_project == updated.id {
                            this.refresh_workspace(cx);
                        }
                        this.refresh_projects(cx);
                        this.set_banner(
                            format!("已向「{}」添加 {added_count} 个目录", updated.name),
                            false,
                            cx,
                        );
                    }
                    Ok(Err(err)) => this.set_banner(format!("添加目录失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("添加目录失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn save_project(&mut self, cx: &mut Context<Self>) {
        if self.project_saving || self.project_roots.is_empty() {
            return;
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let id = self.project_edit_id.clone();
        let raw_name = self.project_name.read(cx).value().to_string();
        let roots = self.project_roots.clone();
        let name = if raw_name.trim().is_empty() {
            suggest_unique_project_name(&roots, &self.projects, &id)
        } else {
            raw_name.trim().to_string()
        };
        self.project_saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { api.save_project(&id, &name, &roots).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.project_saving = false;
                match result {
                    Ok(Ok(project)) => {
                        let project_name = project.name.clone();
                        this.collapsed_projects.remove(&project.id);
                        this.selected_project = project.id;
                        this.refresh_projects(cx);
                        this.start_new_chat(cx);
                        this.set_banner(
                            format!("项目「{project_name}」已保存。已有任务继续使用原工作区。"),
                            false,
                            cx,
                        );
                    }
                    Ok(Err(err)) => this.set_banner(format!("保存项目失败：{err}"), true, cx),
                    Err(err) => this.set_banner(format!("保存项目失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn active_project_name(&self) -> String {
        self.projects
            .iter()
            .find(|p| p.id == self.selected_project)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "默认工作区".into())
    }

    fn toggle_sidebar_section(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.collapsed_sections.remove(key) {
            self.collapsed_sections.insert(key.to_string());
        }
        cx.notify();
    }

    fn render_collapsible_section_header(
        &self,
        key: &str,
        label: &str,
        count: usize,
        icon: IconName,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let collapsed = self.collapsed_sections.contains(key);
        let click_key = key.to_string();
        let keyboard_key = key.to_string();
        h_flex()
            .id(named_id(format!("sidebar-section:{key}")))
            .role(Role::Button)
            .aria_label(format!("{label}，{count} 项"))
            .aria_expanded(!collapsed)
            .focusable()
            .tab_stop(true)
            .w_full()
            .items_center()
            .gap_1p5()
            .mt_1()
            .px_2()
            .py_1p5()
            .rounded(px(8.))
            .text_size(typography::SIDEBAR_SECTION)
            .text_color(theme.muted_foreground)
            .hover(|style| style.bg(theme.popover.opacity(0.65)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_sidebar_section(&click_key, cx);
            }))
            .on_key_down(cx.listener(move |this, event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.toggle_sidebar_section(&keyboard_key, cx);
                }
            }))
            .child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .xsmall(),
            )
            .child(Icon::new(icon).xsmall())
            .child(div().flex_1().min_w_0().truncate().child(label.to_string()))
            .child(count.to_string())
    }

    fn render_global_list_toggle(
        &self,
        filtered_total: usize,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let tasks = self.task_lists.get(&TaskListScope::Global)?;
        if !sidebar_model::should_show_global_list_toggle(
            filtered_total,
            !tasks.page.next_cursor.is_empty(),
            tasks.show_all,
            self.sidebar_group_by,
        ) {
            return None;
        }
        let theme = cx.theme();
        let show_all = tasks.show_all;
        let label = if show_all { "收起" } else { "查看更多" };
        let click_scope = TaskListScope::Global;
        let keyboard_scope = TaskListScope::Global;
        Some(
            h_flex()
                .id("global-task-list-size")
                .role(Role::Button)
                .aria_label(label)
                .aria_expanded(show_all)
                .focusable()
                .tab_stop(true)
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1p5()
                .rounded(px(8.))
                .text_size(typography::SIDEBAR_SECTION)
                .text_color(theme.muted_foreground)
                .hover(|style| {
                    style
                        .text_color(theme.foreground)
                        .bg(theme.popover.opacity(0.65))
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_task_list(click_scope.clone(), cx);
                }))
                .on_key_down(cx.listener(move |this, event, _, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        this.toggle_task_list(keyboard_scope.clone(), cx);
                    }
                }))
                .child(
                    Icon::new(if show_all {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .xsmall(),
                )
                .child(label)
                .into_any_element(),
        )
    }

    fn render_project_navigation(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let app_filter = cx.weak_entity();
        let current_filter = self.task_filter;
        let merge_active = self.sidebar_group_by != SidebarGroupBy::Project;
        let filter_modified = current_filter != TaskFilter::Active;
        let pending_ids: HashSet<_> = self.pending_questions.keys().cloned().collect();
        let active_candidates = sidebar_model::build_active_float_items(
            &self.running_sessions,
            &pending_ids,
            &self.deleting_sessions,
            &self.archived_active_sessions,
            |id| {
                self.task_lists
                    .values()
                    .flat_map(|list| &list.page.sessions)
                    .find(|item| item.id == id)
                    .cloned()
                    .or_else(|| self.active_session_cache.get(id).cloned())
                    .or_else(|| {
                        (self.current_vm.session_id == id).then(|| SessionListItem {
                            project_id: self.selected_project.clone(),
                            id: id.to_string(),
                            title: self.current_vm.title.clone(),
                            source: self.current_vm.source.clone(),
                            model: self.current_vm.model.clone(),
                            updated_at: String::new(),
                            unread: false,
                            pinned: false,
                            archived: false,
                        })
                    })
            },
        );
        let pinned_candidates = self
            .task_lists
            .get(&TaskListScope::Pinned)
            .map(|list| list.page.sessions.clone())
            .unwrap_or_default();
        let top_sections = sidebar_model::plan_sidebar_top_sections(
            self.sidebar_group_by,
            self.task_filter,
            self.sidebar_show_pinned_section,
            self.sidebar_float_active_tasks,
            active_candidates.clone(),
            pinned_candidates,
            &self.deleting_sessions,
        );

        let mut tree = v_flex()
            .id("project-list")
            .accessibility_id("tuka.sidebar.projects")
            .role(Role::Region)
            .aria_label("项目与会话")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .pb_2()
            .gap_0p5();
        if !top_sections.active_items.is_empty() {
            tree = tree.child(self.render_collapsible_section_header(
                sidebar_model::SECTION_ACTIVE,
                "进行中 / 待处理",
                top_sections.active_items.len(),
                IconName::Sparkles,
                cx,
            ));
            if !self
                .collapsed_sections
                .contains(sidebar_model::SECTION_ACTIVE)
            {
                tree = tree.child(self.render_task_list(
                    TaskListScope::Global,
                    "active",
                    true,
                    &HashSet::new(),
                    Some(top_sections.active_items.clone()),
                    cx,
                ));
            }
        }
        if !top_sections.pinned_items.is_empty() {
            tree = tree.child(self.render_collapsible_section_header(
                sidebar_model::SECTION_PINNED,
                "已置顶",
                top_sections.pinned_items.len(),
                IconName::Pin,
                cx,
            ));
            if !self
                .collapsed_sections
                .contains(sidebar_model::SECTION_PINNED)
            {
                tree = tree.child(self.render_task_list(
                    TaskListScope::Pinned,
                    "pinned",
                    true,
                    &HashSet::new(),
                    Some(top_sections.pinned_items.clone()),
                    cx,
                ));
            }
        }

        let tree = if merge_active {
            let raw_global = self
                .task_lists
                .get(&TaskListScope::Global)
                .map(|list| list.page.sessions.as_slice())
                .unwrap_or_default();
            let global_show_all = self
                .task_lists
                .get(&TaskListScope::Global)
                .is_some_and(|list| list.show_all);
            let (global_items, filtered_total) = sidebar_model::select_global_items(
                self.sidebar_group_by,
                self.task_filter,
                raw_global,
                &active_candidates,
                &self.deleting_sessions,
                &top_sections.excluded_from_main,
                &self.archived_active_sessions,
                global_show_all,
            );
            let global_item_refs: Vec<_> = global_items.iter().collect();
            match self.sidebar_group_by {
                SidebarGroupBy::Flat | SidebarGroupBy::Project => {
                    tree = tree.child(self.render_task_list(
                        TaskListScope::Global,
                        "flat",
                        true,
                        &top_sections.excluded_from_main,
                        Some(global_items.clone()),
                        cx,
                    ));
                }
                SidebarGroupBy::Status if self.task_filter == TaskFilter::Archived => {
                    tree = tree.child(self.render_task_list(
                        TaskListScope::Global,
                        "flat",
                        true,
                        &top_sections.excluded_from_main,
                        Some(global_items.clone()),
                        cx,
                    ));
                }
                SidebarGroupBy::Time => {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|duration| duration.as_secs() as i64)
                        .unwrap_or_default();
                    for (bucket, items) in sidebar_model::group_sessions_by_time(
                        &global_item_refs,
                        sidebar_model::local_civil_day(now),
                    ) {
                        tree = tree.child(self.render_collapsible_section_header(
                            bucket.section_key(),
                            bucket.label(),
                            items.len(),
                            IconName::Clock,
                            cx,
                        ));
                        if !self.collapsed_sections.contains(bucket.section_key()) {
                            tree = tree.child(self.render_task_list(
                                TaskListScope::Global,
                                bucket.section_key(),
                                true,
                                &HashSet::new(),
                                Some(items.into_iter().cloned().collect()),
                                cx,
                            ));
                        }
                    }
                }
                SidebarGroupBy::Status => {
                    for (bucket, items) in sidebar_model::group_sessions_by_status(
                        &global_item_refs,
                        &self.running_sessions,
                        &pending_ids,
                    ) {
                        tree = tree.child(self.render_collapsible_section_header(
                            bucket.section_key(),
                            bucket.label(),
                            items.len(),
                            match bucket {
                                sidebar_model::StatusBucket::WaitingAnswer => IconName::CircleAlert,
                                sidebar_model::StatusBucket::Running => IconName::Sparkles,
                                sidebar_model::StatusBucket::Unread => IconName::MessageSquare,
                                sidebar_model::StatusBucket::Recent => IconName::Clock,
                            },
                            cx,
                        ));
                        if !self.collapsed_sections.contains(bucket.section_key()) {
                            tree = tree.child(self.render_task_list(
                                TaskListScope::Global,
                                bucket.section_key(),
                                true,
                                &HashSet::new(),
                                Some(items.into_iter().cloned().collect()),
                                cx,
                            ));
                        }
                    }
                }
            }
            if global_items.is_empty()
                && top_sections.active_items.is_empty()
                && top_sections.pinned_items.is_empty()
                && self
                    .task_lists
                    .get(&TaskListScope::Global)
                    .is_none_or(|list| list.loading.is_none())
            {
                let empty = match self.task_filter {
                    TaskFilter::Active => "暂无对话",
                    TaskFilter::Unread => "没有未读任务",
                    TaskFilter::Pinned => "没有已置顶任务",
                    TaskFilter::Archived => "没有归档任务",
                };
                tree = tree.child(
                    div()
                        .id("global-task-list-empty")
                        .role(Role::Status)
                        .px_2()
                        .py_2()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(empty),
                );
            }
            if let Some(toggle) = self.render_global_list_toggle(filtered_total, cx) {
                tree = tree.child(toggle);
            }
            tree
        } else {
            let mut projects: Vec<(String, String, Option<Project>)> =
                vec![(String::new(), "默认工作区".to_string(), None)];
            projects.extend(
                self.projects
                    .iter()
                    .cloned()
                    .map(|project| (project.id.clone(), project.name.clone(), Some(project))),
            );
            let latest_session = |project_id: &str| {
                self.task_lists
                    .iter()
                    .filter(|(scope, _)| **scope != TaskListScope::Search)
                    .flat_map(|(_, list)| &list.page.sessions)
                    .chain(self.active_session_cache.values())
                    .filter(|item| item.project_id == project_id)
                    .filter_map(|item| {
                        parse_rfc3339_unix_secs(&item.updated_at).map(|value| value.0)
                    })
                    .max()
            };
            let mut order_inputs: Vec<_> = projects
                .iter()
                .map(|(id, name, project)| sidebar_model::ProjectOrderInput {
                    id,
                    name,
                    updated_at: project
                        .as_ref()
                        .map(|project| project.updated_at.as_str())
                        .unwrap_or_default(),
                    latest_session_ts: latest_session(id),
                    pinned: self.pinned_projects.contains(id),
                })
                .collect();
            sidebar_model::sort_projects(&mut order_inputs, self.sidebar_project_sort);
            let order: HashMap<_, _> = order_inputs
                .iter()
                .enumerate()
                .map(|(index, project)| (project.id.to_string(), index))
                .collect();
            projects.sort_by_key(|(id, _, _)| order.get(id).copied().unwrap_or(usize::MAX));

            let mut shown_any_project = false;
            let mut any_loading = false;
            for (id, name, project) in projects {
                let scope = TaskListScope::Project(id.clone());
                let tasks = self.task_lists.get(&scope);
                let is_loading = tasks.is_some_and(|list| list.loading.is_some());
                any_loading |= is_loading;
                let visible_count = tasks
                    .map(|list| {
                        list.page
                            .sessions
                            .iter()
                            .filter(|item| {
                                !self.deleting_sessions.contains(&item.id)
                                    && !top_sections.excluded_from_main.contains(&item.id)
                            })
                            .count()
                    })
                    .unwrap_or_default();
                if !sidebar_model::should_show_project_group(
                    self.task_filter,
                    self.sidebar_hide_empty_projects,
                    is_loading,
                    visible_count,
                ) {
                    continue;
                }
                shown_any_project = true;
                let id = id.as_str();
                let name = name.as_str();
                let expanded = !self.collapsed_projects.contains(id);
                let selected = self.selected_project == id;
                let project_pinned = self.pinned_projects.contains(id);
                let folder_click = id.to_owned();
                let folder_key = id.to_owned();
                let target = id.to_owned();
                let proj_group: SharedString = format!("proj-row:{id}").into();
                let mut row = h_flex()
                    .id(named_id(format!("project-row:{id}")))
                    .group(proj_group.clone())
                    .w_full()
                    .items_center()
                    .gap_0p5()
                    .px_1()
                    .mt_1()
                    .rounded(px(9.))
                    .hover(|s| s.bg(theme.popover.opacity(0.65)))
                    .child(
                        h_flex()
                            .id(named_id(format!("project:{id}")))
                            .role(Role::Button)
                            .focusable()
                            .tab_stop(true)
                            .aria_expanded(expanded)
                            .aria_label(format!("{name}，项目会话"))
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .px_1p5()
                            .py_1p5()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.transparent)
                            .focus_visible(move |s| s.border_color(ring))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_project(&folder_click, cx);
                            }))
                            .on_key_down(cx.listener(move |this, event, _, cx| {
                                if is_activation_key(event) {
                                    cx.stop_propagation();
                                    this.toggle_project(&folder_key, cx);
                                }
                            }))
                            .child(
                                Icon::new(if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .xsmall()
                                .text_color(theme.muted_foreground.opacity(0.75)),
                            )
                            .child(
                                Icon::new(if expanded {
                                    IconName::FolderOpen
                                } else {
                                    IconName::Folder
                                })
                                .xsmall()
                                .text_color(if expanded {
                                    theme.foreground.opacity(0.82)
                                } else {
                                    theme.muted_foreground
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(typography::SIDEBAR_ITEM)
                                    .font_weight(gpui::FontWeight::NORMAL)
                                    .text_color(if expanded {
                                        theme.foreground.opacity(0.88)
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(name.to_owned()),
                            )
                            .children(project_pinned.then(|| {
                                Icon::new(IconName::Pin)
                                    .xsmall()
                                    .text_color(theme.muted_foreground)
                            })),
                    )
                    .child(
                        div()
                            .id(named_id(format!("project-new-actions:{id}")))
                            .focusable()
                            .opacity(if selected { 0.45 } else { 0.0 })
                            .group_hover(proj_group.clone(), |s| s.opacity(0.95))
                            .in_focus(|s| s.opacity(1.0))
                            .child(
                                Button::new(named_id(format!("project-new:{id}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Plus).xsmall())
                                    .tooltip(format!("在 {name} 中新建对话"))
                                    .accessibility_label(format!("在 {name} 中新建对话"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.selected_project = target.clone();
                                        this.collapsed_projects.remove(&target);
                                        this.start_new_chat(cx);
                                        this.composer_input.focus_handle(cx).focus(window, cx);
                                    })),
                            ),
                    );
                if let Some(project) = project {
                    let app_menu = cx.weak_entity();
                    let project_for_btn = project.clone();
                    let project_for_ctx = project;
                    let app_ctx = app_menu.clone();
                    row = row.child(
                        div()
                            .id(named_id(format!("project-menu-actions:{id}")))
                            .focusable()
                            .opacity(if selected { 0.45 } else { 0.0 })
                            .group_hover(proj_group, |s| s.opacity(0.95))
                            .in_focus(|s| s.opacity(1.0))
                            .child(
                                Button::new(named_id(format!("project-menu:{id}")))
                                    .accessibility_id(format!("tuka.sidebar.project.{id}.menu"))
                                    .accessibility_label(format!("项目操作：{name}"))
                                    .tooltip("项目操作")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Ellipsis).xsmall())
                                    .dropdown_menu(move |menu, _, _| {
                                        populate_project_popup_menu(
                                            menu,
                                            app_menu.clone(),
                                            project_for_btn.clone(),
                                            project_pinned,
                                        )
                                    }),
                            ),
                    );
                    tree = tree.child(row.context_menu(move |menu, _, _| {
                        populate_project_popup_menu(
                            menu,
                            app_ctx.clone(),
                            project_for_ctx.clone(),
                            project_pinned,
                        )
                    }));
                } else {
                    let app_default_ctx = cx.weak_entity();
                    let default_dir = self.settings.workspace_dir.clone();
                    tree = tree.child(row.context_menu(move |mut menu, _, _| {
                        let app_new = app_default_ctx.clone();
                        menu = menu.item(
                            PopupMenuItem::new("新建对话")
                                .icon(IconName::Plus)
                                .on_click(move |_, window, cx| {
                                    let _ = app_new.update(cx, |this, cx| {
                                        this.selected_project.clear();
                                        this.collapsed_projects.remove("");
                                        this.start_new_chat(cx);
                                        this.composer_input.focus_handle(cx).focus(window, cx);
                                    });
                                }),
                        );
                        let app_pin = app_default_ctx.clone();
                        menu = menu.item(
                            PopupMenuItem::new(if project_pinned {
                                "取消置顶项目"
                            } else {
                                "置顶项目"
                            })
                            .icon(IconName::Pin)
                            .on_click(move |_, _, cx| {
                                let _ = app_pin.update(cx, |this, cx| {
                                    if !this.pinned_projects.remove("") {
                                        this.pinned_projects.insert(String::new());
                                    }
                                    cx.notify();
                                });
                            }),
                        );
                        if !default_dir.trim().is_empty() {
                            let app_open = app_default_ctx.clone();
                            let dir = default_dir.clone();
                            menu = menu.item(
                                PopupMenuItem::new(open_in_file_manager_label())
                                    .icon(IconName::ExternalLink)
                                    .on_click(move |_, _, cx| {
                                        let _ = app_open.update(cx, |this, _| {
                                            this.open_in_finder(dir.clone());
                                        });
                                    }),
                            );
                        }
                        let app_add = app_default_ctx.clone();
                        menu.separator().item(
                            PopupMenuItem::new("打开本地文件夹…")
                                .icon(IconName::FolderPlus)
                                .on_click(move |_, window, cx| {
                                    let _ = app_add.update(cx, |this, cx| {
                                        this.quick_add_project(window, cx);
                                    });
                                }),
                        )
                    }));
                }
                if expanded {
                    tree = tree.child(div().pl_2().child(self.render_task_list(
                        TaskListScope::Project(id.to_string()),
                        &format!("proj:{id}"),
                        false,
                        &top_sections.excluded_from_main,
                        None,
                        cx,
                    )));
                }
            }
            if !shown_any_project
                && !any_loading
                && top_sections.active_items.is_empty()
                && top_sections.pinned_items.is_empty()
            {
                let empty = match self.task_filter {
                    TaskFilter::Active => "暂无对话",
                    TaskFilter::Unread => "没有未读任务",
                    TaskFilter::Pinned => "没有已置顶任务",
                    TaskFilter::Archived => "没有归档任务",
                };
                tree = tree.child(
                    div()
                        .id("project-task-list-empty")
                        .role(Role::Status)
                        .px_2()
                        .py_2()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(empty),
                );
            }
            tree
        };

        let header_base = match self.sidebar_group_by {
            SidebarGroupBy::Project => "项目",
            SidebarGroupBy::Time => "按时间",
            SidebarGroupBy::Status => "收件箱",
            SidebarGroupBy::Flat => "全部对话",
        };
        let header_title = match current_filter {
            TaskFilter::Active => header_base.to_string(),
            TaskFilter::Unread => format!("{header_base} · 未读"),
            TaskFilter::Pinned => format!("{header_base} · 已置顶"),
            TaskFilter::Archived => format!("{header_base} · 已归档"),
        };
        let group_by = self.sidebar_group_by;
        let project_sort = self.sidebar_project_sort;
        let show_pinned = self.sidebar_show_pinned_section;
        let float_active = self.sidebar_float_active_tasks;
        let hide_empty = self.sidebar_hide_empty_projects;

        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        a11y_heading("projects-heading", 2, header_title)
                            .text_size(typography::SIDEBAR_SECTION)
                            .font_weight(gpui::FontWeight::NORMAL)
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_0p5()
                            .child(
                                Button::new("sidebar-filter-menu")
                                    .accessibility_id("tuka.sidebar.filter-menu")
                                    .accessibility_label("筛选任务与项目视图")
                                    .tooltip("筛选与分组")
                                    .toggled(filter_modified)
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::ListFilter).xsmall().text_color(
                                        if filter_modified {
                                            theme.foreground
                                        } else {
                                            theme.muted_foreground
                                        },
                                    ))
                                    .dropdown_menu(move |menu, _, _| {
                                        populate_sidebar_view_menu(
                                            menu,
                                            app_filter.clone(),
                                            group_by,
                                            project_sort,
                                            current_filter,
                                            show_pinned,
                                            float_active,
                                            hide_empty,
                                            )
                                    }),
                            )
                            .child(
                                Button::new("create-project")
                                    .accessibility_id("tuka.sidebar.add-project")
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::new(IconName::FolderPlus)
                                            .xsmall()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .tooltip("打开本地文件夹 / 添加项目")
                                    .accessibility_label("打开本地文件夹作为项目")
                                    .disabled(self.project_saving)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.quick_add_project(window, cx)
                                    })),
                            ),
                    ),
            )
            .child(tree)
    }

    fn render_project_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let editing_existing = !self.project_edit_id.is_empty();
        let edit_id_for_del = self.project_edit_id.clone();
        let editor_title = if editing_existing {
            "编辑项目"
        } else {
            "新建项目"
        };

        let root_count = self.project_roots.len();
        let mut folders = v_flex()
            .id("project-roots-list")
            .accessibility_id("tuka.project.roots")
            .role(Role::List)
            .aria_label("项目工作区目录列表")
            .gap_2();
        if self.project_roots.is_empty() {
            let empty_msg = "尚未选择目录。点击下方按钮添加一个或多个本地代码仓库文件夹。";
            folders = folders.child(
                a11y_status("project-roots-empty", empty_msg, empty_msg)
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary.opacity(0.3))
                    .text_xs()
                    .text_color(theme.muted_foreground),
            );
        }
        for (index, path) in self.project_roots.iter().enumerate() {
            let role_label = if index == 0 {
                "默认工作目录"
            } else {
                "附加工作区"
            };
            folders = folders.child(
                h_flex()
                    .id(named_id(format!("project-root:{index}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(index + 1)
                    .aria_size_of_set(root_count)
                    .items_center()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        Icon::new(if index == 0 {
                            IconName::FolderGit2
                        } else {
                            IconName::Folder
                        })
                        .small()
                        .text_color(if index == 0 {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                a11y_label(
                                    named_id(format!("project-root:{index}:kind")),
                                    role_label,
                                )
                                .text_xs()
                                .font_semibold()
                                .text_color(if index == 0 {
                                    theme.primary
                                } else {
                                    theme.muted_foreground
                                }),
                            )
                            .child(
                                a11y_label(
                                    named_id(format!("project-root:{index}:path")),
                                    path.clone(),
                                )
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .truncate(),
                            ),
                    )
                    .child(
                        Button::new(named_id(SharedString::from(format!(
                            "primary-root:{index}"
                        ))))
                        .accessibility_id(format!("tuka.project.root.{index}.primary"))
                        .accessibility_label(format!("将 {path} 设为默认目录"))
                        .ghost()
                        .xsmall()
                        .label("设为默认")
                        .disabled(index == 0 || self.project_saving)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.project_roots.swap(0, index);
                            cx.notify();
                        })),
                    )
                    .child(
                        Button::new(named_id(SharedString::from(format!("remove-root:{index}"))))
                            .accessibility_id(format!("tuka.project.root.{index}.remove"))
                            .accessibility_label(format!("移除目录 {path}"))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .disabled(self.project_saving)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.project_roots.remove(index);
                                cx.notify();
                            })),
                    ),
            );
        }

        let mut action_row = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .pt_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("save-project")
                            .accessibility_id("tuka.project.save")
                            .accessibility_label(if self.project_saving {
                                "正在保存项目"
                            } else {
                                "保存项目"
                            })
                            .primary()
                            .label(if self.project_saving {
                                "保存中…"
                            } else {
                                "保存项目"
                            })
                            .disabled(self.project_saving || self.project_roots.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.save_project(cx))),
                    )
                    .child(
                        Button::new("cancel-project")
                            .accessibility_id("tuka.project.cancel")
                            .accessibility_label("取消并返回任务")
                            .ghost()
                            .label("返回任务")
                            .disabled(self.project_saving)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.return_to_chat(window, cx)),
                            ),
                    ),
            );

        if editing_existing {
            action_row = action_row.child(
                Button::new("delete-project-btn")
                    .accessibility_id("tuka.project.delete")
                    .accessibility_label("删除当前项目")
                    .danger()
                    .small()
                    .label("删除项目")
                    .disabled(self.project_saving)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.confirm_delete(
                            DeleteTarget::Project(edit_id_for_del.clone()),
                            window,
                            cx,
                        );
                    })),
            );
        }

        v_flex()
            .id("project-editor-page")
            .accessibility_id("tuka.project.editor")
            .role(Role::Main)
            .aria_label(editor_title)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                h_flex()
                    .h(px(46.))
                    .flex_shrink_0()
                    .justify_between()
                    .items_center()
                    .px_4()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        a11y_label("project-editor-bar-title", editor_title)
                            .text_sm()
                            .font_semibold(),
                    )
                    .child(
                        Button::new("proj-back-top")
                            .accessibility_id("tuka.project.back")
                            .accessibility_label("返回工作台")
                            .secondary()
                            .xsmall()
                            .label("返回工作台")
                            .disabled(self.project_saving)
                            .on_click(cx.listener(|this, _, window, cx| this.return_to_chat(window, cx))),
                    ),
            )
            .child(
                div()
                    .id("project-editor")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(720.))
                            .mx_auto()
                            .p_8()
                            .gap_4()
                            .child(
                                a11y_heading("project-editor-heading", 1, editor_title)
                                    .text_size(typography::PAGE_TITLE)
                                    .font_semibold(),
                            )
                            .child(
                                a11y_label(
                                    "project-editor-desc",
                                    "第一个目录用于运行终端命令和查看 Git 变更。可添加其他目录供任务读取。",
                                )
                                .text_sm()
                                .text_color(theme.muted_foreground),
                            )
                            .child(
                                a11y_label("project-name-label", "项目名称（可选）")
                                    .text_sm()
                                    .font_medium(),
                            )
                            .child(
                                Input::new(&self.project_name)
                                    .accessibility_id("tuka.project.name")
                                    .aria_label("项目名称，留空则自动使用主目录名称"),
                            )
                            .children(
                                (self.project_name.read(cx).value().trim().is_empty()
                                    && !self.project_roots.is_empty())
                                .then(|| {
                                    let derived = suggest_unique_project_name(
                                        &self.project_roots,
                                        &self.projects,
                                        &self.project_edit_id,
                                    );
                                    a11y_label(
                                        "project-name-derived-hint",
                                        format!("留空将自动使用主目录名称：「{derived}」"),
                                    )
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                }),
                            )
                            .child(a11y_heading("project-folders-heading", 2, "工作目录").text_sm().font_medium())
                            .child(folders)
                            .child(
                                Button::new("pick-project-roots")
                                    .accessibility_id("tuka.project.pick-roots")
                                    .accessibility_label("选择本地代码仓库文件夹，可多选")
                                    .secondary()
                                    .icon(Icon::new(IconName::FolderPlus).small())
                                    .label("选择文件夹（可多选）")
                                    .disabled(self.project_saving)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.pick_project_folders(cx)),
                                    ),
                            )
                            .child(
                                a11y_label(
                                    "project-editor-note",
                                    "保存后用于新任务；已有任务保留创建时的目录快照。AGENTS.md、TUKA.md 与本地 skills 会自动从磁盘加载。",
                                )
                                .text_xs()
                                .text_color(theme.muted_foreground),
                            )
                            .child(action_row),
                    ),
            )
    }

    fn render_workspace_inspector(
        &self,
        artifacts: &WorkArtifacts<'_>,
        on_work_action: &OnWorkAction,
        on_preview_image: &OnPreviewImage,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let border_color = cx.theme().border;
        let sidebar_bg = cx.theme().sidebar;
        let is_dark = self.is_dark;
        let (_, inspector_w, _) = self.pane_widths();
        let dirty_count = self.git_status.files.len();
        let touched = self.current_vm.touched_files();

        let close_inspector_tooltip = if cfg!(target_os = "macos") {
            "关闭右侧边栏 (⌘⇧B)"
        } else {
            "关闭右侧边栏 (Ctrl+Shift+B)"
        };
        let tab_bar = h_flex()
            .id("inspector-tab-list")
            .accessibility_id("tuka.inspector.tabs")
            .role(Role::TabList)
            .aria_orientation(Orientation::Horizontal)
            .aria_label("工作区检视器分类")
            .w_full()
            .h(px(46.))
            .flex_shrink_0()
            .items_center()
            .gap_1p5()
            .px_2p5()
            .border_b_1()
            .border_color(border_color.opacity(0.75))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_0p5()
                    .p_0p5()
                    .rounded(px(9.))
                    .bg(cx.theme().accent.opacity(if is_dark { 0.55 } else { 0.65 }))
                    .child(self.render_inspector_tab_btn(
                        "itab-changes",
                        "changes",
                        InspectorTab::Changes,
                        IconName::FileDiff,
                        if dirty_count > 0 {
                            format!("Git ({dirty_count})")
                        } else {
                            "Git".into()
                        },
                        if dirty_count > 0 {
                            format!("Git 变更，共 {dirty_count} 个文件")
                        } else {
                            "Git 变更".into()
                        },
                        cx,
                    ))
                    .child(self.render_inspector_tab_btn(
                        "itab-context",
                        "context",
                        InspectorTab::Context,
                        IconName::Layers,
                        "上下文".into(),
                        "工作区上下文".into(),
                        cx,
                    ))
                    .child(self.render_inspector_tab_btn(
                        "itab-touched",
                        "touched",
                        InspectorTab::Touched,
                        IconName::FilePen,
                        if touched.is_empty() {
                            "文件".into()
                        } else {
                            format!("文件 ({})", touched.len())
                        },
                        if touched.is_empty() {
                            "本轮改动文件".into()
                        } else {
                            format!("本轮改动文件，共 {} 个", touched.len())
                        },
                        cx,
                    ))
                    .child(self.render_inspector_tab_btn(
                        "itab-artifacts",
                        "artifacts",
                        InspectorTab::Artifacts,
                        IconName::FileText,
                        if artifacts.pending().is_some() {
                            "产物 · 待审".into()
                        } else {
                            "产物".into()
                        },
                        if artifacts.pending().is_some() {
                            "会话产物，有待审方案".into()
                        } else {
                            "会话产物".into()
                        },
                        cx,
                    )),
            )
            .child(
                Button::new("close-inspector")
                    .accessibility_id("tuka.inspector.close")
                    .accessibility_label(close_inspector_tooltip)
                    .tooltip(close_inspector_tooltip)
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::X).xsmall())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_inspector();
                        this.restore_focus_after_inspector_hide(window, cx);
                        cx.notify();
                    })),
            );

        let (panel_key, panel_label, body): (&str, &str, gpui::AnyElement) =
            match self.inspector_tab {
                InspectorTab::Changes => (
                    "changes",
                    "Git 变更",
                    self.render_git_changes_tab(cx).into_any_element(),
                ),
                InspectorTab::Context => (
                    "context",
                    "工作区上下文",
                    self.render_context_tab(cx).into_any_element(),
                ),
                InspectorTab::Touched => (
                    "touched",
                    "本轮改动文件",
                    self.render_touched_files_tab(&touched, cx)
                        .into_any_element(),
                ),
                InspectorTab::Artifacts => (
                    "artifacts",
                    "会话产物",
                    self.render_artifacts_tab(artifacts, on_work_action, on_preview_image, cx),
                ),
            };

        v_flex()
            .id("workspace-inspector")
            .accessibility_id("tuka.inspector")
            .role(Role::Complementary)
            .aria_label("工作区检视器")
            .w(px(inspector_w))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .border_l_1()
            .border_color(border_color)
            .bg(sidebar_bg)
            .child(tab_bar)
            .child(
                v_flex()
                    .id("inspector-tab-panel")
                    .accessibility_id(format!("tuka.inspector.panel.{panel_key}"))
                    .role(Role::TabPanel)
                    .aria_label(panel_label)
                    .flex_1()
                    .min_h_0()
                    .child(body),
            )
    }

    fn render_inspector_tab_btn(
        &self,
        id: &'static str,
        key: &'static str,
        tab: InspectorTab,
        icon: IconName,
        label: String,
        aria_label: String,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let active = self.inspector_tab == tab;
        let is_dark = self.is_dark;
        let active_bg = cx.theme().popover;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let hover_bg = cx.theme().popover.opacity(0.55);
        let transparent_bg = cx.theme().transparent;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let ring = cx.theme().ring;
        let mut btn = h_flex()
            .id(id)
            .accessibility_id(format!("tuka.inspector.tab.{key}"))
            .role(Role::Tab)
            .aria_label(aria_label)
            .aria_selected(active)
            .aria_position_in_set(tab.index() + 1)
            .aria_size_of_set(InspectorTab::ALL.len())
            .track_focus(&self.inspector_tab_focus[tab.index()])
            .tab_stop(true)
            .cursor_pointer()
            .flex_1()
            .min_w_0()
            .justify_center()
            .items_center()
            .gap_1()
            .px_1p5()
            .py_1()
            .rounded(px(7.))
            .border_1()
            .border_color(if active { card_border } else { transparent_bg })
            .focus_visible(move |s| s.border_color(ring))
            .text_size(typography::CHROME_LABEL)
            .font_weight(if active {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .bg(if active { active_bg } else { transparent_bg })
            .text_color(if active { fg } else { muted_fg })
            .hover(move |s| {
                if active {
                    s.bg(active_bg)
                } else {
                    s.bg(hover_bg)
                }
            })
            .child(Icon::new(icon).xsmall())
            .child(div().truncate().child(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.inspector_tab = tab;
                if tab == InspectorTab::Changes {
                    this.refresh_git_status(cx);
                }
                cx.notify();
            }))
            .on_key_down(cx.listener(move |this, event, window, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.inspector_tab = tab;
                    if tab == InspectorTab::Changes {
                        this.refresh_git_status(cx);
                    }
                    cx.notify();
                } else if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "left" | "right")
                {
                    cx.stop_propagation();
                    let next_tab = tab.adjacent(event.keystroke.key == "right");
                    this.inspector_tab = next_tab;
                    this.inspector_tab_focus[next_tab.index()].focus(window, cx);
                    if next_tab == InspectorTab::Changes {
                        this.refresh_git_status(cx);
                    }
                    cx.notify();
                }
            }));
        if active {
            btn = btn.shadow_xs();
        }
        btn
    }

    fn render_git_changes_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let mut col = v_flex()
            .id("inspector-git-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_2p5();

        if !self.git_status.is_repo {
            let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
            return col.child(
                v_flex()
                    .id("inspector-git-no-repo")
                    .role(Role::Status)
                    .aria_label("未检测到 Git 仓库。选择一个 Git 仓库目录，即可查看分支、变更文件和逐行差异。")
                    .p_5()
                    .gap_3()
                    .items_center()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .shadow_xs()
                    .child(
                        h_flex()
                            .size(px(38.))
                            .justify_center()
                            .items_center()
                            .rounded(px(10.))
                            .bg(theme.muted)
                            .border_1()
                            .border_color(card_border)
                            .child(
                                Icon::new(IconName::GitBranch)
                                    .small()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        v_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .child("未检测到 Git 仓库"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("打开一个 Git 仓库作为项目，即可在此查看分支、改动文件与逐行 Diff。"),
                            ),
                    )
                    .child(
                        Button::new("inspector-git-open-folder")
                            .accessibility_id("tuka.inspector.git.open-folder")
                            .accessibility_label("打开本地 Git 仓库目录")
                            .secondary()
                            .small()
                            .icon(Icon::new(IconName::FolderPlus).xsmall())
                            .label("打开本地项目文件夹…")
                            .disabled(self.project_saving)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.quick_add_project(window, cx);
                            })),
                    ),
            );
        }

        let mut repo_summary = format!("Git 分支 {}", self.git_status.branch);
        if self.git_status.ahead > 0 {
            repo_summary.push_str(&format!("，领先 {} 个提交", self.git_status.ahead));
        }
        if self.git_status.behind > 0 {
            repo_summary.push_str(&format!("，落后 {} 个提交", self.git_status.behind));
        }
        if self.git_status.total_added > 0 || self.git_status.total_removed > 0 {
            repo_summary.push_str(&format!(
                "，新增 {} 行，删除 {} 行",
                self.git_status.total_added, self.git_status.total_removed
            ));
        }

        // Repo branch & diff stat header
        let mut stat_row = h_flex()
            .id("inspector-git-summary")
            .accessibility_id("tuka.inspector.git.summary")
            .role(Role::Status)
            .aria_label(repo_summary)
            .items_center()
            .gap_2()
            .flex_1()
            .min_w_0()
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        Icon::new(IconName::GitBranch)
                            .xsmall()
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .font_family(theme.mono_font_family.clone())
                            .truncate()
                            .child(self.git_status.branch.clone()),
                    ),
            );

        if self.git_status.ahead > 0 {
            stat_row = stat_row.child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.info)
                    .child(format!("↑{}", self.git_status.ahead)),
            );
        }
        if self.git_status.behind > 0 {
            stat_row = stat_row.child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.warning)
                    .child(format!("↓{}", self.git_status.behind)),
            );
        }
        if self.git_status.total_added > 0 {
            stat_row = stat_row.child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.success)
                    .child(format!("+{}", self.git_status.total_added)),
            );
        }
        if self.git_status.total_removed > 0 {
            stat_row = stat_row.child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.danger)
                    .child(format!("-{}", self.git_status.total_removed)),
            );
        }

        col = col.child(
            h_flex()
                .justify_between()
                .items_center()
                .gap_1()
                .child(stat_row)
                .child(
                    Button::new("refresh-git-btn")
                        .accessibility_id("tuka.inspector.git.refresh")
                        .accessibility_label("刷新 Git 变更状态")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::RefreshCw).xsmall())
                        .disabled(self.git_loading)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_git_status(cx))),
                ),
        );

        if !self.git_status.error.is_empty() {
            col = col.child(
                a11y_alert("inspector-git-error", self.git_status.error.clone())
                    .p_2()
                    .rounded_md()
                    .bg(theme.danger.opacity(0.1))
                    .text_xs()
                    .text_color(theme.danger),
            );
        }

        if self.git_status.files.is_empty() {
            col = col.child(
                h_flex()
                    .id("inspector-git-clean")
                    .role(Role::Status)
                    .aria_label("工作树干净，暂无未提交改动")
                    .items_center()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .bg(theme.success.opacity(0.08))
                    .border_1()
                    .border_color(theme.success.opacity(0.3))
                    .child(
                        Icon::new(IconName::CircleCheck)
                            .xsmall()
                            .text_color(theme.success),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("工作树干净，暂无未提交改动"),
                    ),
            );
            return col;
        }

        // One-click ask agent to review current diff
        let review_disabled = self.current_vm.running || self.models.is_empty();
        let review_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let review_hover_border = crate::ui::theme::focused_card_border(self.is_dark);
        let review_bg = theme.popover;
        let review_hover_bg = theme.secondary;
        col = col.child(
            h_flex()
                .id("ask-review-git-btn")
                .accessibility_id("tuka.inspector.git.review")
                .role(Role::Button)
                .aria_label("让 Agent 审查当前 Git 变更")
                .focusable()
                .tab_stop(!review_disabled)
                .w_full()
                .h(px(30.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .border_1()
                .border_color(review_border)
                .bg(review_bg)
                .shadow_xs()
                .text_xs()
                .font_medium()
                .text_color(if review_disabled {
                    theme.muted_foreground.opacity(0.6)
                } else {
                    theme.foreground
                })
                .when(!review_disabled, |btn| {
                    btn.cursor_pointer()
                        .hover(move |s| s.bg(review_hover_bg).border_color(review_hover_border))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dispatch_message(
                                "请检查当前工作区的 git status 和 git diff，逐文件做一次代码审查，指出潜在缺陷、边界问题和改进建议。".into(),
                                cx,
                            );
                        }))
                        .on_key_down(cx.listener(|this, event, _, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                this.dispatch_message(
                                    "请检查当前工作区的 git status 和 git diff，逐文件做一次代码审查，指出潜在缺陷、边界问题和改进建议。".into(),
                                    cx,
                                );
                            }
                        }))
                })
                .child(
                    Icon::new(IconName::Sparkles)
                        .xsmall()
                        .text_color(if review_disabled {
                            theme.muted_foreground.opacity(0.6)
                        } else {
                            theme.primary
                        }),
                )
                .child("让 Agent 审查当前变更"),
        );

        // Changed files list (filename-first so basenames are never truncated)
        let file_count = self.git_status.files.len();
        let mut files_box = v_flex()
            .id("git-changed-files-list")
            .accessibility_id("tuka.inspector.git.files")
            .role(Role::List)
            .aria_label("Git 变更文件列表")
            .gap_0p5();
        for (idx, file) in self.git_status.files.iter().enumerate() {
            let active = self.selected_diff_path == file.path;
            let file_path_click = file.path.clone();
            let file_path_key = file.path.clone();
            let (filename, parent_dir) = split_filename_dir(&file.path);
            let status_color = match file.status.as_str() {
                "A" | "?" => theme.success,
                "D" => theme.danger,
                "R" => theme.info,
                _ => theme.warning,
            };
            let status_word = match file.status.as_str() {
                "A" => "新增",
                "?" => "未跟踪",
                "D" => "删除",
                "R" => "重命名",
                "M" => "修改",
                other => other,
            };
            let mut file_aria = format!("{status_word} {}", file.path);
            if file.staged {
                file_aria.push_str("，已暂存");
            }
            if file.added > 0 {
                file_aria.push_str(&format!("，新增 {} 行", file.added));
            }
            if file.removed > 0 {
                file_aria.push_str(&format!("，删除 {} 行", file.removed));
            }

            let mut path_col = v_flex().flex_1().min_w_0().child(
                div()
                    .text_xs()
                    .font_medium()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.foreground)
                    .truncate()
                    .child(filename.to_string()),
            );
            if !parent_dir.is_empty() {
                path_col = path_col.child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(parent_dir.to_string()),
                );
            }

            files_box = files_box.child(
                h_flex()
                    .id(named_id(SharedString::from(format!("gfile:{idx}"))))
                    .accessibility_id(format!("tuka.inspector.git.file.{idx}"))
                    .role(Role::ListItem)
                    .aria_label(file_aria)
                    .aria_selected(active)
                    .aria_position_in_set(idx + 1)
                    .aria_size_of_set(file_count)
                    .focusable()
                    .tab_stop(true)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.transparent)
                    .focus_visible(move |s| s.border_color(ring))
                    .cursor_pointer()
                    .bg(if active {
                        theme.secondary
                    } else {
                        theme.transparent
                    })
                    .hover(|s| s.bg(theme.secondary.opacity(0.65)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.load_file_diff(file_path_click.clone(), cx);
                    }))
                    .on_key_down(cx.listener(move |this, event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            this.load_file_diff(file_path_key.clone(), cx);
                        }
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(18.))
                                    .flex_shrink_0()
                                    .text_center()
                                    .rounded_sm()
                                    .bg(status_color.opacity(0.16))
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(status_color)
                                    .child(file.status.clone()),
                            )
                            .child(path_col),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .child(if file.staged {
                                div()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme.info.opacity(0.14))
                                    .text_color(theme.info)
                                    .child("S")
                            } else {
                                div()
                            })
                            .child(if file.added > 0 {
                                div()
                                    .text_color(theme.success)
                                    .child(format!("+{}", file.added))
                            } else {
                                div()
                            })
                            .child(if file.removed > 0 {
                                div()
                                    .text_color(theme.danger)
                                    .child(format!("-{}", file.removed))
                            } else {
                                div()
                            }),
                    ),
            );
        }

        if !self.selected_diff_path.is_empty() && !self.diff_fullscreen {
            col = col.child(
                div()
                    .id("git-files-bounded")
                    .max_h(px(230.))
                    .overflow_y_scrollbar()
                    .child(files_box),
            );
        } else {
            col = col.child(files_box);
        }

        // Selected file Diff preview pane (hidden in sidebar when fullscreen diff is open in center)
        if !self.selected_diff_path.is_empty() && !self.diff_fullscreen {
            let path_for_copy = self.selected_diff_path.clone();
            let (diff_file, _) = split_filename_dir(&self.selected_diff_path);
            let mut diff_card = v_flex()
                .id("inspector-diff-preview")
                .accessibility_id("tuka.inspector.git.diff-preview")
                .role(Role::Region)
                .aria_label(format!("文件 {} 的 Diff 预览", self.selected_diff_path))
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .overflow_hidden()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_1()
                        .px_2p5()
                        .py_1p5()
                        .bg(theme.secondary.opacity(0.6))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            a11y_label_with(
                                "inspector-diff-title",
                                self.selected_diff_path.clone(),
                                diff_file.to_string(),
                            )
                            .flex_1()
                            .text_xs()
                            .font_medium()
                            .font_family(theme.mono_font_family.clone())
                            .truncate(),
                        )
                        .child(
                            h_flex()
                                .gap_0p5()
                                .flex_shrink_0()
                                .child(
                                    Button::new("expand-diff-btn")
                                        .accessibility_id("tuka.inspector.git.diff.expand")
                                        .accessibility_label(if self.diff_fullscreen {
                                            "退出全屏 Diff"
                                        } else {
                                            "全屏查看 Diff"
                                        })
                                        .ghost()
                                        .xsmall()
                                        .icon(
                                            Icon::new(if self.diff_fullscreen {
                                                IconName::Minimize
                                            } else {
                                                IconName::Maximize
                                            })
                                            .xsmall(),
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.diff_fullscreen = !this.diff_fullscreen;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    copy_button(
                                        "cp-diff-path",
                                        path_for_copy,
                                        "复制当前差异文件路径",
                                        None,
                                        cx,
                                    )
                                    .accessibility_id("tuka.inspector.git.diff.copy-path"),
                                )
                                .child(
                                    Button::new("close-diff-btn")
                                        .accessibility_id("tuka.inspector.git.diff.close")
                                        .accessibility_label("关闭 Diff 预览")
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::X).xsmall())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.selected_diff_path.clear();
                                            this.selected_diff = None;
                                            this.diff_fullscreen = false;
                                            cx.notify();
                                        })),
                                ),
                        ),
                );

            if self.diff_loading {
                diff_card = diff_card.child(
                    h_flex()
                        .id("inspector-diff-loading")
                        .role(Role::Status)
                        .aria_label("正在加载 Diff")
                        .items_center()
                        .gap_2()
                        .p_3()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(Spinner::new().xsmall())
                        .child("正在加载 Diff…"),
                );
            } else if let Some(diff) = &self.selected_diff {
                if diff.diff.trim().is_empty() {
                    diff_card = diff_card.child(
                        a11y_status(
                            "inspector-diff-empty",
                            "无文本差异内容",
                            "（无文本差异内容）",
                        )
                        .p_3()
                        .text_xs()
                        .text_color(theme.muted_foreground),
                    );
                } else {
                    diff_card = diff_card.child(
                        div()
                            .id("insp-diff-scroll")
                            .max_h(px(380.))
                            .overflow_y_scrollbar()
                            .child(render_unified_diff_view(
                                SharedString::from(format!("insp-diff:{}", diff.path)),
                                &diff.diff,
                                Some(200),
                                cx,
                            )),
                    );
                    if diff.truncated {
                        diff_card = diff_card.child(
                            a11y_status(
                                "inspector-diff-truncated",
                                "Diff 内容较长，已截断至 128 KiB",
                                "Diff 内容较长，已截断至 128 KiB",
                            )
                            .px_2p5()
                            .py_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.warning),
                        );
                    }
                }
            }
            col = col.child(diff_card);
        }

        col
    }

    fn render_context_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let selected = self
            .projects
            .iter()
            .find(|p| p.id == self.selected_project)
            .cloned();
        let name = self.active_project_name();

        let mut panel = v_flex()
            .id("inspector-context-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_3();

        // Project header
        if self.workspace_loading {
            panel = panel.child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child("正在刷新工作区上下文…"),
            );
        }

        let mut header = h_flex().justify_between().items_center().child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(IconName::FolderOpen)
                        .xsmall()
                        .text_color(theme.primary),
                )
                .child(
                    a11y_heading("inspector-context-project-name", 2, name)
                        .accessibility_id("tuka.inspector.context.project-name")
                        .text_sm()
                        .font_semibold(),
                ),
        );
        if let Some(project) = selected {
            let project_for_add = project.clone();
            let project_for_edit = project.clone();
            let project_id_for_del = project.id.clone();
            let project_name_for_del = project.name.clone();
            header = header.child(
                h_flex()
                    .items_center()
                    .gap_0p5()
                    .child(
                        Button::new("context-add-project-root")
                            .accessibility_id("tuka.inspector.context.add-root")
                            .accessibility_label("向当前项目添加文件夹")
                            .tooltip("添加文件夹到项目")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::FolderPlus).xsmall())
                            .disabled(self.project_saving)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.append_folders_to_project(project_for_add.clone(), cx);
                            })),
                    )
                    .child(
                        Button::new("edit-project")
                            .accessibility_id("tuka.inspector.context.edit-project")
                            .accessibility_label("编辑项目目录")
                            .tooltip("编辑项目")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Pencil).xsmall())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_project(Some(project_for_edit.clone()), window, cx)
                            })),
                    )
                    .child(
                        Button::new("context-delete-project")
                            .accessibility_id("tuka.inspector.context.delete-project")
                            .accessibility_label(format!("删除项目 {project_name_for_del}"))
                            .tooltip("删除项目")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Trash).xsmall().text_color(theme.danger))
                            .disabled(self.project_saving)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_delete(
                                    DeleteTarget::Project(project_id_for_del.clone()),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            );
        } else {
            header = header.child(
                Button::new("context-quick-add-project")
                    .accessibility_id("tuka.inspector.context.add-project")
                    .accessibility_label("打开本地文件夹作为项目")
                    .tooltip("打开本地文件夹作为项目")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::FolderPlus).xsmall())
                    .label("打开目录")
                    .disabled(self.project_saving)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.quick_add_project(window, cx);
                    })),
            );
        }
        panel = panel.child(header);

        if !self.current_vm.session_id.is_empty() {
            panel = panel.child(
                a11y_label(
                    "inspector-context-snapshot",
                    "此任务锁定创建时的工作区目录快照",
                )
                .text_xs()
                .text_color(theme.muted_foreground),
            );
        }

        // Workspace roots with quick actions (Finder, Terminal, Copy)
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        if !self.workspace_context.roots.is_empty() {
            let root_count = self.workspace_context.roots.len();
            let mut roots_list = v_flex()
                .id("inspector-roots-list")
                .accessibility_id("tuka.inspector.context.roots")
                .role(Role::List)
                .aria_label("工作区目录")
                .gap_2();
            for (index, path) in self.workspace_context.roots.iter().enumerate() {
                let p_finder = path.clone();
                let p_term = path.clone();
                let p_copy = path.clone();
                let copy_key = format!("insp-root-copy:{index}");
                let is_copied =
                    cx.global::<CopyFeedback>().copied_key.as_deref() == Some(copy_key.as_str());
                let kind = if index == 0 {
                    "默认工作目录"
                } else {
                    "附加目录"
                };
                let short_path = abbreviate_home(path);
                roots_list = roots_list.child(
                    v_flex()
                        .id(named_id(format!("insp-root:{index}")))
                        .role(Role::ListItem)
                        .aria_position_in_set(index + 1)
                        .aria_size_of_set(root_count)
                        .gap_1()
                        .p_3()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(card_border)
                        .bg(theme.popover)
                        .shadow_xs()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    a11y_label(named_id(format!("insp-root:{index}:kind")), kind)
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(if index == 0 {
                                            theme.foreground
                                        } else {
                                            theme.muted_foreground
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .gap_0p5()
                                        .child(
                                            Button::new(named_id(SharedString::from(format!(
                                                "root-term:{index}"
                                            ))))
                                            .accessibility_id(format!(
                                                "tuka.inspector.context.root.{index}.terminal"
                                            ))
                                            .accessibility_label(format!(
                                                "在终端中打开 {short_path}"
                                            ))
                                            .tooltip("在终端中打开")
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(IconName::Terminal)
                                                    .xsmall()
                                                    .text_color(theme.muted_foreground),
                                            )
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                this.open_in_terminal(p_term.clone());
                                            })),
                                        )
                                        .child(
                                            Button::new(named_id(SharedString::from(format!(
                                                "root-finder:{index}"
                                            ))))
                                            .accessibility_id(format!(
                                                "tuka.inspector.context.root.{index}.finder"
                                            ))
                                            .accessibility_label(if cfg!(target_os = "windows") {
                                                format!("在资源管理器中打开 {short_path}")
                                            } else {
                                                format!("在访达中打开 {short_path}")
                                            })
                                            .tooltip(if cfg!(target_os = "windows") {
                                                "在资源管理器中打开"
                                            } else {
                                                "在访达中打开"
                                            })
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(IconName::ExternalLink)
                                                    .xsmall()
                                                    .text_color(theme.muted_foreground),
                                            )
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                this.open_in_finder(p_finder.clone());
                                            })),
                                        )
                                        .child(
                                            Button::new(named_id(SharedString::from(format!(
                                                "root-copy:{index}"
                                            ))))
                                            .accessibility_id(format!(
                                                "tuka.inspector.context.root.{index}.copy"
                                            ))
                                            .accessibility_label(format!(
                                                "复制目录路径 {short_path}"
                                            ))
                                            .tooltip(if is_copied {
                                                "已复制路径"
                                            } else {
                                                "复制路径"
                                            })
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(if is_copied {
                                                    IconName::CircleCheck
                                                } else {
                                                    IconName::Copy
                                                })
                                                .xsmall()
                                                .text_color(if is_copied {
                                                    theme.success
                                                } else {
                                                    theme.muted_foreground
                                                }),
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.copy_with_feedback(
                                                    copy_key.clone(),
                                                    p_copy.clone(),
                                                    cx,
                                                );
                                            })),
                                        ),
                                ),
                        )
                        .child(
                            a11y_label(named_id(format!("insp-root:{index}:path")), short_path)
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .truncate(),
                        ),
                );
            }
            panel = panel.child(roots_list);
        }

        // AGENTS.md / TUKA.md rules
        let rule_count = self.workspace_context.instructions.len();
        panel = panel.child(
            h_flex()
                .justify_between()
                .items_center()
                .pt_1()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::BookOpen)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            a11y_heading_with(
                                "inspector-rules-heading",
                                3,
                                format!("工作区规则，共 {rule_count} 条"),
                                format!("工作区规则 · {rule_count}"),
                            )
                            .text_xs()
                            .font_semibold(),
                        ),
                )
                .child(
                    Button::new("refresh-context")
                        .accessibility_id("tuka.inspector.context.refresh")
                        .accessibility_label("刷新工作区规则与本地技能")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::RefreshCw).xsmall())
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_workspace(cx))),
                ),
        );

        if self.workspace_context.instructions.is_empty() {
            panel = panel.child(
                a11y_status(
                    "inspector-rules-empty",
                    "未发现根级 AGENTS.md / TUKA.md 规则",
                    "未发现根级 AGENTS.md / TUKA.md 规则",
                )
                .text_xs()
                .text_color(theme.muted_foreground),
            );
        } else {
            let mut rules_list = v_flex()
                .id("inspector-rules-list")
                .accessibility_id("tuka.inspector.context.rules")
                .role(Role::List)
                .aria_label("已加载规则文件")
                .gap_2();
            for (idx, rule) in self.workspace_context.instructions.iter().enumerate() {
                rules_list = rules_list.child(
                    v_flex()
                        .id(named_id(format!("insp-rule:{idx}")))
                        .role(Role::ListItem)
                        .aria_position_in_set(idx + 1)
                        .aria_size_of_set(rule_count)
                        .gap_1()
                        .px_3()
                        .py_2()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(card_border)
                        .bg(theme.popover)
                        .child(
                            a11y_label(
                                named_id(format!("insp-rule:{idx}:path")),
                                abbreviate_home(&rule.path),
                            )
                            .text_xs()
                            .font_medium()
                            .font_family(theme.mono_font_family.clone())
                            .truncate(),
                        )
                        .child(
                            a11y_label(
                                named_id(format!("insp-rule:{idx}:scope")),
                                format!("范围：{}", abbreviate_home(&rule.scope)),
                            )
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        ),
                );
            }
            panel = panel.child(rules_list);
        }

        // Local skills
        let skill_count = self.workspace_context.skills.len();
        panel = panel.child(
            h_flex()
                .items_center()
                .gap_1p5()
                .pt_1()
                .child(
                    Icon::new(IconName::Sparkles)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    a11y_heading_with(
                        "inspector-skills-heading",
                        3,
                        format!("本地技能，共 {skill_count} 个"),
                        format!("本地技能 · {skill_count}"),
                    )
                    .text_xs()
                    .font_semibold(),
                ),
        );

        if !self.workspace_context.skills.is_empty() {
            let mut skills_list = v_flex()
                .id("inspector-skills-list")
                .accessibility_id("tuka.inspector.context.skills")
                .role(Role::List)
                .aria_label("本地技能列表")
                .gap_1p5();
            let skill_hover_bg = theme.secondary.opacity(0.75);
            for (idx, skill) in self.workspace_context.skills.iter().enumerate() {
                let key = skill.path.clone();
                let key_kb = key.clone();
                let expanded = self.expanded_skills.contains(&key);
                let skill_ref = format!("请读取并使用技能 {} ({})：", skill.name, skill.path);
                let mut row = v_flex()
                    .id(named_id(format!("insp-skill:{idx}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(idx + 1)
                    .aria_size_of_set(skill_count)
                    .gap_1p5()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .px_2()
                    .py_1p5()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .id(named_id(SharedString::from(format!(
                                        "context-skill:{idx}:{key}"
                                    ))))
                                    .accessibility_id(format!(
                                        "tuka.inspector.context.skill.{idx}.toggle"
                                    ))
                                    .role(Role::Button)
                                    .aria_label(format!("技能 {}", skill.name))
                                    .aria_expanded(expanded)
                                    .focusable()
                                    .tab_stop(true)
                                    .cursor_pointer()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .justify_start()
                                    .gap_1p5()
                                    .px_1p5()
                                    .py_1()
                                    .rounded(px(6.))
                                    .hover(move |s| s.bg(skill_hover_bg))
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.expanded_skills.remove(&key) {
                                            this.expanded_skills.insert(key.clone());
                                        }
                                        cx.notify();
                                    }))
                                    .on_key_down(cx.listener(move |this, event, _, cx| {
                                        if is_activation_key(event) {
                                            cx.stop_propagation();
                                            if !this.expanded_skills.remove(&key_kb) {
                                                this.expanded_skills.insert(key_kb.clone());
                                            }
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        Icon::new(if expanded {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                    )
                                    .child(div().flex_1().min_w_0().truncate().child(skill.name.clone())),
                            )
                            .child(
                                Button::new(named_id(SharedString::from(format!(
                                    "use-skill:{idx}:{}",
                                    skill.name
                                ))))
                                .accessibility_id(format!("tuka.inspector.context.skill.{idx}.use"))
                                .accessibility_label(format!("在指令中引用技能 {}", skill.name))
                                .tooltip("插入技能引用到输入框")
                                .secondary()
                                .xsmall()
                                .label("引用")
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.pending_composer_insert = Some(skill_ref.clone());
                                        cx.notify();
                                    },
                                )),
                            ),
                    );
                if expanded {
                    row = row
                        .child(
                            a11y_label(
                                named_id(format!("insp-skill:{idx}:desc")),
                                skill.description.clone(),
                            )
                            .text_xs()
                            .text_color(theme.muted_foreground),
                        )
                        .child(
                            a11y_label(
                                named_id(format!("insp-skill:{idx}:path")),
                                abbreviate_home(&skill.path),
                            )
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground),
                        );
                }
                skills_list = skills_list.child(row);
            }
            panel = panel.child(skills_list);
        }

        for (idx, warning) in self.workspace_context.warnings.iter().enumerate() {
            panel = panel.child(
                a11y_alert(named_id(format!("insp-warning:{idx}")), warning.clone())
                    .p_2()
                    .rounded_md()
                    .bg(theme.danger.opacity(0.1))
                    .text_xs()
                    .text_color(theme.danger),
            );
        }
        panel
    }

    fn render_touched_files_tab(
        &self,
        touched: &[crate::state::session_vm::TouchedFileItem],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let mut col = v_flex()
            .id("inspector-touched-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_2();

        if touched.is_empty() {
            let empty_msg = "当前任务尚未修改任何文件。";
            let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
            return col.child(
                v_flex()
                    .id("inspector-touched-empty")
                    .role(Role::Status)
                    .aria_label(empty_msg)
                    .p_5()
                    .gap_2p5()
                    .items_center()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .shadow_xs()
                    .child(
                        h_flex()
                            .size(px(38.))
                            .justify_center()
                            .items_center()
                            .rounded(px(10.))
                            .bg(theme.muted)
                            .border_1()
                            .border_color(card_border)
                            .child(
                                Icon::new(IconName::FilePen)
                                    .small()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child("暂无本轮改动文件"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(empty_msg),
                    ),
            );
        }

        let touched_count = touched.len();
        let mut list = v_flex()
            .id("inspector-touched-list")
            .accessibility_id("tuka.inspector.touched.list")
            .role(Role::List)
            .aria_label("本轮已修改文件列表")
            .gap_2();

        let ws_root_norm = self
            .workspace_context
            .roots
            .first()
            .map(String::as_str)
            .unwrap_or("")
            .trim_end_matches(['/', '\\']);
        for (idx, item) in touched.iter().enumerate() {
            let p_diff = item.path.clone();
            let p_copy = item.path.clone();
            let full_path = item.path.clone();
            let (filename, raw_parent_dir) = split_filename_dir(&item.path);
            let short_dir = if raw_parent_dir.is_empty() {
                String::new()
            } else if !ws_root_norm.is_empty()
                && let Some(rel) = raw_parent_dir
                    .strip_prefix(ws_root_norm)
                    .map(|s| s.trim_start_matches(['/', '\\']))
            {
                if rel.is_empty() {
                    ".".to_string()
                } else {
                    rel.to_string()
                }
            } else {
                abbreviate_home(raw_parent_dir)
            };
            let (label, icon, badge_color) = crate::ui::chat_view::file_op_style(item.op, cx);
            let op_badge = if item.count > 1 {
                format!("{label} ×{}", item.count)
            } else {
                label.to_string()
            };
            list = list.child(
                h_flex()
                    .id(named_id(format!("insp-touched:{idx}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(idx + 1)
                    .aria_size_of_set(touched_count)
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(crate::ui::theme::subtle_card_border(self.is_dark))
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(Icon::new(icon).xsmall().text_color(badge_color))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .child(
                                                a11y_label_with(
                                                    named_id(format!("insp-touched:{idx}:name")),
                                                    item.path.clone(),
                                                    filename.to_string(),
                                                )
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .font_medium()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_color(theme.foreground)
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(full_path.clone())
                                                        .build(window, cx)
                                                })
                                                .truncate(),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_1p5()
                                                    .py_px()
                                                    .rounded_full()
                                                    .bg(badge_color.opacity(0.12))
                                                    .text_size(gpui::rems(10.5 / typography::REM_BASE_PX))
                                                    .font_medium()
                                                    .text_color(badge_color)
                                                    .child(op_badge),
                                            ),
                                    )
                                    .when(!short_dir.is_empty(), |col| {
                                        col.child(
                                            a11y_label(
                                                named_id(format!("insp-touched:{idx}:meta")),
                                                short_dir.clone(),
                                            )
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .truncate(),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_0p5()
                            .flex_shrink_0()
                            .child(
                                Button::new(named_id(SharedString::from(format!("tf-diff:{idx}"))))
                                    .accessibility_id(format!("tuka.inspector.touched.{idx}.diff"))
                                    .accessibility_label(format!("查看 {} 的 Diff", item.path))
                                    .ghost()
                                    .xsmall()
                                    .label("Diff")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.load_file_diff(p_diff.clone(), cx);
                                    })),
                            )
                            .child(
                                copy_button(
                                    format!("tf-cp:{idx}:{}", item.path),
                                    p_copy,
                                    "复制文件路径",
                                    None,
                                    cx,
                                )
                                .accessibility_id(format!("tuka.inspector.touched.{idx}.copy")),
                            ),
                    ),
            );
        }
        col = col.child(list);
        col
    }

    fn render_task_list(
        &self,
        scope: TaskListScope,
        row_id_prefix: &str,
        show_project_subtitle: bool,
        excluded_ids: &HashSet<String>,
        override_items: Option<Vec<SessionListItem>>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let is_dark = self.is_dark;
        let quiet = crate::ui::theme::quiet_text(is_dark);
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let tasks = self.task_lists.get(&scope);
        let search_query_active = matches!(scope, TaskListScope::Search);
        let project = match &scope {
            TaskListScope::Project(id) => Some(id.clone()),
            _ => None,
        };
        let has_excluded_project_items = project.as_deref().is_some_and(|project_id| {
            self.task_lists
                .values()
                .flat_map(|list| &list.page.sessions)
                .chain(self.active_session_cache.values())
                .any(|item| {
                    item.project_id == project_id && excluded_ids.contains(&item.id)
                })
        });
        let source_items = override_items.as_deref().unwrap_or_else(|| {
            tasks
                .map(|tasks| tasks.page.sessions.as_slice())
                .unwrap_or_default()
        });
        let sessions: Vec<_> = source_items
            .iter()
            .filter(|item| {
                !self.deleting_sessions.contains(&item.id) && !excluded_ids.contains(&item.id)
            })
            .collect();
        let show_all = tasks.is_some_and(|tasks| tasks.show_all);
        let preview_limit = if override_items.is_some() {
            usize::MAX
        } else {
            match &scope {
                TaskListScope::Project(_) => PROJECT_TASK_PREVIEW_LIMIT,
                TaskListScope::Global => match self.sidebar_group_by {
                    SidebarGroupBy::Flat => FLAT_TASK_PREVIEW_LIMIT,
                    SidebarGroupBy::Time | SidebarGroupBy::Status => {
                        GROUPED_GLOBAL_PREVIEW_LIMIT
                    }
                    SidebarGroupBy::Project => TASK_PREVIEW_LIMIT,
                },
                TaskListScope::Search | TaskListScope::Pinned => TASK_PREVIEW_LIMIT,
            }
        };
        let total_sessions = if show_all {
            sessions.len()
        } else {
            sessions.len().min(preview_limit)
        };
        let suffix = format!(".{row_id_prefix}");

        let mut list = v_flex()
            .id(named_id(format!("sidebar-sessions{suffix}")))
            .accessibility_id(format!("tuka.sidebar.sessions{suffix}"))
            .role(Role::List)
            .aria_label("开发任务列表")
            .w_full()
            .flex_shrink_0()
            .gap_0p5();

        let active_session_id = self
            .loading_session_id
            .as_deref()
            .unwrap_or(self.current_vm.session_id.as_str());
        for (idx, item) in sessions.iter().copied().take(total_sessions).enumerate() {
            let active = self.active_page == ActivePage::Chat && active_session_id == item.id;
            let is_running = self.running_sessions.contains(&item.id);
            let waiting_answer = self.pending_questions.contains_key(&item.id);
            let sid_open_click = item.id.clone();
            let sid_open_key = item.id.clone();
            let pinned = item.pinned;
            let title = if item.title.is_empty() {
                "新对话".to_string()
            } else {
                item.title.clone()
            };

            let badge = match item.source.as_str() {
                "feishu" => Some("飞书"),
                "schedule" => Some("定时"),
                _ => None,
            };

            let mut meta_parts = Vec::new();
            if waiting_answer {
                meta_parts.push("等待回复".to_string());
            } else if is_running {
                meta_parts.push("运行中".to_string());
            }
            if let Some(b) = badge {
                meta_parts.push(format!("来源：{b}"));
            }
            if !item.model.is_empty() {
                meta_parts.push(format!("模型：{}", model_display_name(&item.model)));
            }
            let project_name = show_project_subtitle.then(|| {
                self.projects
                    .iter()
                    .find(|p| p.id == item.project_id)
                    .map(|p| p.name.as_str())
                    .unwrap_or(if item.project_id.is_empty() {
                        "默认工作区"
                    } else {
                        "未知项目"
                    })
            });
            if let Some(name) = project_name {
                meta_parts.push(name.to_string());
            }
            if pinned {
                meta_parts.push("已置顶".into());
            }
            if item.unread {
                meta_parts.push("未读".into());
            }
            let rel_time = format_relative_time(&item.updated_at);
            if !rel_time.is_empty() {
                meta_parts.push(rel_time.clone());
            }
            let spoken_meta = meta_parts.join("，");

            // Keep rows uniform single-line height by default; only show a second line
            // when "merge projects" is enabled so project context stays visible.
            let mut sub_row = h_flex().gap_1p5().min_w_0().items_center().pt_0p5();
            if let Some(name) = project_name {
                sub_row = sub_row.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(quiet)
                        .child(name.to_owned()),
                );
            }
            let has_sub = project_name.is_some();

            let mut open =
                v_flex()
                    .id(named_id(format!("sess:{row_id_prefix}:{}", item.id)))
                    .accessibility_id(format!("tuka.sidebar.session.{}", item.id))
                    .role(Role::ListItem)
                    .aria_label(title.clone())
                    .aria_selected(active)
                    .aria_position_in_set(idx + 1)
                    .aria_size_of_set(total_sessions)
                    .focusable()
                    .tab_stop(true)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .pl_2()
                    .pr_1()
                    .py_1p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.transparent)
                    .focus_visible(move |s| s.border_color(ring))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.load_session(sid_open_click.clone(), cx)
                    }))
                    .on_key_down(cx.listener(move |this, event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            this.load_session(sid_open_key.clone(), cx);
                        }
                    }));
            if !spoken_meta.is_empty() {
                open = open.aria_description(spoken_meta);
            }

            let full_title = title.clone();
            let mut title_row = h_flex().min_w_0().items_center().gap_1p5();
            if item.unread {
                title_row = title_row.child(
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(theme.ring),
                );
            }
            if pinned {
                title_row = title_row.child(
                    Icon::new(IconName::Pin)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                );
            }
            title_row = title_row.child(
                div()
                    .id(named_id(format!(
                        "session-title:{row_id_prefix}:{}",
                        item.id
                    )))
                    .tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx))
                    .flex_1()
                    .min_w_0()
                    .text_size(typography::SIDEBAR_ITEM)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(if active || item.unread {
                        theme.foreground
                    } else {
                        theme.foreground.opacity(0.84)
                    })
                    .truncate()
                    .child(title.clone()),
            );
            if let Some(b) = badge {
                let is_feishu = item.source == "feishu";
                let badge_icon = if is_feishu {
                    IconName::MessageSquare
                } else {
                    IconName::Clock
                };
                let badge_tip = if is_feishu {
                    "来自飞书"
                } else {
                    "定时任务"
                };
                let badge_colors = if is_feishu {
                    crate::ui::theme::feishu_badge_colors(is_dark)
                } else {
                    crate::ui::theme::schedule_badge_colors(is_dark)
                };
                title_row = title_row.child(
                    h_flex()
                        .id(named_id(format!("sess-src:{row_id_prefix}:{}", item.id)))
                        .tooltip(move |window, cx| Tooltip::new(badge_tip).build(window, cx))
                        .size(px(18.))
                        .flex_shrink_0()
                        .justify_center()
                        .items_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(badge_colors.border)
                        .bg(badge_colors.bg)
                        .aria_label(b)
                        .child(
                            Icon::new(badge_icon)
                                .size(px(11.5))
                                .text_color(badge_colors.fg),
                        ),
                );
            }

            let trailing = if waiting_answer {
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_full()
                    .bg(theme.warning.opacity(0.16))
                    .text_size(typography::META)
                    .font_medium()
                    .text_color(theme.warning)
                    .child("待回复")
                    .into_any_element()
            } else if is_running {
                div()
                    .flex_shrink_0()
                    .pr_0p5()
                    .child(Spinner::new().xsmall().color(theme.primary))
                    .into_any_element()
            } else if !rel_time.is_empty() {
                div()
                    .flex_shrink_0()
                    .pr_0p5()
                    .text_size(typography::META)
                    .text_color(quiet)
                    .child(rel_time)
                    .into_any_element()
            } else {
                div().into_any_element()
            };

            let row_group: SharedString = format!("sess-row:{row_id_prefix}:{}", item.id).into();
            let mut row_el = h_flex()
                .id(named_id(format!(
                    "session-context:{row_id_prefix}:{}",
                    item.id
                )))
                .group(row_group.clone())
                .relative()
                .w_full()
                .items_center()
                .pr_0p5()
                .rounded(px(9.))
                .border_1()
                .border_color(if active {
                    card_border
                } else {
                    theme.transparent
                })
                .bg(if active {
                    theme.popover
                } else {
                    theme.transparent
                })
                .hover(|s| {
                    if active {
                        s.bg(theme.popover)
                    } else {
                        s.bg(theme.popover.opacity(0.6))
                    }
                })
                .child(open.child(title_row).children(has_sub.then_some(sub_row)))
                .child(trailing)
                .child(
                    div()
                        .id(named_id(format!(
                            "session-menu-actions:{row_id_prefix}:{}",
                            item.id
                        )))
                        .focusable()
                        .opacity(if active { 0.72 } else { 0.0 })
                        .group_hover(row_group, |s| s.opacity(0.95))
                        .in_focus(|s| s.opacity(1.0))
                        .child(
                            Button::new(named_id(format!("task-menu:{row_id_prefix}:{}", item.id)))
                                .accessibility_id(format!("tuka.sidebar.session.{}.menu", item.id))
                                .accessibility_label(format!("任务操作：{title}"))
                                .tooltip("任务操作")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Ellipsis).xsmall())
                                .dropdown_menu({
                                    let app = cx.weak_entity();
                                    let item = (*item).clone();
                                    move |menu, _, _| {
                                        populate_session_popup_menu(menu, app.clone(), item.clone())
                                    }
                                }),
                        ),
                );
            if active {
                row_el = row_el.shadow_xs().child(
                    div()
                        .absolute()
                        .left(px(2.))
                        .top(px(7.))
                        .bottom(px(7.))
                        .w(px(2.5))
                        .rounded_full()
                        .bg(theme.primary.opacity(0.85)),
                );
            }
            let app = cx.weak_entity();
            let context_item = (*item).clone();
            let context_menu =
                move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                    populate_session_popup_menu(menu, app.clone(), context_item.clone())
            };
            list = list.child(row_el.context_menu(context_menu));
        }

        if scope != TaskListScope::Global
            && override_items.is_none()
            && (sessions.len() > preview_limit
                || tasks.is_some_and(|tasks| !tasks.page.next_cursor.is_empty()))
        {
            let label = if show_all {
                "收起".to_string()
            } else if project.is_some() {
                "查看更多".to_string()
            } else {
                format!("查看全部 ({total_sessions}+)")
            };
            let click_scope = scope.clone();
            let keyboard_scope = scope.clone();
            list = list.child(
                h_flex()
                    .id(named_id(format!("task-list-size{suffix}")))
                    .accessibility_id(format!("tuka.sidebar.show-more-less{suffix}"))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .aria_expanded(show_all)
                    .focusable()
                    .tab_stop(true)
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .text_size(typography::SIDEBAR_SECTION)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(quiet)
                    .hover(|s| {
                        s.text_color(theme.foreground)
                            .bg(theme.popover.opacity(0.65))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_task_list(click_scope.clone(), cx);
                    }))
                    .on_key_down(cx.listener(move |this, event, _, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            this.toggle_task_list(keyboard_scope.clone(), cx);
                        }
                    }))
                    .child(
                        Icon::new(if show_all {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .xsmall(),
                    )
                    .child(label),
            );
        }

        if override_items.is_none()
            && sessions.is_empty()
            && matches!(&scope, TaskListScope::Search | TaskListScope::Project(_))
            && !source_items
                .iter()
                .any(|item| excluded_ids.contains(&item.id))
            && !has_excluded_project_items
            && project
                .as_deref()
                .is_none_or(|id| id == self.selected_project)
        {
            let empty_title = if tasks.is_some_and(|tasks| tasks.loading.is_some()) {
                "正在加载对话…"
            } else if search_query_active {
                "没有找到对话"
            } else if self.task_filter == TaskFilter::Archived {
                "没有归档任务"
            } else if self.task_filter == TaskFilter::Unread {
                "没有未读任务"
            } else if self.task_filter == TaskFilter::Pinned {
                "没有已置顶任务"
            } else {
                "暂无对话"
            };
            list = list.child(
                div()
                    .id(named_id(format!("sidebar-sessions-empty{suffix}")))
                    .accessibility_id(format!("tuka.sidebar.sessions.empty{suffix}"))
                    .role(Role::Status)
                    .aria_label(empty_title)
                    .px_2()
                    .py_2()
                    .text_xs()
                    .text_color(quiet)
                    .child(empty_title),
            );
        }

        list
    }

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let is_dark = self.is_dark;
        let quiet = crate::ui::theme::quiet_text(is_dark);
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let search_query_active = !self.search_input.read(cx).value().trim().is_empty();

        let on_automations =
            self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Schedules;
        let on_memory =
            self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Memory;
        let on_settings = self.active_page == ActivePage::Settings && !on_automations && !on_memory;

        let (feishu_tip, feishu_color) = match self.feishu_status.state.as_str() {
            "connected" => ("飞书长连接在线", theme.success),
            "connecting" | "reconnecting" => ("飞书重连中", theme.warning),
            "error" => ("飞书连接异常", theme.danger),
            _ => ("飞书未启用", quiet),
        };
        let (browser_tip, browser_color) = if self.browser_bridge_status_unavailable {
            ("浏览器扩展状态暂不可用 · 点击查看安装指引", quiet)
        } else {
            match self.browser_bridge_connected {
                Some(true) => ("浏览器扩展已连接 · 点击查看说明", theme.success),
                Some(false) => ("浏览器扩展尚未连接 · 点击查看安装指引", theme.warning),
                None => ("正在检测浏览器扩展 · 点击查看安装指引", quiet),
            }
        };

        let (sidebar_w, _, _) = self.pane_widths();
        let hover_border = crate::ui::theme::focused_card_border(is_dark);
        let new_chat_shortcut = if cfg!(target_os = "macos") {
            "⌘N"
        } else {
            "Ctrl+N"
        };
        let mut sidebar = v_flex()
            .id("sidebar")
            .accessibility_id("tuka.sidebar")
            .role(Role::Navigation)
            .aria_label("侧边栏导航")
            .w(px(sidebar_w))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .bg(theme.sidebar)
            // 1. Elevated crisp white "+ New Conversation" card with subtle shortcut hint
            .child(
                div().px_2p5().pb_2().child(
                    h_flex()
                        .id("new-chat-btn")
                        .accessibility_id("tuka.sidebar.new-task")
                        .role(Role::Button)
                        .aria_label("新建对话")
                        .focusable()
                        .tab_stop(true)
                        .w_full()
                        .h(px(38.))
                        .justify_between()
                        .items_center()
                        .px_3()
                        .rounded(px(10.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(card_border)
                        .shadow_xs()
                        .text_size(typography::SIDEBAR_ITEM)
                        .font_weight(gpui::FontWeight::NORMAL)
                        .text_color(theme.foreground)
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| s.bg(theme.popover).border_color(hover_border))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.new_task_from_sidebar(window, cx);
                        }))
                        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                this.new_task_from_sidebar(window, cx);
                            }
                        }))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Plus)
                                        .small()
                                        .text_color(theme.foreground.opacity(0.78)),
                                )
                                .child("新建对话"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::NORMAL)
                                .text_color(quiet)
                                .child(new_chat_shortcut),
                        ),
                ),
            );

        // 2. Quick search is presented as a centered ⌘K / Ctrl+K overlay (see render_quick_search_overlay)

        // 3. Primary nav links: Automations (定时任务) & Memory (长期记忆)
        let mut nav_automations = h_flex()
            .id("nav-automations")
            .accessibility_id("tuka.sidebar.automations")
            .role(Role::Button)
            .aria_label("定时任务")
            .aria_selected(on_automations)
            .focusable()
            .tab_stop(true)
            .w_full()
            .items_center()
            .gap_2p5()
            .px_2p5()
            .py_2()
            .rounded(px(9.))
            .border_1()
            .border_color(if on_automations {
                card_border
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .bg(if on_automations {
                theme.popover
            } else {
                theme.transparent
            })
            .hover(|s| {
                if on_automations {
                    s.bg(theme.popover)
                } else {
                    s.bg(theme.popover.opacity(0.55))
                }
            })
            .cursor_pointer()
            .text_size(typography::SIDEBAR_ITEM)
            .font_weight(gpui::FontWeight::NORMAL)
            .text_color(if on_automations {
                theme.foreground
            } else {
                theme.foreground.opacity(0.86)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_settings_tab(SettingsTab::Schedules, cx);
            }))
            .on_key_down(cx.listener(|this, event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.open_settings_tab(SettingsTab::Schedules, cx);
                }
            }))
            .child(
                Icon::new(IconName::Clock)
                    .small()
                    .text_color(if on_automations {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    }),
            )
            .child("定时任务");
        if on_automations {
            nav_automations = nav_automations.shadow_xs();
        }

        let mut nav_memory = h_flex()
            .id("nav-memory")
            .accessibility_id("tuka.sidebar.memory")
            .role(Role::Button)
            .aria_label("长期记忆")
            .aria_selected(on_memory)
            .focusable()
            .tab_stop(true)
            .w_full()
            .items_center()
            .gap_2p5()
            .px_2p5()
            .py_2()
            .rounded(px(9.))
            .border_1()
            .border_color(if on_memory {
                card_border
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .bg(if on_memory {
                theme.popover
            } else {
                theme.transparent
            })
            .hover(|s| {
                if on_memory {
                    s.bg(theme.popover)
                } else {
                    s.bg(theme.popover.opacity(0.55))
                }
            })
            .cursor_pointer()
            .text_size(typography::SIDEBAR_ITEM)
            .font_weight(gpui::FontWeight::NORMAL)
            .text_color(if on_memory {
                theme.foreground
            } else {
                theme.foreground.opacity(0.86)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_settings_tab(SettingsTab::Memory, cx);
            }))
            .on_key_down(cx.listener(|this, event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.open_settings_tab(SettingsTab::Memory, cx);
                }
            }))
            .child(Icon::new(IconName::Brain).small().text_color(if on_memory {
                theme.foreground
            } else {
                theme.muted_foreground
            }))
            .child("长期记忆");
        if on_memory {
            nav_memory = nav_memory.shadow_xs();
        }

        let settings_tip = if cfg!(target_os = "macos") {
            "打开设置 (⌘,)"
        } else {
            "打开设置 (Ctrl+,)"
        };
        let mut settings_nav = h_flex()
            .id("open-settings-btn")
            .accessibility_id("tuka.sidebar.settings")
            .role(Role::Button)
            .aria_label(if cfg!(target_os = "macos") {
                "设置，快捷键 Command 逗号"
            } else {
                "设置，快捷键 Ctrl 逗号"
            })
            .aria_selected(on_settings)
            .tooltip(move |window, cx| Tooltip::new(settings_tip).build(window, cx))
            .focusable()
            .tab_stop(true)
            .h(px(30.))
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_1p5()
            .px_2()
            .rounded(px(8.))
            .border_1()
            .border_color(if on_settings {
                card_border
            } else {
                theme.transparent
            })
            .focus_visible(move |s| s.border_color(ring))
            .bg(if on_settings {
                theme.popover
            } else {
                theme.transparent
            })
            .hover(|s| {
                if on_settings {
                    s.bg(theme.popover)
                } else {
                    s.bg(theme.popover.opacity(0.65))
                }
            })
            .cursor_pointer()
            .text_size(typography::SIDEBAR_ITEM)
            .font_weight(gpui::FontWeight::NORMAL)
            .text_color(if on_settings {
                theme.foreground
            } else {
                theme.foreground.opacity(0.84)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_settings_tab(SettingsTab::Models, cx);
            }))
            .on_key_down(cx.listener(|this, event, _, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    this.open_settings_tab(SettingsTab::Models, cx);
                }
            }))
            .child(
                Icon::new(IconName::Settings)
                    .xsmall()
                    .text_color(if on_settings {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    }),
            )
            .child("设置");
        if on_settings {
            settings_nav = settings_nav.shadow_xs();
        }

        sidebar = sidebar
            .child(
                v_flex()
                    .px_2()
                    .pb_2()
                    .gap_0p5()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.65))
                    .child(nav_automations)
                    .child(nav_memory),
            )
            // 4. Projects & Conversations
            .when(self.task_filter != TaskFilter::Active, |sidebar| {
                let filter_label = match self.task_filter {
                    TaskFilter::Active => "",
                    TaskFilter::Unread => "未读",
                    TaskFilter::Pinned => "已置顶",
                    TaskFilter::Archived => "已归档",
                };
                    sidebar.child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("当前筛选：{filter_label}")),
                        )
                        .child(
                        Button::new("clear-session-filters")
                            .ghost()
                            .xsmall()
                                .label("重置")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_task_filter(TaskFilter::Active, cx);
                            })),
                        ),
                    )
            })
            .child(if search_query_active {
                div()
                    .id("global-search-results")
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .overflow_y_scrollbar()
                    .child(self.render_task_list(
                        TaskListScope::Search,
                        "search",
                        true,
                        &HashSet::new(),
                        None,
                        cx,
                    ))
                    .into_any_element()
            } else {
                self.render_project_navigation(cx).into_any_element()
            })
            // 5. Pinned bottom Settings footer + subtle Feishu indicator & theme switch
            .child(
                h_flex()
                    .id("sidebar-footer")
                    .w_full()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .pt_2()
                    .pb_1()
                    .gap_1()
                    .border_t_1()
                    .border_color(theme.border.opacity(0.65))
                    .child(settings_nav)
                    .child(
                        h_flex()
                            .items_center()
                            .flex_shrink_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .id("sidebar-browser-status")
                                    .accessibility_id("tuka.statusbar.browser")
                                    .role(Role::Button)
                                    .aria_label(browser_tip)
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(browser_tip).build(window, cx)
                                    })
                                    .focusable()
                                    .tab_stop(true)
                                    .h(px(30.))
                                    .px_2()
                                    .gap_1()
                                    .justify_center()
                                    .items_center()
                                    .rounded(px(8.))
                                    .bg(theme.popover.opacity(0.75))
                                    .border_1()
                                    .border_color(card_border)
                                    .hover(move |s| s.bg(theme.popover).border_color(hover_border))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_settings_tab(SettingsTab::Browser, cx);
                                    }))
                                    .on_key_down(cx.listener(|this, event, _, cx| {
                                        if is_activation_key(event) {
                                            cx.stop_propagation();
                                            this.open_settings_tab(SettingsTab::Browser, cx);
                                        }
                                    }))
                                    .child(div().size(px(7.)).rounded_full().bg(browser_color))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(theme.foreground.opacity(0.78))
                                            .child("插件"),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id("sidebar-feishu-status")
                                    .accessibility_id("tuka.statusbar.feishu")
                                    .role(Role::Button)
                                    .aria_label(feishu_tip)
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(feishu_tip).build(window, cx)
                                    })
                                    .focusable()
                                    .tab_stop(true)
                                    .h(px(30.))
                                    .px_2()
                                    .gap_1()
                                    .justify_center()
                                    .items_center()
                                    .rounded(px(8.))
                                    .bg(theme.popover.opacity(0.75))
                                    .border_1()
                                    .border_color(card_border)
                                    .hover(move |s| s.bg(theme.popover).border_color(hover_border))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_settings_tab(SettingsTab::Feishu, cx);
                                    }))
                                    .on_key_down(cx.listener(|this, event, _, cx| {
                                        if is_activation_key(event) {
                                            cx.stop_propagation();
                                            this.open_settings_tab(SettingsTab::Feishu, cx);
                                        }
                                    }))
                                    .child(div().size(px(7.)).rounded_full().bg(feishu_color))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(theme.foreground.opacity(0.78))
                                            .child("飞书"),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id("theme-toggle-btn")
                                    .accessibility_id("tuka.statusbar.theme-toggle")
                                    .role(Role::Button)
                                    .aria_label(if is_dark {
                                        "切换到浅色主题"
                                    } else {
                                        "切换到深色主题"
                                    })
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(if is_dark {
                                            "切换到浅色模式"
                                        } else {
                                            "切换到深色模式"
                                        })
                                        .build(window, cx)
                                    })
                                    .focusable()
                                    .tab_stop(true)
                                    .size(px(30.))
                                    .justify_center()
                                    .items_center()
                                    .rounded(px(8.))
                                    .bg(theme.popover.opacity(0.75))
                                    .border_1()
                                    .border_color(card_border)
                                    .hover(move |s| s.bg(theme.popover).border_color(hover_border))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_theme(!this.is_dark, window, cx)
                                    }))
                                    .on_key_down(cx.listener(|this, event, window, cx| {
                                        if is_activation_key(event) {
                                            cx.stop_propagation();
                                            this.set_theme(!this.is_dark, window, cx);
                                        }
                                    }))
                                    .child(
                                        Icon::new(if is_dark {
                                            IconName::Sun
                                        } else {
                                            IconName::Moon
                                        })
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                    ),
                            ),
                    ),
            );

        sidebar
    }

    fn render_chat_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let artifacts = self.current_vm.work_artifacts();
        let reviewing_plan = self.current_vm.reviewing_plan();
        let pending_plan = artifacts.pending().filter(|_| reviewing_plan);
        let placeholder = if pending_plan.is_some() {
            "输入修改意见（发送后仅修订方案），或点击上方「批准并执行」…"
        } else {
            "输入任务指令，粘贴图片、代码或报错信息…"
        };
        if self
            .composer_input
            .read(cx)
            .presentation()
            .placeholder()
            .as_ref()
            != placeholder
        {
            self.composer_input.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx)
            });
        }
        let plan_prefix = self.composer_input.read(cx).value().starts_with("/plan ");
        let theme = cx.theme();
        let entity = cx.entity().clone();
        let e1 = entity.clone();
        let e2 = entity.clone();
        let e3 = entity.clone();
        let e5 = entity.clone();
        let e_browser = entity.clone();
        let e_dismiss_browser = entity.clone();
        let e7 = entity.clone();
        let e10 = entity.clone();

        let agent_entity = entity.clone();
        let selected_agent = self
            .selected_agent
            .as_ref()
            .filter(|(sid, _, _)| self.inspector_visible && sid == &self.current_vm.session_id)
            .map(|(_, inv, call)| (inv.clone(), call.clone()));
        let copy_entity = entity.clone();
        let work_entity = entity.clone();
        let work_session = self.current_vm.session_id.clone();
        let on_work_action: OnWorkAction = Rc::new(move |action, key, window, cx| {
            work_entity.update(cx, |this, cx| {
                if this.current_vm.session_id == work_session && !this.session_loading {
                    this.handle_work_action(action, key, window, cx);
                }
            });
        });
        let callbacks = ChatTimelineCallbacks {
            on_work_action,
            latest_steps: latest_agent_steps(
                &self.agent_steps,
                &self.agent_status,
                &self.current_vm.session_id,
            ),
            subagent_live_stats: self
                .agent_steps
                .iter()
                .filter(|((sid, _, _), _)| sid == &self.current_vm.session_id)
                .map(|((_, inv, call), steps)| {
                    let screenshot_paths = steps
                        .values()
                        .filter(|entry| is_screenshot_step(&entry.action))
                        .filter_map(|entry| {
                            entry
                                .screenshot_path
                                .as_ref()
                                .map(|p| p.to_string_lossy().trim().to_owned())
                                .filter(|s| !s.is_empty())
                        })
                        .collect();
                    (
                        (inv.clone(), call.clone()),
                        SubagentLiveStats {
                            steps_count: steps.len() as u64,
                            screenshot_paths,
                        },
                    )
                })
                .collect(),
            subagent_usage: self
                .agent_usage
                .iter()
                .filter(|((sid, _, _), _)| sid == &self.current_vm.session_id)
                .map(|((_, inv, call), usage)| ((inv.clone(), call.clone()), usage.clone()))
                .collect(),
            subagent_compaction: self
                .agent_compaction
                .iter()
                .filter(|((sid, _, _), _)| sid == &self.current_vm.session_id)
                .map(|((_, inv, call), status)| ((inv.clone(), call.clone()), status.clone()))
                .collect(),
            selected_agent,
            running: self.current_vm.running,
            copied_key: cx.global::<CopyFeedback>().copied_key.clone(),
            on_copy_text: Rc::new(move |key, text, cx| {
                copy_entity.update(cx, |app, cx| {
                    app.copy_with_feedback(key, text, cx);
                });
            }),
            on_open_agent: Rc::new(move |inv, call, cx| {
                agent_entity.update(cx, |app, cx| {
                    let target = (app.current_vm.session_id.clone(), inv, call);
                    if app.inspector_visible && app.selected_agent.as_ref() == Some(&target) {
                        app.selected_agent = None;
                        app.inspector_visible = false;
                    } else {
                        app.selected_agent = Some(target);
                        app.open_inspector_responsive();
                    }
                    cx.notify();
                })
            }),
            on_toggle_thinking: Rc::new(move |key, cx| {
                e1.update(cx, |this, cx| {
                    if !this.expanded_thinking.remove(&key) {
                        this.expanded_thinking.insert(key);
                    }
                    cx.notify();
                });
            }),
            on_toggle_tool: Rc::new(move |key, cx| {
                e2.update(cx, |this, cx| {
                    if !this.expanded_tools.remove(&key) {
                        this.expanded_tools.insert(key);
                    }
                    cx.notify();
                });
            }),
            on_toggle_activity: {
                let view = entity.clone();
                Rc::new(move |key, current_expanded, is_tail_range, cx| {
                    view.update(cx, |this, cx| {
                        toggle_activity_override(
                            &mut this.activity_overrides,
                            key,
                            current_expanded,
                            is_tail_range,
                        );
                        cx.notify();
                    });
                })
            },
            expanded_tools: self.expanded_tools.clone(),
            on_retry: {
                let view = entity.clone();
                Rc::new(move |idx, cx| view.update(cx, |this, cx| this.retry_turn(idx, cx)))
            },
            pending_call_id: self.pending_questions.get(&self.current_vm.session_id).map(
                |question| {
                    if question.call_id.is_empty() {
                        question.request_id.clone()
                    } else {
                        question.call_id.clone()
                    }
                },
            ),
            on_focus_question: {
                let view = entity.clone();
                Rc::new(move |window, cx| {
                    view.update(cx, |this, cx| this.focus_question(window, cx))
                })
            },
            on_rollback: Rc::new(move |event_id, window, cx| {
                let entity = e3.clone();
                let sid = entity.read(cx).current_vm.session_id.clone();
                if sid.is_empty() {
                    return;
                }
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let entity = entity.clone();
                    let sid = sid.clone();
                    let event_id = event_id.clone();
                    alert
                        .title("回滚到此轮？")
                        .description("此轮及后续对话将被移除，正在运行的任务也会停止。")
                        .confirm()
                        .ok_text("回滚")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("取消")
                        .on_ok(move |_, _, cx| {
                            let sid = sid.clone();
                            let event_id = event_id.clone();
                            entity.update(cx, |this, cx| {
                                if this.current_vm.session_id != sid {
                                    return;
                                }
                                let was_running = this.current_vm.running;
                                if was_running {
                                    this.cancelling_sessions.insert(sid.clone());
                                    this.set_banner("正在停止当前任务并回滚到此轮…", false, cx);
                                }
                                let api = this.api.clone();
                                let rt = this.rt.clone();
                                let sid_req = sid.clone();
                                cx.spawn(async move |this, cx| {
                                    let res = rt
                                        .spawn(async move {
                                            api.rollback_session(&sid_req, &event_id).await
                                        })
                                        .await;
                                    let _ = this.update(cx, |this, cx| match res {
                                        Ok(Ok(())) => {
                                            if this.current_vm.session_id == sid {
                                                this.current_vm.running = false;
                                                this.load_session(sid.clone(), cx);
                                            }
                                            this.running_sessions.remove(&sid);
                                            this.cancelling_sessions.remove(&sid);
                                            this.pending_steers.remove(&sid);
                                            this.refresh_sessions(cx);
                                            this.set_banner("已回滚到选定轮次", false, cx);
                                        }
                                        Ok(Err(err)) => {
                                            this.cancelling_sessions.remove(&sid);
                                            this.set_banner(format!("回滚失败：{err}"), true, cx);
                                        }
                                        Err(err) => {
                                            this.cancelling_sessions.remove(&sid);
                                            this.set_banner(format!("回滚失败：{err}"), true, cx);
                                        }
                                    });
                                })
                                .detach();
                            });
                            true
                        })
                });
            }),
            on_open_settings: Rc::new(move |cx| {
                e5.update(cx, |this, cx| {
                    this.open_settings_tab(SettingsTab::Models, cx);
                });
            }),
            on_open_browser_guide: Rc::new(move |cx| {
                e_browser.update(cx, |this, cx| {
                    this.open_settings_tab(SettingsTab::Browser, cx);
                });
            }),
            on_dismiss_browser_hint: Rc::new(move |cx| {
                e_dismiss_browser.update(cx, |this, cx| {
                    this.preferences.browser_bridge_hint_dismissed = true;
                    if let Err(error) = this.preferences.save(&this.preferences_path) {
                        tracing::warn!(%error, "saving browser bridge hint preference failed");
                    }
                    cx.notify();
                });
            }),
            on_inspect_file: Rc::new(move |path, cx| {
                e7.update(cx, |this, cx| {
                    this.load_file_diff(path, cx);
                });
            }),
            on_preview_image: {
                let e10_prewarm = e10.clone();
                OnPreviewImage::new(
                    move |key, fallback, cx| {
                        e10.update(cx, |this, cx| {
                            this.open_conversation_image(key, fallback, cx);
                        });
                    },
                    move |source, cx| {
                        e10_prewarm.update(cx, |this, cx| {
                            this.prewarm_preview_image(source, ImageGallerySource::Session, cx);
                        });
                    },
                )
            },
        };

        let primary_root = self
            .workspace_context
            .roots
            .first()
            .cloned()
            .unwrap_or_default();
        let empty_ctx = ChatEmptyStateContext {
            primary_root: primary_root.clone(),
            has_models: !self.models.is_empty(),
            models_loading: self.models_loading,
            show_browser_bridge_hint: !self.browser_bridge_status_unavailable
                && self.browser_bridge_connected == Some(false)
                && !self.preferences.browser_bridge_hint_dismissed,
        };

        let is_home = self.current_vm.turns.is_empty()
            && !self.current_vm.running
            && !self.session_loading
            && !(self.diff_fullscreen && !self.selected_diff_path.is_empty());

        let touched_count = self.current_vm.touched_files().len();
        let active_proj_name = self.active_project_name();
        let chat_title = if self.current_vm.title.is_empty() {
            "新对话".to_string()
        } else {
            self.current_vm.title.clone()
        };

        // Lightweight Header Bar with crisp breadcrumb (Project / Task Title) — zero duplication with top chrome
        let header_left = h_flex()
            .items_center()
            .gap_1p5()
            .flex_1()
            .min_w_0()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .text_size(typography::CHAT_HEADER_TITLE)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::Folder).xsmall())
                    .child(active_proj_name),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(typography::CHAT_HEADER_TITLE)
                    .text_color(crate::ui::theme::quiet_text(self.is_dark))
                    .child("/"),
            )
            .child(
                a11y_heading("chat-title", 1, chat_title)
                    .accessibility_id("tuka.chat.title")
                    .min_w_0()
                    .text_size(typography::CHAT_HEADER_TITLE)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(theme.foreground)
                    .truncate(),
            );

        let mut header_right = h_flex().items_center().gap_1p5();
        if self.git_status.is_repo && !self.git_status.branch.is_empty() {
            let dirty = self.git_status.files.len();
            header_right = header_right.child(
                Button::new("header-git-pill")
                    .accessibility_id("tuka.chat.header-git")
                    .accessibility_label(if dirty > 0 {
                        format!(
                            "Git 分支 {}，{} 处改动，点击打开变更检视器",
                            self.git_status.branch, dirty
                        )
                    } else {
                        format!("Git 分支 {}，点击打开变更检视器", self.git_status.branch)
                    })
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(IconName::GitBranch)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .label(if dirty > 0 {
                        format!("{} ({dirty})", self.git_status.branch)
                    } else {
                        self.git_status.branch.clone()
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_inspector_responsive();
                        this.selected_agent = None;
                        this.inspector_tab = InspectorTab::Changes;
                        this.refresh_git_status(cx);
                        cx.notify();
                    })),
            );
        }
        if touched_count > 0 {
            header_right = header_right.child(
                Button::new("header-touched-pill")
                    .accessibility_id("tuka.chat.header-touched")
                    .accessibility_label(format!("本轮已改动 {touched_count} 个文件，点击查看"))
                    .secondary()
                    .xsmall()
                    .icon(Icon::new(IconName::FilePen).xsmall())
                    .label(format!("{touched_count} 个文件"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_inspector_responsive();
                        this.selected_agent = None;
                        this.inspector_tab = InspectorTab::Touched;
                        cx.notify();
                    })),
            );
        }
        if !self.current_vm.session_id.is_empty() {
            let sid_exp = self.current_vm.session_id.clone();
            header_right = header_right.child(
                Button::new("export-md-btn")
                    .accessibility_id("tuka.chat.export-md")
                    .accessibility_label("导出任务记录为 Markdown")
                    .tooltip("导出 Markdown")
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(IconName::Download)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_session(sid_exp.clone(), cx);
                    })),
            );
        }

        let provider_locked = !self.current_vm.session_id.is_empty();
        let effective_model = if provider_locked {
            self.current_vm.model.as_str()
        } else {
            self.selected_model.as_str()
        };
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let provider_selector = (!provider_locked).then(|| {
            let models = self.models.clone();
            let selected = self.selected_model.clone();
            let label = if selected.trim().is_empty() {
                "选择提供商".to_string()
            } else {
                model_display_name(&selected)
            };
            let app = cx.weak_entity();
            Button::new("chat-model-selector")
                .accessibility_id("tuka.chat.model-selector")
                .accessibility_label(format!("选择模型提供商，当前：{label}"))
                .tooltip("切换新对话使用的模型提供商")
                .secondary()
                .small()
                .rounded_full()
                .icon(model_logo_icon(&selected, cx))
                .label(label)
                .dropdown_caret(true)
                .disabled(
                    models.is_empty()
                        || self.models_loading
                        || self.models_error.is_some()
                        || self.current_vm.running
                        || self.session_loading,
                )
                .dropdown_menu(move |mut menu, _, cx| {
                    menu = menu
                        .check_side(Side::Right)
                        .label("新对话使用的模型提供商")
                        .scrollable(true)
                        .max_h(px(300.));
                    for model in &models {
                        let value = model.clone();
                        let display = model_display_name(model);
                        let app = app.clone();
                        menu = menu.item(
                            PopupMenuItem::new(display)
                                .icon(model_logo_icon(model, cx).size(px(14.)))
                                .checked(model == &selected)
                                .on_click(move |_, _, cx| {
                                    let _ = app.update(cx, |this, cx| {
                                        if this.current_vm.session_id.is_empty()
                                            && !this.current_vm.running
                                            && this.selected_model != value
                                        {
                                            this.chat_models.restore(None);
                                            this.selected_model = value.clone();
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element()
        });
        let chat_selectors = self.render_chat_models(effective_model, provider_locked, cx);
        let openai_account_switcher: Option<gpui::AnyElement> = if effective_model
            .eq_ignore_ascii_case("openai")
                && self.default_use_openai_oauth()
            {
                self.settings
                    .open_ai_oauth
                    .as_ref()
                    .filter(|st| st.accounts.len() > 1)
                    .map(|oauth| {
                        let accounts = oauth.accounts.clone();
                        let active_acct = accounts
                            .iter()
                            .find(|a| a.active)
                            .or_else(|| accounts.first())
                            .cloned();
                        let full_label = active_acct
                            .as_ref()
                            .map(OpenAiOAuthAccount::display_label)
                            .unwrap_or_else(|| "ChatGPT 账号".to_string());
                        let short_label = compact_account_pill_label(&full_label);
                        let active_plan = active_acct
                            .as_ref()
                        .map(|a| crate::ui::settings_view::format_openai_plan_label(&a.plan_type))
                            .unwrap_or_default();
                        let tip = if active_plan.is_empty() {
                            format!("切换 ChatGPT 订阅账号（当前：{full_label}）")
                        } else {
                            format!("切换 ChatGPT 订阅账号（当前：{full_label} · {active_plan}）")
                        };
                        let app_acct = cx.weak_entity();
                        Button::new("chat-openai-account-selector")
                            .accessibility_id("tuka.chat.openai-account-selector")
                            .accessibility_label(format!("切换 ChatGPT 账号，当前：{full_label}"))
                            .tooltip(tip)
                            .secondary()
                            .small()
                            .rounded_full()
                            .label(short_label)
                            .dropdown_caret(true)
                            .disabled(self.openai_oauth_busy || oauth.pending)
                            .dropdown_menu(move |mut menu, _, _| {
                                menu = menu
                                    .check_side(Side::Right)
                                    .label("ChatGPT 订阅账号")
                                    .scrollable(true)
                                    .max_h(px(280.));
                                for acct in &accounts {
                                    let acct_id = acct.id.clone();
                                    let is_active = acct.active;
                                    let plan = crate::ui::settings_view::format_openai_plan_label(
                                        &acct.plan_type,
                                    );
                                    let mut item_label = acct.display_label();
                                    if !plan.is_empty() {
                                        item_label.push_str(&format!(" · {plan}"));
                                    }
                                    if acct.needs_reauth {
                                        item_label.push_str("（需重登）");
                                    } else if !acct.plan_usage_granted {
                                        item_label.push_str("（无额度权限）");
                                    }
                                    let app = app_acct.clone();
                                    menu = menu.item(
                                    PopupMenuItem::new(item_label).checked(is_active).on_click(
                                        move |_, window, cx| {
                                                if !is_active {
                                                    let _ = app.update(cx, |this, cx| {
                                                        this.switch_openai_oauth_account(
                                                            acct_id.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }
                                        },
                                    ),
                                    );
                                }
                                let app_add = app_acct.clone();
                                menu = menu.separator().item(
                                    PopupMenuItem::new("添加 ChatGPT 账号…")
                                        .icon(IconName::Plus)
                                        .on_click(move |_, window, cx| {
                                            let _ = app_add.update(cx, |this, cx| {
                                                this.start_openai_oauth(true, None, window, cx);
                                            });
                                        }),
                                );
                                menu
                            })
                            .into_any_element()
                    })
            } else {
                None
            };

        // Antigravity Composer Top Context Strip: Environment · Project Picker · Git Branch
        let project_name = self.active_project_name();
        let project_picker: gpui::AnyElement = if provider_locked {
            h_flex()
                .items_center()
                .gap_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(Icon::new(IconName::Folder).xsmall())
                .child(div().truncate().max_w(px(160.)).child(project_name))
                .into_any_element()
        } else {
            let projects_list = self.projects.clone();
            let current_pid = self.selected_project.clone();
            let app_proj = cx.weak_entity();
            Button::new("composer-project-picker")
                .accessibility_id("tuka.chat.composer.project")
                .accessibility_label(format!("切换项目，当前：{project_name}"))
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(IconName::Folder)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                )
                .label(project_name)
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    let app_default = app_proj.clone();
                    menu = menu.label("目标工作区项目").item(
                        PopupMenuItem::new("默认工作区")
                            .icon(IconName::Folder)
                            .checked(current_pid.is_empty())
                            .on_click(move |_, _, cx| {
                                let _ = app_default.update(cx, |this, cx| {
                                    this.selected_project.clear();
                                    this.collapsed_projects.remove("");
                                    this.refresh_workspace(cx);
                                });
                            }),
                    );
                    for proj in &projects_list {
                        let pid = proj.id.clone();
                        let pname = proj.name.clone();
                        let app_item = app_proj.clone();
                        menu = menu.item(
                            PopupMenuItem::new(pname)
                                .icon(IconName::Folder)
                                .checked(current_pid == pid)
                                .on_click(move |_, _, cx| {
                                    let _ = app_item.update(cx, |this, cx| {
                                        this.selected_project = pid.clone();
                                        this.collapsed_projects.remove(&pid);
                                        this.refresh_workspace(cx);
                                    });
                                }),
                        );
                    }
                    let app_new = app_proj.clone();
                    let selected_custom =
                        projects_list.iter().find(|p| p.id == current_pid).cloned();
                    menu = menu.separator().item(
                        PopupMenuItem::new("打开本地文件夹…")
                            .icon(IconName::FolderPlus)
                            .on_click(move |_, window, cx| {
                                let _ = app_new.update(cx, |this, cx| {
                                    this.quick_add_project(window, cx);
                                });
                            }),
                    );
                    if let Some(active_proj) = selected_custom {
                        let app_append = app_proj.clone();
                        let proj_append = active_proj.clone();
                        let app_edit = app_proj.clone();
                        let proj_edit = active_proj.clone();
                        let app_del = app_proj.clone();
                        let del_id = active_proj.id.clone();
                        menu = menu
                            .item(
                                PopupMenuItem::new("添加文件夹到当前项目…")
                                    .icon(IconName::Plus)
                                    .on_click(move |_, _, cx| {
                                        let _ = app_append.update(cx, |this, cx| {
                                            this.append_folders_to_project(proj_append.clone(), cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("编辑当前项目…")
                                    .icon(IconName::Pencil)
                                    .on_click(move |_, window, cx| {
                                        let _ = app_edit.update(cx, |this, cx| {
                                            this.edit_project(Some(proj_edit.clone()), window, cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("删除当前项目…")
                                    .icon(IconName::Trash)
                                    .on_click(move |_, window, cx| {
                                        let _ = app_del.update(cx, |this, cx| {
                                            this.confirm_delete(
                                                DeleteTarget::Project(del_id.clone()),
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                    }
                    menu
                })
                .into_any_element()
        };

        let quiet_sep = crate::ui::theme::quiet_text(self.is_dark).opacity(0.55);
        let mut context_strip_left = h_flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .flex_wrap()
            .child(
                Button::new("composer-env-pill")
                    .accessibility_id("tuka.chat.composer.env")
                    .accessibility_label("当前运行环境：本机，点击配置项目目录")
                    .tooltip(if primary_root.is_empty() {
                        "配置项目目录".to_string()
                    } else {
                        abbreviate_home(&primary_root)
                    })
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(IconName::Laptop)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .label("本机")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let project = this
                            .projects
                            .iter()
                            .find(|p| p.id == this.selected_project)
                            .cloned();
                        match project {
                            Some(proj) => this.edit_project(Some(proj), window, cx),
                            None => this.quick_add_project(window, cx),
                        }
                    })),
            )
            .child(div().text_xs().text_color(quiet_sep).child("·"))
            .child(project_picker);

        if self.git_status.is_repo && !self.git_status.branch.is_empty() {
            let dirty = self.git_status.files.len();
            let branch_label = if dirty > 0 {
                format!("{} · {dirty} 改动", self.git_status.branch)
            } else {
                self.git_status.branch.clone()
            };
            context_strip_left =
                context_strip_left
                    .child(div().text_xs().text_color(quiet_sep).child("·"))
                    .child(
                        Button::new("composer-git-pill")
                            .accessibility_id("tuka.chat.composer.git")
                            .accessibility_label(format!("Git 分支 {branch_label}，点击查看变更"))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::GitBranch).xsmall().text_color(
                                if dirty > 0 {
                                    theme.warning
                                } else {
                                    theme.muted_foreground
                                },
                            ))
                            .label(branch_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_inspector_responsive();
                                this.selected_agent = None;
                                this.inspector_tab = InspectorTab::Changes;
                                this.refresh_git_status(cx);
                                cx.notify();
                            })),
                    );
        } else if !primary_root.is_empty() {
            context_strip_left = context_strip_left
                .child(div().text_xs().text_color(quiet_sep).child("·"))
                .child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(crate::ui::theme::quiet_text(self.is_dark))
                        .truncate()
                        .max_w(px(240.))
                        .child(abbreviate_home(&primary_root)),
                );
        }

        let att_count = self.pending_attachments.len();
        let mut attachments_bar = h_flex()
            .id("composer-attachments")
            .accessibility_id("tuka.chat.attachments")
            .role(Role::List)
            .aria_label("待发送附件")
            .items_center()
            .flex_wrap()
            .gap_1p5();
        let pending_image_gallery: Vec<ImagePreviewItem> = self
            .pending_attachments
            .iter()
            .enumerate()
            .filter(|(_, att)| att.is_image && !att.media.url.is_empty())
            .map(|(i, att)| {
                let full_url = self.api.authenticated_media_url(&att.media.url);
                ImagePreviewItem {
                    key: format!("pending-img:{i}"),
                    source: full_url.clone().into(),
                    title: if att.media.name.trim().is_empty() {
                        format!("待发送图片 {}", i + 1)
                    } else {
                        att.media.name.clone()
                    },
                    open_target: None,
                }
            })
            .collect();

        for (idx, att) in self.pending_attachments.iter().enumerate() {
            let can_preview = att.is_image && !att.media.url.is_empty();
            if can_preview {
                let gallery = pending_image_gallery.clone();
                let key = format!("pending-img:{idx}");
                let full_url = self.api.authenticated_media_url(&att.media.url);
                let title = if att.media.name.trim().is_empty() {
                    format!("待发送图片 {}", idx + 1)
                } else {
                    att.media.name.clone()
                };
                let fallback = ImagePreviewItem {
                    key: key.clone(),
                    source: full_url.clone().into(),
                    title: title.clone(),
                    open_target: None,
                };
                let hover_border = theme.primary.opacity(0.65);
                let ring = theme.ring;
                let gallery_key = gallery.clone();
                let key_key = key.clone();
                let fallback_key = fallback.clone();
                let fallback_label = title.clone();

                attachments_bar = attachments_bar.child(
                    div()
                        .id(named_id(format!("att-item:{idx}")))
                        .role(Role::ListItem)
                        .aria_position_in_set(idx + 1)
                        .aria_size_of_set(att_count)
                        .relative()
                        .size(px(64.))
                        .rounded_lg()
                        .overflow_hidden()
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .hover(move |s| s.border_color(hover_border))
                        .child(
                            div()
                                .id(named_id(format!("att-item:{idx}:preview")))
                                .role(Role::Image)
                                .aria_label(format!("图片附件：{title}，点击预览大图"))
                                .focusable()
                                .tab_stop(true)
                                .size_full()
                                .cursor_pointer()
                                .focus_visible(move |s| s.border_1().border_color(ring))
                                .on_mouse_down(MouseButton::Left, {
                                        let prewarm_source = fallback.source.clone();
                                        cx.listener(move |this, _, _, cx| {
                                            GlobalState::suppress_text_selection(cx);
                                        this.prewarm_preview_image(
                                            prewarm_source.clone(),
                                            ImageGallerySource::Session,
                                            cx,
                                        );
                                    })
                                        })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_gallery_image(
                                        gallery.clone(),
                                        key.clone(),
                                        fallback.clone(),
                                        ImageGallerySource::Session,
                                        cx,
                                    );
                                }))
                                .on_key_down(cx.listener(move |this, event, _, cx| {
                                    if is_activation_key(event) {
                                        cx.stop_propagation();
                                        this.open_gallery_image(
                                            gallery_key.clone(),
                                            key_key.clone(),
                                            fallback_key.clone(),
                                            ImageGallerySource::Session,
                                            cx,
                                        );
                                    }
                                }))
                                .child(
                                    img(full_url)
                                        .image_cache(&self.session_image_cache)
                                        .size_full()
                                        .object_fit(ObjectFit::Cover)
                                        .with_fallback(move || {
                                            h_flex()
                                                .size_full()
                                                .items_center()
                                                .justify_center()
                                                .px_1()
                                                .text_xs()
                                                .child(fallback_label.clone())
                                                .into_any_element()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .rounded_full()
                                .bg(theme.background.opacity(0.85))
                                .border_1()
                                .border_color(theme.border.opacity(0.8))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(
                                    Button::new(named_id(SharedString::from(format!(
                                        "rm-att:{idx}"
                                    ))))
                                    .accessibility_id(format!("tuka.chat.attachment.{idx}.remove"))
                                    .accessibility_label(format!("移除图片附件 {title}"))
                                    .ghost()
                                    .xsmall()
                                    .rounded_full()
                                    .icon(Icon::new(IconName::X).xsmall())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if idx < this.pending_attachments.len() {
                                            this.pending_attachments.remove(idx);
                                            cx.notify();
                                        }
                                    })),
                                ),
                        ),
                );
                continue;
            }

            let kind_word = if att.is_image { "图片" } else { "文件" };
            let preview_label = a11y_label_with(
                named_id(format!("att-item:{idx}:label")),
                format!("{kind_word}附件：{}", att.media.name),
                att.media.name.clone(),
            );
            attachments_bar = attachments_bar.child(
                h_flex()
                    .id(named_id(format!("att-item:{idx}")))
                    .role(Role::ListItem)
                    .aria_position_in_set(idx + 1)
                    .aria_size_of_set(att_count)
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded_lg()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(
                        Icon::new(if att.is_image {
                            IconName::File
                        } else {
                            IconName::Paperclip
                        })
                        .xsmall(),
                    )
                    .child(preview_label)
                    .child(
                        Button::new(named_id(SharedString::from(format!("rm-att:{idx}"))))
                            .accessibility_id(format!("tuka.chat.attachment.{idx}.remove"))
                            .accessibility_label(format!("移除附件 {}", att.media.name))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if idx < this.pending_attachments.len() {
                                    this.pending_attachments.remove(idx);
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }

        if self.uploading_attachments > 0 {
            let status_text = if self.uploading_attachments == 1 {
                "正在导入附件…".to_string()
            } else {
                format!("正在导入 {} 个附件…", self.uploading_attachments)
            };
            attachments_bar = attachments_bar.child(
                h_flex()
                    .id("composer-attachments-uploading")
                    .role(Role::Status)
                    .aria_label(status_text.clone())
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_1()
                    .rounded_lg()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child(status_text),
            );
        }

        let mut root = v_flex()
            .id("chat-main")
            .accessibility_id("tuka.chat.main")
            .role(Role::Main)
            .aria_label("任务工作区")
            .flex_1()
            .h_full()
            .min_h_0()
            .min_w_0()
            .bg(theme.background);

        // Minimal Header (omitted on Home so the floating white sheet matches Antigravity's open canvas)
        if !is_home {
            root = root.child(
                h_flex()
                    .id("chat-header")
                    .role(Role::Region)
                    .aria_label("任务标题栏")
                    .h(px(46.))
                    .flex_shrink_0()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.65))
                    .child(header_left)
                    .child(header_right),
            );
        }

        // Unified crisp floating white Composer with an integrated subtle top context bar
        let composer_focused = self.composer_input.focus_handle(cx).is_focused(window);
        let focused_border = crate::ui::theme::focused_card_border(self.is_dark);

        let mut inner_card = v_flex()
            .children(artifacts.todos.map(|items| self.composer_todos(items, cx)))
            .w_full()
            .px_3p5()
            .pt_2p5()
            .pb_2p5()
            .gap_2()
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Paste, _window, cx| {
                    if cx.read_from_clipboard().is_none() && this.handle_clipboard_paste(None, cx) {
                        cx.stop_propagation();
                    }
                }),
            );

        if !self.pending_attachments.is_empty() || self.uploading_attachments > 0 {
            inner_card = inner_card.child(attachments_bar);
        }

        let send_disabled = self.models.is_empty()
            || self.models_loading
            || self.models_error.is_some()
            || self.session_loading
            || self.uploading_attachments > 0
            || (self.composer_input.read(cx).value().trim().is_empty()
                && self.pending_attachments.is_empty());

        let has_draft_input = !self.composer_input.read(cx).value().trim().is_empty()
            || !self.pending_attachments.is_empty();
        let mut bottom_right = h_flex().items_center().gap_1p5();
        if !self.current_vm.running && has_draft_input && !send_disabled {
            bottom_right = bottom_right.child(
                div()
                    .text_xs()
                    .text_color(crate::ui::theme::quiet_text(self.is_dark))
                    .pr_0p5()
                    .child("Enter 发送"),
            );
        }
        if self.models_error.is_some() {
            bottom_right = bottom_right.child(
                Button::new("retry-models")
                    .accessibility_id("tuka.chat.retry-models")
                    .accessibility_label("重新加载可用模型")
                    .secondary()
                    .xsmall()
                    .icon(Icon::new(IconName::RefreshCw).xsmall())
                    .label("重试模型")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_models(cx))),
            );
        } else if self.models_loading {
            bottom_right = bottom_right.child(
                a11y_status("composer-hint", "正在加载可用模型", "加载模型中…")
                    .accessibility_id("tuka.chat.composer.hint")
                    .text_xs()
                    .text_color(theme.muted_foreground),
            );
        } else {
            let ctx_count =
                self.workspace_context.instructions.len() + self.workspace_context.skills.len();
            let ctx_label = if ctx_count > 0 {
                format!("上下文 ({ctx_count})")
            } else {
                "上下文".to_string()
            };
            bottom_right = bottom_right.child(
                Button::new("composer-context-btn")
                    .accessibility_id("tuka.chat.composer.context")
                    .accessibility_label("查看工作区规则与技能上下文")
                    .tooltip("查看工作区规则与技能上下文")
                    .ghost()
                    .small()
                    .icon(
                        Icon::new(IconName::Shield)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .label(ctx_label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_inspector_responsive();
                        this.selected_agent = None;
                        this.inspector_tab = InspectorTab::Context;
                        cx.notify();
                    })),
            );
        }

        // Enter queues a follow-up; the secondary Enter shortcut explicitly steers.
        if self.current_vm.running {
            let queue_disabled = send_disabled || self.current_vm.session_id.is_empty();
            let is_cancelling = self
                .cancelling_sessions
                .contains(&self.current_vm.session_id);
            bottom_right = bottom_right
                .child(
                    Button::new("steer-message-btn")
                        .ghost()
                        .xsmall()
                        .label("实时引导")
                        .disabled(
                            queue_disabled || is_cancelling || !self.pending_attachments.is_empty(),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.submit_current_message(true, window, cx)
                        })),
                )
                .child(
                    Button::new("queue-message-btn")
                        .accessibility_id("tuka.chat.composer.queue")
                        .accessibility_label("加入消息队列，当前任务结束后发送")
                        .secondary()
                        .small()
                        .icon(Icon::new(IconName::ArrowUp).small())
                        .rounded_full()
                        .tooltip("加入队列（Enter），当前任务结束后发送")
                        .disabled(queue_disabled)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.send_current_message(window, cx);
                        })),
                )
                .child(
                    Button::new("stop-run-btn")
                        .accessibility_id("tuka.chat.composer.stop")
                        .accessibility_label("停止当前任务，快捷键 Esc")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::Square).xsmall())
                        .rounded_full()
                        .tooltip(if is_cancelling {
                            "正在停止…（点击可重试）"
                        } else {
                            "停止（Esc）"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_current_run(cx))),
                );
        } else {
            bottom_right = bottom_right.child(
                Button::new("send-msg-btn")
                    .accessibility_id("tuka.chat.composer.send")
                    .accessibility_label("发送并执行任务")
                    .primary()
                    .small()
                    .icon(Icon::new(IconName::ArrowUp).small())
                    .rounded_full()
                    .tooltip("发送（Enter）")
                    .disabled(send_disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.send_current_message(window, cx);
                    })),
            );
        }

        let paste_entity = cx.entity().clone();
        inner_card = inner_card
            .child(
                div().w_full().child(
                    Textarea::new(&self.composer_input)
                        .accessibility_id("tuka.chat.composer.input")
                        .appearance(false)
                        .text_size(typography::COMPOSER)
                        .aria_label(if pending_plan.is_some() {
                            "方案修改意见"
                        } else {
                            "任务指令"
                        })
                        .on_paste(move |clipboard, _window, cx| {
                            paste_entity.update(cx, |this, cx| {
                                this.handle_clipboard_paste(Some(clipboard), cx)
                            })
                        }),
                ),
            )
            .child(
                h_flex()
                    .w_full()
                    .pt_1()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                Button::new("attach-file-btn")
                                    .accessibility_id("tuka.chat.composer.attach")
                                    .accessibility_label("添加图片或文件附件")
                                    .secondary()
                                    .small()
                                    .rounded_full()
                                    .icon(
                                        Icon::new(IconName::Plus)
                                            .small()
                                            .text_color(theme.foreground.opacity(0.75)),
                                    )
                                    .tooltip("添加图片或文件附件")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.pick_attachment(cx)),
                                    ),
                            )
                            .child(
                                Button::new("work-mode")
                                    .small()
                                    .secondary()
                                    .disabled(self.current_vm.running || self.session_loading)
                                    .label(if plan_prefix || reviewing_plan {
                                        "Plan"
                                    } else {
                                        "Auto"
                                    })
                                    .tooltip("切换自动执行 / 先制定方案")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if this.current_vm.reviewing_plan() {
                                            this.exit_plan(cx);
                                            return;
                                        }
                                        let value = this.composer_input.read(cx).value();
                                        let draft = value.strip_prefix("/plan ");
                                        let next = draft
                                            .map(str::to_owned)
                                            .unwrap_or_else(|| format!("/plan {value}"));
                                        this.composer_input.update(cx, |s, cx| {
                                            let end = next.len();
                                            s.set_value(next, window, cx);
                                            s.focus(window, cx);
                                            if draft.is_none() {
                                                s.set_selected_range(end..end, cx);
                                            }
                                        });
                                    })),
                            )
                            .when_some(provider_selector, |row, el| row.child(el))
                            .children(chat_selectors)
                            .when_some(openai_account_switcher, |row, el| row.child(el)),
                    )
                    .child(bottom_right),
            );

        let mut composer_box = v_flex()
            .id("chat-composer")
            .accessibility_id("tuka.chat.composer")
            .role(Role::Region)
            .aria_label("任务输入区")
            .w_full()
            .overflow_hidden()
            .rounded(px(16.))
            .bg(crate::ui::theme::composer_card_bg(self.is_dark))
            .border_1()
            .border_color(if composer_focused {
                focused_border
            } else {
                card_border
            });
        composer_box = if composer_focused {
            composer_box.shadow_md()
        } else {
            composer_box.shadow_sm()
        };
        let composer_box = composer_box
            .when(self.current_vm.session_id.is_empty(), |composer| {
                composer.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .bg(crate::ui::theme::composer_shell_bg(self.is_dark))
                        .border_b_1()
                        .border_color(theme.border.opacity(0.65))
                        .child(context_strip_left),
                )
            })
            .child(inner_card);

        let mut composer = Some(composer_box);
        let mut inline_artifacts: HashMap<_, _> = artifacts
            .documents
            .iter()
            .map(|doc| {
                (
                    doc.key.clone(),
                    self.render_inline_work_document(
                        doc,
                        &callbacks.on_work_action,
                        &callbacks.on_preview_image,
                        cx,
                    ),
                )
            })
            .collect();
        let run_notice = self.run_notices.get(&self.current_vm.session_id);

        if self.diff_fullscreen && !self.selected_diff_path.is_empty() {
            let copy_path = self.selected_diff_path.clone();
            let diff_body: gpui::AnyElement = if self.diff_loading {
                h_flex()
                    .id("full-diff-loading")
                    .role(Role::Status)
                    .aria_label("正在加载完整 Diff")
                    .items_center()
                    .gap_2()
                    .p_6()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().small())
                    .child("正在加载完整 Diff…")
                    .into_any_element()
            } else if let Some(diff) = &self.selected_diff {
                if diff.diff.trim().is_empty() {
                    a11y_status("full-diff-empty", "无文本差异内容", "（无文本差异内容）")
                        .p_6()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .into_any_element()
                } else {
                    render_unified_diff_view(
                        SharedString::from(format!("full-diff:{}", diff.path)),
                        &diff.diff,
                        None,
                        cx,
                    )
                }
            } else {
                div().into_any_element()
            };

            root = root.child(
                v_flex()
                    .id("full-diff-region")
                    .accessibility_id("tuka.chat.full-diff")
                    .role(Role::Region)
                    .aria_label(format!("全屏代码差异：{}", self.selected_diff_path))
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .px_4()
                            .py_2()
                            .bg(theme.secondary.opacity(0.45))
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        Icon::new(IconName::FileDiff)
                                            .small()
                                            .text_color(theme.primary),
                                    )
                                    .child(
                                        a11y_heading(
                                            "full-diff-path",
                                            2,
                                            self.selected_diff_path.clone(),
                                        )
                                        .text_xs()
                                        .font_semibold()
                                        .font_family(theme.mono_font_family.clone())
                                        .truncate(),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .child(
                                        copy_button(
                                            "full-diff-copy",
                                            copy_path,
                                            "复制当前差异文件路径",
                                            Some("复制路径"),
                                            cx,
                                        )
                                        .accessibility_id("tuka.chat.full-diff.copy-path"),
                                    )
                                    .child(
                                        Button::new("full-diff-close")
                                            .accessibility_id("tuka.chat.full-diff.close")
                                            .accessibility_label("退出全屏 Diff 并返回对话")
                                            .secondary()
                                            .xsmall()
                                            .icon(Icon::new(IconName::Minimize).xsmall())
                                            .label("返回对话 (Esc)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.diff_fullscreen = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("full-diff-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .py_2()
                            .child(diff_body),
                    ),
            );
        } else if self.current_vm.turns.is_empty()
            && run_notice.is_none()
            && !self.current_vm.running
            && !self.session_loading
            && !self
                .pending_questions
                .contains_key(&self.current_vm.session_id)
        {
            root = root.child(
                v_flex()
                    .id("new-task-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(div().w_full().my_auto().child(render_empty_workbench(
                        &empty_ctx,
                        &callbacks,
                        composer.take().unwrap().into_any_element(),
                        cx,
                    ))),
            );
        } else {
            root = root.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("chat-timeline-scroll")
                            .accessibility_id("tuka.chat.timeline")
                            .role(Role::Log)
                            .aria_label("任务对话与执行记录")
                            .size_full()
                            .track_scroll(&self.timeline_scroll)
                            .overflow_y_scroll()
                            .restrict_scroll_to_axis()
                            .on_scroll(cx.listener(
                                |this, event: &gpui::ScrollEvent, window, cx| {
                                    let delta = event.delta.pixel_delta(px(20.));
                                    if delta.y.abs() < delta.x.abs() || delta.y == px(0.) {
                                        return;
                                    }
                                    if delta.y > px(0.)
                                        && this.timeline_scroll.max_offset().y > px(0.)
                                    {
                                        this.follow_output = false;
                                        cx.notify();
                                    } else if delta.y < px(0.) && !this.follow_output {
                                        let view = cx.entity();
                                        window.on_next_frame(move |_, cx| {
                                            view.update(cx, |this, cx| {
                                                if !this.follow_output && this.near_timeline_end() {
                                                    this.follow_output = true;
                                                    cx.notify();
                                                }
                                            })
                                        });
                                    }
                                },
                            ))
                            .child(
                                v_flex()
                                    .child(
                                        gpui::image_cache(self.session_image_cache.clone())
                                            .w_full()
                                            .min_w_0()
                                            .child(render_chat_timeline(
                                                &self.current_vm,
                                                &mut self.timeline_plan_cache,
                                                &self.api,
                                                &empty_ctx,
                                                &self.expanded_thinking,
                                                &self.expanded_tools,
                                                &self.activity_overrides,
                                                &callbacks,
                                                &mut inline_artifacts,
                                                cx,
                                            )),
                                    )
                                    .children(run_notice.map(|(message, stopped)| {
                                        h_flex()
                                            .id("run-termination")
                                            .role(if *stopped { Role::Status } else { Role::Alert })
                                            .mx_auto()
                                            .max_w(px(732.))
                                            .w_full()
                                            .mb_4()
                                            .px_3()
                                            .py_2()
                                            .gap_2()
                                            .rounded_md()
                                            .bg(if *stopped {
                                                theme.warning.opacity(0.12)
                                            } else {
                                                theme.danger.opacity(0.12)
                                            })
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_sm()
                                                    .child(message.clone()),
                                            )
                                            .when_some(
                                                self.chat_models
                                                    .switch_back
                                                    .get(&self.current_vm.session_id)
                                                    .cloned(),
                                                |row, choice| {
                                                    row.child(
                                                        Button::new("restore-previous-model")
                                                            .secondary()
                                                            .xsmall()
                                                            .label(format!("切回 {}", choice.id))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.chat_models
                                                                        .select(choice.clone());
                                                                    this.run_notices.remove(
                                                                        &this.current_vm.session_id,
                                                                    );
                                                                    this.chat_models
                                                                        .switch_back
                                                                        .remove(
                                                                            &this
                                                                                .current_vm
                                                                                .session_id,
                                                                        );
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("new-chat-after-switch")
                                                            .secondary()
                                                            .xsmall()
                                                            .label("新建对话")
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    let provider = this.selected_model.clone();
                                                                    let model = this.chat_models.selection.clone();
                                                                    this.start_new_chat(cx);
                                                                    if this.current_vm.session_id.is_empty() {
                                                                        this.selected_model = provider;
                                                                        this.chat_models.restore(model);
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                },
                                            )
                                            .children(
                                                (!self
                                                    .chat_models
                                                    .switch_back
                                                    .contains_key(&self.current_vm.session_id)
                                                    && self
                                                        .current_vm
                                                        .turns
                                                        .iter()
                                                        .any(|turn| turn.is_user()))
                                                .then(|| {
                                                    Button::new("retry-run-notice")
                                                        .secondary()
                                                        .xsmall()
                                                        .label("重试")
                                                        .disabled(
                                                            self.current_vm.running
                                                                || self.session_loading,
                                                        )
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.retry_turn(
                                                                this.current_vm.turns.len(),
                                                                cx,
                                                            )
                                                        }))
                                                }),
                                            )
                                    })),
                            )
                            .context_menu(|menu, window, cx| {
                                let selected = TextSelection::selected_text(window, cx);
                                let copy_text = selected;
                                let has_selection = !copy_text.is_empty();
                                menu.item(
                                    PopupMenuItem::new("复制选中内容")
                                        .icon(IconName::Copy)
                                        .disabled(!has_selection)
                                        .on_click(move |_, _, cx| {
                                            if !copy_text.is_empty() {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_text.clone(),
                                                ));
                                            }
                                        }),
                                )
                                .item(PopupMenuItem::new("全选").on_click(|_, window, cx| {
                                    TextSelection::select_all(window, cx)
                                }))
                                .item(
                                    PopupMenuItem::new("清除选区")
                                        .icon(IconName::X)
                                        .disabled(!has_selection)
                                        .on_click(|_, window, cx| {
                                            TextSelection::clear(window, cx);
                                        }),
                                )
                            }),
                    )
                    .vertical_scrollbar(&TimelineScrollbar {
                        handle: self.timeline_scroll.clone(),
                        used: self.timeline_scrollbar_used.clone(),
                    })
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(px(22.))
                            .bg(gpui::linear_gradient(
                                180.,
                                gpui::linear_color_stop(theme.background.opacity(0.0), 0.0),
                                gpui::linear_color_stop(theme.background, 1.0),
                            )),
                    )
                    .child(if !self.follow_output {
                        div()
                            .absolute()
                            .bottom_5()
                            .right_5()
                            .rounded_full()
                            .shadow_sm()
                            .child(
                                Button::new("jump-to-latest")
                                    .accessibility_id("tuka.chat.jump-to-latest")
                                    .accessibility_label("回到最新消息")
                                    .secondary()
                                    .small()
                                    .rounded_full()
                                    .icon(Icon::new(IconName::ArrowDown).xsmall())
                                    .label("回到最新")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.follow_output = true;
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    }),
            );
        }

        // Live execution activity indicator
        let status_banner = resolve_chat_status_banner(
            self.session_loading,
            self.loading_session_id.as_deref(),
            &self.current_vm.session_id,
            self.current_vm.running,
            &self.running_sessions,
            &self.current_vm.active_status_label(),
        );
        if let Some(banner) = status_banner {
            let status_text = banner.status_text;
            let active_agent = if banner.show_running_controls {
                self.current_vm
                    .turns
                    .iter()
                    .rev()
                    .take_while(|t| !t.is_user())
                    .flat_map(|t| t.tool_calls.iter().rev())
                    .find(|tc| {
                        matches!(tc.name.as_str(), "browser_agent" | "computer_agent")
                            && !tc.completed
                            && self.current_vm.running
                    })
            } else {
                None
            };
            let activity = if let Some(tc) = active_agent {
                let inv = tc.invocation_id.clone();
                let call = tc.call_id.clone();
                let open = callbacks.on_open_agent.clone();
                let agent_label = if tc.name == "computer_agent" {
                    "桌面操控子代理"
                } else {
                    "浏览器子代理"
                };
                let step = callbacks
                    .latest_steps
                    .get(&(inv.clone(), call.clone()))
                    .map(String::as_str)
                    .unwrap_or("正在准备");
                Button::new("active-agent-details")
                    .ghost()
                    .xsmall()
                    .label(format!("{agent_label} · {step}"))
                    .icon(Icon::new(IconName::ChevronRight).xsmall())
                    .on_click(move |_, _, cx| open(inv.clone(), call.clone(), cx))
                    .into_any_element()
            } else {
                div()
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(status_text.clone())
                    .into_any_element()
            };
            let aria_label = if banner.show_running_controls {
                format!("{status_text}，按 Esc 可随时停止")
            } else {
                status_text.clone()
            };
            let mut status_row = h_flex()
                .id("chat-run-status")
                .accessibility_id("tuka.chat.run-status")
                .role(Role::Status)
                .aria_label(aria_label)
                .w_full()
                .max_w(px(780.))
                .mx_auto()
                .px_6()
                .py_1p5()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_x_3()
                .gap_y_1()
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(Spinner::new().xsmall().color(theme.primary))
                        .child(activity),
                );
            if banner.show_running_controls {
                status_row = status_row.child(
                    div()
                        .min_w_0()
                        .text_xs()
                        .text_color(crate::ui::theme::quiet_text(self.is_dark))
                        .child(
                            if self
                                .cancelling_sessions
                                .contains(&self.current_vm.session_id)
                            {
                                "正在停止当前任务…"
                            } else if cfg!(target_os = "macos") {
                                "Enter 排队 · ⌘Enter 实时引导 · Shift+Enter 换行"
                            } else {
                                "Enter 排队 · Ctrl+Enter 实时引导 · Shift+Enter 换行"
                            },
                        ),
                );
            }
            root = root.child(status_row);
            let queued_steers = if banner.show_running_controls {
                self.pending_steers
                    .get(&self.current_vm.session_id)
                    .cloned()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            if !queued_steers.is_empty() {
                let mut steer_strip = v_flex()
                    .w_full()
                    .max_w(px(780.))
                    .mx_auto()
                    .px_6()
                    .pb_1()
                    .gap_1();
                for s in &queued_steers {
                    let preview: String = s.text.chars().take(72).collect();
                    let suffix = if s.text.chars().count() > 72 {
                        "…"
                    } else {
                        ""
                    };
                    steer_strip = steer_strip.child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("实时引导（正在切换）：")
                            .child(
                                div()
                                    .text_color(theme.foreground)
                                    .child(format!("{preview}{suffix}")),
                            ),
                    );
                }
                root = root.child(steer_strip);
            }
        }

        let queued_messages = self.message_queue.messages(&self.current_vm.session_id);
        if !queued_messages.is_empty() {
            let mut queue_strip = v_flex()
                .id("queued-messages")
                .accessibility_id("tuka.chat.queue")
                .role(Role::List)
                .aria_label("待发送消息队列，当前任务结束后按顺序发送")
                .w_full()
                .max_w(px(780.))
                .mx_auto()
                .px_6()
                .pb_1()
                .max_h(px(180.))
                .overflow_y_scroll()
                .gap_1();
            let paused = self.message_queue.is_paused(&self.current_vm.session_id);
            let question_pending = self
                .pending_questions
                .contains_key(&self.current_vm.session_id);
            queue_strip = queue_strip.child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "待发送（{}）{}",
                                queued_messages.len(),
                                if paused { " · 已暂停" } else { "" }
                            )),
                    )
                    .when(paused, |header| {
                        header.child(
                            Button::new("resume-message-queue")
                                .secondary()
                                .xsmall()
                                .label("继续发送队列")
                                .disabled(
                                    self.current_vm.running
                                        || self.session_loading
                                        || question_pending,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let sid = this.current_vm.session_id.clone();
                                    this.message_queue.resume(&sid);
                                    this.send_next_queued_message(sid, cx);
                                    cx.notify();
                                })),
                        )
                    }),
            );
            for message in queued_messages {
                let id = message.id;
                let sid = self.current_vm.session_id.clone();
                let remove_sid = sid.clone();
                let request = &message.request;
                let attachment_count = request.images.len() + request.files.len();
                let preview: String = request.message.chars().take(96).collect();
                let suffix = if request.message.chars().count() > 96 {
                    "…"
                } else {
                    ""
                };
                let attachments = if attachment_count > 0 {
                    format!(" · {attachment_count} 个附件")
                } else {
                    String::new()
                };
                let running = self.current_vm.running;
                queue_strip = queue_strip.child(
                    h_flex()
                        .id(("queued-message", id))
                        .role(Role::ListItem)
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .text_xs()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{preview}{suffix}{attachments}")),
                        )
                        .child(
                            Button::new(("send-queued", id))
                                .ghost()
                                .xsmall()
                                .accessibility_label(if running {
                                    "立即发送此消息以引导当前任务"
                                } else {
                                    "立即发送此条"
                                })
                                .icon(Icon::new(IconName::ArrowUp).xsmall())
                                .tooltip(if message.sending {
                                    "正在发送…"
                                } else if running && attachment_count > 0 {
                                    "实时引导暂不支持附件，将在任务结束后发送"
                                } else if running {
                                    "立即发送，实时引导当前任务"
                                } else {
                                    "立即发送此条"
                                })
                                .disabled(
                                    message.sending
                                        || question_pending
                                        || self.session_loading
                                        || (running && attachment_count > 0),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.current_vm.running {
                                        this.steer_queued_message(sid.clone(), id, cx);
                                    } else {
                                        this.send_queued_message(sid.clone(), id, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new(("edit-queued", id))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Pencil).xsmall())
                                .tooltip("放回输入框编辑")
                                .accessibility_label("放回输入框编辑")
                                .disabled(
                                    message.sending || question_pending || self.session_loading,
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_queued_message(id, window, cx)
                                })),
                        )
                        .child(
                            Button::new(("remove-queued", id))
                                .ghost()
                                .xsmall()
                                .accessibility_label("移除排队消息")
                                .tooltip("移除排队消息")
                                .icon(Icon::new(IconName::X).xsmall())
                                .disabled(message.sending)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.message_queue.remove(&remove_sid, id);
                                    cx.notify();
                                })),
                        ),
                );
            }
            root = root.child(queue_strip);
        }

        // Human-in-the-Loop pending question panel docked above composer
        if let Some(pending_q) = self.pending_questions.get(&self.current_vm.session_id) {
            if let Some(draft) = self.question_drafts.get(&pending_q.request_id) {
                let q_ent1 = entity.clone();
                let q_ent2 = entity.clone();
                let q_ent3 = entity.clone();
                let q_ent4 = entity.clone();
                let q_enter = entity.clone();
                let q_callbacks = QuestionPanelCallbacks {
                    on_select_tab: Rc::new(move |idx, cx| {
                        q_ent1.update(cx, |this, cx| this.select_question_tab(idx, cx));
                    }),
                    on_toggle_option: Rc::new(move |qid, label, cx| {
                        q_ent2.update(cx, |this, cx| this.toggle_question_option(qid, label, cx));
                    }),
                    on_submit: Rc::new(move |cx| {
                        q_ent3.update(cx, |this, cx| this.submit_current_question(cx));
                    }),
                    on_dismiss: Rc::new(move |cx| {
                        q_ent4.update(cx, |this, cx| this.dismiss_current_question(cx));
                    }),
                };
                root = root.child(
                    div()
                        .w_full()
                        .max_w(px(780.))
                        .mx_auto()
                        .px_6()
                        .pt_2()
                        .pb_1()
                        .child(render_question_panel(
                            pending_q,
                            draft,
                            self.is_dark,
                            &q_callbacks,
                            &self.question_focus,
                            move |submit, cx| {
                                q_enter.update(cx, |this, cx| this.advance_question(submit, cx))
                            },
                            cx,
                        )),
                );
            }
        }

        if self
            .pending_questions
            .contains_key(&self.current_vm.session_id)
        {
            root = root.child(
                h_flex()
                    .id("composer-question-lock")
                    .role(Role::Status)
                    .w_full()
                    .max_w(px(732.))
                    .mx_auto()
                    .px_3()
                    .py_2()
                    .mb_3()
                    .gap_2()
                    .rounded_md()
                    .bg(cx.theme().secondary)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .child("请先在上方回答 Agent 的提问，或选择跳过。"),
                    )
                    .child(
                        Button::new("stop-awaiting-question")
                            .xsmall()
                            .secondary()
                            .label("停止任务")
                            .disabled(
                                self.cancelling_sessions
                                    .contains(&self.current_vm.session_id),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_current_run(cx))),
                    ),
            );
        } else if let Some(composer) = composer {
            root = root.child(
                div()
                    .w_full()
                    .max_w(px(780.))
                    .mx_auto()
                    .px_6()
                    .pb_4()
                    .pt_1p5()
                    .child(
                        v_flex()
                            .w_full()
                            .gap_2()
                            .children(pending_plan.map(|doc| {
                                self.plan_review_bar(doc, &callbacks.on_work_action, cx)
                            }))
                            .child(composer),
                    ),
            );
        }

        let mut workspace_row = h_flex()
            .id("chat-file-drop")
            .relative()
            .when(
                !self.diff_fullscreen
                    && !self.session_loading
                    && !self
                        .pending_questions
                        .contains_key(&self.current_vm.session_id),
                |row| {
                    row.drag_over::<gpui::ExternalPaths>(|style, _, _, cx| {
                        style
                            .bg(cx.theme().primary.opacity(0.13))
                            .border_2()
                            .border_color(cx.theme().primary)
                    })
                    .on_drop(cx.listener(
                        |this, paths: &gpui::ExternalPaths, _, cx| {
                            this.import_attachments(
                                paths.paths().to_vec(),
                                this.current_composer_key(),
                                cx,
                            );
                        },
                    ))
                },
            )
            .flex_1()
            .h_full()
            .min_h_0()
            .min_w_0()
            .items_start()
            .overflow_hidden()
            .child(root);

        if self.inspector_visible {
            if let Some((sid, inv, call)) = &self.selected_agent
                && sid == &self.current_vm.session_id
                && let Some(tc) = self
                    .current_vm
                    .turns
                    .iter()
                    .flat_map(|t| &t.tool_calls)
                    .find(|t| &t.invocation_id == inv && &t.call_id == call)
            {
                workspace_row = workspace_row.child(self.render_subagent_detail_panel(tc, sid, cx));
            } else {
                workspace_row = workspace_row.child(self.render_workspace_inspector(
                    &artifacts,
                    &callbacks.on_work_action,
                    &callbacks.on_preview_image,
                    cx,
                ));
            }
        }
        workspace_row
    }

    fn render_subagent_detail_panel(
        &self,
        tc: &ToolCallItem,
        sid: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let workspace_root = self
            .current_vm
            .workspace_roots
            .first()
            .or_else(|| self.workspace_context.roots.first())
            .map(String::as_str)
            .unwrap_or("");
        let done = tc.completed || !self.current_vm.running;
        let interrupted = (done && !tc.completed) || tc.is_interrupted_result();
        let is_err = !interrupted && tc.result.as_ref().is_some_and(|r| r.get("error").is_some());
        let agent_key = (sid.to_owned(), tc.invocation_id.clone(), tc.call_id.clone());
        let steps_live = self.agent_steps.get(&agent_key);
        let resolved_steps = resolve_subagent_steps(steps_live, tc.result.as_ref());
        let steps_count = tc
            .result
            .as_ref()
            .and_then(|r| r.get("steps"))
            .and_then(|v| v.as_u64())
            .filter(|n| *n > 0)
            .or_else(|| (!resolved_steps.is_empty()).then_some(resolved_steps.len() as u64));
        let screenshot_paths: Vec<PathBuf> = tc
            .result
            .as_ref()
            .and_then(|r| r.get("screenshots"))
            .and_then(|v| v.as_array())
            .map(|shots| {
                shots
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(PathBuf::from)
                    .filter(|p| p.exists())
                    .collect()
            })
            .unwrap_or_default();
        let step_screenshots: Vec<(u64, String, PathBuf)> = resolved_steps
            .iter()
            .filter_map(|(n, step)| {
                if !is_screenshot_step(&step.action) {
                    return None;
                }
                let path = step.screenshot_path.as_ref()?;
                path.exists()
                    .then(|| (*n, step.action.clone(), path.clone()))
            })
            .collect();
        let inline_shot_keys: HashSet<String> = step_screenshots
            .iter()
            .map(|(_, _, p)| normalize_screenshot_path_key(&p.to_string_lossy()))
            .collect();
        let mut seen_remaining_keys: HashSet<String> = HashSet::new();
        let remaining_screenshot_paths: Vec<PathBuf> = screenshot_paths
            .iter()
            .filter(|p| {
                let key = normalize_screenshot_path_key(&p.to_string_lossy());
                !inline_shot_keys.contains(&key) && seen_remaining_keys.insert(key)
            })
            .cloned()
            .collect();
        let total_screenshot_count = step_screenshots.len() + remaining_screenshot_paths.len();

        let is_partial = tc
            .result
            .as_ref()
            .and_then(|r| r.get("partial"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let status_badge = if !done {
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.primary.opacity(0.14))
                .text_xs()
                .text_color(theme.primary)
                .child(Spinner::new().xsmall().color(theme.primary))
                .child("运行中")
                .into_any_element()
        } else if interrupted {
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.warning.opacity(0.14))
                .text_xs()
                .text_color(theme.warning)
                .child(Icon::new(IconName::Square).xsmall())
                .child("已停止")
                .into_any_element()
        } else if is_err {
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.danger.opacity(0.14))
                .text_xs()
                .text_color(theme.danger)
                .child(Icon::new(IconName::CircleAlert).xsmall())
                .child("执行失败")
                .into_any_element()
        } else if is_partial {
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.warning.opacity(0.16))
                .text_xs()
                .text_color(theme.warning)
                .child(Icon::new(IconName::CircleAlert).xsmall())
                .child("部分完成")
                .into_any_element()
        } else {
            h_flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.success.opacity(0.14))
                .text_xs()
                .text_color(theme.success)
                .child(Icon::new(IconName::CircleCheck).xsmall())
                .child("已完成")
                .into_any_element()
        };

        let is_computer = tc.name == "computer_agent";
        let agent_title = if is_computer {
            "桌面操控子代理"
        } else {
            "浏览器子代理"
        };
        let mut header_left = h_flex()
            .flex_1()
            .items_center()
            .gap_2()
            .min_w_0()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded_md()
                    .flex_shrink_0()
                    .bg(theme.primary.opacity(0.14))
                    .child(Icon::new(IconName::Bot).xsmall().text_color(theme.primary)),
            )
            .child(
                a11y_heading("agent-detail", 2, agent_title)
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_semibold(),
            )
            .child(div().flex_shrink_0().child(status_badge));

        if let Some(count) = steps_count.filter(|c| *c > 0) {
            header_left = header_left.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme.secondary)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{count} 步")),
            );
        }
        if total_screenshot_count > 0 {
            header_left = header_left.child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme
                        .primary
                        .opacity(if self.is_dark { 0.16 } else { 0.10 }))
                    .border_1()
                    .border_color(
                        theme
                            .primary
                            .opacity(if self.is_dark { 0.30 } else { 0.22 }),
                    )
                    .text_xs()
                    .text_color(theme.primary)
                    .child(
                        Icon::new(IconName::Image)
                            .xsmall()
                            .text_color(theme.primary),
                    )
                    .child(format!("{total_screenshot_count} 张截图")),
            );
        }

        let mut body = v_flex().w_full().min_w_0().gap_3().p_3();

        // 1. Task Goal section
        if let Some(task) = tc.args.as_ref().and_then(|v| v["task"].as_str()) {
            let task = task.trim();
            if !task.is_empty() {
                let task_for_copy = task.to_owned();
                body = body.child(
                    v_flex()
                        .w_full()
                        .flex_shrink_0()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .px_2p5()
                                .py_1p5()
                                .justify_between()
                                .items_center()
                                .bg(theme.secondary.opacity(0.45))
                                .border_b_1()
                                .border_color(theme.border.opacity(0.75))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.muted_foreground)
                                        .child("任务目标"),
                                )
                                .child(copy_button(
                                    "agent-copy-task",
                                    task_for_copy,
                                    "复制任务指令",
                                    None,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .id(named_id(format!(
                                    "agent-task-scroll:{}:{}",
                                    tc.invocation_id, tc.call_id
                                )))
                                .w_full()
                                .max_h(px(160.))
                                .overflow_y_scrollbar()
                                .child(
                                    div()
                                        .w_full()
                                        .px_3()
                                        .py_2()
                                        .text_xs()
                                        .line_height(px(19.))
                                        .text_color(theme.foreground)
                                        .child(selectable_text(
                                            named_id(format!(
                                                "agent-task-text:{}:{}",
                                                tc.invocation_id, tc.call_id
                                            )),
                                            task.to_owned(),
                                        )),
                                ),
                        ),
                );
            }
        }

        // 2. Environment & Target section (Browser or Desktop Computer Control)
        if is_computer {
            let platform = tc
                .result
                .as_ref()
                .and_then(|r| r["platform"].as_str())
                .unwrap_or("")
                .trim();
            let target_app = tc
                .result
                .as_ref()
                .and_then(|r| r["target_app"].as_str())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| tc.args.as_ref().and_then(|a| a["app"].as_str()))
                .unwrap_or("")
                .trim();
            let target_title = tc
                .args
                .as_ref()
                .and_then(|a| a["title"].as_str())
                .unwrap_or("")
                .trim();
            let window_id = tc.args.as_ref().and_then(|a| a["window_id"].as_u64());

            if !platform.is_empty()
                || !target_app.is_empty()
                || !target_title.is_empty()
                || window_id.is_some()
            {
                let mut pills = h_flex().flex_wrap().items_center().gap_1p5();
                if !platform.is_empty() {
                    let platform_label = match platform.to_ascii_lowercase().as_str() {
                        "windows" => "Windows",
                        "darwin" | "macos" => "macOS",
                        _ => platform,
                    };
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.primary.opacity(0.12))
                            .text_xs()
                            .font_medium()
                            .text_color(theme.primary)
                            .child(platform_label.to_owned()),
                    );
                }
                if !target_app.is_empty() {
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.secondary)
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(target_app.to_owned()),
                    );
                }
                if let Some(wid) = window_id {
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.secondary)
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("window #{wid}")),
                    );
                }
                let mut target_card = v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p_2p5()
                    .gap_1p5()
                    .child(pills);
                if !target_title.is_empty() {
                    target_card = target_card.child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .line_height(px(18.))
                            .text_color(theme.foreground)
                            .child(selectable_text(
                                named_id(format!(
                                    "agent-target-title:{}:{}",
                                    tc.invocation_id, tc.call_id
                                )),
                                target_title.to_owned(),
                            )),
                    );
                }
                body = body.child(target_card);
            }
        } else if let Some(result) = &tc.result {
            let browser = result["browser"].as_str().unwrap_or("").trim();
            let profile = result["profile"].as_str().unwrap_or("").trim();
            let mode = result["mode"].as_str().unwrap_or("").trim();
            let page_title = result["page_title"].as_str().unwrap_or("").trim();
            let current_url = result["current_url"].as_str().unwrap_or("").trim();

            if !browser.is_empty()
                || !profile.is_empty()
                || !page_title.is_empty()
                || !current_url.is_empty()
            {
                let mut pills = h_flex().flex_wrap().items_center().gap_1p5();
                if !browser.is_empty() {
                    let lower = browser.to_ascii_lowercase();
                    let browser_label = match lower.as_str() {
                        "edge" => "Microsoft Edge",
                        "chrome" => "Google Chrome",
                        _ => browser,
                    };
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.primary.opacity(0.12))
                            .text_xs()
                            .font_medium()
                            .text_color(theme.primary)
                            .child(browser_label.to_owned()),
                    );
                }
                if !profile.is_empty() {
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.secondary)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(profile.to_owned()),
                    );
                }
                if !mode.is_empty() {
                    let mode_label = match mode {
                        "extension_bridge" | "extension" | "attached" => "扩展接管",
                        "direct_cdp" => "直连 CDP",
                        "launched" | "staged" => "独立会话",
                        other => other,
                    };
                    pills = pills.child(
                        div()
                            .px_1p5()
                            .py_px()
                            .rounded_sm()
                            .bg(theme.secondary)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(mode_label.to_owned()),
                    );
                }

                let mut page_card = v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p_2p5()
                    .gap_1p5()
                    .child(pills);

                if !page_title.is_empty() {
                    page_card = page_card.child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .line_height(px(18.))
                            .text_color(theme.foreground)
                            .child(selectable_text(
                                named_id(format!(
                                    "agent-page-title:{}:{}",
                                    tc.invocation_id, tc.call_id
                                )),
                                page_title.to_owned(),
                            )),
                    );
                }
                if !current_url.is_empty() {
                    let short = format_short_url(current_url);
                    let open_url = current_url.to_owned();
                    let copy_url = current_url.to_owned();
                    page_card = page_card.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(theme.muted.opacity(0.6))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(short),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_0p5()
                                    .child(copy_button(
                                        "agent-copy-url",
                                        copy_url,
                                        "复制完整链接",
                                        None,
                                        cx,
                                    ))
                                    .child(
                                        Button::new("agent-open-url")
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(IconName::ExternalLink).xsmall())
                                            .tooltip("在浏览器中打开")
                                            .accessibility_label("在浏览器中打开当前页面")
                                            .on_click(move |_, _, cx| {
                                                cx.open_url(&open_url);
                                            }),
                                    ),
                            ),
                    );
                }
                body = body.child(page_card);
            }
        }

        let agent_prefix = format!("agent:{}:{}", tc.invocation_id, tc.call_id);

        let summary_pair = tc.result.as_ref().and_then(|result| {
            if result.get("error").is_none() {
                let summary_raw = result["summary"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        serde_json::to_string_pretty(result).unwrap_or_else(|_| result.to_string())
                    });
                let summary_doc = IncrementalMarkdownDoc::from_complete(&summary_raw);
                Some((summary_raw, summary_doc))
            } else {
                None
            }
        });

        let subagent_gallery = collect_subagent_images_with_steps(
            &agent_prefix,
            &step_screenshots,
            summary_pair.as_ref().map(|(_, doc)| doc),
            &remaining_screenshot_paths,
            workspace_root,
            &self.api,
        );
        let subagent_preview_entity = cx.entity().clone();
        let subagent_prewarm_entity = cx.entity().clone();
        let subagent_gallery_for_cb = subagent_gallery.clone();
        let on_preview_subagent_image = OnPreviewImage::new(
            move |key, fallback, cx| {
                let gallery = subagent_gallery_for_cb.clone();
                subagent_preview_entity.update(cx, |this, cx| {
                    this.open_gallery_image(
                        gallery,
                        key,
                        fallback,
                        ImageGallerySource::Subagent,
                        cx,
                    );
                });
            },
            move |source, cx| {
                subagent_prewarm_entity.update(cx, |this, cx| {
                    this.prewarm_preview_image(source, ImageGallerySource::Subagent, cx);
                });
            },
        );

        // 3. Live / Recorded Step Timeline
        if !resolved_steps.is_empty() {
            let ring = theme.ring;
            let hover_border = theme.primary.opacity(0.65);
            let timeline = v_flex()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .overflow_hidden()
                .child(
                    h_flex()
                        .px_2p5()
                        .py_1p5()
                        .justify_between()
                        .items_center()
                        .bg(theme.secondary.opacity(0.45))
                        .border_b_1()
                        .border_color(theme.border.opacity(0.75))
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.muted_foreground)
                                .child("执行轨迹"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{} 步", resolved_steps.len())),
                        ),
                );
            let mut rows = v_flex().p_2p5().gap_2();
            for (n, step) in &resolved_steps {
                let mut step_content = v_flex().flex_1().min_w_0().gap_1p5().child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .line_height(px(18.))
                        .text_color(theme.foreground)
                        .child(selectable_text(
                            named_id(format!(
                                "agent-step:{}:{}:{n}",
                                tc.invocation_id, tc.call_id
                            )),
                            step.action.clone(),
                        )),
                );
                if is_screenshot_step(&step.action)
                    && let Some(path) = step.screenshot_path.as_ref().filter(|p| p.exists())
                {
                    let shot_key = subagent_step_shot_key(&agent_prefix, *n);
                    let shot_title = format!("第 {n:02} 步 · {}", step.action);
                    let open_target = Some(path.to_string_lossy().into_owned());
                    let fallback_item = ImagePreviewItem {
                        key: shot_key.clone(),
                        source: path.clone().into(),
                        title: shot_title.clone(),
                        open_target,
                    };
                    let cb_down = on_preview_subagent_image.clone();
                    let source_down = fallback_item.source.clone();
                    let cb_click = on_preview_subagent_image.clone();
                    let key_click = shot_key.clone();
                    let item_click = fallback_item.clone();
                    let cb_key = on_preview_subagent_image.clone();
                    let key_key = shot_key.clone();
                    let item_key = fallback_item;

                    let known_dims = lookup_image_dimensions(&source_down);
                    let mut shot_card = div()
                        .id(named_id(shot_key))
                        .role(Role::Image)
                        .aria_label(format!("{shot_title}，点击查看大图"))
                        .focusable()
                        .tab_stop(true)
                        .w_full()
                        .rounded_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.muted.opacity(0.35))
                        .cursor_pointer()
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| s.border_color(hover_border))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            GlobalState::suppress_text_selection(cx);
                            cb_down.prewarm(source_down.clone(), cx);
                        })
                        .on_click(move |_, _, cx| {
                            cb_click.open(key_click.clone(), item_click.clone(), cx);
                        })
                        .on_key_down(move |event, _, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                cb_key.open(key_key.clone(), item_key.clone(), cx);
                            }
                        });
                    if let Some((w, h)) = known_dims {
                        shot_card = shot_card.max_h(px(180.));
                        shot_card.style().aspect_ratio = Some((w as f32) / (h as f32).max(1.0));
                        shot_card = shot_card.child(
                            img(path.clone())
                                .image_cache(&self.subagent_image_cache)
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain),
                        );
                    } else {
                        shot_card = shot_card.child(
                            img(path.clone())
                                .image_cache(&self.subagent_image_cache)
                                .w_full()
                                .max_h(px(180.)),
                        );
                    }
                    step_content = step_content.child(shot_card);
                }
                rows = rows.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_px()
                                .rounded_sm()
                                .bg(theme.secondary)
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{n:02}")),
                        )
                        .child(step_content),
                );
            }
            body = body.child(timeline.child(rows));
        } else if !done {
            let status = self
                .agent_status
                .get(&agent_key)
                .map(String::as_str)
                .unwrap_or("正在准备");
            body = body.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .p_2p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall().color(theme.primary))
                    .child(status.to_owned()),
            );
        }

        // 4. Rendered Markdown Summary or Error + unified subagent image gallery
        if let Some(result) = &tc.result {
            if let Some(err_val) = result.get("error") {
                let err_text = err_val
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| err_val.to_string());
                if interrupted {
                    body = body.child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .p_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.warning.opacity(0.4))
                            .bg(theme.warning.opacity(0.08))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.warning)
                                    .child(Icon::new(IconName::Square).xsmall())
                                    .child("任务已停止（工具返回前被中止，可能已部分执行）"),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(theme.muted_foreground)
                                    .child(selectable_text(
                                        named_id(format!("{agent_prefix}:err:sel")),
                                        err_text,
                                    )),
                            ),
                    );
                } else {
                    body = body.child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap_2()
                            .p_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.danger.opacity(0.5))
                            .bg(theme.danger.opacity(0.08))
                            .child(
                                Icon::new(IconName::CircleAlert)
                                    .small()
                                    .text_color(theme.danger),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .line_height(px(18.))
                                    .text_color(theme.danger)
                                    .child(selectable_text(
                                        named_id(format!("{agent_prefix}:err:sel")),
                                        err_text,
                                    )),
                            ),
                    );
                }
            } else if let Some((summary_raw, summary_doc)) = &summary_pair {
                let summary_for_copy = summary_raw.clone();
                body = body.child(
                    v_flex()
                        .w_full()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .px_2p5()
                                .py_1p5()
                                .justify_between()
                                .items_center()
                                .bg(theme.secondary.opacity(0.45))
                                .border_b_1()
                                .border_color(theme.border.opacity(0.75))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.muted_foreground)
                                        .child("执行总结"),
                                )
                                .child(copy_button(
                                    "agent-copy-summary",
                                    summary_for_copy,
                                    "复制子代理执行总结",
                                    Some("复制"),
                                    cx,
                                )),
                        )
                        .child(
                            gpui::image_cache(self.subagent_image_cache.clone())
                                .w_full()
                                .min_w_0()
                                .px_3()
                                .py_2p5()
                                .child(render_compact_markdown_doc(
                                    &agent_prefix,
                                    summary_doc,
                                    workspace_root,
                                    &self.api,
                                    Some(&on_preview_subagent_image),
                                    cx,
                                )),
                        ),
                );
            }

            // 5. Remaining screenshots gallery if any (e.g. zoomed crops or legacy runs without step metadata)
            if !remaining_screenshot_paths.is_empty() {
                let ring = theme.ring;
                let hover_border = theme.primary.opacity(0.65);
                let mut gallery = v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p_2p5()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child(format!("页面截图（{}）", remaining_screenshot_paths.len())),
                    );
                for (idx, path) in remaining_screenshot_paths.into_iter().enumerate() {
                    let shot_key = format!("{agent_prefix}:shot:{idx}");
                    let shot_title = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("页面截图 {}", idx + 1));
                    let open_target = Some(path.to_string_lossy().into_owned());
                    let fallback_item = ImagePreviewItem {
                        key: shot_key.clone(),
                        source: path.clone().into(),
                        title: shot_title.clone(),
                        open_target,
                    };
                    let cb_down = on_preview_subagent_image.clone();
                    let source_down = fallback_item.source.clone();
                    let cb_click = on_preview_subagent_image.clone();
                    let key_click = shot_key.clone();
                    let item_click = fallback_item.clone();
                    let cb_key = on_preview_subagent_image.clone();
                    let key_key = shot_key.clone();
                    let item_key = fallback_item;

                    let known_dims = lookup_image_dimensions(&source_down);
                    let mut gallery_card = div()
                        .id(named_id(shot_key))
                        .role(Role::Image)
                        .aria_label(format!("{shot_title}，点击查看大图"))
                        .focusable()
                        .tab_stop(true)
                        .w_full()
                        .rounded_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.muted.opacity(0.35))
                        .cursor_pointer()
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| s.border_color(hover_border))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            GlobalState::suppress_text_selection(cx);
                            cb_down.prewarm(source_down.clone(), cx);
                        })
                        .on_click(move |_, _, cx| {
                            cb_click.open(key_click.clone(), item_click.clone(), cx);
                        })
                        .on_key_down(move |event, _, cx| {
                            if is_activation_key(event) {
                                cx.stop_propagation();
                                cb_key.open(key_key.clone(), item_key.clone(), cx);
                            }
                        });
                    if let Some((w, h)) = known_dims {
                        gallery_card = gallery_card.max_h(px(220.));
                        gallery_card.style().aspect_ratio = Some((w as f32) / (h as f32).max(1.0));
                        gallery_card = gallery_card.child(
                            img(path)
                                .image_cache(&self.subagent_image_cache)
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain),
                        );
                    } else {
                        gallery_card = gallery_card.child(
                            img(path)
                                .image_cache(&self.subagent_image_cache)
                                .w_full()
                                .max_h(px(220.)),
                        );
                    }
                    gallery = gallery.child(gallery_card);
                }
                body = body.child(gallery);
            }
        } else if !self.current_vm.running {
            body = body.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.45))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::CircleAlert).xsmall())
                    .child("执行已结束，未收到返回结果。"),
            );
        }

        let (_, _, agent_detail_w) = self.pane_widths();
        v_flex()
            .w(px(agent_detail_w))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .px_3()
                    .h(px(46.))
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.75))
                    .child(header_left)
                    .child(
                        Button::new("close-agent")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .tooltip(if cfg!(target_os = "macos") {
                                "关闭子代理详情 (⌘⇧B / Esc)"
                            } else {
                                "关闭子代理详情 (Ctrl+Shift+B / Esc)"
                            })
                            .accessibility_label(if cfg!(target_os = "macos") {
                                "关闭子代理详情，快捷键 Command Shift B 或 Esc"
                            } else {
                                "关闭子代理详情，快捷键 Ctrl Shift B 或 Esc"
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_inspector();
                                this.restore_focus_after_inspector_hide(window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id(named_id(format!(
                        "agent-log:{}:{}",
                        tc.invocation_id, tc.call_id
                    )))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .child(body)
                    .context_menu(|menu, window, cx| {
                        let selected = TextSelection::selected_text(window, cx);
                        let copy_text = selected;
                        let has_selection = !copy_text.is_empty();
                        menu.item(
                            PopupMenuItem::new("复制选中内容")
                                .icon(IconName::Copy)
                                .disabled(!has_selection)
                                .on_click(move |_, _, cx| {
                                    if !copy_text.is_empty() {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_text.clone(),
                                        ));
                                    }
                                }),
                        )
                        .item(
                            PopupMenuItem::new("清除选区")
                                .icon(IconName::X)
                                .disabled(!has_selection)
                                .on_click(|_, window, cx| {
                                    TextSelection::clear(window, cx);
                                }),
                        )
                    }),
            )
    }

    fn render_top_chrome(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ring = theme.ring;
        let is_dark = self.is_dark;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let hover_border = crate::ui::theme::focused_card_border(is_dark);
        let quiet = crate::ui::theme::quiet_text(is_dark);
        let app_menu = cx.weak_entity();
        let in_session =
            self.active_page == ActivePage::Chat && !self.current_vm.session_id.is_empty();
        let export_sid = self.current_vm.session_id.clone();
        let inspector_open = self.inspector_visible;
        let chatgpt_account_badge = resolve_session_chatgpt_account_badge(
            in_session,
            &self.current_vm.model,
            &self.settings,
        );
        let session_usage = if in_session {
            let live_subagent_usage: HashMap<(String, String), ReplyUsage> = self
                .agent_usage
                .iter()
                .filter(|((sid, _, _), _)| sid == &self.current_vm.session_id)
                .map(|((_, inv, call), usage)| ((inv.clone(), call.clone()), usage.clone()))
                .collect();
            ReplyUsage::for_session(&self.current_vm.turns, &live_subagent_usage)
        } else {
            None
        };
        let search_shortcut = if cfg!(target_os = "macos") {
            "⌘K"
        } else {
            "Ctrl+K"
        };

        let left_cluster = h_flex()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(
                Button::new("top-toggle-sidebar")
                    .accessibility_id("tuka.chat.toggle-sidebar")
                    .accessibility_label(match (self.sidebar_visible, cfg!(target_os = "macos")) {
                        (true, true) => "收起侧边栏，快捷键 Command B",
                        (false, true) => "展开侧边栏，快捷键 Command B",
                        (true, false) => "收起侧边栏，快捷键 Ctrl B",
                        (false, false) => "展开侧边栏，快捷键 Ctrl B",
                    })
                    .aria_expanded(self.sidebar_visible)
                    .tooltip(if cfg!(target_os = "macos") {
                        "切换侧边栏 (⌘B)"
                    } else {
                        "切换侧边栏 (Ctrl+B)"
                    })
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(if self.sidebar_visible {
                            IconName::PanelLeft
                        } else {
                            IconName::PanelLeftOpen
                        })
                        .small()
                        .text_color(theme.muted_foreground),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_sidebar_responsive();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("top-nav-back")
                    .accessibility_id("tuka.top.back")
                    .accessibility_label("后退")
                    .tooltip(if cfg!(target_os = "macos") {
                        "后退 (⌘←)"
                    } else {
                        "后退 (Alt+←)"
                    })
                    .ghost()
                    .xsmall()
                    .disabled(!self.can_go_back())
                    .icon(
                        Icon::new(IconName::ArrowLeft)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.navigate_back(cx);
                    })),
            )
            .child(
                Button::new("top-nav-forward")
                    .accessibility_id("tuka.top.forward")
                    .accessibility_label("前进")
                    .tooltip(if cfg!(target_os = "macos") {
                        "前进 (⌘→)"
                    } else {
                        "前进 (Alt+→)"
                    })
                    .ghost()
                    .xsmall()
                    .disabled(!self.can_go_forward())
                    .icon(
                        Icon::new(IconName::ArrowRight)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.navigate_forward(cx);
                    })),
            )
            .child(
                h_flex()
                    .id("top-search-btn")
                    .accessibility_id("tuka.top.search")
                    .role(Role::Button)
                    .aria_label("搜索对话")
                    .focusable()
                    .tab_stop(true)
                    .h(px(28.))
                    .ml_1()
                    .px_2p5()
                    .gap_1p5()
                    .items_center()
                    .rounded_full()
                    .bg(if self.search_visible {
                        theme.popover
                    } else {
                        theme.popover.opacity(0.72)
                    })
                    .border_1()
                    .border_color(if self.search_visible {
                        hover_border
                    } else {
                        card_border
                    })
                    .focus_visible(move |s| s.border_color(ring))
                    .hover(move |s| s.bg(theme.popover).border_color(hover_border))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.search_visible {
                            this.close_search_overlay(window, cx);
                        } else {
                            this.open_search_overlay(window, cx);
                        }
                    }))
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                        if is_activation_key(event) {
                            cx.stop_propagation();
                            if this.search_visible {
                                this.close_search_overlay(window, cx);
                            } else {
                                this.open_search_overlay(window, cx);
                            }
                        }
                    }))
                    .child(
                        Icon::new(IconName::Search)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        div()
                            .text_size(typography::CHROME_LABEL)
                            .text_color(theme.muted_foreground)
                            .child("搜索"),
                    )
                    .child(div().text_xs().text_color(quiet).child(search_shortcut)),
            );

        // Keep top chrome serene and integrate titlebar drag across Windows & macOS
        let is_windows = cfg!(target_os = "windows");
        let is_macos = cfg!(target_os = "macos");
        let has_custom_drag = is_windows || is_macos;
        let macos_traffic_lights = is_macos && !window.is_fullscreen();
        let settings_chrome_title = match self.settings_tab {
            SettingsTab::Schedules => "定时任务",
            SettingsTab::Memory => "长期记忆",
            _ => "设置",
        };
        let center_cluster = match self.active_page {
            ActivePage::Settings => h_flex()
                .flex_1()
                .h_full()
                .min_w_0()
                .justify_center()
                .items_center()
                .px_4()
                .when(has_custom_drag, |el| {
                    el.window_control_area(gpui::WindowControlArea::Drag)
                })
                .child(
                    div()
                        .text_size(typography::CHROME_LABEL)
                        .font_medium()
                        .text_color(theme.muted_foreground)
                        .child(settings_chrome_title),
                )
                .into_any_element(),
            ActivePage::Projects => h_flex()
                .flex_1()
                .h_full()
                .min_w_0()
                .justify_center()
                .items_center()
                .px_4()
                .when(has_custom_drag, |el| {
                    el.window_control_area(gpui::WindowControlArea::Drag)
                })
                .child(
                    div()
                        .text_size(typography::CHROME_LABEL)
                        .font_medium()
                        .text_color(theme.muted_foreground)
                        .child("项目管理"),
                )
                .into_any_element(),
            ActivePage::Chat => div()
                .flex_1()
                .h_full()
                .min_w_0()
                .when(has_custom_drag, |el| {
                    el.window_control_area(gpui::WindowControlArea::Drag)
                })
                .into_any_element(),
        };

        let mut right_cluster = h_flex().items_center().gap_1().flex_shrink_0();
        if let Some(chatgpt_account) = chatgpt_account_badge {
            right_cluster = right_cluster.child(
                div()
                    .when(session_usage.is_none(), |d| d.mr_1p5())
                    .flex_shrink_0()
                    .child(render_session_chatgpt_account_pill(
                        &chatgpt_account,
                        is_dark,
                        cx,
                    )),
            );
        }
        if let Some(session_usage) = session_usage {
            right_cluster = right_cluster.child(div().mr_1p5().flex_shrink_0().child(
                render_usage_compact_pill("session-token-count", &session_usage, cx),
            ));
        }
        if self.active_page == ActivePage::Chat {
            let insp_tooltip = match (self.inspector_visible, cfg!(target_os = "macos")) {
                (true, true) => "收起右侧边栏 (⌘⌥B) · 关闭 (⌘⇧B)",
                (false, true) => "展开右侧边栏 (⌘⌥B)",
                (true, false) => "收起右侧边栏 (Ctrl+Alt+B) · 关闭 (Ctrl+Shift+B)",
                (false, false) => "展开右侧边栏 (Ctrl+Alt+B)",
            };
            let mut insp_btn = h_flex()
                .id("top-toggle-inspector")
                .accessibility_id("tuka.chat.toggle-inspector")
                .role(Role::Button)
                .aria_label(match (self.inspector_visible, cfg!(target_os = "macos")) {
                    (true, true) => "收起右侧边栏，快捷键 Command Option B",
                    (false, true) => "展开右侧边栏，快捷键 Command Option B",
                    (true, false) => "收起右侧边栏，快捷键 Ctrl Alt B",
                    (false, false) => "展开右侧边栏，快捷键 Ctrl Alt B",
                })
                .aria_expanded(self.inspector_visible)
                .focusable()
                .tab_stop(true)
                .tooltip(move |window, cx| Tooltip::new(insp_tooltip).build(window, cx))
                .h(px(28.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .rounded(px(8.))
                .border_1()
                .border_color(if self.inspector_visible {
                    card_border
                } else {
                    theme.transparent
                })
                .bg(if self.inspector_visible {
                    theme.popover
                } else {
                    theme.transparent
                })
                .focus_visible(move |s| s.border_color(ring))
                .hover(move |s| {
                    if inspector_open {
                        s.bg(theme.popover).border_color(hover_border)
                    } else {
                        s.bg(theme.popover.opacity(0.7)).border_color(card_border)
                    }
                })
                .cursor_pointer()
                .text_size(typography::CHROME_LABEL)
                .font_medium()
                .text_color(if self.inspector_visible {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_inspector_responsive();
                    if !this.inspector_visible {
                        this.restore_focus_after_inspector_hide(window, cx);
                    }
                    cx.notify();
                }))
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        this.toggle_inspector_responsive();
                        if !this.inspector_visible {
                            this.restore_focus_after_inspector_hide(window, cx);
                        }
                        cx.notify();
                    }
                }))
                .child(
                    Icon::new(if self.inspector_visible {
                        IconName::PanelRightClose
                    } else {
                        IconName::PanelRight
                    })
                    .xsmall()
                    .text_color(if self.inspector_visible {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    }),
                )
                .child("检视器");
            if self.inspector_visible {
                insp_btn = insp_btn.shadow_xs();
            }
            right_cluster = right_cluster.child(insp_btn);
        }

        let data_dir_for_menu = self.api.endpoint().data_dir;
        right_cluster = right_cluster.child(
            Button::new("top-more-menu")
                .accessibility_id("tuka.top.more")
                .accessibility_label("更多选项")
                .tooltip("更多选项")
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(IconName::EllipsisVertical)
                        .small()
                        .text_color(theme.muted_foreground),
                )
                .dropdown_menu(move |mut menu, _, _| {
                    let app_new = app_menu.clone();
                    let app_search = app_menu.clone();
                    let app_export = app_menu.clone();
                    let app_updates = app_menu.clone();
                    let app_settings = app_menu.clone();
                    let app_dir = app_menu.clone();
                    let sid = export_sid.clone();
                    let dir = data_dir_for_menu.clone();
                    menu = menu
                        .item(
                            PopupMenuItem::new(if cfg!(target_os = "macos") {
                                "新建对话 (⌘N)"
                            } else {
                                "新建对话 (Ctrl+N)"
                            })
                            .icon(IconName::Plus)
                            .on_click(move |_, window, cx| {
                                let _ = app_new.update(cx, |this, cx| {
                                    this.new_task_from_sidebar(window, cx)
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new(if cfg!(target_os = "macos") {
                                "搜索对话与跳转 (⌘K)"
                            } else {
                                "搜索对话与跳转 (Ctrl+K)"
                            })
                            .icon(IconName::Search)
                            .on_click(move |_, window, cx| {
                                let _ = app_search.update(cx, |this, cx| {
                                    this.open_search_overlay(window, cx)
                                });
                            }),
                        );
                    if in_session {
                        menu = menu.item(
                            PopupMenuItem::new("导出当前对话为 Markdown")
                                .icon(IconName::Download)
                                .on_click(move |_, _, cx| {
                                    let _ = app_export.update(cx, |this, cx| {
                                        this.export_session(sid.clone(), cx)
                                    });
                                }),
                        );
                    }
                    menu = menu
                        .separator()
                        .item(
                            PopupMenuItem::new("检查应用更新")
                                .icon(IconName::Download)
                                .on_click(move |_, _, cx| {
                                    let _ = app_updates.update(cx, |this, cx| {
                                        this.open_updates_from_external(cx)
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(if cfg!(target_os = "macos") {
                                "设置 (⌘,)"
                            } else {
                                "设置 (Ctrl+,)"
                            })
                            .icon(IconName::Settings)
                            .on_click(move |_, _, cx| {
                                let _ = app_settings.update(cx, |this, cx| {
                                    this.open_settings_tab(SettingsTab::Models, cx)
                                });
                            }),
                        );
                    if !dir.trim().is_empty() {
                        menu = menu.item(
                            PopupMenuItem::new(if cfg!(target_os = "windows") {
                                "打开数据目录"
                            } else {
                                "在访达中打开数据目录"
                            })
                            .icon(IconName::FolderOpen)
                            .on_click(move |_, _, cx| {
                                let _ = app_dir.update(cx, |this, _| {
                                    this.open_in_finder(dir.clone())
                                });
                            }),
                        );
                    }
                    menu
                }),
        );

        if is_windows {
            let is_maximized = window.is_maximized();
            let controls = window.window_controls();
            let ctrl_fg = theme.foreground.opacity(0.76);
            let ctrl_hover_fg = theme.foreground;
            let ctrl_hover_bg = theme.secondary_hover;
            let ctrl_active_bg = theme.secondary_active;
            let close_hover_bg = theme.danger;
            let close_active_bg = theme.danger_active;
            let close_hover_fg = theme.danger_foreground;

            let mut win_controls = h_flex().items_center().h_full().flex_shrink_0();
            if controls.minimize {
                win_controls = win_controls.child(
                    div()
                        .id("win-ctrl-minimize")
                        .accessibility_id("tuka.window.minimize")
                        .role(Role::Button)
                        .aria_label("最小化窗口")
                        .flex()
                        .w(px(46.))
                        .h_full()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .text_color(ctrl_fg)
                        .hover(move |s| s.bg(ctrl_hover_bg).text_color(ctrl_hover_fg))
                        .active(move |s| s.bg(ctrl_active_bg).text_color(ctrl_hover_fg))
                        .window_control_area(gpui::WindowControlArea::Min)
                        .child(Icon::new(IconName::WindowMinimize).small()),
                );
            }
            if controls.maximize {
                win_controls = win_controls.child(
                    div()
                        .id("win-ctrl-maximize")
                        .accessibility_id("tuka.window.maximize")
                        .role(Role::Button)
                        .aria_label(if is_maximized {
                            "还原窗口"
                        } else {
                            "最大化窗口"
                        })
                        .flex()
                        .w(px(46.))
                        .h_full()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .text_color(ctrl_fg)
                        .hover(move |s| s.bg(ctrl_hover_bg).text_color(ctrl_hover_fg))
                        .active(move |s| s.bg(ctrl_active_bg).text_color(ctrl_hover_fg))
                        .window_control_area(gpui::WindowControlArea::Max)
                        .child(
                            Icon::new(if is_maximized {
                                IconName::WindowRestore
                            } else {
                                IconName::WindowMaximize
                            })
                            .small(),
                        ),
                );
            }
            win_controls = win_controls.child(
                div()
                    .id("win-ctrl-close")
                    .accessibility_id("tuka.window.close")
                    .role(Role::Button)
                    .aria_label("关闭窗口")
                    .flex()
                    .w(px(46.))
                    .h_full()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .text_color(ctrl_fg)
                    .hover(move |s| s.bg(close_hover_bg).text_color(close_hover_fg))
                    .active(move |s| s.bg(close_active_bg).text_color(close_hover_fg))
                    .window_control_area(gpui::WindowControlArea::Close)
                    .child(Icon::new(IconName::WindowClose).small()),
            );

            right_cluster = right_cluster
                .h_full()
                .child(
                    div()
                        .h(px(14.))
                        .w(px(1.))
                        .mx_1p5()
                        .bg(card_border.opacity(0.8)),
                )
                .child(win_controls);
        }

        h_flex()
            .id("top-chrome")
            .accessibility_id("tuka.top-chrome")
            .role(Role::Banner)
            .aria_label("顶部导航栏")
            .w_full()
            .h(px(42.))
            .flex_shrink_0()
            .justify_between()
            .items_center()
            .when(macos_traffic_lights, |el| el.pl(px(78.)))
            .when(!macos_traffic_lights, |el| el.pl_2p5())
            .when(!is_windows, |el| el.pr_2p5())
            .bg(theme.sidebar)
            .child(left_cluster)
            .child(center_cluster)
            .child(right_cluster)
    }

    fn open_search_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_visible = true;
        let search = self.search_input.focus_handle(cx);
        window.on_next_frame(move |window, cx| search.focus(window, cx));
        cx.notify();
    }

    fn close_search_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_visible = false;
        self.search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.task_lists.remove(&TaskListScope::Search);
        self.refresh_sessions(cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn collect_quick_search_sessions(&self, query: &str) -> (Vec<SessionListItem>, bool) {
        let trimmed = query.trim();
        if !trimmed.is_empty() {
            if let Some(tasks) = self.task_lists.get(&TaskListScope::Search) {
                let loading = tasks.loading.is_some();
                if !tasks.page.sessions.is_empty() || !loading {
                    return (
                        tasks.page.sessions.iter().take(12).cloned().collect(),
                        loading,
                    );
                }
            }
            let needle = trimmed.to_ascii_lowercase();
            let mut seen = HashSet::new();
            let mut matched = Vec::new();
            for (scope, list) in &self.task_lists {
                if matches!(scope, TaskListScope::Search) {
                    continue;
                }
                for item in &list.page.sessions {
                    if seen.insert(item.id.clone())
                        && item.title.to_ascii_lowercase().contains(&needle)
                    {
                        matched.push(item.clone());
                    }
                }
            }
            matched.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            matched.truncate(12);
            return (matched, true);
        }

        let mut seen = HashSet::new();
        let mut recent = Vec::new();
        for (scope, list) in &self.task_lists {
            if matches!(scope, TaskListScope::Search) {
                continue;
            }
            for item in &list.page.sessions {
                if !item.archived && seen.insert(item.id.clone()) {
                    recent.push(item.clone());
                }
            }
        }
        recent.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        recent.truncate(8);
        (recent, false)
    }

    fn render_quick_search_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let hover_bg = theme.secondary.opacity(if is_dark { 0.85 } else { 0.9 });
        let quiet = crate::ui::theme::quiet_text(is_dark);
        let query = self.search_input.read(cx).value().to_string();
        let query_trimmed = query.trim().to_string();
        let (sessions, searching) = self.collect_quick_search_sessions(&query_trimmed);
        let first_session_id = sessions.first().map(|s| s.id.clone());

        let project_names: HashMap<&str, &str> = self
            .projects
            .iter()
            .map(|p| (p.id.as_str(), p.name.as_str()))
            .collect();

        let mut body = v_flex()
            .id("quick-search-results")
            .max_h(px(420.))
            .overflow_y_scroll()
            .p_2()
            .gap_1();

        if query_trimmed.is_empty() {
            let quick_actions: [(&str, &str, IconName, &str); 4] = [
                (
                    "new",
                    "新建对话",
                    IconName::Plus,
                    if cfg!(target_os = "macos") { "⌘N" } else { "Ctrl+N" },
                ),
                ("schedules", "定时任务", IconName::Clock, ""),
                ("memory", "长期记忆", IconName::Brain, ""),
                (
                    "settings",
                    "设置",
                    IconName::Settings,
                    if cfg!(target_os = "macos") { "⌘," } else { "Ctrl+," },
                ),
            ];
            body = body.child(
                div()
                    .px_2p5()
                    .pt_1()
                    .pb_0p5()
                    .text_size(typography::META)
                    .font_medium()
                    .text_color(quiet)
                    .child("快捷操作"),
            );
            for (action_key, title, icon, shortcut) in quick_actions {
                let key_owned = action_key.to_string();
                body = body.child(
                    h_flex()
                        .id(named_id(format!("quick-search-action:{action_key}")))
                        .role(Role::Button)
                        .aria_label(title)
                        .cursor_pointer()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_2()
                        .rounded(px(8.))
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_search_overlay(window, cx);
                            match key_owned.as_str() {
                                "new" => this.new_task_from_sidebar(window, cx),
                                "schedules" => this.open_settings_tab(SettingsTab::Schedules, cx),
                                "memory" => this.open_settings_tab(SettingsTab::Memory, cx),
                                "settings" => this.open_settings_tab(SettingsTab::Models, cx),
                                _ => {}
                            }
                        }))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(icon)
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(theme.foreground)
                                        .child(title),
                                ),
                        )
                        .when(!shortcut.is_empty(), |row| {
                            row.child(div().text_xs().text_color(quiet).child(shortcut))
                        }),
                );
            }
        }

        let section_title = if query_trimmed.is_empty() {
            "最近对话".to_string()
        } else if searching {
            "正在跨项目搜索…".to_string()
        } else {
            format!("匹配对话（{}）", sessions.len())
        };
        body = body.child(
            div()
                .px_2p5()
                .pt_2()
                .pb_0p5()
                .text_size(typography::META)
                .font_medium()
                .text_color(quiet)
                .child(section_title),
        );

        if sessions.is_empty() && !searching {
            body = body.child(
                div()
                    .px_3()
                    .py_6()
                    .text_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if query_trimmed.is_empty() {
                        "暂无历史对话"
                    } else {
                        "未找到匹配的对话，请尝试其他关键词"
                    }),
            );
        } else {
            for (idx, item) in sessions.iter().enumerate() {
                let sid = item.id.clone();
                let proj_label = if item.project_id.is_empty() {
                    "默认工作区"
                } else {
                    project_names
                        .get(item.project_id.as_str())
                        .copied()
                        .unwrap_or("项目")
                };
                let rel_time = format_relative_time(&item.updated_at);
                let title_text = if item.title.trim().is_empty() {
                    "未命名对话".to_string()
                } else {
                    item.title.clone()
                };
                body = body.child(
                    h_flex()
                        .id(named_id(format!("quick-search-session:{idx}:{}", item.id)))
                        .role(Role::Button)
                        .aria_label(title_text.clone())
                        .cursor_pointer()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_2p5()
                        .py_2()
                        .rounded(px(8.))
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_search_overlay(window, cx);
                            this.load_session(sid.clone(), cx);
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::MessageSquare)
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .text_color(theme.foreground)
                                        .child(title_text),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_px()
                                        .rounded_full()
                                        .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                                        .text_size(typography::META)
                                        .text_color(theme.muted_foreground)
                                        .child(proj_label.to_string()),
                                )
                                .child(
                                    div()
                                        .text_size(typography::META)
                                        .text_color(quiet)
                                        .child(rel_time),
                                ),
                        ),
                );
            }
        }

        div()
            .id("quick-search-backdrop")
            .accessibility_id("tuka.search.overlay")
            .role(Role::Dialog)
            .aria_label("快速搜索对话与操作")
            .absolute()
            .inset_0()
            .bg(gpui::black().opacity(if is_dark { 0.55 } else { 0.25 }))
            .flex()
            .justify_center()
            .items_start()
            .pt(px(88.))
            .px_4()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_search_overlay(window, cx);
                }),
            )
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close_search_overlay(window, cx);
                } else if event.keystroke.key == "enter"
                    && !event.keystroke.modifiers.modified()
                    && let Some(sid) = first_session_id.clone()
                {
                    cx.stop_propagation();
                    this.close_search_overlay(window, cx);
                    this.load_session(sid, cx);
                }
            }))
            .child(
                v_flex()
                    .id("quick-search-dialog")
                    .w(px(580.))
                    .max_w_full()
                    .rounded(px(14.))
                    .bg(theme.popover)
                    .border_1()
                    .border_color(card_border)
                    .shadow_xl()
                    .overflow_hidden()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_2p5()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.75))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.search_input)
                                        .role(Role::SearchInput)
                                        .accessibility_id("tuka.sidebar.search")
                                        .aria_label("搜索对话")
                                        .prefix(
                                            Icon::new(IconName::Search)
                                                .xsmall()
                                                .text_color(theme.muted_foreground),
                                        )
                                        .cleanable(true),
                                ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(5.))
                                    .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                                    .text_size(typography::META)
                                    .text_color(quiet)
                                    .child("Esc"),
                            ),
                    )
                    .child(body)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .px_3p5()
                            .py_2()
                            .border_t_1()
                            .border_color(theme.border.opacity(0.65))
                            .bg(theme.sidebar.opacity(0.55))
                            .text_size(typography::META)
                            .text_color(quiet)
                            .child("跨项目搜索历史对话或一键跳转功能页")
                            .child("Enter 打开首项 · Esc 关闭"),
                    ),
            )
    }

    fn memory_storage_dir(&self) -> Option<String> {
        let data_dir = self.api.endpoint().data_dir;
        if data_dir.trim().is_empty() {
            return None;
        }
        Some(
            Path::new(&data_dir)
                .join("sessions")
                .join("memory")
                .to_string_lossy()
                .into_owned(),
        )
    }

    fn is_memory_idle_dirty(&self, cx: &App) -> bool {
        let raw = self.settings_inputs.memory_idle_seconds.read(cx).value();
        raw.trim() != self.settings.memory.idle_seconds.to_string()
    }

    fn resolve_memory_source_titles(&self) -> HashMap<String, String> {
        let mut titles = HashMap::new();
        let MemoryDocState::Viewing { entry, .. } = &self.memory_workspace.doc else {
            return titles;
        };
        if entry.sources.is_empty() {
            return titles;
        }
        let needed: HashSet<&str> = entry
            .sources
            .iter()
            .map(|src| src.session_id.as_str())
            .filter(|sid| !sid.trim().is_empty())
            .collect();
        if needed.is_empty() {
            return titles;
        }
        for list in self.task_lists.values() {
            for item in &list.page.sessions {
                if needed.contains(item.id.as_str())
                    && !item.title.trim().is_empty()
                    && !titles.contains_key(&item.id)
                {
                    titles.insert(item.id.clone(), item.title.trim().to_string());
                    if titles.len() == needed.len() {
                        return titles;
                    }
                }
            }
        }
        titles
    }

    fn sync_active_memory_with_visible(&mut self, cx: &mut Context<Self>) {
        if self.memory_workspace.is_editing() || self.memory_workspace.saving {
            return;
        }
        let query = self
            .settings_inputs
            .memory_search
            .read(cx)
            .value()
            .to_string();
        self.memory_workspace
            .ensure_list_cache(&self.memories, self.memories_version, &query);
        let active_visible = self.memory_workspace.active_path().is_some_and(|p| {
            self.memory_workspace
                .visible_indices
                .iter()
                .any(|&idx| self.memories[idx].path == p)
        });
        if !active_visible
            && let Some(&first_idx) = self.memory_workspace.visible_indices.first()
        {
            let next = self.memories[first_idx].path.clone();
            self.fetch_memory_file(next, true, cx);
        }
    }

    fn on_memory_search_changed(&mut self, cx: &mut Context<Self>) {
        self.memory_workspace
            .list_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
        let query = self
            .settings_inputs
            .memory_search
            .read(cx)
            .value()
            .trim()
            .to_string();
        self.memory_search_request = self.memory_search_request.wrapping_add(1);
        let req_id = self.memory_search_request;

        if query.is_empty() {
            self.memory_search_task = None;
            self.memory_workspace.clear_remote_search();
            self.sync_active_memory_with_visible(cx);
            if self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Memory
            {
                cx.notify();
            }
            return;
        }

        // Immediate local metadata filter + active selection sync; follow up with debounced
        // backend `/memories/search` so body-text matches also surface seamlessly.
        self.sync_active_memory_with_visible(cx);
        if self.active_page == ActivePage::Settings && self.settings_tab == SettingsTab::Memory {
            cx.notify();
        }
        let api = self.api.clone();
        let rt = self.rt.clone();
        let search_query = query.clone();
        self.memory_search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let res = rt
                .spawn(async move { api.search_memories(&search_query).await })
                .await;
            if let Ok(Ok(matches)) = res {
                let paths: HashSet<String> = matches.into_iter().map(|m| m.path).collect();
                let _ = this.update(cx, |this, cx| {
                    if this.memory_search_request != req_id {
                        return;
                    }
                    let current = this
                        .settings_inputs
                        .memory_search
                        .read(cx)
                        .value()
                        .trim()
                        .to_string();
                    if current != query {
                        return;
                    }
                    this.memory_workspace
                        .set_remote_search_results(query, paths);
                    this.sync_active_memory_with_visible(cx);
                    if this.active_page == ActivePage::Settings
                        && this.settings_tab == SettingsTab::Memory
                    {
                        cx.notify();
                    }
                });
            }
        }));
    }

    fn reset_memory_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.memory_workspace.category_filter = "all".into();
        self.memory_search_request = self.memory_search_request.wrapping_add(1);
        self.memory_search_task = None;
        self.memory_workspace.clear_remote_search();
        self.settings_inputs.memory_search.update(cx, |input, cx| {
            if !input.value().is_empty() {
                input.set_value(String::new(), window, cx);
            }
        });
        self.memory_workspace
            .list_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
        self.sync_active_memory_with_visible(cx);
        cx.notify();
    }

    fn step_memory_selection(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || self.memories.is_empty() {
            return;
        }
        let query = self
            .settings_inputs
            .memory_search
            .read(cx)
            .value()
            .to_string();
        self.memory_workspace
            .ensure_list_cache(&self.memories, self.memories_version, &query);
        let visible = &self.memory_workspace.visible_indices;
        if visible.is_empty() {
            return;
        }
        let current_pos = self.memory_workspace.active_path().and_then(|active| {
            visible
                .iter()
                .position(|&idx| self.memories[idx].path == active)
        });
        let next_pos = match current_pos {
            Some(pos) => (pos as isize + delta).clamp(0, (visible.len() - 1) as isize) as usize,
            None if delta >= 0 => 0,
            None => visible.len() - 1,
        };
        if current_pos == Some(next_pos) {
            return;
        }
        let next_path = self.memories[visible[next_pos]].path.clone();
        self.memory_workspace.list_scroll.scroll_to_item(next_pos);
        self.select_memory(next_path, window, cx);
    }

    fn copy_current_memory_body(&mut self, cx: &mut Context<Self>) {
        let body = match &self.memory_workspace.doc {
            MemoryDocState::Viewing { form, .. } => Some(form.body.clone()),
            _ => None,
        };
        if let Some(text) = body {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.set_banner("已复制记忆正文", false, cx);
        }
    }

    fn copy_current_memory_path(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.memory_workspace.active_path().map(str::to_string) {
            cx.write_to_clipboard(ClipboardItem::new_string(path));
            self.set_banner("已复制文件路径", false, cx);
        }
    }

    fn save_memory_idle_seconds(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_saving {
            return;
        }
        let value = self.settings_inputs.memory_idle_seconds.read(cx).value();
        let Ok(seconds @ 15..=3600) = value.trim().parse::<i32>() else {
            self.set_banner("静默提炼等待请输入 15–3600 秒的整数", true, cx);
            return;
        };
        self.apply_settings_update(
            json!({ "memory": { "idleSeconds": seconds } }),
            window,
            cx,
        );
    }

    fn auto_select_first_memory(&mut self, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || self.memories.is_empty() {
            return;
        }
        let query = self
            .settings_inputs
            .memory_search
            .read(cx)
            .value()
            .to_string();
        self.memory_workspace
            .ensure_list_cache(&self.memories, self.memories_version, &query);
        if let Some(&first_idx) = self.memory_workspace.visible_indices.first() {
            let path = self.memories[first_idx].path.clone();
            self.fetch_memory_file(path, true, cx);
        }
    }

    fn fetch_memory_file(&mut self, path: String, show_loading: bool, cx: &mut Context<Self>) {
        self.memory_request = self.memory_request.wrapping_add(1);
        let request_id = self.memory_request;
        let entry = self
            .memories
            .iter()
            .find(|e| e.path == path)
            .cloned()
            .unwrap_or_else(|| MemoryEntryView {
                path: path.clone(),
                name: String::new(),
                summary: String::new(),
                category: String::new(),
                scope: String::new(),
                revision: String::new(),
                updated_at: String::new(),
                sources: Vec::new(),
            });
        self.memory_workspace.conflict_notice = None;
        if show_loading {
            self.memory_workspace.doc = MemoryDocState::Loading {
                entry: entry.clone(),
            };
            self.memory_workspace.recompute_edit_metrics(&self.settings_inputs, cx);
            self.memory_workspace
                .preview_scroll
                .set_offset(gpui::point(px(0.), px(0.)));
            cx.notify();
        }
        // Dispatch HTTP request on tokio immediately before hopping to ForegroundExecutor.
        let api = self.api.clone();
        let requested = path.clone();
        let task = self
            .rt
            .spawn(async move { api.read_memory_file(&requested).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.memory_request != request_id {
                    return;
                }
                match result {
                    Ok(Ok(file)) if file.path == path => {
                        let latest_entry = this
                            .memories
                            .iter()
                            .find(|e| e.path == path)
                            .cloned()
                            .unwrap_or(entry);
                        let stale_list = !latest_entry.revision.is_empty()
                            && !file.revision.is_empty()
                            && latest_entry.revision != file.revision;
                        let form = memory_form_from_file(Some(&latest_entry), &file.content);
                        let doc = IncrementalMarkdownDoc::from_complete(&form.body);
                        this.memory_workspace.category_draft = form.category.clone();
                        this.memory_workspace.doc = MemoryDocState::Viewing {
                            entry: latest_entry,
                            revision: file.revision,
                            form,
                            doc,
                        };
                        this.memory_workspace
                            .recompute_edit_metrics(&this.settings_inputs, cx);
                        if stale_list {
                            this.refresh_memories(cx);
                        }
                        cx.notify();
                    }
                    Ok(Ok(_)) => {
                        this.memory_workspace.doc = MemoryDocState::LoadError {
                            entry,
                            message: "返回的文件路径与请求不匹配".into(),
                        };
                        cx.notify();
                    }
                    Ok(Err(err)) => {
                        this.memory_workspace.doc = MemoryDocState::LoadError {
                            entry,
                            message: err.to_string(),
                        };
                        cx.notify();
                    }
                    Err(err) => {
                        this.memory_workspace.doc = MemoryDocState::LoadError {
                            entry,
                            message: err.to_string(),
                        };
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn select_memory(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving {
            return;
        }
        if self.memory_workspace.active_path() == Some(path.as_str())
            && !matches!(self.memory_workspace.doc, MemoryDocState::LoadError { .. })
        {
            return;
        }
        let target = path.clone();
        if self.confirm_discard(
            move |this, window, cx| this.select_memory(target.clone(), window, cx),
            cx,
        ) {
            return;
        }
        if self.memory_workspace.is_editing() {
            clear_memory_inputs(&self.settings_inputs, window, cx);
        }
        self.fetch_memory_file(path, true, cx);
    }

    fn start_create_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || !self.settings.memory.enabled {
            return;
        }
        if self.memories.len() >= MEMORY_MAX_FILES {
            self.set_banner("已达 200 条记忆上限，请先删除或合并旧记忆", true, cx);
            return;
        }
        if self.memory_workspace.is_creating() {
            return;
        }
        if self.confirm_discard(|this, window, cx| this.start_create_memory(window, cx), cx) {
            return;
        }
        self.memory_request = self.memory_request.wrapping_add(1);
        let previous_path = self.memory_workspace.active_path().map(str::to_string);
        let form = MemoryForm::default();
        self.memory_workspace.category_draft = form.category.clone();
        self.memory_workspace.conflict_notice = None;
        self.memory_workspace
            .list_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
        self.memory_workspace.doc = MemoryDocState::Editing {
            target: MemoryEditTarget::New { previous_path },
            previewing: false,
            preview_doc: IncrementalMarkdownDoc::new(),
        };
        hydrate_memory_inputs(&self.settings_inputs, &form, window, cx);
        self.memory_workspace
            .recompute_edit_metrics(&self.settings_inputs, cx);
        let focus = self.settings_inputs.memory_name.focus_handle(cx);
        window.on_next_frame(move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    fn start_edit_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving {
            return;
        }
        let (entry, revision, form) = match &self.memory_workspace.doc {
            MemoryDocState::Viewing {
                entry,
                revision,
                form,
                ..
            } => (entry.clone(), revision.clone(), form.clone()),
            _ => return,
        };
        self.memory_workspace.category_draft = form.category.clone();
        self.memory_workspace.conflict_notice = None;
        self.memory_workspace.doc = MemoryDocState::Editing {
            target: MemoryEditTarget::Existing {
                entry,
                revision,
                saved: form.clone(),
            },
            previewing: false,
            preview_doc: IncrementalMarkdownDoc::from_complete(&form.body),
        };
        hydrate_memory_inputs(&self.settings_inputs, &form, window, cx);
        self.memory_workspace
            .recompute_edit_metrics(&self.settings_inputs, cx);
        let focus = self.settings_inputs.memory_editor.focus_handle(cx);
        window.on_next_frame(move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    fn discard_memory_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut restore_path: Option<String> = None;
        let next_doc = match std::mem::replace(&mut self.memory_workspace.doc, MemoryDocState::Empty)
        {
            MemoryDocState::Editing {
                target:
                    MemoryEditTarget::Existing {
                        entry,
                        revision,
                        saved,
                    },
                ..
            } => {
                let doc = IncrementalMarkdownDoc::from_complete(&saved.body);
                self.memory_workspace.category_draft = saved.category.clone();
                MemoryDocState::Viewing {
                    entry,
                    revision,
                    form: saved,
                    doc,
                }
            }
            MemoryDocState::Editing {
                target: MemoryEditTarget::New { previous_path },
                ..
            } => {
                restore_path = previous_path;
                MemoryDocState::Empty
            }
            other => other,
        };
        self.memory_workspace.conflict_notice = None;
        self.memory_workspace.doc = next_doc;
        clear_memory_inputs(&self.settings_inputs, window, cx);
        self.memory_workspace
            .recompute_edit_metrics(&self.settings_inputs, cx);
        if matches!(self.memory_workspace.doc, MemoryDocState::Empty)
            && self.settings.memory.enabled
        {
            if let Some(prev) = restore_path.filter(|p| self.memories.iter().any(|e| &e.path == p))
            {
                self.fetch_memory_file(prev, true, cx);
            } else {
                self.auto_select_first_memory(cx);
            }
        }
        cx.notify();
    }

    fn cancel_memory_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || !self.memory_workspace.is_editing() {
            return;
        }
        if self.confirm_discard(|this, window, cx| this.discard_memory_edit(window, cx), cx) {
            return;
        }
        self.discard_memory_edit(window, cx);
    }

    fn toggle_memory_edit_preview(
        &mut self,
        previewing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.memory_workspace.is_editing() {
            return;
        }
        let body = if previewing {
            Some(self.settings_inputs.memory_editor.read(cx).value().to_string())
        } else {
            None
        };
        if let MemoryDocState::Editing {
            previewing: current,
            preview_doc,
            ..
        } = &mut self.memory_workspace.doc
        {
            if let Some(body) = body {
                *preview_doc = IncrementalMarkdownDoc::from_complete(&body);
            }
            *current = previewing;
            if !previewing {
                let focus = self.settings_inputs.memory_editor.focus_handle(cx);
                window.on_next_frame(move |window, cx| focus.focus(window, cx));
            }
            cx.notify();
        }
    }

    fn save_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving || !self.memory_workspace.is_editing() {
            return;
        }
        let form = memory_form_from_inputs(
            &self.settings_inputs,
            &self.memory_workspace.category_draft,
            cx,
        );
        if let Err(err) = validate_memory_form(&form) {
            self.set_banner(err.message, true, cx);
            let focus = match err.field {
                MemoryFormField::Name => Some(self.settings_inputs.memory_name.focus_handle(cx)),
                MemoryFormField::Summary => {
                    Some(self.settings_inputs.memory_summary.focus_handle(cx))
                }
                MemoryFormField::Scope => Some(self.settings_inputs.memory_scope.focus_handle(cx)),
                MemoryFormField::Body => Some(self.settings_inputs.memory_editor.focus_handle(cx)),
                MemoryFormField::Category => None,
            };
            if let Some(handle) = focus {
                // Switch back to write tab if user triggered save from preview.
                if let MemoryDocState::Editing { previewing, .. } = &mut self.memory_workspace.doc {
                    *previewing = false;
                }
                window.on_next_frame(move |window, cx| handle.focus(window, cx));
            }
            return;
        }
        let (creating, path, revision) = match &self.memory_workspace.doc {
            MemoryDocState::Editing {
                target: MemoryEditTarget::New { .. },
                ..
            } => (
                true,
                memory_path_for_name(
                    &form.name,
                    self.memories.iter().map(|entry| entry.path.as_str()),
                ),
                String::new(),
            ),
            MemoryDocState::Editing {
                target:
                    MemoryEditTarget::Existing {
                        entry, revision, ..
                    },
                ..
            } => (false, entry.path.clone(), revision.clone()),
            _ => return,
        };
        let content = build_memory_content(&form);
        self.memory_workspace.saving = true;
        self.memory_workspace.conflict_notice = None;
        cx.notify();

        let api = self.api.clone();
        let saved_form = form.clone();
        let task = self.rt.spawn(async move {
            api.write_memory_file(&path, &content, &revision).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.memory_workspace.saving = false;
                match res {
                    Ok(Ok(updated)) => {
                        let new_revision = updated.revision.clone();
                        let entry_for_view = updated.clone();
                        if let Some(existing) = this
                            .memories
                            .iter_mut()
                            .find(|entry| entry.path == updated.path)
                        {
                            *existing = updated;
                        } else {
                            this.memories.insert(0, updated);
                        }
                        this.memories_version = this.memories_version.wrapping_add(1);
                        let doc = IncrementalMarkdownDoc::from_complete(&saved_form.body);
                        this.memory_workspace.category_draft = saved_form.category.clone();
                        this.memory_workspace.conflict_notice = None;
                        this.memory_workspace.doc = MemoryDocState::Viewing {
                            entry: entry_for_view,
                            revision: new_revision,
                            form: saved_form,
                            doc,
                        };
                        this.memory_workspace
                            .preview_scroll
                            .set_offset(gpui::point(px(0.), px(0.)));
                        clear_memory_inputs(&this.settings_inputs, window, cx);
                        this.memory_workspace
                            .recompute_edit_metrics(&this.settings_inputs, cx);
                        this.refresh_memories(cx);
                        this.set_banner(
                            if creating {
                                "记忆已添加"
                            } else {
                                "记忆已保存"
                            },
                            false,
                            cx,
                        );
                    }
                    Ok(Err(err)) => {
                        let msg = err.to_string();
                        this.refresh_memories(cx);
                        if msg.contains("revision") || msg.contains("409") || msg.contains("conflict")
                        {
                            this.memory_workspace.conflict_notice = Some(
                                "这条记忆已被其他端或后台提炼更新，点击右侧可加载最新版本。"
                                    .into(),
                            );
                        }
                        this.set_banner(format!("保存记忆失败：{msg}"), true, cx);
                    }
                    Err(err) => this.set_banner(format!("保存记忆失败：{err}"), true, cx),
                }
            });
        })
        .detach();
    }

    fn reload_memory_after_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving {
            return;
        }
        let Some(path) = self.memory_workspace.active_path().map(str::to_string) else {
            return;
        };
        clear_memory_inputs(&self.settings_inputs, window, cx);
        self.fetch_memory_file(path, true, cx);
    }

    fn delete_current_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memory_workspace.saving {
            return;
        }
        let target = match &self.memory_workspace.doc {
            MemoryDocState::Viewing {
                entry, revision, ..
            } => Some((entry.path.clone(), revision.clone())),
            MemoryDocState::Editing {
                target:
                    MemoryEditTarget::Existing {
                        entry, revision, ..
                    },
                ..
            } => Some((entry.path.clone(), revision.clone())),
            _ => None,
        };
        if let Some((path, revision)) = target {
            self.confirm_delete(DeleteTarget::Memory { path, revision }, window, cx);
        }
    }

    fn render_settings_workspace(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let all_tabs = SettingsTab::preference_tabs();
        let tab_count = all_tabs.len();
        let standalone_workspace = self.settings_tab.is_standalone_workspace();
        let is_dark = self.is_dark;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let active_bg = cx.theme().popover;
        let primary_fg = cx.theme().foreground;
        let fg = cx.theme().muted_foreground;
        let hover_bg = cx.theme().secondary;
        let transparent_bg = cx.theme().transparent;
        let ring_color = cx.theme().ring;

        let mut tab_nav = h_flex()
            .id("settings-tab-list")
            .accessibility_id("tuka.settings.tabs")
            .role(Role::TabList)
            .aria_orientation(Orientation::Horizontal)
            .aria_label("设置分类")
            .flex_1()
            .min_w_0()
            .gap_1()
            .flex_wrap();
        for (idx, tab) in all_tabs.iter().enumerate() {
            let t = *tab;
            let active = self.settings_tab == t;
            let mut tab_el = h_flex()
                .id(named_id(SharedString::from(format!("stab:{t:?}"))))
                .accessibility_id(format!("tuka.settings.tab.{}", t.key()))
                .role(Role::Tab)
                .aria_label(t.label())
                .aria_selected(active)
                .aria_position_in_set(idx + 1)
                .aria_size_of_set(tab_count)
                .track_focus(&self.settings_tab_focus[idx])
                .tab_stop(true)
                .cursor_pointer()
                .items_center()
                .gap_1p5()
                .px_3()
                .py_1p5()
                .rounded(px(8.))
                .border_1()
                .border_color(if active { card_border } else { transparent_bg })
                .focus_visible(move |s| s.border_color(ring_color))
                .text_size(typography::SETTINGS_TAB)
                .font_weight(if active {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::MEDIUM
                })
                .bg(if active { active_bg } else { transparent_bg })
                .text_color(if active { primary_fg } else { fg })
                .hover(move |s| {
                    if active {
                        s.bg(active_bg)
                    } else {
                        s.bg(hover_bg)
                    }
                })
                .child(Icon::new(t.icon()).xsmall())
                .child(t.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_settings_tab(t, cx);
                }))
                .on_key_down(cx.listener(move |this, event, window, cx| {
                    if is_activation_key(event) {
                        cx.stop_propagation();
                        this.open_settings_tab(t, cx);
                    } else if !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "left" | "right")
                    {
                        cx.stop_propagation();
                        let next_idx = if event.keystroke.key.as_str() == "right" {
                            (idx + 1) % tab_count
                        } else {
                            (idx + tab_count - 1) % tab_count
                        };
                        this.open_settings_tab(all_tabs[next_idx], cx);
                        if this.settings_tab == all_tabs[next_idx] {
                            this.settings_tab_focus[next_idx].focus(window, cx);
                        }
                    }
                }));
            if active {
                tab_el = tab_el.shadow_xs();
            }
            tab_nav = tab_nav.child(tab_el);
        }

        let body = match self.settings_tab {
            SettingsTab::Models | SettingsTab::Feishu
                if self.settings_saving && !self.settings_saving_inline =>
            {
                h_flex()
                    .gap_2()
                    .child(Spinner::new().small())
                    .child("正在保存设置…")
                    .into_any_element()
            }
            SettingsTab::Models => render_models_panel(
                &self.settings,
                &self.settings_inputs,
                self.default_model_draft
                    .as_ref()
                    .unwrap_or(&self.default_model),
                self.default_model_draft.is_some()
                    || match self.default_model.as_str() {
                        "openai" => self.openai_oauth_mode_draft.is_some(),
                        "gemini" => self.gemini_mode_draft.is_some(),
                        _ => false,
                    },
                &self.chat_models.defaults,
                self.gemini_mode_draft
                    .unwrap_or_else(|| self.default_use_google_ai_studio()),
                self.openai_oauth_mode_draft
                    .unwrap_or_else(|| self.default_use_openai_oauth()),
                self.openai_oauth_busy,
                self.openai_oauth_authorize_url.as_deref(),
                self.settings.context.idle_compaction_enabled,
                &self.keys_to_clear,
                cx,
                |this, provider, cx| this.fetch_provider_models(provider, false, cx),
                |this, provider, level, cx| {
                    this.settings_inputs
                        .select_level(provider, level, &this.settings, cx);
                    cx.notify();
                },
                |this, dm, window, cx| this.save_default_model_fast(dm, window, cx),
                |this, use_google_ai_studio, _, cx| {
                    if !this.settings_saving {
                        let default_mode = this.default_use_google_ai_studio();
                        this.gemini_mode_draft =
                            (use_google_ai_studio != default_mode).then_some(use_google_ai_studio);
                        this.prefill_provider_models(cx);
                        cx.notify();
                    }
                },
                |this, use_openai_oauth, _, cx| {
                    if !this.settings_saving {
                        let default_mode = this.default_use_openai_oauth();
                        this.openai_oauth_mode_draft =
                            (use_openai_oauth != default_mode).then_some(use_openai_oauth);
                        this.prefill_provider_models(cx);
                        cx.notify();
                    }
                },
                |this, add_account, account_id, window, cx| {
                    this.start_openai_oauth(add_account, account_id, window, cx);
                },
                |this, account_id, window, cx| {
                    this.switch_openai_oauth_account(account_id, window, cx);
                },
                |this, window, cx| {
                    this.cancel_openai_oauth(window, cx);
                },
                |this, account_id, window, cx| {
                    this.logout_openai_oauth(account_id, window, cx);
                },
                |this, enabled, window, cx| {
                    this.save_idle_compaction_settings(Some(enabled), window, cx);
                },
                |this, window, cx| {
                    this.save_idle_compaction_settings(None, window, cx);
                },
                |this, provider, window, cx| {
                    if !this.keys_to_clear.remove(provider) {
                        this.keys_to_clear.insert(provider.to_owned());
                        if let Some(input) = this.settings_inputs.provider_key_input(provider) {
                            input.update(cx, |state, cx| state.set_value("", window, cx));
                        }
                    }
                    cx.notify();
                },
                |this, window, cx| {
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let path = rt
                            .spawn_blocking(|| {
                                rfd::FileDialog::new()
                                    .add_filter("JSON", &["json"])
                                    .set_title("选择 Gemini 服务账号凭证")
                                    .pick_file()
                            })
                            .await
                            .ok()
                            .flatten();
                        if let Some(path) = path {
                            let _ = this.update_in(cx, |this, window, cx| {
                                this.settings_inputs
                                    .gemini_credentials_file
                                    .update(cx, |s, cx| {
                                        s.set_value(path.to_string_lossy().into_owned(), window, cx)
                                    });
                            });
                        }
                    })
                    .detach();
                },
            ),
            SettingsTab::Browser => {
                let data_dir = self.api.endpoint().data_dir;
                render_browser_panel(
                    &data_dir,
                    self.browser_bridge_connected,
                    self.browser_bridge_status_unavailable,
                    self.browser_guide_expanded,
                    cx,
                    |this, dir, _, _| this.open_in_finder(dir),
                    |this, text, label, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        this.set_banner(label, false, cx);
                    },
                    |this, _, cx| {
                        this.browser_guide_expanded = !this.browser_guide_expanded;
                        cx.notify();
                    },
                )
            }
            SettingsTab::RemoteAccess => render_remote_panel(
                &self.settings,
                &self.remote_status,
                &self.settings_inputs,
                self.remote_enabled_draft,
                self.remote_revealed.as_ref(),
                self.remote_qr_image.clone(),
                self.settings_saving,
                cx,
                |this, checked, _, cx| {
                    this.remote_enabled_draft = checked;
                    cx.notify();
                },
                |this, window, cx| this.save_remote_settings(window, cx),
                |this, window, cx| this.fetch_remote_pairing(false, window, cx),
                |this, _, cx| {
                    this.remote_revealed = None;
                    this.remote_qr_image = None;
                    cx.notify();
                },
                |this, window, cx| this.fetch_remote_pairing(true, window, cx),
                |this, text, label, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    this.set_banner(label, false, cx);
                },
            ),
            SettingsTab::Feishu => render_feishu_panel(
                &self.settings,
                &self.feishu_status,
                &self.feishu_bind,
                &self.settings_inputs,
                self.allow_unbound_dm_draft,
                cx,
                |this, checked, _, cx| {
                    this.allow_unbound_dm_draft = checked;
                    cx.notify();
                },
                |this, window, cx| this.save_feishu_settings(window, cx),
                |this, code, window, cx| {
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let res = rt
                            .spawn(async move { api.confirm_feishu_bind(&code).await })
                            .await;
                        match res {
                            Ok(Ok(())) => {
                                let _ = this.update_in(cx, |this, window, cx| {
                                    this.settings_inputs
                                        .feishu_pairing_code
                                        .update(cx, |s, cx| s.set_value("", window, cx));
                                    this.refresh_settings_and_feishu(window, cx);
                                    this.set_banner("飞书账号配对成功！", false, cx);
                                });
                            }
                            Ok(Err(err)) => {
                                let _ = this.update(cx, |this, cx| {
                                    this.set_banner(format!("配对失败：{err}"), true, cx)
                                });
                            }
                            Err(_) => {}
                        }
                    })
                    .detach();
                },
                |_, window, cx| {
                    let entity = cx.entity().downgrade();
                    window.open_alert_dialog(cx, move |alert, _, _| {
                        let entity = entity.clone();
                        alert
                            .title("解除飞书绑定？")
                            .description("当前账号会失去已绑定用户权限，可通过配对重新绑定。")
                            .confirm()
                            .ok_text("解除绑定")
                            .ok_variant(ButtonVariant::Danger)
                            .cancel_text("取消")
                            .on_ok(move |_, window, cx| {
                                let _ = entity.update(cx, |this, cx| {
                                    let api = this.api.clone();
                                    let rt = this.rt.clone();
                                    cx.spawn_in(window, async move |this, cx| {
                                        let result = rt
                                            .spawn(async move { api.unbind_feishu().await })
                                            .await;
                                        let _ =
                                            this.update_in(cx, |this, window, cx| match result {
                                                Ok(Ok(())) => {
                                                    this.refresh_settings_and_feishu(window, cx);
                                                    this.set_banner("已解除飞书绑定", false, cx);
                                                }
                                                Ok(Err(err)) => this.set_banner(
                                                    format!("解除绑定失败：{err}"),
                                                    true,
                                                    cx,
                                                ),
                                                Err(err) => this.set_banner(
                                                    format!("解除绑定失败：{err}"),
                                                    true,
                                                    cx,
                                                ),
                                            });
                                    })
                                    .detach();
                                });
                                true
                            })
                    });
                },
            ),
            SettingsTab::Schedules => render_schedules_panel(
                &self.schedules,
                &self.settings_inputs,
                &self.schedule_draft_kind,
                self.schedule_weekday,
                self.schedule_validation.as_deref(),
                cx,
                |this, kind, _, cx| {
                    this.schedule_draft_kind = kind;
                    cx.notify();
                },
                |this, day, _, cx| {
                    this.schedule_weekday = day;
                    cx.notify();
                },
                |this, window, cx| {
                    let kind = this.schedule_draft_kind.clone();
                    let weekday = (kind == "weekly").then_some(this.schedule_weekday);
                    let draft = ScheduleDraft {
                        name: this.settings_inputs.sched_name.read(cx).value().to_string(),
                        prompt: this
                            .settings_inputs
                            .sched_prompt
                            .read(cx)
                            .value()
                            .to_string(),
                        schedule_kind: kind,
                        time_of_day: this.settings_inputs.sched_time.read(cx).value().to_string(),
                        weekday,
                        timezone: "Asia/Shanghai".into(),
                        enabled: true,
                    };
                    let valid_time = draft.time_of_day.split_once(':').is_some_and(|(h, m)| {
                        h.len() == 2
                            && m.len() == 2
                            && h.parse::<u8>().is_ok_and(|h| h < 24)
                            && m.parse::<u8>().is_ok_and(|m| m < 60)
                    });
                    if draft.name.trim().is_empty() || draft.prompt.trim().is_empty() || !valid_time
                    {
                        this.schedule_validation =
                            Some("请填写任务名称、指令及有效时间（如 09:00）。".into());
                        cx.notify();
                        return;
                    }
                    this.schedule_validation = None;
                    cx.notify();
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let res = rt
                            .spawn(async move { api.create_schedule(&draft).await })
                            .await;
                        match res {
                            Ok(Ok(_)) => {
                                let _ = this.update_in(cx, |this, window, cx| {
                                    this.reset_schedule_form(window, cx);
                                    this.refresh_management_tabs(cx);
                                    this.set_banner("定时任务已创建", false, cx);
                                });
                            }
                            Ok(Err(err)) => {
                                let _ = this.update(cx, |this, cx| {
                                    this.set_banner(format!("创建失败：{err}"), true, cx)
                                });
                            }
                            Err(_) => {}
                        }
                    })
                    .detach();
                },
                |this, id, _, cx| {
                    let api = this.api.clone();
                    let rt = this.rt.clone();
                    cx.spawn(async move |this, cx| {
                        let res = rt
                            .spawn(async move { api.run_schedule_now(id).await })
                            .await;
                        let _ = this.update(cx, |this, cx| match res {
                            Ok(Ok(_)) => {
                                this.refresh_management_tabs(cx);
                                this.set_banner("已触发定时任务后台执行", false, cx);
                            }
                            Ok(Err(err)) => this.set_banner(format!("执行失败：{err}"), true, cx),
                            Err(_) => {}
                        });
                    })
                    .detach();
                },
                |this, sid, _, cx| this.load_session(sid, cx),
                |this, id, window, cx| this.confirm_delete(DeleteTarget::Schedule(id), window, cx),
            ),
            SettingsTab::Memory => {
                let memory_dir = self.memory_storage_dir();
                let idle_dirty = self.is_memory_idle_dirty(cx);
                let search_query = self
                    .settings_inputs
                    .memory_search
                    .read(cx)
                    .value()
                    .trim()
                    .to_string();
                self.memory_workspace.ensure_list_cache(
                    &self.memories,
                    self.memories_version,
                    &search_query,
                );
                let visible_entries: Vec<&MemoryEntryView> = self
                    .memory_workspace
                    .visible_indices
                    .iter()
                    .filter_map(|&idx| self.memories.get(idx))
                    .collect();
                let source_session_titles = self.resolve_memory_source_titles();
                let preview_entity = cx.entity().clone();
                let prewarm_entity = cx.entity().clone();
                let on_preview_image = OnPreviewImage::new(
                    move |_key, fallback, cx| {
                        preview_entity.update(cx, |this, cx| {
                            this.open_image_viewer(
                                vec![fallback],
                                0,
                                ImageGallerySource::Session,
                                cx,
                            );
                        });
                    },
                    move |source, cx| {
                        prewarm_entity.update(cx, |this, cx| {
                            this.prewarm_preview_image(source, ImageGallerySource::Session, cx);
                        });
                    },
                );
                render_memory_panel(
                    MemoryPanelProps {
                        enabled: self.settings.memory.enabled,
                        idle_dirty,
                        settings_saving: self.settings_saving,
                        entries: &self.memories,
                        visible_entries: &visible_entries,
                        search_query: &search_query,
                        source_session_titles: &source_session_titles,
                        workspace: &self.memory_workspace,
                        inputs: &self.settings_inputs,
                        api: &self.api,
                        workspace_root: &self.settings.workspace_dir,
                        memory_dir: memory_dir.as_deref(),
                        open_dir_label: open_in_file_manager_label(),
                        image_cache: self.session_image_cache.clone(),
                        on_preview_image: Some(on_preview_image),
                        format_relative_time,
                    },
                    MemoryPanelCallbacks {
                        on_toggle_enabled: Rc::new(|this: &mut Self, enabled, window, cx| {
                            this.apply_settings_update(
                                json!({ "memory": { "enabled": enabled } }),
                                window,
                                cx,
                            );
                        }),
                        on_save_idle: Rc::new(|this: &mut Self, window, cx| {
                            this.save_memory_idle_seconds(window, cx);
                        }),
                        on_refresh: Rc::new(|this: &mut Self, _, cx| {
                            this.refresh_memories(cx);
                        }),
                        on_open_memory_dir: Rc::new(|this: &mut Self, dir, _, _| {
                            this.open_in_finder(dir);
                        }),
                        on_select_entry: Rc::new(|this: &mut Self, path, window, cx| {
                            this.select_memory(path, window, cx);
                        }),
                        on_step_selection: Rc::new(|this: &mut Self, delta, window, cx| {
                            this.step_memory_selection(delta, window, cx);
                        }),
                        on_retry_load: Rc::new(|this: &mut Self, path, _, cx| {
                            this.fetch_memory_file(path, true, cx);
                        }),
                        on_filter_category: Rc::new(|this: &mut Self, category, _, cx| {
                            this.memory_workspace.category_filter = category;
                            this.memory_workspace
                                .list_scroll
                                .set_offset(gpui::point(px(0.), px(0.)));
                            this.sync_active_memory_with_visible(cx);
                            cx.notify();
                        }),
                        on_reset_filters: Rc::new(|this: &mut Self, window, cx| {
                            this.reset_memory_filters(window, cx);
                        }),
                        on_create: Rc::new(|this: &mut Self, window, cx| {
                            this.start_create_memory(window, cx);
                        }),
                        on_start_edit: Rc::new(|this: &mut Self, window, cx| {
                            this.start_edit_memory(window, cx);
                        }),
                        on_cancel_edit: Rc::new(|this: &mut Self, window, cx| {
                            this.cancel_memory_edit(window, cx);
                        }),
                        on_toggle_edit_preview: Rc::new(|this: &mut Self, previewing, window, cx| {
                            this.toggle_memory_edit_preview(previewing, window, cx);
                        }),
                        on_set_category: Rc::new(|this: &mut Self, category, window, cx| {
                            let scope_val = this
                                .settings_inputs
                                .memory_scope
                                .read(cx)
                                .value()
                                .trim()
                                .to_string();
                            if category == "project" && scope_val == "global" {
                                this.settings_inputs.memory_scope.update(cx, |input, cx| {
                                    input.set_value(String::new(), window, cx);
                                });
                            } else if category != "project" && scope_val.is_empty() {
                                this.settings_inputs.memory_scope.update(cx, |input, cx| {
                                    input.set_value("global".to_string(), window, cx);
                                });
                            }
                            this.memory_workspace.category_draft = category;
                            this.memory_workspace
                                .recompute_edit_metrics(&this.settings_inputs, cx);
                            cx.notify();
                        }),
                        on_save: Rc::new(|this: &mut Self, window, cx| {
                            this.save_memory(window, cx);
                        }),
                        on_reload_conflict: Rc::new(|this: &mut Self, window, cx| {
                            this.reload_memory_after_conflict(window, cx);
                        }),
                        on_delete: Rc::new(|this: &mut Self, window, cx| {
                            this.delete_current_memory(window, cx);
                        }),
                        on_copy_current_body: Rc::new(|this: &mut Self, _, cx| {
                            this.copy_current_memory_body(cx);
                        }),
                        on_copy_current_path: Rc::new(|this: &mut Self, _, cx| {
                            this.copy_current_memory_path(cx);
                        }),
                        on_open_source_session: Rc::new(|this: &mut Self, sid, _, cx| {
                            this.load_session(sid, cx);
                        }),
                    },
                    cx,
                )
            }
            SettingsTab::Workspace => render_workspace_panel(
                &self.settings,
                &self.autostart_status,
                cx,
                |this, enabled, _, cx| this.toggle_autostart(enabled, cx),
                |this, window, cx| {
                    let rt = this.rt.clone();
                    cx.spawn_in(window, async move |this, cx| {
                        let folder = rt
                            .spawn_blocking(|| {
                                rfd::FileDialog::new()
                                    .set_title("选择 Agent 工作区目录")
                                    .pick_folder()
                            })
                            .await
                            .ok()
                            .flatten();
                        let Some(path) = folder else {
                            return;
                        };
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.apply_settings_update(
                                json!({ "workspaceDir": path.to_string_lossy() }),
                                window,
                                cx,
                            );
                        });
                    })
                    .detach();
                },
                |this, dir, _, _| this.open_in_finder(dir),
            ),
        };

        let body = if self.settings_tab == SettingsTab::Workspace {
            let update_card = render_update_card(
                &self.update_snapshot,
                self.auto_check_updates,
                self.auto_download_updates,
                self.skipped_update_version.as_deref(),
                self.update_quarantine_tip_expanded,
                cx,
                |this, _, cx| this.trigger_manual_update_check(cx),
                |this, release, window, cx| this.request_install_update(release, None, window, cx),
                |this, release, path, window, cx| {
                    this.request_install_update(release, Some(path), window, cx)
                },
                |this, enabled, _, cx| this.set_auto_check_updates(enabled, cx),
                |this, enabled, _, cx| this.set_auto_download_updates(enabled, cx),
                |this, ver, _, cx| this.set_skipped_update_version(ver, cx),
                |this, _, cx| {
                    this.updater.clear_previous_install_error();
                    this.update_snapshot = this.updater.snapshot();
                    cx.notify();
                },
                |this, cmd, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(cmd));
                    this.set_banner(
                        "已复制 macOS 隔离属性修复命令，请在终端中粘贴执行",
                        false,
                        cx,
                    );
                },
                |this, _, cx| {
                    this.update_quarantine_tip_expanded = !this.update_quarantine_tip_expanded;
                    cx.notify();
                },
            );
            v_flex()
                .gap_4()
                .child(update_card)
                .when(self.macos_permissions.supported, |body| {
                    body.child(
                        render_section_card(
                            "workspace.macos-permissions",
                            "macOS 桌面操控权限",
                            "",
                            cx,
                        )
                        .gap_2p5()
                        .child(self.render_macos_permissions("settings", cx)),
                    )
                })
                .child(
                    render_section_card(
                        "settings-appearance",
                        "外观",
                        if cfg!(target_os = "macos") {
                            "主题与界面缩放实时生效并保存在本机。"
                        } else {
                            "主题、文字平滑与界面缩放实时生效并保存在本机。"
                        },
                        cx,
                    )
                    .child(
                        v_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_size(typography::SETTINGS_LABEL)
                                            .font_medium()
                                            .text_color(cx.theme().foreground)
                                            .child("主题"),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child({
                                                let btn = Button::new("settings-light")
                                                    .small()
                                                    .label("浅色")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.set_theme(false, window, cx)
                                                    }));
                                                if !self.is_dark {
                                                    btn.primary()
                                                } else {
                                                    btn.secondary()
                                                }
                                            })
                                            .child({
                                                let btn = Button::new("settings-dark")
                                                    .small()
                                                    .label("深色")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.set_theme(true, window, cx)
                                                    }));
                                                if self.is_dark {
                                                    btn.primary()
                                                } else {
                                                    btn.secondary()
                                                }
                                            }),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_size(typography::SETTINGS_LABEL)
                                            .font_medium()
                                            .text_color(cx.theme().foreground)
                                            .child("界面缩放"),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .flex_wrap()
                                            .children(UI_SCALE_PRESETS.iter().copied().map(|pct| {
                                                let btn = Button::new((
                                                    "settings-ui-scale",
                                                    pct as usize,
                                                ))
                                                .small()
                                                .label(format!("{pct}%"))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.set_ui_scale(pct, window, cx)
                                                    },
                                                ));
                                                if self.ui_scale_pct == pct {
                                                    btn.primary()
                                                } else {
                                                    btn.secondary()
                                                }
                                            })),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("等比调整全局字号、行高与间距。"),
                                    ),
                            )
                            .when(!cfg!(target_os = "macos"), |col| {
                                col.child(
                                    v_flex()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_size(typography::SETTINGS_LABEL)
                                                .font_medium()
                                                .text_color(cx.theme().foreground)
                                                .child("文字平滑"),
                                        )
                                        .child(
                                            h_flex().gap_2().flex_wrap().children(
                                                UiTextSmoothing::ALL.iter().copied().map(
                                                    |smoothing| {
                                                        let btn = Button::new(SharedString::from(
                                                            format!(
                                                                "settings-ui-smoothing-{}",
                                                                smoothing.key()
                                                            ),
                                                        ))
                                                        .small()
                                                        .label(smoothing.label())
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.set_ui_text_smoothing(
                                                                    smoothing, window, cx,
                                                                )
                                                            },
                                                        ));
                                                        if self.ui_text_smoothing == smoothing {
                                                            btn.primary()
                                                        } else {
                                                            btn.secondary()
                                                        }
                                                    },
                                                ),
                                            ),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("4K 200% 等高分屏可尝试「灰度平滑」（接近 macOS 观感）；低分屏建议保持「ClearType」。"),
                                        ),
                                )
                            }),
                    ),
                )
                .child(body)
                .into_any_element()
        } else {
            body
        };

        let header_bg = cx.theme().background;
        let canvas_bg = crate::ui::theme::warm_canvas_bg(self.is_dark);
        let border = cx.theme().border;
        let tab_label = self.settings_tab.label();
        let tab_key = self.settings_tab.key();
        let is_memory_tab = self.settings_tab == SettingsTab::Memory;
        let show_models_sticky_bar = self.settings_tab == SettingsTab::Models;
        let saving_models = self.settings_saving;
        let panel_host = if is_memory_tab {
            v_flex()
                .id("settings-scroll")
                .accessibility_id(format!("tuka.settings.panel.{tab_key}"))
                .role(Role::TabPanel)
                .aria_label(tab_label)
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .child(body)
                .into_any_element()
        } else {
            div()
                .id("settings-scroll")
                .accessibility_id(format!("tuka.settings.panel.{tab_key}"))
                .role(Role::TabPanel)
                .aria_label(tab_label)
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(820.))
                        .mx_auto()
                        .px_6()
                        .py_6()
                        .gap_4()
                        .child(
                            a11y_heading("settings-page-title", 1, tab_label)
                                .accessibility_id("tuka.settings.title")
                                .text_size(typography::PAGE_TITLE)
                                .font_semibold(),
                        )
                        .child(body),
                )
                .into_any_element()
        };
        let mut settings_root = v_flex()
            .id("settings-workspace")
            .accessibility_id("tuka.settings.main")
            .role(Role::Main)
            .aria_label(if standalone_workspace { tab_label } else { "设置" })
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(canvas_bg);
        if !standalone_workspace {
            settings_root = settings_root.child(
                h_flex()
                    .h(px(46.))
                    .flex_shrink_0()
                    .justify_between()
                    .items_center()
                    .px_5()
                    .bg(header_bg)
                    .border_b_1()
                    .border_color(border.opacity(0.75))
                    .child(tab_nav)
                    .when(self.is_dirty(cx), |header| {
                        header.child(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .text_xs()
                                .text_color(cx.theme().warning)
                                .child("有未保存修改"),
                        )
                    })
                    .child(
                        Button::new("back-to-chat-btn")
                            .accessibility_id("tuka.settings.back-to-chat")
                            .accessibility_label("返回对话")
                            .tooltip("返回对话 (Esc)")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::ArrowLeft).small())
                            .label("返回对话")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.return_to_chat(window, cx)),
                            ),
                    ),
            );
        }
        settings_root = settings_root.child(panel_host);

        if show_models_sticky_bar {
            settings_root = settings_root.child(
                h_flex()
                    .id("settings-models-sticky-footer")
                    .w_full()
                    .flex_shrink_0()
                    .bg(header_bg)
                    .border_t_1()
                    .border_color(border.opacity(0.75))
                    .px_6()
                    .py_3()
                    .child(
                        h_flex()
                            .w_full()
                            .max_w(px(820.))
                            .mx_auto()
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .child(
                                a11y_label(
                                    "models-save-hint",
                                    "保存后自动重载模型配置，密钥仅保存在本机",
                                )
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                Button::new("save-models-btn")
                                    .accessibility_id("tuka.settings.models.save")
                                    .accessibility_label("保存模型配置并生效")
                                    .primary()
                                    .disabled(saving_models)
                                    .label(if saving_models {
                                        "保存中…"
                                    } else {
                                        "保存并生效"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_models_settings(window, cx);
                                    })),
                            ),
                    ),
            );
        }

        settings_root
    }
}

struct CopyFeedback {
    target: gpui::WeakEntity<TukaApp>,
    copied_key: Option<String>,
}

impl gpui::Global for CopyFeedback {}

fn parse_idle_compaction_parameters(
    minutes: &str,
    min_tokens: &str,
) -> Result<(i32, i32), &'static str> {
    let minutes = match minutes.trim().parse::<i32>() {
        Ok(value) if (1..=1440).contains(&value) => value,
        _ => return Err("空闲时长须为 1–1440 之间的整数（分钟）"),
    };
    let min_tokens = match min_tokens.trim().parse::<i32>() {
        Ok(value) if (5_000..=500_000).contains(&value) => value,
        _ => return Err("最小上下文阈值须为 5000–500000 之间的整数（Token）"),
    };
    Ok((minutes, min_tokens))
}

const CHATGPT_USAGE_OVERVIEW_URL: &str = "https://chatgpt.com/settings/usage?tab=overview";

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionChatGptAccountBadge {
    name: String,
    email: String,
    plan_label: String,
    needs_reauth: bool,
}

impl SessionChatGptAccountBadge {
    fn display_parts(&self) -> (String, Option<String>) {
        let name = self.name.trim();
        let email = self.email.trim();
        if !name.is_empty() && !email.is_empty() && !name.eq_ignore_ascii_case(email) {
            (name.to_string(), Some(email.to_string()))
        } else if !email.is_empty() {
            (email.to_string(), None)
        } else if !name.is_empty() {
            (name.to_string(), None)
        } else {
            ("ChatGPT 账号".to_string(), None)
        }
    }

    fn identity_label(&self) -> String {
        match self.display_parts() {
            (primary, Some(secondary)) => format!("{primary} · {secondary}"),
            (primary, None) => primary,
        }
    }

    fn tooltip_text(&self) -> String {
        let mut text = format!("ChatGPT 账号：{}", self.identity_label());
        if !self.plan_label.is_empty() {
            text.push_str(&format!(" · {}", self.plan_label));
        }
        if self.needs_reauth {
            text.push_str(" · 授权已失效");
        }
        text.push_str(" · 点击在浏览器中查看用量详情");
        text
    }
}

fn resolve_session_chatgpt_account_badge(
    in_session: bool,
    session_model: &str,
    settings: &PublicSettings,
) -> Option<SessionChatGptAccountBadge> {
    if !in_session || ModelProvider::parse(session_model) != Some(ModelProvider::OpenAI) {
        return None;
    }
    if !settings
        .openai
        .auth_mode
        .trim()
        .eq_ignore_ascii_case("chatgpt_oauth")
    {
        return None;
    }
    let oauth = settings.open_ai_oauth.as_ref()?;
    let active_acct = oauth
        .accounts
        .iter()
        .find(|acct| acct.active)
        .or_else(|| {
            let active_id = oauth.active_account_id.trim();
            (!active_id.is_empty())
                .then(|| oauth.accounts.iter().find(|acct| acct.id == active_id))
                .flatten()
        })
        .or_else(|| oauth.connected.then(|| oauth.accounts.first()).flatten());

    if !oauth.connected && active_acct.is_none() {
        return None;
    }

    let name = active_acct
        .map(|acct| acct.name.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| oauth.name.trim())
        .to_string();
    let email = active_acct
        .map(|acct| acct.email.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| oauth.email.trim())
        .to_string();
    let plan_raw = active_acct
        .map(|acct| acct.plan_type.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| oauth.plan_type.trim());
    let plan_label = crate::ui::settings_view::format_openai_plan_label(plan_raw);
    let needs_reauth = active_acct
        .map(|acct| acct.needs_reauth)
        .unwrap_or(oauth.needs_reauth);

    Some(SessionChatGptAccountBadge {
        name,
        email,
        plan_label,
        needs_reauth,
    })
}

fn render_session_chatgpt_account_pill(
    badge: &SessionChatGptAccountBadge,
    is_dark: bool,
    cx: &App,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let hover_border = crate::ui::theme::focused_card_border(is_dark);
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let (primary, secondary) = badge.display_parts();
    let tooltip_text = badge.tooltip_text();
    let aria_label = format!(
        "ChatGPT 账号：{}，点击在浏览器中打开用量详情",
        badge.identity_label()
    );

    let mut pill = h_flex()
        .id("session-chatgpt-account")
        .accessibility_id("tuka.chat.chatgpt-account")
        .role(Role::Link)
        .aria_label(aria_label)
        .focusable()
        .tab_stop(true)
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .h(px(26.))
        .px_2()
        .gap_1p5()
        .flex_shrink_0()
        .items_center()
        .rounded_full()
        .bg(theme.popover.opacity(0.65))
        .border_1()
        .border_color(card_border.opacity(0.8))
        .focus_visible(move |s| s.border_color(ring))
        .hover(move |s| s.bg(theme.popover).border_color(hover_border))
        .cursor_pointer()
        .on_click(|_, _, cx| {
            cx.open_url(CHATGPT_USAGE_OVERVIEW_URL);
        })
        .on_key_down(|event: &gpui::KeyDownEvent, _, cx| {
            if is_activation_key(event) {
                cx.stop_propagation();
                cx.open_url(CHATGPT_USAGE_OVERVIEW_URL);
            }
        })
        .child(model_logo_icon("openai", cx).size(px(12.)).flex_shrink_0());

    if badge.needs_reauth {
        pill = pill.child(
            div()
                .size(px(6.))
                .flex_shrink_0()
                .rounded_full()
                .bg(theme.warning),
        );
    }

    if let Some(email) = secondary {
        pill = pill
            .child(
                div()
                    .max_w(px(120.))
                    .truncate()
                    .text_size(typography::META)
                    .font_medium()
                    .text_color(theme.foreground.opacity(0.88))
                    .child(primary),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(typography::META)
                    .text_color(quiet.opacity(0.65))
                    .child("·"),
            )
            .child(
                div()
                    .max_w(px(180.))
                    .truncate()
                    .text_size(typography::META)
                    .text_color(quiet)
                    .child(email),
            );
    } else {
        pill = pill.child(
            div()
                .max_w(px(220.))
                .truncate()
                .text_size(typography::META)
                .font_medium()
                .text_color(theme.foreground.opacity(0.88))
                .child(primary),
        );
    }

    pill.child(
        Icon::new(IconName::ExternalLink)
            .size(px(11.))
            .flex_shrink_0()
            .text_color(quiet),
    )
    .into_any_element()
}

fn default_use_openai_oauth(settings: &PublicSettings) -> bool {
    let mode = settings.openai.auth_mode.trim();
    if mode.eq_ignore_ascii_case("chatgpt_oauth") {
        return true;
    }
    if mode.eq_ignore_ascii_case("api_key") {
        return false;
    }
    !settings.openai.has_api_key && settings.openai.base_url.trim().is_empty()
}

fn compact_account_pill_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "ChatGPT".to_string();
    }
    if trimmed.chars().count() <= 20 {
        return trimmed.to_string();
    }
    let candidate = trimmed
        .split_once('@')
        .map(|(local, _)| local)
        .filter(|local| !local.is_empty())
        .unwrap_or(trimmed);
    if candidate.chars().count() <= 18 {
        candidate.to_string()
    } else {
        let prefix: String = candidate.chars().take(17).collect();
        format!("{prefix}…")
    }
}

fn default_use_google_ai_studio(settings: &PublicSettings) -> bool {
    if settings.use_google_ai_studio {
        return true;
    }
    let vertex_configured = settings.gemini.has_api_key
        || !settings.gemini.project.trim().is_empty()
        || !settings.gemini.credentials_file.trim().is_empty()
        || !settings.gemini.base_url.trim().is_empty();
    !vertex_configured
}

fn is_coalesceable_stream_msg(msg: &RunStreamMessage) -> bool {
    matches!(msg, RunStreamMessage::Event(ev) if ev.partial)
}

pub(crate) fn copy_button(
    key: impl Into<SharedString>,
    text: impl Into<SharedString>,
    description: &str,
    label: Option<&str>,
    cx: &App,
) -> Button {
    let text = text.into();
    copy_button_lazy(key, move || text.to_string(), description, label, cx)
}

pub(crate) fn copy_button_lazy(
    key: impl Into<SharedString>,
    build_text: impl Fn() -> String + 'static,
    description: &str,
    label: Option<&str>,
    cx: &App,
) -> Button {
    let key = key.into();
    let feedback = cx.try_global::<CopyFeedback>();
    let copied =
        feedback.is_some_and(|feedback| feedback.copied_key.as_deref() == Some(key.as_ref()));
    let target = feedback.map(|feedback| feedback.target.clone());
    let hint = if copied { "已复制" } else { description };
    let button = Button::new(named_id(key.clone()))
        .ghost()
        .xsmall()
        .icon(
            Icon::new(if copied {
                IconName::CircleCheck
            } else {
                IconName::Copy
            })
            .xsmall(),
        )
        .tooltip(hint.to_owned())
        .accessibility_label(hint.to_owned())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let text = build_text();
            if let Some(target) = &target {
                let _ = target.update(cx, |this, cx| {
                    this.copy_with_feedback(key.to_string(), text, cx)
                });
            } else {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        });
    if let Some(label) = label {
        button.label(if copied {
            "已复制".to_string()
        } else {
            label.to_owned()
        })
    } else {
        button
    }
}

#[derive(Clone)]
struct TimelineScrollbar {
    handle: ScrollHandle,
    used: Rc<std::cell::Cell<bool>>,
}

impl gpui_component::scroll::ScrollbarHandle for TimelineScrollbar {
    fn viewport_bounds(&self) -> gpui::Bounds<gpui::Pixels> {
        self.handle.bounds()
    }
    fn offset(&self) -> gpui::Point<gpui::Pixels> {
        self.handle.offset()
    }
    fn content_size(&self) -> gpui::Size<gpui::Pixels> {
        gpui_component::scroll::ScrollbarHandle::content_size(&self.handle)
    }
    fn set_offset(&self, offset: gpui::Point<gpui::Pixels>) {
        self.used.set(true);
        self.handle.set_offset(offset);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum EscapeAction {
    Overlay,
    Page,
    Selection,
    Inspector,
    Question,
    Stop,
    None,
}

fn escape_action(
    overlay: bool,
    page: bool,
    selection: bool,
    inspector: bool,
    question: bool,
    running: bool,
) -> EscapeAction {
    [
        (overlay, EscapeAction::Overlay),
        (page, EscapeAction::Page),
        (selection, EscapeAction::Selection),
        (inspector, EscapeAction::Inspector),
        (question, EscapeAction::Question),
        (running, EscapeAction::Stop),
    ]
    .into_iter()
    .find_map(|(active, action)| active.then_some(action))
    .unwrap_or(EscapeAction::None)
}

impl Focusable for TukaApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TukaApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        begin_render_frame();
        if self.timeline_scrollbar_used.replace(false) {
            self.follow_output = self.near_timeline_end();
        }
        self.last_viewport_width = window.viewport_size().width.into();
        // Protect narrow/half-screen windows from crushing the central chat pane
        // when both left sidebar and right inspector/subagent drawer are open.
        if self.is_compact_viewport()
            && self.active_page == ActivePage::Chat
            && self.sidebar_visible
            && self.inspector_visible
        {
            self.sidebar_visible = false;
        }
        if let Some(name) = self.pending_project_name.take() {
            self.project_name
                .update(cx, |s, cx| s.set_value(name, window, cx));
        }
        self.sync_image_caches(window, cx);
        self.sync_question_draft(window, cx);
        if self.image_viewer_focus_pending && self.image_viewer.is_some() {
            self.image_viewer_focus_pending = false;
            self.image_viewer_return_focus = window.focused(cx);
            self.image_viewer_focus.focus(window, cx);
        }
        if self.active_page == ActivePage::Chat
            && window.is_window_active()
            && !self.session_loading
            && !self.diff_fullscreen
            && let Some(at) = self.pending_read.take()
        {
            self.update_navigation(
                self.current_vm.session_id.clone(),
                json!({"readThrough":at}),
                cx,
            );
        }
        if self.reset_composer {
            self.reset_composer = false;
            self.pending_attachments.clear();
            self.composer_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        let composer_key = self.current_composer_key();
        if self.composer_session != composer_key {
            self.drafts.insert(
                self.composer_session.clone(),
                (
                    self.composer_input.read(cx).value().to_string(),
                    std::mem::take(&mut self.pending_attachments),
                ),
            );
            self.composer_session = composer_key.clone();
            let (text, attachments) = self
                .drafts
                .remove(&self.composer_session)
                .unwrap_or_default();
            self.pending_attachments = attachments;
            self.composer_input
                .update(cx, |s, cx| s.set_value(text, window, cx));
        }
        if let Some(request) = self
            .chat_models
            .rejected
            .remove(&self.current_vm.session_id)
        {
            self.restore_request(request, window, cx);
        }
        if let Some(insert_text) = self.pending_composer_insert.take() {
            let current = self.composer_input.read(cx).value().to_string();
            let next = if current.trim().is_empty() {
                insert_text
            } else {
                format!("{current}\n{insert_text}")
            };
            self.composer_input
                .update(cx, |s, cx| s.set_value(next, window, cx));
            self.composer_input.focus_handle(cx).focus(window, cx);
        }

        if self.attachment_focus.take().is_some_and(|target| {
            target == composer_key
                && self.active_page == ActivePage::Chat
                && !self.session_loading
                && !self.diff_fullscreen
                && self.image_viewer.is_none()
                && !self
                    .pending_questions
                    .contains_key(&self.current_vm.session_id)
        }) {
            self.composer_input.focus_handle(cx).focus(window, cx);
        }

        let preferences = self.current_preferences(window);
        if self.preferences != preferences {
            self.preferences = preferences;
            self.preferences_save = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                let _ = this.update(cx, |this, _| {
                    if let Err(error) = this.preferences.save(&this.preferences_path) {
                        tracing::warn!(%error, "saving desktop UI preferences failed");
                    }
                });
            }));
        }

        let mut content = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .rounded(px(14.))
            .border_1()
            .border_color(crate::ui::theme::subtle_card_border(self.is_dark))
            .bg(cx.theme().background)
            .shadow_xs();

        if let Some(translocation_banner) = self.render_macos_translocation_banner(cx) {
            content = content.child(translocation_banner);
        }

        if let Some(update_banner) = self.render_update_banner(cx) {
            content = content.child(update_banner);
        }

        if let Some((message, action)) = self.action_banners.first().cloned() {
            let label = match action {
                BannerAction::ApproveFeishu(_) => "去批准",
                BannerAction::Reply(_) => "去回复",
                BannerAction::Unarchive(_) => "撤销",
            };
            content = content.child(
                h_flex()
                    .id("action-banner")
                    .role(Role::Status)
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .bg(cx.theme().info.opacity(0.12))
                    .child(div().flex_1().min_w_0().text_sm().child(message))
                    .child(
                        Button::new("action-banner-open")
                            .secondary()
                            .xsmall()
                            .label(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let next = action.clone();
                                let stays_on_feishu =
                                    matches!(action, BannerAction::ApproveFeishu(_))
                                        && this.active_page == ActivePage::Settings
                                        && this.settings_tab == SettingsTab::Feishu;
                                if matches!(action, BannerAction::Unarchive(_))
                                    || stays_on_feishu
                                    || !this.confirm_discard(
                                        move |this, window, cx| {
                                            this.open_banner_action(next.clone(), window, cx)
                                        },
                                        cx,
                                    )
                                {
                                    this.open_banner_action(action.clone(), window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("action-banner-dismiss")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .tooltip("关闭通知")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.action_banners.is_empty() {
                                    this.action_banners.remove(0);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }

        if let Some(ref msg) = self.banner_message {
            content = content.child(
                h_flex()
                    .id("app-banner")
                    .accessibility_id("tuka.banner")
                    .role(Role::Alert)
                    .aria_label("错误通知")
                    .justify_between()
                    .items_center()
                    .px_4()
                    .py_2()
                    .bg(cx.theme().danger.opacity(0.12))
                    .border_b_1()
                    .border_color(cx.theme().danger)
                    .child(
                        a11y_label("app-banner-message", msg.clone())
                            .accessibility_id("tuka.banner.message")
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().danger),
                    )
                    .child(
                        Button::new("dismiss-banner")
                            .accessibility_id("tuka.banner.dismiss")
                            .accessibility_label("关闭通知")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.banner_message = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        if let Some(toast) = &self.toast {
            content = content.child(
                div()
                    .id("transient-toast")
                    .role(Role::Status)
                    .px_4()
                    .py_1p5()
                    .bg(cx.theme().success.opacity(0.12))
                    .text_xs()
                    .child(toast.clone()),
            );
        }
        content = content.child(match self.active_page {
            ActivePage::Chat => self.render_chat_workspace(window, cx).into_any_element(),
            ActivePage::Settings => self.render_settings_workspace(cx).into_any_element(),
            ActivePage::Projects => self.render_project_editor(cx).into_any_element(),
        });

        if self.active_page == ActivePage::Chat && !self.diff_fullscreen && self.follow_output {
            // ScrollHandle applies this request in prepaint against the new content bounds.
            self.timeline_scroll.scroll_to_bottom();
        }

        let mut main_area = h_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .pr_2()
            .pb_2();
        if self.sidebar_visible {
            main_area = main_area.child(self.render_sidebar(cx));
        } else {
            main_area = main_area.pl_2();
        }
        main_area = main_area.child(content);

        let mut shell = v_flex()
            .id("tuka-app")
            .accessibility_id("tuka.app")
            .role(Role::Group)
            .aria_label("Tuka Coding Agent 工作台")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &NewTask, window, cx| {
                this.new_task_from_sidebar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusTaskSearch, window, cx| {
                if this.search_visible {
                    this.close_search_overlay(window, cx);
                } else {
                    this.open_search_overlay(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.toggle_sidebar_responsive();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleInspector, window, cx| {
                this.toggle_inspector_responsive();
                if !this.inspector_visible {
                    this.restore_focus_after_inspector_hide(window, cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CloseInspector, window, cx| {
                if this.close_inspector() {
                    this.restore_focus_after_inspector_hide(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.open_settings_tab(SettingsTab::Models, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateBack, _, cx| {
                this.navigate_back(cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateForward, _, cx| {
                this.navigate_forward(cx);
            }))
            .on_action(cx.listener(|this, _: &SaveDocument, window, cx| {
                if this.active_page == ActivePage::Settings
                    && this.settings_tab == SettingsTab::Memory
                    && this.memory_workspace.is_editing()
                    && !window.has_active_dialog(cx)
                {
                    this.save_memory(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &CancelRun, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &InputEscape, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if this.active_page == ActivePage::Chat
                    && this.image_viewer.is_none()
                    && !this.diff_fullscreen
                    && !window.has_active_dialog(cx)
                    && !this
                        .pending_questions
                        .contains_key(&this.current_vm.session_id)
                    && (this.composer_input.focus_handle(cx).is_focused(window)
                        || this.focus_handle.is_focused(window))
                    && is_paste_keystroke(event)
                {
                    let clipboard = cx.read_from_clipboard();
                    if this.handle_clipboard_paste(clipboard.as_ref(), cx) {
                        cx.stop_propagation();
                        this.composer_input.focus_handle(cx).focus(window, cx);
                    }
                }
            }))
            .child(self.render_top_chrome(window, cx))
            .when(self.global_reconnecting, |shell| {
                shell.child(
                    h_flex()
                        .id("daemon-events-reconnecting")
                        .role(Role::Status)
                        .gap_2()
                        .px_4()
                        .pb_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().xsmall())
                        .child("正在重连本地引擎…"),
                )
            })
            .child(main_area);
        if let Some(fallbacks) = crate::ui::theme::ui_font_fallbacks(cx) {
            shell.style().text.font_fallbacks = Some(fallbacks);
        }

        if let Some(viewer) = &self.image_viewer {
            let entity = cx.entity().clone();
            let e_close = entity.clone();
            let e_prev = entity.clone();
            let e_next = entity.clone();
            let e_select = entity.clone();
            let e_zin = entity.clone();
            let e_zout = entity.clone();
            let e_reset = entity.clone();
            let e_toggle = entity.clone();
            let e_wheel = entity.clone();
            let e_dstart = entity.clone();
            let e_dmove = entity.clone();
            let e_dend = entity.clone();
            let e_transfer = entity.clone();
            let e_open = entity;

            let viewer_callbacks = ImageViewerCallbacks {
                on_close: Rc::new(move |window, cx| {
                    e_close.update(cx, |this, cx| this.close_image_viewer(window, cx));
                }),
                on_prev: Rc::new(move |cx| {
                    e_prev.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer
                            && v.prev()
                        {
                            cx.notify();
                        }
                    });
                }),
                on_next: Rc::new(move |cx| {
                    e_next.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer
                            && v.next()
                        {
                            cx.notify();
                        }
                    });
                }),
                on_select: Rc::new(move |idx, cx| {
                    e_select.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer
                            && v.select_index(idx)
                        {
                            cx.notify();
                        }
                    });
                }),
                on_zoom_in: Rc::new(move |stage_bounds, fit_size, cx| {
                    e_zin.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer
                            && v.zoom_in_in_stage(stage_bounds, fit_size)
                        {
                            cx.notify();
                        }
                    });
                }),
                on_zoom_out: Rc::new(move |stage_bounds, fit_size, cx| {
                    e_zout.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer
                            && v.zoom_out_in_stage(stage_bounds, fit_size)
                        {
                            cx.notify();
                        }
                    });
                }),
                on_reset: Rc::new(move |cx| {
                    e_reset.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer {
                            v.reset_transform();
                            cx.notify();
                        }
                    });
                }),
                on_toggle_zoom: Rc::new(move |cursor_pos, stage_bounds, fit_size, cx| {
                    e_toggle.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer {
                            v.toggle_zoom_fit_at(cursor_pos, stage_bounds, fit_size);
                            cx.notify();
                        }
                    });
                }),
                on_wheel_zoom: Rc::new(move |delta_y, cursor_pos, stage_bounds, fit_size, cx| {
                    e_wheel.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer
                            && v.zoom_by_wheel_at(delta_y, cursor_pos, stage_bounds, fit_size)
                        {
                            cx.notify();
                        }
                    });
                }),
                on_drag_start: Rc::new(move |pos, cx| {
                    e_dstart.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer {
                            v.start_drag(pos);
                            cx.notify();
                        }
                    });
                }),
                on_drag_move: Rc::new(move |pos, stage_size, fit_size, cx| {
                    e_dmove.update(cx, |this, cx| {
                        let Some(v) = &mut this.image_viewer else {
                            return false;
                        };
                        if v.drag_origin.is_none() {
                            return false;
                        }
                        if v.update_drag(pos, stage_size, fit_size) {
                            cx.notify();
                        }
                        true
                    })
                }),
                on_drag_end: Rc::new(move |cx| {
                    e_dend.update(cx, |this, cx| {
                        if let Some(v) = &mut this.image_viewer
                            && v.end_drag()
                        {
                            cx.notify();
                            return true;
                        }
                        false
                    })
                }),
                on_transfer: Rc::new(move |item, save, cx| {
                    e_transfer.update(cx, |this, cx| this.transfer_preview_image(item, save, cx));
                }),
                on_open_external: Rc::new(move |target, cx| {
                    e_open.update(cx, |this, cx| {
                        this.open_external_image_target(target, cx);
                    });
                }),
            };

            let thumb_cache = match viewer.gallery_source {
                ImageGallerySource::Session => &self.session_image_cache,
                ImageGallerySource::Subagent => &self.subagent_image_cache,
            };
            shell = shell.child(render_image_viewer_overlay(
                viewer,
                &self.image_viewer_focus,
                self.image_feedback.as_deref(),
                &self.viewer_image_cache,
                thumb_cache,
                viewer_callbacks,
                window,
                cx,
            ));
        }

        if self.search_visible {
            shell = shell.child(self.render_quick_search_overlay(cx));
        }

        if self.permission_guide_open && self.macos_permissions.supported {
            shell = shell.child(self.render_permission_guide(window, cx));
        }

        shell
    }
}

fn seed_event_image_dimensions(event: &crate::api::types::EventView, api: &ApiClient) {
    for part in &event.parts {
        if part.part_type == "image" && part.width > 0 && part.height > 0 && !part.url.is_empty() {
            let full_url = api.authenticated_media_url(&part.url);
            record_image_dimensions(
                &gpui::Resource::Uri(full_url.into()),
                (part.width, part.height),
            );
        }
    }
}

fn seed_session_image_dimensions(
    detail: &crate::api::types::SessionDetailResponse,
    vm: &SessionViewModel,
    workspace_root: &str,
    api: &ApiClient,
) {
    for ev in &detail.events {
        seed_event_image_dimensions(ev, api);
    }
    for (url, dimensions) in &detail.image_dimensions {
        record_image_dimensions(
            &gpui::Resource::Uri(url.clone().into()),
            (dimensions.width, dimensions.height),
        );
    }

    let items = collect_conversation_images(vm, workspace_root, api, &HashSet::new());
    for item in items {
        if lookup_image_dimensions(&item.source).is_some() {
            continue;
        }
        let gpui::ImageSource::Resource(res) = item.source else {
            continue;
        };
        let probed = match &res {
            gpui::Resource::Path(path) => probe_local_image_dimensions(path.as_ref()),
            gpui::Resource::Uri(_) => item
                .open_target
                .as_deref()
                .filter(|t| !t.starts_with("http://") && !t.starts_with("https://"))
                .and_then(|local| probe_local_image_dimensions(std::path::Path::new(local))),
            _ => None,
        };
        if let Some(dims) = probed {
            record_image_dimensions(&res, dims);
        }
    }

    for turn in &vm.turns {
        for tc in &turn.tool_calls {
            let Some(result) = &tc.result else {
                continue;
            };
            if let Some(shots) = result.get("screenshots").and_then(|v| v.as_array()) {
                for raw in shots.iter().filter_map(|v| v.as_str()) {
                    let path = PathBuf::from(raw);
                    let src: gpui::ImageSource = path.clone().into();
                    if lookup_image_dimensions(&src).is_none()
                        && let Some(dims) = probe_local_image_dimensions(&path)
                    {
                        record_image_dimensions(&gpui::Resource::Path(path.into()), dims);
                    }
                }
            }
            if let Some(steps) = result.get("steps").and_then(|v| v.as_array()) {
                for step in steps {
                    let Some(raw) = step
                        .get("screenshotPath")
                        .or_else(|| step.get("screenshot_path"))
                        .and_then(|v| v.as_str())
                    else {
                        continue;
                    };
                    let path = PathBuf::from(raw);
                    let src: gpui::ImageSource = path.clone().into();
                    if lookup_image_dimensions(&src).is_none()
                        && let Some(dims) = probe_local_image_dimensions(&path)
                    {
                        record_image_dimensions(&gpui::Resource::Path(path.into()), dims);
                    }
                }
            }
        }
    }
}

fn format_relative_time(ts: &str) -> String {
    let Some((secs, month, day)) = parse_rfc3339_unix_secs(ts) else {
        return String::new();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(secs);
    let diff = now - secs;
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86400 {
        format!("{}h", diff / 3600)
    } else if diff < 86400 * 30 {
        format!("{}d", diff / 86400)
    } else {
        format!("{month:02}/{day:02}")
    }
}

fn open_in_file_manager_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "在访达中显示"
    }
    #[cfg(target_os = "windows")]
    {
        "在资源管理器中打开"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "打开所在目录"
    }
}

fn populate_session_popup_menu(
    menu: PopupMenu,
    app: gpui::WeakEntity<TukaApp>,
    item: SessionListItem,
) -> PopupMenu {
    let pinned = item.pinned;
    let unread = item.unread;
    let archived = item.archived;
    let pin_app = app.clone();
    let pin_id = item.id.clone();
    let unread_app = app.clone();
    let unread_id = item.id.clone();
    let rename_app = app.clone();
    let rename_id = item.id.clone();
    let rename_title = item.title.clone();
    let archive_app = app.clone();
    let archive_id = item.id.clone();
    let archive_title = item.title.clone();
    let copy_app = app.clone();
    let copy_id = item.id.clone();
    let export_app = app.clone();
    let export_id = item.id.clone();
    let delete_app = app;
    let delete_id = item.id.clone();
    menu.item(
        PopupMenuItem::new(if pinned { "取消置顶" } else { "置顶" })
            .icon(IconName::Pin)
            .on_click(move |_, _, cx| {
                let _ = pin_app.update(cx, |this, cx| {
                    this.update_navigation(pin_id.clone(), json!({"pinned": !pinned}), cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new(if unread {
            "标为已读"
        } else {
            "标为未读"
        })
        .icon(if unread {
            IconName::CircleCheck
        } else {
            IconName::CircleAlert
        })
        .on_click(move |_, _, cx| {
            let _ = unread_app.update(cx, |this, cx| {
                this.set_session_unread(unread_id.clone(), !unread, cx);
            });
        }),
    )
    .item(
        PopupMenuItem::new("重命名…")
            .icon(IconName::Pencil)
            .on_click(move |_, window, cx| {
                let _ = rename_app.update(cx, |this, cx| {
                    this.rename_session(rename_id.clone(), rename_title.clone(), window, cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new(if archived { "移出归档" } else { "归档" })
            .icon(IconName::Archive)
            .on_click(move |_, window, cx| {
                let _ = archive_app.update(cx, |this, cx| {
                    this.request_toggle_archive(
                        archive_id.clone(),
                        archive_title.clone(),
                        archived,
                        window,
                        cx,
                    );
                });
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new("复制会话 ID")
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                let _ = copy_app.update(cx, |this, cx| {
                    this.copy_session_id(copy_id.clone(), cx);
                });
            }),
    )
    .item(
        PopupMenuItem::new("导出为 Markdown")
            .icon(IconName::Download)
            .on_click(move |_, _, cx| {
                let _ = export_app.update(cx, |this, cx| {
                    this.export_session(export_id.clone(), cx);
                });
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new("删除任务…")
            .icon(IconName::Trash)
            .on_click(move |_, window, cx| {
                let _ = delete_app.update(cx, |this, cx| {
                    this.confirm_delete(DeleteTarget::Session(delete_id.clone()), window, cx);
                });
            }),
    )
}

#[allow(clippy::too_many_arguments)]
fn populate_sidebar_view_menu(
    mut menu: PopupMenu,
    app: gpui::WeakEntity<TukaApp>,
    group_by: SidebarGroupBy,
    project_sort: ProjectSortOrder,
    filter: TaskFilter,
    show_pinned: bool,
    float_active: bool,
    hide_empty: bool,
) -> PopupMenu {
    menu = menu.label("分组方式");
    for (label, group) in [
        ("按项目", SidebarGroupBy::Project),
        ("按时间", SidebarGroupBy::Time),
        ("按状态（收件箱）", SidebarGroupBy::Status),
        ("不分组（平铺）", SidebarGroupBy::Flat),
    ] {
        let target = app.clone();
        menu = menu.item(
            PopupMenuItem::new(label)
                .checked(group_by == group)
                .on_click(move |_, _, cx| {
                    let _ = target.update(cx, |this, cx| {
                        if this.sidebar_group_by != group {
                            this.sidebar_group_by = group;
                            this.task_lists.clear();
                            this.refresh_sessions(cx);
                        }
                    });
                }),
        );
    }
    if group_by == SidebarGroupBy::Project {
        menu = menu.separator().label("项目排序");
        for (label, order) in [
            ("最近活跃优先", ProjectSortOrder::RecentActivity),
            ("按名称 A–Z", ProjectSortOrder::NameAsc),
        ] {
            let target = app.clone();
            menu = menu.item(
                PopupMenuItem::new(label)
                    .checked(project_sort == order)
                    .on_click(move |_, _, cx| {
                        let _ = target.update(cx, |this, cx| {
                            this.sidebar_project_sort = order;
                            cx.notify();
                        });
                    }),
            );
        }
    }
    menu = menu.separator().label("筛选");
    for (label, task_filter) in [
        ("全部活跃", TaskFilter::Active),
        ("只看未读", TaskFilter::Unread),
        ("只看已置顶", TaskFilter::Pinned),
        ("已归档", TaskFilter::Archived),
    ] {
        let target = app.clone();
        menu = menu.item(
            PopupMenuItem::new(label)
                .checked(filter == task_filter)
                .on_click(move |_, _, cx| {
                    let _ = target.update(cx, |this, cx| {
                        this.set_task_filter(task_filter, cx);
                    });
                }),
        );
    }
    let pinned_app = app.clone();
    let float_app = app.clone();
    let empty_app = app.clone();
    let project_app = app;
    menu.separator()
        .label("显示选项")
        .item(
            PopupMenuItem::new("置顶会话独立显示")
                .checked(show_pinned)
                .on_click(move |_, _, cx| {
                    let _ = pinned_app.update(cx, |this, cx| {
                        this.sidebar_show_pinned_section = !this.sidebar_show_pinned_section;
                        this.task_lists.clear();
                        this.refresh_sessions(cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new("活跃任务自动浮顶")
                .checked(float_active)
                .on_click(move |_, _, cx| {
                    let _ = float_app.update(cx, |this, cx| {
                        this.sidebar_float_active_tasks = !this.sidebar_float_active_tasks;
                        cx.notify();
                    });
                }),
        )
        .item(
            PopupMenuItem::new("筛选时隐藏空项目")
                .checked(hide_empty)
                .on_click(move |_, _, cx| {
                    let _ = empty_app.update(cx, |this, cx| {
                        this.sidebar_hide_empty_projects = !this.sidebar_hide_empty_projects;
                        cx.notify();
                    });
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new("新建多目录项目…")
                .icon(IconName::FolderPlus)
                .on_click(move |_, window, cx| {
                    let _ = project_app.update(cx, |this, cx| this.edit_project(None, window, cx));
                }),
        )
}

fn populate_project_popup_menu(
    mut menu: PopupMenu,
    app: gpui::WeakEntity<TukaApp>,
    project: Project,
    pinned: bool,
) -> PopupMenu {
    let new_chat_app = app.clone();
    let new_chat_id = project.id.clone();
    menu = menu.item(
        PopupMenuItem::new("新建对话")
            .icon(IconName::Plus)
            .on_click(move |_, window, cx| {
                let _ = new_chat_app.update(cx, |this, cx| {
                    this.selected_project = new_chat_id.clone();
                    this.collapsed_projects.remove(&new_chat_id);
                    this.start_new_chat(cx);
                    this.composer_input.focus_handle(cx).focus(window, cx);
                });
            }),
    );

    let pin_app = app.clone();
    let pin_project_id = project.id.clone();
    menu = menu.item(
        PopupMenuItem::new(if pinned {
            "取消置顶项目"
        } else {
            "置顶项目"
        })
        .icon(IconName::Pin)
        .on_click(move |_, _, cx| {
            let _ = pin_app.update(cx, |this, cx| {
                if !this.pinned_projects.remove(&pin_project_id) {
                    this.pinned_projects.insert(pin_project_id.clone());
                }
                cx.notify();
            });
        }),
    );

    let add_folder_app = app.clone();
    let add_folder_proj = project.clone();
    menu = menu.item(
        PopupMenuItem::new("添加文件夹…")
            .icon(IconName::FolderPlus)
            .on_click(move |_, _, cx| {
                let _ = add_folder_app.update(cx, |this, cx| {
                    this.append_folders_to_project(add_folder_proj.clone(), cx);
                });
            }),
    );

    if let Some(primary_root) = project.roots.first().cloned()
        && !primary_root.trim().is_empty()
    {
        let open_app = app.clone();
        menu = menu.item(
            PopupMenuItem::new(open_in_file_manager_label())
                .icon(IconName::ExternalLink)
                .on_click(move |_, _, cx| {
                    let _ = open_app.update(cx, |this, _| {
                        this.open_in_finder(primary_root.clone());
                    });
                }),
        );
    }

    let edit_app = app.clone();
    let edit_proj = project.clone();
    menu = menu.item(
        PopupMenuItem::new("编辑项目…")
            .icon(IconName::Pencil)
            .on_click(move |_, window, cx| {
                let _ = edit_app.update(cx, |this, cx| {
                    this.edit_project(Some(edit_proj.clone()), window, cx);
                });
            }),
    );

    let delete_id = project.id;
    menu.separator().item(
        PopupMenuItem::new("删除项目…")
            .icon(IconName::Trash)
            .on_click(move |_, window, cx| {
                let _ = app.update(cx, |this, cx| {
                    this.confirm_delete(DeleteTarget::Project(delete_id.clone()), window, cx);
                });
            }),
    )
}

fn canonical_root_key(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let resolved = std::fs::canonicalize(trimmed)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| trimmed.to_string());
    #[cfg(target_os = "windows")]
    {
        resolved.to_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        resolved
    }
}

fn normalized_root_keys(roots: &[String]) -> Vec<String> {
    let mut keys = Vec::new();
    for root in roots {
        let key = canonical_root_key(root);
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

fn find_existing_project_by_roots<'a>(
    projects: &'a [Project],
    roots: &[String],
) -> Option<&'a Project> {
    let target = normalized_root_keys(roots);
    if target.is_empty() {
        return None;
    }
    projects
        .iter()
        .find(|project| normalized_root_keys(&project.roots) == target)
}

fn truncate_project_name(name: &str) -> String {
    name.trim().chars().take(100).collect()
}

fn derive_project_name_from_root(root: &str) -> String {
    let trimmed = root.trim();
    if trimmed.is_empty() {
        return "workspace".to_string();
    }
    let path = Path::new(trimmed);
    let candidate = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);
    let truncated = truncate_project_name(candidate);
    if truncated.is_empty() {
        "workspace".to_string()
    } else {
        truncated
    }
}

fn suggest_unique_project_name(roots: &[String], existing: &[Project], ignore_id: &str) -> String {
    let Some(primary) = roots.first() else {
        return "workspace".to_string();
    };
    let base = derive_project_name_from_root(primary);
    let name_taken = |candidate: &str| {
        existing
            .iter()
            .any(|p| p.id != ignore_id && p.name.eq_ignore_ascii_case(candidate))
    };
    if !name_taken(&base) {
        return base;
    }
    if let Some(parent_name) = Path::new(primary.trim())
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let disambiguated = truncate_project_name(&format!("{parent_name}/{base}"));
        if !name_taken(&disambiguated) {
            return disambiguated;
        }
    }
    for n in 2..=999 {
        let suffix = format!(" ({n})");
        let max_prefix = 100usize.saturating_sub(suffix.chars().count());
        let prefix: String = base.chars().take(max_prefix).collect();
        let candidate = format!("{prefix}{suffix}");
        if !name_taken(&candidate) {
            return candidate;
        }
    }
    base
}

fn push_nav_entry(history: &mut Vec<NavEntry>, index: &mut usize, entry: NavEntry) {
    if history.get(*index) == Some(&entry) {
        return;
    }
    history.truncate(*index + 1);
    history.push(entry);
    if history.len() > 64 {
        history.remove(0);
    }
    *index = history.len().saturating_sub(1);
}

fn prune_session_from_task_lists(
    task_lists: &mut HashMap<TaskListScope, TaskList>,
    session_id: &str,
) -> bool {
    let mut removed = false;
    for list in task_lists.values_mut() {
        let before = list.page.sessions.len();
        list.page.sessions.retain(|item| item.id != session_id);
        if list.page.sessions.len() != before {
            removed = true;
        }
    }
    removed
}

fn prune_nav_history_for_session(
    history: &mut Vec<NavEntry>,
    index: &mut usize,
    session_id: &str,
    fallback_project: &str,
) {
    let mut next: Vec<NavEntry> = Vec::with_capacity(history.len());
    let mut next_index = 0usize;
    let current = (*index).min(history.len().saturating_sub(1));

    for (pos, entry) in history.drain(..).enumerate() {
        let is_deleted = matches!(&entry, NavEntry::Session(id) if id == session_id);
        if !is_deleted && next.last() != Some(&entry) {
            next.push(entry);
        }
        if pos <= current {
            next_index = next.len().saturating_sub(1);
        }
    }

    if next.is_empty() {
        next.push(NavEntry::Home {
            project_id: fallback_project.to_owned(),
        });
        next_index = 0;
    }

    *history = next;
    *index = next_index.min(history.len().saturating_sub(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspector_arrow_navigation_includes_artifacts_and_wraps() {
        use InspectorTab::*;
        for (tab, left, right) in [
            (Changes, Artifacts, Context),
            (Context, Changes, Touched),
            (Touched, Context, Artifacts),
            (Artifacts, Touched, Changes),
        ] {
            assert_eq!(tab.adjacent(false), left);
            assert_eq!(tab.adjacent(true), right);
        }
    }

    #[test]
    fn parses_idle_compaction_parameters_at_both_limits() {
        assert_eq!(
            parse_idle_compaction_parameters(" 1 ", " 5000 "),
            Ok((1, 5_000))
        );
        assert_eq!(
            parse_idle_compaction_parameters("1440", "500000"),
            Ok((1440, 500_000))
        );
    }

    #[test]
    fn rejects_invalid_idle_compaction_parameters() {
        for minutes in ["0", "1441", "-1", "", "1.5"] {
            assert_eq!(
                parse_idle_compaction_parameters(minutes, "5000"),
                Err("空闲时长须为 1–1440 之间的整数（分钟）")
            );
        }
        for min_tokens in ["4999", "500001", "-1", "", "50k"] {
            assert_eq!(
                parse_idle_compaction_parameters("20", min_tokens),
                Err("最小上下文阈值须为 5000–500000 之间的整数（Token）")
            );
        }
    }

    #[test]
    fn escape_dismisses_one_layer_before_considering_stop() {
        use EscapeAction::*;
        let stack = [Overlay, Page, Selection, Inspector, Question, Stop, None];
        for (i, expected) in stack.into_iter().enumerate() {
            assert_eq!(
                escape_action(i == 0, i <= 1, i <= 2, i <= 3, i <= 4, i <= 5),
                expected
            );
        }
    }

    #[test]
    fn parses_rfc3339_with_tz_and_fraction() {
        let (z_secs, zm, zd) = parse_rfc3339_unix_secs("2026-12-04T00:00:00Z").unwrap();
        let (cst_secs, cm, cd) =
            parse_rfc3339_unix_secs("2026-12-04T08:00:00.123456+08:00").unwrap();
        assert_eq!(z_secs, cst_secs);
        assert_eq!((zm, zd), (12, 4));
        assert_eq!((cm, cd), (12, 4));
    }

    #[test]
    fn nav_history_records_dedups_and_truncates_forward_branch() {
        let mut history = vec![NavEntry::Home {
            project_id: String::new(),
        }];
        let mut idx = 0;

        push_nav_entry(&mut history, &mut idx, NavEntry::Session("s1".into()));
        push_nav_entry(&mut history, &mut idx, NavEntry::Session("s1".into()));
        assert_eq!(history.len(), 2);
        assert_eq!(idx, 1);

        push_nav_entry(
            &mut history,
            &mut idx,
            NavEntry::Settings(SettingsTab::Schedules),
        );
        assert_eq!(history.len(), 3);
        assert_eq!(idx, 2);

        // Simulate navigating back once, then branching to a new session
        idx = 1;
        push_nav_entry(&mut history, &mut idx, NavEntry::Session("s2".into()));
        assert_eq!(history.len(), 3);
        assert_eq!(idx, 2);
        assert_eq!(history[2], NavEntry::Session("s2".into()));
    }

    #[test]
    fn prune_session_from_task_lists_removes_across_all_scopes() {
        let make_item = |id: &str| SessionListItem {
            project_id: String::new(),
            id: id.into(),
            title: id.into(),
            source: String::new(),
            model: String::new(),
            updated_at: String::new(),
            unread: false,
            pinned: false,
            archived: false,
        };
        let mut lists = HashMap::new();
        lists.insert(
            TaskListScope::Global,
            TaskList {
                page: SessionListResponse {
                    sessions: vec![make_item("s1"), make_item("s2")],
                    next_cursor: String::new(),
                },
                ..TaskList::default()
            },
        );
        lists.insert(
            TaskListScope::Project(String::new()),
            TaskList {
                page: SessionListResponse {
                    sessions: vec![make_item("s1")],
                    next_cursor: String::new(),
                },
                ..TaskList::default()
            },
        );

        assert!(prune_session_from_task_lists(&mut lists, "s1"));
        assert!(!prune_session_from_task_lists(&mut lists, "s1"));
        assert_eq!(
            lists[&TaskListScope::Global]
                .page
                .sessions
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["s2"]
        );
        assert!(
            lists[&TaskListScope::Project(String::new())]
                .page
                .sessions
                .is_empty()
        );
    }

    #[test]
    fn prune_nav_history_removes_deleted_session_and_preserves_index() {
        let mut history = vec![
            NavEntry::Home {
                project_id: String::new(),
            },
            NavEntry::Session("s1".into()),
            NavEntry::Session("s2".into()),
            NavEntry::Session("s1".into()),
        ];
        let mut idx = 2; // currently on s2
        prune_nav_history_for_session(&mut history, &mut idx, "s1", "proj-a");
        assert_eq!(
            history,
            vec![
                NavEntry::Home {
                    project_id: String::new()
                },
                NavEntry::Session("s2".into()),
            ]
        );
        assert_eq!(idx, 1);

        // Deleting the only remaining session falls back cleanly without duplicates.
        let mut only = vec![NavEntry::Session("s2".into())];
        let mut only_idx = 0;
        prune_nav_history_for_session(&mut only, &mut only_idx, "s2", "proj-a");
        assert_eq!(
            only,
            vec![NavEntry::Home {
                project_id: "proj-a".into()
            }]
        );
        assert_eq!(only_idx, 0);
    }

    #[test]
    fn project_and_settings_pages_stay_in_history_when_returning_to_chat() {
        let chat = NavEntry::Session("existing-chat".into());
        let mut history = vec![chat.clone()];
        let mut index = 0;
        push_nav_entry(
            &mut history,
            &mut index,
            NavEntry::Settings(SettingsTab::Memory),
        );
        push_nav_entry(&mut history, &mut index, NavEntry::Projects("repo".into()));
        push_nav_entry(&mut history, &mut index, chat.clone());
        assert_eq!(history[index], chat);
        assert!(matches!(history[index - 1], NavEntry::Projects(_)));
        assert_eq!(history[index - 2], NavEntry::Settings(SettingsTab::Memory));
    }

    #[test]
    fn derives_and_disambiguates_project_names_from_roots() {
        assert_eq!(
            derive_project_name_from_root("/Users/dev/work/tuka"),
            "tuka"
        );
        assert_eq!(
            derive_project_name_from_root("/Users/dev/work/tuka/"),
            "tuka"
        );
        assert_eq!(derive_project_name_from_root("/"), "/");

        let existing = vec![Project {
            id: "p1".into(),
            name: "app".into(),
            roots: vec!["/work/frontend/app".into()],
            updated_at: String::new(),
        }];
        assert_eq!(
            suggest_unique_project_name(&["/work/backend/app".into()], &existing, ""),
            "backend/app"
        );
        // Editing the same project keeps its own base name without disambiguating against itself.
        assert_eq!(
            suggest_unique_project_name(&["/work/frontend/app".into()], &existing, "p1"),
            "app"
        );

        let existing_with_parent = vec![
            existing[0].clone(),
            Project {
                id: "p2".into(),
                name: "backend/app".into(),
                roots: vec!["/work/backend/app".into()],
                updated_at: String::new(),
            },
        ];
        assert_eq!(
            suggest_unique_project_name(&["/other/backend/app".into()], &existing_with_parent, ""),
            "app (2)"
        );
    }

    #[test]
    fn finds_existing_project_by_matching_roots() {
        let existing = vec![
            Project {
                id: "p1".into(),
                name: "tuka".into(),
                roots: vec!["/nonexistent/a".into(), "/nonexistent/b".into()],
                updated_at: String::new(),
            },
            Project {
                id: "p2".into(),
                name: "solo".into(),
                roots: vec!["/nonexistent/c".into()],
                updated_at: String::new(),
            },
        ];
        let matched = find_existing_project_by_roots(
            &existing,
            &[
                "/nonexistent/a".into(),
                "/nonexistent/b".into(),
                "/nonexistent/a".into(),
            ],
        );
        assert_eq!(matched.map(|p| p.id.as_str()), Some("p1"));
        assert!(find_existing_project_by_roots(&existing, &["/nonexistent/a".into()]).is_none());
    }

    #[test]
    fn right_sidebar_toggle_and_close_transitions_behave_consistently() {
        let mut state = RightSidebarState {
            on_chat_page: true,
            compact_viewport: false,
            sidebar_visible: true,
            inspector_visible: false,
            has_selected_agent: false,
            diff_fullscreen: false,
            has_selected_diff: false,
        };

        // Toggling on chat page expands, then collapses while preserving subagent context.
        assert!(state.toggle());
        assert!(state.inspector_visible);
        assert!(state.sidebar_visible);

        state.has_selected_agent = true;
        state.has_selected_diff = true;
        assert!(state.toggle());
        assert!(!state.inspector_visible);
        assert!(state.has_selected_agent);

        // Re-opening on compact viewport collapses left sidebar to protect chat width.
        state.compact_viewport = true;
        assert!(state.toggle());
        assert!(state.inspector_visible);
        assert!(!state.sidebar_visible);

        // Explicit close resets inspector visibility, selected subagent, and diff state.
        state.diff_fullscreen = true;
        assert!(state.close());
        assert!(!state.inspector_visible);
        assert!(!state.has_selected_agent);
        assert!(!state.diff_fullscreen);
        assert!(!state.has_selected_diff);
        // Closing when already closed is a no-op.
        assert!(!state.close());

        // Off the chat page, toggle will not silently open an invisible right sidebar.
        state.on_chat_page = false;
        assert!(!state.toggle());
        assert!(!state.inspector_visible);
        // But if it was somehow visible, toggle still allows hiding it.
        state.inspector_visible = true;
        assert!(state.toggle());
        assert!(!state.inspector_visible);
    }

    #[test]
    fn screenshot_step_detection_matches_screenshot_and_capture() {
        assert!(is_screenshot_step("screenshot"));
        assert!(is_screenshot_step(" Screenshot "));
        assert!(is_screenshot_step("capture"));
        assert!(!is_screenshot_step("snapshot"));
        assert!(!is_screenshot_step("click"));
    }

    #[test]
    fn agent_progress_attaches_step_screenshot_and_preserves_on_crop() {
        let mut steps = BTreeMap::new();
        record_agent_progress_step(&mut steps, 1, "open", None);
        record_agent_progress_step(&mut steps, 2, "screenshot", None);
        record_agent_progress_step(
            &mut steps,
            2,
            "screenshot",
            Some(PathBuf::from("/tmp/shot-2.png")),
        );
        // A follow-up crop_screenshot sharing step 2 must not overwrite screenshot metadata.
        record_agent_progress_step(
            &mut steps,
            2,
            "crop_screenshot",
            Some(PathBuf::from("/tmp/crop-2.png")),
        );

        assert_eq!(steps[&1].action, "open");
        assert_eq!(steps[&1].screenshot_path, None);
        assert_eq!(steps[&2].action, "screenshot");
        assert_eq!(
            steps[&2].screenshot_path,
            Some(PathBuf::from("/tmp/shot-2.png"))
        );
    }

    #[test]
    fn pre_step_progress_stays_out_of_the_step_timeline() {
        let mut steps = AgentSteps::new();
        let mut statuses = AgentStatus::new();
        let key: AgentProgressKey = ("session".into(), "invocation".into(), "call".into());
        let call = (key.1.clone(), key.2.clone());
        let queued = "排队中 · 等待上一个浏览器任务完成";

        for action in [queued, "   ", "正在准备"] {
            apply_agent_progress(&mut steps, &mut statuses, key.clone(), 0, action, None);
            assert!(steps.is_empty());
            let expected = if action.trim().is_empty() {
                queued
            } else {
                action
            };
            assert_eq!(statuses[&key], expected);
            assert_eq!(
                latest_agent_steps(&steps, &statuses, "session")[&call],
                expected
            );
        }
        assert!(latest_agent_steps(&steps, &statuses, "other").is_empty());

        apply_agent_progress(&mut steps, &mut statuses, key.clone(), 1, "open", None);
        assert!(!statuses.contains_key(&key));
        assert_eq!(steps[&key].len(), 1);
        assert_eq!(
            latest_agent_steps(&steps, &statuses, "session")[&call],
            "第 1 步 · open"
        );

        apply_agent_progress(&mut steps, &mut statuses, key.clone(), 0, queued, None);
        assert!(!statuses.contains_key(&key));
        assert_eq!(steps[&key].len(), 1);
        assert_eq!(
            latest_agent_steps(&steps, &statuses, "session")[&call],
            "第 1 步 · open"
        );
    }

    #[test]
    fn resolve_subagent_steps_reconstructs_persisted_screenshot_steps_and_merges_live() {
        let result = serde_json::json!({
            "step_records": [
                { "step": 1, "action": "snapshot" },
                { "step": 2, "action": "screenshot", "screenshot_path": "/runs/shot-2.png" },
                { "step": 3, "action": "screenshot" }
            ],
            "screenshot_details": [
                { "step": 3, "kind": "viewport", "path": "/runs/shot-3.png" },
                { "step": 3, "kind": "crop", "path": "/runs/crop-3.png" },
                { "step": 4, "kind": "window", "path": "/runs/shot-4.png" }
            ]
        });

        let mut live = BTreeMap::new();
        record_agent_progress_step(&mut live, 5, "click", None);

        let resolved = resolve_subagent_steps(Some(&live), Some(&result));
        assert_eq!(resolved.len(), 5);
        assert_eq!(resolved[&1].action, "snapshot");
        assert_eq!(resolved[&1].screenshot_path, None);
        assert_eq!(resolved[&2].action, "screenshot");
        assert_eq!(
            resolved[&2].screenshot_path,
            Some(PathBuf::from("/runs/shot-2.png"))
        );
        assert_eq!(resolved[&3].action, "screenshot");
        assert_eq!(
            resolved[&3].screenshot_path,
            Some(PathBuf::from("/runs/shot-3.png"))
        );
        assert_eq!(resolved[&4].action, "screenshot");
        assert_eq!(
            resolved[&4].screenshot_path,
            Some(PathBuf::from("/runs/shot-4.png"))
        );
        assert_eq!(resolved[&5].action, "click");
    }

    #[test]
    fn chat_status_banner_hides_for_completed_same_session_reload() {
        let running = HashSet::new();
        assert_eq!(
            resolve_chat_status_banner(true, Some("s1"), "s1", false, &running, "思考中…"),
            None
        );
    }

    #[test]
    fn chat_status_banner_distinguishes_idle_and_running_session_loads() {
        let mut running = HashSet::new();
        running.insert("s-run".to_string());

        assert_eq!(
            resolve_chat_status_banner(true, Some("s-idle"), "s-old", true, &running, "执行中…"),
            Some(ChatStatusBanner {
                status_text: "正在加载会话…".to_string(),
                show_running_controls: false,
            })
        );

        assert_eq!(
            resolve_chat_status_banner(true, Some("s-run"), "s-old", false, &running, "思考中…"),
            Some(ChatStatusBanner {
                status_text: "正在恢复运行中的任务…".to_string(),
                show_running_controls: false,
            })
        );

        assert_eq!(
            resolve_chat_status_banner(false, None, "s-run", true, &running, "执行命令…"),
            Some(ChatStatusBanner {
                status_text: "执行命令…".to_string(),
                show_running_controls: true,
            })
        );
    }

    #[test]
    fn redundant_session_load_is_skipped_only_for_same_inflight_target() {
        assert!(should_skip_redundant_session_load(true, Some("s1"), "s1"));
        assert!(!should_skip_redundant_session_load(true, Some("s1"), "s2"));
        assert!(!should_skip_redundant_session_load(false, Some("s1"), "s1"));
        assert!(!should_skip_redundant_session_load(true, None, "s1"));
    }

    #[test]
    fn only_partial_stream_events_are_coalesced() {
        let partial = RunStreamMessage::Event(EventView {
            partial: true,
            ..Default::default()
        });
        let canonical = RunStreamMessage::Event(EventView {
            partial: false,
            ..Default::default()
        });
        let session = RunStreamMessage::Session(SessionSSEEvent {
            session_id: "s1".into(),
            title: String::new(),
            model: String::new(),
            is_new: false,
        });
        let done = RunStreamMessage::Done;
        let err = RunStreamMessage::Error(ErrorView {
            previous_model: String::new(),
            previous_thinking_level: String::new(),
            code: "err".into(),
            message: "boom".into(),
            retryable: false,
        });
        assert!(is_coalesceable_stream_msg(&partial));
        assert!(!is_coalesceable_stream_msg(&canonical));
        assert!(!is_coalesceable_stream_msg(&session));
        assert!(!is_coalesceable_stream_msg(&done));
        assert!(!is_coalesceable_stream_msg(&err));
    }

    #[test]
    fn visibility_gate_pauses_polling_while_hidden_and_wakes_on_restore() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let visible = Arc::new(AtomicBool::new(false));
            let wake = Arc::new(tokio::sync::Notify::new());
            let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

            let v = visible.clone();
            let w = wake.clone();
            let p = polls.clone();
            let handle = tokio::spawn(async move {
                loop {
                    if !v.load(Ordering::Relaxed) {
                        let notified = w.notified();
                        if !v.load(Ordering::Relaxed) {
                            notified.await;
                        }
                        continue;
                    }
                    p.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });

            tokio::time::sleep(Duration::from_millis(80)).await;
            assert_eq!(polls.load(Ordering::Relaxed), 0);

            visible.store(true, Ordering::Relaxed);
            wake.notify_waiters();
            tokio::time::sleep(Duration::from_millis(70)).await;
            let after_visible = polls.load(Ordering::Relaxed);
            assert!(after_visible >= 1, "expected polling to resume on visible");

            visible.store(false, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(35)).await;
            let frozen = polls.load(Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert_eq!(polls.load(Ordering::Relaxed), frozen);

            handle.abort();
        });
    }

    #[test]
    fn session_chatgpt_account_badge_requires_session_openai_provider_and_chatgpt_oauth() {
        let mut settings = PublicSettings::default();
        settings.openai.auth_mode = "chatgpt_oauth".to_string();
        settings.open_ai_oauth = Some(OpenAiOAuthStatus {
            connected: true,
            plan_usage_granted: true,
            active_account_id: "acct-2".to_string(),
            email: "fallback@example.com".to_string(),
            name: "Fallback".to_string(),
            plan_type: "plus".to_string(),
            accounts: vec![
                OpenAiOAuthAccount {
                    id: "acct-1".to_string(),
                    active: false,
                    plan_usage_granted: true,
                    email: "first@example.com".to_string(),
                    name: "First User".to_string(),
                    plan_type: "plus".to_string(),
                    ..Default::default()
                },
                OpenAiOAuthAccount {
                    id: "acct-2".to_string(),
                    active: true,
                    plan_usage_granted: true,
                    email: "alice@example.com".to_string(),
                    name: "Alice".to_string(),
                    plan_type: "pro".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });

        let badge = resolve_session_chatgpt_account_badge(true, "openai", &settings)
            .expect("OpenAI session with ChatGPT OAuth should show badge");
        assert_eq!(badge.name, "Alice");
        assert_eq!(badge.email, "alice@example.com");
        assert_eq!(
            badge.display_parts(),
            ("Alice".to_string(), Some("alice@example.com".to_string()))
        );
        assert_eq!(badge.identity_label(), "Alice · alice@example.com");
        assert!(badge.tooltip_text().contains("Alice · alice@example.com"));
        assert!(badge.tooltip_text().contains("Pro"));
        assert_eq!(
            CHATGPT_USAGE_OVERVIEW_URL,
            "https://chatgpt.com/settings/usage?tab=overview"
        );

        // OpenAI model IDs (e.g. gpt-*) are also recognized as OpenAI provider.
        assert!(resolve_session_chatgpt_account_badge(true, "gpt-6.2-sol", &settings).is_some());

        // Hidden outside a session or on non-OpenAI providers.
        assert!(resolve_session_chatgpt_account_badge(false, "openai", &settings).is_none());
        assert!(resolve_session_chatgpt_account_badge(true, "deepseek", &settings).is_none());
        assert!(resolve_session_chatgpt_account_badge(true, "gemini", &settings).is_none());
        assert!(resolve_session_chatgpt_account_badge(true, "grok", &settings).is_none());
        assert!(resolve_session_chatgpt_account_badge(true, "", &settings).is_none());

        // Hidden when OpenAI uses API Key mode (or unset auth mode).
        settings.openai.auth_mode = "api_key".to_string();
        assert!(resolve_session_chatgpt_account_badge(true, "openai", &settings).is_none());
        settings.openai.auth_mode.clear();
        assert!(resolve_session_chatgpt_account_badge(true, "openai", &settings).is_none());

        // Hidden when OAuth has no connected/stored account.
        settings.openai.auth_mode = "chatgpt_oauth".to_string();
        settings.open_ai_oauth = Some(OpenAiOAuthStatus::default());
        assert!(resolve_session_chatgpt_account_badge(true, "openai", &settings).is_none());
    }

    #[test]
    fn session_chatgpt_account_badge_display_parts_handles_partial_and_duplicate_fields() {
        let same = SessionChatGptAccountBadge {
            name: "alice@example.com".to_string(),
            email: "Alice@Example.com".to_string(),
            plan_label: String::new(),
            needs_reauth: false,
        };
        assert_eq!(same.display_parts(), ("Alice@Example.com".to_string(), None));

        let email_only = SessionChatGptAccountBadge {
            name: String::new(),
            email: "alice@example.com".to_string(),
            plan_label: String::new(),
            needs_reauth: false,
        };
        assert_eq!(
            email_only.display_parts(),
            ("alice@example.com".to_string(), None)
        );

        let name_only = SessionChatGptAccountBadge {
            name: "Alice".to_string(),
            email: String::new(),
            plan_label: String::new(),
            needs_reauth: false,
        };
        assert_eq!(name_only.display_parts(), ("Alice".to_string(), None));

        let empty = SessionChatGptAccountBadge {
            name: String::new(),
            email: String::new(),
            plan_label: String::new(),
            needs_reauth: true,
        };
        assert_eq!(empty.display_parts(), ("ChatGPT 账号".to_string(), None));
        assert!(empty.tooltip_text().contains("授权已失效"));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentStepEntry {
    action: String,
    screenshot_path: Option<PathBuf>,
}

fn is_screenshot_step(action: &str) -> bool {
    let trimmed = action.trim();
    trimmed.eq_ignore_ascii_case("screenshot") || trimmed.eq_ignore_ascii_case("capture")
}

type AgentProgressKey = (String, String, String);
type AgentSteps = HashMap<AgentProgressKey, BTreeMap<u64, AgentStepEntry>>;
type AgentStatus = HashMap<AgentProgressKey, String>;

fn apply_agent_progress(
    steps: &mut AgentSteps,
    statuses: &mut AgentStatus,
    key: AgentProgressKey,
    step: u64,
    action: &str,
    screenshot_path: Option<PathBuf>,
) {
    if step == 0 {
        if !steps.contains_key(&key) {
            let action = action.trim();
            if !action.is_empty() {
                statuses.insert(key, action.to_owned());
            }
        }
        return;
    }

    statuses.remove(&key);
    record_agent_progress_step(steps.entry(key).or_default(), step, action, screenshot_path);
}

fn latest_agent_steps(
    steps: &AgentSteps,
    statuses: &AgentStatus,
    session_id: &str,
) -> HashMap<(String, String), String> {
    let mut latest: HashMap<_, _> = statuses
        .iter()
        .filter(|((sid, _, _), _)| sid == session_id)
        .map(|((_, inv, call), status)| ((inv.clone(), call.clone()), status.clone()))
        .collect();
    for ((sid, inv, call), entries) in steps {
        if sid == session_id
            && let Some((n, entry)) = entries.last_key_value()
        {
            latest.insert(
                (inv.clone(), call.clone()),
                format!("第 {n} 步 · {}", entry.action),
            );
        }
    }
    latest
}

fn record_agent_progress_step(
    steps: &mut BTreeMap<u64, AgentStepEntry>,
    step: u64,
    action: &str,
    screenshot_path: Option<PathBuf>,
) {
    let action = action.trim();
    if let Some(existing) = steps.get_mut(&step) {
        // crop_screenshot reuses the current step number; never overwrite a
        // snapshot/screenshot step's label or image with a follow-up crop event.
        if action.eq_ignore_ascii_case("crop_screenshot")
            && !existing.action.is_empty()
            && !existing.action.eq_ignore_ascii_case("crop_screenshot")
        {
            return;
        }
        if !action.is_empty() {
            existing.action = action.to_owned();
        }
        if let Some(path) = screenshot_path {
            existing.screenshot_path = Some(path);
        }
    } else {
        steps.insert(
            step,
            AgentStepEntry {
                action: action.to_owned(),
                screenshot_path,
            },
        );
    }
}

fn resolve_subagent_steps(
    live: Option<&BTreeMap<u64, AgentStepEntry>>,
    result: Option<&serde_json::Value>,
) -> BTreeMap<u64, AgentStepEntry> {
    let mut merged: BTreeMap<u64, AgentStepEntry> = BTreeMap::new();

    if let Some(res) = result {
        if let Some(records) = res.get("step_records").and_then(|v| v.as_array()) {
            for rec in records {
                let Some(step) = rec.get("step").and_then(|v| v.as_u64()).filter(|n| *n > 0) else {
                    continue;
                };
                let action = rec
                    .get("action")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if action.is_empty() {
                    continue;
                }
                let screenshot_path = rec
                    .get("screenshot_path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                merged.insert(
                    step,
                    AgentStepEntry {
                        action: action.to_owned(),
                        screenshot_path,
                    },
                );
            }
        }

        if let Some(details) = res.get("screenshot_details").and_then(|v| v.as_array()) {
            for item in details {
                let kind = item
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if kind.eq_ignore_ascii_case("crop") {
                    continue;
                }
                let Some(step) = item.get("step").and_then(|v| v.as_u64()).filter(|n| *n > 0)
                else {
                    continue;
                };
                let Some(path) = item
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                else {
                    continue;
                };
                merged
                    .entry(step)
                    .and_modify(|entry| {
                        if entry.screenshot_path.is_none() {
                            entry.screenshot_path = Some(path.clone());
                        }
                    })
                    .or_insert_with(|| AgentStepEntry {
                        action: "screenshot".to_owned(),
                        screenshot_path: Some(path),
                    });
            }
        }
    }

    if let Some(live_steps) = live {
        for (step, entry) in live_steps {
            merged
                .entry(*step)
                .and_modify(|existing| {
                    if existing.action.is_empty() && !entry.action.is_empty() {
                        existing.action = entry.action.clone();
                    }
                    if existing.screenshot_path.is_none() {
                        existing.screenshot_path = entry.screenshot_path.clone();
                    }
                })
                .or_insert_with(|| entry.clone());
        }
    }

    merged
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RightSidebarState {
    on_chat_page: bool,
    compact_viewport: bool,
    sidebar_visible: bool,
    inspector_visible: bool,
    has_selected_agent: bool,
    diff_fullscreen: bool,
    has_selected_diff: bool,
}

impl RightSidebarState {
    fn toggle(&mut self) -> bool {
        if self.inspector_visible {
            self.inspector_visible = false;
            true
        } else if self.on_chat_page {
            self.inspector_visible = true;
            if self.compact_viewport {
                self.sidebar_visible = false;
            }
            true
        } else {
            false
        }
    }

    fn close(&mut self) -> bool {
        if !self.inspector_visible
            && !self.has_selected_agent
            && !self.diff_fullscreen
            && !self.has_selected_diff
        {
            return false;
        }
        self.inspector_visible = false;
        self.has_selected_agent = false;
        self.diff_fullscreen = false;
        self.has_selected_diff = false;
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChatStatusBanner {
    status_text: String,
    show_running_controls: bool,
}

fn should_skip_redundant_session_load(
    session_loading: bool,
    loading_session_id: Option<&str>,
    target_session_id: &str,
) -> bool {
    session_loading && loading_session_id == Some(target_session_id)
}

fn resolve_chat_status_banner(
    session_loading: bool,
    loading_session_id: Option<&str>,
    current_session_id: &str,
    current_running: bool,
    running_sessions: &HashSet<String>,
    active_status_label: &str,
) -> Option<ChatStatusBanner> {
    if session_loading {
        let same_session_reload =
            !current_session_id.is_empty() && loading_session_id == Some(current_session_id);
        let target_running = loading_session_id.is_some_and(|sid| running_sessions.contains(sid));
        if same_session_reload && !current_running && !target_running {
            return None;
        }
        let status_text = if target_running || (same_session_reload && current_running) {
            "正在恢复运行中的任务…".to_string()
        } else {
            "正在加载会话…".to_string()
        };
        return Some(ChatStatusBanner {
            status_text,
            show_running_controls: false,
        });
    }
    if current_running {
        return Some(ChatStatusBanner {
            status_text: active_status_label.to_string(),
            show_running_controls: true,
        });
    }
    None
}
