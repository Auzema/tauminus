// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { FilesClient } from "@/ipc/index.ts";
import { FilesStore } from "./files-store.ts";

const queues = new WeakMap<FilesClient, FilesStore>();

export function sharedQueue(client: FilesClient, unlock: (retry: () => void) => void): FilesStore {
  let queue = queues.get(client);
  if (!queue) {
    queue = new FilesStore(client, "", unlock);
    queues.set(client, queue);
  }
  return queue;
}
