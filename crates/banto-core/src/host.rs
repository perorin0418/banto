//! ホストの内線（naisen）（設計書 4.14）。
//!
//! ワーカーは koya のコンテナの中で動き、ホスト（banto が動いている PC）は触れない。ホストでの作業が要るときは、
//! [naisen](https://github.com/perorin0418/naisen) を使う。ワーカーの道具が受け取り箱の `host/` に「内線を開いて」と依頼を置き、
//! 管理アプリがホストで自動で取る内線（`naisen --auto --number N`）を起動して、番号を返す。
//! ワーカーはコンテナの中から `naisen call N` でかけ、`naisen run`・`send`・`get` でホストを操作する。
//! 使ってよいかは、作業種別ごとに人が決める（規則ファイルの `host_exec`）。

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::mailbox::{SessionBox, read_json_opt, write_json_atomic};

/// ワーカーに割り当てる内線の番号（naisen の番号 N は TCP の 7650+N で待つ）。
/// 人が手で使う小さい番号とぶつからないよう、21 から使う。
pub const LINE_NUMBERS: std::ops::RangeInclusive<u16> = 21..=49;

/// naisen の番号の待ち受けポート。
pub fn line_port(number: u16) -> u16 {
    7650 + number
}

/// 依頼。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineAction {
    /// 内線を開く（もう開いていれば、その番号を返す）
    Open,
    /// 内線を閉じる
    Close,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineRequest {
    pub id: String,
    pub action: LineAction,
}

/// 返事。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineReply {
    pub id: String,
    pub ok: bool,
    pub text: String,
}

impl SessionBox {
    /// 内線の依頼と返事の置き場所。
    pub fn host_dir(&self) -> PathBuf {
        self.root().join("host")
    }

    pub fn put_line_request(&self, r: &LineRequest) -> Result<()> {
        let d = self.host_dir();
        fs::create_dir_all(&d).with_context(|| format!("{} を作れない", d.display()))?;
        write_json_atomic(&d.join(format!("req-{}.json", r.id)), r)
    }

    /// 届いている依頼（古い順）。受け取ったものは消す。読めないものは .bad にして飛ばす。
    pub fn take_line_requests(&self) -> Result<Vec<LineRequest>> {
        let d = self.host_dir();
        let mut paths: Vec<PathBuf> = match fs::read_dir(&d) {
            Ok(rd) => rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name().is_some_and(|n| {
                        let n = n.to_string_lossy();
                        n.starts_with("req-") && n.ends_with(".json")
                    })
                })
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e).with_context(|| format!("{} を読めない", d.display())),
        };
        paths.sort();
        let mut out = Vec::new();
        for p in paths {
            match read_json_opt::<LineRequest>(&p) {
                Ok(Some(r)) => {
                    let _ = fs::remove_file(&p);
                    out.push(r);
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = fs::rename(&p, p.with_extension("bad"));
                }
            }
        }
        Ok(out)
    }

    pub fn put_line_reply(&self, r: &LineReply) -> Result<()> {
        let d = self.host_dir();
        fs::create_dir_all(&d)?;
        write_json_atomic(&d.join(format!("res-{}.json", r.id)), r)
    }

    /// 返事があれば受け取って消す。
    pub fn take_line_reply(&self, id: &str) -> Result<Option<LineReply>> {
        let p = self.host_dir().join(format!("res-{id}.json"));
        let r = read_json_opt::<LineReply>(&p)?;
        if r.is_some() {
            let _ = fs::remove_file(&p);
        }
        Ok(r)
    }
}

/// 受け取り箱の host/ を片付ける（セッションが始まるとき）。
pub fn clear_host_dir(sbox: &SessionBox) {
    let _ = fs::remove_dir_all(sbox.host_dir());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_and_reply() {
        let d = tempfile::tempdir().unwrap();
        let sbox = SessionBox::new(d.path().join("worker-1"));
        sbox.create().unwrap();
        sbox.put_line_request(&LineRequest {
            id: "1".into(),
            action: LineAction::Open,
        })
        .unwrap();
        let reqs = sbox.take_line_requests().unwrap();
        assert_eq!(
            reqs,
            vec![LineRequest {
                id: "1".into(),
                action: LineAction::Open
            }]
        );
        assert!(sbox.take_line_requests().unwrap().is_empty());
        sbox.put_line_reply(&LineReply {
            id: "1".into(),
            ok: true,
            text: "21".into(),
        })
        .unwrap();
        assert_eq!(sbox.take_line_reply("1").unwrap().unwrap().text, "21");
        assert!(sbox.take_line_reply("1").unwrap().is_none());
        clear_host_dir(&sbox);
        assert!(!sbox.host_dir().exists());
        assert_eq!(line_port(21), 7671);
    }
}
