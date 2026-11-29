// test/eos-plan-routes.test.js — Push-Empfang von EOS und Leitstand-Plan aus
// dem EOS-Monitor (2026-10-03). Harness wie test/inspector-routes.test.js.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createApiRoutes } from '../routes-api.js';

const REMOTE_IP = '203.0.113.5'; // TEST-NET-3 — never resolves to LAN
const LAN_IP = '192.168.1.42';
const API_TOKEN = 'plan-19-01-test-token-xxxxxxxxxxxxxxxx';

function mockRes() {
  const captured = { status: 0, headers: {}, body: '' };
  return {
    writeHead(code, headers) { captured.status = code; Object.assign(captured.headers, headers); },
    end(payload) { captured.body = payload; },
    _captured: captured,
  };
}

function makeReq(pathname, { method = 'GET', token = API_TOKEN, ip = REMOTE_IP } = {}) {
  const headers = { host: 'dvhub.test' };
  if (token) headers.authorization = `Bearer ${token}`;
  return { method, url: pathname, headers, socket: { remoteAddress: ip } };
}

function makeInspectorStub({ overrides = {} } = {}) {
  const def = {
    getPvProviders: async ({ from, to }) => ({ ok: false, error: 'not_implemented', stub: 'b1', window: { from, to } }),
    getLoad: async ({ from, to }) => ({ ok: false, error: 'not_implemented', stub: 'b2', window: { from, to } }),
    getEos: async ({ from, to }) => ({ ok: false, error: 'not_implemented', stub: 'b4', window: { from, to } }),
    getOptimizerCold: async () => ({ lastRunAt: '2026-05-19T10:00:00.000Z', daysSinceLastRun: 1.0, isStale: false, optimizer: 'internal' }),
  };
  return { ...def, ...overrides };
}

function mockCtx({ licenseActive = true, inspector = makeInspectorStub(), eosMonitor = null } = {}) {
  const cfg = {
    apiToken: API_TOKEN,
    epex: { enabled: false, timezone: 'Europe/Berlin' },
    optimizer: { enabled: false },
    schedule: { timezone: 'Europe/Berlin' },
    telemetry: { enabled: false },
    family: {},
    gridPositiveMeans: 'grid_import',
    keepalivePulseSec: 30,
    corsAllowedOrigins: [],
    allowedHosts: [],
    notifications: { enabled: false, providers: {} },
    integrations: { tesla: { enabled: false } },
    mqtt: {},
  };
  return {
    state: {
      meter: { ok: true, updatedAt: Date.now(), grid_total_w: 100 },
      victron: { soc: 50, batteryPowerW: 0, pvTotalW: 0, updatedAt: 0 },
      epex: { ok: false, data: [], updatedAt: 0 },
      energy: { day: null, importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0 },
      telemetry: { enabled: false, ok: false, dbPath: null, lastError: null, lastWriteAt: 0 },
      keepalive: { modbusLastQuery: null, appPulse: { periodSec: 30 } },
      schedule: { rules: [], config: {}, active: {}, lastWrite: {}, manualOverride: {}, lastEvalAt: 0 },
      ctrl: { forcedOff: false, offUntil: 0, lastSignal: 'init', updatedAt: 0, dvControl: null },
      log: [],
      forecast: null,
    },
    inspector,
    eosMonitor,
    getCfg: () => cfg,
    getRawCfg: () => cfg,
    getLoadedConfig: () => ({ exists: true, valid: true, needsSetup: false }),
    getConfigPath: () => '/tmp/config.json',
    getConfigDefinition: () => [],
    getAppVersion: () => ({ version: '0.9.0-test' }),
    getTransportType: () => 'modbus',
    getAppDir: () => '/tmp',
    getRepoRoot: () => '/tmp',
    getServiceActionsEnabled: () => false,
    getServiceName: () => 'dvhub',
    getServiceUseSudo: () => false,
    runServiceCommand: async () => ({ ok: true, stdout: 'active' }),
    controlValue: () => 'off',
    pushLog: () => {},
    telemetrySafeWrite: () => {},
    needsSetup: () => false,
    epexNowNext: () => null,
    expireLeaseIfNeeded: () => {},
    buildSystemDiscoveryPayload: async () => ({ ok: true }),
    licenseService: {
      // Mimic services/license/index.js: requirePro returns true when license active,
      // else writes 403 {error:'pro_required',feature:<whitelisted>} and returns false.
      requirePro(req, res, featureName) {
        const ALLOWED = new Set(['family-dashboard','forecast-inspector-eos']);
        const feat = ALLOWED.has(featureName) ? featureName : 'unknown';
        if (licenseActive) return true;
        const body = JSON.stringify({ error: 'pro_required', feature: feat });
        res.writeHead(403, { 'content-type': 'application/json; charset=utf-8', 'content-length': Buffer.byteLength(body) });
        res.end(body);
        return false;
      },
      getStatus: () => (licenseActive ? 'active' : 'none'),
    },
  };
}

