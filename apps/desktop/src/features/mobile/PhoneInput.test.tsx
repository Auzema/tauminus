// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { cdp, page, userEvent } from "vitest/browser";
import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { SessionEvents } from "@/ipc/sessions.ts";

let shell: Workbench;
afterEach(async () => {
  shell?.dispose();
  await page.viewport(1200, 760);
});

async function phone(beforeAnswer?: () => Promise<void>, prod = false) {
  await page.viewport(320, 640);
  const received: string[] = [];
  let events: SessionEvents | undefined;
  const agents = new FakeAgents();
  const hosts = fakeHosts();
  shell = new Workbench({
    hosts,
    vault: fakeVault(),
    agentSessions: agents,
    userAgent: "test",
    root: document.documentElement,
    storage: localStorage,
    clipboard: undefined,
    sessions: {
      async open(spec, size, callbacks) {
        events = callbacks;
        const session = await fakeSessions.open(spec, size, callbacks);
        return {
          id: session.id,
          answerQuestion: async (key, revision, hotkey) => {
            await beforeAnswer?.();
            const answers = agents.rows().find((row) => row.key.instance === key.instance)?.answers;
            if (
              answers?.session !== String(session.id) ||
              answers.revision !== revision ||
              !answers.keys.some(([k]) => k === hotkey)
            )
              throw new Error("Question changed");
            received.push(hotkey);
            await session.write(hotkey);
          },
          write: async (data: string) => {
            received.push(data);
            await session.write(data);
          },
          writeBytes: session.writeBytes.bind(session),
          resize: session.resize.bind(session),
          acknowledge: session.acknowledge.bind(session),
          close: session.close.bind(session),
        };
      },
    },
  });
  if (prod) {
    const saved = await hosts.saveHost({
      label: "Phone fixture",
      address: "reconnect.test",
      tags: ["prod"],
    });
    const host = saved.hosts.find((item) => item.label === "Phone fixture")!;
    await shell.hosts.load();
    shell.workspace.newTab(
      { ...HOME_TERMINAL, host: host.id },
      { kind: "host", hostId: host.id, label: host.label, target: host.target! },
    );
  } else {
    shell.workspace.newTab(HOME_TERMINAL, { kind: "local", project: "home" });
  }
  const view = await render(<Root shell={shell} />);
  const command = view.getByRole("textbox", { name: "Command" });
  await expect.element(command).toBeEnabled();
  const terminal = shell.workspace.terminal(shell.workspace.activeTab!.focused)!;
  return {
    view,
    command,
    terminal,
    received,
    agents,
    control: (local: boolean, revision: number) =>
      events!.onControl?.(local, revision, { cols: 100, rows: 40 }),
    output: (text: string) => events!.onOutput(new TextEncoder().encode(text)),
  };
}

it("keeps an ordinary local draft on a takeover and drops a secret when control leaves", async () => {
  const { view, command, received, control, output } = await phone();
  await command.fill("echo keep");
  const form = command.element().closest("form");
  if (!form) throw new Error("Missing phone command form");
  control(false, 1);
  form.requestSubmit();
  await expect.element(command).toBeDisabled();
  await expect.element(command).toHaveValue("echo keep");
  expect(received).toEqual([]);
  control(true, 2);
  await expect.element(command).toBeEnabled();
  await expect.element(command).toHaveValue("echo keep");
  await command.click();
  await userEvent.keyboard("{Enter}");
  await expect.poll(() => received.join("")).toBe("echo keep\r");
  output("\r\nPassword: ");
  const password = view.getByLabelText("Password", { exact: true });
  await password.fill("synthetic-private");
  control(false, 3);
  await expect.element(password).not.toBeInTheDocument();
  control(true, 4);
  await expect.element(password).toHaveValue("");
  expect(received.join("")).toBe("echo keep\r");
});

it("starts a replacement local pane without the watched pane's draft", async () => {
  const { command, control, received, terminal } = await phone();
  await command.fill("original-only");
  control(false, 1);
  await expect.element(command).toBeDisabled();
  shell.workspace.newTab(HOME_TERMINAL, { kind: "local", project: "home" });
  await expect.element(command).toBeEnabled();
  expect(shell.workspace.terminal(shell.workspace.activeTab!.focused)?.sessionId).not.toBe(
    terminal.sessionId,
  );
  await expect.element(command).toHaveValue("");
  await command.fill("replacement");
  await userEvent.keyboard("{Enter}");
  await expect.poll(() => received.join("")).toBe("replacement\r");
});

