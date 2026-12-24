// SPDX-License-Identifier: MPL-2.0
import test from 'node:test';
import assert from 'node:assert/strict';
import { source } from './build.mjs';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
// The core as built, or with its coding write switch on: the write path stays tested for when a
// car proves it (coding.js `CODING_WRITES`).
function core(codingWrites) {
  const text = source();
  if (!codingWrites) return text;
  const on = text.replace('const CODING_WRITES = false;', 'const CODING_WRITES = true;');
  assert.notEqual(on, text, 'coding.js no longer has its CODING_WRITES switch');
  return on;
}
function fixture(answer = () => 'OK\n', thirdPartyEvents = true, codingWrites = false) {
  const events = [], calls = [];
  const host = {
    async execute(command, stdin, source, limit, seconds) {
      calls.push({ command, stdin, source, limit, seconds });
      const output = answer(command, stdin, source);
      if (output instanceof Error) throw output;
      // A string is standard output with exit 0; an object, the whole result.
      return { stdout: '', stderr: '', exit: 0, signal: null, truncated: false,
        ...(typeof output === 'string' ? { stdout: output } : output) };
    },
    release: undefined,
    async prepareRelease() { return { size: 5400000, launcherSize: 200000, keySize: 625,
      handle: 1, compatibility: 'nbt-evo-dev', sha256: 'a'.repeat(64), ...(host.release ? { platform: host.release } : {}) }; },
    releasePrepared() { calls.push({ closed: true }); },
    nonce: () => '1'.repeat(32),
    parseCoding(output, fields) {
      return fields.map(functionName => {
        const line = output.split('\n').find(l => l.startsWith('setc ' + functionName + '='));
        if (!line) throw new Error('coding');
        return { function: functionName, target: functionName, value: line.split('=')[1] };
      });
    },
    codingScript(values, save) { return values.map(v => `setc ${v.target}=${v.value}\n`).join('') + (save ? 'store\ngetlast\nexit\n' : ''); },
    async saveLog(kind, text) { return { type: 'log', kind, uri: 'file://log', size: text.length }; },
    testApp: () => null,
    thirdPartyEvents,
    disconnect() { calls.push({ disconnected: true }); },
  };
  const program = new Function(core(codingWrites))();
  assert.equal(program.host, 1);
  return { host, events, calls, program, actions: program.create(host, e => events.push(e)) };
}
const installAnswer = command => command.includes('mkdir /var/opt/nbt-manager-stage-') ? 'CREATED\n'
  : command.includes('cat > /var/opt/nbt-manager-stage-') ? 'READY\n'
  : command.startsWith('rm -rf /var/opt/nbt-manager-stage-') ? ''
  : command.includes('mkdir /tmp/') ? 'CREATED\n'
  : command.includes('cat > /tmp/') ? 'READY\n'
  : command.includes('--bootstrap-manager') ? 'INSTALLED\n' : command.startsWith('rm -rf /tmp/') ? '' : 'OK\n';
