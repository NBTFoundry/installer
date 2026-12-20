// SPDX-License-Identifier: MPL-2.0
const OWN_CONNECTOR_ID = 220;
const OWN_FOCUS_IDS = new Set([32755, 32756, 32757, 32758]);
const AA_CONNECTOR_ID = 210;
const NBTAPP_CONNECTOR_ID = 211;
const INSPECT_MAX = 256 * 1024;
const INSPECT_SECONDS = 30;
const THIRD_PARTY_INSPECT_COMMAND =
  `for pair in ro:${PLUGINS} var:${VAR_PLUGINS}; do scope=\${pair%%:*}; base=\${pair#*:}; ` +
  'if test -d "$base" && test ! -L "$base"; then for d in "$base"/*; do test -e "$d" || test -L "$d" || continue; ' +
  'name=${d##*/}; case "$name" in NbtManager|.NbtManager.setup|.NbtManager.old|ActiveSeating|SecurityMenu) continue;; esac; ' +
  'echo "===PLUGIN $scope $name"; if test -L "$d"; then echo "===SYMLINK"; continue; fi; ' +
  'if test ! -d "$d"; then echo "===NOTDIR"; continue; fi; ' +
  'for f in "$d"/*.manifest; do if test -f "$f"; then echo "===MANIFEST"; cat "$f"; echo ""; fi; done; ' +
  'for f in "$d"/*.xml; do if test -f "$f"; then echo "===XML"; cat "$f"; echo ""; fi; done; ' +
  'for f in "$d"/*.p12 "$d"/*.p7b; do if test -f "$f"; then echo "===SIGNED"; break; fi; done; ' +
  'done; fi; done; ' +
  `if test -e ${OPT_AA} || test -L ${OPT_AA}; then echo "===COMPANION opt_aa"; fi; ` +
  `if test -e ${VAR_AA} || test -L ${VAR_AA}; then echo "===COMPANION var_aa"; fi; ` +
  `if test -e ${VAR_NBTAPP} || test -L ${VAR_NBTAPP}; then echo "===COMPANION var_nbtapp"; fi; ` +
  'echo "===END"';

