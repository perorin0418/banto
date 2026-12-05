//! koya とコンテナのランタイム（docker / podman）を呼ぶ部分（設計書 4.6）。
//! 配達係のテストで差し替えられるように、trait にしておく。

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// コンテナを作るときの指定。
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerSpec {
    pub profile: String,
    /// 作業ディレクトリ（koya のカレントディレクトリになる）
    pub workdir: String,
    /// コンテナの /banto に渡す、ホスト側の受け取り箱のディレクトリ
    pub mailbox_dir: PathBuf,
    /// コンテナの /banto-bin に読み取りだけで渡す、banto-mailbox の置き場所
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

/// ホストのパスを、koya がコンテナの中で使うパスにする。
/// Windows のパス（D:\a\b）は /d/a/b、ほかはそのまま（koya の決まり。2026-12-05 に Windows のコンテナで確認）。
pub fn container_path(host: &str) -> String {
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
    fn ensure_container(&self, spec: &ContainerSpec) -> Result<String>;
    /// コンテナの中で、作業ディレクトリをカレントにしてコマンドを実行する。
    fn exec(&self, container: &str, command: &[String]) -> Result<()>;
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
    fn ensure_container(&self, spec: &ContainerSpec) -> Result<String> {
        if !Path::new(&spec.workdir).is_dir() {
            bail!("作業ディレクトリ {} がない", spec.workdir);
        }
        let mbox = format!("{}:/banto", spec.mailbox_dir.display());
        let bin = format!("{}:/banto-bin:ro", spec.bin_dir.display());
        let mut args = vec![
            "run".to_string(),
            spec.profile.clone(),
            "--no-session".into(),
            "-v".into(),
            mbox,
            "-v".into(),
            bin,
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
        run(new_command(&self.koya)
            .args(&args)
            .current_dir(&spec.workdir)
            // koya は PWD が無いと、リンクを解決したパスを作業ディレクトリにする
            .env("PWD", &spec.workdir)
            .env("KOYA_NO_UPDATE_CHECK", "1"))
        .with_context(|| format!("koya run {} に失敗した", spec.profile))?;
        let name = self
            .find_container(&spec.profile, &spec.workdir)?
            .with_context(|| {
                format!(
                    "koya のコンテナが見つからない（{}・{}）",
                    spec.profile, spec.workdir
                )
            })?;
        if !self.mount_dest_exists(&name, "/banto")? {
            bail!(
                "コンテナ {name} は受け取り箱を渡さずに作られている。koya rm -f {} で消してから、もう一度起動する",
                spec.profile
            );
        }
        Ok(name)
    }

    fn exec(&self, container: &str, command: &[String]) -> Result<()> {
        let mut all: Vec<&str> = vec!["exec", container];
        all.extend(command.iter().map(String::as_str));
        self.docker(&all)?;
        Ok(())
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
        Ok(out.status.success())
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
    fn container_paths() {
        assert_eq!(super::container_path(r"D:\work\a b\"), "/d/work/a b");
        assert_eq!(super::container_path(r"c:\x"), "/c/x");
        assert_eq!(super::container_path("/mnt/d/x/"), "/mnt/d/x");
    }

    #[test]
    fn same_path() {
        assert!(super::same_path("D:\\a\\b\\", "d:/a/b"));
        assert!(super::same_path("/mnt/d/a/", "/mnt/d/a"));
        assert!(!super::same_path("/mnt/d/a", "/mnt/d/A"));
    }
}
