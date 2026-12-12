const CPP_FILE_EXT_RE = /\.(c|cc|cpp|cxx|h|hh|hpp|hxx|inl)$/i;
const IDENT_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;

export function isCppFileOrLanguage(languageId: string, fileName: string): boolean {
  return (
    languageId === "c" ||
    languageId === "cpp" ||
    languageId === "objective-c" ||
    languageId === "objective-cpp" ||
    CPP_FILE_EXT_RE.test(fileName)
  );
}

export function pickIdentifierFromSelection(selectedText: string): string | undefined {
  const trimmed = selectedText.trim();
  return IDENT_RE.test(trimmed) ? trimmed : undefined;
}
