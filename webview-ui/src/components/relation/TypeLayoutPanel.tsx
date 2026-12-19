import React, { useEffect, useMemo, useState } from "react";
import {
  ArrowLeft,
  Box,
  ChevronLeft,
  ChevronRight,
  ClipboardCopy,
  Code2,
  ExternalLink,
  GitFork,
  Layers,
  Lock,
  Search,
  Sparkles,
  Unlock,
} from "lucide-react";
import { TypeFieldLayoutDto, TypeLayoutDto } from "../../types";
import { postToHost } from "../../vscodeApi";
import {
  formatCompactLocation,
  formatShortcutHint,
  normalizeSlash,
} from "../../utils/symbolId";

interface Props {
  info: TypeLayoutDto;
  locked?: boolean;
  canGoBack?: boolean;
  canGoForward?: boolean;
  returnLabel?: string;
  canReturnToFunction: boolean;
}

const FIELD_COLORS = [
  "bg-sky-600",
  "bg-emerald-600",
  "bg-amber-600",
  "bg-purple-600",
  "bg-cyan-700",
  "bg-rose-600",
];

const PRIMITIVE_TYPES = new Set([
  "void",
  "char",
  "unsigned char",
  "signed char",
  "short",
  "unsigned short",
  "int",
  "unsigned int",
  "unsigned",
  "long",
  "unsigned long",
  "long long",
  "unsigned long long",
  "float",
  "double",
  "long double",
  "bool",
  "_Bool",
  "wchar_t",
  "uint8_t",
  "int8_t",
  "uint16_t",
  "int16_t",
  "uint32_t",
  "int32_t",
  "uint64_t",
  "int64_t",
  "size_t",
  "ssize_t",
  "uintptr_t",
  "intptr_t",
  "ptrdiff_t",
  "u8",
  "u16",
  "u32",
  "u64",
  "s8",
  "s16",
  "s32",
  "s64",
  "BYTE",
  "WORD",
  "DWORD",
  "QWORD",
]);

function drillableFieldType(f: TypeFieldLayoutDto): string | null {
  const base = (f.baseType || f.typeStr.replace(/[*[\]:].*$/, "")).trim();
  if (!base || PRIMITIVE_TYPES.has(base)) return null;
  return base;
}

