//! セッションの状態（status.json）。hook が書き、管理アプリが読む（設計書 4.4）。

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// 入力待ち
    Idle,
    /// 作業中
    Working,
    /// あなた待ち（承認待ちなど）
    Waiting,
    /// 終了
    Ended,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Idle => "入力待ち",
            State::Working => "作業中",
            State::Waiting => "あなた待ち",
            State::Ended => "終了",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub state: State,
    pub updated_at: DateTime<Local>,
    /// 通知の本文など、状態の補足。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Status {
    pub fn now(state: State, detail: Option<String>) -> Status {
        Status {
            state,
            updated_at: Local::now(),
            detail,
        }
    }
}
