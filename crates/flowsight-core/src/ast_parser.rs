use crate::preprocessor::{eval_const_expr, prune_inactive_branches};
use crate::types::{
    is_heap_api, AstCallArg, AstDirectCall, AstIndirectCall, AstLambdaCall, AstLocalDecl, AstParam,
    AstParamForward, AstSlotCopy, AstSlotWrite, DeclRef, FileSymbolSummary, FuncSummary,
    GlobalVarSummary, MacroCallInfo, MethodDeclSummary, SlotKey, StructInitFieldBinding,
    TypeDefSummary, TypeFieldSummary, TypeKind,
};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use tree_sitter::{Node, Parser};

pub fn is_cpp_file(rel_file: &str, content: &str) -> bool {
    let low = rel_file.to_ascii_lowercase();
    if low.ends_with(".cpp")
        || low.ends_with(".cc")
        || low.ends_with(".cxx")
        || low.ends_with(".c++")
        || low.ends_with(".cu")
        || low.ends_with(".mm")
        || low.ends_with(".hpp")
        || low.ends_with(".hxx")
        || low.ends_with(".hh")
        || low.ends_with(".ipp")
        || low.ends_with(".tpp")
        || low.ends_with(".inl")
        || low.ends_with(".ixx")
    {
        return true;
    }
    if low.ends_with(".h") || low.ends_with(".inc") {
        // Heuristic for C++ / Qt headers with `.h` / `.inc` extension
        if content.contains("\nclass ")
            || content.starts_with("class ")
            || content.contains("\nnamespace ")
            || content.starts_with("namespace ")
            || content.contains("template<")
            || content.contains("template <")
            || content.contains("std::")
            || content.contains("nullptr")
            || content.contains("enum class ")
            || content.contains("constexpr ")
            || content.contains("\nusing ")
            || content.starts_with("using ")
            || content.contains("public:")
            || content.contains("private:")
            || content.contains("protected:")
            || content.contains("extern \"C\"")
            || content.contains("virtual ")
            || content.contains(" override;")
            || content.contains(" override ")
            || content.contains(" override\n")
            || content.contains(" override\r")
            || content.contains(" override{")
            || content.contains("noexcept")
            || content.contains("operator(")
            || content.contains("operator=")
            || content.contains("operator==")
            || content.contains("operator!=")
            || content.contains("operator<<")
            || content.contains("operator>>")
            || content.contains("operator[]")
            || content.contains("operator->")
            || content.contains("Q_OBJECT")
            || content.contains("Q_GADGET")
            || content.contains("Q_SIGNALS")
            || content.contains("Q_SLOTS")
            || content.contains("signals:")
            || content.contains("slots:")
        {
            return true;
        }
        static CPP_STD_HDR_RE: OnceLock<Regex> = OnceLock::new();
        let std_hdr_re = CPP_STD_HDR_RE.get_or_init(|| {
            Regex::new(
                r#"#\s*include\s*<\s*(?:cstdint|cstddef|cstring|cstdlib|cmath|cstdio|string|string_view|vector|array|map|unordered_map|set|unordered_set|memory|functional|optional|variant|tuple|utility|algorithm|iostream|sstream|fstream|atomic|mutex|thread)\s*>"#,
            )
            .unwrap()
        });
        if std_hdr_re.is_match(content) {
            return true;
        }
        static CPP_STRUCT_INHERIT_RE: OnceLock<Regex> = OnceLock::new();
        let inherit_re = CPP_STRUCT_INHERIT_RE.get_or_init(|| {
            Regex::new(
                r"(?m)^\s*(?:struct|class)\s+[A-Za-z_]\w*\s*(?:final\s*)?:\s*(?:(?:public|protected|private|virtual)\s+)*[A-Za-z_][\w:]*",
            )
            .unwrap()
        });
        if inherit_re.is_match(content) {
            return true;
        }
        static CPP_REF_DECL_RE: OnceLock<Regex> = OnceLock::new();
        let ref_re = CPP_REF_DECL_RE.get_or_init(|| {
            Regex::new(
                r"(?m)^[^/\n#]*(?:\bconst\s+[A-Za-z_][\w:<>]*\s*&|\b(?:int|char|bool|float|double|void|auto|size_t|u?int(?:8|16|32|64)_t)\s*&\s*[A-Za-z_])",
            )
            .unwrap()
        });
        if ref_re.is_match(content) {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct QtNormResult {
    normalized: Option<String>,
    signal_lines: HashSet<usize>,
    slot_lines: HashSet<usize>,
    emit_lines: HashSet<usize>,
}

fn has_qt_syntax_markers(source: &str) -> bool {
    source.contains("Q_OBJECT")
        || source.contains("Q_GADGET")
        || source.contains("Q_SIGNALS")
        || source.contains("Q_SLOTS")
        || source.contains("signals:")
        || source.contains("slots:")
        || source.contains("QT_BEGIN_NAMESPACE")
        || source.contains("QT_END_NAMESPACE")
        || source.contains("Q_PROPERTY")
        || source.contains("Q_INTERFACES")
        || source.contains("Q_ENUM")
        || source.contains("Q_INVOKABLE")
        || source.contains("Q_SIGNAL")
        || source.contains("Q_SLOT")
        || source.contains("Q_DECL_")
        || source.contains("Q_DECLARE_")
        || source.contains("Q_PLUGIN_METADATA")
        || source.contains("Q_CLASSINFO")
        || source.contains("Q_FLAGS")
        || source.contains("emit ")
        || source.contains("emit\t")
        || source.contains("Q_EMIT ")
}

/// Line-number-preserving Qt syntax normalizer so `tree-sitter-cpp` can parse Qt classes,
/// `Q_OBJECT`, `signals:`, `public/private/protected slots:`, `Q_PROPERTY(...)`, and `emit`
/// without generating AST `ERROR` nodes or shifting source line numbers.
fn normalize_qt_syntax(source: &str) -> QtNormResult {
    if !has_qt_syntax_markers(source) {
        return QtNormResult::default();
    }

    // Pass 1: blank paren-style Qt meta-object macros while preserving every '\n' / '\r'
    let paren_macros = [
        "Q_PROPERTY",
        "Q_INTERFACES",
        "Q_ENUMS",
        "Q_ENUM",
        "Q_FLAGS",
        "Q_CLASSINFO",
        "Q_DECLARE_METATYPE",
        "Q_DECLARE_INTERFACE",
        "Q_PLUGIN_METADATA",
        "Q_DISABLE_COPY_MOVE",
        "Q_DISABLE_COPY",
        "Q_DISABLE_MOVE",
        "Q_DECLARE_TYPEINFO",
        "Q_DECLARE_FLAGS",
        "Q_DECLARE_OPERATORS_FOR_FLAGS",
        "Q_REVISION",
    ];
    let bytes = source.as_bytes();
    let mut pass1 = bytes.to_vec();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut in_str = false;
    let mut in_chr = false;
    while i < len {
        let b = bytes[i];
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if in_block_comment {
            if b == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_str {
            if b == b'\\' && i + 1 < len {
                i += 2;
            } else {
                if b == b'"' {
                    in_str = false;
                }
                i += 1;
            }
            continue;
        }
        if in_chr {
            if b == b'\\' && i + 1 < len {
                i += 2;
            } else {
                if b == b'\'' {
                    in_chr = false;
                }
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            in_block_comment = true;
            i += 2;
            continue;
        }
        if b == b'R' && i + 1 < len && bytes[i + 1] == b'"' {
            if let Some(open_p) = source[i + 2..].find('(') {
                let delim = &source[i + 2..i + 2 + open_p];
                if delim.len() <= 16
                    && !delim.contains(char::is_whitespace)
                    && !delim.contains(')')
                    && !delim.contains('\\')
                {
                    let end_pat = format!("){}\"", delim);
                    let body_start = i + 2 + open_p + 1;
                    if let Some(rel_end) = source[body_start..].find(&end_pat) {
                        i = body_start + rel_end + end_pat.len();
                        continue;
                    } else {
                        break;
                    }
                }
            }
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'\'' {
            in_chr = true;
            i += 1;
            continue;
        }

        if b == b'Q' && (i == 0 || !is_ident_byte(bytes[i - 1])) {
            let mut matched_len = None;
            for m in &paren_macros {
                let mb = m.as_bytes();
                if i + mb.len() <= len
                    && &bytes[i..i + mb.len()] == mb
                    && (i + mb.len() == len || !is_ident_byte(bytes[i + mb.len()]))
                {
                    matched_len = Some(mb.len());
                    break;
                }
            }
            if let Some(ml) = matched_len {
                let mut j = i + ml;
                while j < len && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                if j < len && bytes[j] == b'(' {
                    let mut depth = 0usize;
                    let mut p_in_str = false;
                    let mut p_in_chr = false;
                    let mut k = j;
                    while k < len {
                        let cb = bytes[k];
                        if p_in_str {
                            if cb == b'\\' && k + 1 < len {
                                k += 2;
                                continue;
                            }
                            if cb == b'"' {
                                p_in_str = false;
                            }
                        } else if p_in_chr {
                            if cb == b'\\' && k + 1 < len {
                                k += 2;
                                continue;
                            }
                            if cb == b'\'' {
                                p_in_chr = false;
                            }
                        } else if cb == b'"' {
                            p_in_str = true;
                        } else if cb == b'\'' {
                            p_in_chr = true;
                        } else if cb == b'(' {
                            depth += 1;
                        } else if cb == b')' {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                k += 1;
                                break;
                            }
                        }
                        k += 1;
                    }
                    for p in &mut pass1[i..k] {
                        if *p != b'\n' && *p != b'\r' {
                            *p = b' ';
                        }
                    }
                    i = k;
                    continue;
                }
            }
        }
        i += 1;
    }

    let pass1_str = String::from_utf8_lossy(&pass1).into_owned();

    // Pass 2: line-by-line normalization for signals:/slots:/Q_OBJECT/emit (strictly same line count)
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum QtSection {
        Normal,
        Signals,
        Slots,
    }

    let mut out_lines: Vec<String> = Vec::new();
    let mut signal_lines = HashSet::new();
    let mut slot_lines = HashSet::new();
    let mut emit_lines = HashSet::new();
    let mut section_stack: Vec<QtSection> = vec![QtSection::Normal];
    let mut block_comment = false;

    for (idx, raw_line) in pass1_str.split('\n').enumerate() {
        let line_no = idx + 1;
        let has_cr = raw_line.ends_with('\r');
        let line_body = if has_cr {
            &raw_line[..raw_line.len() - 1]
        } else {
            raw_line
        };

        let mut chars: Vec<char> = line_body.chars().collect();
        let n = chars.len();
        let mut is_code = vec![false; n];
        let mut ci = 0usize;
        let mut l_in_str = false;
        let mut l_in_chr = false;
        while ci < n {
            if block_comment {
                if chars[ci] == '*' && ci + 1 < n && chars[ci + 1] == '/' {
                    block_comment = false;
                    ci += 2;
                } else {
                    ci += 1;
                }
                continue;
            }
            if l_in_str {
                if chars[ci] == '\\' && ci + 1 < n {
                    ci += 2;
                } else {
                    if chars[ci] == '"' {
                        l_in_str = false;
                    }
                    ci += 1;
                }
                continue;
            }
            if l_in_chr {
                if chars[ci] == '\\' && ci + 1 < n {
                    ci += 2;
                } else {
                    if chars[ci] == '\'' {
                        l_in_chr = false;
                    }
                    ci += 1;
                }
                continue;
            }
            if chars[ci] == '/' && ci + 1 < n && chars[ci + 1] == '/' {
                break;
            }
            if chars[ci] == '/' && ci + 1 < n && chars[ci + 1] == '*' {
                block_comment = true;
                ci += 2;
                continue;
            }
            if chars[ci] == '"' {
                l_in_str = true;
                ci += 1;
                continue;
            }
            if chars[ci] == '\'' {
                l_in_chr = true;
                ci += 1;
                continue;
            }
            is_code[ci] = true;
            ci += 1;
        }

        // Extract code-only trimmed string to detect access specifiers cleanly
        let code_only: String = chars
            .iter()
            .enumerate()
            .filter(|(k, _)| is_code[*k])
            .map(|(_, ch)| *ch)
            .collect();
        let trimmed_code = code_only.trim();

        let mut is_access_spec_line = false;
        if trimmed_code == "signals:" || trimmed_code == "Q_SIGNALS:" {
            is_access_spec_line = true;
            if let Some(top) = section_stack.last_mut() {
                *top = QtSection::Signals;
            }
            // Replace `signals:` or `Q_SIGNALS:` in place with `public: `
            if let Some(pos) = line_body.find("signals:").or_else(|| line_body.find("Q_SIGNALS:")) {
                let pat_len = if line_body[pos..].starts_with("signals:") { 8 } else { 10 };
                let char_pos = line_body[..pos].chars().count();
                let repl: Vec<char> = "public:".chars().collect();
                for k in 0..pat_len {
                    if char_pos + k < chars.len() {
                        chars[char_pos + k] = if k < repl.len() { repl[k] } else { ' ' };
                    }
                }
            }
        } else if trimmed_code.ends_with(':') {
            let parts: Vec<&str> = trimmed_code[..trimmed_code.len() - 1]
                .split_whitespace()
                .collect();
            if parts.len() == 2
                && matches!(parts[0], "public" | "private" | "protected")
                && matches!(parts[1], "slots" | "Q_SLOTS")
            {
                is_access_spec_line = true;
                if let Some(top) = section_stack.last_mut() {
                    *top = QtSection::Slots;
                }
                // Replace `public slots:` -> `public:      ` (same length, valid C++)
                if let Some(acc_pos) = line_body.find(parts[0]) {
                    if let Some(colon_rel) = line_body[acc_pos..].find(':') {
                        let span_end = acc_pos + colon_rel + 1;
                        let start_c = line_body[..acc_pos].chars().count();
                        let end_c = line_body[..span_end].chars().count();
                        let repl_str = format!("{}:", parts[0]);
                        let repl: Vec<char> = repl_str.chars().collect();
                        for (off, idx_c) in (start_c..end_c).enumerate() {
                            if idx_c < chars.len() {
                                chars[idx_c] = if off < repl.len() { repl[off] } else { ' ' };
                            }
                        }
                    }
                }
            } else if parts.len() == 1 && matches!(parts[0], "public" | "private" | "protected") {
                is_access_spec_line = true;
                if let Some(top) = section_stack.last_mut() {
                    *top = QtSection::Normal;
                }
            }
        }

        // Token-level replacements on code regions
        let mut ti = 0usize;
        while ti < n {
            if !is_code[ti] || !is_ident_char(chars[ti]) {
                ti += 1;
                continue;
            }
            let start = ti;
            while ti < n && is_code[ti] && is_ident_char(chars[ti]) {
                ti += 1;
            }
            let tok: String = chars[start..ti].iter().collect();
            match tok.as_str() {
                "Q_OBJECT"
                | "Q_GADGET"
                | "Q_NAMESPACE"
                | "QT_BEGIN_NAMESPACE"
                | "QT_END_NAMESPACE"
                | "Q_INVOKABLE"
                | "Q_DECL_EXPORT"
                | "Q_DECL_IMPORT" => {
                    for ch in &mut chars[start..ti] {
                        *ch = ' ';
                    }
                }
                "Q_SIGNAL" => {
                    signal_lines.insert(line_no);
                    for ch in &mut chars[start..ti] {
                        *ch = ' ';
                    }
                }
                "Q_SLOT" => {
                    slot_lines.insert(line_no);
                    for ch in &mut chars[start..ti] {
                        *ch = ' ';
                    }
                }
                "Q_DECL_OVERRIDE" => {
                    let repl: Vec<char> = "override".chars().collect();
                    for (off, ch) in chars[start..ti].iter_mut().enumerate() {
                        *ch = if off < repl.len() { repl[off] } else { ' ' };
                    }
                }
                "Q_DECL_FINAL" => {
                    let repl: Vec<char> = "final".chars().collect();
                    for (off, ch) in chars[start..ti].iter_mut().enumerate() {
                        *ch = if off < repl.len() { repl[off] } else { ' ' };
                    }
                }
                "emit" | "Q_EMIT" => {
                    // Check preceding non-whitespace code char is start-of-line or statement delimiter
                    let mut prev_ok = true;
                    let mut p = start;
                    while p > 0 {
                        p -= 1;
                        if !is_code[p] || chars[p].is_whitespace() {
                            continue;
                        }
                        prev_ok = matches!(chars[p], ';' | '{' | '}' | ')' | ':');
                        break;
                    }
                    // Check following whitespace + identifier (avoid `obj->emit()` or `emit()`)
                    let mut next_ok = false;
                    if ti < n && chars[ti].is_whitespace() {
                        let mut q = ti;
                        while q < n && chars[q].is_whitespace() {
                            q += 1;
                        }
                        if q < n && is_code[q] && is_ident_char(chars[q]) {
                            next_ok = true;
                        }
                    }
                    if prev_ok && next_ok {
                        emit_lines.insert(line_no);
                        for ch in &mut chars[start..ti] {
                            *ch = ' ';
                        }
                    }
                }
                _ => {}
            }
        }

        // Record signal/slot declaration lines inside active Qt sections
        if !is_access_spec_line && !trimmed_code.is_empty() && trimmed_code != "};" && trimmed_code != "}" {
            match section_stack.last().copied().unwrap_or(QtSection::Normal) {
                QtSection::Signals => {
                    signal_lines.insert(line_no);
                }
                QtSection::Slots => {
                    slot_lines.insert(line_no);
                }
                QtSection::Normal => {}
            }
        }

        // Update brace stack for class nesting
        for k in 0..n {
            if !is_code[k] {
                continue;
            }
            if chars[k] == '{' {
                section_stack.push(QtSection::Normal);
            } else if chars[k] == '}' && section_stack.len() > 1 {
                section_stack.pop();
            }
        }

        let mut rebuilt: String = chars.into_iter().collect();
        if has_cr {
            rebuilt.push('\r');
        }
        out_lines.push(rebuilt);
    }

    QtNormResult {
        normalized: Some(out_lines.join("\n")),
        signal_lines,
        slot_lines,
        emit_lines,
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub fn parse_file_summary(
    rel_file: &str,
    abs_path: &std::path::Path,
    raw_content: &str,
    mtime_ns: u128,
    file_size: u64,
    content_hash: [u8; 32],
    project_defines: &HashMap<String, Option<String>>,
    strict_macros: bool,
    external_consts: &HashMap<String, i64>,
    external_var_types: &HashMap<String, String>,
) -> FileSymbolSummary {
    parse_file_summary_with_context(
        rel_file,
        abs_path,
        raw_content,
        mtime_ns,
        file_size,
        content_hash,
        project_defines,
        strict_macros,
        external_consts,
        external_var_types,
        &HashMap::new(),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn parse_file_summary_with_context(
    rel_file: &str,
    abs_path: &std::path::Path,
    raw_content: &str,
    mtime_ns: u128,
    file_size: u64,
    content_hash: [u8; 32],
    project_defines: &HashMap<String, Option<String>>,
    strict_macros: bool,
    external_consts: &HashMap<String, i64>,
    external_var_types: &HashMap<String, String>,
    external_class_fields: &HashMap<String, HashMap<String, String>>,
    pre_pruned: Option<&crate::preprocessor::PruneResult>,
) -> FileSymbolSummary {
    let is_header = std::path::Path::new(rel_file)
        .extension()
        .and_then(|s| s.to_str())
        .map(crate::project_db::is_header_ext)
        .unwrap_or(false);
    let is_cpp = is_cpp_file(rel_file, raw_content);

    // 1. Single-pass sequential branch pruning (reuses `pre_pruned` from cold-start BFS when
    //    effective defines did not change, avoiding double preprocessing on large repositories).
    let owned_prune;
    let prune_res = match pre_pruned {
        Some(p) => p,
        None => {
            owned_prune = prune_inactive_branches(raw_content, project_defines, strict_macros);
            &owned_prune
        }
    };
    let pruned_source = &prune_res.pruned_source;
    let includes = extract_includes(pruned_source);
    let (all_defines, mut const_macros, macro_call_bodies) =
        extract_defines(pruned_source, external_consts);

    // 2. Line-preserving Qt meta-object syntax normalization for C++/Qt files
    let qt_norm = if is_cpp {
        normalize_qt_syntax(pruned_source)
    } else {
        QtNormResult::default()
    };
    let source: &str = qt_norm.normalized.as_deref().unwrap_or(pruned_source);

    // Update consts with any external macros
    for (k, v) in external_consts {
        const_macros.entry(k.clone()).or_insert(*v);
    }

    // 3. Parse AST using thread-local reusable tree-sitter-c / tree-sitter-cpp Parser
    let tree_opt = parse_with_thread_local_parser(source, is_cpp);
    let Some(tree) = tree_opt else {
        return empty_summary(
            rel_file,
            abs_path,
            mtime_ns,
            file_size,
            content_hash,
            is_cpp,
            is_header,
            includes,
            const_macros,
            all_defines,
            prune_res.pruned_lines,
        );
    };

    let src_bytes = source.as_bytes();
    let lines: Vec<&str> = pruned_source.split('\n').collect();

    let mut type_defs = Vec::new();
    let mut globals = Vec::new();
    let mut functions = Vec::new();
    let mut declarations = Vec::new();
    let mut top_level_macros = Vec::new();
    let mut using_namespaces = Vec::new();

    let mut file_var_types = external_var_types.clone();

    // First pass on top-level items to collect types and global variable types
    collect_top_level(
        tree.root_node(),
        src_bytes,
        rel_file,
        &lines,
        None,
        None,
        &qt_norm,
        &mut type_defs,
        &mut globals,
        &mut declarations,
        &mut top_level_macros,
        &mut using_namespaces,
        &mut file_var_types,
    );

    // Merge workspace header class fields with same-file class definitions so out-of-line `.cpp`
    // methods know their class's member fields (`this->m_field.fn()`, `m_cb()`, `for (auto& x : m_vec)`).
    let mut local_class_fields: HashMap<String, HashMap<String, String>> =
        external_class_fields.clone();
    for td in &type_defs {
        if matches!(td.kind, TypeKind::Class | TypeKind::Struct) && !td.fields.is_empty() {
            let entry = local_class_fields.entry(td.name.clone()).or_default();
            for fld in &td.fields {
                entry.insert(fld.name.clone(), fld.base_type.clone());
            }
        }
    }

    // Collect functions (including C++ namespace / class methods)
    collect_functions(
        tree.root_node(),
        src_bytes,
        rel_file,
        &lines,
        None,
        None,
        &file_var_types,
        &local_class_fields,
        &qt_norm,
        &mut functions,
    );

    // Line-level fallback scan for top-level embedded/kernel registration macros that may omit
    // trailing semicolons (e.g. `DECLARE_WORK`, `DEFINE_TIMER`, `K_THREAD_DEFINE`, `INIT_*_EXPORT`,
    // `module_platform_driver`, `NRF_SDH_BLE_OBSERVER`).
    scan_top_level_registration_macros(&pruned_source, &mut top_level_macros);

    // Attach initcall / EXPORT_SYMBOL hints from top-level macros onto functions
    let mut initcalls: HashMap<String, String> = HashMap::new();
    for mc in &top_level_macros {
        if matches!(
            mc.macro_name.as_str(),
            "module_init"
                | "module_exit"
                | "early_initcall"
                | "core_initcall"
                | "postcore_initcall"
                | "arch_initcall"
                | "subsys_initcall"
                | "fs_initcall"
                | "device_initcall"
                | "late_initcall"
                | "INIT_BOARD_EXPORT"
                | "INIT_PREV_EXPORT"
                | "INIT_DEVICE_EXPORT"
                | "INIT_COMPONENT_EXPORT"
                | "INIT_ENV_EXPORT"
                | "INIT_APP_EXPORT"
                | "MSH_CMD_EXPORT"
        ) {
            if let Some(arg0) = mc.args.first() {
                initcalls.insert(arg0.clone(), mc.macro_name.clone());
            }
        }
    }
    for f in &mut functions {
        if let Some(kind) = initcalls.get(&f.name) {
            f.initcall_kind = Some(kind.clone());
        }
    }

    FileSymbolSummary {
        rel_file: rel_file.to_string(),
        abs_path: abs_path.to_path_buf(),
        mtime_ns,
        file_size,
        content_hash,
        is_cpp,
        is_header,
        includes,
        using_namespaces,
        const_macros,
        all_defines,
        macro_call_bodies,
        type_defs,
        globals,
        functions,
        declarations,
        top_level_macros,
        pruned_ifdef_lines: prune_res.pruned_lines,
    }
}

fn empty_summary(
    rel_file: &str,
    abs_path: &std::path::Path,
    mtime_ns: u128,
    file_size: u64,
    content_hash: [u8; 32],
    is_cpp: bool,
    is_header: bool,
    includes: Vec<String>,
    const_macros: HashMap<String, i64>,
    all_defines: HashMap<String, Option<String>>,
    pruned_ifdef_lines: usize,
) -> FileSymbolSummary {
    FileSymbolSummary {
        rel_file: rel_file.to_string(),
        abs_path: abs_path.to_path_buf(),
        mtime_ns,
        file_size,
        content_hash,
        is_cpp,
        is_header,
        includes,
        using_namespaces: Vec::new(),
        const_macros,
        all_defines,
        macro_call_bodies: HashMap::new(),
        type_defs: Vec::new(),
        globals: Vec::new(),
        functions: Vec::new(),
        declarations: Vec::new(),
        top_level_macros: Vec::new(),
        pruned_ifdef_lines,
    }
}

pub fn extract_includes(content: &str) -> Vec<String> {
    static INC_RE: OnceLock<Regex> = OnceLock::new();
    let inc_re = INC_RE.get_or_init(|| Regex::new(r#"#\s*include\s*["<]([^">]+)[">]"#).unwrap());
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for caps in inc_re.captures_iter(content) {
        let p = caps[1].replace('\\', "/");
        if seen.insert(p.clone()) {
            out.push(p);
        }
    }
    out
}

/// Extract `#include` paths from active preprocessor branches only (skipping `#if 0` and
/// inactive target/chip `#ifdef` branches). Also returns lightweight top-level `#define`s
/// when `collect_defines` is requested (used for `*_conf.h` macro propagation during BFS).
pub fn extract_active_includes(
    raw_content: &str,
    project_defines: &HashMap<String, Option<String>>,
    strict_macros: bool,
    collect_defines: bool,
) -> (Vec<String>, HashMap<String, Option<String>>) {
    let (_, includes, defines) = extract_active_includes_with_pruned(
        raw_content,
        project_defines,
        strict_macros,
        collect_defines,
    );
    (includes, defines)
}

pub fn extract_active_includes_with_pruned(
    raw_content: &str,
    project_defines: &HashMap<String, Option<String>>,
    strict_macros: bool,
    collect_defines: bool,
) -> (
    crate::preprocessor::PruneResult,
    Vec<String>,
    HashMap<String, Option<String>>,
) {
    let pruned = prune_inactive_branches(raw_content, project_defines, strict_macros);
    let includes = extract_includes(&pruned.pruned_source);
    let defines = if collect_defines {
        let empty = HashMap::new();
        extract_defines(&pruned.pruned_source, &empty).0
    } else {
        HashMap::new()
    };
    (pruned, includes, defines)
}

fn parse_with_thread_local_parser(source: &str, is_cpp: bool) -> Option<tree_sitter::Tree> {
    use std::cell::RefCell;
    thread_local! {
        static C_PARSER: RefCell<Option<Parser>> = RefCell::new(None);
        static CPP_PARSER: RefCell<Option<Parser>> = RefCell::new(None);
    }
    if is_cpp {
        CPP_PARSER.with(|cell| {
            let mut opt = cell.borrow_mut();
            if opt.is_none() {
                let mut p = Parser::new();
                p.set_language(&tree_sitter_cpp::LANGUAGE.into()).ok()?;
                *opt = Some(p);
            }
            opt.as_mut()?.parse(source, None)
        })
    } else {
        C_PARSER.with(|cell| {
            let mut opt = cell.borrow_mut();
            if opt.is_none() {
                let mut p = Parser::new();
                p.set_language(&tree_sitter_c::LANGUAGE.into()).ok()?;
                *opt = Some(p);
            }
            opt.as_mut()?.parse(source, None)
        })
    }
}

fn extract_macro_callees(macro_name: &str, params: &HashSet<String>, body: &str) -> Vec<String> {
    static CALL_RE: OnceLock<Regex> = OnceLock::new();
    let call_re = CALL_RE.get_or_init(|| Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap());
    let mut out = Vec::new();
    for caps in call_re.captures_iter(body) {
        let ident = &caps[1];
        if ident != macro_name
            && !params.contains(ident)
            && !is_c_keyword(ident)
            && ident != "sizeof"
            && ident != "defined"
            && !out.iter().any(|x| x == ident)
        {
            out.push(ident.to_string());
        }
    }
    out
}

fn extract_defines(
    content: &str,
    external_consts: &HashMap<String, i64>,
) -> (
    HashMap<String, Option<String>>,
    HashMap<String, i64>,
    HashMap<String, Vec<String>>,
) {
    let mut all_defines: HashMap<String, Option<String>> = HashMap::new();
    let mut consts = external_consts.clone();
    let mut macro_call_bodies: HashMap<String, Vec<String>> = HashMap::new();
    let raw_lines: Vec<&str> = content.lines().collect();
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let raw_line = raw_lines[idx];
        idx += 1;
        let trimmed = raw_line.trim();
        if !trimmed.starts_with('#') {
            continue;
        }
        // Join backslash-continued multi-line macro definitions
        let mut joined = trimmed.to_string();
        while joined.ends_with('\\') && idx < raw_lines.len() {
            joined.pop();
            joined.push(' ');
            joined.push_str(raw_lines[idx].trim());
            idx += 1;
        }
        let after_hash = joined[1..].trim_start();
        if let Some(rest) = after_hash
            .strip_prefix("define")
            .filter(|r| r.starts_with(char::is_whitespace))
        {
            let body_owned = crate::preprocessor::strip_inline_comment(rest);
            let body = body_owned.trim();
            if body.is_empty() {
                continue;
            }
            let name_end = body
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(body.len());
            let name = &body[..name_end];
            if !is_c_ident(name) {
                continue;
            }
            let after_name = &body[name_end..];
            let (val_opt, macro_rhs, param_set) = if let Some(after_paren) = after_name.strip_prefix('(') {
                if let Some(close_idx) = after_paren.find(')') {
                    let pset: HashSet<String> = after_paren[..close_idx]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    let rhs = after_paren[close_idx + 1..].trim();
                    (None, Some(rhs), pset)
                } else {
                    (None, None, HashSet::new())
                }
            } else {
                let v = after_name.trim();
                let vo = if v.is_empty() { None } else { Some(v.to_string()) };
                (vo, if v.is_empty() { None } else { Some(v) }, HashSet::new())
            };
            if let Some(rhs) = macro_rhs {
                let callees = extract_macro_callees(name, &param_set, rhs);
                if !callees.is_empty() {
                    macro_call_bodies.insert(name.to_string(), callees);
                }
            }
            if let Some(ref val) = val_opt {
                if let Some(num) = eval_const_expr(val, &consts) {
                    consts.insert(name.to_string(), num);
                }
            }
            all_defines.insert(name.to_string(), val_opt);
        } else if let Some(rest) = after_hash
            .strip_prefix("undef")
            .filter(|r| r.starts_with(char::is_whitespace))
        {
            let ident = rest
                .split("//")
                .next()
                .unwrap_or("")
                .split("/*")
                .next()
                .unwrap_or("")
                .trim();
            if is_c_ident(ident) {
                all_defines.remove(ident);
                consts.remove(ident);
                macro_call_bodies.remove(ident);
            }
        }
    }
    (all_defines, consts, macro_call_bodies)
}

fn node_text<'a>(node: Node, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

fn contains_kind(node: Node, kind: &str) -> bool {
    if node.kind() == kind {
        return true;
    }
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        if contains_kind(ch, kind) {
            return true;
        }
    }
    false
}

fn find_first_kind<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    if node.kind() == kind {
        return Some(node);
    }
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        if let Some(found) = find_first_kind(ch, kind) {
            return Some(found);
        }
    }
    None
}

fn split_first_template_arg(inner: &str) -> &str {
    let mut depth = 0i32;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = (depth - 1).max(0),
            ',' if depth == 0 => return inner[..idx].trim(),
            _ => {}
        }
    }
    inner.trim()
}

fn unwrap_smart_ptr_type(cleaned: &str) -> String {
    let prefixes = [
        "std::unique_ptr<",
        "unique_ptr<",
        "std::shared_ptr<",
        "shared_ptr<",
        "std::weak_ptr<",
        "weak_ptr<",
        "std::optional<",
        "optional<",
        "std::reference_wrapper<",
        "reference_wrapper<",
        "QSharedPointer<",
        "QScopedPointer<",
        "QPointer<",
        "QWeakPointer<",
        "QExplicitlySharedDataPointer<",
        "QSharedDataPointer<",
    ];
    for p in prefixes {
        if let Some(rest) = cleaned.strip_prefix(p) {
            if let Some(inner) = rest.strip_suffix('>') {
                let first_arg = split_first_template_arg(inner);
                let unwrapped = first_arg
                    .trim_start_matches("const ")
                    .trim_start_matches("struct ")
                    .trim_start_matches("class ")
                    .trim_end_matches('*')
                    .trim_end_matches('&')
                    .trim();
                if !unwrapped.is_empty() {
                    return unwrapped.to_string();
                }
            }
        }
    }
    cleaned.to_string()
}

fn unwrap_container_elem_type(cleaned: &str) -> Option<String> {
    let prefixes = [
        "std::vector<",
        "vector<",
        "std::list<",
        "list<",
        "std::deque<",
        "deque<",
        "std::array<",
        "array<",
        "std::set<",
        "std::unordered_set<",
        "QList<",
        "QVector<",
        "QSet<",
        "QQueue<",
        "QStack<",
    ];
    for p in prefixes {
        if let Some(rest) = cleaned.strip_prefix(p) {
            if let Some(inner) = rest.strip_suffix('>') {
                let first_arg = split_first_template_arg(inner);
                let unwrapped = unwrap_smart_ptr_type(
                    first_arg
                        .trim_start_matches("const ")
                        .trim_start_matches("struct ")
                        .trim_start_matches("class ")
                        .trim_end_matches('*')
                        .trim_end_matches('&')
                        .trim(),
                );
                if !unwrapped.is_empty() {
                    return Some(unwrapped);
                }
            }
        }
    }
    None
}

fn scan_top_level_registration_macros(src: &str, out: &mut Vec<MacroCallInfo>) {
    static MACRO_RE: OnceLock<Regex> = OnceLock::new();
    let re = MACRO_RE.get_or_init(|| {
        Regex::new(
            r"^\s*(DECLARE_WORK|DECLARE_DELAYED_WORK|DEFINE_TIMER|DECLARE_TASKLET|K_THREAD_DEFINE|INIT_BOARD_EXPORT|INIT_PREV_EXPORT|INIT_DEVICE_EXPORT|INIT_COMPONENT_EXPORT|INIT_ENV_EXPORT|INIT_APP_EXPORT|MSH_CMD_EXPORT|module_platform_driver|module_i2c_driver|module_spi_driver|module_usb_driver|NRF_SDH_BLE_OBSERVER|NRF_SDH_SOC_OBSERVER|APP_TIMER_DEF)\s*\(([^)]*)\)",
        )
        .unwrap()
    });
    let mut existing: HashSet<(String, usize)> = out
        .iter()
        .map(|m| (m.macro_name.clone(), m.line))
        .collect();
    for (idx, line) in src.lines().enumerate() {
        let line_no = idx + 1;
        if let Some(caps) = re.captures(line) {
            let mname = caps[1].to_string();
            if existing.insert((mname.clone(), line_no)) {
                let args: Vec<String> = caps[2]
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                out.push(MacroCallInfo {
                    macro_name: mname,
                    args,
                    line: line_no,
                });
            }
        }
    }
}

fn is_async_lambda_call(call: Node, src: &[u8]) -> bool {
    let Some(fn_node) = call.child_by_field_name("function") else {
        return false;
    };
    let name = match fn_node.kind() {
        "identifier" => node_text(fn_node, src).trim(),
        "qualified_identifier" | "scoped_identifier" => {
            node_text(fn_node, src).trim().rsplit("::").next().unwrap_or("")
        }
        "field_expression" => fn_node
            .child_by_field_name("field")
            .map(|f| node_text(f, src).trim())
            .unwrap_or(""),
        _ => "",
    };
    matches!(
        name,
        "connect"
            | "singleShot"
            | "invokeMethod"
            | "async"
            | "thread"
            | "jthread"
            | "post"
            | "dispatch_async"
            | "setCallback"
            | "setHandler"
            | "registerCallback"
            | "addListener"
            | "onEvent"
            | "subscribe"
            | "then"
            | "schedule"
            | "enqueue"
            | "submit"
            | "runAsync"
            | "postTask"
    )
}

fn clean_type_name(raw: &str) -> String {
    let base = raw
        .trim()
        .trim_start_matches("const ")
        .trim_start_matches("volatile ")
        .trim_start_matches("static ")
        .trim_start_matches("struct ")
        .trim_start_matches("union ")
        .trim_start_matches("enum ")
        .trim_start_matches("class ")
        .trim();
    unwrap_smart_ptr_type(base)
}

fn normalize_param_type(raw_param: &str) -> String {
    let no_default = raw_param.split('=').next().unwrap_or(raw_param).trim();
    let tokens: Vec<&str> = no_default.split_whitespace().collect();
    if tokens.is_empty() {
        return String::new();
    }
    let joined = tokens.join(" ");
    let s = joined
        .replace(" *", "*")
        .replace("* ", "*")
        .replace(" &", "&")
        .replace("& ", "&")
        .replace("struct ", "")
        .replace("class ", "")
        .replace("enum ", "");
    s.trim().to_string()
}

fn extract_decl_base_type(decl: Node, src: &[u8]) -> Option<String> {
    if let Some(ty) = decl.child_by_field_name("type") {
        let cleaned = clean_type_name(node_text(ty, src));
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    None
}

fn extract_declarator_ident(node: Node, src: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier"
        | "field_identifier"
        | "type_identifier"
        | "destructor_name"
        | "operator_name"
        | "operator_cast" => {
            let t = node_text(node, src).trim();
            if t.is_empty() { None } else { Some(t.to_string()) }
        }
        "qualified_identifier" | "scoped_identifier" => {
            if let Some(name) = node.child_by_field_name("name") {
                extract_declarator_ident(name, src)
            } else {
                let txt = node_text(node, src).trim();
                txt.rsplit("::").next().map(|s| s.to_string())
            }
        }
        "init_declarator" => node
            .child_by_field_name("declarator")
            .and_then(|d| extract_declarator_ident(d, src)),
        "pointer_declarator"
        | "reference_declarator"
        | "array_declarator"
        | "parenthesized_declarator"
        | "attributed_declarator"
        | "function_declarator" => {
            if let Some(d) = node.child_by_field_name("declarator") {
                extract_declarator_ident(d, src)
            } else {
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    if let Some(id) = extract_declarator_ident(ch, src) {
                        return Some(id);
                    }
                }
                None
            }
        }
        _ => None,
    }
}

fn extract_array_dims(node: Node, src: &[u8]) -> Vec<String> {
    let mut dims = Vec::new();
    let mut cur = Some(node);
    while let Some(n) = cur {
        if n.kind() == "array_declarator" {
            if let Some(sz) = n.child_by_field_name("size") {
                dims.push(node_text(sz, src).trim().to_string());
            } else {
                dims.push(String::new());
            }
            cur = n.child_by_field_name("declarator");
        } else if matches!(
            n.kind(),
            "init_declarator" | "pointer_declarator" | "parenthesized_declarator"
        ) {
            cur = n.child_by_field_name("declarator");
        } else {
            break;
        }
    }
    dims
}

#[allow(clippy::too_many_arguments)]
fn collect_top_level(
    node: Node,
    src: &[u8],
    rel_file: &str,
    _lines: &[&str],
    ns: Option<&str>,
    cls: Option<&str>,
    qt_norm: &QtNormResult,
    type_defs: &mut Vec<TypeDefSummary>,
    globals: &mut Vec<GlobalVarSummary>,
    declarations: &mut Vec<DeclRef>,
    top_level_macros: &mut Vec<MacroCallInfo>,
    using_namespaces: &mut Vec<String>,
    var_types: &mut HashMap<String, String>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "type_definition" => {
                parse_typedef(child, src, rel_file, qt_norm, type_defs);
            }
            "struct_specifier" | "union_specifier" | "class_specifier" | "enum_specifier" => {
                parse_aggregate_type(child, src, rel_file, None, ns, qt_norm, type_defs);
            }
            "declaration" | "field_declaration" => {
                parse_top_level_decl(
                    child,
                    src,
                    rel_file,
                    ns,
                    qt_norm,
                    type_defs,
                    globals,
                    declarations,
                    var_types,
                );
            }
            "alias_declaration" => {
                // C++11 `using Alias = TargetType;`
                if let (Some(name_n), Some(type_n)) = (
                    child.child_by_field_name("name"),
                    child.child_by_field_name("type"),
                ) {
                    let alias_name = node_text(name_n, src).trim().to_string();
                    let raw_target = node_text(type_n, src).trim();
                    let is_ptr_alias = raw_target.contains('*');
                    let target_t = clean_type_name(raw_target);
                    if !alias_name.is_empty() && !target_t.is_empty() {
                        type_defs.push(TypeDefSummary {
                            name: alias_name,
                            kind: TypeKind::TypedefAlias(target_t),
                            fields: Vec::new(),
                            methods: Vec::new(),
                            base_classes: Vec::new(),
                            is_ptr_alias,
                            rel_file: rel_file.to_string(),
                            line_start: child.start_position().row + 1,
                            is_packed: false,
                            pack_align: None,
                            explicit_align: None,
                            enum_underlying: None,
                        });
                    }
                }
            }
            "using_declaration" => {
                let raw = node_text(child, src).trim();
                if let Some(rest) = raw.strip_prefix("using") {
                    let rest = rest.trim().trim_end_matches(';').trim();
                    if let Some(ns_part) = rest.strip_prefix("namespace") {
                        let ns_name = ns_part.trim().to_string();
                        if !ns_name.is_empty() && !using_namespaces.contains(&ns_name) {
                            using_namespaces.push(ns_name);
                        }
                    } else if let Some((ns_prefix, _sym)) = rest.rsplit_once("::") {
                        let ns_name = ns_prefix.trim().trim_start_matches("::").to_string();
                        if !ns_name.is_empty() && !using_namespaces.contains(&ns_name) {
                            using_namespaces.push(ns_name);
                        }
                    }
                }
            }
            "expression_statement" | "call_expression" => {
                // Top-level macros like module_init(foo); EXPORT_SYMBOL(bar);
                let call = if child.kind() == "call_expression" {
                    Some(child)
                } else {
                    find_first_kind(child, "call_expression")
                };
                if let Some(cn) = call {
                    if let Some(fn_node) = cn.child_by_field_name("function") {
                        let mname = node_text(fn_node, src).trim().to_string();
                        let mut args = Vec::new();
                        if let Some(al) = cn.child_by_field_name("arguments") {
                            let mut ac = al.walk();
                            for arg in al.children(&mut ac) {
                                if !matches!(arg.kind(), "(" | ")" | ",") {
                                    args.push(node_text(arg, src).trim().to_string());
                                }
                            }
                        }
                        top_level_macros.push(MacroCallInfo {
                            macro_name: mname,
                            args,
                            line: cn.start_position().row + 1,
                        });
                    }
                }
            }
            "namespace_definition" => {
                let own_ns = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, src).trim().to_string())
                    .filter(|s| !s.is_empty());
                let next_ns = match (ns, own_ns) {
                    (Some(p), Some(c)) => Some(format!("{}::{}", p, c)),
                    (None, Some(c)) => Some(c),
                    (Some(p), None) => Some(p.to_string()),
                    (None, None) => None,
                };
                if let Some(body) = child.child_by_field_name("body") {
                    collect_top_level(
                        body,
                        src,
                        rel_file,
                        _lines,
                        next_ns.as_deref(),
                        cls,
                        qt_norm,
                        type_defs,
                        globals,
                        declarations,
                        top_level_macros,
                        using_namespaces,
                        var_types,
                    );
                }
            }
            "preproc_if"
            | "preproc_ifdef"
            | "preproc_else"
            | "preproc_elif"
            | "linkage_specification"
            | "declaration_list"
            | "template_declaration" => {
                collect_top_level(
                    child,
                    src,
                    rel_file,
                    _lines,
                    ns,
                    cls,
                    qt_norm,
                    type_defs,
                    globals,
                    declarations,
                    top_level_macros,
                    using_namespaces,
                    var_types,
                );
            }
            _ => {}
        }
    }
}

