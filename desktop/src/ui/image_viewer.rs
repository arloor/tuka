use crate::api::client::ApiClient;
use crate::markdown::incremental::{IncrementalMarkdownDoc, InlineSpan, MdBlock};
use crate::state::session_vm::{SessionViewModel, TurnSegment};
use crate::ui::a11y::{a11y_label, named_id};
use crate::ui::image_cache::{TukaImageCache, lookup_image_dimensions};
use crate::ui::markdown_view::workspace_file_url;
use gpui::{
    AnyElement, App, Bounds, CursorStyle, DispatchPhase, Entity, FocusHandle, Hsla, ImageSource,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement as _, Pixels, Point, Role, ScrollDelta,
    ScrollEvent, Size, StatefulInteractiveElement as _, Styled, StyledImage as _, Window, canvas,
    div, img, point, px, rgba, size,
};
use gpui_base::FocusTrapElement as _;
use gpui_base::GlobalState;
use gpui_component::button::{Button, ButtonVariants as _};
use crate::ui::spinner::Spinner;
use gpui_component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt, h_flex, v_flex};
use gpui_kit_assets::IconName;
use std::cell::Cell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 5.0;
const ZOOM_STEP_FACTOR: f32 = 1.25;
const TOP_BAR_HEIGHT: Pixels = px(52.);
const THUMB_STRIP_HEIGHT: Pixels = px(68.);
const MIN_VISIBLE_IMAGE_EDGE: Pixels = px(96.);

/// Computes the base (100% zoom) rendered size of an image fitted inside `(max_w, max_h)`
/// while preserving its exact natural aspect ratio.
pub fn compute_fit_size(
    max_w: Pixels,
    max_h: Pixels,
    natural_size: Option<(f32, f32)>,
) -> Size<Pixels> {
    let Some((nw, nh)) = natural_size else {
        return size(max_w, max_h);
    };
    if !nw.is_finite() || !nh.is_finite() || nw <= 0.0 || nh <= 0.0 {
        return size(max_w, max_h);
    }
    let scale = (f32::from(max_w) / nw).min(f32::from(max_h) / nh);
    size(px((nw * scale).max(1.0)), px((nh * scale).max(1.0)))
}



/// Clamps pan offset so the image can be freely dragged and cursor-zoomed across the stage
/// while always keeping a grabbable portion visible inside the stage bounds.
pub fn clamp_pan(
    pan: Point<Pixels>,
    stage_size: Size<Pixels>,
    fit_size: Size<Pixels>,
    zoom: f32,
) -> Point<Pixels> {
    let display_w = fit_size.width * zoom;
    let display_h = fit_size.height * zoom;
    let keep_x = display_w.min(stage_size.width).min(MIN_VISIBLE_IMAGE_EDGE);
    let keep_y = display_h.min(stage_size.height).min(MIN_VISIBLE_IMAGE_EDGE);
    let max_x = ((stage_size.width + display_w) * 0.5 - keep_x).max(px(0.));
    let max_y = ((stage_size.height + display_h) * 0.5 - keep_y).max(px(0.));
    point(pan.x.max(-max_x).min(max_x), pan.y.max(-max_y).min(max_y))
}

/// A single viewable image item inside the lightbox gallery.
#[derive(Clone)]
pub struct ImagePreviewItem {
    pub key: String,
    pub source: ImageSource,
    pub title: String,
    pub open_target: Option<String>,
}

/// Callbacks invoked when the user presses (`prewarm`) or activates (`open`) an inline image
/// or thumbnail to preview it in the lightbox.
#[derive(Clone)]
pub struct OnPreviewImage {
    on_open: Rc<dyn Fn(String, ImagePreviewItem, &mut App)>,
    on_prewarm: Rc<dyn Fn(ImageSource, &mut App)>,
}

impl OnPreviewImage {
    pub fn new(
        on_open: impl Fn(String, ImagePreviewItem, &mut App) + 'static,
        on_prewarm: impl Fn(ImageSource, &mut App) + 'static,
    ) -> Self {
        Self {
            on_open: Rc::new(on_open),
            on_prewarm: Rc::new(on_prewarm),
        }
    }

    pub fn open(&self, key: String, fallback: ImagePreviewItem, cx: &mut App) {
        (self.on_open)(key, fallback, cx);
    }

    pub fn prewarm(&self, source: ImageSource, cx: &mut App) {
        (self.on_prewarm)(source, cx);
    }
}

/// Which thumbnail cache owns the gallery items currently open in the lightbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ImageGallerySource {
    #[default]
    Session,
    Subagent,
}

/// Interactive state for the full-window image lightbox viewer.
#[derive(Clone)]
pub struct ImageViewerState {
    pub items: Vec<ImagePreviewItem>,
    pub current_index: usize,
    pub gallery_source: ImageGallerySource,
    /// Last full-resolution image source rendered in this lightbox session, held on screen
    /// during cache-miss transitions to prevent dark-backdrop strobing while switching images.
    pub last_displayed_source: Option<ImageSource>,
    pub zoom: f32,
    pub pan: Point<Pixels>,
    pub drag_origin: Option<(Point<Pixels>, Point<Pixels>)>,
    pub did_drag: bool,
}

impl ImageViewerState {
    pub fn open(items: Vec<ImagePreviewItem>, current_index: usize) -> Option<Self> {
        if items.is_empty() {
            return None;
        }
        let clamped = current_index.min(items.len() - 1);
        Some(Self {
            items,
            current_index: clamped,
            gallery_source: ImageGallerySource::Session,
            last_displayed_source: None,
            zoom: 1.0,
            pan: Point::default(),
            drag_origin: None,
            did_drag: false,
        })
    }

    pub fn with_gallery_source(mut self, source: ImageGallerySource) -> Self {
        self.gallery_source = source;
        self
    }

    pub fn current(&self) -> Option<&ImagePreviewItem> {
        self.items.get(self.current_index)
    }

    /// Returns the `Resource` backing the currently selected gallery item, if any.
    pub fn current_resource(&self) -> Option<gpui::Resource> {
        match &self.current()?.source {
            ImageSource::Resource(res) => Some(res.clone()),
            _ => None,
        }
    }

    /// Returns adjacent neighbor resources `[next, prev]` to prefetch once `current` finishes
    /// decoding (`next` first since forward navigation is most common).
    pub fn prefetch_neighbors(&self) -> Vec<gpui::Resource> {
        let mut out = Vec::with_capacity(2);
        if let Some(item) = self.items.get(self.current_index + 1)
            && let ImageSource::Resource(res) = &item.source
        {
            out.push(res.clone());
        }
        if self.current_index > 0
            && let Some(item) = self.items.get(self.current_index - 1)
            && let ImageSource::Resource(res) = &item.source
            && !out.iter().any(|existing| existing == res)
        {
            out.push(res.clone());
        }
        out
    }

    /// Returns the set of resources `viewer_image_cache` should keep alive right now:
    /// `[current, next, prev]`, plus `last_displayed_source` while `current` is still decoding
    /// so switching images can hold the last crisp full-res frame without flashing black.
    pub fn retained_resources(&self, current_ready: bool) -> Vec<gpui::Resource> {
        let mut keep = Vec::with_capacity(4);
        if let Some(res) = self.current_resource() {
            keep.push(res);
        }
        for neighbor in self.prefetch_neighbors() {
            if !keep.iter().any(|existing| existing == &neighbor) {
                keep.push(neighbor);
            }
        }
        if !current_ready
            && let Some(ImageSource::Resource(res)) = &self.last_displayed_source
            && !keep.iter().any(|existing| existing == res)
        {
            keep.push(res.clone());
        }
        keep
    }



    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn has_prev(&self) -> bool {
        self.current_index > 0
    }

