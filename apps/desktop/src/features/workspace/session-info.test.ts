// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { ProjectView, SessionSpec } from "@/ipc/index.ts";

import { buildSessionInfo, statusText, survivalRows } from "./session-info.ts";

const DIRECT = { kind: "direct" } as const;

const homeProject: ProjectView = {
  id: "home",
  host: null,
  hostKnown: true,
  path: "/home/me",
  name: "Home",
  origin: { kind: "manual" },
  order: 0,
  home: true,
};

const herdrProject: ProjectView = {
  id: "p-herdr",
  host: "h1",
  hostKnown: true,
  path: "/srv/app",
  name: "app",
  origin: { kind: "herdr", space: "work" },
  order: 0,
  home: false,
};

const assignedProject: ProjectView = {
  id: "p-assigned",
  host: "h1",
  hostKnown: true,
  path: "/srv/jobs",
  name: "jobs",
  origin: { kind: "assignSession" },
  order: 1,
  home: false,
};

describe("survivalRows", () => {
  it("matches the spec 10 survival table for plain local terminals", () => {
    expect(survivalRows("plain-local")).toEqual([
      { event: "Network lost", outcome: "Unaffected" },
      { event: "Quit the app", outcome: "Process lost" },
      { event: "Host reboot", outcome: "Process lost" },
    ]);
  });

  it("matches the spec 10 survival table for plain SSH sessions", () => {
    expect(survivalRows("plain-ssh")).toEqual([
      { event: "Network lost", outcome: "Connection lost; remote process unverified" },
      { event: "Quit the app", outcome: "Connection closed; remote process unverified" },
      { event: "Host reboot", outcome: "Process lost" },
    ]);
  });
});

describe("statusText", () => {
  it("formats every terminal status cleanly", () => {
    expect(statusText({ kind: "starting" })).toBe("Starting");
    expect(statusText({ kind: "running" })).toBe("Running");
    expect(statusText({ kind: "exited", code: null })).toBe("Ended");
    expect(statusText({ kind: "exited", code: 2 })).toBe("Ended with code 2");
    expect(statusText({ kind: "cached", since: 1, link: undefined, error: undefined })).toBe(
      "Cached",
    );
    expect(statusText({ kind: "failed", message: "refused", code: undefined })).toBe(
      "Failed: refused",
    );
  });
});

const plainAgentInfo = (hostId: string | null) =>
  buildSessionInfo({
    tabName: "Codex",
    hostId,
    hostLabel: hostId ?? "This computer",
    project: homeProject,
    projectId: "home",
    panes: [
      {
        id: "p1",
        label: "Codex",
        spec: { kind: "plain-agent", label: "Codex", hostId, hostLabel: hostId ?? "This computer" },
        status: { kind: "running" },
      },
    ],
  });

describe("buildSessionInfo", () => {
  it("builds local terminal info with process lifecycle and unknown cwd", () => {
    const info = buildSessionInfo({
      tabName: "Terminal",
      hostId: null,
      hostLabel: "This computer",
      project: homeProject,
      projectId: "home",
      panes: [
        {
          id: "p1",
          label: "Terminal",
          spec: { kind: "local", project: "home" },
          status: { kind: "running" },
        },
      ],
    });
    expect(info.host).toBe("This computer");
    expect(info.project).toBe("Home (/home/me)");
    expect(info.projectOrigin).toBe("Added manually");
    expect(info.runtime).toBe("Plain local terminal");
    expect(info.lifecycle).toBe("Ends with its process");
    expect(info.panes).toEqual([
      {
        id: "p1",
        number: 1,
        label: "Terminal",
        status: "Running",
        cwd: "Not reported",
      },
    ]);
    expect(info.survival).toEqual(survivalRows("plain-local"));
  });

  it("uses controller cwd for local panes when provided", () => {
    const info = buildSessionInfo({
      tabName: "Shell",
      hostId: null,
      hostLabel: "This computer",
      project: homeProject,
      projectId: "home",
      panes: [
        {
          id: "p1",
          label: "bash",
          spec: { kind: "local", project: "home" },
          status: { kind: "running" },
          cwd: "/home/me/work",
        },
      ],
    });
    expect(info.panes[0]?.cwd).toBe("/home/me/work");
  });

  it("builds plain SSH info with connection lifecycle and saved-host origin", () => {
    const sshSpec: SessionSpec = {
      kind: "host",
      hostId: "box",
      label: "me@box.test",
      target: { destination: { user: "me", host: "box.test", port: 22 }, route: DIRECT },
    };
    const info = buildSessionInfo({
      tabName: "me@box.test",
      hostId: null,
      hostLabel: "This computer",
      project: homeProject,
      projectId: "home",
      panes: [{ id: "p1", label: "me@box.test", spec: sshSpec, status: { kind: "running" } }],
    });
    expect(info.tabOrigin).toBe("SSH to me@box.test");
    expect(info.runtime).toBe("Plain SSH");
    expect(info.lifecycle).toBe("Ends with its connection");
    expect(info.survival).toEqual(survivalRows("plain-ssh"));
  });

  it("describes a plain agent as a plain PTY that keeps nothing on the host", () => {
    expect(plainAgentInfo(null)).toMatchObject({
      runtime: "Foreground terminal",
      lifecycle: "Ends with its process",
      survival: survivalRows("plain-local"),
    });
    expect(plainAgentInfo("box")).toMatchObject({
      runtime: "Foreground terminal over SSH",
      lifecycle: "Ends with its connection",
      survival: survivalRows("plain-ssh"),
    });
  });

  it.each([herdrProject, assignedProject])(
    "shows the project $name, which an earlier version added from a session, as added manually",
    (project) => {
      const info = buildSessionInfo({
        tabName: "web",
        hostId: "h1",
        hostLabel: "web",
        project,
        projectId: project.id,
        panes: [],
      });
      expect(info.projectOrigin).toBe("Added manually");
    },
  );
});
