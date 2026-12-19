use flowsight_core::project_db::{is_header_ext, is_source_ext, normalize_slash};
use flowsight_core::types::{ArchLayer, IndexProgressPayload};
use flowsight_core::WorkspaceEngine;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

const MAX_CONCURRENT_READ_WORKERS: usize = 16;
const MAX_CANCELLED_IDS: usize = 512;

struct ReadSlotGuard {
    slots: Arc<(Mutex<usize>, Condvar)>,
}

impl ReadSlotGuard {
    fn acquire(slots: Arc<(Mutex<usize>, Condvar)>) -> Self {
        {
            let (lock, cvar) = &*slots;
            let mut active = lock.lock().unwrap_or_else(|e| e.into_inner());
            while *active >= MAX_CONCURRENT_READ_WORKERS {
                active = cvar.wait(active).unwrap_or_else(|e| e.into_inner());
            }
            *active += 1;
        }
        Self { slots }
    }
}

impl Drop for ReadSlotGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.slots;
        let mut active = lock.lock().unwrap_or_else(|e| e.into_inner());
        *active = active.saturating_sub(1);
        cvar.notify_one();
    }
}

type MutationJob = Box<dyn FnOnce() + Send + 'static>;

pub struct DaemonState {
    pub engine: RwLock<Option<WorkspaceEngine>>,
    pub indexing: AtomicBool,
    pub init_generation: AtomicU64,
    pub active_init_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub cancelled_ids: Mutex<(HashSet<String>, VecDeque<String>)>,
    pub read_slots: Arc<(Mutex<usize>, Condvar)>,
    mutation_tx: Mutex<mpsc::Sender<MutationJob>>,
}

impl DaemonState {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<MutationJob>();
        let _ = thread::Builder::new()
            .name("flowsightd-mutation".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    // Never allow an unexpected panic in a single mutation job to kill the
                    // mutation channel thread for the remainder of the daemon session.
                    let _ = catch_unwind(AssertUnwindSafe(job));
                }
            });
        Self {
            engine: RwLock::new(None),
            indexing: AtomicBool::new(false),
            init_generation: AtomicU64::new(0),
            active_init_cancel: Mutex::new(None),
            cancelled_ids: Mutex::new((HashSet::new(), VecDeque::new())),
            read_slots: Arc::new((Mutex::new(0), Condvar::new())),
            mutation_tx: Mutex::new(tx),
        }
    }

    pub fn enqueue_mutation<F: FnOnce() + Send + 'static>(&self, job: F) {
        if let Ok(tx) = self.mutation_tx.lock() {
            let _ = tx.send(Box::new(job));
        }
    }

    pub fn enqueue_mutation_guarded<F>(&self, transport: RpcTransport, id: Value, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        self.enqueue_mutation(move || {
            if catch_unwind(AssertUnwindSafe(job)).is_err() && !id.is_null() {
                transport.send_error(id, -32603, "Internal daemon error (mutation panicked)");
            }
        });
    }

    /// Drain any in-flight mutation barrier within `timeout` and flush dirty cache entries to disk.
    pub fn flush_and_shutdown(&self, timeout: Duration) {
        self.cancel_active_init();
        let deadline = Instant::now() + timeout;

        // Wait briefly for any queued/in-flight mutation job to finish scheduling dirty summaries
        let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
        self.enqueue_mutation(move || {
            let _ = done_tx.send(());
        });
        let barrier_budget = timeout.min(Duration::from_millis(600));
        let _ = done_rx.recv_timeout(barrier_budget);

        // `flush_cache()` only requires `&WorkspaceEngine`, so a read lock suffices; also try
        // taking ownership via `try_write()` so `AsyncCacheWriter::drop` joins cleanly.
        let mut flushed = false;
        while Instant::now() < deadline {
            if let Ok(mut wguard) = self.engine.try_write() {
                if let Some(engine) = wguard.take() {
                    engine.flush_cache();
                    drop(engine);
                }
                flushed = true;
                break;
            }
            if let Ok(rguard) = self.engine.try_read() {
                if let Some(engine) = rguard.as_ref() {
                    engine.flush_cache();
                }
                flushed = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        if !flushed {
            if let Ok(rguard) = self.engine.read() {
                if let Some(engine) = rguard.as_ref() {
                    engine.flush_cache();
                }
            }
        }
    }

    pub fn begin_new_init_generation(&self) -> (u64, Arc<AtomicBool>) {
        let gen = self.init_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.active_init_cancel.lock() {
            if let Some(prev) = guard.replace(cancel.clone()) {
                prev.store(true, Ordering::SeqCst);
            }
        }
        (gen, cancel)
    }

    pub fn cancel_active_init(&self) {
        if let Ok(mut guard) = self.active_init_cancel.lock() {
            if let Some(prev) = guard.take() {
                prev.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn insert_cancelled(&self, key: String) {
        if key == "null" || key.is_empty() {
            return;
        }
        let mut guard = self.cancelled_ids.lock().unwrap_or_else(|e| e.into_inner());
        if guard.0.insert(key.clone()) {
            guard.1.push_back(key);
            while guard.1.len() > MAX_CANCELLED_IDS {
                if let Some(old) = guard.1.pop_front() {
                    guard.0.remove(&old);
                }
            }
        }
    }

    pub fn take_cancelled(&self, id: &Value) -> bool {
        if id.is_null() {
            return false;
        }
        let key = id.to_string();
        let mut guard = self.cancelled_ids.lock().unwrap_or_else(|e| e.into_inner());
        guard.0.remove(&key)
    }
}

#[derive(Clone)]
pub struct RpcTransport {
    writer: Arc<Mutex<io::BufWriter<io::Stdout>>>,
}

impl RpcTransport {
    pub fn new() -> Self {
        Self {
            writer: Arc::new(Mutex::new(io::BufWriter::new(io::stdout()))),
        }
    }

    pub fn send_message(&self, msg: &Value) {
        let body = msg.to_string();
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(header.as_bytes());
            let _ = w.write_all(body.as_bytes());
            let _ = w.flush();
        }
    }

    pub fn send_notification(&self, method: &str, params: Value) {
        self.send_message(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    pub fn send_response(&self, id: Value, result: Value) {
        self.send_message(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }));
    }

    pub fn send_error(&self, id: Value, code: i32, message: &str) {
        self.send_message(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message,
            }
        }));
    }
}

