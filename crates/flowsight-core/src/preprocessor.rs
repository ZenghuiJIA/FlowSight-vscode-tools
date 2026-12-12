use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy)]
enum BranchState {
    Active,
    Inactive,
    UnknownKeep,
}

#[derive(Debug, Clone)]
struct PpFrame {
    parent_active: bool,
    current: BranchState,
    taken_any: bool,
    strip_directives: bool,
    /// Line indices & original lines of directives stripped for this frame,
    /// so if a later `#elif UNKNOWN` requires balanced directives we can restore them.
    stripped_directive_lines: Vec<(usize, String)>,
    in_uncertain_alt: bool,
    seen_unknown: bool,
    uncertain_mutated: HashMap<String, Option<Option<String>>>,
}

const MAX_PP_EVAL_DEPTH: u8 = 32;

#[derive(Debug, Clone)]
pub struct PruneResult {
    pub pruned_source: String,
    pub pruned_lines: usize,
}

/// Evaluate a C/C++ preprocessor condition expression against known defines.
/// Supports `#if 0/1`, `defined(X)`, `IS_ENABLED(CONFIG_X)`, `IS_BUILTIN(...)`, `IS_MODULE(...)`,
/// integer comparisons (`==`, `!=`, `<`, `<=`, `>`, `>=`), boolean ops (`&&`, `||`, `!`).
/// Returns `None` if unknown (conservatively kept).
pub fn eval_pp_expr(
    expr: &str,
    defines: &HashMap<String, Option<String>>,
    strict_macros: bool,
) -> Option<bool> {
    eval_pp_expr_inner(expr, defines, strict_macros, 0)
}

fn is_strict_project_macro(ident: &str, strict_project_macros: bool) -> bool {
    if !strict_project_macros {
        return false;
    }
    let up = ident.to_ascii_uppercase();
    up.starts_with("CONFIG_")
        || up.starts_with("STM32")
        || up.starts_with("GD32")
        || up.starts_with("APM32")
        || up.starts_with("MH19")
        || up.starts_with("MH20")
        || up.starts_with("MH21")
        || up.starts_with("MH24")
        || up.starts_with("CH32")
        || up.starts_with("HC32")
        || up.starts_with("N32")
        || up.starts_with("NRF5")
        || up.starts_with("ESP32")
        || up.starts_with("USE_")
        || up.starts_with("ENABLE_")
        || up.starts_with("BOARD_")
        || up.starts_with("MCU_")
        || up.starts_with("CHIP_")
        || up.starts_with("SOC_")
}

fn eval_pp_expr_inner(
    expr: &str,
    defines: &HashMap<String, Option<String>>,
    strict_macros: bool,
    depth: u8,
) -> Option<bool> {
    if depth >= MAX_PP_EVAL_DEPTH {
        return None;
    }
    let cleaned = strip_inline_comment(expr);
    let s = cleaned.trim();
    if s.is_empty() {
        return None;
    }
    let s = strip_outer_parens(s);

    // Ternary `cond ? a : b` (handles nested ternaries properly)
    if let Some((cond, t_branch, f_branch)) = split_top_level_ternary(s) {
        let c = eval_pp_expr_inner(cond, defines, strict_macros, depth + 1)?;
        return eval_pp_expr_inner(
            if c { t_branch } else { f_branch },
            defines,
            strict_macros,
            depth + 1,
        );
    }

    if let Some((lhs, rhs)) = split_top_level(s, "||") {
        let l = eval_pp_expr_inner(lhs, defines, strict_macros, depth + 1);
        let r = eval_pp_expr_inner(rhs, defines, strict_macros, depth + 1);
        return match (l, r) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        };
    }

    if let Some((lhs, rhs)) = split_top_level(s, "&&") {
        let l = eval_pp_expr_inner(lhs, defines, strict_macros, depth + 1);
        let r = eval_pp_expr_inner(rhs, defines, strict_macros, depth + 1);
        return match (l, r) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        };
    }

    // Evaluate comparisons BEFORE prefix `defined(...)` / `IS_ENABLED(...)` so
    // `defined(A) == 0` or `IS_ENABLED(X) == 1` or `(VER >> 8) >= 2` work cleanly.
    // Explicitly ignore `<<` / `>>` when matching `<` / `>`.
    for (op, cmp_fn) in [
        ("==", (|a: i64, b: i64| a == b) as fn(i64, i64) -> bool),
        ("!=", |a, b| a != b),
        ("<=", |a, b| a <= b),
        (">=", |a, b| a >= b),
        ("<", |a, b| a < b),
        (">", |a, b| a > b),
    ] {
        if let Some((lhs, rhs)) = split_top_level_cmp(s, op) {
            let mut vis_l = HashSet::new();
            let l = eval_pp_int_inner(lhs, defines, strict_macros, &mut vis_l, depth + 1)?;
            let mut vis_r = HashSet::new();
            let r = eval_pp_int_inner(rhs, defines, strict_macros, &mut vis_r, depth + 1)?;
            return Some(cmp_fn(l, r));
        }
    }

    if let Some(rest) = s.strip_prefix('!') {
        if !rest.starts_with('=') {
            return eval_pp_expr_inner(rest.trim(), defines, strict_macros, depth + 1).map(|v| !v);
        }
    }

    if let Some(v) = eval_kernel_is_enabled(s, defines, strict_macros) {
        return Some(v);
    }

    if let Some(v) = eval_defined_expr(s, defines, strict_macros) {
        return Some(v);
    }

    let mut visited = HashSet::new();
    if let Some(num) = eval_pp_int_inner(s, defines, strict_macros, &mut visited, depth + 1) {
        return Some(num != 0);
    }

    None
}

fn eval_kernel_is_enabled(
    s: &str,
    defines: &HashMap<String, Option<String>>,
    strict_macros: bool,
) -> Option<bool> {
    for k_macro in ["IS_ENABLED", "IS_BUILTIN", "IS_MODULE", "IS_REACHABLE"] {
        if let Some(rest) = s.strip_prefix(k_macro) {
            let after = rest.trim();
            if after.starts_with('(') && after.ends_with(')') {
                let inner = after[1..after.len() - 1].trim();
                if is_ident(inner) {
                    if let Some(v_opt) = defines.get(inner) {
                        let enabled = match v_opt {
                            Some(v) => v != "0" && v != "n",
                            None => true,
                        };
                        if k_macro == "IS_MODULE" {
                            let mod_key = format!("{}_MODULE", inner);
                            return Some(
                                defines.contains_key(&mod_key) || v_opt.as_deref() == Some("m"),
                            );
                        }
                        return Some(enabled);
                    }
                    let mod_key = format!("{}_MODULE", inner);
                    if defines.contains_key(&mod_key) {
                        return Some(k_macro != "IS_BUILTIN");
                    }
                    return if strict_macros { Some(false) } else { None };
                }
            }
        }
    }
    None
}

