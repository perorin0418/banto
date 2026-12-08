//! 管理アプリの中心。配達係（設計書 4.5）、依頼の処理、状態の監視、見回り、人の操作。
//! Tauri に依存しないので、ランタイムを差し替えてテストできる。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use banto_core::mailbox::write_json_atomic;
use banto_core::rules::{Denied, SHARED_PROFILE, WatchRule, valid_model, valid_name};
use banto_core::{
    APP_NAME, Column, Kind, MASTER, Message, Request, Rules, SessionBox, State, Status,
};
use chrono::{DateTime, Duration, Local};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::browser::{BrowserHost, NoBrowser};
use crate::db::{Approval, Card, ChatEntry, Db, LogEntry, SessionRow};
use crate::naisen::{LineHost, NoLines, RunningLine};
use crate::prep::Prep;
use crate::runtime::{ContainerSpec, Mount, Runtime, container_path, same_path};
use banto_core::browser::{BrowserOp, BrowserReply};

/// ホスト側のディレクトリ（設計書 4.2）。
#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
    /// koya のユーザー定義プロファイルの置き場所。作業種別のプロファイルをここに作る（None なら作らない）
    pub koya_profiles: Option<PathBuf>,
    /// コンテナの中の banto-agent の場所（/banto-bin/banto-agent-<中身のハッシュ>）。
    /// 中身ごとに名前を変えるのは、動いているコンテナが、上書きされたファイルの古い中身を覚えていて壊れるのを防ぐため（4.6）。
    pub agent_bin: String,
}

impl Paths {
    pub fn mailbox(&self) -> PathBuf {
        self.data.join("mailbox")
    }
    pub fn archive(&self) -> PathBuf {
        self.data.join("archive")
    }
    pub fn bin(&self) -> PathBuf {
        self.data.join("bin")
    }
    pub fn rules(&self) -> PathBuf {
        self.data.join("rules.yaml")
    }
    pub fn db(&self) -> PathBuf {
        self.data.join("board.sqlite")
    }
    /// プロファイルの Dockerfile の場所（koya のプロファイルの置き場所が分からなければ None）。
    pub fn profile_path(&self, name: &str) -> Option<PathBuf> {
        self.koya_profiles
            .as_ref()
            .map(|d| d.join(name).join("Dockerfile"))
    }

    /// プロファイルの Dockerfile の中身（無ければ None）。
    pub fn read_profile(&self, name: &str) -> Option<String> {
        self.profile_path(name)
            .and_then(|p| fs::read_to_string(p).ok())
    }

    /// 作業種別のプロファイルが koya に無ければ作る（中身は koya の claude プロファイルと同じ。永続ホームを分けるためのもの）。
    /// すでにあるプロファイルは、人が手を入れているかもしれないので変えない。
    pub fn ensure_profile(&self, name: &str) -> Result<()> {
        let Some(dir) = &self.koya_profiles else {
            return Ok(());
        };
        let d = dir.join(name);
        let f = d.join("Dockerfile");
        if f.exists() {
            return Ok(());
        }
        fs::create_dir_all(&d)?;
        fs::write(
            &f,
            format!(
                "# banto の作業種別用の koya プロファイル（banto が作った）。\n\
                 # 中身は koya の claude プロファイルと同じ。分けるのは、永続ホーム（~/.claude）を作業種別ごとに分けるため。\n\
                 FROM localhost/koya/claude\nLABEL banto.profile=\"{name}\"\n"
            ),
        )?;
        Ok(())
    }

    /// 追加で見せてよいフォルダーか。作業ディレクトリとして渡せること（[`Paths::check_workdir`]）と同じ。
    /// ネットワーク上のフォルダーもよい（koya v0.17.0 から、-v でも CIFS でつなぐ）。
    pub fn check_shareable(&self, dir: &str) -> Result<()> {
        self.check_workdir(dir)
    }

    /// 作業種別の作業ディレクトリにしてよいフォルダーか。無いフォルダー、データディレクトリ（トークン・規則ファイル）に
    /// 重なるフォルダーは不可。ネットワーク上のフォルダーはよい（koya がカレントディレクトリとして CIFS でつなぐ）。
    pub fn check_workdir(&self, dir: &str) -> Result<()> {
        let p = Path::new(dir);
        if !p.is_dir() {
            bail!("フォルダー {dir} がありません");
        }
        let d = fs::canonicalize(p)?;
        let data = fs::canonicalize(&self.data).unwrap_or_else(|_| self.data.clone());
        if d.starts_with(&data) || data.starts_with(&d) {
            bail!(
                "フォルダー {dir} は banto のデータディレクトリ（トークンや規則ファイルがある）に重なるので見せられません"
            );
        }
        Ok(())
    }

    /// 規則ファイルを書く（読み直せることを確かめてから、置き換える）。
    fn write_rules(&self, rules: &Rules) -> Result<()> {
        let text = rules.to_text();
        Rules::parse(&text).context("書き出す規則ファイルを読み直せない")?;
        let tmp = self.rules().with_extension("yaml.tmp");
        fs::write(&tmp, &text)?;
        fs::rename(&tmp, self.rules())?;
        Ok(())
    }

    /// 規則ファイルに manager.workdir が無いときに使う、manager の作業ディレクトリ（空のフォルダー）。
    /// 全作業種別に共通の指示（ワーカーに渡す。CLAUDE.md にあたるもの）。
    pub fn common(&self) -> PathBuf {
        self.data.join("common.md")
    }
    /// 作業種別ごとの覚え書きの置き場所。
    pub fn memory_dir(&self) -> PathBuf {
        self.data.join("memory")
    }
    /// 作業種別の覚え書きのファイル（名前は日本語でもよいよう、ハッシュにする）。
    pub fn memory(&self, work_type: &str) -> PathBuf {
        self.memory_dir()
            .join(format!("{}.md", short_hash(work_type)))
    }
    fn read_text(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    /// 追加のフォルダーを見せるワーカーの、専用のコンテナを作るためのフォルダーの置き場所。
    pub fn spaces(&self) -> PathBuf {
        self.data.join("spaces")
    }
    /// ホストのブラウザーのプロファイル。全作業種別で1つ（ログインの状態を、作業種別を変えても引き継ぐ）。
    /// ワーカーごとのタブで分ける。
    pub fn browser_profile(&self) -> PathBuf {
        self.data.join("browser").join(SHARED_BROWSER)
    }

    /// 作業種別ごとに分けていたころのブラウザーのプロファイル（`browser/<作業種別のハッシュ>`）から、
    /// 最後に使ったもの（中のファイルがいちばん新しいもの）を、共通のプロファイルにする。
    /// 共通のプロファイルがすでにあれば何もしない。ほかの古いプロファイルは消さずに残す。
    /// Chrome が開いたままで移せないときは、空の共通のプロファイルから始める（ログインし直す）。
    pub fn adopt_browser_profile(&self) -> Option<PathBuf> {
        let shared = self.browser_profile();
        if shared.exists() {
            return None;
        }
        let dir = self.data.join("browser");
        let newest = fs::read_dir(&dir)
            .ok()?
            .flatten()
            .filter(|e| e.path().is_dir() && e.file_name() != SHARED_BROWSER)
            .filter_map(|e| Some((newest_mtime(&e.path(), 3)?, e.path())))
            .max_by_key(|(t, _)| *t)?
            .1;
        fs::rename(&newest, &shared).ok()?;
        Some(newest)
    }
    pub fn manager_workdir(&self) -> PathBuf {
        self.data.join("manager-workdir")
    }
    /// `claude setup-token` で作ったトークンを置くファイル（人が置く。設計書 4.6）。
    pub fn token(&self) -> PathBuf {
        self.data.join("claude-token")
    }
    /// 起動したホストの内線（naisen）のプロセス ID。管理アプリが落ちたあとに止めるため
    pub fn lines_file(&self) -> PathBuf {
        self.data.join("naisen-lines.json")
    }

    /// セッションに渡す Claude Code のトークン。ファイルが優先で、無ければ環境変数 BANTO_CLAUDE_TOKEN。
    pub fn read_token(&self) -> Result<Option<String>> {
        let from_file = match fs::read_to_string(self.token()) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(e).with_context(|| format!("{} を読めない", self.token().display()));
            }
        };
        let t = from_file.or_else(|| std::env::var("BANTO_CLAUDE_TOKEN").ok());
        Ok(t.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()))
    }

    /// ディレクトリと、規則ファイルの初期値を用意する。
    pub fn prepare(&self) -> Result<()> {
        // 作業種別ごとのブラウザーのプロファイルを使っていたら、最後に使ったものを共通のものにする
        let _ = self.adopt_browser_profile();
        for d in [
            self.data.clone(),
            self.mailbox(),
            self.archive(),
            self.bin(),
        ] {
            fs::create_dir_all(&d).with_context(|| format!("{} を作れない", d.display()))?;
        }
        if !self.rules().exists() {
            fs::write(self.rules(), Rules::default_text())?;
        }
        Ok(())
    }
}

/// 共通のブラウザーのプロファイルのフォルダー名（`<データ>/browser/` の下）。
const SHARED_BROWSER: &str = "shared";

/// フォルダーの中で、いちばん新しいファイルの更新時刻（`depth` 段まで見る）。
fn newest_mtime(dir: &Path, depth: usize) -> Option<std::time::SystemTime> {
    let mut best = fs::metadata(dir).and_then(|m| m.modified()).ok();
    if depth == 0 {
        return best;
    }
    for e in fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        let t = if p.is_dir() {
            newest_mtime(&p, depth - 1)
        } else {
            e.metadata().and_then(|m| m.modified()).ok()
        };
        if t > best {
            best = t;
        }
    }
    best
}

/// 人への通知。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Alert {
    pub title: String,
    pub body: String,
}

