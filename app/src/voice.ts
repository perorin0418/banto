// 番頭の返事の読み上げ（VOICEVOX・冥鳴ひまり）。
// 合成は管理アプリ（VOICEVOX のコンテナ）がし、再生はここでする。
// 読み上げを入れているあいだ、番頭の新しい返事を短く分けて合成し、再生する（先の分を合成しておく）。
import { createContext, useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { ChatEntry } from "./api";

export type VoiceState = { state: "off" | "starting" | "ready" } | { state: "failed"; detail: string };

/** VOICEVOX の利用規約にあるクレジット */
export const VOICE_CREDIT = "VOICEVOX:冥鳴ひまり";

const KEY = "banto.voice";
/** 読んでいるあいだに、いくつ先まで合成しておくか */
const AHEAD = 3;

export interface Voice {
  on: boolean;
  state: VoiceState;
  toggle: () => void;
  /** 1つの文章を読む（読み上げ中のものの後ろに並べる） */
  speak: (text: string) => void;
  /** 今読んでいるものと、並んでいるものをやめる */
  hush: () => void;
  speaking: boolean;
}

export const VoiceContext = createContext<Voice | null>(null);

export function useVoice(chat: ChatEntry[] | undefined): Voice {
  const [on, setOn] = useState(() => {
    try {
      return localStorage.getItem(KEY) === "on";
    } catch {
      return false;
    }
  });
  const [state, setState] = useState<VoiceState>({ state: "off" });
  const [speaking, setSpeaking] = useState(false);
  const onRef = useRef(on);
  onRef.current = on;
  const queue = useRef<string[]>([]);
  const running = useRef(false);
  const audio = useRef<HTMLAudioElement | null>(null);
  /** 読んだ（読まないことにした）最後の発言の番号。起動したときは、今ある発言を読まない */
  const lastSeen = useRef<number | null>(null);
  /** やめた回数（やめたら、合成中のものも鳴らさない） */
  const gen = useRef(0);

  useEffect(() => {
    try {
      localStorage.setItem(KEY, on ? "on" : "off");
    } catch {
      /* 覚えられなくても動く */
    }
    if (on) invoke<VoiceState>("voice_start").then(setState).catch(() => {});
  }, [on]);

  // 準備ができるまで（と、できた後も止まっていないか）ときどき確かめる
  useEffect(() => {
    if (!on) return;
    const t = setInterval(() => invoke<VoiceState>("voice_state").then(setState).catch(() => {}), 2000);
    return () => clearInterval(t);
  }, [on]);

  const play = (b64: string, g: number) =>
    new Promise<void>((resolve) => {
      if (g !== gen.current) return resolve();
      const a = new Audio(`data:audio/wav;base64,${b64}`);
      audio.current = a;
      a.onended = () => resolve();
      a.onerror = () => resolve();
      a.play().catch(() => resolve());
    });

  const run = useCallback(async () => {
    if (running.current) return;
    running.current = true;
    setSpeaking(true);
    const g = gen.current;
    try {
      while (queue.current.length && g === gen.current) {
        const text = queue.current.shift()!;
        const lines = await invoke<string[]>("voice_sentences", { text });
        // 合成は1つずつ順に頼み（エンジンを取り合わない）、読んでいるあいだに AHEAD 個先まで進めておく。
        // 単位は短いので、合成が読む速さより先に進み、長めの単位が来ても待たずに続けて読める
        let chain: Promise<unknown> = Promise.resolve();
        const synth = (i: number): Promise<string | null> => {
          const p = chain.then(() => (g === gen.current ? invoke<string>("voice_synth", { text: lines[i] }) : null)).catch(() => null);
          chain = p;
          return p;
        };
        const jobs = lines.slice(0, AHEAD).map((_, i) => synth(i));
        for (let i = 0; i < lines.length && g === gen.current; i++) {
          const b64 = await jobs[i];
          if (i + AHEAD < lines.length) jobs.push(synth(i + AHEAD));
          if (!b64) break;
          await play(b64, g);
        }
      }
    } finally {
      running.current = false;
      setSpeaking(false);
      // やめた後に並んだものがあれば、続けて読む
      if (queue.current.length && g !== gen.current) void run();
    }
  }, []);

  const speak = useCallback(
    (text: string) => {
      queue.current.push(text);
      void run();
    },
    [run],
  );

  const hush = useCallback(() => {
    gen.current++;
    queue.current = [];
    audio.current?.pause();
    audio.current = null;
  }, []);

  // 番頭の新しい返事を読む（読み上げを入れていて、準備ができているときだけ。それまでに届いたものは読まない）
  useEffect(() => {
    if (!chat) return;
    const max = Math.max(0, ...chat.map((c) => c.id));
    const from = lastSeen.current;
    lastSeen.current = max;
    if (from === null || !on || state.state !== "ready") return;
    for (const c of chat) {
      if (c.id > from && c.from === "manager") speak(c.text);
    }
  }, [chat, on, state.state, speak]);

  const toggle = useCallback(() => {
    if (onRef.current) {
      hush();
      setOn(false);
      setState({ state: "off" });
      invoke("voice_stop").catch(() => {});
    } else {
      setOn(true);
    }
  }, [hush]);

  return { on, state, toggle, speak, hush, speaking };
}

/** 読み上げのボタンに出す言葉。 */
export function voiceLabel(v: Voice): string {
  if (!v.on) return "読み上げ";
  switch (v.state.state) {
    case "starting":
      return "読み上げ: 準備中…";
    case "ready":
      return v.speaking ? "読み上げ中" : "読み上げ: オン";
    case "failed":
      return "読み上げ: 失敗";
    default:
      return "読み上げ";
  }
}
