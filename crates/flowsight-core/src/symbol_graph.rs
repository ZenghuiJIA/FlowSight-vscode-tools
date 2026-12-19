use crate::ast_parser::{compute_struct_layout_with_abi, sizeof_c_type_with_consts};
use crate::callback_solver::{
    is_async_trigger_primitive, is_known_async_primitive, solve_all_callbacks,
};
use crate::preprocessor::eval_const_expr;
use crate::project_db::normalize_slash;
use crate::types::{
    make_symbol_id, ArchLayer, AstDirectCall, ButterflySliceResponse, CallPathDto,
    CodeLensItemDto, CompilerFlavor, CursorResolveResponse, DomainProfile, EdgeKind,
    EdgeRelationType, EntryCategory, FeatureEntryDto, FileSymbolSummary, FuncSummary,
    GlobalVarInspectionDto, GlobalVarSummary, HoverInfoDto, LocalVarDto, PathFinderResponse,
    RelationEdgeDto, ResolvedEdge, SymbolNodeDto, SymbolRefDto, TargetAbi, TypeDefSummary,
    TypeLayoutDto, WorkspaceProjectModel,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
struct HeaderProtoEntry {
    name: String,
    qualified_name: String,
    class_name: Option<String>,
    signature: String,
    param_type_sig: Vec<String>,
    is_const: bool,
    is_cpp: bool,
    rel_file: String,
    abs_path: String,
    line: usize,
    name_line: usize,
    name_col: usize,
}

#[derive(Debug, Clone)]
pub struct SymbolGraph {
    pub domain_profile: DomainProfile,
    pub arch_bits: u8,
    pub target_abi: TargetAbi,
    pub root_dir: PathBuf,
    pub nodes: HashMap<String, SymbolNodeDto>,
    pub func_meta: HashMap<String, FuncSummary>,
    pub edges: HashMap<String, ResolvedEdge>,
    pub outgoing: HashMap<String, Vec<String>>,
    pub incoming: HashMap<String, Vec<String>>,
    pub file_to_symbols: HashMap<String, Vec<String>>,
    pub file_includes_resolved: HashMap<String, Vec<String>>,
    indexed_files: HashSet<String>,
    pub type_map: HashMap<String, TypeDefSummary>,
    pub const_map: HashMap<String, i64>,
    pub globals_by_name: HashMap<String, GlobalVarSummary>,
    pub var_types: HashMap<String, String>,
    pub rtos_task_stacks: HashMap<String, u32>,
    pub su_calibrated_count: usize,
    pub entries: Vec<FeatureEntryDto>,
    // Cached resolver indices enabling O(single-file) incremental graph patching
    name_to_ids: HashMap<String, Vec<String>>,
    tu_name_lookup: HashMap<(String, String), Vec<String>>,
    weak_ids: HashSet<String>,
    active_sources: HashSet<String>,
    header_decls: HashMap<String, HashSet<String>>,
    header_protos: HashMap<String, Vec<HeaderProtoEntry>>,
    fn_return_types: HashMap<String, String>,
    all_bases: HashMap<String, Vec<String>>,
    file_using_ns: HashMap<String, Vec<String>>,
    global_writers: HashMap<String, Vec<String>>,
    global_readers: HashMap<String, Vec<String>>,
    type_users: HashMap<String, Vec<String>>,
    derived_classes_map: HashMap<String, Vec<String>>,
    iface_nodes_by_class_method: HashMap<(String, String), Vec<String>>,
    macro_names: HashSet<String>,
    next_edge_seq: usize,
}

impl SymbolGraph {
    pub fn build(
        model: &WorkspaceProjectModel,
        summaries: &HashMap<String, FileSymbolSummary>,
        su_stacks: &HashMap<String, u32>,
    ) -> Self {
        let arch_bits = model.active_target().map(|t| t.arch_bits).unwrap_or(64);
        let flavor = model
            .active_target()
            .map(|t| t.compiler_flavor)
            .unwrap_or(CompilerFlavor::Unknown);
        let domain_profile = model.domain_profile;
        let target_abi = model
            .active_target()
            .and_then(|t| t.target_abi)
            .unwrap_or_else(|| TargetAbi::infer(arch_bits, flavor, domain_profile));

        // 1. Merge global type definitions, constants & global variables
        let mut type_map: HashMap<String, TypeDefSummary> = HashMap::new();
        let mut const_map: HashMap<String, i64> = HashMap::new();
        let mut globals_by_name: HashMap<String, GlobalVarSummary> = HashMap::new();
        let mut var_types: HashMap<String, String> = HashMap::new();

        for s in summaries.values() {
            for (k, v) in &s.const_macros {
                const_map.entry(k.clone()).or_insert(*v);
            }
            for td in &s.type_defs {
                type_map
                    .entry(td.name.clone())
                    .and_modify(|existing| {
                        if existing.fields.is_empty() && !td.fields.is_empty() {
                            *existing = td.clone();
                        }
                    })
                    .or_insert_with(|| td.clone());
            }
            for g in &s.globals {
                if !g.base_type.is_empty() {
                    var_types
                        .entry(g.name.clone())
                        .or_insert_with(|| g.base_type.clone());
                }
                globals_by_name
                    .entry(g.name.clone())
                    .and_modify(|existing| {
                        // Prefer non-extern definitions over `extern` header declarations
                        if existing.is_extern && !g.is_extern {
                            *existing = g.clone();
                        } else if existing.is_extern == g.is_extern
                            && existing.array_dims.is_empty()
                            && !g.array_dims.is_empty()
                        {
                            *existing = g.clone();
                        }
                    })
                    .or_insert_with(|| g.clone());
            }
        }

        // 2. Build resolved #include graph for Header-Contract disambiguation & porting closure
        let indexed_files: HashSet<String> = summaries.keys().cloned().collect();
        let file_includes_resolved = resolve_include_graph(model, summaries);

        // Build header declarations index & rich header prototype table (for SDK / ROM / header-only APIs)
        let mut header_decls: HashMap<String, HashSet<String>> = HashMap::new();
        let mut header_protos: HashMap<String, Vec<HeaderProtoEntry>> = HashMap::new();
        for (rel, sum) in summaries {
            let abs_norm = normalize_slash(&sum.abs_path);
            if sum.is_header {
                let mut set: HashSet<String> = HashSet::new();
                for d in &sum.declarations {
                    set.insert(d.name.clone());
                    header_protos
                        .entry(d.name.clone())
                        .or_default()
                        .push(HeaderProtoEntry {
                            name: d.name.clone(),
                            qualified_name: if d.qualified_name.is_empty() {
                                d.name.clone()
                            } else {
                                d.qualified_name.clone()
                            },
                            class_name: None,
                            signature: if d.signature.is_empty() {
                                format!("{}(...)", d.name)
                            } else {
                                d.signature.clone()
                            },
                            param_type_sig: d.param_type_sig.clone(),
                            is_const: false,
                            is_cpp: sum.is_cpp,
                            rel_file: rel.clone(),
                            abs_path: abs_norm.clone(),
                            line: d.line.max(1),
                            name_line: if d.name_line > 0 {
                                d.name_line
                            } else {
                                d.line.max(1)
                            },
                            name_col: d.name_col,
                        });
                }
                for td in &sum.type_defs {
                    for m in &td.methods {
                        set.insert(m.name.clone());
                        // Non-virtual C++ SDK class methods / constructors without bodies
                        if !m.is_virtual && !m.is_pure_virtual && !m.is_signal {
                            header_protos
                                .entry(m.name.clone())
                                .or_default()
                                .push(HeaderProtoEntry {
                                    name: m.name.clone(),
                                    qualified_name: m.qualified_name.clone(),
                                    class_name: Some(m.class_name.clone()),
                                    signature: if m.signature.is_empty() {
                                        format!("{}()", m.qualified_name)
                                    } else {
                                        m.signature.clone()
                                    },
                                    param_type_sig: m.param_type_sig.clone(),
                                    is_const: m.is_const,
                                    is_cpp: true,
                                    rel_file: rel.clone(),
                                    abs_path: abs_norm.clone(),
                                    line: m.line_start.max(1),
                                    name_line: m.line_start.max(1),
                                    name_col: 0,
                                });
                        }
                    }
                }
                header_decls.insert(rel.clone(), set);
            }
        }
        for list in header_protos.values_mut() {
            list.sort_by(|a, b| a.rel_file.cmp(&b.rel_file).then_with(|| a.line.cmp(&b.line)));
        }

        // Build transitive base-class map (CHA, BFS-ordered by inheritance distance) and member declaration index
        let mut all_bases: HashMap<String, Vec<String>> = HashMap::new();
        let mut method_decls_idx: HashMap<(String, String), Vec<crate::types::MethodDeclSummary>> =
            HashMap::new();
        for (cls_name, td) in &type_map {
            let short_cls = cls_name.rsplit("::").next().unwrap_or(cls_name).to_string();
            for m in &td.methods {
                method_decls_idx
                    .entry((short_cls.clone(), m.name.clone()))
                    .or_default()
                    .push(m.clone());
            }
            let mut bases_seen = HashSet::new();
            let mut bases_ordered = Vec::new();
            let mut q: VecDeque<String> = td.base_classes.iter().cloned().collect();
            while let Some(b) = q.pop_front() {
                let short_b = b.rsplit("::").next().unwrap_or(&b).to_string();
                if short_b != short_cls && bases_seen.insert(short_b.clone()) {
                    bases_ordered.push(short_b.clone());
                    if let Some(btd) = type_map.get(&short_b).or_else(|| type_map.get(&b)) {
                        for bb in &btd.base_classes {
                            q.push_back(bb.clone());
                        }
                    }
                }
            }
            if !bases_ordered.is_empty() {
                all_bases.insert(short_cls, bases_ordered);
            }
        }

        // Pre-collect defined virtual methods by (short_cls, fn_name, param_sig, is_const)
        // for accurate C++ implicit override propagation (avoids falsely marking non-overriding overloads).
        let mut virtual_method_sigs: HashMap<(String, String), Vec<(Vec<String>, bool)>> =
            HashMap::new();
        for ((cls_k, m_k), decls) in &method_decls_idx {
            for m in decls {
                if m.is_virtual || m.is_pure_virtual {
                    virtual_method_sigs
                        .entry((cls_k.clone(), m_k.clone()))
                        .or_default()
                        .push((m.param_type_sig.clone(), m.is_const));
                }
            }
        }
        for sum in summaries.values() {
            for f in &sum.functions {
                if f.is_virtual {
                    if let Some(ref cls) = f.class_name {
                        let short_cls = cls.rsplit("::").next().unwrap_or(cls).to_string();
                        virtual_method_sigs
                            .entry((short_cls, f.name.clone()))
                            .or_default()
                            .push((f.param_type_sig.clone(), f.is_const_method));
                    }
                }
            }
        }

        let mut macro_names: HashSet<String> = HashSet::new();
        for sum in summaries.values() {
            for m in sum.macro_call_bodies.keys() {
                macro_names.insert(m.clone());
            }
        }

        let mut file_using_ns: HashMap<String, Vec<String>> = HashMap::new();
        for (rel, sum) in summaries {
            if !sum.using_namespaces.is_empty() {
                file_using_ns.insert(rel.clone(), sum.using_namespaces.clone());
            }
        }

        // 3. Index all functions with unique SymbolId (backfilling virtual/override/final/signal/slot from header decls & base classes)
        let mut func_meta: HashMap<String, FuncSummary> = HashMap::new();
        let mut file_to_symbols: HashMap<String, Vec<String>> = HashMap::new();
        let mut name_to_ids: HashMap<String, Vec<String>> = HashMap::new();
        let mut tu_name_lookup: HashMap<(String, String), Vec<String>> = HashMap::new();
        let mut weak_ids: HashSet<String> = HashSet::new();

        for (rel_file, sum) in summaries {
            for f_orig in &sum.functions {
                let mut f = f_orig.clone();
                if let Some(ref cls) = f.class_name {
                    let short_cls = cls.rsplit("::").next().unwrap_or(cls).to_string();
                    if let Some(decls) = method_decls_idx.get(&(short_cls.clone(), f.name.clone())) {
                        if let Some(matched) = decls
                            .iter()
                            .find(|m| m.param_type_sig == f.param_type_sig && m.is_const == f.is_const_method)
                            .or_else(|| decls.iter().find(|m| m.max_arity == f.params.len()))
                            .or_else(|| decls.first())
                        {
                            f.is_virtual |= matched.is_virtual;
                            f.is_override |= matched.is_override;
                            f.is_final |= matched.is_final;
                            f.is_signal |= matched.is_signal;
                            f.is_slot |= matched.is_slot;
                        }
                    }
                    // C++ rule: overriding any base virtual method with matching signature
                    // implicitly makes this method virtual & override.
                    if let Some(bases) = all_bases.get(&short_cls) {
                        let overrides_base = bases.iter().any(|b| {
                            virtual_method_sigs
                                .get(&(b.clone(), f.name.clone()))
                                .map(|sigs| {
                                    sigs.iter().any(|(bsig, bconst)| {
                                        *bsig == f.param_type_sig && *bconst == f.is_const_method
                                    })
                                })
                                .unwrap_or(false)
                        });
                        if overrides_base {
                            f.is_virtual = true;
                            f.is_override = true;
                        }
                    }
                }
                let sid = make_symbol_id(
                    rel_file,
                    &f.name,
                    &f.qualified_name,
                    f.is_static,
                    f.class_name.as_deref(),
                    &f.param_type_sig,
                    f.is_const_method,
                    sum.is_cpp,
                );
                if f.is_weak {
                    weak_ids.insert(sid.clone());
                }
                tu_name_lookup
                    .entry((rel_file.clone(), f.name.clone()))
                    .or_default()
                    .push(sid.clone());
                file_to_symbols
                    .entry(rel_file.clone())
                    .or_default()
                    .push(sid.clone());
                name_to_ids
                    .entry(f.name.clone())
                    .or_default()
                    .push(sid.clone());
                func_meta.insert(sid, f);
            }
        }

        // Compute multi-implementation candidates for non-static functions with >1 definition
        let mut candidates_map: HashMap<String, Vec<String>> = HashMap::new();
        for ids in name_to_ids.values() {
            let ext_ids: Vec<String> = ids
                .iter()
                .filter(|id| func_meta.get(*id).map(|f| !f.is_static).unwrap_or(false))
                .cloned()
                .collect();
            if ext_ids.len() > 1 {
                for id in &ext_ids {
                    candidates_map.insert(id.clone(), ext_ids.clone());
                }
            }
        }

        // 4. Four-level scope-aware callee resolver closure
        let active_sources: HashSet<String> = model
            .active_target()
            .map(|t| {
                t.sources
                    .iter()
                    .map(|p| crate::engine::to_workspace_rel(&model.root_dir, p))
                    .collect()
            })
            .unwrap_or_default();

        let func_meta_ref: HashMap<String, &FuncSummary> =
            func_meta.iter().map(|(k, v)| (k.clone(), v)).collect();

        let transitive_cache: std::cell::RefCell<HashMap<String, HashSet<String>>> =
            std::cell::RefCell::new(HashMap::new());
        let resolve_cache: std::cell::RefCell<
            HashMap<
                (
                    String,
                    String,
                    Option<String>,
                    Option<String>,
                    Option<usize>,
                    Vec<Option<String>>,
                ),
                Option<String>,
            >,
        > = std::cell::RefCell::new(HashMap::new());

        let resolve_callee_ctx = |caller_file: &str,
                                  callee_name: &str,
                                  qualifier: Option<&str>,
                                  caller_class: Option<&str>,
                                  call_arity: Option<usize>,
                                  arg_types: &[Option<String>]|
         -> Option<String> {
            // Level 1: TU-local static or same-file function (strictly isolated by class scope)
            if qualifier.is_none() {
                if let Some(local_sids) =
                    tu_name_lookup.get(&(caller_file.to_string(), callee_name.to_string()))
                {
                    let scoped_local: Vec<&String> = if let Some(c_cls) = caller_class {
                        let c_short = c_cls.rsplit("::").next().unwrap_or(c_cls);
                        let c_bases = all_bases.get(c_short);
                        let same_or_base: Vec<&String> = local_sids
                            .iter()
                            .filter(|sid| {
                                func_meta_ref
                                    .get(*sid)
                                    .and_then(|fm| fm.class_name.as_deref())
                                    .map(|mcls| {
                                        let ms = mcls.rsplit("::").next().unwrap_or(mcls);
                                        ms == c_short
                                            || c_bases
                                                .map(|bs| bs.iter().any(|b| b == ms))
                                                .unwrap_or(false)
                                    })
                                    .unwrap_or(false)
                            })
                            .collect();
                        if !same_or_base.is_empty() {
                            same_or_base
                        } else {
                            // Do not cross-bind to an unrelated class in the same file;
                            // only keep free/non-member functions if no class method matches globally later.
                            Vec::new()
                        }
                    } else {
                        // Free-function caller: prefer free functions (or constructors `T(...)`) in the same TU
                        local_sids
                            .iter()
                            .filter(|sid| {
                                func_meta_ref
                                    .get(*sid)
                                    .map(|fm| is_free_or_matching_ctor(fm, callee_name))
                                    .unwrap_or(false)
                            })
                            .collect()
                    };

                    if scoped_local.len() == 1 {
                        return Some(scoped_local[0].clone());
                    }
                    if scoped_local.len() > 1 {
                        let c_short = caller_class.map(|c| c.rsplit("::").next().unwrap_or(c));
                        let c_bases = c_short.and_then(|cs| all_bases.get(cs));
                        let mut scored_local: Vec<(&String, i32)> = scoped_local
                            .into_iter()
                            .filter_map(|sid| {
                                let fm = func_meta_ref.get(sid)?;
                                let mut s = 0i32;
                                if let (Some(cs), Some(ref mcls)) = (c_short, &fm.class_name) {
                                    let ms = mcls.rsplit("::").next().unwrap_or(mcls.as_str());
                                    if ms == cs {
                                        s += 120;
                                    } else if let Some(dist) =
                                        c_bases.and_then(|bs| bs.iter().position(|b| b == ms))
                                    {
                                        s += 80 - (dist.min(5) as i32) * 10;
                                    }
                                }
                                if let Some(arity) = call_arity {
                                    if arity >= fm.min_arity && arity <= fm.params.len() {
                                        s += 100;
                                    }
                                    for (idx, at_opt) in arg_types.iter().enumerate() {
                                        if let (Some(at), Some(pt)) = (at_opt, fm.param_type_sig.get(idx)) {
                                            if param_type_matches(at, pt) {
                                                s += 25;
                                            }
                                        }
                                    }
                                }
                                Some((sid, s))
                            })
                            .collect();
                        if !scored_local.is_empty() {
                            scored_local.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
                            return Some(scored_local[0].0.clone());
                        }
                    }
                }
            }

            let cache_key = (
                caller_file.to_string(),
                callee_name.to_string(),
                qualifier.map(|s| s.to_string()),
                caller_class.map(|s| s.to_string()),
                call_arity,
                arg_types.to_vec(),
            );
            if let Some(cached) = resolve_cache.borrow().get(&cache_key) {
                return cached.clone();
            }

            let computed = (|| -> Option<String> {
                let candidates = name_to_ids.get(callee_name)?;
                let q_short = qualifier.map(|q| q.rsplit("::").next().unwrap_or(q));
                let q_bases = q_short.and_then(|qs| all_bases.get(qs));
                let c_short = caller_class.map(|c| c.rsplit("::").next().unwrap_or(c));
                let c_bases = c_short.and_then(|cs| all_bases.get(cs));

                let mut visible: Vec<&String> = candidates
                    .iter()
                    .filter(|id| {
                        let Some(fm) = func_meta_ref.get(*id) else {
                            return false;
                        };
                        if fm.is_static
                            && fm.rel_file != caller_file
                            && !fm.is_inline
                            && !is_header_rel_path(&fm.rel_file)
                        {
                            return false;
                        }
                        if let Some(q_raw) = qualifier {
                            let q = q_raw.split('<').next().unwrap_or(q_raw).trim();
                            let qs = q.rsplit("::").next().unwrap_or(q);
                            if let Some(ref cls) = fm.class_name {
                                let cls_base = cls.split('<').next().unwrap_or(cls).trim();
                                let cls_short = cls_base.rsplit("::").next().unwrap_or(cls_base);
                                let exact = cls_base == q || cls_short == qs || fm.qualified_name.starts_with(q);
                                let in_base = q_bases
                                    .map(|bs| bs.iter().any(|b| b == cls_short))
                                    .unwrap_or(false);
                                if !exact && !in_base {
                                    return false;
                                }
                            } else if !fm.qualified_name.starts_with(&format!("{}::", q)) {
                                return false;
                            }
                        }
                        true
                    })
                    .collect();

                // When unqualified bare call happens inside a C++ member function:
                // 1) Prefer methods of `caller_class` or its ancestor chain (`all_bases`).
                // 2) Otherwise only allow free/non-member functions (never cross-bind to unrelated classes!).
                if qualifier.is_none() {
                    if let Some(cs) = c_short {
                        let class_scoped: Vec<&String> = visible
                            .iter()
                            .copied()
                            .filter(|id| {
                                func_meta_ref
                                    .get(*id)
                                    .and_then(|fm| fm.class_name.as_deref())
                                    .map(|mcls| {
                                        let ms = mcls.rsplit("::").next().unwrap_or(mcls);
                                        ms == cs
                                            || c_bases
                                                .map(|bs| bs.iter().any(|b| b == ms))
                                                .unwrap_or(false)
                                    })
                                    .unwrap_or(false)
                            })
                            .collect();
                        if !class_scoped.is_empty() {
                            visible = class_scoped;
                        } else {
                            visible.retain(|id| {
                                func_meta_ref
                                    .get(*id)
                                    .map(|fm| is_free_or_matching_ctor(fm, callee_name))
                                    .unwrap_or(false)
                            });
                        }
                    } else {
                        // Unqualified call from a free function: prefer free functions (or constructors) over random class methods
                        let free_only: Vec<&String> = visible
                            .iter()
                            .copied()
                            .filter(|id| {
                                func_meta_ref
                                    .get(*id)
                                    .map(|fm| is_free_or_matching_ctor(fm, callee_name))
                                    .unwrap_or(false)
                            })
                            .collect();
                        if !free_only.is_empty() {
                            visible = free_only;
                        }
                    }
                }

                if visible.is_empty() {
                    return None;
                }
                if visible.len() == 1 {
                    return Some(visible[0].clone());
                }

                // Collect transitive #include headers of caller_file once per file (Level 2)
                let mut tcache = transitive_cache.borrow_mut();
                let included_headers = tcache
                    .entry(caller_file.to_string())
                    .or_insert_with(|| collect_transitive_headers(caller_file, &file_includes_resolved));
                let caller_using = file_using_ns.get(caller_file);

                let eff_cls_short = q_short.or(c_short);
                let eff_cls_bases = if q_short.is_some() { q_bases } else { c_bases };

                let mut scored: Vec<(&String, i32)> = visible
                    .into_iter()
                    .map(|sid| {
                        let fm = func_meta_ref.get(sid).unwrap();
                        let mut score = 0i32;

                        if let Some(arity) = call_arity {
                            if arity >= fm.min_arity && arity <= fm.params.len() {
                                score += 100;
                            }
                            for (idx, at_opt) in arg_types.iter().enumerate() {
                                if let (Some(at), Some(pt)) = (at_opt, fm.param_type_sig.get(idx)) {
                                    if param_type_matches(at, pt) {
                                        score += 25;
                                    }
                                }
                            }
                        }

                        if let Some(target_cs) = eff_cls_short {
                            if let Some(ref cls) = fm.class_name {
                                let cls_short = cls.rsplit("::").next().unwrap_or(cls.as_str());
                                if cls_short == target_cs
                                    || qualifier.map(|q| cls == q).unwrap_or(false)
                                {
                                    score += 120;
                                } else if let Some(dist) = eff_cls_bases
                                    .and_then(|bs| bs.iter().position(|b| b == cls_short))
                                {
                                    score += 80 - (dist.min(5) as i32) * 10;
                                }
                            }
                        }

                        if let (Some(uns), Some(ref fns)) = (caller_using, &fm.namespace) {
                            if uns.iter().any(|u| u == fns) {
                                score += 40;
                            }
                        }

                        if active_sources.contains(&fm.rel_file) {
                            score += 50;
                        }
                        if !fm.is_weak {
                            score += 40;
                        }
                        let cand_stem = Path::new(&fm.rel_file)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("");
                        let mut stem_bonus = 0i32;
                        let mut decl_stem_bonus = 0i32;
                        for inc_h in included_headers.iter() {
                            let h_stem = Path::new(inc_h)
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("");
                            let same_stem = !cand_stem.is_empty()
                                && h_stem.eq_ignore_ascii_case(cand_stem);
                            if same_stem || *inc_h == fm.rel_file {
                                stem_bonus = stem_bonus.max(45);
                                if let Some(decls) = header_decls.get(inc_h) {
                                    if decls.contains(callee_name) {
                                        decl_stem_bonus = 60;
                                    }
                                }
                            }
                        }
                        score += stem_bonus + decl_stem_bonus;
                        score += (dir_lcp_depth(caller_file, &fm.rel_file) as i32) * 15;
                        (sid, score)
                    })
                    .collect();

                scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
                scored.first().map(|(id, _)| (*id).clone())
            })();

            resolve_cache.borrow_mut().insert(cache_key, computed.clone());
            computed
        };

        let resolve_callee = |caller_file: &str,
                              callee_name: &str,
                              qualifier: Option<&str>,
                              caller_class: Option<&str>|
         -> Option<String> {
            resolve_callee_ctx(caller_file, callee_name, qualifier, caller_class, None, &[])
        };

        // 5. Solve callbacks & async flows across MCU / Linux Kernel / C++ / Qt
        let cb_res = solve_all_callbacks(
            summaries,
            &func_meta_ref,
            &type_map,
            &all_bases,
            &resolve_callee,
        );

        // 6. Build nodes map (including real AST stack bytes & .su calibration)
        let mut nodes: HashMap<String, SymbolNodeDto> = HashMap::new();
        let mut su_calibrated_count = 0usize;

        for (sid, f) in &func_meta {
            let (local_vars, mut stack_bytes, stack_warnings) = compute_func_stack(
                f,
                arch_bits,
                target_abi,
                domain_profile,
                &type_map,
                &const_map,
            );

            let mut stack_is_su = false;
            if let Some(exact_su) =
                crate::stack_porting::lookup_su_stack(su_stacks, &f.rel_file, &f.qualified_name, &f.name)
            {
                stack_bytes = exact_su;
                stack_is_su = true;
                su_calibrated_count += 1;
            }

            let is_isr = f.is_isr || cb_res.discovered_isr_ids.contains(sid);
            let layer = classify_layer(domain_profile, &f.rel_file, &f.name, f.is_weak, is_isr);
            let brief = synthesize_brief(f, layer, domain_profile);
            let abs_path = summaries
                .get(&f.rel_file)
                .map(|s| normalize_slash(&s.abs_path))
                .unwrap_or_else(|| normalize_slash(&model.root_dir.join(&f.rel_file)));

            let candidates = candidates_map.get(sid).cloned().unwrap_or_default();

            nodes.insert(
                sid.clone(),
                SymbolNodeDto {
                    id: sid.clone(),
                    name: f.name.clone(),
                    qualified_name: f.qualified_name.clone(),
                    signature: f.signature.clone(),
                    file: f.rel_file.clone(),
                    abs_path,
                    line_start: f.line_start,
                    line_end: f.line_end,
                    name_line: f.name_line,
                    name_col: f.name_col,
                    layer,
                    is_external: false,
                    is_static: f.is_static,
                    is_weak: f.is_weak,
                    is_callback: layer == ArchLayer::Callback,
                    is_isr,
                    has_state_machine: f.has_switch,
                    stack_bytes,
                    frame_overhead_bytes: frame_overhead(arch_bits, is_isr),
                    stack_is_su,
                    stack_is_dynamic: f.has_vla_or_alloca,
                    param_type_sig: f.param_type_sig.clone(),
                    local_vars,
                    stack_warnings,
                    reads_globals: f.reads_globals.clone(),
                    writes_globals: f.writes_globals.clone(),
                    calls_heap: !f.heap_apis.is_empty(),
                    heap_apis: f.heap_apis.clone(),
                    snippet: f.snippet.clone(),
                    brief,
                    candidates,
                    unexpanded_incoming_count: 0,
                    unexpanded_outgoing_count: 0,
                },
            );
        }

        // Insert virtual framework/IRQ trigger nodes + index pure-virtual C++ interface & Qt signal nodes
        let mut iface_nodes_by_class_method: HashMap<(String, String), Vec<String>> = HashMap::new();
        for vn in cb_res.virtual_nodes {
            let abs_path = if vn.file.is_empty() {
                String::new()
            } else {
                normalize_slash(&model.root_dir.join(&vn.file))
            };
            let is_iface_or_signal = vn.id.starts_with("virt:iface:")
                || vn.id.starts_with("virt:signal:")
                || vn.id.starts_with("virt:qt_sig:");
            if is_iface_or_signal {
                if let Some((q_part, m_name)) = vn.name.rsplit_once("::") {
                    let short_cls = q_part.rsplit("::").next().unwrap_or(q_part).to_string();
                    iface_nodes_by_class_method
                        .entry((short_cls, m_name.to_string()))
                        .or_default()
                        .push(vn.id.clone());
                }
            }
            let line = vn.line_start.max(1);
            nodes.insert(
                vn.id.clone(),
                SymbolNodeDto {
                    id: vn.id,
                    name: vn.name.clone(),
                    qualified_name: vn.name,
                    signature: vn.signature,
                    file: vn.file,
                    abs_path,
                    line_start: line,
                    line_end: line,
                    name_line: line,
                    name_col: 0,
                    layer: if is_iface_or_signal {
                        ArchLayer::Core
                    } else {
                        ArchLayer::Callback
                    },
                    is_external: !is_iface_or_signal,
                    is_static: false,
                    is_weak: false,
                    is_callback: vn.is_callback,
                    is_isr: vn.is_isr,
                    has_state_machine: false,
                    stack_bytes: 0,
                    frame_overhead_bytes: 0,
                    stack_is_su: false,
                    stack_is_dynamic: false,
                    param_type_sig: Vec::new(),
                    local_vars: Vec::new(),
                    stack_warnings: Vec::new(),
                    reads_globals: Vec::new(),
                    writes_globals: Vec::new(),
                    calls_heap: false,
                    heap_apis: Vec::new(),
                    snippet: String::new(),
                    brief: vn.brief,
                    candidates: Vec::new(),
                    unexpanded_incoming_count: 0,
                    unexpanded_outgoing_count: 0,
                },
            );
        }

        // 7. Build edges (Direct calls + external HAL/Kernel boundary nodes + solved callbacks)
        let mut edges: HashMap<String, ResolvedEdge> = HashMap::new();
        let mut outgoing: HashMap<String, Vec<String>> = HashMap::new();
        let mut incoming: HashMap<String, Vec<String>> = HashMap::new();
        let mut seen_edge_keys: HashSet<(String, String, u8)> = HashSet::new();
        let mut edge_seq = 1usize;
        let mut pending_edges: Vec<(
            String,
            String,
            EdgeKind,
            EdgeRelationType,
            Option<String>,
            Option<String>,
            Option<usize>,
            Option<String>,
            Option<String>,
            Vec<String>,
        )> = Vec::new();

        // Direct calls sorted by call_site_line
        let mut macro_calls_map: HashMap<String, Vec<String>> = HashMap::new();
        for s in summaries.values() {
            for (mname, callees) in &s.macro_call_bodies {
                let entry = macro_calls_map.entry(mname.clone()).or_default();
                for c in callees {
                    if !entry.contains(c) {
                        entry.push(c.clone());
                    }
                }
            }
        }
        let mut fn_return_types: HashMap<String, String> = HashMap::new();
        for fm in func_meta.values() {
            if let Some(ref rt) = fm.return_type {
                fn_return_types
                    .entry(fm.name.clone())
                    .or_insert_with(|| rt.clone());
            }
        }

        let mut sorted_funcs: Vec<(&String, &FuncSummary)> = func_meta.iter().collect();
        sorted_funcs.sort_by(|a, b| a.0.cmp(b.0));

        for (caller_id, f) in sorted_funcs {
            for call in &f.direct_calls {
                let Some((eff_callee, inferred_qual)) = prepare_direct_call_target(
                    call,
                    f,
                    &fn_return_types,
                    &type_map,
                    &all_bases,
                    &name_to_ids,
                ) else {
                    continue;
                };
                let eff_qual = inferred_qual.as_deref();
                let mut resolved_id = resolve_callee_ctx(
                    &f.rel_file,
                    &eff_callee,
                    eff_qual,
                    f.class_name.as_deref(),
                    Some(call.args.len()),
                    &call.arg_types,
                );
                if resolved_id.is_none() {
                    if let Some(q) = eff_qual.or(f.class_name.as_deref()) {
                        let qs = q.rsplit("::").next().unwrap_or(q);
                        if let Some(vids) =
                            iface_nodes_by_class_method.get(&(qs.to_string(), eff_callee.clone()))
                        {
                            resolved_id = vids.first().cloned();
                        } else if let Some(bases) = all_bases.get(qs) {
                            for b in bases {
                                if let Some(vids) =
                                    iface_nodes_by_class_method.get(&(b.clone(), eff_callee.clone()))
                                {
                                    resolved_id = vids.first().cloned();
                                    break;
                                }
                            }
                        }
                    }
                }
                if let Some(callee_id) = resolved_id {
                    let is_signal_target = callee_id.starts_with("virt:signal:")
                        || callee_id.starts_with("virt:qt_sig:")
                        || func_meta
                            .get(&callee_id)
                            .map(|cf| cf.is_signal)
                            .unwrap_or(false);
                    let is_wk = !is_signal_target
                        && (weak_ids.contains(&callee_id)
                            || func_meta
                                .get(&callee_id)
                                .map(|cf| cf.is_weak)
                                .unwrap_or(false));
                    pending_edges.push((
                        caller_id.clone(),
                        callee_id,
                        if call.is_emit || is_signal_target {
                            EdgeKind::AsyncCallback
                        } else if is_wk {
                            EdgeKind::WeakOverride
                        } else {
                            EdgeKind::Direct
                        },
                        if call.is_emit || is_signal_target {
                            EdgeRelationType::InvokeCb
                        } else if is_wk {
                            EdgeRelationType::WeakHook
                        } else {
                            EdgeRelationType::Call
                        },
                        if call.is_emit || is_signal_target {
                            Some(format!("emit {}", eff_callee))
                        } else if is_wk {
                            Some("__weak 回调".to_string())
                        } else {
                            None
                        },
                        None,
                        Some(call.line),
                        Some(f.rel_file.clone()),
                        Some(call.expr.clone()),
                        call.conditions.clone(),
                    ));
                } else if macro_calls_map.contains_key(&eff_callee) {
                    // Transitive macro-body call penetration (up to 3 hops): `#define A() B()` -> `#define B() low_fn()`
                    let mut mqueue: VecDeque<(String, u8)> = VecDeque::new();
                    let mut mvisited: HashSet<String> = HashSet::new();
                    mqueue.push_back((eff_callee.clone(), 0));
                    mvisited.insert(eff_callee.clone());
                    let mut expanded_targets: Vec<String> = Vec::new();
                    while let Some((cur_m, depth)) = mqueue.pop_front() {
                        if depth >= 3 {
                            continue;
                        }
                        if let Some(inner_list) = macro_calls_map.get(&cur_m) {
                            for inner in inner_list {
                                if macro_calls_map.contains_key(inner) {
                                    if mvisited.insert(inner.clone()) {
                                        mqueue.push_back((inner.clone(), depth + 1));
                                    }
                                } else {
                                    expanded_targets.push(inner.clone());
                                }
                            }
                        }
                    }
                    for inner in expanded_targets {
                        if let Some(inner_id) =
                            resolve_callee(&f.rel_file, &inner, None, f.class_name.as_deref())
                        {
                            pending_edges.push((
                                caller_id.clone(),
                                inner_id,
                                EdgeKind::Direct,
                                EdgeRelationType::Call,
                                Some(format!("via macro {}", eff_callee)),
                                Some(format!("{}:{} (macro {})", f.rel_file, call.line, eff_callee)),
                                Some(call.line),
                                Some(f.rel_file.clone()),
                                Some(call.expr.clone()),
                                call.conditions.clone(),
                            ));
                        }
                    }
                } else if let Some(proto_id) = {
                    let mut tcache = transitive_cache.borrow_mut();
                    let inc_hdrs = tcache
                        .entry(f.rel_file.clone())
                        .or_insert_with(|| collect_transitive_headers(&f.rel_file, &file_includes_resolved));
                    resolve_and_insert_header_proto(
                        &f.rel_file,
                        &eff_callee,
                        eff_qual,
                        f.class_name.as_deref(),
                        Some(call.args.len()),
                        &call.arg_types,
                        inc_hdrs,
                        &header_protos,
                        &all_bases,
                        domain_profile,
                        arch_bits,
                        &mut nodes,
                    )
                } {
                    pending_edges.push((
                        caller_id.clone(),
                        proto_id,
                        EdgeKind::Direct,
                        EdgeRelationType::Call,
                        None,
                        None,
                        Some(call.line),
                        Some(f.rel_file.clone()),
                        Some(call.expr.clone()),
                        call.conditions.clone(),
                    ));
                } else if is_boundary_external_api(&eff_callee, domain_profile) {
                    let ext_id = format!("ext_api:{}", eff_callee);
                    if !nodes.contains_key(&ext_id) {
                        nodes.insert(
                            ext_id.clone(),
                            SymbolNodeDto {
                                id: ext_id.clone(),
                                name: eff_callee.clone(),
                                qualified_name: eff_callee.clone(),
                                signature: format!("/* External Boundary */ {}(...)", eff_callee),
                                file: external_boundary_file(domain_profile, &eff_callee),
                                abs_path: String::new(),
                                line_start: 1,
                                line_end: 1,
                                name_line: 1,
                                name_col: 0,
                                layer: ArchLayer::Hal,
                                is_external: true,
                                is_static: false,
                                is_weak: false,
                                is_callback: false,
                                is_isr: false,
                                has_state_machine: false,
                                stack_bytes: if arch_bits == 64 { 32 } else { 16 },
                                frame_overhead_bytes: 16,
                                stack_is_su: false,
                                stack_is_dynamic: false,
                                param_type_sig: Vec::new(),
                                local_vars: Vec::new(),
                                stack_warnings: Vec::new(),
                                reads_globals: Vec::new(),
                                writes_globals: Vec::new(),
                                calls_heap: crate::types::is_heap_api(&eff_callee),
                                heap_apis: if crate::types::is_heap_api(&eff_callee) {
                                    vec![eff_callee.clone()]
                                } else {
                                    Vec::new()
                                },
                                snippet: format!("/* External Hardware/OS/Kernel API */\n{};", call.expr),
                                brief: format!("外部底层边界接口 {}()", eff_callee),
                                candidates: Vec::new(),
                                unexpanded_incoming_count: 0,
                                unexpanded_outgoing_count: 0,
                            },
                        );
                    }
                    pending_edges.push((
                        caller_id.clone(),
                        ext_id,
                        EdgeKind::Direct,
                        EdgeRelationType::Call,
                        None,
                        None,
                        Some(call.line),
                        Some(f.rel_file.clone()),
                        Some(call.expr.clone()),
                        call.conditions.clone(),
                    ));
                }
            }
        }

        // Add solved callback / ops / workqueue / virtual edges
        for ce in cb_res.edges {
            pending_edges.push((
                ce.source_id,
                ce.target_id,
                ce.kind,
                ce.relation_type,
                Some(ce.label),
                ce.registered_at,
                ce.call_site_line,
                ce.call_site_file,
                ce.call_site_expr,
                ce.conditions,
            ));
        }

        for (src, tgt, kind, rel_type, label, registered_at, line, file, expr, conditions) in
            pending_edges
        {
            if src == tgt || !nodes.contains_key(&src) || !nodes.contains_key(&tgt) {
                continue;
            }
            let rt_code = match rel_type {
                EdgeRelationType::Call => 0,
                EdgeRelationType::Bind => 1,
                EdgeRelationType::InvokeCb => 2,
                EdgeRelationType::WeakHook => 3,
                EdgeRelationType::VirtualCall => 4,
            };
            if !seen_edge_keys.insert((src.clone(), tgt.clone(), rt_code)) {
                continue;
            }
            let eid = format!("e_fs_{}", edge_seq);
            edge_seq += 1;
            outgoing.entry(src.clone()).or_default().push(eid.clone());
            incoming.entry(tgt.clone()).or_default().push(eid.clone());
            edges.insert(
                eid.clone(),
                ResolvedEdge {
                    id: eid,
                    source: src,
                    target: tgt,
                    kind,
                    relation_type: rel_type,
                    label,
                    registered_at,
                    call_site_line: line,
                    call_site_file: file,
                    call_site_expr: expr,
                    conditions,
                },
            );
        }

        // Sort outgoing edges strictly by call_site_line so graph layout matches code reading order!
        for eids in outgoing.values_mut() {
            eids.sort_by_key(|eid| {
                edges
                    .get(eid)
                    .and_then(|e| e.call_site_line)
                    .unwrap_or(usize::MAX)
            });
        }

        // Populate unexpanded counts on nodes
        for (sid, node) in &mut nodes {
            node.unexpanded_incoming_count = incoming.get(sid).map(|v| v.len()).unwrap_or(0);
            node.unexpanded_outgoing_count = outgoing.get(sid).map(|v| v.len()).unwrap_or(0);
        }

        // Build reverse indices for global variable read/write, type usage, and derived classes
        let mut global_writers: HashMap<String, Vec<String>> = HashMap::new();
        let mut global_readers: HashMap<String, Vec<String>> = HashMap::new();
        let mut type_users: HashMap<String, Vec<String>> = HashMap::new();
        for (sid, f) in &func_meta {
            for g in &f.writes_globals {
                global_writers.entry(g.clone()).or_default().push(sid.clone());
            }
            for g in &f.reads_globals {
                global_readers.entry(g.clone()).or_default().push(sid.clone());
            }
            let mut used_t: HashSet<String> = HashSet::new();
            for p in &f.params {
                if let Some(ref tn) = p.type_name {
                    if type_map.contains_key(tn) {
                        used_t.insert(tn.clone());
                    }
                }
            }
            for l in &f.local_decls {
                if type_map.contains_key(&l.base_type) {
                    used_t.insert(l.base_type.clone());
                }
            }
            if let Some(ref cls) = f.class_name {
                let short_cls = cls.rsplit("::").next().unwrap_or(cls).to_string();
                if type_map.contains_key(&short_cls) {
                    used_t.insert(short_cls);
                }
            }
            for tn in used_t {
                type_users.entry(tn).or_default().push(sid.clone());
            }
        }
        let mut derived_classes_map: HashMap<String, Vec<String>> = HashMap::new();
        for (cls, bases) in &all_bases {
            for b in bases {
                derived_classes_map.entry(b.clone()).or_default().push(cls.clone());
            }
        }
        for list in derived_classes_map.values_mut() {
            list.sort();
            list.dedup();
        }

        let mut graph = Self {
            domain_profile,
            arch_bits,
            target_abi,
            root_dir: model.root_dir.clone(),
            nodes,
            func_meta,
            edges,
            outgoing,
            incoming,
            file_to_symbols,
            file_includes_resolved,
            indexed_files,
            type_map,
            const_map,
            globals_by_name,
            var_types,
            rtos_task_stacks: cb_res.rtos_task_stacks,
            su_calibrated_count,
            entries: Vec::new(),
            name_to_ids,
            tu_name_lookup,
            weak_ids,
            active_sources,
            header_decls,
            header_protos,
            fn_return_types,
            all_bases,
            file_using_ns,
            global_writers,
            global_readers,
            type_users,
            derived_classes_map,
            iface_nodes_by_class_method,
            macro_names,
            next_edge_seq: edge_seq,
        };

        graph.entries = graph.discover_entries(summaries);
        graph
    }

    /// Fast-path single-file incremental graph patch for `.c/.cpp` body edits whose global
    /// interface (exported symbols, types, macros, globals, includes, and callback bindings)
    /// did not change. Returns `true` when patched in-place (`O(functions in 1 file)`), or
    /// `false` if a full `SymbolGraph::build` is required.
    pub fn try_patch_single_file(
        &mut self,
        rel_file: &str,
        old_sum: &FileSymbolSummary,
        new_sum: &FileSymbolSummary,
        su_stacks: &HashMap<String, u32>,
        all_summaries: &HashMap<String, FileSymbolSummary>,
    ) -> bool {
        if old_sum.is_header || new_sum.is_header {
            return false;
        }
        if old_sum.includes != new_sum.includes
            || old_sum.using_namespaces != new_sum.using_namespaces
            || old_sum.const_macros != new_sum.const_macros
            || old_sum.macro_call_bodies != new_sum.macro_call_bodies
            || old_sum.type_defs != new_sum.type_defs
            || old_sum.globals != new_sum.globals
            || old_sum.declarations != new_sum.declarations
            || old_sum.top_level_macros != new_sum.top_level_macros
        {
            return false;
        }
        // If any call in the edited file targets a known macro wrapper or Qt emit signal,
        // fall back to full graph build so macro-penetration and virtual signal edges are never lost.
        let has_macro_or_virt_call = new_sum.functions.iter().any(|f| {
            f.direct_calls
                .iter()
                .any(|c| c.is_emit || self.macro_names.contains(&c.callee))
        });
        if has_macro_or_virt_call {
            return false;
        }
        let _ = all_summaries;

        fn build_fn_map<'a>(
            rel_file: &str,
            funcs: &'a [FuncSummary],
            is_cpp: bool,
        ) -> HashMap<String, &'a FuncSummary> {
            let mut map = HashMap::with_capacity(funcs.len());
            for f in funcs {
                let sid = make_symbol_id(
                    rel_file,
                    &f.name,
                    &f.qualified_name,
                    f.is_static,
                    f.class_name.as_deref(),
                    &f.param_type_sig,
                    f.is_const_method,
                    is_cpp,
                );
                map.insert(sid, f);
            }
            map
        }

        let old_fns = build_fn_map(rel_file, &old_sum.functions, old_sum.is_cpp);
        let new_fns = build_fn_map(rel_file, &new_sum.functions, new_sum.is_cpp);
        if old_fns.len() != new_fns.len() {
            return false;
        }

        for (sid, old_f) in &old_fns {
            let Some(new_f) = new_fns.get(sid) else {
                return false;
            };
            if !self.nodes.contains_key(sid) {
                return false;
            }
            if old_f.name != new_f.name
                || old_f.qualified_name != new_f.qualified_name
                || old_f.class_name != new_f.class_name
                || old_f.return_type != new_f.return_type
                || old_f.is_static != new_f.is_static
                || old_f.is_weak != new_f.is_weak
                || old_f.is_isr != new_f.is_isr
                || old_f.is_virtual != new_f.is_virtual
                || old_f.is_override != new_f.is_override
                || old_f.is_final != new_f.is_final
                || old_f.is_const_method != new_f.is_const_method
                || old_f.is_signal != new_f.is_signal
                || old_f.is_slot != new_f.is_slot
                || old_f.param_type_sig != new_f.param_type_sig
                || old_f.initcall_kind != new_f.initcall_kind
                || old_f.params != new_f.params
                || extract_callback_relevant_indirect_calls(&old_f.indirect_calls, &self.type_map)
                    != extract_callback_relevant_indirect_calls(&new_f.indirect_calls, &self.type_map)
                || old_f.slot_writes != new_f.slot_writes
                || old_f.slot_copies != new_f.slot_copies
                || old_f.param_forwards != new_f.param_forwards
                || old_f.direct_calls.iter().any(|c| c.is_emit)
                || new_f.direct_calls.iter().any(|c| c.is_emit)
            {
                return false;
            }
            if extract_callback_relevant_calls(&old_f.direct_calls, &self.name_to_ids)
                != extract_callback_relevant_calls(&new_f.direct_calls, &self.name_to_ids)
            {
                return false;
            }
        }

        // Snapshot old direct-call targets so we know whether `entries` reachability changed
        let mut old_direct_targets: HashSet<(String, String)> = HashSet::new();
        let mut new_direct_targets: HashSet<(String, String)> = HashSet::new();

        // Precompute transitive headers once for `rel_file`
        self.indexed_files.insert(rel_file.to_string());
        let included_headers = collect_transitive_headers(rel_file, &self.file_includes_resolved);
        let abs_path_str = normalize_slash(&new_sum.abs_path);

        // 1. Update `func_meta` and `nodes` for this file
        let mut sorted_sids: Vec<String> = new_fns.keys().cloned().collect();
        sorted_sids.sort();

        for sid in &sorted_sids {
            let f = new_fns[sid];
            let mut merged_f = f.clone();
            // Preserve header/base-class backfilled C++/Qt attributes
            if let Some(prev_f) = self.func_meta.get(sid) {
                merged_f.is_virtual |= prev_f.is_virtual;
                merged_f.is_override |= prev_f.is_override;
                merged_f.is_final |= prev_f.is_final;
                merged_f.is_signal |= prev_f.is_signal;
                merged_f.is_slot |= prev_f.is_slot;
                // Update global_readers / global_writers indexes incrementally
                for old_r in &prev_f.reads_globals {
                    if let Some(list) = self.global_readers.get_mut(old_r) {
                        list.retain(|x| x != sid);
                    }
                }
                for old_w in &prev_f.writes_globals {
                    if let Some(list) = self.global_writers.get_mut(old_w) {
                        list.retain(|x| x != sid);
                    }
                }
                for old_l in &prev_f.local_decls {
                    if let Some(list) = self.type_users.get_mut(&old_l.base_type) {
                        list.retain(|x| x != sid);
                    }
                }
            }
            for new_r in &merged_f.reads_globals {
                let list = self.global_readers.entry(new_r.clone()).or_default();
                if !list.contains(sid) {
                    list.push(sid.clone());
                }
            }
            for new_w in &merged_f.writes_globals {
                let list = self.global_writers.entry(new_w.clone()).or_default();
                if !list.contains(sid) {
                    list.push(sid.clone());
                }
            }
            for new_l in &merged_f.local_decls {
                if self.type_map.contains_key(&new_l.base_type) {
                    let list = self.type_users.entry(new_l.base_type.clone()).or_default();
                    if !list.contains(sid) {
                        list.push(sid.clone());
                    }
                }
            }
            for new_p in &merged_f.params {
                if let Some(ref tn) = new_p.type_name {
                    if self.type_map.contains_key(tn) {
                        let list = self.type_users.entry(tn.clone()).or_default();
                        if !list.contains(sid) {
                            list.push(sid.clone());
                        }
                    }
                }
            }
            if let Some(ref cls) = merged_f.class_name {
                let short_cls = cls.rsplit("::").next().unwrap_or(cls).to_string();
                if self.type_map.contains_key(&short_cls) {
                    let list = self.type_users.entry(short_cls).or_default();
                    if !list.contains(sid) {
                        list.push(sid.clone());
                    }
                }
            }
            self.func_meta.insert(sid.clone(), merged_f);

            let (local_vars, mut stack_bytes, stack_warnings) = compute_func_stack(
                f,
                self.arch_bits,
                self.target_abi,
                self.domain_profile,
                &self.type_map,
                &self.const_map,
            );
            let mut stack_is_su = false;
            if let Some(exact_su) =
                crate::stack_porting::lookup_su_stack(su_stacks, &f.rel_file, &f.qualified_name, &f.name)
            {
                stack_bytes = exact_su;
                stack_is_su = true;
            }

            if let Some(node) = self.nodes.get_mut(sid) {
                let is_isr = node.is_isr || f.is_isr;
                let layer =
                    classify_layer(self.domain_profile, &f.rel_file, &f.name, f.is_weak, is_isr);
                let brief = synthesize_brief(f, layer, self.domain_profile);
                node.signature = f.signature.clone();
                node.abs_path = abs_path_str.clone();
                node.line_start = f.line_start;
                node.line_end = f.line_end;
                node.name_line = f.name_line;
                node.name_col = f.name_col;
                node.layer = layer;
                node.is_callback = layer == ArchLayer::Callback;
                node.is_isr = is_isr;
                node.has_state_machine = f.has_switch;
                node.stack_bytes = stack_bytes;
                node.frame_overhead_bytes = frame_overhead(self.arch_bits, is_isr);
                node.stack_is_su = stack_is_su;
                node.stack_is_dynamic = f.has_vla_or_alloca;
                node.param_type_sig = f.param_type_sig.clone();
                node.local_vars = local_vars;
                node.stack_warnings = stack_warnings;
                node.reads_globals = f.reads_globals.clone();
                node.writes_globals = f.writes_globals.clone();
                node.calls_heap = !f.heap_apis.is_empty();
                node.heap_apis = f.heap_apis.clone();
                node.snippet = f.snippet.clone();
                node.brief = brief;
            }
        }

        // 2. Remove existing Direct/WeakHook outgoing edges for functions in this file
        let mut touched_targets: HashSet<String> = HashSet::new();
        for sid in &sorted_sids {
            let mut kept_eids: Vec<String> = Vec::new();
            let mut removed_eids: Vec<String> = Vec::new();
            if let Some(out_list) = self.outgoing.get(sid) {
                for eid in out_list {
                    if let Some(edge) = self.edges.get(eid) {
                        if matches!(
                            edge.relation_type,
                            EdgeRelationType::Call | EdgeRelationType::WeakHook
                        ) {
                            old_direct_targets.insert((sid.clone(), edge.target.clone()));
                            removed_eids.push(eid.clone());
                        } else {
                            kept_eids.push(eid.clone());
                        }
                    }
                }
            }
            for eid in removed_eids {
                if let Some(edge) = self.edges.remove(&eid) {
                    if let Some(inc_list) = self.incoming.get_mut(&edge.target) {
                        inc_list.retain(|x| x != &eid);
                    }
                    touched_targets.insert(edge.target);
                }
            }
            if kept_eids.is_empty() {
                self.outgoing.remove(sid);
            } else {
                self.outgoing.insert(sid.clone(), kept_eids);
            }
        }

        // 3. Re-resolve direct calls for functions in this file and insert updated edges
        for sid in &sorted_sids {
            let f = new_fns[sid];
            let mut seen_edge_keys: HashSet<(String, u8)> = HashSet::new();
            if let Some(existing) = self.outgoing.get(sid) {
                for eid in existing {
                    if let Some(e) = self.edges.get(eid) {
                        seen_edge_keys.insert((e.target.clone(), edge_relation_code(e.relation_type)));
                    }
                }
            }

            for call in &f.direct_calls {
                let Some((eff_callee, inferred_qual)) = prepare_direct_call_target(
                    call,
                    f,
                    &self.fn_return_types,
                    &self.type_map,
                    &self.all_bases,
                    &self.name_to_ids,
                ) else {
                    continue;
                };
                let eff_qual = inferred_qual.as_deref();
                let mut resolved_id = self.resolve_callee_with_headers(
                    &f.rel_file,
                    &eff_callee,
                    eff_qual,
                    f.class_name.as_deref(),
                    Some(call.args.len()),
                    &call.arg_types,
                    &included_headers,
                );
                if resolved_id.is_none() {
                    if let Some(q) = eff_qual.or(f.class_name.as_deref()) {
                        let qs = q.rsplit("::").next().unwrap_or(q);
                        if let Some(vids) = self
                            .iface_nodes_by_class_method
                            .get(&(qs.to_string(), eff_callee.clone()))
                        {
                            resolved_id = vids.first().cloned();
                        } else if let Some(bases) = self.all_bases.get(qs) {
                            for b in bases {
                                if let Some(vids) = self
                                    .iface_nodes_by_class_method
                                    .get(&(b.clone(), eff_callee.clone()))
                                {
                                    resolved_id = vids.first().cloned();
                                    break;
                                }
                            }
                        }
                    }
                }
                if let Some(callee_id) = resolved_id {
                    if callee_id == *sid || !self.nodes.contains_key(&callee_id) {
                        continue;
                    }
                    let is_wk = self.weak_ids.contains(&callee_id)
                        || self
                            .func_meta
                            .get(&callee_id)
                            .map(|cf| cf.is_weak)
                            .unwrap_or(false);
                    let rel_type = if is_wk {
                        EdgeRelationType::WeakHook
                    } else {
                        EdgeRelationType::Call
                    };
                    if !seen_edge_keys.insert((callee_id.clone(), edge_relation_code(rel_type))) {
                        continue;
                    }
                    let eid = format!("e_fs_{}", self.next_edge_seq);
                    self.next_edge_seq += 1;
                    self.outgoing.entry(sid.clone()).or_default().push(eid.clone());
                    self.incoming
                        .entry(callee_id.clone())
                        .or_default()
                        .push(eid.clone());
                    new_direct_targets.insert((sid.clone(), callee_id.clone()));
                    touched_targets.insert(callee_id.clone());
                    self.edges.insert(
                        eid.clone(),
                        ResolvedEdge {
                            id: eid,
                            source: sid.clone(),
                            target: callee_id,
                            kind: if is_wk {
                                EdgeKind::WeakOverride
                            } else {
                                EdgeKind::Direct
                            },
                            relation_type: rel_type,
                            label: if is_wk {
                                Some("__weak 回调".to_string())
                            } else {
                                None
                            },
                            registered_at: None,
                            call_site_line: Some(call.line),
                            call_site_file: Some(f.rel_file.clone()),
                            call_site_expr: Some(call.expr.clone()),
                            conditions: call.conditions.clone(),
                        },
                    );
                } else if let Some(proto_id) = resolve_and_insert_header_proto(
                    &f.rel_file,
                    &eff_callee,
                    eff_qual,
                    f.class_name.as_deref(),
                    Some(call.args.len()),
                    &call.arg_types,
                    &included_headers,
                    &self.header_protos,
                    &self.all_bases,
                    self.domain_profile,
                    self.arch_bits,
                    &mut self.nodes,
                ) {
                    if !seen_edge_keys.insert((proto_id.clone(), edge_relation_code(EdgeRelationType::Call))) {
                        continue;
                    }
                    let eid = format!("e_fs_{}", self.next_edge_seq);
                    self.next_edge_seq += 1;
                    self.outgoing.entry(sid.clone()).or_default().push(eid.clone());
                    self.incoming
                        .entry(proto_id.clone())
                        .or_default()
                        .push(eid.clone());
                    new_direct_targets.insert((sid.clone(), proto_id.clone()));
                    touched_targets.insert(proto_id.clone());
                    self.edges.insert(
                        eid.clone(),
                        ResolvedEdge {
                            id: eid,
                            source: sid.clone(),
                            target: proto_id,
                            kind: EdgeKind::Direct,
                            relation_type: EdgeRelationType::Call,
                            label: None,
                            registered_at: None,
                            call_site_line: Some(call.line),
                            call_site_file: Some(f.rel_file.clone()),
                            call_site_expr: Some(call.expr.clone()),
                            conditions: call.conditions.clone(),
                        },
                    );
                } else if is_boundary_external_api(&eff_callee, self.domain_profile) {
                    let ext_id = format!("ext_api:{}", eff_callee);
                    if !seen_edge_keys.insert((ext_id.clone(), edge_relation_code(EdgeRelationType::Call))) {
                        continue;
                    }
                    if !self.nodes.contains_key(&ext_id) {
                        self.nodes.insert(
                            ext_id.clone(),
                            SymbolNodeDto {
                                id: ext_id.clone(),
                                name: eff_callee.clone(),
                                qualified_name: eff_callee.clone(),
                                signature: format!("/* External Boundary */ {}(...)", eff_callee),
                                file: external_boundary_file(self.domain_profile, &eff_callee),
                                abs_path: String::new(),
                                line_start: 1,
                                line_end: 1,
                                name_line: 1,
                                name_col: 0,
                                layer: ArchLayer::Hal,
                                is_external: true,
                                is_static: false,
                                is_weak: false,
                                is_callback: false,
                                is_isr: false,
                                has_state_machine: false,
                                stack_bytes: if self.arch_bits == 64 { 32 } else { 16 },
                                frame_overhead_bytes: 16,
                                stack_is_su: false,
                                stack_is_dynamic: false,
                                param_type_sig: Vec::new(),
                                local_vars: Vec::new(),
                                stack_warnings: Vec::new(),
                                reads_globals: Vec::new(),
                                writes_globals: Vec::new(),
                                calls_heap: crate::types::is_heap_api(&eff_callee),
                                heap_apis: if crate::types::is_heap_api(&eff_callee) {
                                    vec![eff_callee.clone()]
                                } else {
                                    Vec::new()
                                },
                                snippet: format!("/* External Hardware/OS/Kernel API */\n{};", call.expr),
                                brief: format!("外部底层边界接口 {}()", eff_callee),
                                candidates: Vec::new(),
                                unexpanded_incoming_count: 0,
                                unexpanded_outgoing_count: 0,
                            },
                        );
                    }
                    let eid = format!("e_fs_{}", self.next_edge_seq);
                    self.next_edge_seq += 1;
                    self.outgoing.entry(sid.clone()).or_default().push(eid.clone());
                    self.incoming
                        .entry(ext_id.clone())
                        .or_default()
                        .push(eid.clone());
                    new_direct_targets.insert((sid.clone(), ext_id.clone()));
                    touched_targets.insert(ext_id.clone());
                    self.edges.insert(
                        eid.clone(),
                        ResolvedEdge {
                            id: eid,
                            source: sid.clone(),
                            target: ext_id,
                            kind: EdgeKind::Direct,
                            relation_type: EdgeRelationType::Call,
                            label: None,
                            registered_at: None,
                            call_site_line: Some(call.line),
                            call_site_file: Some(f.rel_file.clone()),
                            call_site_expr: Some(call.expr.clone()),
                            conditions: call.conditions.clone(),
                        },
                    );
                }
            }

            if let Some(eids) = self.outgoing.get_mut(sid) {
                eids.sort_by_key(|eid| {
                    self.edges
                        .get(eid)
                        .and_then(|e| e.call_site_line)
                        .unwrap_or(usize::MAX)
                });
            }
            if let Some(node) = self.nodes.get_mut(sid) {
                node.unexpanded_outgoing_count =
                    self.outgoing.get(sid).map(|v| v.len()).unwrap_or(0);
            }
        }

        // 4. Refresh unexpanded_incoming_count & prune now-orphan external/header-proto nodes
        for tid in touched_targets {
            let inc_len = self.incoming.get(&tid).map(|v| v.len()).unwrap_or(0);
            let is_prunable_ext = tid.starts_with("ext_api:")
                || (self
                    .nodes
                    .get(&tid)
                    .map(|n| n.is_external)
                    .unwrap_or(false)
                    && !tid.starts_with("virt:")
                    && !self.func_meta.contains_key(&tid));
            if inc_len == 0 && is_prunable_ext {
                self.incoming.remove(&tid);
                self.nodes.remove(&tid);
            } else if let Some(node) = self.nodes.get_mut(&tid) {
                node.unexpanded_incoming_count = inc_len;
            }
        }

        // 5. Refresh feature entries if call-graph topology changed; otherwise keep line/summary fresh
        if old_direct_targets != new_direct_targets {
            self.entries = self.discover_entries(all_summaries);
        } else {
            for entry in &mut self.entries {
                if let Some(node) = self.nodes.get(&entry.entry_node_id) {
                    entry.line_start = node.line_start;
                    entry.summary = node.brief.clone();
                }
            }
        }

        true
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_callee_with_headers(
        &self,
        caller_file: &str,
        callee_name: &str,
        qualifier: Option<&str>,
        caller_class: Option<&str>,
        call_arity: Option<usize>,
        arg_types: &[Option<String>],
        included_headers: &HashSet<String>,
    ) -> Option<String> {
        if qualifier.is_none() {
            if let Some(local_sids) = self
                .tu_name_lookup
                .get(&(caller_file.to_string(), callee_name.to_string()))
            {
                let scoped: Vec<&String> = if let Some(c_cls) = caller_class {
                    let c_short = c_cls.rsplit("::").next().unwrap_or(c_cls);
                    let c_bases = self.all_bases.get(c_short);
                    let same_or_base: Vec<&String> = local_sids
                        .iter()
                        .filter(|sid| {
                            self.func_meta
                                .get(*sid)
                                .and_then(|fm| fm.class_name.as_deref())
                                .map(|mcls| {
                                    let ms = mcls.rsplit("::").next().unwrap_or(mcls);
                                    ms == c_short
                                        || c_bases
                                            .map(|bs| bs.iter().any(|b| b == ms))
                                            .unwrap_or(false)
                                })
                                .unwrap_or(false)
                        })
                        .collect();
                    if !same_or_base.is_empty() {
                        same_or_base
                    } else {
                        Vec::new()
                    }
                } else {
                    local_sids
                        .iter()
                        .filter(|sid| {
                            self.func_meta
                                .get(*sid)
                                .map(|fm| is_free_or_matching_ctor(fm, callee_name))
                                .unwrap_or(false)
                        })
                        .collect()
                };
                if scoped.len() == 1 {
                    return Some(scoped[0].clone());
                }
                if scoped.len() > 1 {
                    let c_short = caller_class.map(|c| c.rsplit("::").next().unwrap_or(c));
                    let c_bases = c_short.and_then(|cs| self.all_bases.get(cs));
                    let mut scored_local: Vec<(&String, i32)> = scoped
                        .into_iter()
                        .filter_map(|sid| {
                            let fm = self.func_meta.get(sid)?;
                            let mut s = 0i32;
                            if let (Some(cs), Some(ref mcls)) = (c_short, &fm.class_name) {
                                let ms = mcls.rsplit("::").next().unwrap_or(mcls.as_str());
                                if ms == cs {
                                    s += 120;
                                } else if let Some(dist) =
                                    c_bases.and_then(|bs| bs.iter().position(|b| b == ms))
                                {
                                    s += 80 - (dist.min(5) as i32) * 10;
                                }
                            }
                            if let Some(arity) = call_arity {
                                if arity >= fm.min_arity && arity <= fm.params.len() {
                                    s += 100;
                                }
                                for (idx, at_opt) in arg_types.iter().enumerate() {
                                    if let (Some(at), Some(pt)) = (at_opt, fm.param_type_sig.get(idx)) {
                                        if param_type_matches(at, pt) {
                                            s += 25;
                                        }
                                    }
                                }
                            }
                            Some((sid, s))
                        })
                        .collect();
                    if !scored_local.is_empty() {
                        scored_local.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
                        return Some(scored_local[0].0.clone());
                    }
                }
            }
        }
        let candidates = self.name_to_ids.get(callee_name)?;
        let q_short = qualifier.map(|q| q.rsplit("::").next().unwrap_or(q));
        let q_bases = q_short.and_then(|qs| self.all_bases.get(qs));
        let c_short = caller_class.map(|c| c.rsplit("::").next().unwrap_or(c));
        let c_bases = c_short.and_then(|cs| self.all_bases.get(cs));
        let mut visible: Vec<&String> = candidates
            .iter()
            .filter(|id| {
                let Some(fm) = self.func_meta.get(*id) else {
                    return false;
                };
                if fm.is_static
                    && fm.rel_file != caller_file
                    && !fm.is_inline
                    && !is_header_rel_path(&fm.rel_file)
                {
                    return false;
                }
                if let Some(q_raw) = qualifier {
                    let q = q_raw.split('<').next().unwrap_or(q_raw).trim();
                    let qs = q.rsplit("::").next().unwrap_or(q);
                    if let Some(ref cls) = fm.class_name {
                        let cls_base = cls.split('<').next().unwrap_or(cls).trim();
                        let cls_short = cls_base.rsplit("::").next().unwrap_or(cls_base);
                        let exact = cls_base == q || cls_short == qs || fm.qualified_name.starts_with(q);
                        let in_base = q_bases
                            .map(|bs| bs.iter().any(|b| b == cls_short))
                            .unwrap_or(false);
                        if !exact && !in_base {
                            return false;
                        }
                    } else if !fm.qualified_name.starts_with(&format!("{}::", q)) {
                        return false;
                    }
                }
                true
            })
            .collect();

        if qualifier.is_none() {
            if let Some(cs) = c_short {
                let class_scoped: Vec<&String> = visible
                    .iter()
                    .copied()
                    .filter(|id| {
                        self.func_meta
                            .get(*id)
                            .and_then(|fm| fm.class_name.as_deref())
                            .map(|mcls| {
                                let ms = mcls.rsplit("::").next().unwrap_or(mcls);
                                ms == cs
                                    || c_bases
                                        .map(|bs| bs.iter().any(|b| b == ms))
                                        .unwrap_or(false)
                            })
                            .unwrap_or(false)
                    })
                    .collect();
                if !class_scoped.is_empty() {
                    visible = class_scoped;
                } else {
                    visible.retain(|id| {
                        self.func_meta
                            .get(*id)
                            .map(|fm| is_free_or_matching_ctor(fm, callee_name))
                            .unwrap_or(false)
                    });
                }
            } else {
                // Unqualified call from a free function: prefer free functions (or constructors) over random class methods
                let free_only: Vec<&String> = visible
                    .iter()
                    .copied()
                    .filter(|id| {
                        self.func_meta
                            .get(*id)
                            .map(|fm| is_free_or_matching_ctor(fm, callee_name))
                            .unwrap_or(false)
                    })
                    .collect();
                if !free_only.is_empty() {
                    visible = free_only;
                }
            }
        }

        if visible.is_empty() {
            return None;
        }
        if visible.len() == 1 {
            return Some(visible[0].clone());
        }

        let caller_using = self.file_using_ns.get(caller_file);
        let eff_cls_short = q_short.or(c_short);
        let eff_cls_bases = if q_short.is_some() { q_bases } else { c_bases };
        let mut scored: Vec<(&String, i32)> = visible
            .into_iter()
            .map(|sid| {
                let fm = self.func_meta.get(sid).unwrap();
                let mut score = 0i32;

                if let Some(arity) = call_arity {
                    if arity >= fm.min_arity && arity <= fm.params.len() {
                        score += 100;
                    }
                    for (idx, at_opt) in arg_types.iter().enumerate() {
                        if let (Some(at), Some(pt)) = (at_opt, fm.param_type_sig.get(idx)) {
                            if param_type_matches(at, pt) {
                                score += 25;
                            }
                        }
                    }
                }

                if let Some(target_cs) = eff_cls_short {
                    if let Some(ref cls) = fm.class_name {
                        let cls_short = cls.rsplit("::").next().unwrap_or(cls.as_str());
                        if cls_short == target_cs
                            || qualifier.map(|q| cls == q).unwrap_or(false)
                        {
                            score += 120;
                        } else if let Some(dist) = eff_cls_bases
                            .and_then(|bs| bs.iter().position(|b| b == cls_short))
                        {
                            score += 80 - (dist.min(5) as i32) * 10;
                        }
                    }
                }

                if let (Some(uns), Some(ref fns)) = (caller_using, &fm.namespace) {
                    if uns.iter().any(|u| u == fns) {
                        score += 40;
                    }
                }
                if self.active_sources.contains(&fm.rel_file) {
                    score += 50;
                }
                if !fm.is_weak {
                    score += 40;
                }
                let cand_stem = Path::new(&fm.rel_file)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                let mut stem_bonus = 0i32;
                let mut decl_stem_bonus = 0i32;
                for inc_h in included_headers.iter() {
                    let h_stem = Path::new(inc_h)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    let same_stem =
                        !cand_stem.is_empty() && h_stem.eq_ignore_ascii_case(cand_stem);
                    if same_stem || *inc_h == fm.rel_file {
                        stem_bonus = stem_bonus.max(45);
                        if let Some(decls) = self.header_decls.get(inc_h) {
                            if decls.contains(callee_name) {
                                decl_stem_bonus = 60;
                            }
                        }
                    }
                }
                score += stem_bonus + decl_stem_bonus;
                score += (dir_lcp_depth(caller_file, &fm.rel_file) as i32) * 15;
                (sid, score)
            })
            .collect();

        scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        scored.first().map(|(id, _)| (*id).clone())
    }

    fn to_symbol_ref(&self, sid: &str) -> Option<SymbolRefDto> {
        let n = self.nodes.get(sid)?;
        Some(SymbolRefDto {
            id: n.id.clone(),
            name: n.name.clone(),
            qualified_name: n.qualified_name.clone(),
            file: n.file.clone(),
            abs_path: n.abs_path.clone(),
            line_start: n.line_start,
            is_isr: n.is_isr,
            is_callback: n.is_callback,
            layer: n.layer,
            access_lines: Vec::new(),
        })
    }

    pub fn inspect_global_var(&self, name: &str) -> Option<GlobalVarInspectionDto> {
        let clean_name = name.trim().trim_start_matches("::");
        if clean_name.is_empty() {
            return None;
        }
        let g = self.globals_by_name.get(clean_name).or_else(|| {
            clean_name
                .rsplit_once("::")
                .and_then(|(_, bare)| self.globals_by_name.get(bare.trim()))
        })?;
        let g_key = g.name.as_str();
        let mut vis = HashSet::new();
        let elem_sz = sizeof_c_type_with_consts(
            &g.base_type,
            g.is_ptr,
            self.arch_bits,
            self.target_abi,
            &self.type_map,
            &self.const_map,
            &mut vis,
        );
        let count: u32 = g
            .array_dims
            .iter()
            .map(|d| eval_const_expr(d, &self.const_map).unwrap_or(1).max(1) as u32)
            .product::<u32>()
            .max(1);
        let bytes = elem_sz.saturating_mul(count);

        let lookup_keys: Vec<&str> = if clean_name != g_key {
            vec![g_key, clean_name]
        } else {
            vec![g_key]
        };

        let mut writers: Vec<SymbolRefDto> = Vec::new();
        for lk in &lookup_keys {
            if let Some(ids) = self.global_writers.get(*lk) {
                for id in ids {
                    let Some(mut r) = self.to_symbol_ref(id) else {
                        continue;
                    };
                    if g.is_static && r.file != g.rel_file {
                        continue;
                    }
                    if let Some(fm) = self.func_meta.get(id) {
                        if let Some(lines) = fm
                            .global_write_lines
                            .get(g_key)
                            .or_else(|| fm.global_write_lines.get(*lk))
                        {
                            r.access_lines = lines.clone();
                        }
                    }
                    writers.push(r);
                }
            }
        }
        writers.sort_by(|a, b| a.name.cmp(&b.name));
        writers.dedup_by(|a, b| a.id == b.id);

        let mut readers: Vec<SymbolRefDto> = Vec::new();
        for lk in &lookup_keys {
            if let Some(ids) = self.global_readers.get(*lk) {
                for id in ids {
                    let Some(mut r) = self.to_symbol_ref(id) else {
                        continue;
                    };
                    if g.is_static && r.file != g.rel_file {
                        continue;
                    }
                    if let Some(fm) = self.func_meta.get(id) {
                        if let Some(lines) = fm
                            .global_read_lines
                            .get(g_key)
                            .or_else(|| fm.global_read_lines.get(*lk))
                        {
                            r.access_lines = lines.clone();
                        }
                    }
                    readers.push(r);
                }
            }
        }
        readers.sort_by(|a, b| a.name.cmp(&b.name));
        readers.dedup_by(|a, b| a.id == b.id);

        let is_atomic_type = g.type_str.contains("atomic")
            || g.type_str.contains("_Atomic")
            || g.base_type.starts_with("atomic_");
        let isr_writer = writers.iter().find(|w| w.is_isr || w.is_callback);
        let normal_writer = writers.iter().find(|w| !w.is_isr && !w.is_callback);
        let isr_reader = readers.iter().find(|r| r.is_isr || r.is_callback);
        let normal_reader = readers.iter().find(|r| !r.is_isr && !r.is_callback);

        let (has_cross_context_race, race_summary) = if is_atomic_type {
            (false, None)
        } else if let (Some(iw), Some(nr)) = (isr_writer, normal_reader) {
            (
                true,
                Some(format!(
                    "中断/回调 {}() 写入，主线程/任务 {}() 读取，建议确认 volatile / 临界区保护",
                    iw.name, nr.name
                )),
            )
        } else if let (Some(nw), Some(ir)) = (normal_writer, isr_reader) {
            (
                true,
                Some(format!(
                    "主线程/任务 {}() 写入，中断/回调 {}() 读取，存在跨上下文并发访问风险",
                    nw.name, ir.name
                )),
            )
        } else if let (Some(iw), Some(nw)) = (isr_writer, normal_writer) {
            (
                true,
                Some(format!(
                    "中断/回调 {}() 与 {}() 同时写入，存在竞态写覆盖风险",
                    iw.name, nw.name
                )),
            )
        } else if writers.len() >= 2 && writers.iter().any(|w| w.file != writers[0].file) {
            (
                true,
                Some(format!(
                    "跨模块多处写入（{}() / {}() 等 {} 处），多线程/任务场景请确认互斥锁保护",
                    writers[0].name,
                    writers[1].name,
                    writers.len()
                )),
            )
        } else {
            (false, None)
        };

        let abs_path = normalize_slash(&self.root_dir.join(&g.rel_file));
        Some(GlobalVarInspectionDto {
            name: g.name.clone(),
            type_str: g.type_str.clone(),
            bytes,
            file: g.rel_file.clone(),
            abs_path,
            line: g.line,
            is_static: g.is_static,
            writers,
            readers,
            has_cross_context_race,
            race_summary,
        })
    }

    pub fn inspect_type_layout(&self, name: &str) -> Option<TypeLayoutDto> {
        self.inspect_type_layout_with_arch(name, None)
    }

    pub fn inspect_type_layout_with_arch(
        &self,
        name: &str,
        arch_bits_override: Option<u8>,
    ) -> Option<TypeLayoutDto> {
        let bits = arch_bits_override.unwrap_or(self.arch_bits);
        let abi = if let Some(b) = arch_bits_override {
            TargetAbi::infer(b, CompilerFlavor::Unknown, self.domain_profile)
        } else {
            self.target_abi
        };
        let mut layout =
            compute_struct_layout_with_abi(name, bits, abi, &self.type_map, &self.const_map)?;
        if !layout.file.is_empty() {
            layout.abs_path = normalize_slash(&self.root_dir.join(&layout.file));
        }
        let short_t = layout.name.rsplit("::").next().unwrap_or(&layout.name).to_string();
        if let Some(derived) = self
            .derived_classes_map
            .get(&layout.name)
            .or_else(|| self.derived_classes_map.get(&short_t))
        {
            layout.derived_classes = derived.clone();
        }
        if let Some(uids) = self
            .type_users
            .get(&layout.name)
            .or_else(|| self.type_users.get(&short_t))
        {
            let mut users: Vec<SymbolRefDto> = uids
                .iter()
                .filter_map(|id| self.to_symbol_ref(id))
                .collect();
            users.sort_by(|a, b| a.name.cmp(&b.name));
            users.dedup_by(|a, b| a.id == b.id);
            layout.used_by_total = users.len();
            users.truncate(50);
            layout.used_by = users;
        }
        Some(layout)
    }

    pub fn get_hover_info(
        &self,
        abs_or_rel_file: &str,
        line_1based: usize,
        col_0based: usize,
        word: &str,
    ) -> Option<HoverInfoDto> {
        if word.is_empty() {
            return None;
        }
        // 0. Resolve cursor first so function calls (e.g. `stat()`) win over homonymous types (`struct stat`),
        //    and check if `word` is shadowed by a local variable or parameter in the enclosing function.
        let resolved =
            self.resolve_at_cursor_with_word(abs_or_rel_file, line_1based, col_0based, Some(word));
        let enc_id_opt = resolved
            .enclosing_symbol
            .as_ref()
            .map(|n| n.id.as_str())
            .or_else(|| {
                if resolved.matched_by == "ENCLOSING_FUNCTION" || resolved.matched_by == "FUNCTION_HEADER" {
                    resolved.focus_symbol.as_ref().map(|n| n.id.as_str())
                } else {
                    None
                }
            });
        let shadowed_by_local = enc_id_opt
            .and_then(|eid| self.func_meta.get(eid))
            .map(|fm| {
                fm.local_decls.iter().any(|l| l.name == word)
                    || fm.params.iter().any(|p| p.name == word)
            })
            .unwrap_or(false);

        let build_func_hover = |target_node: SymbolNodeDto| -> HoverInfoDto {
            let in_cnt = self.incoming.get(&target_node.id).map(|v| v.len()).unwrap_or(0);
            let out_cnt = self.outgoing.get(&target_node.id).map(|v| v.len()).unwrap_or(0);
            let mut cb_triggers: Vec<String> = Vec::new();
            if let Some(in_eids) = self.incoming.get(&target_node.id) {
                for eid in in_eids {
                    if let Some(e) = self.edges.get(eid) {
                        if matches!(e.kind, EdgeKind::OpsTable | EdgeKind::AsyncCallback | EdgeKind::VirtualDispatch) {
                            if let Some(ref r) = e.registered_at {
                                cb_triggers.push(r.clone());
                            }
                        }
                    }
                }
            }
            let mut md = format!(
                "**FlowSight 函数 `{}()`** `[{}]`\n\n- 上游 **{}** 处调用 / 下游 **{}** 处调用 · 单帧栈 **{}{:?} B**\n- 位置: `{}:{}`\n",
                target_node.qualified_name,
                target_node.layer.as_str(),
                in_cnt,
                out_cnt,
                if target_node.stack_is_su { "" } else { "~" },
                target_node.stack_bytes,
                target_node.file,
                target_node.line_start
            );
            if !cb_triggers.is_empty() {
                cb_triggers.sort();
                cb_triggers.dedup();
                md.push_str(&format!(
                    "- 隐式回调/多态触发: `{}`\n",
                    cb_triggers.into_iter().take(3).collect::<Vec<_>>().join("`; `")
                ));
            }
            if !target_node.stack_warnings.is_empty() {
                md.push_str(&format!("- ⚠️ 栈风险: {}\n", target_node.stack_warnings.join("; ")));
            }
            HoverInfoDto {
                kind: "FUNCTION".to_string(),
                title: target_node.name,
                markdown: md,
                symbol_id: Some(target_node.id),
            }
        };

        if let Some(focus_fn) = resolved.focus_symbol.clone() {
            if symbol_matches_word(&focus_fn, word)
                && matches!(
                    resolved.matched_by.as_str(),
                    "CALL_SITE" | "FUNCTION_HEADER" | "SYMBOL_REF"
                )
            {
                return Some(build_func_hover(focus_fn));
            }
        }

        // 1. Check struct/class/typedef layout
        if !shadowed_by_local {
            if let Some(tl) = self.inspect_type_layout(word) {
                let total_pad: u32 = tl
                    .fields
                    .iter()
                    .map(|f| f.padding_before_bytes)
                    .sum::<u32>()
                    .saturating_add(tl.tail_padding_bytes);
                let mut md = format!(
                    "**FlowSight `{}` `{}`** (`{}-bit`)\n\n- `sizeof`: **{} B** · 对齐: **{} B** · 填充字节: **{} B**\n",
                    tl.kind, tl.name, tl.arch_bits, tl.total_bytes, tl.align_bytes, total_pad
                );
                if !tl.base_classes.is_empty() {
                    md.push_str(&format!("- 基类: `{}`\n", tl.base_classes.join(", ")));
                }
                if !tl.derived_classes.is_empty() {
                    md.push_str(&format!("- 派生类: `{}`\n", tl.derived_classes.join(", ")));
                }
                if !tl.fields.is_empty() {
                    md.push_str("\n| Offset | Size | Field |\n| :--- | :--- | :--- |\n");
                    for f in tl.fields.iter().take(10) {
                        md.push_str(&format!(
                            "| `+{}` | `{}B` | `{} {}`{} |\n",
                            f.offset_bytes,
                            f.size_bytes,
                            f.type_str,
                            f.name,
                            if f.padding_before_bytes > 0 {
                                format!(" *(pad +{}B)*", f.padding_before_bytes)
                            } else {
                                String::new()
                            }
                        ));
                    }
                    if tl.fields.len() > 10 {
                        md.push_str(&format!("| ... | ... | *共 {} 个字段* |\n", tl.fields.len()));
                    }
                }
                return Some(HoverInfoDto {
                    kind: "TYPE_DEF".to_string(),
                    title: tl.name,
                    markdown: md,
                    symbol_id: None,
                });
            }
        }

        // 2. Check `#define` constant macro value
        if !shadowed_by_local {
            let clean_w = word.trim().trim_start_matches("::");
            let const_hit = self
                .const_map
                .get(clean_w)
                .map(|v| (clean_w, *v))
                .or_else(|| {
                    clean_w.rsplit_once("::").and_then(|(_, bare)| {
                        let b = bare.trim();
                        self.const_map.get(b).map(|v| (b, *v))
                    })
                });
            if let Some((macro_name, val)) = const_hit {
                return Some(HoverInfoDto {
                    kind: "MACRO_CONST".to_string(),
                    title: macro_name.to_string(),
                    markdown: format!(
                        "**FlowSight 常量宏 `#define {}`**\n\n- 数值: `{}` (`0x{:X}`)\n",
                        macro_name, val, val
                    ),
                    symbol_id: None,
                });
            }
        }

        // 3. Check global variable read/write & race (skip if shadowed by local/param)
        if !shadowed_by_local {
            if let Some(gv) = self.inspect_global_var(word) {
                let mut md = format!(
                    "**FlowSight 全局变量 `{}`**\n\n- 类型: `{}` · 占用: **{} B** · 定义: `{}:{}`\n- 写入方 ({}): `{}`\n- 读取方 ({}): `{}`\n",
                    gv.name,
                    gv.type_str,
                    gv.bytes,
                    gv.file,
                    gv.line,
                    gv.writers.len(),
                    if gv.writers.is_empty() {
                        "无".to_string()
                    } else {
                        gv.writers.iter().take(6).map(|w| w.name.as_str()).collect::<Vec<_>>().join(", ")
                    },
                    gv.readers.len(),
                    if gv.readers.is_empty() {
                        "无".to_string()
                    } else {
                        gv.readers.iter().take(6).map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ")
                    }
                );
                if let Some(ref race) = gv.race_summary {
                    md.push_str(&format!("\n> ⚠️ **跨上下文竞态提示**: {}\n", race));
                }
                return Some(HoverInfoDto {
                    kind: "GLOBAL_VAR".to_string(),
                    title: gv.name,
                    markdown: md,
                    symbol_id: None,
                });
            }
        }

        // 4. Fallback function lookup (prefer same-file match if multiple overloads/statics exist)
        let rel_file = self.to_rel_path(abs_or_rel_file);
        let target_node = resolved
            .focus_symbol
            .filter(|n| symbol_matches_word(n, word))
            .or_else(|| self.resolve_function_symbol_by_word(&rel_file, word))?;
        Some(build_func_hover(target_node))
    }

    /// Resolve cursor position `(filePath, line1Based, col0Based)` into the most relevant focus symbol
    /// (call-site target if cursor is on a function call or callback reference, else enclosing function).
    pub fn resolve_at_cursor(
        &self,
        abs_or_rel_file: &str,
        line_1based: usize,
        col_0based: usize,
    ) -> CursorResolveResponse {
        self.resolve_at_cursor_with_word(abs_or_rel_file, line_1based, col_0based, None)
    }

    fn resolve_function_symbol_by_word(
        &self,
        rel_file: &str,
        word: &str,
    ) -> Option<SymbolNodeDto> {
        let w = word.trim().trim_start_matches("::");
        if w.is_empty() || is_c_cpp_keyword(w) {
            return None;
        }
        let (qual_prefix, bare_w) = match w.rsplit_once("::") {
            Some((q, b)) if !b.is_empty() => (Some(q.trim()), b.trim()),
            _ => (None, w),
        };
        if bare_w.is_empty() || is_c_cpp_keyword(bare_w) {
            return None;
        }
        // 1. Same translation unit (including static functions in this file)
        if let Some(tu_ids) = self.tu_name_lookup.get(&(rel_file.to_string(), bare_w.to_string())) {
            let matching_tu: Vec<String> = tu_ids
                .iter()
                .filter(|id| {
                    self.nodes
                        .get(*id)
                        .map(|n| {
                            qual_prefix
                                .map(|qp| {
                                    n.qualified_name == w
                                        || n.qualified_name.ends_with(&format!("::{}", w))
                                        || n.qualified_name.starts_with(&format!("{}::", qp))
                                })
                                .unwrap_or(true)
                        })
                        .unwrap_or(false)
                })
                .cloned()
                .collect();
            if let Some(best_id) = matching_tu
                .iter()
                .find(|id| !self.weak_ids.contains(*id) && self.nodes.contains_key(*id))
                .or_else(|| matching_tu.iter().find(|id| self.nodes.contains_key(*id)))
            {
                if let Some(mut dto) = self.nodes.get(best_id).cloned() {
                    if dto.candidates.is_empty() && matching_tu.len() > 1 {
                        dto.candidates = matching_tu;
                    }
                    return Some(dto);
                }
            }
        }

        // 2. Workspace-wide function lookup with header/include/stem locality ranking
        let included_headers = collect_transitive_headers(rel_file, &self.file_includes_resolved);
        if let Some(ids) = self.name_to_ids.get(bare_w) {
            if !ids.is_empty() {
                let rel_stem = Path::new(rel_file)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let rel_dir = Path::new(rel_file)
                    .parent()
                    .map(normalize_slash)
                    .unwrap_or_default();

                let mut best_id: Option<&String> = None;
                let mut best_score: i32 = i32::MIN;
                let mut qual_matched_ids: Vec<String> = Vec::new();
                for id in ids {
                    let Some(node) = self.nodes.get(id) else {
                        continue;
                    };
                    if let Some(qp) = qual_prefix {
                        let q_ok = node.qualified_name == w
                            || node.qualified_name.ends_with(&format!("::{}", w))
                            || node.qualified_name.starts_with(&format!("{}::", qp));
                        if !q_ok {
                            continue;
                        }
                    }
                    qual_matched_ids.push(id.clone());
                    let mut score: i32 = 0;
                    if node.file == rel_file {
                        score += 1000;
                    }
                    // Clicking a declaration in `foo.h`: boost `.c/.cpp` files that `#include "foo.h"`
                    if self
                        .file_includes_resolved
                        .get(&node.file)
                        .map(|incs| incs.iter().any(|h| h == rel_file))
                        .unwrap_or(false)
                    {
                        score += 400;
                    }
                    // Matching stem (e.g. `uart.h` <-> `uart.c`)
                    if !rel_stem.is_empty() {
                        let node_stem = Path::new(&node.file)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if node_stem == rel_stem {
                            score += 300;
                        }
                    }
                    if included_headers.contains(&node.file) {
                        score += 250;
                    }
                    if !rel_dir.is_empty() {
                        let node_dir = Path::new(&node.file)
                            .parent()
                            .map(normalize_slash)
                            .unwrap_or_default();
                        if node_dir == rel_dir {
                            score += 120;
                        }
                    }
                    if self.active_sources.contains(&node.file) {
                        score += 100;
                    }
                    if !self.weak_ids.contains(id) {
                        score += 50;
                    }
                    if !node.is_external {
                        score += 40;
                    }
                    if score > best_score {
                        best_score = score;
                        best_id = Some(id);
                    }
                }

                if let Some(chosen_id) = best_id {
                    let mut dto = self.nodes.get(chosen_id)?.clone();
                    if dto.candidates.is_empty() && qual_matched_ids.len() > 1 {
                        dto.candidates = qual_matched_ids;
                    }
                    return Some(dto);
                }
            }
        }

        // 3. Header-backed / virtual SDK symbol fallback (e.g. clicking a closed-source SDK `.h` prototype)
        if let Some(best_ext) = self
            .nodes
            .values()
            .filter(|n| n.name == bare_w && symbol_matches_word(n, w))
            .max_by_key(|n| {
                let mut s = 0i32;
                if n.file == rel_file {
                    s += 1000;
                }
                if included_headers.contains(&n.file) {
                    s += 300;
                }
                if !n.abs_path.is_empty() {
                    s += 100;
                }
                s
            })
        {
            return Some(best_ext.clone());
        }

        if let Some(protos) = self.header_protos.get(bare_w) {
            if let Some(p) = protos
                .iter()
                .find(|p| p.rel_file == rel_file && (qual_prefix.is_none() || p.qualified_name.ends_with(w)))
                .or_else(|| protos.iter().find(|p| included_headers.contains(&p.rel_file)))
                .or_else(|| protos.first())
            {
                return Some(header_proto_to_dto(p, self.arch_bits));
            }
        }
        None
    }

    /// Fallback symbol resolution by identifier when a file is outside the indexed workspace
    /// (e.g. external SDK header opened via Go-to-Definition).
    pub fn resolve_word_fallback(
        &self,
        abs_or_rel_file: &str,
        word_at_cursor: &str,
    ) -> Option<CursorResolveResponse> {
        let rel = self.to_rel_path(abs_or_rel_file);
        let w = word_at_cursor.trim();
        if w.is_empty() || is_c_cpp_keyword(w) {
            return None;
        }
        if let Some(fn_dto) = self.resolve_function_symbol_by_word(&rel, w) {
            return Some(CursorResolveResponse {
                focus_symbol: Some(fn_dto),
                enclosing_symbol: None,
                matched_by: "SYMBOL_REF".to_string(),
                entity_kind: "FUNCTION".to_string(),
                global_var_info: None,
                type_layout_info: None,
            });
        }
        if let Some(gv) = self.inspect_global_var(w) {
            return Some(CursorResolveResponse {
                focus_symbol: None,
                enclosing_symbol: None,
                matched_by: "GLOBAL_VAR".to_string(),
                entity_kind: "GLOBAL_VAR".to_string(),
                global_var_info: Some(gv),
                type_layout_info: None,
            });
        }
        if let Some(tl) = self.inspect_type_layout(w) {
            return Some(CursorResolveResponse {
                focus_symbol: None,
                enclosing_symbol: None,
                matched_by: "TYPE_DEF".to_string(),
                entity_kind: "TYPE_DEF".to_string(),
                global_var_info: None,
                type_layout_info: Some(tl),
            });
        }
        None
    }

    pub fn resolve_at_cursor_with_word(
        &self,
        abs_or_rel_file: &str,
        line_1based: usize,
        col_0based: usize,
        word_at_cursor: Option<&str>,
    ) -> CursorResolveResponse {
        let rel = self.to_rel_path(abs_or_rel_file);
        let is_indexed = self.indexed_files.contains(&rel)
            || self.file_to_symbols.contains_key(&rel)
            || self.header_decls.contains_key(&rel);

        let inspect_word = |word: &str, enc_dto: Option<SymbolNodeDto>| -> Option<CursorResolveResponse> {
            if let Some(gv) = self.inspect_global_var(word) {
                return Some(CursorResolveResponse {
                    focus_symbol: enc_dto.clone(),
                    enclosing_symbol: enc_dto,
                    matched_by: "GLOBAL_VAR".to_string(),
                    entity_kind: "GLOBAL_VAR".to_string(),
                    global_var_info: Some(gv),
                    type_layout_info: None,
                });
            }
            if let Some(tl) = self.inspect_type_layout(word) {
                return Some(CursorResolveResponse {
                    focus_symbol: enc_dto.clone(),
                    enclosing_symbol: enc_dto,
                    matched_by: "TYPE_DEF".to_string(),
                    entity_kind: "TYPE_DEF".to_string(),
                    global_var_info: None,
                    type_layout_info: Some(tl),
                });
            }
            None
        };

        if !is_indexed {
            // Return NO_FILE_INDEX so flowsightd can trigger lazy `ensure_file_indexed` for unindexed files
            return CursorResolveResponse {
                focus_symbol: None,
                enclosing_symbol: None,
                matched_by: "NO_FILE_INDEX".to_string(),
                entity_kind: "NONE".to_string(),
                global_var_info: None,
                type_layout_info: None,
            };
        }

        let sym_ids: &[String] = self
            .file_to_symbols
            .get(&rel)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let word_opt = word_at_cursor
            .map(str::trim)
            .filter(|w| !w.is_empty());

        // Find enclosing function
        let mut enclosing_id: Option<&String> = None;
        for sid in sym_ids {
            if let Some(fm) = self.func_meta.get(sid) {
                if line_1based >= fm.line_start && line_1based <= fm.line_end {
                    enclosing_id = Some(sid);
                    break;
                }
            }
        }

        // Case 1: Outside any function body (e.g. `.h` function declaration, struct ops table, top-level macro)
        let Some(enc_sid) = enclosing_id else {
            if let Some(w) = word_opt {
                if let Some(fn_dto) = self.resolve_function_symbol_by_word(&rel, w) {
                    return CursorResolveResponse {
                        focus_symbol: Some(fn_dto),
                        enclosing_symbol: None,
                        matched_by: "SYMBOL_REF".to_string(),
                        entity_kind: "FUNCTION".to_string(),
                        global_var_info: None,
                        type_layout_info: None,
                    };
                }
                if let Some(hit) = inspect_word(w, None) {
                    return hit;
                }
            }
            return CursorResolveResponse {
                focus_symbol: None,
                enclosing_symbol: None,
                matched_by: "OUTSIDE_FUNCTION".to_string(),
                entity_kind: "NONE".to_string(),
                global_var_info: None,
                type_layout_info: None,
            };
        };

        let enclosing_dto = self.nodes.get(enc_sid).cloned();
        let fm_opt = self.func_meta.get(enc_sid);
        let is_own_name = word_opt
            .and_then(|w| enclosing_dto.as_ref().map(|n| symbol_matches_word(n, w)))
            .unwrap_or(false);
        let is_local_or_param = word_opt
            .and_then(|w| {
                if w.contains("::") {
                    return Some(false);
                }
                fm_opt.map(|fm| {
                    fm.local_decls.iter().any(|l| l.name == w)
                        || fm.params.iter().any(|p| p.name == w)
                })
            })
            .unwrap_or(false);
        let is_on_header_line = fm_opt
            .map(|fm| line_1based == fm.line_start || line_1based == fm.name_line)
            .unwrap_or(false);

        // 2a. Function signature header / own name
        if is_own_name
            || (is_on_header_line
                && word_opt
                    .map(|w| is_c_cpp_keyword(w) || is_local_or_param)
                    .unwrap_or(true))
        {
            return CursorResolveResponse {
                focus_symbol: enclosing_dto,
                enclosing_symbol: None,
                matched_by: "FUNCTION_HEADER".to_string(),
                entity_kind: "FUNCTION".to_string(),
                global_var_info: None,
                type_layout_info: None,
            };
        }

        // 2b. Check outgoing edges from enclosing function whose call_site_line == line_1based
        if !is_on_header_line {
            if let Some(out_eids) = self.outgoing.get(enc_sid) {
                let line_edges: Vec<&ResolvedEdge> = out_eids
                    .iter()
                    .filter_map(|eid| self.edges.get(eid))
                    .filter(|e| e.call_site_line == Some(line_1based))
                    .collect();

                if !line_edges.is_empty() {
                    if let Some(w) = word_opt {
                        // When word_at_cursor is known, only pick a CALL_SITE edge if `w` actually
                        // matches the call target (direct callee name or indirect receiver/field),
                        // so clicking a callback argument (`register_cb(my_cb)`) or local var (`if (foo(x))`)
                        // never gets hijacked by an unrelated call on the same line.
                        let mut matched_edge: Option<&ResolvedEdge> = None;
                        let mut best_dist = usize::MAX;
                        for e in &line_edges {
                            let Some(tnode) = self.nodes.get(&e.target) else {
                                continue;
                            };
                            let target_name = tnode.name.as_str();
                            if symbol_matches_word(tnode, w) {
                                let bare_w = w.rsplit("::").next().unwrap_or(w);
                                let mut dist = 1000usize;
                                if let Some(fm) = fm_opt {
                                    for dc in &fm.direct_calls {
                                        if dc.line == line_1based
                                            && (dc.callee == bare_w || dc.callee == target_name)
                                        {
                                            let end_col = dc.col + dc.callee.len();
                                            let d = if col_0based >= dc.col && col_0based <= end_col {
                                                0
                                            } else {
                                                col_0based.abs_diff(dc.col)
                                            };
                                            if d < dist {
                                                dist = d;
                                            }
                                        }
                                    }
                                }
                                if dist < best_dist {
                                    best_dist = dist;
                                    matched_edge = Some(e);
                                }
                                continue;
                            }
                            if let Some(fm) = fm_opt {
                                for ic in &fm.indirect_calls {
                                    if ic.line == line_1based
                                        && (ic.field.as_deref() == Some(w) || ic.receiver == w)
                                    {
                                        let span_len = ic.field.as_deref().unwrap_or(&ic.receiver).len();
                                        let end_col = ic.col + span_len;
                                        let d = if col_0based >= ic.col && col_0based <= end_col {
                                            0
                                        } else {
                                            col_0based.abs_diff(ic.col)
                                        };
                                        if d < best_dist {
                                            best_dist = d;
                                            matched_edge = Some(e);
                                        }
                                    }
                                }
                            }
                        }

                        if let Some(edge) = matched_edge {
                            if let Some(target_dto) = self.nodes.get(&edge.target).cloned() {
                                return CursorResolveResponse {
                                    focus_symbol: Some(target_dto),
                                    enclosing_symbol: enclosing_dto,
                                    matched_by: "CALL_SITE".to_string(),
                                    entity_kind: "FUNCTION".to_string(),
                                    global_var_info: None,
                                    type_layout_info: None,
                                };
                            }
                        }
                    } else {
                        // Legacy coordinate-only lookup (no wordAtCursor provided)
                        let mut best_edge = line_edges[0];
                        if let Some(fm) = fm_opt {
                            let mut best_dist = usize::MAX;
                            for e in &line_edges {
                                let target_name = self
                                    .nodes
                                    .get(&e.target)
                                    .map(|n| n.name.as_str())
                                    .unwrap_or("");
                                for dc in &fm.direct_calls {
                                    if dc.line == line_1based && dc.callee == target_name {
                                        let end_col = dc.col + dc.callee.len();
                                        let dist = if col_0based >= dc.col && col_0based <= end_col {
                                            0
                                        } else {
                                            col_0based.abs_diff(dc.col)
                                        };
                                        if dist < best_dist {
                                            best_dist = dist;
                                            best_edge = e;
                                        }
                                    }
                                }
                                for ic in &fm.indirect_calls {
                                    if ic.line == line_1based {
                                        let span_len =
                                            ic.field.as_deref().unwrap_or(&ic.receiver).len();
                                        let end_col = ic.col + span_len;
                                        let dist = if col_0based >= ic.col && col_0based <= end_col {
                                            0
                                        } else {
                                            col_0based.abs_diff(ic.col)
                                        };
                                        if dist < best_dist {
                                            best_dist = dist;
                                            best_edge = e;
                                        }
                                    }
                                }
                            }
                        }

                        if let Some(target_dto) = self.nodes.get(&best_edge.target).cloned() {
                            return CursorResolveResponse {
                                focus_symbol: Some(target_dto),
                                enclosing_symbol: enclosing_dto,
                                matched_by: "CALL_SITE".to_string(),
                                entity_kind: "FUNCTION".to_string(),
                                global_var_info: None,
                                type_layout_info: None,
                            };
                        }
                    }
                }
            }
        }

        // 2c & 2d. Identifier inside function body: function reference (callback/fn-ptr/macro-call),
        // then global variable or type layout (unless shadowed by local/param)
        if let Some(w) = word_opt {
            if !is_local_or_param {
                if let Some(fn_dto) = self.resolve_function_symbol_by_word(&rel, w) {
                    if fn_dto.id == *enc_sid {
                        return CursorResolveResponse {
                            focus_symbol: enclosing_dto,
                            enclosing_symbol: None,
                            matched_by: "ENCLOSING_FUNCTION".to_string(),
                            entity_kind: "FUNCTION".to_string(),
                            global_var_info: None,
                            type_layout_info: None,
                        };
                    }
                    return CursorResolveResponse {
                        focus_symbol: Some(fn_dto),
                        enclosing_symbol: enclosing_dto,
                        matched_by: "SYMBOL_REF".to_string(),
                        entity_kind: "FUNCTION".to_string(),
                        global_var_info: None,
                        type_layout_info: None,
                    };
                }
                if let Some(hit) = inspect_word(w, enclosing_dto.clone()) {
                    return hit;
                }
            }
        }

        // 2e. Fallback to enclosing function
        CursorResolveResponse {
            focus_symbol: enclosing_dto,
            enclosing_symbol: None,
            matched_by: if is_on_header_line {
                "FUNCTION_HEADER".to_string()
            } else {
                "ENCLOSING_FUNCTION".to_string()
            },
            entity_kind: "FUNCTION".to_string(),
            global_var_info: None,
            type_layout_info: None,
        }
    }

    /// Lazy bidirectional butterfly slice centered at `center_id` for Source Insight Live Relation Graph.
    pub fn get_butterfly_slice(
        &self,
        center_id: &str,
        upstream_depth: usize,
        downstream_depth: usize,
        max_nodes_per_side: usize,
        include_bind_edges: bool,
    ) -> Option<ButterflySliceResponse> {
        self.get_butterfly_slice_with_expansions(
            center_id,
            upstream_depth,
            downstream_depth,
            max_nodes_per_side,
            include_bind_edges,
            &[],
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_butterfly_slice_with_expansions(
        &self,
        center_id: &str,
        upstream_depth: usize,
        downstream_depth: usize,
        max_nodes_per_side: usize,
        include_bind_edges: bool,
        extra_expanded_upstream: &[String],
        extra_expanded_downstream: &[String],
    ) -> Option<ButterflySliceResponse> {
        self.get_butterfly_slice_filtered(
            center_id,
            upstream_depth,
            downstream_depth,
            max_nodes_per_side,
            include_bind_edges,
            extra_expanded_upstream,
            extra_expanded_downstream,
            &[],
            &[],
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_butterfly_slice_filtered(
        &self,
        center_id: &str,
        upstream_depth: usize,
        downstream_depth: usize,
        max_nodes_per_side: usize,
        include_bind_edges: bool,
        extra_expanded_upstream: &[String],
        extra_expanded_downstream: &[String],
        exclude_name_substrings: &[String],
        exclude_dir_prefixes: &[String],
        exclude_external: bool,
    ) -> Option<ButterflySliceResponse> {
        let center = self.nodes.get(center_id)?.clone();

        enum NameFilter {
            Regex(regex::Regex),
            Substring(String),
        }
        let compiled_name_filters: Vec<NameFilter> = exclude_name_substrings
            .iter()
            .filter_map(|raw| {
                let pat = raw.trim();
                if pat.is_empty() {
                    return None;
                }
                // Support both regex (`pr_.*`, `printf`) and simple glob (`log_*`)
                let mut normalized = String::with_capacity(pat.len() + 4);
                let mut prev: Option<char> = None;
                for ch in pat.chars() {
                    if ch == '*'
                        && !matches!(prev, Some('.' | ']' | ')' | '\\' | '?' | '+' | '*'))
                    {
                        normalized.push_str(".*");
                    } else {
                        normalized.push(ch);
                    }
                    prev = Some(ch);
                }
                let anchored = format!("(?i)^(?:{})$", normalized);
                match regex::Regex::new(&anchored) {
                    Ok(re) => Some(NameFilter::Regex(re)),
                    Err(_) => Some(NameFilter::Substring(pat.to_ascii_lowercase())),
                }
            })
            .collect();

        let is_excluded = |nid: &str| -> bool {
            if nid == center_id {
                return false;
            }
            let Some(n) = self.nodes.get(nid) else {
                return false;
            };
            if exclude_external && n.is_external {
                return true;
            }
            if !compiled_name_filters.is_empty() {
                let low_name = n.name.to_ascii_lowercase();
                if compiled_name_filters.iter().any(|f| match f {
                    NameFilter::Regex(re) => re.is_match(&n.name) || re.is_match(&n.qualified_name),
                    NameFilter::Substring(sub) => low_name.contains(sub),
                }) {
                    return true;
                }
            }
            if !exclude_dir_prefixes.is_empty() {
                let low_file = n.file.replace('\\', "/").to_ascii_lowercase();
                if exclude_dir_prefixes
                    .iter()
                    .any(|dir| !dir.is_empty() && low_file.starts_with(&dir.replace('\\', "/").to_ascii_lowercase()))
                {
                    return true;
                }
            }
            false
        };

        let mut upstream_ids: Vec<String> = Vec::new();
        let mut downstream_ids: Vec<String> = Vec::new();
        let mut collected_edges: Vec<RelationEdgeDto> = Vec::new();
        let mut seen_eids: HashSet<String> = HashSet::new();

        // BFS Upstream (incoming)
        let mut up_seen: HashSet<String> = HashSet::from([center_id.to_string()]);
        let mut up_q: VecDeque<(String, usize)> = VecDeque::from([(center_id.to_string(), 0)]);
        while let Some((curr, depth)) = up_q.pop_front() {
            if depth >= upstream_depth || upstream_ids.len() >= max_nodes_per_side {
                continue;
            }
            if let Some(in_eids) = self.incoming.get(&curr) {
                for eid in in_eids {
                    let Some(edge) = self.edges.get(eid) else {
                        continue;
                    };
                    if !include_bind_edges && edge.relation_type == EdgeRelationType::Bind {
                        continue;
                    }
                    if is_excluded(&edge.source) {
                        continue;
                    }
                    if seen_eids.insert(eid.clone()) {
                        collected_edges.push(edge_to_dto(edge));
                    }
                    if up_seen.insert(edge.source.clone()) && upstream_ids.len() < max_nodes_per_side {
                        upstream_ids.push(edge.source.clone());
                        up_q.push_back((edge.source.clone(), depth + 1));
                    }
                }
            }
        }

        // Per-node local upstream expansion (+1 hop only for requested nodes)
        for exp_id in extra_expanded_upstream {
            if !up_seen.contains(exp_id) {
                continue;
            }
            if let Some(in_eids) = self.incoming.get(exp_id) {
                for eid in in_eids {
                    let Some(edge) = self.edges.get(eid) else {
                        continue;
                    };
                    if !include_bind_edges && edge.relation_type == EdgeRelationType::Bind {
                        continue;
                    }
                    if is_excluded(&edge.source) {
                        continue;
                    }
                    if seen_eids.insert(eid.clone()) {
                        collected_edges.push(edge_to_dto(edge));
                    }
                    if up_seen.insert(edge.source.clone()) {
                        upstream_ids.push(edge.source.clone());
                    }
                }
            }
        }

        // BFS Downstream (outgoing, strictly preserving call_site_line order)
        let mut down_seen: HashSet<String> = HashSet::from([center_id.to_string()]);
        let mut down_q: VecDeque<(String, usize)> = VecDeque::from([(center_id.to_string(), 0)]);
        while let Some((curr, depth)) = down_q.pop_front() {
            if depth >= downstream_depth || downstream_ids.len() >= max_nodes_per_side {
                continue;
            }
            if let Some(out_eids) = self.outgoing.get(&curr) {
                for eid in out_eids {
                    let Some(edge) = self.edges.get(eid) else {
                        continue;
                    };
                    if !include_bind_edges && edge.relation_type == EdgeRelationType::Bind {
                        continue;
                    }
                    if is_excluded(&edge.target) {
                        continue;
                    }
                    if seen_eids.insert(eid.clone()) {
                        collected_edges.push(edge_to_dto(edge));
                    }
                    if down_seen.insert(edge.target.clone())
                        && downstream_ids.len() < max_nodes_per_side
                    {
                        downstream_ids.push(edge.target.clone());
                        down_q.push_back((edge.target.clone(), depth + 1));
                    }
                }
            }
        }

        // Per-node local downstream expansion (+1 hop only for requested nodes)
        for exp_id in extra_expanded_downstream {
            if !down_seen.contains(exp_id) {
                continue;
            }
            if let Some(out_eids) = self.outgoing.get(exp_id) {
                for eid in out_eids {
                    let Some(edge) = self.edges.get(eid) else {
                        continue;
                    };
                    if !include_bind_edges && edge.relation_type == EdgeRelationType::Bind {
                        continue;
                    }
                    if is_excluded(&edge.target) {
                        continue;
                    }
                    if seen_eids.insert(eid.clone()) {
                        collected_edges.push(edge_to_dto(edge));
                    }
                    if down_seen.insert(edge.target.clone()) {
                        downstream_ids.push(edge.target.clone());
                    }
                }
            }
        }

        let upstream_nodes: Vec<SymbolNodeDto> = upstream_ids
            .iter()
            .filter_map(|id| {
                let mut n = self.nodes.get(id)?.clone();
                n.unexpanded_incoming_count = self
                    .incoming
                    .get(id)
                    .map(|eids| {
                        eids.iter()
                            .filter_map(|eid| self.edges.get(eid))
                            .filter(|e| include_bind_edges || e.relation_type != EdgeRelationType::Bind)
                            .filter(|e| !up_seen.contains(&e.source))
                            .count()
                    })
                    .unwrap_or(0);
                Some(n)
            })
            .collect();
        let downstream_nodes: Vec<SymbolNodeDto> = downstream_ids
            .iter()
            .filter_map(|id| {
                let mut n = self.nodes.get(id)?.clone();
                n.unexpanded_outgoing_count = self
                    .outgoing
                    .get(id)
                    .map(|eids| {
                        eids.iter()
                            .filter_map(|eid| self.edges.get(eid))
                            .filter(|e| include_bind_edges || e.relation_type != EdgeRelationType::Bind)
                            .filter(|e| !down_seen.contains(&e.target))
                            .count()
                    })
                    .unwrap_or(0);
                Some(n)
            })
            .collect();

        Some(ButterflySliceResponse {
            total_incoming: self.incoming.get(center_id).map(|v| v.len()).unwrap_or(0),
            total_outgoing: self.outgoing.get(center_id).map(|v| v.len()).unwrap_or(0),
            center,
            upstream_nodes,
            downstream_nodes,
            edges: collected_edges,
        })
    }

    /// Bidirectional-pruned call path finder (`from_id -> to_id`), traversing direct calls,
    /// `.ops` tables, async callbacks, weak hooks, and C++ virtual dispatches.
    pub fn find_paths(
        &self,
        from_id: &str,
        to_id: &str,
        max_hops: usize,
        max_paths: usize,
        include_bind_edges: bool,
    ) -> Result<PathFinderResponse, String> {
        if !self.nodes.contains_key(from_id) {
            return Err(format!("Source symbol not found: {}", from_id));
        }
        if !self.nodes.contains_key(to_id) {
            return Err(format!("Target symbol not found: {}", to_id));
        }

        let hop_limit = max_hops.clamp(1, 16);
        let path_limit = max_paths.clamp(1, 20);

        // 1. Reverse BFS from `to_id` to compute exact minimum hops to target for pruning
        let mut dist_to_target: HashMap<String, usize> = HashMap::new();
        let mut rev_q: VecDeque<(String, usize)> = VecDeque::new();
        dist_to_target.insert(to_id.to_string(), 0);
        rev_q.push_back((to_id.to_string(), 0));
        while let Some((curr, d)) = rev_q.pop_front() {
            if d >= hop_limit {
                continue;
            }
            if let Some(in_eids) = self.incoming.get(&curr) {
                for eid in in_eids {
                    let Some(edge) = self.edges.get(eid) else {
                        continue;
                    };
                    if !include_bind_edges && edge.relation_type == EdgeRelationType::Bind {
                        continue;
                    }
                    if !dist_to_target.contains_key(&edge.source) {
                        dist_to_target.insert(edge.source.clone(), d + 1);
                        rev_q.push_back((edge.source.clone(), d + 1));
                    }
                }
            }
        }

        let mut raw_paths: Vec<CallPathDto> = Vec::new();
        if from_id != to_id && dist_to_target.contains_key(from_id) {
            // Iterative deepening over hop depth so shortest paths are collected first
            let min_d = dist_to_target[from_id];
            for target_depth in min_d..=hop_limit {
                if raw_paths.len() >= path_limit {
                    break;
                }
                let mut visited: HashSet<String> = HashSet::from([from_id.to_string()]);
                let mut cur_nodes: Vec<String> = vec![from_id.to_string()];
                let mut cur_edges: Vec<String> = Vec::new();
                let mut dead_states: HashSet<(String, usize)> = HashSet::new();

                #[allow(clippy::too_many_arguments)]
                fn dfs_paths(
                    graph: &SymbolGraph,
                    curr: &str,
                    to_id: &str,
                    depth: usize,
                    target_depth: usize,
                    include_bind_edges: bool,
                    dist_to_target: &HashMap<String, usize>,
                    visited: &mut HashSet<String>,
                    dead_states: &mut HashSet<(String, usize)>,
                    cur_nodes: &mut Vec<String>,
                    cur_edges: &mut Vec<String>,
                    out: &mut Vec<CallPathDto>,
                    path_limit: usize,
                    expansions: &mut usize,
                ) -> bool {
                    if out.len() >= path_limit || *expansions >= 8000 {
                        return false;
                    }
                    if dead_states.contains(&(curr.to_string(), depth)) {
                        return false;
                    }
                    *expansions += 1;
                    if curr == to_id {
                        if depth == target_depth {
                            let has_async = cur_edges.iter().any(|eid| {
                                graph
                                    .edges
                                    .get(eid)
                                    .map(|e| {
                                        matches!(
                                            e.kind,
                                            EdgeKind::AsyncCallback
                                                | EdgeKind::OpsTable
                                                | EdgeKind::VirtualDispatch
                                        )
                                    })
                                    .unwrap_or(false)
                            });
                            let total_stack: u32 = cur_nodes
                                .iter()
                                .filter_map(|nid| graph.nodes.get(nid))
                                .map(|n| n.stack_bytes)
                                .sum();
                            out.push(CallPathDto {
                                node_ids: cur_nodes.clone(),
                                edge_ids: cur_edges.clone(),
                                hop_count: cur_edges.len(),
                                has_async_hop: has_async,
                                total_stack_bytes: total_stack,
                            });
                            return true;
                        }
                        return false;
                    }
                    if depth >= target_depth {
                        return false;
                    }
                    let mut found_any = false;
                    let mut seen_targets: HashSet<&str> = HashSet::new();
                    if let Some(out_eids) = graph.outgoing.get(curr) {
                        for eid in out_eids {
                            if out.len() >= path_limit || *expansions >= 8000 {
                                break;
                            }
                            let Some(edge) = graph.edges.get(eid) else {
                                continue;
                            };
                            if !include_bind_edges && edge.relation_type == EdgeRelationType::Bind {
                                continue;
                            }
                            let Some(&rem) = dist_to_target.get(&edge.target) else {
                                continue;
                            };
                            if depth + 1 + rem > target_depth {
                                continue;
                            }
                            if !seen_targets.insert(edge.target.as_str()) {
                                continue;
                            }
                            if !visited.insert(edge.target.clone()) {
                                continue;
                            }
                            cur_nodes.push(edge.target.clone());
                            cur_edges.push(eid.clone());
                            if dfs_paths(
                                graph,
                                &edge.target,
                                to_id,
                                depth + 1,
                                target_depth,
                                include_bind_edges,
                                dist_to_target,
                                visited,
                                dead_states,
                                cur_nodes,
                                cur_edges,
                                out,
                                path_limit,
                                expansions,
                            ) {
                                found_any = true;
                            }
                            cur_edges.pop();
                            cur_nodes.pop();
                            visited.remove(&edge.target);
                        }
                    }
                    if !found_any && *expansions < 8000 && out.len() < path_limit {
                        dead_states.insert((curr.to_string(), depth));
                    }
                    found_any
                }

                let mut expansions = 0usize;
                dfs_paths(
                    self,
                    from_id,
                    to_id,
                    0,
                    target_depth,
                    include_bind_edges,
                    &dist_to_target,
                    &mut visited,
                    &mut dead_states,
                    &mut cur_nodes,
                    &mut cur_edges,
                    &mut raw_paths,
                    path_limit,
                    &mut expansions,
                );
            }
        }

        raw_paths.sort_by(|a, b| {
            a.hop_count
                .cmp(&b.hop_count)
                .then_with(|| a.has_async_hop.cmp(&b.has_async_hop))
        });

        let mut seen_nids = HashSet::new();
        let mut seen_eids = HashSet::new();
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        for p in &raw_paths {
            for nid in &p.node_ids {
                if seen_nids.insert(nid.clone()) {
                    if let Some(n) = self.nodes.get(nid) {
                        nodes.push(n.clone());
                    }
                }
            }
            for eid in &p.edge_ids {
                if seen_eids.insert(eid.clone()) {
                    if let Some(e) = self.edges.get(eid) {
                        edges.push(edge_to_dto(e));
                    }
                }
            }
        }

        Ok(PathFinderResponse {
            from_symbol_id: from_id.to_string(),
            to_symbol_id: to_id.to_string(),
            paths: raw_paths,
            nodes,
            edges,
        })
    }

    pub fn codelens_for_file(&self, abs_or_rel_file: &str) -> Vec<CodeLensItemDto> {
        let rel = self.to_rel_path(abs_or_rel_file);
        let Some(sids) = self.file_to_symbols.get(&rel) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for sid in sids {
            let Some(node) = self.nodes.get(sid) else {
                continue;
            };
            let in_eids = self.incoming.get(sid);
            let out_eids = self.outgoing.get(sid);
            let mut cb_sources = Vec::new();
            if let Some(eids) = in_eids {
                for eid in eids {
                    if let Some(e) = self.edges.get(eid) {
                        if matches!(
                            e.relation_type,
                            EdgeRelationType::InvokeCb
                                | EdgeRelationType::WeakHook
                                | EdgeRelationType::VirtualCall
                        ) {
                            if let Some(reg) = &e.registered_at {
                                cb_sources.push(reg.clone());
                            } else if let Some(lbl) = &e.label {
                                cb_sources.push(lbl.clone());
                            }
                        }
                    }
                }
            }
            items.push(CodeLensItemDto {
                symbol_id: sid.clone(),
                name: node.name.clone(),
                line_1based: node.line_start,
                incoming_call_count: in_eids.map(|v| v.len()).unwrap_or(0),
                outgoing_call_count: out_eids.map(|v| v.len()).unwrap_or(0),
                callback_trigger_sources: cb_sources,
                self_stack_bytes: node.stack_bytes,
                stack_warning: node.stack_warnings.first().cloned(),
            });
        }
        items.sort_by_key(|i| i.line_1based);
        items
    }

    pub fn to_rel_path(&self, abs_or_rel: &str) -> String {
        let p = Path::new(abs_or_rel);
        let abs_candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.root_dir.join(p)
        };
        let norm_root = normalize_slash(&self.root_dir);
        let root_prefix = format!("{}/", norm_root.trim_end_matches('/'));
        let strip_norm = |path: &Path| -> Option<String> {
            let ns = normalize_slash(path);
            #[cfg(windows)]
            {
                if ns.to_ascii_lowercase().starts_with(&root_prefix.to_ascii_lowercase()) {
                    return Some(ns[root_prefix.len()..].to_string());
                }
            }
            #[cfg(not(windows))]
            {
                if let Some(rest) = ns.strip_prefix(&root_prefix) {
                    return Some(rest.to_string());
                }
            }
            None
        };
        if let Ok(canon) = std::fs::canonicalize(&abs_candidate) {
            if let Some(rel) = strip_norm(&canon) {
                return rel;
            }
            return normalize_slash(&canon);
        }
        if let Some(rel) = strip_norm(&abs_candidate) {
            return rel;
        }
        normalize_slash(p)
    }

    fn discover_entries(&self, summaries: &HashMap<String, FileSymbolSummary>) -> Vec<FeatureEntryDto> {
        let mut out: Vec<FeatureEntryDto> = Vec::new();
        let mut seen_roots: HashSet<String> = HashSet::new();

        let count_reachable = |root_id: &str| -> usize {
            let mut seen = HashSet::from([root_id.to_string()]);
            let mut q = VecDeque::from([root_id.to_string()]);
            while let Some(c) = q.pop_front() {
                if seen.len() >= 64 {
                    break;
                }
                if let Some(eids) = self.outgoing.get(&c) {
                    for eid in eids {
                        if let Some(e) = self.edges.get(eid) {
                            if seen.insert(e.target.clone()) {
                                q.push_back(e.target.clone());
                            }
                        }
                    }
                }
            }
            seen.len()
        };

        let mut push_entry = |cat: EntryCategory,
                              sid: String,
                              display: String,
                              summary_txt: String,
                              rtos_stk: Option<u32>| {
            if !seen_roots.insert(sid.clone()) {
                return;
            }
            let Some(node) = self.nodes.get(&sid) else {
                return;
            };
            out.push(FeatureEntryDto {
                id: format!("entry_{}", sid),
                name: node.name.clone(),
                display_name: display,
                category: cat,
                entry_node_id: sid.clone(),
                summary: if summary_txt.is_empty() {
                    node.brief.clone()
                } else {
                    summary_txt
                },
                file: node.file.clone(),
                line_start: node.line_start,
                rtos_allocated_stack_bytes: rtos_stk,
                node_count: count_reachable(&sid),
            });
        };

        // 1. Main entry
        for (sid, node) in &self.nodes {
            if node.name == "main" {
                push_entry(
                    EntryCategory::MainLoop,
                    sid.clone(),
                    format!("main() — 主程序入口 ({})", node.file),
                    node.brief.clone(),
                    None,
                );
            }
        }

        // 2. Linux initcalls / EXPORT_SYMBOL / Driver Ops / File Ops
        for (sid, fm) in &self.func_meta {
            if let Some(ref ic) = fm.initcall_kind {
                push_entry(
                    EntryCategory::Initcall,
                    sid.clone(),
                    format!("{}() [{}]", fm.name, ic),
                    format!("Linux 内核/驱动初始化入口 ({})", ic),
                    None,
                );
            }
        }

        for sum in summaries.values() {
            for mc in &sum.top_level_macros {
                if mc.macro_name.starts_with("EXPORT_SYMBOL") {
                    if let Some(sym_name) = mc.args.first() {
                        if let Some(sid) = self.find_symbol_in_file(&sum.rel_file, sym_name) {
                            push_entry(
                                EntryCategory::ExportApi,
                                sid,
                                format!("{}() [EXPORT_SYMBOL]", sym_name),
                                format!("内核导出符号 ({}:{})", sum.rel_file, mc.line),
                                None,
                            );
                        }
                    }
                }
            }
            for g in &sum.globals {
                for b in &g.struct_init_bindings {
                    if let Some(sid) = self.find_symbol_by_name_near(&sum.rel_file, &b.target_fn) {
                        let low_t = g.base_type.to_ascii_lowercase();
                        let cat = if low_t.contains("file_operations") || low_t.contains("proc_ops") {
                            EntryCategory::FileOps
                        } else if low_t.contains("driver") || low_t.contains("ops") {
                            EntryCategory::DriverOps
                        } else {
                            EntryCategory::CmdTable
                        };
                        push_entry(
                            cat,
                            sid,
                            format!("{}() [{}.{}]", b.target_fn, g.name, b.field),
                            format!("挂载于 {} ({}:{})", g.type_str, sum.rel_file, b.line),
                            None,
                        );
                    }
                }
            }
        }

        // 3. RTOS Tasks & ISRs / IRQ / Workqueue
        for (sid, stk) in &self.rtos_task_stacks {
            if let Some(node) = self.nodes.get(sid) {
                push_entry(
                    EntryCategory::RtosTask,
                    sid.clone(),
                    format!("{}() [RTOS Task · {}B]", node.name, stk),
                    node.brief.clone(),
                    Some(*stk),
                );
            }
        }

        for (sid, node) in &self.nodes {
            if node.is_isr && !node.is_external {
                let cat = if self.domain_profile == DomainProfile::LinuxKernel {
                    EntryCategory::IrqWorkTimer
                } else {
                    EntryCategory::Isr
                };
                push_entry(
                    cat,
                    sid.clone(),
                    format!("{}() [中断 ISR]", node.name),
                    node.brief.clone(),
                    None,
                );
            }
        }

        // 4. High fan-out Public APIs (rank by direct out-degree first, then count reachable on top 80)
        let mut raw_cands: Vec<(String, usize)> = Vec::new();
        for (sid, n) in &self.nodes {
            if !n.is_external && !n.is_static {
                let out_deg = self.outgoing.get(sid).map(|v| v.len()).unwrap_or(0);
                if out_deg >= 2 {
                    raw_cands.push((sid.clone(), out_deg));
                }
            }
        }
        raw_cands.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let mut public_cands: Vec<(String, usize)> = raw_cands
            .into_iter()
            .take(80)
            .map(|(sid, _)| {
                let cnt = count_reachable(&sid);
                (sid, cnt)
            })
            .filter(|(_, cnt)| *cnt >= 3)
            .collect();
        public_cands.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        for (sid, _) in public_cands.into_iter().take(25) {
            if let Some(node) = self.nodes.get(&sid) {
                push_entry(
                    EntryCategory::PublicApi,
                    sid.clone(),
                    format!("{}() — {}", node.name, node.file),
                    node.brief.clone(),
                    None,
                );
            }
        }

        out
    }

    fn find_symbol_in_file(&self, rel_file: &str, name: &str) -> Option<String> {
        self.file_to_symbols
            .get(rel_file)?
            .iter()
            .find(|sid| self.nodes.get(*sid).map(|n| n.name == name).unwrap_or(false))
            .cloned()
    }

    fn find_symbol_by_name_near(&self, rel_file: &str, name: &str) -> Option<String> {
        if let Some(exact) = self.find_symbol_in_file(rel_file, name) {
            return Some(exact);
        }
        self.nodes
            .iter()
            .find(|(_, n)| !n.is_static && n.name == name)
            .map(|(id, _)| id.clone())
    }
}

pub fn param_type_matches(arg_ty: &str, param_ty: &str) -> bool {
    let norm = |s: &str| -> String {
        s.trim()
            .trim_start_matches("const ")
            .trim_end_matches('&')
            .trim_end_matches('*')
            .trim()
            .rsplit("::")
            .next()
            .unwrap_or("")
            .to_string()
    };
    let a = norm(arg_ty);
    let p = norm(param_ty);
    !a.is_empty() && a == p
}

fn symbol_matches_word(node: &SymbolNodeDto, raw_word: &str) -> bool {
    let w = raw_word.trim().trim_start_matches("::");
    if w.is_empty() {
        return false;
    }
    if node.name == w || node.qualified_name == w {
        return true;
    }
    if w.contains("::") && node.qualified_name.ends_with(&format!("::{}", w)) {
        return true;
    }
    false
}

fn is_free_or_matching_ctor(fm: &FuncSummary, callee_name: &str) -> bool {
    match &fm.class_name {
        None => true,
        Some(mcls) => {
            let ms = mcls.rsplit("::").next().unwrap_or(mcls.as_str());
            ms == callee_name && fm.name == callee_name
        }
    }
}

fn prepare_direct_call_target(
    call: &AstDirectCall,
    caller_fn: &FuncSummary,
    fn_return_types: &HashMap<String, String>,
    type_map: &HashMap<String, TypeDefSummary>,
    all_bases: &HashMap<String, Vec<String>>,
    name_to_ids: &HashMap<String, Vec<String>>,
) -> Option<(String, Option<String>)> {
    // 1. Deferred cross-file member destructor (`delete m_sub;` inside `.cpp` method)
    if let Some(ref rv) = call.receiver_var {
        if let Some(member_name) = rv.strip_prefix("__dtor_member__:") {
            let cls = caller_fn.class_name.as_deref()?;
            let field_ty = resolve_member_field_type(cls, member_name, type_map, all_bases)?;
            let clean_ty = field_ty.split('<').next().unwrap_or(&field_ty).trim().to_string();
            let short_ty = clean_ty.rsplit("::").next().unwrap_or(&clean_ty);
            if short_ty.is_empty() {
                return None;
            }
            return Some((format!("~{}", short_ty), Some(clean_ty)));
        }
        // 2. Constructor initializer `: m_sub(x)` vs `: Base(x)`
        if let Some(init_name) = rv.strip_prefix("__init_or_base__:") {
            if let Some(ref cls) = caller_fn.class_name {
                if let Some(field_ty) = resolve_member_field_type(cls, init_name, type_map, all_bases) {
                    let clean_ty = field_ty.split('<').next().unwrap_or(&field_ty).trim().to_string();
                    let short_ty = clean_ty.rsplit("::").next().unwrap_or(&clean_ty).to_string();
                    if !short_ty.is_empty() {
                        return Some((short_ty, Some(clean_ty)));
                    }
                }
            }
            return Some((call.callee.clone(), call.qualifier.clone()));
        }
    }

    // 3. Local functor `operator()` invocation (`MyFunctor fn_obj; fn_obj(42);`)
    if call.qualifier.is_none()
        && call.receiver_var.is_none()
        && call.receiver_call.is_none()
        && !name_to_ids.contains_key(&call.callee)
    {
        if let Some(local_d) = caller_fn
            .local_decls
            .iter()
            .find(|d| d.name == call.callee && !d.is_ptr)
        {
            let clean_ty = local_d
                .base_type
                .split('<')
                .next()
                .unwrap_or(&local_d.base_type)
                .trim();
            if !clean_ty.is_empty() && clean_ty != "auto" {
                let short_ty = clean_ty.rsplit("::").next().unwrap_or(clean_ty);
                let has_op_call = name_to_ids
                    .get("operator()")
                    .map(|ids| !ids.is_empty())
                    .unwrap_or(false)
                    || type_map
                        .get(clean_ty)
                        .or_else(|| type_map.get(short_ty))
                        .map(|td| td.methods.iter().any(|m| m.name == "operator()"))
                        .unwrap_or(false);
                if has_op_call {
                    return Some(("operator()".to_string(), Some(clean_ty.to_string())));
                }
            }
        }
    }

    let inferred_qual: Option<String> = if call.qualifier.is_some()
        && call.qualifier.as_deref() != Some("auto")
    {
        call.qualifier.clone()
    } else if let Some(ref rc) = call.receiver_call {
        fn_return_types.get(rc).cloned()
    } else if let (Some(ref rv), Some(ref cls)) = (&call.receiver_var, &caller_fn.class_name) {
        resolve_member_field_type(cls, rv, type_map, all_bases)
    } else {
        None
    };

    Some((call.callee.clone(), inferred_qual))
}

fn header_proto_to_dto(p: &HeaderProtoEntry, arch_bits: u8) -> SymbolNodeDto {
    let sid = make_symbol_id(
        &p.rel_file,
        &p.name,
        &p.qualified_name,
        false,
        p.class_name.as_deref(),
        &p.param_type_sig,
        p.is_const,
        p.is_cpp,
    );
    SymbolNodeDto {
        id: sid,
        name: p.name.clone(),
        qualified_name: p.qualified_name.clone(),
        signature: p.signature.clone(),
        file: p.rel_file.clone(),
        abs_path: p.abs_path.clone(),
        line_start: p.line,
        line_end: p.line,
        name_line: p.name_line,
        name_col: p.name_col,
        layer: ArchLayer::Hal,
        is_external: true,
        is_static: false,
        is_weak: false,
        is_callback: false,
        is_isr: false,
        has_state_machine: false,
        stack_bytes: if arch_bits == 64 { 32 } else { 16 },
        frame_overhead_bytes: 16,
        stack_is_su: false,
        stack_is_dynamic: false,
        param_type_sig: p.param_type_sig.clone(),
        local_vars: Vec::new(),
        stack_warnings: Vec::new(),
        reads_globals: Vec::new(),
        writes_globals: Vec::new(),
        calls_heap: crate::types::is_heap_api(&p.name),
        heap_apis: if crate::types::is_heap_api(&p.name) {
            vec![p.name.clone()]
        } else {
            Vec::new()
        },
        snippet: format!("/* Header Prototype ({}:{}) */\n{};", p.rel_file, p.line, p.signature),
        brief: format!("头文件声明接口 ({}:{})", p.rel_file, p.line),
        candidates: Vec::new(),
        unexpanded_incoming_count: 0,
        unexpanded_outgoing_count: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_and_insert_header_proto(
    caller_file: &str,
    callee_name: &str,
    qualifier: Option<&str>,
    caller_class: Option<&str>,
    call_arity: Option<usize>,
    arg_types: &[Option<String>],
    included_headers: &HashSet<String>,
    header_protos: &HashMap<String, Vec<HeaderProtoEntry>>,
    all_bases: &HashMap<String, Vec<String>>,
    domain: DomainProfile,
    arch_bits: u8,
    nodes: &mut HashMap<String, SymbolNodeDto>,
) -> Option<String> {
    if is_c_cpp_keyword(callee_name) {
        return None;
    }
    let protos = header_protos.get(callee_name)?;
    if protos.is_empty() {
        return None;
    }
    let q_short = qualifier.map(|q| {
        let base = q.split('<').next().unwrap_or(q).trim();
        base.rsplit("::").next().unwrap_or(base)
    });
    let q_bases = q_short.and_then(|qs| all_bases.get(qs));
    let c_short = caller_class.map(|c| c.rsplit("::").next().unwrap_or(c));
    let c_bases = c_short.and_then(|cs| all_bases.get(cs));

    let filtered: Vec<&HeaderProtoEntry> = protos
        .iter()
        .filter(|p| {
            if let Some(q_raw) = qualifier {
                let q = q_raw.split('<').next().unwrap_or(q_raw).trim();
                let qs = q.rsplit("::").next().unwrap_or(q);
                if let Some(ref cls) = p.class_name {
                    let cls_base = cls.split('<').next().unwrap_or(cls).trim();
                    let cls_short = cls_base.rsplit("::").next().unwrap_or(cls_base);
                    let exact = cls_base == q || cls_short == qs || p.qualified_name.starts_with(q);
                    let in_base = q_bases
                        .map(|bs| bs.iter().any(|b| b == cls_short))
                        .unwrap_or(false);
                    if !exact && !in_base {
                        return false;
                    }
                } else if !p.qualified_name.starts_with(&format!("{}::", q)) {
                    return false;
                }
            } else if let Some(ref cls) = p.class_name {
                let cls_short = cls.rsplit("::").next().unwrap_or(cls.as_str());
                let is_ctor = cls_short == callee_name && p.name == callee_name;
                if !is_ctor {
                    if let Some(cs) = c_short {
                        let in_caller = cls_short == cs
                            || c_bases
                                .map(|bs| bs.iter().any(|b| b == cls_short))
                                .unwrap_or(false);
                        if !in_caller {
                            return false;
                        }
                    } else {
                        return false;
                    }
                }
            }
            true
        })
        .collect();

    if filtered.is_empty() {
        return None;
    }

    let any_in_included = filtered
        .iter()
        .any(|p| included_headers.contains(&p.rel_file) || p.rel_file == caller_file);
    if !any_in_included
        && filtered.len() > 1
        && !is_boundary_external_api(callee_name, domain)
        && !filtered.iter().any(|p| dir_lcp_depth(caller_file, &p.rel_file) >= 1)
    {
        return None;
    }

    let chosen = filtered
        .into_iter()
        .max_by_key(|p| {
            let mut s = 0i32;
            if included_headers.contains(&p.rel_file) || p.rel_file == caller_file {
                s += 200;
            }
            if let Some(arity) = call_arity {
                if arity == p.param_type_sig.len() {
                    s += 80;
                }
                for (idx, at_opt) in arg_types.iter().enumerate() {
                    if let (Some(at), Some(pt)) = (at_opt, p.param_type_sig.get(idx)) {
                        if param_type_matches(at, pt) {
                            s += 25;
                        }
                    }
                }
            }
            s += (dir_lcp_depth(caller_file, &p.rel_file) as i32) * 15;
            s
        })?;

    let dto = header_proto_to_dto(chosen, arch_bits);
    let sid = dto.id.clone();
    nodes.entry(sid.clone()).or_insert(dto);
    Some(sid)
}

fn resolve_member_field_type(
    cls: &str,
    field_name: &str,
    type_map: &HashMap<String, TypeDefSummary>,
    all_bases: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let clean_field = field_name
        .trim()
        .strip_prefix("this->")
        .or_else(|| field_name.trim().strip_prefix("(*this)."))
        .unwrap_or(field_name.trim());
    let short_cls = cls.rsplit("::").next().unwrap_or(cls);
    if let Some(td) = type_map.get(short_cls).or_else(|| type_map.get(cls)) {
        if let Some(fld) = td.fields.iter().find(|f| f.name == clean_field) {
            return Some(fld.base_type.clone());
        }
    }
    if let Some(bases) = all_bases.get(short_cls) {
        for b in bases {
            if let Some(td) = type_map.get(b) {
                if let Some(fld) = td.fields.iter().find(|f| f.name == clean_field) {
                    return Some(fld.base_type.clone());
                }
            }
        }
    }
    None
}

pub fn edge_to_dto(e: &ResolvedEdge) -> RelationEdgeDto {
    RelationEdgeDto {
        id: e.id.clone(),
        source: e.source.clone(),
        target: e.target.clone(),
        kind: e.kind,
        relation_type: e.relation_type,
        label: e.label.clone(),
        registered_at: e.registered_at.clone(),
        call_site_line: e.call_site_line,
        call_site_file: e.call_site_file.clone(),
        call_site_expr: e.call_site_expr.clone(),
        conditions: e.conditions.clone(),
    }
}

fn edge_relation_code(rt: EdgeRelationType) -> u8 {
    match rt {
        EdgeRelationType::Call => 0,
        EdgeRelationType::Bind => 1,
        EdgeRelationType::InvokeCb => 2,
        EdgeRelationType::WeakHook => 3,
        EdgeRelationType::VirtualCall => 4,
    }
}

fn extract_callback_relevant_indirect_calls<'a>(
    icalls: &'a [ crate::types::AstIndirectCall],
    type_map: &HashMap<String, TypeDefSummary>,
) -> Vec<&'a crate::types::AstIndirectCall> {
    icalls
        .iter()
        .filter(|ic| {
            if ic.callee_param_index.is_some() {
                return true;
            }
            let Some(ref fld) = ic.field else {
                // Bare fn-ptr / global fp / jump-table `arr[i]()`
                return true;
            };
            // If receiver_type is a known C++ class/struct in `type_map` and `fld` is a declared
            // method (not a function-pointer/std::function data field), this `field_expression`
            // is a normal C++ member method call rather than a function-pointer slot invocation.
            if let Some(ref rty) = ic.receiver_type {
                let clean_rty = rty.split('<').next().unwrap_or(rty).trim();
                let short_rty = clean_rty.rsplit("::").next().unwrap_or(clean_rty);
                if let Some(td) = type_map.get(clean_rty).or_else(|| type_map.get(short_rty)) {
                    let is_callable_field = td.fields.iter().any(|f| {
                        f.name == *fld
                            && (f.is_fn_ptr || f.base_type.contains("function"))
                    });
                    if !is_callable_field && td.methods.iter().any(|m| m.name == *fld) {
                        return false;
                    }
                }
            }
            true
        })
        .collect()
}

fn extract_callback_relevant_calls<'a>(
    calls: &'a [AstDirectCall],
    name_to_ids: &HashMap<String, Vec<String>>,
) -> Vec<&'a AstDirectCall> {
    calls
        .iter()
        .filter(|c| {
            c.is_emit
                || is_known_async_primitive(&c.callee)
                || is_async_trigger_primitive(&c.callee)
                || matches!(
                    c.callee.as_str(),
                    "connect" | "singleShot" | "invokeMethod" | "bind" | "thread" | "jthread" | "async"
                )
                || c.args.iter().any(|arg| {
                    arg.is_lambda
                        || arg
                            .ident
                            .as_deref()
                            .or(arg.address_of_ident.as_deref())
                            .map(|ident| ident != c.callee && name_to_ids.contains_key(ident))
                            .unwrap_or(false)
                })
        })
        .collect()
}

fn lexical_join_norm(base: &Path, rel: &str) -> String {
    let rel_s = rel.trim().replace('\\', "/");
    let rel_is_unc = rel_s.starts_with("//");
    let rel_is_drive_abs =
        rel_s.len() >= 3 && rel_s.as_bytes()[0].is_ascii_alphabetic() && rel_s.as_bytes()[1] == b':' && rel_s.as_bytes()[2] == b'/';
    let rel_is_unix_abs = !rel_is_unc && rel_s.starts_with('/');

    let (eff_base, eff_rel) = if rel_is_unc || rel_is_drive_abs || rel_is_unix_abs {
        (rel_s, String::new())
    } else {
        (normalize_slash(base), rel_s)
    };

    let is_unc = eff_base.starts_with("//");
    let is_unix_abs = !is_unc && eff_base.starts_with('/');
    let is_drive_abs = eff_base.len() >= 2
        && eff_base.as_bytes()[0].is_ascii_alphabetic()
        && eff_base.as_bytes()[1] == b':';
    // Prevent `..` from popping Windows drive (`F:`) or UNC `//server/share` root components
    let min_floor: usize = if is_unc {
        2
    } else if is_drive_abs {
        1
    } else {
        0
    };

    let mut stack: Vec<String> = Vec::new();
    for seg in eff_base.split('/').chain(eff_rel.split('/')) {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.len() > min_floor {
                    stack.pop();
                }
            }
            other => stack.push(other.to_string()),
        }
    }
    if is_unc {
        format!("//{}", stack.join("/"))
    } else if is_unix_abs {
        format!("/{}", stack.join("/"))
    } else if is_drive_abs && stack.len() == 1 {
        format!("{}/", stack[0])
    } else {
        stack.join("/")
    }
}

