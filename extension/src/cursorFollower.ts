import * as fs from "node:fs";
import * as path from "node:path";
import * as vscode from "vscode";
import { DaemonClient } from "./daemonClient";
import { EditorSyncManager } from "./editorDecorations";
import {
  LspCallCandidate,
  queryActiveLspCalls,
  queryLspDefinitionAtPosition,
  queryLspTypeSubtypes,
} from "./lspEnricher";
import {
  ArchLayer,
  ButterflySliceResponse,
  CursorResolveResponse,
  FeatureChainResponse,
  GlobalVarInspectionDto,
  IndexReadyPayload,
  PathFinderResponse,
  PortingBundleResponse,
  SymbolNodeDto,
  TypeLayoutDto,
} from "./types";

export type UiMode = "LIVE_BUTTERFLY" | "STUDIO";

export class RelationViewController implements vscode.WebviewViewProvider, vscode.Disposable {
  private sidePanel: vscode.WebviewPanel | null = null;
  private bottomView: vscode.WebviewView | null = null;

  private uiMode: UiMode = "LIVE_BUTTERFLY";
  private locked = false;
  private history: string[] = [];
  private historyIdx = -1;

  private currentFocusId: string | null = null;
  private currentEnclosingId: string | null = null;
  private currentMatchedBy = "";
  private activeEntityKind: "FUNCTION" | "GLOBAL_VAR" | "TYPE_DEF" = "FUNCTION";
  private globalVarInfo: GlobalVarInspectionDto | null = null;
  private typeLayoutInfo: TypeLayoutDto | null = null;
  private currentSlice: ButterflySliceResponse | null = null;
  private upstreamDepth = 1;
  private downstreamDepth = 2;
  private includeBindEdges = true;
  private expandedUpstreamIds = new Set<string>();
  private expandedDownstreamIds = new Set<string>();

  private studioChain: FeatureChainResponse | null = null;
  private studioLayerOverrides: Record<string, ArchLayer> = {};
  private studioSuText = "";

  private readyInfo: IndexReadyPayload | null = null;
  private debounceTimer: NodeJS.Timeout | null = null;
  private disposables: vscode.Disposable[] = [];

  constructor(
    private readonly context: vscode.ExtensionContext,
    private readonly daemon: DaemonClient,
    private readonly editorSync: EditorSyncManager
  ) {
    this.disposables.push(
      vscode.window.onDidChangeTextEditorSelection((ev) => {
        this.onSelectionChanged(ev);
      })
    );
  }

  public setReadyInfo(info: IndexReadyPayload): void {
    this.readyInfo = info;
    this.postState();
    // Auto-resolve current active C/C++ editor when index finishes
    const active = vscode.window.activeTextEditor;
    if (active && this.isCppDoc(active.document) && !this.locked) {
      void this.resolveEditorCursor(active);
    }
  }

  public async openSideSplit(): Promise<void> {
    if (this.sidePanel) {
      this.sidePanel.reveal(vscode.ViewColumn.Beside, true);
    } else {
      const panel = vscode.window.createWebviewPanel(
        "flowsight.liveRelation",
        "FlowSight — Live Relation",
        { viewColumn: vscode.ViewColumn.Beside, preserveFocus: true },
        {
          enableScripts: true,
          retainContextWhenHidden: true,
          localResourceRoots: [vscode.Uri.file(path.join(this.context.extensionPath, "media"))],
        }
      );
      panel.iconPath = vscode.Uri.file(
        path.join(this.context.extensionPath, "resources", "flowsight-icon.svg")
      );
      panel.webview.html = this.getWebviewHtml(panel.webview);
      panel.webview.onDidReceiveMessage((msg) => void this.handleWebviewMessage(msg));
      panel.onDidDispose(() => {
        this.sidePanel = null;
      });
      this.sidePanel = panel;
    }

    const active = vscode.window.activeTextEditor;
    if (active && this.isCppDoc(active.document) && !this.currentFocusId) {
      await this.resolveEditorCursor(active);
    } else {
      this.postState();
    }
  }

