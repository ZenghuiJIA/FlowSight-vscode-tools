import React from "react";
import { Handle, Position } from "@xyflow/react";
import { Code2, Cpu, Layers, Minus, Plus, Zap, AlertTriangle } from "lucide-react";
import { ArchLayer, SymbolNodeDto } from "../../types";
import { formatCompactLocation, normalizeSlash } from "../../utils/symbolId";
import { CandidatePicker } from "./CandidatePicker";

export interface ButterflyNodeData extends Record<string, unknown> {
  symbol: SymbolNodeDto;
  role: "UPSTREAM" | "CENTER" | "DOWNSTREAM" | "STUDIO";
  showStack: boolean;
  compact?: boolean;
  nodeWidth?: number;
  accentHex?: string;
  showParamSig?: boolean;
  handleOrientation?: "LR" | "TB";
  isCriticalPath?: boolean;
  isRecursion?: boolean;
  isSearchMatch?: boolean;
  isHoveredPath?: boolean;
  isDimmed?: boolean;
  isExpanded?: boolean;
  snippetExpanded?: boolean;
  onToggleSnippet?: (id: string) => void;
  onExpandNode?: (nodeId: string, dir: "UPSTREAM" | "DOWNSTREAM") => void;
  onCollapseNode?: (nodeId: string, dir: "UPSTREAM" | "DOWNSTREAM") => void;
  onSwitchCandidate?: (id: string) => void;
  onChangeLayer?: (id: string, layer: ArchLayer) => void;
}

const LAYER_BADGE: Record<ArchLayer, { label: string; cls: string }> = {
  APP: { label: "APP", cls: "bg-sky-500/15 text-[var(--fs-sky-fg)] border-sky-500/40" },
  CORE: { label: "CORE", cls: "bg-emerald-500/15 text-[var(--fs-emerald-fg)] border-emerald-500/40" },
  CALLBACK: { label: "CB", cls: "bg-amber-500/15 text-[var(--fs-amber-fg)] border-amber-500/40" },
  HAL: { label: "HAL", cls: "bg-rose-500/15 text-[var(--fs-rose-fg)] border-rose-500/40" },
};

function formatDisplayLabel(symbol: SymbolNodeDto): { qualifierPrefix: string; shortName: string } {
  const qn = symbol.qualifiedName || symbol.name;
  const idx = qn.lastIndexOf("::");
  if (idx > 0) {
    const scopeParts = qn.slice(0, idx).split("::");
    const lastScope = scopeParts[scopeParts.length - 1];
    return { qualifierPrefix: `${lastScope}::`, shortName: symbol.name };
  }
  return { qualifierPrefix: "", shortName: symbol.name };
}

