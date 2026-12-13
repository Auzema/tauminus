// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { Button, IconButton } from "@/design/index.ts";
import { BrandMark } from "@/design/BrandMark.tsx";
import { osMark } from "@/design/brand.ts";
import {
  CheckCircle,
  Copy,
  Eye,
  EyeOff,
  FileText,
  Folder,
  Info,
  Warning,
} from "@/design/icons.tsx";
import "./about-diagnostics.css";
import type { Workbench } from "@/app/workbench.ts";
import type { HostView } from "@/ipc/index.ts";
import type { UpdatesState } from "@/features/updates/updates-store.ts";
import type { HostsState } from "@/features/hosts/hosts-store.ts";
import type { VaultState } from "@/features/vault/vault-store.ts";

const EMPTY_UPDATE: Pick<UpdatesState, "current"> = {};
const emptyUpdate = () => EMPTY_UPDATE;
const noWatch = () => () => {};
const support = "https://github.com/KKloudTarus/tauminus";

function environment(agent: string): string {
  if (agent.includes("Windows")) return "Windows";
  if (agent.includes("Macintosh")) return "macOS";
  if (agent.includes("Linux")) return "Linux";
  return "Unknown platform";
}

/** Select public fields from the local model. Free-form labels and credentials never enter the text. */
export function diagnostics(
  version: string,
  platform: string,
  hosts: readonly Pick<HostView, "protocol">[] | undefined,
  identities: number | undefined,
): string {
  return [
    `Tauminus ${version}, build ${TAUMINUS_BUILD_REVISION}`,
    `Environment: ${platform}`,
    hosts === undefined
      ? "Hosts: Unknown"
      : `Hosts: ${hosts.length} (${hosts.filter((host) => host.protocol === "ssh").length} SSH)`,
    `Identities: ${identities ?? "Unknown"}`,
    "User names, addresses, paths and secrets removed.",
  ].join("\n");
}

function reportFrom(version: string, platform: string, hosts: HostsState, vault?: VaultState) {
  return diagnostics(
    version,
    platform,
    hosts.status === "ready" ? hosts.view.hosts : undefined,
    vault?.status?.unlocked ? vault.identities.length : undefined,
  );
}

