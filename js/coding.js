// SPDX-License-Identifier: MPL-2.0
const CODING_FIELDS = ['REMOTE_HMI', 'A4A', 'A4A_REMOTE_APPS'];
const CODING_FOLDER = '/var/opt/nbt-manager-coding';
const BACKUP = CODING_FOLDER + '/backup';
const CODING_SHELL = '/opt/sys/bin/sysetshellevo';
const CODING_COMMAND = `if test -x ${CODING_SHELL}; then ${CODING_SHELL}; elif test -x /net/hu-omap${CODING_SHELL}; then on -f hu-omap ${CODING_SHELL}; else exit 5; fi`;
function codingState(c, data) {
  const on = v => /^aktiv$/i.test(v.value);
  const status = { known: true, coded: data.values.every(on),
    codable: data.values.every(v => /^(nicht_)?aktiv$/i.test(v.value)) && !data.values.every(on),
    restorable: data.backup };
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
  try { codingState(c, await readCoding(c)); }
  catch { c.emit({ type: 'coding', known: false, coded: false, codable: false, restorable: false }); }
}
async function readBackup(c, found) {
  const r = await c.execute(`test -f ${BACKUP} || exit 6; cat ${BACKUP}`, '', '', 32768);
  if (!completed(r)) throw failure();
  const values = c.host.parseCoding(r.stdout, CODING_FIELDS);
  if (values.some((v, i) => v.target !== found.values[i].target)) throw failure();
  return values;
}
async function changeCoding(c, restore) {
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
    await c.step(`rm -rf ${CODING_FOLDER}; test ! -e ${CODING_FOLDER} && echo OK`, 'OK\n');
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
    await c.step(`rm -rf ${CODING_FOLDER}; test ! -e ${CODING_FOLDER} && echo OK`, 'OK\n');
    codingState(c, { ...after, backup: false });
  }
  c.emit({ type: 'restartNeeded' });
}
