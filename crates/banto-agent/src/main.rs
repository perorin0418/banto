//! banto-agent: 受け取り箱 MCP と hook の処理（設計書 4.4）。
//!
//! - `banto-agent mcp`  … stdio の MCP サーバー。Claude Code が起動する。
//! - `banto-agent hook` … Claude Code の hook から呼ばれ、標準入力の JSON から status.json を書く。
//! - `banto-agent prepare` … 管理アプリがセッションを作る前に呼ぶ。今のディレクトリについて、
//!   Claude Code の初回の確認を済ませた印を ~/.claude.json に書く（prepare.rs）。
//!
//! 環境変数（mcp と hook）:
//! - `BANTO_NAME` 自分の名前（manager・worker-1 など）
//! - `BANTO_ROLE` manager か worker
//! - `BANTO_BOX`  自分の受け取り箱のパス
//! - `BANTO_BROWSER` 1 なら、ブラウザーの道具を渡す（作業種別に開いてよいサイトがあるワーカーだけ）
//! - `BANTO_HOST` 1 なら、ホストの内線（naisen）の道具を渡す（作業種別で許したワーカーだけ）

mod browser;
mod hook;
mod host;
mod mcp;
mod prepare;
mod tools;

use std::io::{self, BufRead, Write};

use anyhow::{Context, Result, bail};
use banto_core::SessionBox;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Manager,
    Worker,
}

#[derive(Debug, Clone)]
pub struct Env {
    pub name: String,
    pub role: Role,
    pub sbox: SessionBox,
    /// ブラウザーの道具を使えるか
    pub browser: bool,
    /// ホストの内線（naisen）の道具を使えるか
    pub host: bool,
}

impl Env {
    fn from_env() -> Result<Env> {
        let name = std::env::var("BANTO_NAME").context("環境変数 BANTO_NAME が無い")?;
        let role = match std::env::var("BANTO_ROLE").as_deref() {
            Ok("manager") => Role::Manager,
            Ok("worker") => Role::Worker,
            other => bail!("環境変数 BANTO_ROLE は manager か worker にする（{other:?}）"),
        };
        let root = std::env::var("BANTO_BOX").context("環境変数 BANTO_BOX が無い")?;
        let browser = role == Role::Worker && std::env::var("BANTO_BROWSER").as_deref() == Ok("1");
        let host = role == Role::Worker && std::env::var("BANTO_HOST").as_deref() == Ok("1");
        Ok(Env {
            name,
            role,
            sbox: SessionBox::new(root),
            browser,
            host,
        })
    }
}

fn main() {
    let arg = std::env::args().nth(1);
    let result = match arg.as_deref() {
        Some("mcp") => run_mcp(),
        Some("hook") => run_hook(),
        Some("prepare") => run_prepare(),
        Some("last-conversation") => run_last_conversation(),
        Some("--version") => {
            println!("banto-agent {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            eprintln!(
                "使い方: banto-agent mcp | banto-agent hook | banto-agent prepare | banto-agent last-conversation"
            );
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("banto-agent: {e:#}");
        std::process::exit(1);
    }
}

fn run_mcp() -> Result<()> {
    let env = Env::from_env()?;
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = mcp::handle_line(&env, &line) {
            writeln!(stdout, "{resp}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn run_hook() -> Result<()> {
    let env = Env::from_env()?;
    let mut input = String::new();
    io::Read::read_to_string(&mut io::stdin(), &mut input)?;
    hook::handle(&env, &input)
}

/// `last-conversation [フォルダー]`。そのフォルダー（無ければ今のディレクトリ）での最後の Claude Code の会話の番号を
/// 出す。無ければ終了コード 1。管理アプリが manager を前の会話の続き（`claude --resume <番号>`）で起動するのに使う
/// （`claude --continue` は、会話が無いと「No conversation found to continue」で終わってしまうため）。
fn run_last_conversation() -> Result<()> {
    let home = std::env::var_os("HOME").context("環境変数 HOME が無い")?;
    let dir = match std::env::args().nth(2) {
        Some(d) => d,
        None => std::env::current_dir()
            .context("今のディレクトリが分からない")?
            .to_str()
            .context("今のディレクトリのパスが UTF-8 ではない")?
            .to_string(),
    };
    match prepare::last_conversation(std::path::Path::new(&home), &dir) {
        Some(id) => {
            println!("{id}");
            Ok(())
        }
        None => std::process::exit(1),
    }
}

/// `prepare [フォルダー...]`。フォルダーが無ければ今のディレクトリについて、初回の確認を済ませた印を書く。
fn run_prepare() -> Result<()> {
    let home = std::env::var_os("HOME").context("環境変数 HOME が無い")?;
    let dirs: Vec<String> = std::env::args().skip(2).collect();
    if dirs.is_empty() {
        let dir = std::env::current_dir().context("今のディレクトリが分からない")?;
        let dir = dir
            .to_str()
            .context("今のディレクトリのパスが UTF-8 ではない")?;
        return prepare::run(std::path::Path::new(&home), dir);
    }
    for d in &dirs {
        prepare::run(std::path::Path::new(&home), d)?;
    }
    Ok(())
}
