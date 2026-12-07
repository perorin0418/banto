//! 規則ファイル（rules.yaml。設計書 4.7）。人だけが書き換え、どのコンテナにも渡さない。

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    /// 見回りの間隔（分）。0 なら見回りしない。
    #[serde(default = "default_patrol")]
    pub patrol_minutes: u64,
    /// 見回りする曜日（mon・tue・wed・thu・fri・sat・sun）。空なら毎日。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patrol_days: Vec<String>,
    /// 見回りする時間帯（"09:00-18:00"）。無ければ一日中。終わりが始まりより前なら、日をまたぐ（"22:00-06:00"）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patrol_hours: Option<String>,
    /// 配ってよい宛先。
    #[serde(default)]
    pub routes: Vec<Route>,
    #[serde(default)]
    pub limits: Limits,
    /// manager の依頼で起動してよいワーカーの組み合わせ。
    #[serde(default)]
    pub workers: Vec<WorkerRule>,
    /// manager の設定。
    #[serde(default)]
    pub manager: ManagerRule,
    /// 見張り（メール・Teams などの新着を、決まった間隔でワーカーに確かめさせる。設計書 4.15）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watches: Vec<WatchRule>,
}

/// 見張り。banto は `worker-<name>` を作業種別 `work_type` で常駐させ、間隔ごとに会話を消して指示を送る。
/// 何をどう確かめるか（媒体ごとのやり方）は、指示と作業種別（覚え書き・スキル）に書く。banto は媒体を知らない。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchRule {
    /// 見張りの名前（英数字とハイフン。例: mail、teams）。ワーカーの名前は worker-<name>
    pub name: String,
    /// 起動する作業種別の名前（その作業ディレクトリの1つ目で起動する）
    pub work_type: String,
    /// 確かめる間隔（分。1 以上）
    #[serde(default = "default_watch_minutes")]
    pub interval_minutes: u64,
    /// 毎回送る指示（例: Outlook の受信トレイの新着を確かめ、依頼があれば manager に報告する）
    pub instruction: String,
    /// 止めておくとき true
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
}

fn default_watch_minutes() -> u64 {
    10
}

impl WatchRule {
    /// この見張りのワーカーの名前。
    pub fn worker_name(&self) -> String {
        format!("worker-{}", self.name)
    }
}

/// 見張りの名前として使えるか（ワーカーの名前 worker-<name> にするので、英数字とハイフン）。
pub fn valid_watch_name(name: &str) -> bool {
    valid_name(name) && name.len() <= 30
}

fn default_patrol() -> u64 {
    15
}

/// 曜日の書き方（月曜から）。規則ファイルには英語の略で書く。
pub const DAYS: [(&str, &str); 7] = [
    ("mon", "月"),
    ("tue", "火"),
    ("wed", "水"),
    ("thu", "木"),
    ("fri", "金"),
    ("sat", "土"),
    ("sun", "日"),
];

/// 曜日を、規則ファイルの書き方（mon など）にそろえ、月曜からの順に並べる。「月」「月曜」「Monday」も受け付ける。
pub fn normalize_days(days: &[String]) -> Result<Vec<String>> {
    let mut idx = Vec::new();
    for d in days {
        let d = d.trim();
        if d.is_empty() {
            continue;
        }
        let low = d.to_lowercase();
        let i = DAYS
            .iter()
            .position(|(en, ja)| low.starts_with(en) || d.starts_with(ja))
            .with_context(|| format!("曜日「{d}」が分かりません（mon〜sun か 月〜日 で書く）"))?;
        if !idx.contains(&i) {
            idx.push(i);
        }
    }
    idx.sort_unstable();
    // 全部の曜日は「毎日」と同じなので、空にする
    if idx.len() == DAYS.len() {
        return Ok(Vec::new());
    }
    Ok(idx.into_iter().map(|i| DAYS[i].0.to_string()).collect())
}

/// 時間帯（"09:00-18:00"）を、0 時からの分の組にする。
pub fn parse_hours(s: &str) -> Result<(u32, u32)> {
    let bad = || anyhow::anyhow!("時間帯「{s}」の書き方が正しくありません（例: 09:00-18:00）");
    let (a, b) = s.split_once(['-', '〜', '~']).ok_or_else(bad)?;
    let min = |t: &str| -> Result<u32> {
        let (h, m) = t.trim().split_once(':').ok_or_else(bad)?;
        let (h, m): (u32, u32) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
        // 24:00 は「その日の終わり」として受け付ける
        if m >= 60 || h > 24 || (h == 24 && m != 0) {
            return Err(bad());
        }
        Ok(h * 60 + m)
    };
    let (from, to) = (min(a)?, min(b)?);
    if from == to {
        anyhow::bail!("時間帯「{s}」の始まりと終わりが同じです");
    }
    Ok((from, to))
}

