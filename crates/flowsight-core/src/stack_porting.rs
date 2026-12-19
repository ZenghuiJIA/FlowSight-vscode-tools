use crate::preprocessor::eval_const_expr;
use crate::project_db::{is_ignored_dir_name, normalize_slash, read_text_auto};
use crate::symbol_graph::{edge_to_dto, SymbolGraph};
use crate::types::{
    is_os_kernel_api, ArchLayer, ConfigMacroDto, CoreFileItemDto, DomainProfile, EdgeKind,
    FeatureChainResponse, FlowStepDto, GlobalVarDto, HalInterfaceItemDto, PortingBoundaryDto,
    PortingBundleResponse, StackMetricsDto, StateMachineStepDto, StateMachineTimelineDto,
    SymbolNodeDto, WorkspaceProjectModel,
};
use regex::Regex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

fn strip_cpp_return_type(before_paren: &str) -> &str {
    // Strip leading return type while preserving spaces inside template `<...>` or `operator ...`
    let s = before_paren.trim();
    if let Some(op_idx) = s.find("operator") {
        // Keep qualifier before `operator`, drop return type before qualifier
        let prefix = &s[..op_idx];
        let mut depth = 0i32;
        let mut last_ws = None;
        for (i, ch) in prefix.char_indices() {
            match ch {
                '<' => depth += 1,
                '>' => depth = (depth - 1).max(0),
                c if c.is_whitespace() && depth == 0 => last_ws = Some(i),
                _ => {}
            }
        }
        return match last_ws {
            Some(ws) => s[ws..].trim(),
            None => s,
        };
    }
    let mut depth = 0i32;
    let mut last_ws = None;
    for (i, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => depth = (depth - 1).max(0),
            c if c.is_whitespace() && depth == 0 => last_ws = Some(i),
            _ => {}
        }
    }
    match last_ws {
        Some(ws) => s[ws..].trim().trim_start_matches(['*', '&']),
        None => s.trim_start_matches(['*', '&']),
    }
}

pub fn lookup_su_stack(
    su_map: &HashMap<String, u32>,
    rel_file: &str,
    qualified_name: &str,
    name: &str,
) -> Option<u32> {
    let base_file = rel_file
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or(rel_file)
        .to_ascii_lowercase();
    if !base_file.is_empty() {
        if let Some(&b) = su_map.get(&format!("{}::{}", base_file, qualified_name)) {
            return Some(b);
        }
        if let Some(&b) = su_map.get(&format!("{}::{}", base_file, name)) {
            return Some(b);
        }
    }
    su_map
        .get(qualified_name)
        .copied()
        .or_else(|| su_map.get(name).copied())
}