it("writes the selected control key once and uses the pane's current cursor mode", async () => {
  const { view, command, received, output, terminal } = await phone();
  const ctrl = view.getByRole("button", { name: /^Ctrl/u });
  await expect.element(ctrl).toHaveAttribute("aria-pressed", "false");
  const toggle = ctrl.element();
  if (!(toggle instanceof HTMLButtonElement)) throw new Error("Expected Ctrl button");
  toggle.focus();
  await userEvent.keyboard("{Enter}");
  await expect.element(ctrl).toHaveFocus();
  await expect.element(ctrl).toHaveAttribute("aria-pressed", "mixed");
  await userEvent.keyboard("{Enter}{Enter}");
  const sendButton = view.getByRole("button", { name: "Send", exact: true });
  await command.fill("echo discarded");
  await view.getByRole("button", { name: "Esc", exact: true }).click();
  await expect.element(command).toHaveValue("");
  await expect.element(sendButton).toBeDisabled();
  await command.fill("echo interrupted");
  await ctrl.click();
  await expect.element(ctrl).toHaveAccessibleName("Ctrl, held for the next key");
  await expect.element(ctrl).toHaveAttribute("aria-pressed", "mixed");
  await userEvent.keyboard("c");
  await expect.poll(() => received.join("")).toBe("\u001b\u0003");
  await expect.element(command).toHaveValue("");
  await expect.element(sendButton).toBeDisabled();
  await expect.element(ctrl).toHaveAttribute("aria-pressed", "false");
  await ctrl.click();
  await ctrl.click();
  await expect.element(ctrl).toHaveAttribute("aria-pressed", "true");
  await expect.element(ctrl).toHaveAccessibleName("Ctrl, locked");
  await userEvent.keyboard("ad");
  await ctrl.click();
  const up = view.getByRole("button", { name: "Up", exact: true });
  await up.click();
  output("\u001b[?1h");
  await expect.poll(() => terminal.terminal.modes.applicationCursorKeysMode).toBe(true);
  await up.click();
  await command.fill("echo phone");
  await view.getByRole("button", { name: "Send", exact: true }).click();
  await expect
    .poll(() => received.join(""))
    .toBe("\u001b\u0003\u0001\u0004\u001b[A\u001bOAecho phone\r");
  const toolbar = view.getByRole("toolbar", { name: "Terminal keys" }).element();
  expect(
    [...toolbar.querySelectorAll("button")].every((b) => b.getBoundingClientRect().width >= 44),
  ).toBe(true);
  expect(
    view.getByRole("button", { name: "Expand input" }).element().getBoundingClientRect().right,
  ).toBeLessThanOrEqual(320);
});

it("exposes the full Left key for touch after tabbing from Down at 320 pixels", async () => {
  const { view, received } = await phone();
  const down = view.getByRole("button", { name: "Down", exact: true }).element();
  if (!(down instanceof HTMLButtonElement)) throw new Error("Expected the Down key");
  down.focus();
  await userEvent.keyboard("{Tab}");
  const left = view.getByRole("button", { name: "Left", exact: true });
  await expect.element(left).toHaveFocus();
  const rect = left.element().getBoundingClientRect();
  const y = rect.top + rect.height / 2;
  for (const offset of [1, rect.width / 2, rect.width - 1]) {
    expect(document.elementFromPoint(rect.left + offset, y)).toBe(left.element());
  }
  const touched = document.elementFromPoint(rect.left + rect.width / 2, y);
  if (!(touched instanceof HTMLElement)) throw new Error("Expected a touch target");
  await userEvent.click(touched);
  await expect.poll(() => received).toEqual(["\u001b[D"]);
});

it("keeps provisional IME text out of the receiving pane while Ctrl is held", async () => {
  const { view, command, received } = await phone();
  const ctrl = view.getByRole("button", { name: /^Ctrl/u });
  await ctrl.click();
  const input = command.element();
  if (!(input instanceof HTMLInputElement)) throw new Error("Expected the command field");
  for (const text of ["c", ""]) {
    Reflect.set(HTMLInputElement.prototype, "value", text, input);
    input.dispatchEvent(
      new InputEvent("input", {
        bubbles: true,
        data: text,
        inputType: "insertCompositionText",
        isComposing: true,
      }),
    );
  }
  await expect.element(ctrl).toHaveAttribute("aria-pressed", "mixed");
  expect(received).toEqual([]);
  await userEvent.keyboard("c");
  await expect.poll(() => received).toEqual(["\u0003"]);
  await expect.element(ctrl).toHaveAttribute("aria-pressed", "false");
});

it("submits the composer as a paste to the named pane after confirmation", async () => {
  const { view, received, output, terminal } = await phone();
  output("\u001b[?2004h");
  await expect.poll(() => terminal.terminal.modes.bracketedPasteMode).toBe(true);
  await view.getByRole("button", { name: "Expand input" }).click();
  const editor = view.getByRole("textbox", { name: "Home on This computer" });
  await editor.fill("echo first\necho second");
  await view.getByRole("button", { name: "Send to terminal" }).click();
  const ask = view.getByRole("dialog");
  await expect.element(ask).toBeVisible();
  expect(received).toEqual([]);
  await ask.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect.element(editor).toHaveValue("echo first\necho second");
  await expect.element(editor).toHaveFocus();
  expect(received).toEqual([]);
  await view.getByRole("button", { name: "Send to terminal" }).click();
  await ask.getByRole("button", { name: "Paste", exact: true }).click();
  await expect.poll(() => received.join("")).toBe("\u001b[200~echo first\recho second\u001b[201~");
});

