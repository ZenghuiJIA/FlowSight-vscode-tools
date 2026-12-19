# FlowSight

> **C/C++ 实时双向调用关系、隐式回调追踪、栈深体检 (WCS) 与移植边界透视 — VS Code 插件 + Rust 常驻引擎**

`FlowSight` 是一款面向 **嵌入式 MCU/RTOS 研发**、**Linux 内核与驱动模块开发** 以及 **通用 C/C++ 开源库阅读与移植** 的高性能 VS Code 插件。

它融合了 **Source Insight 经典的「光标跟随实时双向关系图（Relation Window）」** 与现代静态数据流分析能力：**无需执行编译（0 构建环境强依赖）**，即可在极低 CPU 占用下精确还原直接调用、结构体 `.ops` 函数指针表、多跳异步中断/Workqueue 回调、C++ 虚函数分发、最坏栈深水位（WCS）以及跨平台代码移植依赖闭包。

---

## 一、 核心特性总览

1. **⚡ Source Insight 级「光标即焦点」实时双向蝴蝶图（默认右侧分屏对照，支持拖入底部面板）**
   - 在 VS Code 原生编辑器中点击任意函数定义、调用行或结构体函数指针成员（120ms 防抖），右侧分屏 `< 5ms` 实时生成双向蝴蝶结构图：
     - **左侧上游 (`Called By / Triggered By / Ops Bound`)**：谁调用了它、挂载在哪个驱动操作表（如 `file_operations` / `platform_driver` / 自定义 `.ops`）、由哪个中断或异步队列触发；
     - **中心焦点 (`Focus Symbol`)**：函数签名、所属架构层、自身局部栈帧大小；
     - **右侧下游 (`Calls / Dispatches To`)**：按源码行号顺序排列的子调用、通过函数指针实际分发的目标实现、分支守卫条件（`if / switch-case`）。
   - 支持 **`🔒 锁定焦点 (Pin/Lock)`**（锁定时跨文件随意跳转阅读代码，关系图定格不跑丢）、**`◀ / ▶` 焦点浏览历史栈** 以及 **`[+N]` 按需逐级懒展开**（彻底告别全库蜘蛛网）。

2. **🔗 免编译高精度解析（告别正则模糊匹配乱连）**
   - **多领域免编译工程感知（Zero-Build Project Discovery）**：原生静态解析 `compile_commands.json`、Linux 内核 `Kbuild / Makefile + .config`、静态 `CMakeLists.txt`、GCC `Makefile`、Keil `.uvprojx/.uvproj`、IAR `.eww/.ewp`、EIDE `eide.yml`、`c_cpp_properties.json`；对于无任何工程文件的**纯裸源码目录**，通过 `#include` 路径后缀反向寻路自动推导精确 `-I` 目录集。
   - **四级作用域符号链接器**：严格隔离 `.c` 翻译单元内的 `static` 私有函数与变量，结合 `#include` 声明契约、模块目录亲和度与 `__weak` 强弱符号覆盖规则消歧；跨平台多候选实现自动折叠为 `[可切换实现组]`。
   - **双擎语义融合**：既可零配置独立高精度运行，也可一键在缓存目录合成虚拟 `compile_commands.json` 或直接零成本借用 VS Code 已激活的 `clangd / cpptools` LSP Call Hierarchy。

3. **🧩 嵌入式 + Linux 内核驱动 + 通用 C/C++ 隐式回调全连通**
   - **驱动操作表 / 虚表 (`OPS_TABLE`)**：支持 C99 指定初始化（如 Linux `file_operations`、`platform_driver`、`i2c_driver`、`usb_driver`）与运行时字段赋值（`dev->ops->read = ...`）及 C++ `virtual / override` 多态方法。
   - **多跳异步回调传播 (`ASYNC_CALLBACK`)**：4 级槽位不动点求解器，覆盖多层包装注册（`A -> B -> slot`）、配置结构体拷贝，以及 Linux 内核与 RTOS 异步原语（`request_irq`、`request_threaded_irq`、`INIT_WORK`、`INIT_DELAYED_WORK`、`timer_setup`、`tasklet_init`、`kthread_run`、`xTaskCreate`、`rt_thread_create` 等）。
   - **弱符号钩子 (`WEAK_OVERRIDE`)**：自动关联 `__weak` / `__attribute__((weak))` 默认实现与用户强符号重写。

