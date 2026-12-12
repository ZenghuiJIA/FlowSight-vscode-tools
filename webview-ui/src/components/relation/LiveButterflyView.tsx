import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import dagre from "@dagrejs/dagre";
import {
  Background,
  Controls,
  Edge,
  MarkerType,
  MiniMap,
  Node,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
} from "@xyflow/react";
import {
  ArrowLeft,
  ArrowLeftRight,
  ArrowRight,
  ChevronDown,
  ChevronRight,
  Compass,
  Copy,
  CornerUpLeft,
  Download,
  EyeOff,
  FileCode,
  FolderX,
  GitBranch,
  HelpCircle,
  Image as ImageIcon,
  ListTree,
  Lock,
  Minus,
  Palette,
  PanelBottom,
  PanelRight,
  Pin,
  Plus,
  RefreshCw,
  RotateCcw,
  Route,
  Search,
  SlidersHorizontal,
  Sparkles,
  Unlock,
  X,
  Zap,
} from "lucide-react";
import {
  ArchLayer,
  EdgeKind,
  HostStatePayload,
  LspHintItem,
  PathFinderResponse,
  PinnedSymbolItem,
  RelationEdgeDto,
  SymbolNodeDto,
} from "../../types";
import { loadWebviewState, postToHost, saveWebviewState } from "../../vscodeApi";
import { ButterflyNode, ButterflyNodeData } from "../shared/ButterflyNode";
import { RelationEdge, RelationEdgeCustomData } from "../shared/RelationEdge";
import {
  buildButterflyMermaid,
  buildPathMermaid,
  buildStandaloneSvg,
  renderSvgToPngDataUrl,
} from "../../utils/exportGraph";

const nodeTypes = { butterflyNode: ButterflyNode };
const edgeTypes = { relationEdge: RelationEdge };

type ViewStyle = "TREE" | "GRAPH";
type ColorMode = "LAYER" | "MODULE";

interface PersistedPrefs extends Record<string, unknown> {
  viewStyle: ViewStyle;
  showStack: boolean;
  hideNoise?: boolean;
  hideNoiseUserSet?: boolean;
  fuseLsp: boolean;
  colorMode?: ColorMode;
}

const MODULE_PALETTE = [
  "#38bdf8",
  "#34d399",
  "#fbbf24",
  "#a78bfa",
  "#fb7185",
  "#2dd4bf",
  "#f97316",
  "#818cf8",
];