/// 時間帯を決まった形（"09:00-18:00"）にする。空なら None（一日中）。
pub fn normalize_hours(s: &str) -> Result<Option<String>> {
    if s.trim().is_empty() {
        return Ok(None);
    }
    let (a, b) = parse_hours(s)?;
    Ok(Some(format!("{:02}:{:02}-{:02}:{:02}", a / 60, a % 60, b / 60, b % 60)))
}

/// 曜日と時間帯を、人が読む形にする（例: 月〜金の 09:00-18:00）。
pub fn describe_patrol_window(days: &[String], hours: Option<&str>) -> String {
    let d = if days.is_empty() {
        "毎日".to_string()
    } else {
        days.iter()
            .filter_map(|d| DAYS.iter().find(|(en, _)| en == d).map(|(_, ja)| *ja))
            .collect::<Vec<_>>()
            .join("・")
    };
    match hours {
        Some(h) => format!("{d}の {h}"),
        None => format!("{d}の一日中"),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "default_max_workers")]
    pub max_workers: usize,
    #[serde(default = "default_max_starts")]
    pub max_starts_per_day: usize,
}

fn default_max_workers() -> usize {
    4
}
fn default_max_starts() -> usize {
    30
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_workers: default_max_workers(),
            max_starts_per_day: default_max_starts(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerRule {
    /// 作業種別の名前（例: 開発、資料作成）。manager が頼みごとに合う種別を選ぶときに読む。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub profile: String,
    pub workdirs: Vec<String>,
    #[serde(default)]
    pub skip_permissions: bool,
    /// この作業種別のワーカーの既定のモデル（Claude Code の --model。例: sonnet、opus）。無ければ Claude Code の既定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// ホストのブラウザーで開いてよいサイト（ホスト名。サブドメインも含む）。空ならブラウザーの道具を渡さない。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub browser_sites: Vec<String>,
    /// ホスト（banto が動いている PC）の内線（naisen）を使えるか。使えるワーカーは、頼むとホストで自動で取る内線が開き、
    /// ホストでどんなコマンドも実行できる。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_exec: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerRule {
    #[serde(default = "default_manager_profile")]
    pub profile: String,
    /// manager の作業ディレクトリ（読み取りだけで渡す）。未設定なら、管理アプリのデータディレクトリの manager-workdir を使う。
    #[serde(default)]
    pub workdir: Option<String>,
    /// manager のモデル（Claude Code の --model）。無ければ Claude Code の既定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// 全作業種別で共通に使うワーカーのプロファイル。永続ホーム（~/.claude）が1つなので、スキルや設定が全ワーカーに効く。
/// 特別なソフトが要る作業種別だけ、専用のプロファイルを選ぶ。
pub const SHARED_PROFILE: &str = "banto-worker";

fn default_manager_profile() -> String {
    "banto-manager".into()
}

impl Default for ManagerRule {
    fn default() -> Self {
        ManagerRule {
            profile: default_manager_profile(),
            workdir: None,
            model: None,
        }
    }
}

/// 規則の範囲外だった理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denied(pub String);

impl Rules {
    pub fn load(path: &Path) -> Result<Rules> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("{} を読めない", path.display()))?;
        Rules::parse(&text).with_context(|| format!("{} の書き方が正しくない", path.display()))
    }

    pub fn parse(text: &str) -> Result<Rules> {
        let mut r: Rules = serde_yaml::from_str(text)?;
        r.patrol_days = normalize_days(&r.patrol_days)?;
        r.patrol_hours = match &r.patrol_hours {
            Some(h) => normalize_hours(h)?,
            None => None,
        };
        Ok(r)
    }

    /// 今が、見回りする曜日・時間帯の中か。日をまたぐ時間帯（22:00-06:00）の明け方は、前の日の曜日で決める。
    pub fn patrol_open(&self, at: chrono::NaiveDateTime) -> bool {
        use chrono::{Datelike, Timelike};
        let listed = |d: chrono::Weekday| {
            self.patrol_days.is_empty()
                || self
                    .patrol_days
                    .iter()
                    .any(|x| x == DAYS[d.num_days_from_monday() as usize].0)
        };
        let day = at.weekday();
        let Some((from, to)) = self.patrol_hours.as_deref().and_then(|h| parse_hours(h).ok()) else {
            return listed(day);
        };
        let t = at.hour() * 60 + at.minute();
        if from < to {
            listed(day) && from <= t && t < to
        } else {
            (t >= from && listed(day)) || (t < to && listed(day.pred()))
        }
    }

    /// 規則ファイルが無いときに書き出す初期値。
    pub fn default_text() -> &'static str {
        include_str!("default_rules.yaml")
    }

    /// 規則ファイルの本文にする（説明のコメント付き）。管理アプリの「設定」で保存するときに使う。
    pub fn to_text(&self) -> String {
        let mut t = String::new();
        t.push_str("# banto の規則ファイル。人だけが書き換える。どのコンテナにも渡さない。\n");
        t.push_str("# 管理アプリの「設定」で保存すると、この形で書き直される（ほかのコメントは残らない）。\n\n");
        t.push_str("# 見回りの間隔（分）。manager が入力待ちのときだけ「新着と各ワーカーの状況を確認して」と入れる。0 で止める。\n");
        t.push_str(&format!("patrol_minutes: {}\n", self.patrol_minutes));
        t.push_str("# 見回りする曜日（mon tue wed thu fri sat sun）と時間帯。書かなければ毎日・一日中。\n");
        if self.patrol_days.is_empty() {
            t.push_str("# patrol_days: [mon, tue, wed, thu, fri]\n");
        } else {
            t.push_str(&format!("patrol_days: [{}]\n", self.patrol_days.join(", ")));
        }
        match &self.patrol_hours {
            Some(h) => t.push_str(&format!("patrol_hours: {}\n\n", quote(h))),
            None => t.push_str("# patrol_hours: \"09:00-18:00\"   # 終わりが始まりより前なら日をまたぐ（22:00-06:00）\n\n"),
        }
        t.push_str("# 配ってよい宛先（送り手 → 宛先）。* は任意の文字列。banto は管理アプリ（依頼の宛先）。\n");
        if self.routes.is_empty() {
            t.push_str("routes: []\n");
        } else {
            t.push_str("routes:\n");
            for r in &self.routes {
                t.push_str(&format!(
                    "  - {{ from: {}, to: {} }}\n",
                    quote(&r.from),
                    quote(&r.to)
                ));
            }
        }
        t.push_str("\nlimits:\n");
        t.push_str(&format!(
            "  max_workers: {}          # 同時に動かすワーカーの上限\n",
            self.limits.max_workers
        ));
        t.push_str(&format!(
            "  max_starts_per_day: {}  # 1日に起動してよい回数\n",
            self.limits.max_starts_per_day
        ));
        t.push_str(
            "\n# manager。workdir は読み取りだけで渡す。未設定なら、データディレクトリの manager-workdir を使う。\n",
        );
        t.push_str("manager:\n");
        t.push_str(&format!("  profile: {}\n", quote(&self.manager.profile)));
        match &self.manager.workdir {
            Some(w) => t.push_str(&format!("  workdir: {}\n", quote(w))),
            None => t.push_str("  # workdir: D:\\workspace\\git\\example\n"),
        }
        match &self.manager.model {
            Some(m) => t.push_str(&format!("  model: {}\n", quote(m))),
            None => t.push_str("  # model: sonnet          # 無ければ Claude Code の既定\n"),
        }
        t.push_str("\n# 作業種別。manager の依頼で起動してよいワーカー（名前・プロファイル・作業ディレクトリの組み合わせ）。\n");
        if self.workers.is_empty() {
            t.push_str("workers: []\n");
        } else {
            t.push_str("workers:\n");
            for w in &self.workers {
                match &w.name {
                    Some(n) => {
                        t.push_str(&format!("  - name: {}\n", quote(n)));
                        t.push_str(&format!("    profile: {}\n", quote(&w.profile)));
                    }
                    None => t.push_str(&format!("  - profile: {}\n", quote(&w.profile))),
                }
                t.push_str("    workdirs:\n");
                for d in &w.workdirs {
                    t.push_str(&format!("      - {}\n", quote(d)));
                }
                t.push_str(&format!("    skip_permissions: {}\n", w.skip_permissions));
                if let Some(m) = &w.model {
                    t.push_str(&format!("    model: {}\n", quote(m)));
                }
                if !w.browser_sites.is_empty() {
                    t.push_str("    browser_sites:\n");
                    for s in &w.browser_sites {
                        t.push_str(&format!("      - {}\n", quote(s)));
                    }
                }
                if w.host_exec {
                    t.push_str("    host_exec: true\n");
                }
            }
        }
        t.push_str("\n# 見張り。banto が worker-<name> を作業種別 work_type で常駐させ、interval_minutes ごとに会話を消して instruction を送る。\n");
        if self.watches.is_empty() {
            t.push_str("watches: []\n");
        } else {
            t.push_str("watches:\n");
            for w in &self.watches {
                t.push_str(&format!("  - name: {}\n", quote(&w.name)));
                t.push_str(&format!("    work_type: {}\n", quote(&w.work_type)));
                t.push_str(&format!("    interval_minutes: {}\n", w.interval_minutes));
                if w.paused {
                    t.push_str("    paused: true\n");
                }
                t.push_str(&format!("    instruction: {}\n", block(&w.instruction, 6)));
            }
        }
        t
    }

    /// 起動に使う作業種別を探す。名前があれば名前で探し、作業ディレクトリがその作業種別のものか確かめる。
    /// 名前が無ければ、プロファイルと作業ディレクトリで探す。いくつもの作業種別が同じプロファイルと
    /// 作業ディレクトリを使っていると、どれか決められないので断る（覚え書きや許しが作業種別ごとに違うため）。
    pub fn find_worker(
        &self,
        work_type: Option<&str>,
        profile: &str,
        workdir: &str,
    ) -> Result<&WorkerRule, Denied> {
        if let Some(t) = work_type.map(str::trim).filter(|t| !t.is_empty()) {
            let w = self
                .workers
                .iter()
                .find(|w| w.name.as_deref() == Some(t))
                .ok_or_else(|| Denied(format!("作業種別「{t}」は無い")))?;
            if !w.workdirs.iter().any(|d| same_path(d, workdir)) {
                return Err(Denied(format!(
                    "作業ディレクトリ {workdir} は、作業種別「{t}」のものではない"
                )));
            }
            return Ok(w);
        }
        let found: Vec<&WorkerRule> = self
            .workers
            .iter()
            .filter(|w| w.profile == profile && w.workdirs.iter().any(|d| same_path(d, workdir)))
            .collect();
        match found.as_slice() {
            [] => Err(Denied(format!(
                "プロファイル {profile} と作業ディレクトリ {workdir} の組み合わせは許されていない"
            ))),
            [w] => Ok(w),
            many => Err(Denied(format!(
                "プロファイル {profile} と作業ディレクトリ {workdir} を使う作業種別が複数ある（{}）。作業種別の名前（work_type）を指定する",
                many.iter()
                    .filter_map(|w| w.name.as_deref())
                    .collect::<Vec<_>>()
                    .join("・")
            ))),
        }
    }

    /// `from` から `to` へ配ってよいか。
    pub fn route_allowed(&self, from: &str, to: &str) -> bool {
        self.routes
            .iter()
            .any(|r| matches(&r.from, from) && matches(&r.to, to))
    }

    /// ワーカーの起動の依頼が、規則の範囲内か。
    /// `running` は今動いているワーカーの数、`started_today` は今日起動した数。
    pub fn check_start(
        &self,
        profile: &str,
        workdir: &str,
        name: &str,
        running: usize,
        started_today: usize,
    ) -> Result<&WorkerRule, Denied> {
        self.check_start_as(None, profile, workdir, name, running, started_today)
    }

    /// [`Rules::check_start`] に、作業種別の名前を添えたもの。名前があれば、その作業種別で確かめる
    /// （プロファイルは作業種別のものを使うので、`profile` は見ない）。
    pub fn check_start_as(
        &self,
        work_type: Option<&str>,
        profile: &str,
        workdir: &str,
        name: &str,
        running: usize,
        started_today: usize,
    ) -> Result<&WorkerRule, Denied> {
        if !valid_name(name) || !name.starts_with("worker-") {
            return Err(Denied(format!(
                "ワーカーの名前は worker- で始まる英数字とハイフンにする（{name}）"
            )));
        }
        let rule = self.find_worker(work_type, profile, workdir)?;
        if running >= self.limits.max_workers {
            return Err(Denied(format!(
                "同時に動かすワーカーの上限（{}）に達している",
                self.limits.max_workers
            )));
        }
        if started_today >= self.limits.max_starts_per_day {
            return Err(Denied(format!(
                "1日に起動してよい回数の上限（{}）に達している",
                self.limits.max_starts_per_day
            )));
        }
        Ok(rule)
    }
}

