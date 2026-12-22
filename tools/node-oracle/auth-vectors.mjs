#!/usr/bin/env node
// Vektoren für die reinen Helfer der Auth-Kette (routes-api.js @ Ref): isTrustedBoxHost, ipMatchesCidr,
// ipv6ToHextets, isOwnOrigin, deriveClientIp, isHostAllowed, resolveCorsAllowedOrigin, getRequestHost,
// requestHostNames. Ausgabe: testdata/api/auth-vectors.json (crates/dvhub-api/tests/auth_vectors.rs).
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-oracle/auth-vectors.mjs
import path from 'node:path';
import { REF, refCommit, importRef, writeJson, HERE } from './lib.mjs';

const r = await importRef('routes-api.js');
const OUT = path.join(HERE, '../../testdata/api/auth-vectors.json');

const hosts = ['', '192.168.1.5', '192.168.1.5:8080', 'dvhub', 'dvhub:8080', 'dvhub.local', 'dvhub.local.', 'box.fritz.box:80',
  'evil.example.com', 'evil.example.com:8080', '[::1]:8080', '[fe80::1%eth0]', '[::1]x', '::1', 'fe80::1', 'a..local',
  'mybox', 'mybox.example.org', 'MyBox.Example.Org', 'speedport.ip', 'x.home.arpa', 'host:99999x', '127.0.0.1:', '10.0.0.1:65535',
  '010.0.0.1', '1.2.3', 'localhost', 'evil.localhost', '[2001:db8::1]:443', 'dvhub.lan', '.'];
const cfgs = [{}, { allowedHosts: ['evil.example.com:8080'] }, { allowedHosts: [' Evil.Example.Com '] }, { allowedHosts: 'x' }];
const trusted = [];
for (const h of hosts) for (const [ci, cfg] of cfgs.entries()) {
  trusted.push({ host: h, cfg: ci, hostname: 'mybox.example.org', out: r.isTrustedBoxHost(h, cfg, { hostname: () => 'mybox.example.org' }) });
}
const cidr = [];
const ips = ['192.168.1.5', '::ffff:192.168.1.5', '10.1.2.3', '8.8.8.8', 'fe80::1', '2001:db8:1:2::5', '2001:db8:1:3::5', '', '1.2.3', '192.168.001.5', '256.1.1.1'];
const nets = ['192.168.0.0/16', '192.168.1.5', '10.0.0.0/8', '0.0.0.0/0', '192.168.1.0/33', '192.168.1.0/x', '2001:db8:1:2::/64', '2001:db8::/32', 'fe80::1', 'fe80::/10', '', '  10.0.0.0/8  ', '192.168.1.0/24.5'];
for (const ip of ips) for (const n of nets) cidr.push({ ip, cidr: n, out: r.ipMatchesCidr(ip, n) });
const hextets = ['::1', 'fe80::1%eth0', '2001:db8::', '::', '1:2:3:4:5:6:7:8', '1:2:3:4:5:6:7:8:9', '1::2::3', '::ffff:1.2.3.4', 'g::1', '12345::', 'FE80::A', '1:2:3:4:5:6:7::'].map((ip) => ({ ip, out: r.ipv6ToHextets(ip) }));
const req = (headers, remote = '1.2.3.4') => ({ headers, socket: { remoteAddress: remote } });
const own = [];
for (const origin of ['http://192.168.1.5:8080', 'http://192.168.1.5', 'https://dvhub.local', 'http://dvhub.local:80', 'null', 'garbage', 'http://user:pass@dvhub.local:8080/x?y', 'HTTP://DVHUB.LOCAL:8080', 'https://dvhub.local:443'])
  for (const hdr of [{ host: '192.168.1.5:8080' }, { host: '192.168.1.5' }, { host: 'dvhub.local:80' }, { host: 'dvhub.local:8080' }, { host: 'other', 'x-forwarded-host': 'dvhub.local:443, x' }, { host: 'dvhub.local' }])
    own.push({ origin, headers: hdr, out: r.isOwnOrigin(origin, req(hdr)) });
const derive = [];
const dcfgs = [{}, { trustProxy: true }, { trustProxy: true, trustedProxyIps: ['127.0.0.1'] }, { trustProxy: true, trustedProxyIps: ['127.0.0.1', '10.0.0.2'] }];
for (const [ci, cfg] of dcfgs.entries()) for (const [remote, xff] of [['127.0.0.1', '8.8.8.8'], ['127.0.0.1', ' ::ffff:8.8.8.8 , 10.0.0.2'], ['127.0.0.1', ''], ['::ffff:127.0.0.1', '1.1.1.1'], ['9.9.9.9', '1.1.1.1'], ['127.0.0.1', '10.0.0.2,127.0.0.1'], ['127.0.0.1', ',,']])
  derive.push({ cfg: ci, remote, xff, out: r.deriveClientIp(req(xff ? { 'x-forwarded-for': xff } : {}, remote), cfg) });
const hostAllowed = [];
for (const h of ['dvhub.local', 'DVHUB.LOCAL', '', 'x']) for (const [ci, cfg] of [{}, { allowedHosts: [] }, { allowedHosts: ['Dvhub.Local'] }, { allowedHosts: 'x' }].entries())
  hostAllowed.push({ host: h, cfg: ci, out: r.isHostAllowed(h, cfg) });
const cors = [];
for (const o of ['', 'https://a.example', 'https://b.example']) for (const [ci, cfg] of [{}, { corsAllowedOrigins: ['https://a.example'] }, { corsAllowedOrigins: 'https://a.example' }].entries())
  cors.push({ origin: o, cfg: ci, out: r.resolveCorsAllowedOrigin(o, cfg) });
const reqHost = [];
for (const [ci, cfg] of [{}, { trustProxy: true }].entries()) for (const hdr of [{ host: 'Box:8080' }, { host: 'box', 'x-forwarded-host': 'Proxy.Example, other' }, {}, { 'x-forwarded-host': 'p' }])
  reqHost.push({ cfg: ci, headers: hdr, host: r.getRequestHost(req(hdr), cfg), names: r.requestHostNames(req(hdr), cfg) });
writeJson(OUT, { ref: refCommit(), node: process.version, cfgs, dcfgs, trusted, cidr, hextets, own, derive, hostAllowed, cors, reqHost });
console.log(`auth-vectors: ${trusted.length + cidr.length + hextets.length + own.length + derive.length + hostAllowed.length + cors.length + reqHost.length} Fälle → ${OUT} (Referenz ${REF})`);
