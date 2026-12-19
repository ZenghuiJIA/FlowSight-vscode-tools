import * as fs from "node:fs";
import * as vscode from "vscode";
import {
  cleanLspSymbolName,
  normalizeFsPath,
  stripTemplateArgs,
  toWorkspaceRelPath,
} from "./cursorHelpers";
import { LspHintItem, SymbolNodeDto } from "./types";

export interface LspCallCandidate extends LspHintItem {
  direction: "incoming" | "outgoing" | "subtype";
}

function getWorkspaceRootPaths(): string[] {
  return (vscode.workspace.workspaceFolders ?? []).map((f) => f.uri.fsPath);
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
  const wsRoots = getWorkspaceRootPaths();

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

    const mapOutgoing = (
      calls: vscode.CallHierarchyOutgoingCall[] | undefined
    ): LspCallCandidate[] => {
      if (!calls || calls.length === 0) return [];
      const out: LspCallCandidate[] = [];
      for (const c of calls) {
        const targetItem = c.to;
        if (!targetItem) continue;
        const cleaned = cleanLspSymbolName(targetItem.name, targetItem.detail);
        if (!cleaned.name) continue;
        const filePath = targetItem.uri.fsPath;
        const callSiteLine1Based =
          c.fromRanges && c.fromRanges.length > 0
            ? c.fromRanges[0].start.line + 1
            : undefined;
        out.push({
          name: cleaned.name,
          qualifiedName: cleaned.qualifiedName,
          filePath,
          relFile: toWorkspaceRelPath(filePath, wsRoots),
          line1Based: targetItem.selectionRange.start.line + 1,
          callSiteLine1Based,
          direction: "outgoing",
          detail: targetItem.detail || undefined,
        });
      }
      return out;
    };

    const mapIncoming = (
      calls: vscode.CallHierarchyIncomingCall[] | undefined
    ): LspCallCandidate[] => {
      if (!calls || calls.length === 0) return [];
      const out: LspCallCandidate[] = [];
      for (const c of calls) {
        const targetItem = c.from;
        if (!targetItem) continue;
        const cleaned = cleanLspSymbolName(targetItem.name, targetItem.detail);
        if (!cleaned.name) continue;
        const filePath = targetItem.uri.fsPath;
        const callSiteLine1Based =
          c.fromRanges && c.fromRanges.length > 0
            ? c.fromRanges[0].start.line + 1
            : undefined;
        out.push({
          name: cleaned.name,
          qualifiedName: cleaned.qualifiedName,
          filePath,
          relFile: toWorkspaceRelPath(filePath, wsRoots),
          line1Based: targetItem.selectionRange.start.line + 1,
          callSiteLine1Based,
          direction: "incoming",
          detail: targetItem.detail || undefined,
        });
      }
      return out;
    };

    return {
      outgoing: mapOutgoing(outRaw),
      incoming: mapIncoming(inRaw),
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
      const range = first.targetSelectionRange ?? first.targetRange;
      return {
        filePath: first.targetUri.fsPath,
        line1Based: range.start.line + 1,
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

function readSourceLines(absPath: string): string[] | null {
  const normTarget = normalizeFsPath(absPath).toLowerCase();
  const openDoc = vscode.workspace.textDocuments.find(
    (d) => normalizeFsPath(d.uri.fsPath).toLowerCase() === normTarget
  );
  if (openDoc) {
    return openDoc.getText().split(/\r?\n/);
  }
  if (fs.existsSync(absPath)) {
    try {
      return fs.readFileSync(absPath, "utf8").split(/\r?\n/);
    } catch {
      return null;
    }
  }
  return null;
}

function locateEnclosingClassPosition(
  lines: string[],
  methodLineIdx: number,
  clsName: string
): { line: number; col: number } | null {
  if (!clsName || methodLineIdx < 0 || methodLineIdx >= lines.length) {
    return null;
  }
  // 1. Out-of-line definition: `void ClassName::method(...)`
  const curLine = lines[methodLineIdx] ?? "";
  const qualIdx = curLine.indexOf(`${clsName}::`);
  if (qualIdx >= 0) {
    return { line: methodLineIdx, col: qualIdx };
  }

  // 2. Inline virtual method inside `class ClassName { ... }` or `struct ClassName { ... }`
  const escaped = clsName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const declRe = new RegExp(`\\b(?:class|struct)\\s+(?:[A-Za-z_][A-Za-z0-9_()]*\\s+)*(${escaped})\\b`);
  const minLine = Math.max(0, methodLineIdx - 500);
  for (let l = methodLineIdx; l >= minLine; l--) {
    const text = lines[l] ?? "";
    // Ignore forward declarations ending with `;` before `{`
    if (text.trimEnd().endsWith(";") && !text.includes("{")) {
      continue;
    }
    const m = declRe.exec(text);
    if (m && m[1]) {
      const col = text.indexOf(m[1], m.index);
      if (col >= 0) {
        return { line: l, col };
      }
    }
  }
  return null;
}

function findOverridingMethodInSymbols(
  rawSymbols: Array<vscode.DocumentSymbol | vscode.SymbolInformation>,
  derivedClassName: string,
  targetMethodName: string,
  fallbackFilePath: string
): { filePath: string; line1Based: number } | null {
  const cleanDerived = stripTemplateArgs(derivedClassName).split("::").pop()?.trim() || derivedClassName;

  const isMethodKind = (kind: vscode.SymbolKind) =>
    kind === vscode.SymbolKind.Method ||
    kind === vscode.SymbolKind.Function ||
    kind === vscode.SymbolKind.Constructor;

  // DocumentSymbol tree form
  const searchDocSymbols = (
    nodes: vscode.DocumentSymbol[],
    insideTargetClass: boolean
  ): { filePath: string; line1Based: number } | null => {
    for (const node of nodes) {
      const nodeClean = cleanLspSymbolName(node.name);
      const isClassLike =
        node.kind === vscode.SymbolKind.Class || node.kind === vscode.SymbolKind.Struct;
      const matchesClass =
        isClassLike &&
        (nodeClean.name === cleanDerived || stripTemplateArgs(node.name).trim() === cleanDerived);

      if (insideTargetClass && isMethodKind(node.kind) && nodeClean.name === targetMethodName) {
        return {
          filePath: fallbackFilePath,
          line1Based: node.selectionRange.start.line + 1,
        };
      }
      // Out-of-line `Derived::method` at namespace/top level
      if (
        !isClassLike &&
        isMethodKind(node.kind) &&
        nodeClean.name === targetMethodName &&
        nodeClean.qualifiedName &&
        (nodeClean.qualifiedName === `${cleanDerived}::${targetMethodName}` ||
          nodeClean.qualifiedName.endsWith(`::${cleanDerived}::${targetMethodName}`))
      ) {
        return {
          filePath: fallbackFilePath,
          line1Based: node.selectionRange.start.line + 1,
        };
      }
      if (node.children && node.children.length > 0) {
        const hit = searchDocSymbols(node.children, insideTargetClass || matchesClass);
        if (hit) return hit;
      }
    }
    return null;
  };

  if (rawSymbols.length > 0 && "selectionRange" in rawSymbols[0]) {
    return searchDocSymbols(rawSymbols as vscode.DocumentSymbol[], false);
  }

  // Flat SymbolInformation fallback
  for (const sym of rawSymbols as vscode.SymbolInformation[]) {
    if (!isMethodKind(sym.kind)) continue;
    const cleaned = cleanLspSymbolName(sym.name, sym.containerName);
    const containerBase = sym.containerName
      ? stripTemplateArgs(sym.containerName).split("::").pop()?.trim()
      : undefined;
    const qualEnds =
      cleaned.qualifiedName === `${cleanDerived}::${targetMethodName}` ||
      Boolean(cleaned.qualifiedName?.endsWith(`::${cleanDerived}::${targetMethodName}`));
    if (cleaned.name === targetMethodName && (containerBase === cleanDerived || qualEnds)) {
      return {
        filePath: sym.location.uri.fsPath,
        line1Based: sym.location.range.start.line + 1,
      };
    }
  }

  return null;
}

/**
 * Resolve C++ virtual method overrides in derived classes via LSP Type Hierarchy + Document Symbols.
 * Never emits raw derived class names (`DerivedClass`) as fake outgoing calls — only emits verified
 * overriding methods (`DerivedClass::method`) with exact method line numbers!
 */
export async function queryLspTypeSubtypes(
  symbol: SymbolNodeDto
): Promise<LspCallCandidate[]> {
  const enabled = vscode.workspace
    .getConfiguration("flowsight")
    .get<boolean>("enableLspEnrichment", true);
  if (!enabled || !symbol.absPath || symbol.isExternal || !symbol.qualifiedName.includes("::")) {
    return [];
  }

  const clsParts = stripTemplateArgs(symbol.qualifiedName).split("::");
  const clsName = clsParts.length >= 2 ? clsParts[clsParts.length - 2].trim() : "";
  if (!clsName) {
    return [];
  }

  const uri = vscode.Uri.file(symbol.absPath);
  const methodLineIdx = Math.max(0, (symbol.nameLine || symbol.lineStart) - 1);
  const lines = readSourceLines(symbol.absPath);
  const clsPos = lines ? locateEnclosingClassPosition(lines, methodLineIdx, clsName) : null;
  if (!clsPos) {
    return [];
  }
  const pos = new vscode.Position(clsPos.line, clsPos.col);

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

    const wsRoots = getWorkspaceRootPaths();
    const limitedSubs = subs.slice(0, 12);
    const resolved = await Promise.all(
      limitedSubs.map(async (sub): Promise<LspCallCandidate | null> => {
        const docSyms = await withTimeout(
          vscode.commands.executeCommand<Array<vscode.DocumentSymbol | vscode.SymbolInformation>>(
            "vscode.executeDocumentSymbolProvider",
            sub.uri
          ),
          600
        );
        if (!docSyms || docSyms.length === 0) {
          return null;
        }
        const hit = findOverridingMethodInSymbols(
          docSyms,
          sub.name,
          symbol.name,
          sub.uri.fsPath
        );
        if (!hit) {
          return null;
        }
        const cleanSub = stripTemplateArgs(sub.name).trim();
        const qualifiedName = `${cleanSub}::${symbol.name}`;
        return {
          name: symbol.name,
          qualifiedName,
          filePath: hit.filePath,
          relFile: toWorkspaceRelPath(hit.filePath, wsRoots),
          line1Based: hit.line1Based,
          direction: "subtype",
          detail: qualifiedName,
        };
      })
    );

    return resolved.filter((item): item is LspCallCandidate => item !== null);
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