fn path_lookup_key(s: &str) -> String {
    #[cfg(windows)]
    {
        s.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        s.to_string()
    }
}

fn resolve_include_graph(
    model: &WorkspaceProjectModel,
    summaries: &HashMap<String, FileSymbolSummary>,
) -> HashMap<String, Vec<String>> {
    let mut header_by_base: HashMap<String, Vec<String>> = HashMap::new();
    let mut abs_str_to_rel: HashMap<String, String> = HashMap::with_capacity(summaries.len());
    for (rel, sum) in summaries {
        abs_str_to_rel.insert(path_lookup_key(&normalize_slash(&sum.abs_path)), rel.clone());
        if sum.is_header {
            if let Some(base) = Path::new(rel).file_name().and_then(|s| s.to_str()) {
                header_by_base
                    .entry(path_lookup_key(base))
                    .or_default()
                    .push(rel.clone());
            }
        }
    }

    let inc_dirs: Vec<PathBuf> = model
        .active_target()
        .map(|t| t.include_dirs.clone())
        .unwrap_or_default();

    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for (rel, sum) in summaries {
        let mut resolved = Vec::new();
        let cur_dir = sum.abs_path.parent();
        for inc in &sum.includes {
            let mut found: Option<String> = None;
            if let Some(cd) = cur_dir {
                let key = path_lookup_key(&lexical_join_norm(cd, inc));
                if let Some(r) = abs_str_to_rel.get(&key) {
                    found = Some(r.clone());
                }
            }
            if found.is_none() {
                for idir in &inc_dirs {
                    let key = path_lookup_key(&lexical_join_norm(idir, inc));
                    if let Some(r) = abs_str_to_rel.get(&key) {
                        found = Some(r.clone());
                        break;
                    }
                }
            }
            if found.is_none() {
                if summaries.contains_key(inc) {
                    found = Some(inc.clone());
                } else if let Some(base) = Path::new(inc).file_name().and_then(|s| s.to_str()) {
                    if let Some(cands) = header_by_base.get(&path_lookup_key(base)) {
                        if let Some(best) = cands
                            .iter()
                            .max_by_key(|c| dir_lcp_depth(rel, c))
                        {
                            found = Some(best.clone());
                        }
                    }
                }
            }
            if let Some(r) = found {
                if !resolved.contains(&r) {
                    resolved.push(r);
                }
            }
        }
        out.insert(rel.clone(), resolved);
    }
    out
}