  public async dockBottom(): Promise<void> {
    if (this.sidePanel) {
      this.sidePanel.dispose();
      this.sidePanel = null;
    }
    await vscode.commands.executeCommand("flowsight.bottomRelationView.focus");
    this.postState();
  }

  public resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.bottomView = webviewView;
    webviewView.webview.options = {
      enableScripts: true,
      localResourceRoots: [vscode.Uri.file(path.join(this.context.extensionPath, "media"))],
    };
    webviewView.webview.html = this.getWebviewHtml(webviewView.webview);
    webviewView.webview.onDidReceiveMessage((msg) => void this.handleWebviewMessage(msg));
    webviewView.onDidDispose(() => {
      this.bottomView = null;
    });
    this.postState();
  }

  public async toggleLiveRelation(): Promise<void> {
    if (this.sidePanel) {
      this.sidePanel.dispose();
      this.sidePanel = null;
      return;
    }
    const dockMode = vscode.workspace
      .getConfiguration("flowsight")
      .get<string>("defaultDockMode", "beside");
    if (dockMode === "bottom") {
      await this.dockBottom();
    } else {
      await this.openSideSplit();
    }
  }

  public toggleLock(): void {
    this.locked = !this.locked;
    this.postState();
    vscode.window.setStatusBarMessage(
      this.locked ? "FlowSight: 已锁定当前关系焦点 🔒" : "FlowSight: 已恢复光标实时跟随 🔓",
      2500
    );
  }

  public async openSymbol(
    symbolId: string,
    openStudioMode = false,
    pushHistory = true
  ): Promise<void> {
    if (!this.sidePanel && !this.bottomView) {
      await this.openSideSplit();
    }
    if (openStudioMode) {
      this.uiMode = "STUDIO";
      await this.loadStudioChain(symbolId);
    } else {
      this.uiMode = "LIVE_BUTTERFLY";
      await this.focusSymbol(symbolId, pushHistory);
    }
  }

  public async openStudioFromCurrent(): Promise<void> {
    if (!this.sidePanel && !this.bottomView) {
      await this.openSideSplit();
    }
    this.uiMode = "STUDIO";
    const targetId = this.currentFocusId;
    if (targetId) {
      await this.loadStudioChain(targetId);
    } else {
      this.postState();
    }
  }

  public async exportCurrentPortingBundle(): Promise<void> {
    const rootId = this.studioChain?.rootSymbolId || this.currentFocusId;
    if (!rootId) {
      vscode.window.showWarningMessage("FlowSight: 请先在关系图或代码里选中一个目标函数。");
      return;
    }
    const picked = await vscode.window.showOpenDialog({
      canSelectFiles: false,
      canSelectFolders: true,
      canSelectMany: false,
      openLabel: "选择导出独立移植包目录",
    });
    if (!picked || picked.length === 0) return;

    try {
      const res = await this.daemon.request<PortingBundleResponse>("porting/generateBundle", {
        rootSymbolId: rootId,
        layerOverrides: this.studioLayerOverrides,
        exportDir: picked[0].fsPath,
      });
      vscode.window.showInformationMessage(
        `FlowSight: 已导出 ${res.copiedFiles.length} 个移植文件至 ${res.exportedDir}`
      );
    } catch (err) {
      vscode.window.showErrorMessage(`FlowSight 导出失败: ${String(err)}`);
    }
  }

  private isCppDoc(doc: vscode.TextDocument): boolean {
    return doc.languageId === "c" || doc.languageId === "cpp";
  }

  private onSelectionChanged(ev: vscode.TextEditorSelectionChangeEvent): void {
    if (this.locked || this.uiMode !== "LIVE_BUTTERFLY") {
      return;
    }
    if (!this.sidePanel && !this.bottomView) {
      return;
    }
    if (!this.isCppDoc(ev.textEditor.document)) {
      return;
    }

    const debounceMs = vscode.workspace
      .getConfiguration("flowsight")
      .get<number>("followCursorDebounceMs", 120);

    if (this.debounceTimer) {
      clearTimeout(this.debounceTimer);
    }
    this.debounceTimer = setTimeout(() => {
      void this.resolveEditorCursor(ev.textEditor);
    }, debounceMs);
  }

  private async resolveEditorCursor(editor: vscode.TextEditor): Promise<void> {
    const pos = editor.selection.active;
    const wordRange = editor.document.getWordRangeAtPosition(pos, /[A-Za-z_][A-Za-z0-9_]*/);
    const wordAtCursor = wordRange ? editor.document.getText(wordRange) : undefined;
    try {
      const res = await this.daemon.request<CursorResolveResponse>(
        "graph/resolveAtCursor",
        {
          filePath: editor.document.uri.fsPath,
          line1Based: pos.line + 1,
          column0Based: pos.character,
          wordAtCursor,
        },
        1500
      );
      if (res?.entityKind === "GLOBAL_VAR" && res.globalVarInfo) {
        this.activeEntityKind = "GLOBAL_VAR";
        this.globalVarInfo = res.globalVarInfo;
        this.typeLayoutInfo = null;
        this.currentEnclosingId = res.enclosingSymbol?.id ?? null;
        this.currentMatchedBy = res.matchedBy;
        this.postState();
        return;
      }
      if (res?.entityKind === "TYPE_DEF" && res.typeLayoutInfo) {
        this.activeEntityKind = "TYPE_DEF";
        this.typeLayoutInfo = res.typeLayoutInfo;
        this.globalVarInfo = null;
        this.currentEnclosingId = res.enclosingSymbol?.id ?? null;
        this.currentMatchedBy = res.matchedBy;
        this.postState();
        return;
      }
      if (res?.focusSymbol) {
        this.activeEntityKind = "FUNCTION";
        this.globalVarInfo = null;
        this.typeLayoutInfo = null;
        let targetId = res.focusSymbol.id;
        if (
          res.matchedBy === "CALL_SITE" &&
          res.focusSymbol.candidates &&
          res.focusSymbol.candidates.length > 1
        ) {
          const defLoc = await queryLspDefinitionAtPosition(editor.document.uri, pos);
          if (defLoc) {
            const normDef = defLoc.filePath.replace(/\\/g, "/").toLowerCase();
            const matchedCand = res.focusSymbol.candidates.find((cid) => {
              const relPart = cid.split("#")[1]?.toLowerCase();
              return relPart && normDef.endsWith(relPart);
            });
            if (matchedCand) {
              targetId = matchedCand;
            }
          }
        }
        this.currentEnclosingId = res.enclosingSymbol?.id ?? null;
        this.currentMatchedBy = res.matchedBy;
        if (targetId !== this.currentFocusId) {
          this.upstreamDepth = 1;
          this.downstreamDepth = 2;
          await this.focusSymbol(targetId, true);
        } else {
          this.postState();
        }
      }
    } catch {
      // ignore transient resolution errors while indexing
    }
  }

  private async focusSymbol(symbolId: string, pushHistory: boolean): Promise<void> {
    if (symbolId !== this.currentFocusId) {
      this.expandedUpstreamIds.clear();
      this.expandedDownstreamIds.clear();
    }
    try {
      const slice = await this.daemon.request<ButterflySliceResponse>(
        "graph/getButterflySlice",
        {
          centerSymbolId: symbolId,
          upstreamDepth: this.upstreamDepth,
          downstreamDepth: this.downstreamDepth,
          maxNodesPerSide: 28,
          includeBindEdges: this.includeBindEdges,
          extraExpandedUpstream: Array.from(this.expandedUpstreamIds),
          extraExpandedDownstream: Array.from(this.expandedDownstreamIds),
        },
        3000
      );
      if (!slice) return;

      this.activeEntityKind = "FUNCTION";
      this.globalVarInfo = null;
      this.typeLayoutInfo = null;
      this.currentFocusId = symbolId;
      this.currentSlice = slice;

      if (pushHistory) {
        if (this.history[this.historyIdx] !== symbolId) {
          this.history = this.history.slice(0, this.historyIdx + 1);
          this.history.push(symbolId);
          if (this.history.length > 50) {
            this.history.shift();
          }
          this.historyIdx = this.history.length - 1;
        }
      }

      this.postState();

      // Non-blocking optional LSP enrichment for outgoing calls
      void this.tryEnrichWithLsp(slice);
    } catch {
      // ignore missing symbol
    }
  }

  private async tryEnrichWithLsp(slice: ButterflySliceResponse): Promise<void> {
    const [outgoingCalls, incomingCalls, subtypeCalls] = await Promise.all([
      queryActiveLspCalls(slice.center, "outgoing"),
      queryActiveLspCalls(slice.center, "incoming"),
      queryLspTypeSubtypes(slice.center),
    ]);
    if (this.currentFocusId !== slice.center.id) {
      return;
    }

    const normLocKey = (fp: string, line: number) =>
      `${fp.replace(/\\/g, "/").toLowerCase()}#${line}`;

    const existingOutLocs = new Set(
      slice.downstreamNodes.map((n) => normLocKey(n.absPath || n.file, n.lineStart))
    );
    const existingInLocs = new Set(
      slice.upstreamNodes.map((n) => normLocKey(n.absPath || n.file, n.lineStart))
    );

    const dedup = (items: LspCallCandidate[], existing: Set<string>) => {
      const seen = new Set<string>();
      return items.filter((c) => {
        const key = normLocKey(c.filePath, c.line1Based);
        if (existing.has(key) || seen.has(key)) return false;
        seen.add(key);
        return true;
      });
    };

    const lspOutgoingHints = dedup([...outgoingCalls, ...subtypeCalls], existingOutLocs);
    const lspIncomingHints = dedup(incomingCalls, existingInLocs);

    if (lspOutgoingHints.length > 0 || lspIncomingHints.length > 0) {
      this.postMessage({
        type: "LSP_HINTS",
        centerSymbolId: slice.center.id,
        lspOutgoingHints,
        lspIncomingHints,
      });
    }
  }

  private async loadStudioChain(rootSymbolId: string): Promise<void> {
    try {
      const chain = await this.daemon.request<FeatureChainResponse>(
        "studio/getFeatureChain",
        {
          rootSymbolId,
          maxDepth: 6,
          layerOverrides: this.studioLayerOverrides,
          suText: this.studioSuText || undefined,
        },
        5000
      );
      this.studioChain = chain;
      this.currentFocusId = rootSymbolId;
      this.postState();
    } catch (err) {
      vscode.window.showErrorMessage(`FlowSight 生成全景链路失败: ${String(err)}`);
    }
  }

  private async handleWebviewMessage(msg: Record<string, unknown>): Promise<void> {
    const type = msg.type;
    if (type === "WEBVIEW_READY") {
      this.postState();
      return;
    }
    if (type === "JUMP_TO_SOURCE") {
      const absPath = String(msg.absPath || "");
      const line = Number(msg.line || 1);
      const cond = typeof msg.conditionHint === "string" ? msg.conditionHint : undefined;
      await this.editorSync.jumpAndFlash(absPath, line, cond);
      return;
    }
    if (type === "FOCUS_SYMBOL") {
      const sid = String(msg.symbolId || "");
      if (sid) {
        this.upstreamDepth = 1;
        this.downstreamDepth = 2;
        await this.focusSymbol(sid, true);
      }
      return;
    }
    if (type === "RETURN_TO_FUNCTION") {
      this.activeEntityKind = "FUNCTION";
      this.globalVarInfo = null;
      this.typeLayoutInfo = null;
      if (!this.currentSlice && this.currentEnclosingId) {
        await this.focusSymbol(this.currentEnclosingId, true);
      } else {
        this.postState();
      }
      return;
    }
    if (type === "INSPECT_GLOBAL") {
      const name = String(msg.name || "");
      if (name) {
        try {
          const info = await this.daemon.request<GlobalVarInspectionDto>("graph/inspectGlobal", { name }, 2000);
          if (info) {
            this.activeEntityKind = "GLOBAL_VAR";
            this.globalVarInfo = info;
            this.typeLayoutInfo = null;
            this.postState();
          }
        } catch {
          // ignore
        }
      }
      return;
    }
    if (type === "INSPECT_TYPE") {
      const name = String(msg.name || "");
      if (name) {
        try {
          const info = await this.daemon.request<TypeLayoutDto>("graph/inspectType", { name }, 2000);
          if (info) {
            this.activeEntityKind = "TYPE_DEF";
            this.typeLayoutInfo = info;
            this.globalVarInfo = null;
            this.postState();
          }
        } catch {
          // ignore
        }
      }
      return;
    }
    if (type === "SWITCH_TO_ENCLOSING") {
      if (this.currentEnclosingId) {
        await this.focusSymbol(this.currentEnclosingId, true);
      }
      return;
    }
    if (type === "EXPAND_NODE") {
      const nodeId = String(msg.nodeId || "");
      const dir = msg.direction;
      if (nodeId) {
        if (dir === "UPSTREAM") this.expandedUpstreamIds.add(nodeId);
        if (dir === "DOWNSTREAM") this.expandedDownstreamIds.add(nodeId);
        if (this.currentFocusId) {
          await this.focusSymbol(this.currentFocusId, false);
        }
      }
      return;
    }
    if (type === "COLLAPSE_NODE") {
      const nodeId = String(msg.nodeId || "");
      const dir = msg.direction;
      if (nodeId) {
        if (dir === "UPSTREAM") this.expandedUpstreamIds.delete(nodeId);
        if (dir === "DOWNSTREAM") this.expandedDownstreamIds.delete(nodeId);
        if (this.currentFocusId) {
          await this.focusSymbol(this.currentFocusId, false);
        }
      }
      return;
    }
    if (type === "FIND_PATHS") {
      const fromSymbolId = String(msg.fromSymbolId || "");
      const toSymbolId = String(msg.toSymbolId || "");
      const maxHops = Number(msg.maxHops || 10);
      if (fromSymbolId && toSymbolId) {
        try {
          const res = await this.daemon.request<PathFinderResponse>(
            "graph/findPaths",
            {
              fromSymbolId,
              toSymbolId,
              maxHops,
              maxPaths: 8,
              includeBindEdges: this.includeBindEdges,
            },
            5000
          );
          this.postMessage({ type: "PATH_FINDER_RESULT", payload: res });
        } catch (err) {
          this.postMessage({ type: "PATH_FINDER_ERROR", message: String(err) });
        }
      }
      return;
    }
    if (type === "SEARCH_SYMBOLS_FOR_WEBVIEW") {
      const query = String(msg.query || "");
      const slot = String(msg.slot || "target");
      try {
        const res = await this.daemon.request<{ symbols: SymbolNodeDto[] }>(
          "workspace/searchSymbols",
          { query, limit: 25 },
          2000
        );
        this.postMessage({
          type: "SYMBOL_SEARCH_RESULT",
          slot,
          symbols: res?.symbols ?? [],
        });
      } catch {
        this.postMessage({ type: "SYMBOL_SEARCH_RESULT", slot, symbols: [] });
      }
      return;
    }
    if (type === "ADD_NOISE_FILTER") {
      const name = String(msg.name || "").trim();
      if (name) {
        const cfg = vscode.workspace.getConfiguration("flowsight");
        const cur = cfg.get<string[]>("noiseFilterPatterns", []);
        const escaped = `^${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}$`;
        if (!cur.includes(escaped) && !cur.includes(name)) {
          await cfg.update(
            "noiseFilterPatterns",
            [...cur, escaped],
            vscode.ConfigurationTarget.Workspace
          );
          this.postState();
          vscode.window.setStatusBarMessage(`FlowSight: 已将 ${name}() 加入噪点过滤列表`, 2500);
        }
      }
      return;
    }
    if (type === "EXPORT_MERMAID") {
      const content = String(msg.content || "");
      if (content) {
        await vscode.env.clipboard.writeText(content);
        const doc = await vscode.workspace.openTextDocument({
          language: "markdown",
          content,
        });
        await vscode.window.showTextDocument(doc, { viewColumn: vscode.ViewColumn.Beside });
        vscode.window.showInformationMessage("FlowSight: 已导出 Mermaid 架构图并复制到剪贴板。");
      }
      return;
    }
    if (type === "EXPORT_SVG") {
      const svgContent = String(msg.svgContent || "");
      const defaultName = String(msg.fileName || "flowsight-graph.svg");
      if (svgContent) {
        const uri = await vscode.window.showSaveDialog({
          defaultUri: vscode.Uri.file(
            path.join(
              vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? "",
              defaultName
            )
          ),
          filters: { "SVG Image": ["svg"] },
        });
        if (uri) {
          fs.writeFileSync(uri.fsPath, svgContent, "utf8");
          vscode.window.showInformationMessage(`FlowSight: 已保存 SVG 架构图至 ${uri.fsPath}`);
        }
      }
      return;
    }
    if (type === "EXPAND_DIRECTION") {
      const dir = msg.direction;
      if (dir === "UPSTREAM") this.upstreamDepth = Math.min(5, this.upstreamDepth + 1);
      if (dir === "DOWNSTREAM") this.downstreamDepth = Math.min(6, this.downstreamDepth + 1);
      if (this.currentFocusId) {
        await this.focusSymbol(this.currentFocusId, false);
      }
      return;
    }
    if (type === "TOGGLE_LOCK") {
      this.toggleLock();
      return;
    }
    if (type === "TOGGLE_BIND_EDGES") {
      this.includeBindEdges = !this.includeBindEdges;
      if (this.currentFocusId) {
        await this.focusSymbol(this.currentFocusId, false);
      }
      return;
    }
    if (type === "HISTORY_BACK") {
      if (this.historyIdx > 0) {
        this.historyIdx--;
        await this.focusSymbol(this.history[this.historyIdx], false);
      }
      return;
    }
    if (type === "HISTORY_FORWARD") {
      if (this.historyIdx + 1 < this.history.length) {
        this.historyIdx++;
        await this.focusSymbol(this.history[this.historyIdx], false);
      }
      return;
    }
    if (type === "SET_UI_MODE") {
      const mode = msg.mode === "STUDIO" ? "STUDIO" : "LIVE_BUTTERFLY";
      this.uiMode = mode;
      if (mode === "STUDIO" && this.currentFocusId) {
        await this.loadStudioChain(this.currentFocusId);
      } else {
        this.postState();
      }
      return;
    }
    if (type === "DOCK_LOCATION") {
      if (msg.location === "bottom") {
        await this.dockBottom();
      } else {
        await this.openSideSplit();
      }
      return;
    }
    if (type === "SET_LAYER_OVERRIDE") {
      const nodeId = String(msg.nodeId || "");
      const layer = msg.layer as ArchLayer;
      if (nodeId && layer) {
        this.studioLayerOverrides[nodeId] = layer;
        if (this.studioChain) {
          await this.loadStudioChain(this.studioChain.rootSymbolId);
        }
      }
      return;
    }
    if (type === "RESET_LAYER_OVERRIDES") {
      this.studioLayerOverrides = {};
      if (this.studioChain) {
        await this.loadStudioChain(this.studioChain.rootSymbolId);
      }
      return;
    }
    if (type === "APPLY_SU_TEXT") {
      this.studioSuText = String(msg.suText || "");
      if (this.studioChain) {
        await this.loadStudioChain(this.studioChain.rootSymbolId);
      }
      return;
    }
    if (type === "OPEN_ADAPTER_IN_EDITOR") {
      const rootId = this.studioChain?.rootSymbolId || this.currentFocusId;
      if (!rootId) return;
      const bundle = await this.daemon.request<PortingBundleResponse>("porting/generateBundle", {
        rootSymbolId: rootId,
        layerOverrides: this.studioLayerOverrides,
      });
      const doc = await vscode.workspace.openTextDocument({
        language: "c",
        content: bundle.adapterCode,
      });
      await vscode.window.showTextDocument(doc, { viewColumn: vscode.ViewColumn.One });
      return;
    }
    if (type === "COPY_AI_PROMPT") {
      const rootId = this.studioChain?.rootSymbolId || this.currentFocusId;
      if (!rootId) return;
      const bundle = await this.daemon.request<PortingBundleResponse>("porting/generateBundle", {
        rootSymbolId: rootId,
        layerOverrides: this.studioLayerOverrides,
      });
      await vscode.env.clipboard.writeText(bundle.aiPromptText);
      vscode.window.showInformationMessage("FlowSight: 已复制结构化 AI 深度移植与分析 Prompt 到剪贴板！");
      return;
    }
    if (type === "EXPORT_PORTING_BUNDLE") {
      await this.exportCurrentPortingBundle();
    }
  }

  public openPathFinderWithSymbol(role: "start" | "end", symbol: { id: string; name: string }): void {
    void this.openSideSplit().then(() => {
      this.uiMode = "LIVE_BUTTERFLY";
      this.postState();
      this.postMessage({ type: "PRESET_PATH_ENDPOINT", role, symbol });
    });
  }

  private postState(): void {
    const cfg = vscode.workspace.getConfiguration("flowsight");
    const noisePatterns = cfg.get<string[]>("noiseFilterPatterns", [
      "printf",
      "printk",
      "pr_.*",
      "dev_dbg",
      "dev_info",
      "LOG_.*",
      "memset",
      "memcpy",
      "memmove",
      "strlen",
      "snprintf",
      "vsnprintf",
      "mutex_.*",
      "spin_lock.*",
      "spin_unlock.*",
    ]);
    const hideNoiseByDefault = cfg.get<boolean>("hideNoiseByDefault", true);
    this.postMessage({
      type: "STATE_SYNC",
      payload: {
        uiMode: this.uiMode,
        locked: this.locked,
        canGoBack: this.historyIdx > 0,
        canGoForward: this.historyIdx + 1 < this.history.length,
        includeBindEdges: this.includeBindEdges,
        enclosingSymbolId: this.currentEnclosingId,
        matchedBy: this.currentMatchedBy,
        activeEntityKind: this.activeEntityKind,
        globalVarInfo: this.globalVarInfo,
        typeLayoutInfo: this.typeLayoutInfo,
        butterfly: this.currentSlice,
        studio: this.studioChain,
        readyInfo: this.readyInfo,
        isBottomDocked: Boolean(this.bottomView && !this.sidePanel),
        expandedUpstreamIds: Array.from(this.expandedUpstreamIds),
        expandedDownstreamIds: Array.from(this.expandedDownstreamIds),
        noisePatterns,
        hideNoiseByDefault,
      },
    });
  }

  private postMessage(data: unknown): void {
    void this.sidePanel?.webview.postMessage(data);
    void this.bottomView?.webview.postMessage(data);
  }

  private getWebviewHtml(webview: vscode.Webview): string {
    const mediaDir = path.join(this.context.extensionPath, "media");
    const indexJs = path.join(mediaDir, "assets", "index.js");
    const indexCss = path.join(mediaDir, "assets", "index.css");

    if (!fs.existsSync(indexJs)) {
      return `<!DOCTYPE html>
      <html><body style="background:#111;color:#ddd;font-family:sans-serif;padding:24px">
        <h3>FlowSight Webview Assets Not Built</h3>
        <p>Run <code>npm run build:webview</code> to bundle webview-ui into <code>extension/media</code>.</p>
      </body></html>`;
    }

    const scriptUri = webview.asWebviewUri(vscode.Uri.file(indexJs));
    const styleUri = fs.existsSync(indexCss)
      ? webview.asWebviewUri(vscode.Uri.file(indexCss))
      : null;

    const nonce = getNonce();

    return `<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${webview.cspSource} 'unsafe-inline'; script-src 'nonce-${nonce}'; font-src ${webview.cspSource}; img-src ${webview.cspSource} data:;" />
  ${styleUri ? `<link rel="stylesheet" href="${styleUri}" />` : ""}
  <title>FlowSight</title>
</head>
<body>
  <div id="root"></div>
  <script type="module" nonce="${nonce}" src="${scriptUri}"></script>
</body>
</html>`;
  }

  public dispose(): void {
    if (this.debounceTimer) clearTimeout(this.debounceTimer);
    this.sidePanel?.dispose();
    for (const d of this.disposables) d.dispose();
  }
}

function getNonce(): string {
  const chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
  let out = "";
  for (let i = 0; i < 32; i++) {
    out += chars.charAt(Math.floor(Math.random() * chars.length));
  }
  return out;
}
