use crate::api::client::ApiClient;
use crate::markdown::incremental::{
    CellAlign, CodeTokenKind, IncrementalMarkdownDoc, InlineSpan, MdBlock,
};
use crate::ui::a11y::{a11y_label_with, a11y_status, is_activation_key, named_id};
use crate::ui::app_shell::{copy_button, copy_button_lazy};
use crate::ui::image_cache::{fit_inline_box, lookup_image_dimensions};
use crate::ui::image_viewer::{ImagePreviewItem, OnPreviewImage, resolve_markdown_image_source};
use crate::ui::mermaid;
use crate::ui::selectable_text::{SelectableRichText, selectable_text};
use crate::ui::theme::typography;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, FontStyle, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement,
    MouseButton, Orientation, ParentElement as _, Pixels, RenderOnce, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, StrikethroughStyle, Styled, UnderlineStyle,
    Window, div, px,
};
use gpui::{StyledImage as _, img};
use gpui_base::GlobalState;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme, Icon, Sizable as _, StyledExt, h_flex, v_flex};
use gpui_kit_assets::IconName;
use reqwest::Url;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
    Hunk,
    Meta,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

/// Computes a clean inline diff between `old_str` and `new_str` by trimming
/// shared prefix and suffix lines while keeping up to 2 context lines around edits.
/// Returns `(lines, added_count, removed_count)`.
pub fn build_inline_diff_lines(old_str: &str, new_str: &str) -> (Vec<DiffLine>, usize, usize) {
    let old_lines: Vec<&str> = old_str.lines().collect();
    let new_lines: Vec<&str> = new_str.lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    let removed = old_mid.len();
    let added = new_mid.len();

    let mut out = Vec::new();
    let ctx_before_start = prefix.saturating_sub(2);
    for line in &old_lines[ctx_before_start..prefix] {
        out.push(DiffLine {
            kind: DiffLineKind::Context,
            text: format!("  {}", expand_tabs(line)),
        });
    }
    for line in old_mid {
        out.push(DiffLine {
            kind: DiffLineKind::Removed,
            text: format!("- {}", expand_tabs(line)),
        });
    }
    for line in new_mid {
        out.push(DiffLine {
            kind: DiffLineKind::Added,
            text: format!("+ {}", expand_tabs(line)),
        });
    }
    let ctx_after_end = (old_lines.len() - suffix + 2).min(old_lines.len());
    for line in &old_lines[old_lines.len() - suffix..ctx_after_end] {
        out.push(DiffLine {
            kind: DiffLineKind::Context,
            text: format!("  {}", expand_tabs(line)),
        });
    }
    (out, added, removed)
}

fn expand_tabs(s: &str) -> String {
    if s.contains('\t') {
        s.replace('\t', "    ")
    } else {
        s.to_string()
    }
}

/// Patch bodies have no unified-diff file headers: even `+++ ` is added text.
pub fn patch_diff_lines(body: &str, limit: usize) -> Vec<DiffLine> {
    body.lines()
        .filter(|line| line.trim_end() != "*** End of File")
        .take(limit)
        .map(|line| {
            let (kind, text) = if let Some(s) = line.strip_prefix('+') {
                (DiffLineKind::Added, format!("+ {s}"))
            } else if let Some(s) = line.strip_prefix('-') {
                (DiffLineKind::Removed, format!("- {s}"))
            } else if line.starts_with("@@") {
                (DiffLineKind::Hunk, line.to_string())
            } else {
                (DiffLineKind::Context, format!(" {line}"))
            };
            let text = if text.contains('\t') {
                expand_tabs(&text)
            } else {
                text
            };
            DiffLine { kind, text }
        })
        .collect()
}

/// Parses standard unified diff text (`git diff` or ```diff blocks) into styled diff lines.
pub fn parse_unified_diff_lines(diff_text: &str) -> Vec<DiffLine> {
    diff_text
        .lines()
        .map(|line| {
            let kind = if line.starts_with("@@") {
                DiffLineKind::Hunk
            } else if line.starts_with("diff --git")
                || line.starts_with("index ")
                || line.starts_with("--- ")
                || line.starts_with("+++ ")
            {
                DiffLineKind::Meta
            } else if line.starts_with('+') {
                DiffLineKind::Added
            } else if line.starts_with('-') {
                DiffLineKind::Removed
            } else {
                DiffLineKind::Context
            };
            DiffLine {
                kind,
                text: expand_tabs(line),
            }
        })
        .collect()
}

/// Renders a list of classified `DiffLine` rows with high-contrast green/red/hunk highlights.
pub fn render_diff_lines(
    id: SharedString,
    shown: &[DiffLine],
    total: usize,
    added_count: usize,
    removed_count: usize,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let hidden = total.saturating_sub(shown.len());
    let summary =
        format!("代码差异，共 {total} 行，新增 {added_count} 行，删除 {removed_count} 行");
    let shown_text = shown
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let mut body = v_flex()
        .id(named_id(id.clone()))
        .role(Role::Code)
        .aria_label(summary)
        .aria_value(shown_text)
        .w_full()
        .overflow_x_scroll()
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .line_height(px(18.));

    for (line_idx, line) in shown.iter().enumerate() {
        let (bg, fg) = match line.kind {
            DiffLineKind::Added => (theme.success.opacity(0.14), theme.success),
            DiffLineKind::Removed => (theme.danger.opacity(0.14), theme.danger),
            DiffLineKind::Hunk => (theme.info.opacity(0.12), theme.info),
            DiffLineKind::Meta => (theme.secondary.opacity(0.6), theme.muted_foreground),
            DiffLineKind::Context => (theme.transparent, theme.foreground.opacity(0.85)),
        };
        let display = if line.text.is_empty() {
            " ".to_string()
        } else {
            line.text.clone()
        };
        body = body.child(
            div()
                .w_full()
                .px_3()
                .py_px()
                .bg(bg)
                .text_color(fg)
                .whitespace_nowrap()
                .child(selectable_text(
                    named_id(format!("{id}:line:{line_idx}")),
                    display,
                )),
        );
    }

    if hidden > 0 {
        let hidden_text = format!("… 其余 {hidden} 行（点击展开查看完整 Diff）");
        body = body.child(
            a11y_status(
                named_id(format!("{id}:hidden")),
                format!("已折叠其余 {hidden} 行差异，点击展开查看完整 Diff"),
                hidden_text,
            )
            .w_full()
            .px_3()
            .py_1()
            .bg(theme.secondary.opacity(0.4))
            .text_color(theme.muted_foreground),
        );
    }

    body.into_any_element()
}