4. **🧭 全景架构、最坏栈深 (WCS) 与代码移植工作台（一键升维）**
   - **四大全景视图切换**：① 业务生命周期故事导览（含跨上下文全局变量读写接力追踪）⇄ ② 无界自由调用画布（内嵌精简代码切片）⇄ ③ **领域自适应四层架构泳道**（自动适配 MCU / Linux Kernel / 通用库分层并支持拖拽微调）⇄ ④ 跨层时序生命线。
   - **真实 AST 堆栈体检 & `.su` 自动校准**：基于头文件 `struct / union / typedef / #define` 真实字节递归推导局部栈帧，支持裸机 MSP（解析 `.s/.ld/.sct/.icf`）、RTOS PSP 与 Linux 内核栈（`>= 1024B` 帧预警）水位评估、🔥 最坏栈深路径热力图、递归环检测及构建目录 `.su` 文件自动扫描校准。
   - **一键抠出移植包 & 编辑器原生联动**：在 VS Code 新编辑器 Tab 直接生成可编译的 `port_<feature>_adapter.c` 适配层骨架、物理导出含级联 `#include` 头文件的纯净移植目录、一键复制免 API Key 的 AI 深度分析 Prompt；完全使用 VS Code 原生编辑器阅读编辑代码（附带函数头 `CodeLens` 回调溯源与栈帧提示）。

5. **🪶 极低 CPU 与毫秒级增量响应**
   - 由 Rust 常驻守护进程 `flowsightd`（JSON-RPC 2.0 over `stdio`）驱动，`rayon` 限流并行 + `blake3` 文件哈希 + `bincode` 持久化增量缓存（存储于 VS Code `storageUri`，零仓库污染）。二次打开大工程 `< 50ms` 秒开，保存单个文件 `< 5ms` 增量局部更新，空闲时 CPU 占用为 `0%`。

---

## 二、 仓库目录结构蓝图

```text
FlowSight/
├── README.md                         # 项目总览与特性说明（本文档）
├── ARCHITECTURE.md                   # 核心技术架构、算法细节与 JSON-RPC 协议规范
├── IMPLEMENTATION_PLAN.md            # 分阶段开发任务拆解、红线约束与真实验收矩阵
├── AGENTS.md                         # AI Coding Agent 执行守则与上下文入口
├── Cargo.toml                        # Rust Workspace 根配置 (flowsight-core + flowsightd)
├── package.json                      # 根构建编排脚本 (Rust 编译 + Webview 构建 + VSIX 打包)
├── crates/
│   ├── flowsight-core/               # Rust 核心静态分析与增量缓存库（纯逻辑，高覆盖单测）
│   └── flowsightd/                   # Rust 常驻守护进程二进制 (JSON-RPC 2.0 over stdio)
├── extension/                        # VS Code 插件宿主 (TypeScript，管理守护进程/光标跟随/编辑器联动/LSP协同)
├── webview-ui/                       # React + TypeScript + Vite + @xyflow/react 双形态可视化前端
└── scripts/                          # 跨平台构建、集成基准测试与 .vsix 打包脚本
```

---

## 三、 文档阅读顺序（面向开发者与执行模型）

1. 先读 **[AGENTS.md](./AGENTS.md)**：了解工程铁律、禁止事项与开发工作流；
2. 细读 **[ARCHITECTURE.md](./ARCHITECTURE.md)**：掌握 Rust 核心数据结构、`flowsightd` JSON-RPC 接口契约、四级符号消歧算法、Linux/MCU 回调规则与前端双视图状态机；
3. 按 **[IMPLEMENTATION_PLAN.md](./IMPLEMENTATION_PLAN.md)** 的 `Phase 1 ➔ Phase 5` 顺序逐步实现并通过每一阶段的真实仓库基准验收。

---

## 四、 构建与发布（GitHub Actions）

三个工作流分工明确：

