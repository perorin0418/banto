//! `banto-mailbox prepare`: プロファイルの永続ホームに、Claude Code の初回の確認を済ませた印を書く（設計書 4.6）。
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
