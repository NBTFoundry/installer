// SPDX-License-Identifier: MPL-2.0
const DISPLAY_LIMIT = 256 * 1024;
// The display probe's test picture: red for 3 s, then 5 s of a moving gradient (manager
// docs/original-nbt.md "Display probe").
const DISPLAY_PICTURE = '--window --show --hold 3 --gradient 5';
// displaySeen's answers, as core/src/bench.rs `Seen`.
const SEEN = { yes: 'a red screen, then a moving gradient', red: 'only the red screen', no: 'neither the red screen nor the gradient' };
// Whether a read-only probe ended well and found an EGL configuration that can make a window.
function displayUsable(stdout) {
  const lines = stdout.split('\n').map(l => l.replace(/\r$/, ''));
  const configs = lines.find(l => l.startsWith('CONFIGS '));
  const windows = configs && / window=(\d+)(?: |$)/.exec(configs);
  return !!windows && Number(windows[1]) > 0 && lines.includes('RESULT OK');
}
// The commands of the plain tools on `unit`, as core/src/bench.rs; a tool the unit lacks is absent.
function toolCommands(unit) {
  const plugins = pluginsOf(unit);
  const removed = `rm -rf ${plugins}/NbtManager ${plugins}/.NbtManager.setup ${ROOT} /mnt/share/nbt-manager; test ! -e ${ROOT} && test ! -e /mnt/share/nbt-manager && test ! -e ${plugins}/NbtManager && test ! -e ${plugins}/.NbtManager.setup`;
  const capture = unit.hmi + '/NbtCapture';
  const commands = {
    logOn: `umask 077; test -d ${MANAGER} || exit 3; : >> ${MANAGER}/debug.log && chmod 600 ${MANAGER}/debug.log && echo OK`,
    logOff: `test -d ${MANAGER} || exit 3; rm -f ${MANAGER}/debug.log ${MANAGER}/debug.log.1; test ! -e ${MANAGER}/debug.log && test ! -e ${MANAGER}/debug.log.1 && echo OK`,
    fetchLog: `test -f ${MANAGER}/debug.log || test -f ${MANAGER}/debug.log.1 || exit 4; cat ${MANAGER}/debug.log.1 ${MANAGER}/debug.log 2>/dev/null; exit 0`,
    fetchSystemLog: 'sloginfo',
    writeConfig: `umask 077; test -d ${MANAGER} || exit 3; rm -f ${MANAGER}/controller.conf; test ! -e ${MANAGER}/controller.conf && cat > ${MANAGER}/controller.conf && chmod 600 ${MANAGER}/controller.conf && echo OK`,
    removeConfig: `test -d ${MANAGER} || exit 3; rm -f ${MANAGER}/controller.conf; test ! -e ${MANAGER}/controller.conf && echo OK`,
    // Only a launcher that installed the capture shim is asked to remove it.
    removeAll: unit.capture
      ? `(test ! -e ${capture} -a ! -e ${ROOT}/state/manager/libnbt-capture.so || ${LAUNCHER} --remove-capture >/dev/null) && ${removed} && test ! -e ${capture} && echo REMOVED`
      : `${removed} && echo REMOVED`,
    restartIdrive: 'OnOffDSICommander appreset',
  };
  if (unit.capture) { commands.shimOn = `${LAUNCHER} --shim on`; commands.shimOff = `${LAUNCHER} --shim off`; }
  // The installed launcher's display probe, read-only (manager docs/original-nbt.md): exit 0 done,
  // 1 a step failed, 2 libraries absent, 3 a call never returned. No launcher: exit 4. One
  // without the verb exits 2, silent.
  else {
    commands.displayTest = `test -x ${LAUNCHER} || exit 4; ${LAUNCHER} --display-probe`;
    commands.displayPicture = `${commands.displayTest} ${DISPLAY_PICTURE}`;
    commands.displaySeen = null;
  }
  return commands;
}
async function runTool(c, name, text) {
  const unit = c.unit;
  if (!unit) throw failure();
  if (name === 'codeForApps' || name === 'restoreCoding') return changeCoding(c, name === 'restoreCoding');
  if (name === 'codingChecked') return codingChecked(c);
  if (name === 'collectAll') return collect(c);
  // The test application is an NBT Evo program; third-party plugins are known on NBT Evo only.
  if (unit !== EVO && ['provisionTestApp', 'removeThirdParty', 'cleanThirdParty'].includes(name)) {
    c.note(`This tool is not available on the ${unit.name}.`);
    throw failure();
  }
  if (name === 'provisionTestApp') return provision(c);
  if (name === 'removeThirdParty') return removeThirdParty(c, text);
  if (name === 'cleanThirdParty') return cleanThirdParty(c, text);
  const commands = toolCommands(unit);
  if (!Object.prototype.hasOwnProperty.call(commands, name)) {
    if (['shimOn', 'shimOff', 'displayTest', 'displayPicture', 'displaySeen'].includes(name)) c.note(`This tool is not available on the ${unit.name}.`);
    throw failure();
  }
  const command = commands[name];
  if (name === 'displayTest' || name === 'displayPicture') return displayTest(c, command, name === 'displayPicture');
  if (name === 'displaySeen') return displaySeen(c, text);
  if (name === 'writeConfig' && (typeof text !== 'string' || text.length > 1024
    || !text.startsWith('NBTCTL1\n') || !text.endsWith('\n') || /[^\x20-\x7e\n]/.test(text))) throw failure();
  const log = name === 'fetchLog' || name === 'fetchSystemLog';
  const writable = name === 'removeAll' && unit.partition;
  c.phase(0, 1, 'Running on the head unit');
  try {
    if (writable) await c.step(remount(unit), 'OK\n');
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
    if (writable) {
      try { await c.step(readOnly(unit), 'OK\n'); }
      catch { c.note('Could not confirm that the plugin partition is read-only.'); }
    }
  }
}
// The display test (original NBT): its lines go to the log, and its whole output to the session's
// Collect everything. The read-only run starts the record afresh and, when it finds a usable window
// configuration, emits {type:'display', next:'picture'}: the host may offer the test picture
// (displayPicture), after the user's go. The picture adds its run and, once it made a window, emits
// {type:'display', next:'seen'}: the host asks what was seen (displaySeen yes, red or no).
async function displayTest(c, command, picture) {
  if (picture && !c.displayPicture) {
    c.note('Run the display test first: the test picture needs a usable window configuration.');
    throw failure();
  }
  if (!picture) { c.display = ''; c.displayPicture = false; }
  c.displaySeen = false;
  c.display = (c.display ?? '') + `$ ${command}\n`;
  c.phase(0, 1, picture ? 'Showing the test picture on the car screen' : 'Running the display test on the head unit');
  let r;
  try { r = await c.execute(command, '', '', DISPLAY_LIMIT, 300); }
  catch (error) {
    c.display += `----- not completed: ${error instanceof Error ? error.message : 'error'} -----\n`;
    throw error;
  }
  for (const line of r.stdout.split('\n')) if (line.trim()) c.note('Display test: ' + line.replace(/\r$/, ''));
  c.display += r.stdout + (r.stdout.endsWith('\n') ? '' : '\n');
  if (r.stderr) c.display += '----- standard error -----\n' + r.stderr + (r.stderr.endsWith('\n') ? '' : '\n');
  c.display += `----- ${r.exit === null ? 'no exit status' : 'exit status ' + r.exit}${r.signal ? ', signal ' + r.signal : ''}${r.truncated ? ', cut at the size limit' : ''} -----\n`;
  // The next question, sent last, just before the tool's result.
  let next = null;
  if (picture) {
    if (r.stdout.split('\n').some(l => l.startsWith('WINDOW '))) { c.displaySeen = true; next = 'seen'; }
  } else if (completed(r) && displayUsable(r.stdout)) { c.displayPicture = true; next = 'picture'; }
  if (completed(r)) {
    c.note(picture ? 'The test picture ran and the screen went back to iDrive. Its lines are above and in Collect everything.'
      : 'Display test passed. Its lines are above and in Collect everything.');
    if (next) c.emit({ type: 'display', next });
    return;
  }
  c.note(r.exit === 2 && !r.stdout ? 'The NBT Manager on this head unit has no display test yet: Update it, then try again.'
    : r.exit === 4 ? 'NBT Manager is not installed on this head unit.'
    : r.exit === 3 ? 'The display test stopped: a call to the head unit\'s display libraries never returned. Restart the head unit before running it again. Its lines are above and in Collect everything.'
    : r.exit === 2 ? 'The display test stopped: graphics libraries it needs are missing on the head unit. Its lines are above and in Collect everything.'
    : 'The display test did not pass. Its lines are above and in Collect everything.');
  if (next) c.emit({ type: 'display', next });
  throw failure();
}
// What the user saw of the test picture, kept for Collect everything; nothing runs on the head unit.
function displaySeen(c, answer) {
  if (!c.displaySeen) { c.note('Show the test picture first.'); throw failure(); }
  if (typeof answer !== 'string' || !Object.prototype.hasOwnProperty.call(SEEN, answer)) throw failure();
  c.displaySeen = false;
  c.display += `Seen on the car screen: ${SEEN[answer]}.\n`;
  c.note(`Noted for Collect everything: you saw ${SEEN[answer]}.`);
}
async function provision(c) {
  const app = c.host.testApp();
  if (!app || !/^[a-z0-9_.-]{1,48}$/.test(app.compatibility) || !/^[a-f0-9]{64}$/.test(app.sha256)) throw failure();
  await c.step(`${LAUNCHER} --provision-app test ${app.compatibility} ${app.keySize} ${app.size} ${app.sha256}`, 'PROVISIONED\n', '', 'testApp', 300);
}
