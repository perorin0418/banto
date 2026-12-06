//! banto の管理アプリ（Tauri の裏側）。

mod browser;
mod core;
mod db;
mod naisen;
mod prep;
mod pty;
mod runtime;
mod updater;
mod voice;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use banto_core::Column;
use base64::Engine;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;

use crate::core::{ArchivedCard, Core, Overview, Paths, SetupInput, SetupView};
use crate::pty::Terminals;
use crate::runtime::Koya;

struct App {
    core: Arc<Core>,
    terms: Arc<Terminals>,
    updater: Arc<updater::Updater>,
    voice: Arc<voice::Voice>,
}

type CmdResult<T> = Result<T, String>;

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

/// 時間のかかる処理（docker・koya を呼ぶもの）を、画面を止めないよう別のスレッドで動かす。
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
        .map_err(err)
}

#[tauri::command]
async fn overview(app: State<'_, App>) -> CmdResult<Overview> {
    let core = app.core.clone();
    blocking(move || core.overview()).await
}

#[tauri::command]
async fn setup(app: State<'_, App>) -> CmdResult<SetupView> {
    let core = app.core.clone();
    blocking(move || core.setup()).await
}

#[tauri::command]
async fn save_setup(app: State<'_, App>, handle: AppHandle, input: SetupInput) -> CmdResult<()> {
    let core = app.core.clone();
    blocking(move || core.save_setup(input)).await?;
    let _ = handle.emit("overview-changed", ());
    Ok(())
}

#[tauri::command]
async fn chat_send(
    app: State<'_, App>,
    handle: AppHandle,
    text: String,
    dirs: Option<Vec<String>>,
    card: Option<i64>,
) -> CmdResult<()> {
    let core = app.core.clone();
    let dirs = dirs.unwrap_or_default();
    let r = blocking(move || core.chat_send(&text, &dirs, card)).await;
    let _ = handle.emit("overview-changed", ());
    r
}

/// 読み上げを使えるようにする（VOICEVOX のコンテナを起動する。すぐ戻る）。
#[tauri::command]
fn voice_start(app: State<'_, App>) -> voice::VoiceState {
    app.voice.start();
    app.voice.state()
}

/// 読み上げをやめる（コンテナを止める）。
#[tauri::command]
async fn voice_stop(app: State<'_, App>) -> CmdResult<()> {
    let v = app.voice.clone();
    blocking(move || {
        v.stop();
        Ok(())
    })
    .await
}

#[tauri::command]
fn voice_state(app: State<'_, App>) -> voice::VoiceState {
    app.voice.state()
}

/// チャットの文を、読み上げる文の並びにする。
#[tauri::command]
fn voice_sentences(text: String) -> Vec<String> {
    voice::speech_sentences(&text)
}

/// 1文を合成し、WAV を base64 で返す。
#[tauri::command]
async fn voice_synth(app: State<'_, App>, text: String) -> CmdResult<String> {
    let v = app.voice.clone();
    blocking(move || {
        let wav = v.synth(&text)?;
        Ok(base64::engine::general_purpose::STANDARD.encode(wav))
    })
    .await
}

#[tauri::command]
async fn archive_cards(
    app: State<'_, App>,
    handle: AppHandle,
    cards: Vec<i64>,
) -> CmdResult<usize> {
    let core = app.core.clone();
    let r = blocking(move || core.archive_cards(&cards)).await;
    let _ = handle.emit("overview-changed", ());
    r
}

#[tauri::command]
async fn delete_card(app: State<'_, App>, handle: AppHandle, card: i64) -> CmdResult<()> {
    let core = app.core.clone();
    let r = blocking(move || core.delete_card(card)).await;
    let _ = handle.emit("overview-changed", ());
    r
}

#[tauri::command]
async fn browser_done(app: State<'_, App>, handle: AppHandle, worker: String) -> CmdResult<()> {
    let core = app.core.clone();
    let r = blocking(move || core.browser_done(&worker)).await;
    let _ = handle.emit("overview-changed", ());
    r
}

#[tauri::command]
async fn browser_front(app: State<'_, App>, worker: String) -> CmdResult<()> {
    let core = app.core.clone();
    blocking(move || core.browser_front(&worker)).await
}

