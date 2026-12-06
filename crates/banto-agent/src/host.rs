//! ホストの内線（naisen）の道具（設計書 4.14）。ワーカーだけが使える。作業種別で許されたときだけ渡る。
//!
//! 道具は受け取り箱の host/ に依頼を置き、管理アプリの返事を待つ。内線（ホストで自動で取る naisen）を起動するのは管理アプリ。
//! つないだあとのやり取りは、コンテナの中の naisen コマンドでする。

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use banto_core::host::{LineAction, LineRequest};
use serde_json::{Value, json};

use crate::Env;

const REPLY_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(150);

pub fn list() -> Vec<Value> {
    vec![
        json!({
            "name": "host_line_open",
            "description": "ホスト（banto が動いている主人の PC）の内線を開く。banto がホストで naisen（自動で取る内線）を起動し、番号を返す。\
                            コンテナの中から `naisen call <番号> < /dev/null > /tmp/naisen-call.log 2>&1 &` でかけると、`naisen run -n -- <コマンド>`（ホストで実行）・\
                            `naisen send`・`naisen get` が使える。ホストの作業ディレクトリは、自分の作業ディレクトリ（のホスト側のパス）。\
                            コンテナの中でできることはコンテナの中でし、ホストでしかできないこと（Windows のビルド・ツールなど）にだけ使う。もう開いていれば同じ番号を返す。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
        json!({
            "name": "host_line_close",
            "description": "ホストの内線を閉じる（使い終わったら呼ぶ。止まるときは banto が閉じる）。先に `naisen hangup` で電話を切っておく。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
    ]
}

pub fn is_host_tool(name: &str) -> bool {
    matches!(name, "host_line_open" | "host_line_close")
}

pub fn call(env: &Env, name: &str) -> Result<String> {
    call_with_timeout(env, name, REPLY_TIMEOUT)
}

fn call_with_timeout(env: &Env, name: &str, timeout: Duration) -> Result<String> {
    if !env.host {
        bail!("この作業種別では、ホストの内線は使えません");
    }
    let action = match name {
        "host_line_open" => LineAction::Open,
        "host_line_close" => LineAction::Close,
        _ => bail!("道具 {name} はありません"),
    };
    let id = banto_core::message::new_id();
    env.sbox.put_line_request(&LineRequest {
        id: id.clone(),
        action,
    })?;
    let t0 = Instant::now();
    loop {
        if let Some(r) = env.sbox.take_line_reply(&id)? {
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
    use banto_core::host::LineReply;

    fn env(host: bool) -> (tempfile::TempDir, Env) {
        let d = tempfile::tempdir().unwrap();
        let sbox = SessionBox::new(d.path().join("worker-1"));
        sbox.create().unwrap();
        (
            d,
            Env {
                name: "worker-1".into(),
                role: Role::Worker,
                sbox,
                browser: false,
                host,
            },
        )
    }

    #[test]
    fn needs_permission() {
        let (_d, e) = env(false);
        assert!(
            call(&e, "host_line_open")
                .unwrap_err()
                .to_string()
                .contains("使えません")
        );
    }

    #[test]
    fn request_and_wait_reply() {
        let (_d, e) = env(true);
        let sbox = e.sbox.clone();
        let h = std::thread::spawn(move || {
            for _ in 0..100 {
                if let Some(r) = sbox.take_line_requests().unwrap().pop() {
                    assert_eq!(r.action, LineAction::Open);
                    sbox.put_line_reply(&LineReply {
                        id: r.id,
                        ok: true,
                        text: "内線 21".into(),
                    })
                    .unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("依頼が来ない");
        });
        assert_eq!(call(&e, "host_line_open").unwrap(), "内線 21");
        h.join().unwrap();
        let err = call_with_timeout(&e, "host_line_close", Duration::from_millis(300)).unwrap_err();
        assert!(err.to_string().contains("返事がありません"));
    }
}
