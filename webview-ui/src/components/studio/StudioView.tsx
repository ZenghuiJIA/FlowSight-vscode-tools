import React, { useEffect, useMemo, useState } from "react";
import dagre from "@dagrejs/dagre";
import {
  Background,
  Controls,
  Edge,
  Node,
  ReactFlow,
  ReactFlowProvider,
  useNodesState,
} from "@xyflow/react";
import {
  Activity,
  BookOpen,
  ClipboardCopy,
  Download,
  FileCode2,
  Flame,
  FolderOutput,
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
import { buildStandaloneSvg, buildStudioMermaid } from "../../utils/exportGraph";

type StudioTab = "STORY" | "CANVAS" | "SWIMLANE" | "SEQUENCE";

const LANE_TOP_PAD = 24;
const LANE_HEADER_H = 38;
const LANE_ROW_GAP = 16;
const MAX_COLS_PER_LANE = 5;
const LANE_ORDER: ArchLayer[] = ["APP", "CORE", "CALLBACK", "HAL"];

const SwimlaneBandNode: React.FC<{ data: { label: string; width: number; height: number } }> = ({
  data,
}) => (
  <div
    style={{ width: data.width, height: data.height }}
    className="pointer-events-none flex items-start rounded-xl border border-[var(--fs-border)] bg-[var(--fs-swimlane-bg)] px-3 py-2"
  >
    <span className="rounded bg-[var(--fs-chip-bg)] px-2 py-0.5 text-[11px] font-semibold text-[var(--fs-accent-text)]">
      {data.label}
    </span>
  </div>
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

export const StudioView: React.FC<{ state: HostStatePayload }> = ({ state }) => {
  const [tab, setTab] = useState<StudioTab>("SWIMLANE");
  const [heatmap, setHeatmap] = useState(true);
  const [expandedSnippets, setExpandedSnippets] = useState<Record<string, boolean>>({});
  const [suInputOpen, setSuInputOpen] = useState(false);
  const [suText, setSuText] = useState(state.studioSuText ?? "");
  const [portDrawerOpen, setPortDrawerOpen] = useState(
    () => typeof window === "undefined" || window.innerWidth >= 960
  );

  useEffect(() => {
    if (typeof state.studioSuText === "string") {
      setSuText(state.studioSuText);
    }
  }, [state.studioSuText]);

  const chain = state.studio;

  const { layoutNodes, flowEdges, laneRanges } = useMemo(() => {
    if (!chain) {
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

    const g = new dagre.graphlib.Graph();
    g.setGraph({
      rankdir: tab === "SWIMLANE" ? "LR" : "TB",
      nodesep: 34,
      ranksep: 90,
      marginx: 24,
      marginy: 24,
    });
    g.setDefaultEdgeLabel(() => ({}));

    // Compute BFS topological depth from rootSymbolId for cleaner swimlane ordering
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

    for (const n of orderedNodes) {
      g.setNode(n.id, { width: 255, height: expandedSnippets[n.id] ? 210 : 88 });
    }
    for (const e of chain.edges) {
      g.setEdge(e.source, e.target);
    }
    dagre.layout(g);

    // Compute dynamic wrapped swimlane coordinates & band heights (handles 15+ nodes & expanded snippets)
    const nodesByLayer: Record<ArchLayer, typeof orderedNodes> = {
      APP: [],
      CORE: [],
      CALLBACK: [],
      HAL: [],
    };
    for (const n of orderedNodes) {
      nodesByLayer[n.layer].push(n);
    }

    const swimPos = new Map<string, { x: number; y: number }>();
    const computedLaneRanges: Array<{ layer: ArchLayer; top: number; bottom: number; height: number }> =
      [];
    let cursorY = LANE_TOP_PAD;
    let maxUsedCols = 2;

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

    const nodes: Node[] = orderedNodes.map((n) => {
      const pos = g.node(n.id) ?? { x: 0, y: 0 };
      let x = pos.x - 125;
      let y = pos.y - 40;
      if (tab === "SWIMLANE") {
        const sp = swimPos.get(n.id);
        if (sp) {
          x = sp.x;
          y = sp.y;
        }
      }
      return {
        id: n.id,
        type: "butterflyNode",
        position: { x, y },
        data: {
          symbol: n,
          role: "STUDIO",
          showStack: true,
          isCriticalPath: heatmap && criticalNodes.has(n.id),
          isRecursion: recursionNodes.has(n.id),
          snippetExpanded: Boolean(expandedSnippets[n.id]),
          onToggleSnippet: (id) =>
            setExpandedSnippets((prev) => ({ ...prev, [id]: !prev[id] })),
          onChangeLayer: (id, layer) =>
            postToHost({ type: "SET_LAYER_OVERRIDE", nodeId: id, layer }),
        } as ButterflyNodeData,
      };
    });

    if (tab === "SWIMLANE") {
      const bandWidth = Math.max(820, maxUsedCols * 285 + 80);
      const bandNodes: Node[] = computedLaneRanges.map((lr) => ({
        id: `lane_band_${lr.layer}`,
        type: "swimlaneBand",
        position: { x: 16, y: lr.top },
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
  }, [chain, tab, heatmap, expandedSnippets]);

  // Controlled ReactFlow node state with `onNodesChange` so drag-and-drop works properly!
  const [flowNodes, setFlowNodes, onNodesChange] = useNodesState<Node>(layoutNodes);
  useEffect(() => {
    setFlowNodes(layoutNodes);
  }, [layoutNodes, setFlowNodes]);

  const { sequenceSteps, sequenceTruncated } = useMemo(() => {
    if (!chain) return { sequenceSteps: [] as SequenceStepItem[], sequenceTruncated: false };
    const nodeMap = new Map(chain.nodes.map((n) => [n.id, n]));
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
        });
        if (!activeStack.has(tgtNode.id)) {
          activeStack.add(tgtNode.id);
          dfs(tgtNode.id, depth + 1, cum);
          activeStack.delete(tgtNode.id);
        }
      }
    };

    activeStack.add(chain.rootSymbolId);
    dfs(chain.rootSymbolId, 0, rootStack);
    return { sequenceSteps: steps, sequenceTruncated: truncated };
  }, [chain]);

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
  const layerNames = LAYER_LABELS[chain.domainProfile];

  return (
    <div className="flex h-full w-full flex-col bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      {/* Top Studio Telemetry Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-xs">
        <div className="flex items-center gap-2">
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

          <span
            className={`rounded px-2 py-0.5 font-mono text-[10px] font-semibold ${
              sm.overflowRisk === "CRITICAL"
                ? "bg-red-500/20 text-[var(--fs-danger-fg)]"
                : sm.overflowRisk === "WARNING"
                ? "bg-amber-500/20 text-[var(--fs-amber-fg)]"
                : "bg-emerald-500/15 text-[var(--fs-emerald-fg)]"
            }`}
            title={sm.budgetSourceLabel}
          >
            WCS {sm.maxStackBytes}B / {sm.budgetStackBytes}B ({sm.budgetUsagePercent}%)
          </span>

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
            className="rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
          >
            .su 校准 {sm.suCalibratedCount > 0 ? `(${sm.suCalibratedCount})` : ""}
          </button>

          <button
            type="button"
            onClick={() =>
              postToHost({
                type: "EXPORT_MERMAID",
                title: chain.entryName,
                content: buildStudioMermaid(chain),
              })
            }
            className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
            title="导出四层架构 Mermaid 文档"
          >
            <FileCode2 className="h-3 w-3" /> MD
          </button>

          <button
            type="button"
            onClick={() => {
              const svgNodes = flowNodes
                .filter((n) => n.type === "butterflyNode")
                .map((n) => {
                  const sym = (n.data as ButterflyNodeData).symbol;
                  return {
                    id: n.id,
                    x: n.position.x,
                    y: n.position.y,
                    width: 245,
                    height: 64,
                    title: `${sym.name}()`,
                    subtitle: `[${sym.layer}] ${sym.file}:${sym.lineStart} (~${sym.stackBytes}B)`,
                    isCenter: sym.id === chain.rootSymbolId,
                    accentColor:
                      sym.layer === "APP"
                        ? "#38bdf8"
                        : sym.layer === "HAL"
                        ? "#fb7185"
                        : sym.layer === "CALLBACK"
                        ? "#fbbf24"
                        : "#34d399",
                  };
                });
              const svgEdges = flowEdges.map((e) => ({
                sourceId: e.source,
                targetId: e.target,
                color: e.data?.isCriticalPath ? "#ef4444" : "#64748b",
                dashed: (e.data?.kind ?? "DIRECT") !== "DIRECT",
                label: e.data?.label,
              }));
              postToHost({
                type: "EXPORT_SVG",
                fileName: `flowsight-studio-${chain.entryName}.svg`,
                svgContent: buildStandaloneSvg(
                  svgNodes,
                  svgEdges,
                  `FlowSight Studio — ${chain.entryName}()`,
                  { direction: tab === "CANVAS" ? "TB" : "LR" }
                ),
              });
            }}
            className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
            title="导出当前画布为独立 SVG 矢量图"
          >
            <Download className="h-3 w-3" /> SVG
          </button>

          <button
            type="button"
            onClick={() => setPortDrawerOpen((v) => !v)}
            className="rounded border border-[var(--fs-border)] px-2 py-1 text-[11px] hover:border-cyan-400"
          >
            移植清单 ({pb.coreFilesToCopy.length})
          </button>
        </div>
      </div>

      {/* Optional .su Calibration Bar */}
      {suInputOpen && (
        <div className="flex items-center gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-code-bg)] px-3 py-2 text-xs">
          <textarea
            value={suText}
            onChange={(e) => setSuText(e.target.value)}
            placeholder="粘贴 GCC -fstack-usage (.su) 输出行，例如: core/app.c:120:6:process_pkt 144 static"
            className="h-12 flex-1 rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] p-1.5 font-mono text-[11px]"
          />
          <button
            type="button"
            onClick={() => {
              postToHost({ type: "APPLY_SU_TEXT", suText });
              setSuInputOpen(false);
            }}
            className="rounded bg-[var(--fs-btn-bg)] px-3 py-1.5 text-[var(--fs-btn-fg)] font-semibold"
          >
            应用校准
          </button>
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
                  {chain.staticFlowOutline.map((st) => (
                    <div
                      key={st.id}
                      role="button"
                      tabIndex={0}
                      onClick={() => {
                        const n = chain.nodes.find((x) => x.id === st.nodeId);
                        if (n?.absPath) {
                          postToHost({ type: "JUMP_TO_SOURCE", absPath: n.absPath, line: n.lineStart });
                        }
                      }}
                      className="cursor-pointer rounded border border-[var(--fs-border)] p-2 hover:border-cyan-500"
                    >
                      <div className="flex items-center justify-between text-[10px] text-[var(--fs-accent-text)]">
                        <span>{st.stage}</span>
                        <span className="rounded bg-[var(--fs-chip-bg)] px-1">{st.tag}</span>
                      </div>
                      <div className="mt-0.5 font-mono font-semibold">{st.title}</div>
                      <div className="mt-0.5 truncate text-[11px] text-[var(--fs-muted)]">{st.detail}</div>
                    </div>
                  ))}
                </div>
              </div>

              {chain.stateMachines.length > 0 && (
                <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-3">
                  <h3 className="text-sm font-bold text-[var(--fs-purple-fg)]">状态机演进 (switch-case)</h3>
                  {chain.stateMachines.map((fsm) => {
                    const ownerNode = chain.nodes.find((n) => n.id === fsm.ownerFnId);
                    return (
                      <div key={fsm.ownerFnId} className="mt-2 rounded border border-[var(--fs-border)] p-2">
                        <div
                          role="button"
                          tabIndex={0}
                          onClick={() =>
                            ownerNode?.absPath &&
                            postToHost({
                              type: "JUMP_TO_SOURCE",
                              absPath: ownerNode.absPath,
                              line: ownerNode.lineStart,
                            })
                          }
                          className="cursor-pointer font-mono font-semibold hover:text-[var(--fs-accent-text)]"
                        >
                          {fsm.ownerFnName}() · switch({fsm.switchExpr})
                        </div>
                        <div className="mt-2 flex flex-wrap gap-1.5">
                          {fsm.steps.map((s) => (
                            <button
                              key={s.stateName}
                              type="button"
                              onClick={() =>
                                ownerNode?.absPath &&
                                postToHost({
                                  type: "JUMP_TO_SOURCE",
                                  absPath: ownerNode.absPath,
                                  line: s.line || ownerNode.lineStart,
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
                    {chain.dataRelays.map((g) => (
                      <div
                        key={g.name}
                        role="button"
                        tabIndex={0}
                        onClick={() => postToHost({ type: "INSPECT_GLOBAL", name: g.name })}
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
                    ))}
                  </div>
                </div>
              )}
            </div>
          ) : tab === "SEQUENCE" ? (
            <div className="space-y-2 p-4 text-xs">
              <div className="flex items-center justify-between">
                <h3 className="font-bold text-[var(--fs-accent-text)]">跨层调用时序与真实累计栈深</h3>
                <span className="font-mono text-[10px] text-[var(--fs-muted)]">
                  预算基线: {sm.budgetStackBytes}B ({sm.budgetSourceLabel})
                </span>
              </div>
              {sequenceSteps.map((st, idx) => {
                const pct = sm.budgetStackBytes > 0
                  ? Math.min(100, Math.round((st.cumStackBytes / sm.budgetStackBytes) * 100))
                  : 0;
                const barCls = pct >= 90 ? "bg-red-500" : pct >= 70 ? "bg-amber-500" : "bg-emerald-500";
                return (
                  <div
                    key={st.key}
                    role="button"
                    tabIndex={0}
                    style={{ marginLeft: `${Math.min(st.depth, 6) * 16}px` }}
                    onClick={() => {
                      if (st.source.absPath && st.edge.callSiteLine) {
                        postToHost({
                          type: "JUMP_TO_SOURCE",
                          absPath: st.source.absPath,
                          line: st.edge.callSiteLine,
                        });
                      } else if (st.target.absPath) {
                        postToHost({
                          type: "JUMP_TO_SOURCE",
                          absPath: st.target.absPath,
                          line: st.target.lineStart,
                        });
                      } else if (st.source.absPath) {
                        postToHost({
                          type: "JUMP_TO_SOURCE",
                          absPath: st.source.absPath,
                          line: st.source.lineStart,
                        });
                      }
                    }}
                    className="flex cursor-pointer items-center justify-between gap-3 rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 font-mono text-[11px] hover:border-cyan-500"
                  >
                    <div className="flex items-center gap-2 min-w-0">
                      <span className="text-[var(--fs-muted)]">#{idx + 1}</span>
                      <span className="text-[var(--fs-sky-fg)]">[{st.source.layer}] {st.source.name}()</span>
                      <span className={st.edge.relationType === "INVOKE_CB" ? "text-[var(--fs-amber-fg)]" : "text-[var(--fs-muted)]"}>
                        {st.edge.relationType === "INVOKE_CB" ? "══[回调]══▶" : "────▶"}
                      </span>
                      <span className="text-[var(--fs-emerald-fg)]">[{st.target.layer}] {st.target.name}()</span>
                      {st.edge.label && (
                        <span className="truncate text-[10px] text-[var(--fs-muted)]">({st.edge.label})</span>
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
                );
              })}
              {sequenceTruncated && (
                <div className="rounded border border-amber-500/40 bg-amber-500/10 px-3 py-1.5 text-center text-[10px] text-[var(--fs-amber-fg)]">
                  时序列表已达 200 步展示上限，请切换「四层泳道」或聚焦子函数继续下钻。
                </div>
              )}
            </div>
          ) : (
            <div className="relative h-full w-full">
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
                        line: sym.lineStart,
                      });
                    }
                  }}
                  onNodeDragStop={(_, node) => {
                    if (tab !== "SWIMLANE" || node.type === "swimlaneBand") return;
                    const sym = (node.data as ButterflyNodeData).symbol;
                    if (!sym || sym.isExternal) return;
                    const centerY = node.position.y + 44;
                    let targetLayer: ArchLayer = sym.layer;
                    for (const lr of laneRanges) {
                      if (centerY >= lr.top && centerY <= lr.bottom + 16) {
                        targetLayer = lr.layer;
                        break;
                      }
                    }
                    if (targetLayer !== sym.layer) {
                      postToHost({ type: "SET_LAYER_OVERRIDE", nodeId: sym.id, layer: targetLayer });
                    }
                  }}
                >
                  <Background gap={22} size={1} color="rgba(148,163,184,0.16)" />
                  <Controls showInteractive={false} />
                </ReactFlow>
              </ReactFlowProvider>
            </div>
          )}
        </div>

        {/* Right Porting Boundary & Export Drawer */}
        {portDrawerOpen && (
          <div className="flex w-80 shrink-0 flex-col border-l border-[var(--fs-border)] bg-[var(--fs-panel)] text-xs">
            <div className="flex items-center justify-between border-b border-[var(--fs-border)] px-3 py-2">
              <span className="font-bold">移植依赖边界清单</span>
              <button
                type="button"
                onClick={() => postToHost({ type: "RESET_LAYER_OVERRIDES" })}
                className="flex items-center gap-1 text-[10px] text-[var(--fs-muted)] hover:text-cyan-300"
                title="重置手动拖拽分层覆盖"
              >
                <RotateCcw className="h-3 w-3" /> 重置分层
              </button>
            </div>

            <div className="flex-1 overflow-y-auto p-3 space-y-3">
              <div className="grid grid-cols-2 gap-2">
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
              </div>
              <button
                type="button"
                onClick={() => postToHost({ type: "COPY_AI_PROMPT" })}
                className="flex w-full items-center justify-center gap-1 rounded border border-[var(--fs-border)] py-1.5 text-[11px] hover:border-cyan-500"
              >
                <ClipboardCopy className="h-3 w-3" /> 复制免 Key AI 深度移植 Prompt
              </button>

              <div>
                <div className="mb-1 font-semibold text-[var(--fs-accent-text)]">
                  📁 必拷源码与头文件闭包 ({pb.coreFilesToCopy.length})
                </div>
                <div className="space-y-1 max-h-40 overflow-y-auto">
                  {pb.coreFilesToCopy.map((f) => (
                    <div
                      key={f.file}
                      role="button"
                      tabIndex={0}
                      onClick={() =>
                        postToHost({ type: "JUMP_TO_SOURCE", absPath: f.absPath, line: 1 })
                      }
                      className="flex cursor-pointer items-center justify-between rounded border border-[var(--fs-border)] px-2 py-1 font-mono text-[10px] hover:border-cyan-500"
                    >
                      <span className="truncate">{f.file}</span>
                      <span className="ml-1 shrink-0 text-[9px] text-[var(--fs-muted)]">{f.role}</span>
                    </div>
                  ))}
                </div>
              </div>

              <div>
                <div className="mb-1 font-semibold text-[var(--fs-rose-fg)]">
                  🔌 需适配底层接口 ({pb.halInterfacesToReplace.length})
                </div>
                <div className="space-y-1 max-h-40 overflow-y-auto">
                  {pb.halInterfacesToReplace.map((h) => (
                    <div
                      key={h.node.id}
                      role="button"
                      tabIndex={0}
                      onClick={() =>
                        h.node.absPath &&
                        postToHost({
                          type: "JUMP_TO_SOURCE",
                          absPath: h.node.absPath,
                          line: h.node.lineStart,
                        })
                      }
                      className="cursor-pointer rounded border border-[var(--fs-border)] px-2 py-1 font-mono text-[10px] hover:border-rose-500"
                    >
                      <div className="text-[var(--fs-rose-fg)]">{h.node.name}()</div>
                      <div className="truncate text-[9px] text-[var(--fs-muted)]">
                        调用方: {h.calledBy.join(", ") || "顶层"}
                      </div>
                    </div>
                  ))}
                </div>
              </div>

              <div>
                <div className="mb-1 flex items-center gap-1 font-semibold text-[var(--fs-amber-fg)]">
                  <FileCode2 className="h-3 w-3" /> 关联全局 RAM ({pb.totalStaticRamBytes} B)
                </div>
                <div className="space-y-1 max-h-32 overflow-y-auto">
                  {pb.globalsUsed.map((g) => (
                    <div
                      key={g.name}
                      role="button"
                      tabIndex={0}
                      onClick={() => postToHost({ type: "INSPECT_GLOBAL", name: g.name })}
                      className="flex cursor-pointer justify-between rounded border border-[var(--fs-border)] px-2 py-0.5 font-mono text-[10px] hover:border-amber-500"
                    >
                      <span className="truncate">{g.name}</span>
                      <span>{g.bytes}B</span>
                    </div>
                  ))}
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
                            postToHost({ type: "JUMP_TO_SOURCE", absPath: n.absPath, line: n.lineStart })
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
                    {pb.configMacros.map((m) => (
                      <div
                        key={m.name}
                        className="flex items-center justify-between rounded border border-[var(--fs-border)] px-2 py-0.5 font-mono text-[9px]"
                        title={`${m.file}: ${m.purpose}`}
                      >
                        <span className="truncate">{m.name}</span>
                        <span className="ml-1 shrink-0 text-[var(--fs-muted)]">{m.defaultVal}</span>
                      </div>
                    ))}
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