function localSpeechFixture() {
  class Speech extends EventTarget {
    static available = vi.fn<() => Promise<string>>();
    #local = false;
    get processLocally() {
      return this.#local;
    }
    set processLocally(local: boolean) {
      this.#local = local;
    }
    lang = "";
    start = vi.fn<() => void>();
    stop = vi.fn<() => void>();
    abort = vi.fn<() => void>();
    constructor() {
      super();
      engines.push(this);
    }
    result(transcript: string, isFinal = true) {
      this.dispatchEvent(
        Object.assign(new Event("result"), {
          resultIndex: 0,
          results: [{ isFinal, 0: { transcript } }],
        }),
      );
    }
  }
  const engines: Speech[] = [];
  vi.stubGlobal("SpeechRecognition", Speech);
  return { engines, available: Speech.available };
}

it("waits for dictation to finish after Stop before sending the complete draft", async () => {
  const { engines, available } = localSpeechFixture();
  try {
    const { view, received } = await phone();
    await view.getByRole("button", { name: "Expand input" }).click();
    const dictate = view.getByRole("button", { name: "Dictate on device" });
    await expect.element(dictate).toBeVisible();
    expect(available).not.toHaveBeenCalled();
    expect(engines).toHaveLength(0);
    const draft = view.getByPlaceholder("Type a command");
    await draft.fill("first");
    await dictate.click();
    const engine = engines[0]!;
    expect(engine.processLocally).toBe(true);
    expect(engine.lang).toBe("");
    expect(engine.start).toHaveBeenCalledOnce();
    const send = view.getByRole("button", { name: "Send to terminal" });
    await expect.element(send).toBeDisabled();
    await view.getByRole("button", { name: "Stop dictation" }).click();
    expect(engine.stop).toHaveBeenCalledOnce();
    engine.dispatchEvent(new Event("start"));
    expect(engine.stop).toHaveBeenCalledTimes(2);
    // A submit from the form must obey the same pending-recognition check as a tap.
    send.element().closest("form")!.requestSubmit();
    expect(received).toEqual([]);
    engine.result("partial", false);
    engine.result("final");
    await expect.element(draft).toHaveValue("first final");
    await expect.element(send).toBeDisabled();
    engine.dispatchEvent(new Event("end"));
    await expect.element(send).toBeEnabled();
    expect(received).toEqual([]);
    await send.click();
    await expect.poll(() => received).toEqual(["first final"]);
  } finally {
    vi.unstubAllGlobals();
  }
});

it("keeps the confirmed draft and releases the microphone while the phone is hidden", async () => {
  const { engines } = localSpeechFixture();
  const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
  try {
    const { view, received } = await phone();
    await view.getByRole("button", { name: "Expand input" }).click();
    const draft = view.getByPlaceholder("Type a command");
    const dictate = view.getByRole("button", { name: "Dictate on device" });
    await dictate.click();
    const pending = engines[0]!;
    pending.result("kept");
    await expect.element(draft).toHaveValue("kept");
    visibility.mockReturnValue("hidden");
    document.dispatchEvent(new Event("visibilitychange"));
    expect(pending.abort).toHaveBeenCalledOnce();
    pending.result("background");
    pending.dispatchEvent(new Event("start"));
    expect(pending.abort).toHaveBeenCalledTimes(2);
    visibility.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));
    await expect.element(dictate).toBeVisible();
    expect(engines).toHaveLength(1);
    await expect.element(draft).toHaveValue("kept");
    await dictate.click();
    pending.dispatchEvent(new Event("end"));
    const current = engines[1]!;
    current.result("fresh");
    current.dispatchEvent(new Event("end"));
    expect(received).toEqual([]);
    await view.getByRole("button", { name: "Send to terminal" }).click();
    await expect.poll(() => received).toEqual(["kept fresh"]);
  } finally {
    visibility.mockRestore();
    vi.unstubAllGlobals();
  }
});

it("aborts a late microphone start after Back and pastes a dictated compact draft once", async () => {
  const { engines } = localSpeechFixture();
  try {
    const { view, command, received, output, terminal } = await phone();
    output("\u001b[?2004h");
    await expect.poll(() => terminal.terminal.modes.bracketedPasteMode).toBe(true);
    const expand = view.getByRole("button", { name: "Expand input" });
    const back = view.getByRole("button", { name: "Back to Terminal" });
    const dictate = view.getByRole("button", { name: "Dictate on device" });
    await expand.click();
    await dictate.click();
    const pending = engines[0]!;
    await back.click();
    expect(pending.abort).toHaveBeenCalledOnce();
    await expand.click();
    await dictate.click();
    const current = engines[1]!;
    pending.dispatchEvent(new Event("start"));
    expect(pending.abort).toHaveBeenCalledTimes(2);
    pending.result("stale");
    pending.dispatchEvent(new Event("end"));
    expect(current.abort).not.toHaveBeenCalled();
    current.dispatchEvent(new Event("start"));
    current.result("pwd");
    await expect.element(view.getByPlaceholder("Type a command")).toHaveValue("pwd");
    await back.click();
    expect(current.abort).toHaveBeenCalledOnce();
    current.result("late");
    await expect.element(command).toHaveFocus();
    await expect.element(command).toHaveValue("pwd");
    expect(received).toEqual([]);
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => received).toEqual(["\u001b[200~pwd\u001b[201~"]);
    await expect.element(command).toHaveValue("");
    await command.fill("echo typed");
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => received).toEqual(["\u001b[200~pwd\u001b[201~", "echo typed", "\r"]);
  } finally {
    vi.unstubAllGlobals();
  }
});

