import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import test from "node:test";
import {
  arePathsSameOrSuffix,
  cleanLspSymbolName,
  expandConfiguredDaemonPath,
  extractCppTokenAtColumn,
  findIdentifierColumnInLine,
  isCppFileOrLanguage,
  isExtensionUpgradedOrReplaced,
  mergeAndDeduplicateLspHints,
  normalizeFsPath,
  parseCppSelection,
  parseFlowSightSymbolId,
  pickBestCandidateId,
  pickIdentifierFromSelection,
  toWorkspaceRelPath,
} from "../cursorHelpers";
import { encodeRpcFrame, extractFramesFromChunks } from "../rpcFraming";
import { LspHintItem, SymbolNodeDto } from "../types";

function makeDummyNode(overrides: Partial<SymbolNodeDto> & { id: string; name: string }): SymbolNodeDto {
  return {
    id: overrides.id,
    name: overrides.name,
    qualifiedName: overrides.qualifiedName ?? overrides.name,
    signature: overrides.signature ?? `${overrides.name}()`,
    file: overrides.file ?? "",
    absPath: overrides.absPath ?? "",
    lineStart: overrides.lineStart ?? 1,
    lineEnd: overrides.lineEnd ?? overrides.lineStart ?? 1,
    nameLine: overrides.nameLine ?? overrides.lineStart ?? 1,
    nameCol: overrides.nameCol ?? 0,
    layer: overrides.layer ?? "CORE",
    isExternal: overrides.isExternal ?? false,
    isStatic: overrides.isStatic ?? false,
    isWeak: overrides.isWeak ?? false,
    isCallback: overrides.isCallback ?? false,
    isIsr: overrides.isIsr ?? false,
    hasStateMachine: false,
    stackBytes: 16,
    frameOverheadBytes: 16,
    localVars: [],
    stackWarnings: [],
    readsGlobals: [],
    writesGlobals: [],
    callsHeap: false,
    heapApis: [],
    snippet: "",
    brief: "",
    candidates: overrides.candidates ?? [],
    unexpandedIncomingCount: 0,
    unexpandedOutgoingCount: 0,
  };
}

test("extractFramesFromChunks handles split chunks, coalesced frames, and multibyte UTF-8", () => {
  const f1 = encodeRpcFrame({ jsonrpc: "2.0", id: 1, result: { label: "中文函数名" } });
  const f2 = encodeRpcFrame({
    jsonrpc: "2.0",
    method: "flowsight/indexReady",
    params: { totalSymbols: 42 },
  });
  const combined = Buffer.concat([f1, f2]);

  // Split right inside UTF-8 bytes and header boundaries
  const partA = combined.subarray(0, 12);
  const partB = combined.subarray(12, f1.length + 5);
  const partC = combined.subarray(f1.length + 5);

  const r1 = extractFramesFromChunks([partA], partA.length);
  assert.equal(r1.messages.length, 0);
  assert.equal(r1.remainder.length, partA.length);

  const r2 = extractFramesFromChunks([r1.remainder, partB], r1.remainder.length + partB.length);
  assert.equal(r2.messages.length, 1);
  assert.deepEqual(r2.messages[0], { jsonrpc: "2.0", id: 1, result: { label: "中文函数名" } });
  assert.equal(r2.remainder.length, 5);

  // Verify large multi-KB frames (> Buffer.poolSize) are detached from small trailing remainders
  const largeFrame = encodeRpcFrame({
    jsonrpc: "2.0",
    id: 99,
    result: { blob: "x".repeat(16384) },
  });
  const bigCombined = Buffer.concat([largeFrame, Buffer.from("Conte", "utf8")]);
  const rBig = extractFramesFromChunks([bigCombined], bigCombined.length);
  assert.equal(rBig.messages.length, 1);
  assert.equal(rBig.remainder.toString("utf8"), "Conte");
  assert.notEqual(rBig.remainder.buffer, bigCombined.buffer);

  const r3 = extractFramesFromChunks([r2.remainder, partC], r2.remainder.length + partC.length);
  assert.equal(r3.messages.length, 1);
  assert.deepEqual(r3.messages[0], {
    jsonrpc: "2.0",
    method: "flowsight/indexReady",
    params: { totalSymbols: 42 },
  });
  assert.equal(r3.remainder.length, 0);
  assert.equal(r3.errors.length, 0);
});

