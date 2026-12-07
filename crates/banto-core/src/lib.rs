//! banto の共通の型と、受け取り箱の読み書き。
//!
//! 管理アプリ（app/src-tauri）と受け取り箱 MCP（crates/banto-agent）の両方が使う。

pub mod browser;
pub mod host;
pub mod mailbox;
pub mod message;
pub mod rules;
pub mod status;

pub use mailbox::SessionBox;
pub use message::{Column, Kind, Message, Question, Request, WorkTypePatch};
pub use rules::Rules;
pub use status::{State, Status};

/// 管理アプリ自身の宛先名。依頼（[`Kind::Request`]）はこの宛先に出す。
pub const APP_NAME: &str = "banto";
/// 人（主人）の宛名。manager はこの宛先に send_message すると、管理アプリのチャットに出る。
pub const MASTER: &str = "master";
