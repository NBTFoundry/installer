// SPDX-License-Identifier: MPL-2.0
async function installManager(c, file, update) {
  const unit = c.unit;
  if (!unit) throw failure();
  const r = await c.host.prepareRelease(file);
  const original = unit === UNITS['qnx6.5-x86'];
  let path;
  let ownsFolder = false;
  // NBT EVO's plugin folder is remounted writable around the write; the NBT's is writable.
  const steps = [];
  if (unit.partition) steps.push('Making the iDrive plugin folder writable');
  steps.push('Uploading the launcher', update ? 'Sending the update' : 'Installing NBT Manager',
    'Updating the launcher and iDrive entry', 'Removing the staging folder');
  if (unit.partition) steps.push('Making the iDrive plugin folder read-only');
  const phase = (label, bytes = 0) => c.phase(steps.indexOf(label), steps.length, label, bytes);
  try {
    // Hosts from the NBT's on name the release's unit; the native side refuses it too.
    const released = r.platform === undefined ? EVO : unitOf(r.platform);
    if (released !== unit) {
      c.note(`This NBT Manager release is for the ${released ? released.name : 'another head unit'}, and this head unit is an ${unit.name}: nothing was sent. Choose the ${unit.name}'s release, then try again.`);
      throw failure();
    }
    const nonce = c.host.nonce();
    if (!/^[0-9a-f]{32}$/.test(nonce) || !/^[a-z0-9_.-]{1,48}$/.test(r.compatibility)
        || !/^[0-9a-f]{64}$/.test(r.sha256)) throw failure();
    // Original NBT can refuse directory creation under /tmp (installer #4).
    path = (original ? '/var/opt/nbt-manager-stage-' : '/tmp/nbt-manager-') + nonce;
    if (unit.partition) {
      phase('Making the iDrive plugin folder writable');
      await c.step(remount(unit), 'OK\n');
    }
    try { await c.execute(tightenPlugins(unit), '', '', 256, 30); } catch {}
    if (!original) {
      try { await c.execute(TIGHTEN_VAR_OPT, '', '', 256, 30); } catch {}
    }
    phase('Uploading the launcher', r.launcherSize);
    const guard = original ? 'test ! -L /var/opt && test -d /var/opt && chmod 755 /var/opt && ' : '';
    try {
      await c.step(`umask 077; ${guard}mkdir ${path} && echo CREATED`, 'CREATED\n');
    } catch (error) {
      if (original) c.note('Could not confirm a private staging folder in /var/opt. Check the SSH target and writable storage on the NBT.');
      throw error;
    }
    ownsFolder = true;
    await c.step(`cat > ${path}/launcher && chmod 700 ${path}/launcher && echo READY`, 'READY\n', '', 'launcher', 600);
    phase(update ? 'Sending the update' : 'Installing NBT Manager', r.size + (update ? 0 : r.keySize));
    if (update) {
      await c.step(`${path}/launcher --stage-update ${r.size} ${r.sha256}`, 'PENDING\n', '', 'release', 600);
      phase('Updating the launcher and iDrive entry');
      try {
        const refresh = await c.execute(`${path}/launcher --refresh-setup`, '', '', 4096, 120);
        if (succeeded(refresh, 'REFRESHED plugin\n')) c.emit({ type: 'restartNeeded' });
        else if (!succeeded(refresh, 'REFRESHED\n')) throw failure();
      } catch { c.note('The update is staged. NBT Manager refreshes its launcher and iDrive entry the next time it opens.'); }
    } else {
      await c.step(`${path}/launcher --bootstrap-manager ${r.keySize} ${r.size} ${r.compatibility} ${r.sha256}`, 'INSTALLED\n', '', 'keyRelease', 600);
      c.emit({ type: 'restartNeeded' });
    }
  } finally {
    if (ownsFolder) {
      phase('Removing the staging folder');
      try { await c.step(`rm -rf ${path}; test ! -e ${path}`, ''); }
      catch {
        c.note(original ? `The staging folder may remain at ${path}.`
          : 'The staging folder could not be removed. It is cleared at the next reboot.');
      }
    }
    if (unit.partition) {
      phase('Making the iDrive plugin folder read-only');
      try { await c.step(readOnly(unit), 'OK\n'); }
      catch { c.note('Could not confirm that the plugin partition is read-only.'); }
    }
    c.host.releasePrepared(r.handle);
  }
}
