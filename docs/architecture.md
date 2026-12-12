# 系统架构、存储模型与打包签名指南

本文档面向希望深入了解 Tuka 内部架构、多模型栈、零外部依赖本地存储、打包签名策略以及完整测试验证流程的开发者。

方案和完工说明按版本写入数据目录；SQLite 事件保存目录引用、审批与结构化 Todo。删除聊天不删除正式文件。详见[会话工作产物](work-artifacts.md)。

---

## 1. 整体架构

Tuka 采用 **原生前端（Rust + GPUI） + 本地引擎 Sidecar（Go ADK v2） + 独立子代理 Worker** 的三层进程架构：

```mermaid
flowchart TB
    subgraph Desktop["Tuka 桌面端 (Rust + GPUI / gpui-component)"]
        UI["三栏工作台 / 检视器 / 偏好设置 / 系统托盘"]
        SidecarMgr["SidecarManager (单实例锁 + 生命周期托管)"]
    end

    subgraph Daemon["tukad 本地引擎 (Go Google ADK v2)"]
        HTTP["Loopback HTTP + SSE API\n(随机空闲端口 + 32B Bearer Token)"]
        Models["多模型路由与弹性重试栈\nOpenAI / DeepSeek / Grok / Gemini"]
        Tools["核心工具集\nFiles / rg / Shell / WebFetch / Search / ask_user"]
        Feishu["飞书 WebSocket 长连接"]
        Sched["定时任务调度器"]
        Control["ControlRun 队列 & Relay"]
    end

    subgraph Storage["零外部依赖本地存储 (<data_dir>)"]
        DB["SQLite WAL (sessions/tuka.db)\n会话 / 项目 / 导航 / 绑定 / 定时任务"]
        Media["media/blobs/ (SHA-256 内容寻址)"]
        Mem["memory/ (Markdown 笔记 + Redo Journal)"]
        Evidence["browser-runs/ & computer-runs/\n(events.jsonl + screenshots/)"]
    end

    subgraph Workers["独立隔离 Worker (tukad --automation-worker)"]
        BA["browser_agent + agent-browser\n→ Browser Bridge MV3 / CDP → Edge/Chrome"]
        CA["computer_agent\n→ win-ctl (Rust) / mac-ctl (Swift)"]
    end

    Ext["外部 Coding Agent\n(Antigravity / Claude Code / Codex)"]

    UI <--> HTTP
    SidecarMgr -- "stdin 传 32B Token & 监控父进程退出" --> Daemon
    HTTP --> Models & Tools & Control
    Daemon <--> DB & Media & Mem & Evidence
    Feishu <--> HTTP
    Sched --> HTTP
    Control -- "私有 stdio 通道 (无 API Key)" --> BA & CA
    Ext -- "tukad browser run / tukad computer-use run|mcp" --> HTTP
```

### macOS 原生电脑操控

`computer_agent` 隔离快照与视觉回读，`tukad` 串行调用 `mac-ctl` 并在写前校验能力版本。CLI 与原生 MCP 共用 Swift `Engine`；只读使用 AX / ScreenCaptureKit，写入按动作选择 AX、定向进程事件或临时激活。详见[分层架构与失败语义](background-automation.md)。

### Sidecar 安全握手与单实例保护

- **单实例文件锁**：桌面端通过 `<data_dir>/desktop.lock` 持有 OS 级独占锁（并写入 `desktop.pid`），重复启动会自动激活已有窗口；开发调试时可通过指定独立 `TUKA_DATA_DIR` 或 `TUKA_ALLOW_MULTI_INSTANCE=1` 并行运行。
- **随机端口与 stdin Token 握手**：桌面端拉起 `tukad` 时传入 `--addr 127.0.0.1:0 --token-stdin --watch-stdin`，通过 stdin 写入 32 字节随机十六进制 Bearer Token，由 `tukad` 在 stdout 返回实际监听地址；当桌面端退出导致 stdin 关闭时，`tukad` 自动优雅退出。
- **子进程凭据隔离**：本地 Shell 工具与 `--automation-worker` 均不会接收模型 API Key 或 Daemon Bearer Token。

---

## 2. 多模型引擎与弹性上下文

Tuka 原生适配四类主流模型 Provider，并在 `daemon/internal/harness/models.go` 中构建统一模型栈：

