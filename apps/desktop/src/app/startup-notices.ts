// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** The Hosts panel has one dismissible notice. Keep independently finishing
 * startup scans visible together, replacing each scan's progress in place. */
export function startupNotices(current: () => string | undefined, publish: (text: string) => void) {
  const messages = new Map<string, string>();
  let existing: string | undefined;
  let last: string | undefined;

  return (source: string) => (message: string) => {
    const visible = current();
    if (visible !== last) {
      // The user dismissed the notice, or another Hosts action replaced it.
      messages.clear();
      existing = visible;
    }
    messages.set(source, message);
    last = [existing, ...messages.values()].filter(Boolean).join(" ");
    publish(last);
  };
}
