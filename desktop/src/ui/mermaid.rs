use gpui::{Hsla, Resource, SharedUri};
use gpui_component::Theme;
use hashlink::LinkedHashMap;
use mermaid_rs_renderer::{
    LayoutConfig, Theme as DiagramTheme, compute_layout, layout::DiagramData,
    measure_svg_dimensions, parse_mermaid_strict, render_svg,
};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, OnceLock};

const URI_PREFIX: &str = "tuka-mermaid://";
const MAX_ENTRIES: usize = 256;
const MAX_SVG_BYTES: usize = 16 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_SOURCE_LINES: usize = 2000;

pub fn is_mermaid_uri(uri: &str) -> bool {
    uri.starts_with(URI_PREFIX)
}

pub struct MermaidThemeSpec {
    dark: bool,
    palette: DiagramTheme,
}

impl MermaidThemeSpec {
    pub fn from_theme(theme: &Theme) -> Self {
        let dark = theme.mode.is_dark();
        let background = hex_or(theme.background, if dark { "#181A1F" } else { "#FFFFFF" });
        let text = hex_or(theme.foreground, if dark { "#F4F4F5" } else { "#18181B" });
        let surface = hex_or(theme.sidebar, if dark { "#1F232B" } else { "#F7F8FA" });
        let border = hex_or(
            theme.muted_foreground,
            if dark { "#94A3B8" } else { "#64748B" },
        );
        let (node, secondary, note) = if dark {
            ("#24354D", "#273448", "#46361D")
        } else {
            ("#EBF2FC", "#E5EDF8", "#FFF1CF")
        };
        let mut palette = if dark {
            DiagramTheme::dark()
        } else {
            DiagramTheme::modern()
        };
        palette.font_family = if cfg!(target_os = "macos") {
            "PingFang SC, Helvetica Neue, Hiragino Sans GB, Arial, sans-serif"
        } else if cfg!(target_os = "windows") {
            "Inter, Segoe UI, HarmonyOS Sans SC, Microsoft YaHei UI, Arial, sans-serif"
        } else {
            "Inter, Noto Sans, Noto Sans CJK SC, DejaVu Sans, sans-serif"
        }
        .into();
        palette.background = background;
        palette.primary_color = node.into();
        palette.primary_text_color = text.clone();
        palette.primary_border_color = border.clone();
        palette.line_color = border.clone();
        palette.secondary_color = secondary.into();
        palette.tertiary_color = surface.clone();
        palette.edge_label_background = palette.background.clone();
        palette.cluster_background = surface.clone();
        palette.cluster_border = border.clone();
        palette.sequence_actor_fill = node.into();
        palette.sequence_actor_border = border.clone();
        palette.sequence_actor_line = border.clone();
        palette.sequence_note_fill = note.into();
        palette.sequence_note_border = border.clone();
        palette.sequence_activation_fill = secondary.into();
        palette.sequence_activation_border = border.clone();
        palette.text_color = text.clone();
        palette.git_colors = if dark {
            [
                "#8BB9FF", "#71DDBA", "#FFBB7C", "#E0A7FF", "#F7DC76", "#76DEE8", "#FFA4C1",
                "#BCD980",
            ]
        } else {
            [
                "#235BB0", "#146C56", "#9B4215", "#76339C", "#785800", "#006477", "#A42F58",
                "#45651C",
            ]
        }
        .map(str::to_owned);
        palette.git_inv_colors = std::array::from_fn(|_| palette.background.clone());
        palette.git_branch_label_colors =
            std::array::from_fn(|_| if dark { "#101620" } else { "#FFFFFF" }.into());
        palette.git_commit_label_color = text.clone();
        palette.git_commit_label_background = surface.clone();
        palette.git_tag_label_color = text.clone();
        palette.git_tag_label_background = surface;
        palette.git_tag_label_border = border.clone();
        palette.pie_title_text_color = text.clone();
        palette.pie_section_text_color = text.clone();
        palette.pie_legend_text_color = text;
        palette.pie_stroke_color = palette.background.clone();
        palette.pie_outer_stroke_color = border;
        Self { dark, palette }
    }

