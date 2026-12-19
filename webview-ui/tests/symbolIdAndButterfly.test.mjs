import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  dirOfFile,
  formatCandidateOptions,
  formatCompactLocation,
  formatShortcutHint,
  normalizeSlash,
  parseSymbolId,
  pathsMatch,
  sanitizeExportFilename,
} from "../dist/test/utils/symbolId.js";
import {
  buildTreeBranches,
  calcNodeWidth,
  capDirectionalFanout,
  cleanLspSymbolNames,
  compileNoiseRegexes,
  computeOverloadNameCounts,
  mergeLspHintsWithSlice,
  shouldShowParamSig,
} from "../dist/test/utils/butterflyGraph.js";
import { computeButterflyBaseLayout } from "../dist/test/utils/butterflyLayout.js";
import { buildStandaloneSvg } from "../dist/test/utils/exportGraph.js";

function makeSym(overrides = {}) {
  return {
    id: "ext:demo#src/demo.c",
    name: "demo",
    qualifiedName: "demo",
    signature: "void demo(void)",
    file: "src/demo.c",
    absPath: "F:\\proj\\src\\demo.c",
    lineStart: 10,
    lineEnd: 24,
    nameLine: 10,
    nameCol: 5,
    layer: "CORE",
    isExternal: false,
    isStatic: false,
    isWeak: false,
    isCallback: false,
    isIsr: false,
    hasStateMachine: false,
    stackBytes: 24,
    frameOverheadBytes: 8,
    paramTypeSig: ["void"],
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
    ...overrides,
  };
}

test("parseSymbolId and formatCandidateOptions handle tu:, ext: multi-target collisions, and cxx: overloads", () => {
  const tu = parseSymbolId("tu:ING916\\BLE\\llm.c#static_helper(int)");
  assert.equal(tu.kind, "tu");
  assert.equal(tu.file, "ING916/BLE/llm.c");
  assert.equal(tu.name, "static_helper");
  assert.equal(tu.paramSig, "int");

  // Multi-chip SDK candidates with identical parent/basename ("controller/llm.c") and backslashes
  const sdkOpts = formatCandidateOptions([
    "ext:llmGotoIdleOrFetchNext#ING916\\BLE\\controller\\llm.c",
    "ext:llmGotoIdleOrFetchNext#ING918\\BLE\\controller\\llm.c",
  ]);
  assert.equal(sdkOpts.length, 2);
  assert.equal(sdkOpts[0].pillLabel, "#1/2");
  assert.equal(sdkOpts[1].pillLabel, "#2/2");
  assert.equal(sdkOpts[0].shortLabel, "ING916/…/llm.c");
  assert.equal(sdkOpts[1].shortLabel, "ING918/…/llm.c");
  assert.equal(sdkOpts[1].fullPath, "ING918/BLE/controller/llm.c");

  // Same-file C++ overloads including const & nested ()
  const cxxOpts = formatCandidateOptions([
    "cxx:net::Codec::encode(int)#src/codec.cpp",
    "cxx:net::Codec::encode(const uint8_t*,size_t) const#src/codec.cpp",
  ]);
  assert.equal(cxxOpts[0].shortLabel, "(int)");
  assert.equal(cxxOpts[1].shortLabel, "(const uint8_t*,size_t) const");

  const opCall = parseSymbolId("cxx:Functor::operator()(int, char*) const#src/fn.hpp");
  assert.equal(opCall.name, "operator()");
  assert.equal(opCall.qualifiedName, "Functor::operator()");
  assert.equal(opCall.paramSig, "int, char*");
  assert.equal(opCall.isConst, true);

  const tuOp0 = parseSymbolId("tu:src/fn.cpp#operator()");
  assert.equal(tuOp0.name, "operator()");
  assert.equal(tuOp0.paramSig, "");
});

