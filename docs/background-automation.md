# macOS 电脑操控：实现架构与实验依据

## 当前实现：按动作选路，不按失败次数升级

```mermaid
flowchart TD
  A[computer_agent] --> B[tukad: 串行、命令白名单、写前核验 background-first-v4]
  B --> C[mac-ctl CLI]
  C --> E[Swift Engine]
  M[原生 MCP] --> E
  E --> R[只读: AX 快照 / ScreenCaptureKit]
  E --> W[写入: BackgroundTarget 校验窗口、快照、进程和隔离状态]
  W -->|auto / background| X[AX 引用或坐标匹配]
  X -->|尚未写入且不支持| P[按动作判定 PID 资格并预构造完整事件]
  P -->|无可用路径且 auto| F[临时激活、核对焦点、操作、尝试恢复]
  P -->|无可用路径且 background| S[停止]
  W -->|显式 activate| F
  X -->|已执行| V[只读核验效果，不自动重放]
  P -->|postToPid| V
  F --> V
```

| 动作 | 后台选择 | 效果证据 |
|---|---|---|
| 左键单击 | `@eN` 重新解析；坐标使用窗口内逻辑点，取快照同一分支最深的交互控件后重新解析。行、状态控件优先，普通 `AXButton` 需支持 `AXPress`。若 AX 未执行且无适用动作，目标校验通过、策略允许、事件能绑定窗口时尝试一次 PID 单击，不按包名或框架筛选 | 行和状态值由控制器回读；普通按钮与 PID 仅确认派发，由调用方核对目标 UI |
| 双击 / 右键 | 显式 `--double` 或 `--right`，互斥；所有通过目标校验的普通应用均可尝试 PID。右键和双击不转换为 AX 单击 | 双击可能产生两次单击；右键回调不等于菜单弹出 |
| 滚动 | 可写 AX 滚动条优先，缺失时 PID 完整手势 | AX 回读进度或边界；PID 比较目标区域可见行。确认未动并排除边界、延迟及错误区域后才考虑显式前台 |
| 填充 / 键盘 | `fill` 优先 AX 写值；`key`、`type` 仅前台 | AX 回读文本；前台操作须核对实际界面 |

- [Engine.swift](../computer-use/macos/Sources/MacCtlCore/Engine.swift) 决定路由；[Accessibility.swift](../computer-use/macos/Sources/MacCtlCore/Accessibility.swift) 复核引用，坐标匹配不做全局命中测试。并列分支、失效引用、已知禁用或敏感控件不是降级信号。`TUKA_MAC_AX_GRANTS` 显式设置时保留原有仅可验证 AX 的限制，详见[运行时规则](automation.md)。
- [EventInjector.swift](../computer-use/macos/Sources/MacCtlCore/EventInjector.swift) 共享窗口路由，绑定全局点、翻转后的窗口局部点和窗口 ID。每对按下/释放前检查隔离，逐事件复核进程启动时间；双击使用 clickState 1、2，不移动真实鼠标预热。`ok [pid_event]` 不代表业务成功。`AXPress` 返回 `cannotComplete` 也可能已执行，绝不因此自动再点击。`background` 禁止主动激活，不能保证目标应用不自行激活。
- [点击矩阵](../computer-use/macos/Tests/Integration/ScrollMatrix/README.md) 中 PID 单击 4/16（仅 GPUI）、双击和右键各 16/16。结果只描述夹具，不用于推断任意应用的能力。Bundle ID 仍用于身份核验、敏感应用拦截和可选的 AX 限制。派发后画面不变不足以判定未生效，不能自动补点。虚拟屏和 Electron CDP 不是运行时兜底。

---

## 历史实验和候选方案（以下不是当前运行时契约）

**决策快照：2026-12-12 · macOS 工作树。** 本文用于决定下一步做什么，不代表已发布能力。运行时行为以[自动化指南](automation.md)和控制器代码为准。

- **现在保留严格 AX。** 对已授权、能确认身份并回读效果的原生控件，优先使用辅助功能（AX）。不为了滚动而默认创建虚拟屏。
- **GPUI 优先验证进程定向滚动的生产条件。** 夹具在遮挡和跨全屏时都能滚动，但真实应用未必有 `ScrollHandle` 这样的回读渠道。不能用滚轮成功推断点击或键盘输入也安全。
- **Electron 优先验证页面层操控。** 比较 agent-browser 经 Chrome DevTools Protocol（CDP）发送滚轮与直接操作 DOM 容器。两者目前都没有实测结果；无授权连接时不自动重启应用或启用调试。

## 1. 从问题找到测试资产