async function dispatch(ctx, req) {
  const routes = createApiRoutes(ctx);
  const res = mockRes();
  const url = new URL(req.url, `http://${req.headers.host}`);
  await routes.handleRequest(req, res, url);
  return res._captured;
}


function monitorStub({ enabled = true, plan = null, status = 'up' } = {}) {
  const m = { notified: 0 };
  m.status = () => ({ enabled, status, reachable: enabled && status !== 'down', push: { active: m.notified > 0, lastAt: null, count: m.notified } });
  m.displayPlan = async () => plan;
  m.notifySolutionReady = async () => { m.notified += 1; };
  return m;
}

const rows = Array.from({ length: 768 }, (_, i) => ({ ts_utc: new Date(Date.UTC(2026, 9, 3, 9) + i * 900_000).toISOString(), socPct: 50 }));
const solution = { generatedAt: '2026-10-03T11:13:46+02:00', validFrom: rows[0].ts_utc, validUntil: rows[767].ts_utc, slotMinutes: 15, kpis: {}, rows };

test('POST /api/eos/solution-ready — von der Box selbst: 204, Monitor holt', async () => {
  const eosMonitor = monitorStub();
  const ctx = mockCtx({ eosMonitor });
  const req = makeReq('/api/eos/solution-ready', { method: 'POST', token: null, ip: '127.0.0.1' });
  req.resume = () => {};
  const captured = await dispatch(ctx, req);
  assert.equal(captured.status, 204, `body=${captured.body}`);
  assert.equal(eosMonitor.notified, 1);
});

test('POST /api/eos/solution-ready — aus dem LAN mit Token: 403 (nur Loopback)', async () => {
  const eosMonitor = monitorStub();
  const ctx = mockCtx({ eosMonitor });
  const req = makeReq('/api/eos/solution-ready', { method: 'POST', ip: LAN_IP });
  req.resume = () => {};
  const captured = await dispatch(ctx, req);
  assert.equal(captured.status, 403);
  assert.equal(eosMonitor.notified, 0);
});

test('GET /api/eos/plan — Plan aus dem Monitor, gekürzt auf 300 Zeilen, ohne Token im LAN', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub({ plan: { data: solution, at: Date.UTC(2026, 9, 3, 9, 14), current: false } }) });
  const captured = await dispatch(ctx, makeReq('/api/eos/plan', { token: null, ip: LAN_IP }));
  assert.equal(captured.status, 200, `body=${captured.body}`);
  const body = JSON.parse(captured.body);
  assert.equal(body.available, true);
  assert.equal(body.output.generatedAt, solution.generatedAt);
  assert.equal(body.output.rows.length, 300);
  assert.equal(body.output.totalCount, 768);
  assert.equal(body.plan.current, false, 'Plan von vor dem EOS-Neustart bleibt sichtbar');
});

test('GET /api/eos/plan — noch kein Plan: available ohne output; EOS aus: eos_off', async () => {
  let body = JSON.parse((await dispatch(mockCtx({ eosMonitor: monitorStub() }), makeReq('/api/eos/plan'))).body);
  assert.equal(body.output, null);
  assert.equal(body.available, true);
  body = JSON.parse((await dispatch(mockCtx({ eosMonitor: monitorStub({ enabled: false }) }), makeReq('/api/eos/plan'))).body);
  assert.deepEqual([body.available, body.reason], [false, 'eos_off']);
});

