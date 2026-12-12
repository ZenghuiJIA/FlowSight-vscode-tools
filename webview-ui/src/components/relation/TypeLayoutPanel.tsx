import React from "react";
import { ArrowLeft, Box, GitFork, Layers } from "lucide-react";
import { TypeLayoutDto } from "../../types";
import { postToHost } from "../../vscodeApi";

interface Props {
  info: TypeLayoutDto;
  canReturnToFunction: boolean;
}

const FIELD_COLORS = [
  "bg-sky-500/75",
  "bg-emerald-500/75",
  "bg-amber-500/75",
  "bg-purple-500/75",
  "bg-cyan-500/75",
  "bg-rose-500/75",
];

export const TypeLayoutPanel: React.FC<Props> = ({ info, canReturnToFunction }) => {
  const fieldPad = info.fields.reduce((acc, f) => acc + f.paddingBeforeBytes, 0);
  const totalPad = fieldPad + info.tailPaddingBytes;
  const totalBytes = Math.max(1, info.totalBytes);

  return (
    <div className="flex h-full w-full flex-col bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      <div className="flex items-center justify-between gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-xs">
        <div className="flex items-center gap-2 min-w-0">
          <Box className="h-4 w-4 shrink-0 text-cyan-400" />
          <span className="rounded bg-[var(--fs-chip-bg)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--fs-muted)]">
            {info.kind}
          </span>
          <span className="truncate font-mono font-bold text-[var(--fs-accent-text)]">
            {info.name}
          </span>
          <span className="rounded bg-cyan-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-cyan-400">
            sizeof = {info.totalBytes} B
          </span>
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
                totalPad > 0 ? "text-amber-400" : "text-emerald-400"
              }`}
            >
              {totalPad} B ({Math.round((totalPad / totalBytes) * 100)}%)
            </div>
          </div>
        </div>

        {/* Visual Byte Layout Bar */}
        {info.fields.length > 0 && info.kind !== "union" && (
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-1.5 flex items-center justify-between text-[11px] font-semibold">
              <span className="flex items-center gap-1">
                <Layers className="h-3.5 w-3.5 text-cyan-400" /> 内存字节分布条 (0 ~ {info.totalBytes}B)
              </span>
              <span className="text-[10px] font-normal text-[var(--fs-muted)]">灰色段为对齐填充</span>
            </div>
            <div className="flex h-6 w-full overflow-hidden rounded border border-[var(--fs-border)] bg-[var(--fs-bg)]">
              {info.fields.map((f, idx) => (
                <React.Fragment key={`${f.name}_${idx}`}>
                  {f.paddingBeforeBytes > 0 && (
                    <div
                      style={{ width: `${Math.max(2, (f.paddingBeforeBytes / totalBytes) * 100)}%` }}
                      title={`对齐填充: ${f.paddingBeforeBytes}B (位于 ${f.name} 之前)`}
                      className="h-full border-r border-black/20 bg-slate-500/35"
                    />
                  )}
                  <div
                    style={{ width: `${Math.max(3, (f.sizeBytes / totalBytes) * 100)}%` }}
                    title={`+${f.offsetBytes}..+${f.offsetBytes + f.sizeBytes} (${f.sizeBytes}B): ${f.typeStr} ${f.name}`}
                    className={`flex h-full items-center justify-center truncate border-r border-black/20 px-1 font-mono text-[9px] font-semibold text-white ${
                      FIELD_COLORS[idx % FIELD_COLORS.length]
                    }`}
                  >
                    {f.sizeBytes / totalBytes >= 0.12 ? f.name : ""}
                  </div>
                </React.Fragment>
              ))}
              {info.tailPaddingBytes > 0 && (
                <div
                  style={{ width: `${Math.max(2, (info.tailPaddingBytes / totalBytes) * 100)}%` }}
                  title={`尾部对齐填充: ${info.tailPaddingBytes}B`}
                  className="h-full bg-slate-500/35"
                />
              )}
            </div>
          </div>
        )}

        {/* Field Offset Table */}
        {info.fields.length > 0 && (
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-1.5 font-semibold text-[11px]">字段偏移明细 ({info.fields.length})</div>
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
                  {info.fields.map((f, idx) => (
                    <tr key={`${f.name}_${idx}`} className="border-b border-[var(--fs-border)]/50">
                      <td className="py-1 pr-2 text-cyan-400">+{f.offsetBytes}</td>
                      <td className="py-1 pr-2">{f.sizeBytes}B</td>
                      <td className="py-1 pr-2 text-amber-400">
                        {f.paddingBeforeBytes > 0 ? `+${f.paddingBeforeBytes}B` : "-"}
                      </td>
                      <td className="py-1 pr-2 text-[var(--fs-muted)]">{f.typeStr}</td>
                      <td className="py-1 font-semibold">
                        {f.name}
                        {f.isFnPtr && (
                          <span className="ml-1 rounded bg-amber-500/20 px-1 text-[9px] text-amber-400">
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

        {/* Inheritance Hierarchy */}
        {(info.baseClasses.length > 0 || info.derivedClasses.length > 0) && (
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5 space-y-1.5">
            <div className="flex items-center gap-1 font-semibold text-[11px]">
              <GitFork className="h-3.5 w-3.5 text-emerald-400" /> 类继承层次
            </div>
            {info.baseClasses.length > 0 && (
              <div className="flex flex-wrap items-center gap-1 text-[10px]">
                <span className="text-[var(--fs-muted)]">基类:</span>
                {info.baseClasses.map((b) => (
                  <button
                    key={b}
                    type="button"
                    onClick={() => postToHost({ type: "INSPECT_TYPE", name: b })}
                    className="rounded border border-sky-400/40 bg-sky-500/15 px-1.5 py-0.5 font-mono text-sky-400 hover:bg-sky-500/25"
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
                    className="rounded border border-emerald-400/40 bg-emerald-500/15 px-1.5 py-0.5 font-mono text-emerald-400 hover:bg-emerald-500/25"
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
              引用此类型的函数 ({info.usedBy.length})
            </div>
            <div className="flex flex-wrap gap-1.5">
              {info.usedBy.map((u) => (
                <button
                  key={u.id}
                  type="button"
                  onClick={() =>
                    u.absPath &&
                    postToHost({ type: "JUMP_TO_SOURCE", absPath: u.absPath, line: u.lineStart })
                  }
                  onDoubleClick={() => postToHost({ type: "FOCUS_SYMBOL", symbolId: u.id })}
                  className="rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] px-2 py-0.5 font-mono text-[10px] hover:border-cyan-400"
                >
                  {u.name}()
                </button>
              ))}
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