function validThirdPartyPluginName(name) {
  return typeof name === 'string' && /^[A-Za-z0-9._-]{1,64}$/.test(name)
    && name !== '.' && name !== '..'
    && name !== 'NbtManager' && name !== '.NbtManager.setup' && name !== '.NbtManager.old'
    && name !== 'ActiveSeating' && name !== 'SecurityMenu';
}
function stripXmlComments(text) { return text.replace(/<!--[\s\S]*?-->/g, ''); }
function uniqueSortedNumbers(values) { return [...new Set(values)].sort((a, b) => a - b); }
function parseManifestConnectors(xml) {
  const clean = stripXmlComments(xml), ids = [];
  for (const connector of clean.matchAll(/<pluginAppConnector(?=[\s>/])[^>]*>([\s\S]*?)<\/pluginAppConnector\s*>/gi)) {
    for (const idMatch of connector[1].matchAll(/<id(?:\s[^>]*)?>\s*(\d+)\s*<\/id\s*>/gi)) {
      const value = Number(idMatch[1]);
      if (Number.isSafeInteger(value) && value <= 0xffffffff) ids.push(value);
    }
  }
  return uniqueSortedNumbers(ids);
}
function parseXmlFocusIds(xml) {
  const clean = stripXmlComments(xml), ids = [];
  for (const match of clean.matchAll(/(?:^|[^A-Za-z0-9_])entryButtonFocusID\s*=\s*(?:"(\d+)"|'(\d+)')/gi)) {
    const value = Number(match[1] ?? match[2]);
    if (Number.isSafeInteger(value) && value <= 0xffffffff) ids.push(value);
  }
  return uniqueSortedNumbers(ids);
}
function parseThirdParty(stdout) {
  const rawPlugins = [];
  let current = null, section = null, optAa = false, varAa = false, varNbtapp = false, sawEnd = false;
  for (const rawLine of String(stdout).split('\n')) {
    const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
    if (line === '===END') { if (current) rawPlugins.push(current); current = null; sawEnd = true; break; }
    if (line.startsWith('===PLUGIN ')) {
      if (current) rawPlugins.push(current);
      section = null;
      const space = line.indexOf(' ', 10);
      if (space < 0) return null;
      const scope = line.slice(10, space), name = line.slice(space + 1);
      if (scope !== 'ro' && scope !== 'var') return null;
      current = { scope, name, manifests: '', xmls: '', signed: false };
      continue;
    }
    if (line.startsWith('===COMPANION ')) {
      if (current) rawPlugins.push(current);
      current = null; section = null;
      const tag = line.slice(13);
      if (tag === 'opt_aa') optAa = true;
      else if (tag === 'var_aa') varAa = true;
      else if (tag === 'var_nbtapp') varNbtapp = true;
      else return null;
      continue;
    }
    if (line === '===SYMLINK' || line === '===NOTDIR') { section = null; continue; }
    if (line === '===SIGNED') { if (current) current.signed = true; section = null; continue; }
    if (line === '===MANIFEST') { section = 'manifest'; continue; }
    if (line === '===XML') { section = 'xml'; continue; }
    if (current && section === 'manifest') current.manifests += line + '\n';
    else if (current && section === 'xml') current.xmls += line + '\n';
  }
  if (!sawEnd) return null;
  const items = [];
  let groupedAa = false, groupedNbtapp = false;
  for (const raw of rawPlugins) {
    if (raw.signed || raw.name === 'NbtManager' || raw.name === '.NbtManager.setup' || raw.name === '.NbtManager.old'
      || raw.name === 'ActiveSeating' || raw.name === 'SecurityMenu') continue;
    const valid = validThirdPartyPluginName(raw.name);
    const base = raw.scope === 'var' ? VAR_PLUGINS : PLUGINS;
    const paths = valid ? [`${base}/${raw.name}`] : [];
    const connectorIds = parseManifestConnectors(raw.manifests);
    const focusIds = parseXmlFocusIds(raw.xmls);
    const idConflict = connectorIds.includes(OWN_CONNECTOR_ID) || focusIds.some(id => OWN_FOCUS_IDS.has(id));
    const isAa = raw.name === 'NbtAad' || connectorIds.includes(AA_CONNECTOR_ID);
    const isNbtapp = raw.name === 'NbtApp' || connectorIds.includes(NBTAPP_CONNECTOR_ID);
    if (valid && isAa && !groupedAa) {
      if (optAa) paths.push(OPT_AA);
      if (varAa) paths.push(VAR_AA);
      groupedAa = true;
    }
    if (valid && isNbtapp && !groupedNbtapp) {
      if (varNbtapp) paths.push(VAR_NBTAPP);
      groupedNbtapp = true;
    }
    const needsRestart = paths.some(p => p.startsWith(`${PLUGINS}/`) || p.startsWith(`${VAR_PLUGINS}/`));
    const needsRemount = paths.some(p => p.startsWith('/opt/'));
    const stopAgent = isNbtapp || paths.includes(VAR_NBTAPP);
    const runtimeConflict = isAa || isNbtapp || paths.some(p => p === OPT_AA || p === VAR_AA || p === VAR_NBTAPP);
    items.push({
      id: `plugin:${raw.scope}:${raw.name}`, kind: 'plugin', name: raw.name, location: raw.scope,
      paths, connectorIds, focusIds, idConflict, runtimeConflict, removable: valid, needsRestart, needsRemount, stopAgent,
    });
  }
  if (!groupedAa && (optAa || varAa)) {
    const paths = [];
    if (optAa) paths.push(OPT_AA);
    if (varAa) paths.push(VAR_AA);
    items.push({
      id: 'companion:aa', kind: 'companion', name: 'Standalone Android Auto', location: optAa ? 'ro' : 'data',
      paths, connectorIds: [], focusIds: [], idConflict: false, runtimeConflict: true,
      removable: true, needsRestart: false, needsRemount: optAa, stopAgent: false,
    });
  }
  if (!groupedNbtapp && varNbtapp) {
    items.push({
      id: 'companion:nbtapp', kind: 'companion', name: 'NBTApps', location: 'data',
      paths: [VAR_NBTAPP], connectorIds: [], focusIds: [], idConflict: false, runtimeConflict: true,
      removable: true, needsRestart: false, needsRemount: false, stopAgent: true,
    });
  }
  return { known: true, items };
}
function allowedThirdPartyPath(p) {
  if (p === OPT_AA || p === VAR_AA || p === VAR_NBTAPP) return true;
  if (p.startsWith(PLUGINS + '/')) return validThirdPartyPluginName(p.slice(PLUGINS.length + 1));
  if (p.startsWith(VAR_PLUGINS + '/')) return validThirdPartyPluginName(p.slice(VAR_PLUGINS.length + 1));
  return false;
}
function cleanThirdPartyCommand(items) {
  if (!Array.isArray(items) || items.length === 0) return null;
  if (items.some(item => !item || !item.removable || !Array.isArray(item.paths)
    || item.paths.length === 0 || !item.paths.every(allowedThirdPartyPath))) return null;
  const uniquePaths = [];
  for (const item of items) {
    for (const p of item.paths) {
      if (!uniquePaths.includes(p)) uniquePaths.push(p);
    }
  }
  if (uniquePaths.length === 0) return null;
  const stopAgent = items.some(item => item.stopAgent);
  const hasVarNbtapp = uniquePaths.includes(VAR_NBTAPP);
  const checks = uniquePaths.map(p => `test ! -e ${p} && test ! -L ${p}`).join(' && ');
  const rm = `rm -rf ${uniquePaths.join(' ')}; ${checks} && echo REMOVED`;
  if (stopAgent && hasVarNbtapp) {
    return `(slay nbtagent) >/dev/null 2>&1; rm -rf ${VAR_NBTAPP}/agent; (slay nbtagent) >/dev/null 2>&1; ${rm}`;
  }
  return stopAgent ? `(slay nbtagent) >/dev/null 2>&1; ${rm}` : rm;
}
function removeThirdPartyCommand(item) {
  return cleanThirdPartyCommand([item]);
}
async function inspectThirdParty(c) {
  const r = await c.execute(THIRD_PARTY_INSPECT_COMMAND, '', '', INSPECT_MAX, INSPECT_SECONDS);
  if (!completed(r)) throw failure();
  const status = parseThirdParty(r.stdout);
  if (!status) throw failure();
  return status;
}
async function checkThirdParty(c) {
  try { c.emit({ type: 'thirdParty', ...(await inspectThirdParty(c)) }); }
  catch { c.emit({ type: 'thirdParty', known: false, items: [] }); }
}
function validThirdPartyId(id) {
  if (id === 'companion:aa' || id === 'companion:nbtapp') return true;
  if (typeof id !== 'string') return false;
  if (id.startsWith('plugin:ro:')) return validThirdPartyPluginName(id.slice('plugin:ro:'.length));
  if (id.startsWith('plugin:var:')) return validThirdPartyPluginName(id.slice('plugin:var:'.length));
  return false;
}
async function executeThirdPartyRemoval(c, items, status) {
  const command = cleanThirdPartyCommand(items);
  if (!command) { c.emit({ type: 'thirdParty', ...status }); throw failure(); }
  const needsRemount = items.some(item => item.needsRemount);
  const needsRestart = items.some(item => item.needsRestart);
  const count = needsRemount ? 3 : 1;
  let remounted = false;
  let ok = false;
  try {
    if (needsRemount) {
      c.phase(0, count, 'Making the iDrive plugin folder writable');
      await c.step(remount(EVO), 'OK\n');
      remounted = true;
    }
    c.phase(needsRemount ? 1 : 0, count, 'Removing third-party files');
    await c.step(command, 'REMOVED\n', '', '', 120);
    ok = true;
  } finally {
    if (remounted) {
      c.phase(2, count, 'Making the iDrive plugin folder read-only again');
      try { await c.step(readOnly(EVO), 'OK\n'); }
      catch { c.note('Could not confirm that the plugin partition is read-only.'); }
    }
    await checkThirdParty(c);
  }
  if (ok && needsRestart) c.emit({ type: 'restartNeeded' });
}
async function removeThirdParty(c, id) {
  if (!validThirdPartyId(id)) throw failure();
  const status = await inspectThirdParty(c);
  const item = status.items.find(entry => entry.id === id);
  if (!item || !removeThirdPartyCommand(item)) { c.emit({ type: 'thirdParty', ...status }); throw failure(); }
  await executeThirdPartyRemoval(c, [item], status);
}
async function cleanThirdParty(c, text) {
  if (typeof text !== 'string' || !text) throw failure();
  const rawIds = text.split('\n');
  if (rawIds.length === 0 || rawIds.length > 64 || !rawIds.every(validThirdPartyId)) throw failure();
  const ids = [...new Set(rawIds)];
  const status = await inspectThirdParty(c);
  const matched = ids.map(id => status.items.find(entry => entry.id === id));
  if (matched.some(item => !item || !item.removable)) {
    c.emit({ type: 'thirdParty', ...status });
    throw failure();
  }
  await executeThirdPartyRemoval(c, matched, status);
}
