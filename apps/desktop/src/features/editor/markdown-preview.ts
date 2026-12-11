// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Lexer, type Token, type Tokens } from "marked";

/** The number of line breaks in `raw`: how many source lines a token moves on. O(raw). */
function breaks(raw: string): number {
  let count = 0;
  for (let i = raw.indexOf("\n"); i !== -1; i = raw.indexOf("\n", i + 1)) count++;
  return count;
}

/** Marks a block with the source line it starts on (from 1), for scroll sync. */
function mark(element: HTMLElement, line: number | undefined): void {
  if (line !== undefined) element.dataset["line"] = String(line);
}

// Build a display-only document. No source string becomes markup, an attribute,
// or a resource URL. In particular the HTML and image tokens produce no node,
// and a link shows its text without a target. `line` is the source line a
// top-level block starts on; nested blocks have none.
function append(parent: ParentNode, token: Token, line?: number): void {
  switch (token.type) {
    case "html":
    case "image":
    case "def":
    case "space":
      return;
    case "table": {
      // Wide tables scroll inside their own box, never squeezing a word.
      const box = document.createElement("div");
      box.className = "tm-md-table";
      mark(box, line);
      const table = document.createElement("table");
      const head = table.createTHead().insertRow();
      mark(head, line);
      for (const cell of token.header) {
        const th = document.createElement("th");
        th.scope = "col";
        cell.tokens.forEach((child: Token) => append(th, child));
        head.append(th);
      }
      const body = table.createTBody();
      // A GFM row is one source line, after the header and the delimiter.
      token.rows.forEach((cells: Tokens.TableCell[], i: number) => {
        const row = body.insertRow();
        mark(row, line === undefined ? undefined : line + 2 + i);
        for (const cell of cells) {
          const td = row.insertCell();
          cell.tokens.forEach((child: Token) => append(td, child));
        }
      });
      box.append(table);
      parent.append(box);
      return;
    }
    case "list": {
      const list = document.createElement(token.ordered ? "ol" : "ul");
      if (list instanceof HTMLOListElement && typeof token.start === "number" && token.start !== 1)
        list.start = token.start;
      mark(list, line);
      let at = line;
      for (const item of token.items) {
        const li = document.createElement("li");
        mark(li, at);
        if (item.task) {
          const box = document.createElement("input");
          box.type = "checkbox";
          box.checked = item.checked === true;
          box.disabled = true;
          li.className = "tm-md-task";
          li.append(box);
        }
        item.tokens.forEach((child: Token) => {
          // A task's own checkbox token is drawn above.
          if (child.type !== "checkbox") append(li, child);
        });
        list.append(li);
        if (at !== undefined) at += breaks(item.raw);
      }
      parent.append(list);
      return;
    }
    case "br":
    case "hr": {
      const element = document.createElement(token.type);
      mark(element, line);
      parent.append(element);
      return;
    }
    case "code":
    case "codespan": {
      const code = document.createElement("code");
      code.textContent = token.text;
      if (token.type === "codespan") parent.append(code);
      else {
        const pre = document.createElement("pre");
        mark(pre, line);
        pre.append(code);
        parent.append(pre);
      }
      return;
    }
    default: {
      const tags: Record<string, string> = {
        paragraph: "p",
        strong: "strong",
        em: "em",
        del: "del",
        blockquote: "blockquote",
      };
      let container: ParentNode = parent;
      if (token.type === "heading") container = document.createElement(`h${token.depth}`);
      else if (token.type === "link") {
        const span = document.createElement("span");
        span.className = "tm-md-link";
        container = span;
      } else if (tags[token.type]) container = document.createElement(tags[token.type]!);
      if ("tokens" in token && Array.isArray(token.tokens)) {
        token.tokens.forEach((child: Token) => append(container, child));
      } else if ("text" in token && typeof token.text === "string") {
        container.append(document.createTextNode(token.text));
      }
      if (container !== parent && container instanceof HTMLElement) {
        mark(container, line);
        parent.append(container);
      }
    }
  }
}

export function renderMarkdown(element: HTMLElement, text: string): void {
  const fragment = document.createDocumentFragment();
  let line = 1;
  for (const token of Lexer.lex(text)) {
    append(fragment, token, line);
    line += breaks(token.raw);
  }
  element.replaceChildren(fragment);
}
