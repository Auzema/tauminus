// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import reactHooks from "eslint-plugin-react-hooks";
import { defineConfig } from "oxlint";

// The React Compiler rules ship only in the JS plugin. oxlint's built-in
// react-hooks port is not 1:1, so load the JS plugin under its own prefix.
const reactCompilerRules = Object.fromEntries(
  Object.entries(reactHooks.configs["recommended-latest"].rules ?? {}).map(([rule, level]) => [
    rule.replace("react-hooks/", "react-hooks-js/"),
    level,
  ]),
);

export default defineConfig({
  plugins: ["react", "typescript", "oxc", "import", "jsx-a11y", "unicorn", "vitest"],
  jsPlugins: [{ name: "react-hooks-js", specifier: "eslint-plugin-react-hooks" }],
  categories: {
    correctness: "error",
    suspicious: "error",
    perf: "warn",
  },
  options: {
    typeAware: true,
    denyWarnings: true,
    reportUnusedDisableDirectives: "error",
  },
  ignorePatterns: ["dist/**", "src-tauri/**", "src/ipc/bindings.ts"],
  rules: {
    ...reactCompilerRules,
    "import/no-cycle": "error",
    "import/no-unassigned-import": ["error", { allow: ["**/*.css"] }],
    // React 17+ JSX transform: no React import needed.
    "react/react-in-jsx-scope": "off",
    "no-console": ["error", { allow: ["error", "warn"] }],
    // tauri-plugin-dialog replaces alert/confirm/prompt with async ones the
    // view may not call: `if (confirm(...))` would always pass.
    "no-alert": "error",
    "typescript/no-floating-promises": "error",
    "typescript/no-misused-promises": "error",
    "typescript/consistent-type-imports": "error",
    // require() would bypass no-restricted-imports (the icon adapter rule).
    "typescript/no-require-imports": "error",
    "no-restricted-imports": [
      "error",
      {
        patterns: [
          {
            group: ["@tauri-apps/**"],
            message: "Call the backend through @/ipc so every IPC call stays typed and testable.",
          },
          {
            group: ["@/ipc/bindings*", "**/ipc/bindings*"],
            message: "Import from @/ipc; bindings.ts is generated and wrapped there.",
          },
          {
            group: ["@phosphor-icons/**"],
            message:
              "Import icons from @/design/icons.tsx, the single adapter of the icon package.",
          },
        ],
      },
    ],
  },
  overrides: [
    {
      // Custom widgets (dialog, listbox, menu) carry their ARIA roles on divs:
      // a native <dialog>, <select> or <menu> cannot be styled or positioned
      // the way spec 24 and the design reference require. These four rules
      // flag exactly that pattern. Names, focus and keys are still checked by
      // the remaining jsx-a11y rules and by the component tests.
      files: ["src/design/**"],
      rules: {
        "jsx-a11y/prefer-tag-over-role": "off",
        "jsx-a11y/no-noninteractive-element-interactions": "off",
        "jsx-a11y/no-noninteractive-element-to-interactive-role": "off",
        "jsx-a11y/click-events-have-key-events": "off",
      },
    },
    {
      // The adapter is the one place the icon package may be imported.
      files: ["src/design/icons.tsx"],
      rules: { "no-restricted-imports": "off" },
    },
    {
      files: ["src/ipc/**"],
      rules: {
        "no-restricted-imports": "off",
        // Tauri's Channel exposes only `onmessage`, no addEventListener.
        "unicorn/prefer-add-event-listener": "off",
      },
    },
  ],
});