fn collect_transitive_headers(
    start_file: &str,
    inc_graph: &HashMap<String, Vec<String>>,
) -> HashSet<String> {
    let mut visited = HashSet::new();
    let mut q = VecDeque::from([start_file.to_string()]);
    while let Some(curr) = q.pop_front() {
        if visited.len() >= 256 {
            break;
        }
        if let Some(children) = inc_graph.get(&curr) {
            for ch in children {
                if visited.insert(ch.clone()) {
                    q.push_back(ch.clone());
                }
            }
        }
    }
    visited
}

fn dir_lcp_depth(a: &str, b: &str) -> usize {
    let pa: Vec<&str> = a.split('/').collect();
    let pb: Vec<&str> = b.split('/').collect();
    let mut depth = 0usize;
    for (x, y) in pa.iter().zip(pb.iter()) {
        if x == y {
            depth += 1;
        } else {
            break;
        }
    }
    depth
}

fn frame_overhead(arch_bits: u8, is_isr: bool) -> u32 {
    let base = if arch_bits >= 64 { 32 } else { 20 };
    if is_isr {
        base + 32
    } else {
        base
    }
}

fn is_header_rel_path(rel: &str) -> bool {
    Path::new(rel)
        .extension()
        .and_then(|s| s.to_str())
        .map(crate::project_db::is_header_ext)
        .unwrap_or(false)
}

