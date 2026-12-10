/**
 * The hypnotic sound visualizer: breathing rings in a feedback tunnel, bent by 16 frequency
 * bands. WebGL2 with a ping-pong framebuffer; a Canvas 2D fallback draws plain rings.
 * It reads the page's analyser (audio.ts) and breathes on its own when nothing plays.
 */
import { engine, idleLevels } from './audio';

const VERT = `#version 300 es
in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;

// One frame: last frame pushed outward and turned a little, plus new rings.
const SCENE = `#version 300 es
precision highp float;
uniform sampler2D uPrev;
uniform vec2 uRes;
uniform float uTime;
uniform float uLevel;
uniform float uBurst;
uniform vec3 uBurstColor;
uniform float uBands[16];
in vec2 vUv;
out vec4 outColor;

float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
float noise(vec2 p) {
  vec2 i = floor(p), f = fract(p);
  vec2 u = f * f * (3.0 - 2.0 * f);
  return mix(mix(hash(i), hash(i + vec2(1, 0)), u.x), mix(hash(i + vec2(0, 1)), hash(i + vec2(1, 1)), u.x), u.y);
}
// cream, Mico yellow, then the cable colours
vec3 palette(float t) {
  t = fract(t);
  vec3 c0 = vec3(1.0, 0.96, 0.85);
  vec3 c1 = vec3(0.95, 0.76, 0.19);
  vec3 c2 = vec3(0.85, 0.54, 0.23);
  vec3 c3 = vec3(0.23, 0.65, 0.63);
  vec3 c4 = vec3(0.54, 0.44, 0.82);
  float s = t * 5.0;
  if (s < 1.0) return mix(c0, c1, s);
  if (s < 2.0) return mix(c1, c2, s - 1.0);
  if (s < 3.0) return mix(c2, c3, s - 2.0);
  if (s < 4.0) return mix(c3, c4, s - 3.0);
  return mix(c4, c0, s - 4.0);
}
float band(float x) {
  float f = clamp(x, 0.0, 0.999) * 15.0;
  int i = int(floor(f));
  float t = fract(f);
  return mix(uBands[i], uBands[min(i + 1, 15)], t * t * (3.0 - 2.0 * t));
}

