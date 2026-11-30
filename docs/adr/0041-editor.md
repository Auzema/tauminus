# ADR 0041: The light editor is CodeMirror 6

- Status: accepted
- Date: 2026-11-30

## Context

[Spec 11](../spec.md#11-files-and-the-light-editor) asks for a light editor
over local and remote files: syntax highlighting, line numbers, find and
replace, undo and redo, save and save as, encodings, line endings, read-only
files and unsaved changes. The Haven mockup also shows per-language colours,
auto-indent on Enter, auto save and a status bar. The owner's bar is an editor
that never stutters the way a JVM IDE can.

The workload: source files of a few hundred lines most of the time, logs and
generated files up to tens of thousands of lines, read over SFTP from hosts
with 20 to 200 ms round trips. The editor runs in the Tauri webview (ADR
0001), next to xterm.js panes that must keep 60 fps while it is open.

The mockup draws a highlighted `<pre>` under a transparent `<textarea>`. That
re-renders every line on each key, has no real undo stack per document, and
cannot do find and replace or bracket matching without rebuilding an editor.
It is fine for a mockup and wrong for the app.

Options weighed:

| | CodeMirror 6 | Monaco | Overlay textarea (mockup) |
|---|---|---|---|
| Core size, min + gzip | 104 KB (state, view, commands, language, search) | 2 to 4 MB, plus web workers | about 5 KB |
| Large files | renders only the viewport; incremental Lezer parse | renders the viewport; parse in workers | renders every line |
| Languages | lazy packages, 1 to 74 KB each | bundled | hand-written regex rules |
| Fits the app | plain DOM, CSS variables theme it | owns its own theme and fonts | yes |
| License | MIT | MIT | ours |

Measured 2026-11-30 with esbuild `--minify` and `gzip -9` on
`@codemirror/view` 6.44.2, `state` 6.7.6, `commands` 6.11.2, `language`
6.13.1, `search` 6.7.3. Language packages measured with the core external:
JSON 1.3 KB, YAML 5.5 KB, Python 22 KB, Rust 29 KB, JavaScript and
TypeScript 36 KB, Markdown 74 KB (it pulls HTML and CSS). `@codemirror/merge`
is 11 KB.

## Decision

### CodeMirror 6, loaded on first open

The editor is CodeMirror 6 in `apps/desktop/src/features/editor`. Its chunk
loads the first time a file opens, so a session that never opens a file pays
nothing. Language packages load per file type the first time that type opens:
TypeScript and JavaScript, Python, Rust, Go, shell, JSON, YAML, TOML,
Markdown, CSS, HTML, SQL, and a plain mode for the rest. A file type without a
package opens as plain text with line numbers.

The theme maps Lezer highlight tags to the app's CSS tokens (`--syn-*`), so
light and dark follow the app theme with no second palette. Keywords, types,
functions, strings, numbers, comments, constants, properties and decorators
each have a token; a language uses the ones its grammar has, which is why
Python, TypeScript and YAML look different.

### What the editor does

- Enter keeps the line's indent and adds a level after an opener, from the
  language's indent rules. Tab and Shift+Tab indent and outdent; Tab in a
  field with no selection inserts the indent unit. Esc then Tab moves focus
  out, so the editor is not a keyboard trap.
- Find and replace (`@codemirror/search`), bracket matching, folding, multiple
  cursors, undo and redo per document, kept across view changes while the
  document is open.
- A status bar shows the language, line and column, the indent unit, the
  encoding and the line endings. Encodings other than UTF-8 are decoded and
  encoded by the backend (`encoding_rs`); the editor only sees UTF-16 text.
- The diff view uses `@codemirror/merge` for unified and side by side.

### Saving

- Auto save writes 900 ms after the last change, on by default, with a setting
  to turn it off.
- On a guarded or production host, or after a save failed, the editor shows
  **Manual save**. A read-only file can only be saved to a new writable path.
  The backend checks the current host policy and write permission before
  starting an automatic save and again before replacing the destination. If
  it cannot verify eligibility, it keeps the changes unsaved.
- The state is one of Saved (with the time), Saving, Unsaved, or Not saved
  with the error. Saved shows only once the host confirms the write (spec 11).
- A failed save keeps the edited text and offers Retry and Save as. An
  external change since opening or since the last confirmed save stops the
  save and offers Reload, Compare or Overwrite. Compare the current file
  against the last confirmed contents when the backend lacks a reliable
  revision. SFTP `stat` can detect some changes, but equal size and mtime
  can describe different contents. On plain SFTP the content check happens
  just before replacement, so a concurrent write after that check can still
  be missed.
- Stage the new contents before replacing the destination. If the transport
  cannot replace an existing file without removing it first, keep the original
  and the unsaved edit and offer **Save as** to a new path.

### Size limits

- Files up to 10 MB open for editing.
- Files over 10 MB and up to 100 MB open read-only, streamed, with search.
- Larger files, and files detected as binary, show their metadata with
  **Download** and **Open in terminal** (`less` on the host).

### Text never touches React state

The document lives in CodeMirror's `EditorState`, outside React. React holds
the file's identity, dirty flag and save state, not its text, so a key in a
large file never renders a component tree. This is the same rule that keeps
terminal bytes out of React state.

## Consequences

- One editor for files and diffs. The mockup's regex highlighter is not
  carried over.
- 104 KB gzip on first open, plus 1 to 74 KB per language. The JavaScript
  package is the one most sessions load.
- No language server: no go-to-definition, no rename, no type errors. That
  belongs to the agent or the user's IDE, and keeps the editor light.
- Exit criteria, added to the roadmap: opening a 50 000 line file takes under
  200 ms after its bytes arrive, a key in it renders in under 16 ms, and an
  xterm.js pane next to the open editor keeps 60 fps while text is typed in the
  editor (benchmark).
- Hosts with high latency see the save state stay on Saving until the host
  confirms. Auto save does not queue a second write while one is in flight; it
  writes the latest text once the first returns.
