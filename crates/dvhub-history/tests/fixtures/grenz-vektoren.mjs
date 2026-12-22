// Golden-Vektoren P12 aus Node 84694cce, die die Node-Testsuite nicht liefert (keine echten Daten, feste Zufallsfolge):
//  * history-tariff.js: Entlade-Klassen an den Klassengrenzen (Akku→Netz-Anteil knapp unter/über ganzen Prozent,
//    Gleitkomma-Fehler wie 0,29·100 = 28,999…) – addSlotToTariffSums und finalizeSelfUse.
//  * services/mispel/mispel-calc.js: Pauschal- und Abgrenzungsoption (alle Exporte).
//  * services/inverter-efficiency/storage.js: summarizeStorageRows, storageEfficiencyCapability (T12).
// Aufruf: node grenz-vektoren.mjs <node-dvhub-dir> <ausgabe-ordner>
// Format je Zeile: dvhub.vector/1 {"v","modul","fn","args","result","src"} (nur endliche Zahlen, kein undefined).
import fs from 'node:fs';
import path from 'node:path';

const [W, OUT] = process.argv.slice(2);
const ht = await import(`${W}/history-tariff.js`);
const mc = await import(`${W}/services/mispel/mispel-calc.js`);
const st = await import(`${W}/services/inverter-efficiency/storage.js`);

let seed = 0x5eed12;
const rnd = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (a) => a[Math.floor(rnd() * a.length)];
const r3 = (x) => Math.round(x * 1000) / 1000;
const clone = (v) => JSON.parse(JSON.stringify(v));
const line = (modul, fn, args, result) => JSON.stringify({ v: 1, modul, fn, args, result, src: "grenz-vektoren.mjs" });

// ── history-tariff: Entlade-Klassen ──────────────────────────────────────────────────────────────────────────────
const tariff = [];
// Anteile, deren ·100 in Gleitkomma knapp unter einer ganzen Zahl landet, und solche mit halben Prozent.
const ratios = [0.29, 0.57, 0.58, 0.07, 0.14, 0.28, 0.56, 0.115, 0.305, 0.495, 0.995, 0.5, 0, 1, 0.01, 0.999, 0.335, 0.665];
for (let run = 0; run < 8; run++) {
  const sums = ht.createTariffSums({ detail: true, withFee: run % 3 !== 0 });
  for (let i = 0; i < 16; i++) {
    const dc = pick([1, 0.5, 2, 0.1, 3.7, 1.3]);
    const ratio = pick(ratios);
    const btg = ratio * dc;
    const slot = {
      ts: new Date(Date.UTC(2026, 10, 2, 0, 15 * i)).toISOString(),
      localDate: '2026-11-02',
      importKwh: r3(rnd() * 0.5),
      importPriceKnown: rnd() > 0.1,
      userImportPriceCtKwh: r3(15 + rnd() * 25),
      marketPriceCtKwh: r3(-5 + rnd() * 20),
      tariffFlows: [r3(rnd()), r3(rnd() * 0.4), dc - btg, r3(rnd() * 0.6), r3(rnd() * 0.3), btg, r3(rnd() * 0.8)],
      loadKwh: r3(rnd() * 2),
      pvKwh: r3(rnd() * 2),
      batteryFlowsVrm: run % 4 === 3 && i % 2 === 0,
    };
    const before = clone(sums);
    ht.addSlotToTariffSums(sums, slot);
    tariff.push(line('history-tariff.js', 'addSlotToTariffSums', [before, slot], clone(sums)));
  }
  const delta = run % 2 ? r3(rnd() * 3 - 1.5) : null;
  tariff.push(line('history-tariff.js', 'finalizeSelfUse', [clone(sums.selfUse), { storedDeltaKwh: delta }],
    clone(ht.finalizeSelfUse(sums.selfUse, { storedDeltaKwh: delta }))));
  // Mit Speicherweg (T12): die Entlade-Klassen gehen in den Systemwirkungsgrad ein.
  const totals = st.summarizeStorageRows(storageRows(3 + run), { capacityKwhForDay: () => 10 });
  const storage = { capability: st.storageEfficiencyCapability({}), totals, secondBattery: run === 5 };
  tariff.push(line('history-tariff.js', 'finalizeSelfUse', [clone(sums.selfUse), { storedDeltaKwh: delta, storage: clone(storage) }],
    clone(ht.finalizeSelfUse(sums.selfUse, { storedDeltaKwh: delta, storage }))));
}

