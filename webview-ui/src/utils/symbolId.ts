/**
 * Cross-platform path normalization, SymbolId parsing, candidate disambiguation,
 * smart middle/left path truncation, and filename sanitization utilities.
 */

export interface ParsedSymbolId {
  raw: string;
  kind: "tu" | "ext" | "cxx" | "virt" | "lsp" | "unknown";
  name: string;
  qualifiedName: string;
  file: string;
  paramSig: string;
  isConst: boolean;
}

export interface CandidateOptionItem {
  id: string;
  index: number;
  total: number;
  /** Compact pill badge text for narrow nodes, e.g. "#2/3" */
  pillLabel: string;
  /** Distinguishing short label, e.g. "ING916/…/llm.c" or "(int, char*)" */
  shortLabel: string;
  /** Full normalized workspace-relative file path */
  fullPath: string;
  /** Optional C++ parameter signature string */
  paramSig: string;
  isConst: boolean;
}

const HEADER_EXT_RE = /\.(?:h|hh|hpp|hxx|inl|ipp|tpp|inc)$/i;
const SOURCE_EXT_RE = /\.(?:c|cc|cpp|cxx|c\+\+|cu|m|mm|ixx)$/i;
const WINDOWS_RESERVED_NAMES = new Set([
  "CON",
  "PRN",
  "AUX",
  "NUL",
  "COM1",
  "COM2",
  "COM3",
  "COM4",
  "COM5",
  "COM6",
  "COM7",
  "COM8",
  "COM9",
  "LPT1",
  "LPT2",
  "LPT3",
  "LPT4",
  "LPT5",
  "LPT6",
  "LPT7",
  "LPT8",
  "LPT9",
]);

/**
 * Normalizes Windows backslashes to forward slashes and strips Win32 `\\?\` extended prefixes,
 * while preserving UNC `//server/share` roots.
 */
export function normalizeSlash(rawPath: string | undefined | null): string {
  if (!rawPath) return "";
  let s = rawPath.trim();
  if (!s) return "";
  if (s.startsWith("\\\\?\\UNC\\") || s.startsWith("//?/UNC/")) {
    s = "//" + s.slice(8).replace(/\\/g, "/");
  } else if (s.startsWith("\\\\?\\") || s.startsWith("//?/")) {
    s = s.slice(4).replace(/\\/g, "/");
  } else {
    s = s.replace(/\\/g, "/");
  }
  const isUnc = s.startsWith("//");
  s = s.replace(/\/{2,}/g, "/");
  if (isUnc && !s.startsWith("//")) {
    s = "/" + s;
  }
  return s;
}

/**
 * Normalizes a path for cross-platform equality/suffix checks (lowercases Windows drive letter).
 */
export function normalizePathForCompare(rawPath: string | undefined | null): string {
  let s = normalizeSlash(rawPath);
  if (!s || s === "external" || s.startsWith("<")) return "";
  if (/^[A-Z]:\//.test(s)) {
    s = s[0].toLowerCase() + s.slice(1);
  }
  if (s.length > 1 && s.endsWith("/")) {
    s = s.slice(0, -1);
  }
  return s;
}

/**
 * Safely matches two paths (e.g. absolute path vs workspace-relative path) on a `/` segment boundary.
 */
export function pathsMatch(
  pathA: string | undefined | null,
  pathB: string | undefined | null
): boolean {
  const a = normalizePathForCompare(pathA);
  const b = normalizePathForCompare(pathB);
  if (!a || !b) return false;
  if (a === b) return true;
  // On Windows drive-letter paths, compare case-insensitively across segments as well
  const winCaseInsensitive = /^[a-z]:\//.test(a) || /^[a-z]:\//.test(b);
  const ca = winCaseInsensitive ? a.toLowerCase() : a;
  const cb = winCaseInsensitive ? b.toLowerCase() : b;
  if (ca === cb) return true;
  if (ca.length > cb.length && ca.endsWith("/" + cb)) return true;
  if (cb.length > ca.length && cb.endsWith("/" + ca)) return true;
  return false;
}

