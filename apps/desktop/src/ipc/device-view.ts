// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands, type LocalDeviceViewTarget } from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { LocalDeviceViewTarget };

export interface LocalDeviceViewClient {
  list(): Promise<LocalDeviceViewTarget[]>;
  capture(target: LocalDeviceViewTarget): Promise<string>;
}

export const localDeviceView: LocalDeviceViewClient = {
  async list() {
    const result = await commands.deviceViewList();
    if (result.status === "error") throw new SessionCommandError(result.error);
    return result.data;
  },
  async capture({ platform, id }) {
    const result = await commands.deviceViewCapture(platform, id);
    if (result.status === "error") throw new SessionCommandError(result.error);
    return result.data;
  },
};
