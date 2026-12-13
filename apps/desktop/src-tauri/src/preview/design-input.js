// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Installed at document start in the isolated world, before the page can
// register capture listeners. Normal input passes through while idle.
if (!globalThis.armDesignInput) {
  let active;
  const consume = (event) => {
    if (!active || !event.isTrusted) return;
    if (event.type === "keydown") {
      if (event.key !== "Escape") return;
    } else if ("button" in event && event.button !== 0) {
      return;
    }
    // Keep the browser's compatibility click for touch selection, while
    // keeping the page's touch handlers out of the in-progress gesture.
    if (!event.type.startsWith("touch")) event.preventDefault();
    event.stopImmediatePropagation();
    if (event.type === "click") active.select(event.clientX, event.clientY);
    if (event.type === "keydown") active.cancel();
  };
  for (const type of ["pointerdown", "mousedown", "touchstart", "touchmove", "pointerup", "mouseup", "touchend", "touchcancel", "click", "keydown"]) {
    window.addEventListener(type, consume, { capture: true, passive: false });
  }
  globalThis.armDesignInput = (select, cancel) => {
    // A browser modal keeps even newly created, nested and sandboxed frames
    // out of hit testing. Its closed shadow tree isolates the dialog styles.
    // Closing a modal restores top-document focus, but WebKit and Chromium
    // both lose the focused field inside a frame. Retain only its identity.
    const frames = [];
    let focused = document.activeElement;
    while (focused?.localName === "iframe" || focused?.localName === "frame") {
      const child = focused.contentDocument;
      // A sandboxed field cannot be refocused from this world. Refuse
      // before taking its keyboard focus or making the page inert.
      if (!child) return null;
      frames.push([focused, child]);
      focused = child.activeElement;
    }
    const host = document.createElement("div");
    const shadow = host.attachShadow({ mode: "closed" });
    const style = document.createElement("style");
    style.textContent = "dialog { padding:0; border:0; width:0; height:0 } dialog::backdrop { background:transparent }";
    const dialog = document.createElement("dialog");
    shadow.append(style, dialog);
    document.documentElement.append(host);
    const pick = { select, cancel };
    // A later modal can take focus while this dialog is still open. Let
    // the browser finish moving focus before releasing the picker.
    const checkFocus = () => {
      if (active === pick && shadow.activeElement !== dialog) cancel();
    };
    dialog.addEventListener("blur", () => queueMicrotask(checkFocus));
    const close = () => {
      observer.disconnect();
      const hadFocus = shadow.activeElement === dialog;
      if (dialog.open) dialog.close();
      host.remove();
      if (hadFocus && frames.length && focused?.isConnected &&
          frames.every(([frame, child]) => frame.isConnected && frame.contentDocument === child)) {
        focused.focus?.({ preventScroll: true });
      }
    };
    const observer = new MutationObserver(() => {
      if (!host.isConnected || !dialog.open) cancel();
    });
    try {
      dialog.showModal();
      observer.observe(document, { childList: true });
      observer.observe(document.documentElement, { childList: true });
    } catch (error) {
      close();
      throw error;
    }
    active = pick;
    queueMicrotask(checkFocus);
    return () => {
      if (active === pick) active = undefined;
      close();
    };
  };
}