// ── storage.js: Summen und Messbarkeit ──────────────────────────────────────────────────────────────────────────
function storageRows(n) {
  return Array.from({ length: n }, (_, i) => {
    const ch = r3(2000 + rnd() * 8000), pv = r3(ch * rnd()), dis = r3(ch * (0.85 + rnd() * 0.1));
    return {
      day: `2026-11-${String(10 + i).padStart(2, '0')}`, charge_dc_wh: ch, pv_to_batt_wh: pv, conv_to_batt_wh: r3(ch - pv),
      ac_in_wh: r3((ch - pv) * (1.02 + rnd() * 0.1)), discharge_dc_wh: dis, ac_out_wh: r3(dis * (0.9 + rnd() * 0.06)),
      charge_all_wh: ch, discharge_all_wh: dis, converter_loss_wh: r3(rnd() * 900), soc_delta_pct: pick([r3(rnd() * 20 - 10), null, '3.5']),
      soc_intervals: pick([0, 100, 8640]), soc_seconds: pick([0, 86000]), seconds: pick([0, 86400, 80000]), samples: pick([100, 8640]),
    };
  });
}
const storageV = [];
for (let i = 0; i < 40; i++) {
  const rows = storageRows(Math.floor(rnd() * 6));
  if (i % 7 === 0) rows.push({ day: null, seconds: 10, charge_dc_wh: '5000' });
  const caps = pick(['10', 'stufen', 'keine']);
  const capFn = caps === '10' ? () => 10 : caps === 'stufen' ? (d) => (d < '2026-11-12' ? 7.7 : null) : null;
  storageV.push(line('services/inverter-efficiency/storage.js', 'summarizeStorageRows', [rows, caps], clone(st.summarizeStorageRows(rows, { capacityKwhForDay: capFn }))));
}
for (const cfg of [{}, { manufacturer: 'fronius' }, { manufacturer: 'sungrow' }, { manufacturer: 'sungrow', sungrow: { secondInverter: { host: ' 10.0.0.2 ' } } },
  { manufacturer: 'sungrow', sungrow: { secondInverter: { host: '  ' } } }, { manufacturer: 'deye-hp3' }, { manufacturer: 'dvhub-mqtt' },
  { manufacturer: 'goodwe' }, { manufacturer: '' }, { points: { selfConsumptionW: { enabled: false } } },
  { manufacturer: 'victron', points: { selfConsumptionW: { enabled: true } } }]) {
  storageV.push(line('services/inverter-efficiency/storage.js', 'storageEfficiencyCapability', [cfg], st.storageEfficiencyCapability(cfg)));
}

