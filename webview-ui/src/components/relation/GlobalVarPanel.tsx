import React, { useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  ArrowLeft,
  ChevronLeft,
  ChevronRight,
  ClipboardCopy,
  Database,
  Lock,
  Search,
  Unlock,
  Zap,
} from "lucide-react";
import { GlobalVarInspectionDto, SymbolRefDto } from "../../types";
import { postToHost } from "../../vscodeApi";
import {
  formatCompactLocation,
  formatShortcutHint,
  normalizeSlash,
} from "../../utils/symbolId";

interface Props {
  info: GlobalVarInspectionDto;
  locked?: boolean;
  canGoBack?: boolean;
  canGoForward?: boolean;
  returnLabel?: string;
  canReturnToFunction: boolean;
}

type AccessFilterMode = "ALL" | "WRITERS" | "READERS" | "ISR_CB";

const PRIMITIVE_TYPES = new Set([
  "void",
  "char",
  "short",
  "int",
  "long",
  "float",
  "double",
  "bool",
  "_Bool",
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
  "u8",
  "u16",
  "u32",
  "u64",
  "s8",
  "s16",
  "s32",
  "s64",
]);

function extractInspectableTypeName(typeStr: string): string | null {
  const cleaned = typeStr
    .replace(/\b(const|volatile|static|extern|struct|union|enum|class|unsigned|signed)\b/g, "")
    .replace(/[*&[\]\s].*$/, "")
    .trim();
  if (!cleaned || PRIMITIVE_TYPES.has(cleaned)) return null;
  return cleaned;
}

const RefRow: React.FC<{ item: SymbolRefDto; globalName: string; badgeColor: string }> = ({
  item,
  globalName,
  badgeColor,
}) => {
  const hasAccessLines = Boolean(item.accessLines && item.accessLines.length > 0);
  const lines = hasAccessLines ? item.accessLines! : [item.lineStart];
  const primaryLine = lines[0] ?? item.lineStart;
  const primarySymbol = hasAccessLines ? globalName : item.name;
  const normFile = normalizeSlash(item.file);
  return (
    <div
      role="button"
      tabIndex={0}
      onClick={() =>
        item.absPath &&
        postToHost({
          type: "JUMP_TO_SOURCE",
          absPath: item.absPath,
          line: primaryLine,
          symbolName: primarySymbol,
          preserveFocus: true,
        })
      }
      onDoubleClick={() => postToHost({ type: "FOCUS_SYMBOL", symbolId: item.id })}
      onKeyDown={(e) => {
        if ((e.key === "Enter" || e.key === " ") && item.absPath) {
          e.preventDefault();
          postToHost({
            type: "JUMP_TO_SOURCE",
            absPath: item.absPath,
            line: primaryLine,
            symbolName: primarySymbol,
            preserveFocus: true,
          });
        }
      }}
      className="flex cursor-pointer flex-col gap-1 rounded border border-[var(--fs-border)] bg-[var(--fs-bg)] px-2.5 py-1.5 text-[11px] hover:border-cyan-500"
      title={`单击预览读写语句行 ${normFile}:${primaryLine} · 双击进入该函数关系图`}
    >
      <div className="flex items-center justify-between gap-2">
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
        <span
          className={`shrink-0 font-mono text-[10px] ${badgeColor}`}
          title={`${normFile}:${primaryLine}`}
        >
          {formatCompactLocation(normFile, primaryLine, 28)}
        </span>
      </div>
      {lines.length > 1 && (
        <div className="flex flex-wrap items-center gap-1 pl-1">
          <span className="text-[9px] text-[var(--fs-muted)]">全部访问行:</span>
          {lines.slice(0, 8).map((ln) => (
            <button
              key={ln}
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                if (item.absPath) {
                  postToHost({
                    type: "JUMP_TO_SOURCE",
                    absPath: item.absPath,
                    line: ln,
                    symbolName: globalName,
                    preserveFocus: true,
                  });
                }
              }}
              className="rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] px-1 py-0 font-mono text-[9px] text-[var(--fs-accent-text)] hover:border-cyan-500"
            >
              :{ln}
            </button>
          ))}
          {lines.length > 8 && (
            <span className="text-[9px] text-[var(--fs-muted)]">+{lines.length - 8}</span>
          )}
        </div>
      )}
    </div>
  );
};

