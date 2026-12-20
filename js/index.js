// SPDX-License-Identifier: MPL-2.0
return {
  host: 1,
  // The head units this core installs on: a host offers another's only when listed here.
  platforms: Object.keys(UNITS),
  create(host, emit) {
    const c = context(host, emit);
    return {
      // `platform`: the target event's (hosts from the original NBT's on); none means NBT Evo.
      async connected(platform) {
        c.unit = unitOf(platform);
        c.display = null; c.displayPicture = false; c.displaySeen = false;
        if (!c.unit) { c.note('This installer does not know this head unit: update the app.'); return; }
        await checkCoding(c);
        await checkScreen(c);
        if (c.unit === EVO && host.thirdPartyEvents) await checkThirdParty(c);
      },
      async install(file) {
        try { await installManager(c, file, false); emit({ type: 'installFinished', ok: true }); }
        catch { emit({ type: 'installFinished', ok: false }); }
      },
      async update(file) {
        try { await installManager(c, file, true); emit({ type: 'updateFinished', ok: true }); }
        catch { emit({ type: 'updateFinished', ok: false }); }
      },
      async tool(name, text) {
        try { await runTool(c, name, text); emit({ type: 'toolFinished', ok: true, text: 'Completed.' }); }
        catch { emit({ type: 'toolFinished', ok: false, text: 'The action did not complete. See the details.' }); }
      },
    };
  },
};
