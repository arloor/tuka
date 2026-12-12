use super::*;
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::state::session_vm::{ArtifactStatus, WorkArtifacts, WorkDocument, todo_progress};
use crate::ui::markdown_view::render_markdown_doc;
use std::cell::RefCell;

#[derive(Default)]
pub(super) struct WorkPanel {
    todos_open: bool,
    selected: Option<String>,
    expanded: HashMap<String, bool>,
    markdown: RefCell<HashMap<String, IncrementalMarkdownDoc>>,
}

#[derive(Clone, Copy)]
pub(crate) enum WorkAction {
    Approve,
    CopyPath,
    Reveal,
    Restore,
    Revise,
    Copy,
    Inspect,
    Select,
    Toggle(bool),
}

pub(crate) type OnWorkAction = Rc<dyn Fn(WorkAction, &str, &mut Window, &mut App)>;

const TODOS_KEY: &str = "todos";

impl TukaApp {
    pub(super) fn exit_plan(&mut self, cx: &mut Context<Self>) {
        let sid = self.current_vm.session_id.clone();
        let id = sid.clone();
        let api = self.api.clone();
        let ticket = self
            .current_vm
            .work_artifacts()
            .pending()
            .and_then(|doc| doc.ticket)
            .unwrap_or_default()
            .to_owned();
        let task = self
            .rt
            .spawn(async move { api.change_work_mode(&id, "auto", &ticket).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.current_vm.session_id != sid {
                    return;
                }
                match result {
                    Ok(Ok(detail)) => {
                        if let Some(event) = detail
                            .events
                            .iter()
                            .rev()
                            .find(|e| e.parts.iter().any(|p| p.part_type == "work_mode"))
                        {
                            this.current_vm.apply_event(event);
                            cx.notify();
                        }
                    }
                    _ => this.set_banner("切换模式失败，请刷新会话或升级服务端", true, cx),
                }
            });
        })
        .detach();
    }
    fn can_review_work(&self) -> bool {
        let sid = &self.current_vm.session_id;
        !sid.is_empty()
            && !self.session_loading
            && !self.current_vm.running
            && !self.running_sessions.contains(sid)
            && !self.pending_questions.contains_key(sid)
            && self.uploading_attachments == 0
            && !self.models_loading
            && self.models_error.is_none()
            && !self.models.is_empty()
    }

    pub(super) fn handle_work_action(
        &mut self,
        action: WorkAction,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let artifacts = self.current_vm.work_artifacts();
        let doc = artifacts.documents.iter().find(|doc| doc.key == key);
        match action {
            WorkAction::Inspect | WorkAction::Select => {
                if doc.is_none() && (key != TODOS_KEY || artifacts.todos.is_none()) {
                    return;
                }
                self.work.selected = Some(key.to_owned());
                if matches!(action, WorkAction::Inspect) {
                    self.selected_agent = None;
                    self.inspector_tab = InspectorTab::Artifacts;
                    self.open_inspector_responsive();
                }
            }
            WorkAction::Restore => {
                let Some(doc) = doc.filter(|d| d.unavailable) else {
                    return;
                };
                let (Some(id), Some(file)) = (doc.artifact_id, doc.file) else {
                    return;
                };
                let (id, file, content) = (id.to_owned(), file.to_owned(), doc.markdown.to_owned());
                let api = self.api.clone();
                let sid = self.current_vm.session_id.clone();
                let task = self
                    .rt
                    .spawn(async move { api.restore_artifact(&sid, &id, &file, &content).await });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |this, cx| match result {
                        Ok(Ok(path)) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(path));
                            this.set_banner("已恢复独立副本并复制路径，原审批不变", false, cx);
                        }
                        _ => this.set_banner("恢复失败，请刷新会话并核对历史正文", true, cx),
                    });
                })
                .detach();
            }
            WorkAction::Reveal => {
                if let Some(path) = doc.and_then(|d| d.file_path) {
                    cx.reveal_path(std::path::Path::new(path));
                }
            }
            WorkAction::CopyPath => {
                let Some(path) = doc.and_then(|d| d.file_path) else {
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(path.to_owned()));
                self.set_banner("已复制文件路径，可粘贴至同一 Tuka 的新会话", false, cx);
            }
            WorkAction::Copy => {
                let Some(doc) = doc else { return };
                cx.write_to_clipboard(ClipboardItem::new_string(doc.markdown.to_owned()));
                self.set_banner("已复制 Markdown", false, cx);
            }
            WorkAction::Toggle(expanded) => {
                self.follow_output = false;
                self.work.expanded.insert(key.to_owned(), expanded);
            }
            WorkAction::Revise | WorkAction::Approve => {
                let Some(doc) = doc.filter(|doc| doc.is_plan()) else {
                    return;
                };
                if matches!(action, WorkAction::Revise) {
                    if let Some(id) = doc.artifact_id {
                        let value = self.composer_input.read(cx).value();
                        let draft = value.strip_prefix("/plan ").unwrap_or(&value);
                        let draft = draft
                            .strip_prefix("@artifact:")
                            .and_then(|s| s.split_once(' '))
                            .map_or(draft, |(_, text)| text);
                        let next = format!("/plan @artifact:{id}:{} {draft}", doc.revision);
                        self.composer_input
                            .update(cx, |s, cx| s.set_value(next, window, cx));
                    }
                    self.follow_output = true;
                    self.timeline_scroll.scroll_to_bottom();
                    self.composer_input.focus_handle(cx).focus(window, cx);
                } else {
                    if !self.can_review_work() {
                        return;
                    }
                    let Some(ticket) = doc.ticket else { return };
                    if doc.status != ArtifactStatus::Pending {
                        return;
                    }
                    let (message, has_note) = {
                        let draft = self.composer_input.read(cx).value();
                        let note = draft.trim();
                        if note.is_empty() {
                            (format!("/approve {ticket}"), false)
                        } else {
                            (format!("/approve {ticket} {note}"), true)
                        }
                    };
                    if has_note {
                        self.composer_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                    }
                    self.dispatch_message_with_attachments(message, Vec::new(), Vec::new(), cx);
                }
            }
        }
        cx.notify();
    }

    fn work_review_actions(
        &self,
        scope: &str,
        key: &str,
        on_action: &OnWorkAction,
        cx: &App,
    ) -> impl IntoElement {
        let has_note = !self.composer_input.read(cx).value().trim().is_empty();
        let disabled = !self.can_review_work();
        h_flex()
            .flex_wrap()
            .gap_1p5()
            .child(
                work_button(
                    scope,
                    key,
                    "approve",
                    if has_note {
                        "附注并批准"
                    } else {
                        "批准并执行"
                    },
                    WorkAction::Approve,
                    on_action,
                )
                .primary()
                .disabled(disabled),
            )
            .child(
                work_button(
                    scope,
                    key,
                    "revise",
                    "提出修改",
                    WorkAction::Revise,
                    on_action,
                )
                .secondary(),
            )
    }

    pub(super) fn plan_review_bar(
        &self,
        doc: &WorkDocument<'_>,
        on_action: &OnWorkAction,
        cx: &App,
    ) -> gpui::AnyElement {
        v_flex()
            .id("plan-review-bar")
            .accessibility_id("tuka.chat.plan_review")
            .role(Role::Region)
            .aria_label("待审方案")
            .w_full()
            .gap_1p5()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().primary.opacity(0.3))
            .bg(cx.theme().primary.opacity(0.07))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_medium()
                            .child(format!("待审方案 · {} v{}", doc.title, doc.revision)),
                    )
                    .child(
                        work_button(
                            "review",
                            &doc.key,
                            "inspect",
                            "侧栏对照",
                            WorkAction::Inspect,
                            on_action,
                        )
                        .ghost(),
                    ),
            )
            .child(self.work_review_actions("review", &doc.key, on_action, cx))
            .into_any_element()
    }

    pub(super) fn composer_todos(
        &self,
        items: &[serde_json::Value],
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let (done, total) = todo_progress(items);
        let current = items
            .iter()
            .find(|item| item["status"] == "in_progress")
            .and_then(|item| item["content"].as_str());
        let label = format!("任务清单 {done}/{total}");
        let arrow = if self.work.todos_open { "▴" } else { "▾" };
        let summary = current.map_or_else(
            || format!("{label} {arrow}"),
            |task| format!("{label} · {task} {arrow}"),
        );
        v_flex()
            .gap_1()
            .w_full()
            .child(
                Button::new("work-todos-toggle")
                    .accessibility_id("tuka.chat.todos.toggle")
                    .accessibility_label(summary.clone())
                    .aria_expanded(self.work.todos_open)
                    .small()
                    .ghost()
                    .w_full()
                    .justify_start()
                    .child(div().min_w_0().truncate().child(summary))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.work.todos_open = !this.work.todos_open;
                        cx.notify();
                    })),
            )
            .when(self.work.todos_open, |panel| {
                panel.child(
                    div()
                        .id("composer-todos-list")
                        .max_h(px(170.))
                        .overflow_y_scroll()
                        .child(render_todos(items, cx)),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_inline_work_document(
        &self,
        doc: &WorkDocument<'_>,
        on_action: &OnWorkAction,
        on_preview_image: &OnPreviewImage,
        cx: &App,
    ) -> gpui::AnyElement {
        let expanded = self.work.expanded.get(&doc.key).copied().unwrap_or(
            doc.status == ArtifactStatus::Pending
                || (!doc.is_plan() && doc.status == ArtifactStatus::Current),
        );
        let scope = "timeline";
        v_flex()
            .id(named_id(format!("artifact:{}", doc.key)))
            .role(Role::Article)
            .aria_label(format!("{} · {}", doc.kind_label(), doc.title))
            .w_full()
            .min_w_0()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary.opacity(0.25))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .child(document_heading(scope, doc, cx)),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1p5()
                            .ml_auto()
                            .child(
                                work_button(
                                    scope,
                                    &doc.key,
                                    "toggle",
                                    if expanded { "折叠" } else { "展开" },
                                    WorkAction::Toggle(!expanded),
                                    on_action,
                                )
                                .ghost()
                                .aria_expanded(expanded),
                            )
                            .child(
                                work_button(
                                    scope,
                                    &doc.key,
                                    "copy",
                                    "复制 Markdown",
                                    WorkAction::Copy,
                                    on_action,
                                )
                                .ghost(),
                            )
                            .when(doc.file_path.is_some(), |row| {
                                row.child(
                                    work_button(
                                        scope,
                                        &doc.key,
                                        "path",
                                        "复制文件路径",
                                        WorkAction::CopyPath,
                                        on_action,
                                    )
                                    .ghost(),
                                )
                            })
                            .when(doc.file_path.is_some(), |row| {
                                row.child(
                                    work_button(
                                        scope,
                                        &doc.key,
                                        "reveal",
                                        "定位文件",
                                        WorkAction::Reveal,
                                        on_action,
                                    )
                                    .ghost(),
                                )
                            })
                            .when_some(doc.source, |row, source| {
                                row.child(format!("导入自 {source}"))
                            })
                            .when(doc.unavailable, |row| {
                                row.child("文件不可用").child(
                                    work_button(
                                        scope,
                                        &doc.key,
                                        "restore",
                                        "恢复副本并复制路径",
                                        WorkAction::Restore,
                                        on_action,
                                    )
                                    .ghost(),
                                )
                            })
                            .when(
                                doc.is_plan()
                                    && doc.artifact_id.is_some()
                                    && !doc.unavailable
                                    && doc.status != ArtifactStatus::Pending,
                                |row| {
                                    row.child(
                                        work_button(
                                            scope,
                                            &doc.key,
                                            "revise",
                                            "基于此版修订",
                                            WorkAction::Revise,
                                            on_action,
                                        )
                                        .ghost(),
                                    )
                                },
                            )
                            .child(
                                work_button(
                                    scope,
                                    &doc.key,
                                    "inspect",
                                    "侧栏对照",
                                    WorkAction::Inspect,
                                    on_action,
                                )
                                .ghost(),
                            ),
                    ),
            )
            .when(expanded, |card| {
                card.child(self.render_work_markdown(scope, doc, on_preview_image, cx))
            })
            .when(doc.status == ArtifactStatus::Pending, |card| {
                card.child(self.work_review_actions(scope, &doc.key, on_action, cx))
            })
            .into_any_element()
    }

    pub(super) fn render_artifacts_tab(
        &self,
        artifacts: &WorkArtifacts<'_>,
        on_action: &OnWorkAction,
        on_preview_image: &OnPreviewImage,
        cx: &App,
    ) -> gpui::AnyElement {
        if artifacts.documents.is_empty() && artifacts.todos.is_none() {
            return div().p_4().text_sm().text_color(cx.theme().muted_foreground)
                .child("当前会话还没有产物。Plan 模式或复杂任务生成的实施方案、任务清单和完工说明会显示在这里。")
                .into_any_element();
        }
        let selected = self.work.selected.as_deref();
        let doc = if selected == Some(TODOS_KEY) && artifacts.todos.is_some() {
            None
        } else {
            artifacts
                .documents
                .iter()
                .find(|doc| Some(doc.key.as_str()) == selected)
                .or_else(|| artifacts.pending())
                .or_else(|| artifacts.documents.first())
        };
        let theme = cx.theme();
        let scope = "inspector";
        let selected_key = doc.map_or(TODOS_KEY, |doc| doc.key.as_str());
        let mut versions = h_flex()
            .id("artifact-versions")
            .role(Role::TabList)
            .aria_label("会话产物列表")
            .w_full()
            .flex_wrap()
            .gap_1p5();
        for item in &artifacts.documents {
            let active = item.key == selected_key;
            let (status_label, status_color) = artifact_status_badge(item.status, theme);
            let dot_color = match item.status {
                ArtifactStatus::Pending | ArtifactStatus::Approved => Some(status_color),
                _ => None,
            };
            let label = format!("{} v{}", item.kind_label(), item.revision);
            let tooltip = format!(
                "{} · {} (v{} · {status_label})",
                item.kind_label(),
                item.title,
                item.revision
            );
            versions = versions.child(self.artifact_selector_pill(
                scope,
                &item.key,
                &label,
                tooltip,
                active,
                item.status == ArtifactStatus::Pending,
                dot_color,
                on_action,
                cx,
            ));
        }
        if let Some(items) = artifacts.todos {
            let (done, total) = todo_progress(items);
            let label = format!("任务清单 {done}/{total}");
            let tooltip = format!("任务清单（已完成 {done}/{total}）");
            versions = versions.child(self.artifact_selector_pill(
                scope,
                TODOS_KEY,
                &label,
                tooltip,
                doc.is_none(),
                false,
                None,
                on_action,
                cx,
            ));
        }
        let mut panel = v_flex().w_full().min_w_0().flex_1().min_h_0().child(
            div()
                .id("artifact-versions-scroll")
                .w_full()
                .flex_shrink_0()
                .max_h(px(120.))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(theme.border.opacity(0.75))
                .child(versions),
        );
        if let Some(doc) = doc {
            panel = panel.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .gap_1p5()
                    .px_3()
                    .py_2p5()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.75))
                    .child(document_heading(scope, doc, cx))
                    .child(
                        h_flex()
                            .when(doc.file_path.is_some(), |row| {
                                row.child(
                                    work_button(
                                        scope,
                                        &doc.key,
                                        "path",
                                        "复制文件路径",
                                        WorkAction::CopyPath,
                                        on_action,
                                    )
                                    .ghost(),
                                )
                            })
                            .child(
                                work_button(
                                    scope,
                                    &doc.key,
                                    "copy",
                                    "复制 Markdown",
                                    WorkAction::Copy,
                                    on_action,
                                )
                                .ghost(),
                            ),
                    ),
            );
        } else if let Some(items) = artifacts.todos {
            let (done, total) = todo_progress(items);
            panel = panel.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2p5()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.75))
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child("任务清单"),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .rounded_sm()
                            .text_xs()
                            .bg(theme.muted)
                            .text_color(theme.muted_foreground)
                            .child(format!("{done}/{total} 已完成")),
                    ),
            );
        }
        panel = panel.child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .min_w_0()
                .px_3()
                .py_3()
                .children(
                    doc.map(|doc| self.render_work_markdown(scope, doc, on_preview_image, cx)),
                )
                .children(
                    artifacts
                        .todos
                        .filter(|_| doc.is_none())
                        .map(|items| render_todos(items, cx)),
                )
                .overflow_y_scrollbar()
                .id(named_id(format!("inspector:artifact-body:{selected_key}"))),
        );
        if let Some(doc) = doc.filter(|doc| doc.status == ArtifactStatus::Pending) {
            panel = panel.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .p_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(self.work_review_actions(scope, &doc.key, on_action, cx)),
            );
        }
        panel.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn artifact_selector_pill(
        &self,
        scope: &str,
        key: &str,
        label: &str,
        tooltip: String,
        active: bool,
        pending: bool,
        dot_color: Option<gpui::Hsla>,
        on_action: &OnWorkAction,
        cx: &App,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let card_border = crate::ui::theme::subtle_card_border(self.is_dark);
        let active_bg = theme.popover;
        let inactive_bg = theme.accent.opacity(if self.is_dark { 0.35 } else { 0.55 });
        let hover_bg = if active {
            active_bg
        } else {
            theme.popover.opacity(if self.is_dark { 0.5 } else { 0.8 })
        };
        let border_color = if active {
            if pending {
                theme.primary.opacity(0.45)
            } else {
                card_border
            }
        } else {
            theme.transparent
        };
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let on_action = on_action.clone();
        let key_owned = key.to_owned();

        let mut pill = h_flex()
            .id(named_id(format!("{scope}:{key}:select")))
            .role(Role::Tab)
            .aria_label(tooltip.clone())
            .aria_selected(active)
            .cursor_pointer()
            .flex_shrink_0()
            .items_center()
            .gap_1p5()
            .px_2()
            .py_1()
            .rounded(px(7.))
            .border_1()
            .border_color(border_color)
            .bg(if active { active_bg } else { inactive_bg })
            .text_xs()
            .font_weight(if active {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .text_color(if active { fg } else { muted_fg })
            .hover(move |s| s.bg(hover_bg).text_color(fg))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(move |_, window, cx| on_action(WorkAction::Select, &key_owned, window, cx))
            .when_some(dot_color, |row, color| {
                row.child(div().size(px(6.)).rounded_full().bg(color).flex_shrink_0())
            })
            .child(label.to_owned());
        if active {
            pill = pill.shadow_xs();
        }
        pill
    }

    fn render_work_markdown(
        &self,
        scope: &str,
        doc: &WorkDocument<'_>,
        on_preview_image: &OnPreviewImage,
        cx: &App,
    ) -> gpui::AnyElement {
        let mut docs = self.work.markdown.borrow_mut();
        let parsed = docs
            .entry(doc.key.clone())
            .or_insert_with(|| IncrementalMarkdownDoc::from_complete(doc.markdown));
        if parsed.raw_text() != doc.markdown {
            *parsed = IncrementalMarkdownDoc::from_complete(doc.markdown);
        }
        let root = self
            .current_vm
            .workspace_roots
            .first()
            .unwrap_or(&self.settings.workspace_dir);
        gpui::image_cache(self.session_image_cache.clone())
            .child(render_markdown_doc(
                &format!("{scope}:{}", doc.key),
                parsed,
                root,
                &self.api,
                Some(on_preview_image),
                cx,
            ))
            .into_any_element()
    }
}

impl WorkDocument<'_> {
    fn kind_label(&self) -> &'static str {
        if self.is_plan() {
            "实施方案"
        } else {
            "完工说明"
        }
    }
}

