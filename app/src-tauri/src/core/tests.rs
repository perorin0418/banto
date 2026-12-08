use std::collections::HashSet;
use std::sync::Mutex;

use super::*;
use crate::prep::fake::FakePrep;

#[derive(Clone, Default)]
struct Fake {
    calls: Arc<Mutex<Vec<String>>>,
    sessions: Arc<Mutex<HashSet<String>>>,
    /// true なら、コンテナが無いものとして準備（koya run）を始める
    need_prep: Arc<Mutex<bool>>,
    /// 最後に始めた準備
    prep: Arc<Mutex<Option<Arc<FakePrep>>>>,
    /// コンテナの中の最後の会話の番号（banto-agent last-conversation の答え。無ければ会話なし）
    last_conversation: Arc<Mutex<Option<String>>>,
    /// コンテナの中の claude --version の答え
    claude_version: Arc<Mutex<Option<String>>>,
}

impl Fake {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn sent(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| c.starts_with("send "))
            .collect()
    }
    /// コンテナを使うときの記録（どのプロファイルで、読むだけか、追加のマウント）。
    fn record_container(&self, spec: &ContainerSpec) -> Result<String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("ensure {} ro={}", spec.profile, spec.read_only));
        if !spec.mounts.is_empty() {
            let m: Vec<String> = spec
                .mounts
                .iter()
                .map(|m| {
                    format!(
                        "{}>{}{}",
                        m.src,
                        m.dst,
                        if m.read_only { ":ro" } else { "" }
                    )
                })
                .collect();
            self.calls.lock().unwrap().push(format!(
                "mounts {} at {} {}",
                spec.profile,
                spec.workdir,
                m.join(",")
            ));
        }
        Ok(format!("c-{}", spec.profile))
    }
}

impl Runtime for Fake {
    fn running_container(&self, spec: &ContainerSpec) -> Result<Option<String>> {
        if *self.need_prep.lock().unwrap() {
            return Ok(None);
        }
        self.record_container(spec).map(Some)
    }
    fn spawn_prepare(&self, spec: &ContainerSpec) -> Result<Arc<dyn Prep>> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("prepare {} at {}", spec.profile, spec.workdir));
        let p = Arc::new(FakePrep::default());
        *self.prep.lock().unwrap() = Some(p.clone());
        Ok(p)
    }
    fn prepared_container(&self, spec: &ContainerSpec) -> Result<String> {
        self.record_container(spec)
    }
    fn exec(&self, container: &str, command: &[String]) -> Result<String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("exec {container} {}", command.join(" ")));
        if command.iter().any(|c| c == "last-conversation") {
            return self
                .last_conversation
                .lock()
                .unwrap()
                .clone()
                .map(|id| format!("{id}\n"))
                .context("会話が無い");
        }
        if command.iter().any(|c| c == "--version") {
            return Ok(self
                .claude_version
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| "2.1.332 (Claude Code)\n".into()));
        }
        Ok(String::new())
    }
    fn start_session(
        &self,
        container: &str,
        name: &str,
        command: &[String],
        start_dir: Option<&str>,
    ) -> Result<()> {
        if let Some(d) = start_dir {
            self.calls.lock().unwrap().push(format!("cwd {name} {d}"));
        }
        self.calls
            .lock()
            .unwrap()
            .push(format!("start {container} {name} {}", command.join(" ")));
        self.sessions.lock().unwrap().insert(name.into());
        Ok(())
    }
    fn has_session(&self, _: &str, name: &str) -> Result<bool> {
        Ok(self.sessions.lock().unwrap().contains(name))
    }
    fn kill_session(&self, _: &str, name: &str) -> Result<()> {
        self.calls.lock().unwrap().push(format!("kill {name}"));
        self.sessions.lock().unwrap().remove(name);
        Ok(())
    }
    fn send_line(&self, _: &str, name: &str, text: &str) -> Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("send {name} {text}"));
        Ok(())
    }
    fn remove_container(&self, profile: &str, _: &str) -> Result<()> {
        self.calls.lock().unwrap().push(format!("rm {profile}"));
        Ok(())
    }
    fn attach_command(&self, _: &str, _: &str, _: &str) -> (String, Vec<String>, String) {
        ("true".into(), vec![], ".".into())
    }
}

struct T {
    _dir: tempfile::TempDir,
    core: Core,
    fake: Fake,
    workdir: String,
}

fn setup(extra_rules: &str) -> T {
    let dir = tempfile::tempdir().unwrap();
    let workdir = dir.path().join("work");
    fs::create_dir_all(&workdir).unwrap();
    let workdir = workdir.display().to_string();
    let paths = Paths {
        data: dir.path().join("data"),
        koya_profiles: Some(dir.path().join("koya-profiles")),
        agent_bin: AGENT_BIN.into(),
    };
    paths.prepare().unwrap();
    fs::write(
        paths.rules(),
        format!(
            r#"
patrol_minutes: 0
routes:
  - {{ from: manager, to: "worker-*" }}
  - {{ from: "worker-*", to: manager }}
  - {{ from: manager, to: banto }}
limits: {{ max_workers: 1, max_starts_per_day: 10 }}
manager: {{ workdir: '{workdir}' }}
workers:
  - {{ profile: banto-dev, workdirs: ['{workdir}'], skip_permissions: true }}
{extra_rules}"#
        ),
    )
    .unwrap();
    let fake = Fake::default();
    let core = Core::new_in_memory(paths, Box::new(fake.clone())).unwrap();
    T {
        _dir: dir,
        core,
        fake,
        workdir,
    }
}

impl T {
    fn sbox(&self, name: &str) -> SessionBox {
        let g = self.core.inner.lock().unwrap();
        match g.0.session(name).unwrap() {
            Some(s) => SessionBox::new(s.box_dir),
            // 準備中なら、準備中の受け取り箱
            None => g.1.pending.get(name).expect("セッション").sbox.clone(),
        }
    }
    fn set_state(&self, name: &str, s: State) {
        self.sbox(name).write_status(&Status::now(s, None)).unwrap();
    }
    fn send(&self, from: &str, m: Message) {
        self.sbox(from).put_outbox(&m).unwrap();
    }
    fn inbox_bodies(&self, name: &str) -> Vec<String> {
        self.sbox(name)
            .list_inbox()
            .unwrap()
            .into_iter()
            .map(|(_, m)| m.body.unwrap_or_default())
            .collect()
    }
    fn start_req(&self, name: &str, card: Option<i64>) -> Message {
        Message::request(
            "manager",
            Request::StartWorker {
                work_type: None,
                profile: "banto-dev".into(),
                workdir: self.workdir.clone(),
                name: name.into(),
                card,
                instruction: "README を直して".into(),
                model: None,
                extra_dirs: vec![],
            },
        )
    }
}

#[test]
fn manager_starts_read_only_with_prompt() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let calls = t.fake.calls();
    assert_eq!(calls[0], "ensure banto-manager ro=true");
    assert_eq!(
        calls[1],
        "exec c-banto-manager /banto-bin/banto-agent prepare"
    );
    // 前の会話が無ければ、新しい会話で起動する
    assert_eq!(
        calls[2],
        "exec c-banto-manager /banto-bin/banto-agent last-conversation"
    );
    let start = calls.iter().find(|c| c.starts_with("start ")).unwrap();
    assert!(start.contains("--append-system-prompt-file /banto/manager/prompt.md"));
    assert!(!start.contains("--dangerously-skip-permissions"));
    assert!(!start.contains("--resume"));
    let root = t.sbox("manager").root().to_path_buf();
    assert!(root.join("mcp.json").exists());
    let settings = fs::read_to_string(root.join("settings.json")).unwrap();
    assert!(!settings.contains("skipDangerousModePermissionPrompt"));
    // banto の道具（依頼を含む）は、Claude Code の自動の判定に止められない
    let v: serde_json::Value = serde_json::from_str(&settings).unwrap();
    assert_eq!(v["permissions"]["allow"], serde_json::json!(["mcp__banto"]));
    assert!(t.core.start_manager().is_err(), "二重に起動しない");
}

#[test]
fn token_file_is_passed_as_secret() {
    let t = setup("");
    t.core.start_manager().unwrap();
    // トークンが無いと、渡さずにログに残す
    assert!(t.fake.calls()[3].starts_with("start c-banto-manager manager env "));
    assert!(!t.sbox("manager").root().join(".secrets").exists());
    t.core.stop_session("manager").unwrap();
    fs::write(t.core.paths.token(), "  tok-123\n").unwrap();
    t.core.start_manager().unwrap();
    let start = t
        .fake
        .calls()
        .into_iter()
        .rfind(|c| c.starts_with("start "))
        .unwrap();
    // .secrets を読んで消してから動かす。トークンはコマンドに入れない
    assert!(
        start.starts_with("start c-banto-manager manager sh -c set -a; . \"$0\"; set +a; rm -f \"$0\"; exec \"$@\" /banto/manager/.secrets env "),
        "{start}"
    );
    assert!(!start.contains("tok-123"));
    assert_eq!(
        fs::read_to_string(t.sbox("manager").root().join(".secrets")).unwrap(),
        "CLAUDE_CODE_OAUTH_TOKEN='tok-123'\n"
    );
    for f in ["mcp.json", "settings.json"] {
        let text = fs::read_to_string(t.sbox("manager").root().join(f)).unwrap();
        assert!(!text.contains("tok-123"));
    }
}

#[test]
fn start_worker_within_rules_and_deliver() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let card = t.core.create_card("README の誤字", "").unwrap();
    t.send("manager", t.start_req("worker-1", Some(card)));
    let rep = t.core.tick();
    assert!(rep.changed);
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("start c-banto-dev worker-1")
                && c.contains("--dangerously-skip-permissions"))
    );
    let settings = fs::read_to_string(t.sbox("worker-1").root().join("settings.json")).unwrap();
    assert!(settings.contains("\"skipDangerousModePermissionPrompt\": true"));
    // 最初の指示が worker の inbox に入る
    assert_eq!(
        t.inbox_bodies("worker-1"),
        vec!["README を直して".to_string()]
    );
    // カードは作業中・担当 worker-1
    let ov = t.core.overview().unwrap();
    let c = ov.cards.iter().find(|c| c.id == card).unwrap();
    assert_eq!(c.column, Column::Working);
    assert_eq!(c.assignee.as_deref(), Some("worker-1"));
    // manager に結果が届く
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("worker-1 を起動しました"))
    );

    // worker → manager の報告は配られる。worker 同士は配られない
    t.send(
        "worker-1",
        Message::message("worker-1", "manager", "終わった", Some(card)),
    );
    t.send(
        "worker-1",
        Message::message("worker-1", "worker-2", "やあ", None),
    );
    t.core.tick();
    assert!(t.inbox_bodies("manager").iter().any(|b| b == "終わった"));
    assert!(
        t.inbox_bodies("worker-1")
            .iter()
            .any(|b| b.contains("規則で許されていません"))
    );
}

#[test]
fn from_is_decided_by_box() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    // worker が manager になりすまして依頼を出しても、送り手は worker-1 として扱われる
    let mut forged = t.start_req("worker-2", None);
    forged.from = "manager".into();
    t.send("worker-1", forged);
    t.core.tick();
    assert!(!t.fake.calls().iter().any(|c| c.contains("worker-2")));
    assert!(
        t.inbox_bodies("worker-1")
            .iter()
            .any(|b| b.contains("依頼を出せません"))
    );
}

