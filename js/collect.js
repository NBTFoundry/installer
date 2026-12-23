// SPDX-License-Identifier: MPL-2.0
// The sections of Collect everything on `unit`, as core/src/collect.rs.
function collection(unit) {
  const plugins = pluginsOf(unit), other = unit.otherPlugins;
  const scope = other.startsWith('/var/') ? 'var' : 'ro';
  const all = [
    ['system', 'uname -a; mount', 16384, 30],
    ['debug log', `cat ${MANAGER}/debug.log.1 ${MANAGER}/debug.log 2>/dev/null; exit 0`, 307200, 60],
    ['system log', unit.system.log, 16777216, 300],
    ['application logs', `for d in ${ROOT}/state/*; do for f in $d/output.log.1 $d/output.log; do if test -f $f; then echo "--- $f"; cat $f; fi; done; done; exit 0`, 2113536, 60],
    ['audio connections', 'for a in /fs/sda0/opt/mm/bin/audioconn /opt/mm/bin/audioconn; do if [ -x $a ]; then LD_PRELOAD= $a -l & p=$!; n=0; while kill -0 $p 2>/dev/null && [ $n -lt 10 ]; do sleep 1; n=$((n+1)); done; kill $p 2>/dev/null && echo audioconn -l stopped after 10 s; wait $p; exit; fi; done; echo audioconn not found; exit 1', 65536, 20],
    ['processes', unit.system.processes, 262144, 30],
    ['process manager', unit.system.services, 65536, 15],
    ['capture shim', `cat ${ROOT}/state/manager/shim-state; ls -l ${ROOT}/state/manager/hmi.env ${ROOT}/state/manager/libnbt-capture.so /opt/sys/etc/starter.cfg`, 4096, 15],
    ['manager files', `ls -ld /var ${VAR_OPT}; ls -lR ${MANAGER} ${ROOT}/state ${ROOT}/apps`, 131072, 30],
    ['HMI plugins', `ls -ld ${unit.hmi} ${plugins}; if test -d ${plugins}; then ls -la ${plugins}/; fi; for d in NbtManager .NbtManager.setup .NbtManager.old; do if test -d ${plugins}/$d; then echo "--- $d"; ls -la ${plugins}/$d/; fi; done; if test -d ${other}; then echo "--- ${scope} Plugins"; ls -la ${other}/; fi; for p in ${OPT_AA} ${VAR_AA} ${VAR_NBTAPP}; do if test -e $p || test -L $p; then ls -ld $p; fi; done; exit 0`, 32768, 15],
    ['shared memory', 'ls -l /dev/shmem', 16384, 15],
    ['car screen', `test -x ${LAUNCHER} || exit 4; ${LAUNCHER} --display-status`, 1024, 15],
  ];
  // (audioconn is QNX's.)
  const absent = { 'capture shim': !unit.capture, 'car screen': !unit.screenSwitch, 'audio connections': unit.system !== QNX };
  return all.filter(([name]) => !absent[name]);
}
async function collect(c) {
  const sections = collection(c.unit);
  let report = 'NBT Manager collection\n';
  for (const [i, [name, command, limit, seconds]] of sections.entries()) {
    c.phase(i, sections.length, name);
    report += `\n===== ${name} =====\n$ ${command}\n`;
    try {
      const r = await c.execute(command, '', '', limit, seconds);
      report += `${r.stdout}\n${r.stderr}\n----- exit ${r.exit}${r.truncated ? ', cut at the size limit' : ''} -----\n`;
    } catch { report += 'Command did not complete.\n'; }
  }
  // The session's last display test, on a unit that has it.
  if (c.unit.screenSwitch) report += '\n===== display test (last run this session) =====\n' + (c.display ?? 'Not run this session (Test tools, Display test).\n');
  c.emit(await c.host.saveLog('collection', report));
}
