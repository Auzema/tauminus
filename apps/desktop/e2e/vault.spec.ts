// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The vault against the in-memory one in `src/ipc/fake-vault.ts`.

import { type Locator, type Page, expect, test } from "@playwright/test";
import { dialogs, frame, settings } from "./pages/index.ts";

const vault = (page: Page) => dialogs(page).vault;

/** Picks an option of the app-drawn dropdown named `name`: by its text, or `{ value }`. */
async function pick(scope: Locator, name: string, option: string | { value: string }) {
  await scope.getByRole("button", { name, exact: true }).click();
  const list = scope.page().getByRole("listbox");
  await (
    typeof option === "string"
      ? list.getByRole("option", { name: option, exact: true })
      : list.locator(`[role=option][data-value="${option.value}"]`)
  ).click();
}

/** The option texts the dropdown named `name` offers; it is opened and closed again. */
async function optionTexts(scope: Locator, name: string) {
  await scope.getByRole("button", { name, exact: true }).click();
  const texts = await scope.page().getByRole("listbox").getByRole("option").allInnerTexts();
  await scope.page().keyboard.press("Escape");
  return texts;
}

async function createVault(page: Page) {
  await frame(page).sidebarAction("Vault");
  await vault(page).getByLabel("Master password").fill("correct horse");
  await vault(page).getByLabel("Repeat it").fill("correct horse");
  await vault(page).getByRole("button", { name: "Create vault" }).click();
  await expect(vault(page).getByRole("heading", { name: "Identities" })).toBeVisible();
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).screens.first()).toContainText("$");
});

test("refuses a short or mistyped master password", async ({ page }) => {
  await frame(page).sidebarAction("Vault");
  await Promise.all(
    ["Master password", "Repeat it"].map(async (label) => {
      const input = vault(page).getByLabel(label);
      await expect(input).toHaveAttribute("type", "password");
      await expect(input).toHaveAttribute("autocomplete", "new-password");
      await expect(
        vault(page)
          .locator(".tm-field-control")
          .filter({ has: page.getByLabel(label) })
          .locator('span[aria-hidden="true"] svg'),
      ).toBeVisible();
    }),
  );
  await vault(page).getByLabel("Master password").fill("correct horse");
  await vault(page).getByLabel("Repeat it").fill("correct hose");
  await vault(page).getByRole("button", { name: "Create vault" }).click();
  await expect(vault(page).getByRole("alert")).toHaveText("The passwords do not match");
  const repeat = vault(page).getByLabel("Repeat it");
  await expect(repeat).toHaveAttribute("aria-invalid", "true");
  await expect(repeat).toHaveAccessibleDescription("The passwords do not match");
  await vault(page).getByLabel("Master password").fill("short");
  await vault(page).getByLabel("Repeat it").fill("short");
  await vault(page).getByRole("button", { name: "Create vault" }).click();
  await expect(vault(page).getByRole("alert")).toContainText("8 to 1024 characters");
});

test("stores an identity, locks, and unlocks again", async ({ page }) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Import key" }).click();
  const form = vault(page).getByRole("form", { name: "New identity" });
  await form.getByLabel("Name").fill("Deploy");
  await form.getByLabel("User").fill("deploy");
  await form.getByLabel("Password", { exact: true }).fill("hunter2");
  await form.getByRole("button", { name: "Save" }).click();
  const list = vault(page).getByRole("list", { name: "Identities" });
  await expect(list).toContainText("deploy · password");
  // A stored secret never comes back to the view.
  await list.getByRole("button", { name: /^Deploy/ }).click();
  await vault(page).getByRole("button", { name: "Rename or edit" }).click();
  const stored = vault(page).getByLabel("Password", { exact: true });
  await expect(stored).toHaveValue("");
  await expect(stored).toHaveAttribute("placeholder", "Stored · type to replace");
  await vault(page).getByLabel("Remove the stored password").check();
  await vault(page).getByRole("button", { name: "Save" }).click();
  await expect(list).toContainText("deploy");
  await expect(list).not.toContainText("Password");

  await vault(page).getByRole("button", { name: "Lock", exact: true }).click();
  await vault(page).getByLabel("Master password").fill("wrong password");
  await vault(page).getByRole("button", { name: "Unlock", exact: true }).click();
  await expect(vault(page).getByRole("alert")).toContainText("2 attempts left");
  await expect(vault(page).getByLabel("Master password")).toHaveAccessibleDescription(
    /2 attempts left/,
  );
  await vault(page).getByLabel("Master password").fill("correct horse");
  await vault(page).getByRole("button", { name: "Unlock", exact: true }).click();
  await expect(list).toContainText("Deploy");
});