#[test]
fn over_limit_goes_to_human_and_approve() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    t.send("manager", t.start_req("worker-2", None)); // 上限 1 を超える
    let rep = t.core.tick();
    assert_eq!(rep.alerts.len(), 1);
    let ov = t.core.overview().unwrap();
    assert_eq!(ov.approvals.len(), 1);
    let card = ov.approvals[0].card.unwrap();
    assert_eq!(
        ov.cards.iter().find(|c| c.id == card).unwrap().column,
        Column::WaitingYou
    );
    assert!(
        !t.fake
            .calls()
            .iter()
            .any(|c| c.contains("start c-banto-dev worker-2"))
    );

    t.core.approve(ov.approvals[0].id).unwrap();
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c.contains("start c-banto-dev worker-2"))
    );
    assert!(t.core.overview().unwrap().approvals.is_empty());
}

#[test]
fn replaced_start_approval_is_dropped() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let card = t.core.create_card("資料づくり", "").unwrap();
    let other = t.core.create_card("別の作業", "").unwrap();
    // 範囲外の作業ディレクトリで頼んで、承認待ちになる（別のカードの承認待ちも1つ作る）
    for (name, c) in [("worker-1", card), ("worker-9", other)] {
        let mut m = t.start_req(name, Some(c));
        if let Some(Request::StartWorker { workdir, .. }) = &mut m.request {
            *workdir = "/etc".into();
        }
        t.send("manager", m);
    }
    t.core.tick();
    assert_eq!(t.core.overview().unwrap().approvals.len(), 2);

    // 正しい作業ディレクトリで頼み直して起動したら、そのカードの承認待ちは消える
    t.send("manager", t.start_req("worker-2", Some(card)));
    t.core.tick();
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c.contains("start c-banto-dev worker-2"))
    );
    let ov = t.core.overview().unwrap();
    assert_eq!(ov.approvals.len(), 1);
    assert_eq!(ov.approvals[0].card, Some(other));
    let c = ov.cards.iter().find(|c| c.id == card).unwrap();
    assert_eq!(c.column, Column::Working);
    // 取り下げたことは、そのカードの会話と manager に知らせる
    let said = "worker-1 の起動の承認待ちは、worker-2 が起動したので取り下げました";
    assert!(t.inbox_bodies("manager").iter().any(|b| b.contains(said)));
    assert!(
        t.core
            .card_chat(card)
            .unwrap()
            .iter()
            .any(|e| e.text.contains(said))
    );
}

#[test]
fn outside_rules_is_not_started_and_reject() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let mut m = t.start_req("worker-1", None);
    if let Some(Request::StartWorker { workdir, .. }) = &mut m.request {
        *workdir = "/etc".into();
    }
    t.send("manager", m);
    t.core.tick();
    let ov = t.core.overview().unwrap();
    assert_eq!(ov.approvals.len(), 1);
    t.core
        .reject(ov.approvals[0].id, "そこは触らせない")
        .unwrap();
    assert!(t.inbox_bodies("manager").iter().any(|b| b.contains("却下")));
    assert!(!t.fake.calls().iter().any(|c| c.contains("worker-1")));
}

#[test]
fn manager_cannot_close_card() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let card = t.core.create_card("x", "").unwrap();
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::CardUpdate {
                card,
                column: Some(Column::Done),
                assignee: None,
                note: None,
            },
        ),
    );
    t.core.tick();
    let ov = t.core.overview().unwrap();
    assert_eq!(ov.cards[0].column, Column::Inbox);
    // 人が完了にすると、そのままアーカイブに入る
    t.core.move_card(card, Column::Done).unwrap();
    assert!(t.core.overview().unwrap().cards.is_empty());
    assert!(
        t.core
            .archived_cards()
            .unwrap()
            .iter()
            .any(|x| x.card.id == card && x.card.column == Column::Done)
    );
}

#[test]
fn waiting_worker_moves_card_and_alerts() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let card = t.core.create_card("x", "").unwrap();
    t.send("manager", t.start_req("worker-1", Some(card)));
    t.core.tick();
    t.set_state("worker-1", State::Working);
    t.core.tick();
    t.set_state("worker-1", State::Waiting);
    let rep = t.core.tick();
    assert_eq!(rep.alerts.len(), 1);
    assert_eq!(
        t.core.overview().unwrap().cards[0].column,
        Column::WaitingYou
    );
    t.set_state("worker-1", State::Working);
    t.core.tick();
    assert_eq!(t.core.overview().unwrap().cards[0].column, Column::Working);
}

#[test]
fn nudge_only_when_idle_and_limited() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.core.create_card("x", "").unwrap(); // manager の inbox に知らせが入る
    t.set_state("manager", State::Working);
    t.core.tick();
    assert!(t.fake.sent().is_empty(), "作業中には知らせない");
    for i in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        t.set_state("manager", State::Idle);
        t.core.tick();
        t.core.tick(); // 入力待ちに戻っていないので二度は知らせない
        assert_eq!(t.fake.sent().len(), (i + 1).min(MAX_NUDGES as usize));
    }
    // 読めば止まる
    t.sbox("manager").take_inbox().unwrap();
    t.core.tick();
}

#[test]
fn ended_session_is_closed() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    t.set_state("worker-1", State::Ended);
    t.core.tick();
    let ov = t.core.overview().unwrap();
    assert_eq!(ov.sessions.len(), 1);
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("worker-1 が終了しました"))
    );
}

#[test]
fn stop_and_cleanup() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    let cleanup = Message::request(
        "manager",
        Request::Cleanup {
            profile: "banto-dev".into(),
            workdir: t.workdir.clone(),
        },
    );
    t.send("manager", cleanup.clone());
    t.core.tick();
    assert!(
        !t.fake.calls().iter().any(|c| c == "rm banto-dev"),
        "動いている間は消さない"
    );
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::StopWorker {
                name: "worker-1".into(),
            },
        ),
    );
    t.core.tick();
    assert!(t.fake.calls().iter().any(|c| c == "kill worker-1"));
    t.send(
        "manager",
        Message {
            id: ulid::Ulid::new().to_string(),
            ..cleanup
        },
    );
    t.core.tick();
    assert!(t.fake.calls().iter().any(|c| c == "rm banto-dev"));
}

#[test]
fn board_snapshot_for_manager() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.core.create_card("README", "").unwrap();
    let text = fs::read_to_string(t.sbox("manager").board_path()).unwrap();
    assert!(text.contains("README"));
}

#[test]
fn board_lists_allowed_workers() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.core.create_card("README", "").unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(t.sbox("manager").board_path()).unwrap()).unwrap();
    let a = &v["allowed"];
    assert_eq!(a["workers"][0]["profile"], "banto-dev");
    assert_eq!(a["workers"][0]["workdirs"][0], t.workdir.as_str());
    assert_eq!(a["max_workers"], 1);
    assert_eq!(a["running_workers"], 0);
}

#[test]
fn stale_column_change_from_manager_is_ignored() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let card = t.core.create_card("README の誤字", "").unwrap();
    let update = |col: Column, note: &str| {
        Message::request(
            "manager",
            Request::CardUpdate {
                card,
                column: Some(col),
                assignee: None,
                note: Some(note.into()),
            },
        )
    };
    // 起動を依頼してすぐ「手配中」にした。配達係は起動を先に処理し、カードは「作業中」になる
    t.send("manager", t.start_req("worker-1", Some(card)));
    t.send("manager", update(Column::Arranging, "起動を依頼中"));
    t.core.tick();
    let c = t
        .core
        .overview()
        .unwrap()
        .cards
        .into_iter()
        .find(|c| c.id == card)
        .unwrap();
    assert_eq!(c.column, Column::Working, "古い列の変更は反映しない");
    assert_eq!(
        c.note.as_deref(),
        Some("起動を依頼中"),
        "状況の一言は反映する"
    );
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("列の変更は反映しませんでした"))
    );
    // 動いた後に書いた列の変更は反映する
    std::thread::sleep(std::time::Duration::from_millis(5));
    t.send("manager", update(Column::Review, "まとめた"));
    t.core.tick();
    let c = t
        .core
        .overview()
        .unwrap()
        .cards
        .into_iter()
        .find(|c| c.id == card)
        .unwrap();
    assert_eq!(c.column, Column::Review);
}

#[test]
fn no_nudge_until_first_prompt_is_taken() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.set_state("manager", State::Working);
    t.core.tick();
    t.set_state("manager", State::Idle);
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick(); // worker-1 を起動し、最初の指示を inbox に置く
    // SessionStart で入力待ちになっても、起動の引数の指示を処理するまでは知らせない
    t.set_state("worker-1", State::Idle);
    t.core.tick();
    assert!(!t.fake.sent().iter().any(|s| s.starts_with("send worker-1")));
    // 処理を始めて（作業中）、また入力待ちに戻ったら、未読があれば知らせる
    t.set_state("worker-1", State::Working);
    t.core.tick();
    std::thread::sleep(std::time::Duration::from_millis(5));
    t.set_state("worker-1", State::Idle);
    t.core.tick();
    assert!(t.fake.sent().iter().any(|s| s.starts_with("send worker-1")));
}

#[test]
fn save_setup_writes_work_types_and_token() {
    let t = setup("");
    let other = t._dir.path().join("other");
    fs::create_dir_all(&other).unwrap();
    let other = other.display().to_string();
    let wt = |name: &str, profile: &str, dirs: Vec<String>, skip: bool| WorkType {
        name: name.into(),
        profile: profile.into(),
        workdirs: dirs,
        skip_permissions: skip,
        model: None,
        memory: None,
        browser_sites: vec![],
        host_exec: false,
    };
    t.core
        .save_setup(SetupInput {
            work_types: vec![
                wt(
                    "開発",
                    "banto-dev",
                    vec![t.workdir.clone(), "".into(), t.workdir.clone()],
                    true,
                ),
                wt("資料作成", "banto-docs", vec![other.clone()], false),
            ],
            common: None,
            manager_model: Some(" opus ".into()),
            token: Some(" tok-9 ".into()),
            watches: None,
            patrol: None,
            max_workers: None,
        })
        .unwrap();
    let v = t.core.setup().unwrap();
    assert_eq!(
        v.work_types
            .into_iter()
            .map(|w| WorkType { memory: None, ..w })
            .collect::<Vec<_>>(),
        vec![
            wt("開発", "banto-dev", vec![t.workdir.clone()], true),
            wt("資料作成", "banto-docs", vec![other.clone()], false),
        ]
    );
    assert!(v.token_set);
    assert_eq!(fs::read_to_string(t.core.paths.token()).unwrap(), "tok-9\n");
    // 規則のほかの部分は残り、作業種別ごとに起動を許す
    let r = Rules::load(&t.core.paths.rules()).unwrap();
    assert_eq!(r.limits.max_workers, 1);
    assert_eq!(r.routes.len(), 3);
    assert!(
        r.check_start("banto-docs", &other, "worker-1", 0, 0)
            .is_ok()
    );
    assert!(
        r.check_start("banto-docs", &t.workdir, "worker-1", 0, 0)
            .is_err()
    );
    // トークンを空で保存すると、今のまま
    t.core
        .save_setup(SetupInput {
            work_types: vec![],
            common: None,
            manager_model: None,
            token: Some("".into()),
            watches: None,
            patrol: None,
            max_workers: None,
        })
        .unwrap();
    assert_eq!(fs::read_to_string(t.core.paths.token()).unwrap(), "tok-9\n");
    assert!(t.core.setup().unwrap().work_types.is_empty());
    // 同時に動かすワーカーの上限も、設定の画面から変えられる（0 は断る。None なら今のまま）
    let limit = |n: Option<usize>| SetupInput {
        work_types: vec![],
        common: None,
        manager_model: None,
        token: None,
        watches: None,
        patrol: None,
        max_workers: n,
    };
    t.core.save_setup(limit(Some(7))).unwrap();
    assert_eq!(t.core.setup().unwrap().max_workers, 7);
    assert_eq!(Rules::load(&t.core.paths.rules()).unwrap().limits.max_workers, 7);
    assert!(t.core.save_setup(limit(Some(0))).is_err());
    t.core.save_setup(limit(None)).unwrap();
    assert_eq!(t.core.setup().unwrap().max_workers, 7);
    // 無いフォルダー・名前の重複・使えないプロファイルは保存しない
    for bad in [
        vec![wt("開発", "banto-dev", vec!["/no/such/dir".into()], true)],
        vec![
            wt("開発", "banto-dev", vec![other.clone()], true),
            wt("開発", "banto-dev", vec![other.clone()], true),
        ],
        vec![wt("開発", "banto manager", vec![other.clone()], true)],
        vec![wt("開発", "banto-manager", vec![other.clone()], true)],
        vec![wt("", "banto-dev", vec![other.clone()], true)],
        vec![wt("開発", "banto-dev", vec![], true)],
    ] {
        assert!(
            t.core
                .save_setup(SetupInput {
                    work_types: bad,
                    common: None,
                    manager_model: None,
                    token: None,
                    watches: None,
                    patrol: None,
                    max_workers: None,
                })
                .is_err()
        );
    }
}

