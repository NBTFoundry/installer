// SPDX-License-Identifier: MPL-2.0
const VAR_OPT = '/var/opt';
const ROOT = VAR_OPT + '/nbt-manager';
const MANAGER = ROOT + '/manager';
const LAUNCHER = MANAGER + '/nbt-manager-launcher';
// The head units by release platform, as core/src/unit.rs (actions.test.mjs compares them): iDrive's
// folder whose Plugins holds NBT Manager's plugin, its other plugin folder, the partition remounted
// writable around a plugin write (none: always writable), and the capture shim.
const UNITS = {
  'qnx6.5-armv7le': { name: 'NBT Evo', hmi: '/opt/hmi/ID5/data/ro', otherPlugins: '/var/opt/hmi/data/ID5/Plugins',
    partition: '/net/hu-omap/fs/sda0', capture: true },
  'qnx6.5-x86': { name: 'original NBT', hmi: '/var/opt/hmi/data/rw', otherPlugins: '/opt/hmi/data/ro/Plugins',
    partition: null, capture: false },
};
const EVO = UNITS['qnx6.5-armv7le'];
// The unit of the target event's `platform`; NBT Evo for a host that sends none (older ones run
// only on it), null for one this core does not know.
function unitOf(platform) {
  if (platform === undefined || platform === null) return EVO;
  return typeof platform === 'string' && Object.prototype.hasOwnProperty.call(UNITS, platform) ? UNITS[platform] : null;
}
function pluginsOf(unit) { return unit.hmi + '/Plugins'; }
function remount(unit) { return unit.partition ? `mount -uw ${unit.partition} && echo OK` : null; }
function readOnly(unit) { return unit.partition ? `mount -ur ${unit.partition} && echo OK` : null; }
function tightenPlugins(unit) {
  const p = pluginsOf(unit);
  return `if test ! -L ${p} && test -d ${p}; then chmod 755 ${p}; fi; echo OK`;
}
// Third-party plugins are known on NBT Evo only (third_party.js).
const PLUGINS = pluginsOf(EVO);
const VAR_PLUGINS = EVO.otherPlugins;
const OPT_AA = '/opt/aa';
const VAR_AA = '/var/opt/aa';
const VAR_NBTAPP = '/var/opt/nbtapp';
const TIGHTEN_VAR_OPT = `if test ! -L ${VAR_OPT} && test -d ${VAR_OPT}; then chmod 755 ${VAR_OPT}; fi; echo OK`;
function succeeded(r, expected) {
  return r.exit === 0 && !r.signal && !r.truncated && r.stdout === expected;
}
function completed(r) { return r.exit === 0 && !r.signal && !r.truncated; }
function failure() { return new Error('The head unit did not complete the action. See the details.'); }
function context(host, emit) {
  const phase = (index, count, label, bytes = 0) => emit({ type: 'phase', index, count, label, bytes });
  const note = text => emit({ type: 'message', text });
  async function execute(command, stdin = '', source = '', limit = 4096, seconds = 60) {
    emit({ type: 'detail', text: command });
    const result = await host.execute(command, stdin, source, limit, seconds);
    // Bound diagnostic detail; the native result is already bounded.
    emit({ type: 'detail', text: JSON.stringify({ ...result, stdout: result.stdout.slice(0, 2048), stderr: result.stderr.slice(0, 2048) }) });
    return result;
  }
  async function step(command, expected, stdin = '', source = '', seconds = 60) {
    const r = await execute(command, stdin, source, 4096, seconds);
    if (!succeeded(r, expected)) throw failure();
    return r;
  }
  // `unit`: the head unit connected to, from connected(); `display`: the session's last display
  // test, for Collect everything.
  // `displayPicture`, `displaySeen`: the display test's next steps are allowed.
  return { host, emit, phase, note, execute, step, unit: EVO, display: null, displayPicture: false, displaySeen: false };
}
