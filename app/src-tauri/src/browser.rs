//! ホストのブラウザー（Chrome）を、ワーカーの代わりに操作する（設計書 4.12）。
//!
//! - 作業種別ごとに banto 専用のプロファイル（`<データ>/browser/<ハッシュ>`）で Chrome を起動し、画面に出す。
//!   ログインなど人の操作は、その画面で人がする。いつものプロファイルは使わない（cookie を混ぜないため）。
//! - 操作は Chrome DevTools Protocol（CDP）で行う。CDP のポートは 127.0.0.1 で、Chrome が選んだ空きポート。外には開けない。
//! - 開いてよいサイトでないページは、読むことも操作することもしない。
//! - ワーカーごとに1つのタブを使う。ワーカーが終わったらタブを閉じる（Chrome とログインの状態は残す）。

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use banto_core::browser::{BrowserOp, site_allowed, url_host};
use base64::Engine;
use serde_json::{Value, json};
use tungstenite::{Message as WsMessage, WebSocket};

/// ブラウザーを操作するもの（テストでは偽物に差し替える）。
pub trait BrowserHost: Send + Sync {
    /// 操作する。`profile` は Chrome のプロファイルのフォルダー、`tab` はタブの名前（ワーカーの名前）、
    /// `shot` はスクリーンショットを置く場所（ホストの側と、ワーカーから見た場所）。返す文字はワーカーに渡る。
    fn run(
        &self,
        profile: &Path,
        tab: &str,
        op: &BrowserOp,
        sites: &[String],
        shot: (&Path, &str),
    ) -> Result<String>;
    /// タブを前に出す（人に操作してもらうとき）。
    fn front(&self, profile: &Path, tab: &str) -> Result<()>;
    /// タブを閉じる（ワーカーが終わったとき）。
    fn close_tab(&self, profile: &Path, tab: &str);
}

/// ブラウザーを使えないとき（Chrome が無いなど）。
pub struct NoBrowser;

impl BrowserHost for NoBrowser {
    fn run(
        &self,
        _: &Path,
        _: &str,
        _: &BrowserOp,
        _: &[String],
        _: (&Path, &str),
    ) -> Result<String> {
        bail!("ホストでブラウザーを使えません")
    }
    fn front(&self, _: &Path, _: &str) -> Result<()> {
        Ok(())
    }
    fn close_tab(&self, _: &Path, _: &str) {}
}

/// 待つ長さの上限。
const MAX_WAIT: f64 = 30.0;
/// ページの読み込みを待つ長さ。
const LOAD_TIMEOUT: Duration = Duration::from_secs(25);
/// CDP の1回の呼び出しを待つ長さ。
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// つながらなくなった（Chrome が閉じられた・タブが閉じられた）。開き直して、もう一度だけ試す。
#[derive(Debug)]
struct Gone(String);
impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for Gone {}

/// CDP の接続（ブラウザー全体。タブへはセッションの番号で送る）。
struct Cdp {
    ws: WebSocket<TcpStream>,
    next: u64,
}

impl Cdp {
    fn connect(port: u16) -> Result<Cdp> {
        let text = ureq::get(&format!("http://127.0.0.1:{port}/json/version"))
            .call()
            .context("Chrome の CDP に問い合わせられない")?
            .body_mut()
            .read_to_string()?;
        let version: Value = serde_json::from_str(&text)?;
        let url = version["webSocketDebuggerUrl"]
            .as_str()
            .context("Chrome が CDP の接続先を返さない")?
            .to_string();
        let stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(CALL_TIMEOUT))?;
        stream.set_nodelay(true)?;
        let (ws, _) = tungstenite::client(url.as_str(), stream)
            .map_err(|e| anyhow!("CDP につなげない: {e}"))?;
        Ok(Cdp { ws, next: 1 })
    }

    /// 命令を送って、その答えを待つ（途中の知らせは読み捨てる）。
    fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let id = self.next;
        self.next += 1;
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        self.ws
            .send(WsMessage::text(msg.to_string()))
            .map_err(|e| Gone(format!("Chrome との接続が切れた: {e}")))?;
        let t0 = Instant::now();
        loop {
            let m = match self.ws.read() {
                Ok(m) => m,
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    bail!("Chrome が {method} に答えない");
                }
                Err(e) => return Err(Gone(format!("Chrome との接続が切れた: {e}")).into()),
            };
            let WsMessage::Text(t) = m else { continue };
            let v: Value = serde_json::from_str(t.as_str())?;
            if v["id"].as_u64() == Some(id) {
                if let Some(err) = v.get("error") {
                    let text = err["message"].as_str().unwrap_or("").to_string();
                    // タブが閉じられた
                    if text.contains("No session") || text.contains("No target") {
                        return Err(Gone(text).into());
                    }
                    bail!("{method} に失敗した: {text}");
                }
                return Ok(v["result"].clone());
            }
            if t0.elapsed() > CALL_TIMEOUT {
                bail!("Chrome が {method} に答えない");
            }
        }
    }
}

