// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- each step of these tests settles before the next */

import { afterEach, describe, expect, expectTypeOf, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import type {
  AgentKeyView,
  ForegroundAgentView,
  ForegroundView,
  GridSize,
  ObservedAgentView,
  SessionClient,
  SessionEvents,
  SessionSpec,
  TerminalSession,
} from "@/ipc/index.ts";
import { FakeObservedSessions } from "@/ipc/fake-observed-sessions.ts";
import { ObservedAgentsStore } from "@/features/agents/observed-store.ts";

import "@/app/styles.css";

import { TerminalController } from "./controller.ts";
import { FIRST_LOOK_MS } from "./foreground.ts";
import { TerminalView } from "./TerminalView.tsx";

/** The eight identifiers the legacy foreground path recognizes, and their names. */
const FOREGROUND: readonly (readonly [ForegroundAgentView, string])[] = [
  ["claude-code", "Claude Code"],
  ["codex", "Codex"],
  ["opencode", "OpenCode"],
  ["gemini-cli", "Gemini CLI"],
  ["hermes", "Hermes"],
  ["omp", "oh-my-pi"],
  ["pi", "Pi"],
  ["cursor", "Cursor"],
];

/** The six whose adapters are not verified: a badge only, through the owning detector. */
const BADGE_ONLY = ["gemini-cli", "opencode", "hermes", "pi", "omp", "cursor"];

/** A session client whose sessions the test opens and ends by hand. */
class FakeSessions implements SessionClient {
  opened: { spec: SessionSpec; size: GridSize; events: SessionEvents }[] = [];
  /** What each session's foreground read finds. */
  agent: ForegroundAgentView | null = null;
  readonly reads = vi.fn<(id: number) => void>();
  #next = 1;
  #resolve: ((session: TerminalSession) => void) | undefined;

  open(spec: SessionSpec, size: GridSize, events: SessionEvents): Promise<TerminalSession> {
    this.opened.push({ spec, size, events });
    return new Promise((resolve) => {
      this.#resolve = resolve;
    });
  }

  /** Opens session `id`, the next one by default. */
  resolveOpen(id = this.#next): TerminalSession {
    this.#next = id + 1;
    const session: TerminalSession = {
      id: String(id),
      write: async () => {},
      writeBytes: async () => {},
      resize: async () => {},
      acknowledge: async () => {},
      close: async () => {},
      foreground: () => {
        this.reads(id);
        return Promise.resolve<ForegroundView>({
          running: this.agent !== null,
          agent: this.agent,
        });
      },
    };
    this.#resolve?.(session);
    return session;
  }

  get events(): SessionEvents {
    const latest = this.opened.at(-1);
    if (!latest) throw new Error("no session opened");
    return latest.events;
  }
}

const controllers: TerminalController[] = [];
const stores: ObservedAgentsStore[] = [];

afterEach(() => {
  for (const controller of controllers.splice(0)) controller.dispose();
  for (const store of stores.splice(0)) store.stop();
});

function row(sessionId: string, cliId: string, generation = 1, n = 1): ObservedAgentView {
  return {
    observationId: `o${n}`,
    sessionId,
    generation,
    cliId,
    activity: "unknown",
    inputKind: null,
    result: null,
    source: null,
    stale: false,
    revision: 1,
  };
}

/** A local pane over `fake`'s observer, mounted and running session `id`. */
async function pane(fake: FakeObservedSessions | undefined, id = 1) {
  const sessions = new FakeSessions();
  let store: ObservedAgentsStore | undefined;
  if (fake) {
    store = new ObservedAgentsStore(fake);
    stores.push(store);
    await store.start();
  }
  const controller = new TerminalController(sessions, {
    spec: { kind: "local", project: "home" },
    ...(store ? { observer: store } : {}),
  });
  controllers.push(controller);
  await render(<TerminalView controller={controller} className="h-[300px] w-[600px]" />);
  sessions.resolveOpen(id);
  await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
  return { sessions, controller, store };
}

async function enter(controller: TerminalController) {
  controller.focus();
  await userEvent.keyboard("{Enter}");
}

/** Waits past the legacy watch's first look. */
const firstLook = () => new Promise((resolve) => setTimeout(resolve, FIRST_LOOK_MS + 200));

describe("the detector that owns a pane (ADR 0051, #1047)", () => {
  it("keeps the legacy watch for every foreground identifier without an observer", async () => {
    const { sessions, controller } = await pane(undefined);
    expect(controller.detector).toBe("legacy");
    for (const [id, name] of FOREGROUND) {
      sessions.agent = id;
      await enter(controller);
      await expect.poll(() => controller.foregroundAgent, { timeout: 3000 }).toBe(name);
    }
  });

  it("keeps the legacy watch while the shipped switch is off, without asking per pane", async () => {
    const fake = new FakeObservedSessions();
    const { sessions, controller } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("legacy");
    sessions.agent = "codex";
    await enter(controller);
    await expect.poll(() => controller.foregroundAgent, { timeout: 3000 }).toBe("Codex");
    expect(fake.calls.detector).toBe(0);
  });

  it.each(FOREGROUND)(
    "shows %s from the observer's run and never reads the legacy path",
    async (id, name) => {
      const fake = new FakeObservedSessions().passive();
      fake.detectors.set("1", { detector: "observer" });
      const { sessions, controller } = await pane(fake);
      await expect.poll(() => controller.detector).toBe("observer");
      sessions.agent = id;
      await enter(controller);
      await firstLook();
      expect(sessions.reads).not.toHaveBeenCalled();
      expect(controller.foregroundAgent).toBeUndefined();
      const changed = vi.fn<() => void>();
      controller.subscribe(changed);
      fake.send({ kind: "upsert", seq: 1, row: row("1", id) });
      expect(controller.foregroundAgent).toBe(name);
      expect(changed).toHaveBeenCalled();
    },
  );

  it.each(BADGE_ONLY)("shows %s as a badge only: no run, no row", async (id) => {
    const fake = new FakeObservedSessions().passive();
    fake.detectors.set("1", { detector: "observer" });
    const { controller, store } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("observer");
    fake.send({ kind: "badge", seq: 1, sessionId: "1", cliId: id });
    expect(controller.foregroundAgent).toBe(FOREGROUND.find(([key]) => key === id)?.[1]);
    expect(store?.rows()).toEqual([]);
    expect(store?.pane("1")).toEqual({ kind: "badge", cliId: id });
  });

  it("follows switches between products in one shell, one mark at a time", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.detectors.set("1", { detector: "observer" });
    const { controller } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("observer");
    const marks: (string | undefined)[] = [];
    controller.subscribe(() => {
      if (marks.at(-1) !== controller.foregroundAgent) marks.push(controller.foregroundAgent);
    });
    fake.send({ kind: "badge", seq: 1, sessionId: "1", cliId: "gemini-cli" });
    fake.send(
      { kind: "badge", seq: 2, sessionId: "1", cliId: null },
      { kind: "upsert", seq: 3, row: row("1", "claude-code", 1, 1) },
    );
    fake.send(
      { kind: "removed", seq: 4, observationId: "o1" },
      { kind: "upsert", seq: 5, row: row("1", "codex", 2, 2) },
    );
    fake.send({ kind: "removed", seq: 6, observationId: "o2" });
    fake.send({ kind: "badge", seq: 7, sessionId: "1", cliId: "cursor" });
    // A late upsert of the run that exited never brings it back.
    fake.send({ kind: "upsert", seq: 8, row: { ...row("1", "claude-code", 1, 1), revision: 4 } });
    expect(marks).toEqual(["Gemini CLI", "Claude Code", "Codex", undefined, "Cursor"]);
    expect(controller.foregroundAgent).toBe("Cursor");
  });

  it("shows another session's run in no pane", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.detectors.set("1", { detector: "observer" });
    const { controller } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("observer");
    fake.send({ kind: "upsert", seq: 1, row: row("2", "codex") });
    expect(controller.foregroundAgent).toBeUndefined();
  });

  it("gives a managed pane to the managed path and disposes the legacy watch", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.detectors.set("1", { detector: "managed" });
    const { sessions, controller } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("managed");
    sessions.agent = "claude-code";
    await enter(controller);
    await firstLook();
    expect(sessions.reads).not.toHaveBeenCalled();
    fake.send({ kind: "upsert", seq: 1, row: row("1", "claude-code") });
    expect(controller.foregroundAgent).toBeUndefined();
  });

  it("lets the legacy watch wait while the claim is read, then look once", async () => {
    const fake = new FakeObservedSessions().passive();
    let answer!: (claim: null) => void;
    vi.spyOn(fake, "detector").mockReturnValue(
      new Promise((resolve) => {
        answer = resolve;
      }),
    );
    const { sessions, controller } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("pending");
    sessions.agent = "pi";
    await enter(controller);
    await firstLook();
    expect(sessions.reads).not.toHaveBeenCalled();
    // No detector claimed the session: the legacy path keeps it.
    answer(null);
    await expect.poll(() => controller.detector).toBe("legacy");
    await expect.poll(() => controller.foregroundAgent, { timeout: 3000 }).toBe("Pi");
    expect(sessions.reads).toHaveBeenCalledTimes(1);
  });

  it("goes back to the legacy path once when the observer stops", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.detectors.set("1", { detector: "observer" });
    const { sessions, controller, store } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("observer");
    fake.send({ kind: "upsert", seq: 1, row: row("1", "codex") });
    expect(controller.foregroundAgent).toBe("Codex");

    // The rollback drops the observer's rows and its subscription.
    store?.stop();
    expect(controller.detector).toBe("legacy");
    await expect.poll(() => fake.subscribers).toBe(0);
    expect(controller.foregroundAgent).toBeUndefined();
    fake.send({ kind: "upsert", seq: 2, row: row("1", "hermes", 1, 2) });
    expect(controller.foregroundAgent).toBeUndefined();
    // The legacy watch is back, once: one look per Enter.
    sessions.agent = "omp";
    await enter(controller);
    await expect.poll(() => controller.foregroundAgent, { timeout: 3000 }).toBe("oh-my-pi");
    expect(sessions.reads).toHaveBeenCalledTimes(1);
    store?.stop();
    sessions.agent = null;
    await enter(controller);
    await expect.poll(() => controller.foregroundAgent, { timeout: 3000 }).toBeUndefined();
    expect(sessions.reads).toHaveBeenCalledTimes(2);
  });

  it("keeps the legacy path when the observer stops while the claim is read", async () => {
    const fake = new FakeObservedSessions().passive();
    let answer!: (claim: { detector: "observer" }) => void;
    vi.spyOn(fake, "detector").mockReturnValue(
      new Promise((resolve) => {
        answer = resolve;
      }),
    );
    const { sessions, controller, store } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("pending");
    sessions.agent = "pi";
    await enter(controller);
    // A rollback while the answer is held: the stopped store sends nothing.
    store?.stop();
    answer({ detector: "observer" });
    await expect.poll(() => controller.detector).toBe("legacy");
    // The held Enter is looked at once, by the legacy watch.
    await expect.poll(() => controller.foregroundAgent, { timeout: 3000 }).toBe("Pi");
    expect(sessions.reads).toHaveBeenCalledTimes(1);
  });

  it("ignores a claim that comes after its session ended", async () => {
    const fake = new FakeObservedSessions().passive();
    let answer!: (claim: { detector: "observer" }) => void;
    vi.spyOn(fake, "detector").mockReturnValue(
      new Promise((resolve) => {
        answer = resolve;
      }),
    );
    const { sessions, controller } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("pending");
    sessions.events.onExit(0);
    await expect.poll(() => controller.status.kind).toBe("exited");
    answer({ detector: "observer" });
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(controller.detector).toBe("pending");
  });

  it("stops following the observer when the pane closes", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.detectors.set("1", { detector: "observer" });
    const { controller } = await pane(fake);
    await expect.poll(() => controller.detector).toBe("observer");
    const changed = vi.fn<() => void>();
    controller.subscribe(changed);
    controller.dispose();
    fake.send({ kind: "upsert", seq: 1, row: row("1", "codex") });
    expect(changed).not.toHaveBeenCalled();
  });

  it("keeps observed ids out of the managed keys", () => {
    expectTypeOf<ObservedAgentView>().not.toMatchTypeOf<AgentKeyView>();
    expectTypeOf<ObservedAgentView["observationId"]>().not.toMatchTypeOf<AgentKeyView>();
  });
});
