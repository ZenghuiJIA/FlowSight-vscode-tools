import * as vscode from "vscode";
import {
  extractCppTokenAtColumn,
  findIdentifierColumnInLine,
  isCppFileOrLanguage,
} from "./cursorHelpers";
import { DaemonClient } from "./daemonClient";
import { CodeLensItemDto, HoverInfoDto } from "./types";

export class EditorSyncManager
  implements vscode.CodeLensProvider, vscode.HoverProvider, vscode.Disposable
{
  private readonly highlightDecoration: vscode.TextEditorDecorationType;
  private readonly clearTimers = new Map<vscode.TextEditor, NodeJS.Timeout>();
  private lastSourceColumn: vscode.ViewColumn | undefined;
  private readonly editorChangeDisp: vscode.Disposable;
  private readonly _onDidChangeCodeLenses = new vscode.EventEmitter<void>();
  public readonly onDidChangeCodeLenses = this._onDidChangeCodeLenses.event;

  constructor(private readonly daemon: DaemonClient) {
    const active = vscode.window.activeTextEditor;
    if (
      active &&
      isCppFileOrLanguage(active.document.languageId, active.document.fileName) &&
      active.viewColumn
    ) {
      this.lastSourceColumn = active.viewColumn;
    }
    this.editorChangeDisp = vscode.window.onDidChangeActiveTextEditor((ed) => {
      if (
        ed &&
        isCppFileOrLanguage(ed.document.languageId, ed.document.fileName) &&
        ed.viewColumn
      ) {
        this.lastSourceColumn = ed.viewColumn;
      }
    });
    this.highlightDecoration = vscode.window.createTextEditorDecorationType({
      isWholeLine: true,
      backgroundColor: new vscode.ThemeColor("editor.findMatchHighlightBackground"),
      borderWidth: "0 0 0 3px",
      borderStyle: "solid",
      borderColor: new vscode.ThemeColor("charts.orange"),
    });
  }

  public refreshCodeLenses(): void {
    this._onDidChangeCodeLenses.fire();
  }

  public async jumpAndFlash(
    absPath: string,
    line1Based: number,
    conditionHint?: string,
    preserveFocus = false,
    symbolName?: string
  ): Promise<void> {
    if (!absPath) return;
    try {
      const uri = vscode.Uri.file(absPath);
      const doc = await vscode.workspace.openTextDocument(uri);
      const editor = await vscode.window.showTextDocument(doc, {
        viewColumn: this.lastSourceColumn ?? vscode.ViewColumn.One,
        preserveFocus,
      });

      const lineIdx = Math.max(0, Math.min(doc.lineCount - 1, line1Based - 1));
      const lineText = doc.lineAt(lineIdx).text;
      const targetCol = findIdentifierColumnInLine(lineText, symbolName);
      const cursorPos = new vscode.Position(lineIdx, targetCol);
      const lineRange = new vscode.Range(lineIdx, 0, lineIdx, lineText.length);
      editor.selection = new vscode.Selection(cursorPos, cursorPos);
      editor.revealRange(lineRange, vscode.TextEditorRevealType.InCenterIfOutsideViewport);

      const decoOpts: vscode.DecorationOptions = conditionHint
        ? {
            range: lineRange,
            renderOptions: {
              after: {
                contentText: `  // ⚡ FlowSight: ${conditionHint}`,
                color: new vscode.ThemeColor("editorCodeLens.foreground"),
              },
            },
          }
        : { range: lineRange };

      editor.setDecorations(this.highlightDecoration, [decoOpts]);
      const prevTimer = this.clearTimers.get(editor);
      if (prevTimer) clearTimeout(prevTimer);
      const timer = setTimeout(() => {
        editor.setDecorations(this.highlightDecoration, []);
        this.clearTimers.delete(editor);
      }, 2200);
      this.clearTimers.set(editor, timer);
    } catch {
      // ignore invalid file path (e.g. virtual external boundary)
    }
  }

  public async provideCodeLenses(
    document: vscode.TextDocument,
    token?: vscode.CancellationToken
  ): Promise<vscode.CodeLens[]> {
    const enabled = vscode.workspace
      .getConfiguration("flowsight")
      .get<boolean>("enableCodeLens", true);
    if (!enabled || token?.isCancellationRequested || this.daemon.isOffline()) {
      return [];
    }
    if (!isCppFileOrLanguage(document.languageId, document.fileName)) {
      return [];
    }

    try {
      const res = await this.daemon.request<{ items: CodeLensItemDto[] }>(
        "codelens/getFileSummary",
        { filePath: document.uri.fsPath },
        1500
      );
      if (token?.isCancellationRequested || !res?.items?.length) {
        return [];
      }

      const lenses: vscode.CodeLens[] = [];
      for (const item of res.items) {
        const lineIdx = Math.max(0, Math.min(document.lineCount - 1, item.line1Based - 1));
        const range = new vscode.Range(lineIdx, 0, lineIdx, 0);
        const parts: string[] = [
          `⚡ ${item.incomingCallCount} 上游 / ${item.outgoingCallCount} 下游`,
        ];
        if (item.callbackTriggerSources.length > 0) {
          const extra =
            item.callbackTriggerSources.length > 1
              ? ` +${item.callbackTriggerSources.length - 1}`
              : "";
          parts.push(`回调/多态: ${item.callbackTriggerSources[0]}${extra}`);
        }
        parts.push(`栈帧 ~${item.selfStackBytes}B`);
        if (item.stackWarning) {
          parts.push(`⚠ 大栈预警`);
        }

        lenses.push(
          new vscode.CodeLens(range, {
            title: `FlowSight: ${parts.join(" · ")}`,
            command: "flowsight.openSymbolInGraph",
            arguments: [item.symbolId],
          })
        );
        if (item.stackWarning || (item.incomingCallCount === 0 && item.outgoingCallCount >= 2)) {
          lenses.push(
            new vscode.CodeLens(range, {
              title: "全景台 Studio",
              command: "flowsight.openSymbolInGraph",
              arguments: [item.symbolId, true],
            })
          );
        }
      }
      return lenses;
    } catch {
      return [];
    }
  }

  public async provideHover(
    document: vscode.TextDocument,
    position: vscode.Position,
    token?: vscode.CancellationToken
  ): Promise<vscode.Hover | null> {
    const enabled = vscode.workspace
      .getConfiguration("flowsight")
      .get<boolean>("enableHoverInfo", true);
    if (
      !enabled ||
      token?.isCancellationRequested ||
      this.daemon.isOffline() ||
      !isCppFileOrLanguage(document.languageId, document.fileName)
    ) {
      return null;
    }

    const lineText = position.line < document.lineCount ? document.lineAt(position.line).text : "";
    const extracted = extractCppTokenAtColumn(lineText, position.character);
    if (!extracted || !extracted.word || C_CPP_HOVER_STOPWORDS.has(extracted.word)) {
      return null;
    }
    const hoverRange = new vscode.Range(
      position.line,
      extracted.startCol,
      position.line,
      extracted.endCol
    );

    try {
      const info = await this.daemon.request<HoverInfoDto | null>(
        "hover/getSymbolInfo",
        {
          filePath: document.uri.fsPath,
          line1Based: position.line + 1,
          column0Based: extracted.startCol,
          word: extracted.qualifiedName ?? extracted.word,
        },
        600
      );
      if (token?.isCancellationRequested || !info?.markdown) {
        return null;
      }
      let content = info.markdown;
      if (info.kind === "FUNCTION") {
        if (info.symbolId) {
          const openGraphArgs = encodeURIComponent(JSON.stringify([info.symbolId]));
          const openStudioArgs = encodeURIComponent(JSON.stringify([info.symbolId, true]));
          content += `\n\n[⚡ 打开关系图](command:flowsight.openSymbolInGraph?${openGraphArgs}) · [🧭 打开全景台 Studio](command:flowsight.openSymbolInGraph?${openStudioArgs})`;
        } else {
          content += `\n\n[⚡ 打开关系图](command:flowsight.showRelationAtCursor) · [🧭 打开全景台 Studio](command:flowsight.openStudio)`;
        }
      }
      const md = new vscode.MarkdownString(content);
      md.isTrusted = {
        enabledCommands: [
          "flowsight.openSymbolInGraph",
          "flowsight.showRelationAtCursor",
          "flowsight.openStudio",
        ],
      };
      return new vscode.Hover(md, hoverRange);
    } catch {
      return null;
    }
  }

  public dispose(): void {
    for (const timer of this.clearTimers.values()) {
      clearTimeout(timer);
    }
    this.clearTimers.clear();
    this.editorChangeDisp.dispose();
    this.highlightDecoration.dispose();
    this._onDidChangeCodeLenses.dispose();
  }
}

const C_CPP_HOVER_STOPWORDS = new Set([
  "if", "else", "for", "while", "do", "switch", "case", "default", "break", "continue",
  "return", "goto", "sizeof", "alignof", "typeof", "struct", "union", "enum", "class",
  "typedef", "using", "namespace", "template", "typename", "public", "private", "protected",
  "virtual", "override", "final", "static", "extern", "inline", "constexpr", "const",
  "volatile", "mutable", "register", "auto", "void", "bool", "char", "short", "int",
  "long", "float", "double", "signed", "unsigned", "true", "false", "NULL", "nullptr",
  "this", "new", "delete", "try", "catch", "throw", "noexcept", "operator", "friend",
  "include", "define", "ifdef", "ifndef", "endif", "elif", "undef", "pragma",
]);
