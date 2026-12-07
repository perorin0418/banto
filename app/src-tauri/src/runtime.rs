//! koya とコンテナのランタイム（docker / podman）を呼ぶ部分（設計書 4.6）。
//! 配達係のテストで差し替えられるように、trait にしておく。

use std::path::{Path, PathBuf};
use std::process::Command;

use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::prep::{Prep, PtyPrep};

/// コンテナを作るときの指定。
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerSpec {
    pub profile: String,
    /// 作業ディレクトリ（koya のカレントディレクトリになる）
    pub workdir: String,
    /// コンテナの /banto に渡す、ホスト側の受け取り箱のディレクトリ
    pub mailbox_dir: PathBuf,
    /// コンテナの /banto-bin に読み取りだけで渡す、banto-agent の置き場所
    pub bin_dir: PathBuf,
    /// 作業ディレクトリを読み取りだけで渡すか
    pub read_only: bool,
    /// 追加でマウントするフォルダー（追加のフォルダーを見せるワーカー用）
    pub mounts: Vec<Mount>,
}

/// 追加のマウント（ホストのフォルダー → コンテナの中のパス）。
#[derive(Debug, Clone, PartialEq)]
pub struct Mount {
    pub src: String,
    pub dst: String,
    pub read_only: bool,
}

/// コンテナを作る koya run の引数（-- true で、作って・動かして、すぐ終わる）。
fn koya_run_args(spec: &ContainerSpec) -> Vec<String> {
    let mut args = vec![
        "run".to_string(),
        spec.profile.clone(),
        "--no-session".into(),
        "-v".into(),
        format!("{}:/banto", spec.mailbox_dir.display()),
        "-v".into(),
        format!("{}:/banto-bin:ro", spec.bin_dir.display()),
    ];
    if spec.read_only {
        args.push("--ro".into());
    }
    for m in &spec.mounts {
        args.push("-v".into());
        args.push(format!(
            "{}:{}{}",
            m.src,
            m.dst,
            if m.read_only { ":ro" } else { "" }
        ));
    }
    args.extend(["--".into(), "true".into()]);
    args
}

/// ホストのパスを、koya がコンテナの中で使うパスにする。
/// Windows のパス（D:\a\b）は /d/a/b、ほかはそのまま（koya の決まり。2026-12-05 に Windows のコンテナで確認）。
/// ネットワーク上のパス（\\server\share\a）は /unc/server/share/a（koya v0.17.0 の UNC.ContainerPath と同じ）。
pub fn container_path(host: &str) -> String {
    if let Some(rest) = host.strip_prefix("\\\\") {
        let parts: Vec<&str> = rest.split('\\').filter(|x| !x.is_empty()).collect();
        // WSL のパス（\\wsl$\...）は koya が CIFS にしないので、そのまま
        let wsl = parts
            .first()
            .is_some_and(|s| s.eq_ignore_ascii_case("wsl$") || s.eq_ignore_ascii_case("wsl.localhost"));
        if parts.len() >= 2 && !wsl {
            return format!("/unc/{}", parts.join("/"));
        }
    }
    let b = host.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let rest = host[2..].replace('\\', "/");
        let rest = rest.trim_end_matches('/');
        format!("/{}{}", (b[0] as char).to_ascii_lowercase(), rest)
    } else {
        host.trim_end_matches('/').to_string()
    }
}

