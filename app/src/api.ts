// 裏側（Rust）の呼び出しと、画面で使う型。
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type ColumnId = "inbox" | "arranging" | "working" | "waiting_you" | "review" | "done";
export type SessionState = "idle" | "working" | "waiting" | "ended";

export interface Card {
  id: number;
  title: string;
  source: string | null;
  column: ColumnId;
  assignee: string | null;
  note: string | null;
  created_at: string;
  updated_at: string;
}

export interface ArchivedCard extends Card {
  archived_at: string;
}

export interface SessionView {
  name: string;
  role: "manager" | "worker";
  profile: string;
  workdir: string;
  card: number | null;
  state: SessionState | null;
  state_label: string;
  detail: string | null;
  unread: number;
  model: string | null;
  /** コンテナを準備中なら running（進んでいる）か waiting（あなたの入力を待っているらしい） */
  preparing: "running" | "waiting" | null;
  /** 開いているホストの内線（naisen）の番号 */
  host_line: number | null;
}

export interface Approval {
  id: number;
  from: string;
  request: { type: string; [k: string]: unknown };
  reason: string;
  card: number | null;
  created_at: string;
}

export interface Overview {
  columns: { id: ColumnId; label: string }[];
  cards: Card[];
  sessions: SessionView[];
  approvals: Approval[];
  log: { at: string; text: string }[];
  data_dir: string;
  rules_path: string;
  rules_error: string | null;
  manager_configured: boolean;
  token_set: boolean;
  chat: ChatEntry[];
  manager_model: string | null;
  /** ワーカーがブラウザーでの操作を人に任せて待っているもの */
  browser_waits: BrowserWait[];
  /** 消していないカードの番号（アーカイブしたものも）。チャットの「#番号」をリンクにする */
  card_ids: number[];
}

/** ブラウザーでの人の操作を待っているワーカー。 */
export interface BrowserWait {
  worker: string;
  reason: string;
  card: number | null;
  at: string;
}

/** チャットの1件。from は master（あなた）・manager・banto（管理アプリの知らせ）。 */
export interface ChatEntry {
  id: number;
  at: string;
  from: string;
  text: string;
  /** どのカードの話か。全体の話なら null */
  card: number | null;
  /** 番頭からの質問（ask_master）。あれば、選んで答える欄にする */
  questions?: Question[];
  /** 質問の欄から答えた発言なら、答えた質問（チャットの番号） */
  answers?: number;
}

/** 番頭からの質問の1問。 */
export interface Question {
  text: string;
  /** 選択肢。空なら自由に書いて答える */
  options: string[];
  /** 推奨する選択肢の番号（0 から） */
  recommended?: number;
  /** 推奨の理由・判断の材料 */
  note?: string;
}

/** 自動アップデートの状態。 */
export interface UpdateState {
  current: string;
  latest: string | null;
  status: "idle" | "checking" | "up_to_date" | "downloading" | "ready" | "error" | "unsupported";
  message: string | null;
  url: string | null;
  can_apply: boolean;
  checked_at: string | null;
}

export interface WorkType {
  name: string;
  profile: string;
  workdirs: string[];
  skip_permissions: boolean;
  model: string | null;
  /** 覚え書き（ワーカーが作業のたびに育てる） */
  memory: string | null;
  /** ホストのブラウザーで開いてよいサイト（空ならブラウザーを使わない） */
  browser_sites: string[];
  /** ホスト（この PC）の内線（naisen）を使えるか */
  host_exec: boolean;
}

/** 見張り（メール・Teams などの新着を、決まった間隔でワーカーに確かめさせる） */
export interface WatchRule {
  /** 英数字とハイフン。ワーカーの名前は worker-<name> */
  name: string;
  /** 起動する作業種別の名前 */
  work_type: string;
  interval_minutes: number;
  /** 毎回送る指示 */
  instruction: string;
  paused: boolean;
}

export interface SetupView {
  watches: WatchRule[];
  work_types: WorkType[];
  common: string;
  manager_model: string | null;
  token_set: boolean;
  manager_workdir: string;
  data_dir: string;
  rules_path: string;
  patrol: PatrolSetting;
  /** 同時に動かすワーカーの上限（見張りのワーカーは数えない） */
  max_workers: number;
}

/** 見回り（manager に決まった間隔で入れる確認の知らせ）の設定。 */
export interface PatrolSetting {
  /** 間隔（分。0 で止める） */
  minutes: number;
  /** 見回りする曜日（mon〜sun）。空なら毎日 */
  days: string[];
  /** 見回りする時間帯（"09:00-18:00"）。null なら一日中 */
  hours: string | null;
}

export interface SetupInput {
  watches: WatchRule[] | null;
  work_types: WorkType[];
  common: string | null;
  manager_model: string | null;
  token: string | null;
  patrol: PatrolSetting | null;
  max_workers: number | null;
}

