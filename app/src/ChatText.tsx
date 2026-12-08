// チャットの文を読みやすく表示する。
// - 番頭やワーカーが書く簡単な Markdown（見出し・箇条書き・**太字**・*斜体*・__下線__・~~取り消し~~・==マーカー==・
//   {red:文字色}・`コード`・[リンク](https://…)）を整えて見せる（HTML は作らず、文字のまま要素にする）。
// - 「#12」のようなカードの番号は、あるカードならそのカードを開くリンクにする。「worker-1」は、そのワーカーのカードを開くリンクにする。
// - URL（http・https）は、既定のブラウザーで開くリンクにする。
// - 管理アプリの知らせのうち、差分（行頭が「+ 」「- 」「  」）が付いたものは、色分けした差分として折りたたんで見せる。

import { createContext, useContext, type ReactNode } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";

/** 文の中の「#12」「worker-1」をカードへのリンクにするための手がかり（あるカードの番号と、ワーカーのカードと、開き方）。 */
export type CardLinks = {
  has: (id: number) => boolean;
  open: (id: number) => void;
  /** ワーカーが担当するカードの番号（分からなければ null） */
  worker?: (name: string) => number | null;
};
export const CardLinkContext = createContext<CardLinks | null>(null);

/** カードを開くリンク（「#12」）。 */
export function CardLink({ id, links, className }: { id: number; links: CardLinks; className?: string }) {
  return (
    <button
      type="button"
      className={`card-link${className ? ` ${className}` : ""}`}
      title={`カード #${id} を開く`}
      onClick={(e) => {
        e.stopPropagation();
        links.open(id);
      }}
    >
      #{id}
    </button>
  );
}

/** ワーカーのカードを開くリンク（「worker-1」）。 */
function WorkerLink({ name, card, links }: { name: string; card: number; links: CardLinks }) {
  return (
    <button
      type="button"
      className="card-link worker-link"
      title={`${name} のカード #${card} を開く`}
      onClick={(e) => {
        e.stopPropagation();
        links.open(card);
      }}
    >
      {name}
    </button>
  );
}

/** 既定のブラウザーで開くリンク。開くのは http・https・mailto だけ。 */
function UrlLink({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a
      className="ext-link"
      href={href}
      title={href}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        void openUrl(href).catch(() => {});
      }}
    >
      {children}
    </a>
  );
}

/** ふつうの文の中の「#12」（あるカード）と「worker-1」（カードの分かるワーカー）をリンクにする（英数字に続くものは除く）。 */
function linkCards(s: string, key: string, links: CardLinks | null): ReactNode[] {
  if (!links || !(s.includes("#") || s.includes("worker-"))) return [s];
  const out: ReactNode[] = [];
  const re = /#(\d+)(?![\w])|worker-[A-Za-z0-9]+(?:-[A-Za-z0-9]+)*/g;
  let last = 0;
  let m: RegExpExecArray | null;
  let i = 0;
  while ((m = re.exec(s))) {
    const prev = m.index > 0 ? s[m.index - 1] : "";
    let node: ReactNode = null;
    if (m[1] !== undefined) {
      const id = Number(m[1]);
      if (!/[\w#&]/.test(prev) && links.has(id)) node = <CardLink key={`${key}-c${i++}`} id={id} links={links} />;
    } else if (!/[\w/-]/.test(prev)) {
      const card = links.worker?.(m[0]) ?? null;
      if (card !== null && links.has(card)) node = <WorkerLink key={`${key}-w${i++}`} name={m[0]} card={card} links={links} />;
    }
    if (!node) continue;
    if (m.index > last) out.push(s.slice(last, m.index));
    out.push(node);
    last = m.index + m[0].length;
  }
  if (last < s.length) out.push(s.slice(last));
  return out;
}

/** 文字色の名前（英語と日本語）と、使う色の名前。色は CSS の変数で、明るい・暗い画面のどちらでも読めるものにする。 */
const COLORS: Record<string, string> = {
  red: "red", 赤: "red",
  orange: "orange", 橙: "orange", オレンジ: "orange",
  green: "green", 緑: "green",
  blue: "blue", 青: "blue",
  gray: "gray", grey: "gray", 灰: "gray", グレー: "gray",
};

/** URL の終わりに付いた句読点・閉じかっこは、URL に含めない。 */
function trimUrl(u: string): string {
  return u.replace(/[.,;:!?。、，）)」』\]]+$/, "");
}

