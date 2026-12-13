// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable eslint/no-underscore-dangle -- xterm.js names its internal properties this way. */

type Line = {
  length: number;
  isWrapped: boolean;
  _data: Uint32Array;
  _combined: Record<number, unknown>;
  _extendedAttrs: Record<number, unknown>;
  getFg(column: number): number;
  getBg(column: number): number;
  clone: (this: Line, cells?: Uint32Array) => Line;
  copyFrom: (this: Line, source: Line) => void;
};

type Ring = {
  isFull: boolean;
  length: number;
  maxLength: number;
  get(index: number): Line | undefined;
  set(index: number, line: Line): void;
  recycle(): Line;
};

type Buffer = {
  lines: Ring;
  ybase: number;
  ydisp: number;
  scrollTop: number;
  scrollBottom: number;
};

type Attributes = { fg: number; bg: number };

type BufferService = {
  cols: number;
  rows: number;
  buffer: Buffer;
  isUserScrolling: boolean;
  _cachedBlankLine?: Line;
  scroll(attributes: Attributes, wrapped?: boolean): void;
  buffers: {
    normal: Buffer;
    reset(): void;
    resize(cols: number, rows: number): void;
  };
};

type Viewport = {
  _register(disposable: { dispose(): void }): unknown;
  _sync(position?: number): void;
  _renderService: { addRefreshCallback(callback: () => void): number };
  scrollLines(delta: number): void;
  scrollToLine(line: number, disableSmoothScroll?: boolean): void;
};

type DomRowFactory = {
  _coreBrowserService: { isFocused: boolean };
  _coreService: { isCursorInitialized: boolean; isCursorHidden: boolean };
  _selectionStart?: [number, number];
  _selectionEnd?: [number, number];
  _themeService: {
    colors: object;
    onChangeColors(listener: () => void): { dispose(): void };
  };
  _characterJoinerService: { _characterJoiners: unknown[] };
  _decorationService: { _decorations: { _array: unknown[]; _insertedValues: unknown[] } };
  createRow: (
    line: Line,
    row: number,
    cursor: boolean,
    style: string | undefined,
    inactiveStyle: string | undefined,
    cursorX: number,
    blink: boolean,
    width: number,
    widthCache: unknown,
    linkStart: number,
    linkEnd: number,
  ) => HTMLSpanElement[];
};

type DomRenderer = {
  _rowFactory: DomRowFactory;
  _rowElements: HTMLDivElement[];
  _handleOptionsChanged(): void;
  clear(): void;
  dispose(): void;
  handleCharSizeChanged(): void;
  handleResize(cols: number, rows: number): void;
};

type BrowserCore = {
  element?: HTMLElement;
  _bufferService: BufferService;
  _viewport?: Viewport;
  _selectionService?: { _model: { selectionStart?: [number, number] } };
  _scrollEventFilter?: (position: number) => boolean;
  _renderService?: { _renderer: { value?: DomRenderer } };
  options: { screenReaderMode?: boolean };
};

const RECENT_ROWS = 64;

function empty(metadata: Record<number, unknown>): boolean {
  for (const key in metadata) {
    if (Object.hasOwn(metadata, key)) return false;
  }
  return true;
}

function sameCells(a: Uint32Array, b: Uint32Array): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function cellKey(cells: Uint32Array): number {
  return cells[0]! ^ cells[1]! ^ cells[2]! ^ cells[cells.length - 3]!;
}

/** Private xterm.js 6.0.0 integration, applied per terminal. */
export function optimizeWebKitScrollback(terminal: object): void {
  const core: unknown = Reflect.get(terminal, "_core");
  if (!isBrowserCore(core)) return;
  const service = core._bufferService;
  const initial = service.buffer.lines.get(0);
  if (!initial || !(initial._data instanceof Uint32Array)) return;

  reuseHistory(service, initial);
  deferViewportSync(core);
  reuseRenderedRows(core);
}

function isBrowserCore(value: unknown): value is BrowserCore {
  if (typeof value !== "object" || value === null) return false;
  const service: unknown = Reflect.get(value, "_bufferService");
  if (typeof service !== "object" || !service) return false;
  const buffer: unknown = Reflect.get(service, "buffer");
  if (typeof buffer !== "object" || !buffer) return false;
  const lines: unknown = Reflect.get(buffer, "lines");
  return (
    typeof lines === "object" &&
    lines !== null &&
    typeof Reflect.get(lines, "get") === "function" &&
    typeof Reflect.get(lines, "set") === "function" &&
    typeof Reflect.get(lines, "recycle") === "function" &&
    typeof Reflect.get(service, "scroll") === "function"
  );
}

