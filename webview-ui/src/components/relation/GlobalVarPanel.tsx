import React, { useMemo, useState } from "react";
import { AlertTriangle, ArrowLeft, Database, Lock, Search, Unlock, Zap } from "lucide-react";
import { GlobalVarInspectionDto, SymbolRefDto } from "../../types";
import { postToHost } from "../../vscodeApi";

interface Props {
  info: GlobalVarInspectionDto;
  locked?: boolean;
  canReturnToFunction: boolean;
}

const RefRow: React.FC<{ item: SymbolRefDto; badgeColor: string }> = ({ item, badgeColor }) => (
  <div
    role="button"
    tabIndex={0}
    onClick={() =>
      item.absPath &&
      postToHost({ type: "JUMP_TO_SOURCE", absPath: item.absPath, line: item.lineStart })
    }
    onDoubleClick={() => postToHost({ type: "FOCUS_SYMBOL", symbolId: item.id })}
    onKeyDown={(e) => {
      if (e.key === "Enter" && item.absPath) {
        postToHost({ type: "JUMP_TO_SOURCE", absPath: item.absPath, line: item.lineStart });
      }
    }}
    className="flex cursor-pointer items-center justify-between gap-2 rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] px-2.5 py-1.5 text-[11px] hover:border-cyan-500"
    title="单击跳转源码 · 双击进入该函数关系图"
  >
    <div className="flex min-w-0 items-center gap-1.5">
      {item.isIsr && <Zap className="h-3 w-3 shrink-0 text-[var(--fs-amber-fg)]" />}
      <span className="truncate font-mono font-semibold text-[var(--fs-fg)]">
        {item.qualifiedName || item.name}()
      </span>
      {item.isIsr && (
        <span className="rounded bg-amber-500/20 px-1 text-[9px] font-bold text-[var(--fs-amber-fg)]">
          ISR
        </span>
      )}
      {!item.isIsr && item.isCallback && (
        <span className="rounded bg-purple-500/20 px-1 text-[9px] font-bold text-[var(--fs-purple-fg)]">
          CB
        </span>
      )}
    </div>
    <span className={`shrink-0 font-mono text-[10px] ${badgeColor}`}>
      {item.file}:{item.lineStart}
    </span>
  </div>
);

export const GlobalVarPanel: React.FC<Props> = ({ info, locked = false, canReturnToFunction }) => {
  const [filter, setFilter] = useState("");
  const q = filter.trim().toLowerCase();

  const writers = useMemo(
    () =>
      q
        ? info.writers.filter(
            (w) =>
              w.name.toLowerCase().includes(q) ||
              w.qualifiedName.toLowerCase().includes(q) ||
              w.file.toLowerCase().includes(q)
          )
        : info.writers,
    [info.writers, q]
  );

  const readers = useMemo(
    () =>
      q
        ? info.readers.filter(
            (r) =>
              r.name.toLowerCase().includes(q) ||
              r.qualifiedName.toLowerCase().includes(q) ||
              r.file.toLowerCase().includes(q)
          )
        : info.readers,
    [info.readers, q]
  );

  return (
    <div className="flex h-full w-full flex-col bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-xs">
        <div className="flex items-center gap-2 min-w-0">
          <Database className="h-4 w-4 shrink-0 text-[var(--fs-amber-fg)]" />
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
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => postToHost({ type: "TOGGLE_LOCK" })}
            aria-label={locked ? "解除焦点锁定" : "锁定当前全局变量面板"}
            className={`flex items-center gap-1 rounded border px-2 py-1 text-[10px] ${
              locked
                ? "border-amber-500/60 bg-amber-500/20 text-[var(--fs-amber-fg)] font-semibold"
                : "border-[var(--fs-border)] text-[var(--fs-muted)] hover:border-cyan-500"
            }`}
            title={locked ? "已锁定，点击恢复光标跟随" : "锁定当前全局变量视图"}
          >
            {locked ? <Lock className="h-3 w-3" /> : <Unlock className="h-3 w-3" />}
            {locked ? "已锁定" : "跟随"}
          </button>
          {canReturnToFunction && (
            <button
              type="button"
              onClick={() => postToHost({ type: "RETURN_TO_FUNCTION" })}
              className="flex items-center gap-1 rounded border border-cyan-500/40 bg-cyan-500/15 px-2 py-1 text-[11px] text-[var(--fs-accent-text)] hover:bg-cyan-500/25"
            >
              <ArrowLeft className="h-3 w-3" /> 返回函数调用图
            </button>
          )}
        </div>
      </div>

      <div className="flex-1 overflow-y-auto p-3 space-y-3 text-xs">
        <div
          role="button"
          tabIndex={0}
          onClick={() =>
            info.absPath &&
            postToHost({ type: "JUMP_TO_SOURCE", absPath: info.absPath, line: info.line })
          }
          className="cursor-pointer rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5 hover:border-cyan-500"
          title="点击跳转到变量定义"
        >
          <div className="font-mono text-[11px] text-[var(--fs-fg)]">
            {info.typeStr} <b>{info.name}</b>
          </div>
          <div className="mt-1 font-mono text-[10px] text-[var(--fs-muted)]">
            定义位置: {info.file}:{info.line}
          </div>
        </div>

        {info.hasCrossContextRace && (
          <div className="flex items-start gap-2 rounded-lg border border-red-500/50 bg-red-500/15 p-2.5 text-[11px] text-[var(--fs-danger-fg)]">
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
            <div>
              <div className="font-bold">⚠️ 检测到跨上下文并发/竞态风险</div>
              <div className="mt-0.5 text-[10px] opacity-90">{info.raceSummary}</div>
            </div>
          </div>
        )}

        {(info.writers.length + info.readers.length > 4 || filter) && (
          <div className="relative">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-[var(--fs-muted)]" />
            <input
              type="text"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              placeholder="过滤读写函数名或文件路径..."
              className="w-full rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] py-1 pl-8 pr-2.5 text-[11px] text-[var(--fs-fg)] outline-none focus:border-cyan-500"
            />
          </div>
        )}

        <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-2 font-semibold text-[var(--fs-rose-fg)]">
              ✏️ 写入方 · Writers ({writers.length}
              {q && writers.length !== info.writers.length ? `/${info.writers.length}` : ""})
            </div>
            {writers.length === 0 ? (
              <div className="text-[11px] text-[var(--fs-muted)]">
                {q ? "无匹配写入函数" : "未检测到函数内显式写入"}
              </div>
            ) : (
              <div className="space-y-1.5">
                {writers.map((w) => (
                  <RefRow key={w.id} item={w} badgeColor="text-[var(--fs-rose-fg)]" />
                ))}
              </div>
            )}
          </div>

          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-2 font-semibold text-[var(--fs-emerald-fg)]">
              👁️ 读取方 · Readers ({readers.length}
              {q && readers.length !== info.readers.length ? `/${info.readers.length}` : ""})
            </div>
            {readers.length === 0 ? (
              <div className="text-[11px] text-[var(--fs-muted)]">
                {q ? "无匹配读取函数" : "未检测到函数内显式读取"}
              </div>
            ) : (
              <div className="space-y-1.5">
                {readers.map((r) => (
                  <RefRow key={r.id} item={r} badgeColor="text-[var(--fs-emerald-fg)]" />
                ))}
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
