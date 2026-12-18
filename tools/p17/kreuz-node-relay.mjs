// Kreuzprobe P17 Teil 2: Node-Client koppelt über den Node-Relay mit der Rust-Box (Test kreuz_node_relay).
//   node tools/p17/kreuz-node-relay.mjs <Austauschordner> <ws-URL des Relays>   (cwd = Node-Worktree dvhub/)
import path from 'node:path';
import fs from 'node:fs';
const base = process.cwd();
const { pairDevice, connectDevice } = await import(path.join(base, 'services/mobile-link/client.js'));
const { generateIdentity } = await import(path.join(base, 'services/mobile-link/crypto.js'));
const [dir, url] = process.argv.slice(2);
const res = { ok: false };
try {
  let qr = null;
  for (let i = 0; i < 600 && !qr; i++) {
    try { qr = fs.readFileSync(path.join(dir, 'qr.txt'), 'utf8').trim(); } catch { await new Promise((r) => setTimeout(r, 200)); }
  }
  const signer = generateIdentity();
  const creds = await pairDevice({ qr, signer, name: 'Node-Relay-Kreuzprobe', model: 'node22', url, waitMs: 60_000 });
  const dev = await connectDevice({ creds, signer, url });
  res.via = dev.welcome()?.via;
  const r = await dev.request('GET', '/api/status?node=1');
  res.req = { s: r.status, p: r.body?.p };
  await new Promise((r2) => setTimeout(r2, 1500));
  const mb = await dev.fetchMailbox();
  res.mailboxLatestSoc = mb.find((m) => m.slot === 'latest')?.msg?.status?.soc ?? null;
  dev.close();
  res.ok = res.via === 'remote' && r.status === 200 && res.req.p === '/api/status?node=1' && res.mailboxLatestSoc === 55;
} catch (e) { res.error = String(e?.message || e); }
fs.writeFileSync(path.join(dir, 'node-fertig.txt'), JSON.stringify(res));
console.log(JSON.stringify(res));