function reuseHistory(service: BufferService, initial: Line): void {
  const buffers = service.buffers;
  const stockScroll = service.scroll.bind(service);
  const stockResize = buffers.resize.bind(buffers);
  const stockReset = buffers.reset.bind(buffers);
  const stockCopy = initial.copyFrom;
  // Archived duplicates own their cell reference and wrap flag. A prototype per
  // width supplies the xterm methods and empty metadata, without retaining old cells.
  const shared = new WeakSet<Uint32Array>();
  const linePrototype: object = Object.getPrototypeOf(initial);
  const emptyMetadata = Object.freeze({});
  let packedPrototype: Line | undefined;
  const recent = new Map<number, Uint32Array>();
  let activeRing: Ring | undefined;
  let pendingBlank: Line | undefined;
  let blankTemplate: Line | undefined;
  let blankIsPlain = false;
  let columns = service.cols;
  let height = service.rows;

  function forgetUnshared(cells: Uint32Array): void {
    const key = cellKey(cells);
    if (recent.get(key) === cells) recent.delete(key);
  }

  function archive(line: Line, lines: Ring, position: number): Line | undefined {
    const cells = line._data;
    if (cells.length < 3 || !empty(line._combined) || !empty(line._extendedAttrs)) return undefined;
    const key = cellKey(cells);
    const candidate = recent.get(key);
    if (candidate === cells) return undefined;
    if (!candidate || !sameCells(cells, candidate)) {
      if (recent.size === RECENT_ROWS && !recent.has(key)) {
        const oldest = recent.keys().next();
        if (!oldest.done) recent.delete(oldest.value);
      }
      recent.set(key, cells);
      return undefined;
    }
    shared.add(candidate);
    if (packedPrototype?.length !== line.length) {
      // The pinned BufferLine prototype supplies the methods; initialize its plain fields below.
      // oxlint-disable-next-line typescript/no-unsafe-type-assertion
      packedPrototype = Object.create(linePrototype) as Line;
      packedPrototype.length = line.length;
      packedPrototype._combined = emptyMetadata;
      packedPrototype._extendedAttrs = emptyMetadata;
    }
    let history: Line;
    if (lines.isFull) {
      // The line entering history can immediately become the writable blank. Use
      // the trimmed row's header for its history position and let stock recycle
      // the outgoing screen row. No cells, metadata or row need allocating.
      const retired = lines.get(0);
      if (!retired) return undefined;
      history = retired;
      if (history._data !== candidate) {
        if (!shared.has(history._data)) forgetUnshared(history._data);
        history._data = candidate;
      }
      if (history.length !== line.length) history.length = line.length;
      if (history._combined !== emptyMetadata) {
        history._combined = emptyMetadata;
        history._extendedAttrs = emptyMetadata;
      }
      lines.set(0, line);
    } else {
      // The prototype supplies every field except the per-row cells and wrap flag set here.
      // oxlint-disable-next-line typescript/no-unsafe-type-assertion
      history = Object.create(packedPrototype) as Line;
      history._data = candidate;
    }
    history.isWrapped = line.isWrapped;
    lines.set(position, history);
    return line;
  }

  function copyBlank(this: Line, source: Line): void {
    const cells = this._data;
    if (shared.has(cells)) {
      if (this.length === source.length) this._data = new Uint32Array(cells.length);
    } else {
      forgetUnshared(cells);
    }
    if (this._combined === emptyMetadata) {
      this._combined = {};
      this._extendedAttrs = {};
    }
    if (blankTemplate !== source) {
      // BufferService reuses the same blank template until its width or
      // erase attributes change. Only its wrap flag changes in between.
      blankTemplate = source;
      blankIsPlain = empty(source._combined) && empty(source._extendedAttrs);
    }
    if (
      this.length === source.length &&
      blankIsPlain &&
      empty(this._combined) &&
      empty(this._extendedAttrs)
    ) {
      this._data.set(source._data);
      this.isWrapped = source.isWrapped;
      return;
    }
    stockCopy.call(this, source);
  }

  const stockClone = initial.clone;
  function cloneBlank(this: Line): Line {
    const row = pendingBlank;
    pendingBlank = undefined;
    if (!row) return stockClone.call(this);
    copyBlank.call(row, this);
    return row;
  }

  function attachRing(lines: Ring): void {
    activeRing = lines;
    recent.clear();
    const recycle = lines.recycle.bind(lines);
    lines.recycle = () => {
      const retired = recycle();
      if (retired.copyFrom !== copyBlank) retired.copyFrom = copyBlank;
      return retired;
    };
  }

  buffers.resize = (cols, rows) => {
    const normal = buffers.normal;
    if (normal.lines === activeRing) {
      // Width changes can edit all history cells. At the same width only
      // the rows that can be promoted into a taller screen need to detach.
      const first = cols === columns ? Math.max(0, normal.ybase - Math.max(0, rows - height)) : 0;
      for (let i = first; i < normal.ybase; i += 1) {
        const line = normal.lines.get(i);
        if (line && shared.has(line._data)) {
          line._data = line._data.slice();
          if (line._combined === emptyMetadata) {
            line._combined = {};
            line._extendedAttrs = {};
          }
        }
      }
      recent.clear();
    }
    stockResize(cols, rows);
    columns = cols;
    height = rows;
  };
  buffers.reset = () => {
    activeRing = undefined;
    recent.clear();
    stockReset();
  };

  service.scroll = (attributes, wrapped) => {
    const buffer = service.buffer;
    const { lines, scrollTop, scrollBottom, ybase } = buffer;
    if (
      buffer !== buffers.normal ||
      // xterm clears the previous line after scrolling a wide glyph across the margin.
      (wrapped === true && service.rows === 1) ||
      scrollTop !== 0 ||
      ybase + scrollBottom !== lines.length - 1 ||
      lines.maxLength <= lines.length - ybase ||
      (lines.isFull && ybase === 0)
    ) {
      stockScroll(attributes, wrapped);
      return;
    }
    const leaving = lines.get(ybase);
    if (!leaving) {
      stockScroll(attributes, wrapped);
      return;
    }

    // Attaching captures recycle in a closure. Enter that scope only on a
    // ring change, since a full terminal can scroll once every three bytes.
    if (activeRing !== lines) attachRing(lines);
    const previous = pendingBlank;
    pendingBlank = archive(leaving, lines, ybase);
    const template = service._cachedBlankLine;
    const previousClone =
      pendingBlank &&
      !lines.isFull &&
      template?.length === service.cols &&
      template.getFg(0) === attributes.fg &&
      template.getBg(0) === attributes.bg
        ? template.clone
        : undefined;
    if (template && previousClone) template.clone = cloneBlank;
    try {
      stockScroll(attributes, wrapped);
    } finally {
      if (template && previousClone) template.clone = previousClone;
      pendingBlank = previous;
    }
  };
}

