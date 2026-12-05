// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { syntaxTree } from "@codemirror/language";
import { EditorView } from "@codemirror/view";
import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { page, userEvent } from "vitest/browser";

import { AppShell } from "@/app/shell.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeForwards } from "@/ipc/fake-forwards.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeProjectFilesClient } from "@/ipc/fake-project-files.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { InspectorClient } from "@/ipc/inspector.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";

import type * as Chunk from "./codemirror.ts";
import { EditorStore, type EditorFiles, type Navigator, type OpenRequest } from "./editor-store.ts";
import { EditorPane } from "./EditorPane.tsx";

const shells: AppShell[] = [];
afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
});

const SOURCE = "function a() {\n  if (b) {\n    c();\n  }\n}\n";

async function fixture(load?: () => Promise<typeof Chunk>) {
  const files = new FakeProjectFilesClient();
  await files.create("p", "src", "dir");
  await files.write("p", "src/app.ts", SOURCE);
  await files.write("p", "src/main.py", "def f():");
  await files.write("p", "notes.txt", "list (");
  await files.write("p", "locked.txt", "fixed\n");
  await files.write("p", "image.bin", "a\u0000b");
  await files.write("p", "big.log", "x".repeat(10 * 1024 * 1024 + 1));
  await files.write("q", "other.txt", "other project\n");
  const client: EditorFiles = {
    read: vi.fn<InspectorClient["read"]>(async (project, path) => {
      const read = await files.read(project, path);
      // A file whose mode lets no one write.
      return path === "locked.txt" ? { ...read, entry: { ...read.entry, mode: 0o444 } } : read;
    }),
    readRange: (project, path, offset, length) => files.readRange(project, path, offset, length),
    write: vi.fn<InspectorClient["write"]>((project, _scope, path, text) =>
      files.write(project, path, text),
    ),
  };
  const shell = new AppShell({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    forwards: fakeForwards((_host, rule) => rule),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(shell);
  const store = new EditorStore(load);
  const request = (path: string, projectId = "p"): OpenRequest => ({
    projectId,
    projectName: projectId === "p" ? "Work" : "Other",
    host: "This computer",
    scope: { host: null, root: `/${projectId}`, context: "test" },
    files: client,
    path,
  });
  const text = async (path: string, projectId = "p") => {
    const read = await files.read(projectId, path);
    return read.kind === "text" ? new TextDecoder().decode(read.bytes) : undefined;
  };
  return { files, client, shell, store, request, text };
}

type Fixture = Awaited<ReturnType<typeof fixture>>;

function Mounted({ f, projectId = "p" }: { f: Fixture; projectId?: string }) {
  return (
    <>
      <div style={{ position: "relative", width: 640, height: 360 }}>
        <EditorPane store={f.store} projectId={projectId} shell={f.shell} />
      </div>
      <button type="button">After the editor</button>
    </>
  );
}

const textbox = (path: string) => page.getByRole("textbox", { name: `Edit ${path}` });

/** The CodeMirror view the store mounted, found from its DOM as a test may. */
async function viewOf(path: string): Promise<EditorView> {
  await expect.element(textbox(path)).toBeVisible();
  const content = textbox(path).element();
  const view = content instanceof HTMLElement ? EditorView.findFromDOM(content) : null;
  if (!view) throw new Error("no editor view");
  return view;
}

/** Puts the cursor at the end of the text and focuses it. */
async function toEnd(path: string): Promise<EditorView> {
  const view = await viewOf(path);
  view.focus();
  view.dispatch({ selection: { anchor: view.state.doc.length } });
  return view;
}

const mod = () => (navigator.platform.startsWith("Mac") ? "Meta" : "Control");

it("opens a file over the work area with its language and facts in the status bar", async () => {
  const f = await fixture();
  const view = await render(<Mounted f={f} />);
  f.store.open(f.request("src/app.ts"));
  const editor = page.getByRole("region", { name: "Editor: src/app.ts" });
  await expect.element(textbox("src/app.ts")).toBeVisible();
  await expect.element(textbox("src/app.ts")).toHaveFocus();
  const crumbs = editor.getByRole("navigation", { name: "File location" });
  await expect.element(crumbs).toHaveTextContent("This computerWorksrcapp.ts");
  const status = editor.getByLabelText("Editor status");
  await expect.element(status).toHaveTextContent("TypeScriptLn 1, Col 1Spaces: 2UTF-8LF");
  await expect.element(editor.getByText("Saved", { exact: true })).toBeVisible();
  // The grammar arrived: a keyword is coloured apart from plain text.
  await expect
    .poll(() => {
      const keyword = [...view.container.querySelectorAll(".cm-line span")].find(
        (span) => span.textContent === "function",
      );
      const content = view.container.querySelector(".cm-content");
      return Boolean(
        keyword && content && getComputedStyle(keyword).color !== getComputedStyle(content).color,
      );
    })
    .toBe(true);
  const cm = await viewOf("src/app.ts");
  cm.dispatch({ selection: { anchor: SOURCE.indexOf("c();") + 2 } });
  await expect.element(status).toMatchTextContent("Ln 3, Col 7");
});

it("never holds the text in a store snapshot or in React state", async () => {
  const f = await fixture();
  const view = await render(<Mounted f={f} />);
  f.store.open(f.request("src/app.ts"));
  await toEnd("src/app.ts");
  await userEvent.keyboard("zebraMarker42");
  await expect.element(page.getByText("Unsaved", { exact: true })).toBeVisible();
  const typed = "zebraMarker42";
  // The probe can see the text where it is: in the editor's DOM.
  expect(view.container.querySelector(".cm-content")?.textContent).toContain(typed);
  const snapshot = JSON.stringify(f.store.getSnapshot(), (_key, value: unknown) =>
    value instanceof Map || value instanceof Set ? [...value] : value,
  );
  expect(snapshot).toContain("src/app.ts");
  expect(snapshot).not.toContain(typed);
  expect(snapshot).not.toContain("if (b)");
  const held = reactValues(view.container);
  expect(held.length).toBeGreaterThan(20);
  expect(held.filter((s) => s.includes(typed) || s.includes("if (b)"))).toEqual([]);
});

it("Enter keeps the indent and adds a level after an opener, by the file's language", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("src/app.ts"));
  const ts = await viewOf("src/app.ts");
  await expect.poll(() => syntaxTree(ts.state).length).toBeGreaterThan(0);
  ts.focus();
  ts.dispatch({ selection: { anchor: SOURCE.indexOf("if (b) {") + "if (b) {".length } });
  await userEvent.keyboard("{Enter}x");
  expect(ts.state.doc.line(3).text).toBe("    x");
  await userEvent.keyboard("{Enter}y");
  expect(ts.state.doc.line(4).text).toBe("    y");

  void f.store.close("p");
  await expect.element(page.getByRole("dialog")).toBeVisible();
  await page.getByRole("button", { name: "Discard" }).click();
  // Python opens a level after a colon: only its grammar knows that.
  f.store.open(f.request("src/main.py"));
  const py = await toEnd("src/main.py");
  await expect.poll(() => syntaxTree(py.state).length).toBeGreaterThan(0);
  await userEvent.keyboard("{Enter}z");
  await expect.poll(() => py.state.doc.toString()).toBe("def f():\n    z");

  void f.store.close("p");
  await page.getByRole("button", { name: "Discard" }).click();
  // Plain text has no grammar: a bracket at the end of the line opens a level.
  f.store.open(f.request("notes.txt"));
  const plain = await toEnd("notes.txt");
  await userEvent.keyboard("{Enter}item{Enter}");
  expect(plain.state.doc.toString()).toBe("list (\n  item\n  ");
});

