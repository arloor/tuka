<p align="center">
  <img src="desktop/assets/tuka.svg" width="96" alt="Tuka Logo">
</p>

<h1 align="center">Tuka</h1>

<p align="center">
  <strong>面向本地代码仓库、个人电脑自动化与股票行情 / 移动随身协作的多端 AI Agent Monorepo</strong><br>
  Go Google ADK v2 守护进程 · Rust + GPUI 原生桌面端 · React Router 7 Web 端 · Kotlin Compose Android 端 · Rust Android BFF
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Desktop-Rust%20%2B%20GPUI-orange?style=flat-square" alt="Rust + GPUI">
  <img src="https://img.shields.io/badge/Engine-Go%20ADK%20v2-00ADD8?style=flat-square" alt="Go ADK v2">
  <img src="https://img.shields.io/badge/Web-React%20Router%207-61DAFB?style=flat-square" alt="React Router 7">
  <img src="https://img.shields.io/badge/Android-Kotlin%20%2B%20Compose-3DDC84?style=flat-square" alt="Kotlin + Compose">
  <img src="https://img.shields.io/badge/BFF-Rust%20Axum-DEA584?style=flat-square" alt="Rust Axum">
  <img src="https://img.shields.io/badge/Storage-SQLite%20WAL%20(Zero%20Deps)-2E7D32?style=flat-square" alt="SQLite WAL">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue?style=flat-square" alt="MIT License"></a>
</p>

<p align="center">
  <a href="#核心功能">核心功能</a> ·
  <a href="#界面预览">界面预览</a> ·
  <a href="#系统架构">系统架构</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#外部-agent-复用">外部 Agent 复用</a> ·
  <a href="#专题文档">专题文档</a>
</p>

---

**Tuka**（演进自 `tuke`）是一套以统一的 Go ADK v2 守护进程（`tukad`）为核心的多端 AI Agent Monorepo，覆盖 **原生桌面工作台（Desktop）**、**Web 端**、**Android 原生客户端**、**Android BFF** 与 **云端无头部署形态**：

- **桌面端（`desktop/` + `daemon/`）**：本地优先、零外部数据库依赖的 Coding Agent，直接在你的本机代码仓库读写代码、执行命令与回归验证，内置**上下文隔离的浏览器操控子代理**与**后台优先的原生桌面操控子代理**，并支持开启远程监听与 `tuka://connect` 二维码配对。
- **Web 端（`web/`）**：基于 React Router 7 + React 19 的浏览器工作台与同源 BFF，支持在云端无头 `tukad` 与桌面端 `tukad` 之间切换、实时查看子代理步骤与截图、生成会话公开分享页、统一管理记忆/定时任务/自定义技能，同时集成股票人气榜与实时行情面板。
- **Android 端（`android/`）与 Android BFF（`android-bff/`）**：基于 Kotlin + Jetpack Compose 的纯原生移动端，默认云端目标经 `android-bff` `/api/agent/tuka/*` 登录态代理访问（APK 零静态密钥），自定义目标支持 `tuka://connect` 深链直连本机或局域网 `tukad`；同时支持前台保活与断线续传、子代理详情侧滑抽屉与截图浏览、应用内自动更新，以及直连行情数据源的自选股与实时行情看板。
- **飞书长连接与定时任务**：无需公网域名与 Webhook，通过飞书 WebSocket 长连接与本地/云端定时调度随时随地与 Agent 协作。

![Tuka 开发工作台（浅色主题）](docs/images/workbench-light.png)

---

## 核心功能

