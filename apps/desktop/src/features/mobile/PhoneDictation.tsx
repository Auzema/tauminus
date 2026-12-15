// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useLayoutEffect, useRef, useState } from "react";

interface SpeechResult extends Event {
  resultIndex: number;
  results: ArrayLike<{ isFinal: boolean; 0: { transcript: string } }>;
}

interface Recognition {
  processLocally: boolean;
  addEventListener(type: "result", handler: (event: SpeechResult) => void): void;
  addEventListener(type: "start" | "error" | "end", handler: () => void): void;
  start(): void;
  stop(): void;
  abort(): void;
}

interface LocalSpeech {
  new (): Recognition;
  readonly prototype: Recognition;
}

export function PhoneDictation({
  append,
  listening,
  setListening,
}: {
  append: (words: string) => void;
  listening: boolean;
  setListening: (listening: boolean) => void;
}) {
  const speech = (window as Window & { SpeechRecognition?: LocalSpeech }).SpeechRecognition;
  const active = useRef<{ engine: Recognition; stopRequested: boolean } | null>(null);
  const [error, setError] = useState(false);

  useLayoutEffect(() => {
    const release = () => {
      const session = active.current;
      if (!session) return;
      active.current = null;
      session.engine.abort();
      setListening(false);
    };
    const onVisibility = () => {
      if (document.visibilityState === "hidden") release();
    };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("pagehide", release);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("pagehide", release);
      release();
    };
  }, [setListening]);

  if (!speech || !("processLocally" in speech.prototype)) return null;
  const toggle = () => {
    if (active.current) {
      active.current.stopRequested = true;
      active.current.engine.stop();
      return;
    }
    if (document.visibilityState === "hidden") return;
    setError(false);
    try {
      const engine = new speech();
      engine.processLocally = true;
      const session = { engine, stopRequested: false };
      engine.addEventListener("start", () => {
        // Some engines ignore stop and abort until microphone startup completes.
        if (active.current !== session) engine.abort();
        else if (session.stopRequested) engine.stop();
      });
      engine.addEventListener("result", (event) => {
        if (active.current !== session) return;
        for (let i = event.resultIndex; i < event.results.length; i++) {
          const result = event.results[i];
          if (result?.isFinal && result[0].transcript.trim()) append(result[0].transcript.trim());
        }
      });
      engine.addEventListener("end", () => {
        if (active.current !== session) return;
        active.current = null;
        setListening(false);
      });
      engine.addEventListener("error", () => {
        if (active.current !== session) return;
        active.current = null;
        setListening(false);
        setError(true);
      });
      active.current = session;
      setListening(true);
      engine.start();
    } catch {
      active.current = null;
      setListening(false);
      setError(true);
    }
  };
  return (
    <>
      <button type="button" className="tm-btn" onClick={toggle} aria-pressed={listening}>
        {listening ? "Stop dictation" : "Dictate on device"}
      </button>
      {error && <output>On-device dictation is unavailable. You can still type your draft.</output>}
    </>
  );
}
