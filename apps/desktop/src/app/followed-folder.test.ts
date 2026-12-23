// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { type FollowInput, nextFollows } from "./followed-folder.ts";

const shown: FollowInput = {
  projectId: "a",
  focusedShell: true,
  ownShell: true,
  shellFolder: "src",
  projectShells: true,
};

describe("the folder the Files tree follows", () => {
  it("keeps the focused shell's folder for its project", () => {
    const follows = nextFollows(new Map(), shown);
    expect(follows.get("a")).toBe("src");
    expect(nextFollows(follows, shown)).toBe(follows);
  });

  it("keeps the last folder while a pane without a shell is focused", () => {
    const follows = nextFollows(new Map(), shown);
    const diff = { ...shown, focusedShell: false, shellFolder: undefined };
    expect(nextFollows(follows, diff)).toBe(follows);
  });

  it("forgets a closed shell's folder once the project has no shell pane", () => {
    const follows = nextFollows(new Map([["b", "lib"]]), shown);
    // Its only terminal closed: the project is shown with no tabs.
    const closed = nextFollows(follows, {
      ...shown,
      focusedShell: false,
      ownShell: false,
      shellFolder: undefined,
      projectShells: false,
    });
    expect(closed.has("a")).toBe(false);
    expect(closed.get("b")).toBe("lib");
  });
});