### 1. Rust + GPUI 原生桌面工作台（`desktop/`）
- **多项目、多目录工作区**：左侧按 **Project → 开发任务** 导航，单个项目支持多选 1～32 个本地文件夹（首目录为默认 `cwd`），任务创建时固化目录快照，编辑项目不影响历史或运行中任务；支持未读筛选、合并项目、全局搜索（`Ctrl+K` / `⌘K`）、置顶与归档。
- **富文本与执行过程可视化**：块级增量 GFM Markdown 渲染（原生表格、一键复制的代码高亮块），折叠式「执行过程」完整记录模型 Thinking 思考链、文件搜索/读写、Shell 命令、托管搜索及子代理截图内联预览，实时展示 Token 与缓存命中统计。
- **右侧上下文与 Git 检视器**：随时查看当前仓库的 **Git 变更与 Diff**、已加载的 **AGENTS.md / TUKA.md 与本地 Skills**，以及 **本轮改动文件**。
- **排队、实时引导与人机协同**：任务运行期间，`Enter` 默认加入队列依次续发，`Ctrl+Enter`（macOS：`⌘Enter`）立即注入实时引导；遇到关键方案权衡、敏感操作或需要手动登录/过验证码时，通过 `ask_user` 弹出结构化交互面板；支持对话**回滚到此轮**、会话导出与剪贴板图片粘贴。
- **远程配对、系统托盘与开机自启**：可在「设置 → 远程连接」开启远程监听并生成 `tuka://connect?...` 二维码，供 Web 与 Android 端一键接入本机 `tukad`；关闭窗口默认最小化到 Windows / macOS 系统托盘，保持飞书长连接与定时任务持续运行，支持一键开启开机静默自启（`--autostart`）。

### 2. Web 工作台与行情面板（`web/`）
- **多目标 `tukad` 切换与远程连接**：`/agent` 支持同时维护多个 Tuka 目标（云端无头 `tukad` 或局域网/公网桌面端 `tukad`），支持粘贴/导入 `tuka://connect?...` 链接并在线测试连通性，自动选择直连或走同源代理 `/api/agent/tuka/*`（同时兼容旧 `/api/agent/*` 代理）。
- **完整流式会话与子代理侧栏**：支持流式 GFM Markdown、Thinking 展示、排队续发、对话回滚并编辑、`ask_user` 交互卡片；点击 `browser_agent` / `computer_agent` 工具执行卡片可在右侧 `SubagentDetailSidebar` 实时查看操作步骤与截图大图画廊。
- **会话公开分享与设置中心**：支持为任意会话生成幂等的公开只读分享链接（`/share/:token`，随时可取消分享）；`/settings` 统一管理默认模型、飞书绑定确认、长期记忆（Markdown 文件增删改查）、定时任务调度以及自定义技能文件夹上传。
- **股票人气榜与实时行情看板**：内置人气榜首页（`/`）、自选股管理（`/stock-manager`）、实时行情看板（`/realtime`）与股票搜索接口（`/api/stock-search`）。

### 3. Kotlin + Compose 原生 Android 客户端与 BFF（`android/` + `android-bff/`）
- **多端切换与 `tuka://connect` 深链配对**：默认云端目标通过 `android-bff` 登录态代理访问云端无头 `tukad`（公开 APK 不内嵌任何 daemon Token）；自定义目标支持系统级 `tuka://connect` 深链唤起及手动导入配置，一键切到桌面端本机 `tukad`，手机端即可随时指挥本机电脑上的 Coding Agent、浏览器与桌面操控任务。
- **移动优先的流式保活与断线续传**：内置前台保活服务（`AgentStreamService`）与 WakeLock 防止长任务切后台断流；SSE 断连或杀进程后自动通过 `run_events` 增量续传并与持久会话对账；支持 GFM Markdown、表格与 Mermaid 图表渲染、应用内大图相册选图上传、排队续发、`ask_user` 交互与对话回滚。
- **子代理侧滑抽屉与截图预览**：点击 `browser_agent` / `computer_agent` 任务项即可展开右侧详情抽屉（支持右滑手势关闭），实时追踪子代理步骤并全屏浏览操作截图。
- **自选行情与无感应用更新**：底部四栏导航（人气榜、实时行情、AI 助手、设置）；实时行情内置在客户端直连东方财富/腾讯/新浪公开接口，不经过后端，自选股支持拖拽排序；配套 Rust Axum 实现的 `android-bff` 提供登录鉴权（30 天滑动续期）、自选同步、人气榜以及基于 GitHub Releases 的应用内 APK 自动检查与覆盖安装。

