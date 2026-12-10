/**
 * The page's sound: six soundboard pads synthesised with Web Audio (no sample files), and the
 * visitor's microphone when they ask for it. Everything goes through one analyser, which the
 * visualizer and the hero window's meters read. Nothing is recorded or sent anywhere.
 */

export interface Pad {
  key: string;
  name: string;
  emoji: string;
  color: string;
  play: (ctx: AudioContext, out: AudioNode, at: number) => number;
}

export interface Levels {
  /** 0–1, loudness of what is playing. */
  level: number;
  /** 16 bands, low to high, 0–1. */
  bands: Float32Array;
  /** Whether real audio is driving the levels. */
  live: boolean;
}

function noiseBuffer(ctx: AudioContext, seconds: number): AudioBuffer {
  const buf = ctx.createBuffer(1, Math.ceil(ctx.sampleRate * seconds), ctx.sampleRate);
  const data = buf.getChannelData(0);
  for (let i = 0; i < data.length; i++) data[i] = Math.random() * 2 - 1;
  return buf;
}

function env(g: GainNode, at: number, attack: number, peak: number, release: number) {
  g.gain.setValueAtTime(0.0001, at);
  g.gain.exponentialRampToValueAtTime(peak, at + attack);
  g.gain.exponentialRampToValueAtTime(0.0001, at + attack + release);
}

export const pads: Pad[] = [
  {
    key: '1',
    name: 'Airhorn',
    emoji: '📯',
    color: '#d98a3a',
    play(ctx, out, at) {
      const lp = ctx.createBiquadFilter();
      lp.type = 'lowpass';
      lp.frequency.value = 2600;
      lp.connect(out);
      const blasts = [0, 0.22, 0.44];
      for (const [i, t] of blasts.entries()) {
        const g = ctx.createGain();
        g.connect(lp);
        const len = i === 2 ? 0.75 : 0.16;
        g.gain.setValueAtTime(0.0001, at + t);
        g.gain.exponentialRampToValueAtTime(0.16, at + t + 0.02);
        g.gain.setValueAtTime(0.16, at + t + len - 0.04);
        g.gain.exponentialRampToValueAtTime(0.0001, at + t + len);
        for (const f of [466, 470.5, 932, 699]) {
          const o = ctx.createOscillator();
          o.type = 'sawtooth';
          o.frequency.setValueAtTime(f * 0.97, at + t);
          o.frequency.linearRampToValueAtTime(f, at + t + 0.05);
          o.connect(g);
          o.start(at + t);
          o.stop(at + t + len + 0.05);
        }
      }
      return 1.3;
    },
  },
  {
    key: '2',
    name: 'Rimshot',
    emoji: '🥁',
    color: '#c9a93a',
    play(ctx, out, at) {
      const hits = [0, 0.16, 0.42];
      for (const [i, t] of hits.entries()) {
        const n = ctx.createBufferSource();
        n.buffer = noiseBuffer(ctx, 0.3);
        const bp = ctx.createBiquadFilter();
        bp.type = 'bandpass';
        bp.frequency.value = i === 2 ? 5200 : 1900;
        bp.Q.value = i === 2 ? 0.7 : 3;
        const g = ctx.createGain();
        env(g, at + t, 0.002, i === 2 ? 0.55 : 0.4, i === 2 ? 0.35 : 0.09);
        n.connect(bp).connect(g).connect(out);
        n.start(at + t);
        const o = ctx.createOscillator();
        o.frequency.setValueAtTime(i === 2 ? 180 : 330, at + t);
        o.frequency.exponentialRampToValueAtTime(60, at + t + 0.12);
        const og = ctx.createGain();
        env(og, at + t, 0.002, 0.5, 0.14);
        o.connect(og).connect(out);
        o.start(at + t);
        o.stop(at + t + 0.2);
      }
      return 0.9;
    },
  },
  {
    key: '3',
    name: 'Chime',
    emoji: '🔔',
    color: '#3aa6a0',
    play(ctx, out, at) {
      for (const [i, f] of [1046.5, 1318.5, 1568].entries()) {
        const t = at + i * 0.12;
        for (const [ratio, amp] of [
          [1, 0.18],
          [2.76, 0.06],
          [5.4, 0.025],
        ]) {
          const o = ctx.createOscillator();
          o.frequency.value = f * ratio;
          const g = ctx.createGain();
          env(g, t, 0.004, amp, 1.6 / ratio);
          o.connect(g).connect(out);
          o.start(t);
          o.stop(t + 2);
        }
      }
      return 2;
    },
  },
  {
    key: '4',
    name: 'Bass drop',
    emoji: '💥',
    color: '#8a6fd1',
    play(ctx, out, at) {
      const o = ctx.createOscillator();
      o.type = 'sine';
      o.frequency.setValueAtTime(220, at);
      o.frequency.exponentialRampToValueAtTime(38, at + 1.1);
      const shaper = ctx.createWaveShaper();
      const curve = new Float32Array(256);
      for (let i = 0; i < 256; i++) {
        const x = (i / 128) - 1;
        curve[i] = Math.tanh(x * 3);
      }
      shaper.curve = curve;
      const g = ctx.createGain();
      env(g, at, 0.01, 0.55, 1.4);
      o.connect(shaper).connect(g).connect(out);
      o.start(at);
      o.stop(at + 1.6);
      return 1.6;
    },
  },
  {
    key: '5',
    name: 'Applause',
    emoji: '👏',
    color: '#5aa84f',
    play(ctx, out, at) {
      const buf = noiseBuffer(ctx, 0.05);
      for (let i = 0; i < 70; i++) {
        const t = at + Math.random() * 1.8 * Math.sqrt(Math.random());
        const n = ctx.createBufferSource();
        n.buffer = buf;
        const bp = ctx.createBiquadFilter();
        bp.type = 'bandpass';
        bp.frequency.value = 900 + Math.random() * 2400;
        bp.Q.value = 1.4;
        const g = ctx.createGain();
        env(g, t, 0.001, 0.18 + Math.random() * 0.25, 0.04);
        n.connect(bp).connect(g).connect(out);
        n.start(t);
      }
      return 2.1;
    },
  },
  {
    key: '6',
    name: 'Ta-da',
    emoji: '🎉',
    color: '#e84a3c',
    play(ctx, out, at) {
      const notes = [523.25, 659.25, 783.99, 1046.5];
      notes.forEach((f, i) => {
        const t = at + i * 0.09;
        const last = i === notes.length - 1;
        for (const detune of [-6, 6]) {
          const o = ctx.createOscillator();
          o.type = 'triangle';
          o.frequency.value = f;
          o.detune.value = detune;
          const g = ctx.createGain();
          env(g, t, 0.01, 0.09, last ? 1.2 : 0.25);
          o.connect(g).connect(out);
          o.start(t);
          o.stop(t + (last ? 1.4 : 0.4));
        }
      });
      return 1.6;
    },
  },
];