// DVhub 1.0.10 (Christin 05.11.2026): Läufe dauern im Mittel lange → der
// Leitstand schlägt 100 Generationen und Steuerzeitraum „automatisch“ vor.
test('GET /api/eos/plan — mittlere Laufdauer und Hinweis bei langen Läufen', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub({ plan: { data: solution, at: Date.UTC(2026, 9, 3, 9, 14), current: true } }) });
  ctx.state.optimizer = { eosRun: { avgDurationS: 900, recentRuns: 6, lastDurationS: 880 } };
  let body = JSON.parse((await dispatch(ctx, makeReq('/api/eos/plan', { token: null, ip: LAN_IP }))).body);
  assert.deepEqual(body.run, { avgDurationS: 900, recentRuns: 6, lastDurationS: 880, secPerControlHour: null, avgControlHours: null });
  assert.match(body.runHint.text, /im Mittel 15 min/);
  assert.deepEqual(body.runHint.suggest, { generations: 100, controlHorizon: 'auto' });
  ctx.state.optimizer.eosRun.avgDurationS = 200;
  body = JSON.parse((await dispatch(ctx, makeReq('/api/eos/plan', { token: null, ip: LAN_IP }))).body);
  assert.equal(body.runHint, null);
});

// 1.0.11 (Christin 12.11.2026): Mit der Preisprognose bis zu ~5 Tage
// vorausplanen — Hinweis mit Laufzeit-Schätzung aus den gemessenen Läufen,
// am EOS-Fahrplan und für die Einstellungen (/api/price/outlook).
test('GET /api/eos/plan und /api/price/outlook — Hinweis „Tage im Voraus“ mit Laufzeit für dieses Gerät', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub({ plan: { data: solution, at: Date.UTC(2026, 9, 3, 9, 14), current: true } }) });
  Object.assign(ctx.getCfg().epex, { enabled: true, bzn: 'DE-LU', priceSource: 'dvhub' });
  ctx.getCfg().optimizer.eosProxy = { enabled: true };
  const now = Date.now();
  const hour0 = now - (now % 3_600_000);
  const hours = Array.from({ length: 140 }, (_, i) => ({ ms: hour0 + i * 3_600_000, p10: 50, p50: 80, p90: 120, leadDays: 1 }));
  const outlook = { issuedAt: new Date(now).toISOString(), issuedMs: now, biddingZone: 'DE-LU', hours };
  ctx.priceOutlook = { current: () => ({ status: 'live', reason: null, outlook, issuedAt: outlook.issuedAt, fetchedAt: outlook.issuedAt, unavailableSince: null }) };
  // Feste Preise bis zur vollen Stunde + 34 h.
  ctx.state.epex.data = Array.from({ length: 34 * 4 }, (_, i) => ({ ts: hour0 + i * 900_000, ct_kwh: 10 }));
  ctx.state.optimizer = {
    eosRun: { avgDurationS: 8.5, recentRuns: 8, lastDurationS: 8, secPerControlHour: 0.25, avgControlHours: 34 },
    eosPriceTail: { used: true, lookahead: { pvUntil: new Date(now + 70 * 3_600_000).toISOString() } },
  };
  let body = JSON.parse((await dispatch(ctx, makeReq('/api/eos/plan', { token: null, ip: LAN_IP }))).body);
  assert.equal(body.run.secPerControlHour, 0.25);
  assert.ok(body.horizonHint, 'Hinweis am EOS-Fahrplan');
  assert.ok(body.horizonHint.targetHours >= 69 && body.horizonHint.targetHours <= 70, String(body.horizonHint.targetHours));
  assert.equal(body.horizonHint.limitedByPv, true);
  assert.match(body.horizonHint.text, /geschätzt 1[78] s statt 8,5 s/);
  body = JSON.parse((await dispatch(ctx, makeReq('/api/price/outlook', { token: null, ip: LAN_IP }))).body);
  assert.equal(body.horizonHint.targetHours >= 69, true, 'auch für die Einstellungen');
  assert.ok(Array.isArray(body.hours));
  // Codex b1afb66c (P2): Lücke in der Prognose bei +60 h → Ziel endet davor, nicht bei 120 h.
  ctx.state.optimizer.eosPriceTail = null;
  outlook.hours = hours.filter((h) => h.ms !== hour0 + 60 * 3_600_000);
  body = JSON.parse((await dispatch(ctx, makeReq('/api/eos/plan', { token: null, ip: LAN_IP }))).body);
  assert.ok(body.horizonHint.targetHours >= 59 && body.horizonHint.targetHours <= 60, String(body.horizonHint.targetHours));
  // Feste Preise reichen nicht über jetzt + 1 h 15 min: kein Schwanz, kein Hinweis.
  ctx.state.epex.data = ctx.state.epex.data.slice(0, 2);
  body = JSON.parse((await dispatch(ctx, makeReq('/api/eos/plan', { token: null, ip: LAN_IP }))).body);
  assert.equal(body.horizonHint, null);
  // Prognose aus: kein Hinweis.
  ctx.getCfg().epex.priceOutlook = 'off';
  body = JSON.parse((await dispatch(ctx, makeReq('/api/eos/plan', { token: null, ip: LAN_IP }))).body);
  assert.equal(body.horizonHint, null);
});