    pub fn has_next(&self) -> bool {
        self.current_index + 1 < self.items.len()
    }

    pub fn prev(&mut self) -> bool {
        if self.has_prev() {
            self.current_index -= 1;
            self.reset_transform();
            true
        } else {
            false
        }
    }

    pub fn next(&mut self) -> bool {
        if self.has_next() {
            self.current_index += 1;
            self.reset_transform();
            true
        } else {
            false
        }
    }

    pub fn select_index(&mut self, index: usize) -> bool {
        if index < self.items.len() && index != self.current_index {
            self.current_index = index;
            self.reset_transform();
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub fn zoom_in(&mut self) {
        self.set_zoom(self.zoom * ZOOM_STEP_FACTOR);
    }

    #[cfg(test)]
    pub fn zoom_out(&mut self) {
        self.set_zoom(self.zoom / ZOOM_STEP_FACTOR);
    }

    pub fn zoom_in_in_stage(&mut self, stage_bounds: Bounds<Pixels>, fit_size: Size<Pixels>) -> bool {
        self.zoom_to_at(self.zoom * ZOOM_STEP_FACTOR, None, stage_bounds, fit_size)
    }

    pub fn zoom_out_in_stage(
        &mut self,
        stage_bounds: Bounds<Pixels>,
        fit_size: Size<Pixels>,
    ) -> bool {
        self.zoom_to_at(self.zoom / ZOOM_STEP_FACTOR, None, stage_bounds, fit_size)
    }

    pub fn zoom_by_wheel_at(
        &mut self,
        delta_y: f32,
        cursor_pos: Point<Pixels>,
        stage_bounds: Bounds<Pixels>,
        fit_size: Size<Pixels>,
    ) -> bool {
        if delta_y.abs() < f32::EPSILON {
            return false;
        }
        let next_zoom = self.zoom * 1.15_f32.powf(delta_y.clamp(-8.0, 8.0));
        self.zoom_to_at(next_zoom, Some(cursor_pos), stage_bounds, fit_size)
    }

    #[cfg(test)]
    pub fn toggle_zoom_fit(&mut self) {
        if (self.zoom - 1.0).abs() < 0.05 {
            self.set_zoom(2.0);
        } else {
            self.reset_transform();
        }
    }

    pub fn toggle_zoom_fit_at(
        &mut self,
        cursor_pos: Point<Pixels>,
        stage_bounds: Bounds<Pixels>,
        fit_size: Size<Pixels>,
    ) {
        if (self.zoom - 1.0).abs() < 0.05 {
            self.zoom_to_at(2.0, Some(cursor_pos), stage_bounds, fit_size);
        } else {
            self.reset_transform();
        }
    }

    /// Zooms to `next_zoom`, keeping the image point under `anchor` (in window coordinates)
    /// stationary on screen. When `anchor` is `None`, zooms around the center of `stage_bounds`.
    pub fn zoom_to_at(
        &mut self,
        next_zoom: f32,
        anchor: Option<Point<Pixels>>,
        stage_bounds: Bounds<Pixels>,
        fit_size: Size<Pixels>,
    ) -> bool {
        let old_zoom = self.zoom;
        let clamped = next_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        // Snap near 100% for crisp fit experience.
        let new_zoom = if (clamped - 1.0).abs() < 0.03 {
            1.0
        } else {
            clamped
        };
        if (new_zoom - old_zoom).abs() < 1e-5 {
            return false;
        }

        let ratio = new_zoom / old_zoom;
        let next_pan = if let Some(cursor_pos) = anchor {
            let stage_center = point(
                stage_bounds.origin.x + stage_bounds.size.width * 0.5,
                stage_bounds.origin.y + stage_bounds.size.height * 0.5,
            );
            let focus = point(cursor_pos.x - stage_center.x, cursor_pos.y - stage_center.y);
            point(
                self.pan.x * ratio + focus.x * (1.0 - ratio),
                self.pan.y * ratio + focus.y * (1.0 - ratio),
            )
        } else if new_zoom <= 1.0 {
            Point::default()
        } else {
            point(self.pan.x * ratio, self.pan.y * ratio)
        };

        self.zoom = new_zoom;
        self.pan = clamp_pan(next_pan, stage_bounds.size, fit_size, new_zoom);
        if let Some((start_mouse, _)) = self.drag_origin {
            self.drag_origin = Some((anchor.unwrap_or(start_mouse), self.pan));
        }
        true
    }

    #[cfg(test)]
    pub fn set_zoom(&mut self, next_zoom: f32) {
        let old_zoom = self.zoom;
        let clamped = next_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        // Snap near 100% for crisp fit experience.
        self.zoom = if (clamped - 1.0).abs() < 0.03 {
            1.0
        } else {
            clamped
        };
        if self.zoom <= 1.0 {
            self.pan = Point::default();
        } else if old_zoom > 0.0 {
            let ratio = self.zoom / old_zoom;
            self.pan = point(self.pan.x * ratio, self.pan.y * ratio);
        }
    }

    pub fn reset_transform(&mut self) {
        self.zoom = 1.0;
        self.pan = Point::default();
        self.drag_origin = None;
        self.did_drag = false;
    }

    pub fn zoom_percent(&self) -> u32 {
        (self.zoom * 100.0).round().clamp(25.0, 500.0) as u32
    }

    pub fn start_drag(&mut self, mouse_pos: Point<Pixels>) {
        self.drag_origin = Some((mouse_pos, self.pan));
        self.did_drag = false;
    }

    pub fn update_drag(
        &mut self,
        mouse_pos: Point<Pixels>,
        stage_size: Size<Pixels>,
        fit_size: Size<Pixels>,
    ) -> bool {
        let Some((start_mouse, start_pan)) = self.drag_origin else {
            return false;
        };
        let dx = mouse_pos.x - start_mouse.x;
        let dy = mouse_pos.y - start_mouse.y;
        if !self.did_drag && (dx.abs() > px(2.) || dy.abs() > px(2.)) {
            self.did_drag = true;
        }
        if !self.did_drag {
            return false;
        }
        let next_pan = clamp_pan(
            point(start_pan.x + dx, start_pan.y + dy),
            stage_size,
            fit_size,
            self.zoom,
        );
        if next_pan == self.pan {
            return false;
        }
        self.pan = next_pan;
        true
    }

    pub fn end_drag(&mut self) -> bool {
        self.did_drag = false;
        self.drag_origin.take().is_some()
    }
}

fn percent_decode_path(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                decoded.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(decoded).unwrap_or_else(|_| raw.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn normalize_subagent_screenshot_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        let rest = &trimmed[7..];
        let b = rest.as_bytes();
        // Strip leading slash before Windows drive letters like `/C:/...`.
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            &rest[1..]
        } else {
            rest
        }
    } else {
        trimmed
    };
    percent_decode_path(stripped)
}

fn is_subagent_screenshot_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let normalized = normalize_subagent_screenshot_path(trimmed).replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 5 {
        return false;
    }
    let file = parts[parts.len() - 1];
    let screenshots = parts[parts.len() - 2];
    let run_dir = parts[parts.len() - 5];
    let lower_file = file.to_ascii_lowercase();
    let valid_ext = lower_file.ends_with(".png")
        || lower_file.ends_with(".jpg")
        || lower_file.ends_with(".jpeg")
        || lower_file.ends_with(".webp")
        || lower_file.ends_with(".gif");
    valid_ext
        && (lower_file.starts_with("shot-") || lower_file.starts_with("crop-"))
        && screenshots.eq_ignore_ascii_case("screenshots")
        && (run_dir.eq_ignore_ascii_case("browser-runs")
            || run_dir.eq_ignore_ascii_case("computer-runs"))
}

