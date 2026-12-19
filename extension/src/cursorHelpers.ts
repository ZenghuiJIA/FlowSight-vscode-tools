import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { LspHintItem, SymbolNodeDto } from "./types";

/**
 * Determine whether missing `media/assets/index.js` is caused by an in-place VS Code
 * extension upgrade/uninstall (requiring a window reload) rather than an unbuilt dev repo checkout.
 */
export function isExtensionUpgradedOrReplaced(extensionPath: string): boolean {
  if (!extensionPath || !fs.existsSync(extensionPath)) {
    return true;
  }
  if (!fs.existsSync(path.join(extensionPath, "package.json"))) {
    return true;
  }
  const selfBase = path.basename(extensionPath);
  const parentDir = path.dirname(extensionPath);
  try {
    const siblings = fs.readdirSync(parentDir);
    const hasOtherInstalledVersion = siblings.some(
      (name) => name !== selfBase && /^flowsight\.flowsight-/i.test(name)
    );
    if (hasOtherInstalledVersion) {
      return true;
    }
  } catch {
    // ignore unreadable parent directory
  }

  const isDevCheckout =
    fs.existsSync(path.join(extensionPath, "..", "webview-ui", "package.json")) ||
    fs.existsSync(path.join(extensionPath, "src", "extension.ts"));
  return !isDevCheckout;
}

export function expandConfiguredDaemonPath(
  rawConfigPath: string,
  workspaceRoot?: string
): string {
  let p = rawConfigPath.trim();
  if (!p) {
    return "";
  }
  if ((p.startsWith('"') && p.endsWith('"')) || (p.startsWith("'") && p.endsWith("'"))) {
    p = p.slice(1, -1).trim();
  }
  if (!p) {
    return "";
  }
  if (p === "~") {
    p = os.homedir();
  } else if (p.startsWith("~/") || p.startsWith("~\\")) {
    p = path.join(os.homedir(), p.slice(2));
  }
  if (workspaceRoot) {
    p = p.replace(/\$\{workspaceFolder\}/g, workspaceRoot);
  }
  return path.normalize(p);
}

export const CPP_FILE_EXT_RE =
  /\.(c|cc|cpp|cxx|c\+\+|cu|cuh|m|mm|h|hh|hpp|hxx|inl|ipp|tpp|inc|ixx)$/i;

export const CPP_LANGUAGE_IDS = new Set([
  "c",
  "cpp",
  "cuda-cpp",
  "objective-c",
  "objective-cpp",
]);

const SIMPLE_IDENT_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;

// Ordered longest-first so multi-char C++ operators match before prefixes (e.g. `<=>` before `<=` before `<`)
const CPP_SYMBOL_OPERATORS = [
  "->*",
  "<=>",
  "<<=",
  ">>=",
  "()",
  "[]",
  "==",
  "!=",
  "<=",
  ">=",
  "<<",
  ">>",
  "&&",
  "||",
  "++",
  "--",
  "+=",
  "-=",
  "*=",
  "/=",
  "%=",
  "&=",
  "|=",
  "^=",
  "->",
  "+",
  "-",
  "*",
  "/",
  "%",
  "^",
  "&",
  "|",
  "~",
  "!",
  "=",
  "<",
  ">",
  ",",
];

const CPP_NAMED_OPERATORS_RE =
  /^operator(?:\s+(?:new\s*\[\s*\]|delete\s*\[\s*\]|new|delete|co_await|[A-Za-z_][A-Za-z0-9_]*(?:\s*[*&]+)?))$/;

export function isCppFileOrLanguage(languageId: string, fileName: string): boolean {
  return CPP_LANGUAGE_IDS.has(languageId) || CPP_FILE_EXT_RE.test(fileName);
}

/**
 * Strip balanced `<...>` template argument lists from a scope/symbol fragment
 * (while preserving `operator<`, `operator<<`, `operator<=`, `operator<=>`).
 */
export function stripTemplateArgs(input: string): string {
  let out = "";
  let depth = 0;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === "<") {
      // Preserve `operator<`, `operator<<`, `operator<=`, `operator<=>`
      const prev = out.trimEnd();
      if (depth === 0 && /\boperator$/.test(prev)) {
        out += ch;
        continue;
      }
      depth++;
      continue;
    }
    if (ch === ">" && depth > 0) {
      depth--;
      continue;
    }
    if (depth === 0) {
      out += ch;
    }
  }
  return out;
}

