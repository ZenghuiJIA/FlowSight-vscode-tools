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

fn main() {
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let transport = RpcTransport::new();
    let state = Arc::new(DaemonState::new());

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
}