it("keeps the dictated draft when compact Ctrl consumes a keyboard replacement", async () => {
  const { engines } = localSpeechFixture();
  try {
    const { view, command, received, output, terminal } = await phone();
    output("\u001b[?2004h");
    await expect.poll(() => terminal.terminal.modes.bracketedPasteMode).toBe(true);
    await view.getByRole("button", { name: "Expand input" }).click();
    await view.getByRole("button", { name: "Dictate on device" }).click();
    const engine = engines[0]!;
    engine.result("pwd");
    engine.dispatchEvent(new Event("end"));
    await view.getByRole("button", { name: "Back to Terminal" }).click();
    await view.getByRole("button", { name: /^Ctrl/u }).click();
    const input = command.element();
    if (!(input instanceof HTMLInputElement)) throw new Error("Expected the compact command input");
    input.select();
    Reflect.set(HTMLInputElement.prototype, "value", "a", input);
    input.dispatchEvent(
      new InputEvent("input", { bubbles: true, inputType: "insertText", data: "a" }),
    );
    await expect.element(command).toHaveValue("pwd");
    await expect.poll(() => received).toEqual(["\u0001"]);
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => received).toEqual(["\u0001", "\u001b[200~pwd\u001b[201~"]);
  } finally {
    vi.unstubAllGlobals();
  }
});

it.each(["expanded", "compact"] as const)(
  "distinguishes a full keyboard replacement from a partial edit in the %s field",
  async (mode) => {
    const { engines } = localSpeechFixture();
    try {
      const { view, command, received, output, terminal } = await phone();
      output("\u001b[?2004h");
      await expect.poll(() => terminal.terminal.modes.bracketedPasteMode).toBe(true);
      const expand = view.getByRole("button", { name: "Expand input" });
      const back = view.getByRole("button", { name: "Back to Terminal" });
      const draft = view.getByPlaceholder("Type a command");
      const expected: string[] = [];
      async function checkEdit(
        spoken: string,
        start: number,
        replacement: string,
        written: string[],
      ) {
        await expand.click();
        await view.getByRole("button", { name: "Dictate on device" }).click();
        const engine = engines.at(-1)!;
        engine.result(spoken);
        engine.dispatchEvent(new Event("end"));
        await expect.element(draft).toHaveValue(spoken);
        if (mode === "compact") await back.click();
        const input = (mode === "expanded" ? draft : command).element();
        if (!(input instanceof HTMLTextAreaElement || input instanceof HTMLInputElement))
          throw new Error("Expected an editable command field");
        input.focus();
        input.setSelectionRange(start, spoken.length);
        await userEvent.keyboard(replacement);
        if (mode === "expanded") await back.click();
        await expect.element(command).toHaveValue(spoken.slice(0, start) + replacement);
        expect(received).toEqual(expected);
        await userEvent.keyboard("{Enter}");
        expected.push(...written);
        await expect.poll(() => received).toEqual(expected);
      }
      await checkEdit("pwd", 1, "art", ["\u001b[200~part\u001b[201~"]);
      await checkEdit("pwd", 0, "echo typed", ["echo typed", "\r"]);
      await checkEdit("x", 0, "x", ["x", "\r"]);
    } finally {
      vi.unstubAllGlobals();
    }
  },
);

async function undoKeyboardReplacement(editor: HTMLTextAreaElement) {
  await userEvent.keyboard("x");
  await expect.element(editor).toHaveValue("x");
  await userEvent.keyboard("{Control>}z{/Control}");
  await expect.element(editor).toHaveValue("spoken");
}

async function commitImeReplacement(editor: HTMLTextAreaElement) {
  const ime = cdp();
  await ime.send("Input.imeSetComposition", { text: "ty", selectionStart: 2, selectionEnd: 2 });
  await expect.element(editor).toHaveValue("ty");
  await ime.send("Input.insertText", { text: "typed" });
  await expect.element(editor).toHaveValue("typed");
}

async function undoImeReplacement(editor: HTMLTextAreaElement) {
  await commitImeReplacement(editor);
  await userEvent.keyboard("{Control>}z{/Control}");
  await expect.element(editor).toHaveValue("spoken");
}

function restoreEditGroup(
  editor: HTMLTextAreaElement,
  action: "historyUndo" | "historyRedo",
  value: string,
) {
  // Chromium can group successive Backspaces into one edit. Reproduce that input
  // boundary even when the host keyboard splits the deletions into smaller groups.
  Reflect.set(HTMLTextAreaElement.prototype, "value", value, editor);
  editor.setSelectionRange(value.length, value.length);
  editor.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: action }));
}