#[tauri::command]
async fn unarchive_card(app: State<'_, App>, handle: AppHandle, card: i64) -> CmdResult<()> {
    let core = app.core.clone();
    let r = blocking(move || core.unarchive_card(card)).await;
    let _ = handle.emit("overview-changed", ());
    r
}

#[tauri::command]
async fn archived_cards(app: State<'_, App>) -> CmdResult<Vec<ArchivedCard>> {
    let core = app.core.clone();
    blocking(move || core.archived_cards()).await
}

#[tauri::command]
async fn set_manager_model(
    app: State<'_, App>,
    handle: AppHandle,
    model: Option<String>,
) -> CmdResult<()> {
    let core = app.core.clone();
    let r = blocking(move || core.set_manager_model(model)).await;
    let _ = handle.emit("overview-changed", ());
    r
}

#[tauri::command]
fn update_state(app: State<'_, App>) -> updater::UpdateState {
    app.updater.state()
}

#[tauri::command]
async fn update_check(app: State<'_, App>, handle: AppHandle) -> CmdResult<updater::UpdateState> {
    let u = app.updater.clone();
    let _ = blocking({
        let u = u.clone();
        move || u.check_and_prepare()
    })
    .await;
    let _ = handle.emit("update-changed", ());
    Ok(u.state())
}

/// 準備した更新を入れ替えて、新しい exe を起動し、このアプリを終える。
#[tauri::command]
async fn update_apply(app: State<'_, App>, handle: AppHandle) -> CmdResult<()> {
    let u = app.updater.clone();
    let exe = blocking(move || u.apply()).await?;
    std::process::Command::new(exe)
        .spawn()
        .map_err(|e| format!("新しい banto を起動できない: {e}"))?;
    handle.exit(0);
    Ok(())
}

#[tauri::command]
async fn card_history(app: State<'_, App>, card: i64) -> CmdResult<Vec<(String, String, String)>> {
    let core = app.core.clone();
    blocking(move || core.card_history(card)).await
}

#[tauri::command]
async fn card_chat(app: State<'_, App>, card: i64) -> CmdResult<Vec<db::ChatEntry>> {
    let core = app.core.clone();
    blocking(move || core.card_chat(card)).await
}

#[tauri::command]
async fn card_get(app: State<'_, App>, card: i64) -> CmdResult<db::Card> {
    let core = app.core.clone();
    blocking(move || core.card_get(card)).await
}

#[tauri::command]
async fn start_manager(app: State<'_, App>, handle: AppHandle) -> CmdResult<()> {
    let core = app.core.clone();
    blocking(move || core.start_manager()).await?;
    let _ = handle.emit("overview-changed", ());
    Ok(())
}

#[tauri::command]
async fn create_card(
    app: State<'_, App>,
    handle: AppHandle,
    title: String,
    detail: String,
) -> CmdResult<i64> {
    let core = app.core.clone();
    let id = blocking(move || core.create_card(&title, &detail)).await?;
    let _ = handle.emit("overview-changed", ());
    Ok(id)
}

#[tauri::command]
async fn move_card(
    app: State<'_, App>,
    handle: AppHandle,
    card: i64,
    column: String,
) -> CmdResult<()> {
    let core = app.core.clone();
    let col = Column::parse(&column).ok_or_else(|| format!("列 {column} はない"))?;
    blocking(move || core.move_card(card, col)).await?;
    let _ = handle.emit("overview-changed", ());
    Ok(())
}

#[tauri::command]
async fn send_back(
    app: State<'_, App>,
    handle: AppHandle,
    card: i64,
    reason: String,
) -> CmdResult<()> {
    let core = app.core.clone();
    blocking(move || core.send_back(card, &reason)).await?;
    let _ = handle.emit("overview-changed", ());
    Ok(())
}

#[tauri::command]
async fn approve(app: State<'_, App>, handle: AppHandle, approval: i64) -> CmdResult<()> {
    let core = app.core.clone();
    let r = blocking(move || core.approve(approval)).await;
    let _ = handle.emit("overview-changed", ());
    r
}

#[tauri::command]
async fn reject(
    app: State<'_, App>,
    handle: AppHandle,
    approval: i64,
    reason: String,
) -> CmdResult<()> {
    let core = app.core.clone();
    blocking(move || core.reject(approval, &reason)).await?;
    let _ = handle.emit("overview-changed", ());
    Ok(())
}