/// 複数行の文字列を YAML のブロック（|）にする。1行なら一重引用符。`indent` は中身の字下げ。
/// 字下げを明示する（|2-）ので、空白で始まる行もそのまま戻る。末尾の改行は落とす。
fn block(s: &str, indent: usize) -> String {
    let s = s.trim_end();
    if !s.contains('\n') {
        return quote(s);
    }
    let pad = " ".repeat(indent);
    let body: Vec<String> = s
        .lines()
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("{pad}{l}")
            }
        })
        .collect();
    format!("|2-\n{}", body.join("\n"))
}

/// YAML の一重引用符の文字列にする（Windows のパスの \\ をそのまま書ける）。
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// モデルの名前として使えるか（Claude Code の --model と /model に渡すので、英数字と . - _ [ ] だけ）。
pub fn valid_model(m: &str) -> bool {
    !m.is_empty()
        && m.len() <= 64
        && m.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '[' | ']'))
}

/// セッション名として使えるか（tmux とディレクトリ名に使うので、英数字とハイフンだけ）。
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `*` だけを特別扱いする簡単な照合（`worker-*` など）。
fn matches(pattern: &str, s: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == s,
        Some((head, tail)) => {
            s.len() >= head.len() + tail.len() && s.starts_with(head) && s.ends_with(tail)
        }
    }
}

