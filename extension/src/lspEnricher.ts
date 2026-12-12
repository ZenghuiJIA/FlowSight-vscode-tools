import * as fs from "fs";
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
 * Single `prepareCallHierarchy` round-trip that fetches both outgoing & incoming calls in parallel.
 */
export async function queryActiveLspAllCalls(
  symbol: SymbolNodeDto
): Promise<{ outgoing: LspCallCandidate[]; incoming: LspCallCandidate[] }> {
  const enabled = vscode.workspace
    .getConfiguration("flowsight")
    .get<boolean>("enableLspEnrichment", true);
  if (!enabled || !symbol.absPath || symbol.isExternal) {
    return { outgoing: [], incoming: [] };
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
      900
    );
    if (!items || items.length === 0) {
      return { outgoing: [], incoming: [] };
    }

    const [outRaw, inRaw] = await Promise.all([
      withTimeout(
        vscode.commands.executeCommand<vscode.CallHierarchyOutgoingCall[]>(
          "vscode.provideOutgoingCalls",
          items[0]
        ),
        900
      ),
      withTimeout(
        vscode.commands.executeCommand<vscode.CallHierarchyIncomingCall[]>(
          "vscode.provideIncomingCalls",
          items[0]
        ),
        900
      ),
    ]);

    const mapCalls = (
      calls: Array<vscode.CallHierarchyOutgoingCall | vscode.CallHierarchyIncomingCall> | undefined,
      direction: "outgoing" | "incoming"
    ): LspCallCandidate[] => {
      if (!calls || calls.length === 0) return [];
      const out: LspCallCandidate[] = [];
      for (const c of calls) {
        const targetItem = "to" in c ? c.to : (c as vscode.CallHierarchyIncomingCall).from;
        if (!targetItem) continue;
        const cleanName = targetItem.name.includes("operator()")
          ? targetItem.name.slice(0, targetItem.name.indexOf("operator()") + "operator()".length).trim()
          : targetItem.name.split("(")[0].trim();
        out.push({
          name: cleanName,
          filePath: targetItem.uri.fsPath,
          line1Based: targetItem.selectionRange.start.line + 1,
          direction,
          detail: targetItem.detail || undefined,
        });
      }
      return out;
    };

    return {
      outgoing: mapCalls(outRaw, "outgoing"),
      incoming: mapCalls(inRaw, "incoming"),
    };
  } catch {
    return { outgoing: [], incoming: [] };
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
      600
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
  const lineIdx = Math.max(0, (symbol.nameLine || symbol.lineStart) - 1);
  let targetCol = Math.max(0, symbol.nameCol || 0);
  try {
    let lineText: string | null = null;
    const openDoc = vscode.workspace.textDocuments.find(
      (d) => d.uri.fsPath.toLowerCase() === symbol.absPath.toLowerCase()
    );
    if (openDoc && lineIdx < openDoc.lineCount) {
      lineText = openDoc.lineAt(lineIdx).text;
    } else if (fs.existsSync(symbol.absPath)) {
      const raw = fs.readFileSync(symbol.absPath, "utf8");
      const lines = raw.split(/\r?\n/);
      if (lineIdx < lines.length) {
        lineText = lines[lineIdx];
      }
    }
    if (lineText) {
      const clsParts = symbol.qualifiedName.split("::");
      const clsName = clsParts.length >= 2 ? clsParts[clsParts.length - 2] : "";
      const clsCol = clsName ? lineText.indexOf(`${clsName}::`) : -1;
      if (clsCol >= 0) {
        targetCol = clsCol;
      }
    }
  } catch {
    // fallback to nameCol
  }
  const pos = new vscode.Position(lineIdx, targetCol);

  try {
    const items = await withTimeout(
      vscode.commands.executeCommand<vscode.TypeHierarchyItem[]>(
        "vscode.prepareTypeHierarchy",
        uri,
        pos
      ),
      850
    );
    if (!items || items.length === 0) {
      return [];
    }
    const subs = await withTimeout(
      vscode.commands.executeCommand<vscode.TypeHierarchyItem[]>(
        "vscode.provideTypeHierarchySubtypes",
        items[0]
      ),
      850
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