| Provider | 协议 / 接入方式 | 特色能力 |
| :--- | :--- | :--- |
| **OpenAI** | Responses API（API Key 或 Sign in with ChatGPT OAuth） | 支持自定义 `BaseURL`（OAuth 锁定官方端点）、高思考级别、上下文自动压缩、Prompt Cache 诊断 |
| **DeepSeek** | Responses 兼容接口 | 固定使用 `deepseek-flash` 处理文字和图片，自动桥接联网搜索模型 |
| **Grok (xAI)** | Responses API | 内置原生 Hosted Web Search，支持高上下文预算 |
| **Google Gemini** | Vertex AI（API Key / GCP ADC / 服务账号 JSON）或 Google AI Studio | 支持 Thought Signatures 保留、原生 Web Search、超大上下文窗口 |

- **DeepSeek 配置**：仍可设置 API Key 和 Base URL；旧的 `DEEPSEEK_MODEL`、`DEEPSEEK_VISION_MODEL`、`deepseek.model`、`deepseek.visionModel` 不再生效。
- **专用桥接通道**包括主对话（`ThinkingHigh`）、上下文压缩、辅助任务、长期记忆提炼（`ThinkingMedium`）、联网搜索（`ThinkingLow` + `HostedToolWebSearch`）与自动化子代理（`ThinkingLow`）。上下文压缩使用独立派生通道，继承主模型及其思考强度，`HostedTools` 为空，超时为 8 分钟。`AuxiliaryLLM`（`ThinkingOff`）用于标题生成、图像检查等辅助任务。
- **弹性重试与退避**：普通瞬态故障最多重试 3 次（1s–4s 退避）；遇到限流（429）自动扩展至最多 6 次指数退避（2s–30s）。
- **本地上下文压缩（Compaction）**采用 ADK 尾留压缩策略，自动压缩早期上下文并保留最近事件。默认在估算占用达到输入 Token 预算的 **90%** 时触发；可以通过 `context.triggerRatio` 显式覆盖（`0 < triggerRatio <= 0.95`）。`eventRetentionSize` 默认为 `10`。用于工程交接的自定义 `Summarizer` 跳过 `Thought`，完整保留前序压缩摘要（`seed`），并从中间截断超长工具字段以保留首尾。自动化子代理 browser_agent 与 computer_agent 在任务启动时按各自实际模型、输出预算和目录快照计算阈值，不继承父会话的选模覆盖。进程内和独立 Worker 共享相同的计算规则。
  - **会话模型额度**：HTTP/SSE 对话和空闲压缩按会话选中的模型查目录。独立输入额度可直接使用，共享上下文窗口扣除请求实际设置的输出预算（ChatGPT OAuth 不发送 `max_output_tokens`）。显式配置的 `maxInputTokens` 仍是上限；同连接刷新失败保留上次成功的额度；缺少数据时仅对已核实的官方端点和精确模型 ID 使用内置规格，再回退到用户配置或 Provider 默认输入预算。设置页与运行时仅复用相同连接的目录，草稿结果不缓存。切到较小窗口时先用已组装的首个请求检查能否放下；预计超限时提示切回刚才的模型，不先压缩历史、不保存切换。ADK 首条用户事件仅在当前调用中预览，检查通过后与会话选模一起落库；拒绝时 SSE 返回 `model_switch_context_exceeded`，桌面端恢复输入和附件，不自动重发。
  - 摘要请求跟随被压缩的实际模型，先估算模板和完整摘要，必要时重新截断近期记录，不裁掉 seed；如仍无法容纳则不向上游发送超限请求。飞书、定时任务在调用前绑定默认模型预算。
  - **闲时自动压缩（Idle Compaction）**：可通过桌面端「设置 → 模型与密钥 → 闲时自动压缩上下文」开关实时启停（无需重启引擎），或通过 `config.json` 的 `context.idleCompactionEnabled` / `context.idleCompactionMinutes`（默认 `20` 分钟）/ `context.idleCompactionMinTokens`（默认 `85000`）及环境变量 `TUKA_IDLE_COMPACTION_ENABLED` / `TUKA_IDLE_COMPACTION_MINUTES` / `TUKA_IDLE_COMPACTION_MIN_TOKENS` 配置。开启后，后台调度器仅扫描近期静置超过空闲时长、未归档、非运行且无挂起人工确认的本地压缩会话。尾留事件数为 `min(eventRetentionSize, 4)`，默认保留最近 4 条原始事件，并在不持锁的状态下为更早的事件生成交接摘要。提交前原子复核会话未发生并发变化，并校验压缩后 Token 显著下降，以减少 Prompt Cache 过期后的重算量。写入的压缩事件不刷新会话活跃时间与未读状态，并在三端时间线展示「空闲时已压缩上下文 · 压缩前 → 压缩后」。单会话空闲压缩一旦发生错误，会将其加入黑名单并跳过该会话的后续空闲压缩，不影响其他会话。
    - 空闲扫描取 `idleCompactionMinTokens` 与当前模型前台压缩阈值的 **80%** 中较小者作为起点，仍要求有足够多的新历史且压缩后明显缩小。
  - 本地阈值以**本次真实候选请求**为准：对系统指令、摘要、保留历史、工具声明、实际工具回填和明文回放离线分词；图片和不透明回放项估算余量，不把 URL 或密文当作提示词。本地 PDF 按可读取的页数估算，无法读页数则使用固定预留，不为估算下载外链。摘要期间到达的实时引导在发送主模型请求前合并，并计入最终估算。近期开销修正来自同后端、同模型版本、同工具配置下的可信首步输入；没有足够样本则使用本地估算，不另外请求远程分词。托管搜索与工具循环的累计用量不参与本地触发。
  - 「预计输入」和「服务端末步占用」是单次请求的读数，不跨工具步骤相加，也不是运行时上下文峰值。桌面端将末次读数放在整轮用量明细中，Web 和 Android 仍在原有用量栏展示。
