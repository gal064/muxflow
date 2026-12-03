// Publishes the remote helpers beside a release's packages: each target's
// helper gzipped, and helpers.json naming each one's file, SHA-256 and size.
// A desktop downloads from its own release the helper for a host whose OS or
// architecture differs from its own (crates/desktop-core/src/connection/helper_release.rs).
//
//   node release/helpers-manifest.mjs OUT_DIR TAG VERSION PROTOCOL_MAJOR TARGET=HELPER...
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';

// Every target a desktop may install onto. A release missing one would leave
// those hosts without a helper, so all are required.
export const targets = ['linux-aarch64', 'linux-x86_64', 'macos-aarch64'];

export function publishHelpers({ out, tag, version, protocolMajor, helpers }) {
  const given = Object.keys(helpers).sort();
  if (given.join() !== targets.join()) {
    throw new Error(`helpers must be exactly ${targets.join(', ')}; got ${given.join(', ') || 'none'}`);
  }
  if (!Number.isInteger(protocolMajor) || protocolMajor < 0) throw new Error(`invalid protocol major: ${protocolMajor}`);
  mkdirSync(out, { recursive: true });
  const manifest = { schema: 1, tag, version, protocolMajor, helpers: {} };
  for (const target of targets) {
    const bytes = readFileSync(helpers[target]);
    const asset = `muxflow-host-${version}-${target}.gz`;
    writeFileSync(join(out, asset), gzipSync(bytes, { level: 9 }));
    manifest.helpers[target] = { asset, sha256: createHash('sha256').update(bytes).digest('hex'), size: bytes.length };
  }
  writeFileSync(join(out, 'helpers.json'), `${JSON.stringify(manifest, null, 2)}\n`);
  return manifest;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [out, tag, version, protocolMajor, ...pairs] = process.argv.slice(2);
  try {
    if (!out || !tag || !version || !protocolMajor) throw new Error('usage: helpers-manifest.mjs OUT_DIR TAG VERSION PROTOCOL_MAJOR TARGET=HELPER...');
    const helpers = Object.fromEntries(pairs.map((pair) => {
      const at = pair.indexOf('=');
      if (at < 1) throw new Error(`expected TARGET=HELPER, got ${pair}`);
      return [pair.slice(0, at), pair.slice(at + 1)];
    }));
    publishHelpers({ out, tag, version, protocolMajor: Number(protocolMajor), helpers });
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