    pub fn theme_signature(&self) -> String {
        let mut hash = Sha256::new();
        hash.update([u8::from(self.dark)]);
        // Hash the complete renderer palette, including font and per-diagram colors.
        hash.update(serde_json::to_vec(&self.palette).expect("Mermaid palette is serializable"));
        format!("{:x}", hash.finalize())[..16].to_owned()
    }
}

fn hex_or(color: Hsla, fallback: &str) -> String {
    if color.a <= 0.01 {
        return fallback.to_owned();
    }
    let rgb = color.to_rgb();
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
    format!(
        "#{:02X}{:02X}{:02X}",
        channel(rgb.r),
        channel(rgb.g),
        channel(rgb.b)
    )
}

struct CachedTheme {
    key: (bool, Hsla, Hsla, Hsla, Hsla),
    spec: Arc<MermaidThemeSpec>,
    signature: SharedUri,
}

fn cached_theme_spec(theme: &Theme) -> (Arc<MermaidThemeSpec>, SharedUri) {
    static CACHE: OnceLock<Mutex<Option<CachedTheme>>> = OnceLock::new();
    let key = (
        theme.mode.is_dark(),
        theme.background,
        theme.foreground,
        theme.sidebar,
        theme.muted_foreground,
    );
    let mut guard = CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = guard.as_ref()
        && cached.key == key
    {
        return (cached.spec.clone(), cached.signature.clone());
    }
    let spec = Arc::new(MermaidThemeSpec::from_theme(theme));
    let signature = SharedUri::from(spec.theme_signature());
    *guard = Some(CachedTheme {
        key,
        spec: spec.clone(),
        signature: signature.clone(),
    });
    (spec, signature)
}

pub struct MermaidResource {
    pub resource: Resource,
    pub compile_error: Option<String>,
}

#[cfg(test)]
impl MermaidResource {
    fn uri(&self) -> &str {
        match &self.resource {
            Resource::Uri(uri) => uri.as_ref(),
            _ => unreachable!("MermaidResource always wraps Resource::Uri"),
        }
    }
}

type CompiledSvg = Result<Arc<[u8]>, String>;

struct Diagram {
    source: Arc<str>,
    theme: Arc<MermaidThemeSpec>,
    compiled: OnceLock<CompiledSvg>,
}

struct Entry {
    diagram: Arc<Diagram>,
    svg_bytes: usize,
}

#[derive(Default)]
struct MermaidRegistry {
    entries: LinkedHashMap<SharedUri, Entry>,
    svg_bytes: usize,
}

impl MermaidRegistry {
    fn trim(&mut self) {
        while self.entries.len() > MAX_ENTRIES || self.svg_bytes > MAX_SVG_BYTES {
            let Some((_, oldest)) = self.entries.pop_front() else {
                break;
            };
            self.svg_bytes -= oldest.svg_bytes;
        }
    }
}

fn registry() -> &'static Mutex<MermaidRegistry> {
    static REGISTRY: OnceLock<Mutex<MermaidRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

pub fn register_mermaid_diagram(source: &str, theme: &Theme) -> MermaidResource {
    let source_hash = format!("{:x}", Sha256::digest(source));
    register_mermaid_diagram_with_hash(source, &source_hash, theme)
}

pub fn register_mermaid_diagram_with_hash(
    source: &str,
    source_hash: &str,
    theme: &Theme,
) -> MermaidResource {
    let (spec, signature) = cached_theme_spec(theme);
    let uri = SharedUri::from(format!("{URI_PREFIX}{signature}/{source_hash}"));
    let mut state = registry().lock().unwrap_or_else(|e| e.into_inner());
    let compile_error = if let Some(entry) = state.entries.to_back(&uri) {
        entry
            .diagram
            .compiled
            .get()
            .and_then(|res| res.as_ref().err().cloned())
    } else {
        let compiled = OnceLock::new();
        let initial_error = if source.len() > MAX_SOURCE_BYTES {
            let msg = "源码超过 256 KiB".to_owned();
            let _ = compiled.set(Err(msg.clone()));
            Some(msg)
        } else {
            None
        };
        let source = if initial_error.is_some() {
            Arc::from("")
        } else {
            Arc::from(source)
        };
        state.entries.insert(
            uri.clone(),
            Entry {
                diagram: Arc::new(Diagram {
                    source,
                    theme: spec,
                    compiled,
                }),
                svg_bytes: 0,
            },
        );
        initial_error
    };
    state.trim();
    MermaidResource {
        resource: Resource::Uri(uri),
        compile_error,
    }
}

