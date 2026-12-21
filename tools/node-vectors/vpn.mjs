// Golden-Vektoren für P16 VPN aus Node @84694cce (vpn-manager.js). Nur Attrappen-Profile (keine echten Schlüssel).
// Aufruf: DVHUB_NODE_REF=<node-worktree>/dvhub node tools/node-vectors/vpn.mjs > crates/dvhub-ops/testdata/vpn-vectors.json
// Gestellt: execFile, spawn, Interface-Prüfung, Uhr; Profile in einem Wegwerf-Ordner (DV_APP_CONFIG).
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { pathToFileURL } from 'node:url';

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'vpn-vec-'));
process.env.DV_APP_CONFIG = path.join(tmp, 'config.json');
const ref = process.env.DVHUB_NODE_REF;
const V = await import(pathToFileURL(path.join(ref, 'vpn-manager.js')).href);
const PROFILES = path.join(tmp, 'vpn', 'profiles');
const rel = (p) => (typeof p === 'string' ? p.split(tmp).join('<TMP>') : p);
const relDeep = (v) => JSON.parse(JSON.stringify(v ?? null, (k, x) => (typeof x === 'string' ? rel(x) : x)));

const NOW = 1796724000000; // 2026-12-08T10:40:00Z
const RealDate = Date;
globalThis.Date = class extends RealDate {
  constructor(...a) { if (a.length === 0) super(NOW); else super(...a); }
  static now() { return NOW; }
};

const CA = '<ca>\n-----BEGIN ATTRAPPE-----\nAAAA\n-----END ATTRAPPE-----\n</ca>';
const CERT = '<cert>\n-----BEGIN ATTRAPPE-----\nBBBB\n-----END ATTRAPPE-----\n</cert>';
const KEY = '<key>\n-----BEGIN ATTRAPPE-----\nCCCC\n-----END ATTRAPPE-----\n</key>';
const OVPN = ['client', 'dev tun', 'proto udp', 'remote dv.example.net 1194', 'resolv-retry infinite', 'nobind', 'remote-cert-tls server', 'comp-lzo', 'verb 4', CA, CERT, KEY].join('\n');
const WG = '[Interface]\nPrivateKey = ATTRAPPEprivatKEY0000000000000000000000000=\nAddress = 10.9.0.2/32\nDNS = 10.9.0.1\n\n[Peer]\nPublicKey = ATTRAPPEpublicKEY000000000000000000000000=\nEndpoint = dv.example.net:51820\nAllowedIPs = 10.9.0.0/24\nPersistentKeepalive = 25\n';
const IPSEC = 'config setup\n  charondebug="ike 1"\nconn %default\n  keyexchange=ikev2\nconn dvlink\n  left=%defaultroute\n  leftsubnet=192.168.1.0/24\n  right=dv.example.net\n  rightsubnet=10.20.0.0/16\n  authby=secret\n  auto=start\n  ike=aes256-sha256-modp2048\n  esp=aes256-sha256\n';

const ovpnCases = [
  OVPN, OVPN + '\nup /bin/sh', OVPN + '\n<connection>\nremote a 1\nscript-security 2\n</connection>', 'client\ndev tun\n', OVPN.replace(CA, 'ca ca.crt'),
  OVPN + '\nMANAGEMENT 127.0.0.1 7505', OVPN + '\n<tls-crypt>\nx\n</tls-crypt>\n<unknown>\n# k\n; c\n  plugin x', OVPN + '\nscript-security 0',
  '\r\nremote x 1\r\nca y\r\nauth-user-pass\r\n',
];
const wgCases = [WG, WG + 'PostUp = iptables -A x\n', WG.replace('[Peer]', '[peer]'), '[Interface]\nAddress=1\n[Peer]\nEndpoint=x\n', WG + 'preup=x\n', '# leer\n', 'PublicKey = vor Sektion\n[Interface]\nPrivateKey=a\nAddress=b\n[Peer]\nPublicKey=c\nEndpoint=d\n'];
const ipsecCases = [IPSEC, IPSEC + '  leftupdown=/bin/x\n', 'include /etc/x\n' + IPSEC, 'conn a;b\n right=x\nconn ok\n rightid=y\n', 'config setup\n', 'conn x\n left=1\n', 'conn %default\n right=x\n', 'Include x\nconn y\n right=z\n LeftUpDown=1\n'];
const valid = {
  ovpn: ovpnCases.map((c) => ({ c, out: V.validateOvpnConfig(c) })),
  wg: wgCases.map((c) => ({ c, out: V.validateWireGuardConfig(c) })),
  ipsec: ipsecCases.map((c) => ({ c, out: V.validateIPSecConfig(c) })),
  secure: ovpnCases.map((c) => ({ c, out: V.buildSecureConfig(c) })),
  byFile: [['client.ovpn', OVPN + '\nscript-security 0', false], ['client.ovpn', 'remote x\nscript-security 2', true], ['X.OVPN', 'client', true], ['ipsec.conf', 'conn a\n', false], ['ipsec.conf', 'conn a\n', true],
    ['wg0.conf', 'x', true], ['wg0.conf', '[Interface]\nPostDown=1', true], ['ca.crt', 'egal', false], ['', 'x', false]]
    .map(([f, c, d]) => ({ f, c, dangerousOnly: d, out: V.validateVpnProfileFile(f, c, { dangerousOnly: d }) })),
  names: [null, undefined, '', 'dv-1_x', 'a/b..c', 'Ü ber', 7].map((n) => ({ n: n ?? null, out: V.sanitizeProfileName(n) })),
  refs: [`${PROFILES}/dv/client.ovpn`, `${PROFILES}/dv/wg0.conf`, `${PROFILES}/dv/sub/client.ovpn`, `${PROFILES}/d v/client.ovpn`, `${PROFILES}/dv/.hidden`,
    `${PROFILES}/dv/../dv/client.ovpn`, `/etc/other/client.ovpn`, `${PROFILES}/dv/ipsec.conf`, `${PROFILES}/${'x'.repeat(65)}/a.ovpn`, '', null]
    .map((p) => ({ p: rel(p ?? null), ref: V.vpnProfileRef(p, PROFILES), ipsec: V.ipsecSourceProfile(p, PROFILES) })),
};

