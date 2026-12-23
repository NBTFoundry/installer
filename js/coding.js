// SPDX-License-Identifier: MPL-2.0
// Code for apps and Restore coding write the head unit's coding: OFF. On a car (GR Supra,
// NBTevo_T23235J) the values read back aktiv, were off again after the restart, and BimmerCode
// found the coding faulty. Reading stays. Turn on only with core/src/coding.rs `WRITES`, after a
// car run proves a write that survives a restart (manager docs/bench-checklist.md 12b).
const CODING_WRITES = false;
const CODING_GUIDANCE = 'Code module HU_NBT with BimmerCode (expert mode) or E-Sys: REMOTE_HMI, A4A and A4A_REMOTE_APPS to aktiv, then restart the head unit.';
// core/src/coding.rs `GUIDANCE_ORIGINAL`: the NBT's coding is not read.
const CODING_GUIDANCE_ORIGINAL = 'On the NBT, iDrive shows App Manager only when module HU_NBT is coded for apps: A4A_REMOTE_APPS or REMOTE_HMI set to aktiv, or TERMINAL_UI coded. Check it with BimmerCode (expert mode) or E-Sys, then restart the head unit.';
const CODING_CHECK = 'Code for apps changed this head unit\'s coding earlier: on a car that left the coding faulty after a restart. Check module HU_NBT with BimmerCode or E-Sys; BimmerCode\'s recovery repairs faulty coding.';
const CODING_FIELDS = ['REMOTE_HMI', 'A4A', 'A4A_REMOTE_APPS'];
// core/src/coding.rs `GUIDANCE_ENTRYNAV2`.
const CODING_GUIDANCE_ENTRYNAV2 = 'On the EntryNav2, iDrive shows App Manager only when the head unit is coded for apps: REMOTE_HMI, A4A and A4A_REMOTE_APPS set to aktiv. Check it with BimmerCode (expert mode) or E-Sys, then restart the head unit.';
const CODING_FOLDER = '/var/opt/nbt-manager-coding';
const BACKUP = CODING_FOLDER + '/backup';
// The installer's own folder only, never the coding: after Restore coding, or Coding checked.
const DROP_BACKUP = `rm -rf ${CODING_FOLDER}; test ! -e ${CODING_FOLDER} && echo OK`;
const CODING_SHELL = '/opt/sys/bin/sysetshellevo';
const CODING_COMMAND = `if test -x ${CODING_SHELL}; then ${CODING_SHELL}; elif test -x /net/hu-omap${CODING_SHELL}; then on -f hu-omap ${CODING_SHELL}; else exit 5; fi`;
function codingState(c, data) {
  const on = v => /^aktiv$/i.test(v.value);
  // `changed`: the installer coded this head unit before (its backup is there): check the coding.
  // `dismissible`: this core's `codingChecked` tool removes that note (the phone shows its button
  // only when a core says so; cores before it never send the field).
  const status = { known: true, coded: data.values.every(on),
    codable: CODING_WRITES && data.values.every(v => /^(nicht_)?aktiv$/i.test(v.value)) && !data.values.every(on),
    restorable: CODING_WRITES && data.backup, changed: data.backup, dismissible: data.backup };
  c.emit({ type: 'coding', ...status });
  return status;
}
async function readCoding(c) {
  const r = await c.execute(`test -e ${BACKUP} && echo NBT_CODING_BACKUP; ${CODING_COMMAND}`,
    CODING_FIELDS.map(f => 'dumpc ' + f + '\n').join('') + 'exit\n', '', 32768, 60);
  if (!completed(r) || /#ERROR/.test(r.stdout + r.stderr)) throw failure();
  return { values: c.host.parseCoding(r.stdout, CODING_FIELDS), backup: r.stdout.split(/\r?\n/).some(l => l.trim() === 'NBT_CODING_BACKUP') };
}
async function checkCoding(c) {
  if (c.unit !== EVO) {
    // Read with NBT EVO's coding shell only: elsewhere the hint, unless iDrive loaded the plugin.
    c.emit({ ...UNKNOWN_CODING });
    let loaded = false;
    try { const r = await c.execute(`${LAUNCHER} --plugin-status`, '', '', 64, 30); loaded = completed(r) && r.stdout.trim() === 'loaded'; }
    catch {}
    if (!loaded) c.note(c.unit === UNITS['linux3.12-armv7hf'] ? CODING_GUIDANCE_ENTRYNAV2 : CODING_GUIDANCE_ORIGINAL);
    return;
  }
  try {
    const state = codingState(c, await readCoding(c));
    if (state.changed) c.note(CODING_CHECK);
    if (!state.coded && !state.codable) c.note('This head unit is not coded for apps, so iDrive will not show App Manager. ' + CODING_GUIDANCE);
  }
  catch { c.emit({ ...UNKNOWN_CODING }); }
}
const UNKNOWN_CODING = { type: 'coding', known: false, coded: false, codable: false, restorable: false, changed: false, dismissible: false };
// Coding checked: the owner checked the coding after an earlier Code for apps (CODING_CHECK).
// Deletes the installer's backup folder only, never the coding, so it runs with CODING_WRITES
// off; then reads the coding again, and the note is gone on every device that connects next.
async function codingChecked(c) {
  c.phase(0, 2, 'Removing the installer\'s note');
  await c.step(DROP_BACKUP, 'OK\n');
  c.phase(1, 2, 'Reading the coding');
  let data;
  try { data = await readCoding(c); }
  catch { c.emit({ ...UNKNOWN_CODING }); return; }
  if (codingState(c, data).changed) throw failure();
}
async function readBackup(c, found) {
  const r = await c.execute(`test -f ${BACKUP} || exit 6; cat ${BACKUP}`, '', '', 32768);
  if (!completed(r)) throw failure();
  const values = c.host.parseCoding(r.stdout, CODING_FIELDS);
  if (values.some((v, i) => v.target !== found.values[i].target)) throw failure();
  return values;
}
async function changeCoding(c, restore) {
  if (!CODING_WRITES) {
    c.note(restore
      ? 'Restore coding is off: it writes the coding the way Code for apps does, which left a car\'s coding faulty after a restart. Nothing changed. Check module HU_NBT with BimmerCode or E-Sys; BimmerCode\'s recovery repairs faulty coding.'
      : 'Code for apps is off: on a car its values were off again after the restart and the head unit\'s coding was faulty. Nothing changed. ' + CODING_GUIDANCE);
    throw failure();
  }
  c.phase(0, 4, 'Reading the coding');
  const found = await readCoding(c);
  const state = codingState(c, found);
  let desired;
  c.phase(1, 4, restore ? 'Reading the saved coding' : 'Saving the coding found');
  if (restore) {
    desired = await readBackup(c, found);
  } else {
    if (state.coded) return;
    if (!state.codable) throw failure();
    desired = found.values.map(v => ({ ...v, value: v.value.replace(/^nicht_/i, '') }));
    const backup = await c.execute(`umask 077; test -d ${CODING_FOLDER} || mkdir ${CODING_FOLDER} || exit 6; test -e ${BACKUP} && echo KEPT && exit 0; cat > ${BACKUP} && chmod 600 ${BACKUP} && echo SAVED`, c.host.codingScript(found.values, false));
    if (!succeeded(backup, 'SAVED\n') && !succeeded(backup, 'KEPT\n')) throw failure();
    const saved = await readBackup(c, found);
    if (succeeded(backup, 'SAVED\n') && saved.some((v, i) => v.value !== found.values[i].value)) throw failure();
  }
  if (restore && desired.every((v, i) => v.target === found.values[i].target && v.value === found.values[i].value)) {
    await c.step(DROP_BACKUP, 'OK\n');
    codingState(c, { ...found, backup: false }); return;
  }
  c.phase(2, 4, 'Writing the coding');
  let written;
  try { written = await c.execute(CODING_COMMAND, c.host.codingScript(desired, true), '', 32768); }
  catch { /* Read back even after a transport failure during the write. */ }
  c.phase(3, 4, 'Checking the coding');
  const after = await readCoding(c);
  codingState(c, after);
  if (!written || !completed(written) || /#ERROR/.test(written.stdout + written.stderr)
      || desired.some((v, i) => v.target !== after.values[i].target || (restore ? v.value !== after.values[i].value : !/^aktiv$/i.test(after.values[i].value)))) throw failure();
  if (restore) {
    await c.step(DROP_BACKUP, 'OK\n');
    codingState(c, { ...after, backup: false });
  }
  c.emit({ type: 'restartNeeded' });
}