export const TypeLayoutPanel: React.FC<Props> = ({
  info,
  locked = false,
  canGoBack = false,
  canGoForward = false,
  returnLabel = "返回函数调用图",
  canReturnToFunction,
}) => {
  const [filter, setFilter] = useState("");
  const [hoveredFieldIdx, setHoveredFieldIdx] = useState<number | null>(null);
  useEffect(() => {
    setFilter("");
    setHoveredFieldIdx(null);
  }, [info.name]);
  const q = filter.trim().toLowerCase();

  const fieldPad = info.fields.reduce((acc, f) => acc + f.paddingBeforeBytes, 0);
  const totalPad = fieldPad + info.tailPaddingBytes;
  const totalBytes = Math.max(1, info.totalBytes);
  const savableBytes =
    info.optimizedTotalBytes && info.optimizedTotalBytes < info.totalBytes
      ? info.totalBytes - info.optimizedTotalBytes
      : 0;

  // Group packed bitfields sharing the same storage unit for clear visual bar tooltips
  const bitfieldGroupsByOffset = useMemo(() => {
    const map = new Map<number, TypeFieldLayoutDto[]>();
    for (const f of info.fields) {
      if (f.bitfieldBits !== undefined && f.bitfieldBits !== null) {
        const arr = map.get(f.offsetBytes) ?? [];
        arr.push(f);
        map.set(f.offsetBytes, arr);
      }
    }
    return map;
  }, [info.fields]);

  const filteredFields = useMemo(
    () =>
      info.fields
        .map((f, origIdx) => ({ f, origIdx }))
        .filter(
          ({ f }) =>
            !q || f.name.toLowerCase().includes(q) || f.typeStr.toLowerCase().includes(q)
        ),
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

  const usedByTotal = info.usedByTotal && info.usedByTotal > info.usedBy.length ? info.usedByTotal : info.usedBy.length;

  return (
    <div className="flex h-full w-full flex-col bg-[var(--fs-bg)] text-[var(--fs-fg)]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-xs">
        <div className="flex min-w-0 items-center gap-1.5">
          <div className="flex items-center gap-0.5 mr-1">
            <button
              type="button"
              disabled={!canGoBack}
              onClick={() => postToHost({ type: "HISTORY_BACK" })}
              className="rounded border border-[var(--fs-border)] p-0.5 text-[var(--fs-muted)] hover:border-cyan-500 disabled:opacity-30"
              title={`后退 (${formatShortcutHint("ALT_LEFT")})`}
              aria-label="后退"
            >
              <ChevronLeft className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              disabled={!canGoForward}
              onClick={() => postToHost({ type: "HISTORY_FORWARD" })}
              className="rounded border border-[var(--fs-border)] p-0.5 text-[var(--fs-muted)] hover:border-cyan-500 disabled:opacity-30"
              title={`前进 (${formatShortcutHint("ALT_RIGHT")})`}
              aria-label="前进"
            >
              <ChevronRight className="h-3.5 w-3.5" />
            </button>
          </div>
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
        <div className="flex flex-wrap items-center gap-1.5">
          {/* Live 16-bit / 32-bit / 64-bit ABI switcher */}
          <div
            className="flex items-center rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] p-0.5 text-[10px]"
            title="实时对比 16-bit (AVR16)、32-bit (AAPCS32) 与 64-bit (LP64) 结构体对齐与填充"
          >
            {[16, 32, 64].map((bits) => (
              <button
                key={bits}
                type="button"
                onClick={() =>
                  postToHost({
                    type: "INSPECT_TYPE",
                    name: info.name,
                    archBits: bits,
                    pushHistory: false,
                  })
                }
                className={`rounded px-1.5 py-0.5 font-mono ${
                  info.archBits === bits
                    ? "bg-cyan-500/25 font-bold text-[var(--fs-accent-text)]"
                    : "text-[var(--fs-muted)] hover:text-[var(--fs-fg)]"
                }`}
              >
                {bits}b
              </button>
            ))}
          </div>
          {info.fields.length > 0 && (
            <>
              <button
                type="button"
                onClick={() => {
                  const typeRef = info.kind === "struct" ? `struct ${info.name}` : info.name;
                  const lines = [
                    `#include <stddef.h>`,
                    `_Static_assert(sizeof(${typeRef}) == ${info.totalBytes}, "${info.name} size mismatch (${info.archBits}-bit)");`,
                    ...info.fields
                      .filter((f) => f.bitfieldBits == null && !f.name.startsWith("<"))
                      .map(
                        (f) =>
                          `_Static_assert(offsetof(${typeRef}, ${f.name}) == ${f.offsetBytes}, "${info.name}.${f.name} offset mismatch");`
                      ),
                  ];
                  postToHost({
                    type: "COPY_TEXT",
                    text: lines.join("\n"),
                    label: "_Static_assert 断言代码",
                  });
                }}
                className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-1.5 py-1 text-[10px] text-[var(--fs-fg)] hover:border-cyan-500"
                title="复制 C11 _Static_assert sizeof & offsetof 校验宏"
              >
                <ClipboardCopy className="h-3 w-3" /> Assert
              </button>
              <button
                type="button"
                onClick={() => {
                  const rows = info.fields.map(
                    (f) =>
                      `| +${f.offsetBytes} | ${f.sizeBytes}B | ${f.alignBytes}B | ${f.paddingBeforeBytes > 0 ? `+${f.paddingBeforeBytes}B` : "-"} | \`${f.typeStr}\` | \`${f.name}\` |`
                  );
                  const md = [
                    `### ${info.kind} \`${info.name}\` (${info.archBits}-bit · sizeof=${info.totalBytes}B · align=${info.alignBytes}B · pad=${totalPad}B)`,
                    "",
                    "| Offset | Size | Align | Pad | Type | Field |",
                    "| :--- | :--- | :--- | :--- | :--- | :--- |",
                    ...rows,
                  ].join("\n");
                  postToHost({ type: "COPY_TEXT", text: md, label: "Markdown 结构体布局表" });
                }}
                className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-1.5 py-1 text-[10px] text-[var(--fs-fg)] hover:border-cyan-500"
                title="复制 Markdown 结构体字节布局表"
              >
                <ClipboardCopy className="h-3 w-3" /> MD
              </button>
            </>
          )}
          {info.absPath && (
            <button
              type="button"
              onClick={() =>
                postToHost({
                  type: "JUMP_TO_SOURCE",
                  absPath: info.absPath!,
                  line: info.line || 1,
                  symbolName: info.line ? info.name : undefined,
                })
              }
              className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] text-[var(--fs-fg)] hover:border-cyan-500"
              title={`跳转到定义: ${normalizeSlash(info.file)}:${info.line || 1}`}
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
              <ArrowLeft className="h-3 w-3" /> {returnLabel}
            </button>
          )}
        </div>
      </div>

      <div className="flex-1 overflow-y-auto p-3 space-y-3 text-xs">
        {info.file && (
          <div className="flex items-center justify-between font-mono text-[10px] text-[var(--fs-muted)]">
            <span title={`${normalizeSlash(info.file)}:${info.line || 1}`}>
              定义位置: {formatCompactLocation(info.file, info.line || 1, 44)}
            </span>
            {info.abiLabel && (
              <span className="rounded bg-[var(--fs-chip-bg)] px-1.5 py-0.5 text-[9px]">
                ABI: {info.abiLabel}
              </span>
            )}
          </div>
        )}

        {/* Summary Metrics */}
        <div className="grid grid-cols-3 gap-2">
          <div className="rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2">
            <div className="text-[10px] text-[var(--fs-muted)]">
              总大小 ({info.archBits}-bit{info.abiLabel ? ` · ${info.abiLabel}` : ""})
            </div>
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

        {/* Padding optimization hint */}
        {savableBytes > 0 && info.optimizedTotalBytes && (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-emerald-500/40 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-[var(--fs-emerald-fg)]">
            <div className="flex items-center gap-2 min-w-0">
              <Sparkles className="h-3.5 w-3.5 shrink-0" />
              <span>
                内存优化建议：按字段对齐降序重排可将结构体从 <b>{info.totalBytes}B</b> 缩减至{" "}
                <b>{info.optimizedTotalBytes}B</b>（节省 <b>{savableBytes} Bytes</b> 填充）。
              </span>
            </div>
            <button
              type="button"
              onClick={() => {
                const sorted = [...info.fields].sort(
                  (a, b) => b.alignBytes - a.alignBytes || b.sizeBytes - a.sizeBytes
                );
                const body = sorted
                  .map((f) => {
                    const bf = f.bitfieldBits != null ? ` : ${f.bitfieldBits}` : "";
                    return `    ${f.typeStr} ${f.name}${bf}; /* align ${f.alignBytes}B, size ${f.sizeBytes}B */`;
                  })
                  .join("\n");
                const snippet = `/* Reordered ${info.name}: ${info.totalBytes}B -> ${info.optimizedTotalBytes}B (saves ${savableBytes}B) */\n${info.kind} ${info.name} {\n${body}\n};`;
                postToHost({ type: "COPY_TEXT", text: snippet, label: "优化重排结构体代码" });
              }}
              className="shrink-0 rounded border border-emerald-500/50 bg-emerald-500/15 px-2 py-0.5 text-[10px] font-semibold text-[var(--fs-emerald-fg)] hover:bg-emerald-500/25"
            >
              复制优化定义
            </button>
          </div>
        )}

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

        {/* Visual Byte Layout Bar with Hover Sync + Bitfield unit breakdown */}
        {info.fields.length > 0 && info.kind !== "union" && (
          <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
            <div className="mb-1.5 flex items-center justify-between text-[11px] font-semibold">
              <span className="flex items-center gap-1">
                <Layers className="h-3.5 w-3.5 text-[var(--fs-accent-text)]" /> 内存字节分布条 (0 ~ {info.totalBytes}B)
              </span>
              <span className="text-[10px] font-normal text-[var(--fs-muted)]">
                悬停联动字段 · 灰色为对齐填充
              </span>
            </div>
            <div className="overflow-x-auto">
              <div
                className="flex h-6 overflow-hidden rounded border border-[var(--fs-border)] bg-[var(--fs-bg)]"
                style={{
                  minWidth: info.fields.length > 24 ? `${info.fields.length * 14}px` : "100%",
                }}
              >
                {info.fields.map((f, idx) => {
                  const bfGroup =
                    f.bitfieldBits !== undefined && f.bitfieldBits !== null
                      ? bitfieldGroupsByOffset.get(f.offsetBytes)
                      : undefined;
                  const isHighlighted =
                    hoveredFieldIdx === idx ||
                    (hoveredFieldIdx !== null &&
                      info.fields[hoveredFieldIdx]?.offsetBytes === f.offsetBytes &&
                      info.fields[hoveredFieldIdx]?.bitfieldBits != null);
                  const bfTitle = bfGroup
                    ? `位域存储单元 +${f.offsetBytes}..+${f.offsetBytes + f.sizeBytes} (${f.sizeBytes}B): ` +
                      bfGroup
                        .map((b) => `${b.name}:${b.bitfieldBits}b@${b.bitOffset ?? 0}`)
                        .join(", ")
                    : `+${f.offsetBytes}..+${f.offsetBytes + f.sizeBytes} (${f.sizeBytes}B): ${f.typeStr} ${f.name}`;
                  return (
                    <React.Fragment key={`${f.name}_${idx}`}>
                      {f.paddingBeforeBytes > 0 && (
                        <div
                          style={{ flexGrow: f.paddingBeforeBytes, flexBasis: 0 }}
                          title={`对齐填充: ${f.paddingBeforeBytes}B (位于 ${f.name} 之前)`}
                          className="h-full min-w-[2px] border-r border-[var(--fs-border)] bg-[var(--fs-muted)]/30"
                        />
                      )}
                      {f.sizeBytes > 0 && (
                        <div
                          onMouseEnter={() => setHoveredFieldIdx(idx)}
                          onMouseLeave={() => setHoveredFieldIdx(null)}
                          style={{ flexGrow: f.sizeBytes, flexBasis: 0 }}
                          title={bfTitle}
                          className={`flex h-full min-w-[3px] cursor-pointer items-center justify-center truncate border-r border-black/25 px-0.5 font-mono text-[9px] font-semibold text-white transition-all ${
                            FIELD_COLORS[idx % FIELD_COLORS.length]
                          } ${
                            isHighlighted
                              ? "ring-2 ring-inset ring-[var(--fs-fg)] brightness-110"
                              : ""
                          }`}
                        >
                          {f.sizeBytes / totalBytes >= 0.09
                            ? bfGroup && bfGroup.length > 1
                              ? `bits(${bfGroup.length})`
                              : f.name
                            : ""}
                        </div>
                      )}
                    </React.Fragment>
                  );
                })}
                {info.tailPaddingBytes > 0 && (
                  <div
                    style={{ flexGrow: info.tailPaddingBytes, flexBasis: 0 }}
                    title={`尾部对齐填充: ${info.tailPaddingBytes}B`}
                    className="h-full min-w-[2px] bg-[var(--fs-muted)]/30"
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
                    <th className="py-1 pr-2">Size / Bits</th>
                    <th className="py-1 pr-2">Pad</th>
                    <th className="py-1 pr-2">Type</th>
                    <th className="py-1">Field</th>
                  </tr>
                </thead>
                <tbody>
                  {filteredFields.map(({ f, origIdx }) => {
                    const drillType = drillableFieldType(f);
                    const isRowHovered = hoveredFieldIdx === origIdx;
                    const bitLabel =
                      f.bitfieldBits !== undefined && f.bitfieldBits !== null
                        ? `${f.bitfieldBits}b [${f.bitOffset ?? 0}..${(f.bitOffset ?? 0) + f.bitfieldBits - 1}]`
                        : `${f.sizeBytes}B`;
                    return (
                      <tr
                        key={`${f.name}_${origIdx}`}
                        onMouseEnter={() => setHoveredFieldIdx(origIdx)}
                        onMouseLeave={() => setHoveredFieldIdx(null)}
                        className={`border-b border-[var(--fs-border)]/50 transition-colors ${
                          isRowHovered ? "bg-cyan-500/15" : ""
                        }`}
                      >
                        <td className="py-1 pr-2 text-[var(--fs-accent-text)]">+{f.offsetBytes}</td>
                        <td className="py-1 pr-2 whitespace-nowrap">{bitLabel}</td>
                        <td className="py-1 pr-2 text-[var(--fs-amber-fg)]">
                          {f.paddingBeforeBytes > 0 ? `+${f.paddingBeforeBytes}B` : "-"}
                        </td>
                        <td className="py-1 pr-2">
                          {drillType ? (
                            <button
                              type="button"
                              onClick={() =>
                                postToHost({
                                  type: "INSPECT_TYPE",
                                  name: drillType,
                                  archBits: info.archBits,
                                })
                              }
                              className="text-left text-[var(--fs-accent-text)] underline decoration-dotted hover:opacity-80"
                              title={`点击下钻查看 ${drillType} 结构体布局`}
                            >
                              {f.typeStr}
                            </button>
                          ) : (
                            <span className="text-[var(--fs-muted)]">{f.typeStr}</span>
                          )}
                        </td>
                        <td className="py-1 font-semibold">
                          {f.name}
                          {f.isFnPtr && (
                            <span className="ml-1 rounded bg-amber-500/20 px-1 text-[9px] text-[var(--fs-amber-fg)]">
                              fn*
                            </span>
                          )}
                        </td>
                      </tr>
                    );
                  })}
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
                      postToHost({
                        type: "JUMP_TO_SOURCE",
                        absPath: info.absPath,
                        line: m.lineStart,
                        symbolName: m.name,
                        preserveFocus: true,
                      });
                    }
                  }}
                  onKeyDown={(e) => {
                    if ((e.key === "Enter" || e.key === " ") && info.absPath) {
                      e.preventDefault();
                      postToHost({
                        type: "JUMP_TO_SOURCE",
                        absPath: info.absPath,
                        line: m.lineStart,
                        symbolName: m.name,
                        preserveFocus: true,
                      });
                    }
                  }}
                  className="flex cursor-pointer items-center justify-between gap-2 rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] px-2 py-1 font-mono text-[10px] hover:border-cyan-500"
                  title={m.signature}
                >
                  <span className="truncate font-semibold">
                    {m.name}({m.paramTypeSig.join(", ")})
                  </span>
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
                    onClick={() => postToHost({ type: "INSPECT_TYPE", name: b, archBits: info.archBits })}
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
                    onClick={() => postToHost({ type: "INSPECT_TYPE", name: d, archBits: info.archBits })}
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
            <div className="mb-1.5 flex items-center justify-between font-semibold text-[11px]">
              <span>
                引用此类型的函数 ({filteredUsedBy.length}
                {usedByTotal > filteredUsedBy.length ? ` / 共 ${usedByTotal}` : ""})
              </span>
              {usedByTotal > info.usedBy.length && (
                <span className="text-[10px] font-normal text-[var(--fs-muted)]">
                  展示前 {info.usedBy.length} 个
                </span>
              )}
            </div>
            <div className="flex flex-wrap gap-1.5">
              {filteredUsedBy.map((u) => (
                <button
                  key={u.id}
                  type="button"
                  onClick={() =>
                    u.absPath &&
                    postToHost({
                      type: "JUMP_TO_SOURCE",
                      absPath: u.absPath,
                      line: u.lineStart,
                      symbolName: u.name,
                      preserveFocus: true,
                    })
                  }
                  onDoubleClick={() => postToHost({ type: "FOCUS_SYMBOL", symbolId: u.id })}
                  className="rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] px-2 py-0.5 font-mono text-[10px] hover:border-cyan-500"
                  title={`${normalizeSlash(u.file)}:${u.lineStart} (单击预览源码 · 双击设焦点)`}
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
