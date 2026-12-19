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

export function buildButterflyMermaid(
  slice: ButterflySliceResponse,
  visibleNodeIds?: Set<string>,
  extraLspNodes?: SymbolNodeDto[],
  overrideEdges?: RelationEdgeDto[]
): string {
  const allNodes = new Map<string, SymbolNodeDto>();
  allNodes.set(slice.center.id, slice.center);
  for (const n of slice.upstreamNodes) {
    if (!visibleNodeIds || visibleNodeIds.has(n.id)) allNodes.set(n.id, n);
  }
  for (const n of slice.downstreamNodes) {
    if (!visibleNodeIds || visibleNodeIds.has(n.id)) allNodes.set(n.id, n);
  }
  for (const n of extraLspNodes ?? []) {
    if (!visibleNodeIds || visibleNodeIds.has(n.id)) allNodes.set(n.id, n);
  }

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

  for (const e of overrideEdges ?? slice.edges) {
    if (!allNodes.has(e.source) || !allNodes.has(e.target)) continue;
    const arrow = edgeArrow(e.kind);
    const lbl = e.label ? `|"${escapeMermaid(e.label)}"|` : "";
    lines.push(`    ${safeId(e.source)} ${arrow}${lbl} ${safeId(e.target)}`);
  }

  lines.push("```");
  return lines.join("\n");
}

export function buildPathMermaid(
  nodes: SymbolNodeDto[],
  edges: RelationEdgeDto[],
  pathNodeIds: string[],
  pathEdgeIds: string[],
  title: string
): string {
  const nodeMap = new Map(nodes.map((n) => [n.id, n]));
  const edgeMap = new Map(edges.map((e) => [e.id, e]));
  const lines: string[] = [
    `# FlowSight Call Path — ${title}`,
    "",
    "```mermaid",
    "flowchart LR",
  ];
  for (const nid of pathNodeIds) {
    const n = nodeMap.get(nid);
    if (!n) continue;
    lines.push(`    ${safeId(n.id)}["${escapeMermaid(`${n.qualifiedName || n.name}() (${n.stackBytes}B)`)}"]`);
  }
  for (const eid of pathEdgeIds) {
    const e = edgeMap.get(eid);
    if (!e) continue;
    const lbl = e.label ? `|"${escapeMermaid(e.label)}"|` : "";
    lines.push(`    ${safeId(e.source)} ${edgeArrow(e.kind)}${lbl} ${safeId(e.target)}`);
  }
  lines.push("```");
  return lines.join("\n");
}

export function buildStudioSequenceMermaid(chain: FeatureChainResponse): string {
  const nodeMap = new Map(chain.nodes.map((n) => [n.id, n]));
  const layers: ArchLayer[] = ["APP", "CORE", "CALLBACK", "HAL"];
  const lines: string[] = [
    `# FlowSight Sequence Diagram — \`${chain.entryName}()\``,
    "",
    "```mermaid",
    "sequenceDiagram",
  ];
  for (const ly of layers) {
    if (chain.nodes.some((n) => n.layer === ly)) {
      lines.push(`    participant ${ly} as ${ly} Layer`);
    }
  }
  const seen = new Set<string>();
  const adj = new Map<string, RelationEdgeDto[]>();
  for (const e of chain.edges) {
    const arr = adj.get(e.source) ?? [];
    arr.push(e);
    adj.set(e.source, arr);
  }
  let steps = 0;
  const walk = (id: string, depth: number) => {
    if (depth > 8 || steps >= 120) return;
    const src = nodeMap.get(id);
    if (!src) return;
    for (const e of adj.get(id) ?? []) {
      if (steps >= 120) return;
      const dst = nodeMap.get(e.target);
      if (!dst) continue;
      const arrow = e.kind === "DIRECT" ? "->>" : "-->>";
      const lbl = escapeMermaid(e.label ? `${dst.name}() [${e.label}]` : `${dst.name}()`);
      lines.push(`    ${src.layer}${arrow}${dst.layer}: ${lbl}`);
      steps += 1;
      const key = `${id}->${e.target}`;
      if (!seen.has(key)) {
        seen.add(key);
        walk(e.target, depth + 1);
      }
    }
  };
  walk(chain.rootSymbolId, 0);
  lines.push("```");
  return lines.join("\n");
}