test("a host picks an identity, and keeps it while the vault is locked", async ({ page }) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Import key" }).click();
  await vault(page).getByLabel("Name").fill("Deploy");
  await vault(page).getByRole("button", { name: "Save" }).click();
  await vault(page).getByRole("button", { name: "Close" }).click();

  // Deploy holds no key, so Add host does not offer it; Edit host takes any identity.
  await frame(page).addHost({ name: "web", address: "web.test" });
  const editor = await frame(page).editHost("web");
  await pick(editor, "Identity from the vault", "Deploy");
  await editor.getByRole("button", { name: "Save" }).click();
  await frame(page).closeHostTools();

  await page.keyboard.press("Control+Shift+P");
  await page.keyboard.type("lock the vault");
  await page.keyboard.press("Enter");
  await expect(
    (await frame(page).editHost("web")).getByLabel("Identity from the vault"),
  ).toHaveAttribute("data-value", "identity1");
});

test("a host that needs the vault unlocks it and connects", async ({ page }) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Lock", exact: true }).click();
  await vault(page).getByRole("button", { name: "Close" }).click();
  await frame(page).addHost({ name: "vaulted", address: "vault.test" });
  await frame(page).connectHost("vaulted");
  const pane = frame(page).focusedPane;
  await expect(pane.getByRole("alert")).toContainText("Unlock the vault to sign in to vaulted");
  await pane.getByRole("button", { name: "Unlock the vault" }).click();
  await vault(page).getByLabel("Master password").fill("correct horse");
  await vault(page).getByRole("button", { name: "Unlock", exact: true }).click();
  await expect(vault(page)).toHaveCount(0);
  await expect(pane.locator(".xterm-rows")).toContainText("signed in from the vault");
});

test("turning the keychain on asks for the master password", async ({ page }) => {
  await createVault(page);
  await vault(page).getByText("Settings").click();
  await vault(page).getByLabel("Let the system keychain unlock the vault").check();
  const confirm = vault(page).getByLabel("Master password, to turn this on");
  await confirm.fill("wrong password");
  await vault(page).getByRole("button", { name: "Turn on" }).click();
  await expect(vault(page).getByRole("alert")).toHaveText("the password is wrong");
  // A refused attempt leaves the switch off; turning it on asks again.
  await expect(
    vault(page).getByLabel("Let the system keychain unlock the vault"),
  ).not.toBeChecked();
  await vault(page).getByLabel("Let the system keychain unlock the vault").click();
  await confirm.fill("correct horse");
  await vault(page).getByRole("button", { name: "Turn on" }).click();
  await expect(vault(page).getByLabel("Let the system keychain unlock the vault")).toBeChecked();
  await vault(page).getByRole("button", { name: "Lock", exact: true }).click();
  await vault(page).getByRole("button", { name: "Unlock with the system keychain" }).click();
  await expect(vault(page).getByRole("heading", { name: "Identities" })).toBeVisible();
});

