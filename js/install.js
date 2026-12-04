// SPDX-License-Identifier: MPL-2.0
async function installManager(c, file, update) {
  const r = await c.host.prepareRelease(file);
  let path;
  let ownsFolder = false;
  try {
    const nonce = c.host.nonce();
    if (!/^[0-9a-f]{32}$/.test(nonce) || !/^[a-z0-9_.-]{1,48}$/.test(r.compatibility)
        || !/^[0-9a-f]{64}$/.test(r.sha256)) throw failure();
    path = '/tmp/nbt-manager-' + nonce;
    c.phase(0, 6, 'Making the iDrive plugin folder writable');
    await c.step(REMOUNT, 'OK\n');
    try { await c.execute(TIGHTEN_PLUGINS, '', '', 256, 30); } catch {}
    try { await c.execute(TIGHTEN_VAR_OPT, '', '', 256, 30); } catch {}
    c.phase(1, 6, 'Uploading the launcher', r.launcherSize);
    await c.step(`umask 077; mkdir ${path} && echo CREATED`, 'CREATED\n');
    ownsFolder = true;
    await c.step(`cat > ${path}/launcher && chmod 700 ${path}/launcher && echo READY`, 'READY\n', '', 'launcher', 600);
    c.phase(2, 6, update ? 'Sending the update' : 'Installing NBT Manager', r.size + (update ? 0 : r.keySize));
    if (update) {
      await c.step(`${path}/launcher --stage-update ${r.size} ${r.sha256}`, 'PENDING\n', '', 'release', 600);
      c.phase(3, 6, 'Updating the launcher and iDrive entry');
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
      c.phase(4, 6, 'Removing the staging folder');
      try { await c.step(`rm -rf ${path}; test ! -e ${path}`, ''); }
      catch { c.note('The staging folder could not be removed. It is cleared at the next reboot.'); }
    }
    c.phase(5, 6, 'Making the iDrive plugin folder read-only');
    try { await c.step(READ_ONLY, 'OK\n'); }
    catch { c.note('Could not confirm that the plugin partition is read-only.'); }
    c.host.releasePrepared(r.handle);
  }
}
