// services/victron-gx/devices.js der gepinnten Referenz: scanGxServices, readEvcharger/readHeatpump/readAcload und der
// Dienst (scan → refresh → status) gegen eine Fake-GX. Je Fall: Anfragen in Reihenfolge, Ergebnis oder Fehlertext.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/victron-gx-devices.mjs > testdata/vectors/victron_gx_devices.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/victron-gx/devices.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const G = await import(path.join(REF, 'services/victron-gx/devices.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const hash = (seed, a) => { let h = (seed * 2654435761 + a * 40503) >>> 0; h ^= h >>> 13; h = Math.imul(h, 0x5bd1e995) >>> 0; return (h ^ (h >>> 15)) >>> 0; };
const text = (s, n) => { const b = Buffer.alloc(n * 2); Buffer.from(s, 'latin1').copy(b); return Array.from({ length: n }, (_, i) => b.readUInt16BE(i * 2)); };

// Fake-GX: units = { unitId: { kind, missing: [Adressen], words: { addr: wert } } }; sonst Ausnahme 2.
// silentUnits: keine Antwort (Zeitüberschreitung).
function fakeGx({ units = {}, silentUnits = [], seed = 1 }) {
  const log = [];
  const mbRequest = async (r) => {
    log.push({ host: r.host, port: r.port, unitId: r.unitId, fc: r.fc, address: r.address, quantity: r.quantity, timeoutMs: r.timeoutMs });
    if (silentUnits.includes(r.unitId)) throw new Error('modbus timeout');
    const u = units[r.unitId];
    const RANGES = { evcharger: [3800, 3850], heatpump: [5500, 5520], acload: [3900, 3950], grid: [2600, 2650] };
    const [lo, hi] = u ? RANGES[u.kind] : [0, -1];
    if (!u || r.address < lo || r.address + r.quantity > hi || (u.missing || []).some((a) => a >= r.address && a < r.address + r.quantity)) {
      throw new Error('modbus exception 2 (illegal data address)');
    }
    if (u.short === r.address) return [1];
    return Array.from({ length: r.quantity }, (_, i) => {
      const a = r.address + i;
      if (u.words && u.words[a] != null) return u.words[a];
      return hash(seed + r.unitId, a) & 0xffff;
    });
  };
  return { log, mbRequest };
}

const OPTS = { host: '127.0.0.1', port: 502, timeoutMs: 800 };
const out = { scans: [], readers: [], service: [] };

const SCANS = [
  { id: 'drei-geraete', units: { 3: { kind: 'acload' }, 40: { kind: 'evcharger' }, 41: { kind: 'heatpump' } }, range: [1, 50] },
  { id: 'stumm-ab-unit-5', units: { 2: { kind: 'evcharger' } }, silentUnits: [5, 6, 7, 8], range: [1, 10] },
  { id: 'erster-treffer', units: { 9: { kind: 'acload' }, 12: { kind: 'evcharger' } }, range: [1, 20], firstOnly: true },
  { id: 'netzzaehler-proben', units: { 31: { kind: 'grid' } }, range: [30, 40], probes: [{ kind: 'grid', address: 2616 }], firstOnly: true },
  { id: 'kurze-antwort', units: { 4: { kind: 'acload', short: 3900 } }, range: [1, 6] },
];
for (const sc of SCANS) {
  const gx = fakeGx(sc);
  const units = Array.from({ length: sc.range[1] - sc.range[0] + 1 }, (_, i) => sc.range[0] + i);
  let result, error = null;
  try { result = await G.scanGxServices(gx.mbRequest, { ...OPTS, units, ...(sc.probes ? { probes: sc.probes } : {}), firstOnly: !!sc.firstOnly }); } catch (e) { error = e.message; }
  out.scans.push({ id: sc.id, units, probes: sc.probes || null, firstOnly: !!sc.firstOnly, gx: sc, requests: gx.log, result: result ?? null, error });
}

