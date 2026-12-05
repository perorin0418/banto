//! 自動アップデート（設計書 4.11）。
//!
//! GitHub の最新リリースを見て、今の版より新しければ zip を取り、リリースの SHA256SUMS で確かめてから、
//! exe の隣の `.update/` に展開しておく（準備）。人が「再起動して更新」を押すか、次にアプリを起動したときに、
//! 動いている exe を `banto.exe.old` に名前を変えて新しい exe と入れ替え、起動し直す（Windows では動いている exe の名前は変えられる）。
//!
//! インストーラーを使わない exe の配布なので、Tauri の updater（インストーラーと署名の鍵が前提）は使わない。

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// リリースを見るリポジトリ。
pub const REPO: &str = "perorin0418/banto";
/// リリースに添える zip と、そのハッシュの一覧の名前。
const ASSET: &str = "banto-windows-x64.zip";
const SUMS: &str = "SHA256SUMS";
/// zip の中のフォルダー名と、取り出すファイル。
/// zip には、v0.4.1 までの自動アップデートのため、banto-agent と同じ中身を前の名前（banto-mailbox）でも入れている。
const ZIP_DIR: &str = "banto-windows-x64";
const FILES: [&str; 2] = ["banto.exe", "banto-agent"];
/// 準備したものを置くフォルダー（exe の隣）。
const STAGE_DIR: &str = ".update";
/// ダウンロードの大きさの上限。
const MAX_DOWNLOAD: u64 = 200 * 1024 * 1024;

