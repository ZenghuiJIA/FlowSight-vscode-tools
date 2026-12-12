import { ArchLayer, ButterflySliceResponse, FeatureChainResponse, RelationEdgeDto, SymbolNodeDto } from "../types";

function fnv1aHex(raw: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < raw.length; i++) {
    h ^= raw.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(16).padStart(8, "0");
}

function safeId(raw: string): string {
  const prefix = raw.replace(/[^a-zA-Z0-9_]/g, "_").slice(0, 36);
  return `n_${prefix}_${fnv1aHex(raw)}`;
}

function escapeMermaid(text: string): string {
  return text.replace(/"/g, "'").replace(/[\r\n]+/g, " ");
}

function edgeArrow(kind: RelationEdgeDto["kind"]): string {
  switch (kind) {
    case "OPS_TABLE":
    case "ASYNC_CALLBACK":
    case "WEAK_OVERRIDE":
    case "VIRTUAL_DISPATCH":
      return "-.->";
    default:
      return "-->";
  }
}

export function buildButterflyMermaid(slice: ButterflySliceResponse): string {
  const allNodes = new Map<string, SymbolNodeDto>();
  allNodes.set(slice.center.id, slice.center);
  for (const n of slice.upstreamNodes) allNodes.set(n.id, n);
  for (const n of slice.downstreamNodes) allNodes.set(n.id, n);

  const lines: string[] = [
    `# FlowSight Call Graph — \`${slice.center.name}()\``,
    "",
    "```mermaid",
    "flowchart LR",
  ];

  for (const n of allNodes.values()) {
    const id = safeId(n.id);
    const lbl = escapeMermaid(`${n.name}() [${n.layer}${n.stackBytes > 0 ? ` ~${n.stackBytes}B` : ""}]`);
    if (n.id === slice.center.id) {
      lines.push(`    ${id}[["★ ${lbl}"]]`);
    } else {
      lines.push(`    ${id}["${lbl}"]`);
    }
  }

  for (const e of slice.edges) {
    if (!allNodes.has(e.source) || !allNodes.has(e.target)) continue;
    const arrow = edgeArrow(e.kind);
    const lbl = e.label ? `|"${escapeMermaid(e.label)}"|` : "";
    lines.push(`    ${safeId(e.source)} ${arrow}${lbl} ${safeId(e.target)}`);
  }

  lines.push("```");
  return lines.join("\n");
}

export function buildStudioMermaid(chain: FeatureChainResponse): string {
  const layers: ArchLayer[] = ["APP", "CORE", "CALLBACK", "HAL"];
  const lines: string[] = [
    `# FlowSight Architecture Chain — \`${chain.entryName}()\``,
    "",
    `- Domain: \`${chain.domainProfile}\``,
    `- Worst-Case Stack: **${chain.stackMetrics.maxStackBytes}B / ${chain.stackMetrics.budgetStackBytes}B (${chain.stackMetrics.budgetUsagePercent}%)**`,
    "",
    "```mermaid",
    "flowchart TD",
  ];

  for (const ly of layers) {
    const group = chain.nodes.filter((n) => n.layer === ly);
    if (group.length === 0) continue;
    lines.push(`    subgraph ${ly}["${ly} Layer"]`);
    for (const n of group) {
      const lbl = escapeMermaid(`${n.name}() (~${n.stackBytes}B)`);
      lines.push(`        ${safeId(n.id)}["${lbl}"]`);
    }
    lines.push("    end");
  }

  const nodeIds = new Set(chain.nodes.map((n) => n.id));
  for (const e of chain.edges) {
    if (!nodeIds.has(e.source) || !nodeIds.has(e.target)) continue;
    const arrow = edgeArrow(e.kind);
    const lbl = e.label ? `|"${escapeMermaid(e.label)}"|` : "";
    lines.push(`    ${safeId(e.source)} ${arrow}${lbl} ${safeId(e.target)}`);
  }

  lines.push("```");
  return lines.join("\n");
}

export interface SimpleSvgNode {
  id: string;
  x: number;
  y: number;
  width: number;
  height: number;
  title: string;
  subtitle?: string;
  isCenter?: boolean;
  accentColor: string;
}

export interface SimpleSvgEdge {
  sourceId: string;
  targetId: string;
  color: string;
  dashed?: boolean;
  label?: string | null;
}

function escapeXml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

export function buildStandaloneSvg(
  nodes: SimpleSvgNode[],
  edges: SimpleSvgEdge[],
  title: string,
  options?: { theme?: "dark" | "light"; direction?: "LR" | "TB" }
): string {
  const isLight =
    options?.theme === "light" ||
    (options?.theme === undefined &&
      typeof document !== "undefined" &&
      (document.body.classList.contains("vscode-light") ||
        document.body.classList.contains("vscode-high-contrast-light")));
  const bg = isLight ? "#f8fafc" : "#0f172a";
  const nodeBg = isLight ? "#ffffff" : "#1e293b";
  const nodeStroke = isLight ? "#cbd5e1" : "#334155";
  const titleFg = isLight ? "#0369a1" : "#38bdf8";
  const textFg = isLight ? "#0f172a" : "#f1f5f9";
  const centerFg = isLight ? "#0369a1" : "#67e8f9";
  const mutedFg = isLight ? "#64748b" : "#94a3b8";
  const labelFg = isLight ? "#334155" : "#cbd5e1";

  if (nodes.length === 0) {
    return `<svg xmlns="http://www.w3.org/2000/svg" width="400" height="120"><rect width="100%" height="100%" fill="${bg}" /><text x="20" y="60" fill="${mutedFg}" font-family="monospace">Empty Graph</text></svg>`;
  }

  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const n of nodes) {
    minX = Math.min(minX, n.x);
    minY = Math.min(minY, n.y);
    maxX = Math.max(maxX, n.x + n.width);
    maxY = Math.max(maxY, n.y + n.height);
  }

  const pad = 36;
  const headerH = 34;
  const vbW = Math.max(420, Math.round(maxX - minX + pad * 2));
  const vbH = Math.max(220, Math.round(maxY - minY + pad * 2 + headerH));
  const offX = pad - minX;
  const offY = pad + headerH - minY;
  const dir = options?.direction ?? "LR";

  const byId = new Map(nodes.map((n) => [n.id, n]));
  const parts: string[] = [
    `<svg xmlns="http://www.w3.org/2000/svg" width="${vbW}" height="${vbH}" viewBox="0 0 ${vbW} ${vbH}">`,
    `<defs>`,
    `<marker id="fs-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">`,
    `<path d="M 0 1 L 10 5 L 0 9 z" fill="${mutedFg}" />`,
    `</marker>`,
    `</defs>`,
    `<rect width="100%" height="100%" fill="${bg}" />`,
    `<text x="${pad}" y="26" fill="${titleFg}" font-family="ui-monospace, Consolas, monospace" font-size="14" font-weight="700">${escapeXml(title)}</text>`,
  ];

  for (const e of edges) {
    const s = byId.get(e.sourceId);
    const t = byId.get(e.targetId);
    if (!s || !t) continue;
    let d: string;
    let lx: number;
    let ly: number;
    if (dir === "TB") {
      const x1 = s.x + offX + s.width / 2;
      const y1 = s.y + offY + s.height;
      const x2 = t.x + offX + t.width / 2;
      const y2 = t.y + offY;
      const midY = (y1 + y2) / 2;
      d = `M ${x1} ${y1} L ${x1} ${midY} L ${x2} ${midY} L ${x2} ${y2}`;
      lx = (x1 + x2) / 2;
      ly = midY - 4;
    } else {
      const x1 = s.x + offX + s.width;
      const y1 = s.y + offY + s.height / 2;
      const x2 = t.x + offX;
      const y2 = t.y + offY + t.height / 2;
      const midX = (x1 + x2) / 2;
      d = `M ${x1} ${y1} L ${midX} ${y1} L ${midX} ${y2} L ${x2} ${y2}`;
      lx = midX;
      ly = (y1 + y2) / 2 - 4;
    }
    parts.push(
      `<path d="${d}" fill="none" stroke="${e.color}" stroke-width="1.6" ${
        e.dashed ? 'stroke-dasharray="5 4"' : ""
      } marker-end="url(#fs-arrow)" />`
    );
    if (e.label) {
      parts.push(
        `<text x="${lx}" y="${ly}" text-anchor="middle" fill="${labelFg}" font-family="ui-monospace, Consolas, monospace" font-size="9">${escapeXml(
          e.label.slice(0, 28)
        )}</text>`
      );
    }
  }

  for (const n of nodes) {
    const rx = n.x + offX;
    const ry = n.y + offY;
    const stroke = n.isCenter ? titleFg : nodeStroke;
    parts.push(
      `<g>`,
      `<rect x="${rx}" y="${ry}" width="${n.width}" height="${n.height}" rx="6" fill="${nodeBg}" stroke="${stroke}" stroke-width="${
        n.isCenter ? 2 : 1
      }" />`,
      `<rect x="${rx}" y="${ry}" width="4" height="${n.height}" rx="2" fill="${n.accentColor}" />`,
      `<text x="${rx + 12}" y="${ry + (n.subtitle ? 17 : n.height / 2 + 4)}" fill="${
        n.isCenter ? centerFg : textFg
      }" font-family="ui-monospace, Consolas, monospace" font-size="11" font-weight="600">${escapeXml(
        n.title.slice(0, 26)
      )}</text>`
    );
    if (n.subtitle) {
      parts.push(
        `<text x="${rx + 12}" y="${ry + 31}" fill="${mutedFg}" font-family="ui-monospace, Consolas, monospace" font-size="9">${escapeXml(
          n.subtitle.slice(0, 32)
        )}</text>`
      );
    }
    parts.push(`</g>`);
  }

  parts.push(`</svg>`);
  return parts.join("\n");
}