export function AboutDiagnostics({ shell }: { shell: Workbench }) {
  const [visible, setVisible] = useState(false);
  const [folder, setFolder] = useState("");
  const [message, setMessage] = useState("");
  const [failed, setFailed] = useState(false);
  const [checked, setChecked] = useState<{ vault: Workbench["vault"]; at: Date }>();
  const latest = useRef<{ report?: symbol; copy?: symbol }>({});
  const update = useSyncExternalStore(
    shell.updates?.subscribe ?? noWatch,
    shell.updates?.getSnapshot ?? emptyUpdate,
  );
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const vault = useSyncExternalStore(shell.vault.subscribe, shell.vault.getSnapshot);
  const platform = environment(navigator.userAgent);
  const version = update.current ?? "version unavailable";
  const report = reportFrom(
    version,
    platform,
    hosts,
    checked?.vault === shell.vault ? vault : undefined,
  );
  useEffect(() => {
    let current = true;
    void shell.updates?.loadVersion();
    void shell.terminalTools.history?.storage().then(
      (path) => {
        if (current) setFolder(path);
      },
      () => {},
    );
    return () => {
      current = false;
      latest.current = {};
    };
  }, [shell]);
  const copy = async (value: string, success: string) => {
    try {
      await shell.terminalTools.writeClipboardText(value);
      setFailed(false);
      setMessage(success);
    } catch {
      setFailed(true);
      setMessage("Clipboard unavailable. Select the text to copy it manually.");
    }
  };
  const readDiagnostics = async (action: "view" | "copy") => {
    const request = Symbol();
    latest.current.report = request;
    if (action === "copy") {
      latest.current.copy = request;
      setMessage("");
    } else {
      setVisible(true);
    }
    setChecked(undefined);
    // The native idle timer can lock the vault while this window stays focused.
    const confirmed = await shell.vault.refresh().then(
      () => true,
      () => false,
    );
    if (latest.current.report === request && confirmed) {
      setChecked({ vault: shell.vault, at: new Date() });
    }
    if (action === "copy" && latest.current.copy === request) {
      const fresh = reportFrom(
        shell.updates?.getSnapshot().current ?? "version unavailable",
        platform,
        shell.hosts.getSnapshot(),
        confirmed ? shell.vault.getSnapshot() : undefined,
      );
      await copy(fresh, "Diagnostics copied.");
    }
  };
  const os = osMark(platform);
  return (
    <section className="tm-about" aria-label="About Tauminus">
      <header className="tm-about-head">
        <img className="tm-about-logo" src="/brand/tauminus-mark.svg" alt="" />
        <div className="tm-about-id">
          <h3>Tauminus</h3>
          <p>
            <span className="tm-about-chip" aria-label={`Version ${version}`}>
              {version}
            </span>
            <span className="tm-about-chip tm-about-mono" data-tip="Build">
              {TAUMINUS_BUILD_REVISION}
            </span>
          </p>
        </div>
        <span className="tm-about-os" data-tip="Environment">
          {os && <BrandMark mark={os} />}
          {platform}
        </span>
      </header>
      <div className="tm-about-folder">
        <Folder aria-hidden="true" />
        <span className="tm-about-folder-label">Data folder</span>
        <code title={folder || undefined}>{folder || "Unavailable"}</code>
        {folder && (
          <IconButton
            size="sm"
            label="Copy data folder path"
            icon={<Copy />}
            onClick={() => void copy(folder, "Data folder path copied.")}
          />
        )}
      </div>
      <div className="tm-about-cards">
        <article className="tm-about-card">
          <span className="tm-about-ico" aria-hidden="true">
            <Info />
          </span>
          <div className="tm-about-text">
            <h4>Support</h4>
            <p>Docs and the issue tracker</p>
          </div>
          <div className="tm-about-actions">
            <Button
              size="sm"
              icon={<Copy />}
              aria-label="Copy docs link"
              onClick={() => void copy(support + "#readme", "Documentation link copied.")}
            >
              Docs
            </Button>
            <Button
              size="sm"
              icon={<Copy />}
              aria-label="Copy issues link"
              onClick={() => void copy(support + "/issues", "Issue tracker link copied.")}
            >
              Issues
            </Button>
          </div>
        </article>
        <article className="tm-about-card">
          <span className="tm-about-ico" aria-hidden="true">
            <FileText />
          </span>
          <div className="tm-about-text">
            <h4>Diagnostics</h4>
            <p data-tip="Addresses, user names and secrets are removed. Logs are never sent automatically.">
              Secrets removed, never sent
            </p>
          </div>
          <div className="tm-about-actions">
            <Button
              size="sm"
              icon={visible ? <EyeOff /> : <Eye />}
              aria-label={`${visible ? "Hide" : "View"} diagnostics`}
              aria-expanded={visible}
              onClick={() => (visible ? setVisible(false) : void readDiagnostics("view"))}
            >
              {visible ? "Hide" : "View"}
            </Button>
            <Button
              size="sm"
              variant="primary"
              icon={<Copy />}
              aria-label="Copy diagnostics"
              onClick={() => void readDiagnostics("copy")}
            >
              Copy
            </Button>
          </div>
        </article>
      </div>
      {visible && (
        <div className="tm-about-report">
          <pre aria-label="Diagnostics">{report}</pre>
          {checked?.vault === shell.vault && (
            <p>
              Vault checked at{" "}
              <time dateTime={checked.at.toISOString()}>{checked.at.toLocaleTimeString()}</time>
            </p>
          )}
        </div>
      )}
      <output className="tm-about-status" data-failed={failed || undefined}>
        {message && (failed ? <Warning aria-hidden="true" /> : <CheckCircle aria-hidden="true" />)}
        {message}
      </output>
    </section>
  );
}
