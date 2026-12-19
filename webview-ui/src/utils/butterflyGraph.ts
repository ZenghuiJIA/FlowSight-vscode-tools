import {
  ArchLayer,
  ButterflySliceResponse,
  EdgeKind,
  LspHintItem,
  RelationEdgeDto,
  SymbolNodeDto,
} from "../types";
import {
  isHeaderSourcePair,
  normalizePathForCompare,
  normalizeSlash,
  pathsMatch,
} from "./symbolId.js";

export const DEFAULT_FANOUT_CAP = 30;

export interface TreeBranchItem {
  rowKey: string;
  node: SymbolNodeDto;
  edge: RelationEdgeDto;
  dir: "UPSTREAM" | "DOWNSTREAM";
  depth: number;
  isLsp: boolean;
  isRecursive?: boolean;
  children: TreeBranchItem[];
}

export interface MergedButterflySlice {
  center: SymbolNodeDto;
  upstreamNodes: SymbolNodeDto[];
  downstreamNodes: SymbolNodeDto[];
  lspUpstreamNodes: SymbolNodeDto[];
  lspDownstreamNodes: SymbolNodeDto[];
  edges: RelationEdgeDto[];
  /** Count of LSP hints silently merged into existing static nodes */
  mergedLspCount: number;
  /** Direct visible incoming count (static direct + net-new LSP, excluding noisy nodes) */
  visibleDirectIncoming: number;
  /** Direct visible outgoing count (static direct + net-new LSP, excluding noisy nodes) */
  visibleDirectOutgoing: number;
  /** Hidden noisy nodes across static + net-new LSP */
  hiddenByNoiseCount: number;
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

export function moduleColorHex(file: string): string {
  const norm = normalizeSlash(file || "external") || "external";
  const idx = norm.lastIndexOf("/");
  const key = idx > 0 ? norm.slice(0, idx) : norm;
  let h = 2166136261;
  for (let i = 0; i < key.length; i++) {
    h ^= key.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return MODULE_PALETTE[(h >>> 0) % MODULE_PALETTE.length];
}

export function edgeColorForKind(kind: EdgeKind, isLightTheme = false): string {
  if (isLightTheme) {
    switch (kind) {
      case "OPS_TABLE":
        return "#0284c7";
      case "ASYNC_CALLBACK":
        return "#d97706";
      case "WEAK_OVERRIDE":
        return "#7e22ce";
      case "VIRTUAL_DISPATCH":
        return "#059669";
      default:
        return "#475569";
    }
  }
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

export function layerColorHex(layer: ArchLayer, isLightTheme = false): string {
  if (isLightTheme) {
    switch (layer) {
      case "APP":
        return "#0284c7";
      case "HAL":
        return "#e11d48";
      case "CALLBACK":
        return "#d97706";
      default:
        return "#059669";
    }
  }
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

export function formatShortQualified(sym: Pick<SymbolNodeDto, "name" | "qualifiedName">): string {
  const qn = sym.qualifiedName || sym.name;
  const idx = qn.lastIndexOf("::");
  if (idx > 0) {
    const scope = qn.slice(0, idx).split("::").pop();
    if (scope) return `${scope}::${sym.name}`;
  }
  return sym.name;
}

export function compileNoiseRegexes(patterns: string[] | undefined): {
  regexes: RegExp[];
  invalidPatterns: string[];
} {
  const regexes: RegExp[] = [];
  const invalidPatterns: string[] = [];
  for (const p of patterns ?? []) {
    try {
      regexes.push(new RegExp(`^(?:${p})$`, "i"));
    } catch {
      invalidPatterns.push(p);
    }
  }
  return { regexes, invalidPatterns };
}

/**
 * Extracts clean bare function/method name and optional qualified name from an LSP hint,
 * handling C++ qualifiers (`ns::Class::fn`), templates (`fn<T>`), `~Destructor`, and `operator<<`.
 */
export function cleanLspSymbolNames(hint: LspHintItem): {
  bareName: string;
  qualifiedName: string;
} {
  const raw = (hint.qualifiedName || hint.name || "").trim();
  let s = raw;

  // Strip trailing parameter list `(...)`, preserving `operator()`
  if (s.endsWith(")")) {
    let depth = 0;
    let openIdx = -1;
    for (let i = s.length - 1; i >= 0; i--) {
      if (s[i] === ")") depth++;
      else if (s[i] === "(") {
        depth--;
        if (depth === 0) {
          openIdx = i;
          break;
        }
      }
    }
    if (openIdx > 0) {
      const before = s.slice(0, openIdx).trimEnd();
      if (!/(?:^|::)operator\s*$/.test(before)) {
        s = before;
      }
    }
  }

  // Strip trailing template args `<...>`, preserving `operator<`, `operator<<`, `operator->`, etc.
  if (s.endsWith(">") && !/(?:^|::)operator\s*(?:<<|>>|<=>|<=|>=|->\*?|<>|<|>)$/.test(s)) {
    let depth = 0;
    let openIdx = -1;
    for (let i = s.length - 1; i >= 0; i--) {
      if (s[i] === ">") depth++;
      else if (s[i] === "<") {
        depth--;
        if (depth === 0) {
          openIdx = i;
          break;
        }
      }
    }
    if (openIdx > 0) {
      const before = s.slice(0, openIdx).trimEnd();
      if (!/(?:^|::)operator\s*$/.test(before)) {
        s = before;
      }
    }
  }

  const idx = s.lastIndexOf("::");
  const bareName = (idx >= 0 ? s.slice(idx + 2) : s).trim() || hint.name;
  const qualifiedName = s || bareName;
  return { bareName, qualifiedName };
}

function inferWorkspaceRoot(center: SymbolNodeDto): string {
  const abs = normalizeSlash(center.absPath);
  const rel = normalizeSlash(center.file);
  if (!abs || !rel || rel === "external" || rel.startsWith("<")) return "";
  const lowerAbs = abs.toLowerCase();
  const lowerRel = rel.toLowerCase();
  if (lowerAbs.endsWith("/" + lowerRel)) {
    return abs.slice(0, abs.length - rel.length);
  }
  return "";
}

function resolveHintRelFile(hint: LspHintItem, workspaceRoot: string): string {
  if (hint.relFile) {
    const cleanRel = normalizeSlash(hint.relFile).replace(/^\/+/, "");
    if (cleanRel) return cleanRel;
  }
  const normAbs = normalizeSlash(hint.filePath);
  if (workspaceRoot) {
    const lowerAbs = normAbs.toLowerCase();
    const lowerRoot = workspaceRoot.toLowerCase();
    if (lowerAbs.startsWith(lowerRoot)) {
      return normAbs.slice(workspaceRoot.length).replace(/^\/+/, "");
    }
  }
  // Fallback: non-workspace external header/source keeps last 2 segments for display only
  return normAbs.split("/").filter(Boolean).slice(-2).join("/");
}

export function makeSyntheticLspSymbol(
  h: LspHintItem,
  idx: number,
  dir: "in" | "out",
  workspaceRoot = ""
): SymbolNodeDto {
  const { bareName, qualifiedName } = cleanLspSymbolNames(h);
  const relOrShortFile = resolveHintRelFile(h, workspaceRoot);
  const normAbs = normalizeSlash(h.filePath);
  return {
    id: `lsp:${dir}:${idx}:${normAbs}:${h.line1Based}`,
    name: bareName,
    qualifiedName: qualifiedName !== bareName ? qualifiedName : h.detail && h.detail.includes("::") && !h.detail.includes(" ") ? h.detail : bareName,
    signature: h.detail || `${qualifiedName}(...)`,
    file: relOrShortFile,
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
    brief: `clangd/LSP ${
      h.direction === "subtype" ? "多态实现" : dir === "in" ? "上游调用" : "下游调用"
    }`,
    candidates: [],
    unexpandedIncomingCount: 0,
    unexpandedOutgoingCount: 0,
  };
}

function isPlaceholderFile(sym: SymbolNodeDto): boolean {
  return (
    sym.isExternal ||
    !sym.absPath ||
    !sym.file ||
    sym.file === "external" ||
    sym.file.startsWith("<")
  );
}

function scopesCompatible(symQn: string, hintQn: string): boolean {
  const sIdx = symQn.lastIndexOf("::");
  const hIdx = hintQn.lastIndexOf("::");
  if (sIdx < 0 || hIdx < 0) return true;
  const sClass = symQn.slice(0, sIdx).split("::").pop();
  const hClass = hintQn.slice(0, hIdx).split("::").pop();
  return !sClass || !hClass || sClass === hClass;
}

function findMatchingStaticNode(
  pool: SymbolNodeDto[],
  hint: LspHintItem,
  bareName: string,
  qualifiedName: string
): SymbolNodeDto | undefined {
  const hintPath = hint.filePath || hint.relFile || "";

  // 1. Same file + close line range or matching bare name
  for (const n of pool) {
    const nodePath = n.absPath || n.file;
    if (nodePath && hintPath && pathsMatch(nodePath, hintPath)) {
      const anchorLine = n.nameLine || n.lineStart;
      const inBodyRange =
        hint.line1Based >= n.lineStart - 3 &&
        hint.line1Based <= Math.max(n.lineEnd, n.lineStart) + 3;
      if (Math.abs(anchorLine - hint.line1Based) <= 8 || inBodyRange || n.name === bareName) {
        return n;
      }
    }
  }

  // 2. External/SDK boundary stub OR `.h` declaration <-> `.c`/`.cpp` definition pair
  for (const n of pool) {
    if (n.name !== bareName) continue;
    if (!scopesCompatible(n.qualifiedName || n.name, qualifiedName)) continue;
    if (isPlaceholderFile(n)) {
      return n;
    }
    const nodePath = n.absPath || n.file;
    if (nodePath && hintPath && isHeaderSourcePair(nodePath, hintPath)) {
      return n;
    }
  }

  return undefined;
}

/**
 * Deduplicates and merges LSP hints into a Butterfly slice:
 * - Suppresses duplicate orange `lsp:*` nodes when static AST already has the callee/caller.
 * - Silently backfills `absPath`/`file`/`lineStart` onto `isExternal` static stubs and missing `callSiteLine`s.
 * - Normalizes `file` paths to `/` and sets `callSiteLine: h.callSiteLine1Based ?? null` (never callee's `lineStart`!).
 * - Computes accurate visible direct counts (`上游 X / 下游 Y`) and noise-filtered counts.
 */
export function mergeLspHintsWithSlice(
  slice: ButterflySliceResponse,
  fuseLsp: boolean,
  lspIncomingHints: LspHintItem[],
  lspOutgoingHints: LspHintItem[],
  isNoisy: (sym: SymbolNodeDto) => boolean
): MergedButterflySlice {
  const workspaceRoot = inferWorkspaceRoot(slice.center);
  const center: SymbolNodeDto = {
    ...slice.center,
    file: normalizeSlash(slice.center.file) || slice.center.file,
  };
  const upstreamMap = new Map<string, SymbolNodeDto>(
    slice.upstreamNodes.map((n) => [
      n.id,
      { ...n, file: normalizeSlash(n.file) || n.file },
    ])
  );
  const downstreamMap = new Map<string, SymbolNodeDto>(
    slice.downstreamNodes.map((n) => [
      n.id,
      { ...n, file: normalizeSlash(n.file) || n.file },
    ])
  );
  const edges: RelationEdgeDto[] = slice.edges.map((e) => ({ ...e }));

  let mergedLspCount = 0;
  const lspUpstreamNodes: SymbolNodeDto[] = [];
  const lspDownstreamNodes: SymbolNodeDto[] = [];

  if (fuseLsp) {
    const upPool = () => [center, ...upstreamMap.values()];
    const seenNetIn = new Set<string>();
    for (let i = 0; i < lspIncomingHints.length && lspUpstreamNodes.length < 12; i++) {
      const h = lspIncomingHints[i];
      const { bareName, qualifiedName } = cleanLspSymbolNames(h);
      const matched = findMatchingStaticNode(upPool(), h, bareName, qualifiedName);
      if (matched) {
        mergedLspCount++;
        if (matched.id !== center.id && isPlaceholderFile(matched) && h.filePath) {
          upstreamMap.set(matched.id, {
            ...matched,
            absPath: h.filePath,
            file: resolveHintRelFile(h, workspaceRoot) || matched.file,
            lineStart: h.line1Based || matched.lineStart,
            lineEnd: Math.max(matched.lineEnd, h.line1Based || matched.lineStart),
            nameLine: h.line1Based || matched.nameLine,
          });
        }
        if (h.callSiteLine1Based) {
          const existingEdge = edges.find(
            (e) => e.source === matched.id && e.target === center.id && !e.callSiteLine
          );
          if (existingEdge) {
            existingEdge.callSiteLine = h.callSiteLine1Based;
          }
        }
        continue;
      }

      const dedupKey = `${normalizePathForCompare(h.relFile || h.filePath)}:${h.line1Based}:${bareName}`;
      if (seenNetIn.has(dedupKey)) continue;
      seenNetIn.add(dedupKey);

      const syn = makeSyntheticLspSymbol(h, lspUpstreamNodes.length, "in", workspaceRoot);
      lspUpstreamNodes.push(syn);
      const callerCallLine = h.callSiteLine1Based ?? syn.lineStart;
      edges.push({
        id: `lsp_edge_in_${lspUpstreamNodes.length - 1}`,
        source: syn.id,
        target: center.id,
        kind: "ASYNC_CALLBACK",
        relationType: "INVOKE_CB",
        label: "LSP",
        registeredAt: `${syn.file}:${callerCallLine}`,
        callSiteLine: callerCallLine,
        callSiteFile: syn.file,
        callSiteExpr: null,
        conditions: [],
      });
    }

    const downPool = () => [center, ...downstreamMap.values()];
    const seenNetOut = new Set<string>();
    for (let i = 0; i < lspOutgoingHints.length && lspDownstreamNodes.length < 15; i++) {
      const h = lspOutgoingHints[i];
      const { bareName, qualifiedName } = cleanLspSymbolNames(h);
      const matched = findMatchingStaticNode(downPool(), h, bareName, qualifiedName);
      if (matched) {
        mergedLspCount++;
        if (matched.id !== center.id && isPlaceholderFile(matched) && h.filePath) {
          downstreamMap.set(matched.id, {
            ...matched,
            absPath: h.filePath,
            file: resolveHintRelFile(h, workspaceRoot) || matched.file,
            lineStart: h.line1Based || matched.lineStart,
            lineEnd: Math.max(matched.lineEnd, h.line1Based || matched.lineStart),
            nameLine: h.line1Based || matched.nameLine,
          });
        }
        if (h.callSiteLine1Based) {
          const existingEdge = edges.find(
            (e) => e.source === center.id && e.target === matched.id && !e.callSiteLine
          );
          if (existingEdge) {
            existingEdge.callSiteLine = h.callSiteLine1Based;
          }
        }
        continue;
      }

      const dedupKey = `${normalizePathForCompare(h.relFile || h.filePath)}:${h.line1Based}:${bareName}`;
      if (seenNetOut.has(dedupKey)) continue;
      seenNetOut.add(dedupKey);

      const syn = makeSyntheticLspSymbol(h, lspDownstreamNodes.length, "out", workspaceRoot);
      lspDownstreamNodes.push(syn);
      const callSiteLine = h.callSiteLine1Based ?? null;
      edges.push({
        id: `lsp_edge_out_${lspDownstreamNodes.length - 1}`,
        source: center.id,
        target: syn.id,
        kind: h.direction === "subtype" ? "VIRTUAL_DISPATCH" : "DIRECT",
        relationType: h.direction === "subtype" ? "VIRTUAL_CALL" : "CALL",
        label: h.direction === "subtype" ? "LSP subtype" : "LSP",
        registeredAt: `${syn.file}:${syn.lineStart}`,
        callSiteLine,
        callSiteFile: callSiteLine ? center.file : null,
        callSiteExpr: null,
        conditions: [],
      });
    }
  }

  const upstreamNodes = [...upstreamMap.values()];
  const downstreamNodes = [...downstreamMap.values()];

  // Count noise-hidden nodes across static + net-new LSP
  let hiddenByNoiseCount = 0;
  for (const n of upstreamNodes) if (isNoisy(n)) hiddenByNoiseCount++;
  for (const n of downstreamNodes) if (isNoisy(n)) hiddenByNoiseCount++;
  for (const n of lspUpstreamNodes) if (isNoisy(n)) hiddenByNoiseCount++;
  for (const n of lspDownstreamNodes) if (isNoisy(n)) hiddenByNoiseCount++;

  // Compute accurate visible direct incoming/outgoing counts adjacent to `center`
  const allNodeMap = new Map<string, SymbolNodeDto>([[center.id, center]]);
  for (const n of upstreamNodes) allNodeMap.set(n.id, n);
  for (const n of downstreamNodes) allNodeMap.set(n.id, n);
  for (const n of lspUpstreamNodes) allNodeMap.set(n.id, n);
  for (const n of lspDownstreamNodes) allNodeMap.set(n.id, n);

  const directInIds = new Set<string>();
  const directOutIds = new Set<string>();
  for (const e of edges) {
    if (e.target === center.id && e.source !== center.id) {
      const src = allNodeMap.get(e.source);
      if (src && !isNoisy(src)) directInIds.add(src.id);
    }
    if (e.source === center.id && e.target !== center.id) {
      const dst = allNodeMap.get(e.target);
      if (dst && !isNoisy(dst)) directOutIds.add(dst.id);
    }
  }

  return {
    center,
    upstreamNodes,
    downstreamNodes,
    lspUpstreamNodes,
    lspDownstreamNodes,
    edges,
    mergedLspCount,
    visibleDirectIncoming: directInIds.size,
    visibleDirectOutgoing: directOutIds.size,
    hiddenByNoiseCount,
  };
}

/**
 * Counts genuinely distinct static/C++ overload definitions per bare symbol name.
 * Excludes synthetic `lsp:*` stubs so single C functions never show false overload parameter lines.
 */
export function computeOverloadNameCounts(symbols: SymbolNodeDto[]): Map<string, number> {
  const seenStaticIds = new Set<string>();
  const counts = new Map<string, number>();
  for (const sym of symbols) {
    if (sym.id.startsWith("lsp:")) continue;
    if (seenStaticIds.has(sym.id)) continue;
    seenStaticIds.add(sym.id);
    counts.set(sym.name, (counts.get(sym.name) ?? 0) + 1);
  }
  return counts;
}

export function shouldShowParamSig(
  sym: SymbolNodeDto,
  overloadNameCounts: Map<string, number>
): boolean {
  return (
    Boolean(sym.paramTypeSig && sym.paramTypeSig.length > 0) &&
    ((overloadNameCounts.get(sym.name) ?? 0) > 1 || (sym.candidates?.length ?? 0) > 1)
  );
}

/**
 * Budgets compact node width for function/Class::method label, ISR/External icons,
 * multi-candidate pill badge (`#1/2 ▾`), stack size (`SU 36B`), and `+N/-` buttons.
 */
export function calcNodeWidth(
  sym: SymbolNodeDto,
  role: "UPSTREAM" | "CENTER" | "DOWNSTREAM",
  options?: { showStack?: boolean; isExpanded?: boolean }
): number {
  const isCenter = role === "CENTER";
  const showStack = options?.showStack ?? true;
  const isExpanded = options?.isExpanded ?? false;

  const lbl = `${formatShortQualified(sym)}()`;
  const textPx = lbl.length * 7.1;

  let controlsPx = 26; // horizontal padding + gap
  if (sym.isIsr) controlsPx += 15;
  if (sym.isExternal) controlsPx += 15;
  if ((sym.candidates?.length ?? 0) > 1) {
    controlsPx += 48; // `#1/2 ▾` pill badge
  }
  if (showStack && !sym.isExternal && sym.stackBytes > 0) {
    controlsPx += sym.stackIsSu ? 52 : 36;
  }
  if (role === "UPSTREAM") {
    if (isExpanded) controlsPx += 22;
    if (sym.unexpandedIncomingCount > 0) controlsPx += 32;
  } else if (role === "DOWNSTREAM") {
    if (isExpanded) controlsPx += 22;
    if (sym.unexpandedOutgoingCount > 0) controlsPx += 32;
  }

  const minW = isCenter ? 232 : 200;
  const maxW = isCenter ? 344 : 320;
  return Math.round(Math.max(minW, Math.min(maxW, textPx + controlsPx)));
}

export function computeConnectedSubgraph(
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

export function buildTreeBranches(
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

/**
 * Caps extreme single-direction fan-out (default 30 nodes per side) before Dagre layout
 * so 100+ callee dispatchers never freeze the render thread, while always preserving
 * explicitly expanded nodes and 1-hop priority order.
 */
export function capDirectionalFanout(
  orderedNodes: SymbolNodeDto[],
  centerId: string,
  edges: RelationEdgeDto[],
  direction: "UPSTREAM" | "DOWNSTREAM",
  expandedIds: Set<string>,
  cap: number
): { kept: SymbolNodeDto[]; hiddenCount: number } {
  if (cap <= 0 || orderedNodes.length <= cap) {
    return { kept: orderedNodes, hiddenCount: 0 };
  }

  const directNeighborIds = new Set<string>();
  for (const e of edges) {
    if (direction === "DOWNSTREAM" && e.source === centerId) {
      directNeighborIds.add(e.target);
    } else if (direction === "UPSTREAM" && e.target === centerId) {
      directNeighborIds.add(e.source);
    }
  }

  // Prioritize explicitly expanded nodes, then direct 1-hop neighbors, then deeper hops
  const prioritized = [...orderedNodes].sort((a, b) => {
    const expA = expandedIds.has(a.id) ? 0 : 1;
    const expB = expandedIds.has(b.id) ? 0 : 1;
    if (expA !== expB) return expA - expB;
    const dirA = directNeighborIds.has(a.id) ? 0 : 1;
    const dirB = directNeighborIds.has(b.id) ? 0 : 1;
    return dirA - dirB;
  });

  const keptSet = new Set(prioritized.slice(0, cap).map((n) => n.id));
  const kept = orderedNodes.filter((n) => keptSet.has(n.id));
  return {
    kept,
    hiddenCount: Math.max(0, orderedNodes.length - kept.length),
  };
}