#[tauri::command]
async fn stop_session(app: State<'_, App>, handle: AppHandle, name: String) -> CmdResult<()> {
    let core = app.core.clone();
    blocking(move || core.stop_session(&name)).await?;
    let _ = handle.emit("overview-changed", ());
    Ok(())
}

#[derive(Clone, Serialize)]
struct PtyOutput {
    id: u32,
    /// base64（文字の途中で切れても壊れないように、バイト列のまま送る）
    data: String,
}

#[tauri::command]
async fn term_open(
    app: State<'_, App>,
    handle: AppHandle,
    name: String,
    cols: u16,
    rows: u16,
) -> CmdResult<u32> {
    let core = app.core.clone();
    let terms = app.terms.clone();
    blocking(move || {
        // コンテナを準備中なら、その端末につなぐ（準備で求められた入力に答えるため）
        if let Some(prep) = core.prep_of(&name) {
            let h1 = handle.clone();
            return Ok(terms.open_mirror(
                prep,
                cols,
                rows,
                move |id, bytes| {
                    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                    let _ = h1.emit("term-output", PtyOutput { id, data });
                },
                move |id| {
                    let _ = handle.emit("term-exit", id);
                },
            ));
        }
        let (program, args, cwd) = core.attach_command(&name)?;
        let h1 = handle.clone();
        terms.open(
            &program,
            &args,
            &cwd,
            cols,
            rows,
            move |id, bytes| {
                let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                let _ = h1.emit("term-output", PtyOutput { id, data });
            },
            move |id| {
                let _ = handle.emit("term-exit", id);
            },
        )
    })
    .await
}

#[tauri::command]
fn term_write(app: State<'_, App>, id: u32, data: String) -> CmdResult<()> {
    app.terms.write(id, data.as_bytes()).map_err(err)
}

#[tauri::command]
fn term_resize(app: State<'_, App>, id: u32, cols: u16, rows: u16) -> CmdResult<()> {
    app.terms.resize(id, cols, rows).map_err(err)
}

#[tauri::command]
fn term_close(app: State<'_, App>, id: u32) {
    app.terms.close(id);
}

/// データディレクトリ。開発中は BANTO_DATA_DIR で、コンテナのランタイムからも同じパスで見える場所を指す。
fn data_dir(handle: &AppHandle) -> anyhow::Result<PathBuf> {
    if let Ok(d) = std::env::var("BANTO_DATA_DIR") {
        return Ok(PathBuf::from(d));
    }
    Ok(handle.path().app_data_dir()?)
}

/// コンテナに渡す banto-agent（Linux 用）を、データディレクトリの bin に置く。
/// 置き場所は BANTO_AGENT_BIN（開発中）か、アプリに同梱したもの。
/// banto-agent を、データディレクトリの bin に置き、コンテナの中の場所（/banto-bin/<名前>）を返す。
/// 中身ごとに別の名前（banto-agent-<ハッシュ>）で置き、上書きしない。動いているコンテナは /banto-bin を
/// 9p などでマウントしていて、上書きすると古い中身と新しい中身が混ざって壊れる（2026-12-05、Windows で確認）。
fn install_agent_bin(handle: &AppHandle, bin_dir: &std::path::Path) -> anyhow::Result<String> {
    use sha2::{Digest, Sha256};
    // 探す順: 環境変数 BANTO_AGENT_BIN → 実行ファイルと同じフォルダー → 同梱のリソース。
    // 前の名前（banto-mailbox）も探す。v0.4.1 までの自動アップデートは banto-mailbox の名前でしか置かないため
    let beside_exe = std::env::current_exe().ok().and_then(|e| {
        let d = e.parent()?.to_path_buf();
        ["banto-agent", LEGACY_AGENT]
            .iter()
            .map(|n| d.join(n))
            .find(|p| p.is_file())
    });
    let src = match std::env::var("BANTO_AGENT_BIN").or_else(|_| std::env::var("BANTO_MAILBOX_BIN"))
    {
        Ok(p) => PathBuf::from(p),
        Err(_) => match beside_exe {
            Some(p) => p,
            None => handle.path().resolve(
                "resources/banto-agent",
                tauri::path::BaseDirectory::Resource,
            )?,
        },
    };
    if !src.exists() {
        anyhow::bail!("banto-agent が見つからない（{}）", src.display());
    }
    let bytes = std::fs::read(&src)?;
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("banto-agent-{hash}");
    let dest = bin_dir.join(&name);
    if !dest.is_file() {
        // 書きかけを見せないよう、別の名前で書いてから名前を変える
        let tmp = bin_dir.join(format!(".{name}.tmp"));
        std::fs::write(&tmp, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&tmp, &dest)?;
    }
    // 古い版は、今の版と、新しい方から2つを残して消す（動いているコンテナが使っていて消せなければ、そのまま）
    let mut old: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(bin_dir)?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with("banto-agent-") && n != name
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    old.sort_by_key(|o| std::cmp::Reverse(o.0));
    for (_, p) in old.into_iter().skip(2) {
        let _ = std::fs::remove_file(p);
    }
    remove_legacy_agents(bin_dir);
    Ok(format!("/banto-bin/{name}"))
}

