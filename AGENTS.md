# AGENTS.md

本仓库 `tuka` 是**不使用 Git Submodule** 的多端 Monorepo，统一维护守护进程、桌面端、Android 端、Web 端与 Android BFF。

> **公开仓库红线**：`arloor/tuka` 为公开仓库。**严禁**将真实生产 Token、数据库密码、大模型 API Key、GitHub PAT、`.env`、`android/local.properties` 或真实私钥提交到 Git。本地/生产凭据一律通过被 `.gitignore` 忽略的本地文件或进程环境变量注入。

---

## 1. 仓库目录结构

| 路径 | 模块名 | 技术栈 | 职责 |
| --- | --- | --- | --- |
| `daemon/` | `tukad` | Go 1.24 + Google ADK v2 + SQLite WAL | 核心 AI Agent 引擎，支持桌面端本地 Sidecar 与云端无头模式（`TUKA_HEADLESS=true`） |
| `desktop/` | `tuka-desktop` | Rust + GPUI (`gpui-component`) | Windows / macOS 原生三栏工作台、托管 `tukad`、局域网/远程连接二维码 |
| `android/` | `tuka-android` | Kotlin + Jetpack Compose | 原生 Android 客户端（AI 助手直连多端 `tukad`、行情自选、版本更新） |
| `web/` | `tuka-web` | React Router 7 + React 19 + MySQL | Web 页面与同源 BFF（`/api/agent/tuka/*` 代理 `tukad`、兼容旧 `/api/agent/*`、股票/行情/设置） |
| `android-bff/` | `android-bff` | Rust (`axum` + `sqlx`/MySQL) | Android 端账号登录、自选股、人气榜、GitHub Release 更新检查与 APK 代理下载 |
| `computer-use/` | `win-ctl` / `mac-ctl` | Rust (Win) / Swift (macOS) | 后台优先原生桌面操控控制器 |
| `browser-use/` | Browser Skill | Markdown | 供外部 Agent 复用已登录浏览器子代理的 Skill 定义 |
| `builtin-skills/` | 内置 Skills | Markdown / Scripts | 内置技能（`agent-browser`、`computer-use` 等） |
| `deploy/` | 部署清单 | Docker Compose / Shell | `deploy/tukad-cloud/`（云端无头 `tukad` 与 k3s 脚本）、`deploy/stack/`（Web + Android BFF 编排模板） |
| `docs/` | 专题文档 | Markdown | 架构、工作台、自动化、飞书/定时任务、本地开发、部署运维指南 |
| `scripts/` | 工程脚本 | Shell / PowerShell / Python | 桌面端开发启动、Windows/macOS 打包签名、全平台品牌图标生成 |

子模块级约定文档（进入对应目录开发前先阅读）：
- Android：[`android/AGENTS.md`](android/AGENTS.md)
- Web：[`web/AGENTS.md`](web/AGENTS.md)
- Android BFF：[`android-bff/AGENTS.md`](android-bff/AGENTS.md)

专题指南：
- 本地开发与联调：[`docs/local-development.md`](docs/local-development.md)
- 部署、发版与 Argo CD 运维：[`docs/deployment.md`](docs/deployment.md)
- 系统架构与打包签名：[`docs/architecture.md`](docs/architecture.md)

---

## 2. 模块依赖与协议边界

```text
Desktop (desktop/)
  └─ Loopback HTTP/SSE + 32B Bearer Token ──> 本地 tukad Sidecar (daemon/)
                                               └─ 可选开启远程监听（二维码配对）

Android (android/)
  ├─ 默认云端 AI ──────> 经 android-bff /api/agent/tuka/* 登录态代理转发到云端无头 tukad（APK 零密钥）
  ├─ 自定义 Tuka 目标 ──> 直连用户手动/扫码配对的桌面端或其他 tukad
  ├─ /api/mobile/* ───> android-bff/（登录、自选股、人气榜、应用更新检查）
  └─ 实时行情 ─────────> 客户端直连东方财富 / 腾讯 / 新浪，不经过任何后端

Web (web/)
  ├─ 页面 + /api/stock-search ──> MySQL
  ├─ /api/agent/tuka/* ─────────> 登录态代理到云端无头 tukad 或用户配置的 Tuka 目标
  └─ /api/agent/* ──────────────> 兼容代理到遗留 tuke-agent（位于 ../stock-project）

Android BFF (android-bff/)
  ├─ /api/mobile/* ─────────────> MySQL（登录、自选股、人气榜）+ GitHub Releases（arloor/tuka）
  ├─ /api/agent/tuka/* ─────────> 登录态代理到云端无头 tukad（服务端注入 TUKA_DEFAULT_TOKEN）
  └─ /api/agent/* ──────────────> 兼容代理到遗留 tuke-agent / media-gateway
```