function deferViewportSync(core: BrowserCore): void {
  const service = core._bufferService;
  let previousBuffer: Buffer | undefined;
  let previousPosition: number | undefined;
  // The pinned xterm patch calls this before allocating the event.
  core._scrollEventFilter = (position) => {
    const buffer = service.buffer;
    if (
      previousBuffer === buffer &&
      previousPosition === position &&
      buffer.lines.isFull &&
      !service.isUserScrolling &&
      !core.options.screenReaderMode &&
      !core._selectionService?._model.selectionStart
    )
      return false;
    previousBuffer = buffer;
    previousPosition = position;
    return true;
  };

  const viewport = core._viewport;
  const element = core.element;
  if (
    !element ||
    typeof viewport?._register !== "function" ||
    typeof viewport?._sync !== "function" ||
    typeof viewport._renderService?.addRefreshCallback !== "function" ||
    typeof viewport.scrollLines !== "function" ||
    typeof viewport.scrollToLine !== "function"
  )
    return;
  const sync = viewport._sync.bind(viewport);
  const scrollLines = viewport.scrollLines.bind(viewport);
  const scrollToLine = viewport.scrollToLine.bind(viewport);
  let requestPending = false;
  let callbackQueued = false;

  function flush(): void {
    if (!requestPending) return;
    requestPending = false;
    sync();
  }

  // The native wheel handler reads the scrollbar before the queued paint.
  element.addEventListener("wheel", flush, { capture: true, passive: true });
  viewport._register({ dispose: () => element.removeEventListener("wheel", flush, true) });

  viewport._sync = (position) => {
    if (position !== undefined || service.isUserScrolling || core.options.screenReaderMode) {
      sync(position);
      return;
    }
    requestPending = true;
    if (callbackQueued) return;
    callbackQueued = true;
    viewport._renderService.addRefreshCallback(() => {
      callbackQueued = false;
      flush();
    });
  };
  viewport.scrollLines = (delta) => {
    flush();
    scrollLines(delta);
  };
  viewport.scrollToLine = (line, disableSmoothScroll) => {
    flush();
    scrollToLine(line, disableSmoothScroll);
  };
}

