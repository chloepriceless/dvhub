#!/usr/bin/env node
// Vektoren für config-redaction.js (@ Ref): redactUrlCreds, redactHostCreds, scrubText, scrubDeep, redactConfig,
// restoreRedacted, unchangedSecretPaths. Ausgabe: testdata/api/redaction-vectors.json.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-oracle/redaction-vectors.mjs
import path from 'node:path';
import { REF, refCommit, importRef, writeJson, HERE } from './lib.mjs';

const r = await importRef('config-redaction.js');
const OUT = path.join(HERE, '../../testdata/api/redaction-vectors.json');
// Zugangsdaten nur als Platzhalter (user:pass, *.example), sonst schlägt scripts/check-secrets.sh an.
const urls = ['', 'mqtt://user:pass@b.example:1883', 'mqtt://user@b.example', 'mqtt://:pass@b.example', 'HTTP://USER:PASS@Host.example:80/x?y=1#f', 'https://a b@h',
  'not a url @x', 'plain', 'mqtt://b:1883', 'ws://user:pass%41@h.example/p a', 'HTTP://USER:PASS@0x7f.1', 'tcp://user:pass@h.example:1883/',
  'mqtts://ü:ö@h.example', 'http://user:pass@h.example/a\\b', 'mqtt://user:pass@h.example?x y', 'x://user:pass@'];
const texts = ['', 'Bearer abcdefghijklmnop', 'token=supergeheim', 'password: "placeholder1"', 'APIKEY = abcdef123', 'eyJabcdefghijklmnopqrstuvwxyz',
  '0123456789abcdef0123456789abcdef', 'mail an a.b@example.com', 'mqtt://user:pass@localhost', '8.8.8.8 und 192.168.1.2 und 172.20.1.1 und 999.1.1.1 und 1.2.3.400',
  'v1.2.3.4', 'auth:\u00a0abcdefgh', 'secret=abc', 'Token="abc,def"', 'pwd=abcdefg}'];
const deep = [{ a: 'token=supergeheim', password: 'x', api_key: '', nested: { 'Signing-Key': 'k', list: ['8.8.8.8', 1, null] } }, ['Bearer abcdefghijklmnopq'], 'x', 5, null];
const cfgs = [
  {},
  { apiToken: 'abc', mqtt: { brokerUrl: 'mqtt://user:pass@b.example:1883', username: 'u', password: '***' }, monitoring: { pushUrl: 'https://k:s@up.example/push' } },
  { apiToken: '', telemetry: { database: { password: null, host: 'db', port: 5433 } }, meterSource: { http: { url: 'http://user:pass@m.example' }, modbus: { host: 'u:p@10.0.0.1' } } },
  { mqtt: ['arr'], victron: { mqtt: { password: 'vp', broker: 'mqtt://gx:1883' }, mqttCrossCheck: {} }, forecast: { weather: { provider: 'mqtt', mqtt: { brokerUrl: 'mqtt://w:1883', password: 'wp' } } } },
  { optimizer: { eosProxy: { remote: { token: 't', endpoint: 'https://eos.example', tokenEndpoint: 'https://t.example' } }, evHaToken: 'ha', evHaUrl: 'http://ha:8123' } },
  { dbBackup: { smb: { host: '//nas/share', username: 'u', password: 'p' } }, wallbox: { nrgkick: { host: '10.0.0.5', password: 'n' }, openevse: { url: 'http://evse', username: 'e', password: 'f' } } },
  { notifications: { providers: { ntfy: { topicUrl: 'https://ntfy.sh/x', token: 'tk' }, telegram: { botToken: 0, chatId: false } } }, luox: { partner: { clientSecret: 'cs' } } },
  { victron: { host: 'gx.local', mqtt: { schema: 'dvhub', username: 'vu' } }, mqtt: { brokerUrl: 'mqtt://hub:1883', password: 'hp' } },
  { telemetry: { database: { host: 'fe80::1', password: 'dbp' } } },
];
const redact = cfgs.map((c) => ({ in: c, out: r.redactConfig(c) }));
// Änderungen gegen den geschwärzten Stand: Zielwechsel, TLS-Hochstufung, Port, gleich.
const edits = [
  (x) => x,
  (x) => { x.mqtt = { ...(typeof x.mqtt === 'object' ? x.mqtt : {}), brokerUrl: 'mqtts://b:8883' }; return x; },
  (x) => { x.mqtt = { ...(typeof x.mqtt === 'object' ? x.mqtt : {}), brokerUrl: 'mqtt://anderer:1883' }; return x; },
  (x) => { x.mqtt = { ...(typeof x.mqtt === 'object' ? x.mqtt : {}), brokerUrl: 'mqtt://b:1884' }; return x; },
  (x) => { if (x.telemetry?.database) x.telemetry.database.port = 5434; return x; },
  (x) => { if (x.optimizer?.eosProxy?.remote) { x.optimizer.eosProxy.remote.endpoint = 'https://other.example/'; delete x.optimizer.eosProxy.remote.tokenEndpoint; } return x; },
  (x) => { if (x.victron?.mqtt) x.victron.mqtt.broker = 'mqtt://gx2:1883'; return x; },
  (x) => { if (x.forecast?.weather?.mqtt) x.forecast.weather.mqtt.brokerUrl = 'mqtts://w:8883'; return x; },
  (x) => { if (x.wallbox?.nrgkick) x.wallbox.nrgkick.host = '10.0.0.6'; if (x.dbBackup?.smb) x.dbBackup.smb.host = '//NAS/share/'; return x; },
  (x) => { if (x.notifications?.providers?.ntfy) x.notifications.providers.ntfy.topicUrl = 'http://ntfy.sh/x'; return x; },
];
const restore = [];
for (const c of cfgs) for (const [ei, e] of edits.entries()) {
  const incoming = e(JSON.parse(JSON.stringify(r.redactConfig(c))));
  restore.push({ edit: ei, current: c, incoming, out: r.restoreRedacted(incoming, c), unchanged: r.unchangedSecretPaths(r.restoreRedacted(incoming, c), c) });
}
writeJson(OUT, {
  ref: refCommit(), node: process.version,
  urls: urls.map((u) => ({ in: u, out: r.redactUrlCreds(u), host: r.redactHostCreds(u) })),
  texts: texts.map((t) => ({ in: t, out: r.scrubText(t) })),
  deep: deep.map((d) => ({ in: d, out: r.scrubDeep(d) })),
  redact, restore,
  redactedPaths: r.REDACTED_PATHS, secretTargetPaths: r.SECRET_TARGET_PATHS,
});
console.log(`redaction-vectors: ${urls.length + texts.length + deep.length + redact.length + restore.length} Fälle → ${OUT} (Referenz ${REF})`);
