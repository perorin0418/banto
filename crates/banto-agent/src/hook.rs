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
        "UserPromptSubmit" | "PostToolUse" => Some((State::Working, None)),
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
        assert_eq!(f(json!({})), None);
    }
}