fn eval_defined_expr(
    s: &str,
    defines: &HashMap<String, Option<String>>,
    strict_macros: bool,
) -> Option<bool> {
    if let Some(rest) = s.strip_prefix("defined") {
        let after = rest.trim();
        if after.starts_with('(') || rest.starts_with(char::is_whitespace) {
            let ident = after.trim_start_matches('(').trim_end_matches(')').trim();
            if is_ident(ident) {
                if defines.contains_key(ident) {
                    return Some(true);
                }
                return if is_strict_project_macro(ident, strict_macros) {
                    Some(false)
                } else {
                    None
                };
            }
        }
    }
    None
}

fn parse_c_int_literal(tok: &str) -> Option<i64> {
    let t = tok.trim();
    if t.is_empty() {
        return None;
    }
    // Character literal like `'A'` or `'\n'`
    if t.starts_with('\'') && t.ends_with('\'') && t.len() >= 3 {
        let inner = &t[1..t.len() - 1];
        if inner.len() == 1 {
            return Some(inner.as_bytes()[0] as i64);
        }
        if inner.starts_with('\\') && inner.len() == 2 {
            return match inner.as_bytes()[1] {
                b'n' => Some(b'\n' as i64),
                b'r' => Some(b'\r' as i64),
                b't' => Some(b'\t' as i64),
                b'0' => Some(0),
                b'\\' => Some(b'\\' as i64),
                b'\'' => Some(b'\'' as i64),
                _ => None,
            };
        }
    }
    let clean = t.trim_end_matches(|c| matches!(c, 'u' | 'U' | 'l' | 'L'));
    if clean.is_empty() {
        return None;
    }
    if let Some(hex) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        return i64::from_str_radix(&hex.replace('\'', ""), 16).ok();
    }
    if let Some(bin) = clean.strip_prefix("0b").or_else(|| clean.strip_prefix("0B")) {
        return i64::from_str_radix(&bin.replace('\'', ""), 2).ok();
    }
    if clean.len() > 1 && clean.starts_with('0') && clean.bytes().all(|b| (b'0'..=b'7').contains(&b))
    {
        return i64::from_str_radix(&clean[1..], 8).ok();
    }
    clean.replace('\'', "").parse::<i64>().ok()
}

pub fn eval_pp_int(tok: &str, defines: &HashMap<String, Option<String>>) -> Option<i64> {
    let mut visited = HashSet::new();
    eval_pp_int_inner(tok, defines, false, &mut visited, 0)
}

