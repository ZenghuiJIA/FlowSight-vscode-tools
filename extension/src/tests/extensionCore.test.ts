import test from "node:test";
import assert from "node:assert/strict";
import { encodeRpcFrame, extractFramesFromChunks } from "../rpcFraming";
import { isCppFileOrLanguage, pickIdentifierFromSelection } from "../cursorHelpers";

test("extractFramesFromChunks handles split chunks, coalesced frames, and multibyte UTF-8", () => {
  const f1 = encodeRpcFrame({ jsonrpc: "2.0", id: 1, result: { label: "中文函数名" } });
  const f2 = encodeRpcFrame({ jsonrpc: "2.0", method: "flowsight/indexReady", params: { totalSymbols: 42 } });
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

test("extractFramesFromChunks survives malformed JSON and invalid headers", () => {
  const badHeader = Buffer.from("X-Noise: 1\r\n\r\n", "utf8");
  const badJsonBody = "{not-valid-json";
  const badFrame = Buffer.from(
    `Content-Length: ${Buffer.byteLength(badJsonBody)}\r\n\r\n${badJsonBody}`,
    "utf8"
  );
  const goodFrame = encodeRpcFrame({ jsonrpc: "2.0", id: 9, result: { ok: true } });

  const full = Buffer.concat([badHeader, badFrame, goodFrame]);
  const res = extractFramesFromChunks([full], full.length);
  assert.equal(res.errors.length, 1);
  assert.equal(res.messages.length, 1);
  assert.deepEqual(res.messages[0], { jsonrpc: "2.0", id: 9, result: { ok: true } });
});

test("cursorHelpers recognizes headers and extracts selected identifiers", () => {
  assert.equal(isCppFileOrLanguage("c", "main.c"), true);
  assert.equal(isCppFileOrLanguage("cpp", "driver.hpp"), true);
  assert.equal(isCppFileOrLanguage("objective-c", "uart.h"), true);
  assert.equal(isCppFileOrLanguage("plaintext", "include/board.h"), true);
  assert.equal(isCppFileOrLanguage("plaintext", "README.md"), false);

  assert.equal(pickIdentifierFromSelection(" uart_init "), "uart_init");
  assert.equal(pickIdentifierFromSelection("_HAL_GPIO_Init2"), "_HAL_GPIO_Init2");
  assert.equal(pickIdentifierFromSelection("uart_init(void)"), undefined);
  assert.equal(pickIdentifierFromSelection("   "), undefined);
});
