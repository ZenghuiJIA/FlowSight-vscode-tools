import React, { useEffect, useRef, useState } from "react";
import "@xyflow/react/dist/style.css";
import { AlertTriangle, RefreshCw, Terminal } from "lucide-react";
import {
  HostStatePayload,
  LspHintItem,
  PathFinderResponse,
  SymbolNodeDto,
} from "./types";
import { postToHost } from "./vscodeApi";
import { LiveButterflyView } from "./components/relation/LiveButterflyView";
import { GlobalVarPanel } from "./components/relation/GlobalVarPanel";
import { TypeLayoutPanel } from "./components/relation/TypeLayoutPanel";
import { StudioView } from "./components/studio/StudioView";

const INITIAL_STATE: HostStatePayload = {
  uiMode: "LIVE_BUTTERFLY",
  locked: false,
  canGoBack: false,
  canGoForward: false,
  includeBindEdges: true,
  upstreamDepth: 1,
  downstreamDepth: 2,
  enclosingSymbolId: null,
  matchedBy: "",
  butterfly: null,
  studio: null,
  studioSuText: "",
  readyInfo: null,
  progressInfo: null,
  errorMessage: null,
  pinnedSymbols: [],
  lspHints: null,
  isBottomDocked: false,
  expandedUpstreamIds: [],
  expandedDownstreamIds: [],
  noisePatterns: [],
  hideNoiseByDefault: true,
};