fn compute_func_stack(
    f: &FuncSummary,
    arch_bits: u8,
    target_abi: TargetAbi,
    domain: DomainProfile,
    type_map: &HashMap<String, TypeDefSummary>,
    const_map: &HashMap<String, i64>,
) -> (Vec<LocalVarDto>, u32, Vec<String>) {
    let mut local_vars = Vec::new();
    let mut warnings = Vec::new();
    let ptr_align = if arch_bits >= 64 { 8 } else { 4 };
    let mut vars_total = 0u32;

    for decl in &f.local_decls {
        let mut visited = HashSet::new();
        let elem_bytes = sizeof_c_type_with_consts(
            &decl.base_type,
            decl.is_ptr,
            arch_bits,
            target_abi,
            type_map,
            const_map,
            &mut visited,
        );

        let mut is_vla = false;
        let count: u32 = if decl.array_dims.is_empty() {
            1
        } else {
            let mut prod = 1u32;
            for dim_raw in &decl.array_dims {
                let d = dim_raw.trim();
                if d.is_empty() {
                    prod = prod.saturating_mul(8);
                } else if let Some(val) = eval_const_expr(d, const_map) {
                    prod = prod.saturating_mul((val.max(1)) as u32);
                } else {
                    is_vla = true;
                    prod = prod.saturating_mul(64);
                }
            }
            prod
        };

        let bytes = elem_bytes.saturating_mul(count).max(4);
        let aligned = ((bytes + ptr_align - 1) / ptr_align) * ptr_align;
        vars_total = vars_total.saturating_add(aligned);

        let is_large = bytes >= 256;
        if is_vla {
            warnings.push(format!("变长数组 (VLA) {} 存在动态爆栈风险", decl.name));
        } else if is_large {
            warnings.push(format!(
                "局部变量 {} ({}) 占用 {} Bytes 栈空间",
                decl.name, decl.type_str, bytes
            ));
        }

        local_vars.push(LocalVarDto {
            name: decl.name.clone(),
            type_str: decl.type_str.clone(),
            bytes,
            is_array: !decl.array_dims.is_empty(),
            is_vla,
            is_large,
        });
    }

    if f.has_vla_or_alloca {
        warnings.push("调用了 alloca() 动态分配栈帧".to_string());
    }

    let total = frame_overhead(arch_bits, f.is_isr).saturating_add(vars_total);
    let warn_limit = if domain == DomainProfile::LinuxKernel {
        1024
    } else {
        256
    };
    if total >= warn_limit && warnings.is_empty() {
        warnings.push(format!("单函数总栈帧达 {} Bytes (超过 {}B 警戒线)", total, warn_limit));
    }

    (local_vars, total, warnings)
}

