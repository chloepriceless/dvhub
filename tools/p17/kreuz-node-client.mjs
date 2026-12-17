// Kreuzprobe P17: Node-Referenz-Client (services/mobile-link/client.js @84694cce) gegen Rust `dvhub serve`.
// Nur 127.0.0.1. Aufruf aus dem Node-Worktree (dvhub/):
//   node ~/.worktrees/rs-17/tools/p17/kreuz-node-client.mjs <port>
// Ablauf: Status + uiToken → Kopplung starten → Node koppelt über /api/mobile-link/ws → Freigabe mit Vergleichscode →
// Gerät verbindet sich → Anfragen (lesen, verboten, Automatik-Sicht) → Live-Wert → Briefkasten → entfernen.
import path from 'node:path';
const base = process.cwd();
const { pairDevice, connectDevice } = await import(path.join(base, 'services/mobile-link/client.js'));
const { generateIdentity } = await import(path.join(base, 'services/mobile-link/crypto.js'));

const port = Number(process.argv[2] || 31710);
const http = `http://127.0.0.1:${port}`;
const wsUrl = `ws://127.0.0.1:${port}/api/mobile-link/ws`;
const out = { port, steps: [] };
const step = (name, v) => { out.steps.push({ name, ...v }); };
const call = async (method, p, body) => {
  const r = await fetch(http + p, { method, headers: { 'content-type': 'application/json' }, body: body ? JSON.stringify(body) : undefined });
  let b = null; try { b = await r.json(); } catch { /* leer */ }
  return { status: r.status, body: b };
};
try {
  let st = await call('GET', '/api/mobile-link/status');
  step('status', { status: st.status, enabled: st.body?.enabled, hasUiToken: !!st.body?.uiToken });
  const noToken = await call('POST', '/api/mobile-link/pair/start', {});
  step('pair_start_ohne_token', { status: noToken.status, error: noToken.body?.error });
  const start = await call('POST', '/api/mobile-link/pair/start', { uiToken: st.body.uiToken, lanHost: '127.0.0.1:' + port });
  step('pair_start', { status: start.status, qrPrefix: start.body?.pairing?.qr?.slice(0, 16), svg: (start.body?.pairing?.qrSvg || '').startsWith('<svg'), pairingStatus: start.body?.pairing?.status });
  const signer = generateIdentity();
  let shownCode = null;
  const pairing = pairDevice({ qr: start.body.pairing.qr, signer, name: 'Node-Kreuzprobe', model: 'node22', url: wsUrl, waitMs: 30_000, onWait: (w) => { shownCode = w.code; } });
  let scanned = null;
  for (let i = 0; i < 200 && !scanned; i++) {
    const s = await call('GET', '/api/mobile-link/status');
    if (s.body?.pairing?.status === 'scanned') scanned = s.body; else await new Promise((r) => setTimeout(r, 50));
  }
  step('scanned', { ok: !!scanned, candidateName: scanned?.pairing?.candidate?.name });
  const st2 = await call('GET', '/api/mobile-link/status');
  const bad = await call('POST', '/api/mobile-link/pair/approve', { uiToken: st2.body.uiToken, approveToken: 'falsch', perms: ['read'] });
  step('approve_falsch', { status: bad.status, error: bad.body?.error });
  const st3 = await call('GET', '/api/mobile-link/status');
  const ok = await call('POST', '/api/mobile-link/pair/approve', { uiToken: st3.body.uiToken, approveToken: start.body.pairing.approveToken, perms: ['read'] });
  step('approve', { status: ok.status, device: ok.body?.device?.name, perms: ok.body?.device?.perms });
  const creds = await pairing;
  step('creds', { devId: !!creds.devId, perms: creds.perms, ticket: !!creds.ticket, codeGleich: shownCode === scanned?.pairing?.candidate?.code });
  const dev = await connectDevice({ creds, signer, url: wsUrl });
  step('welcome', { via: dev.welcome()?.via, box: dev.welcome()?.box?.id === creds.boxId, perms: dev.welcome()?.perms });
  const r1 = await dev.request('GET', '/api/status');
  step('req_status', { s: r1.status, hasBody: !!r1.body && typeof r1.body === 'object' });
  const r2 = await dev.request('POST', '/api/config', {});
  step('req_verboten', { s: r2.status, error: r2.body?.error });
  const r3 = await dev.request('POST', '/api/ev/override', { mode: 'now' });
  step('req_steuern_ohne_recht', { s: r3.status, error: r3.body?.error });
  const r4 = await dev.request('GET', '/api/schedule/automation/config');
  step('req_automatik', { s: r4.status, keys: r4.body?.config ? Object.keys(r4.body.config).sort() : null, location: r4.body?.config?.location ?? null, topKeys: r4.body ? Object.keys(r4.body).sort() : null });
  const live = await new Promise((resolve) => {
    const t = setTimeout(() => resolve(null), 5000);
    dev.once('live', (m) => { clearTimeout(t); resolve(m); });
    dev.subscribe(true, 1000);
  });
  step('live', { ok: !!live, keys: live ? Object.keys(live.status || {}).sort().slice(0, 40) : null });
  const rm = await call('POST', '/api/mobile-link/devices/remove', { id: creds.devId });
  step('remove', { status: rm.status, ok: rm.body?.ok });
  await new Promise((r) => setTimeout(r, 300));
  step('nach_remove', { closed: dev.closedInfo() });
  let again = null;
  try { await connectDevice({ creds, signer, url: wsUrl }); again = 'verbunden'; } catch (e) { again = String(e.message).slice(0, 60); }
  step('wieder_verbinden', { result: again });
  const last = await call('GET', '/api/mobile-link/status');
  step('status_ende', { devices: last.body?.devices?.length, lan: last.body?.lan?.online });
} catch (e) {
  out.error = String(e?.stack || e);
}
console.log(JSON.stringify(out, null, 1));
process.exit(0);