struct Tab {
    target: String,
    session: String,
}

struct Instance {
    child: Child,
    cdp: Cdp,
    tabs: HashMap<String, Tab>,
}

/// ホストの Chrome。
pub struct Chrome {
    exe: Option<PathBuf>,
    instances: Mutex<HashMap<PathBuf, Arc<Mutex<Instance>>>>,
}

impl Chrome {
    pub fn new() -> Chrome {
        Chrome {
            exe: find_chrome(),
            instances: Mutex::new(HashMap::new()),
        }
    }

    /// プロファイルの Chrome（動いていなければ起動する）。
    fn instance(&self, profile: &Path) -> Result<Arc<Mutex<Instance>>> {
        let mut map = self.instances.lock().unwrap();
        if let Some(i) = map.get(profile) {
            let alive = i.lock().unwrap().child.try_wait().ok().flatten().is_none();
            if alive {
                return Ok(i.clone());
            }
            map.remove(profile);
        }
        let exe = self.exe.as_ref().context(
            "Chrome（または Edge）が見つかりません。環境変数 BANTO_CHROME で場所を指定できます",
        )?;
        let i = Arc::new(Mutex::new(launch(exe, profile)?));
        map.insert(profile.to_path_buf(), i.clone());
        Ok(i)
    }

    fn forget(&self, profile: &Path) {
        if let Some(i) = self.instances.lock().unwrap().remove(profile) {
            let _ = i.lock().unwrap().child.try_wait();
        }
    }

    fn run_once(
        &self,
        profile: &Path,
        tab: &str,
        op: &BrowserOp,
        sites: &[String],
        shot: (&Path, &str),
    ) -> Result<String> {
        let inst = self.instance(profile)?;
        let mut inst = inst.lock().unwrap();
        let session = tab_session(&mut inst, tab)?;
        let r = operate(&mut inst.cdp, &session, op, sites, shot);
        if let Err(e) = &r
            && e.downcast_ref::<Gone>().is_some()
        {
            inst.tabs.remove(tab);
        }
        r
    }
}

impl Default for Chrome {
    fn default() -> Self {
        Chrome::new()
    }
}

impl BrowserHost for Chrome {
    fn run(
        &self,
        profile: &Path,
        tab: &str,
        op: &BrowserOp,
        sites: &[String],
        shot: (&Path, &str),
    ) -> Result<String> {
        match self.run_once(profile, tab, op, sites, shot) {
            // Chrome かタブが閉じられていたら、開き直してもう一度だけ試す
            Err(e) if e.downcast_ref::<Gone>().is_some() => {
                self.forget(profile);
                self.run_once(profile, tab, op, sites, shot)
            }
            r => r,
        }
    }

    fn front(&self, profile: &Path, tab: &str) -> Result<()> {
        let inst = self.instance(profile)?;
        let mut inst = inst.lock().unwrap();
        let session = tab_session(&mut inst, tab)?;
        let target = inst.tabs[tab].target.clone();
        inst.cdp
            .call(None, "Target.activateTarget", json!({ "targetId": target }))?;
        inst.cdp
            .call(Some(&session), "Page.bringToFront", json!({}))?;
        Ok(())
    }

