// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Lexer, type Token } from "marked";
import { type ReactNode, useMemo } from "react";
import { isOpenableLink } from "@/features/terminal/links.ts";

export function visibleText(value: string): string {
  return value.replace(/[\p{Cc}\p{Bidi_Control}]/gu, (character) =>
    character === "\n" || character === "\r" || character === "\t" ? character : "\ufffd",
  );
}

function webLink(raw: string): string | undefined {
  if (!isOpenableLink(raw) || raw.includes("\\")) return undefined;
  try {
    const url = new URL(raw);
    if (!url.hostname || url.username || url.password) return undefined;
    return isOpenableLink(url.href) ? url.href : undefined;
  } catch {
    return undefined;
  }
}

type Ask = (url: string) => void;

/* oxlint-disable react/no-array-index-key -- these read-only tokens are ordered parts of one event, with no editable item state */
function content(tokens: readonly Token[] | undefined, ask: Ask): ReactNode[] {
  return (tokens ?? []).map((token, i) => {
    switch (token.type) {
      case "html":
      case "def":
      case "space":
        return null;
      case "image":
        return visibleText(token.text);
      case "link": {
        const url = webLink(token.href);
        const label = content(token.tokens, ask);
        return url ? (
          <button type="button" className="tm-chat-link" key={i} onClick={() => ask(url)}>
            {label}
          </button>
        ) : (
          label
        );
      }
      case "code":
        return (
          <pre key={i}>
            <code>{visibleText(token.text)}</code>
          </pre>
        );
      case "codespan":
        return <code key={i}>{visibleText(token.text)}</code>;
      case "br":
        return <br key={i} />;
      case "paragraph":
        return <p key={i}>{content(token.tokens, ask)}</p>;
      case "heading":
        return (
          <p key={i}>
            <strong>{content(token.tokens, ask)}</strong>
          </p>
        );
      case "blockquote":
        return <blockquote key={i}>{content(token.tokens, ask)}</blockquote>;
      case "strong":
        return <strong key={i}>{content(token.tokens, ask)}</strong>;
      case "em":
        return <em key={i}>{content(token.tokens, ask)}</em>;
      case "del":
        return <del key={i}>{content(token.tokens, ask)}</del>;
      case "list": {
        const List = token.ordered ? "ol" : "ul";
        return (
          <List key={i}>
            {token.items.map((item: { tokens: Token[] }, index: number) => (
              <li key={index}>{content(item.tokens ?? [], ask)}</li>
            ))}
          </List>
        );
      }
      case "table":
        return (
          <table key={i}>
            <thead>
              <tr>
                {token.header.map((cell: { tokens: Token[] }, column: number) => (
                  <th scope="col" key={column}>
                    {content(cell.tokens, ask)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {token.rows.map((row: { tokens: Token[] }[], index: number) => (
                <tr key={index}>
                  {row.map((cell, column) => (
                    <td key={column}>{content(cell.tokens, ask)}</td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        );
      default:
        if ("tokens" in token && Array.isArray(token.tokens)) return content(token.tokens, ask);
        return "text" in token && typeof token.text === "string" ? visibleText(token.text) : null;
    }
  });
}

/* oxlint-enable react/no-array-index-key */

export function ChatText({ text, ask }: { text: string; ask: Ask }) {
  const rendered = useMemo(() => {
    try {
      return content(Lexer.lex(text), ask);
    } catch {
      // Even malformed or deeply nested Markdown remains available as inert text.
      return visibleText(text);
    }
  }, [text, ask]);
  return <div className="tm-chat-text">{rendered}</div>;
}