test('install streams native components and always cleans up', async () => {
  const f = fixture(installAnswer);
  await f.actions.install('file://release');
  assert.equal(f.calls.find(c => c.source === 'keyRelease').stdin, '');
  assert.equal(f.calls.filter(c => c.source === 'launcher').length, 1);
  assert(f.calls.some(c => c.command?.startsWith('rm -rf /tmp/nbt-manager-')));
  assert(f.calls.some(c => c.command?.startsWith('mount -ur')));
  assert(f.events.some(e => e.type === 'restartNeeded'));
  assert.deepEqual(f.events.at(-1), { type: 'installFinished', ok: true });
});
test('failed bootstrap still cleans only its staging folder and remounts read-only', async () => {
  const f = fixture(c => c.includes('--bootstrap-manager') ? 'WRONG\n' : installAnswer(c));
  await f.actions.install(null);
  assert.equal(f.events.at(-1).ok, false);
  assert(f.calls.some(c => c.command?.startsWith('rm -rf /tmp/')));
  assert(f.calls.some(c => c.command?.startsWith('mount -ur')));
  assert(!f.events.some(e => e.type === 'restartNeeded'));
});
test('a failed launcher upload removes the folder it already created', async () => {
  const f = fixture((c, input, source) => source === 'launcher' ? new Error('transport') : installAnswer(c));
  await f.actions.install(null);
  assert.equal(f.events.at(-1).ok, false);
  assert(f.calls.some(c => c.command?.startsWith('rm -rf /tmp/')), 'owned folder must be cleaned');
  assert(f.calls.some(c => c.command?.startsWith('mount -ur')));
});
test('failed mkdir never removes an unowned staging folder', async () => {
  const f = fixture(c => c.includes('mkdir /tmp/') ? 'WRONG\n' : 'OK\n');
  await f.actions.install(null);
  assert(!f.calls.some(c => c.command?.startsWith('rm -rf /tmp/')));
  assert(f.calls.some(c => c.command?.startsWith('mount -ur')));
});
test('staged update stays successful if refresh is unavailable', async () => {
  const f = fixture(c => c.includes('--stage-update') ? 'PENDING\n'
    : c.includes('--refresh-setup') ? 'WRONG\n' : installAnswer(c));
  await f.actions.update(null);
  assert.equal(f.events.at(-1).ok, true);
  assert(f.calls.some(c => c.source === 'release'));
  assert(!f.calls.some(c => c.command?.includes('manager/nbt-manager-launcher --stage')));
});
const fields = ['REMOTE_HMI', 'A4A', 'A4A_REMOTE_APPS'];
const coding = value => fields.map(f => `setc ${f}=${value}\n`).join('');
test('coding writes are off: Code for apps and Restore coding run nothing on the head unit', async () => {
  for (const tool of ['codeForApps', 'restoreCoding']) {
    const f = fixture((c, input) => input.startsWith('dumpc') ? coding('NICHT_AKTIV') : 'SAVED\n');
    await f.actions.tool(tool, null);
    assert.equal(f.calls.length, 0, tool);
    assert.equal(f.events.at(-1).type, 'toolFinished');
    assert.equal(f.events.at(-1).ok, false);
    assert(f.events.some(e => e.type === 'message' && /is off: .*Nothing changed/.test(e.text)), tool);
    assert(!f.events.some(e => e.type === 'restartNeeded'));
  }
});
test('connected reads the coding only, and asks to check it after an earlier Code for apps', async () => {
  const f = fixture(c => c.includes('sysetshellevo')
    ? 'NBT_CODING_BACKUP\n' + coding('NICHT_AKTIV') : '===END\n');
  await f.actions.connected();
  assert.deepEqual(f.events.find(e => e.type === 'coding'),
    { type: 'coding', known: true, coded: false, codable: false, restorable: false, changed: true, dismissible: true });
  const notes = f.events.filter(e => e.type === 'message').map(e => e.text);
  assert(notes.some(t => t.startsWith('Code for apps changed this head unit') && t.includes('BimmerCode')), notes.join('\n'));
  assert(notes.some(t => t.includes('not coded for apps') && t.includes('BimmerCode (expert mode) or E-Sys')), notes.join('\n'));
  assert(!f.calls.some(c => c.stdin?.includes('setc') || c.stdin?.includes('store')));
  // The same head unit with the write switch on offers both tools.
  const on = fixture(c => c.includes('sysetshellevo') ? 'NBT_CODING_BACKUP\n' + coding('NICHT_AKTIV') : '===END\n', true, true);
  await on.actions.connected();
  assert.deepEqual(on.events.find(e => e.type === 'coding'),
    { type: 'coding', known: true, coded: false, codable: true, restorable: true, changed: true, dismissible: true });
  // No backup: no note, nothing to dismiss.
  const clean = fixture(c => c.includes('sysetshellevo') ? coding('AKTIV') : '===END\n');
  await clean.actions.connected();
  assert.deepEqual(clean.events.find(e => e.type === 'coding'),
    { type: 'coding', known: true, coded: true, codable: false, restorable: false, changed: false, dismissible: false });
});
const DROP = 'rm -rf /var/opt/nbt-manager-coding; test ! -e /var/opt/nbt-manager-coding && echo OK';
test('Coding checked removes only the installer\'s backup, with coding writes off, and reads the coding again', async () => {
  let dropped = false;
  const f = fixture(c => {
    if (c === DROP) { dropped = true; return 'OK\n'; }
    if (c.includes('sysetshellevo')) return (dropped ? '' : 'NBT_CODING_BACKUP\n') + coding('NICHT_AKTIV');
    return 'WRONG\n';
  });
  await f.actions.tool('codingChecked', null);
  assert.deepEqual(f.events.at(-1), { type: 'toolFinished', ok: true, text: 'Completed.' });
  // The folder first, then one read of the coding: nothing else ran, nothing reached the coding shell
  // but `dumpc`.
  assert.equal(f.calls.length, 2);
  assert.equal(f.calls[0].command, DROP);
  assert.equal(f.calls[0].stdin, '');
  assert.equal(f.calls[1].stdin, fields.map(n => `dumpc ${n}\n`).join('') + 'exit\n');
  assert(!f.calls.some(c => /setc|store/.test(c.stdin)));
  assert.deepEqual(f.events.filter(e => e.type === 'coding'),
    [{ type: 'coding', known: true, coded: false, codable: false, restorable: false, changed: false, dismissible: false }]);
  assert(!f.events.some(e => e.type === 'restartNeeded'));
  // Code for apps and Restore coding stay refused.
  for (const tool of ['codeForApps', 'restoreCoding']) {
    await f.actions.tool(tool, null);
    assert.equal(f.events.at(-1).ok, false, tool);
  }
  assert.equal(f.calls.length, 2);
});
test('Coding checked fails when the backup stays', async () => {
  // The folder is not removed: the coding is not even read.
  const kept = fixture(c => c === DROP ? '' : 'NBT_CODING_BACKUP\n' + coding('AKTIV'));
  await kept.actions.tool('codingChecked', null);
  assert.equal(kept.events.at(-1).ok, false);
  assert.equal(kept.calls.length, 1);
  // Removed, but read back as still there.
  const back = fixture(c => c === DROP ? 'OK\n' : 'NBT_CODING_BACKUP\n' + coding('AKTIV'));
  await back.actions.tool('codingChecked', null);
  assert.equal(back.events.at(-1).ok, false);
  assert.equal(back.events.find(e => e.type === 'coding').changed, true);
});
test('Coding checked still succeeds when the coding cannot be read again', async () => {
  const f = fixture(c => c === DROP ? 'OK\n' : c.includes('sysetshellevo') ? new Error('transport') : 'WRONG\n');
  await f.actions.tool('codingChecked', null);
  assert.equal(f.events.at(-1).ok, true);
  assert.deepEqual(f.events.find(e => e.type === 'coding'),
    { type: 'coding', known: false, coded: false, codable: false, restorable: false, changed: false, dismissible: false });
});
test('coding data comes from JS, is backed up and read back', async () => {
  let wrote = false;
  const f = fixture((c, input) => {
    if (input.startsWith('dumpc')) return coding(wrote ? 'AKTIV' : 'NICHT_AKTIV');
    if (input.includes('store\n')) { wrote = true; return ''; }
    if (c.includes('test -f /var/opt/nbt-manager-coding/backup')) return coding('NICHT_AKTIV');
    if (c.includes('echo SAVED')) return 'SAVED\n';
    return 'OK\n';
  }, true, true);
  await f.actions.tool('codeForApps', null);
  assert.equal(f.events.at(-1).ok, true);
  assert.equal(f.calls.filter(c => c.stdin?.startsWith('dumpc')).length, 2);
  assert(f.calls.some(c => c.stdin === coding('NICHT_AKTIV')));
  assert(f.events.some(e => e.type === 'restartNeeded'));
});
test('unchanged read-back refuses success and retains backup', async () => {
  const f = fixture((c, input) => input.startsWith('dumpc') ? coding('NICHT_AKTIV') : c.includes('echo SAVED') ? 'SAVED\n' : c.includes('test -f /var/opt/nbt-manager-coding/backup') ? coding('NICHT_AKTIV') : '', true, true);
  await f.actions.tool('codeForApps', null);
  assert.equal(f.events.at(-1).ok, false);
  assert(!f.calls.some(c => c.command?.startsWith('rm -rf /var/opt/nbt-manager-coding')));
});
test('restore checks read-back before removing the backup', async () => {
  let wrote = false;
  const f = fixture((c, input) => {
    if (input.startsWith('dumpc')) return coding(wrote ? 'NICHT_AKTIV' : 'AKTIV');
    if (c.includes('cat /var/opt/nbt-manager-coding/backup')) return coding('NICHT_AKTIV');
    if (input.includes('store\n')) { wrote = true; return ''; }
    return 'OK\n';
  }, true, true);
  await f.actions.tool('restoreCoding', null);
  assert.equal(f.events.at(-1).ok, true);
  assert(f.calls.some(c => c.command?.startsWith('rm -rf /var/opt/nbt-manager-coding')));
});
test('unrecognized coding values are never written', async () => {
  const f = fixture(() => coding('UNKNOWN'), true, true);
  await f.actions.tool('codeForApps', null);
  assert.equal(f.events.at(-1).ok, false);
  assert.equal(f.calls.length, 1);
});
test('controller contents stay on stdin; invalid content starts nothing', async () => {
  const f = fixture();
  await f.actions.tool('writeConfig', 'not a config');
  assert.equal(f.calls.length, 0);
  await f.actions.tool('writeConfig', 'NBTCTL1\nfoo=bar\n');
  assert.equal(f.calls[0].stdin, 'NBTCTL1\nfoo=bar\n');
  assert(!f.calls[0].command.includes('foo=bar'));
});
test('collection continues past failed commands', async () => {
  const f = fixture(c => c === 'sloginfo' ? new Error('transport') : 'data');
  await f.actions.tool('collectAll', null);
  assert.equal(f.events.at(-1).ok, true);
  assert(f.calls.some(c => c.command === 'ls -l /dev/shmem'));
  assert(f.events.some(e => e.type === 'log' && e.kind === 'collection'));
});