fn eval_pp_int_inner(
    tok: &str,
    defines: &HashMap<String, Option<String>>,
    strict_macros: bool,
    visited: &mut HashSet<String>,
    depth: u8,
) -> Option<i64> {
    if depth >= MAX_PP_EVAL_DEPTH {
        return None;
    }
    let cleaned_tok = strip_inline_comment(tok);
    let t = strip_outer_parens(cleaned_tok.trim());
    if t.is_empty() {
        return None;
    }
    if let Some(v) = eval_defined_expr(t, defines, strict_macros) {
        return Some(if v { 1 } else { 0 });
    }
    if let Some(v) = eval_kernel_is_enabled(t, defines, strict_macros) {
        return Some(if v { 1 } else { 0 });
    }
    // Ternary, logical, and comparison operators inside integer subexpressions
    if let Some((cond, t_branch, f_branch)) = split_top_level_ternary(t) {
        let c = eval_pp_expr_inner(cond, defines, strict_macros, depth + 1)?;
        return eval_pp_int_inner(
            if c { t_branch } else { f_branch },
            defines,
            strict_macros,
            visited,
            depth + 1,
        );
    }
    if let Some((lhs, rhs)) = split_top_level(t, "||") {
        let l = eval_pp_expr_inner(lhs, defines, strict_macros, depth + 1);
        let r = eval_pp_expr_inner(rhs, defines, strict_macros, depth + 1);
        return match (l, r) {
            (Some(true), _) | (_, Some(true)) => Some(1),
            (Some(false), Some(false)) => Some(0),
            _ => None,
        };
    }
    if let Some((lhs, rhs)) = split_top_level(t, "&&") {
        let l = eval_pp_expr_inner(lhs, defines, strict_macros, depth + 1);
        let r = eval_pp_expr_inner(rhs, defines, strict_macros, depth + 1);
        return match (l, r) {
            (Some(false), _) | (_, Some(false)) => Some(0),
            (Some(true), Some(true)) => Some(1),
            _ => None,
        };
    }
    for (op, cmp_fn) in [
        ("==", (|a: i64, b: i64| a == b) as fn(i64, i64) -> bool),
        ("!=", |a, b| a != b),
        ("<=", |a, b| a <= b),
        (">=", |a, b| a >= b),
        ("<", |a, b| a < b),
        (">", |a, b| a > b),
    ] {
        if let Some((lhs, rhs)) = split_top_level_cmp(t, op) {
            let l = eval_pp_int_inner(lhs, defines, strict_macros, visited, depth + 1)?;
            let r = eval_pp_int_inner(rhs, defines, strict_macros, visited, depth + 1)?;
            return Some(if cmp_fn(l, r) { 1 } else { 0 });
        }
    }
    // Bitwise / shift / arithmetic operators (lowest to highest precedence)
    if let Some((lhs, rhs)) = split_top_level_single(t, b'|') {
        let l = eval_pp_int_inner(lhs, defines, strict_macros, visited, depth + 1)?;
        let r = eval_pp_int_inner(rhs, defines, strict_macros, visited, depth + 1)?;
        return Some(l | r);
    }
    if let Some((lhs, rhs)) = split_top_level_single(t, b'^') {
        let l = eval_pp_int_inner(lhs, defines, strict_macros, visited, depth + 1)?;
        let r = eval_pp_int_inner(rhs, defines, strict_macros, visited, depth + 1)?;
        return Some(l ^ r);
    }
    if let Some((lhs, rhs)) = split_top_level_single(t, b'&') {
        let l = eval_pp_int_inner(lhs, defines, strict_macros, visited, depth + 1)?;
        let r = eval_pp_int_inner(rhs, defines, strict_macros, visited, depth + 1)?;
        return Some(l & r);
    }
    if let Some((lhs, op, rhs)) = split_top_level_shift_any(t) {
        let l = eval_pp_int_inner(lhs, defines, strict_macros, visited, depth + 1)?;
        let r = eval_pp_int_inner(rhs, defines, strict_macros, visited, depth + 1)?;
        return if op == "<<" {
            u32::try_from(r).ok().and_then(|sh| l.checked_shl(sh))
        } else {
            u32::try_from(r).ok().and_then(|sh| l.checked_shr(sh))
        };
    }
    if let Some((lhs, op, rhs)) = split_top_level_add_sub_any(t) {
        let l = eval_pp_int_inner(lhs, defines, strict_macros, visited, depth + 1)?;
        let r = eval_pp_int_inner(rhs, defines, strict_macros, visited, depth + 1)?;
        return if op == b'+' {
            l.checked_add(r)
        } else {
            l.checked_sub(r)
        };
    }
    if let Some((lhs, op, rhs)) = split_top_level_mul_div_any(t) {
        let l = eval_pp_int_inner(lhs, defines, strict_macros, visited, depth + 1)?;
        let r = eval_pp_int_inner(rhs, defines, strict_macros, visited, depth + 1)?;
        return match op {
            b'*' => l.checked_mul(r),
            b'/' => if r != 0 { l.checked_div(r) } else { None },
            b'%' => if r != 0 { l.checked_rem(r) } else { None },
            _ => None,
        };
    }
    if let Some(rest) = t.strip_prefix('!') {
        if !rest.starts_with('=') {
            return eval_pp_int_inner(rest, defines, strict_macros, visited, depth + 1)
                .map(|v| if v == 0 { 1 } else { 0 });
        }
    }
    if let Some(rest) = t.strip_prefix('~') {
        return eval_pp_int_inner(rest, defines, strict_macros, visited, depth + 1).map(|v| !v);
    }
    if let Some(rest) = t.strip_prefix('-') {
        return eval_pp_int_inner(rest, defines, strict_macros, visited, depth + 1)
            .and_then(|v| v.checked_neg());
    }
    if let Some(rest) = t.strip_prefix('+') {
        return eval_pp_int_inner(rest, defines, strict_macros, visited, depth + 1);
    }
    if let Some(n) = parse_c_int_literal(t) {
        return Some(n);
    }
    // Function-like macro invocation: `MACRO(a, b, ...)` (e.g. KERNEL_VERSION(5, 15, 0))
    if let Some(open_p) = t.find('(') {
        if t.ends_with(')') {
            let mname = t[..open_p].trim();
            if is_ident(mname) {
                let args = split_macro_args(&t[open_p + 1..t.len() - 1]);
                if let Some(Some(raw_def)) = defines.get(mname) {
                    if let Some(fn_spec) = raw_def.strip_prefix("\x00FN(") {
                        if let Some((params_str, body)) = fn_spec.split_once(")=") {
                            let params: Vec<&str> = params_str
                                .split(',')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .collect();
                            if params.len() == args.len() && visited.insert(mname.to_string()) {
                                let expanded = substitute_macro_params(body, &params, &args);
                                let res = eval_pp_int_inner(
                                    &expanded,
                                    defines,
                                    strict_macros,
                                    visited,
                                    depth + 1,
                                );
                                visited.remove(mname);
                                return res;
                            }
                        }
                    }
                }
                if (mname == "KERNEL_VERSION" || mname == "QT_VERSION_CHECK") && args.len() == 3 {
                    let a = eval_pp_int_inner(&args[0], defines, strict_macros, visited, depth + 1)?;
                    let b = eval_pp_int_inner(&args[1], defines, strict_macros, visited, depth + 1)?;
                    let c = eval_pp_int_inner(&args[2], defines, strict_macros, visited, depth + 1)?;
                    return Some((a << 16) | ((b & 0xff) << 8) | (c & 0xff));
                }
            }
        }
    }
    if is_ident(t) {
        if let Some(val_opt) = defines.get(t) {
            if !visited.insert(t.to_string()) {
                return None;
            }
            let res = match val_opt {
                Some(v) if v.starts_with("\x00FN(") => None,
                Some(v) => eval_pp_int_inner(v, defines, strict_macros, visited, depth + 1),
                None => Some(1),
            };
            visited.remove(t);
            return res;
        }
        if is_strict_project_macro(t, strict_macros) {
            return Some(0);
        }
    }
    None
}

/// Evaluate integer constant arithmetic expressions for `#define` and array dimensions,
/// e.g. `(512 * 2)`, `1U << 10`, `0x100 + 16`, `10 + -5`, `0b1010 | 0x05`.
pub fn eval_const_expr(expr: &str, consts: &HashMap<String, i64>) -> Option<i64> {
    eval_const_expr_inner(expr, consts, 0)
}

fn eval_const_expr_inner(expr: &str, consts: &HashMap<String, i64>, depth: u8) -> Option<i64> {
    if depth >= MAX_PP_EVAL_DEPTH {
        return None;
    }
    let cleaned = strip_inline_comment(expr);
    let s = cleaned.trim();
    if s.is_empty() {
        return None;
    }
    let s = strip_outer_parens(s);

    if let Some((lhs, rhs)) = split_top_level_single(s, b'|') {
        return Some(
            eval_const_expr_inner(lhs, consts, depth + 1)?
                | eval_const_expr_inner(rhs, consts, depth + 1)?,
        );
    }
    if let Some((lhs, rhs)) = split_top_level_single(s, b'^') {
        return Some(
            eval_const_expr_inner(lhs, consts, depth + 1)?
                ^ eval_const_expr_inner(rhs, consts, depth + 1)?,
        );
    }
    if let Some((lhs, rhs)) = split_top_level_single(s, b'&') {
        return Some(
            eval_const_expr_inner(lhs, consts, depth + 1)?
                & eval_const_expr_inner(rhs, consts, depth + 1)?,
        );
    }
    if let Some((lhs, op, rhs)) = split_top_level_shift_any(s) {
        let l = eval_const_expr_inner(lhs, consts, depth + 1)?;
        let r = eval_const_expr_inner(rhs, consts, depth + 1)?;
        return if op == "<<" {
            u32::try_from(r).ok().and_then(|sh| l.checked_shl(sh))
        } else {
            u32::try_from(r).ok().and_then(|sh| l.checked_shr(sh))
        };
    }
    if let Some((lhs, op, rhs)) = split_top_level_add_sub_any(s) {
        let l = eval_const_expr_inner(lhs, consts, depth + 1)?;
        let r = eval_const_expr_inner(rhs, consts, depth + 1)?;
        return if op == b'+' {
            l.checked_add(r)
        } else {
            l.checked_sub(r)
        };
    }
    if let Some((lhs, op, rhs)) = split_top_level_mul_div_any(s) {
        let l = eval_const_expr_inner(lhs, consts, depth + 1)?;
        let r = eval_const_expr_inner(rhs, consts, depth + 1)?;
        return match op {
            b'*' => l.checked_mul(r),
            b'/' => if r != 0 { l.checked_div(r) } else { None },
            b'%' => if r != 0 { l.checked_rem(r) } else { None },
            _ => None,
        };
    }
    if let Some(rest) = s.strip_prefix('~') {
        return eval_const_expr_inner(rest, consts, depth + 1).map(|v| !v);
    }
    if let Some(rest) = s.strip_prefix('-') {
        return eval_const_expr_inner(rest, consts, depth + 1).and_then(|v| v.checked_neg());
    }
    if let Some(rest) = s.strip_prefix('+') {
        return eval_const_expr_inner(rest, consts, depth + 1);
    }

    if let Some(n) = parse_c_int_literal(s) {
        return Some(n);
    }
    if is_ident(s) {
        return consts.get(s).copied();
    }
    None
}

