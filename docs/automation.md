# 浏览器与桌面操控自动化指南

Tuka 将**浏览器操控（`browser_agent`）**与**原生桌面应用操控（`computer_agent`）**设计为独立的子代理执行链路：网页快照、DOM 细节、窗口控件树与多轮点击均隔离在独立子进程与独立会话中，仅向主代理返回精炼摘要、当前页面/窗口元数据及可核验的证据路径。同时，这两套能力也对外部 Coding Agent（Antigravity、Claude Code、Codex 等）开放复用。

---

## 1. 操控任务隔离架构与生命周期

- **独立 Worker 子进程**：每次浏览器或桌面操控都会拉起 `tukad --automation-worker` 子进程运行 ADK 子代理循环并维护独立上下文。
- **私有 stdio 凭据隔离**：子进程通过私有 stdio 通道向主 `tukad` 进程请求模型推理、已登记工具、设备连接与 SQLite 持久化；**模型 API Key 与 Daemon Bearer Token 不会传入 worker 进程**。
- **串行本机执行队列**：浏览器操控与桌面原生操控共用本机执行队列，防止原生键鼠事件与浏览器操作相互干扰。
- **统一生命周期回收**：worker 正常退出、达到步数/调用上限、超时或用户取消都会立即清理本次设备控制权；`events.jsonl` 中的 `worker_start` 会记录子进程 PID。
- **操控状态查询 API**：`GET /api/chat/control-runs` 返回当前用户的操控任务快照及 `browserBridgeConnected` 连接状态，桌面端轮询该接口实时展示浏览器桥接状态。

---

## 2. 浏览器操控子代理（`browser_agent`）

`browser_agent` 底层集成 `agent-browser`，针对「需要使用用户真实登录态、多步骤动态网页交互、前端页面验证与截图」场景做了深度工程化设计。

### 2.1 三级浏览器附着策略（默认复用 Microsoft Edge）

Tuka 默认优先识别并复用当前用户档案下的 **Microsoft Edge**；未安装 Edge 时自动回退到用户档案下的 **Google Chrome**：

1. **首选：Tuka Browser Bridge MV3 扩展 + 本地 Loopback CDP Relay（零弹窗直连）**
   - 首次启动 `tukad` 后，会自动在 `<data_dir>/browser-extension/` 生成包含本地随机令牌的 MV3 扩展目录。
   - 可直接在桌面端首页引导卡片、左下角 **「插件」** 状态入口或 **「设置 → 浏览器插件」** 一键复制 `edge://extensions` / `chrome://extensions` 与 `browser-extension` 目录路径并打开目录。
   - 在 Edge 打开 `edge://extensions`（Chrome 打开 `chrome://extensions`），启用**开发人员模式**，点击**「加载解压缩的扩展」**选择该目录即可免弹窗、免调试确认直接操控现有已登录浏览器；桌面端会自动刷新为绿色 **「扩展已连接」**。
2. **备选：持久化远程调试端口附着**
   - 若未安装扩展，但浏览器已开启 `edge://inspect/#remote-debugging`（或 `chrome://inspect/#remote-debugging`），则通过持久共享的 WebSocket CDP 配合 `--pin-tab` 复用已有窗口。
3. **兜底：轻量只读档案快照新窗口**
   - 当上述两种方式均不可用时，自动以可见新窗口和轻量只读档案快照启动，不破坏主浏览器档案锁。

> **标签页组（`tab_group`）隔离**：主代理调用 `browser_agent` 时会按任务意图传入语义化分组名（如「PR 审查」「文档检查」「线上排查」），同一意图的后续操作复用对应标签页组，不同意图互不混杂。

### 2.2 浏览器页内「我要接管」机制

- 当 **Tuka Browser Bridge** 正在操控某个标签页时，页面会自动渲染高亮边框与底部的 **「我要接管」** 浮层按钮。
- 用户随时点击 **「我要接管」** 后：
  1. 页面立即恢复人工手动输入；
  2. 扩展停止派发新 CDP 命令、清理在途操作，并确认释放 `chrome.debugger` 调试连接；
  3. 当前浏览器子代理以 `stop_reason = "human_takeover"` 结束并回收 worker（已提交的操作不会回滚），**父对话保持继续运行**；
  4. 待用户完成手动操作（如登录或过验证码）并发送消息要求继续后，新一次子代理任务会重新采集页面快照，使用最新的控件引用和坐标继续执行。