class Engine {
  ctx: AudioContext | null = null;
  private analyser: AnalyserNode | null = null;
  private master: GainNode | null = null;
  private mic: MediaStream | null = null;
  private freq = new Uint8Array(0);
  private wave = new Float32Array(0);
  private bands = new Float32Array(16);
  private busyUntil = 0;

  private ensure(): AudioContext {
    if (this.ctx) return this.ctx;
    const ctx = new AudioContext({ latencyHint: 'interactive' });
    const analyser = ctx.createAnalyser();
    analyser.fftSize = 2048;
    analyser.smoothingTimeConstant = 0.78;
    const master = ctx.createGain();
    master.gain.value = 0.8;
    master.connect(ctx.destination);
    master.connect(analyser);
    // The analyser hears the pads and the mic but is muted, so the mic never reaches the
    // speakers; the silent path keeps it processing in every browser.
    const silent = ctx.createGain();
    silent.gain.value = 0;
    analyser.connect(silent).connect(ctx.destination);
    this.ctx = ctx;
    this.analyser = analyser;
    this.master = master;
    this.freq = new Uint8Array(analyser.frequencyBinCount);
    this.wave = new Float32Array(analyser.fftSize);
    return ctx;
  }

  /** Plays a pad and tells the page (for meters and the visualizer's burst). */
  play(pad: Pad) {
    const ctx = this.ensure();
    void ctx.resume();
    const at = ctx.currentTime + 0.01;
    const length = pad.play(ctx, this.master!, at);
    this.busyUntil = Math.max(this.busyUntil, performance.now() + length * 1000);
    window.dispatchEvent(new CustomEvent('mico:pad', { detail: { pad, length } }));
  }

  get micOn() {
    return this.mic !== null;
  }

  /** Feeds the visitor's microphone to the analyser only (never to the speakers). */
  async toggleMic(): Promise<boolean> {
    if (this.mic) {
      for (const t of this.mic.getTracks()) t.stop();
      this.mic = null;
      window.dispatchEvent(new CustomEvent('mico:mic', { detail: { on: false } }));
      return false;
    }
    const ctx = this.ensure();
    await ctx.resume();
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: { echoCancellation: true, noiseSuppression: false, autoGainControl: true },
    });
    const source = ctx.createMediaStreamSource(stream);
    source.connect(this.analyser!);
    stream.getTracks()[0]?.addEventListener('ended', () => {
      source.disconnect();
      this.mic = null;
    });
    this.mic = stream;
    window.dispatchEvent(new CustomEvent('mico:mic', { detail: { on: true } }));
    return true;
  }

  /** What is playing now; null before any sound was made. */
  read(): Levels | null {
    const analyser = this.analyser;
    if (!analyser || (!this.mic && performance.now() > this.busyUntil + 1500)) return null;
    analyser.getByteFrequencyData(this.freq);
    analyser.getFloatTimeDomainData(this.wave);
    let sum = 0;
    for (const s of this.wave) sum += s * s;
    const rms = Math.sqrt(sum / this.wave.length);
    // 16 log-spaced bands from ~60 Hz to ~12 kHz
    const nyquist = this.ctx!.sampleRate / 2;
    const bins = this.freq.length;
    for (let b = 0; b < 16; b++) {
      const lo = 60 * Math.pow(200, b / 16);
      const hi = 60 * Math.pow(200, (b + 1) / 16);
      const i0 = Math.max(1, Math.floor((lo / nyquist) * bins));
      const i1 = Math.max(i0 + 1, Math.ceil((hi / nyquist) * bins));
      let m = 0;
      for (let i = i0; i < i1 && i < bins; i++) m = Math.max(m, this.freq[i]!);
      this.bands[b] = m / 255;
    }
    return { level: Math.min(1, rms * 3.2), bands: this.bands, live: true };
  }
}

export const engine = new Engine();

/** Slow, breathing levels for when nothing plays, so the page is never still. */
export function idleLevels(t: number, out: Float32Array): number {
  for (let i = 0; i < out.length; i++) {
    out[i] =
      0.16 +
      0.11 * Math.sin(t * 0.55 + i * 0.7) * Math.sin(t * 0.23 + i * 0.31) +
      0.06 * Math.sin(t * 1.3 + i * 1.9);
  }
  return 0.14 + 0.06 * Math.sin(t * 0.4) * Math.sin(t * 0.17 + 1);
}
