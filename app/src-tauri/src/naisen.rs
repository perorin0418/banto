//! ホストの内線（naisen）を起動・停止する（設計書 4.14）。
//!
//! ワーカーが頼むと、管理アプリがホストで自動で取る内線（`naisen --auto --number N`）を、そのワーカーの作業ディレクトリで起動する。
//! テストでは偽物（[`fake::FakeLines`]）に差し替える。

use std::fs::File;
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use banto_core::host::line_port;

/// 起動した内線。
pub trait RunningLine: Send {
    fn pid(&self) -> u32;
    /// まだ動いているか
    fn alive(&mut self) -> bool;
    fn stop(&mut self);
}

pub trait LineHost: Send + Sync {
    /// その番号が空いているか（ほかの naisen などが待ち受けていないか）
    fn free(&self, number: u16) -> bool;
    /// 内線を起動する。待ち受けを始めるまで待つ。出力は log に書く
    fn start(&self, number: u16, dir: &Path, log: &Path) -> Result<Box<dyn RunningLine>>;
    /// 前に起動した内線を、番号（プロセス ID）で止める（管理アプリが起動し直したとき）。naisen でなければ何もしない
    fn kill_stale(&self, pid: u32);
}

/// 使えないとき（テストの既定）。
pub struct NoLines;

impl LineHost for NoLines {
    fn free(&self, _: u16) -> bool {
        true
    }
    fn start(&self, _: u16, _: &Path, _: &Path) -> Result<Box<dyn RunningLine>> {
        bail!("この管理アプリでは、ホストの内線は使えません")
    }
    fn kill_stale(&self, _: u32) {}
}

/// 本物。naisen は BANTO_NAISEN（無ければ PATH の naisen）。
pub struct SystemLines;

fn naisen_bin() -> String {
    std::env::var("BANTO_NAISEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "naisen".into())
}

fn port_free(number: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, line_port(number))).is_ok()
}

#[cfg(windows)]
fn no_window(c: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0800_0000)
}
#[cfg(not(windows))]
fn no_window(c: &mut Command) -> &mut Command {
    c
}

struct SystemLine(Child);

impl RunningLine for SystemLine {
    fn pid(&self) -> u32 {
        self.0.id()
    }
    fn alive(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
    fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl LineHost for SystemLines {
    fn free(&self, number: u16) -> bool {
        port_free(number)
    }

    fn start(&self, number: u16, dir: &Path, log: &Path) -> Result<Box<dyn RunningLine>> {
        if !dir.is_dir() {
            bail!("ホストの作業ディレクトリ {} がありません", dir.display());
        }
        if let Some(p) = log.parent() {
            std::fs::create_dir_all(p)?;
        }
        let out = File::create(log).with_context(|| format!("{} を作れない", log.display()))?;
        let bin = naisen_bin();
        let child = no_window(
            Command::new(&bin)
                .args(["--auto", "--number", &number.to_string()])
                .current_dir(dir)
                .stdin(Stdio::null())
                .stdout(out.try_clone()?)
                .stderr(out),
        )
        .spawn()
        .with_context(|| {
            format!("ホストで naisen（{bin}）を起動できない。naisen を入れて PATH を通すか、BANTO_NAISEN にその場所を書いてください")
        })?;
        let mut line = SystemLine(child);
        // 待ち受けを始めるまで待つ
        let t0 = Instant::now();
        loop {
            if !line.alive() {
                let text = std::fs::read_to_string(log).unwrap_or_default();
                bail!("naisen がすぐに終わりました: {}", text.trim());
            }
            if !port_free(number) {
                return Ok(Box::new(line));
            }
            if t0.elapsed() > Duration::from_secs(10) {
                line.stop();
                bail!("naisen が待ち受けを始めませんでした（番号 {number}）");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn kill_stale(&self, pid: u32) {
        #[cfg(windows)]
        {
            // 名前が naisen.exe のときだけ止める（番号が、ほかのプロセスに使い回されていることがあるため）
            let _ = no_window(Command::new("taskkill").args([
                "/F",
                "/PID",
                &pid.to_string(),
                "/FI",
                "IMAGENAME eq naisen.exe",
            ]))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        }
        #[cfg(not(windows))]
        {
            let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            if String::from_utf8_lossy(&cmdline).contains("naisen") {
                let _ = Command::new("kill").arg(pid.to_string()).status();
            }
        }
    }
}

#[cfg(test)]
pub mod fake {
    //! テスト用。起動・停止を覚える。
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    #[derive(Default, Clone)]
    pub struct FakeLines {
        /// 起動した番号と場所
        pub started: Arc<Mutex<Vec<(u16, PathBuf)>>>,
        /// 止めた番号
        pub stopped: Arc<Mutex<Vec<u16>>>,
        /// 使われている番号（ほかの naisen の代わり）
        pub busy: Arc<Mutex<Vec<u16>>>,
        pub killed: Arc<Mutex<Vec<u32>>>,
    }

    struct FakeLine {
        number: u16,
        stopped: Arc<Mutex<Vec<u16>>>,
        on: bool,
    }

    impl RunningLine for FakeLine {
        fn pid(&self) -> u32 {
            1000 + self.number as u32
        }
        fn alive(&mut self) -> bool {
            self.on
        }
        fn stop(&mut self) {
            if self.on {
                self.on = false;
                self.stopped.lock().unwrap().push(self.number);
            }
        }
    }

    impl LineHost for FakeLines {
        fn free(&self, number: u16) -> bool {
            !self.busy.lock().unwrap().contains(&number)
        }
        fn start(&self, number: u16, dir: &Path, _: &Path) -> Result<Box<dyn RunningLine>> {
            self.started
                .lock()
                .unwrap()
                .push((number, dir.to_path_buf()));
            Ok(Box::new(FakeLine {
                number,
                stopped: self.stopped.clone(),
                on: true,
            }))
        }
        fn kill_stale(&self, pid: u32) {
            self.killed.lock().unwrap().push(pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本物の naisen で、起動して待ち受け、止められるか（BANTO_TEST_NAISEN=1 のときだけ）。
    #[test]
    fn real_naisen() {
        if std::env::var("BANTO_TEST_NAISEN").as_deref() != Ok("1") {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let n = 48;
        assert!(SystemLines.free(n));
        let mut line = SystemLines
            .start(n, d.path(), &d.path().join("log").join("naisen.log"))
            .unwrap();
        assert!(line.alive());
        assert!(!SystemLines.free(n));
        line.stop();
        assert!(!line.alive());
        std::thread::sleep(Duration::from_millis(500));
        assert!(SystemLines.free(n));
        assert!(
            SystemLines
                .start(n, &d.path().join("no"), &d.path().join("l"))
                .is_err()
        );
    }
}
