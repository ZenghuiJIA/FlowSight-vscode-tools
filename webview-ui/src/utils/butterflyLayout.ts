import dagre from "@dagrejs/dagre";
import { RelationEdgeDto, SymbolNodeDto } from "../types";
import {
  calcNodeWidth,
  capDirectionalFanout,
  computeOverloadNameCounts,
  DEFAULT_FANOUT_CAP,
  MergedButterflySlice,
  shouldShowParamSig,
} from "./butterflyGraph.js";

export interface PositionedSymbolItem {
  sym: SymbolNodeDto;
  role: "UPSTREAM" | "CENTER" | "DOWNSTREAM";
  x: number;
  y: number;
  width: number;
  height: number;
  showParamSig: boolean;
  isExpanded: boolean;
}

export interface BaseLayoutResult {
  positionedSymbols: PositionedSymbolItem[];
  visibleEdgesRaw: RelationEdgeDto[];
  inAdj: Map<string, RelationEdgeDto[]>;
  outAdj: Map<string, RelationEdgeDto[]>;
  edgeById: Map<string, RelationEdgeDto>;
  isPathSubgraph: boolean;
  hiddenUpstreamFanout: number;
  hiddenDownstreamFanout: number;
}

export function createEmptyBaseLayout(): BaseLayoutResult {
  return {
    positionedSymbols: [],
    visibleEdgesRaw: [],
    inAdj: new Map(),
    outAdj: new Map(),
    edgeById: new Map(),
    isPathSubgraph: false,
    hiddenUpstreamFanout: 0,
    hiddenDownstreamFanout: 0,
  };
}

/**
 * Pure Dagre layout computation decoupled from hover/search styling.
 * Should only be invoked when `GRAPH` view is active and visible (or during explicit SVG/PNG export).
 */