it("Escape then Tab moves focus out; Tab alone indents", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("notes.txt"));
  const view = await toEnd("notes.txt");
  await userEvent.keyboard("{Tab}");
  expect(view.state.doc.toString()).toBe("list (  ");
  await expect.element(textbox("notes.txt")).toHaveFocus();
  await userEvent.keyboard("{Escape}{Tab}");
  await expect.element(page.getByRole("button", { name: "After the editor" })).toHaveFocus();
  expect(view.state.doc.toString()).toBe("list (  ");
});

it("closing with unsaved text asks Keep editing, Discard, or Save and close", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  const focusPane = vi.spyOn(f.shell, "focusActivePane");
  f.store.open(f.request("src/app.ts"));
  await toEnd("src/app.ts");
  await userEvent.keyboard("// kept");
  const close = page.getByRole("button", { name: "Close", exact: true });

  await close.click();
  const dialog = page.getByRole("dialog", { name: "Unsaved changes in app.ts" });
  await expect.element(dialog).toBeVisible();
  await expect.element(dialog).toMatchTextContent("This computer: src/app.ts");
  await expect.element(dialog.getByRole("button", { name: "Keep editing" })).toHaveFocus();
  await dialog.getByRole("button", { name: "Keep editing" }).click();
  await expect.element(dialog).not.toBeInTheDocument();
  await expect.element(textbox("src/app.ts")).toHaveFocus();
  expect((await viewOf("src/app.ts")).state.doc.toString()).toBe(`${SOURCE}// kept`);

  // A failed save keeps the editor open, with the text.
  vi.mocked(f.client.write).mockRejectedValueOnce(
    new SessionCommandError({ code: "unavailable", message: "The preview scope changed." }),
  );
  await close.click();
  await dialog.getByRole("button", { name: "Save and close" }).click();
  await expect
    .element(page.getByRole("alert"))
    .toMatchTextContent("The preview scope changed. Your edits are kept.");
  await expect.element(page.getByText("Not saved", { exact: true })).toBeVisible();
  expect((await viewOf("src/app.ts")).state.doc.toString()).toBe(`${SOURCE}// kept`);
  expect(await f.text("src/app.ts")).toBe(SOURCE);

  await close.click();
  await dialog.getByRole("button", { name: "Save and close" }).click();
  await expect
    .element(page.getByRole("region", { name: "Editor: src/app.ts" }))
    .not.toBeInTheDocument();
  expect(await f.text("src/app.ts")).toBe(`${SOURCE}// kept`);
  expect(focusPane).toHaveBeenCalledTimes(1);

  f.store.open(f.request("src/app.ts"));
  await toEnd("src/app.ts");
  await userEvent.keyboard(" dropped");
  await close.click();
  await dialog.getByRole("button", { name: "Discard" }).click();
  await expect
    .element(page.getByRole("region", { name: "Editor: src/app.ts" }))
    .not.toBeInTheDocument();
  expect(await f.text("src/app.ts")).toBe(`${SOURCE}// kept`);
  expect(f.client.write).toHaveBeenCalledTimes(2);
  expect(focusPane).toHaveBeenCalledTimes(2);

  // Nothing unsaved: Back closes at once.
  f.store.open(f.request("notes.txt"));
  await expect.element(textbox("notes.txt")).toBeVisible();
  await page.getByRole("button", { name: "Back to terminal" }).click();
  await expect
    .element(page.getByRole("region", { name: "Editor: notes.txt" }))
    .not.toBeInTheDocument();
  expect(focusPane).toHaveBeenCalledTimes(3);
});