async function backspaceThenType(editor: HTMLTextAreaElement) {
  editor.setSelectionRange(editor.value.length, editor.value.length);
  await userEvent.keyboard("{Backspace}".repeat(editor.value.length));
  await expect.element(editor).toHaveValue("");
  await userEvent.keyboard("x");
  await expect.element(editor).toHaveValue("x");
}

async function backspaceThenUndoTyping(editor: HTMLTextAreaElement) {
  await backspaceThenType(editor);
  await userEvent.keyboard("{Control>}z{/Control}");
  await expect.element(editor).toHaveValue("");
}

async function undoGroupedBackspaces(editor: HTMLTextAreaElement) {
  await backspaceThenUndoTyping(editor);
  restoreEditGroup(editor, "historyUndo", "spoken");
  await expect.element(editor).toHaveValue("spoken");
}

async function backspaceThenTypePrefix(editor: HTMLTextAreaElement) {
  editor.setSelectionRange(editor.value.length, editor.value.length);
  await userEvent.keyboard("{Backspace}sx");
  await expect.element(editor).toHaveValue("sx");
}

async function undoNativeReplacementGroup(editor: HTMLTextAreaElement | HTMLInputElement) {
  editor.focus();
  editor.setSelectionRange(editor.value.length, editor.value.length);
  // Chromium groups these editing commands with the Backspace. The distinct
  // original in the control case proves Undo reached the start of that group.
  expect(document.execCommand("delete")).toBe(true);
  expect(editor.value).toBe("");
  expect(document.execCommand("insertText", false, "s")).toBe(true);
  expect(editor.value).toBe("s");
  expect(document.execCommand("insertText", false, "x")).toBe(true);
  expect(editor.value).toBe("sx");
  expect(document.execCommand("undo")).toBe(true);
  await expect.element(editor).not.toHaveValue("sx");
}

async function exceedEditCount(editor: HTMLTextAreaElement) {
  await userEvent.keyboard("x".repeat(33));
  await expect.element(editor).toHaveValue("x".repeat(33));
  restoreEditGroup(editor, "historyUndo", "spoken");
}

async function replaceOversizedDictation(editor: HTMLTextAreaElement) {
  await userEvent.keyboard("x");
  await expect.element(editor).toHaveValue("x");
  restoreEditGroup(editor, "historyUndo", "s".repeat(2049));
}