export const api = {
  overview: () => invoke<Overview>("overview"),
  setup: () => invoke<SetupView>("setup"),
  saveSetup: (input: SetupInput) => invoke<void>("save_setup", { input }),
  /** card を付けると、そのカードの話として残り、manager にもカード番号付きで届く。answering は、質問の欄から答えるときのその質問の番号 */
  chatSend: (text: string, card: number | null = null, answering: number | null = null) =>
    invoke<void>("chat_send", { text, card, answering }),
  updateState: () => invoke<UpdateState>("update_state"),
  updateCheck: () => invoke<UpdateState>("update_check"),
  /** 準備した更新を入れ替えて、起動し直す */
  updateApply: () => invoke<void>("update_apply"),
  setManagerModel: (model: string | null) => invoke<void>("set_manager_model", { model }),
  /** 完了したカードをアーカイブする。空の配列なら、完了の列をすべて。 */
  archiveCards: (cards: number[]) => invoke<number>("archive_cards", { cards }),
  unarchiveCard: (card: number) => invoke<void>("unarchive_card", { card }),
  /** カードを削除する（完了でなくても。かんばんにもアーカイブにも出なくなる） */
  deleteCard: (card: number) => invoke<void>("delete_card", { card }),
  browserDone: (worker: string) => invoke<void>("browser_done", { worker }),
  browserFront: (worker: string) => invoke<void>("browser_front", { worker }),
  archivedCards: () => invoke<ArchivedCard[]>("archived_cards"),
  cardHistory: (card: number) => invoke<[string, string, string][]>("card_history", { card }),
  /** そのカードの会話（古い順・全部） */
  cardChat: (card: number) => invoke<ChatEntry[]>("card_chat", { card }),
  /** カード1枚（アーカイブしたものも） */
  cardGet: (card: number) => invoke<Card>("card_get", { card }),
  startManager: () => invoke<void>("start_manager"),
  createCard: (title: string, detail: string) => invoke<number>("create_card", { title, detail }),
  moveCard: (card: number, column: ColumnId) => invoke<void>("move_card", { card, column }),
  sendBack: (card: number, reason: string) => invoke<void>("send_back", { card, reason }),
  approve: (approval: number) => invoke<void>("approve", { approval }),
  reject: (approval: number, reason: string) => invoke<void>("reject", { approval, reason }),
  stopSession: (name: string) => invoke<void>("stop_session", { name }),
  termOpen: (name: string, cols: number, rows: number) => invoke<number>("term_open", { name, cols, rows }),
  termWrite: (id: number, data: string) => invoke<void>("term_write", { id, data }),
  termResize: (id: number, cols: number, rows: number) => invoke<void>("term_resize", { id, cols, rows }),
  termClose: (id: number) => invoke<void>("term_close", { id }),
};

/** モデルの候補（Claude Code の --model に渡す名前）。ここに無い名前も書ける。 */
export const MODEL_SUGGESTIONS = ["opus", "sonnet", "haiku", "claude-fable-5-2", "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"];

export const onUpdateChanged = (f: () => void): Promise<UnlistenFn> => listen("update-changed", f);

export const onOverviewChanged = (f: () => void): Promise<UnlistenFn> => listen("overview-changed", f);
export const onTermOutput = (f: (p: { id: number; data: string }) => void): Promise<UnlistenFn> =>
  listen<{ id: number; data: string }>("term-output", (e) => f(e.payload));
export const onTermExit = (f: (id: number) => void): Promise<UnlistenFn> =>
  listen<number>("term-exit", (e) => f(e.payload));

/** 依頼の中身を、人が読める一文にする。 */
/** 承認を求める依頼の要点（1〜2行）と、長い中身（ワーカーへの指示）。カードとチャットで、要点だけを先に見せる。 */
export function summarizeRequest(r: Approval["request"]): { summary: string; detail: string | null } {
  if (r.type === "start_worker") {
    const extra = Array.isArray(r.extra_dirs) ? (r.extra_dirs as string[]) : [];
    return {
      summary: `${r.name} を起動（${r.profile}${r.model ? `・${r.model}` : ""}）\n作業ディレクトリ: ${r.workdir}${
        extra.length ? `\n追加で見せる: ${extra.join("、")}` : ""
      }`,
      detail: String(r.instruction ?? ""),
    };
  }
  return { summary: describeRequest(r), detail: null };
}

export function describeRequest(r: Approval["request"]): string {
  switch (r.type) {
    case "start_worker":
      return `${r.name} を起動（${r.profile}・${r.workdir}${r.model ? `・${r.model}` : ""}${
        Array.isArray(r.extra_dirs) && r.extra_dirs.length ? `・追加で見せる: ${(r.extra_dirs as string[]).join("、")}` : ""
      }）: ${r.instruction}`;
    case "stop_worker":
      return `${r.name} を停止`;
    case "cleanup":
      return `${r.profile}・${r.workdir} のコンテナを削除`;
    case "change_profile":
      return `プロファイル ${r.profile} の Dockerfile を書き換え（差分は上のメッセージ）`;
    case "change_settings":
      return "設定の変更（中身は上のメッセージ）";
    case "add_work_type":
      return `作業種別「${r.name}」を登録（${r.profile}・${(r.workdirs as string[]).join("、")}${r.skip_permissions ? "・確認なし" : ""}）`;
    default:
      return r.type;
  }
}