### 4. 多模型引擎与规则/技能体系（`daemon/`）
- **四大模型 Provider 原生适配**：支持 **DeepSeek**（含独立视觉模型）、**OpenAI（Responses API）**、**Grok（xAI）** 与 **Google Gemini（Vertex AI / Google AI Studio）**；内置瞬态故障与限流自动指数退避重试、上下文自动压缩、联网搜索及新建任务级模型切换。
- **热加载规则层级**：每次模型调用自动重读磁盘上的用户级（`~/.agents/AGENTS.md`、`~/.tuka/TUKA.md`）与项目级祖先 `AGENTS.md` / `TUKA.md` / `.tuka/TUKA.md`，无需重启。
- **渐进式本地与内置 Skills**：自动发现用户与工作区下的 `.tuka/skills`、`.agents/skills`、`.codex/skills`（支持符号链接，遵循「项目 > 用户、`.tuka` > `.agents` > `.codex`」覆盖），仅注入名称与描述，按需加载正文与辅助资源。

### 5. 上下文隔离的浏览器操控子代理（`browser_agent`）
- **零弹窗复用现有已登录浏览器**：默认自动识别并连接正在运行的 **Microsoft Edge**（未安装时回退 **Google Chrome**），桌面发行版已内置原生 `agent-browser` 二进制。首次启动自动生成 **Tuka Browser Bridge** MV3 扩展，可在桌面端首页引导、左下角「插件」状态入口或 **设置 → 浏览器插件** 一键打开扩展目录并按步骤加载，之后通过本地 Loopback CDP Relay 零弹窗直连现有登录态；亦支持远程调试端口 `--pin-tab` 与只读档案快照兜底。
- **页内「我要接管」与标签页分组**：按任务意图划分语义化标签页组；扩展操控标签页时展示高亮边框与底部 **「我要接管」** 按钮，点击后立刻恢复手动输入并释放调试连接，父对话无缝保留上下文。
- **完整可审计证据**：每次调用在独立隔离的 `tukad --automation-worker` 进程中运行，原生 ADK 子会话落盘 SQLite，运行日志与截图保存在 `<data_dir>/browser-runs/.../events.jsonl` 与 `screenshots/`，密钥绝不传入 worker；桌面端、Web 端与 Android 端均可实时查看执行步骤与截图。

### 6. 后台优先的原生桌面电脑操控（`computer_agent`）
- **跨平台原生控制器**：内置 Windows Rust 控制器 `win-ctl.exe`（Win32 / UI Automation / `PrintWindow` / Per-Monitor DPI v2）与 macOS Swift 控制器 `mac-ctl`（`AXUIElement` / `ScreenCaptureKit`）。
- **后台策略**：macOS 优先 AX，[部分点击和滚动](docs/background-automation.md)可使用 PID 定向事件，最后才临时激活；`--mode background` 禁止激活。Windows 保留 UIA、窗口事件及显式短时激活。
- **安全护栏**：强制显式指定目标窗口/应用，默认拦截 `1Password`、`Keychain Access`、`System Settings` 等敏感凭证应用，密码字段自动脱敏为 `<redacted>`。

### 7. 飞书长连接、定时任务与本地长期记忆
- **飞书 WebSocket 长连接**：无需公网域名与 Webhook，内网/家庭网络直连；未配对私聊默认拦截，在桌面端通过 **6 位配对码**（或在 Web 端完成绑定确认）后，即可通过飞书流式交互卡片与 `/new`、`/sessions`、`/model`、`/memory`、`/stop`、`/menu` 指令远程协作。
- **本地定时任务**：支持每天、工作日与每周定时触发 Agent 任务，执行记录留存会话并同步推送至已绑定飞书私聊；桌面端、Web 端与 Android 端均可管理与立即触发。
- **可读可编辑的长期记忆**：以纯本地 Markdown 文件（`notes/*.md` + YAML Frontmatter）存储并受崩溃恢复 Redo 日志保护，后台自动提炼用户偏好与项目约定，多端与飞书私聊共享。