// 1行の中の飾り。左から順に、いちばん先に現れたものを使う
const INLINE = new RegExp(
  [
    "`[^`]+`", // コード
    "\\[[^\\]]+\\]\\((?:https?:\\/\\/|mailto:)[^\\s)]+\\)", // [文字](URL)
    "\\*\\*.+?\\*\\*", // 太字
    "__.+?__", // 下線
    "~~.+?~~", // 取り消し
    "==.+?==", // マーカー
    `\\{(?:${Object.keys(COLORS).join("|")}):[^{}]+\\}`, // 文字色
    "\\*[^*\\s](?:[^*]*?[^*\\s])?\\*", // 斜体
    "https?:\\/\\/[^\\s<>\"「」『』（）]+", // URL
  ].join("|"),
  "g",
);

/** 1行の中の飾り（太字・斜体・下線・取り消し・マーカー・文字色・コード・リンク）と、カード・ワーカーへのリンク。飾りは入れ子にできる。 */
function inline(s: string, key: string, links: CardLinks | null = null, depth = 0): ReactNode[] {
  const out: ReactNode[] = [];
  const re = new RegExp(INLINE.source, "g");
  let last = 0;
  let m: RegExpExecArray | null;
  let i = 0;
  const inner = (t: string, k: string) => (depth < 4 ? inline(t, k, links, depth + 1) : linkCards(t, k, links));
  while ((m = re.exec(s))) {
    let t = m[0];
    const k = `${key}-${depth}-${i++}`;
    let node: ReactNode;
    if (t.startsWith("`")) node = <code key={k}>{t.slice(1, -1)}</code>;
    else if (t.startsWith("[")) {
      const at = t.indexOf("](");
      node = (
        <UrlLink key={k} href={t.slice(at + 2, -1)}>
          {inner(t.slice(1, at), k)}
        </UrlLink>
      );
    } else if (t.startsWith("**")) node = <strong key={k}>{inner(t.slice(2, -2), k)}</strong>;
    else if (t.startsWith("__")) node = <u key={k}>{inner(t.slice(2, -2), k)}</u>;
    else if (t.startsWith("~~")) node = <s key={k}>{inner(t.slice(2, -2), k)}</s>;
    else if (t.startsWith("==")) node = <mark key={k} className="rt-mark-hl">{inner(t.slice(2, -2), k)}</mark>;
    else if (t.startsWith("{")) {
      const at = t.indexOf(":");
      node = (
        <span key={k} className={`rt-color rt-${COLORS[t.slice(1, at)]}`}>
          {inner(t.slice(at + 1, -1), k)}
        </span>
      );
    } else if (t.startsWith("*")) {
      // 英数字に挟まれた * （掛け算など）は飾りにしない
      const prev = m.index > 0 ? s[m.index - 1] : "";
      if (/\w/.test(prev)) {
        re.lastIndex = m.index + 1;
        continue;
      }
      node = <em key={k}>{inner(t.slice(1, -1), k)}</em>;
    } else {
      t = trimUrl(t);
      re.lastIndex = m.index + t.length;
      node = (
        <UrlLink key={k} href={t}>
          {t}
        </UrlLink>
      );
    }
    if (m.index > last) out.push(...linkCards(s.slice(last, m.index), `${k}-t`, links));
    out.push(node);
    last = m.index + t.length;
  }
  if (last < s.length) out.push(...linkCards(s.slice(last), `${key}-${depth}-end`, links));
  return out;
}

/** あなたの発言（Markdown として整えず、そのまま見せる）。「#12」だけリンクにする。 */
export function PlainText({ text }: { text: string }) {
  const links = useContext(CardLinkContext);
  return <>{linkCards(text, "p", links)}</>;
}

/** 行ごとに、見出し・箇条書き・ふつうの行を見分けて並べる。 */
export function RichText({ text }: { text: string }) {
  const links = useContext(CardLinkContext);
  const lines = text.split("\n");
  let fence = false;
  return (
    <>
      {lines.map((l, i) => {
        const k = `l${i}`;
        if (l.trim().startsWith("```")) {
          fence = !fence;
          return null;
        }
        if (fence) return <div key={k} className="rt-pre">{l || " "}</div>;
        const h = /^#{1,6}\s+(.*)$/.exec(l);
        if (h) return <div key={k} className="rt-h">{inline(h[1], k, links)}</div>;
        const li = /^(\s*)(?:[-*・]|\d+[.)])\s+(.*)$/.exec(l);
        if (li) {
          const num = /^\s*(\d+[.)])/.exec(l)?.[1];
          return (
            <div key={k} className="rt-li" style={{ paddingLeft: `${1.1 + li[1].length * 0.5}em` }}>
              <span className="rt-mark">{num ?? "・"}</span>
              {inline(li[2], k, links)}
            </div>
          );
        }
        if (!l.trim()) return <div key={k} className="rt-gap" />;
        return <div key={k}>{inline(l, k, links)}</div>;
      })}
    </>
  );
}