export const GlobalVarPanel: React.FC<Props> = ({
  info,
  locked = false,
  canGoBack = false,
  canGoForward = false,
  returnLabel = "返回函数调用图",
  canReturnToFunction,
}) => {
  const [filter, setFilter] = useState("");
  const [mode, setMode] = useState<AccessFilterMode>("ALL");
  useEffect(() => {
    setFilter("");
    setMode("ALL");
  }, [info.name]);
  const q = filter.trim().toLowerCase();

  const matchesItem = (item: SymbolRefDto) => {
    if (mode === "ISR_CB" && !item.isIsr && !item.isCallback) return false;
    if (!q) return true;
    return (
      item.name.toLowerCase().includes(q) ||
      item.qualifiedName.toLowerCase().includes(q) ||
      item.file.toLowerCase().includes(q)
    );
  };

  const writers = useMemo(
    () => (mode === "READERS" ? [] : info.writers.filter(matchesItem)),
    [info.writers, q, mode]
  );

  const readers = useMemo(
    () => (mode === "WRITERS" ? [] : info.readers.filter(matchesItem)),
    [info.readers, q, mode]
  );

  const inspectableType = useMemo(() => extractInspectableTypeName(info.typeStr), [info.typeStr]);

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
            onClick={() => {
              const fmtRefs = (refs: SymbolRefDto[]) =>
                refs.length === 0
                  ? "- 无"
                  : refs
                      .map((r) => {
                        const tag = r.isIsr ? " [ISR]" : r.isCallback ? " [CB]" : "";
                        const lns = r.accessLines?.length ? ` (lines: ${r.accessLines.join(", ")})` : "";
                        return `- \`${r.qualifiedName || r.name}()\`${tag} — \`${r.file}:${r.lineStart}\`${lns}`;
                      })
                      .join("\n");
              const md = [
                `# 全局变量审计报告 — \`${info.name}\``,
                "",
                `- **类型**: \`${info.typeStr}\` (${info.bytes} Bytes${info.isStatic ? ", static" : ""})`,
                `- **定义位置**: \`${normalizeSlash(info.file)}:${info.line}\``,
                info.hasCrossContextRace
                  ? `- **竞态告警**: ⚠️ ${info.raceSummary || "存在跨上下文读写竞态风险"}`
                  : "- **竞态检查**: 未发现跨 ISR/主循环竞态",
                "",
                `## 写入方 (${info.writers.length})`,
                fmtRefs(info.writers),
                "",
                `## 读取方 (${info.readers.length})`,
                fmtRefs(info.readers),
              ].join("\n");
              postToHost({ type: "COPY_TEXT", text: md, label: "全局变量审计报告" });
            }}
            className="flex items-center gap-1 rounded border border-[var(--fs-border)] px-2 py-1 text-[10px] text-[var(--fs-fg)] hover:border-cyan-500"
            title="复制 Markdown 格式全局变量读写与竞态审计报告"
          >
            <ClipboardCopy className="h-3 w-3" /> 复制报告
          </button>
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
              <ArrowLeft className="h-3 w-3" /> {returnLabel}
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
            postToHost({
              type: "JUMP_TO_SOURCE",
              absPath: info.absPath,
              line: info.line,
              symbolName: info.name,
            })
          }
          onKeyDown={(e) => {
            if ((e.key === "Enter" || e.key === " ") && info.absPath) {
              e.preventDefault();
              postToHost({
                type: "JUMP_TO_SOURCE",
                absPath: info.absPath,
                line: info.line,
                symbolName: info.name,
              });
            }
          }}
          className="cursor-pointer rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5 hover:border-cyan-500"
          title="点击跳转到变量定义"
        >
          <div className="flex flex-wrap items-center gap-1.5 font-mono text-[11px] text-[var(--fs-fg)]">
            {inspectableType ? (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  postToHost({ type: "INSPECT_TYPE", name: inspectableType });
                }}
                className="rounded border border-cyan-500/40 bg-cyan-500/10 px-1.5 py-0.5 text-[var(--fs-accent-text)] underline decoration-dotted hover:bg-cyan-500/20"
                title={`查看类型 ${inspectableType} 的内存布局与字段偏移`}
              >
                {info.typeStr}
              </button>
            ) : (
              <span>{info.typeStr}</span>
            )}
            <b>{info.name}</b>
          </div>
          <div className="mt-1 font-mono text-[10px] text-[var(--fs-muted)]">
            定义位置: {normalizeSlash(info.file)}:{info.line}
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

        {/* Quick filter chips + search */}
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-1">
            {(
              [
                ["ALL", `全部 (${info.writers.length + info.readers.length})`],
                ["WRITERS", `仅写 (${info.writers.length})`],
                ["READERS", `仅读 (${info.readers.length})`],
                ["ISR_CB", "仅 ISR/回调"],
              ] as [AccessFilterMode, string][]
            ).map(([k, lbl]) => (
              <button
                key={k}
                type="button"
                onClick={() => setMode(k)}
                className={`rounded border px-2 py-0.5 text-[10px] ${
                  mode === k
                    ? "border-cyan-500/60 bg-cyan-500/20 font-semibold text-[var(--fs-accent-text)]"
                    : "border-[var(--fs-border)] bg-[var(--fs-panel)] text-[var(--fs-muted)] hover:border-cyan-500/50"
                }`}
              >
                {lbl}
              </button>
            ))}
          </div>
          <div className="relative min-w-[160px] flex-1 max-w-[260px]">
            <Search className="pointer-events-none absolute left-2 top-1.5 h-3.5 w-3.5 text-[var(--fs-muted)]" />
            <input
              type="text"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              placeholder="过滤函数名或文件..."
              className="w-full rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] py-0.5 pl-7 pr-2 text-[11px] text-[var(--fs-fg)] outline-none focus:border-cyan-500"
            />
          </div>
        </div>

        <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
          {mode !== "READERS" && (
            <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
              <div className="mb-2 font-semibold text-[var(--fs-rose-fg)]">
                ✏️ 写入方 · Writers ({writers.length}
                {(q || mode === "ISR_CB") && writers.length !== info.writers.length
                  ? `/${info.writers.length}`
                  : ""}
                )
              </div>
              {writers.length === 0 ? (
                <div className="text-[11px] text-[var(--fs-muted)]">
                  {q || mode === "ISR_CB" ? "无匹配写入函数" : "未检测到函数内显式写入"}
                </div>
              ) : (
                <div className="space-y-1.5">
                  {writers.map((w) => (
                    <RefRow
                      key={w.id}
                      item={w}
                      globalName={info.name}
                      badgeColor="text-[var(--fs-rose-fg)]"
                    />
                  ))}
                </div>
              )}
            </div>
          )}

          {mode !== "WRITERS" && (
            <div className="rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] p-2.5">
              <div className="mb-2 font-semibold text-[var(--fs-emerald-fg)]">
                👁️ 读取方 · Readers ({readers.length}
                {(q || mode === "ISR_CB") && readers.length !== info.readers.length
                  ? `/${info.readers.length}`
                  : ""}
                )
              </div>
              {readers.length === 0 ? (
                <div className="text-[11px] text-[var(--fs-muted)]">
                  {q || mode === "ISR_CB" ? "无匹配读取函数" : "未检测到函数内显式读取"}
                </div>
              ) : (
                <div className="space-y-1.5">
                  {readers.map((r) => (
                    <RefRow
                      key={r.id}
                      item={r}
                      globalName={info.name}
                      badgeColor="text-[var(--fs-emerald-fg)]"
                    />
                  ))}
                </div>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