export const ButterflyNode: React.FC<{ data: ButterflyNodeData; selected?: boolean }> = React.memo(({
  data,
  selected,
}) => {
  const {
    symbol,
    role,
    showStack,
    compact,
    isCriticalPath,
    isRecursion,
    isSearchMatch,
    isHoveredPath,
    isDimmed,
    snippetExpanded,
  } = data;
  const badge = LAYER_BADGE[symbol.layer] ?? LAYER_BADGE.CORE;
  const isCenter = role === "CENTER";
  const hasStackWarn = symbol.stackWarnings.length > 0 || symbol.stackBytes >= 256;

  const borderStyle: React.CSSProperties = isSearchMatch
    ? {
        borderColor: "var(--fs-node-match-border)",
        boxShadow: "var(--fs-node-match-shadow)",
      }
    : isHoveredPath
    ? {
        borderColor: "var(--fs-node-hover-border)",
        boxShadow: "var(--fs-node-hover-shadow)",
      }
    : isCriticalPath
    ? {
        borderColor: "var(--fs-node-crit-border)",
        boxShadow: "var(--fs-node-crit-shadow)",
      }
    : isRecursion
    ? {
        borderColor: "var(--fs-node-rec-border)",
        boxShadow: "var(--fs-node-rec-shadow)",
      }
    : isCenter
    ? {
        borderColor: "var(--fs-node-focus-border)",
        boxShadow: "var(--fs-node-focus-shadow)",
      }
    : selected
    ? {
        borderColor: "var(--fs-node-focus-border)",
      }
    : {};

  const normFile = normalizeSlash(symbol.file) || "external";
  const tooltipText = [
    symbol.qualifiedName || symbol.name,
    symbol.signature,
    `${normFile}:${symbol.lineStart}`,
    !symbol.isExternal ? `栈帧: ~${symbol.stackBytes}B` : "",
    symbol.brief,
  ]
    .filter(Boolean)
    .join("\n");

  if (compact) {
    const { qualifierPrefix, shortName } = formatDisplayLabel(symbol);
    const layerStrip =
      symbol.layer === "APP"
        ? "bg-sky-500"
        : symbol.layer === "HAL"
        ? "bg-rose-500"
        : symbol.layer === "CALLBACK"
        ? "bg-amber-500"
        : "bg-emerald-500";
    const paramSummary =
      data.showParamSig && symbol.paramTypeSig && symbol.paramTypeSig.length > 0
        ? symbol.paramTypeSig.join(", ")
        : "";
    const widthPx = data.nodeWidth ?? (isCenter ? 236 : 206);

    return (
      <div
        title={tooltipText}
        style={{ width: `${widthPx}px`, ...borderStyle }}
        className={`group relative flex items-center justify-between gap-1.5 rounded-md border border-[var(--fs-border)] bg-[var(--fs-panel)] pl-2.5 pr-1.5 text-left transition-opacity ${
          paramSummary ? "h-[44px]" : "h-[34px]"
        } ${isDimmed ? "opacity-50" : ""}`}
      >
        <div
          className={`pointer-events-none absolute inset-y-0 left-0 w-1 rounded-l-[5px] ${
            data.accentHex ? "" : layerStrip
          }`}
          style={data.accentHex ? { backgroundColor: data.accentHex } : undefined}
        />
        <Handle type="target" position={Position.Left} className="!h-1.5 !w-1.5 !bg-cyan-500" />
        <Handle type="source" position={Position.Right} className="!h-1.5 !w-1.5 !bg-amber-500" />

        <div className="flex min-w-0 flex-1 flex-col justify-center">
          <div className="flex min-w-0 items-center gap-1">
            {symbol.isIsr && <Zap className="h-3 w-3 shrink-0 text-[var(--fs-amber-fg)]" />}
            {symbol.isExternal && <Cpu className="h-3 w-3 shrink-0 text-[var(--fs-rose-fg)]" />}
            <span
              className={`truncate font-mono text-[11px] font-semibold ${
                isCenter ? "text-[var(--fs-accent-text)]" : "text-[var(--fs-fg)]"
              }`}
            >
              {qualifierPrefix && (
                <span className="font-normal text-[var(--fs-muted)]">{qualifierPrefix}</span>
              )}
              {shortName}()
            </span>
          </div>
          {paramSummary && (
            <div className="truncate font-mono text-[9px] text-[var(--fs-muted)]">
              ({paramSummary})
            </div>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-1">
          {symbol.candidates && symbol.candidates.length > 1 && data.onSwitchCandidate && (
            <CandidatePicker
              candidates={symbol.candidates}
              activeId={symbol.id}
              onSelect={data.onSwitchCandidate}
              compact
            />
          )}
          {showStack && !symbol.isExternal && symbol.stackBytes > 0 && (
            <span
              className={`rounded px-1 font-mono text-[9px] ${
                hasStackWarn
                  ? "bg-red-500/20 text-[var(--fs-danger-fg)] font-semibold"
                  : symbol.stackIsSu
                  ? "bg-emerald-500/15 text-[var(--fs-emerald-fg)]"
                  : "bg-[var(--fs-chip-bg)] text-[var(--fs-muted)]"
              }`}
              title={symbol.stackIsSu ? "经 .su/.htm 编译器栈报告精确校准" : "静态 AST 估算栈帧"}
            >
              {symbol.stackIsSu ? "SU " : ""}
              {symbol.stackBytes}B
            </span>
          )}
          {role === "UPSTREAM" && data.isExpanded && data.onCollapseNode && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                data.onCollapseNode?.(symbol.id, "UPSTREAM");
              }}
              className="flex items-center rounded bg-[var(--fs-chip-bg)] px-1 py-0.5 text-[9px] font-semibold text-[var(--fs-fg)] hover:opacity-80"
              title="收起此节点展开的上游分支"
              aria-label="收起上游分支"
            >
              <Minus className="h-2.5 w-2.5" />
            </button>
          )}
          {role === "UPSTREAM" && symbol.unexpandedIncomingCount > 0 && data.onExpandNode && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                data.onExpandNode?.(symbol.id, "UPSTREAM");
              }}
              className="flex items-center rounded bg-sky-500/20 px-1 py-0.5 text-[9px] font-semibold text-[var(--fs-sky-fg)] hover:bg-sky-500/30"
              title="展开此节点的更多上游调用"
              aria-label="展开上游调用"
            >
              <Plus className="h-2.5 w-2.5" />
              {symbol.unexpandedIncomingCount}
            </button>
          )}
          {role === "DOWNSTREAM" && data.isExpanded && data.onCollapseNode && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                data.onCollapseNode?.(symbol.id, "DOWNSTREAM");
              }}
              className="flex items-center rounded bg-[var(--fs-chip-bg)] px-1 py-0.5 text-[9px] font-semibold text-[var(--fs-fg)] hover:opacity-80"
              title="收起此节点展开的下游分支"
              aria-label="收起下游分支"
            >
              <Minus className="h-2.5 w-2.5" />
            </button>
          )}
          {role === "DOWNSTREAM" && symbol.unexpandedOutgoingCount > 0 && data.onExpandNode && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                data.onExpandNode?.(symbol.id, "DOWNSTREAM");
              }}
              className="flex items-center rounded bg-amber-500/20 px-1 py-0.5 text-[9px] font-semibold text-[var(--fs-amber-fg)] hover:bg-amber-500/30"
              title="展开此节点的更多下游调用"
              aria-label="展开下游调用"
            >
              <Plus className="h-2.5 w-2.5" />
              {symbol.unexpandedOutgoingCount}
            </button>
          )}
        </div>
      </div>
    );
  }

  const { qualifierPrefix, shortName } = formatDisplayLabel(symbol);
  const isVertical = data.handleOrientation === "TB";

  return (
    <div
      style={borderStyle}
      className={`group relative rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-left transition-opacity ${
        isDimmed ? "opacity-55" : ""
      } ${isCenter ? "min-w-[260px] max-w-[305px]" : "min-w-[220px] max-w-[270px]"}`}
    >
      <Handle
        type="target"
        position={isVertical ? Position.Top : Position.Left}
        className="!h-2 !w-2 !bg-cyan-500"
      />
      <Handle
        type="source"
        position={isVertical ? Position.Bottom : Position.Right}
        className="!h-2 !w-2 !bg-amber-500"
      />

      <div className="flex items-center justify-between gap-1.5">
        <div className="flex min-w-0 items-center gap-1.5">
          {symbol.isIsr && <Zap className="h-3.5 w-3.5 shrink-0 text-[var(--fs-amber-fg)]" />}
          {symbol.isExternal && <Cpu className="h-3.5 w-3.5 shrink-0 text-[var(--fs-rose-fg)]" />}
          <span
            className={`truncate font-mono text-xs font-semibold ${
              isCenter ? "text-[var(--fs-accent-text)]" : "text-[var(--fs-fg)]"
            }`}
            title={tooltipText}
          >
            {qualifierPrefix && (
              <span className="font-normal text-[var(--fs-muted)]">{qualifierPrefix}</span>
            )}
            {shortName}()
          </span>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          <span className={`rounded border px-1 py-0.5 text-[9px] font-bold ${badge.cls}`}>
            {badge.label}
          </span>
          {showStack && !symbol.isExternal && (
            <span
              className={`rounded px-1 py-0.5 font-mono text-[9px] font-semibold ${
                hasStackWarn
                  ? "bg-red-500/20 text-[var(--fs-danger-fg)] border border-red-500/40"
                  : "bg-[var(--fs-chip-bg)] text-[var(--fs-muted)]"
              }`}
              title={symbol.stackWarnings.join("; ") || `栈帧 ${symbol.stackBytes} Bytes`}
            >
              {hasStackWarn && <AlertTriangle className="mr-0.5 inline h-2.5 w-2.5" />}
              {symbol.stackBytes}B
            </span>
          )}
        </div>
      </div>

      <div className="mt-1 flex items-center justify-between gap-2 text-[10px] text-[var(--fs-muted)]">
        <span className="truncate font-mono" title={`${normFile}:${symbol.lineStart}`}>
          {formatCompactLocation(normFile, symbol.lineStart, 28)}
        </span>

        <div className="flex shrink-0 items-center gap-1">
          {symbol.snippet && data.onToggleSnippet && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                data.onToggleSnippet?.(symbol.id);
              }}
              className="rounded border border-[var(--fs-border)] px-1 py-0.5 text-[9px] hover:border-cyan-500 hover:text-[var(--fs-accent-text)]"
              title="展开/收起核心代码切片"
            >
              <Code2 className="inline h-2.5 w-2.5" />
            </button>
          )}
          {role === "UPSTREAM" && data.isExpanded && data.onCollapseNode && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                data.onCollapseNode?.(symbol.id, "UPSTREAM");
              }}
              className="flex items-center rounded bg-[var(--fs-chip-bg)] px-1 py-0.5 text-[9px] font-semibold text-[var(--fs-fg)] hover:opacity-80"
              title="收起此节点展开的上游分支"
              aria-label="收起上游分支"
            >
              <Minus className="h-2.5 w-2.5" />
            </button>
          )}
          {role === "UPSTREAM" && symbol.unexpandedIncomingCount > 0 && data.onExpandNode && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                data.onExpandNode?.(symbol.id, "UPSTREAM");
              }}
              className="flex items-center rounded bg-sky-500/20 px-1 py-0.5 text-[9px] font-semibold text-[var(--fs-sky-fg)] hover:bg-sky-500/30"
              title="展开此节点的更多上游调用"
              aria-label="展开上游调用"
            >
              <Plus className="h-2.5 w-2.5" />
              {symbol.unexpandedIncomingCount}
            </button>
          )}
          {role === "DOWNSTREAM" && data.isExpanded && data.onCollapseNode && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                data.onCollapseNode?.(symbol.id, "DOWNSTREAM");
              }}
              className="flex items-center rounded bg-[var(--fs-chip-bg)] px-1 py-0.5 text-[9px] font-semibold text-[var(--fs-fg)] hover:opacity-80"
              title="收起此节点展开的下游分支"
              aria-label="收起下游分支"
            >
              <Minus className="h-2.5 w-2.5" />
            </button>
          )}
          {role === "DOWNSTREAM" && symbol.unexpandedOutgoingCount > 0 && data.onExpandNode && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                data.onExpandNode?.(symbol.id, "DOWNSTREAM");
              }}
              className="flex items-center rounded bg-amber-500/20 px-1 py-0.5 text-[9px] font-semibold text-[var(--fs-amber-fg)] hover:bg-amber-500/30"
              title="展开此节点的更多下游调用"
              aria-label="展开下游调用"
            >
              <Plus className="h-2.5 w-2.5" />
              {symbol.unexpandedOutgoingCount}
            </button>
          )}
        </div>
      </div>

      {symbol.candidates && symbol.candidates.length > 1 && data.onSwitchCandidate && (
        <div className="mt-1.5" onClick={(e) => e.stopPropagation()}>
          <CandidatePicker
            candidates={symbol.candidates}
            activeId={symbol.id}
            onSelect={data.onSwitchCandidate}
          />
        </div>
      )}

      {role === "STUDIO" && data.onChangeLayer && !symbol.isExternal && (
        <div className="mt-1.5 flex items-center gap-1 text-[9px]" onClick={(e) => e.stopPropagation()}>
          <Layers className="h-2.5 w-2.5 text-[var(--fs-muted)]" />
          {(["APP", "CORE", "CALLBACK", "HAL"] as ArchLayer[]).map((ly) => (
            <button
              key={ly}
              type="button"
              onClick={() => data.onChangeLayer?.(symbol.id, ly)}
              className={`rounded border px-1 py-0.2 ${
                symbol.layer === ly
                  ? "border-cyan-500 bg-cyan-500/20 font-bold text-[var(--fs-accent-text)]"
                  : "border-transparent text-[var(--fs-muted)] hover:border-[var(--fs-border)]"
              }`}
            >
              {ly === "CALLBACK" ? "CB" : ly}
            </button>
          ))}
        </div>
      )}

      {snippetExpanded && symbol.snippet && (
        <pre className="mt-2 max-h-40 overflow-auto rounded border border-[var(--fs-border)] bg-[var(--fs-code-bg)] p-1.5 font-mono text-[9px] leading-tight text-[var(--fs-code-fg)]">
          {symbol.snippet}
        </pre>
      )}
    </div>
  );
});