test("a password change clears the error of a failed one", async ({ page }) => {
  await createVault(page);
  await vault(page).getByText("Settings").click();
  await vault(page).getByLabel("Current master password").fill("wrong password");
  await vault(page).getByLabel("New master password").fill("battery staple");
  await vault(page).getByRole("button", { name: "Change password" }).click();
  await expect(vault(page).getByRole("alert")).toHaveText("the password is wrong");
  await vault(page).getByLabel("Current master password").fill("correct horse");
  await vault(page).getByLabel("New master password").fill("battery staple");
  await vault(page).getByRole("button", { name: "Change password" }).click();
  await expect(vault(page).getByText("The master password changed.")).toBeVisible();
  await expect(vault(page).getByRole("alert")).toHaveCount(0);
});

test("generates a key, shows its public half, and installs it on a host", async ({ page }) => {
  await frame(page).addHost({ name: "web", address: "web.test" });
  await createVault(page);
  await vault(page).getByRole("button", { name: "Generate key" }).click();
  const form = vault(page).getByRole("form", { name: "New identity" });
  await form.getByLabel("Name").fill("Deploy");
  await pick(form, "Key", { value: "ed25519" });
  await expect(form.getByLabel("Private key", { exact: true })).toHaveCount(0);
  await form.getByRole("button", { name: "Save" }).click();
  const list = vault(page).getByRole("list", { name: "Identities" });
  await expect(list).toContainText("key");
  await list.getByRole("button", { name: /^Deploy/ }).click();
  await expect(
    vault(page).getByText(
      "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA tauminus-Deploy",
    ),
  ).toBeVisible();
  await pick(vault(page), "Host to install the key on", "web");
  await vault(page).getByRole("button", { name: "Install on host" }).click();
  await vault(page).getByRole("button", { name: "Trust once" }).click();
  // Enter in the prompt answers it; it must not submit the identity form.
  await vault(page).getByLabel("Password", { exact: true }).last().fill("hunter2");
  await page.keyboard.press("Enter");
  await expect(vault(page).getByText("The key is in authorized_keys on web.")).toBeVisible();
});

test("removing the key wins over a generate choice", async ({ page }) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Import key" }).click();
  const form = vault(page).getByRole("form", { name: "New identity" });
  await form.getByLabel("Name").fill("Deploy");
  await pick(form, "Key", { value: "ed25519" });
  await form.getByRole("button", { name: "Save" }).click();
  const list = vault(page).getByRole("list", { name: "Identities" });
  await list.getByRole("button", { name: /^Deploy/ }).click();
  await vault(page).getByRole("button", { name: "Rename or edit" }).click();
  const edit = vault(page).getByRole("form", { name: "Edit Deploy" });
  await pick(edit, "Key", { value: "rsa3072" });
  await edit.getByLabel("Remove the stored key and its passphrase").check();
  await edit.getByRole("button", { name: "Save" }).click();
  await expect(list).toContainText("Username");
});

test("the keychain can ask for Touch ID first, and says what that guards", async ({ page }) => {
  await createVault(page);
  await vault(page).getByText("Settings").click();
  const ask = vault(page).getByLabel("Ask for Touch ID before the keychain unlocks the vault");
  // Only once the keychain unlocks the vault.
  await expect(ask).toHaveCount(0);
  await vault(page).getByLabel("Let the system keychain unlock the vault").check();
  await vault(page).getByLabel("Master password, to turn this on").fill("correct horse");
  await vault(page).getByRole("button", { name: "Turn on" }).click();
  await ask.check();
  await expect(ask).toBeChecked();
  await expect(vault(page)).toContainText("Other programs running as you can still read that key.");
  await vault(page).getByRole("button", { name: "Lock", exact: true }).click();
  await vault(page).getByRole("button", { name: "Unlock with Touch ID" }).click();
  await expect(vault(page).getByRole("heading", { name: "Identities" })).toBeVisible();
});