// ── Ablauf ────────────────────────────────────────────────────────────────────
const execCalls = [];
const spawnCalls = [];
const ifaces = new Set();
const logs = [];
let failNext = null;
const execFileAsync = async (cmd, args, opts) => {
  execCalls.push({ cmd, args: args.map(rel), timeout: opts?.timeout ?? null });
  const line = [cmd, ...args].join(' ');
  if (failNext && line.includes(failNext.match)) { const f = failNext; failNext = null; throw Object.assign(new Error(f.message), { stderr: f.stderr }); }
  if (line.includes(' addr show ')) return { stdout: '3: tun0: <POINTOPOINT> mtu 1500\n    inet 10.8.0.6/24 scope global tun0\n', stderr: '' };
  if (cmd === 'openssl') return { stdout: 'notAfter=Dec 20 12:00:00 2026 GMT\n', stderr: '' };
  if (line.includes('ipsec status')) return { stdout: 'Security Associations (1 up):\n dvlink[1]: ESTABLISHED 3 seconds ago\n', stderr: '' };
  return { stdout: '', stderr: '' };
};
let child = null;
const spawn = (cmd, args) => {
  spawnCalls.push({ cmd, args: args.map(rel) });
  child = new EventEmitter();
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  child.kill = (sig) => { spawnCalls.push({ kill: sig }); const c = child; setImmediate(() => c.emit('exit', null, sig)); };
  return child;
};
let cfg = { vpn: { protocol: 'openvpn', profileName: 'direktvermarkter', watchdog: { enabled: false } }, modbusListenPort: 502 };
const state = { keepalive: {} };
const mgr = V.createVpnManager({ state, getCfg: () => cfg, pushLog: (e, d) => logs.push([e, relDeep(d)]), execFileAsync, spawn, profilesDir: PROFILES, interfaceExists: (i) => ifaces.has(i) });