    fn close_tab(&self, profile: &Path, tab: &str) {
        let Some(inst) = self.instances.lock().unwrap().get(profile).cloned() else {
            return;
        };
        let mut inst = inst.lock().unwrap();
        if let Some(t) = inst.tabs.remove(tab) {
            let _ = inst
                .cdp
                .call(None, "Target.closeTarget", json!({ "targetId": t.target }));
        }
    }
}

/// Chrome を探す（BANTO_CHROME → Chrome → Edge）。
fn find_chrome() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("BANTO_CHROME") {
        return Some(PathBuf::from(p));
    }
    let mut c: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for (var, rel) in [
            ("ProgramFiles", r"Google\Chrome\Application\chrome.exe"),
            ("ProgramFiles(x86)", r"Google\Chrome\Application\chrome.exe"),
            ("LOCALAPPDATA", r"Google\Chrome\Application\chrome.exe"),
            (
                "ProgramFiles(x86)",
                r"Microsoft\Edge\Application\msedge.exe",
            ),
            ("ProgramFiles", r"Microsoft\Edge\Application\msedge.exe"),
        ] {
            if let Ok(base) = std::env::var(var) {
                c.push(Path::new(&base).join(rel));
            }
        }
    } else {
        for d in ["/usr/bin", "/usr/local/bin", "/opt/google/chrome"] {
            for n in [
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
                "chrome",
            ] {
                c.push(Path::new(d).join(n));
            }
        }
    }
    c.into_iter().find(|p| p.is_file())
}

/// 専用のプロファイルで Chrome を起動し、CDP につなぐ。
fn launch(exe: &Path, profile: &Path) -> Result<Instance> {
    std::fs::create_dir_all(profile)
        .with_context(|| format!("{} を作れない", profile.display()))?;
    let port_file = profile.join("DevToolsActivePort");
    let _ = std::fs::remove_file(&port_file);
    let mut child = Command::new(exe)
        .arg("--remote-debugging-port=0")
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("about:blank")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("{} を起動できない", exe.display()))?;
    // Chrome は選んだポートを DevToolsActivePort に書く
    let t0 = Instant::now();
    let port = loop {
        if let Some(p) = std::fs::read_to_string(&port_file)
            .ok()
            .and_then(|t| t.lines().next().and_then(|l| l.trim().parse::<u16>().ok()))
        {
            break p;
        }
        if let Ok(Some(st)) = child.try_wait() {
            bail!(
                "Chrome がすぐに終わった（{st}）。同じプロファイルの Chrome が、ほかで動いていないか確かめてください"
            );
        }
        if t0.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            bail!("Chrome が CDP のポートを開かない");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let cdp = Cdp::connect(port)?;
    Ok(Instance {
        child,
        cdp,
        tabs: HashMap::new(),
    })
}

/// ワーカーのタブ（無ければ作る）のセッションの番号。
fn tab_session(inst: &mut Instance, tab: &str) -> Result<String> {
    if let Some(t) = inst.tabs.get(tab) {
        return Ok(t.session.clone());
    }
    let r = inst
        .cdp
        .call(None, "Target.createTarget", json!({ "url": "about:blank" }))?;
    let target = r["targetId"]
        .as_str()
        .context("タブを作れない")?
        .to_string();
    let r = inst.cdp.call(
        None,
        "Target.attachToTarget",
        json!({ "targetId": target, "flatten": true }),
    )?;
    let session = r["sessionId"]
        .as_str()
        .context("タブにつなげない")?
        .to_string();
    inst.tabs.insert(
        tab.to_string(),
        Tab {
            target,
            session: session.clone(),
        },
    );
    Ok(session)
}

/// ページの中で式を評価して、値を返す。
fn eval(cdp: &mut Cdp, s: &str, expr: &str) -> Result<Value> {
    let r = cdp.call(
        Some(s),
        "Runtime.evaluate",
        json!({ "expression": expr, "returnByValue": true, "awaitPromise": true }),
    )?;
    if let Some(ex) = r.get("exceptionDetails") {
        bail!(
            "ページの中でエラー: {}",
            ex["exception"]["description"]
                .as_str()
                .or(ex["text"].as_str())
                .unwrap_or("")
        );
    }
    Ok(r["result"]["value"].clone())
}