- 升级 Tuka 版本后，只需在 `edge://extensions` / `chrome://extensions` 中点击「重新加载」Tuka Browser Bridge 即可启用最新页内接管能力。

### 2.3 外部 Agent 复用（CLI & Skill）

外部 Coding Agent 可直接通过 `tukad browser run` 复用同一个已登录的 Edge 与独立浏览器 worker（复用 Tuka 自身配置的大模型、会话持久化与中断控制）：

```powershell
# Windows（先启动 Tuka 桌面端）
$tukad = Join-Path $env:LOCALAPPDATA 'Programs/Tuka/tukad.exe'
& $tukad browser run --url 'https://example.com' --tab-group '页面核验' --task '读取页面标题并核对核心内容后停止'
```

```bash
# macOS
/Applications/Tuka.app/Contents/MacOS/tukad browser run \
  --url 'https://example.com' \
  --tab-group '页面核验' \
  --task '读取页面标题并核对核心内容后停止'
```

- 默认要求附着正在运行的 Edge（返回 `mode=extension_bridge` 或 `mode=attached` 确认实时附着），命令输出结构化 JSON（含 `summary`、`current_url`、`partial`、`screenshots`、`trace_path`），任务部分完成时保留已有结果并以非零状态码退出，`Ctrl+C` 可立即取消。
- 将仓库中的 [browser-use/SKILL.md](../browser-use/SKILL.md) 复制到 Antigravity 的 `~/.gemini/config/skills/tuka-browser/SKILL.md` 即可直接作为技能调用。

---

## 3. 原生桌面操控子代理（`computer_agent`）

`computer_agent` 面向非浏览器原生桌面应用（Electron、原生 Win32/UWP、Cocoa/AppKit、Qt、GPUI 等），底层调用仓库内置的跨平台原生控制器 `computer-use/`：

- **Windows（`win-ctl.exe`）**：原生 Rust 实现，集成 Win32、COM UI Automation、`PrintWindow(PW_RENDERFULLCONTENT)`、`PostMessageW` 与 `SendInput`，完整支持 Per-Monitor DPI v2。
- **macOS**：Swift `AXUIElement`、`ScreenCaptureKit`。

### 3.1 后台操作策略

[macOS 控制器架构](background-automation.md) 说明实际路由与历史实验的差异。

macOS 后台优先：每次写前指定 `--window` 重新 `snapshot`。`auto` 单击优先 `@eN` 或坐标匹配的 AX 控件（含普通按钮）；无 AX 路径时，通过目标校验且允许事件输入的应用均可尝试一次 PID 单击。明确请求的双击、右键和无原生滚动条的滚动可走 PID。禁止用双击替代单击。`pid_event`、无状态 `AXPress` 仅表示派发，须回读结果；效果不明禁止重发。无后台路径时才临时激活（可能切 Space，尽力恢复焦点）；`key`、`type` 需要前台。`--mode background` 禁止激活；隐藏、最小化不自动恢复。

宿主环境 `TUKA_MAC_AX_GRANTS` 是逗号分隔的精确 `bundleID:action` 列表（`click`、`fill`、`scroll`），未设置时普通应用默认开放；显式设置（包括空串）则仅允许匹配的后台 AX 操作，禁用 PID 和前台，空串只读。旧 helper 未返回 `background-first-v4` 时 daemon 只允许读取。每次写入前校验窗口 ID、进程启动时间、几何、前台及 Space；监测不保证发现采样间的短暂变化。应用仍可能自行激活。`background_effect_unverified` 或 `background_isolation_changed` 后停止写入。虚拟副屏仅为测试原型，不在运行时创建。

Windows 保留 UIA、PostMessageW、短时激活及焦点恢复和操作提示层。两平台均可取消当前运行。

### 3.2 安全护栏

