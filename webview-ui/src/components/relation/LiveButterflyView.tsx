import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Background,
  Controls,
  Edge,
  MarkerType,
  MiniMap,
  Node,
  ReactFlow,
  ReactFlowProvider,
  useNodesInitialized,
  useReactFlow,
} from "@xyflow/react";
import {
  ArrowLeft,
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
  LocateFixed,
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
  EdgeKind,
  HostStatePayload,
  LspHintItem,
  PathFinderResponse,
  PinnedSymbolItem,
  SymbolNodeDto,
} from "../../types";
import { loadWebviewState, postToHost, saveWebviewState } from "../../vscodeApi";
import { ButterflyNode, ButterflyNodeData } from "../shared/ButterflyNode";
import { CandidatePicker } from "../shared/CandidatePicker";
import { RelationEdge, RelationEdgeCustomData } from "../shared/RelationEdge";
import { PathEndpointRef, PathFinderDrawer } from "./PathFinderDrawer";
import {
  buildButterflyMermaid,
  buildPathMermaid,
  buildStandaloneSvg,
  renderSvgToPngDataUrl,
} from "../../utils/exportGraph";
import {
  dirOfFile,
  formatCompactLocation,
  formatShortcutHint,
  normalizeSlash,
  sanitizeExportFilename,
} from "../../utils/symbolId";
import {
  buildTreeBranches,
  compileNoiseRegexes,
  computeConnectedSubgraph,
  DEFAULT_FANOUT_CAP,
  edgeColorForKind,
  formatShortQualified,
  layerColorHex,
  mergeLspHintsWithSlice,
  moduleColorHex,
  TreeBranchItem,
} from "../../utils/butterflyGraph";
import {
  BaseLayoutResult,
  computeButterflyBaseLayout,
  createEmptyBaseLayout,
} from "../../utils/butterflyLayout";

const nodeTypes = { butterflyNode: ButterflyNode };
const edgeTypes = { relationEdge: RelationEdge };
const EMPTY_LAYOUT: BaseLayoutResult = createEmptyBaseLayout();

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

interface AutoFitProps {
  focusKey: string;
  recenterSeq: number;
  isPathSubgraph: boolean;
  layoutBounds: { width: number; height: number };
  oneHopNodeIds: string[];
  hasManualExpansions: boolean;
  containerRef: React.RefObject<HTMLDivElement | null>;
}

const AutoFitOnFocus: React.FC<AutoFitProps> = ({
  focusKey,
  recenterSeq,
  isPathSubgraph,
  layoutBounds,
  oneHopNodeIds,
  hasManualExpansions,
  containerRef,
}) => {
  const { fitView } = useReactFlow();
  const nodesInitialized = useNodesInitialized();
  const lastAppliedKeyRef = useRef<string>("");
  const lastRecenterSeqRef = useRef<number>(recenterSeq);

  const runSmartFit = useCallback(
    (duration: number, preferNeighborhood = false) => {
      const rect = containerRef.current?.getBoundingClientRect();
      const vw = rect?.width && rect.width > 120 ? rect.width : 760;
      const vh = rect?.height && rect.height > 100 ? rect.height : 520;

      // Check if fitting a deep multi-hop graph into a narrow split pane would shrink zoom < 0.60
      const estFullZoom = Math.min(
        (vw * 0.82) / Math.max(240, layoutBounds.width),
        (vh * 0.82) / Math.max(120, layoutBounds.height)
      );
      const useNeighborhood =
        !isPathSubgraph &&
        oneHopNodeIds.length > 0 &&
        (preferNeighborhood || (!hasManualExpansions && estFullZoom < 0.6));

      if (useNeighborhood) {
        void fitView({
          nodes: oneHopNodeIds.map((id) => ({ id })),
          padding: 0.2,
          maxZoom: 1.12,
          duration,
        });
      } else {
        void fitView({
          padding: 0.18,
          maxZoom: 1.15,
          duration,
        });
      }
    },
    [containerRef, fitView, hasManualExpansions, isPathSubgraph, layoutBounds, oneHopNodeIds]
  );

  // Fit on focus/topology/filter changes once React Flow v12 has initialized node dimensions
  useEffect(() => {
    if (!nodesInitialized) return;
    if (lastAppliedKeyRef.current === focusKey) return;
    lastAppliedKeyRef.current = focusKey;
    const id = requestAnimationFrame(() => {
      runSmartFit(190, false);
    });
    return () => cancelAnimationFrame(id);
  }, [focusKey, nodesInitialized, runSmartFit]);

  // Explicit one-click "回到焦点" toolbar trigger
  useEffect(() => {
    if (recenterSeq === lastRecenterSeqRef.current) return;
    lastRecenterSeqRef.current = recenterSeq;
    runSmartFit(220, true);
  }, [recenterSeq, runSmartFit]);

  // Re-fit smoothly on VS Code split-pane resize so `上游 0` focal node never gets clipped
  useEffect(() => {
    const el = containerRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    let timer: number | null = null;
    const ro = new ResizeObserver(() => {
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        runSmartFit(140, false);
      }, 150);
    });
    ro.observe(el);
    return () => {
      if (timer !== null) window.clearTimeout(timer);
      ro.disconnect();
    };
  }, [containerRef, runSmartFit]);

  return null;
};