test("extractFramesFromChunks survives malformed JSON, LF-only headers, and oversized lengths", () => {
  const badHeader = Buffer.from("X-Noise: 1\r\n\r\n", "utf8");
  const badJsonBody = "{not-valid-json";
  const badFrame = Buffer.from(
    `Content-Length: ${Buffer.byteLength(badJsonBody)}\r\n\r\n${badJsonBody}`,
    "utf8"
  );
  const lfBody = JSON.stringify({ jsonrpc: "2.0", id: 7, result: "lf-ok" });
  const lfFrame = Buffer.from(`Content-Length: ${Buffer.byteLength(lfBody)}\n\n${lfBody}`, "utf8");
  const oversizedHeader = Buffer.from("Content-Length: 999999999\r\n\r\n", "utf8");
  const goodFrame = encodeRpcFrame({ jsonrpc: "2.0", id: 9, result: { ok: true } });

  const full = Buffer.concat([badHeader, badFrame, lfFrame, oversizedHeader, goodFrame]);
  const res = extractFramesFromChunks([full], full.length, 1024 * 1024);
  assert.equal(res.errors.length, 2); // badJsonBody + oversized Content-Length
  assert.equal(res.messages.length, 2);
  assert.deepEqual(res.messages[0], { jsonrpc: "2.0", id: 7, result: "lf-ok" });
  assert.deepEqual(res.messages[1], { jsonrpc: "2.0", id: 9, result: { ok: true } });
});

test("cursorHelpers recognizes all C/C++ extensions & languages and extracts C++ tokens", () => {
  assert.equal(isCppFileOrLanguage("c", "main.c"), true);
  assert.equal(isCppFileOrLanguage("cpp", "driver.hpp"), true);
  assert.equal(isCppFileOrLanguage("cuda-cpp", "kernel.cu"), true);
  assert.equal(isCppFileOrLanguage("objective-cpp", "bridge.mm"), true);
  assert.equal(isCppFileOrLanguage("plaintext", "include/board.h"), true);
  assert.equal(isCppFileOrLanguage("plaintext", "detail/vec.ipp"), true);
  assert.equal(isCppFileOrLanguage("plaintext", "detail/inline.tpp"), true);
  assert.equal(isCppFileOrLanguage("plaintext", "module.ixx"), true);
  assert.equal(isCppFileOrLanguage("plaintext", "legacy.C"), true);
  assert.equal(isCppFileOrLanguage("plaintext", "README.md"), false);

  assert.equal(pickIdentifierFromSelection(" uart_init "), "uart_init");
  assert.equal(pickIdentifierFromSelection("_HAL_GPIO_Init2"), "_HAL_GPIO_Init2");
  assert.equal(pickIdentifierFromSelection(" ns::Server::Impl::run "), "ns::Server::Impl::run");
  assert.equal(pickIdentifierFromSelection("Box<int>::get<double>"), "Box::get");
  assert.equal(pickIdentifierFromSelection("Worker::~Worker"), "Worker::~Worker");
  assert.equal(pickIdentifierFromSelection("~Worker"), "~Worker");
  assert.equal(pickIdentifierFromSelection("Foo::operator()"), "Foo::operator()");
  assert.equal(pickIdentifierFromSelection("operator=="), "operator==");
  assert.equal(pickIdentifierFromSelection("uart_init(void)"), undefined);
  assert.equal(pickIdentifierFromSelection("   "), undefined);

  const parsedSel = parseCppSelection("  ns::Foo::bar ");
  assert.deepEqual(parsedSel, {
    word: "bar",
    qualifiedName: "ns::Foo::bar",
    memberOffset: 11,
  });

  const line = "  res = net::Client<Tcp>::sendPacket(buf);";
  // Cursor on `::` before `sendPacket` snaps to `sendPacket` with full qualifiedName
  const onColons = extractCppTokenAtColumn(line, line.indexOf("::sendPacket"));
  assert.equal(onColons?.word, "sendPacket");
  assert.equal(onColons?.qualifiedName, "net::Client::sendPacket");
  // Cursor on `Client` itself inspects `Client`
  const onClass = extractCppTokenAtColumn(line, line.indexOf("Client") + 2);
  assert.equal(onClass?.word, "Client");
  assert.equal(onClass?.qualifiedName, "net::Client");

  const dtorLine = "Worker::~Worker() {";
  const onTilde = extractCppTokenAtColumn(dtorLine, dtorLine.indexOf("~"));
  assert.equal(onTilde?.word, "~Worker");
  assert.equal(onTilde?.qualifiedName, "Worker::~Worker");

  const opLine = "bool Packet::operator==(const Packet& rhs) const {";
  const onOpKw = extractCppTokenAtColumn(opLine, opLine.indexOf("operator") + 3);
  assert.equal(onOpKw?.word, "operator==");
  assert.equal(onOpKw?.qualifiedName, "Packet::operator==");

  const refLine = "  reg(&net::ClassB::init);";
  const onRefMember = extractCppTokenAtColumn(refLine, refLine.indexOf("init") + 1);
  assert.equal(onRefMember?.word, "init");
  assert.equal(onRefMember?.qualifiedName, "net::ClassB::init");
  assert.equal(onRefMember?.qualifiedName ?? onRefMember?.word, "net::ClassB::init");

  assert.equal(
    findIdentifierColumnInLine("static int hci_send_cmd(uint16_t op) {", "hci_send_cmd"),
    11
  );
});

