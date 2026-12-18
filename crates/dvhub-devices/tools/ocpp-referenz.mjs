// Spielt ocpp-skript.json gegen die Node-Zentrale @84694cce (nur 127.0.0.1) und schreibt Rahmen, Ergebnisse, Protokoll.
import fs from 'node:fs';
const ROOT = process.argv[2];
const SK = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'));
const PORT = Number(process.argv[4] || 30820);
const { createOcppServer } = await import(`file://${ROOT}/services/wallbox/ocpp-server.js`);
const { createOcppAdapter } = await import(`file://${ROOT}/services/wallbox/ocpp.js`);
const { WebSocket } = await import(`file://${ROOT}/node_modules/ws/wrapper.mjs`);
const NOW = 1_700_000_123_456;
const logs = [];
const ctx = { getCfg: () => ({ ocpp: { enabled: true, host: '127.0.0.1', port: PORT } }), pushLog: (e, d) => logs.push({ e, d }), state: { ctrl: {} } };
const server = createOcppServer(ctx, { now: () => NOW, callTimeoutMs: 1500 });
await server.start();
const adapter = createOcppAdapter(() => ({}), { getServer: () => server });
const out = [];
let ws = null;
const waiting = new Map();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
for (const st of SK.steps) {
  if (st.connect) {
    ws = new WebSocket(`ws://127.0.0.1:${PORT}${st.connect}`, 'ocpp1.6');
    ws.on('message', (raw) => {
      const m = JSON.parse(String(raw));
      out.push({ frame: m });
      if (m[0] === 2) {
        const a = SK.answers[m[2]];
        if (a) ws.send(JSON.stringify(a[0] === 3 ? [3, m[1], a[1]] : [4, m[1], a[1], a[2], {}]));
      } else { const w = waiting.get(m[1]); if (w) { waiting.delete(m[1]); w(); } }
    });
    await new Promise((r) => ws.once('open', r));
    out.push({ connected: ws.protocol });
  } else if (st.send) {
    if (typeof st.send === 'string') { ws.send(st.send); await sleep(50); continue; }
    const p = new Promise((r) => { waiting.set(st.send[1], r); setTimeout(r, 1500); });
    ws.send(JSON.stringify(st.send));
    await p;
  } else if (st.settle) await sleep(st.settle);
  else if (st.adapter) {
    let r;
    if (st.adapter === 'identity') r = adapter.identity();
    else r = await adapter[st.adapter](...(st.a || []));
    out.push({ adapter: st.adapter, r });
  } else if (st.call) out.push({ call: st.call[1], r: await server.callAction(...st.call) });
  else if (st.view) out.push({ view: { list: server.list(), status: server.status() } });
  else if ('readOnly' in st) { if (st.readOnly) process.env.DVHUB_READ_ONLY = '1'; else delete process.env.DVHUB_READ_ONLY; }
  else if (st.close) { ws.close(); }
}
await server.stop();
process.stdout.write(JSON.stringify({ out, logs }) + '\n');