#[test]
fn manager_workdir_defaults_to_data_dir() {
    let t = setup("");
    // 規則ファイルから manager.workdir を消す
    let text = fs::read_to_string(t.core.paths.rules()).unwrap();
    let text: String = text
        .lines()
        .filter(|l| !l.starts_with("manager:"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(t.core.paths.rules(), text).unwrap();
    t.core.start_manager().unwrap();
    let m = t
        .core
        .overview()
        .unwrap()
        .sessions
        .into_iter()
        .find(|s| s.name == "manager")
        .unwrap();
    assert_eq!(
        m.workdir,
        t.core.paths.manager_workdir().display().to_string()
    );
    assert!(t.core.paths.manager_workdir().is_dir());
}

#[test]
fn chat_starts_manager_and_delivers_both_ways() {
    let t = setup("");
    // manager がいなければ起動してから届ける
    t.core.chat_send("README を直して", None, None).unwrap();
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("start c-banto-manager manager"))
    );
    let inbox = t.sbox("manager").list_inbox().unwrap();
    assert!(
        inbox
            .iter()
            .any(|(_, m)| m.from == MASTER && m.body.as_deref() == Some("README を直して"))
    );
    // manager の返事はチャットに出る（規則の routes に無くても manager からは届く）
    t.send(
        "manager",
        Message::message("manager", MASTER, "承知しました", None),
    );
    let rep = t.core.tick();
    assert!(!rep.alerts.is_empty());
    let chat = t.core.overview().unwrap().chat;
    let texts: Vec<(&str, &str)> = chat
        .iter()
        .map(|c| (c.from.as_str(), c.text.as_str()))
        .collect();
    assert!(texts.contains(&(MASTER, "README を直して")));
    assert!(texts.contains(&("banto", "manager を起動しました")));
    assert!(texts.contains(&("manager", "承知しました")));
    // ワーカーから主人へは、規則で許していなければ届かない
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    t.send(
        "worker-1",
        Message::message("worker-1", MASTER, "直接どうも", None),
    );
    t.core.tick();
    assert!(
        !t.core
            .overview()
            .unwrap()
            .chat
            .iter()
            .any(|c| c.text == "直接どうも")
    );
}

#[test]
fn work_type_request_needs_approval() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let docs = t._dir.path().join("docs");
    fs::create_dir_all(&docs).unwrap();
    let docs = docs.display().to_string();
    let req = |name: &str| {
        Message::request(
            "manager",
            Request::AddWorkType {
                name: name.into(),
                profile: "banto-docs".into(),
                workdirs: vec![docs.clone()],
                skip_permissions: false,
                reason: Some("資料を作るため".into()),
                model: None,
            },
        )
    };
    t.send("manager", req("資料作成"));
    t.core.tick();
    // 承認されるまで規則は変わらない
    let r = Rules::load(&t.core.paths.rules()).unwrap();
    assert!(r.workers.iter().all(|w| w.profile != "banto-docs"));
    let ov = t.core.overview().unwrap();
    let a = ov
        .approvals
        .iter()
        .find(|a| a.card.is_none())
        .expect("カードの無い承認待ち");
    assert!(
        ov.chat
            .iter()
            .any(|c| c.text.contains("作業種別「資料作成」の登録を求めています"))
    );
    t.core.approve(a.id).unwrap();
    let r = Rules::load(&t.core.paths.rules()).unwrap();
    let w = r
        .workers
        .iter()
        .find(|w| w.profile == "banto-docs")
        .unwrap();
    assert_eq!(w.name.as_deref(), Some("資料作成"));
    assert!(!w.skip_permissions);
    assert!(
        t._dir
            .path()
            .join("koya-profiles/banto-docs/Dockerfile")
            .exists()
    );
    assert!(r.check_start("banto-docs", &docs, "worker-1", 0, 0).is_ok());
    // 却下すればチャットに残り、規則は変わらない
    t.send("manager", req("調査"));
    t.core.tick();
    let a = t
        .core
        .overview()
        .unwrap()
        .approvals
        .into_iter()
        .find(|a| a.card.is_none())
        .unwrap();
    t.core.reject(a.id, "まだ要らない").unwrap();
    assert!(
        t.core
            .overview()
            .unwrap()
            .chat
            .iter()
            .any(|c| c.text.contains("「調査」の登録を却下しました"))
    );
    let r = Rules::load(&t.core.paths.rules()).unwrap();
    assert!(r.workers.iter().all(|w| w.name.as_deref() != Some("調査")));
    // 形のおかしい依頼は、承認待ちにもならない
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::AddWorkType {
                name: "x".into(),
                profile: "banto-manager".into(),
                workdirs: vec![docs.clone()],
                skip_permissions: true,
                reason: None,
                model: None,
            },
        ),
    );
    t.core.tick();
    assert!(
        t.core
            .overview()
            .unwrap()
            .approvals
            .iter()
            .all(|a| a.card.is_some())
    );
}

#[test]
fn ensure_manager_on_app_start() {
    let t = setup("");
    // トークンが無ければ起動しない
    assert!(!t.core.ensure_manager().unwrap());
    assert!(!t.fake.calls().iter().any(|c| c.starts_with("start ")));
    fs::write(t.core.paths.token(), "tok\n").unwrap();
    // 動いていなければ起動する
    assert!(t.core.ensure_manager().unwrap());
    assert_eq!(
        t.fake
            .calls()
            .iter()
            .filter(|c| c.starts_with("start c-banto-manager manager"))
            .count(),
        1
    );
    // 動いていれば何もしない
    assert!(!t.core.ensure_manager().unwrap());
    assert_eq!(
        t.fake
            .calls()
            .iter()
            .filter(|c| c.starts_with("start c-banto-manager manager"))
            .count(),
        1
    );
    // 記録では動いているのに tmux のセッションが無ければ（前回落ちたなど）、起動し直す
    t.fake.sessions.lock().unwrap().remove("manager");
    assert!(t.core.ensure_manager().unwrap());
    assert_eq!(
        t.fake
            .calls()
            .iter()
            .filter(|c| c.starts_with("start c-banto-manager manager"))
            .count(),
        2
    );
    let ov = t.core.overview().unwrap();
    assert_eq!(
        ov.sessions.iter().filter(|s| s.name == "manager").count(),
        1
    );
    // 一時的に見つからず終了と記録しても、実は動いていれば、新しく起動せずにそのまま使う
    t.fake.sessions.lock().unwrap().remove("manager");
    for _ in 0..LIVENESS_EVERY * 2 {
        t.core.tick();
    }
    assert!(
        t.core
            .overview()
            .unwrap()
            .sessions
            .iter()
            .all(|s| s.name != "manager")
    );
    t.fake.sessions.lock().unwrap().insert("manager".into());
    assert!(!t.core.ensure_manager().unwrap());
    assert_eq!(
        t.fake
            .calls()
            .iter()
            .filter(|c| c.starts_with("start c-banto-manager manager"))
            .count(),
        2
    );
    t.core.tick();
    assert!(
        t.core
            .overview()
            .unwrap()
            .sessions
            .iter()
            .any(|s| s.name == "manager")
    );
}

#[test]
fn folders_written_in_chat_are_shared() {
    let t = setup("");
    let b = t._dir.path().join("b b");
    let c = t._dir.path().join("参考");
    fs::create_dir_all(&b).unwrap();
    fs::create_dir_all(&c).unwrap();
    let (b, c) = (b.display().to_string(), c.display().to_string());
    let data = t.core.paths.data.display().to_string();
    // 囲んだもの（空白を含む）と、後ろに言葉が続くもの。無いパス・ルートは拾わない
    let text = format!("レポートは`{b}`と{c}で作ってる。/no/such と / は関係ない");
    t.core.chat_send(&text, None, None).unwrap();
    let to_manager = t.inbox_bodies("manager");
    let last = to_manager.last().unwrap();
    assert!(last.contains("extra_dirs"), "{last}");
    assert!(
        last.contains(&format!("- {b}")) && last.contains(&format!("- {c}")),
        "{last}"
    );
    assert!(!last.contains("- /no/such") && !last.contains("- /\n"));
    // 見せたものとして記録されるので、manager が付けて頼むと承認なしで起動する
    let mut m = t.start_req("worker-1", None);
    if let Some(Request::StartWorker { extra_dirs, .. }) = &mut m.request {
        *extra_dirs = vec![b.clone(), c.clone()];
    }
    t.send("manager", m);
    t.core.tick();
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|x| x.starts_with("start ") && x.contains("worker-1"))
    );
    // データディレクトリに重なるものは見せず、チャットで知らせる（発言は届ける）
    t.core
        .chat_send(&format!("{data} を見て"), None, None)
        .unwrap();
    let chat = t.core.overview().unwrap().chat;
    assert!(
        chat.iter()
            .any(|x| x.from == APP_NAME && x.text.contains("データディレクトリ"))
    );
}

#[test]
fn dirs_in_text_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    fs::create_dir_all(&a).unwrap();
    let a = a.display().to_string();
    assert_eq!(super::dirs_in_text(&format!("{a}にある")), vec![a.clone()]);
    assert_eq!(
        super::dirs_in_text(&format!("「{a}」と`{a}`")),
        vec![a.clone()]
    );
    assert!(super::dirs_in_text(r"\\server\share と D:\ と x/y").is_empty());
    assert_eq!(
        super::unc_share(r"\\srv\share\会議\a").as_deref(),
        Some(r"\\srv\share")
    );
    assert_eq!(super::unc_share(r"\\srv"), None);
}

#[test]
fn network_folder_can_be_shared_as_extra() {
    let t = setup("");
    // ネットワーク上だからという理由では断らない（koya v0.17.0 から -v でつなげる）。無いフォルダーは「ありません」
    let e = t
        .core
        .paths
        .check_shareable(r"\\server\share\会議")
        .unwrap_err();
    assert!(format!("{e:#}").contains("ありません"), "{e:#}");
    assert!(!format!("{e:#}").contains("ネットワーク上"), "{e:#}");
}

