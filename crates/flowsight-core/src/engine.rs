use crate::ast_parser::{
    extract_active_includes, extract_active_includes_with_pruned, parse_file_summary,
    parse_file_summary_with_context,
};
use crate::cache_store::{
    blake3_bytes, default_cache_dir, file_mtime_and_size, hash_defines, load_cache,
    save_cache_merged, AsyncCacheWriter,
};
use crate::project_db::{
    discover_project_model, is_header_ext, is_source_ext, normalize_slash, read_text_auto,
    synthesize_compile_commands,
};
use crate::stack_porting::{
    generate_porting_bundle, parse_su_text, scan_su_stack_usage_files,
};
use crate::symbol_graph::SymbolGraph;
use crate::types::{
    ArchLayer, ButterflySliceResponse, CodeLensItemDto, CursorResolveResponse, FeatureChainResponse,
    FeatureEntryDto, FileSymbolSummary, IndexProgressPayload,
    IndexReadyPayload, PortingBundleResponse, ProjectSourceKind, SymbolNodeDto,
    WorkspaceInitSummary, WorkspaceProjectModel,
};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MAX_CLOSURE_HEADERS: usize = 4096;
const CACHE_DEBOUNCE_MS: u64 = 1200;

fn compute_effective_cache_key(model: &WorkspaceProjectModel) -> [u8; 32] {
    let mut parts: Vec<(String, Option<String>)> = model
        .active_target()
        .map(|t| t.defines.clone())
        .unwrap_or_default();
    if let Some(t) = model.active_target() {
        parts.push((
            "__FS_META_FLAVOR__".to_string(),
            Some(format!(
                "{:?}|{}|{:?}|{:?}",
                t.compiler_flavor, t.arch_bits, model.domain_profile, t.target_abi
            )),
        ));
        let mut pf_keys: Vec<String> = t
            .per_file_flags
            .iter()
            .map(|(p, fs)| format!("{}={}", normalize_slash(p), fs.join(" ")))
            .collect();
        pf_keys.sort();
        if !pf_keys.is_empty() {
            let pf_hash = blake3_bytes(pf_keys.join("\n").as_bytes());
            parts.push((
                "__FS_META_PERFILE__".to_string(),
                Some(format!("{:02x}{:02x}{:02x}{:02x}", pf_hash[0], pf_hash[1], pf_hash[2], pf_hash[3])),
            ));
        }
        // Hash config headers (`*conf*`/`*cfg*`) mtime+size+content so offline edits to `usb_conf.h`
        // or `FreeRTOSConfig.h` invalidate cached `.c` summaries on cold start!
        let mut cfg_sigs: Vec<String> = Vec::new();
        let mut seen_cfg: HashSet<String> = HashSet::new();
        for h in t.headers.iter().chain(model.all_header_files.iter()) {
            let rel = to_workspace_rel(&model.root_dir, h);
            if is_config_header_name(&rel) && seen_cfg.insert(rel.clone()) {
                let (mt, sz) = file_mtime_and_size(h);
                if let Some(txt) = read_text_auto(h) {
                    let ch = blake3_bytes(txt.as_bytes());
                    cfg_sigs.push(format!("{}|{}|{}|{:02x}{:02x}{:02x}{:02x}", rel, mt, sz, ch[0], ch[1], ch[2], ch[3]));
                }
            }
        }
        cfg_sigs.sort();
        if !cfg_sigs.is_empty() {
            let ch = blake3_bytes(cfg_sigs.join("\n").as_bytes());
            parts.push((
                "__FS_META_CFGHDRS__".to_string(),
                Some(format!("{:02x}{:02x}{:02x}{:02x}", ch[0], ch[1], ch[2], ch[3])),
            ));
        }
    }
    hash_defines(&parts)
}

pub struct WorkspaceEngine {
    pub model: WorkspaceProjectModel,
    pub cache_dir: PathBuf,
    pub summaries: HashMap<String, FileSymbolSummary>,
    pub su_stacks: HashMap<String, u32>,
    pub graph: SymbolGraph,
    cache_writer: AsyncCacheWriter,
    last_change_fast_patched: bool,
    unsaved_buffers: HashMap<String, String>,
    unindexable_files: HashSet<String>,
}

impl WorkspaceEngine {
    pub fn prepare_model(
        workspace_root: &Path,
        storage_dir: Option<&Path>,
        preferred_target: Option<&str>,
        arch_bits_override: Option<u8>,
    ) -> (WorkspaceProjectModel, PathBuf, WorkspaceInitSummary) {
        Self::prepare_model_with_extras(
            workspace_root,
            &[],
            storage_dir,
            preferred_target,
            arch_bits_override,
        )
    }

    pub fn prepare_model_with_extras(
        workspace_root: &Path,
        extra_roots: &[PathBuf],
        storage_dir: Option<&Path>,
        preferred_target: Option<&str>,
        arch_bits_override: Option<u8>,
    ) -> (WorkspaceProjectModel, PathBuf, WorkspaceInitSummary) {
        let mut model = discover_project_model(workspace_root);
        // Apply preferred_target BEFORE merging extra_roots so extra_roots augment the selected target
        if let Some(pref) = preferred_target {
            if let Some(idx) = model.targets.iter().position(|t| t.name == pref) {
                model.active_target_index = idx;
            }
        }
        for extra in extra_roots {
            if !extra.is_dir() {
                continue;
            }
            let extra_model = discover_project_model(extra);
            if let (Some(main_t), Some(ext_t)) = (
                model.targets.get_mut(model.active_target_index),
                extra_model.active_target(),
            ) {
                let mut seen_src: HashSet<PathBuf> = main_t.sources.iter().cloned().collect();
                for s in &ext_t.sources {
                    if seen_src.insert(s.clone()) {
                        main_t.sources.push(s.clone());
                    }
                }
                let mut seen_inc: HashSet<PathBuf> = main_t.include_dirs.iter().cloned().collect();
                for inc in &ext_t.include_dirs {
                    if seen_inc.insert(inc.clone()) {
                        main_t.include_dirs.push(inc.clone());
                    }
                }
                let mut seen_def: HashSet<String> =
                    main_t.defines.iter().map(|(k, _)| k.clone()).collect();
                for (k, v) in &ext_t.defines {
                    if seen_def.insert(k.clone()) {
                        main_t.defines.push((k.clone(), v.clone()));
                    }
                }
            }
            model.all_source_files.extend(extra_model.all_source_files);
            model.all_header_files.extend(extra_model.all_header_files);
        }
        if let Some(bits) = arch_bits_override {
            for t in &mut model.targets {
                t.arch_bits = bits;
            }
        }

        let cache_dir = default_cache_dir(storage_dir, &model.root_dir);
        let t = model.active_target();
        let summary = WorkspaceInitSummary {
            workspace_root: normalize_slash(&model.root_dir),
            domain_profile: model.domain_profile,
            source_kind: model.source_kind,
            active_target: t.map(|x| x.name.clone()).unwrap_or_default(),
            available_targets: model.targets.iter().map(|x| x.name.clone()).collect(),
            total_sources: t.map(|x| x.sources.len()).unwrap_or(0),
            total_headers: t
                .map(|x| x.headers.len())
                .filter(|&n| n > 0)
                .unwrap_or(model.all_header_files.len()),
            include_dirs_count: t.map(|x| x.include_dirs.len()).unwrap_or(0),
            defines_count: t.map(|x| x.defines.len()).unwrap_or(0),
            arch_bits: t.map(|x| x.arch_bits).unwrap_or(64),
        };

        (model, cache_dir, summary)
    }

    pub fn build_from_model<F>(
        model: WorkspaceProjectModel,
        cache_dir: PathBuf,
        on_progress: F,
    ) -> (Self, IndexReadyPayload)
    where
        F: FnMut(IndexProgressPayload),
    {
        let never_cancel = AtomicBool::new(false);
        Self::build_from_model_cancellable(model, cache_dir, &never_cancel, on_progress)
            .expect("non-cancellable build cannot be cancelled")
    }

    pub fn build_from_model_cancellable<F>(
        model: WorkspaceProjectModel,
        cache_dir: PathBuf,
        cancel: &AtomicBool,
        mut on_progress: F,
    ) -> Option<(Self, IndexReadyPayload)>
    where
        F: FnMut(IndexProgressPayload),
    {
        let started = Instant::now();
        let active_defines: Vec<(String, Option<String>)> = model
            .active_target()
            .map(|t| t.defines.clone())
            .unwrap_or_default();
        let mut defines_map: HashMap<String, Option<String>> = active_defines.iter().cloned().collect();
        let strict_macros = !defines_map.is_empty();
        inject_target_builtin_defines(&mut defines_map, &model);
        let def_hash = compute_effective_cache_key(&model);

        let cached_map = load_cache(&cache_dir, def_hash);

        on_progress(IndexProgressPayload {
            percent: 10,
            stage: "解析 Target #include 头文件闭包与增量缓存...".to_string(),
            detail: String::new(),
            indexed_files: 0,
            total_files: 0,
        });

        // Build target file set via active Target sources + explicit target headers +
        // active-branch `#include` closure resolved strictly against `include_dirs` (and
        // current-file parent directory). Avoids scanning thousands of unrelated chip SDK
        // headers while automatically discovering external `../../SDK/inc` headers!
        let excluded_keys: HashSet<String> = model
            .active_target()
            .map(|t| t.excluded_files.iter().map(|p| path_dedup_key(p)).collect())
            .unwrap_or_default();

        let include_dirs: Vec<PathBuf> = model
            .active_target()
            .map(|t| t.include_dirs.clone())
            .unwrap_or_default();

        let mut queue: VecDeque<PathBuf> = VecDeque::new();
        let mut visited_keys: HashSet<String> = HashSet::new();
        let mut seen_rel: HashSet<String> = HashSet::new();

        let enqueue_path = |p: PathBuf,
                                q: &mut VecDeque<PathBuf>,
                                visited: &mut HashSet<String>| {
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !is_source_ext(ext) && !is_header_ext(ext) {
                return false;
            }
            let key = path_dedup_key(&p);
            if excluded_keys.contains(&key) {
                return false;
            }
            if visited.insert(key) {
                q.push_back(p);
                true
            } else {
                false
            }
        };

        if let Some(t) = model.active_target() {
            for s in &t.sources {
                enqueue_path(s.clone(), &mut queue, &mut visited_keys);
            }
            for h in &t.headers {
                enqueue_path(h.clone(), &mut queue, &mut visited_keys);
            }
            // Header-only bare directory fallback (0 sources discovered)
            if model.source_kind == ProjectSourceKind::IncludeInferred && t.sources.is_empty() {
                for h in &model.all_header_files {
                    enqueue_path(h.clone(), &mut queue, &mut visited_keys);
                }
            }
        }

        let mut summaries: HashMap<String, FileSymbolSummary> = HashMap::new();
        let mut to_parse_headers: Vec<(
            String,
            PathBuf,
            String,
            u128,
            u64,
            [u8; 32],
            crate::preprocessor::PruneResult,
            usize,
        )> = Vec::new();
        let mut to_parse_sources: Vec<(
            String,
            PathBuf,
            String,
            u128,
            u64,
            [u8; 32],
            crate::preprocessor::PruneResult,
            usize,
        )> = Vec::new();
        let mut cache_hit_count = 0usize;
        let mut discovered_headers = 0usize;
        let mut bfs_defines = defines_map.clone();
        let mut inc_resolve_cache: HashMap<(String, String), Option<PathBuf>> = HashMap::new();
        let mut bfs_pass = 0usize;

        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let prev_def_count = bfs_defines.len();
            while let Some(abs) = queue.pop_front() {
                let rel = to_workspace_rel(&model.root_dir, &abs);
                if !seen_rel.insert(rel.clone()) {
                    continue;
                }
                let is_hdr = is_header_path(&rel);
                let is_cfg_hdr = is_hdr && is_config_header_name(&rel);

                let (mtime_ns, file_size) = file_mtime_and_size(&abs);
                let mut active_includes: Option<Vec<String>> = None;

                if let Some(prev) = cached_map.get(&rel) {
                    if prev.mtime_ns == mtime_ns && prev.file_size == file_size && mtime_ns != 0 {
                        cache_hit_count += 1;
                        active_includes = Some(prev.includes.clone());
                        if is_cfg_hdr {
                            merge_non_guard_defines(&mut bfs_defines, &prev.all_defines);
                        }
                        summaries.insert(rel.clone(), prev.clone());
                    }
                }

                if active_includes.is_none() {
                    let Some(text) = read_text_auto(&abs) else {
                        continue;
                    };
                    let chash = blake3_bytes(text.as_bytes());
                    if let Some(prev) = cached_map.get(&rel) {
                        if prev.content_hash == chash {
                            let mut updated = prev.clone();
                            updated.mtime_ns = mtime_ns;
                            updated.file_size = file_size;
                            cache_hit_count += 1;
                            active_includes = Some(updated.includes.clone());
                            if is_cfg_hdr {
                                merge_non_guard_defines(&mut bfs_defines, &updated.all_defines);
                            }
                            summaries.insert(rel.clone(), updated);
                        }
                    }
                    if active_includes.is_none() {
                        let pre_def_len = bfs_defines.len();
                        let (pruned, incs, cfg_defs) = extract_active_includes_with_pruned(
                            &text,
                            &bfs_defines,
                            strict_macros,
                            is_cfg_hdr,
                        );
                        if is_cfg_hdr {
                            merge_non_guard_defines(&mut bfs_defines, &cfg_defs);
                        }
                        active_includes = Some(incs);
                        if is_hdr {
                            to_parse_headers.push((
                                rel.clone(),
                                abs.clone(),
                                text,
                                mtime_ns,
                                file_size,
                                chash,
                                pruned,
                                pre_def_len,
                            ));
                        } else {
                            to_parse_sources.push((
                                rel.clone(),
                                abs.clone(),
                                text,
                                mtime_ns,
                                file_size,
                                chash,
                                pruned,
                                pre_def_len,
                            ));
                        }
                    }
                }

                if let Some(incs) = active_includes {
                    for inc in incs {
                        if discovered_headers >= MAX_CLOSURE_HEADERS {
                            break;
                        }
                        if let Some(resolved) = resolve_include_path(
                            &abs,
                            &inc,
                            &include_dirs,
                            &model.root_dir,
                            &mut inc_resolve_cache,
                        ) {
                            if enqueue_path(resolved, &mut queue, &mut visited_keys) {
                                discovered_headers += 1;
                            }
                        }
                    }
                }
            }

            // If `*conf*`/`*cfg*` headers unlocked new macros during BFS, re-scan already-read
            // files in memory so conditional `#include`s that appeared earlier in the queue
            // (e.g. `app.c` popped before `usb_conf.h`) also enter the closure on cold start.
            bfs_pass += 1;
            if bfs_defines.len() == prev_def_count
                || bfs_pass >= 3
                || discovered_headers >= MAX_CLOSURE_HEADERS
            {
                break;
            }
            for (rel, abs, text, _, _, _, _, _) in
                to_parse_sources.iter().chain(to_parse_headers.iter())
            {
                let scan_defs = if is_header_path(rel) && is_config_header_name(rel) {
                    &defines_map
                } else {
                    &bfs_defines
                };
                let (incs, _) = extract_active_includes(text, scan_defs, strict_macros, false);
                for inc in incs {
                    if discovered_headers >= MAX_CLOSURE_HEADERS {
                        break;
                    }
                    if let Some(resolved) = resolve_include_path(
                        abs,
                        &inc,
                        &include_dirs,
                        &model.root_dir,
                        &mut inc_resolve_cache,
                    ) {
                        if enqueue_path(resolved, &mut queue, &mut visited_keys) {
                            discovered_headers += 1;
                        }
                    }
                }
            }
            if queue.is_empty() {
                break;
            }
        }

        let total_files = summaries.len() + to_parse_headers.len() + to_parse_sources.len();
        on_progress(IndexProgressPayload {
            percent: 20,
            stage: "比对文件指纹与增量缓存...".to_string(),
            detail: format!("Target 闭包共 {} 个 C/C++ 文件 (缓存命中 {})", total_files, cache_hit_count),
            indexed_files: cache_hit_count,
            total_files,
        });

