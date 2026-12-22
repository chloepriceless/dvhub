// Node-Seite der Nachtrags-Vektoren (services/history-backfill/coverage.js und pv-ac.js @84694cce): Ablauf der
// Aufträge (Warteschlange, Pause, 24-h-Ruhe, Fehler, isDone) gegen eine Attrappen-Datenbank mit Drehbuch, dazu die
// SQL-Texte und Parameter. Aufgezeichnet je Lauf: Ergebnis, Abfragen (Name + Parameter), Protokoll, Rückrufe,
// isDone, Zahl der Uhr-Aufrufe. Nur erfundene Werte. Aufruf:
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node backfill-node.mjs <node-dvhub-dir> ../data/backfill-node.json
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [dir, outFile] = process.argv.slice(2);
const imp = (f) => import(pathToFileURL(path.join(dir, f)).href);
const cov = await imp('services/history-backfill/coverage.js');
const pva = await imp('services/history-backfill/pv-ac.js');

const out = {
  sql: {
    OPEN_DAYS: cov.OPEN_DAYS_SQL, META_TYPE: cov.META_TYPE_SQL, UPDATE_jsonb: cov.coverageUpdateSql('jsonb'), UPDATE_text: cov.coverageUpdateSql('text'),
    FIRST: pva.PV_AC_FIRST_RAW_SQL, PVAC_OPEN: pva.PV_AC_OPEN_DAYS_SQL, PVAC_INSERT: pva.PV_AC_INSERT_SQL,
  },
  params: cov.COVERAGE_UPDATE_PARAMS('A', 'B'),
  consts: { rescan: cov.COVERAGE_RESCAN_MS, factor: cov.COVERAGE_PAUSE_FACTOR },
  scenarios: [],
};
const NAMES = new Map([
  [cov.META_TYPE_SQL, 'META'], [cov.OPEN_DAYS_SQL, 'OPEN'], [cov.coverageUpdateSql('jsonb'), 'UPDATE'], [cov.coverageUpdateSql('text'), 'UPDATE'],
  [pva.PV_AC_FIRST_RAW_SQL, 'FIRST'], [pva.PV_AC_OPEN_DAYS_SQL, 'PVAC_OPEN'], [pva.PV_AC_INSERT_SQL, 'PVAC_INSERT'],
]);

async function run(sc) {
  let t = sc.start ?? 0;
  let nowCalls = 0;
  const now = () => { nowCalls += 1; if (sc.tick) t += sc.tick; return t; };
  const queues = Object.fromEntries(Object.entries(sc.responses || {}).map(([k, v]) => [k, [...v]]));
  const calls = [];
  const logs = [];
  const changed = [];
  const db = sc.noDb ? null : {
    async query(sql, params) {
      const name = NAMES.get(sql) || 'OTHER';
      calls.push({ name, sql: name === 'UPDATE' ? (sql === cov.coverageUpdateSql('jsonb') ? 'jsonb' : 'text') : undefined, params });
      if (sc.slow?.[name]) t += sc.slow[name];
      const q = queues[name];
      const r = q && q.length > 1 ? q.shift() : q?.[0];
      if (r?.error) throw new Error(r.error);
      return r || { rows: [], rowCount: 0 };
    },
  };
  let upstream = sc.upstream ?? true;
  const opts = { getDb: () => db, pushLog: (e, d) => logs.push({ e, d }), onDayUpdated: (f) => changed.push(f), now };
  const job = sc.kind === 'cov' ? cov.createCoverageBackfill(opts) : pva.createPvAcBackfill({ ...opts, upstreamDone: () => upstream });
  const steps = [];
  for (const st of sc.steps) {
    if (st.advance) t += st.advance;
    if ('upstream' in st) upstream = st.upstream;
    calls.length = 0; logs.length = 0; changed.length = 0; nowCalls = 0;
    const result = await job.runOnce();
    steps.push({ step: st, result, calls: [...calls], logs: [...logs], changed: [...changed], done: job.isDone(), nowCalls, t });
  }
  return steps;
}

