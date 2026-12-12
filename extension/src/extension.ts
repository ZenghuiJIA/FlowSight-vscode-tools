import * as path from "node:path";
import * as vscode from "vscode";
import { DaemonClient } from "./daemonClient";
import { EditorSyncManager } from "./editorDecorations";
import { EntryTreeProvider, TreeNode } from "./entryTreeView";
import { RelationViewController } from "./cursorFollower";
import { FeatureEntryDto, IndexReadyPayload, SymbolNodeDto, WorkspaceInitSummary } from "./types";

export async function activate(context: vscode.ExtensionContext): Promise<void> {
  const daemon = new DaemonClient(context.extensionPath);
  const editorSync = new EditorSyncManager(daemon);
  const entryTree = new EntryTreeProvider();
  const relationController = new RelationViewController(context, daemon, editorSync);

  const statusBar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 95);
  statusBar.command = "flowsight.toggleLiveRelation";
  statusBar.text = "$(type-hierarchy-sub) FlowSight";
  statusBar.tooltip = "FlowSight: Toggle Live Call & Callback Relation Graph (Alt+R)";
  statusBar.show();

  context.subscriptions.push(
    daemon,
    editorSync,
    relationController,
    statusBar,
    vscode.window.registerTreeDataProvider("flowsight.entriesView", entryTree),
    vscode.window.registerWebviewViewProvider("flowsight.bottomRelationView", relationController, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.languages.registerCodeLensProvider(
      [{ language: "c" }, { language: "cpp" }],
      editorSync
    ),
    vscode.languages.registerHoverProvider(
      [{ language: "c" }, { language: "cpp" }],
      editorSync
    )
  );

  let latestReady: IndexReadyPayload | null = null;

  daemon.onProgress((prog) => {
    statusBar.text = `$(sync~spin) FlowSight ${prog.percent}%`;
    statusBar.tooltip = `${prog.stage} ${prog.detail}`;
  });

  const resolveCdbOutputDir = (): string | undefined => {
    const folder = vscode.workspace.workspaceFolders?.[0];
    const loc = vscode.workspace
      .getConfiguration("flowsight")
      .get<string>("clangd.outputLocation", "storage");
    if (folder) {
      if (loc === "vscode") return path.join(folder.uri.fsPath, ".vscode", "flowsight");
      if (loc === "root") return folder.uri.fsPath;
    }
    return undefined;
  };

  const applyClangdConfigAndRestart = async (cdbDir: string, queryDriver?: string | null) => {
    const cfg = vscode.workspace.getConfiguration("clangd");
    const currentArgs = cfg.get<string[]>("arguments", []);
    const filtered = currentArgs.filter(
      (a) =>
        !a.startsWith("--compile-commands-dir=") &&
        (!queryDriver || !a.startsWith("--query-driver="))
    );
    filtered.push(`--compile-commands-dir=${cdbDir}`);
    if (queryDriver) {
      filtered.push(`--query-driver=${queryDriver}`);
    }
    await cfg.update("arguments", filtered, vscode.ConfigurationTarget.Workspace);
    try {
      await vscode.commands.executeCommand("clangd.restart");
    } catch {
      // clangd extension may not be installed
    }
  };

  const syncCdb = async (interactive: boolean) => {
    try {
      const outDir = resolveCdbOutputDir();
      const res = await daemon.request<{
        compileCommandsPath: string;
        compileCommandsDir: string;
        entryCount: number;
        compilerDriver: string;
        queryDriver?: string | null;
      }>("workspace/synthesizeCompileCommands", { outputDir: outDir ?? "" }, 5000);

      if (interactive) {
        const driverNote = res.queryDriver ? ` · query-driver 已探测` : "";
        const action = await vscode.window.showInformationMessage(
          `FlowSight: 已生成 compile_commands.json (${res.entryCount} 个翻译单元 · ${res.compilerDriver}${driverNote}): ${res.compileCommandsPath}`,
          "配置 clangd 并重启"
        );
        if (action === "配置 clangd 并重启") {
          await applyClangdConfigAndRestart(res.compileCommandsDir, res.queryDriver);
          vscode.window.showInformationMessage("FlowSight: 已更新 clangd 参数并触发重启。");
        }
      } else {
        await applyClangdConfigAndRestart(res.compileCommandsDir, res.queryDriver);
      }
    } catch (err) {
      if (interactive) {
        vscode.window.showErrorMessage(`生成失败: ${String(err)}`);
      }
    }
  };

  daemon.onReady(async (ready) => {
    latestReady = ready;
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

  const initWorkspace = async (preferredTarget?: string) => {
    const folders = vscode.workspace.workspaceFolders;
    if (!folders || folders.length === 0) return;
    const primary = folders[0];
    const extraRoots = folders.slice(1).map((f) => f.uri.fsPath);
    try {
      await daemon.request<{ summary: WorkspaceInitSummary }>(
        "workspace/initialize",
        {
          workspaceRoot: primary.uri.fsPath,
          extraRoots,
          storageDir: context.storageUri?.fsPath ?? "",
          preferredTarget,
        },
        10000
      );
    } catch (err) {
      statusBar.text = "$(warning) FlowSight Offline";
      statusBar.tooltip = String(err);
    }
  };

  daemon.onDidRestart(() => {
    void initWorkspace(latestReady?.activeTarget);
  });

  // FileSystemWatcher for created/deleted C/C++ files & build config changes
  const codeWatcher = vscode.workspace.createFileSystemWatcher("**/*.{c,cc,cpp,cxx,h,hh,hpp}");
  const cfgWatcher = vscode.workspace.createFileSystemWatcher(
    "**/{CMakeLists.txt,compile_commands.json,.config,*.uvprojx,*.ewp}"
  );
  let cfgDebounce: NodeJS.Timeout | null = null;
  const triggerConfigReindex = () => {
    if (cfgDebounce) clearTimeout(cfgDebounce);
    cfgDebounce = setTimeout(() => {
      daemon.log("Project configuration changed, triggering workspace reindex...");
      void initWorkspace(latestReady?.activeTarget);
    }, 1200);
  };
  context.subscriptions.push(
    codeWatcher,
    cfgWatcher,
    codeWatcher.onDidCreate(async (uri) => {
      try {
        await daemon.request("workspace/didCreateFile", { filePath: uri.fsPath }, 5000);
        editorSync.refreshCodeLenses();
      } catch {
        // ignore
      }
    }),
    codeWatcher.onDidDelete(async (uri) => {
      try {
        await daemon.request("workspace/didDeleteFile", { filePath: uri.fsPath }, 5000);
        editorSync.refreshCodeLenses();
      } catch {
        // ignore
      }
    }),
    cfgWatcher.onDidChange(triggerConfigReindex),
    cfgWatcher.onDidCreate(triggerConfigReindex),
    vscode.workspace.onDidChangeWorkspaceFolders(() => {
      void initWorkspace(latestReady?.activeTarget);
    })
  );

  // Incremental reparse on save (< 5ms) + debounced unsaved buffer sync (600ms)
  let editDebounce: NodeJS.Timeout | null = null;
  context.subscriptions.push(
    vscode.workspace.onDidChangeTextDocument((ev) => {
      if (!["c", "cpp"].includes(ev.document.languageId)) return;
      if (ev.contentChanges.length === 0) return;
      if (editDebounce) clearTimeout(editDebounce);
      const doc = ev.document;
      editDebounce = setTimeout(async () => {
        try {
          await daemon.request(
            "workspace/didChangeFile",
            { filePath: doc.uri.fsPath, content: doc.getText() },
            3000
          );
          editorSync.refreshCodeLenses();
        } catch {
          // ignore
        }
      }, 600);
    }),
    vscode.workspace.onDidSaveTextDocument(async (doc) => {
      if (!["c", "cpp"].includes(doc.languageId)) return;
      try {
        await daemon.request("workspace/didChangeFile", { filePath: doc.uri.fsPath }, 3000);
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

  // Register Commands
  context.subscriptions.push(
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
      qp.placeholder = "输入 C/C++ 函数名或文件路径搜索调用链...";
      qp.matchOnDescription = true;
      qp.matchOnDetail = true;

      const fetchItems = async (q: string) => {
        try {
          const res = await daemon.request<{ symbols: SymbolNodeDto[] }>(
            "workspace/searchSymbols",
            { query: q, limit: 40 },
            2000
          );
          qp.items = (res?.symbols ?? []).map((s) => ({
            label: `$(symbol-function) ${s.name}()`,
            description: `${s.file}:${s.lineStart} · ~${s.stackBytes}B`,
            detail: s.brief,
            symbol: s,
          }));
        } catch {
          qp.items = [];
        }
      };

      void fetchItems("");
      qp.onDidChangeValue((val) => void fetchItems(val));
      qp.onDidAccept(async () => {
        const picked = qp.selectedItems[0]?.symbol;
        qp.hide();
        if (picked) {
          await editorSync.jumpAndFlash(picked.absPath, picked.lineStart);
          await relationController.openSymbol(picked.id, false, true);
        }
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
        await daemon.request("workspace/switchTarget", { targetName: picked }, 15000);
      }
    }),
    vscode.commands.registerCommand("flowsight.synthesizeCdb", async () => {
      await syncCdb(true);
    }),
    vscode.commands.registerCommand("flowsight.reindex", () => initWorkspace()),
    vscode.commands.registerCommand("flowsight.exportPortingBundle", () =>
      relationController.exportCurrentPortingBundle()
    ),
    vscode.commands.registerCommand("flowsight.cycleEntrySort", () => {
      const mode = entryTree.cycleSortMode();
      vscode.window.setStatusBarMessage(`FlowSight 入口排序已切换: ${mode}`, 2000);
    }),
    vscode.commands.registerCommand("flowsight.openEntryInButterfly", async (node?: TreeNode) => {
      if (node && node.kind === "entry") {
        await relationController.openSymbol(node.entry.entryNodeId, false, true);
      }
    }),
    vscode.commands.registerCommand("flowsight.setPathStart", (node?: TreeNode) => {
      if (node && node.kind === "entry") {
        relationController.openPathFinderWithSymbol("start", {
          id: node.entry.entryNodeId,
          name: node.entry.name,
        });
      }
    }),
    vscode.commands.registerCommand("flowsight.setPathEnd", (node?: TreeNode) => {
      if (node && node.kind === "entry") {
        relationController.openPathFinderWithSymbol("end", {
          id: node.entry.entryNodeId,
          name: node.entry.name,
        });
      }
    })
  );

  // Start background incremental indexing immediately
  void initWorkspace();
}

export function deactivate(): void {
  // Disposed via context.subscriptions
}