it("Save and close keeps the editor, and the text, when more is typed while it writes", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  const focusPane = vi.spyOn(f.shell, "focusActivePane");
  let finish!: () => void;
  vi.mocked(f.client.write).mockImplementationOnce(
    (project, _scope, path, text) =>
      new Promise((resolve) => {
        finish = () => resolve(f.files.write(project, path, text));
      }),
  );
  f.store.open(f.request("src/app.ts"));
  await toEnd("src/app.ts");
  await userEvent.keyboard("// one");
  await page.getByRole("button", { name: "Close", exact: true }).click();
  await page.getByRole("button", { name: "Save and close" }).click();
  await expect.element(page.getByText("Saving", { exact: true })).toBeVisible();
  // The write is slow; the user goes on typing.
  await toEnd("src/app.ts");
  await userEvent.keyboard(" two");
  finish();
  await expect.element(page.getByText("Unsaved", { exact: true })).toBeVisible();
  expect(await f.text("src/app.ts")).toBe(`${SOURCE}// one`);
  expect((await viewOf("src/app.ts")).state.doc.toString()).toBe(`${SOURCE}// one two`);
  await expect.element(textbox("src/app.ts")).toHaveFocus();
  expect(focusPane).not.toHaveBeenCalled();

  // The same while opening another file: the other file waits for the next open.
  let again!: () => void;
  vi.mocked(f.client.write).mockImplementationOnce(
    (project, _scope, path, text) =>
      new Promise((resolve) => {
        again = () => resolve(f.files.write(project, path, text));
      }),
  );
  f.store.open(f.request("notes.txt"));
  await page.getByRole("button", { name: "Save and close" }).click();
  await toEnd("src/app.ts");
  await userEvent.keyboard(" three");
  again();
  await expect.element(page.getByText("Unsaved", { exact: true })).toBeVisible();
  expect(f.store.getSnapshot().docs.get("p")?.path).toBe("src/app.ts");
  expect(await f.text("src/app.ts")).toBe(`${SOURCE}// one two`);
  expect((await viewOf("src/app.ts")).state.doc.toString()).toBe(`${SOURCE}// one two three`);
});

