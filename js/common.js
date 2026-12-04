// SPDX-License-Identifier: MPL-2.0
const VAR_OPT = '/var/opt';
const ROOT = VAR_OPT + '/nbt-manager';
const MANAGER = ROOT + '/manager';
const LAUNCHER = MANAGER + '/nbt-manager-launcher';
const PLUGINS = '/opt/hmi/ID5/data/ro/Plugins';
const VAR_PLUGINS = '/var/opt/hmi/data/ID5/Plugins';
const OPT_AA = '/opt/aa';
const VAR_AA = '/var/opt/aa';
const VAR_NBTAPP = '/var/opt/nbtapp';
const REMOUNT = 'mount -uw /net/hu-omap/fs/sda0 && echo OK';
const TIGHTEN_PLUGINS = `if test ! -L ${PLUGINS} && test -d ${PLUGINS}; then chmod 755 ${PLUGINS}; fi; echo OK`;
const TIGHTEN_VAR_OPT = `if test ! -L ${VAR_OPT} && test -d ${VAR_OPT}; then chmod 755 ${VAR_OPT}; fi; echo OK`;
const READ_ONLY = 'mount -ur /net/hu-omap/fs/sda0 && echo OK';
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
  return { host, emit, phase, note, execute, step };
}
