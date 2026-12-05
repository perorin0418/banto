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

    let id: number | null = null;
    let disposed = false;
    const unlisten: Promise<() => void>[] = [
      onTermOutput((p) => {
        if (p.id === id) term.write(decode(p.data));
      }),
      onTermExit((x) => {
        if (x === id) setEnded(true);
      }),
    ];
    api
      .termOpen(name, term.cols, term.rows)
      .then((x) => {
        if (disposed) {
          api.termClose(x);
          return;
        }
        id = x;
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
      unlisten.forEach((u) => u.then((f) => f()));
      if (id !== null) api.termClose(id);
      term.dispose();
    };
  }, [name]);

  return (
    <div className="term-overlay" role="dialog" aria-label={`${name} の画面`}>
      <div className="term-head">
        <span className="term-title">{name} の画面</span>
        <span className="term-hint">閉じてもセッションは動き続けます</span>
        <button className="btn ghost" onClick={onClose}>閉じる</button>
      </div>
      {error && <div className="banner error">{error}</div>}
      {ended && <div className="banner">接続が切れました。閉じて開き直してください。</div>}
      <div className="term-body" ref={el} />
    </div>
  );
}
