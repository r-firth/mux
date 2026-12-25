// Desktop-Mux-grade Canvas2D terminal renderer backed by libghostty-vt WASM
// (window.GhosttyVT). Zero external dependencies, zero CDN URLs.
//
// Exports:
//   - window.MuxTerminal         (interactive full-screen mobile/desktop terminal)
//   - window.MuxTerminalPreview  (pooled Ghostty-backed Fleet Wall mini-preview renderer)
(function (global) {
  "use strict";

  // Desktop Mux warm-slab palette (apps/mux/src/gpui_main.rs & chrome.rs)
  const DEFAULT_BG_RGB = [0x15, 0x12, 0x10]; // #151210 warm slab surface
  const DEFAULT_FG_RGB = [0xec, 0xe8, 0xdf]; // #ece8df warm primary text
  const CURSOR_RGB = [0xf2, 0x9a, 0x6b]; // #f29a6b peach signal ink
  const BELL_BG_HEX = "#231d19";

  const FONT_FAMILY =
    '"JetBrainsMono Mux", "JetBrains Mono", ui-monospace, "SF Mono", "Roboto Mono", Menlo, Consolas, monospace';

  const MIN_FONT_SIZE = 7;
  const MAX_FONT_SIZE = 22;
  const PINCH_MIN_FONT = 7;
  const PINCH_MAX_FONT = 20;

  // Bounded RGB-to-CSS cache to avoid string allocations during 60fps draws.
  const cssColorCache = new Map();

  function rgbKey(rgb) {
    return ((rgb[0] & 0xff) << 16) | ((rgb[1] & 0xff) << 8) | (rgb[2] & 0xff);
  }

  function rgbToCss(rgb) {
    const key = rgbKey(rgb);
    let css = cssColorCache.get(key);
    if (css === undefined) {
      css = `rgb(${rgb[0]},${rgb[1]},${rgb[2]})`;
      if (cssColorCache.size > 2048) {
        cssColorCache.clear();
      }
      cssColorCache.set(key, css);
    }
    return css;
  }

  function rgbaToCss(rgb, alpha) {
    return `rgba(${rgb[0]},${rgb[1]},${rgb[2]},${alpha})`;
  }

  function parseColorToRgb(value, fallback) {
    if (Array.isArray(value) && value.length >= 3) {
      return [value[0] & 0xff, value[1] & 0xff, value[2] & 0xff];
    }
    if (typeof value === "string") {
      const hex = value.trim();
      if (/^#[0-9a-fA-F]{6}$/.test(hex)) {
        return [
          parseInt(hex.slice(1, 3), 16),
          parseInt(hex.slice(3, 5), 16),
          parseInt(hex.slice(5, 7), 16),
        ];
      }
      if (/^#[0-9a-fA-F]{3}$/.test(hex)) {
        return [
          parseInt(hex[1] + hex[1], 16),
          parseInt(hex[2] + hex[2], 16),
          parseInt(hex[3] + hex[3], 16),
        ];
      }
    }
    return fallback;
  }

  function snapPx(val, dpr) {
    return Math.round(val * dpr) / dpr;
  }

  function getDevicePixelRatio() {
    const raw = typeof global.devicePixelRatio === "number" ? global.devicePixelRatio : 1;
    return Math.max(1, Math.min(raw || 1, 3));
  }

  function measureFontMetrics(ctx, fontSize, fontFamily) {
    ctx.font = `${fontSize}px ${fontFamily}`;
    const m = ctx.measureText("M");
    const mZero = ctx.measureText("0");
    const rawW =
      m && Number.isFinite(m.width) && m.width > 0
        ? m.width
        : mZero && Number.isFinite(mZero.width) && mZero.width > 0
        ? mZero.width
        : fontSize * 0.6;
    const charW = Math.max(4, rawW);

    const hasBoxMetrics =
      m &&
      typeof m.fontBoundingBoxAscent === "number" &&
      typeof m.fontBoundingBoxDescent === "number" &&
      Number.isFinite(m.fontBoundingBoxAscent) &&
      Number.isFinite(m.fontBoundingBoxDescent) &&
      m.fontBoundingBoxAscent + m.fontBoundingBoxDescent > 0;

    // Match desktop Mux's calm 1.42 line leading (rounded to half-pixel) while
    // guaranteeing zero clipping of ascenders/descenders on every OS font stack.
    const leadingH = Math.round(fontSize * 1.42 * 2) / 2;
    let charH;
    let baselineOffset;
    if (hasBoxMetrics) {
      const ascent = m.fontBoundingBoxAscent;
      const descent = m.fontBoundingBoxDescent;
      const glyphH = ascent + descent;
      charH = Math.max(leadingH, Math.ceil(glyphH + 1));
      baselineOffset = (charH - glyphH) * 0.5 + ascent;
    } else {
      charH = Math.max(Math.ceil(fontSize * 1.35), leadingH);
      baselineOffset = charH * 0.78;
    }

    return { charW, charH, baselineOffset };
  }

  function balancedAxisPadding(surface, grid, cell, fallback) {
    const remainder = surface - grid;
    if (remainder >= fallback * 2 && remainder < cell + fallback * 2) {
      return remainder * 0.5;
    }
    return fallback;
  }

  // ---- Geometric Vector Renderer (Box Drawing, Block Elements, Powerline) ----
  // Arm weights: 0 = none, 1 = light, 2 = heavy, 3 = double.
  // Order: [left, right, up, down]
  const BOX_ARMS = {
    0x2500: [1, 1, 0, 0], // ─
    0x2501: [2, 2, 0, 0], // ━
    0x2502: [0, 0, 1, 1], // │
    0x2503: [0, 0, 2, 2], // ┃
    0x250c: [0, 1, 0, 1], // ┌
    0x250d: [0, 2, 0, 1], // ┍
    0x250e: [0, 1, 0, 2], // ┎
    0x250f: [0, 2, 0, 2], // ┏
    0x2510: [1, 0, 0, 1], // ┐
    0x2511: [2, 0, 0, 1], // ┑
    0x2512: [1, 0, 0, 2], // ┒
    0x2513: [2, 0, 0, 2], // ┓
    0x2514: [0, 1, 1, 0], // └
    0x2515: [0, 2, 1, 0], // ┕
    0x2516: [0, 1, 2, 0], // ┖
    0x2517: [0, 2, 2, 0], // ┗
    0x2518: [1, 0, 1, 0], // ┘
    0x2519: [2, 0, 1, 0], // ┙
    0x251a: [1, 0, 2, 0], // ┚
    0x251b: [2, 0, 2, 0], // ┛
    0x251c: [0, 1, 1, 1], // ├
    0x251d: [0, 2, 1, 1], // ┝
    0x251e: [0, 1, 2, 1], // ┞
    0x251f: [0, 1, 1, 2], // ┟
    0x2520: [0, 1, 2, 2], // ┠
    0x2521: [0, 2, 2, 1], // ┡
    0x2522: [0, 2, 1, 2], // ┢
    0x2523: [0, 2, 2, 2], // ┣
    0x2524: [1, 0, 1, 1], // ┤
    0x2525: [2, 0, 1, 1], // ┥
    0x2526: [1, 0, 2, 1], // ┦
    0x2527: [1, 0, 1, 2], // ┧
    0x2528: [1, 0, 2, 2], // ┨
    0x2529: [2, 0, 2, 1], // ┩
    0x252a: [2, 0, 1, 2], // ┪
    0x252b: [2, 0, 2, 2], // ┫
    0x252c: [1, 1, 0, 1], // ┬
    0x252d: [2, 1, 0, 1], // ┭
    0x252e: [1, 2, 0, 1], // ┮
    0x252f: [2, 2, 0, 1], // ┯
    0x2530: [1, 1, 0, 2], // ┰
    0x2531: [2, 1, 0, 2], // ┱
    0x2532: [1, 2, 0, 2], // ┲
    0x2533: [2, 2, 0, 2], // ┳
    0x2534: [1, 1, 1, 0], // ┴
    0x2535: [2, 1, 1, 0], // ┵
    0x2536: [1, 2, 1, 0], // ┶
    0x2537: [2, 2, 1, 0], // ┷
    0x2538: [1, 1, 2, 0], // ┸
    0x2539: [2, 1, 2, 0], // ┹
    0x253a: [1, 2, 2, 0], // ┺
    0x253b: [2, 2, 2, 0], // ┻
    0x253c: [1, 1, 1, 1], // ┼
    0x253d: [2, 1, 1, 1], // ┽
    0x253e: [1, 2, 1, 1], // ┾
    0x253f: [2, 2, 1, 1], // ┿
    0x2540: [1, 1, 2, 1], // ╀
    0x2541: [1, 1, 1, 2], // ╁
    0x2542: [1, 1, 2, 2], // ╂
    0x2543: [2, 1, 2, 1], // ╃
    0x2544: [1, 2, 2, 1], // ╄
    0x2545: [2, 1, 1, 2], // ╅
    0x2546: [1, 2, 1, 2], // ╆
    0x2547: [2, 2, 2, 1], // ╇
    0x2548: [2, 2, 1, 2], // ╈
    0x2549: [2, 1, 2, 2], // ╉
    0x254a: [1, 2, 2, 2], // ╊
    0x254b: [2, 2, 2, 2], // ╋
    0x2550: [3, 3, 0, 0], // ═
    0x2551: [0, 0, 3, 3], // ║
    0x2552: [0, 3, 0, 1], // ╒
    0x2553: [0, 1, 0, 3], // ╓
    0x2554: [0, 3, 0, 3], // ╔
    0x2555: [3, 0, 0, 1], // ╕
    0x2556: [1, 0, 0, 3], // ╖
    0x2557: [3, 0, 0, 3], // ╗
    0x2558: [0, 3, 1, 0], // ╘
    0x2559: [0, 1, 3, 0], // ╙
    0x255a: [0, 3, 3, 0], // ╚
    0x255b: [3, 0, 1, 0], // ╛
    0x255c: [1, 0, 3, 0], // ╜
    0x255d: [3, 0, 3, 0], // ╝
    0x255e: [0, 3, 1, 1], // ╞
    0x255f: [0, 1, 3, 3], // ╟
    0x2560: [0, 3, 3, 3], // ╠
    0x2561: [3, 0, 1, 1], // ╡
    0x2562: [1, 0, 3, 3], // ╢
    0x2563: [3, 0, 3, 3], // ╣
    0x2564: [3, 3, 0, 1], // ╤
    0x2565: [1, 1, 0, 3], // ╥
    0x2566: [3, 3, 0, 3], // ╦
    0x2567: [3, 3, 1, 0], // ╧
    0x2568: [1, 1, 3, 0], // ╨
    0x2569: [3, 3, 3, 0], // ╩
    0x256a: [3, 3, 1, 1], // ╪
    0x256b: [1, 1, 3, 3], // ╫
    0x256c: [3, 3, 3, 3], // ╬
    0x2574: [1, 0, 0, 0], // ╴
    0x2575: [0, 0, 1, 0], // ╵
    0x2576: [0, 1, 0, 0], // ╶
    0x2577: [0, 0, 0, 1], // ╷
    0x2578: [2, 0, 0, 0], // ╸
    0x2579: [0, 0, 2, 0], // ╹
    0x257a: [0, 2, 0, 0], // ╺
    0x257b: [0, 0, 0, 2], // ╻
    0x257c: [1, 2, 0, 0], // ╼
    0x257d: [0, 0, 1, 2], // ╽
    0x257e: [2, 1, 0, 0], // ╾
    0x257f: [0, 0, 2, 1], // ╿
  };

  // Dashed box drawing: [axis('h'|'v'), count, heavy]
  const BOX_DASHES = {
    0x2504: ["h", 3, false], // ┄
    0x2505: ["h", 3, true], // ┅
    0x2506: ["v", 3, false], // ┆
    0x2507: ["v", 3, true], // ┇
    0x2508: ["h", 4, false], // ┈
    0x2509: ["h", 4, true], // ┉
    0x250a: ["v", 4, false], // ┊
    0x250b: ["v", 4, true], // ┋
    0x254c: ["h", 2, false], // ╌
    0x254d: ["h", 2, true], // ╍
    0x254e: ["v", 2, false], // ╎
    0x254f: ["v", 2, true], // ╏
  };

  // Quadrant bitmasks for U+2596..U+259F: bit 0=TL, 1=TR, 2=BL, 3=BR
  const QUADRANTS = {
    0x2596: 0b0100, // ▖
    0x2597: 0b1000, // ▗
    0x2598: 0b0001, // ▘
    0x2599: 0b1101, // ▙
    0x259a: 0b1001, // ▚
    0x259b: 0b0111, // ▛
    0x259c: 0b1011, // ▜
    0x259d: 0b0010, // ▝
    0x259e: 0b0110, // ▞
    0x259f: 0b1110, // ▟
  };

  function isGeometricCodePoint(cp) {
    return (
      (cp >= 0x2500 && cp <= 0x259f) ||
      (cp >= 0xe0b0 && cp <= 0xe0bf)
    );
  }

  function singleCodePoint(text) {
    if (!text) {
      return -1;
    }
    const cp = text.codePointAt(0);
    const expectedLen = cp > 0xffff ? 2 : 1;
    return text.length === expectedLen ? cp : -1;
  }

  function drawGeometricGlyph(ctx, cp, x0, y0, x1, y1, dpr, colorCss, alpha) {
    const w = x1 - x0;
    const h = y1 - y0;
    if (w <= 0 || h <= 0) {
      return false;
    }

    // Physical-pixel-aligned stroke thicknesses for light & heavy lines
    const pxUnit = 1 / dpr;
    const lightPx = Math.max(1, Math.round(Math.max(1, Math.min(w, h) * 0.115) * dpr));
    const heavyPx = Math.max(lightPx + 1, Math.round(lightPx * 2));
    const lightT = lightPx * pxUnit;
    const heavyT = heavyPx * pxUnit;

    // Centered physical-pixel bands for light and heavy lines
    const lxLight = Math.floor(((x0 + x1) * dpr - lightPx) * 0.5) * pxUnit;
    const lyLight = Math.floor(((y0 + y1) * dpr - lightPx) * 0.5) * pxUnit;
    const lxHeavy = Math.floor(((x0 + x1) * dpr - heavyPx) * 0.5) * pxUnit;
    const lyHeavy = Math.floor(((y0 + y1) * dpr - heavyPx) * 0.5) * pxUnit;

    const prevAlpha = ctx.globalAlpha;
    if (alpha !== prevAlpha) {
      ctx.globalAlpha = alpha;
    }
    ctx.fillStyle = colorCss;

    // 1. Standard arm-based Box Drawing (light, heavy, double)
    const arms = BOX_ARMS[cp];
    if (arms) {
      const [L, R, U, D] = arms;
      const hasDouble = L === 3 || R === 3 || U === 3 || D === 3;
      if (!hasDouble) {
        const cx0 = U === 2 || D === 2 ? lxHeavy : lxLight;
        const cx1 = cx0 + (U === 2 || D === 2 ? heavyT : lightT);
        const cy0 = L === 2 || R === 2 ? lyHeavy : lyLight;
        const cy1 = cy0 + (L === 2 || R === 2 ? heavyT : lightT);

        if (L) {
          const t = L === 2 ? heavyT : lightT;
          const y = L === 2 ? lyHeavy : lyLight;
          ctx.fillRect(x0, y, cx1 - x0, t);
        }
        if (R) {
          const t = R === 2 ? heavyT : lightT;
          const y = R === 2 ? lyHeavy : lyLight;
          ctx.fillRect(cx0, y, x1 - cx0, t);
        }
        if (U) {
          const t = U === 2 ? heavyT : lightT;
          const x = U === 2 ? lxHeavy : lxLight;
          ctx.fillRect(x, y0, t, cy1 - y0);
        }
        if (D) {
          const t = D === 2 ? heavyT : lightT;
          const x = D === 2 ? lxHeavy : lxLight;
          ctx.fillRect(x, cy0, t, y1 - cy0);
        }
      } else {
        // Double-line & single+double mixed junctions with crisp twin tracks
        const gapPx = Math.max(1, Math.round(Math.max(1, Math.min(w, h) * 0.14) * dpr));
        const shift = (lightPx + gapPx) * pxUnit;
        const vL = lxLight - Math.floor((lightPx + gapPx) * 0.5) * pxUnit;
        const vR = vL + shift;
        const hT = lyLight - Math.floor((lightPx + gapPx) * 0.5) * pxUnit;
        const hB = hT + shift;

        const cxMid0 = lxLight;
        const cxMid1 = lxLight + lightT;
        const cyMid0 = lyLight;
        const cyMid1 = lyLight + lightT;

        if (L === 3) {
          const topEnd = U === 3 ? vL + lightT : D === 3 && !U ? vR + lightT : R === 3 ? x1 : cxMid1;
          const botEnd = D === 3 ? vL + lightT : U === 3 && !D ? vR + lightT : R === 3 ? x1 : cxMid1;
          ctx.fillRect(x0, hT, Math.max(0, topEnd - x0), lightT);
          ctx.fillRect(x0, hB, Math.max(0, botEnd - x0), lightT);
        } else if (L === 1) {
          const endX = U === 3 || D === 3 ? vL + lightT : cxMid1;
          ctx.fillRect(x0, cyMid0, Math.max(0, endX - x0), lightT);
        }

        if (R === 3) {
          const topStart = U === 3 ? vR : D === 3 && !U ? vL : L === 3 ? x0 : cxMid0;
          const botStart = D === 3 ? vR : U === 3 && !D ? vL : L === 3 ? x0 : cxMid0;
          ctx.fillRect(topStart, hT, Math.max(0, x1 - topStart), lightT);
          ctx.fillRect(botStart, hB, Math.max(0, x1 - botStart), lightT);
        } else if (R === 1) {
          const startX = U === 3 || D === 3 ? vR : cxMid0;
          ctx.fillRect(startX, cyMid0, Math.max(0, x1 - startX), lightT);
        }

        if (U === 3) {
          const leftEnd = L === 3 ? hT + lightT : R === 3 && !L ? hB + lightT : D === 3 ? y1 : cyMid1;
          const rightEnd = R === 3 ? hT + lightT : L === 3 && !R ? hB + lightT : D === 3 ? y1 : cyMid1;
          ctx.fillRect(vL, y0, lightT, Math.max(0, leftEnd - y0));
          ctx.fillRect(vR, y0, lightT, Math.max(0, rightEnd - y0));
        } else if (U === 1) {
          const endY = L === 3 || R === 3 ? hT + lightT : cyMid1;
          ctx.fillRect(cxMid0, y0, lightT, Math.max(0, endY - y0));
        }

        if (D === 3) {
          const leftStart = L === 3 ? hB : R === 3 && !L ? hT : U === 3 ? y0 : cyMid0;
          const rightStart = R === 3 ? hB : L === 3 && !R ? hT : U === 3 ? y0 : cyMid0;
          ctx.fillRect(vL, leftStart, lightT, Math.max(0, y1 - leftStart));
          ctx.fillRect(vR, rightStart, lightT, Math.max(0, y1 - rightStart));
        } else if (D === 1) {
          const startY = L === 3 || R === 3 ? hB : cyMid0;
          ctx.fillRect(cxMid0, startY, lightT, Math.max(0, y1 - startY));
        }
      }
      if (alpha !== prevAlpha) {
        ctx.globalAlpha = prevAlpha;
      }
      return true;
    }

    // 2. Dashed Box Drawing lines (┄ ┅ ┆ ┇ ┈ ┉ ┊ ┋ ╌ ╍ ╎ ╏)
    const dash = BOX_DASHES[cp];
    if (dash) {
      const [axis, count, heavy] = dash;
      const t = heavy ? heavyT : lightT;
      if (axis === "h") {
        const y = heavy ? lyHeavy : lyLight;
        const step = w / count;
        const seg = Math.max(pxUnit, step * 0.62);
        const pad = (step - seg) * 0.5;
        for (let i = 0; i < count; i++) {
          const sx = snapPx(x0 + i * step + pad, dpr);
          const ex = snapPx(x0 + i * step + pad + seg, dpr);
          ctx.fillRect(sx, y, Math.max(pxUnit, ex - sx), t);
        }
      } else {
        const x = heavy ? lxHeavy : lxLight;
        const step = h / count;
        const seg = Math.max(pxUnit, step * 0.62);
        const pad = (step - seg) * 0.5;
        for (let i = 0; i < count; i++) {
          const sy = snapPx(y0 + i * step + pad, dpr);
          const ey = snapPx(y0 + i * step + pad + seg, dpr);
          ctx.fillRect(x, sy, t, Math.max(pxUnit, ey - sy));
        }
      }
      if (alpha !== prevAlpha) {
        ctx.globalAlpha = prevAlpha;
      }
      return true;
    }

    // 3. Rounded Box Corners (╭ ╮ ╯ ╰) — razor-sharp joins with ─ and │
    if (cp >= 0x256d && cp <= 0x2570) {
      const cx = lxLight + lightT * 0.5;
      const cy = lyLight + lightT * 0.5;
      const r = Math.min(cx - x0, x1 - cx, cy - y0, y1 - cy);
      ctx.strokeStyle = colorCss;
      ctx.lineWidth = lightT;
      ctx.lineCap = "butt";
      ctx.beginPath();
      if (cp === 0x256d) {
        // ╭ right + down
        ctx.moveTo(x1, cy);
        ctx.lineTo(cx + r, cy);
        ctx.arcTo(cx, cy, cx, cy + r, r);
        ctx.lineTo(cx, y1);
      } else if (cp === 0x256e) {
        // ╮ left + down
        ctx.moveTo(x0, cy);
        ctx.lineTo(cx - r, cy);
        ctx.arcTo(cx, cy, cx, cy + r, r);
        ctx.lineTo(cx, y1);
      } else if (cp === 0x256f) {
        // ╯ left + up
        ctx.moveTo(x0, cy);
        ctx.lineTo(cx - r, cy);
        ctx.arcTo(cx, cy, cx, cy - r, r);
        ctx.lineTo(cx, y0);
      } else {
        // ╰ right + up
        ctx.moveTo(x1, cy);
        ctx.lineTo(cx + r, cy);
        ctx.arcTo(cx, cy, cx, cy - r, r);
        ctx.lineTo(cx, y0);
      }
      ctx.stroke();
      if (alpha !== prevAlpha) {
        ctx.globalAlpha = prevAlpha;
      }
      return true;
    }

    // 4. Box Diagonals (╱ ╲ ╳)
    if (cp >= 0x2571 && cp <= 0x2573) {
      ctx.strokeStyle = colorCss;
      ctx.lineWidth = lightT;
      ctx.lineCap = "butt";
      ctx.beginPath();
      if (cp === 0x2571 || cp === 0x2573) {
        ctx.moveTo(x0, y1);
        ctx.lineTo(x1, y0);
      }
      if (cp === 0x2572 || cp === 0x2573) {
        ctx.moveTo(x0, y0);
        ctx.lineTo(x1, y1);
      }
      ctx.stroke();
      if (alpha !== prevAlpha) {
        ctx.globalAlpha = prevAlpha;
      }
      return true;
    }

    // 5. Block Elements (U+2580..U+259F)
    if (cp >= 0x2580 && cp <= 0x259f) {
      if (cp === 0x2580) {
        // ▀ upper half
        const midY = snapPx(y0 + h * 0.5, dpr);
        ctx.fillRect(x0, y0, w, midY - y0);
      } else if (cp >= 0x2581 && cp <= 0x2587) {
        // ▁..▇ lower 1/8..7/8
        const frac = (cp - 0x2580) / 8;
        const topY = snapPx(y1 - h * frac, dpr);
        ctx.fillRect(x0, topY, w, y1 - topY);
      } else if (cp === 0x2588) {
        // █ full block
        ctx.fillRect(x0, y0, w, h);
      } else if (cp >= 0x2589 && cp <= 0x258f) {
        // ▉..▏ left 7/8..1/8
        const frac = (0x2590 - cp) / 8;
        const rightX = snapPx(x0 + w * frac, dpr);
        ctx.fillRect(x0, y0, rightX - x0, h);
      } else if (cp === 0x2590) {
        // ▐ right half
        const midX = snapPx(x0 + w * 0.5, dpr);
        ctx.fillRect(midX, y0, x1 - midX, h);
      } else if (cp === 0x2591 || cp === 0x2592 || cp === 0x2593) {
        // ░ ▒ ▓ shade blocks (crisp translucent wash)
        const shadeAlpha = cp === 0x2591 ? 0.25 : cp === 0x2592 ? 0.5 : 0.75;
        ctx.globalAlpha = alpha * shadeAlpha;
        ctx.fillRect(x0, y0, w, h);
      } else if (cp === 0x2594) {
        // ▔ upper 1/8
        const botY = snapPx(y0 + h / 8, dpr);
        ctx.fillRect(x0, y0, w, Math.max(pxUnit, botY - y0));
      } else if (cp === 0x2595) {
        // ▕ right 1/8
        const leftX = snapPx(x1 - w / 8, dpr);
        ctx.fillRect(leftX, y0, Math.max(pxUnit, x1 - leftX), h);
      } else {
        // ▖..▟ quadrants
        const mask = QUADRANTS[cp] || 0;
        const midX = snapPx(x0 + w * 0.5, dpr);
        const midY = snapPx(y0 + h * 0.5, dpr);
        if (mask & 0b0001) ctx.fillRect(x0, y0, midX - x0, midY - y0);
        if (mask & 0b0010) ctx.fillRect(midX, y0, x1 - midX, midY - y0);
        if (mask & 0b0100) ctx.fillRect(x0, midY, midX - x0, y1 - midY);
        if (mask & 0b1000) ctx.fillRect(midX, midY, x1 - midX, y1 - midY);
      }
      if (ctx.globalAlpha !== prevAlpha) {
        ctx.globalAlpha = prevAlpha;
      }
      return true;
    }

    // 6. Powerline Glyphs (U+E0B0..U+E0BF)
    if (cp >= 0xe0b0 && cp <= 0xe0bf) {
      const midY = (y0 + y1) * 0.5;
      ctx.strokeStyle = colorCss;
      ctx.lineWidth = lightT;
      ctx.lineCap = "round";
      ctx.lineJoin = "round";
      ctx.beginPath();
      if (cp === 0xe0b0) {
        //  right filled triangle
        ctx.moveTo(x0, y0);
        ctx.lineTo(x1, midY);
        ctx.lineTo(x0, y1);
        ctx.closePath();
        ctx.fill();
      } else if (cp === 0xe0b1) {
        //  right chevron
        ctx.moveTo(x0 + lightT * 0.5, y0 + lightT * 0.5);
        ctx.lineTo(x1 - lightT * 0.5, midY);
        ctx.lineTo(x0 + lightT * 0.5, y1 - lightT * 0.5);
        ctx.stroke();
      } else if (cp === 0xe0b2) {
        //  left filled triangle
        ctx.moveTo(x1, y0);
        ctx.lineTo(x0, midY);
        ctx.lineTo(x1, y1);
        ctx.closePath();
        ctx.fill();
      } else if (cp === 0xe0b3) {
        //  left chevron
        ctx.moveTo(x1 - lightT * 0.5, y0 + lightT * 0.5);
        ctx.lineTo(x0 + lightT * 0.5, midY);
        ctx.lineTo(x1 - lightT * 0.5, y1 - lightT * 0.5);
        ctx.stroke();
      } else if (cp === 0xe0b4) {
        //  right filled half-circle
        ctx.moveTo(x0, y0);
        ctx.bezierCurveTo(x1, y0, x1, y1, x0, y1);
        ctx.closePath();
        ctx.fill();
      } else if (cp === 0xe0b5) {
        //  right outline half-circle
        ctx.moveTo(x0, y0 + lightT * 0.5);
        ctx.bezierCurveTo(x1 - lightT * 0.5, y0, x1 - lightT * 0.5, y1, x0, y1 - lightT * 0.5);
        ctx.stroke();
      } else if (cp === 0xe0b6) {
        //  left filled half-circle
        ctx.moveTo(x1, y0);
        ctx.bezierCurveTo(x0, y0, x0, y1, x1, y1);
        ctx.closePath();
        ctx.fill();
      } else if (cp === 0xe0b7) {
        //  left outline half-circle
        ctx.moveTo(x1, y0 + lightT * 0.5);
        ctx.bezierCurveTo(x0 + lightT * 0.5, y0, x0 + lightT * 0.5, y1, x1, y1 - lightT * 0.5);
        ctx.stroke();
      } else if (cp === 0xe0b8) {
        //  lower-left triangle
        ctx.moveTo(x0, y0);
        ctx.lineTo(x1, y1);
        ctx.lineTo(x0, y1);
        ctx.closePath();
        ctx.fill();
      } else if (cp === 0xe0b9) {
        ctx.moveTo(x0, y0);
        ctx.lineTo(x1, y1);
        ctx.stroke();
      } else if (cp === 0xe0ba) {
        //  lower-right triangle
        ctx.moveTo(x1, y0);
        ctx.lineTo(x1, y1);
        ctx.lineTo(x0, y1);
        ctx.closePath();
        ctx.fill();
      } else if (cp === 0xe0bb) {
        ctx.moveTo(x1, y0);
        ctx.lineTo(x0, y1);
        ctx.stroke();
      } else if (cp === 0xe0bc) {
        //  upper-left triangle
        ctx.moveTo(x0, y0);
        ctx.lineTo(x1, y0);
        ctx.lineTo(x0, y1);
        ctx.closePath();
        ctx.fill();
      } else if (cp === 0xe0bd) {
        ctx.moveTo(x1, y0);
        ctx.lineTo(x0, y1);
        ctx.stroke();
      } else if (cp === 0xe0be) {
        //  upper-right triangle
        ctx.moveTo(x0, y0);
        ctx.lineTo(x1, y0);
        ctx.lineTo(x1, y1);
        ctx.closePath();
        ctx.fill();
      } else if (cp === 0xe0bf) {
        ctx.moveTo(x0, y0);
        ctx.lineTo(x1, y1);
        ctx.stroke();
      }
      if (ctx.globalAlpha !== prevAlpha) {
        ctx.globalAlpha = prevAlpha;
      }
      return true;
    }

    if (ctx.globalAlpha !== prevAlpha) {
      ctx.globalAlpha = prevAlpha;
    }
    return false;
  }

  // ---- Styled Underlines, Strikethrough, Overline ----
  function drawUnderline(ctx, style, x0, x1, y0, y1, baselineY, fontSize, dpr, colorCss) {
    const pxUnit = 1 / dpr;
    const thick = Math.max(pxUnit, Math.round(Math.max(1, fontSize * 0.08) * dpr) * pxUnit);
    const maxUlY = y1 - thick;
    const baseUlY = snapPx(Math.min(maxUlY, baselineY + Math.max(1.5, fontSize * 0.14)), dpr);

    ctx.fillStyle = colorCss;
    ctx.strokeStyle = colorCss;

    if (style === 1) {
      // Single underline
      ctx.fillRect(x0, baseUlY, x1 - x0, thick);
    } else if (style === 2) {
      // Double underline
      const gap = Math.max(pxUnit, thick);
      const topY = snapPx(Math.max(y0, baseUlY - gap), dpr);
      const botY = snapPx(Math.min(maxUlY, topY + thick + gap), dpr);
      ctx.fillRect(x0, topY, x1 - x0, thick);
      ctx.fillRect(x0, botY, x1 - x0, thick);
    } else if (style === 3) {
      // Curly sine-wave underline
      const amp = Math.max(1, Math.min(2, fontSize * 0.11));
      const midY = Math.min(y1 - amp - thick * 0.5, baseUlY);
      const waveLen = Math.max(4, fontSize * 0.45);
      const step = Math.max(1, 1 / dpr);
      ctx.lineWidth = thick;
      ctx.beginPath();
      for (let x = x0; x <= x1 + 0.01; x += step) {
        const clampedX = Math.min(x, x1);
        const y = midY + Math.sin((clampedX / waveLen) * Math.PI * 2) * amp;
        if (x === x0) {
          ctx.moveTo(clampedX, y);
        } else {
          ctx.lineTo(clampedX, y);
        }
      }
      ctx.stroke();
    } else if (style === 4) {
      // Dotted underline
      const dotW = Math.max(pxUnit, thick);
      const stride = dotW * 2;
      const start = Math.floor(x0 / stride) * stride;
      for (let x = start; x < x1; x += stride) {
        const sx = Math.max(x0, x);
        const ex = Math.min(x1, x + dotW);
        if (ex > sx) {
          ctx.fillRect(sx, baseUlY, ex - sx, thick);
        }
      }
    } else if (style === 5) {
      // Dashed underline
      const dashW = Math.max(pxUnit * 2, thick * 3);
      const gapW = Math.max(pxUnit * 2, thick * 2);
      const stride = dashW + gapW;
      const start = Math.floor(x0 / stride) * stride;
      for (let x = start; x < x1; x += stride) {
        const sx = Math.max(x0, x);
        const ex = Math.min(x1, x + dashW);
        if (ex > sx) {
          ctx.fillRect(sx, baseUlY, ex - sx, thick);
        }
      }
    }
  }

  // ---- Shared Core Frame Renderer (Used by MuxTerminal & MuxTerminalPreview) ----
  function isAsciiPrintable(text) {
    if (!text || text.length !== 1) {
      return false;
    }
    const c = text.charCodeAt(0);
    return c >= 0x21 && c <= 0x7e;
  }

  function cellFg(cell, defaultFg) {
    return cell.fg || defaultFg;
  }

  function cellBg(cell, defaultBg) {
    return cell.bg || defaultBg;
  }

  function renderSnapshotToCanvas(ctx, snapshot, layout, opts) {
    const dpr = layout.dpr;
    const width = layout.width;
    const height = layout.height;
    const charW = layout.charW;
    const charH = layout.charH;
    const baselineOffset = layout.baselineOffset;
    const fontSize = layout.fontSize;
    const fontFamily = layout.fontFamily;
    const originX = layout.originX;
    const originY = layout.originY;
    const startRow = layout.startRow || 0;
    const endRow = layout.endRow !== undefined ? layout.endRow : snapshot.rows;

    const defaultBg = (opts && opts.bgRgb) || snapshot.bg || DEFAULT_BG_RGB;
    const defaultFg = snapshot.fg || DEFAULT_FG_RGB;
    const defaultBgKey = rgbKey(defaultBg);
    const cursorRgb = snapshot.cursorColor || (opts && opts.cursorRgb) || CURSOR_RGB;
    const focused = Boolean(opts && opts.focused);
    const showCursor = opts && opts.showCursor !== undefined ? opts.showCursor : true;
    const bellActive = Boolean(opts && opts.bellActive);

    ctx.save();
    ctx.scale(dpr, dpr);

    // Clip to canvas bounds (important for cropped Fleet Wall previews)
    ctx.beginPath();
    ctx.rect(0, 0, width, height);
    ctx.clip();

    // 0. Warm slab surface fill
    ctx.fillStyle = bellActive ? BELL_BG_HEX : rgbToCss(defaultBg);
    ctx.fillRect(0, 0, width, height);

    const rowsData = snapshot.rowsData || [];
    const cols = snapshot.cols || 0;
    const scroll = snapshot.scroll;
    const isAtBottom = !scroll || scroll.isAtBottom !== false || scroll.offsetFromBottom === 0;

    // Resolve cursor state
    const cur = snapshot.cursor;
    const cursorVisible =
      showCursor &&
      isAtBottom &&
      cur &&
      cur.visible &&
      cur.x >= 0 &&
      cur.x < cols &&
      cur.y >= startRow &&
      cur.y < endRow;
    const effectiveCursorStyle = cursorVisible
      ? focused
        ? cur.style || "block"
        : "hollow"
      : null;
    const isFocusedBlockCursor = cursorVisible && focused && effectiveCursorStyle === "block";

    // 1. Batched contiguous background fills (zero hairline seams!)
    // GhosttyVT already resolves inverse/invisible on cell.fg and cell.bg.
    for (let snapR = startRow; snapR < endRow; snapR++) {
      const rowObj = rowsData[snapR];
      if (!rowObj || !rowObj.cells) {
        continue;
      }
      const cells = rowObj.cells;
      const drawR = snapR - startRow;
      const y0 = snapPx(originY + drawR * charH, dpr);
      const y1 = snapPx(originY + (drawR + 1) * charH, dpr);
      const rowH = y1 - y0;

      let c = 0;
      while (c < cols) {
        const cell = cells[c];
        if (!cell) {
          c++;
          continue;
        }
        const bg = cellBg(cell, defaultBg);
        const bgKey = rgbKey(bg);
        if (bgKey === defaultBgKey) {
          c++;
          continue;
        }
        const runStart = c;
        c++;
        while (c < cols) {
          const next = cells[c];
          if (!next) {
            break;
          }
          if (rgbKey(cellBg(next, defaultBg)) !== bgKey) {
            break;
          }
          c++;
        }
        const x0 = snapPx(originX + runStart * charW, dpr);
        const x1 = snapPx(originX + c * charW, dpr);
        ctx.fillStyle = rgbToCss(bg);
        ctx.fillRect(x0, y0, x1 - x0, rowH);
      }
    }

    // 2. Solid block cursor painted UNDER its glyph (desktop Mux style)
    if (isFocusedBlockCursor) {
      const curRowObj = rowsData[cur.y];
      const curCell = curRowObj && curRowObj.cells ? curRowObj.cells[cur.x] : null;
      const curSpan = curCell && curCell.width === 1 ? 2 : 1;
      const cx0 = snapPx(originX + cur.x * charW, dpr);
      const cx1 = snapPx(originX + (cur.x + curSpan) * charW, dpr);
      const cy0 = snapPx(originY + (cur.y - startRow) * charH, dpr);
      const cy1 = snapPx(originY + (cur.y - startRow + 1) * charH, dpr);
      ctx.fillStyle = rgbaToCss(cursorRgb, 0.9);
      ctx.fillRect(cx0, cy0, Math.max(2, cx1 - cx0), cy1 - cy0);
    }

    // 3. Text runs, geometric box-drawing/block/powerline glyphs, and decorations
    ctx.textBaseline = "alphabetic";
    let activeFont = "";
    let activeAlpha = 1;
    const pxUnit = 1 / dpr;

    function setFont(bold, italic) {
      const weight = bold ? "700 " : "";
      const slant = italic ? "italic " : "";
      const spec = `${slant}${weight}${fontSize}px ${fontFamily}`;
      if (spec !== activeFont) {
        ctx.font = spec;
        activeFont = spec;
      }
    }

    function setAlpha(alpha) {
      if (alpha !== activeAlpha) {
        ctx.globalAlpha = alpha;
        activeAlpha = alpha;
      }
    }

    for (let snapR = startRow; snapR < endRow; snapR++) {
      const rowObj = rowsData[snapR];
      if (!rowObj || !rowObj.cells) {
        continue;
      }
      const cells = rowObj.cells;
      const drawR = snapR - startRow;
      const rawY = originY + drawR * charH;
      const y0 = snapPx(rawY, dpr);
      const y1 = snapPx(originY + (drawR + 1) * charH, dpr);
      const baselineY = rawY + baselineOffset;
      const strikeY = snapPx(rawY + charH * 0.52, dpr);
      const strikeThick = Math.max(pxUnit, Math.round(Math.max(1, fontSize * 0.075) * dpr) * pxUnit);

      let c = 0;
      while (c < cols) {
        const cell = cells[c];
        if (!cell) {
          c++;
          continue;
        }

        // Skip wide-character spacer cells (2 = spacerTail, 3 = spacerHead)
        if (cell.width === 2 || cell.width === 3) {
          c++;
          continue;
        }

        const span = cell.width === 1 ? 2 : 1;
        const onBlockCursor = isFocusedBlockCursor && cur.y === snapR && cur.x === c;
        const fgRgb = onBlockCursor ? defaultBg : cellFg(cell, defaultFg);
        const fgCss = rgbToCss(fgRgb);
        const alpha = cell.faint ? 0.58 : 1.0;

        const text = cell.invisible ? "" : cell.text || "";
        const hasGlyph = text.length > 0 && text !== " ";

        // Coalesce contiguous printable ASCII narrow runs with identical style
        // (only when not italic, avoiding any faux-oblique width drift across columns)
        if (
          hasGlyph &&
          span === 1 &&
          isAsciiPrintable(text) &&
          !cell.italic &&
          !onBlockCursor
        ) {
          const runStart = c;
          const runBold = Boolean(cell.bold);
          const runFaint = Boolean(cell.faint);
          const runFgKey = rgbKey(fgRgb);
          let runText = text;
          c++;

          while (c < cols) {
            const next = cells[c];
            if (!next || next.width !== 0 || next.invisible || next.italic) {
              break;
            }
            if (isFocusedBlockCursor && cur.y === snapR && cur.x === c) {
              break;
            }
            const nextText = next.text || "";
            if (!isAsciiPrintable(nextText)) {
              break;
            }
            const nextFg = cellFg(next, defaultFg);
            if (
              rgbKey(nextFg) !== runFgKey ||
              Boolean(next.bold) !== runBold ||
              Boolean(next.faint) !== runFaint
            ) {
              break;
            }
            runText += nextText;
            c++;
          }

          setFont(runBold, false);
          setAlpha(alpha);
          ctx.fillStyle = fgCss;
          ctx.fillText(runText, originX + runStart * charW, baselineY);

          // Draw decorations for each cell in the coalesced run
          for (let k = runStart; k < c; k++) {
            const dc = cells[k];
            if (dc.underline || dc.strike || dc.overline) {
              const dx0 = snapPx(originX + k * charW, dpr);
              const dx1 = snapPx(originX + (k + 1) * charW, dpr);
              if (dc.underline) {
                const ulRgb = dc.ulColor || fgRgb;
                drawUnderline(
                  ctx,
                  dc.underline,
                  dx0,
                  dx1,
                  y0,
                  y1,
                  baselineY,
                  fontSize,
                  dpr,
                  rgbToCss(ulRgb)
                );
              }
              if (dc.strike) {
                ctx.fillStyle = fgCss;
                ctx.fillRect(dx0, strikeY, dx1 - dx0, strikeThick);
              }
              if (dc.overline) {
                ctx.fillStyle = fgCss;
                ctx.fillRect(dx0, y0, dx1 - dx0, strikeThick);
              }
            }
          }
          continue;
        }

        // Single cell path: geometric vector primitive, wide glyph, non-ASCII, italic, or space
        const x0 = snapPx(originX + c * charW, dpr);
        const x1 = snapPx(originX + (c + span) * charW, dpr);

        if (hasGlyph) {
          const cp = span === 1 ? singleCodePoint(text) : -1;
          if (cp >= 0 && isGeometricCodePoint(cp)) {
            drawGeometricGlyph(ctx, cp, x0, y0, x1, y1, dpr, fgCss, alpha);
            activeAlpha = ctx.globalAlpha;
          } else {
            setFont(Boolean(cell.bold), Boolean(cell.italic));
            setAlpha(alpha);
            ctx.fillStyle = fgCss;
            ctx.fillText(text, originX + c * charW, baselineY);
          }
        }

        if (cell.underline || cell.strike || cell.overline) {
          setAlpha(alpha);
          if (cell.underline) {
            const ulRgb = onBlockCursor ? defaultBg : cell.ulColor || fgRgb;
            drawUnderline(
              ctx,
              cell.underline,
              x0,
              x1,
              y0,
              y1,
              baselineY,
              fontSize,
              dpr,
              rgbToCss(ulRgb)
            );
          }
          if (cell.strike) {
            ctx.fillStyle = fgCss;
            ctx.fillRect(x0, strikeY, x1 - x0, strikeThick);
          }
          if (cell.overline) {
            ctx.fillStyle = fgCss;
            ctx.fillRect(x0, y0, x1 - x0, strikeThick);
          }
        }

        c += span;
      }
    }

    setAlpha(1);

    // 4. Non-block cursors (bar, underline, hollow) painted OVER text
    if (cursorVisible && !isFocusedBlockCursor) {
      const curRowObj = rowsData[cur.y];
      const curCell = curRowObj && curRowObj.cells ? curRowObj.cells[cur.x] : null;
      const curSpan = curCell && curCell.width === 1 ? 2 : 1;
      const cx0 = snapPx(originX + cur.x * charW, dpr);
      const cx1 = snapPx(originX + (cur.x + curSpan) * charW, dpr);
      const cy0 = snapPx(originY + (cur.y - startRow) * charH, dpr);
      const cy1 = snapPx(originY + (cur.y - startRow + 1) * charH, dpr);
      const cw = Math.max(2, cx1 - cx0);
      const ch = cy1 - cy0;

      if (effectiveCursorStyle === "bar") {
        const barW = Math.max(pxUnit * 2, snapPx(2, dpr));
        ctx.fillStyle = rgbaToCss(cursorRgb, 0.92);
        ctx.fillRect(cx0, cy0, barW, ch);
      } else if (effectiveCursorStyle === "underline") {
        const ulH = Math.max(pxUnit * 2, snapPx(2, dpr));
        ctx.fillStyle = rgbaToCss(cursorRgb, 0.92);
        ctx.fillRect(cx0, cy1 - ulH, cw, ulH);
      } else {
        // hollow (explicit or unfocused)
        const strokeW = Math.max(pxUnit, snapPx(1, dpr));
        ctx.strokeStyle = rgbaToCss(cursorRgb, focused ? 0.9 : 0.58);
        ctx.lineWidth = strokeW;
        const half = strokeW * 0.5;
        ctx.strokeRect(
          cx0 + half,
          cy0 + half,
          Math.max(1, cw - strokeW),
          Math.max(1, ch - strokeW)
        );
      }
    }

    ctx.restore();
  }

  function responseToString(payload) {
    if (typeof payload === "string") {
      return payload;
    }
    if (payload instanceof Uint8Array || ArrayBuffer.isView(payload)) {
      const bytes =
        payload instanceof Uint8Array
          ? payload
          : new Uint8Array(payload.buffer, payload.byteOffset, payload.byteLength);
      let out = "";
      for (let i = 0; i < bytes.length; i++) {
        out += String.fromCharCode(bytes[i]);
      }
      return out;
    }
    return "";
  }

  function hasBellByte(chunk) {
    if (typeof chunk === "string") {
      // Ignore BEL that terminates an OSC sequence (ESC ] ... BEL)
      const belIdx = chunk.indexOf("\x07");
      if (belIdx < 0) {
        return false;
      }
      return chunk.indexOf("\x1b]") < 0;
    }
    if (chunk instanceof Uint8Array) {
      let sawOsc = false;
      for (let i = 0; i < chunk.length; i++) {
        if (chunk[i] === 0x1b && i + 1 < chunk.length && chunk[i + 1] === 0x5d) {
          sawOsc = true;
        } else if (chunk[i] === 0x07 && !sawOsc) {
          return true;
        }
      }
    }
    return false;
  }

  // ---- Interactive Terminal (window.MuxTerminal) ----
  class MuxTerminal {
    constructor(options) {
      const opts = options || {};
      this.stage = opts.stage;
      this.canvas = opts.canvas;
      this.input = opts.input;
      this.jumpBtn = opts.jumpBtn || null;
      this.onData = opts.onData || function () {};
      this.onResize = opts.onResize || function () {};
      this.onTitle = opts.onTitle || function () {};
      this.onCtrlChange = opts.onCtrlChange || function () {};
      this.onFontSizeChange = opts.onFontSizeChange || function () {};

      this.ctx = this.canvas.getContext("2d");
      this.fontFamily = FONT_FAMILY;
      this.fontSize = Math.max(
        MIN_FONT_SIZE,
        Math.min(MAX_FONT_SIZE, Number(opts.fontSize) || 13)
      );
      this.charW = 8;
      this.charH = 18.5;
      this.baselineOffset = 14;
      this.paddingX = 5;
      this.paddingY = 4;

      this.cols = 80;
      this.rows = 24;
      this.focused = false;
      this.ctrlLatched = false;
      this.bellUntil = 0;
      this.disposed = false;

      // GhosttyVT engine handle & pre-ready write queue
      this.term = null;
      this.pendingReplay = null;
      this.pendingWrites = [];
      this.lastSnapshot = null;

      // Render & interaction timers
      this.dirty = true;
      this.rafId = null;
      this.momentumRafId = null;
      this.resizeTimer = null;
      this.composing = false;
      this.sentBuf = "";
      this.cleanups = [];

      this.measureFont();
      this.bindEvents();
      this.fit();
      this.initGhostty();
      this.scheduleRender();
    }

    initGhostty() {
      const vt = global.GhosttyVT;
      if (!vt) {
        return;
      }
      if (typeof vt.isReady === "function" && vt.isReady()) {
        this.attachGhosttyTerminal();
        return;
      }
      if (typeof vt.ready === "function") {
        vt.ready()
          .then(() => {
            if (!this.disposed) {
              this.attachGhosttyTerminal();
            }
          })
          .catch((err) => {
            if (typeof console !== "undefined" && console.warn) {
              console.warn("MuxTerminal: GhosttyVT failed to initialize:", err);
            }
          });
      }
    }

    attachGhosttyTerminal() {
      if (this.disposed || this.term || !global.GhosttyVT) {
        return;
      }
      const initCols = this.pendingReplay ? this.pendingReplay.cols : this.cols;
      const initRows = this.pendingReplay ? this.pendingReplay.rows : this.rows;
      this.term = global.GhosttyVT.createTerminal({
        cols: initCols,
        rows: initRows,
        scrollback: 2000,
        bg: DEFAULT_BG_RGB,
        fg: DEFAULT_FG_RGB,
        cursorColor: CURSOR_RGB,
        onResponse: (payload) => {
          const str = responseToString(payload);
          if (str) {
            this.onData(str);
          }
        },
        onTitle: (title) => {
          if (typeof title === "string") {
            this.onTitle(title);
          }
        },
      });

      if (this.pendingReplay) {
        const rep = this.pendingReplay;
        this.pendingReplay = null;
        if (rep.bytes && rep.bytes.length > 0) {
          this.term.write(rep.bytes);
        }
        if (this.cols !== initCols || this.rows !== initRows) {
          this.term.resize(this.cols, this.rows);
        }
        this.term.scrollToBottom();
      }

      if (this.pendingWrites.length > 0) {
        const queued = this.pendingWrites;
        this.pendingWrites = [];
        for (let i = 0; i < queued.length; i++) {
          this.term.write(queued[i]);
        }
      }
      this.updateJumpButton();
      this.markDirty();
    }

    dispose() {
      if (this.disposed) {
        return;
      }
      this.disposed = true;
      if (this.rafId !== null) {
        cancelAnimationFrame(this.rafId);
        this.rafId = null;
      }
      if (this.momentumRafId !== null) {
        cancelAnimationFrame(this.momentumRafId);
        this.momentumRafId = null;
      }
      clearTimeout(this.resizeTimer);
      if (this.resizeObserver) {
        this.resizeObserver.disconnect();
        this.resizeObserver = null;
      }
      for (let i = 0; i < this.cleanups.length; i++) {
        this.cleanups[i]();
      }
      this.cleanups = [];
      if (this.term && typeof this.term.dispose === "function") {
        this.term.dispose();
      }
      this.term = null;
      this.pendingWrites = [];
      this.lastSnapshot = null;
    }

    measureFont() {
      const m = measureFontMetrics(this.ctx, this.fontSize, this.fontFamily);
      this.charW = m.charW;
      this.charH = m.charH;
      this.baselineOffset = m.baselineOffset;
    }

    setFontSize(size) {
      const clamped = Math.max(MIN_FONT_SIZE, Math.min(MAX_FONT_SIZE, size));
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
      this.stopMomentum();
      this.pendingReplay = null;
      this.pendingWrites = [];
      this.lastSnapshot = null;
      if (this.term) {
        this.term.reset();
        this.term.scrollToBottom();
      }
      this.updateJumpButton();
      this.markDirty();
    }

    // Replay historical VT bytes at the pane's recorded desktop geometry first
    // (without emitting a remote resize), so full-screen TUIs land accurately
    // before fit(true, true) reflows and sends SIGWINCH for the mobile size.
    replayAt(cols, rows, uint8Array) {
      this.stopMomentum();
      this.pendingReplay = null;
      this.pendingWrites = [];
      this.lastSnapshot = null;
      const c = Math.max(20, Math.min(500, Number(cols) || this.cols));
      const r = Math.max(6, Math.min(300, Number(rows) || this.rows));
      this.cols = c;
      this.rows = r;
      if (this.term) {
        this.term.reset();
        this.term.resize(c, r);
        if (uint8Array && uint8Array.length > 0) {
          this.term.write(uint8Array);
        }
        this.term.scrollToBottom();
      } else {
        this.pendingReplay = {
          cols: c,
          rows: r,
          bytes: uint8Array && uint8Array.length > 0 ? new Uint8Array(uint8Array) : null,
        };
      }
      this.updateJumpButton();
      this.markDirty();
    }

    fit(immediate, forceNotify) {
      if (!this.stage || this.disposed) {
        return;
      }
      const rect = this.stage.getBoundingClientRect();
      if (rect.width < 20 || rect.height < 20) {
        return;
      }
      const dpr = getDevicePixelRatio();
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

      const changed = newCols !== this.cols || newRows !== this.rows;
      if (changed) {
        this.cols = newCols;
        this.rows = newRows;
        if (this.term) {
          this.term.resize(newCols, newRows);
        }
        this.updateJumpButton();
      }
      if (changed || forceNotify) {
        clearTimeout(this.resizeTimer);
        if (immediate) {
          this.onResize(this.cols, this.rows);
        } else {
          this.resizeTimer = setTimeout(() => {
            if (!this.disposed) {
              this.onResize(this.cols, this.rows);
            }
          }, 90);
        }
      }
      this.markDirty();
    }

    resetInputBuffer() {
      this.composing = false;
      this.sentBuf = "";
      if (this.input) {
        this.input.value = " ";
        try {
          this.input.setSelectionRange(1, 1);
        } catch (_) {}
      }
    }

    focus() {
      if (this.input && typeof this.input.focus === "function") {
        if (!this.composing && !this.sentBuf && this.input.value !== " ") {
          this.resetInputBuffer();
        }
        this.input.focus({ preventScroll: true });
        if (!this.composing && this.input.value === " ") {
          try {
            this.input.setSelectionRange(1, 1);
          } catch (_) {}
        }
      }
    }

    writeBytes(uint8Array) {
      if (!uint8Array || uint8Array.length === 0 || this.disposed) {
        return;
      }
      if (hasBellByte(uint8Array)) {
        this.bellUntil = performance.now() + 130;
      }
      if (this.term) {
        this.term.write(uint8Array);
        this.updateJumpButton();
        this.markDirty();
      } else {
        // Copy slice so caller can't mutate queued buffer
        this.pendingWrites.push(new Uint8Array(uint8Array));
      }
    }

    writeText(text) {
      if (!text || this.disposed) {
        return;
      }
      if (hasBellByte(text)) {
        this.bellUntil = performance.now() + 130;
      }
      if (this.term) {
        this.term.write(text);
        this.updateJumpButton();
        this.markDirty();
      } else {
        this.pendingWrites.push(String(text));
      }
    }

    // Compatible with existing MuxTerminal.scrollBy:
    //   deltaLines > 0 => scroll UP into scrollback
    //   deltaLines < 0 => scroll DOWN toward live bottom
    scrollBy(deltaLines) {
      if (!this.term || !deltaLines) {
        return;
      }
      const n = Math.trunc(deltaLines);
      if (n === 0) {
        return;
      }
      // GhosttyVT.scrollLines uses negative = up into scrollback, positive = down
      this.term.scrollLines(-n);
      this.updateJumpButton();
      this.markDirty();
    }

    scrollToBottom() {
      this.stopMomentum();
      if (this.term) {
        this.term.scrollToBottom();
      }
      this.updateJumpButton();
      this.markDirty();
    }

    getScrollInfo() {
      if (!this.term || typeof this.term.getScrollInfo !== "function") {
        return {
          totalRows: this.rows,
          viewportRows: this.rows,
          offsetFromBottom: 0,
          isAtBottom: true,
        };
      }
      return this.term.getScrollInfo();
    }

    updateJumpButton(scrollInfo) {
      if (!this.jumpBtn) {
        return;
      }
      const info = scrollInfo || this.getScrollInfo();
      const scrolledUp = info && info.offsetFromBottom > 0;
      this.jumpBtn.classList.toggle("hidden", !scrolledUp);
    }

    stopMomentum() {
      if (this.momentumRafId !== null) {
        cancelAnimationFrame(this.momentumRafId);
        this.momentumRafId = null;
      }
    }

    markDirty() {
      this.dirty = true;
      this.scheduleRender();
    }

    scheduleRender() {
      if (this.rafId !== null || this.disposed) {
        return;
      }
      this.rafId = requestAnimationFrame(() => {
        this.rafId = null;
        if (this.disposed) {
          return;
        }
        if (this.dirty || performance.now() < this.bellUntil) {
          this.render();
        }
      });
    }

    render() {
      this.dirty = false;
      const dpr = getDevicePixelRatio();
      const width = this.canvas.width / dpr;
      const height = this.canvas.height / dpr;
      if (width <= 0 || height <= 0) {
        return;
      }

      const bellActive = performance.now() < this.bellUntil;

      if (!this.term) {
        // Warm slab surface while WASM initializes (zero flash or black box)
        const ctx = this.ctx;
        ctx.save();
        ctx.scale(dpr, dpr);
        ctx.fillStyle = rgbToCss(DEFAULT_BG_RGB);
        ctx.fillRect(0, 0, width, height);
        ctx.restore();
        return;
      }

      const snapshot = this.term.snapshot();
      this.lastSnapshot = snapshot;
      if (snapshot && snapshot.scroll) {
        this.updateJumpButton(snapshot.scroll);
      }

      const originX = balancedAxisPadding(
        width,
        snapshot.cols * this.charW,
        this.charW,
        this.paddingX
      );
      const originY = balancedAxisPadding(
        height,
        snapshot.rows * this.charH,
        this.charH,
        this.paddingY
      );

      renderSnapshotToCanvas(
        this.ctx,
        snapshot,
        {
          dpr,
          width,
          height,
          charW: this.charW,
          charH: this.charH,
          baselineOffset: this.baselineOffset,
          fontSize: this.fontSize,
          fontFamily: this.fontFamily,
          originX,
          originY,
          startRow: 0,
          endRow: snapshot.rows,
        },
        {
          focused: this.focused,
          showCursor: true,
          bellActive,
          cursorRgb: CURSOR_RGB,
        }
      );

      if (bellActive) {
        this.scheduleRender();
      }
    }

    _sendToPty(str) {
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

    emitInput(str) {
      if (!str) {
        return;
      }
      this.resetInputBuffer();
      this._sendToPty(str);
    }

    addListener(target, event, handler, options) {
      if (!target || typeof target.addEventListener !== "function") {
        return;
      }
      target.addEventListener(event, handler, options);
      this.cleanups.push(() => {
        target.removeEventListener(event, handler, options);
      });
    }

    bindEvents() {
      // Touch scrolling with inertia + two-finger pinch-to-zoom + tap-to-focus
      let touchStartY = 0;
      let touchLastY = 0;
      let touchLastTime = 0;
      let touchMoved = false;
      let touchAccumPx = 0;
      let velocityPxPerMs = 0;
      let wheelAccumPx = 0;

      let pinching = false;
      let pinchStartDist = 0;
      let pinchStartFontSize = this.fontSize;

      const touchDistance = (t1, t2) =>
        Math.hypot(t2.clientX - t1.clientX, t2.clientY - t1.clientY);

      const startMomentum = (initialVelocity) => {
        this.stopMomentum();
        let vel = initialVelocity;
        let accum = 0;
        let prevTime = performance.now();

        const tick = (now) => {
          this.momentumRafId = null;
          if (this.disposed) {
            return;
          }
          const dt = Math.min(48, Math.max(1, now - prevTime));
          prevTime = now;

          accum += vel * dt;
          const lines = Math.trunc(accum / this.charH);
          if (lines !== 0) {
            accum -= lines * this.charH;
            const before = this.getScrollInfo().offsetFromBottom;
            this.scrollBy(lines);
            const after = this.getScrollInfo().offsetFromBottom;
            if (after === before) {
              // Hit top or bottom of scrollback
              return;
            }
          }

          vel *= Math.pow(0.92, dt / 16.667);
          if (Math.abs(vel) >= 0.03) {
            this.momentumRafId = requestAnimationFrame(tick);
          }
        };

        this.momentumRafId = requestAnimationFrame(tick);
      };

      this.addListener(
        this.stage,
        "touchstart",
        (ev) => {
          this.stopMomentum();
          if (ev.touches.length === 2) {
            pinching = true;
            touchMoved = true;
            pinchStartDist = Math.max(10, touchDistance(ev.touches[0], ev.touches[1]));
            pinchStartFontSize = this.fontSize;
          } else if (ev.touches.length === 1) {
            pinching = false;
            touchStartY = ev.touches[0].clientY;
            touchLastY = touchStartY;
            touchLastTime = performance.now();
            touchMoved = false;
            touchAccumPx = 0;
            velocityPxPerMs = 0;
          }
        },
        { passive: true }
      );

      this.addListener(
        this.stage,
        "touchmove",
        (ev) => {
          if (ev.touches.length === 2 && pinching) {
            ev.preventDefault();
            const dist = touchDistance(ev.touches[0], ev.touches[1]);
            const scale = dist / pinchStartDist;
            const target = Math.max(
              PINCH_MIN_FONT,
              Math.min(PINCH_MAX_FONT, Math.round(pinchStartFontSize * scale))
            );
            if (target !== this.fontSize) {
              const next = this.setFontSize(target);
              this.onFontSizeChange(next);
            }
            return;
          }

          if (ev.touches.length !== 1 || pinching) {
            return;
          }

          const y = ev.touches[0].clientY;
          const now = performance.now();
          const dy = y - touchLastY;
          const dt = Math.max(1, now - touchLastTime);
          if (Math.abs(y - touchStartY) > 6) {
            touchMoved = true;
          }
          touchLastY = y;
          touchLastTime = now;

          const instantVel = dy / dt;
          velocityPxPerMs = velocityPxPerMs * 0.55 + instantVel * 0.45;
          touchAccumPx += dy;

          if (touchMoved) {
            ev.preventDefault();
          }

          const lines = Math.trunc(touchAccumPx / this.charH);
          if (lines !== 0) {
            touchAccumPx -= lines * this.charH;
            this.scrollBy(lines);
          }
        },
        { passive: false }
      );

      this.addListener(
        this.stage,
        "touchend",
        (ev) => {
          if (pinching) {
            if (ev.touches.length < 2) {
              pinching = false;
            }
            return;
          }
          if (!touchMoved) {
            this.focus();
          } else if (Math.abs(velocityPxPerMs) > 0.18) {
            startMomentum(velocityPxPerMs);
          }
        },
        { passive: true }
      );

      this.addListener(this.stage, "touchcancel", () => {
        pinching = false;
        this.stopMomentum();
      });

      this.addListener(this.stage, "click", () => {
        this.focus();
      });

      this.addListener(
        this.stage,
        "wheel",
        (ev) => {
          ev.preventDefault();
          this.stopMomentum();
          let deltaPx;
          if (ev.deltaMode === 1) {
            deltaPx = ev.deltaY * this.charH * 2;
          } else if (ev.deltaMode === 2) {
            deltaPx = ev.deltaY * this.charH * Math.max(1, this.rows - 2);
          } else {
            deltaPx = ev.deltaY;
          }
          wheelAccumPx += deltaPx;
          const lines = Math.trunc(wheelAccumPx / this.charH);
          if (lines !== 0) {
            wheelAccumPx -= lines * this.charH;
            // Negative deltaY (scroll up) => positive scrollBy (up into scrollback)
            this.scrollBy(-lines);
          }
        },
        { passive: false }
      );

      if (this.jumpBtn) {
        this.addListener(this.jumpBtn, "click", (ev) => {
          ev.stopPropagation();
          this.scrollToBottom();
          this.focus();
        });
      }

      // Soft keyboard & Android/iOS IME handling using a sentinel-buffered diff.
      // Never clears input.value mid-composition (which causes Samsung Keyboard /
      // Gboard to re-emit the whole autocorrected word as a ghost suffix on Space).
      const SENTINEL = " ";
      this.resetInputBuffer();

      const syncFromInput = (ev) => {
        const raw = this.input.value;
        const isComp = this.composing || Boolean(ev && ev.isComposing);

        // User hit Backspace with no buffered word: sentinel was deleted.
        if (raw.length === 0) {
          const deletes = Array.from(this.sentBuf).length + 1;
          this.sentBuf = "";
          this._sendToPty("\x7f".repeat(deletes));
          if (!isComp) {
            this.resetInputBuffer();
          }
          return;
        }

        let current;
        let sentinelIntact = false;
        if (raw.startsWith(SENTINEL)) {
          current = raw.slice(SENTINEL.length);
          sentinelIntact = true;
        } else if (raw.endsWith(SENTINEL)) {
          current = raw.slice(0, raw.length - SENTINEL.length);
        } else {
          current = raw;
        }

        // Normalize CRLF/LF to CR for terminal Enter.
        const normCurrent = current.replace(/\r?\n/g, "\r");
        const prev = this.sentBuf;

        // Diff by Unicode code points so emoji/surrogate pairs delete cleanly.
        const prevCp = Array.from(prev);
        const currCp = Array.from(normCurrent);
        let common = 0;
        const minLen = Math.min(prevCp.length, currCp.length);
        while (common < minLen && prevCp[common] === currCp[common]) {
          common++;
        }

        const deletes = prevCp.length - common;
        const added = currCp.slice(common).join("");

        // Handle Ctrl-latched single character from soft keyboard cleanly.
        if (this.ctrlLatched && deletes === 0 && added.length === 1 && added !== "\r") {
          this.resetInputBuffer();
          this._sendToPty(added);
          return;
        }

        if (deletes > 0 || added.length > 0) {
          let payload = "";
          if (deletes > 0) {
            payload += "\x7f".repeat(deletes);
          }
          if (added.length > 0) {
            payload += added;
          }
          this.sentBuf = normCurrent;
          this._sendToPty(payload);
        }

        // Only reset the hidden textarea once composition has ended AND we hit a
        // natural word boundary (space/enter/tab/paste) or lost the sentinel.
        const inputType = ev && ev.inputType ? ev.inputType : "";
        const hitBoundary =
          !sentinelIntact ||
          normCurrent.endsWith(" ") ||
          normCurrent.endsWith("\r") ||
          normCurrent.endsWith("\t") ||
          inputType === "insertFromPaste" ||
          normCurrent.length > 48;

        if (!isComp && hitBoundary) {
          this.resetInputBuffer();
        }
      };

      this.addListener(this.input, "focus", () => {
        this.focused = true;
        if (!this.composing && !this.sentBuf) {
          this.resetInputBuffer();
        }
        this.markDirty();
      });
      this.addListener(this.input, "blur", () => {
        this.focused = false;
        this.resetInputBuffer();
        this.markDirty();
      });

      this.addListener(this.input, "compositionstart", () => {
        this.composing = true;
      });
      this.addListener(this.input, "compositionupdate", (ev) => {
        this.composing = true;
        syncFromInput(ev);
      });
      this.addListener(this.input, "compositionend", (ev) => {
        this.composing = false;
        syncFromInput(ev);
      });
      this.addListener(this.input, "input", (ev) => {
        syncFromInput(ev);
      });

      this.addListener(this.input, "keydown", (ev) => {
        // Android soft keyboards emit keyCode 229 ("Unidentified") during IME
        // input; let the sentinel-diff input handler process those cleanly.
        if (this.composing || ev.isComposing || ev.keyCode === 229 || ev.key === "Unidentified") {
          return;
        }
        const key = ev.key;
        let seq = null;
        if (ev.ctrlKey && !ev.altKey && !ev.metaKey && key.length === 1) {
          const up = key.toUpperCase().charCodeAt(0);
          if (up >= 64 && up <= 95) {
            seq = String.fromCharCode(up - 64);
          } else if (key === " ") {
            seq = "\x00";
          }
        } else if (ev.altKey && !ev.ctrlKey && !ev.metaKey && key.length === 1) {
          seq = `\x1b${key}`;
        } else if (key === "Enter") {
          seq = "\r";
        } else if (key === "Backspace") {
          seq = "\x7f";
        } else if (key === "Tab") {
          seq = ev.shiftKey ? "\x1b[Z" : "\t";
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
        } else if (key === "Insert") {
          seq = "\x1b[2~";
        } else if (key === "Delete") {
          seq = "\x1b[3~";
        } else if (key === "PageUp") {
          const info = this.getScrollInfo();
          if (ev.shiftKey || info.totalRows > info.viewportRows) {
            this.scrollBy(Math.max(1, this.rows - 2));
            ev.preventDefault();
            return;
          }
          seq = "\x1b[5~";
        } else if (key === "PageDown") {
          const info = this.getScrollInfo();
          if (ev.shiftKey || info.offsetFromBottom > 0) {
            this.scrollBy(-Math.max(1, this.rows - 2));
            ev.preventDefault();
            return;
          }
          seq = "\x1b[6~";
        }

        if (seq !== null) {
          ev.preventDefault();
          this.resetInputBuffer();
          this._sendToPty(seq);
        }
      });

      if (typeof ResizeObserver !== "undefined" && this.stage) {
        this.resizeObserver = new ResizeObserver(() => this.fit());
        this.resizeObserver.observe(this.stage);
      }
      this.addListener(global, "resize", () => this.fit());
      if (global.visualViewport) {
        this.addListener(global.visualViewport, "resize", () => this.fit());
      }
    }
  }

  // ---- Pooled Ghostty Fleet Wall Mini-Preview Renderer (window.MuxTerminalPreview) ----
  let previewTerm = null;
  let previewCols = 0;
  let previewRows = 0;
  let previewBgKey = -1;

  function computeRowsInUse(snapshot, defaultBgKey) {
    if (typeof snapshot.rowsInUse === "number" && snapshot.rowsInUse >= 0) {
      return Math.min(snapshot.rows, snapshot.rowsInUse);
    }
    const rowsData = snapshot.rowsData || [];
    let lastUsed = 0;
    for (let r = rowsData.length - 1; r >= 0; r--) {
      const cells = rowsData[r] && rowsData[r].cells;
      if (!cells) {
        continue;
      }
      let active = false;
      for (let c = 0; c < cells.length; c++) {
        const cell = cells[c];
        if (!cell) {
          continue;
        }
        const hasText = cell.text && cell.text.trim().length > 0;
        const hasBg = cell.bg && rgbKey(cell.bg) !== defaultBgKey;
        if (hasText || hasBg) {
          active = true;
          break;
        }
      }
      if (active) {
        lastUsed = r + 1;
        break;
      }
    }
    if (snapshot.cursor && snapshot.cursor.visible) {
      lastUsed = Math.max(lastUsed, snapshot.cursor.y + 1);
    }
    return Math.min(snapshot.rows, lastUsed);
  }

  function acquirePreviewTerminal(cols, rows, bgRgb) {
    const bgKey = rgbKey(bgRgb);
    if (!previewTerm || previewBgKey !== bgKey) {
      if (previewTerm && typeof previewTerm.dispose === "function") {
        previewTerm.dispose();
      }
      previewTerm = global.GhosttyVT.createTerminal({
        cols,
        rows,
        scrollback: 0,
        bg: bgRgb,
        fg: DEFAULT_FG_RGB,
        cursorColor: CURSOR_RGB,
      });
      previewCols = cols;
      previewRows = rows;
      previewBgKey = bgKey;
      return previewTerm;
    }

    previewTerm.reset();
    if (previewCols !== cols || previewRows !== rows) {
      previewTerm.resize(cols, rows);
      previewCols = cols;
      previewRows = rows;
    }
    return previewTerm;
  }

  function renderPreviewSync(canvas, rawBytes, options) {
    if (!canvas || !global.GhosttyVT || !global.GhosttyVT.isReady()) {
      return false;
    }
    const opts = options || {};
    const cols = Math.max(20, Number(opts.cols) || 80);
    const rows = Math.max(4, Number(opts.rows) || 24);
    const fontSize = Math.max(7, Math.min(18, Number(opts.fontSize) || 9.5));
    const maxVisibleRows = Math.max(1, Number(opts.maxVisibleRows) || 11);
    const bgRgb = parseColorToRgb(opts.bg, DEFAULT_BG_RGB);
    const paddingX = opts.paddingX !== undefined ? Number(opts.paddingX) : 8;
    const paddingY = opts.paddingY !== undefined ? Number(opts.paddingY) : 6;

    const term = acquirePreviewTerminal(cols, rows, bgRgb);
    if (rawBytes && (typeof rawBytes === "string" ? rawBytes.length > 0 : rawBytes.byteLength > 0)) {
      term.write(rawBytes);
    }
    const snapshot = term.snapshot();

    const ctx = canvas.getContext("2d");
    if (!ctx) {
      return false;
    }
    const dpr = getDevicePixelRatio();
    const metrics = measureFontMetrics(ctx, fontSize, FONT_FAMILY);
    const usedRows = computeRowsInUse(snapshot, rgbKey(bgRgb));

    // Resolve CSS canvas size: use mounted layout box if non-zero, falling back to
    // parentElement box (e.g. if canvas is temporarily `.hidden` until painted),
    // or ideal grid dimensions if unmounted.
    let rect =
      typeof canvas.getBoundingClientRect === "function"
        ? canvas.getBoundingClientRect()
        : { width: 0, height: 0 };
    if (
      (rect.width < 20 || rect.height < 20) &&
      canvas.parentElement &&
      typeof canvas.parentElement.getBoundingClientRect === "function"
    ) {
      const parentRect = canvas.parentElement.getBoundingClientRect();
      if (parentRect.width >= 20 && parentRect.height >= 20) {
        rect = parentRect;
      }
    }
    const idealRows = Math.min(maxVisibleRows, Math.max(1, usedRows || maxVisibleRows));
    const cssW =
      rect.width >= 20
        ? rect.width
        : Math.ceil(cols * metrics.charW + paddingX * 2);
    const cssH =
      rect.height >= 20
        ? rect.height
        : Math.ceil(idealRows * metrics.charH + paddingY * 2);

    const pixelW = Math.max(1, Math.floor(cssW * dpr));
    const pixelH = Math.max(1, Math.floor(cssH * dpr));
    if (canvas.width !== pixelW || canvas.height !== pixelH) {
      canvas.width = pixelW;
      canvas.height = pixelH;
    }

    // Crop to the foot of what the agent is saying (matching apps/mux/src/fleet.rs WallTile)
    const fitRows = Math.max(
      1,
      Math.min(maxVisibleRows, Math.floor((cssH - paddingY * 2) / metrics.charH))
    );
    const endRow = usedRows > 0 ? Math.min(snapshot.rows, usedRows) : 0;
    const startRow = Math.max(0, endRow - fitRows);

    renderSnapshotToCanvas(
      ctx,
      snapshot,
      {
        dpr,
        width: cssW,
        height: cssH,
        charW: metrics.charW,
        charH: metrics.charH,
        baselineOffset: metrics.baselineOffset,
        fontSize,
        fontFamily: FONT_FAMILY,
        originX: paddingX,
        originY: paddingY,
        startRow,
        endRow,
      },
      {
        bgRgb,
        cursorRgb: CURSOR_RGB,
        focused: false,
        showCursor: true,
        bellActive: false,
      }
    );

    return true;
  }

  const MuxTerminalPreview = {
    renderToCanvas(canvas, rawBytes, opts) {
      if (!canvas) {
        return Promise.resolve(false);
      }
      const vt = global.GhosttyVT;
      if (!vt) {
        return Promise.resolve(false);
      }
      if (typeof vt.isReady === "function" && vt.isReady()) {
        return Promise.resolve(renderPreviewSync(canvas, rawBytes, opts));
      }
      if (typeof vt.ready === "function") {
        return vt
          .ready()
          .then(() => renderPreviewSync(canvas, rawBytes, opts))
          .catch(() => false);
      }
      return Promise.resolve(false);
    },

    dispose() {
      if (previewTerm && typeof previewTerm.dispose === "function") {
        previewTerm.dispose();
      }
      previewTerm = null;
      previewCols = 0;
      previewRows = 0;
      previewBgKey = -1;
    },
  };

  global.MuxTerminal = MuxTerminal;
  global.MuxTerminalPreview = MuxTerminalPreview;
})(typeof window !== "undefined" ? window : globalThis);
