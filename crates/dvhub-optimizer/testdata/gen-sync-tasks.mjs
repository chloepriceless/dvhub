// Golden-Fälle für den OHM-Konfig-Abgleich (Node 84694cce, `eos-config-sync.js` `sync()`, Zweig isOhm, mit/ohne Auto (Fahrzeugliste als Eingabe),
// ohne Haushaltsgeräte, ohne gemessene WR-Kurve, ohne Mehr-GX/Sungrow). Die Aufgabenliste wird mit genau den
// Node-Bausteinen zusammengesetzt, die `sync()` aufruft (Zeilen 732–885), weil `sync()` selbst HTTP spricht.
//   node gen-sync-tasks.mjs <node-ref> <ausgabe.jsonl> [anzahl]
import fs from 'node:fs';
const ref = process.argv[2];
const out = process.argv[3];
const n = Number(process.argv[4] || 60);
const S = `${ref}/dvhub/services`;
const sync = await import(`${S}/optimizer/eos-config-sync.js`);
const ohm = await import(`${S}/optimizer/eos-ohmrakel.js`);
const bridge = await import(`${S}/optimizer/eos-forecast-bridge.js`);
const { getPowerLimits } = await import(`${S}/power-limits.js`);
const { victronLimitExtra } = await import(`${S}/grid-connection/index.js`);
const { eosPeakShavingTargetW } = await import(`${S}/peak-shaving/index.js`);

let seed = 4711;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const maybe = (v, p = 0.5) => (rnd() < p ? v : undefined);