/// Renders raw unified diff text with syntax-aware line colors.
pub fn render_unified_diff_view(
    id: SharedString,
    diff_text: &str,
    max_lines: Option<usize>,
    cx: &App,
) -> AnyElement {
    let lines = parse_unified_diff_lines(diff_text);
    let shown = &lines[..lines.len().min(max_lines.unwrap_or(usize::MAX))];
    let added = lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Added)
        .count();
    let removed = lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Removed)
        .count();
    render_diff_lines(id, shown, lines.len(), added, removed, cx)
}

/// Renders an `IncrementalMarkdownDoc` block-by-block.
/// Committed blocks are keyed stably by index so streaming appends to the tail
/// do not invalidate earlier rendered blocks.
pub fn render_markdown_doc(
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    render_markdown_doc_styled(
        turn_key,
        doc,
        workspace_root,
        api,
        false,
        on_preview_image,
        cx,
    )
}

/// Renders a compact Markdown document (smaller typography & tighter spacing)
/// suitable for thinking panels and subagent detail drawers.
pub fn render_compact_markdown_doc(
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    render_markdown_doc_styled(
        turn_key,
        doc,
        workspace_root,
        api,
        true,
        on_preview_image,
        cx,
    )
}

fn render_markdown_doc_styled(
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    api: &ApiClient,
    compact: bool,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    let mut container = v_flex()
        .id(named_id(format!("{turn_key}:md")))
        .role(Role::Document)
        .aria_label("回复内容")
        .gap(if compact { px(6.5) } else { px(10.5) })
        .w_full()
        .min_w_0();
    for (idx, block) in doc.committed_blocks().iter().enumerate() {
        let block_id = SharedString::from(format!("{turn_key}:c:{idx}"));
        container = container.child(render_block(
            block_id,
            block,
            workspace_root,
            api,
            compact,
            on_preview_image,
            false,
            cx,
        ));
    }
    let tail = doc.tail_blocks();
    let open_fence = doc.has_open_fence();
    for (idx, block) in tail.iter().enumerate() {
        let block_id = SharedString::from(format!("{turn_key}:t:{idx}"));
        container = container.child(render_block(
            block_id,
            block,
            workspace_root,
            api,
            compact,
            on_preview_image,
            open_fence && idx + 1 == tail.len(),
            cx,
        ));
    }
    container.into_any_element()
}

pub(crate) fn inline_spans_plain_text(spans: &[InlineSpan]) -> String {
    let mut out = String::new();
    for span in spans {
        match span {
            InlineSpan::Text(t)
            | InlineSpan::Strong(t)
            | InlineSpan::Emphasis(t)
            | InlineSpan::Strikethrough(t)
            | InlineSpan::Code(t) => out.push_str(t),
            InlineSpan::Link { label, url } => {
                if label.is_empty() {
                    out.push_str(url);
                } else {
                    out.push_str(label);
                }
            }
            InlineSpan::Image { alt, url } => {
                if alt.is_empty() {
                    out.push_str(url);
                } else {
                    out.push_str(alt);
                }
            }
            InlineSpan::LineBreak => out.push('\n'),
        }
    }
    out
}

fn render_block(
    id: SharedString,
    block: &MdBlock,
    workspace_root: &str,
    api: &ApiClient,
    compact: bool,
    on_preview_image: Option<&OnPreviewImage>,
    open_fence: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let body_size = if compact {
        typography::COMPACT_BODY
    } else {
        typography::BODY
    };
    let body_line_height = if compact {
        typography::COMPACT_LINE_HEIGHT
    } else {
        typography::BODY_LINE_HEIGHT
    };
    match block {
        MdBlock::Heading { level, spans } => {
            let text_size = if compact {
                match level {
                    1 => typography::COMPACT_H1,
                    2 => typography::COMPACT_H2,
                    _ => typography::COMPACT_H3,
                }
            } else {
                match level {
                    1 => typography::HEADING_1,
                    2 => typography::HEADING_2,
                    3 => typography::HEADING_3,
                    _ => typography::HEADING_4,
                }
            };
            let top_pad = if compact {
                px(3.5)
            } else if *level <= 2 {
                px(8.)
            } else {
                px(5.)
            };
            let heading_label = inline_spans_plain_text(spans);
            let has_interactive_or_media = spans
                .iter()
                .any(|s| matches!(s, InlineSpan::Link { .. } | InlineSpan::Image { .. }));
            div()
                .id(named_id(id.clone()))
                .role(Role::Heading)
                .aria_level((*level).clamp(1, 6) as usize)
                .aria_label(heading_label)
                .text_size(text_size)
                .font_semibold()
                .text_color(theme.foreground)
                .pt(top_pad)
                .child(render_inline_spans(
                    &id,
                    spans,
                    has_interactive_or_media,
                    workspace_root,
                    api,
                    on_preview_image,
                    cx,
                ))
                .into_any_element()
        }
        MdBlock::Paragraph { spans } => div()
            .id(named_id(id.clone()))
            .role(Role::Paragraph)
            .w_full()
            .min_w_0()
            .text_size(body_size)
            .line_height(body_line_height)
            .text_color(theme.foreground)
            .child(render_inline_spans(
                &id,
                spans,
                true,
                workspace_root,
                api,
                on_preview_image,
                cx,
            ))
            .into_any_element(),
        MdBlock::BlockQuote { blocks } => v_flex()
            .id(named_id(id.clone()))
            .role(Role::Blockquote)
            .w_full()
            .min_w_0()
            .pl_3()
            .py_1()
            .border_l_2()
            .border_color(theme.primary.opacity(0.6))
            .bg(theme.secondary.opacity(0.25))
            .rounded_r_sm()
            .text_size(body_size)
            .line_height(body_line_height)
            .text_color(theme.muted_foreground)
            .children(blocks.iter().enumerate().map(|(index, block)| {
                render_block(
                    format!("{id}:quote:{index}").into(),
                    block,
                    workspace_root,
                    api,
                    compact,
                    on_preview_image,
                    open_fence && index + 1 == blocks.len(),
                    cx,
                )
            }))
            .into_any_element(),
        MdBlock::CodeBlock {
            language,
            code,
            line_count,
            tokens,
            source_hash,
        } => CodeBlockCard {
            id,
            language: language.clone(),
            code: code.clone(),
            line_count: *line_count,
            tokens: tokens.clone(),
            source_hash: source_hash.clone(),
            open_fence,
            on_preview_image: on_preview_image.cloned(),
        }
        .into_any_element(),
        MdBlock::List { start, items } => {
            let item_count = items.len();
            let mut list = v_flex()
                .id(named_id(id.clone()))
                .role(Role::List)
                .aria_label(if start.is_some() {
                    "有序列表"
                } else {
                    "无序列表"
                })
                .gap_1p5()
                .pl_1();
            for (i, item) in items.iter().enumerate() {
                let bullet = if let Some(start) = start {
                    format!("{}.", start.saturating_add(i as u64))
                } else {
                    "•".to_string()
                };
                let item_id = format!("{id}:li:{i}");
                list = list.child(
                    h_flex()
                        .id(named_id(item_id.clone()))
                        .role(Role::ListItem)
                        .aria_position_in_set(i + 1)
                        .aria_size_of_set(item_count)
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .gap_1p5()
                        .text_size(body_size)
                        .line_height(body_line_height)
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground)
                                .min_w(if start.is_some() { px(18.) } else { px(12.) })
                                .child(bullet),
                        )
                        .child(v_flex().flex_1().min_w_0().gap_1().children(
                            item.iter().enumerate().map(|(index, block)| {
                                render_block(
                                    format!("{item_id}:{index}").into(),
                                    block,
                                    workspace_root,
                                    api,
                                    compact,
                                    on_preview_image,
                                    open_fence && i + 1 == items.len() && index + 1 == item.len(),
                                    cx,
                                )
                            }),
                        )),
                );
            }
            list.into_any_element()
        }
        MdBlock::Table {
            headers,
            alignments,
            rows,
            col_weights,
        } => render_native_table(
            id,
            headers,
            alignments,
            rows,
            col_weights,
            workspace_root,
            api,
            compact,
            on_preview_image,
            cx,
        ),
        MdBlock::ThematicBreak => div()
            .id(named_id(id))
            .role(Role::Splitter)
            .aria_orientation(Orientation::Horizontal)
            .aria_label("分隔线")
            .w_full()
            .h(px(1.))
            .my_2()
            .bg(theme.border)
            .into_any_element(),
    }
}

