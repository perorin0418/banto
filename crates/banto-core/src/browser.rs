//! ブラウザーの中継（設計書 4.12）。
//!
//! ワーカーはホストの Chrome を直接触らない。ブラウザーの道具（banto-agent）が受け取り箱の `browser/` に
//! 依頼を置き、管理アプリがホストの Chrome を操作して、返事を同じところに置く。
//! 開いてよいサイトは、作業種別ごとに人が決める（規則ファイルの `browser_sites`）。

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::mailbox::{SessionBox, read_json_opt, write_json_atomic};

/// ブラウザーの操作。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BrowserOp {
    /// ページを開く（開いてよいサイトだけ）。
    Open { url: String },
    /// 今のページの中身（文字と、押せるもの・入力できるものに番号を付けた一覧）。
    Snapshot,
    /// 番号の要素を押す。
    Click {
        #[serde(rename = "ref")]
        reference: u32,
    },
    /// 番号の入力欄に文字を入れる（パスワードの欄には入れない）。submit なら最後に Enter を押す。
    Type {
        #[serde(rename = "ref")]
        reference: u32,
        text: String,
        #[serde(default)]
        submit: bool,
    },
    /// キーを押す（Enter・Tab・Escape・ArrowDown など）。
    Press { key: String },
    /// 待つ（秒。上限あり）。
    Wait { seconds: f64 },
    /// 前のページに戻る。
    Back,
    /// スクリーンショットを撮る（受け取り箱の browser/ に PNG で置く）。
    Screenshot,
    /// 人に任せる（ログイン・確認の画面など）。カードを「あなた待ち」にし、済んだら受け取り箱に知らせが届く。
    Handoff { reason: String },
}

impl BrowserOp {
    /// 記録に残す短い説明（入力した文字は残さない）。
    pub fn describe(&self) -> String {
        match self {
            BrowserOp::Open { url } => format!("{url} を開く"),
            BrowserOp::Snapshot => "ページを読む".into(),
            BrowserOp::Click { reference } => format!("[{reference}] を押す"),
            BrowserOp::Type {
                reference,
                text,
                submit,
            } => format!(
                "[{reference}] に {} 文字を入れる{}",
                text.chars().count(),
                if *submit { "（Enter）" } else { "" }
            ),
            BrowserOp::Press { key } => format!("{key} を押す"),
            BrowserOp::Wait { seconds } => format!("{seconds} 秒待つ"),
            BrowserOp::Back => "前のページに戻る".into(),
            BrowserOp::Screenshot => "スクリーンショットを撮る".into(),
            BrowserOp::Handoff { reason } => format!("人に任せる: {reason}"),
        }
    }
}

/// 依頼。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserRequest {
    pub id: String,
    #[serde(flatten)]
    pub op: BrowserOp,
}

/// 返事。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserReply {
    pub id: String,
    pub ok: bool,
    pub text: String,
}

impl SessionBox {
    /// ブラウザーの依頼と返事、スクリーンショットの置き場所。
    pub fn browser_dir(&self) -> PathBuf {
        self.root().join("browser")
    }

    pub fn put_browser_request(&self, r: &BrowserRequest) -> Result<()> {
        let d = self.browser_dir();
        fs::create_dir_all(&d).with_context(|| format!("{} を作れない", d.display()))?;
        write_json_atomic(&d.join(format!("req-{}.json", r.id)), r)
    }

    /// 届いている依頼（古い順）。読めないものは .bad にして飛ばす。
    pub fn list_browser_requests(&self) -> Result<Vec<(PathBuf, BrowserRequest)>> {
        let d = self.browser_dir();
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
            match read_json_opt::<BrowserRequest>(&p) {
                Ok(Some(r)) => out.push((p, r)),
                Ok(None) => {}
                Err(_) => {
                    let _ = fs::rename(&p, p.with_extension("bad"));
                }
            }
        }
        Ok(out)
    }

    pub fn put_browser_reply(&self, r: &BrowserReply) -> Result<()> {
        let d = self.browser_dir();
        fs::create_dir_all(&d)?;
        write_json_atomic(&d.join(format!("res-{}.json", r.id)), r)
    }

    /// 返事があれば受け取って消す。
    pub fn take_browser_reply(&self, id: &str) -> Result<Option<BrowserReply>> {
        let p = self.browser_dir().join(format!("res-{id}.json"));
        let r = read_json_opt::<BrowserReply>(&p)?;
        if r.is_some() {
            let _ = fs::remove_file(&p);
        }
        Ok(r)
    }

    /// スクリーンショットの置き場所（ホストの側）。
    pub fn screenshot_path(&self, id: &str) -> PathBuf {
        self.browser_dir().join(format!("shot-{id}.png"))
    }
}

