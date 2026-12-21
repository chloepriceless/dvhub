// Node-Aufnahme openWB: Modus pro (HTTP-Attrappe auf 127.0.0.1) und secondary (MQTT-Attrappe über deps.mqttConnect).
import http from 'node:http';
import fs from 'node:fs';
const [root, szenFile, port] = [process.argv[2], process.argv[3], Number(process.argv[4])];
const { createOpenWbAdapter, _resetOpenWbConnections } = await import(`${root}/services/wallbox/openwb.js`);
const HOST = `127.0.0.1:${port}`;
const szen = JSON.parse(fs.readFileSync(szenFile, 'utf8').replaceAll('{HOST}', HOST));
let trace = []; let table = {}; const cursor = {};
const srv = http.createServer((req, res) => {
  let body = '';
  req.on('data', (c) => { body += c; });
  req.on('end', () => {
    const key = `${req.method} ${req.url}`;
    trace.push({ t: 'http', method: req.method, path: req.url, body: body === '' ? null : body });
    const list = table[key];
    if (!list) { res.writeHead(404); return res.end('{}'); }
    const i = cursor[key] = (cursor[key] ?? -1) + 1;
    const r = list[Math.min(i, list.length - 1)];
    res.writeHead(r.status, { 'content-type': 'application/json' });
    res.end(r.json !== undefined ? JSON.stringify(r.json) : r.text);
  });
});
await new Promise((r) => srv.listen(port, '127.0.0.1', r));
for (const sc of szen) {
  trace = []; table = sc.http || {}; for (const k of Object.keys(cursor)) delete cursor[k];
  let now = 1_700_000_000_000;
  const handlers = {};
  const client = {
    connected: false,
    on: (ev, f) => { handlers[ev] = f; },
    subscribe: (t) => trace.push({ t: 'sub', topic: t }),
    publish: (topic, payload, opts, cb) => { trace.push({ t: 'pub', topic, payload }); cb(null); },
    end: () => {},
  };
  const deps = { now: () => now, mqttConnect: (url, opts) => { trace.push({ t: 'connect', url }); return client; } };
  const a = createOpenWbAdapter(() => sc.settings, deps);
  const results = [];
  for (const [m, x, y] of sc.steps) {
    let r;
    if (m === 'mqttConnect') { client.connected = true; handlers.connect?.(); continue; }
    if (m === 'mqttMsg') { handlers.message?.(x, Buffer.from(y)); continue; }
    if (m === 'advance') { now += x; continue; }
    trace.push({ t: 'call', m });
    if (m === 'isConfigured') r = a.isConfigured();
    else if (m === 'charge') r = await a.charge(x);
    else if (m === 'dvhubState') r = await a.dvhubState({ currentAs: x });
    else r = await a[m]();
    results.push({ m, r });
  }
  console.log(JSON.stringify({ name: sc.name, trace, results }));
  _resetOpenWbConnections();
}
srv.close();