test("an identity is kept here unless shared through sync", async ({ page }) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Import key" }).click();
  const form = vault(page).getByRole("form", { name: "New identity" });
  await form.getByLabel("Name").fill("Deploy");
  await expect(form).toContainText("Kept on this device only");
  await form.getByLabel("Share through sync").check();
  await expect(form).toContainText("Stopping later does not take them back");
  await form.getByRole("button", { name: "Save" }).click();
  const list = vault(page).getByRole("list", { name: "Identities" });
  await expect(list).toContainText("shared through sync");
  await list.getByRole("button", { name: /^Deploy/ }).click();
  await vault(page).getByRole("button", { name: "Rename or edit" }).click();
  await expect(vault(page).getByLabel("Share through sync")).toBeChecked();
});

test("a password from 1Password replaces the stored one and keeps the identity here", async ({
  page,
}) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Import key" }).click();
  const form = vault(page).getByRole("form", { name: "New identity" });
  await form.getByLabel("Name").fill("Deploy");
  await form.getByLabel("Password", { exact: true }).fill("hunter2");
  await form.getByLabel("Share through sync").check();
  await pick(form, "Password from", "1Password");
  // The vault's own field goes; the manager's takes its place.
  await expect(form.getByLabel("Password", { exact: true })).toHaveCount(0);
  await expect(form).toContainText("Saving asks to allow each new password manager reference.");
  await expect(form.getByLabel("Share through sync")).toBeDisabled();
  await expect(form.getByLabel("Share through sync")).not.toBeChecked();
  await expect(form).toContainText("It reads a password manager, so it stays on this device.");
  // An empty reference does not save.
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form).toBeVisible();
  await form.getByLabel("Secret reference").fill("op://Ops/db/password");
  await form.getByRole("button", { name: "Save" }).click();

  const list = vault(page).getByRole("list", { name: "Identities" });
  await expect(list).toContainText("password from 1Password");
  await expect(list).not.toContainText("shared through sync");
  await list.getByRole("button", { name: /^Deploy/ }).click();
  await vault(page).getByRole("button", { name: "Rename or edit" }).click();
  const edit = vault(page).getByRole("form", { name: "Edit Deploy" });
  await expect(edit.getByRole("button", { name: "Password from", exact: true })).toHaveAttribute(
    "data-value",
    "onePassword",
  );
  await expect(edit.getByLabel("Secret reference")).toHaveValue("op://Ops/db/password");
  await expect(edit).not.toContainText("Saving asks to allow");

  // Back to this vault: the reference goes, nothing is stored, and
  // nothing new needs a yes.
  await pick(edit, "Password from", "This vault");
  await expect(edit).not.toContainText("Saving asks to allow");
  await expect(edit.getByLabel("Password", { exact: true })).toHaveValue("");
  await expect(edit.getByLabel("Remove the stored password")).toHaveCount(0);
  await edit.getByRole("button", { name: "Save" }).click();
  await expect(list).not.toContainText("password");
});