/// 画面に出す、更新の状態。
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct UpdateState {
    /// 今の版
    pub current: String,
    /// 見つけた最新の版（v を除く）
    pub latest: Option<String>,
    /// idle・checking・up_to_date・downloading・ready・error・unsupported
    pub status: String,
    pub message: Option<String>,
    /// リリースのページ
    pub url: Option<String>,
    /// 入れ替えができるか（Windows の banto.exe として動いているときだけ）
    pub can_apply: bool,
    /// 最後に確かめた時刻
    pub checked_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    html_url: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

pub struct Updater {
    current: String,
    feed: String,
    exe: Option<PathBuf>,
    state: Mutex<UpdateState>,
}

impl Updater {
    /// `current` は今の版。リリースの一覧は、環境変数 BANTO_UPDATE_FEED（試験用。file:// も可）か GitHub の API。
    pub fn new(current: &str) -> Updater {
        let feed = std::env::var("BANTO_UPDATE_FEED")
            .unwrap_or_else(|_| format!("https://api.github.com/repos/{REPO}/releases/latest"));
        let exe = std::env::current_exe().ok();
        let can_apply = cfg!(windows)
            && exe
                .as_deref()
                .and_then(|e| e.file_name())
                .is_some_and(|n| n.eq_ignore_ascii_case("banto.exe"));
        Updater {
            current: current.to_string(),
            feed,
            exe,
            state: Mutex::new(UpdateState {
                current: current.to_string(),
                status: if can_apply { "idle" } else { "unsupported" }.into(),
                can_apply,
                ..Default::default()
            }),
        }
    }

    pub fn state(&self) -> UpdateState {
        self.state.lock().unwrap().clone()
    }

    fn set(&self, f: impl FnOnce(&mut UpdateState)) {
        f(&mut self.state.lock().unwrap());
    }

    fn exe_dir(&self) -> Option<PathBuf> {
        self.exe
            .as_ref()
            .and_then(|e| e.parent().map(Path::to_path_buf))
    }

    /// 起動したときに呼ぶ。前の更新で残った古い exe を消し、準備済みの更新があれば入れ替えて true を返す（呼んだ側が起動し直す）。
    pub fn on_start(&self) -> Result<bool> {
        let Some(dir) = self.exe_dir() else {
            return Ok(false);
        };
        let _ = std::fs::remove_file(dir.join("banto.exe.old"));
        if !self.state().can_apply {
            return Ok(false);
        }
        match staged_version(&dir.join(STAGE_DIR)) {
            Some(v) if newer(&v, &self.current) => {
                self.apply()?;
                Ok(true)
            }
            Some(_) => {
                // 古い準備は消す
                let _ = std::fs::remove_dir_all(dir.join(STAGE_DIR));
                Ok(false)
            }
            None => Ok(false),
        }
    }

    /// 最新のリリースを確かめ、新しければダウンロードして準備する。準備ができたら true。
    pub fn check_and_prepare(&self) -> Result<bool> {
        self.set(|s| {
            s.status = "checking".into();
            s.message = None;
        });
        let res = self.check_and_prepare_inner();
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        match &res {
            Ok(_) => self.set(|s| s.checked_at = Some(now)),
            Err(e) => {
                let msg = format!("{e:#}");
                self.set(|s| {
                    s.status = "error".into();
                    s.message = Some(msg);
                    s.checked_at = Some(now);
                });
            }
        }
        res
    }

    fn check_and_prepare_inner(&self) -> Result<bool> {
        let release: Release = serde_json::from_slice(&fetch(&self.feed, 1024 * 1024)?)
            .context("リリースの情報を読めない")?;
        if release.draft || release.prerelease {
            self.set(|s| s.status = "up_to_date".into());
            return Ok(false);
        }
        let latest = release.tag_name.trim_start_matches('v').to_string();
        self.set(|s| {
            s.latest = Some(latest.clone());
            s.url = release.html_url.clone();
        });
        if !newer(&latest, &self.current) {
            self.set(|s| s.status = "up_to_date".into());
            return Ok(false);
        }
        if !self.state().can_apply {
            // 入れ替えはできないが、新しい版があることは知らせる
            self.set(|s| s.status = "unsupported".into());
            return Ok(false);
        }
        let dir = self.exe_dir().context("exe の場所が分からない")?;
        let stage = dir.join(STAGE_DIR);
        if staged_version(&stage).as_deref() == Some(latest.as_str()) {
            self.set(|s| s.status = "ready".into());
            return Ok(true);
        }
        self.set(|s| s.status = "downloading".into());
        let url_of = |name: &str| {
            release
                .assets
                .iter()
                .find(|a| a.name == name)
                .map(|a| a.browser_download_url.clone())
                .with_context(|| format!("リリース {} に {name} が無い", release.tag_name))
        };
        let sums = String::from_utf8(fetch(&url_of(SUMS)?, 1024 * 1024)?)?;
        let zip = fetch(&url_of(ASSET)?, MAX_DOWNLOAD)?;
        verify(&zip, &sums, ASSET)?;
        stage_zip(&zip, &stage, &latest)?;
        self.set(|s| s.status = "ready".into());
        Ok(true)
    }

    /// 準備した更新を入れ替える。呼んだ側が新しい exe を起動し、このアプリを終える。
    pub fn apply(&self) -> Result<PathBuf> {
        if !self.state().can_apply {
            bail!("この環境では入れ替えられない（Windows の banto.exe だけ）");
        }
        let exe = self.exe.clone().context("exe の場所が分からない")?;
        let dir = exe
            .parent()
            .context("exe のフォルダーが分からない")?
            .to_path_buf();
        let stage = dir.join(STAGE_DIR);
        if staged_version(&stage).is_none() {
            bail!("準備した更新が無い");
        }
        // 動いている exe は消せないが、名前は変えられる
        let old = dir.join("banto.exe.old");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&exe, &old).context("今の exe の名前を変えられない")?;
        if let Err(e) = std::fs::rename(stage.join("banto.exe"), &exe) {
            let _ = std::fs::rename(&old, &exe);
            return Err(e).context("新しい exe を置けない");
        }
        // banto-agent は動いていないので、そのまま置き換える
        std::fs::copy(stage.join("banto-agent"), dir.join("banto-agent"))
            .context("新しい banto-agent を置けない")?;
        // 前の名前のもの（v0.4.1 まで）は、もう使わない
        let _ = std::fs::remove_file(dir.join("banto-mailbox"));
        let _ = std::fs::remove_dir_all(&stage);
        Ok(exe)
    }
}

/// 版を比べる（a が b より新しいか）。数字を . で区切って比べる。
pub fn newer(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.trim_start_matches('v')
            .split(['.', '-', '+'])
            .take(3)
            .map(|x| x.parse().unwrap_or(0))
            .collect()
    }
    let (mut a, mut b) = (parts(a), parts(b));
    a.resize(3, 0);
    b.resize(3, 0);
    a > b
}

