//! 受け取り箱のディレクトリの読み書き（設計書 4.2・4.3）。
//!
//! 書き手は一時ファイル（`.tmp`）に書いてから名前を変え、読み手は `.json` だけを読む。
//! これで書きかけのファイルを読まない。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::message::Message;
use crate::status::Status;

/// 1つのセッションの受け取り箱（`<…>/<セッション名>/`）。
#[derive(Debug, Clone)]
pub struct SessionBox {
    root: PathBuf,
}

impl SessionBox {
    pub fn new(root: impl Into<PathBuf>) -> SessionBox {
        SessionBox { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn inbox(&self) -> PathBuf {
        self.root.join("inbox")
    }

    pub fn outbox(&self) -> PathBuf {
        self.root.join("outbox")
    }

    /// 読み終えたメッセージの置き場所。
    pub fn read_dir(&self) -> PathBuf {
        self.root.join("inbox").join("read")
    }

    pub fn status_path(&self) -> PathBuf {
        self.root.join("status.json")
    }

    pub fn board_path(&self) -> PathBuf {
        self.root.join("board.json")
    }

    /// inbox・outbox・読み終えた置き場所を作る。
    pub fn create(&self) -> Result<()> {
        for d in [self.inbox(), self.outbox(), self.read_dir()] {
            fs::create_dir_all(&d).with_context(|| format!("{} を作れない", d.display()))?;
        }
        Ok(())
    }

    pub fn put_inbox(&self, m: &Message) -> Result<PathBuf> {
        write_message(&self.inbox(), m)
    }

    pub fn put_outbox(&self, m: &Message) -> Result<PathBuf> {
        write_message(&self.outbox(), m)
    }

    pub fn list_inbox(&self) -> Result<Vec<(PathBuf, Message)>> {
        list_messages(&self.inbox())
    }

    pub fn list_outbox(&self) -> Result<Vec<(PathBuf, Message)>> {
        list_messages(&self.outbox())
    }

    /// inbox を読み、読んだものを `inbox/read/` へ移す。
    pub fn take_inbox(&self) -> Result<Vec<Message>> {
        let items = self.list_inbox()?;
        fs::create_dir_all(self.read_dir())?;
        let mut out = Vec::with_capacity(items.len());
        for (path, m) in items {
            let dest = self.read_dir().join(path.file_name().unwrap());
            fs::rename(&path, &dest).with_context(|| format!("{} を移せない", path.display()))?;
            out.push(m);
        }
        Ok(out)
    }

    pub fn read_status(&self) -> Result<Option<Status>> {
        read_json_opt(&self.status_path())
    }

    pub fn write_status(&self, s: &Status) -> Result<()> {
        write_json_atomic(&self.status_path(), s)
    }
}

/// メッセージを `<dir>/<id>.json` に書く（一時ファイルに書いてから名前を変える）。
pub fn write_message(dir: &Path, m: &Message) -> Result<PathBuf> {
    fs::create_dir_all(dir).with_context(|| format!("{} を作れない", dir.display()))?;
    let path = dir.join(format!("{}.json", m.id));
    write_json_atomic(&path, m)?;
    Ok(path)
}

/// `<dir>` の `.json` を、番号（＝時刻）の順に読む。壊れたファイルは飛ばさずにエラーにせず、
/// 拡張子を `.bad` に変えて残す（配達係が同じファイルで止まり続けないように）。
pub fn list_messages(dir: &Path) -> Result<Vec<(PathBuf, Message)>> {
    let mut paths: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e).with_context(|| format!("{} を読めない", dir.display())),
    };
    paths.sort();
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let text = match fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("{} を読めない", p.display())),
        };
        match serde_json::from_str::<Message>(&text) {
            Ok(m) => out.push((p, m)),
            Err(_) => {
                let _ = fs::rename(&p, p.with_extension("bad"));
            }
        }
    }
    Ok(out)
}

pub fn write_json_atomic<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", ulid::Ulid::new()));
    let text = serde_json::to_string_pretty(value)?;
    fs::write(&tmp, text).with_context(|| format!("{} に書けない", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("{} に置けない", path.display()))?;
    Ok(())
}

pub fn read_json_opt<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read_to_string(path) {
        Ok(t) => {
            Ok(Some(serde_json::from_str(&t).with_context(|| {
                format!("{} を読めない", path.display())
            })?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("{} を読めない", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::State;

    #[test]
    fn outbox_inbox_and_take() {
        let dir = tempfile::tempdir().unwrap();
        let b = SessionBox::new(dir.path().join("worker-1"));
        b.create().unwrap();
        let m1 = Message::message("worker-1", "manager", "a", None);
        let m2 = Message::message("worker-1", "manager", "b", Some(2));
        b.put_outbox(&m1).unwrap();
        b.put_outbox(&m2).unwrap();
        let got: Vec<_> = b.list_outbox().unwrap().into_iter().map(|x| x.1).collect();
        assert_eq!(got, vec![m1.clone(), m2.clone()]);

        b.put_inbox(&m1).unwrap();
        assert_eq!(b.take_inbox().unwrap(), vec![m1]);
        assert!(b.list_inbox().unwrap().is_empty());
    }

    #[test]
    fn ignores_tmp_and_quarantines_bad() {
        let dir = tempfile::tempdir().unwrap();
        let b = SessionBox::new(dir.path());
        b.create().unwrap();
        fs::write(b.outbox().join("x.json.tmp"), "{").unwrap();
        fs::write(b.outbox().join("y.json"), "{broken").unwrap();
        assert!(b.list_outbox().unwrap().is_empty());
        assert!(b.outbox().join("y.bad").exists());
    }

    #[test]
    fn status_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let b = SessionBox::new(dir.path());
        assert!(b.read_status().unwrap().is_none());
        b.write_status(&Status::now(State::Waiting, Some("承認".into())))
            .unwrap();
        assert_eq!(b.read_status().unwrap().unwrap().state, State::Waiting);
    }
}