| 文件 | 触发 | 做什么 |
| --- | --- | --- |
| [`build.yml`](./.github/workflows/build.yml) | 被下面两个调用（`workflow_call`） | 测试 → 并行编译双引擎 → 组装通用 VSIX → 校验 → 上传 artifact |
| [`ci.yml`](./.github/workflows/ci.yml) | push 任意分支、PR、手动 | 只跑 `build.yml`：编译打包 + 测试，**不发 Release、不上架** |
| [`release.yml`](./.github/workflows/release.yml) | push tag `v*`、手动指定 tag | `build.yml` → 版本一致性硬校验 → GitHub Release → `vsce publish` 上架 Marketplace |

**并行编译、单个通用产物**：CI 在 Linux (`x64`/`arm64`)、Windows (`x64`) 与 macOS (`arm64`/`x64`) runner 上并行编译五套原生 `flowsightd`，随后组装进 **同一个通用 VSIX**。该 VSIX 不声明 `TargetPlatform`，Windows、macOS 与 Linux 都能直接安装；运行时由扩展按 `process.platform` / `process.arch` 从 `extension/bin/<platform>-<arch>/` 自动选择对应引擎（或通过 `flowsight.daemonPath` 指定自定义构建，见 `extension/src/daemonClient.ts`）。

| 产物 | 说明 |
| --- | --- |
| `flowsight-<version>.vsix` | 内含 `win32-x64`、`linux-x64`、`linux-arm64`、`darwin-arm64`、`darwin-x64` 五平台原生引擎 |
| `flowsight-<version>.vsix.sha256` | 安装包 SHA-256 校验值 |

### 发一个新版本（四步）

```bash
# 1. 改版本号（唯一版本源）
npm --prefix extension version patch --no-git-tag-version   # 或手动编辑 extension/package.json

# 2. 提交
git add extension/package.json && git commit -m "chore(release): 0.1.2"

# 3. 打 tag（tag 必须严格等于 v<package.json version>，否则流水线在 verify-version 直接失败）
git tag -a v0.1.2 -m "FlowSight 0.1.2"

# 4. 推送：先推分支（走 CI 验证），再推 tag（走发布）
git push origin main && git push origin v0.1.2
```

`release.yml` 随后自动完成：校验 tag == `extension/package.json` 版本 → 上传 `flowsight-0.1.2.vsix` + sha256 到 Release → `vsce publish --skip-duplicate` 上架 Marketplace → 轮询 `vsce show` 确认版本已生效。

### 上架所需的 secret

仓库 Settings → Secrets and variables → Actions 添加 **`VSCE_PAT`**：

- 在 <https://dev.azure.com> 生成 PAT，Scope 勾选 **Marketplace → Manage**（Organization 选 *All accessible organizations*）；
- 该账号需对 Marketplace publisher **`FlowSight`** 有管理权限（扩展唯一标识为 `FlowSight.flowsight`）。

未配置该 secret 时，`marketplace` job 会在发布前用明确报错中断，不会留下半发布状态。Release 已成功但 Marketplace 失败时，直接手动触发 `Release` 工作流并填入同一个 tag 即可重跑（`--skip-duplicate` 保证幂等）。

### 预发布版本

版本号带后缀即自动按预发布处理，例如 `0.2.0-beta.1` → tag `v0.2.0-beta.1`：GitHub Release 标记为 pre-release，Marketplace 用 `--pre-release` 发布（稳定版用户不会自动升级）。

打包后内置校验器（`scripts/build-vsix.mjs` / `scripts/verify-vsix.py`）会校验：各平台引擎都在包内且非空、POSIX 二进制具备 `+x` 权限、没有混入未声明平台目录、`vsixmanifest` 的 `TargetPlatform` 符合模式要求，任一不满足即中断流水线。

本地跨平台出包（原生 Node 脚本，支持 Windows PowerShell / CMD、macOS 与 Linux，默认产出当前主机架构包以便快速自测）：

```bash
npm run package                                        # 自动按当前主机推导平台并校验 VSIX
node scripts/build-vsix.mjs --target darwin-arm64      # 指定目标平台交叉编译打包
node scripts/build-vsix.mjs --universal                # 从已预置的多平台 extension/bin/* 组装通用包
```

> 若要新增平台（如 `win32-arm64`），在 `build.yml` 的 `build-daemon.matrix.include` 与 `package` 组装步骤补充对应目标（`scripts/build-vsix.mjs` 与 `scripts/verify-vsix.py` 已内置 `win32-arm64` 支持）。
