//! チャットからの設定の変更（設計書 4.13）。
//!
//! 設定の画面でできることは、manager に頼んでチャットからも変えられるようにする。manager は
//! `request_settings_change` で依頼し、人がチャットで承認したときだけ反映する（規則ファイルを変えられるのは人だけ、
//! という決まりは変えない。承認は人の操作）。トークンだけは扱わない（秘密の値をチャットや受け取り箱に通さないため）。

use super::*;
use banto_core::WorkTypePatch;

/// 依頼の中身。
pub(super) struct SettingsPatch<'a> {
    pub work_types: &'a [WorkTypePatch],
    pub remove_work_types: &'a [String],
    pub common: Option<&'a String>,
    pub manager_model: Option<&'a String>,
    pub max_workers: Option<usize>,
    pub max_starts_per_day: Option<usize>,
    pub patrol_minutes: Option<u64>,
    pub patrol_days: Option<&'a Vec<String>>,
    pub patrol_hours: Option<&'a String>,
    pub watches: Option<&'a Vec<banto_core::rules::WatchRule>>,
}

impl<'a> SettingsPatch<'a> {
    pub fn from_request(r: &'a Request) -> Option<SettingsPatch<'a>> {
        match r {
            Request::ChangeSettings {
                work_types,
                remove_work_types,
                common,
                manager_model,
                max_workers,
                max_starts_per_day,
                patrol_minutes,
                patrol_days,
                patrol_hours,
                watches,
                ..
            } => Some(SettingsPatch {
                work_types,
                remove_work_types,
                common: common.as_ref(),
                manager_model: manager_model.as_ref(),
                max_workers: *max_workers,
                max_starts_per_day: *max_starts_per_day,
                patrol_minutes: *patrol_minutes,
                patrol_days: patrol_days.as_ref(),
                patrol_hours: patrol_hours.as_ref(),
                watches: watches.as_ref(),
            }),
            _ => None,
        }
    }
}

/// 今の設定に当てた結果（まだ書いていない）。
pub(super) struct PlannedSettings {
    input: SetupInput,
    max_workers: usize,
    max_starts_per_day: usize,
    patrol_minutes: u64,
    patrol_days: Vec<String>,
    patrol_hours: Option<String>,
    /// 名前を変える作業種別（前・後）。覚え書きを移す
    renames: Vec<(String, String)>,
    /// 人に見せる、変わるところ
    pub description: String,
}

fn or_default(m: &Option<String>) -> String {
    m.clone().unwrap_or_else(|| "Claude Code の既定".into())
}

fn list(v: &[String]) -> String {
    if v.is_empty() {
        "（なし）".into()
    } else {
        v.join("、")
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "はい" } else { "いいえ" }
}

/// 一覧の変わるところ。全部を前後に並べると長くて読みにくいので、足すもの・外すものだけを書く。
fn list_change(head: &str, label: &str, before: &[String], after: &[String]) -> Vec<String> {
    let added: Vec<String> = after
        .iter()
        .filter(|x| !before.contains(x))
        .cloned()
        .collect();
    let removed: Vec<String> = before
        .iter()
        .filter(|x| !after.contains(x))
        .cloned()
        .collect();
    let mut out = Vec::new();
    if !added.is_empty() {
        out.push(format!("{head}の{label}に足す: {}", added.join("、")));
    }
    if !removed.is_empty() {
        out.push(format!("{head}の{label}から外す: {}", removed.join("、")));
    }
    if out.is_empty() {
        // 中身は同じで、順番だけが変わった
        out.push(format!("{head}の{label}の順番: {}", list(after)));
    }
    out
}

/// 作業種別の変わるところ（人に見せる文）。
fn describe_work_type(before: Option<&WorkType>, after: &WorkType) -> Vec<String> {
    let Some(b) = before else {
        return vec![format!(
            "作業種別「{}」を足す: プロファイル {}・作業ディレクトリ {}・確認なしで動かす {}・既定のモデル {}・ブラウザーで開いてよいサイト {}・ホストの内線（naisen） {}",
            after.name,
            after.profile,
            list(&after.workdirs),
            yes_no(after.skip_permissions),
            or_default(&after.model),
            list(&after.browser_sites),
            yes_no(after.host_exec)
        )];
    };
    let mut out = Vec::new();
    let head = format!("作業種別「{}」", b.name);
    if b.name != after.name {
        out.push(format!("{head}の名前: {} → {}", b.name, after.name));
    }
    if b.profile != after.profile {
        out.push(format!(
            "{head}のプロファイル: {} → {}",
            b.profile, after.profile
        ));
    }
    if b.workdirs != after.workdirs {
        out.extend(list_change(
            &head,
            "作業ディレクトリ",
            &b.workdirs,
            &after.workdirs,
        ));
    }
    if b.skip_permissions != after.skip_permissions {
        out.push(format!(
            "{head}の確認なしで動かす: {} → {}",
            yes_no(b.skip_permissions),
            yes_no(after.skip_permissions)
        ));
    }
    if b.model != after.model {
        out.push(format!(
            "{head}の既定のモデル: {} → {}",
            or_default(&b.model),
            or_default(&after.model)
        ));
    }
    if b.browser_sites != after.browser_sites {
        out.extend(list_change(
            &head,
            "ブラウザーで開いてよいサイト",
            &b.browser_sites,
            &after.browser_sites,
        ));
    }
    if b.host_exec != after.host_exec {
        out.push(format!(
            "{head}のホストの内線（naisen）: {} → {}",
            yes_no(b.host_exec),
            yes_no(after.host_exec)
        ));
    }
    let (bm, am) = (
        b.memory.clone().unwrap_or_default(),
        after.memory.clone().unwrap_or_default(),
    );
    if bm != am {
        out.push(format!("{head}の覚え書き:\n{}", line_diff(&bm, &am)));
    }
    out
}

/// 見張りの変わるところ（人に見せる文）。
fn describe_watches(
    before: &[banto_core::rules::WatchRule],
    after: &[banto_core::rules::WatchRule],
) -> Vec<String> {
    let mut out = Vec::new();
    for b in before {
        if !after.iter().any(|a| a.name == b.name) {
            out.push(format!("見張り「{}」をやめる", b.name));
        }
    }
    for a in after {
        let head = format!("見張り「{}」", a.name);
        match before.iter().find(|b| b.name == a.name) {
            None => out.push(format!(
                "{head}を足す: 作業種別「{}」で {} 分ごと{}\n指示:\n{}",
                a.work_type,
                a.interval_minutes,
                if a.paused {
                    "（止めておく）"
                } else {
                    ""
                },
                a.instruction
            )),
            Some(b) => {
                if b.work_type != a.work_type {
                    out.push(format!(
                        "{head}の作業種別: {} → {}",
                        b.work_type, a.work_type
                    ));
                }
                if b.interval_minutes != a.interval_minutes {
                    out.push(format!(
                        "{head}の間隔（分）: {} → {}",
                        b.interval_minutes, a.interval_minutes
                    ));
                }
                if b.paused != a.paused {
                    out.push(format!(
                        "{head}: {}",
                        if a.paused { "止める" } else { "動かす" }
                    ));
                }
                if b.instruction != a.instruction {
                    out.push(format!(
                        "{head}の指示:\n{}",
                        line_diff(&b.instruction, &a.instruction)
                    ));
                }
            }
        }
    }
    out
}

impl Core {
    /// 依頼を今の設定に当てて、確かめる（書かない）。変わるところが無ければ Err。
    pub(super) fn plan_settings(&self, p: &SettingsPatch) -> Result<PlannedSettings> {
        let cur = self.setup()?;
        let rules = Rules::load(&self.paths.rules())?;
        let mut wts = cur.work_types.clone();
        let mut lines: Vec<String> = Vec::new();
        for n in p.remove_work_types {
            let n = n.trim();
            let i = wts
                .iter()
                .position(|w| w.name == n)
                .with_context(|| format!("作業種別「{n}」はありません"))?;
            wts.remove(i);
            lines.push(format!("作業種別「{n}」を消す"));
        }
        let mut renames = Vec::new();
        for patch in p.work_types {
            let name = patch.name.trim();
            if name.is_empty() {
                bail!("作業種別の名前がありません");
            }
            let idx = wts.iter().position(|w| w.name == name);
            let before = idx.map(|i| wts[i].clone());
            let mut w = match &before {
                Some(w) => w.clone(),
                None => {
                    // プロファイルが無ければ、共通のもの
                    let profile = patch
                        .profile
                        .clone()
                        .filter(|x| !x.trim().is_empty())
                        .unwrap_or_else(|| SHARED_PROFILE.to_string());
                    let workdirs = patch.workdirs.clone().filter(|x| !x.is_empty()).with_context(|| {
                        format!("作業種別「{name}」はまだ無いので、足すなら workdirs を指定してください")
                    })?;
                    WorkType {
                        name: name.to_string(),
                        profile,
                        workdirs,
                        skip_permissions: false,
                        model: None,
                        memory: Some(String::new()),
                        browser_sites: vec![],
                        host_exec: false,
                    }
                }
            };
            if let Some(v) = &patch.profile {
                w.profile = v.trim().to_string();
            }
            if let Some(v) = &patch.workdirs {
                w.workdirs = v
                    .iter()
                    .map(|d| d.trim().to_string())
                    .filter(|d| !d.is_empty())
                    .collect();
            }
            if let Some(v) = patch.skip_permissions {
                w.skip_permissions = v;
            }
            if let Some(v) = &patch.model {
                w.model = norm_model(Some(v.clone()))?;
            }
            if let Some(v) = &patch.browser_sites {
                w.browser_sites = norm_sites(v)
                    .with_context(|| format!("作業種別「{name}」の開いてよいサイト"))?;
            }
            if let Some(v) = patch.host_exec {
                w.host_exec = v;
            }
            if let Some(v) = &patch.memory {
                w.memory = Some(v.clone());
            }
            if let Some(nn) = patch
                .new_name
                .as_deref()
                .map(str::trim)
                .filter(|x| !x.is_empty() && *x != name)
            {
                if wts.iter().any(|x| x.name == nn) {
                    bail!("作業種別「{nn}」はもうあります");
                }
                renames.push((name.to_string(), nn.to_string()));
                w.name = nn.to_string();
            }
            lines.extend(describe_work_type(before.as_ref(), &w));
            match idx {
                Some(i) => wts[i] = w,
                None => wts.push(w),
            }
        }
        let common = match p.common {
            Some(c) if *c != cur.common => {
                lines.push(format!("共通の指示:\n{}", line_diff(&cur.common, c)));
                Some(c.clone())
            }
            _ => None,
        };
        let manager_model = match p.manager_model {
            Some(m) => {
                let m = norm_model(Some(m.clone())).context("manager のモデル")?;
                if m != cur.manager_model {
                    lines.push(format!(
                        "番頭のモデル: {} → {}",
                        or_default(&cur.manager_model),
                        or_default(&m)
                    ));
                }
                m
            }
            None => cur.manager_model.clone(),
        };
        let mut num = |label: &str, cur: u64, new: Option<u64>, min: u64| -> Result<u64> {
            match new {
                Some(n) if n < min => bail!("{label} は {min} 以上にしてください"),
                Some(n) if n != cur => {
                    lines.push(format!("{label}: {cur} → {n}"));
                    Ok(n)
                }
                _ => Ok(cur),
            }
        };
        let max_workers = num(
            "同時に動かすワーカーの上限",
            rules.limits.max_workers as u64,
            p.max_workers.map(|n| n as u64),
            1,
        )? as usize;
        let max_starts_per_day = num(
            "1日に起動してよい回数",
            rules.limits.max_starts_per_day as u64,
            p.max_starts_per_day.map(|n| n as u64),
            1,
        )? as usize;
        let patrol_minutes = num(
            "見回りの間隔（分。0 で止める）",
            rules.patrol_minutes,
            p.patrol_minutes,
            0,
        )?;
        let patrol_days = match p.patrol_days {
            Some(d) => banto_core::rules::normalize_days(d)?,
            None => rules.patrol_days.clone(),
        };
        let patrol_hours = match p.patrol_hours {
            Some(h) => banto_core::rules::normalize_hours(h)?,
            None => rules.patrol_hours.clone(),
        };
        if patrol_days != rules.patrol_days || patrol_hours != rules.patrol_hours {
            lines.push(format!(
                "見回りする曜日・時間帯: {} → {}",
                banto_core::rules::describe_patrol_window(&rules.patrol_days, rules.patrol_hours.as_deref()),
                banto_core::rules::describe_patrol_window(&patrol_days, patrol_hours.as_deref()),
            ));
        }
        let watches = match p.watches {
            Some(ws) => {
                let ws = check_watches(ws)?;
                lines.extend(describe_watches(&cur.watches, &ws));
                Some(ws)
            }
            None => None,
        };
        if lines.is_empty() {
            bail!("今の設定と変わるところがありません");
        }
        // 書く前に、設定の画面で保存するときと同じ確かめをする
        self.build_workers(&wts)?;
        Ok(PlannedSettings {
            input: SetupInput {
                work_types: wts,
                common,
                manager_model,
                token: None,
                watches,
                patrol: None,
                max_workers: None,
            },
            max_workers,
            max_starts_per_day,
            patrol_minutes,
            patrol_days,
            patrol_hours,
            renames,
            description: lines
                .iter()
                .map(|l| format!("・{l}"))
                .collect::<Vec<_>>()
                .join("\n"),
        })
    }

