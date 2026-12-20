// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Add host's File or cloud mode: hosts another SSH client keeps (ADR 0029)
// and hosts a cloud account lists (ADR 0032). Each import keeps its report,
// and none connects, runs a command on a host or installs anything.

import {
  type FormEvent,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Button, Spinner } from "@/design/Button.tsx";
import { Radio, RadioGroup } from "@/design/Controls.tsx";
import { Field, FieldControl, TextInput } from "@/design/Field.tsx";
import {
  UserMark,
  WebPage,
  Download,
  File,
  Folder,
  Info,
  Search,
  Server,
  Warning,
} from "@/design/icons.tsx";
import { Select } from "@/design/Select.tsx";
import type { CloudAsk, CloudPreview, ImportKind, PreviewImportKind } from "@/ipc/index.ts";

import { FileImportForm, type FileImportHandle } from "./FileImportForm.tsx";
import { IMPORT_SOURCES, importNotice, messageOf } from "./hosts-store.ts";
import type { ModeView } from "./SshConfigImport.tsx";
import "./add-host.css";

type Provider = CloudAsk["provider"];

/** Each provider, its CLI, and what its scope is called there. */
const PROVIDERS: readonly { value: Provider; label: string; cli: string; scope: string }[] = [
  { value: "ec2", label: "AWS EC2", cli: "aws", scope: "Profile" },
  { value: "lightsail", label: "AWS Lightsail", cli: "aws", scope: "Profile" },
  { value: "digitalOcean", label: "DigitalOcean", cli: "doctl", scope: "Context" },
  { value: "azure", label: "Azure", cli: "az", scope: "Subscription" },
  { value: "gcp", label: "Google Cloud", cli: "gcloud", scope: "Project" },
];

/** The other clients' files, in the order the mode lists them. */
/** `label` names the button; the row shows `name` and a dim `detail`. */
const FILE_SOURCES: readonly {
  kind: ImportKind;
  label: string;
  name: string;
  detail: string;
  icon: "local" | "file" | "folder";
}[] = [
  {
    kind: "putty",
    label: "PuTTY on this computer",
    name: "PuTTY",
    detail: "this computer",
    icon: "local",
  },
  {
    kind: "puttyExport",
    label: "A PuTTY .reg export…",
    name: "PuTTY export",
    detail: ".reg",
    icon: "file",
  },
  {
    kind: "mobaXterm",
    label: "MobaXterm (.ini, .mxtsessions)…",
    name: "MobaXterm",
    detail: ".ini, .mxtsessions",
    icon: "file",
  },
  {
    kind: "secureCrt",
    label: "SecureCRT's session folder…",
    name: "SecureCRT",
    detail: "folder",
    icon: "folder",
  },
  { kind: "csv", label: "A CSV file…", name: "CSV", detail: ".csv", icon: "file" },
];
const SOURCE_ICON = {
  local: <Server className="tm-ah-source-detail" />,
  file: <File className="tm-ah-source-detail" />,
  folder: <Folder className="tm-ah-source-detail" />,
} as const;

/** What a section is for, kept out of the way: an info mark whose tooltip says it. */
function About({ topic, text }: { topic: string; text: string }) {
  return (
    <button type="button" className="tm-ah-about" data-tip={text} aria-label={`About ${topic}`}>
      <Info aria-hidden />
    </button>
  );
}

type FileOutcome =
  | { kind: "report"; text: string; partial: boolean }
  | { kind: "failed"; text: string };

