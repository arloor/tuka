# 本地开发与多端联调指南

本文档说明如何在本机搭建和联调 `tuka` Monorepo 内的五个核心模块：`daemon`、`desktop`、`android`、`web` 与 `android-bff`。

联调时在一个本机会话复制指定版本路径，到同一目标的新会话按路径读取；确认退出 Plan 不触发模型、旧路径不随修订改变。详见[会话工作产物](work-artifacts.md)。

---

## 1. 环境准备

| 模块 | 必备工具 | 说明 |
| --- | --- | --- |
| `daemon/` | Go 1.24+ | 本地/无头引擎，零外部数据库依赖（SQLite WAL） |
| `desktop/` | Rust stable + Cargo | Windows 需 MSVC 工具链；macOS 需 Xcode Command Line Tools |
| `android-bff/` | Rust stable + Cargo | `.cargo/config.toml` 默认开启 `SQLX_OFFLINE=true`，无 MySQL 也可编译测试 |
| `web/` | Node.js 26+ / npm | React Router 7 + Vite 6 + Tailwind CSS 4 |
| `android/` | JDK 17 + Android SDK (API 36) + adb | 在 `android/local.properties` 配置 `sdk.dir` |
| 图标生成 | Python 3 + `Pillow` + `resvg-py` | 运行 `python scripts/generate-icons.py` 同步全平台图标 |

---

## 2. 桌面端与本地守护进程（`desktop/` + `daemon/`）

一行命令同时编译 `tukad` 并启动原生桌面端：

```powershell
# Windows (PowerShell)
.\scripts\dev.ps1
```

```bash
# macOS / Linux
chmod +x scripts/dev.sh
./scripts/dev.sh
```

- 桌面端自动通过随机空闲 Loopback 端口 + stdin 32 字节 Bearer Token 托管 `tukad`。
- 并行调试多实例时，可设置 `TUKA_DATA_DIR` 指向临时目录（或 `TUKA_ALLOW_MULTI_INSTANCE=1`）。
- 桌面端可在「设置 → 远程连接」开启远程监听并展示 `tuka://connect?...` 二维码，供 Android 或 Web 端扫码直连本机 `tukad`。

### 桌面端模型列表与思考等级

桌面端启动或保存模型配置后，自动加载已启用的 OpenAI、Grok、DeepSeek 和 Gemini 模型目录。「设置 → 模型」仍可手动刷新或使用临时 Key 测试。拉取不修改配置，也可以继续手填模型名。修改 OpenAI、Grok Base URL 或 Vertex AI 连接参数时先保存，再拉取。旧配置未指定 `thinkingLevel` 时沿用 `high`；“模型默认”表示不指定思考等级。

- DeepSeek 固定 `deepseek-flash`，使用已配置的连接读取 `/models` 的 `context_window`、`max_output_tokens` 和 `effort`。没有配置密钥时只提供本地思考等级。
- OpenAI API Key 使用配置的 Base URL；ChatGPT 登录模式只请求 OpenAI 官方接口。Gemini 按当前选择的 Google AI Studio 或 Vertex AI 身份分页查询。
- **Grok 密钥去向**：只请求当前生效的 Base URL 下的 `/models`（`GROK_BASE_URL` 优先于保存的设置，均为空时默认 `https://api.x.ai/v1`）。不跟随重定向，不跨地址回退。
- 优先使用上游声明的思考等级。Grok 优先读取 xAI 的 `capabilities.reasoning_effort` 和 `capabilities.default_reasoning_effort`，兼容旧网关的 `reasoning_efforts`。只提供模型 ID 或思考能力标记的接口按模型系列推断，界面标注“推断”；Gemini 2.5 的低、中、高分别对应 1024、4096、16384 个思考 token 的预算。

本机管理接口 `POST /api/chat/settings/models` 接收 `provider`（`deepseek`、`openai`、`openaiOAuth`、`grok`、`gemini`、`googleAiStudio`）和可选的临时 `apiKey`。远程客户端和无头模式不能调用。`GET /api/chat/models` 仍返回已配置的运行时列表。

桌面端自动请求带 `preferCache: true`，优先读取 `config.json` 同级 `model-catalogs/` 中的目录。每个认证来源保留一份，按连接和凭据指纹校验，不保存密钥或上游原始响应。缓存 6 小时后先展示旧目录，再后台刷新（`refreshAfterSeconds` 为剩余秒数）。失败保留上次成功结果，60 秒后重试。临时 Key 不读写缓存。运行时同连接的并发查询合并，冷启动最多等待 5 秒，过期时先用旧数据并异步刷新，失败后 30 秒内不重复探测。

目录项 `tokenLimits` 可包含共享窗口 `contextWindow`、独立输入上限 `inputTokenLimit` 和输出上限 `outputTokenLimit`。OAuth 使用 `context_window` 而非 `max_context_window`；Grok 使用 `context_length`，不能把长上下文计价分界当作上限。共享窗口扣除实际设置的最大输出，独立输入额度不重复扣减；两者并存取更小值。可用 `model_budget_resolved` 和 `worker_budget_resolved` 日志核对实际预算；`source` 区分 remote、cached、builtin、configured 和 fallback。

