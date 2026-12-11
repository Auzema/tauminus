// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** The Inspector views a request can open. */
type InspectorView = "files" | "changes";

/** One ask to show a project's Files or Changes in the Inspector. */
interface InspectorRequest {
  readonly project: string;
  readonly view: InspectorView;
  /** Grows with every request, so asking for the same view twice still shows it. */
  readonly seq: number;
}

/**
 * Asks the Inspector, from outside it, to show a project's Files or Changes:
 * the project row's menu does, as in the UI reference. The frame opens the
 * Inspector on each new request; that project's Inspector shows the view
 * until the user picks another tab.
 */
export class InspectorRequests {
  #current: InspectorRequest | undefined;
  readonly #listeners = new Set<() => void>();

  show(project: string, view: InspectorView): void {
    this.#current = { project, view, seq: (this.#current?.seq ?? 0) + 1 };
    for (const listener of this.#listeners) listener();
  }

  readonly subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  readonly getSnapshot = (): InspectorRequest | undefined => this.#current;
}