/// Prune inactive `#if/#ifdef/#ifndef/#elif/#else/#endif` branches while strictly preserving
/// 1-based line numbers by replacing inactive lines with empty lines (`""`).
pub fn prune_inactive_branches(
    source: &str,
    known_defines: &HashMap<String, Option<String>>,
    strict_project_macros: bool,
) -> PruneResult {
    // Split preserving exact line count (split('\n') avoids trailing newline ambiguity)
    let raw_lines: Vec<&str> = source.split('\n').collect();
    let mut out_lines: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut stack: Vec<PpFrame> = Vec::new();
    let mut pruned_lines = 0usize;
    let mut paren_depth: i32 = 0;
    let mut in_block_comment = false;
    let mut in_raw_string: Option<String> = None;

    let mut live_defines = known_defines.clone();
    let mut undefs: HashSet<String> = HashSet::new();

    let is_strict_macro = |ident: &str| -> bool {
        is_strict_project_macro(ident, strict_project_macros)
    };

    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let raw_line = raw_lines[idx];
        let trimmed = raw_line.trim();
        let parent_active = stack
            .last()
            .map(|f| f.parent_active && !matches!(f.current, BranchState::Inactive))
            .unwrap_or(true);

        // Ignore pseudo-directives inside multi-line `/* ... */` block comments or C++11 raw strings!
        if in_block_comment || in_raw_string.is_some() {
            if parent_active {
                update_paren_depth_safe(raw_line, &mut paren_depth, &mut in_block_comment, &mut in_raw_string);
                out_lines.push(raw_line.to_string());
            } else {
                // Still advance block-comment / raw-string close marker even inside inactive branch
                let mut dummy_depth = paren_depth;
                update_paren_depth_safe(raw_line, &mut dummy_depth, &mut in_block_comment, &mut in_raw_string);
                pruned_lines += 1;
                out_lines.push(String::new());
            }
            idx += 1;
            continue;
        }

        // Handle multi-line preprocessor directives joined by trailing `\` while keeping 1:1 line count
        let (logical_owned, span_end) = if trimmed.starts_with('#') && ends_with_line_cont(raw_line) {
            let mut joined = strip_line_cont(raw_line).to_string();
            let mut end = idx + 1;
            while end < raw_lines.len() {
                let next_l = raw_lines[end];
                joined.push(' ');
                joined.push_str(strip_line_cont(next_l).trim());
                end += 1;
                if !ends_with_line_cont(next_l) {
                    break;
                }
            }
            (Some(joined), end)
        } else {
            (None, idx + 1)
        };
        let logical_trimmed = logical_owned
            .as_deref()
            .map(str::trim)
            .unwrap_or(trimmed);

        let sync_directive_block_comment =
            |start: usize, end: usize, in_bc: &mut bool, in_rs: &mut Option<String>| {
                let mut dummy = 0i32;
                for l in &raw_lines[start..end] {
                    update_paren_depth_safe(l, &mut dummy, in_bc, in_rs);
                }
            };

        if let Some(rest) = strip_pp_directive(logical_trimmed, "ifdef") {
            let ident_owned = strip_inline_comment(rest);
            let ident = ident_owned.trim();
            let state = if !parent_active {
                BranchState::Inactive
            } else if live_defines.contains_key(ident) {
                BranchState::Active
            } else if undefs.contains(ident) || is_strict_macro(ident) {
                BranchState::Inactive
            } else if paren_depth > 0 {
                BranchState::Active
            } else {
                BranchState::UnknownKeep
            };
            let strip_directives = !matches!(state, BranchState::UnknownKeep) || paren_depth > 0;
            let mut stripped_directive_lines = Vec::new();
            for li in idx..span_end {
                if strip_directives {
                    stripped_directive_lines.push((out_lines.len(), raw_lines[li].to_string()));
                    out_lines.push(String::new());
                } else {
                    out_lines.push(raw_lines[li].to_string());
                }
            }
            stack.push(PpFrame {
                parent_active,
                current: state,
                taken_any: matches!(state, BranchState::Active),
                strip_directives,
                stripped_directive_lines,
                in_uncertain_alt: false,
                seen_unknown: matches!(state, BranchState::UnknownKeep),
                uncertain_mutated: HashMap::new(),
            });
            sync_directive_block_comment(idx, span_end, &mut in_block_comment, &mut in_raw_string);
            idx = span_end;
            continue;
        }

        if let Some(rest) = strip_pp_directive(logical_trimmed, "ifndef") {
            let ident_owned = strip_inline_comment(rest);
            let ident = ident_owned.trim();
            let state = if !parent_active {
                BranchState::Inactive
            } else if live_defines.contains_key(ident) {
                BranchState::Inactive
            } else if undefs.contains(ident) || is_strict_macro(ident) || paren_depth > 0 {
                BranchState::Active
            } else {
                BranchState::UnknownKeep
            };
            let strip_directives = !matches!(state, BranchState::UnknownKeep) || paren_depth > 0;
            let mut stripped_directive_lines = Vec::new();
            for li in idx..span_end {
                if strip_directives {
                    stripped_directive_lines.push((out_lines.len(), raw_lines[li].to_string()));
                    out_lines.push(String::new());
                } else {
                    out_lines.push(raw_lines[li].to_string());
                }
            }
            stack.push(PpFrame {
                parent_active,
                current: state,
                taken_any: matches!(state, BranchState::Active),
                strip_directives,
                stripped_directive_lines,
                in_uncertain_alt: false,
                seen_unknown: matches!(state, BranchState::UnknownKeep),
                uncertain_mutated: HashMap::new(),
            });
            sync_directive_block_comment(idx, span_end, &mut in_block_comment, &mut in_raw_string);
            idx = span_end;
            continue;
        }

        if let Some(rest) = strip_pp_directive_expr(logical_trimmed, "if") {
            let eval = if !parent_active {
                Some(false)
            } else {
                eval_pp_expr(rest, &live_defines, strict_project_macros)
            };
            let state = match eval {
                Some(true) => BranchState::Active,
                Some(false) => BranchState::Inactive,
                None if paren_depth > 0 => BranchState::Active,
                None => BranchState::UnknownKeep,
            };
            let strip_directives = !matches!(state, BranchState::UnknownKeep) || paren_depth > 0;
            let mut stripped_directive_lines = Vec::new();
            for li in idx..span_end {
                if strip_directives {
                    stripped_directive_lines.push((out_lines.len(), raw_lines[li].to_string()));
                    out_lines.push(String::new());
                } else {
                    out_lines.push(raw_lines[li].to_string());
                }
            }
            stack.push(PpFrame {
                parent_active,
                current: state,
                taken_any: matches!(state, BranchState::Active),
                strip_directives,
                stripped_directive_lines,
                in_uncertain_alt: false,
                seen_unknown: matches!(state, BranchState::UnknownKeep),
                uncertain_mutated: HashMap::new(),
            });
            sync_directive_block_comment(idx, span_end, &mut in_block_comment, &mut in_raw_string);
            idx = span_end;
            continue;
        }

        let elif_eval_opt: Option<Option<bool>> =
            if let Some(rest) = strip_pp_directive(logical_trimmed, "elifdef") {
                let ident_owned = strip_inline_comment(rest);
                let ident = ident_owned.trim();
                Some(if live_defines.contains_key(ident) {
                    Some(true)
                } else if undefs.contains(ident) || is_strict_macro(ident) {
                    Some(false)
                } else {
                    None
                })
            } else if let Some(rest) = strip_pp_directive(logical_trimmed, "elifndef") {
                let ident_owned = strip_inline_comment(rest);
                let ident = ident_owned.trim();
                Some(if live_defines.contains_key(ident) {
                    Some(false)
                } else if undefs.contains(ident) || is_strict_macro(ident) {
                    Some(true)
                } else {
                    None
                })
            } else {
                strip_pp_directive_expr(logical_trimmed, "elif")
                    .map(|rest| eval_pp_expr(rest, &live_defines, strict_project_macros))
            };

        if let Some(elif_eval) = elif_eval_opt {
            if let Some(top) = stack.last_mut() {
                if !top.parent_active || top.taken_any {
                    top.current = BranchState::Inactive;
                } else {
                    match elif_eval {
                        Some(true) => {
                            if top.seen_unknown {
                                for (k, prev) in top.uncertain_mutated.drain() {
                                    match prev {
                                        Some(v) => { live_defines.insert(k, v); }
                                        None => { live_defines.remove(&k); }
                                    }
                                }
                                top.in_uncertain_alt = true;
                            }
                            top.current = BranchState::Active;
                            top.taken_any = true;
                        }
                        Some(false) => top.current = BranchState::Inactive,
                        None if paren_depth > 0 => {
                            top.current = BranchState::Active;
                            top.taken_any = true;
                        }
                        None => {
                            if top.strip_directives {
                                for (line_i, orig) in top.stripped_directive_lines.drain(..) {
                                    if line_i < out_lines.len() {
                                        out_lines[line_i] = orig;
                                    }
                                }
                                top.strip_directives = false;
                            }
                            if top.seen_unknown || matches!(top.current, BranchState::UnknownKeep) {
                                for (k, prev) in top.uncertain_mutated.drain() {
                                    match prev {
                                        Some(v) => { live_defines.insert(k, v); }
                                        None => { live_defines.remove(&k); }
                                    }
                                }
                                top.in_uncertain_alt = true;
                            }
                            top.seen_unknown = true;
                            top.current = BranchState::UnknownKeep;
                        }
                    }
                }
                let strip = top.strip_directives;
                if strip {
                    for li in idx..span_end {
                        top.stripped_directive_lines
                            .push((out_lines.len(), raw_lines[li].to_string()));
                        out_lines.push(String::new());
                    }
                } else {
                    for li in idx..span_end {
                        out_lines.push(raw_lines[li].to_string());
                    }
                }
            } else {
                for li in idx..span_end {
                    out_lines.push(raw_lines[li].to_string());
                }
            }
            sync_directive_block_comment(idx, span_end, &mut in_block_comment, &mut in_raw_string);
            idx = span_end;
            continue;
        }

        if is_pp_directive(logical_trimmed, "else") {
            if let Some(top) = stack.last_mut() {
                if !top.parent_active || top.taken_any {
                    top.current = BranchState::Inactive;
                } else if matches!(top.current, BranchState::Inactive) && !top.seen_unknown {
                    top.current = BranchState::Active;
                    top.taken_any = true;
                } else {
                    if top.strip_directives {
                        for (line_i, orig) in top.stripped_directive_lines.drain(..) {
                            if line_i < out_lines.len() {
                                out_lines[line_i] = orig;
                            }
                        }
                        top.strip_directives = false;
                    }
                    for (k, prev) in top.uncertain_mutated.drain() {
                        match prev {
                            Some(v) => { live_defines.insert(k, v); }
                            None => { live_defines.remove(&k); }
                        }
                    }
                    top.in_uncertain_alt = true;
                    top.current = BranchState::UnknownKeep;
                }
                let strip = top.strip_directives;
                for li in idx..span_end {
                    out_lines.push(if strip {
                        String::new()
                    } else {
                        raw_lines[li].to_string()
                    });
                }
            } else {
                for li in idx..span_end {
                    out_lines.push(raw_lines[li].to_string());
                }
            }
            sync_directive_block_comment(idx, span_end, &mut in_block_comment, &mut in_raw_string);
            idx = span_end;
            continue;
        }

        if is_pp_directive(logical_trimmed, "endif") {
            let strip = stack.pop().map(|f| f.strip_directives).unwrap_or(false);
            for li in idx..span_end {
                out_lines.push(if strip {
                    String::new()
                } else {
                    raw_lines[li].to_string()
                });
            }
            sync_directive_block_comment(idx, span_end, &mut in_block_comment, &mut in_raw_string);
            idx = span_end;
            continue;
        }

        let cur_active = stack
            .last()
            .map(|f| f.parent_active && !matches!(f.current, BranchState::Inactive))
            .unwrap_or(true);
        let in_uncertain_alt = stack.iter().any(|f| f.in_uncertain_alt);
        let top_is_unknown_keep = stack
            .last()
            .map(|f| matches!(f.current, BranchState::UnknownKeep))
            .unwrap_or(false);

        if cur_active {
            if !in_block_comment && !in_uncertain_alt {
                if let Some(rest) = strip_pp_directive(logical_trimmed, "define") {
                    let body_owned = strip_inline_comment(rest);
                    let body = body_owned.trim();
                    if !body.is_empty() {
                        let name_end = body
                            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .unwrap_or(body.len());
                        let name = &body[..name_end];
                        if is_ident(name) {
                            let after_name = &body[name_end..];
                            let val_opt = if let Some(rest_fn) = after_name.strip_prefix('(') {
                                if let Some(close_p) = rest_fn.find(')') {
                                    let params = rest_fn[..close_p].trim();
                                    let fn_body = rest_fn[close_p + 1..].trim();
                                    Some(format!("\x00FN({})={}", params, fn_body))
                                } else {
                                    None
                                }
                            } else {
                                let v = after_name.trim();
                                if v.is_empty() {
                                    None
                                } else {
                                    Some(v.to_string())
                                }
                            };
                            if top_is_unknown_keep {
                                if let Some(top) = stack.last_mut() {
                                    top.uncertain_mutated
                                        .entry(name.to_string())
                                        .or_insert_with(|| live_defines.get(name).cloned());
                                }
                            }
                            live_defines.insert(name.to_string(), val_opt);
                            undefs.remove(name);
                        }
                    }
                } else if let Some(rest) = strip_pp_directive(logical_trimmed, "undef") {
                    let ident_owned = strip_inline_comment(rest);
                    let ident = ident_owned.trim();
                    if is_ident(ident) {
                        if top_is_unknown_keep {
                            if let Some(top) = stack.last_mut() {
                                top.uncertain_mutated
                                    .entry(ident.to_string())
                                    .or_insert_with(|| live_defines.get(ident).cloned());
                            }
                        }
                        live_defines.remove(ident);
                        undefs.insert(ident.to_string());
                    }
                }
            }
            for li in idx..span_end {
                update_paren_depth_safe(raw_lines[li], &mut paren_depth, &mut in_block_comment, &mut in_raw_string);
                out_lines.push(raw_lines[li].to_string());
            }
        } else {
            for li in idx..span_end {
                let mut dummy = paren_depth;
                update_paren_depth_safe(raw_lines[li], &mut dummy, &mut in_block_comment, &mut in_raw_string);
                pruned_lines += 1;
                out_lines.push(String::new());
            }
        }
        idx = span_end;
    }

    PruneResult {
        pruned_source: out_lines.join("\n"),
        pruned_lines,
    }
}

