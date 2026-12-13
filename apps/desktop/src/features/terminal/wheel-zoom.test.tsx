// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it } from "vitest";

import { terminalWheelZoom } from "./wheel-zoom.ts";

const added: HTMLElement[] = [];
afterEach(() => {
  for (const node of added.splice(0)) node.remove();
});

function setup() {
  const steps: number[] = [];
  const terminal = document.createElement("div");
  terminal.className = "xterm";
  const inner = terminal.appendChild(document.createElement("canvas"));
  const outside = document.createElement("div");
  document.body.append(terminal, outside);
  added.push(terminal, outside);
  const listener = terminalWheelZoom((direction) => steps.push(direction));
  terminal.addEventListener("wheel", listener);
  outside.addEventListener("wheel", listener);
  return { steps, inner, outside };
}

function wheel(target: Element, init: WheelEventInit): WheelEvent {
  const event = new WheelEvent("wheel", { bubbles: true, cancelable: true, ...init });
  target.dispatchEvent(event);
  return event;
}

it("steps the font up and down a notch at a time with Ctrl or Cmd held over a terminal", () => {
  const { steps, inner } = setup();
  expect(wheel(inner, { ctrlKey: true, deltaY: -100 }).defaultPrevented).toBe(true);
  wheel(inner, { metaKey: true, deltaY: 100 });
  wheel(inner, { ctrlKey: true, deltaY: 4, deltaMode: WheelEvent.DOM_DELTA_LINE });
  expect(steps).toEqual([1, -1, -1]);
});

it("adds a trackpad's small deltas up to a notch", () => {
  const { steps, inner } = setup();
  for (let i = 0; i < 4; i += 1) wheel(inner, { ctrlKey: true, deltaY: -30 });
  expect(steps).toEqual([1]);
});

it("leaves a plain wheel and a wheel outside the terminal alone", () => {
  const { steps, inner, outside } = setup();
  expect(wheel(inner, { deltaY: -100 }).defaultPrevented).toBe(false);
  expect(wheel(outside, { ctrlKey: true, deltaY: -100 }).defaultPrevented).toBe(false);
  expect(steps).toEqual([]);
});

it("drops what is left of a gesture when the wheel turns the other way", () => {
  const { steps, inner } = setup();
  wheel(inner, { ctrlKey: true, deltaY: -60 });
  wheel(inner, { ctrlKey: true, deltaY: 60 });
  wheel(inner, { ctrlKey: true, deltaY: 50 });
  expect(steps).toEqual([-1]);
});
