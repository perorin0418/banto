//! hook の処理。Claude Code が標準入力に渡す JSON の hook_event_name から状態を決め、status.json を書く。

use anyhow::Result;
use banto_core::{State, Status};
use serde_json::Value;

use crate::Env;

/// hook の入力から、書く状態を決める。書かないときは None。
pub fn state_for(input: &Value) -> Option<(State, Option<String>)> {
    let event = input.get("hook_event_name")?.as_str()?;
    match event {
        "SessionStart" => Some((State::Idle, None)),
        "UserPromptSubmit" => Some((State::Working, None)),
        // 使っている道具・使い終えた道具を、一言で残す（チャットの「考えています」に出す）
        "PreToolUse" => Some((State::Working, tool_activity(input, true))),
        "PostToolUse" => Some((State::Working, tool_activity(input, false))),
        "Stop" => Some((State::Idle, None)),
        "SessionEnd" => Some((State::Ended, None)),
        "Notification" => {
            let kind = input.get("notification_type").and_then(Value::as_str);
            let msg = input
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string);
            match kind {
                // 入力待ちが続いているという知らせ。状態は入力待ちのまま。
                Some("idle_prompt") => Some((State::Idle, None)),
                // 承認や質問への回答を待っている。
                _ => Some((State::Waiting, msg)),
            }
        }
        _ => None,
    }
}

/// 道具の名前と引数から、今の動きを一言にする（`doing` なら「〜しています」、でなければ「〜しました」）。
pub fn tool_activity(input: &Value, doing: bool) -> Option<String> {
    let name = input.get("tool_name")?.as_str()?;
    let args = input.get("tool_input").cloned().unwrap_or(Value::Null);
    let arg = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    let num = |k: &str| args.get(k).and_then(Value::as_i64);
    // MCP の道具は mcp__<サーバー>__<道具>
    let short = name.rsplit("__").next().unwrap_or(name);
    let banto = name.starts_with("mcp__banto__");
    let (stem, ing, ed): (String, &str, &str) = match (banto, short) {
        (true, "read_board") => ("かんばんを読".into(), "んでいます", "みました"),
        (true, "read_inbox") => ("受け取り箱を読".into(), "んでいます", "みました"),
        (true, "send_message") => match arg("to").as_deref() {
            Some("master") => ("あなたへの返事を送".into(), "っています", "りました"),
            Some(to) => (format!("{to} にメッセージを送"), "っています", "りました"),
            None => ("メッセージを送".into(), "っています", "りました"),
        },
        (true, "ask_master") => ("あなたへの質問を送".into(), "っています", "りました"),
        (true, "request_start_worker") => (
            format!(
                "{} の起動を頼",
                arg("name").unwrap_or_else(|| "ワーカー".into())
            ),
            "んでいます",
            "みました",
        ),
        (true, "request_stop_worker") => (
            format!(
                "{} の停止を頼",
                arg("name").unwrap_or_else(|| "ワーカー".into())
            ),
            "んでいます",
            "みました",
        ),
        (true, "card_create") => ("カードを起票し".into(), "ています", "ました"),
        (true, "card_update") => (
            num("card")
                .map(|c| format!("カード #{c} を更新し"))
                .unwrap_or_else(|| "カードを更新し".into()),
            "ています",
            "ました",
        ),
        (true, "request_settings_change") => ("設定の変更を依頼し".into(), "ています", "ました"),
        (true, "request_work_type") => ("作業種別の登録を依頼し".into(), "ています", "ました"),
        (true, "request_profile_change") => (
            "プロファイルの書き換えを依頼し".into(),
            "ています",
            "ました",
        ),
        (true, "request_cleanup") => ("コンテナの片付けを依頼し".into(), "ています", "ました"),
        (true, s) if s.starts_with("browser_") => {
            ("ブラウザーを操作し".into(), "ています", "ました")
        }
        (true, s) if s.starts_with("host_line") => {
            ("ホストの内線を操作し".into(), "ています", "ました")
        }
        (_, "Read" | "Grep" | "Glob" | "LS") => ("ファイルを読".into(), "んでいます", "みました"),
        (_, "Write" | "Edit" | "MultiEdit" | "NotebookEdit") => {
            ("ファイルを書".into(), "いています", "きました")
        }
        (_, "Bash") => ("コマンドを実行し".into(), "ています", "ました"),
        (_, "WebFetch" | "WebSearch") => ("Web を調べ".into(), "ています", "ました"),
        (_, "ToolSearch") => ("道具を調べ".into(), "ています", "ました"),
        (_, "Task" | "Agent") => ("手分けして調べ".into(), "ています", "ました"),
        (_, "TodoWrite") => ("段取りを整理し".into(), "ています", "ました"),
        (_, other) => (format!("{other} を使"), "っています", "いました"),
    };
    Some(format!("{stem}{}", if doing { ing } else { ed }))
}

