// Golden-Vektoren für P16 Fern-Support-Paket aus Node @84694cce (services/support-bundle.js + config-redaction.js).
// Nur Attrappen-Geheimnisse (example-…), keine echten Zugänge.
// Aufruf: DVHUB_NODE_REF=<node-worktree>/dvhub node tools/node-vectors/support-bundle.mjs > crates/dvhub-ops/testdata/support-bundle-vectors.json
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const ref = process.env.DVHUB_NODE_REF;
const imp = (p) => import(pathToFileURL(path.join(ref, p)).href);
const { buildSupportBundle, supportBundleFilename } = await imp('services/support-bundle.js');

const NOW_ISO = '2026-12-08T10:40:00.000Z';
const NOW = Date.parse(NOW_ISO);
const H = 3600 * 1000;

const config = {
  apiToken: 'example-tok-0123456789',
  configSchemaVersion: 7,
  victron: { host: '192.168.1.19', transport: 'mqtt', mqtt: { username: 'example-user', password: 'example-pw' } },
  mqtt: { broker: 'mqtt://example-user:example-pw@broker.example.com:1883', password: 'example-pw' },
  telemetry: { enabled: true, database: { host: '127.0.0.1', password: 'example-db-pw' } },
  notifications: { providers: { telegram: { botToken: '123456:example-bot-token', chatId: '4711' }, ntfy: { token: 'tk_example_ntfy', url: 'https://ntfy.example.com/topic' } } },
  luox: { email: 'kunde@example.com', password: 'example-luox-pw' },
  dbBackup: { smb: { username: 'example-smb', password: 'example-smb-pw', host: '93.184.216.34' } },
  location: { note: 'Server 8.8.8.8 und 10.0.0.5, Kontakt admin@example.org' },
  hex: 'a'.repeat(40),
  weird: { apiKey: 'example-api-key-xyz', 'client-secret': 'example-s', nested: [{ token: 'x' }, 'Bearer abcdefghijklmnop'] },
};

const logRing = [
  { ts: new Date(NOW - 5 * H).toISOString(), event: 'old_event', level: 'info', ip: '203.0.113.7' },
  { ts: new Date(NOW - 2 * H).toISOString(), event: 'login', level: 'info', user: 'kunde@example.com', note: 'password=example-pw-123' },
  { ts: NOW - 30 * 60 * 1000, event: 'numeric_ts', level: 'warn', auth: 'Bearer eyJhbGciOiJIUzI1NiJ9.example.signature' },
  { at: new Date(NOW - 10 * 60 * 1000).toISOString(), event: 'at_field', level: 'info' },
  { timestamp: 'kein datum', event: 'bad_date', level: 'info' },
  { event: 'undated', level: 'info', url: 'http://u:example-pw@192.168.1.2/x' },
  { ts: null, at: new Date(NOW - 7 * H).toISOString(), event: 'null_ts_old_at', level: 'info' },
  0,
  '',
  false,
  null,
  'nur text mit 1.2.3.4',
  42,
  { ts: NOW - 1000, event: 'newest', level: 'error', secretKey: 'example-secret-value' },
];
const auditEntries = [
  { ts: new Date(NOW - 3 * H).toISOString(), event: 'control_write', target: 'gridSetpointW', value: 1200, meta: { token: 'example-audit-token' } },
  { ts: new Date(NOW - 20 * 60 * 1000).toISOString(), event: 'config_saved', source: '198.51.100.20' },
  { ts: '2026-12-08T10:39:00Z', event: 'manual', valueText: 'Mail an info@example.net' },
];
const system = { node: 'v22.0.0', platform: 'linux', arch: 'arm64', uptimeSec: 123, serviceActive: 'active', transport: 'modbus', host: '93.184.216.34' };
const health = { configValid: true, needsSetup: false, telemetryEnabled: true, telemetryOk: false, err: 'connect 203.0.113.9 failed' };
const version = { version: '1.1.0-dev', versionLabel: 'v1.1.0-dev (abc1234)', revision: 'abc1234' };
const full = { version, system, migrations: { configSchemaVersion: 7, applied: ['a@b.de'] }, logRing, auditEntries, config, health };

const bundleCases = [
  { name: 'voll', sources: full, options: { nowIso: NOW_ISO } },
  { name: 'fenster_1h', sources: full, options: { nowIso: NOW_ISO, sinceMs: H } },
  { name: 'fenster_3h_cap2', sources: full, options: { nowIso: NOW_ISO, sinceMs: 3 * H, maxLogEntries: 2, maxAuditEntries: 2 } },
  { name: 'cap_bruch', sources: full, options: { nowIso: NOW_ISO, maxLogEntries: 2.5, maxAuditEntries: 0.5 } },
  { name: 'cap_negativ_text', sources: full, options: { nowIso: NOW_ISO, maxLogEntries: -3, maxAuditEntries: '2' } },
  { name: 'cap_null', sources: full, options: { nowIso: NOW_ISO, maxLogEntries: null, sinceMs: 0 } },
  { name: 'since_text', sources: full, options: { nowIso: NOW_ISO, sinceMs: '3600000' } },
  { name: 'since_negativ', sources: full, options: { nowIso: NOW_ISO, sinceMs: -5 } },
  { name: 'now_zahl', sources: full, options: { nowIso: NOW, sinceMs: H } },
  { name: 'now_kaputt', sources: full, options: { nowIso: 'gestern', sinceMs: H } },
  { name: 'leer', sources: {}, options: { nowIso: NOW_ISO } },
  { name: 'nulls', sources: { version: null, system: null, migrations: null, logRing: null, auditEntries: 'x', config: null, health: null }, options: { nowIso: NOW_ISO } },
  { name: 'config_leer_obj', sources: { config: {}, logRing: [], version: 'v1.0.12' }, options: { nowIso: NOW_ISO } },
  { name: 'config_falsch', sources: { config: '', system: 'host 8.8.4.4', health: [1, 'a@b.cd'] }, options: { nowIso: NOW_ISO } },
].map((c) => ({ ...c, out: buildSupportBundle(c.sources, c.options) }));

const fileCases = [
  [NOW_ISO, version],
  [NOW_ISO, { versionLabel: 'V1.0.12 (abc)' }],
  [NOW_ISO, { version: '', versionLabel: '' }],
  [NOW_ISO, 'v1.0.9'],
  [NOW_ISO, 'V2'],
  [NOW_ISO, ''],
  [NOW_ISO, null],
  [NOW_ISO, 1.5],
  [NOW_ISO, 0],
  [NOW_ISO, ['1.2']],
  [NOW_ISO, 'kunde@example.com'],
  [NOW_ISO, '1.0 build 93.184.216.34'],
  [NOW_ISO, 'vv1/../x y'],
  ['2026-01-02T03:04:05.678Z', 'v1'],
  ['kaputt:T.Z.Z', 'x'],
  [1796724000000, 'x'],
].map(([nowIso, v]) => ({ nowIso, version: v, out: supportBundleFilename(nowIso, v) }));

process.stdout.write(JSON.stringify({ node: '84694cce', bundleCases, fileCases }, null, 2) + '\n');
