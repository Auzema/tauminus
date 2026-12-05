// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { GitRefreshTriggerSpec } from "./git.ts";
type RefreshDetails = { statusAlreadyRead: boolean };
type Listener = (project: string, trigger: GitRefreshTriggerSpec, details?: RefreshDetails) => void;
const listeners = new Set<Listener>();
export function onGitRefresh(listener: Listener) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
export function notifyGitRefresh(
  project: string,
  trigger: GitRefreshTriggerSpec,
  details?: RefreshDetails,
) {
  for (const listener of listeners) listener(project, trigger, details);
}