fn escape_table_cell_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '|' => out.push_str("\\|"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("<br>");
            }
            '\n' => out.push_str("<br>"),
            '\t' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

fn longest_backtick_run(text: &str) -> usize {
    let mut max_run = 0usize;
    let mut current = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            current += 1;
            max_run = max_run.max(current);
        } else {
            current = 0;
        }
    }
    max_run
}

fn inline_spans_to_markdown_cell(spans: &[InlineSpan]) -> String {
    let mut out = String::new();
    for span in spans {
        match span {
            InlineSpan::Text(t) => out.push_str(&escape_table_cell_text(t)),
            InlineSpan::Strong(t) => {
                if !t.is_empty() {
                    out.push_str("**");
                    out.push_str(&escape_table_cell_text(t));
                    out.push_str("**");
                }
            }
            InlineSpan::Emphasis(t) => {
                if !t.is_empty() {
                    out.push('*');
                    out.push_str(&escape_table_cell_text(t));
                    out.push('*');
                }
            }
            InlineSpan::Strikethrough(t) => {
                if !t.is_empty() {
                    out.push_str("~~");
                    out.push_str(&escape_table_cell_text(t));
                    out.push_str("~~");
                }
            }
            InlineSpan::Code(t) => {
                let escaped = escape_table_cell_text(t);
                let fence = "`".repeat(longest_backtick_run(&escaped) + 1);
                let needs_pad = escaped.starts_with('`')
                    || escaped.ends_with('`')
                    || (escaped.starts_with(' ')
                        && escaped.ends_with(' ')
                        && !escaped.trim().is_empty());
                out.push_str(&fence);
                if needs_pad {
                    out.push(' ');
                }
                out.push_str(&escaped);
                if needs_pad {
                    out.push(' ');
                }
                out.push_str(&fence);
            }
            InlineSpan::Link { label, url } => {
                let raw_label = if label.is_empty() { url } else { label };
                let safe_label = escape_table_cell_text(raw_label).replace(']', "\\]");
                let safe_url = escape_table_cell_text(url);
                out.push('[');
                out.push_str(&safe_label);
                out.push_str("](");
                out.push_str(&safe_url);
                out.push(')');
            }
            InlineSpan::Image { alt, url } => {
                let safe_alt = escape_table_cell_text(alt).replace(']', "\\]");
                let safe_url = escape_table_cell_text(url);
                out.push_str("![");
                out.push_str(&safe_alt);
                out.push_str("](");
                out.push_str(&safe_url);
                out.push(')');
            }
            InlineSpan::LineBreak => out.push_str("<br>"),
        }
    }
    out.trim().to_string()
}

pub(crate) fn format_table_as_markdown(
    headers: &[Vec<InlineSpan>],
    alignments: &[CellAlign],
    rows: &[Vec<Vec<InlineSpan>>],
) -> String {
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return String::new();
    }

    let format_row = |cells: &[Vec<InlineSpan>]| -> String {
        let mut line = String::from("| ");
        for col in 0..col_count {
            if col > 0 {
                line.push_str(" | ");
            }
            let spans = cells.get(col).map(Vec::as_slice).unwrap_or_default();
            line.push_str(&inline_spans_to_markdown_cell(spans));
        }
        line.push_str(" |");
        line
    };

    let mut lines = Vec::with_capacity(rows.len() + 2);
    lines.push(format_row(headers));

    let mut delimiter = String::from("| ");
    for col in 0..col_count {
        if col > 0 {
            delimiter.push_str(" | ");
        }
        let marker = match alignments.get(col).copied().unwrap_or(CellAlign::Left) {
            CellAlign::Left => "---",
            CellAlign::Center => ":---:",
            CellAlign::Right => "---:",
        };
        delimiter.push_str(marker);
    }
    delimiter.push_str(" |");
    lines.push(delimiter);

    for row in rows {
        lines.push(format_row(row));
    }

    lines.join("\n")
}