- **OpenAI Prompt Cache 与 Sign in with ChatGPT（SIWC）路由约定**：
  - **系统提示词位置（GPT-6.2 差异）**：GPT-6.1 及以前版本将 Responses API 顶层 `instructions` 拼在前缀，可正常参与 Prompt Cache；但从 **GPT-6.2（如 `gpt-6.2-sol`）** 起，顶层 `instructions` 被服务端追加到 `input` 尾部且**永远不进缓存**，每轮均按全价未缓存输入计费。因此 `OpenAIOAuthProfile`（`daemon/internal/model/provider/openairesponses/backend.go`）统一将所有 `system` 消息（含开头与轮中）映射为 `input` 中的 `role: "developer"` 消息，不再抽到顶层 `instructions`。
  - **缓存路由粘性（`prompt_cache_key` vs `session_id` 请求头）**：标准 OpenAI API Key 通道通过请求体 `prompt_cache_key` 做缓存亲和路由与隔离统计；而 Sign in with ChatGPT（`chatgpt.tokens.use.direct`）虽然同样请求 `https://api.openai.com/v1/responses`，底层实际经 Codex 后端调度（响应头返回 `x-codex-*`），其节点亲和路由依赖 **HTTP 请求头 `session_id`**。若仅传请求体 `prompt_cache_key` 而不带 `session_id` 头，多轮请求会被打散到不同推理节点导致缓存命中率退化（实测对照组 0% vs 带 `session_id` + `developer` 达 97%+）。因此 `OpenAIOAuthProfile` 会将稳定的 `PromptCacheKey` 同步写入 `session_id` HTTP 请求头（DeepSeek / Grok 不发送该头）。
  - **Prompt Cache 诊断开关**：可通过环境变量 `OPENAI_PROMPT_CACHE_DIAGNOSTICS=true` 开启自动对比诊断；`openairesponses.Backend` 会按 `PromptCacheKey` 追踪上一轮 `response_id`，并在后续请求中仅发送 `prompt_cache_options.comparison_response_id`（刻意省略 `mode`/`ttl`，因 `gpt-6.2-sol` 会以 HTTP 400 拒绝这两个字段）。服务端返回的 `prompt_cache_diagnostics` 会输出结构化日志（`cache_miss` 打 `Warn`）并持久化到事件 `custom_metadata["tuke.prompt_cache.diagnostics"]`。注：SIWC 路径强制 `store=false`，服务端当前返回 `unavailable`；标准 API Key 且 `store=true` 时可返回具体的 `cache_hit` / `cache_miss` 及 `reason`。
- **系统提示词设计原则（面向现代推理 / 编码模型）**：
  - **留边界、砍微操（Less is More）**：现代 GPT（GPT-5+/Codex）与 Gemini 推理模型会高度字面化地遵循指令。主系统提示词（`daemon/internal/agentapp/agent.go`）只写清不可违背的**硬红线**（安全、权限边界、事实性、停止条件）与高层次目标，不编写过程级微操（如“修改前核对 git 状态”、“每步如何切片读文件”），避免字面严格遵循叠加自回归惯性诱发机械重复调用（历史上曾因“修改前核对 git 状态”在并行改动场景下触发上百次重复 `git status --short` 前缀）。
  - **优先做减法而非“补丁叠补丁”**：排查 Agent 异常行为时，优先删减冲突或过细的旧规则、审视工具描述与思考强度配置，而非针对个案继续堆叠反面禁令，防止过度提示（over-prompting）稀释注意力或制造新的死板行为。
  - **压缩提示词只记录客观切片事实**：`daemon/internal/contextcompact/summarizer.go` 只定义紧凑、客观的历史切片检查点格式（不复读系统指令、根 `AGENTS.md`/`TUKA.md` 与 `activeWorkV1` 工作快照；保留精确锚点与最新有效验证结果；仅客观记录截至该切片的未验证项与阻塞，不给主 Agent 编排指令式审查清单，且因尾留原文可能包含更新的交付与完工说明，禁止断言“当前尚未交付或缺少 walkthrough”）。
