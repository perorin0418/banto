//! 受け取り箱 MCP の道具（設計書 4.4）。
//! 道具を役割で絞るのは使い勝手のため。守りは管理アプリの配達係が規則で行う。

use anyhow::{Context, Result, anyhow, bail};
use banto_core::{Column, Message, Question, Request, WorkTypePatch};
use serde_json::{Value, json};

use crate::{Env, Role};

pub fn instructions(env: &Env) -> String {
    match env.role {
        Role::Manager => format!(
            "あなたは {} です。ほかのセッションや管理アプリ（banto）とは、この MCP の道具でだけやり取りします。\
             「受け取り箱を確認して」と言われたら read_inbox を呼んでください。\
             from が master のメッセージは、主人（人）がチャットで書いたものです。主人への返事は send_message で to に master を指定します。",
            env.name
        ),
        Role::Worker => format!(
            "あなたは {} です。manager とは、この MCP の道具でだけやり取りします。\
             「受け取り箱を確認して」と言われたら read_inbox を呼んでください。\
             作業が終わったら send_message で manager に報告してください。{}",
            env.name,
            [
                if env.browser {
                    "ホストの Chrome は browser_ で始まる道具で操作できます（開けるのは作業種別に許されたサイトだけ）。\
                     ログインや人の確認が要る画面になったら、自分で突破しようとせず browser_handoff で人に任せてください。"
                } else {
                    ""
                },
                if env.host {
                    "ホスト（banto が動いている主人の PC）でしかできないことは、ホストの内線（naisen）で操作できます。\
                     host_line_open で番号を受け取り、`naisen call <番号> < /dev/null > /tmp/naisen-call.log 2>&1 &` でかけてから、\
                     `naisen run -n -- <コマンド>` でホストで実行します（Windows なら cmd）。使い終わったら `naisen hangup` で切り、host_line_close を呼んでください。\
                     ホストのファイルを消す・上書きするなど、取り消しにくい操作は、先に manager に確かめてください。"
                } else {
                    ""
                },
            ]
            .concat()
        ),
    }
}

fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": props, "required": required }
    })
}

fn columns() -> Vec<&'static str> {
    Column::ALL
        .iter()
        .filter(|c| **c != Column::Done)
        .map(|c| c.as_str())
        .collect()
}