fn extract_su_file_basename(line_prefix: &str) -> String {
    line_prefix
        .trim()
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn insert_su_line(map: &mut HashMap<String, u32>, line: &str, re_cpp: &Regex, re_simple: &Regex) {
    let t = line.trim();
    if let Some(caps) = re_cpp.captures(t) {
        if let Ok(bytes) = caps[2].parse::<u32>() {
            let match_start = caps.get(0).map(|m| m.start()).unwrap_or(0);
            let file_prefix = extract_su_file_basename(&t[..match_start]);
            let raw_sym = caps[1].trim();
            // Extract unqualified & qualified C++ function name before parameter `(` (preserving `operator()`)
            let before_paren = if let Some(op_idx) = raw_sym.find("operator()") {
                &raw_sym[..op_idx + "operator()".len()]
            } else {
                raw_sym.split('(').next().unwrap_or(raw_sym).trim()
            };
            let qual = strip_cpp_return_type(before_paren);
            if !qual.is_empty() {
                if !file_prefix.is_empty() {
                    map.insert(format!("{}::{}", file_prefix, qual), bytes);
                }
                map.entry(qual.to_string()).or_insert(bytes);
                if let Some(short) = qual.rsplit("::").next() {
                    if !short.is_empty() && short != qual {
                        if !file_prefix.is_empty() {
                            map.entry(format!("{}::{}", file_prefix, short)).or_insert(bytes);
                        }
                        map.entry(short.to_string()).or_insert(bytes);
                    }
                }
            }
            return;
        }
    }
    if let Some(caps) = re_simple.captures(t) {
        if let Ok(bytes) = caps[2].parse::<u32>() {
            let match_start = caps.get(0).map(|m| m.start()).unwrap_or(0);
            let file_prefix = if match_start > 0 {
                extract_su_file_basename(&t[..match_start])
            } else {
                String::new()
            };
            let sym = caps[1].trim();
            if !sym.is_empty() {
                if !file_prefix.is_empty() {
                    map.insert(format!("{}::{}", file_prefix, sym), bytes);
                }
                map.entry(sym.to_string()).or_insert(bytes);
            }
        }
    }
}

/// Scan `.su` (GCC `-fstack-usage`) and Keil ARMCC/ARMCLANG `.htm` callgraph stack reports
/// inside the workspace and deep build directories (CMake/Zephyr/ESP-IDF/PlatformIO `.pio`).
pub fn scan_su_stack_usage_files(root: &Path) -> HashMap<String, u32> {
    let mut map = HashMap::new();
    let re_cpp = Regex::new(r":\d+:\d+:(.+?)\s+(\d+)\s+(?:static|dynamic|bounded)").unwrap();
    let re_simple = Regex::new(r":([a-zA-Z_]\w*)\s+(\d+)\s+(?:static|dynamic|bounded)").unwrap();
    let re_keil_htm = Regex::new(
        r"(?i)<strong[^>]*><a[^>]*></a>\s*([^<]+?)\s*</strong>\s*\([^)]*Stack size\s+(\d+)\s+bytes",
    )
    .unwrap();

    let mut htm_reads = 0usize;
    for entry in WalkDir::new(root)
        .max_depth(10)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            let low = name.to_ascii_lowercase();
            e.depth() == 0
                || !e.file_type().is_dir()
                || ((name == ".pio" || name == ".build" || !name.starts_with('.'))
                    && !matches!(
                        low.as_str(),
                        "node_modules" | "target" | "docs" | "doc" | "doxygen" | "html" | ".git"
                    ))
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase());
        if ext.as_deref() == Some("su") {
            if let Some(txt) = read_text_auto(entry.path()) {
                for line in txt.lines() {
                    insert_su_line(&mut map, line, &re_cpp, &re_simple);
                }
            }
        } else if ext.as_deref() == Some("htm") && htm_reads < 64 {
            htm_reads += 1;
            if let Some(txt) = read_text_auto(entry.path()) {
                if txt.contains("Static Call Graph") || txt.contains("Stack size") {
                    for caps in re_keil_htm.captures_iter(&txt) {
                        if let Ok(bytes) = caps[2].parse::<u32>() {
                            let raw_sym = caps[1].trim();
                            let sym = raw_sym.split('(').next().unwrap_or(raw_sym).trim();
                            if !sym.is_empty() {
                                map.insert(sym.to_string(), bytes);
                                if let Some(short) = sym.rsplit("::").next() {
                                    if !short.is_empty() && short != sym {
                                        map.entry(short.to_string()).or_insert(bytes);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    map
}

pub fn parse_su_text(su_text: &str) -> HashMap<String, u32> {
    let mut map = HashMap::new();
    let re_cpp = Regex::new(r":\d+:\d+:(.+?)\s+(\d+)\s+(?:static|dynamic|bounded)").unwrap();
    let re_simple = Regex::new(r"^([a-zA-Z_][\w:]*)\s+(\d+)\b").unwrap();
    for line in su_text.lines() {
        insert_su_line(&mut map, line, &re_cpp, &re_simple);
    }
    map
}

/// Build complete Studio FeatureChainResponse centered on `root_symbol_id`.
pub fn build_feature_chain(
    graph: &SymbolGraph,
    model: &WorkspaceProjectModel,
    root_symbol_id: &str,
    max_depth: usize,
    max_nodes: usize,
    layer_overrides: &HashMap<String, ArchLayer>,
    extra_su_stacks: &HashMap<String, u32>,
) -> Result<FeatureChainResponse, String> {
    build_feature_chain_with_budget(
        graph,
        model,
        root_symbol_id,
        max_depth,
        max_nodes,
        layer_overrides,
        extra_su_stacks,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_feature_chain_with_budget(
    graph: &SymbolGraph,
    model: &WorkspaceProjectModel,
    root_symbol_id: &str,
    max_depth: usize,
    max_nodes: usize,
    layer_overrides: &HashMap<String, ArchLayer>,
    extra_su_stacks: &HashMap<String, u32>,
    budget_override: Option<u32>,
) -> Result<FeatureChainResponse, String> {
    let root_node = graph
        .nodes
        .get(root_symbol_id)
        .ok_or_else(|| format!("Symbol not found: {}", root_symbol_id))?;

    // Collect subgraph nodes: 1 hop upstream (if not main) + downstream BFS up to max_depth/max_nodes
    let mut collected_ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    seen.insert(root_symbol_id.to_string());
    collected_ids.push(root_symbol_id.to_string());

    if root_node.name != "main" {
        if let Some(in_eids) = graph.incoming.get(root_symbol_id) {
            for eid in in_eids.iter().take(4) {
                if let Some(e) = graph.edges.get(eid) {
                    if seen.insert(e.source.clone()) {
                        collected_ids.push(e.source.clone());
                    }
                }
            }
        }
    }

    let mut q: VecDeque<(String, usize)> = VecDeque::from([(root_symbol_id.to_string(), 0)]);
    while let Some((curr, depth)) = q.pop_front() {
        if depth >= max_depth || collected_ids.len() >= max_nodes {
            continue;
        }
        if let Some(out_eids) = graph.outgoing.get(&curr) {
            for eid in out_eids {
                if let Some(e) = graph.edges.get(eid) {
                    if seen.insert(e.target.clone()) {
                        collected_ids.push(e.target.clone());
                        q.push_back((e.target.clone(), depth + 1));
                        if collected_ids.len() >= max_nodes {
                            break;
                        }
                    }
                }
            }
        }
    }

    let mut nodes: Vec<SymbolNodeDto> = collected_ids
        .iter()
        .filter_map(|id| {
            let mut n = graph.nodes.get(id)?.clone();
            if let Some(ov) = layer_overrides.get(id) {
                n.layer = *ov;
            }
            if let Some(su_b) = lookup_su_stack(&extra_su_stacks, &n.file, &n.qualified_name, &n.name) {
                n.stack_bytes = su_b;
                n.stack_is_su = true;
            }
            Some(n)
        })
        .collect();

    let node_map: HashMap<String, SymbolNodeDto> =
        nodes.iter().map(|n| (n.id.clone(), n.clone())).collect();

    // Collect subgraph edges via `graph.outgoing` (O(subgraph)) instead of scanning all workspace edges
    let mut edges = Vec::new();
    let mut seen_eids: HashSet<&str> = HashSet::new();
    for nid in &collected_ids {
        if let Some(out_eids) = graph.outgoing.get(nid) {
            for eid in out_eids {
                if seen_eids.insert(eid.as_str()) {
                    if let Some(e) = graph.edges.get(eid) {
                        if seen.contains(&e.target) {
                            edges.push(edge_to_dto(e));
                        }
                    }
                }
            }
        }
    }

    let stack_metrics = compute_stack_metrics(
        graph,
        model,
        root_symbol_id,
        &collected_ids,
        &node_map,
        &edges,
        extra_su_stacks.len(),
        budget_override,
    );

    let (porting_boundary, data_relays) =
        compute_porting_boundary(graph, model, &collected_ids, &node_map, &edges);

    let state_machines = extract_state_machines(graph, &collected_ids, &edges);
    let static_flow_outline = build_flow_outline(root_symbol_id, &nodes, &edges);

    nodes.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line_start.cmp(&b.line_start)));

    Ok(FeatureChainResponse {
        domain_profile: graph.domain_profile,
        root_symbol_id: root_symbol_id.to_string(),
        entry_name: root_node.name.clone(),
        summary: root_node.brief.clone(),
        nodes,
        edges,
        stack_metrics,
        porting_boundary,
        static_flow_outline,
        state_machines,
        data_relays,
    })
}

#[allow(clippy::too_many_arguments)]
fn compute_stack_metrics(
    graph: &SymbolGraph,
    model: &WorkspaceProjectModel,
    root_id: &str,
    node_ids: &[String],
    node_map: &HashMap<String, SymbolNodeDto>,
    edges: &[crate::types::RelationEdgeDto],
    extra_su_cnt: usize,
    budget_override: Option<u32>,
) -> StackMetricsDto {
    let mut adj: HashMap<String, Vec<&crate::types::RelationEdgeDto>> = HashMap::new();
    for id in node_ids {
        adj.insert(id.clone(), Vec::new());
    }
    for e in edges {
        if let Some(v) = adj.get_mut(&e.source) {
            v.push(e);
        }
    }

    // Build synchronous-only adjacency for stack frame summation:
    // exclude `Bind` (registration) and `AsyncCallback` (separate thread/task/ISR stack!).
    // Also detect explicit base-method super-calls (`Derived::f -> Base::f` paired with CHA
    // `Base::f --VirtualCall--> Derived::f`) so they don't form false recursion cycles.
    let mut direct_call_pairs: HashSet<(&str, &str)> = HashSet::new();
    for e in edges {
        if e.relation_type == crate::types::EdgeRelationType::Call {
            direct_call_pairs.insert((e.source.as_str(), e.target.as_str()));
        }
    }

    let mut sync_adj: HashMap<String, Vec<&crate::types::RelationEdgeDto>> = HashMap::new();
    for id in node_ids {
        sync_adj.insert(id.clone(), Vec::new());
    }
    for e in edges {
        if e.relation_type == crate::types::EdgeRelationType::Bind
            || e.kind == EdgeKind::AsyncCallback
        {
            continue;
        }
        // Skip CHA virtual back-edge `Base::f --VirtualCall--> Derived::f` when `Derived::f`
        // explicitly super-calls `Base::f` (same method name), avoiding false recursion cycles.
        if e.relation_type == crate::types::EdgeRelationType::VirtualCall
            && direct_call_pairs.contains(&(e.target.as_str(), e.source.as_str()))
        {
            let same_method = node_map
                .get(&e.source)
                .zip(node_map.get(&e.target))
                .map(|(s, t)| s.name == t.name)
                .unwrap_or(false);
            if same_method {
                continue;
            }
        }
        if let Some(v) = sync_adj.get_mut(&e.source) {
            v.push(e);
        }
    }

    // Exact Tarjan SCC cycle detection over synchronous edges (captures ALL nodes in overlapping cycles)
    let mut rec_nodes: HashSet<String> = HashSet::new();
    let mut rec_edges: HashSet<String> = HashSet::new();
    {
        struct TarjanState<'a> {
            adj: &'a HashMap<String, Vec<&'a crate::types::RelationEdgeDto>>,
            index: usize,
            indices: HashMap<String, usize>,
            lowlink: HashMap<String, usize>,
            on_stack: HashSet<String>,
            stack: Vec<String>,
            rec_nodes: &'a mut HashSet<String>,
            rec_edges: &'a mut HashSet<String>,
        }
        fn strongconnect(u: &str, st: &mut TarjanState<'_>) {
            let idx = st.index;
            st.index += 1;
            st.indices.insert(u.to_string(), idx);
            st.lowlink.insert(u.to_string(), idx);
            st.stack.push(u.to_string());
            st.on_stack.insert(u.to_string());

            if let Some(list) = st.adj.get(u) {
                for e in list {
                    let v = e.target.as_str();
                    if !st.indices.contains_key(v) {
                        strongconnect(v, st);
                        let lv = st.lowlink[v];
                        if let Some(lu) = st.lowlink.get_mut(u) {
                            *lu = (*lu).min(lv);
                        }
                    } else if st.on_stack.contains(v) {
                        let iv = st.indices[v];
                        if let Some(lu) = st.lowlink.get_mut(u) {
                            *lu = (*lu).min(iv);
                        }
                    }
                }
            }

            if st.lowlink[u] == st.indices[u] {
                let mut scc = Vec::new();
                while let Some(w) = st.stack.pop() {
                    st.on_stack.remove(&w);
                    let done = w == u;
                    scc.push(w);
                    if done {
                        break;
                    }
                }
                let has_self_loop = scc.len() == 1
                    && st
                        .adj
                        .get(&scc[0])
                        .map(|list| list.iter().any(|e| e.target == scc[0]))
                        .unwrap_or(false);
                if scc.len() > 1 || has_self_loop {
                    let scc_set: HashSet<&str> = scc.iter().map(|s| s.as_str()).collect();
                    for n in &scc {
                        st.rec_nodes.insert(n.clone());
                        if let Some(list) = st.adj.get(n) {
                            for e in list {
                                if scc_set.contains(e.target.as_str()) {
                                    st.rec_edges.insert(e.id.clone());
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut st = TarjanState {
            adj: &sync_adj,
            index: 0,
            indices: HashMap::new(),
            lowlink: HashMap::new(),
            on_stack: HashSet::new(),
            stack: Vec::new(),
            rec_nodes: &mut rec_nodes,
            rec_edges: &mut rec_edges,
        };
        strongconnect(root_id, &mut st);
        for id in node_ids {
            if !st.indices.contains_key(id) {
                strongconnect(id, &mut st);
            }
        }
    }

    #[derive(Clone)]
    struct PathRes {
        stack: u32,
        depth: usize,
        nodes: Vec<String>,
        edges: Vec<String>,
    }

    fn best_from(
        u: &str,
        adj: &HashMap<String, Vec<&crate::types::RelationEdgeDto>>,
        node_map: &HashMap<String, SymbolNodeDto>,
        rec_nodes: &HashSet<String>,
        on_path: &mut HashSet<String>,
        memo: &mut HashMap<String, PathRes>,
        budget: &mut usize,
    ) -> (PathRes, bool) {
        let can_use_memo = !rec_nodes.contains(u);
        if can_use_memo {
            if let Some(cached) = memo.get(u) {
                return (cached.clone(), false);
            }
        }
        let self_stk = node_map.get(u).map(|n| n.stack_bytes).unwrap_or(0);
        if *budget == 0 {
            return (
                PathRes {
                    stack: self_stk,
                    depth: 1,
                    nodes: vec![u.to_string()],
                    edges: Vec::new(),
                },
                true,
            );
        }
        *budget = budget.saturating_sub(1);
        on_path.insert(u.to_string());
        let mut best_child = PathRes {
            stack: 0,
            depth: 0,
            nodes: Vec::new(),
            edges: Vec::new(),
        };
        let mut hit_blocked = false;
        if let Some(list) = adj.get(u) {
            for e in list {
                if on_path.contains(&e.target) {
                    hit_blocked = true;
                    continue;
                }
                let (r, child_blocked) =
                    best_from(&e.target, adj, node_map, rec_nodes, on_path, memo, budget);
                hit_blocked |= child_blocked;
                if r.stack > best_child.stack
                    || (r.stack == best_child.stack && r.depth > best_child.depth)
                {
                    let mut ep = vec![e.id.clone()];
                    ep.extend(r.edges);
                    best_child = PathRes {
                        stack: r.stack,
                        depth: r.depth,
                        nodes: r.nodes,
                        edges: ep,
                    };
                }
            }
        }
        on_path.remove(u);
        let mut np = vec![u.to_string()];
        np.extend(best_child.nodes);
        let res = PathRes {
            stack: self_stk.saturating_add(best_child.stack),
            depth: 1 + best_child.depth,
            nodes: np,
            edges: best_child.edges,
        };
        if can_use_memo && !hit_blocked {
            memo.insert(u.to_string(), res.clone());
        }
        (res, hit_blocked)
    }

    let mut on_path = HashSet::new();
    let mut memo = HashMap::new();
    let mut budget = 4096usize;
    let (best, _) = best_from(
        root_id,
        &sync_adj,
        node_map,
        &rec_nodes,
        &mut on_path,
        &mut memo,
        &mut budget,
    );

    let large_stack_node_ids: Vec<String> = node_ids
        .iter()
        .filter(|id| {
            node_map
                .get(*id)
                .map(|n| !n.stack_warnings.is_empty() || n.stack_bytes >= 256)
                .unwrap_or(false)
        })
        .cloned()
        .collect();

    let os_apis_used: Vec<String> = node_ids
        .iter()
        .filter_map(|id| node_map.get(id))
        .filter(|n| is_os_kernel_api(&n.name))
        .map(|n| n.name.clone())
        .collect();

    let rtos_stk = graph.rtos_task_stacks.get(root_id).copied();
    let is_rtos = rtos_stk.is_some() || !os_apis_used.is_empty();

    let (runtime_req, stack_kind, default_budget_bytes, default_budget_label) =
        if graph.domain_profile == DomainProfile::LinuxKernel {
            (
                "LINUX_KERNEL_CONTEXT".to_string(),
                "KERNEL_THREAD_STACK".to_string(),
                8192u32,
                "Linux 内核线程栈上限 (8KB / 单帧警戒 1024B)".to_string(),
            )
        } else if is_rtos {
            let b = rtos_stk.unwrap_or(2048);
            (
                "RTOS_REQUIRED".to_string(),
                "PSP_RTOS_TASK".to_string(),
                b,
                format!("RTOS 任务分配栈 (PSP: {} B)", b),
            )
        } else {
            let msp = model
                .active_target()
                .and_then(|t| t.msp_stack_bytes)
                .unwrap_or(1024);
            let src = model
                .active_target()
                .and_then(|t| t.msp_stack_source.clone())
                .unwrap_or_else(|| format!("裸机主栈基准 (MSP: {} B)", msp));
            (
                "BARE_METAL_READY".to_string(),
                "MSP_BARE_METAL".to_string(),
                msp,
                src,
            )
        };
    let (budget_bytes, budget_label) = match budget_override.filter(|&b| b > 0) {
        Some(custom) => (custom, format!("自定义栈预算 ({} B)", custom)),
        None => (default_budget_bytes, default_budget_label),
    };

    let has_dynamic_on_critical = best.nodes.iter().any(|nid| {
        node_map
            .get(nid)
            .map(|n| n.stack_is_dynamic)
            .unwrap_or(false)
    });
    let usage_pct = ((best.stack as f64 / budget_bytes.max(1) as f64) * 1000.0).round() / 10.0;
    let overflow_risk = if !rec_nodes.is_empty() || usage_pct >= 85.0 {
        "CRITICAL"
    } else if usage_pct >= 60.0 || has_dynamic_on_critical {
        "WARNING"
    } else {
        "SAFE"
    }
    .to_string();

    let chain_su_calibrated = node_ids
        .iter()
        .filter(|id| {
            node_map
                .get(*id)
                .map(|n| n.stack_is_su)
                .unwrap_or(false)
        })
        .count();
    let has_rec = !rec_nodes.is_empty();
    StackMetricsDto {
        max_stack_bytes: best.stack,
        max_depth: best.depth,
        critical_path_node_ids: best.nodes,
        critical_path_edge_ids: best.edges,
        large_stack_node_ids,
        recursion_node_ids: rec_nodes.into_iter().collect(),
        recursion_edge_ids: rec_edges.into_iter().collect(),
        has_recursion: has_rec,
        runtime_req,
        os_apis_used,
        stack_kind,
        budget_stack_bytes: budget_bytes,
        budget_source_label: budget_label,
        budget_usage_percent: usage_pct,
        overflow_risk,
        su_calibrated_count: chain_su_calibrated.max(extra_su_cnt),
    }
}

fn compute_porting_boundary(
    graph: &SymbolGraph,
    model: &WorkspaceProjectModel,
    node_ids: &[String],
    node_map: &HashMap<String, SymbolNodeDto>,
    edges: &[crate::types::RelationEdgeDto],
) -> (PortingBoundaryDto, Vec<GlobalVarDto>) {
    let mut file_roles: HashMap<String, (String, usize)> = HashMap::new();
    let mut hal_map: HashMap<String, (SymbolNodeDto, Vec<String>, EdgeKind)> = HashMap::new();
    let mut used_globals: HashSet<String> = HashSet::new();
    let mut heap_call_node_ids: Vec<String> = Vec::new();

    for id in node_ids {
        let Some(node) = node_map.get(id) else {
            continue;
        };
        for g in &node.reads_globals {
            used_globals.insert(g.clone());
        }
        for g in &node.writes_globals {
            used_globals.insert(g.clone());
        }
        if node.calls_heap {
            heap_call_node_ids.push(id.clone());
        }
        if node.layer == ArchLayer::Hal || node.is_external {
            hal_map.insert(id.clone(), (node.clone(), Vec::new(), EdgeKind::Direct));
        } else if !node.file.is_empty() {
            let role = if node.layer == ArchLayer::App {
                "APP_REF"
            } else {
                "CORE"
            };
            file_roles
                .entry(node.file.clone())
                .and_modify(|(r, cnt)| {
                    *cnt += 1;
                    if role == "CORE" {
                        *r = "CORE".to_string();
                    }
                })
                .or_insert_with(|| (role.to_string(), 1));
        }
    }

    // Transitive #include closure from core/app files
    let mut queue: VecDeque<String> = file_roles.keys().cloned().collect();
    let mut visited_files: HashSet<String> = queue.iter().cloned().collect();
    while let Some(cur) = queue.pop_front() {
        if let Some(incs) = graph.file_includes_resolved.get(&cur) {
            for inc in incs {
                if visited_files.insert(inc.clone()) {
                    queue.push_back(inc.clone());
                    file_roles
                        .entry(inc.clone())
                        .or_insert_with(|| ("HEADER".to_string(), 0));
                }
            }
        }
    }

    for e in edges {
        if let Some((_hal_n, callers, via_kind)) = hal_map.get_mut(&e.target) {
            if let Some(src_n) = node_map.get(&e.source) {
                if src_n.layer != ArchLayer::Hal && !callers.contains(&src_n.name) {
                    callers.push(src_n.name.clone());
                    if e.kind != EdgeKind::Direct {
                        *via_kind = e.kind;
                    }
                }
            }
        }
    }

    let mut core_files_to_copy: Vec<CoreFileItemDto> = file_roles
        .into_iter()
        .map(|(file, (role, function_count))| CoreFileItemDto {
            abs_path: normalize_slash(&model.root_dir.join(&file)),
            file,
            role,
            function_count,
        })
        .collect();
    core_files_to_copy.sort_by(|a, b| a.role.cmp(&b.role).then_with(|| a.file.cmp(&b.file)));

    let hal_interfaces_to_replace: Vec<HalInterfaceItemDto> = hal_map
        .into_values()
        .map(|(node, called_by, via_kind)| HalInterfaceItemDto {
            node,
            called_by,
            via_kind,
        })
        .collect();

    let mut globals_used = Vec::new();
    let mut total_static_ram_bytes = 0u32;

    for gname in used_globals {
        if let Some(g) = graph.globals_by_name.get(&gname) {
            let mut visited = HashSet::new();
            let elem = crate::ast_parser::sizeof_c_type_with_consts(
                &g.base_type,
                g.is_ptr,
                graph.arch_bits,
                graph.target_abi,
                &graph.type_map,
                &graph.const_map,
                &mut visited,
            );
            let cnt: u32 = g
                .array_dims
                .iter()
                .map(|d| {
                    eval_const_expr(d, &graph.const_map)
                        .unwrap_or(1)
                        .max(1) as u32
                })
                .product::<u32>()
                .max(1);
            let bytes = elem.saturating_mul(cnt);
            total_static_ram_bytes = total_static_ram_bytes.saturating_add(bytes);

            let mut readers = Vec::new();
            let mut writers = Vec::new();
            let mut has_isr_or_init_writer = false;
            let mut has_runtime_reader = false;
            for id in node_ids {
                if let Some(n) = node_map.get(id) {
                    if n.writes_globals.contains(&gname) {
                        writers.push(n.name.clone());
                        if n.is_isr || n.name.to_ascii_lowercase().contains("init") {
                            has_isr_or_init_writer = true;
                        }
                    }
                    if n.reads_globals.contains(&gname) {
                        readers.push(n.name.clone());
                        if !n.is_isr && !n.name.to_ascii_lowercase().contains("init") {
                            has_runtime_reader = true;
                        }
                    }
                }
            }

            globals_used.push(GlobalVarDto {
                name: g.name.clone(),
                type_str: g.type_str.clone(),
                bytes,
                file: g.rel_file.clone(),
                line: g.line,
                is_static: g.is_static,
                section: ".bss/.data".to_string(),
                readers,
                writers,
                is_cross_context: has_isr_or_init_writer && has_runtime_reader,
            });
        }
    }

    let config_macros: Vec<ConfigMacroDto> = model
        .active_target()
        .map(|t| {
            t.defines
                .iter()
                .take(24)
                .map(|(k, v)| ConfigMacroDto {
                    name: k.clone(),
                    default_val: v.clone().unwrap_or_else(|| "1".to_string()),
                    file: t
                        .project_file
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .and_then(|s| s.to_str())
                        .unwrap_or("Project Config")
                        .to_string(),
                    purpose: format!("构建目标宏 ({})", t.name),
                })
                .collect()
        })
        .unwrap_or_default();

    let data_relays: Vec<GlobalVarDto> = globals_used
        .iter()
        .filter(|g| g.readers.len() + g.writers.len() >= 2)
        .take(10)
        .cloned()
        .collect();

    (
        PortingBoundaryDto {
            core_files_to_copy,
            hal_interfaces_to_replace,
            globals_used,
            total_static_ram_bytes,
            heap_call_node_ids,
            config_macros,
        },
        data_relays,
    )
}

fn extract_state_machines(
    graph: &SymbolGraph,
    node_ids: &[String],
    edges: &[crate::types::RelationEdgeDto],
) -> Vec<StateMachineTimelineDto> {
    let mut out = Vec::new();
    for id in node_ids {
        let Some(fm) = graph.func_meta.get(id) else {
            continue;
        };
        if !fm.has_switch || fm.switch_cases.len() < 2 {
            continue;
        }
        let fn_edges: Vec<&crate::types::RelationEdgeDto> =
            edges.iter().filter(|e| e.source == *id).collect();
        let steps: Vec<StateMachineStepDto> = fm
            .switch_cases
            .iter()
            .map(|case_name| {
                let mut triggered = Vec::new();
                let exact_case_cond = format!("case {}", case_name);
                for e in &fn_edges {
                    if e.conditions
                        .iter()
                        .any(|c| c == &exact_case_cond || c == case_name)
                        && !triggered.contains(&e.target)
                    {
                        triggered.push(e.target.clone());
                    }
                }
                StateMachineStepDto {
                    state_name: case_name.clone(),
                    line: fm.line_start,
                    triggered_node_ids: triggered,
                }
            })
            .collect();
        out.push(StateMachineTimelineDto {
            owner_fn_id: id.clone(),
            owner_fn_name: fm.name.clone(),
            switch_expr: fm.switch_expr.clone().unwrap_or_else(|| "state".to_string()),
            steps,
        });
    }
    out
}

fn build_flow_outline(
    root_id: &str,
    nodes: &[SymbolNodeDto],
    edges: &[crate::types::RelationEdgeDto],
) -> Vec<FlowStepDto> {
    let mut steps = Vec::new();
    let mut seen = HashSet::new();
    let node_map: HashMap<&str, &SymbolNodeDto> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut order = Vec::new();

    let mut q = VecDeque::from([root_id.to_string()]);
    seen.insert(root_id.to_string());
    while let Some(c) = q.pop_front() {
        order.push(c.clone());
        if order.len() >= 10 {
            break;
        }
        for e in edges.iter().filter(|e| e.source == c) {
            if seen.insert(e.target.clone()) {
                q.push_back(e.target.clone());
            }
        }
    }

    for (idx, sid) in order.into_iter().enumerate() {
        if let Some(n) = node_map.get(sid.as_str()) {
            let tag = if n.layer == ArchLayer::Hal {
                "HAL"
            } else if n.is_callback || n.is_isr {
                "CALLBACK"
            } else if n.has_state_machine {
                "FSM"
            } else {
                "INIT"
            };
            steps.push(FlowStepDto {
                id: format!("flow_{}", idx),
                stage: format!("步骤 {}", idx + 1),
                title: format!("{}()", n.name),
                node_id: sid,
                detail: n.brief.clone(),
                tag: tag.to_string(),
            });
        }
    }
    steps
}

pub fn generate_porting_bundle(
    graph: &SymbolGraph,
    model: &WorkspaceProjectModel,
    root_symbol_id: &str,
    layer_overrides: &HashMap<String, ArchLayer>,
    export_dir: Option<&Path>,
) -> Result<PortingBundleResponse, String> {
    let chain = build_feature_chain(
        graph,
        model,
        root_symbol_id,
        12,
        512,
        layer_overrides,
        &HashMap::new(),
    )?;
    let feat_slug: String = chain
        .entry_name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    let feat_slug = feat_slug.trim_matches('_');
    let feat_slug = if feat_slug.is_empty() { "feature" } else { feat_slug };
    let is_cpp_bundle = chain.porting_boundary.core_files_to_copy.iter().any(|f| {
        let low = f.file.to_ascii_lowercase();
        low.ends_with(".cpp") || low.ends_with(".cc") || low.ends_with(".cxx") || low.ends_with(".hpp")
    }) || chain
        .porting_boundary
        .hal_interfaces_to_replace
        .iter()
        .any(|h| h.node.qualified_name.contains("::"));
    let adapter_file_name = format!(
        "port_{}_adapter.{}",
        feat_slug,
        if is_cpp_bundle { "cpp" } else { "c" }
    );

    let header_includes: String = chain
        .porting_boundary
        .core_files_to_copy
        .iter()
        .filter(|f| {
            let low = f.file.to_ascii_lowercase();
            low.ends_with(".h") || low.ends_with(".hpp") || low.ends_with(".hh") || low.ends_with(".hxx")
        })
        .map(|f| {
            let src_disk = if Path::new(&f.abs_path).is_file() {
                PathBuf::from(&f.abs_path)
            } else {
                model.root_dir.join(&f.file)
            };
            let inc_rel = safe_export_rel_path(&f.file, &src_disk);
            format!("#include \"{}\"", inc_rel)
        })
        .collect::<Vec<_>>()
        .join("\n");

    let stubs: String = chain
        .porting_boundary
        .hal_interfaces_to_replace
        .iter()
        .map(|h| {
            let mut clean_sig = h
                .node
                .signature
                .replace("__WEAK ", "")
                .replace("__weak ", "")
                .replace("extern ", "")
                .replace("static ", "")
                .replace("__inline ", "")
                .replace("inline ", "")
                .trim()
                .to_string();
            // Convert synthetic external boundary signatures into valid C/C++ stub signatures
            if clean_sig.starts_with("/*") || clean_sig.contains("(...)") || clean_sig.is_empty() {
                clean_sig = format!("int {}(void)", h.node.name);
            }
            let is_void = clean_sig.trim_start().starts_with("void ")
                && !clean_sig.trim_start().starts_with("void *");
            format!(
                "/**\n * @brief [移植接口] {}\n * @note  原位置: {}:{}\n * @caller {}\n */\n{}\n{{\n    /* TODO: 在目标平台实现底层硬件/OS适配 */\n{}\n}}",
                h.node.brief,
                h.node.file,
                h.node.line_start,
                if h.called_by.is_empty() { "顶层/异步触发".to_string() } else { h.called_by.join(", ") },
                clean_sig,
                if is_void { "    return;" } else { "    return 0;" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");

    let adapter_code = format!(
        "/**\n * @file {}\n * @brief FlowSight 自动生成的 [{}] 跨平台移植适配层骨架\n * @stack WCS ~{} Bytes | Static RAM {} Bytes\n */\n\n#include <stdint.h>\n#include <stdbool.h>\n#include <stddef.h>\n{}\n\n{}\n",
        adapter_file_name,
        chain.entry_name,
        chain.stack_metrics.max_stack_bytes,
        chain.porting_boundary.total_static_ram_bytes,
        header_includes,
        if stubs.is_empty() {
            "/* 无外部 HAL/OS 依赖接口 */".to_string()
        } else {
            stubs
        }
    );

    let files_md: String = chain
        .porting_boundary
        .core_files_to_copy
        .iter()
        .map(|f| format!("- `[{}]` `{}` ({} 个函数)", f.role, f.file, f.function_count))
        .collect::<Vec<_>>()
        .join("\n");

    let hal_md: String = chain
        .porting_boundary
        .hal_interfaces_to_replace
        .iter()
        .map(|h| format!("- `{}` (被 `{}` 调用)", h.node.signature, h.called_by.join(", ")))
        .collect::<Vec<_>>()
        .join("\n");

    let porting_checklist_md = format!(
        "# {} 跨平台移植边界清单\n\n- **领域模式**: `{:?}`\n- **最坏峰值栈深 (WCS)**: `{} Bytes` (深度 {} 层, 风险 `{}`)\n- **静态 RAM (.bss/.data)**: `{} Bytes`\n- **运行环境**: `{}`\n\n## 1. 必拷源码与头文件闭包\n{}\n\n## 2. 需适配底层接口\n{}\n",
        chain.entry_name,
        chain.domain_profile,
        chain.stack_metrics.max_stack_bytes,
        chain.stack_metrics.max_depth,
        chain.stack_metrics.overflow_risk,
        chain.porting_boundary.total_static_ram_bytes,
        chain.stack_metrics.runtime_req,
        files_md,
        if hal_md.is_empty() { "- 无" } else { &hal_md }
    );

    let ai_prompt_text = format!(
        "你是一名资深系统与嵌入式架构师。请基于 FlowSight 提取的调用与移植分析结果，给出【设计思路梳理】与【跨平台移植方案】：\n\n{}\n\n### 关键源码切片\n{}",
        porting_checklist_md,
        chain
            .nodes
            .iter()
            .filter(|n| !n.is_external && !n.snippet.is_empty())
            .take(6)
            .map(|n| format!("#### {} ({}:{})\n```c\n{}\n```", n.name, n.file, n.line_start, n.snippet))
            .collect::<Vec<_>>()
            .join("\n\n")
    );

    let mut copied_files = Vec::new();
    let mut exported_dir_str = None;
    if let Some(dest_dir) = export_dir {
        fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
        let dest_canon = fs::canonicalize(dest_dir).unwrap_or_else(|_| dest_dir.to_path_buf());
        for cf in &chain.porting_boundary.core_files_to_copy {
            let src_disk = if Path::new(&cf.abs_path).is_file() {
                PathBuf::from(&cf.abs_path)
            } else {
                model.root_dir.join(&cf.file)
            };
            if src_disk.is_file() {
                let safe_rel = safe_export_rel_path(&cf.file, &src_disk);
                let dst = dest_dir.join(&safe_rel);
                if let Some(p) = dst.parent() {
                    let _ = fs::create_dir_all(p);
                }
                let src_canon = fs::canonicalize(&src_disk).unwrap_or_else(|_| src_disk.clone());
                let dst_parent_canon = dst
                    .parent()
                    .and_then(|p| fs::canonicalize(p).ok())
                    .unwrap_or_else(|| dest_canon.clone());
                let dst_canon = dst
                    .file_name()
                    .map(|f| dst_parent_canon.join(f))
                    .unwrap_or_else(|| dst.clone());
                // Strictly forbid escaping dest_dir or self-copying (which truncates source to 0B on Unix)
                if !dst_canon.starts_with(&dest_canon) || dst_canon == src_canon {
                    continue;
                }
                if fs::copy(&src_disk, &dst).is_ok() {
                    copied_files.push(safe_rel);
                }
            }
        }
        let adp = dest_dir.join(&adapter_file_name);
        fs::write(&adp, &adapter_code).map_err(|e| e.to_string())?;
        copied_files.push(adapter_file_name.clone());

        let mdp = dest_dir.join("PORTING_CHECKLIST.md");
        fs::write(&mdp, &porting_checklist_md).map_err(|e| e.to_string())?;
        copied_files.push("PORTING_CHECKLIST.md".to_string());
        exported_dir_str = Some(normalize_slash(dest_dir));
    }

    let _ = is_ignored_dir_name("");

    Ok(PortingBundleResponse {
        ok: true,
        adapter_file_name,
        adapter_code,
        porting_checklist_md,
        ai_prompt_text,
        exported_dir: exported_dir_str,
        copied_files,
    })
}

fn safe_export_rel_path(raw_file: &str, src_disk: &Path) -> String {
    let norm = raw_file.replace('\\', "/");
    let path = Path::new(&norm);
    let has_parent_dir = path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)));
    let looks_drive_abs = norm.len() >= 2 && norm.as_bytes()[1] == b':';
    if !has_parent_dir && !looks_drive_abs && !norm.starts_with('/') && !norm.is_empty() {
        return norm;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(normalize_slash(src_disk).as_bytes());
    let hash8 = &hasher.finalize().to_hex()[..8];
    let fname = src_disk
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "external_file.c".to_string());
    format!("external/{}/{}", hash8, fname)
}
