export interface FrameParseResult {
  messages: unknown[];
  remainder: Buffer;
  errors: string[];
}

/**
 * Pure incremental Content-Length JSON-RPC frame extractor shared between
 * `DaemonClient` and automated unit tests.
 */
export function extractFramesFromChunks(chunks: Buffer[], totalLen: number): FrameParseResult {
  if (chunks.length === 0 || totalLen === 0) {
    return { messages: [], remainder: Buffer.alloc(0), errors: [] };
  }
  const buf = chunks.length === 1 ? chunks[0] : Buffer.concat(chunks, totalLen);
  const messages: unknown[] = [];
  const errors: string[] = [];
  let offset = 0;

  while (offset < buf.length) {
    const sepIdx = buf.indexOf("\r\n\r\n", offset);
    if (sepIdx < 0) {
      break;
    }
    const headerStr = buf.subarray(offset, sepIdx).toString("utf8");
    const match = /Content-Length:\s*(\d+)/i.exec(headerStr);
    if (!match) {
      offset = sepIdx + 4;
      continue;
    }
    const bodyLen = parseInt(match[1], 10);
    const bodyStart = sepIdx + 4;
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

  const remainder = offset >= buf.length ? Buffer.alloc(0) : buf.subarray(offset);
  return { messages, remainder, errors };
}

export function encodeRpcFrame(payloadObj: unknown): Buffer {
  const json = JSON.stringify(payloadObj);
  const byteLen = Buffer.byteLength(json, "utf8");
  return Buffer.from(`Content-Length: ${byteLen}\r\n\r\n${json}`, "utf8");
}