pub fn handle(env: &Env, input: &str) -> Result<()> {
    let v: Value = serde_json::from_str(input).unwrap_or(Value::Null);
    if let Some((state, detail)) = state_for(&v) {
        env.sbox.write_status(&Status::now(state, detail))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mapping() {
        let f = |v: Value| state_for(&v).map(|x| x.0);
        assert_eq!(
            f(json!({"hook_event_name":"SessionStart"})),
            Some(State::Idle)
        );
        assert_eq!(
            f(json!({"hook_event_name":"UserPromptSubmit"})),
            Some(State::Working)
        );
        assert_eq!(f(json!({"hook_event_name":"Stop"})), Some(State::Idle));
        assert_eq!(
            f(json!({"hook_event_name":"SessionEnd"})),
            Some(State::Ended)
        );
        assert_eq!(
            f(json!({"hook_event_name":"Notification","notification_type":"permission_prompt"})),
            Some(State::Waiting)
        );
        assert_eq!(
            f(json!({"hook_event_name":"Notification","notification_type":"idle_prompt"})),
            Some(State::Idle)
        );
        assert_eq!(f(json!({"hook_event_name":"PreCompact"})), None);
        let d = |v: Value| state_for(&v).and_then(|x| x.1);
        assert_eq!(
            d(
                json!({"hook_event_name":"PreToolUse","tool_name":"mcp__banto__read_board","tool_input":{}})
            ),
            Some("かんばんを読んでいます".into())
        );
        assert_eq!(
            d(
                json!({"hook_event_name":"PostToolUse","tool_name":"mcp__banto__send_message","tool_input":{"to":"worker-1","body":"x"}})
            ),
            Some("worker-1 にメッセージを送りました".into())
        );
        assert_eq!(
            d(
                json!({"hook_event_name":"PreToolUse","tool_name":"mcp__banto__send_message","tool_input":{"to":"master"}})
            ),
            Some("あなたへの返事を送っています".into())
        );
        assert_eq!(
            d(
                json!({"hook_event_name":"PreToolUse","tool_name":"mcp__banto__card_update","tool_input":{"card":3}})
            ),
            Some("カード #3 を更新しています".into())
        );
        assert_eq!(
            d(
                json!({"hook_event_name":"PreToolUse","tool_name":"mcp__banto__request_settings_change","tool_input":{}})
            ),
            Some("設定の変更を依頼しています".into())
        );
        assert_eq!(
            d(json!({"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{}})),
            Some("ファイルを読みました".into())
        );
        assert_eq!(
            d(
                json!({"hook_event_name":"PreToolUse","tool_name":"mcp__other__thing","tool_input":{}})
            ),
            Some("thing を使っています".into())
        );
        assert_eq!(
            state_for(&json!({"hook_event_name":"PreToolUse","tool_name":"Bash"})).map(|x| x.0),
            Some(State::Working)
        );
        assert_eq!(f(json!({})), None);
    }
}