#[test]
fn archive_done_cards() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let a = t.core.create_card("a", "").unwrap();
    let b = t.core.create_card("b", "").unwrap();
    let c = t.core.create_card("c", "").unwrap();
    // 完了にすると、そのままアーカイブに入る
    t.core.move_card(a, Column::Done).unwrap();
    let ids: Vec<i64> = t
        .core
        .overview()
        .unwrap()
        .cards
        .iter()
        .map(|x| x.id)
        .collect();
    assert_eq!(ids, vec![b, c]);
    // 完了でないカードはアーカイブしない。空なら完了のカードをすべて（前の版で完了のまま残ったもの）
    assert_eq!(t.core.archive_cards(&[b]).unwrap(), 0);
    assert_eq!(t.core.archive_cards(&[]).unwrap(), 0);
    let ids: Vec<i64> = t
        .core
        .overview()
        .unwrap()
        .cards
        .iter()
        .map(|x| x.id)
        .collect();
    assert_eq!(ids, vec![b, c]);
    assert_eq!(t.core.archived_cards().unwrap().len(), 1);
    // かんばんの列は、作業中・あなた待ち・確認だけ
    let cols: Vec<Column> = t
        .core
        .overview()
        .unwrap()
        .columns
        .iter()
        .map(|x| x.id)
        .collect();
    assert_eq!(
        cols,
        vec![Column::Working, Column::WaitingYou, Column::Review]
    );
    // manager はアーカイブしたカードを動かせない
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::CardUpdate {
                card: a,
                column: Some(Column::Working),
                assignee: None,
                note: None,
            },
        ),
    );
    t.core.tick();
    assert!(
        t.core
            .archived_cards()
            .unwrap()
            .iter()
            .any(|x| x.card.id == a && x.card.column == Column::Done)
    );
    // 戻すと、完了の列は無いので「確認」に出る
    t.core.unarchive_card(a).unwrap();
    assert!(
        t.core
            .overview()
            .unwrap()
            .cards
            .iter()
            .any(|x| x.id == a && x.column == Column::Review)
    );
    assert!(t.core.unarchive_card(a).is_err());
}

#[test]
fn profile_change_needs_approval() {
    let t = setup("");
    let path = t._dir.path().join("koya-profiles/banto-dev/Dockerfile");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "FROM localhost/koya/claude\nLABEL banto.profile=\"banto-dev\"\n",
    )
    .unwrap();
    t.core.start_manager().unwrap();
    // manager は今の中身をかんばんの写しで読める
    let board = fs::read_to_string(t.sbox("manager").board_path()).unwrap();
    assert!(board.contains("FROM localhost/koya/claude"));
    let req = |profile: &str, text: &str| {
        Message::request(
            "manager",
            Request::ChangeProfile {
                profile: profile.into(),
                dockerfile: text.into(),
                reason: Some("Python が要る".into()),
            },
        )
    };
    let new = "FROM localhost/koya/claude\nRUN dnf install -y python3\nLABEL banto.profile=\"banto-dev\"\n";
    t.send("manager", req("banto-dev", new));
    t.core.tick();
    // 承認されるまで書き換わらない。チャットに差分が出る
    assert!(!fs::read_to_string(&path).unwrap().contains("python3"));
    let ov = t.core.overview().unwrap();
    assert!(
        ov.chat
            .iter()
            .any(|c| c.text.contains("+ RUN dnf install -y python3")
                && c.text.contains("  FROM localhost/koya/claude"))
    );
    let a = ov.approvals.iter().find(|a| a.card.is_none()).unwrap();
    t.core.approve(a.id).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), new);
    // 却下すれば変わらない
    t.send(
        "manager",
        req("banto-dev", "FROM localhost/koya/claude\nRUN echo x\n"),
    );
    t.core.tick();
    let a = t
        .core
        .overview()
        .unwrap()
        .approvals
        .into_iter()
        .find(|a| a.card.is_none())
        .unwrap();
    t.core.reject(a.id, "要らない").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), new);
    // 形のおかしい依頼は、承認待ちにもならない
    for (p, text) in [
        ("banto-manager", new),
        ("banto-unknown", new),
        ("banto-dev", "FROM fedora\n"),
        ("banto-dev", "# x\nRUN true\nFROM localhost/koya/claude\n"),
        // 最後の段（できあがるイメージ）が koya/claude でない
        (
            "banto-dev",
            "FROM localhost/koya/claude AS base\nFROM fedora\nCOPY --from=base / /\n",
        ),
        ("banto-dev", new),
    ] {
        t.send("manager", req(p, text));
        t.core.tick();
        assert!(
            t.core
                .overview()
                .unwrap()
                .approvals
                .iter()
                .all(|a| a.card.is_some()),
            "{p}"
        );
    }
}

#[test]
fn line_diff_marks_changes() {
    let d = super::line_diff("a\nb\nc", "a\nx\nc\nd");
    assert_eq!(d, "  a\n+ x\n- b\n  c\n+ d");
}

#[test]
fn models_for_manager_and_workers() {
    let t = setup("");
    // 作業種別の既定のモデルと、manager のモデル
    let mut r = Rules::load(&t.core.paths.rules()).unwrap();
    r.workers[0].model = Some("sonnet".into());
    r.manager.model = Some("opus".into());
    fs::write(t.core.paths.rules(), r.to_text()).unwrap();
    t.core.start_manager().unwrap();
    let start = |name: &str| {
        t.fake
            .calls()
            .into_iter()
            .rfind(|c| c.starts_with("start c-banto-") && c.contains(&format!(" {name} ")))
            .unwrap()
    };
    assert!(start("manager").contains("--model opus"));
    // 指定が無ければ作業種別の既定
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    assert!(start("worker-1").contains("--model sonnet"));
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("モデル: sonnet"))
    );
    t.core.stop_session("worker-1").unwrap();
    // 指定すればそれ
    let mut m = t.start_req("worker-2", None);
    if let Some(Request::StartWorker { model, .. }) = m.request.as_mut() {
        *model = Some("haiku".into());
    }
    t.send("manager", m);
    t.core.tick();
    assert!(start("worker-2").contains("--model haiku"));
    assert!(!start("worker-2").contains("sonnet"));
    // 使えない文字のモデルは起動しない
    t.core.stop_session("worker-2").unwrap();
    let mut m = t.start_req("worker-3", None);
    if let Some(Request::StartWorker { model, .. }) = m.request.as_mut() {
        *model = Some("x; rm -rf /".into());
    }
    t.send("manager", m);
    t.core.tick();
    assert!(!t.fake.calls().iter().any(|c| c.contains(" worker-3 ")));
    // manager のモデルを変えると、動いている manager にはその場で /model を送る
    t.core.set_manager_model(Some("sonnet".into())).unwrap();
    assert!(
        t.fake
            .sent()
            .iter()
            .any(|c| c == "send manager /model sonnet")
    );
    assert_eq!(
        Rules::load(&t.core.paths.rules())
            .unwrap()
            .manager
            .model
            .as_deref(),
        Some("sonnet")
    );
    assert!(t.core.set_manager_model(Some("a b".into())).is_err());
}

#[test]
fn extra_dirs_shared_in_chat() {
    let t = setup("");
    let b = t._dir.path().join("b");
    let c = t._dir.path().join("c");
    fs::create_dir_all(&b).unwrap();
    fs::create_dir_all(&c).unwrap();
    let (b, c) = (b.display().to_string(), c.display().to_string());
    // チャットで B を見せる
    t.core
        .chat_send(&format!("A を直して。{b} も参考に"), None, None)
        .unwrap();
    let to_manager = t.inbox_bodies("manager");
    assert!(
        to_manager
            .iter()
            .any(|x| x.contains("extra_dirs") && x.contains(&b))
    );
    let chat = t.core.overview().unwrap().chat;
    assert!(chat.iter().any(|x| x.from == MASTER
        && x.text.contains("見せるフォルダー")
        && !x.text.contains("extra_dirs")));
    let board = fs::read_to_string(t.sbox("manager").board_path()).unwrap();
    assert!(board.contains("shared_dirs"));
    // manager が B を付けて起動を頼むと、専用のコンテナで、A は読み書き、B は読むだけ
    let with = |name: &str, dirs: Vec<String>| {
        let mut m = t.start_req(name, None);
        if let Some(Request::StartWorker { extra_dirs, .. }) = m.request.as_mut() {
            *extra_dirs = dirs;
        }
        m
    };
    t.send("manager", with("worker-1", vec![b.clone()]));
    t.core.tick();
    let calls = t.fake.calls();
    let mounts = calls
        .iter()
        .find(|x| x.starts_with("mounts banto-dev"))
        .expect("専用のコンテナ");
    assert!(mounts.contains(&format!("{}>{}", t.workdir, t.workdir)));
    assert!(mounts.contains(&format!("{b}>{b}:ro")));
    assert!(mounts.contains(" at ") && mounts.contains("spaces"));
    assert!(
        calls
            .iter()
            .any(|x| x == &format!("cwd worker-1 {}", t.workdir))
    );
    assert!(calls.iter().any(
        |x| x.starts_with("exec c-banto-dev /banto-bin/banto-agent prepare ")
            && x.ends_with(&t.workdir)
    ));
    // ワーカーへの最初の指示に、見られるフォルダーが書き足される
    assert!(
        t.inbox_bodies("worker-1")
            .iter()
            .any(|x| x.contains(&b) && x.contains("読むだけ"))
    );
    // 止めると専用のコンテナとフォルダーを片付ける
    let space = t
        .core
        .inner
        .lock()
        .unwrap()
        .0
        .session("worker-1")
        .unwrap()
        .unwrap()
        .space
        .unwrap();
    assert!(Path::new(&space).is_dir());
    t.core.stop_session("worker-1").unwrap();
    assert!(t.fake.calls().iter().any(|x| x == "rm banto-dev"));
    assert!(!Path::new(&space).exists());
    // チャットで見せていない C は、主人の判断に回る
    t.send("manager", with("worker-2", vec![c.clone()]));
    t.core.tick();
    let ov = t.core.overview().unwrap();
    assert!(
        ov.approvals
            .iter()
            .any(|a| a.reason.contains("主人がチャットで見せたものではない"))
    );
    assert!(!t.fake.calls().iter().any(|x| x.contains(" worker-2 ")));
}

#[test]
fn common_instructions_and_self_improving_memory() {
    let t = setup("");
    // 作業種別に名前を付け、共通の指示と覚え書きを置く
    let mut r = Rules::load(&t.core.paths.rules()).unwrap();
    r.workers[0].name = Some("開発".into());
    fs::write(t.core.paths.rules(), r.to_text()).unwrap();
    fs::write(t.core.paths.common(), "日本語で答える").unwrap();
    fs::create_dir_all(t.core.paths.memory_dir()).unwrap();
    fs::write(t.core.paths.memory("開発"), "- テストは make test\n").unwrap();
    t.core.start_manager().unwrap();
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    // ワーカーには、共通の指示と覚え書きを、追加の指示として渡す
    let start = t
        .fake
        .calls()
        .into_iter()
        .rfind(|c| c.contains(" worker-1 "))
        .unwrap();
    assert!(start.contains("--append-system-prompt-file /banto/worker-1/prompt.md"));
    let prompt = fs::read_to_string(t.sbox("worker-1").root().join("prompt.md")).unwrap();
    assert!(prompt.contains("日本語で答える"));
    assert!(prompt.contains("- テストは make test"));
    assert!(prompt.contains("作業種別「開発」"));
    assert!(prompt.contains("/banto/worker-1/memory.md"));
    // 特定の案件だけの知見は書かせない。小さいうちは整理を頼まない
    assert!(prompt.contains("特定の案件・リポジトリ・資料・サービスだけに効く知見"));
    assert!(!prompt.contains("整理してください"));
    // ワーカーが覚え書きを書き足して終わると、取り込み、前の版を残し、チャットに差分を出す
    fs::write(
        t.sbox("worker-1").root().join("memory.md"),
        "- テストは make test\n- lint は make lint\n",
    )
    .unwrap();
    t.core.stop_session("worker-1").unwrap();
    assert_eq!(
        fs::read_to_string(t.core.paths.memory("開発")).unwrap(),
        "- テストは make test\n- lint は make lint\n"
    );
    assert_eq!(
        fs::read_dir(t.core.paths.memory_dir().join("history"))
            .unwrap()
            .count(),
        1
    );
    assert!(
        t.core
            .overview()
            .unwrap()
            .chat
            .iter()
            .any(|c| c.text.contains("覚え書きを更新しました")
                && c.text.contains("+ - lint は make lint"))
    );
    // 同じ種別の2人が同時に書き足したら、後の人は足した行だけを後ろに足す
    t.send("manager", t.start_req("worker-2", None));
    t.core.tick();
    t.core.stop_session("worker-2").unwrap(); // 何も変えなければ取り込まない
    assert_eq!(
        fs::read_dir(t.core.paths.memory_dir().join("history"))
            .unwrap()
            .count(),
        1
    );
    let mut r = Rules::load(&t.core.paths.rules()).unwrap();
    r.limits.max_workers = 2;
    fs::write(t.core.paths.rules(), r.to_text()).unwrap();
    t.send("manager", t.start_req("worker-3", None));
    t.send("manager", t.start_req("worker-4", None));
    t.core.tick();
    let base = "- テストは make test\n- lint は make lint\n";
    fs::write(
        t.sbox("worker-3").root().join("memory.md"),
        format!("{base}- A の手順\n"),
    )
    .unwrap();
    fs::write(
        t.sbox("worker-4").root().join("memory.md"),
        format!("{base}- B の手順\n"),
    )
    .unwrap();
    t.core.stop_session("worker-3").unwrap();
    t.core.stop_session("worker-4").unwrap();
    let m = fs::read_to_string(t.core.paths.memory("開発")).unwrap();
    assert!(m.contains("- A の手順") && m.contains("- B の手順"), "{m}");
    // 大きすぎる覚え書きは取り込まない
    t.send("manager", t.start_req("worker-5", None));
    t.core.tick();
    fs::write(
        t.sbox("worker-5").root().join("memory.md"),
        "x".repeat(40 * 1024),
    )
    .unwrap();
    t.core.stop_session("worker-5").unwrap();
    assert_eq!(fs::read_to_string(t.core.paths.memory("開発")).unwrap(), m);
    // 設定から読める・直せる
    let v = t.core.setup().unwrap();
    assert_eq!(v.common, "日本語で答える");
    assert_eq!(v.work_types[0].memory.as_deref(), Some(m.as_str()));
}

