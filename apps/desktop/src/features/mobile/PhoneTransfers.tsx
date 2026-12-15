// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { SftpPage } from "@/features/files/SftpPage.tsx";
import { sharedQueue } from "@/features/files/shared-queue.ts";
import { transferHostNames } from "@/features/files/transfer-text.ts";
import { Transfers } from "@/features/files/TransferQueue.tsx";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import { visibleText } from "@/features/terminal/visible-text.ts";
import type { FilesClient, TransferView } from "@/ipc/index.ts";
import "@/features/files/sftp.css";

export function PhoneTransfers({ shell, host }: { shell: Workbench; host: string }) {
  if (!shell.files) return <p>File transfers unavailable.</p>;
  return <Queue client={shell.files} shell={shell} host={host} />;
}
function Queue({ client, shell, host }: { client: FilesClient; shell: Workbench; host: string }) {
  const queue = useMemo(
    () => sharedQueue(client, (retry) => shell.hostActions.unlockVaultThen(retry)),
    [client, shell],
  );
  const { transfers, queueRead, prompt, error } = useSyncExternalStore(
    queue.subscribe,
    queue.getSnapshot,
  );
  const { view } = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const links = useSyncExternalStore(shell.subscribe, () => shell.getState().hostLinks);
  const names = useMemo(() => transferHostNames(view.hosts), [view.hosts]);
  const [expanded, setExpanded] = useState(true);
  const [browse, setBrowse] = useState<{ row?: TransferView }>();
  const previousBrowse = useRef(browse);
  const backButton = useRef<HTMLButtonElement>(null);
  const newTransfer = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (browse) {
      backButton.current?.focus();
    } else if (previousBrowse.current) {
      const row = previousBrowse.current.row;
      const reveal =
        row &&
        list.current?.querySelector<HTMLButtonElement>(
          `[data-reveal-transfer="${String(row.id)}"]`,
        );
      (reveal ?? newTransfer.current)?.focus();
    }
    previousBrowse.current = browse;
  }, [browse]);
  useEffect(() => {
    const refreshOnReturn = () => {
      if (document.visibilityState === "visible") void queue.refreshQueue();
    };
    document.addEventListener("visibilitychange", refreshOnReturn);
    return () => document.removeEventListener("visibilitychange", refreshOnReturn);
  }, [queue]);
  useEffect(() => {
    if (browse) return undefined;
    const stop = queue.watchQueue(expanded);
    return () => {
      queue.dismissPrompts();
      stop();
    };
  }, [queue, expanded, browse]);
  if (browse)
    return (
      <>
        <Button ref={backButton} onClick={() => setBrowse(undefined)}>
          Back to transfers
        </Button>
        <SftpPage
          client={client}
          shell={shell}
          target={host}
          hosts={view.hosts}
          links={links}
          compact
          initialReveal={browse.row}
        />
      </>
    );
  return (
    <div className="phone-transfer-queue" ref={list}>
      <Transfers
        transfers={transfers}
        queueRead={queueRead}
        store={queue}
        expanded={expanded}
        toggle={() => setExpanded(!expanded)}
        reveal={(row) => setBrowse({ row })}
        hostNames={names}
      />
      {error && <p role="alert">{visibleText(error)}</p>}
      <Button ref={newTransfer} onClick={() => setBrowse({})}>
        New transfer
      </Button>
      {prompt && (
        <PromptDialog key={prompt.instance} prompt={prompt.prompt} onAnswer={prompt.answer} />
      )}
    </div>
  );
}