- **可选可观测性（Telemetry）**：支持通过环境变量或 `config.json` 的 `telemetry` 字段开启 OpenTelemetry / APMPlus OTLP 上报，记录 LLM Span 与 Token 指标。

---

## 3. 本地数据目录结构（`<data_dir>`）

Tuka **零 MySQL 依赖、零对象存储 / media-gateway 依赖**，全部状态存储在用户本地应用数据目录（优先级：`TUKA_DATA_DIR` > 系统配置目录 `tuka` > `~/.tuka`）：

```text
<data_dir>/
├── config.json                  # 本地配置与密钥（Unix 0600，界面返回脱敏视图）
├── desktop-ui.json              # 桌面端主题、侧栏/检视器开关与窗口位置记忆
├── desktop.lock / desktop.pid   # 单实例进程锁
├── computer-endpoint.json       # Loopback 地址与令牌（供外部 CLI/MCP 动态发现，0600）
├── browser-extension/           # 自动生成的 Tuka Browser Bridge MV3 扩展（含本地令牌）
├── sessions/
│   └── tuka.db                  # SQLite WAL 主数据库（会话、项目、导航、配对、定时任务、媒体索引）
├── media/
│   └── blobs/                   # SHA-256 内容寻址附件存储（会话中仅存 tuka-media://<sha256>）
├── memory/                      # 本地长期记忆 Markdown 文件与崩溃恢复 Redo 日志
├── browser-runs/                # 浏览器子代理独立运行证据（events.jsonl + screenshots/）
├── computer-runs/               # 桌面操控子代理独立运行证据（events.jsonl + screenshots/）
└── logs/                        # tukad.log 与崩溃日志
```

> 图片与文档附件落盘为 `media/blobs/<sha256>`，SQLite 会话中仅引用 `tuka-media://<sha256>`，仅在发送给大模型时按需实时编码为 Base64 Data URI，避免数据库体积膨胀。

---

## 4. 打包、内置工具与平台签名

### macOS 自包含应用与持久签名

```bash
./scripts/bundle-macos.sh            # 生成 dist/Tuka.app
./scripts/bundle-macos.sh --install  # 生成并安装到 /Applications/Tuka.app
open /Applications/Tuka.app
```

- **内置 ripgrep（`rg`）与 `agent-browser`**：打包脚本会构建并内置 `rg`，并下载校验固定版本的原生 `agent-browser` 二进制至与 `tukad` 同目录（一并纳入持久证书签名与最小 `PATH` 验证）；文件搜索与浏览器子代理均优先使用同目录随附二进制，因此从 Finder 直接启动或在新机器安装时无需依赖 Homebrew / Node.js `PATH`。
- **持久化本地签名证书**：
  - 默认在用户登录钥匙串中创建并复用名为 `Tuka Local Code Signing` 的证书（也可通过环境变量 `TUKA_CODESIGN_IDENTITY` 指定）。
  - 首次解析后，脚本会将证书指纹固定记录在 `~/Library/Application Support/Tuka/codesign-identity`。若后续证书或私钥缺失、或签名身份发生变化，打包会**直接失败**，不会静默生成替代证书，也不会降级为 ad-hoc 签名——从而避免重装应用后 macOS「辅助功能」「屏幕录制」等 TCC 权限反复失效。
  - App、`tukad`（含 worker）与 `mac-ctl` 均保持固定标识符，打包时逐一检查 designated requirement 不依赖构建产物 `cdhash`。重装请沿用同一证书与安装位置，迁移机器时需导出并恢复原签名身份（系统权限仍由 macOS TCC 管理，签名校验不能代替实机授权验证）。

### Windows 自包含打包与最小 PATH 校验

```powershell
.\scripts\bundle-windows.ps1          # 生成 dist\Tuka
.\scripts\bundle-windows.ps1 -Install # 覆盖安装到 %LOCALAPPDATA%\Programs\Tuka 并创建开始菜单快捷方式
```

