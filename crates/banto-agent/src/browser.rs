//! ブラウザーの道具（設計書 4.12）。ワーカーだけが使える。作業種別に開いてよいサイトがあるときだけ渡る。
//!
//! 道具は受け取り箱の browser/ に依頼を置き、管理アプリの返事を待つ。ホストの Chrome を操作するのは管理アプリで、
//! 開いてよいサイトかどうかも管理アプリが確かめる。

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use banto_core::browser::{BrowserOp, BrowserRequest};
use serde_json::{Value, json};

use crate::Env;

/// 返事を待つ長さ。ページの読み込みを待つ分も含む。
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(150);

fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": props, "required": required }
    })
}

pub fn list() -> Vec<Value> {
    vec![
        tool(
            "browser_open",
            "ホストの Chrome（banto 専用のプロファイル。ログインの状態は人が作る）でページを開く。開けるのは、作業種別に許されたサイトだけ。開いたら browser_snapshot で中身を読む。",
            json!({ "url": { "type": "string", "description": "開く URL（http か https）" } }),
            &["url"],
        ),
        tool(
            "browser_snapshot",
            "今のページの中身を読む。文字と、押せるもの・入力できるものに [番号] を付けた一覧を返す。番号は browser_click・browser_type で使う。ページが変わったら読み直す。",
            json!({}),
            &[],
        ),
        tool(
            "browser_click",
            "browser_snapshot の [番号] の要素を押す。",
            json!({ "ref": { "type": "integer", "description": "browser_snapshot の番号" } }),
            &["ref"],
        ),
        tool(
            "browser_type",
            "browser_snapshot の [番号] の入力欄に文字を入れる（今の中身は置き換える）。パスワードの欄には入れられない（ログインは browser_handoff で人に任せる）。",
            json!({
                "ref": { "type": "integer", "description": "browser_snapshot の番号" },
                "text": { "type": "string", "description": "入れる文字" },
                "submit": { "type": "boolean", "description": "入れたあと Enter を押すか" }
            }),
            &["ref", "text"],
        ),
        tool(
            "browser_press",
            "キーを押す（Enter・Tab・Escape・ArrowDown・ArrowUp・PageDown・PageUp など）。",
            json!({ "key": { "type": "string", "description": "キーの名前" } }),
            &["key"],
        ),
        tool(
            "browser_wait",
            "待つ（読み込みや表示の切り替わりを待つとき。最大 30 秒）。",
            json!({ "seconds": { "type": "number", "description": "秒" } }),
            &["seconds"],
        ),
        tool("browser_back", "前のページに戻る。", json!({}), &[]),
        tool(
            "browser_screenshot",
            "今のページのスクリーンショットを撮る。返ってきたパスの PNG を Read で見られる。",
            json!({}),
            &[],
        ),
        tool(
            "browser_handoff",
            "人に任せる。ログイン・二段階認証・ロボットでないことの確認など、人がすべき操作の画面になったら呼ぶ（自分で突破しようとしない）。人がホストの Chrome で操作し、済んだら受け取り箱に知らせが届くので、read_inbox で受け取ってから続ける。",
            json!({ "reason": { "type": "string", "description": "人にしてほしいこと（例: GCAS にログインしてください）" } }),
            &["reason"],
        ),
    ]
}

pub fn is_browser_tool(name: &str) -> bool {
    name.starts_with("browser_")
}

/// 道具の引数から操作を作る。
fn op(name: &str, args: &Value) -> Result<BrowserOp> {
    let reference = || {
        args.get("ref")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| anyhow!("ref（browser_snapshot の番号）を指定してください"))
    };
    let text = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| anyhow!("{k} を指定してください"))
    };
    Ok(match name {
        "browser_open" => BrowserOp::Open { url: text("url")? },
        "browser_snapshot" => BrowserOp::Snapshot,
        "browser_click" => BrowserOp::Click {
            reference: reference()?,
        },
        "browser_type" => BrowserOp::Type {
            reference: reference()?,
            text: text("text")?,
            submit: args.get("submit").and_then(Value::as_bool).unwrap_or(false),
        },
        "browser_press" => BrowserOp::Press { key: text("key")? },
        "browser_wait" => BrowserOp::Wait {
            seconds: args
                .get("seconds")
                .and_then(Value::as_f64)
                .ok_or_else(|| anyhow!("seconds を指定してください"))?,
        },
        "browser_back" => BrowserOp::Back,
        "browser_screenshot" => BrowserOp::Screenshot,
        "browser_handoff" => BrowserOp::Handoff {
            reason: text("reason")?,
        },
        _ => bail!("道具 {name} はありません"),
    })
}

pub fn call(env: &Env, name: &str, args: &Value) -> Result<String> {
    call_with_timeout(env, name, args, REPLY_TIMEOUT)
}

fn call_with_timeout(env: &Env, name: &str, args: &Value, timeout: Duration) -> Result<String> {
    if !env.browser {
        bail!(
            "この作業種別では、ブラウザーの道具は使えません（開いてよいサイトが決まっていません）"
        );
    }
    let op = op(name, args)?;
    let id = banto_core::message::new_id();
    env.sbox
        .put_browser_request(&BrowserRequest { id: id.clone(), op })?;
    let t0 = Instant::now();
    loop {
        if let Some(r) = env.sbox.take_browser_reply(&id)? {
            return if r.ok {
                Ok(r.text)
            } else {
                Err(anyhow!(r.text))
            };
        }
        if t0.elapsed() > timeout {
            bail!(
                "管理アプリ（banto）から返事がありません。banto が動いているか、主人に確かめてもらってください"
            );
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Role;
    use banto_core::SessionBox;
    use banto_core::browser::BrowserReply;

    fn env(browser: bool) -> (tempfile::TempDir, Env) {
        let d = tempfile::tempdir().unwrap();
        let sbox = SessionBox::new(d.path().join("worker-1"));
        sbox.create().unwrap();
        (
            d,
            Env {
                name: "worker-1".into(),
                role: Role::Worker,
                sbox,
                browser,
                host: false,
            },
        )
    }

    #[test]
    fn needs_sites() {
        let (_d, e) = env(false);
        let err = call(&e, "browser_snapshot", &json!({})).unwrap_err();
        assert!(err.to_string().contains("使えません"));
    }

    #[test]
    fn request_and_wait_reply() {
        let (_d, e) = env(true);
        let sbox = e.sbox.clone();
        // 管理アプリの代わりに返事をする
        let h = std::thread::spawn(move || {
            for _ in 0..100 {
                if let Some((p, r)) = sbox.list_browser_requests().unwrap().pop() {
                    assert_eq!(
                        r.op,
                        BrowserOp::Type {
                            reference: 2,
                            text: "検索".into(),
                            submit: true
                        }
                    );
                    std::fs::remove_file(p).unwrap();
                    sbox.put_browser_reply(&BrowserReply {
                        id: r.id,
                        ok: true,
                        text: "入れました".into(),
                    })
                    .unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("依頼が来ない");
        });
        let got = call(
            &e,
            "browser_type",
            &json!({"ref": 2, "text": "検索", "submit": true}),
        )
        .unwrap();
        h.join().unwrap();
        assert_eq!(got, "入れました");
        // 返事が来なければ、時間切れ
        let err = call_with_timeout(&e, "browser_back", &json!({}), Duration::from_millis(300))
            .unwrap_err();
        assert!(err.to_string().contains("返事がありません"));
        assert!(call(&e, "browser_click", &json!({})).is_err());
    }
}
