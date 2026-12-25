// Zero-dependency WebAssembly bridge for vendored libghostty-vt (Ghostty 1.4.0).
// Exposes window.GhosttyVT for Mux Mobile PWA and Node.js verification tests.
(function (root) {
  "use strict";

  const WASM_URL = "/ghostty-vt.wasm";

  // Mux desktop warm-slabs default terminal theme.
  const DEFAULT_BG = [0x15, 0x12, 0x10];
  const DEFAULT_FG = [0xec, 0xe8, 0xdf];
  const DEFAULT_CURSOR = [0xf2, 0x9a, 0x6b];
  const DEFAULT_ANSI_16 = [
    [0x1c, 0x1b, 0x18], // 0 black
    [0xd0, 0x70, 0x8b], // 1 red (rose)
    [0x6b, 0xbd, 0x8a], // 2 green
    [0xd8, 0xa3, 0x5c], // 3 yellow (gold)
    [0x6b, 0x9e, 0xf2], // 4 blue
    [0xc2, 0x88, 0xd6], // 5 magenta
    [0x3f, 0xb3, 0xb5], // 6 cyan (teal)
    [0xd8, 0xd2, 0xc7], // 7 white
    [0x57, 0x52, 0x4b], // 8 bright black
    [0xe8, 0x8a, 0xa4], // 9 bright red
    [0x8a, 0xd4, 0xa5], // 10 bright green
    [0xf2, 0x9a, 0x6b], // 11 bright yellow (peach)
    [0x8f, 0xb8, 0xff], // 12 bright blue
    [0xd8, 0xa8, 0xe8], // 13 bright magenta
    [0x68, 0xcf, 0xd1], // 14 bright cyan
    [0xf6, 0xf2, 0xeb], // 15 bright white
  ];

  const CURSOR_STYLES = ["bar", "block", "underline", "hollow"];

  // Precomputed 1-char ASCII lookup table to avoid per-cell allocations.
  const ASCII = new Array(128);
  for (let i = 0; i < 128; i++) {
    ASCII[i] = String.fromCharCode(i);
  }

  const utf8Encoder = new TextEncoder();
  const utf8Decoder = new TextDecoder("utf-8");

  let wasmExports = null;
  let wasmMemory = null;
  let readyPromise = null;

  // Cached typed views over wasmMemory.buffer; always refreshed when buffer grows.
  let cachedBuffer = null;
  let cachedByteLength = 0;
  let cachedU8 = null;
  let cachedView = null;

  // Active terminal callback table keyed by numeric term id.
  let nextTermId = 1;
  const termRegistry = new Map();

  function refreshMemory() {
    const buf = wasmMemory.buffer;
    if (buf !== cachedBuffer || buf.byteLength !== cachedByteLength) {
      cachedBuffer = buf;
      cachedByteLength = buf.byteLength;
      cachedU8 = new Uint8Array(buf);
      cachedView = new DataView(buf);
    }
  }

  function memU8() {
    refreshMemory();
    return cachedU8;
  }

  function memView() {
    refreshMemory();
    return cachedView;
  }

  function nowMs() {
    if (typeof performance !== "undefined" && typeof performance.now === "function") {
      return performance.now();
    }
    return Date.now();
  }

  function normalizeRgb(color, fallback) {
    if (Array.isArray(color) && color.length >= 3) {
      return [color[0] & 0xff, color[1] & 0xff, color[2] & 0xff];
    }
    if (typeof color === "string") {
      const m = /^#?([0-9a-fA-F]{6})$/.exec(color.trim());
      if (m) {
        const n = parseInt(m[1], 16);
        return [(n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff];
      }
    }
    return fallback;
  }

  function packRgb(rgb) {
    return ((rgb[0] & 0xff) << 16) | ((rgb[1] & 0xff) << 8) | (rgb[2] & 0xff);
  }

  function buildImportObject() {
    return {
      env: {
        mux_on_response: function (termId, ptr, len) {
          if (len === 0) return;
          const entry = termRegistry.get(termId);
          if (!entry || typeof entry.onResponse !== "function") return;
          const u8 = memU8();
          const copy = u8.slice(ptr, ptr + len);
          try {
            entry.onResponse(copy);
          } catch (_err) {
            // Never propagate host callback exceptions across the WASM boundary.
          }
        },
        mux_on_title: function (termId, ptr, len) {
          const entry = termRegistry.get(termId);
          if (!entry || typeof entry.onTitle !== "function") return;
          const u8 = memU8();
          const title = len > 0 ? utf8Decoder.decode(u8.subarray(ptr, ptr + len)) : "";
          try {
            entry.onTitle(title);
          } catch (_err) {
            // Never propagate host callback exceptions across the WASM boundary.
          }
        },
      },
    };
  }

  function bindInstance(instance) {
    wasmExports = instance.exports;
    wasmMemory = wasmExports.memory;
    cachedBuffer = null;
    cachedByteLength = 0;
    cachedU8 = null;
    cachedView = null;
  }

  async function instantiateFromBytes(rawBytes) {
    let bufferSource = rawBytes;
    if (ArrayBuffer.isView(rawBytes)) {
      bufferSource = rawBytes.buffer.slice(
        rawBytes.byteOffset,
        rawBytes.byteOffset + rawBytes.byteLength
      );
    }
    const result = await WebAssembly.instantiate(bufferSource, buildImportObject());
    const instance = result.instance || result;
    bindInstance(instance);
  }

  function readyFromBytes(arrayBuffer) {
    if (wasmExports) {
      return Promise.resolve();
    }
    if (!readyPromise) {
      readyPromise = instantiateFromBytes(arrayBuffer).catch(function (err) {
        readyPromise = null;
        throw err;
      });
    }
    return readyPromise;
  }

  function ready() {
    if (wasmExports) {
      return Promise.resolve();
    }
    if (!readyPromise) {
      readyPromise = (async function () {
        const response = await fetch(WASM_URL);
        if (!response.ok) {
          throw new Error("Failed to fetch " + WASM_URL + " (" + response.status + ")");
        }
        const imports = buildImportObject();
        if (typeof WebAssembly.instantiateStreaming === "function") {
          try {
            const streamed = await WebAssembly.instantiateStreaming(response.clone(), imports);
            bindInstance(streamed.instance);
            return;
          } catch (_streamErr) {
            // Fallback to ArrayBuffer instantiation (e.g. unexpected Content-Type).
          }
        }
        const bytes = await response.arrayBuffer();
        const result = await WebAssembly.instantiate(bytes, imports);
        bindInstance(result.instance || result);
      })().catch(function (err) {
        readyPromise = null;
        throw err;
      });
    }
    return readyPromise;
  }

  function isReady() {
    return wasmExports !== null;
  }

  function toUint8Array(input) {
    if (typeof input === "string") {
      return utf8Encoder.encode(input);
    }
    if (input instanceof Uint8Array) {
      return input;
    }
    if (ArrayBuffer.isView(input)) {
      return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    }
    if (input instanceof ArrayBuffer) {
      return new Uint8Array(input);
    }
    return new Uint8Array(0);
  }

  function createTerminal(opts) {
    if (!wasmExports) {
      throw new Error("GhosttyVT is not ready; await GhosttyVT.ready() first");
    }

    const cfg = opts || {};
    const cols = Math.max(1, Math.min(1000, (cfg.cols || 80) | 0));
    const rows = Math.max(1, Math.min(1000, (cfg.rows || 24) | 0));
    const scrollback =
      cfg.scrollback === undefined || cfg.scrollback === null
        ? 2000
        : Math.max(0, cfg.scrollback | 0);

    const bg = normalizeRgb(cfg.bg, DEFAULT_BG);
    const fg = normalizeRgb(cfg.fg, DEFAULT_FG);
    const cursorColor = normalizeRgb(cfg.cursorColor, DEFAULT_CURSOR);

    // Build initial palette: start with Mux's 16 ANSI colors, then apply any caller overrides.
    const overrideCount = Array.isArray(cfg.palette) ? Math.min(256, cfg.palette.length) : 0;
    const paletteCount = Math.max(DEFAULT_ANSI_16.length, overrideCount);
    const paletteBytesLen = paletteCount * 3;
    const palettePtr = wasmExports.mux_wasm_alloc(paletteBytesLen);
    if (palettePtr === 0) {
      throw new Error("GhosttyVT failed to allocate palette buffer");
    }
    try {
      const u8 = memU8();
      for (let i = 0; i < paletteCount; i++) {
        let entry = i < DEFAULT_ANSI_16.length ? DEFAULT_ANSI_16[i] : null;
        if (i < overrideCount && cfg.palette[i] != null) {
          entry = normalizeRgb(cfg.palette[i], entry || DEFAULT_FG);
        }
        if (entry) {
          u8[palettePtr + i * 3] = entry[0];
          u8[palettePtr + i * 3 + 1] = entry[1];
          u8[palettePtr + i * 3 + 2] = entry[2];
        }
      }

      const id = nextTermId++;
      termRegistry.set(id, {
        onResponse: typeof cfg.onResponse === "function" ? cfg.onResponse : null,
        onTitle: typeof cfg.onTitle === "function" ? cfg.onTitle : null,
      });

      const handle = wasmExports.mux_term_new(
        id,
        cols,
        rows,
        scrollback,
        packRgb(bg),
        packRgb(fg),
        packRgb(cursorColor),
        palettePtr,
        paletteCount
      );
      if (handle === 0) {
        termRegistry.delete(id);
        throw new Error("GhosttyVT failed to create terminal");
      }

      const scrollBufPtr = wasmExports.mux_wasm_alloc(16);
      if (scrollBufPtr === 0) {
        wasmExports.mux_term_free(handle);
        termRegistry.delete(id);
        throw new Error("GhosttyVT failed to allocate scroll buffer");
      }

      let disposed = false;
      let writeBufPtr = 0;
      let writeBufCap = 0;

      function ensureWriteBuf(needed) {
        if (needed <= writeBufCap && writeBufPtr !== 0) {
          return writeBufPtr;
        }
        if (writeBufPtr !== 0) {
          wasmExports.mux_wasm_free(writeBufPtr, writeBufCap);
          writeBufPtr = 0;
          writeBufCap = 0;
        }
        const nextCap = Math.max(4096, needed);
        const ptr = wasmExports.mux_wasm_alloc(nextCap);
        if (ptr === 0) {
          throw new Error("GhosttyVT out of memory allocating write buffer");
        }
        writeBufPtr = ptr;
        writeBufCap = nextCap;
        return ptr;
      }

      return {
        write: function (data) {
          if (disposed || data === null || data === undefined) return;
          const bytes = toUint8Array(data);
          if (bytes.byteLength === 0) return;
          const ptr = ensureWriteBuf(bytes.byteLength);
          memU8().set(bytes, ptr);
          wasmExports.mux_term_write(handle, ptr, bytes.byteLength, nowMs());
        },

        resize: function (newCols, newRows) {
          if (disposed) return;
          const c = Math.max(1, Math.min(1000, newCols | 0));
          const r = Math.max(1, Math.min(1000, newRows | 0));
          const rc = wasmExports.mux_term_resize(handle, c, r);
          if (rc !== 0) {
            throw new Error("GhosttyVT resize failed (" + rc + ")");
          }
        },

        scrollLines: function (delta) {
          if (disposed) return;
          wasmExports.mux_term_scroll_lines(handle, delta | 0);
        },

        scrollToBottom: function () {
          if (disposed) return;
          wasmExports.mux_term_scroll_to_bottom(handle);
        },

        getScrollInfo: function () {
          if (disposed) {
            return {
              totalRows: 0,
              viewportRows: 0,
              offsetFromBottom: 0,
              isAtBottom: true,
            };
          }
          wasmExports.mux_term_scroll_info(handle, scrollBufPtr);
          const dv = memView();
          const totalRows = dv.getUint32(scrollBufPtr, true);
          const viewportRows = dv.getUint32(scrollBufPtr + 4, true);
          const offsetFromBottom = dv.getUint32(scrollBufPtr + 8, true);
          const isAtBottom = dv.getUint32(scrollBufPtr + 12, true) !== 0;
          return {
            totalRows: totalRows,
            viewportRows: viewportRows,
            offsetFromBottom: offsetFromBottom,
            isAtBottom: isAtBottom,
          };
        },

        snapshot: function () {
          if (disposed) {
            return {
              cols: 0,
              rows: 0,
              dirty: 0,
              bg: bg.slice(),
              fg: fg.slice(),
              cursorColor: cursorColor.slice(),
              cursor: { visible: false, blinking: false, x: 0, y: 0, style: "block" },
              scroll: {
                totalRows: 0,
                viewportRows: 0,
                offsetFromBottom: 0,
                isAtBottom: true,
              },
              rowsData: [],
              rowsInUse: 0,
            };
          }

          const hdrPtr = wasmExports.mux_term_snapshot(handle, nowMs());
          if (hdrPtr === 0) {
            throw new Error("GhosttyVT snapshot failed");
          }

          // Re-acquire views after WASM call in case linear memory grew.
          const u8 = memU8();
          const dv = memView();

          const snapCols = dv.getUint16(hdrPtr, true);
          const snapRows = dv.getUint16(hdrPtr + 2, true);
          const dirty = u8[hdrPtr + 4];
          const snapBg = [u8[hdrPtr + 5], u8[hdrPtr + 6], u8[hdrPtr + 7]];
          const snapFg = [u8[hdrPtr + 8], u8[hdrPtr + 9], u8[hdrPtr + 10]];
          const cursorVisible = u8[hdrPtr + 11] !== 0;
          const cursorBlinking = u8[hdrPtr + 12] !== 0;
          const cursorStyleCode = u8[hdrPtr + 13];
          const snapCursorColor = [u8[hdrPtr + 14], u8[hdrPtr + 15], u8[hdrPtr + 16]];
          const cursorX = dv.getUint16(hdrPtr + 18, true);
          const cursorY = dv.getUint16(hdrPtr + 20, true);
          const rowsInUse = dv.getUint16(hdrPtr + 22, true);

          const scrollTotal = dv.getUint32(hdrPtr + 24, true);
          const scrollViewport = dv.getUint32(hdrPtr + 28, true);
          const scrollOffsetBottom = dv.getUint32(hdrPtr + 32, true);
          const scrollIsAtBottom = dv.getUint32(hdrPtr + 36, true) !== 0;

          const rowDirtyPtr = dv.getUint32(hdrPtr + 40, true);
          const cellsPtr = dv.getUint32(hdrPtr + 44, true);
          const textPtr = dv.getUint32(hdrPtr + 48, true);

          const rowsData = new Array(snapRows);
          let cellOff = cellsPtr;

          for (let y = 0; y < snapRows; y++) {
            const rowDirty = rowDirtyPtr !== 0 && u8[rowDirtyPtr + y] !== 0;
            const cells = new Array(snapCols);
            for (let x = 0; x < snapCols; x++) {
              const flags = u8[cellOff + 9];
              const underline = u8[cellOff + 10];
              const width = u8[cellOff + 11];
              const tOff = dv.getUint32(cellOff + 12, true);
              const tLen = dv.getUint32(cellOff + 16, true);

              let text = "";
              if (tLen === 1) {
                const b0 = u8[textPtr + tOff];
                text = b0 < 128 ? ASCII[b0] : utf8Decoder.decode(u8.subarray(textPtr + tOff, textPtr + tOff + 1));
              } else if (tLen > 1) {
                text = utf8Decoder.decode(u8.subarray(textPtr + tOff, textPtr + tOff + tLen));
              }

              cells[x] = {
                text: text,
                fg: [u8[cellOff], u8[cellOff + 1], u8[cellOff + 2]],
                bg: [u8[cellOff + 3], u8[cellOff + 4], u8[cellOff + 5]],
                ulColor: [u8[cellOff + 6], u8[cellOff + 7], u8[cellOff + 8]],
                bold: (flags & 1) !== 0,
                italic: (flags & 2) !== 0,
                faint: (flags & 4) !== 0,
                inverse: (flags & 8) !== 0,
                invisible: (flags & 16) !== 0,
                strike: (flags & 32) !== 0,
                overline: (flags & 64) !== 0,
                underline: underline,
                width: width,
              };
              cellOff += 20;
            }
            rowsData[y] = {
              dirty: rowDirty,
              cells: cells,
            };
          }

          return {
            cols: snapCols,
            rows: snapRows,
            dirty: dirty,
            bg: snapBg,
            fg: snapFg,
            cursorColor: snapCursorColor,
            cursor: {
              visible: cursorVisible,
              blinking: cursorBlinking,
              x: cursorX,
              y: cursorY,
              style: CURSOR_STYLES[cursorStyleCode] || "block",
            },
            scroll: {
              totalRows: scrollTotal,
              viewportRows: scrollViewport,
              offsetFromBottom: scrollOffsetBottom,
              isAtBottom: scrollIsAtBottom,
            },
            rowsData: rowsData,
            rowsInUse: rowsInUse,
          };
        },

        reset: function () {
          if (disposed) return;
          wasmExports.mux_term_reset(handle);
        },

        dispose: function () {
          if (disposed) return;
          disposed = true;
          termRegistry.delete(id);
          if (writeBufPtr !== 0) {
            wasmExports.mux_wasm_free(writeBufPtr, writeBufCap);
            writeBufPtr = 0;
            writeBufCap = 0;
          }
          wasmExports.mux_wasm_free(scrollBufPtr, 16);
          wasmExports.mux_term_free(handle);
        },
      };
    } finally {
      wasmExports.mux_wasm_free(palettePtr, paletteBytesLen);
    }
  }

  const GhosttyVT = {
    ready: ready,
    readyFromBytes: readyFromBytes,
    isReady: isReady,
    createTerminal: createTerminal,
    DEFAULT_THEME: {
      bg: DEFAULT_BG.slice(),
      fg: DEFAULT_FG.slice(),
      cursorColor: DEFAULT_CURSOR.slice(),
      palette: DEFAULT_ANSI_16.map(function (c) {
        return c.slice();
      }),
    },
  };

  root.GhosttyVT = GhosttyVT;
  if (typeof window !== "undefined" && window !== root) {
    window.GhosttyVT = GhosttyVT;
  }
  if (typeof module !== "undefined" && module.exports) {
    module.exports = GhosttyVT;
  }
})(typeof window !== "undefined" ? window : globalThis);
