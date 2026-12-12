import React, { useEffect, useState } from "react";
import "@xyflow/react/dist/style.css";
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
  enclosingSymbolId: null,
  matchedBy: "",
  butterfly: null,
  studio: null,
  readyInfo: null,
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

  useEffect(() => {
    const onMsg = (ev: MessageEvent) => {
      const msg = ev.data;
      if (!msg || typeof msg !== "object") return;
      if (msg.type === "STATE_SYNC" && msg.payload) {
        setState(msg.payload as HostStatePayload);
        setLspOutgoingHints([]);
        setLspIncomingHints([]);
      } else if (msg.type === "LSP_HINTS") {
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

  if (state.uiMode === "STUDIO") {
    return <StudioView state={state} />;
  }

  if (state.activeEntityKind === "GLOBAL_VAR" && state.globalVarInfo) {
    return (
      <GlobalVarPanel
        info={state.globalVarInfo}
        canReturnToFunction={Boolean(state.butterfly || state.enclosingSymbolId)}
      />
    );
  }

  if (state.activeEntityKind === "TYPE_DEF" && state.typeLayoutInfo) {
    return (
      <TypeLayoutPanel
        info={state.typeLayoutInfo}
        canReturnToFunction={Boolean(state.butterfly || state.enclosingSymbolId)}
      />
    );
  }

  return (
    <LiveButterflyView
      state={state}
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
  );
}

export default App;
