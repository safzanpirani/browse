/*browse-handoff:remove*/(id) => {
  const latest = globalThis.__browseHandoffLatest;
  if (!latest || +id >= +latest.id) globalThis.__browseHandoffLatest = { id, ended: true };
  const s = (globalThis.__browseHandoffs || {})[id];
  if (s) s.remove(null);
  if (globalThis.__browseHandoffResults) delete globalThis.__browseHandoffResults[id];
  return true;
}
