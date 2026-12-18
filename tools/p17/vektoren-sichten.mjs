// Prüfwerte P17 für die App-Sichten aus Node @84694cce:
//   cd ~/.worktrees/node-84694cce-17/dvhub && node ~/.worktrees/rs-17/tools/p17/vektoren-sichten.mjs > ~/.worktrees/rs-17/testdata/mobile/sichten.json
import path from 'node:path';
const base = process.cwd();
const { mobileIntegrationsView } = await import(path.join(base, 'services/mobile-link/integrations-view.js'));
const { mobileAutomationConfigView, parseMobileAutomationPatch } = await import(path.join(base, 'services/mobile-link/automation-view.js'));
const { resolvePlantBattery } = await import(path.join(base, 'market-automation-builder.js'));
const { buildCompactStatus } = await import(path.join(base, 'services/installer-portal-client.js'));
const { buildVictronAlarmsPayload } = await import(path.join(base, 'victron-alarms.js'));

const integ = [
  {},
  { timestamp: 1765200000000, mqtt: { enabled: true, connected: true, embedded: false, topicCount: 12, config: { passwordSet: true, host: '192.168.1.5' } },
    homeAssistant: { haDiscovery: true },
    tesla: { enabled: true, config: { name: 'Model Y' }, state: { lat: 52 }, lastUpdate: '2026-12-08T10:00:00Z' },
    victron: { host: '192.168.1.19', modelId: 'Cerbo GX', firmware: 'v3.50' },
    mid: { configured: true, firmware: 'fw 1.2 @ 10.0.0.5' },
    dveos: { enabled: true, active: false, primarySource: 'eos' },
    luox: { identifier: 'abc', firmware: 'http://x' }, loxone: { configured: true },
    devices: { total: 4, online: 3 },
    notifications: { enabled: true, providers: [{ name: 'ntfy', enabled: true }, { name: 'mail@x.de', enabled: true }, { name: '', enabled: false }, { name: 42, enabled: 'ja' }] },
    vrm: { enabled: true, vrmPortalId: 'c0619ab', vrmTokenSet: true },
    'forecast-providers': { solcast: { enabled: true, apiKeySet: true, siteIdSet: false }, pvnode: { enabled: true, apiKeySet: true, siteIdSet: true, nowcastEnabled: true } },
    evcc: { url: 'http://evcc.local:7070', reachable: true, loadpointCount: 2, wallboxType: 'easee', lastError: 'connect 10.0.0.9', charger: { reachable: true, connected: false, charging: 'nein', powerW: 3700.5, mode: 'pv', lastError: '' } },
    p14a: { available: true, active: true, source: 'eebus', limitW: 4200, pminW: 4200, devices: 2, relayEnabled: false },
    eebus: { enabled: true, status: 'connected', statusLabel: 'Verbunden mit fe80::1:2:3:4', gridPeer: true, gridConnected: true, gridStateLabel: 'Normal', devices: 1 },
    schedulable: { total: 3, deferrable: 1, modulating: 2, eosActive: true },
    pvstrings: { enabled: true, sourceCount: 2, groupCount: 1, lastSyncAt: 1765200000000, lastError: null, backfillRunning: false } },
  { mqtt: { topicCount: Infinity }, tesla: { lastUpdate: 'kein datum' }, evcc: { charger: [] }, devices: { total: '4' }, pvstrings: { lastSyncAt: '2026-12-08' } },
];
const autoCfg = [
  [{ enabled: true, searchWindowStart: '14:00', searchWindowEnd: '24:00', targetSlotCount: 4, maxDischargeW: -5000, minSocPct: 20, location: { latitude: 1 }, stages: [] }, {}],
  [{ enabled: 'ja', targetSlotCount: 2.5, maxDischargeW: 200000, minSocPct: 101 }, { optimizer: { maxDischargeW: 6000, inverterMaxPowerW: 8000 } }],
  [null, { optimizer: { maxDischargeW: -3000 } }],
  [{ targetSlotCount: null, searchWindowStart: '23:59' }, { optimizer: { inverterMaxPowerW: '7000' } }],
];
const autoPatch = [
  [{ enabled: false }, {}], [{ location: {} }, {}], [{ maxDischargeW: -1 }, { optimizer: { maxDischargeW: 1 } }], [{}, {}], [[], {}],
  [{ searchWindowStart: '24:00' }, {}], [{ targetSlotCount: 25 }, {}], [{ minSocPct: 50, enabled: true }, {}],
  [{ enabled: true, stages: [] }, {}], ['x', {}],
];
const now = Date.parse('2026-12-08T12:00:00.000Z');
const baseV = { soc: 63, batteryPowerW: -1200, pvTotalW: 3400, gridImportW: 100, gridExportW: 0, selfConsumptionW: 2300, gridSetpointW: 50, minSocPct: 10 };
const compact = [
  { cfg: {}, payload: { victron: baseV, meter: { ok: true }, costs: { netEur: 1.234, revenueEur: 2.005, costEur: '0.77' } }, ctrl: {} },
  { cfg: { manufacturer: 'sungrow', sungrow: { secondInverter: { host: 'x', ratioMasterPct: 60, batteryCapacityWh: 10000, pvKwp: 9.5 } } },
    payload: { victron: { soc: 50, sungrowMasterSocPct: 48, sungrowSecond: { online: true, socPct: 52, batteryPowerW: 300, pvPowerW: 900, bdcRatedW: 5000, strategyCharge: 'ratio' }, freeze: { active: true } },
      meter: { ok: false }, schedule: { lastWrite: { gridSetpointW: { value: '-200' }, minSocPct: { value: null } } } },
    ctrl: { discretionaryWritesPaused: false, sungrowEms: { controlMode: 'forced', owns: true, heartbeatSupported: true, decision: { split: { strategy: 'ratio', masterW: 1000, slaveW: 700 } },
      forcedGuard: { v: 1, at: '2026-12-08T11:59:00Z', heartbeat: { dataOk: true, runOk: false, failingSince: null, alarm: false }, lastRelease: { at: '2026-12-08T11:00:00Z', ageS: 3600.4, modeWritten: true }, lastFallback: { cause: 'watchdog', at: '2026-12-08T10:00:00Z' } } } } },
  { cfg: { manufacturer: 'fronius', dvControl: { zeroFeedIn: { enabled: true }, enabled: false }, dvInterface: { profile: 'luox' }, meterSource: { mode: 'external', label: '  Zähler  ' } },
    payload: { victron: { soc: 80 }, meter: {}, p14a: { active: true, source: 'relay', limitW: 4200, n: 2, relay: { enabled: true, level: 1, activeWhen: 1 }, devices: [{ kind: 'wp', name: '', powerW: 3000, controllable: true }] },
      eebus: { enabled: true, status: 'ok', grid: { connected: true }, lpc: { state: 'active', limitW: 4200 } } },
    ctrl: { forcedOff: true, offUntil: 1765200000000, negativePriceActive: true, eebusProductionBlock: true } },
  { cfg: { controlWrite: { gridSetpointW: { enabled: true, emulate: 'huawei-sun2000' } }, multiGx: { host: '10.0.0.2', batteryCapacityWh: 5000 } },
    payload: { victron: { soc: 30, gridSetpointW: null }, multiGx: { enabled: true, online: true, setpointW: 500, sharePct: 40.6, socPct: 70 } },
    ctrl: { dvLimitPct: 60, dvLimitUntil: '2026-12-08T13:00:00Z', batteryActuators: { 'huawei-sun2000': { owns: true, error: 'foreign_control x' } }, discretionaryWritesPaused: true } },
];
const compactOut = compact.map((c) => {
  const v = c.payload.victron || {};
  const alarms = buildVictronAlarmsPayload ? buildVictronAlarmsPayload(v.alarms, now, undefined) : { active: [], severity: 0, stale: false };
  const payload = { ...c.payload, ctrl: c.ctrl };
  const ctx = {
    getCachedRuntimeStatusPayload: () => payload,
    getCfg: () => c.cfg,
    state: { ctrl: c.ctrl },
    supportTunnel: { liteStatus: () => ({ open: false }) },
    getAppVersion: () => ({ versionLabel: '1.1.0-test' }),
  };
  return { cfg: c.cfg, payload: { ...payload, victronAlarms: alarms, supportTunnel: { open: false } }, now, out: buildCompactStatus(ctx, now) };
});
console.log(JSON.stringify({
  integrations: integ.map((i) => ({ in: i, out: mobileIntegrationsView(i) })),
  automationView: autoCfg.map(([c, cfg]) => ({ config: c, cfg, out: mobileAutomationConfigView(c, resolvePlantBattery(cfg)) })),
  automationPatch: autoPatch.map(([b, cfg]) => ({ body: b, cfg, out: parseMobileAutomationPatch(b, resolvePlantBattery(cfg)) })),
  compact: compactOut,
}, null, 1));
