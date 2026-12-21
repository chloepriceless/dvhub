// Node-Seite der Import-Vektoren: createHistoryImportManager (history-import.js @84694cce) mit Attrappen für Abruf und
// Ablage über synthetische Szenarien (import-szenarien.json). Aufruf:
//   TZ=Europe/Berlin node import-node.mjs <node-dvhub-dir> <szenarien.json> <aus.json>
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [dir, inFile, outFile] = process.argv.slice(2);
const { createHistoryImportManager } = await import(pathToFileURL(path.join(dir, 'history-import.js')).href);
const scenarios = JSON.parse(fs.readFileSync(inFile, 'utf8'));
const out = [];

for (const s of scenarios) {
  const rec = { name: s.name, fetches: [], writes: [], jobs: [], waits: [], logs: [], ranges: [] };
  const queue = (s.fetch || []).map((f) => ({ ...f, used: false }));
  const mkFetch = (checked) => async (url, opts = {}) => {
    rec.fetches.push({ url, checked, headers: opts.headers || {} });
    const hit = queue.find((f) => !f.used && url.includes(f.match));
    if (!hit) {
      const e = new TypeError('fetch failed');
      e.cause = { code: 'ECONNREFUSED' };
      throw e;
    }
    hit.used = true;
    if (hit.fail) {
      const e = new TypeError(hit.fail.message);
      if (hit.fail.code) e.cause = { code: hit.fail.code };
      throw e;
    }
    const text = typeof hit.body === 'string' ? hit.body : JSON.stringify(hit.body);
    return { ok: hit.status >= 200 && hit.status < 300, status: hit.status, json: async () => JSON.parse(text) };
  };
  let jobId = 100;
  const store = {
    async writeSamples(rows) { rec.writes.push(rows); },
    async writeImportJob(job) { rec.jobs.push(job); jobId += 1; return jobId; },
    async listImportJobRanges(q) { rec.ranges.push(q); return s.ranges || []; },
    async getTelemetryBounds() { return s.bounds; },
    async listMissingPriceBuckets() { return s.missing; }
  };
  const realNow = Date.now;
  const nowMs = new Date(s.now).getTime();
  Date.now = () => nowMs;
  const RealDate = Date;
  globalThis.Date = class extends RealDate {
    constructor(...a) { if (a.length === 0) super(nowMs); else super(...a); }
    static now() { return nowMs; }
  };
  const m = createHistoryImportManager({
    store,
    getTelemetryConfig: () => s.telemetry,
    getEpexConfig: () => s.epex,
    fetchImpl: mkFetch(false),
    priceFetchImpl: mkFetch(true),
    waitImpl: async (ms) => { rec.waits.push(ms); },
    log: (ev, d, o) => rec.logs.push([ev, d, o?.severity]),
    scheduleImpl: () => null
  });
  const c = s.call;
  try {
    let r;
    if (c.fn === 'importFromConfiguredSource') r = await m.importFromConfiguredSource({ start: c.start, end: c.end, ...(c.interval !== undefined ? { interval: c.interval } : {}) });
    else if (c.fn === 'importSamples') r = await m.importSamples({ provider: c.provider, rows: c.rows, requestedFrom: c.requestedFrom ?? null, requestedTo: c.requestedTo ?? null, sourceAccount: c.sourceAccount ?? null });
    else if (c.fn === 'backfill') r = await m.backfillHistoryFromConfiguredSource({ mode: c.mode, now: s.now, ...(c.maxLookbackDays ? { maxLookbackDays: c.maxLookbackDays } : {}), ...(c.chunkDays ? { chunkDays: c.chunkDays } : {}) });
    else if (c.fn === 'prices') r = await m.backfillMissingPriceHistory({ bzn: c.bzn, start: c.start, end: c.end });
    rec.result = r;
  } catch (e) {
    rec.error = { message: e.message, code: e.code ?? null, status: e.status ?? 0 };
  } finally {
    globalThis.Date = RealDate;
    Date.now = realNow;
  }
  rec.status = m.getStatus();
  out.push(rec);
}
fs.writeFileSync(outFile, JSON.stringify(out));
console.log(`${out.length} Szenarien`);
