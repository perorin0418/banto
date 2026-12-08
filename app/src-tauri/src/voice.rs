//! 番頭の返事の読み上げ（VOICEVOX。設計書 4.16）。
//!
//! 管理アプリが VOICEVOX のエンジンをコンテナで起動し（`banto-voicevox`）、冥鳴ひまりの声で合成する。
//! 再生は画面（WebView）でする。読み上げを切ったときと、管理アプリを終えるときに止める。
//!
//! エンジンとは、ポートを公開せず、`docker exec` でコンテナの中の小さな HTTP の中継（perl。エンジンのイメージに
//! 入っている）を通して話す。Windows の Rancher Desktop では、コンテナのポートの公開が Windows に転送されない
//! ことがあったため（2026-12-06 に確認）。外にポートを開けない分、ほかの人やアプリからも使われない。
//! `BANTO_VOICEVOX_URL` があれば、コンテナを起動せず、そのエンジン（VOICEVOX のアプリなど）に HTTP でつなぐ。

use std::io::Write;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

/// エンジンのイメージ（版を固定する）。
const IMAGE: &str = "voicevox/voicevox_engine:cpu-0.26.1";
/// コンテナの名前。
const CONTAINER: &str = "banto-voicevox";
/// コンテナの中に置く、HTTP の中継のスクリプト。
const RELAY_PATH: &str = "/tmp/banto-http.pl";
/// HTTP の中継（引数: メソッド・パス。標準入力が本文、標準出力が応答の本文。200 でなければ終了コード 4）。
/// エンジンのイメージの perl は最小構成（HTTP::Tiny が無い）なので、IO::Socket::INET で HTTP/1.0 を話す。
const RELAY: &str = r#"use strict; use IO::Socket::INET;
my ($method, $path) = @ARGV;
binmode STDIN; binmode STDOUT;
my $body = do { local $/; <STDIN> }; $body = '' unless defined $body;
my $s = IO::Socket::INET->new(PeerAddr => '127.0.0.1', PeerPort => 50021, Proto => 'tcp', Timeout => 10) or do { print STDERR "connect: $!\n"; exit 3 };
binmode $s;
print $s "$method $path HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: " . length($body) . "\r\nConnection: close\r\n\r\n$body";
my $res = do { local $/; <$s> };
my ($head, $data) = split /\r\n\r\n/, $res, 2;
my ($code) = $head =~ m{^HTTP/\S+\s+(\d+)};
if (!defined $code || $code != 200) { print STDERR "status " . ($code // '?') . "\n" . ($data // '') . "\n"; exit 4 }
print $data;
"#;
/// 話す人と、そのスタイル。
const SPEAKER: &str = "冥鳴ひまり";
const STYLE: &str = "ノーマル";
/// 起動を待つ長さ（初回はイメージの取得があるので長め）。
const START_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// 読む単位（1回に合成する長さ）の目安。合成には、およそ1字 0.04 秒かかり、合成し終えるまで鳴らせない
/// （2026-12-07、cpu-0.26.1・冥鳴ひまり・×1.15 で、17字 0.7 秒・33字 1.2 秒・90字 4.5 秒）。
/// そこで、最初の単位は短くして早く読み始め、あとは読んでいるあいだに先を合成しておく。
/// 読点（、）で分ける長さ。最初の単位は、これより短くても分ける。
const SOFT_FIRST: usize = 6;
const SOFT: usize = 20;
/// 読点が無いまま、この長さを超えたら、助詞の後で分ける。
const HARD_FIRST: usize = 24;
const HARD: usize = 45;
/// それでも分けられないときは、ここで切る。
const CUT: usize = 80;
/// 1つの返事で読む長さの上限（長い報告を全部は読まない）。
const MAX_TOTAL: usize = 600;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum VoiceState {
    /// 使っていない
    Off,
    /// 起動中（初回はイメージを取得している）
    Starting,
    /// 読み上げられる
    Ready,
    /// 起動できなかった（理由）
    Failed(String),
}

/// エンジンへの道。
enum Link {
    /// banto が起動したコンテナに、docker exec で中継させる
    Container { docker: String },
    /// 外のエンジンに HTTP でつなぐ（BANTO_VOICEVOX_URL）
    Url(String),
}

pub struct Voice {
    link: Link,
    state: Mutex<VoiceState>,
    speaker: Mutex<Option<u32>>,
}

impl Voice {
    pub fn from_env() -> Voice {
        match std::env::var("BANTO_VOICEVOX_URL") {
            Ok(u) if !u.trim().is_empty() => {
                Voice::new(Link::Url(u.trim().trim_end_matches('/').into()))
            }
            _ => Voice::new(Link::Container {
                docker: std::env::var("BANTO_DOCKER").unwrap_or_else(|_| "docker".into()),
            }),
        }
    }

    fn new(link: Link) -> Voice {
        Voice {
            link,
            state: Mutex::new(VoiceState::Off),
            speaker: Mutex::new(None),
        }
    }

    pub fn state(&self) -> VoiceState {
        self.state.lock().unwrap().clone()
    }

    fn set(&self, s: VoiceState) {
        *self.state.lock().unwrap() = s;
    }

    /// エンジンに頼む（`path` はクエリ付きのパス）。200 の応答の本文を返す。
    fn call(&self, method: &str, path: &str, body: &[u8], timeout: Duration) -> Result<Vec<u8>> {
        match &self.link {
            Link::Url(url) => {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(timeout))
                    .http_status_as_error(false)
                    .build()
                    .into();
                let uri = format!("{url}{path}");
                let mut res = if method == "GET" {
                    agent.get(&uri).call()?
                } else {
                    agent
                        .post(&uri)
                        .header("Content-Type", "application/json")
                        .send(body)?
                };
                if !res.status().is_success() {
                    bail!("VOICEVOX が {} を返しました（{path}）", res.status());
                }
                Ok(res
                    .body_mut()
                    .with_config()
                    .limit(50 * 1024 * 1024)
                    .read_to_vec()?)
            }
            Link::Container { docker } => {
                let mut child = docker_cmd(docker)
                    .args(["exec", "-i", CONTAINER, "perl", RELAY_PATH, method, path])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .with_context(|| format!("{docker} を実行できません"))?;
                let mut stdin = child.stdin.take().context("標準入力を開けません")?;
                let body = body.to_vec();
                let writer = std::thread::spawn(move || {
                    let _ = stdin.write_all(&body);
                });
                let out = child.wait_with_output()?;
                let _ = writer.join();
                if !out.status.success() {
                    bail!(
                        "VOICEVOX に頼めません（{path}）: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    );
                }
                Ok(out.stdout)
            }
        }
    }

    /// エンジンが答えるか。
    fn alive(&self) -> bool {
        self.call("GET", "/version", b"", Duration::from_secs(5))
            .is_ok()
    }

    /// 読み上げを使えるようにする（すぐ戻る。起動は別のスレッドでする）。
    pub fn start(self: &std::sync::Arc<Self>) {
        {
            let mut s = self.state.lock().unwrap();
            if matches!(*s, VoiceState::Starting | VoiceState::Ready) {
                return;
            }
            *s = VoiceState::Starting;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let r = me.start_inner();
            me.set(match r {
                Ok(()) => VoiceState::Ready,
                Err(e) => VoiceState::Failed(format!("{e:#}")),
            });
        });
    }

    fn start_inner(&self) -> Result<()> {
        match &self.link {
            Link::Url(url) => {
                if !self.alive() {
                    bail!("VOICEVOX（{url}）に届きません");
                }
            }
            Link::Container { docker } => {
                run_container(docker)?;
                let t0 = Instant::now();
                while !self.alive() {
                    if t0.elapsed() > START_TIMEOUT {
                        bail!(
                            "VOICEVOX のエンジンが {} 分たっても起動しません",
                            START_TIMEOUT.as_secs() / 60
                        );
                    }
                    if !container_running(docker) {
                        bail!(
                            "VOICEVOX のコンテナが止まりました（docker logs {CONTAINER} で理由が分かります）"
                        );
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
        self.speaker_id()?;
        Ok(())
    }

    /// 読み上げをやめる（コンテナを止める。外のエンジンは止めない）。
    pub fn stop(&self) {
        self.set(VoiceState::Off);
        if let Link::Container { docker } = &self.link {
            let _ = docker_cmd(docker).args(["stop", CONTAINER]).output();
        }
    }

    /// 冥鳴ひまり（ノーマル）のスタイルの番号。エンジンの話者の一覧から名前で探す。
    fn speaker_id(&self) -> Result<u32> {
        if let Some(id) = *self.speaker.lock().unwrap() {
            return Ok(id);
        }
        let body = self
            .call("GET", "/speakers", b"", Duration::from_secs(30))
            .context("VOICEVOX の話者の一覧を取れません")?;
        let list: serde_json::Value = serde_json::from_slice(&body)?;
        let id = find_style(&list, SPEAKER, STYLE)
            .with_context(|| format!("VOICEVOX に {SPEAKER}（{STYLE}）がいません"))?;
        *self.speaker.lock().unwrap() = Some(id);
        Ok(id)
    }

    /// 1文を合成して WAV を返す。
    pub fn synth(&self, text: &str) -> Result<Vec<u8>> {
        if self.state() != VoiceState::Ready {
            bail!("読み上げの準備ができていません");
        }
        let id = self.speaker_id()?;
        let q = self.call(
            "POST",
            &format!("/audio_query?speaker={id}&text={}", url_encode(text)),
            b"",
            Duration::from_secs(60),
        )?;
        let mut query: serde_json::Value = serde_json::from_slice(&q)?;
        // 少し早めに読む（報告を聞くのに、標準の速さは遅い）
        query["speedScale"] = serde_json::json!(1.15);
        // 前後の無音を短くする（短く分けて続けて鳴らすので、標準の 0.1 秒ずつだと、つなぎ目の間が長く聞こえる）
        query["prePhonemeLength"] = serde_json::json!(0.05);
        query["postPhonemeLength"] = serde_json::json!(0.05);
        let wav = self.call(
            "POST",
            &format!("/synthesis?speaker={id}"),
            &serde_json::to_vec(&query)?,
            Duration::from_secs(120),
        )?;
        if !wav.starts_with(b"RIFF") {
            bail!("VOICEVOX から音声が返りませんでした");
        }
        Ok(wav)
    }
}

fn docker_cmd(docker: &str) -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new(docker);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn container_running(docker: &str) -> bool {
    docker_cmd(docker)
        .args(["inspect", CONTAINER, "--format", "{{.State.Running}}"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "true")
}

/// コンテナを起動し（無ければイメージを取得するので、初回は時間がかかる）、HTTP の中継を置く。
/// ポートは公開しない。
fn run_container(docker: &str) -> Result<()> {
    if !container_running(docker) {
        // 止まったまま残っているもの（--rm が効かなかったもの）は消す
        let _ = docker_cmd(docker).args(["rm", "-f", CONTAINER]).output();
        let out = docker_cmd(docker)
            .args(["run", "-d", "--rm", "--name", CONTAINER, IMAGE])
            .output()
            .with_context(|| format!("{docker} を実行できません"))?;
        if !out.status.success() {
            bail!(
                "VOICEVOX のコンテナを起動できません: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    let mut child = docker_cmd(docker)
        .args([
            "exec",
            "-i",
            CONTAINER,
            "sh",
            "-c",
            &format!("cat > {RELAY_PATH}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("標準入力を開けません")?
        .write_all(RELAY.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "VOICEVOX のコンテナに中継を置けません: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// URL のクエリの値にする（英数字と -_.~ 以外は %XX）。
fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 話者の一覧（GET /speakers）から、名前とスタイルの名前でスタイルの番号を探す。
/// スタイルが見つからなければ、その話者の最初のスタイル。
fn find_style(list: &serde_json::Value, speaker: &str, style: &str) -> Option<u32> {
    let sp = list
        .as_array()?
        .iter()
        .find(|s| s["name"].as_str() == Some(speaker))?;
    let styles = sp["styles"].as_array()?;
    styles
        .iter()
        .find(|s| s["name"].as_str() == Some(style))
        .or_else(|| styles.first())
        .and_then(|s| s["id"].as_u64())
        .map(|n| n as u32)
}

/// チャットの文を、読み上げる文の並びにする。
/// コード・URL・パスは読まずに省き、Markdown の記号を除き、「#12」はカードの番号として読む。長い文は分け、全体も切り詰める。
pub fn speech_sentences(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut in_code = false;
    for raw in text.lines() {
        let l = raw.trim();
        if l.starts_with("```") {
            if !in_code {
                lines.push("（コードは省略します）".into());
            }
            in_code = !in_code;
            continue;
        }
        if in_code || l.is_empty() || l.chars().all(|c| matches!(c, '-' | '|' | ':' | ' ')) {
            continue;
        }
        // 見出し（# の後に空白）と引用の記号を除く（「#12」はカードの番号なので残す）
        let hashes = l.len() - l.trim_start_matches('#').len();
        let l = if hashes > 0 && l[hashes..].starts_with(' ') {
            &l[hashes..]
        } else {
            l
        };
        let l = l.trim_start_matches(['>', ' ']);
        let l = l
            .strip_prefix("- ")
            .or_else(|| l.strip_prefix("* "))
            .unwrap_or(l);
        lines.push(clean_inline(&strip_marks(l)));
    }
    let joined = lines.join("\n");
    let mut out: Vec<String> = Vec::new();
    let mut total = 0;
    for s in split_sentences(&joined) {
        if total + s.chars().count() > MAX_TOTAL {
            out.push("以下は省略します。".into());
            break;
        }
        total += s.chars().count();
        out.push(s);
    }
    out
}

/// チャットの飾りの記号を除く（[文字](URL) は文字だけ、{red:文字} は文字だけ、~~ == __ は消す）。
fn strip_marks(l: &str) -> String {
    const COLORS: [&str; 13] = [
        "red", "赤", "orange", "橙", "オレンジ", "green", "緑", "blue", "青", "gray", "grey", "灰", "グレー",
    ];
    let mut out = String::new();
    let mut rest = l;
    while let Some(c) = rest.chars().next() {
        // [文字](URL)
        if c == '['
            && let Some(close) = rest.find("](")
            && let Some(end) = rest[close..].find(')')
            && !rest[1..close].contains(['[', ']'])
        {
            out.push_str(&rest[1..close]);
            rest = &rest[close + end + 1..];
            continue;
        }
        // {red:文字}
        if c == '{'
            && let Some(colon) = rest.find(':')
            && COLORS.contains(&&rest[1..colon])
            && let Some(end) = rest.find('}')
            && end > colon
        {
            out.push_str(&rest[colon + 1..end]);
            rest = &rest[end + 1..];
            continue;
        }
        if rest.starts_with("~~") || rest.starts_with("==") || rest.starts_with("__") {
            rest = &rest[2..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// 1行の中の、読まないもの・読み替えるものを直す。
fn clean_inline(l: &str) -> String {
    let mut out = String::new();
    for word in split_keep_spaces(l) {
        let w = word.trim_matches(|c: char| c == '`' || c == '*' || c == '_');
        let lower = w.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            out.push_str("（リンク）");
        } else if is_path(w) {
            out.push_str("（パス）");
        } else {
            out.push_str(&card_numbers(&word.replace(['`', '*', '|'], " ")));
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 空白で区切った語（区切りの空白も残す）。
fn split_keep_spaces(s: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if c.is_whitespace() {
            if !cur.is_empty() {
                v.push(std::mem::take(&mut cur));
            }
            v.push(c.to_string());
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        v.push(cur);
    }
    v
}

fn is_path(w: &str) -> bool {
    let b = w.as_bytes();
    (b.len() > 3 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') && b[0].is_ascii_alphabetic())
        || w.starts_with("\\\\")
        || (w.starts_with('/') && w[1..].contains('/'))
        || w.starts_with("~/")
}

/// 「#12」を「カード12番」にする（英数字の後の # は、そのまま）。
fn card_numbers(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        let prev_word = i > 0 && cs[i - 1].is_ascii_alphanumeric();
        if cs[i] == '#' && !prev_word && i + 1 < cs.len() && cs[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < cs.len() && cs[j].is_ascii_digit() {
                j += 1;
            }
            out.push_str("カード");
            out.extend(&cs[i + 1..j]);
            out.push('番');
            i = j;
        } else {
            out.push(cs[i]);
            i += 1;
        }
    }
    out
}

/// 句点・改行で文に分け、さらに読点などで短く分ける（読み始めるまでを短くするため）。
/// 最初の単位はとくに短くする。読点が無いまま長いときは、助詞（は・が・を・に・で・も）の後で、
/// 次がひらがなでないところ（語の切れ目らしいところ）で分ける。
fn split_sentences(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let push = |cur: &mut String, out: &mut Vec<String>| {
        let t = cur.trim().to_string();
        if t.chars().any(|c| c.is_alphanumeric()) {
            out.push(t);
        }
        cur.clear();
    };
    let hira = |c: char| ('\u{3041}'..='\u{309F}').contains(&c);
    let cs: Vec<char> = s.chars().collect();
    for (i, &c) in cs.iter().enumerate() {
        if c == '\n' {
            push(&mut cur, &mut out);
            continue;
        }
        cur.push(c);
        let n = cur.chars().count();
        let first = out.is_empty();
        let (soft, hard) = if first { (SOFT_FIRST, HARD_FIRST) } else { (SOFT, HARD) };
        let next = cs.get(i + 1).copied();
        let end = matches!(c, '。' | '！' | '？' | '!' | '?');
        let comma = matches!(c, '、' | '，' | ',' | '：' | ':' | '；' | ';' | '　');
        let particle = matches!(c, 'は' | 'が' | 'を' | 'に' | 'で' | 'も') && next.is_some_and(|x| !hira(x) && !x.is_whitespace());
        if end || (comma && n >= soft) || (particle && n >= hard) || n >= CUT {
            push(&mut cur, &mut out);
        }
    }
    push(&mut cur, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_himari() {
        let list = serde_json::json!([
            { "name": "四国めたん", "styles": [{ "name": "ノーマル", "id": 2 }] },
            { "name": "冥鳴ひまり", "styles": [{ "name": "ノーマル", "id": 14 }] }
        ]);
        assert_eq!(find_style(&list, "冥鳴ひまり", "ノーマル"), Some(14));
        assert_eq!(find_style(&list, "冥鳴ひまり", "ささやき"), Some(14));
        assert_eq!(find_style(&list, "ずんだもん", "ノーマル"), None);
    }

    #[test]
    fn sentences_skip_code_urls_paths() {
        let s = speech_sentences(
            "#12 の作業が終わりました。結果は https://example.com/x を見てください。\n\n```\nlet x = 1;\n```\n- 置き場所は D:\\work\\out.xlsx です\n| a | b |\n|---|---|\n**大事**: issue#3 はそのまま",
        );
        assert_eq!(s[0], "カード12番 の作業が終わりました。");
        assert_eq!(s[1], "結果は （リンク） を見てください。");
        assert_eq!(s[2], "（コードは省略します）");
        assert_eq!(s[3], "置き場所は （パス） です");
        assert!(s.iter().any(|x| x.contains("大事")));
        assert!(s.iter().any(|x| x.contains("issue#3")));
        assert!(!s.iter().any(|x| x.contains("let x")));
    }

    /// 本物のエンジンで合成する（BANTO_TEST_VOICEVOX_URL にエンジンの URL を入れたときだけ）。
    /// BANTO_TEST_VOICEVOX_DOCKER=1 なら、docker でコンテナを起動し、docker exec の中継を通す。
    #[test]
    fn real_voicevox() {
        let link = if std::env::var("BANTO_TEST_VOICEVOX_DOCKER").is_ok() {
            Link::Container {
                docker: "docker".into(),
            }
        } else if let Ok(url) = std::env::var("BANTO_TEST_VOICEVOX_URL") {
            Link::Url(url)
        } else {
            return;
        };
        let docker = matches!(link, Link::Container { .. });
        let v = std::sync::Arc::new(Voice::new(link));
        v.start();
        let t0 = Instant::now();
        while v.state() == VoiceState::Starting && t0.elapsed() < Duration::from_secs(300) {
            std::thread::sleep(Duration::from_millis(200));
        }
        assert_eq!(v.state(), VoiceState::Ready);
        assert_eq!(*v.speaker.lock().unwrap(), Some(14));
        let wav = v.synth("カード12番の作業が終わりました。").unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert!(wav.len() > 10_000);
        if docker {
            v.stop();
            assert!(!container_running("docker"));
        }
    }

    #[test]
    fn sentences_are_short_and_first_is_shortest() {
        let s = speech_sentences(
            "カード12番の作業が終わりました、結果は確認の列に置いてあります。表は横向きにして、列の幅をそろえ、見出しに色を付けました。直してほしいところがあれば、チャットで知らせてください。",
        );
        assert_eq!(s[0], "カード12番の作業が終わりました、");
        assert!(s.iter().all(|x| x.chars().count() <= CUT), "{s:?}");
        // 2つ目からは、ある程度の長さまでまとめる（読んでいるあいだに合成が間に合う）
        assert!(s.contains(&"表は横向きにして、列の幅をそろえ、見出しに色を付けました。".to_string()), "{s:?}");
        let long = speech_sentences(&format!("はい。{}", "長い説明の一部です、".repeat(10)));
        assert!(long[1..].iter().all(|x| x.chars().count() <= SOFT + 10), "{long:?}");
        // 読点の無い長い文は、助詞の後で分ける（語の途中では切らない）
        let s = speech_sentences("今回の作業では管理画面の一覧表示と検索条件の入力欄と並べ替えの順序を利用者の要望に合わせて見直しました。");
        assert!(s.len() >= 2, "{s:?}");
        assert!(s[0].chars().count() <= HARD_FIRST + 10, "{s:?}");
        assert_eq!(s.concat(), "今回の作業では管理画面の一覧表示と検索条件の入力欄と並べ替えの順序を利用者の要望に合わせて見直しました。");
        // 短い文はそのまま
        assert_eq!(speech_sentences("了解しました。"), vec!["了解しました。"]);
    }

    #[test]
    fn decorations_are_not_read() {
        let s = speech_sentences("{red:**大事**}: [手順書](https://example.com/a) を ==必ず== 読み、~~古い版~~ __新しい版__ を使う。");
        assert_eq!(s.concat(), "大事 : 手順書 を 必ず 読み、古い版 新しい版 を使う。");
    }

    #[test]
    fn encodes_query() {
        assert_eq!(url_encode("あ a&b"), "%E3%81%82%20a%26b");
    }

    #[test]
    fn long_text_is_cut() {
        let long = "長い報告の文です。".repeat(200);
        let s = speech_sentences(&long);
        assert_eq!(s.last().unwrap(), "以下は省略します。");
        assert!(s.iter().map(|x| x.chars().count()).sum::<usize>() <= MAX_TOTAL + 20);
    }
}
