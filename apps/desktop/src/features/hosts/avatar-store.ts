// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What each project row shows as its icon. The backend reads the forge of
// the project's `origin` remote (`forge`), and fetches and caches a GitHub
// owner's avatar (`ownerAvatar`); this store asks each once and shares the
// answers: a forge per project and folder, an image per owner, so ten
// projects of one owner hold one image and wait on one request.
//
// Two queues of at most 4 requests each keep a host with hundreds of
// projects from sending a burst, and a slow image never holds up a forge
// mark. A lookup is one map probe, O(1). The maps hold one entry per
// project asked for (at most 2 000) and one per owner.
//
// An answer is asked again when a row asks after it went stale: an
// unknown forge (a host not connected) or a missing image after 1 minute,
// anything else after 1 hour. An unknown answer never replaces a known
// one, so a host that drops off keeps its rows' marks. A host that answers
// replaces it, so a remote moved off GitHub drops the owner and its image.
// The backend keeps its own cache, so a repeat costs a lookup there, not a
// fetch.

import type { ProjectForge, ProjectsClient } from "@/ipc/index.ts";

/** Requests in flight at once, per queue. */
export const AVATAR_REQUESTS = 4;
/** When an answer that told nothing is asked again. */
export const RETRY_MS = 60_000;
/** When any other answer is asked again. */
export const RECHECK_MS = 3_600_000;

/** What a row knows. `undefined` while it is asked or not known yet. */
export interface AvatarSnapshot {
  /** Show repository avatars; `undefined` until the settings are read. */
  readonly enabled: boolean | undefined;
  readonly forge: ProjectForge | undefined;
  /** The owner's avatar as a `data:` URL, or `null` for none. */
  readonly image: string | null | undefined;
}

type Client = Pick<ProjectsClient, "forge" | "ownerAvatar">;

interface Answer<T> {
  value: T | undefined;
  at: number;
  asking: boolean;
}

/** A failed request: the forge is unknown, as from a host not connected. */
const UNKNOWN_FORGE: ProjectForge = { forge: null, owner: null, reachable: false };

/** At most `AVATAR_REQUESTS` jobs at once, the rest in order. */
class Queue {
  #waiting: Array<() => Promise<void>> = [];
  #running = 0;

  push(job: () => Promise<void>): void {
    this.#waiting.push(job);
    this.#pump();
  }

  #pump(): void {
    while (this.#running < AVATAR_REQUESTS) {
      const job = this.#waiting.shift();
      if (job === undefined) return;
      this.#running += 1;
      void job().finally(() => {
        this.#running -= 1;
        this.#pump();
      });
    }
  }
}

/**
 * Records an answer. An unknown one (a host not connected, a failed fetch)
 * never replaces a known one: the row keeps its mark or image, and it is
 * asked again sooner.
 */
function settle<T>(answer: Answer<T>, value: T, unknown: (v: T) => boolean, now: number): void {
  const known = answer.value;
  answer.asking = false;
  if (unknown(value) && known !== undefined && !unknown(known)) {
    // Due again after RETRY_MS, as an unknown answer would be.
    answer.at = now - RECHECK_MS + RETRY_MS;
    return;
  }
  answer.value = value;
  answer.at = now;
}

/** The host was not asked; a reachable `forge: null` is a real answer. */
const unknownForge = (view: ProjectForge) => !view.reachable;
const noImage = (image: string | null) => image === null;

/** A path holds no NUL, so the pair cannot collide. */
function keyOf(id: string, path: string): string {
  return `${id}\u0000${path}`;
}

export class AvatarStore {
  readonly #client: Client | undefined;
  readonly #now: () => number;
  readonly #listeners = new Set<() => void>();
  readonly #forges = new Map<string, Answer<ProjectForge>>();
  readonly #images = new Map<string, Answer<string | null>>();
  readonly #snapshots = new Map<string, AvatarSnapshot>();
  readonly #forgeQueue = new Queue();
  readonly #imageQueue = new Queue();
  #enabled: boolean | undefined;
  /** Images from before the setting last changed are dropped. */
  #generation = 0;

  constructor(client?: Client, now: () => number = Date.now) {
    this.#client = client;
    this.#now = now;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  /** A stable object per project and answer, for `useSyncExternalStore`. */
  snapshot(id: string, path: string): AvatarSnapshot {
    const key = keyOf(id, path);
    const forge = this.#forges.get(key)?.value;
    const owner = forge?.owner;
    const image = owner ? this.#images.get(owner)?.value : undefined;
    const known = this.#snapshots.get(key);
    if (
      known &&
      known.enabled === this.#enabled &&
      known.forge === forge &&
      known.image === image
    ) {
      return known;
    }
    const next = { enabled: this.#enabled, forge, image };
    this.#snapshots.set(key, next);
    return next;
  }

  /**
   * Asks for what the row lacks or holds stale: the forge, then, with the
   * setting on, the owner's image. Cheap to call on every render.
   */
  request(id: string, path: string): void {
    const client = this.#client;
    if (!client) return;
    const key = keyOf(id, path);
    const forge = this.#forges.get(key);
    if (this.#due(forge, unknownForge)) {
      const answer: Answer<ProjectForge> = forge ?? { value: undefined, at: 0, asking: true };
      answer.asking = true;
      this.#forges.set(key, answer);
      this.#forgeQueue.push(async () => {
        const value = await client.forge(id).catch(() => UNKNOWN_FORGE);
        settle(answer, value, unknownForge, this.#now());
        this.#notify();
        const owner = answer.value?.owner;
        if (owner) this.#askImage(owner);
      });
      return;
    }
    const owner = forge?.value?.owner;
    if (owner) this.#askImage(owner);
  }

  /** Show repository avatars was read or changed: images are asked again. */
  setEnabled(enabled: boolean): void {
    if (enabled === this.#enabled) return;
    this.#enabled = enabled;
    this.#generation += 1;
    this.#images.clear();
    this.#notify();
  }

  #askImage(owner: string): void {
    const client = this.#client;
    if (!client || this.#enabled !== true) return;
    const known = this.#images.get(owner);
    if (!this.#due(known, noImage)) return;
    const answer: Answer<string | null> = known ?? { value: undefined, at: 0, asking: true };
    answer.asking = true;
    this.#images.set(owner, answer);
    const generation = this.#generation;
    this.#imageQueue.push(async () => {
      // Queued before the setting changed: the answer was dropped already.
      if (generation !== this.#generation) return;
      const value = await client.ownerAvatar(owner).catch(() => null);
      if (generation !== this.#generation) return;
      settle(answer, value, noImage, this.#now());
      this.#notify();
    });
  }

  /** Not asked yet, or answered long enough ago; never while it is asked. */
  #due<T>(answer: Answer<T> | undefined, unknown: (value: T) => boolean): boolean {
    if (answer === undefined) return true;
    if (answer.asking || answer.value === undefined) return false;
    const age = this.#now() - answer.at;
    return age >= (unknown(answer.value) ? RETRY_MS : RECHECK_MS);
  }

  #notify(): void {
    for (const listener of this.#listeners) listener();
  }
}
