import test from "node:test";
import assert from "node:assert/strict";
import {
  buildButterflyMermaid,
  buildPathMermaid,
  buildStandaloneSvg,
  buildStudioMermaid,
  buildStudioSequenceMermaid,
} from "../dist/test/utils/exportGraph.js";

function makeNode(id, name, layer = "CORE", stackBytes = 32) {
  return {
    id,
    name,
    qualifiedName: name,
    signature: `void ${name}(void)`,
    file: "src/app.c",
    absPath: "/repo/src/app.c",
    lineStart: 10,
    lineEnd: 20,
    nameLine: 10,
    nameCol: 5,
    layer,
    isExternal: false,
    isStatic: false,
    isWeak: false,
    isCallback: layer === "CALLBACK",
    isIsr: false,
    hasStateMachine: false,
    stackBytes,
    frameOverheadBytes: 16,
    localVars: [],
    stackWarnings: [],
    readsGlobals: [],
    writesGlobals: [],
    callsHeap: false,
    heapApis: [],
    snippet: "",
    brief: "",
    candidates: [],
    unexpandedIncomingCount: 0,
    unexpandedOutgoingCount: 0,
  };
}

test("buildButterflyMermaid respects visibleNodeIds filter", () => {
  const center = makeNode("fn:center", "process_pkt", "CORE", 64);
  const up1 = makeNode("fn:up1", "main_loop", "APP", 32);
  const down1 = makeNode("fn:down1", "hal_spi_tx", "HAL", 48);
  const noise = makeNode("fn:noise", "printf", "HAL", 16);

  const slice = {
    center,
    upstreamNodes: [up1],
    downstreamNodes: [down1, noise],
    edges: [
      { id: "e1", source: up1.id, target: center.id, kind: "DIRECT", relationType: "CALL", conditions: [] },
      { id: "e2", source: center.id, target: down1.id, kind: "OPS_TABLE", relationType: "INVOKE_CB", label: "ops->tx", conditions: [] },
      { id: "e3", source: center.id, target: noise.id, kind: "DIRECT", relationType: "CALL", conditions: [] },
    ],
    totalIncoming: 1,
    totalOutgoing: 2,
  };

  const md = buildButterflyMermaid(slice, new Set([center.id, up1.id, down1.id]));
  assert.match(md, /★ process_pkt\(\)/);
  assert.match(md, /main_loop\(\)/);
  assert.match(md, /hal_spi_tx\(\)/);
  assert.match(md, /-\.->\|"ops->tx"\|/);
  assert.doesNotMatch(md, /printf\(\)/);
});

test("buildPathMermaid renders ordered path nodes and edges", () => {
  const n1 = makeNode("fn:a", "entry", "APP", 16);
  const n2 = makeNode("fn:b", "worker", "CORE", 128);
  const e1 = { id: "e:ab", source: n1.id, target: n2.id, kind: "ASYNC_CALLBACK", relationType: "INVOKE_CB", label: "wq", conditions: [] };
  const md = buildPathMermaid([n1, n2], [e1], [n1.id, n2.id], [e1.id], "entry -> worker");
  assert.match(md, /# FlowSight Call Path — entry -> worker/);
  assert.match(md, /entry\(\) \(16B\)/);
  assert.match(md, /worker\(\) \(128B\)/);
  assert.match(md, /-\.->\|"wq"\|/);
});

test("buildStudioMermaid and buildStudioSequenceMermaid emit layers and sequence calls", () => {
  const app = makeNode("fn:app", "app_main", "APP", 32);
  const core = makeNode("fn:core", "proto_parse", "CORE", 96);
  const hal = makeNode("fn:hal", "uart_send", "HAL", 40);
  const chain = {
    domainProfile: "EMBEDDED_MCU",
    rootSymbolId: app.id,
    entryName: "app_main",
    summary: "test chain",
    nodes: [app, core, hal],
    edges: [
      { id: "e1", source: app.id, target: core.id, kind: "DIRECT", relationType: "CALL", conditions: [] },
      { id: "e2", source: core.id, target: hal.id, kind: "OPS_TABLE", relationType: "INVOKE_CB", label: "tx", conditions: [] },
    ],
    stackMetrics: {
      maxStackBytes: 168,
      maxDepth: 3,
      criticalPathNodeIds: [app.id, core.id, hal.id],
      criticalPathEdgeIds: ["e1", "e2"],
      largeStackNodeIds: [],
      recursionNodeIds: [],
      recursionEdgeIds: [],
      hasRecursion: false,
      runtimeReq: "BARE_METAL_READY",
      osApisUsed: [],
      stackKind: "MAIN",
      budgetStackBytes: 2048,
      budgetSourceLabel: "Default",
      budgetUsagePercent: 8,
      overflowRisk: "SAFE",
      suCalibratedCount: 0,
    },
    portingBoundary: {
      coreFilesToCopy: [],
      halInterfacesToReplace: [],
      globalsUsed: [],
      totalStaticRamBytes: 0,
      heapCallNodeIds: [],
      configMacros: [],
    },
    staticFlowOutline: [],
    stateMachines: [],
    dataRelays: [],
  };

  const archMd = buildStudioMermaid(chain);
  assert.match(archMd, /subgraph APP\["APP Layer"\]/);
  assert.match(archMd, /subgraph HAL\["HAL Layer"\]/);

  const seqMd = buildStudioSequenceMermaid(chain);
  assert.match(seqMd, /sequenceDiagram/);
  assert.match(seqMd, /participant APP as APP Layer/);
  assert.match(seqMd, /APP->>CORE: proto_parse\(\)/);
  assert.match(seqMd, /CORE-->>HAL: uart_send\(\) \[tx\]/);
});

test("buildStandaloneSvg creates per-color arrowheads, supports themes and empty graph", () => {
  const emptySvg = buildStandaloneSvg([], [], "Empty", { theme: "light" });
  assert.match(emptySvg, /#f8fafc/);
  assert.match(emptySvg, /Empty Graph/);

  const svg = buildStandaloneSvg(
    [
      { id: "a", x: 0, y: 0, width: 220, height: 60, title: "main()", subtitle: "app.c:1", isCenter: true, accentColor: "#38bdf8" },
      { id: "b", x: 300, y: 0, width: 220, height: 60, title: "hal_tx()", subtitle: "hal.c:5", accentColor: "#fb7185" },
    ],
    [
      { sourceId: "a", targetId: "b", color: "#ef4444", dashed: true, label: "ops->tx" },
    ],
    "Test <Graph>",
    { theme: "dark", direction: "LR" }
  );

  assert.match(svg, /Test &lt;Graph&gt;/);
  assert.match(svg, /<marker id="fs-arrow-0"[^>]*><path[^>]*fill="#ef4444"/);
  assert.match(svg, /marker-end="url\(#fs-arrow-0\)"/);
  assert.match(svg, /stroke-dasharray="5 4"/);

  const svgWithBands = buildStandaloneSvg(
    [
      { id: "a", x: 40, y: 60, width: 255, height: 88, title: "app_main()", accentColor: "#38bdf8" },
    ],
    [],
    "Studio Swimlane",
    {
      theme: "light",
      direction: "TB",
      bands: [{ x: 16, y: 24, width: 820, height: 150, label: "L1 · APP Layer" }],
    }
  );
  assert.match(svgWithBands, /L1 · APP Layer/);
  assert.match(svgWithBands, /rx="10"/);
});
