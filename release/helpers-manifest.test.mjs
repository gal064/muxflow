import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { gunzipSync } from 'node:zlib';
import { publishHelpers, targets } from './helpers-manifest.mjs';

function withHelpers(run) {
  const root = mkdtempSync(join(tmpdir(), 'muxflow-helpers-'));
  try {
    const helpers = Object.fromEntries(targets.map((target) => {
      writeFileSync(join(root, target), `helper for ${target}`);
      return [target, join(root, target)];
    }));
    run(root, helpers);
  } finally { rmSync(root, { recursive: true, force: true }); }
}

test('each helper is published gzipped with the digest and size of its bytes', () => withHelpers((root, helpers) => {
  publishHelpers({ out: root, tag: 'v1.2.3-rc.1', version: '1.2.3', protocolMajor: 5, helpers });
  const manifest = JSON.parse(readFileSync(join(root, 'helpers.json'), 'utf8'));
  assert.deepEqual(
    { schema: manifest.schema, tag: manifest.tag, version: manifest.version, protocolMajor: manifest.protocolMajor },
    { schema: 1, tag: 'v1.2.3-rc.1', version: '1.2.3', protocolMajor: 5 });
  assert.deepEqual(Object.keys(manifest.helpers).sort(), targets);
  for (const target of targets) {
    const entry = manifest.helpers[target];
    const bytes = gunzipSync(readFileSync(join(root, entry.asset)));
    assert.equal(entry.asset, `muxflow-host-1.2.3-${target}.gz`);
    assert.equal(bytes.toString(), `helper for ${target}`);
    assert.equal(entry.sha256, createHash('sha256').update(bytes).digest('hex'));
    assert.equal(entry.size, bytes.length);
  }
}));

// The desktop's reader parses the same file (helper_release.rs), so the two
// sides cannot drift apart unnoticed.
test('the manifest matches the fixture the desktop reads', () => withHelpers((root, helpers) => {
  publishHelpers({ out: root, tag: 'v1.2.3-rc.1', version: '1.2.3', protocolMajor: 5, helpers });
  const fixture = join(dirname(fileURLToPath(import.meta.url)), 'helpers-manifest.fixture.json');
  assert.equal(readFileSync(join(root, 'helpers.json'), 'utf8'), readFileSync(fixture, 'utf8'));
}));

test('a release missing a target or with an unknown one is refused', () => withHelpers((root, helpers) => {
  const { 'macos-aarch64': _, ...missing } = helpers;
  assert.throws(() => publishHelpers({ out: root, tag: 'v1', version: '1', protocolMajor: 5, helpers: missing }), /exactly/);
  assert.throws(() => publishHelpers({ out: root, tag: 'v1', version: '1', protocolMajor: 5, helpers: { ...helpers, 'windows-x86_64': helpers['linux-x86_64'] } }), /exactly/);
  assert.throws(() => publishHelpers({ out: root, tag: 'v1', version: '1', protocolMajor: Number('x'), helpers }), /protocol major/);
}));
