// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// An in-memory guard for the e2e build and the unit tests. It keeps the rules
// of the backend that the view depends on: nothing is written to a host before
// the consent is recorded and only an install the user confirmed writes, an
// install is refused when what the user saw is not what would be installed, an
// upload whose checksum differs is removed and reported, a Windows host is
// unavailable with its reason, a noexec home found by an install is reported
// by every later status with no action, a file that fails its check at the
// helper's path is never replaced (status shows the command that removes it by
// hand and offers no install, and an install is refused before it writes), a
// host whose SFTP server lacks hardlink@openssh.com is unsupported with no
// install, a call is delivered once to each listener, a
// reply is refused for a call that ended, for another revision or for another
// run, a policy change withdraws every held call, and a closed channel does
// too and replays nothing.

import type { ErrorCode } from "./bindings.ts";
import {
  type ApprovalView,
  type CheckedLoginView,
  type GuardApprovalEventView,
  type GuardClient,
  type GuardHelperStatusView,
  type GuardInstallResultView,
  type GuardReplyView,
  type InstallOfferView,
  type InstallRequestView,
  approvalId,
} from "./guard.ts";
import { SessionCommandError } from "./sessions.ts";

/** Subscriptions at once, as the backend caps them. */
export const MAX_STREAMS = 8;
/** Calls held at once on one host, as the broker caps them. */
export const MAX_HELD = 16;

export const VERSION = "0.5.0";
export const SHA256 = "ab".repeat(32);
const HOME = "/home/dev";
/** An install step over SFTP, as the backend names it. */
const sftp = (action: string, when: string | null = null) =>
  ({ transport: "sftp", action, when }) as const;
/** An install step over SSH exec, as the backend names it. */
const exec = (action: string, when: string | null = null) =>
  ({ transport: "exec", action, when }) as const;
/** The system lookup the SFTP adapter runs before its first new file. */
export const OS_LOOKUP = `sh -c 'printf "%s\\n" "__TAUMINUS_OS_BEGIN__"; PATH=/usr/bin:/bin uname -s; rc=$?; printf "%s\\n" "__TAUMINUS_OS_END__"; exit "$rc"'`;

/** What a Windows host says: agents are unavailable on a guarded host, and why. */
export const WINDOWS_REASON =
  "Agents are unavailable on a guarded Windows host: the guard helper has no Windows build.";
/** What a host whose home folder runs nothing says, as the backend says it. */
export const NOEXEC_REASON =
  "Agents are unavailable on this guarded host: its home folder does not allow running programs (noexec). A sudo-free install has nowhere else to go.";
/** What a file that fails its check at the helper's path says. */
export const CHECK_FAILED_REASON =
  "The guard helper on this host fails its check: the file at its path is not the helper this app expects. Tauminus never replaces it. Remove it by hand, then check again.";
/** What a host whose SFTP server cannot publish by a link says. */
export const PUBLISH_UNSUPPORTED_REASON =
  "Agents are unavailable on this guarded host: its SFTP server does not support hardlink@openssh.com, which puts the helper in place without replacing a file. OpenSSH 5.7 and later support it.";
/** The helper's path on every fake host. */
export const HELPER_PATH = `${HOME}/.local/share/tauminus/guard/${VERSION}/tauminus-guard`;
/** The login a manual step names when the host sets no login. */
export const ENDPOINT = "dev@web.lan:22";

/** The backend's reason when it has no link to the host. */
export const NO_LINK_STATUS = "The host is not connected.";
/** What a host whose system has no helper build says. */
export const UNSUPPORTED_TARGET_REASON =
  "Agents are unavailable on this guarded host: the guard helper is not built for its system.";
/** What a host says when this app holds no helper for its system. */
export const NO_BUNDLED_HELPER_REASON =
  "This build of Tauminus does not include the guard helper for this host's system.";

/**
 * A login as the backend names it: reaching `endpoint` through the jump
 * hosts `via`. Its binding differs for another route, user or host, as the
 * backend's does.
 */
export function loginAt(endpoint: string, via: readonly string[] = []): CheckedLoginView {
  return { binding: [...via, endpoint].join(" > "), endpoint, via: [...via] };
}
/** What a host whose files could not be read says: nothing is known. */
export const UNCHECKED_REASON =
  "The guard helper on this host could not be checked. Tauminus tries again.";