const rowsOf = (...days) => ({ rows: days.map((day) => ({ day })) });
const scenarios = [
  { name: 'cov: je Lauf ein Tag, Kontroll-Scan, 24 h Ruhe', kind: 'cov', responses: { META: [{ rows: [{ data_type: 'jsonb' }] }], OPEN: [rowsOf('2026-11-02', '2026-11-01'), rowsOf()], UPDATE: [{ rowCount: 7 }] },
    steps: [{}, {}, {}, { advance: cov.COVERAGE_RESCAN_MS - 1 }, { advance: 1 }, { advance: cov.COVERAGE_RESCAN_MS }] },
  { name: 'cov: Pause nach 20 s Laufzeit', kind: 'cov', responses: { META: [{ rows: [{ data_type: 'jsonb' }] }], OPEN: [rowsOf('2026-11-03', '2026-11-02', '2026-11-01'), rowsOf()], UPDATE: [{ rowCount: 1 }] }, slow: { UPDATE: 20000 },
    steps: [{}, { advance: 199000 }, { advance: 1000 }, {}, { advance: 400000 }, { advance: 400000 }] },
  { name: 'cov: TEXT-Spalte, nichts geändert', kind: 'cov', responses: { META: [{ rows: [{ data_type: 'text' }] }], OPEN: [rowsOf('2026-11-05'), rowsOf()], UPDATE: [{ rowCount: 0 }] }, steps: [{}, {}] },
  { name: 'cov: Spaltentyp GROSS, leer, null', kind: 'cov', responses: { META: [{ rows: [{ data_type: 'JSONB' }] }], OPEN: [rowsOf('2026-01-31')], UPDATE: [{ rowCount: 2 }] }, steps: [{}] },
  { name: 'cov: Spaltentyp fehlt', kind: 'cov', responses: { META: [{ rows: [] }], OPEN: [rowsOf('2026-02-28')], UPDATE: [{ rowCount: 2 }] }, steps: [{}] },
  { name: 'cov: Spaltentyp null', kind: 'cov', responses: { META: [{ rows: [{ data_type: null }] }], OPEN: [rowsOf('2026-12-31')], UPDATE: [{ rowCount: 2 }] }, steps: [{}] },
  { name: 'cov: Fehler beim Spaltentyp, dann klappt es', kind: 'cov', responses: { META: [{ error: 'boom meta' }, { rows: [{ data_type: 'jsonb' }] }], OPEN: [rowsOf('2026-11-02')], UPDATE: [{ rowCount: 3 }] }, steps: [{}, {}, {}] },
  { name: 'cov: Fehler beim Suchen', kind: 'cov', responses: { META: [{ rows: [{ data_type: 'jsonb' }] }], OPEN: [{ error: 'boom open' }, rowsOf()] }, steps: [{}, {}, {}] },
  { name: 'cov: Fehler im UPDATE liest neu ein', kind: 'cov', responses: { META: [{ rows: [{ data_type: 'jsonb' }] }], OPEN: [rowsOf('2026-11-02', '2026-11-01')], UPDATE: [{ error: 'boom update' }, { rowCount: 4 }] }, steps: [{}, {}, {}, {}] },
  { name: 'cov: ohne Datenbank', kind: 'cov', noDb: true, steps: [{}, {}] },
  { name: 'cov: Uhr zählt je Aufruf (isDone)', kind: 'cov', start: 0, tick: 1000, responses: { META: [{ rows: [{ data_type: 'text' }] }], OPEN: [rowsOf('2026-10-01')], UPDATE: [{ rowCount: 3 }] }, steps: [{}, {}, {}, {}] },
  { name: 'cov: nichts offen, Uhr zählt', kind: 'cov', start: 5, tick: 7, responses: { META: [{ rows: [{ data_type: 'text' }] }], OPEN: [rowsOf()] }, steps: [{}, {}, { advance: cov.COVERAGE_RESCAN_MS }] },
  { name: 'cov: mehrere Tage, Uhr zählt, Pause', kind: 'cov', start: 1000, tick: 100, responses: { META: [{ rows: [{ data_type: 'jsonb' }] }], OPEN: [rowsOf('2026-03-01', '2026-02-28', '2026-02-27')], UPDATE: [{ rowCount: 9 }] }, slow: { UPDATE: 50 },
    steps: [{}, { advance: 1 }, { advance: 5000 }, { advance: 5000 }, { advance: 5000 }] },

  { name: 'pvac: ohne Rohwerte → fertig, dann Ruhe', kind: 'pvac', start: 1_800_000_000_000, responses: { FIRST: [{ rows: [{ first_day: null }] }] }, steps: [{}, {}, { advance: cov.COVERAGE_RESCAN_MS }] },
  { name: 'pvac: Zeile ohne Zeilen', kind: 'pvac', start: 1_800_000_000_000, responses: { FIRST: [{ rows: [] }] }, steps: [{}] },
  { name: 'pvac: Tage nacheinander, danach fertig', kind: 'pvac', start: 1_800_000_000_000, responses: { FIRST: [{ rows: [{ first_day: '2026-10-01' }] }], PVAC_OPEN: [rowsOf('2026-11-02', '2026-11-01')], PVAC_INSERT: [{ rowCount: 96 }] },
    steps: [{}, {}, {}, {}, { advance: cov.COVERAGE_RESCAN_MS }] },
  { name: 'pvac: Vorstufe läuft noch', kind: 'pvac', start: 1_800_000_000_000, upstream: false, responses: { FIRST: [{ rows: [{ first_day: '2026-10-01' }] }], PVAC_OPEN: [rowsOf('2026-11-02'), rowsOf()], PVAC_INSERT: [{ rowCount: 0 }] },
    steps: [{}, {}, { upstream: true }, { upstream: true }, { upstream: true }] },
  { name: 'pvac: Fehler im INSERT, Tag bleibt offen', kind: 'pvac', start: 1_800_000_000_000, responses: { FIRST: [{ rows: [{ first_day: '2026-10-01' }] }], PVAC_OPEN: [rowsOf('2026-11-02')], PVAC_INSERT: [{ error: 'boom insert' }, { rowCount: 5 }] },
    steps: [{}, {}, {}, {}] },
  { name: 'pvac: Fehler bei der ersten Abfrage', kind: 'pvac', start: 1_800_000_000_000, responses: { FIRST: [{ error: 'boom first' }, { rows: [{ first_day: '2026-10-01' }] }], PVAC_OPEN: [rowsOf()] }, steps: [{}, {}, {}] },
  { name: 'pvac: Uhr zählt, Pause', kind: 'pvac', start: 1_800_000_000_000, tick: 250, slow: { PVAC_INSERT: 400 }, responses: { FIRST: [{ rows: [{ first_day: '2026-09-15' }] }], PVAC_OPEN: [rowsOf('2026-11-03', '2026-11-02', '2026-11-01')], PVAC_INSERT: [{ rowCount: 11 }] },
    steps: [{}, {}, { advance: 20000 }, { advance: 20000 }, { advance: 20000 }] },
  { name: 'pvac: ohne Datenbank', kind: 'pvac', noDb: true, steps: [{}] },
];
for (const sc of scenarios) out.scenarios.push({ ...sc, trace: await run(sc) });
fs.writeFileSync(outFile, JSON.stringify(out, null, 1));
console.log('geschrieben', outFile, out.scenarios.length, 'Szenarien');