test("cross-platform path normalization, boundary matching, truncation, and NTFS export filename sanitization", () => {
  assert.equal(normalizeSlash("\\\\?\\F:\\repo\\src\\main.cpp"), "F:/repo/src/main.cpp");
  assert.equal(
    normalizeSlash("\\\\?\\UNC\\server\\share\\repo\\a.h"),
    "//server/share/repo/a.h"
  );

  assert.equal(pathsMatch("F:\\Repo\\ING916\\BLE\\mss.h", "f:/repo/ing916/ble/mss.h"), true);
  assert.equal(pathsMatch("F:\\Repo\\drivers\\uart.c", "drivers/uart.c"), true);
  // Must NOT match partial filename without `/` boundary
  assert.equal(pathsMatch("F:\\Repo\\drivers\\usb_uart.c", "uart.c"), false);
  assert.equal(pathsMatch("", "drivers/uart.c"), false);
  assert.equal(pathsMatch("<virtual boundary>", "mss.h"), false);

  assert.equal(dirOfFile("ING916\\BLE\\controller\\llm.c"), "ING916/BLE/controller/");
  assert.equal(dirOfFile("<virtual boundary>"), "");
  assert.equal(dirOfFile("F:\\abs\\only\\llm.c"), "");

  const compactLoc = formatCompactLocation(
    "third_party/ingchips/ING916/BLE/controller/llm/llm_adv.c",
    412,
    24
  );
  assert.ok(compactLoc.endsWith("llm_adv.c:412"), `expected basename:line in ${compactLoc}`);
  assert.ok(compactLoc.length <= 24);

  assert.equal(sanitizeExportFilename("ns::Stream::operator<<"), "ns_Stream_operator_shl");
  assert.equal(sanitizeExportFilename("Foo::operator/"), "Foo_operator");
  assert.equal(sanitizeExportFilename("CON"), "_CON");
  assert.equal(formatShortcutHint("ALT_SHIFT_F", true), "⌥⇧F");
  assert.equal(formatShortcutHint("ALT_SHIFT_F", false), "Alt+Shift+F");
});