export async function renderSvgToPngDataUrl(svgString: string, scale = 2): Promise<string> {
  const blob = new Blob([svgString], { type: "image/svg+xml;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  try {
    const img = new Image();
    const loaded = new Promise<HTMLImageElement>((resolve, reject) => {
      img.onload = () => resolve(img);
      img.onerror = (e) => reject(e);
    });
    img.src = url;
    await loaded;
    const w = Math.max(200, img.naturalWidth || 800);
    const h = Math.max(120, img.naturalHeight || 400);
    const canvas = document.createElement("canvas");
    canvas.width = Math.min(8192, Math.round(w * scale));
    canvas.height = Math.min(8192, Math.round(h * scale));
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("Canvas 2D context unavailable");
    ctx.scale(canvas.width / w, canvas.height / h);
    ctx.drawImage(img, 0, 0, w, h);
    return canvas.toDataURL("image/png");
  } finally {
    URL.revokeObjectURL(url);
  }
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

export interface SimpleSvgBand {
  x: number;
  y: number;
  width: number;
  height: number;
  label: string;
}

const LIGHT_THEME_COLOR_MAP: Record<string, string> = {
  "#38bdf8": "#0284c7",
  "#22d3ee": "#0284c7",
  "#34d399": "#059669",
  "#fbbf24": "#d97706",
  "#f59e0b": "#d97706",
  "#c084fc": "#7e22ce",
  "#a78bfa": "#6d28d9",
  "#fb7185": "#e11d48",
  "#2dd4bf": "#0d9488",
  "#818cf8": "#4f46e5",
  "#64748b": "#475569",
};

function adaptColorForSvgTheme(color: string, isLight: boolean): string {
  if (!isLight || !color) return color;
  return LIGHT_THEME_COLOR_MAP[color.toLowerCase()] ?? color;
}

export function buildStandaloneSvg(
  nodes: SimpleSvgNode[],
  edges: SimpleSvgEdge[],
  title: string,
  options?: { theme?: "dark" | "light"; direction?: "LR" | "TB"; bands?: SimpleSvgBand[] }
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
  const bandBg = isLight ? "rgba(15, 23, 42, 0.035)" : "rgba(148, 163, 184, 0.06)";
  const bandPillBg = isLight ? "rgba(15, 23, 42, 0.08)" : "rgba(148, 163, 184, 0.16)";
  const titleFg = isLight ? "#0369a1" : "#38bdf8";
  const textFg = isLight ? "#0f172a" : "#f1f5f9";
  const centerFg = isLight ? "#0369a1" : "#67e8f9";
  const mutedFg = isLight ? "#475569" : "#94a3b8";
  const labelFg = isLight ? "#1e293b" : "#cbd5e1";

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
  const bands = options?.bands ?? [];
  for (const b of bands) {
    minX = Math.min(minX, b.x);
    minY = Math.min(minY, b.y);
    maxX = Math.max(maxX, b.x + b.width);
    maxY = Math.max(maxY, b.y + b.height);
  }

  const pad = 36;
  const headerH = 34;
  const vbW = Math.max(420, Math.round(maxX - minX + pad * 2));
  const vbH = Math.max(220, Math.round(maxY - minY + pad * 2 + headerH));
  const offX = pad - minX;
  const offY = pad + headerH - minY;
  const dir = options?.direction ?? "LR";

  const byId = new Map(nodes.map((n) => [n.id, n]));
  const markerIds = new Map<string, string>();
  const markerDefs: string[] = [];
  const getMarkerId = (color: string) => {
    const key = color || mutedFg;
    const existing = markerIds.get(key);
    if (existing) return existing;
    const mid = `fs-arrow-${markerIds.size}`;
    markerIds.set(key, mid);
    markerDefs.push(
      `<marker id="${mid}" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 1 L 10 5 L 0 9 z" fill="${escapeXml(
        key
      )}" /></marker>`
    );
    return mid;
  };
  for (const e of edges) {
    getMarkerId(adaptColorForSvgTheme(e.color, isLight));
  }
  const parts: string[] = [
    `<svg xmlns="http://www.w3.org/2000/svg" width="${vbW}" height="${vbH}" viewBox="0 0 ${vbW} ${vbH}">`,
    `<defs>`,
    ...markerDefs,
    `</defs>`,
    `<rect width="100%" height="100%" fill="${bg}" />`,
    `<text x="${pad}" y="26" fill="${titleFg}" font-family="ui-monospace, Consolas, monospace" font-size="14" font-weight="700">${escapeXml(title)}</text>`,
  ];

  for (const b of bands) {
    const bx = b.x + offX;
    const by = b.y + offY;
    parts.push(
      `<g>`,
      `<rect x="${bx}" y="${by}" width="${b.width}" height="${b.height}" rx="10" fill="${bandBg}" stroke="${nodeStroke}" stroke-width="1" />`,
      `<rect x="${bx + 10}" y="${by + 8}" width="${Math.min(b.width - 20, Math.max(120, b.label.length * 8.5 + 16))}" height="20" rx="4" fill="${bandPillBg}" />`,
      `<text x="${bx + 18}" y="${by + 21}" fill="${titleFg}" font-family="ui-monospace, Consolas, monospace" font-size="10" font-weight="600">${escapeXml(b.label)}</text>`,
      `</g>`
    );
  }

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
    const strokeColor = adaptColorForSvgTheme(e.color, isLight);
    const mid = getMarkerId(strokeColor);
    parts.push(
      `<path d="${d}" fill="none" stroke="${strokeColor}" stroke-width="1.6" ${
        e.dashed ? 'stroke-dasharray="5 4"' : ""
      } marker-end="url(#${mid})" />`
    );
    if (e.label) {
      parts.push(
        `<text x="${lx}" y="${ly}" text-anchor="middle" fill="${labelFg}" font-family="ui-monospace, Consolas, monospace" font-size="9">${escapeXml(
          e.label.slice(0, 36)
        )}</text>`
      );
    }
  }

  for (const n of nodes) {
    const rx = n.x + offX;
    const ry = n.y + offY;
    const stroke = n.isCenter ? titleFg : nodeStroke;
    const accent = adaptColorForSvgTheme(n.accentColor, isLight);
    const maxTitleChars = Math.max(24, Math.floor((n.width - 20) / 6.8));
    const maxSubChars = Math.max(28, Math.floor((n.width - 20) / 5.6));
    parts.push(
      `<g>`,
      `<rect x="${rx}" y="${ry}" width="${n.width}" height="${n.height}" rx="6" fill="${nodeBg}" stroke="${stroke}" stroke-width="${
        n.isCenter ? 2 : 1
      }" />`,
      `<rect x="${rx}" y="${ry}" width="4" height="${n.height}" rx="2" fill="${accent}" />`,
      `<text x="${rx + 12}" y="${ry + (n.subtitle ? 17 : n.height / 2 + 4)}" fill="${
        n.isCenter ? centerFg : textFg
      }" font-family="ui-monospace, Consolas, monospace" font-size="11" font-weight="600">${escapeXml(
        n.title.slice(0, maxTitleChars)
      )}</text>`
    );
    if (n.subtitle) {
      parts.push(
        `<text x="${rx + 12}" y="${ry + 31}" fill="${mutedFg}" font-family="ui-monospace, Consolas, monospace" font-size="9">${escapeXml(
          n.subtitle.slice(0, maxSubChars)
        )}</text>`
      );
    }
    parts.push(`</g>`);
  }

  parts.push(`</svg>`);
  return parts.join("\n");
}
