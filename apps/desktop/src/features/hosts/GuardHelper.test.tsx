// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { describe, expect, it } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import {
  CHECK_FAILED_REASON,
  ENDPOINT,
  FakeGuard,
  loginAt,
  NO_BUNDLED_HELPER_REASON,
  NOEXEC_REASON,
  OS_LOOKUP,
  PUBLISH_UNSUPPORTED_REASON,
  SHA256,
  UNCHECKED_REASON,
  UNSUPPORTED_TARGET_REASON,
  VERSION,
  WINDOWS_REASON,
} from "@/ipc/fake-guard.ts";
import type { GuardHelperStatusView } from "@/ipc/index.ts";

import {
  CHECKING_LOGIN,
  GuardHelperSection,
  HostGuardHelperDialog,
  type LoginWatch,
  ManualStep,
  NO_LINK_REASON,
  RETARGETED_REASON,
  UNBOUND_REASON,
  helperAction,
  helperSize,
} from "./GuardHelper.tsx";

const HOST = "web-id";

/** A connected link, as the views observe it under `key`. */
function up(key = "up"): LoginWatch {
  return { key, connected: true };
}

/** Lets an answer that arrived render. */
function settle(): Promise<void> {
  return new Promise((done) => setTimeout(done, 50));
}

/** The link while it reconnects. */
const DOWN: LoginWatch = { key: "down", connected: false };
const HELPER_DIR = `/home/dev/.local/share/tauminus/guard/${VERSION}`;
const PATH = `${HELPER_DIR}/tauminus`;

async function section(guard: FakeGuard, label = "web") {
  const view = await render(
    <GuardHelperSection
      client={() => Promise.resolve(guard)}
      hostId={HOST}
      label={label}
      watch={up()}
    />,
  );
  return { view, part: view.getByRole("region", { name: "Guard helper" }) };
}

async function helper(guard: FakeGuard) {
  return (await guard.helperStatus(HOST)).helper;
}

