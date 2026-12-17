// Nimmt die Wallbox-Treiber von Node @84694cce mit nachgebauten Boxen auf (HTTP-Attrappe nur auf 127.0.0.1,
// Modbus als Objekt). Ausgabe: je Szenario { name, trace, results } als JSON-Zeile.
import http from 'node:http';
import fs from 'node:fs';
const ROOT = process.argv[2];           // .../node-84694cce-08/dvhub
const SZEN = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'));
const PORT = Number(process.argv[4] || 30810);
const imp = (p) => import(`file://${ROOT}/${p}`);
const A = await imp('services/wallbox/adapters.js');
const mods = {
  keba: (await imp('services/wallbox/keba.js')).createKebaAdapter,
  heidelberg: (await imp('services/wallbox/heidelberg.js')).createHeidelbergAdapter,
  abl: (await imp('services/wallbox/abl.js')).createAblAdapter,
  bender: (await imp('services/wallbox/bender.js')).createBenderAdapter,
  charx: (await imp('services/wallbox/charx.js')).createCharxAdapter,
  peblar: (await imp('services/wallbox/peblar.js')).createPeblarAdapter,
  em2go: (await imp('services/wallbox/em2go.js')).createEm2goAdapter,
  daheimladen: (await imp('services/wallbox/em2go.js')).createDaheimladenAdapter,
  nexblue: (await imp('services/wallbox/nexblue.js')).createNexblueAdapter,
  salia: (await imp('services/wallbox/salia.js')).createSaliaAdapter,
  schneider: (await imp('services/wallbox/schneider.js')).createSchneiderAdapter,
  phoenix: (await imp('services/wallbox/phoenix.js')).createPhoenixAdapter,
  warp: (await imp('services/wallbox/warp.js')).createWarpAdapter,
  smartwb: (await imp('services/wallbox/smartwb.js')).createSmartwbAdapter,
  nrgkick: (await imp('services/wallbox/nrgkick.js')).createNrgkickAdapter,
  smartevse: (await imp('services/wallbox/smartevse.js')).createSmartevseAdapter,
};

let cur = null; // laufendes Szenario: { trace, http, cursor }
const server = http.createServer((req, res) => {
  let raw = '';
  req.on('data', (c) => { raw += c; });
  req.on('end', () => {
    let body = null;
    if (raw) { try { body = JSON.parse(raw); } catch { body = raw; } }
    cur.trace.push({ t: 'http', method: req.method, path: req.url, body, auth: req.headers.authorization || null, raw: raw || null });
    const key = `${req.method} ${req.url.split('?')[0] === req.url ? req.url : req.url}`;
    const list = cur.http[key];
    if (!list) { res.writeHead(404, { 'content-type': 'application/json' }); res.end('{}'); return; }
    const i = cur.cursor[key] || 0; cur.cursor[key] = i + 1;
    const r = list[Math.min(i, list.length - 1)];
    if (r.destroy) { req.socket.destroy(); return; }
    res.writeHead(r.status, { 'content-type': 'application/json' });
    res.end(r.json !== undefined ? JSON.stringify(r.json) : (r.text ?? ''));
  });
});
await new Promise((r) => server.listen(PORT, '127.0.0.1', r));

function fakeModbus(sc, clockRef) {
  const caps = sc.caps || { single: true, multiple: true, coil: true };
  const wcur = {};
  const conn = (o) => ({ host: o.host, port: o.port, unitId: o.unitId, timeoutMs: o.timeoutMs });
  const writeOutcome = (address) => {
    const list = sc.mb?.[`w:${address}`];
    if (!list) return;
    const i = wcur[address] || 0; wcur[address] = i + 1;
    const r = list[i];
    if (r && r.throw) throw new Error(r.throw);
  };
  const t = {
    type: 'tcp',
    async mbRequest(o) {
      cur.trace.push({ t: 'mb', op: 'read', ...conn(o), fc: o.fc, address: o.address, quantity: o.quantity });
      const r = sc.mb?.[`${o.fc}:${o.address}:${o.quantity}`];
      if (r === undefined) throw new Error('keine Antwort');
      if (r && r.throw) throw new Error(r.throw);
      return r;
    },
  };
  if (caps.single) t.mbWriteSingle = async (o) => { cur.trace.push({ t: 'mb', op: 'single', ...conn(o), address: o.address, value: o.value }); writeOutcome(o.address); };
  if (caps.multiple) t.mbWriteMultiple = async (o) => { cur.trace.push({ t: 'mb', op: 'multiple', ...conn(o), address: o.address, values: o.values }); writeOutcome(o.address); };
  if (caps.coil) t.mbWriteCoil = async (o) => { cur.trace.push({ t: 'mb', op: 'coil', ...conn(o), address: o.address, value: o.value }); writeOutcome(o.address); };
  return t;
}

function subst(v, host) {
  return JSON.parse(JSON.stringify(v).replaceAll('{URL}', `http://${host}`).replaceAll('{HOST}', host));
}

const out = [];
for (const sc of SZEN) {
  cur = { trace: [], http: sc.http || {}, cursor: {} };
  const clock = { t: 1_700_000_000_000 };
  const now = () => clock.t;
  const settings = subst(sc.settings, `127.0.0.1:${PORT}`);
  const transport = sc.noModbus ? null : fakeModbus(sc, clock);
  let a;
  if (sc.adapter === 'openevse') a = A.createOpenEvseAdapter(() => settings);
  else if (sc.adapter === 'goe') a = A.createGoeAdapter(() => settings);
  else if (sc.adapter === 'victron') a = A.createVictronEvcsAdapter(() => settings, { getVictron: () => sc.victron, getTransport: () => transport, isBlocked: () => sc.blocked === true, findUnit: () => sc.unit ?? null });
  else a = mods[sc.adapter](() => settings, { getTransport: () => transport, now });
  if (sc.readOnly) process.env.DVHUB_READ_ONLY = '1'; else delete process.env.DVHUB_READ_ONLY;
  const results = [];
  for (const c of sc.calls) {
    if (c.advance) { clock.t += c.advance; continue; }
    const args = c.a.map((x) => {
      if (x && typeof x === 'object' && Array.isArray(x.proceed)) {
        const seq = [...x.proceed];
        const last = seq[seq.length - 1];
        return { ...x, proceed: () => (seq.length ? seq.shift() : last) };
      }
      return x;
    });
    cur.trace.push({ t: 'call', m: c.m });
    let r;
    try {
      if (c.m === 'isConfigured') r = a.isConfigured();
      else if (c.m === 'identity') r = a.identity ? a.identity() : null;
      else if (c.m === 'dvhubState') r = await a.dvhubState({ currentAs: c.a[0] || [] });
      else if (c.m === 'limitState') r = await a.limitState({ limitA: c.a[0] });
      else if (c.m === 'unlimit') r = await a.unlimit({ origCurrentA: c.a[0] });
      else r = await a[c.m](...args);
    } catch (e) { r = { $throw: String(e?.message || e) }; }
    results.push({ m: c.m, r: r === undefined ? null : JSON.parse(JSON.stringify(r)) });
  }
  out.push({ name: sc.name, trace: cur.trace, results });
}
delete process.env.DVHUB_READ_ONLY;
server.close();
for (const o of out) process.stdout.write(JSON.stringify(o) + '\n');
