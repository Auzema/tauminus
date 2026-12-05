// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Lexer, type Token } from "marked";

// Build a display-only document. No source string becomes markup, an attribute,
// or a resource URL. In particular the HTML and image tokens produce no node.
function append(parent: ParentNode, token: Token): void {
  switch (token.type) {
    case "html":
    case "image":
    case "def":
    case "space":
      return;
    case "table": {
      const table = document.createElement("table");
      const head = table.createTHead().insertRow();
      for (const cell of token.header) {
        const th = document.createElement("th");
        th.scope = "col";
        cell.tokens.forEach((child: Token) => append(th, child));
        head.append(th);
      }
      const body = table.createTBody();
      for (const cells of token.rows) {
        const row = body.insertRow();
        for (const cell of cells) {
          const td = row.insertCell();
          cell.tokens.forEach((child: Token) => append(td, child));
        }
      }
      parent.append(table);
      return;
    }
    case "list": {
      const list = document.createElement(token.ordered ? "ol" : "ul");
      for (const item of token.items) {
        const li = document.createElement("li");
        item.tokens.forEach((child: Token) => append(li, child));
        list.append(li);
      }
      parent.append(list);
      return;
    }
    case "br":
    case "hr":
      parent.append(document.createElement(token.type));
      return;
    case "code":
    case "codespan": {
      const code = document.createElement("code");
      code.textContent = token.text;
      if (token.type === "codespan") parent.append(code);
      else {
        const pre = document.createElement("pre");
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
      const tag = token.type === "heading" ? "h" + token.depth : tags[token.type];
      const container = tag ? document.createElement(tag) : parent;
      if ("tokens" in token && Array.isArray(token.tokens)) {
        token.tokens.forEach((child: Token) => append(container, child));
      } else if ("text" in token && typeof token.text === "string") {
        container.append(document.createTextNode(token.text));
      }
      if (container !== parent && container instanceof HTMLElement) parent.append(container);
    }
  }
}

export function renderMarkdown(element: HTMLElement, text: string): void {
  const fragment = document.createDocumentFragment();
  for (const token of Lexer.lex(text)) append(fragment, token);
  element.replaceChildren(fragment);
}
