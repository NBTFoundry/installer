// SPDX-License-Identifier: MPL-2.0
return {
  host: 1,
  create(host, emit) {
    const c = context(host, emit);
    return {
      async connected() { await checkCoding(c); if (host.thirdPartyEvents) await checkThirdParty(c); },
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
