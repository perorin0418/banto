// チャットの文を読みやすく表示する。
// - 番頭やワーカーが書く簡単な Markdown（見出し・箇条書き・**太字**・`コード`）を整えて見せる（HTML は作らず、文字のまま要素にする）。
// - 管理アプリの知らせのうち、差分（行頭が「+ 」「- 」「  」）が付いたものは、色分けした差分として折りたたんで見せる。

import type { ReactNode } from "react";

/** 1行の中の **太字** と `コード`。 */
function inline(s: string, key: string): ReactNode[] {
  const out: ReactNode[] = [];
  const re = /(\*\*[^*]+\*\*|`[^`]+`)/g;
  let last = 0;
  let m: RegExpExecArray | null;
  let i = 0;
  while ((m = re.exec(s))) {
    if (m.index > last) out.push(s.slice(last, m.index));
    const t = m[0];
    out.push(
      t.startsWith("**") ? <strong key={`${key}-${i++}`}>{t.slice(2, -2)}</strong> : <code key={`${key}-${i++}`}>{t.slice(1, -1)}</code>,
    );
    last = m.index + t.length;
  }
  if (last < s.length) out.push(s.slice(last));
  return out;
}

/** 行ごとに、見出し・箇条書き・ふつうの行を見分けて並べる。 */
export function RichText({ text }: { text: string }) {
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
        if (h) return <div key={k} className="rt-h">{inline(h[1], k)}</div>;
        const li = /^(\s*)(?:[-*・]|\d+[.)])\s+(.*)$/.exec(l);
        if (li) {
          const num = /^\s*(\d+[.)])/.exec(l)?.[1];
          return (
            <div key={k} className="rt-li" style={{ paddingLeft: `${1.1 + li[1].length * 0.5}em` }}>
              <span className="rt-mark">{num ?? "・"}</span>
              {inline(li[2], k)}
            </div>
          );
        }
        if (!l.trim()) return <div key={k} className="rt-gap" />;
        return <div key={k}>{inline(l, k)}</div>;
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

export function DiffView({ head, lines }: { head: string; lines: DiffLine[] }) {
  const add = lines.filter((l) => l.op === "+").length;
  const del = lines.filter((l) => l.op === "-").length;
  return (
    <div className="msg-body notice-diff">
      <div className="nd-head">{head}</div>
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
    </div>
  );
}