        // Controlled rayon threadpool (max(1, cpus / 2), capped at 6) to avoid CPU spikes!
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2);
        let threads = (cpus / 2).clamp(1, 6);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .ok();

        let empty_consts = HashMap::new();
        let empty_vars = HashMap::new();
        let empty_classes = HashMap::new();
        let final_bfs_def_len = bfs_defines.len();

        if !to_parse_headers.is_empty() {
            on_progress(IndexProgressPayload {
                percent: 35,
                stage: format!("并行解析头文件类型与宏定义 ({} 个变更)...", to_parse_headers.len()),
                detail: String::new(),
                indexed_files: cache_hit_count,
                total_files,
            });
            let parse_one_hdr = |(rel, abs, text, mt, sz, ch, pre, pre_len): &(
                String,
                PathBuf,
                String,
                u128,
                u64,
                [u8; 32],
                crate::preprocessor::PruneResult,
                usize,
            )| {
                let is_cfg = is_config_header_name(rel);
                let hdr_defs = if is_cfg { &defines_map } else { &bfs_defines };
                let reuse_pre = if !is_cfg && *pre_len == final_bfs_def_len {
                    Some(pre)
                } else {
                    None
                };
                parse_file_summary_with_context(
                    rel,
                    abs,
                    text,
                    *mt,
                    *sz,
                    *ch,
                    hdr_defs,
                    strict_macros,
                    &empty_consts,
                    &empty_vars,
                    &empty_classes,
                    reuse_pre,
                )
            };
            let parsed_hdrs: Vec<FileSymbolSummary> = if let Some(ref p) = pool {
                p.install(|| to_parse_headers.par_iter().map(parse_one_hdr).collect())
            } else {
                to_parse_headers.iter().map(parse_one_hdr).collect()
            };
            for s in parsed_hdrs {
                summaries.insert(s.rel_file.clone(), s);
            }
        }

        // Gather global constants, header var types, and C++ class member fields for source parsing
        let mut ext_consts: HashMap<String, i64> = HashMap::new();
        let mut ext_var_types: HashMap<String, String> = HashMap::new();
        for s in summaries.values() {
            for (k, v) in &s.const_macros {
                ext_consts.entry(k.clone()).or_insert(*v);
            }
            for g in &s.globals {
                if !g.base_type.is_empty() {
                    ext_var_types.entry(g.name.clone()).or_insert_with(|| g.base_type.clone());
                }
            }
        }
        let ext_class_fields = collect_class_fields_from_summaries(&summaries);

        if !to_parse_sources.is_empty() {
            on_progress(IndexProgressPayload {
                percent: 65,
                stage: format!("并行解析 C/C++ 源码 AST ({} 个变更)...", to_parse_sources.len()),
                detail: String::new(),
                indexed_files: cache_hit_count + to_parse_headers.len(),
                total_files,
            });
            let per_file_flags_by_key: HashMap<String, Vec<String>> = model
                .active_target()
                .map(|t| {
                    t.per_file_flags
                        .iter()
                        .map(|(p, flags)| (path_dedup_key(p), flags.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let parse_one_source = |(rel, abs, text, mt, sz, ch, pre, pre_len): &(
                String,
                PathBuf,
                String,
                u128,
                u64,
                [u8; 32],
                crate::preprocessor::PruneResult,
                usize,
            )| {
                let tu_defs_owned = apply_per_file_flags(&bfs_defines, abs, &per_file_flags_by_key);
                let eff_defs = tu_defs_owned.as_ref().unwrap_or(&bfs_defines);
                let reuse_pre = if tu_defs_owned.is_none() && *pre_len == final_bfs_def_len {
                    Some(pre)
                } else {
                    None
                };
                parse_file_summary_with_context(
                    rel,
                    abs,
                    text,
                    *mt,
                    *sz,
                    *ch,
                    eff_defs,
                    strict_macros,
                    &ext_consts,
                    &ext_var_types,
                    &ext_class_fields,
                    reuse_pre,
                )
            };
            let parsed_srcs: Vec<FileSymbolSummary> = if let Some(ref p) = pool {
                p.install(|| to_parse_sources.par_iter().map(parse_one_source).collect())
            } else {
                to_parse_sources.iter().map(parse_one_source).collect()
            };
            for s in parsed_srcs {
                summaries.insert(s.rel_file.clone(), s);
            }
        }

        if cancel.load(Ordering::Relaxed) {
            return None;
        }

        if !to_parse_headers.is_empty() || !to_parse_sources.is_empty() {
            let _ = save_cache_merged(&cache_dir, def_hash, &summaries);
        }

        on_progress(IndexProgressPayload {
            percent: 88,
            stage: "构建四级作用域调用图与隐式回调缝合...".to_string(),
            detail: String::new(),
            indexed_files: total_files,
            total_files,
        });

        let su_stacks = scan_su_stack_usage_files(&model.root_dir);
        let graph = SymbolGraph::build(&model, &summaries, &su_stacks);

        let payload = IndexReadyPayload {
            domain_profile: model.domain_profile,
            source_kind: model.source_kind,
            total_files: summaries.len(),
            total_symbols: graph.nodes.len(),
            total_edges: graph.edges.len(),
            cache_hit_count,
            elapsed_ms: started.elapsed().as_millis() as u64,
            active_target: model
                .active_target()
                .map(|t| t.name.clone())
                .unwrap_or_default(),
            available_targets: model.targets.iter().map(|t| t.name.clone()).collect(),
            su_calibrated_count: graph.su_calibrated_count,
        };

        on_progress(IndexProgressPayload {
            percent: 100,
            stage: "FlowSight 索引就绪".to_string(),
            detail: format!(
                "{} 个符号 · {} 条关系边 (缓存命中 {})",
                payload.total_symbols, payload.total_edges, cache_hit_count
            ),
            indexed_files: total_files,
            total_files,
        });

        let engine = Self {
            model,
            cache_dir,
            summaries,
            su_stacks,
            graph,
            cache_writer: AsyncCacheWriter::new(Duration::from_millis(CACHE_DEBOUNCE_MS)),
            last_change_fast_patched: false,
            unsaved_buffers: HashMap::new(),
            unindexable_files: HashSet::new(),
        };
        Some((engine, payload))
    }

    pub fn flush_cache(&self) {
        self.cache_writer.flush();
    }

    pub fn last_change_fast_patched(&self) -> bool {
        self.last_change_fast_patched
    }

    pub fn can_lazy_index(&self, file_path: &str) -> bool {
        let abs_raw = {
            let p = Path::new(file_path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.model.root_dir.join(p)
            }
        };
        let key = path_dedup_key(&abs_raw);
        if self.unindexable_files.contains(&key) {
            return false;
        }
        let ext = abs_raw.extension().and_then(|s| s.to_str()).unwrap_or("");
        if !is_source_ext(ext) && !is_header_ext(ext) {
            return false;
        }
        abs_raw.is_file()
    }

    /// Lazily index a C/C++ source or header file (plus its missing `#include` closure)
    /// when the user opens or places the cursor in a file not covered by initial Target closure.
    pub fn ensure_file_indexed(&mut self, file_path: &str) -> bool {
        let abs_raw = {
            let p = Path::new(file_path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.model.root_dir.join(p)
            }
        };
        let dedup_key = path_dedup_key(&abs_raw);
        if !abs_raw.is_file() {
            self.unindexable_files.insert(dedup_key);
            return false;
        }
        let ext = abs_raw.extension().and_then(|s| s.to_str()).unwrap_or("");
        if !is_source_ext(ext) && !is_header_ext(ext) {
            self.unindexable_files.insert(dedup_key);
            return false;
        }
        let abs = fs::canonicalize(&abs_raw).unwrap_or(abs_raw);
        let rel = to_workspace_rel(&self.model.root_dir, &abs);
        if self.summaries.contains_key(&rel) {
            return false;
        }
        let ok = self.did_change_file(file_path, None).is_ok();
        if !ok {
            self.unindexable_files.insert(dedup_key);
        }
        ok
    }

    /// Incremental single-file reparse (< 5ms) when a file is edited or saved in VS Code.
    /// Uses content-hash short-circuiting, O(1-file) local graph patching when the file's
    /// global interface is unchanged, and debounced background cache persistence.
    pub fn did_change_file(
        &mut self,
        file_path: &str,
        content_override: Option<&str>,
    ) -> Result<(usize, u64), String> {
        let started = Instant::now();
        let abs_raw = {
            let p = Path::new(file_path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.model.root_dir.join(p)
            }
        };
        let abs = fs::canonicalize(&abs_raw).unwrap_or(abs_raw);
        self.unindexable_files.remove(&path_dedup_key(&abs));
        let rel = to_workspace_rel(&self.model.root_dir, &abs);
        let text = match content_override {
            Some(c) => c.to_string(),
            None => read_text_auto(&abs).ok_or_else(|| format!("Cannot read file: {}", file_path))?,
        };
        let (mtime_ns, file_size) = file_mtime_and_size(&abs);
        let chash = blake3_bytes(text.as_bytes());

        // Fast short-circuit if file content did not actually change (e.g. repeated Ctrl+S)
        if let Some(prev) = self.summaries.get_mut(&rel) {
            if prev.content_hash == chash {
                prev.mtime_ns = mtime_ns;
                prev.file_size = file_size;
                self.last_change_fast_patched = true;
                return Ok((prev.functions.len(), started.elapsed().as_millis() as u64));
            }
        }

        let active_defines: Vec<(String, Option<String>)> = self
            .model
            .active_target()
            .map(|t| t.defines.clone())
            .unwrap_or_default();
        let mut effective_defines: HashMap<String, Option<String>> =
            active_defines.iter().cloned().collect();
        let strict_macros = !effective_defines.is_empty();
        inject_target_builtin_defines(&mut effective_defines, &self.model);
        // Keep `*conf*`/`*cfg*` header defines consistent with cold-start BFS
        // (skip `rel` itself so a config header never self-prunes `#ifndef` defaults/guards).
        for (h_rel, h_sum) in &self.summaries {
            if h_rel != &rel && is_header_path(h_rel) && is_config_header_name(h_rel) {
                merge_non_guard_defines(&mut effective_defines, &h_sum.all_defines);
            }
        }

        // Pull in any newly `#include`d headers that are not yet indexed in `self.summaries`
        let include_dirs: Vec<PathBuf> = self
            .model
            .active_target()
            .map(|t| t.include_dirs.clone())
            .unwrap_or_default();
        let mut inc_resolve_cache: HashMap<(String, String), Option<PathBuf>> = HashMap::new();
        let mut newly_indexed_headers: Vec<(String, FileSymbolSummary)> = Vec::new();
        let mut extra_consts = self.graph.const_map.clone();
        let mut extra_var_types = self.graph.var_types.clone();

        let (initial_incs, _) =
            extract_active_includes(&text, &effective_defines, strict_macros, false);
        let mut pending_hdrs: VecDeque<PathBuf> = VecDeque::new();
        let mut seen_new_keys: HashSet<String> = HashSet::new();
        for inc in initial_incs {
            if let Some(resolved) =
                resolve_include_path(&abs, &inc, &include_dirs, &self.model.root_dir, &mut inc_resolve_cache)
            {
                let h_rel = to_workspace_rel(&self.model.root_dir, &resolved);
                if !self.summaries.contains_key(&h_rel) && seen_new_keys.insert(path_dedup_key(&resolved)) {
                    pending_hdrs.push_back(resolved);
                }
            }
        }

        while let Some(h_abs) = pending_hdrs.pop_front() {
            if newly_indexed_headers.len() >= 256 {
                break;
            }
            let h_rel = to_workspace_rel(&self.model.root_dir, &h_abs);
            if self.summaries.contains_key(&h_rel) {
                continue;
            }
            let Some(h_text) = read_text_auto(&h_abs) else {
                continue;
            };
            let (h_mt, h_sz) = file_mtime_and_size(&h_abs);
            let h_chash = blake3_bytes(h_text.as_bytes());
            let h_sum = parse_file_summary(
                &h_rel,
                &h_abs,
                &h_text,
                h_mt,
                h_sz,
                h_chash,
                &effective_defines,
                strict_macros,
                &extra_consts,
                &extra_var_types,
            );
            if is_header_path(&h_rel) && is_config_header_name(&h_rel) {
                merge_non_guard_defines(&mut effective_defines, &h_sum.all_defines);
            }
            for (k, v) in &h_sum.const_macros {
                extra_consts.entry(k.clone()).or_insert(*v);
            }
            for g in &h_sum.globals {
                if !g.base_type.is_empty() {
                    extra_var_types
                        .entry(g.name.clone())
                        .or_insert_with(|| g.base_type.clone());
                }
            }
            for sub_inc in &h_sum.includes {
                if let Some(resolved) = resolve_include_path(
                    &h_abs,
                    sub_inc,
                    &include_dirs,
                    &self.model.root_dir,
                    &mut inc_resolve_cache,
                ) {
                    let sub_rel = to_workspace_rel(&self.model.root_dir, &resolved);
                    if !self.summaries.contains_key(&sub_rel)
                        && seen_new_keys.insert(path_dedup_key(&resolved))
                    {
                        pending_hdrs.push_back(resolved);
                    }
                }
            }
            self.summaries.insert(h_rel.clone(), h_sum.clone());
            newly_indexed_headers.push((h_rel, h_sum));
        }

        let per_file_flags_by_key: HashMap<String, Vec<String>> = self
            .model
            .active_target()
            .map(|t| {
                t.per_file_flags
                    .iter()
                    .map(|(p, flags)| (path_dedup_key(p), flags.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let tu_defs_owned = apply_per_file_flags(&effective_defines, &abs, &per_file_flags_by_key);
        let parse_defs = tu_defs_owned.as_ref().unwrap_or(&effective_defines);
        let ext_class_fields = collect_class_fields_from_summaries(&self.summaries);

        let sum = parse_file_summary_with_context(
            &rel,
            &abs,
            &text,
            mtime_ns,
            file_size,
            chash,
            parse_defs,
            strict_macros,
            &extra_consts,
            &extra_var_types,
            &ext_class_fields,
            None,
        );
        let updated_symbols = sum.functions.len();
        if let Some(ov) = content_override {
            self.unsaved_buffers.insert(rel.clone(), ov.to_string());
        } else {
            self.unsaved_buffers.remove(&rel);
        }
        let old_sum = self.summaries.insert(rel.clone(), sum.clone());

        // When a header changes, re-parse dependent TUs/headers that include it (bounded to 128)
        // using freshly rebuilt `const_map` and `var_types` (so deleted macros/globals don't linger)
        // and preserving any unsaved editor buffers in `self.unsaved_buffers`.
        let mut reparsed_dependents: Vec<(String, FileSymbolSummary)> = Vec::new();
        if is_header_path(&rel) {
            if is_config_header_name(&rel) {
                merge_non_guard_defines(&mut effective_defines, &sum.all_defines);
            }
            let mut fresh_consts: HashMap<String, i64> = HashMap::new();
            let mut fresh_var_types: HashMap<String, String> = HashMap::new();
            for s in self.summaries.values() {
                for (k, v) in &s.const_macros {
                    fresh_consts.entry(k.clone()).or_insert(*v);
                }
                for g in &s.globals {
                    if !g.base_type.is_empty() {
                        fresh_var_types
                            .entry(g.name.clone())
                            .or_insert_with(|| g.base_type.clone());
                    }
                }
            }
            let fresh_class_fields = collect_class_fields_from_summaries(&self.summaries);
            let dependents = collect_reverse_include_dependents(
                &rel,
                &self.graph.file_includes_resolved,
                128,
            );
            for dep_rel in dependents {
                let Some(dep_abs) = self.summaries.get(&dep_rel).map(|s| s.abs_path.clone()) else {
                    continue;
                };
                let Some(dep_text) = self
                    .unsaved_buffers
                    .get(&dep_rel)
                    .cloned()
                    .or_else(|| read_text_auto(&dep_abs))
                else {
                    continue;
                };
                let (dep_mt, dep_sz) = file_mtime_and_size(&dep_abs);
                let dep_chash = blake3_bytes(dep_text.as_bytes());
                let dep_tu_defs =
                    apply_per_file_flags(&effective_defines, &dep_abs, &per_file_flags_by_key);
                let dep_defs = dep_tu_defs.as_ref().unwrap_or(&effective_defines);
                let dep_sum = parse_file_summary_with_context(
                    &dep_rel,
                    &dep_abs,
                    &dep_text,
                    dep_mt,
                    dep_sz,
                    dep_chash,
                    dep_defs,
                    strict_macros,
                    &fresh_consts,
                    &fresh_var_types,
                    &fresh_class_fields,
                    None,
                );
                self.summaries.insert(dep_rel.clone(), dep_sum.clone());
                reparsed_dependents.push((dep_rel, dep_sum));
            }
        }

        let patched = if newly_indexed_headers.is_empty() && reparsed_dependents.is_empty() {
            if let Some(ref prev) = old_sum {
                self.graph
                    .try_patch_single_file(&rel, prev, &sum, &self.su_stacks, &self.summaries)
            } else {
                false
            }
        } else {
            false
        };

        self.last_change_fast_patched = patched;
        if !patched {
            self.graph = SymbolGraph::build(&self.model, &self.summaries, &self.su_stacks);
        }

        if content_override.is_none() {
            let def_hash = compute_effective_cache_key(&self.model);
            for (h_rel, h_sum) in newly_indexed_headers {
                self.cache_writer
                    .schedule_dirty(&self.cache_dir, def_hash, h_rel, h_sum);
            }
            for (d_rel, d_sum) in reparsed_dependents {
                self.cache_writer
                    .schedule_dirty(&self.cache_dir, def_hash, d_rel, d_sum);
            }
            self.cache_writer
                .schedule_dirty(&self.cache_dir, def_hash, rel, sum);
        }

        Ok((updated_symbols, started.elapsed().as_millis() as u64))
    }

    pub fn did_create_file(&mut self, file_path: &str) -> Result<(usize, u64), String> {
        let abs_raw = {
            let p = Path::new(file_path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.model.root_dir.join(p)
            }
        };
        let abs = fs::canonicalize(&abs_raw).unwrap_or(abs_raw);
        let ext = abs
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_hdr = crate::project_db::is_header_ext(&ext);
        let is_src = crate::project_db::is_source_ext(&ext);
        if !is_hdr && !is_src {
            return Ok((0, 0));
        }
        if let Some(target) = self.model.targets.get_mut(self.model.active_target_index) {
            if is_hdr {
                if !target.headers.contains(&abs) {
                    target.headers.push(abs.clone());
                }
            } else if !target.sources.contains(&abs) {
                target.sources.push(abs.clone());
            }
        }
        if is_hdr {
            if !self.model.all_header_files.contains(&abs) {
                self.model.all_header_files.push(abs);
            }
        } else if !self.model.all_source_files.contains(&abs) {
            self.model.all_source_files.push(abs);
        }
        self.did_change_file(file_path, None)
    }

    pub fn did_delete_file(&mut self, file_path: &str) -> Result<(usize, u64), String> {
        let started = Instant::now();
        let abs_raw = {
            let p = Path::new(file_path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.model.root_dir.join(p)
            }
        };
        let abs = fs::canonicalize(&abs_raw).unwrap_or_else(|_| {
            if let (Some(parent), Some(fname)) = (abs_raw.parent(), abs_raw.file_name()) {
                if let Ok(canon_parent) = fs::canonicalize(parent) {
                    return canon_parent.join(fname);
                }
            }
            abs_raw
        });
        let rel = to_workspace_rel(&self.model.root_dir, &abs);
        self.unsaved_buffers.remove(&rel);
        self.summaries.remove(&rel);
        // Also remove any summary whose canonical/normalized abs_path matches
        let del_key = path_dedup_key(&abs);
        self.summaries.retain(|_, s| path_dedup_key(&s.abs_path) != del_key);
        for t in &mut self.model.targets {
            t.sources.retain(|p| p != &abs && path_dedup_key(p) != del_key && to_workspace_rel(&self.model.root_dir, p) != rel);
            t.headers.retain(|p| p != &abs && path_dedup_key(p) != del_key && to_workspace_rel(&self.model.root_dir, p) != rel);
        }
        self.model
            .all_source_files
            .retain(|p| p != &abs && path_dedup_key(p) != del_key && to_workspace_rel(&self.model.root_dir, p) != rel);
        self.model
            .all_header_files
            .retain(|p| p != &abs && path_dedup_key(p) != del_key && to_workspace_rel(&self.model.root_dir, p) != rel);

        // If a header was deleted, reparse its reverse dependents so stale pruned branches/macros clear
        if is_header_path(&rel) {
            let active_defines: Vec<(String, Option<String>)> = self
                .model
                .active_target()
                .map(|t| t.defines.clone())
                .unwrap_or_default();
            let mut eff_defs: HashMap<String, Option<String>> = active_defines.iter().cloned().collect();
            let strict_macros = !eff_defs.is_empty();
            inject_target_builtin_defines(&mut eff_defs, &self.model);
            for (h_rel, h_sum) in &self.summaries {
                if is_header_path(h_rel) && is_config_header_name(h_rel) {
                    merge_non_guard_defines(&mut eff_defs, &h_sum.all_defines);
                }
            }
            let mut fresh_consts: HashMap<String, i64> = HashMap::new();
            let mut fresh_var_types: HashMap<String, String> = HashMap::new();
            for s in self.summaries.values() {
                for (k, v) in &s.const_macros {
                    fresh_consts.entry(k.clone()).or_insert(*v);
                }
                for g in &s.globals {
                    if !g.base_type.is_empty() {
                        fresh_var_types
                            .entry(g.name.clone())
                            .or_insert_with(|| g.base_type.clone());
                    }
                }
            }
            let dependents = collect_reverse_include_dependents(
                &rel,
                &self.graph.file_includes_resolved,
                128,
            );
            for dep_rel in dependents {
                let Some(dep_abs) = self.summaries.get(&dep_rel).map(|s| s.abs_path.clone()) else {
                    continue;
                };
                let Some(dep_text) = self
                    .unsaved_buffers
                    .get(&dep_rel)
                    .cloned()
                    .or_else(|| read_text_auto(&dep_abs))
                else {
                    continue;
                };
                let (dep_mt, dep_sz) = file_mtime_and_size(&dep_abs);
                let dep_chash = blake3_bytes(dep_text.as_bytes());
                let dep_sum = parse_file_summary(
                    &dep_rel,
                    &dep_abs,
                    &dep_text,
                    dep_mt,
                    dep_sz,
                    dep_chash,
                    &eff_defs,
                    strict_macros,
                    &fresh_consts,
                    &fresh_var_types,
                );
                self.summaries.insert(dep_rel, dep_sum);
            }
        }

        self.graph = SymbolGraph::build(&self.model, &self.summaries, &self.su_stacks);
        self.last_change_fast_patched = false;
        let def_hash = compute_effective_cache_key(&self.model);
        self.cache_writer
            .schedule_delete(&self.cache_dir, def_hash, rel);
        Ok((self.graph.nodes.len(), started.elapsed().as_millis() as u64))
    }

    pub fn switch_target(&mut self, target_name: &str) -> Result<IndexReadyPayload, String> {
        let started = Instant::now();
        self.flush_cache();
        let idx = self
            .model
            .targets
            .iter()
            .position(|t| t.name == target_name)
            .ok_or_else(|| format!("Target not found: {}", target_name))?;
        self.model.active_target_index = idx;

        let cache_dir = self.cache_dir.clone();
        let model = self.model.clone();
        let (new_engine, mut payload) = Self::build_from_model(model, cache_dir, |_| {});
        *self = new_engine;
        payload.elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(payload)
    }

    pub fn synthesize_cdb(&self, out_dir: Option<&Path>) -> Result<PathBuf, String> {
        let target_dir = out_dir
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| self.cache_dir.join("cdb"));
        synthesize_compile_commands(&self.model, None, &target_dir)
    }

    pub fn synthesize_cdb_detailed(&self, out_dir: Option<&Path>) -> Result<(PathBuf, usize, String), String> {
        let target_dir = out_dir
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| self.cache_dir.join("cdb"));
        crate::project_db::synthesize_compile_commands_detailed(&self.model, None, &target_dir)
    }

    pub fn synthesize_cdb_with_driver(
        &self,
        out_dir: Option<&Path>,
    ) -> Result<(PathBuf, usize, String, Option<String>), String> {
        let (path, count, driver) = self.synthesize_cdb_detailed(out_dir)?;
        let query_driver = crate::project_db::detect_query_driver(&driver);
        Ok((path, count, driver, query_driver))
    }

    pub fn resolve_at_cursor(
        &self,
        file_path: &str,
        line_1based: usize,
        col_0based: usize,
    ) -> CursorResolveResponse {
        self.graph.resolve_at_cursor(file_path, line_1based, col_0based)
    }

    pub fn resolve_at_cursor_with_word(
        &self,
        file_path: &str,
        line_1based: usize,
        col_0based: usize,
        word_at_cursor: Option<&str>,
    ) -> CursorResolveResponse {
        self.graph
            .resolve_at_cursor_with_word(file_path, line_1based, col_0based, word_at_cursor)
    }

    pub fn resolve_word_fallback(
        &self,
        file_path: &str,
        word_at_cursor: &str,
    ) -> Option<CursorResolveResponse> {
        self.graph.resolve_word_fallback(file_path, word_at_cursor)
    }

    pub fn inspect_global_var(&self, name: &str) -> Option<crate::types::GlobalVarInspectionDto> {
        self.graph.inspect_global_var(name)
    }

    pub fn inspect_type_layout(&self, name: &str) -> Option<crate::types::TypeLayoutDto> {
        self.graph.inspect_type_layout(name)
    }

    pub fn inspect_type_layout_with_arch(
        &self,
        name: &str,
        arch_bits: Option<u8>,
    ) -> Option<crate::types::TypeLayoutDto> {
        self.graph.inspect_type_layout_with_arch(name, arch_bits)
    }

    pub fn get_hover_info(
        &self,
        file_path: &str,
        line_1based: usize,
        col_0based: usize,
        word: &str,
    ) -> Option<crate::types::HoverInfoDto> {
        self.graph.get_hover_info(file_path, line_1based, col_0based, word)
    }

    pub fn get_butterfly_slice(
        &self,
        center_symbol_id: &str,
        upstream_depth: usize,
        downstream_depth: usize,
        max_nodes_per_side: usize,
        include_bind_edges: bool,
    ) -> Option<ButterflySliceResponse> {
        self.graph.get_butterfly_slice(
            center_symbol_id,
            upstream_depth,
            downstream_depth,
            max_nodes_per_side,
            include_bind_edges,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_butterfly_slice_with_expansions(
        &self,
        center_symbol_id: &str,
        upstream_depth: usize,
        downstream_depth: usize,
        max_nodes_per_side: usize,
        include_bind_edges: bool,
        extra_expanded_upstream: &[String],
        extra_expanded_downstream: &[String],
    ) -> Option<ButterflySliceResponse> {
        self.graph.get_butterfly_slice_with_expansions(
            center_symbol_id,
            upstream_depth,
            downstream_depth,
            max_nodes_per_side,
            include_bind_edges,
            extra_expanded_upstream,
            extra_expanded_downstream,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_butterfly_slice_filtered(
        &self,
        center_symbol_id: &str,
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
        self.graph.get_butterfly_slice_filtered(
            center_symbol_id,
            upstream_depth,
            downstream_depth,
            max_nodes_per_side,
            include_bind_edges,
            extra_expanded_upstream,
            extra_expanded_downstream,
            exclude_name_substrings,
            exclude_dir_prefixes,
            exclude_external,
        )
    }

    pub fn find_paths(
        &self,
        from_symbol_id: &str,
        to_symbol_id: &str,
        max_hops: usize,
        max_paths: usize,
        include_bind_edges: bool,
    ) -> Result<crate::types::PathFinderResponse, String> {
        self.graph.find_paths(
            from_symbol_id,
            to_symbol_id,
            max_hops,
            max_paths,
            include_bind_edges,
        )
    }

    pub fn list_entries(&self) -> &[FeatureEntryDto] {
        &self.graph.entries
    }

    pub fn get_feature_chain(
        &self,
        root_symbol_id: &str,
        max_depth: usize,
        layer_overrides: &HashMap<String, ArchLayer>,
        su_text: Option<&str>,
    ) -> Result<FeatureChainResponse, String> {
        self.get_feature_chain_with_budget(root_symbol_id, max_depth, layer_overrides, su_text, None)
    }

    pub fn get_feature_chain_with_budget(
        &self,
        root_symbol_id: &str,
        max_depth: usize,
        layer_overrides: &HashMap<String, ArchLayer>,
        su_text: Option<&str>,
        budget_override: Option<u32>,
    ) -> Result<FeatureChainResponse, String> {
        let extra_su = su_text.map(parse_su_text).unwrap_or_default();
        crate::stack_porting::build_feature_chain_with_budget(
            &self.graph,
            &self.model,
            root_symbol_id,
            max_depth,
            120,
            layer_overrides,
            &extra_su,
            budget_override,
        )
    }

    pub fn export_porting_bundle(
        &self,
        root_symbol_id: &str,
        layer_overrides: &HashMap<String, ArchLayer>,
        export_dir: Option<&Path>,
    ) -> Result<PortingBundleResponse, String> {
        generate_porting_bundle(
            &self.graph,
            &self.model,
            root_symbol_id,
            layer_overrides,
            export_dir,
        )
    }

    pub fn codelens_for_file(&self, file_path: &str) -> Vec<CodeLensItemDto> {
        self.graph.codelens_for_file(file_path)
    }

    pub fn search_symbols(&self, query: &str, limit: usize) -> Vec<SymbolNodeDto> {
        let q = query.trim().to_ascii_lowercase();
        let mut hits: Vec<(&SymbolNodeDto, i32)> = self
            .graph
            .nodes
            .values()
            .filter(|n| !n.is_external)
            .filter_map(|n| {
                let low_name = n.name.to_ascii_lowercase();
                let low_qual = n.qualified_name.to_ascii_lowercase();
                if q.is_empty() {
                    Some((n, 0))
                } else if low_name == q || low_qual == q {
                    Some((n, 100))
                } else if low_name.starts_with(&q) || low_qual.starts_with(&q) {
                    Some((n, 80))
                } else if low_qual.contains(&q) || low_name.contains(&q) {
                    Some((n, 60))
                } else if n.file.to_ascii_lowercase().contains(&q) {
                    Some((n, 40))
                } else {
                    None
                }
            })
            .collect();
        hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
        hits.into_iter().take(limit).map(|(n, _)| n.clone()).collect()
    }
}

fn path_dedup_key(p: &Path) -> String {
    let norm = normalize_slash(p);
    #[cfg(windows)]
    {
        norm.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        norm
    }
}

fn collect_class_fields_from_summaries(
    summaries: &HashMap<String, FileSymbolSummary>,
) -> HashMap<String, HashMap<String, String>> {
    use crate::types::TypeKind;
    let mut out: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut base_links: Vec<(String, Vec<String>)> = Vec::new();
    for s in summaries.values() {
        for td in &s.type_defs {
            if matches!(td.kind, TypeKind::Class | TypeKind::Struct) {
                let short_cls = td.name.rsplit("::").next().unwrap_or(&td.name).to_string();
                if !td.fields.is_empty() {
                    for key in [td.name.as_str(), short_cls.as_str()] {
                        let entry = out.entry(key.to_string()).or_default();
                        for fld in &td.fields {
                            entry
                                .entry(fld.name.clone())
                                .or_insert_with(|| fld.base_type.clone());
                        }
                    }
                }
                if !td.base_classes.is_empty() {
                    base_links.push((short_cls, td.base_classes.clone()));
                    if td.name.contains("::") {
                        base_links.push((td.name.clone(), td.base_classes.clone()));
                    }
                }
            }
        }
    }
    // Propagate inherited base-class fields (up to 3 inheritance hops)
    for _ in 0..3 {
        let mut changed = false;
        for (cls, bases) in &base_links {
            let mut inherited: Vec<(String, String)> = Vec::new();
            for b in bases {
                let short_b = b.rsplit("::").next().unwrap_or(b);
                if let Some(bfields) = out.get(b).or_else(|| out.get(short_b)) {
                    for (fk, fv) in bfields {
                        inherited.push((fk.clone(), fv.clone()));
                    }
                }
            }
            if !inherited.is_empty() {
                let dst = out.entry(cls.clone()).or_default();
                for (fk, fv) in inherited {
                    if !dst.contains_key(&fk) {
                        dst.insert(fk, fv);
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    out
}

pub(crate) fn to_workspace_rel(root_dir: &Path, abs: &Path) -> String {
    if let Ok(sub) = abs.strip_prefix(root_dir) {
        return normalize_slash(sub);
    }
    let norm_root = normalize_slash(root_dir);
    let norm_abs = normalize_slash(abs);
    let prefix = format!("{}/", norm_root.trim_end_matches('/'));
    #[cfg(windows)]
    {
        if norm_abs
            .to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase())
        {
            return norm_abs[prefix.len()..].to_string();
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(rest) = norm_abs.strip_prefix(&prefix) {
            return rest.to_string();
        }
    }
    norm_abs
}

fn inject_target_builtin_defines(
    defines: &mut HashMap<String, Option<String>>,
    model: &WorkspaceProjectModel,
) {
    use crate::types::{CompilerFlavor, DomainProfile};
    let Some(t) = model.active_target() else {
        return;
    };
    let mut insert_if_absent = |k: &str, v: &str| {
        defines
            .entry(k.to_string())
            .or_insert_with(|| Some(v.to_string()));
    };
    match t.compiler_flavor {
        CompilerFlavor::Gcc | CompilerFlavor::KernelGcc => {
            insert_if_absent("__GNUC__", "12");
            insert_if_absent("__GNUC_MINOR__", "2");
        }
        CompilerFlavor::Clang | CompilerFlavor::Armclang => {
            insert_if_absent("__clang__", "1");
            insert_if_absent("__GNUC__", "4");
        }
        CompilerFlavor::Armcc => {
            insert_if_absent("__CC_ARM", "1");
        }
        CompilerFlavor::IarArm | CompilerFlavor::IarRl78 => {
            insert_if_absent("__ICCARM__", "1");
        }
        CompilerFlavor::Msvc => {
            insert_if_absent("_MSC_VER", "1930");
            insert_if_absent("_WIN32", "1");
            if t.arch_bits >= 64 {
                insert_if_absent("_WIN64", "1");
            }
        }
        CompilerFlavor::Unknown => {}
    }
    if t.arch_bits == 32 && matches!(model.domain_profile, DomainProfile::EmbeddedMcu) {
        insert_if_absent("__arm__", "1");
    }
    if matches!(model.domain_profile, DomainProfile::LinuxKernel) {
        insert_if_absent("__KERNEL__", "1");
        insert_if_absent("__linux__", "1");
    }
}

fn is_header_path(rel: &str) -> bool {
    Path::new(rel)
        .extension()
        .and_then(|s| s.to_str())
        .map(crate::project_db::is_header_ext)
        .unwrap_or(false)
}

fn is_config_header_name(rel: &str) -> bool {
    let fname = Path::new(rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    fname.contains("conf")
        || fname.contains("cfg")
        || matches!(
            fname.as_str(),
            "lwipopts.h" | "board.h" | "platform.h" | "defs.h" | "features.h" | "version.h" | "autoconf.h"
        )
}

fn apply_per_file_flags(
    base_defines: &HashMap<String, Option<String>>,
    abs_path: &Path,
    per_file_flags_by_key: &HashMap<String, Vec<String>>,
) -> Option<HashMap<String, Option<String>>> {
    let flags = per_file_flags_by_key.get(&path_dedup_key(abs_path))?;
    if flags.is_empty() {
        return None;
    }
    let mut merged = base_defines.clone();
    let mut changed = false;
    for flag in flags {
        if let Some(rest) = flag.strip_prefix("-D") {
            changed = true;
            if let Some((k, v)) = rest.split_once('=') {
                merged.insert(k.trim().to_string(), Some(v.trim().to_string()));
            } else {
                merged.insert(rest.trim().to_string(), None);
            }
        } else if let Some(rest) = flag.strip_prefix("-U") {
            changed = true;
            merged.remove(rest.trim());
        } else if let Some(inc_path) = flag.strip_prefix("-include=") {
            if let Some(txt) = read_text_auto(Path::new(inc_path)) {
                let (_, defs) = extract_active_includes(&txt, &merged, false, true);
                merge_non_guard_defines(&mut merged, &defs);
                changed = true;
            }
        }
    }
    if changed { Some(merged) } else { None }
}

fn collect_reverse_include_dependents(
    changed_header_rel: &str,
    inc_graph: &HashMap<String, Vec<String>>,
    limit: usize,
) -> Vec<String> {
    let mut rev: HashMap<&str, Vec<&str>> = HashMap::new();
    for (file, incs) in inc_graph {
        for inc in incs {
            rev.entry(inc.as_str()).or_default().push(file.as_str());
        }
    }
    let mut out = Vec::new();
    let mut visited: HashSet<String> = HashSet::from([changed_header_rel.to_string()]);
    let mut q: VecDeque<String> = VecDeque::from([changed_header_rel.to_string()]);
    while let Some(cur) = q.pop_front() {
        if out.len() >= limit {
            break;
        }
        if let Some(parents) = rev.get(cur.as_str()) {
            for &p in parents {
                if visited.insert(p.to_string()) {
                    out.push(p.to_string());
                    q.push_back(p.to_string());
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
    }
    out
}

fn merge_non_guard_defines(
    dst: &mut HashMap<String, Option<String>>,
    src: &HashMap<String, Option<String>>,
) {
    for (k, v) in src {
        let up = k.to_ascii_uppercase();
        if v.is_none()
            && (up.ends_with("_H") || up.ends_with("_H_") || up.ends_with("_H__") || up.ends_with("_HPP"))
        {
            continue;
        }
        dst.entry(k.clone()).or_insert_with(|| v.clone());
    }
}

fn resolve_file_candidate(cand: PathBuf) -> Option<PathBuf> {
    if cand.is_file() {
        return Some(fs::canonicalize(&cand).unwrap_or(cand));
    }
    #[cfg(not(windows))]
    {
        if let Some(found) = crate::project_db::resolve_case_insensitive_walk(&cand) {
            if found.is_file() {
                return Some(found);
            }
        }
    }
    None
}

fn resolve_include_path(
    from_abs: &Path,
    inc: &str,
    include_dirs: &[PathBuf],
    root_dir: &Path,
    cache: &mut HashMap<(String, String), Option<PathBuf>>,
) -> Option<PathBuf> {
    let inc_clean = inc.trim().replace('\\', "/");
    if inc_clean.is_empty() {
        return None;
    }

    // 1. Relative to current file's parent directory
    if let Some(parent) = from_abs.parent() {
        let pkey = (path_dedup_key(parent), inc_clean.clone());
        if let Some(cached) = cache.get(&pkey) {
            if cached.is_some() {
                return cached.clone();
            }
        } else {
            let res = resolve_file_candidate(parent.join(&inc_clean));
            cache.insert(pkey, res.clone());
            if res.is_some() {
                return res;
            }
        }
    }

    // 2. Active target's ordered `include_dirs` (and workspace root fallback), cached globally
    let gkey = (String::new(), inc_clean.clone());
    if let Some(cached) = cache.get(&gkey) {
        return cached.clone();
    }

    for idir in include_dirs {
        if let Some(found) = resolve_file_candidate(idir.join(&inc_clean)) {
            let res = Some(found);
            cache.insert(gkey, res.clone());
            return res;
        }
    }

    let res = resolve_file_candidate(root_dir.join(&inc_clean));
    cache.insert(gkey, res.clone());
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{DomainProfile, EdgeKind, EdgeRelationType};
    use std::fs;

    #[test]
    fn test_phase2_multi_domain_static_isolation_callbacks_linux_and_cpp() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("drivers")).unwrap();
        fs::create_dir_all(root.join("cpp")).unwrap();

        // Kbuild so LinuxKernel rules trigger as well
        fs::write(
            root.join("Kbuild"),
            "obj-y += drivers/drv_a.o drivers/drv_b.o cpp/transport.o\n",
        )
        .unwrap();

        // Two files both defining `static void helper_hw(void)` - MUST NOT collide!
        fs::write(
            root.join("drivers/drv_a.c"),
            r#"
typedef void (*cb_t)(int);
static cb_t g_cb_a;

static void helper_hw(void) {}

void drv_a_on_rx(int st) {
    helper_hw();
}

static void ll_bind_a(cb_t fn) {
    g_cb_a = fn;
}

void drv_a_reg(cb_t fn) {
    ll_bind_a(fn);
}

void drv_a_irq(void) {
    if (g_cb_a) {
        g_cb_a(0);
    }
}

void drv_a_init(void) {
    drv_a_reg(drv_a_on_rx);
}
"#,
        )
        .unwrap();

        fs::write(
            root.join("drivers/drv_b.c"),
            r#"
struct work_struct { int dummy; };
struct i2c_client { int addr; };
struct i2c_driver {
    int (*probe)(struct i2c_client *);
};

static void helper_hw(void) {}

static void touch_work_fn(struct work_struct *w) {
    helper_hw();
}

static struct work_struct g_touch_work;

static irqreturn_t touch_irq_handler(int irq, void *dev_id) {
    schedule_work(&g_touch_work);
    return 0;
}

static int touch_probe(struct i2c_client *cli) {
    INIT_WORK(&g_touch_work, touch_work_fn);
    devm_request_irq(cli, 10, touch_irq_handler, 0, "touch", cli);
    return 0;
}

static struct i2c_driver touch_driver = {
    .probe = touch_probe,
};
"#,
        )
        .unwrap();

        fs::write(
            root.join("cpp/transport.cpp"),
            r#"
class BusBase {
public:
    virtual void write_byte(int b) {}
};
class SpiBus : public BusBase {
public:
    void write_byte(int b) override {}
};
"#,
        )
        .unwrap();

        let storage = dir.path().join("storage");
        let (model, cache_dir, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        assert_eq!(model.domain_profile, DomainProfile::LinuxKernel);

        let (engine, ready) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});
        assert!(ready.total_symbols >= 9);

        // 1. Static isolation check: drv_a_on_rx -> tu:drivers/drv_a.c#helper_hw (NOT drv_b.c!)
        let on_rx_id = engine
            .graph
            .nodes
            .keys()
            .find(|id| id.contains("drv_a_on_rx"))
            .unwrap()
            .clone();
        let on_rx_slice = engine.get_butterfly_slice(&on_rx_id, 1, 2, 20, true).unwrap();
        assert!(
            on_rx_slice
                .downstream_nodes
                .iter()
                .all(|n| n.file == "drivers/drv_a.c"),
            "static helper_hw must strictly stay in drivers/drv_a.c!"
        );

        // 2. Multi-hop callback: drv_a_irq -> drv_a_on_rx
        assert!(on_rx_slice
            .upstream_nodes
            .iter()
            .any(|n| n.name == "drv_a_irq"));

        // 3. Linux Kernel ops + request_irq + INIT_WORK/schedule_work
        let probe_id = engine
            .graph
            .nodes
            .keys()
            .find(|id| id.contains("touch_probe"))
            .unwrap()
            .clone();
        let probe_slice = engine.get_butterfly_slice(&probe_id, 1, 2, 20, true).unwrap();
        assert!(
            probe_slice
                .upstream_nodes
                .iter()
                .any(|n| n.id.starts_with("virt:ops:i2c_driver.probe")),
            "Linux i2c_driver.probe virtual trigger must be in touch_probe upstream!"
        );

        let irq_id = engine
            .graph
            .nodes
            .keys()
            .find(|id| id.contains("touch_irq_handler"))
            .unwrap()
            .clone();
        let irq_slice = engine.get_butterfly_slice(&irq_id, 1, 2, 20, true).unwrap();
        assert!(
            irq_slice
                .downstream_nodes
                .iter()
                .any(|n| n.name == "touch_work_fn"),
            "schedule_work(&g_touch_work) must stitch to touch_work_fn!"
        );

        // 4. C++ virtual dispatch: BusBase::write_byte -> SpiBus::write_byte
        let base_write = engine
            .graph
            .nodes
            .keys()
            .find(|id| id.contains("BusBase::write_byte"))
            .unwrap()
            .clone();
        let cpp_slice = engine.get_butterfly_slice(&base_write, 1, 1, 20, true).unwrap();
        assert!(cpp_slice
            .edges
            .iter()
            .any(|e| e.relation_type == EdgeRelationType::VirtualCall));

        // 5. Cursor resolution latency < 5ms
        let t0 = Instant::now();
        let cur = engine.resolve_at_cursor("drivers/drv_a.c", 27, 4);
        assert!(cur.focus_symbol.is_some());
        assert!(t0.elapsed().as_millis() < 5);

        // 6. Second open hits 100% cache!
        let (model2, cache_dir2, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (_, ready2) = WorkspaceEngine::build_from_model(model2, cache_dir2, |_| {});
        assert_eq!(ready2.cache_hit_count, ready2.total_files);
    }

    #[test]
    fn test_inline_ifdef_inside_call_args_resolved_in_engine() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/usbd_core.c"),
            "void USBD_Init(void *dev, int core_id, void *desc) { (void)dev; (void)core_id; (void)desc; }\n",
        )
        .unwrap();
        fs::write(
            root.join("src/app.c"),
            r#"
extern void USBD_Init(void *dev, int core_id, void *desc);
static int g_dev, g_desc;
int main(void) {
    USBD_Init(&g_dev,
#ifdef USE_USB_OTG_HS
              1,
#else
              0,
#endif
              &g_desc);
    return 0;
}
"#,
        )
        .unwrap();

        let tmp_cache = tempfile::tempdir().unwrap();
        let (model, cache_dir, _) =
            WorkspaceEngine::prepare_model(root, Some(tmp_cache.path()), None, None);
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});
        let main_node = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "main")
            .expect("main() must exist");
        let usbd_init_node = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "USBD_Init")
            .expect("USBD_Init() must exist");
        let has_edge = engine
            .graph
            .edges
            .values()
            .any(|e| e.source == main_node.id && e.target == usbd_init_node.id);
        assert!(has_edge, "main -> USBD_Init edge must be resolved despite inline #ifdef!");
    }

    #[test]
    fn test_target_header_closure_filters_unrelated_sdk_and_loads_external_inc() {
        let dir = tempfile::tempdir().unwrap();
        let sdk = dir.path();
        fs::create_dir_all(sdk.join("Libraries/MH2030B/inc")).unwrap();
        fs::create_dir_all(sdk.join("Libraries/MH2020/inc")).unwrap();
        fs::create_dir_all(sdk.join("Demos/IAP/src")).unwrap();

        // Active chip headers (with include guards and nested #include + chip selector)
        fs::write(
            sdk.join("Libraries/MH2030B/inc/mh20xx_dispatch.h"),
            r#"
#ifndef MH20XX_DISPATCH_H
#define MH20XX_DISPATCH_H
#if defined(MH2030B)
#include "mh2030b.h"
#elif defined(MH2020)
#include "mh2020.h"
#endif
#endif
"#,
        )
        .unwrap();

        fs::write(
            sdk.join("Libraries/MH2030B/inc/mh2030b.h"),
            r#"
#ifndef MH2030B_H
#define MH2030B_H
#define CHIP_BUF_LEN 128
typedef struct {
    unsigned char buf[CHIP_BUF_LEN];
} chip_frame_t;
static inline void chip_30b_kick(void) {}
#endif
"#,
        )
        .unwrap();

        // Unrelated chip headers (must NOT be indexed!)
        fs::write(
            sdk.join("Libraries/MH2020/inc/mh2020.h"),
            "#ifndef MH2020_H\n#define MH2020_H\n#define CHIP_BUF_LEN 9999\nstatic inline void chip_20_dead(void) {}\n#endif\n",
        )
        .unwrap();
        for i in 0..20 {
            fs::write(
                sdk.join(format!("Libraries/MH2020/inc/unrelated_{}.h", i)),
                format!("static inline void dead_fn_{}(void) {{}}\n", i),
            )
            .unwrap();
        }

        // Unincluded header sitting inside active include dir (for lazy open test)
        let extra_hdr = sdk.join("Libraries/MH2030B/inc/extra_util.h");
        fs::write(
            &extra_hdr,
            "#ifndef EXTRA_UTIL_H\n#define EXTRA_UTIL_H\nstatic inline int util_add(int a, int b) { return a + b; }\n#endif\n",
        )
        .unwrap();

        // Demo source + Keil .uvprojx pointing to external ../../Libraries/MH2030B/inc
        fs::write(
            sdk.join("Demos/IAP/src/main.c"),
            r#"
#include "mh20xx_dispatch.h"
int main(void) {
    chip_frame_t f;
    chip_30b_kick();
    return sizeof(f);
}
"#,
        )
        .unwrap();

        fs::write(
            sdk.join("Demos/IAP/iap.uvprojx"),
            r#"<?xml version="1.0" encoding="UTF-8" standalone="no" ?>
<Project>
  <Targets>
    <Target>
      <TargetName>MH2030B_IAP</TargetName>
      <TargetOption>
        <TargetCommonOption><uAC6>0</uAC6></TargetCommonOption>
        <TargetArmAds>
          <Cads>
            <VariousControls>
              <Define>MH2030B,USE_STDPERIPH_DRIVER</Define>
              <IncludePath>..\..\Libraries\MH2030B\inc</IncludePath>
            </VariousControls>
          </Cads>
        </TargetArmAds>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>App</GroupName>
          <Files>
            <File><FilePath>.\src\main.c</FilePath></File>
          </Files>
        </Group>
      </Groups>
    </Target>
  </Targets>
</Project>
"#,
        )
        .unwrap();

        // Case 1: Open sub-project `Demos/IAP` -> external `../../Libraries/MH2030B/inc` headers MUST be indexed!
        let storage1 = dir.path().join(".storage1");
        let (model1, cache1, _) =
            WorkspaceEngine::prepare_model(&sdk.join("Demos/IAP"), Some(&storage1), None, None);
        let (mut engine1, ready1) = WorkspaceEngine::build_from_model(model1, cache1, |_| {});

        assert_eq!(ready1.total_files, 3, "Only main.c + mh20xx_dispatch.h + mh2030b.h should be indexed");
        assert!(engine1.graph.nodes.values().any(|n| n.name == "chip_30b_kick"));
        assert!(!engine1.graph.nodes.values().any(|n| n.name == "chip_20_dead"));
        assert!(!engine1.graph.nodes.values().any(|n| n.name == "util_add"));
        assert_eq!(engine1.graph.const_map.get("CHIP_BUF_LEN"), Some(&128));

        // On-demand lazy indexing when cursor opens unindexed `extra_util.h`
        let extra_str = extra_hdr.to_string_lossy().to_string();
        assert!(engine1.ensure_file_indexed(&extra_str));
        let cur = engine1.resolve_at_cursor(&extra_str, 3, 20);
        assert_eq!(cur.focus_symbol.as_ref().map(|s| s.name.as_str()), Some("util_add"));

        // Case 2: Open full SDK root -> still ONLY indexes active Keil target closure (3 files, NOT 20 unrelated headers!)
        let storage2 = dir.path().join(".storage2");
        let (model2, cache2, _) = WorkspaceEngine::prepare_model(sdk, Some(&storage2), None, None);
        let (_, ready2) = WorkspaceEngine::build_from_model(model2, cache2, |_| {});
        assert_eq!(ready2.total_files, 3, "SDK root open must NOT scan 20 unrelated chip headers");

        // Warm open hits 100% cache
        let (model3, cache3, _) = WorkspaceEngine::prepare_model(sdk, Some(&storage2), None, None);
        let (_, ready3) = WorkspaceEngine::build_from_model(model3, cache3, |_| {});
        assert_eq!(ready3.cache_hit_count, ready3.total_files);
    }

    #[test]
    fn test_incremental_fast_patch_equivalence_and_async_cache() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("inc")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();

        fs::write(
            root.join("inc/common.h"),
            r#"
#ifndef COMMON_H
#define COMMON_H
typedef struct { int x; int y; } point_t;
extern point_t g_pt;
void leaf_a(void);
void leaf_b(void);
#endif
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/leaf.c"),
            r#"
#include "common.h"
point_t g_pt;
void leaf_a(void) { g_pt.x = 1; }
void leaf_b(void) { g_pt.y = 2; }
"#,
        )
        .unwrap();

        let app_c = root.join("src/app.c");
        let app_v1 = r#"
#include "common.h"
int main(void) {
    leaf_a();
    return 0;
}
"#;
        fs::write(&app_c, app_v1).unwrap();

        let storage = dir.path().join(".storage");
        let (model, cache_dir, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (mut engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        // 1. Repeated save with identical content -> instant no-op short-circuit
        engine.did_change_file(&app_c.to_string_lossy(), None).unwrap();
        assert!(engine.last_change_fast_patched());

        // 2. Edit function body only (switch leaf_a -> leaf_b, add local stack array) -> MUST hit fast-path!
        let app_v2 = r#"
#include "common.h"
int main(void) {
    unsigned char scratch[64];
    scratch[0] = 1;
    leaf_b();
    return scratch[0];
}
"#;
        fs::write(&app_c, app_v2).unwrap();
        engine.did_change_file(&app_c.to_string_lossy(), None).unwrap();
        assert!(
            engine.last_change_fast_patched(),
            "Body-only edit in .c must take O(1-file) fast-patch path!"
        );

        // Verify strict equivalence against fresh full SymbolGraph::build
        let full = SymbolGraph::build(&engine.model, &engine.summaries, &engine.su_stacks);
        assert_eq!(engine.graph.nodes.len(), full.nodes.len());
        for (id, full_node) in &full.nodes {
            let patched_node = engine.graph.nodes.get(id).expect("node id mismatch");
            assert_eq!(patched_node.stack_bytes, full_node.stack_bytes);
            assert_eq!(patched_node.line_start, full_node.line_start);
            assert_eq!(patched_node.line_end, full_node.line_end);
            assert_eq!(
                patched_node.unexpanded_incoming_count,
                full_node.unexpanded_incoming_count
            );
            assert_eq!(
                patched_node.unexpanded_outgoing_count,
                full_node.unexpanded_outgoing_count
            );
        }
        let edge_sig = |g: &SymbolGraph| -> HashSet<(String, String, Option<usize>)> {
            g.edges
                .values()
                .map(|e| (e.source.clone(), e.target.clone(), e.call_site_line))
                .collect()
        };
        assert_eq!(edge_sig(&engine.graph), edge_sig(&full));

        // 3. Edit global interface (add new function) -> MUST safely fall back to full rebuild
        let app_v3 = r#"
#include "common.h"
void extra_helper(void) { leaf_a(); }
int main(void) {
    extra_helper();
    leaf_b();
    return 0;
}
"#;
        fs::write(&app_c, app_v3).unwrap();
        engine.did_change_file(&app_c.to_string_lossy(), None).unwrap();
        assert!(
            !engine.last_change_fast_patched(),
            "Adding a new function must fall back to full SymbolGraph::build"
        );
        assert!(engine.graph.nodes.values().any(|n| n.name == "extra_helper"));

        // 4. Flush async cache writer and verify next warm open hits 100% cache with updated content
        engine.flush_cache();
        let (model_warm, cache_warm, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (engine_warm, ready_warm) =
            WorkspaceEngine::build_from_model(model_warm, cache_warm, |_| {});
        assert_eq!(ready_warm.cache_hit_count, ready_warm.total_files);
        assert!(engine_warm.graph.nodes.values().any(|n| n.name == "extra_helper"));
    }

    #[test]
    fn test_config_header_macro_conditional_include_survives_cold_warm_and_edit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("inc")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();

        fs::write(
            root.join("inc/usb_conf.h"),
            "#ifndef USB_CONF_H\n#define USB_CONF_H\n#define USE_USB_OTG_FS 1\n#endif\n",
        )
        .unwrap();
        fs::write(
            root.join("inc/usb_fs.h"),
            "#ifndef USB_FS_H\n#define USB_FS_H\nvoid usb_fs_start(void);\n#endif\n",
        )
        .unwrap();
        let app_c = root.join("src/app.c");
        fs::write(
            &app_c,
            r#"#include "usb_conf.h"
#ifdef USE_USB_OTG_FS
#include "usb_fs.h"
#endif
void usb_fs_start(void) {}
int main(void) {
#ifdef USE_USB_OTG_FS
    usb_fs_start();
#endif
    return 0;
}
"#,
        )
        .unwrap();

        let cdb = serde_json::json!([{
            "directory": root.to_string_lossy(),
            "file": app_c.to_string_lossy(),
            "arguments": ["arm-none-eabi-gcc", "-DMH2420", "-Iinc", "-c", "src/app.c"]
        }]);
        fs::write(root.join("compile_commands.json"), cdb.to_string()).unwrap();

        let storage = dir.path().join("storage");
        // 1. Cold start: `app.c` is popped BEFORE `usb_conf.h`, yet `usb_fs.h` MUST be discovered
        let (model1, cache1, _) = WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (mut engine1, _) = WorkspaceEngine::build_from_model(model1, cache1, |_| {});
        assert!(
            engine1.summaries.keys().any(|k| k.ends_with("usb_fs.h")),
            "Cold start BFS must converge and index usb_fs.h unlocked by usb_conf.h"
        );
        let app_summary = engine1
            .summaries
            .get("src/app.c")
            .expect("src/app.c summary must exist");
        assert!(
            app_summary.includes.iter().any(|i| i == "usb_fs.h"),
            "Cached src/app.c summary.includes must retain usb_fs.h"
        );

        // 2. Warm start from cache: `usb_fs.h` must still survive 100% cache hit
        let (model2, cache2, _) = WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (engine2, ready2) = WorkspaceEngine::build_from_model(model2, cache2, |_| {});
        assert_eq!(ready2.cache_hit_count, ready2.total_files);
        assert!(
            engine2.summaries.keys().any(|k| k.ends_with("usb_fs.h")),
            "Warm start cache hit must still retain usb_fs.h"
        );

        // 3. Edit `app.c` (insert blank lines above main) -> `did_change_file` keeps `USE_USB_OTG_FS`
        //    active AND updates `entries` line_start even on fast patch!
        let old_main_line = engine1
            .graph
            .entries
            .iter()
            .find(|e| e.name == "main")
            .unwrap()
            .line_start;
        fs::write(
            &app_c,
            r#"#include "usb_conf.h"
#ifdef USE_USB_OTG_FS
#include "usb_fs.h"
#endif
void usb_fs_start(void) {}


int main(void) {
#ifdef USE_USB_OTG_FS
    usb_fs_start();
#endif
    return 0;
}
"#,
        )
        .unwrap();
        engine1.did_change_file("src/app.c", None).unwrap();
        let new_main_line = engine1
            .graph
            .entries
            .iter()
            .find(|e| e.name == "main")
            .unwrap()
            .line_start;
        assert_eq!(new_main_line, old_main_line + 2, "fast-patch must refresh entry line_start");
        let main_node = engine1.graph.nodes.values().find(|n| n.name == "main").unwrap();
        let fs_node = engine1.graph.nodes.values().find(|n| n.name == "usb_fs_start").unwrap();
        assert!(
            engine1.graph.edges.values().any(|e| e.source == main_node.id && e.target == fs_node.id),
            "did_change_file must retain config-header macro USE_USB_OTG_FS"
        );
    }

    #[test]
    fn test_config_header_ifndef_default_and_custom_guard_not_self_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("inc")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();

        let cfg_h = root.join("inc/freertos_config.h");
        fs::write(
            &cfg_h,
            r#"#ifndef FREERTOS_CONFIG_H_INCLUDED
#define FREERTOS_CONFIG_H_INCLUDED
#ifndef MY_CFG_VAL
#define MY_CFG_VAL 1
#endif
#define configTOTAL_HEAP_SIZE 10240
#define TEMP_OPT 1
#endif
"#,
        )
        .unwrap();
        let app_c = root.join("src/app.c");
        fs::write(
            &app_c,
            r#"#include "freertos_config.h"
int main(void) { return configTOTAL_HEAP_SIZE; }
"#,
        )
        .unwrap();

        let cdb = serde_json::json!([{
            "directory": root.to_string_lossy(),
            "file": app_c.to_string_lossy(),
            "arguments": ["arm-none-eabi-gcc", "-DMH2420", "-Iinc", "-c", "src/app.c"]
        }]);
        fs::write(root.join("compile_commands.json"), cdb.to_string()).unwrap();

        let storage = dir.path().join("storage");
        // 1. Cold start: config header must NOT self-prune its own `#ifndef` default or `*_INCLUDED` guard
        let (model1, cache1, _) = WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (mut engine1, _) = WorkspaceEngine::build_from_model(model1, cache1, |_| {});
        let cfg_sum = engine1
            .summaries
            .get("inc/freertos_config.h")
            .expect("inc/freertos_config.h must be indexed");
        assert!(
            cfg_sum.all_defines.iter().any(|(k, _)| k == "MY_CFG_VAL"),
            "Cold start must not self-prune `#ifndef MY_CFG_VAL` in config header"
        );
        assert!(
            cfg_sum.all_defines.iter().any(|(k, _)| k == "configTOTAL_HEAP_SIZE"),
            "Cold start must not self-prune body inside `#ifndef *_INCLUDED` guard"
        );

        // 2. Warm start from cache: defines remain intact
        let (model2, cache2, _) = WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (engine2, ready2) = WorkspaceEngine::build_from_model(model2, cache2, |_| {});
        assert_eq!(ready2.cache_hit_count, ready2.total_files);
        let cfg_warm = engine2
            .summaries
            .get("inc/freertos_config.h")
            .expect("warm config summary");
        assert!(cfg_warm.all_defines.iter().any(|(k, _)| k == "MY_CFG_VAL"));
        assert!(cfg_warm.all_defines.iter().any(|(k, _)| k == "configTOTAL_HEAP_SIZE"));

        // 3. Editing config header itself must neither self-prune `MY_CFG_VAL` nor keep removed `TEMP_OPT`
        fs::write(
            &cfg_h,
            r#"#ifndef FREERTOS_CONFIG_H_INCLUDED
#define FREERTOS_CONFIG_H_INCLUDED
#ifndef MY_CFG_VAL
#define MY_CFG_VAL 2
#endif
#define configTOTAL_HEAP_SIZE 20480
#endif
"#,
        )
        .unwrap();
        engine1.did_change_file("inc/freertos_config.h", None).unwrap();
        let cfg_edited = engine1
            .summaries
            .get("inc/freertos_config.h")
            .expect("edited config summary");
        assert!(
            cfg_edited
                .all_defines
                .iter()
                .any(|(k, v)| k == "MY_CFG_VAL" && v.as_deref() == Some("2")),
            "Editing config header must retain updated `#ifndef MY_CFG_VAL`"
        );
        assert!(
            !cfg_edited.all_defines.iter().any(|(k, _)| k == "TEMP_OPT"),
            "Editing config header must drop removed TEMP_OPT"
        );
    }

    #[test]
    fn test_p0_p1_cpp_symbol_table_overloads_cha_smart_ptr_and_cdb() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("inc")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();

        fs::write(
            root.join("inc/sensor.hpp"),
            r#"
#pragma once
#include <memory>
#include <functional>

namespace hw {
class IBus {
public:
    virtual void write(int reg) = 0;
    virtual ~IBus() {}
};

class MidBus : public IBus {
public:
    virtual void flush() {}
};

template<typename T>
class SpiBus : public MidBus {
public:
    void write(int reg) override;
    void spi_hw_xfer(int reg);
};

class SensorDriver {
public:
    SensorDriver(IBus* bus) : m_bus(bus) {}
    void sample();
    int read_val() const;
    int read_val();
private:
    IBus* m_bus;
    void helper_internal();
};
}

void global_init(void);
void check_weak_signal(int weak_flag);
int calc_over(int x);
double calc_over(double x);
int calc_over(int a, int b);
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/sensor.cpp"),
            r#"
#include "sensor.hpp"
using namespace hw;

void global_init(void) {}
void check_weak_signal(int weak_flag) {}

int calc_over(int x) { return x + 1; }
double calc_over(double x) { return x + 0.5; }
int calc_over(int a, int b) { return a + b; }

void SpiBus::write(int reg) {
    spi_hw_xfer(reg);
}
void SpiBus::spi_hw_xfer(int reg) {}

void SensorDriver::helper_internal() {}

int SensorDriver::read_val() const { return 1; }
int SensorDriver::read_val() { return 2; }

void SensorDriver::sample() {
    this->helper_internal();
    m_bus->write(0x10);
}

class Unrelated {
public:
    void global_init() {}
};

void app_entry() {
    auto bus = std::make_unique<SpiBus<int>>();
    bus->write(1);
    int a = calc_over(3);
    double b = calc_over(1.5);
    int c = calc_over(1, 2);
    check_weak_signal(a + c + (int)b);
    auto fn = std::bind(&SensorDriver::sample, nullptr);
}
"#,
        )
        .unwrap();

        let storage = dir.path().join("storage");
        let (model, cache_dir, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (engine, _ready) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        // 1. P0: check_weak_signal must NOT be misclassified as weak
        let weak_sig = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "check_weak_signal")
            .expect("check_weak_signal node");
        assert!(!weak_sig.is_weak, "check_weak_signal must not be weak");

        // 2. P1: Overloaded functions must all exist as distinct SymbolIds
        let calc_nodes: Vec<_> = engine
            .graph
            .nodes
            .values()
            .filter(|n| n.name == "calc_over")
            .collect();
        assert_eq!(calc_nodes.len(), 3, "All 3 calc_over overloads must be distinct nodes");

        let read_nodes: Vec<_> = engine
            .graph
            .nodes
            .values()
            .filter(|n| n.name == "read_val")
            .collect();
        assert_eq!(read_nodes.len(), 2, "const and non-const read_val must be distinct nodes");

        // 3. P1: Pure virtual interface node + transitive CHA (IBus -> MidBus -> SpiBus)
        let iface_write = engine
            .graph
            .nodes
            .values()
            .find(|n| n.id.starts_with("virt:iface:") && n.name.ends_with("IBus::write"))
            .expect("Pure virtual IBus::write interface node");
        let iface_slice = engine
            .get_butterfly_slice(&iface_write.id, 1, 2, 20, true)
            .unwrap();
        assert!(
            iface_slice
                .downstream_nodes
                .iter()
                .any(|n| n.qualified_name.contains("SpiBus::write")),
            "Transitive CHA must connect IBus::write -> SpiBus::write"
        );

        // 4. P1: this->helper_internal() and m_bus->write() and std::bind(&SensorDriver::sample)
        let sample_node = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name.contains("SensorDriver::sample"))
            .expect("SensorDriver::sample");
        let sample_slice = engine
            .get_butterfly_slice(&sample_node.id, 1, 2, 20, true)
            .unwrap();
        assert!(
            sample_slice
                .downstream_nodes
                .iter()
                .any(|n| n.name == "helper_internal"),
            "this->helper_internal() must resolve"
        );
        assert!(
            sample_slice
                .downstream_nodes
                .iter()
                .any(|n| n.name.ends_with("write")),
            "m_bus->write() must resolve via class field type"
        );
        assert!(
            sample_slice
                .upstream_nodes
                .iter()
                .any(|n| n.name == "app_entry"),
            "std::bind(&SensorDriver::sample) must connect app_entry -> SensorDriver::sample"
        );

        // 5. P0: C++ CDB synthesis uses g++ and -std=c++17
        let cdb_out = dir.path().join("cdb_out");
        let (cdb_path, count, driver) = engine.synthesize_cdb_detailed(Some(&cdb_out)).unwrap();
        assert_eq!(count, 1);
        assert!(driver.ends_with("g++") || driver.ends_with("clang++"));
        let cdb_txt = fs::read_to_string(cdb_path).unwrap();
        assert!(cdb_txt.contains("-std=c++17"));

        // 6. Phase A: find_paths from app_entry -> SpiBus::spi_hw_xfer across std::bind + m_bus->write + virtual CHA
        let entry_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "app_entry")
            .unwrap()
            .id
            .clone();
        let xfer_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "spi_hw_xfer")
            .unwrap()
            .id
            .clone();
        let path_res = engine
            .find_paths(&entry_id, &xfer_id, 10, 5, true)
            .expect("find_paths should succeed");
        assert!(
            !path_res.paths.is_empty(),
            "Must find path from app_entry -> spi_hw_xfer across async/virtual hops"
        );
        assert!(path_res.paths[0].hop_count >= 2);
    }

    #[test]
    fn test_phase_b_global_var_race_struct_layout_and_hover() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();

        fs::write(
            root.join("src/telemetry.c"),
            r#"
#include <stdint.h>

typedef struct {
    uint8_t tag;
    uint32_t timestamp;
    uint8_t flags;
} telemetry_pkt_t;

static volatile uint32_t g_rx_counter = 0;

void UART1_IRQHandler(void) {
    g_rx_counter = g_rx_counter + 1;
}

uint32_t app_read_counter(void) {
    telemetry_pkt_t pkt;
    pkt.tag = 1;
    return g_rx_counter + pkt.tag;
}
"#,
        )
        .unwrap();

        let storage = dir.path().join("storage");
        let (model, cache_dir, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, Some(32));
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        // 1. Struct layout on 32-bit: tag(+0, 1B), pad(3B), timestamp(+4, 4B), flags(+8, 1B), tail_pad(3B) => total 12B
        let layout = engine
            .inspect_type_layout("telemetry_pkt_t")
            .expect("telemetry_pkt_t layout");
        assert_eq!(layout.total_bytes, 12);
        assert_eq!(layout.align_bytes, 4);
        assert_eq!(layout.fields.len(), 3);
        assert_eq!(layout.fields[0].offset_bytes, 0);
        assert_eq!(layout.fields[1].offset_bytes, 4);
        assert_eq!(layout.fields[1].padding_before_bytes, 3);
        assert_eq!(layout.fields[2].offset_bytes, 8);
        assert_eq!(layout.tail_padding_bytes, 3);

        // 2. Global var ISR write + app read cross-context race
        let gv = engine
            .inspect_global_var("g_rx_counter")
            .expect("g_rx_counter inspection");
        assert!(gv.writers.iter().any(|w| w.name == "UART1_IRQHandler" && w.is_isr));
        assert!(gv.readers.iter().any(|r| r.name == "app_read_counter"));
        assert!(gv.has_cross_context_race, "Must detect ISR write + main read race");

        // 3. Cursor resolution with wordAtCursor hits GLOBAL_VAR and TYPE_DEF
        let res_gv = engine.resolve_at_cursor_with_word(
            &root.join("src/telemetry.c").to_string_lossy(),
            19,
            12,
            Some("g_rx_counter"),
        );
        assert_eq!(res_gv.entity_kind, "GLOBAL_VAR");
        assert!(res_gv.global_var_info.is_some());

        let res_ty = engine.resolve_at_cursor_with_word(
            &root.join("src/telemetry.c").to_string_lossy(),
            17,
            5,
            Some("telemetry_pkt_t"),
        );
        assert_eq!(res_ty.entity_kind, "TYPE_DEF");
        assert!(res_ty.type_layout_info.is_some());

        // 4. Hover info returns rich markdown
        let hover = engine
            .get_hover_info(
                &root.join("src/telemetry.c").to_string_lossy(),
                17,
                5,
                "telemetry_pkt_t",
            )
            .expect("hover info");
        assert!(hover.markdown.contains("12 B"));
    }

    #[test]
    fn test_phase_c_macro_penetration_chained_return_and_file_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();

        fs::write(
            root.join("src/chain.cpp"),
            r#"
#define HAL_TRANSFER(x) \
    hw_spi_commit(x)

void hw_spi_commit(int x) {}

class Channel {
public:
    void transmit(int v) {
        HAL_TRANSFER(v);
    }
};

class BusManager {
public:
    Channel* get_channel() { return nullptr; }
};

BusManager* get_bus() { return nullptr; }

void run_pipeline() {
    get_bus()->get_channel()->transmit(42);
}
"#,
        )
        .unwrap();

        let storage = dir.path().join("storage");
        let (model, cache_dir, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (mut engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        // 1. Macro-body call penetration: Channel::transmit -> hw_spi_commit via macro HAL_TRANSFER
        let transmit_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name.contains("Channel::transmit"))
            .expect("Channel::transmit")
            .id
            .clone();
        let tx_slice = engine
            .get_butterfly_slice(&transmit_id, 1, 2, 20, true)
            .unwrap();
        assert!(
            tx_slice
                .downstream_nodes
                .iter()
                .any(|n| n.name == "hw_spi_commit"),
            "Macro body call HAL_TRANSFER -> hw_spi_commit must penetrate"
        );

        // 2. Chained return_type resolution: run_pipeline -> get_channel()->transmit()
        let run_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "run_pipeline")
            .expect("run_pipeline")
            .id
            .clone();
        let run_slice = engine
            .get_butterfly_slice(&run_id, 1, 2, 20, true)
            .unwrap();
        assert!(
            run_slice
                .downstream_nodes
                .iter()
                .any(|n| n.qualified_name.contains("Channel::transmit")),
            "Chained return-type call get_channel()->transmit() must resolve"
        );

        // 3. File create & delete lifecycle
        let extra_file = root.join("src/extra_mod.cpp");
        fs::write(&extra_file, "void newly_added_fn() {}\n").unwrap();
        engine
            .did_create_file(&extra_file.to_string_lossy())
            .expect("did_create_file");
        assert!(engine
            .graph
            .nodes
            .values()
            .any(|n| n.name == "newly_added_fn"));

        fs::remove_file(&extra_file).unwrap();
        engine
            .did_delete_file(&extra_file.to_string_lossy())
            .expect("did_delete_file");
        assert!(!engine
            .graph
            .nodes
            .values()
            .any(|n| n.name == "newly_added_fn"));
    }

    #[test]
    fn test_issue3_qt_meta_pure_virtual_polymorphism_and_signal_slots() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();

        fs::write(
            root.join("qt_demo.pro"),
            r#"QT += core widgets
INCLUDEPATH += $$PWD/src
HEADERS += \
    src/base_interface.h \
    src/sub_impl_a.h \
    src/sub_impl_b.h \
    src/main_window.h
SOURCES += \
    src/sub_impl_a.cpp \
    src/sub_impl_b.cpp \
    src/main_window.cpp
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/base_interface.h"),
            r#"#pragma once
class BaseInterface : public QObject {
    Q_OBJECT
    Q_PROPERTY(int state READ state)
public:
    virtual void connectDevice() = 0;
    virtual void commonStep() {}
signals:
    void progressUpdated(int value);
};
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/sub_impl_a.h"),
            r#"#pragma once
#include "base_interface.h"
class SubImplA : public BaseInterface {
    Q_OBJECT
public:
    virtual void connectDevice() override;
};
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/sub_impl_a.cpp"),
            r#"#include "sub_impl_a.h"
void SubImplA::connectDevice() {
    commonStep();
    emit progressUpdated(100);
}
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/sub_impl_b.h"),
            r#"#pragma once
#include "base_interface.h"
class SubImplB : public BaseInterface {
    Q_OBJECT
public:
    void connectDevice();
};
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/sub_impl_b.cpp"),
            r#"#include "sub_impl_b.h"
void SubImplB::connectDevice() {
    commonStep();
}
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/main_window.h"),
            r#"#pragma once
#include "base_interface.h"
class QAction;
class MainWindow : public QMainWindow {
    Q_OBJECT
private:
    BaseInterface *iface = nullptr;
    QAction *btn = nullptr;
    QAction *btn2 = nullptr;
    QAction *btn3 = nullptr;
public:
    void init();
private slots:
    void onConnectClicked();
    void onProgressUpdated(int value);
    void onLambdaAction();
};
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/main_window.cpp"),
            r#"#include "main_window.h"
void MainWindow::init() {
    connect(btn, &QAction::triggered, this, &MainWindow::onConnectClicked);
    connect(btn2, SIGNAL(triggered()), this, SLOT(onConnectClicked()));
    connect(iface, &BaseInterface::progressUpdated, this, &MainWindow::onProgressUpdated);
    connect(btn3, &QAction::triggered, this, [this]() {
        onLambdaAction();
    });
}

void MainWindow::onConnectClicked() {
    iface->connectDevice();
}

void MainWindow::onProgressUpdated(int value) {
    (void)value;
}

void MainWindow::onLambdaAction() {
    iface->commonStep();
}
"#,
        )
        .unwrap();

        let storage = dir.path().join("storage");
        let (model, cache_dir, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        assert_eq!(model.source_kind, ProjectSourceKind::QmakePro);
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        // 1. Pure virtual BaseInterface::connectDevice node exists with real header file & line
        let pure_virt = engine
            .graph
            .nodes
            .values()
            .find(|n| n.id.starts_with("virt:iface:") && n.name.contains("BaseInterface::connectDevice"))
            .expect("Pure virtual BaseInterface::connectDevice node must exist");
        assert!(
            pure_virt.file.ends_with("base_interface.h"),
            "Pure virtual node must preserve real header path, got: {}",
            pure_virt.file
        );
        assert_eq!(pure_virt.line_start, 6, "Qt normalizer must preserve exact line number");

        // 2. MainWindow::onConnectClicked -> BaseInterface::connectDevice (via member `iface`)
        let on_click = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name.contains("MainWindow::onConnectClicked"))
            .expect("MainWindow::onConnectClicked")
            .id
            .clone();
        let sub_a_conn = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name.contains("SubImplA::connectDevice"))
            .expect("SubImplA::connectDevice")
            .id
            .clone();
        let sub_b_conn = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name.contains("SubImplB::connectDevice"))
            .expect("SubImplB::connectDevice")
            .id
            .clone();

        assert!(
            engine
                .graph
                .edges
                .values()
                .any(|e| e.source == on_click && e.target == pure_virt.id),
            "iface->connectDevice() must resolve to BaseInterface::connectDevice pure virtual node"
        );
        // Both SubImplA and SubImplB must receive VirtualDispatch edges (even though SubImplB omitted virtual/override)
        assert!(
            engine.graph.edges.values().any(|e| {
                e.source == pure_virt.id
                    && e.target == sub_a_conn
                    && e.kind == EdgeKind::VirtualDispatch
            }),
            "BaseInterface::connectDevice must dispatch to SubImplA::connectDevice"
        );
        assert!(
            engine.graph.edges.values().any(|e| {
                e.source == pure_virt.id
                    && e.target == sub_b_conn
                    && e.kind == EdgeKind::VirtualDispatch
            }),
            "BaseInterface::connectDevice must dispatch to SubImplB::connectDevice"
        );

        // 3. SubImplA::connectDevice -> BaseInterface::commonStep (inherited method call)
        let common_step = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name.contains("BaseInterface::commonStep"))
            .expect("BaseInterface::commonStep")
            .id
            .clone();
        assert!(
            engine
                .graph
                .edges
                .values()
                .any(|e| e.source == sub_a_conn && e.target == common_step),
            "SubImplA calling inherited commonStep() must link to BaseInterface::commonStep"
        );

        // 4. Qt signal-slot links: Qt5 fn-ptr, Qt4 SIGNAL/SLOT, Lambda slot, and emit -> signal -> slot
        let init_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name.contains("MainWindow::init"))
            .expect("MainWindow::init")
            .id
            .clone();
        let on_prog = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name.contains("MainWindow::onProgressUpdated"))
            .expect("MainWindow::onProgressUpdated")
            .id
            .clone();
        let on_lambda = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name.contains("MainWindow::onLambdaAction"))
            .expect("MainWindow::onLambdaAction")
            .id
            .clone();
        let sig_node = engine
            .graph
            .nodes
            .values()
            .find(|n| {
                n.id.starts_with("virt:signal:") && n.name.contains("BaseInterface::progressUpdated")
            })
            .expect("BaseInterface::progressUpdated signal node must exist")
            .id
            .clone();

        assert!(
            engine.graph.edges.values().any(|e| {
                e.source == init_id && e.target == on_click && e.kind == EdgeKind::AsyncCallback
            }),
            "Qt5/Qt4 connect must bind MainWindow::init -> MainWindow::onConnectClicked"
        );
        assert!(
            engine.graph.edges.values().any(|e| {
                e.source == init_id && e.target == on_prog && e.kind == EdgeKind::AsyncCallback
            }),
            "Qt5 connect must bind MainWindow::init -> MainWindow::onProgressUpdated"
        );
        assert!(
            engine.graph.edges.values().any(|e| {
                e.source == init_id && e.target == on_lambda && e.kind == EdgeKind::AsyncCallback
            }),
            "Qt lambda connect must bind MainWindow::init -> MainWindow::onLambdaAction"
        );
        assert!(
            engine.graph.edges.values().any(|e| {
                e.source == sub_a_conn && e.target == sig_node && e.kind == EdgeKind::AsyncCallback
            }),
            "emit progressUpdated(100) in SubImplA must link to BaseInterface::progressUpdated signal"
        );
        assert!(
            engine.graph.edges.values().any(|e| {
                e.source == sig_node && e.target == on_prog && e.kind == EdgeKind::AsyncCallback
            }),
            "BaseInterface::progressUpdated signal must flow to MainWindow::onProgressUpdated slot"
        );
    }

    #[test]
    fn test_issue3_multilevel_inheritance_and_class_scope_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();

        fs::write(
            root.join("src/hierarchy.h"),
            r#"#pragma once
namespace core {
class GrandBase {
public:
    virtual void work() = 0;
    void grandOnly() {}
    void sharedLevel() {}
};
}
template <typename T>
class Mixin {};

class MidBase : public core::GrandBase, public Mixin<int> {
public:
    void work() override;
    void sharedLevel();
};

class Leaf : public MidBase {
public:
    void work() override;
    void run();
};

class Alpha {
public:
    void init();
    void boot();
};

class Beta {
public:
    void init();
    void boot();
};
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/hierarchy.cpp"),
            r#"#include "hierarchy.h"

void MidBase::work() {}
void MidBase::sharedLevel() {}

void Leaf::work() {}
void Leaf::run() {
    grandOnly();
    sharedLevel();
}

void Alpha::init() {}
void Alpha::boot() {
    init();
}

void Beta::init() {}
void Beta::boot() {
    init();
}

void dispatch_grand(core::GrandBase *g) {
    g->work();
}
"#,
        )
        .unwrap();

        let storage = dir.path().join("storage");
        let (model, cache_dir, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        let find_id = |needle: &str| -> String {
            engine
                .graph
                .nodes
                .values()
                .find(|n| n.qualified_name.contains(needle) || n.name.contains(needle))
                .unwrap_or_else(|| panic!("Missing symbol containing {}", needle))
                .id
                .clone()
        };

        let grand_work = find_id("GrandBase::work");
        let mid_work = find_id("MidBase::work");
        let leaf_work = find_id("Leaf::work");
        let leaf_run = find_id("Leaf::run");
        let grand_only = find_id("GrandBase::grandOnly");
        let mid_shared = find_id("MidBase::sharedLevel");
        let grand_shared = find_id("GrandBase::sharedLevel");
        let alpha_init = find_id("Alpha::init");
        let alpha_boot = find_id("Alpha::boot");
        let beta_init = find_id("Beta::init");
        let beta_boot = find_id("Beta::boot");

        // Transitive CHA across namespace & template bases
        assert!(engine.graph.edges.values().any(|e| {
            e.source == grand_work && e.target == mid_work && e.kind == EdgeKind::VirtualDispatch
        }));
        assert!(engine.graph.edges.values().any(|e| {
            e.source == grand_work && e.target == leaf_work && e.kind == EdgeKind::VirtualDispatch
        }));
        assert!(engine.graph.edges.values().any(|e| {
            e.source == mid_work && e.target == leaf_work && e.kind == EdgeKind::VirtualDispatch
        }));

        // Multi-level ancestor method lookup & closest-base precedence
        assert!(
            engine
                .graph
                .edges
                .values()
                .any(|e| e.source == leaf_run && e.target == grand_only),
            "Leaf::run calling grandOnly() must walk up to GrandBase::grandOnly"
        );
        assert!(
            engine
                .graph
                .edges
                .values()
                .any(|e| e.source == leaf_run && e.target == mid_shared),
            "Leaf::run calling sharedLevel() must prefer closer MidBase::sharedLevel"
        );
        assert!(
            !engine
                .graph
                .edges
                .values()
                .any(|e| e.source == leaf_run && e.target == grand_shared),
            "Leaf::run calling sharedLevel() must not skip MidBase to GrandBase"
        );

        // Same-file class scope isolation: Alpha::boot -> Alpha::init ONLY, Beta::boot -> Beta::init ONLY
        assert!(engine
            .graph
            .edges
            .values()
            .any(|e| e.source == alpha_boot && e.target == alpha_init));
        assert!(!engine
            .graph
            .edges
            .values()
            .any(|e| e.source == alpha_boot && e.target == beta_init));
        assert!(engine
            .graph
            .edges
            .values()
            .any(|e| e.source == beta_boot && e.target == beta_init));
        assert!(!engine
            .graph
            .edges
            .values()
            .any(|e| e.source == beta_boot && e.target == alpha_init));
    }

    #[test]
    fn test_header_edit_invalidates_dependents_cpp_semantics_and_async_stack_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();

        let cfg_h = root.join("src/my_cfg.h");
        let app_cpp = root.join("src/app.cpp");

        fs::write(&cfg_h, "#pragma once\n#define USE_FAST_PATH 1\n").unwrap();
        fs::write(
            &app_cpp,
            r#"
#include "my_cfg.h"

namespace outer {
namespace inner {
template <typename T>
void tmpl_helper(T x) {}

struct Functor {
    int operator()(int v) {
        tmpl_helper<int>(v);
        return v;
    }
};

struct Worker {
    int val;
    Worker() : val(init_val()) {}
    int init_val() { return 1; }
};

void fast_impl() {}
void slow_impl() {}

void task_worker(void *arg) {
    char huge_task_buf[1024];
    huge_task_buf[0] = 0;
}

void xTaskCreate(void (*fn)(void*), const char *name, int stk, void *arg, int prio, void *h) {}

int connect(int fd, const void *addr, int len) { return 0; }

void entry_boot() {
#if USE_FAST_PATH
    fast_impl();
#else
    slow_impl();
#endif
    tmpl_helper<int>(1);
    xTaskCreate(task_worker, "w", 512, nullptr, 1, nullptr);
    int fd = 0;
    connect(fd, nullptr, 16);
}
}
}
"#,
        )
        .unwrap();

        let storage = dir.path().join(".storage");
        let (model, cache_dir, _) =
            WorkspaceEngine::prepare_model(root, Some(&storage), None, None);
        let (mut engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        // 1. Nested namespace `outer::inner::entry_boot` + template call `tmpl_helper<int>` + operator() + ctor init list
        let entry_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name == "outer::inner::entry_boot")
            .expect("Nested namespace must be joined as outer::inner::entry_boot")
            .id
            .clone();
        let tmpl_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "tmpl_helper")
            .expect("tmpl_helper parsed")
            .id
            .clone();
        let fast_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "fast_impl")
            .unwrap()
            .id
            .clone();
        let slow_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "slow_impl")
            .unwrap()
            .id
            .clone();
        assert!(engine
            .graph
            .edges
            .values()
            .any(|e| e.source == entry_id && e.target == tmpl_id));
        assert!(engine
            .graph
            .edges
            .values()
            .any(|e| e.source == entry_id && e.target == fast_id));
        assert!(!engine
            .graph
            .edges
            .values()
            .any(|e| e.source == entry_id && e.target == slow_id));

        // operator() parsed and calls tmpl_helper
        let op_node = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name.contains("operator"))
            .expect("operator() must be parsed");
        assert!(engine
            .graph
            .edges
            .values()
            .any(|e| e.source == op_node.id && e.target == tmpl_id));

        // Constructor initializer list `Worker() : val(init_val()) {}` calls init_val
        let ctor_node = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "Worker")
            .expect("Worker ctor parsed");
        let init_val_node = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "init_val")
            .expect("init_val parsed");
        assert!(engine
            .graph
            .edges
            .values()
            .any(|e| e.source == ctor_node.id && e.target == init_val_node.id));

        // 3-arg POSIX connect() must NOT synthesize fake Qt signal nodes
        assert!(
            !engine.graph.nodes.keys().any(|k| k.starts_with("virt:qt_sig:")),
            "POSIX 3-arg connect() must not be misclassified as Qt connect()"
        );

        // 2. Async task stack isolation: entry_boot WCS must NOT include task_worker's 1024B stack
        let chain = engine
            .get_feature_chain(&entry_id, 5, &HashMap::new(), None)
            .expect("feature chain built");
        assert!(
            chain.stack_metrics.max_stack_bytes < 512,
            "Spawned xTaskCreate worker stack (1024B) must not be summed onto caller stack; got {}B",
            chain.stack_metrics.max_stack_bytes
        );

        // 3. Header edit invalidation: flip USE_FAST_PATH 1 -> 0 in my_cfg.h and verify app.cpp reparses!
        fs::write(&cfg_h, "#pragma once\n#define USE_FAST_PATH 0\n").unwrap();
        engine.did_change_file(&cfg_h.to_string_lossy(), None).unwrap();
        assert!(
            engine
                .graph
                .edges
                .values()
                .any(|e| e.source == entry_id && e.target == slow_id),
            "Editing my_cfg.h must reparse dependent app.cpp so entry_boot now calls slow_impl()"
        );
        assert!(
            !engine
                .graph
                .edges
                .values()
                .any(|e| e.source == entry_id && e.target == fast_id),
            "Old fast_impl() branch must be pruned after my_cfg.h edit"
        );
    }

    #[test]
    fn test_p0_static_inline_header_fn_and_pointer_return_vs_global_fnptr() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("inc")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();

        fs::write(
            root.join("inc/ll_gpio.h"),
            r#"#pragma once
static inline void ll_gpio_toggle(int pin) {
    (void)pin;
}
void *alloc_packet(int n);
extern void (*g_rx_hook)(int);
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/other.c"),
            r#"static void tu_private_helper(void) {}
void other_entry(void) { tu_private_helper(); }
"#,
        )
        .unwrap();

        fs::write(
            root.join("src/app.c"),
            r#"#include "ll_gpio.h"
void (*g_rx_hook)(int) = 0;
void my_rx_handler(int x) { (void)x; }
void *alloc_packet(int n) { (void)n; return 0; }
void app_init(void) {
    g_rx_hook = my_rx_handler;
}
void app_run(void) {
    ll_gpio_toggle(5);
    alloc_packet(16);
    g_rx_hook(1);
}
"#,
        )
        .unwrap();

        let (model, cache_dir, _) = WorkspaceEngine::prepare_model(root, None, None, Some(32));
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        let app_run_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "app_run")
            .expect("app_run")
            .id
            .clone();
        let ll_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "ll_gpio_toggle")
            .expect("ll_gpio_toggle")
            .id
            .clone();
        let rx_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "my_rx_handler")
            .expect("my_rx_handler")
            .id
            .clone();

        assert!(
            engine
                .graph
                .edges
                .values()
                .any(|e| e.source == app_run_id && e.target == ll_id),
            "static inline function in header must be visible across translation units"
        );
        assert!(
            !engine.graph.globals_by_name.contains_key("alloc_packet"),
            "pointer-returning function declaration `void *alloc_packet(int)` must NOT pollute globals"
        );
        assert!(
            engine.graph.globals_by_name.contains_key("g_rx_hook"),
            "global function pointer `void (*g_rx_hook)(int)` must be registered as GlobalVarSummary"
        );
        assert!(
            engine
                .graph
                .edges
                .values()
                .any(|e| e.source == app_run_id && e.target == rx_id),
            "calling global function pointer g_rx_hook(1) must link to my_rx_handler"
        );
    }

    #[test]
    fn test_p0_strict_macro_keeps_builtin_and_anon_union_abi_and_safe_porting() {
        // UNC / WSL path normalization
        let unc = crate::project_db::normalize_slash(Path::new(r"\\?\UNC\wsl.localhost\Ubuntu\home\proj"));
        assert_eq!(unc, "//wsl.localhost/Ubuntu/home/proj");

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("app");
        let ext_sdk = tmp.path().join("ext_sdk");
        let out_port = tmp.path().join("port_out");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&ext_sdk).unwrap();

        let sdk_h = ext_sdk.join("sdk_hal.h");
        let sdk_orig = "#pragma once\nstatic inline void sdk_ping(void) {}\n";
        fs::write(&sdk_h, sdk_orig).unwrap();

        fs::write(
            root.join("CMakeLists.txt"),
            format!(
                "add_compile_definitions(CONFIG_FEATURE_A=1)\ninclude_directories(\"{}\")\n",
                ext_sdk.to_string_lossy().replace('\\', "/")
            ),
        )
        .unwrap();

        fs::write(
            root.join("pkt.cpp"),
            r#"#include "sdk_hal.h"
#define MAX_PAYLOAD 64
struct Packet {
    uint8_t tag;
    union {
        uint32_t raw;
        uint8_t bytes[4];
    };
    uint8_t data[MAX_PAYLOAD];
    uint64_t ts;
};
#if defined(__cplusplus)
void cpp_only_alive(void) {
    struct Packet p;
    (void)p;
    sdk_ping();
}
#endif
"#,
        )
        .unwrap();

        let (model, cache_dir, _) = WorkspaceEngine::prepare_model(&root, None, None, Some(32));
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        let cpp_fn = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "cpp_only_alive")
            .expect("defined(__cplusplus) must NOT be pruned even when project defines exist");

        // Stack frame must account for `MAX_PAYLOAD` (64B) via const_map, not fallback to 1B!
        assert!(
            cpp_fn.stack_bytes >= 80,
            "Packet stack size should reflect MAX_PAYLOAD=64; got {}B",
            cpp_fn.stack_bytes
        );

        // Anonymous union must not be flattened into sequential fields (raw + bytes[4] overlap at 4B, not 8B)
        // AAPCS32 aligns uint64_t `ts` to 8 bytes!
        let layout32 = engine
            .inspect_type_layout_with_arch("Packet", Some(32))
            .expect("Packet layout 32-bit");
        let ts_field = layout32.fields.iter().find(|f| f.name == "ts").expect("ts field");
        assert_eq!(ts_field.align_bytes, 8, "AAPCS32 must align uint64_t to 8 bytes");
        assert_eq!(ts_field.offset_bytes % 8, 0);
        let union_field = layout32
            .fields
            .iter()
            .find(|f| f.name == "<anonymous union>")
            .expect("anonymous union preserved");
        assert_eq!(union_field.size_bytes, 4, "anonymous union should overlap raw & bytes[4] in 4 bytes");

        // Safe porting bundle export: external SDK file must NEVER be truncated or overwrite itself
        let bundle = engine
            .export_porting_bundle(&cpp_fn.id, &HashMap::new(), Some(&out_port))
            .expect("porting bundle");
        assert!(bundle.ok);
        assert_eq!(
            fs::read_to_string(&sdk_h).unwrap(),
            sdk_orig,
            "External SDK file must remain untouched after porting export"
        );
    }

    #[test]
    fn test_p1_multihop_ops_chain_cpp_qt_containers_and_embedded_macros() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        fs::write(
            root.join("drv.h"),
            r#"#pragma once
extern int g_shared_cnt;
struct file_ops {
    int (*read)(int fd);
};
struct my_dev {
    struct file_ops *ops;
};
#define M_LVL2() real_hw_io()
#define M_LVL1() M_LVL2()
"#,
        )
        .unwrap();

        fs::write(
            root.join("drv.c"),
            r#"#include "drv.h"
int g_shared_cnt = 0;
static int s_local_flag = 0;

void real_hw_io(void) {}
int drv_read_impl(int fd) {
    g_shared_cnt |= fd;
    s_local_flag = 1;
    M_LVL1();
    return g_shared_cnt;
}

static struct file_ops s_fops = { drv_read_impl };

void work_cb(void) { real_hw_io(); }
DECLARE_WORK(my_work, work_cb);

void dispatch_read(struct my_dev *dev) {
    dev->ops->read(1);
}
"#,
        )
        .unwrap();

        fs::write(
            root.join("other_mod.c"),
            r#"static int s_local_flag = 0;
void other_IRQHandler(void) { s_local_flag = 2; }
"#,
        )
        .unwrap();

        fs::write(
            root.join("cpp_mod.cpp"),
            r#"class Sensor {
public:
    void sample() {}
};
template<typename T>
class Box {
public:
    void push(T v) { (void)v; }
};
void run_cpp(QSharedPointer<Sensor> sp, std::vector<Sensor*> items) {
    sp->sample();
    for (auto &it : items) {
        it->sample();
    }
    Box<int> b;
    b.push(42);
}
"#,
        )
        .unwrap();

        let (model, cache_dir, _) = WorkspaceEngine::prepare_model(root, None, None, Some(32));
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        let dispatch_id = engine.graph.nodes.values().find(|n| n.name == "dispatch_read").unwrap().id.clone();
        let read_impl_id = engine.graph.nodes.values().find(|n| n.name == "drv_read_impl").unwrap().id.clone();
        let hw_io_id = engine.graph.nodes.values().find(|n| n.name == "real_hw_io").unwrap().id.clone();
        let work_cb_id = engine.graph.nodes.values().find(|n| n.name == "work_cb").unwrap().id.clone();
        let run_cpp_id = engine.graph.nodes.values().find(|n| n.name == "run_cpp").unwrap().id.clone();
        let sample_id = engine.graph.nodes.values().find(|n| n.name == "sample").unwrap().id.clone();
        let push_id = engine.graph.nodes.values().find(|n| n.name == "push").unwrap().id.clone();

        // Multi-hop `dev->ops->read(1)` + positional struct initializer `{ drv_read_impl }`
        assert!(
            engine.graph.edges.values().any(|e| e.source == dispatch_id && e.target == read_impl_id),
            "Multi-hop dev->ops->read() should resolve to drv_read_impl"
        );
        // 2-hop macro penetration `M_LVL1() -> M_LVL2() -> real_hw_io()`
        assert!(
            engine.graph.edges.values().any(|e| e.source == read_impl_id && e.target == hw_io_id),
            "Multi-level macro expansion M_LVL1 -> M_LVL2 -> real_hw_io should link"
        );
        // Top-level DECLARE_WORK macro
        assert!(
            engine.graph.edges.values().any(|e| e.target == work_cb_id && e.source.starts_with("virt:work:")),
            "DECLARE_WORK should create virtual workqueue edge to work_cb"
        );
        // QSharedPointer + range-for container + template class `Box<int>`
        assert!(
            engine.graph.edges.values().any(|e| e.source == run_cpp_id && e.target == sample_id),
            "QSharedPointer & range-for should link to Sensor::sample"
        );
        assert!(
            engine.graph.edges.values().any(|e| e.source == run_cpp_id && e.target == push_id),
            "Template class instance Box<int>::push should link to Box::push"
        );

        // Global var: prefer non-extern definition in drv.c + compound assignment records both read & write + access_lines
        let gv = engine.inspect_global_var("g_shared_cnt").expect("g_shared_cnt");
        assert!(gv.file.ends_with("drv.c"), "Non-extern definition must beat extern declaration; got {}", gv.file);
        assert!(gv.writers.iter().any(|w| w.name == "drv_read_impl" && !w.access_lines.is_empty()));
        assert!(gv.readers.iter().any(|r| r.name == "drv_read_impl" && !r.access_lines.is_empty()));

        // Static global isolation: s_local_flag in drv.c must NOT report cross-file writer from other_mod.c
        let sgv = engine.inspect_global_var("s_local_flag").expect("s_local_flag");
        assert!(
            sgv.writers.iter().all(|w| w.file == sgv.file),
            "Static global variable must isolate writers to defining file"
        );
    }

    #[test]
    fn test_round3_preprocessor_jump_table_nested_init_and_wcs_no_false_virtual_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::write(
            root.join("app.c"),
            r#"
#define LINUX_VERSION_CODE ((5 << 16) | (15 << 8) | 0)
#define MSG_CN "中文测试" /* trailing comment */
#if LINUX_VERSION_CODE >= KERNEL_VERSION(5, 15, 0)
static void cmd_alpha(void) { unsigned char big[128]; big[0] = 1; }
#elifdef UNUSED_FLAG
static void cmd_dead(void) {}
#endif

typedef struct {
    void (*read)(void);
} InnerOps;
typedef struct {
    InnerOps ops;
} OuterDev;

static void nested_read_impl(void) { unsigned char buf[96]; buf[0] = 2; }
static OuterDev g_outer = {
    .ops = {
        .read = nested_read_impl,
    },
};

typedef void (*CmdHandler)(void);
static CmdHandler handlers[] = {
    [0] = cmd_alpha,
};

void dispatch_all(int idx) {
    handlers[idx]();
    g_outer.ops.read();
}
"#,
        )
        .unwrap();

        fs::write(
            root.join("poly.cpp"),
            r#"
struct Base {
    virtual void run() { int x = 1; (void)x; }
};
struct Derived : public Base {
    void run() override {
        Base::run();
    }
};
const char* raw_text = R"(
#ifdef FAKE_INSIDE_RAW_STRING
void not_a_func() {}
#endif
)";
void entry_poly(Derived* d) {
    d->run();
}
"#,
        )
        .unwrap();

        let (model, cache_dir, _) = WorkspaceEngine::prepare_model(root, None, None, Some(32));
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        // 1. KERNEL_VERSION & #elifdef worked
        assert!(engine.graph.nodes.values().any(|n| n.name == "cmd_alpha"));
        assert!(!engine.graph.nodes.values().any(|n| n.name == "cmd_dead"));
        assert!(!engine.graph.nodes.values().any(|n| n.name == "not_a_func"));

        // 2. Jump table `handlers[idx]()` -> `cmd_alpha`, nested init `.ops = { .read = nested_read_impl }` -> `nested_read_impl`
        let disp_id = engine.graph.nodes.values().find(|n| n.name == "dispatch_all").unwrap().id.clone();
        let alpha_id = engine.graph.nodes.values().find(|n| n.name == "cmd_alpha").unwrap().id.clone();
        let nested_id = engine.graph.nodes.values().find(|n| n.name == "nested_read_impl").unwrap().id.clone();
        assert!(
            engine.graph.edges.values().any(|e| e.source == disp_id && e.target == alpha_id),
            "Jump table handlers[idx]() must resolve to cmd_alpha"
        );
        assert!(
            engine.graph.edges.values().any(|e| e.source == disp_id && e.target == nested_id),
            "Nested designated init .ops = {{ .read = nested_read_impl }} must link"
        );

        // 3. Synchronous indirect call `handlers[idx]()` IS summed in WCS stack
        let chain = engine
            .get_feature_chain(&disp_id, 6, &HashMap::new(), None)
            .expect("chain");
        assert!(
            chain.stack_metrics.max_stack_bytes >= 128,
            "Synchronous jump-table callback stack must be summed into WCS; got {}",
            chain.stack_metrics.max_stack_bytes
        );

        // 4. Derived::run() calling Base::run() must NOT report false recursion!
        let poly_entry = engine.graph.nodes.values().find(|n| n.name == "entry_poly").unwrap().id.clone();
        let poly_chain = engine
            .get_feature_chain(&poly_entry, 6, &HashMap::new(), None)
            .expect("poly chain");
        assert!(
            !poly_chain.stack_metrics.has_recursion,
            "Derived::run -> Base::run must NOT trigger false virtual recursion!"
        );
    }

    #[test]
    fn test_round3_cold_cache_invalidation_shadowing_and_fast_patch_member_edges() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::write(root.join("usb_conf.h"), "#define USE_HS 0\n").unwrap();
        fs::write(
            root.join("usb.c"),
            r#"
#include "usb_conf.h"
int state = 0;
#if USE_HS
void hs_path(void) {}
#else
void fs_path(void) {}
#endif
void helper(void) {
    int state = 42;
    state += 1;
}
"#,
        )
        .unwrap();

        fs::write(
            root.join("worker.hpp"),
            r#"
struct Engine {
    void tick();
};
struct Runner {
    Engine* m_eng;
    void step();
};
"#,
        )
        .unwrap();
        fs::write(
            root.join("worker.cpp"),
            r#"
#include "worker.hpp"
void Engine::tick() {}
void Runner::step() {
    m_eng->tick();
}
"#,
        )
        .unwrap();

        let (m1, c1, _) = WorkspaceEngine::prepare_model(root, None, None, Some(64));
        let (mut eng1, _) = WorkspaceEngine::build_from_model(m1, c1.clone(), |_| {});
        assert!(eng1.graph.nodes.values().any(|n| n.name == "fs_path"));
        assert!(!eng1.graph.nodes.values().any(|n| n.name == "hs_path"));

        // Local variable `state` inside `helper()` must NOT resolve to global `int state`!
        let usb_abs = root.join("usb.c").to_string_lossy().to_string();
        let cur_res = eng1.resolve_at_cursor_with_word(&usb_abs, 10, 4, Some("state"));
        assert_eq!(
            cur_res.entity_kind, "FUNCTION",
            "Local shadowing variable `state` must stay on enclosing function, not jump to global"
        );

        // Fast-path edit on worker.cpp must preserve `m_eng->tick()` edge
        let worker_abs = root.join("worker.cpp").to_string_lossy().to_string();
        eng1.did_change_file(
            &worker_abs,
            Some("#include \"worker.hpp\"\nvoid Engine::tick() {}\nvoid Runner::step() {\n    int y = 1; (void)y;\n    m_eng->tick();\n}\n"),
        )
        .unwrap();
        let step_id = eng1.graph.nodes.values().find(|n| n.name == "step").unwrap().id.clone();
        let tick_id = eng1.graph.nodes.values().find(|n| n.name == "tick").unwrap().id.clone();
        assert!(
            eng1.graph.edges.values().any(|e| e.source == step_id && e.target == tick_id),
            "try_patch_single_file must preserve m_eng->tick() C++ member edge"
        );
        eng1.flush_cache();
        drop(eng1);

        // Simulate offline edit to `usb_conf.h` while IDE is closed -> cold start MUST invalidate `usb.c` cache!
        fs::write(root.join("usb_conf.h"), "#define USE_HS 1\n").unwrap();
        let (m2, c2, _) = WorkspaceEngine::prepare_model(root, None, None, Some(64));
        let (eng2, _) = WorkspaceEngine::build_from_model(m2, c2, |_| {});
        assert!(
            eng2.graph.nodes.values().any(|n| n.name == "hs_path"),
            "Cold start must invalidate cached usb.c when usb_conf.h changed offline"
        );
        assert!(!eng2.graph.nodes.values().any(|n| n.name == "fs_path"));
    }

    #[test]
    fn test_source_insight_cursor_resolve_header_decls_callbacks_and_calls() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Header with ONLY declarations (0 function definitions!)
        fs::write(
            root.join("uart.h"),
            r#"
#ifndef UART_H
#define UART_H
void uart_init(void);
void uart_rx_cb(int ch);
void drv_read(int fd);
#endif
"#,
        )
        .unwrap();

        fs::write(
            root.join("uart.c"),
            r#"
#include "uart.h"

struct ops {
    void (*read)(int fd);
};

void drv_read(int fd) {
    (void)fd;
}

static const struct ops g_uart_ops = {
    .read = drv_read,
};

void register_cb(void (*fn)(int)) {
    if (fn) fn(1);
}

void uart_rx_cb(int ch) {
    (void)ch;
}

int helper_a(int v) { return v + 1; }
int helper_b(int v) { return v + 2; }

void uart_init(void) {
    int x = 0;
    void (*local_fp)(int) = drv_read;
    (void)local_fp;
    register_cb(uart_rx_cb);
    if (helper_a(x) && helper_b(x)) {
        (void)g_uart_ops.read;
    }
}
"#,
        )
        .unwrap();

        let (model, cache, _) = WorkspaceEngine::prepare_model(root, None, None, Some(32));
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache, |_| {});

        // 1. Clicking a function declaration in a header with 0 definitions MUST resolve (not NO_FILE_INDEX!)
        let hdr_abs = root.join("uart.h").to_string_lossy().to_string();
        let hdr_res = engine.resolve_at_cursor_with_word(&hdr_abs, 4, 6, Some("uart_init"));
        assert_eq!(hdr_res.matched_by, "SYMBOL_REF");
        assert_eq!(hdr_res.entity_kind, "FUNCTION");
        assert_eq!(hdr_res.focus_symbol.as_ref().unwrap().name, "uart_init");

        // 2. Clicking callback function name inside top-level struct initializer (`.read = drv_read`)
        let c_abs = root.join("uart.c").to_string_lossy().to_string();
        let ops_res = engine.resolve_at_cursor_with_word(&c_abs, 13, 14, Some("drv_read"));
        assert_eq!(ops_res.matched_by, "SYMBOL_REF");
        assert_eq!(ops_res.focus_symbol.as_ref().unwrap().name, "drv_read");

        // 2b. Clicking function pointer RHS inside function body (`local_fp = drv_read`) resolves via SYMBOL_REF
        let fp_res = engine.resolve_at_cursor_with_word(&c_abs, 29, 30, Some("drv_read"));
        assert_eq!(fp_res.matched_by, "SYMBOL_REF");
        assert_eq!(fp_res.focus_symbol.as_ref().unwrap().name, "drv_read");
        assert_eq!(fp_res.enclosing_symbol.as_ref().unwrap().name, "uart_init");

        // 3. Clicking callback argument `uart_rx_cb` inside `register_cb(uart_rx_cb);` must focus `uart_rx_cb`, NOT `register_cb`!
        let cb_res = engine.resolve_at_cursor_with_word(&c_abs, 31, 18, Some("uart_rx_cb"));
        assert!(cb_res.matched_by == "CALL_SITE" || cb_res.matched_by == "SYMBOL_REF");
        assert_eq!(cb_res.focus_symbol.as_ref().unwrap().name, "uart_rx_cb");
        assert_eq!(cb_res.enclosing_symbol.as_ref().unwrap().name, "uart_init");

        // 4. Clicking `register_cb` on the same line focuses `register_cb` via CALL_SITE
        let reg_res = engine.resolve_at_cursor_with_word(&c_abs, 31, 6, Some("register_cb"));
        assert_eq!(reg_res.matched_by, "CALL_SITE");
        assert_eq!(reg_res.focus_symbol.as_ref().unwrap().name, "register_cb");

        // 5. On `if (helper_a(x) && helper_b(x))`: clicking `helper_a`, `helper_b`, and local `x`
        let a_res = engine.resolve_at_cursor_with_word(&c_abs, 32, 10, Some("helper_a"));
        assert_eq!(a_res.matched_by, "CALL_SITE");
        assert_eq!(a_res.focus_symbol.as_ref().unwrap().name, "helper_a");

        let b_res = engine.resolve_at_cursor_with_word(&c_abs, 32, 26, Some("helper_b"));
        assert_eq!(b_res.matched_by, "CALL_SITE");
        assert_eq!(b_res.focus_symbol.as_ref().unwrap().name, "helper_b");

        let x_res = engine.resolve_at_cursor_with_word(&c_abs, 32, 17, Some("x"));
        assert_eq!(x_res.matched_by, "ENCLOSING_FUNCTION");
        assert_eq!(x_res.focus_symbol.as_ref().unwrap().name, "uart_init");

        // 6. External/unindexed header fallback via resolve_word_fallback
        let ext_res = engine
            .resolve_word_fallback("external/sdk/uart_ext.h", "uart_init")
            .expect("external header word fallback should resolve workspace function");
        assert_eq!(ext_res.matched_by, "SYMBOL_REF");
        assert_eq!(ext_res.focus_symbol.as_ref().unwrap().name, "uart_init");
    }

    #[test]
    fn test_phase2_header_protos_cpp_ctors_dtors_refs_ipp_and_win_su() {
        use crate::stack_porting::{lookup_su_stack, parse_su_text};

        // 1. Windows `.su` drive-letter colon must not collapse `a.c` and `b.c` into `"f::static_fn"`
        let su_win = "F:\\repo\\src\\a.c:10:6:static_fn\t128\tstatic\nF:\\repo\\src\\b.c:20:6:static_fn\t16\tstatic\n";
        let su_map = parse_su_text(su_win);
        assert_eq!(lookup_su_stack(&su_map, "src/a.c", "static_fn", "static_fn"), Some(128));
        assert_eq!(lookup_su_stack(&su_map, "src/b.c", "static_fn", "static_fn"), Some(16));

        // 2. End-to-end workspace with:
        //    - closed-source BLE SDK `.h` prototypes (`mssGetStateOfTask`, `hciSendGeneralCmdCmplEvt`)
        //    - `.ipp` template implementation file (`Channel<T>::send_pkt`)
        //    - C++ `.h` struct inheritance + `override` + `const BigBuf&` reference
        //    - `namespace net { void Server::Impl::run() }`
        //    - explicit constructors (`new`, stack `T x(...)`, `: Base(...)`, `: m_sub(...)`), explicit `delete`,
        //      and NO implicit scope-exit RAII `~T()` edge when `delete` is not used!
        //    - cross-file `.h` class fields (`this->m_tx.flush()`, `m_cb()`, `&on_pkt<int>`)
        //    - incremental `try_patch_single_file` fast-patching overloaded C++ calls without full rebuild!
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("inc")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();

        fs::write(
            root.join("inc/ble_rom.h"),
            r#"#ifndef BLE_ROM_H
#define BLE_ROM_H
typedef unsigned char task_id_t;
int mssGetStateOfTask(task_id_t id);
void hciSendGeneralCmdCmplEvt(unsigned short opcode, int status);
#endif
"#,
        )
        .unwrap();

        fs::write(
            root.join("inc/channel.ipp"),
            r#"namespace net {
template<typename T>
void Channel<T>::send_pkt(const T& pkt) {
    (void)pkt;
    hciSendGeneralCmdCmplEvt(0x1001, 0);
}
}
"#,
        )
        .unwrap();

        fs::write(
            root.join("inc/codec.h"),
            r#"extern "C" int mssGetStateOfTask(unsigned char id);
struct BaseCodec {
    virtual void encode(int& out) = 0;
};
struct SubCodec : BaseCodec {
    void encode(int& out) override {
        out = mssGetStateOfTask(1);
    }
};
"#,
        )
        .unwrap();

        fs::write(
            root.join("inc/worker.hpp"),
            r#"#pragma once
struct BigFrame {
    char payload[4096];
};
class Transport {
public:
    void flush();
    void flush(int flags);
};
class BaseTask {
public:
    BaseTask(int prio);
};
class ChildUnit {
public:
    ChildUnit(int id);
    ~ChildUnit();
};
class HeapJob {
public:
    HeapJob(int code);
    ~HeapJob();
};
class StackOnlyObj {
public:
    StackOnlyObj(int v);
    ~StackOnlyObj();
};
namespace net {
class Server {
public:
    class Impl {
    public:
        void run();
    };
};
}
class Worker : public BaseTask {
public:
    Worker(int prio);
    void set_hook();
    void execute(const BigFrame& in_frame);
private:
    Transport m_tx;
    ChildUnit m_unit;
    void (*m_cb)(int);
};
"#,
        )
        .unwrap();

        let worker_cpp_v1 = r#"#include "ble_rom.h"