test("cross-platform path normalization and strict boundary suffix matching", () => {
  assert.equal(normalizeFsPath("\\\\?\\F:\\Proj\\Src\\main.c"), "f:/Proj/Src/main.c");
  assert.equal(
    normalizeFsPath("\\\\?\\UNC\\server\\share\\repo\\a.h"),
    "//server/share/repo/a.h"
  );

  assert.equal(arePathsSameOrSuffix("F:\\proj\\src\\uart.c", "f:/proj/src/uart.c"), true);
  assert.equal(arePathsSameOrSuffix("F:\\proj\\src\\uart.c", "src/uart.c"), true);
  assert.equal(arePathsSameOrSuffix("F:\\proj\\src\\usb_uart.c", "uart.c"), false);
  assert.equal(arePathsSameOrSuffix("F:\\proj\\src\\uart.c", ""), false);
  assert.equal(arePathsSameOrSuffix("<external>", "f:/sdk/ble.h"), false);

  assert.equal(
    toWorkspaceRelPath("F:\\Repo\\drivers\\spi\\spi_hal.c", ["f:/repo"]),
    "drivers/spi/spi_hal.c"
  );

  assert.equal(
    expandConfiguredDaemonPath(' "~/bin/flowsightd" '),
    path.join(os.homedir(), "bin", "flowsightd")
  );
  assert.equal(
    expandConfiguredDaemonPath("${workspaceFolder}/tools/flowsightd", "F:\\Repo"),
    path.normalize("F:\\Repo/tools/flowsightd")
  );
});

test("cleanLspSymbolName handles C++ qualifiers, templates, operators, and fn-ptr returns", () => {
  assert.deepEqual(cleanLspSymbolName("ns::Engine::process<int>(const Msg&)"), {
    name: "process",
    qualifiedName: "ns::Engine::process",
  });
  assert.deepEqual(cleanLspSymbolName("Task::operator()(int, void*) const"), {
    name: "operator()",
    qualifiedName: "Task::operator()",
  });
  assert.deepEqual(cleanLspSymbolName("void (*get_irq_cb(int irq))(void*)"), {
    name: "get_irq_cb",
    qualifiedName: undefined,
  });
});