fn update_paren_depth_safe(
    line: &str,
    paren_depth: &mut i32,
    in_block_comment: &mut bool,
    in_raw_string: &mut Option<String>,
) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut in_chr = false;
    while i < bytes.len() {
        if let Some(end_pat) = in_raw_string.as_deref() {
            if let Some(rel_end) = line[i..].find(end_pat) {
                i += rel_end + end_pat.len();
                *in_raw_string = None;
                continue;
            } else {
                break;
            }
        }
        if *in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_str {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
            } else {
                if bytes[i] == b'"' {
                    in_str = false;
                }
                i += 1;
            }
            continue;
        }
        if in_chr {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
            } else {
                if bytes[i] == b'\'' {
                    in_chr = false;
                }
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        // Skip C++11 single-line raw string literals `R"delim(...)delim"`
        if bytes[i] == b'R' && i + 1 < bytes.len() && bytes[i + 1] == b'"' {
            if let Some(open_p) = line[i + 2..].find('(') {
                let delim = &line[i + 2..i + 2 + open_p];
                if delim.len() <= 16
                    && !delim.contains(char::is_whitespace)
                    && !delim.contains(')')
                    && !delim.contains('\\')
                {
                    let end_pat = format!("){}\"", delim);
                    let body_start = i + 2 + open_p + 1;
                    if let Some(rel_end) = line[body_start..].find(&end_pat) {
                        i = body_start + rel_end + end_pat.len();
                        continue;
                    } else {
                        *in_raw_string = Some(end_pat);
                        break;
                    }
                }
            }
        }
        match bytes[i] {
            b'"' => in_str = true,
            b'\'' => in_chr = true,
            b'(' => *paren_depth += 1,
            b')' => *paren_depth = (*paren_depth - 1).max(0),
            _ => {}
        }
        i += 1;
    }
}