it.each([
  {
    action: "native grouped Undo when the typed prefix matches the original dictation",
    spoken: "s",
    edit: undoNativeReplacementGroup,
    value: "s",
    writes: ["\u001b[200~s\u001b[201~"],
  },
  {
    action: "native grouped Undo with a distinct original dictation",
    spoken: "q",
    edit: undoNativeReplacementGroup,
    value: "q",
    writes: ["\u001b[200~q\u001b[201~"],
  },
  {
    action: "a grouped Undo back to dictation that matches an intermediate typed prefix",
    spoken: "s",
    edit: async (editor: HTMLTextAreaElement) => {
      await backspaceThenTypePrefix(editor);
      restoreEditGroup(editor, "historyUndo", "s");
    },
    value: "s",
    writes: ["\u001b[200~s\u001b[201~"],
  },
  {
    action: "Undo to an intermediate typed prefix distinct from dictation",
    spoken: "d",
    edit: async (editor: HTMLTextAreaElement) => {
      await backspaceThenTypePrefix(editor);
      restoreEditGroup(editor, "historyUndo", "s");
    },
    value: "s",
    writes: ["s", "\r"],
  },
  {
    action: "grouped Undo beyond the edit count budget",
    edit: exceedEditCount,
    value: "spoken",
    writes: ["\u001b[200~spoken\u001b[201~"],
  },
  {
    action: "grouped Redo after the edit count budget was exhausted",
    edit: async (editor: HTMLTextAreaElement) => {
      await exceedEditCount(editor);
      await expect.element(editor).toHaveValue("spoken");
      restoreEditGroup(editor, "historyRedo", "x".repeat(33));
    },
    value: "x".repeat(33),
    writes: ["\u001b[200~" + "x".repeat(33) + "\u001b[201~"],
  },
  {
    action: "grouped Undo beyond the retained text budget",
    spoken: "s".repeat(2049),
    edit: replaceOversizedDictation,
    value: "s".repeat(2049),
    writes: ["\u001b[200~" + "s".repeat(2049) + "\u001b[201~"],
  },
  {
    action: "grouped Redo after the retained text budget was exhausted",
    spoken: "s".repeat(2049),
    edit: async (editor: HTMLTextAreaElement) => {
      await replaceOversizedDictation(editor);
      await expect.element(editor).toHaveValue("s".repeat(2049));
      restoreEditGroup(editor, "historyRedo", "x");
    },
    value: "x",
    writes: ["\u001b[200~x\u001b[201~"],
  },
  {
    action: "a fresh keyboard replacement after exhausting the retained text budget",
    spoken: "s".repeat(2049),
    edit: async (editor: HTMLTextAreaElement) => {
      await replaceOversizedDictation(editor);
      editor.select();
      await userEvent.keyboard("typed");
    },
    value: "typed",
    writes: ["typed", "\r"],
  },
  {
    action: "Undo",
    edit: undoKeyboardReplacement,
    value: "spoken",
    writes: ["\u001b[200~spoken\u001b[201~"],
  },
  {
    action: "Redo",
    edit: async (editor: HTMLTextAreaElement) => {
      await undoKeyboardReplacement(editor);
      await userEvent.keyboard("{Control>}{Shift>}z{/Shift}{/Control}");
    },
    value: "x",
    writes: ["x", "\r"],
  },
  {
    action: "native Undo of consecutive Backspaces",
    edit: async (editor: HTMLTextAreaElement) => {
      await backspaceThenUndoTyping(editor);
      await userEvent.keyboard("{Control>}z{/Control}".repeat("spoken".length));
    },
    value: "spoken",
    writes: ["\u001b[200~spoken\u001b[201~"],
  },
  {
    action: "Undo of grouped Backspaces",
    edit: undoGroupedBackspaces,
    value: "spoken",
    writes: ["\u001b[200~spoken\u001b[201~"],
  },
  {
    action: "grouped Undo after retyping the spoken prefix",
    edit: async (editor: HTMLTextAreaElement) => {
      editor.setSelectionRange(editor.value.length, editor.value.length);
      await userEvent.keyboard("{Backspace}".repeat(editor.value.length));
      await expect.element(editor).toHaveValue("");
      await userEvent.keyboard("spokeny");
      await expect.element(editor).toHaveValue("spokeny");
      restoreEditGroup(editor, "historyUndo", "spoken");
    },
    value: "spoken",
    writes: ["\u001b[200~spoken\u001b[201~"],
  },
  {
    action: "Undo of Backspaces grouped with replacement typing",
    edit: async (editor: HTMLTextAreaElement) => {
      await backspaceThenType(editor);
      restoreEditGroup(editor, "historyUndo", "spoken");
    },
    value: "spoken",
    writes: ["\u001b[200~spoken\u001b[201~"],
  },
  {
    action: "Redo of Backspaces grouped with replacement typing",
    edit: async (editor: HTMLTextAreaElement) => {
      await backspaceThenType(editor);
      restoreEditGroup(editor, "historyUndo", "spoken");
      await expect.element(editor).toHaveValue("spoken");
      restoreEditGroup(editor, "historyRedo", "x");
    },
    value: "x",
    writes: ["x", "\r"],
  },
  {
    action: "Redo of grouped Backspaces and the typed replacement",
    edit: async (editor: HTMLTextAreaElement) => {
      await undoGroupedBackspaces(editor);
      restoreEditGroup(editor, "historyRedo", "");
      await expect.element(editor).toHaveValue("");
      restoreEditGroup(editor, "historyRedo", "x");
    },
    value: "x",
    writes: ["x", "\r"],
  },
  {
    action: "an IME commit",
    edit: commitImeReplacement,
    value: "typed",
    writes: ["typed", "\r"],
  },
  {
    action: "Undo of an IME commit",
    edit: undoImeReplacement,
    value: "spoken",
    writes: ["\u001b[200~spoken\u001b[201~"],
  },
  {
    action: "Redo of an IME commit",
    edit: async (editor: HTMLTextAreaElement) => {
      await undoImeReplacement(editor);
      await userEvent.keyboard("{Control>}{Shift>}z{/Shift}{/Control}");
    },
    value: "typed",
    writes: ["typed", "\r"],
  },
  {
    action: "a second Undo restores a keyboard copy of the spoken words after Redo",
    edit: async (editor: HTMLTextAreaElement) => {
      async function replace(word: string) {
        editor.select();
        await userEvent.keyboard(word);
        await expect.element(editor).toHaveValue(word);
      }
      await replace("x");
      await replace("spoken");
      await replace("y");
      await userEvent.keyboard("{Control>}z{/Control}");
      await expect.element(editor).toHaveValue("spoken");
      await userEvent.keyboard("{Control>}{Shift>}z{/Shift}{/Control}");
      await expect.element(editor).toHaveValue("y");
      await userEvent.keyboard("{Control>}z{/Control}");
    },
    value: "spoken",
    writes: ["spoken", "\r"],
  },
])(
  "submits the compact draft to the receiving terminal after $action",
  async ({ spoken = "spoken", edit, value, writes }) => {
    const { engines } = localSpeechFixture();
    try {
      const { view, command, received, output, terminal } = await phone();
      output("\u001b[?2004h");
      await expect.poll(() => terminal.terminal.modes.bracketedPasteMode).toBe(true);
      await view.getByRole("button", { name: "Expand input" }).click();
      await view.getByRole("button", { name: "Dictate on device" }).click();
      const engine = engines[0]!;
      engine.result(spoken);
      engine.dispatchEvent(new Event("end"));
      const draft = view.getByRole("textbox", { name: "Home on This computer" });
      await expect.element(draft).toHaveValue(spoken);
      const editor = draft.element();
      if (!(editor instanceof HTMLTextAreaElement)) throw new Error("Expected the expanded editor");
      editor.focus();
      editor.select();
      await edit(editor);
      await expect.element(draft).toHaveValue(value);
      await view.getByRole("button", { name: "Back to Terminal" }).click();
      await expect.element(command).toHaveValue(value);
      expect(received).toEqual([]);
      await userEvent.keyboard("{Enter}");
      await expect.poll(() => received).toEqual(writes);
    } finally {
      vi.unstubAllGlobals();
    }
  },
);

