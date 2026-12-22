// Vektoren für Node `schedule-runtime.js` (P02). Der P2-Hook zieht dieses Modul nicht; hier ruft ein eigener,
// deterministischer Generator jeden Export mit Hand- und Zufallsfällen auf und schreibt {fn, args, result} je Zeile.
//
//   /opt/homebrew/opt/node@22/bin/node crates/dvhub-control/tools/schedule-runtime-vectors.mjs \
//       ~/.worktrees/node-84694cce/dvhub > crates/dvhub-control/tests/data/schedule-runtime.jsonl
//
// Nur lesen im Node-Worktree; keine Netz-, Datei- oder Uhr-Zugriffe.
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const root = process.argv[2];
if (!root) { console.error('Pfad zum Node-dvhub-Ordner fehlt'); process.exit(2); }
const m = await import(pathToFileURL(path.join(root, 'schedule-runtime.js')).href);

let seed = 0x2b0d1e5;
const rnd = () => { seed = (seed * 1103515245 + 12345) >>> 0; return seed / 2 ** 32; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const out = [];
const rec = (fn, args) => {
  const clone = JSON.parse(JSON.stringify(args));
  const result = m[fn](...args);
  out.push(JSON.stringify({ fn, args: clone, result: result === undefined ? null : result }));
};

const times = ['00:00', '0:00', '6:00', '06:00', '7:05', '12:30', '22:00', '23:59', '24:00', '7:5', '007:00', ' 7:00', 'ab:cd', '', '12:60', '9:30'];
for (const t of [...times, null, 5, true, {}]) rec('parseHHMM', [t]);

const targets = ['gridSetpointW', 'chargeCurrentA', 'feedExcessDcPv', 'dcExportMode', 'minSocPct'];
const sources = [undefined, 'manual', 'forecast_optimizer', 'small_market_automation'];
function rule(i) {
  const r = {};
  const keys = ['id', 'target', 'start', 'end', 'value', 'enabled', 'source', '_wasActive', 'days', 'oneTime', 'stopSocPct', 'optimizer', '_note'];
  for (const k of keys) {
    if (rnd() < 0.25 && k !== 'start' && k !== 'end' && k !== 'target') continue;
    switch (k) {
      case 'id': r.id = rnd() < 0.1 ? undefined : `r${Math.floor(rnd() * 6)}`; break;
      case 'target': r.target = pick(targets); break;
      case 'start': case 'end': r[k] = rnd() < 0.08 ? pick(['x', '25:00', null]) : `${Math.floor(rnd() * 24)}:${pick(['00', '15', '30', '45'])}`; break;
      case 'value': r.value = pick([0, -40, -2000, 1500, 1, 1.0, '3000', 16.5]); break;
      case 'enabled': r.enabled = pick([true, false, undefined, 0, 'yes']); break;
      case 'source': { const s = pick(sources); if (s !== undefined) r.source = s; break; }
      case '_wasActive': r._wasActive = pick([true, false, 1]); break;
      case 'days': r.days = [1, 2]; break;
      case 'oneTime': r.oneTime = pick([true, false]); break;
      case 'stopSocPct': r.stopSocPct = pick([20, 50, '30', null, 'x', 0]); break;
      case 'optimizer': r.optimizer = pick(['eos', 'internal']); break;
      case '_note': r._note = 'n'; break;
    }
    if (r[k] === undefined) delete r[k];
  }
  return r;
}
const rules = (n) => Array.from({ length: n }, (_, i) => (rnd() < 0.05 ? pick([null, 7, 'x']) : rule(i)));

for (let i = 0; i < 300; i++) rec('scheduleMatch', [rule(i), Math.floor(rnd() * 1440)]);
rec('scheduleMatch', [null, 10]);
rec('scheduleMatch', [{ start: '10:00', end: '10:00' }, 600]);

for (let i = 0; i < 150; i++) {
  const live = rules(Math.floor(rnd() * 6));
  // eingehende Regeln: teils Kopien der laufenden (gleicher Inhalt, anders sortiert, ohne _wasActive), teils neu
  const incoming = live.filter((r) => r && typeof r === 'object' && rnd() < 0.6).map((r) => {
    const c = Object.fromEntries(Object.entries(r).reverse());
    if (rnd() < 0.5) delete c._wasActive;
    if (rnd() < 0.2) c.value = 999;
    if (rnd() < 0.3 && c.enabled === true) delete c.enabled;
    return c;
  }).concat(rules(Math.floor(rnd() * 3)));
  rec('adoptWasActiveMarkers', [live, incoming]);
  rec('mergeLoadedScheduleRules', [live, incoming.filter((r) => r === null || typeof r !== 'object' || !Array.isArray(r))]);
}
rec('adoptWasActiveMarkers', [null, null]);
rec('mergeLoadedScheduleRules', [null, null]);
rec('mergeLoadedScheduleRules', [[{ source: 'forecast_optimizer', id: 'p1' }], [{ id: 'm1' }]]);

for (let i = 0; i < 80; i++) rec('sanitizePersistedScheduleRules', [rules(Math.floor(rnd() * 6))]);
rec('sanitizePersistedScheduleRules', [null]);

for (let i = 0; i < 200; i++) rec('autoDisableExpiredScheduleRules', [rules(Math.floor(rnd() * 6)), Math.floor(rnd() * 1440)]);
rec('autoDisableExpiredScheduleRules', [null, 0]);

const socs = [null, '', 'x', 0, 19.5, 20, 30, 50, 80, '45', undefined];
for (let i = 0; i < 250; i++) {
  const arg = { rules: rules(Math.floor(rnd() * 6)), nowMin: Math.floor(rnd() * 1440), batterySocPct: pick(socs) };
  if (rnd() < 0.3) arg.socStale = pick([true, false]);
  if (arg.batterySocPct === undefined) delete arg.batterySocPct;
  rec('autoDisableStopSocScheduleRules', [arg]);
}
rec('autoDisableStopSocScheduleRules', [{ rules: null, nowMin: 0 }]);

process.stdout.write(out.join('\n') + '\n');
