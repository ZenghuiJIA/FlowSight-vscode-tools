# FlowSight — C/C++ 实时调用关系与栈深透视

![FlowSight](banner.jpg)

Source Insight 风格的**光标跟随实时双向调用关系图**，叠加免编译的**隐式回调追踪**、**最坏栈深 (WCS) 体检**与**移植边界提取**，专为嵌入式 MCU / RTOS、Linux 内核与驱动、以及通用 C/C++ 代码库阅读而设计。

## 核心能力

- **实时双向蝴蝶图**：光标停在函数定义、调用行或函数指针成员上，右侧分屏（或底部面板）即时给出上游 `Called By / Ops Bound` 与下游 `Calls / Dispatches To`。
- **免编译解析**：原生识别 `compile_commands.json`、Linux `Kbuild/Makefile + .config`、CMake、Keil `.uvprojx`、IAR `.ewp`、EIDE `eide.yml`、`c_cpp_properties.json`；纯裸源码目录也能通过 `#include` 后缀反查推导 `-I` 集。
- **隐式回调全连通**：`file_operations` 等驱动操作表 / C++ 虚表、`request_irq` / `INIT_WORK` / `timer_setup` / `xTaskCreate` 等多跳异步注册、`__weak` 强符号覆盖。
- **架构与移植工作台**：四层架构泳道、跨层时序生命线、WCS 水位热力图、递归环检测、一键导出可编译的 `port_<feature>_adapter.c` 适配层与级联头文件闭包。

## 运行依赖

本扩展内置 Rust 常驻引擎 `flowsightd`（JSON-RPC 2.0 over stdio）。正式发布包是**一个通用 VSIX**，同时携带主流桌面系统原生引擎，运行时按当前系统与架构自动选择：

| 系统与架构 | 内置引擎（包内路径） |
| --- | --- |
| Windows x64 | `extension/bin/win32-x64/flowsightd.exe` |
| macOS Apple Silicon (arm64) | `extension/bin/darwin-arm64/flowsightd` |
| macOS Intel (x64) | `extension/bin/darwin-x64/flowsightd` |
| Linux x64 | `extension/bin/linux-x64/flowsightd` |
| Linux arm64 | `extension/bin/linux-arm64/flowsightd` |

同一个 `.vsix` 在 Windows、macOS 与 Linux 上都能直接安装，无需按平台挑选，也无需额外安装 Rust 工具链（其他架构可通过 `flowsight.daemonPath` 指定自定义编译的 `flowsightd`）。

## 快速开始

1. 用 VS Code 打开任意 C/C++ 工程（支持文件夹根目录、Keil / CMake / Linux 内核源码树）。
2. 扩展会自动发现工程并后台增量建索引（二次打开走 blake3 + bincode 缓存，秒开）。
3. 在任意函数上按 `Alt+R` 打开实时关系图，`Alt+L` 锁定焦点后即可自由跳转阅读。
4. 命令面板 `FlowSight:` 前缀可访问索引重建、符号追踪、虚拟 `compile_commands.json` 合成、移植包导出等能力。

## 命令与快捷键

| 命令 | Windows / Linux | macOS | 说明 |
| --- | --- | --- | --- |
| `FlowSight: Toggle Live Relation Graph` | `Alt+R` | `Cmd+Alt+R` | 切换实时关系图（侧边分屏/底部面板） |
| `FlowSight: View Call Relation at Cursor` | `Alt+Shift+R` | `Cmd+Shift+R` | 在当前光标符号处强制定位实时关系图 |
| `FlowSight: Lock / Unlock Relation Focus` | `Alt+L` | `Cmd+Alt+L` | 锁定/解锁焦点 |
| `FlowSight: Search Symbol & Trace Call Chain` | `Alt+Shift+F` | `Cmd+Alt+F` | 全局搜索 C/C++ 函数与调用链 |
| `FlowSight: Open Architecture & Porting Studio` | `Alt+Shift+S` | `Cmd+Alt+S` | 打开架构与移植工作台 |
| `FlowSight: Reindex Workspace` | — | — | 全量重建索引 |
| `FlowSight: Export Porting Package` | — | — | 导出移植包 |

## 配置项

- `flowsight.enableCodeLens`：函数上方显示调用次数、回调溯源与栈帧大小。
- `flowsight.enableLspEnrichment`：合并已激活 clangd / cpptools 的 Call Hierarchy 结果。
- `flowsight.followCursorDebounceMs`：光标跟随防抖（默认 120ms）。
- `flowsight.defaultDockMode`：关系图默认停靠位置（`beside` / `bottom`）。

## 许可

MIT，详见仓库根目录 [LICENSE](https://github.com/ZenghuiJIA/FlowSight-vscode-tools/blob/main/LICENSE)。