type DiffLine = { op: "+" | "-" | " "; text: string };

/** 「本文\n\n差分」の形なら、本文と差分の行に分ける。差分でなければ null。 */
export function splitDiff(text: string): { head: string; lines: DiffLine[] } | null {
  const at = text.indexOf("\n\n");
  if (at < 0) return null;
  const rest = text.slice(at + 2).split("\n");
  if (!rest.length || !rest.every((l) => l === "" || /^[+\- ] /.test(l))) return null;
  if (!rest.some((l) => l.startsWith("+ ") || l.startsWith("- "))) return null;
  return {
    head: text.slice(0, at),
    lines: rest.filter((l) => l !== "").map((l) => ({ op: l[0] as DiffLine["op"], text: l.slice(2) })),
  };
}

/** 変わらない行が続くところは、前後 2 行だけ残して畳む。 */
function fold(lines: DiffLine[]): (DiffLine | { skip: number })[] {
  const keep = lines.map((_, i) =>
    lines.slice(Math.max(0, i - 2), i + 3).some((x) => x.op !== " "),
  );
  const out: (DiffLine | { skip: number })[] = [];
  let skip = 0;
  lines.forEach((l, i) => {
    if (keep[i]) {
      if (skip) out.push({ skip });
      skip = 0;
      out.push(l);
    } else skip++;
  });
  if (skip) out.push({ skip });
  return out;
}

/** 差分の行を、色分けして折りたためる形で出す。 */
function DiffBlock({ lines }: { lines: DiffLine[] }) {
  const add = lines.filter((l) => l.op === "+").length;
  const del = lines.filter((l) => l.op === "-").length;
  return (
    <details open={add + del <= 12}>
      <summary>
        変更 <span className="nd-add">+{add}</span> <span className="nd-del">−{del}</span> 行
      </summary>
      <div className="diff">
        {fold(lines).map((l, i) =>
          "skip" in l ? (
            <div key={i} className="diff-skip">… 変わらない {l.skip} 行 …</div>
          ) : (
            <div key={i} className={`diff-line ${l.op === "+" ? "add" : l.op === "-" ? "del" : "ctx"}`}>
              <span className="diff-op">{l.op === " " ? "" : l.op === "-" ? "−" : "+"}</span>
              <span className="diff-text">{l.text ? <RichText text={l.text} /> : " "}</span>
            </div>
          ),
        )}
      </div>
    </details>
  );
}

export function DiffView({ head, lines }: { head: string; lines: DiffLine[] }) {
  return (
    <div className="msg-body notice-diff">
      <div className="nd-head">{head}</div>
      <DiffBlock lines={lines} />
    </div>
  );
}

const isDiffLine = (l: string) => /^[+\- ] /.test(l) || l === "+" || l === "-";

/**
 * 管理アプリの知らせ。文の途中に差分（行頭が「+ 」「- 」「  」の行が続くところ）があれば、そこだけ差分として出す
 * （設定の変更で、覚え書きや共通の指示の違いを、ほかの項目と一緒に知らせるとき）。
 */
export function AppNotice({ text }: { text: string }) {
  const whole = splitDiff(text);
  if (whole) return <DiffView head={whole.head} lines={whole.lines} />;
  const lines = text.split("\n");
  const parts: ({ text: string } | { diff: DiffLine[] })[] = [];
  let i = 0;
  while (i < lines.length) {
    let j = i;
    while (j < lines.length && isDiffLine(lines[j])) j++;
    const run = lines.slice(i, j);
    if (run.length >= 2 && run.some((l) => l.startsWith("+") || l.startsWith("-"))) {
      parts.push({ diff: run.map((l) => ({ op: l[0] as DiffLine["op"], text: l.slice(2) })) });
      i = j;
      continue;
    }
    // 差分でない行は、次の差分の始まりまでまとめる
    let k = Math.max(j, i + 1);
    while (k < lines.length && !(isDiffLine(lines[k]) && isDiffLine(lines[k + 1] ?? ""))) k++;
    parts.push({ text: lines.slice(i, k).join("\n") });
    i = k;
  }
  if (!parts.some((p) => "diff" in p)) {
    return (
      <div className="msg-body rich">
        <RichText text={text} />
      </div>
    );
  }
  return (
    <div className="msg-body notice-diff">
      {parts.map((p, n) =>
        "diff" in p ? (
          <div key={n} className="nd-block">
            <DiffBlock lines={p.diff} />
          </div>
        ) : (
          <div key={n} className="nd-head rich">
            <RichText text={p.text} />
          </div>
        ),
      )}
    </div>
  );
}
