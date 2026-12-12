# 原生控制器调试参考

仅在用户明确要求底层 CLI/MCP 调试时使用。本文件中的 mac-ctl/win-ctl mcp 是旧的底层工具入口，不会调用 daemon worker。

# Desktop Computer-Use (`win-ctl` on Windows / `mac-ctl` on macOS)

原生编译的后台优先桌面控制工具（单二进制，同时支持 **CLI** 与 **MCP Server** 模式），用于对 Windows / macOS 桌面应用进行无打扰（尽量不切前台）的界面检查、截屏与交互操作。

- **Windows（原生 Rust + Win32 / UI Automation）**：
  ```powershell
  $WIN_CTL = "$env:USERPROFILE\.tuka\skills\win-computer-use\bin\win-ctl.exe"
  ```
- **macOS（原生 Swift + AXUIElement / ScreenCaptureKit）**：
  ```bash
  MAC_CTL="/Applications/Tuka.app/Contents/Helpers/mac-ctl"
  ```

## 按平台选择操作方式

macOS 后台优先：每次写前指定 `--window` 重新 `snapshot`。`auto` 单击优先 `@eN` 或坐标匹配的 AX 控件（含普通按钮）；无 AX 路径时，通过目标校验且允许事件输入的应用均可尝试一次 PID 单击。明确请求的双击、右键和无原生滚动条的滚动可走 PID。禁止用双击替代单击。`pid_event`、无状态 `AXPress` 仅表示派发，须回读结果；效果不明禁止重发。无后台路径时才临时激活（可能切 Space，尽力恢复焦点）；`key`、`type` 需要前台。`--mode background` 禁止激活；隐藏、最小化不自动恢复。

Windows 仍优先 UIA 语义操作，再尝试 PostMessageW，必要时显式短时激活。

## Windows 标准工作流

### 1. 环境自检
```powershell
& $WIN_CTL doctor
```
检查 `accessibility`（UI Automation COM）、`screenLocked` 和 `isElevated`（若目标窗口为管理员权限运行，需管理员权限以跨越 UIPI）。

### 2. 定位目标窗口（锁定 `wid=` / HWND）
```powershell
& $WIN_CTL windows --app tuka
& $WIN_CTL windows --app msedge
```
后续示例中的 `$WID` 取自输出的 `wid=`，用 `--window` 指定它可避免多窗口歧义。

### 3. 后台感知界面（UI Automation 语义树 + 单窗后台截屏）
- **优先导出语义树**（获取 `@e1`, `@e2`... 控件引用，不激活窗口）：
  ```powershell
  & $WIN_CTL snapshot --window $WID
  & $WIN_CTL snapshot --window $WID --interactive --query "Submit" --bounds
  & $WIN_CTL snapshot --window $WID --interactive --query "Submit" --bounds --diff
  ```
- **后台单窗口截屏**（基于 `PrintWindow(PW_RENDERFULLCONTENT)`，窗口被完全遮挡也能抓图；自动裁掉 DWM 阴影边，默认输出 1x 逻辑像素尺寸，与相对点击坐标 **1:1 对齐**；高分屏需要原始物理像素原图时加 `--retina`）：
  ```powershell
  # 带 @eN 标注框（Set-of-Mark）
  & $WIN_CTL screenshot --window $WID -o $env:TEMP\win.png --annotate

  # 对 GPUI / DirectX 等自绘界面叠加 100px 坐标网格标尺
  & $WIN_CTL screenshot --window $WID -o $env:TEMP\win.png --grid

  # 保留 4K / HiDPI 原始物理像素 PNG（不做 1x 逻辑像素双线性缩放，适合文档配图或字体渲染排查）
  & $WIN_CTL screenshot --window $WID -o $env:TEMP\win_retina.png --retina
  ```

### 4. 执行交互（后台优先，支持操作后顺手截屏验收）
> **PowerShell 提示**：`@eN` 在 PowerShell 中会被解析为数组 Splatting 语法，调用 `click` / `fill` 时务必用单引号包裹（例如 `'@e5'`）。
```powershell
# L1 真后台语义点击（推荐）
& $WIN_CTL click --window $WID '@e5' --wait-ms 250 --screenshot $env:TEMP\after.png

# 已确认 UIA Invoke 无效时，绕过 Invoke 后重试
& $WIN_CTL click --window $WID '@e5' --mode background

# L1 真后台文本填充
& $WIN_CTL fill --window $WID '@e8' "Hello Tuka"

# 快捷键（修饰键组合自动 L3 短时激活并还原前台，单键走 L2 后台）
& $WIN_CTL key --window $WID ctrl+b --wait-ms 250 --screenshot $env:TEMP\after_key.png

# 输入文本（默认 L2，向窗内焦点子窗口投递 WM_CHAR）
& $WIN_CTL type --window $WID "search text"

# 坐标点击（相对窗口左上角的逻辑坐标，依次尝试 L1.5 UIA 命中和 L2 后台 PostMessageW）
& $WIN_CTL click --window $WID 220 180 --wait-ms 300 --screenshot $env:TEMP\after_click.png

# 滚动（方向语义由控制器转换；默认 L2 后台 WM_MOUSEWHEEL，不切前台）
& $WIN_CTL scroll --window $WID 500 300 --direction down --amount 120
```

### 5. 恢复窗口或切换虚拟桌面

```powershell
# 恢复同桌面的最小化、隐藏或离屏窗口
& $WIN_CTL show --window $WID

# 临时切换到其他虚拟桌面，记录输出中的 previousPid
& $WIN_CTL show --window $WID --no-restore-focus
# 完成该窗口的交互后，使用记录的 PID 恢复焦点
& $WIN_CTL restore-focus --pid $previousPid
```

