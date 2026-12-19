mod rpc_handlers;

use rpc_handlers::{handle_request, DaemonState, RpcTransport};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read};
use std::sync::Arc;

fn read_framed_message<R: BufRead + Read>(reader: &mut R) -> io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("Content-Length") {
                content_length = v.trim().parse::<usize>().ok();
            }
        }
    }

    let Some(len) = content_length else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Missing Content-Length header",
        ));
    };
    if len > 64 * 1024 * 1024 {
        // Drain declared payload bytes so subsequent framing reads stay synchronized
        let _ = io::copy(&mut reader.take(len as u64), &mut io::sink());
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Frame exceeds 64MB limit",
        ));
    }

    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    let val: Value = serde_json::from_slice(&body)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    Ok(Some(val))
}

fn parse_parent_pid(args: &[String]) -> Option<u32> {
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--parent-pid" {
            if let Some(val) = args.get(i + 1) {
                if let Ok(pid) = val.trim().parse::<u32>() {
                    if pid > 0 {
                        return Some(pid);
                    }
                }
            }
            i += 2;
            continue;
        } else if let Some(rest) = arg.strip_prefix("--parent-pid=") {
            if let Ok(pid) = rest.trim().parse::<u32>() {
                if pid > 0 {
                    return Some(pid);
                }
            }
        }
        i += 1;
    }
    None
}

fn spawn_parent_watchdog(ppid: u32, state: Arc<DaemonState>) {
    if ppid == 0 || ppid == std::process::id() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("flowsightd-parent-watchdog".to_string())
        .spawn(move || {
            #[cfg(windows)]
            {
                use std::ffi::c_void;
                #[link(name = "kernel32")]
                extern "system" {
                    fn OpenProcess(
                        dw_desired_access: u32,
                        b_inherit_handle: i32,
                        dw_process_id: u32,
                    ) -> *mut c_void;
                    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
                    fn CloseHandle(h_object: *mut c_void) -> i32;
                }
                const SYNCHRONIZE: u32 = 0x0010_0000;
                const INFINITE: u32 = 0xFFFF_FFFF;
                const ERROR_INVALID_PARAMETER: i32 = 87;

                let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, ppid) };
                if handle.is_null() {
                    if io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
                        state.flush_and_shutdown( std::time::Duration::from_millis(1200));
                        std::process::exit(0);
                    }
                    // Access denied (e.g. elevated parent): rely on stdin EOF rather than false-exiting
                    return;
                }
                unsafe {
                    WaitForSingleObject(handle, INFINITE);
                    CloseHandle(handle);
                }
                state.flush_and_shutdown(std::time::Duration::from_millis(1200));
                std::process::exit(0);
            }

            #[cfg(unix)]
            {
                extern "C" {
                    fn getppid() -> i32;
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                const ESRCH: i32 = 3;
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    let cur_ppid = unsafe { getppid() };
                    let dead = if cur_ppid == 1 {
                        true
                    } else {
                        let rc = unsafe { kill(ppid as i32, 0) };
                        rc != 0 && io::Error::last_os_error().raw_os_error() == Some(ESRCH)
                    };
                    if dead {
                        state.flush_and_shutdown(std::time::Duration::from_millis(1200));
                        std::process::exit(0);
                    }
                }
            }
        });
}

