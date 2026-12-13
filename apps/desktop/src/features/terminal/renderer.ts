// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

export type RendererPreference = "auto" | "webgl" | "dom";

let adapterName: string | null | undefined;

/** Read xterm's already initialized WebGL canvas after its addon has loaded. */
export function windowsAdapterName(terminal?: HTMLElement): string | null {
  if (adapterName !== undefined) return adapterName;
  const canvas = terminal?.querySelector<HTMLCanvasElement>(".xterm-screen > canvas:last-of-type");
  if (!canvas) return null;
  try {
    const gl = canvas.getContext("webgl2");
    if (!gl) return null;
    const info = gl.getExtension("WEBGL_debug_renderer_info");
    const name: unknown = info && gl.getParameter(info.UNMASKED_RENDERER_WEBGL);
    adapterName = typeof name === "string" ? name : null;
    return adapterName;
  } catch {
    return null;
  }
}

/** Only the measured Windows software driver changes automatic renderer selection. */
export function isWindowsAutoRenderer(preference: RendererPreference, userAgent: string): boolean {
  return preference === "auto" && /\bWindows NT\b/.test(userAgent);
}

export function isWindowsBasicRenderDriver(name: string | null): boolean {
  return name?.includes("Microsoft Basic Render Driver") ?? false;
}

/**
 * Picks the xterm.js renderer for this webview.
 *
 * On WebKitGTK (Linux), the WebGL renderer leaves the screen blank after a
 * full-screen program such as `vim` switches to the alternate buffer, until
 * something forces a redraw. The DOM renderer draws correctly there, about
 * 15% slower in our 100 MB benchmark and with less memory (docs/benchmarks.md),
 * so `auto` uses it on WebKitGTK. WebView2's Microsoft Basic Render Driver
 * also reads WebGL pixels back on each neighbouring editor frame.
 */
export function chooseRenderer(
  preference: RendererPreference,
  userAgent: string,
  readWindowsAdapter = windowsAdapterName,
): "webgl" | "dom" {
  if (preference !== "auto") {
    return preference;
  }
  if (isWebKitGtk(userAgent)) return "dom";
  if (
    isWindowsAutoRenderer(preference, userAgent) &&
    isWindowsBasicRenderDriver(readWindowsAdapter())
  )
    return "dom";
  return "webgl";
}

/** WebKitGTK reports X11 or Wayland Linux with AppleWebKit and no Chrome token. */
export function isWebKitGtk(userAgent: string): boolean {
  return (
    /\bLinux\b/.test(userAgent) &&
    !/\bAndroid\b/.test(userAgent) &&
    /\bAppleWebKit\//.test(userAgent) &&
    !/\b(?:Chrome|Chromium|HeadlessChrome)\//.test(userAgent)
  );
}