test('corrupt retained coding backup prevents any write', async () => {
  const f = fixture((c, input) => input.startsWith('dumpc') ? coding('NICHT_AKTIV')
    : c.includes('echo SAVED') ? 'KEPT\n' : 'setc REMOTE_HMI=NICHT_AKTIV\n', true, true);
  await f.actions.tool('codeForApps', null);
  assert.equal(f.events.at(-1).ok, false);
  assert(!f.calls.some(c => c.stdin?.includes('store\n')), 'no coding write without a valid backup');
});
test('install and update tighten Plugins and /var/opt after remounting writable', async () => {
  for (const op of ['install', 'update']) {
    const f = fixture(c => c.includes('--stage-update') ? 'PENDING\n'
      : c.includes('--refresh-setup') ? 'REFRESHED plugin\n' : installAnswer(c));
    await f.actions[op]('file://release');
    const remountIdx = f.calls.findIndex(c => c.command?.startsWith('mount -uw'));
    const pluginsIdx = f.calls.findIndex(c => c.command?.includes('chmod 755 /opt/hmi/ID5/data/ro/Plugins'));
    const varOptIdx = f.calls.findIndex(c => c.command?.includes('chmod 755 /var/opt'));
    const uploadIdx = f.calls.findIndex(c => c.command?.includes('mkdir /tmp/'));
    assert(remountIdx >= 0 && pluginsIdx > remountIdx && varOptIdx > pluginsIdx && uploadIdx > varOptIdx, op);
  }
});
test('connected inspects coding and third-party plugins with conflicts and invalid names', async () => {
  const sample = [
    '===PLUGIN ro NbtAad',
    '===MANIFEST',
    '<plugin><pluginAppConnector><id>210</id></pluginAppConnector></plugin>',
    '===XML',
    '<pluginApps><pluginApp entryButtonFocusID="32752"/></pluginApps>',
    '===PLUGIN var Custom',
    '===MANIFEST',
    '<plugin><pluginAppConnector><id>220</id></pluginAppConnector></plugin>',
    '===XML',
    '<pluginApps><pluginApp entryButtonFocusID="32756"/></pluginApps>',
    '===PLUGIN ro Bad Name',
    '===SYMLINK',
    '===PLUGIN ro SignedStock',
    '===SIGNED',
    '===PLUGIN ro ActiveSeating',
    '===COMPANION opt_aa',
    '===COMPANION var_nbtapp',
    '===END',
    '',
  ].join('\n');
  const f = fixture(c => c.includes('sysetshellevo') ? coding('AKTIV')
    : c.includes('===PLUGIN') ? sample : 'OK\n');
  await f.actions.connected();
  const thirdParty = f.events.find(e => e.type === 'thirdParty');
  assert(thirdParty?.known);
  assert.equal(thirdParty.items.length, 4);
  assert.deepEqual(thirdParty.items[0].paths, ['/opt/hmi/ID5/data/ro/Plugins/NbtAad', '/opt/aa']);
  assert.equal(thirdParty.items[0].runtimeConflict, true);
  assert.equal(thirdParty.items[0].needsRemount, true);
  assert.equal(thirdParty.items[0].needsRestart, true);
  assert.equal(thirdParty.items[1].idConflict, true);
  assert.equal(thirdParty.items[1].needsRemount, false);
  assert.equal(thirdParty.items[2].removable, false);
  assert.deepEqual(thirdParty.items[2].paths, []);
  assert.equal(thirdParty.items[3].id, 'companion:nbtapp');
  assert.equal(thirdParty.items[3].stopAgent, true);

  const fOldHost = fixture(c => c.includes('sysetshellevo') ? coding('AKTIV')
    : c.includes('===PLUGIN') ? sample : 'OK\n', false);
  await fOldHost.actions.connected();
  assert(!fOldHost.events.some(e => e.type === 'thirdParty'));
  assert(!fOldHost.calls.some(c => c.command?.includes('===PLUGIN')));
});
test('removeThirdParty handles remount, slay nbtagent (never nbt-aad), restartNeeded, and input validation', async () => {
  let inspect = [
    '===PLUGIN ro NbtAad',
    '===MANIFEST',
    '<plugin><pluginAppConnector><id>210</id></pluginAppConnector></plugin>',
    '===COMPANION opt_aa',
    '===COMPANION var_nbtapp',
    '===END',
    '',
  ].join('\n');
  const f = fixture(c => {
    if (c.includes('===PLUGIN')) return inspect;
    if (c.includes('rm -rf')) {
      inspect = '===COMPANION var_nbtapp\n===END\n';
      return 'REMOVED\n';
    }
    return 'OK\n';
  });
  await f.actions.tool('removeThirdParty', 'plugin:ro:NbtAad');
  assert(f.calls.some(c => c.command?.startsWith('mount -uw')));
  assert(f.calls.some(c => c.command?.startsWith('mount -ur')));
  const rmAad = f.calls.find(c => c.command?.includes('rm -rf /opt/hmi/ID5/data/ro/Plugins/NbtAad /opt/aa'));
  assert(rmAad && !rmAad.command.includes('slay nbt-aad'));
  assert(f.events.some(e => e.type === 'restartNeeded'));
  assert.equal(f.events.at(-1).ok, true);

  const f2 = fixture(c => c.includes('===PLUGIN') ? '===COMPANION var_nbtapp\n===END\n'
    : c.includes('rm -rf') ? 'REMOVED\n' : 'OK\n');
  await f2.actions.tool('removeThirdParty', 'companion:nbtapp');
  assert(!f2.calls.some(c => c.command?.startsWith('mount -u')));
  const rmNbt = f2.calls.find(c => c.command?.includes('rm -rf /var/opt/nbtapp'));
  assert(rmNbt && rmNbt.command.includes('slay nbtagent') && !rmNbt.command.includes('nbt-aad'));
  assert(!f2.events.some(e => e.type === 'restartNeeded'));
  assert.equal(f2.events.at(-1).ok, true);

  const fBad = fixture();
  await fBad.actions.tool('removeThirdParty', '../bad');
  assert.equal(fBad.calls.length, 0);
  assert.equal(fBad.events.at(-1).ok, false);
});
test('cleanThirdParty removes multiple items in one pass with race-free nbtagent stop and strict validation', async () => {
  let inspect = [
    '===PLUGIN ro NbtAad',
    '===MANIFEST',
    '<plugin><pluginAppConnector><id>210</id></pluginAppConnector></plugin>',
    '===PLUGIN var NbtLauncher',
    '===PLUGIN var NbtApp',
    '===MANIFEST',
    '<plugin><pluginAppConnector><id>211</id></pluginAppConnector></plugin>',
    '===COMPANION opt_aa',
    '===COMPANION var_nbtapp',
    '===END',
    '',
  ].join('\n');
  const f = fixture(c => {
    if (c.includes('===PLUGIN')) return inspect;
    if (c.includes('rm -rf')) {
      inspect = '===END\n';
      return 'REMOVED\n';
    }
    return 'OK\n';
  });
  await f.actions.tool('cleanThirdParty', 'plugin:ro:NbtAad\nplugin:var:NbtLauncher\nplugin:var:NbtApp\nplugin:ro:NbtAad');
  assert.equal(f.calls.filter(c => c.command?.startsWith('mount -uw')).length, 1);
  assert.equal(f.calls.filter(c => c.command?.startsWith('mount -ur')).length, 1);
  const rmCmd = f.calls.find(c => c.command?.includes('rm -rf /var/opt/nbtapp/agent'));
  assert(rmCmd);
  assert(rmCmd.command.startsWith('(slay nbtagent) >/dev/null 2>&1; rm -rf /var/opt/nbtapp/agent; (slay nbtagent) >/dev/null 2>&1; '));
  assert(rmCmd.command.includes('rm -rf /opt/hmi/ID5/data/ro/Plugins/NbtAad /opt/aa /var/opt/hmi/data/ID5/Plugins/NbtLauncher /var/opt/hmi/data/ID5/Plugins/NbtApp /var/opt/nbtapp;'));
  assert(!rmCmd.command.includes('nbt-aad'));
  assert(f.events.some(e => e.type === 'restartNeeded'));
  assert.equal(f.events.at(-1).ok, true);

  for (const bad of ['', 'plugin:ro:NbtAad\n../bad', 'plugin:ro:ActiveSeating', Array(65).fill('companion:aa').join('\n')]) {
    const fReject = fixture();
    await fReject.actions.tool('cleanThirdParty', bad);
    assert.equal(fReject.calls.length, 0);
    assert.equal(fReject.events.at(-1).ok, false);
  }

  const fMissing = fixture(c => c.includes('===PLUGIN') ? '===COMPANION var_nbtapp\n===END\n' : 'OK\n');
  await fMissing.actions.tool('cleanThirdParty', 'companion:nbtapp\nplugin:ro:Missing');
  assert(!fMissing.calls.some(c => c.command?.includes('rm -rf')));
  assert.equal(fMissing.events.at(-1).ok, false);
});
test('new coding backup must read back the values found before writing', async () => {
  const f = fixture((c, input) => input.startsWith('dumpc') ? coding('NICHT_AKTIV')
    : c.includes('echo SAVED') ? 'SAVED\n' : coding('AKTIV'), true, true);
  await f.actions.tool('codeForApps', null);
  assert.equal(f.events.at(-1).ok, false);
  assert(!f.calls.some(c => c.stdin?.includes('store\n')));
});