| 要回答的问题 | 仓库入口 | 使用边界 |
|---|---|---|
| 如何构建、选场景、查看失败？ | [集成测试入口](../computer-use/macos/Tests/Integration/README.md)、[矩阵复跑手册](../computer-use/macos/Tests/Integration/ScrollMatrix/README.md)、[构建脚本](../computer-use/macos/Tests/Integration/ScrollMatrix/build.sh) | GUI 与虚拟屏分别显式授权；构建不等于实测 |
| 严格 AX 是否既生效又隔离？ | [AppKit 接收端和 Guard](../computer-use/macos/Tests/Integration/CrossSpaceFixture.swift)、[跨 Space 协调器](../computer-use/macos/Tests/Integration/CrossSpaceProbe.swift)、[共享采样器](../computer-use/macos/Tests/Integration/WindowSampler.swift) | 独立回读复选框、文本、文档位置和前台状态 |
| 谁在发事件，谁在判定成功？ | [AX/PID 实验执行器](../computer-use/macos/Tests/Integration/ScrollMatrix/Run.swift)、[编排与断言](../computer-use/macos/Tests/Integration/ScrollMatrix/matrix.py) | PID 指 `CGEvent.postToPid`，仅投递给自建测试进程；`posted` 不等于成功 |
| 各框架如何确认位移？ | [AppKit / SwiftUI](../computer-use/macos/Tests/Integration/ScrollMatrix/Native.swift)、[GPUI 列表](../computer-use/macos/Tests/Integration/ScrollMatrix/gp/src/main.rs)、[GPUI 开关](../computer-use/macos/Tests/Integration/ScrollMatrix/gp/src/switch.rs)、[Electron 页面](../computer-use/macos/Tests/Integration/ScrollMatrix/fixture.js) | 分别读取 `documentVisibleRect`、`ScrollGeometry`、`ScrollHandle`、开关回调和 `scrollY`；Electron 夹具执行 JS 是测量，不是 CDP 输入 |
| 虚拟屏能否稳定创建和释放？ | [显示器探针](../computer-use/macos/Tests/Integration/VirtualDisplayProbe.m) | 自检、空载、放置窗口是三个不同阶段；任一恢复异常都停止 |
| 如何核对历史结论？ | [脱敏数据](../computer-use/macos/Tests/Integration/ScrollMatrix/observations.json)、[RED](../computer-use/macos/Tests/Integration/RED_REPORT.md)、[GREEN](../computer-use/macos/Tests/Integration/GREEN_REPORT.md)、[早期跨 Space](../computer-use/macos/Tests/Integration/CROSS_SPACE_REPORT.md) | JSON 是本次数字来源。旧报告包含不同策略、前台或历史实验，不合并统计 |

## 2. 观测与解释

### 严格后台基线

`strictAX`：AppKit 同桌面和跨全屏各 60/60（每组点击、填充、滚动各 20 次），分别采样 2,151 和 2,117 次。跨 Space 夹具特意让目标仍能以主窗口身份被精确识别。若辅助功能树只暴露干扰窗，不应按相似标题、位置或焦点替换目标。

复现旧失败时先区分三类问题：夹具 Bundle 与快照缓存路径是否正确；进程启动时间和窗口身份能否复核；窗口提供者是否仍暴露可读控件。前两类已在测试和控制器中修正，第三类不是所有应用都能解决。

### 滚动矩阵

每格按 **AX / PID** 排列。前三列来自 `extended`，虚拟屏来自较早的 `historicalScroll`，不是同一轮配对试验。普通后台只说明非前台，不能当作完全遮挡。每条路径使用独立实例，从顶部向下请求 120，最多三次。

| 接收端 | 普通后台 | 完全遮挡 | 跨全屏 Space | 虚拟屏后台（历史） |
|---|---|---|---|---|
| AppKit | 3/3 · 3/3 | 3/3 · 3/3 | 3/3 · 3/3 | 3/3 · 3/3 |
| SwiftUI | 3/3 · 3/3 | 3/3 · 3/3 | 3/3 · 3/3 | 3/3 · 3/3 |
| GPUI | 拒绝 · 3/3 | 拒绝 · 3/3 | 身份缺失 · 3/3 | 拒绝 · 3/3 |
| Electron | 拒绝 · 3/3 | 拒绝 · 0/1 | 身份缺失 · 0/1 | 拒绝 · 3/3 |

