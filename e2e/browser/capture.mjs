// Captures "Mico Mic" in a real browser the way Google Meet / Discord web do, and reports
// what the page actually receives. Driven by crates/mico-daemon/tests/browser.rs, which sets up
// a private sound server and talks to this script over stdin/stdout (one JSON object per line).
//
// Environment:
//   MICO_BROWSER   chromium channel ("chrome" = installed Google Chrome) or "firefox"
//   MICO_HEADLESS  "0" to show the window (default headless)
//   MICO_LABEL     device label to select (default "Mico Mic")
//
// Protocol (stdout): {"event":"devices",...} {"event":"measure",...} {"event":"ready_for_clip"}
// Protocol (stdin):  "go" after the clip was triggered.

import http from 'node:http';
import readline from 'node:readline';
import { chromium, firefox } from 'playwright';

const label = process.env.MICO_LABEL || 'Mico Mic';
const which = process.env.MICO_BROWSER || 'chrome';
const headless = process.env.MICO_HEADLESS !== '0';

const out = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const rl = readline.createInterface({ input: process.stdin });
const lines = rl[Symbol.asyncIterator]();
const waitLine = async () => (await lines.next()).value;

const PAGE = `<!doctype html><meta charset=utf-8><title>mico capture</title>
<script>
function goertzel(x, f, rate) {
  const w = 2 * Math.PI * f / rate, c = 2 * Math.cos(w);
  let s1 = 0, s2 = 0;
  for (let i = 0; i < x.length; i++) { const s0 = x[i] + c * s1 - s2; s2 = s1; s1 = s0; }
  const p = s1 * s1 + s2 * s2 - c * s1 * s2;
  return 20 * Math.log10(Math.max(2 * Math.sqrt(Math.max(p, 0)) / x.length, 1e-9));
}
function rmsDb(x) {
  let s = 0; for (const v of x) s += v * v;
  return 10 * Math.log10(Math.max(s / Math.max(x.length, 1), 1e-18));
}
async function record(stream, seconds) {
  const ctx = new AudioContext({ sampleRate: 48000 });
  const src = ctx.createMediaStreamSource(stream);
  const proc = ctx.createScriptProcessor(4096, 1, 1);
  const chunks = [];
  proc.onaudioprocess = (e) => chunks.push(new Float32Array(e.inputBuffer.getChannelData(0)));
  src.connect(proc); proc.connect(ctx.destination);
  await new Promise(r => setTimeout(r, seconds * 1000));
  proc.disconnect(); src.disconnect();
  const n = chunks.reduce((a, c) => a + c.length, 0);
  const x = new Float32Array(n); let o = 0; for (const c of chunks) { x.set(c, o); o += c.length; }
  const rate = ctx.sampleRate; await ctx.close();
  return { x, rate };
}
async function analyse(stream, seconds, freqs) {
  const { x, rate } = await record(stream, seconds);
  // skip the first 300 ms (device start-up)
  const body = x.subarray(Math.min(x.length, Math.floor(rate * 0.3)));
  const tones = {}; for (const f of freqs) tones[f] = goertzel(body, f, rate);
  return { samples: body.length, rate, rms_db: rmsDb(body), tones };
}
async function devices() {
  const tmp = await navigator.mediaDevices.getUserMedia({ audio: true });   // unlocks labels
  tmp.getTracks().forEach(t => t.stop());
  return (await navigator.mediaDevices.enumerateDevices()).filter(d => d.kind === 'audioinput')
    .map(d => ({ label: d.label, id: d.deviceId }));
}
async function open(label, processing) {
  const d = (await devices()).find(d => d.label === label || d.label.startsWith(label));
  if (!d) throw new Error('device not found: ' + label);
  return navigator.mediaDevices.getUserMedia({ audio: {
    deviceId: { exact: d.id }, echoCancellation: processing, noiseSuppression: processing, autoGainControl: processing } });
}
// Meet-like path: send the mic over WebRTC (Opus) and analyse what the remote side receives.
async function viaWebRtc(stream, seconds, freqs) {
  const a = new RTCPeerConnection(), b = new RTCPeerConnection();
  a.onicecandidate = e => e.candidate && b.addIceCandidate(e.candidate);
  b.onicecandidate = e => e.candidate && a.addIceCandidate(e.candidate);
  const remote = new Promise(r => b.ontrack = e => r(e.streams[0] || new MediaStream([e.track])));
  stream.getTracks().forEach(t => a.addTrack(t, stream));
  await a.setLocalDescription(await a.createOffer()); await b.setRemoteDescription(a.localDescription);
  await b.setLocalDescription(await b.createAnswer()); await a.setRemoteDescription(b.localDescription);
  const rs = await remote;
  // Chrome only pulls remote WebRTC audio through WebAudio while a media element plays it.
  const el = new Audio(); el.muted = true; el.srcObject = rs; await el.play().catch(() => {});
  await new Promise(r => setTimeout(r, 700));
  const res = await analyse(rs, seconds, freqs);
  a.close(); b.close();
  return res;
}
</script>`;

