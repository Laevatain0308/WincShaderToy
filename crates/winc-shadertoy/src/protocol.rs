//! Winc 代码插件协议：Content-Length 帧的 JSON-RPC 2.0。

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::mpsc;

use serde_json::{Value, json};

pub fn spawn_reader() -> mpsc::Receiver<Value> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        let mut header = String::new();
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let mut length: Option<usize> = None;
            loop {
                header.clear();
                match reader.read_line(&mut header) {
                    Ok(0) => return,
                    Ok(_) => {}
                    Err(_) => return,
                }
                let trimmed = header.trim();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((name, value)) = trimmed.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().ok();
                    }
                }
            }
            let Some(length) = length else { continue };
            buf.resize(length, 0);
            if reader.read_exact(&mut buf).is_err() {
                return;
            }
            match serde_json::from_slice::<Value>(&buf) {
                Ok(value) => {
                    if tx.send(value).is_err() {
                        return;
                    }
                }
                Err(_) => {}
            }
        }
    });
    rx
}

pub fn send(message: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(message)?;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    write!(out, "Content-Length: {}\r\n\r\n", body.len())?;
    out.write_all(&body)?;
    out.flush()
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

pub fn response(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn error_response(id: &Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}