fn strip_pp_directive<'a>(trimmed: &'a str, kw: &str) -> Option<&'a str> {
    let rest = trimmed.strip_prefix('#')?.trim_start();
    let after = rest.strip_prefix(kw)?;
    if after.is_empty() || after.starts_with(char::is_whitespace) {
        Some(after)
    } else {
        None
    }
}

fn strip_pp_directive_expr<'a>(trimmed: &'a str, kw: &str) -> Option<&'a str> {
    let rest = trimmed.strip_prefix('#')?.trim_start();
    let after = rest.strip_prefix(kw)?;
    if after.starts_with(char::is_whitespace) || after.starts_with('(') {
        Some(after)
    } else {
        None
    }
}

fn is_pp_directive(trimmed: &str, kw: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix('#') else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(after) = rest.strip_prefix(kw) else {
        return false;
    };
    after
        .chars()
        .next()
        .map_or(true, |c| !c.is_ascii_alphanumeric() && c != '_')
}

pub(crate) fn strip_inline_comment(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let mut in_str = false;
    let mut in_chr = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if let Some(ch) = s[i..].chars().next() {
                out.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_str = false;
                }
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }
        if in_chr {
            if let Some(ch) = s[i..].chars().next() {
                out.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '\'' {
                    in_chr = false;
                }
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'\'' {
            in_chr = true;
            out.push('\'');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                break;
            }
            out.push(' ');
            continue;
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn strip_outer_parens(mut s: &str) -> &str {
    loop {
        let t = s.trim();
        if t.starts_with('(') && t.ends_with(')') {
            let mut depth = 0i32;
            let mut wraps_all = true;
            for (idx, ch) in t.char_indices() {
                if ch == '(' {
                    depth += 1;
                } else if ch == ')' {
                    depth -= 1;
                    if depth == 0 && idx + 1 < t.len() {
                        wraps_all = false;
                        break;
                    }
                }
            }
            if wraps_all && depth == 0 {
                s = &t[1..t.len() - 1];
                continue;
            }
        }
        return t;
    }
}

fn split_top_level<'a>(s: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let op_bytes = op.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i + op_bytes.len() <= bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = (depth - 1).max(0),
            _ if depth == 0 && &bytes[i..i + op_bytes.len()] == op_bytes => {
                return Some((s[..i].trim(), s[i + op_bytes.len()..].trim()));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_ternary<'a>(s: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
    let bytes = s.as_bytes();
    let mut paren = 0i32;
    let mut q_idx = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren = (paren - 1).max(0),
            b'?' if paren == 0 => {
                q_idx = Some(i);
                break;
            }
            _ => {}
        }
        i += 1;
    }
    let q = q_idx?;
    let mut nested_q = 0i32;
    let mut p2 = 0i32;
    let mut j = q + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'(' => p2 += 1,
            b')' => p2 = (p2 - 1).max(0),
            b'?' if p2 == 0 => nested_q += 1,
            b':' if p2 == 0 => {
                if nested_q == 0 {
                    return Some((s[..q].trim(), s[q + 1..j].trim(), s[j + 1..].trim()));
                }
                nested_q -= 1;
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn split_macro_args(s: &str) -> Vec<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                out.push(trimmed[start..idx].trim().to_string());
                start = idx + 1;
            }
            _ => {}
        }
    }
    out.push(trimmed[start..].trim().to_string());
    out
}