pub fn handle_request(
    state: Arc<DaemonState>,
    transport: RpcTransport,
    id: Value,
    method: &str,
    params: Value,
) {
    if method == "$/cancelRequest" {
        if let Some(cid) = params.get("id") {
            state.insert_cancelled(cid.to_string());
        }
        return;
    }

    if state.take_cancelled(&id) {
        transport.send_error(id, -32800, "Request cancelled");
        return;
    }

    match method {
        "workspace/initialize" => {
            let Some(ws_root) = params.get("workspaceRoot").and_then(|v| v.as_str()) else {
                transport.send_error(id, -32602, "Missing workspaceRoot");
                return;
            };
            let extra_roots: Vec<PathBuf> = params
                .get("extraRoots")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().filter(|s| !s.is_empty()).map(PathBuf::from))
                        .collect()
                })
                .unwrap_or_default();
            let storage_dir = params
                .get("storageDir")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let preferred_target = params
                .get("preferredTarget")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let arch_bits = params
                .get("archBitsOverride")
                .and_then(|v| v.as_u64())
                .map(|v| v as u8);
            let sync_mode = params
                .get("sync")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let (gen, cancel_token) = state.begin_new_init_generation();
            if sync_mode {
                let (model, cache_dir, summary) = WorkspaceEngine::prepare_model_with_extras(
                    Path::new(ws_root),
                    &extra_roots,
                    storage_dir.as_deref(),
                    preferred_target.as_deref(),
                    arch_bits,
                );
                let tr = transport.clone();
                let (engine, ready) =
                    WorkspaceEngine::build_from_model(model, cache_dir, |prog: IndexProgressPayload| {
                        tr.send_notification(
                            "flowsight/indexProgress",
                            serde_json::to_value(prog).unwrap_or(Value::Null),
                        );
                    });
                if state.init_generation.load(Ordering::SeqCst) == gen {
                    let mut guard = state.engine.write().unwrap_or_else(|e| e.into_inner());
                    *guard = Some(engine);
                    state.indexing.store(false, Ordering::SeqCst);
                }
                transport.send_notification(
                    "flowsight/indexReady",
                    serde_json::to_value(&ready).unwrap_or(Value::Null),
                );
                transport.send_response(
                    id,
                    json!({
                        "summary": summary,
                        "ready": ready,
                    }),
                );
            } else {
                // Move directory/model scanning off the stdin loop so $/cancelRequest and shutdown stay responsive
                state.indexing.store(true, Ordering::SeqCst);
                let ws_root_owned = ws_root.to_string();
                let st_bg = state.clone();
                let tr_bg = transport.clone();
                thread::spawn(move || {
                    let id_err = id.clone();
                    let tr_err = tr_bg.clone();
                    let st_err = st_bg.clone();
                    let res = catch_unwind(AssertUnwindSafe(move || {
                        let (model, cache_dir, summary) = WorkspaceEngine::prepare_model_with_extras(
                            Path::new(&ws_root_owned),
                            &extra_roots,
                            storage_dir.as_deref(),
                            preferred_target.as_deref(),
                            arch_bits,
                        );
                        tr_bg.send_response(
                            id,
                            json!({
                                "summary": summary,
                            }),
                        );
                        if cancel_token.load(Ordering::SeqCst)
                            || st_bg.init_generation.load(Ordering::SeqCst) != gen
                        {
                            return;
                        }
                        let tr_prog = tr_bg.clone();
                        let st_prog = st_bg.clone();
                        let built = WorkspaceEngine::build_from_model_cancellable(
                            model,
                            cache_dir,
                            &cancel_token,
                            |prog| {
                                if !cancel_token.load(Ordering::Relaxed)
                                    && st_prog.init_generation.load(Ordering::SeqCst) == gen
                                {
                                    tr_prog.send_notification(
                                        "flowsight/indexProgress",
                                        serde_json::to_value(prog).unwrap_or(Value::Null),
                                    );
                                }
                            },
                        );
                        // Only commit if not cancelled and no newer `workspace/initialize` / `switchTarget` superseded us
                        if let Some((engine, ready)) = built {
                            if !cancel_token.load(Ordering::SeqCst)
                                && st_bg.init_generation.load(Ordering::SeqCst) == gen
                            {
                                let mut guard = st_bg.engine.write().unwrap_or_else(|e| e.into_inner());
                                *guard = Some(engine);
                                st_bg.indexing.store(false, Ordering::SeqCst);
                                tr_bg.send_notification(
                                    "flowsight/indexReady",
                                    serde_json::to_value(ready).unwrap_or(Value::Null),
                                );
                            }
                        }
                    }));
                    if res.is_err() {
                        st_err.indexing.store(false, Ordering::SeqCst);
                        if !id_err.is_null() {
                            tr_err.send_error(id_err, -32603, "Internal daemon error during initialize");
                        }
                    }
                });
            }
        }
        "workspace/didChangeFile" => {
            let Some(file_path) = params
                .get("filePath")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
            else {
                transport.send_error(id, -32602, "Missing filePath");
                return;
            };
            let content = params
                .get("content")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let st = state.clone();
            let tr = transport.clone();
            let id_guard = id.clone();
            let tr_guard = transport.clone();
            state.enqueue_mutation_guarded(tr_guard, id_guard, move || {
                if st.take_cancelled(&id) {
                    tr.send_error(id, -32800, "Request cancelled");
                    return;
                }
                let mut guard = st.engine.write().unwrap_or_else(|e| e.into_inner());
                let Some(engine) = guard.as_mut() else {
                    tr.send_error(id, -32000, "Workspace not initialized");
                    return;
                };
                match engine.did_change_file(&file_path, content.as_deref()) {
                    Ok((updated, ms)) => {
                        tr.send_response(
                            id,
                            json!({
                                "updatedSymbols": updated,
                                "elapsedMs": ms,
                            }),
                        );
                    }
                    Err(e) => tr.send_error(id, -32001, &e),
                }
            });
        }
        "workspace/didCreateFile" => {
            let Some(file_path) = params
                .get("filePath")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
            else {
                transport.send_error(id, -32602, "Missing filePath");
                return;
            };
            let st = state.clone();
            let tr = transport.clone();
            let id_guard = id.clone();
            let tr_guard = transport.clone();
            state.enqueue_mutation_guarded(tr_guard, id_guard, move || {
                if st.take_cancelled(&id) {
                    tr.send_error(id, -32800, "Request cancelled");
                    return;
                }
                let mut guard = st.engine.write().unwrap_or_else(|e| e.into_inner());
                let Some(engine) = guard.as_mut() else {
                    tr.send_error(id, -32000, "Workspace not initialized");
                    return;
                };
                match engine.did_create_file(&file_path) {
                    Ok((updated, ms)) => {
                        tr.send_response(
                            id,
                            json!({
                                "updatedSymbols": updated,
                                "elapsedMs": ms,
                            }),
                        );
                    }
                    Err(e) => tr.send_error(id, -32001, &e),
                }
            });
        }
        "workspace/didDeleteFile" => {
            let Some(file_path) = params
                .get("filePath")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
            else {
                transport.send_error(id, -32602, "Missing filePath");
                return;
            };
            let st = state.clone();
            let tr = transport.clone();
            let id_guard = id.clone();
            let tr_guard = transport.clone();
            state.enqueue_mutation_guarded(tr_guard, id_guard, move || {
                if st.take_cancelled(&id) {
                    tr.send_error(id, -32800, "Request cancelled");
                    return;
                }
                let mut guard = st.engine.write().unwrap_or_else(|e| e.into_inner());
                let Some(engine) = guard.as_mut() else {
                    tr.send_error(id, -32000, "Workspace not initialized");
                    return;
                };
                match engine.did_delete_file(&file_path) {
                    Ok((updated, ms)) => {
                        tr.send_response(
                            id,
                            json!({
                                "updatedSymbols": updated,
                                "elapsedMs": ms,
                            }),
                        );
                    }
                    Err(e) => tr.send_error(id, -32001, &e),
                }
            });
        }
        "workspace/switchTarget" => {
            let Some(target_name) = params.get("targetName").and_then(|v| v.as_str()).map(|s| s.to_string()) else {
                transport.send_error(id, -32602, "Missing targetName");
                return;
            };
            let (gen, cancel_token) = state.begin_new_init_generation();
            state.indexing.store(true, Ordering::SeqCst);
            let st_bg = state.clone();
            let tr_bg = transport.clone();
            thread::spawn(move || {
                let id_err = id.clone();
                let tr_err = tr_bg.clone();
                let st_err = st_bg.clone();
                let res = catch_unwind(AssertUnwindSafe(move || {
                    // Clone model/cache_dir under brief read lock so readers are not blocked during rebuild
                    let prep: Result<(flowsight_core::types::WorkspaceProjectModel, PathBuf), String> = {
                        let guard = st_bg.engine.read().unwrap_or_else(|e| e.into_inner());
                        let Some(engine) = guard.as_ref() else {
                            tr_bg.send_error(id, -32000, "Workspace not initialized");
                            return;
                        };
                        engine.flush_cache();
                        let mut m = engine.model.clone();
                        match m.targets.iter().position(|t| t.name == target_name) {
                            Some(idx) => {
                                m.active_target_index = idx;
                                Ok((m, engine.cache_dir.clone()))
                            }
                            None => Err(format!("Target not found: {}", target_name)),
                        }
                    };
                    let (model, cache_dir) = match prep {
                        Ok(v) => v,
                        Err(e) => {
                            st_bg.indexing.store(false, Ordering::SeqCst);
                            tr_bg.send_error(id, -32001, &e);
                            return;
                        }
                    };
                    let tr_prog = tr_bg.clone();
                    let st_prog = st_bg.clone();
                    let built = WorkspaceEngine::build_from_model_cancellable(
                        model,
                        cache_dir,
                        &cancel_token,
                        |prog| {
                            if !cancel_token.load(Ordering::Relaxed)
                                && st_prog.init_generation.load(Ordering::SeqCst) == gen
                            {
                                tr_prog.send_notification(
                                    "flowsight/indexProgress",
                                    serde_json::to_value(prog).unwrap_or(Value::Null),
                                );
                            }
                        },
                    );
                    if let Some((new_engine, ready)) = built {
                        if !cancel_token.load(Ordering::SeqCst)
                            && st_bg.init_generation.load(Ordering::SeqCst) == gen
                        {
                            let mut guard = st_bg.engine.write().unwrap_or_else(|e| e.into_inner());
                            *guard = Some(new_engine);
                            st_bg.indexing.store(false, Ordering::SeqCst);
                            tr_bg.send_notification(
                                "flowsight/indexReady",
                                serde_json::to_value(&ready).unwrap_or(Value::Null),
                            );
                            tr_bg.send_response(id, serde_json::to_value(ready).unwrap_or(Value::Null));
                        } else {
                            tr_bg.send_error(id, -32800, "Target switch superseded");
                        }
                    } else {
                        tr_bg.send_error(id, -32800, "Target switch cancelled");
                    }
                }));
                if res.is_err() {
                    st_err.indexing.store(false, Ordering::SeqCst);
                    if !id_err.is_null() {
                        tr_err.send_error(id_err, -32603, "Internal daemon error during switchTarget");
                    }
                }
            });
        }
        "workspace/synthesizeCompileCommands" => {
            let out_dir = params
                .get("outputDir")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let st = state.clone();
            let tr = transport.clone();
            thread::spawn(move || {
                let _slot_guard = ReadSlotGuard::acquire(st.read_slots.clone());
                let id_err = id.clone();
                let tr_err = tr.clone();
                let res = catch_unwind(AssertUnwindSafe(move || {
                    if st.take_cancelled(&id) {
                        tr.send_error(id, -32800, "Request cancelled");
                        return;
                    }
                    let guard = st.engine.read().unwrap_or_else(|e| e.into_inner());
                    let Some(engine) = guard.as_ref() else {
                        tr.send_error(id, -32000, "Workspace not initialized");
                        return;
                    };
                    match engine.synthesize_cdb_with_driver(out_dir.as_deref()) {
                        Ok((p, entry_count, compiler_driver, query_driver)) => {
                            let cdb_dir = p
                                .parent()
                                .map(normalize_slash)
                                .unwrap_or_default();
                            tr.send_response(
                                id,
                                json!({
                                    "compileCommandsPath": normalize_slash(&p),
                                    "compileCommandsDir": cdb_dir,
                                    "entryCount": entry_count,
                                    "compilerDriver": compiler_driver,
                                    "queryDriver": query_driver,
                                }),
                            );
                        }
                        Err(e) => tr.send_error(id, -32001, &e),
                    }
                }));
                if res.is_err() && !id_err.is_null() {
                    tr_err.send_error(id_err, -32603, "Internal daemon error");
                }
            });
        }
        "graph/resolveAtCursor" => {
            let Some(file_path) = params.get("filePath").and_then(|v| v.as_str()).map(|s| s.to_string()) else {
                transport.send_error(id, -32602, "Missing filePath");
                return;
            };
            let line = params.get("line1Based").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let col = params.get("column0Based").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let word = params
                .get("wordAtCursor")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());

            let st = state.clone();
            let tr = transport.clone();
            thread::spawn(move || {
                let _slot_guard = ReadSlotGuard::acquire(st.read_slots.clone());
                let id_err = id.clone();
                let tr_err = tr.clone();
                let res = catch_unwind(AssertUnwindSafe(move || {
                    if st.take_cancelled(&id) {
                        tr.send_error(id, -32800, "Request cancelled");
                        return;
                    }
                    // Fast read-lock path first; only escalate to mutation worker if file is an
                    // indexable C/C++ source/header that actually needs lazy indexing on disk.
                    let needs_lazy_index = {
                        let guard = st.engine.read().unwrap_or_else(|e| e.into_inner());
                        let Some(engine) = guard.as_ref() else {
                            tr.send_response(
                                id,
                                json!({ "focusSymbol": null, "matchedBy": "INDEXING", "entityKind": "NONE" }),
                            );
                            return;
                        };
                        let mut res = engine.resolve_at_cursor_with_word(&file_path, line, col, word.as_deref());
                        if res.matched_by != "NO_FILE_INDEX" {
                            tr.send_response(id, serde_json::to_value(res).unwrap_or(Value::Null));
                            return;
                        }
                        let ext = Path::new(&file_path)
                            .extension()
                            .and_then(|s| s.to_str())
                            .unwrap_or("");
                        let is_c_cpp_ext = is_source_ext(ext) || is_header_ext(ext);
                        if !is_c_cpp_ext || !engine.can_lazy_index(&file_path) {
                            if let Some(w) = word.as_deref() {
                                if let Some(fallback) = engine.resolve_word_fallback(&file_path, w) {
                                    res = fallback;
                                }
                            }
                            tr.send_response(id, serde_json::to_value(res).unwrap_or(Value::Null));
                            return;
                        }
                        true
                    };

                    if needs_lazy_index {
                        let st_mut = st.clone();
                        let tr_mut = tr.clone();
                        let id_guard = id.clone();
                        let tr_guard = tr.clone();
                        st.enqueue_mutation_guarded(tr_guard, id_guard, move || {
                            if st_mut.take_cancelled(&id) {
                                tr_mut.send_error(id, -32800, "Request cancelled");
                                return;
                            }
                            let mut guard = st_mut.engine.write().unwrap_or_else(|e| e.into_inner());
                            let Some(engine) = guard.as_mut() else {
                                tr_mut.send_response(
                                    id,
                                    json!({ "focusSymbol": null, "matchedBy": "INDEXING", "entityKind": "NONE" }),
                                );
                                return;
                            };
                            let _ = engine.ensure_file_indexed(&file_path);
                            let mut res = engine.resolve_at_cursor_with_word(&file_path, line, col, word.as_deref());
                            if res.matched_by == "NO_FILE_INDEX" {
                                if let Some(w) = word.as_deref() {
                                    if let Some(fallback) = engine.resolve_word_fallback(&file_path, w) {
                                        res = fallback;
                                    }
                                }
                            }
                            tr_mut.send_response(id, serde_json::to_value(res).unwrap_or(Value::Null));
                        });
                    }
                }));
                if res.is_err() && !id_err.is_null() {
                    tr_err.send_error(id_err, -32603, "Internal daemon error");
                }
            });
        }
        // Concurrent read-only RPCs dispatched on lightweight threads with RwLock read guards
        "graph/getButterflySlice"
        | "graph/findPaths"
        | "graph/inspectGlobal"
        | "graph/inspectType"
        | "hover/getSymbolInfo"
        | "entries/list"
        | "studio/getFeatureChain"
        | "porting/generateBundle"
        | "codelens/getFileSummary"
        | "workspace/searchSymbols" => {
            let method_owned = method.to_string();
            let st = state.clone();
            let tr = transport.clone();
            thread::spawn(move || {
                // RAII bounded read worker slot: guaranteed release even if a handler panics
                let _slot_guard = ReadSlotGuard::acquire(st.read_slots.clone());
                let id_err = id.clone();
                let tr_err = tr.clone();
                let res = catch_unwind(AssertUnwindSafe(|| {
                    if st.take_cancelled(&id) {
                        tr.send_error(id, -32800, "Request cancelled");
                    } else {
                        handle_readonly_request(&st, &tr, id, &method_owned, params);
                    }
                }));
                if res.is_err() && !id_err.is_null() {
                    tr_err.send_error(id_err, -32603, "Internal daemon error");
                }
            });
        }
        "shutdown" => {
            state.flush_and_shutdown(Duration::from_millis(800));
            transport.send_response(id, Value::Null);
            std::process::exit(0);
        }
        _ => {
            transport.send_error(id, -32601, &format!("Method not found: {}", method));
        }
    }
}