test("mergeLspHintsWithSlice eliminates screenshot LSP duplicates, backfills external stubs, and prevents false overloads", () => {
  const center = makeSym({
    id: "ext:llmLeHandle_SET_PRD_ADV_EN#ING916/BLE/controller/llm_adv.c",
    name: "llmLeHandle_SET_PRD_ADV_EN",
    file: "ING916\\BLE\\controller\\llm_adv.c",
    absPath: "F:\\sdk\\ING916\\BLE\\controller\\llm_adv.c",
    stackBytes: 36,
    paramTypeSig: ["taskId_t const", "const leHciPrdAdvEnCmd_t*"],
    candidates: [
      "ext:llmLeHandle_SET_PRD_ADV_EN#ING916/BLE/controller/llm_adv.c",
      "ext:llmLeHandle_SET_PRD_ADV_EN#ING918/BLE/controller/llm_adv.c",
    ],
  });

  // External ROM/SDK function without .c body in workspace
  const mss = makeSym({
    id: "ext_api:mssGetStateOfTask",
    name: "mssGetStateOfTask",
    file: "<virtual boundary>",
    absPath: "",
    lineStart: 1,
    isExternal: true,
    stackBytes: 32,
    paramTypeSig: ["taskId_t const"],
  });
  const startPrd = makeSym({
    id: "ext:llmStartPrdIfNeeded#ING916/BLE/controller/llm_prd.c",
    name: "llmStartPrdIfNeeded",
    file: "ING916/BLE/controller/llm_prd.c",
    absPath: "F:\\sdk\\ING916\\BLE\\controller\\llm_prd.c",
    lineStart: 88,
    stackBytes: 20,
    paramTypeSig: ["llmEnvInfo_t*", "uint8"],
    candidates: [
      "ext:llmStartPrdIfNeeded#ING916/BLE/controller/llm_prd.c",
      "ext:llmStartPrdIfNeeded#ING918/BLE/controller/llm_prd.c",
    ],
  });
  const gotoIdle = makeSym({
    id: "ext:llmGotoIdleOrFetchNext#ING916/BLE/controller/llm.c",
    name: "llmGotoIdleOrFetchNext",
    file: "ING916/BLE/controller/llm.c",
    absPath: "F:\\sdk\\ING916\\BLE\\controller\\llm.c",
    lineStart: 140,
    stackBytes: 24,
    paramTypeSig: ["taskId_t", "uint8"],
    candidates: [
      "ext:llmGotoIdleOrFetchNext#ING916/BLE/controller/llm.c",
      "ext:llmGotoIdleOrFetchNext#ING918/BLE/controller/llm.c",
    ],
  });
  const hciSend = makeSym({
    id: "ext:hciSendGeneralCmdCmplEvt#ING916/BLE/hci/hci_evt.c",
    name: "hciSendGeneralCmdCmplEvt",
    file: "ING916/BLE/hci/hci_evt.c",
    absPath: "F:\\sdk\\ING916\\BLE\\hci\\hci_evt.c",
    lineStart: 310,
    stackBytes: 24,
    paramTypeSig: ["taskId_t", "uint16", "uint16"],
  });

  const slice = {
    center,
    upstreamNodes: [],
    downstreamNodes: [mss, startPrd, gotoIdle, hciSend],
    edges: [
      { id: "e1", source: center.id, target: mss.id, kind: "DIRECT", relationType: "CALL", callSiteLine: 45, conditions: [] },
      { id: "e2", source: center.id, target: startPrd.id, kind: "DIRECT", relationType: "CALL", callSiteLine: 52, conditions: [] },
      { id: "e3", source: center.id, target: gotoIdle.id, kind: "DIRECT", relationType: "CALL", callSiteLine: 60, conditions: [] },
      { id: "e4", source: center.id, target: hciSend.id, kind: "DIRECT", relationType: "CALL", callSiteLine: 68, conditions: [] },
    ],
    totalIncoming: 0,
    totalOutgoing: 4,
  };

  // LSP returns .h prototypes with lowercase drive letter + 1 genuine net-new macro-hidden call
  const lspOut = [
    {
      name: "mssGetStateOfTask(taskId_t)",
      filePath: "f:\\sdk\\ING916\\BLE\\inc\\mss.h",
      line1Based: 74,
      callSiteLine1Based: 45,
      direction: "outgoing",
    },
    {
      name: "hciSendGeneralCmdCmplEvt",
      filePath: "f:\\sdk\\ING916\\BLE\\inc\\hci_evt.h",
      line1Based: 29,
      direction: "outgoing",
    },
    {
      name: "blell_macro_hook<uint8_t>",
      filePath: "F:\\sdk\\ING916\\BLE\\controller\\ble_hook.h",
      line1Based: 112,
      direction: "outgoing",
    },
  ];

  const merged = mergeLspHintsWithSlice(slice, true, [], lspOut, () => false);

  // 2 duplicates merged silently; only 1 net-new LSP node added
  assert.equal(merged.mergedLspCount, 2);
  assert.equal(merged.lspDownstreamNodes.length, 1);
  assert.equal(merged.lspDownstreamNodes[0].name, "blell_macro_hook");
  // Workspace-relative path inferred from center absPath - center file, so dirOfFile works!
  assert.equal(merged.lspDownstreamNodes[0].file, "ING916/BLE/controller/ble_hook.h");
  assert.equal(dirOfFile(merged.lspDownstreamNodes[0].file), "ING916/BLE/controller/");

  // Net-new LSP edge without callSiteLine1Based MUST have callSiteLine: null (not callee line 112!)
  const lspEdge = merged.edges.find((e) => e.id === "lsp_edge_out_0");
  assert.ok(lspEdge);
  assert.equal(lspEdge.callSiteLine, null);

  // External stub `mssGetStateOfTask` silently enriched with header path & line
  const enrichedMss = merged.downstreamNodes.find((n) => n.name === "mssGetStateOfTask");
  assert.equal(enrichedMss.absPath, "f:\\sdk\\ING916\\BLE\\inc\\mss.h");
  assert.equal(enrichedMss.file, "ING916/BLE/inc/mss.h");
  assert.equal(enrichedMss.lineStart, 74);

  // Header count reflects 4 static + 1 net-new LSP = 5 visible direct callees
  assert.equal(merged.visibleDirectIncoming, 0);
  assert.equal(merged.visibleDirectOutgoing, 5);

  // Single-candidate C functions must NOT show overload param signatures
  const layout = computeButterflyBaseLayout(merged, [], [], () => false, { showStack: true });
  const hciLayout = layout.positionedSymbols.find((p) => p.sym.name === "hciSendGeneralCmdCmplEvt");
  const gotoLayout = layout.positionedSymbols.find((p) => p.sym.name === "llmGotoIdleOrFetchNext");
  assert.equal(hciLayout.showParamSig, false);
  assert.equal(gotoLayout.showParamSig, true);
  assert.ok(gotoLayout.width > 230, "multi-candidate node budgets extra width for pill + stack");

  // Tree view shares exact same deduplicated nodes & edges
  const nodeMap = new Map([
    [merged.center.id, merged.center],
    ...merged.downstreamNodes.map((n) => [n.id, n]),
    ...merged.lspDownstreamNodes.map((n) => [n.id, n]),
  ]);
  const downTree = buildTreeBranches(
    merged.center.id,
    "DOWNSTREAM",
    nodeMap,
    merged.edges,
    "",
    () => false
  );
  assert.equal(downTree.length, 5);
});

