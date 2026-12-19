import React, { useEffect, useRef, useState } from "react";
import { ArrowLeftRight, X } from "lucide-react";
import { PathFinderResponse, SymbolNodeDto } from "../../types";
import { postToHost } from "../../vscodeApi";
import { buildPathMermaid } from "../../utils/exportGraph";
import { formatCompactLocation, normalizeSlash } from "../../utils/symbolId";

export interface PathEndpointRef {
  id: string;
  name: string;
}

interface PathFinderDrawerProps {
  open: boolean;
  onClose: () => void;
  pathStart: PathEndpointRef | null;
  pathEnd: PathEndpointRef | null;
  pathStartQuery: string;
  pathEndQuery: string;
  onChangePathStart: (ep: PathEndpointRef | null, query: string) => void;
  onChangePathEnd: (ep: PathEndpointRef | null, query: string) => void;
  pathFinderResult: PathFinderResponse | null;
  pathFinderError: string | null;
  symbolSearchResults: { slot: string; symbols: SymbolNodeDto[] };
  highlightedPathIdx: number | null;
  onChangeHighlightedPathIdx: (idx: number | null) => void;
  onSwitchToGraphView: () => void;
}

export const PathFinderDrawer: React.FC<PathFinderDrawerProps> = ({
  open,
  onClose,
  pathStart,
  pathEnd,
  pathStartQuery,
  pathEndQuery,
  onChangePathStart,
  onChangePathEnd,
  pathFinderResult,
  pathFinderError,
  symbolSearchResults,
  highlightedPathIdx,
  onChangeHighlightedPathIdx,
  onSwitchToGraphView,
}) => {
  const [pathMaxHops, setPathMaxHops] = useState<number>(12);
  const [pathSearching, setPathSearching] = useState(false);
  const [activeSearchSlot, setActiveSearchSlot] = useState<"start" | "end" | null>(null);
  const [dropdownCursor, setDropdownCursor] = useState<number>(0);

  const pathSearchTimerRef = useRef<number | null>(null);
  const blurTimerRef = useRef<number | null>(null);

  // Stop spinner when result or error arrives
  useEffect(() => {
    if (pathFinderResult || pathFinderError) {
      setPathSearching(false);
    }
  }, [pathFinderResult, pathFinderError]);

  // Reset keyboard highlight cursor when autocomplete results update
  useEffect(() => {
    setDropdownCursor(0);
  }, [symbolSearchResults.slot, symbolSearchResults.symbols]);

  // Clear pending debounce/blur timers on unmount
  useEffect(() => {
    return () => {
      if (pathSearchTimerRef.current !== null) {
        window.clearTimeout(pathSearchTimerRef.current);
      }
      if (blurTimerRef.current !== null) {
        window.clearTimeout(blurTimerRef.current);
      }
    };
  }, []);

  if (!open) return null;

  const triggerDebouncedSymbolSearch = (slot: "start" | "end", query: string) => {
    if (pathSearchTimerRef.current !== null) {
      window.clearTimeout(pathSearchTimerRef.current);
    }
    pathSearchTimerRef.current = window.setTimeout(() => {
      postToHost({ type: "SEARCH_SYMBOLS_FOR_WEBVIEW", query, slot });
    }, 160);
  };

  const scheduleBlurClose = (slot: "start" | "end") => {
    if (blurTimerRef.current !== null) {
      window.clearTimeout(blurTimerRef.current);
    }
    blurTimerRef.current = window.setTimeout(() => {
      setActiveSearchSlot((cur) => (cur === slot ? null : cur));
    }, 150);
  };

  const selectCandidateSymbol = (slot: "start" | "end", sym: SymbolNodeDto) => {
    const labelName = sym.qualifiedName || sym.name;
    const displayQuery = `${labelName} (${normalizeSlash(sym.file)})`;
    if (slot === "start") {
      onChangePathStart({ id: sym.id, name: labelName }, displayQuery);
    } else {
      onChangePathEnd({ id: sym.id, name: labelName }, displayQuery);
    }
    setActiveSearchSlot(null);
  };

  const runFindPaths = () => {
    if (!pathStart || !pathEnd || pathSearching) return;
    setActiveSearchSlot(null);
    onChangeHighlightedPathIdx(null);
    setPathSearching(true);
    postToHost({
      type: "FIND_PATHS",
      fromSymbolId: pathStart.id,
      toSymbolId: pathEnd.id,
      maxHops: pathMaxHops,
    });
  };

  const handleInputKeyDown = (
    e: React.KeyboardEvent<HTMLInputElement>,
    slot: "start" | "end"
  ) => {
    const isDropdownOpen =
      activeSearchSlot === slot &&
      symbolSearchResults.slot === slot &&
      symbolSearchResults.symbols.length > 0;
    const items = isDropdownOpen ? symbolSearchResults.symbols : [];

    if (e.key === "ArrowDown" && items.length > 0) {
      e.preventDefault();
      setDropdownCursor((prev) => (prev + 1) % items.length);
    } else if (e.key === "ArrowUp" && items.length > 0) {
      e.preventDefault();
      setDropdownCursor((prev) => (prev - 1 + items.length) % items.length);
    } else if (e.key === "Enter") {
      if (items.length > 0) {
        e.preventDefault();
        const chosen = items[Math.min(dropdownCursor, items.length - 1)] ?? items[0];
        if (chosen) selectCandidateSymbol(slot, chosen);
      } else if (pathStart && pathEnd && !pathSearching) {
        e.preventDefault();
        runFindPaths();
      }
    } else if (e.key === "Escape") {
      if (activeSearchSlot) {
        e.preventDefault();
        e.stopPropagation();
        setActiveSearchSlot(null);
      }
    }
  };

  const startItems =
    activeSearchSlot === "start" && symbolSearchResults.slot === "start"
      ? symbolSearchResults.symbols
      : [];
  const endItems =
    activeSearchSlot === "end" && symbolSearchResults.slot === "end"
      ? symbolSearchResults.symbols
      : [];

  return (
    <div className="space-y-2 border-b border-[var(--fs-border)] bg-[var(--fs-panel)] px-3 py-2 text-xs">
      <div className="flex flex-wrap items-center gap-1.5">
        <div className="relative min-w-[130px] flex-1">
          <input
            type="text"
            value={pathStartQuery}
            onFocus={() => {
              setActiveSearchSlot("start");
              setDropdownCursor(0);
              triggerDebouncedSymbolSearch("start", pathStartQuery);
            }}
            onBlur={() => scheduleBlurClose("start")}
            onKeyDown={(e) => handleInputKeyDown(e, "start")}
            onChange={(e) => {
              const v = e.target.value;
              onChangePathStart(null, v);
              onChangeHighlightedPathIdx(null);
              setActiveSearchSlot("start");
              setDropdownCursor(0);
              triggerDebouncedSymbolSearch("start", v);
            }}
            placeholder="起点函数 A (↑↓ Enter 选择)..."
            aria-label="起点函数 A"
            className="w-full rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] px-2 py-1 font-mono text-[11px] outline-none focus:border-cyan-500"
          />
          {startItems.length > 0 && (
            <div
              role="listbox"
              className="absolute left-0 right-0 top-full z-30 mt-0.5 max-h-44 overflow-y-auto rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] shadow-lg"
            >
              {startItems.map((s, idx) => {
                const isHighlighted = idx === dropdownCursor;
                return (
                  <button
                    key={s.id}
                    type="button"
                    role="option"
                    aria-selected={isHighlighted}
                    onMouseDown={(e) => e.preventDefault()}
                    onMouseEnter={() => setDropdownCursor(idx)}
                    onClick={() => selectCandidateSymbol("start", s)}
                    className={`flex w-full items-center justify-between px-2 py-1 text-left font-mono text-[10px] ${
                      isHighlighted
                        ? "bg-cyan-500/20 text-[var(--fs-accent-text)]"
                        : "hover:bg-[var(--fs-chip-bg)]"
                    }`}
                  >
                    <span className="truncate">{s.qualifiedName || s.name}()</span>
                    <span
                      className="ml-2 shrink-0 text-[var(--fs-muted)]"
                      title={normalizeSlash(s.file)}
                    >
                      {formatCompactLocation(s.file, undefined, 24)}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <button
          type="button"
          onClick={() => {
            const prevStart = pathStart;
            const prevStartQ = pathStartQuery;
            onChangePathStart(pathEnd, pathEndQuery);
            onChangePathEnd(prevStart, prevStartQ);
            onChangeHighlightedPathIdx(null);
          }}
          aria-label="互换起终点"
          className="rounded border border-[var(--fs-border)] p-1 text-[var(--fs-muted)] hover:border-cyan-500 hover:text-[var(--fs-fg)]"
          title="互换起点 A 与终点 B"
        >
          <ArrowLeftRight className="h-3 w-3" />
        </button>

        <div className="relative min-w-[130px] flex-1">
          <input
            type="text"
            value={pathEndQuery}
            onFocus={() => {
              setActiveSearchSlot("end");
              setDropdownCursor(0);
              triggerDebouncedSymbolSearch("end", pathEndQuery);
            }}
            onBlur={() => scheduleBlurClose("end")}
            onKeyDown={(e) => handleInputKeyDown(e, "end")}
            onChange={(e) => {
              const v = e.target.value;
              onChangePathEnd(null, v);
              onChangeHighlightedPathIdx(null);
              setActiveSearchSlot("end");
              setDropdownCursor(0);
              triggerDebouncedSymbolSearch("end", v);
            }}
            placeholder="终点函数 B (↑↓ Enter 选择)..."
            aria-label="终点函数 B"
            className="w-full rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] px-2 py-1 font-mono text-[11px] outline-none focus:border-cyan-500"
          />
          {endItems.length > 0 && (
            <div
              role="listbox"
              className="absolute left-0 right-0 top-full z-30 mt-0.5 max-h-44 overflow-y-auto rounded border border-[var(--fs-border)] bg-[var(--fs-panel)] shadow-lg"
            >
              {endItems.map((s, idx) => {
                const isHighlighted = idx === dropdownCursor;
                return (
                  <button
                    key={s.id}
                    type="button"
                    role="option"
                    aria-selected={isHighlighted}
                    onMouseDown={(e) => e.preventDefault()}
                    onMouseEnter={() => setDropdownCursor(idx)}
                    onClick={() => selectCandidateSymbol("end", s)}
                    className={`flex w-full items-center justify-between px-2 py-1 text-left font-mono text-[10px] ${
                      isHighlighted
                        ? "bg-cyan-500/20 text-[var(--fs-accent-text)]"
                        : "hover:bg-[var(--fs-chip-bg)]"
                    }`}
                  >
                    <span className="truncate">{s.qualifiedName || s.name}()</span>
                    <span
                      className="ml-2 shrink-0 text-[var(--fs-muted)]"
                      title={normalizeSlash(s.file)}
                    >
                      {formatCompactLocation(s.file, undefined, 24)}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <select
          value={pathMaxHops}
          onChange={(e) => setPathMaxHops(Number(e.target.value))}
          className="rounded border border-[var(--fs-border)] bg-[var(--fs-input-bg)] px-1 py-1 font-mono text-[10px]"
          title="最大搜索跳数"
          aria-label="最大跳数"
        >
          {[6, 10, 12, 16, 20].map((h) => (
            <option key={h} value={h}>
              ≤{h}跳
            </option>
          ))}
        </select>

        <button
          type="button"
          disabled={!pathStart || !pathEnd || pathSearching}
          onClick={runFindPaths}
          className="rounded bg-[var(--fs-btn-bg)] px-2.5 py-1 text-[11px] font-semibold text-[var(--fs-btn-fg)] disabled:opacity-40"
        >
          {pathSearching ? "搜索中..." : "查找路径"}
        </button>
        <button
          type="button"
          onClick={() => {
            setActiveSearchSlot(null);
            onClose();
          }}
          aria-label="关闭路径查找"
          className="text-[var(--fs-muted)] hover:text-[var(--fs-fg)]"
        >
          <X className="h-3.5 w-3.5" />
        </button>
      </div>

      {pathFinderError && (
        <div className="text-[11px] text-[var(--fs-danger-fg)]">{pathFinderError}</div>
      )}

      {pathFinderResult && (
        <div className="max-h-44 space-y-1.5 overflow-y-auto pt-1">
          {pathFinderResult.paths.length === 0 ? (
            <div className="text-[11px] text-[var(--fs-muted)]">
              在 {pathMaxHops} 跳以内未发现可达调用路径（可尝试勾选“绑定边”或提高跳数上限）。
            </div>
          ) : (
            pathFinderResult.paths.map((p, idx) => {
              const nMap = new Map(pathFinderResult.nodes.map((n) => [n.id, n]));
              const isActiveHighlight = highlightedPathIdx === idx;
              return (
                <div
                  key={idx}
                  className={`rounded border px-2 py-1.5 text-[10px] ${
                    isActiveHighlight
                      ? "border-amber-500 bg-amber-500/10"
                      : "border-[var(--fs-border)] bg-[var(--fs-bg)]"
                  }`}
                >
                  <div className="mb-1 flex items-center justify-between text-[var(--fs-muted)]">
                    <span className="flex items-center gap-1.5">
                      路径 #{idx + 1} · {p.hopCount} 跳
                      {p.hasAsyncHop && (
                        <span className="rounded bg-amber-500/20 px-1 text-[var(--fs-amber-fg)]">
                          含异步/虚函数跳
                        </span>
                      )}
                      <button
                        type="button"
                        onClick={() => {
                          if (isActiveHighlight) {
                            onChangeHighlightedPathIdx(null);
                          } else {
                            onChangeHighlightedPathIdx(idx);
                            onSwitchToGraphView();
                          }
                        }}
                        className="rounded border border-[var(--fs-border)] px-1 py-0 text-[9px] text-[var(--fs-accent-text)] hover:border-cyan-500"
                      >
                        {isActiveHighlight ? "退出路径图" : "查看路径图"}
                      </button>
                      <button
                        type="button"
                        onClick={() =>
                          postToHost({
                            type: "EXPORT_MERMAID",
                            title: `path_${idx + 1}`,
                            content: buildPathMermaid(
                              pathFinderResult.nodes,
                              pathFinderResult.edges,
                              p.nodeIds,
                              p.edgeIds,
                              `${pathStart?.name ?? "A"}() -> ${pathEnd?.name ?? "B"}() (路径 #${
                                idx + 1
                              })`
                            ),
                          })
                        }
                        className="rounded border border-[var(--fs-border)] px-1 py-0 text-[9px] text-[var(--fs-muted)] hover:border-cyan-500 hover:text-[var(--fs-fg)]"
                        title="导出此路径为 Mermaid"
                      >
                        导出
                      </button>
                    </span>
                    <span className="font-mono">累计栈 ~{p.totalStackBytes}B</span>
                  </div>
                  <div className="flex flex-wrap items-center gap-1 font-mono">
                    {p.nodeIds.map((nid, ni) => {
                      const node = nMap.get(nid);
                      return (
                        <React.Fragment key={`${idx}_${ni}_${nid}`}>
                          <button
                            type="button"
                            onClick={() => {
                              if (node?.absPath) {
                                postToHost({
                                  type: "JUMP_TO_SOURCE",
                                  absPath: node.absPath,
                                  line: node.nameLine || node.lineStart,
                                  symbolName: node.name,
                                  preserveFocus: true,
                                });
                              }
                            }}
                            onDoubleClick={() =>
                              postToHost({ type: "FOCUS_SYMBOL", symbolId: nid })
                            }
                            title={
                              node
                                ? `${normalizeSlash(node.file)}:${node.lineStart} (单击预览 · 双击设焦点)`
                                : nid
                            }
                            className="rounded border border-[var(--fs-border)] px-1 py-0.5 hover:border-cyan-500"
                          >
                            {node?.name ?? nid}()
                          </button>
                          {ni + 1 < p.nodeIds.length && (
                            <span className="text-[var(--fs-accent-text)]">→</span>
                          )}
                        </React.Fragment>
                      );
                    })}
                  </div>
                </div>
              );
            })
          )}
        </div>
      )}
    </div>
  );
};
