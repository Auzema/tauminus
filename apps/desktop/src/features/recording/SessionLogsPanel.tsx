// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useRef, useState } from "react";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { SessionCommandError, type RecordingView, type RecordingsClient } from "@/ipc/index.ts";
import { Player, clock } from "./Player.tsx";
import { Button, IconButton } from "@/design/Button.tsx";
import { Select } from "@/design/Select.tsx";
import { Download, Locked, Play, RecordMark, ScrollMark, Trash, Upload } from "@/design/icons.tsx";
import "@/features/snippets/term-tools.css";

interface Props {
  client: RecordingsClient;
  host: string | null;
  allHosts?: boolean;
  exportOnly?: boolean;
  hosts?: readonly { id: string; label: string }[];
  locked?: boolean;
  projects?: readonly { id: string; name: string }[];
  onUnlock: (retry: () => void) => void;
}

/** A host change retires pending loads, downloads, and the open player together. */
export function SessionLogsPanel(props: Props) {
  return <Logs key={JSON.stringify([props.host, props.allHosts])} {...props} />;
}

function Logs({ client, host, exportOnly, allHosts, hosts, onUnlock, locked, projects }: Props) {
  const [records, setRecords] = useState<RecordingView[]>();
  const [project, setProject] = useState("");
  const [session, setSession] = useState("");
  const [date, setDate] = useState("");
  const [playing, setPlaying] = useState<RecordingView>();
  const [deleting, setDeleting] = useState<RecordingView>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const alive = useRef(false);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const reload = useCallback(() => {
    void client
      .list()
      .then((all) => {
        if (alive.current) setRecords(allHosts ? all : all.filter((item) => item.host === host));
      })
      .catch((reason: unknown) => {
        if (alive.current) setError(messageOf(reason));
      });
  }, [client, host, allHosts]);
  useEffect(reload, [reload]);
  const importCast = async () => {
    if (!alive.current) return;
    setBusy(true);
    setError("");
    try {
      const imported = await client.importCast();
      if (alive.current && imported) {
        setPlaying(imported);
        setDeleting(undefined);
        reload();
      }
    } catch (reason) {
      if (!alive.current) return;
      if (reason instanceof SessionCommandError && reason.code === "vault_locked") {
        onUnlock(() => void importCast());
      } else setError(messageOf(reason));
    } finally {
      if (alive.current) setBusy(false);
    }
  };
  const download = async (recording: RecordingView) => {
    if (!alive.current) return;
    setBusy(true);
    setError("");
    try {
      const chunks: BlobPart[] = [];
      const complete = await client.read(recording.id, (bytes) => {
        if (alive.current) chunks.push(new Uint8Array(bytes));
      });
      if (!alive.current) return;
      if (!complete) {
        setError("Exported the readable part of this incomplete recording.");
      }
      const url = URL.createObjectURL(new Blob(chunks, { type: "application/x-asciicast" }));
      const link = document.createElement("a");
      link.href = url;
      link.download = `${recording.title.replace(/[^\p{L}\p{N}._-]+/gu, "-").slice(0, 100) || "session"}-${recording.id}.cast`;
      link.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (reason) {
      if (!alive.current) return;
      if (reason instanceof SessionCommandError && reason.code === "vault_locked") {
        onUnlock(() => void download(recording));
      } else setError(messageOf(reason));
    } finally {
      if (alive.current) setBusy(false);
    }
  };
  const options = (field: "project" | "session") =>
    Array.from(new Set(records?.flatMap((r) => (r[field] ? [r[field]] : [])) ?? [])).toSorted();
  const visible = records?.filter((r) => {
    const start = new Date(r.startedMs ?? 0);
    const day = [
      start.getFullYear(),
      String(start.getMonth() + 1).padStart(2, "0"),
      String(start.getDate()).padStart(2, "0"),
    ].join("-");
    return (
      (!project || r.project === project) &&
      (!session || r.session === session) &&
      (!date || day === date)
    );
  });
  return (
    <section role={exportOnly ? undefined : "tabpanel"} aria-label="Session logs" className="tm-tt">
      {!exportOnly && (locked || allHosts || host === null) && (
        <div className="tm-tt-bar">
          {locked && (
            <p
              className="tm-tt-hint"
              data-tip="Recording can continue after its key has been created."
            >
              <Locked />
              <span>Unlock the vault to search, replay, or export logs.</span>
            </p>
          )}
          {(allHosts || host === null) && (
            <Button
              size="sm"
              className="tm-tt-push"
              icon={<Upload />}
              disabled={busy}
              onClick={() => (locked ? onUnlock(() => void importCast()) : void importCast())}
            >
              Import recording
            </Button>
          )}
        </div>
      )}
      {error && (
        <p role="alert" className="tm-tt-error">
          {error}
        </p>
      )}
      <div
        className={
          playing
            ? "grid min-w-0 items-start gap-3 lg:grid-cols-[minmax(13rem,1fr)_minmax(18rem,2fr)]"
            : "min-w-0"
        }
      >
        <div className="min-w-0">
          {!records && !error && <output className="tm-tt-hint">Loading session logs…</output>}
          {records?.length === 0 && (
            <div className="tm-tt-empty">
              <RecordMark />
              <p>No recordings yet{allHosts ? "" : " for this host"}.</p>
              <p className="tm-tt-hint">Start recording from the terminal tab menu.</p>
            </div>
          )}
          {!!records?.length && (
            <div className="tm-tt">
              <div className="tm-tt-bar">
                <Select
                  aria-label="Project"
                  value={project}
                  options={[
                    { value: "", label: "All projects" },
                    ...options("project").map((value) => ({
                      value,
                      label: projects?.find((p) => p.id === value)?.name ?? value,
                    })),
                  ]}
                  onChange={setProject}
                />
                <Select
                  aria-label="Session"
                  value={session}
                  options={[
                    { value: "", label: "All sessions" },
                    ...options("session").map((value) => ({ value, label: value })),
                  ]}
                  onChange={setSession}
                />
                <input
                  type="date"
                  aria-label="Recorded on"
                  data-tip="Recorded on"
                  className="tm-input"
                  value={date}
                  onChange={(e) => setDate(e.target.value)}
                />
              </div>
              {visible?.length === 0 && (
                <p className="tm-tt-hint">No recordings match these filters.</p>
              )}
              <ul aria-label="Session logs" className="tm-tt-rows">
                {visible?.map((r) => (
                  <li key={r.id} aria-current={playing?.id === r.id || undefined}>
                    <ScrollMark />
                    <div className="tm-tt-main">
                      <strong>{r.title}</strong>
                      {allHosts && (
                        <small>
                          {r.host === null
                            ? "This computer"
                            : (hosts?.find((h) => h.id === r.host)?.label ??
                              `Removed host (${r.host})`)}
                        </small>
                      )}
                      <small>
                        {new Date(r.startedMs ?? 0).toLocaleString()} ·{" "}
                        {clock((r.durationMs ?? 0) / 1000)}
                        {r.project && ` · ${r.project}`}
                        {r.session && ` · Session ${r.session}`}
                        {!r.complete && " · In progress or interrupted"}
                        {r.truncated && " · Stopped early"}
                      </small>
                    </div>
                    <div className="tm-tt-acts">
                      {!exportOnly && (
                        <Button
                          size="sm"
                          icon={<Play />}
                          aria-label={`Play ${r.title}`}
                          aria-pressed={playing?.id === r.id}
                          onClick={() => {
                            setPlaying(r);
                            setDeleting(undefined);
                          }}
                        >
                          Replay
                        </Button>
                      )}
                      <IconButton
                        size="sm"
                        label={`Export ${r.title}`}
                        icon={<Download />}
                        disabled={busy}
                        onClick={() => void download(r)}
                      />
                      {!exportOnly && (
                        <IconButton
                          size="sm"
                          variant="danger"
                          label={`Delete ${r.title}`}
                          icon={<Trash />}
                          disabled={busy}
                          onClick={() => setDeleting(r)}
                        />
                      )}
                    </div>
                  </li>
                ))}
              </ul>
              {deleting && (
                <div className="tm-tt-box">
                  <p>Delete the recording “{deleting.title}” from this computer?</p>
                  <div className="tm-tt-acts">
                    <Button size="sm" disabled={busy} onClick={() => setDeleting(undefined)}>
                      Cancel
                    </Button>
                    <Button
                      size="sm"
                      variant="danger"
                      icon={<Trash />}
                      disabled={busy}
                      onClick={() =>
                        void (async () => {
                          setBusy(true);
                          try {
                            await client.remove(deleting.id);
                            if (alive.current) {
                              setDeleting(undefined);
                              reload();
                            }
                          } catch (reason) {
                            if (alive.current) setError(messageOf(reason));
                          } finally {
                            if (alive.current) setBusy(false);
                          }
                        })()
                      }
                    >
                      Delete recording
                    </Button>
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
        {playing && (
          <div className="flex h-[min(65dvh,48rem)] min-h-80 min-w-0 flex-col">
            <Player
              key={playing.id}
              recording={playing}
              client={client}
              onUnlock={onUnlock}
              onBack={() => {
                setPlaying(undefined);
                reload();
              }}
            />
          </div>
        )}
      </div>
    </section>
  );
}
