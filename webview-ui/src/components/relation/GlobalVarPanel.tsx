import React from "react";
import { AlertTriangle, ArrowLeft, Database, Zap } from "lucide-react";
import { GlobalVarInspectionDto, SymbolRefDto } from "../../types";
import { postToHost } from "../../vscodeApi";

interface Props {
  info: GlobalVarInspectionDto;
  canReturnToFunction: boolean;
}

const RefRow: React.FC<{ item: SymbolRefDto; badgeColor: string }> = ({ item, badgeColor }) => (
  <div
    onClick={() =>
      item.absPath &&
      postToHost({ type: "JUMP_TO_SOURCE", absPath: item.absPath, line: item.lineStart })
    }
    onDoubleClick={() => postToHost({ type: "FOCUS_SYMBOL", symbolId: item.id })}
    className="flex cursor-pointer items-center justify-between gap-2 rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] px-2.5 py-1.5 text-[11px] hover:border-cyan-400"
    title="单击跳转源码 · 双击进入该函数关系图"
  >
    <div className="flex min-w-0 items-center gap-1.5">
      {item.isIsr && <Zap className="h-3 w-3 shrink-0 text-amber-400" />}
      <span className="truncate font-mono font-semibold text-[var(--fs-fg)]">{item.name}()</span>
      {item.isIsr && (
        <span className="rounded bg-amber-500/20 px-1 text-[9px] font-bold text-amber-400">
          ISR
        </span>
      )}
      {!item.isIsr && item.isCallback && (
        <span className="rounded bg-purple-500/20 px-1 text-[9px] font-bold text-purple-400">
          CB
        </span>
      )}
    </div>
    <span className={`shrink-0 font-mono text-[10px] ${badgeColor}`}>
      {item.file}:{item.lineStart}
    </span>
  </div>
);

export const GlobalVarPanel: React.FC<Props> = ({ info, canReturnToFunction }) => {
  return (
    <div className="flex h-full w-full flex-col bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      <div className="flex items-center justify-between gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-xs">
        <div className="flex items-center gap-2 min-w-0">
          <Database className="h-4 w-4 shrink-0 text-amber-400" />
          <span className="truncate font-mono font-bold text-[var(--fs-accent-text)]">
            {info.name}
          </span>
          <span className="rounded bg-[var(--fs-chip-bg)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--fs-muted)]">
            {info.bytes} B
          </span>
          {info.isStatic && (
            <span className="rounded border border-[var(--fs-border)] px-1 text-[9px] text-[var(--fs-muted)]">
              static
            </span>
          )}
        </div>
        {canReturnToFunction && (
          <button
            type="button"
            onClick={() => postToHost({ type: "RETURN_TO_FUNCTION" })}
            className="flex items-center gap-1 rounded border border-cyan-400/40 bg-cyan-500/15 px-2 py-1 text-[11px] text-[var(--fs-accent-text)] hover:bg-cyan-500/25"
          >
            <ArrowLeft className="h-3 w-3" /> 返回函数调用图
          </button>
        )}
      </div>

      <div className="flex-1 overflow-y-auto p-3 space-y-3 text-xs">
        <div
          onClick={() =>
            info.absPath &&
            postToHost({ type: "JUMP_TO_SOURCE", absPath: info.absPath, line: info.line })
          }
          className="cursor-pointer rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5 hover:border-cyan-400"
        >
          <div className="font-mono text-[11px] text-[var(--fs-fg)]">
            {info.typeStr} <b>{info.name}</b>
          </div>
          <div className="mt-1 font-mono text-[10px] text-[var(--fs-muted)]">
            定义位置: {info.file}:{info.line}
          </div>
        </div>

        {info.hasCrossContextRace && (
          <div className="flex items-start gap-2 rounded-lg border border-red-500/50 bg-red-500/15 p-2.5 text-[11px] text-red-300">
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-red-400" />
            <div>
              <div className="font-bold">⚠️ 检测到跨上下文并发/竞态风险</div>
              <div className="mt-0.5 text-[10px] opacity-90">{info.raceSummary}</div>
            </div>
          </div>
        )}

        <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-2 font-semibold text-rose-400">
              ✏️ 写入方 · Writers ({info.writers.length})
            </div>
            {info.writers.length === 0 ? (
              <div className="text-[11px] text-[var(--fs-muted)]">未检测到函数内显式写入</div>
            ) : (
              <div className="space-y-1.5">
                {info.writers.map((w) => (
                  <RefRow key={w.id} item={w} badgeColor="text-rose-400" />
                ))}
              </div>
            )}
          </div>

          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-2 font-semibold text-emerald-400">
              👁️ 读取方 · Readers ({info.readers.length})
            </div>
            {info.readers.length === 0 ? (
              <div className="text-[11px] text-[var(--fs-muted)]">未检测到函数内显式读取</div>
            ) : (
              <div className="space-y-1.5">
                {info.readers.map((r) => (
                  <RefRow key={r.id} item={r} badgeColor="text-emerald-400" />
                ))}
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
