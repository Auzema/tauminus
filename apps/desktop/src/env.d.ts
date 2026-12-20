// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

interface ImportMetaEnv {
  /** "1" enables the responsive phone frame. Desktop builds leave it off. */
  readonly VITE_TAUMINUS_PHONE_LAYOUT?: string;
  /** "1" in a benchmark build; see src/bench/run.ts. */
  readonly VITE_TAUMINUS_BENCH?: string;
  /** "1" adds editor frame diagnostics after the native benchmark budgets. */
  readonly VITE_TAUMINUS_BENCH_EDITOR_FRAMES?: string;
  /** "dom" or "webgl" pins the terminal renderer at build time; else auto. */
  readonly VITE_TAUMINUS_RENDERER?: string;
}