    /// 確かめた設定の変更を書く（人が承認したとき）。
    pub(super) fn apply_settings(&self, db: &Db, p: PlannedSettings) -> Result<()> {
        // 名前を変えた作業種別は、覚え書きを新しい名前に移す（ブラウザーのプロファイルは全作業種別で1つなので、移さない）
        for (old, new) in &p.renames {
            let (from, to) = (self.paths.memory(old), self.paths.memory(new));
            if from.is_file() && !to.exists() {
                fs::rename(&from, &to)?;
            }
        }
        self.save_setup_inner(db, p.input)?;
        let mut rules = Rules::load(&self.paths.rules())?;
        if rules.limits.max_workers != p.max_workers
            || rules.limits.max_starts_per_day != p.max_starts_per_day
            || rules.patrol_minutes != p.patrol_minutes
            || rules.patrol_days != p.patrol_days
            || rules.patrol_hours != p.patrol_hours
        {
            rules.limits.max_workers = p.max_workers;
            rules.limits.max_starts_per_day = p.max_starts_per_day;
            rules.patrol_minutes = p.patrol_minutes;
            rules.patrol_days = p.patrol_days;
            rules.patrol_hours = p.patrol_hours;
            self.paths.write_rules(&rules)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_line_setting_is_described() {
        let b = WorkType {
            name: "Windows作業".into(),
            profile: "banto-win".into(),
            workdirs: vec!["D:\\w".into()],
            skip_permissions: true,
            model: None,
            memory: None,
            browser_sites: vec![],
            host_exec: false,
        };
        let mut a = b.clone();
        a.host_exec = true;
        assert_eq!(
            describe_work_type(Some(&b), &a),
            vec!["作業種別「Windows作業」のホストの内線（naisen）: いいえ → はい".to_string()]
        );
        assert!(describe_work_type(None, &a)[0].ends_with("ホストの内線（naisen） はい"));
    }
}