#include "codec.h"
#include "channel.ipp"
#include "worker.hpp"

void Transport::flush() {}
void Transport::flush(int flags) { (void)flags; }
BaseTask::BaseTask(int prio) { (void)prio; }
ChildUnit::ChildUnit(int id) { (void)id; }
ChildUnit::~ChildUnit() {}
HeapJob::HeapJob(int code) { (void)code; }
HeapJob::~HeapJob() {}
StackOnlyObj::StackOnlyObj(int v) { (void)v; }
StackOnlyObj::~StackOnlyObj() {}

template<typename M>
void on_pkt(int code) {
    (void)code;
}

namespace net {
void Server::Impl::run() {
    mssGetStateOfTask(2);
}
}

Worker::Worker(int prio) : BaseTask(prio), m_unit(prio + 1) {}

void Worker::set_hook() {
    m_cb = &on_pkt<int>;
}

void Worker::execute(const BigFrame& in_frame) {
    const BigFrame& local_ref = in_frame;
    (void)local_ref;
    StackOnlyObj raii_local(7);
    HeapJob* job = new HeapJob(42);
    this->m_tx.flush(1);
    m_cb(9);
    delete job;
}
"#;
        let worker_cpp_path = root.join("src/worker.cpp");
        fs::write(&worker_cpp_path, worker_cpp_v1).unwrap();

        let (model, cache_dir, _) = WorkspaceEngine::prepare_model(root, None, None, Some(64));
        let (mut engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});

        // A. Header-only ROM prototypes promoted with real `.h` path, lineStart, and signature
        let mss_node = engine
            .graph
            .nodes
            .values()
            .find(|n| n.name == "mssGetStateOfTask")
            .expect("Header-only prototype mssGetStateOfTask must be promoted to a navigable node");
        assert!(mss_node.is_external);
        assert!(mss_node.file.ends_with("ble_rom.h") || mss_node.file.ends_with("codec.h"));
        assert!(!mss_node.abs_path.is_empty(), "Promoted header node must carry real absPath");
        assert!(mss_node.line_start >= 1);
        assert!(mss_node.signature.contains("mssGetStateOfTask"));

        // B. `.ipp` template method & C++ `.h` struct override method & `namespace net { Server::Impl::run }`
        assert!(
            engine.graph.nodes.values().any(|n| n.qualified_name == "net::Channel::send_pkt"),
            ".ipp template method must be parsed via tree-sitter-cpp"
        );
        assert!(
            engine.graph.nodes.values().any(|n| n.qualified_name == "SubCodec::encode"),
            "C++ struct inheritance .h header must be parsed via tree-sitter-cpp"
        );
        assert!(
            engine.graph.nodes.values().any(|n| n.qualified_name == "net::Server::Impl::run"),
            "Nested class out-of-line method inside namespace must keep `net::` prefix"
        );

        // C. C++ `const BigFrame& local_ref` must NOT add 4096B value size to stack_bytes
        let exec_node = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name == "Worker::execute")
            .cloned()
            .expect("Worker::execute node");
        assert!(
            exec_node.stack_bytes < 512,
            "Reference `const BigFrame&` must count as pointer/alias size, not 4096B (got {}B)",
            exec_node.stack_bytes
        );

        // D. Explicit constructor / destructor edges & cross-file class fields
        let ctor_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name == "Worker::Worker")
            .expect("Worker::Worker")
            .id
            .clone();
        let ctor_slice = engine.get_butterfly_slice(&ctor_id, 1, 1, 24, true).unwrap();
        let ctor_callees: Vec<&str> = ctor_slice
            .downstream_nodes
            .iter()
            .map(|n| n.qualified_name.as_str())
            .collect();
        assert!(ctor_callees.contains(&"BaseTask::BaseTask"), "`: BaseTask(prio)` edge missing");
        assert!(ctor_callees.contains(&"ChildUnit::ChildUnit"), "`: m_unit(prio + 1)` edge missing");

        let exec_slice = engine
            .get_butterfly_slice(&exec_node.id, 1, 1, 24, true)
            .unwrap();
        let exec_callees: Vec<&str> = exec_slice
            .downstream_nodes
            .iter()
            .map(|n| n.qualified_name.as_str())
            .collect();
        assert!(exec_callees.contains(&"StackOnlyObj::StackOnlyObj"), "stack `T x(...)` ctor missing");
        assert!(
            !exec_callees.contains(&"StackOnlyObj::~StackOnlyObj"),
            "implicit scope-exit RAII dtor must be omitted"
        );
        assert!(exec_callees.contains(&"HeapJob::HeapJob"), "`new HeapJob(42)` ctor missing");
        assert!(exec_callees.contains(&"HeapJob::~HeapJob"), "`delete job` dtor missing");
        assert!(
            exec_callees.contains(&"on_pkt"),
            "cross-file member callback `m_cb = &on_pkt<int>` -> `m_cb(9)` must stitch"
        );
        // Overloaded `this->m_tx.flush(1)` must bind to 1-arg `Transport::flush(int)`
        let flush_int_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name == "Transport::flush" && n.param_type_sig.len() == 1)
            .expect("Transport::flush(int)")
            .id
            .clone();
        assert!(
            exec_slice.downstream_nodes.iter().any(|n| n.id == flush_int_id),
            "`this->m_tx.flush(1)` must resolve cross-file member & 1-arg overload"
        );

        // E. Qualified C++ wordAtCursor resolution (`net::Server::Impl::run`)
        let qual_cur = engine.resolve_at_cursor_with_word(
            &worker_cpp_path.to_string_lossy(),
            23,
            10,
            Some("net::Server::Impl::run"),
        );
        assert_eq!(
            qual_cur.focus_symbol.as_ref().unwrap().qualified_name,
            "net::Server::Impl::run"
        );

        // F. Incremental edit switching `this->m_tx.flush(1)` -> `this->m_tx.flush()` (0-arg overload!)
        //    MUST take O(1-file) `try_patch_single_file` fast path instead of full workspace rebuild!
        let worker_cpp_v2 = worker_cpp_v1.replace("this->m_tx.flush(1);", "this->m_tx.flush();");
        engine
            .did_change_file(&worker_cpp_path.to_string_lossy(), Some(&worker_cpp_v2))
            .unwrap();
        assert!(
            engine.last_change_fast_patched(),
            "Editing overloaded C++ calls must succeed via O(1-file) try_patch_single_file fast path"
        );
        let flush_void_id = engine
            .graph
            .nodes
            .values()
            .find(|n| n.qualified_name == "Transport::flush" && n.param_type_sig.is_empty())
            .expect("Transport::flush()")
            .id
            .clone();
        let exec_slice2 = engine
            .get_butterfly_slice(&exec_node.id, 1, 1, 24, true)
            .unwrap();
        assert!(
            exec_slice2.downstream_nodes.iter().any(|n| n.id == flush_void_id),
            "Incremental fast-patch must switch edge to 0-arg Transport::flush()"
        );
    }

    #[test]
    fn test_overloaded_cpp_method_header_and_qualified_global_type_const_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::write(
            root.join("net.hpp"),
            r#"#pragma once
#define MAX_N 64
namespace net {
struct BigFrame {
    int hdr;
    char body[MAX_N];
};
extern int g_var;
class ClassB {
public:
    void init();
    void init(int x);
};
}
"#,
        )
        .unwrap();

        let cpp_path = root.join("net.cpp");
        fs::write(
            &cpp_path,
            r#"#include "net.hpp"
namespace net {
int g_var = 0;
}
void writer_fn() { net::g_var = 1; }
void net::ClassB::init() {}
void net::ClassB::init(int x) {
    int v = net::g_var + x;
    (void)v;
}
"#,
        )
        .unwrap();

        let (model, cache_dir, _) = WorkspaceEngine::prepare_model(root, None, None, Some(64));
        let (engine, _) = WorkspaceEngine::build_from_model(model, cache_dir, |_| {});
        let cpp_str = cpp_path.to_string_lossy().to_string();

        // 1. Overloaded out-of-line C++ method header at L7 (`void net::ClassB::init(int x)`)
        //    with `wordAtCursor = "ClassB::init"` or `"net::ClassB::init"` MUST resolve to
        //    `FUNCTION_HEADER` for the `(int)` overload, NOT `SYMBOL_REF` to the `()` overload!
        for word in ["ClassB::init", "net::ClassB::init"] {
            let res = engine.resolve_at_cursor_with_word(&cpp_str, 7, 18, Some(word));
            assert_eq!(res.matched_by, "FUNCTION_HEADER");
            let focus = res.focus_symbol.expect("focus symbol on L7");
            assert_eq!(focus.qualified_name, "net::ClassB::init");
            assert_eq!(
                focus.param_type_sig,
                vec!["int".to_string()],
                "L7 header with word `{}` must resolve to 1-arg overload, got id {}",
                word,
                focus.id
            );
        }

        // L6 (`void net::ClassB::init()`) resolves to the 0-arg overload
        let res0 = engine.resolve_at_cursor_with_word(&cpp_str, 6, 18, Some("ClassB::init"));
        assert_eq!(res0.matched_by, "FUNCTION_HEADER");
        assert!(res0.focus_symbol.unwrap().param_type_sig.is_empty());

        // 2. Qualified C++ global variable lookup (`"net::g_var"`) preserves writers & readers
        let gv = engine
            .inspect_global_var("net::g_var")
            .expect("Qualified `net::g_var` must resolve global variable");
        assert_eq!(gv.name, "g_var");
        assert!(gv.writers.iter().any(|w| w.name == "writer_fn"));
        assert!(gv.readers.iter().any(|r| r.qualified_name == "net::ClassB::init"));

        let cur_gv = engine.resolve_at_cursor_with_word(&cpp_str, 8, 13, Some("net::g_var"));
        assert_eq!(cur_gv.entity_kind, "GLOBAL_VAR");
        assert_eq!(cur_gv.global_var_info.unwrap().name, "g_var");

        // 3. Qualified C++ struct/class type layout lookup (`"net::BigFrame"`, `"::net::BigFrame"`)
        let tl = engine
            .inspect_type_layout("net::BigFrame")
            .expect("Qualified `net::BigFrame` must resolve struct layout");
        assert_eq!(tl.total_bytes, 68);
        assert!(engine.inspect_type_layout("::net::BigFrame").is_some());

        // 4. Qualified constant macro hover lookup (`"net::MAX_N"`)
        let hv = engine
            .get_hover_info(&cpp_str, 8, 1, "net::MAX_N")
            .expect("Qualified `net::MAX_N` must fallback to macro constant hover");
        assert_eq!(hv.kind, "MACRO_CONST");
        assert!(hv.markdown.contains("64"));
    }
}