#[test]
fn worker_container_prepared_in_attachable_terminal() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let card = t.core.create_card("会議資料を確認", "").unwrap();
    *t.fake.need_prep.lock().unwrap() = true;
    t.send("manager", t.start_req("worker-1", Some(card)));
    t.core.tick();
    // 準備を始め、まだ Claude Code は起動しない
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("prepare banto-dev"))
    );
    assert!(
        !t.fake
            .calls()
            .iter()
            .any(|c| c.contains(" worker-1 ") && c.starts_with("start "))
    );
    let view = |t: &T| {
        t.core
            .overview()
            .unwrap()
            .sessions
            .into_iter()
            .find(|s| s.name == "worker-1")
    };
    assert_eq!(view(&t).unwrap().preparing.as_deref(), Some("running"));
    let col = |t: &T| {
        t.core
            .overview()
            .unwrap()
            .cards
            .into_iter()
            .find(|c| c.id == card)
            .unwrap()
            .column
    };
    assert_eq!(col(&t), Column::Arranging);
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("worker-1 のコンテナを準備しています"))
    );
    // 準備の途中で入力を求められたら、人を呼ぶ
    let prep = t.fake.prep.lock().unwrap().clone().unwrap();
    prep.out
        .lock()
        .unwrap()
        .extend_from_slice("koya: CIFS でつなぎます\r\nEXAMPLE\\x のパスワード: ".as_bytes());
    *prep.idle.lock().unwrap() = std::time::Duration::from_secs(5);
    let rep = t.core.tick();
    assert!(
        rep.alerts
            .iter()
            .any(|a| a.title.contains("入力を待っています"))
    );
    assert_eq!(view(&t).unwrap().preparing.as_deref(), Some("waiting"));
    assert_eq!(col(&t), Column::WaitingYou);
    assert!(
        t.core
            .overview()
            .unwrap()
            .chat
            .iter()
            .any(|c| c.text.contains("「画面」から答えてください")
                && c.text.contains("のパスワード:"))
    );
    // 「画面」からつないで答えられる
    let p = t.core.prep_of("worker-1").expect("準備の端末");
    p.write(b"secret\r").unwrap();
    assert_eq!(&*prep.input.lock().unwrap(), b"secret\r");
    // 動き出したら、あなた待ちを外す
    prep.out
        .lock()
        .unwrap()
        .extend_from_slice(b"\r\nmounted\r\n");
    *prep.idle.lock().unwrap() = std::time::Duration::from_millis(100);
    t.core.tick();
    assert_eq!(view(&t).unwrap().preparing.as_deref(), Some("running"));
    assert_eq!(col(&t), Column::Arranging);
    // 準備が終わったら、そのまま起動して、最初の指示を置く
    *prep.exit.lock().unwrap() = Some(true);
    t.core.tick();
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("start c-banto-dev worker-1"))
    );
    assert!(view(&t).unwrap().preparing.is_none());
    assert_eq!(
        t.inbox_bodies("worker-1"),
        vec!["README を直して".to_string()]
    );
    assert_eq!(col(&t), Column::Working);
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("worker-1 を起動しました"))
    );
    assert!(t.core.prep_of("worker-1").is_none());
}

#[test]
fn failed_or_stopped_preparation() {
    let t = setup("");
    t.core.start_manager().unwrap();
    *t.fake.need_prep.lock().unwrap() = true;
    // 失敗したら知らせる
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    let prep = t.fake.prep.lock().unwrap().clone().unwrap();
    prep.out
        .lock()
        .unwrap()
        .extend_from_slice(b"Error: mount error(13): Permission denied\n");
    *prep.exit.lock().unwrap() = Some(false);
    let rep = t.core.tick();
    assert!(
        rep.alerts
            .iter()
            .any(|a| a.title.contains("worker-1 を起動できませんでした"))
    );
    assert!(
        t.core
            .overview()
            .unwrap()
            .chat
            .iter()
            .any(|c| c.text.contains("Permission denied"))
    );
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("worker-1 を起動できませんでした"))
    );
    assert!(
        t.core
            .overview()
            .unwrap()
            .sessions
            .iter()
            .all(|s| s.name != "worker-1")
    );
    // 準備中に止めると、準備を終わらせる
    t.send("manager", t.start_req("worker-2", None));
    t.core.tick();
    let prep = t.fake.prep.lock().unwrap().clone().unwrap();
    t.core.stop_session("worker-2").unwrap();
    assert!(*prep.killed.lock().unwrap());
    assert!(
        t.core
            .overview()
            .unwrap()
            .sessions
            .iter()
            .all(|s| s.name != "worker-2")
    );
    // 同じ名前で二重には起動しない（準備中も数える）
    t.send("manager", t.start_req("worker-3", None));
    t.core.tick();
    assert!(
        t.core
            .overview()
            .unwrap()
            .sessions
            .iter()
            .any(|s| s.name == "worker-3")
    );
}

#[test]
fn manager_prepared_and_chat_waits() {
    let t = setup("");
    fs::write(t.core.paths.token(), "tok\n").unwrap();
    *t.fake.need_prep.lock().unwrap() = true;
    // 話しかけると manager の準備を始め、言葉は受け取り箱に置いておく
    t.core.chat_send("おはよう", None, None).unwrap();
    assert!(t.inbox_bodies("manager").iter().any(|b| b == "おはよう"));
    assert!(
        t.core
            .overview()
            .unwrap()
            .chat
            .iter()
            .any(|c| c.text == "manager のコンテナを準備しています")
    );
    // 準備中に起動し直しても、二重に準備しない
    assert!(!t.core.ensure_manager().unwrap());
    let prep = t.fake.prep.lock().unwrap().clone().unwrap();
    *prep.exit.lock().unwrap() = Some(true);
    t.core.tick();
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("start c-banto-manager manager"))
    );
    assert!(
        t.core
            .overview()
            .unwrap()
            .chat
            .iter()
            .any(|c| c.text == "manager を起動しました")
    );
}

#[test]
fn delete_card_any_column() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let c = t.core.create_card("会議資料", "").unwrap();
    t.core.move_card(c, Column::WaitingYou).unwrap();
    t.core.delete_card(c).unwrap();
    assert!(t.core.overview().unwrap().cards.is_empty());
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("カード #1「会議資料」を削除しました"))
    );
    // manager は消したカードを動かせない
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::CardUpdate {
                card: c,
                column: Some(Column::Working),
                assignee: None,
                note: None,
            },
        ),
    );
    t.core.tick();
    assert!(t.core.overview().unwrap().cards.is_empty());
    assert!(t.core.delete_card(c).is_err());
}

