// SPDX-License-Identifier: MPL-2.0
import { readFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';
const root = dirname(fileURLToPath(import.meta.url));
export function source() {
  return "'use strict';\n" + ['common', 'coding', 'third_party', 'install', 'tools', 'collect', 'index']
    .map(name => readFileSync(resolve(root, name + '.js'), 'utf8')).join('\n');
}
if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const target = resolve(process.argv[2] || 'dist/installer-core.js');
  mkdirSync(dirname(target), { recursive: true });
  writeFileSync(target, source());
}