在桌面端输入框下方点击模型名，直接在当前提供商内切换，不触发网络请求。旁边的「思考」菜单可单独调整强度；「模型默认」让上游决定强度，「跟随设置」则恢复该提供商在设置中的模型和强度。切换随下次发送保存到当前会话，不影响全局设置、其他会话、正在执行的回复或实时引导。排队消息保留入队时的选择。

本机 `POST /api/chat/run_sse` 的 `model` 仍表示会话创建后不可更改的提供商，另可传 `chatModel: {"id":"模型 ID","thinkingLevel":"low"}`。省略时沿用会话选择，传空对象恢复跟随设置。本机 `GET /api/chat/models` 的各条目提供 `chatModel` 运行时默认值，`GET /api/chat/sessions/{id}` 顶层仅在会话有覆盖时返回 `chatModel`。旧客户端无需改动。

### 已修复问题与诊断：macOS 外接屏唤醒后界面不重绘 / 会话加载排查

**已确认根因与修复（2026-12-08）**

- **现象**：macOS 外接显示器休眠唤醒后，切换会话、滚动等操作界面不刷新（画面停在旧会话或「正在恢复任务上下文…」），只有按键（`draw_after_input`）、切窗口再切回（`windowDidBecomeKey:`）或缩放窗口（`display_layer`）才会同步强刷一帧。实测期间 `tukad` 返回 `session_detail` 仅 8–50ms，桌面主线程 97% 空闲，但 `CADisplayLink` 回调次数为 0。
- **根因**：`gpui-pre 0.3.15` 在 macOS 14+ 改用 `NSView.displayLinkWithTarget:selector:`（Zed PR #67486）且整个窗口生命周期只创建一次；外接显示器深睡唤醒时 macOS 重建内部显示对象但沿用同一个 `CGDirectDisplayID`，导致原 `CADisplayLink` 永久绑定到失效对象不再触发。同时，[`app_shell.rs`](../desktop/src/ui/app_shell.rs) 此前将所有 `session_loading`（包括已完成会话切换和任务结束后的自动重载）统一显示为「正在恢复任务上下文…」并附带运行态排队/引导提示。
- **修复**：
  1. 将 `desktop/` 依赖升级至 `gpui-pre 0.3.16`（包含 Zed PR #67878：窗口从遮挡恢复可见时重建 `CADisplayLink`）与 `gpui-component 0.13.0` 套件。
  2. 在 `app_shell.rs` 中区分「加载会话」与「运行中任务」：已完成会话的同会话静默重载不展示状态条，切换非运行会话仅提示「正在加载会话…」且隐藏运行态快捷键提示。

**双端会话加载与首屏诊断日志**

数据目录（macOS 默认 `~/Library/Application Support/tuka`，可通过 `TUKA_DATA_DIR` 覆盖）下内置了关联诊断日志，即使控制台设了 `RUST_LOG=warn`，macOS 独立文件日志层仍会记录以下 `INFO`/`WARN` 事件（超过 200ms 升级为 `WARN`）：

- **会话切换耗时**：在 `logs/desktop.log` 中查找 `tuka::session_load`（含 `total_ms`、`http_ms`、`json_decode_ms`、`replay_ms`、`seed_images_ms`、`gpui_queue_ms`、`gpui_update_ms`、`trigger=navigation|reload`、`outcome`），并用 `request_id` 关联 `logs/tukad.log` 的 `session_detail`（含 `total_ms`、`stored_session_ms`、`session_lock_wait_ms`、`sqlite_pool_wait_ms_delta`、`projection_ms`、`response_write_ms`）。
- **窗口首屏初始化耗时**：在 `logs/desktop.log` 中按同一 `window_id` 查看 `tuka::bootstrap`（`operation=models` / `session_list`）。
- 若两端日志均显示快速提交但屏幕仍未刷新，可使用 `sample <tuka_pid> 10 1` 检查主线程是否缺少 `display_link_frame` 回调或阻塞在 `-[CAMetalLayer nextDrawable]`（参见上游 Zed Issue #67699）。

---

## 3. 云端无头 `tukad` 本地调试

测试无头模式（Web / Android 默认连接的云端形态）：

```powershell
$env:TUKA_HEADLESS = "true"
$env:TUKA_ADDR = "127.0.0.1:18789"
$env:TUKA_DAEMON_TOKEN = "replace-with-64-char-hex-token"
$env:DEEPSEEK_API_KEY = "sk-..."
cd daemon
go run ./cmd/tukad
```

或使用 Docker Compose 模板：

```bash
cd deploy/tukad-cloud
TUKA_DAEMON_TOKEN=$(openssl rand -hex 32) DEEPSEEK_API_KEY=sk-... docker compose up --build
```

探活：`GET http://127.0.0.1:18789/healthz`。

---

## 4. Web 端本地开发（`web/`）

