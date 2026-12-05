//! コンテナの準備（`koya run`）を、人がつなげる端末（疑似端末。Windows では ConPTY）の中で動かす（設計書 4.6.3）。
//!
//! 準備の途中で koya が人の入力を求めても（ネットワーク共有のパスワード、確認、初回の設定など）、
//! 「画面」からこの端末につないで答えられる。出力は覚えておき、あとからつないだ画面にも最初から見せる。

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// 覚えておく出力の上限（超えたら古い方を捨てる）。
const MAX_OUTPUT: usize = 1024 * 1024;

/// 動いている準備。
pub trait Prep: Send + Sync {
    /// `from` バイト目からの出力と、今までの出力の長さ（捨てた分も数える）。
    fn output(&self, from: usize) -> (Vec<u8>, usize);
    /// 最後に出力があってからの時間。
    fn idle_for(&self) -> Duration;
    /// 終わっていれば、成功したか。
    fn exit(&self) -> Option<bool>;
    fn write(&self, data: &[u8]) -> Result<()>;
    fn resize(&self, cols: u16, rows: u16);
    fn kill(&self);
}

/// 出力の記録（捨てた分の長さも覚える）。
#[derive(Default)]
struct OutBuf {
    data: Vec<u8>,
    dropped: usize,
}

pub struct PtyPrep {
    out: Mutex<OutBuf>,
    last: Mutex<Instant>,
    exit: Mutex<Option<bool>>,
    writer: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

impl PtyPrep {
    /// `program args` を `cwd` で、疑似端末の中で動かす。
    pub fn spawn(
        program: &str,
        args: &[String],
        cwd: &str,
        env: &[(&str, &str)],
    ) -> Result<Arc<PtyPrep>> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 30,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("疑似端末を開けない")?;
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("{program} を起動できない"))?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let killer = child.clone_killer();
        let prep = Arc::new(PtyPrep {
            out: Mutex::new(OutBuf::default()),
            last: Mutex::new(Instant::now()),
            exit: Mutex::new(None),
            writer: Mutex::new(writer),
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
        });
        {
            let prep = prep.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            // Windows の ConPTY は、始めにカーソル位置を問い合わせ（ESC[6n）、答えが来るまで出力を止める。
                            // 画面（xterm.js）につながる前でも進むよう、ここで答える。
                            if contains(&buf[..n], b"\x1b[6n") {
                                let _ = prep.write(b"\x1b[1;1R");
                            }
                            prep.push(&buf[..n]);
                        }
                    }
                }
            });
        }
        {
            let prep = prep.clone();
            std::thread::spawn(move || {
                let ok = child.wait().map(|s| s.success()).unwrap_or(false);
                // 最後の出力を読み切るまで少し待つ
                std::thread::sleep(Duration::from_millis(300));
                *prep.exit.lock().unwrap() = Some(ok);
            });
        }
        Ok(prep)
    }

    fn push(&self, bytes: &[u8]) {
        let mut out = self.out.lock().unwrap();
        out.data.extend_from_slice(bytes);
        if out.data.len() > MAX_OUTPUT {
            let cut = out.data.len() - MAX_OUTPUT;
            out.data.drain(..cut);
            out.dropped += cut;
        }
        *self.last.lock().unwrap() = Instant::now();
    }
}

