use crate::types::{
    EdgeKind, EdgeRelationType, FileSymbolSummary, FuncSummary, SlotKey, TypeDefSummary, TypeKind,
};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct VirtualTriggerNode {
    pub id: String,
    pub name: String,
    pub signature: String,
    pub file: String,
    pub brief: String,
    pub is_isr: bool,
    pub is_callback: bool,
}

#[derive(Debug, Clone)]
pub struct CallbackBinding {
    pub target_symbol_id: String,
    pub target_name: String,
    pub origin_file: String,
    pub origin_line: usize,
    pub hop_chain: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SolvedCallbackEdge {
    pub source_id: String,
    pub target_id: String,
    pub kind: EdgeKind,
    pub relation_type: EdgeRelationType,
    pub label: String,
    pub registered_at: Option<String>,
    pub call_site_line: Option<usize>,
    pub call_site_file: Option<String>,
    pub call_site_expr: Option<String>,
    pub conditions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CallbackSolveResult {
    pub virtual_nodes: Vec<VirtualTriggerNode>,
    pub edges: Vec<SolvedCallbackEdge>,
    pub rtos_task_stacks: HashMap<String, u32>,
    pub discovered_isr_ids: HashSet<String>,
}

/// Callback & asynchronous flow solver covering:
/// 1. 4-level slot fixed-point propagation (param forwarding, slot write, slot copy, nested callbacks)
/// 2. C99 struct designated initializer ops-tables & Linux kernel driver virtual triggers
/// 3. Linux kernel async primitives (request_irq, INIT_WORK/schedule_work, timer_setup/mod_timer, kthread_run)
/// 4. Embedded RTOS tasks (FreeRTOS, RT-Thread, CMSIS-RTOS, ThreadX, Zephyr) + __weak override
/// 5. C++ virtual -> override polymorphic dispatch
pub fn solve_all_callbacks<F>(
    summaries: &HashMap<String, FileSymbolSummary>,
    func_map: &HashMap<String, &FuncSummary>,
    type_map: &HashMap<String, TypeDefSummary>,
    resolve_callee: F,
) -> CallbackSolveResult
where
    F: Fn(&str, &str, Option<&str>) -> Option<String>,
{
    let mut virtual_nodes: Vec<VirtualTriggerNode> = Vec::new();
    let mut seen_virt: HashSet<String> = HashSet::new();
    let mut edges: Vec<SolvedCallbackEdge> = Vec::new();
    let mut seen_edges: HashSet<(String, String, u8)> = HashSet::new();
    let mut rtos_task_stacks: HashMap<String, u32> = HashMap::new();
    let mut discovered_isr_ids: HashSet<String> = HashSet::new();

    let mut param_values: HashMap<(String, usize), Vec<CallbackBinding>> = HashMap::new();
    let mut slot_values: HashMap<SlotKey, Vec<CallbackBinding>> = HashMap::new();

    let mut add_virt = |id: &str, name: &str, sig: &str, file: &str, brief: &str, is_isr: bool| {
        if seen_virt.insert(id.to_string()) {
            virtual_nodes.push(VirtualTriggerNode {
                id: id.to_string(),
                name: name.to_string(),
                signature: sig.to_string(),
                file: file.to_string(),
                brief: brief.to_string(),
                is_isr,
                is_callback: !is_isr,
            });
        }
    };

    let mut push_edge = |e: SolvedCallbackEdge| {
        let rt_tag = match e.relation_type {
            EdgeRelationType::Bind => 1,
            EdgeRelationType::InvokeCb => 2,
            EdgeRelationType::WeakHook => 3,
            EdgeRelationType::VirtualCall => 4,
            EdgeRelationType::Call => 0,
        };
        if e.source_id != e.target_id && seen_edges.insert((e.source_id.clone(), e.target_id.clone(), rt_tag)) {
            edges.push(e);
        }
    };

    // ------------------------------------------------------------------------
    // 1. Seed global struct initializers (C99 `.field = fn` ops-tables & Linux drivers)
    // ------------------------------------------------------------------------
    for summary in summaries.values() {
        for g in &summary.globals {
            for b in &g.struct_init_bindings {
                let Some(target_id) = resolve_callee(&summary.rel_file, &b.target_fn, None) else {
                    continue;
                };
                let binding = CallbackBinding {
                    target_symbol_id: target_id.clone(),
                    target_name: b.target_fn.clone(),
                    origin_file: summary.rel_file.clone(),
                    origin_line: b.line,
                    hop_chain: vec![format!("{}.{}", g.name, b.field)],
                };
                if !g.base_type.is_empty() {
                    push_slot(
                        &mut slot_values,
                        SlotKey::StructField(g.base_type.clone(), b.field.clone()),
                        binding.clone(),
                    );
                }
                push_slot(
                    &mut slot_values,
                    SlotKey::VarField(g.name.clone(), b.field.clone()),
                    binding.clone(),
                );
                push_slot(
                    &mut slot_values,
                    SlotKey::FieldOnly(b.field.clone()),
                    binding,
                );

                // Synthesize virtual framework/kernel bus trigger for standard driver ops tables
                if is_kernel_or_framework_ops(&g.base_type, &b.field) {
                    let virt_id = format!("virt:ops:{}.{}", g.base_type, b.field);
                    let virt_name = format!("{}.{}", g.base_type, b.field);
                    add_virt(
                        &virt_id,
                        &virt_name,
                        &format!("/* Framework/Kernel Callback */ (*{})()", virt_name),
                        &summary.rel_file,
                        &format!("由结构体操作表 {} ({}.{}) 自动派发", g.base_type, g.name, b.field),
                        false,
                    );
                    push_edge(SolvedCallbackEdge {
                        source_id: virt_id,
                        target_id,
                        kind: EdgeKind::OpsTable,
                        relation_type: EdgeRelationType::InvokeCb,
                        label: format!("{}.{} = {}", g.name, b.field, b.target_fn),
                        registered_at: Some(format!("{}:{} ({}.{})", summary.rel_file, b.line, g.name, b.field)),
                        call_site_line: Some(b.line),
                        call_site_file: Some(summary.rel_file.clone()),
                        call_site_expr: Some(format!(".{} = {}", b.field, b.target_fn)),
                        conditions: Vec::new(),
                    });
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // 2. Seed Hop-0 call arguments, direct slot writes & RTOS/Linux async primitives
    // ------------------------------------------------------------------------
    let mut work_slots: HashMap<String, Vec<(String, String, usize, String)>> = HashMap::new(); // work_var -> [(fn_id, fn_name, line, file)]
    let mut timer_slots: HashMap<String, Vec<(String, String, usize, String)>> = HashMap::new();

    for (caller_id, func) in func_map {
        // Seed direct call arguments that pass a function identifier
        for call in &func.direct_calls {
            // Check Linux & RTOS specialized async registration primitives
            handle_async_registration_primitive(
                caller_id,
                func,
                call,
                &resolve_callee,
                &mut add_virt,
                &mut push_edge,
                &mut rtos_task_stacks,
                &mut discovered_isr_ids,
                &mut work_slots,
                &mut timer_slots,
            );

            for arg in &call.args {
                let candidate_fn = arg.ident.as_deref().or(arg.address_of_ident.as_deref());
                let Some(fn_ident) = candidate_fn else {
                    continue;
                };
                if fn_ident == call.callee {
                    continue;
                }
                let Some(target_id) = resolve_callee(&func.rel_file, fn_ident, None) else {
                    continue;
                };
                if let Some(callee_id) = resolve_callee(&func.rel_file, &call.callee, call.qualifier.as_deref()) {
                    let binding = CallbackBinding {
                        target_symbol_id: target_id.clone(),
                        target_name: fn_ident.to_string(),
                        origin_file: func.rel_file.clone(),
                        origin_line: call.line,
                        hop_chain: vec![func.name.clone(), call.callee.clone()],
                    };
                    push_param(&mut param_values, (callee_id, arg.index), binding);

                    // Emit BIND edge so caller's downstream clearly shows it registers target_id
                    if !is_known_async_primitive(&call.callee) {
                        push_edge(SolvedCallbackEdge {
                            source_id: caller_id.clone(),
                            target_id,
                            kind: EdgeKind::AsyncCallback,
                            relation_type: EdgeRelationType::Bind,
                            label: format!("注册回调 ({})", call.callee),
                            registered_at: Some(format!("{}:{}", func.rel_file, call.line)),
                            call_site_line: Some(call.line),
                            call_site_file: Some(func.rel_file.clone()),
                            call_site_expr: Some(call.expr.clone()),
                            conditions: call.conditions.clone(),
                        });
                    }
                }
            }
        }

        // Seed direct `slot = known_fn` writes
        for sw in &func.slot_writes {
            if sw.rhs_param_index.is_some() {
                continue;
            }
            let Some(target_id) = resolve_callee(&func.rel_file, &sw.rhs_ident, None) else {
                continue;
            };
            for slot in &sw.lhs_slots {
                let binding = CallbackBinding {
                    target_symbol_id: target_id.clone(),
                    target_name: sw.rhs_ident.clone(),
                    origin_file: func.rel_file.clone(),
                    origin_line: sw.line,
                    hop_chain: vec![func.name.clone(), slot.display_label()],
                };
                push_slot(&mut slot_values, slot.clone(), binding);
            }
            if sw.lhs_field.is_some() {
                push_edge(SolvedCallbackEdge {
                    source_id: caller_id.clone(),
                    target_id,
                    kind: EdgeKind::OpsTable,
                    relation_type: EdgeRelationType::Bind,
                    label: format!(".{} = {}", sw.lhs_field.as_deref().unwrap_or("cb"), sw.rhs_ident),
                    registered_at: Some(format!("{}:{}", func.rel_file, sw.line)),
                    call_site_line: Some(sw.line),
                    call_site_file: Some(func.rel_file.clone()),
                    call_site_expr: Some(sw.expr.clone()),
                    conditions: sw.conditions.clone(),
                });
            }
        }
    }

    // Connect schedule_work / queue_work / mod_timer trigger sites to registered work/timer callbacks
    for (caller_id, func) in func_map {
        for call in &func.direct_calls {
            let cname = call.callee.as_str();
            if matches!(
                cname,
                "schedule_work" | "schedule_delayed_work" | "queue_work" | "queue_delayed_work"
            ) {
                for arg in &call.args {
                    let var = arg.address_of_ident.as_deref().or(arg.ident.as_deref());
                    if let Some(vname) = var {
                        let clean_v = clean_work_var_name(vname);
                        if let Some(targets) = work_slots.get(&clean_v) {
                            for (tid, tname, reg_line, reg_file) in targets {
                                push_edge(SolvedCallbackEdge {
                                    source_id: caller_id.clone(),
                                    target_id: tid.clone(),
                                    kind: EdgeKind::AsyncCallback,
                                    relation_type: EdgeRelationType::InvokeCb,
                                    label: format!("Workqueue 调度 ({} -> {})", cname, tname),
                                    registered_at: Some(format!("{}:{} (INIT_WORK {})", reg_file, reg_line, clean_v)),
                                    call_site_line: Some(call.line),
                                    call_site_file: Some(func.rel_file.clone()),
                                    call_site_expr: Some(call.expr.clone()),
                                    conditions: call.conditions.clone(),
                                });
                            }
                        }
                    }
                }
            } else if matches!(cname, "mod_timer" | "add_timer") {
                if let Some(arg0) = call.args.first() {
                    let var = arg0.address_of_ident.as_deref().or(arg0.ident.as_deref());
                    if let Some(vname) = var {
                        let clean_v = clean_work_var_name(vname);
                        if let Some(targets) = timer_slots.get(&clean_v) {
                            for (tid, tname, reg_line, reg_file) in targets {
                                push_edge(SolvedCallbackEdge {
                                    source_id: caller_id.clone(),
                                    target_id: tid.clone(),
                                    kind: EdgeKind::AsyncCallback,
                                    relation_type: EdgeRelationType::InvokeCb,
                                    label: format!("Kernel Timer ({} -> {})", cname, tname),
                                    registered_at: Some(format!("{}:{} (timer_setup {})", reg_file, reg_line, clean_v)),
                                    call_site_line: Some(call.line),
                                    call_site_file: Some(func.rel_file.clone()),
                                    call_site_expr: Some(call.expr.clone()),
                                    conditions: call.conditions.clone(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // 3. Fixed-point Multi-Hop Propagation (up to 10 hops)
    // ------------------------------------------------------------------------
    for _iter in 0..10 {
        let mut changed = false;

        let mut new_params: Vec<((String, usize), CallbackBinding)> = Vec::new();
        for (fn_id, func) in func_map {
            for pf in &func.param_forwards {
                if let Some(incoming) = param_values.get(&(fn_id.clone(), pf.param_index)) {
                    if let Some(callee_id) = resolve_callee(&func.rel_file, &pf.callee, None) {
                        for b in incoming {
                            if b.hop_chain.len() >= 8 || b.hop_chain.contains(&pf.callee) {
                                continue;
                            }
                            let mut next_chain = b.hop_chain.clone();
                            next_chain.push(pf.callee.clone());
                            new_params.push((
                                (callee_id.clone(), pf.callee_arg_index),
                                CallbackBinding {
                                    target_symbol_id: b.target_symbol_id.clone(),
                                    target_name: b.target_name.clone(),
                                    origin_file: b.origin_file.clone(),
                                    origin_line: b.origin_line,
                                    hop_chain: next_chain,
                                },
                            ));
                        }
                    }
                }
            }
        }
        for (k, b) in new_params {
            if push_param(&mut param_values, k, b) {
                changed = true;
            }
        }

        let mut new_slots: Vec<(SlotKey, CallbackBinding)> = Vec::new();
        for (fn_id, func) in func_map {
            for sw in &func.slot_writes {
                if let Some(p_idx) = sw.rhs_param_index {
                    if let Some(incoming) = param_values.get(&(fn_id.clone(), p_idx)) {
                        for b in incoming {
                            if b.hop_chain.len() >= 8 {
                                continue;
                            }
                            for slot in &sw.lhs_slots {
                                let mut next_chain = b.hop_chain.clone();
                                let sl = slot.display_label();
                                if next_chain.last().map(String::as_str) != Some(sl.as_str()) {
                                    next_chain.push(sl);
                                }
                                new_slots.push((
                                    slot.clone(),
                                    CallbackBinding {
                                        target_symbol_id: b.target_symbol_id.clone(),
                                        target_name: b.target_name.clone(),
                                        origin_file: b.origin_file.clone(),
                                        origin_line: b.origin_line,
                                        hop_chain: next_chain,
                                    },
                                ));
                            }
                        }
                    }
                }
            }
        }

        for (_fn_id, func) in func_map {
            for sc in &func.slot_copies {
                let mut matched: Option<Vec<CallbackBinding>> = None;
                for src_slot in &sc.src_slots {
                    if let Some(bs) = slot_values.get(src_slot) {
                        if !bs.is_empty() {
                            matched = Some(bs.clone());
                            break;
                        }
                    }
                }
                if let Some(bs) = matched {
                    for b in bs {
                        if b.hop_chain.len() >= 8 {
                            continue;
                        }
                        for dst_slot in &sc.dst_slots {
                            let mut next_chain = b.hop_chain.clone();
                            if !next_chain.contains(&func.name) {
                                next_chain.push(func.name.clone());
                            }
                            let dl = dst_slot.display_label();
                            if next_chain.last().map(String::as_str) != Some(dl.as_str()) {
                                next_chain.push(dl);
                            }
                            new_slots.push((
                                dst_slot.clone(),
                                CallbackBinding {
                                    target_symbol_id: b.target_symbol_id.clone(),
                                    target_name: b.target_name.clone(),
                                    origin_file: b.origin_file.clone(),
                                    origin_line: b.origin_line,
                                    hop_chain: next_chain,
                                },
                            ));
                        }
                    }
                }
            }
        }

        for (slot, b) in new_slots {
            if push_slot(&mut slot_values, slot, b) {
                changed = true;
            }
        }

        if !changed {
            break;
        }
    }

    // ------------------------------------------------------------------------
    // 4. Trigger Stitching: Resolve indirect / function-pointer call sites
    // ------------------------------------------------------------------------
    for (caller_id, func) in func_map {
        for ic in &func.indirect_calls {
            let mut bindings: Vec<CallbackBinding> = Vec::new();
            if let Some(p_idx) = ic.callee_param_index {
                if let Some(bs) = param_values.get(&(caller_id.clone(), p_idx)) {
                    bindings.extend(bs.iter().cloned());
                }
            }
            if bindings.is_empty() {
                for slot in &ic.slot_keys {
                    if let Some(bs) = slot_values.get(slot) {
                        if !bs.is_empty() {
                            if matches!(slot, SlotKey::FieldOnly(_)) && bs.len() > 6 {
                                continue;
                            }
                            bindings.extend(bs.iter().cloned());
                            break;
                        }
                    }
                }
            }

            for b in bindings {
                let is_ops = ic.field.is_some();
                let label = match &ic.field {
                    Some(fld) => format!("{}->{}()", ic.receiver, fld),
                    None => format!("{}()", ic.receiver),
                };
                let reg_trace = format!(
                    "{}:{} (经 {})",
                    b.origin_file,
                    b.origin_line,
                    b.hop_chain.join(" -> ")
                );
                push_edge(SolvedCallbackEdge {
                    source_id: caller_id.clone(),
                    target_id: b.target_symbol_id,
                    kind: if is_ops {
                        EdgeKind::OpsTable
                    } else {
                        EdgeKind::AsyncCallback
                    },
                    relation_type: EdgeRelationType::InvokeCb,
                    label,
                    registered_at: Some(reg_trace),
                    call_site_line: Some(ic.line),
                    call_site_file: Some(func.rel_file.clone()),
                    call_site_expr: Some(ic.expr.clone()),
                    conditions: ic.conditions.clone(),
                });
            }
        }
    }

    // ------------------------------------------------------------------------
    // 5. C++ Virtual -> Override Polymorphic Dispatch (Transitive CHA + Pure Virtual)
    // ------------------------------------------------------------------------
    let mut virtual_bases: Vec<(String, String, String, Vec<String>, bool, String, usize)> = Vec::new();
    let mut by_class_method: HashMap<(String, String), Vec<(&String, &FuncSummary)>> = HashMap::new();
    let mut defined_methods: HashSet<(String, String, Vec<String>, bool)> = HashSet::new();
    for (sid, func) in func_map {
        if let Some(ref cls) = func.class_name {
            let short_cls = cls.rsplit("::").next().unwrap_or(cls).to_string();
            by_class_method
                .entry((short_cls.clone(), func.name.clone()))
                .or_default()
                .push((sid, func));
            if short_cls != *cls {
                by_class_method
                    .entry((cls.clone(), func.name.clone()))
                    .or_default()
                    .push((sid, func));
            }
            defined_methods.insert((
                short_cls,
                func.name.clone(),
                func.param_type_sig.clone(),
                func.is_const_method,
            ));
            if func.is_virtual {
                virtual_bases.push((
                    sid.clone(),
                    cls.clone(),
                    func.name.clone(),
                    func.param_type_sig.clone(),
                    func.is_const_method,
                    func.rel_file.clone(),
                    func.line_start,
                ));
            }
        }
    }

    // Build derived map from TypeDefSummary::base_classes & synthesize pure virtual anchor nodes
    let mut derived_map: HashMap<String, Vec<String>> = HashMap::new();
    for (cls_name, td) in type_map {
        if matches!(td.kind, TypeKind::Class | TypeKind::Struct) {
            for base in &td.base_classes {
                let short_base = base.rsplit("::").next().unwrap_or(base).to_string();
                derived_map
                    .entry(short_base)
                    .or_default()
                    .push(cls_name.clone());
            }
            for m in &td.methods {
                if (m.is_virtual || m.is_pure_virtual)
                    && !defined_methods.contains(&(
                        cls_name.clone(),
                        m.name.clone(),
                        m.param_type_sig.clone(),
                        m.is_const,
                    ))
                {
                    let virt_id = format!(
                        "virt:iface:{}({}){}",
                        m.qualified_name,
                        m.param_type_sig.join(","),
                        if m.is_const { " const" } else { "" }
                    );
                    add_virt(
                        &virt_id,
                        &m.qualified_name,
                        &m.signature,
                        "",
                        &format!(
                            "C++ {}虚接口 {}::{}()",
                            if m.is_pure_virtual { "纯" } else { "" },
                            cls_name,
                            m.name
                        ),
                        false,
                    );
                    virtual_bases.push((
                        virt_id,
                        cls_name.clone(),
                        m.name.clone(),
                        m.param_type_sig.clone(),
                        m.is_const,
                        String::new(),
                        m.line_start,
                    ));
                }
            }
        }
    }

    // Compute transitive derived classes (CHA)
    let mut all_derived: HashMap<String, Vec<String>> = HashMap::new();
    for base in derived_map.keys() {
        let mut seen = HashSet::from([base.clone()]);
        let mut q = std::collections::VecDeque::from([base.clone()]);
        let mut list = Vec::new();
        while let Some(curr) = q.pop_front() {
            if let Some(children) = derived_map.get(&curr) {
                for ch in children {
                    if seen.insert(ch.clone()) {
                        list.push(ch.clone());
                        q.push_back(ch.clone());
                    }
                }
            }
        }
        all_derived.insert(base.clone(), list);
    }

    for (base_sid, base_cls, fn_name, base_sig, base_const, base_file, base_line) in virtual_bases {
        let short_base = base_cls.rsplit("::").next().unwrap_or(&base_cls);
        if let Some(derived_classes) = all_derived.get(short_base).or_else(|| all_derived.get(&base_cls)) {
            for d_cls in derived_classes {
                if let Some(impls) = by_class_method.get(&(d_cls.clone(), fn_name.clone())) {
                    let exact_matches: Vec<_> = impls
                        .iter()
                        .copied()
                        .filter(|(_, f)| f.param_type_sig == base_sig && f.is_const_method == base_const)
                        .collect();
                    let chosen = if !exact_matches.is_empty() {
                        exact_matches
                    } else {
                        impls
                            .iter()
                            .copied()
                            .filter(|(_, f)| f.params.len() == base_sig.len())
                            .collect()
                    };
                    for (impl_sid, impl_fn) in chosen {
                        push_edge(SolvedCallbackEdge {
                            source_id: base_sid.clone(),
                            target_id: (*impl_sid).clone(),
                            kind: EdgeKind::VirtualDispatch,
                            relation_type: EdgeRelationType::VirtualCall,
                            label: format!("virtual -> {}::{}", d_cls, impl_fn.name),
                            registered_at: Some(format!("{}:{}", impl_fn.rel_file, impl_fn.line_start)),
                            call_site_line: Some(base_line),
                            call_site_file: Some(base_file.clone()),
                            call_site_expr: Some(format!("{}::{}", base_cls, fn_name)),
                            conditions: Vec::new(),
                        });
                    }
                }
            }
        }
    }

    CallbackSolveResult {
        virtual_nodes,
        edges,
        rtos_task_stacks,
        discovered_isr_ids,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_async_registration_primitive<F, V, E>(
    caller_id: &str,
    func: &FuncSummary,
    call: &crate::types::AstDirectCall,
    resolve_callee: &F,
    add_virt: &mut V,
    push_edge: &mut E,
    rtos_task_stacks: &mut HashMap<String, u32>,
    discovered_isr_ids: &mut HashSet<String>,
    work_slots: &mut HashMap<String, Vec<(String, String, usize, String)>>,
    timer_slots: &mut HashMap<String, Vec<(String, String, usize, String)>>,
) where
    F: Fn(&str, &str, Option<&str>) -> Option<String>,
    V: FnMut(&str, &str, &str, &str, &str, bool),
    E: FnMut(SolvedCallbackEdge),
{
    let cname = call.callee.as_str();

    // Linux Kernel IRQ registration
    if matches!(
        cname,
        "request_irq" | "devm_request_irq" | "request_threaded_irq" | "devm_request_threaded_irq"
    ) {
        let is_devm = cname.starts_with("devm_");
        let is_threaded = cname.contains("threaded");
        let handler_idx = if is_devm { 2 } else { 1 };
        let thread_idx = handler_idx + 1;

        for (role, idx) in [("HardIRQ", handler_idx), ("ThreadedIRQ", thread_idx)] {
            if idx == thread_idx && !is_threaded {
                continue;
            }
            if let Some(arg) = call.args.get(idx) {
                if let Some(ref handler_name) = arg.ident {
                    if let Some(tid) = resolve_callee(&func.rel_file, handler_name, None) {
                        discovered_isr_ids.insert(tid.clone());
                        let virt_id = format!("virt:irq:{}", handler_name);
                        add_virt(
                            &virt_id,
                            &format!("[Kernel IRQ] {}", handler_name),
                            &format!("irqreturn_t {}(int irq, void *dev_id)", handler_name),
                            &func.rel_file,
                            &format!("由 {}() 通过 {} 注册的硬件中断服务函数", func.name, cname),
                            true,
                        );
                        push_edge(SolvedCallbackEdge {
                            source_id: caller_id.to_string(),
                            target_id: tid.clone(),
                            kind: EdgeKind::AsyncCallback,
                            relation_type: EdgeRelationType::Bind,
                            label: format!("注册{} ({})", role, cname),
                            registered_at: Some(format!("{}:{}", func.rel_file, call.line)),
                            call_site_line: Some(call.line),
                            call_site_file: Some(func.rel_file.clone()),
                            call_site_expr: Some(call.expr.clone()),
                            conditions: call.conditions.clone(),
                        });
                        push_edge(SolvedCallbackEdge {
                            source_id: virt_id,
                            target_id: tid,
                            kind: EdgeKind::AsyncCallback,
                            relation_type: EdgeRelationType::InvokeCb,
                            label: format!("{} 中断触发", role),
                            registered_at: Some(format!("{}:{} ({})", func.rel_file, call.line, func.name)),
                            call_site_line: Some(call.line),
                            call_site_file: Some(func.rel_file.clone()),
                            call_site_expr: Some(call.expr.clone()),
                            conditions: Vec::new(),
                        });
                    }
                }
            }
        }
        return;
    }

    // Linux Workqueue registration: INIT_WORK(&w, fn) / INIT_DELAYED_WORK(&dw, fn)
    if matches!(cname, "INIT_WORK" | "INIT_DELAYED_WORK" | "INIT_WORK_ONSTACK") {
        if let (Some(var_arg), Some(fn_arg)) = (call.args.first(), call.args.get(1)) {
            if let (Some(vraw), Some(fn_name)) = (
                var_arg.address_of_ident.as_deref().or(var_arg.ident.as_deref()),
                fn_arg.ident.as_deref(),
            ) {
                if let Some(tid) = resolve_callee(&func.rel_file, fn_name, None) {
                    let clean_v = clean_work_var_name(vraw);
                    work_slots.entry(clean_v).or_default().push((
                        tid.clone(),
                        fn_name.to_string(),
                        call.line,
                        func.rel_file.clone(),
                    ));
                    push_edge(SolvedCallbackEdge {
                        source_id: caller_id.to_string(),
                        target_id: tid,
                        kind: EdgeKind::AsyncCallback,
                        relation_type: EdgeRelationType::Bind,
                        label: format!("绑定工作队列 ({})", cname),
                        registered_at: Some(format!("{}:{}", func.rel_file, call.line)),
                        call_site_line: Some(call.line),
                        call_site_file: Some(func.rel_file.clone()),
                        call_site_expr: Some(call.expr.clone()),
                        conditions: call.conditions.clone(),
                    });
                }
            }
        }
        return;
    }

    // Linux Kernel Timer: timer_setup(&t, fn, flags)
    if matches!(cname, "timer_setup" | "setup_timer") {
        if let (Some(var_arg), Some(fn_arg)) = (call.args.first(), call.args.get(1)) {
            if let (Some(vraw), Some(fn_name)) = (
                var_arg.address_of_ident.as_deref().or(var_arg.ident.as_deref()),
                fn_arg.ident.as_deref(),
            ) {
                if let Some(tid) = resolve_callee(&func.rel_file, fn_name, None) {
                    let clean_v = clean_work_var_name(vraw);
                    timer_slots.entry(clean_v).or_default().push((
                        tid.clone(),
                        fn_name.to_string(),
                        call.line,
                        func.rel_file.clone(),
                    ));
                    push_edge(SolvedCallbackEdge {
                        source_id: caller_id.to_string(),
                        target_id: tid,
                        kind: EdgeKind::AsyncCallback,
                        relation_type: EdgeRelationType::Bind,
                        label: format!("绑定定时器 ({})", cname),
                        registered_at: Some(format!("{}:{}", func.rel_file, call.line)),
                        call_site_line: Some(call.line),
                        call_site_file: Some(func.rel_file.clone()),
                        call_site_expr: Some(call.expr.clone()),
                        conditions: call.conditions.clone(),
                    });
                }
            }
        }
        return;
    }

    // C++ std::bind / std::thread(&Cls::method, ...) & Qt connect(sender, &S::sig, recv, &R::slot)
    if matches!(cname, "bind" | "thread" | "connect") {
        for arg in &call.args {
            let raw = arg.raw_text.trim();
            if let Some(stripped) = raw.strip_prefix('&') {
                if let Some((q_part, m_name)) = stripped.rsplit_once("::") {
                    let cls = q_part.trim();
                    let m = m_name.trim();
                    if !cls.is_empty() && !m.is_empty() {
                        if let Some(tid) = resolve_callee(&func.rel_file, m, Some(cls)) {
                            push_edge(SolvedCallbackEdge {
                                source_id: caller_id.to_string(),
                                target_id: tid,
                                kind: EdgeKind::AsyncCallback,
                                relation_type: EdgeRelationType::InvokeCb,
                                label: format!("C++ {} ({}::{})", cname, cls, m),
                                registered_at: Some(format!("{}:{} ({})", func.rel_file, call.line, func.name)),
                                call_site_line: Some(call.line),
                                call_site_file: Some(func.rel_file.clone()),
                                call_site_expr: Some(call.expr.clone()),
                                conditions: call.conditions.clone(),
                            });
                        }
                    }
                }
            } else if let Some(ref fn_name) = arg.ident {
                if matches!(cname, "bind" | "thread") {
                    if let Some(tid) = resolve_callee(&func.rel_file, fn_name, None) {
                        push_edge(SolvedCallbackEdge {
                            source_id: caller_id.to_string(),
                            target_id: tid,
                            kind: EdgeKind::AsyncCallback,
                            relation_type: EdgeRelationType::InvokeCb,
                            label: format!("C++ {} ({})", cname, fn_name),
                            registered_at: Some(format!("{}:{} ({})", func.rel_file, call.line, func.name)),
                            call_site_line: Some(call.line),
                            call_site_file: Some(func.rel_file.clone()),
                            call_site_expr: Some(call.expr.clone()),
                            conditions: call.conditions.clone(),
                        });
                    }
                }
            }
        }
        return;
    }

    // Linux tasklet / kthread / pthread / RTOS thread tasks
    let task_spec: Option<(usize, Option<usize>, usize, &str)> = match cname {
        // (fn_arg_idx, stack_arg_idx, stack_multiplier_bytes, label)
        "xTaskCreate" | "xTaskCreateStatic" => Some((0, Some(2), 4, "FreeRTOS Task")),
        "xTaskCreatePinnedToCore" => Some((0, Some(2), 1, "ESP-IDF Task")),
        "rt_thread_create" => Some((1, Some(3), 1, "RT-Thread")),
        "rt_thread_init" => Some((2, Some(4), 1, "RT-Thread Static")),
        "usb_osal_thread_create" => Some((1, Some(2), 1, "OSAL Thread")),
        "tx_thread_create" => Some((2, Some(5), 1, "ThreadX Task")),
        "osThreadNew" => Some((0, None, 1, "CMSIS-RTOS2 Task")),
        "k_thread_create" => Some((3, Some(2), 1, "Zephyr Thread")),
        "kthread_run" | "kthread_create" => Some((0, None, 1, "Linux kthread")),
        "tasklet_init" => Some((1, None, 1, "Linux Tasklet")),
        "pthread_create" => Some((2, None, 1, "POSIX Thread")),
        _ => None,
    };

    if let Some((fn_idx, stk_idx, mul, kind_lbl)) = task_spec {
        if let Some(fn_name) = call.args.get(fn_idx).and_then(|a| a.ident.as_deref()) {
            if let Some(tid) = resolve_callee(&func.rel_file, fn_name, None) {
                if let Some(si) = stk_idx {
                    if let Some(stk_raw) = call.args.get(si).map(|a| a.raw_text.trim()) {
                        if let Ok(val) = stk_raw.parse::<u32>() {
                            rtos_task_stacks.insert(tid.clone(), val.saturating_mul(mul as u32));
                        }
                    }
                }
                push_edge(SolvedCallbackEdge {
                    source_id: caller_id.to_string(),
                    target_id: tid,
                    kind: EdgeKind::AsyncCallback,
                    relation_type: EdgeRelationType::InvokeCb,
                    label: format!("启动线程/任务 [{}]", kind_lbl),
                    registered_at: Some(format!("{}:{} ({})", func.rel_file, call.line, cname)),
                    call_site_line: Some(call.line),
                    call_site_file: Some(func.rel_file.clone()),
                    call_site_expr: Some(call.expr.clone()),
                    conditions: call.conditions.clone(),
                });
            }
        }
    }
}

pub fn is_known_async_primitive(name: &str) -> bool {
    matches!(
        name,
        "request_irq"
            | "devm_request_irq"
            | "request_threaded_irq"
            | "devm_request_threaded_irq"
            | "INIT_WORK"
            | "INIT_DELAYED_WORK"
            | "INIT_WORK_ONSTACK"
            | "timer_setup"
            | "setup_timer"
            | "xTaskCreate"
            | "xTaskCreateStatic"
            | "xTaskCreatePinnedToCore"
            | "rt_thread_create"
            | "rt_thread_init"
            | "usb_osal_thread_create"
            | "tx_thread_create"
            | "osThreadNew"
            | "k_thread_create"
            | "kthread_run"
            | "kthread_create"
            | "tasklet_init"
            | "pthread_create"
    )
}

pub fn is_async_trigger_primitive(name: &str) -> bool {
    matches!(
        name,
        "schedule_work"
            | "schedule_delayed_work"
            | "queue_work"
            | "queue_delayed_work"
            | "mod_timer"
            | "add_timer"
    )
}

fn clean_work_var_name(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('&')
        .split(['.', '-'])
        .last()
        .unwrap_or(raw)
        .trim()
        .to_string()
}

fn is_kernel_or_framework_ops(base_type: &str, field: &str) -> bool {
    let low_t = base_type.to_ascii_lowercase();
    let low_f = field.to_ascii_lowercase();
    low_t.contains("driver")
        || low_t.contains("operations")
        || low_t.ends_with("_ops")
        || low_t.contains("ops")
        || matches!(
            low_f.as_str(),
            "probe" | "remove" | "open" | "release" | "read" | "write" | "unlocked_ioctl" | "ioctl" | "suspend" | "resume"
        )
}

fn push_param(
    map: &mut HashMap<(String, usize), Vec<CallbackBinding>>,
    key: (String, usize),
    binding: CallbackBinding,
) -> bool {
    let list = map.entry(key).or_default();
    if list.len() >= 12 || list.iter().any(|b| b.target_symbol_id == binding.target_symbol_id) {
        return false;
    }
    list.push(binding);
    true
}

fn push_slot(
    map: &mut HashMap<SlotKey, Vec<CallbackBinding>>,
    key: SlotKey,
    binding: CallbackBinding,
) -> bool {
    let list = map.entry(key).or_default();
    if list.len() >= 12 || list.iter().any(|b| b.target_symbol_id == binding.target_symbol_id) {
        return false;
    }
    list.push(binding);
    true
}
