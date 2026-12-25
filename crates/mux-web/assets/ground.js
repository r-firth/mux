// 1:1 WebGL2 port of Mux's macOS Metal ground shader (apps/mux/src/ground.metal + ground.rs).
// Renders the round LED dot panel lit by 8 drifting ink blobs, dual crossing tides,
// blue-noise ordered dither (from /blue-noise-64.bin), focus rim glow, active tab chip glow,
// ink-dissolve wakes on tab switches, and pulsing peach rings when an agent needs you.
(function (global) {
  "use strict";

  const INKS = {
    peach: [242, 154, 107],
    rose: [208, 112, 139],
    teal: [63, 179, 181],
    gold: [216, 163, 92],
  };

  const ACCENTS = {
    peach: ["rose", "gold"],
    rose: ["peach", "teal"],
    teal: ["gold", "peach"],
    gold: ["peach", "rose"],
  };

  // Exact constants from apps/mux/src/ground.rs & ground_gpu.rs
  const LEVEL_TOP = 0.8;
  const CALL_LEVEL_TOP = 0.9;
  const SIGNAL_RGB = INKS.peach;
  const GROUND_RGB = [12 / 255, 10 / 255, 9 / 255];
  const FLOOR = 0.035;
  const WAKE_MS = 700;
  const WAKE_PEAK = 2.4;
  const DISSOLVE_MS = 640;
  const RING_PERIOD = 2.4;
  const PANE_REACH = 300.0;
  const CHIP_REACH = 150.0;

  // Exact 8 slow drifting blobs from apps/mux/src/ground.rs
  const BLOBS = [
    { ink: 0, x: 0.12, y: 1.02, r: 0.52, s: 0.34, dx: 0.035, dy: 0.025, pace: 0.055, phase: 0.0 },
    { ink: 0, x: 0.58, y: 1.08, r: 0.42, s: 0.24, dx: 0.04, dy: 0.02, pace: 0.045, phase: 2.1 },
    { ink: 0, x: 0.96, y: 0.42, r: 0.3, s: 0.1, dx: 0.03, dy: 0.04, pace: 0.06, phase: 4.0 },
    { ink: 0, x: 0.03, y: 0.3, r: 0.26, s: 0.08, dx: 0.03, dy: 0.03, pace: 0.07, phase: 1.3 },
    { ink: 1, x: 0.3, y: 0.8, r: 0.28, s: 0.045, dx: 0.04, dy: 0.03, pace: 0.05, phase: 3.3 },
    { ink: 1, x: 0.88, y: 0.98, r: 0.22, s: 0.035, dx: 0.03, dy: 0.02, pace: 0.06, phase: 0.6 },
    { ink: 2, x: 0.72, y: 0.62, r: 0.26, s: 0.04, dx: 0.04, dy: 0.03, pace: 0.05, phase: 5.0 },
    { ink: 2, x: 0.08, y: 0.66, r: 0.2, s: 0.03, dx: 0.03, dy: 0.02, pace: 0.07, phase: 2.4 },
  ];

  function toneOf(rgb, strength) {
    return [(rgb[0] * strength) / 255, (rgb[1] * strength) / 255, (rgb[2] * strength) / 255];
  }

  function paletteFor(inkName) {
    const own = INKS[inkName] || INKS.peach;
    const [a1, a2] = ACCENTS[inkName] || ACCENTS.peach;
    return [
      toneOf(own, LEVEL_TOP),
      toneOf(INKS[a1], LEVEL_TOP),
      toneOf(INKS[a2], LEVEL_TOP),
      toneOf(SIGNAL_RGB, CALL_LEVEL_TOP),
    ];
  }

  const VERT_SRC = `#version 300 es
precision highp float;
void main() {
  vec2 at = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(at * 2.0 - 1.0, 0.0, 1.0);
}`;

  // Faithful 1:1 translation of apps/mux/src/ground.metal
  const FRAG_SRC = `#version 300 es
precision highp float;

uniform sampler2D u_noise;
uniform vec4 u_view;       // width, height, scale, stripHeight
uniform vec4 u_clock;      // timeSec, moving, shimmerStep, floor
uniform vec4 u_focus;      // x, y, w, h
uniform vec4 u_focusLight; // strength, active, 0, 0
uniform vec4 u_chip;       // x, y, w, h
uniform vec4 u_chipLight;  // active, 0, 0, 0
uniform vec4 u_wake;       // ox, oy, front, strength
uniform vec4 u_leaving;    // ox, oy, reached, active
uniform vec4 u_slab;       // x, y, w, h
uniform float u_hasSlab;
uniform vec4 u_blobs[8];
uniform float u_blobInks[8];
uniform vec3 u_tones[4];     // own, first, second, signal
uniform vec3 u_oldTones[4];  // dissolving previous ink
uniform vec3 u_ground;
uniform int u_callCount;
uniform vec4 u_calls[2];     // rect x,y,w,h
uniform vec4 u_rings[2];     // r1, b1, r2, b2
uniform float u_ringing[2];
uniform vec3 u_callInks[2];

out vec4 fragColor;

const float TURN = 6.28318530718;
const float PITCH = 3.3333333;
const float CORNER = 12.0;
const float DOT_SIZE = 0.26;
const float DOT_SWELL = 0.2;
const float UNLIT = 0.1;
const float WASH = 0.07;
const float CONTRAST = 1.35;
const float ACCENT = 2.2;
const float TIDE_IN_STRIP = 0.3;
const float WAVE_APART = 260.0;
const float WAVE_PACE = 0.27;
const float CROSS_APART = 410.0;
const float CROSS_PACE = 0.12;
const float TROUGH = 0.3;
const float CREST = 0.1;
const float WAKE_TRAIL = 170.0;
const float FOCUS_REACH = 56.0;
const float FOCUS_RIM = 8.0;
const float CHIP_GLOW = 22.0;
const float RING_WIDTH = 12.0;
const int SHIMMER_SHARE = 22;
const float SHIMMER = 0.07;
const float FRAY = 40.0;

float fall(float d, float reach) {
  float near = max(1.0 - d / reach, 0.0);
  return near * near;
}

float outsideRect(vec2 pt, vec4 rect) {
  vec2 away = max(max(rect.xy - pt, pt - rect.xy - rect.zw), vec2(0.0));
  return length(away);
}

float lit(float val, float threshold) {
  return smoothstep(threshold - 0.12, threshold + 0.12, val);
}

float readNoise(ivec2 cell) {
  ivec2 wrapped = ivec2(((cell.x % 64) + 64) % 64, ((cell.y % 64) + 64) % 64);
  return texelFetch(u_noise, wrapped, 0).r;
}

float castLight(vec2 pt, inout float signal, inout vec3 signalInk) {
  float own = 0.0;
  if (u_wake.w > 0.0) {
    float behind = u_wake.z - distance(pt, u_wake.xy);
    if (behind >= 0.0 && behind < WAKE_TRAIL) {
      float tail = 1.0 - behind / WAKE_TRAIL;
      own += u_wake.w * tail * tail * smoothstep(0.0, 8.0, behind);
    }
  }
  if (u_focusLight.y > 0.5) {
    float away = outsideRect(pt, u_focus);
    own += u_focusLight.x * (0.42 * fall(away, FOCUS_REACH) + 0.18 * fall(away, FOCUS_RIM));
  }
  if (u_chipLight.x > 0.5) {
    own += 0.3 * fall(outsideRect(pt, u_chip), CHIP_GLOW);
  }
  for (int i = 0; i < 2; i++) {
    if (i >= u_callCount) break;
    float away = outsideRect(pt, u_calls[i]);
    float l = 0.3 * fall(away, 20.0);
    if (u_ringing[i] > 0.5) {
      vec4 r = u_rings[i];
      float near = max(1.0 - abs(away - r.x) / RING_WIDTH, 0.0);
      float far = max(1.0 - abs(away - r.z) / RING_WIDTH, 0.0);
      l += r.y * near * near + r.w * far * far;
    } else {
      l += 0.3 * fall(away, 48.0);
    }
    signal += l;
    signalInk += l * u_callInks[i];
  }
  return own;
}

void main() {
  float scale = u_view.z;
  vec2 here = vec2(gl_FragCoord.x, u_view.y * scale - gl_FragCoord.y) / scale;

  // Under the solid slab nothing of the ground shows except around its 12px rounded corners.
  if (u_hasSlab > 0.5) {
    vec2 into = here - u_slab.xy;
    vec2 left = u_slab.zw - into;
    bool inside = into.x > 0.0 && into.y > 0.0 && left.x > 0.0 && left.y > 0.0;
    bool cornered = min(into.x, left.x) < CORNER && min(into.y, left.y) < CORNER;
    if (inside && !cornered) {
      fragColor = vec4(u_ground, 1.0);
      return;
    }
  }

  ivec2 at = ivec2(floor(here / PITCH));
  vec2 pt = (vec2(at) + 0.5) * PITCH;

  float f0 = 0.0;
  float f1 = 0.0;
  float f2 = 0.0;
  for (int i = 0; i < 8; i++) {
    vec4 blob = u_blobs[i];
    vec2 away = (pt - blob.xy) / blob.z;
    float v = blob.w * exp(-dot(away, away) * 2.3);
    int inkIdx = int(u_blobInks[i] + 0.5);
    if (inkIdx == 0) f0 += v;
    else if (inkIdx == 1) f1 += v;
    else f2 += v;
  }

  float own = u_clock.w + f0;
  float first = f1;
  float second = f2;
  float signal = 0.0;
  vec3 signalInk = vec3(0.0);

  bool moving = u_clock.y > 0.5;
  if (moving) {
    float t = u_clock.x;
    float reach = pt.y < u_view.w ? TIDE_IN_STRIP : 1.0;
    float wave = ((pt.x * 0.86 + pt.y * 0.5) / WAVE_APART - t * WAVE_PACE) * TURN;
    float cross = ((pt.y * 0.86 - pt.x * 0.5) / CROSS_APART - t * CROSS_PACE) * TURN;
    float crest = 0.5 + 0.5 * sin(wave);
    float swell = crest * crest * (0.6 + 0.4 * sin(cross));
    float carried = TROUGH + (1.6 - TROUGH) * swell;
    own = own * (1.0 + (carried - 1.0) * reach) + CREST * swell * reach;
  }
  own += castLight(pt, signal, signalInk);

  float turnOwn = (readNoise(at) * 255.0 + 0.5) / 256.0;
  float turnFirst = (readNoise(at + ivec2(23, 41)) * 255.0 + 0.5) / 256.0;
  float turnSecond = (readNoise(at + ivec2(47, 13)) * 255.0 + 0.5) / 256.0;
  float turnSignal = (readNoise(at + ivec2(31, 29)) * 255.0 + 0.5) / 256.0;
  float quirk = readNoise(at + ivec2(11, 53));

  if (moving && ((int(turnSignal * 256.0) + int(u_clock.z)) & 255) < SHIMMER_SHARE) {
    own += SHIMMER;
  }

  float strong = own * own * (3.0 - 2.0 * min(own, 1.0)) * CONTRAST;
  float up0 = lit(strong, turnOwn);
  float up1 = lit(first * ACCENT, turnFirst);
  float up2 = lit(second * ACCENT, turnSecond);
  float up3 = lit(signal, turnSignal);
  float burn = lit(strong - 1.0, turnOwn);

  bool old = false;
  if (u_leaving.w > 0.5) {
    float away = distance(pt, u_leaving.xy);
    old = away + (turnOwn - 0.5) * FRAY * 2.0 > u_leaving.z;
  }

  float about = smoothstep(0.02, 0.35, strong);
  vec3 ownInk = old ? u_oldTones[0] : u_tones[0];
  vec3 glow = UNLIT * about * (0.5 + quirk) * ownInk;
  glow += up0 * (0.45 + 0.5 * quirk + 0.45 * burn) * ownInk;
  glow += up1 * (old ? u_oldTones[1] : u_tones[1]);
  glow += up2 * (old ? u_oldTones[2] : u_tones[2]);
  glow += up3 * (signal > 0.0 ? signalInk / signal : u_tones[3]);

  float most = max(max(up0, up1), max(up2, up3));
  float dotSz = DOT_SIZE * (0.55 + 0.45 * quirk)
    + DOT_SWELL * most * (0.4 + 0.6 * min(strong, 1.5) / 1.5);
  float radius = PITCH * dotSz;
  float cover = clamp((radius - distance(here, pt)) * scale + 0.5, 0.0, 1.0);

  float spare = 0.0;
  vec3 spareInk = vec3(0.0);
  float wash = castLight(here, spare, spareInk);
  vec3 colour = u_ground + WASH * min(wash, 1.2) * ownInk;

  colour = mix(colour, min(colour + glow, vec3(1.0)), cover);
  fragColor = vec4(colour, 1.0);
}`;

  function compileShader(gl, type, src) {
    const sh = gl.createShader(type);
    gl.shaderSource(sh, src);
    gl.compileShader(sh);
    if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
      gl.deleteShader(sh);
      return null;
    }
    return sh;
  }

  function createFallbackNoise() {
    const bytes = new Uint8Array(64 * 64);
    for (let y = 0; y < 64; y++) {
      for (let x = 0; x < 64; x++) {
        const v = (52.9829189 * ((0.06711056 * x + 0.00583715 * y) % 1)) % 1;
        bytes[y * 64 + x] = Math.floor(v * 255);
      }
    }
    return bytes;
  }

  class MuxGround {
    constructor(canvas) {
      this.canvas = canvas;
      this.gl = canvas ? canvas.getContext("webgl2", { alpha: false, antialias: false, depth: false, stencil: false, powerPreference: "low-power" }) : null;
      this.ink = "peach";
      this.oldInk = "peach";
      this.waiting = false;
      this.reducedMotion = Boolean(
        window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches
      );
      this.t0 = performance.now();
      this.wake = null;      // { ox, oy, started }
      this.dissolve = null;  // { ox, oy, started, from }
      this.rafId = null;
      this.uniforms = null;
      this.program = null;
      this.noiseTex = null;
      this.dpr = 1;
      this.width = 1;
      this.height = 1;
      this._blobData = new Float32Array(32);
      this._blobInks = new Float32Array(8);
      this._tones = new Float32Array(12);
      this._oldTones = new Float32Array(12);
      this._calls = new Float32Array(8);
      this._rings = new Float32Array(8);
      this._ringing = new Float32Array(2);
      this._callInks = new Float32Array(6);

      if (this.gl) {
        this._initGl();
      }
    }

    _initGl() {
      const gl = this.gl;
      const vs = compileShader(gl, gl.VERTEX_SHADER, VERT_SRC);
      const fs = compileShader(gl, gl.FRAGMENT_SHADER, FRAG_SRC);
      if (!vs || !fs) {
        this.gl = null;
        return;
      }
      const prog = gl.createProgram();
      gl.attachShader(prog, vs);
      gl.attachShader(prog, fs);
      gl.linkProgram(prog);
      if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
        gl.deleteProgram(prog);
        this.gl = null;
        return;
      }
      this.program = prog;
      this.uniforms = {
        noise: gl.getUniformLocation(prog, "u_noise"),
        view: gl.getUniformLocation(prog, "u_view"),
        clock: gl.getUniformLocation(prog, "u_clock"),
        focus: gl.getUniformLocation(prog, "u_focus"),
        focusLight: gl.getUniformLocation(prog, "u_focusLight"),
        chip: gl.getUniformLocation(prog, "u_chip"),
        chipLight: gl.getUniformLocation(prog, "u_chipLight"),
        wake: gl.getUniformLocation(prog, "u_wake"),
        leaving: gl.getUniformLocation(prog, "u_leaving"),
        slab: gl.getUniformLocation(prog, "u_slab"),
        hasSlab: gl.getUniformLocation(prog, "u_hasSlab"),
        blobs: gl.getUniformLocation(prog, "u_blobs[0]"),
        blobInks: gl.getUniformLocation(prog, "u_blobInks[0]"),
        tones: gl.getUniformLocation(prog, "u_tones[0]"),
        oldTones: gl.getUniformLocation(prog, "u_oldTones[0]"),
        ground: gl.getUniformLocation(prog, "u_ground"),
        callCount: gl.getUniformLocation(prog, "u_callCount"),
        calls: gl.getUniformLocation(prog, "u_calls[0]"),
        rings: gl.getUniformLocation(prog, "u_rings[0]"),
        ringing: gl.getUniformLocation(prog, "u_ringing[0]"),
        callInks: gl.getUniformLocation(prog, "u_callInks[0]"),
      };

      const tex = gl.createTexture();
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.REPEAT);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.REPEAT);
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.R8, 64, 64, 0, gl.RED, gl.UNSIGNED_BYTE, createFallbackNoise());
      this.noiseTex = tex;

      // Load Mux's exact 64x64 blue-noise tile
      fetch("/blue-noise-64.bin")
        .then((r) => (r.ok ? r.arrayBuffer() : null))
        .then((buf) => {
          if (buf && buf.byteLength === 4096 && this.gl && this.noiseTex) {
            this.gl.activeTexture(this.gl.TEXTURE0);
            this.gl.bindTexture(this.gl.TEXTURE_2D, this.noiseTex);
            this.gl.texSubImage2D(
              this.gl.TEXTURE_2D,
              0,
              0,
              0,
              64,
              64,
              this.gl.RED,
              this.gl.UNSIGNED_BYTE,
              new Uint8Array(buf)
            );
            this.render(performance.now());
          }
        })
        .catch(() => {});

      const onResize = () => {
        this.resize();
        this.render(performance.now());
      };
      window.addEventListener("resize", onResize);
      document.addEventListener("visibilitychange", () => {
        if (document.hidden) {
          this.stop();
        } else if (!this.reducedMotion) {
          this.start();
        }
      });

      this.resize();
      // Initial opening wake from the top strip
      this.wake = { ox: this.width * 0.25, oy: 24, started: performance.now() };
      this.render(performance.now());
      if (!this.reducedMotion) {
        this.start();
      }
    }

    resize() {
      if (!this.canvas) return;
      this.dpr = Math.min(window.devicePixelRatio || 1, 2.5);
      this.width = Math.max(1, window.innerWidth);
      this.height = Math.max(1, window.innerHeight);
      this.canvas.width = Math.ceil(this.width * this.dpr);
      this.canvas.height = Math.ceil(this.height * this.dpr);
    }

    setInk(inkName, originEl) {
      if (!INKS[inkName]) return;
      const now = performance.now();
      let ox = this.width * 0.5;
      let oy = 28;
      if (originEl) {
        const r = originEl.getBoundingClientRect();
        ox = r.left + r.width * 0.5;
        oy = r.top + r.height * 0.5;
      }
      if (inkName !== this.ink) {
        this.oldInk = this.ink;
        this.ink = inkName;
        if (!this.reducedMotion) {
          this.dissolve = { ox, oy, started: now, from: this.oldInk };
          this.wake = { ox, oy, started: now };
        }
      }
      this.render(now);
    }

    setWaiting(isWaiting) {
      this.waiting = Boolean(isWaiting);
      if (this.reducedMotion) {
        this.render(performance.now());
      }
    }

    start() {
      if (this.rafId || !this.gl) return;
      const loop = (now) => {
        this.rafId = requestAnimationFrame(loop);
        this.render(now);
      };
      this.rafId = requestAnimationFrame(loop);
    }

    stop() {
      if (this.rafId) {
        cancelAnimationFrame(this.rafId);
        this.rafId = null;
      }
    }

    render(now) {
      const gl = this.gl;
      if (!gl || !this.program || !this.uniforms) return;

      const u = this.uniforms;
      const w = this.width;
      const h = this.height;
      const span = Math.max(w, h, 1);
      const tSec = (now - this.t0) * 0.001;
      const moving = this.reducedMotion ? 0.0 : 1.0;
      const shimmerStep = ((Math.floor((now - this.t0) / 80) * 29) & 255);

      const stripEl = document.querySelector(".strip");
      const stripH = stripEl ? stripEl.getBoundingClientRect().bottom : 68;
      const slabEl =
        document.querySelector(".view.slab.active") ||
        document.querySelector("#auth-gate:not(.hidden) .auth-slab");
      const chipEl = document.querySelector(".nav-btn.active");
      const fleetChipEl = document.querySelector('.nav-btn[data-view="fleet"]');

      gl.viewport(0, 0, this.canvas.width, this.canvas.height);
      gl.useProgram(this.program);
      gl.uniform1i(u.noise, 0);
      gl.uniform4f(
        u.view,
        this.canvas.width / this.dpr,
        this.canvas.height / this.dpr,
        this.dpr,
        stripH
      );
      gl.uniform4f(u.clock, tSec, moving, shimmerStep, FLOOR);
      gl.uniform3fv(u.ground, GROUND_RGB);

      // Active slab rect & focus glow
      if (slabEl && slabEl.offsetWidth > 0 && slabEl.offsetHeight > 0) {
        const sr = slabEl.getBoundingClientRect();
        gl.uniform4f(u.slab, sr.left, sr.top, sr.width, sr.height);
        gl.uniform1f(u.hasSlab, 1.0);
        gl.uniform4f(u.focus, sr.left, sr.top, sr.width, sr.height);
        gl.uniform4f(u.focusLight, 1.0, 1.0, 0.0, 0.0);
      } else {
        gl.uniform4f(u.slab, 0, 0, 0, 0);
        gl.uniform1f(u.hasSlab, 0.0);
        gl.uniform4f(u.focus, 0, 0, 0, 0);
        gl.uniform4f(u.focusLight, 0.0, 0.0, 0.0, 0.0);
      }

      // Active tab chip glow
      if (chipEl && chipEl.offsetWidth > 0) {
        const cr = chipEl.getBoundingClientRect();
        gl.uniform4f(u.chip, cr.left, cr.top, cr.width, cr.height);
        gl.uniform4f(u.chipLight, 1.0, 0.0, 0.0, 0.0);
      } else {
        gl.uniform4f(u.chip, 0, 0, 0, 0);
        gl.uniform4f(u.chipLight, 0.0, 0.0, 0.0, 0.0);
      }

      // Wake ring on tab change
      if (this.wake && !this.reducedMotion) {
        const p = (now - this.wake.started) / WAKE_MS;
        if (p >= 1.0) {
          this.wake = null;
          gl.uniform4f(u.wake, 0, 0, 0, 0);
        } else {
          const ease = 1.0 - (1.0 - p) * (1.0 - p);
          const front = ease * Math.hypot(w, h) * 1.1;
          const strength = WAKE_PEAK * (1.0 - p) * (1.0 - p);
          gl.uniform4f(u.wake, this.wake.ox, this.wake.oy, front, strength);
        }
      } else {
        gl.uniform4f(u.wake, 0, 0, 0, 0);
      }

      // Dissolve frayed edge between old ink and new ink
      if (this.dissolve && !this.reducedMotion) {
        const p = (now - this.dissolve.started) / DISSOLVE_MS;
        if (p >= 1.0) {
          this.dissolve = null;
          gl.uniform4f(u.leaving, 0, 0, 0, 0);
        } else {
          const ease = 1.0 - (1.0 - p) * (1.0 - p);
          const reached = ease * (Math.hypot(w, h) + 80);
          gl.uniform4f(u.leaving, this.dissolve.ox, this.dissolve.oy, reached, 1.0);
          const oldPal = paletteFor(this.dissolve.from);
          for (let i = 0; i < 4; i++) {
            this._oldTones[i * 3] = oldPal[i][0];
            this._oldTones[i * 3 + 1] = oldPal[i][1];
            this._oldTones[i * 3 + 2] = oldPal[i][2];
          }
          gl.uniform3fv(u.oldTones, this._oldTones);
        }
      } else {
        gl.uniform4f(u.leaving, 0, 0, 0, 0);
      }

      const pal = paletteFor(this.ink);
      for (let i = 0; i < 4; i++) {
        this._tones[i * 3] = pal[i][0];
        this._tones[i * 3 + 1] = pal[i][1];
        this._tones[i * 3 + 2] = pal[i][2];
      }
      gl.uniform3fv(u.tones, this._tones);

      // 8 drifting blobs
      const blobData = this._blobData;
      const blobInks = this._blobInks;
      for (let i = 0; i < 8; i++) {
        const b = BLOBS[i];
        const bx = (b.x + b.dx * Math.sin(tSec * b.pace + b.phase)) * w;
        const by = (b.y + b.dy * Math.cos(tSec * b.pace * 0.8 + b.phase * 1.7)) * h;
        blobData[i * 4] = bx;
        blobData[i * 4 + 1] = by;
        blobData[i * 4 + 2] = b.r * span;
        blobData[i * 4 + 3] = b.s;
        blobInks[i] = b.ink;
      }
      gl.uniform4fv(u.blobs, blobData);
      gl.uniform1fv(u.blobInks, blobInks);

      // Caller rings in peach when any agent needs the user
      if (this.waiting) {
        const calls = this._calls;
        const rings = this._rings;
        const ringing = this._ringing;
        const callInks = this._callInks;
        calls.fill(0);
        rings.fill(0);
        ringing.fill(0);
        callInks.fill(0);
        const peachSig = toneOf(SIGNAL_RGB, CALL_LEVEL_TOP);
        let count = 0;

        const phase1 = (tSec % RING_PERIOD) / RING_PERIOD;
        const phase2 = ((tSec + RING_PERIOD * 0.5) % RING_PERIOD) / RING_PERIOD;
        const ringBright = (p) => Math.sin(p * Math.PI) * (1.0 - p * 0.35) * 0.9;

        if (fleetChipEl && fleetChipEl.offsetWidth > 0) {
          const fr = fleetChipEl.getBoundingClientRect();
          calls[0] = fr.left;
          calls[1] = fr.top;
          calls[2] = fr.width;
          calls[3] = fr.height;
          rings[0] = phase1 * CHIP_REACH;
          rings[1] = ringBright(phase1);
          rings[2] = phase2 * CHIP_REACH;
          rings[3] = ringBright(phase2);
          ringing[0] = moving;
          callInks[0] = peachSig[0];
          callInks[1] = peachSig[1];
          callInks[2] = peachSig[2];
          count++;
        }
        if (slabEl && slabEl.offsetWidth > 0 && count < 2) {
          const sr = slabEl.getBoundingClientRect();
          calls[count * 4] = sr.left;
          calls[count * 4 + 1] = sr.top;
          calls[count * 4 + 2] = sr.width;
          calls[count * 4 + 3] = sr.height;
          rings[count * 4] = phase1 * PANE_REACH;
          rings[count * 4 + 1] = ringBright(phase1) * 0.85;
          rings[count * 4 + 2] = phase2 * PANE_REACH;
          rings[count * 4 + 3] = ringBright(phase2) * 0.85;
          ringing[count] = moving;
          callInks[count * 3] = peachSig[0];
          callInks[count * 3 + 1] = peachSig[1];
          callInks[count * 3 + 2] = peachSig[2];
          count++;
        }

        gl.uniform1i(u.callCount, count);
        gl.uniform4fv(u.calls, calls);
        gl.uniform4fv(u.rings, rings);
        gl.uniform1fv(u.ringing, ringing);
        gl.uniform3fv(u.callInks, callInks);
      } else {
        gl.uniform1i(u.callCount, 0);
      }

      gl.drawArrays(gl.TRIANGLES, 0, 3);
    }
  }

  global.MuxGround = MuxGround;
})(window);
