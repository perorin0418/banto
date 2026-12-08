import { useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { RefObject } from "react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, summarizeRequest, MODEL_SUGGESTIONS, onOverviewChanged, onUpdateChanged, type UpdateState, type Approval, type Card, type ColumnId, type Overview, type SessionView, type SetupView, type PatrolSetting, type WorkType, type WatchRule, type ChatEntry, type Question, type ArchivedCard, type BrowserWait } from "./api";
import { TerminalPane } from "./TerminalPane";
import { AppNotice, CardLink, CardLinkContext, PlainText, RichText, type CardLinks } from "./ChatText";
import logo from "../src-tauri/icons/icon.svg";
import { useVoice, VoiceContext, voiceLabel, VOICE_CREDIT } from "./voice";
import "./App.css";

type Ask = { title: string; label: string; onOk: (text: string) => Promise<void> };

type Theme = "auto" | "light" | "dark";
const THEMES: { id: Theme; label: string }[] = [
  { id: "auto", label: "自動" },
  { id: "light", label: "ライト" },
  { id: "dark", label: "ダーク" },
];

/** チャットで送るキー。ほかの Enter は改行になる。 */
type SendKey = "ctrl" | "enter" | "shift" | "alt";
const SEND_KEYS: { id: SendKey; label: string; newline: string }[] = [
  { id: "ctrl", label: "Ctrl+Enter", newline: "Enter" },
  { id: "enter", label: "Enter", newline: "Shift+Enter" },
  { id: "shift", label: "Shift+Enter", newline: "Enter" },
  { id: "alt", label: "Alt+Enter", newline: "Enter" },
];

/** 送るキーの設定。選んだものはこの端末に覚えておく（既定は Ctrl+Enter）。 */
function useSendKey(): [SendKey, (k: SendKey) => void] {
  const [key, setKey] = useState<SendKey>(() => {
    try {
      const k = localStorage.getItem("banto.sendKey");
      if (SEND_KEYS.some((x) => x.id === k)) return k as SendKey;
    } catch {
      /* 覚えられない環境では既定のまま */
    }
    return "ctrl";
  });
  const set = (k: SendKey) => {
    setKey(k);
    try {
      localStorage.setItem("banto.sendKey", k);
    } catch {
      /* 覚えられなくても、この画面では効く */
    }
  };
  return [key, set];
}

/** 押したキーが「送る」か。日本語入力の変換中の Enter は数えない。 */
function isSendKey(e: React.KeyboardEvent, key: SendKey): boolean {
  if (e.key !== "Enter" || e.nativeEvent.isComposing) return false;
  const ctrl = e.ctrlKey || e.metaKey;
  switch (key) {
    case "ctrl":
      return ctrl && !e.shiftKey && !e.altKey;
    case "enter":
      return !ctrl && !e.shiftKey && !e.altKey;
    case "shift":
      return e.shiftKey && !ctrl && !e.altKey;
    case "alt":
      return e.altKey && !ctrl && !e.shiftKey;
  }
}

/** 画面の色（自動・ライト・ダーク）。選んだものはこの端末に覚えておく。 */
/** 右の欄（番頭・様子）の幅。かんばんとの境目をドラッグして変え、次に開いたときも使う。 */
const SIDE_KEY = "banto.sideWidth";
const SIDE_MIN = 340;
/** かんばんに残す幅（3列が並ぶ最低限） */
const BOARD_MIN = 3 * 180 + 40;
function clampSide(w: number): number {
  return Math.round(Math.max(SIDE_MIN, Math.min(w, window.innerWidth - BOARD_MIN)));
}
function defaultSide(): number {
  return clampSide(window.innerWidth * 0.4);
}
const SEEN_KEY = "banto.cardSeen";

/**
 * カードごとの会話の既読（この画面だけの覚え）。カードを開くか、チャットをそのカードに絞ったときに既読にする。
 * 初めて使うときは、それまでの会話をすべて既読とみなす（前の版の会話で数が溢れないように）。
 */
function useCardSeen(chat: ChatEntry[] | undefined): [(card: number) => number, (card: number) => void] {
  const lastId = chat?.length ? chat[chat.length - 1].id : 0;
  const [seen, setSeen] = useState<{ base: number; cards: Record<string, number> } | null>(() => {
    try {
      const v = JSON.parse(localStorage.getItem(SEEN_KEY) ?? "null");
      if (v && typeof v.base === "number" && v.cards && typeof v.cards === "object") return v;
    } catch {
      /* 読めなければ、初めてとして扱う */
    }
    return null;
  });
  const save = (v: { base: number; cards: Record<string, number> }) => {
    setSeen(v);
    try {
      localStorage.setItem(SEEN_KEY, JSON.stringify(v));
    } catch {
      /* 保存できなくても、今の画面では効く */
    }
  };
  useEffect(() => {
    if (!seen && chat) save({ base: lastId, cards: {} });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [seen, chat]);
  const unread = (card: number) => {
    if (!seen || !chat) return 0;
    const from = seen.cards[card] ?? seen.base;
    return chat.filter((c) => c.card === card && c.from !== "master" && c.id > from).length;
  };
  const markSeen = (card: number) => {
    const cur = seen ?? { base: lastId, cards: {} };
    if ((cur.cards[card] ?? cur.base) >= lastId) return;
    save({ ...cur, cards: { ...cur.cards, [card]: lastId } });
  };
  return [unread, markSeen];
}

function useSideWidth(): [number, (w: number) => void, () => void] {
  const [w, setW] = useState<number>(() => {
    try {
      const v = Number(localStorage.getItem(SIDE_KEY));
      if (v > 0) return clampSide(v);
    } catch {
      /* 保存できない環境では既定の幅 */
    }
    return defaultSide();
  });
  useEffect(() => {
    const f = () => setW((x) => clampSide(x));
    window.addEventListener("resize", f);
    return () => window.removeEventListener("resize", f);
  }, []);
  const set = useCallback((v: number) => {
    const c = clampSide(v);
    setW(c);
    try {
      localStorage.setItem(SIDE_KEY, String(c));
    } catch {
      /* 保存できなくても、今の画面では効く */
    }
  }, []);
  const reset = useCallback(() => {
    setW(defaultSide());
    try {
      localStorage.removeItem(SIDE_KEY);
    } catch {
      /* 同上 */
    }
  }, []);
  return [w, set, reset];
}

/** かんばんと右の欄の境目。ドラッグ・矢印キーで幅を変え、ダブルクリックで既定に戻す。 */
function SideSplitter({ width, onChange, onReset }: { width: number; onChange: (w: number) => void; onReset: () => void }) {
  const [drag, setDrag] = useState(false);
  return (
    <div
      className={`splitter${drag ? " dragging" : ""}`}
      role="separator"
      aria-orientation="vertical"
      aria-label="番頭の欄の幅"
      aria-valuenow={width}
      tabIndex={0}
      title="ドラッグで幅を変える（ダブルクリックで元に戻す）"
      onPointerDown={(e) => {
        e.preventDefault();
        (e.target as HTMLElement).setPointerCapture(e.pointerId);
        setDrag(true);
      }}
      onPointerMove={(e) => {
        if (drag) onChange(window.innerWidth - e.clientX);
      }}
      onPointerUp={() => setDrag(false)}
      onPointerCancel={() => setDrag(false)}
      onDoubleClick={onReset}
      onKeyDown={(e) => {
        if (e.key === "ArrowLeft") onChange(width + 40);
        if (e.key === "ArrowRight") onChange(width - 40);
      }}
    />
  );
}

function useTheme(): [Theme, (t: Theme) => void] {
  const [theme, setTheme] = useState<Theme>(() => {
    try {
      const t = localStorage.getItem("banto.theme");
      if (t === "light" || t === "dark" || t === "auto") return t;
    } catch {
      /* 保存できない環境では自動のまま */
    }
    return "auto";
  });
  useEffect(() => {
    const root = document.documentElement;
    if (theme === "auto") delete root.dataset.theme;
    else root.dataset.theme = theme;
    try {
      localStorage.setItem("banto.theme", theme);
    } catch {
      /* 覚えられなくても表示は変わる */
    }
  }, [theme]);
  return [theme, setTheme];
}

/**
 * カードが列や順番を移ったとき、前の位置から今の位置へ滑らせる（FLIP）。
 * 描き直した直後に、カードごとの前の位置との差だけ戻して表示し、そこから元へ動かす。
 */
function useCardMotion(container: RefObject<HTMLElement | null>, dep: unknown) {
  const prev = useRef(new Map<string, { x: number; y: number }>());
  useLayoutEffect(() => {
    const root = container.current;
    if (!root) return;
    const reduce = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    const next = new Map<string, { x: number; y: number }>();
    let crossing = 0;
    root.querySelectorAll<HTMLElement>(".card[data-id]").forEach((el) => {
      const id = el.dataset.id!;
      // 動いている途中の見た目（transform）に左右されないよう、配置の上の位置で比べる
      const now = layoutPos(el, root);
      next.set(id, now);
      if (reduce || prev.current.size === 0) return;
      const before = prev.current.get(id);
      if (!before) {
        el.animate(
          [
            { opacity: 0, transform: "scale(0.96)" },
            { opacity: 1, transform: "none" },
          ],
          { duration: 220, easing: "ease-out" },
        );
        return;
      }
      const dx = before.x - now.x;
      const dy = before.y - now.y;
      if (Math.abs(dx) < 1 && Math.abs(dy) < 1) return;
      // 列をまたぐときは、持ち上げたように少し大きくして影を濃くし、ほかの列より手前に出す
      const far = Math.abs(dx) > 1;
      const base = getComputedStyle(el).boxShadow;
      const lift = far ? getComputedStyle(root).getPropertyValue("--shadow-lift").trim() || base : base;
      if (far) {
        crossing++;
        el.classList.add("moving");
      }
      const a = el.animate(
        [
          { transform: `translate(${dx}px, ${dy}px)${far ? " scale(1.03)" : ""}`, boxShadow: lift },
          { transform: "none", boxShadow: base },
        ],
        { duration: far ? 380 : 240, easing: "cubic-bezier(0.2, 0.8, 0.2, 1)" },
      );
      if (far) {
        // 列の枠で切れないよう、動いている間だけ列のはみ出しを見せる
        root.classList.add("moving");
        const done = () => {
          el.classList.remove("moving");
          if (--crossing === 0) root.classList.remove("moving");
        };
        a.onfinish = done;
        a.oncancel = done;
      }
    });
    prev.current = next;
  }, [container, dep]);
}

/** 要素の、container から見た配置の上の位置（transform を含めず、スクロールは差し引く）。 */
function layoutPos(el: HTMLElement, container: HTMLElement): { x: number; y: number } {
  let x = 0;
  let y = 0;
  let n: HTMLElement | null = el;
  while (n && n !== container) {
    x += n.offsetLeft;
    y += n.offsetTop;
    const parent = n.offsetParent as HTMLElement | null;
    // offsetParent までの間にあるスクロールする要素のずれを差し引く
    for (let p: HTMLElement | null = n.parentElement; p && p !== parent; p = p.parentElement) {
      x -= p.scrollLeft;
      y -= p.scrollTop;
    }
    n = parent;
  }
  return { x, y };
}

export default function App() {
  const [ov, setOv] = useState<Overview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [term, setTerm] = useState<string | null>(null);
  const [sideTab, setSideTab] = useState<"chat" | "status">("chat");
  const [sideWidth, setSideWidth, resetSideWidth] = useSideWidth();
  const [detail, setDetail] = useState<Card | null>(null);
  const [ask, setAsk] = useState<Ask | null>(null);
  const [busy, setBusy] = useState(false);
  const [theme, setTheme] = useTheme();
  const [sendKey, setSendKey] = useSendKey();
  const [setupOpen, setSetupOpen] = useState(false);
  const [archiveOpen, setArchiveOpen] = useState(false);
  const [archiveRev, setArchiveRev] = useState(0);
  const [update, setUpdate] = useState<UpdateState | null>(null);
  useEffect(() => {
    const load = () => api.updateState().then(setUpdate).catch(() => {});
    load();
    const un = onUpdateChanged(load);
    return () => {
      un.then((f) => f());
    };
  }, []);
  const setupChecked = useRef(false);
  const boardRef = useRef<HTMLElement>(null);
  useCardMotion(boardRef, ov);

  const refresh = useCallback(() => {
    api.overview().then(setOv).catch((e) => setError(String(e)));
  }, []);

  useEffect(() => {
    refresh();
    const un = onOverviewChanged(refresh);
    const t = setInterval(refresh, 5000);
    return () => {
      un.then((f) => f());
      clearInterval(t);
    };
  }, [refresh]);

  const run = useCallback(
    async (f: () => Promise<unknown>) => {
      setBusy(true);
      setError(null);
      try {
        await f();
      } catch (e) {
        setError(String(e));
      } finally {
        setBusy(false);
        refresh();
      }
    },
    [refresh],
  );

  // 最初に読み込んだとき、設定が足りなければ設定の画面を開く
  useEffect(() => {
    if (ov && !setupChecked.current) {
      setupChecked.current = true;
      if (!ov.token_set) setSetupOpen(true);
    }
  }, [ov]);

  const live = useMemo(() => new Map((ov?.sessions ?? []).map((s) => [s.name, s])), [ov]);
  const approvalByCard = useMemo(
    () => new Map((ov?.approvals ?? []).filter((a) => a.card !== null).map((a) => [a.card!, a])),
    [ov],
  );
  const browserWaitByCard = useMemo(
    () => new Map((ov?.browser_waits ?? []).filter((w) => w.card !== null).map((w) => [w.card!, w])),
    [ov],
  );
  const [unread, markSeen] = useCardSeen(ov?.chat);
  const voice = useVoice(ov?.chat);
  // 開いているカードの会話は、届いたそばから既読にする
  useEffect(() => {
    if (detail) markSeen(detail.id);
  });
  const cardIds = useMemo(() => new Set(ov?.card_ids ?? []), [ov]);
  const openCard = useCallback(
    (id: number) => {
      const c = ov?.cards.find((x) => x.id === id);
      if (c) setDetail(c);
      else
        api
          .cardGet(id)
          .then(setDetail)
          .catch((e) => setError(String(e)));
    },
    [ov],
  );
  // ワーカーの名前から、そのワーカーのカードを引く（動いているワーカーのカード。いなければ、担当にその名前があるカードの新しいもの）
  const workerCards = useMemo(() => {
    const m = new Map<string, number>();
    for (const c of [...(ov?.cards ?? [])].sort((a, b) => a.updated_at.localeCompare(b.updated_at))) {
      if (c.assignee) m.set(c.assignee, c.id);
    }
    for (const s of ov?.sessions ?? []) {
      if (s.role === "worker" && s.card !== null) m.set(s.name, s.card);
    }
    return m;
  }, [ov]);
  const cardLinks = useMemo<CardLinks>(
    () => ({ has: (id) => cardIds.has(id), open: openCard, worker: (name) => workerCards.get(name) ?? null }),
    [cardIds, openCard, workerCards],
  );
  const browserFront = (w: BrowserWait) => run(() => api.browserFront(w.worker));
  const browserDone = (w: BrowserWait) => run(() => api.browserDone(w.worker));

  if (!ov) {
    return <div className="loading">{error ?? "読み込み中…"}</div>;
  }
  const manager = live.get("manager");
  // あなた待ち: 「あなた待ち」の列のカードと、カードの無い承認待ち（チャットに出る作業種別の登録など）
  const waiting =
    ov.cards.filter((c) => c.column === "waiting_you").length +
    ov.approvals.filter((a) => a.card === null).length +
    // カードの無い準備（manager など）の入力待ち。カードがあれば、そのカードが「あなた待ち」に入っている
    ov.sessions.filter((s) => s.preparing === "waiting" && s.card === null).length;

  return (
    <CardLinkContext.Provider value={cardLinks}>
    <VoiceContext.Provider value={voice}>
    <div className="app">
      <header className="top">
        <div className="brand">
          <img className="logo" src={logo} alt="" aria-hidden />
          <span>banto</span>
        </div>
        <div className="top-status">
          {waiting > 0 ? (
            <span className="pill alert">あなた待ち {waiting} 件</span>
          ) : (
            <span className="pill calm">あなた待ちはありません</span>
          )}
        </div>
        <div className="top-actions">
          <div className="theme-switch" role="radiogroup" aria-label="画面の色">
            {THEMES.map((t) => (
              <button
                key={t.id}
                role="radio"
                aria-checked={theme === t.id}
                className={theme === t.id ? "on" : ""}
                onClick={() => setTheme(t.id)}
              >
                {t.label}
              </button>
            ))}
          </div>
          {!manager && (
            <button
              className="btn"
              disabled={busy || !ov.manager_configured}
              title={ov.manager_configured ? "" : "規則ファイルの manager.workdir を設定してください"}
              onClick={() => run(api.startManager)}
            >
              manager を起動
            </button>
          )}
          <button className="btn" onClick={() => setArchiveOpen(true)}>
            アーカイブ
          </button>
          <button className="btn" onClick={() => setSetupOpen(true)}>
            設定
          </button>
        </div>
      </header>

      {update?.status === "ready" && (
        <div className="banner update">
          新しい版 v{update.latest} の準備ができました（今は v{update.current}）。番頭とワーカーは動いたままで、アプリだけが起動し直します。
          <button className="btn small primary" onClick={() => run(api.updateApply)}>
            再起動して更新
          </button>
          {update.url && (
            <button className="btn small ghost" onClick={() => openUrl(update.url!)}>
              変更点
            </button>
          )}
        </div>
      )}
      {!ov.token_set && (
        <div className="banner warn">
          Claude Code のトークンが未設定です。
          <button className="btn small" onClick={() => setSetupOpen(true)}>設定を開く</button>
        </div>
      )}
      {ov.rules_error && (
        <div className="banner error">
          規則ファイルを読めないため、配達と依頼の実行を止めています: {ov.rules_error}
        </div>
      )}
      {error && (
        <div className="banner error" onClick={() => setError(null)}>
          {error}
        </div>
      )}

      <main className="main">
        <section
          className="board"
          aria-label="かんばん"
          ref={boardRef}
          style={{ gridTemplateColumns: `repeat(${ov.columns.length}, minmax(180px, 1fr))` }}
        >
          {ov.columns.map((col) => (
            <Column
              key={col.id}
              id={col.id}
              label={col.label}
              cards={ov.cards.filter((c) => c.column === col.id)}
              live={live}
              approvals={approvalByCard}
              browserWaits={browserWaitByCard}
              unread={unread}
              onDrop={(card) => run(() => api.moveCard(card, col.id))}
              onOpen={setDetail}
            />
          ))}
        </section>
        <PreparingIndicator cards={ov.cards.filter((c) => c.column === "inbox" || c.column === "arranging")} onOpen={setDetail} />

        <SideSplitter width={sideWidth} onChange={setSideWidth} onReset={resetSideWidth} />
        <aside className="side" style={{ width: sideWidth }}>
          <div className="side-tabs" role="tablist">
            <button role="tab" aria-selected={sideTab === "chat"} className={sideTab === "chat" ? "on" : ""} onClick={() => setSideTab("chat")}>
              番頭
            </button>
            <button role="tab" aria-selected={sideTab === "status"} className={sideTab === "status" ? "on" : ""} onClick={() => setSideTab("status")}>
              様子
            </button>
          </div>
          {sideTab === "chat" ? (
            <ChatPanel
              sendKey={sendKey}
              chat={ov.chat}
              cards={ov.cards}
              onSeen={markSeen}
              approvals={ov.approvals.filter((a) => a.card === null)}
              browserWaits={ov.browser_waits}
              onBrowserFront={browserFront}
              onBrowserDone={browserDone}
              manager={manager}
              managerModel={ov.manager_model}
              onModel={(x) => run(() => api.setManagerModel(x))}
              tokenSet={ov.token_set}
              onSend={(t, c, q) => api.chatSend(t, c, q).finally(refresh)}
              onTerm={() => setTerm("manager")}
              onApprove={(a) => run(() => api.approve(a.id))}
              onReject={(a) =>
                setAsk({
                  title: "依頼を却下する",
                  label: "却下の理由（manager に伝わります）",
                  onOk: (t) => api.reject(a.id, t),
                })
              }
            />
          ) : (
          <div className="side-scroll">
          <h2>セッション</h2>
          {ov.sessions.length === 0 && <p className="muted">動いているセッションはありません。</p>}
          <ul className="sessions">
            {ov.sessions.map((s) => (
              <SessionRow
                key={s.name}
                s={s}
                onTerm={() => setTerm(s.name)}
                onStop={() =>
                  setAsk({
                    title: `${s.name} を止める`,
                    label: "確認のため、止めるセッションの名前を入力してください",
                    onOk: async (t) => {
                      if (t.trim() !== s.name) throw new Error("名前が一致しません");
                      await api.stopSession(s.name);
                    },
                  })
                }
              />
            ))}
          </ul>

          <h2>記録</h2>
          <ol className="log">
            {ov.log.map((l, i) => (
              <li key={i}>
                <time>{l.at.slice(11, 16)}</time> {l.text}
              </li>
            ))}
          </ol>
          <p className="muted small">
            規則ファイル: <code>{ov.rules_path}</code>
          </p>
          </div>
          )}
        </aside>
      </main>

      {archiveOpen && <ArchiveDialog rev={archiveRev} onClose={() => setArchiveOpen(false)} onOpen={setDetail} onChanged={refresh} />}
      {setupOpen && (
        <SetupDialog onClose={() => setSetupOpen(false)} onSaved={refresh} sendKey={sendKey} onSendKey={setSendKey} />
      )}
      {detail && (
        <CardDialog
          card={ov.cards.find((c) => c.id === detail.id) ?? detail}
          approval={approvalByCard.get(detail.id)}
          browserWait={browserWaitByCard.get(detail.id)}
          onBrowserFront={browserFront}
          onBrowserDone={browserDone}
          sendKey={sendKey}
          tokenSet={ov.token_set}
          manager={manager}
          lastManagerId={Math.max(0, ...ov.chat.filter((c) => c.from === "manager").map((c) => c.id))}
          chatRev={ov.chat.length ? ov.chat[ov.chat.length - 1].id : 0}
          onChatSent={refresh}
          worker={(() => {
            const c = ov.cards.find((x) => x.id === detail.id) ?? detail;
            return c.assignee ? live.get(c.assignee) : undefined;
          })()}
          onTerm={(name) => {
            setDetail(null);
            setTerm(name);
          }}
          onApprove={(a) => run(() => api.approve(a.id))}
          onReject={(a) =>
            setAsk({
              title: "依頼を却下する",
              label: "却下の理由（manager に伝わります）",
              onOk: (t) => api.reject(a.id, t),
            })
          }
          onDone={(c) => {
            setDetail(null);
            run(() => api.moveCard(c.id, "done"));
          }}
          onSendBack={(c) =>
            setAsk({
              title: `#${c.id} を差し戻す`,
              label: "差し戻しの理由（manager に伝わります）",
              onOk: (t) => api.sendBack(c.id, t),
            })
          }
          onClose={() => setDetail(null)}
          onDeleted={() => {
            setArchiveRev((n) => n + 1);
            refresh();
          }}
        />
      )}
      {ask && <AskDialog ask={ask} onClose={() => setAsk(null)} onError={setError} after={refresh} />}
      {term && <TerminalPane name={term} onClose={() => setTerm(null)} />}
    </div>
    </VoiceContext.Provider>
    </CardLinkContext.Provider>
  );
}

/** 受付・手配中のカード（まだワーカーが動いていないもの）を、かんばんの左下に小さく出す。列にはしない。 */
function PreparingIndicator({ cards, onOpen }: { cards: Card[]; onOpen: (c: Card) => void }) {
  const [open, setOpen] = useState(true);
  if (cards.length === 0) return null;
  return (
    <div className="preparing" role="status" aria-live="polite">
      <button className="preparing-head" onClick={() => setOpen(!open)} aria-expanded={open}>
        <span className="spinner" aria-hidden />
        準備中 {cards.length} 件
        <span className="preparing-toggle" aria-hidden>{open ? "▾" : "▸"}</span>
      </button>
      {open && (
        <ul className="preparing-list">
          {cards.map((c) => (
            <li key={c.id}>
              <button onClick={() => onOpen(c)} title={c.note ?? undefined}>
                <span>
                  <span className="card-id">#{c.id}</span> {c.title}
                </span>
                <span className="preparing-state">{c.column === "inbox" ? "番頭が手配を考えています" : "ワーカーを用意しています"}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function Column(props: {
  id: ColumnId;
  label: string;
  cards: Card[];
  live: Map<string, SessionView>;
  approvals: Map<number, Approval>;
  browserWaits: Map<number, BrowserWait>;
  unread: (card: number) => number;
  onDrop: (card: number) => void;
  onOpen: (c: Card) => void;
}) {
  const [over, setOver] = useState(false);
  return (
    <div
      className={`col col-${props.id}${over ? " over" : ""}`}
      onDragOver={(e) => {
        e.preventDefault();
        setOver(true);
      }}
      onDragLeave={() => setOver(false)}
      onDrop={(e) => {
        setOver(false);
        const id = Number(e.dataTransfer.getData("text/plain"));
        if (id) props.onDrop(id);
      }}
    >
      <div className="col-head">
        <span>{props.label}</span>
        <span className="col-head-right">
          <span className="count">{props.cards.length}</span>
        </span>
      </div>
      <div className="col-body">
        {props.cards.map((c) => {
          const a = props.approvals.get(c.id);
          const worker = c.assignee ? props.live.get(c.assignee) : undefined;
          // このカードで動いているワーカー。いなければ、manager が書いた担当を出す
          const workers = [...props.live.values()].filter((s) => s.role === "worker" && s.card === c.id);
          if (worker && !workers.includes(worker)) workers.unshift(worker);
          return (
            <article
              key={c.id}
              data-id={c.id}
              className="card"
              draggable
              onDragStart={(e) => e.dataTransfer.setData("text/plain", String(c.id))}
              onClick={() => props.onOpen(c)}
              onKeyDown={(e) => e.key === "Enter" && props.onOpen(c)}
              tabIndex={0}
              role="button"
              aria-label={`#${c.id} ${c.title}`}
            >
              <div className="card-top">
                <span className="card-id">#{c.id}</span>
                {c.source && <span className="tag">{c.source}</span>}
                {a && <span className="tag need">承認待ち</span>}
                {props.browserWaits.has(c.id) && <span className="tag need">ブラウザー操作待ち</span>}
                {worker?.preparing === "waiting" && <span className="tag need">入力待ち</span>}
                {props.unread(c.id) > 0 && (
                  <span className="tag unread" title="まだ見ていない、このカードの会話">
                    新着 {props.unread(c.id)}
                  </span>
                )}
              </div>
              <div className="card-title">{c.title}</div>
              {workers.length > 0 ? (
                <div className="card-workers">
                  {workers.map((w) => (
                    <span key={w.name} className="card-worker" title={`${w.name}: ${w.state_label}`}>
                      <span className={`dot state-${w.preparing === "waiting" ? "waiting" : (w.state ?? "start")}`} />
                      {w.name}
                    </span>
                  ))}
                </div>
              ) : (
                c.assignee && (
                  <div className="card-workers">
                    <span className="card-worker muted" title="担当（いまは動いていない）">{c.assignee}</span>
                  </div>
                )
              )}
            </article>
          );
        })}
      </div>
    </div>
  );
}

function SessionRow({ s, onTerm, onStop }: { s: SessionView; onTerm: () => void; onStop: () => void }) {
  return (
    <li className={`session${s.preparing === "waiting" ? " needs-you" : ""}`}>
      <div className="session-line">
        <span className={`dot state-${s.preparing === "waiting" ? "waiting" : (s.state ?? "start")}`} />
        <strong>{s.name}</strong>
        <span className="muted">{s.state_label}</span>
        {s.unread > 0 && <span className="pill small">未読 {s.unread}</span>}
      </div>
      {s.detail && <div className="session-detail">{s.detail}</div>}
      <div className="session-sub muted small">
        {s.profile}・{s.workdir}
        {s.model && ` ・ ${s.model}`}
        {s.card !== null && ` ・ #${s.card}`}
        {s.host_line !== null && ` ・ ホストの内線 ${s.host_line}`}
      </div>
      <div className="session-actions">
        <button
          className={`btn small${s.preparing === "waiting" ? " primary" : ""}`}
          onClick={onTerm}
          title={s.preparing ? "コンテナの準備（koya run）の端末につなぐ。聞かれたことに答えられる" : "セッションの画面につなぐ"}
        >
          {s.preparing === "waiting" ? "画面で答える" : "画面"}
        </button>
        <button className="btn small danger" onClick={onStop}>止める</button>
      </div>
    </li>
  );
}

function Modal({
  title,
  onClose,
  children,
  wide,
  className,
  keepOnBackdrop,
  bare,
  closeX,
}: {
  title: string;
  onClose: () => void;
  children: React.ReactNode;
  wide?: boolean;
  /** 幅などを変えるときの、追加のクラス */
  className?: string;
  /** 外側をクリックしても閉じない（入力の途中で失わないように） */
  keepOnBackdrop?: boolean;
  /** 見出し（title）を出さない（中で自分で出すとき。title は読み上げソフト向けの名前に使う） */
  bare?: boolean;
  /** 右上に閉じるボタン（×）を出す（大きな画面で、下の「閉じる」まで探さなくてよいように） */
  closeX?: boolean;
}) {
  useEffect(() => {
    const f = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", f);
    return () => window.removeEventListener("keydown", f);
  }, [onClose]);
  return (
    <div className="modal-back" onMouseDown={keepOnBackdrop ? undefined : onClose}>
      <div className={["modal", wide && "wide", className].filter(Boolean).join(" ")} role="dialog" aria-label={title} onMouseDown={(e) => e.stopPropagation()}>
        {closeX && (
          <button type="button" className="modal-x" aria-label="閉じる" title="閉じる（Esc）" onClick={onClose}>
            ×
          </button>
        )}
        {!bare && <h3>{title}</h3>}
        {children}
      </div>
    </div>
  );
}

/** 版と自動アップデートの状態。 */
function UpdateInfo() {
  const [u, setU] = useState<UpdateState | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api.updateState().then(setU).catch(() => {});
  }, []);
  if (!u) return null;
  const label: Record<UpdateState["status"], string> = {
    idle: "まだ確かめていません",
    checking: "確かめています…",
    up_to_date: "最新です",
    downloading: `v${u.latest} をダウンロードしています…`,
    ready: `v${u.latest} の準備ができました（画面の上の「再起動して更新」で入れ替わります）`,
    error: `確かめられませんでした: ${u.message ?? ""}`,
    unsupported: u.latest
      ? `v${u.latest} があります（この環境では自動で入れ替えられません。リリースのページから入れてください）`
      : "この環境では自動で入れ替えられません（Windows の banto.exe だけ）",
  };
  return (
    <div className="update-info">
      <dl className="paths">
        <dt>版</dt>
        <dd>v{u.current}</dd>
        <dt>自動アップデート</dt>
        <dd>
          {label[u.status]}
          {u.checked_at && <span className="muted small">（{u.checked_at} に確認。起動時と6時間ごとに確かめます）</span>}
        </dd>
      </dl>
      <div className="update-actions">
        <button
          className="btn small"
          disabled={busy}
          onClick={async () => {
            setBusy(true);
            try {
              setU(await api.updateCheck());
            } finally {
              setBusy(false);
            }
          }}
        >
          {busy ? "確かめています…" : "今すぐ確かめる"}
        </button>
        {u.url && (
          <button className="btn small ghost" onClick={() => openUrl(u.url!)}>
            リリースのページ
          </button>
        )}
      </div>
    </div>
  );
}

/** 承認を求める依頼。要点と承認が要る理由を見せ、ワーカーへの指示は畳んでおく。 */
function ApprovalText({ a, className, open }: { a: Approval; className: string; open?: boolean }) {
  const { summary, detail } = summarizeRequest(a.request);
  return (
    <div className={`approval-text ${className}`}>
      <div className="ap-summary">{summary}</div>
      {a.reason && <div className="ap-reason">承認が要る理由: {a.reason}</div>}
      {detail && (
        <details className="ap-detail" open={open}>
          <summary>指示を見る（{detail.length} 字）</summary>
          <div className="ap-instruction">
            <RichText text={detail} />
          </div>
        </details>
      )}
    </div>
  );
}

/** ワーカーがブラウザーで人に任せた操作。 */
function BrowserWaitText({ w, className }: { w: BrowserWait; className: string }) {
  return (
    <div className={`approval-text ${className}`}>
      <div className="ap-summary">{w.worker} がブラウザーでの操作を頼んでいます</div>
      <div className="ap-reason">{w.reason}</div>
      <div className="muted small">banto が開いた Chrome で操作し、済んだら「済んだ」を押してください。</div>
    </div>
  );
}

const who = (from: string) => (from === "master" ? "あなた" : from === "manager" ? "番頭" : from);

/** チャットの1件。showCard なら、カードの話にそのカードを開くリンクを付ける。 */
/** チャットの見出しの、読み上げを入れる・切るボタン。 */
function VoiceToggle() {
  const v = useContext(VoiceContext);
  if (!v) return null;
  const failed = v.state.state === "failed" ? v.state.detail : null;
  return (
    <>
      <button
        className={`btn small ${v.on ? "voice-on" : "ghost"}${failed ? " voice-failed" : ""}`}
        aria-pressed={v.on}
        title={
          failed
            ? `読み上げを使えません: ${failed}（押すと切ります）`
            : v.on
              ? `番頭の返事を読み上げます（${VOICE_CREDIT}）。押すと切ります`
              : `番頭の返事を、${VOICE_CREDIT} の声で読み上げます（初めては VOICEVOX の取得に数分かかります）`
        }
        onClick={v.toggle}
      >
        {voiceLabel(v)}
      </button>
      {v.speaking && (
        <button className="btn small ghost" onClick={v.hush} title="今の読み上げをやめる">
          止める
        </button>
      )}
    </>
  );
}

/** 選択肢の記号（A, B, C…）。 */
const mark = (i: number) => String.fromCharCode(65 + (i % 26));

/** 1問の答え。選んだ選択肢の番号か、書いた文。どちらも無ければ番頭に任せる */
type QAnswer = { pick: number | null; text: string };

/** 答えを、番頭に届ける発言にする。 */
function answerText(qs: Question[], ans: QAnswer[]): string {
  const lines = qs.map((q, i) => {
    const a = ans[i];
    const t = a.text.trim();
    let v: string;
    if (a.pick !== null) v = `${mark(a.pick)}: ${q.options[a.pick]}${t ? `（${t}）` : ""}`;
    else if (t) v = t;
    else v = q.recommended !== undefined ? `おまかせ（推奨の ${mark(q.recommended)}: ${q.options[q.recommended]}）` : "おまかせ";
    return `${i + 1}. ${q.text} → ${v}`;
  });
  return `質問への回答:\n${lines.join("\n")}`;
}

/** 番頭の質問（ask_master）。1問ずつ枠に分け、選択肢を押して選び、まとめて答える。推奨は最初から選んでおく。 */
function QuestionForm({ c, answered, onAnswer }: { c: ChatEntry; answered: boolean; onAnswer?: (text: string) => Promise<unknown> }) {
  const qs = c.questions ?? [];
  const at = c.text.indexOf("## 1. ");
  const intro = at > 0 ? c.text.slice(0, at).trim() : "";
  const [ans, setAns] = useState<QAnswer[]>(() => qs.map((q) => ({ pick: q.recommended ?? null, text: "" })));
  const [sent, setSent] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const done = answered || sent;
  const set = (i: number, a: Partial<QAnswer>) => setAns(ans.map((x, k) => (k === i ? { ...x, ...a } : x)));
  const submit = async () => {
    if (!onAnswer || busy) return;
    setBusy(true);
    setErr(null);
    try {
      await onAnswer(answerText(qs, ans));
      setSent(true);
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="msg-body qa">
      {intro && (
        <div className="qa-intro">
          <RichText text={intro} />
        </div>
      )}
      {qs.map((q, i) => (
        <fieldset key={i} className="qa-item" disabled={done}>
          <legend className="qa-q">
            <span className="qa-num">{i + 1}</span>
            {q.text}
          </legend>
          {q.options.length > 0 && (
            <div className="qa-options" role="radiogroup" aria-label={q.text}>
              {q.options.map((o, k) => (
                <button
                  key={k}
                  type="button"
                  role="radio"
                  aria-checked={ans[i].pick === k}
                  className={`qa-option${ans[i].pick === k ? " on" : ""}`}
                  onClick={() => set(i, { pick: ans[i].pick === k ? null : k })}
                >
                  <span className="qa-mark">{mark(k)}</span>
                  <span>{o}</span>
                  {q.recommended === k && <span className="qa-rec">推奨</span>}
                </button>
              ))}
            </div>
          )}
          {q.note && <div className="qa-note">{q.note}</div>}
          {!done && (
            <input
              className="qa-text"
              value={ans[i].text}
              placeholder={q.options.length ? "補足や、ほかの答え（任意）" : "答えを書く（空なら番頭に任せる）"}
              onChange={(e) => set(i, { text: e.target.value })}
            />
          )}
        </fieldset>
      ))}
      {err && <p className="form-error">{err}</p>}
      <div className="qa-actions">
        {done ? (
          <span className="muted small">答えました</span>
        ) : (
          <>
            <span className="muted small">推奨を選んであります。選ばず空のままの問いは、番頭に任せます</span>
            <button className="btn small primary" disabled={!onAnswer || busy} onClick={submit}>
              {busy ? "送っています…" : "まとめて答える"}
            </button>
          </>
        )}
      </div>
    </div>
  );
}

/** その質問に、質問の欄から答えた発言があるか（ほかの質問への答えや、ふつうの発言では閉じない）。 */
const answeredLater = (list: ChatEntry[], c: ChatEntry) => list.some((x) => x.from === "master" && x.answers === c.id);

function ChatItem({
  c,
  showCard,
  answered = false,
  onAnswer,
}: {
  c: ChatEntry;
  showCard: boolean;
  answered?: boolean;
  onAnswer?: (text: string) => Promise<unknown>;
}) {
  const links = useContext(CardLinkContext);
  const voice = useContext(VoiceContext);
  const canSpeak = c.from === "manager" && voice?.on && voice.state.state === "ready";
  const app = c.from === "banto";
  const tag = showCard && c.card !== null && links ? <CardLink id={c.card} links={links} className="msg-card" /> : null;
  return (
    <li className={`msg from-${c.from === "master" ? "me" : app ? "app" : "them"}${app && c.text.includes("\n") ? " long" : ""}`}>
      {app ? (
        tag && <div className="msg-meta">{tag}</div>
      ) : (
        <div className="msg-meta">
          {tag}
          {who(c.from)} <time>{c.at.slice(11, 16)}</time>
          {canSpeak && (
            <button className="msg-speak" title="この返事を読み上げる" onClick={() => voice.speak(c.text)}>
              読む
            </button>
          )}
        </div>
      )}
      {app ? (
        <AppNotice text={c.text} />
      ) : c.from === "master" ? (
        <div className="msg-body plain">
          <PlainText text={c.text} />
        </div>
      ) : c.questions?.length ? (
        <QuestionForm c={c} answered={answered} onAnswer={onAnswer} />
      ) : (
        <div className="msg-body rich">
          <RichText text={c.text} />
        </div>
      )}
    </li>
  );
}

/** 経過時間（m:ss か h:mm:ss）。 */
function elapsed(from: string, now: number): string {
  const t = new Date(from.replace(" ", "T")).getTime();
  const s = Math.max(0, Math.floor((now - t) / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

/** あなたの最後の発言に、番頭がまだ答えていなければ、その発言。 */
function unanswered(view: ChatEntry[], lastManagerId: number): ChatEntry | undefined {
  for (let i = view.length - 1; i >= 0; i--) {
    if (view[i].from === "master") return view[i].id > lastManagerId ? view[i] : undefined;
  }
  return undefined;
}

/**
 * あなたの発言に番頭がまだ答えていないあいだ、チャットの一番下に出す吹き出し。
 * 経過時間と、番頭の今の動き（hook で残した、使っている道具）を出す。まだ受け取っていなければ、そう出す。
 */
function ThinkingBubble({ since, manager }: { since: ChatEntry; manager: SessionView | undefined }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);
  const time = elapsed(since.at, now);
  let head: string;
  let sub: string | null = null;
  let busy = true;
  if (!manager) {
    // 話しかけると起動するので、ここに来るのは起動できなかったか、止まったとき
    head = "番頭が動いていません";
    sub = "上の「manager を起動」で起動するか、もう一度話しかけてください";
    busy = false;
  } else if (manager.preparing) {
    head = "番頭のコンテナを準備しています…";
    sub = manager.preparing === "waiting" ? "準備が、あなたの入力を待っています（「様子」タブの「画面」から答えてください）" : null;
  } else if (manager.state === "waiting") {
    head = "番頭が、あなたの確認を待っています";
    sub = manager.detail ?? "番頭の「画面」を開いて答えてください";
    busy = false;
  } else if (manager.state === "working") {
    head = "番頭が考えています…";
    sub = manager.unread > 0 ? `${manager.detail ?? "ほかのことをしています"}（あなたの発言は、そのあと読みます）` : (manager.detail ?? "考えています");
  } else if (manager.unread > 0) {
    head = "番頭に届けました（読むのを待っています）";
  } else {
    head = "番頭は受け取りましたが、まだ返事をしていません";
    busy = false;
  }
  return (
    <li className="msg from-them thinking" aria-live="polite">
      <div className="msg-body">
        <div className="thinking-head">
          {busy && (
            <span className="thinking-dots" aria-hidden>
              <i />
              <i />
              <i />
            </span>
          )}
          <span>{head}</span>
          <time>{time}</time>
        </div>
        {sub && <div className="thinking-sub">{sub}</div>}
      </div>
    </li>
  );
}

/** チャットの入力欄。番頭の欄と、カードを開いた画面で使う。 */
function ChatInput(props: {
  sendKey: SendKey;
  tokenSet: boolean;
  placeholder: string;
  rows?: number;
  onSend: (text: string) => Promise<unknown>;
  onSending?: (b: boolean) => void;
}) {
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const send = async () => {
    const t = text.trim();
    if (!t || sending) return;
    setSending(true);
    props.onSending?.(true);
    setErr(null);
    try {
      await props.onSend(t);
      setText("");
    } catch (e) {
      setErr(String(e));
    } finally {
      setSending(false);
      props.onSending?.(false);
    }
  };
  const k = SEND_KEYS.find((x) => x.id === props.sendKey)!;
  return (
    <>
      {err && <p className="form-error">{err}</p>}
      <div className="chat-input">
        <textarea
          rows={props.rows ?? 3}
          value={text}
          placeholder={props.tokenSet ? `${props.placeholder}（${k.label} で送る、${k.newline} で改行）` : "先に「設定」でトークンを入れてください"}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (isSendKey(e, props.sendKey)) {
              e.preventDefault();
              send();
            }
          }}
        />
        <button className="btn primary" disabled={!text.trim() || sending} onClick={send}>
          送る
        </button>
      </div>
    </>
  );
}

type ChatFilter = "all" | "general" | number;

/** 番頭（manager）とのチャット。あなたの言葉は manager の受け取り箱へ、manager の返事はここに出る。
 * 上の札で、カードごと・全体の話に絞れる。カードに絞って書くと、そのカードの話として届く。 */
function ChatPanel(props: {
  chat: ChatEntry[];
  cards: Card[];
  onSeen: (card: number) => void;
  approvals: Approval[];
  manager: SessionView | undefined;
  sendKey: SendKey;
  managerModel: string | null;
  onModel: (model: string | null) => void;
  tokenSet: boolean;
  onSend: (text: string, card: number | null, answering?: number) => Promise<unknown>;
  onTerm: () => void;
  onApprove: (a: Approval) => void;
  onReject: (a: Approval) => void;
  browserWaits: BrowserWait[];
  onBrowserFront: (w: BrowserWait) => void;
  onBrowserDone: (w: BrowserWait) => void;
}) {
  const [sending, setSending] = useState(false);
  const [filter, setFilter] = useState<ChatFilter>("all");
  const list = useRef<HTMLOListElement>(null);
  const last = props.chat.length ? props.chat[props.chat.length - 1].id : 0;
  useEffect(() => {
    const el = list.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [last, props.approvals.length, sending, filter, props.manager?.state, props.manager?.detail]);
  // カードに絞って見ているあいだは、そのカードの会話を既読にする
  useEffect(() => {
    if (typeof filter === "number") props.onSeen(filter);
  });
  // 札にするカード: 会話のあるカード（新しく話したものから）
  const topics = useMemo(() => {
    const order: number[] = [];
    for (let i = props.chat.length - 1; i >= 0; i--) {
      const c = props.chat[i].card;
      if (c !== null && !order.includes(c)) order.push(c);
    }
    return order;
  }, [props.chat]);
  const title = (id: number) => props.cards.find((c) => c.id === id)?.title;
  const pass = (card: number | null) => filter === "all" || (filter === "general" ? card === null : card === filter);
  const shown = props.chat.filter((c) => pass(c.card));
  const lastManagerId = Math.max(0, ...props.chat.filter((c) => c.from === "manager").map((c) => c.id));
  const waitingFor = unanswered(shown, lastManagerId);
  const waits = props.browserWaits.filter((w) => pass(w.card));
  const approvals = filter === "all" || filter === "general" ? props.approvals : [];
  const m = props.manager;
  return (
    <div className="chat">
      <div className="chat-head">
        <span className={`dot state-${m?.state ?? (m ? "start" : "none")}`} />
        <span className="chat-state">{m ? `番頭は${m.state_label}` : "番頭は休んでいます（話しかけると起動します）"}</span>
        <select
          className="model-select"
          title="manager のモデル。動いている manager は、その場で切り替わります"
          value={props.managerModel ?? ""}
          onChange={(e) => props.onModel(e.target.value || null)}
        >
          <option value="">モデル: 既定</option>
          {[...new Set([...(props.managerModel ? [props.managerModel] : []), ...MODEL_SUGGESTIONS])].map((x) => (
            <option key={x} value={x}>
              モデル: {x}
            </option>
          ))}
        </select>
        {m && (
          <button className="btn small ghost" onClick={props.onTerm}>
            画面
          </button>
        )}
        <VoiceToggle />
      </div>
      {topics.length > 0 && (
        <div className="chat-topics" role="tablist" aria-label="話題で絞る">
          {(["all", "general"] as const).map((f) => (
            <button key={f} role="tab" aria-selected={filter === f} className={`topic${filter === f ? " on" : ""}`} onClick={() => setFilter(f)}>
              {f === "all" ? "すべて" : "全体の話"}
            </button>
          ))}
          {topics.map((id) => (
            <button
              key={id}
              role="tab"
              aria-selected={filter === id}
              className={`topic${filter === id ? " on" : ""}`}
              title={title(id) ?? "アーカイブしたカード"}
              onClick={() => setFilter(id)}
            >
              #{id}
              {title(id) && <span className="topic-title">{title(id)}</span>}
            </button>
          ))}
        </div>
      )}
      <ol className="chat-list" ref={list}>
        {props.chat.length === 0 && (
          <li className="chat-empty muted">
            番頭に、やってほしいことを話しかけてください。作業の種類（作業種別）を増やしたいときも、ここで頼めます。
          </li>
        )}
        {typeof filter === "number" && (
          <li className="chat-filter-note muted small">
            カード #{filter} の会話だけを出しています。ここで書くと、カード #{filter} の話として番頭に届きます。
          </li>
        )}
        {shown.map((c) => (
          <ChatItem
            key={c.id}
            c={c}
            showCard={filter === "all"}
            answered={answeredLater(props.chat, c)}
            onAnswer={(t) => props.onSend(t, c.card, c.id)}
          />
        ))}
        {approvals.map((a) => (
          <li key={`a${a.id}`} className="msg from-app approval">
            <ApprovalText a={a} className="msg-body" />
            <div className="msg-actions">
              <button className="btn small primary" onClick={() => props.onApprove(a)}>承認</button>
              <button className="btn small" onClick={() => props.onReject(a)}>却下</button>
            </div>
          </li>
        ))}
        {waits.map((w) => (
          <li key={`b${w.worker}`} className="msg from-app approval">
            <BrowserWaitText w={w} className="msg-body" />
            <div className="msg-actions">
              <button className="btn small" onClick={() => props.onBrowserFront(w)}>Chrome を前に出す</button>
              <button className="btn small primary" onClick={() => props.onBrowserDone(w)}>済んだ</button>
            </div>
          </li>
        ))}
        {sending ? (
          <li className="msg from-app muted">送っています…</li>
        ) : (
          waitingFor && <ThinkingBubble since={waitingFor} manager={props.manager} />
        )}
      </ol>
      <ChatInput
        sendKey={props.sendKey}
        tokenSet={props.tokenSet}
        placeholder={typeof filter === "number" ? `カード #${filter} について番頭に話しかける` : "番頭に話しかける"}
        onSending={setSending}
        onSend={(t) => props.onSend(t, typeof filter === "number" ? filter : null)}
      />
    </div>
  );
}

/** 全作業種別で共通に使うワーカーのプロファイル（永続ホームが1つなので、スキルや設定を共有する） */
const SHARED_PROFILE = "banto-worker";
const NEW_TYPE: WorkType = { name: "", profile: SHARED_PROFILE, workdirs: [""], skip_permissions: true, model: null, memory: null, browser_sites: [], host_exec: false };

/** モデルの候補（入力欄の list に使う）。 */
function ModelList() {
  return (
    <datalist id="model-list">
      {MODEL_SUGGESTIONS.map((m) => (
        <option key={m} value={m} />
      ))}
    </datalist>
  );
}

/** 見張りを足すときのひな形（メール）。媒体ごとのやり方は指示と作業種別に書く（banto は媒体を知らない）。 */
const NEW_WATCH: WatchRule = {
  name: "mail",
  work_type: "",
  interval_minutes: 10,
  instruction:
    "Outlook（デスクトップ版）の受信トレイの新着メールを確かめる。\nホストの内線（naisen）を開き、ホストの PowerShell から、起動している Outlook を読む（Outlook が起動していなければ、そのことを manager に報告して終わる）。\n依頼や返事が要りそうなメールがあれば、差出人・件名・受信日時・要点を manager に報告する。",
  paused: false,
};

/** 設定の「見張り」: 決まった間隔でワーカーに確かめさせること（メール・Teams など）。 */
function WatchEditor(props: { watches: WatchRule[]; onChange: (w: WatchRule[]) => void; typeNames: string[] }) {
  const { watches, onChange } = props;
  const set = (i: number, f: (w: WatchRule) => WatchRule) => onChange(watches.map((w, j) => (j === i ? f(w) : w)));
  return (
    <div className="settings-body">
      <p className="muted small">
        決まった間隔で、ワーカー（worker-名前）に確かめさせます。banto はワーカーを動かしておき、間隔ごとに会話を消してから指示を送ります。見つけたものはワーカーが番頭に報告し、番頭がカードにするかを決めます。何をどう確かめるか（メールの読み方など）は、指示と作業種別（覚え書き・スキル）に書きます。ホストの Outlook などを読むなら、ホストの内線（naisen）を許した作業種別にします。
      </p>
      {watches.length === 0 && <p className="muted">見張りはありません。</p>}
      {watches.map((w, i) => (
        <section className="watch-item" key={i}>
          <div className="watch-row">
            <label className="field">
              <span>名前（英数字とハイフン）</span>
              <input value={w.name} placeholder="例: mail、teams" onChange={(e) => set(i, (x) => ({ ...x, name: e.target.value }))} />
            </label>
            <label className="field">
              <span>作業種別</span>
              <select value={w.work_type} onChange={(e) => set(i, (x) => ({ ...x, work_type: e.target.value }))}>
                <option value="">（選ぶ）</option>
                {[...new Set([...(w.work_type ? [w.work_type] : []), ...props.typeNames])].map((n) => (
                  <option key={n} value={n}>
                    {n}
                  </option>
                ))}
              </select>
            </label>
            <label className="field watch-interval">
              <span>間隔（分）</span>
              <input
                type="number"
                min={1}
                value={w.interval_minutes}
                onChange={(e) => set(i, (x) => ({ ...x, interval_minutes: Math.max(1, Number(e.target.value) || 1) }))}
              />
            </label>
          </div>
          <label className="field">
            <span>毎回送る指示</span>
            <textarea className="memo" rows={5} value={w.instruction} onChange={(e) => set(i, (x) => ({ ...x, instruction: e.target.value }))} />
          </label>
          <div className="watch-row">
            <label className="check">
              <input type="checkbox" checked={w.paused} onChange={(e) => set(i, (x) => ({ ...x, paused: e.target.checked }))} />
              止めておく（ワーカーも止めます）
            </label>
            <span className="spacer" />
            <button className="btn small danger" onClick={() => onChange(watches.filter((_, j) => j !== i))}>
              この見張りを消す
            </button>
          </div>
        </section>
      ))}
      <button
        className="btn small"
        onClick={() => onChange([...watches, { ...NEW_WATCH, name: watches.some((w) => w.name === "mail") ? "" : "mail" }])}
      >
        ＋ 見張りを足す
      </button>
    </div>
  );
}

const DAYS: { id: string; label: string }[] = [
  { id: "mon", label: "月" },
  { id: "tue", label: "火" },
  { id: "wed", label: "水" },
  { id: "thu", label: "木" },
  { id: "fri", label: "金" },
  { id: "sat", label: "土" },
  { id: "sun", label: "日" },
];

/** 設定の「見回り」: 間隔と、見回りする曜日・時間帯。 */
function PatrolEditor({ patrol, onChange }: { patrol: PatrolSetting; onChange: (p: PatrolSetting) => void }) {
  // 曜日が空なら毎日（すべてに印を付けて見せる）
  const on = (d: string) => patrol.days.length === 0 || patrol.days.includes(d);
  const toggle = (d: string) => {
    const cur = patrol.days.length === 0 ? DAYS.map((x) => x.id) : patrol.days;
    const next = cur.includes(d) ? cur.filter((x) => x !== d) : [...cur, d];
    // 1つも無いと「毎日」と見分けられないので、最後の1つは外せない（止めるときは間隔を 0 にする）
    if (next.length === 0) return;
    onChange({ ...patrol, days: next.length === DAYS.length ? [] : DAYS.map((x) => x.id).filter((x) => next.includes(x)) });
  };
  const [from, to] = (patrol.hours ?? "09:00-18:00").split("-");
  const setHours = (f: string, t: string) => onChange({ ...patrol, hours: `${f}-${t}` });
  return (
    <div className="settings-body">
      <label className="field">
        <span>見回りの間隔（分。0 で止める）</span>
        <input type="number" min={0} value={patrol.minutes} onChange={(e) => onChange({ ...patrol, minutes: Math.max(0, Number(e.target.value) || 0) })} />
      </label>
      <div className="field">
        <span>見回りする曜日</span>
        <div className="patrol-days">
          {DAYS.map((d) => (
            <label className="check" key={d.id}>
              <input type="checkbox" checked={on(d.id)} onChange={() => toggle(d.id)} />
              {d.label}
            </label>
          ))}
        </div>
      </div>
      <div className="field">
        <span>見回りする時間帯</span>
        <label className="check">
          <input type="checkbox" checked={patrol.hours === null} onChange={(e) => onChange({ ...patrol, hours: e.target.checked ? null : "09:00-18:00" })} />
          一日中
        </label>
        {patrol.hours !== null && (
          <div className="patrol-hours">
            <input type="time" value={from} aria-label="始まり" onChange={(e) => setHours(e.target.value, to)} />
            <span>〜</span>
            <input type="time" value={to} aria-label="終わり" onChange={(e) => setHours(from, e.target.value)} />
          </div>
        )}
      </div>
      <p className="muted small">
        見回りは、manager が入力待ちのときに「新着と、かんばんと、各ワーカーの状況を確認して」と入れる知らせです。曜日・時間帯の外では入れません。時間帯に入ると、間隔が過ぎていればすぐ入れます。
        終わりを始まりより前にすると、日をまたぎます（例: 22:00〜06:00。明け方は前の日の曜日で決めます）。見張り（メールなどの新着の確認）とは別の設定です。
        チャットで番頭に頼んでも変えられます。
      </p>
    </div>
  );
}

/** 設定: 作業種別（ワーカーの種類ごとのプロファイルと作業ディレクトリ）と、Claude Code のトークン。タブで分ける。 */
function SetupDialog(props: { onClose: () => void; onSaved: () => void; sendKey: SendKey; onSendKey: (k: SendKey) => void }) {
  const [cur, setCur] = useState<SetupView | null>(null);
  const [tab, setTab] = useState<"types" | "watches" | "patrol" | "common" | "manager" | "token" | "keys" | "paths">("types");
  const [patrol, setPatrol] = useState<PatrolSetting>({ minutes: 15, days: [], hours: null });
  const [maxWorkers, setMaxWorkers] = useState(4);
  const [watches, setWatches] = useState<WatchRule[]>([]);
  const [common, setCommon] = useState("");
  const [managerModel, setManagerModel] = useState("");
  const [types, setTypes] = useState<WorkType[]>([]);
  const [sel, setSel] = useState(0);
  const [token, setToken] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    api
      .setup()
      .then((v) => {
        setCur(v);
        setTypes(v.work_types.length ? v.work_types : [{ ...NEW_TYPE, name: "開発" }]);
        setManagerModel(v.manager_model ?? "");
        setCommon(v.common);
        setWatches(v.watches);
        setPatrol(v.patrol);
        setMaxWorkers(v.max_workers);
        if (!v.token_set) setTab("token");
      })
      .catch((e) => setErr(String(e)));
  }, []);
  const update = (i: number, f: (t: WorkType) => WorkType) => setTypes(types.map((t, j) => (j === i ? f(t) : t)));
  const pick = async (current: string): Promise<string | null> => {
    const r = await openDialog({ directory: true, multiple: false, defaultPath: current || undefined });
    return typeof r === "string" ? r : null;
  };
  const add = () => {
    setTypes([...types, { ...NEW_TYPE }]);
    setSel(types.length);
  };
  const remove = (i: number) => {
    setTypes(types.filter((_, j) => j !== i));
    setSel(Math.max(0, Math.min(sel, types.length - 2)));
  };
  const save = async () => {
    setSaving(true);
    setErr(null);
    try {
      await api.saveSetup({
        work_types: types.map((x) => ({ ...x, model: x.model?.trim() ? x.model.trim() : null })),
        manager_model: managerModel.trim() ? managerModel.trim() : null,
        common,
        token: token.trim() ? token.trim() : null,
        watches,
        patrol,
        max_workers: maxWorkers,
      });
      props.onSaved();
      props.onClose();
    } catch (e) {
      setErr(String(e));
    } finally {
      setSaving(false);
    }
  };
  // 選んだ作業種別が一覧の外にあれば、見える位置までスクロールする（足したばかりのものなど）
  const listRef = useRef<HTMLUListElement>(null);
  useEffect(() => {
    listRef.current?.querySelector("button.on")?.scrollIntoView({ block: "nearest" });
  }, [sel, types.length, tab]);
  const t = types[sel];
  const tabs: { id: typeof tab; label: string }[] = [
    { id: "types", label: `作業種別（${types.length}）` },
    { id: "watches", label: `見張り（${watches.length}）` },
    { id: "patrol", label: "見回り" },
    { id: "common", label: "共通の指示" },
    { id: "manager", label: "番頭" },
    { id: "token", label: "Claude Code" },
    { id: "keys", label: "キー" },
    { id: "paths", label: "情報" },
  ];
  return (
    <Modal title="設定" onClose={props.onClose} wide keepOnBackdrop>
      {!cur && !err && <p className="muted">読み込み中…</p>}
      <ModelList />
      {cur && (
        <div className="settings">
          <div className="settings-tabs" role="tablist">
            {tabs.map((x) => (
              <button key={x.id} role="tab" aria-selected={tab === x.id} className={tab === x.id ? "on" : ""} onClick={() => setTab(x.id)}>
                {x.label}
                {x.id === "token" && !cur.token_set && <span className="tab-badge">未設定</span>}
              </button>
            ))}
          </div>

          {tab === "types" && (
            <div className="wt-layout">
              <div className="wt-list">
                <ul ref={listRef}>
                  {types.map((x, i) => (
                    <li key={i}>
                      <button className={i === sel ? "on" : ""} onClick={() => setSel(i)}>
                        <span className="wt-list-name">{x.name.trim() || "（名前なし）"}</span>
                        <span className="wt-list-sub">{x.profile === SHARED_PROFILE ? "共通のプロファイル" : `専用: ${x.profile}`}</span>
                      </button>
                    </li>
                  ))}
                </ul>
                <button className="btn small" onClick={add}>＋ 作業種別を足す</button>
              </div>
              <div className="wt-edit">
                <p className="muted small">
                  manager は、頼まれた作業に合う種別を選んでワーカーを起動します。ワーカーに見えるのは、その種別の作業ディレクトリだけです。チャットで番頭に頼んで登録することもできます。
                </p>
                {!t && <p className="muted">作業種別がありません。「＋ 作業種別を足す」から足してください。</p>}
                {t && (
                  <>
                    <label className="field">
                      <span>名前</span>
                      <input value={t.name} placeholder="例: 開発、資料作成" onChange={(e) => update(sel, (x) => ({ ...x, name: e.target.value }))} />
                    </label>
                    <div className="field">
                      <span>koya のプロファイル</span>
                      <label className="check">
                        <input
                          type="radio"
                          name="wt-profile"
                          checked={t.profile === SHARED_PROFILE}
                          onChange={() => update(sel, (x) => ({ ...x, profile: SHARED_PROFILE }))}
                        />
                        共通（{SHARED_PROFILE}）
                      </label>
                      <label className="check">
                        <input
                          type="radio"
                          name="wt-profile"
                          checked={t.profile !== SHARED_PROFILE}
                          onChange={() => update(sel, (x) => ({ ...x, profile: x.profile === SHARED_PROFILE ? "" : x.profile }))}
                        />
                        この作業種別の専用
                      </label>
                      {t.profile !== SHARED_PROFILE && (
                        <input
                          value={t.profile}
                          placeholder="例: banto-docs（英数字とハイフン）"
                          onChange={(e) => update(sel, (x) => ({ ...x, profile: e.target.value }))}
                        />
                      )}
                      <small className="muted field-note">
                        {t.profile === SHARED_PROFILE
                          ? "全作業種別で1つの永続ホーム（~/.claude）を使います。そこに入れたスキル・プラグイン・設定は、全ワーカーに効きます。"
                          : "永続ホーム（~/.claude）が分かれるので、スキルや設定は共通のものと別になります。特別なソフトを Dockerfile に足すときに選びます。無ければ作ります。"}
                      </small>
                    </div>
                    <div className="field">
                      <span>作業ディレクトリ（ワークツリーが並ぶフォルダーなど）</span>
                      {t.workdirs.map((d, k) => (
                        <div className="path-row" key={k}>
                          <input
                            value={d}
                            placeholder="例: D:\workspace\git\myproject"
                            onChange={(e) => update(sel, (x) => ({ ...x, workdirs: x.workdirs.map((y, m) => (m === k ? e.target.value : y)) }))}
                          />
                          <button
                            className="btn"
                            onClick={async () => {
                              const p = await pick(d);
                              if (p) update(sel, (x) => ({ ...x, workdirs: x.workdirs.map((y, m) => (m === k ? p : y)) }));
                            }}
                          >
                            参照
                          </button>
                          {t.workdirs.length > 1 && (
                            <button className="btn ghost" aria-label="このディレクトリを消す" onClick={() => update(sel, (x) => ({ ...x, workdirs: x.workdirs.filter((_, m) => m !== k) }))}>×</button>
                          )}
                        </div>
                      ))}
                      <button className="btn small add-row" onClick={() => update(sel, (x) => ({ ...x, workdirs: [...x.workdirs, ""] }))}>＋ ディレクトリ</button>
                    </div>
                    <label className="field">
                      <span>既定のモデル（manager が指定しなかったときに使う。空なら Claude Code の既定）</span>
                      <input
                        list="model-list"
                        value={t.model ?? ""}
                        placeholder="例: sonnet、opus"
                        onChange={(e) => update(sel, (x) => ({ ...x, model: e.target.value }))}
                      />
                    </label>
                    <label className="field">
                      <span>ブラウザーで開いてよいサイト（1行に1つ。例: www.example.go.jp。サブドメインも含む。空ならブラウザーを使わせない）</span>
                      <textarea
                        className="memo"
                        rows={3}
                        value={t.browser_sites.join("\n")}
                        placeholder="例: help.gcas.cloud.go.jp"
                        onChange={(e) => update(sel, (x) => ({ ...x, browser_sites: e.target.value.split("\n") }))}
                      />
                      <small className="muted">
                        ワーカーは、banto がホストで開く Chrome（banto 専用のプロファイル。全作業種別で1つなので、ログインの状態は作業種別をまたいで使えます）を、ここに書いたサイトだけ操作できます。ログインなど人の操作が要る画面では、ワーカーが人に任せ、カードが「あなた待ち」になります。
                      </small>
                    </label>
                    <label className="check">
                      <input type="checkbox" checked={t.host_exec} onChange={(e) => update(sel, (x) => ({ ...x, host_exec: e.target.checked }))} />
                      ホスト（この PC）の内線（naisen）を使えるようにする
                    </label>
                    {t.host_exec && (
                      <small className="muted field-note">
                        この種別のワーカーは、頼むと banto がこの PC で自動で取る内線（naisen --auto）を開き、作業ディレクトリを起点に、この PC であなたの権限のままどんなコマンドも確認なしに実行できます。内線はワーカーが止まると閉じます。開いているあいだは、この PC のほかのコンテナや WSL のプロセスからも、その内線にかけられます。この PC に naisen を入れておいてください（PATH か、環境変数 BANTO_NAISEN）。
                      </small>
                    )}
                    <label className="field">
                      <span>覚え書き（この種別のワーカーが、作業のたびに書き足して育てる。ここで直してもよい）</span>
                      <textarea
                        className="memo"
                        rows={6}
                        value={t.memory ?? ""}
                        placeholder="まだありません。最初のワーカーが書き始めます。"
                        onChange={(e) => update(sel, (x) => ({ ...x, memory: e.target.value }))}
                      />
                    </label>
                    <label className="check">
                      <input type="checkbox" checked={t.skip_permissions} onChange={(e) => update(sel, (x) => ({ ...x, skip_permissions: e.target.checked }))} />
                      確認なしで動かす（--dangerously-skip-permissions）
                    </label>
                    <div className="wt-danger">
                      <button className="btn small danger" onClick={() => remove(sel)}>この作業種別を消す</button>
                    </div>
                  </>
                )}
              </div>
            </div>
          )}

          {tab === "patrol" && <PatrolEditor patrol={patrol} onChange={setPatrol} />}
          {tab === "watches" && <WatchEditor watches={watches} onChange={setWatches} typeNames={types.map((t) => t.name.trim()).filter(Boolean)} />}

          {tab === "common" && (
            <div className="settings-body common-body">
              <label className="field grow">
                <span>全作業種別に共通の指示（各ワーカーの CLAUDE.md にあたるもの。Markdown で書く）</span>
                <textarea
                  className="memo grow"
                  value={common}
                  placeholder={"例:\n- 回答は日本語で書く\n- コミットはしない。差分を報告する\n- 秘密の値はファイルに書かない"}
                  onChange={(e) => setCommon(e.target.value)}
                />
              </label>
              <p className="muted small">
                ワーカーを起動するたびに、Claude Code に追加の指示として渡します（作業ディレクトリの CLAUDE.md は変えません）。manager には渡しません。
              </p>
            </div>
          )}

          {tab === "manager" && (
            <div className="settings-body">
              <label className="field">
                <span>manager のモデル（空なら Claude Code の既定）</span>
                <input list="model-list" value={managerModel} placeholder="例: opus、sonnet" onChange={(e) => setManagerModel(e.target.value)} />
              </label>
              <label className="field">
                <span>同時に動かすワーカーの上限（台）</span>
                <input type="number" min={1} value={maxWorkers} onChange={(e) => setMaxWorkers(Math.max(1, Math.floor(Number(e.target.value)) || 1))} />
              </label>
              <p className="muted small">
                manager が起動を頼めるワーカーの数です。上限を超える起動の依頼は、あなたの判断（承認）に回ります。準備中のワーカーも数えます。見張りのワーカーは数えません。動いているワーカーは、上限を下げても止めません。
              </p>
              <p className="muted small">
                保存すると、動いている manager はその場で切り替わります（既定に戻すときは、次に manager を起動したときから）。チャットの欄の上でも切り替えられます。
                ワーカーのモデルは、作業種別の「既定のモデル」か、manager が作業を頼むときの指定で決まります。
              </p>
            </div>
          )}

          {tab === "token" && (
            <div className="settings-body">
              <label className="field">
                <span>Claude Code のトークン（{cur.token_set ? "設定済み。変えるときだけ入力" : "未設定"}）</span>
                <input type="password" value={token} onChange={(e) => setToken(e.target.value)} placeholder={cur.token_set ? "••••••••（今のまま）" : "sk-ant-oat01-…"} autoComplete="off" />
              </label>
              <p className="muted small">
                端末で <code>claude setup-token</code> を実行すると作れます（Claude のサブスクリプションで使えます）。データディレクトリの claude-token に保存し、各セッションに渡します。
              </p>
            </div>
          )}

          {tab === "keys" && (
            <div className="settings-body">
              <div className="field" role="radiogroup" aria-label="チャットで送るキー">
                <span>チャットで送るキー（ほかの Enter は改行。日本語入力の変換中の Enter では送りません）</span>
                {SEND_KEYS.map((k) => (
                  <label className="check" key={k.id}>
                    <input type="radio" name="send-key" checked={props.sendKey === k.id} onChange={() => props.onSendKey(k.id)} />
                    {k.label} で送る（{k.newline} で改行）
                  </label>
                ))}
              </div>
              <p className="muted small">選んだ時点で効き、この端末に覚えておきます（「保存」は要りません）。</p>
            </div>
          )}

          {tab === "paths" && (
            <div className="settings-body">
              <UpdateInfo />
              <dl className="paths">
                <dt>規則ファイル</dt>
                <dd><code>{cur.rules_path}</code></dd>
                <dt>データディレクトリ</dt>
                <dd><code>{cur.data_dir}</code></dd>
                <dt>manager の作業ディレクトリ（自動）</dt>
                <dd><code>{cur.manager_workdir}</code></dd>
                <dt>読み上げの音声</dt>
                <dd>{VOICE_CREDIT}</dd>
              </dl>
              <p className="muted small">保存すると規則ファイルは決まった形で書き直され、手で書き足したコメントは消えます。</p>
            </div>
          )}
        </div>
      )}
      {err && <p className="form-error">{err}</p>}
      <div className="modal-actions">
        <button className="btn" onClick={props.onClose}>閉じる</button>
        <button className="btn primary" disabled={!cur || saving} onClick={save}>保存</button>
      </div>
    </Modal>
  );
}

/** アーカイブしたカードの一覧。戻すと完了の列に出る。 */
function ArchiveDialog(props: { rev: number; onClose: () => void; onOpen: (c: Card) => void; onChanged: () => void }) {
  const [cards, setCards] = useState<ArchivedCard[] | null>(null);
  const [q, setQ] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const load = useCallback(() => {
    api.archivedCards().then(setCards).catch((e) => setErr(String(e)));
  }, []);
  useEffect(load, [load, props.rev]);
  const shown = (cards ?? []).filter((c) => !q.trim() || `${c.title} ${c.note ?? ""} ${c.assignee ?? ""}`.includes(q.trim()));
  return (
    <Modal title={`アーカイブ（${cards?.length ?? 0}）`} onClose={props.onClose} wide>
      <input className="archive-search" placeholder="題名・状況・担当で絞り込む" value={q} onChange={(e) => setQ(e.target.value)} />
      {!cards && !err && <p className="muted">読み込み中…</p>}
      {cards && cards.length === 0 && <p className="muted">アーカイブしたカードはありません。「確認」のカードを「完了にする」と、ここに入ります。</p>}
      <ul className="archive-list">
        {shown.map((c) => (
          <li key={c.id}>
            <div className="archive-main">
              <button className="card-title" onClick={() => props.onOpen(c)}>
                <span className="card-id">#{c.id}</span> {c.title}
              </button>
              <div className="card-meta">
                アーカイブ {c.archived_at.slice(0, 16)}
                {c.assignee ? `・担当 ${c.assignee}` : ""}
              </div>
            </div>
            <button
              className="btn small"
              onClick={async () => {
                try {
                  await api.unarchiveCard(c.id);
                  load();
                  props.onChanged();
                } catch (e) {
                  setErr(String(e));
                }
              }}
            >
              戻す
            </button>
          </li>
        ))}
      </ul>
      {err && <p className="form-error">{err}</p>}
      <div className="modal-actions">
        <button className="btn" onClick={props.onClose}>閉じる</button>
      </div>
    </Modal>
  );
}

function CardDialog({
  card,
  approval,
  browserWait,
  onBrowserFront,
  onBrowserDone,
  worker,
  onClose,
  onDeleted,
  onTerm,
  onApprove,
  onReject,
  onDone,
  onSendBack,
  sendKey,
  tokenSet,
  chatRev,
  onChatSent,
  manager,
  lastManagerId,
}: {
  manager?: SessionView;
  /** 番頭の最後の返事の番号（どのカードの話でも） */
  lastManagerId: number;
  sendKey: SendKey;
  tokenSet: boolean;
  /** チャットの最後の番号。変わったら、このカードの会話を読み直す */
  chatRev: number;
  onChatSent: () => void;
  card: Card;
  approval?: Approval;
  browserWait?: BrowserWait;
  onBrowserFront: (w: BrowserWait) => void;
  onBrowserDone: (w: BrowserWait) => void;
  worker?: SessionView;
  onClose: () => void;
  onDeleted: () => void;
  onTerm: (name: string) => void;
  onApprove: (a: Approval) => void;
  onReject: (a: Approval) => void;
  onDone: (c: Card) => void;
  onSendBack: (c: Card) => void;
}) {
  const [hist, setHist] = useState<[string, string, string][] | null>(null);
  const [confirm, setConfirm] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    api.cardHistory(card.id).then(setHist).catch(() => setHist([]));
  }, [card.id]);
  return (
    <Modal title={`#${card.id} ${card.title}`} onClose={onClose} wide className="card-modal" bare closeX>
      {/* 左にタイトル・依頼元・操作・メモ・履歴、右にこのカードの会話（縦いっぱい）。狭い画面では縦に並べる */}
      <div className="card-split">
        <div className="card-split-side">
          <h3>{`#${card.id} ${card.title}`}</h3>
          <dl className="card-facts">
            {card.source && (
              <>
                <dt>依頼元</dt>
                <dd>{card.source}</dd>
              </>
            )}
            {card.assignee && (
              <>
                <dt>担当</dt>
                <dd>
                  {card.assignee}
                  {worker && <span className="muted">（{worker.state_label}）</span>}
                </dd>
              </>
            )}
          </dl>
          {worker && (
            <div className="card-dialog-row">
              <button className={`btn small ${worker.preparing === "waiting" ? "primary" : ""}`} onClick={() => onTerm(worker.name)}>
                {worker.preparing === "waiting" ? "画面で答える" : "画面を見る"}
              </button>
            </div>
          )}
          {browserWait && (
            <section className="card-section approval-box">
              <h4>ブラウザーでの操作を待っています</h4>
              <BrowserWaitText w={browserWait} className="card-approval" />
              <div className="card-dialog-row">
                <button className="btn small" onClick={() => onBrowserFront(browserWait)}>Chrome を前に出す</button>
                <button className="btn small primary" onClick={() => onBrowserDone(browserWait)}>済んだ</button>
              </div>
            </section>
          )}
          {approval && (
            <section className="card-section approval-box">
              <h4>承認を求めています</h4>
              <ApprovalText a={approval} className="card-approval" open />
              <div className="card-dialog-row">
                <button className="btn small primary" onClick={() => onApprove(approval)}>承認</button>
                <button className="btn small" onClick={() => onReject(approval)}>却下</button>
              </div>
            </section>
          )}
          {card.column === "review" && (
            <div className="card-dialog-row">
              <button className="btn small primary" onClick={() => onDone(card)}>完了にする</button>
              <button className="btn small" onClick={() => onSendBack(card)}>差し戻す</button>
            </div>
          )}
              {card.note && (
                <section className="card-section">
                  <h4>メモ</h4>
                  <div className="card-note-full">
                    <RichText text={card.note} />
                  </div>
                </section>
              )}
              <section className="card-section">
                <h4>履歴</h4>
                <ol className="history">
                  {(hist ?? []).map(([at, actor, d], i) => (
                    <li key={i}>
                      <time>{at}</time> <strong>{actor}</strong> {d}
                    </li>
                  ))}
                </ol>
              </section>
          {err && <p className="form-error">{err}</p>}
          {confirm && (
            <p className="form-error">
              カード #{card.id} を削除します。かんばんにもアーカイブにも出なくなり、戻せません。manager には削除したことを知らせます。
            </p>
          )}
          <div className="modal-actions">
            {confirm ? (
              <>
                <button className="btn" onClick={() => setConfirm(false)}>やめる</button>
                <button
                  className="btn danger-solid"
                  onClick={async () => {
                    try {
                      await api.deleteCard(card.id);
                      onDeleted();
                      onClose();
                    } catch (e) {
                      setErr(String(e));
                    }
                  }}
                >
                  削除する
                </button>
              </>
            ) : (
              <>
                <button className="btn danger" onClick={() => setConfirm(true)}>削除</button>
                <span className="spacer" />
                <button className="btn" onClick={onClose}>閉じる</button>
              </>
            )}
          </div>
        </div>
        <CardConversation
          card={card.id}
          sendKey={sendKey}
          tokenSet={tokenSet}
          rev={chatRev}
          onSent={onChatSent}
          manager={manager}
          lastManagerId={lastManagerId}
        />
      </div>
    </Modal>
  );
}

/** カードを開いた画面の、そのカードの会話。ここで書くと、そのカードの話として番頭に届く。 */
function CardConversation(props: {
  card: number;
  sendKey: SendKey;
  tokenSet: boolean;
  rev: number;
  onSent: () => void;
  manager?: SessionView;
  lastManagerId: number;
}) {
  const [items, setItems] = useState<ChatEntry[] | null>(null);
  const list = useRef<HTMLOListElement>(null);
  useEffect(() => {
    api.cardChat(props.card).then(setItems).catch(() => setItems([]));
  }, [props.card, props.rev]);
  useEffect(() => {
    const el = list.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [items]);
  return (
    <section className="card-section card-chat">
      <h4>このカードの会話</h4>
      <ol className="chat-list" ref={list}>
        {items && items.length === 0 && (
          <li className="chat-empty muted">まだありません。このカードについて番頭に伝えたいことを書いてください。</li>
        )}
        {(items ?? []).map((c) => (
          <ChatItem
            key={c.id}
            c={c}
            showCard={false}
            answered={answeredLater(items ?? [], c)}
            onAnswer={(t) =>
              api.chatSend(t, props.card, c.id).then(() => {
                props.onSent();
                return api.cardChat(props.card).then(setItems);
              })
            }
          />
        ))}
        {(() => {
          const w = unanswered(items ?? [], props.lastManagerId);
          return w && <ThinkingBubble since={w} manager={props.manager} />;
        })()}
      </ol>
      <ChatInput
        sendKey={props.sendKey}
        tokenSet={props.tokenSet}
        rows={2}
        placeholder={`カード #${props.card} について番頭に伝える`}
        onSend={(t) =>
          api.chatSend(t, props.card).then(() => {
            props.onSent();
            return api.cardChat(props.card).then(setItems);
          })
        }
      />
    </section>
  );
}

function AskDialog({ ask, onClose, onError, after }: { ask: Ask; onClose: () => void; onError: (e: string) => void; after: () => void }) {
  const [text, setText] = useState("");
  return (
    <Modal title={ask.title} onClose={onClose}>
      <label className="field">
        <span>{ask.label}</span>
        <input autoFocus value={text} onChange={(e) => setText(e.target.value)} />
      </label>
      <div className="modal-actions">
        <button className="btn" onClick={onClose}>やめる</button>
        <button
          className="btn primary"
          disabled={!text.trim()}
          onClick={() =>
            ask
              .onOk(text.trim())
              .then(onClose)
              .catch((e) => onError(String(e instanceof Error ? e.message : e)))
              .finally(after)
          }
        >
          OK
        </button>
      </div>
    </Modal>
  );
}