### 8. 本地 Sidecar 与云端无头双形态架构
- **引擎零外部数据库依赖**：`tukad` 的会话历史、项目配置、导航状态、飞书绑定与定时任务全部存储在单文件 SQLite（WAL 模式 `tuka.db`）；图片与附件采用 SHA-256 本地内容寻址存储（`tuka-media://<sha256>`），请求大模型时按需编码。
- **本地 Sidecar 安全托管**：桌面端自动拉起 `tukad`，通过随机空闲 Loopback 端口 + stdin 传入 32 字节随机 Bearer Token 握手，并监听父进程退出优雅回收。
- **云端无头部署（`TUKA_HEADLESS=true`）**：同一份 `tukad` 二进制支持以无头容器运行于 Docker / k3s，为 Web 与 Android 提供 24/7 默认云端 Agent 目标；`web/` 与 `android-bff/` 按需接入 MySQL 维护账号、自选股与行情数据（`android-bff` 亦支持无 MySQL 的内存模式本地调试）。

---

## 界面预览

### 桌面端（Desktop · Rust + GPUI）

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/workbench-dark.png" alt="桌面端深色主题工作台">
      <p align="center"><sub>深色主题工作台：一体化深色标题栏、浏览器子代理执行卡片与 Token / 缓存统计</sub></p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/welcome-home.png" alt="桌面端新建任务首页">
      <p align="center"><sub>新建任务首页：彩色品牌 Logo、快捷入口、右侧检视器与工作区上下文条</sub></p>
    </td>
  </tr>
</table>

<details>
<summary>展开更多桌面端截图（模型配置 · 外观与工作区 · 飞书长连接 · 本地定时任务）</summary>

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/settings-models.png" alt="多模型与密钥配置">
      <p align="center"><sub>多模型与密钥管理：新版七页签设置栏、本机脱敏存储与默认模型切换</sub></p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/settings-workspace.png" alt="外观与工作区设置">
      <p align="center"><sub>外观与工作区设置：浅色/深色主题、界面字体、缩放比例、文字平滑与开机自启</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/settings-feishu.png" alt="飞书长连接与 6 位配对码">
      <p align="center"><sub>飞书长连接：无需公网域名，6 位配对码保护本机安全边界</sub></p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/settings-schedules.png" alt="本地定时任务管理">
      <p align="center"><sub>本地定时任务：每天 / 工作日 / 每周调度与飞书推送</sub></p>
    </td>
  </tr>
</table>

</details>

### Web 端（React Router 7 + React 19）

<table>
  <tr>
    <td colspan="2" valign="top">
      <img src="docs/images/web-agent.png" alt="Web 端 AI 助手工作台">
      <p align="center"><sub>AI 助手工作台：云端 / 远程 Tuka 实例、联网搜索与思考链折叠</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/web-stock-rank.png" alt="Web 端人气股票首页">
      <p align="center"><sub>人气股票首页：24 小时热度变化、相关公告热帖与日期回看</sub></p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/web-settings.png" alt="Web 端设置中心">
      <p align="center"><sub>设置中心：多 Tuka 目标切换、默认模型、飞书绑定与长期记忆</sub></p>
    </td>
  </tr>
</table>

### Android 端（Kotlin + Jetpack Compose）

<table>
  <tr>
    <td width="33%" valign="top">
      <img src="docs/images/android-agent.png" alt="Android 端 AI 助手与子代理卡片">
      <p align="center"><sub>AI 助手：远程直连桌面 <code>tukad</code>、飞书会话同步与浏览器子代理卡片</sub></p>
    </td>
    <td width="33%" valign="top">
      <img src="docs/images/android-subagent.png" alt="Android 端浏览器子代理详情抽屉">
      <p align="center"><sub>子代理详情抽屉：Edge 扩展接管状态、18 步轨迹与截图预览</sub></p>
    </td>
    <td width="33%" valign="top">
      <img src="docs/images/android-stock-rank.png" alt="Android 端人气股票看板">
      <p align="center"><sub>人气股票看板：热度日变排行、公告热帖与「问 AI」一键分析</sub></p>
    </td>
  </tr>
