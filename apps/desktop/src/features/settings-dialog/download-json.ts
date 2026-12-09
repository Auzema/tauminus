// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** Start a local JSON download during the user's click. */
export function downloadJson(filename: string, content: unknown): void {
  const file = new Blob([JSON.stringify(content, null, 2), "\n"], { type: "application/json" });
  const url = URL.createObjectURL(file);
  try {
    const link = document.createElement("a");
    link.href = url;
    link.download = filename;
    link.click();
  } finally {
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
}
