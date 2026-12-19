import * as vscode from "vscode";
import { EntryCategory, FeatureEntryDto, IndexReadyPayload } from "./types";

export type EntrySortMode = "category" | "nodes" | "stack";

export type TreeNode =
  | {
      kind: "meta";
      label: string;
      description: string;
      tooltip?: string;
      icon?: string;
      command?: vscode.Command;
    }
  | { kind: "category"; category: EntryCategory; label: string; entries: FeatureEntryDto[] }
  | { kind: "entry"; entry: FeatureEntryDto };

const CATEGORY_LABELS: Record<EntryCategory, string> = {
  INITCALL: "🚀 内核初始化 (Initcall)",
  DRIVER_OPS: "🔌 驱动操作表 (Driver Ops)",
  FILE_OPS: "📄 文件操作表 (file_operations)",
  IRQ_WORK_TIMER: "⚡ 中断 / Workqueue / 定时器",
  EXPORT_API: "📦 导出内核符号 (EXPORT_SYMBOL)",
  ISR: "⚡ 硬件中断入口 (ISR)",
  RTOS_TASK: "🔄 RTOS 任务线程",
  MAIN_LOOP: "🚀 主循环与初始化 (Main & Init)",
  PUBLIC_API: "📦 模块对外 API",
  CMD_TABLE: "🎛️ 命令表 / 回调挂载",
};

const SORT_LABELS: Record<EntrySortMode, string> = {
  category: "按领域分类",
  nodes: "按调用规模降序",
  stack: "按栈预算/节点降序",
};

export class EntryTreeProvider implements vscode.TreeDataProvider<TreeNode>, vscode.Disposable {
  private readonly _onDidChangeTreeData = new vscode.EventEmitter<TreeNode | void>();
  public readonly onDidChangeTreeData = this._onDidChangeTreeData.event;

  private readyInfo: IndexReadyPayload | null = null;
  private entries: FeatureEntryDto[] = [];
  private sortMode: EntrySortMode = "category";
  private filterQuery = "";
  private errorMessage: string | null = null;
  private standaloneMode = false;

  public updateData(ready: IndexReadyPayload | null, entries: FeatureEntryDto[]): void {
    this.readyInfo = ready;
    this.entries = entries;
    this.errorMessage = null;
    this.standaloneMode = false;
    this._onDidChangeTreeData.fire();
  }

  public setFilter(query: string): void {
    this.filterQuery = query.trim().toLowerCase();
    this._onDidChangeTreeData.fire();
  }

  public getFilter(): string {
    return this.filterQuery;
  }

  public setError(message: string): void {
    this.errorMessage = message;
    this.standaloneMode = false;
    this._onDidChangeTreeData.fire();
  }

  public setStandaloneMode(): void {
    this.readyInfo = null;
    this.entries = [];
    this.errorMessage = null;
    this.standaloneMode = true;
    this._onDidChangeTreeData.fire();
  }

  public clear(): void {
    this.readyInfo = null;
    this.entries = [];
    this.errorMessage = null;
    this.standaloneMode = true;
    this._onDidChangeTreeData.fire();
  }

  public dispose(): void {
    this._onDidChangeTreeData.dispose();
  }

  public cycleSortMode(): EntrySortMode {
    const order: EntrySortMode[] = ["category", "nodes", "stack"];
    const nextIdx = (order.indexOf(this.sortMode) + 1) % order.length;
    this.sortMode = order[nextIdx];
    this._onDidChangeTreeData.fire();
    return this.sortMode;
  }

  public getTreeItem(element: TreeNode): vscode.TreeItem {
    if (element.kind === "meta") {
      const item = new vscode.TreeItem(element.label, vscode.TreeItemCollapsibleState.None);
      item.description = element.description;
      item.tooltip = element.tooltip ?? `${element.label} — ${element.description}`;
      item.command = element.command;
      item.iconPath = new vscode.ThemeIcon(element.icon || "settings-gear");
      return item;
    }
    if (element.kind === "category") {
      const item = new vscode.TreeItem(
        element.label,
        vscode.TreeItemCollapsibleState.Expanded
      );
      item.description = `${element.entries.length}`;
      return item;
    }
    const e = element.entry;
    const item = new vscode.TreeItem(e.displayName, vscode.TreeItemCollapsibleState.None);
    const stkPart = e.rtosAllocatedStackBytes ? ` · 栈 ${e.rtosAllocatedStackBytes}B` : "";
    item.description = `${e.file}:${e.lineStart} · ${e.nodeCount} nodes${stkPart}`;
    item.tooltip = e.summary;
    item.iconPath = new vscode.ThemeIcon("symbol-function");
    item.contextValue = "flowsightEntry";
    // Single-click jumps to source AND focuses Live Butterfly (Studio is available via inline action)
    item.command = {
      command: "flowsight.selectEntry",
      title: "Jump to Source & Focus Live Relation",
      arguments: [element],
    };
    return item;
  }