impl Prep for PtyPrep {
    fn output(&self, from: usize) -> (Vec<u8>, usize) {
        let out = self.out.lock().unwrap();
        let total = out.dropped + out.data.len();
        let start = from.saturating_sub(out.dropped).min(out.data.len());
        (out.data[start..].to_vec(), total)
    }
    fn idle_for(&self) -> Duration {
        self.last.lock().unwrap().elapsed()
    }
    fn exit(&self) -> Option<bool> {
        *self.exit.lock().unwrap()
    }
    fn write(&self, data: &[u8]) -> Result<()> {
        let mut w = self.writer.lock().unwrap();
        w.write_all(data)?;
        w.flush()?;
        *self.last.lock().unwrap() = Instant::now();
        Ok(())
    }
    fn resize(&self, cols: u16, rows: u16) {
        let _ = self.master.lock().unwrap().resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }
    fn kill(&self) {
        let _ = self.killer.lock().unwrap().kill();
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// 出力の終わりの数行を、端末の制御文字を除いて文字にする。
pub fn tail_text(prep: &dyn Prep, lines: usize) -> String {
    let (bytes, _) = prep.output(0);
    let text = strip_ansi(&String::from_utf8_lossy(&bytes));
    let all: Vec<&str> = text
        .lines()
        .map(|l| l.rsplit('\r').next().unwrap_or(l).trim_end())
        .filter(|l| !l.is_empty())
        .collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// 入力を待っているらしいか。出力が止まっていて、最後の行が問いかけ（: ? > で終わる）なら少しで、そうでなくても長く止まっていれば。
pub fn looks_waiting(prep: &dyn Prep) -> bool {
    if prep.exit().is_some() {
        return false;
    }
    let idle = prep.idle_for();
    if idle >= Duration::from_secs(90) {
        return true;
    }
    if idle < Duration::from_secs(3) {
        return false;
    }
    let last = tail_text(prep, 1);
    let last = last.trim_end();
    ['：', ':', '?', '？', '>', ']']
        .iter()
        .any(|c| last.ends_with(*c))
}

/// 端末の制御文字（ESC で始まる列）を除く。
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI: 終わりの文字（@ から ~）まで飛ばす
            Some('[') => {
                for d in chars.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            }
            // OSC: BEL か ESC \ まで飛ばす
            Some(']') => {
                while let Some(d) = chars.next() {
                    if d == '\u{7}' {
                        break;
                    }
                    if d == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
pub mod fake {
    //! テスト用の準備。出力と終わり方を外から決める。
    use super::*;

    #[derive(Default)]
    pub struct FakePrep {
        pub out: Mutex<Vec<u8>>,
        pub exit: Mutex<Option<bool>>,
        pub idle: Mutex<Duration>,
        pub input: Mutex<Vec<u8>>,
        pub killed: Mutex<bool>,
    }

    impl Prep for FakePrep {
        fn output(&self, from: usize) -> (Vec<u8>, usize) {
            let o = self.out.lock().unwrap();
            (o[from.min(o.len())..].to_vec(), o.len())
        }
        fn idle_for(&self) -> Duration {
            *self.idle.lock().unwrap()
        }
        fn exit(&self) -> Option<bool> {
            *self.exit.lock().unwrap()
        }
        fn write(&self, data: &[u8]) -> Result<()> {
            self.input.lock().unwrap().extend_from_slice(data);
            Ok(())
        }
        fn resize(&self, _: u16, _: u16) {}
        fn kill(&self) {
            *self.killed.lock().unwrap() = true;
            *self.exit.lock().unwrap() = Some(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakePrep;
    use super::*;

    #[test]
    fn waiting_detection() {
        let p = FakePrep::default();
        p.out.lock().unwrap().extend_from_slice(
            "koya: 作成します\r\n\u{1b}[1mEXAMPLE\\x のパスワード:\u{1b}[0m ".as_bytes(),
        );
        *p.idle.lock().unwrap() = Duration::from_secs(1);
        assert!(!looks_waiting(&p), "出力したばかり");
        *p.idle.lock().unwrap() = Duration::from_secs(5);
        assert!(looks_waiting(&p), "問いかけで止まっている");
        assert_eq!(tail_text(&p, 1), "EXAMPLE\\x のパスワード:");
        // 問いかけでなければ、長く止まるまで待つ
        let q = FakePrep::default();
        q.out
            .lock()
            .unwrap()
            .extend_from_slice(b"building step 3/5\n");
        *q.idle.lock().unwrap() = Duration::from_secs(30);
        assert!(!looks_waiting(&q));
        *q.idle.lock().unwrap() = Duration::from_secs(120);
        assert!(looks_waiting(&q));
        *q.exit.lock().unwrap() = Some(true);
        assert!(!looks_waiting(&q), "終わったものは待っていない");
    }

    #[test]
    fn pty_runs_and_captures() {
        if cfg!(windows) {
            return;
        }
        let p = PtyPrep::spawn(
            "sh",
            &["-c".into(), "printf 'name? '; read x; echo got:$x".into()],
            "/",
            &[],
        )
        .unwrap();
        let t0 = Instant::now();
        while !tail_text(p.as_ref(), 1).contains("name?") && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        p.write(b"banto\r").unwrap();
        while p.exit().is_none() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(p.exit(), Some(true));
        assert!(tail_text(p.as_ref(), 3).contains("got:banto"));
        let (all, total) = p.output(0);
        assert_eq!(all.len(), total);
        let (rest, _) = p.output(total);
        assert!(rest.is_empty());
    }
}