// The units as core/src/unit.rs has them: platform, iDrive's folder, its other plugin folder, the
// partition remounted around a plugin write, its system's tools, the manager's data and files folders,
// the capture shim, the car screen's switch.
function rustUnits() {
  const text = readFileSync(new URL('../core/src/unit.rs', import.meta.url), 'utf8');
  const units = {}, systems = {};
  for (const [, name, body] of text.matchAll(/static (QNX|LINUX): System = System \{([\s\S]*?)\n\};/g)) {
    systems[name] = Object.fromEntries([...body.matchAll(/(\w+): "([^"]*)"/g)].map(m => [m[1], m[2]]));
  }
  for (const [, body] of text.matchAll(/pub static [A-Z0-9_]+: Profile = Profile \{([\s\S]*?)\n\};/g)) {
    const field = name => body.match(new RegExp(`\\b${name}: ([^,]+),`))[1].trim();
    const string = name => JSON.parse(field(name));
    const optional = name => { const value = field(name); return value === 'None' ? null : JSON.parse(value.match(/^Some\((.*)\)$/)[1]); };
    units[string('platform')] = { hmi: string('hmi_root'), otherPlugins: string('other_plugins'),
      partition: optional('partition'), data: optional('data'), files: string('files'), system: systems[field('system').slice(1)],
      capture: field('capture') === 'true', screenSwitch: field('screen_switch') === 'true', name: string('name') };
  }
  return units;
}
const X86 = 'qnx6.5-x86', ENTRYNAV2 = 'linux3.12-armv7hf';
const original = answer => command => command.includes('--plugin-status') ? 'loaded\n' : answer(command);
const bench = readFileSync(new URL('../core/src/bench.rs', import.meta.url), 'utf8');
// The removal run by this PC's shell on a copy of the unit's folders; `launcher` is the installed one's script.
// `late`: a folder that something writes again right after the first try.
async function removal(platform, launcher, late) {
  const f = fixture(c => c.includes('--plugin-status') ? 'loaded\n' : c.includes('sysetshellevo') ? coding('AKTIV') : c.includes('echo REMOVED') ? 'REMOVED\n' : 'OK\n');
  await f.actions.connected(platform);
  await f.actions.tool('removeAll', null);
  const unit = rustUnits()[platform], root = mkdtempSync(join(tmpdir(), 'nbt-removal-'));
  const moved = text => text.replace(/(?<![\w/.])\/(?=(?:var|opt|mnt)\/)/g, root + '/');
  const folders = [unit.hmi + '/Plugins/NbtManager', '/var/opt/nbt-manager/manager', unit.files, ...(unit.data ? [unit.data] : []),
    ...(unit.capture ? [unit.hmi + '/NbtCapture'] : [])].map(moved);
  try {
    for (const folder of folders) { mkdirSync(folder, { recursive: true }); writeFileSync(folder + '/file', ''); }
    writeFileSync(folders[1] + '/nbt-manager-launcher', '#!/bin/sh\n' + moved(launcher), { mode: 0o755 });
    const command = f.calls.map(c => c.command).find(c => c?.includes('echo REMOVED'));
    mkdirSync(root + '/bin');
    if (late) writeFileSync(root + '/bin/rm', `#!/bin/sh\n/bin/rm "$@"\ntest -e ${root}/tried || { : > ${root}/tried; mkdir -p ${moved(late)}/state; }\n`, { mode: 0o755 });
    const ran = spawnSync('/bin/sh', ['-c', moved(command)], { encoding: 'utf8', env: { PATH: `${root}/bin:${process.env.PATH}` } });
    return { said: ran.stdout, left: folders.filter(existsSync).length, of: folders.length };
  } finally { rmSync(root, { recursive: true, force: true }); }
}
const EVO = 'qnx6.5-armv7le', SHIM = 'test "$1" = --remove-capture && /bin/rm -rf /opt/hmi/ID5/data/ro/NbtCapture; exit 0\n';
test('the removal takes everything, also what a program writes meanwhile, and nothing while the shim stays', async () => {
  for (const platform of [EVO, X86, ENTRYNAV2]) {
    assert.deepEqual(await removal(platform, SHIM).then(r => [r.said, r.left]), ['REMOVED\n', 0], platform);
    for (const folder of ['/var/opt/nbt-manager', rustUnits()[platform].files, rustUnits()[platform].data].filter(Boolean)) {
      assert.deepEqual(await removal(platform, SHIM, folder).then(r => [r.said, r.left]), ['REMOVED\n', 0], `${platform}: ${folder} written meanwhile`);
    }
  }
  const refused = await removal(EVO, 'test "$1" != --remove-capture\n');
  assert.deepEqual([refused.said, refused.left], ['', refused.of]);
});
test('the core lists the units core/src/unit.rs knows, with the same folders', async () => {
  const units = rustUnits();
  assert.deepEqual(fixture().program.platforms, Object.keys(units));
  assert.deepEqual(Object.keys(units), ['qnx6.5-armv7le', X86, ENTRYNAV2]);
  for (const [platform, unit] of Object.entries(units)) {
    const f = fixture(c => c.includes('--plugin-status') ? 'loaded\n' : c.includes('sysetshellevo') ? coding('AKTIV') : c.includes('echo REMOVED') ? 'REMOVED\n' : c.includes('===END') ? '===END\n' : 'OK\n');
    await f.actions.connected(platform);
    await f.actions.tool('removeAll', null);
    assert.equal(f.events.at(-1).ok, true, platform);
    const commands = f.calls.map(c => c.command).filter(Boolean);
    const removal = commands.find(c => c.includes('echo REMOVED'));
    assert(bench.includes(`"${removal}"`), `core/src/bench.rs removes otherwise: ${removal}`);
    for (const folder of [unit.files, unit.data].filter(Boolean)) assert(removal.includes(`test ! -e ${folder} `), folder);
    assert.equal(commands.includes(`${unit.system.writable} ${unit.partition} && echo OK`), unit.partition !== null, platform);
    assert.equal(commands.includes(`${unit.system.read_only} ${unit.partition} && echo OK`), unit.partition !== null, platform);
    if (!unit.partition) assert(!commands.some(c => c.startsWith('mount ')), platform);
    // Collect everything lists the other plugin folder and the shim where there is one.
    await f.actions.tool('collectAll', null);
    const report = f.events.filter(e => e.type === 'log').at(-1);
    const collected = f.calls.map(c => c.command).filter(Boolean);
    assert(collected.some(c => c.includes(`if test -d ${unit.otherPlugins}; then`)), platform);
    assert.equal(collected.some(c => c.includes('shim-state')), unit.capture, platform);
    assert.equal(collected.some(c => c.includes('--display-status')), unit.screenSwitch, platform);
    for (const tool of ['log', 'processes', 'services']) assert(collected.includes(unit.system[tool]), `${platform} ${tool}`);
    assert.equal(report.kind, 'collection');
  }
});
test('the NBT: no coding read, the hint unless the plugin loads, no third-party inspection', async () => {
  const f = fixture(() => '');
  await f.actions.connected(X86);
  assert.deepEqual(f.events.find(e => e.type === 'coding'),
    { type: 'coding', known: false, coded: false, codable: false, restorable: false, changed: false, dismissible: false });
  assert(f.events.some(e => e.type === 'message' && e.text.startsWith('On the NBT, iDrive shows App Manager only when')));
  // The coding hint's plugin status, then the car screen setting (no answer here: nothing said).
  assert.deepEqual(f.calls.map(c => c.command), ['/var/opt/nbt-manager/manager/nbt-manager-launcher --plugin-status',
    'test -x /var/opt/nbt-manager/manager/nbt-manager-launcher || exit 4; /var/opt/nbt-manager/manager/nbt-manager-launcher --display-status']);
  assert(!f.events.some(e => e.type === 'carScreen'));
  assert(!f.events.some(e => e.type === 'thirdParty'));
  const loaded = fixture(original(() => ''));
  await loaded.actions.connected(X86);
  assert(!loaded.events.some(e => e.type === 'message'));
  // A unit this core does not know: told, and nothing runs.
  const unknown = fixture(installAnswer);
  await unknown.actions.connected('qnx7-aarch64');
  await unknown.actions.install(null);
  assert.equal(unknown.calls.length, 0);
  assert.deepEqual(unknown.events.at(-1), { type: 'installFinished', ok: false });
});
test('the NBT\'s car screen: read after Connect, switched, each state emitted, a restart offered', async () => {
  const launcher = '/var/opt/nbt-manager/manager/nbt-manager-launcher';
  const verb = v => `test -x ${launcher} || exit 4; ${launcher} ${v}`;
  let off = false;
  const f = fixture(original(c => {
    if (c === verb('--display-disable')) off = true;
    if (c === verb('--display-enable')) off = false;
    return c.includes('--display-') ? (off ? 'DISPLAY off\n' : 'DISPLAY on\n') : 'OK\n';
  }));
  await f.actions.connected(X86);
  assert.deepEqual(f.events.filter(e => e.type === 'carScreen'), [{ type: 'carScreen', state: 'on', text: 'Car screen: on. NBT Manager uses it.' }]);
  const OFF = { type: 'carScreen', state: 'off', text: 'Car screen: off (turned off here). NBT Manager runs without it.' };
  // Trying again after a failure leaves off as it is.
  for (const [tool, command, state] of [['screenOff', '--display-disable', OFF], ['screenRetry', '--display-retry', OFF],
    ['screenOn', '--display-enable', { type: 'carScreen', state: 'on', text: 'Car screen: on. NBT Manager uses it.' }]]) {
    await f.actions.tool(tool, null);
    assert.equal(f.calls.at(-1).command, verb(command));
    assert.equal(f.events.at(-1).ok, true, tool);
    assert.deepEqual(f.events.at(-2), state, tool);
    assert.equal(f.events.at(-3).type, 'restartNeeded', tool);
  }
  // A read offers no restart.
  const restarts = f.events.filter(e => e.type === 'restartNeeded').length;
  await f.actions.tool('screenStatus', null);
  assert.equal(f.events.filter(e => e.type === 'restartNeeded').length, restarts);
  assert.deepEqual(f.events.at(-3), { type: 'message', text: 'Car screen: on. NBT Manager uses it.' });
  for (const [output, expected] of [
    ['DISPLAY failed 0.50.0: open: eglInitialize\u001b timed out\n', { state: 'failed', version: '0.50.0', reason: 'open: eglInitialize timed out',
      text: 'Car screen: failed with NBT Manager 0.50.0: open: eglInitialize timed out. NBT Manager runs without it.' }],
    ['DISPLAY trying 0.50.0\r\n', { state: 'trying', version: '0.50.0', text: 'Car screen: being opened by NBT Manager 0.50.0.' }],
    [{ exit: 1, stdout: 'DISPLAY error 30\n' }, 'could not save'],
    [{ exit: 2 }, 'no car screen switch yet'],
    [{ exit: 4 }, 'not installed'],
    ['DISPLAY on extra\n', 'was not read'],
  ]) {
    const g = fixture(original(c => c.includes('--display-') ? output : 'OK\n'));
    await g.actions.connected(X86);
    await g.actions.tool('screenStatus', null);
    if (typeof expected === 'string') {
      assert.equal(g.events.at(-1).ok, false, expected);
      assert(g.events.filter(e => e.type === 'message').at(-1).text.includes(expected), expected);
      assert(!g.events.some(e => e.type === 'carScreen'), expected);
    } else {
      assert.equal(g.events.at(-1).ok, true);
      assert.deepEqual(g.events.at(-2), { type: 'carScreen', ...expected });
    }
  }
  // NBT EVO has none: refused, nothing sent.
  const evo = fixture();
  await evo.actions.connected('qnx6.5-armv7le');
  const before = evo.calls.length;
  await evo.actions.tool('screenOff', null);
  assert.equal(evo.events.at(-1).ok, false);
  assert.equal(evo.calls.length, before);
  assert(!evo.calls.some(c => c.command && c.command.includes('--display-')));
});
test('the NBT installs and updates into its writable plugin folder, without a remount', async () => {
  for (const update of [false, true]) {
    const f = fixture(original(c => c.includes('--stage-update') ? 'PENDING\n' : c.includes('--refresh-setup') ? 'REFRESHED plugin\n' : installAnswer(c)));
    f.host.release = X86;
    await f.actions.connected(X86);
    await f.actions[update ? 'update' : 'install'](null);
    assert.equal(f.events.at(-1).ok, true);
    const commands = f.calls.map(c => c.command).filter(Boolean);
    const path = '/var/opt/nbt-manager-stage-' + '1'.repeat(32);
    assert(!commands.some(c => c.includes('/tmp/')));
    assert(commands.some(c => c.includes(`mkdir ${path} && echo CREATED`)));
    assert(commands.includes(`rm -rf ${path}; test ! -e ${path}`));
    assert(!commands.some(c => c.startsWith('mount ')), commands.join('\n'));
    assert(commands.includes('if test ! -L /var/opt/hmi/data/rw/Plugins && test -d /var/opt/hmi/data/rw/Plugins; then chmod 755 /var/opt/hmi/data/rw/Plugins; fi; echo OK'));
    const phases = f.events.filter(e => e.type === 'phase');
    assert(phases.every(p => p.count === 4), JSON.stringify(phases));
    assert.equal(phases[0].label, 'Uploading the launcher');
    assert(f.events.some(e => e.type === 'restartNeeded'));
  }
});
test('NBT staging failures clean up only an acknowledged folder', async () => {
  for (const fail of ['mkdir', 'cat >', 'rm -rf']) {
    const path = '/var/opt/nbt-manager-stage-' + '1'.repeat(32);
    const f = fixture(original(c => c.includes(fail + ' ' + path) ? new Error('transport') : installAnswer(c)));
    f.host.release = X86;
    await f.actions.connected(X86);
    await f.actions.install(null);
    const commands = f.calls.map(c => c.command).filter(Boolean);
    assert.equal(commands.includes(`rm -rf ${path}; test ! -e ${path}`), fail !== 'mkdir');
    assert.equal(commands.some(c => c.includes('--bootstrap-manager')), fail === 'rm -rf');
    assert.equal(f.events.at(-1).ok, fail === 'rm -rf');
    if (fail === 'mkdir') assert(f.events.some(e => e.type === 'message' && e.text.includes('SSH target')));
    if (fail === 'rm -rf') assert(f.events.some(e => e.type === 'message' && e.text.includes(path)));
  }
});
test('a release for the other unit is refused before anything is sent', async () => {
  for (const [car, release] of [[X86, 'qnx6.5-armv7le'], ['qnx6.5-armv7le', X86], [X86, undefined]]) {
    const f = fixture(original(installAnswer));
    f.host.release = release;
    await f.actions.connected(car);
    const before = f.calls.length;
    await f.actions.install(null);
    assert.deepEqual(f.events.at(-1), { type: 'installFinished', ok: false });
    const sent = f.calls.slice(before).filter(c => c.command);
    assert(!sent.some(c => c.source || c.command.includes('mkdir')), JSON.stringify(sent));
    assert(f.calls.some(c => c.closed), 'the prepared release is released');
    assert(f.events.some(e => e.type === 'message' && /nothing was sent/.test(e.text)), car);
  }
});
test('the NBT\'s tools: display test, its test picture and what was seen, kept for Collect everything', async () => {
  const probe = 'DISPLAY_PROBE 1 window=0 show=0 id=4752 gradient=0 timeout=10\r\nKD init 0\nCONFIGS 4 window=2 lock=2\nRESULT OK\n';
  const shown = 'DISPLAY_PROBE 1 window=1 show=1 id=4752 gradient=5 timeout=10\nWINDOW 4752 config=3 size=1280x480 surface=1280x480\nRESULT OK\n';
  const launcher = '/var/opt/nbt-manager/manager/nbt-manager-launcher';
  const readOnly = `test -x ${launcher} || exit 4; ${launcher} --display-probe`;
  const picture = readOnly + ' --window --show --hold 3 --gradient 5';
  const f = fixture(original(c => c === picture ? shown : c === readOnly ? probe : c.includes('echo REMOVED') ? 'REMOVED\n' : 'OK\n'));
  await f.actions.connected(X86);
  // Picture and answer only after a usable read-only run, then a picture.
  for (const [tool, text] of [['displayPicture', null], ['displaySeen', 'yes']]) {
    const before = f.calls.length;
    await f.actions.tool(tool, text);
    assert.equal(f.events.at(-1).ok, false, tool);
    assert.equal(f.calls.length, before, tool);
  }
  await f.actions.tool('displayTest', null);
  assert.equal(f.events.at(-1).ok, true);
  assert.deepEqual(f.events.at(-2), { type: 'display', next: 'picture' });
  const notes = f.events.filter(e => e.type === 'message').map(e => e.text);
  assert.deepEqual(notes.filter(t => t.startsWith('Display test:')),
    ['Display test: DISPLAY_PROBE 1 window=0 show=0 id=4752 gradient=0 timeout=10', 'Display test: KD init 0', 'Display test: CONFIGS 4 window=2 lock=2', 'Display test: RESULT OK']);
  assert.equal(f.calls.at(-1).command, readOnly);
  await f.actions.tool('displayPicture', null);
  assert.equal(f.calls.at(-1).command, picture);
  assert.equal(f.events.at(-1).ok, true);
  assert.deepEqual(f.events.at(-2), { type: 'display', next: 'seen' });
  for (const bad of [null, 'maybe', 'constructor']) {
    await f.actions.tool('displaySeen', bad);
    assert.equal(f.events.at(-1).ok, false, String(bad));
  }
  await f.actions.tool('displaySeen', 'red');
  assert.equal(f.events.at(-1).ok, true);
  assert.equal(f.events.filter(e => e.type === 'message').at(-1).text, 'Noted for Collect everything: you saw only the red screen.');
  // Asked once per picture.
  await f.actions.tool('displaySeen', 'yes');
  assert.equal(f.events.at(-1).ok, false);
  let saved;
  f.host.saveLog = async (kind, text) => { saved = text; return { type: 'log', kind, uri: 'file://log', size: text.length }; };
  await f.actions.tool('collectAll', null);
  assert(saved.endsWith('\n===== display test (last run this session) =====\n$ ' + readOnly + '\n' + probe + '----- exit status 0 -----\n$ '
    + picture + '\n' + shown + '----- exit status 0 -----\nSeen on the car screen: only the red screen.\n'), saved.slice(-600));
  // No usable window configuration: no picture offered.
  const none = fixture(original(c => c === readOnly ? 'CONFIGS 4 window=0 lock=0\nRESULT OK\n' : 'OK\n'));
  await none.actions.connected(X86);
  await none.actions.tool('displayTest', null);
  assert.equal(none.events.at(-1).ok, true);
  assert(!none.events.some(e => e.type === 'display'));
  for (const tool of ['shimOn', 'shimOff', 'provisionTestApp', 'removeThirdParty', 'cleanThirdParty']) {
    const before = f.calls.length;
    await f.actions.tool(tool, 'x');
    assert.equal(f.events.at(-1).ok, false, tool);
    assert.equal(f.calls.length, before, tool);
    assert.equal(f.events.filter(e => e.type === 'message').at(-1).text, 'This tool is not available on the NBT.');
  }
  // A launcher without the verb, libraries missing, no launcher.
  for (const [result, text] of [[{ exit: 2 }, 'has no display test yet'], [{ exit: 2, stdout: 'RESULT UNAVAILABLE libKD.so absent\n' }, 'graphics libraries'], [{ exit: 3, stdout: 'RESULT TIMEOUT eglInitialize\n' }, 'never returned'], [{ exit: 4 }, 'not installed']]) {
    const g = fixture(original(c => c.includes('--display-probe') ? result : 'OK\n'));
    await g.actions.connected(X86);
    await g.actions.tool('displayTest', null);
    assert.equal(g.events.at(-1).ok, false);
    assert(g.events.filter(e => e.type === 'message').at(-1).text.includes(text), text);
  }
  // NBT EVO has no display test; its Collect everything no display section.
  const evo = fixture(() => 'OK\n');
  for (const [tool, text] of [['displayTest', null], ['displayPicture', null], ['displaySeen', 'yes']]) {
    await evo.actions.tool(tool, text);
    assert.equal(evo.events.at(-1).ok, false, tool);
    assert.equal(evo.events.filter(e => e.type === 'message').at(-1).text, 'This tool is not available on the NBT EVO.');
  }
  assert.equal(evo.calls.length, 0);
});