pub trait Runtime: Send + Sync {
    /// コンテナを用意し（無ければ作り、止まっていれば動かす）、名前を返す。
    /// 動いていて、そのまま使えるコンテナ（受け取り箱が付いたもの）。無いか止まっていれば None（準備が要る）。
    fn running_container(&self, spec: &ContainerSpec) -> Result<Option<String>>;
    /// コンテナの準備（koya run。作る・動かす・イメージのビルド）を、人がつなげる端末の中で始める。
    fn spawn_prepare(&self, spec: &ContainerSpec) -> Result<Arc<dyn Prep>>;
    /// 準備が終わったあとのコンテナを探す（受け取り箱が付いているかも確かめる）。
    fn prepared_container(&self, spec: &ContainerSpec) -> Result<String>;
    /// コンテナの中で、作業ディレクトリをカレントにしてコマンドを実行する。
    /// コンテナの中でコマンドを動かし、標準出力を返す。終了コードが 0 でなければ Err。
    fn exec(&self, container: &str, command: &[String]) -> Result<String>;
    /// コンテナの中に、切り離した tmux のセッションを作る。`start_dir` があれば、そこで動かす。
    /// 秘密の値（トークン）はコマンドに入れないこと。tmux のサーバーは、最初に起動したときの引数をコマンドラインに持ち続ける。
    fn start_session(
        &self,
        container: &str,
        name: &str,
        command: &[String],
        start_dir: Option<&str>,
    ) -> Result<()>;
    fn has_session(&self, container: &str, name: &str) -> Result<bool>;
    fn kill_session(&self, container: &str, name: &str) -> Result<()>;
    /// セッションに文字を打ち込み、Enter を押す。
    fn send_line(&self, container: &str, name: &str, text: &str) -> Result<()>;
    /// コンテナを消す（koya rm -f）。
    fn remove_container(&self, profile: &str, workdir: &str) -> Result<()>;
    /// 画面を開くコマンド（プログラム・引数・カレントディレクトリ）。
    fn attach_command(
        &self,
        profile: &str,
        workdir: &str,
        name: &str,
    ) -> (String, Vec<String>, String);
}

const TMUX_CONF: &str = "/etc/koya/tmux.conf";

/// `tmux has-session` の失敗が、セッション（かコンテナ）が無いことによるものか。
fn session_gone(stderr: &str) -> bool {
    let e = stderr.to_ascii_lowercase();
    [
        "can't find session",
        "no server running",
        "no such container",
        "is not running",
    ]
    .iter()
    .any(|k| e.contains(k))
}

pub struct Koya {
    pub koya: String,
    pub docker: String,
}

impl Koya {
    pub fn from_env() -> Koya {
        Koya {
            koya: std::env::var("BANTO_KOYA").unwrap_or_else(|_| "koya".into()),
            docker: std::env::var("BANTO_DOCKER").unwrap_or_else(|_| "docker".into()),
        }
    }

    fn docker(&self, args: &[&str]) -> Result<String> {
        run(new_command(&self.docker).args(args))
    }

    fn tmux(&self, container: &str, args: &[&str]) -> Result<String> {
        let mut all = vec!["exec", container, "tmux", "-f", TMUX_CONF];
        all.extend_from_slice(args);
        self.docker(&all)
    }

    /// koya のラベルからコンテナを探す。
    fn find_container(&self, profile: &str, workdir: &str) -> Result<Option<String>> {
        let out = self.docker(&[
            "ps",
            "-a",
            "--filter",
            "label=koya.managed=true",
            "--filter",
            &format!("label=koya.profile={profile}"),
            "--format",
            "{{.Names}}\t{{.Label \"koya.workdir\"}}",
        ])?;
        Ok(out.lines().find_map(|l| {
            let (name, wd) = l.split_once('\t')?;
            same_path(wd, workdir).then(|| name.to_string())
        }))
    }

    /// banto の外で作られたコンテナ（受け取り箱が無い）なら、使わない。
    fn check_mailbox(&self, name: &str, profile: &str) -> Result<()> {
        if !self.mount_dest_exists(name, "/banto")? {
            bail!(
                "コンテナ {name} は受け取り箱を渡さずに作られている。koya rm -f {profile} で消してから、もう一度起動する"
            );
        }
        Ok(())
    }

    fn mount_dest_exists(&self, container: &str, dest: &str) -> Result<bool> {
        let out = self.docker(&[
            "inspect",
            container,
            "--format",
            "{{range .Mounts}}{{.Destination}}\n{{end}}",
        ])?;
        Ok(out.lines().any(|l| l.trim() == dest))
    }
}