describe("GuardHelperSection", () => {
  it("installs a missing helper from the offer it shows and then shows it installed", async () => {
    const guard = new FakeGuard();
    const { view, part } = await section(guard);
    await expect.element(part).toMatchTextContent("The guard helper is not installed");
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    // The offer: host, account, path, version, size, digest and the steps.
    const facts = dialog.getByRole("definition");
    await expect.element(facts.nth(0)).toMatchTextContent("web");
    await expect.element(facts.nth(1)).toMatchTextContent("1000");
    await expect.element(facts.nth(2)).toMatchTextContent(PATH);
    await expect.element(facts.nth(3)).toMatchTextContent(VERSION);
    await expect.element(facts.nth(4)).toMatchTextContent(helperSize(2_000_000));
    await expect.element(facts.nth(5)).toMatchTextContent(SHA256);
    expect(dialog.getByRole("textbox").elements()).toHaveLength(0);
    expect(guard.written).toEqual([]);
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog).toMatchTextContent(`Guard helper ${VERSION} is installed.`);
    expect(guard.written).toEqual([HOST]);
    expect(guard.consents.map((consent) => consent.path)).toEqual([PATH]);
    await dialog.getByRole("button", { name: "Done" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    await expect.element(part).toMatchTextContent(`Version ${VERSION} is installed at ${PATH}.`);
    expect(part.getByRole("button").elements()).toHaveLength(0);
  });

  it("lists the backend's steps in order with their transport and their case", async () => {
    const guard = new FakeGuard();
    const state = await helper(guard);
    const steps = state.state === "unavailable" ? (state.offer?.steps ?? []) : [];
    expect(steps.length).toBeGreaterThan(0);
    const { view, part } = await section(guard);
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    const list = dialog.getByRole("list", { name: "Steps" });
    const items = list.getByRole("listitem");
    await expect.element(items.nth(steps.length - 1)).toBeInTheDocument();
    expect(items.elements()).toHaveLength(steps.length);
    // Each item is the offer's step at the same place: its transport, its
    // action and, for a step that runs only in some case, that case.
    for (const [index, step] of steps.entries()) {
      const text = items.nth(index).element().textContent ?? "";
      expect(text).toBe(
        `${step.transport === "sftp" ? "SFTP" : "SSH exec"} ${step.action}${step.when ?? ""}`,
      );
    }
    const texts = items.elements().map((item) => item.textContent ?? "");
    const partial = `${HELPER_DIR}/tauminus-guard.partial-<16 random hex>`;
    // The SSH exec lines: the conditional removal of an earlier partial, the
    // adapter's system lookup, the run of the partial before the link and the
    // run of the published file after it. Only one removal is listed, and no
    // step renames onto the helper's path.
    const rm = texts.findIndex((text) => text.startsWith("SSH exec rm -f -- "));
    expect(texts[rm]).toContain("an earlier install left");
    expect(texts.filter((text) => text.startsWith("SSH exec rm "))).toHaveLength(1);
    expect(texts.some((text) => text.includes("rename"))).toBe(false);
    const lookup = texts.indexOf(`SSH exec ${OS_LOOKUP}`);
    const create = texts.findIndex((text) => text.startsWith("SFTP create "));
    const first = texts.indexOf(`SSH exec ${partial} version`);
    // The publish is a link the server refuses while anything is at the path.
    const link = texts.findIndex((text) =>
      text.startsWith(`SFTP hardlink@openssh.com ${partial} ${PATH}`),
    );
    expect(texts[link + 1]?.startsWith(`SFTP remove ${partial}right after the link`)).toBe(true);
    const last = texts.indexOf(`SSH exec ${PATH} version`);
    expect([rm, lookup, create, first, link, last].every((at) => at >= 0)).toBe(true);
    expect(rm < lookup && lookup < create && create < first).toBe(true);
    expect(first < link && link < last).toBe(true);
    // The read-only lookups are listed apart, and said to be a summary.
    await expect.element(dialog).toMatchTextContent("These lookups change nothing");
    const lookups = dialog.getByRole("list", { name: "Read-only lookups" }).getByRole("listitem");
    await expect.element(lookups.nth(0)).toMatchTextContent("SSH exec uname -sm");
    await expect.element(dialog).not.toMatchTextContent("No shell command");
  });

  it("asks for the typed host name when the offer needs it and sends it", async () => {
    const guard = new FakeGuard();
    guard.setHost(HOST, { confirmName: "prod-web" });
    const { view, part } = await section(guard, "prod-web");
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on prod-web" });
    const confirm = dialog.getByRole("button", { name: "Install helper" });
    await expect.element(confirm).toHaveAttribute("aria-disabled", "true");
    await confirm.click({ force: true });
    const field = dialog.getByLabelText("Type prod-web to confirm");
    await userEvent.fill(field, "prod-we");
    await expect.element(confirm).toHaveAttribute("aria-disabled", "true");
    expect(guard.consents).toEqual([]);
    await userEvent.fill(field, "prod-web");
    await expect.element(confirm).not.toHaveAttribute("aria-disabled");
    await confirm.click();
    // The fake refuses an install whose typed name is not the host's.
    await expect.element(dialog).toMatchTextContent(`Guard helper ${VERSION} is installed.`);
    expect(guard.written).toEqual([HOST]);
  });

  it("updates an older helper", async () => {
    const guard = new FakeGuard();
    guard.setHost(HOST, { older: "0.0.1" });
    const { view, part } = await section(guard);
    await expect.element(part).toMatchTextContent("the host has 0.0.1");
    expect(part.getByRole("button", { name: "Install helper" }).elements()).toHaveLength(0);
    await part.getByRole("button", { name: "Update helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Update guard helper on web" });
    await dialog.getByRole("button", { name: "Update helper" }).click();
    await expect.element(dialog).toMatchTextContent(`Guard helper ${VERSION} is installed.`);
    await dialog.getByRole("button", { name: "Done" }).click();
    await expect.element(part).toMatchTextContent(`Version ${VERSION} is installed`);
  });

  it("shows the manual step and no install for a file that fails its check", async () => {
    const guard = new FakeGuard();
    guard.setHost(HOST, { checkFailed: true });
    const { view, part } = await section(guard);
    await expect.element(part).toMatchTextContent(CHECK_FAILED_REASON);
    const manual = part.getByRole("group", { name: "Remove the file by hand" });
    await expect.element(manual).toMatchTextContent(PATH);
    // It names the login the step applies to.
    await expect.element(manual).toMatchTextContent(ENDPOINT);
    await expect.element(manual.getByLabelText("Command")).toHaveTextContent(`rm '${PATH}'`);
    await expect.element(manual).toMatchTextContent("Stop the agents on this host first");
    // No action installs, replaces or repairs: Check again and Copy only.
    const names = part
      .getByRole("button")
      .elements()
      .map((button) => button.textContent);
    expect(names).toEqual(["Copy", "Check again"]);
    expect(guard.consents).toEqual([]);
    // The user removed the file; Check again offers the ordinary install.
    guard.setHost(HOST, { checkFailed: false });
    await part.getByRole("button", { name: "Check again" }).click();
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog).toMatchTextContent(`Guard helper ${VERSION} is installed.`);
  });

  it("reads the status again under a new login and shows nothing of the old one meanwhile", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    // Host A's file fails its check; A's status is read.
    guard.setHost(HOST, {
      checkFailed: true,
      login: loginAt("dev@10.0.0.5:22", ["jump@a.lan:22"]),
    });
    const view = await render(
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={up("1")} />,
    );
    const part = view.getByRole("region", { name: "Guard helper" });
    const manual = part.getByRole("group", { name: "Remove the file by hand" });
    await expect.element(manual).toMatchTextContent("dev@10.0.0.5:22");
    await expect.element(manual).toMatchTextContent("Throughjump@a.lan:22");
    // The host now goes through bastion B to the same address, where the
    // helper works; B's status is slow. A's step goes once the new login is
    // read, and B's status is read without a click.
    const release = guard.holdStatus();
    guard.setHost(HOST, {
      checkFailed: false,
      installed: true,
      login: loginAt("dev@10.0.0.5:22", ["jump@b.lan:22"]),
    });
    await view.rerender(
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={up("2")} />,
    );
    await expect.poll(() => guard.loginAnswers).toBe(2);
    await expect.element(part).toMatchTextContent(CHECKING_LOGIN);
    expect(manual.elements()).toEqual([]);
    expect(part.getByText("rm ").elements()).toEqual([]);
    release();
    await expect.element(part).toMatchTextContent(`Version ${VERSION} is installed`);
    expect(manual.elements()).toEqual([]);
  });

  it("drops the advice of a status read under a login that is not the host's current one", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    guard.setHost(HOST, { checkFailed: true, login: loginAt("dev@a.lan:22") });
    const view = await render(
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={up()} />,
    );
    const part = view.getByRole("region", { name: "Guard helper" });
    const manual = part.getByRole("group", { name: "Remove the file by hand" });
    await expect.element(manual).toMatchTextContent("dev@a.lan:22");
    // The backend resolves the host to B before the view saw any change:
    // Check again reads B's status under A's login.
    guard.setHost(HOST, { login: loginAt("dev@b.lan:22") });
    await part.getByRole("button", { name: "Check again" }).click();
    await expect.element(part).toMatchTextContent(RETARGETED_REASON);
    expect(manual.elements()).toEqual([]);
  });

  it("drops a status whose login changed while it was read", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    guard.setHost(HOST, { checkFailed: true, login: loginAt("dev@a.lan:22") });
    const release = guard.holdStatus();
    const view = await render(
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={up("1")} />,
    );
    // The status started under A; the host resolves to B before it ends.
    guard.setHost(HOST, { login: loginAt("dev@b.lan:22") });
    await view.rerender(
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={up("2")} />,
    );
    await expect.poll(() => guard.loginAnswers).toBe(2);
    release();
    // A's status arrives late and is dropped; B's, read under B's login, shows.
    const manual = view.getByRole("group", { name: "Remove the file by hand" });
    await expect.element(manual).toMatchTextContent("dev@b.lan:22");
    expect(manual.getByText("dev@a.lan:22").elements()).toEqual([]);
  });

  it("keeps the offer for a vault identity's user, which the host list does not name", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    // The list says ops; the identity edited to deploy logs in as deploy,
    // which has no helper. The backend's login is deploy's.
    guard.setHost(HOST, { login: loginAt("deploy@web.lan:22") });
    const view = await render(
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={up("ops")} />,
    );
    const part = view.getByRole("region", { name: "Guard helper" });
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog).toMatchTextContent(`Guard helper ${VERSION} is installed.`);
  });

  it("says a host whose link is down is not connected, with no removal step", async () => {
    const guard = new FakeGuard();
    guard.setHost(HOST, { checkFailed: true });
    const view = await render(
      <GuardHelperSection
        client={() => Promise.resolve(guard)}
        hostId={HOST}
        label="web"
        watch={DOWN}
      />,
    );
    const part = view.getByRole("region", { name: "Guard helper" });
    await expect.element(part).toMatchTextContent(NO_LINK_REASON);
    await expect.poll(() => guard.loginAnswers).toBe(1);
    await settle();
    expect(part.getByText(CHECKING_LOGIN).elements()).toEqual([]);
    expect(part.getByRole("group", { name: "Remove the file by hand" }).elements()).toEqual([]);
    expect(part.getByRole("button").elements()).toEqual([]);
  });

  it("says in the launcher's dialog that a host whose link is down is not connected", async () => {
    const guard = new FakeGuard();
    guard.setHost(HOST, { checkFailed: true });
    const view = await render(
      <HostGuardHelperDialog
        client={() => Promise.resolve(guard)}
        hostId={HOST}
        label="web"
        watch={DOWN}
        onClose={() => {}}
      />,
    );
    const shown = view.getByRole("dialog", { name: "Guard helper on web" });
    await expect.element(shown).toMatchTextContent(NO_LINK_REASON);
    await expect.poll(() => guard.loginAnswers).toBe(1);
    await settle();
    expect(shown.getByText(CHECKING_LOGIN).elements()).toEqual([]);
    expect(shown.getByRole("group", { name: "Remove the file by hand" }).elements()).toEqual([]);
    expect(shown.getByRole("button", { name: "Copy" }).elements()).toEqual([]);
  });

  it("shows no removal step while the login after a reconnect is looked up", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    const at = (watch: LoginWatch) => (
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={watch} />
    );
    // A's file fails its check: its removal step shows with Copy.
    guard.setHost(HOST, {
      checkFailed: true,
      login: loginAt("dev@10.0.0.5:22", ["jump@a.lan:22"]),
    });
    const view = await render(at(up()));
    const part = view.getByRole("region", { name: "Guard helper" });
    const manual = part.getByRole("group", { name: "Remove the file by hand" });
    await expect.element(manual.getByRole("button", { name: "Copy" })).toBeVisible();
    // The link drops while the host still resolves to A: no step shows.
    await view.rerender(at(DOWN));
    await expect.element(part).toMatchTextContent(NO_LINK_REASON);
    expect(manual.elements()).toEqual([]);
    await expect.poll(() => guard.loginAnswers).toBe(2);
    await settle();
    expect(manual.elements()).toEqual([]);
    // The host now goes through bastion B, where the helper works, and the
    // link comes back as it was. B's lookup is slow: nothing of A shows.
    const release = guard.holdLogin();
    guard.setHost(HOST, {
      checkFailed: false,
      installed: true,
      login: loginAt("dev@10.0.0.5:22", ["jump@b.lan:22"]),
    });
    await view.rerender(at(up()));
    await expect.poll(() => guard.loginReads).toBe(3);
    await expect.element(part).toMatchTextContent(CHECKING_LOGIN);
    expect(manual.elements()).toEqual([]);
    expect(part.getByRole("button", { name: "Copy" }).elements()).toEqual([]);
    release();
    await expect.element(part).toMatchTextContent(`Version ${VERSION} is installed`);
    expect(manual.elements()).toEqual([]);
  });

  it("shows the removal step again once the login after a reconnect is read and is the status's", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    const at = (watch: LoginWatch) => (
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={watch} />
    );
    guard.setHost(HOST, { checkFailed: true, login: loginAt("dev@a.lan:22") });
    const view = await render(at(up()));
    const part = view.getByRole("region", { name: "Guard helper" });
    const manual = part.getByRole("group", { name: "Remove the file by hand" });
    await expect.element(manual).toMatchTextContent("dev@a.lan:22");
    await view.rerender(at(DOWN));
    await expect.poll(() => guard.loginReads).toBe(2);
    const release = guard.holdLogin();
    await view.rerender(at(up()));
    await expect.poll(() => guard.loginReads).toBe(3);
    expect(manual.elements()).toEqual([]);
    release();
    await expect.element(manual.getByRole("button", { name: "Copy" })).toBeVisible();
    await expect.element(manual).toMatchTextContent("dev@a.lan:22");
  });

  it("shows no removal step in the launcher's dialog while the login after a reconnect is looked up", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    const at = (watch: LoginWatch) => (
      <HostGuardHelperDialog
        client={client}
        hostId={HOST}
        label="web"
        watch={watch}
        onClose={() => {}}
      />
    );
    guard.setHost(HOST, {
      checkFailed: true,
      login: loginAt("dev@10.0.0.5:22", ["jump@a.lan:22"]),
    });
    const view = await render(at(up()));
    const shown = view.getByRole("dialog", { name: "Guard helper on web" });
    const manual = shown.getByRole("group", { name: "Remove the file by hand" });
    await expect.element(manual.getByRole("button", { name: "Copy" })).toBeVisible();
    await view.rerender(at(DOWN));
    await expect.element(shown).toMatchTextContent(NO_LINK_REASON);
    expect(manual.elements()).toEqual([]);
    await expect.poll(() => guard.loginAnswers).toBe(2);
    await settle();
    expect(manual.elements()).toEqual([]);
    // Through bastion B the same address is another server whose file also
    // fails its check. B's lookup is slow.
    const release = guard.holdLogin();
    guard.setHost(HOST, { login: loginAt("dev@10.0.0.5:22", ["jump@b.lan:22"]) });
    await view.rerender(at(up()));
    await expect.poll(() => guard.loginReads).toBe(3);
    await expect.element(shown).toMatchTextContent(CHECKING_LOGIN);
    expect(manual.elements()).toEqual([]);
    expect(shown.getByRole("button", { name: "Copy" }).elements()).toEqual([]);
    release();
    // B's own step shows once B's status is read under B's login.
    await expect.element(manual).toMatchTextContent("Throughjump@b.lan:22");
  });

  it("reads the status when the link comes up, and offers the install", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    const at = (watch: LoginWatch) => (
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={watch} />
    );
    guard.setHost(HOST, { noLink: true });
    const view = await render(at(DOWN));
    const part = view.getByRole("region", { name: "Guard helper" });
    await expect.element(part).toMatchTextContent(NO_LINK_REASON);
    await expect.poll(() => guard.loginAnswers).toBe(1);
    guard.setHost(HOST, { noLink: false });
    await view.rerender(at(up()));
    await expect.element(part.getByRole("button", { name: "Install helper" })).toBeVisible();
  });

  it("shows a fresh no-link status as it is, and never one read before a reconnect", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    const at = (watch: LoginWatch) => (
      <GuardHelperSection client={client} hostId={HOST} label="web" watch={watch} />
    );
    // The view saw the link up before the backend had it: the status read
    // then says no link and names no login.
    guard.setHost(HOST, { noLink: true });
    const view = await render(at(up()));
    const part = view.getByRole("region", { name: "Guard helper" });
    await expect.element(part).toMatchTextContent(NO_LINK_REASON);
    expect(part.getByText(RETARGETED_REASON).elements()).toEqual([]);
    expect(part.getByRole("button").elements()).toEqual([]);
    // The link cycles; the next status is slow. The no-link status read
    // before stays hidden until the status of the new login lands.
    guard.setHost(HOST, { noLink: false });
    await view.rerender(at(DOWN));
    const release = guard.holdStatus();
    await view.rerender(at(up()));
    await expect.poll(() => guard.loginAnswers).toBe(3);
    await settle();
    expect(part.getByText(NO_LINK_REASON).elements()).toEqual([]);
    await expect.element(part).toMatchTextContent(CHECKING_LOGIN);
    release();
    await expect.element(part.getByRole("button", { name: "Install helper" })).toBeVisible();
  });

  it.each([
    ["an unsupported target", { unsupportedTarget: true }, UNSUPPORTED_TARGET_REASON],
    ["no matching build", { noBundledHelper: true }, NO_BUNDLED_HELPER_REASON],
  ] as const)(
    "shows why a system with %s has no helper, with nothing to retry",
    async (_, patch, reason) => {
      const guard = new FakeGuard();
      // The backend stops before it has a lease: the status names no login.
      guard.setHost(HOST, patch);
      expect((await guard.helperStatus(HOST)).login).toBeNull();
      const { part } = await section(guard);
      await expect.element(part).toMatchTextContent(reason);
      expect(part.getByText(RETARGETED_REASON).elements()).toEqual([]);
      expect(part.getByText(UNBOUND_REASON).elements()).toEqual([]);
      expect(part.getByRole("button").elements()).toEqual([]);
    },
  );

  it.each([
    ["an install", {}],
    ["a removal", { checkFailed: true }],
  ] as const)("never offers %s read without a login", async (_, patch) => {
    const guard = new FakeGuard();
    // The host resolves to no login, and its status names none.
    guard.setHost(HOST, { ...patch, login: null });
    const { part } = await section(guard);
    await expect.element(part).toMatchTextContent(UNBOUND_REASON);
    expect(part.getByRole("button", { name: "Install helper" }).elements()).toEqual([]);
    expect(part.getByRole("group", { name: "Remove the file by hand" }).elements()).toEqual([]);
    expect(part.getByText("rm ").elements()).toEqual([]);
  });

  it("offers the install in the launcher's dialog when the link comes up", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    const at = (watch: LoginWatch) => (
      <HostGuardHelperDialog
        client={client}
        hostId={HOST}
        label="web"
        watch={watch}
        onClose={() => {}}
      />
    );
    guard.setHost(HOST, { noLink: true });
    const view = await render(at(DOWN));
    await expect
      .element(view.getByRole("dialog", { name: "Guard helper on web" }))
      .toMatchTextContent(NO_LINK_REASON);
    await expect.poll(() => guard.loginAnswers).toBe(1);
    guard.setHost(HOST, { noLink: false });
    await view.rerender(at(up()));
    const offered = view.getByRole("dialog", { name: "Install guard helper on web" });
    await expect.element(offered.getByRole("button", { name: "Install helper" })).toBeEnabled();
  });

  it("keeps the launcher's dialog to the host's current login", async () => {
    const guard = new FakeGuard();
    const client = () => Promise.resolve(guard);
    const dialog = (revision: string) => (
      <HostGuardHelperDialog
        client={client}
        hostId={HOST}
        label="web"
        watch={up(revision)}
        onClose={() => {}}
      />
    );
    // An identity's user, deploy, has no helper: its offer shows.
    guard.setHost(HOST, { login: loginAt("deploy@10.0.0.5:22", ["jump@a.lan:22"]) });
    const view = await render(dialog("1"));
    const offered = view.getByRole("dialog", { name: "Install guard helper on web" });
    await expect.element(offered.getByRole("button", { name: "Install helper" })).toBeEnabled();
    // Through bastion B the same address is another server: the offer goes
    // once the new login is read, before any status of B arrives.
    const release = guard.holdStatus();
    guard.setHost(HOST, {
      checkFailed: true,
      login: loginAt("deploy@10.0.0.5:22", ["jump@b.lan:22"]),
    });
    await view.rerender(dialog("2"));
    const shown = view.getByRole("dialog", { name: "Guard helper on web" });
    await expect.element(shown).toMatchTextContent(CHECKING_LOGIN);
    expect(shown.getByRole("button", { name: "Install helper" }).elements()).toEqual([]);
    release();
    const manual = shown.getByRole("group", { name: "Remove the file by hand" });
    await expect.element(manual).toMatchTextContent("deploy@10.0.0.5:22");
    await expect.element(manual).toMatchTextContent("Throughjump@b.lan:22");
  });

  it("refuses an install confirmed before a failed file arrived and shows the manual step", async () => {
    const guard = new FakeGuard();
    const { view, part } = await section(guard);
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    guard.setHost(HOST, { checkFailed: true });
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog.getByRole("alert")).toMatchTextContent("left as it is");
    const manual = dialog.getByRole("group", { name: "Remove the file by hand" });
    await expect.element(manual.getByLabelText("Command")).toHaveTextContent(`rm '${PATH}'`);
    expect(
      dialog.getByRole("button", { name: /Install|Replace|Repair|Review/ }).elements(),
    ).toEqual([]);
    await expect.element(dialog.getByRole("button", { name: "Check again" })).toBeInTheDocument();
    expect(guard.consents).toEqual([]);
    expect(guard.written).toEqual([]);
  });

  it("shows the helper installed, and no removal, when another desktop installed it first", async () => {
    const guard = new FakeGuard();
    const { view, part } = await section(guard);
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    // Another desktop of the same account installs a working helper.
    guard.setHost(HOST, { installed: true });
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog.getByRole("alert")).toMatchTextContent("left as it is");
    // The refreshed status is the working helper: no offer, no removal.
    await expect.element(part).toMatchTextContent(`Version ${VERSION} is installed`);
    expect(dialog.getByRole("button", { name: "Install helper" }).elements()).toEqual([]);
    expect(dialog.getByRole("group", { name: "Remove the file by hand" }).elements()).toEqual([]);
    expect(dialog.getByText("rm '").elements()).toEqual([]);
    expect(guard.written).toEqual([]);
  });

  it("names the missing hardlink extension and offers no install after Check again", async () => {
    const guard = new FakeGuard();
    const { view, part } = await section(guard);
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    // The session changed after the offer: the server no longer links.
    guard.setHost(HOST, { hardlink: false });
    await dialog.getByRole("button", { name: "Install helper" }).click();
    const alert = dialog.getByRole("alert");
    await expect.element(alert).toMatchTextContent("hardlink@openssh.com");
    await expect.element(alert).toMatchTextContent("OpenSSH 5.7");
    await expect.element(alert).toMatchTextContent("The partial file was removed.");
    expect(guard.written).toEqual([]);
    await dialog.getByRole("button", { name: "Done" }).click();
    await expect.element(part).toMatchTextContent(PUBLISH_UNSUPPORTED_REASON);
    expect(part.getByRole("button").elements()).toHaveLength(0);
  });

  it("gives only the reason on a Windows host", async () => {
    const guard = new FakeGuard();
    guard.setHost(HOST, { windows: true });
    const { part } = await section(guard);
    await expect.element(part).toMatchTextContent(WINDOWS_REASON);
    expect(part.getByRole("button").elements()).toHaveLength(0);
  });

  it("gives only the reason once an install found the home noexec, though an offer is kept", async () => {
    const guard = new FakeGuard();
    guard.setHost(HOST, { noExec: true });
    const { view, part } = await section(guard);
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog.getByRole("alert")).toMatchTextContent(NOEXEC_REASON);
    // Nothing to review again: the reason is all there is.
    expect(dialog.getByRole("button", { name: "Review again" }).elements()).toHaveLength(0);
    await dialog.getByRole("button", { name: "Done" }).click();
    await expect.element(part).toMatchTextContent(NOEXEC_REASON);
    expect(part.getByRole("button").elements()).toHaveLength(0);
    const after = await helper(guard);
    expect(after.state === "unavailable" && after.offer !== null).toBe(true);
  });

  it("reads a host whose files could not be read again on Check again", async () => {
    const guard = new FakeGuard();
    guard.setHost(HOST, { unchecked: true });
    const { part } = await section(guard);
    await expect.element(part).toMatchTextContent(UNCHECKED_REASON);
    guard.setHost(HOST, { unchecked: false });
    await part.getByRole("button", { name: "Check again" }).click();
    await expect.element(part.getByRole("button", { name: "Install helper" })).toBeVisible();
  });

  it("reviews again when the offer no longer matches, and installs the new one", async () => {
    const guard = new FakeGuard();
    const { view, part } = await section(guard);
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    await expect.element(dialog.getByRole("button", { name: "Install helper" })).toBeVisible();
    guard.changePolicy(HOST);
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog.getByRole("alert")).toMatchTextContent("no longer matches");
    expect(guard.written).toEqual([]);
    await dialog.getByRole("button", { name: "Review again" }).click();
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog).toMatchTextContent(`Guard helper ${VERSION} is installed.`);
    expect(guard.written).toEqual([HOST]);
  });

  it("reports a corrupted upload and offers the review again", async () => {
    const guard = new FakeGuard();
    guard.corruptNextUpload();
    const { view, part } = await section(guard);
    await part.getByRole("button", { name: "Install helper" }).click();
    const dialog = view.getByRole("dialog", { name: "Install guard helper on web" });
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog.getByRole("alert")).toMatchTextContent("It was removed.");
    await dialog.getByRole("button", { name: "Review again" }).click();
    await dialog.getByRole("button", { name: "Install helper" }).click();
    await expect.element(dialog).toMatchTextContent(`Guard helper ${VERSION} is installed.`);
  });
});

