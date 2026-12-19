use crate::types::FileSymbolSummary;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use std::sync::atomic::{AtomicU64, Ordering};

const CACHE_FORMAT_VERSION: u32 = 8;
static TMP_CACHE_SEQ: AtomicU64 = AtomicU64::new(1);

struct AdvisoryCacheLock {
    lock_path: PathBuf,
    acquired: bool,
}

impl AdvisoryCacheLock {
    fn acquire(cache_dir: &Path, cache_name: &str) -> Self {
        let lock_path = cache_dir.join(format!("{}.lock", cache_name));
        let deadline = Instant::now() + Duration::from_millis(1500);
        let mut sleep_ms = 10u64;
        while Instant::now() < deadline {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut f) => {
                    use std::io::Write;
                    let _ = write!(f, "{}", std::process::id());
                    return Self {
                        lock_path,
                        acquired: true,
                    };
                }
                Err(_) => {
                    // Evict stale lockfiles left by crashed processes (> 30s old)
                    if let Ok(meta) = fs::metadata(&lock_path) {
                        if let Ok(modified) = meta.modified() {
                            if modified.elapsed().unwrap_or_default() > Duration::from_secs(30) {
                                let _ = fs::remove_file(&lock_path);
                                continue;
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(sleep_ms));
                    sleep_ms = (sleep_ms * 2).min(60);
                }
            }
        }
        Self {
            lock_path,
            acquired: false,
        }
    }
}