/// Renders a standard GFM pipe table as a native GPUI grid table component.
#[allow(clippy::too_many_arguments)]
fn render_native_table(
    id: SharedString,
    headers: &Arc<[Vec<InlineSpan>]>,
    alignments: &Arc<[CellAlign]>,
    rows: &Arc<[Vec<Vec<InlineSpan>>]>,
    col_weights: &Arc<[f32]>,
    workspace_root: &str,
    api: &ApiClient,
    compact: bool,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let raw_col_count = headers
        .len()
        .max(rows.iter().map(|r| r.len()).max().unwrap_or(0));
    let col_count = raw_col_count.max(1);
    let has_header = !headers.is_empty();
    let total_rows = rows.len() + usize::from(has_header);
    let has_copy = raw_col_count > 0;
    let copy_id = SharedString::from(format!("{id}:copy"));
    let copy_inset = if compact { px(4.) } else { px(6.) };
    let copy_reserved_right = if compact { px(34.) } else { px(40.) };

    // In compact panels (e.g. right-side subagent drawer), let up to 4 columns fit the
    // viewport naturally without clipping the trailing column, and only force horizontal
    // scroll when there are truly many columns.
    let min_table_width = if compact {
        if col_count <= 4 {
            px(0.)
        } else {
            px(76. * col_count as f32)
        }
    } else if col_count <= 4 {
        px(0.)
    } else {
        px(96. * col_count as f32)
    };
    let cell_px = if compact { px(7.) } else { px(11.) };
    let cell_py = if compact { px(6.5) } else { px(8.5) };
    let cell_text_size = if compact {
        typography::COMPACT_TABLE_CELL
    } else {
        typography::TABLE_CELL
    };
    let cell_line_h = if compact {
        typography::COMPACT_TABLE_LINE_HEIGHT
    } else {
        typography::TABLE_LINE_HEIGHT
    };

    let mut table = v_flex()
        .id(named_id(id.clone()))
        .role(Role::Table)
        .aria_label("数据表格")
        .aria_row_count(total_rows)
        .aria_column_count(col_count)
        .w_full()
        .min_w(min_table_width);

    if has_header {
        let mut header_row = h_flex()
            .id(named_id(format!("{id}:thead")))
            .role(Role::Row)
            .aria_row_index(1)
            .w_full()
            .bg(theme.sidebar)
            .border_b_1()
            .border_color(theme.border);
        for col in 0..col_count {
            let spans = headers.get(col).map(Vec::as_slice).unwrap_or_default();
            let cell_id = format!("{id}:th:{col}");
            let weight = col_weights[col];
            let is_last_col = col + 1 == col_count;
            let reserve_copy_space = is_last_col && has_copy;
            let min_col_w = if reserve_copy_space {
                px(if compact { 68. } else { 88. })
            } else {
                px(if compact { 44. } else { 64. })
            };
            let cell = aligned_cell(alignments.get(col).copied().unwrap_or(CellAlign::Left))
                .id(named_id(format!("{id}:th:{col}")))
                .role(Role::ColumnHeader)
                .aria_row_index(1)
                .aria_column_index(col + 1)
                .flex_basis(px(0.))
                .flex_grow(weight)
                .flex_shrink(1.0)
                .min_w(min_col_w)
                .pl(cell_px)
                .pr(if reserve_copy_space {
                    copy_reserved_right
                } else {
                    cell_px
                })
                .py(cell_py)
                .line_height(cell_line_h)
                .text_size(cell_text_size)
                .font_semibold()
                .text_color(theme.muted_foreground)
                .overflow_hidden()
                .child(render_inline_spans(
                    &cell_id,
                    spans,
                    true,
                    workspace_root,
                    api,
                    on_preview_image,
                    cx,
                ));
            header_row = header_row.child(cell);
        }
        table = table.child(header_row);
    }

    let row_count = rows.len();
    for (row_idx, row) in rows.iter().enumerate() {
        let aria_row = row_idx + 1 + usize::from(has_header);
        let is_last = row_idx + 1 == row_count;
        let mut r = h_flex()
            .id(named_id(format!("{id}:tr:{row_idx}")))
            .role(Role::Row)
            .aria_row_index(aria_row)
            .w_full()
            .bg(if row_idx % 2 == 1 {
                theme.muted.opacity(0.45)
            } else {
                theme.background
            });
        if !is_last {
            r = r.border_b_1().border_color(theme.border.opacity(0.75));
        }
        for col in 0..col_count {
            let spans = row.get(col).map(Vec::as_slice).unwrap_or_default();
            let weight = col_weights[col];
            let cell_id = format!("{id}:td:{row_idx}:{col}");
            let is_last_col = col + 1 == col_count;
            let reserve_copy_space = !has_header && row_idx == 0 && is_last_col && has_copy;
            let min_col_w = if is_last_col && has_copy {
                px(if compact { 68. } else { 88. })
            } else {
                px(if compact { 44. } else { 64. })
            };
            let cell = aligned_cell(alignments.get(col).copied().unwrap_or(CellAlign::Left))
                .id(named_id(format!("{id}:td:{row_idx}:{col}")))
                .role(Role::Cell)
                .aria_row_index(aria_row)
                .aria_column_index(col + 1)
                .flex_basis(px(0.))
                .flex_grow(weight)
                .flex_shrink(1.0)
                .min_w(min_col_w)
                .pl(cell_px)
                .pr(if reserve_copy_space {
                    copy_reserved_right
                } else {
                    cell_px
                })
                .py(cell_py)
                .line_height(cell_line_h)
                .text_size(cell_text_size)
                .text_color(theme.foreground)
                .overflow_hidden()
                .child(render_inline_spans(
                    &cell_id,
                    spans,
                    true,
                    workspace_root,
                    api,
                    on_preview_image,
                    cx,
                ));
            r = r.child(cell);
        }
        table = table.child(r);
    }

    let mut wrapper = div()
        .id(named_id(format!("{id}:wrap")))
        .relative()
        .w_full()
        .min_w_0()
        .rounded(px(10.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .overflow_hidden()
        .child(HorizontalViewport {
            id: id.clone(),
            content: table.into_any_element(),
        });

    if has_copy {
        let headers_for_copy = headers.clone();
        let alignments_for_copy = alignments.clone();
        let rows_for_copy = rows.clone();
        wrapper = wrapper.child(
            div()
                .id(named_id(format!("{id}:copy-wrap")))
                .absolute()
                .top(copy_inset)
                .right(copy_inset)
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border.opacity(0.8))
                .bg(theme.sidebar.opacity(0.92))
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    GlobalState::suppress_text_selection(cx);
                    cx.stop_propagation();
                })
                .child(
                    copy_button_lazy(
                        copy_id,
                        move || {
                            format_table_as_markdown(
                                &headers_for_copy,
                                &alignments_for_copy,
                                &rows_for_copy,
                            )
                        },
                        "复制表格",
                        None,
                        cx,
                    )
                    .accessibility_id(format!("tuka.md.{id}.copy")),
                ),
        );
    }

    wrapper.into_any_element()
}

