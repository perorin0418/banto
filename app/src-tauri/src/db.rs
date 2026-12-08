//! 管理アプリのデータ（SQLite）。かんばん・セッション・承認待ちの依頼・記録を持つ（設計書 4.8）。
//! どのコンテナにも渡さない。

use std::path::Path;

use anyhow::{Context, Result};
use banto_core::{Column, Request};
use chrono::{Local, NaiveDate};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

pub struct Db {
    conn: Connection,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Card {
    pub id: i64,
    pub title: String,
    pub source: Option<String>,
    pub column: Column,
    pub assignee: Option<String>,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ChatEntry {
    pub id: i64,
    pub at: String,
    pub from: String,
    pub text: String,
    /// どのカードの話か（カードごとに会話を分けて見せる）。全体の話なら None
    pub card: Option<i64>,
    /// 主人への質問（manager の ask_master）。あれば、画面で選んで答える欄にする
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<banto_core::Question>,
    /// 質問の欄から答えた発言なら、答えた質問（チャットの番号）。その質問の欄だけを閉じる
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SessionRow {
    pub name: String,
    /// manager か worker
    pub role: String,
    pub profile: String,
    pub workdir: String,
    pub container: String,
    /// ホスト側の受け取り箱のパス
    pub box_dir: String,
    pub card: Option<i64>,
    pub started_at: String,
    /// 終わっていなければ None
    pub ended_at: Option<String>,
    /// Claude Code のモデル（--model）。既定なら None
    pub model: Option<String>,
    /// 追加のフォルダーを見せるワーカーの、専用のコンテナを作るためのフォルダー（koya のカレントディレクトリ）
    pub space: Option<String>,
    /// 追加で見せているフォルダー（改行区切り）
    pub extra_dirs: Option<String>,
    /// ワーカーの作業種別の名前（覚え書きを取り込むため）
    pub work_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Approval {
    pub id: i64,
    pub from: String,
    pub request: Request,
    pub reason: String,
    pub card: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LogEntry {
    pub at: String,
    pub text: String,
}

fn now() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS cards (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  source TEXT,
  col TEXT NOT NULL,
  assignee TEXT,
  note TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS card_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  card INTEGER NOT NULL,
  at TEXT NOT NULL,
  actor TEXT NOT NULL,
  detail TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
  name TEXT PRIMARY KEY,
  role TEXT NOT NULL,
  profile TEXT NOT NULL,
  workdir TEXT NOT NULL,
  container TEXT NOT NULL,
  box_dir TEXT NOT NULL,
  card INTEGER,
  started_at TEXT NOT NULL,
  ended_at TEXT
);
CREATE TABLE IF NOT EXISTS starts (
  name TEXT NOT NULL,
  day TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS approvals (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  sender TEXT NOT NULL,
  request TEXT NOT NULL,
  reason TEXT NOT NULL,
  card INTEGER,
  created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS grants (
  path TEXT PRIMARY KEY,
  at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS chat (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at TEXT NOT NULL,
  sender TEXT NOT NULL,
  text TEXT NOT NULL,
  card INTEGER
);
CREATE TABLE IF NOT EXISTS watch_runs (
  name TEXT PRIMARY KEY,
  at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS log (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at TEXT NOT NULL,
  text TEXT NOT NULL
);
"#;

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        let conn =
            Connection::open(path).with_context(|| format!("{} を開けない", path.display()))?;
        Db::init(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Db> {
        Db::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Db> {
        conn.execute_batch(SCHEMA)?;
        // 前の版で作ったデータベースに、足した列を足す
        for (table, col, ty) in [
            ("cards", "archived_at", "TEXT"),
            ("cards", "deleted_at", "TEXT"),
            ("sessions", "model", "TEXT"),
            ("sessions", "space", "TEXT"),
            ("sessions", "extra_dirs", "TEXT"),
            ("sessions", "work_type", "TEXT"),
            ("chat", "card", "INTEGER"),
            ("chat", "questions", "TEXT"),
            ("chat", "answers", "INTEGER"),
        ] {
            let has: bool = conn
                .prepare(&format!(
                    "SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{col}'"
                ))?
                .exists([])?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {ty}"))?;
            }
        }
        Ok(Db { conn })
    }

    // ---- かんばん ----

    pub fn create_card(
        &self,
        title: &str,
        source: Option<&str>,
        column: Column,
        actor: &str,
    ) -> Result<i64> {
        let t = now();
        self.conn.execute(
            "INSERT INTO cards (title, source, col, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![title, source, column.as_str(), t],
        )?;
        let id = self.conn.last_insert_rowid();
        self.card_event(id, actor, &format!("起票: {title}（{}）", column.label()))?;
        Ok(id)
    }

    pub fn card(&self, id: i64) -> Result<Option<Card>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, title, source, col, assignee, note, created_at, updated_at FROM cards WHERE id = ?1 AND deleted_at IS NULL",
                [id],
                row_card,
            )
            .optional()?)
    }

    /// 消していないカードの番号（アーカイブしたものも含む）。チャットの「#番号」をカードへのリンクにするのに使う。
    pub fn card_ids(&self) -> Result<Vec<i64>> {
        let mut st = self
            .conn
            .prepare("SELECT id FROM cards WHERE deleted_at IS NULL ORDER BY id")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// かんばんに出すカード（アーカイブしたものを除く）。
    pub fn cards(&self) -> Result<Vec<Card>> {
        let mut st = self.conn.prepare(
            "SELECT id, title, source, col, assignee, note, created_at, updated_at FROM cards WHERE archived_at IS NULL AND deleted_at IS NULL ORDER BY id",
        )?;
        let rows = st.query_map([], row_card)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// アーカイブしたカード（新しくアーカイブしたものから）と、アーカイブした時刻。
    pub fn archived_cards(&self) -> Result<Vec<(Card, String)>> {
        let mut st = self.conn.prepare(
            "SELECT id, title, source, col, assignee, note, created_at, updated_at, archived_at FROM cards WHERE archived_at IS NOT NULL AND deleted_at IS NULL ORDER BY archived_at DESC, id DESC",
        )?;
        let rows = st.query_map([], |r| Ok((row_card(r)?, r.get(8)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn is_archived(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn
            .prepare("SELECT 1 FROM cards WHERE id = ?1 AND archived_at IS NOT NULL")?
            .exists([id])?)
    }

    /// カードを削除する（かんばんにもアーカイブにも出さない。記録のために印を付けて残す）。
    /// そのカードの承認待ちも消す。消したら true。
    pub fn delete_card(&self, id: i64, actor: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE cards SET deleted_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            params![id, now()],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        self.conn
            .execute("DELETE FROM approvals WHERE card = ?1", [id])?;
        self.card_event(id, actor, "削除した")?;
        Ok(true)
    }

    /// 完了したカードをアーカイブする（完了でないもの・アーカイブ済みのものは変えない）。変えた枚数を返す。
    pub fn archive_cards(&self, ids: &[i64], actor: &str) -> Result<usize> {
        let mut n = 0;
        for id in ids {
            let changed = self.conn.execute(
                "UPDATE cards SET archived_at = ?2 WHERE id = ?1 AND col = 'done' AND archived_at IS NULL",
                params![id, now()],
            )?;
            if changed > 0 {
                self.card_event(*id, actor, "アーカイブした")?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// アーカイブから戻す（完了の列に戻る）。
    pub fn unarchive_card(&self, id: i64, actor: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE cards SET archived_at = NULL WHERE id = ?1 AND archived_at IS NOT NULL",
            [id],
        )?;
        if changed > 0 {
            self.card_event(id, actor, "アーカイブから戻した")?;
        }
        Ok(changed > 0)
    }

    /// カードを更新する。None の項目は変えない。カードが無ければ false。
    pub fn update_card(
        &self,
        id: i64,
        column: Option<Column>,
        assignee: Option<&str>,
        note: Option<&str>,
        actor: &str,
    ) -> Result<bool> {
        let Some(cur) = self.card(id)? else {
            return Ok(false);
        };
        let col = column.unwrap_or(cur.column);
        let assignee = assignee.map(str::to_string).or(cur.assignee);
        let note = note.map(str::to_string).or(cur.note);
        self.conn.execute(
            "UPDATE cards SET col = ?2, assignee = ?3, note = ?4, updated_at = ?5 WHERE id = ?1",
            params![id, col.as_str(), assignee, note, now()],
        )?;
        let mut parts = vec![];
        if col != cur.column {
            parts.push(format!("{} → {}", cur.column.label(), col.label()));
        }
        if let Some(n) = &note {
            parts.push(format!("状況: {n}"));
        }
        if !parts.is_empty() {
            self.card_event(id, actor, &parts.join(" / "))?;
        }
        Ok(true)
    }

    pub fn card_event(&self, card: i64, actor: &str, detail: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO card_events (card, at, actor, detail) VALUES (?1, ?2, ?3, ?4)",
            params![card, now(), actor, detail],
        )?;
        Ok(())
    }

    pub fn card_events(&self, card: i64) -> Result<Vec<(String, String, String)>> {
        let mut st = self
            .conn
            .prepare("SELECT at, actor, detail FROM card_events WHERE card = ?1 ORDER BY id")?;
        let rows = st.query_map([card], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- セッション ----

    pub fn upsert_session(&self, s: &SessionRow) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions (name, role, profile, workdir, container, box_dir, card, started_at, ended_at, model, space, extra_dirs, work_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(name) DO UPDATE SET role=?2, profile=?3, workdir=?4, container=?5, box_dir=?6,
               card=?7, started_at=?8, ended_at=?9, model=?10, space=?11, extra_dirs=?12, work_type=?13",
            params![
                s.name, s.role, s.profile, s.workdir, s.container, s.box_dir, s.card, s.started_at,
                s.ended_at, s.model, s.space, s.extra_dirs, s.work_type
            ],
        )?;
        Ok(())
    }

    pub fn session(&self, name: &str) -> Result<Option<SessionRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT name, role, profile, workdir, container, box_dir, card, started_at, ended_at, model, space, extra_dirs, work_type FROM sessions WHERE name = ?1",
                [name],
                row_session,
            )
            .optional()?)
    }

    /// 終わっていないセッション。
    pub fn live_sessions(&self) -> Result<Vec<SessionRow>> {
        let mut st = self.conn.prepare(
            "SELECT name, role, profile, workdir, container, box_dir, card, started_at, ended_at, model, space, extra_dirs, work_type
             FROM sessions WHERE ended_at IS NULL ORDER BY role DESC, name",
        )?;
        let rows = st.query_map([], row_session)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 終わったとしたセッションを、動いているものに戻す（実は動いていたとき）。
    pub fn reopen_session(&self, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET ended_at = NULL WHERE name = ?1",
            params![name],
        )?;
        Ok(())
    }

    pub fn end_session(&self, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET ended_at = ?2 WHERE name = ?1 AND ended_at IS NULL",
            params![name, now()],
        )?;
        Ok(())
    }

    pub fn record_start(&self, name: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO starts (name, day) VALUES (?1, ?2)",
            params![name, today().to_string()],
        )?;
        Ok(())
    }

    pub fn starts_today(&self) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM starts WHERE day = ?1",
            [today().to_string()],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    // ---- 承認待ちの依頼 ----

    pub fn add_approval(
        &self,
        from: &str,
        request: &Request,
        reason: &str,
        card: Option<i64>,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO approvals (sender, request, reason, card, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![from, serde_json::to_string(request)?, reason, card, now()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn approvals(&self) -> Result<Vec<Approval>> {
        let mut st = self.conn.prepare(
            "SELECT id, sender, request, reason, card, created_at FROM approvals ORDER BY id",
        )?;
        let rows = st.query_map([], |r| {
            let req: String = r.get(2)?;
            Ok(Approval {
                id: r.get(0)?,
                from: r.get(1)?,
                request: serde_json::from_str(&req).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?,
                reason: r.get(3)?,
                card: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn take_approval(&self, id: i64) -> Result<Option<Approval>> {
        let a = self.approvals()?.into_iter().find(|a| a.id == id);
        if a.is_some() {
            self.conn
                .execute("DELETE FROM approvals WHERE id = ?1", [id])?;
        }
        Ok(a)
    }

    /// カードに付いた、ワーカーの起動の承認待ちを消して返す（代わりのワーカーが、そのカードで起動したとき）。
    pub fn drop_start_approvals(&self, card: i64) -> Result<Vec<Approval>> {
        let gone: Vec<Approval> = self
            .approvals()?
            .into_iter()
            .filter(|a| a.card == Some(card) && matches!(a.request, Request::StartWorker { .. }))
            .collect();
        for a in &gone {
            self.conn
                .execute("DELETE FROM approvals WHERE id = ?1", [a.id])?;
        }
        Ok(gone)
    }

    // ---- 見張り ----

    /// 見張りを最後に頼んだ時刻（無ければ None）。
    pub fn watch_last(&self, name: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT at FROM watch_runs WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_watch_last(&self, name: &str, at: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO watch_runs (name, at) VALUES (?1, ?2) ON CONFLICT(name) DO UPDATE SET at = ?2",
            params![name, at],
        )?;
        Ok(())
    }

    /// これまでに動かしたことのある見張りの名前。
    pub fn watch_names(&self) -> Result<Vec<String>> {
        let mut st = self
            .conn
            .prepare("SELECT name FROM watch_runs ORDER BY name")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- 人が見せてよいとしたフォルダー ----

    pub fn add_grant(&self, path: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO grants (path, at) VALUES (?1, ?2) ON CONFLICT(path) DO NOTHING",
            params![path, now()],
        )?;
        Ok(())
    }

    pub fn grants(&self) -> Result<Vec<String>> {
        let mut st = self.conn.prepare("SELECT path FROM grants ORDER BY at")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- チャット（人と manager のやり取り） ----

    /// チャットに1件足す。sender は master（人）・manager・banto（管理アプリの知らせ）。
    pub fn add_chat(&self, sender: &str, text: &str) -> Result<i64> {
        self.add_chat_on(sender, text, None)
    }

    /// カードの話としてチャットに書く（カードを開いた画面の会話にも出る）。
    pub fn add_chat_on(&self, sender: &str, text: &str, card: Option<i64>) -> Result<i64> {
        self.add_chat_with(sender, text, card, &[], None)
    }

    /// 質問を付けてチャットに書く（text は、文として読める形）。
    pub fn add_chat_with(
        &self,
        sender: &str,
        text: &str,
        card: Option<i64>,
        questions: &[banto_core::Question],
        answers: Option<i64>,
    ) -> Result<i64> {
        let qs = if questions.is_empty() {
            None
        } else {
            Some(serde_json::to_string(questions)?)
        };
        self.conn.execute(
            "INSERT INTO chat (at, sender, text, card, questions, answers) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now(), sender, text, card, qs, answers],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    fn chat_rows(&self, sql: &str, p: impl rusqlite::Params) -> Result<Vec<ChatEntry>> {
        let mut st = self.conn.prepare(sql)?;
        let rows = st.query_map(p, |r| {
            Ok(ChatEntry {
                id: r.get(0)?,
                at: r.get(1)?,
                from: r.get(2)?,
                text: r.get(3)?,
                card: r.get(4)?,
                // 読めない質問は無いものとして、文だけを見せる
                questions: r
                    .get::<_, Option<String>>(5)?
                    .and_then(|q| serde_json::from_str(&q).ok())
                    .unwrap_or_default(),
                answers: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 新しいものから n 件を、古い順に返す。
    pub fn recent_chat(&self, n: usize) -> Result<Vec<ChatEntry>> {
        self.chat_rows(
            "SELECT id, at, sender, text, card, questions, answers FROM (SELECT * FROM chat ORDER BY id DESC LIMIT ?1) ORDER BY id",
            [n as i64],
        )
    }

    /// そのカードの会話を、古い順に全部返す。
    pub fn card_chat(&self, card: i64) -> Result<Vec<ChatEntry>> {
        self.chat_rows(
            "SELECT id, at, sender, text, card, questions, answers FROM chat WHERE card = ?1 ORDER BY id",
            [card],
        )
    }

    // ---- 記録 ----

    pub fn log(&self, text: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO log (at, text) VALUES (?1, ?2)",
            params![now(), text],
        )?;
        Ok(())
    }

    pub fn recent_log(&self, n: usize) -> Result<Vec<LogEntry>> {
        let mut st = self
            .conn
            .prepare("SELECT at, text FROM log ORDER BY id DESC LIMIT ?1")?;
        let rows = st.query_map([n as i64], |r| {
            Ok(LogEntry {
                at: r.get(0)?,
                text: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}

fn row_card(r: &rusqlite::Row) -> rusqlite::Result<Card> {
    let col: String = r.get(3)?;
    Ok(Card {
        id: r.get(0)?,
        title: r.get(1)?,
        source: r.get(2)?,
        column: Column::parse(&col).unwrap_or(Column::Inbox),
        assignee: r.get(4)?,
        note: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

fn row_session(r: &rusqlite::Row) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        name: r.get(0)?,
        role: r.get(1)?,
        profile: r.get(2)?,
        workdir: r.get(3)?,
        container: r.get(4)?,
        box_dir: r.get(5)?,
        card: r.get(6)?,
        started_at: r.get(7)?,
        ended_at: r.get(8)?,
        model: r.get(9)?,
        space: r.get(10)?,
        extra_dirs: r.get(11)?,
        work_type: r.get(12)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive() {
        let db = Db::open_in_memory().unwrap();
        let a = db.create_card("a", None, Column::Done, "人").unwrap();
        let b = db.create_card("b", None, Column::Review, "人").unwrap();
        assert_eq!(db.archive_cards(&[a, b], "あなた").unwrap(), 1, "完了だけ");
        assert_eq!(
            db.cards().unwrap().iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![b]
        );
        assert_eq!(db.archived_cards().unwrap()[0].0.id, a);
        assert!(db.is_archived(a).unwrap());
        assert!(db.unarchive_card(a, "あなた").unwrap());
        assert_eq!(db.cards().unwrap().len(), 2);
        assert!(!db.unarchive_card(a, "あなた").unwrap());
    }

    #[test]
    fn delete_card() {
        let db = Db::open_in_memory().unwrap();
        let a = db.create_card("a", None, Column::WaitingYou, "人").unwrap();
        let b = db.create_card("b", None, Column::Done, "人").unwrap();
        db.archive_cards(&[b], "あなた").unwrap();
        db.add_approval(
            "manager",
            &Request::StopWorker {
                name: "worker-1".into(),
            },
            "x",
            Some(a),
        )
        .unwrap();
        assert!(db.delete_card(a, "あなた").unwrap());
        assert!(db.delete_card(b, "あなた").unwrap());
        assert!(!db.delete_card(a, "あなた").unwrap(), "2回目は無い");
        assert!(db.cards().unwrap().is_empty());
        assert!(db.archived_cards().unwrap().is_empty());
        assert!(db.card(a).unwrap().is_none());
        assert!(db.approvals().unwrap().is_empty());
        assert!(db.card_events(a).unwrap().iter().any(|e| e.2 == "削除した"));
    }

    #[test]
    fn old_database_gets_archive_column() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE cards (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, source TEXT, col TEXT NOT NULL, assignee TEXT, note TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);",
        )
        .unwrap();
        let db = Db::init(conn).unwrap();
        let a = db.create_card("a", None, Column::Done, "人").unwrap();
        assert_eq!(db.archive_cards(&[a], "あなた").unwrap(), 1);
        // 2回開いても壊れない
        let db = Db::init(db.conn).unwrap();
        assert!(db.cards().unwrap().is_empty());
    }

    #[test]
    fn cards() {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .create_card("誤字", Some("あなた"), Column::Inbox, "人")
            .unwrap();
        assert!(
            db.update_card(id, Some(Column::Working), Some("worker-1"), None, "banto")
                .unwrap()
        );
        let c = db.card(id).unwrap().unwrap();
        assert_eq!(c.column, Column::Working);
        assert_eq!(c.assignee.as_deref(), Some("worker-1"));
        assert!(!db.update_card(99, None, None, None, "x").unwrap());
        assert_eq!(db.card_events(id).unwrap().len(), 2);
    }

    #[test]
    fn sessions_and_starts() {
        let db = Db::open_in_memory().unwrap();
        let s = SessionRow {
            name: "worker-1".into(),
            role: "worker".into(),
            profile: "banto-dev".into(),
            workdir: "/w".into(),
            container: "c".into(),
            box_dir: "/b".into(),
            card: Some(1),
            started_at: now(),
            ended_at: None,
            model: None,
            space: None,
            extra_dirs: None,
            work_type: None,
        };
        db.upsert_session(&s).unwrap();
        db.record_start("worker-1").unwrap();
        assert_eq!(db.live_sessions().unwrap().len(), 1);
        assert_eq!(db.starts_today().unwrap(), 1);
        db.end_session("worker-1").unwrap();
        assert!(db.live_sessions().unwrap().is_empty());
        db.upsert_session(&s).unwrap();
        assert_eq!(db.live_sessions().unwrap().len(), 1);
    }

    #[test]
    fn approvals() {
        let db = Db::open_in_memory().unwrap();
        let r = Request::StopWorker {
            name: "worker-1".into(),
        };
        let id = db.add_approval("manager", &r, "理由", None).unwrap();
        assert_eq!(db.approvals().unwrap()[0].request, r);
        assert!(db.take_approval(id).unwrap().is_some());
        assert!(db.take_approval(id).unwrap().is_none());
    }
}