fn classify_layer(
    domain: DomainProfile,
    rel_file: &str,
    fn_name: &str,
    is_weak: bool,
    is_isr: bool,
) -> ArchLayer {
    let low_f = rel_file.to_ascii_lowercase();
    let low_n = fn_name.to_ascii_lowercase();

    if is_weak
        || is_isr
        || low_n.contains("callback")
        || low_n.ends_with("_cb")
        || low_n.ends_with("mspinit")
        || low_n.ends_with("mspdeinit")
        || low_n.ends_with("_work")
        || low_n.ends_with("_timer")
        || low_n.ends_with("_isr")
    {
        return ArchLayer::Callback;
    }

    match domain {
        DomainProfile::LinuxKernel => {
            if low_n.ends_with("_open")
                || low_n.ends_with("_release")
                || low_n.ends_with("_read")
                || low_n.ends_with("_write")
                || low_n.ends_with("_ioctl")
                || low_n.contains("sysfs")
                || low_n.ends_with("_show")
                || low_n.ends_with("_store")
                || low_n.ends_with("_init")
                || low_n.ends_with("_exit")
            {
                return ArchLayer::App;
            }
            if low_f.starts_with("arch/")
                || low_n.starts_with("i2c_")
                || low_n.starts_with("spi_")
                || low_n.starts_with("regmap_")
                || low_n.starts_with("gpio_")
                || low_n.starts_with("devm_")
            {
                return ArchLayer::Hal;
            }
            ArchLayer::Core
        }
        DomainProfile::EmbeddedMcu => {
            if low_f.starts_with("port/")
                || low_f.starts_with("osal/")
                || low_f.starts_with("drivers/")
                || low_f.contains("/bsp/")
                || low_f.contains("hal_driver")
                || low_n.starts_with("hal_")
                || low_n.starts_with("ll_")
                || low_n.starts_with("bsp_")
                || low_n.starts_with("scb_")
                || low_n.starts_with("nvic_")
            {
                return ArchLayer::Hal;
            }
            if low_f.starts_with("app/")
                || low_f.starts_with("user/")
                || low_f.starts_with("demo/")
                || low_f.starts_with("samples/")
                || low_n == "main"
            {
                return ArchLayer::App;
            }
            ArchLayer::Core
        }
        DomainProfile::GeneralCcpp => {
            if low_f.starts_with("port/")
                || low_f.starts_with("platform/")
                || low_f.starts_with("os/")
                || low_n.starts_with("os_")
                || low_n.starts_with("sys_")
            {
                return ArchLayer::Hal;
            }
            if low_f.starts_with("examples/")
                || low_f.starts_with("demo/")
                || low_f.starts_with("tests/")
                || low_n == "main"
            {
                return ArchLayer::App;
            }
            ArchLayer::Core
        }
    }
}