/// Resolves a Markdown image URL (tuka-media, /api/chat/media, http(s), workspace file,
/// or durable subagent screenshot) into a GPUI [`ImageSource`] and an optional external-open target.
pub fn resolve_markdown_image_source(
    url: &str,
    workspace_root: &str,
    api: &ApiClient,
) -> Option<(ImageSource, Option<String>)> {
    if url.starts_with("tuka-media://") || url.starts_with("/api/chat/media/") {
        let auth = api.authenticated_media_url(url);
        Some((auth.into(), None))
    } else if url.starts_with("http://") || url.starts_with("https://") {
        Some((
            api.authenticated_image_proxy_url(url).into(),
            Some(url.to_string()),
        ))
    } else if let Some(path) =
        workspace_file_url(workspace_root, url).and_then(|u| u.to_file_path().ok())
    {
        let target = path.to_string_lossy().into_owned();
        Some((path.into(), Some(target)))
    } else if is_subagent_screenshot_path(url) {
        let normalized = normalize_subagent_screenshot_path(url);
        let auth = api.authenticated_workspace_file_url(&normalized);
        Some((auth.into(), Some(normalized)))
    } else {
        None
    }
}

/// Collects all viewable images from a Markdown document in exact rendering order.
pub fn collect_markdown_images(
    turn_key: &str,
    doc: &IncrementalMarkdownDoc,
    workspace_root: &str,
    api: &ApiClient,
) -> Vec<ImagePreviewItem> {
    let mut out = Vec::new();
    for (idx, block) in doc.committed_blocks().iter().enumerate() {
        let block_id = format!("{turn_key}:c:{idx}");
        collect_block_images(&block_id, block, workspace_root, api, &mut out);
    }
    for (idx, block) in doc.tail_blocks().iter().enumerate() {
        let block_id = format!("{turn_key}:t:{idx}");
        collect_block_images(&block_id, block, workspace_root, api, &mut out);
    }
    out
}

fn collect_block_images(
    block_id: &str,
    block: &MdBlock,
    workspace_root: &str,
    api: &ApiClient,
    out: &mut Vec<ImagePreviewItem>,
) {
    match block {
        MdBlock::Heading { spans, .. } | MdBlock::Paragraph { spans } => {
            collect_inline_images(block_id, spans, workspace_root, api, out);
        }
        MdBlock::BlockQuote { blocks } => {
            for (i, block) in blocks.iter().enumerate() {
                collect_block_images(
                    &format!("{block_id}:quote:{i}"),
                    block,
                    workspace_root,
                    api,
                    out,
                );
            }
        }
        MdBlock::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (j, block) in item.iter().enumerate() {
                    collect_block_images(
                        &format!("{block_id}:li:{i}:{j}"),
                        block,
                        workspace_root,
                        api,
                        out,
                    );
                }
            }
        }
        MdBlock::Table { headers, rows, .. } => {
            for (col, spans) in headers.iter().enumerate() {
                collect_inline_images(
                    &format!("{block_id}:th:{col}"),
                    spans,
                    workspace_root,
                    api,
                    out,
                );
            }
            for (row, cells) in rows.iter().enumerate() {
                for (col, spans) in cells.iter().enumerate() {
                    collect_inline_images(
                        &format!("{block_id}:td:{row}:{col}"),
                        spans,
                        workspace_root,
                        api,
                        out,
                    );
                }
            }
        }
        MdBlock::CodeBlock { .. } | MdBlock::ThematicBreak => {}
    }
}

fn collect_inline_images(
    block_id: &str,
    spans: &[InlineSpan],
    workspace_root: &str,
    api: &ApiClient,
    out: &mut Vec<ImagePreviewItem>,
) {
    for (idx, span) in spans.iter().enumerate() {
        if let InlineSpan::Image { alt, url } = span {
            if let Some((source, open_target)) =
                resolve_markdown_image_source(url, workspace_root, api)
            {
                let title = if alt.trim().is_empty() {
                    url.rsplit('/').next().unwrap_or(url).to_string()
                } else {
                    alt.clone()
                };
                out.push(ImagePreviewItem {
                    key: format!("{block_id}:img:{idx}"),
                    source,
                    title,
                    open_target,
                });
            }
        }
    }
}

/// Collects all viewable images across the entire conversation timeline in chronological order.
pub fn collect_conversation_images(
    vm: &SessionViewModel,
    workspace_root: &str,
    api: &ApiClient,
    expanded_thinking: &HashSet<String>,
) -> Vec<ImagePreviewItem> {
    let mut out = Vec::new();
    for (turn_idx, turn) in vm.turns.iter().enumerate() {
        let turn_id = format!("turn:{turn_idx}:{}", turn.key);
        if turn.is_user() {
            for (img_idx, img_att) in turn.images.iter().enumerate() {
                if !img_att.url.is_empty() {
                    let full_url = api.authenticated_media_url(&img_att.url);
                    let title = if img_att.name.trim().is_empty() {
                        format!("图片附件 {}", img_idx + 1)
                    } else {
                        img_att.name.clone()
                    };
                    out.push(ImagePreviewItem {
                        key: format!("{turn_id}:img:{img_idx}"),
                        source: full_url.clone().into(),
                        title,
                        open_target: None,
                    });
                }
            }
            continue;
        }

        for (seg_idx, seg) in turn.segments.iter().enumerate() {
            let seg_id = turn.segment_element_id(turn_idx, seg_idx);
            match seg {
                TurnSegment::Thinking(doc) => {
                    if !doc.raw_text().is_empty()
                        && expanded_thinking
                            .contains(&turn.segment_thinking_key(turn_idx, seg_idx))
                    {
                        out.extend(collect_markdown_images(
                            &format!("{seg_id}:thinkmd"),
                            doc,
                            workspace_root,
                            api,
                        ));
                    }
                }
                TurnSegment::Text(doc) => {
                    if !doc.raw_text().is_empty() {
                        out.extend(collect_markdown_images(&seg_id, doc, workspace_root, api));
                    }
                }
                TurnSegment::HostedTools(_) | TurnSegment::ToolCalls(_) => {}
            }
        }
    }
    out
}

/// Stable gallery key for a subagent step's inline screenshot.
pub fn subagent_step_shot_key(prefix: &str, step: u64) -> String {
    format!("{prefix}:step-shot:{step}")
}