// Bezugspreis-Prognose (Christin 19.11.2026): /api/price/outlook rechnet mit der
// wirksamen Preis-Konfiguration und der Zeitzone wie EOS (optimizer.timezone).
test('GET /api/price/outlook — Bezugspreis-Prognose je Viertelstunde aus der wirksamen Preis-Konfiguration', async () => {
  const ctx = mockCtx();
  Object.assign(ctx.getCfg().epex, { enabled: true, bzn: 'DE-LU', priceSource: 'dvhub' });
  ctx.getCfg().optimizer.timezone = 'Europe/Berlin';
  ctx.getCfg().userEnergyPricing = {
    mode: 'dynamic',
    dynamicComponents: { energyMarkupCtKwh: 2, gridChargesCtKwh: 10, leviesAndFeesCtKwh: 3, vatPct: 19 },
  };
  const now = Date.now();
  const hour0 = now - (now % 3_600_000);
  const realEnd = hour0 + 34 * 3_600_000;
  const hours = Array.from({ length: 60 }, (_, i) => ({ ms: hour0 + i * 3_600_000, p10: 50, p50: 80, p90: 120, leadDays: 1 }));
  const outlook = { issuedAt: new Date(now).toISOString(), issuedMs: now, biddingZone: 'DE-LU', hours };
  ctx.priceOutlook = { current: () => ({ status: 'live', reason: null, outlook, issuedAt: outlook.issuedAt, fetchedAt: outlook.issuedAt, unavailableSince: null }) };
  ctx.state.epex.data = Array.from({ length: 34 * 4 }, (_, i) => ({ ts: hour0 + i * 900_000, ct_kwh: 10 }));
  const body = JSON.parse((await dispatch(ctx, makeReq('/api/price/outlook', { token: null, ip: LAN_IP }))).body);
  assert.equal(body.hours[0].ts, realEnd);
  assert.equal(body.importSlots.length, body.hours.length * 4);
  assert.equal(body.importSlots[0].ts, realEnd);
  assert.equal(body.importSlots[1].ts, realEnd + 900_000);
  // (8 + 15) × 1,19 = 27,37; (5 + 15) × 1,19 = 23,8; (12 + 15) × 1,19 = 32,13
  assert.deepEqual(body.importSlots[0], { ts: realEnd, p50: 27.37, p10: 23.8, p90: 32.13 });
});