test("a key comes from 1Password or Vault, and its passphrase from any manager", async ({
  page,
}) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Import key" }).click();
  const form = vault(page).getByRole("form", { name: "New identity" });
  await form.getByLabel("Name").fill("Ops");
  expect(await optionTexts(form, "Private key from")).toEqual([
    "This vault",
    "1Password",
    "HashiCorp Vault",
  ]);
  expect(await optionTexts(form, "Key passphrase from")).toEqual([
    "This vault",
    "1Password",
    "Bitwarden",
    "HashiCorp Vault",
  ]);
  await pick(form, "Private key from", "HashiCorp Vault");
  await expect(form.getByLabel("Key", { exact: true })).toHaveCount(0);
  const key = form.getByRole("group", { name: "Private key source" });
  await expect(key.getByLabel("KV mount")).toHaveValue("secret");
  await expect(key).toContainText("that token goes to this address");
  await key.getByLabel("Vault address").fill("https://vault.example.com:8200");
  await key.getByLabel("Secret path").fill("ssh/ops");
  await key.getByLabel("Field").fill("private_key");
  // A passphrase from Vault starts at the key's secret, with its own field.
  await pick(form, "Key passphrase from", "HashiCorp Vault");
  const passphrase = form.getByRole("group", { name: "Key passphrase source" });
  await expect(passphrase.getByLabel("Vault address")).toHaveValue(
    "https://vault.example.com:8200",
  );
  await expect(passphrase.getByLabel("Secret path")).toHaveValue("ssh/ops");
  await expect(passphrase.getByLabel("Field")).toHaveValue("");
  await pick(form, "Key passphrase from", "Bitwarden");
  await form
    .getByRole("group", { name: "Key passphrase source" })
    .getByLabel("Item id")
    .fill("2f2a3b4c-0000-4000-8000-000000000001");
  await form.getByRole("button", { name: "Save" }).click();

  const list = vault(page).getByRole("list", { name: "Identities" });
  await expect(list).toContainText("key from HashiCorp Vault");
  await list.getByRole("button", { name: /^Ops/ }).click();
  await vault(page).getByRole("button", { name: "Rename or edit" }).click();
  const edit = vault(page).getByRole("form", { name: "Edit Ops" });
  await expect(edit.getByLabel("Secret path")).toHaveValue("ssh/ops");
  await expect(edit.getByLabel("Item id")).toHaveValue("2f2a3b4c-0000-4000-8000-000000000001");
});

test("a removed or generated key takes its passphrase reference with it", async ({ page }) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Import key" }).click();
  const form = vault(page).getByRole("form", { name: "New identity" });
  await form.getByLabel("Name").fill("Ops");
  await form.getByLabel("Private key", { exact: true }).fill("-----BEGIN OPENSSH PRIVATE KEY-----");
  await pick(form, "Key passphrase from", "1Password");
  await form.getByLabel("Secret reference").fill("op://Ops/key/passphrase");
  await form.getByRole("button", { name: "Save" }).click();
  const list = vault(page).getByRole("list", { name: "Identities" });
  await expect(list).toContainText("key · passphrase from 1Password");

  // Removing the key removes what unlocked it.
  await list.getByRole("button", { name: /^Ops/ }).click();
  await vault(page).getByRole("button", { name: "Rename or edit" }).click();
  let edit = vault(page).getByRole("form", { name: "Edit Ops" });
  await expect(edit).toContainText("It reads a password manager");
  await edit.getByLabel("Remove the stored key and its passphrase").check();
  await expect(edit.getByLabel("Share through sync")).toBeEnabled();
  await edit.getByRole("button", { name: "Save" }).click();
  await expect(list).not.toContainText("passphrase");
  await expect(list).not.toContainText("key");

  // A generated key has no passphrase to read.
  await list.getByRole("button", { name: /^Ops/ }).click();
  await vault(page).getByRole("button", { name: "Rename or edit" }).click();
  edit = vault(page).getByRole("form", { name: "Edit Ops" });
  await pick(edit, "Key passphrase from", "1Password");
  await edit.getByLabel("Secret reference").fill("op://Ops/key/passphrase");
  await pick(edit, "Key", { value: "ed25519" });
  await expect(edit.getByLabel("Key passphrase from")).toHaveCount(0);
  await expect(edit).not.toContainText("Saving asks to allow");
  await edit.getByRole("button", { name: "Save" }).click();
  await expect(list).toContainText("Ops");
  await expect(list).toContainText("key");
  await expect(list).not.toContainText("passphrase");
});

