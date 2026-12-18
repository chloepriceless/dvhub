#!/usr/bin/env node
// tools/p17/vektoren-extra.mjs — zusätzliche Prüfwerte P17 aus Node 84694cce (im Wegwerf-Worktree ausführen):
//   cd ~/.worktrees/node-84694cce-17/dvhub && node <dieses Skript> > testdata/mobile/fixtures/vektoren-extra.json
// PEM-Formen (PKCS#8 wie die Box sie in mobile-link.json schreibt, SEC1), QR-Inhalt, Kopplungs-Code, Ticket mit
// abgelaufener Zeit, Briefkasten mit Umlauten, normalizeRelayUrl/sanitizeLanHost, Rechte-Prüfung.
import crypto from 'node:crypto';
import path from 'node:path';
const base = path.resolve(process.cwd(), 'services/mobile-link');
const c = await import(path.join(base, 'crypto.js'));
const qr = await import(path.join(base, 'qr.js'));
const perm = await import(path.join(base, 'permissions.js'));
const agent = await import(path.join(base, 'agent.js'));
const BOX_JWK = { kty: 'EC', crv: 'P-256', x: 'f_yYUuP-TRYJpYrpjuYTzGX6HJf6mknYZy5nLBr5qSM', y: 'RPfnPvyOkqYsNyeBe0lXDSzRL7TCxI2w8EkcAZEOWBg', d: 'KV3lK00U_3gNpjRF60QttJ_Eo73KmZD88c9dCGIJB3o' };
const key = crypto.createPrivateKey({ key: BOX_JWK, format: 'jwk' });
const box = c.signerFromPrivateKey(key);
const out = {};
out.pem = { pkcs8: box.exportPem(), sec1: key.export({ format: 'pem', type: 'sec1' }), id: box.id };
const secret = Buffer.alloc(32, 0x5a);
out.qr = [
  { args: { name: 'DVhub', lan: [], relay: null, expSec: 1 }, text: qr.buildPairPayload({ boxPublicRaw: box.publicRaw, secret, name: 'DVhub', lan: [], relay: null, expSec: 1 }) },
  { args: { name: 'Haus "Süd" & Co / ä€😀 und noch viel mehr Text bis über vierzig Zeichen', lan: ['a b', '192.168.1.60:8080', 'x.local', 'drei'], relay: 'wss://r.example/v1/ws?x=1', expSec: 4102444800 },
    text: qr.buildPairPayload({ boxPublicRaw: box.publicRaw, secret, name: 'Haus "Süd" & Co / ä€😀 und noch viel mehr Text bis über vierzig Zeichen', lan: ['a b', '192.168.1.60:8080', 'x.local', 'drei'], relay: 'wss://r.example/v1/ws?x=1', expSec: 4102444800 }) },
];
out.pairCode = [0, 1, 2, 3].map((b) => { const th = Buffer.alloc(32, b); return { th: th.toString('hex'), code: c.pairCode(th) }; });
const mk = Buffer.alloc(32, 3);
out.mailbox = { key: c.b64u(mk), devId: 'äöü', obj: { t: 'event', text: 'Grüße 😀', n: 1.5, big: 1e21 }, d: c.sealMailbox(mk, 'äöü', { t: 'event', text: 'Grüße 😀', n: 1.5, big: 1e21 }) };
out.relayUrls = ['', ' relay.dvhub.de ', 'wss://relay.example.org', 'https://r.example/x?y=1#z', 'http://192.168.1.5:9000', 'ws://192.168.1.5', 'ws://example.org',
  'ws://10.0.0.1/', 'ws://[::1]:8080', 'ws://[fd12::1]', 'ws://box.local', 'ftp://x', 'wss://user:pass@x', 'ws://172.20.1.1', 'ws://172.32.1.1', 'wss://Relay.DVHUB.de:443/v1/ws',
  'wss://relay.dvhub.de/', '://', 'wss://a b'].map((raw) => ({ raw, out: agent.normalizeRelayUrl(raw) }));
out.lanHosts = ['', '192.168.1.60:8080', 'dvhub.local', '[fe80::1]:80', 'a/b', 'x'.repeat(256), 'Host:80', 'h:99999', 'h:0080', ' x ']
  .map((raw) => ({ raw, out: agent.sanitizeLanHost(raw) }));
const paths = ['/api/status', '/api/status?x=1', '/api/history/viz/a', '/api/ev/override', '/api/ev', '/api/../api/status', '/api/%2e%2e/x', '/api//status', '/api/config', 'api/status',
  '/api/schedule/rules', '/api/status#x', '/api/st%61tus', '/api/a b', '/api/status?q=%20', '/api/mobile-link/integrations', '/api/control/write?x=y', '/api/history/viz/', '/api/xä'];
out.perms = [];
for (const m of ['GET', 'POST', 'DELETE', 'PUT', 'get']) for (const p of paths) for (const perms of [['read'], ['read', 'control']]) out.perms.push({ m, p, perms, out: perm.checkRequest(perms, m, p) });
out.normalizePerms = [[], ['control'], ['x', 'control', 'read', 'read'], 'read', null].map((l) => ({ in: l, out: perm.normalizePerms(l) }));
const qrgen = (await import(path.join(process.cwd(), 'node_modules/qrcode-generator/dist/qrcode.mjs'))).default;
out.qrSvg = out.qr.map((x) => {
  const q = qrgen(0, 'M'); q.addData(x.text, 'Byte'); q.make();
  const n = q.getModuleCount();
  const rows = []; for (let y = 0; y < n; y++) { let r = ''; for (let xx = 0; xx < n; xx++) r += q.isDark(y, xx) ? '1' : '0'; rows.push(r); }
  return { text: x.text, n, rows, svg: qr.qrSvg(x.text) };
});
process.stdout.write(JSON.stringify(out, null, 2) + '\n');