fn synthesize_brief(f: &FuncSummary, layer: ArchLayer, domain: DomainProfile) -> String {
    let mut parts = Vec::new();
    if let Some(ref doc) = f.doc_brief {
        parts.push(doc.clone());
    }
    if !f.config_assignments.is_empty() {
        parts.push(format!(
            "配置: {}",
            f.config_assignments.iter().take(4).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    if parts.is_empty() {
        let calls: Vec<String> = f
            .direct_calls
            .iter()
            .map(|c| c.callee.clone())
            .take(4)
            .collect();
        if !calls.is_empty() {
            parts.push(format!("调用 {}", calls.join(" / ")));
        }
    }
    if parts.is_empty() {
        let dom_tag = match domain {
            DomainProfile::LinuxKernel => "Kernel",
            DomainProfile::EmbeddedMcu => "MCU",
            DomainProfile::GeneralCcpp => "Lib",
        };
        return format!("{} [{}·{}] ({}:{})", f.name, dom_tag, layer.as_str(), f.rel_file, f.line_start);
    }
    parts.join(" | ")
}

fn is_boundary_external_api(name: &str, domain: DomainProfile) -> bool {
    let low = name.to_ascii_lowercase();
    if crate::types::is_os_kernel_api(name) || crate::types::is_heap_api(name) {
        return true;
    }
    match domain {
        DomainProfile::EmbeddedMcu => {
            low.starts_with("hal_")
                || low.starts_with("__hal_")
                || low.starts_with("ll_")
                || low.starts_with("bsp_")
                || low.starts_with("scb_")
                || low.starts_with("nvic_")
                || low.starts_with("usb_dc_")
                || low.starts_with("usb_hc_")
                || low.starts_with("esp_")
                || low.starts_with("nrfx_")
                || low.starts_with("nrf_")
                || low.starts_with("k_")
                || low.starts_with("gpio_")
                || low.starts_with("spi_")
                || low.starts_with("i2c_")
                || low.starts_with("uart_")
        }
        DomainProfile::LinuxKernel => {
            low.starts_with("i2c_")
                || low.starts_with("spi_")
                || low.starts_with("regmap_")
                || low.starts_with("input_")
                || low.starts_with("devm_")
                || low.starts_with("gpiod_")
                || low.starts_with("gpio_")
                || low.starts_with("clk_")
                || low.starts_with("regulator_")
                || low.starts_with("dma_")
                || low.starts_with("netif_")
                || low.starts_with("copy_to_user")
                || low.starts_with("copy_from_user")
        }
        DomainProfile::GeneralCcpp => {
            low.starts_with("pthread_")
                || low.starts_with("dlopen")
                || low.starts_with("socket")
                || low.starts_with("epoll_")
                || low.starts_with("createthread")
                || low.starts_with("ioctl")
        }
    }
}

fn external_boundary_file(domain: DomainProfile, callee: &str) -> String {
    match domain {
        DomainProfile::LinuxKernel => {
            if callee.starts_with("i2c_") {
                "<linux/i2c.h>".to_string()
            } else if callee.starts_with("input_") {
                "<linux/input.h>".to_string()
            } else if callee.starts_with("regmap_") {
                "<linux/regmap.h>".to_string()
            } else {
                "<linux/kernel_api.h>".to_string()
            }
        }
        DomainProfile::EmbeddedMcu => "Drivers/HAL_or_OSAL_Boundary".to_string(),
        DomainProfile::GeneralCcpp => "<platform/system_api.h>".to_string(),
    }
}

fn is_c_cpp_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "for"
            | "while"
            | "do"
            | "switch"
            | "case"
            | "default"
            | "break"
            | "continue"
            | "return"
            | "goto"
            | "sizeof"
            | "typeof"
            | "alignof"
            | "offsetof"
            | "struct"
            | "union"
            | "enum"
            | "typedef"
            | "static"
            | "extern"
            | "const"
            | "volatile"
            | "inline"
            | "__inline"
            | "__inline__"
            | "register"
            | "auto"
            | "void"
            | "char"
            | "short"
            | "int"
            | "long"
            | "float"
            | "double"
            | "signed"
            | "unsigned"
            | "bool"
            | "_Bool"
            | "true"
            | "false"
            | "nullptr"
            | "NULL"
            | "class"
            | "public"
            | "private"
            | "protected"
            | "virtual"
            | "override"
            | "final"
            | "namespace"
            | "using"
            | "template"
            | "typename"
            | "new"
            | "delete"
            | "this"
            | "try"
            | "catch"
            | "throw"
            | "constexpr"
            | "noexcept"
            | "explicit"
            | "friend"
            | "mutable"
            | "operator"
            | "size_t"
            | "ssize_t"
            | "ptrdiff_t"
            | "intptr_t"
            | "uintptr_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "s8"
            | "s16"
            | "s32"
            | "s64"
            | "__attribute__"
            | "defined"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lexical_join_norm_unc_drive_and_abs_include() {
        assert_eq!(
            lexical_join_norm(Path::new(r"\\?\UNC\wsl$\Ubuntu\repo\src"), "../inc/api.h"),
            "//wsl$/Ubuntu/repo/inc/api.h"
        );
        assert_eq!(
            lexical_join_norm(Path::new("//server/share"), "../../foo.h"),
            "//server/share/foo.h"
        );
        assert_eq!(
            lexical_join_norm(Path::new(r"\\?\F:\proj\src"), "F:/SDK/ING916/inc/bt.h"),
            "F:/SDK/ING916/inc/bt.h"
        );
        assert_eq!(
            lexical_join_norm(Path::new("/home/user/proj/src"), "/opt/sdk/inc/api.h"),
            "/opt/sdk/inc/api.h"
        );
        assert_eq!(
            lexical_join_norm(Path::new("F:/proj"), ".."),
            "F:/"
        );
    }
}