impl Runtime for Koya {
    fn running_container(&self, spec: &ContainerSpec) -> Result<Option<String>> {
        let Some(name) = self.find_container(&spec.profile, &spec.workdir)? else {
            return Ok(None);
        };
        let running = self
            .docker(&["inspect", &name, "--format", "{{.State.Running}}"])?
            .trim()
            == "true";
        if !running {
            return Ok(None);
        }
        self.check_mailbox(&name, &spec.profile)?;
        Ok(Some(name))
    }

    fn spawn_prepare(&self, spec: &ContainerSpec) -> Result<Arc<dyn Prep>> {
        if !Path::new(&spec.workdir).is_dir() {
            bail!("作業ディレクトリ {} がない", spec.workdir);
        }
        let args = koya_run_args(spec);
        let prep = PtyPrep::spawn(
            &self.koya,
            &args,
            &spec.workdir,
            &[
                // koya は PWD が無いと、リンクを解決したパスを作業ディレクトリにする
                ("PWD", spec.workdir.as_str()),
                ("KOYA_NO_UPDATE_CHECK", "1"),
            ],
        )
        .with_context(|| format!("koya run {} を始められない", spec.profile))?;
        Ok(prep)
    }

    fn prepared_container(&self, spec: &ContainerSpec) -> Result<String> {
        let name = self
            .find_container(&spec.profile, &spec.workdir)?
            .with_context(|| {
                format!(
                    "koya のコンテナが見つからない（{}・{}）",
                    spec.profile, spec.workdir
                )
            })?;
        self.check_mailbox(&name, &spec.profile)?;
        Ok(name)
    }

    fn exec(&self, container: &str, command: &[String]) -> Result<String> {
        let mut all: Vec<&str> = vec!["exec", container];
        all.extend(command.iter().map(String::as_str));
        self.docker(&all)
    }

    fn start_session(
        &self,
        container: &str,
        name: &str,
        command: &[String],
        start_dir: Option<&str>,
    ) -> Result<()> {
        let mut args: Vec<&str> = vec!["new-session", "-d", "-s", name, "-x", "200", "-y", "50"];
        if let Some(d) = start_dir {
            args.extend(["-c", d]);
        }
        args.push("--");
        args.extend(command.iter().map(String::as_str));
        self.tmux(container, &args)?;
        Ok(())
    }

    fn has_session(&self, container: &str, name: &str) -> Result<bool> {
        let out = new_command(&self.docker)
            .args([
                "exec",
                container,
                "tmux",
                "-f",
                TMUX_CONF,
                "has-session",
                "-t",
                &format!("={name}"),
            ])
            .output()
            .context("docker を実行できない")?;
        if out.status.success() {
            return Ok(true);
        }
        // 「無い」と言い切れるときだけ false。docker が一時的に答えないなどの失敗は、終わったとみなさない（エラーにする）
        let err = String::from_utf8_lossy(&out.stderr);
        if session_gone(&err) {
            Ok(false)
        } else {
            bail!("tmux のセッションを確かめられない: {}", err.trim())
        }
    }

    fn kill_session(&self, container: &str, name: &str) -> Result<()> {
        if self.has_session(container, name)? {
            self.tmux(container, &["kill-session", "-t", &format!("={name}")])?;
        }
        Ok(())
    }

    fn send_line(&self, container: &str, name: &str, text: &str) -> Result<()> {
        self.tmux(container, &["send-keys", "-t", name, "-l", text])?;
        // Claude Code が貼り付けとまとめて受け取らないよう、少し待ってから Enter を押す
        std::thread::sleep(std::time::Duration::from_millis(300));
        self.tmux(container, &["send-keys", "-t", name, "Enter"])?;
        Ok(())
    }

    fn remove_container(&self, profile: &str, workdir: &str) -> Result<()> {
        run(new_command(&self.koya)
            .args(["rm", "-f", profile])
            .current_dir(workdir)
            .env("PWD", workdir)
            .env("KOYA_NO_UPDATE_CHECK", "1"))?;
        Ok(())
    }

