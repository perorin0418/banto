// ターミナル画面。裏側で動く `koya attach` の入出力を xterm.js でつなぐ。
import { useEffect, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { api, onTermExit, onTermOutput } from "./api";

function decode(b64: string): Uint8Array {
  const s = atob(b64);
  const out = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i);
  return out;
}

/** クリップボードに書く。使えなければ、選んだ文字をコピーする昔の方法で書く。 */
function copyText(text: string) {
  if (!text) return;
  const fallback = () => {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    try {
      document.execCommand("copy");
    } finally {
      ta.remove();
    }
  };
  if (navigator.clipboard?.writeText) navigator.clipboard.writeText(text).catch(fallback);
  else fallback();
}

/** OSC 52（端末の中のプログラムがクリップボードに書く知らせ。tmux でマウスで選ぶと送られる）の中身を文字にする。 */
function osc52Text(data: string): string | null {
  const i = data.indexOf(";");
  if (i < 0) return null;
  const b64 = data.slice(i + 1);
  // "?" はクリップボードの中身を読ませる問い合わせ。読ませない
  if (!b64 || b64 === "?") return null;
  try {
    return new TextDecoder().decode(decode(b64));
  } catch {
    return null;
  }
}

export function TerminalPane({ name, onClose }: { name: string; onClose: () => void }) {
  const el = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);
  const [ended, setEnded] = useState(false);

  useEffect(() => {
    const term = new Terminal({
      fontFamily: '"Cascadia Mono", "Noto Sans Mono CJK JP", monospace',
      fontSize: 13,
      cursorBlink: true,
      theme: { background: "#0d1117", foreground: "#e6edf3" },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el.current!);
    fit.fit();

    // コピーと貼り付け。xterm.js は Ctrl+C・Ctrl+V をそのまま端末に送るので、ここで分ける
    // - Ctrl+C: 文字を選んでいればコピー（選んでいなければ、今までどおり中断の Ctrl+C を送る）。Ctrl+Shift+C はいつもコピー
    // - Ctrl+V・Ctrl+Shift+V: 端末に送らず、ブラウザーの貼り付けに任せる（xterm.js が貼り付けを受けて端末に送る）
    term.attachCustomKeyEventHandler((e) => {
      if (e.type !== "keydown" || !e.ctrlKey || e.altKey || e.metaKey) return true;
      const k = e.key.toLowerCase();
      if (k === "c" && (e.shiftKey || term.hasSelection())) {
        copyText(term.getSelection());
        term.clearSelection();
        e.preventDefault();
        return false;
      }
      if (k === "v") return false;
      return true;
    });
    // tmux でマウスで選んだ文字（OSC 52 で届く）をクリップボードに入れる
    const osc = term.parser.registerOscHandler(52, (data) => {
      const text = osc52Text(data);
      if (text) copyText(text);
      return true;
    });

    let id: number | null = null;
    let disposed = false;
    // 端末の番号が分かる前に届いた出力と終わりの知らせ（準備中の端末は、つないだ直後にこれまでの出力をまとめて送ってくる）
    const early: { id: number; data: string }[] = [];
    const earlyExit = new Set<number>();
    const unlisten: Promise<() => void>[] = [
      onTermOutput((p) => {
        if (id === null) early.push(p);
        else if (p.id === id) term.write(decode(p.data));
      }),
      onTermExit((x) => {
        if (id === null) earlyExit.add(x);
        else if (x === id) setEnded(true);
      }),
    ];
    // 出力を受け取る準備ができてから開く（最初の出力を取りこぼさないため）
    Promise.all(unlisten)
      .then(() => api.termOpen(name, term.cols, term.rows))
      .then((x) => {
        if (disposed) {
          api.termClose(x);
          return;
        }
        id = x;
        for (const p of early) if (p.id === x) term.write(decode(p.data));
        early.length = 0;
        if (earlyExit.has(x)) setEnded(true);
        term.focus();
      })
      .catch((e) => setError(String(e)));

    const sub = term.onData((d) => {
      if (id !== null) api.termWrite(id, d);
    });
    const ro = new ResizeObserver(() => {
      fit.fit();
      if (id !== null) api.termResize(id, term.cols, term.rows);
    });
    ro.observe(el.current!);

    return () => {
      disposed = true;
      ro.disconnect();
      sub.dispose();
      osc.dispose();
      unlisten.forEach((u) => u.then((f) => f()));
      if (id !== null) api.termClose(id);
      term.dispose();
    };
  }, [name]);

  return (
    <div className="term-overlay" role="dialog" aria-label={`${name} の画面`}>
      <div className="term-head">
        <span className="term-title">{name} の画面</span>
        <span className="term-hint">
          マウスで選ぶとコピー（Shift を押しながらでも選べます。そのときは Ctrl+C でコピー）・Ctrl+V で貼り付け。閉じてもセッションは動き続けます
        </span>
        <button className="btn ghost" onClick={onClose}>閉じる</button>
      </div>
      {error && <div className="banner error">{error}</div>}
      {ended && <div className="banner">接続が切れました。閉じて開き直してください。</div>}
      <div className="term-body" ref={el} />
    </div>
  );
}
