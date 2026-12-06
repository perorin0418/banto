//! 受け取り箱でやり取りするメッセージの形式（設計書 4.3）。

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

/// メッセージの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// セッションからセッションへの連絡。
    Message,
    /// manager から管理アプリへの依頼。
    Request,
    /// 管理アプリからの知らせ（見回り・ワーカーの状態の変化・依頼の結果）。
    Notice,
}

/// かんばんの列（設計書 4.8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    /// 受付
    Inbox,
    /// 手配中
    Arranging,
    /// 作業中
    Working,
    /// あなた待ち
    WaitingYou,
    /// 確認
    Review,
    /// 完了（人だけが動かせる）
    Done,
}

impl Column {
    pub const ALL: [Column; 6] = [
        Column::Inbox,
        Column::Arranging,
        Column::Working,
        Column::WaitingYou,
        Column::Review,
        Column::Done,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Column::Inbox => "inbox",
            Column::Arranging => "arranging",
            Column::Working => "working",
            Column::WaitingYou => "waiting_you",
            Column::Review => "review",
            Column::Done => "done",
        }
    }

    pub fn parse(s: &str) -> Option<Column> {
        Column::ALL.into_iter().find(|c| c.as_str() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Column::Inbox => "受付",
            Column::Arranging => "手配中",
            Column::Working => "作業中",
            Column::WaitingYou => "あなた待ち",
            Column::Review => "確認",
            Column::Done => "完了",
        }
    }
}

/// manager が管理アプリに出す依頼（設計書 4.4・4.5）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    StartWorker {
        /// 作業種別の名前。あれば、その作業種別で起動する（プロファイルは作業種別のものを使う）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_type: Option<String>,
        /// プロファイル。作業種別の名前があれば使わない（古い manager のために残す）
        #[serde(default)]
        profile: String,
        workdir: String,
        name: String,
        card: Option<i64>,
        instruction: String,
        /// ワーカーのモデル。無ければ作業種別の既定
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// 追加で見せるフォルダー（読み取りだけ）。主人がチャットで見せたものなら、そのまま起動する
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extra_dirs: Vec<String>,
    },
    StopWorker {
        name: String,
    },
    Cleanup {
        profile: String,
        workdir: String,
    },
    CardCreate {
        title: String,
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        column: Option<Column>,
    },
    CardUpdate {
        card: i64,
        #[serde(default)]
        column: Option<Column>,
        #[serde(default)]
        assignee: Option<String>,
        #[serde(default)]
        note: Option<String>,
    },
    /// 作業種別のプロファイルの Dockerfile を書き換える。必ず人の承認を経る。
    ChangeProfile {
        profile: String,
        dockerfile: String,
        #[serde(default)]
        reason: Option<String>,
    },
    /// 作業種別の登録（規則ファイルの workers に足す）。必ず人の承認を経る。
    AddWorkType {
        name: String,
        profile: String,
        workdirs: Vec<String>,
        #[serde(default)]
        skip_permissions: bool,
        #[serde(default)]
        reason: Option<String>,
        /// 既定のモデル
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// 設定の変更（設定の画面でできることを、チャットからも頼めるようにする）。必ず人の承認を経る。
    /// トークンだけは扱わない（秘密の値をチャットや受け取り箱に通さないため）。
    ChangeSettings {
        /// 作業種別の変更か追加（名前で指す。無い名前なら追加で、workdirs が要る。profile が無ければ共通のもの）
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        work_types: Vec<WorkTypePatch>,
        /// 消す作業種別の名前
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        remove_work_types: Vec<String>,
        /// 全作業種別に共通の指示（全文で置き換える）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        common: Option<String>,
        /// manager のモデル（空なら Claude Code の既定）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manager_model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_workers: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_starts_per_day: Option<usize>,
        /// 見回りの間隔（分。0 で止める）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        patrol_minutes: Option<u64>,
        /// 見張り（全部で置き換える。空の配列で全部やめる）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        watches: Option<Vec<crate::rules::WatchRule>>,
        #[serde(default)]
        reason: Option<String>,
    },
}

/// 作業種別の変更。None の項目は変えない。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WorkTypePatch {
    pub name: String,
    /// 名前を変えるとき
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdirs: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_permissions: Option<bool>,
    /// 既定のモデル（空なら Claude Code の既定）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// ブラウザーで開いてよいサイト（全部で置き換える。空なら使わせない）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_sites: Option<Vec<String>>,
    /// ホストの内線（naisen）を使えるか
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_exec: Option<bool>,
    /// 覚え書き（全文で置き換える）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

/// 受け取り箱の1件。1件を1つの JSON ファイルにする。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Request>,
    pub created_at: DateTime<Local>,
}

/// 番号を作る。同じミリ秒の中でも増える順にする（配る順番を保つため）。
pub fn new_id() -> String {
    static GEN: std::sync::Mutex<Option<ulid::Generator>> = std::sync::Mutex::new(None);
    let mut g = GEN.lock().unwrap();
    let g = g.get_or_insert_with(ulid::Generator::new);
    g.generate()
        .unwrap_or_else(|_| ulid::Ulid::new())
        .to_string()
}

impl Message {
    fn new(from: &str, to: &str, kind: Kind) -> Message {
        Message {
            id: new_id(),
            from: from.to_string(),
            to: to.to_string(),
            kind,
            card: None,
            body: None,
            request: None,
            created_at: Local::now(),
        }
    }

    #[allow(clippy::self_named_constructors)]
    pub fn message(from: &str, to: &str, body: &str, card: Option<i64>) -> Message {
        Message {
            body: Some(body.to_string()),
            card,
            ..Message::new(from, to, Kind::Message)
        }
    }

    pub fn request(from: &str, request: Request) -> Message {
        Message {
            request: Some(request),
            ..Message::new(from, crate::APP_NAME, Kind::Request)
        }
    }

    pub fn notice(to: &str, body: &str, card: Option<i64>) -> Message {
        Message {
            body: Some(body.to_string()),
            card,
            ..Message::new(crate::APP_NAME, to, Kind::Notice)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip() {
        let m = Message::request(
            "manager",
            Request::StartWorker {
                work_type: None,
                profile: "banto-dev".into(),
                workdir: "/w".into(),
                name: "worker-1".into(),
                card: Some(3),
                instruction: "直して".into(),
                model: None,
                extra_dirs: vec![],
            },
        );
        let s = serde_json::to_string(&m).unwrap();
        assert!(s.contains(r#""type":"start_worker""#));
        assert!(s.contains(r#""to":"banto""#));
        let back: Message = serde_json::from_str(&s).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn column_parse() {
        for c in Column::ALL {
            assert_eq!(Column::parse(c.as_str()), Some(c));
        }
        assert_eq!(Column::parse("x"), None);
    }
}