it("an Undo during a slow save: Close and another open wait for the write, then ask", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  const focusPane = vi.spyOn(f.shell, "focusActivePane");
  const releases: (() => void)[] = [];
  vi.mocked(f.client.write).mockImplementation(
    (project, _scope, path, text) =>
      new Promise((resolve) => {
        releases.push(() => resolve(f.files.write(project, path, text)));
      }),
  );
  f.store.open(f.request("notes.txt"));
  await toEnd("notes.txt");
  await userEvent.keyboard(")");
  await userEvent.keyboard(`{${mod()}>}s{/${mod()}}`);
  await expect.element(page.getByText("Saving", { exact: true })).toBeVisible();
  // The user takes the edit back while it writes: the text is the saved one again.
  await userEvent.keyboard(`{${mod()}>}z{/${mod()}}`);
  expect((await viewOf("notes.txt")).state.doc.toString()).toBe("list (");

  // Close waits for the write; the editor stays meanwhile.
  await page.getByRole("button", { name: "Close", exact: true }).click();
  await expect.element(textbox("notes.txt")).toBeVisible();
  // The write lands the edit the user undid, so the text now differs from the file: it asks.
  releases.shift()?.();
  const dialog = page.getByRole("dialog", { name: "Unsaved changes in notes.txt" });
  await expect.element(dialog).toBeVisible();
  expect(await f.text("notes.txt")).toBe("list ()");
  await dialog.getByRole("button", { name: "Save and close" }).click();
  await expect.poll(() => releases.length).toBe(1);
  releases.shift()?.();
  await expect.element(textbox("notes.txt")).not.toBeInTheDocument();
  expect(await f.text("notes.txt")).toBe("list (");
  expect(focusPane).toHaveBeenCalled();

  // The same with another file asked to open: it waits, then the question names it.
  f.store.open(f.request("src/app.ts"));
  await toEnd("src/app.ts");
  await userEvent.keyboard("// gone");
  await userEvent.keyboard(`{${mod()}>}s{/${mod()}}`);
  await expect.element(page.getByText("Saving", { exact: true })).toBeVisible();
  await userEvent.keyboard(`{${mod()}>}z{/${mod()}}`);
  f.store.open(f.request("notes.txt"));
  expect(f.store.getSnapshot().docs.get("p")?.path).toBe("src/app.ts");
  releases.shift()?.();
  await expect
    .element(page.getByRole("dialog", { name: "Unsaved changes in app.ts" }))
    .toMatchTextContent("Opening notes.txt without saving drops your edits.");
  expect(await f.text("src/app.ts")).toBe(`${SOURCE}// gone`);
  expect((await viewOf("src/app.ts")).state.doc.toString()).toBe(SOURCE);
});

it.each(["clean", "edited", "failed"] as const)(
  "honors a file selection after Close during a %s deferred save",
  async (outcome) => {
    const f = await fixture();
    await render(<Mounted f={f} />);
    f.store.open(f.request("notes.txt"));
    const view = await toEnd("notes.txt");
    await userEvent.keyboard("A");
    let finish!: () => void;
    vi.mocked(f.client.write).mockImplementationOnce(
      (project, _scope, path, text) =>
        new Promise((resolve, reject) => {
          finish = () =>
            outcome === "failed"
              ? reject(new Error("Write failed"))
              : resolve(f.files.write(project, path, text));
        }),
    );
    const saving = f.store.save("p");
    const closing = f.store.close("p");
    f.store.open(f.request("src/app.ts"));
    if (outcome === "edited") await userEvent.keyboard("B");
    finish();
    expect(await saving).toBe(outcome !== "failed");
    expect(await closing).toBe(false);
    const dialog = page.getByRole("dialog", { name: "Unsaved changes in notes.txt" });
    await expect.element(outcome === "clean" ? textbox("src/app.ts") : dialog).toBeVisible();
    if (outcome === "clean") return;
    await expect
      .element(dialog)
      .toMatchTextContent("Opening app.ts without saving drops your edits.");
    await dialog.getByRole("button", { name: "Keep editing" }).click();
    expect(view.state.doc.toString()).toBe(outcome === "edited" ? "list (AB" : "list (A");
    expect(await f.text("notes.txt")).toBe(outcome === "edited" ? "list (A" : "list (");
  },
);

