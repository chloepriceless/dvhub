const { batteryTelemetry } = await import(process.argv[2] + '/dvhub/services/inverter/battery-actuators.js');
const now = 1796749410000;
const fu = (t) => ({ batteryPowerW: t, pvPowerW: t, selfConsumptionW: t, soc: t });
const v = (o = {}) => ({ batteryPowerW: -1200, pvPowerW: 3400, selfConsumptionW: 900, soc: 61.5, fieldUpdatedAt: fu(now - 1000), ...o });
const meter = (o = {}) => ({ ok: true, grid_total_w: 1500, updatedAt: now - 2000, ...o });
const cases = {
  frisch_bezug_plus: [{ victron: v(), meter: meter() }, { gridPositiveMeans: 'grid_import' }, 20000],
  frisch_vorgabe_minus: [{ victron: v(), meter: meter() }, {}, 20000],
  feld_zu_alt: [{ victron: v({ fieldUpdatedAt: { ...fu(now - 1000), soc: now - 20001 } }), meter: meter() }, {}, 20000],
  grenze_genau: [{ victron: v({ fieldUpdatedAt: fu(now - 20000) }), meter: meter({ updatedAt: now - 20000 }) }, {}, 20000],
  leer_und_text: [{ victron: v({ soc: '', pvPowerW: '3400', batteryPowerW: null }), meter: meter() }, {}, 20000],
  ohne_zeitstempel: [{ victron: v({ fieldUpdatedAt: { soc: now } }), meter: meter({ updatedAt: 0 }) }, {}, 20000],
  eingefroren: [{ victron: v({ freeze: { active: true } }), meter: meter() }, {}, 20000],
  widerspruch: [{ victron: v({ sourceMismatch: { active: true } }), meter: meter() }, {}, 20000],
  zaehler_fehler: [{ victron: v(), meter: meter({ ok: false }) }, {}, 20000],
  zaehler_mqtt_aelter: [{ victron: v(), meter: meter({ updatedAt: now - 100, sourceAt: now - 30000 }) }, {}, 20000],
  kurze_grenze: [{ victron: v(), meter: meter() }, {}, 1500],
  nichts: [{}, {}, 20000],
};
const out = {};
for (const [k, [state, cfg, maxAgeMs]] of Object.entries(cases)) out[k] = { state, cfg, maxAgeMs, now, want: batteryTelemetry(state, cfg, { now, maxAgeMs }) };
console.log(JSON.stringify(out));