/// HTTPS（または試験用の file://）から取る。
fn fetch(url: &str, limit: u64) -> Result<Vec<u8>> {
    if let Some(p) = url.strip_prefix("file://") {
        let p = p.trim_start_matches('/');
        let p = if cfg!(windows) {
            p.to_string()
        } else {
            format!("/{p}")
        };
        return std::fs::read(&p).with_context(|| format!("{p} を読めない"));
    }
    if !url.starts_with("https://") {
        bail!("https でない場所からは取らない: {url}");
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .into();
    let mut res = agent
        .get(url)
        .header("User-Agent", "banto-updater")
        .header(
            "Accept",
            "application/vnd.github+json, application/octet-stream",
        )
        .call()
        .with_context(|| format!("{url} を取れない"))?;
    let body = res
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .with_context(|| format!("{url} を読めない"))?;
    Ok(body)
}

/// SHA256SUMS（「<ハッシュ>  <ファイル名>」の行）と照らす。
fn verify(data: &[u8], sums: &str, name: &str) -> Result<()> {
    let want = sums
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?, it.next()?.trim_start_matches('*')))
        })
        .find(|(_, n)| *n == name)
        .map(|(h, _)| h.to_ascii_lowercase())
        .with_context(|| format!("SHA256SUMS に {name} が無い"))?;
    let got: String = Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != want {
        bail!("{name} のハッシュが合わない（壊れているか、すり替えられている）");
    }
    Ok(())
}

/// zip から決まったファイルだけを取り出して、準備のフォルダーに置く。最後に版を書く（これが準備できた印）。
fn stage_zip(zip: &[u8], stage: &Path, version: &str) -> Result<()> {
    let _ = std::fs::remove_dir_all(stage);
    std::fs::create_dir_all(stage)?;
    let mut archive = zip::ZipArchive::new(Cursor::new(zip)).context("zip を開けない")?;
    for f in FILES {
        let mut entry = archive
            .by_name(&format!("{ZIP_DIR}/{f}"))
            .with_context(|| format!("zip に {f} が無い"))?;
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        std::fs::write(stage.join(f), buf)?;
    }
    std::fs::write(stage.join("version"), version)?;
    Ok(())
}

/// 準備済みの版（準備ができていなければ None）。
fn staged_version(stage: &Path) -> Option<String> {
    let v = std::fs::read_to_string(stage.join("version")).ok()?;
    FILES
        .iter()
        .all(|f| stage.join(f).is_file())
        .then(|| v.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_zip() -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let opt = zip::write::SimpleFileOptions::default();
            for f in FILES {
                z.start_file(format!("{ZIP_DIR}/{f}"), opt).unwrap();
                z.write_all(f.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn versions() {
        assert!(newer("0.2.0", "0.1.0"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("1.0", "0.9.9"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
    }

    #[test]
    fn verify_and_stage() {
        let zip = make_zip();
        let hash: String = Sha256::digest(&zip)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        verify(&zip, &format!("{hash}  {ASSET}\n"), ASSET).unwrap();
        assert!(verify(&zip, &format!("{}  {ASSET}\n", "0".repeat(64)), ASSET).is_err());
        assert!(verify(&zip, "", ASSET).is_err());
        let d = tempfile::tempdir().unwrap();
        let stage = d.path().join(STAGE_DIR);
        assert_eq!(staged_version(&stage), None);
        stage_zip(&zip, &stage, "0.2.0").unwrap();
        assert_eq!(staged_version(&stage).as_deref(), Some("0.2.0"));
        assert_eq!(
            std::fs::read(stage.join("banto.exe")).unwrap(),
            b"banto.exe"
        );
    }

    #[test]
    fn check_from_file_feed() {
        let d = tempfile::tempdir().unwrap();
        let zip = make_zip();
        let hash: String = Sha256::digest(&zip)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        std::fs::write(d.path().join(ASSET), &zip).unwrap();
        std::fs::write(d.path().join(SUMS), format!("{hash}  {ASSET}\n")).unwrap();
        let url = |n: &str| format!("file://{}", d.path().join(n).display());
        let feed = serde_json::json!({
            "tag_name": "v9.0.0", "html_url": "https://example.invalid/r",
            "assets": [
                { "name": ASSET, "browser_download_url": url(ASSET) },
                { "name": SUMS, "browser_download_url": url(SUMS) }
            ]
        });
        std::fs::write(d.path().join("feed.json"), feed.to_string()).unwrap();
        let mut u = Updater::new("0.2.0");
        u.feed = url("feed.json");
        // 開発環境（Linux）では入れ替えはできないが、新しい版があることは分かる
        assert!(!u.check_and_prepare().unwrap());
        let s = u.state();
        assert_eq!(s.latest.as_deref(), Some("9.0.0"));
        assert_eq!(s.status, "unsupported");
        assert!(u.apply().is_err());
    }
}