test("a shared identity that starts reading a manager says what the others keep", async ({
  page,
}) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Import key" }).click();
  const form = vault(page).getByRole("form", { name: "New identity" });
  await form.getByLabel("Name").fill("Deploy");
  await form.getByLabel("Password", { exact: true }).fill("hunter2");
  await form.getByLabel("Share through sync").check();
  await form.getByRole("button", { name: "Save" }).click();
  const list = vault(page).getByRole("list", { name: "Identities" });
  await list.getByRole("button", { name: /^Deploy/ }).click();
  await vault(page).getByRole("button", { name: "Rename or edit" }).click();
  const edit = vault(page).getByRole("form", { name: "Edit Deploy" });
  await pick(edit, "Password from", "Bitwarden");
  await expect(edit).toContainText("so it stops syncing. The other devices keep the password");
  await edit.getByLabel("Item id").fill("2f2a3b4c-0000-4000-8000-000000000001");
  await edit.getByRole("button", { name: "Save" }).click();
  await expect(vault(page).getByRole("alert")).toHaveCount(0);
  await expect(list).toContainText("password from Bitwarden");
  await expect(list).not.toContainText("shared through sync");
});

test("a key moved from the vault to a manager keeps the passphrase set beside it", async ({
  page,
}) => {
  await createVault(page);
  await vault(page).getByRole("button", { name: "Import key" }).click();
  const form = vault(page).getByRole("form", { name: "New identity" });
  await form.getByLabel("Name").fill("Ops");
  await form.getByLabel("Private key", { exact: true }).fill("-----BEGIN OPENSSH PRIVATE KEY-----");
  await form.getByRole("button", { name: "Save" }).click();
  const list = vault(page).getByRole("list", { name: "Identities" });
  await list.getByRole("button", { name: /^Ops/ }).click();
  await vault(page).getByRole("button", { name: "Rename or edit" }).click();
  const edit = vault(page).getByRole("form", { name: "Edit Ops" });
  await edit.getByLabel("Remove the stored key and its passphrase").check();
  await expect(edit.getByLabel("Key passphrase from")).toHaveCount(0);
  await pick(edit, "Private key from", "1Password");
  await edit
    .getByRole("group", { name: "Private key source" })
    .getByLabel("Secret reference")
    .fill("op://Ops/key/private key");
  await pick(edit, "Key passphrase from", "Bitwarden");
  await edit.getByLabel("Item id").fill("2f2a3b4c-0000-4000-8000-000000000001");
  await edit.getByRole("button", { name: "Save" }).click();
  await expect(list).toContainText("key from 1Password · passphrase from Bitwarden");
});

test("removing a known host requires confirming the selected fingerprint", async ({ page }) => {
  await frame(page).sidebarAction("Vault");
  await vault(page).getByRole("button", { name: "Known hosts" }).click();
  const list = vault(page).getByRole("region", { name: "Known host keys" });
  const entry = list.getByRole("listitem").filter({ hasText: "build.test" });
  await expect(entry).toContainText("ssh-ed25519");
  await expect(entry).toContainText("SHA256:fixture");
  await expect(entry).toContainText("Tauminus known_hosts");
  await entry.getByRole("button", { name: "Remove", exact: true }).click();
  await entry.getByRole("button", { name: "Cancel" }).click();
  await expect(entry).toBeVisible();
  await entry.getByRole("button", { name: "Remove", exact: true }).click();
  await entry.getByRole("button", { name: "Confirm remove" }).click();
  await expect(entry).toHaveCount(0);
  await expect(list.getByText("old.test")).toBeVisible();
});
test("locking leaves the open local terminal running offline", async ({ page, context }) => {
  const terminal = frame(page).focusedPane;
  const paneId = await terminal.getAttribute("data-pane-id");
  await context.setOffline(true);
  await createVault(page);
  await vault(page).getByRole("button", { name: "Lock", exact: true }).click();
  await vault(page).getByRole("button", { name: "Close" }).click();
  expect(paneId).toBeTruthy();
  await expect(terminal).toHaveAttribute("data-pane-id", paneId!);
  await frame(page).terminalInput.focus();
  await page.keyboard.type("echo vault-still-running");
  await page.keyboard.press("Enter");
  await expect(terminal.locator(".xterm-rows")).toContainText("vault-still-running");
});

