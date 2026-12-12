import React, { useMemo, useState } from "react";
import { ArrowLeft, Box, Code2, ExternalLink, GitFork, Layers, Lock, Search, Unlock } from "lucide-react";
import { TypeLayoutDto } from "../../types";
import { postToHost } from "../../vscodeApi";

interface Props {
  info: TypeLayoutDto;
  locked?: boolean;
  canReturnToFunction: boolean;
}

const FIELD_COLORS = [
  "bg-sky-500/80",
  "bg-emerald-500/80",
  "bg-amber-500/80",
  "bg-purple-500/80",
  "bg-cyan-500/80",
  "bg-rose-500/80",
];

export const TypeLayoutPanel: React.FC<Props> = ({ info, locked = false, canReturnToFunction }) => {
  const [filter, setFilter] = useState("");
  const q = filter.trim().toLowerCase();

  const fieldPad = info.fields.reduce((acc, f) => acc + f.paddingBeforeBytes, 0);
  const totalPad = fieldPad + info.tailPaddingBytes;
  const totalBytes = Math.max(1, info.totalBytes);

  const filteredFields = useMemo(
    () =>
      q
        ? info.fields.filter(
            (f) => f.name.toLowerCase().includes(q) || f.typeStr.toLowerCase().includes(q)
          )
        : info.fields,
    [info.fields, q]
  );

  const filteredMethods = useMemo(
    () =>
      q
        ? (info.methods ?? []).filter(
            (m) => m.name.toLowerCase().includes(q) || m.signature.toLowerCase().includes(q)
          )
        : info.methods ?? [],
    [info.methods, q]
  );

  const filteredUsedBy = useMemo(
    () =>
      q
        ? info.usedBy.filter(
            (u) => u.name.toLowerCase().includes(q) || u.file.toLowerCase().includes(q)
          )
        : info.usedBy,
    [info.usedBy, q]
  );

  return (
    <div className="flex h-full w-full flex-col bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-xs">
        <div className="flex items-center gap-2 min-w-0">
          <Box className="h-4 w-4 shrink-0 text-[var(--fs-accent-text)]" />
          <span className="rounded bg-[var(--fs-chip-bg)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--fs-muted)]">
            {info.kind}
          </span>
          <span className="truncate font-mono font-bold text-[var(--fs-accent-text)]">
            {info.name}
          </span>
          <span className="rounded bg-cyan-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-[var(--fs-accent-text)]">
            sizeof = {info.totalBytes} B
          </span>
          {info.isPacked && (
            <span className="rounded bg-amber-500/20 px-1.5 py-0.5 font-mono text-[9px] font-semibold text-[var(--fs-amber-fg)]">
              packed
            </span>
          )}
        </div>
        <div className="flex items-center gap-1.5">
          {info.absPath && (
            <button
              type="button"
              onClick={() =>
                postToHost({
                  type: "JUMP_TO_SOURCE",
                  absPath: info.absPath!,
                  line: info.line || 1,
                })
              }
              className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] text-[var(--fs-fg)] hover:border-cyan-500"
              title={`跳转到定义: ${info.file || ""}:${info.line || 1}`}
            >
              <ExternalLink className="h-3 w-3" /> 定义处
            </button>
          )}
          <button
            type="button"
            onClick={() => postToHost({ type: "TOGGLE_LOCK" })}
            aria-label={locked ? "解除锁定" : "锁定当前结构体视图"}
            className={`flex items-center gap-1 rounded border px-2 py-1 text-[10px] ${
              locked
                ? "border-amber-500/60 bg-amber-500/20 text-[var(--fs-amber-fg)] font-semibold"
                : "border-[var(--fs-border)] text-[var(--fs-muted)] hover:border-cyan-500"
            }`}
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
        {info.file && (
          <div className="flex items-center justify-between font-mono text-[10px] text-[var(--fs-muted)]">
            <span>
              定义位置: {info.file}:{info.line || 1}
            </span>
          </div>
        )}

        {/* Summary Metrics */}
        <div className="grid grid-cols-3 gap-2">
          <div className="rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2">
            <div className="text-[10px] text-[var(--fs-muted)]">总大小 ({info.archBits}-bit)</div>
            <div className="font-mono text-sm font-bold text-[var(--fs-accent-text)]">
              {info.totalBytes} Bytes
            </div>
          </div>
          <div className="rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2">
            <div className="text-[10px] text-[var(--fs-muted)]">自然对齐</div>
            <div className="font-mono text-sm font-bold">{info.alignBytes} B</div>
          </div>
          <div className="rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2">
            <div className="text-[10px] text-[var(--fs-muted)]">填充字节 (Padding)</div>
            <div
              className={`font-mono text-sm font-bold ${
                totalPad > 0 ? "text-[var(--fs-amber-fg)]" : "text-[var(--fs-emerald-fg)]"
              }`}
            >
              {totalPad} B ({Math.round((totalPad / totalBytes) * 100)}%)
            </div>
          </div>
        </div>

        {(info.fields.length + (info.methods?.length ?? 0) + info.usedBy.length > 6 || filter) && (
          <div className="relative">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-[var(--fs-muted)]" />
            <input
              type="text"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              placeholder="搜索字段、成员方法或引用函数..."
              className="w-full rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] py-1 pl-8 pr-2.5 text-[11px] text-[var(--fs-fg)] outline-none focus:border-cyan-500"
            />
          </div>
        )}

        {/* Visual Byte Layout Bar (strict proportional widths — no clipping on 35+ fields) */}
        {info.fields.length > 0 && info.kind !== "union" && (
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-1.5 flex items-center justify-between text-[11px] font-semibold">
              <span className="flex items-center gap-1">
                <Layers className="h-3.5 w-3.5 text-[var(--fs-accent-text)]" /> 内存字节分布条 (0 ~ {info.totalBytes}B)
              </span>
              <span className="text-[10px] font-normal text-[var(--fs-muted)]">灰色段为对齐填充</span>
            </div>
            <div className="overflow-x-auto">
              <div
                className="flex h-6 overflow-hidden rounded border border-[var(--fs-border)] bg-[var(--fs-bg)]"
                style={{
                  minWidth: info.fields.length > 24 ? `${info.fields.length * 14}px` : "100%",
                }}
              >
                {info.fields.map((f, idx) => (
                  <React.Fragment key={`${f.name}_${idx}`}>
                    {f.paddingBeforeBytes > 0 && (
                      <div
                        style={{ flexGrow: f.paddingBeforeBytes, flexBasis: 0 }}
                        title={`对齐填充: ${f.paddingBeforeBytes}B (位于 ${f.name} 之前)`}
                        className="h-full min-w-[2px] border-r border-black/20 bg-slate-500/40"
                      />
                    )}
                    {f.sizeBytes > 0 && (
                      <div
                        style={{ flexGrow: f.sizeBytes, flexBasis: 0 }}
                        title={`+${f.offsetBytes}..+${f.offsetBytes + f.sizeBytes} (${f.sizeBytes}B): ${f.typeStr} ${f.name}`}
                        className={`flex h-full min-w-[3px] items-center justify-center truncate border-r border-black/20 px-0.5 font-mono text-[9px] font-semibold text-white ${
                          FIELD_COLORS[idx % FIELD_COLORS.length]
                        }`}
                      >
                        {f.sizeBytes / totalBytes >= 0.1 ? f.name : ""}
                      </div>
                    )}
                  </React.Fragment>
                ))}
                {info.tailPaddingBytes > 0 && (
                  <div
                    style={{ flexGrow: info.tailPaddingBytes, flexBasis: 0 }}
                    title={`尾部对齐填充: ${info.tailPaddingBytes}B`}
                    className="h-full min-w-[2px] bg-slate-500/40"
                  />
                )}
              </div>
            </div>
          </div>
        )}

        {/* Field Offset Table */}
        {info.fields.length > 0 && (
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-1.5 font-semibold text-[11px]">
              字段偏移明细 ({filteredFields.length}
              {q && filteredFields.length !== info.fields.length ? `/${info.fields.length}` : ""})
            </div>
            <div className="overflow-x-auto">
              <table className="w-full text-left font-mono text-[10px]">
                <thead>
                  <tr className="border-b border-[var(--fs-border)] text-[var(--fs-muted)]">
                    <th className="py-1 pr-2">Offset</th>
                    <th className="py-1 pr-2">Size</th>
                    <th className="py-1 pr-2">Pad</th>
                    <th className="py-1 pr-2">Type</th>
                    <th className="py-1">Field</th>
                  </tr>
                </thead>
                <tbody>
                  {filteredFields.map((f, idx) => (
                    <tr key={`${f.name}_${idx}`} className="border-b border-[var(--fs-border)]/50">
                      <td className="py-1 pr-2 text-[var(--fs-accent-text)]">+{f.offsetBytes}</td>
                      <td className="py-1 pr-2">{f.sizeBytes > 0 ? `${f.sizeBytes}B` : "bit"}</td>
                      <td className="py-1 pr-2 text-[var(--fs-amber-fg)]">
                        {f.paddingBeforeBytes > 0 ? `+${f.paddingBeforeBytes}B` : "-"}
                      </td>
                      <td className="py-1 pr-2 text-[var(--fs-muted)]">{f.typeStr}</td>
                      <td className="py-1 font-semibold">
                        {f.name}
                        {f.isFnPtr && (
                          <span className="ml-1 rounded bg-amber-500/20 px-1 text-[9px] text-[var(--fs-amber-fg)]">
                            fn*
                          </span>
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        )}

        {/* C++ / Qt Member Methods */}
        {filteredMethods.length > 0 && (
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-1.5 flex items-center gap-1 font-semibold text-[11px]">
              <Code2 className="h-3.5 w-3.5 text-[var(--fs-sky-fg)]" /> 成员方法 ({filteredMethods.length})
            </div>
            <div className="space-y-1 max-h-48 overflow-y-auto">
              {filteredMethods.map((m, idx) => (
                <div
                  key={`${m.qualifiedName}_${m.lineStart}_${idx}`}
                  role="button"
                  tabIndex={0}
                  onClick={() => {
                    if (info.absPath) {
                      postToHost({ type: "JUMP_TO_SOURCE", absPath: info.absPath, line: m.lineStart });
                    }
                  }}
                  className="flex cursor-pointer items-center justify-between gap-2 rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] px-2 py-1 font-mono text-[10px] hover:border-cyan-500"
                  title={m.signature}
                >
                  <span className="truncate font-semibold">{m.name}({m.paramTypeSig.join(", ")})</span>
                  <div className="flex shrink-0 items-center gap-1 text-[9px]">
                    {m.isPureVirtual && (
                      <span className="rounded bg-rose-500/20 px-1 text-[var(--fs-rose-fg)]">=0</span>
                    )}
                    {!m.isPureVirtual && m.isVirtual && (
                      <span className="rounded bg-emerald-500/20 px-1 text-[var(--fs-emerald-fg)]">virtual</span>
                    )}
                    {m.isOverride && (
                      <span className="rounded bg-sky-500/20 px-1 text-[var(--fs-sky-fg)]">override</span>
                    )}
                    {m.isSignal && (
                      <span className="rounded bg-amber-500/20 px-1 text-[var(--fs-amber-fg)]">signal</span>
                    )}
                    {m.isSlot && (
                      <span className="rounded bg-purple-500/20 px-1 text-[var(--fs-purple-fg)]">slot</span>
                    )}
                    <span className="text-[var(--fs-muted)]">:{m.lineStart}</span>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}

        {/* Inheritance Hierarchy */}
        {(info.baseClasses.length > 0 || info.derivedClasses.length > 0) && (
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5 space-y-1.5">
            <div className="flex items-center gap-1 font-semibold text-[11px]">
              <GitFork className="h-3.5 w-3.5 text-[var(--fs-emerald-fg)]" /> 类继承层次
            </div>
            {info.baseClasses.length > 0 && (
              <div className="flex flex-wrap items-center gap-1 text-[10px]">
                <span className="text-[var(--fs-muted)]">基类:</span>
                {info.baseClasses.map((b) => (
                  <button
                    key={b}
                    type="button"
                    onClick={() => postToHost({ type: "INSPECT_TYPE", name: b })}
                    className="rounded border border-sky-500/40 bg-sky-500/15 px-1.5 py-0.5 font-mono text-[var(--fs-sky-fg)] hover:bg-sky-500/25"
                  >
                    {b}
                  </button>
                ))}
              </div>
            )}
            {info.derivedClasses.length > 0 && (
              <div className="flex flex-wrap items-center gap-1 text-[10px]">
                <span className="text-[var(--fs-muted)]">派生类:</span>
                {info.derivedClasses.map((d) => (
                  <button
                    key={d}
                    type="button"
                    onClick={() => postToHost({ type: "INSPECT_TYPE", name: d })}
                    className="rounded border border-emerald-500/40 bg-emerald-500/15 px-1.5 py-0.5 font-mono text-[var(--fs-emerald-fg)] hover:bg-emerald-500/25"
                  >
                    {d}
                  </button>
                ))}
              </div>
            )}
          </div>
        )}

        {/* Used By Functions */}
        {info.usedBy.length > 0 && (
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-1.5 font-semibold text-[11px]">
              引用此类型的函数 ({filteredUsedBy.length}
              {q && filteredUsedBy.length !== info.usedBy.length ? `/${info.usedBy.length}` : ""})
            </div>
            <div className="flex flex-wrap gap-1.5">
              {filteredUsedBy.map((u) => (
                <button
                  key={u.id}
                  type="button"
                  onClick={() =>
                    u.absPath &&
                    postToHost({ type: "JUMP_TO_SOURCE", absPath: u.absPath, line: u.lineStart })
                  }
                  onDoubleClick={() => postToHost({ type: "FOCUS_SYMBOL", symbolId: u.id })}
                  className="rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] px-2 py-0.5 font-mono text-[10px] hover:border-cyan-500"
                  title={`${u.file}:${u.lineStart} (单击跳源码 · 双击设焦点)`}
                >
                  {u.qualifiedName || u.name}()
                </button>
              ))}
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