#[derive(IntoElement)]
struct CodeBlockCard {
    id: SharedString,
    language: String,
    code: SharedString,
    line_count: usize,
    tokens: Arc<[(Range<usize>, CodeTokenKind)]>,
    source_hash: Option<SharedString>,
    open_fence: bool,
    on_preview_image: Option<OnPreviewImage>,
}

impl RenderOnce for CodeBlockCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            language,
            code,
            line_count,
            tokens,
            source_hash,
            ..
        } = self;
        let lang_lower = language.trim().to_ascii_lowercase();
        let lang_label = if lang_lower == "mermaid" {
            "mermaid".to_owned()
        } else if lang_lower.is_empty() {
            "code".to_string()
        } else {
            language.clone()
        };
        let is_mermaid = lang_lower == "mermaid";
        let streaming = is_mermaid && self.open_fence;
        let mode = (is_mermaid && !streaming).then(|| {
            window.use_keyed_state(named_id(format!("{id}:mermaid-mode")), cx, |_, _| false)
        });
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let diagram = (is_mermaid && !streaming).then(|| match source_hash.as_deref() {
            Some(hash) => mermaid::register_mermaid_diagram_with_hash(&code, hash, theme),
            None => mermaid::register_mermaid_diagram(&code, theme),
        });
        let compile_error = diagram
            .as_ref()
            .and_then(|diagram| diagram.compile_error.clone());
        let show_source = mode.as_ref().is_some_and(|mode| *mode.read(cx));
        let show_diagram = diagram.is_some() && !show_source && compile_error.is_none();
        let preview_item = diagram.filter(|_| show_diagram).map(|preview| ImagePreviewItem {
            key: format!("{id}:mermaid"),
            source: gpui::ImageSource::Resource(preview.resource),
            title: "Mermaid 图表".into(),
            open_target: None,
        });
        let mut actions = h_flex().items_center().gap_1();
        if let Some(mode) = mode.filter(|_| compile_error.is_none()) {
            actions = actions.child(
                div()
                    .id(named_id(format!("{id}:mermaid-toggle-wrap")))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                    })
                    .child(
                        Button::new(named_id(format!("{id}:mermaid-toggle")))
                            .xsmall()
                            .ghost()
                            .label(if show_source { "图表" } else { "源码" })
                            .on_click(move |_, _, cx| {
                                mode.update(cx, |show_source, cx| {
                                    *show_source = !*show_source;
                                    cx.notify();
                                });
                            }),
                    ),
            );
        }
        if let (Some(item), Some(cb)) = (preview_item.as_ref(), self.on_preview_image.as_ref()) {
            let cb_down = cb.clone();
            let source_down = item.source.clone();
            let cb_click = cb.clone();
            let key_click = item.key.clone();
            let item_click = item.clone();
            actions = actions.child(
                div()
                    .id(named_id(format!("{id}:mermaid-zoom-wrap")))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                        cb_down.prewarm(source_down.clone(), cx);
                    })
                    .child(
                        Button::new(named_id(format!("{id}:mermaid-zoom")))
                            .xsmall()
                            .ghost()
                            .label("放大")
                            .tooltip("查看大图")
                            .accessibility_label("放大查看 Mermaid 图表")
                            .on_click(move |_, _, cx| {
                                cb_click.open(key_click.clone(), item_click.clone(), cx);
                            }),
                    ),
            );
        }
        let is_diff = matches!(lang_lower.as_str(), "diff" | "patch");
        let is_shell = matches!(
            lang_lower.as_str(),
            "sh" | "bash" | "zsh" | "shell" | "console"
        );
        let icon_name = if is_mermaid {
            IconName::Network
        } else if is_diff {
            IconName::FileDiff
        } else if is_shell {
            IconName::Terminal
        } else {
            IconName::Code
        };
        let copy_id = SharedString::from(format!("{id}:copy"));
        let body_id = SharedString::from(format!("{id}:body"));

        let code_body = if let Some(item) = preview_item {
            div()
                .w_full()
                .flex()
                .justify_center()
                .p_3()
                .bg(theme.background)
                .child(render_image_frame(
                    item,
                    "Mermaid 图表".into(),
                    "Mermaid 图表加载失败".into(),
                    px(560.),
                    false,
                    self.on_preview_image.as_ref(),
                    cx,
                ))
                .into_any_element()
        } else if is_diff {
            render_unified_diff_view(body_id, code.as_ref(), None, cx)
        } else {
            let code_sel_id = format!("{body_id}:sel");
            let highlights = tokens.iter().map(|(range, kind)| {
                let color = match kind {
                    CodeTokenKind::Comment => theme.muted_foreground,
                    CodeTokenKind::String => theme.success,
                    CodeTokenKind::Keyword => theme.link,
                    CodeTokenKind::Number => theme.warning,
                };
                (
                    range.clone(),
                    HighlightStyle {
                        color: Some(color),
                        ..Default::default()
                    },
                )
            });
            HorizontalViewport {
                id: body_id.clone(),
                content: div()
                    .id(named_id(body_id))
                    .role(Role::Label)
                    .aria_label(code.clone())
                    .px_3p5()
                    .py_2p5()
                    .text_size(typography::CODE)
                    .line_height(typography::CODE_LINE_HEIGHT)
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.foreground)
                    .whitespace_nowrap()
                    .child(
                        SelectableRichText::new(named_id(code_sel_id), code.clone())
                            .with_highlights(highlights),
                    )
                    .into_any_element(),
            }
            .into_any_element()
        };

        let code_header_text = if line_count > 1 {
            format!("{lang_label} · {line_count} 行")
        } else {
            lang_label.clone()
        };
        let card_border = crate::ui::theme::subtle_card_border(is_dark);

        v_flex()
            .id(named_id(id.clone()))
            .role(Role::Code)
            .aria_label(format!("{lang_label} 代码块"))
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(card_border)
            .bg(theme.muted.opacity(0.75))
            .overflow_hidden()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .px_3()
                    .py_1p5()
                    .bg(theme.sidebar)
                    .border_b_1()
                    .border_color(card_border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(icon_name)
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                a11y_label_with(
                                    named_id(format!("{id}:lang")),
                                    format!("代码语言：{lang_label}"),
                                    code_header_text,
                                )
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground),
                            )
                            .when(streaming, |header| {
                                header.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("生成中…"),
                                )
                            }),
                    )
                    .child(
                        actions.child(
                            copy_button(
                                copy_id,
                                code.clone(),
                                &format!("复制 {lang_label} 代码"),
                                Some("复制"),
                                cx,
                            )
                            .accessibility_id(format!("tuka.md.{id}.copy")),
                        ),
                    ),
            )
            .children(compile_error.map(|error| {
                div()
                    .id(named_id(format!("{id}:mermaid-error")))
                    .role(Role::Status)
                    .px_3()
                    .py_1p5()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .bg(theme.warning.opacity(0.08))
                    .child(format!("Mermaid 图表渲染失败，已显示源码 · {error}"))
            }))
            .child(code_body)
    }
}