fn current_url(cdp: &mut Cdp, s: &str) -> Result<String> {
    Ok(eval(cdp, s, "location.href")?
        .as_str()
        .unwrap_or("")
        .to_string())
}

/// 読み込みが終わるまで待つ。
fn wait_loaded(cdp: &mut Cdp, s: &str) -> Result<()> {
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_millis(300));
    while t0.elapsed() < LOAD_TIMEOUT {
        match eval(cdp, s, "document.readyState") {
            Ok(v) if v == "complete" => break,
            // 移り変わりの途中では評価に失敗することがある
            Ok(_) | Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}

/// 今のページが開いてよいサイトでなければ、エラーにする。
fn require_allowed(cdp: &mut Cdp, s: &str, sites: &[String]) -> Result<String> {
    let url = current_url(cdp, s)?;
    if url == "about:blank" {
        bail!("まだページを開いていません。browser_open で開いてください");
    }
    if !site_allowed(&url, sites) {
        bail!("{}", not_allowed_text(&url));
    }
    Ok(url)
}

fn not_allowed_text(url: &str) -> String {
    format!(
        "今のページ（{}）は、この作業種別で開いてよいサイトではないので、読むことも操作することもできません。ログインなどの画面なら browser_handoff で人に任せてください。開いてよいサイトを増やすのは主人だけです（manager に伝えてください）",
        url_host(url).unwrap_or_else(|| url.to_string())
    )
}

/// 操作のあとの、今のページの一言。
fn where_now(cdp: &mut Cdp, s: &str, sites: &[String]) -> String {
    match current_url(cdp, s) {
        Ok(u) if site_allowed(&u, sites) => format!("今のページ: {u}"),
        Ok(u) => not_allowed_text(&u),
        Err(_) => String::new(),
    }
}

fn operate(
    cdp: &mut Cdp,
    s: &str,
    op: &BrowserOp,
    sites: &[String],
    shot: (&Path, &str),
) -> Result<String> {
    match op {
        BrowserOp::Open { url } => {
            if !site_allowed(url, sites) {
                bail!(
                    "{} は、この作業種別で開いてよいサイトではありません（開いてよいのは: {}）。増やすのは主人だけです（manager に伝えてください）",
                    url,
                    sites.join("、")
                );
            }
            let r = cdp.call(Some(s), "Page.navigate", json!({ "url": url }))?;
            if let Some(e) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
                bail!("{url} を開けない: {e}");
            }
            wait_loaded(cdp, s)?;
            Ok(format!(
                "開きました。{}\nbrowser_snapshot で中身を読めます。",
                where_now(cdp, s, sites)
            ))
        }
        BrowserOp::Snapshot => {
            let url = require_allowed(cdp, s, sites)?;
            let title = eval(cdp, s, "document.title")?
                .as_str()
                .unwrap_or("")
                .to_string();
            let body = eval(cdp, s, SNAPSHOT_JS)?
                .as_str()
                .unwrap_or("")
                .to_string();
            Ok(format!("ページ: {title}\nURL: {url}\n\n{body}"))
        }
        BrowserOp::Click { reference } => {
            require_allowed(cdp, s, sites)?;
            let p = eval(cdp, s, &locate_js(*reference))?;
            let (Some(x), Some(y)) = (p["x"].as_f64(), p["y"].as_f64()) else {
                bail!(
                    "[{reference}] が見つかりません。ページが変わったかもしれないので、browser_snapshot で読み直してください"
                );
            };
            for t in ["mouseMoved", "mousePressed", "mouseReleased"] {
                cdp.call(
                    Some(s),
                    "Input.dispatchMouseEvent",
                    json!({ "type": t, "x": x, "y": y, "button": "left", "clickCount": 1 }),
                )?;
            }
            wait_loaded(cdp, s)?;
            Ok(format!("押しました。{}", where_now(cdp, s, sites)))
        }
        BrowserOp::Type {
            reference,
            text,
            submit,
        } => {
            require_allowed(cdp, s, sites)?;
            let r = eval(cdp, s, &focus_js(*reference, text))?;
            match r.as_str() {
                Some("ok") => {
                    cdp.call(Some(s), "Input.insertText", json!({ "text": text }))?;
                }
                Some("selected") => {}
                Some("password") => bail!(
                    "[{reference}] はパスワードの欄なので、入れられません。ログインは browser_handoff で人に任せてください"
                ),
                Some("no-option") => bail!("[{reference}] の選択肢に「{text}」がありません"),
                _ => bail!(
                    "[{reference}] が見つからないか、入力できる欄ではありません。browser_snapshot で読み直してください"
                ),
            }
            if *submit {
                press(cdp, s, "Enter")?;
                wait_loaded(cdp, s)?;
            }
            Ok(format!(
                "入れました。{}",
                if *submit {
                    where_now(cdp, s, sites)
                } else {
                    String::new()
                }
            ))
        }
        BrowserOp::Press { key } => {
            require_allowed(cdp, s, sites)?;
            press(cdp, s, key)?;
            wait_loaded(cdp, s)?;
            Ok(format!("{key} を押しました。{}", where_now(cdp, s, sites)))
        }
        BrowserOp::Wait { seconds } => {
            let sec = seconds.clamp(0.0, MAX_WAIT);
            std::thread::sleep(Duration::from_secs_f64(sec));
            Ok(format!("{sec} 秒待ちました。"))
        }
        BrowserOp::Back => {
            require_allowed(cdp, s, sites)?;
            eval(cdp, s, "history.back()")?;
            wait_loaded(cdp, s)?;
            Ok(format!("戻りました。{}", where_now(cdp, s, sites)))
        }
        BrowserOp::Screenshot => {
            require_allowed(cdp, s, sites)?;
            let r = cdp.call(
                Some(s),
                "Page.captureScreenshot",
                json!({ "format": "png" }),
            )?;
            let data = base64::engine::general_purpose::STANDARD
                .decode(r["data"].as_str().unwrap_or(""))
                .context("スクリーンショットを読めない")?;
            if let Some(d) = shot.0.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(shot.0, data)?;
            Ok(format!("撮りました: {}（Read で見られます）", shot.1))
        }
        // 人に任せるのは管理アプリの配達係がする（カード・通知・チャット）
        BrowserOp::Handoff { .. } => bail!("browser_handoff はここでは扱わない"),
    }
}