pub fn render_registered_svg(uri: &str) -> CompiledSvg {
    let key = SharedUri::from(uri.to_owned());
    let diagram = {
        let mut state = registry().lock().unwrap_or_else(|e| e.into_inner());
        state
            .entries
            .to_back(&key)
            .ok_or("图表已移出缓存")?
            .diagram
            .clone()
    };
    // Inline and lightbox workers share the same result, including parse errors.
    let result = diagram
        .compiled
        .get_or_init(|| compile_mermaid_to_svg(&diagram.source, &diagram.theme).map(Arc::from));
    if let Ok(svg) = result {
        let mut state = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.get_mut(&key)
            && Arc::ptr_eq(&entry.diagram, &diagram)
            && entry.svg_bytes == 0
        {
            entry.svg_bytes = svg.len();
            state.svg_bytes += svg.len();
            state.trim();
        }
    }
    result.clone()
}

pub fn compile_mermaid_to_svg(source: &str, spec: &MermaidThemeSpec) -> Result<Vec<u8>, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("源码超过 256 KiB".into());
    }
    if source.lines().take(MAX_SOURCE_LINES + 1).count() > MAX_SOURCE_LINES {
        return Err("源码超过 2000 行".into());
    }
    if source.trim().is_empty() {
        return Err("图表源码为空".into());
    }

    std::panic::catch_unwind(|| {
        let parsed = parse_mermaid_strict(source).map_err(|err| {
            err.to_string()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(180)
                .collect::<String>()
        })?;
        if parsed.graph.nodes.len() > 512 || parsed.graph.edges.len() > 1024 {
            return Err("图表超过 512 个节点或 1024 条连线".into());
        }
        let config = LayoutConfig::default();
        let layout = compute_layout(&parsed.graph, &spec.palette, &config);
        if let DiagramData::Error(error) = &layout.diagram {
            return Err(error.message.chars().take(180).collect());
        }
        let dims = measure_svg_dimensions(&layout, &config, None);
        if ![
            dims.width,
            dims.height,
            dims.viewbox_width,
            dims.viewbox_height,
        ]
        .into_iter()
        .all(|size| size.is_finite() && size > 0.0)
        {
            return Err("图表尺寸无效".into());
        }
        let svg = render_svg(&layout, &spec.palette, &config);
        if svg.len() > MAX_SVG_BYTES || svg.contains("<image") || svg.contains("<feImage") {
            return Err("图表 SVG 过大或包含图片资源".into());
        }
        Ok(svg.into_bytes())
    })
    .unwrap_or_else(|_| Err("图表布局出现异常".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::{ThemeColor, ThemeMode};

    fn light_spec() -> MermaidThemeSpec {
        MermaidThemeSpec::from_theme(&Theme::default())
    }

    #[test]
    fn renders_nested_flowchart_with_cjk_and_line_breaks() {
        let source = r#"flowchart TB
    Clients["客户端"]
    subgraph Service["服务端"]
        Daemon["tukad"]
        subgraph Internal["内部组件"]
            Work["internal/work"]
            Begin["work.Begin<br/>命令解析与状态恢复"]
            SQLite[("SQLite")]
        end
    end
    Clients --> Daemon --> Work --> Begin --> SQLite"#;
        let svg = compile_mermaid_to_svg(source, &light_spec()).unwrap();
        let text = std::str::from_utf8(&svg).unwrap();
        for expected in [
            "<svg",
            "客户端",
            "服务端",
            "内部组件",
            "work.Begin",
            "命令解析与状态恢复",
            "SQLite",
        ] {
            assert!(text.contains(expected), "{expected} missing from SVG");
        }
        assert!(!text.contains("<foreignObject"));
        assert!(!text.contains("&lt;br"));
        usvg::Tree::from_data(&svg, &usvg::Options::default()).unwrap();
    }

    #[test]
    fn renders_common_diagram_types() {
        for source in [
            "sequenceDiagram\n    Alice->>Bob: 你好\n    Note right of Bob: 收到",
            "stateDiagram-v2\n    [*] --> Idle\n    Idle --> Running",
            "classDiagram\n    Animal <|-- Dog\n    Animal : +eat()",
            "erDiagram\n    CUSTOMER ||--o{ ORDER : places",
            "pie title Distribution\n    \"A\" : 40\n    \"B\" : 60",
            "gitGraph\n    commit\n    branch feature\n    checkout feature\n    commit",
        ] {
            let svg = compile_mermaid_to_svg(source, &light_spec())
                .unwrap_or_else(|err| panic!("{source}: {err}"));
            usvg::Tree::from_data(&svg, &usvg::Options::default())
                .unwrap_or_else(|err| panic!("{source}: {err}"));
        }
    }

    #[test]
    fn hashes_theme_mode_and_palette() {
        let mut light = Theme::from(ThemeColor::light().as_ref());
        light.mode = ThemeMode::Light;
        let mut dark = Theme::from(ThemeColor::dark().as_ref());
        dark.mode = ThemeMode::Dark;
        let light_spec = MermaidThemeSpec::from_theme(&light);
        let dark_spec = MermaidThemeSpec::from_theme(&dark);
        assert_ne!(light_spec.palette.background, dark_spec.palette.background);
        assert_ne!(
            light_spec.palette.primary_text_color,
            dark_spec.palette.primary_text_color
        );
        assert_ne!(light_spec.theme_signature(), dark_spec.theme_signature());

        let mut changed = light.clone();
        changed.background = gpui::rgb(0xeff3f8).into();
        assert_ne!(
            light_spec.theme_signature(),
            MermaidThemeSpec::from_theme(&changed).theme_signature()
        );
        assert_eq!(
            light_spec.theme_signature(),
            MermaidThemeSpec::from_theme(&light).theme_signature()
        );
        let source = "flowchart LR\n A --> B";
        assert_ne!(
            register_mermaid_diagram(source, &light).uri(),
            register_mermaid_diagram(source, &dark).uri()
        );
    }

    #[test]
    fn rejects_and_caches_invalid_or_excessive_source() {
        let theme = Theme::default();
        let source = "flowchart LR\n subgraph Unclosed\n A --> B";
        let hash = format!("{:x}", Sha256::digest(source));
        let diagram = register_mermaid_diagram_with_hash(source, &hash, &theme);
        assert_eq!(diagram.uri(), register_mermaid_diagram(source, &theme).uri());
        assert!(diagram.compile_error.is_none());
        let error = render_registered_svg(diagram.uri()).unwrap_err();
        let reregistered = register_mermaid_diagram_with_hash(source, &hash, &theme);
        assert_eq!(reregistered.compile_error, Some(error.clone()));
        assert_eq!(render_registered_svg(diagram.uri()).unwrap_err(), error);

        let oversized = "X".repeat(MAX_SOURCE_BYTES + 1);
        let oversized_diagram = register_mermaid_diagram(&oversized, &theme);
        assert!(
            oversized_diagram
                .compile_error
                .as_deref()
                .is_some_and(|err| err.contains("256 KiB"))
        );

        let spec = light_spec();
        let too_many_nodes = format!(
            "flowchart LR\n{}",
            (0..513).map(|i| format!(" N{i};")).collect::<String>()
        );
        let too_many_edges = format!("flowchart LR\n{}", " A --> B;\n".repeat(1025));
        for (source, expected) in [
            ("  \n".to_owned(), "为空"),
            ("X".repeat(MAX_SOURCE_BYTES + 1), "256 KiB"),
            ("\n".repeat(MAX_SOURCE_LINES + 1), "2000 行"),
            (too_many_nodes, "512 个节点"),
            (too_many_edges, "1024 条连线"),
        ] {
            let error = compile_mermaid_to_svg(&source, &spec).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn reuses_compiled_svg_for_the_same_uri() {
        let theme = Theme::default();
        let diagram = register_mermaid_diagram("flowchart LR\n Input --> Output", &theme);
        let registered_again = register_mermaid_diagram("flowchart LR\n Input --> Output", &theme);
        assert_eq!(diagram.uri(), registered_again.uri());
        let inline = render_registered_svg(diagram.uri()).unwrap();
        let preview = render_registered_svg(registered_again.uri()).unwrap();
        assert!(Arc::ptr_eq(&inline, &preview));
    }

    #[test]
    fn rasterizes_screenshot_flowchart_in_light_and_dark_themes() {
        let source = r#"flowchart TB
    subgraph Clients["客户端"]
        Desktop["Desktop · Rust/GPUI"]
        Web["Web · React"]
        Android["Android · Compose"]
    end

    subgraph Daemon["tukad"]
        API["HTTP Chat / SSE"]
        Begin["work.Begin<br/>命令解析与状态恢复"]
        Agent["ADK Agent"]

        subgraph Work["internal/work"]
            BM["BeforeModel<br/>提示词与工具声明"]
            BT["BeforeTool<br/>权限拦截"]
            WA["write_artifact"]
            UT["update_todos"]
            RA["read_artifact"]
            Snapshot["activeWorkV1<br/>当前工作快照"]
        end

        Session["ADK Session Service"]
        SQLite[("SQLite")]
    end

    Desktop --> API
    Web --> API
    Android --> API
    API --> Begin --> Agent
    Agent --> BM
    Agent --> BT
    Agent --> WA
    Agent --> UT
    Agent --> RA
    WA --> Snapshot
    UT --> Snapshot
    Agent --> Session --> SQLite"#;

        let mut light = Theme::from(ThemeColor::light().as_ref());
        light.mode = ThemeMode::Light;
        let mut dark = Theme::from(ThemeColor::dark().as_ref());
        dark.mode = ThemeMode::Dark;
        let renderer = gpui::SvgRenderer::new(Arc::new(()));

        for (name, theme) in [("light", &light), ("dark", &dark)] {
            let spec = MermaidThemeSpec::from_theme(theme);
            let svg = compile_mermaid_to_svg(source, &spec).unwrap();
            let rendered = renderer.render_single_frame(&svg, 1.0).unwrap();
            let sz = rendered.size(0);
            assert!(sz.width.0 > 100 && sz.height.0 > 100, "{name}: {sz:?}");
            let bgra = rendered.as_bytes(0).unwrap();
            let first = &bgra[0..4];
            assert!(
                bgra.chunks_exact(4).any(|px| px != first),
                "{name}: expected non-uniform rendered pixels"
            );
        }
    }

    #[test]
    fn evicts_least_recently_used_entries_under_both_limits() {
        let diagram = Arc::new(Diagram {
            source: Arc::from("flowchart LR\n A --> B"),
            theme: Arc::new(light_spec()),
            compiled: OnceLock::new(),
        });
        let mut state = MermaidRegistry::default();
        let key = |i| SharedUri::from(format!("{URI_PREFIX}test/{i}"));
        for i in 0..=MAX_ENTRIES {
            state.entries.insert(
                key(i),
                Entry {
                    diagram: diagram.clone(),
                    svg_bytes: 0,
                },
            );
        }
        state.entries.to_back(&key(0)).unwrap();
        state.trim();
        assert_eq!(state.entries.len(), MAX_ENTRIES);
        assert!(!state.entries.contains_key(&key(1)));
        assert!(state.entries.contains_key(&key(0)));

        state.entries.get_mut(&key(2)).unwrap().svg_bytes = MAX_SVG_BYTES;
        state.entries.get_mut(&key(3)).unwrap().svg_bytes = 1;
        state.svg_bytes = MAX_SVG_BYTES + 1;
        state.trim();
        assert!(!state.entries.contains_key(&key(2)));
        assert!(state.entries.contains_key(&key(3)));
        assert_eq!(state.svg_bytes, 1);
    }
}
