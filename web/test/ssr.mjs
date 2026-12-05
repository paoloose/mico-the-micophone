import assert from 'node:assert/strict';
import { once } from 'node:events';
import { spawn } from 'node:child_process';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import test from 'node:test';

test('the production server renders the SQLite catalog and filters it', { timeout: 10000 }, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), 'mico-web-'));
  const probe = createServer().listen(0, '127.0.0.1');
  await once(probe, 'listening');
  const { port } = probe.address();
  await new Promise((resolve, reject) => probe.close((err) => err ? reject(err) : resolve()));
  const server = spawn(process.execPath, ['dist/server/entry.mjs'], {
    env: {
      ...process.env,
      HOST: '127.0.0.1',
      PORT: String(port),
      MICO_DATABASE_URL: pathToFileURL(join(directory, 'picks.sqlite')).href,
    },
  });
  const exited = once(server, 'exit');
  t.after(async () => {
    server.kill();
    await exited;
    await rm(directory, { recursive: true, force: true });
  });
  let log = '';
  server.stderr.on('data', (entry) => { log += entry; });
  const listening = new Promise((resolve) => {
    server.stdout.on('data', (entry) => {
      log += entry;
      if (log.includes('Server listening')) resolve();
    });
  });
  await Promise.race([
    listening,
    exited.then(() => { throw new Error(log); }),
  ]);
  const base = `http://127.0.0.1:${port}`;
  const manifest = await fetch(`${base}/api/manifest.json`);
  assert.equal(manifest.status, 200, log);
  const expected = JSON.parse(await readFile('.generated/picks-v1.json', 'utf8'));
  assert.deepEqual(await manifest.json(), expected);
  const filtered = await fetch(`${base}/?q=rnnoise&format=LV2`);
  assert.equal(filtered.status, 200, log);
  const html = await filtered.text();
  assert.match(html, /<h3>RNNoise \(LV2\)<\/h3>/);
  assert.doesNotMatch(html, /<h3>(?:RNNoise \(LADSPA\)|Compressor Mono)<\/h3>/);
  const injection = encodeURIComponent('" autofocus onfocus="alert(1)');
  const absent = await fetch(`${base}/?q=${injection}`);
  const empty = await absent.text();
  assert.match(empty, /No effects match your search/);
  assert.doesNotMatch(empty, /value=""\s+autofocus\b/);
});