// ── mispel-calc ─────────────────────────────────────────────────────────────────────────────────────────────────
const mispel = [];
const m = (fn, args, result) => mispel.push(line('services/mispel/mispel-calc.js', fn, args, clone(result)));
for (const y of [2024, 2025, 2026, 2027, 2028, 2100]) m('daysInYear', [y], mc.daysInYear(y));
for (const [a, b] of [['2026-01-01', '2026-12-31'], ['2026-04-01', '2026-09-30'], ['2026-03-31', '2026-04-01'],
  ['2026-09-30', '2026-10-01'], ['2026-07-15', '2026-07-15'], ['2026-10-02', '2026-12-31'], ['2028-02-01', '2028-05-01']]) {
  m('periodDays', [a, b], mc.periodDays(a, b));
}
for (let i = 0; i < 40; i++) {
  const o = {
    kwp: pick([5, 9.9, 18, 29.7, 30, 30.01, 45]),
    storageKwh: pick([0, 5, 10, 77, null, -1]),
    ...(i % 3 === 0 ? {} : { tr: pick([365, 366, 200, 1, 183]), trs: pick([183, 100, 0, 1]), tk: pick([365, 366]) }),
  };
  m('pauschalLimits', [o], mc.pauschalLimits(o));
}
const changeSets = [
  [],
  [{ date: '2026-06-15', kwp: 20 }],
  [{ date: '2026-03-01', storageKwh: 10 }, { date: '2026-08-31', kwp: 25, storageKwh: null }, { date: '2026-03-01', kwp: 22 }],
  [{ date: '2025-12-31', kwp: 12 }, { date: '2026-12-31', kwp: 30 }, { date: 'kaputt' }, null],
  [{ date: '2026-01-01', storageKwh: 5 }, { date: '2026-11-30', storageKwh: '' }],
];
for (const year of [2025, 2026, 2027]) {
  for (const startDate of [null, '2026-01-01', '2026-05-10', '2027-01-01', '2026-12-31', 'x']) {
    for (const changes of changeSets) {
      const periods = mc.periodsForYear(year, { startDate, changes });
      m('periodsForYear', [year, { startDate, changes }], periods);
      for (const p of periods) {
        const stages = { '2026-01-01': 64, '2026-05-10': 77 };
        const storageKwhAt = (d) => stages[d] ?? null;
        for (const kwp of (periods.length > 1 ? [18, null, '29.5'] : [18])) {
          m('plantForPeriod', [p, { kwp, storageAt: stages, changes }], mc.plantForPeriod(p, { kwp, storageKwhAt, changes }));
        }
      }
    }
  }
}
const slot = (month) => {
  const price = pick([null, -3.2, 0, 0.01, 7.5, 20, -0.001]);
  const s = {
    month,
    importKwh: r3(pick([0, rnd() * 2, -0.1])),
    exportKwh: r3(pick([0, rnd() * 3, -0.2])),
    batteryChargeKwh: r3(pick([0, rnd() * 2])),
    batteryDischargeKwh: r3(pick([0, rnd() * 2])),
    priceCtKwh: price,
  };
  const aw = rnd();
  if (aw < 0.3) s.awZero = aw < 0.15;
  return s;
};
for (let i = 0; i < 30; i++) {
  const months = ['2026-01', '2026-02', '2026-03', '2026-11', '2026-12'];
  const slots = Array.from({ length: 5 + Math.floor(rnd() * 50) }, () => slot(pick(months)));
  if (i % 5 === 0) slots.push({ month: '', importKwh: 1, exportKwh: 1, priceCtKwh: 1 });
  m('sumPauschalSlots', [slots], mc.sumPauschalSlots(slots));
  m('abgrenzungMonths', [slots], mc.abgrenzungMonths(slots));
  const L = mc.pauschalLimits({ kwp: pick([10, 18, 29.7]), storageKwh: pick([5, 77, null]), tr: 200, trs: 100, tk: 365 });
  const sums = mc.sumPauschalSlots(slots);
  m('pauschalYearEnd', [L, sums], mc.pauschalYearEnd(L, sums));
}

fs.mkdirSync(OUT, { recursive: true });
fs.writeFileSync(path.join(OUT, 'history-tariff-grenzen.jsonl'), tariff.join('\n') + '\n');
fs.writeFileSync(path.join(OUT, 'mispel-calc.jsonl'), mispel.join('\n') + '\n');
fs.writeFileSync(path.join(OUT, 'storage-efficiency.jsonl'), storageV.join('\n') + '\n');
process.stderr.write(`history-tariff ${tariff.length}, mispel-calc ${mispel.length}, storage ${storageV.length}\n`);