pub fn list(env: &Env) -> Vec<Value> {
    let mut v = vec![
        tool(
            "send_message",
            "メッセージを送る。宛先は manager・worker-N、または master（主人。管理アプリのチャットに出る。manager だけ）。配ってよいかは管理アプリが規則で決める。",
            json!({
                "to": { "type": "string", "description": "宛先のセッション名" },
                "body": { "type": "string", "description": "本文" },
                "card": { "type": "integer", "description": "関係するかんばんのカード番号。master あてに付けると、主人の画面でそのカードの会話に入る" }
            }),
            &["to", "body"],
        ),
        tool(
            "read_inbox",
            "自分の受け取り箱に届いたメッセージを読む。読んだものは既読になり、次からは出てこない。",
            json!({}),
            &[],
        ),
    ];
    if env.role == Role::Manager {
        v.extend([
            tool(
                "ask_master",
                "主人に、判断してほしいことを質問する（管理アプリのチャットに、選択肢を選んで答えられる欄として出る）。1問ごとに選択肢と推奨を付ける。答えはチャットの発言として受け取り箱に届く。",
                json!({
                    "intro": { "type": "string", "description": "質問の前に書く一言（例: worker-1 から、決めてほしいことが2点あります）。短く" },
                    "card": { "type": "integer", "description": "関係するカード番号。付けると、主人の画面でそのカードの会話に入る" },
                    "questions": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_QUESTIONS,
                        "description": "質問。主人の判断が要るものだけを、作業が止まるものから順に",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": { "type": "string", "description": "問い。一行で" },
                                "options": { "type": "array", "items": { "type": "string" }, "maxItems": MAX_OPTIONS, "description": "選択肢（短く）。自由に答えてもらう問いなら空にする" },
                                "recommended": { "type": "integer", "description": "推奨する選択肢の番号（0 から）" },
                                "note": { "type": "string", "description": "推奨の理由や判断の材料（一、二行）" }
                            },
                            "required": ["text"]
                        }
                    }
                }),
                &["questions"],
            ),
            tool(
                "request_start_worker",
                "ワーカーの起動を管理アプリに依頼する。作業種別（read_board の allowed.workers[].name）と、その作業ディレクトリを選ぶ。規則の範囲外なら実行されず、人に判断を求める。結果は受け取り箱に届く。",
                json!({
                    "work_type": { "type": "string", "description": "作業種別の名前（read_board の allowed.workers[].name）。プロファイル・覚え書き・ブラウザーやホストの内線の許しは、この作業種別のものになる" },
                    "profile": { "type": "string", "description": "koya のプロファイル。work_type を書けば要らない（書いても作業種別のものを使う）" },
                    "workdir": { "type": "string", "description": "作業ディレクトリ（read_board の allowed.workers[].workdirs のどれか）" },
                    "name": { "type": "string", "description": "セッション名。worker- で始まる英数字とハイフン" },
                    "card": { "type": "integer", "description": "担当させるカード番号" },
                    "instruction": { "type": "string", "description": "最初の指示" },
                    "model": { "type": "string", "description": "ワーカーのモデル（例: sonnet、opus、haiku）。省略すると作業種別の既定（allowed.workers[].model）" },
                    "extra_dirs": { "type": "array", "items": { "type": "string" }, "description": "作業ディレクトリのほかに、読むだけで見せるフォルダー。主人がチャットで見せたもの（read_board の shared_dirs）なら、そのまま起動する。ほかは主人の承認が要る" }
                }),
                &["work_type", "workdir", "name", "instruction"],
            ),
            tool(
                "request_stop_worker",
                "ワーカーの停止を管理アプリに依頼する。",
                json!({ "name": { "type": "string" } }),
                &["name"],
            ),
            tool(
                "request_cleanup",
                "ワーカーのコンテナの削除を管理アプリに依頼する。中にセッションが残っていると実行されない。",
                json!({ "profile": { "type": "string" }, "workdir": { "type": "string" } }),
                &["profile", "workdir"],
            ),
            tool(
                "card_create",
                "かんばんにカードを起票する。",
                json!({
                    "title": { "type": "string" },
                    "source": { "type": "string", "description": "依頼元（あなた・メール・Teams など）" },
                    "column": { "type": "string", "enum": columns() }
                }),
                &["title"],
            ),
            tool(
                "card_update",
                "カードの列・担当・状況の一言を更新する。完了へは動かせない（閉じるのは人だけ）。",
                json!({
                    "card": { "type": "integer" },
                    "column": { "type": "string", "enum": columns() },
                    "assignee": { "type": "string" },
                    "note": { "type": "string" }
                }),
                &["card"],
            ),
            tool(
                "request_work_type",
                "作業種別（ワーカーの種類: 名前・koya のプロファイル・作業ディレクトリ）の登録を管理アプリに依頼する。主人がチャットで承認したときだけ登録される。結果は受け取り箱に届く。",
                json!({
                    "name": { "type": "string", "description": "作業種別の名前（例: 開発、資料作成）" },
                    "profile": { "type": "string", "description": "koya のプロファイル。省略すると、全作業種別で共通の banto-worker（スキルや設定を共有する）。特別なソフトが要るときだけ、専用の名前（英数字とハイフン。例: banto-docs）にする" },
                    "workdirs": { "type": "array", "items": { "type": "string" }, "description": "ワーカーに渡してよい作業ディレクトリ（主人が言ったとおりのパス）" },
                    "skip_permissions": { "type": "boolean", "description": "確認なしで動かすか" },
                    "reason": { "type": "string", "description": "登録したい理由（主人に見せる）" },
                    "model": { "type": "string", "description": "この作業種別のワーカーの既定のモデル（例: sonnet、opus）。省略すると Claude Code の既定" }
                }),
                &["name", "workdirs"],
            ),
            tool(
                "request_profile_change",
                "作業種別のプロファイル（koya）の Dockerfile の書き換えを管理アプリに依頼する。今の中身は read_board の allowed.workers[].dockerfile にある。主人がチャットで承認したときだけ書き換わる。最後の FROM（できあがるイメージの土台）は localhost/koya/claude にすること（Claude Code が入ったイメージにするため。途中の段から COPY --from で取り込むのはよい）。結果は受け取り箱に届く。",
                json!({
                    "profile": { "type": "string", "description": "作業種別のプロファイル（allowed.workers[].profile）" },
                    "dockerfile": { "type": "string", "description": "新しい Dockerfile の全文" },
                    "reason": { "type": "string", "description": "書き換えたい理由（主人に見せる。例: Python が要る）" }
                }),
                &["profile", "dockerfile"],
            ),
            tool(
                "request_settings_change",
                "設定の変更を管理アプリに依頼する。主人の設定の画面でできること（作業種別の追加・変更・名前の変更・削除、ブラウザーで開いてよいサイト、ホストの内線（naisen）、覚え書き、共通の指示、manager のモデル、ワーカーの上限、見回りの間隔、見張り）は、すべてこれで頼める。主人がチャットで承認したときだけ反映する。今の値は read_board の allowed.workers と settings にある。指定しなかった項目は変わらない。トークンは扱えない（主人に設定の画面で入れてもらう）。結果は受け取り箱に届く。",
                json!({
                    "work_types": {
                        "type": "array",
                        "description": "作業種別の変更か追加。name で指す。無い name なら追加になり、workdirs が要る（profile を省くと共通の banto-worker）",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string", "description": "作業種別の名前" },
                                "new_name": { "type": "string", "description": "名前を変えるとき、新しい名前" },
                                "profile": { "type": "string", "description": "koya のプロファイル。共通は banto-worker。特別なソフトが要る作業種別だけ専用の名前にする" },
                                "workdirs": { "type": "array", "items": { "type": "string" }, "description": "作業ディレクトリ（全部で置き換える。主人が言ったパスをそのまま使う）" },
                                "skip_permissions": { "type": "boolean", "description": "確認なしで動かすか" },
                                "model": { "type": "string", "description": "既定のモデル（空文字で Claude Code の既定）" },
                                "browser_sites": { "type": "array", "items": { "type": "string" }, "description": "ブラウザーで開いてよいサイトのホスト名（全部で置き換える。空の配列でブラウザーを使わせない）" },
                                "host_exec": { "type": "boolean", "description": "ホスト（banto が動いている主人の PC）の内線（naisen）を使えるか。使えるワーカーは、ホストでどんなコマンドも実行できる" },
                                "memory": { "type": "string", "description": "覚え書きの全文（置き換える）" }
                            },
                            "required": ["name"]
                        }
                    },
                    "remove_work_types": { "type": "array", "items": { "type": "string" }, "description": "消す作業種別の名前" },
                    "common": { "type": "string", "description": "全作業種別に共通の指示の全文（置き換える）" },
                    "manager_model": { "type": "string", "description": "manager のモデル（空文字で Claude Code の既定）" },
                    "max_workers": { "type": "integer", "description": "同時に動かすワーカーの上限" },
                    "max_starts_per_day": { "type": "integer", "description": "1日に起動してよい回数" },
                    "patrol_minutes": { "type": "integer", "description": "見回りの間隔（分。0 で止める）" },
                    "patrol_days": { "type": "array", "items": { "type": "string", "enum": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] }, "description": "見回りする曜日（全部で置き換える。空の配列で毎日）" },
                    "patrol_hours": { "type": "string", "description": "見回りする時間帯（例: 09:00-18:00。終わりが始まりより前なら日をまたぐ。空文字で一日中）" },
                    "watches": {
                        "type": "array",
                        "description": "見張り（メール・Teams などの新着を、決まった間隔でワーカーに確かめさせる）。全部で置き換える（今の値は read_board の settings.watches。空の配列で全部やめる）",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string", "description": "見張りの名前（英数字とハイフン。例: mail）。ワーカーの名前は worker-<name>" },
                                "work_type": { "type": "string", "description": "起動する作業種別の名前" },
                                "interval_minutes": { "type": "integer", "description": "確かめる間隔（分）" },
                                "instruction": { "type": "string", "description": "毎回送る指示（何をどう確かめるか）" },
                                "paused": { "type": "boolean", "description": "止めておくとき true" }
                            },
                            "required": ["name", "work_type", "interval_minutes", "instruction"]
                        }
                    },
                    "reason": { "type": "string", "description": "変えたい理由（主人に見せる）" }
                }),
                &[],
            ),
            tool(
                "read_board",
                "かんばんの今の写しを読む。カード・動いているワーカー・起動を依頼してよい組み合わせと上限（allowed）が入っている。",
                json!({}),
                &[],
            ),
        ]);
    }
    if env.role == Role::Worker && env.browser {
        v.extend(crate::browser::list());
    }
    if env.role == Role::Worker && env.host {
        v.extend(crate::host::list());
    }
    v
}

