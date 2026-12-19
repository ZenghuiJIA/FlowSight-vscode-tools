import * as fs from "node:fs";
import * as path from "node:path";
import * as vscode from "vscode";
import { DaemonClient } from "./daemonClient";
import { EditorSyncManager } from "./editorDecorations";
import {
  LspCallCandidate,
  queryActiveLspAllCalls,
  queryLspDefinitionAtPosition,
  queryLspTypeSubtypes,
} from "./lspEnricher";
import {
  ArchLayer,
  ButterflySliceResponse,
  CursorResolveResponse,
  FeatureChainResponse,
  GlobalVarInspectionDto,
  HistoryEntryDto,
  IndexProgressPayload,
  IndexReadyPayload,
  PathFinderResponse,
  PinnedSymbolDto,
  PortingBundleResponse,
  SymbolNodeDto,
  TypeLayoutDto,
} from "./types";

export type UiMode = "LIVE_BUTTERFLY" | "STUDIO";

const PINS_STORAGE_KEY = "flowsight.pinnedSymbols.v1";
const STUDIO_LAYERS_STORAGE_KEY = "flowsight.studioLayerOverrides.v1";
const STUDIO_POSITIONS_STORAGE_KEY = "flowsight.studioManualPositions.v1";
const STUDIO_BUDGET_STORAGE_KEY = "flowsight.studioBudgetOverride.v1";
const EXCLUDED_DIRS_STORAGE_KEY = "flowsight.excludedDirs.v1";

import {
  extractCppTokenAtColumn,
  isCppFileOrLanguage,
  isExtensionUpgradedOrReplaced,
  mergeAndDeduplicateLspHints,
  parseCppSelection,
  pickBestCandidateId,
} from "./cursorHelpers";

export function isCppDocument(doc: vscode.TextDocument): boolean {
  return isCppFileOrLanguage(doc.languageId, doc.fileName);
}

export function extractCursorTarget(editor: vscode.TextEditor): {
  pos: vscode.Position;
  wordAtCursor: string | undefined;
  bareWord?: string;
  qualifiedHint?: string;
} {
  const sel = editor.selection;
  if (!sel.isEmpty && sel.start.line === sel.end.line) {
    const parsed = parseCppSelection(editor.document.getText(sel));
    if (parsed) {
      return {
        pos: new vscode.Position(sel.start.line, sel.start.character + parsed.memberOffset),
        wordAtCursor: parsed.qualifiedName ?? parsed.word,
        bareWord: parsed.word,
        qualifiedHint: parsed.qualifiedName,
      };
    }
  }
  const pos = sel.active;
  const lineText = pos.line < editor.document.lineCount ? editor.document.lineAt(pos.line).text : "";
  const extracted = extractCppTokenAtColumn(lineText, pos.character);
  if (extracted) {
    return {
      pos: new vscode.Position(pos.line, extracted.startCol),
      wordAtCursor: extracted.qualifiedName ?? extracted.word,
      bareWord: extracted.word,
      qualifiedHint: extracted.qualifiedName,
    };
  }
  return {
    pos,
    wordAtCursor: undefined,
  };
}

