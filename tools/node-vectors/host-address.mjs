// Vektoren für classifyHost / isPrivateOrLoopbackHost (services/host-address.js @ 84694cce), SSRF-Prüfung des
// Zähler-Scans (P05). Aufruf: DVHUB_NODE_REF=<node-worktree>/dvhub node tools/node-vectors/host-address.mjs
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { execFileSync } from 'node:child_process';
const ref = process.env.DVHUB_NODE_REF;
const m = await import(pathToFileURL(path.join(ref, 'services/host-address.js')).href);
const refCommit = execFileSync('git', ['-C', ref, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
const hosts = ['127.0.0.1', '127.8.9.1', 'localhost', 'LOCALHOST', 'a.localhost', 'gx.localhost.', '10.0.0.1', '172.16.0.1',
  '172.31.255.255', '172.32.0.1', '192.168.1.60', '192.169.0.1', '169.254.169.254', '0.0.0.0', '8.8.8.8', '256.1.1.1',
  '1.2.3', '1.2.3.4.5', '01.2.3.4', ' 192.168.1.1 ', '192.168.1.1.', '', '   ', 'gx.local', 'example.com', '::1', '[::1]',
  '::', '[::]', '::ffff:127.0.0.1', '[::ffff:7f00:1]', '::ffff:192.168.0.5', '::ffff:8.8.8.8', 'fe80::1', 'fe80::1%eth0',
  '[fe80::1%25eth0]', 'fd00::5', 'fc00::1', '2001:db8::1', '1:2:3:4:5:6:7:8', '1:2:3:4:5:6:7:8:9', '1::2::3', 'gggg::1',
  '12345::1', '::1.2.3.4', '0:0:0:0:0:0:0:1', 'FE80::ABCD', '[::1', '1.2.3.4:502', '%eth0', 'fe80::1%', '10.0.0.1%x',
  '::ffff:1.2.3', '::0:1', '0::0', '192.168.001.010', '999.0.0.1', '1e3.0.0.1', '0x7f.0.0.1', 'host_name', '-', '.'];
const cases = hosts.map((h) => ({ host: h, kind: m.classifyHost(h), privateOrLoopback: m.isPrivateOrLoopbackHost(h) }));
// String(x || '') wie die Route: Nicht-Zeichenketten
for (const v of [null, 0, 5, true, false]) cases.push({ hostValue: v, kind: m.classifyHost(String(v || '')), privateOrLoopback: m.isPrivateOrLoopbackHost(String(v || '')) });
process.stdout.write(`${JSON.stringify({ refCommit, cases }, null, 1)}\n`);