function outcome(
  kind: string,
  message: string,
  installed = false,
): Promise<GuardInstallResultView> {
  return Promise.resolve({ installed, kind, message });
}

function failure(code: ErrorCode, message: string): SessionCommandError {
  return new SessionCommandError({ code, message });
}

/** The yes the backend records before the first byte reaches a host. */
export interface FakeConsent {
  readonly hostId: string;
  readonly version: string;
  readonly sha256: string;
  readonly account: string;
  readonly path: string;
}

interface HostState {
  windows: boolean;
  /** The home folder runs nothing; an install finds it out. */
  noExec: boolean;
  /** An install found the home noexec: every later status says so. */
  noExecMarked: boolean;
  /** A file is at the helper's path that fails its check. */
  checkFailed: boolean;
  /** The SFTP server has hardlink@openssh.com, which publishes the helper. */
  hardlink: boolean;
  /** The host's files cannot be read now. */
  unchecked: boolean;
  /**
   * The backend has no link to the host: a status says so and names no
   * login, as `Unavailable::NoLink` does.
   */
  noLink: boolean;
  /** The host's system has no helper build (`unsupported-target`). */
  unsupportedTarget: boolean;
  /** This app holds no helper for the host's system (`no-bundled-helper`). */
  noBundledHelper: boolean;
  /**
   * The login the host resolves to now: the one a status names, taken when
   * the status starts reading (`loginAt(ENDPOINT)` at first). `null` for a
   * host that resolves to none, whose status names no login.
   */
  login: CheckedLoginView | null;
  /** An older version is on the host. */
  older: string | null;
  installed: boolean;
  /** The host name to type, when the guard is on for the host. */
  confirmName: string | null;
  policyRevision: number;
  /** The broker's channel is live. */
  live: boolean;
  /** The channel run: a new number for each channel. */
  run: number;
  nextId: number;
  held: Map<string, ApprovalView>;
}

export class FakeGuard implements GuardClient {
  readonly #hosts = new Map<string, HostState>();
  readonly #pending = new Map<string, ApprovalView>();
  readonly #listeners = new Set<(event: GuardApprovalEventView) => void>();
  #runs = 0;
  #corrupt = false;
  #held: Promise<void> | undefined;
  #loginHeld: Promise<void> | undefined;
  /** The consent of every install, in order. */
  readonly consents: FakeConsent[] = [];
  /** The helper files written on hosts: the host id of each, in order. */
  readonly written: string[] = [];
  /** Every reply the backend accepted. */
  readonly answers: GuardReplyView[] = [];
  /** Whether `consents` had the install's record when its file was written. */
  readonly consentedBeforeWrite: boolean[] = [];
  /** How many times a host's current login was read. */
  loginReads = 0;
  /** Login lookups that answered. */
  loginAnswers = 0;

  reset(): void {
    this.#hosts.clear();
    this.#pending.clear();
    this.#listeners.clear();
    this.#runs = 0;
    this.#corrupt = false;
    this.consents.length = 0;
    this.written.length = 0;
    this.answers.length = 0;
    this.consentedBeforeWrite.length = 0;
    this.loginReads = 0;
    this.loginAnswers = 0;
  }