fn main() {
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    if cli_args.iter().any(|a| a == "--version" || a == "-V") {
        println!("flowsightd {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let transport = RpcTransport::new();
    let state = Arc::new(DaemonState::new());

    if let Some(ppid) = parse_parent_pid(&cli_args) {
        spawn_parent_watchdog(ppid, state.clone());
    }

    loop {
        match read_framed_message(&mut reader) {
            Ok(Some(msg)) => {
                let id = msg.get("id").cloned().unwrap_or(Value::Null);
                let Some(method) = msg
                    .get("method")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                else {
                    if !id.is_null() {
                        transport.send_error(id, -32600, "Invalid Request: missing method");
                    }
                    continue;
                };
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                handle_request(state.clone(), transport.clone(), id, &method, params);
            }
            Ok(None) => break,
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                // Survive malformed frames instead of killing the daemon
                transport.send_error(Value::Null, -32700, &format!("Parse error: {}", err));
            }
            Err(_) => break,
        }
    }

    // Flush any debounced dirty cache entries before exiting on stdin EOF / broken pipe
    state.flush_and_shutdown(std::time::Duration::from_millis(1200));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_jsonrpc_framing_roundtrip_and_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("app.c"),
            "void leaf(void) {}\nint main(void) { leaf(); return 0; }\n",
        )
        .unwrap();

        let state = Arc::new(DaemonState::new());
        let transport = RpcTransport::new();

        // Dispatch synchronous init
        let req = serde_json::json!({
            "workspaceRoot": dir.path().to_string_lossy(),
            "storageDir": dir.path().join(".storage").to_string_lossy(),
            "sync": true
        });
        handle_request(
            state.clone(),
            transport.clone(),
            Value::from(1),
            "workspace/initialize",
            req,
        );

        let guard = state.engine.read().unwrap();
        let engine = guard.as_ref().unwrap();
        let entries = engine.list_entries();
        assert!(!entries.is_empty());

        // Test framed reader
        let payload =
            serde_json::json!({"jsonrpc": "2.0", "id": 9, "method": "entries/list"}).to_string();
        let framed = format!("Content-Length: {}\r\n\r\n{}", payload.len(), payload);
        let mut cursor = Cursor::new(framed.into_bytes());
        let decoded = read_framed_message(&mut cursor).unwrap().unwrap();
        assert_eq!(decoded["id"], 9);
    }

    #[test]
    fn test_parent_pid_parsing_mutation_panic_survival_and_eof_cache_flush() {
        assert_eq!(
            parse_parent_pid(&["--parent-pid".to_string(), "4242".to_string()]),
            Some(4242)
        );
        assert_eq!(
            parse_parent_pid(&["--foo".to_string(), "--parent-pid=9876".to_string()]),
            Some(9876)
        );
        assert_eq!(parse_parent_pid(&["--parent-pid".to_string(), "0".to_string()]), None);

        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join(".storage");
        let app_c = dir.path().join("app.c");
        std::fs::write(&app_c, "void leaf(void) {}\nint main(void) { leaf(); return 0; }\n").unwrap();

        let state = Arc::new(DaemonState::new());
        let transport = RpcTransport::new();

        handle_request(
            state.clone(),
            transport.clone(),
            Value::from(1),
            "workspace/initialize",
            serde_json::json!({
                "workspaceRoot": dir.path().to_string_lossy(),
                "storageDir": storage.to_string_lossy(),
                "sync": true
            }),
        );

        // 1. Inject an intentional panic on `flowsightd-mutation` and verify the worker thread survives!
        state.enqueue_mutation(|| {
            panic!("synthetic test panic inside mutation worker");
        });

        // 2. Subsequent `didChangeFile` on disk must still execute and schedule dirty cache write
        std::fs::write(
            &app_c,
            "void leaf(void) {}\nvoid added_after_panic(void) {}\nint main(void) { added_after_panic(); return 0; }\n",
        )
        .unwrap();
        handle_request(
            state.clone(),
            transport.clone(),
            Value::from(2),
            "workspace/didChangeFile",
            serde_json::json!({
                "filePath": app_c.to_string_lossy()
            }),
        );

        // 3. `flush_and_shutdown` (called on stdin EOF / shutdown / parent watchdog) drains the
        //    mutation barrier and flushes the debounced cache (< 1200ms) immediately to disk!
        state.flush_and_shutdown(std::time::Duration::from_millis(1200));

        // Verify cache `.bin` exists under `.storage/flowsight_cache/`
        let cache_root = storage.join("flowsight_cache");
        let has_bin = walk_has_bin(&cache_root);
        assert!(has_bin, "EOF flush_and_shutdown must persist dirty cache .bin to disk");
    }

    fn walk_has_bin(dir: & std::path::Path) -> bool {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return false;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && walk_has_bin(&p) {
                return true;
            }
            if p.extension().and_then(|s| s.to_str()) == Some("bin") {
                return true;
            }
        }
        false
    }
}