export function isHeaderPath(p: string | undefined | null): boolean {
  return HEADER_EXT_RE.test(normalizeSlash(p));
}

export function isSourcePath(p: string | undefined | null): boolean {
  return SOURCE_EXT_RE.test(normalizeSlash(p));
}

export function isHeaderSourcePair(
  pathA: string | undefined | null,
  pathB: string | undefined | null
): boolean {
  return (isHeaderPath(pathA) && isSourcePath(pathB)) || (isSourcePath(pathA) && isHeaderPath(pathB));
}

/**
 * Extracts workspace-relative directory prefix with trailing `/` for directory exclusion.
 * Returns `""` for external/synthetic placeholders or bare filenames without a directory.
 */
export function dirOfFile(file: string | undefined | null): string {
  const norm = normalizeSlash(file);
  if (!norm || norm === "external" || norm.startsWith("<")) return "";
  // Reject raw absolute OS paths (drive-letter or root `/` / UNC `//`) as workspace-relative dir filters
  if (/^[a-zA-Z]:\//.test(norm) || norm.startsWith("/")) return "";
  const idx = norm.lastIndexOf("/");
  return idx > 0 ? norm.slice(0, idx + 1) : "";
}

/**
 * Formats `file:line` using smart left/middle truncation (`…/dir/file.cpp:120`)
 * so that the basename and line number are never cut off by right-end CSS ellipsis.
 */
export function formatCompactLocation(
  file: string | undefined | null,
  line?: number | null,
  maxChars = 30
): string {
  const norm = normalizeSlash(file) || "external";
  const lineSuffix = line && line > 0 ? `:${line}` : "";
  const full = `${norm}${lineSuffix}`;
  if (full.length <= maxChars) return full;

  const segs = norm.split("/").filter(Boolean);
  if (segs.length === 0) return full;
  const base = segs[segs.length - 1];
  if (segs.length >= 2) {
    const parentAndBase = `…/${segs[segs.length - 2]}/${base}${lineSuffix}`;
    if (parentAndBase.length <= maxChars) {
      return parentAndBase;
    }
  }
  const baseOnly = `${segs.length > 1 ? "…/" : ""}${base}${lineSuffix}`;
  if (baseOnly.length <= maxChars) {
    return baseOnly;
  }
  const budget = Math.max(8, maxChars - lineSuffix.length - 1);
  return `…${base.slice(-budget)}${lineSuffix}`;
}

/**
 * Splits a trailing `(<paramSig>)[ const]` from a C++ symbol body while respecting nested `()`
 * (such as `operator()(int)` or `std::function<void(int)>`).
 */
function splitTrailingParamSig(expr: string): {
  qualifiedName: string;
  paramSig: string;
  isConst: boolean;
} {
  let s = expr.trim();
  let isConst = false;
  if (s.endsWith(" const")) {
    isConst = true;
    s = s.slice(0, -6).trimEnd();
  }
  if (!s.endsWith(")")) {
    return { qualifiedName: s, paramSig: "", isConst };
  }
  let depth = 0;
  let openIdx = -1;
  for (let i = s.length - 1; i >= 0; i--) {
    const ch = s[i];
    if (ch === ")") depth++;
    else if (ch === "(") {
      depth--;
      if (depth === 0) {
        openIdx = i;
        break;
      }
    }
  }
  if (openIdx <= 0) {
    return { qualifiedName: s, paramSig: "", isConst };
  }
  const before = s.slice(0, openIdx);
  if (/(?:^|::)operator\s*$/.test(before)) {
    return { qualifiedName: s, paramSig: "", isConst };
  }
  return {
    qualifiedName: before,
    paramSig: s.slice(openIdx + 1, -1),
    isConst,
  };
}

function bareNameOfQualified(qn: string): string {
  const idx = qn.lastIndexOf("::");
  return idx >= 0 ? qn.slice(idx + 2) : qn;
}

/**
 * Parses all FlowSight `SymbolId` formats generated by `make_symbol_id`:
 * - `tu:<norm_file>#<name>` or `tu:<norm_file>#<name>(<sig>)`
 * - `ext:<name>#<norm_file>` or `ext:<qualified_name>(<sig>)#<norm_file>`
 * - `cxx:<qualified_name>(<sig>)[ const]#<norm_file>`
 * - `virt:<label_key>` / `lsp:...`
 */
export function parseSymbolId(rawId: string): ParsedSymbolId {
  const raw = rawId ?? "";
  if (raw.startsWith("tu:")) {
    const body = raw.slice(3);
    const hashIdx = body.lastIndexOf("#");
    if (hashIdx >= 0) {
      const file = normalizeSlash(body.slice(0, hashIdx));
      const symExpr = body.slice(hashIdx + 1);
      const { qualifiedName, paramSig, isConst } = splitTrailingParamSig(symExpr);
      return {
        raw,
        kind: "tu",
        name: bareNameOfQualified(qualifiedName),
        qualifiedName,
        file,
        paramSig,
        isConst,
      };
    }
  }

  if (raw.startsWith("cxx:") || raw.startsWith("ext:")) {
    const kind = raw.startsWith("cxx:") ? "cxx" : "ext";
    const body = raw.slice(4);
    const hashIdx = body.lastIndexOf("#");
    if (hashIdx >= 0) {
      const symExpr = body.slice(0, hashIdx);
      const file = normalizeSlash(body.slice(hashIdx + 1));
      const { qualifiedName, paramSig, isConst } = splitTrailingParamSig(symExpr);
      return {
        raw,
        kind,
        name: bareNameOfQualified(qualifiedName),
        qualifiedName,
        file,
        paramSig,
        isConst,
      };
    }
  }

  if (raw.startsWith("virt:")) {
    const qn = raw.slice(5);
    return {
      raw,
      kind: "virt",
      name: bareNameOfQualified(qn),
      qualifiedName: qn,
      file: "",
      paramSig: "",
      isConst: false,
    };
  }

  if (raw.startsWith("lsp:")) {
    return {
      raw,
      kind: "lsp",
      name: raw,
      qualifiedName: raw,
      file: "",
      paramSig: "",
      isConst: false,
    };
  }

  const hashIdx = raw.lastIndexOf("#");
  if (hashIdx > 0) {
    const left = raw.slice(0, hashIdx);
    const right = normalizeSlash(raw.slice(hashIdx + 1));
    return {
      raw,
      kind: "unknown",
      name: bareNameOfQualified(left),
      qualifiedName: left,
      file: right,
      paramSig: "",
      isConst: false,
    };
  }

  return {
    raw,
    kind: "unknown",
    name: raw,
    qualifiedName: raw,
    file: "",
    paramSig: "",
    isConst: false,
  };
}

/**
 * Generates clean, non-overlapping candidate picker metadata across multi-target files
 * (e.g. `ING916/…/llm.c` vs `ING918/…/llm.c`, or `spi_dma.c` vs `spi_pio.c`)
 * and same-file C++ overloads (e.g. `(int)` vs `(const char*, size_t) const`).
 */
export function formatCandidateOptions(candidates: string[]): CandidateOptionItem[] {
  const total = candidates.length;
  if (total === 0) return [];

  const parsed = candidates.map((id) => {
    const p = parseSymbolId(id);
    const segs = p.file ? p.file.split("/").filter(Boolean) : [];
    const base = segs[segs.length - 1] ?? (p.file || p.qualifiedName || id);
    const parentAndBase =
      segs.length >= 2 ? `${segs[segs.length - 2]}/${base}` : base;
    return { p, segs, base, parentAndBase };
  });

  // Count occurrences of full file path (to detect same-file C++ overloads) and parent/base
  const fileCounts = new Map<string, number>();
  const parentBaseCounts = new Map<string, number>();
  for (const item of parsed) {
    fileCounts.set(item.p.file, (fileCounts.get(item.p.file) ?? 0) + 1);
    parentBaseCounts.set(
      item.parentAndBase,
      (parentBaseCounts.get(item.parentAndBase) ?? 0) + 1
    );
  }

  const allSameFile = parsed.every((x) => x.p.file && x.p.file === parsed[0].p.file);

  return parsed.map((item, idx) => {
    const sigDisplay = item.p.paramSig
      ? `(${item.p.paramSig})${item.p.isConst ? " const" : ""}`
      : item.p.isConst
      ? "() const"
      : "(void)";

    let fileLabel = item.parentAndBase;
    if (item.p.file && (parentBaseCounts.get(item.parentAndBase) ?? 0) > 1) {
      // Find first path segment that distinguishes this file from colliding siblings
      const colliding = parsed.filter(
        (other, oi) => oi !== idx && other.parentAndBase === item.parentAndBase
      );
      let diffSeg = "";
      for (let s = 0; s < item.segs.length - 1; s++) {
        const seg = item.segs[s];
        if (colliding.some((c) => c.segs[s] !== seg)) {
          diffSeg = seg;
          break;
        }
      }
      fileLabel = diffSeg ? `${diffSeg}/…/${item.base}` : item.p.file;
    }

    let shortLabel: string;
    if (allSameFile && (item.p.paramSig || item.p.kind === "cxx")) {
      shortLabel = sigDisplay;
    } else if ((fileCounts.get(item.p.file) ?? 0) > 1 && (item.p.paramSig || item.p.kind === "cxx")) {
      shortLabel = `${fileLabel} · ${sigDisplay}`;
    } else {
      shortLabel = fileLabel || item.p.raw;
    }

    return {
      id: item.p.raw,
      index: idx + 1,
      total,
      pillLabel: `#${idx + 1}/${total}`,
      shortLabel,
      fullPath: item.p.file || item.p.raw,
      paramSig: item.p.paramSig,
      isConst: item.p.isConst,
    };
  });
}

/**
 * Sanitizes C/C++ symbol names (`Foo::bar`, `operator<<`, `operator/`, `~Foo`) into
 * cross-platform NTFS/POSIX-safe export filenames (without extension).
 */
export function sanitizeExportFilename(rawName: string | undefined | null, fallback = "graph"): string {
  if (!rawName) return fallback;
  let cleaned = rawName
    .trim()
    .replace(/::/g, "_")
    .replace(/<</g, "_shl_")
    .replace(/>>/g, "_shr_")
    .replace(/<=/g, "_le_")
    .replace(/>=/g, "_ge_")
    .replace(/==/g, "_eq_")
    .replace(/!=/g, "_ne_")
    .replace(/->/g, "_arrow_")
    // Strip remaining NTFS/POSIX illegal characters: < > : " / \ | ? * and control chars
    .replace(/[<>:"/\\|?*\x00-\x1f]+/g, "_")
    .replace(/\s+/g, "_")
    .replace(/_+/g, "_")
    .replace(/^[._]+|[._]+$/g, "");

  if (!cleaned) cleaned = fallback;
  if (WINDOWS_RESERVED_NAMES.has(cleaned.toUpperCase())) {
    cleaned = `_${cleaned}`;
  }
  return cleaned.slice(0, 96);
}

/**
 * Platform-aware modifier formatting (`⌥` on macOS vs `Alt` on Windows/Linux).
 */
export function isMacPlatform(platformHint?: string): boolean {
  const p =
    platformHint ??
    (typeof navigator !== "undefined"
      ? `${navigator.platform ?? ""} ${navigator.userAgent ?? ""}`
      : "");
  return /Mac|iPhone|iPad|iPod/i.test(p);
}

export function formatShortcutHint(
  shortcut: "ALT_R" | "ALT_L" | "ALT_SHIFT_F" | "ALT_ARROWS" | "ALT_LEFT" | "ALT_RIGHT",
  mac = isMacPlatform()
): string {
  switch (shortcut) {
    case "ALT_R":
      return mac ? "⌥R" : "Alt+R";
    case "ALT_L":
      return mac ? "⌥L" : "Alt+L";
    case "ALT_SHIFT_F":
      return mac ? "⌥⇧F" : "Alt+Shift+F";
    case "ALT_ARROWS":
      return mac ? "⌥← / ⌥→" : "Alt + ← / →";
    case "ALT_LEFT":
      return mac ? "⌥←" : "Alt+Left";
    case "ALT_RIGHT":
      return mac ? "⌥→" : "Alt+Right";
  }
}
