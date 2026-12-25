// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import { Button } from "@/design/index.ts";
import { CheckCircle, UpdateAvailable } from "@/design/icons.tsx";
import type { KeptReleasesView, SessionClient } from "@/ipc/sessions.ts";

const count = (n: number) => `${n} ${n === 1 ? "terminal" : "terminals"}`;

/** What became of an update, in one line. */
function outcome(updated: number, failed: readonly string[]): string {
  const said = updated > 0 ? [`${count(updated)} updated.`] : [];
  const [why] = failed;
  if (why) said.push(`${count(failed.length)} not updated and still running: ${why}`);
  return said.join(" ") || "Nothing to update.";
}

/**
 * The helper releases that keep the terminals of This computer (`null`) or of
 * a host. Terminals outlive an app update, so some may run on an older one.
 * Shows nothing while no terminal is kept there.
 */
export function KeptTerminalsSection({
  client,
  host,
}: {
  client: Pick<SessionClient, "keptReleases" | "keptRenew">;
  host: string | null;
}) {
  const [view, setView] = useState<KeptReleasesView>();
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<string>();
  const [error, setError] = useState<string>();

  useEffect(() => {
    let current = true;
    void client.keptReleases?.(host).then(
      (next) => {
        if (current) setView(next);
      },
      (cause: unknown) => {
        console.warn("could not read what keeps the terminals", cause);
      },
    );
    return () => {
      current = false;
    };
  }, [client, host]);

  const update = async () => {
    setBusy(true);
    setSaid(undefined);
    setError(undefined);
    try {
      const done = await client.keptRenew?.(host);
      if (done) setSaid(outcome(done.updated, done.failed));
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
    try {
      const next = await client.keptReleases?.(host);
      if (next) setView(next);
    } catch (cause) {
      console.warn("could not read what keeps the terminals", cause);
    }
    setBusy(false);
  };

  if (!view || view.kept.length === 0) return null;
  return (
    <section className="tm-set-upd-section" aria-label="Running terminals">
      <div className="tm-set-subhead">
        <h3 className="tm-set-gh">Running terminals</h3>
        {view.kept.some((one) => one.older) && (
          <Button size="sm" busy={busy} disabled={busy} onClick={() => void update()}>
            {busy ? "Updating…" : "Update terminals"}
          </Button>
        )}
      </div>
      <p className="tm-set-note">
        They keep running while Tauminus is closed or updated. Updating them does not stop their
        programs.
      </p>
      <div className="tm-deps">
        {view.kept.map((one) => (
          <div key={one.version} className="tm-dep">
            <div className="tm-dep-main">
              <strong>{count(one.terminals)}</strong>
              <output
                className="tm-dep-state"
                data-state={one.older ? "updateAvailable" : "upToDate"}
              >
                {one.older ? (
                  <UpdateAvailable aria-hidden="true" />
                ) : (
                  <CheckCircle aria-hidden="true" />
                )}
                {one.older ? "Update available" : "Up to date"}
              </output>
              <span className="tm-dep-meta">
                Helper {one.version}
                {one.older ? `, available ${view.current}` : ""}
              </span>
            </div>
          </div>
        ))}
      </div>
      {said ? <output className="tm-set-note">{said}</output> : null}
      {error ? <p role="alert">{error}</p> : null}
    </section>
  );
}