</table>

---

## 系统架构

```mermaid
flowchart LR
    Desktop["Tuka Desktop\n(Rust + GPUI)"] <-->|"Loopback HTTP/SSE\n32B Bearer Token"| LocalDaemon["本机 tukad\n(Sidecar / 可选远程监听)"]
    ExtAgent["外部 Coding Agent\n(Antigravity / Claude Code / Codex)"] -->|"CLI / MCP"| LocalDaemon
    Feishu["飞书客户端"] <-->|"WebSocket 长连接\n6 位配对码"| LocalDaemon

    Web["Tuka Web\n(React Router 7 + React 19)"] -->|"/api/agent/tuka/* 或直连"| CloudDaemon["云端无头 tukad\n(TUKA_HEADLESS=true)"]
    Web -.->|"tuka://connect 远程目标"| LocalDaemon
    Web --> MySQL[("MySQL\n账号 / 自选股 / 人气榜")]

    Android["Tuka Android\n(Kotlin + Jetpack Compose)"] -->|"直连当前 Tuka 目标"| CloudDaemon
    Android -.->|"tuka://connect 深链直连"| LocalDaemon
    Android -->|"/api/mobile/*"| BFF["Android BFF\n(Rust Axum)"]
    Android -->|"客户端直连行情"| Quote["东方财富 / 腾讯 / 新浪"]
    BFF --> MySQL
    BFF --> GH["GitHub Releases\n(APK 自动更新)"]

    LocalDaemon <--> Storage[("SQLite WAL\nSHA-256 Media\nMarkdown Memory")]
    CloudDaemon <--> CloudStorage[("SQLite WAL\nSHA-256 Media\nMarkdown Memory")]
    LocalDaemon -->|"私有 stdio 隔离"| BWorker["browser_agent Worker\n→ Browser Bridge / CDP → Edge/Chrome"]
    LocalDaemon -->|"私有 stdio 隔离"| CWorker["computer_agent Worker\n→ win-ctl / mac-ctl → 原生桌面应用"]
```

更完整的进程模型、多模型桥接栈、本地目录结构与签名机制请参阅 [docs/architecture.md](docs/architecture.md)；生产环境路由与集群拓扑请参阅 [docs/deployment.md](docs/deployment.md)。

---

## 桌面端快捷键一览

| 功能 | Windows / Linux | macOS |
| :--- | :--- | :--- |
| 新建任务 | `Ctrl+N` | `⌘N` |
| 搜索任务（展开侧栏） | `Ctrl+K` | `⌘K` |
| 切换左侧项目栏 | `Ctrl+B` | `⌘B` |
| 展开 / 收起右侧检视器 | `Ctrl+Alt+B` / `Ctrl+I` | `⌘⌥B` / `⌘I` |
| 关闭右侧检视器 | `Ctrl+Shift+B` / 空闲 `Esc` | `⌘⇧B` / 空闲 `Esc` |
| 后退 / 前进 | `Alt+Left` / `Alt+Right` | `⌘←` / `⌘→` |
| 打开偏好设置 | `Ctrl+,` | `⌘,` |
| 运行中排队 / 实时引导 / 换行 | `Enter` / `Ctrl+Enter` / `Shift+Enter` | `Enter` / `⌘Enter` / `Shift+Enter` |
| 停止当前运行 | `Esc` | `Esc` |

---

## 快速开始

完整环境依赖与多端联调说明见 [docs/local-development.md](docs/local-development.md)。

### 1. 桌面端与本地守护进程（`desktop/` + `daemon/`）

#### 开发模式运行

```bash
# macOS / Linux
chmod +x scripts/dev.sh scripts/bundle-macos.sh
./scripts/dev.sh
```

