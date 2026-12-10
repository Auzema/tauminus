// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState, useSyncExternalStore } from "react";
import { Button } from "@/design/index.ts";
import { profileBackup } from "@/ipc/index.ts";

type Receipt = NonNullable<
  Extract<Awaited<ReturnType<typeof profileBackup.recent>>, { status: "ok" }>["data"]
>;

const recentKey = "tauminus.recentRecoveryProfile";
let memoryReceipt: string | undefined;
let receiptVersion = 0;
const listeners = new Set<() => void>();

function subscribeReceipt(notify: () => void) {
  listeners.add(notify);
  window.addEventListener("storage", notify);
  return () => {
    listeners.delete(notify);
    window.removeEventListener("storage", notify);
  };
}

function rememberProfile(receipt: Receipt | null) {
  receiptVersion += 1;
  const value = receipt ? JSON.stringify(receipt) : "";
  try {
    localStorage.setItem(recentKey, value);
    memoryReceipt = undefined;
  } catch {
    memoryReceipt = value;
  }
  for (const notify of listeners) notify();
}

function recentProfile(): string {
  if (memoryReceipt !== undefined) return memoryReceipt;
  try {
    return localStorage.getItem(recentKey) ?? "";
  } catch {
    return "";
  }
}

function parseReceipt(value: string): Receipt | null {
  if (/^[0-9a-f]{32}$/.test(value)) return { id: value, receiptSaved: true, flushConfirmed: true };
  try {
    const data = JSON.parse(value);
    return data &&
      typeof data.id === "string" &&
      /^[0-9a-f]{32}$/.test(data.id) &&
      typeof data.receiptSaved === "boolean" &&
      typeof data.flushConfirmed === "boolean"
      ? data
      : null;
  } catch {
    return null;
  }
}

export function ProfileBackup() {
  const [mode, setMode] = useState<"save" | "restore" | null>(null);
  const [passphrase, setPassphrase] = useState("");
  const [master, setMaster] = useState("");
  const [confirmation, setConfirmation] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const recent = useSyncExternalStore(subscribeReceipt, recentProfile);
  const [resolved, setResolved] = useState(() => !profileBackup.native());
  const receipt = resolved ? parseReceipt(recent) : null;
  const profile = receipt?.id ?? "";
  useEffect(() => {
    if (!profileBackup.native()) return undefined;
    let active = true;
    const version = receiptVersion;
    void profileBackup
      .recent()
      .then((result) => {
        if (!active) return;
        if (result.status === "error") throw new Error(result.error.message);
        if (version === receiptVersion) rememberProfile(result.data);
        setResolved(true);
      })
      .catch(() => {
        if (active && version === receiptVersion)
          setNotice("Could not load the most recent recovery profile.");
      });
    return () => {
      active = false;
    };
  }, []);

  function choose(next: typeof mode) {
    setPassphrase("");
    setConfirmation("");
    setMaster("");
    setMode(next);
    setNotice("");
  }

  async function submit() {
    if (busy || !mode) return;
    setBusy(true);
    setNotice("");
    try {
      if (mode === "save") {
        const result = await profileBackup.save(passphrase);
        if (result.status === "error") throw new Error(result.error.message);
        choose(null);
        if (result.data) {
          setNotice(
            result.data.flushConfirmed
              ? "Protected backup saved."
              : "Protected backup saved. The filesystem could not confirm the final directory write.",
          );
        }
      } else {
        const result = await profileBackup.restore(passphrase, master);
        if (result.status === "error") throw new Error(result.error.message);
        choose(null);
        if (result.data) {
          rememberProfile(result.data);
          setResolved(true);
        }
      }
    } catch (error) {
      setNotice(error instanceof Error ? error.message : "The backup operation failed.");
    } finally {
      setBusy(false);
    }
  }

  async function open() {
    setBusy(true);
    try {
      const result = await profileBackup.open(profile);
      if (result.status === "error") throw new Error(result.error.message);
      setNotice("Opened the recovered profile in a separate Tauminus window.");
    } catch (error) {
      setNotice(error instanceof Error ? error.message : "Could not open the recovered profile.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <section aria-label="Settings and vault backup">
      <h3>Settings and vault backup</h3>
      <p>
        Back up shared settings, host overrides, device preferences and the personal vault. Restore
        creates a separate profile. Keep your backup passphrase and original vault master password
        for recovery.
      </p>
      {!mode && (
        <>
          <Button size="sm" disabled={busy} onClick={() => choose("save")}>
            Back up
          </Button>
          <Button size="sm" disabled={busy} onClick={() => choose("restore")}>
            Restore backup
          </Button>
        </>
      )}
      {mode && (
        <fieldset disabled={busy}>
          <legend>
            {mode === "save" ? "Save a protected backup" : "Restore into a new profile"}
          </legend>
          <label>
            Backup passphrase{" "}
            <input
              type="password"
              autoComplete="off"
              value={passphrase}
              onChange={(event) => setPassphrase(event.target.value)}
            />
          </label>
          {mode === "save" ? (
            <>
              <p>Use at least 12 characters.</p>
              <label>
                Confirm backup passphrase{" "}
                <input
                  type="password"
                  autoComplete="off"
                  value={confirmation}
                  onChange={(event) => setConfirmation(event.target.value)}
                />
              </label>
            </>
          ) : (
            <>
              <label>
                Original vault master password{" "}
                <input
                  type="password"
                  autoComplete="off"
                  value={master}
                  onChange={(event) => setMaster(event.target.value)}
                />
              </label>
              <p>
                Leave this blank for a settings-only backup. Re-enable OS keychain unlock in the
                recovered vault. External password managers and hardware keys still require their
                original account or device. Automatic sync starts paused so you can review the saved
                sync target.
              </p>
            </>
          )}
          <Button
            size="sm"
            disabled={
              !passphrase ||
              (mode === "save" && (!/^.{12}/su.test(passphrase) || passphrase !== confirmation))
            }
            onClick={() => void submit()}
          >
            Choose backup file
          </Button>
          <Button size="sm" onClick={() => choose(null)}>
            Cancel
          </Button>
        </fieldset>
      )}
      {profile && (
        <div>
          <p>
            Most recent recovery profile. To open it from the command line, start Tauminus with{" "}
            <code>--recovery-profile {profile}</code>.
          </p>
          {receipt && !receipt.receiptSaved && (
            <output className="block">
              The recent profile could not be saved for the next launch. Keep this recovery ID.
            </output>
          )}
          {receipt && !receipt.flushConfirmed && (
            <output className="block">
              The filesystem could not confirm the final save. Keep your backup until you have
              reopened the profile.
            </output>
          )}
          <Button size="sm" disabled={busy} onClick={() => void open()}>
            Open recovered profile
          </Button>
        </div>
      )}
      {notice && <output>{notice}</output>}
    </section>
  );
}