/// 前の名前（banto-mailbox）。v0.4.2 で banto-agent に変えた。
const LEGACY_AGENT: &str = "banto-mailbox";

/// 前の名前で置いた banto-mailbox-<ハッシュ> を、どのセッションも使っていなければ消す。
/// 名前を変える前に作ったセッション（mcp.json がそのファイルを指している）が残っている間は消さない。
fn remove_legacy_agents(bin_dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(bin_dir) else {
        return;
    };
    let legacy: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(&format!("{LEGACY_AGENT}-")))
        .collect();
    if legacy.is_empty() {
        return;
    }
    // 受け取り箱（<データ>/mailbox/<コンテナ>/<名前>/mcp.json）が指しているもの
    let mut used = String::new();
    if let Some(data) = bin_dir.parent()
        && let Ok(groups) = std::fs::read_dir(data.join("mailbox"))
    {
        for g in groups.filter_map(|e| e.ok()) {
            let Ok(boxes) = std::fs::read_dir(g.path()) else {
                continue;
            };
            for b in boxes.filter_map(|e| e.ok()) {
                if let Ok(t) = std::fs::read_to_string(b.path().join("mcp.json")) {
                    used.push_str(&t);
                }
            }
        }
    }
    for n in legacy {
        if !used.contains(&n) {
            let _ = std::fs::remove_file(bin_dir.join(&n));
        }
    }
}

/// banto 用の koya プロファイル（リポジトリの profiles/）。
const PROFILES: &[(&str, &str)] = &[
    (
        "banto-manager",
        include_str!("../../../profiles/banto-manager/Dockerfile"),
    ),
    (
        "banto-worker",
        include_str!("../../../profiles/banto-worker/Dockerfile"),
    ),
    (
        "banto-dev",
        include_str!("../../../profiles/banto-dev/Dockerfile"),
    ),
];

/// koya のユーザー定義プロファイルの置き場所。
fn koya_profiles_dir() -> anyhow::Result<PathBuf> {
    Ok(match std::env::var("BANTO_KOYA_PROFILES") {
        Ok(d) => PathBuf::from(d),
        Err(_) if cfg!(windows) => PathBuf::from(std::env::var("APPDATA")?)
            .join("koya")
            .join("profiles-linux"),
        Err(_) => match std::env::var("XDG_CONFIG_HOME") {
            Ok(x) if !x.is_empty() => PathBuf::from(x),
            _ => PathBuf::from(std::env::var("HOME")?).join(".config"),
        }
        .join("koya")
        .join("profiles-linux"),
    })
}