```bash
cd web
cp .env.example .env
# 编辑 .env，填入 DB_*（MySQL 连接）以及 TUKA_DEFAULT_URL / TUKA_DEFAULT_TOKEN
npm ci
```

在仓库根目录或 `web/` 目录启动开发服务器：

```bash
# 仓库根目录快捷命令
npm run web:dev
npm run web:typecheck
npm run web:build
```

- 默认访问 `http://127.0.0.1:5173`，AI 助手在 `/agent`，设置页在 `/settings`。
- 若 MySQL 要求 TLS，参考 [`web/MYSQL_SSL_CONFIG.md`](../web/MYSQL_SSL_CONFIG.md) 设置 `DB_SSL_MODE`。
- 生成测试账号密码的 bcrypt hash：`cd web && npm run gen-password <your_password>`。

---

## 5. Android BFF 本地开发（`android-bff/`）

`android-bff` 不会自动读取 `.env` 文件，需先导入到当前 Shell：

```powershell
cd android-bff
Copy-Item .env.example .env
# 编辑 .env：至少配置 TUKE_INTERNAL_API_KEY（>=32字节）和合法 HTTPS 格式的 MEDIA_GATEWAY_URL + MEDIA_GATEWAY_SECRET
Get-Content .env | ForEach-Object {
  if ($_ -match '^\s*#' -or $_ -notmatch '=') { return }
  $k, $v = $_.Split('=', 2)
  Set-Item -Path "Env:$($k.Trim())" -Value $v.Trim()
}
cargo run
```

- 不设 `DATABASE_URL` 时使用内存仓库（运行时不内置默认 `demo` 账号，需通过 `MOBILE_API_SEED_USERS` 配置本地账号，且禁止启用云端 Tuka 代理）。
- 设了 `DATABASE_URL` 时连接 MySQL，与 Web 端共用 `users` / `user_stock` 表。
- 默认监听 `HOST=0.0.0.0`、`PORT=4560`（`.env.example`），方便 Android 模拟器经 `http://10.0.2.2:4560` 访问；探活：`GET http://127.0.0.1:4560/healthz`。
- 修改 SQLx 编译期校验查询后，需连真库执行 `SQLX_OFFLINE=false cargo sqlx prepare -- --all-targets` 刷新 `.sqlx/` 缓存。

---

## 6. Android 端本地开发（`android/`）

### 配置本地 SDK

编辑已被 `.gitignore` 忽略的 `android/local.properties`：

```properties
sdk.dir=C\:\\Users\\<user>\\AppData\\Local\\Android\\Sdk
```

> 默认云端 Tuka 目标经 `android-bff` 的 `/api/agent/tuka/*` 登录态代理访问，切勿在 `local.properties` 或 `gradle.properties` 中注入任何 `TUKA_DEFAULT_TOKEN`。

### 构建与安装调试

默认配置指向线上 BFF（`API_BASE_URL=https://tuke.arloor.com/mobile-api`）。在仓库根目录执行：

```bash
# 构建 prod debug APK
npm run android:build:prod:debug

# 构建并安装到已连接真机（或模拟器），自动拉起 com.anonymous.stocknative.debug
npm run android:debug:device
```

多台设备同时连接时，通过 `ANDROID_SERIAL=<serial>` 指定设备。

### 指向本机 `android-bff` 联调

`android/app/build.gradle.kts` 中 Gradle 工程属性优先于 `gradle.properties`，可通过环境变量临时覆盖（不要加 `/mobile-api` 前缀）：

```powershell
$env:ORG_GRADLE_PROJECT_API_BASE_URL = "http://10.0.2.2:4560"
npm run android:debug:device
```

---

## 7. 全仓测试与校验矩阵

```powershell
# 1. Go 守护进程
cd daemon
go test -gcflags="all=-N -l" ./...
go test -race -gcflags="all=-N -l" ./internal/agentworker ./internal/controlrun ./internal/browseragent ./internal/computeragent ./internal/api ./internal/harness
node --test internal/browseragent/tests/control.test.cjs

# 2. Rust 桌面端
cd ..\desktop
cargo test --offline

# 3. Rust Android BFF（若本机配置了 HTTP_PROXY，先清空以避免拦截本地 TLS 回环测试）
cd ..\android-bff
$env:HTTP_PROXY=""; $env:HTTPS_PROXY=""; $env:http_proxy=""; $env:https_proxy=""
cargo test --locked

# 4. Web 类型检查与生产构建
cd ..
npm run web:typecheck
npm run web:build

# 5. Android 单元测试与资源打包校验
cd android
.\gradlew.bat testProdDebugUnitTest
```

---

## 8. 品牌图标更新

所有端（Desktop / Web / Android）的品牌图标均源自 [`desktop/assets/tuka.svg`](../desktop/assets/tuka.svg)。修改 SVG 后执行：

```bash
python scripts/generate-icons.py
```

若改动了 Android 矢量前景轮廓，同步检查 [`android/app/src/main/res/drawable/ic_launcher_foreground.xml`](../android/app/src/main/res/drawable/ic_launcher_foreground.xml)。
