//! ホストの内線（naisen）（設計書 4.14）。
//!
//! 作業種別で許したワーカー（`host_exec`）が道具で頼むと、ホストで自動で取る内線（`naisen --auto --number N`）を、
//! そのワーカーの作業ディレクトリで起動し、番号を返す。ワーカーはコンテナの中から `naisen call N` でかけて使う。
//! ワーカーが終わったら閉じる。管理アプリが落ちても残らないよう、起動したもののプロセス ID を覚えておき、次の起動のときに止める。

use super::*;
use banto_core::host::{LINE_NUMBERS, LineAction, LineReply};
use std::collections::BTreeMap;

impl Core {
    pub(super) fn drain_lines(
        &self,
        db: &Db,
        mem: &mut Mem,
        rules: &Rules,
        s: &SessionRow,
        rep: &mut TickReport,
    ) -> Result<()> {
        if s.role != "worker" {
            return Ok(());
        }
        let sbox = SessionBox::new(&s.box_dir);
        let reqs = sbox.take_line_requests()?;
        if reqs.is_empty() {
            return Ok(());
        }
        let allowed = s.work_type.as_deref().is_some_and(|t| {
            rules
                .workers
                .iter()
                .any(|w| w.name.as_deref() == Some(t) && w.host_exec)
        });
        for r in reqs {
            let (ok, text) = if !allowed {
                (
                    false,
                    "この作業種別では、ホストの内線は使えません".to_string(),
                )
            } else {
                rep.changed = true;
                match r.action {
                    LineAction::Open => match self.open_line(db, mem, s) {
                        Ok(n) => (true, open_text(n, &s.workdir)),
                        Err(e) => (false, format!("ホストの内線を開けませんでした: {e:#}")),
                    },
                    LineAction::Close => {
                        self.close_line(db, mem, &s.name, s.card)?;
                        (true, "ホストの内線を閉じました。".to_string())
                    }
                }
            };
            sbox.put_line_reply(&LineReply { id: r.id, ok, text })?;
        }
        Ok(())
    }

    /// 内線を開く。もう開いていれば、その番号。
    fn open_line(&self, db: &Db, mem: &mut Mem, s: &SessionRow) -> Result<u16> {
        if let Some((n, line)) = mem.lines.get_mut(&s.name) {
            if line.alive() {
                return Ok(*n);
            }
            mem.lines.remove(&s.name);
        }
        let used: Vec<u16> = mem.lines.values().map(|(n, _)| *n).collect();
        let number = LINE_NUMBERS
            .clone()
            .find(|n| !used.contains(n) && self.lines.free(*n))
            .context("空いている内線の番号がありません")?;
        let log = SessionBox::new(&s.box_dir).host_dir().join("naisen.log");
        let line = self.lines.start(number, Path::new(&s.workdir), &log)?;
        mem.lines.insert(s.name.clone(), (number, line));
        self.save_lines(mem);
        db.log(&format!(
            "{} のために、ホストの内線 {number}（naisen）を開いた（{}）",
            s.name, s.workdir
        ))?;
        db.add_chat_on(
            APP_NAME,
            &format!(
                "{} が、ホスト（この PC）の内線 {number}（naisen）を開きました。閉じるまで、{} はこの PC であなたの権限でコマンドを実行できます。",
                s.name, s.name
            ),
            s.card,
        )?;
        Ok(number)
    }

    fn close_line(&self, db: &Db, mem: &mut Mem, name: &str, card: Option<i64>) -> Result<()> {
        if let Some((n, mut line)) = mem.lines.remove(name) {
            line.stop();
            self.save_lines(mem);
            db.log(&format!("{name} のホストの内線 {n} を閉じた"))?;
            db.add_chat_on(
                APP_NAME,
                &format!("{name} のホストの内線 {n} を閉じました。"),
                card,
            )?;
        }
        Ok(())
    }

    /// 終わったワーカーの内線を閉じる。勝手に終わった内線も、記録から外す。
    pub(super) fn close_lines_of_ended(
        &self,
        db: &Db,
        mem: &mut Mem,
        live: &[SessionRow],
    ) -> Result<()> {
        let names: Vec<String> = mem.lines.keys().cloned().collect();
        for n in names {
            let s = live.iter().find(|s| s.name == n);
            let alive = mem.lines.get_mut(&n).is_some_and(|(_, l)| l.alive());
            if s.is_none() || !alive {
                self.close_line(db, mem, &n, s.and_then(|s| s.card))?;
            }
        }
        Ok(())
    }

    /// 起動したもののプロセス ID を書いておく。
    fn save_lines(&self, mem: &Mem) {
        let pids: BTreeMap<&str, u32> = mem
            .lines
            .iter()
            .map(|(k, (_, l))| (k.as_str(), l.pid()))
            .collect();
        let _ = write_json_atomic(&self.paths.lines_file(), &pids);
    }

    /// 前に起動したまま残っている内線を止める（アプリの起動時）。
    pub fn close_stale_lines(&self) {
        let p = self.paths.lines_file();
        if let Ok(t) = fs::read_to_string(&p)
            && let Ok(pids) = serde_json::from_str::<BTreeMap<String, u32>>(&t)
        {
            for pid in pids.values() {
                self.lines.kill_stale(*pid);
            }
        }
        let _ = fs::remove_file(&p);
    }

    /// 開いている内線をすべて閉じる（アプリを終えるとき）。
    pub fn close_all_lines(&self) {
        let mut g = self.inner.lock().unwrap();
        let (_, mem) = &mut *g;
        for (_, (_, mut l)) in mem.lines.drain() {
            l.stop();
        }
        let _ = fs::remove_file(self.paths.lines_file());
    }
}

/// 開いたときにワーカーに返す、使い方。
fn open_text(n: u16, workdir: &str) -> String {
    format!(
        "ホスト（主人の PC）の内線 {n} を開きました。ホストの作業ディレクトリは {workdir} です。\n\
         コンテナの中で、次のようにかけてから使ってください。\n\
         1. naisen call {n} < /dev/null > /tmp/naisen-call.log 2>&1 &\n\
         2. naisen status で「通話中」になったか確かめる（まだなら少し待つ）\n\
         3. naisen run -n -- <コマンド> でホストで実行する（Windows なら cmd の書き方。パイプなどは引用符でまとめる: naisen run -n 'dir | find \"x\"'）。-C <ホストのフォルダー> で場所を変えられる\n\
         4. naisen send <ここのファイル> <ホストの置き先>・naisen get <ホストのファイル> <ここの置き先> でファイルをやり取りする\n\
         使い終わったら naisen hangup で切り、host_line_close を呼んでください。ホストのファイルを消す・上書きするなど、取り消しにくい操作は、先に manager に確かめてください。"
    )
}