```powershell
# Windows (PowerShell)
.\scripts\dev.ps1
```

#### 打包自包含应用

- **macOS**：自动内置 `rg` 与经 SHA-256 校验的原生 `agent-browser`，并在登录钥匙串创建/复用持久化签名证书 `Tuka Local Code Signing`（指纹固定在 `~/Library/Application Support/Tuka/codesign-identity`，也可通过 `TUKA_CODESIGN_IDENTITY` 指定），避免重编译后辅助功能/屏幕录制等 TCC 权限失效：

  ```bash
  ./scripts/bundle-macos.sh            # 生成 dist/Tuka.app
  ./scripts/bundle-macos.sh --install  # 生成并安装到 /Applications/Tuka.app
  open /Applications/Tuka.app
  ```

  从 [GitHub Releases](https://github.com/arloor/tuka/releases) 下载 `.dmg` / `.zip` 时，将 `Tuka.app` 拖入 `/Applications` 即可。当前构建使用本地自签证书、未经 Apple 公证：首次打开若被 Gatekeeper 拦截，请在弹窗点「完成」后前往「系统设置 → 隐私与安全性」点「仍要打开」（旧版 macOS 也可在访达中右键 `Tuka.app` 选择「打开」）。成功启动后 Tuka 会自动清除隔离属性，之后可直接双击；应用内点击「立即重启并安装」时也会自动清理，失败则回滚。若仍无法打开，再在终端执行：

  ```bash
  xattr -dr com.apple.quarantine /Applications/Tuka.app
  ```

- **Windows**：自动内置固定版本 `rg.exe`、经 SHA-256 校验的原生 `agent-browser.exe`、`tukad.exe` 与 `win-ctl.exe`，并在打包前执行无外部 PATH 的回归检查：

  ```powershell
  .\scripts\bundle-windows.ps1          # 生成 dist\Tuka
  .\scripts\bundle-windows.ps1 -Install # 安装到本机并创建开始菜单快捷方式
  npm run release:windows               # 按 desktop/Cargo.toml 当前版本发布 Inno Setup 安装包
  ```

### 2. 云端无头 `tukad`（`daemon/` / `deploy/tukad-cloud/`）

本地启动无头模式供 Web / Android 连接：

```powershell
$env:TUKA_HEADLESS = "true"
$env:TUKA_ADDR = "127.0.0.1:18789"
$env:TUKA_DAEMON_TOKEN = "replace-with-64-char-hex-token"
$env:DEEPSEEK_API_KEY = "sk-..."
cd daemon
go run ./cmd/tukad
```

或通过 Docker Compose 一键启动：

```bash
cd deploy/tukad-cloud
TUKA_DAEMON_TOKEN=$(openssl rand -hex 32) DEEPSEEK_API_KEY=sk-... docker compose up --build
```

### 3. Web 端（`web/`）

```bash
cd web
cp .env.example .env
# 编辑 .env，配置 MySQL 连接（DB_*）与默认 Tuka 目标（TUKA_DEFAULT_URL / TUKA_DEFAULT_TOKEN）
npm ci

# 在仓库根目录启动开发服务器（访问 http://127.0.0.1:5173 与 /agent）
cd ..
npm run web:dev
```

类型检查与生产构建：`npm run web:typecheck && npm run web:build`。更多路由与 MySQL SSL 配置见 [web/README.md](web/README.md)。

### 4. Android 原生客户端（`android/`）

在已被 `.gitignore` 忽略的 `android/local.properties` 中仅需配置 Android SDK 路径（默认云端目标由 `android-bff` 登录态代理访问，**严禁**配置 `TUKA_DEFAULT_TOKEN`；发版脚本会解压扫描 APK 内所有 `classes*.dex` 并拦截残留密钥配置）：

```properties
sdk.dir=C\:\\Users\\<user>\\AppData\\Local\\Android\\Sdk
```

在仓库根目录执行构建、真机调试或正式发版：

```bash
npm run android:build:prod:debug   # 构建 prod debug APK
npm run android:debug:device       # 自动安装到已连接真机/模拟器并拉起（多设备可用 ANDROID_SERIAL 指定）
npm run release:apk                # 递增 versionCode、构建 release APK 并发布 GitHub Release
```

签名与发版细节见 [android/README.md](android/README.md)。

### 5. Android BFF（`android-bff/`）

`android-bff` 不会自动读取 `.env`，将 `.env.example` 拷贝为 `.env` 并导入当前 Shell 后运行：

```bash
cd android-bff
cp .env.example .env
# 编辑并导出环境变量（不设 DATABASE_URL 时为内存模式，不再内置默认 demo 账号，需通过 MOBILE_API_SEED_USERS 显式配置本地账号，且禁止启用云端 Tuka 代理）
set -a && source .env && set +a
cargo run
```

默认按 `.env.example` 监听 `0.0.0.0:4560`（探活 `GET /healthz`）。完整接口清单与环境变量见 [android-bff/README.md](android-bff/README.md)。

### 6. 全平台品牌图标同步

Desktop / Web / Android 图标均由单一数据源 [desktop/assets/tuka.svg](desktop/assets/tuka.svg) 派生（需 Python `Pillow` 与 `resvg-py`）：

```bash
python scripts/generate-icons.py
```

---

## 外部 Agent 复用

启动 Tuka 后，外部 Coding Agent（Antigravity、Claude Code、Codex 等）可直接复用本机 `tukad` 的浏览器与桌面操控子代理（共享模型配置、持久化会话、串行执行队列与中断机制）：

### 1. 复用已登录浏览器（CLI & Skill）

```powershell
# Windows（macOS 请使用 /Applications/Tuka.app/Contents/MacOS/tukad）
$tukad = Join-Path $env:LOCALAPPDATA 'Programs/Tuka/tukad.exe'
& $tukad browser run --url 'https://example.com' --tab-group '页面核验' --task '读取页面标题并确认后停止'
```

将 [browser-use/SKILL.md](browser-use/SKILL.md) 放入 `~/.gemini/config/skills/tuka-browser/SKILL.md` 即可在 Antigravity 中直接调用。

### 2. 复用原生桌面操控（CLI & MCP Server）

```bash
tukad computer-use status
tukad computer-use run --app Calculator --task '读取当前显示结果，不要点击或输入'
```

MCP 配置示例（`~/.gemini/config/mcp_config.json`，暴露 `computer_agent` 与 `computer_status`）：

```json
{
  "mcpServers": {
    "computer-use": {
      "command": "/Applications/Tuka.app/Contents/MacOS/tukad",
      "args": ["computer-use", "mcp"]
    }
  }
}
```

Windows 下将 `command` 替换为本机 `tukad.exe` 的绝对路径，或运行 `computer-use/install.ps1` 一键安装独立 Skill。详见 [docs/automation.md](docs/automation.md) 与 [computer-use/README.md](computer-use/README.md)。

---

## 专题文档

| 文档 | 内容概览 |
| :--- | :--- |
| [本地开发与多端联调指南](docs/local-development.md) | `daemon` / `desktop` / `android` / `web` / `android-bff` 全模块环境搭建、本地联调、全仓测试矩阵与图标生成 |
| [部署、发版与运维指南](docs/deployment.md) | 生产路由拓扑、WSL Buildx 规范、云端 `tukad` / Web / Android BFF 部署、Android APK 发版与 Argo CD 同步 |
| [工作台、规则体系与技能指南](docs/workbench-and-context.md) | 三栏工作台操作、Project 快照、排队与实时引导、`ask_user`、`AGENTS.md`/`TUKA.md` 与 Skills 覆盖规则、托盘与自启 |
| [浏览器与桌面操控自动化指南](docs/automation.md) | `browser_agent`（Browser Bridge 安装、页内接管、证据日志）与 `computer_agent`（三层后台策略、安全护栏、外部 CLI/MCP） |
| [飞书长连接、定时任务与长期记忆](docs/feishu-and-schedules.md) | 飞书机器人配对与斜杠命令、定时任务调度策略、Markdown 长期记忆格式与崩溃恢复机制 |
| [系统架构、存储模型与打包签名](docs/architecture.md) | 进程架构、Sidecar 安全握手、多模型弹性重试栈、`<data_dir>` 目录结构、macOS/Windows 打包签名细节 |
| [Web 端说明](web/README.md) | Web 本地开发、MySQL SSL 配置、密码 bcrypt 生成与镜像部署 |
| [Android 端说明](android/README.md) & [Agent 客户端设计](android/docs/android-agent-client.md) | Android 构建、真机调试、签名发版、SSE 断线恢复与附件上传机制 |
| [Android BFF 接口参考](android-bff/README.md) | `/api/mobile/*` 与 `/api/agent/*` 路由清单、环境变量、鉴权续期与对话回滚约定 |
| [原生桌面控制器参考](computer-use/README.md) | `win-ctl`（Windows Rust）与 `mac-ctl`（macOS Swift）独立安装、CLI 命令与安全护栏 |
| [Tuka Browser Skill](browser-use/SKILL.md) | 供外部 Agent 复用本机已登录 Edge 的 Skill 定义 |

---

## 目录结构

本仓库为不使用 Git Submodule 的统一 Monorepo：

- `daemon/`：Go Google ADK v2 引擎（`tukad`，支持桌面端本地 Sidecar 与云端无头模式，含多模型适配、工具集、`browseragent`、`computeragent`、`usermemory`、`scheduletask`、飞书长连接等）
- `desktop/`：Rust GPUI + `gpui-component` 跨平台原生桌面应用（`tuka`）
- `web/`：React Router 7 + React 19 Web 端与同源 BFF（`tuka-web`）
- `android/`：Kotlin + Jetpack Compose 原生 Android 客户端（`tuka-android`）
- `android-bff/`：Rust Axum Android 移动端 BFF（`android-bff`，提供登录、自选股、人气榜、版本更新等接口）
- `computer-use/`：跨平台原生桌面操控引擎（`windows/` Rust `win-ctl`、`macos/` Swift `mac-ctl`，支持独立 CLI / Skill / MCP Server）
- `browser-use/`：面向外部 Agent 的 Tuka 浏览器操控 Skill（`SKILL.md`）
- `builtin-skills/`：内置技能（`agent-browser`、`computer-use`）
- `deploy/`：云端无头 `tukad`（`deploy/tukad-cloud/`）及 Web/Android BFF 编排（`deploy/stack/`）
- `docs/`：专题文档与实机界面截图（`docs/images/`）
- `scripts/`：开发启动脚本、全平台品牌图标生成脚本（`generate-icons.py`）与 Windows / macOS 自包含打包脚本

---

## 验证与测试

```bash
# 1. Go 守护进程单元测试（macOS 如遇 /var 符号链接差异可加 TMPDIR=/private/tmp）
cd daemon
go test -gcflags="all=-N -l" ./...

# 2. 操控与隔离回归测试
go test -race -gcflags="all=-N -l" ./internal/agentworker ./internal/controlrun ./internal/browseragent ./internal/computeragent ./internal/api ./internal/harness
node --test internal/browseragent/tests/control.test.cjs

# 3. Rust 桌面端单元测试
cd ../desktop
cargo test --offline

# 4. Rust Android BFF 单元测试（内置 SQLX_OFFLINE=true；如设置了 HTTP_PROXY 请先清空以避免拦截本地 TLS 测试）
cd ../android-bff
cargo test --locked

# 5. Web 端类型检查与构建（在仓库根目录执行）
cd ..
npm run web:typecheck && npm run web:build

# 6. Android 端单元测试与构建
cd android && ./gradlew testProdDebugUnitTest   # Windows 请使用 .\gradlew.bat testProdDebugUnitTest
cd ..
npm run android:build:prod:debug
```

---

## 许可证

[MIT](LICENSE)