it("a later selection supersedes Save and close, including selection of the current file", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("notes.txt"));
  await toEnd("notes.txt");
  await userEvent.keyboard("A");
  f.store.open(f.request("src/app.ts"));
  let finish!: () => void;
  vi.mocked(f.client.write).mockImplementationOnce(
    (project, _scope, path, text) =>
      new Promise((resolve) => {
        finish = () => resolve(f.files.write(project, path, text));
      }),
  );
  const answer = f.store.answer("save");
  f.store.open(f.request("src/main.py"));
  f.store.open(f.request("notes.txt"));
  finish();
  expect(await answer).toBe("kept");
  await expect.element(textbox("notes.txt")).toBeVisible();
  expect(await f.text("notes.txt")).toBe("list (A");
});

it("a read-only source keeps its permissions when highlighting cannot load", async () => {
  const f = await fixture(async () => ({
    ...(await import("./codemirror.ts")),
    languageEffect: () => Promise.reject(new Error("Grammar unavailable")),
  }));
  const path = "locked.ts";
  await f.files.write("p", path, "const fixed = true;");
  const read = f.client.read;
  const request = f.request(path);
  f.store.open({
    ...request,
    files: {
      ...request.files,
      read: async (...args) => {
        const file = await read(...args);
        return { ...file, entry: { ...file.entry, mode: 0o444 } };
      },
    },
  });
  await render(<Mounted f={f} />);
  const editor = page.getByRole("region", { name: "Editor: locked.ts" });
  await expect
    .element(
      editor.getByText("TypeScript highlighting could not load. The file is shown as plain text.", {
        exact: true,
      }),
    )
    .toBeVisible();
  await expect.element(editor.getByText("Read-only", { exact: true })).toBeVisible();
  await expect
    .element(
      editor.getByText("Read-only: the file's permissions allow no writes.", { exact: true }),
    )
    .toBeVisible();
  await expect.element(textbox(path)).toHaveAttribute("aria-readonly", "true");
  expect(await f.store.save("p")).toBe(false);
  expect(f.client.write).not.toHaveBeenCalled();
});

it("a language that fails to load after editing leaves the text shown, editable and savable", async () => {
  let fail!: (error: Error) => void;
  const f = await fixture(async () => ({
    ...(await import("./codemirror.ts")),
    languageEffect: () =>
      new Promise((_resolve, reject) => {
        fail = reject;
      }),
  }));
  const view = await render(<Mounted f={f} />);
  f.store.open(f.request("src/app.ts"));
  await toEnd("src/app.ts");
  await userEvent.keyboard("// typed");
  fail(new Error("Failed to fetch dynamically imported module"));
  const editor = page.getByRole("region", { name: "Editor: src/app.ts" });
  await expect
    .element(editor.getByRole("note"))
    .toMatchTextContent("TypeScript highlighting could not load.");
  await expect.element(editor.getByLabelText("Editor status")).toMatchTextContent(/^Plain text/u);
  expect((await viewOf("src/app.ts")).state.doc.toString()).toBe(`${SOURCE}// typed`);
  // Away and back, it is still there, and it saves.
  await view.rerender(<Mounted f={f} projectId="q" />);
  await expect.element(editor).not.toBeInTheDocument();
  await view.rerender(<Mounted f={f} projectId="p" />);
  const back = await toEnd("src/app.ts");
  expect(back.state.doc.toString()).toBe(`${SOURCE}// typed`);
  await userEvent.keyboard(`{${mod()}>}s{/${mod()}}`);
  await expect.poll(() => f.text("src/app.ts")).toBe(`${SOURCE}// typed`);
  await expect.element(editor.getByText(/^Saved \d\d:\d\d$/u)).toBeVisible();
});