fn artifact_status_badge(
    status: ArtifactStatus,
    theme: &gpui_component::Theme,
) -> (&'static str, gpui::Hsla) {
    match status {
        ArtifactStatus::Pending => ("待审阅", theme.primary),
        ArtifactStatus::Approved => ("已批准", theme.success),
        ArtifactStatus::Kept => ("已保留", theme.muted_foreground),
        ArtifactStatus::Historical => ("历史版本", theme.muted_foreground),
        ArtifactStatus::Current => ("当前版本", theme.muted_foreground),
    }
}

fn document_heading(scope: &str, doc: &WorkDocument<'_>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let (status, color) = artifact_status_badge(doc.status, theme);
    h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .gap_1p5()
        .child(
            Icon::new(if doc.is_plan() {
                IconName::FileText
            } else {
                IconName::FilePen
            })
            .small(),
        )
        .child(
            div()
                .id(named_id(format!("{scope}:{}:title", doc.key)))
                .role(Role::Heading)
                .min_w_0()
                .text_sm()
                .font_semibold()
                .child(format!("{} · {}", doc.kind_label(), doc.title)),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format!("v{}", doc.revision)),
        )
        .child(
            div()
                .px_1p5()
                .rounded_sm()
                .text_xs()
                .bg(color.opacity(0.12))
                .text_color(color)
                .child(status),
        )
}

fn work_button(
    scope: &str,
    key: &str,
    id: &str,
    label: &str,
    action: WorkAction,
    on_action: &OnWorkAction,
) -> Button {
    let on_action = on_action.clone();
    let key = key.to_owned();
    Button::new(named_id(format!("{scope}:{key}:{id}")))
        .small()
        .flex_shrink_0()
        .label(label.to_owned())
        .accessibility_label(label.to_owned())
        .on_click(move |_, window, cx| on_action(action, &key, window, cx))
}

fn render_todos(items: &[serde_json::Value], cx: &App) -> impl IntoElement {
    let mut list = v_flex()
        .gap_1()
        .w_full()
        .text_sm()
        .text_color(cx.theme().muted_foreground);
    for item in items {
        let mark = match item["status"].as_str() {
            Some("completed") => "✓",
            Some("in_progress") => "◉",
            Some("blocked") => "阻塞",
            Some("cancelled") => "取消",
            _ => "○",
        };
        let content = item["content"].as_str().unwrap_or("");
        let reason = item["reason"].as_str().unwrap_or("");
        list = list.child(div().child(if reason.is_empty() {
            format!("{mark}  {content}")
        } else {
            format!("{mark}  {content} · {reason}")
        }));
    }
    list
}