function normalizeOperatorToken(raw: string): string | undefined {
  const collapsed = raw.trim().replace(/\s+/g, " ");
  if (!collapsed.startsWith("operator")) {
    return undefined;
  }
  const rest = collapsed.slice("operator".length).trim();
  if (!rest) {
    return undefined;
  }
  const noSpaceRest = rest.replace(/\s+/g, "");
  for (const op of CPP_SYMBOL_OPERATORS) {
    if (noSpaceRest === op) {
      return `operator${op}`;
    }
  }
  if (CPP_NAMED_OPERATORS_RE.test(collapsed)) {
    return collapsed.replace(/\s*\[\s*\]$/, "[]");
  }
  return undefined;
}

function parseTerminalMember(rawMember: string): string | undefined {
  const trimmed = stripTemplateArgs(rawMember).trim();
  if (!trimmed) {
    return undefined;
  }
  if (SIMPLE_IDENT_RE.test(trimmed)) {
    return trimmed;
  }
  if (trimmed.startsWith("~")) {
    const dtor = trimmed.slice(1).trim();
    if (SIMPLE_IDENT_RE.test(dtor)) {
      return `~${dtor}`;
    }
    return undefined;
  }
  if (trimmed.startsWith("operator")) {
    return normalizeOperatorToken(trimmed);
  }
  return undefined;
}

export interface ParsedCppToken {
  /** Terminal unqualified identifier expected by `flowsightd` (`bar`, `~Foo`, `operator()`). */
  word: string;
  /** Scope-qualified name when C++ `::` qualifiers are present (`ns::Foo::bar`). */
  qualifiedName?: string;
  /** 0-based character offset of the terminal member within the input/selection. */
  memberOffset: number;
}

/**
 * Parse a user-selected C/C++ token (`uart_init`, `ns::Class::method`, `~Worker`,
 * `Foo::~Foo`, `operator==`, `Foo::operator()`), rejecting full call expressions
 * with arguments like `uart_init(void)`.
 */
export function parseCppSelection(selectedText: string): ParsedCppToken | undefined {
  const leadingWs = selectedText.length - selectedText.trimStart().length;
  const trimmed = selectedText.trim();
  if (!trimmed) {
    return undefined;
  }

  // Reject statements/expressions with non-operator parentheses, semicolons, etc.
  if (/[;{}]/.test(trimmed)) {
    return undefined;
  }

  const lastScopeIdx = trimmed.lastIndexOf("::");
  if (lastScopeIdx < 0) {
    const word = parseTerminalMember(trimmed);
    if (!word) {
      return undefined;
    }
    return { word, memberOffset: leadingWs };
  }

  const scopePrefixRaw = trimmed.slice(0, lastScopeIdx).trim();
  const memberRaw = trimmed.slice(lastScopeIdx + 2);
  const memberLeadWs = memberRaw.length - memberRaw.trimStart().length;
  const word = parseTerminalMember(memberRaw);
  if (!word) {
    return undefined;
  }

  if (!scopePrefixRaw) {
    // Global scope `::foo`
    return {
      word,
      memberOffset: leadingWs + lastScopeIdx + 2 + memberLeadWs,
    };
  }

  const scopeSegments = stripTemplateArgs(scopePrefixRaw)
    .split("::")
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  if (scopeSegments.length === 0 || !scopeSegments.every((s) => SIMPLE_IDENT_RE.test(s))) {
    return undefined;
  }

  const qualifiedName = `${scopeSegments.join("::")}::${word}`;
  return {
    word,
    qualifiedName,
    memberOffset: leadingWs + lastScopeIdx + 2 + memberLeadWs,
  };
}

/**
 * Extract clean C/C++ identifier or qualified C++ symbol from an editor selection.
 * Preserves backward compatibility for simple identifiers while supporting `Class::method`,
 * `~Destructor`, and `operator()` / `operator==`.
 */
export function pickIdentifierFromSelection(selectedText: string): string | undefined {
  const parsed = parseCppSelection(selectedText);
  if (!parsed) {
    return undefined;
  }
  return parsed.qualifiedName ?? parsed.word;
}

export interface LineTokenAtColumn {
  word: string;
  qualifiedName?: string;
  startCol: number;
  endCol: number;
}

/**
 * Extract the C/C++ symbol at `col0Based` within a single source line, recognizing:
 * - `~Destructor` (whether cursor is on `~` or the class name after `~`)
 * - `operator==`, `operator()`, `operator[]`, `operator<<`, etc.
 * - `ns::Class::method` (when cursor is on `::` or `method`, attaches `qualifiedName`;
 *   when cursor is explicitly on `Class` before `::`, resolves `Class` so type inspection works).
 */
