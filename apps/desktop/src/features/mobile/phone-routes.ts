// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { PhoneTab } from "@/app/PhoneFrame.tsx";

export type MainScreen = PhoneTab;

/** Phone destinations that return to a parent tab. */
export const SUB_SCREENS = [
  "New tab",
  "Tabs",
  "Compose",
  "Needs input",
  "Host settings",
  "Files",
  "Changes",
  "Ports",
  "Transfers",
  "Preview",
  "Host tools",
  "Settings",
  "Session sharing",
  "Start",
] as const;

export type SubScreen = (typeof SUB_SCREENS)[number];
export type PhoneRoute = MainScreen | SubScreen;