/// koya のユーザー定義プロファイルの置き場所に、banto 用のプロファイルを置く。
/// 中身が同じなら書かない（koya は Dockerfile が変わるとビルドし直すため）。
fn install_profiles() -> anyhow::Result<()> {
    let dir = koya_profiles_dir()?;
    for (name, text) in PROFILES {
        let d = dir.join(name);
        let f = d.join("Dockerfile");
        // manager 用は、いつも banto の版に合わせる。ほかは無いときだけ置く（承認して書き換えた中身を戻さないため）
        let keep_existing = *name != "banto-manager";
        if f.exists() && keep_existing {
            continue;
        }
        if std::fs::read_to_string(&f).ok().as_deref() == Some(*text) {
            continue;
        }
        std::fs::create_dir_all(&d)?;
        std::fs::write(&f, text)?;
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let handle = app.handle().clone();
            // 自動アップデート: 前回準備した更新があれば、ここで入れ替えて起動し直す
            let updater = Arc::new(updater::Updater::new(
                &app.package_info().version.to_string(),
            ));
            match updater.on_start() {
                Ok(true) => {
                    if let Some(exe) = std::env::current_exe().ok()
                        && std::process::Command::new(exe).spawn().is_ok()
                    {
                        std::process::exit(0);
                    }
                }
                Ok(false) => {}
                Err(e) => eprintln!("banto: 更新を入れ替えられない: {e:#}"),
            }
            // 起動から少し待って確かめ、その後は6時間ごと
            {
                let updater = updater.clone();
                let handle = handle.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(20));
                    loop {
                        let _ = updater.check_and_prepare();
                        let _ = handle.emit("update-changed", ());
                        std::thread::sleep(Duration::from_secs(6 * 60 * 60));
                    }
                });
            }
            let mut paths = Paths {
                data: data_dir(&handle)?,
                koya_profiles: koya_profiles_dir().ok(),
                agent_bin: crate::core::AGENT_BIN.into(),
            };
            paths.prepare()?;
            match install_agent_bin(&handle, &paths.bin()) {
                Ok(p) => paths.agent_bin = p,
                Err(e) => eprintln!("banto: {e:#}"),
            }
            if let Err(e) = install_profiles() {
                eprintln!("banto: koya のプロファイルを置けない: {e:#}");
            }
            // 規則ファイルの作業種別のプロファイルも用意する（人が規則ファイルを直接書いた場合）
            if let Ok(r) = banto_core::Rules::load(&paths.rules()) {
                for w in &r.workers {
                    if let Err(e) = paths.ensure_profile(&w.profile) {
                        eprintln!("banto: プロファイル {} を置けない: {e:#}", w.profile);
                    }
                }
            }
            let mut core = Core::new(paths, Box::new(Koya::from_env()))?;
            core.set_browser(Arc::new(browser::Chrome::new()));
            core.set_lines(Arc::new(naisen::SystemLines));
            core.close_stale_lines();
            let core = Arc::new(core);
            app.manage(App {
                core: core.clone(),
                terms: Arc::new(Terminals::default()),
                updater,
                voice: Arc::new(voice::Voice::from_env()),
            });
            // 完了の列は出さないので、前の版で完了にしたまま残っているカードはアーカイブに入れる
            if let Err(e) = core.archive_cards(&[]) {
                eprintln!("banto: 完了のカードをアーカイブできない: {e:#}");
            }
            // manager を自動で起動する（コンテナの用意に時間がかかるので、画面を止めないよう別のスレッドで）
            {
                let core = core.clone();
                let handle = handle.clone();
                std::thread::spawn(move || match core.ensure_manager() {
                    Ok(true) => {
                        let _ = handle.emit("overview-changed", ());
                    }
                    Ok(false) => {}
                    Err(e) => {
                        eprintln!("banto: manager を起動できない: {e:#}");
                        core.note_error(&format!("manager を自動で起動できなかった: {e:#}"));
                        let _ = handle.emit("overview-changed", ());
                    }
                });
            }
            // 配達係（1秒ごと）
            std::thread::spawn(move || {
                loop {
                    let rep = core.tick();
                    for a in &rep.alerts {
                        let _ = handle
                            .notification()
                            .builder()
                            .title(&a.title)
                            .body(&a.body)
                            .show();
                    }
                    if rep.changed {
                        let _ = handle.emit("overview-changed", ());
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            overview,
            setup,
            save_setup,
            chat_send,
            update_state,
            update_check,
            update_apply,
            set_manager_model,
            archive_cards,
            unarchive_card,
            voice_start,
            voice_stop,
            voice_state,
            voice_sentences,
            voice_synth,
            delete_card,
            browser_done,
            browser_front,
            archived_cards,
            card_history,
            card_chat,
            card_get,
            start_manager,
            create_card,
            move_card,
            send_back,
            approve,
            reject,
            stop_session,
            term_open,
            term_write,
            term_resize,
            term_close
        ])
        .build(tauri::generate_context!())
        .expect("banto を起動できなかった")
        .run(|app, ev| {
            // 終えるときは、開いているホストの内線（naisen）を閉じる（自動で取る内線を残さない）
            if let tauri::RunEvent::Exit = ev
                && let Some(a) = app.try_state::<App>()
            {
                a.core.close_all_lines();
                // 読み上げのコンテナも止める
                a.voice.stop();
            }
        });
}