#[derive(Debug, Default)]
pub struct TickReport {
    /// 画面を描き直すべきか
    pub changed: bool,
    pub alerts: Vec<Alert>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionView {
    pub name: String,
    pub role: String,
    pub profile: String,
    pub workdir: String,
    pub card: Option<i64>,
    pub state: Option<State>,
    pub state_label: String,
    pub detail: Option<String>,
    pub unread: usize,
    pub model: Option<String>,
    /// コンテナを準備中なら running（進んでいる）か waiting（人の入力を待っているらしい）
    pub preparing: Option<String>,
    /// 開いているホストの内線（naisen）の番号
    pub host_line: Option<u16>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ColumnView {
    pub id: Column,
    pub label: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Overview {
    pub columns: Vec<ColumnView>,
    pub cards: Vec<Card>,
    pub sessions: Vec<SessionView>,
    pub approvals: Vec<Approval>,
    pub log: Vec<LogEntry>,
    pub data_dir: String,
    pub rules_path: String,
    pub rules_error: Option<String>,
    pub manager_configured: bool,
    /// Claude Code のトークンがあるか（無いとセッションはログインの画面で止まる）
    pub token_set: bool,
    /// 人と manager のやり取り（古い順）
    pub chat: Vec<ChatEntry>,
    /// manager のモデル（規則ファイル。無ければ Claude Code の既定）
    pub manager_model: Option<String>,
    /// ワーカーがブラウザーでの操作を人に任せて待っているもの
    pub browser_waits: Vec<BrowserWait>,
    /// 消していないカードの番号（アーカイブしたものも含む）。チャットの「#番号」をリンクにする
    pub card_ids: Vec<i64>,
}

/// ブラウザーでの人の操作を待っているワーカー。
#[derive(Debug, Clone, Serialize)]
pub struct BrowserWait {
    pub worker: String,
    pub reason: String,
    pub card: Option<i64>,
    pub at: String,
}

/// 作業種別（規則ファイルの workers の1行）。「設定」の画面で編集する。
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
pub struct WorkType {
    pub name: String,
    /// koya のプロファイル。永続ホーム（~/.claude）が分かれる
    pub profile: String,
    /// ワーカーに渡してよい作業ディレクトリ（ワークツリーが並ぶフォルダーなど）
    pub workdirs: Vec<String>,
    pub skip_permissions: bool,
    /// 既定のモデル（無ければ Claude Code の既定）
    #[serde(default)]
    pub model: Option<String>,
    /// 覚え書き（ワーカーが作業のたびに育てる）。保存のとき None なら変えない
    #[serde(default)]
    pub memory: Option<String>,
    /// ホストのブラウザーで開いてよいサイト（空ならブラウザーの道具を渡さない）
    #[serde(default)]
    pub browser_sites: Vec<String>,
    /// ホスト（banto が動いている PC）の内線（naisen）を使えるか
    #[serde(default)]
    pub host_exec: bool,
}

/// アーカイブしたカード。
#[derive(Debug, Clone, Serialize)]
pub struct ArchivedCard {
    #[serde(flatten)]
    pub card: Card,
    pub archived_at: String,
}

/// 「設定」の画面に出す、今の設定。
#[derive(Debug, Clone, Serialize)]
pub struct SetupView {
    pub work_types: Vec<WorkType>,
    /// 全作業種別に共通の指示
    pub common: String,
    /// manager のモデル（無ければ Claude Code の既定）
    pub manager_model: Option<String>,
    pub token_set: bool,
    pub manager_workdir: String,
    pub data_dir: String,
    pub rules_path: String,
    /// 見張り
    pub watches: Vec<WatchRule>,
    /// 見回り
    pub patrol: PatrolSetting,
    /// 同時に動かすワーカーの上限（見張りのワーカーは数えない）
    pub max_workers: usize,
}

/// 見回りの設定（設定の画面で見せ、保存する）。
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct PatrolSetting {
    /// 間隔（分。0 で止める）
    pub minutes: u64,
    /// 見回りする曜日（mon〜sun）。空なら毎日
    #[serde(default)]
    pub days: Vec<String>,
    /// 見回りする時間帯（"09:00-18:00"）。無ければ一日中
    #[serde(default)]
    pub hours: Option<String>,
}

/// 「設定」の画面から保存する内容。
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SetupInput {
    pub work_types: Vec<WorkType>,
    /// 全作業種別に共通の指示。None なら変えない
    #[serde(default)]
    pub common: Option<String>,
    #[serde(default)]
    pub manager_model: Option<String>,
    /// 空なら今のトークンのまま
    pub token: Option<String>,
    /// 見張り（全部で置き換える）。None なら変えない
    #[serde(default)]
    pub watches: Option<Vec<WatchRule>>,
    /// 見回り。None なら変えない
    #[serde(default)]
    pub patrol: Option<PatrolSetting>,
    /// 同時に動かすワーカーの上限。None なら変えない
    #[serde(default)]
    pub max_workers: Option<usize>,
}

/// 同じ未読に何回まで知らせるか（読まずに入力待ちに戻るのを繰り返したときに止める）。
const MAX_NUDGES: u32 = 3;
/// セッションが生きているかを確かめる間隔（tick の回数）。
const LIVENESS_EVERY: u64 = 15;

/// かんばんに列として出すもの（人が見て動くもの）。
const BOARD_COLUMNS: [Column; 3] = [Column::Working, Column::WaitingYou, Column::Review];
/// 起動してから、最初の指示を処理し始めるのを待つ長さ（秒）。過ぎたら知らせる。
const STARTUP_GRACE_SECS: i64 = 60;

/// カードを更新する。列を動かしたら、その時刻を覚えておく（manager の古い列の変更を見分けるため）。
fn set_card(
    db: &Db,
    mem: &mut Mem,
    id: i64,
    column: Option<Column>,
    assignee: Option<&str>,
    note: Option<&str>,
    actor: &str,
) -> Result<bool> {
    let ok = db.update_card(id, column, assignee, note, actor)?;
    if ok && column.is_some() {
        mem.col_moved.insert(id, now());
    }
    Ok(ok)
}

#[derive(Default)]
struct Mem {
    last_state: HashMap<String, State>,
    /// セッションごとの、最後に見た状態の補足（使っている道具など）。変わったら画面を描き直す
    last_detail: HashMap<String, Option<String>>,
    /// セッションごとの、最後に知らせた時刻と、そのときの最も古い未読の番号と回数
    nudges: HashMap<String, (DateTime<Local>, String, u32)>,
    last_patrol: Option<DateTime<Local>>,
    /// 管理アプリか人が、カードの列を最後に動かした時刻。
    /// これより前に書かれた manager の列の変更は古いので反映しない。
    col_moved: HashMap<i64, DateTime<Local>>,
    /// 起動したばかりで、起動の引数で渡した最初の「受け取り箱を確認して」をまだ処理していないセッションと、起動した時刻。
    /// この間は知らせない（同じ言葉が2回入るのを防ぐ）。
    starting: HashMap<String, DateTime<Local>>,
    /// コンテナを準備中のセッション（準備が終わったら起動する）
    pending: HashMap<String, Pending>,
    /// 見張りごとの、最後に知らせた失敗（同じ失敗を何度も知らせない）
    watch_errors: HashMap<String, String>,
    /// ブラウザーでの人の操作を待っているワーカー
    browser_waits: HashMap<String, BrowserWait>,
    /// ワーカーごとに開いたホストの内線（番号と、起動した naisen）
    lines: HashMap<String, (u16, Box<dyn RunningLine>)>,
    ticks: u64,
    rules_error: Option<String>,
}

/// 起動のあとにすること。
#[derive(Debug, Clone)]
enum After {
    /// manager: 起動したことをチャットに出す
    Manager,
    /// ワーカー: 最初の指示を置き、カードを動かし、依頼した人に知らせる
    Worker {
        instruction: String,
        requester: Option<String>,
    },
}

/// 起動の指定（準備のあとに続きをするため、持ち物にしておく）。
#[derive(Debug, Clone)]
struct Launch {
    name: String,
    role: String,
    /// 作業種別の名前（ワーカーで、依頼に書かれていたとき）。無ければプロファイルと作業ディレクトリで探す
    work_type: Option<String>,
    profile: String,
    workdir: String,
    skip_permissions: bool,
    card: Option<i64>,
    model: Option<String>,
    extra_dirs: Vec<String>,
    after: After,
}

impl Launch {
    fn requester(&self) -> Option<String> {
        match &self.after {
            After::Worker { requester, .. } => requester.clone(),
            After::Manager => None,
        }
    }
}

/// コンテナを準備中のセッション。
struct Pending {
    launch: Launch,
    spec: ContainerSpec,
    space: Option<String>,
    sbox: SessionBox,
    work_type: Option<String>,
    prep: Arc<dyn Prep>,
    /// 入力を待っているとして、人を呼んだか
    waiting: bool,
}

/// 起動の結果。
#[derive(Debug, PartialEq)]
enum Begun {
    Started,
    Preparing,
}

pub struct Core {
    paths: Paths,
    runtime: Box<dyn Runtime>,
    browser: Arc<dyn BrowserHost>,
    lines: Arc<dyn LineHost>,
    inner: Mutex<(Db, Mem)>,
}

fn now() -> DateTime<Local> {
    Local::now()
}

fn short_hash(s: &str) -> String {
    let d = Sha256::digest(s.replace('\\', "/").trim_end_matches('/').as_bytes());
    d.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

impl Core {
    pub fn new(paths: Paths, runtime: Box<dyn Runtime>) -> Result<Core> {
        paths.prepare()?;
        let db = Db::open(&paths.db())?;
        let mem = Mem {
            last_patrol: Some(now()),
            ..Mem::default()
        };
        Ok(Core {
            paths,
            runtime,
            browser: Arc::new(NoBrowser),
            lines: Arc::new(NoLines),
            inner: Mutex::new((db, mem)),
        })
    }

    /// ホストのブラウザーを使えるようにする（アプリの起動時。テストでは偽物）。
    pub fn set_browser(&mut self, b: Arc<dyn BrowserHost>) {
        self.browser = b;
    }

    /// ホストの内線（naisen）を起動できるようにする（アプリの起動時。テストでは偽物）。
    pub fn set_lines(&mut self, l: Arc<dyn LineHost>) {
        self.lines = l;
    }

    #[cfg(test)]
    pub fn new_in_memory(paths: Paths, runtime: Box<dyn Runtime>) -> Result<Core> {
        paths.prepare()?;
        Ok(Core {
            paths,
            runtime,
            browser: Arc::new(NoBrowser),
            lines: Arc::new(NoLines),
            inner: Mutex::new((Db::open_in_memory()?, Mem::default())),
        })
    }

    fn rules(&self, mem: &mut Mem) -> Rules {
        match Rules::load(&self.paths.rules()) {
            Ok(r) => {
                mem.rules_error = None;
                r
            }
            Err(e) => {
                mem.rules_error = Some(format!("{e:#}"));
                // 読めないときは何も許さない
                Rules::parse("{}").expect("空の規則")
            }
        }
    }

    // ------------------------------------------------------------------
    // セッションの起動
    // ------------------------------------------------------------------

    fn container_key(role: &str, profile: &str, workdir: &str) -> String {
        if role == "manager" {
            "manager".into()
        } else {
            format!("{profile}-{}", short_hash(workdir))
        }
    }

    /// セッションを起動する。コンテナが動いていればすぐ起動し、なければ準備（koya run）を
    /// 人がつなげる端末の中で始めて、準備が終わったら配達係が続きをする（設計書 4.6.3）。
    fn start_session(&self, db: &Db, mem: &mut Mem, l: Launch) -> Result<Begun> {
        let (name, role, profile, workdir) = (
            l.name.as_str(),
            l.role.as_str(),
            l.profile.as_str(),
            l.workdir.as_str(),
        );
        if !valid_name(name) {
            bail!("セッション名 {name} は使えない（英数字とハイフンだけ）");
        }
        if let Some(m) = &l.model
            && !valid_model(m)
        {
            bail!("モデル {m} は使えない（英数字と . - _ [ ] だけ）");
        }
        if db.session(name)?.is_some_and(|s| s.ended_at.is_none()) || mem.pending.contains_key(name)
        {
            bail!("{name} はもう動いている");
        }
        // 追加のフォルダーを見せるときは、このワーカー専用のコンテナを作る。
        // koya のマウントはコンテナを作るときにしか足せず、コンテナは「プロファイル × カレントディレクトリ」ごとに1つなので、
        // 空のフォルダー（space）をカレントディレクトリにし、作業ディレクトリと追加のフォルダーを -v で渡す。
        let space = if l.extra_dirs.is_empty() {
            None
        } else {
            let d = self.paths.spaces().join(format!(
                "{name}-{}",
                short_hash(&format!("{workdir}|{}|{}", l.extra_dirs.join("|"), now()))
            ));
            fs::create_dir_all(&d).with_context(|| format!("{} を作れない", d.display()))?;
            Some(d.display().to_string())
        };
        let koya_dir = space.as_deref().unwrap_or(workdir).to_string();
        let mut mounts = Vec::new();
        if space.is_some() {
            mounts.push(Mount {
                src: workdir.into(),
                dst: container_path(workdir),
                read_only: role == "manager",
            });
            for d in &l.extra_dirs {
                mounts.push(Mount {
                    src: d.clone(),
                    dst: container_path(d),
                    read_only: true,
                });
            }
        }
        let key = Core::container_key(role, profile, &koya_dir);
        let mailbox_dir = self.paths.mailbox().join(&key);
        let sbox = SessionBox::new(mailbox_dir.join(name));
        sbox.create()?;
        let _ = fs::remove_file(sbox.status_path());
        // ワーカーには、共通の指示と、作業種別の覚え書きを渡す（覚え書きは作業のあとに取り込む）
        let (work_type, browser, host) = if role == "worker" {
            let rules = self.rules(mem);
            let w = rules
                .find_worker(l.work_type.as_deref(), profile, workdir)
                .ok();
            (
                w.and_then(|w| w.name.clone()),
                w.is_some_and(|w| w.name.is_some() && !w.browser_sites.is_empty()),
                w.is_some_and(|w| w.name.is_some() && w.host_exec),
            )
        } else {
            (None, false, false)
        };
        banto_core::browser::clear_browser_dir(&sbox);
        banto_core::host::clear_host_dir(&sbox);
        let prompt = if role == "worker" {
            let memory = work_type
                .as_deref()
                .map(|t| Paths::read_text(&self.paths.memory(t)))
                .unwrap_or_default();
            fs::write(sbox.root().join(MEMORY_FILE), &memory)?;
            fs::write(sbox.root().join(MEMORY_BASE), &memory)?;
            Some(worker_prompt(
                name,
                work_type.as_deref(),
                &Paths::read_text(&self.paths.common()),
                &memory,
            ))
        } else {
            let _ = fs::remove_file(sbox.root().join(MEMORY_FILE));
            let _ = fs::remove_file(sbox.root().join(MEMORY_BASE));
            None
        };
        write_session_files(
            &sbox,
            name,
            role,
            l.skip_permissions,
            prompt.as_deref(),
            &self.paths.agent_bin,
            Extras { browser, host },
        )?;

        let spec = ContainerSpec {
            profile: profile.into(),
            workdir: koya_dir,
            mailbox_dir,
            bin_dir: self.paths.bin(),
            read_only: role == "manager",
            mounts,
        };
        if let Some(container) = self.runtime.running_container(&spec)? {
            self.finish_session(db, mem, &l, container, space, &sbox, work_type)?;
            return Ok(Begun::Started);
        }
        let prep = match self.runtime.spawn_prepare(&spec) {
            Ok(p) => p,
            Err(e) => {
                if let Some(sp) = &space {
                    let _ = fs::remove_dir_all(sp);
                }
                return Err(e);
            }
        };
        db.log(&format!(
            "{name} のコンテナを準備している（{profile}・{workdir}）"
        ))?;
        mem.pending.insert(
            name.to_string(),
            Pending {
                launch: l,
                spec,
                space,
                sbox,
                work_type,
                prep,
                waiting: false,
            },
        );
        Ok(Begun::Preparing)
    }

    /// コンテナが用意できたあとの続き: 初回の確認を済ませ、Claude Code を起動し、記録し、起動の後にすることをする。
    #[allow(clippy::too_many_arguments)]
    fn finish_session(
        &self,
        db: &Db,
        mem: &mut Mem,
        l: &Launch,
        container: String,
        space: Option<String>,
        sbox: &SessionBox,
        work_type: Option<String>,
    ) -> Result<()> {
        let (name, role, profile, workdir) = (
            l.name.as_str(),
            l.role.as_str(),
            l.profile.as_str(),
            l.workdir.as_str(),
        );
        // 初回の確認（テーマ・フォルダーの信頼）で止まらないようにする。
        let mut prepare = vec![self.paths.agent_bin.clone(), "prepare".to_string()];
        let start_dir = space.as_ref().map(|_| container_path(workdir));
        if let Some(d) = &start_dir {
            prepare.push(d.clone());
        }
        self.runtime.exec(&container, &prepare)?;
        // manager は、前の会話があれば、その続きで起動する（起動し直しても、主人とのやり取りの流れを失わないため）
        let resume = if role == "manager" {
            self.manager_resume(&container)
        } else {
            None
        };
        if let Some(r) = &resume {
            db.log(&format!(
                "manager を前の会話（{}）の続きで起動する",
                r.session
            ))?;
        }
        let mut cmd = session_command(
            name,
            role,
            l.skip_permissions,
            l.model.as_deref(),
            resume.as_ref(),
        );
        // トークンは、受け取り箱の .secrets（その場で消す）から読ませる。
        // コマンドの引数に入れると、コンテナの中のプロセス一覧（tmux のサーバーのコマンドライン）に残るため。
        let secrets = sbox.root().join(SECRETS_FILE);
        match self.paths.read_token()? {
            Some(t) => {
                write_secrets(&secrets, &[("CLAUDE_CODE_OAUTH_TOKEN", &t)])?;
                cmd = with_secrets(name, cmd);
            }
            None => {
                let _ = fs::remove_file(&secrets);
                db.log(&format!(
                    "トークン（{}）が無いので、{name} はログインの画面で止まるかもしれない",
                    self.paths.token().display()
                ))?;
            }
        }
        if let Err(e) = self
            .runtime
            .start_session(&container, name, &cmd, start_dir.as_deref())
        {
            let _ = fs::remove_file(&secrets);
            return Err(e);
        }

        db.upsert_session(&SessionRow {
            name: name.into(),
            role: role.into(),
            profile: profile.into(),
            workdir: workdir.into(),
            container,
            box_dir: sbox.root().display().to_string(),
            card: l.card,
            started_at: now().format("%Y-%m-%d %H:%M:%S").to_string(),
            ended_at: None,
            model: l.model.clone(),
            space,
            extra_dirs: (!l.extra_dirs.is_empty()).then(|| l.extra_dirs.join("\n")),
            work_type,
        })?;
        if role == "worker" {
            db.record_start(name)?;
        }
        mem.last_state.remove(name);
        mem.nudges.remove(name);
        mem.starting.insert(name.to_string(), now());
        db.log(&format!("{name} を起動した（{profile}・{workdir}）"))?;

        match &l.after {
            After::Manager => {
                db.add_chat(APP_NAME, "manager を起動しました")?;
                self.write_board(db)?;
            }
            After::Worker {
                instruction,
                requester,
            } => {
                // 追加で見せたフォルダーは、コンテナの中のどこにあるかを指示に書き足す
                let instruction = if l.extra_dirs.is_empty() {
                    instruction.clone()
                } else {
                    let list: Vec<String> = l
                        .extra_dirs
                        .iter()
                        .map(|d| format!("- {}", container_path(d)))
                        .collect();
                    format!(
                        "{instruction}\n\n（banto より）作業ディレクトリのほかに、次のフォルダーを読むだけで見られます:\n{}",
                        list.join("\n")
                    )
                };
                sbox.put_inbox(&Message::message("manager", name, &instruction, l.card))?;
                if let Some(c) = l.card {
                    set_card(
                        db,
                        mem,
                        c,
                        Some(Column::Working),
                        Some(name),
                        None,
                        APP_NAME,
                    )?;
                    self.drop_replaced_approvals(db, c, name)?;
                }
                if let Some(r) = requester {
                    let m = l.model.as_deref().unwrap_or("既定");
                    self.notice(
                        db,
                        r,
                        &format!("{name} を起動しました（モデル: {m}）"),
                        l.card,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// 準備中のセッションを進める（配達係から1秒ごと）。終わったら続きをし、失敗したら知らせ、入力を待っていれば人を呼ぶ。
    fn advance_pending(&self, db: &Db, mem: &mut Mem, rep: &mut TickReport) -> Result<()> {
        let names: Vec<String> = mem.pending.keys().cloned().collect();
        for name in names {
            let (exit, waiting_now, was_waiting, idle) = {
                let p = &mem.pending[&name];
                (
                    p.prep.exit(),
                    crate::prep::looks_waiting(p.prep.as_ref()),
                    p.waiting,
                    p.prep.idle_for(),
                )
            };
            match exit {
                Some(true) => {
                    let p = mem.pending.remove(&name).expect("準備中");
                    rep.changed = true;
                    let res = self.runtime.prepared_container(&p.spec).and_then(|c| {
                        self.finish_session(
                            db,
                            mem,
                            &p.launch,
                            c,
                            p.space.clone(),
                            &p.sbox,
                            p.work_type.clone(),
                        )
                    });
                    if let Err(e) = res {
                        self.fail_start(db, mem, &p, &format!("{e:#}"), rep)?;
                    }
                }
                Some(false) => {
                    let p = mem.pending.remove(&name).expect("準備中");
                    rep.changed = true;
                    let tail = crate::prep::tail_text(p.prep.as_ref(), 12);
                    self.fail_start(
                        db,
                        mem,
                        &p,
                        &format!("コンテナの準備に失敗しました。\n{tail}"),
                        rep,
                    )?;
                }
                None if waiting_now && !was_waiting => {
                    rep.changed = true;
                    let (card, requester, tail) = {
                        let p = mem.pending.get_mut(&name).expect("準備中");
                        p.waiting = true;
                        (
                            p.launch.card,
                            p.launch.requester(),
                            crate::prep::tail_text(p.prep.as_ref(), 6),
                        )
                    };
                    let last = tail.lines().last().unwrap_or("").to_string();
                    rep.alerts.push(Alert {
                        title: format!("{name} の準備が、あなたの入力を待っています"),
                        body: last.clone(),
                    });
                    db.add_chat_on(
                        APP_NAME,
                        &format!(
                            "{name} のコンテナの準備が、入力を待っているようです。「様子」タブの {name} の「画面」から答えてください。\n\n{tail}"
                        ),
                        card,
                    )?;
                    db.log(&format!("{name} の準備が入力を待っている: {last}"))?;
                    if let Some(c) = card {
                        set_card(
                            db,
                            mem,
                            c,
                            Some(Column::WaitingYou),
                            None,
                            Some(&format!("{name} の準備で入力待ち: {last}")),
                            APP_NAME,
                        )?;
                    }
                    if let Some(r) = requester {
                        self.notice(
                            db,
                            &r,
                            &format!("{name} のコンテナの準備が、主人の入力を待っています（{last}）。主人に画面から答えてもらっています"),
                            card,
                        )?;
                    }
                }
                None if was_waiting
                    && !waiting_now
                    && idle < Duration::seconds(2).to_std().unwrap() =>
                {
                    // 入力をもらって、準備が動き出した
                    rep.changed = true;
                    let card = {
                        let p = mem.pending.get_mut(&name).expect("準備中");
                        p.waiting = false;
                        p.launch.card
                    };
                    db.log(&format!("{name} の準備が動き出した"))?;
                    if let Some(c) = card {
                        set_card(
                            db,
                            mem,
                            c,
                            Some(Column::Arranging),
                            None,
                            Some(&format!("{name} のコンテナを準備中")),
                            APP_NAME,
                        )?;
                    }
                }
                None => {}
            }
        }
        Ok(())
    }

    /// 起動できなかったことを知らせ、作りかけのものを片付ける。
    fn fail_start(
        &self,
        db: &Db,
        mem: &mut Mem,
        p: &Pending,
        reason: &str,
        rep: &mut TickReport,
    ) -> Result<()> {
        let name = &p.launch.name;
        db.log(&format!("{name} を起動できなかった: {reason}"))?;
        db.add_chat_on(
            APP_NAME,
            &format!("{name} を起動できませんでした: {reason}"),
            p.launch.card,
        )?;
        rep.alerts.push(Alert {
            title: format!("{name} を起動できませんでした"),
            body: reason.lines().last().unwrap_or("").to_string(),
        });
        if let Some(c) = p.launch.card {
            set_card(
                db,
                mem,
                c,
                Some(Column::WaitingYou),
                None,
                Some(&format!("{name} を起動できなかった")),
                APP_NAME,
            )?;
        }
        if let Some(r) = p.launch.requester() {
            self.notice(
                db,
                &r,
                &format!("{name} を起動できませんでした: {reason}"),
                p.launch.card,
            )?;
        }
        if let Some(sp) = &p.space {
            let _ = self.runtime.remove_container(&p.launch.profile, sp);
            let _ = fs::remove_dir_all(sp);
        }
        Ok(())
    }

    /// 準備中のセッションを止める（人か manager の操作）。止めたら true。
    fn stop_pending(&self, db: &Db, mem: &mut Mem, name: &str, who: &str) -> Result<bool> {
        let Some(p) = mem.pending.remove(name) else {
            return Ok(false);
        };
        p.prep.kill();
        if let Some(sp) = &p.space {
            let _ = self.runtime.remove_container(&p.launch.profile, sp);
            let _ = fs::remove_dir_all(sp);
        }
        db.log(&format!("{who}が準備中の {name} を止めた"))?;
        Ok(true)
    }

    /// 準備中のセッションの端末（「画面」でつなぐため）。
    pub fn prep_of(&self, name: &str) -> Option<Arc<dyn Prep>> {
        self.inner
            .lock()
            .unwrap()
            .1
            .pending
            .get(name)
            .map(|p| p.prep.clone())
    }

    /// ワーカーが書き足した覚え書きを、作業種別の覚え書きに取り込む（失敗は記録だけ）。
    /// 同じ種別のほかのワーカーが先に取り込んでいたら、上書きせず、このワーカーが足した行を後ろに足す。
    fn collect_memory(&self, db: &Db, s: &SessionRow) {
        let Some(work_type) = &s.work_type else {
            return;
        };
        if let Err(e) = self.collect_memory_inner(db, s, work_type) {
            let _ = db.log(&format!("{} の覚え書きを取り込めなかった: {e:#}", s.name));
        }
    }

    fn collect_memory_inner(&self, db: &Db, s: &SessionRow, work_type: &str) -> Result<()> {
        let root = Path::new(&s.box_dir);
        let Ok(new) = fs::read_to_string(root.join(MEMORY_FILE)) else {
            return Ok(());
        };
        let base = Paths::read_text(&root.join(MEMORY_BASE));
        if new.trim() == base.trim() {
            return Ok(());
        }
        if new.len() > MEMORY_LIMIT {
            db.add_chat(
                APP_NAME,
                &format!(
                    "{} が作業種別「{work_type}」の覚え書きを {}KB に増やしたので、取り込みませんでした（{}KB まで）",
                    s.name,
                    new.len() / 1024,
                    MEMORY_LIMIT / 1024
                ),
            )?;
            return Ok(());
        }
        let path = self.paths.memory(work_type);
        let current = Paths::read_text(&path);
        // ほかのワーカーが先に取り込んでいたら、このワーカーが足した行だけを後ろに足す
        let merged = if current.trim() == base.trim() {
            new.clone()
        } else {
            let diff = line_diff(&base, &new);
            let added: Vec<&str> = diff
                .lines()
                .filter_map(|l| l.strip_prefix("+ "))
                .collect::<Vec<_>>();
            if added.is_empty() {
                return Ok(());
            }
            format!("{}\n\n{}\n", current.trim_end(), added.join("\n"))
        };
        fs::create_dir_all(self.paths.memory_dir().join("history"))?;
        if !current.is_empty() {
            let backup = self.paths.memory_dir().join("history").join(format!(
                "{}-{}.md",
                short_hash(work_type),
                now().format("%Y%m%d-%H%M%S")
            ));
            fs::write(backup, &current)?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, &merged)?;
        fs::rename(&tmp, &path)?;
        let diff: String = line_diff(&current, &merged)
            .lines()
            .filter(|l| l.starts_with("+ ") || l.starts_with("- "))
            .take(60)
            .collect::<Vec<_>>()
            .join("\n");
        db.add_chat(
            APP_NAME,
            &format!(
                "{} が作業種別「{work_type}」の覚え書きを更新しました（設定の作業種別から見直せます）\n\n{diff}",
                s.name
            ),
        )?;
        db.log(&format!(
            "作業種別「{work_type}」の覚え書きを {} の内容で更新した",
            s.name
        ))?;
        Ok(())
    }

    /// 追加のフォルダーを見せるために作った専用のコンテナとフォルダーを片付ける（失敗は記録だけ）。
    /// ブラウザーのタブも閉じる。
    fn release_space(&self, db: &Db, s: &SessionRow) {
        self.release_browser(s);
        let Some(space) = &s.space else {
            return;
        };
        if let Err(e) = self.runtime.remove_container(&s.profile, space) {
            let _ = db.log(&format!("{} の専用のコンテナを消せなかった: {e:#}", s.name));
            return;
        }
        let _ = fs::remove_dir_all(space);
        let _ = db.log(&format!("{} の専用のコンテナを片付けた", s.name));
    }

    /// ワーカーのブラウザーのタブを閉じ、依頼の置き場所を片付ける。
    fn release_browser(&self, s: &SessionRow) {
        banto_core::browser::clear_browser_dir(&SessionBox::new(&s.box_dir));
        if s.work_type.is_none() {
            return;
        }
        let host = self.browser.clone();
        let profile = self.paths.browser_profile();
        let name = s.name.clone();
        std::thread::spawn(move || host.close_tab(&profile, &name));
    }

    /// ワーカーのブラウザーの依頼を受け付ける。操作は別のスレッドでし、返事を受け取り箱の browser/ に置く。
    fn drain_browser(
        &self,
        db: &Db,
        mem: &mut Mem,
        rules: &Rules,
        s: &SessionRow,
        rep: &mut TickReport,
    ) -> Result<()> {
        if s.role != "worker" {
            return Ok(());
        }
        let sbox = SessionBox::new(&s.box_dir);
        let reqs = sbox.list_browser_requests()?;
        if reqs.is_empty() {
            return Ok(());
        }
        let work_type = s.work_type.clone().unwrap_or_default();
        let sites: Vec<String> = rules
            .workers
            .iter()
            .find(|w| w.name.as_deref() == Some(work_type.as_str()))
            .map(|w| w.browser_sites.clone())
            .unwrap_or_default();
        for (path, r) in reqs {
            // 受け付けた印に名前を変える（2回扱わない）
            let running = path.with_file_name(format!("run-{}.json", r.id));
            if fs::rename(&path, &running).is_err() {
                continue;
            }
            let reply = |ok: bool, text: String| -> Result<()> {
                sbox.put_browser_reply(&BrowserReply {
                    id: r.id.clone(),
                    ok,
                    text,
                })?;
                let _ = fs::remove_file(&running);
                Ok(())
            };
            if sites.is_empty() {
                reply(
                    false,
                    "この作業種別では、ブラウザーは使えません（開いてよいサイトが決まっていません）".into(),
                )?;
                continue;
            }
            if !matches!(r.op, BrowserOp::Snapshot | BrowserOp::Wait { .. }) {
                db.log(&format!("{} がブラウザーで {}", s.name, r.op.describe()))?;
                rep.changed = true;
            }
            if let BrowserOp::Handoff { reason } = &r.op {
                self.browser_handoff(db, mem, s, reason, rep)?;
                reply(
                    true,
                    "人に頼みました。済むと受け取り箱に知らせが届きます。それまでブラウザーは操作せず、知らせを read_inbox で受け取ってから続けてください。".into(),
                )?;
                let host = self.browser.clone();
                let profile = self.paths.browser_profile();
                let name = s.name.clone();
                std::thread::spawn(move || {
                    let _ = host.front(&profile, &name);
                });
                continue;
            }
            if mem.browser_waits.contains_key(&s.name) {
                reply(
                    false,
                    "人がブラウザーで操作するのを待っています。済んだ知らせが受け取り箱に届いてから続けてください".into(),
                )?;
                continue;
            }
            let host = self.browser.clone();
            let profile = self.paths.browser_profile();
            let tab = s.name.clone();
            let op = r.op.clone();
            let sites = sites.clone();
            let shot = sbox.screenshot_path(&r.id);
            let shot_in = banto_core::browser::screenshot_in_container(&s.name, &r.id);
            let sbox = sbox.clone();
            let id = r.id.clone();
            std::thread::spawn(move || {
                let (ok, text) = match host.run(&profile, &tab, &op, &sites, (&shot, &shot_in)) {
                    Ok(t) => (true, t),
                    Err(e) => (false, format!("{e:#}")),
                };
                let _ = sbox.put_browser_reply(&BrowserReply { id, ok, text });
                let _ = fs::remove_file(&running);
            });
        }
        Ok(())
    }

    /// ワーカーがブラウザーでの操作を人に任せた。カードを「あなた待ち」にし、チャットと通知で知らせる。
    fn browser_handoff(
        &self,
        db: &Db,
        mem: &mut Mem,
        s: &SessionRow,
        reason: &str,
        rep: &mut TickReport,
    ) -> Result<()> {
        mem.browser_waits.insert(
            s.name.clone(),
            BrowserWait {
                worker: s.name.clone(),
                reason: reason.to_string(),
                card: s.card,
                at: now().format("%Y-%m-%d %H:%M:%S").to_string(),
            },
        );
        if let Some(c) = s.card {
            set_card(
                db,
                mem,
                c,
                Some(Column::WaitingYou),
                None,
                Some(&format!(
                    "{} がブラウザーでの操作を待っている: {reason}",
                    s.name
                )),
                APP_NAME,
            )?;
        }
        db.add_chat_on(
            APP_NAME,
            &format!(
                "{} がブラウザーでの操作を頼んでいます: {reason}\nbanto が開いた Chrome（前に出しました）で操作し、済んだら「済んだ」を押してください。",
                s.name
            ),
            s.card,
        )?;
        rep.alerts.push(Alert {
            title: format!("{} がブラウザーでの操作を待っています", s.name),
            body: reason.to_string(),
        });
        self.notice(
            db,
            "manager",
            &format!(
                "{} が、主人にブラウザーでの操作を頼みました: {reason}",
                s.name
            ),
            s.card,
        )?;
        Ok(())
    }

    /// 人がブラウザーでの操作を済ませた（人の操作）。ワーカーに知らせ、カードを作業中に戻す。
    pub fn browser_done(&self, name: &str) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        let w = mem
            .browser_waits
            .remove(name)
            .with_context(|| format!("{name} はブラウザーでの操作を待っていません"))?;
        if let Some(c) = w.card
            && db.card(c)?.is_some_and(|c| c.column == Column::WaitingYou)
        {
            set_card(db, mem, c, Some(Column::Working), None, None, "あなた")?;
        }
        db.log(&format!("あなたが {name} のブラウザーでの操作を済ませた"))?;
        db.add_chat_on(
            APP_NAME,
            &format!("{name} に、ブラウザーでの操作が済んだことを伝えました"),
            w.card,
        )?;
        self.notice(
            db,
            name,
            "主人がブラウザーでの操作を済ませました。browser_snapshot で今のページを読んで、続けてください。",
            w.card,
        )?;
        self.write_board(db)?;
        Ok(())
    }

    /// ワーカーのブラウザーのタブを前に出す（人の操作）。
    pub fn browser_front(&self, name: &str) -> Result<()> {
        let g = self.inner.lock().unwrap();
        let s =
            g.0.session(name)?
                .filter(|s| s.ended_at.is_none())
                .with_context(|| format!("{name} は動いていません"))?;
        s.work_type
            .with_context(|| format!("{name} は作業種別が分かりません"))?;
        let host = self.browser.clone();
        let profile = self.paths.browser_profile();
        let name = name.to_string();
        drop(g);
        std::thread::spawn(move || {
            let _ = host.front(&profile, &name);
        });
        Ok(())
    }

    /// 追加で見せるフォルダーを確かめる。無い・データディレクトリに重なる、なら Err。
    /// 主人がチャットで見せていないものがあれば、その理由を返す（主人の判断に回す）。
    fn check_extra_dirs(&self, db: &Db, dirs: &[String]) -> Result<Option<String>> {
        let grants = db.grants()?;
        let mut not_granted = Vec::new();
        for d in dirs {
            self.paths.check_shareable(d)?;
            if !grants.iter().any(|g| same_path(g, d)) {
                not_granted.push(d.as_str());
            }
        }
        Ok((!not_granted.is_empty()).then(|| {
            format!(
                "追加のフォルダー {} は、主人がチャットで見せたものではない",
                not_granted.join("、")
            )
        }))
    }

    /// manager の作業ディレクトリ。規則ファイルに無ければ、データディレクトリの manager-workdir（無ければ作る）。
    /// manager は作業をしないので、空のフォルダーでよい。データディレクトリそのものは渡さない（トークンや規則ファイルがあるため）。
    fn manager_workdir(&self, rules: &Rules) -> Result<String> {
        if let Some(w) = &rules.manager.workdir {
            return Ok(w.clone());
        }
        let d = self.paths.manager_workdir();
        fs::create_dir_all(&d).with_context(|| format!("{} を作れない", d.display()))?;
        Ok(d.display().to_string())
    }

    /// 失敗をチャットと記録に残す（画面から見えるように）。
    pub fn note_error(&self, text: &str) {
        let g = self.inner.lock().unwrap();
        let _ = g.0.log(text);
        let _ = g.0.add_chat(APP_NAME, text);
    }

    /// アプリの起動時に呼ぶ。manager が動いていなければ起動する。
    /// 記録の上で動いていることになっていても、tmux のセッションが無ければ（前回のアプリやコンテナが落ちたなど）、終了として起動し直す。
    /// トークンが無いときは起動しない（ログインの画面で止まるため）。起動したら true。
    pub fn ensure_manager(&self) -> Result<bool> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        if mem.pending.contains_key("manager") {
            return Ok(false);
        }
        if let Some(s) = db.session("manager")? {
            // 確かめられないとき（docker が一時的に答えないなど）は、動いているものとして新しく起動しない
            let alive = self
                .runtime
                .has_session(&s.container, "manager")
                .unwrap_or(true);
            match (s.ended_at.is_none(), alive) {
                (true, true) => {
                    self.refresh_manager_prompt(db, &s)?;
                    return Ok(false);
                }
                (true, false) => {
                    db.end_session("manager")?;
                    db.log("manager のセッションが無くなっていたので、終了として扱った")?;
                }
                // 終わったと記録したのに、実は動いていた（確かめるのに一時的に失敗したなど）。そのまま使う
                (false, true) => {
                    db.reopen_session("manager")?;
                    SessionBox::new(&s.box_dir).write_status(&Status::now(State::Idle, None))?;
                    db.log("manager は動いていたので、そのまま使う")?;
                    self.refresh_manager_prompt(db, &s)?;
                    return Ok(false);
                }
                (false, false) => {}
            }
        }
        if self.paths.read_token()?.is_none() {
            db.log("トークンが無いので、manager を自動では起動しなかった")?;
            return Ok(false);
        }
        if self.start_manager_session(db, mem)? == Begun::Preparing {
            db.add_chat(APP_NAME, "manager のコンテナを準備しています")?;
        }
        Ok(true)
    }

    /// manager の前の会話（あれば）。コンテナの中の banto-agent に、作業ディレクトリでの最後の会話の番号を聞く。
    fn manager_resume(&self, container: &str) -> Option<Resume> {
        let out = self
            .runtime
            .exec(
                container,
                &[self.paths.agent_bin.clone(), "last-conversation".into()],
            )
            .ok()?;
        let session = out.trim().to_string();
        // 会話の番号は英数字とハイフンだけ（コマンドの引数に入れるので確かめる）
        if session.is_empty()
            || !session
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return None;
        }
        let fresh_prompt = self
            .runtime
            .exec(container, &["claude".into(), "--version".into()])
            .is_ok_and(|v| snapshot_flag_supported(&v));
        Some(Resume {
            session,
            fresh_prompt,
        })
    }

    /// 動いている manager の指示文が、今の版と違えば（banto を更新した）、新しい指示文を受け取り箱に届ける。
    /// 指示文はセッションの起動のときに一度だけ読まれるので、動き続けている manager は古いままになるため。
    /// 次に起動し直したときのために、受け取り箱の prompt.md も今の版にする。
    fn refresh_manager_prompt(&self, db: &Db, s: &SessionRow) -> Result<()> {
        let sbox = SessionBox::new(&s.box_dir);
        let path = sbox.root().join("prompt.md");
        if fs::read_to_string(&path).ok().as_deref() == Some(MANAGER_PROMPT) {
            return Ok(());
        }
        fs::write(&path, MANAGER_PROMPT)?;
        sbox.put_inbox(&Message::notice(
            "manager",
            &format!(
                "banto が更新され、あなたへの指示文（役割と決まり）が新しくなりました。起動のときに読んだ指示文の代わりに、これからは次の内容に従ってください。今の作業と、主人とのやり取りは、そのまま続けてください。\n\n----- 新しい指示文 -----\n{MANAGER_PROMPT}"
            ),
            None,
        ))?;
        db.log("manager の指示文が新しくなったので、受け取り箱に届けた")?;
        Ok(())
    }

    /// manager のセッションを作る（規則ファイルのプロファイル・モデルで）。
    fn start_manager_session(&self, db: &Db, mem: &mut Mem) -> Result<Begun> {
        let rules = self.rules(mem);
        let workdir = self.manager_workdir(&rules)?;
        self.start_session(
            db,
            mem,
            Launch {
                name: "manager".into(),
                role: "manager".into(),
                work_type: None,
                profile: rules.manager.profile.clone(),
                workdir,
                skip_permissions: false,
                card: None,
                model: rules.manager.model.clone(),
                extra_dirs: vec![],
                after: After::Manager,
            },
        )
    }

    /// manager を起動する（人の操作）。
    pub fn start_manager(&self) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        if self.start_manager_session(db, mem)? == Begun::Preparing {
            db.add_chat(APP_NAME, "manager のコンテナを準備しています")?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn start_worker(
        &self,
        db: &Db,
        mem: &mut Mem,
        work_type: Option<&str>,
        profile: &str,
        workdir: &str,
        name: &str,
        card: Option<i64>,
        instruction: &str,
        skip_permissions: bool,
        model: Option<&str>,
        extra_dirs: &[String],
        requester: Option<&str>,
    ) -> Result<Begun> {
        let begun = self.start_session(
            db,
            mem,
            Launch {
                name: name.into(),
                role: "worker".into(),
                work_type: work_type.map(str::to_string),
                profile: profile.into(),
                workdir: workdir.into(),
                skip_permissions,
                card,
                model: model.map(str::to_string),
                extra_dirs: extra_dirs.to_vec(),
                after: After::Worker {
                    instruction: instruction.into(),
                    requester: requester.map(str::to_string),
                },
            },
        )?;
        if begun == Begun::Preparing {
            if let Some(c) = card {
                set_card(
                    db,
                    mem,
                    c,
                    Some(Column::Arranging),
                    Some(name),
                    Some(&format!("{name} のコンテナを準備中")),
                    APP_NAME,
                )?;
            }
            if let Some(r) = requester {
                self.notice(
                    db,
                    r,
                    &format!("{name} のコンテナを準備しています。終わったら起動します（人の入力が要るときは、主人を呼びます）"),
                    card,
                )?;
            }
        }
        Ok(begun)
    }

    // ------------------------------------------------------------------
    // 配達係（1秒ごと）
    // ------------------------------------------------------------------

    pub fn tick(&self) -> TickReport {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        let mut rep = TickReport::default();
        if let Err(e) = self.tick_inner(db, mem, &mut rep) {
            let _ = db.log(&format!("配達係でエラー: {e:#}"));
            rep.changed = true;
        }
        if rep.changed {
            let _ = self.write_board(db);
        }
        rep
    }

    fn tick_inner(&self, db: &Db, mem: &mut Mem, rep: &mut TickReport) -> Result<()> {
        mem.ticks += 1;
        self.advance_pending(db, mem, rep)?;
        let rules = self.rules(mem);
        let sessions = db.live_sessions()?;

        // 生きているか（tmux のセッションが消えていれば終了とみなす）
        if mem.ticks.is_multiple_of(LIVENESS_EVERY) {
            for s in &sessions {
                if !self
                    .runtime
                    .has_session(&s.container, &s.name)
                    .unwrap_or(true)
                {
                    let sbox = SessionBox::new(&s.box_dir);
                    sbox.write_status(&Status::now(
                        State::Ended,
                        Some("セッションが見つからない".into()),
                    ))?;
                }
            }
        }

        for s in &sessions {
            self.watch_status(db, mem, s, rep)?;
        }
        let sessions = db.live_sessions()?;
        for s in &sessions {
            self.drain_outbox(db, mem, &rules, s, rep)?;
        }
        // 終わったワーカーの「人の操作待ち」は消す
        mem.browser_waits
            .retain(|k, _| sessions.iter().any(|s| &s.name == k));
        for s in &sessions {
            if let Err(e) = self.drain_browser(db, mem, &rules, s, rep) {
                db.log(&format!(
                    "{} のブラウザーの依頼を扱えなかった: {e:#}",
                    s.name
                ))?;
            }
            if let Err(e) = self.drain_lines(db, mem, &rules, s, rep) {
                db.log(&format!(
                    "{} のホストの内線の依頼を扱えなかった: {e:#}",
                    s.name
                ))?;
            }
        }
        // 終わったワーカーの内線は閉じる
        self.close_lines_of_ended(db, mem, &sessions)?;
        let sessions = db.live_sessions()?;
        self.patrol(mem, &rules, &sessions)?;
        self.run_watches(db, mem, &rules, rep)?;
        for s in &sessions {
            self.nudge(db, mem, s)?;
        }
        Ok(())
    }

    fn notice(&self, db: &Db, to: &str, body: &str, card: Option<i64>) -> Result<()> {
        if let Some(s) = db.session(to)?.filter(|s| s.ended_at.is_none()) {
            SessionBox::new(&s.box_dir).put_inbox(&Message::notice(to, body, card))?;
        } else if to == "manager" {
            // manager が準備中なら、受け取り箱はもうあるので置いておく（起動したら読む）
            let b = SessionBox::new(self.paths.mailbox().join("manager").join("manager"));
            if b.root().is_dir() {
                b.put_inbox(&Message::notice(to, body, card))?;
            }
        }
        Ok(())
    }

    fn watch_status(
        &self,
        db: &Db,
        mem: &mut Mem,
        s: &SessionRow,
        rep: &mut TickReport,
    ) -> Result<()> {
        let Some(st) = SessionBox::new(&s.box_dir).read_status()? else {
            return Ok(());
        };
        if mem.last_detail.get(&s.name) != Some(&st.detail) {
            mem.last_detail.insert(s.name.clone(), st.detail.clone());
            rep.changed = true;
        }
        let prev = mem.last_state.insert(s.name.clone(), st.state);
        if prev == Some(st.state) {
            return Ok(());
        }
        rep.changed = true;
        let worker = s.role == "worker";
        match st.state {
            State::Waiting => {
                let why = st
                    .detail
                    .clone()
                    .unwrap_or_else(|| "入力を待っている".into());
                rep.alerts.push(Alert {
                    title: format!("{} があなたを待っています", s.name),
                    body: why.clone(),
                });
                if worker {
                    if let Some(c) = s.card {
                        set_card(
                            db,
                            mem,
                            c,
                            Some(Column::WaitingYou),
                            None,
                            Some(&format!("{} が待っている: {why}", s.name)),
                            APP_NAME,
                        )?;
                    }
                    self.notice(
                        db,
                        "manager",
                        &format!("{} があなたの主人を待っています: {why}", s.name),
                        s.card,
                    )?;
                }
            }
            State::Working if prev == Some(State::Waiting) && worker => {
                if let Some(c) = s.card {
                    set_card(db, mem, c, Some(Column::Working), None, None, APP_NAME)?;
                }
            }
            State::Ended => {
                db.end_session(&s.name)?;
                self.collect_memory(db, s);
                self.release_space(db, s);
                db.log(&format!("{} が終了した", s.name))?;
                if worker {
                    self.notice(db, "manager", &format!("{} が終了しました", s.name), s.card)?;
                } else {
                    rep.alerts.push(Alert {
                        title: "manager が終了しました".into(),
                        body: "画面の「manager を起動」で起動し直せます".into(),
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn archive(&self, path: &Path) -> Result<()> {
        let day = now().format("%Y-%m-%d").to_string();
        let dir = self.paths.archive().join(day);
        fs::create_dir_all(&dir)?;
        fs::rename(path, dir.join(path.file_name().unwrap()))?;
        Ok(())
    }

    fn drain_outbox(
        &self,
        db: &Db,
        mem: &mut Mem,
        rules: &Rules,
        s: &SessionRow,
        rep: &mut TickReport,
    ) -> Result<()> {
        let sbox = SessionBox::new(&s.box_dir);
        for (path, mut m) in sbox.list_outbox()? {
            rep.changed = true;
            // 送り手は受け取り箱の場所で決まる（中身の from は信用しない）
            m.from = s.name.clone();
            let res = match m.kind {
                Kind::Message => self.route_message(db, rules, &m, rep),
                Kind::Request if m.to == APP_NAME => self.route_request(db, mem, rules, &m, rep),
                _ => Err(anyhow::anyhow!("この種類のメッセージは送れません")),
            };
            if let Err(e) = res {
                db.log(&format!("{} からの {} を配らなかった: {e:#}", m.from, m.id))?;
                self.notice(db, &m.from, &format!("送れませんでした: {e:#}"), m.card)?;
            }
            self.archive(&path)?;
        }
        Ok(())
    }

    fn route_message(
        &self,
        db: &Db,
        rules: &Rules,
        m: &Message,
        rep: &mut TickReport,
    ) -> Result<()> {
        // 主人（人）あての返事は、管理アプリのチャットに出す。manager からはいつでも、ほかは規則で許したときだけ
        if m.to == MASTER {
            if m.from != "manager" && !rules.route_allowed(&m.from, MASTER) {
                bail!("{} から主人へは、規則で許されていません", m.from);
            }
            let text = m.body.clone().unwrap_or_default();
            // カード番号が付いていれば、そのカードの話として残す（無いカードの番号なら全体の話にする）
            let card = match m.card {
                Some(c) if db.card(c)?.is_some() => Some(c),
                _ => None,
            };
            db.add_chat_with(&m.from, &text, card, &m.questions, None)?;
            rep.alerts.push(Alert {
                title: if m.questions.is_empty() {
                    format!("{} からの返事", m.from)
                } else {
                    format!("{} からの質問（{} 問）", m.from, m.questions.len())
                },
                body: text.chars().take(120).collect(),
            });
            return Ok(());
        }
        if !rules.route_allowed(&m.from, &m.to) {
            bail!("{} から {} へは、規則で許されていません", m.from, m.to);
        }
        let target = db
            .session(&m.to)?
            .filter(|t| t.ended_at.is_none())
            .with_context(|| format!("{} は動いていません", m.to))?;
        SessionBox::new(&target.box_dir).put_inbox(m)?;
        if let Some(c) = m.card
            && db.card(c)?.is_some()
        {
            db.card_event(
                c,
                &m.from,
                &format!("{} へ: {}", m.to, m.body.as_deref().unwrap_or("")),
            )?;
        }
        db.log(&format!("{} → {}", m.from, m.to))?;
        Ok(())
    }

    fn route_request(
        &self,
        db: &Db,
        mem: &mut Mem,
        rules: &Rules,
        m: &Message,
        rep: &mut TickReport,
    ) -> Result<()> {
        if !rules.route_allowed(&m.from, APP_NAME) {
            bail!("{} は依頼を出せません（規則で許されていない）", m.from);
        }
        let req = m.request.clone().context("依頼の中身が無い")?;
        let from = m.from.as_str();
        match &req {
            Request::StartWorker {
                work_type,
                profile,
                workdir,
                name,
                card,
                instruction,
                model,
                extra_dirs,
            } => {
                // 見張りのワーカー（worker-<見張りの名前>）は banto が動かすので、manager は使えない
                if rules.watches.iter().any(|w| &w.worker_name() == name) {
                    bail!(
                        "{name} は見張りのワーカーの名前なので使えません。別の名前で頼んでください"
                    );
                }
                // 準備中のワーカーも、動いている数に数える（見張りのワーカーは数えない）
                let is_watch = |n: &str| rules.watches.iter().any(|w| w.worker_name() == n);
                let running = db
                    .live_sessions()?
                    .iter()
                    .filter(|s| s.role == "worker" && !is_watch(&s.name))
                    .count()
                    + mem
                        .pending
                        .values()
                        .filter(|p| p.launch.role == "worker" && !is_watch(&p.launch.name))
                        .count();
                // 追加のフォルダーは、主人がチャットで見せたものだけそのまま。ほかは主人の判断に回す
                let extra_denied = self.check_extra_dirs(db, extra_dirs)?;
                let checked = rules
                    .check_start_as(
                        work_type.as_deref(),
                        profile,
                        workdir,
                        name,
                        running,
                        db.starts_today()?,
                    )
                    .and_then(|rule| match &extra_denied {
                        Some(why) => Err(Denied(why.clone())),
                        None => Ok(rule),
                    });
                match checked {
                    Ok(rule) => {
                        let skip = rule.skip_permissions;
                        // 指定が無ければ、作業種別の既定のモデル
                        let model = model.clone().or_else(|| rule.model.clone());
                        // プロファイルは作業種別のもの（名前で頼まれたとき、依頼のプロファイルは使わない）
                        self.start_worker(
                            db,
                            mem,
                            rule.name.as_deref(),
                            &rule.profile,
                            workdir,
                            name,
                            *card,
                            instruction,
                            skip,
                            model.as_deref(),
                            extra_dirs,
                            Some(from),
                        )
                        .with_context(|| format!("{name} を起動できませんでした"))?;
                    }
                    Err(Denied(reason)) => {
                        self.ask_human(db, mem, from, &req, &reason, *card, rep)?
                    }
                }
            }
            Request::StopWorker { name } => {
                if self.stop_pending(db, mem, name, from)? {
                    self.notice(db, from, &format!("準備中の {name} を止めました"), None)?;
                    return Ok(());
                }
                let s = db
                    .session(name)?
                    .filter(|s| s.ended_at.is_none() && s.role == "worker")
                    .with_context(|| format!("{name} という動いているワーカーはありません"))?;
                self.runtime.kill_session(&s.container, name)?;
                db.end_session(name)?;
                self.collect_memory(db, &s);
                self.release_space(db, &s);
                db.log(&format!("{from} の依頼で {name} を止めた"))?;
                self.notice(db, from, &format!("{name} を止めました"), s.card)?;
            }
            Request::Cleanup { profile, workdir } => {
                if !rules.workers.iter().any(|w| {
                    &w.profile == profile && w.workdirs.iter().any(|d| same_path(d, workdir))
                }) {
                    bail!("{profile}・{workdir} は規則ファイルに無いので片付けられません");
                }
                if db
                    .live_sessions()?
                    .iter()
                    .any(|s| &s.profile == profile && same_path(&s.workdir, workdir))
                {
                    bail!(
                        "{profile}・{workdir} のコンテナには、まだ動いているセッションがあります"
                    );
                }
                self.runtime.remove_container(profile, workdir)?;
                db.log(&format!(
                    "{from} の依頼で {profile}・{workdir} のコンテナを消した"
                ))?;
                self.notice(
                    db,
                    from,
                    &format!("{profile}・{workdir} のコンテナを消しました"),
                    None,
                )?;
            }
            Request::ChangeProfile {
                profile,
                dockerfile,
                reason,
            } => {
                check_profile_change(rules, profile, dockerfile)?;
                let old = self.paths.read_profile(profile).unwrap_or_default();
                if old == *dockerfile {
                    bail!("プロファイル {profile} の Dockerfile は、すでにこの中身です");
                }
                db.add_approval(from, &req, "プロファイルの書き換え", None)?;
                let why = reason.clone().unwrap_or_default();
                // 共通のプロファイルを書き換えると、それを使う全作業種別のワーカーに入る
                let users: Vec<&str> = rules
                    .workers
                    .iter()
                    .filter(|w| &w.profile == profile)
                    .filter_map(|w| w.name.as_deref())
                    .collect();
                let shared = if users.len() > 1 || profile == SHARED_PROFILE {
                    format!(
                        "\nこのプロファイルは共通のもので、今は {} の作業種別が使っています（これから足す作業種別も、既定でこれを使います）。書き換えると、そのすべてのワーカーに入ります。1つの作業種別だけに要るなら、その作業種別を専用のプロファイルに変えてから書き換えてください。",
                        users.join("・")
                    )
                } else {
                    String::new()
                };
                db.add_chat(
                    APP_NAME,
                    &format!(
                        "{from} がプロファイル {profile} の Dockerfile の書き換えを求めています。{}{shared}\n\n{}",
                        if why.is_empty() { String::new() } else { format!("\n理由: {why}") },
                        line_diff(&old, dockerfile)
                    ),
                )?;
                rep.alerts.push(Alert {
                    title: "プロファイルの書き換えの承認が必要です".into(),
                    body: profile.clone(),
                });
                self.notice(
                    db,
                    from,
                    &format!("プロファイル {profile} の書き換えを、主人の承認に回しました"),
                    None,
                )?;
            }
            Request::AddWorkType {
                name,
                profile,
                workdirs,
                skip_permissions,
                reason,
                model,
            } => {
                check_work_type(name, profile, workdirs)?;
                norm_model(model.clone())?;
                // 規則ファイルを変えるので、いつも人の承認を経る（チャットに承認・却下のボタンを出す）
                let why = reason.clone().unwrap_or_default();
                db.add_approval(from, &req, "作業種別の登録", None)?;
                db.add_chat(
                    APP_NAME,
                    &format!(
                        "{from} が作業種別「{name}」の登録を求めています。\nプロファイル: {profile}\n作業ディレクトリ: {}\n確認なしで動かす: {}\n既定のモデル: {}{}",
                        workdirs.join("、"),
                        if *skip_permissions { "はい" } else { "いいえ" },
                        model.as_deref().unwrap_or("Claude Code の既定"),
                        if why.is_empty() { String::new() } else { format!("\n理由: {why}") }
                    ),
                )?;
                rep.alerts.push(Alert {
                    title: "作業種別の登録の承認が必要です".into(),
                    body: format!("{name}（{}）", workdirs.join("、")),
                });
                self.notice(
                    db,
                    from,
                    &format!("作業種別「{name}」の登録を、主人の承認に回しました"),
                    None,
                )?;
            }
            Request::ChangeSettings { reason, .. } => {
                let patch = settings::SettingsPatch::from_request(&req).unwrap();
                let planned = self.plan_settings(&patch)?;
                // 規則ファイルや指示を変えるので、いつも人の承認を経る（チャットに承認・却下のボタンを出す）
                let why = reason.clone().unwrap_or_default();
                db.add_approval(from, &req, "設定の変更", None)?;
                db.add_chat(
                    APP_NAME,
                    &format!(
                        "{from} が設定の変更を求めています。\n{}{}",
                        planned.description,
                        if why.is_empty() {
                            String::new()
                        } else {
                            format!("\n理由: {why}")
                        }
                    ),
                )?;
                rep.alerts.push(Alert {
                    title: "設定の変更の承認が必要です".into(),
                    body: planned.description.chars().take(120).collect(),
                });
                self.notice(db, from, "設定の変更を、主人の承認に回しました", None)?;
            }
            Request::CardCreate {
                title,
                source,
                column,
            } => {
                let col = column.unwrap_or(Column::Inbox);
                if col == Column::Done {
                    bail!("完了の列には起票できません");
                }
                let id = db.create_card(title, source.as_deref(), col, from)?;
                self.notice(db, from, &format!("カード #{id} を起票しました"), Some(id))?;
            }
            Request::CardUpdate {
                card,
                column,
                assignee,
                note,
            } => {
                if *column == Some(Column::Done) {
                    bail!("完了へは動かせません（閉じるのは人だけです）");
                }
                if db.is_archived(*card)? {
                    bail!("カード #{card} はアーカイブ済みです（戻すのは人だけです）");
                }
                // 管理アプリか人が、この依頼が書かれた後に列を動かしていたら、列の変更は古いので反映しない
                // （例: 起動を依頼してすぐ「手配中」にしたが、先に起動が済んで「作業中」になっていた）
                let stale =
                    column.is_some() && mem.col_moved.get(card).is_some_and(|t| *t > m.created_at);
                let col = if stale { None } else { *column };
                if !db.update_card(*card, col, assignee.as_deref(), note.as_deref(), from)? {
                    bail!("カード #{card} はありません");
                }
                if stale {
                    let cur = db
                        .card(*card)?
                        .map(|c| c.column.label())
                        .unwrap_or_default();
                    self.notice(
                        db,
                        from,
                        &format!(
                            "カード #{card} は、依頼の後に「{cur}」へ動いていたので、列の変更は反映しませんでした（状況の一言などは反映しました）"
                        ),
                        Some(*card),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// ワーカーがカードで起動したら、そのカードに残っている起動の承認待ちは用が済んだので消す
    /// （例: 範囲外の作業ディレクトリで頼んで承認待ちになった後、正しい作業ディレクトリで頼み直して起動した）。
    /// 消したことは、チャット（そのカードの会話）と、依頼した人に知らせる。
    fn drop_replaced_approvals(&self, db: &Db, card: i64, started: &str) -> Result<()> {
        for a in db.drop_start_approvals(card)? {
            let Request::StartWorker { name, .. } = &a.request else {
                continue;
            };
            let text = format!(
                "カード #{card} の {name} の起動の承認待ちは、{started} が起動したので取り下げました（{}）",
                a.reason
            );
            db.log(&text)?;
            db.add_chat_on(APP_NAME, &text, Some(card))?;
            self.notice(db, &a.from, &text, Some(card))?;
        }
        Ok(())
    }

    /// 規則の範囲外の依頼を、人の判断に回す。
    #[allow(clippy::too_many_arguments)]
    fn ask_human(
        &self,
        db: &Db,
        mem: &mut Mem,
        from: &str,
        req: &Request,
        reason: &str,
        card: Option<i64>,
        rep: &mut TickReport,
    ) -> Result<()> {
        let card = match card.filter(|c| db.card(*c).ok().flatten().is_some()) {
            Some(c) => {
                set_card(
                    db,
                    mem,
                    c,
                    Some(Column::WaitingYou),
                    None,
                    Some(&format!("承認待ち: {reason}")),
                    APP_NAME,
                )?;
                c
            }
            None => {
                let title = match req {
                    Request::StartWorker { name, .. } => format!("{name} の起動の承認"),
                    _ => "依頼の承認".into(),
                };
                let c = db.create_card(&title, Some(from), Column::WaitingYou, APP_NAME)?;
                set_card(
                    db,
                    mem,
                    c,
                    None,
                    None,
                    Some(&format!("承認待ち: {reason}")),
                    APP_NAME,
                )?;
                c
            }
        };
        db.add_approval(from, req, reason, Some(card))?;
        db.log(&format!("{from} の依頼を人の判断に回した: {reason}"))?;
        rep.alerts.push(Alert {
            title: "依頼の承認が必要です".into(),
            body: reason.into(),
        });
        self.notice(
            db,
            from,
            &format!("規則の範囲外なので、人に判断を求めました（{reason}）"),
            Some(card),
        )?;
        Ok(())
    }

    fn patrol(&self, mem: &mut Mem, rules: &Rules, sessions: &[SessionRow]) -> Result<()> {
        if rules.patrol_minutes == 0 {
            return Ok(());
        }
        let Some(m) = sessions.iter().find(|s| s.role == "manager") else {
            return Ok(());
        };
        // 見回りする曜日・時間帯の外では入れない（時間帯に入ったら、間隔が過ぎていればすぐ入れる）
        if !rules.patrol_open(now().naive_local()) {
            return Ok(());
        }
        let last = *mem.last_patrol.get_or_insert_with(now);
        if now() - last < Duration::minutes(rules.patrol_minutes as i64) {
            return Ok(());
        }
        if mem.last_state.get(&m.name) != Some(&State::Idle) {
            return Ok(());
        }
        mem.last_patrol = Some(now());
        SessionBox::new(&m.box_dir).put_inbox(&Message::notice(
            &m.name,
            "見回りの時間です。新着と、かんばん（read_board）と、各ワーカーの状況を確認し、必要なら手配してください。",
            None,
        ))?;
        Ok(())
    }

    /// 未読があり、入力待ちなら「受け取り箱を確認して」と打ち込む。
    fn nudge(&self, db: &Db, mem: &mut Mem, s: &SessionRow) -> Result<()> {
        let sbox = SessionBox::new(&s.box_dir);
        // 起動の引数の「受け取り箱を確認して」を処理し始める（入力待ちでなくなる）までは知らせない
        if let Some(t) = mem.starting.get(&s.name).copied() {
            let busy = sbox
                .read_status()?
                .is_some_and(|st| st.state != State::Idle);
            if busy || now() - t > Duration::seconds(STARTUP_GRACE_SECS) {
                mem.starting.remove(&s.name);
            } else {
                return Ok(());
            }
        }
        let unread = sbox.list_inbox()?;
        let Some((_, oldest)) = unread.first() else {
            mem.nudges.remove(&s.name);
            return Ok(());
        };
        let Some(st) = sbox.read_status()? else {
            return Ok(());
        };
        if st.state != State::Idle {
            return Ok(());
        }
        let count = match mem.nudges.get(&s.name) {
            Some((at, _, _)) if *at >= st.updated_at => return Ok(()), // 知らせた後、まだ入力待ちに戻っていない
            Some((_, id, n)) if *id == oldest.id => *n,
            _ => 0,
        };
        if count >= MAX_NUDGES {
            return Ok(());
        }
        self.runtime
            .send_line(&s.container, &s.name, "受け取り箱を確認して")?;
        mem.nudges
            .insert(s.name.clone(), (now(), oldest.id.clone(), count + 1));
        if count + 1 == MAX_NUDGES {
            db.log(&format!(
                "{} が受け取り箱を読まないので、知らせるのをやめた",
                s.name
            ))?;
        }
        Ok(())
    }

    /// manager の受け取り箱に、かんばんの写しを置く。
    fn write_board(&self, db: &Db) -> Result<()> {
        let Some(m) = db.session("manager")?.filter(|s| s.ended_at.is_none()) else {
            return Ok(());
        };
        let workers: Vec<_> = db
            .live_sessions()?
            .into_iter()
            .filter(|s| s.role == "worker")
            .map(|s| {
                let st = SessionBox::new(&s.box_dir).read_status().ok().flatten();
                json!({ "name": s.name, "card": s.card, "profile": s.profile, "workdir": s.workdir,
                        "state": st.map(|x| x.state) })
            })
            .collect();
        let cards: Vec<_> = db
            .cards()?
            .into_iter()
            .filter(|c| c.column != Column::Done)
            .map(|c| json!({ "id": c.id, "title": c.title, "column": c.column, "assignee": c.assignee, "note": c.note }))
            .collect();
        // 起動を依頼してよい組み合わせと上限（規則ファイルの写し。読めないときは載せない）
        let allowed = Rules::load(&self.paths.rules()).ok().map(|r| {
            json!({
                "workers": r.workers.iter().map(|w| json!({
                    "name": w.name, "profile": w.profile, "workdirs": w.workdirs, "skip_permissions": w.skip_permissions, "browser_sites": w.browser_sites,
                    "host_exec": w.host_exec,
                    "dockerfile": self.paths.read_profile(&w.profile),
                    "model": w.model,
                    "memory": w.name.as_deref().map(|n| Paths::read_text(&self.paths.memory(n))),
                })).collect::<Vec<_>>(),
                "max_workers": r.limits.max_workers,
                "running_workers": workers.len(),
                "max_starts_per_day": r.limits.max_starts_per_day,
                "started_today": db.starts_today().unwrap_or(0),
            })
        });
        // 今の設定（request_settings_change で変えるときの元。トークンは載せない）
        let settings = Rules::load(&self.paths.rules()).ok().map(|r| {
            json!({
                "common": Paths::read_text(&self.paths.common()),
                "manager_model": r.manager.model,
                "patrol_minutes": r.patrol_minutes,
                "patrol_days": r.patrol_days,
                "patrol_hours": r.patrol_hours,
                "watches": r.watches,
                "max_workers": r.limits.max_workers,
                "max_starts_per_day": r.limits.max_starts_per_day,
            })
        });
        write_json_atomic(
            &SessionBox::new(&m.box_dir).board_path(),
            &json!({
                "cards": cards,
                "workers": workers,
                "allowed": allowed,
                "settings": settings,
                "shared_dirs": db.grants().unwrap_or_default(),
            }),
        )
    }

    // ------------------------------------------------------------------
    // 人の操作
    // ------------------------------------------------------------------

    pub fn create_card(&self, title: &str, detail: &str) -> Result<i64> {
        let g = self.inner.lock().unwrap();
        let db = &g.0;
        let id = db.create_card(title, Some("あなた"), Column::Inbox, "あなた")?;
        let body = if detail.trim().is_empty() {
            format!("あなたの主人から頼みごとです（カード #{id}）: {title}")
        } else {
            format!("あなたの主人から頼みごとです（カード #{id}）: {title}\n\n{detail}")
        };
        self.notice(db, "manager", &body, Some(id))?;
        self.write_board(db)?;
        Ok(id)
    }

    pub fn move_card(&self, id: i64, column: Column) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        if !set_card(db, mem, id, Some(column), None, None, "あなた")? {
            bail!("カード #{id} はありません");
        }
        // 完了にしたカードは、そのままアーカイブに入れる（かんばんに完了の列は出さない）
        if column == Column::Done {
            db.archive_cards(&[id], "あなた")?;
            db.log(&format!("カード #{id} を完了にして、アーカイブした"))?;
        }
        self.notice(
            db,
            "manager",
            &format!(
                "あなたの主人がカード #{id} を「{}」に動かしました",
                column.label()
            ),
            Some(id),
        )?;
        self.write_board(db)?;
        Ok(())
    }

    pub fn send_back(&self, id: i64, reason: &str) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        if !set_card(
            db,
            mem,
            id,
            Some(Column::Arranging),
            None,
            Some(&format!("差し戻し: {reason}")),
            "あなた",
        )? {
            bail!("カード #{id} はありません");
        }
        self.notice(
            db,
            "manager",
            &format!("あなたの主人がカード #{id} を差し戻しました: {reason}"),
            Some(id),
        )?;
        self.write_board(db)?;
        Ok(())
    }

    pub fn approve(&self, approval: i64) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        let a = db
            .take_approval(approval)?
            .context("その承認待ちはありません")?;
        let rules = self.rules(mem);
        let res = match &a.request {
            Request::StartWorker {
                work_type,
                profile,
                workdir,
                name,
                card,
                instruction,
                model,
                extra_dirs,
            } => {
                if !name.starts_with("worker-") {
                    Err(anyhow::anyhow!("ワーカーの名前は worker- で始める"))
                } else {
                    // 規則に書かれた組み合わせなら、その権限とモデルで動かす。書かれていなければ確認ありで動かす
                    let rule = rules.find_worker(work_type.as_deref(), profile, workdir).ok();
                    let skip = rule.is_some_and(|w| w.skip_permissions);
                    let model = model.clone().or_else(|| rule.and_then(|w| w.model.clone()));
                    // プロファイルは、作業種別のもの。作業ディレクトリが範囲外でも、名前で頼まれた作業種別があればそのプロファイル。
                    // どちらも無ければ（作業種別が消された・古い manager の依頼）、依頼のプロファイル
                    let named = work_type.as_deref().and_then(|t| {
                        rules.workers.iter().find(|w| w.name.as_deref() == Some(t))
                    });
                    let profile = rule
                        .or(named)
                        .map_or(profile.as_str(), |w| w.profile.as_str());
                    if profile.is_empty() {
                        Err(anyhow::anyhow!(
                            "プロファイルが分からないので、{name} を起動できません（作業種別が無くなっています）"
                        ))
                    } else {
                        self.start_worker(
                            db,
                            mem,
                            rule.and_then(|w| w.name.as_deref()),
                            profile,
                            workdir,
                            name,
                            *card,
                            instruction,
                            skip,
                            model.as_deref(),
                            extra_dirs,
                            Some(&a.from),
                        )
                        .map(|_| ())
                    }
                }
            }
            Request::AddWorkType {
                name,
                profile,
                workdirs,
                skip_permissions,
                model,
                ..
            } => self
                .add_work_type(name, profile, workdirs, *skip_permissions, model.clone())
                .map(|()| {
                    let _ = db.add_chat(APP_NAME, &format!("作業種別「{name}」を登録しました"));
                }),
            Request::ChangeProfile {
                profile,
                dockerfile,
                ..
            } => self.change_profile(&rules, profile, dockerfile).map(|()| {
                let _ = db.add_chat(
                    APP_NAME,
                    &format!(
                        "プロファイル {profile} の Dockerfile を書き換えました（次にそのプロファイルのコンテナを作るときに、イメージが作り直されます）"
                    ),
                );
            }),
            Request::ChangeSettings { .. } => {
                // 承認までに設定が変わっていてもよいよう、今の設定に当て直す
                let patch = settings::SettingsPatch::from_request(&a.request).unwrap();
                self.plan_settings(&patch).and_then(|planned| {
                    let desc = planned.description.clone();
                    self.apply_settings(db, planned)?;
                    let _ = db.add_chat(APP_NAME, &format!("設定を変えました。\n{desc}"));
                    Ok(())
                })
            }
            _ => Err(anyhow::anyhow!("この依頼は承認で実行できない")),
        };
        match res {
            Ok(()) => {
                db.log(&format!("あなたが {} の依頼を承認した", a.from))?;
                self.notice(
                    db,
                    &a.from,
                    &format!(
                        "依頼が承認され、実行しました: {}",
                        describe_request(&a.request)
                    ),
                    a.card,
                )?;
            }
            Err(e) => {
                db.log(&format!("承認した依頼を実行できなかった: {e:#}"))?;
                self.notice(
                    db,
                    &a.from,
                    &format!("依頼は承認されましたが、実行できませんでした: {e:#}"),
                    a.card,
                )?;
                self.write_board(db)?;
                return Err(e);
            }
        }
        self.write_board(db)?;
        Ok(())
    }

    pub fn reject(&self, approval: i64, reason: &str) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        let a = db
            .take_approval(approval)?
            .context("その承認待ちはありません")?;
        if let Some(c) = a.card {
            set_card(
                db,
                mem,
                c,
                Some(Column::Arranging),
                None,
                Some(&format!("却下: {reason}")),
                "あなた",
            )?;
        }
        db.log(&format!("あなたが {} の依頼を却下した", a.from))?;
        if let Request::ChangeProfile { profile, .. } = &a.request {
            db.add_chat(
                APP_NAME,
                &format!("プロファイル {profile} の書き換えを却下しました: {reason}"),
            )?;
        }
        if let Request::AddWorkType { name, .. } = &a.request {
            db.add_chat(
                APP_NAME,
                &format!("作業種別「{name}」の登録を却下しました: {reason}"),
            )?;
        }
        if let Request::ChangeSettings { .. } = &a.request {
            db.add_chat(APP_NAME, &format!("設定の変更を却下しました: {reason}"))?;
        }
        self.notice(
            db,
            &a.from,
            &format!("依頼は却下されました: {reason}"),
            a.card,
        )?;
        self.write_board(db)?;
        Ok(())
    }

    pub fn stop_session(&self, name: &str) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        if self.stop_pending(db, mem, name, "あなた")? {
            if name != "manager" {
                self.notice(
                    db,
                    "manager",
                    &format!("あなたの主人が、準備中の {name} を止めました"),
                    None,
                )?;
            }
            return Ok(());
        }
        let s = db
            .session(name)?
            .filter(|s| s.ended_at.is_none())
            .with_context(|| format!("{name} は動いていません"))?;
        self.runtime.kill_session(&s.container, name)?;
        db.end_session(name)?;
        self.collect_memory(db, &s);
        self.release_space(db, &s);
        db.log(&format!("あなたが {name} を止めた"))?;
        if s.role == "worker" {
            self.notice(
                db,
                "manager",
                &format!("あなたの主人が {name} を止めました"),
                s.card,
            )?;
        }
        self.write_board(db)?;
        Ok(())
    }

    /// 完了したカードをアーカイブする（人の操作）。ids が空なら、完了の列のカードをすべて。
    pub fn archive_cards(&self, ids: &[i64]) -> Result<usize> {
        let g = self.inner.lock().unwrap();
        let db = &g.0;
        let ids: Vec<i64> = if ids.is_empty() {
            db.cards()?
                .into_iter()
                .filter(|c| c.column == Column::Done)
                .map(|c| c.id)
                .collect()
        } else {
            ids.to_vec()
        };
        let n = db.archive_cards(&ids, "あなた")?;
        if n > 0 {
            db.log(&format!("完了したカードを {n} 枚アーカイブした"))?;
        }
        Ok(n)
    }

    /// カードを削除する（人の操作）。完了でなくても消せる。manager に知らせる。
    pub fn delete_card(&self, id: i64) -> Result<()> {
        let g = self.inner.lock().unwrap();
        let db = &g.0;
        let title = db
            .card(id)?
            .map(|c| c.title)
            .or_else(|| {
                db.archived_cards()
                    .ok()?
                    .into_iter()
                    .find(|(c, _)| c.id == id)
                    .map(|(c, _)| c.title)
            })
            .with_context(|| format!("カード #{id} はありません"))?;
        db.delete_card(id, "あなた")?;
        db.log(&format!("あなたがカード #{id}「{title}」を削除した"))?;
        self.notice(
            db,
            "manager",
            &format!("あなたの主人がカード #{id}「{title}」を削除しました。このカードの作業は、もう進めなくてかまいません"),
            None,
        )?;
        self.write_board(db)?;
        Ok(())
    }

    /// アーカイブから戻す（人の操作）。完了の列に戻る。
    pub fn unarchive_card(&self, id: i64) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        if !db.unarchive_card(id, "あなた")? {
            bail!("カード #{id} はアーカイブにありません");
        }
        // 完了の列は出さないので、完了のカードは「確認」に戻す
        if db.card(id)?.is_some_and(|c| c.column == Column::Done) {
            set_card(db, mem, id, Some(Column::Review), None, None, "あなた")?;
        }
        self.write_board(db)?;
        Ok(())
    }

    /// アーカイブしたカードと、アーカイブした時刻。
    pub fn archived_cards(&self) -> Result<Vec<ArchivedCard>> {
        let g = self.inner.lock().unwrap();
        Ok(g.0
            .archived_cards()?
            .into_iter()
            .map(|(card, archived_at)| ArchivedCard { card, archived_at })
            .collect())
    }

    pub fn card_history(&self, id: i64) -> Result<Vec<(String, String, String)>> {
        self.inner.lock().unwrap().0.card_events(id)
    }

    /// カードを開いた画面に出す、そのカードの会話。
    pub fn card_chat(&self, id: i64) -> Result<Vec<ChatEntry>> {
        self.inner.lock().unwrap().0.card_chat(id)
    }

    /// カード1枚（アーカイブしたものも）。チャットのリンクから開くのに使う。
    pub fn card_get(&self, id: i64) -> Result<Card> {
        self.inner
            .lock()
            .unwrap()
            .0
            .card(id)?
            .with_context(|| format!("カード #{id} はありません"))
    }

    /// 画面を開くためのコマンド。
    pub fn attach_command(&self, name: &str) -> Result<(String, Vec<String>, String)> {
        let g = self.inner.lock().unwrap();
        let s =
            g.0.session(name)?
                .filter(|s| s.ended_at.is_none())
                .with_context(|| format!("{name} は動いていません"))?;
        // 専用のコンテナで動くワーカーは、そのコンテナを作ったフォルダー（space）から koya attach する
        let dir = s.space.as_deref().unwrap_or(&s.workdir);
        Ok(self.runtime.attach_command(&s.profile, dir, name))
    }

    /// 今の設定（人の操作）。
    pub fn setup(&self) -> Result<SetupView> {
        let rules = Rules::load(&self.paths.rules())?;
        Ok(SetupView {
            work_types: rules
                .workers
                .iter()
                .map(|w| WorkType {
                    name: w.name.clone().unwrap_or_else(|| w.profile.clone()),
                    profile: w.profile.clone(),
                    workdirs: w.workdirs.clone(),
                    skip_permissions: w.skip_permissions,
                    model: w.model.clone(),
                    memory: w
                        .name
                        .as_deref()
                        .map(|n| Paths::read_text(&self.paths.memory(n))),
                    browser_sites: w.browser_sites.clone(),
                    host_exec: w.host_exec,
                })
                .collect(),
            common: Paths::read_text(&self.paths.common()),
            manager_model: rules.manager.model.clone(),
            token_set: self.paths.read_token()?.is_some(),
            manager_workdir: self.manager_workdir(&rules)?,
            data_dir: self.paths.data.display().to_string(),
            rules_path: self.paths.rules().display().to_string(),
            watches: rules.watches.clone(),
            patrol: PatrolSetting {
                minutes: rules.patrol_minutes,
                days: rules.patrol_days.clone(),
                hours: rules.patrol_hours.clone(),
            },
            max_workers: rules.limits.max_workers,
        })
    }

    /// 設定を保存する（人の操作）。規則ファイルの作業種別（workers）を置き換え、トークンを書く。
    pub fn save_setup(&self, input: SetupInput) -> Result<()> {
        let g = self.inner.lock().unwrap();
        self.save_setup_inner(&g.0, input)
    }

    /// 作業種別を、規則ファイルの形にして確かめる（書かない）。
    fn build_workers(&self, work_types: &[WorkType]) -> Result<Vec<banto_core::rules::WorkerRule>> {
        let mut workers: Vec<banto_core::rules::WorkerRule> = Vec::new();
        for (i, t) in work_types.iter().enumerate() {
            let name = t.name.trim();
            if name.is_empty() {
                bail!("{} 行目の作業種別に名前がありません", i + 1);
            }
            if workers.iter().any(|w| w.name.as_deref() == Some(name)) {
                bail!("作業種別「{name}」が2つあります");
            }
            let mut w = work_type_rule(
                name,
                t.profile.trim(),
                &t.workdirs,
                t.skip_permissions,
                t.model.clone(),
            )?;
            w.browser_sites = norm_sites(&t.browser_sites)
                .with_context(|| format!("作業種別「{name}」の開いてよいサイト"))?;
            w.host_exec = t.host_exec;
            for d in &w.workdirs {
                self.paths.check_workdir(d)?;
            }
            workers.push(w);
        }
        for t in work_types {
            if t.memory.as_ref().is_some_and(|m| m.len() > MEMORY_LIMIT) {
                bail!(
                    "作業種別「{}」の覚え書きが大きすぎます（{}KB まで）",
                    t.name.trim(),
                    MEMORY_LIMIT / 1024
                );
            }
        }
        Ok(workers)
    }

    /// 設定を保存する（設定の画面と、承認したチャットからの設定の変更）。
    fn save_setup_inner(&self, db: &Db, input: SetupInput) -> Result<()> {
        let workers = self.build_workers(&input.work_types)?;
        // 読めない規則ファイルは上書きしない（人が書いた内容を消さないため）
        let mut rules = Rules::load(&self.paths.rules())?;
        rules.workers = workers;
        if let Some(ws) = &input.watches {
            rules.watches = check_watches(ws)?;
        }
        // 見張りが使う作業種別が無くなっていないか（名前を変えた・消したとき）
        for w in &rules.watches {
            if !rules
                .workers
                .iter()
                .any(|x| x.name.as_deref() == Some(w.work_type.as_str()))
            {
                bail!(
                    "見張り「{}」が使う作業種別「{}」がありません（見張りの作業種別も直してください）",
                    w.name,
                    w.work_type
                );
            }
        }
        if let Some(n) = input.max_workers {
            if n < 1 {
                bail!("同時に動かすワーカーの上限は 1 以上にしてください");
            }
            rules.limits.max_workers = n;
        }
        if let Some(p) = &input.patrol {
            rules.patrol_minutes = p.minutes;
            rules.patrol_days = banto_core::rules::normalize_days(&p.days)?;
            rules.patrol_hours = banto_core::rules::normalize_hours(p.hours.as_deref().unwrap_or(""))?;
        }
        let manager_model = norm_model(input.manager_model.clone()).context("manager")?;
        let model_changed = rules.manager.model != manager_model;
        rules.manager.model = manager_model;
        self.paths.write_rules(&rules)?;
        if model_changed {
            self.switch_manager_model(db, rules.manager.model.as_deref())?;
        }
        for w in &rules.workers {
            self.paths.ensure_profile(&w.profile)?;
        }
        if let Some(c) = &input.common {
            fs::write(self.paths.common(), c)?;
        }
        // 人が直した覚え書き（前の版は history に残す）
        for t in &input.work_types {
            let Some(m) = &t.memory else { continue };
            let path = self.paths.memory(t.name.trim());
            let current = Paths::read_text(&path);
            if current == *m {
                continue;
            }
            if m.len() > MEMORY_LIMIT {
                bail!(
                    "作業種別「{}」の覚え書きが大きすぎます（{}KB まで）",
                    t.name.trim(),
                    MEMORY_LIMIT / 1024
                );
            }
            fs::create_dir_all(self.paths.memory_dir().join("history"))?;
            if !current.is_empty() {
                fs::write(
                    self.paths.memory_dir().join("history").join(format!(
                        "{}-{}.md",
                        short_hash(t.name.trim()),
                        now().format("%Y%m%d-%H%M%S")
                    )),
                    &current,
                )?;
            }
            fs::write(&path, m)?;
        }
        if let Some(t) = input
            .token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            if t.chars().any(char::is_whitespace) {
                bail!("トークンに空白や改行が入っています");
            }
            fs::write(self.paths.token(), format!("{t}\n"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(self.paths.token(), fs::Permissions::from_mode(0o600))?;
            }
        }
        db.log("設定を保存した")?;
        Ok(())
    }

    /// プロファイルの Dockerfile を書き換える。人が承認したときに呼ぶ（承認までに規則が変わっていてもよいよう、確かめ直す）。
    fn change_profile(&self, rules: &Rules, profile: &str, dockerfile: &str) -> Result<()> {
        check_profile_change(rules, profile, dockerfile)?;
        let path = self
            .paths
            .profile_path(profile)
            .context("koya のプロファイルの置き場所が分からない")?;
        fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, dockerfile)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// manager のモデルを変える（人の操作）。規則ファイルに書き、動いている manager はその場で切り替える。
    pub fn set_manager_model(&self, model: Option<String>) -> Result<()> {
        let g = self.inner.lock().unwrap();
        let db = &g.0;
        let model = norm_model(model)?;
        let mut rules = Rules::load(&self.paths.rules())?;
        if rules.manager.model == model {
            return Ok(());
        }
        rules.manager.model = model;
        self.paths.write_rules(&rules)?;
        self.switch_manager_model(db, rules.manager.model.as_deref())
    }

    /// 動いている manager のモデルを、Claude Code の /model でその場で切り替える。
    /// 既定に戻すとき（None）は、次に manager を起動したときから。
    fn switch_manager_model(&self, db: &Db, model: Option<&str>) -> Result<()> {
        let live = db.session("manager")?.filter(|s| s.ended_at.is_none());
        match (live, model) {
            (Some(s), Some(m)) => {
                self.runtime
                    .send_line(&s.container, "manager", &format!("/model {m}"))?;
                db.add_chat(
                    APP_NAME,
                    &format!("manager のモデルを {m} に切り替えました"),
                )?;
            }
            (Some(_), None) => {
                db.add_chat(
                    APP_NAME,
                    "manager のモデルを既定に戻しました（次に manager を起動したときから）",
                )?;
            }
            (None, Some(m)) => {
                db.add_chat(
                    APP_NAME,
                    &format!("manager のモデルを {m} にしました（次の起動から）"),
                )?;
            }
            (None, None) => {}
        }
        db.log(&format!(
            "manager のモデルを {} にした",
            model.unwrap_or("既定")
        ))?;
        Ok(())
    }

    /// 作業種別を規則ファイルに足す（同じ名前があれば置き換える）。人が承認したときに呼ぶ。
    fn add_work_type(
        &self,
        name: &str,
        profile: &str,
        workdirs: &[String],
        skip_permissions: bool,
        model: Option<String>,
    ) -> Result<()> {
        let mut w = work_type_rule(
            name.trim(),
            profile.trim(),
            workdirs,
            skip_permissions,
            model,
        )?;
        for d in &w.workdirs {
            self.paths.check_workdir(d)?;
        }
        let mut rules = Rules::load(&self.paths.rules())?;
        // 同じ名前を登録し直すときも、開いてよいサイトとホストの内線の許しは引き継ぐ（作業種別の登録の依頼では変えない）
        if let Some(old) = rules
            .workers
            .iter()
            .find(|x| x.name.as_deref() == w.name.as_deref())
        {
            w.browser_sites = old.browser_sites.clone();
            w.host_exec = old.host_exec;
        }
        rules
            .workers
            .retain(|x| x.name.as_deref() != w.name.as_deref());
        rules.workers.push(w);
        self.paths.write_rules(&rules)?;
        self.paths.ensure_profile(profile.trim())?;
        Ok(())
    }

    /// チャットで manager に話しかける（人の操作）。manager が動いていなければ起動する。
    /// 発言の中に書かれたフォルダーは、ワーカーに読むだけで見せてよいものとして覚え、manager に伝える。
    /// `card` は、カードを開いた画面（またはチャットをそのカードに絞ったとき）から書いたときのカード番号。
    /// そのカードの話として残し、manager にもカード番号を付けて届ける。
    /// `answering` は、質問の欄（ask_master）から答えたときの、その質問のチャットの番号。その欄だけを閉じるために残す。
    pub fn chat_send(&self, text: &str, card: Option<i64>, answering: Option<i64>) -> Result<()> {
        let text = text.trim();
        if text.is_empty() {
            bail!("何も書かれていません");
        }
        let mut dirs_ok: Vec<String> = Vec::new();
        // 発言の中に書かれたフォルダーを、主人が見せてよいとしたものとして扱う
        let mut refused = Vec::new();
        for d in dirs_in_text(text) {
            if dirs_ok.iter().any(|x| same_path(x, &d)) {
                continue;
            }
            match self.paths.check_shareable(&d) {
                Ok(()) => dirs_ok.push(d),
                Err(e) => refused.push(format!("{e:#}")),
            }
        }
        let list = dirs_ok
            .iter()
            .map(|d| format!("- {d}"))
            .collect::<Vec<_>>()
            .join("\n");
        // チャットに残す文と、manager に届ける文（道具の使い方を添える）
        let (shown, to_manager) = if dirs_ok.is_empty() {
            (text.to_string(), text.to_string())
        } else {
            (
                format!("{text}\n\n見せるフォルダー（読むだけ）:\n{list}"),
                format!(
                    "{text}\n\n主人が見せてよいとしたフォルダー（ワーカーに読むだけで見せる。request_start_worker の extra_dirs に書く）:\n{list}"
                ),
            )
        };
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        if let Some(c) = card
            && db.card(c)?.is_none()
        {
            bail!("カード #{c} はありません");
        }
        for d in &dirs_ok {
            db.add_grant(d)?;
        }
        db.add_chat_with(MASTER, shown.trim(), card, &[], answering)?;
        for r in &refused {
            db.add_chat_on(APP_NAME, r, card)?;
        }
        let live = db.session("manager")?.is_some_and(|s| s.ended_at.is_none());
        if !live && !mem.pending.contains_key("manager") {
            match self.start_manager_session(db, mem) {
                Ok(Begun::Started) => {}
                Ok(Begun::Preparing) => {
                    db.add_chat(APP_NAME, "manager のコンテナを準備しています")?;
                }
                Err(e) => {
                    db.add_chat(APP_NAME, &format!("manager を起動できませんでした: {e:#}"))?;
                    return Err(e);
                }
            }
        }
        // 準備中でも受け取り箱はあるので、置いておく（起動したら読む）
        let mbox = match db.session("manager")?.filter(|s| s.ended_at.is_none()) {
            Some(s) => SessionBox::new(&s.box_dir),
            None => mem
                .pending
                .get("manager")
                .map(|p| p.sbox.clone())
                .context("manager がいない")?,
        };
        // カードの話なら、本文の頭にも書く（manager が読み落とさないように。card 欄にも入れる）
        let to_manager = match card {
            Some(c) => format!("（カード #{c} についての発言）\n{}", to_manager.trim()),
            None => to_manager.trim().to_string(),
        };
        mbox.put_inbox(&Message::message(MASTER, "manager", &to_manager, card))?;
        self.write_board(db)?;
        Ok(())
    }

    pub fn overview(&self) -> Result<Overview> {
        let mut g = self.inner.lock().unwrap();
        let (db, mem) = &mut *g;
        // 読めるかを確かめ、読めないときは rules_error に残す
        let _ = self.rules(mem);
        let sessions = db
            .live_sessions()?
            .into_iter()
            .map(|s| {
                let sbox = SessionBox::new(&s.box_dir);
                let st = sbox.read_status().ok().flatten();
                SessionView {
                    preparing: None,
                    host_line: mem.lines.get(&s.name).map(|(n, _)| *n),
                    model: s.model.clone(),
                    unread: sbox.list_inbox().map(|v| v.len()).unwrap_or(0),
                    state: st.as_ref().map(|x| x.state),
                    state_label: st
                        .as_ref()
                        .map(|x| x.state.label())
                        .unwrap_or("起動中")
                        .into(),
                    detail: st.and_then(|x| x.detail),
                    name: s.name,
                    role: s.role,
                    profile: s.profile,
                    workdir: s.workdir,
                    card: s.card,
                }
            })
            .collect::<Vec<_>>();
        // 準備中のセッションも出す（「画面」から準備の端末につなげる）
        let mut sessions = sessions;
        for p in mem.pending.values() {
            let l = &p.launch;
            sessions.push(SessionView {
                name: l.name.clone(),
                role: l.role.clone(),
                profile: l.profile.clone(),
                workdir: l.workdir.clone(),
                card: l.card,
                state: None,
                state_label: if p.waiting {
                    "準備で入力待ち"
                } else {
                    "準備中"
                }
                .into(),
                detail: Some(crate::prep::tail_text(p.prep.as_ref(), 1)).filter(|t| !t.is_empty()),
                unread: p.sbox.list_inbox().map(|v| v.len()).unwrap_or(0),
                model: l.model.clone(),
                preparing: Some(if p.waiting { "waiting" } else { "running" }.into()),
                host_line: None,
            });
        }
        Ok(Overview {
            // かんばんに出す列。受付・手配中は準備中の知らせに、完了はアーカイブに回す（設計書 4.8）
            columns: BOARD_COLUMNS
                .iter()
                .map(|c| ColumnView {
                    id: *c,
                    label: c.label(),
                })
                .collect(),
            cards: db.cards()?,
            sessions,
            approvals: db.approvals()?,
            log: db.recent_log(50)?,
            data_dir: self.paths.data.display().to_string(),
            rules_path: self.paths.rules().display().to_string(),
            rules_error: mem.rules_error.clone(),
            manager_configured: true,
            token_set: self.paths.read_token().ok().flatten().is_some(),
            chat: db.recent_chat(200)?,
            card_ids: db.card_ids()?,
            browser_waits: {
                let mut v: Vec<BrowserWait> = mem.browser_waits.values().cloned().collect();
                v.sort_by(|a, b| a.at.cmp(&b.at));
                v
            },
            manager_model: Rules::load(&self.paths.rules())
                .ok()
                .and_then(|r| r.manager.model),
        })
    }
}

/// 開いてよいサイトをそろえる（ホスト名だけにし、重なりを除く）。広すぎるもの（トップレベルだけ）は断る。
fn norm_sites(sites: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for s in sites {
        let n = banto_core::browser::normalize_site(s);
        if n.is_empty() {
            continue;
        }
        if !n.contains('.') && n != "localhost" {
            bail!("{s} は広すぎます（例: example.go.jp のように、ホスト名で書いてください）");
        }
        if n.chars()
            .any(|c| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        {
            bail!("{s} はホスト名として読めません");
        }
        if !out.contains(&n) {
            out.push(n);
        }
    }
    Ok(out)
}

/// 文の中に書かれたフォルダーのパスのうち、実際にあるもの（ドライブのルートなど、広すぎるものは除く）。
/// 引用符・かぎかっこ・バッククォートで囲んだもの（空白を含めてよい）と、囲まずに書いたもの（空白などで区切る）を拾う。
/// 囲まずに書いたパスの後ろに言葉が続くとき（「D:\a\bにある」）は、あるフォルダーになるまで後ろから削る。
/// ネットワーク上のパス（\\server\share\...）も拾う（koya v0.17.0 から、追加でも見せられる）。
fn dirs_in_text(text: &str) -> Vec<String> {
    const QUOTES: [(char, char); 5] = [
        ('`', '`'),
        ('"', '"'),
        ('「', '」'),
        ('『', '』'),
        ('\'', '\''),
    ];
    const STOP: &[char] = &[
        '"', '\'', '`', '「', '」', '『', '』', '（', '）', '(', ')', '<', '>', '|', '、', '。',
        '，', ',', '*', '?',
    ];
    let mut out: Vec<String> = Vec::new();
    let mut push = |p: &str| {
        let p = p.trim();
        if !out.iter().any(|x| same_path(x, p)) {
            out.push(p.to_string());
        }
    };
    let chars: Vec<char> = text.chars().collect();
    // 囲んだもの
    for (open, close) in QUOTES {
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == open
                && let Some(j) = chars[i + 1..].iter().position(|&c| c == close)
            {
                let inner: String = chars[i + 1..i + 1 + j].iter().collect();
                if looks_path(inner.trim()) && dir_ok(inner.trim()) {
                    push(&inner);
                }
                i += j + 2;
                continue;
            }
            i += 1;
        }
    }
    // 囲まずに書いたもの
    let mut i = 0;
    while i < chars.len() {
        let prev = if i == 0 { None } else { Some(chars[i - 1]) };
        let drive = chars[i].is_ascii_alphabetic()
            && chars.get(i + 1) == Some(&':')
            && matches!(chars.get(i + 2), Some('\\') | Some('/'))
            && !prev.is_some_and(|c| c.is_ascii_alphanumeric());
        let posix = !cfg!(windows)
            && chars[i] == '/'
            && chars.get(i + 1) != Some(&'/')
            && prev.is_none_or(|c| c.is_whitespace() || STOP.contains(&c) || !c.is_ascii());
        let unc = chars[i] == '\\'
            && chars.get(i + 1) == Some(&'\\')
            && prev.is_none_or(|c| c.is_whitespace() || STOP.contains(&c) || !c.is_ascii());
        if !(drive || posix || unc) {
            i += 1;
            continue;
        }
        let end = chars[i..]
            .iter()
            .position(|c| c.is_whitespace() || STOP.contains(c))
            .map_or(chars.len(), |n| i + n);
        let mut cand: String = chars[i..end].iter().collect();
        // ネットワーク上のパスは、共有（\\server\share）につながらなければ削って試さない（つながらないサーバーで何度も待たない）
        if unc && !unc_share(&cand).is_some_and(|r| dir_ok(&r)) {
            i = end.max(i + 1);
            continue;
        }
        for _ in 0..80 {
            if !looks_path(&cand) {
                break;
            }
            if dir_ok(&cand) {
                push(&cand);
                break;
            }
            cand.pop();
        }
        i = end.max(i + 1);
    }
    out
}

/// パスの形をしているか（ドライブ・ルートだけのものは除く）。
fn looks_path(p: &str) -> bool {
    let t = p.trim_end_matches(['\\', '/']);
    let b = t.as_bytes();
    let drive = b.len() > 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/');
    let posix = !cfg!(windows) && t.len() > 1 && t.starts_with('/') && !t.starts_with("//");
    // ネットワーク上のパスは、共有（\\server\share）まであるもの
    let unc = t.starts_with("\\\\")
        && t[2..].split('\\').filter(|x| !x.is_empty()).count() >= 2;
    drive || posix || unc
}

/// ネットワーク上のパスの、共有のところ（\\server\share）。
fn unc_share(p: &str) -> Option<String> {
    let parts: Vec<&str> = p
        .strip_prefix("\\\\")?
        .split('\\')
        .filter(|x| !x.is_empty())
        .take(2)
        .collect();
    (parts.len() == 2).then(|| format!("\\\\{}\\{}", parts[0], parts[1]))
}

/// あるフォルダーか。
fn dir_ok(p: &str) -> bool {
    Path::new(p.trim()).is_dir()
}

/// tmux の中で動かすコマンド（設計書 4.6）。
/// 前の会話の続きで起動するときの指定。
#[derive(Debug, Clone, PartialEq)]
pub struct Resume {
    /// 会話の番号（claude --resume に渡す）
    pub session: String,
    /// 指示文を、記録したものではなく今のもので作り直させるか（claude --system-prompt-snapshot off。2.1.257 から）
    pub fresh_prompt: bool,
}

/// `--system-prompt-snapshot` が使える Claude Code の版か（2.1.257 から）。
fn snapshot_flag_supported(version: &str) -> bool {
    let v: Vec<u64> = version
        .split_whitespace()
        .next()
        .unwrap_or("")
        .split('.')
        .map(|x| x.parse().unwrap_or(0))
        .collect();
    v.len() >= 3 && (v[0], v[1], v[2]) >= (2, 1, 257)
}

pub fn session_command(
    name: &str,
    role: &str,
    skip_permissions: bool,
    model: Option<&str>,
    resume: Option<&Resume>,
) -> Vec<String> {
    let b = format!("/banto/{name}");
    let mut v: Vec<String> = vec![
        "env".into(),
        format!("BANTO_NAME={name}"),
        format!("BANTO_ROLE={role}"),
        format!("BANTO_BOX={b}"),
        "claude".into(),
        "--mcp-config".into(),
        format!("{b}/mcp.json"),
        "--settings".into(),
        format!("{b}/settings.json"),
    ];
    if skip_permissions {
        v.push("--dangerously-skip-permissions".into());
    }
    if let Some(m) = model {
        v.push("--model".into());
        v.push(m.into());
    }
    // manager には役割の指示、ワーカーには役割・共通の指示・作業種別の覚え書き
    v.push("--append-system-prompt-file".into());
    v.push(format!("{b}/prompt.md"));
    if let Some(r) = resume {
        v.push("--resume".into());
        v.push(r.session.clone());
        // 続きの会話では、最初に記録した指示文が使われる。今の指示文（と道具の説明）で作り直させる
        if r.fresh_prompt {
            v.push("--system-prompt-snapshot".into());
            v.push("off".into());
        }
    }
    v.push("受け取り箱を確認して".into());
    v
}

/// プロファイルの書き換えの依頼を確かめる。
/// 作業種別に登録されたプロファイルだけ（manager 用は不可）、FROM localhost/koya/claude で始まるものだけを受け付ける。
fn check_profile_change(rules: &Rules, profile: &str, dockerfile: &str) -> Result<()> {
    if profile == "banto-manager" {
        bail!("banto-manager は manager 用なので書き換えられません");
    }
    if !rules.workers.iter().any(|w| w.profile == profile) {
        bail!("プロファイル {profile} は作業種別に登録されていません");
    }
    if dockerfile.len() > 64 * 1024 {
        bail!("Dockerfile が大きすぎます（64KB まで）");
    }
    // 最初の命令（コメント・空行・パーサー指示を除く）が FROM で、最後の FROM（できあがるイメージの土台）が
    // localhost/koya/claude であること。途中の段（FROM golang AS golang など）から COPY --from で取り込むのはよい
    let lines: Vec<&str> = dockerfile
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let is_from = |l: &str| {
        l.split_whitespace()
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("FROM"))
    };
    let first_is_from = lines.first().is_some_and(|l| is_from(l));
    let last_base = lines
        .iter()
        .rfind(|l| is_from(l))
        .and_then(|l| l.split_whitespace().nth(1));
    if !first_is_from || last_base != Some("localhost/koya/claude") {
        bail!(
            "Dockerfile は FROM で始め、最後の FROM を localhost/koya/claude にしてください（Claude Code が入ったイメージにするため。途中の段から COPY --from で取り込むのは構いません）"
        );
    }
    Ok(())
}

/// 2つの文章の行ごとの違い（- は消す行、+ は足す行、2つの空白は変わらない行）。
fn line_diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    // 最長共通部分列の表
    let mut t = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            t[i][j] = if a[i] == b[j] {
                t[i + 1][j + 1] + 1
            } else {
                t[i + 1][j].max(t[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            out.push(format!("  {}", a[i]));
            i += 1;
            j += 1;
        } else if j < b.len() && (i == a.len() || t[i][j + 1] >= t[i + 1][j]) {
            out.push(format!("+ {}", b[j]));
            j += 1;
        } else {
            out.push(format!("- {}", a[i]));
            i += 1;
        }
    }
    out.join("\n")
}

/// 見張りの形を確かめ、前後の空白を除く（作業種別があるかは、保存するときに確かめる）。
fn check_watches(ws: &[WatchRule]) -> Result<Vec<WatchRule>> {
    let mut out: Vec<WatchRule> = Vec::new();
    for w in ws {
        let name = w.name.trim();
        if !banto_core::rules::valid_watch_name(name) {
            bail!(
                "見張りの名前「{name}」は使えません（英数字とハイフン。30文字まで。例: mail、teams）"
            );
        }
        if out.iter().any(|x| x.name == name) {
            bail!("見張り「{name}」が2つあります");
        }
        if w.interval_minutes < 1 {
            bail!("見張り「{name}」の間隔は 1 分以上にしてください");
        }
        if w.instruction.trim().is_empty() {
            bail!("見張り「{name}」に指示がありません");
        }
        out.push(WatchRule {
            name: name.to_string(),
            work_type: w.work_type.trim().to_string(),
            interval_minutes: w.interval_minutes,
            instruction: w.instruction.trim().to_string(),
            paused: w.paused,
        });
    }
    Ok(out)
}

/// 作業種別の名前・プロファイル・作業ディレクトリの形を確かめる（フォルダーがあるかは見ない）。
fn check_work_type(name: &str, profile: &str, workdirs: &[String]) -> Result<()> {
    if name.trim().is_empty() {
        bail!("作業種別の名前がありません");
    }
    let profile = profile.trim();
    if !valid_name(profile) || profile == "banto-manager" {
        bail!(
            "作業種別「{name}」のプロファイル {profile} は使えません（英数字とハイフン。banto-manager は manager 用）"
        );
    }
    if workdirs.iter().all(|d| d.trim().is_empty()) {
        bail!("作業種別「{name}」に作業ディレクトリがありません");
    }
    Ok(())
}

/// 作業種別を規則ファイルの1行にする。フォルダーがあるかも確かめ、重複を除く。
fn work_type_rule(
    name: &str,
    profile: &str,
    workdirs: &[String],
    skip_permissions: bool,
    model: Option<String>,
) -> Result<banto_core::rules::WorkerRule> {
    check_work_type(name, profile, workdirs)?;
    let model = norm_model(model).with_context(|| format!("作業種別「{name}」"))?;
    let mut dirs: Vec<String> = Vec::new();
    for d in workdirs.iter().map(|d| d.trim()).filter(|d| !d.is_empty()) {
        if !Path::new(d).is_dir() {
            bail!("作業種別「{name}」のフォルダー {d} がありません");
        }
        if !dirs.iter().any(|x| same_path(x, d)) {
            dirs.push(d.to_string());
        }
    }
    Ok(banto_core::rules::WorkerRule {
        name: Some(name.to_string()),
        profile: profile.to_string(),
        workdirs: dirs,
        skip_permissions,
        model,
        browser_sites: Vec::new(),
        host_exec: false,
    })
}

/// モデルの指定をそろえる（空なら None）。使えない文字があればエラー。
fn norm_model(m: Option<String>) -> Result<Option<String>> {
    match m.map(|m| m.trim().to_string()).filter(|m| !m.is_empty()) {
        None => Ok(None),
        Some(m) if valid_model(&m) => Ok(Some(m)),
        Some(m) => bail!("モデル {m} は使えません（英数字と . - _ [ ] だけ）"),
    }
}

/// 依頼を、人や manager が読める一文にする。
fn describe_request(r: &Request) -> String {
    match r {
        Request::StartWorker {
            name,
            work_type,
            profile,
            workdir,
            model,
            ..
        } => format!(
            "{name} の起動（{}・{workdir}{}）",
            work_type
                .as_deref()
                .map(|t| format!("作業種別「{t}」"))
                .unwrap_or_else(|| profile.clone()),
            model
                .as_deref()
                .map(|m| format!("・{m}"))
                .unwrap_or_default()
        ),
        Request::StopWorker { name } => format!("{name} の停止"),
        Request::Cleanup { profile, workdir } => format!("{profile}・{workdir} のコンテナの削除"),
        Request::CardCreate { title, .. } => format!("カード「{title}」の起票"),
        Request::CardUpdate { card, .. } => format!("カード #{card} の更新"),
        Request::AddWorkType { name, .. } => format!("作業種別「{name}」の登録"),
        Request::ChangeProfile { profile, .. } => format!("プロファイル {profile} の書き換え"),
        Request::ChangeSettings { .. } => "設定の変更".into(),
    }
}

/// 受け取り箱の中の、秘密の値を一度だけ渡すファイルの名前。
const SECRETS_FILE: &str = ".secrets";

/// 秘密の値を、sh で読める形（KEY='value'）で書く（unix では本人だけ読めるように）。
fn write_secrets(path: &Path, vars: &[(&str, &str)]) -> Result<()> {
    let mut text = String::new();
    for (k, v) in vars {
        // sh の一重引用符の中に入れるので、使える文字を絞る（トークンは英数字と - _ . だけ）
        if !v
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            bail!("{k} に使えない文字が入っています");
        }
        text.push_str(&format!("{k}='{v}'\n"));
    }
    fs::write(path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// セッションのコマンドを、.secrets を読んで消してから動かす形に包む。
fn with_secrets(name: &str, cmd: Vec<String>) -> Vec<String> {
    let mut v: Vec<String> = vec![
        "sh".into(),
        "-c".into(),
        r#"set -a; . "$0"; set +a; rm -f "$0"; exec "$@""#.into(),
        format!("/banto/{name}/{SECRETS_FILE}"),
    ];
    v.extend(cmd);
    v
}

/// コンテナの中の banto-agent の場所（名前を変えずに置いていた前の版のもの。テストと、置けなかったときに使う）。
pub const AGENT_BIN: &str = "/banto-bin/banto-agent";

/// ワーカーに渡す、作業種別で許した道具。
struct Extras {
    /// ブラウザーの道具（4.12）
    browser: bool,
    /// ホストの内線（naisen）の道具（4.14）
    host: bool,
}

/// 受け取り箱に、MCP の設定・hook の設定・指示文を書く。
fn write_session_files(
    sbox: &SessionBox,
    name: &str,
    role: &str,
    skip_permissions: bool,
    worker_prompt: Option<&str>,
    agent_bin: &str,
    Extras { browser, host }: Extras,
) -> Result<()> {
    let b = format!("/banto/{name}");
    let mut env = json!({ "BANTO_NAME": name, "BANTO_ROLE": role, "BANTO_BOX": b });
    if browser {
        // 作業種別に開いてよいサイトがあるワーカーにだけ、ブラウザーの道具を渡す
        env["BANTO_BROWSER"] = json!("1");
    }
    if host {
        // 作業種別でホストの内線を許したワーカーにだけ、その道具を渡す
        env["BANTO_HOST"] = json!("1");
    }
    let mcp = json!({
        "mcpServers": {
            "banto": { "type": "stdio", "command": agent_bin, "args": ["mcp"], "env": env }
        }
    });
    fs::write(
        sbox.root().join("mcp.json"),
        serde_json::to_string_pretty(&mcp)?,
    )?;

    let hook_cmd = format!("{agent_bin} hook");
    let hook = |_: &str| json!([{ "hooks": [{ "type": "command", "command": hook_cmd }] }]);
    let mut hooks = serde_json::Map::new();
    for ev in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "Stop",
        "Notification",
        "SessionEnd",
    ] {
        hooks.insert(ev.into(), hook(ev));
    }
    let mut settings = json!({ "hooks": hooks });
    if role == "manager" {
        // manager の banto の道具は、かんばんと受け取り箱の読み書きと、主人への依頼（承認が要る）だけ。
        // Claude Code の自動の判定（auto モード）に止められないよう、許可済みにする。
        // 依頼の中身が「ホストの内線」「確認なしで動かす」でも、決めるのは主人の承認。
        settings["permissions"] = json!({ "allow": ["mcp__banto"] });
    }
    if skip_permissions {
        // 確認なしで動かすときに最初に出る警告を出さない（規則ファイルで人が許したときだけ）。
        settings["skipDangerousModePermissionPrompt"] = json!(true);
    }
    fs::write(
        sbox.root().join("settings.json"),
        serde_json::to_string_pretty(&settings)?,
    )?;

    let prompt = if role == "manager" {
        MANAGER_PROMPT
    } else {
        worker_prompt.unwrap_or("")
    };
    fs::write(sbox.root().join("prompt.md"), prompt)?;
    Ok(())
}

const MANAGER_PROMPT: &str = include_str!("manager_prompt.md");
const WORKER_PROMPT: &str = include_str!("worker_prompt.md");
/// 受け取り箱の中の、作業種別の覚え書き（ワーカーが書き足す）と、渡したときの中身。
const MEMORY_FILE: &str = "memory.md";
const MEMORY_BASE: &str = ".memory-base";
/// 覚え書きの大きさの上限。これを超えたら取り込まない（膨らみ続けるのを防ぐ）。
const MEMORY_LIMIT: usize = 32 * 1024;

/// 覚え書きがこの大きさを超えたら、足す前に整理させる。
/// 毎回の指示に全文が入るので、上限（取り込みを断る大きさ）よりずっと小さく保つ。
const MEMORY_TIDY: usize = 8 * 1024;

/// 覚え書きの育て方（ワーカーの指示に入れる）。今の大きさが大きければ、整理を先にさせる。
fn memory_rule(name: &str, memory: &str) -> String {
    let size = memory.len();
    let mut t = format!(
        "作業が終わったら、manager に報告する前に `/banto/{name}/{MEMORY_FILE}` を更新します。\n\
         - 書くのは、この作業種別の**どの作業にも**効くことだけです: 作業の進め方・決まり、道具や環境の癖、確かめ方、つまずきやすい点と対処。\n\
         - 書かないもの: 今回の作業の結果や経過、特定の案件・リポジトリ・資料・サービスだけに効く知見、一度きりの事情、トークンやパスワードなどの秘密、主人や顧客の個人情報。\n\
           特定の案件だけに効く知見は、その作業の成果物（作業フォルダーの README など）に残します。同じ案件をまた頼まれたら、そこを読めば足ります。\n\
         - 1件は1〜2行の箇条書きにし、作業ごとの見出しの節は作りません。重複させず、古くなった内容は直すか消します。\n\
         - 書き足すより、今ある行を直して短くするほうを先に考えます。変えることが無ければ、そのままでかまいません。\n\
         - 書き終えたら、報告に「覚え書きを更新した」と一言添えます。\n\
         - 今の覚え書きは {} KB です。{} KB 以下に保ちます（{} KB を超えると取り込まれません）。",
        size.div_ceil(1024),
        MEMORY_TIDY / 1024,
        MEMORY_LIMIT / 1024
    );
    if size > MEMORY_TIDY {
        t.push_str(&format!(
            "\n\n**覚え書きが {} KB を超えています。** 今回は、書き足す前に整理してください: 特定の案件だけに効く節と作業の結果の記録を消し、似た行をまとめて、{} KB 以下にします。整理したことを報告に書きます。",
            MEMORY_TIDY / 1024,
            MEMORY_TIDY / 1024
        ));
    }
    t
}

/// ワーカーに渡す指示を作る。
fn worker_prompt(name: &str, work_type: Option<&str>, common: &str, memory: &str) -> String {
    let common = if common.trim().is_empty() {
        "（まだありません）"
    } else {
        common.trim()
    };
    let (work_type, memory, rule) = match work_type {
        Some(t) => (
            t.to_string(),
            if memory.trim().is_empty() {
                "（まだありません。あなたが最初の覚え書きを書きます）".to_string()
            } else {
                memory.trim().to_string()
            },
            memory_rule(name, memory),
        ),
        None => (
            "（作業種別の外）".to_string(),
            "（この作業は作業種別に当てはまらないので、覚え書きはありません）".to_string(),
            "この作業には覚え書きがありません。".to_string(),
        ),
    };
    WORKER_PROMPT
        .replace("{{name}}", name)
        .replace("{{work_type}}", &work_type)
        .replace("{{common}}", common)
        .replace("{{memory}}", &memory)
        .replace("{{memory_rule}}", &rule)
}

mod host;
mod settings;
#[cfg(test)]
mod tests;
mod watch;