fn s<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|x| !x.is_empty())
        .ok_or_else(|| anyhow!("{key} を指定してください"))
}

fn opt_s(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

/// 一度に聞ける質問の数と、1問の選択肢の数の上限（多いと答えにくいため）。
const MAX_QUESTIONS: usize = 5;
const MAX_OPTIONS: usize = 6;

/// ask_master の questions を読む。
fn questions(args: &Value) -> Result<Vec<Question>> {
    let items = args
        .get("questions")
        .and_then(Value::as_array)
        .context("questions を指定してください")?;
    if items.is_empty() {
        bail!("questions が空です");
    }
    if items.len() > MAX_QUESTIONS {
        bail!("一度に聞けるのは {MAX_QUESTIONS} 問までです。主人の判断が要るものに絞ってください");
    }
    items
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let text = q
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .with_context(|| format!("{} 問目の text がありません", i + 1))?;
            let options: Vec<String> = q
                .get("options")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|o| !o.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if options.len() > MAX_OPTIONS {
                bail!("{} 問目の選択肢は {MAX_OPTIONS} つまでです", i + 1);
            }
            let recommended = match q.get("recommended").and_then(Value::as_u64) {
                Some(r) if (r as usize) < options.len() => Some(r as usize),
                Some(r) => bail!("{} 問目の recommended（{r}）に当たる選択肢がありません", i + 1),
                None => None,
            };
            Ok(Question {
                text: text.to_string(),
                options,
                recommended,
                note: q
                    .get("note")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_string),
            })
        })
        .collect()
}