export class RelationViewController
  implements vscode.WebviewViewProvider, vscode.WebviewPanelSerializer, vscode.Disposable
{
  private sidePanel: vscode.WebviewPanel | null = null;
  private bottomView: vscode.WebviewView | null = null;
  private sidePanelReady = false;
  private bottomViewReady = false;

  private uiMode: UiMode = "LIVE_BUTTERFLY";
  private returnUiModeAfterInspect: UiMode | null = null;
  private locked = false;
  private history: HistoryEntryDto[] = [];
  private historyIdx = -1;
  private lastHistoryWindowStart = 0;
  private pinnedSymbols: PinnedSymbolDto[] = [];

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
  private hideNoiseEnabled = true;
  private excludeExternal = false;
  private excludedDirs: string[] = [];
  private expandedUpstreamIds = new Set<string>();
  private expandedDownstreamIds = new Set<string>();
  private lastLspHints: {
    centerSymbolId: string;
    lspOutgoingHints: LspCallCandidate[];
    lspIncomingHints: LspCallCandidate[];
  } | null = null;

  private studioChain: FeatureChainResponse | null = null;
  private studioLayerOverrides: Record<string, ArchLayer> = {};
  private studioManualPositions: Record<string, Record<string, { x: number; y: number }>> = {};
  private studioSuText = "";
  private studioBudgetOverride: number | null = null;

  private readyInfo: IndexReadyPayload | null = null;
  private progressInfo: IndexProgressPayload | null = null;
  private errorMessage: string | null = null;
  private pendingPresetPath: { role: "start" | "end"; symbol: { id: string; name: string } } | null =
    null;

  // Monotonic sequence counters to prevent stale async RPCs from overwriting newer UI state
  private cursorReqSeq = 0;
  private focusReqSeq = 0;
  private studioReqSeq = 0;
  private inspectReqSeq = 0;
  private pathReqSeq = 0;
  private searchReqSeq = 0;
  // Suppress cursor-follow right after FlowSight itself jumps to source
  private suppressFollowUntil = 0;
  private knownSymbolMeta = new Map<
    string,
    Pick<SymbolNodeDto, "absPath" | "file" | "lineStart" | "nameLine" | "qualifiedName">
  >();

  private debounceTimer: NodeJS.Timeout | null = null;
  private disposables: vscode.Disposable[] = [];

  constructor(
    private readonly context: vscode.ExtensionContext,
    private readonly daemon: DaemonClient,
    private readonly editorSync: EditorSyncManager
  ) {
    this.pinnedSymbols = this.context.workspaceState.get<PinnedSymbolDto[]>(PINS_STORAGE_KEY, []);
    this.studioLayerOverrides = this.context.workspaceState.get<Record<string, ArchLayer>>(
      STUDIO_LAYERS_STORAGE_KEY,
      {}
    );
    this.studioManualPositions = this.context.workspaceState.get<
      Record<string, Record<string, { x: number; y: number }>>
    >(STUDIO_POSITIONS_STORAGE_KEY, {});
    const savedBudget = this.context.workspaceState.get<number | null>(STUDIO_BUDGET_STORAGE_KEY, null);
    const cfgBudget = vscode.workspace.getConfiguration("flowsight").get<number>("stackBudgetBytes", 0);
    this.studioBudgetOverride = savedBudget && savedBudget > 0 ? savedBudget : cfgBudget > 0 ? cfgBudget : null;
    this.excludedDirs = this.context.workspaceState.get<string[]>(EXCLUDED_DIRS_STORAGE_KEY, []);
    this.hideNoiseEnabled = vscode.workspace
      .getConfiguration("flowsight")
      .get<boolean>("hideNoiseByDefault", true);
    this.disposables.push(
      vscode.window.onDidChangeTextEditorSelection((ev) => {
        this.onSelectionChanged(ev);
      }),
      vscode.window.onDidChangeActiveTextEditor((editor) => {
        this.onActiveEditorChanged(editor);
      })
    );
  }

  public setProgress(prog: IndexProgressPayload): void {
    this.progressInfo = prog;
    this.errorMessage = null;
    this.postState();
  }

  public setError(message: string | null): void {
    this.errorMessage = message;
    if (message) {
      this.progressInfo = null;
    }
    this.postState();
  }

  public refreshConfig(opts?: { reloadBudget?: boolean; reloadNoise?: boolean }): void {
    const cfg = vscode.workspace.getConfiguration("flowsight");
    if (opts?.reloadNoise) {
      this.hideNoiseEnabled = cfg.get<boolean>("hideNoiseByDefault", true);
      if (this.currentFocusId && this.activeEntityKind === "FUNCTION") {
        void this.focusSymbol(this.currentFocusId, false);
        return;
      }
    }
    if (opts?.reloadBudget) {
      const savedBudget = this.context.workspaceState.get<number | null>(
        STUDIO_BUDGET_STORAGE_KEY,
        null
      );
      if (!savedBudget || savedBudget <= 0) {
        const cfgBudget = cfg.get<number>("stackBudgetBytes", 0);
        this.studioBudgetOverride = cfgBudget > 0 ? cfgBudget : null;
        if (this.uiMode === "STUDIO" && this.studioChain) {
          void this.loadStudioChain(this.studioChain.rootSymbolId);
          return;
        }
      }
    }
    this.postState();
  }

  public resetWorkspaceState(): void {
    this.readyInfo = null;
    this.progressInfo = null;
    this.errorMessage = null;
    this.currentFocusId = null;
    this.currentSlice = null;
    this.studioChain = null;
    this.globalVarInfo = null;
    this.typeLayoutInfo = null;
    this.history = [];
    this.historyIdx = -1;
    this.lastHistoryWindowStart = 0;
    this.knownSymbolMeta.clear();
    this.postState();
  }

  public suppressCursorFollow(durationMs = 900): void {
    this.suppressFollowUntil = Math.max(this.suppressFollowUntil, Date.now() + durationMs);
  }

  private rememberSymbolNodes(nodes: readonly (SymbolNodeDto | null | undefined)[]): void {
    for (const n of nodes) {
      if (!n || !n.id) continue;
      this.knownSymbolMeta.set(n.id, {
        absPath: n.absPath,
        file: n.file,
        lineStart: n.lineStart,
        nameLine: n.nameLine,
        qualifiedName: n.qualifiedName,
      });
    }
  }

  public setReadyInfo(info: IndexReadyPayload): void {
    this.readyInfo = info;
    this.progressInfo = null;
    this.errorMessage = null;
    this.postState();
    if (this.uiMode === "STUDIO" && this.studioChain) {
      void this.loadStudioChain(this.studioChain.rootSymbolId);
      return;
    }
    const active = vscode.window.activeTextEditor;
    if (active && this.isCppDoc(active.document) && !this.locked && this.isViewVisible()) {
      void this.resolveEditorCursor(active);
    }
  }

  private isViewVisible(): boolean {
    return Boolean(this.sidePanel?.visible || this.bottomView?.visible);
  }

  public async deserializeWebviewPanel(panel: vscode.WebviewPanel): Promise<void> {
    this.bindSidePanel(panel);
  }

  private bindSidePanel(panel: vscode.WebviewPanel): void {
    panel.iconPath = vscode.Uri.file(
      path.join(this.context.extensionPath, "resources", "flowsight-icon.svg")
    );
    panel.webview.options = {
      enableScripts: true,
      localResourceRoots: [vscode.Uri.file(path.join(this.context.extensionPath, "media"))],
    };
    this.sidePanelReady = false;
    panel.webview.html = this.getWebviewHtml(panel.webview);
    panel.webview.onDidReceiveMessage((msg) => void this.handleWebviewMessage(msg, "side"));
    panel.onDidChangeViewState((ev) => {
      if (ev.webviewPanel.visible) {
        this.postState();
        const active = vscode.window.activeTextEditor;
        if (active && this.isCppDoc(active.document) && !this.locked && this.uiMode === "LIVE_BUTTERFLY") {
          void this.resolveEditorCursor(active);
        }
      }
    });
    panel.onDidDispose(() => {
      this.sidePanel = null;
      this.sidePanelReady = false;
      if (this.bottomView) {
        this.postState();
      }
    });
    this.sidePanel = panel;
  }

  public async openSideSplit(): Promise<void> {
    const active = vscode.window.activeTextEditor;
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
      this.bindSidePanel(panel);
    }

    if (active && this.isCppDoc(active.document) && (!this.locked || !this.currentSlice)) {
      await this.resolveEditorCursor(active);
    } else {
      this.postState();
    }
  }

  public async dockBottom(): Promise<void> {
    const active = vscode.window.activeTextEditor;
    if (this.sidePanel) {
      this.sidePanel.dispose();
      this.sidePanel = null;
      this.sidePanelReady = false;
    }
    await vscode.commands.executeCommand("flowsight.bottomRelationView.focus");
    if (active && this.isCppDoc(active.document) && (!this.locked || !this.currentSlice)) {
      await this.resolveEditorCursor(active);
    } else {
      this.postState();
    }
  }

  public async showRelationAtCursor(): Promise<void> {
    const active = vscode.window.activeTextEditor;
    await this.ensureViewVisible();
    this.uiMode = "LIVE_BUTTERFLY";
    this.suppressFollowUntil = 0;
    if (active && this.isCppDoc(active.document)) {
      await this.resolveEditorCursor(active, { force: true });
    } else {
      this.postState();
      if (!this.currentSlice) {
        vscode.window.setStatusBarMessage(
          "FlowSight: 请先在编辑器中聚焦 C/C++ 源文件或头文件 (.c / .cpp / .h / .hpp)",
          3500
        );
      }
    }
  }

  public resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.bottomView = webviewView;
    this.bottomViewReady = false;
    webviewView.webview.options = {
      enableScripts: true,
      localResourceRoots: [vscode.Uri.file(path.join(this.context.extensionPath, "media"))],
    };
    webviewView.webview.html = this.getWebviewHtml(webviewView.webview);
    webviewView.webview.onDidReceiveMessage((msg) => void this.handleWebviewMessage(msg, "bottom"));
    webviewView.onDidChangeVisibility(() => {
      if (webviewView.visible) {
        this.postState();
        const active = vscode.window.activeTextEditor;
        if (active && this.isCppDoc(active.document) && !this.locked && this.uiMode === "LIVE_BUTTERFLY") {
          void this.resolveEditorCursor(active);
        }
      }
    });
    webviewView.onDidDispose(() => {
      this.bottomView = null;
      this.bottomViewReady = false;
    });
    this.postState();
  }

  public async toggleLiveRelation(): Promise<void> {
    if (this.sidePanel) {
      this.sidePanel.dispose();
      this.sidePanel = null;
      this.sidePanelReady = false;
      return;
    }
    if (this.bottomView?.visible) {
      await vscode.commands.executeCommand("workbench.action.closePanel");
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

  private async ensureViewVisible(): Promise<void> {
    if (this.isViewVisible()) {
      return;
    }
    if (this.sidePanel) {
      this.sidePanel.reveal(this.sidePanel.viewColumn ?? vscode.ViewColumn.Beside, true);
    } else if (this.bottomView) {
      await vscode.commands.executeCommand("flowsight.bottomRelationView.focus");
    } else {
      await this.openSideSplit();
    }
  }

  public async openSymbol(
    symbolId: string,
    openStudioMode = false,
    pushHistory = true
  ): Promise<void> {
    await this.ensureViewVisible();
    if (openStudioMode) {
      this.uiMode = "STUDIO";
      this.activeEntityKind = "FUNCTION";
      this.currentFocusId = symbolId;
      await this.loadStudioChain(symbolId);
    } else {
      this.uiMode = "LIVE_BUTTERFLY";
      await this.focusSymbol(symbolId, pushHistory);
    }
  }

  public async openStudioFromCurrent(): Promise<void> {
    const active = vscode.window.activeTextEditor;
    await this.ensureViewVisible();
    this.uiMode = "STUDIO";
    this.activeEntityKind = "FUNCTION";
    let targetId = this.currentFocusId;
    if (active && this.isCppDoc(active.document)) {
      try {
        const { pos, wordAtCursor } = extractCursorTarget(active);
        const res = await this.daemon.request<CursorResolveResponse>(
          "graph/resolveAtCursor",
          {
            filePath: active.document.uri.fsPath,
            line1Based: pos.line + 1,
            column0Based: pos.character,
            wordAtCursor,
          },
          5000
        );
        if (res?.focusSymbol?.id) {
          targetId = res.focusSymbol.id;
          this.currentFocusId = targetId;
        }
      } catch {
        // fall back to existing currentFocusId
      }
    }
    if (targetId) {
      await this.loadStudioChain(targetId);
    } else {
      this.postState();
      vscode.window.setStatusBarMessage(
        "FlowSight: 请先将光标放在 C/C++ 函数上，或从左侧特征入口选择目标",
        3500
      );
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
    return isCppDocument(doc);
  }

  private onActiveEditorChanged(editor: vscode.TextEditor | undefined): void {
    if (!editor || this.locked || this.uiMode !== "LIVE_BUTTERFLY") {
      return;
    }
    if (Date.now() < this.suppressFollowUntil) {
      return;
    }
    if (!this.isViewVisible()) {
      return;
    }
    if (!this.isCppDoc(editor.document)) {
      return;
    }
    const debounceMs = vscode.workspace
      .getConfiguration("flowsight")
      .get<number>("followCursorDebounceMs", 120);
    if (this.debounceTimer) {
      clearTimeout(this.debounceTimer);
    }
    this.debounceTimer = setTimeout(() => {
      void this.resolveEditorCursor(editor);
    }, debounceMs);
  }

  private onSelectionChanged(ev: vscode.TextEditorSelectionChangeEvent): void {
    if (this.locked || this.uiMode !== "LIVE_BUTTERFLY") {
      return;
    }
    if (Date.now() < this.suppressFollowUntil) {
      return;
    }
    if (!this.isViewVisible()) {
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

  private async resolveEditorCursor(
    editor: vscode.TextEditor,
    opts?: { force?: boolean }
  ): Promise<void> {
    const seq = ++this.cursorReqSeq;
    const { pos, wordAtCursor, qualifiedHint } = extractCursorTarget(editor);
    try {
      const res = await this.daemon.request<CursorResolveResponse>(
        "graph/resolveAtCursor",
        {
          filePath: editor.document.uri.fsPath,
          line1Based: pos.line + 1,
          column0Based: pos.character,
          wordAtCursor,
        },
        5000
      );
      if (seq !== this.cursorReqSeq) return;
      if (res?.entityKind === "GLOBAL_VAR" && res.globalVarInfo) {
        const changed =
          this.activeEntityKind !== "GLOBAL_VAR" ||
          this.globalVarInfo?.name !== res.globalVarInfo.name;
        this.activeEntityKind = "GLOBAL_VAR";
        this.globalVarInfo = res.globalVarInfo;
        this.typeLayoutInfo = null;
        this.currentEnclosingId = res.enclosingSymbol?.id ?? null;
        this.currentMatchedBy = res.matchedBy;
        if (changed) {
          this.pushHistoryEntry({
            kind: "GLOBAL_VAR",
            id: res.globalVarInfo.name,
            label: res.globalVarInfo.name,
          });
        }
        this.postState();
        return;
      }
      if (res?.entityKind === "TYPE_DEF" && res.typeLayoutInfo) {
        const changed =
          this.activeEntityKind !== "TYPE_DEF" ||
          this.typeLayoutInfo?.name !== res.typeLayoutInfo.name;
        this.activeEntityKind = "TYPE_DEF";
        this.typeLayoutInfo = res.typeLayoutInfo;
        this.globalVarInfo = null;
        this.currentEnclosingId = res.enclosingSymbol?.id ?? null;
        this.currentMatchedBy = res.matchedBy;
        if (changed) {
          this.pushHistoryEntry({
            kind: "TYPE_DEF",
            id: res.typeLayoutInfo.name,
            label: res.typeLayoutInfo.name,
          });
        }
        this.postState();
        return;
      }
      if (res?.focusSymbol) {
        this.rememberSymbolNodes([res.focusSymbol, res.enclosingSymbol]);
        this.activeEntityKind = "FUNCTION";
        this.globalVarInfo = null;
        this.typeLayoutInfo = null;
        let targetId = res.focusSymbol.id;
        if (res.focusSymbol.candidates && res.focusSymbol.candidates.length > 1) {
          const shouldQueryLsp =
            res.matchedBy === "CALL_SITE" || res.matchedBy === "SYMBOL_REF";
          const defLoc = shouldQueryLsp
            ? await queryLspDefinitionAtPosition(editor.document.uri, pos)
            : null;
          if (seq !== this.cursorReqSeq) return;
          if (defLoc || qualifiedHint) {
            const matchedCand = pickBestCandidateId(res.focusSymbol.candidates, {
              defFilePath: defLoc?.filePath,
              defLine1Based: defLoc?.line1Based,
              qualifiedHint,
              knownNodes: this.knownSymbolMeta,
            });
            if (matchedCand) {
              targetId = matchedCand;
            }
          }
        }
        this.currentEnclosingId = res.enclosingSymbol?.id ?? null;
        this.currentMatchedBy = res.matchedBy;
        if (opts?.force || targetId !== this.currentFocusId || !this.currentSlice) {
          this.upstreamDepth = 1;
          this.downstreamDepth = 2;
          await this.focusSymbol(targetId, targetId !== this.currentFocusId);
        } else {
          this.postState();
        }
      } else if (opts?.force) {
        this.postState();
        vscode.window.setStatusBarMessage(
          wordAtCursor
            ? `FlowSight: 未在索引中找到符号 "${wordAtCursor}" 的调用关系`
            : "FlowSight: 请将光标放到函数名、调用语句或变量上",
          3000
        );
      }
    } catch {
      // ignore transient resolution errors while indexing
    }
  }

  private async focusSymbol(symbolId: string, pushHistory: boolean): Promise<void> {
    const seq = ++this.focusReqSeq;
    const isNewFocus = symbolId !== this.currentFocusId;
    if (isNewFocus) {
      this.expandedUpstreamIds.clear();
      this.expandedDownstreamIds.clear();
      this.lastLspHints = null;
    }
    try {
      const cfg = vscode.workspace.getConfiguration("flowsight");
      const rawNoise = cfg.get<string[]>("noiseFilterPatterns", []);
      const preSliceNoise = this.hideNoiseEnabled ? rawNoise.filter((p) => p.trim().length > 0) : [];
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
          excludePatterns: preSliceNoise,
          excludeDirs: this.excludedDirs,
          excludeExternal: this.excludeExternal,
        },
        3000
      );
      if (seq !== this.focusReqSeq || !slice) return;

      this.rememberSymbolNodes([
        slice.center,
        ...slice.upstreamNodes,
        ...slice.downstreamNodes,
      ]);
      this.activeEntityKind = "FUNCTION";
      this.globalVarInfo = null;
      this.typeLayoutInfo = null;
      this.currentFocusId = symbolId;
      this.currentSlice = slice;

      if (pushHistory) {
        this.pushHistoryEntry({
          kind: "FUNCTION",
          id: symbolId,
          label: slice.center.qualifiedName || slice.center.name,
        });
      }

      this.postState();

      // Non-blocking optional LSP enrichment (single prepareCallHierarchy + subtypes)
      void this.tryEnrichWithLsp(slice, seq);
    } catch {
      // ignore missing symbol
    }
  }

  private async tryEnrichWithLsp(slice: ButterflySliceResponse, seq: number): Promise<void> {
    const [callRes, subtypeCalls] = await Promise.all([
      queryActiveLspAllCalls(slice.center),
      queryLspTypeSubtypes(slice.center),
    ]);
    if (seq !== this.focusReqSeq || this.currentFocusId !== slice.center.id) {
      return;
    }

    const wsRoots = (vscode.workspace.workspaceFolders ?? []).map((f) => f.uri.fsPath);
    const outMerge = mergeAndDeduplicateLspHints(
      slice.downstreamNodes,
      [...callRes.outgoing, ...subtypeCalls],
      wsRoots
    );
    const inMerge = mergeAndDeduplicateLspHints(
      slice.upstreamNodes,
      callRes.incoming,
      wsRoots
    );

    const lspOutgoingHints = outMerge.remainingHints as LspCallCandidate[];
    const lspIncomingHints = inMerge.remainingHints as LspCallCandidate[];

    this.lastLspHints = {
      centerSymbolId: slice.center.id,
      lspOutgoingHints,
      lspIncomingHints,
    };

    if (outMerge.enrichedCount > 0 || inMerge.enrichedCount > 0) {
      // Static external/headerless nodes were enriched with real jump targets: sync full slice + remaining hints
      this.postState();
    } else if (lspOutgoingHints.length > 0 || lspIncomingHints.length > 0) {
      this.postMessage({
        type: "LSP_HINTS",
        centerSymbolId: slice.center.id,
        lspOutgoingHints,
        lspIncomingHints,
      });
    }
  }

  private pushHistoryEntry(entry: HistoryEntryDto): void {
    const cur = this.history[this.historyIdx];
    if (cur && cur.kind === entry.kind && cur.id === entry.id) {
      return;
    }
    this.history = this.history.slice(0, this.historyIdx + 1);
    this.history.push(entry);
    if (this.history.length > 50) {
      this.history.shift();
    }
    this.historyIdx = this.history.length - 1;
  }

  private async navigateToHistoryEntry(entry: HistoryEntryDto): Promise<void> {
    if (entry.kind === "FUNCTION") {
      this.uiMode = "LIVE_BUTTERFLY";
      await this.focusSymbol(entry.id, false);
    } else if (entry.kind === "GLOBAL_VAR") {
      await this.inspectGlobalByName(entry.id, false);
    } else if (entry.kind === "TYPE_DEF") {
      await this.inspectTypeByName(entry.id, undefined, false);
    }
  }

  private async inspectGlobalByName(name: string, pushHist: boolean): Promise<void> {
    const seq = ++this.inspectReqSeq;
    try {
      const info = await this.daemon.request<GlobalVarInspectionDto>("graph/inspectGlobal", { name }, 2500);
      if (seq === this.inspectReqSeq && info) {
        if (this.uiMode === "STUDIO") {
          this.returnUiModeAfterInspect = "STUDIO";
          this.uiMode = "LIVE_BUTTERFLY";
        }
        this.activeEntityKind = "GLOBAL_VAR";
        this.globalVarInfo = info;
        this.typeLayoutInfo = null;
        if (pushHist) {
          this.pushHistoryEntry({ kind: "GLOBAL_VAR", id: info.name, label: info.name });
        }
        this.postState();
      }
    } catch {
      // ignore
    }
  }

  private async inspectTypeByName(
    name: string,
    archBits: number | undefined,
    pushHist: boolean
  ): Promise<void> {
    const seq = ++this.inspectReqSeq;
    try {
      const info = await this.daemon.request<TypeLayoutDto>(
        "graph/inspectType",
        { name, archBits: archBits && archBits > 0 ? archBits : undefined },
        2500
      );
      if (seq === this.inspectReqSeq && info) {
        if (this.uiMode === "STUDIO") {
          this.returnUiModeAfterInspect = "STUDIO";
          this.uiMode = "LIVE_BUTTERFLY";
        }
        this.activeEntityKind = "TYPE_DEF";
        this.typeLayoutInfo = info;
        this.globalVarInfo = null;
        if (pushHist) {
          this.pushHistoryEntry({ kind: "TYPE_DEF", id: info.name, label: info.name });
        }
        this.postState();
      }
    } catch {
      // ignore
    }
  }

  private async loadStudioChain(rootSymbolId: string): Promise<void> {
    const seq = ++this.studioReqSeq;
    try {
      const chain = await this.daemon.request<FeatureChainResponse>(
        "studio/getFeatureChain",
        {
          rootSymbolId,
          maxDepth: 6,
          layerOverrides: this.studioLayerOverrides,
          suText: this.studioSuText || undefined,
          budgetStackBytes: this.studioBudgetOverride ?? undefined,
        },
        6000
      );
      if (seq !== this.studioReqSeq) return;
      this.studioChain = chain;
      this.currentFocusId = rootSymbolId;
      this.postState();
    } catch (err) {
      if (seq === this.studioReqSeq) {
        vscode.window.showErrorMessage(`FlowSight 生成全景链路失败: ${String(err)}`);
      }
    }
  }

  private async handleWebviewMessage(
    msg: Record<string, unknown>,
    source: "side" | "bottom" = "side"
  ): Promise<void> {
    const type = msg.type;
    if (type === "RELOAD_WINDOW") {
      await vscode.commands.executeCommand("workbench.action.reloadWindow");
      return;
    }
    if (type === "WEBVIEW_READY") {
      if (source === "side") this.sidePanelReady = true;
      else this.bottomViewReady = true;
      this.postState();
      if (this.pendingPresetPath) {
        const preset = this.pendingPresetPath;
        this.pendingPresetPath = null;
        this.postMessage({ type: "PRESET_PATH_ENDPOINT", role: preset.role, symbol: preset.symbol });
      }
      if (!this.currentSlice && !this.locked && this.uiMode === "LIVE_BUTTERFLY") {
        const active = vscode.window.activeTextEditor;
        if (active && this.isCppDoc(active.document)) {
          void this.resolveEditorCursor(active);
        }
      }
      return;
    }
    if (type === "JUMP_TO_SOURCE") {
      const absPath = String(msg.absPath || "");
      const line = Number(msg.line || 1);
      const cond = typeof msg.conditionHint === "string" ? msg.conditionHint : undefined;
      const symbolName = typeof msg.symbolName === "string" ? msg.symbolName : undefined;
      const preserveFocus = Boolean(msg.preserveFocus);
      // Suppress cursor-follow feedback loop both before AND after async file open so slow opens never hijack focus!
      this.suppressFollowUntil = Date.now() + 900;
      await this.editorSync.jumpAndFlash(absPath, line, cond, preserveFocus, symbolName);
      this.suppressFollowUntil = Date.now() + 900;
      return;
    }
    if (type === "UPDATE_PINS") {
      if (Array.isArray(msg.pins)) {
        this.pinnedSymbols = (msg.pins as PinnedSymbolDto[]).slice(-10);
        await this.context.workspaceState.update(PINS_STORAGE_KEY, this.pinnedSymbols);
        this.postState();
      }
      return;
    }
    if (type === "REQUEST_REINDEX") {
      await vscode.commands.executeCommand("flowsight.reindex");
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
    if (type === "OPEN_IN_STUDIO") {
      const sid = String(msg.symbolId || this.currentFocusId || "");
      if (sid) {
        await this.openSymbol(sid, true, true);
      }
      return;
    }
    if (type === "RETURN_TO_FUNCTION") {
      this.activeEntityKind = "FUNCTION";
      this.globalVarInfo = null;
      this.typeLayoutInfo = null;
      if (this.returnUiModeAfterInspect === "STUDIO" && this.studioChain) {
        this.uiMode = "STUDIO";
        this.returnUiModeAfterInspect = null;
        this.postState();
        return;
      }
      this.returnUiModeAfterInspect = null;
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
        await this.inspectGlobalByName(name, true);
      }
      return;
    }
    if (type === "INSPECT_TYPE") {
      const name = String(msg.name || "");
      const archBits = typeof msg.archBits === "number" ? msg.archBits : undefined;
      const pushHist =
        msg.pushHistory !== undefined
          ? Boolean(msg.pushHistory)
          : name !== this.typeLayoutInfo?.name || this.activeEntityKind !== "TYPE_DEF";
      if (name) {
        await this.inspectTypeByName(name, archBits, pushHist);
      }
      return;
    }
    if (type === "SHOW_OUTPUT") {
      this.daemon.showOutput();
      return;
    }
    if (type === "OPEN_SEARCH_PICKER") {
      await vscode.commands.executeCommand("flowsight.searchSymbol");
      return;
    }
    if (type === "COPY_TEXT") {
      const text = String(msg.text || "");
      const label = String(msg.label || "内容");
      if (text) {
        await vscode.env.clipboard.writeText(text);
        vscode.window.setStatusBarMessage(`FlowSight: 已复制${label}到剪贴板`, 2500);
      }
      return;
    }
    if (type === "SET_SLICE_FILTERS") {
      if (typeof msg.hideNoise === "boolean") this.hideNoiseEnabled = msg.hideNoise;
      if (typeof msg.excludeExternal === "boolean") this.excludeExternal = msg.excludeExternal;
      if (Array.isArray(msg.excludedDirs)) {
        this.excludedDirs = (msg.excludedDirs as unknown[]).map((x) => String(x)).filter(Boolean);
        await this.context.workspaceState.update(EXCLUDED_DIRS_STORAGE_KEY, this.excludedDirs);
      }
      if (this.currentFocusId) {
        await this.focusSymbol(this.currentFocusId, false);
      } else {
        this.postState();
      }
      return;
    }
    if (type === "ADD_EXCLUDED_DIR") {
      const dir = String(msg.dir || "").trim().replace(/\\/g, "/");
      if (dir && !this.excludedDirs.includes(dir)) {
        this.excludedDirs = [...this.excludedDirs, dir];
        await this.context.workspaceState.update(EXCLUDED_DIRS_STORAGE_KEY, this.excludedDirs);
        if (this.currentFocusId) {
          await this.focusSymbol(this.currentFocusId, false);
        } else {
          this.postState();
        }
        vscode.window.setStatusBarMessage(`FlowSight: 已屏蔽目录 ${dir}`, 2500);
      }
      return;
    }
    if (type === "EXPORT_PNG") {
      const dataUrl = String(msg.dataUrl || "");
      const defaultName = String(msg.fileName || "flowsight-graph.png");
      const base64 = dataUrl.replace(/^data:image\/png;base64,/, "");
      if (base64) {
        try {
          const uri = await vscode.window.showSaveDialog({
            defaultUri: vscode.Uri.file(
              path.join(
                vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? "",
                defaultName
              )
            ),
            filters: { "PNG Image": ["png"] },
          });
          if (uri) {
            fs.writeFileSync(uri.fsPath, Buffer.from(base64, "base64"));
            vscode.window.showInformationMessage(`FlowSight: 已保存高清 PNG 架构图至 ${uri.fsPath}`);
          }
        } catch (err) {
          vscode.window.showErrorMessage(`保存 PNG 失败: ${String(err)}`);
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
      const maxHops = Math.max(2, Math.min(20, Number(msg.maxHops || 12)));
      if (fromSymbolId && toSymbolId) {
        const seq = ++this.pathReqSeq;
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
          if (seq === this.pathReqSeq) {
            this.postMessage({ type: "PATH_FINDER_RESULT", payload: res });
          }
        } catch (err) {
          if (seq === this.pathReqSeq) {
            this.postMessage({ type: "PATH_FINDER_ERROR", message: String(err) });
          }
        }
      }
      return;
    }
    if (type === "SEARCH_SYMBOLS_FOR_WEBVIEW") {
      const query = String(msg.query || "");
      const slot = String(msg.slot || "target");
      const seq = ++this.searchReqSeq;
      try {
        const res = await this.daemon.request<{ symbols: SymbolNodeDto[] }>(
          "workspace/searchSymbols",
          { query, limit: 25 },
          2000
        );
        if (seq === this.searchReqSeq) {
          this.postMessage({
            type: "SYMBOL_SEARCH_RESULT",
            slot,
            symbols: res?.symbols ?? [],
          });
        }
      } catch {
        if (seq === this.searchReqSeq) {
          this.postMessage({ type: "SYMBOL_SEARCH_RESULT", slot, symbols: [] });
        }
      }
      return;
    }
    if (type === "ADD_NOISE_FILTER") {
      const name = String(msg.name || "").trim();
      if (name) {
        try {
          const cfg = vscode.workspace.getConfiguration("flowsight");
          const cur = cfg.get<string[]>("noiseFilterPatterns", []);
          const escaped = `^${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}$`;
          if (!cur.includes(escaped) && !cur.includes(name)) {
            const target = vscode.workspace.workspaceFolders?.length
              ? vscode.ConfigurationTarget.Workspace
              : vscode.ConfigurationTarget.Global;
            await cfg.update("noiseFilterPatterns", [...cur, escaped], target);
            if (this.currentFocusId && this.activeEntityKind === "FUNCTION") {
              await this.focusSymbol(this.currentFocusId, false);
            } else {
              this.postState();
            }
            vscode.window.setStatusBarMessage(`FlowSight: 已将 ${name}() 加入噪点过滤列表`, 2500);
          }
        } catch (err) {
          vscode.window.showErrorMessage(`更新噪点过滤失败: ${String(err)}`);
        }
      }
      return;
    }
    if (type === "REMOVE_NOISE_FILTER") {
      const pat = String(msg.pattern || "").trim();
      if (pat) {
        try {
          const cfg = vscode.workspace.getConfiguration("flowsight");
          const cur = cfg.get<string[]>("noiseFilterPatterns", []);
          const next = cur.filter((p) => p !== pat);
          const target = vscode.workspace.workspaceFolders?.length
            ? vscode.ConfigurationTarget.Workspace
            : vscode.ConfigurationTarget.Global;
          await cfg.update("noiseFilterPatterns", next, target);
          if (this.currentFocusId && this.activeEntityKind === "FUNCTION") {
            await this.focusSymbol(this.currentFocusId, false);
          } else {
            this.postState();
          }
        } catch (err) {
          vscode.window.showErrorMessage(`移除噪点规则失败: ${String(err)}`);
        }
      }
      return;
    }
    if (type === "EXPORT_MERMAID") {
      const content = String(msg.content || "");
      if (content) {
        try {
          await vscode.env.clipboard.writeText(content);
          const doc = await vscode.workspace.openTextDocument({
            language: "markdown",
            content,
          });
          const col = vscode.window.activeTextEditor?.viewColumn ?? vscode.ViewColumn.One;
          await vscode.window.showTextDocument(doc, { viewColumn: col });
          vscode.window.showInformationMessage("FlowSight: 已导出 Mermaid 架构图并复制到剪贴板。");
        } catch (err) {
          vscode.window.showErrorMessage(`导出 Mermaid 失败: ${String(err)}`);
        }
      }
      return;
    }
    if (type === "EXPORT_SVG") {
      const svgContent = String(msg.svgContent || "");
      const defaultName = String(msg.fileName || "flowsight-graph.svg");
      if (svgContent) {
        try {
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
        } catch (err) {
          vscode.window.showErrorMessage(`保存 SVG 失败: ${String(err)}`);
        }
      }
      return;
    }
    if (type === "EXPAND_DIRECTION") {
      const dir = msg.direction;
      const delta = typeof msg.delta === "number" ? msg.delta : 1;
      if (dir === "UPSTREAM") {
        this.upstreamDepth = Math.max(1, Math.min(5, this.upstreamDepth + delta));
      }
      if (dir === "DOWNSTREAM") {
        this.downstreamDepth = Math.max(1, Math.min(6, this.downstreamDepth + delta));
      }
      if (dir === "RESET") {
        this.upstreamDepth = 1;
        this.downstreamDepth = 2;
        this.expandedUpstreamIds.clear();
        this.expandedDownstreamIds.clear();
      }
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
        await this.navigateToHistoryEntry(this.history[this.historyIdx]);
      }
      return;
    }
    if (type === "HISTORY_FORWARD") {
      if (this.historyIdx + 1 < this.history.length) {
        this.historyIdx++;
        await this.navigateToHistoryEntry(this.history[this.historyIdx]);
      }
      return;
    }
    if (type === "NAVIGATE_HISTORY_INDEX") {
      const relIdx = Number(msg.index);
      const realIdx = this.lastHistoryWindowStart + relIdx;
      if (Number.isInteger(relIdx) && realIdx >= 0 && realIdx < this.history.length) {
        this.historyIdx = realIdx;
        await this.navigateToHistoryEntry(this.history[this.historyIdx]);
      }
      return;
    }
    if (type === "SET_UI_MODE") {
      const mode = msg.mode === "STUDIO" ? "STUDIO" : "LIVE_BUTTERFLY";
      const targetSid = typeof msg.symbolId === "string" && msg.symbolId ? msg.symbolId : this.currentFocusId;
      this.uiMode = mode;
      if (mode === "STUDIO" && targetSid) {
        this.currentFocusId = targetSid;
        await this.loadStudioChain(targetSid);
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
        await this.context.workspaceState.update(STUDIO_LAYERS_STORAGE_KEY, this.studioLayerOverrides);
        if (this.studioChain) {
          await this.loadStudioChain(this.studioChain.rootSymbolId);
        }
      }
      return;
    }
    if (type === "SET_BATCH_LAYER_OVERRIDE") {
      const nodeIds = Array.isArray(msg.nodeIds) ? (msg.nodeIds as string[]) : [];
      const layer = msg.layer as ArchLayer;
      if (nodeIds.length > 0 && layer) {
        for (const nid of nodeIds) {
          this.studioLayerOverrides[nid] = layer;
        }
        await this.context.workspaceState.update(STUDIO_LAYERS_STORAGE_KEY, this.studioLayerOverrides);
        if (this.studioChain) {
          await this.loadStudioChain(this.studioChain.rootSymbolId);
        }
      }
      return;
    }
    if (type === "RESET_LAYER_OVERRIDES") {
      this.studioLayerOverrides = {};
      await this.context.workspaceState.update(STUDIO_LAYERS_STORAGE_KEY, this.studioLayerOverrides);
      if (this.studioChain) {
        await this.loadStudioChain(this.studioChain.rootSymbolId);
      }
      return;
    }
    if (type === "SAVE_STUDIO_POSITIONS") {
      const rootId = String(msg.rootSymbolId || "");
      const positions = msg.positions as Record<string, { x: number; y: number }> | undefined;
      if (rootId && positions && typeof positions === "object") {
        this.studioManualPositions[rootId] = positions;
        await this.context.workspaceState.update(
          STUDIO_POSITIONS_STORAGE_KEY,
          this.studioManualPositions
        );
      }
      return;
    }
    if (type === "RESET_STUDIO_POSITIONS") {
      const rootId = String(msg.rootSymbolId || "");
      if (rootId) {
        delete this.studioManualPositions[rootId];
        await this.context.workspaceState.update(
          STUDIO_POSITIONS_STORAGE_KEY,
          this.studioManualPositions
        );
        this.postState();
      }
      return;
    }
    if (type === "SET_STACK_BUDGET") {
      const val = Number(msg.budgetBytes || 0);
      this.studioBudgetOverride = val > 0 ? Math.round(val) : null;
      await this.context.workspaceState.update(STUDIO_BUDGET_STORAGE_KEY, this.studioBudgetOverride);
      if (this.studioChain) {
        await this.loadStudioChain(this.studioChain.rootSymbolId);
      } else {
        this.postState();
      }
      return;
    }
    if (type === "PICK_SU_FILE") {
      const uris = await vscode.window.showOpenDialog({
        canSelectFiles: true,
        canSelectMany: true,
        openLabel: "加载 .su / .htm 栈报告",
        filters: { "Stack Reports": ["su", "htm", "html", "txt"] },
      });
      if (uris && uris.length > 0) {
        const chunks: string[] = [];
        for (const u of uris) {
          try {
            chunks.push(fs.readFileSync(u.fsPath, "utf8"));
          } catch {
            // ignore
          }
        }
        this.studioSuText = chunks.join("\n");
        if (this.studioChain) {
          await this.loadStudioChain(this.studioChain.rootSymbolId);
        } else {
          this.postState();
        }
      }
      return;
    }
    if (type === "PREVIEW_PORTING_CHECKLIST") {
      const rootId = this.studioChain?.rootSymbolId || this.currentFocusId;
      if (!rootId) return;
      try {
        const bundle = await this.daemon.request<PortingBundleResponse>("porting/generateBundle", {
          rootSymbolId: rootId,
          layerOverrides: this.studioLayerOverrides,
        });
        const doc = await vscode.workspace.openTextDocument({
          language: "markdown",
          content: bundle.portingChecklistMd,
        });
        const col = vscode.window.activeTextEditor?.viewColumn ?? vscode.ViewColumn.One;
        await vscode.window.showTextDocument(doc, { viewColumn: col });
      } catch (err) {
        vscode.window.showErrorMessage(`预览移植清单失败: ${String(err)}`);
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
      try {
        const bundle = await this.daemon.request<PortingBundleResponse>("porting/generateBundle", {
          rootSymbolId: rootId,
          layerOverrides: this.studioLayerOverrides,
        });
        const lang = bundle.adapterFileName.endsWith(".cpp") ? "cpp" : "c";
        const doc = await vscode.workspace.openTextDocument({
          language: lang,
          content: bundle.adapterCode,
        });
        const col = vscode.window.activeTextEditor?.viewColumn ?? vscode.ViewColumn.One;
        await vscode.window.showTextDocument(doc, { viewColumn: col });
      } catch (err) {
        vscode.window.showErrorMessage(`生成移植桩失败: ${String(err)}`);
      }
      return;
    }
    if (type === "COPY_AI_PROMPT") {
      const rootId = this.studioChain?.rootSymbolId || this.currentFocusId;
      if (!rootId) return;
      try {
        const bundle = await this.daemon.request<PortingBundleResponse>("porting/generateBundle", {
          rootSymbolId: rootId,
          layerOverrides: this.studioLayerOverrides,
        });
        await vscode.env.clipboard.writeText(bundle.aiPromptText);
        vscode.window.showInformationMessage("FlowSight: 已复制结构化 AI 深度移植与分析 Prompt 到剪贴板！");
      } catch (err) {
        vscode.window.showErrorMessage(`复制 AI Prompt 失败: ${String(err)}`);
      }
      return;
    }
    if (type === "EXPORT_PORTING_BUNDLE") {
      await this.exportCurrentPortingBundle();
    }
  }

  public openPathFinderWithSymbol(role: "start" | "end", symbol: { id: string; name: string }): void {
    const useBottom = Boolean(this.bottomView?.visible && !this.sidePanel);
    const ensureOpen = useBottom ? Promise.resolve() : this.openSideSplit();
    void ensureOpen.then(() => {
      this.uiMode = "LIVE_BUTTERFLY";
      this.activeEntityKind = "FUNCTION";
      this.postState();
      const targetReady = useBottom ? this.bottomViewReady : this.sidePanelReady;
      if (targetReady) {
        this.postMessage({ type: "PRESET_PATH_ENDPOINT", role, symbol });
      } else {
        this.pendingPresetPath = { role, symbol };
      }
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
    // Window history around active `historyIdx` (up to 12 items) and track `lastHistoryWindowStart`
    const histWinSize = 12;
    const histStart =
      this.history.length > histWinSize
        ? Math.max(0, Math.min(this.history.length - histWinSize, this.historyIdx - 6))
        : 0;
    this.lastHistoryWindowStart = histStart;
    const historyWindow = this.history.slice(histStart, histStart + histWinSize);
    const historyRelIndex = Math.max(0, this.historyIdx - histStart);

    const buildPayload = (isBottom: boolean) => ({
      type: "STATE_SYNC",
      payload: {
        uiMode: this.uiMode,
        locked: this.locked,
        canGoBack: this.historyIdx > 0,
        canGoForward: this.historyIdx + 1 < this.history.length,
        historyEntries: historyWindow,
        historyIndex: historyRelIndex,
        returnUiModeAfterInspect: this.returnUiModeAfterInspect,
        includeBindEdges: this.includeBindEdges,
        upstreamDepth: this.upstreamDepth,
        downstreamDepth: this.downstreamDepth,
        enclosingSymbolId: this.currentEnclosingId,
        matchedBy: this.currentMatchedBy,
        activeEntityKind: this.activeEntityKind,
        globalVarInfo: this.globalVarInfo,
        typeLayoutInfo: this.typeLayoutInfo,
        butterfly: this.currentSlice,
        studio: this.studioChain,
        studioSuText: this.studioSuText,
        studioBudgetOverride: this.studioBudgetOverride,
        studioManualPositions:
          this.studioChain ? this.studioManualPositions[this.studioChain.rootSymbolId] ?? {} : {},
        readyInfo: this.readyInfo,
        progressInfo: this.progressInfo,
        errorMessage: this.errorMessage,
        pinnedSymbols: this.pinnedSymbols,
        lspHints:
          this.lastLspHints && this.lastLspHints.centerSymbolId === this.currentSlice?.center.id
            ? this.lastLspHints
            : null,
        isBottomDocked: isBottom,
        expandedUpstreamIds: Array.from(this.expandedUpstreamIds),
        expandedDownstreamIds: Array.from(this.expandedDownstreamIds),
        noisePatterns,
        hideNoiseByDefault: this.hideNoiseEnabled,
        excludeExternal: this.excludeExternal,
        excludedDirs: this.excludedDirs,
      },
    });
    if (this.sidePanel) {
      void this.sidePanel.webview.postMessage(buildPayload(false));
    }
    if (this.bottomView) {
      void this.bottomView.webview.postMessage(buildPayload(true));
    }
  }

  private postMessage(data: unknown): void {
    // Deliver to every visible webview so a background sidePanel never freezes an active bottomView
    let sent = false;
    if (this.sidePanel?.visible) {
      void this.sidePanel.webview.postMessage(data);
      sent = true;
    }
    if (this.bottomView?.visible) {
      void this.bottomView.webview.postMessage(data);
      sent = true;
    }
    if (!sent) {
      if (this.sidePanel) {
        void this.sidePanel.webview.postMessage(data);
      } else if (this.bottomView) {
        void this.bottomView.webview.postMessage(data);
      }
    }
  }

  private getWebviewHtml(webview: vscode.Webview): string {
    const mediaDir = path.join(this.context.extensionPath, "media");
    const indexJs = path.join(mediaDir, "assets", "index.js");
    const indexCss = path.join(mediaDir, "assets", "index.css");
    const nonce = getNonce();

    if (!fs.existsSync(indexJs)) {
      if (isExtensionUpgradedOrReplaced(this.context.extensionPath)) {
        return `<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-${nonce}';" />
  <title>FlowSight</title>
  <style>
    body {
      margin: 0;
      min-height: 100vh;
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 24px;
      box-sizing: border-box;
      background: var(--vscode-editor-background, #0f172a);
      color: var(--vscode-editor-foreground, #e2e8f0);
      font-family: var(--vscode-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
    }
    .card {
      max-width: 400px;
      width: 100%;
      padding: 24px;
      border-radius: 10px;
      border: 1px solid var(--vscode-panel-border, rgba(148, 163, 184, 0.25));
      background: var(--vscode-sideBar-background, rgba(15, 23, 42, 0.6));
      text-align: center;
    }
    .badge {
      display: inline-block;
      padding: 3px 10px;
      border-radius: 999px;
      font-size: 11px;
      font-weight: 600;
      margin-bottom: 12px;
      background: rgba(56, 189, 248, 0.14);
      color: var(--vscode-textLink-foreground, #38bdf8);
    }
    h3 {
      margin: 0 0 8px;
      font-size: 16px;
      font-weight: 600;
    }
    p {
      margin: 0 0 18px;
      font-size: 13px;
      line-height: 1.55;
      color: var(--vscode-descriptionForeground, #94a3b8);
    }
    button {
      cursor: pointer;
      border: none;
      border-radius: 6px;
      padding: 8px 18px;
      font-size: 13px;
      font-weight: 500;
      background: var(--vscode-button-background, #0284c7);
      color: var(--vscode-button-foreground, #ffffff);
    }
    button:hover {
      background: var(--vscode-button-hoverBackground, #0369a1);
    }
  </style>
</head>
<body>
  <div class="card">
    <div class="badge">Extension Updated</div>
    <h3>FlowSight 已更新到新版本</h3>
    <p>请重新加载窗口以启用新版界面与分析引擎。</p>
    <button id="reload-btn" type="button">重新加载窗口 (Reload Window)</button>
  </div>
  <script nonce="${nonce}">
    const vscode = acquireVsCodeApi();
    document.getElementById("reload-btn")?.addEventListener("click", () => {
      vscode.postMessage({ type: "RELOAD_WINDOW" });
    });
  </script>
</body>
</html>`;
      }

      return `<!DOCTYPE html>
      <html><body style="background:var(--vscode-editor-background,#111);color:var(--vscode-editor-foreground,#ddd);font-family:var(--vscode-font-family,sans-serif);padding:24px">
        <h3>FlowSight Webview Assets Not Built</h3>
        <p>Run <code>npm run build:webview</code> to bundle webview-ui into <code>extension/media</code>.</p>
      </body></html>`;
    }

    const scriptUri = webview.asWebviewUri(vscode.Uri.file(indexJs));
    const styleUri = fs.existsSync(indexCss)
      ? webview.asWebviewUri(vscode.Uri.file(indexCss))
      : null;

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