// E-Auto-Frist (1.0.10): Der Plan reicht bis zur Abfahrt in geschätzte Preise —
// /api/eos/plan sagt es (control) und kennzeichnet die Zeilen.
test('GET /api/eos/plan — Steuerzeitraum des Plans und geschätzte Preise je Zeile', async () => {
  const gen = Date.parse(solution.generatedAt);
  const estimatedFrom = rows[40].ts_utc;
  const ctx = mockCtx({ eosMonitor: monitorStub({ plan: { data: solution, at: gen + 1000, current: true } }) });
  ctx.state.optimizer = { eosRun: { lastDurationS: 60, lastPlanControl: {
    hours: 17, realHours: 9, mode: 'full', reason: 'ev_deadline', deadline: { kind: 'ev', at: rows[68].ts_utc },
    estimatedFrom, deadlineCovered: true, runStartedAt: gen - 60_000, runDoneAt: gen + 500,
  } } };
  let body = JSON.parse((await dispatch(ctx, makeReq('/api/eos/plan', { token: null, ip: LAN_IP }))).body);
  assert.equal(body.control.reason, 'ev_deadline');
  assert.equal(body.control.estimatedFrom, estimatedFrom);
  assert.equal(body.control.deadline.kind, 'ev');
  assert.equal(body.output.rows[39].priceEstimated, undefined);
  assert.equal(body.output.rows[40].priceEstimated, true);
  assert.equal(body.output.rows[41].priceEstimated, true);
  // Plan aus einem anderen Lauf (älter/neuer): Steuerzeitraum unbekannt → keine Angabe.
  ctx.state.optimizer.eosRun.lastPlanControl.runStartedAt = gen + 3_600_000;
  ctx.state.optimizer.eosRun.lastPlanControl.runDoneAt = gen + 3_700_000;
  body = JSON.parse((await dispatch(ctx, makeReq('/api/eos/plan', { token: null, ip: LAN_IP }))).body);
  assert.equal(body.control, null);
  assert.equal(body.output.rows[41].priceEstimated, undefined);
});

test('GET /api/eos/plan — ohne Pro-Lizenz 403', async () => {
  const captured = await dispatch(mockCtx({ licenseActive: false, eosMonitor: monitorStub() }), makeReq('/api/eos/plan'));
  assert.equal(captured.status, 403);
});

// EOS neu starten aus der Oberfläche (2026-10-16, Feldfall: EOS antwortete, rechnete aber nicht).
function restarterStub({ canRestart = true, reason = null, result = { ok: true } } = {}) {
  const r = { calls: [] };
  r.status = () => ({ canRestart, reason, restarting: false, stallRestartMin: 90, stalledForMin: null, restarts: r.calls.length, lastRestart: null });
  r.restart = (opts) => { r.calls.push(opts); return Promise.resolve(result); };
  return r;
}

test('POST /api/eos/restart — lokal möglich: 202, Neustart über den Restarter (via ui)', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub() });
  ctx.eosRestarter = restarterStub();
  const captured = await dispatch(ctx, makeReq('/api/eos/restart', { method: 'POST', ip: LAN_IP }));
  assert.equal(captured.status, 202, `body=${captured.body}`);
  assert.equal(JSON.parse(captured.body).accepted, true);
  assert.equal(ctx.eosRestarter.calls.length, 1);
  assert.equal(ctx.eosRestarter.calls[0].via, 'ui');
});

test('POST /api/eos/restart — EOS im Container/entfernt: 409 mit Grund, kein Neustart', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub() });
  ctx.eosRestarter = restarterStub({ canRestart: false, reason: 'remote' });
  const captured = await dispatch(ctx, makeReq('/api/eos/restart', { method: 'POST', ip: LAN_IP }));
  assert.equal(captured.status, 409);
  assert.equal(JSON.parse(captured.body).error, 'remote');
  assert.equal(ctx.eosRestarter.calls.length, 0);
});

test('POST /api/eos/restart — zu schnell hintereinander: 429', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub() });
  ctx.eosRestarter = restarterStub({ result: { ok: false, error: 'too_soon' } });
  const captured = await dispatch(ctx, makeReq('/api/eos/restart', { method: 'POST', ip: LAN_IP }));
  assert.equal(captured.status, 429);
});

// Fehlt die sudoers-Regel, scheitert `sudo -n` sofort — dann darf die Route
// nicht „angestoßen“ melden (lokal beobachtet 2026-10-17: 202 trotz Fehler).
test('POST /api/eos/restart — sofort gescheitert (sudo verweigert): 502 mit Fehlertext', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub() });
  ctx.eosRestarter = restarterStub({ result: { ok: false, error: 'restart_failed', detail: 'sudo: a password is required' } });
  const captured = await dispatch(ctx, makeReq('/api/eos/restart', { method: 'POST', ip: LAN_IP }));
  assert.equal(captured.status, 502, `body=${captured.body}`);
  const body = JSON.parse(captured.body);
  assert.equal(body.error, 'restart_failed');
  assert.match(body.detail, /password is required/);
});

