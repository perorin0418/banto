//! ターミナル画面。`koya attach` を疑似端末（Windows では ConPTY）で動かし、
//! 出力を画面（xterm.js）へ送り、画面の入力を書き込む。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::prep::Prep;

use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

struct Term {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
}

/// 準備中のコンテナの端末（banto が持つ疑似端末）につないだ画面。
struct Mirror {
    prep: Arc<dyn Prep>,
    stop: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct Terminals {
    next: AtomicU32,
    terms: Mutex<HashMap<u32, Term>>,
    mirrors: Mutex<HashMap<u32, Mirror>>,
}

impl Terminals {
    /// 開いて番号を返す。`on_output` は出力が来るたび、`on_exit` は終わったときに別のスレッドから呼ばれる。
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &self,
        program: &str,
        args: &[String],
        cwd: &str,
        cols: u16,
        rows: u16,
        on_output: impl Fn(u32, &[u8]) + Send + 'static,
        on_exit: impl FnOnce(u32) + Send + 'static,
    ) -> Result<u32> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("疑似端末を開けない")?;
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        cmd.cwd(cwd);
        // koya は PWD が無いと、リンクを解決したパスを作業ディレクトリにする
        cmd.env("PWD", cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("KOYA_NO_UPDATE_CHECK", "1");
        let child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("{program} を起動できない"))?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.terms.lock().unwrap().insert(
            id,
            Term {
                master: pair.master,
                writer,
                child,
            },
        );
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => on_output(id, &buf[..n]),
                }
            }
            on_exit(id);
        });
        Ok(id)
    }

    /// 準備中のコンテナの端末につなぐ。これまでの出力を最初から送り、そのあとは新しい出力を送る。
    /// 入力は準備の端末に書き込む。準備が終わると on_exit を呼ぶ。
    pub fn open_mirror(
        &self,
        prep: Arc<dyn Prep>,
        cols: u16,
        rows: u16,
        on_output: impl Fn(u32, &[u8]) + Send + 'static,
        on_exit: impl FnOnce(u32) + Send + 'static,
    ) -> u32 {
        prep.resize(cols, rows);
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let stop = Arc::new(AtomicBool::new(false));
        self.mirrors.lock().unwrap().insert(
            id,
            Mirror {
                prep: prep.clone(),
                stop: stop.clone(),
            },
        );
        std::thread::spawn(move || {
            let mut pos = 0;
            loop {
                let (bytes, total) = prep.output(pos);
                if !bytes.is_empty() {
                    on_output(id, &bytes);
                }
                pos = total;
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                if prep.exit().is_some() {
                    let (bytes, _) = prep.output(pos);
                    if !bytes.is_empty() {
                        on_output(id, &bytes);
                    }
                    on_exit(id);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        id
    }

    pub fn write(&self, id: u32, data: &[u8]) -> Result<()> {
        if let Some(m) = self.mirrors.lock().unwrap().get(&id) {
            return m.prep.write(data);
        }
        let mut terms = self.terms.lock().unwrap();
        let t = terms.get_mut(&id).context("その端末はもう閉じている")?;
        t.writer.write_all(data)?;
        t.writer.flush()?;
        Ok(())
    }

    pub fn resize(&self, id: u32, cols: u16, rows: u16) -> Result<()> {
        if let Some(m) = self.mirrors.lock().unwrap().get(&id) {
            m.prep.resize(cols, rows);
            return Ok(());
        }
        let terms = self.terms.lock().unwrap();
        let t = terms.get(&id).context("その端末はもう閉じている")?;
        t.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        Ok(())
    }

    /// 閉じる（`koya attach` を終わらせるだけで、セッションは動き続ける）。
    pub fn close(&self, id: u32) {
        // 準備の端末は閉じない（画面を閉じても、準備は続ける）
        if let Some(m) = self.mirrors.lock().unwrap().remove(&id) {
            m.stop.store(true, Ordering::Relaxed);
            return;
        }
        if let Some(mut t) = self.terms.lock().unwrap().remove(&id) {
            let _ = t.child.kill();
        }
    }
}