it("opening another file over unsaved text asks first", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("src/app.ts"));
  await toEnd("src/app.ts");
  await userEvent.keyboard("// edit");
  f.store.open(f.request("notes.txt"));
  const dialog = page.getByRole("dialog", { name: "Unsaved changes in app.ts" });
  await expect
    .element(dialog)
    .toMatchTextContent("Opening notes.txt without saving drops your edits.");
  await dialog.getByRole("button", { name: "Keep editing" }).click();
  expect((await viewOf("src/app.ts")).state.doc.toString()).toBe(`${SOURCE}// edit`);
  f.store.open(f.request("notes.txt"));
  await dialog.getByRole("button", { name: "Discard" }).click();
  await expect.element(textbox("notes.txt")).toBeVisible();
  expect(f.client.write).not.toHaveBeenCalled();
});

it("switching project keeps the unsaved text and its undo history", async () => {
  const f = await fixture();
  const view = await render(<Mounted f={f} />);
  f.store.open(f.request("src/app.ts"));
  await toEnd("src/app.ts");
  await userEvent.keyboard("one");
  await view.rerender(<Mounted f={f} projectId="q" />);
  await expect
    .element(page.getByRole("region", { name: "Editor: src/app.ts" }))
    .not.toBeInTheDocument();
  f.store.open(f.request("other.txt", "q"));
  await expect.element(textbox("other.txt")).toBeVisible();
  await view.rerender(<Mounted f={f} projectId="p" />);
  const back = await viewOf("src/app.ts");
  expect(back.state.doc.toString()).toBe(`${SOURCE}one`);
  await expect.element(page.getByText("Unsaved", { exact: true })).toBeVisible();
  back.focus();
  await userEvent.keyboard(`{${mod()}>}z{/${mod()}}`);
  expect(back.state.doc.toString()).toBe(SOURCE);
  await expect.element(page.getByText("Saved", { exact: true })).toBeVisible();
  expect(f.store.getSnapshot().docs.get("q")?.path).toBe("other.txt");
});

it("a read-only file shows the Read-only pill and its reason, and takes no edit", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("big.log"));
  const editor = page.getByRole("region", { name: "Editor: big.log" });
  await expect.element(editor.getByText("Read-only", { exact: true })).toBeVisible();
  await expect
    .element(editor.getByRole("note"))
    .toMatchTextContent("Read-only: over 10 MiB. The first 1 MiB is shown.");
  await expect.element(textbox("big.log")).toHaveAttribute("aria-readonly", "true");
  expect((await viewOf("big.log")).state.doc.length).toBe(1024 * 1024);
  expect(editor.getByRole("button", { name: /^Save/u }).query()).toBeNull();

  f.store.open(f.request("locked.txt"));
  const locked = page.getByRole("region", { name: "Editor: locked.txt" });
  await expect
    .element(locked.getByRole("note"))
    .toMatchTextContent("Read-only: the file's permissions allow no writes.");
  const view = await toEnd("locked.txt");
  await userEvent.keyboard("x");
  await userEvent.keyboard(`{${mod()}>}s{/${mod()}}`);
  expect(view.state.doc.toString()).toBe("fixed\n");
  expect(f.client.write).not.toHaveBeenCalled();
});

it("a file with no text to show says why", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("image.bin"));
  const editor = page.getByRole("region", { name: "Editor: image.bin" });
  await expect
    .element(editor)
    .toMatchTextContent("Binary file. Open it in a terminal on This computer.");
  expect(editor.getByLabelText("Editor status").query()).toBeNull();
  f.store.open(f.request("missing.txt"));
  await expect
    .element(page.getByRole("region", { name: "Editor: missing.txt" }))
    .toMatchTextContent("not found: missing.txt");
});

