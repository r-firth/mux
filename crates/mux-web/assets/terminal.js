// Self-contained VT100 / xterm Canvas terminal emulator for Mux Mobile PWA.
// Zero external dependencies: UTF-8, 16/256/truecolor, bold/dim/italic/underline/inverse,
// alternate screen, scrollback ring buffer, touch scroll, IME & soft keyboard input.
(function (global) {
  "use strict";

  const DEFAULT_BG = "#111110";
  const DEFAULT_FG = "#eeeae3";
  const CURSOR_COLOR = "#f29a6b";

  // Warm-slabs tuned 16-color ANSI palette.
  const ANSI_16 = [
    "#1c1b18", // 0 black
    "#d0708b", // 1 red (rose)
    "#6bbd8a", // 2 green
    "#d8a35c", // 3 yellow (gold)
    "#6b9ef2", // 4 blue
    "#c288d6", // 5 magenta
    "#3fb3b5", // 6 cyan (teal)
    "#d8d2c7", // 7 white
    "#57524b", // 8 bright black
    "#e88aa4", // 9 bright red
    "#8ad4a5", // 10 bright green
    "#f29a6b", // 11 bright yellow (peach)
    "#8fb8ff", // 12 bright blue
    "#d8a8e8", // 13 bright magenta
    "#68cfd1", // 14 bright cyan
    "#f6f2eb", // 15 bright white
  ];

  function xterm256Color(index) {
    if (index < 0 || index > 255) {
      return DEFAULT_FG;
    }
    if (index < 16) {
      return ANSI_16[index];
    }
    if (index < 232) {
      const n = index - 16;
      const r = Math.floor(n / 36);
      const g = Math.floor((n % 36) / 6);
      const b = n % 6;
      const levels = [0, 95, 135, 175, 215, 255];
      return `rgb(${levels[r]},${levels[g]},${levels[b]})`;
    }
    const gray = 8 + (index - 232) * 10;
    return `rgb(${gray},${gray},${gray})`;
  }

  function makeCell(ch, style) {
    return {
      ch: ch || " ",
      fg: style.fg,
      bg: style.bg,
      bold: style.bold,
      dim: style.dim,
      italic: style.italic,
      underline: style.underline,
      inverse: style.inverse,
      strike: style.strike,
    };
  }

  function defaultStyle() {
    return {
      fg: null,
      bg: null,
      bold: false,
      dim: false,
      italic: false,
      underline: false,
      inverse: false,
      strike: false,
    };
  }

  function cloneStyle(s) {
    return {
      fg: s.fg,
      bg: s.bg,
      bold: s.bold,
      dim: s.dim,
      italic: s.italic,
      underline: s.underline,
      inverse: s.inverse,
      strike: s.strike,
    };
  }

  class ScreenBuffer {
    constructor(cols, rows, maxScrollback) {
      this.cols = cols;
      this.rows = rows;
      this.maxScrollback = maxScrollback;
      this.scrollback = [];
      this.lines = [];
      this.scrollTop = 0;
      this.scrollBottom = rows - 1;
      this.cx = 0;
      this.cy = 0;
      this.wrapNext = false;
      this.saved = null;
      this.resetLines();
    }

    blankRow() {
      const row = new Array(this.cols);
      const st = defaultStyle();
      for (let i = 0; i < this.cols; i++) {
        row[i] = makeCell(" ", st);
      }
      return row;
    }

    resetLines() {
      this.lines = [];
      for (let r = 0; r < this.rows; r++) {
        this.lines.push(this.blankRow());
      }
      this.scrollTop = 0;
      this.scrollBottom = this.rows - 1;
      this.cx = 0;
      this.cy = 0;
      this.wrapNext = false;
    }

    resize(newCols, newRows) {
      const next = [];
      for (let r = 0; r < newRows; r++) {
        const old = this.lines[r];
        const row = new Array(newCols);
        const st = defaultStyle();
        for (let c = 0; c < newCols; c++) {
          row[c] = old && c < old.length ? old[c] : makeCell(" ", st);
        }
        next.push(row);
      }
      this.cols = newCols;
      this.rows = newRows;
      this.lines = next;
      this.scrollTop = 0;
      this.scrollBottom = Math.max(0, newRows - 1);
      this.cx = Math.min(this.cx, Math.max(0, newCols - 1));
      this.cy = Math.min(this.cy, Math.max(0, newRows - 1));
      this.wrapNext = false;
    }

    scrollUp(count) {
      const n = Math.max(1, count || 1);
      for (let i = 0; i < n; i++) {
        const removed = this.lines.splice(this.scrollTop, 1)[0];
        if (this.scrollTop === 0 && this.scrollBottom === this.rows - 1 && this.maxScrollback > 0) {
          this.scrollback.push(removed);
          if (this.scrollback.length > this.maxScrollback) {
            this.scrollback.shift();
          }
        }
        this.lines.splice(this.scrollBottom, 0, this.blankRow());
      }
    }

    scrollDown(count) {
      const n = Math.max(1, count || 1);
      for (let i = 0; i < n; i++) {
        this.lines.splice(this.scrollBottom, 1);
        this.lines.splice(this.scrollTop, 0, this.blankRow());
      }
    }
  }

  class MuxTerminal {
    constructor(options) {
      this.stage = options.stage;
      this.canvas = options.canvas;
      this.input = options.input;
      this.jumpBtn = options.jumpBtn;
      this.onData = options.onData || function () {};
      this.onResize = options.onResize || function () {};
      this.onTitle = options.onTitle || function () {};
      this.onCtrlChange = options.onCtrlChange || function () {};

      this.ctx = this.canvas.getContext("2d");
      this.fontFamily =
        'ui-monospace, "SF Mono", "JetBrains Mono", "Roboto Mono", Menlo, Consolas, monospace';
      this.fontSize = Math.max(10, Math.min(22, Number(options.fontSize) || 13));
      this.charW = 8;
      this.charH = 17;
      this.paddingX = 8;
      this.paddingY = 6;

      this.cols = 80;
      this.rows = 24;
      this.primary = new ScreenBuffer(this.cols, this.rows, 2000);
      this.alt = new ScreenBuffer(this.cols, this.rows, 0);
      this.buf = this.primary;
      this.style = defaultStyle();
      this.cursorVisible = true;
      this.autoWrap = true;
      this.focused = false;
      this.ctrlLatched = false;
      this.scrollOffset = 0; // lines scrolled up from live bottom
      this.bellUntil = 0;

      // VT parser state
      this.decoder = new TextDecoder("utf-8");
      this.state = "normal";
      this.csiBuf = "";
      this.oscBuf = "";
      this.dirty = true;
      this.rafId = null;
      this.composing = false;
      this.resizeTimer = null;

      this.measureFont();
      this.bindEvents();
      this.fit();
      this.scheduleRender();
    }

    measureFont() {
      this.ctx.font = `${this.fontSize}px ${this.fontFamily}`;
      const m = this.ctx.measureText("M");
      this.charW = Math.max(5, m.width);
      this.charH = Math.ceil(this.fontSize * 1.35);
    }

    setFontSize(size) {
      const clamped = Math.max(10, Math.min(22, size));
      if (clamped === this.fontSize) {
        return this.fontSize;
      }
      this.fontSize = clamped;
      this.measureFont();
      this.fit(true);
      return this.fontSize;
    }

    setCtrlLatched(val) {
      this.ctrlLatched = Boolean(val);
      this.onCtrlChange(this.ctrlLatched);
    }

    reset() {
      this.primary = new ScreenBuffer(this.cols, this.rows, 2000);
      this.alt = new ScreenBuffer(this.cols, this.rows, 0);
      this.buf = this.primary;
      this.style = defaultStyle();
      this.cursorVisible = true;
      this.autoWrap = true;
      this.scrollOffset = 0;
      this.state = "normal";
      this.csiBuf = "";
      this.oscBuf = "";
      this.decoder = new TextDecoder("utf-8");
      this.updateJumpButton();
      this.markDirty();
    }

    fit(immediate) {
      const rect = this.stage.getBoundingClientRect();
      if (rect.width < 20 || rect.height < 20) {
        return;
      }
      const dpr = Math.min(window.devicePixelRatio || 1, 3);
      const cw = Math.floor(rect.width * dpr);
      const ch = Math.floor(rect.height * dpr);
      if (this.canvas.width !== cw || this.canvas.height !== ch) {
        this.canvas.width = cw;
        this.canvas.height = ch;
      }

      const newCols = Math.max(
        20,
        Math.floor((rect.width - this.paddingX * 2) / this.charW)
      );
      const newRows = Math.max(
        6,
        Math.floor((rect.height - this.paddingY * 2) / this.charH)
      );

      if (newCols !== this.cols || newRows !== this.rows) {
        this.cols = newCols;
        this.rows = newRows;
        this.primary.resize(newCols, newRows);
        this.alt.resize(newCols, newRows);
        this.clampScroll();
        clearTimeout(this.resizeTimer);
        if (immediate) {
          this.onResize(this.cols, this.rows);
        } else {
          this.resizeTimer = setTimeout(() => {
            this.onResize(this.cols, this.rows);
          }, 90);
        }
      }
      this.markDirty();
    }

    focus() {
      this.input.focus({ preventScroll: true });
    }

    writeBytes(uint8Array) {
      const text = this.decoder.decode(uint8Array, { stream: true });
      if (text.length > 0) {
        this.writeText(text);
      }
    }

    writeText(text) {
      for (const ch of text) {
        this.processChar(ch);
      }
      this.clampScroll();
      this.markDirty();
    }

    processChar(ch) {
      const code = ch.codePointAt(0);
      if (this.state === "normal") {
        if (code === 0x1b) {
          this.state = "esc";
        } else if (code === 0x0d) {
          this.buf.cx = 0;
          this.buf.wrapNext = false;
        } else if (code === 0x0a || code === 0x0b || code === 0x0c) {
          this.lineFeed();
        } else if (code === 0x08) {
          if (this.buf.wrapNext) {
            this.buf.wrapNext = false;
          } else if (this.buf.cx > 0) {
            this.buf.cx--;
          }
        } else if (code === 0x09) {
          this.buf.wrapNext = false;
          this.buf.cx = Math.min(this.cols - 1, (Math.floor(this.buf.cx / 8) + 1) * 8);
        } else if (code === 0x07) {
          this.bellUntil = performance.now() + 140;
        } else if (code >= 0x20) {
          this.putChar(ch);
        }
        return;
      }

      if (this.state === "esc") {
        if (ch === "[") {
          this.state = "csi";
          this.csiBuf = "";
        } else if (ch === "]") {
          this.state = "osc";
          this.oscBuf = "";
        } else if (ch === "P" || ch === "_" || ch === "^") {
          this.state = "dcs";
        } else if (ch === "(" || ch === ")" || ch === "*" || ch === "+") {
          this.state = "charset";
        } else if (ch === "7") {
          this.saveCursor();
          this.state = "normal";
        } else if (ch === "8") {
          this.restoreCursor();
          this.state = "normal";
        } else if (ch === "M") {
          this.reverseIndex();
          this.state = "normal";
        } else if (ch === "D") {
          this.lineFeed();
          this.state = "normal";
        } else if (ch === "E") {
          this.buf.cx = 0;
          this.lineFeed();
          this.state = "normal";
        } else if (ch === "c") {
          this.reset();
          this.state = "normal";
        } else {
          this.state = "normal";
        }
        return;
      }

      if (this.state === "charset") {
        this.state = "normal";
        return;
      }

      if (this.state === "csi") {
        if (code >= 0x40 && code <= 0x7e) {
          this.handleCsi(this.csiBuf, ch);
          this.state = "normal";
        } else if (this.csiBuf.length < 128) {
          this.csiBuf += ch;
        } else {
          this.state = "normal";
        }
        return;
      }

      if (this.state === "osc") {
        if (code === 0x07) {
          this.handleOsc(this.oscBuf);
          this.state = "normal";
        } else if (code === 0x1b) {
          this.state = "osc_esc";
        } else if (this.oscBuf.length < 512) {
          this.oscBuf += ch;
        }
        return;
      }

      if (this.state === "osc_esc") {
        if (ch === "\\") {
          this.handleOsc(this.oscBuf);
        }
        this.state = "normal";
        return;
      }

      if (this.state === "dcs") {
        if (code === 0x1b) {
          this.state = "osc_esc";
        } else if (code === 0x07) {
          this.state = "normal";
        }
      }
    }

    putChar(ch) {
      if (this.buf.wrapNext) {
        if (this.autoWrap) {
          this.buf.cx = 0;
          this.lineFeed();
        }
        this.buf.wrapNext = false;
      }
      const row = this.buf.lines[this.buf.cy];
      if (row && this.buf.cx < this.cols) {
        row[this.buf.cx] = makeCell(ch, this.style);
      }
      if (this.buf.cx + 1 >= this.cols) {
        this.buf.wrapNext = true;
      } else {
        this.buf.cx++;
      }
    }

    lineFeed() {
      this.buf.wrapNext = false;
      if (this.buf.cy === this.buf.scrollBottom) {
        this.buf.scrollUp(1);
        if (this.scrollOffset > 0) {
          this.scrollOffset = Math.min(this.buf.scrollback.length, this.scrollOffset + 1);
        }
      } else if (this.buf.cy < this.rows - 1) {
        this.buf.cy++;
      }
    }

    reverseIndex() {
      this.buf.wrapNext = false;
      if (this.buf.cy === this.buf.scrollTop) {
        this.buf.scrollDown(1);
      } else if (this.buf.cy > 0) {
        this.buf.cy--;
      }
    }

    saveCursor() {
      this.buf.saved = {
        cx: this.buf.cx,
        cy: this.buf.cy,
        style: cloneStyle(this.style),
      };
    }

    restoreCursor() {
      if (this.buf.saved) {
        this.buf.cx = Math.min(this.cols - 1, this.buf.saved.cx);
        this.buf.cy = Math.min(this.rows - 1, this.buf.saved.cy);
        this.style = cloneStyle(this.buf.saved.style);
        this.buf.wrapNext = false;
      }
    }

    handleOsc(payload) {
      const sep = payload.indexOf(";");
      if (sep < 0) {
        return;
      }
      const code = payload.slice(0, sep);
      const val = payload.slice(sep + 1);
      if (code === "0" || code === "2") {
        this.onTitle(val);
      }
    }

    handleCsi(rawParams, final) {
      const isPrivate = rawParams.startsWith("?");
      const clean = isPrivate ? rawParams.slice(1) : rawParams.replace(/^[><=!]/, "");
      const params = clean === "" ? [] : clean.split(";").map((p) => (p === "" ? 0 : parseInt(p, 10) || 0));
      const p1 = params[0] || 0;
      const p2 = params[1] || 0;

      if (isPrivate) {
        if (final === "h" || final === "l") {
          const enable = final === "h";
          for (const mode of params) {
            if (mode === 25) {
              this.cursorVisible = enable;
            } else if (mode === 7) {
              this.autoWrap = enable;
            } else if (mode === 1049 || mode === 47 || mode === 1047) {
              if (enable) {
                this.saveCursor();
                this.alt.resize(this.cols, this.rows);
                this.alt.resetLines();
                this.buf = this.alt;
                this.scrollOffset = 0;
              } else {
                this.buf = this.primary;
                this.restoreCursor();
              }
            }
          }
        }
        return;
      }

      switch (final) {
        case "A":
          this.buf.cy = Math.max(this.buf.scrollTop, this.buf.cy - Math.max(1, p1));
          this.buf.wrapNext = false;
          break;
        case "B":
          this.buf.cy = Math.min(this.buf.scrollBottom, this.buf.cy + Math.max(1, p1));
          this.buf.wrapNext = false;
          break;
        case "C":
          this.buf.cx = Math.min(this.cols - 1, this.buf.cx + Math.max(1, p1));
          this.buf.wrapNext = false;
          break;
        case "D":
          this.buf.cx = Math.max(0, this.buf.cx - Math.max(1, p1));
          this.buf.wrapNext = false;
          break;
        case "E":
          this.buf.cx = 0;
          this.buf.cy = Math.min(this.rows - 1, this.buf.cy + Math.max(1, p1));
          this.buf.wrapNext = false;
          break;
        case "F":
          this.buf.cx = 0;
          this.buf.cy = Math.max(0, this.buf.cy - Math.max(1, p1));
          this.buf.wrapNext = false;
          break;
        case "G":
          this.buf.cx = Math.max(0, Math.min(this.cols - 1, Math.max(1, p1) - 1));
          this.buf.wrapNext = false;
          break;
        case "H":
        case "f":
          this.buf.cy = Math.max(0, Math.min(this.rows - 1, Math.max(1, p1) - 1));
          this.buf.cx = Math.max(0, Math.min(this.cols - 1, Math.max(1, p2) - 1));
          this.buf.wrapNext = false;
          break;
        case "d":
          this.buf.cy = Math.max(0, Math.min(this.rows - 1, Math.max(1, p1) - 1));
          this.buf.wrapNext = false;
          break;
        case "J":
          this.eraseDisplay(p1);
          break;
        case "K":
          this.eraseLine(p1);
          break;
        case "L": {
          const n = Math.max(1, p1);
          for (let i = 0; i < n; i++) {
            this.buf.lines.splice(this.buf.scrollBottom, 1);
            this.buf.lines.splice(this.buf.cy, 0, this.buf.blankRow());
          }
          break;
        }
        case "M": {
          const n = Math.max(1, p1);
          for (let i = 0; i < n; i++) {
            this.buf.lines.splice(this.buf.cy, 1);
            this.buf.lines.splice(this.buf.scrollBottom, 0, this.buf.blankRow());
          }
          break;
        }
        case "P": {
          const n = Math.max(1, p1);
          const row = this.buf.lines[this.buf.cy];
          if (row) {
            row.splice(this.buf.cx, n);
            while (row.length < this.cols) {
              row.push(makeCell(" ", this.style));
            }
          }
          break;
        }
        case "@": {
          const n = Math.max(1, p1);
          const row = this.buf.lines[this.buf.cy];
          if (row) {
            for (let i = 0; i < n; i++) {
              row.splice(this.buf.cx, 0, makeCell(" ", this.style));
            }
            row.length = this.cols;
          }
          break;
        }
        case "S":
          this.buf.scrollUp(Math.max(1, p1));
          break;
        case "T":
          this.buf.scrollDown(Math.max(1, p1));
          break;
        case "r": {
          const top = Math.max(1, p1 || 1) - 1;
          const bot = Math.min(this.rows, p2 || this.rows) - 1;
          if (top < bot) {
            this.buf.scrollTop = top;
            this.buf.scrollBottom = bot;
          } else {
            this.buf.scrollTop = 0;
            this.buf.scrollBottom = this.rows - 1;
          }
          this.buf.cx = 0;
          this.buf.cy = 0;
          this.buf.wrapNext = false;
          break;
        }
        case "s":
          this.saveCursor();
          break;
        case "u":
          this.restoreCursor();
          break;
        case "m":
          this.applySgr(params.length === 0 ? [0] : params);
          break;
        default:
          break;
      }
    }

    eraseDisplay(mode) {
      const blank = () => makeCell(" ", this.style);
      if (mode === 0) {
        this.eraseLine(0);
        for (let r = this.buf.cy + 1; r < this.rows; r++) {
          this.buf.lines[r] = Array.from({ length: this.cols }, blank);
        }
      } else if (mode === 1) {
        this.eraseLine(1);
        for (let r = 0; r < this.buf.cy; r++) {
          this.buf.lines[r] = Array.from({ length: this.cols }, blank);
        }
      } else if (mode === 2 || mode === 3) {
        for (let r = 0; r < this.rows; r++) {
          this.buf.lines[r] = Array.from({ length: this.cols }, blank);
        }
        if (mode === 3) {
          this.buf.scrollback = [];
          this.scrollOffset = 0;
        }
      }
    }

    eraseLine(mode) {
      const row = this.buf.lines[this.buf.cy];
      if (!row) {
        return;
      }
      const start = mode === 0 ? this.buf.cx : 0;
      const end = mode === 1 ? Math.min(this.cols - 1, this.buf.cx) : this.cols - 1;
      for (let c = start; c <= end; c++) {
        row[c] = makeCell(" ", this.style);
      }
    }

    applySgr(params) {
      for (let i = 0; i < params.length; i++) {
        const v = params[i];
        if (v === 0) {
          this.style = defaultStyle();
        } else if (v === 1) {
          this.style.bold = true;
        } else if (v === 2) {
          this.style.dim = true;
        } else if (v === 3) {
          this.style.italic = true;
        } else if (v === 4) {
          this.style.underline = true;
        } else if (v === 7) {
          this.style.inverse = true;
        } else if (v === 9) {
          this.style.strike = true;
        } else if (v === 22) {
          this.style.bold = false;
          this.style.dim = false;
        } else if (v === 23) {
          this.style.italic = false;
        } else if (v === 24) {
          this.style.underline = false;
        } else if (v === 27) {
          this.style.inverse = false;
        } else if (v === 29) {
          this.style.strike = false;
        } else if (v >= 30 && v <= 37) {
          this.style.fg = ANSI_16[v - 30];
        } else if (v === 39) {
          this.style.fg = null;
        } else if (v >= 40 && v <= 47) {
          this.style.bg = ANSI_16[v - 40];
        } else if (v === 49) {
          this.style.bg = null;
        } else if (v >= 90 && v <= 97) {
          this.style.fg = ANSI_16[v - 90 + 8];
        } else if (v >= 100 && v <= 107) {
          this.style.bg = ANSI_16[v - 100 + 8];
        } else if (v === 38 || v === 48) {
          const isFg = v === 38;
          const mode = params[i + 1];
          if (mode === 5 && i + 2 < params.length) {
            const col = xterm256Color(params[i + 2]);
            if (isFg) {
              this.style.fg = col;
            } else {
              this.style.bg = col;
            }
            i += 2;
          } else if (mode === 2 && i + 4 < params.length) {
            const r = Math.max(0, Math.min(255, params[i + 2]));
            const g = Math.max(0, Math.min(255, params[i + 3]));
            const b = Math.max(0, Math.min(255, params[i + 4]));
            const col = `rgb(${r},${g},${b})`;
            if (isFg) {
              this.style.fg = col;
            } else {
              this.style.bg = col;
            }
            i += 4;
          }
        }
      }
    }

    scrollBy(deltaLines) {
      const maxOffset = this.buf.scrollback.length;
      this.scrollOffset = Math.max(0, Math.min(maxOffset, this.scrollOffset + deltaLines));
      this.updateJumpButton();
      this.markDirty();
    }

    scrollToBottom() {
      this.scrollOffset = 0;
      this.updateJumpButton();
      this.markDirty();
    }

    clampScroll() {
      this.scrollOffset = Math.max(0, Math.min(this.buf.scrollback.length, this.scrollOffset));
      this.updateJumpButton();
    }

    updateJumpButton() {
      if (!this.jumpBtn) {
        return;
      }
      this.jumpBtn.classList.toggle("hidden", this.scrollOffset === 0);
    }

    markDirty() {
      this.dirty = true;
      this.scheduleRender();
    }

    scheduleRender() {
      if (this.rafId !== null) {
        return;
      }
      this.rafId = requestAnimationFrame(() => {
        this.rafId = null;
        if (this.dirty || performance.now() < this.bellUntil) {
          this.render();
        }
      });
    }

    render() {
      this.dirty = false;
      const ctx = this.ctx;
      const dpr = Math.min(window.devicePixelRatio || 1, 3);
      const width = this.canvas.width / dpr;
      const height = this.canvas.height / dpr;

      ctx.save();
      ctx.scale(dpr, dpr);

      const bellActive = performance.now() < this.bellUntil;
      ctx.fillStyle = bellActive ? "#231c18" : DEFAULT_BG;
      ctx.fillRect(0, 0, width, height);

      const sb = this.buf.scrollback;
      const total = sb.length + this.rows;
      const startLine = Math.max(0, total - this.rows - this.scrollOffset);

      ctx.textBaseline = "top";

      for (let r = 0; r < this.rows; r++) {
        const idx = startLine + r;
        const line = idx < sb.length ? sb[idx] : this.buf.lines[idx - sb.length];
        if (!line) {
          continue;
        }
        const y = this.paddingY + r * this.charH;
        for (let c = 0; c < this.cols; c++) {
          const cell = line[c];
          if (!cell) {
            continue;
          }
          const x = this.paddingX + c * this.charW;
          let fg = cell.fg || DEFAULT_FG;
          let bg = cell.bg;
          if (cell.inverse) {
            const prevFg = fg;
            fg = bg || DEFAULT_BG;
            bg = prevFg;
          }
          if (bg) {
            ctx.fillStyle = bg;
            ctx.fillRect(x, y, Math.ceil(this.charW) + 0.5, this.charH);
          }
          if (cell.ch && cell.ch !== " ") {
            const weight = cell.bold ? "700 " : "";
            const slant = cell.italic ? "italic " : "";
            ctx.font = `${slant}${weight}${this.fontSize}px ${this.fontFamily}`;
            ctx.globalAlpha = cell.dim ? 0.56 : 1.0;
            ctx.fillStyle = fg;
            ctx.fillText(cell.ch, x, y + 1);
            ctx.globalAlpha = 1.0;
          }
          if (cell.underline) {
            ctx.fillStyle = fg;
            ctx.fillRect(x, y + this.charH - 2, this.charW, 1);
          }
          if (cell.strike) {
            ctx.fillStyle = fg;
            ctx.fillRect(x, y + Math.floor(this.charH * 0.52), this.charW, 1);
          }
        }
      }

      // Draw cursor when viewing live bottom
      if (this.cursorVisible && this.scrollOffset === 0) {
        const cx = this.paddingX + this.buf.cx * this.charW;
        const cy = this.paddingY + this.buf.cy * this.charH;
        if (this.focused) {
          ctx.fillStyle = CURSOR_COLOR;
          ctx.globalAlpha = 0.85;
          ctx.fillRect(cx, cy, Math.max(2, this.charW), this.charH);
          ctx.globalAlpha = 1.0;
          const under = this.buf.lines[this.buf.cy] && this.buf.lines[this.buf.cy][this.buf.cx];
          if (under && under.ch && under.ch !== " ") {
            ctx.font = `700 ${this.fontSize}px ${this.fontFamily}`;
            ctx.fillStyle = DEFAULT_BG;
            ctx.fillText(under.ch, cx, cy + 1);
          }
        } else {
          ctx.strokeStyle = CURSOR_COLOR;
          ctx.lineWidth = 1.2;
          ctx.strokeRect(cx + 0.5, cy + 0.5, Math.max(2, this.charW) - 1, this.charH - 1);
        }
      }

      ctx.restore();
      if (bellActive) {
        this.scheduleRender();
      }
    }

    emitInput(str) {
      if (!str) {
        return;
      }
      if (this.ctrlLatched && str.length === 1) {
        const ch = str.toUpperCase().charCodeAt(0);
        if (ch >= 64 && ch <= 95) {
          this.setCtrlLatched(false);
          this.scrollToBottom();
          this.onData(String.fromCharCode(ch - 64));
          return;
        }
        this.setCtrlLatched(false);
      }
      this.scrollToBottom();
      this.onData(str);
    }

    bindEvents() {
      // Touch scrolling + tap-to-focus keyboard
      let touchStartY = 0;
      let touchMoved = false;
      let touchAccum = 0;

      this.stage.addEventListener(
        "touchstart",
        (ev) => {
          if (ev.touches.length === 1) {
            touchStartY = ev.touches[0].clientY;
            touchMoved = false;
            touchAccum = 0;
          }
        },
        { passive: true }
      );

      this.stage.addEventListener(
        "touchmove",
        (ev) => {
          if (ev.touches.length !== 1) {
            return;
          }
          const dy = ev.touches[0].clientY - touchStartY;
          if (Math.abs(dy) > 6) {
            touchMoved = true;
          }
          touchStartY = ev.touches[0].clientY;
          touchAccum += dy;
          const lines = Math.trunc(touchAccum / this.charH);
          if (lines !== 0) {
            touchAccum -= lines * this.charH;
            this.scrollBy(lines);
          }
        },
        { passive: true }
      );

      this.stage.addEventListener("touchend", () => {
        if (!touchMoved) {
          this.focus();
        }
      });

      this.stage.addEventListener("click", () => {
        this.focus();
      });

      this.stage.addEventListener(
        "wheel",
        (ev) => {
          ev.preventDefault();
          const lines = ev.deltaY < 0 ? 3 : -3;
          this.scrollBy(lines);
        },
        { passive: false }
      );

      if (this.jumpBtn) {
        this.jumpBtn.addEventListener("click", (ev) => {
          ev.stopPropagation();
          this.scrollToBottom();
          this.focus();
        });
      }

      // Soft keyboard & IME handling
      this.input.addEventListener("focus", () => {
        this.focused = true;
        this.markDirty();
      });
      this.input.addEventListener("blur", () => {
        this.focused = false;
        this.markDirty();
      });

      this.input.addEventListener("compositionstart", () => {
        this.composing = true;
      });
      this.input.addEventListener("compositionend", () => {
        this.composing = false;
        const val = this.input.value;
        this.input.value = "";
        if (val) {
          this.emitInput(val);
        }
      });

      this.input.addEventListener("input", () => {
        if (this.composing) {
          return;
        }
        const val = this.input.value;
        this.input.value = "";
        if (val) {
          this.emitInput(val.replace(/\n/g, "\r"));
        }
      });

      this.input.addEventListener("keydown", (ev) => {
        if (this.composing) {
          return;
        }
        const key = ev.key;
        let seq = null;
        if (ev.ctrlKey && !ev.altKey && !ev.metaKey && key.length === 1) {
          const up = key.toUpperCase().charCodeAt(0);
          if (up >= 64 && up <= 95) {
            seq = String.fromCharCode(up - 64);
          }
        } else if (key === "Enter") {
          seq = "\r";
        } else if (key === "Backspace") {
          seq = "\x7f";
        } else if (key === "Tab") {
          seq = "\t";
        } else if (key === "Escape") {
          seq = "\x1b";
        } else if (key === "ArrowUp") {
          seq = "\x1b[A";
        } else if (key === "ArrowDown") {
          seq = "\x1b[B";
        } else if (key === "ArrowRight") {
          seq = "\x1b[C";
        } else if (key === "ArrowLeft") {
          seq = "\x1b[D";
        } else if (key === "Home") {
          seq = "\x1b[H";
        } else if (key === "End") {
          seq = "\x1b[F";
        } else if (key === "Delete") {
          seq = "\x1b[3~";
        } else if (key === "PageUp") {
          this.scrollBy(Math.max(1, this.rows - 2));
          ev.preventDefault();
          return;
        } else if (key === "PageDown") {
          this.scrollBy(-Math.max(1, this.rows - 2));
          ev.preventDefault();
          return;
        }

        if (seq !== null) {
          ev.preventDefault();
          this.input.value = "";
          this.emitInput(seq);
        }
      });

      if (typeof ResizeObserver !== "undefined") {
        this.resizeObserver = new ResizeObserver(() => this.fit());
        this.resizeObserver.observe(this.stage);
      }
      window.addEventListener("resize", () => this.fit());
      if (window.visualViewport) {
        window.visualViewport.addEventListener("resize", () => this.fit());
      }
    }
  }

  global.MuxTerminal = MuxTerminal;
})(window);
