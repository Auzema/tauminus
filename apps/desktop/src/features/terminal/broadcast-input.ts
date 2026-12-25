// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { AutomaticInput } from "@/features/terminal/auto-input.ts";
import { tauriAgents, type AgentInputGuardView } from "@/ipc/index.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { Broadcast, typedByUser } from "@/features/workspace/broadcast.ts";
import { type PaneId, paneIds } from "@/features/workspace/layout.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import type { WindowState, WorkbenchOptions } from "@/app/window-state.ts";
import type { Workbench } from "@/app/workbench.ts";

/** How long keys typed after a line wait for a prompt to show. */
const HOLD_MS = 500;

/** Enter, Ctrl+C, or Ctrl+D: the end of a secret typed at a prompt. */
// oxlint-disable-next-line no-control-regex -- these keys are controls
const ENDS_SECRET = /[\r\n\u0003\u0004]/u;

/**
 * Where a typed key may be mirrored, fixed when the key arrives: a key held
 * past a restore or a broadcast change still goes only where it could go
 * when it was typed.
 */
interface Route {
  /** The panes the key may reach: none while a maximised tab pauses broadcast. */
  readonly peers: ReadonlyMap<
    PaneId,
    { session: string | undefined; membership: number | undefined }
  >;
  readonly sourceMembership: number | undefined;
  readonly sourceSession: string | undefined;
  readonly sourceAdmission?: Promise<boolean>;
  readonly acceptance?: boolean;
  /** The source's output parsed when a completion was accepted: its line. */
  readonly sourceSeen?: number;
}

/** A key held after a line went out, with the route it had when typed. */
interface HeldKey {
  readonly data: string;
  readonly route: Route;
}

/** A promise and what settles it. */
function deferred<T>(): { promise: Promise<T>; done: (value: T) => void } {
  let done: ((value: T) => void) | undefined;
  const promise = new Promise<T>((resolve) => {
    done = resolve;
  });
  // The executor runs at once, so `done` is set here.
  return { promise, done: done ?? noop };
}

function noop(): void {}