fn opt_i(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(Value::as_i64)
}

fn opt_col(args: &Value) -> Result<Option<Column>> {
    match args.get("column").and_then(Value::as_str) {
        None => Ok(None),
        Some(c) => match Column::parse(c) {
            Some(Column::Done) => bail!("完了へは動かせません（閉じるのは人だけです）"),
            Some(c) => Ok(Some(c)),
            None => bail!("列 {c} はありません"),
        },
    }
}

fn manager_only(env: &Env, name: &str) -> Result<()> {
    if env.role != Role::Manager {
        bail!("{name} は manager だけが使えます");
    }
    Ok(())
}

pub fn call(env: &Env, name: &str, args: &Value) -> Result<String> {
    if crate::browser::is_browser_tool(name) {
        return crate::browser::call(env, name, args);
    }
    if crate::host::is_host_tool(name) {
        return crate::host::call(env, name);
    }
    match name {
        "send_message" => {
            let m = Message::message(
                &env.name,
                s(args, "to")?,
                s(args, "body")?,
                opt_i(args, "card"),
            );
            env.sbox.put_outbox(&m)?;
            Ok(format!(
                "送りました（{}）。配ってよいかは管理アプリが決めます。",
                m.id
            ))
        }
        "ask_master" => {
            manager_only(env, name)?;
            let qs = questions(args)?;
            let m = Message::ask(
                &env.name,
                opt_s(args, "intro").as_deref().unwrap_or(""),
                qs,
                opt_i(args, "card"),
            );
            env.sbox.put_outbox(&m)?;
            Ok(format!(
                "主人に質問を送りました（{}）。答えはチャットの発言として届きます。",
                m.id
            ))
        }
        "read_inbox" => {
            let items = env.sbox.take_inbox()?;
            if items.is_empty() {
                return Ok("新しいメッセージはありません。".into());
            }
            Ok(serde_json::to_string_pretty(&items)?)
        }
        "request_start_worker" => {
            manager_only(env, name)?;
            if opt_s(args, "work_type").is_none_or(|t| t.is_empty())
                && opt_s(args, "profile").is_none_or(|p| p.is_empty())
            {
                bail!("work_type（作業種別の名前）を指定してください");
            }
            request(
                env,
                Request::StartWorker {
                    work_type: opt_s(args, "work_type").filter(|t| !t.is_empty()),
                    profile: opt_s(args, "profile").unwrap_or_default(),
                    workdir: s(args, "workdir")?.into(),
                    name: s(args, "name")?.into(),
                    card: opt_i(args, "card"),
                    instruction: s(args, "instruction")?.into(),
                    model: opt_s(args, "model").filter(|m| !m.is_empty()),
                    extra_dirs: args
                        .get("extra_dirs")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .filter(|d| !d.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                },
            )
        }
        "request_stop_worker" => {
            manager_only(env, name)?;
            request(
                env,
                Request::StopWorker {
                    name: s(args, "name")?.into(),
                },
            )
        }
        "request_cleanup" => {
            manager_only(env, name)?;
            request(
                env,
                Request::Cleanup {
                    profile: s(args, "profile")?.into(),
                    workdir: s(args, "workdir")?.into(),
                },
            )
        }
        "card_create" => {
            manager_only(env, name)?;
            request(
                env,
                Request::CardCreate {
                    title: s(args, "title")?.into(),
                    source: opt_s(args, "source"),
                    column: opt_col(args)?,
                },
            )
        }
        "card_update" => {
            manager_only(env, name)?;
            let card = opt_i(args, "card").ok_or_else(|| anyhow!("card を指定してください"))?;
            request(
                env,
                Request::CardUpdate {
                    card,
                    column: opt_col(args)?,
                    assignee: opt_s(args, "assignee"),
                    note: opt_s(args, "note"),
                },
            )
        }
        "request_work_type" => {
            manager_only(env, name)?;
            let workdirs: Vec<String> = args
                .get("workdirs")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if workdirs.is_empty() {
                bail!("workdirs を指定してください");
            }
            request(
                env,
                Request::AddWorkType {
                    name: s(args, "name")?.into(),
                    profile: opt_s(args, "profile")
                        .filter(|p| !p.trim().is_empty())
                        .unwrap_or_else(|| banto_core::rules::SHARED_PROFILE.into()),
                    workdirs,
                    skip_permissions: args
                        .get("skip_permissions")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    reason: opt_s(args, "reason"),
                    model: opt_s(args, "model").filter(|m| !m.is_empty()),
                },
            )
        }
        "request_profile_change" => {
            manager_only(env, name)?;
            request(
                env,
                Request::ChangeProfile {
                    profile: s(args, "profile")?.into(),
                    dockerfile: s(args, "dockerfile")?.into(),
                    reason: opt_s(args, "reason"),
                },
            )
        }
        "request_settings_change" => {
            manager_only(env, name)?;
            let strings = |v: &Value| -> Vec<String> {
                v.as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let mut work_types = Vec::new();
            for w in args
                .get("work_types")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                work_types.push(WorkTypePatch {
                    name: s(w, "name")?.into(),
                    new_name: opt_s(w, "new_name"),
                    profile: opt_s(w, "profile"),
                    workdirs: w.get("workdirs").map(strings),
                    skip_permissions: w.get("skip_permissions").and_then(Value::as_bool),
                    model: opt_s(w, "model"),
                    browser_sites: w.get("browser_sites").map(strings),
                    host_exec: w.get("host_exec").and_then(Value::as_bool),
                    memory: opt_s(w, "memory"),
                });
            }
            let num = |k: &str| args.get(k).and_then(Value::as_u64);
            request(
                env,
                Request::ChangeSettings {
                    work_types,
                    remove_work_types: args
                        .get("remove_work_types")
                        .map(strings)
                        .unwrap_or_default(),
                    common: opt_s(args, "common"),
                    manager_model: opt_s(args, "manager_model"),
                    max_workers: num("max_workers").map(|n| n as usize),
                    max_starts_per_day: num("max_starts_per_day").map(|n| n as usize),
                    patrol_minutes: num("patrol_minutes"),
                    patrol_days: args.get("patrol_days").map(strings),
                    patrol_hours: opt_s(args, "patrol_hours"),
                    watches: match args.get("watches") {
                        Some(v) => Some(
                            serde_json::from_value(v.clone())
                                .context("watches の形が正しくありません")?,
                        ),
                        None => None,
                    },
                    reason: opt_s(args, "reason"),
                },
            )
        }
        "read_board" => {
            manager_only(env, name)?;
            let p = env.sbox.board_path();
            std::fs::read_to_string(&p)
                .with_context(|| "かんばんの写しがまだありません".to_string())
        }
        _ => bail!("道具 {name} はありません"),
    }
}

fn request(env: &Env, r: Request) -> Result<String> {
    let m = Message::request(&env.name, r);
    env.sbox.put_outbox(&m)?;
    Ok(format!(
        "依頼を出しました（{}）。結果は受け取り箱に届きます。",
        m.id
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use banto_core::SessionBox;

    fn env(role: Role) -> (tempfile::TempDir, Env) {
        let d = tempfile::tempdir().unwrap();
        let sbox = SessionBox::new(d.path().join("x"));
        sbox.create().unwrap();
        (
            d,
            Env {
                name: "manager".into(),
                role,
                sbox,
                browser: false,
                host: false,
            },
        )
    }

    #[test]
    fn worker_cannot_request() {
        let (_d, e) = env(Role::Worker);
        assert!(call(&e, "request_stop_worker", &json!({"name":"worker-1"})).is_err());
        assert!(e.sbox.list_outbox().unwrap().is_empty());
    }

    #[test]
    fn ask_master_puts_questions() {
        let (_d, w) = env(Role::Worker);
        let q = json!({"questions":[{"text":"どっち？","options":["A案","B案"],"recommended":1}]});
        assert!(call(&w, "ask_master", &q).is_err());
        let (_d, e) = env(Role::Manager);
        call(&e, "ask_master", &json!({"intro":"2点あります","card":3,"questions":[
            {"text":"どっち？","options":["A案"," ","B案"],"recommended":1,"note":"速い"},
            {"text":"締め切りは？"}
        ]}))
        .unwrap();
        let out = e.sbox.list_outbox().unwrap();
        assert_eq!(out.len(), 1);
        let m = &out[0].1;
        assert_eq!((m.to.as_str(), m.card), ("master", Some(3)));
        assert_eq!(m.questions.len(), 2);
        assert_eq!(m.questions[0].options, vec!["A案", "B案"]);
        assert_eq!(m.questions[0].recommended, Some(1));
        assert!(m.questions[1].options.is_empty());
        // 推奨が選択肢に無い・多すぎるものは断る
        let bad = json!({"questions":[{"text":"x","options":["a"],"recommended":3}]});
        assert!(call(&e, "ask_master", &bad).is_err());
        let many: Vec<Value> = (0..6).map(|i| json!({"text": format!("q{i}")})).collect();
        assert!(call(&e, "ask_master", &json!({ "questions": many })).is_err());
    }

    #[test]
    fn manager_cannot_close_card() {
        let (_d, e) = env(Role::Manager);
        assert!(call(&e, "card_update", &json!({"card":1,"column":"done"})).is_err());
        call(
            &e,
            "card_update",
            &json!({"card":1,"column":"review","note":"まとめた"}),
        )
        .unwrap();
        let out = e.sbox.list_outbox().unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].1.request,
            Some(Request::CardUpdate {
                card: 1,
                column: Some(Column::Review),
                assignee: None,
                note: Some("まとめた".into())
            })
        );
    }

    #[test]
    fn settings_change_request() {
        let (_d, e) = env(Role::Manager);
        call(
            &e,
            "request_settings_change",
            &json!({
                "work_types": [{ "name": "調べもの", "browser_sites": ["helpdesk.example.go.jp"] }],
                "remove_work_types": ["古いもの"],
                "max_workers": 2,
                "reason": "主人の指示"
            }),
        )
        .unwrap();
        let out = e.sbox.list_outbox().unwrap();
        let Some(Request::ChangeSettings {
            work_types,
            remove_work_types,
            max_workers,
            common,
            ..
        }) = &out[0].1.request
        else {
            panic!("設定の変更の依頼ではない");
        };
        assert_eq!(work_types[0].name, "調べもの");
        assert_eq!(
            work_types[0].browser_sites.as_deref(),
            Some(&["helpdesk.example.go.jp".to_string()][..])
        );
        assert_eq!(work_types[0].workdirs, None);
        assert_eq!(remove_work_types, &vec!["古いもの".to_string()]);
        assert_eq!(*max_workers, Some(2));
        assert_eq!(*common, None);
        // ワーカーは使えない
        let (_d, w) = env(Role::Worker);
        assert!(call(&w, "request_settings_change", &json!({})).is_err());
    }

    #[test]
    fn read_inbox_marks_read() {
        let (_d, e) = env(Role::Worker);
        assert!(
            call(&e, "read_inbox", &json!({}))
                .unwrap()
                .contains("ありません")
        );
        e.sbox
            .put_inbox(&Message::message("manager", "manager", "やって", Some(1)))
            .unwrap();
        assert!(
            call(&e, "read_inbox", &json!({}))
                .unwrap()
                .contains("やって")
        );
        assert!(
            call(&e, "read_inbox", &json!({}))
                .unwrap()
                .contains("ありません")
        );
    }
}