fn press(cdp: &mut Cdp, s: &str, key: &str) -> Result<()> {
    let (code, vk, text) = match key {
        "Enter" => ("Enter", 13, "\r"),
        "Tab" => ("Tab", 9, ""),
        "Escape" => ("Escape", 27, ""),
        "Backspace" => ("Backspace", 8, ""),
        "Delete" => ("Delete", 46, ""),
        "Space" | " " => ("Space", 32, " "),
        "ArrowDown" => ("ArrowDown", 40, ""),
        "ArrowUp" => ("ArrowUp", 38, ""),
        "ArrowLeft" => ("ArrowLeft", 37, ""),
        "ArrowRight" => ("ArrowRight", 39, ""),
        "PageDown" => ("PageDown", 34, ""),
        "PageUp" => ("PageUp", 33, ""),
        "Home" => ("Home", 36, ""),
        "End" => ("End", 35, ""),
        _ => bail!(
            "キー {key} は扱えません（Enter・Tab・Escape・Backspace・Delete・Space・矢印・PageDown・PageUp・Home・End）"
        ),
    };
    let key_name = if code == "Space" { " " } else { code };
    let mut down =
        json!({ "type": "keyDown", "key": key_name, "code": code, "windowsVirtualKeyCode": vk });
    if !text.is_empty() {
        down["text"] = json!(text);
    }
    cdp.call(Some(s), "Input.dispatchKeyEvent", down)?;
    cdp.call(
        Some(s),
        "Input.dispatchKeyEvent",
        json!({ "type": "keyUp", "key": key_name, "code": code, "windowsVirtualKeyCode": vk }),
    )?;
    Ok(())
}

/// 番号の要素を画面に出し、真ん中の位置を返す式。
fn locate_js(n: u32) -> String {
    format!(
        r#"(() => {{
  const e = document.querySelector('[data-banto-ref="{n}"]');
  if (!e) return null;
  e.scrollIntoView({{ block: 'center', inline: 'center' }});
  const r = e.getBoundingClientRect();
  if (r.width === 0 && r.height === 0) return null;
  return {{ x: r.left + r.width / 2, y: r.top + r.height / 2 }};
}})()"#
    )
}