const READ = [
  { id: 'wallbox-block', kind: 'evcharger', gx: { units: { 7: { kind: 'evcharger', words: { 3824: 2 } } }, seed: 3 } },
  { id: 'wallbox-fehler-status', kind: 'evcharger', gx: { units: { 7: { kind: 'evcharger', words: { 3824: 11, 3815: 0xffff } } }, seed: 4 } },
  { id: 'wallbox-ohne-block', kind: 'evcharger', gx: { units: { 7: { kind: 'evcharger', missing: [3814], words: { 3824: 5 } } }, seed: 5 } },
  { id: 'wallbox-nur-leistung', kind: 'evcharger', gx: { units: { 7: { kind: 'evcharger', missing: [3814, 3824, 3836] } }, seed: 6 } },
  { id: 'wallbox-unbekannter-status', kind: 'evcharger', gx: { units: { 7: { kind: 'evcharger', words: { 3824: 99, 3836: 0xffff, 3837: 0xffff } } }, seed: 7 } },
  { id: 'wallbox-stumm', kind: 'evcharger', gx: { silentUnits: [7] } },
  { id: 'waermepumpe', kind: 'heatpump', gx: { units: { 7: { kind: 'heatpump', words: { 5501: 3, 5506: 0xff38, 5507: 0xffff } } }, seed: 8 } },
  { id: 'waermepumpe-ohne-block', kind: 'heatpump', gx: { units: { 7: { kind: 'heatpump', missing: [5500] } }, seed: 9 } },
  { id: 'waermepumpe-zustand-unbekannt', kind: 'heatpump', gx: { units: { 7: { kind: 'heatpump', words: { 5501: 9, 5502: 0xffff, 5503: 0xffff } } }, seed: 10 } },
  { id: 'ac-last-32bit', kind: 'acload', gx: { units: { 7: { kind: 'acload', words: { 3924: 0xffff, 3925: 0xfc18 } } }, seed: 11 } },
  { id: 'ac-last-16bit', kind: 'acload', gx: { units: { 7: { kind: 'acload', missing: [3924, 3916], words: { 3901: 0xffff } } }, seed: 12 } },
  { id: 'ac-last-alles-leer', kind: 'acload', gx: { units: { 7: { kind: 'acload', missing: [3924], words: { 3900: 0xffff, 3901: 0xffff, 3902: 0xffff, 3916: 0xffff, 3917: 0xffff, 3918: 0xffff, 3919: 0xffff, 3920: 0xffff, 3921: 0xffff } } }, seed: 13 } },
];
const FN = { evcharger: G.readEvcharger, heatpump: G.readHeatpump, acload: G.readAcload };
for (const r of READ) {
  const gx = fakeGx(r.gx);
  let result = null, error = null;
  try { result = await FN[r.kind](gx.mbRequest, { ...OPTS, unitId: 7 }); } catch (e) { error = e.message; }
  out.readers.push({ id: r.id, kind: r.kind, gx: r.gx, requests: gx.log, result, error });
}

// Dienst: scan (mit Namen) → refresh → status; zweiter scan behält Namen; anderer Hersteller → nicht unterstützt.
const SVC = [
  { id: 'victron', cfg: { manufacturer: 'victron', victron: { host: '127.0.0.1', timeoutMs: 700 } },
    gx: { units: { 40: { kind: 'evcharger', words: Object.fromEntries(text('Garage', 8).map((w, i) => [3840 + i, w])) }, 100: { kind: 'acload', words: Object.fromEntries(text('  Sauna\0x', 8).map((w, i) => [3940 + i, w])) } }, seed: 20 } },
  { id: 'fremder-hersteller', cfg: { manufacturer: 'sma-speedwire', victron: { host: '127.0.0.1' } }, gx: {} },
  { id: 'ohne-host', cfg: { victron: {} }, gx: {} },
];
let clock = 1_765_000_000_000;
for (const sc of SVC) {
  const gx = fakeGx(sc.gx);
  const logs = [];
  const svc = G.createVictronGxDevices({ getCfg: () => sc.cfg, pushLog: (e, d) => logs.push({ e, d }) }, { getTransport: () => ({ type: 'modbus', mbRequest: gx.mbRequest }), now: () => clock });
  const steps = [];
  const r1 = await svc.scan();
  steps.push({ op: 'scan', result: r1, status: svc.status(), requests: gx.log.splice(0) });
  clock += 15000;
  await svc.refresh();
  steps.push({ op: 'refresh', status: svc.status(), requests: gx.log.splice(0) });
  clock += 15000;
  const r2 = await svc.scan();
  steps.push({ op: 'scan', result: r2, status: svc.status(), requests: gx.log.splice(0), findEvcharger: svc.findUnit('evcharger') });
  out.service.push({ id: sc.id, cfg: sc.cfg, gx: sc.gx, steps, logs });
}
process.stdout.write(JSON.stringify({ source: 'services/victron-gx/devices.js', refCommit, ...out }) + '\n');