export function App() {
  const [state, setState] = useState<HostStatePayload>(INITIAL_STATE);
  const [lspOutgoingHints, setLspOutgoingHints] = useState<LspHintItem[]>([]);
  const [lspIncomingHints, setLspIncomingHints] = useState<LspHintItem[]>([]);
  const [pathFinderResult, setPathFinderResult] = useState<PathFinderResponse | null>(null);
  const [pathFinderError, setPathFinderError] = useState<string | null>(null);
  const [symbolSearchResults, setSymbolSearchResults] = useState<{
    slot: string;
    symbols: SymbolNodeDto[];
  }>({ slot: "target", symbols: [] });
  const [presetPathEndpoint, setPresetPathEndpoint] = useState<{
    role: "start" | "end";
    symbol: { id: string; name: string };
    seq: number;
  } | null>(null);
  const centerIdRef = useRef<string | null>(null);

  useEffect(() => {
    const onMsg = (ev: MessageEvent) => {
      const msg = ev.data;
      if (!msg || typeof msg !== "object") return;
      if (msg.type === "STATE_SYNC" && msg.payload) {
        const next = msg.payload as HostStatePayload;
        const nextCenterId = next.butterfly?.center?.id ?? null;
        setState(next);
        if (next.lspHints && next.lspHints.centerSymbolId === nextCenterId) {
          setLspOutgoingHints(next.lspHints.lspOutgoingHints ?? []);
          setLspIncomingHints(next.lspHints.lspIncomingHints ?? []);
        } else if (nextCenterId !== centerIdRef.current) {
          setLspOutgoingHints([]);
          setLspIncomingHints([]);
        }
        centerIdRef.current = nextCenterId;
      } else if (msg.type === "LSP_HINTS") {
        if (msg.centerSymbolId && centerIdRef.current && msg.centerSymbolId !== centerIdRef.current) {
          return;
        }
        if (Array.isArray(msg.lspOutgoingHints)) {
          setLspOutgoingHints(msg.lspOutgoingHints as LspHintItem[]);
        }
        if (Array.isArray(msg.lspIncomingHints)) {
          setLspIncomingHints(msg.lspIncomingHints as LspHintItem[]);
        }
      } else if (msg.type === "PATH_FINDER_RESULT") {
        setPathFinderError(null);
        setPathFinderResult(msg.payload as PathFinderResponse);
      } else if (msg.type === "PATH_FINDER_ERROR") {
        setPathFinderResult(null);
        setPathFinderError(String(msg.message || "路径查询失败"));
      } else if (msg.type === "SYMBOL_SEARCH_RESULT") {
        setSymbolSearchResults({
          slot: String(msg.slot || "target"),
          symbols: Array.isArray(msg.symbols) ? (msg.symbols as SymbolNodeDto[]) : [],
        });
      } else if (msg.type === "PRESET_PATH_ENDPOINT" && msg.symbol) {
        setPresetPathEndpoint({
          role: msg.role === "start" ? "start" : "end",
          symbol: msg.symbol as { id: string; name: string },
          seq: Date.now(),
        });
      }
    };
    window.addEventListener("message", onMsg);
    postToHost({ type: "WEBVIEW_READY" });
    return () => window.removeEventListener("message", onMsg);
  }, []);

  useEffect(() => {
    const onGlobalKey = (e: KeyboardEvent) => {
      if (e.altKey && e.key === "ArrowLeft") {
        e.preventDefault();
        postToHost({ type: "HISTORY_BACK" });
      } else if (e.altKey && e.key === "ArrowRight") {
        e.preventDefault();
        postToHost({ type: "HISTORY_FORWARD" });
      }
    };
    window.addEventListener("keydown", onGlobalKey);
    return () => window.removeEventListener("keydown", onGlobalKey);
  }, []);

  const showStudio = state.uiMode === "STUDIO";
  const showGlobal = !showStudio && state.activeEntityKind === "GLOBAL_VAR" && Boolean(state.globalVarInfo);
  const showType = !showStudio && state.activeEntityKind === "TYPE_DEF" && Boolean(state.typeLayoutInfo);
  const showButterfly = !showStudio && !showGlobal && !showType;

  return (
    <div className="flex h-full w-full flex-col overflow-hidden bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      {state.progressInfo && (
        <div className="shrink-0 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-1.5">
          <div className="flex items-center justify-between gap-2 text-[10px]">
            <span className="truncate font-semibold text-[var(--fs-accent-text)]">
              {state.progressInfo.stage || "正在构建索引..."}
            </span>
            <span className="shrink-0 font-mono text-[var(--fs-muted)]">
              {state.progressInfo.percent}%
              {state.progressInfo.totalFiles > 0
                ? ` (${state.progressInfo.indexedFiles}/${state.progressInfo.totalFiles})`
                : ""}
            </span>
          </div>
          {state.progressInfo.detail && (
            <div className="mt-0.5 truncate font-mono text-[9px] text-[var(--fs-muted)]">
              {state.progressInfo.detail}
            </div>
          )}
          <div className="mt-1 h-1 w-full overflow-hidden rounded-full bg-[var(--fs-chip-bg)]">
            <div
              className="h-full rounded-full bg-sky-500 transition-all duration-200"
              style={{ width: `${Math.max(4, Math.min(100, state.progressInfo.percent))}%` }}
            />
          </div>
        </div>
      )}

      {state.errorMessage && (
        <div className="flex shrink-0 items-center justify-between gap-2 border-b border-red-500/40 bg-red-500/10 px-3 py-1.5 text-[11px] text-[var(--fs-danger-fg)]">
          <div className="flex min-w-0 items-center gap-1.5">
            <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
            <span className="truncate" title={state.errorMessage}>
              FlowSight 后台服务异常: {state.errorMessage}
            </span>
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => postToHost({ type: "SHOW_OUTPUT" })}
              className="flex items-center gap-1 rounded border border-red-400/30 bg-[var(--fs-panel)] px-2 py-0.5 text-[10px] hover:bg-red-500/15"
              title="查看 FlowSight Rust 后台日志"
            >
              <Terminal className="h-3 w-3" />
              日志
            </button>
            <button
              type="button"
              onClick={() => postToHost({ type: "REQUEST_REINDEX" })}
              className="flex items-center gap-1 rounded border border-red-400/40 bg-red-500/20 px-2 py-0.5 text-[10px] font-semibold hover:bg-red-500/30"
            >
              <RefreshCw className="h-3 w-3" />
              重试
            </button>
          </div>
        </div>
      )}

      <div className={showButterfly ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
        <LiveButterflyView
          state={state}
          isVisible={showButterfly}
          lspOutgoingHints={lspOutgoingHints}
          lspIncomingHints={lspIncomingHints}
          pathFinderResult={pathFinderResult}
          pathFinderError={pathFinderError}
          symbolSearchResults={symbolSearchResults}
          presetPathEndpoint={presetPathEndpoint}
          onClearPathResult={() => {
            setPathFinderResult(null);
            setPathFinderError(null);
          }}
        />
      </div>

      {state.studio && (
        <div className={showStudio ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
          <StudioView state={state} isVisible={showStudio} />
        </div>
      )}
      {showStudio && !state.studio && (
        <div className="flex min-h-0 flex-1 flex-col">
          <StudioView state={state} isVisible={showStudio} />
        </div>
      )}

      {showGlobal && state.globalVarInfo && (
        <div className="flex min-h-0 flex-1 flex-col">
          <GlobalVarPanel
            info={state.globalVarInfo}
            locked={state.locked}
            canGoBack={state.canGoBack}
            canGoForward={state.canGoForward}
            returnLabel={state.returnUiModeAfterInspect === "STUDIO" ? "返回全景 Studio" : "返回函数调用图"}
            canReturnToFunction={Boolean(state.butterfly || state.enclosingSymbolId || state.studio)}
          />
        </div>
      )}

      {showType && state.typeLayoutInfo && (
        <div className="flex min-h-0 flex-1 flex-col">
          <TypeLayoutPanel
            info={state.typeLayoutInfo}
            locked={state.locked}
            canGoBack={state.canGoBack}
            canGoForward={state.canGoForward}
            returnLabel={state.returnUiModeAfterInspect === "STUDIO" ? "返回全景 Studio" : "返回函数调用图"}
            canReturnToFunction={Boolean(state.butterfly || state.enclosingSymbolId || state.studio)}
          />
        </div>
      )}
    </div>
  );
}

export default App;