/** The mode's state and view. Nothing runs until the user picks a source. */
export function useFileOrCloudImport({
  shell,
  onClose,
  onImported,
}: {
  shell: Workbench;
  /** Done. */
  onClose: () => void;
  /** Leaves the dialog after a cloud import was saved. */
  onImported: () => void;
}): ModeView {
  const store = shell.hosts;
  const providerId = useId();
  const [provider, setProvider] = useState<Provider>("ec2");
  const [scope, setScope] = useState("");
  const [address, setAddress] = useState<CloudAsk["address"]>("public");
  const [localBusy, setBusy] = useState<string>();
  const { backgroundImport } = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const pending = backgroundImport?.kind === "pending";
  const [applying, setApplying] = useState(false);
  // A reopened import has no preview. Mark the original source until it settles.
  const pendingControl = pending && !applying ? backgroundImport.control : undefined;
  const progressId = useId();
  const busy = pending ? backgroundImport.text : localBusy;
  const [cloudError, setCloudError] = useState<string>();
  const [preview, setPreview] = useState<CloudPreview>();
  const [localFile, setFile] = useState<FileOutcome>();
  const file =
    backgroundImport && backgroundImport.kind !== "pending" ? backgroundImport : localFile;
  // The listing asked last: an answer to an earlier one is dropped.
  const asked = useRef(0);
  // Whether the dialog is still open: an answer that comes after it closed
  // changes nothing. Set on mount, not only at first, as a remount sets it
  // again (React's Strict Mode mounts twice).
  const alive = useRef(false);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const chosen = PROVIDERS.find((p) => p.value === provider) ?? PROVIDERS[0];

  /** Any change to what is asked drops the preview of what was. */
  const changed = () => {
    asked.current += 1;
    setPreview(undefined);
  };

  const fileForm = useRef<FileImportHandle>(null);
  const fromFile = async (kind: Exclude<ImportKind, PreviewImportKind>) => {
    if (busy !== undefined) return;
    setBusy(`Importing from ${IMPORT_SOURCES[kind]}…`);
    setFile(undefined);
    try {
      // Detached: Done, Close and Escape work while it runs (#130).
      const result = await store.importFrom(kind, true);
      // Picking nothing changes nothing.
      if (result && alive.current) {
        setFile({
          kind: "report",
          text: importNotice(result, IMPORT_SOURCES[kind]),
          partial: result.skippedCount > 0,
        });
      }
    } catch (error) {
      if (alive.current) setFile({ kind: "failed", text: `Import failed: ${messageOf(error)}` });
    } finally {
      if (alive.current) setBusy(undefined);
    }
  };

  const list = (event: FormEvent) => {
    event.preventDefault();
    if (busy !== undefined) return;
    const ask = (asked.current += 1);
    setBusy("Listing…");
    setCloudError(undefined);
    store
      .cloudPreview({ provider, scope: scope.trim() || null, address })
      .then((shown) => {
        if (ask === asked.current) setPreview(shown);
      })
      .catch((failure: unknown) => {
        if (ask === asked.current) {
          setPreview(undefined);
          setCloudError(messageOf(failure));
        }
      })
      .finally(() => setBusy(undefined));
  };

  const accept = () => {
    if (!preview || !chosen || busy !== undefined) return;
    const background = store.getSnapshot().sshImport?.kind === "finalizing";
    setBusy("Importing…");
    setCloudError(undefined);
    store
      // Detached, as a file import is: Done, Close and Escape work while the
      // save runs, and its result reaches the notice (#130).
      .cloudImport(preview.previewId, chosen.label, true)
      .then(() => {
        if (!alive.current) return;
        // Its token is spent: a dialog kept open for a draft lists again.
        changed();
        if (!background) onImported();
      })
      .catch((failure: unknown) => {
        // A failed save is shown with the file results, from the store; an
        // import refused before it started is shown here.
        if (alive.current && store.getSnapshot().backgroundImport?.kind !== "failed")
          setCloudError(messageOf(failure));
      })
      .finally(() => {
        if (alive.current) setBusy(undefined);
      });
  };

  const changes = preview
    ? preview.counts.add + preview.counts.moved + preview.counts.back + preview.counts.gone
    : 0;
  const lists = useMemo(
    () =>
      preview && {
        add: preview.add.map((p) => `${p.label} ${p.address} (${p.region})`),
        moved: preview.moved.map((m) => `${m.label}: ${m.from} → ${m.to}`),
        skipped: preview.skipped.map((s) => `${s.name}: ${s.reason}`),
      },
    [preview],
  );
  const cloudFormId = useId();
  const sourcesId = useId();

  const body = (
    <div className="tm-ah-overview">
      <section className="tm-ah-section" aria-labelledby={sourcesId}>
        <div id={sourcesId} className="tm-ah-legend">
          From another client
          <About
            topic="importing from another client"
            text="Choose a file or folder, or review the PuTTY and KiTTY sessions saved on this computer. The report lists skipped sessions."
          />
        </div>
        <div className="tm-ah-sources">
          {FILE_SOURCES.map((source) => (
            <button
              key={source.kind}
              type="button"
              className="tm-ah-source"
              aria-label={source.label}
              aria-busy={pendingControl === source.kind || undefined}
              aria-disabled={busy !== undefined || undefined}
              onClick={() => {
                if (busy !== undefined) return;
                if (source.kind === "csv" || source.kind === "mobaXterm" || source.kind === "putty")
                  fileForm.current?.open(source.kind);
                else void fromFile(source.kind);
              }}
            >
              {pendingControl === source.kind ? (
                <Spinner className="size-[15px]" />
              ) : (
                SOURCE_ICON[source.icon]
              )}
              <span>{source.name}</span>
              <small className="tm-ah-source-detail">{source.detail}</small>
            </button>
          ))}
        </div>
        <FileImportForm
          ref={fileForm}
          onApplying={setApplying}
          store={store}
          busy={busy !== undefined}
          vault={shell.vault}
        />
        {file?.kind === "report" && (
          <p
            role={file.partial ? "alert" : "status"}
            className={
              file.partial
                ? "mt-2 mb-0 rounded-md border border-warn-line bg-warn-bg px-3 py-2 text-sm break-words"
                : "mt-2 mb-0 text-sm break-words"
            }
          >
            {file.text}
          </p>
        )}
        {file?.kind === "failed" && (
          <p role="alert" className="mt-2 mb-0 text-sm break-words text-danger">
            {file.text}
          </p>
        )}
      </section>
      <fieldset className="tm-ah-section">
        <legend>
          From a cloud account
          <About
            topic="cloud accounts"
            text="Tauminus runs the provider's own command-line tool, signed in as you are. It keeps no cloud key. You see what would change before anything is saved."
          />
        </legend>
        <form id={cloudFormId} onSubmit={list} className="tm-ah-cloud">
          <div className="tm-ah-row">
            <div className="tm-ah-pick">
              <span id={providerId}>Provider</span>
              <FieldControl icon={<WebPage />}>
                <Select
                  aria-labelledby={providerId}
                  value={provider}
                  disabled={busy !== undefined}
                  options={PROVIDERS.map((p) => ({
                    value: p.value,
                    label: `${p.label} (${p.cli})`,
                  }))}
                  onChange={(value) => {
                    const picked = PROVIDERS.find((p) => p.value === value);
                    if (picked) setProvider(picked.value);
                    changed();
                  }}
                />
              </FieldControl>
            </div>
            <Field className="min-w-0 flex-1" label={chosen?.scope ?? "Scope"}>
              {(control) => (
                <FieldControl icon={<UserMark />}>
                  <TextInput
                    {...control}
                    placeholder="CLI default"
                    value={scope}
                    readOnly={busy !== undefined}
                    spellCheck={false}
                    autoComplete="off"
                    onChange={(e) => {
                      setScope(e.target.value);
                      changed();
                    }}
                  />
                </FieldControl>
              )}
            </Field>
          </div>
          <div className="tm-ah-actions">
            <div className="tm-ah-pick" data-tip="Private reaches hosts through a VPN or jump host">
              <span aria-hidden="true">Address</span>
              <RadioGroup label="Address" className="tm-ah-address">
                {(["public", "private"] as const).map((choice) => (
                  <Radio
                    key={choice}
                    name={`${cloudFormId}-address`}
                    checked={address === choice}
                    disabled={busy !== undefined}
                    onChange={() => {
                      setAddress(choice);
                      changed();
                    }}
                    label={choice === "public" ? "Public" : "Private"}
                  />
                ))}
              </RadioGroup>
            </div>
            <Button
              type="submit"
              variant={preview ? "secondary" : "primary"}
              icon={<Search aria-hidden />}
              busy={busy === "Listing…"}
              disabled={busy !== undefined}
            >
              List hosts
            </Button>
            {(preview || pendingControl === "cloud") && (
              <Button
                variant="primary"
                icon={<Download aria-hidden />}
                busy={pendingControl === "cloud"}
                disabled={busy !== undefined || changes === 0}
                {...(!pending && changes === 0
                  ? { reason: "The account has nothing to add or change" }
                  : {})}
                onClick={accept}
              >
                Import
              </Button>
            )}
          </div>
        </form>
        {cloudError && (
          <div
            role="alert"
            className="mt-2 flex gap-2 rounded-md border border-danger-line bg-danger-bg px-3 py-2 text-sm"
          >
            <Warning className="mt-0.5 size-4 shrink-0 text-danger" aria-hidden />
            <p className="m-0 min-w-0 break-words">{cloudError}</p>
          </div>
        )}
        {preview && lists && (
          <section aria-label="What the import would do" className="mt-2 space-y-2 text-sm">
            <p className="m-0 text-xs text-muted">
              Ran {preview.program || chosen?.cli} for {preview.account}.
            </p>
            <Listed
              tone="ok"
              title={`Add ${preview.counts.add}`}
              items={lists.add}
              more={preview.counts.add - preview.add.length}
            />
            <Listed
              tone="warn"
              title={`Address moved ${preview.counts.moved}`}
              items={lists.moved}
              more={preview.counts.moved - preview.moved.length}
            />
            <Listed
              title={`Back in the account ${preview.counts.back}`}
              items={preview.back}
              more={preview.counts.back - preview.back.length}
            />
            <Listed
              tone="warn"
              title={`Gone from the account ${preview.counts.gone} (tagged cloud-gone, not deleted)`}
              items={preview.gone}
              more={preview.counts.gone - preview.gone.length}
            />
            <Listed
              tone="off"
              title={`Skipped ${preview.counts.skipped}`}
              items={lists.skipped}
              more={preview.counts.skipped - preview.skipped.length}
            />
          </section>
        )}
      </fieldset>
      {busy && (
        <output className="sr-only">
          <span id={progressId}>{busy}</span>
        </output>
      )}
    </div>
  );

  const footer = (
    <Button
      disabled={busy !== undefined && !pending}
      onClick={onClose}
      aria-describedby={pending ? progressId : undefined}
      data-tip={
        pending ? "The import continues in the background. Results appear in Hosts." : undefined
      }
    >
      Done
    </Button>
  );
  // Listing only reads; a file or cloud import saves, detached.
  return {
    body,
    footer,
    saving: busy !== undefined && busy !== "Listing…" && !pending,
    holdsMode: localBusy !== undefined && localBusy !== "Listing…",
  };
}

function Listed({
  title,
  items,
  more,
  tone,
}: {
  title: string;
  items: string[];
  more: number;
  /** The status colour of the title: green adds, amber changes, dim skips. */
  tone?: "ok" | "warn" | "off";
}) {
  if (items.length === 0) return null;
  return (
    <details open={items.length <= 10} className="tm-ah-listed" data-tone={tone}>
      <summary>{title}</summary>
      <ul className="ml-4 list-disc font-mono text-xs">
        {items.map((item, at) => (
          // oxlint-disable-next-line react/no-array-index-key -- names repeat; a preview never reorders
          <li key={at}>{item}</li>
        ))}
        {more > 0 && <li>and {more} more</li>}
      </ul>
    </details>
  );
}