协议修改约束：
- 修改 `daemon/` 的 HTTP/SSE 接口或事件格式时，需同步核对 `desktop/`、`web/app/lib/tuka-client.ts` 与 `android/app/src/main/java/.../core/agent/`。
- **三端执行过程渲染差异为刻意设计**：Desktop 按 `part` 粒度严格时序交错渲染，Web 与 Android 按 `event` 粒度通过 `aggregateTurnParts` 将单轮思考/工具汇总到正文上方（详见 [`docs/architecture.md#5-三端时间线与执行过程渲染差异刻意为之`](docs/architecture.md#5-三端时间线与执行过程渲染差异刻意为之)），非必要勿强行抹平。
- 修改 `android-bff/` 的 `/api/mobile/*` 契约时，需同步核对 `android/app/src/main/java/.../core/network/MobileApiService.kt`。
- 保持 `android/` 的 `applicationId = "com.anonymous.stocknative"`（prod）与签名策略不变，确保已有手机可覆盖安装。

---

## 3. 品牌图标（单一数据源）

全平台品牌图标统一由 [`desktop/assets/tuka.svg`](desktop/assets/tuka.svg) 派生：

```bash
python scripts/generate-icons.py
```

依赖 Python `Pillow` 与 `resvg-py`，会同步生成：
- **Desktop**：`desktop/assets/tuka.ico`、`tray.rgba`（macOS 上另通过 `iconutil` 生成 `tuka.icns`；非 macOS 宿主不会覆盖已有 `tuka.icns`）
- **Web**：`web/public/tuka.svg`、`favicon.ico`、`logo.png`（192px）、`share-card-logo-v2.png`（512px）
- **Android**：`android/app/src/main/res/mipmap-{mdpi..xxxhdpi}/ic_launcher.png` 与 `ic_launcher_round.png`（API 26+ 另由 `mipmap-anydpi-v26/` + `drawable/ic_launcher_{background,foreground}.xml` 提供矢量 Adaptive Icon）

---

## 4. 本地开发与验证速查

详细步骤与环境变量见 [`docs/local-development.md`](docs/local-development.md)。

| 模块 | 开发启动 | 测试 / 构建验证 | 注意事项 |
| --- | --- | --- | --- |
| `daemon/` | `.\scripts\dev.ps1` 或 `./scripts/dev.sh` | `cd daemon && go test -gcflags="all=-N -l" ./...` | macOS 路径断言差异可加 `TMPDIR=/private/tmp` |
| `desktop/` | 同上 | `cd desktop && cargo test --offline` | 依赖本机已安装 Go（用于自动编译 `tukad`） |
| `android-bff/` | `cd android-bff && cargo run` | `cd android-bff && cargo test --locked` | `.cargo/config.toml` 默认 `SQLX_OFFLINE=true`；如本机设置了 `HTTP_PROXY`，跑 TLS E2E 测试前需清空代理环境变量 |
| `web/` | `npm run web:dev` | `npm run web:typecheck && npm run web:build` | 首次运行先在 `web/` 执行 `npm ci` |
| `android/` | `npm run android:debug:device` | `cd android && .\gradlew.bat testProdDebugUnitTest` | 默认云端目标经 `android-bff` 登录态代理访问；严禁向 APK 注入任何 `tukad` 静态 Token |

Android 端到端真机/模拟器测试规范见 [`android/references/android-app-testing.md`](android/references/android-app-testing.md)。

---

## 5. 发布与部署约定

完整运维流程与生产拓扑见 [`docs/deployment.md`](docs/deployment.md)。

- **Docker 镜像构建硬约束（Windows 宿主机）**：
  - 必须在 WSL Debian **原生文件系统**（如 `~/build/...`）构建，**禁止**直接在 `/mnt/*` 路径执行 `docker buildx` 或 `cargo build`。
  - 统一使用 `cache-builder`（`docker-container` driver + `--network host` + 继承 `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`），缓存固定为 `<image>-buildcache`（默认 `type=registry,mode=max`；`tukad` 配合 BuildKit cache mount 默认使用 `CACHE_MODE=inline` 避免双倍上传）。
- **服务镜像与部署脚本**：
  - 云端无头 `tukad`：[`deploy/tukad-cloud/deploy-k3s.sh`](deploy/tukad-cloud/deploy-k3s.sh) → `quay.io/arloor/app:tuka` → 重启 k3s `default/tuka-agent`
  - Web：[`web/deploy.sh`](web/deploy.sh) → `docker.io/arloor/app:tuka-web` → 更新 `root@ttl.arloor.com:/opt/stock-stack/compose.yaml` 的 `web` 服务
  - Android BFF：[`android-bff/deploy.sh`](android-bff/deploy.sh) → `quay.io/arloor/app:tuka-android-bff` → 更新 `root@ttl.arloor.com:/opt/stock-stack/compose.yaml` 的 `android-bff` 服务（`RN_RELEASE_REPO_NAME=tuka`）
  - Android 正式发版：`npm run release:apk` → 递增 `android/version.properties` 的 `versionCode`（`versionName` 来自 `desktop/Cargo.toml`）→ 构建 `assembleProdRelease` → 打 tag `vX.Y.Z+android.code.N` 并推送至 `arloor/tuka` → 创建 GitHub Release 上传 `release.apk`
  - Desktop 自包含打包：`./scripts/bundle-macos.sh` / `.\scripts\bundle-windows.ps1`
  - 三端 SemVer 共用 `desktop/Cargo.toml`。标签为 `vX.Y.Z+macos`、`vX.Y.Z+windows`、`vX.Y.Z+android.code.N`。不带 bump 时只补发当前版本里还没有的平台；`--bump` 才推进共享版本。macOS 通过本机 `npm run release:macos` 打包签名并调用 `gh release` 发布，不走 GitHub Actions（workflow 已禁用为 `.github/workflows/release-macos.yml.disabled`）。Windows 仅通过本机 `npm run release:windows` 用 Inno Setup 生成安装包并发布，不走 GitHub Actions
- **Argo CD / GitOps（`../settings`）**：
  - 修改 `../settings/k3s/` 前必须先 `git -C ../settings pull --ff-only`，修改后必须提交并推送到 GitHub。
  - k3s 中仅保留 `tuka-agent`（`replicas: 1`）；`web`、`android-bff` 统一由 `root@ttl.arloor.com` Docker Compose 托管。

---

## 6. Prompt Cache 与提示词稳定约束（`daemon/`）

修改 `daemon/` 的系统提示词、工具装配、`BeforeModel` 回调或模型 Provider 适配层时，必须遵守以下前缀缓存（`Tools → SystemInstruction → 头部记忆/历史对话`）稳定原则：

> **绝对红线（零例外）**：在单个会话生命周期内，**不管什么情况下**（包括模式切换、`/plan` / `/approve` / `/keep`、只读或权限边界变化、Artifact 变更、工作区文件编辑、Skill 增删改、长期记忆更新、后台刷新等），**都不允许提示词头部的 `Tools`、`Skill`、记忆（Memory）、`SystemInstruction`、工作区指导文件等任何组成部分发生变化**（不得增删、修改、重排或原地刷新）。需要最新信息一律由模型通过工具按需读取，每轮动态上下文只能追加在 `req.Contents` 最末尾。

- **禁止修改提示词头部组成（`SystemInstruction` / 工作区规则 / `Skill` / 记忆）**：
  - `BeforeModel` 不得根据会话状态在多套系统提示词文案之间动态切换（例如 `daemon/internal/work/work.go` 统一保留单一静态提示词，工具操作细则下沉到静态工具描述）。
  - 禁止在 `SystemInstruction` 中拼入精确到时分秒的时间戳、随机 ID、一次性审批提示或每轮变化的工作快照；需要精确时间时由模型按需调用 `current_time`。
  - 工作区指导文件（`AGENTS.md` / `TUKA.md`）、本地 `Skill` 元数据目录（同时忽略 `~/.codex/skills/.system`）与头部记忆快照（`usermemory`）必须在会话首轮一次性冻结；**任何情况下都不允许在会话中途修改或原地刷新头部内容**。会话中途发生规则编辑、Skill 更新或记忆增删改时，保持头部快照完全不变，由模型通过 `load_skill`、`memory_list` / `memory_read`、`read_artifact` 等工具按需获取最新内容。
  - 每轮变化的动态上下文（如当前模式提示、工作产物状态/快照 `work.BeforeModel`、用户实时引导 `hitl.InjectSteeringIntoRequest`、临时截图 `subagentvision.InjectIntoRequest`）必须以临时 `RoleUser` part 追加在 `req.Contents` **最末尾**（克隆末尾 Content、不回写持久化历史），避免改写头部前缀打穿全部历史对话的 KV Cache。
- **`Tools` 声明列表与顺序严格恒定（零例外）**：
  - `Tools` 位于缓存前缀最前端，任意增删、隐藏、改写 Schema 或重排工具声明都会连带打穿整个 `SystemInstruction` 与历史对话缓存。
  - **无论处于任何模式**（包括 Auto、`/plan`、`/approve`、`/keep` 等所有只读或受限模式），都**严禁**按条件裁剪、隐藏、新增或重排 `Tools` 声明列表（包括 `read_artifact` 等所有工具）。权限边界与只读限制一律在服务端工具执行阶段（如 `BeforeTool` 拦截）强制执行，严禁通过修改 `req.Config.Tools` 破坏 Prompt Cache 前缀。
- **GPT-6.2+ Responses API 的 `instructions` 放置位置与子代理缓存键红线**：
  - **踩坑记录**：GPT-6.1 及之前版本会将 Responses API 顶层 `instructions` 拼在前缀并正常命中缓存；但从 **GPT-6.2（如 `gpt-6.2-sol`）** 起，顶层 `instructions` 会被服务端追加到 `input` 尾部且**永远不进 Prompt Cache**，导致系统提示词每轮全价未缓存计费。
  - **实现约束**：`OpenAIOAuthProfile`（`daemon/internal/model/provider/openairesponses/backend.go`）必须将所有 `system` 消息留在 `input` 中并映射为 `role: "developer"`，**严禁**抽取到顶层 `instructions`；同时将稳定的 `PromptCacheKey` 同步写入 `session_id` HTTP 请求头，避免 Sign in with ChatGPT（Codex 后端）把多轮请求打散到不同推理节点（详见 [`docs/architecture.md`](docs/architecture.md)）。
  - **子进程 Worker 缓存键**：通过 `daemon/internal/agentworker` 隔离运行子代理（如 `browser_agent`、`computer_agent`）时，调用 `Model.GenerateContent` 必须携带子会话与 Agent 身份上下文（`Session()` / `Agent()`）或显式 `adkbridge.WithPromptCacheKey`，确保子代理多步循环稳定生成 `PromptCacheKey` 与 `session_id` 请求头。
- **保持历史消息前缀不可变**：
  - 历史回放（`daemon/internal/model/adkbridge/history.go`）与多轮工具循环中不得回头改写已发送过的早期消息（含头部记忆快照事件）内容或顺序；需要释放上下文时走既定 Compaction 流程，而非逐轮微调历史前缀。
- **系统提示词精简原则（留红线、砍微操）**：
  - 编写或调整 `daemon/internal/agentapp/agent.go`、`daemon/internal/contextcompact/summarizer.go` 等系统提示词时，只声明硬边界（安全/授权/事实性/停止条件）与简洁的输出契约，**避免过程级微操与“补丁叠补丁”式反面禁令**，防止现代模型因字面严格遵循走进机械循环（详见 [`docs/architecture.md`](docs/architecture.md)）。
