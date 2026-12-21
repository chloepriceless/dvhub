// Node-Aufnahme Wattpilot: Adapter gegen eine Attrappe (WebSocket-Server auf 127.0.0.1).
// Aufgezeichnet: jede Nachricht an die Attrappe (auth nur als {type, ok}) und jedes Ergebnis.
const [root, port] = [process.argv[2], Number(process.argv[3])];
const wsMod = await import(`${root}/node_modules/ws/wrapper.mjs`); const WebSocketServer = wsMod.WebSocketServer || wsMod.default.Server;
const { createWattpilotAdapter } = await import(`${root}/services/wallbox/adapters.js`);
const wp = await import(`${root}/services/wallbox/wattpilot.js`);
const SERIAL = '91234567';
const PW = 'geheim-Test';
const KEY = await wp.wattpilotPasswordKey(PW, SERIAL);
const frames = [];
const status = { car: 2, amp: 10, frc: 0, ama: 16, nrg: [230, 230, 230, 0, 10, 10, 10, 2300, 2300, 2300, 0, 6900] };
let reject = null;
const wss = new WebSocketServer({ host: '127.0.0.1', port, path: '/ws' });
wss.on('connection', (ws) => {
  ws.send(JSON.stringify({ type: 'hello', serial: SERIAL, hostname: 'Wattpilot' }));
  ws.send(JSON.stringify({ type: 'authRequired', token1: 'tok1', token2: 'tok2', hash: 'pbkdf2' }));
  ws.on('message', (raw) => {
    const m = JSON.parse(String(raw));
    if (m.type === 'auth') {
      const ok = m.hash === wp.wattpilotAuthHash(KEY, 'tok1', 'tok2', m.token3) && /^[0-9a-f]{32}$/.test(m.token3);
      frames.push({ type: 'auth', ok });
      if (ok) { ws.send(JSON.stringify({ type: 'authSuccess' })); ws.send(JSON.stringify({ type: 'fullStatus', partial: false, status })); }
      else ws.send(JSON.stringify({ type: 'authError', message: 'Wrong password' }));
      return;
    }
    if (m.type === 'securedMsg') {
      const d = JSON.parse(m.data);
      frames.push({ type: 'securedMsg', requestId: m.requestId, data: m.data, hmacOk: m.hmac === wp.wattpilotHmac(KEY, m.data) });
      if (reject && reject === d.key) { ws.send(JSON.stringify({ type: 'response', requestId: d.requestId, success: false, message: 'nein' })); reject = null; return; }
      status[d.key] = d.value;
      ws.send(JSON.stringify({ type: 'response', requestId: d.requestId, success: true, status: { [d.key]: d.value } }));
      return;
    }
    frames.push({ other: m });
  });
});
await new Promise((r) => wss.on('listening', r));
const out = [];
const host = `127.0.0.1:${port}`;
const a = createWattpilotAdapter(() => ({ host, password: PW }));
const step = async (m, f) => { const r = await f(); out.push({ m, r, frames: frames.splice(0) }); };
await step('isConfigured', () => a.isConfigured());
await step('status', () => a.status());
await step('charge20', () => a.charge(20));
await step('limit10resume', () => a.limit(10, { resume: true }));
await step('limitState10', () => a.limitState({ limitA: 10 }));
await step('limitState11', () => a.limitState({ limitA: 11 }));
await step('dvhubState', () => a.dvhubState({ currentAs: [10] }));
await step('stop', () => a.stop());
await step('dvhubStateStopped', () => a.dvhubState({ currentAs: [] }));
await step('release', () => a.release());
await step('unlimit13.7', () => a.unlimit({ origCurrentA: 13.7 }));
await step('unlimitNull', () => a.unlimit({}));
reject = 'amp';
await step('chargeRejected', () => a.charge(8));
await step('statusAfter', () => a.status());
const bad = createWattpilotAdapter(() => ({ host, password: 'falsch' }));
await step('badStatus', () => bad.status());
await step('noHost', () => createWattpilotAdapter(() => ({ password: 'x' })).status());
await step('noPw', () => createWattpilotAdapter(() => ({ host })).charge(6));
console.log(JSON.stringify({ out }));
wp._resetWattpilotConnections();
wss.close();
process.exit(0);