  public getChildren(element?: TreeNode): TreeNode[] {
    if (!element) {
      const roots: TreeNode[] = [];
      if (this.standaloneMode && !this.readyInfo && !this.errorMessage) {
        roots.push({
          kind: "meta",
          label: "未打开工作区文件夹",
          description: "点击打开 C/C++ 工程目录",
          tooltip: "FlowSight 需要工作区文件夹来解析跨文件调用关系与构建配置。点击打开文件夹。",
          icon: "folder-opened",
          command: {
            command: "vscode.openFolder",
            title: "Open Workspace Folder",
          },
        });
        return roots;
      }
      if (this.errorMessage) {
        roots.push({
          kind: "meta",
          label: "索引服务离线 / 失败",
          description: "点击重试构建索引",
          tooltip: this.errorMessage,
          icon: "warning",
          command: {
            command: "flowsight.reindex",
            title: "Retry Workspace Indexing",
          },
        });
        roots.push({
          kind: "meta",
          label: "查看引擎日志 / 排查原因",
          description: this.errorMessage.slice(0, 60),
          tooltip: this.errorMessage,
          icon: "output",
          command: {
            command: "flowsight.showOutput",
            title: "Show Daemon Output Log",
          },
        });
        if (!this.readyInfo) {
          return roots;
        }
      }
      if (this.readyInfo) {
        roots.push({
          kind: "meta",
          label: `模式: ${this.readyInfo.domainProfile}`,
          description: `${this.readyInfo.sourceKind} · ${this.readyInfo.totalSymbols} 符号`,
          icon: "pulse",
        });
        roots.push({
          kind: "meta",
          label: `Target: ${this.readyInfo.activeTarget || "Default"}`,
          description:
            this.readyInfo.availableTargets.length > 1 ? "点击切换 Target" : `${this.readyInfo.elapsedMs}ms`,
          icon: "settings-gear",
          command: {
            command: "flowsight.switchTarget",
            title: "Switch Build Target",
          },
        });
        roots.push({
          kind: "meta",
          label: "clangd CDB",
          description: "点击生成/同步 compile_commands.json",
          icon: "json",
          command: {
            command: "flowsight.synthesizeCdb",
            title: "Generate Virtual compile_commands.json",
          },
        });
        roots.push({
          kind: "meta",
          label: `排序: ${SORT_LABELS[this.sortMode]}`,
          description: "点击切换",
          icon: "sort-precedence",
          command: {
            command: "flowsight.cycleEntrySort",
            title: "Cycle Entry Sort Mode",
          },
        });
      } else {
        roots.push({
          kind: "meta",
          label: "正在构建索引...",
          description: "FlowSight Rust Daemon",
          icon: "sync~spin",
        });
        return roots;
      }

      const visibleEntries = this.filterQuery
        ? this.entries.filter(
            (e) =>
              e.displayName.toLowerCase().includes(this.filterQuery) ||
              e.name.toLowerCase().includes(this.filterQuery) ||
              e.file.toLowerCase().includes(this.filterQuery)
          )
        : this.entries;

      if (this.filterQuery) {
        roots.push({
          kind: "meta",
          label: `筛选: "${this.filterQuery}" (${visibleEntries.length}/${this.entries.length})`,
          description: "点击修改或清空",
          icon: "filter-filled",
          command: {
            command: "flowsight.filterEntries",
            title: "Filter Entries",
          },
        });
      }

      if (visibleEntries.length === 0) {
        roots.push({
          kind: "meta",
          label: this.filterQuery ? "无匹配筛选条件的入口" : "未发现特征入口函数",
          description: this.filterQuery ? "点击清空筛选" : "可直接点击编辑器函数或搜索符号",
          icon: "info",
          command: this.filterQuery
            ? {
                command: "flowsight.filterEntries",
                title: "Filter Entries",
              }
            : {
                command: "flowsight.searchSymbol",
                title: "Search Symbol",
              },
        });
        return roots;
      }

      if (this.sortMode === "nodes") {
        const sorted = [...visibleEntries].sort((a, b) => b.nodeCount - a.nodeCount);
        for (const entry of sorted) {
          roots.push({ kind: "entry", entry });
        }
        return roots;
      }

      if (this.sortMode === "stack") {
        const sorted = [...visibleEntries].sort(
          (a, b) =>
            (b.rtosAllocatedStackBytes ?? 0) - (a.rtosAllocatedStackBytes ?? 0) ||
            b.nodeCount - a.nodeCount
        );
        for (const entry of sorted) {
          roots.push({ kind: "entry", entry });
        }
        return roots;
      }

      const grouped = new Map<EntryCategory, FeatureEntryDto[]>();
      for (const e of visibleEntries) {
        const arr = grouped.get(e.category) ?? [];
        arr.push(e);
        grouped.set(e.category, arr);
      }

      for (const [cat, list] of grouped.entries()) {
        roots.push({
          kind: "category",
          category: cat,
          label: CATEGORY_LABELS[cat] ?? cat,
          entries: list,
        });
      }
      return roots;
    }

    if (element.kind === "category") {
      return element.entries.map((entry) => ({ kind: "entry", entry }));
    }
    return [];
  }
}
