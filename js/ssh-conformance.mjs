// SPDX-License-Identifier: MPL-2.0
// Test-only synchronous pipe host. Rust executes requests over its real SSH transport.
import { readSync, writeSync } from 'node:fs';
import { source } from './build.mjs';
const notify = value => writeSync(1, JSON.stringify(value) + '\n');
function request(value) {
  notify(value);
  let line = '';
  const byte = Buffer.alloc(1);
  while (readSync(0, byte, 0, 1, null) === 1 && byte[0] !== 10) line += byte.toString();
  const result = JSON.parse(line);
  if (result.error) throw new Error(result.error);
  return result.value;
}
const host = {
  execute: async (command, stdin, source, limit, seconds) => request({ op: 'execute', command, stdin, source, limit, seconds }),
  prepareRelease: async () => request({ op: 'release' }),
  releasePrepared: handle => request({ op: 'close', handle }),
  nonce: () => '1'.repeat(32),
  parseCoding: (output, fields) => request({ op: 'parseCoding', output, fields }),
  codingScript: (values, save) => request({ op: 'codingScript', values, save }),
  thirdPartyEvents: true,
};
// NBT_TEST_CODING_WRITES=1: the coding write path, off as built (coding.js `CODING_WRITES`).
let text = source();
if (process.env.NBT_TEST_CODING_WRITES === '1') {
  const on = text.replace('const CODING_WRITES = false;', 'const CODING_WRITES = true;');
  if (on === text) throw new Error('coding.js no longer has its CODING_WRITES switch');
  text = on;
}
const program = new Function(text)();
const actions = program.create(host, event => notify({ op: 'event', event }));
const operation = process.argv[2];
const argument = process.argv[3] ?? null;
if (operation === 'connected') await actions.connected(argument ?? undefined);
else if (operation === 'install' || operation === 'update') await actions[operation](argument);
else await actions.tool(operation, argument);
notify({ op: 'done' });
