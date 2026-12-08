// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { playwright } from "@vitest/browser-playwright";
import { configDefaults, defineConfig, mergeConfig } from "vitest/config";

import viteConfig from "./vite.config.ts";

/** Builds the app; run alone, so its build takes no time from tests that time themselves. */
const BUILD_TESTS = ["src/features/editor/bundle.test.ts"];

export default mergeConfig(
  viteConfig,
  defineConfig({
    test: {
      projects: [
        {
          extends: true,
          test: {
            name: "unit",
            environment: "node",
            include: ["src/**/*.test.ts"],
            exclude: [...configDefaults.exclude, ...BUILD_TESTS],
          },
        },
        {
          extends: true,
          test: {
            name: "build",
            environment: "node",
            include: BUILD_TESTS,
            // After unit and browser, which share the default group 0.
            sequence: { groupOrder: 1 },
          },
        },
        {
          // xterm.js needs a real DOM with canvas and layout, so component
          // tests run in Chromium.
          extends: true,
          test: {
            name: "browser",
            include: ["src/**/*.test.tsx"],
            browser: {
              enabled: true,
              headless: true,
              // Desktop is the normal entry point. Compact tests set their own viewport.
              viewport: { width: 1280, height: 900 },
              provider: playwright(),
              instances: [{ browser: "chromium" }],
            },
          },
        },
      ],
    },
  }),
);