fn parse_typedef(
    node: Node,
    src: &[u8],
    rel_file: &str,
    qt_norm: &QtNormResult,
    out: &mut Vec<TypeDefSummary>,
) {
    let mut alias_names = Vec::new();
    let mut is_ptr_alias = false;
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        if matches!(
            ch.kind(),
            "type_identifier" | "pointer_declarator" | "function_declarator" | "array_declarator"
        ) {
            if ch.kind() == "pointer_declarator" || contains_kind(ch, "pointer_declarator") {
                is_ptr_alias = true;
            }
            if let Some(id) = extract_declarator_ident(ch, src) {
                alias_names.push(id);
            }
        }
    }

    if let Some(ty) = node.child_by_field_name("type") {
        match ty.kind() {
            "struct_specifier" | "union_specifier" | "class_specifier" | "enum_specifier" => {
                parse_aggregate_type(
                    ty,
                    src,
                    rel_file,
                    alias_names.first().map(|s| s.as_str()),
                    None,
                    qt_norm,
                    out,
                );
                for extra in alias_names.iter().skip(1) {
                    if let Some(base_n) = alias_names.first() {
                        out.push(TypeDefSummary {
                            name: extra.clone(),
                            kind: TypeKind::TypedefAlias(base_n.clone()),
                            fields: Vec::new(),
                            methods: Vec::new(),
                            base_classes: Vec::new(),
                            is_ptr_alias,
                            rel_file: rel_file.to_string(),
                            line_start: node.start_position().row + 1,
                            is_packed: false,
                            pack_align: None,
                            explicit_align: None,
                            enum_underlying: None,
                        });
                    }
                }
            }
            _ => {
                let target_t = clean_type_name(node_text(ty, src));
                for alias in alias_names {
                    out.push(TypeDefSummary {
                        name: alias,
                        kind: TypeKind::TypedefAlias(target_t.clone()),
                        fields: Vec::new(),
                        methods: Vec::new(),
                        base_classes: Vec::new(),
                        is_ptr_alias,
                        rel_file: rel_file.to_string(),
                        line_start: node.start_position().row + 1,
                        is_packed: false,
                        pack_align: None,
                        explicit_align: None,
                        enum_underlying: None,
                    });
                }
            }
        }
    }
}