- **强制显式目标**：macOS 写入必须指定 `--window` 并绑定快照，不能只用名称或 PID。禁止无目标盲点全屏。
- **敏感凭证应用默认拦截**：`System Settings`、`Keychain Access`、`Passwords`、`1Password`、`Bitwarden`、`KeePassXC`、`SecurityAgent`、`CoreAuthUI` 等敏感应用默认拒绝操控。
- **密码字段脱敏**：`AXSecureTextField` 等密码输入框的值始终以 `<redacted>` 脱敏返回。

### 3.3 外部 Agent 复用（CLI 与 MCP Server）

`computer-use/` 提供一键构建安装脚本（`install.ps1` / `install.sh`），同时构建 `tukad` 与对应平台原生控制器：

```bash
# 查看当前操控状态
tukad computer-use status

# 委派桌面任务
tukad computer-use run --app Calculator --task '读取当前显示结果，不要点击或输入'
```

在外部 Coding Agent（Antigravity / Claude Code / Codex）的 MCP 配置中接入 `tukad computer-use mcp`（暴露 `computer_agent` 与 `computer_status` 工具）：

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

Windows 下将 `command` 替换为实际安装的 `tukad.exe` 路径即可。客户端每次调用都会动态读取 `<data_dir>/computer-endpoint.json`（Unix 权限 `0600`），因此重启 Tuka 无需重启 MCP 连接；更多命令与底层控制器调试说明见 [computer-use/README.md](../computer-use/README.md) 与 [computer-use/references/native-controller.md](../computer-use/references/native-controller.md)。

---

## 4. 持久化会话、证据目录与日志规范

`browser_agent` 与 `computer_agent` 共用一套完整的持久化与可审计证据体系：

- **SQLite 原生 ADK 会话**：
  - 复用主代理的 SQLite `SessionService`，分别使用 `tuka_browser_subagent` 与 `tuka_computer_subagent` 作为 `app_name`，每次调用对应 `session_id = run_id`。
  - 主会话在执行前落盘无正文的 `subagent_run` 关联事件；子会话 `state.subagent_run` 记录父会话、invocation、tool call、运行状态和产物路径。
  - 完整保存原生 ADK 会话事件（任务、模型回复、工具参数与结果、Token 用量、提前结束时的交接总结），不做日志式截断或脱敏；临时注入的截图仅用于下一轮模型请求，不会反复膨胀后续上下文。
  - 正常结束、步数上限、超时与用户取消均保证落盘（取消不会触发额外模型调用，未返回的工具调用补记中断结果）；若进程异常硬退出，状态保持为 `running`，不误判为已完成。若会话写入失败会直接中止并报错，不悄悄退化为内存会话。
- **独立运行证据目录**：
  - 浏览器：`"<data_dir>/browser-runs/<用户与会话哈希>/<run_id>/"`
  - 桌面：`"<data_dir>/computer-runs/<用户与会话哈希>/<run_id>/"`
  - 目录内包含 `events.jsonl` 与 `screenshots/`（含局部放大图）。重复调用、重复指定截图文件名（桌面侧自动重定向并追加步骤序号）及关闭浏览器均不会覆盖或清理已有证据。
- **`events.jsonl` 字段与隐私保护**：
  - 逐条写入并同步磁盘，记录 `worker_start`（含 PID）、`tool_start`/`tool_end`/`tool_error`、`command_start`/`command_end`（含宿主探测与自动重试）、模型调用用量、用户中途引导及最终 `run_end`。
  - **指标口径区分**：`steps` 为浏览器工具调用次数，`tool_calls` 包含看图/裁图等辅助工具，`command_attempts` 还计入宿主探测与自动重试，分析时不要混用；`run_end.status=completed` 仅表示执行循环正常结束，是否达成业务目标需以结果与截图核验为准。
  - **脱敏与权限**：JSONL 不保存模型思考、图片 Base64、进程环境变量或 CDP 连接信息；输入文字、脚本/stdin、Cookie/Storage 等敏感命令内容做脱敏（脚本保留指纹用于去重诊断），普通页面文本单字段上限 `16 KiB`。运行目录权限 `0700`、日志文件权限 `0600`；日志写入失败会在返回值 `trace_error` 与 daemon 日志中显式提示。