fn handle_readonly_request(
    state: &DaemonState,
    transport: &RpcTransport,
    id: Value,
    method: &str,
    params: Value,
) {
    let guard = state.engine.read().unwrap_or_else(|e| e.into_inner());
    match method {
        "graph/getButterflySlice" => {
            let Some(center_id) = params.get("centerSymbolId").and_then(|v| v.as_str()) else {
                transport.send_error(id, -32602, "Missing centerSymbolId");
                return;
            };
            let up = params.get("upstreamDepth").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let down = params.get("downstreamDepth").and_then(|v| v.as_u64()).unwrap_or(2) as usize;
            let max_side = params.get("maxNodesPerSide").and_then(|v| v.as_u64()).unwrap_or(24) as usize;
            let inc_bind = params
                .get("includeBindEdges")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let extra_up: Vec<String> = params
                .get("extraExpandedUpstream")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let extra_down: Vec<String> = params
                .get("extraExpandedDownstream")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();

            let exclude_patterns: Vec<String> = params
                .get("excludePatterns")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let exclude_dirs: Vec<String> = params
                .get("excludeDirs")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let exclude_external = params
                .get("excludeExternal")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let Some(engine) = guard.as_ref() else {
                transport.send_error(id, -32000, "Workspace not initialized");
                return;
            };
            match engine.get_butterfly_slice_filtered(
                center_id,
                up,
                down,
                max_side,
                inc_bind,
                &extra_up,
                &extra_down,
                &exclude_patterns,
                &exclude_dirs,
                exclude_external,
            ) {
                Some(slice) => transport.send_response(id, serde_json::to_value(slice).unwrap_or(Value::Null)),
                None => transport.send_error(id, -32004, "Symbol not found"),
            }
        }
        "graph/findPaths" => {
            let Some(from_id) = params.get("fromSymbolId").and_then(|v| v.as_str()) else {
                transport.send_error(id, -32602, "Missing fromSymbolId");
                return;
            };
            let Some(to_id) = params.get("toSymbolId").and_then(|v| v.as_str()) else {
                transport.send_error(id, -32602, "Missing toSymbolId");
                return;
            };
            let max_hops = params.get("maxHops").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
            let max_paths = params.get("maxPaths").and_then(|v| v.as_u64()).unwrap_or(8) as usize;
            let inc_bind = params
                .get("includeBindEdges")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let Some(engine) = guard.as_ref() else {
                transport.send_error(id, -32000, "Workspace not initialized");
                return;
            };
            match engine.find_paths(from_id, to_id, max_hops, max_paths, inc_bind) {
                Ok(res) => transport.send_response(id, serde_json::to_value(res).unwrap_or(Value::Null)),
                Err(e) => transport.send_error(id, -32004, &e),
            }
        }
        "graph/inspectGlobal" => {
            let Some(name) = params.get("name").and_then(|v| v.as_str()) else {
                transport.send_error(id, -32602, "Missing name");
                return;
            };
            let Some(engine) = guard.as_ref() else {
                transport.send_error(id, -32000, "Workspace not initialized");
                return;
            };
            match engine.inspect_global_var(name) {
                Some(info) => transport.send_response(id, serde_json::to_value(info).unwrap_or(Value::Null)),
                None => transport.send_error(id, -32004, "Global variable not found"),
            }
        }
        "graph/inspectType" => {
            let Some(name) = params.get("name").and_then(|v| v.as_str()) else {
                transport.send_error(id, -32602, "Missing name");
                return;
            };
            let arch_bits = params
                .get("archBits")
                .and_then(|v| v.as_u64())
                .and_then(|v| u8::try_from(v).ok())
                .filter(|&b| b == 16 || b == 32 || b == 64);
            let Some(engine) = guard.as_ref() else {
                transport.send_error(id, -32000, "Workspace not initialized");
                return;
            };
            match engine.inspect_type_layout_with_arch(name, arch_bits) {
                Some(info) => transport.send_response(id, serde_json::to_value(info).unwrap_or(Value::Null)),
                None => transport.send_error(id, -32004, "Type not found"),
            }
        }
        "hover/getSymbolInfo" => {
            let file_path = params.get("filePath").and_then(|v| v.as_str()).unwrap_or("");
            let line = params.get("line1Based").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let col = params.get("column0Based").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let word = params.get("word").and_then(|v| v.as_str()).unwrap_or("");
            let Some(engine) = guard.as_ref() else {
                transport.send_response(id, Value::Null);
                return;
            };
            let info = engine.get_hover_info(file_path, line, col, word);
            transport.send_response(id, serde_json::to_value(info).unwrap_or(Value::Null));
        }
        "entries/list" => {
            let Some(engine) = guard.as_ref() else {
                transport.send_response(id, json!({ "entries": [] }));
                return;
            };
            transport.send_response(
                id,
                json!({
                    "domainProfile": engine.model.domain_profile,
                    "sourceKind": engine.model.source_kind,
                    "entries": engine.list_entries(),
                }),
            );
        }
        "studio/getFeatureChain" => {
            let Some(root_id) = params.get("rootSymbolId").and_then(|v| v.as_str()) else {
                transport.send_error(id, -32602, "Missing rootSymbolId");
                return;
            };
            let max_depth = params.get("maxDepth").and_then(|v| v.as_u64()).unwrap_or(6) as usize;
            let overrides = parse_layer_overrides(params.get("layerOverrides"));
            let su_text = params.get("suText").and_then(|v| v.as_str());
            let budget_override = params
                .get("budgetStackBytes")
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&b| b > 0);
            let Some(engine) = guard.as_ref() else {
                transport.send_error(id, -32000, "Workspace not initialized");
                return;
            };
            match engine.get_feature_chain_with_budget(
                root_id,
                max_depth,
                &overrides,
                su_text,
                budget_override,
            ) {
                Ok(chain) => transport.send_response(id, serde_json::to_value(chain).unwrap_or(Value::Null)),
                Err(e) => transport.send_error(id, -32001, &e),
            }
        }
        "porting/generateBundle" => {
            let Some(root_id) = params.get("rootSymbolId").and_then(|v| v.as_str()) else {
                transport.send_error(id, -32602, "Missing rootSymbolId");
                return;
            };
            let overrides = parse_layer_overrides(params.get("layerOverrides"));
            let export_dir = params
                .get("exportDir")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let Some(engine) = guard.as_ref() else {
                transport.send_error(id, -32000, "Workspace not initialized");
                return;
            };
            match engine.export_porting_bundle(root_id, &overrides, export_dir.as_deref()) {
                Ok(bundle) => transport.send_response(id, serde_json::to_value(bundle).unwrap_or(Value::Null)),
                Err(e) => transport.send_error(id, -32001, &e),
            }
        }
        "codelens/getFileSummary" => {
            let Some(file_path) = params.get("filePath").and_then(|v| v.as_str()) else {
                transport.send_error(id, -32602, "Missing filePath");
                return;
            };
            let Some(engine) = guard.as_ref() else {
                transport.send_response(id, json!({ "items": [] }));
                return;
            };
            let items = engine.codelens_for_file(file_path);
            transport.send_response(id, json!({ "items": items }));
        }
        "workspace/searchSymbols" => {
            let query = params.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(50) as usize;
            let Some(engine) = guard.as_ref() else {
                transport.send_response(id, json!({ "symbols": [] }));
                return;
            };
            let symbols = engine.search_symbols(query, limit);
            transport.send_response(id, json!({ "symbols": symbols }));
        }
        _ => {}
    }
}

fn parse_layer_overrides(val: Option<&Value>) -> HashMap<String, ArchLayer> {
    let mut map = HashMap::new();
    let Some(obj) = val.and_then(|v| v.as_object()) else {
        return map;
    };
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            let layer = match s {
                "APP" => Some(ArchLayer::App),
                "CORE" => Some(ArchLayer::Core),
                "CALLBACK" => Some(ArchLayer::Callback),
                "HAL" => Some(ArchLayer::Hal),
                _ => None,
            };
            if let Some(ly) = layer {
                map.insert(k.clone(), ly);
            }
        }
    }
    map
}