#[test]
fn browser_relay_and_handoff() {
    use crate::browser::fake::FakeBrowser;
    use banto_core::browser::{BrowserOp, BrowserReply, BrowserRequest};
    let mut t = setup("");
    let rules = fs::read_to_string(t.core.paths.rules()).unwrap().replace(
        "  - { profile: banto-dev,",
        &format!(
            "  - {{ name: 調べもの, profile: banto-web, workdirs: ['{}'], browser_sites: [example.go.jp] }}\n  - {{ profile: banto-dev,",
            t.workdir
        ),
    );
    fs::write(t.core.paths.rules(), rules).unwrap();
    let fb = Arc::new(FakeBrowser::default());
    t.core.set_browser(fb.clone());
    t.core.start_manager().unwrap();
    let card = t.core.create_card("お知らせを集める", "").unwrap();
    let mut m = t.start_req("worker-1", Some(card));
    if let Some(Request::StartWorker { profile, .. }) = &mut m.request {
        *profile = "banto-web".into();
    }
    t.send("manager", m);
    t.core.tick();
    let sbox = t.sbox("worker-1");
    // 開いてよいサイトのある作業種別のワーカーにだけ、ブラウザーの道具を渡す
    let mcp = fs::read_to_string(sbox.root().join("mcp.json")).unwrap();
    assert!(mcp.contains("BANTO_BROWSER"), "{mcp}");
    let ask = |id: &str, op: BrowserOp| -> BrowserReply {
        sbox.put_browser_request(&BrowserRequest { id: id.into(), op })
            .unwrap();
        for _ in 0..200 {
            t.core.tick();
            if let Some(r) = sbox.take_browser_reply(id).unwrap() {
                return r;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("返事が来ない");
    };
    let r = ask(
        "01",
        BrowserOp::Open {
            url: "https://www.example.go.jp/news".into(),
        },
    );
    assert!(r.ok, "{}", r.text);
    assert_eq!(fb.ops.lock().unwrap()[0].0, "worker-1");
    let r = ask("02", BrowserOp::Screenshot);
    assert!(
        r.text.contains("/banto/worker-1/browser/shot-02.png"),
        "{}",
        r.text
    );
    assert!(sbox.screenshot_path("02").is_file());
    // 人に任せると、カードは「あなた待ち」になり、チャットに出て、Chrome が前に出る
    let r = ask(
        "03",
        BrowserOp::Handoff {
            reason: "ログインしてください".into(),
        },
    );
    assert!(r.ok);
    let ov = t.core.overview().unwrap();
    assert_eq!(ov.browser_waits.len(), 1);
    assert_eq!(ov.browser_waits[0].reason, "ログインしてください");
    assert_eq!(
        ov.cards.iter().find(|c| c.id == card).unwrap().column,
        Column::WaitingYou
    );
    assert!(
        ov.chat
            .iter()
            .any(|c| c.text.contains("ブラウザーでの操作を頼んでいます"))
    );
    for _ in 0..100 {
        if !fb.fronts.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(fb.fronts.lock().unwrap().as_slice(), ["worker-1"]);
    // 待っている間は操作しない
    let r = ask("04", BrowserOp::Snapshot);
    assert!(!r.ok && r.text.contains("待っています"), "{}", r.text);
    // 人が済ませたら、ワーカーに知らせて、カードを作業中に戻す
    t.core.browser_done("worker-1").unwrap();
    assert!(t.core.browser_done("worker-1").is_err());
    let ov = t.core.overview().unwrap();
    assert!(ov.browser_waits.is_empty());
    assert_eq!(
        ov.cards.iter().find(|c| c.id == card).unwrap().column,
        Column::Working
    );
    assert!(
        t.inbox_bodies("worker-1")
            .iter()
            .any(|b| b.contains("済ませました"))
    );
    assert!(ask("05", BrowserOp::Snapshot).ok);
    // 記録には操作が残る（入力した文字は残さない）
    let r = ask(
        "06",
        BrowserOp::Type {
            reference: 1,
            text: "ひみつの検索語".into(),
            submit: false,
        },
    );
    assert!(r.ok);
    let log: Vec<String> = t
        .core
        .overview()
        .unwrap()
        .log
        .iter()
        .map(|l| l.text.clone())
        .collect();
    assert!(
        log.iter()
            .any(|l| l.contains("worker-1 がブラウザーで https://www.example.go.jp/news を開く"))
    );
    assert!(log.iter().any(|l| l.contains("7 文字を入れる")));
    assert!(!log.iter().any(|l| l.contains("ひみつ")));
    // 終わったらタブを閉じる
    t.set_state("worker-1", State::Ended);
    t.core.tick();
    for _ in 0..100 {
        if !fb.closed.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(fb.closed.lock().unwrap().as_slice(), ["worker-1"]);
}

#[test]
fn browser_not_given_without_sites() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    let sbox = t.sbox("worker-1");
    let mcp = fs::read_to_string(sbox.root().join("mcp.json")).unwrap();
    assert!(!mcp.contains("BANTO_BROWSER"));
    // 道具を使えないワーカーが依頼を置いても、断る
    sbox.put_browser_request(&banto_core::browser::BrowserRequest {
        id: "01".into(),
        op: banto_core::browser::BrowserOp::Snapshot,
    })
    .unwrap();
    t.core.tick();
    let r = sbox.take_browser_reply("01").unwrap().unwrap();
    assert!(!r.ok && r.text.contains("使えません"));
}

#[test]
fn browser_sites_in_settings() {
    let t = setup("");
    let mut v = t.core.setup().unwrap();
    v.work_types[0].name = "調べもの".into();
    v.work_types[0].browser_sites = vec![
        "https://Example.go.jp/news".into(),
        "example.go.jp".into(),
        "".into(),
    ];
    let input = SetupInput {
        work_types: v.work_types.clone(),
        token: None,
        watches: None,
        patrol: None,
        max_workers: None,
        common: None,
        manager_model: None,
    };
    t.core.save_setup(input).unwrap();
    let v = t.core.setup().unwrap();
    assert_eq!(
        v.work_types[0].browser_sites,
        vec!["example.go.jp".to_string()]
    );
    let text = fs::read_to_string(t.core.paths.rules()).unwrap();
    assert!(text.contains("browser_sites:"), "{text}");
    // 広すぎるものは断る
    let mut bad = v.work_types.clone();
    bad[0].browser_sites = vec!["jp".into()];
    assert!(
        t.core
            .save_setup(SetupInput {
                work_types: bad,
                token: None,
                watches: None,
                patrol: None,
                max_workers: None,
                common: None,
                manager_model: None,
            })
            .is_err()
    );
}

#[test]
fn network_folder_can_be_workdir_and_extra() {
    let t = setup("");
    // 作業ディレクトリでも追加でも、ネットワーク上だからという理由では断らない（無ければ「ありません」）
    for e in [
        t.core.paths.check_workdir(r"\\server\share\会議").unwrap_err(),
        t.core.paths.check_shareable(r"\\server\share\会議").unwrap_err(),
    ] {
        assert!(format!("{e:#}").contains("ありません"), "{e:#}");
    }
}

#[test]
fn re_register_work_type_keeps_browser_sites() {
    let t = setup("");
    let docs = t._dir.path().join("docs");
    let more = t._dir.path().join("more");
    fs::create_dir_all(&docs).unwrap();
    fs::create_dir_all(&more).unwrap();
    let (docs, more) = (docs.display().to_string(), more.display().to_string());
    let mut v = t.core.setup().unwrap();
    v.work_types.push(WorkType {
        name: "資料作成".into(),
        profile: "banto-docs".into(),
        workdirs: vec![docs.clone()],
        skip_permissions: true,
        model: None,
        memory: None,
        browser_sites: vec!["example.go.jp".into()],
        host_exec: false,
    });
    t.core
        .save_setup(SetupInput {
            work_types: v.work_types,
            token: None,
            watches: None,
            patrol: None,
            max_workers: None,
            common: None,
            manager_model: None,
        })
        .unwrap();
    // manager が作業ディレクトリを足して登録し直す（承認を経る）
    t.core.start_manager().unwrap();
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::AddWorkType {
                name: "資料作成".into(),
                profile: "banto-docs".into(),
                workdirs: vec![docs.clone(), more.clone()],
                skip_permissions: true,
                reason: None,
                model: None,
            },
        ),
    );
    t.core.tick();
    let a = t.core.overview().unwrap().approvals[0].id;
    t.core.approve(a).unwrap();
    let r = Rules::load(&t.core.paths.rules()).unwrap();
    let w = r
        .workers
        .iter()
        .find(|w| w.name.as_deref() == Some("資料作成"))
        .unwrap();
    assert_eq!(w.workdirs, vec![docs, more]);
    assert_eq!(w.browser_sites, vec!["example.go.jp".to_string()]);
    assert_eq!(
        r.workers
            .iter()
            .filter(|w| w.name.as_deref() == Some("資料作成"))
            .count(),
        1
    );
}

#[test]
fn running_manager_gets_new_prompt() {
    let t = setup("");
    fs::write(t.core.paths.token(), "tok\n").unwrap();
    assert!(t.core.ensure_manager().unwrap());
    let sbox = t.sbox("manager");
    let prompt = sbox.root().join("prompt.md");
    // 同じ版なら何も届けない
    assert!(!t.core.ensure_manager().unwrap());
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .all(|b| !b.contains("新しい指示文"))
    );
    // 古い版の banto で起動した manager が動き続けている
    fs::write(&prompt, "古い指示文").unwrap();
    assert!(!t.core.ensure_manager().unwrap());
    let bodies = t.inbox_bodies("manager");
    let n = bodies.iter().filter(|b| b.contains("新しい指示文")).count();
    assert_eq!(n, 1);
    assert!(bodies.iter().any(|b| b.contains(super::MANAGER_PROMPT)));
    assert_eq!(fs::read_to_string(&prompt).unwrap(), super::MANAGER_PROMPT);
    // 2回は届けない
    assert!(!t.core.ensure_manager().unwrap());
    assert_eq!(
        t.inbox_bodies("manager")
            .iter()
            .filter(|b| b.contains("新しい指示文"))
            .count(),
        1
    );
    // 終了と記録していたが動いていた manager でも届ける
    fs::write(&prompt, "古い指示文").unwrap();
    t.fake.sessions.lock().unwrap().remove("manager");
    for _ in 0..LIVENESS_EVERY * 2 {
        t.core.tick();
    }
    t.fake.sessions.lock().unwrap().insert("manager".into());
    assert!(!t.core.ensure_manager().unwrap());
    assert_eq!(fs::read_to_string(&prompt).unwrap(), super::MANAGER_PROMPT);
}

#[test]
fn settings_change_from_chat_needs_approval() {
    let t = setup("");
    let docs = t._dir.path().join("docs");
    let repo = t._dir.path().join("repo");
    fs::create_dir_all(&docs).unwrap();
    fs::create_dir_all(&repo).unwrap();
    let (docs, repo) = (docs.display().to_string(), repo.display().to_string());
    let mut v = t.core.setup().unwrap();
    for (name, dir) in [("会議資料", &docs), ("会議資料自動化", &repo)] {
        v.work_types.push(WorkType {
            name: name.into(),
            profile: "banto-docs".into(),
            workdirs: vec![dir.clone()],
            skip_permissions: true,
            model: None,
            memory: Some(format!("{name} の覚え書き\n")),
            browser_sites: vec![],
            host_exec: false,
        });
    }
    t.core
        .save_setup(SetupInput {
            work_types: v.work_types,
            token: Some("tok".into()),
            watches: None,
            patrol: None,
            max_workers: None,
            common: None,
            manager_model: None,
        })
        .unwrap();
    t.core.start_manager().unwrap();
    // 統合・サイトの追加・名前の変更・削除・共通の指示・上限を、1つの依頼で
    let req = Request::ChangeSettings {
        work_types: vec![banto_core::WorkTypePatch {
            name: "会議資料".into(),
            new_name: Some("課内会議資料".into()),
            workdirs: Some(vec![docs.clone(), repo.clone()]),
            browser_sites: Some(vec!["https://helpdesk.example.go.jp/hc/ja".into()]),
            ..Default::default()
        }],
        remove_work_types: vec!["会議資料自動化".into()],
        common: Some("日本語で書く\n".into()),
        manager_model: None,
        max_workers: Some(2),
        max_starts_per_day: None,
        patrol_minutes: Some(0),
        patrol_days: Some(vec!["fri".into(), "mon".into(), "tue".into(), "wed".into(), "thu".into()]),
        patrol_hours: Some("9:00-18:00".into()),
        watches: None,
        reason: Some("1つにまとめる".into()),
    };
    t.send("manager", Message::request("manager", req.clone()));
    t.core.tick();
    // 承認されるまで変わらない
    let before = t.core.setup().unwrap();
    assert_eq!(before.work_types.len(), 3);
    let ov = t.core.overview().unwrap();
    let msg = ov
        .chat
        .iter()
        .find(|c| c.text.contains("設定の変更を求めています"))
        .expect("チャットに出る");
    for x in [
        "作業種別「会議資料」の名前: 会議資料 → 課内会議資料",
        "作業種別「会議資料」の作業ディレクトリに足す: ",
        "作業種別「会議資料」のブラウザーで開いてよいサイトに足す: helpdesk.example.go.jp",
        "作業種別「会議資料自動化」を消す",
        "共通の指示",
        "同時に動かすワーカーの上限: 1 → 2",
        "見回りの間隔（分。0 で止める）: 0 → 0",
        "見回りする曜日・時間帯: 毎日の一日中 → 月・火・水・木・金の 09:00-18:00",
    ] {
        if x.contains("0 → 0") {
            assert!(!msg.text.contains(x), "変わらないものは出さない");
        } else {
            assert!(msg.text.contains(x), "{x}\n{}", msg.text);
        }
    }
    let a = ov.approvals.iter().find(|a| a.card.is_none()).unwrap().id;
    t.core.approve(a).unwrap();
    let after = t.core.setup().unwrap();
    let names: Vec<&str> = after.work_types.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, vec!["banto-dev", "課内会議資料"]);
    let w = &after.work_types[1];
    assert_eq!(w.workdirs, vec![docs.clone(), repo.clone()]);
    assert_eq!(w.browser_sites, vec!["helpdesk.example.go.jp".to_string()]);
    // 名前を変えても覚え書きは引き継ぐ
    assert_eq!(w.memory.as_deref(), Some("会議資料 の覚え書き\n"));
    assert_eq!(after.common, "日本語で書く\n");
    let r = Rules::load(&t.core.paths.rules()).unwrap();
    assert_eq!(r.limits.max_workers, 2);
    assert_eq!(r.patrol_days, vec!["mon", "tue", "wed", "thu", "fri"]);
    assert_eq!(r.patrol_hours.as_deref(), Some("09:00-18:00"));
    assert_eq!(after.patrol.hours.as_deref(), Some("09:00-18:00"));
    // トークンはそのまま
    assert_eq!(t.core.paths.read_token().unwrap().as_deref(), Some("tok"));
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("承認され、実行しました: 設定の変更"))
    );
    // 同じ依頼をもう一度出しても、変わるところが無ければ断る（承認待ちにしない）
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::ChangeSettings {
                work_types: vec![],
                remove_work_types: vec![],
                common: Some("日本語で書く\n".into()),
                manager_model: None,
                max_workers: None,
                max_starts_per_day: None,
                patrol_minutes: None,
                patrol_days: None,
                patrol_hours: None,
                watches: None,
                reason: None,
            },
        ),
    );
    t.core.tick();
    assert!(t.core.overview().unwrap().approvals.is_empty());
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("変わるところがありません"))
    );
    // 広すぎるサイトや、無い作業種別の削除は、依頼の時点で断る
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::ChangeSettings {
                work_types: vec![banto_core::WorkTypePatch {
                    name: "課内会議資料".into(),
                    browser_sites: Some(vec!["jp".into()]),
                    ..Default::default()
                }],
                remove_work_types: vec!["無いもの".into()],
                common: None,
                manager_model: None,
                max_workers: None,
                max_starts_per_day: None,
                patrol_minutes: None,
                patrol_days: None,
                patrol_hours: None,
                watches: None,
                reason: None,
            },
        ),
    );
    t.core.tick();
    assert!(t.core.overview().unwrap().approvals.is_empty());
}

