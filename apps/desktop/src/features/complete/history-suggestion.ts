// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** Both sources belong to one host. History arrives newest first. */
export function historySuffix(
  prefix: string,
  history: readonly string[],
  snippets: readonly string[],
): string {
  if (!prefix.trim()) return "";
  const match = (command: string) =>
    command.length > prefix.length &&
    command.startsWith(prefix) &&
    !/[\p{Cc}\u2028\u2029]/u.test(command);
  for (let i = 0; i < Math.min(5000, history.length); i++) {
    const command = history[i]!;
    if (match(command)) return command.slice(prefix.length);
  }
  return snippets.find(match)?.slice(prefix.length) ?? "";
}
export function suggestionWord(rest: string): string {
  return /^\s*\S+/u.exec(rest)?.[0] ?? rest;
}
export function suggestibleShell(path: string | undefined): boolean {
  return /^(?:ba)?sh(?:\.exe)?$/iu.test(path?.split(/[\\/]/u).at(-1) ?? "");
}
export interface HistorySuggestionSource {
  /** Returns the captured host only while this pane owns the input and vault is open. */
  current(integratedShell?: string): string | undefined;
  read(): Promise<{ history: readonly string[]; snippets: readonly string[] }>;
  subscribe(listener: () => void): () => void;
}