interface Props {
  state: HostStatePayload;
  isVisible?: boolean;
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

function edgeBadgeForKind(kind: EdgeKind): { text: string; cls: string } | null {
  switch (kind) {
    case "OPS_TABLE":
      return {
        text: "OPS",
        cls: "bg-cyan-500/20 text-[var(--fs-accent-text)] border-cyan-500/40",
      };
    case "ASYNC_CALLBACK":
      return {
        text: "CB",
        cls: "bg-amber-500/20 text-[var(--fs-amber-fg)] border-amber-500/40",
      };
    case "WEAK_OVERRIDE":
      return {
        text: "WEAK",
        cls: "bg-purple-500/20 text-[var(--fs-purple-fg)] border-purple-500/40",
      };
    case "VIRTUAL_DISPATCH":
      return {
        text: "VIRT",
        cls: "bg-emerald-500/20 text-[var(--fs-emerald-fg)] border-emerald-500/40",
      };
    default:
      return null;
  }
}

function isLightDomTheme(): boolean {
  return (
    typeof document !== "undefined" &&
    (document.body.classList.contains("vscode-light") ||
      document.body.classList.contains("vscode-high-contrast-light"))
  );
}

export const LiveButterflyView: React.FC<Props> = ({
  state,
  isVisible = true,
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
  const [uncapFanout, setUncapFanout] = useState<boolean>(false);
  const [recenterSeq, setRecenterSeq] = useState<number>(0);

  const [optionsOpen, setOptionsOpen] = useState(false);
  const [helpOpen, setHelpOpen] = useState(false);
  const [contextMenu, setContextMenu] = useState<NodeContextMenuState | null>(null);
  const optionsRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const graphContainerRef = useRef<HTMLDivElement | null>(null);
  const treeContainerRef = useRef<HTMLDivElement | null>(null);
  const activeHistoryBtnRef = useRef<HTMLButtonElement | null>(null);

  // Memo caches to keep unchanged Node & Edge object references stable across hover updates
  const nodeMemoCacheRef = useRef<Map<string, { sig: string; node: Node<ButterflyNodeData> }>>(
    new Map()
  );
  const edgeMemoCacheRef = useRef<
    Map<string, { sig: string; edge: Edge<RelationEdgeCustomData> }>
  >(new Map());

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
  const [pathStart, setPathStart] = useState<PathEndpointRef | null>(null);
  const [pathEnd, setPathEnd] = useState<PathEndpointRef | null>(null);
  const [pathStartQuery, setPathStartQuery] = useState("");
  const [pathEndQuery, setPathEndQuery] = useState("");
  const [highlightedPathIdx, setHighlightedPathIdx] = useState<number | null>(null);

  const slice = state.butterfly;
  const pinnedSymbols: PinnedSymbolItem[] = state.pinnedSymbols ?? [];
  const totalRawLspCount = lspIncomingHints.length + lspOutgoingHints.length;
  const expandedUpSet = useMemo(
    () => new Set(state.expandedUpstreamIds ?? []),
    [state.expandedUpstreamIds]
  );
  const expandedDownSet = useMemo(
    () => new Set(state.expandedDownstreamIds ?? []),
    [state.expandedDownstreamIds]
  );

  // Respect user's `flowsight.hideNoiseByDefault` setting unless overridden in this session
  useEffect(() => {
    if (!hideNoiseUserSet && typeof state.hideNoiseByDefault === "boolean") {
      setHideNoise(state.hideNoiseByDefault);
    }
  }, [state.hideNoiseByDefault, hideNoiseUserSet]);

  // Reset transient state when focus symbol changes
  useEffect(() => {
    setSelectedEdgeDetail(null);
    setHoveredNodeId(null);
    setHoveredEdgeId(null);
    setHighlightedPathIdx(null);
    setUncapFanout(false);
    nodeMemoCacheRef.current.clear();
    edgeMemoCacheRef.current.clear();
  }, [slice?.center.id]);

  // Auto-scroll active history breadcrumb into view
  useEffect(() => {
    activeHistoryBtnRef.current?.scrollIntoView({
      block: "nearest",
      inline: "nearest",
    });
  }, [state.historyIndex, state.historyEntries?.length]);

  const { regexes: noiseRegexes, invalidPatterns: invalidNoisePatterns } = useMemo(
    () => compileNoiseRegexes(state.noisePatterns),
    [state.noisePatterns]
  );
  const invalidNoiseSet = useMemo(() => new Set(invalidNoisePatterns), [invalidNoisePatterns]);

  const isNoisy = useMemo(() => {
    return (sym: SymbolNodeDto): boolean => {
      if (!hideNoise || noiseRegexes.length === 0) return false;
      return noiseRegexes.some((re) => re.test(sym.name));
    };
  }, [hideNoise, noiseRegexes]);

  // Unified LSP silent merge & deduplication shared by both TREE and GRAPH views
  const mergedSlice = useMemo(() => {
    if (!slice) return null;
    return mergeLspHintsWithSlice(
      slice,
      fuseLsp,
      lspIncomingHints,
      lspOutgoingHints,
      isNoisy
    );
  }, [slice, fuseLsp, lspIncomingHints, lspOutgoingHints, isNoisy]);

  const hiddenByNoiseCount = mergedSlice?.hiddenByNoiseCount ?? 0;
  const netNewLspCount = mergedSlice
    ? mergedSlice.lspUpstreamNodes.length + mergedSlice.lspDownstreamNodes.length
    : 0;

  // Close options popover, help modal, or context menu on Escape / outside click
  useEffect(() => {
    const onDocClick = (e: MouseEvent) => {
      if (
        optionsOpen &&
        optionsRef.current &&
        !optionsRef.current.contains(e.target as globalThis.Node)
      ) {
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

  // Stage 1: Dagre layout ONLY runs when `GRAPH` view is active and Butterfly panel is visible
  const shouldRunGraphLayout = isVisible && viewStyle === "GRAPH";
  const baseLayout = useMemo(() => {
    if (!shouldRunGraphLayout) return EMPTY_LAYOUT;
    return computeButterflyBaseLayout(
      mergedSlice,
      state.expandedUpstreamIds,
      state.expandedDownstreamIds,
      isNoisy,
      {
        showStack,
        fanoutCap: uncapFanout ? 0 : DEFAULT_FANOUT_CAP,
        activePathSubgraph,
      }
    );
  }, [
    shouldRunGraphLayout,
    mergedSlice,
    state.expandedUpstreamIds,
    state.expandedDownstreamIds,
    isNoisy,
    showStack,
    uncapFanout,
    activePathSubgraph,
  ]);

  // Precompute graph bounding box & 1-hop node IDs for smart AutoFit framing
  const { layoutBounds, oneHopNodeIds } = useMemo(() => {
    if (!shouldRunGraphLayout || baseLayout.positionedSymbols.length === 0) {
      return { layoutBounds: { width: 0, height: 0 }, oneHopNodeIds: [] as string[] };
    }
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const p of baseLayout.positionedSymbols) {
      minX = Math.min(minX, p.x);
      minY = Math.min(minY, p.y);
      maxX = Math.max(maxX, p.x + p.width);
      maxY = Math.max(maxY, p.y + p.height);
    }
    const centerId = mergedSlice?.center.id;
    const hopIds = new Set<string>();
    if (centerId) {
      hopIds.add(centerId);
      for (const e of baseLayout.inAdj.get(centerId) ?? []) hopIds.add(e.source);
      for (const e of baseLayout.outAdj.get(centerId) ?? []) hopIds.add(e.target);
    }
    return {
      layoutBounds: {
        width: Math.max(0, maxX - minX),
        height: Math.max(0, maxY - minY),
      },
      oneHopNodeIds: [...hopIds],
    };
  }, [shouldRunGraphLayout, baseLayout, mergedSlice?.center.id]);

  // Stage 2: O(V+E) highlight/dimming overlay with per-node/edge object caching so React.memo works
  const { nodes, edges } = useMemo(() => {
    if (!shouldRunGraphLayout) {
      return {
        nodes: [] as Node<ButterflyNodeData>[],
        edges: [] as Edge<RelationEdgeCustomData>[],
      };
    }

    const spotlight = computeConnectedSubgraph(
      hoveredNodeId,
      hoveredEdgeId,
      baseLayout.inAdj,
      baseLayout.outAdj,
      baseLayout.edgeById
    );
    const q = searchQuery.trim().toLowerCase();
    const isLight = isLightDomTheme();

    const nextNodeCache = new Map<string, { sig: string; node: Node<ButterflyNodeData> }>();
    const styledNodes: Node<ButterflyNodeData>[] = baseLayout.positionedSymbols.map(
      ({ sym, role, x, y, width, height, showParamSig, isExpanded }) => {
        const isMatch =
          q.length > 0 &&
          (sym.name.toLowerCase().includes(q) ||
            (sym.qualifiedName || "").toLowerCase().includes(q) ||
            sym.file.toLowerCase().includes(q));
        const isSearchMatch = isMatch || baseLayout.isPathSubgraph;
        const dimmedBySearch = q.length > 0 && !isMatch;
        const isHoveredPath = Boolean(spotlight && spotlight.nodeIds.has(sym.id));
        const dimmedByHover = Boolean(spotlight && !spotlight.nodeIds.has(sym.id));
        const isDimmed = dimmedBySearch || dimmedByHover;
        const accentHex = colorMode === "MODULE" ? moduleColorHex(sym.file) : undefined;

        const sig = [
          role,
          x,
          y,
          width,
          height,
          showStack ? 1 : 0,
          accentHex ?? "",
          showParamSig ? 1 : 0,
          isSearchMatch ? 1 : 0,
          isHoveredPath ? 1 : 0,
          isDimmed ? 1 : 0,
          isExpanded ? 1 : 0,
          sym.absPath,
          sym.lineStart,
          sym.stackBytes,
          sym.unexpandedIncomingCount,
          sym.unexpandedOutgoingCount,
        ].join("|");

        const prev = nodeMemoCacheRef.current.get(sym.id);
        if (prev && prev.sig === sig && prev.node.data.symbol === sym) {
          nextNodeCache.set(sym.id, prev);
          return prev.node;
        }

        const created: Node<ButterflyNodeData> = {
          id: sym.id,
          type: "butterflyNode",
          position: { x, y },
          width,
          height,
          initialWidth: width,
          initialHeight: height,
          data: {
            symbol: sym,
            role,
            showStack,
            compact: true,
            nodeWidth: width,
            accentHex,
            showParamSig,
            isSearchMatch,
            isHoveredPath,
            isDimmed,
            isExpanded,
            onExpandNode,
            onCollapseNode,
            onSwitchCandidate,
          },
        };
        nextNodeCache.set(sym.id, { sig, node: created });
        return created;
      }
    );
    nodeMemoCacheRef.current = nextNodeCache;

    // Offset edge labels ONLY for edges that actually render a label (non-DIRECT or highlighted)
    const outIdxBySource = new Map<string, number>();
    const inIdxByTarget = new Map<string, number>();
    const nextEdgeCache = new Map<
      string,
      { sig: string; edge: Edge<RelationEdgeCustomData> }
    >();

    const styledEdges: Edge<RelationEdgeCustomData>[] = baseLayout.visibleEdgesRaw.map((e) => {
      const color = edgeColorForKind(e.kind, isLight);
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

      const sig = `${e.source}|${e.target}|${e.kind}|${color}|${isHighlighted ? 1 : 0}|${
        isDimmed ? 1 : 0
      }|${labelOffsetY}|${e.label ?? ""}`;
      const prev = edgeMemoCacheRef.current.get(e.id);
      if (prev && prev.sig === sig) {
        nextEdgeCache.set(e.id, prev);
        return prev.edge;
      }

      const created: Edge<RelationEdgeCustomData> = {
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
      nextEdgeCache.set(e.id, { sig, edge: created });
      return created;
    });
    edgeMemoCacheRef.current = nextEdgeCache;

    return { nodes: styledNodes, edges: styledEdges };
  }, [
    shouldRunGraphLayout,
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

  // Tree branches ONLY computed when `TREE` view is active and visible
  const shouldBuildTree = isVisible && viewStyle === "TREE";
  const { upstreamTree, downstreamTree, treeNodeMap } = useMemo(() => {
    const emptyMap = new Map<string, SymbolNodeDto>();
    if (!shouldBuildTree || !mergedSlice) {
      return { upstreamTree: [], downstreamTree: [], treeNodeMap: emptyMap };
    }
    const nodeMap = new Map<string, SymbolNodeDto>();
    nodeMap.set(mergedSlice.center.id, mergedSlice.center);
    for (const n of mergedSlice.upstreamNodes) nodeMap.set(n.id, n);
    for (const n of mergedSlice.downstreamNodes) nodeMap.set(n.id, n);
    for (const n of mergedSlice.lspUpstreamNodes) nodeMap.set(n.id, n);
    for (const n of mergedSlice.lspDownstreamNodes) nodeMap.set(n.id, n);

    return {
      upstreamTree: buildTreeBranches(
        mergedSlice.center.id,
        "UPSTREAM",
        nodeMap,
        mergedSlice.edges,
        searchQuery,
        isNoisy
      ),
      downstreamTree: buildTreeBranches(
        mergedSlice.center.id,
        "DOWNSTREAM",
        nodeMap,
        mergedSlice.edges,
        searchQuery,
        isNoisy
      ),
      treeNodeMap: nodeMap,
    };
  }, [shouldBuildTree, mergedSlice, searchQuery, isNoisy]);

  const flatVisibleTreeRows = useMemo(() => {
    if (!shouldBuildTree) return [];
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
  }, [shouldBuildTree, upstreamOpen, downstreamOpen, upstreamTree, downstreamTree, collapsedTreeIds]);

  const toggleTreeCollapse = (key: string) => {
    setCollapsedTreeIds((prev) => ({ ...prev, [key]: !prev[key] }));
  };

  /**
   * Previews source in editor without hijacking focus (`preserveFocus = true` by default).
   * For downstream edges with a known `callSiteLine`, jumps to the call site inside the caller;
   * when `callSiteLine` is null (e.g. LSP outgoing hint without callSiteLine1Based), falls back
   * cleanly to the callee's own definition `item.node.absPath : item.node.lineStart`.
   */
  const jumpForTreeItem = (item: TreeBranchItem, preserveFocus = true) => {
    if (item.dir === "DOWNSTREAM" && mergedSlice) {
      const srcNode = treeNodeMap.get(item.edge.source);
      if (srcNode?.absPath && item.edge.callSiteLine) {
        postToHost({
          type: "JUMP_TO_SOURCE",
          absPath: srcNode.absPath,
          line: item.edge.callSiteLine,
          symbolName: item.node.name,
          conditionHint: item.edge.conditions.join(" && ") || undefined,
          preserveFocus,
        });
        return;
      }
    }
    if (item.node.absPath) {
      const isUpstreamCallSite =
        item.dir === "UPSTREAM" && Boolean(item.edge.callSiteLine);
      const targetLine = isUpstreamCallSite
        ? item.edge.callSiteLine!
        : item.node.nameLine || item.node.lineStart;
      const targetSymName = isUpstreamCallSite
        ? treeNodeMap.get(item.edge.target)?.name || item.node.name
        : item.node.name;
      postToHost({
        type: "JUMP_TO_SOURCE",
        absPath: item.node.absPath,
        line: targetLine,
        symbolName: targetSymName,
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
            if (
              flatVisibleTreeRows[j].dir === cur.dir &&
              flatVisibleTreeRows[j].depth < cur.depth
            ) {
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
    mergedSlice && pinnedSymbols.some((p) => p.id === mergedSlice.center.id)
  );

  const togglePinCurrent = () => {
    if (!mergedSlice) return;
    const next = pinnedSymbols.some((p) => p.id === mergedSlice.center.id)
      ? pinnedSymbols.filter((p) => p.id !== mergedSlice.center.id)
      : [
          ...pinnedSymbols,
          {
            id: mergedSlice.center.id,
            name: mergedSlice.center.name,
            qualifiedName: mergedSlice.center.qualifiedName,
            file: normalizeSlash(mergedSlice.center.file),
          },
        ].slice(-10);
    postToHost({ type: "UPDATE_PINS", pins: next });
  };

  const getOrComputeExportLayout = (): BaseLayoutResult => {
    if (shouldRunGraphLayout && baseLayout.positionedSymbols.length > 0) {
      return baseLayout;
    }
    return computeButterflyBaseLayout(
      mergedSlice,
      state.expandedUpstreamIds,
      state.expandedDownstreamIds,
      isNoisy,
      {
        showStack,
        fanoutCap: uncapFanout ? 0 : DEFAULT_FANOUT_CAP,
        activePathSubgraph,
      }
    );
  };

  const buildCurrentSvgString = (): string | null => {
    if (!mergedSlice) return null;
    const exportLayout = getOrComputeExportLayout();
    const isLight = isLightDomTheme();
    const svgNodes = exportLayout.positionedSymbols.map((p) => {
      const sym = p.sym;
      const isCenter = p.role === "CENTER";
      return {
        id: sym.id,
        x: p.x,
        y: p.y,
        width: p.width,
        height: p.height,
        title: `${formatShortQualified(sym)}()`,
        subtitle: `${normalizeSlash(sym.file)}:${sym.lineStart}`,
        isCenter,
        accentColor:
          colorMode === "MODULE"
            ? moduleColorHex(sym.file)
            : layerColorHex(sym.layer, isLight),
      };
    });
    const svgEdges = exportLayout.visibleEdgesRaw.map((e) => ({
      sourceId: e.source,
      targetId: e.target,
      color: edgeColorForKind(e.kind ?? "DIRECT", isLight),
      dashed: (e.kind ?? "DIRECT") !== "DIRECT",
      label: e.kind !== "DIRECT" ? e.label : null,
    }));
    const title =
      exportLayout.isPathSubgraph && pathStart && pathEnd
        ? `FlowSight Path — ${pathStart.name}() -> ${pathEnd.name}()`
        : `FlowSight — ${mergedSlice.center.name}()`;
    return buildStandaloneSvg(svgNodes, svgEdges, title);
  };

  const handleExportMermaid = () => {
    if (!slice || !mergedSlice) return;
    if (activePathSubgraph && pathStart && pathEnd) {
      postToHost({
        type: "EXPORT_MERMAID",
        title: sanitizeExportFilename(`${pathStart.name}_to_${pathEnd.name}`, "call_path"),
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
    const exportLayout = getOrComputeExportLayout();
    const visibleIds = new Set(exportLayout.positionedSymbols.map((p) => p.sym.id));
    postToHost({
      type: "EXPORT_MERMAID",
      title: sanitizeExportFilename(mergedSlice.center.name),
      content: buildButterflyMermaid(
        {
          ...slice,
          center: mergedSlice.center,
          upstreamNodes: mergedSlice.upstreamNodes,
          downstreamNodes: mergedSlice.downstreamNodes,
        },
        visibleIds,
        [...mergedSlice.lspUpstreamNodes, ...mergedSlice.lspDownstreamNodes],
        mergedSlice.edges
      ),
    });
  };

  const handleExportSvg = () => {
    if (!mergedSlice) return;
    const svgContent = buildCurrentSvgString();
    if (!svgContent) return;
    postToHost({
      type: "EXPORT_SVG",
      fileName: `flowsight-${sanitizeExportFilename(mergedSlice.center.name)}.svg`,
      svgContent,
    });
  };

  const handleExportPng = async () => {
    if (!mergedSlice) return;
    const svgContent = buildCurrentSvgString();
    if (!svgContent) return;
    try {
      const dataUrl = await renderSvgToPngDataUrl(svgContent, 2);
      postToHost({
        type: "EXPORT_PNG",
        fileName: `flowsight-${sanitizeExportFilename(mergedSlice.center.name)}.png`,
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
      const normFile = normalizeSlash(item.node.file);

      return (
        <div key={item.rowKey}>
          <div
            data-tree-row-key={item.rowKey}
            role="treeitem"
            aria-selected={isSelectedRow}
            onClick={() => {
              setSelectedTreeRowKey(item.rowKey);
              jumpForTreeItem(item, true);
            }}
            onDoubleClick={() => {
              if (!item.isLsp) {
                postToHost({ type: "FOCUS_SYMBOL", symbolId: item.node.id });
              }
            }}
            onContextMenu={(e) => {
              e.preventDefault();
              setContextMenu({
                x: e.clientX,
                y: e.clientY,
                symbol: item.node,
                isLsp: item.isLsp,
              });
            }}
            style={{ paddingLeft: `${8 + item.depth * 16}px` }}
            title={`${item.node.qualifiedName || item.node.name}\n${normFile}:${
              item.node.lineStart
            }${item.edge.registeredAt ? `\n溯源: ${item.edge.registeredAt}` : ""}${
              item.edge.conditions.length
                ? `\n条件: ${item.edge.conditions.join(" && ")}`
                : ""
            }`}
            className={`group flex h-[26px] cursor-pointer items-center justify-between gap-2 rounded px-1.5 text-[11px] ${
              isSelectedRow
                ? "bg-cyan-500/20 ring-1 ring-cyan-500/50"
                : "hover:bg-[var(--fs-chip-bg)]"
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
                  style={{ backgroundColor: moduleColorHex(normFile) }}
                  title={`模块目录: ${dirOfFile(normFile) || normFile}`}
                />
              )}
              {item.node.isIsr && (
                <Zap className="h-3 w-3 shrink-0 text-[var(--fs-amber-fg)]" />
              )}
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
                className="font-mono text-[10px] text-[var(--fs-muted)]"
                title={
                  item.edge.callSiteLine
                    ? `定义: ${normFile}:${item.node.lineStart} · 调用行: L${item.edge.callSiteLine}`
                    : `${normFile}:${item.node.lineStart}`
                }
              >
                {formatCompactLocation(normFile, item.node.lineStart, 22)}
                {item.dir === "DOWNSTREAM" && item.edge.callSiteLine
                  ? ` @L${item.edge.callSiteLine}`
                  : ""}
              </span>
              {item.node.absPath && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    postToHost({
                      type: "JUMP_TO_SOURCE",
                      absPath: item.node.absPath,
                      line: item.node.nameLine || item.node.lineStart,
                      symbolName: item.node.name,
                      preserveFocus: true,
                    });
                  }}
                  className="rounded border border-[var(--fs-border)] px-1 py-0 text-[8px] text-[var(--fs-muted)] opacity-0 transition-opacity hover:border-cyan-500 hover:text-[var(--fs-accent-text)] group-hover:opacity-100 focus:opacity-100"
                  title="预览被调函数定义处"
                >
                  定义
                </button>
              )}
              {showStack && !item.node.isExternal && item.node.stackBytes > 0 && (
                <span
                  className={`rounded px-1 font-mono text-[9px] ${
                    item.node.stackWarnings.length > 0 || item.node.stackBytes >= 256
                      ? "bg-red-500/20 font-semibold text-[var(--fs-danger-fg)]"
                      : item.node.stackIsSu
                      ? "bg-emerald-500/15 text-[var(--fs-emerald-fg)]"
                      : "bg-[var(--fs-chip-bg)] text-[var(--fs-muted)]"
                  }`}
                >
                  {item.node.stackIsSu ? "SU " : ""}
                  {item.node.stackBytes}B
                </span>
              )}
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
              {!item.isLsp && isExpandedNode && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    postToHost({
                      type: "COLLAPSE_NODE",
                      nodeId: item.node.id,
                      direction: item.dir,
                    });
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
                    postToHost({
                      type: "EXPAND_NODE",
                      nodeId: item.node.id,
                      direction: item.dir,
                    });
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

  const hasManualExpansions = expandedUpSet.size > 0 || expandedDownSet.size > 0;
  const hiddenFanoutTotal =
    baseLayout.hiddenUpstreamFanout + baseLayout.hiddenDownstreamFanout;
  const graphFocusKey = mergedSlice
    ? baseLayout.isPathSubgraph
      ? `path:${highlightedPathIdx}`
      : [
          `sym:${mergedSlice.center.id}`,
          `n:${baseLayout.positionedSymbols.length}`,
          `e:${baseLayout.visibleEdgesRaw.length}`,
          `u:${state.upstreamDepth ?? 1}`,
          `d:${state.downstreamDepth ?? 2}`,
          `cap:${uncapFanout ? 1 : 0}`,
        ].join(":")
    : "empty";

  return (
    <div className="flex h-full w-full flex-col bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      {/* Top SI-Style Live Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-1.5 text-xs">
        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            disabled={!state.canGoBack}
            onClick={() => postToHost({ type: "HISTORY_BACK" })}
            className="rounded border border-[var(--fs-border)] p-1 hover:border-cyan-500 disabled:opacity-35"
            title={`后退焦点历史 (${formatShortcutHint("ALT_LEFT")})`}
          >
            <ArrowLeft className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            disabled={!state.canGoForward}
            onClick={() => postToHost({ type: "HISTORY_FORWARD" })}
            className="rounded border border-[var(--fs-border)] p-1 hover:border-cyan-500 disabled:opacity-35"
            title={`前进焦点历史 (${formatShortcutHint("ALT_RIGHT")})`}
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
              title="正交直角箭头鸟瞰图（单击预览代码 · 双击切换焦点）"
            >
              <GitBranch className="h-3 w-3" /> 鸟瞰图
            </button>
          </div>

          {viewStyle === "GRAPH" && mergedSlice && (
            <button
              type="button"
              onClick={() => setRecenterSeq((s) => s + 1)}
              className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] text-[var(--fs-muted)] hover:border-cyan-500 hover:text-[var(--fs-accent-text)]"
              title="将画布视角重新对齐到当前焦点函数与近邻节点"
              aria-label="回到焦点"
            >
              <LocateFixed className="h-3 w-3" /> 回到焦点
            </button>
          )}

          <button
            type="button"
            onClick={() => postToHost({ type: "TOGGLE_LOCK" })}
            className={`flex items-center gap-1 rounded border px-2 py-1 text-[11px] font-medium transition ${
              state.locked
                ? "border-amber-500/70 bg-amber-500/20 text-[var(--fs-amber-fg)]"
                : "border-[var(--fs-border)] hover:border-cyan-500"
            }`}
            title={`锁定后编辑器移动光标不切换当前焦点 (${formatShortcutHint("ALT_L")})`}
          >
            {state.locked ? <Lock className="h-3 w-3" /> : <Unlock className="h-3 w-3" />}
            {state.locked ? "已锁定" : "跟随"}
          </button>

          {mergedSlice && (
            <button
              type="button"
              onClick={togglePinCurrent}
              className={`flex items-center gap-1 rounded border px-2 py-1 text-[11px] ${
                isCurrentPinned
                  ? "border-cyan-500 bg-cyan-500/20 text-[var(--fs-accent-text)]"
                  : "border-[var(--fs-border)] text-[var(--fs-muted)] hover:border-cyan-500"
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
              if (nextOpen && mergedSlice && !pathStart) {
                setPathStart({ id: mergedSlice.center.id, name: mergedSlice.center.name });
                setPathStartQuery(mergedSlice.center.name);
              }
            }}
            className={`flex items-center gap-1 rounded border px-2 py-1 text-[11px] ${
              pathFinderOpen
                ? "border-cyan-500 bg-cyan-500/20 text-[var(--fs-accent-text)]"
                : "border-[var(--fs-border)] text-[var(--fs-muted)] hover:border-cyan-500"
            }`}
            title="两点调用路径查找（A ➔ B）"
          >
            <Route className="h-3 w-3" /> A➔B
          </button>

          {state.enclosingSymbolId && (
            <button
              type="button"
              onClick={() => postToHost({ type: "SWITCH_TO_ENCLOSING" })}
              className="flex items-center gap-1 rounded border border-cyan-500/40 bg-cyan-500/15 px-2 py-1 text-[11px] text-[var(--fs-accent-text)] hover:bg-cyan-500/25"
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
              <div className="absolute right-0 top-full z-40 mt-1 w-72 max-w-[calc(100vw-24px)] space-y-2 rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5 text-[11px] shadow-xl">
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
                    onClick={() =>
                      setColorMode((m) => (m === "LAYER" ? "MODULE" : "LAYER"))
                    }
                    className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] text-[var(--fs-fg)] hover:border-cyan-500"
                    title="切换节点与 MiniMap 着色模式：架构分层 vs 目录子系统"
                  >
                    <Palette className="h-3 w-3" />{" "}
                    {colorMode === "LAYER" ? "按架构层配色" : "按目录模块配色"}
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
                  {totalRawLspCount > 0 && (
                    <button
                      type="button"
                      onClick={() => setFuseLsp((v) => !v)}
                      title={
                        mergedSlice && mergedSlice.mergedLspCount > 0
                          ? `LSP 发现 ${totalRawLspCount} 项（已静默融合去重 ${mergedSlice.mergedLspCount} 项，新增 ${netNewLspCount} 项）`
                          : "融合 clangd / C++ LSP 调用与虚函数线索"
                      }
                      className={`flex items-center gap-1 rounded border px-2 py-1 text-[10px] ${
                        fuseLsp
                          ? "border-emerald-500/50 bg-emerald-500/15 text-[var(--fs-emerald-fg)]"
                          : "border-[var(--fs-border)] text-[var(--fs-muted)]"
                      }`}
                    >
                      <Sparkles className="h-3 w-3" /> LSP (
                      {netNewLspCount > 0 ? `+${netNewLspCount}` : "已融合"})
                    </button>
                  )}
                </div>

                {/* Upstream / Downstream depth controls */}
                <div className="flex items-center justify-between gap-2 border-t border-[var(--fs-border)] pt-2 text-[10px]">
                  <span className="text-[var(--fs-muted)]">展开深度</span>
                  <div className="flex items-center gap-1">
                    <span className="text-[var(--fs-sky-fg)]">
                      上:{state.upstreamDepth ?? 1}
                    </span>
                    <button
                      type="button"
                      onClick={() =>
                        postToHost({
                          type: "EXPAND_DIRECTION",
                          direction: "UPSTREAM",
                          delta: -1,
                        })
                      }
                      className="rounded border border-[var(--fs-border)] px-1 hover:border-cyan-500"
                      title="减少上游深度"
                    >
                      -
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        postToHost({
                          type: "EXPAND_DIRECTION",
                          direction: "UPSTREAM",
                          delta: 1,
                        })
                      }
                      className="rounded border border-[var(--fs-border)] px-1 hover:border-cyan-500"
                      title="增加上游深度"
                    >
                      +
                    </button>
                    <span className="ml-1 text-[var(--fs-amber-fg)]">
                      下:{state.downstreamDepth ?? 2}
                    </span>
                    <button
                      type="button"
                      onClick={() =>
                        postToHost({
                          type: "EXPAND_DIRECTION",
                          direction: "DOWNSTREAM",
                          delta: -1,
                        })
                      }
                      className="rounded border border-[var(--fs-border)] px-1 hover:border-cyan-500"
                      title="减少下游深度"
                    >
                      -
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        postToHost({
                          type: "EXPAND_DIRECTION",
                          direction: "DOWNSTREAM",
                          delta: 1,
                        })
                      }
                      className="rounded border border-[var(--fs-border)] px-1 hover:border-cyan-500"
                      title="增加下游深度"
                    >
                      +
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        postToHost({ type: "EXPAND_DIRECTION", direction: "RESET" })
                      }
                      className="ml-1 rounded border border-[var(--fs-border)] p-0.5 hover:border-cyan-500"
                      title="重置深度与展开"
                    >
                      <RotateCcw className="h-2.5 w-2.5" />
                    </button>
                  </div>
                </div>

                {/* Export & Dock actions */}
                <div className="flex flex-wrap items-center gap-1.5 border-t border-[var(--fs-border)] pt-2">
                  {mergedSlice && (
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
                          {normalizeSlash(dir)}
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
                    <div className="mb-1 flex items-center justify-between text-[10px] text-[var(--fs-muted)]">
                      <span>噪点规则 ({state.noisePatterns!.length}，点击 × 移除)</span>
                      {invalidNoisePatterns.length > 0 && (
                        <span className="text-[9px] text-[var(--fs-danger-fg)]">
                          {invalidNoisePatterns.length} 条无效正则
                        </span>
                      )}
                    </div>
                    <div className="flex max-h-24 flex-wrap gap-1 overflow-y-auto">
                      {state.noisePatterns!.map((pat) => {
                        const isInvalid = invalidNoiseSet.has(pat);
                        return (
                          <span
                            key={pat}
                            title={isInvalid ? "无效的正则表达式，已自动忽略" : undefined}
                            className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-mono text-[9px] ${
                              isInvalid
                                ? "border border-red-500/50 bg-red-500/15 text-[var(--fs-danger-fg)]"
                                : "bg-[var(--fs-chip-bg)]"
                            }`}
                          >
                            {pat}
                            <button
                              type="button"
                              onClick={() =>
                                postToHost({ type: "REMOVE_NOISE_FILTER", pattern: pat })
                              }
                              className="hover:text-[var(--fs-rose-fg)]"
                              aria-label={`移除规则 ${pat}`}
                            >
                              <X className="h-2.5 w-2.5" />
                            </button>
                          </span>
                        );
                      })}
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
            const prefix =
              h.kind === "GLOBAL_VAR" ? "◆ " : h.kind === "TYPE_DEF" ? "□ " : "";
            return (
              <React.Fragment key={`${h.kind}_${h.id}_${idx}`}>
                <button
                  ref={isCur ? activeHistoryBtnRef : undefined}
                  type="button"
                  onClick={() => postToHost({ type: "NAVIGATE_HISTORY_INDEX", index: idx })}
                  className={`max-w-[148px] shrink-0 truncate rounded px-1.5 py-0.5 font-mono transition ${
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

      {/* Pinned Focus Tabs Bar */}
      {pinnedSymbols.length > 0 && (
        <div className="flex items-center gap-1.5 overflow-x-auto border-b border-[var(--fs-border)] bg-[var(--fs-panel)]/70 px-3 py-1 text-[10px]">
          <span className="shrink-0 text-[var(--fs-muted)]">📌 钉选:</span>
          {pinnedSymbols.map((p) => {
            const active = mergedSlice?.center.id === p.id;
            return (
              <div
                key={p.id}
                title={`${p.qualifiedName || p.name}() — ${normalizeSlash(p.file)}`}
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
                  {p.qualifiedName && p.qualifiedName !== p.name
                    ? p.qualifiedName
                    : p.name}
                  ()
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

      {/* Extracted A -> B Path Finder Drawer with ↑↓ Enter keyboard autocomplete */}
      <PathFinderDrawer
        open={pathFinderOpen}
        onClose={() => {
          setPathFinderOpen(false);
          setHighlightedPathIdx(null);
          onClearPathResult();
        }}
        pathStart={pathStart}
        pathEnd={pathEnd}
        pathStartQuery={pathStartQuery}
        pathEndQuery={pathEndQuery}
        onChangePathStart={(ep, q) => {
          setPathStart(ep);
          setPathStartQuery(q);
        }}
        onChangePathEnd={(ep, q) => {
          setPathEnd(ep);
          setPathEndQuery(q);
        }}
        pathFinderResult={pathFinderResult}
        pathFinderError={pathFinderError}
        symbolSearchResults={symbolSearchResults}
        highlightedPathIdx={highlightedPathIdx}
        onChangeHighlightedPathIdx={setHighlightedPathIdx}
        onSwitchToGraphView={() => setViewStyle("GRAPH")}
      />

      {/* Subheader summary + Search */}
      {mergedSlice && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--fs-border)] px-3 py-1 text-[11px] text-[var(--fs-muted)]">
          <div className="flex min-w-0 items-center gap-1.5 truncate">
            <span>焦点:</span>
            <span className="truncate font-mono font-semibold text-[var(--fs-accent-text)]">
              {formatShortQualified(mergedSlice.center)}()
            </span>
            <span>·</span>
            <span
              title={`当前可见直接上游 ${mergedSlice.visibleDirectIncoming} / 直接下游 ${
                mergedSlice.visibleDirectOutgoing
              }${
                netNewLspCount > 0 ? ` (含 ${netNewLspCount} 个新增 LSP 线索)` : ""
              }${
                mergedSlice.mergedLspCount > 0
                  ? ` · 已融合去重 ${mergedSlice.mergedLspCount} 个重复 LSP 节点`
                  : ""
              }`}
            >
              上游 {mergedSlice.visibleDirectIncoming} / 下游{" "}
              {mergedSlice.visibleDirectOutgoing}
            </span>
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
                className="w-32 rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] py-0.5 pl-5 pr-5 text-[10px] text-[var(--fs-fg)] outline-none focus:border-cyan-500"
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
        className="relative min-h-0 flex-1 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-cyan-500/40"
        tabIndex={0}
        onKeyDown={handleTreeKeyDown}
      >
        {!mergedSlice ? (
          <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center text-xs text-[var(--fs-muted)]">
            <p className="text-sm font-semibold text-[var(--fs-fg)]">
              FlowSight — 光标即焦点实时关系图
            </p>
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
                <Search className="h-3.5 w-3.5" /> 搜索全局符号 (
                {formatShortcutHint("ALT_SHIFT_F")})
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
          <div
            ref={treeContainerRef}
            className="h-full space-y-2 overflow-y-auto px-2 py-2"
          >
            {/* Upstream Called By */}
            <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)]/60">
              <button
                type="button"
                onClick={() => setUpstreamOpen((v) => !v)}
                className="flex w-full items-center justify-between px-2.5 py-1.5 text-[11px] font-semibold text-[var(--fs-sky-fg)] hover:bg-[var(--fs-chip-bg)]"
              >
                <span className="flex items-center gap-1">
                  {upstreamOpen ? (
                    <ChevronDown className="h-3.5 w-3.5" />
                  ) : (
                    <ChevronRight className="h-3.5 w-3.5" />
                  )}
                  ▲ Called By · 上游触发 ({mergedSlice.visibleDirectIncoming})
                </span>
                <span className="text-[10px] font-normal text-[var(--fs-muted)]">
                  ↑↓浏览 · 单击预览 · 双击设焦点
                </span>
              </button>
              {upstreamOpen && (
                <div className="border-t border-[var(--fs-border)] py-1">
                  {upstreamTree.length === 0 ? (
                    <div className="px-3 py-1.5 text-[10px] text-[var(--fs-muted)]">
                      暂无上游调用（可能是顶层入口或已被过滤）
                    </div>
                  ) : (
                    renderTreeRows(upstreamTree)
                  )}
                </div>
              )}
            </div>

            {/* Center Focus Card */}
            <div className="rounded-lg border border-[var(--fs-node-focus-border)] bg-cyan-500/10 px-3 py-2">
              <div className="flex items-center justify-between gap-2">
                <div
                  onClick={() => {
                    if (mergedSlice.center.absPath) {
                      postToHost({
                        type: "JUMP_TO_SOURCE",
                        absPath: mergedSlice.center.absPath,
                        line:
                          mergedSlice.center.nameLine ||
                          mergedSlice.center.lineStart,
                        symbolName: mergedSlice.center.name,
                        preserveFocus: true,
                      });
                    }
                  }}
                  className="flex min-w-0 cursor-pointer items-center gap-1.5"
                >
                  <span className="text-xs text-[var(--fs-accent-text)]">★</span>
                  <span className="truncate font-mono text-xs font-bold text-[var(--fs-accent-text)]">
                    {mergedSlice.center.qualifiedName || mergedSlice.center.name}()
                  </span>
                </div>
                <div className="flex shrink-0 items-center gap-1.5 text-[10px] text-[var(--fs-muted)]">
                  <span
                    className="font-mono"
                    title={`${normalizeSlash(mergedSlice.center.file)}:${
                      mergedSlice.center.lineStart
                    }`}
                  >
                    {formatCompactLocation(
                      mergedSlice.center.file,
                      mergedSlice.center.lineStart,
                      30
                    )}
                  </span>
                  {showStack && !mergedSlice.center.isExternal && (
                    <span className="rounded bg-[var(--fs-chip-bg)] px-1.5 py-0.5 font-mono">
                      ~{mergedSlice.center.stackBytes}B
                    </span>
                  )}
                </div>
              </div>
              {mergedSlice.center.candidates &&
                mergedSlice.center.candidates.length > 1 && (
                  <div className="mt-1.5">
                    <CandidatePicker
                      candidates={mergedSlice.center.candidates}
                      activeId={mergedSlice.center.id}
                      onSelect={(id) =>
                        postToHost({ type: "FOCUS_SYMBOL", symbolId: id })
                      }
                    />
                  </div>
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
                  {downstreamOpen ? (
                    <ChevronDown className="h-3.5 w-3.5" />
                  ) : (
                    <ChevronRight className="h-3.5 w-3.5" />
                  )}
                  ▼ Calls · 下游调用 ({mergedSlice.visibleDirectOutgoing})
                </span>
                <span className="text-[10px] font-normal text-[var(--fs-muted)]">
                  按源码行号顺序排列
                </span>
              </button>
              {downstreamOpen && (
                <div className="border-t border-[var(--fs-border)] py-1">
                  {downstreamTree.length === 0 ? (
                    <div className="px-3 py-1.5 text-[10px] text-[var(--fs-muted)]">
                      暂无下游调用（叶子函数或已被噪点过滤）
                    </div>
                  ) : (
                    renderTreeRows(downstreamTree)
                  )}
                </div>
              )}
            </div>
          </div>
        ) : (
          <div ref={graphContainerRef} className="relative h-full w-full">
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
                fitViewOptions={{ padding: 0.18, maxZoom: 1.15 }}
                minZoom={0.25}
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
                      line: sym.nameLine || sym.lineStart,
                      symbolName: sym.name,
                      preserveFocus: true,
                    });
                    return;
                  }
                  // External stub without absPath: preview call-site inside caller if known
                  const inEdges = baseLayout.inAdj.get(sym.id) ?? [];
                  for (const e of inEdges) {
                    if (!e.callSiteLine) continue;
                    const caller = baseLayout.positionedSymbols.find(
                      (p) => p.sym.id === e.source
                    )?.sym;
                    if (caller?.absPath) {
                      postToHost({
                        type: "JUMP_TO_SOURCE",
                        absPath: caller.absPath,
                        line: e.callSiteLine,
                        symbolName: sym.name,
                        preserveFocus: true,
                      });
                      return;
                    }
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
                  const found = baseLayout.edgeById.get(edge.id);
                  const msgParts = [
                    ed?.registeredAt ? `溯源: ${ed.registeredAt}` : "",
                    ed?.conditions?.length
                      ? `条件: ${ed.conditions.join(" && ")}`
                      : "",
                  ].filter(Boolean);

                  const srcNode = baseLayout.positionedSymbols.find(
                    (p) => p.sym.id === edge.source
                  )?.sym;
                  const dstNode = baseLayout.positionedSymbols.find(
                    (p) => p.sym.id === edge.target
                  )?.sym;

                  setSelectedEdgeDetail({
                    label: ed?.label,
                    registeredAt: ed?.registeredAt,
                    conditions: ed?.conditions ?? [],
                    absPath: srcNode?.absPath ?? dstNode?.absPath,
                    line: found?.callSiteLine ?? dstNode?.lineStart,
                  });

                  if (srcNode?.absPath && found?.callSiteLine) {
                    postToHost({
                      type: "JUMP_TO_SOURCE",
                      absPath: srcNode.absPath,
                      line: found.callSiteLine,
                      symbolName: dstNode?.name ?? srcNode.name,
                      conditionHint: msgParts.join(" · "),
                      preserveFocus: true,
                    });
                  } else if (dstNode?.absPath) {
                    postToHost({
                      type: "JUMP_TO_SOURCE",
                      absPath: dstNode.absPath,
                      line: dstNode.nameLine || dstNode.lineStart,
                      symbolName: dstNode.name,
                      conditionHint: msgParts.join(" · "),
                      preserveFocus: true,
                    });
                  }
                }}
              >
                <AutoFitOnFocus
                  focusKey={graphFocusKey}
                  recenterSeq={recenterSeq}
                  isPathSubgraph={baseLayout.isPathSubgraph}
                  layoutBounds={layoutBounds}
                  oneHopNodeIds={oneHopNodeIds}
                  hasManualExpansions={hasManualExpansions}
                  containerRef={graphContainerRef}
                />
                <Background gap={20} size={1} color="var(--fs-grid-dot)" />
                <Controls showInteractive={false} />
                {!state.isBottomDocked && (
                  <MiniMap
                    pannable
                    zoomable
                    style={{
                      background: "var(--fs-panel)",
                      border: "1px solid var(--fs-border)",
                    }}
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

              {/* High Fan-Out Cap Banner */}
              {!baseLayout.isPathSubgraph && hiddenFanoutTotal > 0 && (
                <div className="absolute left-3 top-3 z-20 flex items-center gap-2 rounded-lg border border-sky-500/50 bg-[var(--fs-panel)]/95 px-2.5 py-1 text-[10px] shadow-md">
                  <span className="text-[var(--fs-muted)]">
                    为保持流畅排版，已折叠其余 <b>+{hiddenFanoutTotal}</b> 个分支节点
                  </span>
                  <button
                    type="button"
                    onClick={() => setUncapFanout(true)}
                    className="rounded border border-cyan-500/50 bg-cyan-500/15 px-1.5 py-0.5 font-semibold text-[var(--fs-accent-text)] hover:bg-cyan-500/25"
                  >
                    全部展开
                  </button>
                </div>
              )}

              {baseLayout.isPathSubgraph &&
                pathFinderResult &&
                highlightedPathIdx != null && (
                  <div className="absolute left-3 top-3 z-20 flex flex-wrap items-center gap-2 rounded-lg border border-amber-500/60 bg-[var(--fs-panel)]/95 px-2.5 py-1.5 text-[11px] shadow-lg">
                    <span className="font-semibold text-[var(--fs-amber-fg)]">
                      🛣️ 路径子图 #{highlightedPathIdx + 1}/
                      {pathFinderResult.paths.length}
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
                            setHighlightedPathIdx(
                              (highlightedPathIdx + 1) % pathFinderResult.paths.length
                            )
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
                <div className="absolute right-3 top-3 z-20 max-w-sm rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5 text-[11px] shadow-lg">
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
          </div>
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
            <>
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
              <button
                type="button"
                onClick={() => {
                  setPathFinderOpen(true);
                  setPathStart({
                    id: contextMenu.symbol.id,
                    name: contextMenu.symbol.name,
                  });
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
                  setPathEnd({
                    id: contextMenu.symbol.id,
                    name: contextMenu.symbol.name,
                  });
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
                      file: normalizeSlash(contextMenu.symbol.file),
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
                  postToHost({
                    type: "OPEN_IN_STUDIO",
                    symbolId: contextMenu.symbol.id,
                  });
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
                text:
                  contextMenu.symbol.signature ||
                  `${contextMenu.symbol.qualifiedName}()`,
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
                  postToHost({
                    type: "ADD_EXCLUDED_DIR",
                    dir: dirOfFile(contextMenu.symbol.file),
                  });
                  setContextMenu(null);
                }}
                className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-[var(--fs-rose-fg)] hover:bg-[var(--fs-chip-bg)]"
              >
                <FolderX className="h-3 w-3 shrink-0" />
                <span className="truncate">
                  屏蔽目录 ({dirOfFile(contextMenu.symbol.file)})
                </span>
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
            className="w-full max-w-sm space-y-2 rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-3 text-xs shadow-2xl"
          >
            <div className="flex items-center justify-between border-b border-[var(--fs-border)] pb-1.5 font-semibold">
              <span>FlowSight 快捷键与交互速查</span>
              <button
                type="button"
                onClick={() => setHelpOpen(false)}
                aria-label="关闭速查"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
            <div className="grid grid-cols-2 gap-1.5 text-[11px]">
              <span className="font-mono text-[var(--fs-accent-text)]">
                {formatShortcutHint("ALT_R")}
              </span>
              <span>切换右侧关系图</span>
              <span className="font-mono text-[var(--fs-accent-text)]">
                {formatShortcutHint("ALT_L")}
              </span>
              <span>锁定 / 跟随焦点</span>
              <span className="font-mono text-[var(--fs-accent-text)]">
                {formatShortcutHint("ALT_SHIFT_F")}
              </span>
              <span>搜索全局符号</span>
              <span className="font-mono text-[var(--fs-accent-text)]">
                {formatShortcutHint("ALT_ARROWS")}
              </span>
              <span>历史后退 / 前进</span>
              <span className="font-mono text-[var(--fs-accent-text)]">/</span>
              <span>聚焦节点过滤框</span>
              <span className="font-mono text-[var(--fs-accent-text)]">
                ↑↓←→ / Enter
              </span>
              <span>大纲树 / 路径框遍历</span>
              <span className="font-mono text-[var(--fs-accent-text)]">单击 / 双击</span>
              <span>预览源码 / 设为焦点</span>
              <span className="font-mono text-[var(--fs-accent-text)]">右键节点</span>
              <span>上下文菜单 / 屏蔽</span>
            </div>
          </div>
        </div>
      )}

      {/* Legend (hidden in compact bottom-docked panel; still available via ? help modal) */}
      {!state.isBottomDocked && (
        <div className="flex flex-wrap items-center gap-2.5 border-t border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-1 text-[10px] text-[var(--fs-muted)]">
          <span>单击: 预览源码</span>
          <span>双击: 设焦点</span>
          <span>右键: 菜单</span>
          {viewStyle === "TREE" ? (
            <span>↑↓←→ / Enter: 导航</span>
          ) : (
            <span>滚轮平移 · 回到焦点校准</span>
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
