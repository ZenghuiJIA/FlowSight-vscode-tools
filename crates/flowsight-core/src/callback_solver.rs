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
    pub line_start: usize,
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
    all_bases: &HashMap<String, Vec<String>>,
    resolve_callee: F,
) -> CallbackSolveResult
where
    F: Fn(&str, &str, Option<&str>, Option<&str>) -> Option<String>,
{
    let mut virtual_nodes: Vec<VirtualTriggerNode> = Vec::new();
    let mut seen_virt: HashSet<String> = HashSet::new();
    let mut edges: Vec<SolvedCallbackEdge> = Vec::new();
    let mut seen_edges: HashSet<(String, String, u8)> = HashSet::new();
    let mut rtos_task_stacks: HashMap<String, u32> = HashMap::new();
    let mut discovered_isr_ids: HashSet<String> = HashSet::new();

    let mut param_values: HashMap<(String, usize), Vec<CallbackBinding>> = HashMap::new();
    let mut slot_values: HashMap<SlotKey, Vec<CallbackBinding>> = HashMap::new();

    let mut add_virt_at =
        |id: &str, name: &str, sig: &str, file: &str, line_start: usize, brief: &str, is_isr: bool| {
            if seen_virt.insert(id.to_string()) {
                virtual_nodes.push(VirtualTriggerNode {
                    id: id.to_string(),
                    name: name.to_string(),
                    signature: sig.to_string(),
                    file: file.to_string(),
                    line_start: line_start.max(1),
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
                let (b_qual, b_name) = if let Some((q, n)) = b.target_fn.rsplit_once("::") {
                    (Some(q), n)
                } else {
                    (None, b.target_fn.as_str())
                };
                let Some(target_id) = resolve_callee(&summary.rel_file, b_name, b_qual, None) else {
                    continue;
                };
                // Resolve positional initializer `[idx]` against struct TypeDefSummary field list
                let resolved_field: String = if b.field.starts_with('[') && b.field.ends_with(']') {
                    b.field[1..b.field.len() - 1]
                        .parse::<usize>()
                        .ok()
                        .and_then(|idx| {
                            type_map
                                .get(&g.base_type)
                                .and_then(|td| td.fields.get(idx))
                                .map(|f| f.name.clone())
                        })
                        .unwrap_or_else(|| b.field.clone())
                } else {
                    b.field.clone()
                };
                let binding = CallbackBinding {
                    target_symbol_id: target_id.clone(),
                    target_name: b_name.to_string(),
                    origin_file: summary.rel_file.clone(),
                    origin_line: b.line,
                    hop_chain: vec![format!("{}.{}", g.name, resolved_field)],
                };
                // Seed GlobalVar(g.name) for function-pointer arrays / jump tables (`handlers[cmd]()`)
                if !g.array_dims.is_empty() || b.field.starts_with('[') {
                    push_slot(
                        &mut slot_values,
                        SlotKey::GlobalVar(g.name.clone()),
                        binding.clone(),
                    );
                }
                if !g.base_type.is_empty() {
                    push_slot(
                        &mut slot_values,
                        SlotKey::StructField(g.base_type.clone(), resolved_field.clone()),
                        binding.clone(),
                    );
                }
                push_slot(
                    &mut slot_values,
                    SlotKey::VarField(g.name.clone(), resolved_field.clone()),
                    binding.clone(),
                );
                push_slot(
                    &mut slot_values,
                    SlotKey::FieldOnly(resolved_field.clone()),
                    binding,
                );

                // Synthesize virtual framework/kernel bus trigger for standard driver ops tables
                if is_kernel_or_framework_ops(&g.base_type, &resolved_field) {
                    let virt_id = format!("virt:ops:{}.{}", g.base_type, resolved_field);
                    let virt_name = format!("{}.{}", g.base_type, resolved_field);
                    add_virt_at(
                        &virt_id,
                        &virt_name,
                        &format!("/* Framework/Kernel Callback */ (*{})()", virt_name),
                        &summary.rel_file,
                        b.line,
                        &format!("由结构体操作表 {} ({}.{}) 自动派发", g.base_type, g.name, resolved_field),
                        false,
                    );
                    push_edge(SolvedCallbackEdge {
                        source_id: virt_id,
                        target_id,
                        kind: EdgeKind::OpsTable,
                        relation_type: EdgeRelationType::InvokeCb,
                        label: format!("{}.{} = {}", g.name, resolved_field, b.target_fn),
                        registered_at: Some(format!("{}:{} ({}.{})", summary.rel_file, b.line, g.name, resolved_field)),
                        call_site_line: Some(b.line),
                        call_site_file: Some(summary.rel_file.clone()),
                        call_site_expr: Some(format!(".{} = {}", resolved_field, b.target_fn)),
                        conditions: Vec::new(),
                    });
                }
            }
        }
    }

    let mut work_slots: HashMap<String, Vec<(String, String, usize, String)>> = HashMap::new(); // work_var -> [(fn_id, fn_name, line, file)]
    let mut timer_slots: HashMap<String, Vec<(String, String, usize, String)>> = HashMap::new();

    // Seed top-level embedded/kernel registration macros (`DECLARE_WORK`, `DEFINE_TIMER`,
    // `K_THREAD_DEFINE`, `NRF_SDH_*_OBSERVER`, etc.)
    for summary in summaries.values() {
        for mc in &summary.top_level_macros {
            match mc.macro_name.as_str() {
                "DECLARE_WORK" | "DECLARE_DELAYED_WORK" => {
                    if let (Some(wvar), Some(fn_name)) = (mc.args.first(), mc.args.get(1)) {
                        if let Some(tid) = resolve_callee(&summary.rel_file, fn_name, None, None) {
                            work_slots.entry(wvar.clone()).or_default().push((
                                tid.clone(),
                                fn_name.clone(),
                                mc.line,
                                summary.rel_file.clone(),
                            ));
                            let vid = format!("virt:work:{}", wvar);
                            add_virt_at(
                                &vid,
                                &format!("Workqueue {}", wvar),
                                &format!("/* Static Work */ {}({}, {})", mc.macro_name, wvar, fn_name),
                                &summary.rel_file,
                                mc.line,
                                &format!("静态工作队列 {} 回调", wvar),
                                false,
                            );
                            push_edge(SolvedCallbackEdge {
                                source_id: vid,
                                target_id: tid,
                                kind: EdgeKind::AsyncCallback,
                                relation_type: EdgeRelationType::InvokeCb,
                                label: format!("{}({})", mc.macro_name, wvar),
                                registered_at: Some(format!("{}:{}", summary.rel_file, mc.line)),
                                call_site_line: Some(mc.line),
                                call_site_file: Some(summary.rel_file.clone()),
                                call_site_expr: Some(format!("{}({}, {})", mc.macro_name, wvar, fn_name)),
                                conditions: Vec::new(),
                            });
                        }
                    }
                }
                "DEFINE_TIMER" | "DECLARE_TASKLET" => {
                    if let (Some(tvar), Some(fn_name)) = (mc.args.first(), mc.args.get(1)) {
                        if let Some(tid) = resolve_callee(&summary.rel_file, fn_name, None, None) {
                            timer_slots.entry(tvar.clone()).or_default().push((
                                tid.clone(),
                                fn_name.clone(),
                                mc.line,
                                summary.rel_file.clone(),
                            ));
                            let vid = format!("virt:timer:{}", tvar);
                            add_virt_at(
                                &vid,
                                &format!("Timer/Tasklet {}", tvar),
                                &format!("/* Static Timer */ {}({}, {})", mc.macro_name, tvar, fn_name),
                                &summary.rel_file,
                                mc.line,
                                &format!("静态定时器/Tasklet {} 回调", tvar),
                                true,
                            );
                            push_edge(SolvedCallbackEdge {
                                source_id: vid,
                                target_id: tid,
                                kind: EdgeKind::AsyncCallback,
                                relation_type: EdgeRelationType::InvokeCb,
                                label: format!("{}({})", mc.macro_name, tvar),
                                registered_at: Some(format!("{}:{}", summary.rel_file, mc.line)),
                                call_site_line: Some(mc.line),
                                call_site_file: Some(summary.rel_file.clone()),
                                call_site_expr: Some(format!("{}({}, {})", mc.macro_name, tvar, fn_name)),
                                conditions: Vec::new(),
                            });
                        }
                    }
                }
                "K_THREAD_DEFINE" => {
                    // K_THREAD_DEFINE(name, stack_size, entry, p1, p2, p3, prio, opts, delay)
                    if let (Some(tname), Some(stack_expr), Some(entry_fn)) =
                        (mc.args.first(), mc.args.get(1), mc.args.get(2))
                    {
                        if let Some(tid) = resolve_callee(&summary.rel_file, entry_fn, None, None) {
                            if let Ok(sb) = stack_expr.trim().parse::<u32>() {
                                rtos_task_stacks.insert(tid.clone(), sb);
                            }
                            let vid = format!("virt:rtos_task:{}", tname);
                            add_virt_at(
                                &vid,
                                &format!("Zephyr Thread {}", tname),
                                &format!("/* K_THREAD_DEFINE */ {}", entry_fn),
                                &summary.rel_file,
                                mc.line,
                                &format!("Zephyr 静态线程 {} 入口", tname),
                                false,
                            );
                            push_edge(SolvedCallbackEdge {
                                source_id: vid,
                                target_id: tid,
                                kind: EdgeKind::AsyncCallback,
                                relation_type: EdgeRelationType::InvokeCb,
                                label: format!("K_THREAD_DEFINE({})", tname),
                                registered_at: Some(format!("{}:{}", summary.rel_file, mc.line)),
                                call_site_line: Some(mc.line),
                                call_site_file: Some(summary.rel_file.clone()),
                                call_site_expr: Some(format!("K_THREAD_DEFINE({}, {}, ...)", tname, entry_fn)),
                                conditions: Vec::new(),
                            });
                        }
                    }
                }
                "NRF_SDH_BLE_OBSERVER" | "NRF_SDH_SOC_OBSERVER" => {
                    // NRF_SDH_BLE_OBSERVER(name, prio, handler, context)
                    if let (Some(oname), Some(handler)) = (mc.args.first(), mc.args.get(2)) {
                        if let Some(tid) = resolve_callee(&summary.rel_file, handler, None, None) {
                            let vid = format!("virt:ble_obs:{}", oname);
                            add_virt_at(
                                &vid,
                                &format!("SoftDevice Observer {}", oname),
                                &format!("/* {} */ {}", mc.macro_name, handler),
                                &summary.rel_file,
                                mc.line,
                                &format!("SoftDevice 事件观察者 {}", oname),
                                true,
                            );
                            push_edge(SolvedCallbackEdge {
                                source_id: vid,
                                target_id: tid,
                                kind: EdgeKind::AsyncCallback,
                                relation_type: EdgeRelationType::InvokeCb,
                                label: format!("{}({})", mc.macro_name, oname),
                                registered_at: Some(format!("{}:{}", summary.rel_file, mc.line)),
                                call_site_line: Some(mc.line),
                                call_site_file: Some(summary.rel_file.clone()),
                                call_site_expr: Some(format!("{}({}, ...)", mc.macro_name, oname)),
                                conditions: Vec::new(),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------------------
    // 2. Seed Hop-0 call arguments, direct slot writes & RTOS/Linux async primitives
    // ------------------------------------------------------------------------

    for (caller_id, func) in func_map {
        // Seed direct call arguments that pass a function identifier
        for call in &func.direct_calls {
            // Check Linux & RTOS specialized async registration primitives
            handle_async_registration_primitive(
                caller_id,
                func,
                call,
                &resolve_callee,
                &mut add_virt_at,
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
                let Some(target_id) = resolve_callee(
                    &func.rel_file,
                    fn_ident,
                    None,
                    func.class_name.as_deref(),
                ) else {
                    continue;
                };
                if let Some(callee_id) = resolve_callee(
                    &func.rel_file,
                    &call.callee,
                    call.qualifier.as_deref(),
                    func.class_name.as_deref(),
                ) {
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

        // Seed direct `slot = known_fn` / `slot = &Foo::bar` / `slot = std::bind(&Worker::run, ...)` writes
        for sw in &func.slot_writes {
            if sw.rhs_param_index.is_some() {
                continue;
            }
            let (sw_qual, sw_name) = if let Some((q, n)) = sw.rhs_ident.rsplit_once("::") {
                (Some(q), n)
            } else {
                (None, sw.rhs_ident.as_str())
            };
            let Some(target_id) = resolve_callee(
                &func.rel_file,
                sw_name,
                sw_qual,
                func.class_name.as_deref(),
            ) else {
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
                    if let Some(callee_id) = resolve_callee(
                        &func.rel_file,
                        &pf.callee,
                        None,
                        func.class_name.as_deref(),
                    ) {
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
    let mut sorted_func_entries: Vec<(&String, &&FuncSummary)> = func_map.iter().collect();
    sorted_func_entries.sort_by(|a, b| a.0.cmp(b.0));

    for (caller_id, func) in sorted_func_entries {
        for ic in &func.indirect_calls {
            let mut bindings: Vec<CallbackBinding> = Vec::new();
            if let Some(p_idx) = ic.callee_param_index {
                if let Some(bs) = param_values.get(&(caller_id.clone(), p_idx)) {
                    bindings.extend(bs.iter().cloned());
                }
            }
            if bindings.is_empty() {
                // Multi-hop member chain resolution: e.g. `dev->ops->read()` resolves
                // `dev` -> `my_dev`, `.ops` -> `file_operations`, then hits `StructField("file_operations", "read")`.
                if let Some(ref fld) = ic.field {
                    if let Some(chain_ty) = infer_expr_var_type(&ic.receiver, func, type_map, all_bases) {
                        let clean_ty = chain_ty.split('<').next().unwrap_or(&chain_ty).trim();
                        if let Some(bs) = slot_values.get(&SlotKey::StructField(clean_ty.to_string(), fld.clone())) {
                            if !bs.is_empty() {
                                bindings.extend(bs.iter().cloned());
                            }
                        }
                    }
                }
            }
            if bindings.is_empty() {
                for slot in &ic.slot_keys {
                    if let Some(bs) = slot_values.get(slot) {
                        if !bs.is_empty() {
                            if let SlotKey::FieldOnly(ref fname) = slot {
                                let is_generic = matches!(
                                    fname.as_str(),
                                    "init" | "deinit" | "open" | "close" | "read" | "write" | "run" | "start" | "stop" | "reset"
                                );
                                if bs.len() > 6 || (is_generic && bs.len() > 3) {
                                    continue;
                                }
                            }
                            bindings.extend(bs.iter().cloned());
                            break;
                        }
                    }
                }
            }

            for b in bindings {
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
                // Synchronous indirect invocations (`ops->write()`, `fp()`, `param_cb()`, `handlers[cmd]()`)
                // execute synchronously on the caller's stack frame, so tag as `EdgeKind::OpsTable`
                // rather than `AsyncCallback` (reserved for true async tasks/IRQs/timers/signals).
                push_edge(SolvedCallbackEdge {
                    source_id: caller_id.clone(),
                    target_id: b.target_symbol_id,
                    kind: EdgeKind::OpsTable,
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

    // Build derived map from TypeDefSummary::base_classes & synthesize pure virtual / Qt signal anchor nodes
    let mut derived_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut iface_or_signal_nodes: HashMap<(String, String), Vec<String>> = HashMap::new();
    for (cls_name, td) in type_map {
        if matches!(td.kind, TypeKind::Class | TypeKind::Struct) {
            let short_cls = cls_name.rsplit("::").next().unwrap_or(cls_name).to_string();
            for base in &td.base_classes {
                let short_base = base.rsplit("::").next().unwrap_or(base).to_string();
                derived_map
                    .entry(short_base)
                    .or_default()
                    .push(short_cls.clone());
            }
            for m in &td.methods {
                let is_defined = defined_methods.contains(&(
                    short_cls.clone(),
                    m.name.clone(),
                    m.param_type_sig.clone(),
                    m.is_const,
                ));
                if m.is_signal && !is_defined {
                    let sig_id = format!(
                        "virt:signal:{}({}){}",
                        m.qualified_name,
                        m.param_type_sig.join(","),
                        if m.is_const { " const" } else { "" }
                    );
                    add_virt_at(
                        &sig_id,
                        &m.qualified_name,
                        &m.signature,
                        &m.rel_file,
                        m.line_start,
                        &format!("Qt 信号 {}::{}()", short_cls, m.name),
                        false,
                    );
                    iface_or_signal_nodes
                        .entry((short_cls.clone(), m.name.clone()))
                        .or_default()
                        .push(sig_id);
                } else if (m.is_virtual || m.is_pure_virtual) && !is_defined {
                    let virt_id = format!(
                        "virt:iface:{}({}){}",
                        m.qualified_name,
                        m.param_type_sig.join(","),
                        if m.is_const { " const" } else { "" }
                    );
                    add_virt_at(
                        &virt_id,
                        &m.qualified_name,
                        &m.signature,
                        &m.rel_file,
                        m.line_start,
                        &format!(
                            "C++ {}虚接口 {}::{}()",
                            if m.is_pure_virtual { "纯" } else { "" },
                            short_cls,
                            m.name
                        ),
                        false,
                    );
                    iface_or_signal_nodes
                        .entry((short_cls.clone(), m.name.clone()))
                        .or_default()
                        .push(virt_id.clone());
                    virtual_bases.push((
                        virt_id,
                        short_cls.clone(),
                        m.name.clone(),
                        m.param_type_sig.clone(),
                        m.is_const,
                        m.rel_file.clone(),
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

    // ------------------------------------------------------------------------
    // 6. Qt Signal/Slot Solver (Qt5 fn-ptr, Qt4 SIGNAL/SLOT, Lambda slots & emit flow)
    // ------------------------------------------------------------------------
    solve_qt_signal_slots(
        func_map,
        type_map,
        all_bases,
        &iface_or_signal_nodes,
        &resolve_callee,
        &mut add_virt_at,
        &mut push_edge,
    );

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
    F: Fn(&str, &str, Option<&str>, Option<&str>) -> Option<String>,
    V: FnMut(&str, &str, &str, &str, usize, &str, bool),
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
                    if let Some(tid) = resolve_callee(&func.rel_file, handler_name, None, None) {
                        discovered_isr_ids.insert(tid.clone());
                        let virt_id = format!("virt:irq:{}", handler_name);
                        add_virt(
                            &virt_id,
                            &format!("[Kernel IRQ] {}", handler_name),
                            &format!("irqreturn_t {}(int irq, void *dev_id)", handler_name),
                            &func.rel_file,
                            call.line,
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
                if let Some(tid) = resolve_callee(&func.rel_file, fn_name, None, None) {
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
                if let Some(tid) = resolve_callee(&func.rel_file, fn_name, None, None) {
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

    // C++ std::bind / std::thread(&Cls::method, ...) (Qt connect is handled in solve_qt_signal_slots)
    if matches!(cname, "bind" | "thread") {
        for arg in &call.args {
            let raw = arg.raw_text.trim();
            if let Some(stripped) = raw.strip_prefix('&') {
                if let Some((q_part, m_name)) = stripped.rsplit_once("::") {
                    let cls = q_part.trim();
                    let m = m_name.trim();
                    if !cls.is_empty() && !m.is_empty() {
                        if let Some(tid) = resolve_callee(&func.rel_file, m, Some(cls), func.class_name.as_deref()) {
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
                if let Some(tid) = resolve_callee(&func.rel_file, fn_name, None, func.class_name.as_deref()) {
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
        return;
    }

    // Linux tasklet / kthread / pthread / RTOS thread & timer tasks
    let task_spec: Option<(usize, Option<usize>, usize, &str)> = match cname {
        // (fn_arg_idx, stack_arg_idx, stack_multiplier_bytes, label)
        "xTaskCreate" | "xTaskCreateStatic" => Some((0, Some(2), 4, "FreeRTOS Task")),
        "xTaskCreatePinnedToCore" => Some((0, Some(2), 1, "ESP-IDF Task")),
        "xTimerCreate" => Some((4, None, 1, "FreeRTOS Timer")),
        "rt_thread_create" => Some((1, Some(3), 1, "RT-Thread")),
        "rt_thread_init" => Some((2, Some(4), 1, "RT-Thread Static")),
        "rt_timer_create" | "rt_timer_init" => Some((1, None, 1, "RT-Thread Timer")),
        "usb_osal_thread_create" => Some((1, Some(2), 1, "OSAL Thread")),
        "tx_thread_create" => Some((2, Some(5), 1, "ThreadX Task")),
        "osThreadNew" => Some((0, None, 1, "CMSIS-RTOS2 Task")),
        "osTimerNew" => Some((0, None, 1, "CMSIS-RTOS2 Timer")),
        "k_thread_create" => Some((3, Some(2), 1, "Zephyr Thread")),
        "k_work_init" | "k_work_init_delayable" => Some((1, None, 1, "Zephyr Work")),
        "kthread_run" | "kthread_create" => Some((0, None, 1, "Linux kthread")),
        "tasklet_init" => Some((1, None, 1, "Linux Tasklet")),
        "pthread_create" => Some((2, None, 1, "POSIX Thread")),
        "CreateThread" => Some((2, Some(1), 1, "Win32 Thread")),
        "signal" => Some((1, None, 1, "POSIX Signal")),
        "qsort" => Some((3, None, 1, "qsort Comparator")),
        "async" | "thread" | "jthread" => Some((0, None, 1, "C++ Async/Thread")),
        _ => None,
    };

    if let Some((fn_idx, stk_idx, mul, kind_lbl)) = task_spec {
        // Support C++ lambda passed to `std::async` / `std::thread`
        if let Some(arg) = call.args.get(fn_idx) {
            if arg.is_lambda && !arg.lambda_calls.is_empty() {
                for lc in &arg.lambda_calls {
                    if let Some(tid) = resolve_callee(
                        &func.rel_file,
                        &lc.callee,
                        lc.qualifier.as_deref(),
                        func.class_name.as_deref(),
                    ) {
                        push_edge(SolvedCallbackEdge {
                            source_id: caller_id.to_string(),
                            target_id: tid,
                            kind: EdgeKind::AsyncCallback,
                            relation_type: EdgeRelationType::InvokeCb,
                            label: format!("异步 Lambda [{}]", kind_lbl),
                            registered_at: Some(format!("{}:{} ({})", func.rel_file, call.line, cname)),
                            call_site_line: Some(lc.line),
                            call_site_file: Some(func.rel_file.clone()),
                            call_site_expr: Some(call.expr.clone()),
                            conditions: call.conditions.clone(),
                        });
                    }
                }
            }
        }
        if let Some(fn_name) = call.args.get(fn_idx).and_then(|a| a.ident.as_deref()) {
            if let Some(tid) = resolve_callee(&func.rel_file, fn_name, None, None) {
                if let Some(si) = stk_idx {
                    if let Some(stk_raw) = call.args.get(si).map(|a| a.raw_text.trim()) {
                        let empty_consts = HashMap::new();
                        if let Some(val) = crate::preprocessor::eval_const_expr(stk_raw, &empty_consts)
                            .and_then(|v| u32::try_from(v).ok())
                        {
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
            | "xTimerCreate"
            | "rt_thread_create"
            | "rt_thread_init"
            | "rt_timer_create"
            | "rt_timer_init"
            | "usb_osal_thread_create"
            | "tx_thread_create"
            | "osThreadNew"
            | "osTimerNew"
            | "k_thread_create"
            | "k_work_init"
            | "k_work_init_delayable"
            | "kthread_run"
            | "kthread_create"
            | "tasklet_init"
            | "pthread_create"
            | "CreateThread"
            | "signal"
            | "qsort"
            | "connect"
            | "singleShot"
            | "invokeMethod"
            | "async"
            | "thread"
            | "jthread"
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

fn lookup_member_field_type(
    owner_type: &str,
    field_name: &str,
    type_map: &HashMap<String, TypeDefSummary>,
    all_bases: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let base_clean = owner_type.split('<').next().unwrap_or(owner_type).trim();
    let short_cls = base_clean.rsplit("::").next().unwrap_or(base_clean);
    let mut visited = HashSet::new();
    let mut cur = short_cls.to_string();
    for _ in 0..4 {
        if !visited.insert(cur.clone()) {
            break;
        }
        if let Some(td) = type_map.get(&cur).or_else(|| type_map.get(base_clean)) {
            if let crate::types::TypeKind::TypedefAlias(ref target) = td.kind {
                cur = target.rsplit("::").next().unwrap_or(target).to_string();
                continue;
            }
            if let Some(f) = td.fields.iter().find(|f| f.name == field_name) {
                return Some(f.base_type.clone());
            }
            break;
        }
        break;
    }
    if let Some(bases) = all_bases.get(short_cls) {
        for b in bases {
            if let Some(td) = type_map.get(b) {
                if let Some(f) = td.fields.iter().find(|f| f.name == field_name) {
                    return Some(f.base_type.clone());
                }
            }
        }
    }
    None
}

fn infer_expr_var_type(
    raw_expr: &str,
    func: &FuncSummary,
    type_map: &HashMap<String, TypeDefSummary>,
    all_bases: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let mut trimmed = raw_expr
        .trim()
        .trim_start_matches('&')
        .trim_start_matches('*')
        .trim();
    while trimmed.starts_with('(') && trimmed.ends_with(')') && trimmed.len() >= 2 {
        trimmed = trimmed[1..trimmed.len() - 1].trim();
    }
    // Strip trailing smart-pointer `.get()` / `.data()`
    for suf in [".get()", "->get()", ".data()", "->data()"] {
        if let Some(stripped) = trimmed.strip_suffix(suf) {
            trimmed = stripped.trim();
        }
    }
    if trimmed == "this" {
        return func.class_name.clone();
    }

    // Split chained member expressions like `this->ui->btn` or `dev->ops`
    let normalized = trimmed.replace("->", ".");
    let segments: Vec<&str> = normalized
        .split('.')
        .map(|s| s.split('[').next().unwrap_or(s).trim())
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return None;
    }

    let (first, rest) = (segments[0], &segments[1..]);
    let mut cur_type: Option<String> = if first == "this" {
        func.class_name.clone()
    } else if let Some(p) = func.params.iter().find(|p| p.name == first) {
        p.type_name.clone()
    } else if let Some(ld) = func.local_decls.iter().find(|d| d.name == first) {
        if ld.base_type.is_empty() {
            None
        } else {
            Some(ld.base_type.clone())
        }
    } else if let Some(ref cls) = func.class_name {
        lookup_member_field_type(cls, first, type_map, all_bases)
    } else {
        None
    };

    for seg in rest {
        let Some(owner) = cur_type else {
            return None;
        };
        cur_type = lookup_member_field_type(&owner, seg, type_map, all_bases);
    }
    cur_type
}

fn parse_qt4_macro_method(raw: &str, macro_name: &str) -> Option<String> {
    let t = raw.trim();
    let rest = t.strip_prefix(macro_name)?.trim();
    let inner = rest.strip_prefix('(')?.strip_suffix(')')?.trim();
    let before_paren = inner.split('(').next().unwrap_or(inner).trim();
    let name = before_paren.rsplit("::").next().unwrap_or(before_paren).trim();
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Some(name.to_string())
    } else {
        None
    }
}

fn parse_qt5_member_ptr(raw: &str) -> Option<(String, String)> {
    let t = raw.trim();
    // Support `&Cls::method`, `QOverload<int>::of(&Cls::method)`, `qOverload<int>(&Cls::method)`,
    // `static_cast<void(Cls::*)(int)>(&Cls::method)`
    let amp_idx = t.rfind('&')?;
    let after = t[amp_idx + 1..].trim();
    let end = after
        .find(|c: char| c == ')' || c == ',' || c.is_whitespace())
        .unwrap_or(after.len());
    let candidate = after[..end].trim();
    let (cls_part, method_part) = candidate.rsplit_once("::")?;
    let cls = cls_part.trim();
    let m = method_part.trim();
    if !cls.is_empty() && !m.is_empty() && m.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Some((cls.to_string(), m.to_string()))
    } else {
        None
    }
}

fn find_iface_or_signal_node(
    cls: &str,
    method: &str,
    all_bases: &HashMap<String, Vec<String>>,
    iface_or_signal_nodes: &HashMap<(String, String), Vec<String>>,
) -> Option<String> {
    let short_cls = cls.rsplit("::").next().unwrap_or(cls);
    if let Some(vids) = iface_or_signal_nodes.get(&(short_cls.to_string(), method.to_string())) {
        if let Some(first) = vids.first() {
            return Some(first.clone());
        }
    }
    if let Some(bases) = all_bases.get(short_cls) {
        for b in bases {
            if let Some(vids) = iface_or_signal_nodes.get(&(b.clone(), method.to_string())) {
                if let Some(first) = vids.first() {
                    return Some(first.clone());
                }
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn solve_qt_signal_slots<F, V, E>(
    func_map: &HashMap<String, &FuncSummary>,
    type_map: &HashMap<String, TypeDefSummary>,
    all_bases: &HashMap<String, Vec<String>>,
    iface_or_signal_nodes: &HashMap<(String, String), Vec<String>>,
    resolve_callee: &F,
    add_virt: &mut V,
    push_edge: &mut E,
) where
    F: Fn(&str, &str, Option<&str>, Option<&str>) -> Option<String>,
    V: FnMut(&str, &str, &str, &str, usize, &str, bool),
    E: FnMut(SolvedCallbackEdge),
{
    let mut sorted_funcs: Vec<(&String, &&FuncSummary)> = func_map.iter().collect();
    sorted_funcs.sort_by(|a, b| a.0.cmp(b.0));

    for (caller_id, func) in sorted_funcs {
        for call in &func.direct_calls {
            // Handle `QTimer::singleShot(ms, receiver, &R::slot / lambda)` and `QMetaObject::invokeMethod(obj, "slot" / lambda)`
            if matches!(call.callee.as_str(), "singleShot" | "invokeMethod") && call.args.len() >= 2 {
                for arg in &call.args {
                    if arg.is_lambda {
                        for lc in &arg.lambda_calls {
                            let eff_q = lc.qualifier.clone().or_else(|| {
                                lc.receiver_var.as_deref().and_then(|rv| {
                                    infer_expr_var_type(rv, func, type_map, all_bases)
                                })
                            });
                            if let Some(tid) = resolve_callee(
                                &func.rel_file,
                                &lc.callee,
                                eff_q.as_deref(),
                                func.class_name.as_deref(),
                            ) {
                                push_edge(SolvedCallbackEdge {
                                    source_id: caller_id.clone(),
                                    target_id: tid,
                                    kind: EdgeKind::AsyncCallback,
                                    relation_type: EdgeRelationType::InvokeCb,
                                    label: format!("Qt {} -> lambda ({})", call.callee, lc.callee),
                                    registered_at: Some(format!("{}:{} ({})", func.rel_file, call.line, func.name)),
                                    call_site_line: Some(lc.line),
                                    call_site_file: Some(func.rel_file.clone()),
                                    call_site_expr: Some(call.expr.clone()),
                                    conditions: call.conditions.clone(),
                                });
                            }
                        }
                    } else if let Some((cls, m)) = parse_qt5_member_ptr(&arg.raw_text) {
                        if let Some(tid) = resolve_callee(
                            &func.rel_file,
                            &m,
                            Some(cls.as_str()),
                            func.class_name.as_deref(),
                        ) {
                            push_edge(SolvedCallbackEdge {
                                source_id: caller_id.clone(),
                                target_id: tid,
                                kind: EdgeKind::AsyncCallback,
                                relation_type: EdgeRelationType::InvokeCb,
                                label: format!("Qt {} -> {}::{}", call.callee, cls, m),
                                registered_at: Some(format!("{}:{} ({})", func.rel_file, call.line, func.name)),
                                call_site_line: Some(call.line),
                                call_site_file: Some(func.rel_file.clone()),
                                call_site_expr: Some(call.expr.clone()),
                                conditions: call.conditions.clone(),
                            });
                        }
                    } else if call.callee == "invokeMethod" && arg.index == 1 && arg.raw_text.starts_with('"') && arg.raw_text.ends_with('"') {
                        let slot_name = arg.raw_text.trim_matches('"').trim();
                        let obj_ty = infer_expr_var_type(&call.args[0].raw_text, func, type_map, all_bases);
                        if !slot_name.is_empty() {
                            if let Some(tid) = resolve_callee(
                                &func.rel_file,
                                slot_name,
                                obj_ty.as_deref(),
                                func.class_name.as_deref(),
                            ) {
                                push_edge(SolvedCallbackEdge {
                                    source_id: caller_id.clone(),
                                    target_id: tid,
                                    kind: EdgeKind::AsyncCallback,
                                    relation_type: EdgeRelationType::InvokeCb,
                                    label: format!("QMetaObject::invokeMethod({})", slot_name),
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
                continue;
            }

            if call.callee != "connect" || call.args.len() < 3 {
                continue;
            }
            let sender_arg = &call.args[0];
            let signal_arg = &call.args[1];
            let (recv_arg_opt, slot_arg) = if call.args.len() >= 4 {
                (Some(&call.args[2]), &call.args[3])
            } else {
                (None, &call.args[2])
            };

            // Guard against 3-arg POSIX socket `connect(fd, (struct sockaddr *)&addr, sizeof(addr))`
            let sig_looks_qt = parse_qt5_member_ptr(&signal_arg.raw_text).is_some()
                || parse_qt4_macro_method(&signal_arg.raw_text, "SIGNAL").is_some();
            if call.args.len() == 3 && !sig_looks_qt && !slot_arg.is_lambda {
                continue;
            }

            let inferred_sender_ty = infer_expr_var_type(
                &sender_arg.raw_text,
                func,
                type_map,
                all_bases,
            )
            .or_else(|| call.arg_types.first().and_then(|t| t.clone()));

            let inferred_recv_ty = recv_arg_opt
                .and_then(|ra| {
                    infer_expr_var_type(&ra.raw_text, func, type_map, all_bases)
                        .or_else(|| call.arg_types.get(2).and_then(|t| t.clone()))
                })
                .or_else(|| func.class_name.clone());

            // 1. Parse signal endpoint (Qt5 `&S::sig` or Qt4 `SIGNAL(sig(...))`)
            let (sig_cls_opt, sig_name_opt) = if let Some((cls, m)) = parse_qt5_member_ptr(&signal_arg.raw_text) {
                (Some(cls), Some(m))
            } else if let Some(m) = parse_qt4_macro_method(&signal_arg.raw_text, "SIGNAL") {
                (inferred_sender_ty.clone(), Some(m))
            } else {
                (inferred_sender_ty.clone(), None)
            };

            let sig_label = match (&sig_cls_opt, &sig_name_opt) {
                (Some(c), Some(m)) => format!("{}::{}", c, m),
                (None, Some(m)) => m.clone(),
                _ => signal_arg.raw_text.clone(),
            };

            // Resolve signal node: prefer user-defined signal/iface node or function; fallback to virtual Qt signal trigger
            let signal_node_id: Option<String> = if let Some(ref sig_name) = sig_name_opt {
                if let Some(ref sig_cls) = sig_cls_opt {
                    find_iface_or_signal_node(sig_cls, sig_name, all_bases, iface_or_signal_nodes)
                        .or_else(|| {
                            resolve_callee(
                                &func.rel_file,
                                sig_name,
                                Some(sig_cls.as_str()),
                                func.class_name.as_deref(),
                            )
                        })
                        .or_else(|| {
                            let vid = format!("virt:qt_sig:{}::{}", sig_cls, sig_name);
                            add_virt(
                                &vid,
                                &format!("{}::{}", sig_cls, sig_name),
                                &format!("/* Qt Signal */ void {}::{}()", sig_cls, sig_name),
                                &func.rel_file,
                                call.line,
                                &format!("Qt 信号 {}::{}()", sig_cls, sig_name),
                                false,
                            );
                            Some(vid)
                        })
                } else {
                    let vid = format!("virt:qt_sig:{}", sig_name);
                    add_virt(
                        &vid,
                        sig_name,
                        &format!("/* Qt Signal */ void {}()", sig_name),
                        &func.rel_file,
                        call.line,
                        &format!("Qt 信号 {}()", sig_name),
                        false,
                    );
                    Some(vid)
                }
            } else {
                None
            };

            // 2. Parse slot target(s): Qt5 `&R::slot`, Qt4 `SLOT(slot(...))`, Lambda slot, or free function
            let mut slot_targets: Vec<(String, String, bool)> = Vec::new(); // (sid, display_name, is_lambda)

            if slot_arg.is_lambda {
                for lc in &slot_arg.lambda_calls {
                    let eff_q = lc.qualifier.clone().or_else(|| {
                        lc.receiver_var.as_deref().and_then(|rv| {
                            infer_expr_var_type(rv, func, type_map, all_bases)
                        })
                    });
                    let resolved = resolve_callee(
                        &func.rel_file,
                        &lc.callee,
                        eff_q.as_deref(),
                        func.class_name.as_deref(),
                    )
                    .or_else(|| {
                        let cls_hint = eff_q.as_deref().or(func.class_name.as_deref())?;
                        find_iface_or_signal_node(cls_hint, &lc.callee, all_bases, iface_or_signal_nodes)
                    });
                    if let Some(tid) = resolved {
                        slot_targets.push((tid, lc.callee.clone(), true));
                    }
                }
            } else if let Some((cls, m)) = parse_qt5_member_ptr(&slot_arg.raw_text) {
                let resolved = resolve_callee(
                    &func.rel_file,
                    &m,
                    Some(cls.as_str()),
                    func.class_name.as_deref(),
                )
                .or_else(|| find_iface_or_signal_node(&cls, &m, all_bases, iface_or_signal_nodes));
                if let Some(tid) = resolved {
                    slot_targets.push((tid, format!("{}::{}", cls, m), false));
                }
            } else if let Some(m) = parse_qt4_macro_method(&slot_arg.raw_text, "SLOT")
                .or_else(|| parse_qt4_macro_method(&slot_arg.raw_text, "SIGNAL"))
            {
                let resolved = resolve_callee(
                    &func.rel_file,
                    &m,
                    inferred_recv_ty.as_deref(),
                    func.class_name.as_deref(),
                )
                .or_else(|| {
                    inferred_recv_ty.as_deref().and_then(|rcls| {
                        find_iface_or_signal_node(rcls, &m, all_bases, iface_or_signal_nodes)
                    })
                });
                if let Some(tid) = resolved {
                    slot_targets.push((tid, m, false));
                }
            } else if let Some(ref fn_name) = slot_arg.ident {
                if let Some(tid) = resolve_callee(
                    &func.rel_file,
                    fn_name,
                    None,
                    func.class_name.as_deref(),
                ) {
                    slot_targets.push((tid, fn_name.clone(), false));
                }
            }

            // 3. Emit Bind (connect caller -> slot) and InvokeCb (signal node -> slot) edges
            for (slot_sid, slot_name, is_lambda) in slot_targets {
                let kind_tag = if is_lambda { "Qt connect (lambda)" } else { "Qt connect" };
                push_edge(SolvedCallbackEdge {
                    source_id: caller_id.clone(),
                    target_id: slot_sid.clone(),
                    kind: EdgeKind::AsyncCallback,
                    relation_type: EdgeRelationType::Bind,
                    label: format!("{}: {} -> {}", kind_tag, sig_label, slot_name),
                    registered_at: Some(format!("{}:{} ({})", func.rel_file, call.line, func.name)),
                    call_site_line: Some(call.line),
                    call_site_file: Some(func.rel_file.clone()),
                    call_site_expr: Some(call.expr.clone()),
                    conditions: call.conditions.clone(),
                });
                if let Some(ref sig_sid) = signal_node_id {
                    push_edge(SolvedCallbackEdge {
                        source_id: sig_sid.clone(),
                        target_id: slot_sid,
                        kind: EdgeKind::AsyncCallback,
                        relation_type: EdgeRelationType::InvokeCb,
                        label: if is_lambda {
                            format!("Qt signal -> lambda ({})", slot_name)
                        } else {
                            format!("Qt signal -> slot ({})", slot_name)
                        },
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
