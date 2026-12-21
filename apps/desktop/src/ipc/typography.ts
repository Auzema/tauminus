// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** Step in stored units, matching the settings registry. */
export function typographyStep(id: string): number | undefined {
  switch (id) {
    case "appearance.zoom":
      return 10;
    case "terminal.weight":
    case "terminal.boldWeight":
      return 100;
    case "terminal.lineHeight":
      return 5;
    case "terminal.scrollSpeed":
      return 25;
    case "appearance.uiSize":
    case "terminal.spacing":
    case "terminal.size":
      return 1;
    default:
      return undefined;
  }
}