/// 番号の入力欄を選び、中身を選んでおく式（このあと insertText で置き換える）。選択肢なら、ここで選ぶ。
fn focus_js(n: u32, text: &str) -> String {
    let t = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  const e = document.querySelector('[data-banto-ref="{n}"]');
  if (!e) return 'missing';
  if (e.tagName === 'INPUT' && e.type === 'password') return 'password';
  e.scrollIntoView({{ block: 'center' }});
  if (e.tagName === 'SELECT') {{
    const want = {t};
    const o = [...e.options].find(o => o.text.trim() === want.trim() || o.value === want);
    if (!o) return 'no-option';
    e.value = o.value;
    e.dispatchEvent(new Event('input', {{ bubbles: true }}));
    e.dispatchEvent(new Event('change', {{ bubbles: true }}));
    return 'selected';
  }}
  const editable = e.isContentEditable || e.tagName === 'TEXTAREA' || (e.tagName === 'INPUT' && !['checkbox','radio','button','submit','reset','file','image','hidden'].includes(e.type));
  if (!editable) return 'not-input';
  e.focus();
  if (typeof e.select === 'function') e.select();
  else document.getSelection().selectAllChildren(e);
  return 'ok';
}})()"#
    )
}

/// ページの中身を、文字と番号付きの要素の一覧にする式。
const SNAPSHOT_JS: &str = r#"(() => {
  const MAX = 40000;
  const out = [];
  let size = 0, n = 0, buf = '', cut = false;
  document.querySelectorAll('[data-banto-ref]').forEach(e => e.removeAttribute('data-banto-ref'));
  const clean = t => (t || '').replace(/\s+/g, ' ').trim();
  const flush = () => {
    const t = buf.trim();
    buf = '';
    if (!t || cut) return;
    if (size + t.length > MAX) { cut = true; return; }
    out.push(t);
    size += t.length + 1;
  };
  const add = t => { if (t) buf += (buf && !buf.endsWith(' ') ? ' ' : '') + t; };
  const shown = e => {
    const s = getComputedStyle(e);
    if (s.display === 'none' || s.visibility === 'hidden') return false;
    if (s.display === 'contents') return true;
    const r = e.getBoundingClientRect();
    return r.width > 0 || r.height > 0;
  };
  const block = e => { const d = getComputedStyle(e).display; return !d.startsWith('inline') && d !== 'contents'; };
  const labelOf = e => {
    const by = e.getAttribute('aria-labelledby');
    if (by) { const t = by.split(/\s+/).map(id => document.getElementById(id)).filter(Boolean).map(x => x.innerText).join(' '); if (clean(t)) return clean(t); }
    if (e.getAttribute('aria-label')) return clean(e.getAttribute('aria-label'));
    if (e.id) { const l = document.querySelector('label[for="' + CSS.escape(e.id) + '"]'); if (l && clean(l.innerText)) return clean(l.innerText); }
    const l = e.closest('label');
    if (l && clean(l.innerText)) return clean(l.innerText);
    return clean(e.getAttribute('placeholder') || e.getAttribute('title') || e.getAttribute('name') || '');
  };
  const roles = ['button','link','checkbox','radio','tab','menuitem','option','switch','combobox','textbox','searchbox'];
  const interactive = e => {
    const t = e.tagName;
    if (t === 'A') return e.hasAttribute('href');
    if (['BUTTON','SELECT','TEXTAREA'].includes(t)) return true;
    if (t === 'INPUT') return e.type !== 'hidden';
    if (roles.includes(e.getAttribute('role'))) return true;
    if (e.isContentEditable && !(e.parentElement && e.parentElement.isContentEditable)) return true;
    return false;
  };
  const q = s => '"' + s.slice(0, 120) + '"';
  const describe = (e, i) => {
    const t = e.tagName, role = e.getAttribute('role');
    if (t === 'A' || role === 'link') {
      let href = e.getAttribute('href') || '';
      try { const u = new URL(e.href, location.href); href = u.origin === location.origin ? u.pathname + u.search + u.hash : u.href; } catch (_) {}
      return `[${i}] link ${q(clean(e.innerText) || labelOf(e))}` + (href ? ` (${href.slice(0, 160)})` : '');
    }
    if (t === 'SELECT') {
      const opts = [...e.options].slice(0, 30).map(o => clean(o.text)).join(' / ');
      const cur = e.selectedOptions[0] ? clean(e.selectedOptions[0].text) : '';
      return `[${i}] select ${q(labelOf(e))} selected=${q(cur)} options: ${opts}`;
    }
    if (t === 'INPUT') {
      const ty = e.type;
      if (['checkbox','radio'].includes(ty)) return `[${i}] ${ty}${e.checked ? ' (checked)' : ''} ${q(labelOf(e))}`;
      if (['button','submit','reset','image'].includes(ty)) return `[${i}] button ${q(clean(e.value) || labelOf(e))}`;
      if (ty === 'password') return `[${i}] password ${q(labelOf(e))} (人が入れる欄)`;
      return `[${i}] textbox(${ty}) ${q(labelOf(e))}` + (e.value ? ` value=${q(e.value)}` : '');
    }
    if (t === 'TEXTAREA' || e.isContentEditable || role === 'textbox' || role === 'searchbox') {
      const v = t === 'TEXTAREA' ? e.value : clean(e.innerText);
      return `[${i}] textbox ${q(labelOf(e))}` + (v ? ` value=${q(v)}` : '');
    }
    if (role === 'checkbox' || role === 'switch' || role === 'radio') {
      return `[${i}] ${role}${e.getAttribute('aria-checked') === 'true' ? ' (checked)' : ''} ${q(clean(e.innerText) || labelOf(e))}`;
    }
    return `[${i}] ${role || 'button'} ${q(clean(e.innerText) || labelOf(e) || clean(e.getAttribute('title') || ''))}`;
  };
  const walk = node => {
    for (const c of node.childNodes) {
      if (cut) return;
      if (c.nodeType === 3) { add(clean(c.textContent)); continue; }
      if (c.nodeType !== 1) continue;
      const e = c, t = e.tagName;
      if (['SCRIPT','STYLE','NOSCRIPT','TEMPLATE','svg','SVG','IFRAME','HEAD'].includes(t)) continue;
      if (!shown(e)) continue;
      if (interactive(e)) {
        n++;
        e.setAttribute('data-banto-ref', String(n));
        add(describe(e, n));
        continue;
      }
      if (t === 'IMG') { const a = clean(e.getAttribute('alt')); if (a) add(`[画像: ${a}]`); continue; }
      const b = block(e);
      if (b) flush();
      if (/^H[1-6]$/.test(t)) { add('#'.repeat(+t[1]) + ' ' + clean(e.innerText)); flush(); continue; }
      if (t === 'LI') add('-');
      if (t === 'BR') { flush(); continue; }
      walk(e);
      if (e.shadowRoot) walk(e.shadowRoot);
      if (b) flush();
    }
  };
  walk(document.body || document.documentElement);
  flush();
  if (cut) out.push('…（長いので、ここまで。続きは PageDown を押したり、ページの中の検索や絞り込みを使ったりしてください）');
  return out.join('\n');
})()"#;

