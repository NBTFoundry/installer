// SPDX-License-Identifier: MPL-2.0
const TOOL_COMMANDS = {
  logOn: `umask 077; test -d ${MANAGER} || exit 3; : >> ${MANAGER}/debug.log && chmod 600 ${MANAGER}/debug.log && echo OK`,
  logOff: `test -d ${MANAGER} || exit 3; rm -f ${MANAGER}/debug.log ${MANAGER}/debug.log.1; test ! -e ${MANAGER}/debug.log && test ! -e ${MANAGER}/debug.log.1 && echo OK`,
  fetchLog: `test -f ${MANAGER}/debug.log || test -f ${MANAGER}/debug.log.1 || exit 4; cat ${MANAGER}/debug.log.1 ${MANAGER}/debug.log 2>/dev/null; exit 0`,
  fetchSystemLog: 'sloginfo',
  writeConfig: `umask 077; test -d ${MANAGER} || exit 3; rm -f ${MANAGER}/controller.conf; test ! -e ${MANAGER}/controller.conf && cat > ${MANAGER}/controller.conf && chmod 600 ${MANAGER}/controller.conf && echo OK`,
  removeConfig: `test -d ${MANAGER} || exit 3; rm -f ${MANAGER}/controller.conf; test ! -e ${MANAGER}/controller.conf && echo OK`,
  removeAll: `(test ! -e /opt/hmi/ID5/data/ro/NbtCapture -a ! -e ${ROOT}/state/manager/libnbt-capture.so || ${LAUNCHER} --remove-capture >/dev/null) && rm -rf ${PLUGINS}/NbtManager ${PLUGINS}/.NbtManager.setup ${ROOT} /mnt/share/nbt-manager; test ! -e ${ROOT} && test ! -e /mnt/share/nbt-manager && test ! -e ${PLUGINS}/NbtManager && test ! -e ${PLUGINS}/.NbtManager.setup && test ! -e /opt/hmi/ID5/data/ro/NbtCapture && echo REMOVED`,
  restartIdrive: 'OnOffDSICommander appreset',
  shimOn: `${LAUNCHER} --shim on`, shimOff: `${LAUNCHER} --shim off`,
};
async function runTool(c, name, text) {
  if (name === 'codeForApps' || name === 'restoreCoding') return changeCoding(c, name === 'restoreCoding');
  if (name === 'codingChecked') return codingChecked(c);
  if (name === 'collectAll') return collect(c);
  if (name === 'provisionTestApp') return provision(c);
  if (name === 'removeThirdParty') return removeThirdParty(c, text);
  if (name === 'cleanThirdParty') return cleanThirdParty(c, text);
  const command = TOOL_COMMANDS[name];
  if (!command) throw failure();
  if (name === 'writeConfig' && (typeof text !== 'string' || text.length > 1024
    || !text.startsWith('NBTCTL1\n') || !text.endsWith('\n') || /[^\x20-\x7e\n]/.test(text))) throw failure();
  const log = name === 'fetchLog' || name === 'fetchSystemLog';
  c.phase(0, 1, 'Running on the head unit');
  try {
    if (name === 'removeAll') await c.step(REMOUNT, 'OK\n');
    let r;
    try { r = await c.execute(command, name === 'writeConfig' ? text : '', '', log ? 16 * 1024 * 1024 : 4096, name === 'restartIdrive' ? 5 : 300); }
    catch (error) {
      if (name === 'restartIdrive' && error instanceof Error && error.message.trim().endsWith('transport-started')) {
        c.host.disconnect(); return;
      }
      throw error;
    }
    if (log) {
      if (!completed(r)) throw failure();
      c.emit(await c.host.saveLog(name === 'fetchLog' ? 'debug' : 'system', r.stdout));
    } else if (name === 'shimOn' || name === 'shimOff') {
      if (!completed(r) || !r.stdout.split('\n').some(l => l.startsWith(name === 'shimOn' ? 'SHIM ON ' : 'SHIM OFF '))) throw failure();
    } else if (name === 'restartIdrive') {
      if (r.signal || r.truncated || (r.exit !== null && r.exit !== 0)) throw failure();
      c.host.disconnect();
    } else if (!succeeded(r, name === 'removeAll' ? 'REMOVED\n' : 'OK\n')) throw failure();
  } finally {
    if (name === 'removeAll') {
      try { await c.step(READ_ONLY, 'OK\n'); }
      catch { c.note('Could not confirm that the plugin partition is read-only.'); }
    }
  }
}
async function provision(c) {
  const app = c.host.testApp();
  if (!app || !/^[a-z0-9_.-]{1,48}$/.test(app.compatibility) || !/^[a-f0-9]{64}$/.test(app.sha256)) throw failure();
  await c.step(`${LAUNCHER} --provision-app test ${app.compatibility} ${app.keySize} ${app.size} ${app.sha256}`, 'PROVISIONED\n', '', 'testApp', 300);
}
