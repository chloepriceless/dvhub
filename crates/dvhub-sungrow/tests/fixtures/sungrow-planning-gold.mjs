// Node-Gold für die Sungrow-Planungssicht @84694cce (services/multi-gx/planning.js, energy-balance-battery.js).
const base = process.argv[2];
const P = await import(`${base}/services/multi-gx/planning.js`);
const E = await import(`${base}/services/energy-balance-battery.js`);
const now = Date.now();
const dev = (o = {}) => ({ vendor: 'sungrow', maxChargeWDevice: 10600, maxDischargeWDevice: 10600, bdcRatedW: 10000, minSocPctDevice: 10, maxSocPctDevice: 100, batteryCapacityLimitWh: 0, ...o });
const slave = (age, o = {}) => ({ online: true, updatedAt: now - age, socPct: 40, minSocPctDevice: 15, maxSocPctDevice: 95, maxChargeWDevice: 10600, maxDischargeWDevice: 8000, bdcRatedW: 10600, batteryCapacityLimitWh: 25600, ...o });
const sgCfg = (o = {}) => ({ manufacturer: 'sungrow', optimizer: { maxChargeW: 12000, maxDischargeW: 9000, batteryCapacityWh: 25600, hardFloorSocPct: 8 }, system: { power: { foo: 1 } }, sungrow: { secondInverter: { host: '192.0.2.51', aggregateTelemetry: true } }, ...o });
const S = [];
const sc = (name, cfg, state, ageMs) => S.push({ name, cfg, state, ageMs });
sc('master_allein', sgCfg({ sungrow: {} }), { victron: { soc: 50, minSocPct: 12, device: dev() } });
sc('zwei_wr_frisch', sgCfg(), { victron: { soc: 50, sungrowMasterSocPct: 60, minSocPct: 5, device: dev() }, sungrowSecond: slave(5000) }, 5000);
sc('zwei_wr_veraltet', sgCfg(), { victron: { soc: 50, sungrowMasterSocPct: 60, device: dev() }, sungrowSecond: slave(30000) }, 30000);
sc('zwei_wr_nicht_aggregiert', sgCfg({ sungrow: { secondInverter: { host: 'x', aggregateTelemetry: false } } }), { victron: { soc: 50, device: dev() }, sungrowSecond: slave(1000) }, 1000);
sc('unsicher_beide', sgCfg({ sungrow: { socFloorBufferPct: 3, secondInverter: { aggregateTelemetry: true, maxChargeW: 5000, batteryCapacityWh: 20000 } } }),
  { victron: { soc: 61, sungrowMasterSocPct: 60, sungrowMasterSocRawPct: 20, sungrowSocUncertain: { master: true }, device: dev({ minSocPctDevice: 5, maxSocPctDevice: 95 }) },
    sungrowSecond: slave(2000, { socUncertain: true, socPct: 50, socRawPct: 30 }) }, 2000);
sc('unsicher_roh_fehlt', sgCfg({ sungrow: {} }), { victron: { soc: 40, sungrowSocUncertain: { master: true }, device: dev() } });
sc('sungrow_ohne_geraetewerte', sgCfg({ sungrow: {} }), { victron: { soc: 33, device: { vendor: 'sungrow' } } });
sc('nur_vendor_ohne_kapazitaet', { optimizer: {}, sungrow: {} }, { victron: { soc: '45', device: dev({ batteryCapacityLimitWh: 12800 }) } });
sc('kapazitaet_null', { manufacturer: 'sungrow', optimizer: { batteryCapacityWh: 0 } }, { victron: { soc: 45, minSocPct: 20, device: dev() } });
sc('victron', { manufacturer: 'victron', optimizer: { batteryCapacityWh: 10000 } }, { victron: { soc: 70, socFloorPct: 64, minSocPct: 10 } });
sc('victron_ohne_soc', { manufacturer: 'victron' }, { victron: { soc: null } });
sc('identify_kind', { identify: { kind: 'sungrow' }, optimizer: { batteryCapacityWh: 9000, maxChargeW: '' } }, { victron: { soc: 0, device: { maxDischargeWDevice: 5000, minSocPctDevice: 0, maxSocPctDevice: 100 } } });
sc('puffer_gross', sgCfg({ sungrow: { socFloorBufferPct: 80, secondInverter: { aggregateTelemetry: true } } }), { victron: { soc: 90, device: dev() }, sungrowSecond: slave(100, { emergencyCharge: true }) }, 100);
const out = S.map(({ name, cfg, state, ageMs }) => {
  const ctx = { state, getCfg: () => cfg };
  const pc = P.planningCfg(ctx, cfg);
  return {
    name, cfg, state, ageMs: ageMs ?? null,
    planningCfg: pc === cfg ? null : pc,
    planningSocPct: P.planningSocPct(ctx) ?? null,
    floorSocPct: P.floorSocPct(ctx) ?? null,
    floorParts: P.planningSocFloorParts(ctx),
    minSocPct7: P.planningMinSocPct(ctx, 7) ?? null,
    energyBalanceBattery: E.energyBalanceBattery(ctx),
  };
});
// updatedAt relativ speichern (Rust setzt den Stempel aus dem eigenen „jetzt“).
for (const o of out) if (o.state.sungrowSecond) delete o.state.sungrowSecond.updatedAt;
console.log(JSON.stringify({ schema: 'dvhub.p07.planning-gold/1', node: '84694cce', quelle: 'scratchpad planning-gold.mjs: services/multi-gx/planning.js + services/energy-balance-battery.js', faelle: out }, null, 1));