it("Ctrl+S saves only while the editor has focus", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("notes.txt"));
  const view = await toEnd("notes.txt");
  await userEvent.keyboard(")");
  // Its name carries the shortcut: "Save Ctrl+S".
  const save = page.getByRole("button", { name: /^Save(?! and)/u });
  await expect.element(save).not.toHaveAttribute("aria-disabled");

  page.getByRole("button", { name: "Back to terminal" }).element().focus();
  await userEvent.keyboard(`{${mod()}>}s{/${mod()}}`);
  expect(f.client.write).not.toHaveBeenCalled();

  view.focus();
  await userEvent.keyboard(`{${mod()}>}s{/${mod()}}`);
  await expect.element(page.getByText(/^Saved \d\d:\d\d$/u)).toBeVisible();
  expect(f.client.write).toHaveBeenCalledTimes(1);
  expect(vi.mocked(f.client.write).mock.calls[0]?.slice(1)).toEqual([
    { host: null, root: "/p", context: "test" },
    "notes.txt",
    "list ()",
    { encoding: "UTF-8", bom: false, lineEnding: "lf" },
  ]);
  expect(await f.text("notes.txt")).toBe("list ()");
  await expect.element(save).toHaveAttribute("aria-disabled", "true");
});

it("reveals in the tree and shows a diff through the project's Inspector", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("src/app.ts"));
  await expect.element(textbox("src/app.ts")).toBeVisible();
  const reveal = page.getByRole("button", { name: "Reveal in tree" });
  await expect.element(reveal).toHaveAttribute("aria-disabled", "true");
  expect(page.getByRole("button", { name: "View diff" }).query()).toBeNull();

  const navigator = {
    reveal: vi.fn<Navigator["reveal"]>(),
    diff: vi.fn<Navigator["diff"]>(),
    changed: new Set(["src/app.ts"]),
  };
  f.store.setNavigator("p", navigator);
  await expect.element(reveal).not.toHaveAttribute("aria-disabled");
  await reveal.click();
  expect(navigator.reveal).toHaveBeenCalledWith("src/app.ts");
  await page.getByRole("button", { name: "View diff" }).click();
  expect(navigator.diff).toHaveBeenCalledWith("src/app.ts");
  await expect.element(textbox("src/app.ts")).toBeVisible();
});

it("while a file covers the work area, focus meant for the terminal goes to the file", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("notes.txt"));
  await expect.element(textbox("notes.txt")).toHaveFocus();
  page.getByRole("button", { name: "After the editor" }).element().focus();
  f.shell.focusActivePane();
  await expect.element(textbox("notes.txt")).toHaveFocus();
});

/**
 * Every string React holds for the tree in `container`: hook states and
 * props, followed into objects, arrays, maps and sets. DOM nodes and
 * functions are not followed. O(values held).
 */
function reactValues(container: HTMLElement): string[] {
  // From any rendered element up to the root, then down through the whole tree.
  const element = container.querySelector("section");
  const key = element && Object.keys(element).find((k) => k.startsWith("__reactFiber$"));
  let top: unknown = key ? Reflect.get(element, key) : undefined;
  for (let up: unknown = top; typeof up === "object" && up !== null; up = Reflect.get(up, "return"))
    top = up;
  const strings: string[] = [];
  const seen = new Set<unknown>();
  const visit = (value: unknown, depth: number) => {
    if (typeof value === "string") {
      strings.push(value);
      return;
    }
    if (typeof value !== "object" || value === null || seen.has(value) || depth > 8) return;
    if (value instanceof Node) return;
    seen.add(value);
    const items =
      value instanceof Map
        ? [...value.entries()].flat()
        : value instanceof Set || Array.isArray(value)
          ? [...value]
          : Object.values(value);
    for (const item of items) visit(item, depth + 1);
  };
  const fibers: unknown[] = [top];
  for (let fiber = fibers.pop(); fiber; fiber = fibers.pop()) {
    if (typeof fiber !== "object" || fiber === null) continue;
    visit(Reflect.get(fiber, "memoizedProps"), 0);
    for (
      let hook: unknown = Reflect.get(fiber, "memoizedState");
      typeof hook === "object" && hook !== null;
      hook = Reflect.get(hook, "next")
    ) {
      visit(Reflect.get(hook, "memoizedState"), 0);
      if (!("next" in hook)) break;
    }
    for (const next of [Reflect.get(fiber, "child"), Reflect.get(fiber, "sibling")])
      if (next) fibers.push(next);
  }
  return strings;
}