const server = http.createServer((_, res) => { res.setHeader('content-type', 'text/html'); res.end(PAGE); });
await new Promise(r => server.listen(0, '127.0.0.1', r));
const url = `http://127.0.0.1:${server.address().port}/`;

let browser;
try {
  if (which === 'firefox') {
    browser = await firefox.launch({ headless, firefoxUserPrefs: {
      'media.navigator.permission.disabled': true, 'media.navigator.streams.fake': false,
      'media.cubeb.backend': 'pulse', 'media.autoplay.default': 0 } });
  } else {
    browser = await chromium.launch({ channel: which === 'chromium' ? undefined : which, headless,
      ignoreDefaultArgs: process.env.MICO_PLAYBACK ? ['--mute-audio'] : [], args: [
      '--use-fake-ui-for-media-stream', '--autoplay-policy=no-user-gesture-required',
      '--disable-features=WebRtcAllowInputVolumeAdjustment'] });
  }
  const context = await browser.newContext();
  if (which !== 'firefox') await context.grantPermissions(['microphone'], { origin: url });
  const page = await context.newPage();
  page.on('console', m => process.stderr.write('[page] ' + m.text() + '\n'));
  await page.goto(url);

  if (process.env.MICO_PLAYBACK) {
    await page.evaluate(async () => {
      const context = new AudioContext({ sampleRate: 48000 });
      const oscillator = context.createOscillator();
      const gain = context.createGain();
      oscillator.frequency.value = 1700;
      gain.gain.value = 0.2;
      oscillator.connect(gain).connect(context.destination);
      oscillator.start();
      await context.resume();
      window.playbackContext = context;
    });
    out({ event: 'playing' });
    await waitLine();
  } else {
    const devs = await page.evaluate(() => devices());
    out({ event: 'devices', browser: which, version: browser.version(), devices: devs.map(d => d.label) });

    const freqs = [1000, 3000];
    let raw = await page.evaluate(async ([l, f]) => { window.s = await open(l, false); return analyse(window.s, 1.5, f); }, [label, freqs]);
    // Mico opens the real mic when the browser starts recording; on a loaded machine that can
    // take longer than one window. Digital silence means "not yet", so measure again.
    for (let i = 0; i < 3 && raw.rms_db <= -150; i++) {
      raw = await page.evaluate(([f]) => analyse(window.s, 1.5, f), [freqs]);
    }
    out({ event: 'measure', phase: 'mic', ...raw });

    out({ event: 'ready_for_clip' });
    await waitLine();
    const clip = await page.evaluate(([f]) => analyse(window.s, 1.2, f), [freqs]);
    out({ event: 'measure', phase: 'clip', ...clip });

    const proc = await page.evaluate(async ([l, f]) => {
      const s = await open(l, true); const r = await analyse(s, 1.5, f); s.getTracks().forEach(t => t.stop()); return r;
    }, [label, freqs]);
    out({ event: 'measure', phase: 'meet_processing', ...proc });

    const rtc = await page.evaluate(([f]) => viaWebRtc(window.s, 1.5, f), [freqs]);
    out({ event: 'measure', phase: 'webrtc', ...rtc });
  }
  out({ event: 'done' });
} catch (e) {
  out({ event: 'error', message: String(e && e.stack || e) });
  process.exitCode = 1;
} finally {
  if (browser) await browser.close();
  server.close();
  rl.close();
}
