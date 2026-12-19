import React, { useEffect, useMemo, useRef, useState } from "react";
import ReactDOM from "react-dom";
import { Check, ChevronDown, GitFork } from "lucide-react";
import { formatCandidateOptions } from "../../utils/symbolId";

interface CandidatePickerProps {
  candidates: string[];
  activeId: string;
  onSelect: (symbolId: string) => void;
  /** Compact pill badge `#2/3 ▾` for graph nodes vs full-width row button for cards */
  compact?: boolean;
}

export const CandidatePicker: React.FC<CandidatePickerProps> = React.memo(
  ({ candidates, activeId, onSelect, compact = false }) => {
    const [open, setOpen] = useState(false);
    const [menuPos, setMenuPos] = useState<{ left: number; top: number; openUp: boolean }>({
      left: 16,
      top: 16,
      openUp: false,
    });
    const btnRef = useRef<HTMLButtonElement | null>(null);
    const popRef = useRef<HTMLDivElement | null>(null);

    const options = useMemo(() => formatCandidateOptions(candidates), [candidates]);
    const activeOpt = useMemo(
      () => options.find((o) => o.id === activeId) ?? options[0],
      [options, activeId]
    );

    useEffect(() => {
      if (!open) return;

      const updatePos = () => {
        const rect = btnRef.current?.getBoundingClientRect();
        if (!rect) return;
        const menuW = 276;
        const estMenuH = Math.min(240, options.length * 46 + 32);
        const openUp =
          rect.bottom + estMenuH + 8 > window.innerHeight && rect.top > estMenuH + 8;
        const left = Math.max(8, Math.min(rect.left, window.innerWidth - menuW - 8));
        const top = openUp ? Math.max(8, rect.top - 4) : rect.bottom + 4;
        setMenuPos({ left, top, openUp });
      };

      updatePos();

      const onDocDown = (ev: MouseEvent) => {
        const t = ev.target as globalThis.Node;
        if (btnRef.current?.contains(t) || popRef.current?.contains(t)) return;
        setOpen(false);
      };
      const onKey = (ev: KeyboardEvent) => {
        if (ev.key === "Escape") {
          ev.stopPropagation();
          setOpen(false);
        }
      };

      window.addEventListener("mousedown", onDocDown, true);
      window.addEventListener("keydown", onKey, true);
      window.addEventListener("resize", updatePos);
      window.addEventListener("scroll", updatePos, true);
      return () => {
        window.removeEventListener("mousedown", onDocDown, true);
        window.removeEventListener("keydown", onKey, true);
        window.removeEventListener("resize", updatePos);
        window.removeEventListener("scroll", updatePos, true);
      };
    }, [open, options.length]);

    if (!activeOpt || options.length <= 1) return null;

    const triggerTitle = `当前实现 ${activeOpt.pillLabel}: ${activeOpt.shortLabel}\n路径: ${activeOpt.fullPath}\n点击切换同名/多平台/C++重载实现`;

    return (
      <>
        <button
          ref={btnRef}
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            setOpen((v) => !v);
          }}
          onDoubleClick={(e) => e.stopPropagation()}
          title={triggerTitle}
          aria-label="切换候选实现"
          aria-expanded={open}
          className={
            compact
              ? `nodrag nopan inline-flex shrink-0 items-center gap-0.5 rounded border px-1 py-0.5 font-mono text-[9px] leading-none transition ${
                  open
                    ? "border-[var(--fs-node-focus-border)] bg-cyan-500/20 text-[var(--fs-accent-text)] font-semibold"
                    : "border-[var(--fs-border)] bg-[var(--fs-input-bg)] text-[var(--fs-sky-fg)] hover:border-[var(--fs-node-focus-border)]"
                }`
              : `nodrag nopan flex w-full items-center justify-between gap-1.5 rounded border px-2 py-1 font-mono text-[10px] transition ${
                  open
                    ? "border-[var(--fs-node-focus-border)] bg-cyan-500/15 text-[var(--fs-accent-text)]"
                    : "border-[var(--fs-border)] bg-[var(--fs-input-bg)] text-[var(--fs-fg)] hover:border-[var(--fs-node-focus-border)]"
                }`
          }
        >
          {compact ? (
            <>
              <span>{activeOpt.pillLabel}</span>
              <ChevronDown className="h-2.5 w-2.5 shrink-0 opacity-80" />
            </>
          ) : (
            <>
              <span className="flex min-w-0 items-center gap-1.5 truncate">
                <GitFork className="h-3 w-3 shrink-0 text-[var(--fs-accent-text)]" />
                <span className="shrink-0 font-semibold text-[var(--fs-accent-text)]">
                  实现 {activeOpt.pillLabel}:
                </span>
                <span className="truncate">{activeOpt.shortLabel}</span>
              </span>
              <ChevronDown className="h-3 w-3 shrink-0 text-[var(--fs-muted)]" />
            </>
          )}
        </button>

        {open &&
          typeof document !== "undefined" &&
          ReactDOM.createPortal(
            <div
              ref={popRef}
              onClick={(e) => e.stopPropagation()}
              onMouseDown={(e) => e.stopPropagation()}
              onWheel={(e) => e.stopPropagation()}
              style={{
                position: "fixed",
                left: `${menuPos.left}px`,
                top: `${menuPos.top}px`,
                transform: menuPos.openUp ? "translateY(-100%)" : undefined,
                zIndex: 9999,
              }}
              className="w-[276px] overflow-hidden rounded-lg border border-[var(--fs-border)] bg-[var(--fs-panel)] text-[var(--fs-fg)] shadow-2xl"
              role="listbox"
              aria-label="候选实现列表"
            >
              <div className="border-b border-[var(--fs-border)] bg-[var(--fs-chip-bg)] px-2.5 py-1 text-[10px] font-semibold text-[var(--fs-muted)]">
                切换同名 / 多平台 / 重载实现 ({options.length})
              </div>
              <div className="max-h-56 overflow-y-auto py-1">
                {options.map((opt) => {
                  const isActive = opt.id === activeId;
                  return (
                    <button
                      key={opt.id}
                      type="button"
                      role="option"
                      aria-selected={isActive}
                      onClick={(e) => {
                        e.stopPropagation();
                        setOpen(false);
                        if (!isActive) {
                          onSelect(opt.id);
                        }
                      }}
                      className={`flex w-full items-start justify-between gap-2 px-2.5 py-1.5 text-left transition ${
                        isActive
                          ? "bg-cyan-500/15 text-[var(--fs-accent-text)]"
                          : "hover:bg-[var(--fs-chip-bg)]"
                      }`}
                    >
                      <div className="min-w-0 flex-1 font-mono">
                        <div className="flex items-center gap-1.5 text-[10px] font-semibold">
                          <span className="shrink-0 rounded bg-[var(--fs-chip-bg)] px-1 py-0 text-[9px] text-[var(--fs-muted)]">
                            #{opt.index}
                          </span>
                          <span className="truncate">{opt.shortLabel}</span>
                        </div>
                        <div
                          className="mt-0.5 truncate text-[9px] text-[var(--fs-muted)]"
                          title={opt.fullPath}
                        >
                          {opt.fullPath}
                        </div>
                        {opt.paramSig && !opt.shortLabel.includes(opt.paramSig) && (
                          <div className="mt-0.5 truncate text-[9px] text-[var(--fs-muted)]">
                            ({opt.paramSig}){opt.isConst ? " const" : ""}
                          </div>
                        )}
                      </div>
                      {isActive && (
                        <Check className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--fs-accent-text)]" />
                      )}
                    </button>
                  );
                })}
              </div>
            </div>,
            document.body
          )}
      </>
    );
  }
);