function moduleColorHex(file: string): string {
  const norm = (file || "external").replace(/\\/g, "/");
  const idx = norm.lastIndexOf("/");
  const key = idx > 0 ? norm.slice(0, idx) : norm;
  let h = 2166136261;
  for (let i = 0; i < key.length; i++) {
    h ^= key.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return MODULE_PALETTE[(h >>> 0) % MODULE_PALETTE.length];
}

function dirOfFile(file: string): string {
  const norm = (file || "").replace(/\\/g, "/");
  const idx = norm.lastIndexOf("/");
  return idx > 0 ? norm.slice(0, idx + 1) : "";
}

const AutoFitOnFocus: React.FC<{ focusKey: string }> = ({ focusKey }) => {
  const { fitView } = useReactFlow();
  useEffect(() => {
    const id = requestAnimationFrame(() => {
      void fitView({ padding: 0.16, duration: 200 });
    });
    return () => cancelAnimationFrame(id);
  }, [focusKey, fitView]);
  return null;
};

interface Props {
  state: HostStatePayload;
  lspOutgoingHints: LspHintItem[];
  lspIncomingHints: LspHintItem[];
  pathFinderResult: PathFinderResponse | null;
  pathFinderError: string | null;
  symbolSearchResults: { slot: string; symbols: SymbolNodeDto[] };
  presetPathEndpoint: {
    role: "start" | "end";
    symbol: { id: string; name: string };
    seq: number;
  } | null;
  onClearPathResult: () => void;
}

interface NodeContextMenuState {
  x: number;
  y: number;
  symbol: SymbolNodeDto;
  isLsp?: boolean;
}

interface EdgeDetailPopover {
  label?: string | null;
  registeredAt?: string | null;
  conditions: string[];
  absPath?: string;
  line?: number | null;
}

interface TreeBranchItem {
  rowKey: string;
  node: SymbolNodeDto;
  edge: RelationEdgeDto;
  dir: "UPSTREAM" | "DOWNSTREAM";
  depth: number;
  isLsp: boolean;
  isRecursive?: boolean;
  children: TreeBranchItem[];
}

function edgeColorForKind(kind: EdgeKind): string {
  switch (kind) {
    case "OPS_TABLE":
      return "#22d3ee";
    case "ASYNC_CALLBACK":
      return "#f59e0b";
    case "WEAK_OVERRIDE":
      return "#c084fc";
    case "VIRTUAL_DISPATCH":
      return "#34d399";
    default:
      return "#64748b";
  }
}

function layerColorHex(layer: ArchLayer): string {
  switch (layer) {
    case "APP":
      return "#38bdf8";
    case "HAL":
      return "#fb7185";
    case "CALLBACK":
      return "#fbbf24";
    default:
      return "#34d399";
  }
}

function edgeBadgeForKind(kind: EdgeKind): { text: string; cls: string } | null {
  switch (kind) {
    case "OPS_TABLE":
      return { text: "OPS", cls: "bg-cyan-500/20 text-[var(--fs-accent-text)] border-cyan-500/40" };
    case "ASYNC_CALLBACK":
      return { text: "CB", cls: "bg-amber-500/20 text-[var(--fs-amber-fg)] border-amber-500/40" };
    case "WEAK_OVERRIDE":
      return { text: "WEAK", cls: "bg-purple-500/20 text-[var(--fs-purple-fg)] border-purple-500/40" };
    case "VIRTUAL_DISPATCH":
      return { text: "VIRT", cls: "bg-emerald-500/20 text-[var(--fs-emerald-fg)] border-emerald-500/40" };
    default:
      return null;
  }
}

function formatShortQualified(sym: SymbolNodeDto): string {
  const qn = sym.qualifiedName || sym.name;
  const idx = qn.lastIndexOf("::");
  if (idx > 0) {
    const scope = qn.slice(0, idx).split("::").pop();
    if (scope) return `${scope}::${sym.name}`;
  }
  return sym.name;
}

function compileNoiseRegexes(patterns: string[] | undefined): RegExp[] {
  const out: RegExp[] = [];
  for (const p of patterns ?? []) {
    try {
      out.push(new RegExp(`^(?:${p})$`, "i"));
    } catch {
      // ignore invalid user regex
    }
  }
  return out;
}

function makeSyntheticLspSymbol(h: LspHintItem, idx: number, dir: "in" | "out"): SymbolNodeDto {
  const shortFile = h.filePath.replace(/\\/g, "/").split("/").slice(-2).join("/");
  return {
    id: `lsp:${dir}:${idx}:${h.filePath}:${h.line1Based}`,
    name: h.name,
    qualifiedName: h.detail || h.name,
    signature: h.detail || `${h.name}(...)`,
    file: shortFile,
    absPath: h.filePath,
    lineStart: h.line1Based,
    lineEnd: h.line1Based,
    nameLine: h.line1Based,
    nameCol: 0,
    layer: "CALLBACK",
    isExternal: false,
    isStatic: false,
    isWeak: false,
    isCallback: h.direction === "subtype",
    isIsr: false,
    hasStateMachine: false,
    stackBytes: 0,
    frameOverheadBytes: 0,
    localVars: [],
    stackWarnings: [],
    readsGlobals: [],
    writesGlobals: [],
    callsHeap: false,
    heapApis: [],
    snippet: "",
    brief: `clangd/LSP ${h.direction === "subtype" ? "多态实现" : dir === "in" ? "上游调用" : "下游调用"}`,
    candidates: [],
    unexpandedIncomingCount: 0,
    unexpandedOutgoingCount: 0,
  };
}

function computeConnectedSubgraph(
  hoveredNodeId: string | null,
  hoveredEdgeId: string | null,
  inAdj: Map<string, RelationEdgeDto[]>,
  outAdj: Map<string, RelationEdgeDto[]>,
  edgeById: Map<string, RelationEdgeDto>
): { nodeIds: Set<string>; edgeIds: Set<string> } | null {
  if (!hoveredNodeId && !hoveredEdgeId) return null;

  const nodeIds = new Set<string>();
  const edgeIds = new Set<string>();

  if (hoveredEdgeId) {
    const e = edgeById.get(hoveredEdgeId);
    if (e) {
      edgeIds.add(e.id);
      nodeIds.add(e.source);
      nodeIds.add(e.target);
    }
    return { nodeIds, edgeIds };
  }

  if (hoveredNodeId) {
    nodeIds.add(hoveredNodeId);
    const upSeen = new Set<string>([hoveredNodeId]);
    const upQ = [hoveredNodeId];
    for (let head = 0; head < upQ.length; head++) {
      const cur = upQ[head];
      for (const e of inAdj.get(cur) ?? []) {
        edgeIds.add(e.id);
        nodeIds.add(e.source);
        if (!upSeen.has(e.source)) {
          upSeen.add(e.source);
          upQ.push(e.source);
        }
      }
    }
    const downSeen = new Set<string>([hoveredNodeId]);
    const downQ = [hoveredNodeId];
    for (let head = 0; head < downQ.length; head++) {
      const cur = downQ[head];
      for (const e of outAdj.get(cur) ?? []) {
        edgeIds.add(e.id);
        nodeIds.add(e.target);
        if (!downSeen.has(e.target)) {
          downSeen.add(e.target);
          downQ.push(e.target);
        }
      }
    }
  }

  return { nodeIds, edgeIds };
}

function buildTreeBranches(
  centerId: string,
  direction: "UPSTREAM" | "DOWNSTREAM",
  nodeMap: Map<string, SymbolNodeDto>,
  edges: RelationEdgeDto[],
  searchQuery: string,
  isNoisy: (sym: SymbolNodeDto) => boolean
): TreeBranchItem[] {
  const q = searchQuery.trim().toLowerCase();

  const build = (currId: string, depth: number, pathSeen: Set<string>): TreeBranchItem[] => {
    if (depth > 6) return [];
    const relEdges = edges
      .filter((e) => (direction === "DOWNSTREAM" ? e.source === currId : e.target === currId))
      .sort((a, b) => (a.callSiteLine ?? 999999) - (b.callSiteLine ?? 999999));

    const items: TreeBranchItem[] = [];
    for (const e of relEdges) {
      const nextId = direction === "DOWNSTREAM" ? e.target : e.source;
      const nextNode = nodeMap.get(nextId);
      if (!nextNode) continue;
      if (nextId !== centerId && isNoisy(nextNode)) continue;

      if (pathSeen.has(nextId)) {
        // Show an explicit recursive marker instead of silently dropping cyclic edges
        const selfMatch =
          q.length === 0 ||
          nextNode.name.toLowerCase().includes(q) ||
          (nextNode.qualifiedName || "").toLowerCase().includes(q) ||
          nextNode.file.toLowerCase().includes(q);
        if (selfMatch) {
          items.push({
            rowKey: `${direction}:rec:${e.id}:${nextNode.id}:${depth}`,
            node: nextNode,
            edge: e,
            dir: direction,
            depth,
            isLsp: nextId.startsWith("lsp:"),
            isRecursive: true,
            children: [],
          });
        }
        continue;
      }

      const nextPath = new Set(pathSeen);
      nextPath.add(nextId);
      const children = build(nextId, depth + 1, nextPath);

      const selfMatch =
        q.length === 0 ||
        nextNode.name.toLowerCase().includes(q) ||
        (nextNode.qualifiedName || "").toLowerCase().includes(q) ||
        nextNode.file.toLowerCase().includes(q);
      if (selfMatch || children.length > 0) {
        items.push({
          rowKey: `${direction}:${e.id}:${nextNode.id}`,
          node: nextNode,
          edge: e,
          dir: direction,
          depth,
          isLsp: nextId.startsWith("lsp:"),
          children,
        });
      }
    }
    return items;
  };

  return build(centerId, 0, new Set([centerId]));
}

interface BaseLayoutResult {
  positionedSymbols: Array<{
    sym: SymbolNodeDto;
    role: "UPSTREAM" | "CENTER" | "DOWNSTREAM";
    x: number;
    y: number;
    width: number;
    height: number;
    showParamSig: boolean;
    isExpanded: boolean;
  }>;
  visibleEdgesRaw: RelationEdgeDto[];
  inAdj: Map<string, RelationEdgeDto[]>;
  outAdj: Map<string, RelationEdgeDto[]>;
  edgeById: Map<string, RelationEdgeDto>;
  isPathSubgraph: boolean;
}

function calcNodeWidth(sym: SymbolNodeDto, isCenter: boolean): number {
  const lbl = formatShortQualified(sym);
  const base = Math.max(isCenter ? 228 : 196, Math.min(278, lbl.length * 7.2 + 76));
  return Math.round(base);
}

/**
 * Pure Dagre layout computation decoupled from hover/search styling so hovering
 * never triggers expensive full-graph Dagre re-layouts.
 * When a Path Finder route is highlighted, renders that complete multi-hop route
 * as a dedicated subgraph so 3~12 hop paths are always visible instead of dimming the canvas.
 */
function computeButterflyBaseLayout(
  slice: HostStatePayload["butterfly"],
  expandedUpstreamIds: string[] | undefined,
  expandedDownstreamIds: string[] | undefined,
  fuseLsp: boolean,
  lspIncomingHints: LspHintItem[],
  lspOutgoingHints: LspHintItem[],
  isNoisy: (sym: SymbolNodeDto) => boolean,
  activePathSubgraph?: {
    nodes: SymbolNodeDto[];
    edges: RelationEdgeDto[];
    pathNodeIds: string[];
    pathEdgeIds: string[];
  } | null
): BaseLayoutResult {
  const emptyAdj = (): BaseLayoutResult => ({
    positionedSymbols: [],
    visibleEdgesRaw: [],
    inAdj: new Map(),
    outAdj: new Map(),
    edgeById: new Map(),
    isPathSubgraph: false,
  });

  if (activePathSubgraph && activePathSubgraph.pathNodeIds.length > 0) {
    const nMap = new Map(activePathSubgraph.nodes.map((n) => [n.id, n]));
    const eMap = new Map(activePathSubgraph.edges.map((e) => [e.id, e]));
    const seen = new Set<string>();
    const pathSyms: Array<{ sym: SymbolNodeDto; role: "UPSTREAM" | "CENTER" | "DOWNSTREAM" }> = [];
    activePathSubgraph.pathNodeIds.forEach((nid, idx) => {
      const sym = nMap.get(nid);
      if (!sym || seen.has(nid)) return;
      seen.add(nid);
      const role =
        idx === 0
          ? "CENTER"
          : idx === activePathSubgraph.pathNodeIds.length - 1
          ? "DOWNSTREAM"
          : "UPSTREAM";
      pathSyms.push({ sym, role });
    });
    const pathEdges: RelationEdgeDto[] = [];
    for (const eid of activePathSubgraph.pathEdgeIds) {
      const e = eMap.get(eid);
      if (e && seen.has(e.source) && seen.has(e.target)) {
        pathEdges.push(e);
      }
    }

    const g = new dagre.graphlib.Graph();
    g.setGraph({ rankdir: "LR", nodesep: 20, ranksep: 80, marginx: 24, marginy: 24 });
    g.setDefaultEdgeLabel(() => ({}));
    const nameCounts = new Map<string, number>();
    for (const { sym } of pathSyms) nameCounts.set(sym.name, (nameCounts.get(sym.name) ?? 0) + 1);
    for (const { sym, role } of pathSyms) {
      const showParamSig =
        Boolean(sym.paramTypeSig && sym.paramTypeSig.length > 0) &&
        ((nameCounts.get(sym.name) ?? 0) > 1 || (sym.candidates?.length ?? 0) > 1);
      g.setNode(sym.id, {
        width: calcNodeWidth(sym, role === "CENTER"),
        height: showParamSig ? 44 : 34,
      });
    }
    for (const e of pathEdges) g.setEdge(e.source, e.target);
    dagre.layout(g);

    const inAdj = new Map<string, RelationEdgeDto[]>();
    const outAdj = new Map<string, RelationEdgeDto[]>();
    const edgeById = new Map<string, RelationEdgeDto>();
    for (const e of pathEdges) {
      edgeById.set(e.id, e);
      const outArr = outAdj.get(e.source) ?? [];
      outArr.push(e);
      outAdj.set(e.source, outArr);
      const inArr = inAdj.get(e.target) ?? [];
      inArr.push(e);
      inAdj.set(e.target, inArr);
    }

    const positionedSymbols = pathSyms.map(({ sym, role }) => {
      const showParamSig =
        Boolean(sym.paramTypeSig && sym.paramTypeSig.length > 0) &&
        ((nameCounts.get(sym.name) ?? 0) > 1 || (sym.candidates?.length ?? 0) > 1);
      const width = calcNodeWidth(sym, role === "CENTER");
      const height = showParamSig ? 44 : 34;
      const pos = g.node(sym.id) ?? { x: 0, y: 0 };
      return {
        sym,
        role,
        x: pos.x - width / 2,
        y: pos.y - height / 2,
        width,
        height,
        showParamSig,
        isExpanded: false,
      };
    });
    return { positionedSymbols, visibleEdgesRaw: pathEdges, inAdj, outAdj, edgeById, isPathSubgraph: true };
  }

  if (!slice) return emptyAdj();

  const g = new dagre.graphlib.Graph();
  g.setGraph({ rankdir: "LR", nodesep: 14, ranksep: 76, marginx: 20, marginy: 20 });
  g.setDefaultEdgeLabel(() => ({}));

  const minCallLine = new Map<string, number>();
  for (const e of slice.edges) {
    if (e.callSiteLine != null) {
      const prev = minCallLine.get(e.target);
      if (prev == null || e.callSiteLine < prev) {
        minCallLine.set(e.target, e.callSiteLine);
      }
    }
  }
  const sortedDownstream = [...slice.downstreamNodes]
    .filter((n) => !isNoisy(n))
    .sort((a, b) => {
      const la = minCallLine.get(a.id) ?? a.lineStart;
      const lb = minCallLine.get(b.id) ?? b.lineStart;
      return la - lb;
    });
  const filteredUpstream = slice.upstreamNodes.filter((n) => !isNoisy(n));

  const lspInPairs = fuseLsp
    ? lspIncomingHints
        .slice(0, 8)
        .map((hint, i) => ({ sym: makeSyntheticLspSymbol(hint, i, "in"), hint }))
        .filter(({ sym }) => !isNoisy(sym))
    : [];
  const lspOutPairs = fuseLsp
    ? lspOutgoingHints
        .slice(0, 10)
        .map((hint, i) => ({ sym: makeSyntheticLspSymbol(hint, i, "out"), hint }))
        .filter(({ sym }) => !isNoisy(sym))
    : [];

  const allSymbols: Array<{ sym: SymbolNodeDto; role: "UPSTREAM" | "CENTER" | "DOWNSTREAM" }> = [
    ...filteredUpstream.map((sym) => ({ sym, role: "UPSTREAM" as const })),
    ...lspInPairs.map(({ sym }) => ({ sym, role: "UPSTREAM" as const })),
    { sym: slice.center, role: "CENTER" as const },
    ...sortedDownstream.map((sym) => ({ sym, role: "DOWNSTREAM" as const })),
    ...lspOutPairs.map(({ sym }) => ({ sym, role: "DOWNSTREAM" as const })),
  ];

  const seenIds = new Set<string>();
  const uniqueSymbols = allSymbols.filter(({ sym }) => {
    if (seenIds.has(sym.id)) return false;
    seenIds.add(sym.id);
    return true;
  });

  const nameCounts = new Map<string, number>();
  for (const { sym } of uniqueSymbols) {
    nameCounts.set(sym.name, (nameCounts.get(sym.name) ?? 0) + 1);
  }

  for (const { sym, role } of uniqueSymbols) {
    const showParamSig =
      Boolean(sym.paramTypeSig && sym.paramTypeSig.length > 0) &&
      ((nameCounts.get(sym.name) ?? 0) > 1 || (sym.candidates?.length ?? 0) > 1);
    g.setNode(sym.id, {
      width: calcNodeWidth(sym, role === "CENTER"),
      height: showParamSig ? 44 : 34,
    });
  }

  const allEdgesRaw: RelationEdgeDto[] = [
    ...slice.edges,
    ...lspInPairs.map(({ sym }, i) => ({
      id: `lsp_edge_in_${i}`,
      source: sym.id,
      target: slice.center.id,
      kind: "ASYNC_CALLBACK" as const,
      relationType: "INVOKE_CB" as const,
      label: "LSP",
      registeredAt: `${sym.file}:${sym.lineStart}`,
      callSiteLine: sym.lineStart,
      callSiteFile: sym.file,
      callSiteExpr: null,
      conditions: [],
    })),
    ...lspOutPairs.map(({ sym, hint }, i) => ({
      id: `lsp_edge_out_${i}`,
      source: slice.center.id,
      target: sym.id,
      kind: (hint.direction === "subtype" ? "VIRTUAL_DISPATCH" : "DIRECT") as
        | "VIRTUAL_DISPATCH"
        | "DIRECT",
      relationType: (hint.direction === "subtype" ? "VIRTUAL_CALL" : "CALL") as
        | "VIRTUAL_CALL"
        | "CALL",
      label: hint.direction === "subtype" ? "LSP subtype" : "LSP",
      registeredAt: `${sym.file}:${sym.lineStart}`,
      callSiteLine: sym.lineStart,
      callSiteFile: sym.file,
      callSiteExpr: null,
      conditions: [],
    })),
  ];

  const visibleEdgesRaw = allEdgesRaw.filter(
    (e) => seenIds.has(e.source) && seenIds.has(e.target)
  );

  const inAdj = new Map<string, RelationEdgeDto[]>();
  const outAdj = new Map<string, RelationEdgeDto[]>();
  const edgeById = new Map<string, RelationEdgeDto>();
  for (const e of visibleEdgesRaw) {
    g.setEdge(e.source, e.target);
    edgeById.set(e.id, e);
    const outArr = outAdj.get(e.source) ?? [];
    outArr.push(e);
    outAdj.set(e.source, outArr);
    const inArr = inAdj.get(e.target) ?? [];
    inArr.push(e);
    inAdj.set(e.target, inArr);
  }

  dagre.layout(g);

  const expandedUpSet = new Set(expandedUpstreamIds ?? []);
  const expandedDownSet = new Set(expandedDownstreamIds ?? []);

  const positionedSymbols = uniqueSymbols.map(({ sym, role }) => {
    const pos = g.node(sym.id) ?? { x: 0, y: 0 };
    const showParamSig =
      Boolean(sym.paramTypeSig && sym.paramTypeSig.length > 0) &&
      ((nameCounts.get(sym.name) ?? 0) > 1 || (sym.candidates?.length ?? 0) > 1);
    const width = calcNodeWidth(sym, role === "CENTER");
    const height = showParamSig ? 44 : 34;
    const isExpanded =
      role === "UPSTREAM"
        ? expandedUpSet.has(sym.id)
        : role === "DOWNSTREAM"
        ? expandedDownSet.has(sym.id)
        : false;
    return {
      sym,
      role,
      x: pos.x - width / 2,
      y: pos.y - height / 2,
      width,
      height,
      showParamSig,
      isExpanded,
    };
  });

  return { positionedSymbols, visibleEdgesRaw, inAdj, outAdj, edgeById, isPathSubgraph: false };
}

export const LiveButterflyView: React.FC<Props> = ({
  state,
  lspOutgoingHints,
  lspIncomingHints,
  pathFinderResult,
  pathFinderError,
  symbolSearchResults,
  presetPathEndpoint,
  onClearPathResult,
}) => {
  const initialPrefs = useMemo(
    () =>
      loadWebviewState<PersistedPrefs>({
        viewStyle: "TREE",
        showStack: true,
        hideNoiseUserSet: false,
        fuseLsp: true,
        colorMode: "LAYER",
      }),
    []
  );

  const [viewStyle, setViewStyle] = useState<ViewStyle>(initialPrefs.viewStyle);
  const [showStack, setShowStack] = useState<boolean>(initialPrefs.showStack);
  const [colorMode, setColorMode] = useState<ColorMode>(initialPrefs.colorMode ?? "LAYER");
  const [hideNoiseUserSet, setHideNoiseUserSet] = useState<boolean>(
    Boolean(initialPrefs.hideNoiseUserSet)
  );
  const [hideNoise, setHideNoise] = useState<boolean>(
    initialPrefs.hideNoiseUserSet && typeof initialPrefs.hideNoise === "boolean"
      ? initialPrefs.hideNoise
      : state.hideNoiseByDefault ?? true
  );
  const [fuseLsp, setFuseLsp] = useState<boolean>(initialPrefs.fuseLsp);
  const [optionsOpen, setOptionsOpen] = useState(false);
  const [helpOpen, setHelpOpen] = useState(false);
  const [contextMenu, setContextMenu] = useState<NodeContextMenuState | null>(null);
  const optionsRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);

  const [searchQuery, setSearchQuery] = useState("");
  const [selectedEdgeDetail, setSelectedEdgeDetail] = useState<EdgeDetailPopover | null>(null);
  const [hoveredNodeId, setHoveredNodeId] = useState<string | null>(null);
  const [hoveredEdgeId, setHoveredEdgeId] = useState<string | null>(null);
  const [upstreamOpen, setUpstreamOpen] = useState(true);
  const [downstreamOpen, setDownstreamOpen] = useState(true);
  const [collapsedTreeIds, setCollapsedTreeIds] = useState<Record<string, boolean>>({});
  const [selectedTreeRowKey, setSelectedTreeRowKey] = useState<string | null>(null);

  // Path Finder (A -> B) drawer state
  const [pathFinderOpen, setPathFinderOpen] = useState(false);
  const [pathStart, setPathStart] = useState<{ id: string; name: string } | null>(null);
  const [pathEnd, setPathEnd] = useState<{ id: string; name: string } | null>(null);
  const [pathStartQuery, setPathStartQuery] = useState("");
  const [pathEndQuery, setPathEndQuery] = useState("");
  const [pathMaxHops, setPathMaxHops] = useState<number>(12);
  const [pathSearching, setPathSearching] = useState(false);
  const [highlightedPathIdx, setHighlightedPathIdx] = useState<number | null>(null);
  const [activeSearchSlot, setActiveSearchSlot] = useState<"start" | "end" | null>(null);
  const pathSearchTimerRef = useRef<number | null>(null);
  const treeContainerRef = useRef<HTMLDivElement | null>(null);

  const slice = state.butterfly;
  const pinnedSymbols: PinnedSymbolItem[] = state.pinnedSymbols ?? [];
  const totalLspCount = lspIncomingHints.length + lspOutgoingHints.length;
  const expandedUpSet = useMemo(() => new Set(state.expandedUpstreamIds ?? []), [state.expandedUpstreamIds]);
  const expandedDownSet = useMemo(() => new Set(state.expandedDownstreamIds ?? []), [state.expandedDownstreamIds]);

  // Respect user's `flowsight.hideNoiseByDefault` setting unless overridden in this session
  useEffect(() => {
    if (!hideNoiseUserSet && typeof state.hideNoiseByDefault === "boolean") {
      setHideNoise(state.hideNoiseByDefault);
    }
  }, [state.hideNoiseByDefault, hideNoiseUserSet]);

  // Clear stale edge detail, hover & path subgraph when focus symbol changes
  useEffect(() => {
    setSelectedEdgeDetail(null);
    setHoveredNodeId(null);
    setHoveredEdgeId(null);
    setHighlightedPathIdx(null);
  }, [slice?.center.id]);

  // Stop Path Finder spinner when result or error arrives
  useEffect(() => {
    if (pathFinderResult || pathFinderError) {
      setPathSearching(false);
    }
  }, [pathFinderResult, pathFinderError]);

  const noiseRegexes = useMemo(
    () => compileNoiseRegexes(state.noisePatterns),
    [state.noisePatterns]
  );

  const isNoisy = useMemo(() => {
    return (sym: SymbolNodeDto): boolean => {
      if (!hideNoise || noiseRegexes.length === 0) return false;
      return noiseRegexes.some((re) => re.test(sym.name));
    };
  }, [hideNoise, noiseRegexes]);

  const hiddenByNoiseCount = useMemo(() => {
    if (!slice || !hideNoise) return 0;
    let cnt = 0;
    for (const n of slice.upstreamNodes) if (isNoisy(n)) cnt++;
    for (const n of slice.downstreamNodes) if (isNoisy(n)) cnt++;
    return cnt;
  }, [slice, hideNoise, isNoisy]);

  // Close options popover, help modal, or context menu on Escape / outside click
  useEffect(() => {
    const onDocClick = (e: MouseEvent) => {
      if (optionsOpen && optionsRef.current && !optionsRef.current.contains(e.target as globalThis.Node)) {
        setOptionsOpen(false);
      }
      if (contextMenu) {
        setContextMenu(null);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setOptionsOpen(false);
        setHelpOpen(false);
        setContextMenu(null);
      } else if (
        e.key === "/" &&
        !(e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement)
      ) {
        e.preventDefault();
        searchInputRef.current?.focus();
      } else if (
        e.key === "?" &&
        !(e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement)
      ) {
        e.preventDefault();
        setHelpOpen((v) => !v);
      }
    };
    window.addEventListener("mousedown", onDocClick);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDocClick);
      window.removeEventListener("keydown", onKey);
    };
  }, [optionsOpen, contextMenu]);

  useEffect(() => {
    saveWebviewState<PersistedPrefs>({
      viewStyle,
      showStack,
      hideNoise,
      hideNoiseUserSet,
      fuseLsp,
      colorMode,
    });
  }, [viewStyle, showStack, hideNoise, hideNoiseUserSet, fuseLsp, colorMode]);

  useEffect(() => {
    if (presetPathEndpoint) {
      setPathFinderOpen(true);
      if (presetPathEndpoint.role === "start") {
        setPathStart(presetPathEndpoint.symbol);
        setPathStartQuery(presetPathEndpoint.symbol.name);
      } else {
        setPathEnd(presetPathEndpoint.symbol);
        setPathEndQuery(presetPathEndpoint.symbol.name);
      }
    }
  }, [presetPathEndpoint]);

  const onExpandNode = useCallback(
    (nodeId: string, dir: "UPSTREAM" | "DOWNSTREAM") =>
      postToHost({ type: "EXPAND_NODE", nodeId, direction: dir }),
    []
  );
  const onCollapseNode = useCallback(
    (nodeId: string, dir: "UPSTREAM" | "DOWNSTREAM") =>
      postToHost({ type: "COLLAPSE_NODE", nodeId, direction: dir }),
    []
  );
  const onSwitchCandidate = useCallback(
    (id: string) => postToHost({ type: "FOCUS_SYMBOL", symbolId: id }),
    []
  );

  const activePathSubgraph = useMemo(() => {
    if (highlightedPathIdx == null || !pathFinderResult) return null;
    const p = pathFinderResult.paths[highlightedPathIdx];
    if (!p) return null;
    return {
      nodes: pathFinderResult.nodes,
      edges: pathFinderResult.edges,
      pathNodeIds: p.nodeIds,
      pathEdgeIds: p.edgeIds,
    };
  }, [highlightedPathIdx, pathFinderResult]);

  // Stage 1: expensive Dagre layout (runs ONLY when graph topology/filters/path change, NEVER on hover)
  const baseLayout = useMemo(
    () =>
      computeButterflyBaseLayout(
        slice,
        state.expandedUpstreamIds,
        state.expandedDownstreamIds,
        fuseLsp,
        lspIncomingHints,
        lspOutgoingHints,
        isNoisy,
        activePathSubgraph
      ),
    [
      slice,
      state.expandedUpstreamIds,
      state.expandedDownstreamIds,
      fuseLsp,
      lspIncomingHints,
      lspOutgoingHints,
      isNoisy,
      activePathSubgraph,
    ]
  );

  // Stage 2: cheap O(V+E) highlight/dimming overlay on hover or search
  const { nodes, edges } = useMemo(() => {
    const spotlight = computeConnectedSubgraph(
      hoveredNodeId,
      hoveredEdgeId,
      baseLayout.inAdj,
      baseLayout.outAdj,
      baseLayout.edgeById
    );
    const q = searchQuery.trim().toLowerCase();

    const styledNodes: Node<ButterflyNodeData>[] = baseLayout.positionedSymbols.map(
      ({ sym, role, x, y, width, showParamSig, isExpanded }) => {
        const isMatch =
          q.length > 0 &&
          (sym.name.toLowerCase().includes(q) ||
            (sym.qualifiedName || "").toLowerCase().includes(q) ||
            sym.file.toLowerCase().includes(q));
        const dimmedBySearch = q.length > 0 && !isMatch;
        const isHoveredPath = Boolean(spotlight && spotlight.nodeIds.has(sym.id));
        const dimmedByHover = Boolean(spotlight && !spotlight.nodeIds.has(sym.id));
        const accentHex =
          colorMode === "MODULE" ? moduleColorHex(sym.file) : undefined;
        return {
          id: sym.id,
          type: "butterflyNode",
          position: { x, y },
          data: {
            symbol: sym,
            role,
            showStack,
            compact: true,
            nodeWidth: width,
            accentHex,
            showParamSig,
            isSearchMatch: isMatch || baseLayout.isPathSubgraph,
            isHoveredPath,
            isDimmed: dimmedBySearch || dimmedByHover,
            isExpanded,
            onExpandNode,
            onCollapseNode,
            onSwitchCandidate,
          },
        };
      }
    );

    // Offset edge labels ONLY for edges that actually render a label (non-DIRECT or highlighted)
    const outIdxBySource = new Map<string, number>();
    const inIdxByTarget = new Map<string, number>();
    const styledEdges: Edge<RelationEdgeCustomData>[] = baseLayout.visibleEdgesRaw.map((e) => {
      const color = edgeColorForKind(e.kind);
      const isHighlighted = Boolean(
        baseLayout.isPathSubgraph || (spotlight && spotlight.edgeIds.has(e.id))
      );
      const isDimmed = Boolean(spotlight && !spotlight.edgeIds.has(e.id));
      const hasVisibleLabel = Boolean(e.label) && (e.kind !== "DIRECT" || isHighlighted);
      let labelOffsetY = 0;
      if (hasVisibleLabel) {
        const outSeq = outIdxBySource.get(e.source) ?? 0;
        outIdxBySource.set(e.source, outSeq + 1);
        const inSeq = inIdxByTarget.get(e.target) ?? 0;
        inIdxByTarget.set(e.target, inSeq + 1);
        const seq = Math.max(outSeq, inSeq);
        labelOffsetY =
          seq === 0 ? 0 : (seq % 2 === 1 ? -1 : 1) * Math.min(36, Math.ceil(seq / 2) * 14);
      }
      return {
        id: e.id,
        source: e.source,
        target: e.target,
        type: "relationEdge",
        markerEnd: {
          type: MarkerType.ArrowClosed,
          width: 14,
          height: 14,
          color,
        },
        data: {
          kind: e.kind,
          relationType: e.relationType,
          label: e.label,
          registeredAt: e.registeredAt,
          conditions: e.conditions,
          isHighlighted,
          isDimmed,
          labelOffsetY,
        },
      };
    });

    return { nodes: styledNodes, edges: styledEdges };
  }, [
    baseLayout,
    hoveredNodeId,
    hoveredEdgeId,
    searchQuery,
    showStack,
    colorMode,
    onExpandNode,
    onCollapseNode,
    onSwitchCandidate,
  ]);

  const { upstreamTree, downstreamTree } = useMemo(() => {
    if (!slice) return { upstreamTree: [], downstreamTree: [] };
    const nodeMap = new Map<string, SymbolNodeDto>();
    nodeMap.set(slice.center.id, slice.center);
    for (const n of slice.upstreamNodes) nodeMap.set(n.id, n);
    for (const n of slice.downstreamNodes) nodeMap.set(n.id, n);

    const allEdges = [...slice.edges];
    if (fuseLsp) {
      lspIncomingHints.slice(0, 8).forEach((h, i) => {
        const syn = makeSyntheticLspSymbol(h, i, "in");
        nodeMap.set(syn.id, syn);
        allEdges.push({
          id: `lsp_edge_in_${i}`,
          source: syn.id,
          target: slice.center.id,
          kind: "ASYNC_CALLBACK",
          relationType: "INVOKE_CB",
          label: "LSP",
          registeredAt: `${syn.file}:${syn.lineStart}`,
          callSiteLine: syn.lineStart,
          callSiteFile: syn.file,
          callSiteExpr: null,
          conditions: [],
        });
      });
      lspOutgoingHints.slice(0, 10).forEach((h, i) => {
        const syn = makeSyntheticLspSymbol(h, i, "out");
        nodeMap.set(syn.id, syn);
        allEdges.push({
          id: `lsp_edge_out_${i}`,
          source: slice.center.id,
          target: syn.id,
          kind: h.direction === "subtype" ? "VIRTUAL_DISPATCH" : "DIRECT",
          relationType: h.direction === "subtype" ? "VIRTUAL_CALL" : "CALL",
          label: h.direction === "subtype" ? "LSP subtype" : "LSP",
          registeredAt: `${syn.file}:${syn.lineStart}`,
          callSiteLine: syn.lineStart,
          callSiteFile: syn.file,
          callSiteExpr: null,
          conditions: [],
        });
      });
    }

    return {
      upstreamTree: buildTreeBranches(slice.center.id, "UPSTREAM", nodeMap, allEdges, searchQuery, isNoisy),
      downstreamTree: buildTreeBranches(slice.center.id, "DOWNSTREAM", nodeMap, allEdges, searchQuery, isNoisy),
    };
  }, [slice, fuseLsp, lspIncomingHints, lspOutgoingHints, searchQuery, isNoisy]);

  const flatVisibleTreeRows = useMemo(() => {
    const out: TreeBranchItem[] = [];
    const walk = (items: TreeBranchItem[]) => {
      for (const it of items) {
        out.push(it);
        if (it.children.length > 0 && !collapsedTreeIds[it.rowKey]) {
          walk(it.children);
        }
      }
    };
    if (upstreamOpen) walk(upstreamTree);
    if (downstreamOpen) walk(downstreamTree);
    return out;
  }, [upstreamOpen, downstreamOpen, upstreamTree, downstreamTree, collapsedTreeIds]);

  const toggleTreeCollapse = (key: string) => {
    setCollapsedTreeIds((prev) => ({ ...prev, [key]: !prev[key] }));
  };

  const jumpForTreeItem = (item: TreeBranchItem, preserveFocus = false) => {
    if (item.dir === "DOWNSTREAM" && slice) {
      const srcNode =
        slice.center.id === item.edge.source
          ? slice.center
          : slice.downstreamNodes.find((n) => n.id === item.edge.source);
      if (srcNode?.absPath && item.edge.callSiteLine) {
        postToHost({
          type: "JUMP_TO_SOURCE",
          absPath: srcNode.absPath,
          line: item.edge.callSiteLine,
          conditionHint: item.edge.conditions.join(" && ") || undefined,
          preserveFocus,
        });
        return;
      }
    }
    if (item.node.absPath) {
      postToHost({
        type: "JUMP_TO_SOURCE",
        absPath: item.node.absPath,
        line: item.edge.callSiteLine || item.node.lineStart,
        preserveFocus,
      });
    }
  };

  const scrollTreeRowIntoView = (rowKey: string) => {
    requestAnimationFrame(() => {
      const el = treeContainerRef.current?.querySelector(
        `[data-tree-row-key="${CSS.escape(rowKey)}"]`
      );
      el?.scrollIntoView({ block: "nearest" });
    });
  };

  const handleTreeKeyDown = (ev: React.KeyboardEvent<HTMLDivElement>) => {
    if (viewStyle !== "TREE" || flatVisibleTreeRows.length === 0) return;
    if (!["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Enter"].includes(ev.key)) return;
    ev.preventDefault();

    const curIdx = flatVisibleTreeRows.findIndex((r) => r.rowKey === selectedTreeRowKey);
    if (ev.key === "ArrowDown") {
      const next = flatVisibleTreeRows[(curIdx + 1) % flatVisibleTreeRows.length];
      setSelectedTreeRowKey(next.rowKey);
      scrollTreeRowIntoView(next.rowKey);
      jumpForTreeItem(next, true);
    } else if (ev.key === "ArrowUp") {
      const prevIdx = curIdx <= 0 ? flatVisibleTreeRows.length - 1 : curIdx - 1;
      const prev = flatVisibleTreeRows[prevIdx];
      setSelectedTreeRowKey(prev.rowKey);
      scrollTreeRowIntoView(prev.rowKey);
      jumpForTreeItem(prev, true);
    } else if (curIdx >= 0) {
      const cur = flatVisibleTreeRows[curIdx];
      if (ev.key === "ArrowLeft") {
        if (cur.children.length > 0 && !collapsedTreeIds[cur.rowKey]) {
          setCollapsedTreeIds((p) => ({ ...p, [cur.rowKey]: true }));
        } else if (cur.depth > 1) {
          for (let j = curIdx - 1; j >= 0; j--) {
            if (flatVisibleTreeRows[j].dir === cur.dir && flatVisibleTreeRows[j].depth < cur.depth) {
              setSelectedTreeRowKey(flatVisibleTreeRows[j].rowKey);
              scrollTreeRowIntoView(flatVisibleTreeRows[j].rowKey);
              break;
            }
          }
        }
      } else if (ev.key === "ArrowRight") {
        if (cur.children.length > 0 && collapsedTreeIds[cur.rowKey]) {
          setCollapsedTreeIds((p) => ({ ...p, [cur.rowKey]: false }));
        } else if (!cur.isLsp) {
          postToHost({ type: "EXPAND_NODE", nodeId: cur.node.id, direction: cur.dir });
        }
      } else if (ev.key === "Enter") {
        if (ev.shiftKey && !cur.isLsp) {
          postToHost({ type: "FOCUS_SYMBOL", symbolId: cur.node.id });
        } else {
          jumpForTreeItem(cur, false);
        }
      }
    }
  };

  const isCurrentPinned = Boolean(
    slice && pinnedSymbols.some((p) => p.id === slice.center.id)
  );

  const togglePinCurrent = () => {
    if (!slice) return;
    const next = pinnedSymbols.some((p) => p.id === slice.center.id)
      ? pinnedSymbols.filter((p) => p.id !== slice.center.id)
      : [
          ...pinnedSymbols,
          {
            id: slice.center.id,
            name: slice.center.name,
            qualifiedName: slice.center.qualifiedName,
            file: slice.center.file,
          },
        ].slice(-10);
    postToHost({ type: "UPDATE_PINS", pins: next });
  };

  const triggerDebouncedSymbolSearch = (slot: "start" | "end", query: string) => {
    if (pathSearchTimerRef.current !== null) {
      window.clearTimeout(pathSearchTimerRef.current);
    }
    pathSearchTimerRef.current = window.setTimeout(() => {
      postToHost({ type: "SEARCH_SYMBOLS_FOR_WEBVIEW", query, slot });
    }, 180);
  };

  const buildCurrentSvgString = (): string | null => {
    if (!slice) return null;
    const svgNodes = nodes.map((n) => {
      const sym = n.data.symbol;
      const isCenter = n.data.role === "CENTER";
      return {
        id: n.id,
        x: n.position.x,
        y: n.position.y,
        width: n.data.nodeWidth ?? (isCenter ? 228 : 196),
        height: n.data.showParamSig ? 44 : 34,
        title: `${formatShortQualified(sym)}()`,
        subtitle: `${sym.file}:${sym.lineStart}`,
        isCenter,
        accentColor:
          colorMode === "MODULE" ? moduleColorHex(sym.file) : layerColorHex(sym.layer),
      };
    });
    const svgEdges = edges.map((e) => ({
      sourceId: e.source,
      targetId: e.target,
      color: edgeColorForKind(e.data?.kind ?? "DIRECT"),
      dashed: (e.data?.kind ?? "DIRECT") !== "DIRECT",
      label: e.data?.kind !== "DIRECT" ? e.data?.label : null,
    }));
    const title =
      baseLayout.isPathSubgraph && pathStart && pathEnd
        ? `FlowSight Path — ${pathStart.name}() -> ${pathEnd.name}()`
        : `FlowSight — ${slice.center.name}()`;
    return buildStandaloneSvg(svgNodes, svgEdges, title);
  };

  const handleExportMermaid = () => {
    if (!slice) return;
    if (activePathSubgraph && pathStart && pathEnd) {
      postToHost({
        type: "EXPORT_MERMAID",
        title: `${pathStart.name}_to_${pathEnd.name}`,
        content: buildPathMermaid(
          activePathSubgraph.nodes,
          activePathSubgraph.edges,
          activePathSubgraph.pathNodeIds,
          activePathSubgraph.pathEdgeIds,
          `${pathStart.name}() -> ${pathEnd.name}()`
        ),
      });
      return;
    }
    const visibleIds = new Set(baseLayout.positionedSymbols.map((p) => p.sym.id));
    postToHost({
      type: "EXPORT_MERMAID",
      title: slice.center.name,
      content: buildButterflyMermaid(slice, visibleIds),
    });
  };

  const handleExportSvg = () => {
    if (!slice) return;
    const svgContent = buildCurrentSvgString();
    if (!svgContent) return;
    postToHost({
      type: "EXPORT_SVG",
      fileName: `flowsight-${slice.center.name}.svg`,
      svgContent,
    });
  };

  const handleExportPng = async () => {
    if (!slice) return;
    const svgContent = buildCurrentSvgString();
    if (!svgContent) return;
    try {
      const dataUrl = await renderSvgToPngDataUrl(svgContent, 2);
      postToHost({
        type: "EXPORT_PNG",
        fileName: `flowsight-${slice.center.name}.png`,
        dataUrl,
      });
    } catch {
      handleExportSvg();
    }
  };

  const renderTreeRows = (items: TreeBranchItem[]) => {
    return items.map((item) => {
      const isCollapsed = Boolean(collapsedTreeIds[item.rowKey]);
      const isSelectedRow = selectedTreeRowKey === item.rowKey;
      const hasChildren = item.children.length > 0;
      const expandCount =
        item.dir === "UPSTREAM"
          ? item.node.unexpandedIncomingCount
          : item.node.unexpandedOutgoingCount;
      const isExpandedNode =
        item.dir === "UPSTREAM"
          ? expandedUpSet.has(item.node.id)
          : expandedDownSet.has(item.node.id);
      const badge = edgeBadgeForKind(item.edge.kind);

      return (
        <div key={item.rowKey}>
          <div
            data-tree-row-key={item.rowKey}
            role="treeitem"
            aria-selected={isSelectedRow}
            onClick={() => {
              setSelectedTreeRowKey(item.rowKey);
              jumpForTreeItem(item);
            }}
            onDoubleClick={() => {
              if (!item.isLsp) {
                postToHost({ type: "FOCUS_SYMBOL", symbolId: item.node.id });
              }
            }}
            onContextMenu={(e) => {
              e.preventDefault();
              setContextMenu({ x: e.clientX, y: e.clientY, symbol: item.node, isLsp: item.isLsp });
            }}
            style={{ paddingLeft: `${8 + item.depth * 16}px` }}
            title={`${item.node.qualifiedName || item.node.name}\n${item.node.file}:${item.node.lineStart}${
              item.edge.registeredAt ? `\n溯源: ${item.edge.registeredAt}` : ""
            }${item.edge.conditions.length ? `\n条件: ${item.edge.conditions.join(" && ")}` : ""}`}
            className={`group flex h-[26px] cursor-pointer items-center justify-between gap-2 rounded px-1.5 text-[11px] ${
              isSelectedRow ? "bg-cyan-500/20 ring-1 ring-cyan-400/50" : "hover:bg-[var(--fs-chip-bg)]"
            }`}
          >
            <div className="flex min-w-0 items-center gap-1">
              {hasChildren ? (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    toggleTreeCollapse(item.rowKey);
                  }}
                  className="flex h-4 w-4 shrink-0 items-center justify-center rounded hover:bg-[var(--fs-border)]"
                >
                  {isCollapsed ? (
                    <ChevronRight className="h-3 w-3 text-[var(--fs-muted)]" />
                  ) : (
                    <ChevronDown className="h-3 w-3 text-[var(--fs-muted)]" />
                  )}
                </button>
              ) : (
                <span className="inline-block w-4 shrink-0 text-center text-[10px] text-[var(--fs-muted)]">
                  {item.dir === "UPSTREAM" ? "↖" : "↳"}
                </span>
              )}

              {colorMode === "MODULE" && (
                <span
                  className="h-2 w-2 shrink-0 rounded-full"
                  style={{ backgroundColor: moduleColorHex(item.node.file) }}
                  title={`模块目录: ${dirOfFile(item.node.file) || item.node.file}`}
                />
              )}
              {item.node.isIsr && <Zap className="h-3 w-3 shrink-0 text-[var(--fs-amber-fg)]" />}
              <span className="truncate font-mono font-medium text-[var(--fs-fg)]">
                {formatShortQualified(item.node)}()
              </span>
              {item.isRecursive && (
                <span className="rounded border border-fuchsia-500/40 bg-fuchsia-500/15 px-1 text-[9px] font-semibold text-[var(--fs-purple-fg)]">
                  ↻ 递归
                </span>
              )}
              {item.isLsp && (
                <span className="rounded border border-emerald-500/40 bg-emerald-500/15 px-1 text-[9px] text-[var(--fs-emerald-fg)]">
                  LSP
                </span>
              )}
              {badge && (
                <span className={`rounded border px-1 text-[9px] font-semibold ${badge.cls}`}>
                  {badge.text}
                </span>
              )}
              {item.edge.conditions.length > 0 && (
                <span className="truncate rounded bg-[var(--fs-chip-bg)] px-1 font-mono text-[9px] text-[var(--fs-muted)]">
                  {item.edge.conditions[0]}
                </span>
              )}
            </div>

            <div className="flex shrink-0 items-center gap-1">
              <span
                className="max-w-[110px] truncate font-mono text-[10px] text-[var(--fs-muted)] sm:max-w-[180px]"
                title={
                  item.edge.callSiteLine
                    ? `定义: ${item.node.file}:${item.node.lineStart} · 调用行: L${item.edge.callSiteLine}`
                    : `${item.node.file}:${item.node.lineStart}`
                }
              >
                {item.node.file}:{item.node.lineStart}
                {item.dir === "DOWNSTREAM" && item.edge.callSiteLine ? ` @L${item.edge.callSiteLine}` : ""}
              </span>
              {item.node.absPath && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    postToHost({
                      type: "JUMP_TO_SOURCE",
                      absPath: item.node.absPath,
                      line: item.node.lineStart,
                    });
                  }}
                  className="rounded border border-[var(--fs-border)] px-1 py-0 text-[8px] text-[var(--fs-muted)] opacity-0 transition-opacity hover:border-cyan-500 hover:text-[var(--fs-accent-text)] group-hover:opacity-100 focus:opacity-100"
                  title="跳转到被调函数定义处"
                >
                  定义
                </button>
              )}
              {showStack && !item.node.isExternal && item.node.stackBytes > 0 && (
                <span
                  className={`rounded px-1 font-mono text-[9px] ${
                    item.node.stackWarnings.length > 0 || item.node.stackBytes >= 256
                      ? "bg-red-500/20 text-[var(--fs-danger-fg)] font-semibold"
                      : item.node.stackIsSu
                      ? "bg-emerald-500/15 text-[var(--fs-emerald-fg)]"
                      : "bg-[var(--fs-chip-bg)] text-[var(--fs-muted)]"
                  }`}
                >
                  {item.node.stackIsSu ? "SU " : ""}
                  {item.node.stackBytes}B
                </span>
              )}
              {!item.isLsp && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    postToHost({ type: "ADD_NOISE_FILTER", name: item.node.name });
                  }}
                  aria-label={`屏蔽 ${item.node.name}`}
                  className="rounded p-0.5 text-[var(--fs-muted)] opacity-0 transition-opacity hover:bg-[var(--fs-border)] hover:text-[var(--fs-amber-fg)] group-hover:opacity-100 focus:opacity-100"
                  title={`屏蔽 ${item.node.name}() 为噪点工具函数`}
                >
                  <EyeOff className="h-2.5 w-2.5" />
                </button>
              )}
              {!item.isLsp && isExpandedNode && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    postToHost({ type: "COLLAPSE_NODE", nodeId: item.node.id, direction: item.dir });
                  }}
                  aria-label="收起展开的分支"
                  className="flex items-center rounded bg-[var(--fs-chip-bg)] px-1 py-0.2 text-[9px] font-semibold text-[var(--fs-fg)] hover:opacity-80"
                  title="收起展开的分支"
                >
                  <Minus className="h-2.5 w-2.5" />
                </button>
              )}
              {!item.isLsp && expandCount > 0 && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    postToHost({ type: "EXPAND_NODE", nodeId: item.node.id, direction: item.dir });
                  }}
                  aria-label="展开下一层"
                  className="flex items-center rounded bg-sky-500/20 px-1 py-0.2 text-[9px] font-semibold text-[var(--fs-sky-fg)] hover:bg-sky-500/30"
                  title="就地展开下一层"
                >
                  <Plus className="h-2.5 w-2.5" />
                  {expandCount}
                </button>
              )}
            </div>
          </div>
          {hasChildren && !isCollapsed && renderTreeRows(item.children)}
        </div>
      );
    });
  };

  return (
    <div className="flex h-full w-full flex-col bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      {/* Top SI-Style Live Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-1.5 text-xs">
        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            disabled={!state.canGoBack}
            onClick={() => postToHost({ type: "HISTORY_BACK" })}
            className="rounded border border-[var(--fs-border)] p-1 disabled:opacity-35 hover:border-cyan-400"
            title="后退焦点历史"
          >
            <ArrowLeft className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            disabled={!state.canGoForward}
            onClick={() => postToHost({ type: "HISTORY_FORWARD" })}
            className="rounded border border-[var(--fs-border)] p-1 disabled:opacity-35 hover:border-cyan-400"
            title="前进焦点历史"
          >
            <ArrowRight className="h-3.5 w-3.5" />
          </button>

          <div className="flex overflow-hidden rounded border border-[var(--fs-border)]">
            <button
              type="button"
              onClick={() => setViewStyle("TREE")}
              className={`flex items-center gap-1 px-2 py-1 text-[11px] font-medium ${
                viewStyle === "TREE"
                  ? "bg-cyan-500/20 text-[var(--fs-accent-text)]"
                  : "text-[var(--fs-muted)] hover:text-[var(--fs-fg)]"
              }`}
              title="Source Insight 风格紧凑大纲树（↑↓←→ Enter 键盘遍历）"
            >
              <ListTree className="h-3 w-3" /> 大纲树
            </button>
            <button
              type="button"
              onClick={() => setViewStyle("GRAPH")}
              className={`flex items-center gap-1 border-l border-[var(--fs-border)] px-2 py-1 text-[11px] font-medium ${
                viewStyle === "GRAPH"
                  ? "bg-cyan-500/20 text-[var(--fs-accent-text)]"
                  : "text-[var(--fs-muted)] hover:text-[var(--fs-fg)]"
              }`}
              title="正交直角箭头鸟瞰图（锁定防误拖 + 悬停链路聚光灯）"
            >
              <GitBranch className="h-3 w-3" /> 鸟瞰图
            </button>
          </div>

          <button
            type="button"
            onClick={() => postToHost({ type: "TOGGLE_LOCK" })}
            className={`flex items-center gap-1 rounded border px-2 py-1 text-[11px] font-medium transition ${
              state.locked
                ? "border-amber-400 bg-amber-500/20 text-[var(--fs-amber-fg)]"
                : "border-[var(--fs-border)] hover:border-cyan-400"
            }`}
            title="锁定后可点击节点跨文件跳转代码而不改变当前焦点"
          >
            {state.locked ? <Lock className="h-3 w-3" /> : <Unlock className="h-3 w-3" />}
            {state.locked ? "已锁定" : "跟随"}
          </button>

          {slice && (
            <button
              type="button"
              onClick={togglePinCurrent}
              className={`flex items-center gap-1 rounded border px-2 py-1 text-[11px] ${
                isCurrentPinned
                  ? "border-cyan-400 bg-cyan-500/20 text-[var(--fs-accent-text)]"
                  : "border-[var(--fs-border)] text-[var(--fs-muted)] hover:border-cyan-400"
              }`}
              title="钉选当前焦点函数，方便在多条主线间快速切换对照"
            >
              <Pin className="h-3 w-3" />
            </button>
          )}

          <button
            type="button"
            onClick={() => {
              const nextOpen = !pathFinderOpen;
              setPathFinderOpen(nextOpen);
              if (nextOpen && slice && !pathStart) {
                setPathStart({ id: slice.center.id, name: slice.center.name });
                setPathStartQuery(slice.center.name);
              }
            }}
            className={`flex items-center gap-1 rounded border px-2 py-1 text-[11px] ${
              pathFinderOpen
                ? "border-cyan-400 bg-cyan-500/20 text-[var(--fs-accent-text)]"
                : "border-[var(--fs-border)] text-[var(--fs-muted)] hover:border-cyan-400"
            }`}
            title="两点调用路径查找（A ➔ B）"
          >
            <Route className="h-3 w-3" /> A➔B
          </button>

          {state.enclosingSymbolId && (
            <button
              type="button"
              onClick={() => postToHost({ type: "SWITCH_TO_ENCLOSING" })}
              className="flex items-center gap-1 rounded border border-cyan-400/40 bg-cyan-500/15 px-2 py-1 text-[11px] text-[var(--fs-accent-text)] hover:bg-cyan-500/25"
              title="切回外层宿主函数"
            >
              <CornerUpLeft className="h-3 w-3" /> 宿主
            </button>
          )}
        </div>

        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => setHelpOpen((v) => !v)}
            className="rounded border border-[var(--fs-border)] p-1 text-[var(--fs-muted)] hover:border-cyan-500 hover:text-[var(--fs-fg)]"
            title="快捷键与操控速查 (?)"
            aria-label="快捷键速查"
          >
            <HelpCircle className="h-3.5 w-3.5" />
          </button>
          <div ref={optionsRef} className="relative">
            <button
              type="button"
              onClick={() => setOptionsOpen((v) => !v)}
              aria-label="视图选项与导出"
              className={`flex items-center gap-1 rounded border px-2 py-1 text-[11px] ${
                optionsOpen
                  ? "border-cyan-500 bg-cyan-500/20 text-[var(--fs-accent-text)]"
                  : "border-[var(--fs-border)] text-[var(--fs-muted)] hover:border-cyan-500 hover:text-[var(--fs-fg)]"
              }`}
              title="视图过滤、展开深度、导出与停靠设置"
            >
              <SlidersHorizontal className="h-3 w-3" />
              选项
              {hiddenByNoiseCount > 0 && (
                <span className="rounded bg-purple-500/20 px-1 text-[9px] font-semibold text-[var(--fs-purple-fg)]">
                  -{hiddenByNoiseCount}
                </span>
              )}
            </button>

            {optionsOpen && (
              <div className="absolute right-0 top-full z-40 mt-1 max-w-[calc(100vw-24px)] w-72 space-y-2 rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5 text-[11px] shadow-xl">
                <div className="flex items-center justify-between border-b border-[var(--fs-border)] pb-1.5">
                  <span className="font-semibold text-[var(--fs-fg)]">显示与深度选项</span>
                  <button
                    type="button"
                    onClick={() => setOptionsOpen(false)}
                    className="text-[var(--fs-muted)] hover:text-[var(--fs-fg)]"
                    aria-label="关闭选项"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>

                <div className="flex flex-wrap gap-1.5">
                  <button
                    type="button"
                    onClick={() => {
                      const next = !hideNoise;
                      setHideNoiseUserSet(true);
                      setHideNoise(next);
                      postToHost({ type: "SET_SLICE_FILTERS", hideNoise: next });
                    }}
                    className={`flex items-center gap-1 rounded border px-2 py-1 text-[10px] ${
                      hideNoise
                        ? "border-purple-500/50 bg-purple-500/15 text-[var(--fs-purple-fg)]"
                        : "border-[var(--fs-border)] text-[var(--fs-muted)]"
                    }`}
                  >
                    <EyeOff className="h-3 w-3" /> 噪点过滤
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      postToHost({
                        type: "SET_SLICE_FILTERS",
                        excludeExternal: !state.excludeExternal,
                      })
                    }
                    className={`rounded border px-2 py-1 text-[10px] ${
                      state.excludeExternal
                        ? "border-rose-500/50 bg-rose-500/15 text-[var(--fs-rose-fg)]"
                        : "border-[var(--fs-border)] text-[var(--fs-muted)]"
                    }`}
                    title="隐藏未定义在源码内的外部库/SDK桩节点"
                  >
                    隐藏外部库
                  </button>
                  <button
                    type="button"
                    onClick={() => setColorMode((m) => (m === "LAYER" ? "MODULE" : "LAYER"))}
                    className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] text-[var(--fs-fg)] hover:border-cyan-500"
                    title="切换节点与 MiniMap 着色模式：架构分层 vs 目录子系统"
                  >
                    <Palette className="h-3 w-3" /> {colorMode === "LAYER" ? "按架构层配色" : "按目录模块配色"}
                  </button>
                  <button
                    type="button"
                    onClick={() => postToHost({ type: "TOGGLE_BIND_EDGES" })}
                    className={`rounded border px-2 py-1 text-[10px] ${
                      state.includeBindEdges
                        ? "border-amber-500/50 bg-amber-500/15 text-[var(--fs-amber-fg)]"
                        : "border-[var(--fs-border)] text-[var(--fs-muted)]"
                    }`}
                  >
                    绑定边
                  </button>
                  <button
                    type="button"
                    onClick={() => setShowStack((v) => !v)}
                    className={`rounded border px-2 py-1 text-[10px] ${
                      showStack
                        ? "border-emerald-500/50 bg-emerald-500/15 text-[var(--fs-emerald-fg)]"
                        : "border-[var(--fs-border)] text-[var(--fs-muted)]"
                    }`}
                  >
                    栈帧
                  </button>
                  {totalLspCount > 0 && (
                    <button
                      type="button"
                      onClick={() => setFuseLsp((v) => !v)}
                      className={`flex items-center gap-1 rounded border px-2 py-1 text-[10px] ${
                        fuseLsp
                          ? "border-emerald-500/50 bg-emerald-500/15 text-[var(--fs-emerald-fg)]"
                          : "border-[var(--fs-border)] text-[var(--fs-muted)]"
                      }`}
                    >
                      <Sparkles className="h-3 w-3" /> LSP ({totalLspCount})
                    </button>
                  )}
                </div>

                {/* Upstream / Downstream depth controls */}
                <div className="flex items-center justify-between gap-2 border-t border-[var(--fs-border)] pt-2 text-[10px]">
                  <span className="text-[var(--fs-muted)]">展开深度</span>
                  <div className="flex items-center gap-1">
                    <span className="text-[var(--fs-sky-fg)]">上:{state.upstreamDepth ?? 1}</span>
                    <button
                      type="button"
                      onClick={() => postToHost({ type: "EXPAND_DIRECTION", direction: "UPSTREAM", delta: -1 })}
                      className="rounded border border-[var(--fs-border)] px-1 hover:border-cyan-500"
                      title="减少上游深度"
                    >
                      -
                    </button>
                    <button
                      type="button"
                      onClick={() => postToHost({ type: "EXPAND_DIRECTION", direction: "UPSTREAM", delta: 1 })}
                      className="rounded border border-[var(--fs-border)] px-1 hover:border-cyan-500"
                      title="增加上游深度"
                    >
                      +
                    </button>
                    <span className="ml-1 text-[var(--fs-amber-fg)]">下:{state.downstreamDepth ?? 2}</span>
                    <button
                      type="button"
                      onClick={() => postToHost({ type: "EXPAND_DIRECTION", direction: "DOWNSTREAM", delta: -1 })}
                      className="rounded border border-[var(--fs-border)] px-1 hover:border-cyan-500"
                      title="减少下游深度"
                    >
                      -
                    </button>
                    <button
                      type="button"
                      onClick={() => postToHost({ type: "EXPAND_DIRECTION", direction: "DOWNSTREAM", delta: 1 })}
                      className="rounded border border-[var(--fs-border)] px-1 hover:border-cyan-500"
                      title="增加下游深度"
                    >
                      +
                    </button>
                    <button
                      type="button"
                      onClick={() => postToHost({ type: "EXPAND_DIRECTION", direction: "RESET" })}
                      className="ml-1 rounded border border-[var(--fs-border)] p-0.5 hover:border-cyan-500"
                      title="重置深度与展开"
                    >
                      <RotateCcw className="h-2.5 w-2.5" />
                    </button>
                  </div>
                </div>

                {/* Export & Dock actions */}
                <div className="flex flex-wrap items-center gap-1.5 border-t border-[var(--fs-border)] pt-2">
                  {slice && (
                    <>
                      <button
                        type="button"
                        onClick={() => {
                          setOptionsOpen(false);
                          handleExportMermaid();
                        }}
                        className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] hover:border-cyan-500"
                      >
                        <FileCode className="h-3 w-3" /> 导出 Mermaid
                      </button>
                      <button
                        type="button"
                        onClick={() => {
                          setOptionsOpen(false);
                          handleExportSvg();
                        }}
                        className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] hover:border-cyan-500"
                      >
                        <Download className="h-3 w-3" /> SVG
                      </button>
                      <button
                        type="button"
                        onClick={() => {
                          setOptionsOpen(false);
                          void handleExportPng();
                        }}
                        className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] hover:border-cyan-500"
                      >
                        <ImageIcon className="h-3 w-3" /> PNG (2x)
                      </button>
                    </>
                  )}
                  <button
                    type="button"
                    onClick={() => {
                      setOptionsOpen(false);
                      postToHost({
                        type: "DOCK_LOCATION",
                        location: state.isBottomDocked ? "beside" : "bottom",
                      });
                    }}
                    className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] hover:border-cyan-500"
                  >
                    {state.isBottomDocked ? (
                      <>
                        <PanelRight className="h-3 w-3" /> 停靠右侧
                      </>
                    ) : (
                      <>
                        <PanelBottom className="h-3 w-3" /> 停靠底部
                      </>
                    )}
                  </button>
                </div>

                {/* Manage excluded directories */}
                {(state.excludedDirs?.length ?? 0) > 0 && (
                  <div className="border-t border-[var(--fs-border)] pt-2">
                    <div className="mb-1 text-[10px] text-[var(--fs-muted)]">
                      已屏蔽目录 ({state.excludedDirs!.length}，点击 × 恢复)
                    </div>
                    <div className="flex max-h-20 flex-wrap gap-1 overflow-y-auto">
                      {state.excludedDirs!.map((dir) => (
                        <span
                          key={dir}
                          className="inline-flex items-center gap-1 rounded bg-rose-500/15 px-1.5 py-0.5 font-mono text-[9px] text-[var(--fs-rose-fg)]"
                        >
                          {dir}
                          <button
                            type="button"
                            onClick={() =>
                              postToHost({
                                type: "SET_SLICE_FILTERS",
                                excludedDirs: state.excludedDirs!.filter((d) => d !== dir),
                              })
                            }
                            aria-label={`恢复目录 ${dir}`}
                          >
                            <X className="h-2.5 w-2.5" />
                          </button>
                        </span>
                      ))}
                    </div>
                  </div>
                )}

                {/* Manage noise filter patterns */}
                {(state.noisePatterns?.length ?? 0) > 0 && (
                  <div className="border-t border-[var(--fs-border)] pt-2">
                    <div className="mb-1 text-[10px] text-[var(--fs-muted)]">
                      噪点规则 ({state.noisePatterns!.length}，点击 × 移除)
                    </div>
                    <div className="flex max-h-24 flex-wrap gap-1 overflow-y-auto">
                      {state.noisePatterns!.map((pat) => (
                        <span
                          key={pat}
                          className="inline-flex items-center gap-1 rounded bg-[var(--fs-chip-bg)] px-1.5 py-0.5 font-mono text-[9px]"
                        >
                          {pat}
                          <button
                            type="button"
                            onClick={() => postToHost({ type: "REMOVE_NOISE_FILTER", pattern: pat })}
                            className="hover:text-[var(--fs-rose-fg)]"
                            aria-label={`移除规则 ${pat}`}
                          >
                            <X className="h-2.5 w-2.5" />
                          </button>
                        </span>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>

          <button
            type="button"
            onClick={() => postToHost({ type: "SET_UI_MODE", mode: "STUDIO" })}
            className="flex items-center gap-1 rounded bg-[var(--fs-btn-bg)] px-2.5 py-1 text-[11px] font-semibold text-[var(--fs-btn-fg)] hover:opacity-90"
          >
            <Compass className="h-3.5 w-3.5" />
            全景台
          </button>
        </div>
      </div>

      {/* History Breadcrumb Bar */}
      {(state.historyEntries?.length ?? 0) > 1 && (
        <div className="flex items-center gap-1 overflow-x-auto border-b border-[var(--fs-border)] bg-[var(--fs-bg)] px-3 py-1 text-[10px]">
          <span className="shrink-0 text-[var(--fs-muted)]">历史:</span>
          {state.historyEntries!.map((h, idx) => {
            const isCur = idx === (state.historyIndex ?? -1);
            const prefix = h.kind === "GLOBAL_VAR" ? "◆ " : h.kind === "TYPE_DEF" ? "□ " : "";
            return (
              <React.Fragment key={`${h.kind}_${h.id}_${idx}`}>
                <button
                  type="button"
                  onClick={() => postToHost({ type: "NAVIGATE_HISTORY_INDEX", index: idx })}
                  className={`max-w-[140px] shrink-0 truncate rounded px-1.5 py-0.5 font-mono transition ${
                    isCur
                      ? "bg-cyan-500/20 font-semibold text-[var(--fs-accent-text)]"
                      : "text-[var(--fs-muted)] hover:bg-[var(--fs-chip-bg)] hover:text-[var(--fs-fg)]"
                  }`}
                  title={`${h.label} (${h.kind})`}
                >
                  {prefix}
                  {h.label}
                </button>
                {idx + 1 < state.historyEntries!.length && (
                  <span className="text-[var(--fs-muted)]/50">›</span>
                )}
              </React.Fragment>
            );
          })}
        </div>
      )}

      {/* Pinned Focus Tabs Bar (persisted in Extension workspaceState across dock switches) */}
      {pinnedSymbols.length > 0 && (
        <div className="flex items-center gap-1.5 overflow-x-auto border-b border-[var(--fs-border)] bg-[var(--fs-panel)]/70 px-3 py-1 text-[10px]">
          <span className="shrink-0 text-[var(--fs-muted)]">📌 钉选:</span>
          {pinnedSymbols.map((p) => {
            const active = slice?.center.id === p.id;
            return (
              <div
                key={p.id}
                title={`${p.qualifiedName || p.name}() — ${p.file}`}
                className={`flex shrink-0 items-center gap-1 rounded border px-1.5 py-0.5 font-mono ${
                  active
                    ? "border-cyan-500 bg-cyan-500/20 text-[var(--fs-accent-text)]"
                    : "border-[var(--fs-border)] text-[var(--fs-fg)] hover:border-cyan-500"
                }`}
              >
                <button
                  type="button"
                  onClick={() => postToHost({ type: "FOCUS_SYMBOL", symbolId: p.id })}
                >
                  {p.qualifiedName && p.qualifiedName !== p.name ? p.qualifiedName : p.name}()
                </button>
                <button
                  type="button"
                  onClick={() =>
                    postToHost({
                      type: "UPDATE_PINS",
                      pins: pinnedSymbols.filter((x) => x.id !== p.id),
                    })
                  }
                  aria-label={`取消钉选 ${p.name}`}
                  className="text-[var(--fs-muted)] hover:text-[var(--fs-rose-fg)]"
                >
                  <X className="h-2.5 w-2.5" />
                </button>
              </div>
            );
          })}
        </div>
      )}

      {/* A -> B Path Finder Drawer */}
      {pathFinderOpen && (
        <div
          className="border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-xs space-y-2"
          onKeyDown={(e) => {
            if (e.key === "Escape") setActiveSearchSlot(null);
          }}
        >
          <div className="flex flex-wrap items-center gap-1.5">
            <div className="relative flex-1 min-w-[130px]">
              <input
                type="text"
                value={pathStartQuery}
                onFocus={() => {
                  setActiveSearchSlot("start");
                  triggerDebouncedSymbolSearch("start", pathStartQuery);
                }}
                onBlur={() => {
                  window.setTimeout(() => setActiveSearchSlot((cur) => (cur === "start" ? null : cur)), 160);
                }}
                onChange={(e) => {
                  const v = e.target.value;
                  setPathStartQuery(v);
                  setPathStart(null);
                  setHighlightedPathIdx(null);
                  setActiveSearchSlot("start");
                  triggerDebouncedSymbolSearch("start", v);
                }}
                placeholder="起点函数 A..."
                className="w-full rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] px-2 py-1 font-mono text-[11px]"
              />
              {activeSearchSlot === "start" && symbolSearchResults.slot === "start" && symbolSearchResults.symbols.length > 0 && (
                <div className="absolute left-0 right-0 top-full z-30 mt-0.5 max-h-40 overflow-y-auto rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] shadow-lg">
                  {symbolSearchResults.symbols.map((s) => (
                    <button
                      key={s.id}
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setPathStart({ id: s.id, name: s.qualifiedName || s.name });
                        setPathStartQuery(`${s.qualifiedName || s.name} (${s.file})`);
                        setActiveSearchSlot(null);
                      }}
                      className="flex w-full items-center justify-between px-2 py-1 text-left font-mono text-[10px] hover:bg-[var(--fs-chip-bg)]"
                    >
                      <span className="truncate">{s.qualifiedName || s.name}()</span>
                      <span className="ml-2 shrink-0 text-[var(--fs-muted)]">{s.file}</span>
                    </button>
                  ))}
                </div>
              )}
            </div>

            <button
              type="button"
              onClick={() => {
                setPathStart(pathEnd);
                setPathEnd(pathStart);
                setPathStartQuery(pathEndQuery);
                setPathEndQuery(pathStartQuery);
                setHighlightedPathIdx(null);
              }}
              aria-label="互换起终点"
              className="rounded border border-[var(--fs-border)] p-1 text-[var(--fs-muted)] hover:border-cyan-500 hover:text-[var(--fs-fg)]"
              title="互换起点 A 与终点 B"
            >
              <ArrowLeftRight className="h-3 w-3" />
            </button>

            <div className="relative flex-1 min-w-[130px]">
              <input
                type="text"
                value={pathEndQuery}
                onFocus={() => {
                  setActiveSearchSlot("end");
                  triggerDebouncedSymbolSearch("end", pathEndQuery);
                }}
                onBlur={() => {
                  window.setTimeout(() => setActiveSearchSlot((cur) => (cur === "end" ? null : cur)), 160);
                }}
                onChange={(e) => {
                  const v = e.target.value;
                  setPathEndQuery(v);
                  setPathEnd(null);
                  setHighlightedPathIdx(null);
                  setActiveSearchSlot("end");
                  triggerDebouncedSymbolSearch("end", v);
                }}
                placeholder="终点函数 B..."
                className="w-full rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] px-2 py-1 font-mono text-[11px]"
              />
              {activeSearchSlot === "end" && symbolSearchResults.slot === "end" && symbolSearchResults.symbols.length > 0 && (
                <div className="absolute left-0 right-0 top-full z-30 mt-0.5 max-h-40 overflow-y-auto rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] shadow-lg">
                  {symbolSearchResults.symbols.map((s) => (
                    <button
                      key={s.id}
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setPathEnd({ id: s.id, name: s.qualifiedName || s.name });
                        setPathEndQuery(`${s.qualifiedName || s.name} (${s.file})`);
                        setActiveSearchSlot(null);
                      }}
                      className="flex w-full items-center justify-between px-2 py-1 text-left font-mono text-[10px] hover:bg-[var(--fs-chip-bg)]"
                    >
                      <span className="truncate">{s.qualifiedName || s.name}()</span>
                      <span className="ml-2 shrink-0 text-[var(--fs-muted)]">{s.file}</span>
                    </button>
                  ))}
                </div>
              )}
            </div>

            <select
              value={pathMaxHops}
              onChange={(e) => setPathMaxHops(Number(e.target.value))}
              className="rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] px-1 py-1 font-mono text-[10px]"
              title="最大搜索跳数"
              aria-label="最大跳数"
            >
              {[6, 10, 12, 16, 20].map((h) => (
                <option key={h} value={h}>
                  ≤{h}跳
                </option>
              ))}
            </select>

            <button
              type="button"
              disabled={!pathStart || !pathEnd || pathSearching}
              onClick={() => {
                if (pathStart && pathEnd) {
                  setActiveSearchSlot(null);
                  setHighlightedPathIdx(null);
                  setPathSearching(true);
                  postToHost({
                    type: "FIND_PATHS",
                    fromSymbolId: pathStart.id,
                    toSymbolId: pathEnd.id,
                    maxHops: pathMaxHops,
                  });
                }
              }}
              className="rounded bg-[var(--fs-btn-bg)] px-2.5 py-1 text-[11px] font-semibold text-[var(--fs-btn-fg)] disabled:opacity-40"
            >
              {pathSearching ? "搜索中..." : "查找路径"}
            </button>
            <button
              type="button"
              onClick={() => {
                setPathFinderOpen(false);
                setActiveSearchSlot(null);
                setHighlightedPathIdx(null);
                onClearPathResult();
              }}
              aria-label="关闭路径查找"
              className="text-[var(--fs-muted)] hover:text-[var(--fs-fg)]"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>

          {pathFinderError && (
            <div className="text-[11px] text-[var(--fs-danger-fg)]">{pathFinderError}</div>
          )}

          {pathFinderResult && (
            <div className="max-h-44 space-y-1.5 overflow-y-auto pt-1">
              {pathFinderResult.paths.length === 0 ? (
                <div className="text-[11px] text-[var(--fs-muted)]">
                  在 {pathMaxHops} 跳以内未发现可达调用路径（可尝试勾选“绑定边”或提高跳数上限）。
                </div>
              ) : (
                pathFinderResult.paths.map((p, idx) => {
                  const nMap = new Map(pathFinderResult.nodes.map((n) => [n.id, n]));
                  const isActiveHighlight = highlightedPathIdx === idx;
                  return (
                    <div
                      key={idx}
                      className={`rounded border px-2 py-1.5 text-[10px] ${
                        isActiveHighlight
                          ? "border-amber-500 bg-amber-500/10"
                          : "border-[var(--fs-border)] bg-[var(--fs-bg)]"
                      }`}
                    >
                      <div className="mb-1 flex items-center justify-between text-[var(--fs-muted)]">
                        <span className="flex items-center gap-1.5">
                          路径 #{idx + 1} · {p.hopCount} 跳
                          {p.hasAsyncHop && (
                            <span className="rounded bg-amber-500/20 px-1 text-[var(--fs-amber-fg)]">
                              含异步/虚函数跳
                            </span>
                          )}
                          <button
                            type="button"
                            onClick={() => {
                              if (isActiveHighlight) {
                                setHighlightedPathIdx(null);
                              } else {
                                setHighlightedPathIdx(idx);
                                setViewStyle("GRAPH");
                              }
                            }}
                            className="rounded border border-[var(--fs-border)] px-1 py-0 text-[9px] text-[var(--fs-accent-text)] hover:border-cyan-500"
                          >
                            {isActiveHighlight ? "退出路径图" : "查看路径图"}
                          </button>
                          <button
                            type="button"
                            onClick={() =>
                              postToHost({
                                type: "EXPORT_MERMAID",
                                title: `path_${idx + 1}`,
                                content: buildPathMermaid(
                                  pathFinderResult.nodes,
                                  pathFinderResult.edges,
                                  p.nodeIds,
                                  p.edgeIds,
                                  `${pathStart?.name ?? "A"}() -> ${pathEnd?.name ?? "B"}() (路径 #${idx + 1})`
                                ),
                              })
                            }
                            className="rounded border border-[var(--fs-border)] px-1 py-0 text-[9px] text-[var(--fs-muted)] hover:border-cyan-500 hover:text-[var(--fs-fg)]"
                            title="导出此路径为 Mermaid"
                          >
                            导出
                          </button>
                        </span>
                        <span className="font-mono">累计栈 ~{p.totalStackBytes}B</span>
                      </div>
                      <div className="flex flex-wrap items-center gap-1 font-mono">
                        {p.nodeIds.map((nid, ni) => {
                          const node = nMap.get(nid);
                          return (
                            <React.Fragment key={`${idx}_${ni}_${nid}`}>
                              <button
                                type="button"
                                onClick={() => {
                                  if (node?.absPath) {
                                    postToHost({
                                      type: "JUMP_TO_SOURCE",
                                      absPath: node.absPath,
                                      line: node.lineStart,
                                    });
                                  }
                                }}
                                onDoubleClick={() => postToHost({ type: "FOCUS_SYMBOL", symbolId: nid })}
                                className="rounded border border-[var(--fs-border)] px-1 py-0.5 hover:border-cyan-400"
                              >
                                {node?.name ?? nid}()
                              </button>
                              {ni + 1 < p.nodeIds.length && (
                                <span className="text-[var(--fs-accent-text)]">→</span>
                              )}
                            </React.Fragment>
                          );
                        })}
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          )}
        </div>
      )}

      {/* Subheader summary + Search */}
      {slice && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--fs-border)] px-3 py-1 text-[11px] text-[var(--fs-muted)]">
          <div className="flex min-w-0 items-center gap-1.5 truncate">
            <span>焦点:</span>
            <span className="truncate font-mono font-semibold text-[var(--fs-accent-text)]">
              {formatShortQualified(slice.center)}()
            </span>
            <span>·</span>
            <span>上游 {slice.totalIncoming}</span>
            <span>/</span>
            <span>下游 {slice.totalOutgoing}</span>
            {hiddenByNoiseCount > 0 && (
              <button
                type="button"
                onClick={() => {
                  setHideNoiseUserSet(true);
                  setHideNoise(false);
                  postToHost({ type: "SET_SLICE_FILTERS", hideNoise: false });
                }}
                className="rounded bg-purple-500/15 px-1.5 py-0 text-[9px] text-[var(--fs-purple-fg)] hover:bg-purple-500/25"
                title="点击临时显示被噪点过滤隐藏的节点"
              >
                已过滤 {hiddenByNoiseCount}
              </button>
            )}
          </div>
          <div className="flex items-center gap-2">
            <div className="relative flex items-center">
              <Search className="pointer-events-none absolute left-1.5 h-3 w-3 text-[var(--fs-muted)]" />
              <input
                ref={searchInputRef}
                type="text"
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder="过滤高亮 (/)..."
                className="w-32 rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] py-0.5 pl-5 pr-5 text-[10px] text-[var(--fs-fg)] outline-none focus:border-cyan-400"
              />
              {searchQuery && (
                <button
                  type="button"
                  onClick={() => setSearchQuery("")}
                  className="absolute right-1 text-[var(--fs-muted)] hover:text-[var(--fs-fg)]"
                >
                  <X className="h-2.5 w-2.5" />
                </button>
              )}
            </div>
            {state.readyInfo && (
              <span className="shrink-0 font-mono text-[10px]">
                {state.readyInfo.domainProfile}
              </span>
            )}
          </div>
        </div>
      )}

      {/* Main Content */}
      <div
        className="relative flex-1 min-h-0 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-cyan-500/40"
        tabIndex={0}
        onKeyDown={handleTreeKeyDown}
      >
        {!slice ? (
          <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center text-xs text-[var(--fs-muted)]">
            <p className="text-sm font-semibold text-[var(--fs-fg)]">FlowSight — 光标即焦点实时关系图</p>
            <p className="max-w-md">
              在左侧 C / C++ 编辑器中点击任意函数、全局变量或结构体，此处将实时展示关系透视：
            </p>
            <p className="font-mono text-[11px] text-[var(--fs-accent-text)]">
              ▲ Called By 上游触发 ➔ ★ 当前焦点 ➔ ▼ Calls 下游调用/回调
            </p>
            <div className="mt-1 flex flex-wrap items-center justify-center gap-2">
              <button
                type="button"
                onClick={() => postToHost({ type: "OPEN_SEARCH_PICKER" })}
                className="flex items-center gap-1.5 rounded border border-cyan-500/50 bg-cyan-500/15 px-3 py-1.5 text-[11px] font-semibold text-[var(--fs-accent-text)] hover:bg-cyan-500/25"
              >
                <Search className="h-3.5 w-3.5" /> 搜索全局符号 (Alt+Shift+F)
              </button>
              <button
                type="button"
                onClick={() => postToHost({ type: "REQUEST_REINDEX" })}
                className="flex items-center gap-1.5 rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-1.5 text-[11px] text-[var(--fs-fg)] hover:border-cyan-500"
              >
                <RefreshCw className="h-3.5 w-3.5" /> 重新索引工程
              </button>
            </div>
          </div>
        ) : viewStyle === "TREE" ? (
          <div ref={treeContainerRef} className="h-full overflow-y-auto px-2 py-2 space-y-2">
            {/* Upstream Called By */}
            <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)]/60">
              <button
                type="button"
                onClick={() => setUpstreamOpen((v) => !v)}
                className="flex w-full items-center justify-between px-2.5 py-1.5 text-[11px] font-semibold text-[var(--fs-sky-fg)] hover:bg-[var(--fs-chip-bg)]"
              >
                <span className="flex items-center gap-1">
                  {upstreamOpen ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
                  ▲ Called By · 上游触发 ({slice.totalIncoming})
                </span>
                <span className="text-[10px] font-normal text-[var(--fs-muted)]">↑↓浏览 · Enter跳源码 · 双击设焦点</span>
              </button>
              {upstreamOpen && (
                <div className="border-t border-[var(--fs-border)] py-1">
                  {upstreamTree.length === 0 ? (
                    <div className="px-3 py-1.5 text-[10px] text-[var(--fs-muted)]">暂无上游调用（可能是顶层入口或已被过滤）</div>
                  ) : (
                    renderTreeRows(upstreamTree)
                  )}
                </div>
              )}
            </div>

            {/* Center Focus Card */}
            <div className="rounded-lg border border-cyan-400/70 bg-cyan-500/10 px-3 py-2">
              <div className="flex items-center justify-between gap-2">
                <div
                  onClick={() => {
                    if (slice.center.absPath) {
                      postToHost({
                        type: "JUMP_TO_SOURCE",
                        absPath: slice.center.absPath,
                        line: slice.center.lineStart,
                      });
                    }
                  }}
                  className="flex min-w-0 cursor-pointer items-center gap-1.5"
                >
                  <span className="text-xs text-[var(--fs-accent-text)]">★</span>
                  <span className="truncate font-mono text-xs font-bold text-[var(--fs-accent-text)]">
                    {slice.center.qualifiedName || slice.center.name}()
                  </span>
                </div>
                <div className="flex shrink-0 items-center gap-1.5 text-[10px] text-[var(--fs-muted)]">
                  <span className="font-mono">{slice.center.file}:{slice.center.lineStart}</span>
                  {showStack && !slice.center.isExternal && (
                    <span className="rounded bg-[var(--fs-chip-bg)] px-1.5 py-0.5 font-mono">
                      ~{slice.center.stackBytes}B
                    </span>
                  )}
                </div>
              </div>
              {slice.center.candidates && slice.center.candidates.length > 1 && (
                <select
                  value={slice.center.id}
                  onChange={(e) => postToHost({ type: "FOCUS_SYMBOL", symbolId: e.target.value })}
                  className="mt-1.5 w-full rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] px-1.5 py-0.5 text-[10px] text-[var(--fs-fg)]"
                >
                  {slice.center.candidates.map((cid) => (
                    <option key={cid} value={cid}>
                      实现: {cid.split("#")[1] ?? cid}
                    </option>
                  ))}
                </select>
              )}
            </div>

            {/* Downstream Calls */}
            <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)]/60">
              <button
                type="button"
                onClick={() => setDownstreamOpen((v) => !v)}
                className="flex w-full items-center justify-between px-2.5 py-1.5 text-[11px] font-semibold text-[var(--fs-amber-fg)] hover:bg-[var(--fs-chip-bg)]"
              >
                <span className="flex items-center gap-1">
                  {downstreamOpen ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
                  ▼ Calls · 下游调用 ({slice.totalOutgoing})
                </span>
                <span className="text-[10px] font-normal text-[var(--fs-muted)]">按源码行号顺序排列</span>
              </button>
              {downstreamOpen && (
                <div className="border-t border-[var(--fs-border)] py-1">
                  {downstreamTree.length === 0 ? (
                    <div className="px-3 py-1.5 text-[10px] text-[var(--fs-muted)]">暂无下游调用（叶子函数或已被噪点过滤）</div>
                  ) : (
                    renderTreeRows(downstreamTree)
                  )}
                </div>
              )}
            </div>
          </div>
        ) : (
          <ReactFlowProvider>
            <ReactFlow
              nodes={nodes}
              edges={edges}
              nodeTypes={nodeTypes}
              edgeTypes={edgeTypes}
              nodesDraggable={false}
              panOnScroll
              zoomOnScroll={false}
              fitView
              fitViewOptions={{ padding: 0.16 }}
              minZoom={0.3}
              maxZoom={2}
              onNodeMouseEnter={(_, node) => setHoveredNodeId(node.id)}
              onNodeMouseLeave={() => setHoveredNodeId(null)}
              onEdgeMouseEnter={(_, edge) => setHoveredEdgeId(edge.id)}
              onEdgeMouseLeave={() => setHoveredEdgeId(null)}
              onNodeClick={(_, node) => {
                const sym = (node.data as ButterflyNodeData).symbol;
                if (sym.absPath) {
                  postToHost({
                    type: "JUMP_TO_SOURCE",
                    absPath: sym.absPath,
                    line: sym.lineStart,
                  });
                }
              }}
              onNodeDoubleClick={(_, node) => {
                if (!node.id.startsWith("lsp:")) {
                  postToHost({ type: "FOCUS_SYMBOL", symbolId: node.id });
                }
              }}
              onNodeContextMenu={(e, node) => {
                e.preventDefault();
                setContextMenu({
                  x: e.clientX,
                  y: e.clientY,
                  symbol: (node.data as ButterflyNodeData).symbol,
                  isLsp: node.id.startsWith("lsp:"),
                });
              }}
              onEdgeClick={(_, edge) => {
                const ed = edge.data as RelationEdgeCustomData | undefined;
                const edgePool =
                  baseLayout.isPathSubgraph && activePathSubgraph
                    ? activePathSubgraph.edges
                    : slice.edges;
                const nodePool =
                  baseLayout.isPathSubgraph && activePathSubgraph
                    ? activePathSubgraph.nodes
                    : [slice.center, ...slice.upstreamNodes, ...slice.downstreamNodes];
                const found = edgePool.find((x) => x.id === edge.id);
                const msgParts = [
                  ed?.registeredAt ? `溯源: ${ed.registeredAt}` : "",
                  ed?.conditions?.length ? `条件: ${ed.conditions.join(" && ")}` : "",
                ].filter(Boolean);

                const srcNode = nodePool.find((n) => n.id === edge.source);

                setSelectedEdgeDetail({
                  label: ed?.label,
                  registeredAt: ed?.registeredAt,
                  conditions: ed?.conditions ?? [],
                  absPath: srcNode?.absPath,
                  line: found?.callSiteLine,
                });

                if (srcNode?.absPath && found?.callSiteLine) {
                  postToHost({
                    type: "JUMP_TO_SOURCE",
                    absPath: srcNode.absPath,
                    line: found.callSiteLine,
                    conditionHint: msgParts.join(" · "),
                  });
                }
              }}
            >
              <AutoFitOnFocus
                focusKey={
                  baseLayout.isPathSubgraph
                    ? `path:${highlightedPathIdx}`
                    : `sym:${slice.center.id}`
                }
              />
              <Background gap={20} size={1} color="var(--fs-grid-dot)" />
              <Controls showInteractive={false} />
              {!state.isBottomDocked && (
                <MiniMap
                  pannable
                  zoomable
                  style={{ background: "var(--fs-panel)", border: "1px solid var(--fs-border)" }}
                  nodeColor={(n) => {
                    const nd = n.data as ButterflyNodeData | undefined;
                    if (!nd) return "#38bdf8";
                    if (nd.role === "CENTER") return "#06b6d4";
                    return nd.accentHex || layerColorHex(nd.symbol.layer);
                  }}
                  maskColor="var(--fs-minimap-mask)"
                />
              )}
            </ReactFlow>
            {baseLayout.isPathSubgraph && pathFinderResult && highlightedPathIdx != null && (
              <div className="absolute left-3 top-3 z-20 flex flex-wrap items-center gap-2 rounded-lg border border-amber-500/60 bg-[var(--fs-panel)]/95 px-2.5 py-1.5 text-[11px] shadow-lg">
                <span className="font-semibold text-[var(--fs-amber-fg)]">
                  🛣️ 路径子图 #{highlightedPathIdx + 1}/{pathFinderResult.paths.length}
                </span>
                {pathFinderResult.paths.length > 1 && (
                  <div className="flex items-center gap-1">
                    <button
                      type="button"
                      onClick={() =>
                        setHighlightedPathIdx(
                          (highlightedPathIdx - 1 + pathFinderResult.paths.length) %
                            pathFinderResult.paths.length
                        )
                      }
                      className="rounded border border-[var(--fs-border)] px-1.5 py-0.5 text-[10px] hover:border-cyan-500"
                    >
                      上一条
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        setHighlightedPathIdx((highlightedPathIdx + 1) % pathFinderResult.paths.length)
                      }
                      className="rounded border border-[var(--fs-border)] px-1.5 py-0.5 text-[10px] hover:border-cyan-500"
                    >
                      下一条
                    </button>
                  </div>
                )}
                <button
                  type="button"
                  onClick={() => setHighlightedPathIdx(null)}
                  className="rounded border border-amber-500/40 bg-amber-500/15 px-1.5 py-0.5 text-[10px] text-[var(--fs-amber-fg)] hover:bg-amber-500/25"
                >
                  退出路径图
                </button>
              </div>
            )}
            {selectedEdgeDetail && (
              <div className="absolute top-3 right-3 z-20 max-w-sm rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5 text-[11px] shadow-lg">
                <div className="flex items-center justify-between gap-2">
                  <span className="font-mono font-semibold text-[var(--fs-accent-text)]">
                    {selectedEdgeDetail.label || "调用关系详情"}
                  </span>
                  <button
                    type="button"
                    onClick={() => setSelectedEdgeDetail(null)}
                    aria-label="关闭边详情"
                    className="text-[var(--fs-muted)] hover:text-[var(--fs-fg)]"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>
                {selectedEdgeDetail.registeredAt && (
                  <div className="mt-1 break-all font-mono text-[10px] text-[var(--fs-amber-fg)]">
                    溯源: {selectedEdgeDetail.registeredAt}
                  </div>
                )}
                {selectedEdgeDetail.conditions.length > 0 && (
                  <div className="mt-1 break-all font-mono text-[10px] text-[var(--fs-muted)]">
                    守卫条件: {selectedEdgeDetail.conditions.join(" && ")}
                  </div>
                )}
              </div>
            )}
          </ReactFlowProvider>
        )}
      </div>

      {/* Unified Right-Click Node Context Menu (Graph & Tree) */}
      {contextMenu && (
        <div
          style={{
            left: Math.max(8, Math.min(contextMenu.x, window.innerWidth - 205)),
            top: Math.max(8, Math.min(contextMenu.y, window.innerHeight - 260)),
          }}
          onMouseDown={(e) => e.stopPropagation()}
          className="fixed z-50 w-48 rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] py-1 text-[11px] shadow-2xl"
        >
          <div className="truncate border-b border-[var(--fs-border)] px-2.5 py-1 font-mono text-[10px] font-semibold text-[var(--fs-accent-text)]">
            {formatShortQualified(contextMenu.symbol)}()
          </div>
          {!contextMenu.isLsp && (
            <button
              type="button"
              onClick={() => {
                postToHost({ type: "FOCUS_SYMBOL", symbolId: contextMenu.symbol.id });
                setContextMenu(null);
              }}
              className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left hover:bg-[var(--fs-chip-bg)]"
            >
              <GitBranch className="h-3 w-3 text-[var(--fs-accent-text)]" /> 设为当前焦点
            </button>
          )}
          {!contextMenu.isLsp && (
            <>
              <button
                type="button"
                onClick={() => {
                  setPathFinderOpen(true);
                  setPathStart({ id: contextMenu.symbol.id, name: contextMenu.symbol.name });
                  setPathStartQuery(contextMenu.symbol.name);
                  setContextMenu(null);
                }}
                className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left hover:bg-[var(--fs-chip-bg)]"
              >
                <Route className="h-3 w-3 text-[var(--fs-sky-fg)]" /> 设为 A➔B 路径起点
              </button>
              <button
                type="button"
                onClick={() => {
                  setPathFinderOpen(true);
                  setPathEnd({ id: contextMenu.symbol.id, name: contextMenu.symbol.name });
                  setPathEndQuery(contextMenu.symbol.name);
                  setContextMenu(null);
                }}
                className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left hover:bg-[var(--fs-chip-bg)]"
              >
                <Route className="h-3 w-3 text-[var(--fs-amber-fg)]" /> 设为 A➔B 路径终点
              </button>
              <button
                type="button"
                onClick={() => {
                  const next = [
                    ...pinnedSymbols.filter((p) => p.id !== contextMenu.symbol.id),
                    {
                      id: contextMenu.symbol.id,
                      name: contextMenu.symbol.name,
                      qualifiedName: contextMenu.symbol.qualifiedName,
                      file: contextMenu.symbol.file,
                    },
                  ].slice(-10);
                  postToHost({ type: "UPDATE_PINS", pins: next });
                  setContextMenu(null);
                }}
                className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left hover:bg-[var(--fs-chip-bg)]"
              >
                <Pin className="h-3 w-3 text-[var(--fs-accent-text)]" /> 钉选到顶部标签
              </button>
              <button
                type="button"
                onClick={() => {
                  postToHost({ type: "OPEN_IN_STUDIO", symbolId: contextMenu.symbol.id });
                  setContextMenu(null);
                }}
                className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left hover:bg-[var(--fs-chip-bg)]"
              >
                <Compass className="h-3 w-3 text-[var(--fs-emerald-fg)]" /> 在全景台 Studio 打开
              </button>
            </>
          )}
          <button
            type="button"
            onClick={() => {
              postToHost({
                type: "COPY_TEXT",
                text: contextMenu.symbol.signature || `${contextMenu.symbol.qualifiedName}()`,
                label: "函数签名",
              });
              setContextMenu(null);
            }}
            className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left hover:bg-[var(--fs-chip-bg)]"
          >
            <Copy className="h-3 w-3 text-[var(--fs-muted)]" /> 复制函数签名
          </button>
          <div className="my-1 border-t border-[var(--fs-border)]" />
          <button
            type="button"
            onClick={() => {
              postToHost({ type: "ADD_NOISE_FILTER", name: contextMenu.symbol.name });
              setContextMenu(null);
            }}
            className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-[var(--fs-purple-fg)] hover:bg-[var(--fs-chip-bg)]"
          >
            <EyeOff className="h-3 w-3" /> 屏蔽此噪点函数
          </button>
          {contextMenu.symbol.file &&
            !contextMenu.symbol.isExternal &&
            Boolean(dirOfFile(contextMenu.symbol.file)) && (
              <button
                type="button"
                onClick={() => {
                  postToHost({ type: "ADD_EXCLUDED_DIR", dir: dirOfFile(contextMenu.symbol.file) });
                  setContextMenu(null);
                }}
                className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-[var(--fs-rose-fg)] hover:bg-[var(--fs-chip-bg)]"
              >
                <FolderX className="h-3 w-3" /> 屏蔽目录 ({dirOfFile(contextMenu.symbol.file)})
              </button>
            )}
        </div>
      )}

      {/* Shortcut Help Overlay (?) */}
      {helpOpen && (
        <div
          onClick={() => setHelpOpen(false)}
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
        >
          <div
            onClick={(e) => e.stopPropagation()}
            className="w-full max-w-sm rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-3 text-xs shadow-2xl space-y-2"
          >
            <div className="flex items-center justify-between border-b border-[var(--fs-border)] pb-1.5 font-semibold">
              <span>FlowSight 快捷键与交互速查</span>
              <button type="button" onClick={() => setHelpOpen(false)} aria-label="关闭速查">
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
            <div className="grid grid-cols-2 gap-1.5 text-[11px]">
              <span className="font-mono text-[var(--fs-accent-text)]">Alt + R</span><span>切换右侧关系图</span>
              <span className="font-mono text-[var(--fs-accent-text)]">Alt + L</span><span>锁定 / 跟随焦点</span>
              <span className="font-mono text-[var(--fs-accent-text)]">Alt + Shift + F</span><span>搜索全局符号</span>
              <span className="font-mono text-[var(--fs-accent-text)]">Alt + ← / →</span><span>历史后退 / 前进</span>
              <span className="font-mono text-[var(--fs-accent-text)]">/</span><span>聚焦节点过滤框</span>
              <span className="font-mono text-[var(--fs-accent-text)]">↑↓←→ / Enter</span><span>大纲树键盘遍历</span>
              <span className="font-mono text-[var(--fs-accent-text)]">右键节点</span><span>上下文菜单 / 屏蔽</span>
              <span className="font-mono text-[var(--fs-accent-text)]">滚轮 / +/-控件</span><span>画布平移 / 缩放</span>
            </div>
          </div>
        </div>
      )}

      {/* Legend (hidden in compact bottom-docked panel; still available via ? help modal) */}
      {!state.isBottomDocked && (
        <div className="flex flex-wrap items-center gap-2.5 border-t border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-1 text-[10px] text-[var(--fs-muted)]">
          <span>单击: 跳源码</span>
          <span>双击: 设焦点</span>
          <span>右键: 菜单</span>
          {viewStyle === "TREE" ? (
            <span>↑↓←→ / Enter: 导航</span>
          ) : (
            <span>滚轮平移 · 左下角控件缩放</span>
          )}
          <span className="text-[var(--fs-fg)]">━━▶ 直接</span>
          <span className="text-[var(--fs-accent-text)]">╌╌▶ .ops表</span>
          <span className="text-[var(--fs-amber-fg)]">╌╌▶ 回调/IRQ</span>
          <span className="text-[var(--fs-emerald-fg)]">╌╌▶ 虚分派</span>
          <span className="text-[var(--fs-purple-fg)]">╌╌▶ __weak</span>
        </div>
      )}
    </div>
  );
};