export function extractCppTokenAtColumn(
  lineText: string,
  col0Based: number
): LineTokenAtColumn | undefined {
  if (!lineText) {
    return undefined;
  }
  const clampedCol = Math.max(0, Math.min(lineText.length, col0Based));

  // 1. Check `operator<op>` spans on this line so hovering/clicking `operator` or `==`/`()` works
  const opRegex = /\boperator\s*(?:new\s*\[\s*\]|delete\s*\[\s*\]|new\b|delete\b|co_await\b|\(\s*\)|\[\s*\]|->\*|<=>|<<=|>>=|==|!=|<=|>=|<<|>>|&&|\|\||\+\+|--|\+=|-=|\*=|\/=|%=|&=|\|=|\^=|->|[+\-*/%^&|~!=<>,])/g;
  let opMatch: RegExpExecArray | null;
  while ((opMatch = opRegex.exec(lineText)) !== null) {
    const start = opMatch.index;
    const end = start + opMatch[0].length;
    if (clampedCol >= start && clampedCol <= end) {
      const normOp = normalizeOperatorToken(opMatch[0]);
      if (normOp) {
        const qual = extractLeadingScopeQualifier(lineText, start);
        return {
          word: normOp,
          qualifiedName: qual ? `${qual}::${normOp}` : undefined,
          startCol: start,
          endCol: end,
        };
      }
    }
  }

  // 2. If cursor sits directly on `::`, snap right to the member after `::`
  let probeCol = clampedCol;
  if (lineText.slice(clampedCol, clampedCol + 2) === "::") {
    probeCol = clampedCol + 2;
  } else if (clampedCol > 0 && lineText.slice(clampedCol - 1, clampedCol + 1) === "::") {
    probeCol = clampedCol + 1;
  } else if (clampedCol >= 2 && lineText.slice(clampedCol - 2, clampedCol) === "::") {
    probeCol = clampedCol;
  }

  // 3. If cursor sits on `~` before an identifier, include `~`
  if (lineText[probeCol] === "~" && /[A-Za-z_]/.test(lineText[probeCol + 1] ?? "")) {
    let end = probeCol + 1;
    while (end < lineText.length && /[A-Za-z0-9_]/.test(lineText[end])) {
      end++;
    }
    const word = lineText.slice(probeCol, end);
    const qual = extractLeadingScopeQualifier(lineText, probeCol);
    return {
      word,
      qualifiedName: qual ? `${qual}::${word}` : undefined,
      startCol: probeCol,
      endCol: end,
    };
  }

  // 4. Find identifier at `probeCol` (or immediately left of `probeCol`)
  const isIdentChar = (c: string | undefined) => Boolean(c && /[A-Za-z0-9_]/.test(c));
  let idx = probeCol;
  if (!isIdentChar(lineText[idx])) {
    if (idx > 0 && isIdentChar(lineText[idx - 1])) {
      idx = idx - 1;
    } else {
      return undefined;
    }
  }
  let start = idx;
  while (start > 0 && isIdentChar(lineText[start - 1])) {
    start--;
  }
  if (!/[A-Za-z_]/.test(lineText[start])) {
    return undefined;
  }
  let end = idx + 1;
  while (end < lineText.length && isIdentChar(lineText[end])) {
    end++;
  }

  // Check if preceded by `~` (destructor `~Foo` or `Foo::~Foo`)
  let dtorStart = start;
  let prefixCheck = start - 1;
  while (prefixCheck >= 0 && (lineText[prefixCheck] === " " || lineText[prefixCheck] === "\t")) {
    prefixCheck--;
  }
  let isDtor = false;
  if (prefixCheck >= 0 && lineText[prefixCheck] === "~") {
    // Ensure `~` is destructor token, not binary/bitwise complement on an expression like `x = ~mask`
    let beforeTilde = prefixCheck - 1;
    while (beforeTilde >= 0 && (lineText[beforeTilde] === " " || lineText[beforeTilde] === "\t")) {
      beforeTilde--;
    }
    const prevTwo = beforeTilde >= 1 ? lineText.slice(beforeTilde - 1, beforeTilde + 1) : "";
    const nextNonWs = lineText.slice(end).trimStart();
    if (prevTwo === "::" || beforeTilde < 0 || nextNonWs.startsWith("(")) {
      isDtor = true;
      dtorStart = prefixCheck;
    }
  }

  const baseIdent = lineText.slice(start, end);
  const word = isDtor ? `~${baseIdent}` : baseIdent;

  // Check if `word` itself is `operator` right before an operator symbol when cursor was at start
  if (!isDtor && word === "operator") {
    opRegex.lastIndex = start;
    const m = opRegex.exec(lineText);
    if (m && m.index === start) {
      const normOp = normalizeOperatorToken(m[0]);
      if (normOp) {
        const qual = extractLeadingScopeQualifier(lineText, start);
        return {
          word: normOp,
          qualifiedName: qual ? `${qual}::${normOp}` : undefined,
          startCol: start,
          endCol: start + m[0].length,
        };
      }
    }
  }

  const qual = extractLeadingScopeQualifier(lineText, dtorStart);
  return {
    word,
    qualifiedName: qual ? `${qual}::${word}` : undefined,
    startCol: start,
    endCol: end,
  };
}

