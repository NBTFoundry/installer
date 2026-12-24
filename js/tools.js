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
// The car screen setting (NBT), as core/src/screen.rs: each verb prints the state that
// holds after it, one line; the change applies from the manager's next start.
const SCREEN_VERBS = { screenStatus: '--display-status', screenOn: '--display-enable', screenOff: '--display-disable', screenRetry: '--display-retry' };
const SCREEN_DONE = {
  screenOn: 'Car screen turned on: NBT Manager uses it from its next start. Restarting the head unit applies it now.',
  screenOff: 'Car screen turned off: NBT Manager runs without it from its next start. Restarting the head unit applies it now.',
  screenRetry: 'NBT Manager tries the car screen again at its next start. Restarting the head unit applies it now.',
};
// `DISPLAY on|off|trying <v>|failed <v>: <reason>` as {state, version?, reason?}, or null.
function screenState(stdout) {
  const line = stdout.split('\n').map(l => l.replace(/\r$/, '')).find(l => l.startsWith('DISPLAY '));
  if (!line) return null;
  const rest = line.slice(8), space = rest.indexOf(' ');
  const [word, more] = space < 0 ? [rest, ''] : [rest.slice(0, space), rest.slice(space + 1)];
  const text = (value, max) => [...value].filter(ch => !/[\u0000-\u001f\u007f-\u009f]/.test(ch)).slice(0, max).join('').trim();
  if (word === 'on' && !more) return { state: 'on' };
  if (word === 'off' && !more) return { state: 'off' };
  if (word === 'trying' && more) return { state: 'trying', version: text(more, 48) };
  if (word !== 'failed') return null;
  const colon = more.indexOf(': ');
  return colon < 0 ? { state: 'failed', version: text(more, 48), reason: '' }
    : { state: 'failed', version: text(more.slice(0, colon), 48), reason: text(more.slice(colon + 2), 160) };
}
function describeScreen(s) {
  if (s.state === 'on') return 'Car screen: on. NBT Manager uses it.';
  if (s.state === 'off') return 'Car screen: off (turned off here). NBT Manager runs without it.';
  if (s.state === 'trying') return `Car screen: being opened by NBT Manager ${s.version}.`;
  return `Car screen: failed with NBT Manager ${s.version}${s.reason ? ': ' : ''}${s.reason}. NBT Manager runs without it.`;
}
// Reads or switches the car screen setting and emits {type:'carScreen', state: 'on'|'off'|'trying'|
// 'failed', version?, reason?, text}; a switch also emits restartNeeded (it applies when the manager
// starts again). `connecting`: the read-only look after Connect, silent when it finds nothing.
async function carScreen(c, command, name, connecting = false) {
  if (!connecting) c.phase(0, 1, 'Car screen setting');
  const r = await c.execute(command, '', '', 1024, 30);
  const state = r.exit === 0 && !r.signal ? screenState(r.stdout) : null;
  if (state) {
    const text = describeScreen(state);
    c.note(text);
    if (SCREEN_DONE[name]) { c.note(SCREEN_DONE[name]); c.emit({ type: 'restartNeeded' }); }
    c.emit({ type: 'carScreen', ...state, text });
    return;
  }
  if (connecting) return;
  c.note(r.exit === 4 ? 'NBT Manager is not installed on this head unit.'
    : r.exit === 2 && !r.stdout ? 'The NBT Manager on this head unit has no car screen switch yet: Update it, then try again.'
    : r.stdout.startsWith('DISPLAY error') ? 'The head unit could not save the car screen setting; the details have its error.'
    : 'The car screen setting was not read; the details have the head unit\'s answer.');
  throw failure();
}
// The car screen setting after Connect (NBT): read only.
async function checkScreen(c) {
  const command = toolCommands(c.unit).screenStatus;
  if (!command) return;
  try { await carScreen(c, command, 'screenStatus', true); } catch { /* the details have it */ }
}
// The commands of the plain tools on `unit`, as core/src/bench.rs; a tool the unit lacks is absent.
function toolCommands(unit) {
  const plugins = pluginsOf(unit);
  // ROOT is a mount of `data` on the EntryNav2: released first, though the running manager still uses it.
  const [release, data] = unit.data ? [`umount -l ${ROOT} 2>/dev/null; `, [unit.data]] : ['', []];
  // What runs is asked to end first (launchers from 0.54.3; an older one refuses the verb), and the
  // folders are tried twice: one that still runs writes into them meanwhile.
  const stop = `${LAUNCHER} --stop-all >/dev/null 2>&1; `, folders = [ROOT, unit.files, ...data];
  const all = [`${plugins}/NbtManager`, `${plugins}/.NbtManager.setup`, ...folders].join(' ');
  const clear = `${release}rm -rf ${all}; if ${folders.map(f => `test -e ${f}`).join(' || ')}; then sleep 1; rm -rf ${all}; fi`;
  const gone = [...folders, `${plugins}/NbtManager`, `${plugins}/.NbtManager.setup`].map(f => `test ! -e ${f}`).join(' && ');
  const capture = unit.hmi + '/NbtCapture';
  const commands = {
    logOn: `umask 077; test -d ${MANAGER} || exit 3; : >> ${MANAGER}/debug.log && chmod 600 ${MANAGER}/debug.log && echo OK`,
    logOff: `test -d ${MANAGER} || exit 3; rm -f ${MANAGER}/debug.log ${MANAGER}/debug.log.1; test ! -e ${MANAGER}/debug.log && test ! -e ${MANAGER}/debug.log.1 && echo OK`,
    fetchLog: `test -f ${MANAGER}/debug.log || test -f ${MANAGER}/debug.log.1 || exit 4; cat ${MANAGER}/debug.log.1 ${MANAGER}/debug.log 2>/dev/null; exit 0`,
    fetchSystemLog: unit.system.log,
    writeConfig: `umask 077; test -d ${MANAGER} || exit 3; rm -f ${MANAGER}/controller.conf; test ! -e ${MANAGER}/controller.conf && cat > ${MANAGER}/controller.conf && chmod 600 ${MANAGER}/controller.conf && echo OK`,
    removeConfig: `test -d ${MANAGER} || exit 3; rm -f ${MANAGER}/controller.conf; test ! -e ${MANAGER}/controller.conf && echo OK`,
    // Only a launcher that installed the capture shim is asked to remove it; when that fails nothing
    // else goes: starter.cfg still names the shim.
    removeAll: unit.capture
      ? `${stop}(test ! -e ${capture} -a ! -e ${ROOT}/state/manager/libnbt-capture.so || ${LAUNCHER} --remove-capture >/dev/null) && { ${clear}; } && ${gone} && test ! -e ${capture} && echo REMOVED`
      : `${stop}${clear}; ${gone} && echo REMOVED`,
    restartIdrive: unit.system.restart,
  };
  if (unit.capture) { commands.shimOn = `${LAUNCHER} --shim on`; commands.shimOff = `${LAUNCHER} --shim off`; }
  // The installed launcher's display probe, read-only (manager docs/original-nbt.md): exit 0 done,
  // 1 a step failed, 2 libraries absent, 3 a call never returned. No launcher: exit 4. One
  // without the verb exits 2, silent.
  if (unit.screenSwitch) {
    commands.displayTest = `test -x ${LAUNCHER} || exit 4; ${LAUNCHER} --display-probe`;
    commands.displayPicture = `${commands.displayTest} ${DISPLAY_PICTURE}`;
    commands.displaySeen = null;
    for (const [name, verb] of Object.entries(SCREEN_VERBS)) commands[name] = `test -x ${LAUNCHER} || exit 4; ${LAUNCHER} ${verb}`;
  }
  return commands;
}
async function runTool(c, name, text) {
  const unit = c.unit;
  if (!unit) throw failure();
  if (name === 'codeForApps' || name === 'restoreCoding') return changeCoding(c, name === 'restoreCoding');
  if (name === 'codingChecked') return codingChecked(c);
  if (name === 'collectAll') return collect(c);
  // The test application is an NBT EVO program; third-party plugins are known on NBT EVO only.
  if (unit !== EVO && ['provisionTestApp', 'removeThirdParty', 'cleanThirdParty'].includes(name)) {
    c.note(`This tool is not available on the ${unit.name}.`);
    throw failure();
  }
  if (name === 'provisionTestApp') return provision(c);
  if (name === 'removeThirdParty') return removeThirdParty(c, text);
  if (name === 'cleanThirdParty') return cleanThirdParty(c, text);
  const commands = toolCommands(unit);
  if (!Object.prototype.hasOwnProperty.call(commands, name)) {
    if (['shimOn', 'shimOff', 'displayTest', 'displayPicture', 'displaySeen', ...Object.keys(SCREEN_VERBS)].includes(name)) c.note(`This tool is not available on the ${unit.name}.`);
    throw failure();
  }
  const command = commands[name];
  if (name === 'displayTest' || name === 'displayPicture') return displayTest(c, command, name === 'displayPicture');
  if (name === 'displaySeen') return displaySeen(c, text);
  if (Object.prototype.hasOwnProperty.call(SCREEN_VERBS, name)) return carScreen(c, command, name);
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
// The display test (NBT): its lines go to the log, and its whole output to the session's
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