it.each(["s", "q"])(
  "pastes dictated '%s' once after a direct grouped Undo in the compact Command input",
  async (spoken) => {
    const { engines } = localSpeechFixture();
    try {
      const { view, command, received, output, terminal } = await phone();
      output("\u001b[?2004h");
      await expect.poll(() => terminal.terminal.modes.bracketedPasteMode).toBe(true);
      await view.getByRole("button", { name: "Expand input" }).click();
      await view.getByRole("button", { name: "Dictate on device" }).click();
      engines[0]!.result(spoken);
      engines[0]!.dispatchEvent(new Event("end"));
      await view.getByRole("button", { name: "Back to Terminal" }).click();
      await expect.element(command).toHaveValue(spoken);
      const input = command.element();
      if (!(input instanceof HTMLInputElement)) throw new Error("Expected the compact input");
      await undoNativeReplacementGroup(input);
      await expect.element(command).toHaveValue(spoken);
      expect(received).toEqual([]);
      await userEvent.keyboard("{Enter}");
      await expect.poll(() => received).toEqual(["\u001b[200~" + spoken + "\u001b[201~"]);
    } finally {
      vi.unstubAllGlobals();
    }
  },
);

it("takes smart keys only from the live pane's current reported question", async () => {
  const { view, agents, command, received, terminal } = await phone();
  const key = { hostId: null, instance: "plain:1", runtimeId: "pty" };
  agents.restore(key, "codex");
  const session = String(terminal.sessionId);
  const prefix = "Continuer à Montréal\u200e ? ";
  const padding = "春".repeat(4000 - prefix.length);
  const answers = {
    session,
    revision: "1",
    keys: [
      ["y", "Yes"],
      ["n", "Non\u034f merci"],
      ["3", "Later"],
    ] as [string, string][],
  };
  agents.report(key, {
    attached: true,
    activity: "needsInput",
    inputKind: "question",
    source: "osc7501",
    question: prefix + padding + "demain",
  });
  const normal = view.getByRole("toolbar", { name: "Terminal keys" });
  await expect.element(normal).toBeVisible();
  agents.report(key, { answers: { ...answers, session: "another-stream" } });
  await expect.element(normal).toBeVisible();
  agents.report(key, { answers, source: "screen" });
  await expect.element(normal).toBeVisible();
  agents.report(key, { source: "osc7501" });
  const smart = view.getByRole("toolbar", { name: "Agent answers" });
  await expect.element(smart).toBeVisible();
  const question = smart.getByRole("paragraph");
  await expect.element(question).toBeVisible();
  expect(question.element().textContent).toBe(
    "Continuer à Montréal<U+200E> ? " + padding + "… 6 more characters",
  );
  expect(smart.getByRole("button").all()).toHaveLength(4);
  const no = smart.getByRole("button", { name: "n Non<U+034F> merci, answer", exact: true });
  await expect.element(no.getByText("Non<U+034F> merci", { exact: true })).toBeVisible();
  await no.click();
  await expect.element(smart).not.toBeInTheDocument();
  await expect.poll(() => received.join("")).toBe("n");
  await expect.element(command).toBeEnabled();
  await expect.element(normal).toBeVisible();
  agents.report(key, { answers });
  await expect(terminal.answerQuestion(key, answers.revision, "y")).resolves.toBe(false);
  await view.getByRole("button", { name: "More", exact: true }).click();
  await view.getByRole("button", { name: "Terminal", exact: true }).click();
  await expect.element(smart).not.toBeInTheDocument();
  await command.fill("pwd");
  await userEvent.keyboard("{Enter}");
  await normal.getByRole("button", { name: "Esc" }).click();
  await expect.poll(() => received).toEqual(["n", "pwd", "\r", "\u001b"]);
  expect(agents.cancels).toEqual([]);
  agents.report(key, {
    question: "Try again?",
    answers: { session, revision: "2", keys: [["r", "Retry"]] },
  });
  await expect.element(no).not.toBeInTheDocument();
  await smart.getByRole("button", { name: "r Retry, answer" }).click();
  await expect.poll(() => received).toEqual(["n", "pwd", "\r", "\u001b", "r"]);
  await expect.element(normal).toBeVisible();
});