#[cfg(test)]
pub mod fake {
    //! テスト用のブラウザー。受けた操作を覚え、決まった答えを返す。
    use super::*;

    #[derive(Default)]
    pub struct FakeBrowser {
        pub ops: Mutex<Vec<(String, BrowserOp)>>,
        pub fronts: Mutex<Vec<String>>,
        pub closed: Mutex<Vec<String>>,
    }

    impl BrowserHost for FakeBrowser {
        fn run(
            &self,
            _: &Path,
            tab: &str,
            op: &BrowserOp,
            sites: &[String],
            shot: (&Path, &str),
        ) -> Result<String> {
            self.ops.lock().unwrap().push((tab.to_string(), op.clone()));
            match op {
                BrowserOp::Open { url } if !site_allowed(url, sites) => bail!("許されていない"),
                BrowserOp::Screenshot => {
                    std::fs::create_dir_all(shot.0.parent().unwrap())?;
                    std::fs::write(shot.0, b"png")?;
                    Ok(format!("撮りました: {}", shot.1))
                }
                _ => Ok(format!("{} をした", op.describe())),
            }
        }
        fn front(&self, _: &Path, tab: &str) -> Result<()> {
            self.fronts.lock().unwrap().push(tab.to_string());
            Ok(())
        }
        fn close_tab(&self, _: &Path, tab: &str) {
            self.closed.lock().unwrap().push(tab.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実際の Chrome で確かめる（BANTO_TEST_CHROME=1 のときだけ。Chrome のある環境で）。
    #[test]
    fn real_chrome() {
        if std::env::var("BANTO_TEST_CHROME").as_deref() != Ok("1") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("page.html");
        std::fs::write(
            &page,
            r##"<!doctype html><meta charset="utf-8"><title>試験</title>
<h1>見出し</h1><p>本文の <b>太字</b> です。</p>
<form onsubmit="document.getElementById('r').textContent='送った:'+document.getElementById('q').value;return false">
<label for="q">検索</label><input id="q"><input type="password" id="pw"><button>送る</button></form>
<select id="s"><option>赤</option><option>青</option></select>
<p id="r"></p><a href="#x">リンク</a>"##,
        )
        .unwrap();
        // file:// は開いてよいサイトにならないので、小さな HTTP サーバーで出す
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = std::fs::read(&page).unwrap();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for s in listener.incoming().flatten() {
                let mut s = s;
                let mut b = [0u8; 2048];
                let _ = s.read(&mut b);
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = s.write_all(&body);
            }
        });
        let chrome = Chrome::new();
        let profile = dir.path().join("profile");
        let sites = vec!["127.0.0.1".to_string()];
        let shot = dir.path().join("shot.png");
        let run =
            |op: BrowserOp| chrome.run(&profile, "worker-1", &op, &sites, (&shot, "/x/shot.png"));
        // 許されていないサイトは開かない
        assert!(
            run(BrowserOp::Open {
                url: "https://example.com/".into()
            })
            .is_err()
        );
        let r = run(BrowserOp::Open {
            url: format!("http://127.0.0.1:{port}/"),
        })
        .unwrap();
        assert!(r.contains("開きました"), "{r}");
        let snap = run(BrowserOp::Snapshot).unwrap();
        println!("{snap}");
        assert!(snap.contains("# 見出し") && snap.contains("本文の 太字 です。"));
        assert!(snap.contains(r#"textbox(text) "検索""#));
        assert!(snap.contains("password"));
        let n = |label: &str| -> u32 {
            let line = snap.lines().find(|l| l.contains(label)).unwrap();
            line[line.find('[').unwrap() + 1..line.find(']').unwrap()]
                .parse()
                .unwrap()
        };
        let pw = snap
            .split('[')
            .find(|x| x.contains("] password"))
            .and_then(|x| x.split(']').next())
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            run(BrowserOp::Type {
                reference: pw,
                text: "x".into(),
                submit: false
            })
            .unwrap_err()
            .to_string()
            .contains("パスワード")
        );
        run(BrowserOp::Type {
            reference: n(r#""検索""#),
            text: "番頭".into(),
            submit: true,
        })
        .unwrap();
        let snap = run(BrowserOp::Snapshot).unwrap();
        assert!(snap.contains("送った:番頭"), "{snap}");
        run(BrowserOp::Type {
            reference: n("select"),
            text: "青".into(),
            submit: false,
        })
        .unwrap();
        assert!(
            run(BrowserOp::Snapshot)
                .unwrap()
                .contains(r#"selected="青""#)
        );
        let r = run(BrowserOp::Screenshot).unwrap();
        assert!(r.contains("/x/shot.png") && shot.is_file());
        chrome.front(&profile, "worker-1").unwrap();
        chrome.close_tab(&profile, "worker-1");
        // タブを閉じても、次の操作で開き直す
        assert!(
            run(BrowserOp::Snapshot)
                .unwrap_err()
                .to_string()
                .contains("まだページを開いていません")
        );
        for i in chrome.instances.lock().unwrap().values() {
            let _ = i.lock().unwrap().child.kill();
        }
    }
}
