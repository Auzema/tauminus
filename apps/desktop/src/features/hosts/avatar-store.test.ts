// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { ProjectForge } from "@/ipc/index.ts";

import { AVATAR_REQUESTS, AvatarStore, RECHECK_MS, RETRY_MS } from "./avatar-store.ts";

const settle = () => new Promise((r) => setTimeout(r, 0));

/** A client whose answers the test releases one by one, in order. */
function held() {
  const forges: string[] = [];
  const owners: string[] = [];
  const pendingForges: Array<(view: ProjectForge) => void> = [];
  const pendingImages: Array<(image: string | null) => void> = [];
  const client = {
    forge: (id: string) =>
      new Promise<ProjectForge>((resolve) => {
        forges.push(id);
        pendingForges.push(resolve);
      }),
    ownerAvatar: (owner: string) =>
      new Promise<string | null>((resolve) => {
        owners.push(owner);
        pendingImages.push(resolve);
      }),
  };
  const forge = async (view: ProjectForge) => {
    pendingForges.shift()?.(view);
    await settle();
  };
  const image = async (value: string | null) => {
    pendingImages.shift()?.(value);
    await settle();
  };
  return { client, forges, owners, pendingImages, forge, image };
}

/** A clock the test moves. */
function clock() {
  let now = 1_000;
  return {
    now: () => now,
    advance: (ms: number) => {
      now += ms;
    },
  };
}

const OCTO: ProjectForge = { forge: "github", owner: "octo" };
const PNG = "data:image/png;base64,AA==";

describe("AvatarStore", () => {
  it("asks once per project and folder, and once per owner", async () => {
    const { client, forges, owners, forge, image } = held();
    const store = new AvatarStore(client);
    store.setEnabled(true);
    store.request("a", "/srv/a");
    store.request("a", "/srv/a");
    store.request("b", "/srv/b");
    expect(forges).toEqual(["a", "b"]);
    expect(store.snapshot("a", "/srv/a").forge).toBeUndefined();
    await forge(OCTO);
    await forge(OCTO);
    // Two projects of one owner: one image request.
    expect(owners).toEqual(["octo"]);
    expect(store.snapshot("a", "/srv/a")).toEqual({ enabled: true, forge: OCTO, image: undefined });
    await image(PNG);
    expect(store.snapshot("a", "/srv/a").image).toBe(PNG);
    expect(store.snapshot("b", "/srv/b").image).toBe(PNG);
    // The same object while nothing changed, as useSyncExternalStore needs.
    expect(store.snapshot("a", "/srv/a")).toBe(store.snapshot("a", "/srv/a"));
    store.request("a", "/srv/a");
    expect(forges).toEqual(["a", "b"]);
    expect(owners).toEqual(["octo"]);
    // Another folder may have another remote.
    store.request("a", "/srv/c");
    expect(forges).toEqual(["a", "b", "a"]);
  });

  it("runs at most four forge requests at once and queues the rest", async () => {
    const { client, forges, forge } = held();
    const store = new AvatarStore(client);
    for (let i = 0; i < 10; i += 1) store.request(`p${i}`, "/");
    expect(forges).toHaveLength(AVATAR_REQUESTS);
    await forge({ forge: null, owner: null });
    expect(forges).toHaveLength(AVATAR_REQUESTS + 1);
    for (let i = 0; i < 9; i += 1) {
      // oxlint-disable-next-line no-await-in-loop -- each release frees one slot in turn
      await forge({ forge: null, owner: null });
    }
    expect(forges).toHaveLength(10);
  });

  it("does not hold a forge answer behind slow images", async () => {
    const { client, forges, owners, forge } = held();
    const store = new AvatarStore(client);
    store.setEnabled(true);
    for (let i = 0; i < 6; i += 1) store.request(`p${i}`, "/");
    for (let i = 0; i < 4; i += 1) {
      // oxlint-disable-next-line no-await-in-loop -- each answer starts one image
      await forge({ forge: "github", owner: `o${i}` });
    }
    // Four images hang; the remaining forges are still asked and answered.
    expect(owners).toEqual(["o0", "o1", "o2", "o3"]);
    expect(forges).toHaveLength(6);
    await forge({ forge: "gitlab", owner: null });
    expect(store.snapshot("p4", "/").forge).toEqual({ forge: "gitlab", owner: null });
  });

  it("asks for no image while the setting is off or not read yet", async () => {
    const { client, owners, forge } = held();
    const store = new AvatarStore(client);
    store.request("a", "/");
    await forge(OCTO);
    expect(store.snapshot("a", "/").enabled).toBeUndefined();
    store.setEnabled(false);
    store.request("a", "/");
    expect(owners).toEqual([]);
    store.setEnabled(true);
    store.request("a", "/");
    expect(owners).toEqual(["octo"]);
  });

  it("drops an image that arrives after the setting changed", async () => {
    const { client, owners, forge, image } = held();
    const store = new AvatarStore(client);
    store.setEnabled(true);
    store.request("a", "/");
    await forge(OCTO);
    expect(owners).toEqual(["octo"]);
    store.setEnabled(false);
    await image(PNG);
    expect(store.snapshot("a", "/").image).toBeUndefined();
  });

  it("asks again after the answer went stale", async () => {
    const { client, forges, owners, forge, image } = held();
    const time = clock();
    const store = new AvatarStore(client, time.now);
    store.setEnabled(true);
    store.request("a", "/");
    await forge(OCTO);
    await image(null);
    // A failed image is asked again after a minute, not before.
    time.advance(RETRY_MS - 1);
    store.request("a", "/");
    expect(owners).toEqual(["octo"]);
    time.advance(1);
    store.request("a", "/");
    expect(owners).toEqual(["octo", "octo"]);
    // The old answer stays shown while the new one is asked.
    expect(store.snapshot("a", "/").image).toBeNull();
    await image(PNG);
    expect(store.snapshot("a", "/").image).toBe(PNG);
    // A found forge is asked again an hour after its answer, not before.
    time.advance(RECHECK_MS - RETRY_MS - 1);
    store.request("a", "/");
    expect(forges).toEqual(["a"]);
    time.advance(1);
    store.request("a", "/");
    expect(forges).toEqual(["a", "a"]);
  });

  it("asks a forge that found nothing again after a minute", async () => {
    const { client, forges, forge } = held();
    const time = clock();
    const store = new AvatarStore(client, time.now);
    store.request("a", "/");
    await forge({ forge: null, owner: null });
    time.advance(RETRY_MS);
    store.request("a", "/");
    expect(forges).toEqual(["a", "a"]);
  });

  it("treats a failed command as nothing found", async () => {
    const store = new AvatarStore({
      forge: () => Promise.reject(new Error("host not connected")),
      ownerAvatar: () => Promise.reject(new Error("unreachable")),
    });
    store.setEnabled(true);
    store.request("a", "/");
    await new Promise((r) => setTimeout(r, 0));
    expect(store.snapshot("a", "/").forge).toEqual({ forge: null, owner: null });
  });

  it("asks nothing without a client", () => {
    const store = new AvatarStore();
    store.setEnabled(true);
    store.request("a", "/");
    expect(store.snapshot("a", "/")).toEqual({
      enabled: true,
      forge: undefined,
      image: undefined,
    });
  });
});
