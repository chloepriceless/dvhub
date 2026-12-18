// Node-Aufnahme main-wallbox.js: state/loadpoints/setMode für feste Eingaben.
const root = process.argv[2];
const { createMainWallbox } = await import(`${root}/services/wallbox/main-wallbox.js`);
const S = [
  { name: 'evcc-lp2', cfg: { optimizer: { evEvccLoadpoint: 2 } }, lps: [{ id: 1, title: 'A' }, { id: 2, title: 'Garage', connected: true, charging: true, chargePowerW: 7250.6, vehicleSocPct: '55', vehicleRangeKm: 210.4, mode: 'pv', vehicleTitle: 'Zoe' }], modes: [['now', 0], ['bogus', 3]] },
  { name: 'evcc-leer', cfg: {}, lps: [], modes: [['pv', null]] },
  { name: 'evcc-nicht-verbunden', cfg: { evcc: { dashboardLoadpoint: 7 } }, lps: [{ id: '1', connected: false, vehicleSocPct: 40, chargePowerW: 'x', title: '' }], modes: [] },
  { name: 'goe-frisch', cfg: { wallbox: { type: 'goe' } }, fresh: { at: 1700000000000, connected: true, connectedKnown: true, charging: false, carState: 'connected', powerW: 0, currentA: 16, vehicleSocPct: null, raw: { frc: 1 } }, modes: [['off'], ['pv'], ['now'], ['MinPV'], ['x']] },
  { name: 'goe-alt', cfg: { wallbox: { type: 'goe' }, optimizer: { evPhases: 1, evMaxChargeW: 7400 } }, raw: { error: 'Zeitüberschreitung' }, modes: [['now']] },
  { name: 'keba-unbekannt', cfg: { wallbox: { type: 'keba' } }, fresh: { at: 5, connected: 'ja', connectedKnown: false, charging: true, raw: { mode: 'now', frc: 1 } }, modes: [] },
  { name: 'nicht-eingerichtet', cfg: { wallbox: { type: 'warp' } }, unconfigured: true, modes: [['off']] },
];
for (const s of S) {
  const calls = [];
  const adapter = s.unconfigured ? { isConfigured: () => false } : {
    isConfigured: () => true,
    stop: async () => { calls.push(['stop']); return { ok: true }; },
    release: async () => { calls.push(['release']); return { ok: true }; },
    charge: async (a, o) => { calls.push(['charge', a, o ?? null]); return { ok: true, a }; },
  };
  const evcc = { getLoadpoints: () => s.lps || [], setMode: async (lp, m) => { calls.push(['evcc', lp, m]); return { ok: true, lp, m }; } };
  const bridge = { manualMode: async (req) => { calls.push(['bridge', req.mode, req.loadpoint ?? null]); return req.command({ limited: true }); } };
  const mw = createMainWallbox({ getCfg: () => s.cfg, evccIntegration: evcc, chargerStatus: { fresh: () => s.fresh || null, raw: () => s.raw || null }, getAdapter: () => adapter, getBridge: () => bridge });
  const out = { name: s.name, state: mw.state(), loadpoints: mw.loadpoints(), modes: [] };
  for (const [m, lp] of s.modes) { calls.length = 0; const r = await mw.setMode(m, lp); out.modes.push({ m, lp: lp ?? null, r, calls: [...calls] }); }
  console.log(JSON.stringify({ ...s, out }));
}