fn substitute_macro_params(body: &str, params: &[&str], args: &[String]) -> String {
    let mut out = String::with_capacity(body.len() + 16);
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let tok = &body[start..i];
            if let Some(pos) = params.iter().position(|p| *p == tok) {
                out.push('(');
                out.push_str(&args[pos]);
                out.push(')');
            } else {
                out.push_str(tok);
            }
        } else if let Some(ch) = body[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn ends_with_line_cont(line: &str) -> bool {
    line.trim_end_matches('\r').ends_with('\\')
}

fn strip_line_cont(line: &str) -> &str {
    let s = line.trim_end_matches('\r');
    s.strip_suffix('\\').unwrap_or(s)
}

fn split_top_level_single<'a>(s: &'a str, op: u8) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' => depth += 1,
            b'(' => depth = (depth - 1).max(0),
            b if depth == 0 && b == op => {
                // Skip `&&` or `||`
                let prev_same = i > 0 && bytes[i - 1] == op;
                let next_same = i + 1 < bytes.len() && bytes[i + 1] == op;
                if !prev_same && !next_same {
                    let lhs = s[..i].trim();
                    let rhs = s[i + 1..].trim();
                    if !lhs.is_empty() && !rhs.is_empty() {
                        return Some((lhs, rhs));
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level_cmp<'a>(s: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let op_bytes = op.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i + op_bytes.len() <= bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = (depth - 1).max(0),
            _ if depth == 0 && &bytes[i..i + op_bytes.len()] == op_bytes => {
                if op == "<" {
                    let prev_lt = i > 0 && bytes[i - 1] == b'<';
                    let next_lt_or_eq = i + 1 < bytes.len() && matches!(bytes[i + 1], b'<' | b'=');
                    if prev_lt || next_lt_or_eq {
                        i += 1;
                        continue;
                    }
                } else if op == ">" {
                    let prev_gt = i > 0 && bytes[i - 1] == b'>';
                    let next_gt_or_eq = i + 1 < bytes.len() && matches!(bytes[i + 1], b'>' | b'=');
                    if prev_gt || next_gt_or_eq {
                        i += 1;
                        continue;
                    }
                }
                let lhs = s[..i].trim();
                let rhs = s[i + op_bytes.len()..].trim();
                if !lhs.is_empty() && !rhs.is_empty() {
                    return Some((lhs, rhs));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_shift_any<'a>(s: &'a str) -> Option<(&'a str, &'static str, &'a str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = bytes.len();
    while i >= 2 {
        let idx = i - 2;
        match bytes[i - 1] {
            b')' => depth += 1,
            b'(' => depth = (depth - 1).max(0),
            _ => {}
        }
        if depth == 0 {
            if bytes[idx] == b'<' && bytes[idx + 1] == b'<' {
                let lhs = s[..idx].trim();
                let rhs = s[idx + 2..].trim();
                if !lhs.is_empty() && !rhs.is_empty() {
                    return Some((lhs, "<<", rhs));
                }
            } else if bytes[idx] == b'>' && bytes[idx + 1] == b'>' {
                let lhs = s[..idx].trim();
                let rhs = s[idx + 2..].trim();
                if !lhs.is_empty() && !rhs.is_empty() {
                    return Some((lhs, ">>", rhs));
                }
            }
        }
        i -= 1;
    }
    None
}

fn split_top_level_add_sub_any<'a>(s: &'a str) -> Option<(&'a str, u8, &'a str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' => depth += 1,
            b'(' => depth = (depth - 1).max(0),
            b if depth == 0 && (b == b'+' || b == b'-') => {
                let lhs = s[..i].trim();
                let rhs = s[i + 1..].trim();
                if lhs.is_empty() || rhs.is_empty() {
                    continue;
                }
                let last_ch = lhs.as_bytes()[lhs.len() - 1];
                if matches!(
                    last_ch,
                    b'+' | b'-' | b'*' | b'/' | b'%' | b'<' | b'>' | b'&' | b'|' | b'^' | b'~'
                        | b'!' | b'=' | b'(' | b'?' | b':'
                ) {
                    continue;
                }
                return Some((lhs, b, rhs));
            }
            _ => {}
        }
    }
    None
}

fn split_top_level_mul_div_any<'a>(s: &'a str) -> Option<(&'a str, u8, &'a str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' => depth += 1,
            b'(' => depth = (depth - 1).max(0),
            b if depth == 0 && matches!(b, b'*' | b'/' | b'%') => {
                let lhs = s[..i].trim();
                let rhs = s[i + 1..].trim();
                if !lhs.is_empty() && !rhs.is_empty() {
                    return Some((lhs, b, rhs));
                }
            }
            _ => {}
        }
    }
    None
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_prune_preserves_exact_line_numbers_and_kernel_is_enabled() {
        let src = "\
#include <linux/module.h>
#if IS_ENABLED(CONFIG_TOUCHSCREEN_HTIX)
void active_fn(void) {
    return;
}
#else
void dead_fn_1(void) {
    return;
}
#endif
void after_fn(void) {}";

        let mut defines = HashMap::new();
        defines.insert("CONFIG_TOUCHSCREEN_HTIX".to_string(), Some("1".to_string()));
        let res = prune_inactive_branches(src, &defines, true);

        let orig_lines: Vec<&str> = src.split('\n').collect();
        let pruned_lines: Vec<&str> = res.pruned_source.split('\n').collect();
        assert_eq!(orig_lines.len(), pruned_lines.len());
        assert_eq!(pruned_lines[2], "void active_fn(void) {");
        assert_eq!(pruned_lines[6], "");
        assert_eq!(pruned_lines[10], "void after_fn(void) {}");
        assert_eq!(res.pruned_lines, 3);
    }

    #[test]
    fn test_eval_const_expr() {
        let mut consts = HashMap::new();
        consts.insert("PAGE_SHIFT".to_string(), 10);
        assert_eq!(eval_const_expr("1U << PAGE_SHIFT", &consts), Some(1024));
        assert_eq!(eval_const_expr("(512 * 2) + 16", &consts), Some(1040));
    }

    #[test]
    fn test_inline_ifdef_inside_call_args_and_comment_parens() {
        let code = r#"
void log_fn(void) {
    /* unmatched paren ( */
    const char *s = "(";
}
int main(void) {
    USBD_Init(&dev,
#ifdef USE_USB_OTG_HS
        USB_OTG_HS_CORE_ID,
#else
        USB_OTG_FS_CORE_ID,
#endif
        &cb);
}
#ifdef UNKNOWN_OPT
void opt_a(void) {}
#else
void opt_b(void) {}
#endif
"#;
        let mut defines = HashMap::new();
        defines.insert("USE_USB_OTG_FS".to_string(), None);
        let res = prune_inactive_branches(code, &defines, true);
        assert_eq!(res.pruned_source.split('\n').count(), code.split('\n').count());
        assert!(!res.pruned_source.contains("#ifdef USE_USB_OTG_HS"));
        assert!(!res.pruned_source.contains("USB_OTG_HS_CORE_ID"));
        assert!(res.pruned_source.contains("USB_OTG_FS_CORE_ID"));
        assert!(res.pruned_source.contains("opt_a"));
        assert!(res.pruned_source.contains("opt_b"));
    }

    #[test]
    fn test_header_guard_preserved_and_local_define_undef_sequential() {
        let hdr = r#"
#ifndef __MH2030B_DRIVER_H
#define __MH2030B_DRIVER_H
#define LOCAL_FLAG 1
#if LOCAL_FLAG
#include "active_sub.h"
#endif
#ifdef MH2030B
#include "mh2030b_regs.h"
#elif defined(MH2020)
#include "mh2020_regs.h"
#endif
#undef LOCAL_FLAG
#ifdef LOCAL_FLAG
#include "dead_after_undef.h"
#endif
typedef struct { int reg; } mh_reg_t;
#endif
"#;
        let mut defines = HashMap::new();
        defines.insert("MH2030B".to_string(), None);
        let res = prune_inactive_branches(hdr, &defines, true);
        assert!(res.pruned_source.contains("typedef struct { int reg; } mh_reg_t;"));
        assert!(res.pruned_source.contains("active_sub.h"));
        assert!(res.pruned_source.contains("mh2030b_regs.h"));
        assert!(!res.pruned_source.contains("mh2020_regs.h"));
        assert!(!res.pruned_source.contains("dead_after_undef.h"));
    }

    #[test]
    fn test_block_comment_pseudo_directives_and_elif_in_parens() {
        let src = "\
/*
#ifdef FAKE_IN_COMMENT
#else
*/
void foo(void) {
    call_fn(
#if 0
        0
#elif UNKNOWN_IN_PARENS
        1
#else
        2
#endif
    );
}";
        let defines = HashMap::new();
        let res = prune_inactive_branches(src, &defines, false);
        let lines: Vec<&str> = res.pruned_source.split('\n').collect();
        assert_eq!(lines.len(), src.split('\n').collect::<Vec<_>>().len());
        assert!(res.pruned_source.contains("void foo(void)"));
        assert!(!res.pruned_source.contains("#elif UNKNOWN_IN_PARENS"));
        assert!(res.pruned_source.contains("1"));
        assert!(!res.pruned_source.contains("\n        2\n"));
    }

    #[test]
    fn test_unknown_if_followed_by_known_elif_keeps_balanced_directives() {
        let src = "\
#if UNKNOWN_A
int a = 1;
#elif 1
int a = 2;
#endif
int after = 3;";
        let defines = HashMap::new();
        let res = prune_inactive_branches(src, &defines, false);
        assert!(res.pruned_source.contains("#if UNKNOWN_A"));
        assert!(res.pruned_source.contains("#elif 1"));
        assert!(res.pruned_source.contains("#endif"));
        assert!(res.pruned_source.contains("int after = 3;"));
    }

    #[test]
    fn test_cyclic_macro_no_stack_overflow_and_rich_exprs() {
        let mut defines = HashMap::new();
        defines.insert("A".to_string(), Some("B".to_string()));
        defines.insert("B".to_string(), Some("A".to_string()));
        defines.insert("VER".to_string(), Some("0x0205".to_string()));
        defines.insert("CONFIG_OFF".to_string(), Some("0".to_string()));
        // Must terminate safely instead of overflowing stack
        assert_eq!(eval_pp_int("A", &defines), None);
        assert_eq!(eval_pp_expr("defined(CONFIG_MISSING) == 0", &defines, true), Some(true));
        // Standard/compiler macros must NOT be pruned as false when absent from project defines
        assert_eq!(eval_pp_expr("defined(__cplusplus)", &defines, true), None);
        assert_eq!(eval_pp_expr("defined(__GNUC__)", &defines, true), None);
        assert_eq!(eval_pp_expr("defined(Q_OS_WIN)", &defines, true), None);
        assert_eq!(eval_pp_expr("!IS_ENABLED(CONFIG_OFF)", &defines, true), Some(true));
        assert_eq!(eval_pp_expr("(VER >> 8) >= 2", &defines, false), Some(true));
        assert_eq!(eval_pp_expr("defined(VER) /* inline comment */ && (1 << 2) > 2", &defines, true), Some(true));

        let consts = HashMap::new();
        assert_eq!(eval_const_expr("10 + -5", &consts), Some(5));
        assert_eq!(eval_const_expr("10 * 2 / 3", &consts), Some(6));
        assert_eq!(eval_const_expr("10 - 3 + 2", &consts), Some(9));
        assert_eq!(eval_const_expr("0b1010 | 0x05", &consts), Some(15));
        assert_eq!(eval_const_expr("17 % 5", &consts), Some(2));
    }

    #[test]
    fn test_if0_elif_unknown_else_and_line_continuations() {
        let src = "\
#if 0
int dead_branch = 1;
#elif UNKNOWN_PLAT
int plat_branch = 2;
#else
int fallback_branch = 3;
#endif
#if 1 && \\
    1
int cont_ok = 4;
#endif";
        let defines = HashMap::new();
        let res = prune_inactive_branches(src, &defines, false);
        assert_eq!(res.pruned_source.split('\n').count(), src.split('\n').count());
        assert!(!res.pruned_source.contains("dead_branch"));
        assert!(res.pruned_source.contains("#if 0"), "Restored #if keeps directives balanced");
        assert!(res.pruned_source.contains("#elif UNKNOWN_PLAT"));
        assert!(res.pruned_source.contains("#else"));
        assert!(res.pruned_source.contains("#endif"));
        assert!(res.pruned_source.contains("int cont_ok = 4;"));
    }
}