void main() {
  float aspect = uRes.x / uRes.y;
  vec2 p = (vUv - 0.5) * vec2(aspect, 1.0);
  float r = length(p);
  float a = atan(p.y, p.x);

  // feedback: sample nearer the centre, so old rings drift outward and fade
  float zoom = 0.988 - uLevel * 0.01;
  float rot = 0.0018 + uLevel * 0.004;
  vec2 q = mat2(cos(rot), -sin(rot), sin(rot), cos(rot)) * (p * zoom);
  vec3 prev = texture(uPrev, q / vec2(aspect, 1.0) + 0.5).rgb * (0.915 - uLevel * 0.02);

  // bands wrap around the circle twice, smoothly, so no corner shows
  float b = band(0.5 - 0.5 * cos(a * 2.0 + uTime * 0.05));
  float warp = noise(vec2(cos(a) * 1.3 + uTime * 0.1, sin(a) * 1.3 + r * 2.0 - uTime * 0.2));
  float wave = sin((r + warp * 0.06) * 70.0 - uTime * 2.2 - b * 6.0);
  float ring = smoothstep(0.9, 1.0, wave) * (0.06 + b * 0.9 + uLevel * 0.6);
  ring *= smoothstep(0.03, 0.14, r) * smoothstep(1.0, 0.3, r);

  // the voice: a bright loop near the centre that swells with the level
  float rr = 0.15 + uLevel * 0.08 + b * 0.025 + warp * 0.012;
  float core = exp(-pow((r - rr) * 55.0, 2.0)) * (0.25 + uLevel * 1.4);

  vec3 col = palette(r * 1.15 - uTime * 0.035 + b * 0.25) * ring + vec3(1.0, 0.95, 0.82) * core;
  // a pad hit sends a ring of its colour outward
  float front = (1.0 - uBurst) * 0.95;
  col += uBurstColor * uBurst * exp(-pow((r - front) * 14.0, 2.0)) * 1.4;
  outColor = vec4(prev + col * 0.42, 1.0);
}`;

const PRESENT = `#version 300 es
precision highp float;
uniform sampler2D uFrame;
uniform vec2 uRes;
uniform float uTime;
uniform vec3 uBg;
in vec2 vUv;
out vec4 outColor;
float hash(vec2 p) { return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453); }
void main() {
  vec3 c = texture(uFrame, vUv).rgb;
  c = 1.0 - exp(-c * 1.5);
  vec2 d = (vUv - 0.5) * vec2(uRes.x / uRes.y, 1.0);
  float vig = smoothstep(1.05, 0.25, length(d));
  vec3 col = uBg + c * vig;
  col += (hash(gl_FragCoord.xy + fract(uTime) * 91.0) - 0.5) * 0.035;
  outColor = vec4(col, 1.0);
}`;

function compile(gl: WebGL2RenderingContext, frag: string): WebGLProgram {
  const prog = gl.createProgram()!;
  for (const [type, src] of [
    [gl.VERTEX_SHADER, VERT],
    [gl.FRAGMENT_SHADER, frag],
  ] as const) {
    const sh = gl.createShader(type)!;
    gl.shaderSource(sh, src);
    gl.compileShader(sh);
    if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(sh) ?? 'shader');
    gl.attachShader(prog, sh);
  }
  gl.bindAttribLocation(prog, 0, 'aPos');
  gl.linkProgram(prog);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(prog) ?? 'link');
  return prog;
}

const hex = (h: string): [number, number, number] => {
  const n = parseInt(h.replace('#', ''), 16);
  return [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
};

interface Target {
  tex: WebGLTexture;
  fbo: WebGLFramebuffer;
}

export class Visualizer {
  private gl: WebGL2RenderingContext | null = null;
  private ctx2d: CanvasRenderingContext2D | null = null;
  private scene?: WebGLProgram;
  private present?: WebGLProgram;
  private targets: Target[] = [];
  private w = 0;
  private h = 0;
  private visible = true;
  private raf = 0;
  private bands = new Float32Array(16);
  private smooth = new Float32Array(16);
  private level = 0;
  private burst = 0;
  private burstColor: [number, number, number] = [1, 1, 1];
  private start = performance.now();
  private still = matchMedia('(prefers-reduced-motion: reduce)').matches;
  private framesLeft = Infinity;

  constructor(
    private canvas: HTMLCanvasElement,
    private scale = 0.7,
  ) {
    const gl = canvas.getContext('webgl2', { antialias: false, alpha: false, preserveDrawingBuffer: false });
    try {
      if (!gl) throw new Error('no webgl2');
      this.gl = gl;
      this.scene = compile(gl, SCENE);
      this.present = compile(gl, PRESENT);
      const buf = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, buf);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
      gl.enableVertexAttribArray(0);
      gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    } catch {
      this.gl = null;
      this.ctx2d = canvas.getContext('2d');
    }
    new ResizeObserver(() => this.resize()).observe(canvas);
    new IntersectionObserver(([e]) => {
      this.visible = !!e?.isIntersecting;
      if (this.visible) this.loop();
    }).observe(canvas);
    document.addEventListener('visibilitychange', () => {
      if (!document.hidden) this.loop();
    });
    window.addEventListener('mico:pad', (e) => {
      const { pad } = (e as CustomEvent).detail;
      this.burst = 1;
      this.burstColor = hex(pad.color);
      if (this.still) this.framesLeft = 90;
      this.loop();
    });
    if (this.still) this.framesLeft = 120;
    this.resize();
    this.loop();
  }

  private resize() {
    const dpr = Math.min(window.devicePixelRatio || 1, 1.5);
    const w = Math.max(2, Math.round(this.canvas.clientWidth * dpr * this.scale));
    const h = Math.max(2, Math.round(this.canvas.clientHeight * dpr * this.scale));
    if (w === this.w && h === this.h) return;
    this.w = this.canvas.width = w;
    this.h = this.canvas.height = h;
    const gl = this.gl;
    if (!gl) return;
    const half = !!gl.getExtension('EXT_color_buffer_float');
    for (const t of this.targets) {
      gl.deleteTexture(t.tex);
      gl.deleteFramebuffer(t.fbo);
    }
    this.targets = [0, 1].map(() => {
      const tex = gl.createTexture()!;
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.texImage2D(
        gl.TEXTURE_2D,
        0,
        half ? gl.RGBA16F : gl.RGBA8,
        w,
        h,
        0,
        gl.RGBA,
        half ? gl.HALF_FLOAT : gl.UNSIGNED_BYTE,
        null,
      );
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      const fbo = gl.createFramebuffer()!;
      gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
      gl.clearColor(0, 0, 0, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
      return { tex, fbo };
    });
    if (this.still) this.framesLeft = Math.max(this.framesLeft, 120);
  }

  private loop = () => {
    if (this.raf || !this.visible || document.hidden || this.framesLeft <= 0) return;
    this.raf = requestAnimationFrame((now) => {
      this.raf = 0;
      this.frame(now);
      this.framesLeft--;
      this.loop();
    });
  };

  private frame(now: number) {
    const t = (now - this.start) / 1000;
    const idle = idleLevels(t, this.bands);
    const live = engine.read();
    let level = idle;
    if (live) {
      level = Math.max(idle * 0.5, live.level);
      for (let i = 0; i < 16; i++) this.bands[i] = Math.max(this.bands[i]! * 0.5, live.bands[i]!);
    }
    // ease towards new values so the motion stays fluid
    this.level += (level - this.level) * 0.18;
    for (let i = 0; i < 16; i++) this.smooth[i] = this.smooth[i]! + (this.bands[i]! - this.smooth[i]!) * 0.25;
    this.burst = Math.max(0, this.burst - 0.012);

    if (this.gl) this.drawGl(t);
    else this.draw2d(t);
  }

  private drawGl(t: number) {
    const gl = this.gl!;
    const [read, write] = this.targets as [Target, Target];
    gl.viewport(0, 0, this.w, this.h);

    gl.useProgram(this.scene!);
    gl.bindFramebuffer(gl.FRAMEBUFFER, write.fbo);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, read.tex);
    const s = this.scene!;
    gl.uniform1i(gl.getUniformLocation(s, 'uPrev'), 0);
    gl.uniform2f(gl.getUniformLocation(s, 'uRes'), this.w, this.h);
    gl.uniform1f(gl.getUniformLocation(s, 'uTime'), t);
    gl.uniform1f(gl.getUniformLocation(s, 'uLevel'), this.level);
    gl.uniform1f(gl.getUniformLocation(s, 'uBurst'), this.burst);
    gl.uniform3fv(gl.getUniformLocation(s, 'uBurstColor'), this.burstColor);
    gl.uniform1fv(gl.getUniformLocation(s, 'uBands'), this.smooth);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    gl.useProgram(this.present!);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.bindTexture(gl.TEXTURE_2D, write.tex);
    const p = this.present!;
    gl.uniform1i(gl.getUniformLocation(p, 'uFrame'), 0);
    gl.uniform2f(gl.getUniformLocation(p, 'uRes'), this.w, this.h);
    gl.uniform1f(gl.getUniformLocation(p, 'uTime'), t);
    gl.uniform3fv(gl.getUniformLocation(p, 'uBg'), [0.043, 0.047, 0.043]);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    this.targets = [write, read];
  }

  private draw2d(t: number) {
    const c = this.ctx2d;
    if (!c) return;
    const { w, h } = this;
    c.fillStyle = 'rgba(11, 12, 11, 0.25)';
    c.fillRect(0, 0, w, h);
    const cx = w / 2;
    const cy = h / 2;
    const max = Math.hypot(cx, cy);
    for (let i = 0; i < 18; i++) {
      const b = this.smooth[i % 16]!;
      const r = ((i / 18 + t * 0.05) % 1) * max;
      c.strokeStyle = `hsla(${45 - i * 9}, 80%, ${55 + b * 30}%, ${0.08 + b * 0.5})`;
      c.lineWidth = 1 + b * 3 + this.level * 2;
      c.beginPath();
      c.arc(cx, cy, r, 0, Math.PI * 2);
      c.stroke();
    }
  }
}

/** Starts a visualizer on every `canvas[data-visualizer]` on the page. */
export function mountVisualizers() {
  for (const canvas of document.querySelectorAll<HTMLCanvasElement>('canvas[data-visualizer]')) {
    if (canvas.dataset.mounted) continue;
    canvas.dataset.mounted = '1';
    new Visualizer(canvas, Number(canvas.dataset.scale) || 0.7);
  }
}
