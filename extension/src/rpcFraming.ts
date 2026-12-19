export interface FrameParseResult {
  messages: unknown[];
  remainder: Buffer;
  errors: string[];
}

/** Maximum single JSON-RPC frame body size (64 MiB) to guard against stream corruption. */
export const MAX_RPC_FRAME_BYTES = 64 * 1024 * 1024;

function findHeaderTerminator(
  buf: Buffer,
  offset: number
): { sepIdx: number; sepLen: number } | null {
  const crlfIdx = buf.indexOf("\r\n\r\n", offset);
  const lfIdx = buf.indexOf("\n\n", offset);
  if (crlfIdx < 0 && lfIdx < 0) {
    return null;
  }
  if (crlfIdx >= 0 && (lfIdx < 0 || crlfIdx <= lfIdx)) {
    return { sepIdx: crlfIdx, sepLen: 4 };
  }
  return { sepIdx: lfIdx, sepLen: 2 };
}

/**
 * Pure incremental Content-Length JSON-RPC frame extractor shared between
 * `DaemonClient` and automated unit tests.
 *
 * Supports standard `\r\n\r\n` and fallback `\n\n` header terminators, bounds frame sizes,
 * and copies trailing remainders so multi-MB concat buffers are never pinned in heap.
 */
export function extractFramesFromChunks(
  chunks: Buffer[],
  totalLen: number,
  maxBodyBytes = MAX_RPC_FRAME_BYTES
): FrameParseResult {
  if (chunks.length === 0 || totalLen === 0) {
    return { messages: [], remainder: Buffer.alloc(0), errors: [] };
  }
  const buf = chunks.length === 1 ? chunks[0] : Buffer.concat(chunks, totalLen);
  const messages: unknown[] = [];
  const errors: string[] = [];
  let offset = 0;

  while (offset < buf.length) {
    const term = findHeaderTerminator(buf, offset);
    if (!term) {
      break;
    }
    const { sepIdx, sepLen } = term;
    const headerStr = buf.subarray(offset, sepIdx).toString("utf8");
    const match = /Content-Length:\s*(-?\d+)/i.exec(headerStr);
    if (!match) {
      offset = sepIdx + sepLen;
      continue;
    }
    const bodyLen = parseInt(match[1], 10);
    const bodyStart = sepIdx + sepLen;
    if (!Number.isFinite(bodyLen) || bodyLen < 0 || bodyLen > maxBodyBytes) {
      errors.push(`Invalid or oversized Content-Length: ${match[1]}`);
      offset = bodyStart;
      continue;
    }
    const totalEnd = bodyStart + bodyLen;
    if (buf.length < totalEnd) {
      break;
    }
    const bodyBytes = buf.subarray(bodyStart, totalEnd);
    offset = totalEnd;

    try {
      messages.push(JSON.parse(bodyBytes.toString("utf8")));
    } catch (err) {
      errors.push(String(err));
    }
  }

  let remainder: Buffer;
  if (offset >= buf.length) {
    remainder = Buffer.alloc(0);
  } else if (offset === 0) {
    remainder = buf;
  } else {
    // Copy slice so large consumed `buf` ArrayBuffers can be garbage-collected immediately
    remainder = Buffer.from(buf.subarray(offset));
  }
  return { messages, remainder, errors };
}

export function encodeRpcFrame(payloadObj: unknown): Buffer {
  const json = JSON.stringify(payloadObj);
  const byteLen = Buffer.byteLength(json, "utf8");
  return Buffer.from(`Content-Length: ${byteLen}\r\n\r\n${json}`, "utf8");
}
