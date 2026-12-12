import * as vscode from "vscode";
import { SymbolNodeDto } from "./types";

export interface LspCallCandidate {
  name: string;
  filePath: string;
  line1Based: number;
  direction: "incoming" | "outgoing" | "subtype";
  detail?: string;
}

/**
 * Optional non-blocking enrichment using VS Code's active C/C++ LSP (clangd or ms-vscode.cpptools).
 * Strictly bounded by a 400ms wall-clock budget and silently no-ops if no LSP provider is active.
 */
export async function queryActiveLspCalls(
  symbol: SymbolNodeDto,
  direction: "outgoing" | "incoming"
): Promise<LspCallCandidate[]> {
  const enabled = vscode.workspace
    .getConfiguration("flowsight")
    .get<boolean>("enableLspEnrichment", true);
  if (!enabled || !symbol.absPath || symbol.isExternal) {
    return [];
  }

  const uri = vscode.Uri.file(symbol.absPath);
  const pos = new vscode.Position(
    Math.max(0, (symbol.nameLine || symbol.lineStart) - 1),
    Math.max(0, symbol.nameCol || 0)
  );

  try {
    const items = await withTimeout(
      vscode.commands.executeCommand<vscode.CallHierarchyItem[]>(
        "vscode.prepareCallHierarchy",
        uri,
        pos
      ),
      400
    );
    if (!items || items.length === 0) {
      return [];
    }

    const command =
      direction === "outgoing"
        ? "vscode.provideOutgoingCalls"
        : "vscode.provideIncomingCalls";

    const calls = await withTimeout(
      vscode.commands.executeCommand<
        Array<vscode.CallHierarchyOutgoingCall | vscode.CallHierarchyIncomingCall>
      >(command, items[0]),
      400
    );
    if (!calls || calls.length === 0) {
      return [];
    }

    const out: LspCallCandidate[] = [];
    for (const c of calls) {
      const targetItem =
        "to" in c ? c.to : (c as vscode.CallHierarchyIncomingCall).from;
      if (!targetItem) continue;
      const cleanName = targetItem.name.split("(")[0].trim();
      out.push({
        name: cleanName,
        filePath: targetItem.uri.fsPath,
        line1Based: targetItem.selectionRange.start.line + 1,
        direction,
        detail: targetItem.detail || undefined,
      });
    }
    return out;
  } catch {
    return [];
  }
}

export async function queryLspDefinitionAtPosition(
  uri: vscode.Uri,
  pos: vscode.Position
): Promise<{ filePath: string; line1Based: number } | null> {
  const enabled = vscode.workspace
    .getConfiguration("flowsight")
    .get<boolean>("enableLspEnrichment", true);
  if (!enabled) {
    return null;
  }
  try {
    const res = await withTimeout(
      vscode.commands.executeCommand<Array<vscode.Location | vscode.LocationLink>>(
        "vscode.executeDefinitionProvider",
        uri,
        pos
      ),
      250
    );
    if (!res || res.length === 0) {
      return null;
    }
    const first = res[0];
    if ("targetUri" in first) {
      return {
        filePath: first.targetUri.fsPath,
        line1Based: first.targetRange.start.line + 1,
      };
    }
    return {
      filePath: first.uri.fsPath,
      line1Based: first.range.start.line + 1,
    };
  } catch {
    return null;
  }
}

export async function queryLspTypeSubtypes(
  symbol: SymbolNodeDto
): Promise<LspCallCandidate[]> {
  const enabled = vscode.workspace
    .getConfiguration("flowsight")
    .get<boolean>("enableLspEnrichment", true);
  if (!enabled || !symbol.absPath || symbol.isExternal || !symbol.qualifiedName.includes("::")) {
    return [];
  }

  const uri = vscode.Uri.file(symbol.absPath);
  const pos = new vscode.Position(
    Math.max(0, (symbol.nameLine || symbol.lineStart) - 1),
    Math.max(0, symbol.nameCol || 0)
  );

  try {
    const items = await withTimeout(
      vscode.commands.executeCommand<vscode.TypeHierarchyItem[]>(
        "vscode.prepareTypeHierarchy",
        uri,
        pos
      ),
      350
    );
    if (!items || items.length === 0) {
      return [];
    }
    const subs = await withTimeout(
      vscode.commands.executeCommand<vscode.TypeHierarchyItem[]>(
        "vscode.provideTypeHierarchySubtypes",
        items[0]
      ),
      350
    );
    if (!subs || subs.length === 0) {
      return [];
    }
    return subs.map((s) => ({
      name: s.name,
      filePath: s.uri.fsPath,
      line1Based: s.selectionRange.start.line + 1,
      direction: "subtype" as const,
      detail: s.detail || undefined,
    }));
  } catch {
    return [];
  }
}

function withTimeout<T>(thenable: Thenable<T>, ms: number): Promise<T | undefined> {
  return new Promise((resolve) => {
    let settled = false;
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        resolve(undefined);
      }
    }, ms);

    Promise.resolve(thenable).then(
      (val) => {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          resolve(val);
        }
      },
      () => {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          resolve(undefined);
        }
      }
    );
  });
}