- **拒绝**：三次 `unsupported`，没有执行写入。**身份缺失**：首个 AX 请求未能绑定快照，旧记录 `rows=0`，不是三次失败。**0/1**：只派发一次，355 ms 后再只读等待 1,500 ms，Electron 仍无位移；其余两次未发。不能据此断定是 Chromium 节流、事件路由还是其他原因。
- **位移不等于请求量**：原生 AX 改归一化进度，原生滚轮也可能有不同位移。仅 GPUI 普通后台压力组逐次验证 120，100/100、累计 12,000；不推及遮挡、跨屏或其他框架。
- **目标隔离**：AppKit 同进程重叠双窗、同窗左右双区域，各路径各 3/3，干扰项前后均为零。GPUI、Electron 尚无相同覆盖。
- **GPUI 点击反例**：早期物理屏预热后仍三次缺引用，虚拟屏三次切换；后来物理屏也出现 `true → false → true`。缺引用不是派发失败；可见性、预热和启动顺序未分离，不能把成功归因于虚拟屏。
- **显示器生命周期**：空载稳定 2.001 秒、127 个样本；历史四应用挂载 40.012 秒、2,791 个样本。原屏恢复连续核对 10 次。先建 Guard 后挂载曾导致失焦，挂载本身并非无扰动。当前矩阵入口的 56 秒观测窗口未由这些历史数据验证。

`historicalScroll` 为 16 组、48 次请求、2,583 个样本；`extended` 是 30 组代表性记录、8,989 个样本，含拒绝、失败、开关和压力测试，最大采样间隔 30.06 ms。两批滚动观测期均未发现焦点、光标或主屏 Space 变化。不要把组数、采样数和操作数相加当作成功率；采样不覆盖间隙、建窗和拆屏，也未验证真人并发。数据仅来自本机隔离夹具，不外推到 Windows 或所有第三方应用。

## 3. 按动作选择实现

这里的“候选”是待论证路径，不是运行时自动降级顺序。先确定操作对象是页面、原生控件还是窗口，再判断可用能力和授权，不能只看应用名。

| 对象与动作 | 当前可用路径 | 建议与启用前提 | 成功证据 / 停止条件 |
|---|---|---|---|
| Edge / Chrome 网页 | `browser_agent` | 保持现有浏览器连接、接管和隔离策略 | 回读目标容器或页面业务状态；接管即停 |
| AppKit / SwiftUI 原生滚动 | 已授权、可写且可读的 AX 滚动条 | 继续首选 AX；先辨别边界、方向及嵌套容器 | 目标进度按预期变化；边界单列，不算位移 |
| 原生状态控件、行选择、文本填充 | 严格 AX 限定动作 | 核对角色、所属窗口、可写性；不推导通用按钮或键盘能力 | 状态、选择或非敏感值回读；身份不明不写 |
| GPUI 自绘列表 | 没有可用 AX 条时不支持 | 仅将 PID **滚动**列为候选；需多窗、区域、并发及真实应用回读通过 | 可见行锚点或可信偏移变化；只有派发回执则未验证 |
| GPUI 开关、输入 | 仅匹配且可回读的 AX 控件 | 允许有界只读预热；点击、文本分别验证 | 缺引用、不可写或安全字段即停；不用滚轮结论授权输入 |
| Electron 页面，已有明确授权的连接 | 当前 Tuka 无 Electron CDP 入口 | 优先验证 agent-browser 页面适配；按任务选择 DOM 定位、容器滚动或 CDP 滚轮 | 目标元素、容器、业务状态分别回读；截图新鲜度另验 |
| Electron 无可用连接，或原生菜单、文件弹窗 | `computer_agent` 仅限现有原生能力 | 不自动开启调试、重启应用或借用浏览器档案；需要新能力时先征得授权 | 无法确认目标或无安全动作则报告限制 |
| 隐藏、最小化、不可见且无可靠回读 | 不自动显示、激活或移动窗口 | 虚拟屏仅作显式授权实验，非默认后端 | 拓扑、焦点和清理单独验收；恢复异常禁止重试 |

## 4. 候选架构与失败语义

现有 [browser_agent 参数](../daemon/internal/browseragent/subagent.go)与[浏览器选择](../daemon/internal/browseragent/browser.go)只支持 `auto`、`edge`、`chrome`。[内置 Skill](../builtin-skills/agent-browser/SKILL.md) 提及 Electron 专用工作流不等于已接入。桌面侧由 [daemon](../daemon/internal/computeragent/ctl.go) 核验 `strict-background-v1`，由 [BackgroundPolicy](../computer-use/macos/Sources/MacCtlCore/BackgroundPolicy.swift) 校验宿主精确 `bundleID:action` 授权，默认空。现有 AX 授权不能直接用于 PID 或 CDP。

建议复用现有两个隔离 worker 和本机串行队列，不为 Electron 再建一个模型子代理。下图虚线表示未实现或未准入的路径。

