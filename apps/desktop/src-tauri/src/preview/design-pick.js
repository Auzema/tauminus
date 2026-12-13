// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Runs only in WebKit's isolated world on the user's request. The result goes
// to the desktop's evaluation callback; the page has no messaging capability.
async function pickDesignElement(expectedOrigin) {
  if (location.origin !== expectedOrigin) return "!origin";
  if (globalThis.cancelDesignPick) globalThis.cancelDesignPick();
  const skip = new Set([
    "SCRIPT",
    "STYLE",
    "TEMPLATE",
    "NOSCRIPT",
    "IFRAME",
    "OBJECT",
    "EMBED",
    "SVG",
    "MATH",
    "HEAD",
    "LINK",
    "META",
    "INPUT",
    "TEXTAREA",
    "SELECT",
    "OPTION",
  ]);
  const safeTags = new Set(
    "a abbr article aside b blockquote button code dd details div dl dt em fieldset figcaption figure footer form h1 h2 h3 h4 h5 h6 header i img label legend li main mark nav ol p pre section small span strong summary table tbody td th thead time tr ul".split(
      " ",
    ),
  );
  const fallbackOnly = new Set(["canvas", "video", "audio"]);
  const printable = (s) => s.replace(/[\p{Cc}\p{Cf}]/gu, " ");
  const clean = (s, n) => printable(s.slice(0, n)).trim();
  const escape = (s) =>
    s
      .replaceAll("&", "&amp;")
      .replaceAll("<", "&lt;")
      .replaceAll(">", "&gt;")
      .replaceAll('"', "&quot;");
  function hidden(el, css) {
    const clips = (overflow) => ["hidden", "clip", "scroll", "auto"].includes(overflow);
    return (
      el.isContentEditable ||
      el.hidden ||
      el.getAttribute("aria-hidden") === "true" ||
      css.display === "none" ||
      css.visibility === "hidden" ||
      css.visibility === "collapse" ||
      css.contentVisibility === "hidden" ||
      Number(css.opacity) === 0 ||
      // Computed filters normalize percentages, calc() and CSS variables to numbers.
      /(?:^|\s)opacity\(0%?\)(?=\s|$)/.test(css.filter) ||
      (clips(css.overflowX) && el.clientWidth === 0) ||
      (clips(css.overflowY) && el.clientHeight === 0)
    );
  }
  // WebKit can return a hit even for a zero-area circle or polygon on inline
  // content. Only export descendants when their clipping region is known.
  // Undefined is unrestricted; null means the shape cannot be established.
  function paintClip(el, css, inherited) {
    if (inherited === null) return null;
    // Layout rectangles cannot establish which pixels of a CSS mask are painted.
    if ([css.maskImage, css.webkitMaskImage, css.maskBorderSource, css.webkitMaskBoxImageSource]
        .some((source) => source && source !== "none")) return null;
    const clipX = css.overflowX !== "visible";
    const clipY = css.overflowY !== "visible";
    if (!clipX && !clipY && css.clipPath === "none" && css.clip === "auto") return inherited;
    if (css.clip !== "auto") return null;
    for (let node = el; node; node = node.parentElement) {
      const style = getComputedStyle(node);
      if (style.transform !== "none") {
        const matrix = new DOMMatrixReadOnly(style.transform);
        if (!matrix.is2D || matrix.a !== 1 || matrix.b !== 0 || matrix.c !== 0 || matrix.d !== 1) return null;
      }
      if (style.rotate !== "none" || style.scale !== "none" ||
          (style.zoom && style.zoom !== "1" && style.zoom !== "normal")) return null;
    }
    const box = el.getBoundingClientRect();
    let left = inherited?.left ?? -Infinity;
    let right = inherited?.right ?? Infinity;
    let top = inherited?.top ?? -Infinity;
    let bottom = inherited?.bottom ?? Infinity;
    if (clipX) {
      left = Math.max(left, box.left + el.clientLeft);
      right = Math.min(right, box.left + el.clientLeft + el.clientWidth);
    }
    if (clipY) {
      top = Math.max(top, box.top + el.clientTop);
      bottom = Math.min(bottom, box.top + el.clientTop + el.clientHeight);
    }
    let ellipse = inherited?.ellipse;
    if (css.clipPath !== "none") {
      const offset = (value, extent) => {
        if (!/^-?(?:\d+\.?\d*|\.\d+)(?:%|px)$/.test(value)) return NaN;
        return value.endsWith("%") ? parseFloat(value) * extent / 100 : parseFloat(value);
      };
      const inset = /^inset\(([-.\d%px\s]+)\)(?: border-box)?$/.exec(css.clipPath);
      if (inset) {
        const [t, r = t, b = t, l = r] = inset[1].trim().split(/\s+/);
        left = Math.max(left, box.left + offset(l, box.width));
        right = Math.min(right, box.right - offset(r, box.width));
        top = Math.max(top, box.top + offset(t, box.height));
        bottom = Math.min(bottom, box.bottom - offset(b, box.height));
      } else {
        const curve = /^(circle|ellipse)\(([^()]*)\)(?: border-box)?$/.exec(css.clipPath);
        if (!curve || (ellipse && ellipse.owner !== el)) return null;
        const [radii, position = "50% 50%"] = curve[2].split(/\s+at\s+/);
        const [cx, cy] = position.trim().split(/\s+/);
        const [a, b] = radii.trim().split(/\s+/);
        const circle = curve[1] === "circle";
        const rx = offset(a, circle ? Math.hypot(box.width, box.height) / Math.SQRT2 : box.width);
        const ry = circle ? rx : offset(b, box.height);
        const x = box.left + offset(cx, box.width);
        const y = box.top + offset(cy, box.height);
        if (![x, y, rx, ry].every(Number.isFinite)) return null;
        ellipse = { owner: el, x, y, rx, ry };
      }
    }
    return { left, right, top, bottom, ellipse };
  }
  function visibleInClip(rects, clip) {
    for (let i = 0; i < Math.min(rects.length, 16); i++) {
      const box = rects[i];
      const left = Math.max(box.left, clip.left), right = Math.min(box.right, clip.right);
      const top = Math.max(box.top, clip.top), bottom = Math.min(box.bottom, clip.bottom);
      if (!(left < right && top < bottom)) continue;
      if (!clip.ellipse) return true;
      const { x, y, rx, ry } = clip.ellipse;
      if (rx <= 0 || ry <= 0) continue;
      // The nearest point of this text rectangle must be inside the ellipse.
      const dx = Math.max(left - x, 0, x - right) / rx;
      const dy = Math.max(top - y, 0, y - bottom) / ry;
      if (dx * dx + dy * dy < 1) return true;
    }
    return false;
  }
  function snapshot(el) {
    if (el instanceof HTMLIFrameElement || el instanceof HTMLFrameElement) return "!frame";
    // An SVG icon is often the hit target inside a button. Inspect its HTML
    // container; keep the SVG itself out of the serialized markup.
    for (let i = 0; el instanceof Element && !(el instanceof HTMLElement) && i < 32; i++) {
      el = el.parentElement;
    }
    if (!(el instanceof HTMLElement)) return "!target";
    const selector = [];
    let clip;
    for (let node = el; node; node = node.parentElement) {
      const css = getComputedStyle(node);
      if (selector.length === 32) return "!depth";
      if (node.isContentEditable || skip.has(node.tagName.toUpperCase())) return "!protected";
      if (hidden(node, css) || (node !== el && fallbackOnly.has(node.localName))) return "!hidden";
      clip = paintClip(node, css, clip);
      let index = 1;
      for (
        let sibling = node.previousElementSibling;
        sibling;
        sibling = sibling.previousElementSibling
      ) {
        if (++index > 2048) return "!siblings";
      }
      selector.unshift(CSS.escape(node.localName.slice(0, 80)) + ":nth-child(" + index + ")");
    }
    if (clip && !visibleInClip(el.getClientRects(), clip)) return "!hidden";
    let remaining = 4096;
    let nodes = 160;
    function html(node, depth, clip) {
      if (--nodes < 0 || remaining < 100 || depth > 12) return "";
      if (node.nodeType === Node.TEXT_NODE) {
        const raw = node.substringData(0, 180);
        const range = document.createRange();
        range.setStart(node, 0);
        range.setEnd(node, raw.length);
        const rects = range.getClientRects();
        if (!rects.length || (clip && !visibleInClip(rects, clip))) return "";
        const text = escape(printable(raw)).slice(0, remaining);
        remaining -= text.length;
        return text;
      }
      if (!(node instanceof HTMLElement) || skip.has(node.tagName.toUpperCase())) return "";
      const css = getComputedStyle(node);
      if (hidden(node, css)) return "";
      clip = paintClip(node, css, clip);
      if (clip === null) return "";
      if (css.display !== "contents") {
        const rects = node.getClientRects();
        if (!rects.length || (clip && !visibleInClip(rects, clip))) return "";
      }
      const tag = safeTags.has(node.localName) ? node.localName : "span";
      const close = tag === "img" ? "" : "</" + tag + ">";
      let open = "<" + tag;
      for (const name of ["id", "class", "role", "aria-label", "alt"]) {
        const value = clean(node.getAttribute(name) ?? "", 90);
        if (value) open += " " + name + '="' + escape(value) + '"';
      }
      open += ">";
      if (open.length + close.length > remaining) return "";
      remaining -= open.length + close.length;
      if (fallbackOnly.has(node.localName)) return open + close;
      let inner = "";
      const collapsed = node instanceof HTMLDetailsElement && !node.open;
      for (
        let child = node.firstChild;
        child && nodes > 0 && remaining >= 100;
        child = child.nextSibling
      ) {
        // A closed disclosure renders only its first summary child.
        if (collapsed && child.nodeName !== "SUMMARY") {
          nodes--;
          continue;
        }
        inner += html(child, depth + 1, clip);
        if (collapsed) break;
      }
      return open + inner + close;
    }
    const styles = {};
    const css = getComputedStyle(el);
    for (const name of [
      "display",
      "position",
      "width",
      "height",
      "color",
      "background-color",
      "font-family",
      "font-size",
      "font-weight",
      "line-height",
      "margin",
      "padding",
      "border-radius",
      "gap",
    ]) {
      styles[name] = clean(css.getPropertyValue(name), 100);
    }
    // A directly picked element under a complex clip still has a selector and
    // computed styles. Its neutral markup carries no unverified page text.
    const tag = safeTags.has(el.localName) ? el.localName : "span";
    const markup = clip === null ? (tag === "img" ? "<img>" : "<" + tag + "></" + tag + ">") : html(el, 0, clip);
    return JSON.stringify({ selector: selector.join(" > "), html: markup, styles });
  }
  return await new Promise((resolve, reject) => {
    function cleanup() {
      clearTimeout(timer);
      release();
      window.removeEventListener("pagehide", cancel, true);
      delete globalThis.cancelDesignPick;
    }
    function cancel() {
      cleanup();
      resolve("");
    }
    function select(x, y) {
      cleanup();
      try {
        resolve(snapshot(document.elementFromPoint(x, y)));
      } catch (error) {
        reject(error);
      }
    }
    const release = globalThis.armDesignInput(select, cancel);
    if (!release) {
      resolve("!focused-frame");
      return;
    }
    const timer = setTimeout(cancel, 30000);
    globalThis.cancelDesignPick = cancel;
    window.addEventListener("pagehide", cancel, true);
  });
}