/// Builds gallery items for a subagent's inline step screenshots, summary markdown
/// images, and remaining bottom screenshot paths in visual order.
pub fn collect_subagent_images_with_steps(
    prefix: &str,
    step_screenshots: &[(u64, String, PathBuf)],
    summary_doc: Option<&IncrementalMarkdownDoc>,
    screenshots: &[PathBuf],
    workspace_root: &str,
    api: &ApiClient,
) -> Vec<ImagePreviewItem> {
    let mut out = Vec::new();
    for (step, action, path) in step_screenshots {
        let open_target = Some(path.to_string_lossy().into_owned());
        let label = if action.trim().is_empty() {
            "screenshot"
        } else {
            action.trim()
        };
        out.push(ImagePreviewItem {
            key: subagent_step_shot_key(prefix, *step),
            source: path.clone().into(),
            title: format!("第 {step:02} 步 · {label}"),
            open_target,
        });
    }
    if let Some(doc) = summary_doc {
        out.extend(collect_markdown_images(prefix, doc, workspace_root, api));
    }
    for (idx, path) in screenshots.iter().enumerate() {
        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("页面截图 {}", idx + 1));
        let open_target = Some(path.to_string_lossy().into_owned());
        out.push(ImagePreviewItem {
            key: format!("{prefix}:shot:{idx}"),
            source: path.clone().into(),
            title,
            open_target,
        });
    }
    out
}

/// Builds gallery items for a subagent's summary markdown images and screenshot paths.
pub fn collect_subagent_images(
    prefix: &str,
    summary_doc: Option<&IncrementalMarkdownDoc>,
    screenshots: &[PathBuf],
    workspace_root: &str,
    api: &ApiClient,
) -> Vec<ImagePreviewItem> {
    collect_subagent_images_with_steps(prefix, &[], summary_doc, screenshots, workspace_root, api)
}

/// Callbacks wired from the root app to drive lightbox interactions.
pub struct ImageViewerCallbacks {
    pub on_transfer: Rc<dyn Fn(ImagePreviewItem, bool, &mut App)>,
    pub on_close: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_prev: Rc<dyn Fn(&mut App)>,
    pub on_next: Rc<dyn Fn(&mut App)>,
    pub on_select: Rc<dyn Fn(usize, &mut App)>,
    pub on_zoom_in: Rc<dyn Fn(Bounds<Pixels>, Size<Pixels>, &mut App)>,
    pub on_zoom_out: Rc<dyn Fn(Bounds<Pixels>, Size<Pixels>, &mut App)>,
    pub on_reset: Rc<dyn Fn(&mut App)>,
    pub on_toggle_zoom: Rc<dyn Fn(Point<Pixels>, Bounds<Pixels>, Size<Pixels>, &mut App)>,
    pub on_wheel_zoom: Rc<dyn Fn(f32, Point<Pixels>, Bounds<Pixels>, Size<Pixels>, &mut App)>,
    pub on_drag_start: Rc<dyn Fn(Point<Pixels>, &mut App)>,
    pub on_drag_move: Rc<dyn Fn(Point<Pixels>, Size<Pixels>, Size<Pixels>, &mut App) -> bool>,
    pub on_drag_end: Rc<dyn Fn(&mut App) -> bool>,
    pub on_open_external: Rc<dyn Fn(String, &mut App)>,
}