    fn attach_command(
        &self,
        profile: &str,
        workdir: &str,
        name: &str,
    ) -> (String, Vec<String>, String) {
        (
            self.koya.clone(),
            vec!["attach".into(), profile.into(), name.into()],
            workdir.into(),
        )
    }
}

/// 外のコマンドを作る。Windows では、呼ぶたびにコンソールの窓が出ないようにする
/// （配達係は1秒ごとに docker を呼ぶので、出ると画面がちらつく）。
fn new_command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn run(cmd: &mut Command) -> Result<String> {
    let desc = format!("{cmd:?}");
    run_described(cmd, desc)
}

/// `run` と同じ。失敗したときの説明に `desc` を使う。
fn run_described(cmd: &mut Command, desc: String) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("実行できない: {desc}"))?;
    if !out.status.success() {
        bail!(
            "失敗した（{}）: {desc}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// パスの比較。末尾の区切り文字と、Windows の区切り文字・ドライブ名の大文字小文字の違いを無視する。
pub fn same_path(a: &str, b: &str) -> bool {
    fn norm(p: &str) -> String {
        let p = p.replace('\\', "/");
        let p = p.trim_end_matches('/');
        if p.len() >= 2 && p.as_bytes()[1] == b':' {
            p.to_lowercase()
        } else {
            p.to_string()
        }
    }
    norm(a) == norm(b)
}

#[cfg(test)]
mod tests {
    #[test]
    fn session_gone() {
        assert!(super::session_gone("can't find session: manager\n"));
        assert!(super::session_gone(
            "no server running on /tmp/tmux-1000/default"
        ));
        assert!(super::session_gone(
            "Error response from daemon: No such container: x"
        ));
        assert!(super::session_gone(
            "Error response from daemon: container abc is not running"
        ));
        assert!(!super::session_gone(
            "error during connect: Get \"http://...\": EOF"
        ));
        assert!(!super::session_gone(""));
    }

    #[test]
    fn network_folder_is_mounted_by_koya() {
        // 共有フォルダーは -v にそのまま書き、koya（v0.17.0〜）が CIFS でつなぐ
        let spec = super::ContainerSpec {
            profile: "banto-worker".into(),
            workdir: "/x/space".into(),
            mailbox_dir: "/x/mb".into(),
            bin_dir: "/x/bin".into(),
            read_only: false,
            mounts: vec![
                super::Mount {
                    src: r"\\srv01\share\依頼書".into(),
                    dst: super::container_path(r"\\srv01\share\依頼書"),
                    read_only: false,
                },
                super::Mount {
                    src: r"D:\repo\helm".into(),
                    dst: super::container_path(r"D:\repo\helm"),
                    read_only: true,
                },
            ],
        };
        let args = super::koya_run_args(&spec);
        assert!(args.contains(&r"\\srv01\share\依頼書:/unc/srv01/share/依頼書".to_string()));
        assert!(args.contains(&r"D:\repo\helm:/d/repo/helm:ro".to_string()));
    }

    #[test]
    fn container_paths() {
        assert_eq!(super::container_path(r"D:\work\a b\"), "/d/work/a b");
        assert_eq!(super::container_path(r"c:\x"), "/c/x");
        assert_eq!(super::container_path("/mnt/d/x/"), "/mnt/d/x");
        assert_eq!(
            super::container_path(r"\\srv01\share\会議\2026\"),
            "/unc/srv01/share/会議/2026"
        );
        assert_eq!(super::container_path(r"\\srv01\share"), "/unc/srv01/share");
        assert_eq!(super::container_path(r"\\wsl$\Ubuntu\x"), r"\\wsl$\Ubuntu\x");
    }

    #[test]
    fn same_path() {
        assert!(super::same_path("D:\\a\\b\\", "d:/a/b"));
        assert!(super::same_path("/mnt/d/a/", "/mnt/d/a"));
        assert!(!super::same_path("/mnt/d/a", "/mnt/d/A"));
    }
}