#[derive(IntoElement)]
struct HorizontalViewport {
    id: SharedString,
    content: AnyElement,
}

impl RenderOnce for HorizontalViewport {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = named_id(format!("{}:viewport", self.id));
        let scroll = window
            .use_keyed_state(id.clone(), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();

        // The component's overflow_x_scrollbar also maps vertical wheel input to X.
        div()
            .id(id)
            .relative()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .id("horizontal-scroll-area")
                    .w_full()
                    .track_scroll(&scroll)
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .child(self.content),
            )
            .horizontal_scrollbar(&scroll)
    }
}

fn aligned_cell(align: CellAlign) -> gpui::Div {
    match align {
        CellAlign::Center => div().text_center(),
        CellAlign::Right => div().text_right(),
        CellAlign::Left => div().text_left(),
    }
}

const WORKSPACE_URL_CACHE_MAX: usize = 512;
const WORKSPACE_URL_MISS_TTL: Duration = Duration::from_secs(3);

thread_local! {
    static WORKSPACE_FILE_URL_CACHE: RefCell<HashMap<(String, String), (Option<Url>, Instant)>> =
        RefCell::new(HashMap::new());
}

pub(crate) fn workspace_file_url(root: &str, reference: &str) -> Option<Url> {
    if root.is_empty() || reference.is_empty() || reference.starts_with(['#', '?']) {
        return None;
    }
    let now = Instant::now();
    let cache_key = (root.to_string(), reference.to_string());
    let cached = WORKSPACE_FILE_URL_CACHE.with(|cache| {
        let map = cache.borrow();
        map.get(&cache_key).and_then(|(url, ts)| {
            if url.is_some() || now.duration_since(*ts) < WORKSPACE_URL_MISS_TTL {
                Some(url.clone())
            } else {
                None
            }
        })
    });
    if let Some(hit) = cached {
        return hit;
    }

    let resolved = resolve_workspace_file_url(root, reference);
    WORKSPACE_FILE_URL_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if map.len() >= WORKSPACE_URL_CACHE_MAX {
            map.clear();
        }
        map.insert(cache_key, (resolved.clone(), now));
    });
    resolved
}

fn resolve_workspace_file_url(root: &str, reference: &str) -> Option<Url> {
    let base = Url::from_directory_path(root).ok()?;
    let url = if Path::new(reference).is_absolute() {
        Url::from_file_path(reference).ok()?
    } else {
        base.join(reference).ok()?
    };
    if url.scheme() != "file" || url.host_str().is_some() || url.query().is_some() {
        return None;
    }
    let path = url.to_file_path().ok()?;
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let canonical_file = std::fs::canonicalize(path).ok()?;
    (canonical_file.is_file() && canonical_file.starts_with(canonical_root)).then_some(url)
}

pub(crate) fn safe_markdown_url(root: &str, reference: &str) -> Option<Url> {
    if reference.trim() != reference || reference.chars().any(char::is_control) {
        return None;
    }
    match Url::parse(reference) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.has_host() => Some(url),
        Ok(url) if url.scheme() == "mailto" && !url.path().is_empty() => Some(url),
        Ok(url) if url.scheme() == "file" => workspace_file_url(root, reference),
        Ok(_) if !Path::new(reference).is_absolute() => None,
        _ => workspace_file_url(root, reference),
    }
}

#[cfg(test)]
fn link_parentheses(spans: &[InlineSpan], index: usize) -> (&str, &str) {
    if !matches!(spans.get(index), Some(InlineSpan::Link { .. })) {
        return ("", "");
    }
    let before = index.checked_sub(1).and_then(|i| spans.get(i));
    let after = spans.get(index + 1);
    if let (Some(InlineSpan::Text(left)), Some(InlineSpan::Text(right))) = (before, after) {
        for (open, close) in [("(", ")"), ("（", "）")] {
            if left.ends_with(open) && right.starts_with(close) {
                return (open, close);
            }
        }
    }
    ("", "")
}

struct RichInlineRun {
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    links: Vec<(Range<usize>, String)>,
}