test("parseFlowSightSymbolId and pickBestCandidateId handle tu:, ext:, operator(), fn-ptrs, and C++ overloads", () => {
  const tu = parseFlowSightSymbolId("tu:drivers/uart#v2.cpp#baud_calc(int,void(*)(int))");
  assert.equal(tu.prefix, "tu");
  assert.equal(tu.relFile, "drivers/uart#v2.cpp");
  assert.equal(tu.name, "baud_calc");
  assert.equal(tu.paramSig, "int,void(*)(int)");

  const tuOp0 = parseFlowSightSymbolId("tu:src/a.cpp#operator()");
  assert.equal(tuOp0.name, "operator()");
  assert.equal(tuOp0.qualifiedName, "operator()");
  assert.equal(tuOp0.paramSig, undefined);

  const cxxOp = parseFlowSightSymbolId("cxx:net::Functor::operator()(int) const#src/app.cpp");
  assert.equal(cxxOp.prefix, "cxx");
  assert.equal(cxxOp.name, "operator()");
  assert.equal(cxxOp.qualifiedName, "net::Functor::operator()");
  assert.equal(cxxOp.paramSig, "int");
  assert.equal(cxxOp.isConst, true);
  assert.equal(cxxOp.relFile, "src/app.cpp");

  const cxxOpNoArgs = parseFlowSightSymbolId("cxx:net::Functor::operator()()#src/app.cpp");
  assert.equal(cxxOpNoArgs.name, "operator()");
  assert.equal(cxxOpNoArgs.qualifiedName, "net::Functor::operator()");
  assert.equal(cxxOpNoArgs.paramSig, "");

  const cxx1 = "cxx:net::Socket::send(int)#src/socket.cpp";
  const cxx2 = "cxx:net::Socket::send(const char*,size_t) const#src/socket.cpp";
  const parsedCxx2 = parseFlowSightSymbolId(cxx2);
  assert.equal(parsedCxx2.prefix, "cxx");
  assert.equal(parsedCxx2.relFile, "src/socket.cpp");
  assert.equal(parsedCxx2.name, "send");
  assert.equal(parsedCxx2.qualifiedName, "net::Socket::send");
  assert.equal(parsedCxx2.isConst, true);

  // TU static multi-candidate disambiguation
  const tuCands = ["tu:src/a.cpp#helper(int)", "tu:src/b.cpp#helper(int)"];
  assert.equal(
    pickBestCandidateId(tuCands, { defFilePath: "F:\\workspace\\src\\b.cpp" }),
    "tu:src/b.cpp#helper(int)"
  );

  // Same-file C++ overload disambiguation using LSP defLine1Based
  const knownNodes = new Map([
    [
      cxx1,
      {
        absPath: "F:\\workspace\\src\\socket.cpp",
        file: "src/socket.cpp",
        lineStart: 20,
        nameLine: 21,
        qualifiedName: "net::Socket::send",
      },
    ],
    [
      cxx2,
      {
        absPath: "F:\\workspace\\src\\socket.cpp",
        file: "src/socket.cpp",
        lineStart: 64,
        nameLine: 65,
        qualifiedName: "net::Socket::send",
      },
    ],
  ]);
  assert.equal(
    pickBestCandidateId([cxx1, cxx2], {
      defFilePath: "f:/workspace/src/socket.cpp",
      defLine1Based: 65,
      knownNodes,
    }),
    cxx2
  );
});