export function computeButterflyBaseLayout(
  merged: MergedButterflySlice | null,
  expandedUpstreamIds: string[] | undefined,
  expandedDownstreamIds: string[] | undefined,
  isNoisy: (sym: SymbolNodeDto) => boolean,
  options?: {
    showStack?: boolean;
    fanoutCap?: number;
    activePathSubgraph?: {
      nodes: SymbolNodeDto[];
      edges: RelationEdgeDto[];
      pathNodeIds: string[];
      pathEdgeIds: string[];
    } | null;
  }
): BaseLayoutResult {
  const showStack = options?.showStack ?? true;
  const fanoutCap = options?.fanoutCap ?? DEFAULT_FANOUT_CAP;
  const activePathSubgraph = options?.activePathSubgraph;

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
    g.setGraph({ rankdir: "LR", nodesep: 20, ranksep: 82, marginx: 32, marginy: 24 });
    g.setDefaultEdgeLabel(() => ({}));

    const overloadCounts = computeOverloadNameCounts(pathSyms.map((p) => p.sym));
    for (const { sym, role } of pathSyms) {
      const showParamSig = shouldShowParamSig(sym, overloadCounts);
      const width = calcNodeWidth(sym, role, { showStack, isExpanded: false });
      g.setNode(sym.id, { width, height: showParamSig ? 44 : 34 });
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

    const positionedSymbols: PositionedSymbolItem[] = pathSyms.map(({ sym, role }) => {
      const showParamSig = shouldShowParamSig(sym, overloadCounts);
      const width = calcNodeWidth(sym, role, { showStack, isExpanded: false });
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

    return {
      positionedSymbols,
      visibleEdgesRaw: pathEdges,
      inAdj,
      outAdj,
      edgeById,
      isPathSubgraph: true,
      hiddenUpstreamFanout: 0,
      hiddenDownstreamFanout: 0,
    };
  }

  if (!merged) return createEmptyBaseLayout();

  const expandedUpSet = new Set(expandedUpstreamIds ?? []);
  const expandedDownSet = new Set(expandedDownstreamIds ?? []);

  const minCallLine = new Map<string, number>();
  for (const e of merged.edges) {
    if (e.callSiteLine != null) {
      const prev = minCallLine.get(e.target);
      if (prev == null || e.callSiteLine < prev) {
        minCallLine.set(e.target, e.callSiteLine);
      }
    }
  }

  const rawUpstream = [
    ...merged.upstreamNodes.filter((n) => !isNoisy(n)),
    ...merged.lspUpstreamNodes.filter((n) => !isNoisy(n)),
  ];
  const rawDownstream = [
    ...[...merged.downstreamNodes]
      .filter((n) => !isNoisy(n))
      .sort((a, b) => {
        const la = minCallLine.get(a.id) ?? a.lineStart;
        const lb = minCallLine.get(b.id) ?? b.lineStart;
        return la - lb;
      }),
    ...merged.lspDownstreamNodes.filter((n) => !isNoisy(n)),
  ];

  const cappedUp = capDirectionalFanout(
    rawUpstream,
    merged.center.id,
    merged.edges,
    "UPSTREAM",
    expandedUpSet,
    fanoutCap
  );
  const cappedDown = capDirectionalFanout(
    rawDownstream,
    merged.center.id,
    merged.edges,
    "DOWNSTREAM",
    expandedDownSet,
    fanoutCap
  );

  const allSymbols: Array<{ sym: SymbolNodeDto; role: "UPSTREAM" | "CENTER" | "DOWNSTREAM" }> = [
    ...cappedUp.kept.map((sym) => ({ sym, role: "UPSTREAM" as const })),
    { sym: merged.center, role: "CENTER" as const },
    ...cappedDown.kept.map((sym) => ({ sym, role: "DOWNSTREAM" as const })),
  ];

  const seenIds = new Set<string>();
  const uniqueSymbols = allSymbols.filter(({ sym }) => {
    if (seenIds.has(sym.id)) return false;
    seenIds.add(sym.id);
    return true;
  });

  // Generous left margin when upstream is empty so center node has breathing room
  const marginx = cappedUp.kept.length === 0 ? 40 : 28;
  const g = new dagre.graphlib.Graph();
  g.setGraph({ rankdir: "LR", nodesep: 14, ranksep: 80, marginx, marginy: 24 });
  g.setDefaultEdgeLabel(() => ({}));

  const overloadCounts = computeOverloadNameCounts(uniqueSymbols.map((u) => u.sym));
  const dimsById = new Map<
    string,
    { width: number; height: number; showParamSig: boolean; isExpanded: boolean }
  >();

  for (const { sym, role } of uniqueSymbols) {
    const isExpanded =
      role === "UPSTREAM"
        ? expandedUpSet.has(sym.id)
        : role === "DOWNSTREAM"
        ? expandedDownSet.has(sym.id)
        : false;
    const showParamSig = shouldShowParamSig(sym, overloadCounts);
    const width = calcNodeWidth(sym, role, { showStack, isExpanded });
    const height = showParamSig ? 44 : 34;
    dimsById.set(sym.id, { width, height, showParamSig, isExpanded });
    g.setNode(sym.id, { width, height });
  }

  const visibleEdgesRaw = merged.edges.filter(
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

  const positionedSymbols: PositionedSymbolItem[] = uniqueSymbols.map(({ sym, role }) => {
    const pos = g.node(sym.id) ?? { x: 0, y: 0 };
    const dims = dimsById.get(sym.id)!;
    return {
      sym,
      role,
      x: pos.x - dims.width / 2,
      y: pos.y - dims.height / 2,
      width: dims.width,
      height: dims.height,
      showParamSig: dims.showParamSig,
      isExpanded: dims.isExpanded,
    };
  });

  return {
    positionedSymbols,
    visibleEdgesRaw,
    inAdj,
    outAdj,
    edgeById,
    isPathSubgraph: false,
    hiddenUpstreamFanout: cappedUp.hiddenCount,
    hiddenDownstreamFanout: cappedDown.hiddenCount,
  };
}