/** Routes terminal input through broadcast membership, session and authentication checks. */
export class BroadcastInput {
  get #state(): WindowState {
    return this.#app.getState();
  }

  readonly #app: Workbench;

  constructor(app: Workbench, options: WorkbenchOptions) {
    this.#app = app;
    this.automaticInput = new AutomaticInput(options.gateInput ?? tauriAgents.gateInput);
  }

  /** The panes that type together. */
  readonly broadcast = new Broadcast(
    (pane) => this.#app.workspace.terminal(pane)?.invalidateInput(),
    (error) =>
      this.#app.hosts.notify(`Broadcast selection could not be updated: ${messageOf(error)}`),
  );

  readonly automaticInput: AutomaticInput;

  /** Settles once a host pane's session is up and its startup snippets typed. */
  readonly #ready = new WeakMap<
    TerminalController,
    {
      promise: Promise<string | undefined>;
    }
  >();

  /** When each kind of skipped-input notice was last shown, so each shows at most every 2 s. */
  readonly #heldBackAt = new Map<string, number>();

  /**
   * Panes where the user is typing a secret, with the screen row it is typed
   * on. It ends at Enter, Ctrl+C or Ctrl+D, or once the cursor leaves that row:
   * a `*` echo stays on the prompt's row, a timed-out prompt or a new shell
   * prompt does not.
   */
  readonly #secret = new Map<PaneId, number>();

  /** A prompt can appear and disappear while a native gate check is in flight. */
  readonly #authRevision = new WeakMap<TerminalController, number>();

  /**
   * Keys held after a line went out, with whether the source showed an
   * authentication prompt at any moment while they were held.
   */
  readonly #held = new Map<
    PaneId,
    {
      keys: HeldKey[];
      timer: ReturnType<typeof setTimeout>;
      secret: boolean;
      stop: () => void;
    }
  >();

  /** False from each start of a host pane's session until its startup snippets are typed. */
  readonly #startupTyped = new WeakMap<TerminalController, boolean>();

  /** Broadcast panes the maximised tab hid while their source was typed into. */
  readonly #missed = new Set<PaneId>();

  /**
   * Sends what the user typed in `from` to the other panes of its tab it
   * broadcasts with. For half a second after any line, keys wait: a
   * password typed ahead of its prompt must be judged once the prompt
   * shows, and broadcast may come on before it does. Ctrl+C never waits,
   * and drops what did.
   */
  #broadcastFrom(from: PaneId, data: string, route?: Route): void {
    if (typedByUser(data)) this.#route(from, data, route ?? this.#typedRoute(from));
  }

  #typedRoute(from: PaneId): Route {
    const { reached, paused } = this.#reachOf(from);
    // Panes a maximised tab hides miss this key: the restore says so.
    if (paused) for (const pane of reached) this.#missed.add(pane);
    return this.#inputRoute(from, paused ? [] : reached);
  }

  /**
   * For a key that `from` types only once its session is shown: sends it then,
   * to the panes it could reach when it was typed.
   */
  #broadcastLater(from: PaneId): (data: string) => void {
    const route = this.#typedRoute(from);
    return (data) => {
      const sourceSession = this.#app.workspace.terminal(from)?.sessionId;
      // Mouse reports wait like keys do, and belong to this pane only.
      this.#broadcastFrom(from, data, { ...route, sourceSession });
    };
  }

  #inputRoute(from: PaneId, peers: readonly PaneId[], acceptance = false): Route {
    const source = this.#app.workspace.terminal(from);
    const pending = source?.pendingCompletion;
    return {
      peers: new Map(
        peers.map((pane) => [
          pane,
          {
            session: this.#app.workspace.terminal(pane)?.sessionId,
            membership: this.broadcast.membership(pane),
          },
        ]),
      ),
      sourceMembership: this.broadcast.membership(from),
      sourceSession: source?.sessionId,
      ...(pending ? { sourceAdmission: pending } : {}),
      ...(acceptance && source ? { sourceSeen: source.outputSeen } : {}),
      acceptance,
    };
  }

  /**
   * The panes of `from`'s tab it broadcasts to now, and whether a maximised
   * tab pauses them. No side effects. O(P).
   */
  #reachOf(from: PaneId): { reached: PaneId[]; paused: boolean } {
    const tab = this.#app.workspace.getSnapshot().tabs.find((t) => paneIds(t.root).includes(from));
    if (!tab) return { reached: [], paused: false };
    const inTab = new Set(paneIds(tab.root));
    const reached = this.broadcast.targets(from).filter((pane) => inTab.has(pane));
    return { reached, paused: this.#state.maximized === tab.id };
  }

  /** Completion belongs to the focused terminal and its selected peers. */
  #acceptTarget(pane: PaneId, source: boolean): boolean {
    const tab = this.#app.workspace.activeTab;
    const controller = this.#app.workspace.terminal(pane);
    if (
      (tab?.kind === "terminal" || tab?.kind === "agent") &&
      paneIds(tab.root).includes(pane) &&
      (!source || tab.focused === pane) &&
      controller &&
      this.takesKeys(controller) &&
      !this.secretLatched(pane) &&
      !controller.atSecretPrompt
    )
      return true;
    this.#app.toast(`Skipped ${controller?.title || pane} (${pane}): unavailable for completion`);
    return false;
  }

  /** The panes a key `route` allowed can reach now. O(P). */
  #targetsOf(from: PaneId, route: Route): PaneId[] {
    const { reached, paused } = this.#reachOf(from);
    return paused ? [] : reached.filter((pane) => route.peers.has(pane));
  }

  /** Sends or holds `data` along `route`, the route it had when it was typed. */
  #route(from: PaneId, data: string, route: Route): void {
    const held = this.#held.get(from);
    if (data === "\u0003") {
      if (held) {
        clearTimeout(held.timer);
        held.stop();
        this.#held.delete(from);
      }
    } else if (held) {
      // Judged on arrival too: the screen before this key's echo may show a
      // prompt that is gone by the time the hold ends.
      if (this.secretLatched(from) || this.#app.workspace.terminal(from)?.atSecretPrompt)
        held.secret = true;
      held.keys.push({ data, route });
      return;
    }
    this.#deliver(from, data, route);
  }

  /**
   * A prompt that echoes `*` may stop matching after the first key, so
   * authentication input stays local until the user finishes that line.
   */
  #deliver(from: PaneId, data: string, route: Route): void {
    // Only panes it could reach both when typed and now.
    const { reached, paused } = this.#reachOf(from);
    const targets = paused ? [] : reached.filter((pane) => route.peers.has(pane));
    // A key held past a maximise misses the peers it could reach when typed.
    if (paused) for (const pane of reached) if (route.peers.has(pane)) this.#missed.add(pane);
    const line = /[\r\n]/u.test(data);
    const interrupt = data === "\u0003";
    const ends = ENDS_SECRET.test(data);
    const source = this.#app.workspace.terminal(from);
    const secret = this.secretLatched(from) || source?.atSecretPrompt === true;
    if (secret && !ends) this.#latch(from);
    if (ends) this.#secret.delete(from);
    if (secret && targets.length > 0) {
      this.#authenticationHeldBack(
        "source",
        "Broadcast held a secret back: input stayed in its own pane",
      );
    }
    for (const pane of secret ? [] : targets) {
      const controller = this.#app.workspace.terminal(pane);
      if (!controller) {
        this.broadcast.remove(pane);
      } else if (this.secretLatched(pane) || controller.atSecretPrompt) {
        this.automaticInput.skipped(
          controller.title || controller.defaultTitle,
          controller.sessionId,
          route.acceptance ? "Completion" : "Broadcast",
          "Authentication prompt",
        );
        if (route.acceptance) this.#acceptTarget(pane, false);
        this.#authenticationHeldBack(
          `target:${pane}`,
          `Broadcast skipped ${controller.title || "a pane"}: waiting for authentication`,
        );
      } else {
        const sourceSession = route.sourceSession;
        const sourceRevision = source && this.#authRevision.get(source);
        const targetRevision = this.#authRevision.get(controller);
        // What `valid` reads, as the backend checks it where the transport
        // takes the write: each pane's broadcast and sign-in changes, and
        // for a completion the source's line.
        const guards: AgentInputGuardView[] = [];
        if (controller.sessionId !== undefined)
          guards.push({ session: controller.sessionId, epoch: controller.inputEpoch, seen: null });
        if (source && sourceSession !== undefined)
          guards.push({
            session: sourceSession,
            epoch: source.inputEpoch,
            seen: route.sourceSeen ?? null,
          });
        const valid = () =>
          source !== undefined &&
          sourceSession !== undefined &&
          this.#authRevision.get(source) === sourceRevision &&
          this.#authRevision.get(controller) === targetRevision &&
          this.#app.workspace.terminal(from)?.sessionId === sourceSession &&
          this.#targetsOf(from, route).includes(pane) &&
          route.sourceMembership === this.broadcast.membership(from) &&
          route.peers.get(pane)?.membership === this.broadcast.membership(pane) &&
          route.peers.get(pane)?.session === controller.sessionId &&
          !this.secretLatched(from) &&
          !source?.atSecretPrompt &&
          !this.secretLatched(pane) &&
          (interrupt || this.takesKeys(controller)) &&
          (!route.acceptance || this.#acceptTarget(pane, false));
        if (interrupt)
          void this.automaticInput.interrupt(
            controller,
            "Broadcast interrupt",
            () => controller.interrupt(),
            valid,
            guards,
          );
        else
          void this.automaticInput.send(
            controller,
            "Broadcast",
            () => controller.typeShared(data),
            valid,
            false,
            false,
            false,
            route.sourceAdmission,
            guards,
          );
      }
    }
    // Any line, whatever its route: what comes next may be a password, a
    // retry or a second factor for a prompt not drawn yet, and broadcast
    // may come on, or a restore come, before it shows. The keys a hold
    // keeps back from peers are already in their own pane.
    if (line) this.#hold(from);
  }

  /**
   * Holds `from`'s keys for {@link HOLD_MS}. They are sent only if the source
   * showed no authentication prompt while they were held: checked as each key
   * arrives, on every screen update, at each line feed, and at release. A
   * batch that met a prompt stays in its pane whole, and its secret latch
   * follows its last key.
   */
  #hold(from: PaneId): void {
    const prev = this.#held.get(from);
    if (prev) {
      clearTimeout(prev.timer);
      prev.stop();
    }
    const source = this.#app.workspace.terminal(from);
    const watch = source?.terminal.onWriteParsed(() => {
      if (source.atSecretPrompt) held.secret = true;
    });
    // sudo reads a password typed ahead of its prompt at once and goes on:
    // the prompt, its line feed and the next shell prompt can come in one
    // chunk, parsed in one go, and the screen after it shows no prompt. So
    // the line each line feed leaves is judged too.
    const ended = source?.terminal.onLineFeed(() => {
      if (source.leftSecretPrompt) held.secret = true;
    });
    const held = {
      keys: prev?.keys ?? ([] as HeldKey[]),
      secret: prev?.secret ?? false,
      stop: () => {
        watch?.dispose();
        ended?.dispose();
      },
      timer: setTimeout(() => {
        this.#held.delete(from);
        held.stop();
        if (held.secret || this.#app.workspace.terminal(from)?.atSecretPrompt) {
          if (held.keys.length === 0) return;
          for (const { data } of held.keys) {
            if (ENDS_SECRET.test(data)) this.#secret.delete(from);
            else this.#latch(from);
          }
          if (held.keys.some(({ route }) => this.#targetsOf(from, route).length > 0)) {
            this.#authenticationHeldBack(
              "source",
              "Broadcast held a secret back: a password prompt showed while keys were held",
            );
          }
          // A held line, broadcast or not, may be a password that meets a
          // retry prompt.
          if (held.keys.some(({ data }) => /[\r\n]/u.test(data))) this.#hold(from);
          return;
        }
        const [next, ...rest] = held.keys;
        if (next === undefined) return;
        this.#deliver(from, next.data, next.route);
        for (const key of rest) this.#route(from, key.data, key.route);
      }, HOLD_MS),
    };
    this.#held.set(from, held);
  }

  /**
   * A pane takes broadcast keys while its session runs, once that start's
   * startup snippets were typed: keys sent while it connects would wait and
   * arrive before them.
   */
  takesKeys(controller: TerminalController): boolean {
    return (
      controller.getStatus().kind === "running" && this.#startupTyped.get(controller) !== false
    );
  }

  /** The absolute buffer row of `pane`'s cursor, or undefined without a terminal. */
  #cursorRow(pane: PaneId): number | undefined {
    const buffer = this.#app.workspace.terminal(pane)?.terminal.buffer.active;
    return buffer ? buffer.baseY + buffer.cursorY : undefined;
  }

  #latch(pane: PaneId): void {
    if (this.#secret.has(pane)) return;
    const row = this.#cursorRow(pane);
    if (row === undefined) return;
    this.#secret.set(pane, row);
    void this.#app.workspace.terminal(pane)?.invalidateInput();
  }

  /** Whether `pane` is still in the secret it started: same row, not ended. */
  secretLatched(pane: PaneId): boolean {
    const row = this.#secret.get(pane);
    if (row === undefined) return false;
    if (this.#cursorRow(pane) === row) return true;
    this.#secret.delete(pane);
    return false;
  }

  /** Drops `pane`'s secret latch and any keys held for it. */
  forget(pane: PaneId): void {
    this.#secret.delete(pane);
    const held = this.#held.get(pane);
    if (held) {
      clearTimeout(held.timer);
      held.stop();
      this.#held.delete(pane);
    }
  }

  #authenticationHeldBack(kind: string, message: string): void {
    const now = Date.now();
    if (now - (this.#heldBackAt.get(kind) ?? 0) < 2000) return;
    this.#heldBackAt.set(kind, now);
    this.#app.hosts.notify(message);
  }

  /**
   * Startup belongs to the first connection attempt. A lookup from that
   * stream cannot send its result after a reconnect.
   */
  startupOn(controller: TerminalController, hostId: string): void {
    const ready = deferred<string | undefined>();
    this.#ready.set(controller, ready);
    const snippets = this.#app.snippets;
    let started = false;
    const stop = controller.subscribe(() => {
      const status = controller.getStatus().kind;
      if (status === "cached" || status === "failed" || status === "exited") {
        stop();
        this.#startupTyped.delete(controller);
        ready.done(undefined);
        return;
      }
      const session = controller.sessionId;
      if (started || status !== "running" || session === undefined) return;
      started = true;
      const host = this.#app.hosts.getSnapshot().view.hosts.find((h) => h.id === hostId);
      if (!snippets || !host || host.startup.length === 0) {
        stop();
        ready.done(session);
        return;
      }
      this.#startupTyped.set(controller, false);
      snippets.client
        .startup(hostId)
        .then(async ({ text, skipped }) => {
          if (controller.sessionId !== session || controller.getStatus().kind !== "running") return;
          if (text)
            await this.automaticInput.send(
              controller,
              "Startup snippet",
              () => controller.type(text),
              () => controller.sessionId === session,
              true,
            );
          for (const s of skipped) {
            const name = snippets.find(s.id)?.name ?? s.id;
            this.#app.hosts.notify(`${host.label}: startup snippet ${name} skipped: ${s.reason}`);
          }
        })
        .catch((error: unknown) =>
          this.#app.hosts.notify(
            `${host.label}: startup snippets did not run: ${error instanceof Error ? error.message : String(error)}`,
          ),
        )
        .finally(() => {
          stop();
          this.#startupTyped.delete(controller);
          ready.done(controller.sessionId === session ? session : undefined);
        });
    });
  }

  /**
   * Hidden panes stop or start being watched, and a restore says once when
   * broadcast panes missed input while they were hidden. O(P).
   */
  maximizeChanged(before: string | undefined): void {
    if (before !== undefined) {
      const open = [...this.#missed].filter((pane) => this.#app.workspace.terminal(pane));
      if (open.length > 0) {
        const count = open.length;
        this.#app.toast(
          `Broadcast resumed. Input lines differ in ${String(count)} pane${count === 1 ? "" : "s"}`,
        );
      }
    }
    this.#missed.clear();
  }

  bindPane(paneId: PaneId, controller: TerminalController): void {
    controller.terminal.onWriteParsed(() => {
      if (this.broadcast.has(paneId) && controller.atSecretPrompt) {
        this.#authRevision.set(controller, (this.#authRevision.get(controller) ?? 0) + 1);
        void controller.invalidateInput();
      }
    });
    controller.setInputListener(
      (data) => this.#broadcastFrom(paneId, data),
      (data, valid, deliver, validated) => {
        if (!this.#acceptTarget(paneId, true)) return undefined;
        const { reached, paused } = this.#reachOf(paneId);
        const route = this.#inputRoute(paneId, paused ? [] : reached, true);
        const session = controller.sessionId;
        // The native write refuses it once the line it was accepted on
        // is gone, as `valid` does here.
        const sourceAdmission = this.automaticInput.send(
          controller,
          "Completion",
          deliver,
          () => valid() && this.#acceptTarget(paneId, true),
          false,
          false,
          false,
          undefined,
          session === undefined
            ? []
            : [{ session, epoch: controller.inputEpoch, seen: route.sourceSeen ?? null }],
        );
        // Peers type the suffix only once it reached this pane's shell
        // at the prompt it was accepted for.
        this.#route(paneId, data, { ...route, sourceAdmission: validated });
        return sourceAdmission;
      },
      () => this.#broadcastLater(paneId),
    );
  }

  retain(open: ReadonlySet<PaneId>): void {
    this.broadcast.retain(open);
    for (const pane of this.#secret.keys()) if (!open.has(pane)) this.#secret.delete(pane);
  }

  isStarting(pane: TerminalController): boolean {
    return this.#startupTyped.get(pane) === false;
  }

  readyFor(pane: TerminalController): Promise<string | undefined> | undefined {
    return this.#ready.get(pane)?.promise;
  }
}