/// パスの比較。末尾の区切り文字と、Windows の区切り文字・大文字小文字の違いを無視する。
fn same_path(a: &str, b: &str) -> bool {
    fn norm(p: &str) -> String {
        let p = p.replace('\\', "/");
        let p = p.trim_end_matches('/');
        if p.len() >= 2 && p.as_bytes()[1] == b':' {
            p.to_lowercase()
        } else {
            p.to_string()
        }
    }
    norm(a) == norm(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Rules {
        Rules::parse(
            r#"
routes:
  - { from: manager, to: "worker-*" }
  - { from: "worker-*", to: manager }
  - { from: manager, to: banto }
limits: { max_workers: 2, max_starts_per_day: 3 }
workers:
  - profile: banto-dev
    workdirs: ['D:\work\banto\']
    skip_permissions: true
"#,
        )
        .unwrap()
    }

    #[test]
    fn patrol_window() {
        let at = |s: &str| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
        // 2026-12-07 は月曜、12-12 は土曜
        let r = Rules::parse("patrol_days: [月, Tuesday, wed, thu, fri]\npatrol_hours: '9:00〜18:00'").unwrap();
        assert_eq!(r.patrol_days, vec!["mon", "tue", "wed", "thu", "fri"]);
        assert_eq!(r.patrol_hours.as_deref(), Some("09:00-18:00"));
        assert!(r.patrol_open(at("2026-12-07 09:00")));
        assert!(r.patrol_open(at("2026-12-07 17:59")));
        assert!(!r.patrol_open(at("2026-12-07 18:00")));
        assert!(!r.patrol_open(at("2026-12-07 08:59")));
        assert!(!r.patrol_open(at("2026-12-12 10:00")));
        // 日をまたぐ時間帯の明け方は、前の日の曜日で決める（金曜の夜から土曜の朝まで）
        let n = Rules::parse("patrol_days: [fri]\npatrol_hours: '22:00-06:00'").unwrap();
        assert!(n.patrol_open(at("2026-12-11 23:00")));
        assert!(n.patrol_open(at("2026-12-12 05:00")));
        assert!(!n.patrol_open(at("2026-12-12 23:00")));
        assert!(!n.patrol_open(at("2026-12-11 05:00")));
        // 書かなければ、いつでも。全部の曜日は「毎日」にそろえる
        let all = Rules::parse("patrol_days: [mon, tue, wed, thu, fri, sat, sun]").unwrap();
        assert!(all.patrol_days.is_empty());
        assert!(all.patrol_open(at("2026-12-12 03:00")));
        // 書き出して読み直しても同じ
        assert_eq!(Rules::parse(&r.to_text()).unwrap(), r);
        assert_eq!(Rules::parse(&all.to_text()).unwrap(), all);
        for bad in ["patrol_days: [xyz]", "patrol_hours: '9-18'", "patrol_hours: '09:00-09:00'", "patrol_hours: '25:00-26:00'"] {
            assert!(Rules::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(describe_patrol_window(&r.patrol_days, r.patrol_hours.as_deref()), "月・火・水・木・金の 09:00-18:00");
    }

    #[test]
    fn default_rules_parse() {
        Rules::parse(Rules::default_text()).unwrap();
    }

    #[test]
    fn routes() {
        let r = rules();
        assert!(r.route_allowed("manager", "worker-1"));
        assert!(r.route_allowed("worker-2", "manager"));
        assert!(r.route_allowed("manager", "banto"));
        assert!(!r.route_allowed("worker-1", "worker-2"));
        assert!(!r.route_allowed("worker-1", "banto"));
        assert!(!r.route_allowed("manager", "worker"));
    }

    #[test]
    fn start_checks() {
        let r = rules();
        assert!(
            r.check_start("banto-dev", "d:/work/banto", "worker-1", 0, 0)
                .is_ok()
        );
        assert!(
            r.check_start("banto-dev", "D:\\other", "worker-1", 0, 0)
                .is_err()
        );
        assert!(
            r.check_start("banto-ops", "D:\\work\\banto", "worker-1", 0, 0)
                .is_err()
        );
        assert!(
            r.check_start("banto-dev", "D:\\work\\banto", "worker-1", 2, 0)
                .is_err()
        );
        assert!(
            r.check_start("banto-dev", "D:\\work\\banto", "worker-1", 0, 3)
                .is_err()
        );
        assert!(
            r.check_start("banto-dev", "D:\\work\\banto", "manager", 0, 0)
                .is_err()
        );
        assert!(
            r.check_start("banto-dev", "D:\\work\\banto", "worker-1;rm", 0, 0)
                .is_err()
        );
    }

    #[test]
    fn start_by_work_type_name() {
        let mut r = rules();
        r.workers[0].name = Some("開発".into());
        let mut other = r.workers[0].clone();
        other.name = Some("資料".into());
        other.host_exec = true;
        r.workers.push(other);
        // 同じプロファイルと作業ディレクトリの作業種別が2つあると、名前が無ければ決められない
        let e = r
            .check_start("banto-dev", "D:\\work\\banto", "worker-1", 0, 0)
            .unwrap_err();
        assert!(e.0.contains("開発・資料"), "{}", e.0);
        // 名前があれば、その作業種別（プロファイルは作業種別のもの）
        let w = r
            .check_start_as(Some("資料"), "", "D:\\work\\banto", "worker-1", 0, 0)
            .unwrap();
        assert!(w.host_exec);
        assert!(
            r.check_start_as(Some("資料"), "", "D:\\other", "worker-1", 0, 0)
                .is_err()
        );
        assert!(
            r.check_start_as(
                Some("無い"),
                "banto-dev",
                "D:\\work\\banto",
                "worker-1",
                0,
                0
            )
            .is_err()
        );
    }

    #[test]
    fn watches_round_trip() {
        let mut r = rules();
        assert_eq!(Rules::parse(&r.to_text()).unwrap(), r);
        r.watches.push(WatchRule {
            name: "mail".into(),
            work_type: "メール確認".into(),
            interval_minutes: 15,
            instruction: "Outlook の新着を確かめる。\n依頼があれば manager に報告する（'引用' も）"
                .into(),
            paused: true,
        });
        assert_eq!(Rules::parse(&r.to_text()).unwrap(), r);
        assert_eq!(r.watches[0].worker_name(), "worker-mail");
        assert!(valid_watch_name("teams-1"));
        assert!(!valid_watch_name("メール"));
    }

    #[test]
    fn to_text_round_trips() {
        let mut r = rules();
        r.manager.workdir = Some(r"D:\work\it's".into());
        r.workers[0].workdirs.push("/mnt/d/x y".into());
        r.workers.push(WorkerRule {
            name: Some("資料作成".into()),
            profile: "banto-docs".into(),
            workdirs: vec![r"D:\docs".into()],
            skip_permissions: false,
            model: Some("opus".into()),
            browser_sites: vec![],
            host_exec: true,
        });
        r.manager.model = Some("claude-sonnet-5-5[1m]".into());
        let back = Rules::parse(&r.to_text()).unwrap();
        assert_eq!(back, r);
        let empty = Rules::parse("{}").unwrap();
        assert_eq!(Rules::parse(&empty.to_text()).unwrap(), empty);
    }

    #[test]
    fn unknown_field_is_error() {
        assert!(Rules::parse("patrol_minute: 3").is_err());
    }
}
