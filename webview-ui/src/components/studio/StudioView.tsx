import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import dagre from "@dagrejs/dagre";
import {
  Background,
  Controls,
  Edge,
  Node,
  ReactFlow,
  ReactFlowProvider,
  useNodesInitialized,
  useNodesState,
  useReactFlow,
} from "@xyflow/react";
import {
  Activity,
  AlertTriangle,
  BookOpen,
  ClipboardCopy,
  Download,
  FileCode2,
  FileText,
  Flame,
  FolderOpen,
  FolderOutput,
  Image as ImageIcon,
  Layers,
  Network,
  RotateCcw,
  Wrench,
  Zap,
} from "lucide-react";
import { ArchLayer, DomainProfile, HostStatePayload } from "../../types";
import { postToHost } from "../../vscodeApi";
import { ButterflyNode, ButterflyNodeData } from "../shared/ButterflyNode";
import { RelationEdge, RelationEdgeCustomData } from "../shared/RelationEdge";
import {
  buildStandaloneSvg,
  buildStudioMermaid,
  buildStudioSequenceMermaid,
  renderSvgToPngDataUrl,
  SimpleSvgBand,
} from "../../utils/exportGraph";
import {
  formatCompactLocation,
  normalizeSlash,
  pathsMatch,
  sanitizeExportFilename,
} from "../../utils/symbolId";

type StudioTab = "STORY" | "CANVAS" | "SWIMLANE" | "SEQUENCE";

const LANE_TOP_PAD = 24;
const LANE_HEADER_H = 38;
const LANE_ROW_GAP = 16;
const MAX_COLS_PER_LANE = 5;
const LANE_ORDER: ArchLayer[] = ["APP", "CORE", "CALLBACK", "HAL"];

const LAYER_COLORS: Record<ArchLayer, { badge: string; border: string; hex: string }> = {
  APP: { badge: "bg-sky-500/20 text-[var(--fs-sky-fg)]", border: "border-sky-500/40", hex: "#38bdf8" },
  CORE: {
    badge: "bg-emerald-500/20 text-[var(--fs-emerald-fg)]",
    border: "border-emerald-500/40",
    hex: "#34d399",
  },
  CALLBACK: {
    badge: "bg-amber-500/20 text-[var(--fs-amber-fg)]",
    border: "border-amber-500/40",
    hex: "#fbbf24",
  },
  HAL: { badge: "bg-rose-500/20 text-[var(--fs-rose-fg)]", border: "border-rose-500/40", hex: "#fb7185" },
};

const SwimlaneBandNode = React.memo(
  ({ data }: { data: { label: string; width: number; height: number } }) => (
    <div
      style={{ width: data.width, height: data.height }}
      className="pointer-events-none flex items-start rounded-xl border border-[var(--fs-border)] bg-[var(--fs-swimlane-bg)] px-3 py-2"
    >
      <span className="rounded bg-[var(--fs-chip-bg)] px-2 py-0.5 text-[11px] font-semibold text-[var(--fs-accent-text)]">
        {data.label}
      </span>
    </div>
  )
);

const nodeTypes = { butterflyNode: ButterflyNode, swimlaneBand: SwimlaneBandNode };
const edgeTypes = { relationEdge: RelationEdge };

interface SequenceStepItem {
  key: string;
  depth: number;
  source: NonNullable<HostStatePayload["studio"]>["nodes"][number];
  target: NonNullable<HostStatePayload["studio"]>["nodes"][number];
  edge: NonNullable<HostStatePayload["studio"]>["edges"][number];
  cumStackBytes: number;
  isCritical: boolean;
}

const LAYER_LABELS: Record<DomainProfile, Record<ArchLayer, string>> = {
  EMBEDDED_MCU: {
    APP: "L1 · 应用与任务层 (APP / Main)",
    CORE: "L2 · 核心模块与协议层 (CORE · 原样搬迁区)",
    CALLBACK: "L3 · 事件与异步回调总线 (CALLBACK)",
    HAL: "L4 · 硬件抽象与驱动层 (HAL / BSP / OSAL · 移植边界)",
  },
  LINUX_KERNEL: {
    APP: "L1 · 用户态接口与模块入口 (fops / sysfs / init)",
    CORE: "L2 · 驱动核心逻辑与协议状态机 (CORE)",
    CALLBACK: "L3 · 异步上下文 (IRQ / Workqueue / Timer)",
    HAL: "L4 · 内核总线与子系统 API (I2C / SPI / Regmap / Devm)",
  },
  GENERAL_CCPP: {
    APP: "L1 · 公开 API 与示例入口 (App / Demo)",
    CORE: "L2 · 核心引擎与算法实现 (CORE)",
    CALLBACK: "L3 · 钩子回调与虚函数多态扩展 (Hooks / Virtual)",
    HAL: "L4 · 系统与平台抽象层 (OS / Platform)",
  },
};

function handleActivateKey(e: React.KeyboardEvent, fn: () => void) {
  if (e.key === "Enter" || e.key === " ") {
    e.preventDefault();
    fn();
  }
}

const StudioAutoFit: React.FC<{
  fitKey: string;
  containerRef: React.RefObject<HTMLDivElement | null>;
}> = ({ fitKey, containerRef }) => {
  const { fitView } = useReactFlow();
  const nodesInitialized = useNodesInitialized();
  const lastFitKeyRef = useRef<string>("");

  useEffect(() => {
    if (!nodesInitialized) return;
    if (lastFitKeyRef.current === fitKey) return;
    lastFitKeyRef.current = fitKey;
    const id = requestAnimationFrame(() => {
      void fitView({ padding: 0.14, duration: 180 });
    });
    return () => cancelAnimationFrame(id);
  }, [fitKey, nodesInitialized, fitView]);

  useEffect(() => {
    const el = containerRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    let timer: number | null = null;
    const ro = new ResizeObserver(() => {
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        void fitView({ padding: 0.14, duration: 140 });
      }, 140);
    });
    ro.observe(el);
    return () => {
      if (timer !== null) window.clearTimeout(timer);
      ro.disconnect();
    };
  }, [containerRef, fitView]);

  return null;
};