fn parse_aggregate_type(
    node: Node,
    src: &[u8],
    rel_file: &str,
    typedef_alias: Option<&str>,
    ns: Option<&str>,
    qt_norm: &QtNormResult,
    out: &mut Vec<TypeDefSummary>,
) {
    let kind = match node.kind() {
        "union_specifier" => TypeKind::Union,
        "class_specifier" => TypeKind::Class,
        "enum_specifier" => TypeKind::Enum,
        _ => TypeKind::Struct,
    };

    let tag_name = node
        .child_by_field_name("name")
        .map(|n| node_text(n, src).trim().to_string())
        .filter(|s| !s.is_empty());

    let mut base_classes = Vec::new();
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        if ch.kind() == "base_class_clause" {
            let mut bc = ch.walk();
            for sub in ch.children(&mut bc) {
                match sub.kind() {
                    "type_identifier" | "qualified_identifier" | "scoped_identifier" => {
                        let b = node_text(sub, src).trim().to_string();
                        if !b.is_empty() {
                            base_classes.push(b);
                        }
                    }
                    "template_type" => {
                        if let Some(nm) = sub.child_by_field_name("name") {
                            let b = node_text(nm, src).trim().to_string();
                            if !b.is_empty() {
                                base_classes.push(b);
                            }
                        }
                    }
                    "qualified_type" | "dependent_type" => {
                        let raw = node_text(sub, src).trim();
                        let stripped = raw.split('<').next().unwrap_or(raw).trim().to_string();
                        if !stripped.is_empty() {
                            base_classes.push(stripped);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let cls_owner = tag_name
        .as_deref()
        .or(typedef_alias)
        .unwrap_or("")
        .to_string();
    let qual_cls = match (ns, cls_owner.as_str()) {
        (Some(n), c) if !c.is_empty() && !c.contains("::") => format!("{}::{}", n, c),
        (_, c) => c.to_string(),
    };

    let raw_agg = node_text(node, src);
    let parent_raw = node.parent().map(|p| node_text(p, src)).unwrap_or("");
    let pragma_pack = detect_preceding_pragma_pack(src, node.start_byte());
    let is_packed = raw_agg.contains("__packed")
        || raw_agg.contains("((packed))")
        || raw_agg.contains("((__packed__))")
        || parent_raw.contains("__packed")
        || parent_raw.contains("((packed))")
        || parent_raw.contains("((__packed__))")
        || pragma_pack == Some(1);
    let pack_align = pragma_pack.or_else(|| if is_packed { Some(1) } else { None });
    let explicit_align = extract_explicit_align(raw_agg).or_else(|| extract_explicit_align(parent_raw));
    let enum_underlying = if matches!(kind, TypeKind::Enum) {
        extract_enum_underlying(node, src)
    } else {
        None
    };
    let agg_line = node.start_position().row + 1;

    let mut fields = Vec::new();
    let mut methods = Vec::new();
    let mut anon_counter = 0usize;
    if let Some(body) = node.child_by_field_name("body") {
        let mut bc = body.walk();
        for ch in body.children(&mut bc) {
            let actual = if ch.kind() == "template_declaration" {
                let mut tc = ch.walk();
                let found = ch.children(&mut tc).find(|n| {
                    matches!(n.kind(), "field_declaration" | "declaration" | "function_definition")
                });
                found.unwrap_or(ch)
            } else {
                ch
            };
            if matches!(
                actual.kind(),
                "struct_specifier" | "union_specifier" | "class_specifier" | "enum_specifier"
            ) {
                let nested_ns = if !qual_cls.is_empty() {
                    Some(qual_cls.as_str())
                } else {
                    ns
                };
                parse_aggregate_type(actual, src, rel_file, None, nested_ns, qt_norm, out);
                continue;
            }
            // Handle class-nested `using Alias = TargetType;` and `typedef TargetType Alias;`
            if actual.kind() == "alias_declaration" {
                if let (Some(name_n), Some(type_n)) = (
                    actual.child_by_field_name("name"),
                    actual.child_by_field_name("type"),
                ) {
                    let alias_name = node_text(name_n, src).trim().to_string();
                    let raw_target = node_text(type_n, src).trim();
                    let is_ptr_alias = raw_target.contains('*');
                    let target_t = clean_type_name(raw_target);
                    if !alias_name.is_empty() && !target_t.is_empty() {
                        let full_name = if !qual_cls.is_empty() {
                            format!("{}::{}", qual_cls, alias_name)
                        } else {
                            alias_name.clone()
                        };
                        out.push(TypeDefSummary {
                            name: full_name,
                            kind: TypeKind::TypedefAlias(target_t),
                            fields: Vec::new(),
                            methods: Vec::new(),
                            base_classes: Vec::new(),
                            is_ptr_alias,
                            rel_file: rel_file.to_string(),
                            line_start: actual.start_position().row + 1,
                            is_packed: false,
                            pack_align: None,
                            explicit_align: None,
                            enum_underlying: None,
                        });
                    }
                }
                continue;
            }
            if actual.kind() == "type_definition" {
                parse_typedef(actual, src, rel_file, qt_norm, out);
                continue;
            }
            if matches!(actual.kind(), "field_declaration" | "declaration" | "function_definition") {
                if let Some(fn_decl) = find_first_kind(actual, "function_declarator") {
                    if !is_func_ptr_declarator(actual) {
                        if !cls_owner.is_empty() {
                            if let Some(m) = parse_member_method_decl(
                                actual, fn_decl, src, rel_file, &cls_owner, &qual_cls, qt_norm,
                            ) {
                                methods.push(m);
                            }
                        }
                        continue;
                    }
                }
            }
            if actual.kind() == "field_declaration" {
                if let Some(ty_node) = actual.child_by_field_name("type") {
                    if matches!(ty_node.kind(), "struct_specifier" | "union_specifier")
                        && actual.child_by_field_name("declarator").is_none()
                    {
                        let inner_is_union = ty_node.kind() == "union_specifier";
                        let outer_is_union = matches!(kind, TypeKind::Union);
                        if inner_is_union || outer_is_union {
                            anon_counter += 1;
                            let owner_prefix = if cls_owner.is_empty() {
                                "anon"
                            } else {
                                cls_owner.as_str()
                            };
                            let synth_name = format!(
                                "{}::__anon_{}_{}",
                                owner_prefix,
                                if inner_is_union { "union" } else { "struct" },
                                anon_counter
                            );
                            parse_aggregate_type(
                                ty_node,
                                src,
                                rel_file,
                                Some(&synth_name),
                                None,
                                qt_norm,
                                out,
                            );
                            fields.push(TypeFieldSummary {
                                name: if inner_is_union {
                                    "<anonymous union>".to_string()
                                } else {
                                    "<anonymous struct>".to_string()
                                },
                                base_type: synth_name,
                                is_ptr: false,
                                is_fn_ptr: false,
                                array_dims: Vec::new(),
                                bitfield_bits: None,
                                bitfield_bits_expr: None,
                                explicit_align: extract_explicit_align(node_text(actual, src)),
                            });
                        } else {
                            let mut anon_out = Vec::new();
                            parse_aggregate_type(
                                ty_node,
                                src,
                                rel_file,
                                Some("__anon__"),
                                None,
                                qt_norm,
                                &mut anon_out,
                            );
                            if let Some(anon_td) = anon_out.into_iter().next() {
                                fields.extend(anon_td.fields);
                            }
                        }
                        continue;
                    }
                }
                let base_t = extract_decl_base_type(actual, src).unwrap_or_else(|| "int".to_string());
                let field_explicit_align = extract_explicit_align(node_text(actual, src));
                let (bitfield_bits, bitfield_bits_expr) =
                    if let Some(bf) = find_first_kind(actual, "bitfield_clause") {
                        let txt = node_text(bf, src)
                            .trim()
                            .trim_start_matches(':')
                            .trim()
                            .to_string();
                        if let Ok(n) = txt.parse::<u8>() {
                            (Some(n), None)
                        } else if !txt.is_empty() {
                            (None, Some(txt))
                        } else {
                            (None, None)
                        }
                    } else {
                        (None, None)
                    };
                let mut pushed_any = false;
                let mut fc = actual.walk();
                for sub in actual.children(&mut fc) {
                    if matches!(
                        sub.kind(),
                        "field_identifier"
                            | "pointer_declarator"
                            | "reference_declarator"
                            | "init_declarator"
                            | "array_declarator"
                            | "function_declarator"
                    ) {
                        let is_ptr = sub.kind() == "pointer_declarator"
                            || contains_kind(sub, "pointer_declarator");
                        let is_fn_ptr = contains_kind(sub, "function_declarator");
                        let dims = extract_array_dims(sub, src);
                        if let Some(fname) = extract_declarator_ident(sub, src) {
                            fields.push(TypeFieldSummary {
                                name: fname,
                                base_type: base_t.clone(),
                                is_ptr,
                                is_fn_ptr,
                                array_dims: dims,
                                bitfield_bits,
                                bitfield_bits_expr: bitfield_bits_expr.clone(),
                                explicit_align: field_explicit_align,
                            });
                            pushed_any = true;
                        }
                    }
                }
                if !pushed_any && (bitfield_bits.is_some() || bitfield_bits_expr.is_some()) {
                    fields.push(TypeFieldSummary {
                        name: "<unnamed bitfield>".to_string(),
                        base_type: base_t,
                        is_ptr: false,
                        is_fn_ptr: false,
                        array_dims: Vec::new(),
                        bitfield_bits,
                        bitfield_bits_expr,
                        explicit_align: field_explicit_align,
                    });
                }
            }
        }
    }

    if let Some(tn) = tag_name {
        if !fields.is_empty()
            || !methods.is_empty()
            || matches!(kind, TypeKind::Enum | TypeKind::Class)
            || !base_classes.is_empty()
        {
            out.push(TypeDefSummary {
                name: tn.clone(),
                kind: kind.clone(),
                fields: fields.clone(),
                methods: methods.clone(),
                base_classes: base_classes.clone(),
                is_ptr_alias: false,
                rel_file: rel_file.to_string(),
                line_start: agg_line,
                is_packed,
                pack_align,
                explicit_align,
                enum_underlying: enum_underlying.clone(),
            });
            if !qual_cls.is_empty() && qual_cls != tn {
                out.push(TypeDefSummary {
                    name: qual_cls.clone(),
                    kind: kind.clone(),
                    fields: fields.clone(),
                    methods: methods.clone(),
                    base_classes: base_classes.clone(),
                    is_ptr_alias: false,
                    rel_file: rel_file.to_string(),
                    line_start: agg_line,
                    is_packed,
                    pack_align,
                    explicit_align,
                    enum_underlying: enum_underlying.clone(),
                });
            }
        }
        if let Some(alias) = typedef_alias {
            if alias != tn {
                out.push(TypeDefSummary {
                    name: alias.to_string(),
                    kind: if fields.is_empty() && methods.is_empty() {
                        TypeKind::TypedefAlias(tn)
                    } else {
                        kind
                    },
                    fields,
                    methods,
                    base_classes,
                    is_ptr_alias: false,
                    rel_file: rel_file.to_string(),
                    line_start: agg_line,
                    is_packed,
                    pack_align,
                    explicit_align,
                    enum_underlying,
                });
            }
        }
    } else if let Some(alias) = typedef_alias {
        out.push(TypeDefSummary {
            name: alias.to_string(),
            kind,
            fields,
            methods,
            base_classes,
            is_ptr_alias: false,
            rel_file: rel_file.to_string(),
            line_start: agg_line,
            is_packed,
            pack_align,
            explicit_align,
            enum_underlying,
        });
    }
}

fn is_func_ptr_declarator(node: Node) -> bool {
    let target = if node.kind() == "init_declarator" {
        node.child_by_field_name("declarator").unwrap_or(node)
    } else {
        node
    };
    let Some(fn_decl) = (if target.kind() == "function_declarator" {
        Some(target)
    } else {
        find_first_kind(target, "function_declarator")
    }) else {
        return false;
    };
    if let Some(inner) = fn_decl.child_by_field_name("declarator") {
        if inner.kind() == "parenthesized_declarator"
            || contains_kind(inner, "parenthesized_declarator")
        {
            return contains_kind(inner, "pointer_declarator")
                || contains_kind(inner, "abstract_pointer_declarator");
        }
    }
    false
}

fn extract_explicit_align(raw: &str) -> Option<u32> {
    for marker in ["alignas(", "_Alignas(", "__align(", "aligned(", "__aligned__("] {
        if let Some(pos) = raw.find(marker) {
            let after = &raw[pos + marker.len()..];
            if let Some(end) = after.find(')') {
                let inner = after[..end].trim();
                if let Ok(n) = inner.parse::<u32>() {
                    if n.is_power_of_two() && n <= 4096 {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

fn extract_enum_underlying(node: Node, src: &[u8]) -> Option<String> {
    if let Some(base) = node.child_by_field_name("base") {
        let t = clean_type_name(node_text(base, src));
        if !t.is_empty() {
            return Some(t);
        }
    }
    let header = node_text(node, src).split('{').next().unwrap_or("");
    if let Some((_, rhs)) = header.split_once(':') {
        let t = clean_type_name(rhs);
        if !t.is_empty() {
            return Some(t);
        }
    }
    None
}

fn detect_preceding_pragma_pack(src: &[u8], byte_pos: usize) -> Option<u32> {
    let prefix = std::str::from_utf8(&src[..byte_pos.min(src.len())]).ok()?;
    let mut stack: Vec<Option<u32>> = Vec::new();
    let mut current: Option<u32> = None;
    for line in prefix.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("#pragma") else {
            continue;
        };
        let r = rest.trim();
        let Some(p) = r.strip_prefix("pack") else {
            continue;
        };
        let Some(lp) = p.find('(') else {
            continue;
        };
        let Some(rp) = p[lp + 1..].find(')') else {
            continue;
        };
        let inner = p[lp + 1..lp + 1 + rp].trim();
        if inner.is_empty() {
            current = None;
            continue;
        }
        let parts: Vec<&str> = inner.split(',').map(|s| s.trim()).collect();
        let first_low = parts.first().copied().unwrap_or("").to_ascii_lowercase();
        if first_low == "push" {
            stack.push(current);
            if let Some(last) = parts.last().filter(|_| parts.len() >= 2) {
                if let Ok(n) = last.parse::<u32>() {
                    if n.is_power_of_two() {
                        current = Some(n);
                    }
                }
            }
        } else if first_low == "pop" {
            current = stack.pop().unwrap_or(None);
        } else if let Some(last) = parts.last() {
            if let Ok(n) = last.parse::<u32>() {
                if n.is_power_of_two() {
                    current = Some(n);
                }
            }
        }
    }
    current
}

fn extract_fn_params_sig(fn_decl: Node, src: &[u8]) -> (Vec<String>, usize) {
    let mut sig = Vec::new();
    let mut min_arity = 0usize;
    if let Some(plist) = fn_decl.child_by_field_name("parameters") {
        let mut pc = plist.walk();
        for ch in plist.children(&mut pc) {
            if matches!(
                ch.kind(),
                "parameter_declaration" | "optional_parameter_declaration"
            ) {
                let raw_p = node_text(ch, src).trim();
                if raw_p == "void" {
                    continue;
                }
                let has_default = ch.kind() == "optional_parameter_declaration"
                    || ch.child_by_field_name("default_value").is_some()
                    || raw_p.contains('=');
                if !has_default {
                    min_arity += 1;
                }
                // Strip the parameter identifier using exact AST byte offsets so type names
                // like `int i`, `char c`, `const T &t` are never corrupted by substring replace.
                let type_only = if let Some(p_decl) = ch.child_by_field_name("declarator") {
                    if let Some(ident_leaf) = find_ident_leaf(p_decl) {
                        let ch_start = ch.start_byte();
                        let ch_end = ch.end_byte().min(src.len());
                        let rel_s = ident_leaf.start_byte().saturating_sub(ch_start);
                        let rel_e = ident_leaf.end_byte().saturating_sub(ch_start);
                        let ch_bytes = &src[ch_start..ch_end];
                        if rel_s <= rel_e && rel_e <= ch_bytes.len() {
                            let mut s = String::new();
                            if let Ok(pre) = std::str::from_utf8(&ch_bytes[..rel_s]) {
                                s.push_str(pre);
                            }
                            if let Ok(post) = std::str::from_utf8(&ch_bytes[rel_e..]) {
                                s.push_str(post);
                            }
                            s.split('=').next().unwrap_or(&s).to_string()
                        } else {
                            raw_p.split('=').next().unwrap_or(raw_p).to_string()
                        }
                    } else {
                        raw_p.split('=').next().unwrap_or(raw_p).to_string()
                    }
                } else {
                    raw_p.split('=').next().unwrap_or(raw_p).to_string()
                };
                sig.push(normalize_param_type(&type_only));
            }
        }
    }
    (sig, min_arity)
}

fn parse_member_method_decl(
    decl_node: Node,
    fn_decl: Node,
    src: &[u8],
    rel_file: &str,
    cls_owner: &str,
    qual_cls: &str,
    qt_norm: &QtNormResult,
) -> Option<MethodDeclSummary> {
    let name_node = fn_decl.child_by_field_name("declarator")?;
    let name = extract_declarator_ident(name_node, src)?;
    if name.is_empty() {
        return None;
    }
    let header_slice = if let Some(body) = decl_node.child_by_field_name("body") {
        &src[decl_node.start_byte()..body.start_byte().min(src.len())]
    } else {
        &src[decl_node.start_byte()..decl_node.end_byte().min(src.len())]
    };
    let raw = std::str::from_utf8(header_slice).unwrap_or("").trim();
    let tokens: Vec<&str> = raw
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .collect();
    let is_virtual = tokens.contains(&"virtual");
    let is_override = tokens.contains(&"override");
    let is_final = tokens.contains(&"final");
    let is_static = tokens.contains(&"static");
    let is_pure_virtual = decl_node.child_by_field_name("body").is_none()
        && (raw.trim_end_matches(';').trim().ends_with("= 0")
            || raw.trim_end_matches(';').trim().ends_with("=0"));
    let is_const = {
        let mut found = false;
        let mut c = fn_decl.walk();
        for ch in fn_decl.children(&mut c) {
            if ch.kind() == "type_qualifier" && node_text(ch, src).trim() == "const" {
                found = true;
                break;
            }
        }
        found
    };
    let (param_type_sig, min_arity) = extract_fn_params_sig(fn_decl, src);
    let max_arity = param_type_sig.len();
    let qualified_name = format!("{}::{}", qual_cls, name);
    let line_start = decl_node.start_position().row + 1;
    Some(MethodDeclSummary {
        name,
        qualified_name,
        class_name: cls_owner.to_string(),
        rel_file: rel_file.to_string(),
        param_type_sig,
        min_arity,
        max_arity,
        is_const,
        is_virtual,
        is_pure_virtual,
        is_override,
        is_final,
        is_static,
        is_signal: qt_norm.signal_lines.contains(&line_start),
        is_slot: qt_norm.slot_lines.contains(&line_start),
        line_start,
        signature: raw.split_whitespace().collect::<Vec<_>>().join(" "),
    })
}

#[allow(clippy::too_many_arguments)]
fn parse_top_level_decl(
    decl: Node,
    src: &[u8],
    rel_file: &str,
    ns: Option<&str>,
    qt_norm: &QtNormResult,
    type_defs: &mut Vec<TypeDefSummary>,
    globals: &mut Vec<GlobalVarSummary>,
    declarations: &mut Vec<DeclRef>,
    var_types: &mut HashMap<String, String>,
) {
    // Check if inline struct definition inside declaration
    if let Some(ty) = decl.child_by_field_name("type") {
        if matches!(
            ty.kind(),
            "struct_specifier" | "union_specifier" | "class_specifier" | "enum_specifier"
        ) && ty.child_by_field_name("body").is_some()
        {
            parse_aggregate_type(ty, src, rel_file, None, ns, qt_norm, type_defs);
        }
    }

    let raw_decl_txt = node_text(decl, src);
    let is_static = raw_decl_txt
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|t| t == "static");
    let is_extern = raw_decl_txt
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|t| t == "extern");
    let base_type = extract_decl_base_type(decl, src).unwrap_or_default();
    let line = decl.start_position().row + 1;
    let clean_sig = raw_decl_txt
        .trim()
        .trim_end_matches(';')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    let mut dc = decl.walk();
    for sub in decl.children(&mut dc) {
        if matches!(
            sub.kind(),
            "init_declarator"
                | "pointer_declarator"
                | "reference_declarator"
                | "array_declarator"
                | "function_declarator"
                | "identifier"
        ) {
            let is_fn_ptr = is_func_ptr_declarator(sub);
            if !is_fn_ptr
                && (sub.kind() == "function_declarator"
                    || contains_kind(sub, "function_declarator"))
            {
                if let Some(fn_name) = extract_declarator_ident(sub, src) {
                    let fn_decl_opt = find_first_kind(sub, "function_declarator");
                    let param_type_sig = fn_decl_opt
                        .map(|fd| extract_fn_params_sig(fd, src).0)
                        .unwrap_or_default();
                    let raw_decl_name = fn_decl_opt
                        .and_then(|fd| fd.child_by_field_name("declarator"))
                        .map(|dn| node_text(dn, src).trim().trim_start_matches("::"))
                        .unwrap_or(fn_name.as_str());
                    let qualified_name = match ns {
                        Some(n)
                            if !n.is_empty()
                                && !n.contains("__anon__")
                                && raw_decl_name != n
                                && !raw_decl_name.starts_with(&format!("{}::", n)) =>
                        {
                            format!("{}::{}", n, raw_decl_name)
                        }
                        _ => raw_decl_name.to_string(),
                    };
                    let name_pos = find_ident_leaf(sub).unwrap_or(sub).start_position();
                    declarations.push(DeclRef {
                        name: fn_name,
                        qualified_name,
                        signature: clean_sig.clone(),
                        param_type_sig,
                        is_extern,
                        line,
                        name_line: name_pos.row + 1,
                        name_col: name_pos.column,
                    });
                }
                continue;
            }
            let Some(vname) = extract_declarator_ident(sub, src) else {
                continue;
            };
            let is_ref = sub.kind() == "reference_declarator"
                || contains_kind(sub, "reference_declarator");
            let is_ptr = is_fn_ptr
                || is_ref
                || sub.kind() == "pointer_declarator"
                || contains_kind(sub, "pointer_declarator");
            let dims = extract_array_dims(sub, src);

            if !base_type.is_empty() {
                var_types
                    .entry(vname.clone())
                    .or_insert_with(|| base_type.clone());
            }

            let mut bindings = Vec::new();
            if sub.kind() == "init_declarator" {
                if let Some(val_node) = sub.child_by_field_name("value") {
                    extract_init_bindings(val_node, src, &mut bindings);
                }
            }

            globals.push(GlobalVarSummary {
                name: vname,
                type_str: if is_fn_ptr {
                    format!("{}(*)(...)", base_type)
                } else if is_ref {
                    format!("{} &", base_type)
                } else if is_ptr {
                    format!("{} *", base_type)
                } else {
                    base_type.clone()
                },
                base_type: base_type.clone(),
                is_static,
                is_extern,
                is_ptr,
                array_dims: dims,
                rel_file: rel_file.to_string(),
                line,
                struct_init_bindings: bindings,
            });
        }
    }
}

fn extract_init_bindings(node: Node, src: &[u8], out: &mut Vec<StructInitFieldBinding>) {
    if node.kind() == "initializer_pair" {
        let mut field_name: Option<String> = None;
        let mut is_subscript_desig = false;
        if let Some(desig) = node.child_by_field_name("designator") {
            let raw_d = node_text(desig, src).trim();
            if raw_d.starts_with('[') && raw_d.ends_with(']') {
                is_subscript_desig = true;
                field_name = Some(raw_d.to_string());
            } else {
                // Handle chained designators like `.driver.pm` -> `pm`
                let last_seg = raw_d.rsplit('.').next().unwrap_or(raw_d).trim();
                if is_c_ident(last_seg) {
                    field_name = Some(last_seg.to_string());
                }
            }
        }
        if field_name.is_none() {
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                if ch.kind() == "field_designator" {
                    let raw_d = node_text(ch, src).trim();
                    let last_seg = raw_d.rsplit('.').next().unwrap_or(raw_d).trim();
                    if is_c_ident(last_seg) {
                        field_name = Some(last_seg.to_string());
                    }
                } else if ch.kind() == "subscript_designator" {
                    let raw_d = node_text(ch, src).trim();
                    if !raw_d.is_empty() {
                        is_subscript_desig = true;
                        field_name = Some(raw_d.to_string());
                    }
                }
            }
        }
        if let Some(val) = node.child_by_field_name("value") {
            if val.kind() == "initializer_list" {
                // Recurse into nested struct/array initializers such as `.ops = { .read = my_read }`
                extract_init_bindings(val, src, out);
                return;
            }
            if let Some(fld) = field_name {
                if let Some(target_fn) = extract_fn_ident_from_expr(val, src) {
                    if !is_subscript_desig
                        || (!is_c_keyword(&target_fn)
                            && !target_fn
                                .chars()
                                .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit()))
                    {
                        out.push(StructInitFieldBinding {
                            field: fld,
                            target_fn,
                            line: node.start_position().row + 1,
                        });
                    }
                }
            }
        }
        return;
    }

    if node.kind() == "initializer_list" {
        let mut pos_idx = 0usize;
        let mut c = node.walk();
        for ch in node.children(&mut c) {
            if matches!(ch.kind(), "{" | "}" | ",") {
                continue;
            }
            if ch.kind() == "initializer_pair" || ch.kind() == "initializer_list" {
                extract_init_bindings(ch, src, out);
            } else if let Some(target_fn) = extract_fn_ident_from_expr(ch, src) {
                if !is_c_keyword(&target_fn)
                    && !target_fn
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
                {
                    out.push(StructInitFieldBinding {
                        field: format!("[{}]", pos_idx),
                        target_fn,
                        line: ch.start_position().row + 1,
                    });
                }
            }
            pos_idx += 1;
        }
        return;
    }

    let mut c = node.walk();
    for ch in node.children(&mut c) {
        extract_init_bindings(ch, src, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_functions(
    node: Node,
    src: &[u8],
    rel_file: &str,
    lines: &[&str],
    ns: Option<&str>,
    cls: Option<&str>,
    file_var_types: &HashMap<String, String>,
    local_class_fields: &HashMap<String, HashMap<String, String>>,
    qt_norm: &QtNormResult,
    out: &mut Vec<FuncSummary>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "function_definition" => {
                if let Some(f) = extract_function(
                    child,
                    src,
                    rel_file,
                    lines,
                    ns,
                    cls,
                    file_var_types,
                    local_class_fields,
                    qt_norm,
                ) {
                    out.push(f);
                }
            }
            "namespace_definition" => {
                let own_ns = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, src).trim().to_string())
                    .filter(|s| !s.is_empty());
                let next_ns = match (ns, own_ns) {
                    (Some(p), Some(c)) => Some(format!("{}::{}", p, c)),
                    (None, Some(c)) => Some(c),
                    (Some(p), None) => Some(format!("{}::__anon__", p)),
                    (None, None) => Some("__anon__".to_string()),
                };
                if let Some(body) = child.child_by_field_name("body") {
                    collect_functions(
                        body,
                        src,
                        rel_file,
                        lines,
                        next_ns.as_deref(),
                        cls,
                        file_var_types,
                        local_class_fields,
                        qt_norm,
                        out,
                    );
                }
            }
            "class_specifier" | "struct_specifier" => {
                let own_cls = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, src).trim().to_string())
                    .filter(|s| !s.is_empty());
                let next_cls = match (cls, own_cls) {
                    (Some(outer), Some(inner)) => Some(format!("{}::{}", outer, inner)),
                    (None, Some(inner)) => Some(inner),
                    (Some(outer), None) => Some(outer.to_string()),
                    (None, None) => None,
                };
                if let Some(body) = child.child_by_field_name("body") {
                    collect_functions(
                        body,
                        src,
                        rel_file,
                        lines,
                        ns,
                        next_cls.as_deref(),
                        file_var_types,
                        local_class_fields,
                        qt_norm,
                        out,
                    );
                }
            }
            "preproc_if"
            | "preproc_ifdef"
            | "preproc_else"
            | "preproc_elif"
            | "linkage_specification"
            | "declaration_list"
            | "field_declaration_list"
            | "template_declaration" => {
                collect_functions(
                    child,
                    src,
                    rel_file,
                    lines,
                    ns,
                    cls,
                    file_var_types,
                    local_class_fields,
                    qt_norm,
                    out,
                );
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_function(
    fn_node: Node,
    src: &[u8],
    rel_file: &str,
    lines: &[&str],
    ns: Option<&str>,
    enclosing_cls: Option<&str>,
    file_var_types: &HashMap<String, String>,
    local_class_fields: &HashMap<String, HashMap<String, String>>,
    qt_norm: &QtNormResult,
) -> Option<FuncSummary> {
    let decl_node = fn_node.child_by_field_name("declarator")?;
    let body_node = fn_node.child_by_field_name("body")?;
    let fn_decl = find_first_kind(decl_node, "function_declarator")?;
    let name_node = fn_decl.child_by_field_name("declarator")?;

    let (fn_name, scope_cls) = if matches!(name_node.kind(), "qualified_identifier" | "scoped_identifier") {
        let raw_q = node_text(name_node, src).trim();
        let parts: Vec<&str> = raw_q.split("::").collect();
        let nm = parts.last().copied().unwrap_or(raw_q).trim().to_string();
        let c_part = if parts.len() >= 2 {
            let joined = parts[..parts.len() - 1]
                .iter()
                .map(|seg| seg.split('<').next().unwrap_or(seg).trim())
                .collect::<Vec<_>>()
                .join("::");
            Some(joined)
        } else {
            enclosing_cls.map(|s| s.to_string())
        };
        (nm, c_part)
    } else {
        (
            extract_declarator_ident(name_node, src)?,
            enclosing_cls.map(|s| s.to_string()),
        )
    };

    if fn_name.is_empty() {
        return None;
    }

    let in_anon_ns = ns.map(|n| n.contains("__anon__")).unwrap_or(false);
    let clean_ns: Option<String> = ns.and_then(|n| {
        let filtered: Vec<&str> = n.split("::").filter(|s| !s.is_empty() && *s != "__anon__").collect();
        if filtered.is_empty() {
            None
        } else {
            Some(filtered.join("::"))
        }
    });

    let scope_cls: Option<String> = match (clean_ns.as_deref(), scope_cls) {
        (Some(n), Some(c)) if c != n && !c.starts_with(&format!("{}::", n)) => {
            Some(format!("{}::{}", n, c))
        }
        (_, other) => other,
    };

    let qualified_name = match (clean_ns.as_deref(), scope_cls.as_deref()) {
        (_, Some(c)) => format!("{}::{}", c, fn_name),
        (Some(n), None) => format!("{}::{}", n, fn_name),
        (None, None) => fn_name.clone(),
    };

    let line_start = fn_node.start_position().row + 1;
    let line_end = fn_node.end_position().row + 1;
    let name_pos = find_ident_leaf(name_node)
        .unwrap_or(name_node)
        .start_position();
    let name_line = name_pos.row + 1;
    let name_col = name_pos.column;

    let header_slice = &src[fn_node.start_byte()..body_node.start_byte().min(src.len())];
    let header_raw = std::str::from_utf8(header_slice).unwrap_or("");
    let signature = header_raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let return_type = fn_node
        .child_by_field_name("type")
        .map(|t| clean_type_name(node_text(t, src)))
        .filter(|s| !s.is_empty() && s != "void");

    let tokens: Vec<&str> = header_raw
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .collect();
    let is_static = tokens.contains(&"static") || in_anon_ns;
    let is_weak = tokens.contains(&"__WEAK")
        || tokens.contains(&"__weak")
        || header_raw.contains("attribute__((weak))")
        || header_raw.contains("attribute__((__weak__))")
        || header_raw.contains("attribute__ ((weak))");
    let is_inline = tokens.contains(&"inline")
        || tokens.contains(&"__inline")
        || tokens.contains(&"__inline__")
        || tokens.contains(&"__forceinline");
    let is_virtual = tokens.contains(&"virtual");
    let is_override = tokens.contains(&"override");
    let is_final = tokens.contains(&"final");
    let is_const_method = {
        let mut found = false;
        let mut c = fn_decl.walk();
        for ch in fn_decl.children(&mut c) {
            if ch.kind() == "type_qualifier" && node_text(ch, src).trim() == "const" {
                found = true;
                break;
            }
        }
        found
    };
    let (param_type_sig, min_arity) = extract_fn_params_sig(fn_decl, src);
    let is_isr = fn_name.ends_with("_IRQHandler")
        || fn_name.ends_with("_Handler")
        || tokens.contains(&"__interrupt");

    let doc_brief = extract_preceding_doc_brief(lines, line_start.saturating_sub(1));

    let body_start_idx = body_node.start_position().row;
    let body_end_idx = body_node.end_position().row;
    let snippet = build_snippet(lines, body_start_idx + 1, body_end_idx);

    // Parameters & same-file class fields
    let mut params = Vec::new();
    let mut local_var_types = HashMap::new();
    if let Some(ref cls) = scope_cls {
        let short_cls = cls.rsplit("::").next().unwrap_or(cls);
        if let Some(fields_map) = local_class_fields
            .get(cls)
            .or_else(|| local_class_fields.get(short_cls))
        {
            for (fname, ftype) in fields_map {
                local_var_types.insert(fname.clone(), ftype.clone());
            }
        }
        local_var_types.insert("this".to_string(), cls.clone());
    }
    let mut param_name_to_idx = HashMap::new();

    if let Some(plist) = fn_decl.child_by_field_name("parameters") {
        let mut pc = plist.walk();
        let mut p_idx = 0usize;
        for ch in plist.children(&mut pc) {
            if matches!(
                ch.kind(),
                "parameter_declaration" | "optional_parameter_declaration"
            ) {
                let raw_p = node_text(ch, src).trim();
                if raw_p == "void" {
                    continue;
                }
                let type_name = extract_decl_base_type(ch, src);
                let p_decl = ch.child_by_field_name("declarator");
                let is_ptr = p_decl
                    .map(|d| {
                        d.kind() == "pointer_declarator"
                            || d.kind() == "reference_declarator"
                            || contains_kind(d, "pointer_declarator")
                            || contains_kind(d, "reference_declarator")
                    })
                    .unwrap_or(false);
                let is_fn_ptr = p_decl
                    .map(|d| contains_kind(d, "function_declarator"))
                    .unwrap_or(false);
                let p_name = p_decl
                    .and_then(|d| extract_declarator_ident(d, src))
                    .unwrap_or_default();
                if !p_name.is_empty() {
                    param_name_to_idx.insert(p_name.clone(), p_idx);
                    if let Some(ref tn) = type_name {
                        local_var_types.insert(p_name.clone(), tn.clone());
                    }
                }
                params.push(AstParam {
                    index: p_idx,
                    name: p_name,
                    type_name,
                    is_ptr,
                    is_fn_ptr,
                });
                p_idx += 1;
            }
        }
    }

    let mut ctx = BodyWalkCtx {
        src,
        current_class: scope_cls.as_deref(),
        local_class_fields,
        param_name_to_idx,
        local_var_types,
        file_var_types,
        qt_emit_lines: &qt_norm.emit_lines,
        conditions: Vec::new(),
        local_decls: Vec::new(),
        seen_locals: HashSet::new(),
        has_vla_or_alloca: false,
        has_switch: false,
        switch_expr: None,
        switch_cases: Vec::new(),
        direct_calls: Vec::new(),
        indirect_calls: Vec::new(),
        slot_writes: Vec::new(),
        slot_copies: Vec::new(),
        param_forwards: Vec::new(),
        config_assignments: Vec::new(),
        referenced_idents: HashSet::new(),
        written_idents: HashSet::new(),
        read_ident_lines: HashMap::new(),
        write_ident_lines: HashMap::new(),
        heap_apis: Vec::new(),
    };

    // Walk constructor member initializer list (`Foo::Foo() : m(make()), Base(x) {}`)
    {
        let mut fc = fn_node.walk();
        for ch in fn_node.children(&mut fc) {
            if ch.kind() == "field_initializer_list" {
                ctx.walk(ch);
            }
        }
    }
    ctx.walk(body_node);

    let reads_globals: Vec<String> = ctx
        .referenced_idents
        .iter()
        .filter(|id| file_var_types.contains_key(*id) && !ctx.local_var_types.contains_key(*id))
        .cloned()
        .collect();
    let writes_globals: Vec<String> = ctx
        .written_idents
        .iter()
        .filter(|id| file_var_types.contains_key(*id) && !ctx.local_var_types.contains_key(*id))
        .cloned()
        .collect();
    let global_read_lines: HashMap<String, Vec<usize>> = ctx
        .read_ident_lines
        .into_iter()
        .filter(|(id, _)| file_var_types.contains_key(id) && !ctx.local_var_types.contains_key(id))
        .map(|(k, mut v)| {
            v.sort_unstable();
            v.dedup();
            (k, v)
        })
        .collect();
    let global_write_lines: HashMap<String, Vec<usize>> = ctx
        .write_ident_lines
        .into_iter()
        .filter(|(id, _)| file_var_types.contains_key(id) && !ctx.local_var_types.contains_key(id))
        .map(|(k, mut v)| {
            v.sort_unstable();
            v.dedup();
            (k, v)
        })
        .collect();

    Some(FuncSummary {
        name: fn_name,
        qualified_name,
        class_name: scope_cls.clone(),
        namespace: clean_ns,
        return_type,
        signature,
        rel_file: rel_file.to_string(),
        line_start,
        line_end,
        name_line,
        name_col,
        is_static,
        is_weak,
        is_inline,
        is_virtual,
        is_override,
        is_final,
        is_const_method,
        is_signal: qt_norm.signal_lines.contains(&line_start),
        is_slot: qt_norm.slot_lines.contains(&line_start),
        is_isr,
        initcall_kind: None,
        doc_brief,
        snippet,
        has_switch: ctx.has_switch,
        switch_expr: ctx.switch_expr,
        switch_cases: ctx.switch_cases,
        params,
        param_type_sig,
        min_arity,
        local_decls: ctx.local_decls,
        has_vla_or_alloca: ctx.has_vla_or_alloca,
        direct_calls: ctx.direct_calls,
        indirect_calls: ctx.indirect_calls,
        slot_writes: ctx.slot_writes,
        slot_copies: ctx.slot_copies,
        param_forwards: ctx.param_forwards,
        config_assignments: ctx.config_assignments,
        reads_globals,
        writes_globals,
        global_read_lines,
        global_write_lines,
        heap_apis: ctx.heap_apis,
    })
}

fn find_ident_leaf<'a>(node: Node<'a>) -> Option<Node<'a>> {
    if matches!(
        node.kind(),
        "identifier" | "field_identifier" | "destructor_name"
    ) {
        return Some(node);
    }
    if let Some(name) = node.child_by_field_name("name") {
        return find_ident_leaf(name);
    }
    if let Some(d) = node.child_by_field_name("declarator") {
        return find_ident_leaf(d);
    }
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        if let Some(leaf) = find_ident_leaf(ch) {
            return Some(leaf);
        }
    }
    None
}

fn build_snippet(lines: &[&str], start_idx: usize, end_idx: usize) -> String {
    if start_idx >= lines.len() || start_idx >= end_idx {
        return String::new();
    }
    let slice = &lines[start_idx..end_idx.min(lines.len())];
    let picked: Vec<&str> = slice
        .iter()
        .copied()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && t != "{" && t != "}"
        })
        .take(12)
        .collect();
    picked.join("\n")
}

fn extract_preceding_doc_brief(lines: &[&str], fn_start_idx: usize) -> Option<String> {
    let mut idx = fn_start_idx;
    let mut comment_lines: Vec<String> = Vec::new();
    let mut in_block = false;

    while idx > 0 && fn_start_idx - idx <= 30 {
        idx -= 1;
        let t = lines[idx].trim();
        if t.is_empty() {
            if !comment_lines.is_empty() && !in_block {
                break;
            }
            continue;
        }
        if t.ends_with("*/") {
            in_block = true;
        }
        if in_block {
            let cleaned = t
                .trim_start_matches("/**")
                .trim_start_matches("/*")
                .trim_end_matches("*/")
                .trim_start_matches('*')
                .trim();
            if !cleaned.is_empty() && !cleaned.chars().all(|c| c == '*' || c == '-' || c == '=') {
                comment_lines.push(cleaned.to_string());
            }
            if t.starts_with("/*") {
                break;
            }
        } else if t.starts_with("//") {
            let cleaned = t.trim_start_matches('/').trim();
            if !cleaned.is_empty() {
                comment_lines.push(cleaned.to_string());
            }
        } else {
            break;
        }
    }

    if comment_lines.is_empty() {
        return None;
    }
    comment_lines.reverse();

    let mut brief_parts = Vec::new();
    let mut collecting_brief = false;
    for l in &comment_lines {
        if let Some(pos) = l.find("@brief").or_else(|| l.find("\\brief")) {
            collecting_brief = true;
            let rest = l[(pos + 6)..].trim();
            if !rest.is_empty() {
                brief_parts.push(rest.to_string());
            }
        } else if collecting_brief {
            if l.starts_with('@') || l.starts_with('\\') {
                break;
            }
            brief_parts.push(l.clone());
            if brief_parts.len() >= 3 {
                break;
            }
        }
    }

    let raw = if !brief_parts.is_empty() {
        brief_parts.join(" ")
    } else {
        comment_lines
            .into_iter()
            .filter(|l| !l.starts_with('@') && !l.contains("Copyright"))
            .take(2)
            .collect::<Vec<_>>()
            .join(" ")
    };

    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() { None } else { Some(compact) }
}

struct BodyWalkCtx<'a> {
    src: &'a [u8],
    current_class: Option<&'a str>,
    local_class_fields: &'a HashMap<String, HashMap<String, String>>,
    param_name_to_idx: HashMap<String, usize>,
    local_var_types: HashMap<String, String>,
    file_var_types: &'a HashMap<String, String>,
    qt_emit_lines: &'a HashSet<usize>,
    conditions: Vec<String>,
    local_decls: Vec<AstLocalDecl>,
    seen_locals: HashSet<String>,
    has_vla_or_alloca: bool,
    has_switch: bool,
    switch_expr: Option<String>,
    switch_cases: Vec<String>,
    direct_calls: Vec<AstDirectCall>,
    indirect_calls: Vec<AstIndirectCall>,
    slot_writes: Vec<AstSlotWrite>,
    slot_copies: Vec<AstSlotCopy>,
    param_forwards: Vec<AstParamForward>,
    config_assignments: Vec<String>,
    referenced_idents: HashSet<String>,
    written_idents: HashSet<String>,
    read_ident_lines: HashMap<String, Vec<usize>>,
    write_ident_lines: HashMap<String, Vec<usize>>,
    heap_apis: Vec<String>,
}

impl<'a> BodyWalkCtx<'a> {
    fn record_read(&mut self, id: String, line: usize) {
        self.referenced_idents.insert(id.clone());
        let entry = self.read_ident_lines.entry(id).or_default();
        if entry.len() < 32 && entry.last().copied() != Some(line) {
            entry.push(line);
        }
    }

    fn record_write(&mut self, id: String, line: usize) {
        self.written_idents.insert(id.clone());
        let entry = self.write_ident_lines.entry(id).or_default();
        if entry.len() < 32 && entry.last().copied() != Some(line) {
            entry.push(line);
        }
    }

    fn walk_lhs_read_subexprs(&mut self, lhs: Node) {
        match lhs.kind() {
            "subscript_expression" => {
                if let Some(arg) = lhs.child_by_field_name("argument") {
                    self.walk_lhs_read_subexprs(arg);
                }
                if let Some(idx_node) = lhs.child_by_field_name("index") {
                    self.walk(idx_node);
                }
            }
            "field_expression" => {
                if let Some(arg) = lhs.child_by_field_name("argument") {
                    self.walk_lhs_read_subexprs(arg);
                }
            }
            "pointer_expression" => {
                if let Some(arg) = lhs.child_by_field_name("argument") {
                    self.walk(arg);
                }
            }
            "parenthesized_expression" => {
                let mut c = lhs.walk();
                for ch in lhs.children(&mut c) {
                    if !matches!(ch.kind(), "(" | ")") {
                        self.walk_lhs_read_subexprs(ch);
                    }
                }
            }
            _ => {}
        }
    }
    fn resolve_var_type(&self, var: &str) -> Option<String> {
        self.local_var_types
            .get(var)
            .or_else(|| self.file_var_types.get(var))
            .cloned()
    }

    fn walk(&mut self, node: Node) {
        match node.kind() {
            "declaration" => {
                self.handle_local_declaration(node);
                // Still walk initializers for call expressions & slot writes
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    if ch.kind() == "init_declarator" {
                        if let Some(val) = ch.child_by_field_name("value") {
                            self.walk(val);
                        }
                    }
                }
            }
            "if_statement" => {
                let cond_txt = node
                    .child_by_field_name("condition")
                    .map(|c| compact_expr(node_text(c, self.src)))
                    .unwrap_or_default();
                if let Some(cond_node) = node.child_by_field_name("condition") {
                    self.walk(cond_node);
                }
                if let Some(cons) = node.child_by_field_name("consequence") {
                    if !cond_txt.is_empty() {
                        self.conditions.push(format!("if {}", cond_txt));
                    }
                    self.walk(cons);
                    if !cond_txt.is_empty() {
                        self.conditions.pop();
                    }
                }
                if let Some(alt) = node.child_by_field_name("alternative") {
                    if !cond_txt.is_empty() {
                        self.conditions.push(format!("else !({})", cond_txt));
                    }
                    self.walk(alt);
                    if !cond_txt.is_empty() {
                        self.conditions.pop();
                    }
                }
            }
            "switch_statement" => {
                self.has_switch = true;
                if self.switch_expr.is_none() {
                    self.switch_expr = node
                        .child_by_field_name("condition")
                        .map(|c| compact_expr(node_text(c, self.src)));
                }
                if let Some(cond) = node.child_by_field_name("condition") {
                    self.walk(cond);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk(body);
                }
            }
            "case_statement" => {
                let label_txt = node
                    .child_by_field_name("value")
                    .map(|v| format!("case {}", compact_expr(node_text(v, self.src))))
                    .unwrap_or_else(|| "default".to_string());
                if let Some(v) = node.child_by_field_name("value") {
                    let cs = compact_expr(node_text(v, self.src));
                    if !self.switch_cases.contains(&cs) && self.switch_cases.len() < 12 {
                        self.switch_cases.push(cs);
                    }
                }
                self.conditions.push(label_txt);
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    if Some(ch) != node.child_by_field_name("value") {
                        self.walk(ch);
                    }
                }
                self.conditions.pop();
            }
            "for_range_loop" => {
                // C++11 range-for: `for (auto &x : vec) { x.run(); }`
                if let (Some(decl_n), Some(right_n)) = (
                    node.child_by_field_name("declarator"),
                    node.child_by_field_name("right"),
                ) {
                    if let Some(vname) = extract_declarator_ident(decl_n, self.src) {
                        let explicit_ty = node
                            .child_by_field_name("type")
                            .map(|t| clean_type_name(node_text(t, self.src)))
                            .filter(|s| !s.is_empty() && s != "auto");
                        let inferred_ty = explicit_ty.or_else(|| {
                            let container_id = extract_lhs_root_ident(right_n, self.src)?;
                            let container_ty = self.resolve_var_type(&container_id)?;
                            unwrap_container_elem_type(&container_ty)
                        });
                        if let Some(elem_ty) = inferred_ty {
                            self.local_var_types.insert(vname, elem_ty);
                        }
                    }
                }
                if let Some(right_n) = node.child_by_field_name("right") {
                    self.walk(right_n);
                }
                if let Some(body_n) = node.child_by_field_name("body") {
                    self.walk(body_n);
                }
            }
            "assignment_expression" => {
                self.handle_assignment(node);
                // Walk index/pointer subexpressions recursively on LHS (e.g. `g_arr[g_idx].f = 1` reads `g_idx`)
                if let Some(left) = node.child_by_field_name("left") {
                    self.walk_lhs_read_subexprs(left);
                }
                if let Some(right) = node.child_by_field_name("right") {
                    // When assigning a lambda directly to a callback slot (`m_cb = [this]{ done(); };`),
                    // `handle_assignment` already captured its calls into `slot_writes`; avoid also
                    // walking it as synchronous direct calls.
                    if right.kind() != "lambda_expression" {
                        self.walk(right);
                    }
                }
            }
            "update_expression" => {
                // `g++`, `--g`, `obj->cnt++`
                let line = node.start_position().row + 1;
                if let Some(arg) = node.child_by_field_name("argument") {
                    if let Some(lhs_id) = extract_lhs_root_ident(arg, self.src) {
                        self.record_write(lhs_id.clone(), line);
                        self.record_read(lhs_id, line);
                    }
                    self.walk(arg);
                }
            }
            "call_expression" => {
                let is_async_lambda = is_async_lambda_call(node, self.src);
                self.handle_call(node, is_async_lambda);
                if let Some(al) = node.child_by_field_name("arguments") {
                    if is_async_lambda {
                        // Skip descending into lambda_expression args of async/Qt connect() so
                        // async callback calls are linked via async edges rather than synchronous calls.
                        let mut ac = al.walk();
                        for ch in al.children(&mut ac) {
                            if ch.kind() != "lambda_expression" {
                                self.walk(ch);
                            }
                        }
                    } else {
                        self.walk(al);
                    }
                }
            }
            "new_expression" => {
                self.handle_new_expression(node);
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    self.walk(ch);
                }
            }
            "delete_expression" => {
                self.handle_delete_expression(node);
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    self.walk(ch);
                }
            }
            "field_initializer" => {
                self.handle_field_initializer(node);
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    if matches!(ch.kind(), "argument_list" | "initializer_list") {
                        self.walk(ch);
                    }
                }
            }
            "qualified_identifier" | "scoped_identifier" => {
                let line = node.start_position().row + 1;
                let txt = node_text(node, self.src).trim();
                if let Some(last) = txt.rsplit("::").next() {
                    if is_c_ident(last) {
                        self.record_read(last.to_string(), line);
                    }
                }
                if !txt.is_empty() {
                    self.record_read(txt.to_string(), line);
                }
            }
            "identifier" => {
                let id = node_text(node, self.src).trim();
                if is_c_ident(id) {
                    self.record_read(id.to_string(), node.start_position().row + 1);
                }
            }
            _ => {
                let mut c = node.walk();
                for ch in node.children(&mut c) {
                    self.walk(ch);
                }
            }
        }
    }

    fn collect_arg_list(&self, list_node: Node) -> (Vec<AstCallArg>, Vec<Option<String>>) {
        let mut args = Vec::new();
        let mut arg_types = Vec::new();
        let mut ac = list_node.walk();
        let mut idx = 0usize;
        for ch in list_node.children(&mut ac) {
            if !matches!(ch.kind(), "(" | ")" | "{" | "}" | ",") {
                let is_lambda = ch.kind() == "lambda_expression";
                let raw_text = compact_expr(node_text(ch, self.src));
                let ident = extract_fn_ident_from_expr(ch, self.src);
                let address_of_ident = extract_address_of_ident(ch, self.src);
                let arg_ty = self.infer_call_arg_type(ch);
                arg_types.push(arg_ty);
                args.push(AstCallArg {
                    index: idx,
                    raw_text,
                    ident,
                    address_of_ident,
                    is_lambda,
                    lambda_calls: Vec::new(),
                });
                idx += 1;
            }
        }
        (args, arg_types)
    }

    fn strip_template_segments(raw_ty: &str) -> String {
        let trimmed = raw_ty.trim().trim_start_matches("::");
        trimmed
            .split("::")
            .map(|seg| seg.split('<').next().unwrap_or(seg).trim())
            .filter(|seg| !seg.is_empty())
            .collect::<Vec<_>>()
            .join("::")
    }

    fn is_non_primitive_class_type(clean_ty: &str) -> bool {
        !clean_ty.is_empty()
            && clean_ty != "auto"
            && clean_ty != "void"
            && !is_c_keyword(clean_ty)
            && primitive_size_and_align(clean_ty, 8, crate::types::TargetAbi::Lp64).is_none()
    }

    fn handle_new_expression(&mut self, node: Node) {
        let Some(ty_node) = node.child_by_field_name("type") else {
            return;
        };
        let raw_ty = clean_type_name(node_text(ty_node, self.src));
        let clean_ty = Self::strip_template_segments(&raw_ty);
        if !Self::is_non_primitive_class_type(&clean_ty) {
            return;
        }
        let short_ty = clean_ty.rsplit("::").next().unwrap_or(&clean_ty).to_string();
        if short_ty.is_empty() {
            return;
        }
        let (args, arg_types) = node
            .child_by_field_name("arguments")
            .map(|al| self.collect_arg_list(al))
            .unwrap_or_default();
        self.direct_calls.push(AstDirectCall {
            callee: short_ty,
            qualifier: Some(clean_ty),
            receiver_var: None,
            receiver_call: None,
            line: node.start_position().row + 1,
            col: ty_node.start_position().column,
            expr: compact_expr(node_text(node, self.src)),
            args,
            arg_types,
            is_explicit_qualified: true,
            is_value_receiver: false,
            is_emit: false,
            conditions: self.conditions.clone(),
        });
    }

    fn handle_delete_expression(&mut self, node: Node) {
        let mut c = node.walk();
        let target = node.children(&mut c).find(|ch| {
            !matches!(
                ch.kind(),
                "delete" | "[" | "]" | "::" | "comment"
            )
        });
        let Some(target_node) = target else {
            return;
        };
        let line = node.start_position().row + 1;
        let col = target_node.start_position().column;
        let expr = compact_expr(node_text(node, self.src));

        // Unwrap `this->m_ptr` to member `m_ptr`, or extract root variable identifier
        let var_ident: Option<String> = if target_node.kind() == "field_expression" {
            let arg_txt = target_node
                .child_by_field_name("argument")
                .map(|a| node_text(a, self.src).trim())
                .unwrap_or("");
            if arg_txt == "this" || arg_txt == "(*this)" {
                target_node
                    .child_by_field_name("field")
                    .map(|f| node_text(f, self.src).trim().to_string())
            } else {
                target_node
                    .child_by_field_name("field")
                    .map(|f| node_text(f, self.src).trim().to_string())
                    .or_else(|| extract_lhs_root_ident(target_node, self.src))
            }
        } else {
            extract_lhs_root_ident(target_node, self.src)
        };

        let Some(vname) = var_ident else {
            return;
        };
        if let Some(raw_ty) = self.resolve_var_type(&vname) {
            let clean_ty = Self::strip_template_segments(&clean_type_name(&raw_ty));
            if Self::is_non_primitive_class_type(&clean_ty) {
                let short_ty = clean_ty.rsplit("::").next().unwrap_or(&clean_ty);
                self.direct_calls.push(AstDirectCall {
                    callee: format!("~{}", short_ty),
                    qualifier: Some(clean_ty),
                    receiver_var: None,
                    receiver_call: None,
                    line,
                    col,
                    expr,
                    args: Vec::new(),
                    arg_types: Vec::new(),
                    is_explicit_qualified: true,
                    is_value_receiver: false,
                    is_emit: false,
                    conditions: self.conditions.clone(),
                });
            }
        } else if self.current_class.is_some() {
            // Cross-file member field whose header wasn't pre-merged yet: defer to SymbolGraph
            self.direct_calls.push(AstDirectCall {
                callee: "~".to_string(),
                qualifier: None,
                receiver_var: Some(format!("__dtor_member__:{}", vname)),
                receiver_call: None,
                line,
                col,
                expr,
                args: Vec::new(),
                arg_types: Vec::new(),
                is_explicit_qualified: false,
                is_value_receiver: false,
                is_emit: false,
                conditions: self.conditions.clone(),
            });
        }
    }

    fn handle_field_initializer(&mut self, node: Node) {
        let mut init_target: Option<Node> = None;
        let mut arg_list: Option<Node> = None;
        let mut c = node.walk();
        for ch in node.children(&mut c) {
            match ch.kind() {
                "argument_list" | "initializer_list" => {
                    arg_list = Some(ch);
                }
                "field_identifier"
                | "type_identifier"
                | "identifier"
                | "qualified_identifier"
                | "scoped_identifier"
                | "template_type" => {
                    if init_target.is_none() {
                        init_target = Some(ch);
                    }
                }
                _ => {}
            }
        }
        let Some(t_node) = init_target else {
            return;
        };
        let raw_name = node_text(t_node, self.src).trim();
        let clean_name = Self::strip_template_segments(raw_name);
        if clean_name.is_empty() {
            return;
        }
        let (args, arg_types) = arg_list
            .map(|al| self.collect_arg_list(al))
            .unwrap_or_default();
        let line = node.start_position().row + 1;
        let col = t_node.start_position().column;
        let expr = compact_expr(node_text(node, self.src));

        // If `clean_name` is a known member field of `current_class`, resolve its field type's constructor
        if !clean_name.contains("::") {
            if let Some(field_ty) = self.local_var_types.get(&clean_name).cloned() {
                if !self.param_name_to_idx.contains_key(&clean_name) {
                    let clean_fty = Self::strip_template_segments(&clean_type_name(&field_ty));
                    if Self::is_non_primitive_class_type(&clean_fty) {
                        let short_fty = clean_fty.rsplit("::").next().unwrap_or(&clean_fty).to_string();
                        self.direct_calls.push(AstDirectCall {
                            callee: short_fty,
                            qualifier: Some(clean_fty),
                            receiver_var: None,
                            receiver_call: None,
                            line,
                            col,
                            expr,
                            args,
                            arg_types,
                            is_explicit_qualified: true,
                            is_value_receiver: false,
                            is_emit: false,
                            conditions: self.conditions.clone(),
                        });
                    }
                    return;
                }
            }
        }

        // Otherwise it is either a base-class constructor (`: Base(x)`) or a cross-file member field (`: m_sub(x)`);
        // tag `receiver_var` so SymbolGraph checks `resolve_member_field_type` first and falls back to `Base::Base`.
        let short_name = clean_name.rsplit("::").next().unwrap_or(&clean_name).to_string();
        if Self::is_non_primitive_class_type(&short_name) {
            self.direct_calls.push(AstDirectCall {
                callee: short_name,
                qualifier: Some(clean_name.clone()),
                receiver_var: if !clean_name.contains("::") {
                    Some(format!("__init_or_base__:{}", clean_name))
                } else {
                    None
                },
                receiver_call: None,
                line,
                col,
                expr,
                args,
                arg_types,
                is_explicit_qualified: true,
                is_value_receiver: false,
                is_emit: false,
                conditions: self.conditions.clone(),
            });
        }
    }

    fn handle_local_declaration(&mut self, decl: Node) {
        let raw = node_text(decl, self.src);
        let is_static = raw
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|t| t == "static");
        let Some(base_type) = extract_decl_base_type(decl, self.src) else {
            return;
        };

        let mut c = decl.walk();
        for ch in decl.children(&mut c) {
            if matches!(
                ch.kind(),
                "init_declarator"
                    | "pointer_declarator"
                    | "reference_declarator"
                    | "array_declarator"
                    | "identifier"
            ) {
                let Some(vname) = extract_declarator_ident(ch, self.src) else {
                    continue;
                };
                if is_c_keyword(&vname) {
                    continue;
                }
                let is_raw_ptr =
                    ch.kind() == "pointer_declarator" || contains_kind(ch, "pointer_declarator");
                let is_ref = ch.kind() == "reference_declarator"
                    || contains_kind(ch, "reference_declarator");
                let is_ptr = is_raw_ptr || is_ref;
                let dims = extract_array_dims(ch, self.src);
                let mut resolved_base_type = base_type.clone();
                if resolved_base_type == "auto" && ch.kind() == "init_declarator" {
                    if let Some(val_node) = ch.child_by_field_name("value") {
                        if let Some(inferred) = infer_auto_init_type(val_node, self.src) {
                            resolved_base_type = inferred;
                        }
                    }
                }
                self.local_var_types
                    .entry(vname.clone())
                    .or_insert_with(|| resolved_base_type.clone());

                if !is_static && self.seen_locals.insert(vname.clone()) {
                    self.local_decls.push(AstLocalDecl {
                        name: vname,
                        type_str: if is_ref && !is_raw_ptr {
                            format!("{} &", resolved_base_type)
                        } else if is_raw_ptr {
                            format!("{} *", resolved_base_type)
                        } else if !dims.is_empty() {
                            format!("{}[{}]", resolved_base_type, dims.join("]["))
                        } else {
                            resolved_base_type.clone()
                        },
                        base_type: resolved_base_type.clone(),
                        is_ptr,
                        is_static,
                        array_dims: dims.clone(),
                    });
                }

                // Check for inline struct init `.cb = func` AND explicit C++ stack construction `T x(a, b)` / `T x{a, b}`
                if ch.kind() == "init_declarator" {
                    if let Some(val_node) = ch.child_by_field_name("value") {
                        let mut bindings = Vec::new();
                        extract_init_bindings(val_node, self.src, &mut bindings);
                        let had_bindings = !bindings.is_empty();
                        for b in bindings {
                            let lhs_slots = vec![
                                SlotKey::StructField(base_type.clone(), b.field.clone()),
                                SlotKey::FieldOnly(b.field.clone()),
                            ];
                            let rhs_param_index = self.param_name_to_idx.get(&b.target_fn).copied();
                            self.slot_writes.push(AstSlotWrite {
                                lhs_slots,
                                lhs_field: Some(b.field),
                                rhs_ident: b.target_fn,
                                rhs_param_index,
                                line: b.line,
                                expr: compact_expr(node_text(ch, self.src)),
                                conditions: self.conditions.clone(),
                            });
                        }

                        let is_direct_ctor_syntax = val_node.kind() == "argument_list"
                            || (val_node.kind() == "initializer_list"
                                && !had_bindings
                                && !contains_kind(val_node, "field_designator"));
                        if !is_ptr && dims.is_empty() && is_direct_ctor_syntax {
                            let clean_ty = Self::strip_template_segments(&resolved_base_type);
                            if Self::is_non_primitive_class_type(&clean_ty) {
                                let short_ty =
                                    clean_ty.rsplit("::").next().unwrap_or(&clean_ty).to_string();
                                let (c_args, c_arg_types) = self.collect_arg_list(val_node);
                                self.direct_calls.push(AstDirectCall {
                                    callee: short_ty,
                                    qualifier: Some(clean_ty),
                                    receiver_var: None,
                                    receiver_call: None,
                                    line: ch.start_position().row + 1,
                                    col: ch.start_position().column,
                                    expr: compact_expr(node_text(decl, self.src)),
                                    args: c_args,
                                    arg_types: c_arg_types,
                                    is_explicit_qualified: true,
                                    is_value_receiver: false,
                                    is_emit: false,
                                    conditions: self.conditions.clone(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    fn handle_assignment(&mut self, assign: Node) {
        let Some(lhs) = assign.child_by_field_name("left") else {
            return;
        };
        let Some(rhs) = assign.child_by_field_name("right") else {
            return;
        };
        let line = assign.start_position().row + 1;
        let expr = compact_expr(node_text(assign, self.src));

        // Track global writes (note: `*g_ptr = 1` reads `g_ptr` rather than writing `g_ptr`;
        // compound assignments like `g_flag |= 1` both read and write `g_flag`)
        let is_compound = assign
            .child_by_field_name("operator")
            .map(|op| node_text(op, self.src).trim() != "=")
            .unwrap_or(false);
        let lhs_is_pure_deref = lhs.kind() == "pointer_expression"
            && lhs
                .child_by_field_name("operator")
                .map(|op| node_text(op, self.src).trim() == "*")
                .unwrap_or(true);
        if let Some(lhs_id) = extract_lhs_root_ident(lhs, self.src) {
            if lhs_is_pure_deref {
                self.record_read(lhs_id, line);
            } else {
                self.record_write(lhs_id.clone(), line);
                if is_compound {
                    self.record_read(lhs_id, line);
                }
            }
        }

        // Track hardware/config assignment for meaningful brief
        if (lhs.kind() == "field_expression" || contains_kind(lhs, "field_expression"))
            && self.config_assignments.len() < 8
        {
            let rhs_t = compact_expr(node_text(rhs, self.src));
            if !rhs_t.contains('(') && rhs_t.len() <= 40 {
                self.config_assignments
                    .push(format!("{}={}", compact_expr(node_text(lhs, self.src)), rhs_t));
            }
        }

        let lhs_slots = self.extract_slot_keys_from_expr(lhs);
        if lhs_slots.is_empty() {
            return;
        }
        let lhs_field = lhs
            .child_by_field_name("field")
            .map(|f| node_text(f, self.src).trim().to_string());

        if rhs.kind() == "lambda_expression" {
            for lc in self.extract_lambda_calls(rhs) {
                let rhs_ident = if let Some(ref q) = lc.qualifier {
                    format!("{}::{}", q, lc.callee)
                } else {
                    lc.callee
                };
                self.slot_writes.push(AstSlotWrite {
                    lhs_slots: lhs_slots.clone(),
                    lhs_field: lhs_field.clone(),
                    rhs_ident,
                    rhs_param_index: None,
                    line,
                    expr: expr.clone(),
                    conditions: self.conditions.clone(),
                });
            }
            return;
        }

        // Handle `m_cb = std::bind(&Worker::run, this, ...)`
        if rhs.kind() == "call_expression" {
            if let Some(fn_n) = rhs.child_by_field_name("function") {
                let fn_txt = node_text(fn_n, self.src).trim();
                if fn_txt == "bind" || fn_txt.ends_with("::bind") || fn_txt == "bind_front" || fn_txt.ends_with("::bind_front") {
                    if let Some(al) = rhs.child_by_field_name("arguments") {
                        let first_arg = {
                            let mut ac = al.walk();
                            let found = al
                                .children(&mut ac)
                                .find(|ch| !matches!(ch.kind(), "(" | ")" | ","));
                            found
                        };
                        if let Some(first_arg) = first_arg {
                            if let Some(bound_fn) = extract_fn_ident_from_expr(first_arg, self.src) {
                                self.slot_writes.push(AstSlotWrite {
                                    lhs_slots,
                                    lhs_field,
                                    rhs_ident: bound_fn,
                                    rhs_param_index: None,
                                    line,
                                    expr,
                                    conditions: self.conditions.clone(),
                                });
                                return;
                            }
                        }
                    }
                }
            }
        }

        if let Some(rhs_ident) = extract_fn_ident_from_expr(rhs, self.src) {
            let rhs_param_index = self.param_name_to_idx.get(&rhs_ident).copied();
            if rhs_param_index.is_some() || !self.local_var_types.contains_key(&rhs_ident) {
                self.slot_writes.push(AstSlotWrite {
                    lhs_slots,
                    lhs_field,
                    rhs_ident,
                    rhs_param_index,
                    line,
                    expr,
                    conditions: self.conditions.clone(),
                });
                return;
            }
        }

        let rhs_slots = self.extract_slot_keys_from_expr(rhs);
        if !rhs_slots.is_empty() {
            self.slot_copies.push(AstSlotCopy {
                dst_slots: lhs_slots,
                src_slots: rhs_slots,
                line,
                expr,
            });
        }
    }

    fn handle_call(&mut self, call: Node, is_async_lambda: bool) {
        let Some(fn_node) = call.child_by_field_name("function") else {
            return;
        };
        let line = call.start_position().row + 1;
        let col = fn_node.start_position().column;
        let expr = compact_expr(node_text(call, self.src));
        let is_emit = self.qt_emit_lines.contains(&line);

        let mut args = Vec::new();
        let mut arg_types: Vec<Option<String>> = Vec::new();
        if let Some(al) = call.child_by_field_name("arguments") {
            let mut ac = al.walk();
            let mut idx = 0usize;
            for ch in al.children(&mut ac) {
                if !matches!(ch.kind(), "(" | ")" | ",") {
                    let is_lambda = ch.kind() == "lambda_expression";
                    let lambda_calls = if is_lambda && is_async_lambda {
                        self.extract_lambda_calls(ch)
                    } else {
                        Vec::new()
                    };
                    let raw_text = compact_expr(node_text(ch, self.src));
                    let ident = extract_fn_ident_from_expr(ch, self.src);
                    let address_of_ident = extract_address_of_ident(ch, self.src);
                    // Track address-taken globals passed to mutating APIs like `memset(&g, ...)`
                    if idx == 0 {
                        if let Some(ref addr_id) = address_of_ident {
                            let fn_txt = node_text(fn_node, self.src).trim();
                            if matches!(
                                fn_txt,
                                "memset" | "memcpy" | "memmove" | "strcpy" | "strncpy" | "sprintf" | "snprintf" | "scanf" | "sscanf"
                            ) {
                                self.written_idents.insert(addr_id.clone());
                            }
                        }
                    }
                    let arg_ty = self.infer_call_arg_type(ch);
                    arg_types.push(arg_ty);
                    args.push(AstCallArg {
                        index: idx,
                        raw_text,
                        ident,
                        address_of_ident,
                        is_lambda,
                        lambda_calls,
                    });
                    idx += 1;
                }
            }
        }

        // Emit explicit constructor call for `std::make_unique<T>(...)` / `std::make_shared<T>(...)`
        if fn_node.kind() == "template_function" {
            let raw_tfn = node_text(fn_node, self.src).trim();
            for prefix in [
                "std::make_unique<",
                "make_unique<",
                "std::make_shared<",
                "make_shared<",
            ] {
                if let Some(after) = raw_tfn.strip_prefix(prefix) {
                    if let Some(end) = find_balanced_angle_close(after) {
                        let first_t = split_first_template_arg(&after[..end]);
                        let clean_ty = Self::strip_template_segments(&clean_type_name(first_t));
                        if Self::is_non_primitive_class_type(&clean_ty) {
                            let short_ty =
                                clean_ty.rsplit("::").next().unwrap_or(&clean_ty).to_string();
                            self.direct_calls.push(AstDirectCall {
                                callee: short_ty,
                                qualifier: Some(clean_ty),
                                receiver_var: None,
                                receiver_call: None,
                                line,
                                col,
                                expr: expr.clone(),
                                args: args.clone(),
                                arg_types: arg_types.clone(),
                                is_explicit_qualified: true,
                                is_value_receiver: false,
                                is_emit: false,
                                conditions: self.conditions.clone(),
                            });
                        }
                    }
                    break;
                }
            }
        }

        // Unwrap `template_function` (`foo<int>()`, `std::make_shared<T>()`, `qobject_cast<W*>(p)`)
        // and `parenthesized_expression` (`(*fp)()`, `(*ops->write)()`, `(obj->*pmf)()`).
        let eff_fn = if fn_node.kind() == "template_function" {
            fn_node.child_by_field_name("name").unwrap_or(fn_node)
        } else if fn_node.kind() == "parenthesized_expression" {
            unwrap_paren_call_target(fn_node)
        } else {
            fn_node
        };

        match eff_fn.kind() {
            "identifier" => {
                let callee = node_text(eff_fn, self.src).trim().to_string();
                if callee == "alloca" || callee == "__builtin_alloca" {
                    self.has_vla_or_alloca = true;
                }
                if is_heap_api(&callee) && !self.heap_apis.contains(&callee) {
                    self.heap_apis.push(callee.clone());
                }
                if let Some(p_idx) = self.param_name_to_idx.get(&callee).copied() {
                    self.indirect_calls.push(AstIndirectCall {
                        receiver: callee,
                        receiver_type: None,
                        field: None,
                        callee_param_index: Some(p_idx),
                        slot_keys: Vec::new(),
                        line,
                        col,
                        expr,
                        conditions: self.conditions.clone(),
                    });
                    return;
                }

                // Parameter forwarding check: calling foo(..., cb_param, ...)
                for arg in &args {
                    if let Some(ref ident) = arg.ident {
                        if let Some(&p_idx) = self.param_name_to_idx.get(ident) {
                            self.param_forwards.push(AstParamForward {
                                param_index: p_idx,
                                callee: callee.clone(),
                                callee_arg_index: arg.index,
                                line,
                                expr: expr.clone(),
                            });
                        }
                    }
                }

                // Keep both direct call (if it's a normal function) AND check if callee is:
                // 1) a local fn-ptr / std::function, 2) an implicit `this->m_cb()` field, or 3) a global fp
                let is_local_callable = self.local_decls.iter().any(|d| {
                    d.name == callee
                        && (d.type_str.contains("(*")
                            || d.base_type.contains("function")
                            || d.type_str.contains("std::function"))
                });
                let is_explicit_local = self.local_decls.iter().any(|d| d.name == callee);
                let class_member_ty = self.current_class.and_then(|cls| {
                    let short_cls = cls.rsplit("::").next().unwrap_or(cls);
                    self.local_class_fields
                        .get(cls)
                        .or_else(|| self.local_class_fields.get(short_cls))
                        .and_then(|m| m.get(&callee))
                        .cloned()
                });
                if is_local_callable {
                    self.indirect_calls.push(AstIndirectCall {
                        receiver: callee.clone(),
                        receiver_type: None,
                        field: None,
                        callee_param_index: None,
                        slot_keys: vec![SlotKey::GlobalVar(callee.clone())],
                        line,
                        col,
                        expr: expr.clone(),
                        conditions: self.conditions.clone(),
                    });
                } else if class_member_ty.is_some() && !is_explicit_local {
                    let cls_name = self.current_class.unwrap_or("this").to_string();
                    let short_cls = cls_name.rsplit("::").next().unwrap_or(&cls_name).to_string();
                    let slot_keys = vec![
                        SlotKey::StructField(short_cls.clone(), callee.clone()),
                        SlotKey::VarField(short_cls, callee.clone()),
                        SlotKey::FieldOnly(callee.clone()),
                        SlotKey::GlobalVar(callee.clone()),
                    ];
                    self.indirect_calls.push(AstIndirectCall {
                        receiver: "this".to_string(),
                        receiver_type: self.current_class.map(|s| s.to_string()),
                        field: Some(callee.clone()),
                        callee_param_index: None,
                        slot_keys,
                        line,
                        col,
                        expr: expr.clone(),
                        conditions: self.conditions.clone(),
                    });
                } else if self.file_var_types.contains_key(&callee)
                    && !self.local_var_types.contains_key(&callee)
                {
                    let slot_keys = vec![SlotKey::GlobalVar(callee.clone())];
                    self.indirect_calls.push(AstIndirectCall {
                        receiver: callee.clone(),
                        receiver_type: None,
                        field: None,
                        callee_param_index: None,
                        slot_keys,
                        line,
                        col,
                        expr: expr.clone(),
                        conditions: self.conditions.clone(),
                    });
                }

                if !is_c_keyword(&callee) {
                    self.direct_calls.push(AstDirectCall {
                        callee,
                        qualifier: None,
                        receiver_var: None,
                        receiver_call: None,
                        line,
                        col,
                        expr,
                        args,
                        arg_types,
                        is_explicit_qualified: false,
                        is_value_receiver: false,
                        is_emit,
                        conditions: self.conditions.clone(),
                    });
                }
            }
            "qualified_identifier" | "scoped_identifier" => {
                let raw_q = node_text(eff_fn, self.src).trim();
                let parts: Vec<&str> = raw_q.split("::").collect();
                let callee_raw = parts.last().copied().unwrap_or(raw_q).trim();
                let callee = callee_raw.split('<').next().unwrap_or(callee_raw).trim().to_string();
                let qualifier = if parts.len() >= 2 {
                    Some(
                        parts[..parts.len() - 1]
                            .iter()
                            .map(|s| s.split('<').next().unwrap_or(s).trim())
                            .collect::<Vec<_>>()
                            .join("::"),
                    )
                } else {
                    None
                };
                self.direct_calls.push(AstDirectCall {
                    callee,
                    qualifier,
                    receiver_var: None,
                    receiver_call: None,
                    line,
                    col,
                    expr,
                    args,
                    arg_types,
                    is_explicit_qualified: true,
                    is_value_receiver: false,
                    is_emit,
                    conditions: self.conditions.clone(),
                });
            }
            "field_expression" => {
                let field_name = eff_fn
                    .child_by_field_name("field")
                    .map(|f| {
                        let t = node_text(f, self.src).trim();
                        t.split('<').next().unwrap_or(t).trim().to_string()
                    });
                let recv_node = eff_fn.child_by_field_name("argument");
                let receiver_call = recv_node.and_then(|r| {
                    if r.kind() == "call_expression" {
                        r.child_by_field_name("function").and_then(|fn_n| match fn_n.kind() {
                            "identifier" => Some(node_text(fn_n, self.src).trim().to_string()),
                            "field_expression" => fn_n
                                .child_by_field_name("field")
                                .map(|f| node_text(f, self.src).trim().to_string()),
                            "qualified_identifier" | "scoped_identifier" => node_text(fn_n, self.src)
                                .trim()
                                .rsplit("::")
                                .next()
                                .map(|s| s.to_string()),
                            _ => None,
                        })
                    } else {
                        None
                    }
                });
                // Unwrap `this->m_field` in `this->m_field.method()` / `this->m_field->method()`
                // to the direct class member name `m_field` while preserving genuine multi-struct
                // chains (`dev->ops->read()`).
                let this_member_recv: Option<String> = recv_node.and_then(|r| {
                    if r.kind() == "field_expression" {
                        let arg_t = r
                            .child_by_field_name("argument")
                            .map(|a| node_text(a, self.src).trim())
                            .unwrap_or("");
                        if arg_t == "this" || arg_t == "(*this)" {
                            return r
                                .child_by_field_name("field")
                                .map(|f| node_text(f, self.src).trim().to_string());
                        }
                    }
                    None
                });
                let full_recv_expr = recv_node
                    .map(|r| compact_expr(node_text(r, self.src)))
                    .filter(|s| !s.is_empty());
                let receiver = if let Some(ref m_recv) = this_member_recv {
                    m_recv.clone()
                } else {
                    recv_node
                        .and_then(|r| {
                            if r.kind() == "field_expression" {
                                full_recv_expr.clone()
                            } else if r.kind() == "subscript_expression" {
                                extract_lhs_root_ident(r, self.src)
                            } else {
                                extract_lhs_root_ident(r, self.src)
                            }
                        })
                        .unwrap_or_else(|| "obj".to_string())
                };
                let immediate_recv = recv_node
                    .and_then(|r| {
                        if r.kind() == "field_expression" {
                            r.child_by_field_name("field")
                                .map(|f| node_text(f, self.src).trim().to_string())
                        } else {
                            extract_lhs_root_ident(r, self.src)
                        }
                    })
                    .unwrap_or_else(|| receiver.clone());
                let root_receiver = recv_node
                    .and_then(|r| extract_lhs_root_ident(r, self.src))
                    .unwrap_or_else(|| receiver.clone());
                let is_subscript_recv = recv_node.map(|r| r.kind() == "subscript_expression").unwrap_or(false);
                let is_chained_field_recv = this_member_recv.is_none()
                    && recv_node.map(|r| r.kind() == "field_expression").unwrap_or(false);
                let receiver_type = if is_subscript_recv {
                    self.resolve_var_type(&root_receiver)
                        .and_then(|ct| unwrap_container_elem_type(&ct).or(Some(ct)))
                } else if is_chained_field_recv {
                    // Only use immediate field name if known locally; do NOT mistakenly stamp
                    // `dev`'s type onto `dev->ops->read()`!
                    self.resolve_var_type(&immediate_recv)
                } else {
                    self.resolve_var_type(&receiver)
                        .or_else(|| self.resolve_var_type(&root_receiver))
                };
                let is_dot_op = node_text(eff_fn, self.src).contains('.') && !node_text(eff_fn, self.src).contains("->");
                let is_val_recv = is_dot_op && !self.local_decls.iter().any(|d| d.name == receiver && d.is_ptr);
                let slot_keys = self.extract_slot_keys_from_expr(eff_fn);

                let field_col = eff_fn
                    .child_by_field_name("field")
                    .map(|f| f.start_position().column)
                    .unwrap_or(col);

                // Also emit direct call candidate for C++ `obj->method()` / `this->method()` / `getBus()->method()`
                if let Some(ref fld) = field_name {
                    self.direct_calls.push(AstDirectCall {
                        callee: fld.clone(),
                        qualifier: receiver_type.clone(),
                        receiver_var: Some(receiver.clone()),
                        receiver_call,
                        line,
                        col: field_col,
                        expr: expr.clone(),
                        args: args.clone(),
                        arg_types,
                        is_explicit_qualified: false,
                        is_value_receiver: is_val_recv,
                        is_emit,
                        conditions: self.conditions.clone(),
                    });
                }

                self.indirect_calls.push(AstIndirectCall {
                    receiver,
                    receiver_type,
                    field: field_name,
                    callee_param_index: None,
                    slot_keys,
                    line,
                    col: field_col,
                    expr,
                    conditions: self.conditions.clone(),
                });
            }
            "subscript_expression" => {
                let slot_keys = self.extract_slot_keys_from_expr(eff_fn);
                let recv = extract_lhs_root_ident(eff_fn, self.src)
                    .unwrap_or_else(|| "arr".to_string());
                self.indirect_calls.push(AstIndirectCall {
                    receiver: recv,
                    receiver_type: None,
                    field: None,
                    callee_param_index: None,
                    slot_keys,
                    line,
                    col,
                    expr,
                    conditions: self.conditions.clone(),
                });
            }
            "binary_expression" => {
                // Pointer-to-member call `(obj->*pmf)()` or `(obj.*pmf)()`
                let lhs_id = eff_fn
                    .child_by_field_name("left")
                    .and_then(|n| extract_lhs_root_ident(n, self.src))
                    .unwrap_or_else(|| "obj".to_string());
                let rhs_id = eff_fn
                    .child_by_field_name("right")
                    .and_then(|n| extract_lhs_root_ident(n, self.src));
                let recv_ty = self.resolve_var_type(&lhs_id);
                let mut slot_keys = Vec::new();
                if let Some(ref rf) = rhs_id {
                    slot_keys.push(SlotKey::GlobalVar(rf.clone()));
                    if let Some(ref ty) = recv_ty {
                        slot_keys.push(SlotKey::StructField(ty.clone(), rf.clone()));
                    }
                }
                self.indirect_calls.push(AstIndirectCall {
                    receiver: lhs_id,
                    receiver_type: recv_ty,
                    field: rhs_id,
                    callee_param_index: None,
                    slot_keys,
                    line,
                    col,
                    expr,
                    conditions: self.conditions.clone(),
                });
            }
            _ => {}
        }
    }

    fn extract_lambda_calls(&self, lambda_node: Node) -> Vec<AstLambdaCall> {
        let Some(body) = lambda_node.child_by_field_name("body") else {
            return Vec::new();
        };
        let mut lambda_vars = self.local_var_types.clone();
        // Inject lambda parameter types (`[](Foo *f){ f->run(); }`) into sub_ctx
        if let Some(decl) = lambda_node.child_by_field_name("declarator") {
            if let Some(plist) = decl.child_by_field_name("parameters") {
                let mut pc = plist.walk();
                for ch in plist.children(&mut pc) {
                    if matches!(
                        ch.kind(),
                        "parameter_declaration" | "optional_parameter_declaration"
                    ) {
                        if let Some(ty) = extract_decl_base_type(ch, self.src) {
                            if let Some(pname) = ch
                                .child_by_field_name("declarator")
                                .and_then(|d| extract_declarator_ident(d, self.src))
                            {
                                lambda_vars.insert(pname, ty);
                            }
                        }
                    }
                }
            }
        }
        let mut sub_ctx = BodyWalkCtx {
            src: self.src,
            current_class: self.current_class,
            local_class_fields: self.local_class_fields,
            param_name_to_idx: HashMap::new(),
            local_var_types: lambda_vars,
            file_var_types: self.file_var_types,
            qt_emit_lines: self.qt_emit_lines,
            conditions: Vec::new(),
            local_decls: Vec::new(),
            seen_locals: HashSet::new(),
            has_vla_or_alloca: false,
            has_switch: false,
            switch_expr: None,
            switch_cases: Vec::new(),
            direct_calls: Vec::new(),
            indirect_calls: Vec::new(),
            slot_writes: Vec::new(),
            slot_copies: Vec::new(),
            param_forwards: Vec::new(),
            config_assignments: Vec::new(),
            referenced_idents: HashSet::new(),
            written_idents: HashSet::new(),
            read_ident_lines: HashMap::new(),
            write_ident_lines: HashMap::new(),
            heap_apis: Vec::new(),
        };
        sub_ctx.walk(body);
        sub_ctx
            .direct_calls
            .into_iter()
            .map(|c| AstLambdaCall {
                callee: c.callee,
                qualifier: c.qualifier,
                receiver_var: c.receiver_var,
                line: c.line,
            })
            .collect()
    }

    fn extract_slot_keys_from_expr(&self, expr: Node) -> Vec<SlotKey> {
        let mut keys = Vec::new();
        match expr.kind() {
            "identifier" => {
                let v = node_text(expr, self.src).trim();
                if is_c_ident(v) && !is_c_keyword(v) {
                    keys.push(SlotKey::GlobalVar(v.to_string()));
                    if let Some(cls) = self.current_class {
                        let short_cls = cls.rsplit("::").next().unwrap_or(cls);
                        let is_field = self
                            .local_class_fields
                            .get(cls)
                            .or_else(|| self.local_class_fields.get(short_cls))
                            .map(|m| m.contains_key(v))
                            .unwrap_or(false);
                        if is_field {
                            keys.push(SlotKey::StructField(short_cls.to_string(), v.to_string()));
                            keys.push(SlotKey::VarField(short_cls.to_string(), v.to_string()));
                            keys.push(SlotKey::FieldOnly(v.to_string()));
                        }
                    }
                }
            }
            "subscript_expression" => {
                if let Some(arr) = expr.child_by_field_name("argument") {
                    if let Some(id) = extract_lhs_root_ident(arr, self.src) {
                        keys.push(SlotKey::GlobalVar(id));
                    }
                }
            }
            "field_expression" => {
                let field = expr
                    .child_by_field_name("field")
                    .map(|f| node_text(f, self.src).trim().to_string())
                    .unwrap_or_default();
                if !field.is_empty() {
                    if let Some(arg) = expr.child_by_field_name("argument") {
                        if let Some(base_var) = extract_lhs_root_ident(arg, self.src) {
                            if let Some(ty) = self.resolve_var_type(&base_var) {
                                keys.push(SlotKey::StructField(ty, field.clone()));
                            }
                            keys.push(SlotKey::VarField(base_var, field.clone()));
                        }
                    }
                    keys.push(SlotKey::FieldOnly(field));
                }
            }
            _ => {}
        }
        keys
    }

    fn infer_call_arg_type(&self, arg: Node) -> Option<String> {
        match arg.kind() {
            "string_literal" => Some("const char*".to_string()),
            "char_literal" => Some("char".to_string()),
            "true" | "false" => Some("bool".to_string()),
            "number_literal" => {
                let t = node_text(arg, self.src).trim();
                if t.contains('.') || t.contains('e') || t.contains('E') {
                    if t.ends_with('f') || t.ends_with('F') {
                        Some("float".to_string())
                    } else {
                        Some("double".to_string())
                    }
                } else {
                    Some("int".to_string())
                }
            }
            "identifier" => {
                let id = node_text(arg, self.src).trim();
                self.resolve_var_type(id)
            }
            _ => None,
        }
    }
}

fn unwrap_paren_call_target<'a>(mut node: Node<'a>) -> Node<'a> {
    loop {
        match node.kind() {
            "parenthesized_expression" => {
                let mut c = node.walk();
                let inner = node
                    .children(&mut c)
                    .find(|ch| !matches!(ch.kind(), "(" | ")"));
                if let Some(n) = inner {
                    node = n;
                    continue;
                }
                break;
            }
            "pointer_expression" => {
                if let Some(arg) = node.child_by_field_name("argument") {
                    node = arg;
                    continue;
                }
                break;
            }
            _ => break,
        }
    }
    node
}

fn find_balanced_angle_close(s: &str) -> Option<usize> {
    let mut depth = 1i32;
    for (i, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn infer_auto_init_type(val_node: Node, src: &[u8]) -> Option<String> {
    let raw = node_text(val_node, src).trim();
    if let Some(rest) = raw.strip_prefix("new ") {
        let ty = rest.split(['(', '{', '[', ' ']).next().unwrap_or("").trim();
        if !ty.is_empty() {
            return Some(clean_type_name(ty));
        }
    }
    for prefix in [
        "std::make_shared<",
        "make_shared<",
        "std::make_unique<",
        "make_unique<",
        "qobject_cast<",
        "static_cast<",
        "dynamic_cast<",
        "reinterpret_cast<",
        "const_cast<",
    ] {
        if let Some(idx) = raw.find(prefix) {
            let after = &raw[idx + prefix.len()..];
            if let Some(end) = find_balanced_angle_close(after) {
                let ty = after[..end]
                    .trim()
                    .trim_end_matches('*')
                    .trim_end_matches('&')
                    .trim();
                if !ty.is_empty() {
                    return Some(clean_type_name(ty));
                }
            }
        }
    }
    None
}

fn extract_lhs_root_ident(node: Node, src: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" | "field_identifier" => {
            let t = node_text(node, src).trim();
            if is_c_ident(t) { Some(t.to_string()) } else { None }
        }
        "subscript_expression" | "field_expression" => {
            if let Some(f) = node.child_by_field_name("field") {
                if node.kind() == "field_expression" {
                    // For `a->b.c`, prefer the root `a` if identifier, or `b`
                    if let Some(arg) = node.child_by_field_name("argument") {
                        if let Some(r) = extract_lhs_root_ident(arg, src) {
                            return Some(r);
                        }
                    }
                    return Some(node_text(f, src).trim().to_string());
                }
            }
            node.child_by_field_name("argument")
                .and_then(|a| extract_lhs_root_ident(a, src))
        }
        "pointer_expression" | "parenthesized_expression" => {
            let mut c = node.walk();
            for ch in node.children(&mut c) {
                if let Some(id) = extract_lhs_root_ident(ch, src) {
                    return Some(id);
                }
            }
            None
        }
        "qualified_identifier" | "scoped_identifier" => {
            let txt = node_text(node, src).trim();
            let last = txt.rsplit("::").next().unwrap_or(txt).trim();
            if is_c_ident(last) {
                Some(last.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn extract_fn_ident_from_expr(node: Node, src: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" => {
            let t = node_text(node, src).trim();
            if is_c_ident(t) && !is_c_keyword(t) && t != "NULL" && t != "nullptr" {
                Some(t.to_string())
            } else {
                None
            }
        }
        "qualified_identifier" | "scoped_identifier" => {
            let t = node_text(node, src).trim().trim_start_matches("::");
            let clean = t.split('<').next().unwrap_or(t).trim();
            let last = clean.rsplit("::").next().unwrap_or(clean).trim();
            if is_c_ident(last) && !is_c_keyword(last) {
                Some(clean.to_string())
            } else {
                None
            }
        }
        "template_function" => node
            .child_by_field_name("name")
            .and_then(|n| extract_fn_ident_from_expr(n, src)),
        "pointer_expression" | "parenthesized_expression" | "cast_expression" => {
            let val = node.child_by_field_name("value").or_else(|| {
                let mut c = node.walk();
                let found = node
                    .children(&mut c)
                    .find(|ch| !matches!(ch.kind(), "&" | "*" | "(" | ")" | "type_descriptor"));
                found
            });
            val.and_then(|v| extract_fn_ident_from_expr(v, src))
        }
        _ => None,
    }
}

fn extract_address_of_ident(node: Node, src: &[u8]) -> Option<String> {
    if node.kind() == "pointer_expression" {
        let txt = node_text(node, src).trim();
        if let Some(rest) = txt.strip_prefix('&') {
            let clean = rest.trim();
            if is_c_ident(clean) {
                return Some(clean.to_string());
            }
        }
    }
    None
}

/// Real recursive `sizeof` estimator driven by AST-parsed `struct` / `union` / `typedef` & `#define` constants.
/// Compute both `(size_bytes, align_bytes)` with accurate power-of-2 alignment,
/// `#pragma pack` / `packed`, bitfields, union arrays, C++ base classes / vptr, and constant macros.
fn resolve_bitfield_bits(f: &TypeFieldSummary, consts: &HashMap<String, i64>) -> Option<u8> {
    if let Some(b) = f.bitfield_bits {
        return Some(b);
    }
    if let Some(ref expr) = f.bitfield_bits_expr {
        if let Some(v) = eval_const_expr(expr, consts) {
            if (0..=64).contains(&v) {
                return Some(v as u8);
            }
        }
    }
    None
}

pub fn sizeof_and_align_c_type(
    type_name: &str,
    is_ptr: bool,
    arch_bits: u8,
    types: &HashMap<String, TypeDefSummary>,
    consts: &HashMap<String, i64>,
    visited: &mut HashSet<String>,
) -> (u32, u32) {
    let default_abi = if arch_bits <= 16 {
        crate::types::TargetAbi::Avr16
    } else if arch_bits <= 32 {
        crate::types::TargetAbi::Aapcs32
    } else {
        crate::types::TargetAbi::Lp64
    };
    sizeof_and_align_c_type_abi(type_name, is_ptr, arch_bits, default_abi, types, consts, visited)
}

pub fn sizeof_and_align_c_type_abi(
    type_name: &str,
    is_ptr: bool,
    arch_bits: u8,
    abi: crate::types::TargetAbi,
    types: &HashMap<String, TypeDefSummary>,
    consts: &HashMap<String, i64>,
    visited: &mut HashSet<String>,
) -> (u32, u32) {
    let ptr_sz: u32 = if arch_bits <= 16 || matches!(abi, crate::types::TargetAbi::Avr16) {
        2
    } else if arch_bits == 32 {
        4
    } else {
        8
    };
    let ptr_align: u32 = if matches!(abi, crate::types::TargetAbi::Avr16) {
        1
    } else {
        ptr_sz
    };
    if is_ptr {
        return (ptr_sz, ptr_align);
    }

    let cleaned = clean_type_name(type_name);
    if let Some((prim_sz, prim_align)) = primitive_size_and_align(&cleaned, ptr_sz, abi) {
        return (prim_sz, prim_align);
    }

    if !visited.insert(cleaned.clone()) {
        return (ptr_sz, ptr_align);
    }

    let res = if let Some(td) = lookup_typedef_flexible(types, &cleaned, type_name) {
        let apply_pack_and_align = |raw_align: u32, field_explicit: Option<u32>| -> u32 {
            let packed = match td.pack_align {
                Some(pa) => raw_align.min(pa).max(1),
                None if td.is_packed => 1,
                None => raw_align.max(1),
            };
            field_explicit.map(|ea| packed.max(ea)).unwrap_or(packed)
        };
        let mut computed = match &td.kind {
            TypeKind::Enum => {
                if let Some(ref under) = td.enum_underlying {
                    sizeof_and_align_c_type_abi(under, false, arch_bits, abi, types, consts, visited)
                } else if matches!(abi, crate::types::TargetAbi::Avr16) {
                    (2, 1)
                } else {
                    (4, 4)
                }
            }
            TypeKind::TypedefAlias(target) => {
                sizeof_and_align_c_type_abi(target, td.is_ptr_alias, arch_bits, abi, types, consts, visited)
            }
            TypeKind::Union => {
                let mut max_sz = 0u32;
                let mut max_align = 1u32;
                for f in &td.fields {
                    let (elem_sz, elem_align) = sizeof_and_align_c_type_abi(
                        &f.base_type,
                        f.is_ptr || f.is_fn_ptr,
                        arch_bits,
                        abi,
                        types,
                        consts,
                        visited,
                    );
                    let eff_align = apply_pack_and_align(elem_align, f.explicit_align);
                    max_align = max_align.max(eff_align);
                    let count: u32 = f
                        .array_dims
                        .iter()
                        .map(|d| eval_const_expr(d, consts).unwrap_or(1).max(1) as u32)
                        .product::<u32>()
                        .max(1);
                    max_sz = max_sz.max(elem_sz.saturating_mul(count));
                }
                if let Some(ea) = td.explicit_align {
                    max_align = max_align.max(ea);
                }
                let aligned = if max_sz == 0 {
                    1
                } else if max_sz % max_align != 0 {
                    max_sz + (max_align - (max_sz % max_align))
                } else {
                    max_sz
                };
                (aligned, max_align)
            }
            TypeKind::Struct | TypeKind::Class => {
                let mut total = 0u32;
                let mut max_align = 1u32;
                let has_virtual = td.methods.iter().any(|m| m.is_virtual || m.is_pure_virtual);
                let mut base_has_vptr = false;

                for base in &td.base_classes {
                    let base_short = base.rsplit("::").next().unwrap_or(base);
                    if let Some(btd) = types.get(base).or_else(|| types.get(base_short)) {
                        if btd.methods.iter().any(|m| m.is_virtual || m.is_pure_virtual) {
                            base_has_vptr = true;
                        }
                        if !btd.fields.is_empty() || base_has_vptr {
                            let (bsz, balign) = sizeof_and_align_c_type_abi(
                                base,
                                false,
                                arch_bits,
                                abi,
                                types,
                                consts,
                                visited,
                            );
                            let eff = apply_pack_and_align(balign, None);
                            max_align = max_align.max(eff);
                            if total % eff != 0 {
                                total += eff - (total % eff);
                            }
                            total = total.saturating_add(bsz);
                        }
                    }
                }
                if has_virtual && !base_has_vptr {
                    let eff = apply_pack_and_align(ptr_align, None);
                    max_align = max_align.max(eff);
                    if total % eff != 0 {
                        total += eff - (total % eff);
                    }
                    total = total.saturating_add(ptr_sz);
                }

                let mut bf_unit_bytes: u32 = 0;
                let mut bf_bits_used: u32 = 0;
                for f in &td.fields {
                    let (elem_sz, elem_align) = sizeof_and_align_c_type_abi(
                        &f.base_type,
                        f.is_ptr || f.is_fn_ptr,
                        arch_bits,
                        abi,
                        types,
                        consts,
                        visited,
                    );
                    let eff_align = apply_pack_and_align(elem_align, f.explicit_align);

                    if let Some(bits) = resolve_bitfield_bits(f, consts) {
                        let bits_u32 = bits as u32;
                        if bits_u32 == 0 {
                            // Zero-width bitfield forces alignment to next storage unit boundary
                            bf_unit_bytes = 0;
                            bf_bits_used = 0;
                            if total % eff_align != 0 {
                                total += eff_align - (total % eff_align);
                            }
                            continue;
                        }
                        max_align = max_align.max(eff_align);
                        let unit_cap = elem_sz.saturating_mul(8);
                        if bf_unit_bytes == elem_sz && bf_bits_used + bits_u32 <= unit_cap {
                            bf_bits_used += bits_u32;
                            continue;
                        }
                        if total % eff_align != 0 {
                            total += eff_align - (total % eff_align);
                        }
                        total = total.saturating_add(elem_sz);
                        bf_unit_bytes = elem_sz;
                        bf_bits_used = bits_u32;
                        continue;
                    }
                    bf_unit_bytes = 0;
                    bf_bits_used = 0;
                    max_align = max_align.max(eff_align);

                    if total % eff_align != 0 {
                        total += eff_align - (total % eff_align);
                    }
                    let count: u32 = f
                        .array_dims
                        .iter()
                        .map(|d| eval_const_expr(d, consts).unwrap_or(1).max(1) as u32)
                        .product::<u32>()
                        .max(1);
                    total = total.saturating_add(elem_sz.saturating_mul(count));
                }

                if let Some(ea) = td.explicit_align {
                    max_align = max_align.max(ea);
                }
                if total == 0 {
                    (1, max_align)
                } else {
                    let aligned = if total % max_align != 0 {
                        total + (max_align - (total % max_align))
                    } else {
                        total
                    };
                    (aligned, max_align)
                }
            }
        };
        if let Some(ea) = td.explicit_align {
            computed.1 = computed.1.max(ea);
            if computed.0 % computed.1 != 0 {
                computed.0 += computed.1 - (computed.0 % computed.1);
            }
        }
        computed
    } else {
        (ptr_sz, ptr_align)
    };

    visited.remove(&cleaned);
    res
}

pub fn sizeof_c_type(
    type_name: &str,
    is_ptr: bool,
    arch_bits: u8,
    types: &HashMap<String, TypeDefSummary>,
    visited: &mut HashSet<String>,
) -> u32 {
    let empty_consts = HashMap::new();
    sizeof_and_align_c_type(type_name, is_ptr, arch_bits, types, &empty_consts, visited).0
}

pub fn sizeof_c_type_with_consts(
    type_name: &str,
    is_ptr: bool,
    arch_bits: u8,
    abi: crate::types::TargetAbi,
    types: &HashMap<String, TypeDefSummary>,
    consts: &HashMap<String, i64>,
    visited: &mut HashSet<String>,
) -> u32 {
    sizeof_and_align_c_type_abi(type_name, is_ptr, arch_bits, abi, types, consts, visited).0
}

/// Compute detailed byte offset, alignment, and padding layout for a struct/class/union/typedef.
pub fn compute_struct_layout(
    type_name: &str,
    arch_bits: u8,
    types: &HashMap<String, TypeDefSummary>,
    consts: &HashMap<String, i64>,
) -> Option<crate::types::TypeLayoutDto> {
    let default_abi = if arch_bits <= 16 {
        crate::types::TargetAbi::Avr16
    } else if arch_bits <= 32 {
        crate::types::TargetAbi::Aapcs32
    } else {
        crate::types::TargetAbi::Lp64
    };
    compute_struct_layout_with_abi(type_name, arch_bits, default_abi, types, consts)
}

pub fn compute_struct_layout_with_abi(
    type_name: &str,
    arch_bits: u8,
    abi: crate::types::TargetAbi,
    types: &HashMap<String, TypeDefSummary>,
    consts: &HashMap<String, i64>,
) -> Option<crate::types::TypeLayoutDto> {
    let cleaned = clean_type_name(type_name);
    let mut td = lookup_typedef_flexible(types, &cleaned, type_name)?;
    let mut alias_hops = 0;
    while let TypeKind::TypedefAlias(ref target) = td.kind {
        if alias_hops >= 6 {
            break;
        }
        alias_hops += 1;
        if let Some(next_td) = lookup_typedef_flexible(types, target, target) {
            td = next_td;
        } else {
            break;
        }
    }

    let ptr_sz: u32 = if arch_bits <= 16 || matches!(abi, crate::types::TargetAbi::Avr16) {
        2
    } else if arch_bits == 32 {
        4
    } else {
        8
    };
    let ptr_align: u32 = if matches!(abi, crate::types::TargetAbi::Avr16) {
        1
    } else {
        ptr_sz
    };

    let apply_pack_and_align = |raw_align: u32, field_explicit: Option<u32>| -> u32 {
        let packed = match td.pack_align {
            Some(pa) => raw_align.min(pa).max(1),
            None if td.is_packed => 1,
            None => raw_align.max(1),
        };
        field_explicit.map(|ea| packed.max(ea)).unwrap_or(packed)
    };

    let kind_str = match td.kind {
        TypeKind::Struct => "struct",
        TypeKind::Union => "union",
        TypeKind::Class => "class",
        TypeKind::Enum => "enum",
        TypeKind::TypedefAlias(_) => "typedef",
    }
    .to_string();

    let mut fields_out = Vec::new();
    let mut offset = 0u32;
    let mut max_align = 1u32;

    if matches!(td.kind, TypeKind::Union) {
        let mut union_sz = 0u32;
        for f in &td.fields {
            let mut vis = HashSet::new();
            let (elem_sz, raw_align) = sizeof_and_align_c_type_abi(
                &f.base_type,
                f.is_ptr || f.is_fn_ptr,
                arch_bits,
                abi,
                types,
                consts,
                &mut vis,
            );
            let align = apply_pack_and_align(raw_align, f.explicit_align);
            max_align = max_align.max(align);
            let count: u32 = f
                .array_dims
                .iter()
                .map(|d| eval_const_expr(d, consts).unwrap_or(1).max(1) as u32)
                .product::<u32>()
                .max(1);
            let field_sz = elem_sz.saturating_mul(count);
            union_sz = union_sz.max(field_sz);
            let type_str = if f.is_ptr {
                format!("{}*", f.base_type)
            } else if !f.array_dims.is_empty() {
                format!("{}[{}]", f.base_type, f.array_dims.join("]["))
            } else {
                f.base_type.clone()
            };
            fields_out.push(crate::types::TypeFieldLayoutDto {
                name: f.name.clone(),
                type_str,
                base_type: f.base_type.clone(),
                offset_bytes: 0,
                size_bytes: field_sz,
                align_bytes: align,
                padding_before_bytes: 0,
                is_ptr: f.is_ptr,
                is_fn_ptr: f.is_fn_ptr,
                array_dims: f.array_dims.clone(),
                bitfield_bits: None,
                bit_offset: None,
            });
        }
        if let Some(ea) = td.explicit_align {
            max_align = max_align.max(ea);
        }
        let total = if union_sz == 0 {
            1
        } else if union_sz % max_align != 0 {
            union_sz + (max_align - (union_sz % max_align))
        } else {
            union_sz
        };
        let tail_pad = total.saturating_sub(union_sz);
        return Some(crate::types::TypeLayoutDto {
            name: td.name.clone(),
            kind: kind_str,
            total_bytes: total,
            align_bytes: max_align,
            tail_padding_bytes: tail_pad,
            arch_bits,
            abi_label: abi.label().to_string(),
            file: td.rel_file.clone(),
            abs_path: String::new(),
            line: td.line_start,
            is_packed: td.is_packed,
            optimized_total_bytes: None,
            base_classes: td.base_classes.clone(),
            derived_classes: Vec::new(),
            fields: fields_out,
            methods: td.methods.clone(),
            used_by: Vec::new(),
            used_by_total: 0,
        });
    }

    let has_virtual = td.methods.iter().any(|m| m.is_virtual || m.is_pure_virtual);
    let mut base_has_vptr = false;
    for base in &td.base_classes {
        let base_short = base.rsplit("::").next().unwrap_or(base);
        if let Some(btd) = types.get(base).or_else(|| types.get(base_short)) {
            if btd.methods.iter().any(|m| m.is_virtual || m.is_pure_virtual) {
                base_has_vptr = true;
            }
            if !btd.fields.is_empty() || base_has_vptr {
                let mut vis = HashSet::new();
                let (bsz, balign) =
                    sizeof_and_align_c_type_abi(base, false, arch_bits, abi, types, consts, &mut vis);
                let align = apply_pack_and_align(balign, None);
                max_align = max_align.max(align);
                let pad_before = if offset % align != 0 {
                    align - (offset % align)
                } else {
                    0
                };
                offset = offset.saturating_add(pad_before);
                fields_out.push(crate::types::TypeFieldLayoutDto {
                    name: format!("<base {}>", base),
                    type_str: base.clone(),
                    base_type: base.clone(),
                    offset_bytes: offset,
                    size_bytes: bsz,
                    align_bytes: align,
                    padding_before_bytes: pad_before,
                    is_ptr: false,
                    is_fn_ptr: false,
                    array_dims: Vec::new(),
                    bitfield_bits: None,
                    bit_offset: None,
                });
                offset = offset.saturating_add(bsz);
            }
        }
    }
    if has_virtual && !base_has_vptr {
        let align = apply_pack_and_align(ptr_align, None);
        max_align = max_align.max(align);
        let pad_before = if offset % align != 0 {
            align - (offset % align)
        } else {
            0
        };
        offset = offset.saturating_add(pad_before);
        fields_out.push(crate::types::TypeFieldLayoutDto {
            name: "<vptr>".to_string(),
            type_str: "void*".to_string(),
            base_type: "void".to_string(),
            offset_bytes: offset,
            size_bytes: ptr_sz,
            align_bytes: align,
            padding_before_bytes: pad_before,
            is_ptr: true,
            is_fn_ptr: false,
            array_dims: Vec::new(),
            bitfield_bits: None,
            bit_offset: None,
        });
        offset = offset.saturating_add(ptr_sz);
    }

    let mut bf_unit_bytes: u32 = 0;
    let mut bf_bits_used: u32 = 0;
    let mut bf_unit_offset: u32 = 0;
    let mut has_any_bitfield = false;
    for f in &td.fields {
        let mut vis = HashSet::new();
        let (elem_sz, raw_align) = sizeof_and_align_c_type_abi(
            &f.base_type,
            f.is_ptr || f.is_fn_ptr,
            arch_bits,
            abi,
            types,
            consts,
            &mut vis,
        );
        let align = apply_pack_and_align(raw_align, f.explicit_align);

        if let Some(bits) = resolve_bitfield_bits(f, consts) {
            has_any_bitfield = true;
            let bits_u32 = bits as u32;
            let type_str = format!("{}:{}", f.base_type, bits);
            if bits_u32 == 0 {
                bf_unit_bytes = 0;
                bf_bits_used = 0;
                let pad_before = if offset % align != 0 {
                    align - (offset % align)
                } else {
                    0
                };
                offset = offset.saturating_add(pad_before);
                continue;
            }
            max_align = max_align.max(align);
            let unit_cap = elem_sz.saturating_mul(8);
            if bf_unit_bytes == elem_sz && bf_bits_used + bits_u32 <= unit_cap {
                let bit_off = bf_bits_used as u8;
                fields_out.push(crate::types::TypeFieldLayoutDto {
                    name: f.name.clone(),
                    type_str,
                    base_type: f.base_type.clone(),
                    offset_bytes: bf_unit_offset,
                    size_bytes: 0,
                    align_bytes: align,
                    padding_before_bytes: 0,
                    is_ptr: false,
                    is_fn_ptr: false,
                    array_dims: Vec::new(),
                    bitfield_bits: Some(bits),
                    bit_offset: Some(bit_off),
                });
                bf_bits_used += bits_u32;
                continue;
            }
            let pad_before = if offset % align != 0 {
                align - (offset % align)
            } else {
                0
            };
            offset = offset.saturating_add(pad_before);
            bf_unit_offset = offset;
            bf_unit_bytes = elem_sz;
            bf_bits_used = bits_u32;
            fields_out.push(crate::types::TypeFieldLayoutDto {
                name: f.name.clone(),
                type_str,
                base_type: f.base_type.clone(),
                offset_bytes: offset,
                size_bytes: elem_sz,
                align_bytes: align,
                padding_before_bytes: pad_before,
                is_ptr: false,
                is_fn_ptr: false,
                array_dims: Vec::new(),
                bitfield_bits: Some(bits),
                bit_offset: Some(0),
            });
            offset = offset.saturating_add(elem_sz);
            continue;
        }
        bf_unit_bytes = 0;
        bf_bits_used = 0;
        max_align = max_align.max(align);

        let pad_before = if offset % align != 0 {
            align - (offset % align)
        } else {
            0
        };
        offset = offset.saturating_add(pad_before);
        let count: u32 = f
            .array_dims
            .iter()
            .map(|d| eval_const_expr(d, consts).unwrap_or(1).max(1) as u32)
            .product::<u32>()
            .max(1);
        let field_sz = elem_sz.saturating_mul(count);
        let type_str = if f.is_ptr {
            format!("{}*", f.base_type)
        } else if !f.array_dims.is_empty() {
            format!("{}[{}]", f.base_type, f.array_dims.join("]["))
        } else {
            f.base_type.clone()
        };
        fields_out.push(crate::types::TypeFieldLayoutDto {
            name: f.name.clone(),
            type_str,
            base_type: f.base_type.clone(),
            offset_bytes: offset,
            size_bytes: field_sz,
            align_bytes: align,
            padding_before_bytes: pad_before,
            is_ptr: f.is_ptr,
            is_fn_ptr: f.is_fn_ptr,
            array_dims: f.array_dims.clone(),
            bitfield_bits: None,
            bit_offset: None,
        });
        offset = offset.saturating_add(field_sz);
    }

    if let Some(ea) = td.explicit_align {
        max_align = max_align.max(ea);
    }
    let raw_end = offset;
    let total_bytes = if matches!(td.kind, TypeKind::Enum) {
        if let Some(ref under) = td.enum_underlying {
            let mut vis = HashSet::new();
            let (esz, eal) =
                sizeof_and_align_c_type_abi(under, false, arch_bits, abi, types, consts, &mut vis);
            max_align = max_align.max(eal);
            esz
        } else if matches!(abi, crate::types::TargetAbi::Avr16) {
            max_align = 1;
            2
        } else {
            max_align = max_align.max(4);
            4
        }
    } else if raw_end == 0 {
        1
    } else if raw_end % max_align != 0 {
        raw_end + (max_align - (raw_end % max_align))
    } else {
        raw_end
    };
    let tail_padding_bytes = total_bytes.saturating_sub(raw_end);

    // Estimate optimal struct size when non-base, non-bitfield fields are sorted by descending alignment
    let optimized_total_bytes = if matches!(td.kind, TypeKind::Struct | TypeKind::Class)
        && !td.is_packed
        && !has_any_bitfield
        && fields_out.len() >= 2
    {
        let mut fixed_off = 0u32;
        let mut reorderable: Vec<(u32, u32)> = Vec::new();
        for f in &fields_out {
            if f.name.starts_with("<base ") || f.name == "<vptr>" {
                if fixed_off % f.align_bytes != 0 {
                    fixed_off += f.align_bytes - (fixed_off % f.align_bytes);
                }
                fixed_off = fixed_off.saturating_add(f.size_bytes);
            } else {
                reorderable.push((f.align_bytes.max(1), f.size_bytes));
            }
        }
        reorderable.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let mut opt = fixed_off;
        for (al, sz) in reorderable {
            if opt % al != 0 {
                opt += al - (opt % al);
            }
            opt = opt.saturating_add(sz);
        }
        if opt > 0 && opt % max_align != 0 {
            opt += max_align - (opt % max_align);
        }
        if opt > 0 && opt < total_bytes {
            Some(opt)
        } else {
            None
        }
    } else {
        None
    };

    Some(crate::types::TypeLayoutDto {
        name: td.name.clone(),
        kind: kind_str,
        total_bytes,
        align_bytes: max_align,
        tail_padding_bytes,
        arch_bits,
        abi_label: abi.label().to_string(),
        file: td.rel_file.clone(),
        abs_path: String::new(),
        line: td.line_start,
        is_packed: td.is_packed,
        optimized_total_bytes,
        base_classes: td.base_classes.clone(),
        derived_classes: Vec::new(),
        fields: fields_out,
        methods: td.methods.clone(),
        used_by: Vec::new(),
        used_by_total: 0,
    })
}

fn lookup_typedef_flexible<'a>(
    types: &'a HashMap<String, TypeDefSummary>,
    cleaned: &str,
    raw: &str,
) -> Option<&'a TypeDefSummary> {
    let c_trim = cleaned.trim().trim_start_matches("::");
    let r_trim = raw.trim().trim_start_matches("::");
    let no_tpl = c_trim.split('<').next().unwrap_or(c_trim).trim();
    types
        .get(cleaned)
        .or_else(|| types.get(c_trim))
        .or_else(|| types.get(raw))
        .or_else(|| types.get(r_trim))
        .or_else(|| types.get(no_tpl))
        .or_else(|| {
            no_tpl
                .rsplit_once("::")
                .and_then(|(_, bare)| types.get(bare.trim()))
        })
}

fn primitive_size_and_align(
    t: &str,
    ptr_sz: u32,
    abi: crate::types::TargetAbi,
) -> Option<(u32, u32)> {
    use crate::types::TargetAbi;
    let is_avr16 = matches!(abi, TargetAbi::Avr16);
    let sz = match t {
        "uint8_t" | "int8_t" | "char" | "unsigned char" | "signed char" | "bool" | "_Bool"
        | "u8" | "s8" | "BYTE" => 1,
        "uint16_t" | "int16_t" | "short" | "unsigned short" | "u16" | "s16" | "__le16"
        | "__be16" | "char16_t" | "WORD" => 2,
        "wchar_t" => match abi {
            TargetAbi::Llp64 | TargetAbi::Avr16 => 2,
            _ => 4,
        },
        "int" | "unsigned int" | "unsigned" => if is_avr16 { 2 } else { 4 },
        "uint32_t" | "int32_t" | "float" | "u32" | "s32" | "__le32" | "__be32" | "char32_t"
        | "DWORD" => 4,
        "uint64_t" | "int64_t" | "long long" | "unsigned long long" | "double" | "u64" | "s64"
        | "__le64" | "__be64" | "QWORD" => 8,
        "long double" => match abi {
            TargetAbi::Lp64 => 16,
            _ => 8,
        },
        "long" | "unsigned long" => match abi {
            TargetAbi::Lp64 => 8,
            _ => 4,
        },
        "size_t" | "ssize_t" | "uintptr_t" | "intptr_t" | "ptrdiff_t" => ptr_sz,
        _ => return None,
    };
    let align = match abi {
        TargetAbi::Avr16 => 1,
        TargetAbi::Aapcs32 => sz.min(8).max(1), // AAPCS32 requires 8-byte alignment for 64-bit types
        TargetAbi::Ilp32 => sz.min(4).max(1),
        TargetAbi::Lp64 | TargetAbi::Llp64 => sz.min(8).max(1),
    };
    Some((sz, align))
}

fn compact_expr(s: &str) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > 140 {
        let prefix: String = joined.chars().take(137).collect();
        format!("{}...", prefix)
    } else {
        joined
    }
}

fn is_c_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_c_keyword(w: &str) -> bool {
    matches!(
        w,
        "if" | "else"
            | "for"
            | "while"
            | "switch"
            | "case"
            | "default"
            | "return"
            | "sizeof"
            | "typeof"
            | "alignof"
            | "defined"
            | "do"
            | "goto"
            | "break"
            | "continue"
            | "struct"
            | "union"
            | "enum"
            | "class"
            | "namespace"
            | "typedef"
            | "static"
            | "inline"
            | "const"
            | "volatile"
            | "extern"
            | "void"
            | "int"
            | "char"
            | "short"
            | "long"
            | "float"
            | "double"
            | "bool"
            | "new"
            | "delete"
            | "this"
            | "true"
            | "false"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_real_struct_sizeof_and_gbk_parsing() {
        let code = r#"
#define PKT_LEN (256 * 2)
typedef struct {
    uint32_t header;
    uint8_t payload[128];
} pkt_t;

void helper_fn(void) {}

int process_pkt(void) {
    pkt_t pkt;
    uint8_t extra[PKT_LEN];
    helper_fn();
    return sizeof(pkt) + extra[0];
}
"#;
        let summary = parse_file_summary(
            "src/test.c",
            Path::new("/tmp/test.c"),
            code,
            0,
            code.len() as u64,
            [0u8; 32],
            &HashMap::new(),
            false,
            &HashMap::new(),
            &HashMap::new(),
        );
        let mut type_map = HashMap::new();
        for td in &summary.type_defs {
            type_map.insert(td.name.clone(), td.clone());
        }
        let mut visited = HashSet::new();
        // pkt_t = 4 (uint32_t) + 128 (uint8_t[128]) = 132 bytes
        let sz = sizeof_c_type("pkt_t", false, 32, &type_map, &mut visited);
        assert_eq!(sz, 132);
        assert_eq!(summary.const_macros.get("PKT_LEN"), Some(&512));
        assert_eq!(summary.functions.len(), 2);
        assert_eq!(summary.functions[1].local_decls.len(), 2);
    }

    #[test]
    fn test_cpp_class_virtual_and_override_parsing() {
        let code = r#"
class BaseTransport {
public:
    virtual void send(int len) {
        flush();
    }
    void flush() {}
};

class UartTransport : public BaseTransport {
public:
    void send(int len) override {
        write_reg(len);
    }
    void write_reg(int v) {}
};
"#;
        let summary = parse_file_summary(
            "src/transport.cpp",
            Path::new("/tmp/transport.cpp"),
            code,
            0,
            code.len() as u64,
            [0u8; 32],
            &HashMap::new(),
            false,
            &HashMap::new(),
            &HashMap::new(),
        );
        assert!(summary.is_cpp);
        let base_send = summary
            .functions
            .iter()
            .find(|f| f.qualified_name == "BaseTransport::send")
            .expect("BaseTransport::send parsed");
        assert!(base_send.is_virtual);
        let uart_send = summary
            .functions
            .iter()
            .find(|f| f.qualified_name == "UartTransport::send")
            .expect("UartTransport::send parsed");
        assert!(uart_send.is_override);
    }

    #[test]
    fn test_param_sig_no_corruption_and_default_args() {
        let code = r#"
struct State {};
class Bar { public: void ping() {} };
void process(int i, char c, const State &s, Bar *b = nullptr) {
    b->ping();
}
"#;
        let summary = parse_file_summary(
            "src/params.cpp",
            Path::new("/tmp/params.cpp"),
            code,
            0,
            code.len() as u64,
            [0u8; 32],
            &HashMap::new(),
            false,
            &HashMap::new(),
            &HashMap::new(),
        );
        let proc_fn = summary
            .functions
            .iter()
            .find(|f| f.name == "process")
            .expect("process parsed");
        assert_eq!(proc_fn.param_type_sig, vec!["int", "char", "const State&", "Bar*"]);
        assert_eq!(proc_fn.min_arity, 3);
        assert_eq!(proc_fn.params.len(), 4, "Optional parameter must be kept in FuncSummary::params");
        assert_eq!(proc_fn.params[3].name, "b");
        assert_eq!(proc_fn.params[3].type_name.as_deref(), Some("Bar"));
        let ping_call = proc_fn
            .direct_calls
            .iter()
            .find(|c| c.callee == "ping")
            .expect("b->ping() recorded");
        assert_eq!(ping_call.qualifier.as_deref(), Some("Bar"));
    }

    #[test]
    fn test_struct_layout_exact_alignment_packed_union_bitfield() {
        let code = r#"
#define BUF_SZ 64
typedef struct {
    uint8_t a;
    uint8_t b;
} TinyPair;

typedef struct {
    uint8_t raw[3];
} ThreeBytes;

typedef struct {
    uint8_t tag;
    ThreeBytes payload;
} Wrapper;

typedef union {
    uint8_t buf[BUF_SZ];
    uint32_t word;
} PacketUnion;

#pragma pack(push, 1)
typedef struct {
    uint8_t hdr;
    uint32_t val;
} PackedFrame;
#pragma pack(pop)

typedef struct {
    uint32_t flag_a : 1;
    uint32_t flag_b : 7;
    uint32_t rest   : 24;
} BitFlags;
"#;
        let summary = parse_file_summary(
            "inc/layouts.h",
            Path::new("/tmp/layouts.h"),
            code,
            0,
            code.len() as u64,
            [0u8; 32],
            &HashMap::new(),
            false,
            &HashMap::new(),
            &HashMap::new(),
        );
        let types: HashMap<String, TypeDefSummary> = summary
            .type_defs
            .iter()
            .map(|t| (t.name.clone(), t.clone()))
            .collect();
        let consts = &summary.const_macros;

        let tiny = compute_struct_layout("TinyPair", 64, &types, consts).unwrap();
        assert_eq!(tiny.total_bytes, 2);
        assert_eq!(tiny.align_bytes, 1);

        let wrap = compute_struct_layout("Wrapper", 64, &types, consts).unwrap();
        assert_eq!(wrap.total_bytes, 4, "ThreeBytes has align=1, so Wrapper must be 4B with align=1");
        assert_eq!(wrap.align_bytes, 1);

        let uni = compute_struct_layout("PacketUnion", 64, &types, consts).unwrap();
        assert_eq!(uni.total_bytes, 64);
        assert_eq!(uni.align_bytes, 4);

        let packed = compute_struct_layout("PackedFrame", 64, &types, consts).unwrap();
        assert_eq!(packed.total_bytes, 5);
        assert_eq!(packed.align_bytes, 1);
        assert!(packed.is_packed);

        let bf = compute_struct_layout("BitFlags", 64, &types, consts).unwrap();
        assert_eq!(bf.total_bytes, 4, "32 bits packed into a single uint32_t storage unit");
    }
}