test("mergeAndDeduplicateLspHints silently backfills external SDK stubs and merges .h/.c pairs", () => {
  const staticNodes: SymbolNodeDto[] = [
    // External BLE SDK stub (no .c body in workspace, absPath empty, lineStart 1)
    makeDummyNode({
      id: "ext_api:mssGetStateOfTask",
      name: "mssGetStateOfTask",
      file: "external/hal_boundary.h",
      absPath: "",
      lineStart: 1,
      nameLine: 1,
      isExternal: true,
    }),
    // Project-internal function defined in .c while LSP returns .h prototype
    makeDummyNode({
      id: "ext:hciSendGeneralCmdCmplEvt#ble/hci_cmd.c",
      name: "hciSendGeneralCmdCmplEvt",
      file: "ble/hci_cmd.c",
      absPath: "F:\\proj\\ble\\hci_cmd.c",
      lineStart: 210,
      lineEnd: 245,
      nameLine: 211,
      isExternal: false,
    }),
    // Base C++ virtual method
    makeDummyNode({
      id: "cxx:Transport::write(const uint8_t*)#src/transport.h",
      name: "write",
      qualifiedName: "Transport::write",
      file: "src/transport.h",
      absPath: "F:\\proj\\src\\transport.h",
      lineStart: 18,
      nameLine: 18,
      isExternal: false,
    }),
  ];

  const lspCandidates: LspHintItem[] = [
    // 1. Matches external SDK stub -> should enrich static node & NOT emit duplicate
    {
      name: "mssGetStateOfTask(taskId_t)",
      filePath: "F:\\proj\\sdk\\include\\mss.h",
      line1Based: 74,
      callSiteLine1Based: 112,
      direction: "outgoing",
    },
    // 2. Header declaration of static .c function -> should deduplicate
    {
      name: "hciSendGeneralCmdCmplEvt",
      filePath: "f:\\proj\\ble\\hci_cmd.h",
      line1Based: 42,
      callSiteLine1Based: 118,
      direction: "outgoing",
    },
    // 3. Derived C++ virtual override not yet in static slice -> MUST be preserved!
    {
      name: "write",
      qualifiedName: "UartTransport::write",
      filePath: "F:\\proj\\src\\uart_transport.cpp",
      line1Based: 88,
      direction: "subtype",
      detail: "UartTransport::write",
    },
    // 4. Genuinely new macro-dispatched callee -> MUST be preserved!
    {
      name: "ll_hw_trigger_tx",
      filePath: "F:\\proj\\hal\\ll_hw.c",
      line1Based: 53,
      callSiteLine1Based: 125,
      direction: "outgoing",
    },
  ];

  const { remainingHints, enrichedCount } = mergeAndDeduplicateLspHints(
    staticNodes,
    lspCandidates,
    ["F:\\proj"]
  );

  // External stub was silently enriched with SDK header location!
  assert.equal(enrichedCount, 1);
  assert.equal(staticNodes[0].absPath, "F:\\proj\\sdk\\include\\mss.h");
  assert.equal(staticNodes[0].file, "sdk/include/mss.h");
  assert.equal(staticNodes[0].lineStart, 74);
  assert.equal(staticNodes[0].nameLine, 74);

  // Internal .c definition preserved its .c definition coordinates
  assert.equal(staticNodes[1].absPath, "F:\\proj\\ble\\hci_cmd.c");
  assert.equal(staticNodes[1].lineStart, 210);

  // Only the genuinely new C++ subtype override and macro-hidden callee remain
  assert.equal(remainingHints.length, 2);
  assert.equal(remainingHints[0].qualifiedName, "UartTransport::write");
  assert.equal(remainingHints[0].relFile, "src/uart_transport.cpp");
  assert.equal(remainingHints[1].name, "ll_hw_trigger_tx");
  assert.equal(remainingHints[1].relFile, "hal/ll_hw.c");
  assert.equal(remainingHints[1].callSiteLine1Based, 125);
});

test("isExtensionUpgradedOrReplaced distinguishes in-place VSIX upgrades from unbuilt dev checkouts", () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "flowsight-upgrade-test-"));
  try {
    // 1. Deleted/missing extensionPath -> upgraded/replaced
    assert.equal(isExtensionUpgradedOrReplaced(path.join(tmpRoot, "missing")), true);

    // 2. Installed extensions dir with old + newly installed sibling version -> upgraded
    const extsDir = path.join(tmpRoot, "extensions");
    const oldDir = path.join(extsDir, "flowsight.flowsight-0.1.1-win32-x64");
    const newDir = path.join(extsDir, "flowsight.flowsight-0.1.2-win32-x64");
    fs.mkdirSync(oldDir, { recursive: true });
    fs.mkdirSync(newDir, { recursive: true });
    fs.writeFileSync(path.join(oldDir, "package.json"), "{}");
    fs.writeFileSync(path.join(newDir, "package.json"), "{}");
    assert.equal(isExtensionUpgradedOrReplaced(oldDir), true);

    // 3. Actual unbuilt dev repository checkout (`extension/src/extension.ts` present, no sibling version) -> false
    const repoDir = path.join(tmpRoot, "repo");
    const devExtDir = path.join(repoDir, "extension");
    fs.mkdirSync(path.join(devExtDir, "src"), { recursive: true });
    fs.writeFileSync(path.join(devExtDir, "package.json"), "{}");
    fs.writeFileSync(path.join(devExtDir, "src", "extension.ts"), "// dev");
    assert.equal(isExtensionUpgradedOrReplaced(devExtDir), false);
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});