## macOS 和 Windows 紧凑输出

macOS 的 `mac-ctl` 来自本项目 `computer-use/macos/`，Tuka 安装包内已附带二进制。独立构建可在 `computer-use/` 执行 `./install.sh`，然后使用 `./bin/mac-ctl`。

`mac-ctl` 和 `win-ctl` 的 CLI 及 MCP 工具内容均返回紧凑文本，窗口 ID 显示为 `wid=`，控件引用显示为 `@eN`，无需输出格式参数。MCP 使用 JSON-RPC 封装并内联返回截图图片块。Windows 截图输出示例为 `ok screenshot wid=98765 1200x900 logical=800x600 method=printwindow path=shot.png`，其中 `logical=` 给出交互坐标所用的逻辑尺寸。

```bash
"$MAC_CTL" doctor
"$MAC_CTL" windows --app Tuka
"$MAC_CTL" snapshot --window <WID>
"$MAC_CTL" snapshot --window <WID> --interactive     # 仅交互控件
"$MAC_CTL" snapshot --window <WID> --query "Submit"  # 关键词过滤
"$MAC_CTL" snapshot --window <WID> --bounds          # 附带坐标
"$MAC_CTL" snapshot --window <WID> --diff            # 相对上次快照的变化
```

在两个平台上，先获取完整快照，再保持筛选条件一致进行增量读取。`+` / `~` / `-` 分别表示新增 / 修改 / 移除节点。遇到完整快照回退时以完整快照为准，后续点击或输入使用最新的 `@eN` 引用。

## 滚动定位与结果验证

- 先从最新截图或元素边界确定真正的滚动容器（弹窗内列表、侧栏、详情区等）。`rx/ry` 是相对窗口左上角的逻辑点坐标，不是 0～1 比例，也不是 Retina 截图的物理像素；坐标必须落在目标容器内部。
- `--direction up|down|left|right --amount 120`：Windows 为滚轮单位，macOS 请求原生滚动条全程的 10%，单次最多 25%。回读可见行，不能用激活补救 macOS 后台失败。
- 点击列表条目后，同样要验证选中状态和详情标题，确认详情属于目标条目后再读取字段。

## 安全边界
- 默认禁止操作敏感系统与密码管理应用（Windows 设置 `SystemSettings.exe`、Windows 安全中心 `SecHealthUI.exe`、UAC/凭据弹窗 `CredentialUIBroker` / `consent`、1Password、Bitwarden、KeePassXC 等），且密码输入框值恒脱敏为 `<redacted>`。
- 禁止无目标全屏盲点：每条操作命令必须显式指定 `--window`、`--app`、`--title` 或 `--pid`。

## 作为 MCP Server 接入（Antigravity / MCP 客户端）

`win-ctl` 内置 stdio JSON-RPC 2.0 MCP Server，提供 `win_doctor`、`win_list_windows`、`win_snapshot`、`win_screenshot`、`win_click`、`win_fill`、`win_key`、`win_type`、`win_scroll`、`win_show`、`win_restore_focus`。`win_screenshot` 内联返回 PNG 图像块。

```json
{
  "mcpServers": {
    "win-computer-use": {
      "command": "C:\\Users\\<your-user>\\.tuka\\skills\\win-computer-use\\bin\\win-ctl.exe",
      "args": ["mcp"]
    }
  }
}
```

## 重新编译（Windows）

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

## macOS 和 Windows 不可见窗口恢复

Windows 隐藏、最小化或托盘应用需要先 `show`；macOS 不自动恢复。

## 跨 Space / 跨虚拟桌面与只读任务

- macOS 的 hidden、minimized、offscreen 及其他 Space 窗口均可直接 `snapshot` / `screenshot`，无需 `show` 或切换 Space。
- Windows 当前桌面被遮挡的窗口及 `[other-desktop]` 窗口均可直接 `snapshot` / `screenshot`，无需切换虚拟桌面。`[minimized]` 窗口报告 Win32 最小化边界，若只读返回空内容或占位结果，先 `show` 再读。
- 遇到 `show_failed`、`window_other_space` 或 `window_other_desktop`，但 `snapshot` 已有节点时，禁止连打 `show`，直接读树。
- `--query` 同时尝试中文和英文标识：例如「香港」以及 URL/Header 中的 `hongkong`、`account`，不能仅凭中文 `matched=0` 判断不存在。
- macOS 通过 `[other-space]` / `window_other_space` 标记其他 Space，判定基于前台窗口匹配整个活跃显示器矩形及目标正常坐标。Windows 通过 `[other-desktop]` / `window_other_desktop` 标记其他虚拟桌面。两平台均将当前 Space 或桌面上被遮挡的窗口视为 on-screen。
- macOS 后台优先：每次写前指定 `--window` 重新 `snapshot`。`auto` 单击优先 `@eN` 或坐标匹配的 AX 控件（含普通按钮）；无 AX 路径时，通过目标校验且允许事件输入的应用均可尝试一次 PID 单击。明确请求的双击、右键和无原生滚动条的滚动可走 PID。禁止用双击替代单击。`pid_event`、无状态 `AXPress` 仅表示派发，须回读结果；效果不明禁止重发。无后台路径时才临时激活（可能切 Space，尽力恢复焦点）；`key`、`type` 需要前台。`--mode background` 禁止激活；隐藏、最小化不自动恢复。
- Windows 跨桌面输入仍返回 `window_other_desktop`。仅 Windows 可以按需用 `show --window <WID> --no-restore-focus`，记录 `previousPid`，结束时 `restore-focus --pid <previousPid>`（MCP：`win_show`、`win_restore_focus`）。
