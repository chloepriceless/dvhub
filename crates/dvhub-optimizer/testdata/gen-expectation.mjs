// Golden-Fälle für buildOhmExpectation (Node 84694cce): der Hook verwarf sie (Objekt-Mutation beim Wiederabspielen).
import fs from 'node:fs';
const ref = process.argv[2];
const out = process.argv[3];
const m = await import(`${ref}/dvhub/services/optimizer/eos-ohmrakel.js`);
const vec = fs.readFileSync(process.argv[4], 'utf8').trim().split('\n').map((l) => JSON.parse(l));
const deviceArgs = vec.filter((v) => v.fn === 'buildOhmDeviceTasks').map((v) => v.args[0]);
const appliances = vec.find((v) => v.fn === 'ohmHomeAppliances')?.args[0] ?? {};
const extras = [
  [],
  [{ section: 'feedintariff/direct_marketing_enabled', body: true }, { section: 'ems/mode', body: 'OPTIMIZATION' }],
  [{ section: 'general/timezone_override', body: 'Europe/Berlin' }, { section: 'elecprice/provider', body: 'ElecPriceImport' },
    { section: 'load/provider_settings', body: { LoadImport: null, nested: { a: 1, b: [1, 2] } } },
    { section: 'pvforecast/planes', body: [{ surface_azimuth: 180, peakpower: 18 }] },
    { section: 'measurement/historic_hours', body: 48 }, { section: 'database/autosave_interval_sec', body: 10 },
    { section: 'ems/interval', body: 900 }, { section: 'ems/notify_url', body: 'http://x' }],
  [{ section: 'devices/home_appliances', body: m.ohmHomeAppliances(appliances) }, { section: 'devices/max_home_appliances', body: 3 },
    { section: 'optimization/horizon_hours', body: 34 }, { section: 'feedintariff/provider', body: undefined }],
];
const enc = (k, v) => (v === undefined ? { $undefined: true } : (typeof v === 'number' && !Number.isFinite(v) ? { $num: String(v) } : v));
const lines = [];
deviceArgs.forEach((a, i) => {
  const extra = extras[i % extras.length];
  const tasks = [...m.buildOhmDeviceTasks(a).tasks, ...m.buildOhmOptimizationTasks({ intervalSec: 900, tailHours: 24 }), ...extra];
  const snapshot = JSON.stringify(tasks); // undefined fällt weg = fehlt (Rust: None)
  const expectation = m.buildOhmExpectation(tasks);
  if (JSON.stringify(tasks) !== snapshot) throw new Error('buildOhmExpectation verändert seine Eingabe');
  const again = JSON.stringify(m.buildOhmExpectation(JSON.parse(snapshot)), enc);
  if (again !== JSON.stringify(expectation, enc)) throw new Error(`Fall ${i}: nicht stabil nach JSON-Rundreise`);
  lines.push(JSON.stringify({ case: i, tasks: JSON.parse(snapshot), expectation: JSON.parse(JSON.stringify(expectation, enc)) }));
});
fs.writeFileSync(out, lines.join('\n') + '\n');
console.log(`${lines.length} Fälle`);