  #host(hostId: string): HostState {
    let state = this.#hosts.get(hostId);
    if (!state) {
      state = {
        windows: false,
        noExec: false,
        noExecMarked: false,
        checkFailed: false,
        hardlink: true,
        unchecked: false,
        noLink: false,
        unsupportedTarget: false,
        noBundledHelper: false,
        login: loginAt(ENDPOINT),
        older: null,
        installed: false,
        confirmName: null,
        policyRevision: 1,
        live: false,
        run: 0,
        nextId: 0,
        held: new Map(),
      };
      this.#hosts.set(hostId, state);
    }
    return state;
  }

  // -- controls of the test --

  /**
   * The host runs Windows, its home folder does not allow running programs, it
   * has an older helper or a file that fails its check at the helper's path,
   * its SFTP server lacks hardlink@openssh.com, its files cannot be read, it
   * asks for its typed name, or another desktop installed the helper.
   */
  setHost(
    hostId: string,
    patch: Partial<
      Pick<
        HostState,
        | "windows"
        | "noExec"
        | "older"
        | "confirmName"
        | "checkFailed"
        | "hardlink"
        | "unchecked"
        | "noLink"
        | "unsupportedTarget"
        | "noBundledHelper"
        | "installed"
        | "login"
      >
    >,
  ): void {
    Object.assign(this.#host(hostId), patch);
  }

  /**
   * Holds every status read until the returned function is called, as a slow
   * host does.
   */
  holdStatus(): () => void {
    let resolve: (() => void) | undefined;
    this.#held = new Promise<void>((done) => {
      resolve = done;
    });
    return () => {
      this.#held = undefined;
      resolve?.();
    };
  }

  /**
   * Holds every login lookup until the returned function is called. A held
   * lookup answers with the login the host has when it is released.
   */
  holdLogin(): () => void {
    let resolve: (() => void) | undefined;
    this.#loginHeld = new Promise<void>((done) => {
      resolve = done;
    });
    return () => {
      this.#loginHeld = undefined;
      resolve?.();
    };
  }

  /** The next upload reads back as another file. */
  corruptNextUpload(): void {
    this.#corrupt = true;
  }

  /** A broker starts a new channel on `hostId`, with the helper installed. */
  startBroker(hostId: string): void {
    const state = this.#host(hostId);
    if (!state.installed) throw new Error("no helper on this host");
    state.live = true;
    state.run = ++this.#runs;
    state.nextId = 0;
  }

  /** A call needs the user. Throws unless the broker is live: nothing is held without one. */
  hold(
    hostId: string,
    call: { agent: string; cwd: string; command: string; session?: string | null },
  ): ApprovalView {
    const state = this.#host(hostId);
    if (!state.live) throw new Error("the broker is not live: the call is denied");
    if (state.held.size >= MAX_HELD) throw new Error("16 calls already wait for the user");
    state.nextId += 1;
    const approval: ApprovalView = {
      hostId,
      run: String(state.run),
      id: String(state.nextId),
      revision: String(state.policyRevision),
      confirmRequired: state.confirmName !== null,
      agent: call.agent,
      session: call.session ?? null,
      cwd: call.cwd,
      command: call.command,
      findings: [{ rule: "recursive-delete", command: call.command }],
    };
    state.held.set(approval.id, approval);
    this.#emit({ kind: "request", approval });
    return approval;
  }

  /** The host's policy changed: every held call is denied, and the agent asks again. */
  changePolicy(hostId: string): void {
    const state = this.#host(hostId);
    state.policyRevision += 1;
    this.#withdrawAll(hostId, state, "policy changed, ask again");
  }

  /** The channel closed: every held call is denied, and nothing replays. */
  loseLink(hostId: string): void {
    const state = this.#host(hostId);
    state.live = false;
    this.#withdrawAll(hostId, state, "guard link lost");
    state.run = 0;
  }

  /** The backend dropped every subscription because the view fell behind. */
  dropListeners(): void {
    const listeners = [...this.#listeners];
    this.#listeners.clear();
    for (const listener of listeners) listener({ kind: "closed" });
  }

  /** A view subscribed again and the backend made room: the oldest is told. */
  evictOldest(): void {
    const [oldest] = this.#listeners;
    if (oldest) {
      this.#listeners.delete(oldest);
      oldest({ kind: "closed" });
    }
  }

  #withdrawAll(hostId: string, state: HostState, reason: string): void {
    for (const approval of state.held.values()) {
      this.#emit({ kind: "withdrawn", hostId, run: approval.run, id: approval.id, reason });
    }
    state.held.clear();
  }

  #emit(event: GuardApprovalEventView): void {
    if (event.kind === "request") this.#pending.set(approvalId(event.approval), event.approval);
    if (event.kind === "withdrawn") this.#pending.delete(approvalId(event));
    for (const listener of this.#listeners) listener(event);
  }

  // -- the client --

  #offer(state: HostState): InstallOfferView {
    const folder = `${HOME}/.local/share/tauminus/guard/${VERSION}`;
    const path = `${folder}/tauminus-guard`;
    const partial = `${folder}/tauminus-guard.partial-<16 random hex>`;
    // The order and the words of the backend's steps for one host.
    return {
      version: VERSION,
      sha256: SHA256,
      size: 2_000_000,
      account: "1000",
      path,
      steps: [
        sftp(`mkdir ${folder}, mode 0700`, "only if it is missing"),
        exec(
          `rm -f -- ${folder}/tauminus-guard.partial-<16 hex>`,
          "for each file an earlier install left whose name is exactly that, with 16 lower-case hex digits and nothing after them, at least 60 minutes old, a regular file of the account, never a link",
        ),
        exec(OS_LOOKUP),
        sftp(`create ${partial}, exclusive, mode 0600`),
        sftp(`write 2000000 bytes to ${partial}`),
        sftp(`chmod 0700 ${partial}, through its open handle`),
        sftp(`close ${partial}`),
        sftp(`read ${partial} back and compare its SHA-256 with sha256:${SHA256}`),
        exec(`${partial} version`),
        sftp(
          `hardlink@openssh.com ${partial} ${path}`,
          `only if nothing is at ${path}: the server refuses the link if anything is there by then, and the install stops and leaves it`,
        ),
        sftp(
          `remove ${partial}`,
          `right after the link, while ${partial} and ${path} still show the same file`,
        ),
        exec(`${path} version`),
        sftp(
          `remove ${partial}`,
          "only if the install stops after the file was created and the file is still there",
        ),
      ],
      lookups: [
        exec("uname -sm", "before this dialog, and again when the install starts"),
        exec("id -u", "before this dialog, and again when the install starts"),
        sftp(`lstat ${HOME} and each folder down to ${folder}, and ${path}`),
      ],
      confirmRequired: state.confirmName !== null,
      digest: `offer:${state.policyRevision}:${state.older ?? "-"}:${SHA256}`,
      update: state.older !== null,
    };
  }

  async helperStatus(hostId: string): Promise<GuardHelperStatusView> {
    // The backend resolves the login first and names it, even when the host
    // is retargeted while it reads.
    const state = this.#host(hostId);
    const login = state.login;
    await this.#held;
    // What stops the backend before it has a lease: its status names no
    // login, as `checked_status` gives it when `see` fails.
    const unseen: [string, string] | undefined = state.noLink
      ? ["no-link", NO_LINK_STATUS]
      : state.windows
        ? ["windows-host", WINDOWS_REASON]
        : state.unsupportedTarget
          ? ["unsupported-target", UNSUPPORTED_TARGET_REASON]
          : state.noBundledHelper
            ? ["no-bundled-helper", NO_BUNDLED_HELPER_REASON]
            : undefined;
    if (unseen) {
      const [code, reason] = unseen;
      return {
        hostId,
        broker: state.live ? { state: "live" } : { state: "none" },
        helper: { state: "unavailable", code, reason, action: null, offer: null, remove: null },
        login: null,
      };
    }
    return { ...(await this.#status(hostId, login)), login };
  }

  async helperLogin(hostId: string): Promise<CheckedLoginView | null> {
    this.loginReads += 1;
    await this.#loginHeld;
    this.loginAnswers += 1;
    return this.#host(hostId).login;
  }

  #status(
    hostId: string,
    login: CheckedLoginView | null,
  ): Promise<Omit<GuardHelperStatusView, "login">> {
    const state = this.#host(hostId);
    const broker = state.live ? ({ state: "live" } as const) : ({ state: "none" } as const);
    if (state.windows) {
      return Promise.resolve({
        hostId,
        broker,
        helper: {
          state: "unavailable",
          code: "windows-host",
          reason: WINDOWS_REASON,
          action: null,
          offer: null,
          remove: null,
        },
      });
    }
    const without = (code: string, reason: string): Promise<Omit<GuardHelperStatusView, "login">> =>
      Promise.resolve({
        hostId,
        broker,
        helper: { state: "unavailable", code, reason, action: null, offer: null, remove: null },
      });
    // The backend keeps the offer of a noexec home and names no action for it.
    if (state.noExecMarked) {
      return Promise.resolve({
        hostId,
        broker,
        helper: {
          state: "unavailable",
          code: "no-exec",
          reason: NOEXEC_REASON,
          action: null,
          offer: this.#offer(state),
          remove: null,
        },
      });
    }
    if (state.unchecked) return without("unchecked", UNCHECKED_REASON);
    if (state.installed) {
      return Promise.resolve({
        hostId,
        broker,
        helper: {
          state: "installed",
          version: VERSION,
          path: HELPER_PATH,
        },
      });
    }
    if (state.checkFailed) {
      return Promise.resolve({
        hostId,
        broker,
        helper: {
          state: "unavailable",
          code: "check-failed",
          reason: CHECK_FAILED_REASON,
          action: null,
          offer: null,
          remove: {
            target: login?.endpoint ?? ENDPOINT,
            via: login?.via ?? [],
            path: HELPER_PATH,
            command: `rm '${HELPER_PATH}'`,
          },
        },
      });
    }
    if (!state.hardlink) return without("publish-unsupported", PUBLISH_UNSUPPORTED_REASON);
    const older = state.older;
    return Promise.resolve({
      hostId,
      broker,
      helper: {
        state: "unavailable",
        code: older === null ? "not-installed" : "too-old",
        reason:
          older === null
            ? "The guard helper is not installed on this host. Install it to use agents here."
            : `This app needs guard helper ${VERSION}; the host has ${older}. Update the helper to use agents here.`,
        action: older === null ? "install" : "update",
        offer: this.#offer(state),
        remove: null,
      },
    });
  }

  installHelper(request: InstallRequestView): Promise<GuardInstallResultView> {
    const state = this.#host(request.hostId);
    if (state.windows) return outcome("rejected", WINDOWS_REASON);
    // A file at the helper's path refuses the install before anything else,
    // a working helper another desktop put there included.
    if (state.checkFailed || state.installed) {
      return outcome(
        "rejected",
        "A file is at the helper's path, and it was left as it is. Check the helper again to see how to remove it.",
      );
    }
    const offer = this.#offer(state);
    if (request.digest !== offer.digest) {
      return outcome("rejected", "What you confirmed no longer matches. Review the install again.");
    }
    if (state.confirmName !== null && request.confirmName !== state.confirmName) {
      return outcome("rejected", "The host name you typed does not match.");
    }
    // The consent is recorded before the first byte is written.
    this.consents.push({
      hostId: request.hostId,
      version: offer.version,
      sha256: offer.sha256,
      account: offer.account,
      path: offer.path,
    });
    this.consentedBeforeWrite.push(this.consents.length > 0);
    if (this.#corrupt) {
      // Written, read back as another file, removed.
      this.#corrupt = false;
      return outcome(
        "corrupted",
        "The upload was corrupted: the file on the host differs from the helper in this app. It was removed.",
      );
    }
    if (state.noExec) {
      state.noExecMarked = true;
      return outcome("noExec", NOEXEC_REASON);
    }
    // Written, verified and run, then the link is refused: the partial goes.
    if (!state.hardlink) {
      return outcome(
        "publishUnsupported",
        "The helper could not be put in place: the SFTP server of this host does not support hardlink@openssh.com, which puts the helper in place without replacing a file. OpenSSH 5.7 and later support it. The partial file was removed.",
      );
    }
    this.written.push(request.hostId);
    state.installed = true;
    state.older = null;
    return outcome("installed", `Guard helper ${VERSION} is installed.`, true);
  }

  reply(reply: GuardReplyView): Promise<void> {
    const state = this.#host(reply.hostId);
    const approval = state.held.get(reply.id);
    if (!state.live || String(state.run) !== reply.run || !approval) {
      return Promise.reject(
        failure("not_found", "That call has ended. The agent has to ask again."),
      );
    }
    if (approval.revision !== reply.revision) {
      return Promise.reject(
        failure("not_allowed", "The policy changed. The agent has to ask again."),
      );
    }
    // An Allow where the host asks for its name carries the name; a Deny never.
    if (
      reply.decision === "allow" &&
      state.confirmName !== null &&
      reply.confirmName !== state.confirmName
    ) {
      return Promise.reject(
        failure("needs_confirmation", "Type the host name to allow this call."),
      );
    }
    state.held.delete(reply.id);
    this.answers.push(reply);
    // The other windows' dialogs close.
    this.#emit({
      kind: "withdrawn",
      hostId: reply.hostId,
      run: reply.run,
      id: reply.id,
      reason: "answered",
    });
    return Promise.resolve();
  }

  approvals(onEvent: (event: GuardApprovalEventView) => void): Promise<() => void> {
    // At the limit the oldest makes room: a reload replaces its old viewer.
    while (this.#listeners.size >= MAX_STREAMS) this.evictOldest();
    for (const approval of this.#pending.values()) onEvent({ kind: "request", approval });
    this.#listeners.add(onEvent);
    return Promise.resolve(() => {
      this.#listeners.delete(onEvent);
    });
  }
}

export const fakeGuard = new FakeGuard();

declare global {
  var tauminusFakeGuard:
    | Pick<FakeGuard, "setHost" | "startBroker" | "hold" | "changePolicy" | "answers">
    | undefined;
}