- 安装包自包含 `tuka.exe`、`tukad.exe`、`win-ctl.exe`、固定版本 `rg.exe`、经 SHA-256 校验的原生 `agent-browser.exe` 及 `builtin-skills/`。
- 打包阶段会自动运行**无外部 ripgrep / agent-browser PATH** 的回归测试，并校验 `rg.exe` 与 `agent-browser.exe` 在仅包含 Windows 系统目录的最小 `PATH` 下可正常执行；任意构建或校验失败都会立即终止打包，不会继续覆盖现有安装。
- Windows、macOS 与 Android 共用 `desktop/Cargo.toml` 的 SemVer，用不同 tag metadata 分别发布（`vX.Y.Z+windows` / `vX.Y.Z+macos` / `vX.Y.Z+android.code.N`）。`bundle-windows.ps1 -Version <X.Y.Z>`（或未传时读取该版本）会在 `dist/Tuka/version.txt` 写入版本。正式发布使用仓库根目录的 `npm run release:windows`，在本机用 Inno Setup 生成 `Tuka-Setup-*.exe` 并创建 `vX.Y.Z+windows` GitHub Release，不经过 GitHub Actions。详见 [`docs/deployment.md`](deployment.md)。

---

## 5. 三端时间线与执行过程渲染差异（刻意为之）

`daemon/internal/api/projection.go` 向所有客户端下发完全一致的有序 `EventView.Parts`（按实际发生顺序保留 `thinking`、`text`、`hosted_tool_status`、`tool_call` 等片段，并在非流式完成态过滤仅含空白字符的 `text`/`thinking`）。

在此同一协议之上，**桌面端**与 **Web / Android 端**采用两套**刻意区分**的时间线聚合策略，请勿在没有明确产品决策的情况下强行“统一”：

| 维度 | Desktop (`desktop/src/ui/chat_view.rs`) | Web (`web/app/components/agent/`) & Android (`.../feature/agent/`) |
| :--- | :--- | :--- |
| **聚合粒度** | **Part 级严格时序交错渲染**（`TurnSegment`） | **Event 级固定车道聚合**（`aggregateTurnParts`） |
| **单次模型调用内多段过渡语 + 托管搜索** | 严格还原真实先后顺序：例如 `思考 → 过渡语 1 → 搜索网页 4 次 → 过渡语 2 → web_fetch / 搜索` | 同一个 `event` 内所有 `thinking`、`hosted_tool_status`、`tool_call` 统一折叠到该轮正文上方，再合并展示该轮正文，减少卡片切碎 |
| **跨连续工具调用合并** | 相邻思考/托管工具/函数调用仍可放在同一个「执行过程」卡片；折叠时显示卡内模型调用和工具数，展开后按模型请求分段，不打乱正文与工具的顺序 | 相邻纯工具调用事件合并为同一个「执行过程」卡片；中间出现非空白正文时自然分段 |
| **Token 用量** | 单次用量在请求完成后固定到它的最后一个可见片段；整轮结束后另显示累计用量和模型调用数 | 沿用整轮聚合展示 |
| **设计意图** | 面向本地开发工作台长链路排查，强调还原模型每一次思考、播报与工具调用的精确时序 | 面向浏览器与移动端阅读体验，保持每轮对话视觉紧凑、避免高频过渡语把执行过程拆得过碎 |

---

## 6. 开发调试与回归验证

### 本地开发启动

```bash
# macOS / Linux
chmod +x scripts/dev.sh scripts/bundle-macos.sh
./scripts/dev.sh
```

```powershell
# Windows
.\scripts\dev.ps1
```

### 单元测试与操控回归测试

```bash
# 1. Go 守护进程全量单元测试
cd daemon
go test -gcflags="all=-N -l" ./...

# 2. Rust 桌面端单元测试
cd ../desktop
cargo test --offline
```

> macOS 下若临时目录经过 `/var` 符号链接导致部分路径断言失败，可附带 `TMPDIR=/private/tmp` 运行 Go 测试。

```bash
# 3. 浏览器 / 桌面操控、worker 隔离与控制权回归测试（含竞态检测 + 扩展单测）
cd daemon
go test -race -gcflags="all=-N -l" \
  ./internal/agentworker \
  ./internal/controlrun \
  ./internal/browseragent \
  ./internal/computeragent \
  ./internal/api \
  ./internal/harness
node --test internal/browseragent/tests/control.test.cjs
```