test("cleanLspSymbolNames, compileNoiseRegexes, capDirectionalFanout, and Light-theme SVG contrast", () => {
  assert.deepEqual(cleanLspSymbolNames({ name: "ns::Codec::decode<Packet>(const uint8_t*)", filePath: "", line1Based: 1 }), {
    bareName: "decode",
    qualifiedName: "ns::Codec::decode",
  });
  assert.deepEqual(cleanLspSymbolNames({ name: "Stream::operator<<(int)", filePath: "", line1Based: 1 }), {
    bareName: "operator<<",
    qualifiedName: "Stream::operator<<",
  });
  assert.deepEqual(cleanLspSymbolNames({ name: "Worker::~Worker()", filePath: "", line1Based: 1 }), {
    bareName: "~Worker",
    qualifiedName: "Worker::~Worker",
  });

  const { regexes, invalidPatterns } = compileNoiseRegexes(["log_.*", "[unclosed", "assert"]);
  assert.equal(regexes.length, 2);
  assert.deepEqual(invalidPatterns, ["[unclosed"]);

  // Fan-out cap preserves expanded nodes and reports hiddenCount
  const centerId = "ext:hub#a.c";
  const manyNodes = Array.from({ length: 40 }, (_, i) =>
    makeSym({ id: `ext:fn_${i}#a.c`, name: `fn_${i}` })
  );
  const edges = manyNodes.map((n, i) => ({
    id: `e_${i}`,
    source: centerId,
    target: n.id,
    kind: "DIRECT",
    relationType: "CALL",
    conditions: [],
  }));
  const capped = capDirectionalFanout(
    manyNodes,
    centerId,
    edges,
    "DOWNSTREAM",
    new Set(["ext:fn_39#a.c"]),
    30
  );
  assert.equal(capped.kept.length, 30);
  assert.equal(capped.hiddenCount, 10);
  assert.ok(capped.kept.some((n) => n.id === "ext:fn_39#a.c"));

  // Light-theme SVG export darkens neon cyan #22d3ee -> #0284c7 for readable contrast on #f8fafc
  const lightSvg = buildStandaloneSvg(
    [
      { id: "a", x: 0, y: 0, width: 220, height: 34, title: "a()", accentColor: "#38bdf8" },
      { id: "b", x: 300, y: 0, width: 220, height: 34, title: "b()", accentColor: "#34d399" },
    ],
    [{ sourceId: "a", targetId: "b", color: "#22d3ee", dashed: true, label: "ops" }],
    "Light Contrast",
    { theme: "light", direction: "LR" }
  );
  assert.match(lightSvg, /stroke="#0284c7"/);
  assert.doesNotMatch(lightSvg, /stroke="#22d3ee"/);
});

test("every non-file-top JUMP_TO_SOURCE call site in webview-ui/src passes symbolName", () => {
  const srcRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../src");
  const walk = (dir) => {
    const out = [];
    for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, ent.name);
      if (ent.isDirectory()) out.push(...walk(full));
      else if (/\.(ts|tsx)$/.test(ent.name)) out.push(full);
    }
    return out;
  };

  let checkedCalls = 0;
  for (const file of walk(srcRoot)) {
    const text = fs.readFileSync(file, "utf8");
    const re = /postToHost\(\{[\s\S]*?type:\s*"JUMP_TO_SOURCE"[\s\S]*?\}\)/g;
    for (const m of text.matchAll(re)) {
      const snippet = m[0];
      // File-top jumps explicitly target `line: 1` without an `info.line` override
      if (/line:\s*1\b/.test(snippet) && !/info\.line/.test(snippet)) {
        continue;
      }
      checkedCalls++;
      assert.match(
        snippet,
        /\bsymbolName:/,
        `Missing symbolName in JUMP_TO_SOURCE at ${path.relative(srcRoot, file)}:\n${snippet}`
      );
    }
  }
  assert.equal(checkedCalls, 28);
});
