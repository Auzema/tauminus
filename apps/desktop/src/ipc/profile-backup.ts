// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands } from "./bindings.ts";

/** The native picker owns the file. A restore receipt identifies the recovery
 * profile and counts missing host scopes without exposing their values. */
export const profileBackup = {
  save: commands.profileBackupSave,
  restore: commands.profileBackupRestore,
  open: commands.profileBackupOpen,
  recent: commands.profileBackupRecent,
  ready: commands.profileBackupReady,
  native: () => "__TAURI_INTERNALS__" in window,
};
