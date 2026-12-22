// Golden-Vektoren für P16 relay.json (services/relay-sidecar.js @84694cce): readRelayState, ensureRelayFile,
// assignRelayFilePorts, putFileIfChanged auf echten Dateien in einem Wegwerf-Ordner. Ergebnis + Inhalt + Rechte danach.
// Aufruf: DVHUB_NODE_REF=<node-worktree>/dvhub node tools/node-vectors/relay-sidecar.mjs > crates/dvhub-ops/testdata/relay-sidecar-vectors.json
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const ref = process.env.DVHUB_NODE_REF;
const imp = (p) => import(pathToFileURL(path.join(ref, p)).href);
const R = await imp('services/relay-sidecar.js');

const OK = JSON.stringify({ host: 'support.dvhub.de', port: 47821, user: 'dvhub-support', shellPort: 49101, webPort: 49102 }, null, 2) + '\n';
// Anfangszustände: null = fehlt, { dir: true } = Ordner, { link: true } = Verweis auf gültige Datei, { big: true } > 64 KB
const starts = {
  fehlt: null,
  leer: '',
  blank: ' \n\t',
  kaputt: '{"host":',
  liste: '[1,2]',
  null_json: 'null',
  text_json: '"x"',
  ok: OK,
  ok_kompakt: '{"host":"eigenes-relay.example","port":22,"user":"x","shellPort":12001,"webPort":12002,"extra":1}',
  nur_ports: '{"shellPort":49001,"webPort":49002}',
  port_text: '{"host":"a.example","port":"22","user":"u","shellPort":"0","webPort":"04910"}',
  port_null: '{"host":null,"port":null,"user":"","shellPort":null}',
  port_0: '{"port":0}',
  shell_65536: '{"shellPort":65536}',
  port_bruch: '{"port":22.5}',
  port_bool: '{"port":true}',
  port_6stellig: '{"port":"000022"}',
  host_minus: '{"host":"-bad"}',
  host_lang: JSON.stringify({ host: 'a'.repeat(254) }),
  host_253: JSON.stringify({ host: 'a'.repeat(253) }),
  host_zahl: '{"host":5}',
  user_ziffer: '{"user":"1abc"}',
  user_punkt: '{"user":"_a.b-c"}',
  alt_extra: JSON.stringify({ host: 'alt', port: 1, user: 'alt', shellPort: 49101, webPort: 49102, extra: 'x' }),
  bom: '﻿' + OK,
  ordner: { dir: true },
  verweis: { link: true },
  gross: { big: true },
  float_port: '{"host":"a","port":22.0,"user":"u"}',
};

let n = 0;
function setup(start) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'p16-relay-'));
  const file = path.join(dir, 'relay.json');
  if (start === null) { /* fehlt */ } else if (typeof start === 'string') { fs.writeFileSync(file, start, { mode: 0o640 }); fs.chmodSync(file, 0o640); }
  else if (start.dir) fs.mkdirSync(file);
  else if (start.link) { fs.writeFileSync(path.join(dir, 'echt.json'), OK); fs.symlinkSync('echt.json', file); }
  else if (start.big) fs.writeFileSync(file, '{"host":"a","pad":"' + 'x'.repeat(70000) + '"}');
  n += 1;
  return { dir, file };
}
function after(dir, file) {
  let st = null;
  try { st = fs.lstatSync(file); } catch { /* fehlt */ }
  const kind = !st ? 'missing' : st.isSymbolicLink() ? 'link' : st.isDirectory() ? 'dir' : 'file';
  const text = kind === 'file' && st.size < 65536 ? fs.readFileSync(file, 'utf8') : null;
  const mode = kind === 'file' ? (st.mode & 0o777) : null;
  const rest = fs.readdirSync(dir).filter((f) => f.includes('.tmp-')).length;
  fs.rmSync(dir, { recursive: true, force: true });
  return { kind, text, mode, tmpLeft: rest };
}

const read = Object.entries(starts).map(([name, start]) => {
  const { dir, file } = setup(start);
  const r = R.readRelayState(file);
  after(dir, file);
  return { name, state: r.state, data: r.data, text: r.text };
});

const relays = [
  ['standard', R.RELAY_DEFAULTS],
  ['eigen', { host: 'relay.example.org', port: '2222', user: 'sup_1' }],
  ['host_leer', { host: '', port: 47821, user: 'x' }],
  ['port_0', { host: 'a', port: 0, user: 'x' }],
  ['port_text_kaputt', { host: 'a', port: 'abc', user: 'x' }],
  ['user_leer', { host: 'a', port: 1, user: '' }],
  ['user_falsch', { host: 'a', port: 1, user: 'b c' }],
  ['port_gross', { host: 'a', port: 70000, user: 'x' }],
];
const ensure = [];
for (const [name, start] of Object.entries(starts)) {
  for (const [rn, relay] of (name === 'ok' || name === 'fehlt' ? relays : relays.slice(0, 1))) {
    const { dir, file } = setup(start);
    const r = R.ensureRelayFile(file, relay);
    ensure.push({ start: name, relay: rn, relayIn: relay, r, after: after(dir, file) });
  }
}

const portSets = [
  ['zahlen', { shellPort: 49001, webPort: 49002 }],
  ['texte', { shellPort: '49001', webPort: '49002' }],
  ['gleich', { shellPort: 49001, webPort: 49001 }],
  ['null', { shellPort: 0, webPort: 49002 }],
  ['zu_gross', { shellPort: 70000, webPort: 49002 }],
  ['bruch', { shellPort: 49001.5, webPort: 49002 }],
  ['fehlt', { webPort: 49002 }],
  ['wie_ok', { shellPort: 49101, webPort: 49102 }],
  ['wie_ok_text', { shellPort: '49101', webPort: '49102' }],
];
const assign = [];
for (const [name, start] of Object.entries(starts)) {
  for (const [pn, ports] of (name === 'ok' || name === 'fehlt' ? portSets : portSets.slice(0, 1))) {
    const { dir, file } = setup(start);
    const r = R.assignRelayFilePorts(file, ports);
    assign.push({ start: name, ports: pn, portsIn: ports, r, after: after(dir, file) });
  }
}

const put = [];
for (const [name, start, text, mode] of [
  ['neu', null, 'Port 22\n', 0o600],
  ['neu_666', null, 'umask', 0o666],
  ['gleich_gleiche_rechte', 'abc', 'abc', 0o640],
  ['gleich_andere_rechte', 'abc', 'abc', 0o600],
  ['anders', 'abc', 'abcd\n', 0o644],
  ['leer_zu_text', '', 'x', 0o600],
  ['verweis', { link: true }, 'x', 0o600],
  ['ordner', { dir: true }, 'x', 0o600],
  ['gross', { big: true }, 'x', 0o600],
]) {
  const { dir, file } = setup(start);
  const r = R.putFileIfChanged(file, text, mode);
  put.push({ name, text, mode, r, after: after(dir, file) });
}

const codes = ['ENOSPC', 'EDQUOT', 'EROFS', 'EACCES', 'EPERM', 'EIO', 'ENOENT', 'ECHANGED', undefined].map((code) => ({ code: code ?? null, out: R.storageErrorCode(code ? { code } : null) }));

const starts_out = Object.fromEntries(Object.entries(starts).map(([k, v]) => [k, v]));
process.stdout.write(JSON.stringify({ node: '84694cce', defaults: R.RELAY_DEFAULTS, starts: starts_out, read, ensure, assign, put, codes }, null, 2) + '\n');
