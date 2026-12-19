import * as fs from "node:fs";
import * as path from "node:path";
import * as vscode from "vscode";
import { DaemonClient } from "./daemonClient";
import { EditorSyncManager } from "./editorDecorations";
import { EntryTreeProvider, TreeNode } from "./entryTreeView";
import { RelationViewController, extractCursorTarget, isCppDocument } from "./cursorFollower";
import {
  CursorResolveResponse,
  FeatureEntryDto,
  IndexReadyPayload,
  SymbolNodeDto,
  WorkspaceInitSummary,
} from "./types";

let activeDaemonRef: DaemonClient | null = null;

const CPP_DOC_SELECTOR: vscode.DocumentSelector = [
  { language: "c" },
  { language: "cpp" },
  { language: "cuda-cpp" },
  { language: "objective-c" },
  { language: "objective-cpp" },
  {
    scheme: "file",
    pattern: "**/*.{c,C,cc,cpp,cxx,c++,cu,cuh,m,mm,h,H,hh,hpp,hxx,inl,ipp,tpp,inc,ixx}",
  },
];

function isActionableDaemonError(reason: string): boolean {
  return (
    reason.includes("daemon binary") ||
    reason.includes("not found") ||
    reason.includes("flowsight.daemonPath") ||
    reason.includes("EACCES") ||
    reason.includes("Permission denied") ||
    reason.includes("SIGKILL") ||
    reason.includes("Gatekeeper") ||
    reason.includes("ENOENT") ||
    reason.includes("EISDIR") ||
    reason.includes("repeatedly exited")
  );
}

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  const daemon = new DaemonClient(context.extensionPath);
  activeDaemonRef = daemon;
  const editorSync = new EditorSyncManager(daemon);
  const entryTree = new EntryTreeProvider();
  const relationController = new RelationViewController(context, daemon, editorSync);

  const statusBar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 95);
  statusBar.command = "flowsight.toggleLiveRelation";
  statusBar.text = "$(type-hierarchy-sub) FlowSight";
  statusBar.tooltip = "FlowSight: Toggle Live Call & Callback Relation Graph (Alt+R / Cmd+Alt+R)";
  statusBar.show();

  context.subscriptions.push(
    daemon,
    editorSync,
    entryTree,
    relationController,
    statusBar,
    vscode.window.registerTreeDataProvider("flowsight.entriesView", entryTree),
    vscode.window.registerWebviewViewProvider("flowsight.bottomRelationView", relationController, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.window.registerWebviewPanelSerializer("flowsight.liveRelation", relationController),
    vscode.languages.registerCodeLensProvider(CPP_DOC_SELECTOR, editorSync),
    vscode.languages.registerHoverProvider(CPP_DOC_SELECTOR, editorSync)
  );

  let latestReady: IndexReadyPayload | null = null;
  let indexedPrimaryFolder: vscode.WorkspaceFolder | undefined;
  let ignoreCdbWatchUntil = 0;
  let lastSyncedCdbSignature = "";
  let lastNotifiedOfflineReason = "";

  const promptDaemonDiagnosticsIfNeeded = (reason: string) => {
    if (!reason || reason === lastNotifiedOfflineReason || !isActionableDaemonError(reason)) {
      return;
    }
    lastNotifiedOfflineReason = reason;
    const msg =
      reason.includes("SIGKILL") || reason.includes("EACCES") || reason.includes("flowsight.daemonPath")
        ? `FlowSight 索引引擎启动失败: ${reason}`
        : `FlowSight 未找到或无法启动当前平台 (${process.platform}-${process.arch}) 的 Rust 索引引擎。`;
    void vscode.window
      .showWarningMessage(msg, "配置 flowsight.daemonPath", "查看日志")
      .then((btn) => {
        if (btn === "配置 flowsight.daemonPath") {
          void vscode.commands.executeCommand("workbench.action.openSettings", "flowsight.daemonPath");
        } else if (btn === "查看日志") {
          daemon.showOutput();
        }
      });
  };

  daemon.onProgress((prog) => {
    statusBar.text = `$(sync~spin) FlowSight ${prog.percent}%`;
    statusBar.tooltip = `${prog.stage} ${prog.detail}`;
    relationController.setProgress(prog);
  });

  daemon.onOffline((reason) => {
    statusBar.text = "$(warning) FlowSight Offline";
    statusBar.tooltip = reason;
    entryTree.setError(reason);
    relationController.setError(reason);
    promptDaemonDiagnosticsIfNeeded(reason);
  });

  const getActiveWorkspaceFolder = (): vscode.WorkspaceFolder | undefined => {
    const activeUri = vscode.window.activeTextEditor?.document.uri;
    if (activeUri) {
      const matched = vscode.workspace.getWorkspaceFolder(activeUri);
      if (matched) return matched;
    }
    return vscode.workspace.workspaceFolders?.[0];
  };

  const getPrimaryFolder = (): vscode.WorkspaceFolder | undefined => {
    return indexedPrimaryFolder ?? getActiveWorkspaceFolder() ?? vscode.workspace.workspaceFolders?.[0];
  };

  const resolveCdbOutputDir = (): {
    outDir?: string;
    loc: string;
    folder?: vscode.WorkspaceFolder;
  } => {
    const folder = getPrimaryFolder();
    const loc = vscode.workspace
      .getConfiguration("flowsight", folder?.uri)
      .get<string>("clangd.outputLocation", "storage");
    if (folder) {
      if (loc === "vscode") {
        return { outDir: path.join(folder.uri.fsPath, ".vscode", "flowsight"), loc, folder };
      }
      if (loc === "root") {
        return { outDir: folder.uri.fsPath, loc, folder };
      }
    }
    return { outDir: undefined, loc, folder };
  };

  const applyClangdConfigAndRestart = async (
    cdbDir: string,
    queryDriver?: string | null,
    scopeFolder?: vscode.WorkspaceFolder
  ): Promise<{ updated: boolean; clangdInstalled: boolean }> => {
    const sig = `${scopeFolder?.uri.fsPath ?? ""}::${cdbDir}::${queryDriver ?? ""}`;
    const folders = vscode.workspace.workspaceFolders ?? [];
    const isMultiRoot = folders.length > 1 && Boolean(scopeFolder);
    const cfg = vscode.workspace.getConfiguration("clangd", isMultiRoot ? scopeFolder?.uri : undefined);
    const hasWorkspace = folders.length > 0;
    const inspected = cfg.inspect<string[]>("arguments");
    const useFolderTarget = isMultiRoot && inspected?.workspaceFolderValue !== undefined;
    const baseArgs = useFolderTarget
      ? [...(inspected?.workspaceFolderValue ?? [])]
      : hasWorkspace
        ? [...(inspected?.workspaceValue ?? [])]
        : [...(inspected?.globalValue ?? [])];
    const filtered = baseArgs.filter(
      (a) =>
        !a.startsWith("--compile-commands-dir=") &&
        (!queryDriver || !a.startsWith("--query-driver="))
    );
    filtered.push(`--compile-commands-dir=${cdbDir}`);
    if (queryDriver) {
      filtered.push(`--query-driver=${queryDriver}`);
    }
    const target = useFolderTarget
      ? vscode.ConfigurationTarget.WorkspaceFolder
      : hasWorkspace
        ? vscode.ConfigurationTarget.Workspace
        : vscode.ConfigurationTarget.Global;
    const changed = JSON.stringify(baseArgs) !== JSON.stringify(filtered);
    if (changed) {
      try {
        await cfg.update("arguments", filtered, target);
      } catch {
        await vscode.workspace
          .getConfiguration("clangd")
          .update(
            "arguments",
            filtered,
            hasWorkspace ? vscode.ConfigurationTarget.Workspace : vscode.ConfigurationTarget.Global
          );
      }
    }
    const clangdExt = vscode.extensions.getExtension("llvm-vs-code-extensions.vscode-clangd");
    const clangdInstalled = Boolean(clangdExt);
    if (clangdInstalled && (changed || sig !== lastSyncedCdbSignature)) {
      lastSyncedCdbSignature = sig;
      try {
        await vscode.commands.executeCommand("clangd.restart");
      } catch {
        // clangd may not be activated yet
      }
    }
    return { updated: changed, clangdInstalled };
  };

  const syncCdb = async (interactive: boolean) => {
    try {
      let { outDir, loc, folder } = resolveCdbOutputDir();
      if (loc === "root" && outDir) {
        const rootCdb = path.join(outDir, "compile_commands.json");
        if (fs.existsSync(rootCdb)) {
          if (!interactive) {
            outDir = undefined;
          } else {
            const choice = await vscode.window.showWarningMessage(
              "工作区根目录已存在 compile_commands.json，是否改为生成到隔离存储目录以避免覆盖原构建产物？",
              "写入隔离目录 (推荐)",
              "仍覆盖根目录"
            );
            if (!choice) return;
            if (choice.startsWith("写入隔离")) {
              outDir = undefined;
            }
          }
        }
      }

      ignoreCdbWatchUntil = Date.now() + 3500;
      const res = await daemon.request<{
        compileCommandsPath: string;
        compileCommandsDir: string;
        entryCount: number;
        compilerDriver: string;
        queryDriver?: string | null;
      }>("workspace/synthesizeCompileCommands", { outputDir: outDir ?? "" }, 20000);
      ignoreCdbWatchUntil = Date.now() + 3000;

      if (interactive) {
        const driverNote = res.queryDriver
          ? ` · query-driver 已探测`
          : ` · 未检测到本地交叉编译器(使用 clang 回退)`;
        const action = await vscode.window.showInformationMessage(
          `FlowSight: 已生成 compile_commands.json (${res.entryCount} 个翻译单元 · ${res.compilerDriver}${driverNote})`,
          "配置 clangd 并重启",
          "打开 CDB 文件",
          "查看日志"
        );
        if (action === "配置 clangd 并重启") {
          const { clangdInstalled } = await applyClangdConfigAndRestart(
            res.compileCommandsDir,
            res.queryDriver,
            folder
          );
          if (clangdInstalled) {
            vscode.window.showInformationMessage("FlowSight: 已更新 clangd 参数并触发重启。");
          } else {
            const installChoice = await vscode.window.showWarningMessage(
              "已写入 clangd.arguments 配置，但当前未检测到 vscode-clangd 扩展，请先安装 clangd 插件以启用语义跳转。",
              "打开扩展市场"
            );
            if (installChoice === "打开扩展市场") {
              await vscode.commands.executeCommand(
                "workbench.extensions.search",
                "llvm-vs-code-extensions.vscode-clangd"
              );
            }
          }
        } else if (action === "打开 CDB 文件") {
          const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(res.compileCommandsPath));
          await vscode.window.showTextDocument(doc, { preview: false });
        } else if (action === "查看日志") {
          daemon.showOutput();
        }
      } else {
        await applyClangdConfigAndRestart(res.compileCommandsDir, res.queryDriver, folder);
      }
    } catch (err) {
      daemon.log(`syncCdb failed: ${String(err)}`);
      if (interactive) {
        vscode.window.showErrorMessage(`生成失败: ${String(err)}`);
      }
    }
  };

  daemon.onReady(async (ready) => {
    latestReady = ready;
    lastNotifiedOfflineReason = "";
    statusBar.text = `$(type-hierarchy-sub) FlowSight (${ready.totalSymbols})`;
    statusBar.tooltip = `FlowSight [${ready.domainProfile} · ${ready.sourceKind}] ${ready.totalSymbols} symbols, ${ready.totalEdges} edges (${ready.elapsedMs}ms)`;

    try {
      const res = await daemon.request<{ entries: FeatureEntryDto[] }>("entries/list", {}, 3000);
      entryTree.updateData(ready, res?.entries ?? []);
    } catch {
      entryTree.updateData(ready, []);
    }
    editorSync.refreshCodeLenses();
    relationController.setReadyInfo(ready);

    if (vscode.workspace.getConfiguration("flowsight").get<boolean>("clangd.autoSync", false)) {
      void syncCdb(false);
    }
  });

  const initWorkspace = async (preferredTarget?: string, preferredFolder?: vscode.WorkspaceFolder) => {
    const folders = vscode.workspace.workspaceFolders;
    if (!folders || folders.length === 0) {
      indexedPrimaryFolder = undefined;
      latestReady = null;
      statusBar.text = "$(type-hierarchy-sub) FlowSight (No Folder)";
      statusBar.tooltip = "FlowSight: 请打开 C/C++ 工作区文件夹以启用跨文件调用关系与隐式回调分析";
      entryTree.setStandaloneMode();
      relationController.resetWorkspaceState();
      return;
    }

    daemon.resetRestartBudget();
    relationController.setError(null);
    const primary = preferredFolder ?? getActiveWorkspaceFolder() ?? folders[0];
    indexedPrimaryFolder = primary;
    const extraRoots = folders
      .filter((f) => f.uri.fsPath !== primary.uri.fsPath)
      .map((f) => f.uri.fsPath);
    const archOverride = vscode.workspace
      .getConfiguration("flowsight", primary.uri)
      .get<number>("targetArchBits", 0);
    try {
      await daemon.request<{ summary: WorkspaceInitSummary }>(
        "workspace/initialize",
        {
          workspaceRoot: primary.uri.fsPath,
          extraRoots,
          storageDir: context.storageUri?.fsPath ?? "",
          preferredTarget,
          archBitsOverride: archOverride > 0 ? archOverride : undefined,
        },
        45000
      );
    } catch (err) {
      const errStr = String(err);
      statusBar.text = "$(warning) FlowSight Offline";
      statusBar.tooltip = errStr;
      entryTree.setError(errStr);
      relationController.setError(errStr);
      promptDaemonDiagnosticsIfNeeded(errStr);
    }
  };

  daemon.onDidRestart(() => {
    void initWorkspace(latestReady?.activeTarget, indexedPrimaryFolder);
  });

  // FileSystemWatcher for created/deleted C/C++ files & build config changes
  const codeWatcher = vscode.workspace.createFileSystemWatcher(
    "**/*.{c,C,cc,cpp,cxx,c++,cu,cuh,m,mm,h,H,hh,hpp,hxx,inl,ipp,tpp,inc,ixx}"
  );
  const cfgWatcher = vscode.workspace.createFileSystemWatcher(
    "**/{CMakeLists.txt,compile_commands.json,Kbuild,Makefile,.config,*.uvprojx,*.uvproj,*.ewp,*.eww,eide.yml,c_cpp_properties.json,*.pro}"
  );
  let cfgDebounce: NodeJS.Timeout | null = null;
  const triggerConfigReindex = (uri?: vscode.Uri) => {
    if (uri && path.basename(uri.fsPath).toLowerCase() === "compile_commands.json") {
      if (Date.now() < ignoreCdbWatchUntil) {
        return;
      }
    }
    if (cfgDebounce) clearTimeout(cfgDebounce);
    cfgDebounce = setTimeout(() => {
      daemon.log("Project configuration changed, triggering workspace reindex...");
      void initWorkspace(latestReady?.activeTarget, indexedPrimaryFolder);
    }, 1200);
  };
  context.subscriptions.push(
    codeWatcher,
    cfgWatcher,
    codeWatcher.onDidCreate(async (uri) => {
      if (daemon.isOffline()) return;
      try {
        await daemon.request("workspace/didCreateFile", { filePath: uri.fsPath }, 5000);
        editorSync.refreshCodeLenses();
      } catch {
        // ignore
      }
    }),
    codeWatcher.onDidDelete(async (uri) => {
      if (daemon.isOffline()) return;
      try {
        await daemon.request("workspace/didDeleteFile", { filePath: uri.fsPath }, 5000);
        editorSync.refreshCodeLenses();
      } catch {
        // ignore
      }
    }),
    cfgWatcher.onDidChange((uri) => triggerConfigReindex(uri)),
    cfgWatcher.onDidCreate((uri) => triggerConfigReindex(uri)),
    vscode.workspace.onDidChangeWorkspaceFolders(() => {
      if (!vscode.workspace.workspaceFolders || vscode.workspace.workspaceFolders.length === 0) {
        indexedPrimaryFolder = undefined;
        latestReady = null;
        statusBar.text = "$(type-hierarchy-sub) FlowSight (No Folder)";
        statusBar.tooltip = "FlowSight: 请打开 C/C++ 工作区文件夹以启用跨文件调用关系分析";
        entryTree.setStandaloneMode();
        relationController.resetWorkspaceState();
        return;
      }
      void initWorkspace();
    }),
    vscode.workspace.onDidChangeConfiguration((ev) => {
      if (!ev.affectsConfiguration("flowsight")) {
        return;
      }
      editorSync.refreshCodeLenses();
      if (ev.affectsConfiguration("flowsight.daemonPath")) {
        lastNotifiedOfflineReason = "";
        try {
          daemon.forceRestart();
        } catch {
          // handled via daemon.onOffline
        }
        return;
      }
      if (ev.affectsConfiguration("flowsight.targetArchBits")) {
        void initWorkspace(latestReady?.activeTarget, indexedPrimaryFolder);
        return;
      }
      const reloadBudget = ev.affectsConfiguration("flowsight.stackBudgetBytes");
      const reloadNoise =
        ev.affectsConfiguration("flowsight.noiseFilterPatterns") ||
        ev.affectsConfiguration("flowsight.hideNoiseByDefault");
      relationController.refreshConfig({ reloadBudget, reloadNoise });
      if (
        ev.affectsConfiguration("flowsight.clangd.autoSync") &&
        vscode.workspace.getConfiguration("flowsight").get<boolean>("clangd.autoSync", false)
      ) {
        void syncCdb(false);
      }
    })
  );

  // Per-file debounced unsaved buffer sync (600ms) + immediate save sync (cancels pending debounce)
  const editTimers = new Map<string, NodeJS.Timeout>();
  context.subscriptions.push(
    new vscode.Disposable(() => {
      for (const t of editTimers.values()) clearTimeout(t);
      editTimers.clear();
      if (cfgDebounce) clearTimeout(cfgDebounce);
    }),
    vscode.workspace.onDidChangeTextDocument((ev) => {
      if (!isCppDocument(ev.document) || daemon.isOffline()) return;
      if (ev.contentChanges.length === 0) return;
      const doc = ev.document;
      const key = doc.uri.fsPath;
      const prev = editTimers.get(key);
      if (prev) clearTimeout(prev);
      editTimers.set(
        key,
        setTimeout(async () => {
          editTimers.delete(key);
          if (daemon.isOffline()) return;
          try {
            await daemon.request(
              "workspace/didChangeFile",
              { filePath: key, content: doc.getText() },
              3000
            );
            editorSync.refreshCodeLenses();
          } catch {
            // ignore
          }
        }, 600)
      );
    }),
    vscode.workspace.onDidSaveTextDocument(async (doc) => {
      if (!isCppDocument(doc) || daemon.isOffline()) return;
      const key = doc.uri.fsPath;
      const pending = editTimers.get(key);
      if (pending) {
        clearTimeout(pending);
        editTimers.delete(key);
      }
      try {
        await daemon.request("workspace/didChangeFile", { filePath: key }, 3000);
        editorSync.refreshCodeLenses();
        if (latestReady) {
          const res = await daemon.request<{ entries: FeatureEntryDto[] }>("entries/list", {}, 3000);
          entryTree.updateData(latestReady, res?.entries ?? []);
          relationController.setReadyInfo(latestReady);
        }
      } catch {
        // ignore
      }
    })
  );

  const resolveEntryAbsolutePath = (relOrAbsFile: string): string => {
    if (!relOrAbsFile) return "";
    if (path.isAbsolute(relOrAbsFile)) {
      return relOrAbsFile;
    }
    const folders = vscode.workspace.workspaceFolders ?? [];
    const primary = getPrimaryFolder();
    const orderedFolders = primary
      ? [primary, ...folders.filter((f) => f.uri.fsPath !== primary.uri.fsPath)]
      : folders;
    const matched = orderedFolders
      .map((f) => path.join(f.uri.fsPath, relOrAbsFile))
      .find((cand) => fs.existsSync(cand));
    if (matched) {
      return matched;
    }
    return orderedFolders[0] ? path.join(orderedFolders[0].uri.fsPath, relOrAbsFile) : "";
  };

  const jumpToEntryNodeSource = async (node?: TreeNode, preserveFocus = false) => {
    if (!node || node.kind !== "entry") return;
    const targetPath = resolveEntryAbsolutePath(node.entry.file);
    if (!targetPath) return;
    relationController.suppressCursorFollow(900);
    await editorSync.jumpAndFlash(
      targetPath,
      node.entry.lineStart || 1,
      undefined,
      preserveFocus,
      node.entry.name
    );
    relationController.suppressCursorFollow(900);
  };

  // Register Commands
  context.subscriptions.push(
    vscode.commands.registerCommand("flowsight.showRelationAtCursor", () =>
      relationController.showRelationAtCursor()
    ),
    vscode.commands.registerCommand("flowsight.toggleLiveRelation", () =>
      relationController.toggleLiveRelation()
    ),
    vscode.commands.registerCommand("flowsight.dockBottom", () =>
      relationController.dockBottom()
    ),
    vscode.commands.registerCommand("flowsight.openStudio", () =>
      relationController.openStudioFromCurrent()
    ),
    vscode.commands.registerCommand("flowsight.toggleLock", () =>
      relationController.toggleLock()
    ),
    vscode.commands.registerCommand(
      "flowsight.openSymbolInGraph",
      async (symbolId: string, openStudio = false) => {
        if (symbolId) {
          await relationController.openSymbol(symbolId, openStudio, true);
        }
      }
    ),
    vscode.commands.registerCommand("flowsight.searchSymbol", async () => {
      const qp = vscode.window.createQuickPick<
        vscode.QuickPickItem & { symbol?: SymbolNodeDto }
      >();
      qp.placeholder = "输入 C/C++ 函数名、Class::method 或文件路径搜索调用链...";
      qp.matchOnDescription = true;
      qp.matchOnDetail = true;

      let reqSeq = 0;
      let debounce: NodeJS.Timeout | null = null;
      const fetchItems = async (q: string) => {
        const mySeq = ++reqSeq;
        qp.busy = true;
        try {
          const res = await daemon.request<{ symbols: SymbolNodeDto[] }>(
            "workspace/searchSymbols",
            { query: q, limit: 40 },
            2000
          );
          if (mySeq !== reqSeq) return;
          qp.items = (res?.symbols ?? []).map((s) => ({
            label: `$(symbol-function) ${s.qualifiedName || s.name}()`,
            description: `${s.file}:${s.lineStart} · ~${s.stackBytes}B`,
            detail: s.brief,
            symbol: s,
          }));
        } catch {
          if (mySeq === reqSeq) qp.items = [];
        } finally {
          if (mySeq === reqSeq) qp.busy = false;
        }
      };

      void fetchItems("");
      qp.onDidChangeValue((val) => {
        if (debounce) clearTimeout(debounce);
        debounce = setTimeout(() => void fetchItems(val), 100);
      });
      qp.onDidAccept(async () => {
        const picked = qp.selectedItems[0]?.symbol;
        qp.hide();
        if (picked) {
          relationController.suppressCursorFollow(900);
          await editorSync.jumpAndFlash(
            picked.absPath,
            picked.lineStart,
            undefined,
            false,
            picked.name
          );
          relationController.suppressCursorFollow(900);
          await relationController.openSymbol(picked.id, false, true);
        }
      });
      qp.onDidHide(() => {
        if (debounce) clearTimeout(debounce);
        qp.dispose();
      });
      qp.show();
    }),
    vscode.commands.registerCommand("flowsight.switchTarget", async () => {
      const targets = latestReady?.availableTargets ?? [];
      if (targets.length === 0) {
        vscode.window.showInformationMessage("FlowSight: 当前工程仅有一个默认构建目标。");
        return;
      }
      const picked = await vscode.window.showQuickPick(targets, {
        placeHolder: `当前 Target: ${latestReady?.activeTarget}`,
      });
      if (picked && picked !== latestReady?.activeTarget) {
        try {
          await daemon.request("workspace/switchTarget", { targetName: picked }, 30000);
        } catch (err) {
          vscode.window.showErrorMessage(`FlowSight: 切换构建目标失败: ${String(err)}`);
        }
      }
    }),
    vscode.commands.registerCommand("flowsight.synthesizeCdb", async () => {
      await syncCdb(true);
    }),
    vscode.commands.registerCommand("flowsight.reindex", () => {
      lastNotifiedOfflineReason = "";
      return initWorkspace();
    }),
    vscode.commands.registerCommand("flowsight.exportPortingBundle", () =>
      relationController.exportCurrentPortingBundle()
    ),
    vscode.commands.registerCommand("flowsight.cycleEntrySort", () => {
      const mode = entryTree.cycleSortMode();
      vscode.window.setStatusBarMessage(`FlowSight 入口排序已切换: ${mode}`, 2000);
    }),
    vscode.commands.registerCommand("flowsight.selectEntry", async (node?: TreeNode) => {
      if (node && node.kind === "entry") {
        await jumpToEntryNodeSource(node, false);
        await relationController.openSymbol(node.entry.entryNodeId, false, true);
      }
    }),
    vscode.commands.registerCommand("flowsight.openEntryInButterfly", async (node?: TreeNode) => {
      if (node && node.kind === "entry") {
        await relationController.openSymbol(node.entry.entryNodeId, false, true);
      }
    }),
    vscode.commands.registerCommand("flowsight.openEntryInStudio", async (node?: TreeNode) => {
      if (node && node.kind === "entry") {
        await relationController.openSymbol(node.entry.entryNodeId, true, true);
      }
    }),
    vscode.commands.registerCommand("flowsight.setPathStart", async (node?: TreeNode) => {
      if (node && node.kind === "entry") {
        relationController.openPathFinderWithSymbol("start", {
          id: node.entry.entryNodeId,
          name: node.entry.name,
        });
        return;
      }
      const ed = vscode.window.activeTextEditor;
      if (ed && isCppDocument(ed.document)) {
        try {
          const { pos, wordAtCursor } = extractCursorTarget(ed);
          const res = await daemon.request<CursorResolveResponse>(
            "graph/resolveAtCursor",
            {
              filePath: ed.document.uri.fsPath,
              line1Based: pos.line + 1,
              column0Based: pos.character,
              wordAtCursor,
            },
            5000
          );
          if (res?.focusSymbol) {
            relationController.openPathFinderWithSymbol("start", {
              id: res.focusSymbol.id,
              name: res.focusSymbol.qualifiedName || res.focusSymbol.name,
            });
          }
        } catch {
          // ignore
        }
      }
    }),
    vscode.commands.registerCommand("flowsight.setPathEnd", async (node?: TreeNode) => {
      if (node && node.kind === "entry") {
        relationController.openPathFinderWithSymbol("end", {
          id: node.entry.entryNodeId,
          name: node.entry.name,
        });
        return;
      }
      const ed = vscode.window.activeTextEditor;
      if (ed && isCppDocument(ed.document)) {
        try {
          const { pos, wordAtCursor } = extractCursorTarget(ed);
          const res = await daemon.request<CursorResolveResponse>(
            "graph/resolveAtCursor",
            {
              filePath: ed.document.uri.fsPath,
              line1Based: pos.line + 1,
              column0Based: pos.character,
              wordAtCursor,
            },
            5000
          );
          if (res?.focusSymbol) {
            relationController.openPathFinderWithSymbol("end", {
              id: res.focusSymbol.id,
              name: res.focusSymbol.qualifiedName || res.focusSymbol.name,
            });
          }
        } catch {
          // ignore
        }
      }
    }),
    vscode.commands.registerCommand("flowsight.restartDaemon", () => {
      lastNotifiedOfflineReason = "";
      try {
        daemon.forceRestart();
        vscode.window.setStatusBarMessage("FlowSight: 正在重启 Rust 索引引擎...", 2500);
      } catch (err) {
        vscode.window.showErrorMessage(`重启引擎失败: ${String(err)}`);
      }
    }),
    vscode.commands.registerCommand("flowsight.showOutput", () => {
      daemon.showOutput();
    }),
    vscode.commands.registerCommand("flowsight.filterEntries", async () => {
      const val = await vscode.window.showInputBox({
        prompt: "按函数名或文件路径筛选特征入口（留空清空筛选）",
        value: entryTree.getFilter(),
        placeHolder: "例如: IRQ / drv_ / main / net/",
      });
      if (val !== undefined) {
        entryTree.setFilter(val);
      }
    }),
    vscode.commands.registerCommand("flowsight.jumpEntrySource", async (node?: TreeNode) => {
      await jumpToEntryNodeSource(node, false);
    })
  );

  // Start background incremental indexing immediately
  void initWorkspace();
}

export async function deactivate(): Promise<void> {
  if (activeDaemonRef) {
    const ref = activeDaemonRef;
    activeDaemonRef = null;
    await ref.shutdownGracefully(1500);
  }
}
