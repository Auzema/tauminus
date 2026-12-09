// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useRef, useState } from "react";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { SessionCommandError, type RecordingView, type RecordingsClient } from "@/ipc/index.ts";
import { Player, clock } from "./Player.tsx";

interface Props {
  client: RecordingsClient;
  host: string | null;
  allHosts?: boolean;
  hosts?: readonly { id: string; label: string }[];
  locked?: boolean;
  projects?: readonly { id: string; name: string }[];
  onUnlock: (retry: () => void) => void;
}

/** A host change retires pending loads, downloads, and the open player together. */
export function SessionLogsPanel(props: Props) {
  return <Logs key={JSON.stringify([props.host, props.allHosts])} {...props} />;
}

function Logs({ client, host, allHosts, hosts, onUnlock, locked, projects }: Props) {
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
    <section role="tabpanel" aria-label="Session logs" className="grid min-w-0 gap-3">
      {locked && (
        <p>
          Unlock the vault to search, replay, or export logs. Recording can continue after its key
          has been created.
        </p>
      )}
      {(allHosts || host === null) && (
        <button
          type="button"
          className="tm-btn tm-btn-sm justify-self-start"
          disabled={busy}
          onClick={() => (locked ? onUnlock(() => void importCast()) : void importCast())}
        >
          Import recording
        </button>
      )}
      {error && <p role="alert">{error}</p>}
      <div
        className={
          playing
            ? "grid min-w-0 items-start gap-3 lg:grid-cols-[minmax(13rem,1fr)_minmax(18rem,2fr)]"
            : "min-w-0"
        }
      >
        <div className="min-w-0">
          {!records && !error && <output>Loading session logs…</output>}
          {records?.length === 0 && (
            <p>
              No recordings yet{allHosts ? "" : " for this host"}. Start recording from the terminal
              tab menu.
            </p>
          )}
          {!!records?.length && (
            <>
              <div className="flex flex-wrap items-end gap-2">
                <label>
                  Project
                  <select
                    className="tm-input"
                    value={project}
                    onChange={(e) => setProject(e.target.value)}
                  >
                    <option value="">All projects</option>
                    {options("project").map((value) => (
                      <option key={value} value={value}>
                        {projects?.find((p) => p.id === value)?.name ?? value}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  Session
                  <select
                    className="tm-input"
                    value={session}
                    onChange={(e) => setSession(e.target.value)}
                  >
                    <option value="">All sessions</option>
                    {options("session").map((value) => (
                      <option key={value}>{value}</option>
                    ))}
                  </select>
                </label>
                <label>
                  Recorded on
                  <input
                    type="date"
                    className="tm-input"
                    value={date}
                    onChange={(e) => setDate(e.target.value)}
                  />
                </label>
              </div>
              {visible?.length === 0 && <p>No recordings match these filters.</p>}
              <ul aria-label="Session logs" className="divide-y divide-line">
                {visible?.map((r) => (
                  <li key={r.id} className="flex flex-wrap items-center gap-2 py-2">
                    <div className="min-w-0 flex-1">
                      <strong>{r.title}</strong>
                      {allHosts && (
                        <span className="ml-2 text-xs text-muted">
                          {r.host === null
                            ? "This computer"
                            : (hosts?.find((h) => h.id === r.host)?.label ??
                              `Removed host (${r.host})`)}
                        </span>
                      )}
                      <p className="break-words text-xs text-muted">
                        {new Date(r.startedMs ?? 0).toLocaleString()} ·{" "}
                        {clock((r.durationMs ?? 0) / 1000)}
                        {r.project && ` · ${r.project}`}
                        {r.session && ` · Session ${r.session}`}
                        {!r.complete && " · In progress or interrupted"}
                        {r.truncated && " · Stopped early"}
                      </p>
                    </div>
                    <button
                      type="button"
                      className="tm-btn tm-btn-ghost tm-btn-sm"
                      aria-label={`Play ${r.title}`}
                      aria-pressed={playing?.id === r.id}
                      onClick={() => {
                        setPlaying(r);
                        setDeleting(undefined);
                      }}
                    >
                      Replay
                    </button>
                    <button
                      type="button"
                      className="tm-btn tm-btn-ghost tm-btn-sm"
                      disabled={busy}
                      aria-label={`Export ${r.title}`}
                      onClick={() => void download(r)}
                    >
                      Export
                    </button>
                    <button
                      type="button"
                      className="tm-btn tm-btn-ghost tm-btn-sm"
                      disabled={busy}
                      aria-label={`Delete ${r.title}`}
                      onClick={() => setDeleting(r)}
                    >
                      Delete
                    </button>
                  </li>
                ))}
              </ul>
              {deleting && (
                <div>
                  <p>Delete the recording “{deleting.title}” from this computer?</p>
                  <button
                    type="button"
                    disabled={busy}
                    className="tm-btn"
                    onClick={() => setDeleting(undefined)}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    className="tm-btn"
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
                  </button>
                </div>
              )}
            </>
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