const NOW = Date.parse('2026-12-09T05:07:13Z');
const lines = [];
for (let i = 0; i < n; i++) {
  const cfg = {
    updateChannel: pick(['dev', 'stable', undefined]),
    manufacturer: pick(['victron', 'victron', 'sungrow']),
    timeZone: pick(['Europe/Berlin', undefined]),
    optimizer: {
      roundTripEfficiency: pick([0.9, 0.85, 1.2, undefined, 0.8123, 1, 0]),
      batteryCapacityWh: pick([77000, 10240, undefined, 13500.5]),
      maxChargeW: pick([24000, 5000, undefined, 0, 3333.3]),
      maxDischargeW: pick([24000, 8000, undefined, 4100]),
      hardFloorSocPct: pick([5, 10, undefined, 0]),
      maxSocPct: pick([100, 95, undefined]),
      allowGridCharge: pick([true, false, undefined]),
      gridStorageOnly: maybe(true, 0.2),
      mispel: maybe({ mode: pick(['pauschal', 'abgrenzung', 'aus']) }),
      eosOptimizationIntervalSec: pick([900, 3600, 1800, undefined, 600]),
      eosEmsIntervalSec: pick([undefined, 900, 100, 9000]),
      tariff: maybe({ feedInMode: pick(['spot', 'fixed', 'SPOT']) }, 0.8),
      inverterMaxPowerW: pick([undefined, 27000, 15000]),
      gridExportLimitW: pick([undefined, 27000, 0, 12000]),
      controlHorizon: pick([undefined, 'auto', 'forecast']),
    },
    userEnergyPricing: maybe({ costs: { batteryBaseCtKwh: pick([3, 0, 7.123456789, undefined]) } }, 0.7),
    gridConnection: maybe({ limitKw: pick([28, 43.5, undefined]), marginW: pick([undefined, 500]), phaseLimitA: pick([undefined, 40]) }, 0.7),
    peakShaving: maybe({ enabled: pick([true, false]), gridImportLimitW: pick([20000, 15000, 500, undefined]), marginW: pick([undefined, 1000]) }, 0.6),
    system: maybe({ power: { inverterMaxPowerW: pick([30000, undefined]) } }, 0.3),
  };
  const state = {
    victron: pick([{}, { minSocPct: pick([7, 12, null]) }, { acInputLimitA: pick([32, 50, -1]), fieldUpdatedAt: { acInputLimitA: NOW - pick([1000, 600000]) }, minSocPct: 6 }]),
  };
  const peakTargetW = pick([undefined, undefined, 18000, 12345.6]);
  const gridShareLocked = rnd() < 0.2;
  // sync(), Zweig OHM (ctx.peakShaving.eosTargetW → peakTargetW, sonst eosPeakShavingTargetW(cfg)).
  const target = peakTargetW !== undefined ? peakTargetW : eosPeakShavingTargetW(cfg);
  const eosMinSocPct = sync.resolveEosMinSocPct(state.victron?.minSocPct, cfg.optimizer.hardFloorSocPct);
  const batteries = sync.buildEosBatteries(cfg, { minSocPct: eosMinSocPct });
  const inverters = sync.buildEosInverters(cfg, {
    curve: null, curveSupported: true, gridImportLimitSupported: true,
    gridConnectionExtra: { ...victronLimitExtra(state, NOW, cfg), evPlanned: true, peakShavingTargetW: target },
  });
  const optimization = sync.buildEosOptimization(cfg);
  const emsIntervalSec = sync.pickEmsIntervalSec(optimization.interval, cfg?.optimizer?.eosEmsIntervalSec);
  const directMarketing = String(cfg?.optimizer?.tariff?.feedInMode || 'fixed').toLowerCase() === 'spot';
  // Angemeldetes Auto (A-P09-15): Fahrzeugliste wie der Abgleich sie mit OHM-Fähigkeiten baut.
  const vehicles = rnd() < 0.4 ? sync.buildEosElectricVehicles({ ...cfg, optimizer: { ...cfg.optimizer, eosOptimizeEv: true, evCapacityWh: pick([60000, undefined]) } }, {
    supportsDeadline: true, supportsChargeStart: true, supportsSocValue: true,
    chargeStartAt: pick([null, new Date(NOW + 3600_000).toISOString()]),
    targets: pick([null, { minSocPct: 55, maxSocPct: 90, steps: [[60, 0.25], [80, 0.1]] }]), nowMs: NOW,
  }) : null;
  const tasks = [
    ...ohm.buildOhmDeviceTasks({ batteries, inverters, vehicles, directMarketing: directMarketing && !gridShareLocked, exportLimitW: getPowerLimits(cfg).limits.gridConnectionExportLimitW }).tasks,
    { section: 'devices/max_home_appliances', body: 0 },
    { section: 'devices/home_appliances', body: {} },
    ...ohm.buildOhmOptimizationTasks({ intervalSec: optimization.interval, tailHours: bridge.resolveEosTailHours(cfg) ?? bridge.EOS_DEFAULT_TAIL_HOURS }),
    { section: 'ems/interval', body: emsIntervalSec },
    { section: 'pvforecast/provider', body: 'PVForecastImport' },
    { section: 'load/provider', body: 'LoadImport' },
    { section: 'elecprice/provider', body: 'ElecPriceImport' },
    { section: 'measurement/historic_hours', body: sync.EOS_MEASUREMENT_HISTORIC_HOURS },
    { section: 'database/autosave_interval_sec', body: sync.EOS_AUTOSAVE_INTERVAL_SEC },
    { section: 'ems/mode', body: 'DISABLED' },
    { section: 'general/timezone_override', body: cfg?.timeZone || 'Europe/Berlin' },
    { section: 'feedintariff/provider', body: 'FeedInTariffImport' },
    { section: 'feedintariff/direct_marketing_enabled', body: directMarketing && !gridShareLocked },
  ];
  lines.push(JSON.stringify(JSON.parse(JSON.stringify({ cfg, state, now: NOW, peakTargetW: peakTargetW ?? null, gridShareLocked, vehicles, tasks }))));
}
fs.writeFileSync(out, `${lines.join('\n')}\n`);
console.log(`${lines.length} Fälle → ${out}`);
