# macOS 后台输入实验记录 · 2026-12-12

[返回实现矩阵、候选架构与下一轮验证计划](../../../../../docs/background-automation.md)

这是隔离测试，不是生产能力开关。`Run.swift` 只向自己创建并核对 PID、Bundle、标题及窗口 ID 的测试进程投递；点击探针不调用生产前台兜底。历史前台实验见 [RED](../RED_REPORT.md)、[GREEN](../GREEN_REPORT.md)、[跨 Space](../CROSS_SPACE_REPORT.md)，不要与本轮数据合并。数字是本机观测，不是兼容性保证。

## 历史基线

- 首轮曾因裸程序 Bundle、错误的 TMPDIR 假设、缺失 launchDate、跨 Space 的 AXWindows 为空而失败。改用测试 .app、实际缓存路径、内核进程启动时间和精确 AXMainWindow 匹配。只暴露遮挡窗时不允许替代目标。
- 严格 AppKit 主窗口（另有干扰窗）：同 Space 和跨全屏各 20 轮点击、填充、原生滚动，分别 60/60；2,151 和 2,117 次采样，最大间隔 27.94、21.37 ms。核验控件回读、Guard、光标、Space 和遮挡顺序。
- 虚拟屏可在线但没有 CGDisplayMode；仅对新增屏用 CG 几何、NSScreen 1× 和固定刷新间隔交叉核验。1440×900、30 Hz 空载 2.001 秒 / 127 样本；四应用挂载 40.012 秒 / 2,791 样本。原屏 3840×2160、逻辑 1920×1080、120 Hz，释放后连续 10 次拓扑一致。曾有先启动 Guard 后挂载导致失焦，不能声称挂载本身无扰动。
- GPUI 0.3.16 开关：早期冷启动物理屏缺引用、虚拟屏一次切换；预热对照物理屏三次缺引用、虚拟屏三次切换。本轮物理屏也出现 true → false → true。窗口可见性、预热、启动顺序尚未独立控制，不能归因于虚拟屏。

历史滚动每格 3 次，表内为最终逻辑偏移，拒绝表示未派发且位移为零。两屏共 48 次，2,583 个采样；滚动期间未观测到切焦点、切 Space 或移动光标。

|接收端|物理 AX|物理 PID|虚拟 AX|虚拟 PID|
|---|---:|---:|---:|---:|
|AppKit|810|581|810|627|
|SwiftUI|810|630|810|646|
|Electron 39.2.7|拒绝|360|拒绝|360|
|GPUI|拒绝|360|拒绝|360|

## 新增对照

每格 **AX / PID**。3 表示三次均正向移动；拒绝为 3 次 unsupported；身份缺失表示 AX 快照无法绑定进程，首次请求即停止；无位移表示仅发一次即停止，余下两次未执行。物理屏基线只要求非前台，不等于完全遮挡。

|接收端|物理屏后台|完全遮挡|跨全屏 Space|
|---|---|---|---|
|AppKit|3 / 3|3 / 3|3 / 3|
|SwiftUI|3 / 3|3 / 3|3 / 3|
|GPUI|拒绝 / 3|拒绝 / 3|身份缺失 / 3|
|Electron|拒绝 / 3|拒绝 / 无位移|身份缺失 / 无位移|

- Electron 首轮完全遮挡 355 ms 无位移；新实例复测完全遮挡和全屏，均再只读等待 1,500 ms，scrollY 仍为 0，末次回读文件年龄分别约 38、16 ms。不能证明渲染器内部原因，也不可自动重发。
- AppKit 同进程重叠双窗（上层干扰窗覆盖操作点）及同窗左右双区域（左侧为目标）各 AX 3/3、PID 3/3，干扰项前后偏移均为零。未覆盖其他框架的多窗或双区域。
- GPUI 单窗、普通桌面 PID 连续 100/100，逐次 120，共 12,000。未在遮挡或跨 Space 下跑 100 次。AX 的 amount 映射为归一化步长；原生滚轮量也会变化，不作精确像素承诺。
- [观测汇总](observations.json) 中 extended 为 30 组代表性轨迹（含拒绝、失败、开关与压力），8,989 个样本，最大间隔 30.06 ms；未发现前台/光标/主屏 Space 改变或相对层级丢失。不是连续无间隙证明，不含建窗、Guard 进出全屏和拆屏。准备期遇到自动合并标签、遮挡未就绪时未派发，改为禁用测试进程自动合窗、预检顺序后重跑。旧数据中的身份缺失在首次操作前中断，rows=0；新探针另记错误行。没有重复挂载虚拟屏，历史虚拟测试不代表新入口已通过实机验收。

## 复跑

在 `computer-use/macos` 下执行。macOS 15+、Swift 工具链、Python 3.9+、Rust 2024；Electron 下载脚本仅 Apple Silicon，按固定 SHA-256 校验到 `.build`。默认不安装或请求系统权限。仅在已有辅助功能和屏幕录制权限、桌面解锁、允许前台 Guard 时运行。测试时保持键鼠静止。遮挡布局以 1920×1080 逻辑主屏为基准，不满足几何条件即停止。

```sh
M=Tests/Integration/ScrollMatrix
bash "$M/build.sh"                 # 不开窗；仅原生可加 --native-only
bash "$M/electron.sh"              # 可选；已有运行时不要重复下载
.build/display-probe --self-test
# 以下均需人工同意。每行独立执行，核查后再继续。
bash Tests/Integration/run_all.sh --cross-space --confirmed-gui same
bash Tests/Integration/run_all.sh --cross-space --confirmed-gui full
python3 "$M/matrix.py" --confirmed-gui physical
python3 "$M/matrix.py" --confirmed-gui physical --route switch
python3 "$M/matrix.py" --confirmed-gui windows
python3 "$M/matrix.py" --confirmed-gui panes
python3 "$M/matrix.py" --confirmed-gui covered --route PID
python3 "$M/matrix.py" --confirmed-gui full --route PID
python3 "$M/matrix.py" --confirmed-gui stress
```

