//! 最小限の MCP サーバー（JSON-RPC 2.0、1行1メッセージの stdio）。
//! 扱うのは initialize・ping・tools/list・tools/call だけ。

use serde_json::{Value, json};

use crate::Env;
use crate::tools;

/// クライアントが求めた版に合わせられないときに返す版。
const FALLBACK_PROTOCOL: &str = "2025-06-18";

/// 1行を処理し、返す行を作る。通知（id の無いもの）には何も返さない。
pub fn handle_line(env: &Env, line: &str) -> Option<String> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(error(
                Value::Null,
                -32700,
                &format!("JSON として読めない: {e}"),
            ));
        }
    };
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    let id = id?; // 通知には返さない

    let result = match method {
        "initialize" => {
            let version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(FALLBACK_PROTOCOL);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "banto-agent", "version": env!("CARGO_PKG_VERSION") },
                "instructions": tools::instructions(env),
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools::list(env) }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match tools::call(env, name, &args) {
                Ok(text) => json!({ "content": [{ "type": "text", "text": text }] }),
                Err(e) => json!({
                    "content": [{ "type": "text", "text": format!("{e:#}") }],
                    "isError": true
                }),
            }
        }
        _ => return Some(error(id, -32601, &format!("扱えないメソッド: {method}"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
}

fn error(id: Value, code: i64, msg: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": msg } }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Role;
    use banto_core::SessionBox;

    fn env(dir: &std::path::Path, role: Role) -> Env {
        let sbox = SessionBox::new(dir.join("manager"));
        sbox.create().unwrap();
        Env {
            name: "manager".into(),
            role,
            sbox,
            browser: false,
            host: false,
        }
    }

    #[test]
    fn initialize_and_list() {
        let d = tempfile::tempdir().unwrap();
        let e = env(d.path(), Role::Manager);
        let r = handle_line(
            &e,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        )
        .unwrap();
        assert!(r.contains(r#""protocolVersion":"2025-03-26""#));
        assert!(
            handle_line(
                &e,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
            )
            .is_none()
        );
        let r = handle_line(&e, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        assert!(r.contains("request_start_worker"));

        let w = Env {
            role: Role::Worker,
            ..e.clone()
        };
        let r = handle_line(&w, r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#).unwrap();
        assert!(!r.contains("request_start_worker"));
        assert!(r.contains("send_message"));
    }

    #[test]
    fn call_send_and_error() {
        let d = tempfile::tempdir().unwrap();
        let e = env(d.path(), Role::Manager);
        let r = handle_line(
            &e,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"send_message","arguments":{"to":"worker-1","body":"hi"}}}"#,
        )
        .unwrap();
        assert!(!r.contains("isError"), "{r}");
        assert_eq!(e.sbox.list_outbox().unwrap().len(), 1);

        let r = handle_line(
            &e,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"send_message","arguments":{}}}"#,
        )
        .unwrap();
        assert!(r.contains(r#""isError":true"#));
        let r = handle_line(&e, r#"{"jsonrpc":"2.0","id":3,"method":"nope"}"#).unwrap();
        assert!(r.contains("-32601"));
    }
}