function reuseRenderedRows(core: BrowserCore): void {
  const renderer = core._renderService?._renderer.value;
  if (
    !renderer ||
    typeof renderer._rowFactory?.createRow !== "function" ||
    !Array.isArray(renderer._rowElements) ||
    typeof renderer._handleOptionsChanged !== "function"
  )
    return;

  const factory = renderer._rowFactory;
  const decorations = factory._decorationService._decorations;
  const createRow = factory.createRow.bind(factory);
  const optionsChanged = renderer._handleOptionsChanged.bind(renderer);
  const resize = renderer.handleResize.bind(renderer);
  const clear = renderer.clear.bind(renderer);
  const charSizeChanged = renderer.handleCharSizeChanged.bind(renderer);
  const dispose = renderer.dispose.bind(renderer);
  const inspected = new WeakSet<HTMLDivElement>();
  const rows = new Map<
    number,
    {
      cells: Uint32Array;
      colors: object;
      width: number;
      nodes: HTMLSpanElement[];
      cursorColumn: number;
      cursorVisible: boolean;
      inactiveStyle: string | undefined;
    }
  >();

  function guardReplacement(elements: readonly HTMLDivElement[]): void {
    for (const row of elements) {
      if (inspected.has(row)) continue;
      inspected.add(row);
      const replace = row.replaceChildren.bind(row);
      row.replaceChildren = (...nodes) => {
        let child = row.firstChild;
        let offset = 0;
        while (child && child === nodes[offset]) {
          child = child.nextSibling;
          offset += 1;
        }
        if (child === null && offset === nodes.length) return;
        replace(...nodes);
      };
    }
  }

  guardReplacement(renderer._rowElements);
  renderer._handleOptionsChanged = () => {
    rows.clear();
    optionsChanged();
  };
  const colorsChanged = factory._themeService.onChangeColors(() => rows.clear());
  renderer.dispose = () => {
    colorsChanged.dispose();
    rows.clear();
    dispose();
  };
  renderer.clear = () => {
    rows.clear();
    clear();
  };
  renderer.handleResize = (cols, visibleRows) => {
    rows.clear();
    resize(cols, visibleRows);
    guardReplacement(renderer._rowElements);
  };
  renderer.handleCharSizeChanged = () => {
    rows.clear();
    charSizeChanged();
  };

  factory.createRow = (
    line,
    absoluteRow,
    cursor,
    style,
    inactive,
    cursorX,
    blink,
    width,
    widths,
    linkStart,
    linkEnd,
  ) => {
    const row = absoluteRow - core._bufferService.buffer.ydisp;
    const colors = factory._themeService.colors;
    // The unfocused cursor is static. Its column still changes how xterm
    // groups cells, even when the terminal has hidden the cursor.
    const cursorColumn = cursor ? cursorX : -1;
    const cursorVisible =
      cursor && factory._coreService.isCursorInitialized && !factory._coreService.isCursorHidden;
    const inactiveStyle = cursor ? inactive : undefined;
    const eligible =
      (!cursor || !factory._coreBrowserService.isFocused) &&
      linkStart === -1 &&
      linkEnd === -1 &&
      !factory._selectionStart &&
      !factory._selectionEnd &&
      factory._characterJoinerService._characterJoiners.length === 0 &&
      decorations._array.length === 0 &&
      decorations._insertedValues.length === 0 &&
      empty(line._combined) &&
      empty(line._extendedAttrs);
    const previous = rows.get(row);
    const cells = line._data;
    if (
      eligible &&
      previous?.colors === colors &&
      previous.width === width &&
      previous.cursorColumn === cursorColumn &&
      previous.cursorVisible === cursorVisible &&
      previous.inactiveStyle === inactiveStyle &&
      previous.cells.length === cells.length
    ) {
      let offset = 0;
      while (offset < cells.length && previous.cells[offset] === cells[offset]) offset += 1;
      if (offset === cells.length) return previous.nodes;
    }
    const nodes = createRow(
      line,
      absoluteRow,
      cursor,
      style,
      inactive,
      cursorX,
      blink,
      width,
      widths,
      linkStart,
      linkEnd,
    );
    if (eligible) {
      const saved =
        previous?.cells.length === cells.length ? previous.cells : new Uint32Array(cells.length);
      saved.set(cells);
      rows.set(row, {
        cells: saved,
        colors,
        width,
        nodes,
        cursorColumn,
        cursorVisible,
        inactiveStyle,
      });
    } else {
      rows.delete(row);
    }
    return nodes;
  };
}