`--kind appkit|swiftui|gpui|electron` 可单独选接收端；`--route AX|PID` 选路径。完全遮挡及全屏建议逐项运行；已知失败返回非零并停止整批，不能把未跑项算失败。unsupported 是明确拒绝，脚本完成不等于位移成功。每次会打印临时目录，核对各组 `log`、`result.json`、`state.json` 和完成组 `summary.json`；原始 trace 可能包含窗口编号和坐标，不要提交。`Run.swift` 中 AX 使用 Engine，PID 使用私有事件源分阶段投递。实际回读分别来自 documentVisibleRect、ScrollGeometry、scrollY 和 ScrollHandle，而非事件计数。

**额外授权的虚拟屏**：同桌面与全屏严格用例通过，再单独运行 `.build/display-probe --confirmed-empty-display`；确认退出 0、原屏恢复且无残留才可执行 `python3 "$M/matrix.py" --confirmed-gui virtual --confirmed-display`，开关对照另加 `--route switch`。新测试专用挂载上限按 56 秒观测窗口设计，先挂载再交给测试 Guard；旧 `--confirmed-app-display` 仍是 8 秒。确认 `display.log` 恢复 10 次，退出非零时先查原因，恢复异常绝不重试。

**人工并发（未执行）**：另约有人值守时段。现有自动验收把任何键鼠干扰判为失败，不可直接拿它判并发成功。先用一次性 Guard 做只读基线，记录手动移动轨迹及固定次数的无敏感按键；随后在独立人工模式中仅允许预定的光标移动与 Guard 按键计数，向隔离列表连续下滚，同时重复相同人工动作。核对 Guard 键数、用户侧无额外滚动、接收端位移与无误收按键、焦点和 Space 不变；遇意外切屏或误投立即中止。当前未实现自动区分人工与合成输入，需另行仪器化，不修改默认断言。

## PID 点击矩阵 · 2026-12-12

[脱敏计数与采样](click-observations.json) · 每格依次是单击 / 双击 / 右键，✓ 表示回调数量完全符合预期，– 表示观察期内零回调。每种动作在新启动的独立测试进程中只做一次，不用双击补发单击。

|夹具|普通后台|完全遮挡|跨全屏 Space|虚拟副屏|
|---|---|---|---|---|
|AppKit|– ✓ ✓|– ✓ ✓|– ✓ ✓|– ✓ ✓|
|SwiftUI|– ✓ ✓|– ✓ ✓|– ✓ ✓|– ✓ ✓|
|GPUI|✓ ✓ ✓|✓ ✓ ✓|✓ ✓ ✓|✓ ✓ ✓|
|Electron|– ✓ ✓|– ✓ ✓|– ✓ ✓|– ✓ ✓|

- `Run.swift` 仅向自建进程窗口中心 `postToPid`，每对 down/up 间隔约 20ms，双击 clickState 为 1、2。不发送 mouseMoved，不激活或恢复层级。动作后等至少 960ms，核对接收端心跳和累计计数。`passed` 表示动作效果；脚本正常退出表示观测完整、隔离检查通过，并不要求所有动作生效。
- `counts` 为左键回调、双击识别、右键回调、干扰窗回调。AppKit 记录 NSView mouseUp 和 clickCount，GPUI 记录 on_click 和 click_count，Electron 记录按钮 click、dblclick 和 contextmenu。三者双击期望 `[2,1,0,0]`，所以双击可能产生两次单击副作用。SwiftUI 使用互斥 TapGesture，双击期望 `[0,1,0,0]`。SwiftUI 右键由 NSHostingView 捕获；除 Electron 外右键计 mouseUp，不代表菜单可用。并非所有框架都测试了原生按钮。
- 主矩阵 36/48，4,221 个采样。另测 AppKit 同进程重叠双窗 3 组，261 个采样，单击无响应，双击和右键命中目标，干扰窗均为零。没有验证其余框架多窗。Guard 未收到键鼠事件，采样未发现前台、光标、主屏 Space 或相对层级异常。最大采样间隔 90.14ms，不能排除间隙变化，也没有监听其他真实应用的点击。三轮虚拟屏各约 56 秒，均通过拆屏后连续 10 次拓扑检查。仅点击阶段统计，不含建窗、切屏和挂载；不代表真实应用或并发使用的可靠性。
- 初版复用 URL 读取时间戳导致心跳误判，已改为重新取资源属性。排除早期同进程连续动作试跑及预检失败；仅对派发前未建立遮挡的情况有限重建夹具。未测 AXPress 或生产前台路径。

在 `computer-use/macos` 下按前述权限要求构建，确保 Electron 已就绪。**每行均需同意 GUI 干扰**，虚拟屏额外确认；恢复异常立即停止。

```sh
M=Tests/Integration/ScrollMatrix
python3 "$M/matrix.py" --confirmed-gui physical --route click
python3 "$M/matrix.py" --confirmed-gui covered --route click
python3 "$M/matrix.py" --confirmed-gui full --route click
python3 "$M/matrix.py" --confirmed-gui windows --route click
python3 "$M/matrix.py" --confirmed-gui virtual --confirmed-display --route single
python3 "$M/matrix.py" --confirmed-gui virtual --confirmed-display --route double
python3 "$M/matrix.py" --confirmed-gui virtual --confirmed-display --route right
```