function extractLeadingScopeQualifier(lineText: string, memberStart: number): string | undefined {
  let cursor = memberStart;
  const segments: string[] = [];

  while (cursor >= 2) {
    let ws = cursor - 1;
    while (ws >= 0 && (lineText[ws] === " " || lineText[ws] === "\t")) {
      ws--;
    }
    if (ws < 1 || lineText[ws] !== ":" || lineText[ws - 1] !== ":") {
      break;
    }
    let segEnd = ws - 2;
    while (segEnd >= 0 && (lineText[segEnd] === " " || lineText[segEnd] === "\t")) {
      segEnd--;
    }
    // Skip balanced `<...>` template arguments on scope qualifier (e.g. `Box<int>::get`)
    if (segEnd >= 0 && lineText[segEnd] === ">") {
      let depth = 1;
      segEnd--;
      while (segEnd >= 0 && depth > 0) {
        if (lineText[segEnd] === ">") depth++;
        else if (lineText[segEnd] === "<") depth--;
        segEnd--;
      }
      while (segEnd >= 0 && (lineText[segEnd] === " " || lineText[segEnd] === "\t")) {
        segEnd--;
      }
    }
    if (segEnd < 0 || !/[A-Za-z0-9_]/.test(lineText[segEnd])) {
      break;
    }
    let segStart = segEnd;
    while (segStart > 0 && /[A-Za-z0-9_]/.test(lineText[segStart - 1])) {
      segStart--;
    }
    const ident = lineText.slice(segStart, segEnd + 1);
    if (!SIMPLE_IDENT_RE.test(ident)) {
      break;
    }
    segments.unshift(ident);
    cursor = segStart;
  }

  return segments.length > 0 ? segments.join("::") : undefined;
}

/**
 * Locate the best 0-based column on a target line for editor cursor placement
 * (prefers exact `symbolName` identifier token, otherwise first non-whitespace char).
 */
export function findIdentifierColumnInLine(lineText: string, symbolName?: string): number {
  if (!lineText) {
    return 0;
  }
  if (symbolName) {
    const bare = symbolName.includes("::")
      ? symbolName.slice(symbolName.lastIndexOf("::") + 2).trim()
      : symbolName.trim();
    if (bare) {
      const escaped = bare.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const re = SIMPLE_IDENT_RE.test(bare) ? new RegExp(`\\b${escaped}\\b`) : new RegExp(escaped);
      const m = re.exec(lineText);
      if (m) {
        return m.index;
      }
    }
  }
  const nonWs = lineText.search(/\S/);
  return nonWs >= 0 ? nonWs : 0;
}

/**
 * Normalize filesystem paths across Windows (`F:\...`, `f:\...`, `\\?\F:\...`, `\\?\UNC\server\share\...`)
 * and POSIX (`/home/...`), converting backslashes to `/`, stripping `\\?\` prefixes, and
 * lowercasing Windows drive letters.
 */
export function normalizeFsPath(rawPath: string): string {
  const trimmed = rawPath.trim();
  if (!trimmed) {
    return "";
  }
  let p = trimmed.replace(/\\/g, "/");
  if (/^\/\/\?\/unc\//i.test(p)) {
    p = "//" + p.slice(8);
  } else if (/^\/\/\?\//.test(p)) {
    p = p.slice(4);
  }
  const isUnc = p.startsWith("//");
  p = (isUnc ? "//" : "") + p.slice(isUnc ? 2 : 0).replace(/\/+/g, "/");
  if (p.length > 1 && p.endsWith("/") && !/^[A-Za-z]:\/$/.test(p)) {
    p = p.slice(0, -1);
  }
  if (/^[A-Za-z]:(\/|$)/.test(p)) {
    p = p[0].toLowerCase() + p.slice(1);
  }
  return p;
}