/// Renders the full-window image lightbox overlay with zoom, drag-to-pan,
/// previous/next navigation, keyboard shortcuts, and bottom thumbnail strip.
pub fn render_image_viewer_overlay(
    viewer: &ImageViewerState,
    focus_handle: &FocusHandle,
    feedback: Option<&str>,
    viewer_cache: &Entity<TukaImageCache>,
    thumb_cache: &Entity<TukaImageCache>,
    callbacks: ImageViewerCallbacks,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let Some(current) = viewer.current() else {
        return div().into_any_element();
    };

    let theme = cx.theme();
    let multi = viewer.len() > 1;
    let vp = window.viewport_size();
    let stage_w = vp.width.max(px(1.));
    let stage_h = (vp.height
        - TOP_BAR_HEIGHT
        - if multi {
            THUMB_STRIP_HEIGHT
        } else {
            px(0.)
        })
    .max(px(1.));
    let fallback_stage_bounds = Bounds::new(point(px(0.), TOP_BAR_HEIGHT), size(stage_w, stage_h));
    let stage_bounds_cell = Rc::new(Cell::new(fallback_stage_bounds));

    let max_fit_w = (stage_w - px(if multi { 148. } else { 80. })).max(px(240.).min(stage_w));
    let max_fit_h = (stage_h - px(56.)).max(px(180.).min(stage_h));

    let thumb_full_res = match &current.source {
        ImageSource::Resource(resource) => thumb_cache.read(cx).peek_full_res(resource),
        _ => None,
    };
    let viewer_result = if thumb_full_res.is_none() {
        match &current.source {
            ImageSource::Resource(resource) => viewer_cache.read(cx).peek_result(resource),
            ImageSource::Render(render) => Some(Ok(render.clone())),
            _ => None,
        }
    } else {
        None
    };
    let viewer_image = match &viewer_result {
        Some(Ok(img_data)) => Some(img_data.clone()),
        _ => None,
    };
    let current_ready = thumb_full_res.is_some()
        || match &current.source {
            ImageSource::Resource(_) => matches!(viewer_result, Some(Ok(_))),
            _ => true,
        };
    let viewer_failed = thumb_full_res.is_none() && matches!(viewer_result, Some(Err(_)));
    let hold_image = if !current_ready && !viewer_failed {
        match &viewer.last_displayed_source {
            Some(ImageSource::Resource(resource)) => viewer_cache
                .read(cx)
                .peek_full_res(resource)
                .or_else(|| thumb_cache.read(cx).peek_full_res(resource)),
            Some(ImageSource::Render(render)) => Some(render.clone()),
            _ => None,
        }
    } else {
        None
    };
    let has_hold = hold_image.is_some();
    let has_visual_image = current_ready || has_hold;
    let natural_size = thumb_full_res
        .as_ref()
        .or(viewer_image.as_ref())
        .or(hold_image.as_ref())
        .map(|img_data| {
            let dim = img_data.size(0);
            (dim.width.0 as f32, dim.height.0 as f32)
        })
        .filter(|(w, h)| *w > 0.0 && *h > 0.0)
        .or_else(|| {
            lookup_image_dimensions(&current.source)
                .map(|(width, height)| (width as f32, height as f32))
        });

    let fit_size = compute_fit_size(max_fit_w, max_fit_h, natural_size);
    let display_w = fit_size.width * viewer.zoom;
    let display_h = fit_size.height * viewer.zoom;

    let overlay_bg = rgba(0x090b10e6);
    let chrome_bg = rgba(0x161922dd);
    let chrome_border = rgba(0xffffff24);
    let fg_bright = rgba(0xf4f6faff);
    let fg_muted = rgba(0xc2c8d6ff);

    // Keyboard navigation & zoom shortcuts on the focused lightbox overlay.
    let key_close = callbacks.on_close.clone();
    let key_prev = callbacks.on_prev.clone();
    let key_next = callbacks.on_next.clone();
    let key_zoom_in = callbacks.on_zoom_in.clone();
    let key_zoom_out = callbacks.on_zoom_out.clone();
    let key_reset = callbacks.on_reset.clone();
    let key_stage_bounds = stage_bounds_cell.clone();

    // Top control bar
    let title = if current.title.trim().is_empty() {
        "图片预览".to_string()
    } else {
        current.title.clone()
    };
    let counter_label = format!("{} / {}", viewer.current_index + 1, viewer.len());
    let zoom_label = format!("{}%", viewer.zoom_percent());

    let zoom_out_cb = callbacks.on_zoom_out.clone();
    let zoom_out_bounds = stage_bounds_cell.clone();
    let zoom_in_cb = callbacks.on_zoom_in.clone();
    let zoom_in_bounds = stage_bounds_cell.clone();
    let reset_cb = callbacks.on_reset.clone();
    let reset_btn_cb = callbacks.on_reset.clone();
    let close_btn_cb = callbacks.on_close.clone();

    let mut top_actions = h_flex()
        .items_center()
        .gap_1()
        .child(
            Button::new("img-viewer-zoom-out")
                .accessibility_label("缩小图片")
                .tooltip("缩小 (-)")
                .ghost()
                .xsmall()
                .disabled(viewer.zoom <= MIN_ZOOM + 0.01)
                .icon(Icon::new(IconName::Minus).xsmall().text_color(fg_bright))
                .on_click(move |_, _, cx| zoom_out_cb(zoom_out_bounds.get(), fit_size, cx)),
        )
        .child(
            Button::new("img-viewer-zoom-pct")
                .accessibility_label(format!("当前缩放 {zoom_label}，点击重置"))
                .tooltip("重置为适应窗口 (0)")
                .ghost()
                .xsmall()
                .label(zoom_label)
                .text_color(fg_bright)
                .on_click(move |_, _, cx| reset_cb(cx)),
        )
        .child(
            Button::new("img-viewer-zoom-in")
                .accessibility_label("放大图片")
                .tooltip("放大 (+)")
                .ghost()
                .xsmall()
                .disabled(viewer.zoom >= MAX_ZOOM - 0.01)
                .icon(Icon::new(IconName::Plus).xsmall().text_color(fg_bright))
                .on_click(move |_, _, cx| zoom_in_cb(zoom_in_bounds.get(), fit_size, cx)),
        )
        .child(
            Button::new("img-viewer-reset")
                .accessibility_label("重置缩放与位置")
                .tooltip("适应窗口 (0)")
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::RotateCcw).xsmall().text_color(fg_bright))
                .on_click(move |_, _, cx| reset_btn_cb(cx)),
        );

    let virtual_mermaid = matches!(
        &current.source,
        ImageSource::Resource(gpui::Resource::Uri(uri)) if crate::ui::mermaid::is_mermaid_uri(uri.as_ref())
    );
    if !virtual_mermaid {
        for (id, label, icon, save) in [
            ("copy-viewer-image", "复制图片", IconName::Copy, false),
            ("save-viewer-image", "另存为", IconName::Download, true),
        ] {
            let item = current.clone();
            let transfer = callbacks.on_transfer.clone();
            top_actions = top_actions.child(
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .tooltip(label)
                    .accessibility_label(label)
                    .icon(Icon::new(icon).xsmall().text_color(fg_bright))
                    .on_click(move |_, _, cx| transfer(item.clone(), save, cx)),
            );
        }
    }
    if let Some(feedback) = feedback {
        top_actions = top_actions.child(
            div()
                .id("viewer-image-feedback")
                .role(Role::Status)
                .text_xs()
                .text_color(fg_bright)
                .child(feedback.to_owned()),
        );
    }
    if let Some(target) = current.open_target.clone() {
        let open_cb = callbacks.on_open_external.clone();
        top_actions = top_actions.child(
            Button::new("img-viewer-open-ext")
                .accessibility_label("使用外部应用打开图片")
                .tooltip("外部打开")
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(IconName::ExternalLink)
                        .xsmall()
                        .text_color(fg_bright),
                )
                .on_click(move |_, _, cx| open_cb(target.clone(), cx)),
        );
    }

    top_actions = top_actions.child(
        Button::new("img-viewer-close")
            .accessibility_id("tuka.image-viewer.close")
            .accessibility_label("关闭图片预览")
            .tooltip("关闭 (Esc)")
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::X).small().text_color(fg_bright))
            .on_click(move |_, window, cx| close_btn_cb(window, cx)),
    );

    let top_bar = h_flex()
        .id("img-viewer-topbar")
        .w_full()
        .h(TOP_BAR_HEIGHT)
        .flex_shrink_0()
        .px_4()
        .items_center()
        .justify_between()
        .gap_3()
        .bg(chrome_bg)
        .border_b_1()
        .border_color(chrome_border)
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            GlobalState::suppress_text_selection(cx);
            cx.stop_propagation();
        })
        .child(
            h_flex()
                .items_center()
                .gap_2p5()
                .flex_1()
                .min_w_0()
                .child(
                    a11y_label("img-viewer-title", title)
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .text_color(fg_bright),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(rgba(0xffffff1a))
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(fg_muted)
                        .child(counter_label),
                ),
        )
        .child(top_actions);

    // Center image canvas with cursor-anchored wheel zoom, double-click zoom toggle,
    // window-level drag-to-pan, tight image hit-testing, and side nav buttons.
    let wheel_cb = callbacks.on_wheel_zoom.clone();
    let wheel_stage_bounds = stage_bounds_cell.clone();
    let drag_start_cb = callbacks.on_drag_start.clone();
    let toggle_zoom_cb = callbacks.on_toggle_zoom.clone();
    let toggle_stage_bounds = stage_bounds_cell.clone();
    let drag_move_cb = callbacks.on_drag_move.clone();
    let drag_end_cb = callbacks.on_drag_end.clone();
    let drag_up_cb = callbacks.on_drag_end.clone();
    let backdrop_close_cb = callbacks.on_close.clone();

    let is_dragging = viewer.drag_origin.is_some();
    let img_cursor = if is_dragging {
        CursorStyle::ClosedHand
    } else {
        CursorStyle::OpenHand
    };

    let fallback_text = format!("图片加载失败：{}", current.title);

    let effective_pan = clamp_pan(viewer.pan, fallback_stage_bounds.size, fit_size, viewer.zoom);
    let img_left = (stage_w - display_w) * 0.5 + effective_pan.x;
    let img_top = (stage_h - display_h) * 0.5 + effective_pan.y;

    let img_el_id = named_id(format!(
        "img-viewer-img:{}:{}",
        viewer.current_index, current.key
    ));

    let image_source = thumb_full_res.map(ImageSource::Render).unwrap_or_else(|| current.source.clone());
    let image_element = img(image_source)
        .image_cache(viewer_cache)
        .id(img_el_id)
        .size_full()
        .object_fit(ObjectFit::Contain)
        // GPUI waits 200ms before mounting this loading element.
        .with_loading(move || {
            if has_hold {
                div()
                    .size_full()
                    .flex()
                    .items_end()
                    .justify_end()
                    .p_3()
                    .child(
                        div()
                            .rounded_full()
                            .bg(chrome_bg)
                            .border_1()
                            .border_color(chrome_border)
                            .p_1p5()
                            .child(Spinner::new().xsmall().color(fg_bright.into())),
                    )
                    .into_any_element()
            } else {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Spinner::new().small().color(fg_bright.into()))
                    .into_any_element()
            }
        })
        .with_fallback(move || {
            div()
                .px_4()
                .py_3()
                .rounded_lg()
                .bg(chrome_bg)
                .border_1()
                .border_color(chrome_border)
                .text_sm()
                .text_color(fg_muted)
                .child(fallback_text.clone())
                .into_any_element()
        });

    let mut image_surface = div()
        .id(named_id(format!("img-viewer-canvas:{}:{}", viewer.current_index, current.key)))
        .absolute()
        .left(img_left)
        .top(img_top)
        .w(display_w)
        .h(display_h)
        .flex()
        .items_center()
        .justify_center();
    if let Some(hold) = hold_image {
        image_surface = image_surface.child(
            div().absolute().inset_0().child(
                img(ImageSource::Render(hold))
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            ),
        );
    }
    if has_visual_image {
        image_surface = image_surface
            .cursor(img_cursor)
            .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                GlobalState::suppress_text_selection(cx);
                cx.stop_propagation();
                if event.click_count >= 2 {
                    toggle_zoom_cb(event.position, toggle_stage_bounds.get(), fit_size, cx);
                } else {
                    drag_start_cb(event.position, cx);
                }
            });
    }
    let image_surface = image_surface.child(image_element).into_any_element();

    // Measure actual stage bounds during prepaint and register window-level capture listeners
    // so dragging starts on the very first move event and never breaks when the pointer leaves
    // the image or stage bounds.
    let bounds_for_prepaint = stage_bounds_cell.clone();
    let stage_tracker = canvas(
        move |bounds, _, _| {
            bounds_for_prepaint.set(bounds);
        },
        move |bounds, _, window, _| {
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                if event.pressed_button == Some(MouseButton::Left) {
                    if drag_move_cb(event.position, bounds.size, fit_size, cx) {
                        cx.stop_propagation();
                    }
                } else {
                    drag_end_cb(cx);
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture
                    && event.button == MouseButton::Left
                    && drag_up_cb(cx)
                {
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .size_full();

    let mut stage = div()
        .id("img-viewer-stage")
        .flex_1()
        .w_full()
        .min_h_0()
        .relative()
        .overflow_hidden()
        .on_scroll(move |event: &ScrollEvent, _, cx| {
            cx.stop_propagation();
            let delta_y = match event.delta {
                ScrollDelta::Lines(d) => d.y,
                ScrollDelta::Pixels(d) => d.y / px(16.),
            };
            wheel_cb(delta_y, event.position, wheel_stage_bounds.get(), fit_size, cx);
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            GlobalState::suppress_text_selection(cx);
            cx.stop_propagation();
            backdrop_close_cb(window, cx);
        })
        .child(stage_tracker)
        .child(image_surface);

    if is_dragging {
        stage = stage.cursor(CursorStyle::ClosedHand);
    }

    if multi {
        let prev_cb = callbacks.on_prev.clone();
        let next_cb = callbacks.on_next.clone();
        let has_prev = viewer.has_prev();
        let has_next = viewer.has_next();

        stage = stage
            .child(
                div()
                    .absolute()
                    .left(px(16.))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .rounded_full()
                            .bg(chrome_bg)
                            .border_1()
                            .border_color(chrome_border)
                            .p_1()
                            .opacity(if has_prev { 1.0 } else { 0.35 })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                GlobalState::suppress_text_selection(cx);
                                cx.stop_propagation();
                            })
                            .child(
                                Button::new("img-viewer-prev")
                                    .accessibility_id("tuka.image-viewer.prev")
                                    .accessibility_label("上一张图片")
                                    .tooltip("上一张 (←)")
                                    .ghost()
                                    .small()
                                    .disabled(!has_prev)
                                    .icon(
                                        Icon::new(IconName::ChevronLeft)
                                            .small()
                                            .text_color(fg_bright),
                                    )
                                    .on_click(move |_, _, cx| prev_cb(cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .right(px(16.))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .rounded_full()
                            .bg(chrome_bg)
                            .border_1()
                            .border_color(chrome_border)
                            .p_1()
                            .opacity(if has_next { 1.0 } else { 0.35 })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                GlobalState::suppress_text_selection(cx);
                                cx.stop_propagation();
                            })
                            .child(
                                Button::new("img-viewer-next")
                                    .accessibility_id("tuka.image-viewer.next")
                                    .accessibility_label("下一张图片")
                                    .tooltip("下一张 (→)")
                                    .ghost()
                                    .small()
                                    .disabled(!has_next)
                                    .icon(
                                        Icon::new(IconName::ChevronRight)
                                            .small()
                                            .text_color(fg_bright),
                                    )
                                    .on_click(move |_, _, cx| next_cb(cx)),
                            ),
                    ),
            );
    }

    let mut overlay = v_flex()
        .id("img-viewer-overlay")
        .accessibility_id("tuka.image-viewer")
        .role(Role::Dialog)
        .aria_label(format!("图片预览：{}", current.title))
        .track_focus(focus_handle)
        .absolute()
        .inset_0()
        .size_full()
        .bg(overlay_bg)
        .occlude()
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let key = event.keystroke.key.as_str();
            let key_char = event.keystroke.key_char.as_deref();
            match key {
                "escape" => {
                    cx.stop_propagation();
                    key_close(window, cx);
                }
                "left" => {
                    cx.stop_propagation();
                    key_prev(cx);
                }
                "right" => {
                    cx.stop_propagation();
                    key_next(cx);
                }
                "=" | "+" => {
                    cx.stop_propagation();
                    key_zoom_in(key_stage_bounds.get(), fit_size, cx);
                }
                "-" | "_" => {
                    cx.stop_propagation();
                    key_zoom_out(key_stage_bounds.get(), fit_size, cx);
                }
                "0" => {
                    cx.stop_propagation();
                    key_reset(cx);
                }
                _ => match key_char {
                    Some("+") | Some("=") => {
                        cx.stop_propagation();
                        key_zoom_in(key_stage_bounds.get(), fit_size, cx);
                    }
                    Some("-") => {
                        cx.stop_propagation();
                        key_zoom_out(key_stage_bounds.get(), fit_size, cx);
                    }
                    Some("0") => {
                        cx.stop_propagation();
                        key_reset(cx);
                    }
                    _ => {}
                },
            }
        })
        .child(top_bar)
        .child(stage);

    // Bottom thumbnail strip for quick switching across multi-image galleries.
    if multi {
        let mut strip = h_flex()
            .id("img-viewer-thumbs")
            .w_full()
            .h(THUMB_STRIP_HEIGHT)
            .flex_shrink_0()
            .px_4()
            .py_2()
            .items_center()
            .justify_center()
            .gap_2()
            .overflow_x_scroll()
            .bg(chrome_bg)
            .border_t_1()
            .border_color(chrome_border)
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                GlobalState::suppress_text_selection(cx);
                cx.stop_propagation();
            });

        for (idx, item) in viewer.items.iter().enumerate() {
            let active = idx == viewer.current_index;
            let select_cb = callbacks.on_select.clone();
            strip = strip.child(
                div()
                    .id(named_id(format!("img-viewer-thumb:{idx}")))
                    .role(Role::Button)
                    .aria_label(format!("查看第 {} 张图片：{}", idx + 1, item.title))
                    .flex_shrink_0()
                    .size(px(48.))
                    .rounded_md()
                    .overflow_hidden()
                    .border_2()
                    .border_color(if active {
                        theme.primary
                    } else {
                        Hsla::from(rgba(0xffffff26))
                    })
                    .opacity(if active { 1.0 } else { 0.65 })
                    .hover(|s| s.opacity(1.0))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        GlobalState::suppress_text_selection(cx);
                        cx.stop_propagation();
                    })
                    .on_click(move |_, _, cx| select_cb(idx, cx))
                    .child(
                        img(item.source.clone())
                            .image_cache(thumb_cache)
                            .size_full()
                            .object_fit(ObjectFit::Cover),
                    ),
            );
        }

        overlay = overlay.child(strip);
    }

    overlay
        .focus_trap("image-viewer-trap", focus_handle)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::client::ApiClient;
    use crate::api::types::{EventPart, EventView};
    use crate::sidecar::DaemonEndpoint;

    fn sample_items(n: usize) -> Vec<ImagePreviewItem> {
        (0..n)
            .map(|i| ImagePreviewItem {
                key: format!("img:{i}"),
                source: format!("https://example.com/{i}.png").into(),
                title: format!("Image {i}"),
                open_target: Some(format!("https://example.com/{i}.png")),
            })
            .collect()
    }

    fn make_part(part_type: &str) -> EventPart {
        EventPart {
            part_type: part_type.into(),
            text: String::new(),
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

    #[test]
    fn viewer_navigation_and_zoom_clamp_cleanly() {
        assert!(ImageViewerState::open(vec![], 0).is_none());

        let mut viewer = ImageViewerState::open(sample_items(3), 1).unwrap();
        assert_eq!(viewer.current_index, 1);
        assert!(viewer.has_prev());
        assert!(viewer.has_next());

        viewer.zoom_in();
        assert!(viewer.zoom > 1.0);
        viewer.pan = point(px(40.), px(-20.));

        assert!(viewer.next());
        assert_eq!(viewer.current_index, 2);
        assert!(!viewer.has_next());
        assert_eq!(viewer.zoom, 1.0);
        assert_eq!(viewer.pan, Point::default());
        assert!(!viewer.next());

        assert!(viewer.prev());
        assert_eq!(viewer.current_index, 1);

        for _ in 0..20 {
            viewer.zoom_in();
        }
        assert!((viewer.zoom - MAX_ZOOM).abs() < 0.001);

        for _ in 0..30 {
            viewer.zoom_out();
        }
        assert!((viewer.zoom - MIN_ZOOM).abs() < 0.001);

        viewer.toggle_zoom_fit();
        assert_eq!(viewer.zoom, 1.0);
        viewer.toggle_zoom_fit();
        assert_eq!(viewer.zoom, 2.0);
    }

    #[test]
    fn compute_fit_size_tightly_matches_aspect_ratio_without_letterbox_slack() {
        // Portrait image inside wide stage should shrink width tightly so side backdrop closes.
        let portrait = compute_fit_size(px(1200.), px(800.), Some((400.0, 1000.0)));
        assert!((f32::from(portrait.width) - 320.0).abs() < 0.01);
        assert!((f32::from(portrait.height) - 800.0).abs() < 0.01);

        // Wide landscape image should shrink height tightly so top/bottom backdrop closes.
        let landscape = compute_fit_size(px(1200.), px(800.), Some((2400.0, 600.0)));
        assert!((f32::from(landscape.width) - 1200.0).abs() < 0.01);
        assert!((f32::from(landscape.height) - 300.0).abs() < 0.01);

        // Unknown natural size falls back to max fit bounds.
        let fallback = compute_fit_size(px(1200.), px(800.), None);
        assert_eq!(fallback, size(px(1200.), px(800.)));
    }



    #[test]
    fn lightbox_retained_resources_tracks_sliding_window_and_hold_last_frame() {
        let mut viewer = ImageViewerState::open(sample_items(5), 1).unwrap();
        assert_eq!(
            viewer.prefetch_neighbors(),
            vec![
                gpui::Resource::Uri("https://example.com/2.png".into()),
                gpui::Resource::Uri("https://example.com/0.png".into()),
            ]
        );
        viewer.last_displayed_source = Some(viewer.current().unwrap().source.clone());
        assert!(viewer.select_index(4));
        assert_eq!(
            viewer.retained_resources(false),
            vec![
                gpui::Resource::Uri("https://example.com/4.png".into()),
                gpui::Resource::Uri("https://example.com/3.png".into()),
                gpui::Resource::Uri("https://example.com/1.png".into()),
            ]
        );
        assert_eq!(
            viewer.retained_resources(true),
            vec![
                gpui::Resource::Uri("https://example.com/4.png".into()),
                gpui::Resource::Uri("https://example.com/3.png".into()),
            ]
        );
    }

    #[test]
    fn wheel_and_double_click_zoom_keep_cursor_focal_point_fixed() {
        let mut viewer = ImageViewerState::open(sample_items(1), 0).unwrap();
        let stage = Bounds::new(point(px(0.), px(52.)), size(px(1000.), px(800.)));
        let fit = size(px(800.), px(600.));
        let stage_center = point(px(500.), px(452.));
        let cursor = point(px(700.), px(352.)); // (+200, -100) from stage center

        // Normalized image coordinate under cursor before zoom (at 1.0x, pan = 0).
        let img_u_before = point(
            (cursor.x - stage_center.x - viewer.pan.x) / viewer.zoom,
            (cursor.y - stage_center.y - viewer.pan.y) / viewer.zoom,
        );

        assert!(viewer.zoom_by_wheel_at(2.0, cursor, stage, fit));
        assert!(viewer.zoom > 1.0);
        let img_u_after = point(
            (cursor.x - stage_center.x - viewer.pan.x) / viewer.zoom,
            (cursor.y - stage_center.y - viewer.pan.y) / viewer.zoom,
        );
        assert!((f32::from(img_u_after.x) - f32::from(img_u_before.x)).abs() < 0.01);
        assert!((f32::from(img_u_after.y) - f32::from(img_u_before.y)).abs() < 0.01);

        // Zooming back by the opposite wheel delta returns smoothly to original zoom and pan.
        assert!(viewer.zoom_by_wheel_at(-2.0, cursor, stage, fit));
        assert!((viewer.zoom - 1.0).abs() < 0.01);
        assert!(f32::from(viewer.pan.x).abs() < 0.01);
        assert!(f32::from(viewer.pan.y).abs() < 0.01);

        // Double-click at cursor zooms to 2.0x keeping that exact pixel under cursor.
        viewer.toggle_zoom_fit_at(cursor, stage, fit);
        assert!((viewer.zoom - 2.0).abs() < 0.01);
        assert!((f32::from(viewer.pan.x) - (-200.0)).abs() < 0.01);
        assert!((f32::from(viewer.pan.y) - 100.0).abs() < 0.01);

        // Second double-click resets cleanly back to 1.0x centered.
        viewer.toggle_zoom_fit_at(cursor, stage, fit);
        assert_eq!(viewer.zoom, 1.0);
        assert_eq!(viewer.pan, Point::default());

        // Scrolling past MAX_ZOOM is a no-op and does not drift pan.
        for _ in 0..30 {
            viewer.zoom_by_wheel_at(4.0, cursor, stage, fit);
        }
        assert!((viewer.zoom - MAX_ZOOM).abs() < 0.001);
        let pan_at_max = viewer.pan;
        assert!(!viewer.zoom_by_wheel_at(4.0, cursor, stage, fit));
        assert_eq!(viewer.pan, pan_at_max);
    }

    #[test]
    fn drag_pans_at_any_zoom_and_reaches_zoomed_edges_without_losing_image() {
        let mut viewer = ImageViewerState::open(sample_items(1), 0).unwrap();
        let stage_size = size(px(1000.), px(800.));
        let fit = size(px(800.), px(600.));

        // Dragging works even at 100% zoom.
        assert!(!viewer.end_drag());
        viewer.start_drag(point(px(500.), px(400.)));
        assert!(!viewer.update_drag(point(px(501.), px(401.)), stage_size, fit));
        assert!(viewer.update_drag(point(px(560.), px(430.)), stage_size, fit));
        assert_eq!(viewer.pan, point(px(60.), px(30.)));
        assert!(viewer.end_drag());
        assert!(!viewer.end_drag());

        // At 3x zoom (2400x1800 in 1000x800 stage), far edges (+/-700, +/-500) are easily reachable.
        viewer.reset_transform();
        viewer.set_zoom(3.0);
        viewer.start_drag(point(px(500.), px(400.)));
        assert!(viewer.update_drag(point(px(1200.), px(900.)), stage_size, fit));
        assert_eq!(viewer.pan, point(px(700.), px(500.)));

        // Extreme drag is clamped so at least MIN_VISIBLE_IMAGE_EDGE stays on screen.
        assert!(viewer.update_drag(point(px(9000.), px(9000.)), stage_size, fit));
        assert!(viewer.pan.x < px(1700.));
        assert!(viewer.pan.y < px(1300.));
        assert!(viewer.end_drag());
    }

    #[test]
    fn collects_images_across_user_attachments_and_assistant_markdown() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let mut user_text = make_part("text");
        user_text.text = "look at this".into();
        let mut user_img = make_part("image");
        user_img.name = "shot.png".into();
        user_img.url = "/api/chat/media/abc".into();
        user_img.mime_type = "image/png".into();

        let mut assistant_text = make_part("text");
        assistant_text.text =
            "Here are two:\n\n![Chart](https://example.com/a.png)\n\n- ![Item](https://example.com/b.png)"
                .into();

        let events = vec![
            EventView {
                id: "e1".into(),
                response_id: String::new(),
                invocation_id: "inv1".into(),
                author: "user".into(),
                partial: false,
                reset: false,
                timestamp: String::new(),
                parts: vec![user_text, user_img],
                usage: None,
                error: None,
            },
            EventView {
                id: "e2".into(),
                response_id: String::new(),
                invocation_id: "inv1".into(),
                author: "assistant".into(),
                partial: false,
                reset: false,
                timestamp: String::new(),
                parts: vec![assistant_text],
                usage: None,
                error: None,
            },
        ];
        let vm = SessionViewModel::from_replay(
            "s1".into(),
            "demo".into(),
            "m1".into(),
            "desktop".into(),
            false,
            &events,
        );
        let items = collect_conversation_images(&vm, "", &api, &HashSet::new());
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].title, "shot.png");
        assert_eq!(items[1].title, "Chart");
        assert_eq!(items[2].title, "Item");
    }

    #[test]
    fn collects_subagent_summary_images_and_screenshots_in_order() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let doc = IncrementalMarkdownDoc::from_complete("![SummaryShot](https://example.com/s.png)");
        let shots = vec![PathBuf::from("step1.png"), PathBuf::from("step2.png")];
        let items = collect_subagent_images("agent:inv1:call1", Some(&doc), &shots, "", &api);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].title, "SummaryShot");
        assert_eq!(items[1].title, "step1.png");
        assert_eq!(items[2].title, "step2.png");
    }

    #[test]
    fn collects_step_screenshots_before_summary_and_bottom_gallery() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let doc = IncrementalMarkdownDoc::from_complete("![SummaryShot](https://example.com/s.png)");
        let step_shots = vec![(2, "screenshot".to_owned(), PathBuf::from("shot-2.png"))];
        let shots = vec![PathBuf::from("crop-2.png")];
        let items = collect_subagent_images_with_steps(
            "agent:inv1:call1",
            &step_shots,
            Some(&doc),
            &shots,
            "",
            &api,
        );
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].key, subagent_step_shot_key("agent:inv1:call1", 2));
        assert_eq!(items[0].title, "第 02 步 · screenshot");
        assert_eq!(items[1].title, "SummaryShot");
        assert_eq!(items[2].title, "crop-2.png");
    }

    #[test]
    fn resolves_macos_subagent_screenshot_paths_with_spaces_without_double_encoding() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let raw_path = "/Users/bytedance/Library/Application Support/tuka/computer-runs/ef0f/db3b/screenshots/shot-3.png";
        let encoded_path = "/Users/bytedance/Library/Application%20Support/tuka/computer-runs/ef0f/db3b/screenshots/shot-3.png";
        let file_uri = "file:///Users/bytedance/Library/Application%20Support/tuka/computer-runs/ef0f/db3b/screenshots/shot-3.png";

        for candidate in [raw_path, encoded_path, file_uri] {
            let (source, open_target) =
                resolve_markdown_image_source(candidate, "", &api).expect("should resolve");
            assert_eq!(open_target.as_deref(), Some(raw_path));
            let rendered_uri = match source {
                ImageSource::Resource(gpui::Resource::Uri(uri)) => uri.to_string(),
                _ => panic!("expected uri resource"),
            };
            assert!(
                rendered_uri.contains("Application%20Support"),
                "expected single percent-encoded space in {rendered_uri}"
            );
            assert!(
                !rendered_uri.contains("Application%2520Support"),
                "must not double-encode spaces in {rendered_uri}"
            );
        }

        let doc = IncrementalMarkdownDoc::from_complete(&format!(
            "滚动前：\n\n![滚动前的会话列表]({raw_path})\n\n滚动后：\n\n![滚动后的会话列表]({encoded_path})"
        ));
        let items = collect_markdown_images("turn:1", &doc, "", &api);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "滚动前的会话列表");
        assert_eq!(items[0].open_target.as_deref(), Some(raw_path));
        assert_eq!(items[1].title, "滚动后的会话列表");
        assert_eq!(items[1].open_target.as_deref(), Some(raw_path));
    }

    #[test]
    fn conversation_gallery_keys_match_segmented_assistant_rendering() {
        use serde_json::json;
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:18080".into(),
            token: "tok".into(),
            data_dir: String::new(),
            managed: false,
        });
        let events = serde_json::from_value::<Vec<crate::api::types::EventView>>(json!([
            {"id":"a1","invocationId":"run","author":"assistant","parts":[
                {"type":"thinking","text":"先看第一张图 ![Think1](https://example.com/t1.png)"},
                {"type":"text","text":"![Body1](https://example.com/b1.png)"},
                {"type":"tool_call","callId":"c1","name":"Read"},
                {"type":"thinking","text":"再看第二张图 ![Think2](https://example.com/t2.png)"},
                {"type":"text","text":"![Body2](https://example.com/b2.png)"}
            ]}
        ]))
        .unwrap();
        let vm = SessionViewModel::from_replay(
            "gallery-seg".into(),
            String::new(),
            String::new(),
            String::new(),
            false,
            &events,
        );
        let turn = &vm.turns[0];
        let mut expanded = HashSet::new();
        expanded.insert(turn.segment_thinking_key(0, 0));
        expanded.insert(turn.segment_thinking_key(0, 3));

        let items = collect_conversation_images(&vm, "", &api, &expanded);
        assert_eq!(items.len(), 4);
        assert!(items[0].key.starts_with(&format!(
            "{}:thinkmd:",
            turn.segment_element_id(0, 0)
        )));
        assert!(items[1].key.starts_with(&format!(
            "{}:",
            turn.segment_element_id(0, 1)
        )));
        assert!(items[2].key.starts_with(&format!(
            "{}:thinkmd:",
            turn.segment_element_id(0, 3)
        )));
        assert!(items[3].key.starts_with(&format!(
            "{}:",
            turn.segment_element_id(0, 4)
        )));
    }
}