const listFiles = () => {
  const out = {};
  const walk = (d) => { if (!fs.existsSync(d)) return; for (const f of fs.readdirSync(d).sort()) { const p = path.join(d, f); if (fs.statSync(p).isDirectory()) walk(p); else out[rel(p)] = { mode: (fs.statSync(p).mode & 0o777).toString(8), content: fs.readFileSync(p, 'utf8') }; } };
  walk(path.join(tmp, 'vpn'));
  return out;
};
const steps = [];
async function step(name, { pre = [], call }) {
  const s = { name, pre: [] };
  const e = execCalls.length, sp = spawnCalls.length, l = logs.length;
  for (const a of pre) {
    s.pre.push(relDeep(a));
    if (a.cfg) cfg = JSON.parse(JSON.stringify(a.cfg));
    if ('ifaces' in a) { ifaces.clear(); for (const i of a.ifaces) ifaces.add(i); }
    if (a.writeFile) { fs.mkdirSync(path.dirname(path.join(tmp, a.writeFile[0])), { recursive: true }); fs.writeFileSync(path.join(tmp, a.writeFile[0]), a.writeFile[1]); }
    if (a.failNext) failNext = a.failNext;
    if (a.keepalive) state.keepalive = a.keepalive;
    if (a.emitStdout) child.stdout.emit('data', Buffer.from(a.emitStdout));
    if (a.emitStderr) child.stderr.emit('data', Buffer.from(a.emitStderr));
    if (a.emitExit) child.emit('exit', a.emitExit[0], a.emitExit[1]);
  }
  s.call = call;
  try {
    switch (call.op) {
      case 'status': s.result = mgr.getStatus(); break;
      case 'details': s.result = await mgr.getConfigDetails(); break;
      case 'import': s.result = await mgr.importConfig(call.content, call.files || {}); break;
      case 'start': await mgr.start(); break;
      case 'stop': await mgr.stop(); break;
      case 'restart': await mgr.restart(); break;
      case 'redirect': await mgr.setModbusRedirect(call.want); break;
      case 'validate': s.result = mgr.validateConfig(call.content); break;
      case 'none': break;
      default: throw new Error(call.op);
    }
  } catch (err) { s.error = String(err?.message || err); }
  // Node ruft onTunnelUp() teils ohne await: warten, bis alles Gestellte durch ist.
  await new Promise((r) => setTimeout(r, 100));
  s.exec = execCalls.slice(e);
  s.spawn = spawnCalls.slice(sp);
  s.log = logs.slice(l);
  s.status = relDeep(mgr.getStatus());
  s.files = listFiles();
  steps.push(relDeep(s));
}
const c = (o) => ({ cfg: { ...cfg, vpn: { ...cfg.vpn, ...o } } });
await step('status_start', { call: { op: 'status' } });
await step('details_ohne_datei', { call: { op: 'details' } });
await step('import_ovpn_gefaehrlich', { call: { op: 'import', content: OVPN + '\nup /bin/sh -c x' } });
await step('import_ovpn_ok', { call: { op: 'import', content: OVPN, files: { ca: 'CA-ATTRAPPE', cert: 'CERT-ATTRAPPE', ta: 'TA-ATTRAPPE' } } });
await step('details_ovpn', { call: { op: 'details' } });
await step('start_ovpn', { pre: [{ ifaces: ['tun0'] }], call: { op: 'start' } });
await step('umleitung_setzen', { call: { op: 'redirect', want: { fromPort: 502, toPort: 1502 } } });
await step('umleitung_ungueltig', { call: { op: 'redirect', want: { fromPort: 502, toPort: 502 } } });
await step('umleitung_wieder', { call: { op: 'redirect', want: { fromPort: 502, toPort: 1502 } } });
await step('status_mit_modbus', { pre: [{ keepalive: { modbusLastQuery: { ts: 1796723990000, remote: '10.8.0.1', fc: 3, addr: 0, qty: 2, extra: 'weg' } } }], call: { op: 'status' } });
await step('ausgabe_zeilen', { pre: [{ emitStderr: 'WARNING: x\nlast line here' }, { emitStdout: 'Initialization Sequence Completed' }], call: { op: 'none' } });
await step('stop_ovpn', { call: { op: 'stop' } });
await step('start_ovpn_prozess_endet', { pre: [{ ifaces: ['tun0'] }], call: { op: 'start' } });
await step('prozess_exit_verbunden', { pre: [{ emitExit: [1, null] }], call: { op: 'status' } });
await step('stop_nach_exit', { call: { op: 'stop' } });
await step('wg_import_fehler', { pre: [c({ protocol: 'wireguard' })], call: { op: 'import', content: WG + 'PostUp = x\n' } });
await step('wg_import_ok', { call: { op: 'import', content: WG } });
await step('wg_details', { call: { op: 'details' } });
await step('wg_start_fehler', { pre: [{ failNext: { match: 'wireguard up', message: 'Command failed', stderr: 'zeile1\ndvhub-vpn: Profil abgelehnt' } }], call: { op: 'start' } });
await step('wg_start_ok', { pre: [{ ifaces: ['wg0'] }], call: { op: 'start' } });
await step('wg_stop', { call: { op: 'stop' } });
await step('ipsec_import', { pre: [c({ protocol: 'ipsec' })], call: { op: 'import', content: IPSEC, files: { secrets: ': PSK "ATTRAPPE"', cert: 'C' } } });
await step('ipsec_details', { call: { op: 'details' } });
await step('ipsec_start', { call: { op: 'start' } });
await step('ipsec_umleitung', { call: { op: 'redirect', want: { fromPort: 502, toPort: 1502 } } });
await step('ipsec_stop', { call: { op: 'stop' } });
await step('ipsec_start_link_fehler', { pre: [{ failNext: { match: 'link', message: 'sudo: a password is required' } }], call: { op: 'start' } });
await step('start_ohne_datei', { pre: [c({ protocol: 'openvpn', profileName: 'neu' })], call: { op: 'start' } });
await step('start_gefaehrlich', { pre: [{ writeFile: ['vpn/profiles/neu/client.ovpn', 'remote x 1\nup /bin/sh\nscript-security 0\n'] }], call: { op: 'start' } });
await step('start_ausserhalb', { pre: [{ writeFile: ['anders/client.ovpn', 'remote x 1\n'] }, c({ configPath: path.join(tmp, 'anders/client.ovpn') })], call: { op: 'start' } });
await step('validate_wg', { pre: [c({ protocol: 'wireguard', configPath: undefined, profileName: 'direktvermarkter' })], call: { op: 'validate', content: WG } });
await step('restart_wg', { pre: [{ ifaces: ['wg0'] }], call: { op: 'restart' } });
await step('stop_ende', { call: { op: 'stop' } });

fs.rmSync(tmp, { recursive: true, force: true });
process.stdout.write(JSON.stringify({ now: NOW, valid: relDeep(valid), steps }, null, 1));
process.exit(0);