test("assigns an identity and names the host before deletion", async ({ page }) => {
  const ui = frame(page);
  await ui.addHostButton.click();
  const add = ui.addHostDialog;
  await add.getByRole("textbox", { name: "Host name or IP", exact: true }).fill("build.test");
  await add.getByRole("textbox", { name: "User name", exact: true }).fill("me");
  await add.getByRole("textbox", { name: "Name", exact: true }).fill("build");
  await add.getByRole("button", { name: "Method" }).click();
  await page.getByRole("option", { name: "Password", exact: true }).click();
  await add.getByRole("button", { name: "Save host", exact: true }).click();
  await expect(add).toHaveCount(0);
  await createVault(page);
  const tools = dialogs(page).named("Host tools");
  const nav = tools.getByRole("navigation", { name: "Host tools sections" });
  await nav.getByRole("button", { name: "Hosts", exact: true }).click();
  await pick(tools, "Target host", "build");
  await nav.getByRole("button", { name: "Keys & vaults" }).click();
  await vault(page).getByRole("button", { name: "Generate key" }).click();
  await vault(page).getByLabel("Name", { exact: true }).fill("Release key");
  await vault(page).getByRole("button", { name: "Save" }).click();
  await vault(page)
    .getByRole("list", { name: "Identities" })
    .getByRole("button", { name: /Release key/ })
    .click();
  await vault(page).getByRole("button", { name: "Use for build" }).click();
  const review = vault(page).getByRole("group", { name: "Review authentication change" });
  await expect(review).toContainText("password, keyboardInteractive");
  await expect(review).toContainText("publicKey, keyboardInteractive");
  await review.getByRole("button", { name: "Cancel" }).click();
  await expect(vault(page).getByText("No host yet")).toBeVisible();
  await vault(page).getByRole("button", { name: "Use for build" }).click();
  await review.getByRole("button", { name: "Apply authentication change" }).click();
  await expect(vault(page).getByRole("button", { name: "Use for build" })).toBeDisabled();
  await vault(page).getByRole("button", { name: "Delete", exact: true }).click();
  const warning = vault(page).getByRole("group", { name: "Delete identity" });
  await expect(warning).toContainText("Hosts using this identity: build");
  await warning.getByRole("button", { name: "Cancel" }).click();
  await expect(vault(page).getByRole("heading", { name: "Release key" })).toBeVisible();
  await vault(page).getByRole("button", { name: "Close" }).click();
  const editor = await ui.editHost("build");
  await expect(editor.getByLabel("Identity from the vault")).toHaveAttribute(
    "data-value",
    "identity1",
  );
});

test("deletion includes a host that inherits the Connections default identity", async ({
  page,
}) => {
  test.setTimeout(90_000);
  await frame(page).addHost({ name: "inherits", address: "inherits.test" });
  await createVault(page);
  await vault(page).getByRole("button", { name: "Generate key" }).click();
  await vault(page).getByLabel("Name", { exact: true }).fill("Shared default");
  await vault(page).getByRole("button", { name: "Save" }).click();
  await vault(page).getByRole("button", { name: "Close" }).click();
  await settings(page).open();
  await settings(page).group("Connections & hosts");
  await settings(page).unfold("Connection options");
  // The default identity is chosen by its name.
  await settings(page).dialog.getByRole("button", { name: "Identity", exact: true }).click();
  await page.getByRole("option", { name: "Shared default" }).click();
  await settings(page).dialog.getByRole("button", { name: "Apply", exact: true }).press("Enter");
  await expect(settings(page).dialog.getByText("Applied 1 setting.")).toBeVisible();
  await page.keyboard.press("Escape");
  await frame(page).sidebarAction("Vault");
  await vault(page)
    .getByRole("button", { name: /Shared default/ })
    .click();
  await vault(page).getByRole("button", { name: "Delete", exact: true }).click();
  await expect(vault(page).getByRole("group", { name: "Delete identity" })).toContainText(
    "Hosts using this identity: inherits",
  );
});