function normalizePathKey(rawPath: string): string {
  const norm = normalizeFsPath(rawPath);
  if (!norm) {
    return "";
  }
  // Case-fold on Windows/macOS or whenever Comparing Windows drive/UNC paths
  if (process.platform !== "linux" || /^[a-z]:\//.test(norm)) {
    return norm.toLowerCase();
  }
  return norm;
}

export function isAbsoluteNormalizedPath(normPath: string): boolean {
  return normPath.startsWith("/") || /^[a-zA-Z]:\//.test(normPath);
}

/**
 * Safe cross-platform file equivalence check:
 * - Guards empty strings and virtual labels (`<external>`, `external/...` without real path)
 * - Compares full normalized paths, or allows a relative path to match an absolute path
 *   ONLY on a strict `/` directory boundary (`usb_uart.c` NEVER matches `uart.c`).
 */
export function arePathsSameOrSuffix(pathA: string, pathB: string): boolean {
  const a = normalizePathKey(pathA);
  const b = normalizePathKey(pathB);
  if (!a || !b) {
    return false;
  }
  if (a.startsWith("<") || b.startsWith("<")) {
    return false;
  }
  if (a === b) {
    return true;
  }
  const aAbs = isAbsoluteNormalizedPath(a);
  const bAbs = isAbsoluteNormalizedPath(b);
  if (aAbs && !bAbs) {
    const cleanRel = b.replace(/^\.\//, "");
    return Boolean(cleanRel) && a.endsWith(`/${cleanRel}`);
  }
  if (bAbs && !aAbs) {
    const cleanRel = a.replace(/^\.\//, "");
    return Boolean(cleanRel) && b.endsWith(`/${cleanRel}`);
  }
  return false;
}

export function toWorkspaceRelPath(
  filePath: string,
  workspaceRoots: readonly string[]
): string | undefined {
  const normFile = normalizeFsPath(filePath);
  if (!normFile) {
    return undefined;
  }
  const fileKey = normalizePathKey(filePath);
  for (const root of workspaceRoots) {
    const normRoot = normalizeFsPath(root);
    const rootKey = normalizePathKey(root);
    if (!normRoot || !rootKey) continue;
    const prefix = rootKey.endsWith("/") ? rootKey : `${rootKey}/`;
    if (fileKey.startsWith(prefix)) {
      return normFile.slice(prefix.length);
    }
  }
  return undefined;
}

export interface CleanedLspName {
  name: string;
  qualifiedName?: string;
}

/**
 * Extract clean bare `name` and optional C++ `qualifiedName` from clangd / cpptools
 * `CallHierarchyItem.name` (handling `ns::Class::fn<T>(int)`, `operator()`, `~Dtor()`,
 * and function-pointer-returning signatures like `void (*get_cb(int))(int)`).
 */
export function cleanLspSymbolName(rawName: string, rawDetail?: string): CleanedLspName {
  let s = rawName.trim();
  if (!s) {
    return { name: "" };
  }

  // Handle function-pointer return declarator: `ret_t (*fn_name(args...))(fp_args...)`
  const fnPtrDeclMatch = /\(\s*\*\s*([A-Za-z_~][A-Za-z0-9_:<>~]*)\s*\(/.exec(s);
  if (fnPtrDeclMatch) {
    s = fnPtrDeclMatch[1].trim();
  } else {
    const opCallIdx = s.indexOf("operator()");
    if (opCallIdx >= 0) {
      s = s.slice(0, opCallIdx + "operator()".length).trim();
    } else {
      // Strip parameter list `(...)` after function/operator name
      const strippedTemplates = stripTemplateArgs(s);
      const parenIdx = strippedTemplates.indexOf("(");
      s = (parenIdx >= 0 ? strippedTemplates.slice(0, parenIdx) : strippedTemplates).trim();
    }
  }

  s = stripTemplateArgs(s).trim();
  // Strip leading return type if cpptools included one (e.g. `int Foo::bar` or `static void init`)
  if (/\s/.test(s) && !/\boperator\b/.test(s)) {
    const tokens = s.split(/\s+/).filter(Boolean);
    s = tokens[tokens.length - 1] ?? s;
  }

  const lastScope = s.lastIndexOf("::");
  let name = s;
  let qualifiedName: string | undefined;
  if (lastScope >= 0) {
    name = s.slice(lastScope + 2).trim();
    const scope = s.slice(0, lastScope).trim();
    if (scope && name) {
      qualifiedName = `${scope}::${name}`;
    }
  } else if (
    rawDetail &&
    /^[A-Za-z_][A-Za-z0-9_:]*(?:<[^>]*>)?$/.test(rawDetail.trim()) &&
    !rawDetail.includes("/") &&
    !rawDetail.includes("\\") &&
    !rawDetail.includes(".")
  ) {
    const cleanScope = stripTemplateArgs(rawDetail.trim()).replace(/::$/, "");
    if (cleanScope) {
      qualifiedName = `${cleanScope}::${name}`;
    }
  }

  if (name.startsWith("operator")) {
    name = normalizeOperatorToken(name) ?? name;
    if (qualifiedName) {
      const idx = qualifiedName.lastIndexOf("::");
      if (idx >= 0) {
        qualifiedName = `${qualifiedName.slice(0, idx)}::${name}`;
      }
    }
  }

  return { name, qualifiedName };
}

export interface ParsedFlowSightSymbolId {
  raw: string;
  prefix: "tu" | "ext" | "cxx" | "virt" | "other";
  relFile?: string;
  name?: string;
  qualifiedName?: string;
  paramSig?: string;
  isConst?: boolean;
}

function splitTrailingParamSig(expr: string): {
  qualifiedName: string;
  paramSig?: string;
  isConst: boolean;
} {
  let s = expr.trim();
  let isConst = false;
  if (s.endsWith(" const")) {
    isConst = true;
    s = s.slice(0, -6).trimEnd();
  }
  if (!s.endsWith(")")) {
    return { qualifiedName: s, isConst };
  }
  let depth = 0;
  let openIdx = -1;
  for (let i = s.length - 1; i >= 0; i--) {
    const ch = s[i];
    if (ch === ")") {
      depth++;
    } else if (ch === "(") {
      depth--;
      if (depth === 0) {
        openIdx = i;
        break;
      }
    }
  }
  if (openIdx <= 0) {
    return { qualifiedName: s, isConst };
  }
  const prefix = s.slice(0, openIdx).trim();
  const inside = s.slice(openIdx + 1, -1);
  // Guard `tu:file.cpp#operator()` where trailing `()` is the operator name itself (no param sig suffix)
  if (!inside && /\boperator$/.test(prefix)) {
    return { qualifiedName: `${prefix}()`, isConst };
  }
  return {
    qualifiedName: prefix,
    paramSig: inside,
    isConst,
  };
}

/**
 * Parse FlowSight's Rust `make_symbol_id` formats (`crates/flowsight-core/src/types.rs`):
 * - `tu:<rel_file>#<name>` or `tu:<rel_file>#<name>(<sig>)`
 * - `ext:<name>#<rel_file>` or `ext:<qualified_name>(<sig>)#<rel_file>`
 * - `cxx:<qualified_name>(<sig>)[ const]#<rel_file>`
 *
 * Uses balanced trailing `(<paramSig>)` parsing and `lastIndexOf("#")` so `operator()(int)`
 * and nested function-pointer parameter types (`void(*)(int)`) never corrupt symbol names.
 */
export function parseFlowSightSymbolId(symbolId: string): ParsedFlowSightSymbolId {
  const raw = symbolId.trim();
  if (raw.startsWith("tu:")) {
    const body = raw.slice(3);
    const hashIdx = body.lastIndexOf("#");
    if (hashIdx < 0) {
      return { raw, prefix: "tu", relFile: normalizeFsPath(body) };
    }
    const relFile = normalizeFsPath(body.slice(0, hashIdx));
    const symPart = body.slice(hashIdx + 1);
    const { qualifiedName, paramSig, isConst } = splitTrailingParamSig(symPart);
    const lastScope = qualifiedName.lastIndexOf("::");
    const name = lastScope >= 0 ? qualifiedName.slice(lastScope + 2) : qualifiedName;
    return {
      raw,
      prefix: "tu",
      relFile,
      name,
      qualifiedName,
      paramSig,
      isConst: isConst || undefined,
    };
  }

  if (raw.startsWith("cxx:") || raw.startsWith("ext:")) {
    const prefix = raw.startsWith("cxx:") ? "cxx" : "ext";
    const body = raw.slice(4);
    const hashIdx = body.lastIndexOf("#");
    if (hashIdx < 0) {
      return { raw, prefix, name: body, qualifiedName: body };
    }
    const symPart = body.slice(0, hashIdx);
    const relFile = normalizeFsPath(body.slice(hashIdx + 1));
    const { qualifiedName, paramSig, isConst } = splitTrailingParamSig(symPart);
    const lastScope = qualifiedName.lastIndexOf("::");
    const name = lastScope >= 0 ? qualifiedName.slice(lastScope + 2) : qualifiedName;
    return { raw, prefix, relFile, name, qualifiedName, paramSig, isConst };
  }

  if (raw.startsWith("virt:")) {
    return { raw, prefix: "virt", name: raw.slice(5) };
  }
  return { raw, prefix: "other", name: raw };
}

export interface CandidateDisambiguationOptions {
  defFilePath?: string;
  defLine1Based?: number;
  qualifiedHint?: string;
  knownNodes?: ReadonlyMap<string, Pick<SymbolNodeDto, "absPath" | "file" | "lineStart" | "nameLine" | "qualifiedName">>;
}

/**
 * Select the most accurate candidate SymbolId among multiple implementations or C++ overloads
 * using LSP definition location (`defFilePath` + `defLine1Based`) and/or C++ `qualifiedHint`.
 */
export function pickBestCandidateId(
  candidates: readonly string[],
  opts: CandidateDisambiguationOptions
): string | undefined {
  if (!candidates || candidates.length === 0) {
    return undefined;
  }

  let bestId: string | undefined;
  let bestScore = -1;

  for (const cid of candidates) {
    const parsed = parseFlowSightSymbolId(cid);
    const known = opts.knownNodes?.get(cid);
    let score = 0;

    if (opts.defFilePath) {
      const candPath = known?.absPath || known?.file || parsed.relFile || "";
      if (candPath && arePathsSameOrSuffix(opts.defFilePath, candPath)) {
        score += 100;
      } else {
        // File does not match LSP definition target
        score -= 50;
      }
    }

    if (opts.qualifiedHint) {
      const qn = known?.qualifiedName || parsed.qualifiedName || "";
      if (qn === opts.qualifiedHint || qn.endsWith(`::${opts.qualifiedHint}`)) {
        score += 40;
      }
    }

    if (opts.defLine1Based && known) {
      const refLine = known.nameLine || known.lineStart || 0;
      if (refLine > 0) {
        const diff = Math.abs(refLine - opts.defLine1Based);
        if (diff === 0) score += 80;
        else if (diff <= 3) score += 60 - diff;
        else if (diff <= 10) score += 20;
      }
    }

    if (score > bestScore) {
      bestScore = score;
      bestId = cid;
    }
  }

  return bestScore > 0 ? bestId : undefined;
}

const HEADER_PATH_RE = /\.(h|hh|hpp|hxx|inl|ipp|tpp|inc|ixx)$/i;

function isHeaderPath(fp: string): boolean {
  return HEADER_PATH_RE.test(fp.trim());
}

function extractEnclosingScope(qualifiedName?: string): string | undefined {
  if (!qualifiedName || !qualifiedName.includes("::")) {
    return undefined;
  }
  const clean = stripTemplateArgs(qualifiedName);
  const idx = clean.lastIndexOf("::");
  return idx > 0 ? clean.slice(0, idx).trim() : undefined;
}

function scopesCompatible(node: SymbolNodeDto, hint: LspHintItem): boolean {
  const nodeScope = extractEnclosingScope(node.qualifiedName);
  const hintScope = extractEnclosingScope(hint.qualifiedName);
  if (!nodeScope || !hintScope) {
    return true;
  }
  return (
    nodeScope === hintScope ||
    nodeScope.endsWith(`::${hintScope}`) ||
    hintScope.endsWith(`::${nodeScope}`)
  );
}

function formatBackfilledRelFile(hint: LspHintItem, workspaceRoots: readonly string[]): string {
  if (hint.relFile) {
    return hint.relFile;
  }
  const wsRel = toWorkspaceRelPath(hint.filePath, workspaceRoots);
  if (wsRel) {
    return wsRel;
  }
  const norm = normalizeFsPath(hint.filePath);
  const parts = norm.split("/").filter(Boolean);
  return parts.length >= 2 ? parts.slice(-2).join("/") : norm;
}

export interface LspMergeResult {
  remainingHints: LspHintItem[];
  enrichedCount: number;
}

/**
 * Approved Decision 1 — Silent LSP Merge & Enrichment:
 * 1. Deduplicates LSP candidates among themselves.
 * 2. Matches each LSP hint against existing static `SymbolNodeDto`s by:
 *    - Same normalized file + nearby/enclosing line (or matching bare name in same file)
 *    - `isExternal` / missing-`absPath` static boundary stubs with the same function name ->
 *      **backfills** real `.h`/`.c` jump coordinates (`absPath`, `file`, `lineStart`, `nameLine`)
 *      onto the static node and suppresses the duplicate LSP node!
 *    - `.h` declaration <-> `.c`/`.cpp` definition pairs for the same function/method ->
 *      suppresses the duplicate LSP node while preserving distinct C++ virtual subclass overrides
 *      (`Derived::fn` vs `Base::fn`).
 */
export function mergeAndDeduplicateLspHints(
  existingNodes: SymbolNodeDto[],
  candidates: readonly LspHintItem[],
  workspaceRoots: readonly string[] = []
): LspMergeResult {
  const seenKeys = new Set<string>();
  const remainingHints: LspHintItem[] = [];
  let enrichedCount = 0;

  for (const rawHint of candidates) {
    if (!rawHint.name || !rawHint.filePath) {
      continue;
    }
    const cleaned = cleanLspSymbolName(rawHint.name, rawHint.detail);
    const bareName = cleaned.name || rawHint.name;
    const qualifiedName = rawHint.qualifiedName || cleaned.qualifiedName;
    const relFile = rawHint.relFile || toWorkspaceRelPath(rawHint.filePath, workspaceRoots);
    const hint: LspHintItem = {
      ...rawHint,
      name: bareName,
      qualifiedName,
      relFile,
    };

    const dedupKey = `${normalizePathKey(hint.filePath)}#${hint.line1Based}#${bareName}`;
    if (seenKeys.has(dedupKey)) {
      continue;
    }
    seenKeys.add(dedupKey);

    let matchedStaticNode: SymbolNodeDto | undefined;

    for (const node of existingNodes) {
      const nodePath = node.absPath || node.file;
      const sameFile = Boolean(node.absPath || !node.isExternal) && arePathsSameOrSuffix(nodePath, hint.filePath);

      if (sameFile) {
        const nearStart = Math.abs((node.lineStart || 0) - hint.line1Based) <= 6;
        const nearName = node.nameLine ? Math.abs(node.nameLine - hint.line1Based) <= 6 : false;
        const insideBody =
          node.lineStart > 0 &&
          node.lineEnd >= node.lineStart &&
          hint.line1Based >= Math.max(1, node.lineStart - 2) &&
          hint.line1Based <= node.lineEnd;
        const sameBareName = node.name === bareName;
        if (nearStart || nearName || (sameBareName && insideBody) || (sameBareName && scopesCompatible(node, hint))) {
          matchedStaticNode = node;
          break;
        }
      }

      // External boundary stub or unlocated static node with matching function name
      if ((node.isExternal || !node.absPath) && node.name === bareName && scopesCompatible(node, hint)) {
        matchedStaticNode = node;
        break;
      }

      // Header prototype (.h/.hpp) <-> implementation (.c/.cpp) pair of the same function/method
      if (node.name === bareName && scopesCompatible(node, hint)) {
        if (hint.direction === "subtype") {
          // Only merge subtype if static AST ALREADY resolved this exact derived class override
          const nodeScope = extractEnclosingScope(node.qualifiedName);
          const hintScope = extractEnclosingScope(hint.qualifiedName);
          if (nodeScope && hintScope && (nodeScope === hintScope || nodeScope.endsWith(`::${hintScope}`))) {
            matchedStaticNode = node;
            break;
          }
          continue;
        }
        const nodeIsHdr = isHeaderPath(nodePath);
        const hintIsHdr = isHeaderPath(hint.filePath);
        if (nodeIsHdr !== hintIsHdr || !extractEnclosingScope(node.qualifiedName)) {
          matchedStaticNode = node;
          break;
        }
      }
    }

    if (matchedStaticNode) {
      // Backfill real jump coordinates onto external/unlocated static node!
      if (!matchedStaticNode.absPath) {
        matchedStaticNode.absPath = hint.filePath;
        matchedStaticNode.file = formatBackfilledRelFile(hint, workspaceRoots);
        matchedStaticNode.lineStart = hint.line1Based;
        matchedStaticNode.lineEnd = Math.max(matchedStaticNode.lineEnd || 0, hint.line1Based);
        matchedStaticNode.nameLine = hint.line1Based;
        enrichedCount++;
      }
      continue;
    }

    remainingHints.push(hint);
  }

  return { remainingHints, enrichedCount };
}
