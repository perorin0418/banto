//! `banto-agent prepare`: プロファイルの永続ホームに、Claude Code の初回の確認を済ませた印を書く（設計書 4.6）。
//!
//! 新しいホームで Claude Code を起動すると、テーマの選択と「このフォルダーを信頼するか」の確認が出て止まる。
//! 管理アプリは人の代わりに答えられないので、セッションを作る前に ~/.claude.json へ次を書いておく。
//! - `hasCompletedOnboarding: true`（テーマの選択などの初回の案内を出さない）
//! - `theme`（未設定のときだけ `dark`）
//! - `projects[<作業ディレクトリ>].hasTrustDialogAccepted: true`
//!
//! ほかの項目は消さずに残す。書き換えが要らないときは書かない。

use std::path::Path;

use anyhow::{Context, Result, bail};
use banto_core::mailbox::write_json_atomic;
use serde_json::{Map, Value, json};

/// 必要な項目を足す。変えたら true。
pub fn apply(config: &mut Value, workdir: &str) -> Result<bool> {
    if config.is_null() {
        *config = json!({});
    }
    let Some(root) = config.as_object_mut() else {
        bail!("~/.claude.json がオブジェクトではない");
    };
    let mut changed = false;
    if root.get("hasCompletedOnboarding") != Some(&Value::Bool(true)) {
        root.insert("hasCompletedOnboarding".into(), Value::Bool(true));
        changed = true;
    }
    if !root.contains_key("theme") {
        root.insert("theme".into(), Value::String("dark".into()));
        changed = true;
    }
    let projects = root
        .entry("projects")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(projects) = projects.as_object_mut() else {
        bail!("~/.claude.json の projects がオブジェクトではない");
    };
    let project = projects
        .entry(workdir)
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(project) = project.as_object_mut() else {
        bail!("~/.claude.json の projects[{workdir}] がオブジェクトではない");
    };
    if project.get("hasTrustDialogAccepted") != Some(&Value::Bool(true)) {
        project.insert("hasTrustDialogAccepted".into(), Value::Bool(true));
        changed = true;
    }
    Ok(changed)
}

/// Claude Code が会話の記録を置くフォルダーの名前（パスの英数字でない文字を、1文字ずつ - にしたもの）。
/// 例: `/unc/srv/共有_資料` → `-unc-srv------`（2026-12-05、Claude Code 2.1.332 の実物で確かめた）。
pub fn project_dir_name(dir: &str) -> String {
    dir.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// `dir` での最後の会話の番号（~/.claude/projects/<名前>/<番号>.jsonl のうち、最後に書かれたもの）。無ければ None。
pub fn last_conversation(home: &Path, dir: &str) -> Option<String> {
    let d = home
        .join(".claude")
        .join("projects")
        .join(project_dir_name(dir.trim_end_matches('/')));
    std::fs::read_dir(d)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            (m.is_file() && m.len() > 0).then_some((m.modified().ok()?, e.path()))
        })
        .max_by_key(|(t, _)| *t)
        .and_then(|(_, p)| Some(p.file_stem()?.to_str()?.to_string()))
}

pub fn run(home: &Path, workdir: &str) -> Result<()> {
    let path = home.join(".claude.json");
    let mut config = match std::fs::read_to_string(&path) {
        Ok(t) => {
            serde_json::from_str(&t).with_context(|| format!("{} を読めない", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(e) => return Err(e).with_context(|| format!("{} を読めない", path.display())),
    };
    if apply(&mut config, workdir)? {
        write_json_atomic(&path, &config)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_dir() {
        assert_eq!(
            project_dir_name("/unc/fileserver/A01_会議/B200_資料作成"),
            "-unc-fileserver-A01----B200-----"
        );
        assert_eq!(
            project_dir_name("/c/Users/x/AppData/Roaming/banto/manager-workdir"),
            "-c-Users-x-AppData-Roaming-banto-manager-workdir"
        );
        let home = tempfile::tempdir().unwrap();
        assert_eq!(last_conversation(home.path(), "/w/a"), None);
        let d = home.path().join(".claude/projects/-w-a");
        std::fs::create_dir_all(d.join("memory")).unwrap();
        std::fs::write(d.join("x.jsonl"), "").unwrap();
        assert_eq!(
            last_conversation(home.path(), "/w/a"),
            None,
            "空の記録は数えない"
        );
        std::fs::write(d.join("old.jsonl"), "{}\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(d.join("new.jsonl"), "{}\n").unwrap();
        assert_eq!(
            last_conversation(home.path(), "/w/a/").as_deref(),
            Some("new")
        );
    }

    #[test]
    fn fresh_home() {
        let d = tempfile::tempdir().unwrap();
        run(d.path(), "/work").unwrap();
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(d.path().join(".claude.json")).unwrap())
                .unwrap();
        assert_eq!(v["hasCompletedOnboarding"], true);
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["projects"]["/work"]["hasTrustDialogAccepted"], true);
    }

    #[test]
    fn keeps_other_fields() {
        let mut v = json!({
            "theme": "light",
            "numStartups": 3,
            "projects": { "/work": { "allowedTools": ["x"] }, "/other": {} }
        });
        assert!(apply(&mut v, "/work").unwrap());
        assert_eq!(v["theme"], "light");
        assert_eq!(v["numStartups"], 3);
        assert_eq!(v["projects"]["/work"]["allowedTools"][0], "x");
        assert!(v["projects"]["/other"].is_object());
        // 2回目は変えない
        assert!(!apply(&mut v, "/work").unwrap());
    }
}