/** The label of the action `state` offers, or null. */
const label = (state: GuardHelperStatusView["helper"]) => helperAction(state)?.label ?? null;

describe("ManualStep", () => {
  const step = { target: ENDPOINT, via: [], path: PATH, command: `rm '${PATH}'` };

  it("copies the exact command and says so", async () => {
    const copied: string[] = [];
    const write = (text: string) => {
      copied.push(text);
      return Promise.resolve();
    };
    const view = await render(<ManualStep step={step} write={write} />);
    await view.getByRole("button", { name: "Copy" }).click();
    await expect.element(view.getByRole("status")).toHaveTextContent("Copied.");
    expect(copied).toEqual([`rm '${PATH}'`]);
  });

  it("says when the copy failed, so the command can be selected by hand", async () => {
    const view = await render(
      <ManualStep step={step} write={() => Promise.reject(new Error("denied"))} />,
    );
    await view.getByRole("button", { name: "Copy" }).click();
    await expect
      .element(view.getByRole("status"))
      .toHaveTextContent("Copy failed. Select the command and copy it.");
  });
});

describe("helperAction", () => {
  const offer = {
    version: VERSION,
    sha256: SHA256,
    size: 1,
    account: "1000",
    path: PATH,
    steps: [],
    lookups: [],
    confirmRequired: false,
    digest: "d",
    update: false,
  };
  const unavailable = (
    code: string,
    action: "install" | "update" | "retry" | null,
    withOffer = true,
  ): GuardHelperStatusView["helper"] => ({
    state: "unavailable",
    code,
    reason: code,
    action,
    offer: withOffer ? offer : null,
    remove: null,
  });

  it("follows the backend's action for every status, never the offer alone", () => {
    expect(label(unavailable("not-installed", "install"))).toBe("Install helper");
    expect(label(unavailable("too-old", "update"))).toBe("Update helper");
    // A file at the path that fails its check is never replaced: the user
    // removes it by hand and checks again.
    expect(
      label({
        state: "unavailable",
        code: "check-failed",
        reason: "check-failed",
        action: null,
        offer: null,
        remove: { target: ENDPOINT, via: [], path: PATH, command: `rm '${PATH}'` },
      }),
    ).toBe("Check again");
    expect(label(unavailable("publish-unsupported", null, false))).toBeNull();
    expect(label(unavailable("no-exec", null))).toBeNull();
    expect(label(unavailable("windows-host", null, false))).toBeNull();
    expect(label(unavailable("unsafe-folder", null, false))).toBeNull();
    expect(label(unavailable("unchecked", null, false))).toBe("Check again");
    expect(label(unavailable("needs-attention", "retry", false))).toBe("Check again");
    // An install with nothing to confirm is no install.
    expect(label(unavailable("not-installed", "install", false))).toBeNull();
    expect(label({ state: "installed", path: PATH, version: VERSION })).toBeNull();
  });
});
