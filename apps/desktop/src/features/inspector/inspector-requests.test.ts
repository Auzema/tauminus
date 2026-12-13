// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { describe, expect, it, vi } from "vitest";

import { InspectorRequests } from "./inspector-requests.ts";

describe("InspectorRequests", () => {
  it("numbers each request, even a repeat, and tells subscribers", () => {
    const requests = new InspectorRequests();
    const heard = vi.fn<() => void>();
    const stop = requests.subscribe(heard);
    expect(requests.getSnapshot()).toBeUndefined();
    requests.show("api", "changes");
    requests.show("api", "changes");
    expect(requests.getSnapshot()).toEqual({ project: "api", view: "changes", seq: 2 });
    expect(heard).toHaveBeenCalledTimes(2);
    stop();
    requests.show("web", "files");
    expect(heard).toHaveBeenCalledTimes(2);
  });
});
