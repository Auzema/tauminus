// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** The one audio context the bell uses, made on the first ring. */
let context: AudioContext | undefined;

/** Longest a bell sounds, in seconds. */
const BEEP_SECONDS = 0.08;

/**
 * Plays a short beep for a terminal bell. Runs only for a host whose Bell
 * setting is Sound. A webview without audio rings nothing. Rings closer than
 * the beep itself overlap, so a program that prints bells in a loop is
 * bounded by the audio node count the browser allows, not by this code.
 */
export function ringBell(): void {
  try {
    const AudioContextClass = globalThis.AudioContext;
    context ??= new AudioContextClass();
    const oscillator = context.createOscillator();
    const gain = context.createGain();
    oscillator.frequency.value = 880;
    gain.gain.value = 0.05;
    oscillator.connect(gain).connect(context.destination);
    oscillator.start();
    oscillator.stop(context.currentTime + BEEP_SECONDS);
  } catch {
    // No audio device or no permission: a bell is only a hint.
  }
}
