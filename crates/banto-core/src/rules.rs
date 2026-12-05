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
}

fn default_patrol() -> u64 {
    15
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
        Ok(serde_yaml::from_str(text)?)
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
        t.push_str(&format!("patrol_minutes: {}\n\n", self.patrol_minutes));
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
        t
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
        if !valid_name(name) || !name.starts_with("worker-") {
            return Err(Denied(format!(
                "ワーカーの名前は worker- で始まる英数字とハイフンにする（{name}）"
            )));
        }
        let rule = self
            .workers
            .iter()
            .find(|w| w.profile == profile && w.workdirs.iter().any(|d| same_path(d, workdir)))
            .ok_or_else(|| {
                Denied(format!(
                    "プロファイル {profile} と作業ディレクトリ {workdir} の組み合わせは許されていない"
                ))
            })?;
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