test('GET /api/eos/status — enthält den Neustart-Zustand', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub() });
  ctx.eosRestarter = restarterStub();
  const captured = await dispatch(ctx, makeReq('/api/eos/status', { ip: LAN_IP }));
  assert.equal(captured.status, 200);
  const body = JSON.parse(captured.body);
  assert.equal(body.restart.canRestart, true);
  assert.equal(body.restart.stallRestartMin, 90);
});

// Wächter im EOS-Container (2026-10-18): nur von der Box selbst, ohne Token.
test('GET /api/eos/restart-request — Loopback ohne Token: 200 mit requestedAt; aus dem LAN: 403', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub() });
  const polls = [];
  ctx.eosRestarter = { ...restarterStub(), helperPoll: (q) => { polls.push(q); return { requestedAt: 1234 }; } };
  const ok = await dispatch(ctx, makeReq('/api/eos/restart-request?boot=999', { token: null, ip: '127.0.0.1' }));
  assert.equal(ok.status, 200);
  assert.equal(JSON.parse(ok.body).requestedAt, 1234);
  assert.deepEqual(polls, [{ boot: '999' }]);
  const lan = await dispatch(ctx, makeReq('/api/eos/restart-request?boot=1', { ip: LAN_IP }));
  assert.equal(lan.status, 403);
  assert.equal(polls.length, 1);
});

// Codex 2026-10-18: mit gesetzter Host-Allowlist kam der Wächter (Host 127.0.0.1:8080)
// nicht durch das Host-Tor. Ausnahme nur für Box-interne Aufrufe von Loopback mit Loopback-Host.
test('Host-Allowlist: Wächter von 127.0.0.1 kommt durch, fremder Host oder andere Route nicht', async () => {
  const ctx = mockCtx({ eosMonitor: monitorStub() });
  ctx.getCfg().allowedHosts = ['dvhub.example.org'];
  ctx.eosRestarter = { ...restarterStub(), helperPoll: () => ({ requestedAt: null }) };
  const req = (path, host, ip = '127.0.0.1') => ({ ...makeReq(path, { token: null, ip }), headers: { host } });
  assert.equal((await dispatch(ctx, req('/api/eos/restart-request?boot=1', '127.0.0.1:8080'))).status, 200);
  assert.equal((await dispatch(ctx, req('/api/eos/restart-request?boot=1', 'localhost:8081'))).status, 200);
  assert.equal((await dispatch(ctx, req('/api/eos/restart-request?boot=1', 'rebind.attacker.example'))).status, 400, 'fremder Host bleibt gesperrt');
  assert.equal((await dispatch(ctx, req('/api/eos/restart-request?boot=1', '127.0.0.1:8080', LAN_IP))).status, 400, 'nicht von Loopback');
  assert.equal((await dispatch(ctx, req('/api/eos/status', '127.0.0.1:8080'))).status, 400, 'andere Routen unverändert');
});

test('GET /api/eos/plan — OHMRAKEL42 ist immer als Beta erkennbar, mit und ohne Plan; andere Fassungen ohne das Feld', async () => {
  const display = { data: solution, at: Date.UTC(2026, 9, 3, 9, 14), current: true };
  for (const [flavor, beta] of [['ohmrakel42', true], ['upstream-dm', false], ['upstream-genetic', false], ['unknown', false]]) {
    for (const plan of [display, null]) {
      const ctx = mockCtx({ eosMonitor: monitorStub({ plan, status: plan ? 'up' : 'down' }) });
      ctx.state.optimizer = { eos: { flavor, reachable: true, supported: true } };
      const captured = await dispatch(ctx, makeReq('/api/eos/plan'));
      assert.equal(captured.status, 200, `body=${captured.body}`);
      const body = JSON.parse(captured.body);
      const name = `${flavor}, ${plan ? 'mit' : 'ohne'} Plan`;
      assert.equal('ohmNotice' in body, beta, name);
      if (beta) assert.match(body.ohmNotice.text, /^EOS mit OHMRAKEL42 \(Beta\)\./, name);
    }
  }
});