/// 開いてよいサイトか。`sites` の1つと同じホストか、そのサブドメインなら開いてよい。http と https だけ。
pub fn site_allowed(url: &str, sites: &[String]) -> bool {
    let Some(host) = url_host(url) else {
        return false;
    };
    sites.iter().any(|s| {
        let s = normalize_site(s);
        !s.is_empty() && (host == s || host.ends_with(&format!(".{s}")))
    })
}

/// URL のホスト（小文字）。http・https でなければ None。
pub fn url_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = if host.starts_with('[') {
        host.split(']').next()?.trim_start_matches('[')
    } else {
        host.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// 人が書いたサイトを、比べられる形にする（URL を書いても、ホストだけを取る）。
pub fn normalize_site(s: &str) -> String {
    let s = s.trim();
    let s = url_host(s).unwrap_or_else(|| {
        s.trim_start_matches("*.")
            .split(['/', ':'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    });
    s.trim_start_matches("*.").trim_end_matches('.').to_string()
}

/// コンテナの中から見たスクリーンショットの場所（/banto/<名前>/browser/shot-<id>.png）。
pub fn screenshot_in_container(name: &str, id: &str) -> String {
    format!("/banto/{name}/browser/shot-{id}.png")
}

/// 受け取り箱の browser/ を片付ける（セッションが終わったとき）。
pub fn clear_browser_dir(sbox: &SessionBox) {
    let _ = fs::remove_dir_all(sbox.browser_dir());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites() {
        let s = vec![
            "gcas.cloud.go.jp".to_string(),
            "https://Example.com/x".into(),
        ];
        assert!(site_allowed("https://gcas.cloud.go.jp/news", &s));
        assert!(site_allowed("https://help.gcas.cloud.go.jp/", &s));
        assert!(site_allowed("http://example.com:8080/a?b", &s));
        assert!(!site_allowed("https://evilgcas.cloud.go.jp/", &s));
        assert!(!site_allowed("https://gcas.cloud.go.jp.evil.com/", &s));
        assert!(!site_allowed("file:///etc/passwd", &s));
        assert!(!site_allowed("javascript:alert(1)", &s));
        assert!(!site_allowed("https://user@evil.com/", &s));
        assert!(!site_allowed("https://gcas.cloud.go.jp/", &[]));
        assert_eq!(normalize_site("*.Go.JP/"), "go.jp");
        assert_eq!(url_host("https://a.b@c.d:1/x"), Some("c.d".into()));
    }

    #[test]
    fn request_reply_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let b = SessionBox::new(d.path().join("worker-1"));
        let r = BrowserRequest {
            id: "01".into(),
            op: BrowserOp::Type {
                reference: 3,
                text: "abc".into(),
                submit: true,
            },
        };
        b.put_browser_request(&r).unwrap();
        let text = fs::read_to_string(b.browser_dir().join("req-01.json")).unwrap();
        assert!(text.contains(r#""op": "type""#) && text.contains(r#""ref": 3"#));
        let got = b.list_browser_requests().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, r);
        assert!(b.take_browser_reply("01").unwrap().is_none());
        b.put_browser_reply(&BrowserReply {
            id: "01".into(),
            ok: true,
            text: "入れた".into(),
        })
        .unwrap();
        assert_eq!(b.take_browser_reply("01").unwrap().unwrap().text, "入れた");
        assert!(b.take_browser_reply("01").unwrap().is_none());
        assert_eq!(r.op.describe(), "[3] に 3 文字を入れる（Enter）");
    }
}