fn build_rich_inline_run(spans: &[InlineSpan], workspace_root: &str, cx: &App) -> RichInlineRun {
    let theme = cx.theme();
    let mut text = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut links: Vec<(Range<usize>, String)> = Vec::new();

    for span in spans {
        match span {
            InlineSpan::Text(t) => text.push_str(t),
            InlineSpan::Strong(t) => {
                if !t.is_empty() {
                    let start = text.len();
                    text.push_str(t);
                    highlights.push((
                        start..text.len(),
                        HighlightStyle {
                            font_weight: Some(FontWeight::SEMIBOLD),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Emphasis(t) => {
                if !t.is_empty() {
                    let start = text.len();
                    text.push_str(t);
                    highlights.push((
                        start..text.len(),
                        HighlightStyle {
                            font_style: Some(FontStyle::Italic),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Strikethrough(t) => {
                if !t.is_empty() {
                    let start = text.len();
                    text.push_str(t);
                    highlights.push((
                        start..text.len(),
                        HighlightStyle {
                            color: Some(theme.muted_foreground),
                            strikethrough: Some(StrikethroughStyle {
                                thickness: px(1.),
                                color: Some(theme.muted_foreground),
                            }),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Code(code) => {
                if !code.is_empty() {
                    let start = text.len();
                    text.push('\u{2009}');
                    text.push_str(code);
                    text.push('\u{2009}');
                    highlights.push((
                        start..text.len(),
                        HighlightStyle {
                            color: Some(theme.accent_foreground),
                            background_color: Some(crate::ui::theme::inline_code_bg(
                                theme.mode.is_dark(),
                            )),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineSpan::Link { label, url } => {
                let shown = if label.is_empty() { url } else { label };
                if !shown.is_empty() {
                    let start = text.len();
                    text.push_str(shown);
                    let range = start..text.len();
                    highlights.push((
                        range.clone(),
                        HighlightStyle {
                            color: Some(theme.link),
                            underline: Some(UnderlineStyle {
                                thickness: px(1.),
                                color: Some(theme.link),
                                wavy: false,
                            }),
                            ..Default::default()
                        },
                    ));
                    if safe_markdown_url(workspace_root, url).is_some() {
                        links.push((range, url.clone()));
                    }
                }
            }
            InlineSpan::LineBreak => text.push('\n'),
            InlineSpan::Image { .. } => {}
        }
    }

    RichInlineRun {
        text,
        highlights,
        links,
    }
}

fn render_inline_text_segment(
    seg_id: &str,
    spans: &[InlineSpan],
    expose_text_nodes: bool,
    workspace_root: &str,
    cx: &App,
) -> AnyElement {
    let run = build_rich_inline_run(spans, workspace_root, cx);
    let spoken = run.text.replace('\u{2009}', "");
    let mut selectable = SelectableRichText::new(named_id(format!("{seg_id}:sel")), run.text);
    if !run.highlights.is_empty() {
        selectable = selectable.with_highlights(run.highlights);
    }
    if !run.links.is_empty() {
        selectable = selectable.with_links(run.links, workspace_root.to_owned());
    }
    let content = selectable.into_any_element();

    if expose_text_nodes {
        div()
            .id(named_id(format!("{seg_id}:text")))
            .role(Role::Label)
            .aria_label(spoken)
            .w_full()
            .min_w_0()
            .child(content)
            .into_any_element()
    } else {
        div().w_full().min_w_0().child(content).into_any_element()
    }
}

fn render_inline_image(
    block_id: &str,
    idx: usize,
    alt: &str,
    url: &str,
    workspace_root: &str,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    let shown = if alt.is_empty() { url } else { alt }.to_string();
    let resolved = resolve_markdown_image_source(url, workspace_root, api);
    let fallback = format!("图片加载失败：{shown}");
    let img_key = format!("{block_id}:img:{idx}");

    match resolved {
        Some((source, open_target)) => render_image_frame(
            ImagePreviewItem {
                key: img_key,
                source,
                title: if alt.trim().is_empty() {
                    url.rsplit('/').next().unwrap_or(url).to_string()
                } else {
                    alt.to_string()
                },
                open_target,
            },
            shown,
            fallback,
            px(400.),
            true,
            on_preview_image,
            cx,
        ),
        None => div()
            .id(named_id(img_key))
            .role(Role::Image)
            .aria_label(shown)
            .max_w_full()
            .rounded_md()
            .overflow_hidden()
            .child(fallback)
            .into_any_element(),
    }
}

fn render_image_frame(
    item: ImagePreviewItem,
    shown: String,
    fallback: String,
    max_height: Pixels,
    show_border: bool,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    let img_key = &item.key;
    let source = &item.source;
    let theme = cx.theme();
    let ring = theme.ring;
    let known_dims = lookup_image_dimensions(source);
    let skeleton_bg = theme.muted.opacity(0.35);
    let mut frame = div()
        .id(named_id(img_key.clone()))
        .role(Role::Image)
        .aria_label(if on_preview_image.is_some() {
            format!("{shown}，点击查看大图")
        } else {
            shown
        })
        .max_w_full()
        .rounded_md()
        .overflow_hidden()
        .border_1()
        .border_color(if show_border {
            theme.border.opacity(0.55)
        } else {
            theme.transparent
        });

    let preview_el = if let Some(dims) = known_dims {
        let target = fit_inline_box(dims, px(960.), max_height);
        frame = frame.w(target.width).max_h(max_height);
        frame.style().aspect_ratio =
            Some(f32::from(target.width) / f32::from(target.height).max(1.0));
        img(source.clone())
            .id(named_id(format!("{img_key}:img")))
            .size_full()
            .object_fit(gpui::ObjectFit::Contain)
            .with_loading(move || div().size_full().bg(skeleton_bg).into_any_element())
            .with_fallback(move || div().child(fallback.clone()).into_any_element())
            .into_any_element()
    } else {
        img(source.clone())
            .id(named_id(format!("{img_key}:img")))
            .max_w_full()
            .max_h(max_height)
            .object_fit(gpui::ObjectFit::Contain)
            .with_loading(move || {
                div()
                    .w(px(360.))
                    .h(px(200.))
                    .max_w_full()
                    .bg(skeleton_bg)
                    .into_any_element()
            })
            .with_fallback(move || div().child(fallback.clone()).into_any_element())
            .into_any_element()
    };

    if let Some(cb) = on_preview_image {
        let cb_down = cb.clone();
        let source_down = item.source.clone();
        let cb_click = cb.clone();
        let key_click = img_key.clone();
        let item_click = item.clone();
        let cb_key = cb.clone();
        let key_key = img_key.clone();
        let item_key = item;
        let hover_border = theme.primary.opacity(0.65);

        frame = frame
            .focusable()
            .tab_stop(true)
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
    }

    frame.child(preview_el).into_any_element()
}

fn render_inline_spans(
    block_id: &str,
    spans: &[InlineSpan],
    expose_text_nodes: bool,
    workspace_root: &str,
    api: &ApiClient,
    on_preview_image: Option<&OnPreviewImage>,
    cx: &App,
) -> AnyElement {
    // Render contiguous non-image spans as a single selectable GPUI rich text element
    // so bold, italic, code, and links wrap continuously without breaking Chinese punctuation.
    if !spans.iter().any(|s| matches!(s, InlineSpan::Image { .. })) {
        return render_inline_text_segment(block_id, spans, expose_text_nodes, workspace_root, cx);
    }

    let mut stack = v_flex().w_full().min_w_0().gap_2();
    let mut seg_start = 0usize;
    let mut seg_idx = 0usize;
    for (idx, span) in spans.iter().enumerate() {
        if let InlineSpan::Image { alt, url } = span {
            if seg_start < idx {
                let seg_id = format!("{block_id}:seg:{seg_idx}");
                seg_idx += 1;
                stack = stack.child(render_inline_text_segment(
                    &seg_id,
                    &spans[seg_start..idx],
                    expose_text_nodes,
                    workspace_root,
                    cx,
                ));
            }
            stack = stack.child(render_inline_image(
                block_id,
                idx,
                alt,
                url,
                workspace_root,
                api,
                on_preview_image,
                cx,
            ));
            seg_start = idx + 1;
        }
    }
    if seg_start < spans.len() {
        let seg_id = format!("{block_id}:seg:{seg_idx}");
        stack = stack.child(render_inline_text_segment(
            &seg_id,
            &spans[seg_start..],
            expose_text_nodes,
            workspace_root,
            cx,
        ));
    }
    stack.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parenthesized_citations_wrap_as_one_item() {
        for (open, domain, close) in [
            ("(", "statusgator.com", ")"),
            ("（", "discuss.ai.google.dev", "）"),
        ] {
            let markdown = format!("再试。{open}[{domain}](https://{domain}){close}后文");
            let doc = IncrementalMarkdownDoc::from_complete(&markdown);
            let Some(MdBlock::Paragraph { spans }) = doc
                .committed_blocks()
                .first()
                .or_else(|| doc.tail_blocks().first())
            else {
                panic!("expected paragraph")
            };
            assert_eq!(link_parentheses(spans, 1), (open, close));
            assert_eq!(link_parentheses(spans, 0), ("", ""));
        }
    }

    #[test]
    fn resolves_workspace_image_names_from_markdown() {
        let root = std::env::temp_dir().join(format!("tuka-markdown-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("satellite map.png"), []).unwrap();
        let root_text = root.to_str().unwrap();
        let image = workspace_file_url(root_text, "./satellite%20map.png").unwrap();
        assert_eq!(
            image.to_file_path().unwrap(),
            root.join("satellite map.png")
        );
        assert!(workspace_file_url(root_text, "../outside.png").is_none());
        assert!(workspace_file_url(root_text, "https://example.com/map.png").is_none());
        assert!(safe_markdown_url(root_text, image.as_str()).is_some());
        std::fs::remove_file(root.join("satellite map.png")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn only_allows_safe_link_protocols() {
        for url in [
            "https://example.org",
            "http://localhost:8080",
            "mailto:user@example.org",
        ] {
            assert!(safe_markdown_url("", url).is_some(), "{url}");
        }
        for url in [
            "javascript:alert(1)",
            "ms-msdt:blocked",
            "smb://host/path",
            "data:text/html,test",
            "file:///outside",
            "https://example.org\n",
            "../outside.exe",
            "//host/path",
        ] {
            assert!(safe_markdown_url("", url).is_none(), "{url:?}");
        }
    }

    #[test]
    fn builds_inline_diff_with_context_and_counts() {
        let old = "line1\nline2\nold_a\nold_b\nline5\nline6";
        let new = "line1\nline2\nnew_a\nline5\nline6";
        let (lines, added, removed) = build_inline_diff_lines(old, new);
        assert_eq!(added, 1);
        assert_eq!(removed, 2);
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Removed && l.text == "- old_a")
        );
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.text == "+ new_a")
        );
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Context && l.text == "  line2")
        );
    }

    #[test]
    fn parses_unified_diff_line_kinds() {
        let diff = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n keep\n-old\n+new\n";
        let lines = parse_unified_diff_lines(diff);
        assert_eq!(lines[0].kind, DiffLineKind::Meta);
        assert_eq!(lines[3].kind, DiffLineKind::Hunk);
        assert_eq!(lines[4].kind, DiffLineKind::Context);
        assert_eq!(lines[5].kind, DiffLineKind::Removed);
        assert_eq!(lines[6].kind, DiffLineKind::Added);
    }

    #[test]
    fn inline_spans_plain_text_flattens_rich_spans() {
        let spans = vec![
            InlineSpan::Text("Hello ".into()),
            InlineSpan::Strong("Rust".into()),
            InlineSpan::Emphasis("!".into()),
            InlineSpan::Strikethrough("old".into()),
            InlineSpan::Link {
                label: "Docs".into(),
                url: "https://example.com".into(),
            },
            InlineSpan::Link {
                label: "".into(),
                url: "https://fallback.example".into(),
            },
            InlineSpan::Image {
                alt: "Diagram".into(),
                url: "https://img.example/a.png".into(),
            },
            InlineSpan::Image {
                alt: "".into(),
                url: "https://img.example/b.png".into(),
            },
            InlineSpan::Code("cargo test".into()),
            InlineSpan::LineBreak,
        ];
        assert_eq!(
            inline_spans_plain_text(&spans),
            "Hello Rust!oldDocshttps://fallback.exampleDiagramhttps://img.example/b.pngcargo test\n"
        );
    }

    #[test]
    fn formats_markdown_table_with_alignments_rich_inline_and_escaping() {
        let md = "\
| 名称 | 涨幅 | 备注 |
| :--- | ---: | :---: |
| 平安银行 | `1.2%` | **关注** [详情](https://example.com) |
| A | a \\| b | `x\\|y` |";
        let doc = IncrementalMarkdownDoc::from_complete(md);
        let Some(MdBlock::Table {
            headers,
            alignments,
            rows,
            ..
        }) = doc
            .committed_blocks()
            .first()
            .or_else(|| doc.tail_blocks().first())
        else {
            panic!("expected table");
        };

        let formatted = format_table_as_markdown(headers, alignments, rows);
        assert_eq!(
            formatted,
            "\
| 名称 | 涨幅 | 备注 |
| --- | ---: | :---: |
| 平安银行 | `1.2%` | **关注** [详情](https://example.com) |
| A | a \\| b | `x\\|y` |"
        );

        // Round-trip through the markdown parser must yield an identical table block.
        let reparsed = IncrementalMarkdownDoc::from_complete(&formatted);
        let Some(MdBlock::Table {
            headers: h2,
            alignments: a2,
            rows: r2,
            ..
        }) = reparsed
            .committed_blocks()
            .first()
            .or_else(|| reparsed.tail_blocks().first())
        else {
            panic!("expected round-trip table");
        };
        assert_eq!(headers, h2);
        assert_eq!(alignments, a2);
        assert_eq!(rows, r2);
    }

    #[test]
    fn formats_markdown_table_handles_backticks_linebreaks_and_empty() {
        assert_eq!(format_table_as_markdown(&[], &[], &[]), "");

        let headers = vec![
            vec![InlineSpan::Text("Col 1".into())],
            vec![InlineSpan::Text("Col 2".into())],
        ];
        let alignments = vec![CellAlign::Left, CellAlign::Right];
        let rows = vec![vec![
            vec![
                InlineSpan::Text("line1".into()),
                InlineSpan::LineBreak,
                InlineSpan::Text("line2".into()),
            ],
            vec![InlineSpan::Code("a`b".into())],
        ]];
        assert_eq!(
            format_table_as_markdown(&headers, &alignments, &rows),
            "| Col 1 | Col 2 |\n| --- | ---: |\n| line1<br>line2 | ``a`b`` |"
        );
    }
}