export const StudioView: React.FC<{ state: HostStatePayload; isVisible?: boolean }> = ({
  state,
  isVisible = true,
}) => {
  const [tab, setTab] = useState<StudioTab>("SWIMLANE");
  const [heatmap, setHeatmap] = useState(true);
  const [expandedSnippets, setExpandedSnippets] = useState<Record<string, boolean>>({});
  const [suInputOpen, setSuInputOpen] = useState(false);
  const [suText, setSuText] = useState(state.studioSuText ?? "");
  const [budgetInput, setBudgetInput] = useState(
    state.studioBudgetOverride ? String(state.studioBudgetOverride) : ""
  );
  const [seqQuery, setSeqQuery] = useState("");
  const [seqFilterMode, setSeqFilterMode] = useState<"ALL" | "CRITICAL" | "CROSS_OR_CB">("ALL");
  const [resetCounter, setResetCounter] = useState(0);
  const [exportErr, setExportErr] = useState<string | null>(null);
  const [localManualPos, setLocalManualPos] = useState<Record<string, { x: number; y: number }>>(
    () => state.studioManualPositions ?? {}
  );
  const userToggledDrawerRef = useRef(false);
  const studioGraphRef = useRef<HTMLDivElement | null>(null);
  const [portDrawerOpen, setPortDrawerOpen] = useState(
    () => typeof window === "undefined" || window.innerWidth >= 960
  );

  useEffect(() => {
    if (typeof state.studioSuText === "string") {
      setSuText(state.studioSuText);
    }
  }, [state.studioSuText]);

  useEffect(() => {
    setBudgetInput(state.studioBudgetOverride ? String(state.studioBudgetOverride) : "");
  }, [state.studioBudgetOverride]);

  useEffect(() => {
    setLocalManualPos(state.studioManualPositions ?? {});
  }, [state.studioManualPositions, state.studio?.rootSymbolId]);

  useEffect(() => {
    const onResize = () => {
      if (userToggledDrawerRef.current) return;
      setPortDrawerOpen(window.innerWidth >= 960);
    };
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  const chain = state.studio;

  const onToggleSnippet = useCallback((id: string) => {
    setExpandedSnippets((prev) => ({ ...prev, [id]: !prev[id] }));
  }, []);

  const onChangeLayer = useCallback((id: string, layer: ArchLayer) => {
    postToHost({ type: "SET_LAYER_OVERRIDE", nodeId: id, layer });
  }, []);

  const { layoutNodes, flowEdges, laneRanges } = useMemo(() => {
    if (!isVisible || !chain || (tab !== "CANVAS" && tab !== "SWIMLANE")) {
      return {
        layoutNodes: [] as Node[],
        flowEdges: [] as Edge<RelationEdgeCustomData>[],
        laneRanges: [] as Array<{ layer: ArchLayer; top: number; bottom: number }>,
      };
    }

    const criticalNodes = new Set(chain.stackMetrics.criticalPathNodeIds);
    const criticalEdges = new Set(chain.stackMetrics.criticalPathEdgeIds);
    const recursionNodes = new Set(chain.stackMetrics.recursionNodeIds);
    const recursionEdges = new Set(chain.stackMetrics.recursionEdgeIds);

    // Compute BFS topological depth from rootSymbolId for cleaner ordering
    const topoDepth = new Map<string, number>();
    const bfsQ: Array<[string, number]> = [[chain.rootSymbolId, 0]];
    topoDepth.set(chain.rootSymbolId, 0);
    while (bfsQ.length > 0) {
      const [cid, d] = bfsQ.shift()!;
      for (const e of chain.edges) {
        if (e.source === cid && !topoDepth.has(e.target)) {
          topoDepth.set(e.target, d + 1);
          bfsQ.push([e.target, d + 1]);
        }
      }
    }

    const orderedNodes = [...chain.nodes].sort((a, b) => {
      const da = topoDepth.get(a.id) ?? 999;
      const db = topoDepth.get(b.id) ?? 999;
      return da - db || a.lineStart - b.lineStart;
    });

    // Only run Dagre when CANVAS tab is active; skip wasted layout in SWIMLANE
    const dagrePos = new Map<string, { x: number; y: number }>();
    if (tab === "CANVAS") {
      const g = new dagre.graphlib.Graph();
      g.setGraph({
        rankdir: "TB",
        nodesep: 34,
        ranksep: 90,
        marginx: 24,
        marginy: 24,
      });
      g.setDefaultEdgeLabel(() => ({}));
      for (const n of orderedNodes) {
        g.setNode(n.id, { width: 255, height: expandedSnippets[n.id] ? 210 : 88 });
      }
      for (const e of chain.edges) {
        g.setEdge(e.source, e.target);
      }
      dagre.layout(g);
      for (const n of orderedNodes) {
        const pos = g.node(n.id) ?? { x: 0, y: 0 };
        dagrePos.set(n.id, { x: pos.x - 125, y: pos.y - 40 });
      }
    }

    // Dynamic wrapped swimlane coordinates & band heights
    const swimPos = new Map<string, { x: number; y: number }>();
    const computedLaneRanges: Array<{ layer: ArchLayer; top: number; bottom: number; height: number }> =
      [];
    let maxUsedCols = 2;

    if (tab === "SWIMLANE") {
      const nodesByLayer: Record<ArchLayer, typeof orderedNodes> = {
        APP: [],
        CORE: [],
        CALLBACK: [],
        HAL: [],
      };
      for (const n of orderedNodes) {
        nodesByLayer[n.layer].push(n);
      }

      let cursorY = LANE_TOP_PAD;
      for (const ly of LANE_ORDER) {
        const list = nodesByLayer[ly];
        const top = cursorY;
        let innerY = top + LANE_HEADER_H;
        if (list.length === 0) {
          const emptyH = 110;
          computedLaneRanges.push({ layer: ly, top, bottom: top + emptyH, height: emptyH });
          cursorY = top + emptyH + 16;
          continue;
        }
        const rows = Math.ceil(list.length / MAX_COLS_PER_LANE);
        maxUsedCols = Math.max(maxUsedCols, Math.min(MAX_COLS_PER_LANE, list.length));
        for (let r = 0; r < rows; r++) {
          const sliceRow = list.slice(r * MAX_COLS_PER_LANE, (r + 1) * MAX_COLS_PER_LANE);
          let rowMaxH = 96;
          for (let c = 0; c < sliceRow.length; c++) {
            const nd = sliceRow[c];
            const ndH = expandedSnippets[nd.id] ? 225 : 96;
            rowMaxH = Math.max(rowMaxH, ndH);
            swimPos.set(nd.id, { x: 40 + c * 285, y: innerY });
          }
          innerY += rowMaxH + LANE_ROW_GAP;
        }
        const laneH = Math.max(135, innerY - top + 6);
        computedLaneRanges.push({ layer: ly, top, bottom: top + laneH, height: laneH });
        cursorY = top + laneH + 16;
      }
    }

    const nodes: Node[] = orderedNodes.map((n) => {
      let x = 0;
      let y = 0;
      if (tab === "SWIMLANE") {
        const sp = swimPos.get(n.id);
        if (sp) {
          x = sp.x;
          y = sp.y;
        }
      } else {
        const saved = localManualPos[n.id];
        const dp = saved ?? dagrePos.get(n.id) ?? { x: 0, y: 0 };
        x = dp.x;
        y = dp.y;
      }
      const cardH = expandedSnippets[n.id] ? 210 : 88;
      return {
        id: n.id,
        type: "butterflyNode",
        position: { x, y },
        initialWidth: 255,
        initialHeight: cardH,
        data: {
          symbol: n,
          role: "STUDIO",
          showStack: true,
          handleOrientation: "TB",
          isCriticalPath: heatmap && criticalNodes.has(n.id),
          isRecursion: recursionNodes.has(n.id),
          snippetExpanded: Boolean(expandedSnippets[n.id]),
          onToggleSnippet,
          onChangeLayer,
        } as ButterflyNodeData,
      };
    });

    if (tab === "SWIMLANE") {
      const bandWidth = Math.max(820, maxUsedCols * 285 + 80);
      const bandNodes: Node[] = computedLaneRanges.map((lr) => ({
        id: `lane_band_${lr.layer}`,
        type: "swimlaneBand",
        position: { x: 16, y: lr.top },
        width: bandWidth,
        height: lr.height,
        initialWidth: bandWidth,
        initialHeight: lr.height,
        draggable: false,
        selectable: false,
        focusable: false,
        zIndex: -1,
        data: {
          label: LAYER_LABELS[chain.domainProfile][lr.layer],
          width: bandWidth,
          height: lr.height,
        },
      }));
      nodes.unshift(...bandNodes);
    }

    const edges: Edge<RelationEdgeCustomData>[] = chain.edges.map((e) => ({
      id: e.id,
      source: e.source,
      target: e.target,
      type: "relationEdge",
      data: {
        kind: e.kind,
        relationType: e.relationType,
        label: e.label,
        registeredAt: e.registeredAt,
        conditions: e.conditions,
        isCriticalPath: heatmap && criticalEdges.has(e.id),
        isRecursion: recursionEdges.has(e.id),
      },
    }));

    return { layoutNodes: nodes, flowEdges: edges, laneRanges: computedLaneRanges };
  }, [isVisible, chain, tab, heatmap, expandedSnippets, localManualPos, onToggleSnippet, onChangeLayer]);

  const [flowNodes, setFlowNodes, onNodesChange] = useNodesState<Node>(layoutNodes);
  useEffect(() => {
    setFlowNodes(layoutNodes);
  }, [layoutNodes, setFlowNodes]);

  const { sequenceSteps, sequenceTruncated } = useMemo(() => {
    if (!chain) return { sequenceSteps: [] as SequenceStepItem[], sequenceTruncated: false };
    const nodeMap = new Map(chain.nodes.map((n) => [n.id, n]));
    const criticalEdges = new Set(chain.stackMetrics.criticalPathEdgeIds);
    const outEdges = new Map<string, typeof chain.edges>();
    for (const e of chain.edges) {
      const list = outEdges.get(e.source) ?? [];
      list.push(e);
      outEdges.set(e.source, list);
    }
    for (const list of outEdges.values()) {
      list.sort((a, b) => (a.callSiteLine ?? 999999) - (b.callSiteLine ?? 999999));
    }

    const steps: SequenceStepItem[] = [];
    let truncated = false;
    const activeStack = new Set<string>();
    const expandedOnce = new Set<string>();
    const rootNode = nodeMap.get(chain.rootSymbolId);
    const rootStack = rootNode?.stackBytes ?? 0;

    const dfs = (currId: string, depth: number, ancestorBytes: number) => {
      if (steps.length >= 200) {
        truncated = true;
        return;
      }
      if (depth > 12) return;
      const srcNode = nodeMap.get(currId);
      if (!srcNode) return;
      const edgesList = outEdges.get(currId) ?? [];
      for (const e of edgesList) {
        if (steps.length >= 200) {
          truncated = true;
          return;
        }
        const tgtNode = nodeMap.get(e.target);
        if (!tgtNode) continue;
        const isAsync = e.relationType === "BIND" || e.kind === "ASYNC_CALLBACK";
        const cum = isAsync ? tgtNode.stackBytes : ancestorBytes + tgtNode.stackBytes;
        steps.push({
          key: `${steps.length}_${e.id}`,
          depth,
          source: srcNode,
          target: tgtNode,
          edge: e,
          cumStackBytes: cum,
          isCritical: criticalEdges.has(e.id),
        });
        // Expand each subtree at most once to avoid exponential DAG blowup on shared helpers
        if (!activeStack.has(tgtNode.id) && !expandedOnce.has(tgtNode.id)) {
          expandedOnce.add(tgtNode.id);
          activeStack.add(tgtNode.id);
          dfs(tgtNode.id, depth + 1, cum);
          activeStack.delete(tgtNode.id);
        }
      }
    };

    activeStack.add(chain.rootSymbolId);
    expandedOnce.add(chain.rootSymbolId);
    dfs(chain.rootSymbolId, 0, rootStack);
    return { sequenceSteps: steps, sequenceTruncated: truncated };
  }, [chain]);

  const filteredSequenceSteps = useMemo(() => {
    const q = seqQuery.trim().toLowerCase();
    return sequenceSteps.filter((st) => {
      if (seqFilterMode === "CRITICAL" && !st.isCritical) return false;
      if (
        seqFilterMode === "CROSS_OR_CB" &&
        st.source.layer === st.target.layer &&
        st.edge.kind === "DIRECT"
      ) {
        return false;
      }
      if (!q) return true;
      return (
        st.source.name.toLowerCase().includes(q) ||
        st.target.name.toLowerCase().includes(q) ||
        st.source.layer.toLowerCase().includes(q) ||
        st.target.layer.toLowerCase().includes(q) ||
        (st.edge.label ?? "").toLowerCase().includes(q)
      );
    });
  }, [sequenceSteps, seqQuery, seqFilterMode]);

  // Worst-case stack critical path frame-by-frame breakdown
  const criticalFrames = useMemo(() => {
    if (!chain) return [];
    const byId = new Map(chain.nodes.map((n) => [n.id, n]));
    let cum = 0;
    return chain.stackMetrics.criticalPathNodeIds
      .map((id) => byId.get(id))
      .filter((n): n is NonNullable<typeof n> => Boolean(n))
      .map((n) => {
        cum += n.stackBytes;
        return { node: n, cumBytes: cum };
      });
  }, [chain]);

  // Pre-group node IDs by normalized relative file for batch file-level layer override
  const nodeIdsByFile = useMemo(() => {
    const map = new Map<string, string[]>();
    if (!chain) return map;
    for (const n of chain.nodes) {
      if (n.isExternal || !n.file) continue;
      const key = normalizeSlash(n.file);
      const arr = map.get(key) ?? [];
      arr.push(n.id);
      map.set(key, arr);
    }
    return map;
  }, [chain]);

  const buildStudioSvg = useCallback(() => {
    if (!chain) return "";
    const bands: SimpleSvgBand[] = flowNodes
      .filter((n) => n.type === "swimlaneBand")
      .map((n) => {
        const bd = n.data as { label: string; width: number; height: number };
        return {
          x: n.position.x,
          y: n.position.y,
          width: bd.width,
          height: bd.height,
          label: bd.label,
        };
      });
    const svgNodes = flowNodes
      .filter((n) => n.type === "butterflyNode")
      .map((n) => {
        const sym = (n.data as ButterflyNodeData).symbol;
        const h = expandedSnippets[sym.id] ? 210 : 88;
        return {
          id: n.id,
          x: n.position.x,
          y: n.position.y,
          width: 255,
          height: h,
          title: `${sym.name}()`,
          subtitle: `[${sym.layer}] ${normalizeSlash(sym.file)}:${sym.lineStart} (${sym.stackIsSu ? "" : "~"}${sym.stackBytes}B)`,
          isCenter: sym.id === chain.rootSymbolId,
          accentColor: LAYER_COLORS[sym.layer].hex,
        };
      });
    const svgEdges = flowEdges.map((e) => {
      const kind = e.data?.kind ?? "DIRECT";
      const color = e.data?.isCriticalPath
        ? "#ef4444"
        : e.data?.isRecursion
        ? "#d946ef"
        : kind === "OPS_TABLE"
        ? "#22d3ee"
        : kind === "ASYNC_CALLBACK"
        ? "#f59e0b"
        : kind === "VIRTUAL_DISPATCH"
        ? "#34d399"
        : kind === "WEAK_OVERRIDE"
        ? "#c084fc"
        : "#64748b";
      return {
        sourceId: e.source,
        targetId: e.target,
        color,
        dashed: kind !== "DIRECT",
        label: e.data?.label,
      };
    });
    return buildStandaloneSvg(svgNodes, svgEdges, `FlowSight Studio — ${chain.entryName}()`, {
      direction: "TB",
      bands,
    });
  }, [chain, flowNodes, flowEdges, expandedSnippets]);

  if (!chain) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-xs text-[var(--fs-muted)]">
        <p>请先在左侧入口树或代码编辑器中选择一个入口函数进入全景工作台。</p>
        <button
          type="button"
          onClick={() => postToHost({ type: "SET_UI_MODE", mode: "LIVE_BUTTERFLY" })}
          className="rounded bg-[var(--fs-btn-bg)] px-3 py-1.5 text-[var(--fs-btn-fg)]"
        >
          返回 SI 实时关系图
        </button>
      </div>
    );
  }

  const sm = chain.stackMetrics;
  const pb = chain.portingBoundary;
  const hasSavedCanvasPos = Object.keys(localManualPos).length > 0;

  return (
    <div className="flex h-full w-full flex-col bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      {/* Top Studio Telemetry Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-xs">
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => postToHost({ type: "SET_UI_MODE", mode: "LIVE_BUTTERFLY" })}
            className="flex items-center gap-1 rounded border border-cyan-500/50 bg-cyan-500/15 px-2 py-1 text-[11px] font-semibold text-[var(--fs-accent-text)] hover:bg-cyan-500/25"
          >
            <Zap className="h-3.5 w-3.5" /> SI 实时蝴蝶图
          </button>

          <span className="font-mono font-bold text-sm">{chain.entryName}()</span>

          <span
            className={`rounded-full px-2 py-0.5 text-[10px] font-semibold ${
              sm.runtimeReq === "BARE_METAL_READY"
                ? "bg-emerald-500/20 text-[var(--fs-emerald-fg)]"
                : sm.runtimeReq === "LINUX_KERNEL_CONTEXT"
                ? "bg-amber-500/20 text-[var(--fs-amber-fg)]"
                : "bg-sky-500/20 text-[var(--fs-sky-fg)]"
            }`}
          >
            {sm.runtimeReq === "BARE_METAL_READY"
              ? "🟢 裸机可用 (0 OS)"
              : sm.runtimeReq === "LINUX_KERNEL_CONTEXT"
              ? "🐧 Linux 内核上下文"
              : "🔵 需 RTOS/OSAL"}
          </span>

          <button
            type="button"
            onClick={() => setSuInputOpen((v) => !v)}
            className={`rounded px-2 py-0.5 font-mono text-[10px] font-semibold cursor-pointer ${
              sm.overflowRisk === "CRITICAL"
                ? "bg-red-500/20 text-[var(--fs-danger-fg)]"
                : sm.overflowRisk === "WARNING"
                ? "bg-amber-500/20 text-[var(--fs-amber-fg)]"
                : "bg-emerald-500/15 text-[var(--fs-emerald-fg)]"
            }`}
            title={`${sm.budgetSourceLabel}（点击自定义栈预算或导入 .su/.htm 校准）`}
          >
            WCS {sm.maxStackBytes}B / {sm.budgetStackBytes}B ({sm.budgetUsagePercent}%)
          </button>

          {sm.hasRecursion && (
            <span className="rounded bg-fuchsia-500/20 px-2 py-0.5 text-[10px] font-bold text-[var(--fs-purple-fg)]">
              🔄 递归环告警
            </span>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {(
            [
              ["STORY", "故事导览", BookOpen],
              ["CANVAS", "自由画布", Network],
              ["SWIMLANE", "四层泳道", Layers],
              ["SEQUENCE", "时序生命线", Activity],
            ] as const
          ).map(([id, label, Icon]) => (
            <button
              key={id}
              type="button"
              onClick={() => setTab(id)}
              className={`flex items-center gap-1 rounded border px-2 py-1 text-[11px] ${
                tab === id
                  ? "border-cyan-500 bg-cyan-500/20 text-[var(--fs-accent-text)] font-semibold"
                  : "border-[var(--fs-border)] text-[var(--fs-muted)]"
              }`}
            >
              <Icon className="h-3 w-3" /> {label}
            </button>
          ))}

          {tab === "CANVAS" && hasSavedCanvasPos && (
            <button
              type="button"
              onClick={() => {
                setLocalManualPos({});
                setResetCounter((c) => c + 1);
                postToHost({ type: "RESET_STUDIO_POSITIONS", rootSymbolId: chain.rootSymbolId });
              }}
              className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
              title="清除手动拖拽位置并恢复自动分层排版"
            >
              <RotateCcw className="h-3 w-3" /> 重置坐标
            </button>
          )}

          <button
            type="button"
            onClick={() => setHeatmap((v) => !v)}
            className={`flex items-center gap-1 rounded border px-2 py-1 text-[11px] ${
              heatmap
                ? "border-red-500/60 bg-red-500/20 text-[var(--fs-danger-fg)]"
                : "border-[var(--fs-border)] text-[var(--fs-muted)]"
            }`}
          >
            <Flame className="h-3 w-3" /> 热力图
          </button>

          <button
            type="button"
            onClick={() => setSuInputOpen((v) => !v)}
            className={`rounded border px-2 py-1 text-[11px] hover:border-cyan-400 ${
              suInputOpen
                ? "border-cyan-500 bg-cyan-500/15 text-[var(--fs-accent-text)]"
                : "border-[var(--fs-border)]"
            }`}
          >
            .su / 预算 {sm.suCalibratedCount > 0 ? `(${sm.suCalibratedCount})` : ""}
          </button>

          <button
            type="button"
            onClick={() =>
              postToHost({
                type: "EXPORT_MERMAID",
                title: chain.entryName,
                content:
                  tab === "SEQUENCE"
                    ? buildStudioSequenceMermaid(chain)
                    : buildStudioMermaid(chain),
              })
            }
            className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
            title={tab === "SEQUENCE" ? "导出时序图 Mermaid 文档" : "导出四层架构 Mermaid 文档"}
          >
            <FileCode2 className="h-3 w-3" /> MD
          </button>

          {(tab === "CANVAS" || tab === "SWIMLANE") && (
            <>
              <button
                type="button"
                onClick={() =>
                  postToHost({
                    type: "EXPORT_SVG",
                    fileName: `flowsight-studio-${sanitizeExportFilename(chain.entryName)}.svg`,
                    svgContent: buildStudioSvg(),
                  })
                }
                className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
                title="导出当前画布为独立 SVG 矢量图"
              >
                <Download className="h-3 w-3" /> SVG
              </button>

              <button
                type="button"
                onClick={async () => {
                  try {
                    setExportErr(null);
                    const dataUrl = await renderSvgToPngDataUrl(buildStudioSvg(), 2);
                    postToHost({
                      type: "EXPORT_PNG",
                      fileName: `flowsight-studio-${sanitizeExportFilename(chain.entryName)}.png`,
                      dataUrl,
                    });
                  } catch (err) {
                    setExportErr(`PNG 导出失败 (${String(err)})，请尝试导出 SVG`);
                  }
                }}
                className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
                title={exportErr || "导出当前画布为 2x 高清 PNG 图片"}
              >
                <ImageIcon className="h-3 w-3" /> PNG
              </button>
            </>
          )}

          <button
            type="button"
            onClick={() => {
              userToggledDrawerRef.current = true;
              setPortDrawerOpen((v) => !v);
            }}
            className="rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
          >
            移植清单 ({pb.coreFilesToCopy.length})
          </button>
        </div>
      </div>

      {/* .su Calibration & Custom Stack Budget Bar */}
      {suInputOpen && (
        <div className="space-y-2 border-b border-[var(--fs-border)] bg-[var(--fs-code-bg)] px-3 py-2 text-xs">
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-semibold text-[var(--fs-accent-text)]">栈预算基线 (Bytes):</span>
            <input
              type="number"
              min={0}
              step={256}
              value={budgetInput}
              onChange={(e) => setBudgetInput(e.target.value)}
              placeholder={`默认自动 (${sm.budgetStackBytes}B)`}
              className="w-36 rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] px-2 py-1 font-mono text-[11px]"
            />
            {[1024, 2048, 4096, 8192].map((preset) => (
              <button
                key={preset}
                type="button"
                onClick={() => {
                  setBudgetInput(String(preset));
                  postToHost({ type: "SET_STACK_BUDGET", budgetBytes: preset });
                }}
                className={`rounded border px-1.5 py-0.5 font-mono text-[10px] ${
                  sm.budgetStackBytes === preset && state.studioBudgetOverride === preset
                    ? "border-cyan-500 bg-cyan-500/20 text-[var(--fs-accent-text)]"
                    : "border-[var(--fs-border)] text-[var(--fs-muted)] hover:border-cyan-400"
                }`}
              >
                {preset / 1024}KB
              </button>
            ))}
            <button
              type="button"
              onClick={() => {
                const parsed = parseInt(budgetInput, 10);
                postToHost({
                  type: "SET_STACK_BUDGET",
                  budgetBytes: Number.isFinite(parsed) && parsed > 0 ? parsed : 0,
                });
              }}
              className="rounded bg-[var(--fs-btn-bg)] px-2.5 py-1 text-[11px] font-semibold text-[var(--fs-btn-fg)]"
            >
              应用预算
            </button>
            {state.studioBudgetOverride && (
              <button
                type="button"
                onClick={() => {
                  setBudgetInput("");
                  postToHost({ type: "SET_STACK_BUDGET", budgetBytes: 0 });
                }}
                className="rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] text-[var(--fs-muted)] hover:border-cyan-400"
              >
                恢复自动检测
              </button>
            )}
          </div>

          <div className="flex items-center gap-2">
            <textarea
              value={suText}
              onChange={(e) => setSuText(e.target.value)}
              placeholder="粘贴 GCC -fstack-usage (.su) 或 Keil ARMCC (.htm) 报告内容，例如: core/app.c:120:6:process_pkt 144 static"
              className="h-12 flex-1 rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] p-1.5 font-mono text-[11px]"
            />
            <div className="flex flex-col gap-1">
              <button
                type="button"
                onClick={() => postToHost({ type: "PICK_SU_FILE" })}
                className="flex items-center justify-center gap-1 rounded border border-[var(--fs-border)] px-2.5 py-1 text-[11px] hover:border-cyan-400"
              >
                <FolderOpen className="h-3 w-3" /> 导入文件
              </button>
              <button
                type="button"
                onClick={() => {
                  postToHost({ type: "APPLY_SU_TEXT", suText });
                  setSuInputOpen(false);
                }}
                className="rounded bg-[var(--fs-btn-bg)] px-2.5 py-1 text-[11px] font-semibold text-[var(--fs-btn-fg)]"
              >
                应用校准
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Main Content Split */}
      <div className="flex flex-1 min-h-0 overflow-hidden">
        <div className="relative flex-1 min-w-0 h-full overflow-auto">
          {tab === "STORY" ? (
            <div className="space-y-4 p-4 text-xs">
              <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-3">
                <h3 className="text-sm font-bold text-[var(--fs-accent-text)]">执行脉络与核心步骤</h3>
                <p className="mt-1 text-[var(--fs-muted)]">{chain.summary}</p>
                <div className="mt-3 grid grid-cols-1 md:grid-cols-2 gap-2">
                  {chain.staticFlowOutline.map((st) => {
                    const jump = () => {
                      const n = chain.nodes.find((x) => x.id === st.nodeId);
                      if (n?.absPath) {
                        postToHost({
                          type: "JUMP_TO_SOURCE",
                          absPath: n.absPath,
                          line: n.nameLine || n.lineStart,
                          symbolName: n.name,
                        });
                      }
                    };
                    return (
                      <div
                        key={st.id}
                        role="button"
                        tabIndex={0}
                        onClick={jump}
                        onKeyDown={(e) => handleActivateKey(e, jump)}
                        className="cursor-pointer rounded border border-[var(--fs-border)] p-2 hover:border-cyan-500"
                      >
                        <div className="flex items-center justify-between text-[10px] text-[var(--fs-accent-text)]">
                          <span>{st.stage}</span>
                          <span className="rounded bg-[var(--fs-chip-bg)] px-1">{st.tag}</span>
                        </div>
                        <div className="mt-0.5 font-mono font-semibold">{st.title}</div>
                        <div className="mt-0.5 truncate text-[11px] text-[var(--fs-muted)]">{st.detail}</div>
                      </div>
                    );
                  })}
                </div>
              </div>

              {/* Worst-Case Stack Critical Path Breakdown */}
              {criticalFrames.length > 0 && (
                <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <h3 className="flex items-center gap-1.5 text-sm font-bold text-[var(--fs-danger-fg)]">
                      <Flame className="h-4 w-4" /> 最坏调用栈关键路径逐帧拆解 (WCS {sm.maxStackBytes}B /{" "}
                      {sm.budgetStackBytes}B)
                    </h3>
                    <span className="font-mono text-[10px] text-[var(--fs-muted)]">
                      {sm.budgetSourceLabel} · 深度 {criticalFrames.length} 帧
                      {sm.suCalibratedCount > 0 ? ` · ${sm.suCalibratedCount} 帧 .su 精确校准` : ""}
                    </span>
                  </div>
                  <div className="mt-2.5 space-y-1.5">
                    {criticalFrames.map(({ node, cumBytes }, idx) => {
                      const pct =
                        sm.budgetStackBytes > 0
                          ? Math.min(100, Math.round((cumBytes / sm.budgetStackBytes) * 100))
                          : 0;
                      const barCls =
                        pct >= 90 ? "bg-red-500" : pct >= 70 ? "bg-amber-500" : "bg-emerald-500";
                      const jump = () => {
                        if (node.absPath) {
                          postToHost({
                            type: "JUMP_TO_SOURCE",
                            absPath: node.absPath,
                            line: node.nameLine || node.lineStart,
                            symbolName: node.name,
                          });
                        }
                      };
                      const notableLocals = node.localVars.filter((v) => v.isLarge || v.isVla || v.bytes >= 32);
                      return (
                        <div
                          key={`${node.id}_${idx}`}
                          role="button"
                          tabIndex={0}
                          onClick={jump}
                          onKeyDown={(e) => handleActivateKey(e, jump)}
                          className="cursor-pointer rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] px-2.5 py-2 hover:border-red-500/70"
                        >
                          <div className="flex flex-wrap items-center justify-between gap-2 font-mono text-[11px]">
                            <div className="flex items-center gap-1.5 min-w-0">
                              <span className="text-[10px] text-[var(--fs-muted)]">F{idx + 1}</span>
                              <span className={`rounded px-1 text-[9px] font-semibold ${LAYER_COLORS[node.layer].badge}`}>
                                {node.layer}
                              </span>
                              <span className="font-semibold truncate">{node.qualifiedName || node.name}()</span>
                              <span
                                className="text-[10px] text-[var(--fs-muted)]"
                                title={`${normalizeSlash(node.file)}:${node.lineStart}`}
                              >
                                {formatCompactLocation(node.file, node.lineStart, 32)}
                              </span>
                              {node.stackIsSu ? (
                                <span className="rounded bg-emerald-500/20 px-1 text-[9px] font-semibold text-[var(--fs-emerald-fg)]">
                                  SU
                                </span>
                              ) : (
                                <span className="rounded bg-amber-500/15 px-1 text-[9px] text-[var(--fs-amber-fg)]">
                                  EST
                                </span>
                              )}
                              {node.stackIsDynamic && (
                                <span className="rounded bg-fuchsia-500/20 px-1 text-[9px] font-semibold text-[var(--fs-purple-fg)]">
                                  DYN/VLA
                                </span>
                              )}
                            </div>
                            <div className="flex items-center gap-2 shrink-0 text-[10px]">
                              <span className="text-[var(--fs-muted)]">
                                帧 +{node.stackBytes}B (含开销 {node.frameOverheadBytes}B)
                              </span>
                              <div className="h-1.5 w-16 overflow-hidden rounded-full bg-[var(--fs-chip-bg)]">
                                <div className={`h-full ${barCls}`} style={{ width: `${pct}%` }} />
                              </div>
                              <span className="font-semibold text-[var(--fs-amber-fg)]">
                                累计 {cumBytes}B ({pct}%)
                              </span>
                            </div>
                          </div>

                          {(notableLocals.length > 0 || node.stackWarnings.length > 0) && (
                            <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[10px]">
                              {notableLocals.slice(0, 6).map((lv) => (
                                <span
                                  key={lv.name}
                                  className={`rounded border px-1.5 py-0.5 font-mono ${
                                    lv.isVla || lv.isLarge
                                      ? "border-red-500/40 bg-red-500/10 text-[var(--fs-danger-fg)]"
                                      : "border-[var(--fs-border)] bg-[var(--fs-panel)] text-[var(--fs-muted)]"
                                  }`}
                                >
                                  {lv.name}: {lv.typeStr} ({lv.isVla ? "VLA!" : `${lv.bytes}B`})
                                </span>
                              ))}
                              {node.stackWarnings.map((w, wi) => (
                                <span
                                  key={wi}
                                  className="inline-flex items-center gap-1 rounded bg-amber-500/15 px-1.5 py-0.5 text-[var(--fs-amber-fg)]"
                                >
                                  <AlertTriangle className="h-3 w-3" /> {w}
                                </span>
                              ))}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}

              {chain.stateMachines.length > 0 && (
                <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-3">
                  <h3 className="text-sm font-bold text-[var(--fs-purple-fg)]">状态机演进 (switch-case)</h3>
                  {chain.stateMachines.map((fsm) => {
                    const ownerNode = chain.nodes.find((n) => n.id === fsm.ownerFnId);
                    const jumpOwner = () => {
                      if (ownerNode?.absPath) {
                        postToHost({
                          type: "JUMP_TO_SOURCE",
                          absPath: ownerNode.absPath,
                          line: ownerNode.nameLine || ownerNode.lineStart,
                          symbolName: ownerNode.name,
                        });
                      }
                    };
                    return (
                      <div key={fsm.ownerFnId} className="mt-2 rounded border border-[var(--fs-border)] p-2">
                        <div
                          role="button"
                          tabIndex={0}
                          onClick={jumpOwner}
                          onKeyDown={(e) => handleActivateKey(e, jumpOwner)}
                          className="cursor-pointer font-mono font-semibold hover:text-[var(--fs-accent-text)]"
                        >
                          {fsm.ownerFnName}() · switch({fsm.switchExpr})
                        </div>
                        <div className="mt-2 flex flex-wrap gap-1.5">
                          {fsm.steps.map((s, si) => (
                            <button
                              key={`${s.stateName}_${s.line}_${si}`}
                              type="button"
                              onClick={() =>
                                ownerNode?.absPath &&
                                postToHost({
                                  type: "JUMP_TO_SOURCE",
                                  absPath: ownerNode.absPath,
                                  line: s.line || ownerNode.nameLine || ownerNode.lineStart,
                                  symbolName: s.line ? s.stateName : ownerNode.name,
                                })
                              }
                              className="rounded border border-purple-500/40 bg-purple-500/15 px-2 py-0.5 font-mono text-[10px] text-[var(--fs-purple-fg)] hover:bg-purple-500/25"
                            >
                              {s.stateName} ({s.triggeredNodeIds.length} calls)
                            </button>
                          ))}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}

              {chain.dataRelays.length > 0 && (
                <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-3">
                  <h3 className="text-sm font-bold text-[var(--fs-amber-fg)]">跨上下文共享全局状态接力</h3>
                  <div className="mt-2 space-y-1.5">
                    {chain.dataRelays.map((g) => {
                      const inspect = () => postToHost({ type: "INSPECT_GLOBAL", name: g.name });
                      return (
                        <div
                          key={g.name}
                          role="button"
                          tabIndex={0}
                          onClick={inspect}
                          onKeyDown={(e) => handleActivateKey(e, inspect)}
                          className="flex cursor-pointer items-center justify-between rounded border border-[var(--fs-border)] p-2 font-mono text-[11px] hover:border-amber-500"
                          title="点击查看全局变量读写与竞态详情"
                        >
                          <span>
                            {g.typeStr} <b>{g.name}</b> ({g.bytes}B)
                            {g.isCrossContext && (
                              <span className="ml-2 rounded bg-amber-500/20 px-1 text-[9px] text-[var(--fs-amber-fg)]">
                                跨中断/主循环接力
                              </span>
                            )}
                          </span>
                          <span className="text-[10px] text-[var(--fs-muted)]">
                            W:[{g.writers.join(",")}] → R:[{g.readers.join(",")}]
                          </span>
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>
          ) : tab === "SEQUENCE" ? (
            <div className="flex flex-col gap-2 p-4 text-xs">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <h3 className="font-bold text-[var(--fs-accent-text)]">
                    四层泳道时序生命线与真实累计栈深 ({filteredSequenceSteps.length}/{sequenceSteps.length})
                  </h3>
                  <span className="font-mono text-[10px] text-[var(--fs-muted)]">
                    预算: {sm.budgetStackBytes}B ({sm.budgetSourceLabel})
                  </span>
                </div>
                <div className="flex flex-wrap items-center gap-1.5">
                  {(
                    [
                      ["ALL", "全部"],
                      ["CRITICAL", "仅关键路径"],
                      ["CROSS_OR_CB", "仅跨层/回调"],
                    ] as const
                  ).map(([modeId, modeLabel]) => (
                    <button
                      key={modeId}
                      type="button"
                      onClick={() => setSeqFilterMode(modeId)}
                      className={`rounded border px-1.5 py-0.5 text-[10px] ${
                        seqFilterMode === modeId
                          ? "border-cyan-500 bg-cyan-500/20 font-semibold text-[var(--fs-accent-text)]"
                          : "border-[var(--fs-border)] text-[var(--fs-muted)] hover:border-cyan-400"
                      }`}
                    >
                      {modeLabel}
                    </button>
                  ))}
                  <input
                    type="text"
                    value={seqQuery}
                    onChange={(e) => setSeqQuery(e.target.value)}
                    placeholder="过滤函数 / 层级 / 边标签..."
                    className="w-40 rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] px-2 py-1 text-[11px]"
                  />
                  <button
                    type="button"
                    onClick={() =>
                      postToHost({
                        type: "EXPORT_MERMAID",
                        title: `${chain.entryName}-sequence`,
                        content: buildStudioSequenceMermaid(chain),
                      })
                    }
                    className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
                  >
                    <FileCode2 className="h-3 w-3" /> 导出 Mermaid 时序图
                  </button>
                </div>
              </div>

              {/* Sticky 4-Column Lifeline Headers */}
              <div className="sticky top-0 z-10 grid grid-cols-4 gap-2 rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-center font-mono text-[11px] font-bold">
                {LANE_ORDER.map((ly) => (
                  <div key={ly} className={`rounded border px-2 py-1 ${LAYER_COLORS[ly].border} ${LAYER_COLORS[ly].badge}`}>
                    {ly}
                  </div>
                ))}
              </div>

              <div className="relative space-y-1.5">
                {filteredSequenceSteps.map((st, idx) => {
                  const pct =
                    sm.budgetStackBytes > 0
                      ? Math.min(100, Math.round((st.cumStackBytes / sm.budgetStackBytes) * 100))
                      : 0;
                  const barCls =
                    pct >= 90 ? "bg-red-500" : pct >= 70 ? "bg-amber-500" : "bg-emerald-500";
                  const srcCol = Math.max(0, LANE_ORDER.indexOf(st.source.layer));
                  const dstCol = Math.max(0, LANE_ORDER.indexOf(st.target.layer));
                  const leftCol = Math.min(srcCol, dstCol);
                  const rightCol = Math.max(srcCol, dstCol);
                  const leftPct = leftCol * 25 + 12.5;
                  const widthPct = Math.max(6, (rightCol - leftCol) * 25);
                  const isRight = dstCol >= srcCol;
                  const isSelfLayer = srcCol === dstCol;
                  const isAsyncOrIndirect = st.edge.kind !== "DIRECT";
                  const lineColor =
                    heatmap && st.isCritical
                      ? "#ef4444"
                      : st.edge.relationType === "INVOKE_CB" || st.edge.kind === "ASYNC_CALLBACK"
                      ? "#f59e0b"
                      : st.edge.kind === "VIRTUAL_DISPATCH" || st.edge.kind === "OPS_TABLE"
                      ? "#a855f7"
                      : "#38bdf8";

                  const jumpStep = () => {
                    if (st.source.absPath && st.edge.callSiteLine) {
                      postToHost({
                        type: "JUMP_TO_SOURCE",
                        absPath: st.source.absPath,
                        line: st.edge.callSiteLine,
                        symbolName: st.target.name,
                      });
                    } else if (st.target.absPath) {
                      postToHost({
                        type: "JUMP_TO_SOURCE",
                        absPath: st.target.absPath,
                        line: st.target.nameLine || st.target.lineStart,
                        symbolName: st.target.name,
                      });
                    } else if (st.source.absPath) {
                      postToHost({
                        type: "JUMP_TO_SOURCE",
                        absPath: st.source.absPath,
                        line: st.source.nameLine || st.source.lineStart,
                        symbolName: st.source.name,
                      });
                    }
                  };

                  return (
                    <div
                      key={st.key}
                      role="button"
                      tabIndex={0}
                      onClick={jumpStep}
                      onKeyDown={(e) => handleActivateKey(e, jumpStep)}
                      className={`cursor-pointer rounded border px-3 py-2 font-mono text-[11px] hover:border-cyan-500 ${
                        heatmap && st.isCritical
                          ? "border-red-500/50 bg-red-500/5"
                          : "border-[var(--fs-border)] bg-[var(--fs-panel)]"
                      }`}
                    >
                      {/* Top lifeline lane visual track */}
                      <div className="relative mb-1.5 h-5">
                        {/* Vertical dashed lifelines */}
                        {LANE_ORDER.map((ly, ci) => (
                          <div
                            key={ly}
                            style={{ left: `${ci * 25 + 12.5}%` }}
                            className="pointer-events-none absolute top-0 bottom-0 border-l border-dashed border-[var(--fs-border)]"
                          />
                        ))}
                        {isSelfLayer ? (
                          <div
                            style={{
                              left: `${leftPct}%`,
                              borderColor: lineColor,
                              color: lineColor,
                            }}
                            className="absolute top-0.5 -translate-x-1/2 flex items-center gap-1 rounded-full border px-2 py-0 text-[9px] bg-[var(--fs-bg)] whitespace-nowrap"
                          >
                            <span>↻ 同层调用 (d={st.depth})</span>
                          </div>
                        ) : (
                          <div
                            style={{ left: `${leftPct}%`, width: `${widthPct}%` }}
                            className="absolute top-2 flex items-center"
                          >
                            {!isRight && (
                              <span style={{ color: lineColor }} className="-ml-1 text-[10px] leading-none">
                                ◀
                              </span>
                            )}
                            <div
                              style={{
                                borderTopColor: lineColor,
                                borderTopStyle: isAsyncOrIndirect ? "dashed" : "solid",
                              }}
                              className="flex-1 border-t-2"
                            />
                            {isRight && (
                              <span style={{ color: lineColor }} className="-mr-1 text-[10px] leading-none">
                                ▶
                              </span>
                            )}
                          </div>
                        )}
                      </div>

                      {/* Step text + stack telemetry */}
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex items-center gap-1.5 min-w-0">
                          <span className="text-[var(--fs-muted)]">#{idx + 1}</span>
                          <span className={`rounded px-1 text-[9px] ${LAYER_COLORS[st.source.layer].badge}`}>
                            {st.source.layer}
                          </span>
                          <span className="text-[var(--fs-sky-fg)]">{st.source.name}()</span>
                          <span
                            className={
                              st.edge.relationType === "INVOKE_CB"
                                ? "text-[var(--fs-amber-fg)]"
                                : "text-[var(--fs-muted)]"
                            }
                          >
                            {st.edge.relationType === "INVOKE_CB" ? "══[回调]══▶" : "──▶"}
                          </span>
                          <span className={`rounded px-1 text-[9px] ${LAYER_COLORS[st.target.layer].badge}`}>
                            {st.target.layer}
                          </span>
                          <span className="text-[var(--fs-emerald-fg)]">{st.target.name}()</span>
                          {st.edge.callSiteLine && (
                            <span className="text-[10px] text-[var(--fs-muted)]">:{st.edge.callSiteLine}</span>
                          )}
                          {st.edge.label && (
                            <span className="truncate text-[10px] text-[var(--fs-muted)]">
                              ({st.edge.label})
                            </span>
                          )}
                        </div>
                        <div className="flex shrink-0 items-center gap-2">
                          <div className="h-1.5 w-16 overflow-hidden rounded-full bg-[var(--fs-chip-bg)]">
                            <div className={`h-full ${barCls}`} style={{ width: `${pct}%` }} />
                          </div>
                          <span className="text-[10px] text-[var(--fs-amber-fg)]">
                            累计 ~{st.cumStackBytes}B ({pct}%)
                          </span>
                        </div>
                      </div>
                    </div>
                  );
                })}
              </div>

              {filteredSequenceSteps.length === 0 && (
                <div className="rounded border border-[var(--fs-border)] p-4 text-center text-[var(--fs-muted)]">
                  没有匹配当前过滤条件的调用步骤。
                </div>
              )}

              {sequenceTruncated && (
                <div className="rounded border border-amber-500/40 bg-amber-500/10 px-3 py-1.5 text-center text-[10px] text-[var(--fs-amber-fg)]">
                  时序列表已达 200 步展示上限，请切换「四层泳道」或聚焦子函数继续下钻。
                </div>
              )}
            </div>
          ) : (
            <div ref={studioGraphRef} className="relative h-full w-full">
              <ReactFlowProvider>
                <ReactFlow
                  nodes={flowNodes}
                  edges={flowEdges}
                  onNodesChange={onNodesChange}
                  nodeTypes={nodeTypes}
                  edgeTypes={edgeTypes}
                  fitView
                  minZoom={0.2}
                  maxZoom={2}
                  onNodeClick={(_, node) => {
                    if (node.type === "swimlaneBand") return;
                    const sym = (node.data as ButterflyNodeData).symbol;
                    if (sym?.absPath) {
                      postToHost({
                        type: "JUMP_TO_SOURCE",
                        absPath: sym.absPath,
                        line: sym.nameLine || sym.lineStart,
                        symbolName: sym.name,
                      });
                    }
                  }}
                  onNodeDoubleClick={(_, node) => {
                    if (node.type === "swimlaneBand") return;
                    const sym = (node.data as ButterflyNodeData).symbol;
                    if (sym && !sym.isExternal && sym.id !== chain.rootSymbolId) {
                      postToHost({ type: "OPEN_IN_STUDIO", symbolId: sym.id });
                    }
                  }}
                  onNodeDragStop={(_, node) => {
                    if (node.type === "swimlaneBand") return;
                    if (tab === "CANVAS") {
                      const next = {
                        ...localManualPos,
                        [node.id]: {
                          x: Math.round(node.position.x),
                          y: Math.round(node.position.y),
                        },
                      };
                      setLocalManualPos(next);
                      postToHost({
                        type: "SAVE_STUDIO_POSITIONS",
                        rootSymbolId: chain.rootSymbolId,
                        positions: next,
                      });
                      return;
                    }
                    if (tab !== "SWIMLANE") return;
                    const sym = (node.data as ButterflyNodeData).symbol;
                    if (!sym || sym.isExternal) {
                      setFlowNodes(layoutNodes);
                      return;
                    }
                    const cardH = expandedSnippets[sym.id] ? 210 : 88;
                    const centerY = node.position.y + cardH / 2;
                    let targetLayer: ArchLayer = sym.layer;
                    for (const lr of laneRanges) {
                      if (centerY >= lr.top && centerY <= lr.bottom + 16) {
                        targetLayer = lr.layer;
                        break;
                      }
                    }
                    if (targetLayer !== sym.layer) {
                      postToHost({ type: "SET_LAYER_OVERRIDE", nodeId: sym.id, layer: targetLayer });
                    } else {
                      // Snap card cleanly back into its lane slot if dropped inside the same lane
                      setFlowNodes(layoutNodes);
                    }
                  }}
                >
                  <StudioAutoFit
                    fitKey={`${chain.rootSymbolId}:${tab}:${resetCounter}:${
                      Object.values(expandedSnippets).filter(Boolean).length
                    }`}
                    containerRef={studioGraphRef}
                  />
                  <Background gap={22} size={1} color="var(--fs-grid-dot)" />
                  <Controls showInteractive={false} />
                </ReactFlow>
              </ReactFlowProvider>
            </div>
          )}
        </div>

        {/* Right Porting Boundary & Export Drawer */}
        {portDrawerOpen && (
          <div className="flex w-64 lg:w-80 shrink-0 flex-col border-l border-[var(--fs-border)] bg-[var(--fs-panel)] text-xs">
            <div className="flex items-center justify-between border-b border-[var(--fs-border)] px-3 py-2">
              <span className="font-bold">移植依赖边界清单</span>
              <button
                type="button"
                onClick={() => postToHost({ type: "RESET_LAYER_OVERRIDES" })}
                className="flex items-center gap-1 text-[10px] text-[var(--fs-muted)] hover:text-[var(--fs-accent-text)]"
                title="重置手动拖拽分层覆盖"
              >
                <RotateCcw className="h-3 w-3" /> 重置分层
              </button>
            </div>

            <div className="flex-1 overflow-y-auto p-3 space-y-3">
              <div className="grid grid-cols-2 gap-1.5">
                <button
                  type="button"
                  onClick={() => postToHost({ type: "OPEN_ADAPTER_IN_EDITOR" })}
                  className="flex items-center justify-center gap-1 rounded bg-[var(--fs-btn-bg)] px-2 py-1.5 text-[11px] font-semibold text-[var(--fs-btn-fg)]"
                >
                  <Wrench className="h-3 w-3" /> 适配层 .c
                </button>
                <button
                  type="button"
                  onClick={() => postToHost({ type: "EXPORT_PORTING_BUNDLE" })}
                  className="flex items-center justify-center gap-1 rounded border border-emerald-500/50 bg-emerald-500/15 px-2 py-1.5 text-[11px] font-semibold text-[var(--fs-emerald-fg)]"
                >
                  <FolderOutput className="h-3 w-3" /> 导出移植包
                </button>
                <button
                  type="button"
                  onClick={() => postToHost({ type: "PREVIEW_PORTING_CHECKLIST" })}
                  className="flex items-center justify-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-500"
                >
                  <FileText className="h-3 w-3" /> 预览清单
                </button>
                <button
                  type="button"
                  onClick={() => postToHost({ type: "COPY_AI_PROMPT" })}
                  className="flex items-center justify-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-500"
                >
                  <ClipboardCopy className="h-3 w-3" /> AI Prompt
                </button>
              </div>

              <div>
                <div className="mb-1 flex items-center justify-between font-semibold text-[var(--fs-accent-text)]">
                  <span>📁 必拷源码与头文件闭包 ({pb.coreFilesToCopy.length})</span>
                  <span className="text-[9px] font-normal text-[var(--fs-muted)]">可整文件归层</span>
                </div>
                <div className="space-y-1 max-h-48 overflow-y-auto">
                  {pb.coreFilesToCopy.map((f) => {
                    const normCoreFile = normalizeSlash(f.file);
                    const fileNodeIds = nodeIdsByFile.get(normCoreFile) ?? [];
                    const jump = () =>
                      postToHost({ type: "JUMP_TO_SOURCE", absPath: f.absPath, line: 1 });
                    return (
                      <div
                        key={f.file}
                        role="button"
                        tabIndex={0}
                        onClick={jump}
                        onKeyDown={(e) => handleActivateKey(e, jump)}
                        className="cursor-pointer rounded border border-[var(--fs-border)] px-2 py-1 font-mono text-[10px] hover:border-cyan-500"
                      >
                        <div className="flex items-center justify-between gap-1">
                          <span className="truncate" title={normCoreFile}>
                            {formatCompactLocation(normCoreFile, undefined, 30)}
                          </span>
                          <span className="shrink-0 text-[9px] text-[var(--fs-muted)]">{f.role}</span>
                        </div>
                        {fileNodeIds.length > 0 && (
                          <div className="mt-1 flex items-center justify-between gap-1">
                            <span className="text-[9px] text-[var(--fs-muted)]">
                              {fileNodeIds.length} 函数 →
                            </span>
                            <div className="flex gap-1">
                              {(["APP", "CORE", "CALLBACK", "HAL"] as ArchLayer[]).map((ly) => (
                                <button
                                  key={ly}
                                  type="button"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    postToHost({
                                      type: "SET_BATCH_LAYER_OVERRIDE",
                                      nodeIds: fileNodeIds,
                                      layer: ly,
                                    });
                                  }}
                                  className="rounded border border-[var(--fs-border)] px-1 py-0 text-[8px] text-[var(--fs-muted)] hover:border-cyan-400 hover:text-[var(--fs-fg)]"
                                  title={`将该文件下 ${fileNodeIds.length} 个函数批量归入 ${ly} 层`}
                                >
                                  {ly === "CALLBACK" ? "CB" : ly}
                                </button>
                              ))}
                            </div>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              </div>

              <div>
                <div className="mb-1 font-semibold text-[var(--fs-rose-fg)]">
                  🔌 需适配底层接口 ({pb.halInterfacesToReplace.length})
                </div>
                <div className="space-y-1 max-h-40 overflow-y-auto">
                  {pb.halInterfacesToReplace.map((h) => {
                    const jump = () => {
                      if (h.node.absPath) {
                        postToHost({
                          type: "JUMP_TO_SOURCE",
                          absPath: h.node.absPath,
                          line: h.node.nameLine || h.node.lineStart,
                          symbolName: h.node.name,
                        });
                      }
                    };
                    return (
                      <div
                        key={h.node.id}
                        role="button"
                        tabIndex={0}
                        onClick={jump}
                        onKeyDown={(e) => handleActivateKey(e, jump)}
                        className="cursor-pointer rounded border border-[var(--fs-border)] px-2 py-1 font-mono text-[10px] hover:border-rose-500"
                      >
                        <div className="text-[var(--fs-rose-fg)]">{h.node.name}()</div>
                        <div className="truncate text-[9px] text-[var(--fs-muted)]">
                          调用方: {h.calledBy.join(", ") || "顶层"}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>

              <div>
                <div className="mb-1 flex items-center gap-1 font-semibold text-[var(--fs-amber-fg)]">
                  <FileCode2 className="h-3 w-3" /> 关联全局 RAM ({pb.totalStaticRamBytes} B)
                </div>
                <div className="space-y-1 max-h-32 overflow-y-auto">
                  {pb.globalsUsed.map((g) => {
                    const inspect = () => postToHost({ type: "INSPECT_GLOBAL", name: g.name });
                    return (
                      <div
                        key={g.name}
                        role="button"
                        tabIndex={0}
                        onClick={inspect}
                        onKeyDown={(e) => handleActivateKey(e, inspect)}
                        className="flex cursor-pointer justify-between rounded border border-[var(--fs-border)] px-2 py-0.5 font-mono text-[10px] hover:border-amber-500"
                      >
                        <span className="truncate">{g.name}</span>
                        <span>{g.bytes}B</span>
                      </div>
                    );
                  })}
                </div>
              </div>

              {pb.heapCallNodeIds.length > 0 && (
                <div>
                  <div className="mb-1 font-semibold text-[var(--fs-danger-fg)]">
                    ⚠️ 动态堆分配节点 ({pb.heapCallNodeIds.length})
                  </div>
                  <div className="flex flex-wrap gap-1">
                    {pb.heapCallNodeIds.map((nid) => {
                      const n = chain.nodes.find((x) => x.id === nid);
                      return (
                        <button
                          key={nid}
                          type="button"
                          onClick={() =>
                            n?.absPath &&
                            postToHost({
                              type: "JUMP_TO_SOURCE",
                              absPath: n.absPath,
                              line: n.nameLine || n.lineStart,
                              symbolName: n.name,
                            })
                          }
                          className="rounded border border-red-500/40 bg-red-500/10 px-1.5 py-0.5 font-mono text-[9px] text-[var(--fs-danger-fg)]"
                        >
                          {n?.name ?? nid}()
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}

              {pb.configMacros.length > 0 && (
                <div>
                  <div className="mb-1 font-semibold text-[var(--fs-sky-fg)]">
                    ⚙️ 关键配置宏 ({pb.configMacros.length})
                  </div>
                  <div className="space-y-1 max-h-28 overflow-y-auto">
                    {pb.configMacros.map((m, mi) => {
                      const matchedCore = pb.coreFilesToCopy.find((f) =>
                        pathsMatch(f.file, m.file)
                      );
                      const jumpMacro = () => {
                        if (matchedCore?.absPath) {
                          postToHost({ type: "JUMP_TO_SOURCE", absPath: matchedCore.absPath, line: 1 });
                        }
                      };
                      return (
                        <div
                          key={`${m.name}_${mi}`}
                          role={matchedCore ? "button" : undefined}
                          tabIndex={matchedCore ? 0 : undefined}
                          onClick={matchedCore ? jumpMacro : undefined}
                          onKeyDown={matchedCore ? (e) => handleActivateKey(e, jumpMacro) : undefined}
                          className={`flex items-center justify-between rounded border border-[var(--fs-border)] px-2 py-0.5 font-mono text-[9px] ${
                            matchedCore ? "cursor-pointer hover:border-cyan-500" : ""
                          }`}
                          title={`${normalizeSlash(m.file)}: ${m.purpose}`}
                        >
                          <span className="truncate">{m.name}</span>
                          <span className="ml-1 shrink-0 text-[var(--fs-muted)]">{m.defaultVal}</span>
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