#[test]
fn settings_change_rejected() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::ChangeSettings {
                work_types: vec![],
                remove_work_types: vec![],
                common: Some("新しい指示".into()),
                manager_model: None,
                max_workers: None,
                max_starts_per_day: None,
                patrol_minutes: None,
                patrol_days: None,
                patrol_hours: None,
                watches: None,
                reason: None,
            },
        ),
    );
    t.core.tick();
    let a = t.core.overview().unwrap().approvals[0].id;
    t.core.reject(a, "まだいい").unwrap();
    assert_eq!(t.core.setup().unwrap().common, "");
    assert!(
        t.core
            .overview()
            .unwrap()
            .chat
            .iter()
            .any(|c| c.text.contains("設定の変更を却下しました: まだいい"))
    );
}

#[test]
fn manager_restarts_in_previous_conversation() {
    let t = setup("");
    let starts = || -> Vec<String> {
        t.fake
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("start c-banto-manager manager"))
            .collect()
    };
    let restart = || {
        if t.core
            .overview()
            .unwrap()
            .sessions
            .iter()
            .any(|s| s.name == "manager")
        {
            t.core.stop_session("manager").unwrap();
        }
        t.core.start_manager().unwrap();
    };
    t.core.start_manager().unwrap();
    // 前の会話があれば、その続きで、今の指示文で作り直させて起動する
    *t.fake.last_conversation.lock().unwrap() = Some("0b6c-4f1e-aaaa".into());
    restart();
    let s = starts().pop().unwrap();
    assert!(
        s.contains("--resume 0b6c-4f1e-aaaa --system-prompt-snapshot off 受け取り箱を確認して"),
        "{s}"
    );
    assert!(t.core.overview().unwrap().log.iter().any(|l| {
        l.text
            .contains("前の会話（0b6c-4f1e-aaaa）の続きで起動する")
    }));
    // 古い Claude Code では、指示文の作り直しの指定を付けない（知らない指定で落ちるため）
    *t.fake.claude_version.lock().unwrap() = Some("2.1.200 (Claude Code)".into());
    restart();
    let s = starts().pop().unwrap();
    assert!(
        s.contains("--resume 0b6c-4f1e-aaaa 受け取り箱を確認して"),
        "{s}"
    );
    assert!(!s.contains("--system-prompt-snapshot"));
    // 番号に変な文字があれば、続きにしない
    *t.fake.last_conversation.lock().unwrap() = Some("x; rm -rf /".into());
    restart();
    assert!(!starts().pop().unwrap().contains("--resume"));
    // ワーカーは、いつも新しい会話
    *t.fake.last_conversation.lock().unwrap() = Some("abc".into());
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    let w = t
        .fake
        .calls()
        .into_iter()
        .find(|c| c.starts_with("start ") && c.contains("worker-1"))
        .unwrap();
    assert!(!w.contains("--resume"));
}

#[test]
fn snapshot_flag_versions() {
    assert!(super::snapshot_flag_supported("2.1.332 (Claude Code)"));
    assert!(super::snapshot_flag_supported("2.1.257"));
    assert!(!super::snapshot_flag_supported("2.1.256 (Claude Code)"));
    assert!(super::snapshot_flag_supported("3.0.0"));
    assert!(!super::snapshot_flag_supported("abc"));
}

#[test]
fn chat_per_card() {
    let t = setup("");
    let card = t.core.create_card("資料作成", "").unwrap();
    // カードを開いた画面から書くと、そのカードの話として残り、manager にもカード番号付きで届く
    t.core
        .chat_send("表は横向きにして", Some(card), None)
        .unwrap();
    let inbox = t.sbox("manager").list_inbox().unwrap();
    let m = inbox
        .iter()
        .map(|(_, m)| m)
        .find(|m| m.from == MASTER)
        .unwrap();
    assert_eq!(m.card, Some(card));
    assert!(m.body.as_deref().unwrap().starts_with(&format!(
        "（カード #{card} についての発言）\n表は横向きにして"
    )));
    // 無いカードには書けない
    assert!(t.core.chat_send("x", Some(9999), None).is_err());
    // manager の返事も、カード番号が付いていればそのカードの話。無いカードの番号なら全体の話
    t.send(
        "manager",
        Message::message("manager", MASTER, "worker-1 に伝えました", Some(card)),
    );
    t.send(
        "manager",
        Message::message("manager", MASTER, "番号違い", Some(9999)),
    );
    t.send(
        "manager",
        Message::message("manager", MASTER, "全体の話", None),
    );
    t.core.tick();
    let on: Vec<(String, String)> = t
        .core
        .card_chat(card)
        .unwrap()
        .into_iter()
        .map(|c| (c.from, c.text))
        .collect();
    assert_eq!(
        on,
        vec![
            (MASTER.to_string(), "表は横向きにして".to_string()),
            ("manager".to_string(), "worker-1 に伝えました".to_string()),
        ]
    );
    let ov = t.core.overview().unwrap();
    let card_of = |text: &str| ov.chat.iter().find(|c| c.text == text).unwrap().card;
    assert_eq!(card_of("番号違い"), None);
    assert_eq!(card_of("全体の話"), None);
    assert!(ov.card_ids.contains(&card));
    assert_eq!(t.core.card_get(card).unwrap().title, "資料作成");
    assert!(t.core.card_get(9999).is_err());
}

#[test]
fn manager_question_shows_as_form() {
    let t = setup("");
    t.core.start_manager().unwrap();
    let card = t.core.create_card("資料作成", "").unwrap();
    let q = banto_core::Question {
        text: "表の向きは？".into(),
        options: vec!["縦".into(), "横".into()],
        recommended: Some(1),
        note: None,
    };
    t.send(
        "manager",
        Message::ask("manager", "1点あります", vec![q.clone()], Some(card)),
    );
    t.send(
        "manager",
        Message::message("manager", MASTER, "ふつうの返事", Some(card)),
    );
    t.core.tick();
    let chat = t.core.card_chat(card).unwrap();
    let asked = chat.iter().find(|c| !c.questions.is_empty()).unwrap();
    assert_eq!(asked.questions, vec![q.clone()]);
    // 文としても読める（通知・読み上げ・古い画面のため）
    assert!(asked.text.contains("## 1. 表の向きは？") && asked.text.contains("B: 横（推奨）"));
    assert!(
        chat.iter()
            .find(|c| c.text == "ふつうの返事")
            .unwrap()
            .questions
            .is_empty()
    );
    assert_eq!(t.core.overview().unwrap().chat.iter().filter(|c| !c.questions.is_empty()).count(), 1);
    // 質問が2つ並んでいるとき、1つ目に答えても、2つ目は答えたことにならない（答えは、答えた質問の番号を持つ）
    t.send(
        "manager",
        Message::ask("manager", "もう1点", vec![q.clone()], Some(card)),
    );
    t.core.tick();
    let asks: Vec<i64> = t
        .core
        .card_chat(card)
        .unwrap()
        .iter()
        .filter(|c| !c.questions.is_empty())
        .map(|c| c.id)
        .collect();
    assert_eq!(asks.len(), 2);
    t.core
        .chat_send("質問への回答:\n1. 表の向きは？ → B: 横", Some(card), Some(asks[0]))
        .unwrap();
    let answered: Vec<Option<i64>> = t
        .core
        .card_chat(card)
        .unwrap()
        .iter()
        .filter(|c| c.from == MASTER)
        .map(|c| c.answers)
        .collect();
    assert_eq!(answered, vec![Some(asks[0])]);
}

#[test]
fn host_line_opens_naisen_for_worker() {
    use crate::naisen::fake::FakeLines;
    use banto_core::host::{LineAction, LineReply, LineRequest};
    let mut t = setup("");
    let rules = fs::read_to_string(t.core.paths.rules()).unwrap().replace(
        "  - { profile: banto-dev,",
        &format!(
            "  - {{ name: Windows作業, profile: banto-win, workdirs: ['{}'], host_exec: true }}\n  - {{ profile: banto-dev,",
            t.workdir
        ),
    );
    fs::write(t.core.paths.rules(), rules).unwrap();
    let fl = FakeLines::default();
    // 21 番はほかで使われている
    fl.busy.lock().unwrap().push(21);
    t.core.set_lines(Arc::new(fl.clone()));
    t.core.start_manager().unwrap();
    let card = t.core.create_card("Windows でビルド", "").unwrap();
    let mut m = t.start_req("worker-1", Some(card));
    if let Some(Request::StartWorker { profile, .. }) = &mut m.request {
        *profile = "banto-win".into();
    }
    t.send("manager", m);
    t.core.tick();
    let sbox = t.sbox("worker-1");
    // 作業種別で許したワーカーにだけ、内線の道具を渡す
    let mcp = fs::read_to_string(sbox.root().join("mcp.json")).unwrap();
    assert!(mcp.contains("BANTO_HOST"), "{mcp}");
    let ask = |id: &str, action: LineAction| -> LineReply {
        sbox.put_line_request(&LineRequest {
            id: id.into(),
            action,
        })
        .unwrap();
        t.core.tick();
        sbox.take_line_reply(id).unwrap().expect("返事が来ない")
    };
    let r = ask("01", LineAction::Open);
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("naisen call 22"), "{}", r.text);
    assert_eq!(
        *fl.started.lock().unwrap(),
        vec![(22, PathBuf::from(&t.workdir))]
    );
    // もう開いていれば同じ番号（起動し直さない）
    let r = ask("02", LineAction::Open);
    assert!(r.text.contains("内線 22"));
    assert_eq!(fl.started.lock().unwrap().len(), 1);
    let ov = t.core.overview().unwrap();
    let w = ov.sessions.iter().find(|s| s.name == "worker-1").unwrap();
    assert_eq!(w.host_line, Some(22));
    assert!(
        t.core
            .card_chat(card)
            .unwrap()
            .iter()
            .any(|c| c.text.contains("内線 22（naisen）を開きました"))
    );
    // プロセス ID を覚えておき、次に起動したとき止める
    let pids = fs::read_to_string(t.core.paths.lines_file()).unwrap();
    assert!(pids.contains("1022"), "{pids}");
    // 閉じる
    let r = ask("03", LineAction::Close);
    assert!(r.ok);
    assert_eq!(*fl.stopped.lock().unwrap(), vec![22]);
    // もう一度開いて、ワーカーを止めると閉じる
    assert!(ask("04", LineAction::Open).ok);
    t.core.stop_session("worker-1").unwrap();
    t.core.tick();
    assert_eq!(*fl.stopped.lock().unwrap(), vec![22, 22]);
    // アプリの起動時に、前に起動したまま残っているものを止める
    fs::write(t.core.paths.lines_file(), r#"{"worker-9": 4321}"#).unwrap();
    t.core.close_stale_lines();
    assert_eq!(*fl.killed.lock().unwrap(), vec![4321]);
    assert!(!t.core.paths.lines_file().exists());
}