```mermaid
flowchart TD
    A[任务：目标、动作、预期效果] --> B[宿主：只读识别、授权、串行调度]
    B --> C[browser_agent]
    B --> D[computer_agent]
    C --> E[Edge / Chrome 页面]
    C -.-> F[Electron 页面适配器]
    D --> G[mac-ctl 严格 AX]
    D -.-> H[仅定向滚动实验]
    E --> I[效果回读与隔离复核]
    F --> I
    G --> I
    H --> I
    I --> J[结果、证据与清理]
```

1. **识别与绑定**：宿主维护短时目标句柄，关联实例、动作、授权范围和过期条件。原生侧绑定进程启动时间、窗口 ID、几何及快照代际；页面侧另绑定应用实例、窗口、页面目标、frame 和导航代际。多目标不唯一时停止，不由模型任意指定连接地址。
2. **只在派发前选路**：无能力、无授权、身份不明分别返回。页面切到原生弹窗视为新目标，释放原控制权后重新识别、授权和快照；两条链路不能并发写。虚拟屏是独立的环境实验，不是一次失败后自动执行的动作。
3. **一次派发、只读复核**：先记录预期变化与隔离基线。已派发但超时、断连、无回读或 `background_effect_unverified`，只允许有界只读确认，禁止改走另一条路径重发。`background_isolation_changed`、目标变更、锁屏或取消立即停止写入，不抢回焦点。只读确认仍不足就明确返回“可能已生效”。
4. **接管与回收**：`human_takeover` 后不自动续跑，用户明确继续才重新获取目标和引用。Electron 不假设已有浏览器桥接浮层，必须先验证独立停止入口。只释放本次拥有的资源，不关闭用户应用。按运行及动作 ID 记录路径、拒绝原因、前后摘要、耗时、采样间隔与清理结果；不保存调试地址、凭据、输入正文或完整页面。

## 5. 下一轮论证顺序与准入条件

以下均为**计划**。先在一次性应用和隔离数据目录中实验，不连接真实用户应用。每条路径单独建实例，固定版本、内容、滚动起点、视口和等待窗口。失败保留原始记录，不把补测覆盖到初次失败上。

| 顺序 | 要回答的问题 | 最小对照与验收 | 结果如何影响实现 |
|---|---|---|---|
| P0 | Electron 能否在不可见时完成页面任务？ | 固定 Electron 版本，普通、完全遮挡、跨全屏、最小化、隐藏五态；对照 PID、CDP 滚轮、DOM 容器滚动、元素滚入视口。记录页面可见性、滚轮接收计数、容器偏移、行锚点和截图帧。区分整页、内层容器和虚拟列表 | DOM 成功而滚轮失败，只支持有明确容器的任务；状态已变但截图未更新，不宣称视觉可用；只有可见时成功才考虑虚拟屏对照 |
| P0 | Electron 能否安全附着和停止？ | 单窗、同名多窗、WebView、导航、目标关闭重建、取消和接管；另测无授权、无连接、连接中断。验证原生弹窗不误落到页面 | 误选、自动重启、跨实例操作或取消后继续写入均阻断接入。仅在已授权且唯一绑定时考虑扩展 `browser_agent` |
| P1 | PID 滚动能否脱离夹具回读？ | GPUI、Electron 各补同进程重叠双窗、并排和嵌套区域；上下方向、边界、缩放、遮挡及跨 Space。将外部可读锚点与夹具内部偏移盲比，压力组再测 100 次 | 没有外部证据或误动干扰项时维持测试专用；按框架、动作及场景分别准入 |
| P1 | 真人并发和异常退出是否安全？ | 有人值守，先测纯人工基线，再并发已知次数的非敏感按键、鼠标和目标滚动；另测超时、取消、进程重启。独立人工模式，不放宽默认静止断言 | Guard 不丢键、不多键、不误滚；目标不收人工键；不抢焦点、不切屏、无残留。未完成前不宣称无干扰 |
| P2 | 点击、填写及虚拟屏是否需要单独支持？ | 对开关和非敏感文本分别测一次性效果与重复风险；仅在页面路径不足时比较同等可见度的物理屏和虚拟屏，分开统计挂载、操作和释放 | 不从滚动推断点击或键盘能力；不能稳定恢复原屏则不引入运行时显示器管理 |

**建议试验门槛**：先每格 3 次独立冷启动做可行性筛查，再对候选支持格做 20 轮回归，明确分列成功、边界、未派发、未验证、隔离失败和未运行。支持格须逐次验证预期效果，所有负例均须按预期拒绝或停止；任何误投、意外激活、切屏、重复写入或资源残留都阻断准入。通过夹具只允许进入受控试点，不自动打开生产权限。