it("keeps Stop reachable beside nine answers at 320 pixels", async () => {
  const { view, agents, terminal } = await phone();
  const key = { hostId: null, instance: "plain:1", runtimeId: "pty" };
  agents.restore(key, "codex");
  const keys: [string, string][] = Array.from({ length: 9 }, (_, i) => [
    String(i + 1),
    i === 0 ? "Long ".repeat(36).trim() : "Continue",
  ]);
  agents.report(key, {
    attached: true,
    activity: "needsInput",
    inputKind: "question",
    source: "osc7501",
    question: "Choose",
    answers: { session: String(terminal.sessionId), revision: "9", keys },
  });
  const toolbar = view.getByRole("toolbar", { name: "Agent answers" });
  const stop = toolbar.getByRole("button", { name: "Stop" });
  await expect.element(stop).toBeVisible();
  const rect = stop.element().getBoundingClientRect();
  expect(rect.right).toBeLessThanOrEqual(320);
  for (const x of [rect.left + 1, rect.right - 1]) {
    expect(stop.element().contains(document.elementFromPoint(x, rect.top + rect.height / 2))).toBe(
      true,
    );
  }
  await expect
    .element(toolbar.getByRole("button", { name: `1 ${keys[0]![1]}, answer` }))
    .toBeVisible();
  await stop.click();
  await expect.poll(() => agents.cancels).toEqual([key]);
});

it("reenables a refused answer on the current screen after returning from More", async () => {
  let refuse: (() => void) | undefined;
  const beforeAnswer = vi.fn<() => Promise<void>>().mockResolvedValue(undefined);
  beforeAnswer.mockImplementationOnce(
    () =>
      new Promise((_, reject) => {
        refuse = () => reject(new Error("Terminal busy"));
      }),
  );
  const { view, agents, received, terminal } = await phone(beforeAnswer);
  const key = { hostId: null, instance: "plain:1", runtimeId: "pty" };
  agents.restore(key, "codex");
  agents.report(key, {
    attached: true,
    activity: "needsInput",
    inputKind: "question",
    source: "osc7501",
    question: "Continue?",
    answers: { session: String(terminal.sessionId), revision: "1", keys: [["y", "Yes"]] },
  });
  const yes = view.getByRole("button", { name: "y Yes, answer" });
  await yes.click();
  await expect.poll(() => typeof refuse).toBe("function");
  await view.getByRole("button", { name: "More", exact: true }).click();
  await view.getByRole("button", { name: "Terminal", exact: true }).click();
  await expect.element(yes).toBeDisabled();
  refuse!();
  await expect.element(yes).toBeEnabled();
  expect(received).toEqual([]);
  await yes.click();
  await expect.poll(() => received).toEqual(["y"]);
  await expect.element(view.getByRole("textbox", { name: "Command" })).toBeEnabled();
});

it("keeps Send above a shortened visual viewport and hides inputs on document tabs", async () => {
  const { view, command } = await phone();
  const viewport = window.visualViewport!;
  const height = vi.spyOn(viewport, "height", "get").mockReturnValue(348);
  try {
    viewport.dispatchEvent(new Event("resize"));
    await command.fill("echo hello");
    const send = view.getByRole("button", { name: "Send", exact: true });
    expect(command.element().getBoundingClientRect().bottom).toBeLessThanOrEqual(348);
    expect(send.element().getBoundingClientRect().bottom).toBeLessThanOrEqual(348);
    await view.getByRole("button", { name: "Expand input" }).click();
    expect(
      view.getByRole("button", { name: "Send to terminal" }).element().getBoundingClientRect()
        .bottom,
    ).toBeLessThanOrEqual(348);
    await view.getByRole("button", { name: "Back to Terminal" }).click();
    shell.workspace.openDiff({ id: "home", host: null, path: "/tmp" }, "notes.txt");
    await expect.element(command).not.toBeInTheDocument();
    const keys = view.getByRole("toolbar", { name: "Terminal keys" });
    await expect.element(keys).not.toBeInTheDocument();
    shell.workspace.newTab({ ...HOME_TERMINAL, kind: "preview" });
    await expect.element(keys).not.toBeInTheDocument();
  } finally {
    height.mockRestore();
    viewport.dispatchEvent(new Event("resize"));
  }
});

it("sends a command on a production host and masked input as keys without a dialog", async () => {
  const { view, command, received, terminal } = await phone(undefined, true);
  expect(terminal.prod).toBe(true);
  const commandBounds = command.element().getBoundingClientRect();
  expect(Math.min(commandBounds.width, commandBounds.height)).toBeGreaterThanOrEqual(44);
  await command.fill("sudo demo");
  await userEvent.keyboard("{Enter}");
  const password = view.getByLabelText("Password", { exact: true });
  await expect.element(password).toHaveAttribute("type", "password");
  const passwordBounds = password.element().getBoundingClientRect();
  expect(Math.min(passwordBounds.width, passwordBounds.height)).toBeGreaterThanOrEqual(44);
  expect(received).toEqual(["sudo demo", "\r"]);
  await expect.element(view.getByRole("button", { name: "Expand input" })).toBeDisabled();
  await password.fill("fixture");
  await view.getByRole("button", { name: "Send", exact: true }).click();
  await expect.poll(() => received).toEqual(["sudo demo", "\r", "fixture", "\r"]);
  await expect.element(command).toHaveValue("");
  await expect.element(view.getByRole("dialog")).not.toBeInTheDocument();
});