#[test]
fn host_line_not_given_without_permission() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.send("manager", t.start_req("worker-1", None));
    t.core.tick();
    let sbox = t.sbox("worker-1");
    let mcp = fs::read_to_string(sbox.root().join("mcp.json")).unwrap();
    assert!(!mcp.contains("BANTO_HOST"));
    // 道具を使わずに依頼を置いても、断る
    sbox.put_line_request(&banto_core::host::LineRequest {
        id: "01".into(),
        action: banto_core::host::LineAction::Open,
    })
    .unwrap();
    t.core.tick();
    let r = sbox.take_line_reply("01").unwrap().unwrap();
    assert!(!r.ok);
    assert!(r.text.contains("使えません"));
}

#[test]
fn manager_activity_is_shown() {
    let t = setup("");
    t.core.start_manager().unwrap();
    t.core.tick();
    let sbox = t.sbox("manager");
    // 使っている道具を残すため、PreToolUse の hook も登録する
    let settings = fs::read_to_string(sbox.root().join("settings.json")).unwrap();
    assert!(settings.contains("PreToolUse"), "{settings}");
    sbox.write_status(&Status::now(
        State::Working,
        Some("かんばんを読んでいます".into()),
    ))
    .unwrap();
    assert!(t.core.tick().changed);
    // 状態が同じでも、動きが変われば描き直す
    sbox.write_status(&Status::now(
        State::Working,
        Some("worker-1 にメッセージを送っています".into()),
    ))
    .unwrap();
    assert!(t.core.tick().changed);
    assert!(!t.core.tick().changed);
    let ov = t.core.overview().unwrap();
    let m = ov.sessions.iter().find(|s| s.name == "manager").unwrap();
    assert_eq!(
        m.detail.as_deref(),
        Some("worker-1 にメッセージを送っています")
    );
}

#[test]
fn work_types_share_profile_and_start_by_name() {
    let t = setup("");
    // 2つの作業種別が、共通のプロファイルと同じ作業ディレクトリを使う（内線の許しだけ違う）
    let rules = fs::read_to_string(t.core.paths.rules()).unwrap().replace(
        "  - { profile: banto-dev,",
        &format!(
            "  - {{ name: 資料, profile: banto-worker, workdirs: ['{w}'] }}\n  - {{ name: Windows作業, profile: banto-worker, workdirs: ['{w}'], host_exec: true }}\n  - {{ profile: banto-dev,",
            w = t.workdir
        ),
    );
    fs::write(t.core.paths.rules(), rules).unwrap();
    t.core.start_manager().unwrap();

    // 名前が無いと、どちらの作業種別か決められないので、主人の判断に回る
    let mut m = t.start_req("worker-1", None);
    if let Some(Request::StartWorker { profile, .. }) = &mut m.request {
        *profile = "banto-worker".into();
    }
    t.send("manager", m);
    t.core.tick();
    let ov = t.core.overview().unwrap();
    assert_eq!(ov.approvals.len(), 1);
    assert!(
        ov.approvals[0].reason.contains("資料・Windows作業"),
        "{}",
        ov.approvals[0].reason
    );
    t.core
        .reject(ov.approvals[0].id, "名前で頼み直して")
        .unwrap();

    // 名前で頼めば、その作業種別で起動する（プロファイルは作業種別のもの。依頼のプロファイルは使わない）
    let mut m = t.start_req("worker-2", None);
    if let Some(Request::StartWorker {
        work_type, profile, ..
    }) = &mut m.request
    {
        *work_type = Some("Windows作業".into());
        *profile = String::new();
    }
    t.send("manager", m);
    t.core.tick();
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("start c-banto-worker worker-2")),
        "{:?}",
        t.fake.calls()
    );
    let mcp = fs::read_to_string(t.sbox("worker-2").root().join("mcp.json")).unwrap();
    assert!(mcp.contains("BANTO_HOST"), "{mcp}");
    let g = t.core.inner.lock().unwrap();
    let s = g.0.session("worker-2").unwrap().unwrap();
    assert_eq!(s.work_type.as_deref(), Some("Windows作業"));
}

#[test]
fn shared_profile_change_warns_all_users() {
    let t = setup("");
    let rules = fs::read_to_string(t.core.paths.rules()).unwrap().replace(
        "  - { profile: banto-dev,",
        &format!(
            "  - {{ name: 資料, profile: banto-worker, workdirs: ['{w}'] }}\n  - {{ name: 調査, profile: banto-worker, workdirs: ['{w}'] }}\n  - {{ profile: banto-dev,",
            w = t.workdir
        ),
    );
    fs::write(t.core.paths.rules(), rules).unwrap();
    t.core.start_manager().unwrap();
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::ChangeProfile {
                profile: "banto-worker".into(),
                dockerfile: "FROM localhost/koya/claude\nRUN dnf install -y python3\n".into(),
                reason: None,
            },
        ),
    );
    t.core.tick();
    let ov = t.core.overview().unwrap();
    assert_eq!(ov.approvals.len(), 1);
    assert!(
        ov.chat
            .iter()
            .any(|c| c.text.contains("資料・調査 の作業種別が使っています")),
        "{:?}",
        ov.chat.iter().map(|c| &c.text).collect::<Vec<_>>()
    );
}

#[test]
fn multi_stage_dockerfile_is_accepted() {
    // 途中の段から取り込み、最後の段が koya/claude なら書き換えを頼める（mycc と同じ中身の banto-worker）
    let t = setup("");
    let rules = fs::read_to_string(t.core.paths.rules()).unwrap().replace(
        "  - { profile: banto-dev,",
        &format!(
            "  - {{ name: 資料, profile: banto-worker, workdirs: ['{w}'] }}\n  - {{ profile: banto-dev,",
            w = t.workdir
        ),
    );
    fs::write(t.core.paths.rules(), rules).unwrap();
    t.core.start_manager().unwrap();
    let text = include_str!("../../../../profiles/banto-worker/Dockerfile").replace(
        "LABEL banto.profile",
        "RUN dnf install -y jq && dnf clean all\nLABEL banto.profile",
    );
    t.send(
        "manager",
        Message::request(
            "manager",
            Request::ChangeProfile {
                profile: "banto-worker".into(),
                dockerfile: text,
                reason: None,
            },
        ),
    );
    t.core.tick();
    assert_eq!(t.core.overview().unwrap().approvals.len(), 1);
}

#[test]
fn browser_profile_is_shared_and_adopts_newest() {
    let t = setup("");
    let paths = &t.core.paths;
    let shared = paths.browser_profile();
    // 起動したときに、作業種別ごとのプロファイルのうち、最後に使ったものを共通のものにする
    let browser = shared.parent().unwrap().to_path_buf();
    let _ = fs::remove_dir_all(&shared);
    let (old, new) = (browser.join("aaaaaaaa"), browser.join("bbbbbbbb"));
    fs::create_dir_all(old.join("Default")).unwrap();
    fs::write(old.join("Default/Cookies"), "古い").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::create_dir_all(new.join("Default")).unwrap();
    fs::write(new.join("Default/Cookies"), "新しい").unwrap();
    assert_eq!(paths.adopt_browser_profile(), Some(new.clone()));
    assert_eq!(
        fs::read_to_string(shared.join("Default/Cookies")).unwrap(),
        "新しい"
    );
    // 古いほうは残す。共通のものがあれば、もう何もしない
    assert!(old.is_dir());
    assert_eq!(paths.adopt_browser_profile(), None);
    // 作業種別に関係なく同じ場所
    assert!(shared.ends_with("browser/shared"));
}

#[test]
fn watch_worker_runs_periodically() {
    let t = setup("");
    // 見張り用の作業種別（ホストの内線を許す）と、見張り mail（10 分ごと）
    let base = fs::read_to_string(t.core.paths.rules()).unwrap().replace(
        "  - { profile: banto-dev,",
        &format!(
            "  - {{ name: 見張り, profile: banto-dev, workdirs: ['{}'], host_exec: true }}\n  - {{ profile: banto-dev,",
            t.workdir
        ),
    );
    let add_watch = |paused: bool| {
        fs::write(
            t.core.paths.rules(),
            format!(
                "{base}\nwatches:\n  - {{ name: mail, work_type: 見張り, interval_minutes: 10, instruction: 'Outlook の新着を見る', paused: {paused} }}\n"
            ),
        )
        .unwrap();
    };
    add_watch(false);
    t.core.start_manager().unwrap();
    t.core.tick();
    // 見張りのワーカーが起動し、指示が届く（manager の数の上限には数えない）
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("start c-banto-dev worker-mail")),
        "{:?}",
        t.fake.calls()
    );
    let first = t.inbox_bodies("worker-mail");
    assert!(first[0].contains("見張り「mail」"), "{first:?}");
    assert!(first[0].contains("Outlook の新着を見る"));
    assert!(first[0].contains("10 分前より後"));
    let mcp = fs::read_to_string(t.sbox("worker-mail").root().join("mcp.json")).unwrap();
    assert!(mcp.contains("BANTO_HOST"), "作業種別の許しが効く: {mcp}");

    // 読んで作業し、入力待ちに戻る。間隔が来るまでは次を頼まない
    t.sbox("worker-mail").take_inbox().unwrap();
    t.set_state("worker-mail", State::Working);
    t.core.tick();
    t.set_state("worker-mail", State::Idle);
    t.core.tick();
    assert!(t.inbox_bodies("worker-mail").is_empty());
    assert!(
        !t.fake
            .calls()
            .iter()
            .any(|c| c == "send worker-mail /clear")
    );

    // 間隔が過ぎたら、会話を消してから、前回の時刻を添えて頼む
    t.core
        .inner
        .lock()
        .unwrap()
        .0
        .set_watch_last("mail", "2026-01-01 09:00:00")
        .unwrap();
    t.core.tick();
    assert!(
        t.fake
            .calls()
            .iter()
            .any(|c| c == "send worker-mail /clear"),
        "{:?}",
        t.fake.calls()
    );
    let next = t.inbox_bodies("worker-mail");
    assert!(
        next[0].contains("前回の確認は 2026-01-01 09:00:00"),
        "{next:?}"
    );

    // manager は、見張りのワーカーの名前を使えない
    t.send("manager", t.start_req("worker-mail", None));
    t.core.tick();
    assert!(
        t.inbox_bodies("manager")
            .iter()
            .any(|b| b.contains("見張りのワーカーの名前")),
        "{:?}",
        t.inbox_bodies("manager")
    );

    // 止めたら、ワーカーも止める
    add_watch(true);
    t.core.tick();
    assert!(t.fake.calls().iter().any(|c| c == "kill worker-mail"));
}

#[test]
fn big_memory_asks_to_tidy() {
    let small = memory_rule("worker-1", "- a\n");
    assert!(small.contains("今の覚え書きは 1 KB"));
    assert!(!small.contains("整理してください"));
    let big = "- 長い覚え書き\n".repeat(MEMORY_TIDY / 10);
    let rule = memory_rule("worker-1", &big);
    assert!(rule.contains("整理してください"));
    assert!(rule.contains("8 KB 以下"));
}