impl Drop for AdvisoryCacheLock {
    fn drop(&mut self) {
        if self.acquired {
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

pub fn os_fallback_cache_base(
    target_os: &str,
    local_app_data: Option<&str>,
    xdg_cache_home: Option<&str>,
    home: Option<&str>,
) -> PathBuf {
    fn non_empty<'a>(opt: Option<&'a str>) -> Option<&'a str> {
        opt.map(str::trim).filter(|s| !s.is_empty())
    }
    match target_os {
        "windows" => {
            if let Some(lad) = non_empty(local_app_data) {
                return PathBuf::from(lad).join("flowsight").join("cache");
            }
            if let Some(h) = non_empty(home) {
                return PathBuf::from(h)
                    .join("AppData")
                    .join("Local")
                    .join("flowsight")
                    .join("cache");
            }
        }
        "macos" => {
            if let Some(h) = non_empty(home) {
                return PathBuf::from(h)
                    .join("Library")
                    .join("Caches")
                    .join("flowsight");
            }
        }
        _ => {
            if let Some(xdg) = non_empty(xdg_cache_home) {
                return PathBuf::from(xdg).join("flowsight");
            }
            if let Some(h) = non_empty(home) {
                return PathBuf::from(h).join(".cache").join("flowsight");
            }
        }
    }
    std::env::temp_dir().join("flowsight_cache")
}

fn cache_filename_for_hash(defines_hash: [u8; 32]) -> String {
    let hex_prefix: String = defines_hash[..4]
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect();
    format!("index_v{}_{}.bin", CACHE_FORMAT_VERSION, hex_prefix)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceCacheBlob {
    pub version: u32,
    pub defines_hash: [u8; 32],
    pub files: HashMap<String, FileSymbolSummary>,
}

pub fn default_cache_dir(storage_dir: Option<&Path>, workspace_root: &Path) -> PathBuf {
    let norm_root = crate::project_db::normalize_slash(workspace_root);
    let key_str = if cfg!(windows) {
        norm_root.to_ascii_lowercase()
    } else {
        norm_root
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(key_str.as_bytes());
    let ws_hex = &hasher.finalize().to_hex()[..16];

    if let Some(sd) = storage_dir {
        sd.join("flowsight_cache").join(ws_hex)
    } else {
        let local_app_data = std::env::var("LOCALAPPDATA").ok();
        let xdg_cache_home = std::env::var("XDG_CACHE_HOME").ok();
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .ok();
        os_fallback_cache_base(
            std::env::consts::OS,
            local_app_data.as_deref(),
            xdg_cache_home.as_deref(),
            home.as_deref(),
        )
        .join(ws_hex)
    }
}

pub fn file_mtime_and_size(path: &Path) -> (u128, u64) {
    match fs::metadata(path) {
        Ok(meta) => {
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            (mtime_ns, meta.len())
        }
        Err(_) => (0, 0),
    }
}

pub fn blake3_bytes(data: &[u8]) -> [u8; 32] {
    *blake3::hash(data).as_bytes()
}

pub fn hash_defines(defines: &[(String, Option<String>)]) -> [u8; 32] {
    let mut sorted = defines.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h = blake3::Hasher::new();
    for (k, v) in sorted {
        h.update(k.as_bytes());
        h.update(b"=");
        if let Some(val) = v {
            h.update(val.as_bytes());
        }
        h.update(b"\n");
    }
    *h.finalize().as_bytes()
}

pub fn load_cache(cache_dir: &Path, expected_defines_hash: [u8; 32]) -> HashMap<String, FileSymbolSummary> {
    let cache_file = cache_dir.join(cache_filename_for_hash(expected_defines_hash));
    let Ok(bytes) = fs::read(&cache_file) else {
        return HashMap::new();
    };
    let Ok(blob) = bincode::deserialize::<WorkspaceCacheBlob>(&bytes) else {
        return HashMap::new();
    };
    if blob.version != CACHE_FORMAT_VERSION || blob.defines_hash != expected_defines_hash {
        return HashMap::new();
    }
    blob.files
}

pub fn save_cache(
    cache_dir: &Path,
    defines_hash: [u8; 32],
    files: &HashMap<String, FileSymbolSummary>,
) -> Result<(), String> {
    save_cache_merged(cache_dir, defines_hash, files)
}

/// Merge `updated_files` into any existing on-disk cache with matching `defines_hash`,
/// preserving entries parsed under sibling Targets that share the same preprocessor defines.
pub fn save_cache_merged(
    cache_dir: &Path,
    defines_hash: [u8; 32],
    updated_files: &HashMap<String, FileSymbolSummary>,
) -> Result<(), String> {
    save_cache_merged_with_deletes(cache_dir, defines_hash, updated_files, &HashSet::new())
}

pub fn save_cache_merged_with_deletes(
    cache_dir: &Path,
    defines_hash: [u8; 32],
    updated_files: &HashMap<String, FileSymbolSummary>,
    deleted_files: &HashSet<String>,
) -> Result<(), String> {
    fs::create_dir_all(cache_dir).map_err(|e| format!("Failed to create cache dir: {}", e))?;
    let cache_name = cache_filename_for_hash(defines_hash);
    let _lock = AdvisoryCacheLock::acquire(cache_dir, &cache_name);
    let mut merged = load_cache(cache_dir, defines_hash);
    for del in deleted_files {
        merged.remove(del);
    }
    for (k, v) in updated_files {
        merged.insert(k.clone(), v.clone());
    }
    write_cache_blob(cache_dir, defines_hash, merged)
}

fn commit_tmp_cache_file(tmp_file: &Path, cache_file: &Path) -> Result<(), std::io::Error> {
    let mut delay_ms = 10u64;
    let mut last_err = None;
    for attempt in 0..6 {
        match fs::rename(tmp_file, cache_file) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // On Windows, replacing an existing destination can transiently fail with
                // PermissionDenied when Defender or a concurrent reader holds a handle.
                if cfg!(windows) && attempt >= 2 && cache_file.exists() {
                    let _ = fs::remove_file(cache_file);
                    if fs::rename(tmp_file, cache_file).is_ok() {
                        return Ok(());
                    }
                }
                last_err = Some(e);
                if attempt < 5 {
                    thread::sleep(Duration::from_millis(delay_ms));
                    delay_ms = (delay_ms * 2).min(120);
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::Other, "rename failed")
    }))
}

fn write_cache_blob(
    cache_dir: &Path,
    defines_hash: [u8; 32],
    files: HashMap<String, FileSymbolSummary>,
) -> Result<(), String> {
    fs::create_dir_all(cache_dir).map_err(|e| format!("Failed to create cache dir: {}", e))?;
    let blob = WorkspaceCacheBlob {
        version: CACHE_FORMAT_VERSION,
        defines_hash,
        files,
    };
    let encoded =
        bincode::serialize(&blob).map_err(|e| format!("Failed to serialize cache: {}", e))?;
    let cache_name = cache_filename_for_hash(defines_hash);
    let cache_file = cache_dir.join(&cache_name);
    let seq = TMP_CACHE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_file = cache_dir.join(format!("{}.{}.{}.tmp", cache_name, std::process::id(), seq));
    fs::write(&tmp_file, encoded).map_err(|e| format!("Failed to write tmp cache: {}", e))?;
    if let Err(e) = commit_tmp_cache_file(&tmp_file, &cache_file) {
        let _ = fs::remove_file(&tmp_file);
        return Err(format!("Failed to commit cache file: {}", e));
    }
    Ok(())
}

struct PendingCacheState {
    cache_dir: Option<PathBuf>,
    defines_hash: [u8; 32],
    dirty_files: HashMap<String, FileSymbolSummary>,
    deleted_files: HashSet<String>,
    deadline: Option<Instant>,
    flush_now: bool,
    in_flight: bool,
    flush_generation: u64,
    completed_generation: u64,
    shutdown: bool,
}

/// Debounced background cache persistence worker so `did_change_file` never blocks
/// editor responses on full-map cloning, bincode serialization, or disk I/O.
pub struct AsyncCacheWriter {
    inner: Arc<(Mutex<PendingCacheState>, Condvar)>,
    worker: Option<JoinHandle<()>>,
    debounce: Duration,
}

impl AsyncCacheWriter {
    pub fn new(debounce: Duration) -> Self {
        let inner = Arc::new((
            Mutex::new(PendingCacheState {
                cache_dir: None,
                defines_hash: [0u8; 32],
                dirty_files: HashMap::new(),
                deleted_files: HashSet::new(),
                deadline: None,
                flush_now: false,
                in_flight: false,
                flush_generation: 0,
                completed_generation: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));

        let bg = inner.clone();
        let worker = thread::Builder::new()
            .name("flowsight-cache-writer".to_string())
            .spawn(move || Self::worker_loop(bg))
            .ok();

        Self {
            inner,
            worker,
            debounce,
        }
    }

    pub fn schedule_dirty(
        &self,
        cache_dir: &Path,
        defines_hash: [u8; 32],
        rel: String,
        summary: FileSymbolSummary,
    ) {
        if self.worker.is_none() {
            let mut single = HashMap::with_capacity(1);
            single.insert(rel, summary);
            let _ = save_cache_merged(cache_dir, defines_hash, &single);
            return;
        }
        let (lock, cvar) = &*self.inner;
        if let Ok(mut st) = lock.lock() {
            if st.cache_dir.as_deref() != Some(cache_dir) || st.defines_hash != defines_hash {
                if let Some(prev_dir) = st.cache_dir.clone() {
                    if !st.dirty_files.is_empty() || !st.deleted_files.is_empty() {
                        let prev_dirty = std::mem::take(&mut st.dirty_files);
                        let prev_del = std::mem::take(&mut st.deleted_files);
                        let _ = save_cache_merged_with_deletes(
                            &prev_dir,
                            st.defines_hash,
                            &prev_dirty,
                            &prev_del,
                        );
                    }
                }
                st.cache_dir = Some(cache_dir.to_path_buf());
                st.defines_hash = defines_hash;
            }
            st.deleted_files.remove(&rel);
            st.dirty_files.insert(rel, summary);
            st.deadline = Some(Instant::now() + self.debounce);
            cvar.notify_one();
        }
    }

    pub fn schedule_delete(&self, cache_dir: &Path, defines_hash: [u8; 32], rel: String) {
        if self.worker.is_none() {
            let mut dels = HashSet::with_capacity(1);
            dels.insert(rel);
            let _ = save_cache_merged_with_deletes(cache_dir, defines_hash, &HashMap::new(), &dels);
            return;
        }
        let (lock, cvar) = &*self.inner;
        if let Ok(mut st) = lock.lock() {
            if st.cache_dir.as_deref() != Some(cache_dir) || st.defines_hash != defines_hash {
                if let Some(prev_dir) = st.cache_dir.clone() {
                    if !st.dirty_files.is_empty() || !st.deleted_files.is_empty() {
                        let prev_dirty = std::mem::take(&mut st.dirty_files);
                        let prev_del = std::mem::take(&mut st.deleted_files);
                        let _ = save_cache_merged_with_deletes(
                            &prev_dir,
                            st.defines_hash,
                            &prev_dirty,
                            &prev_del,
                        );
                    }
                }
                st.cache_dir = Some(cache_dir.to_path_buf());
                st.defines_hash = defines_hash;
            }
            st.dirty_files.remove(&rel);
            st.deleted_files.insert(rel);
            st.deadline = Some(Instant::now() + self.debounce);
            cvar.notify_one();
        }
    }

    pub fn flush(&self) {
        if self.worker.is_none() {
            return;
        }
        let (lock, cvar) = &*self.inner;
        let Ok(mut st) = lock.lock() else {
            return;
        };
        if !st.in_flight
            && st.dirty_files.is_empty()
            && st.deleted_files.is_empty()
            && st.completed_generation >= st.flush_generation
        {
            return;
        }
        st.flush_generation += 1;
        let target_gen = st.flush_generation;
        st.flush_now = true;
        cvar.notify_all();
        while (st.in_flight
            || !st.dirty_files.is_empty()
            || !st.deleted_files.is_empty()
            || st.completed_generation < target_gen)
            && !st.shutdown
        {
            match cvar.wait_timeout(st, Duration::from_secs(5)) {
                Ok((guard, timeout_res)) => {
                    st = guard;
                    if timeout_res.timed_out() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    fn worker_loop(inner: Arc<(Mutex<PendingCacheState>, Condvar)>) {
        let (lock, cvar) = &*inner;
        loop {
            let job = {
                let Ok(mut st) = lock.lock() else {
                    return;
                };
                loop {
                    let has_pending = !st.dirty_files.is_empty() || !st.deleted_files.is_empty();
                    if st.shutdown {
                        if has_pending {
                            st.in_flight = true;
                            break Some((
                                st.cache_dir.clone(),
                                st.defines_hash,
                                std::mem::take(&mut st.dirty_files),
                                std::mem::take(&mut st.deleted_files),
                                st.flush_generation,
                                true,
                            ));
                        }
                        st.completed_generation = st.flush_generation;
                        cvar.notify_all();
                        return;
                    }
                    if !has_pending {
                        if st.flush_now {
                            st.flush_now = false;
                            st.completed_generation = st.flush_generation;
                            cvar.notify_all();
                        }
                        st = match cvar.wait(st) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                        continue;
                    }
                    if st.flush_now {
                        st.flush_now = false;
                        st.deadline = None;
                        st.in_flight = true;
                        break Some((
                            st.cache_dir.clone(),
                            st.defines_hash,
                            std::mem::take(&mut st.dirty_files),
                            std::mem::take(&mut st.deleted_files),
                            st.flush_generation,
                            false,
                        ));
                    }
                    if let Some(dl) = st.deadline {
                        let now = Instant::now();
                        if now >= dl {
                            st.deadline = None;
                            st.in_flight = true;
                            break Some((
                                st.cache_dir.clone(),
                                st.defines_hash,
                                std::mem::take(&mut st.dirty_files),
                                std::mem::take(&mut st.deleted_files),
                                st.flush_generation,
                                false,
                            ));
                        }
                        let wait_dur = dl.saturating_duration_since(now);
                        st = match cvar.wait_timeout(st, wait_dur) {
                            Ok((g, _)) => g,
                            Err(_) => return,
                        };
                    } else {
                        st = match cvar.wait(st) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                }
            };

            if let Some((Some(dir), def_hash, dirty, deleted, gen, exiting)) = job {
                let _ = save_cache_merged_with_deletes(&dir, def_hash, &dirty, &deleted);
                if let Ok(mut st) = lock.lock() {
                    st.in_flight = false;
                    if st.completed_generation < gen {
                        st.completed_generation = gen;
                    }
                    cvar.notify_all();
                }
                if exiting {
                    return;
                }
            } else if let Ok(mut st) = lock.lock() {
                st.in_flight = false;
                cvar.notify_all();
            }
        }
    }
}

impl Drop for AsyncCacheWriter {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.inner;
            if let Ok(mut st) = lock.lock() {
                st.shutdown = true;
                st.flush_now = true;
                cvar.notify_all();
            }
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast_parser::parse_file_summary;

    #[test]
    fn test_incremental_cache_roundtrip_and_hit() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("cache");
        let code = "int foo(int x) { return x + 1; }\n";
        let hash = blake3_bytes(code.as_bytes());
        let sum = parse_file_summary(
            "foo.c",
            Path::new("/tmp/foo.c"),
            code,
            12345,
            code.len() as u64,
            hash,
            &HashMap::new(),
            false,
            &HashMap::new(),
            &HashMap::new(),
        );
        let mut map = HashMap::new();
        map.insert("foo.c".to_string(), sum);
        let def_hash = hash_defines(&[]);
        save_cache(&cache_dir, def_hash, &map).unwrap();

        let loaded = load_cache(&cache_dir, def_hash);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.get("foo.c").unwrap().content_hash, hash);
    }

    #[test]
    fn test_os_fallback_cache_dirs_and_concurrent_locked_saves() {
        let win = os_fallback_cache_base("windows", Some("C:/Users/ming/AppData/Local"), None, None);
        assert!(win.to_string_lossy().replace('\\', "/").ends_with("AppData/Local/flowsight/cache"));

        let mac = os_fallback_cache_base("macos", None, None, Some("/Users/ming"));
        assert_eq!(
            mac.to_string_lossy().replace('\\', "/"),
            "/Users/ming/Library/Caches/flowsight"
        );

        let linux_xdg = os_fallback_cache_base("linux", None, Some("/run/user/1000/cache"), Some("/home/ming"));
        assert_eq!(
            linux_xdg.to_string_lossy().replace('\\', "/"),
            "/run/user/1000/cache/flowsight"
        );

        let linux_home = os_fallback_cache_base("linux", None, Some(""), Some("/home/ming"));
        assert_eq!(
            linux_home.to_string_lossy().replace('\\', "/"),
            "/home/ming/.cache/flowsight"
        );

        // Concurrent merged cache writes under AdvisoryCacheLock + rename retry must not lose entries
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("concurrent_cache");
        let def_hash = hash_defines(&[("TEST".to_string(), Some("1".to_string()))]);
        let mut handles = Vec::new();
        for i in 0..6usize {
            let cdir = cache_dir.clone();
            handles.push(std::thread::spawn(move || {
                let fname = format!("f_{}.c", i);
                let code = format!("int fn_{}(void) {{ return {}; }}\n", i, i);
                let hash = blake3_bytes(code.as_bytes());
                let sum = parse_file_summary(
                    &fname,
                    Path::new(&fname),
                    &code,
                    100 + i as u128,
                    code.len() as u64,
                    hash,
                    &HashMap::new(),
                    false,
                    &HashMap::new(),
                    &HashMap::new(),
                );
                let mut single = HashMap::new();
                single.insert(fname, sum);
                save_cache_merged(&cdir, def_hash, &single).unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let merged = load_cache(&cache_dir, def_hash);
        assert_eq!(merged.len(), 6, "All 6 concurrent merged cache saves must survive");
    }
}
