/**
 * Wallbox-Adapter fuer die EOS-Bruecke (eos-evcc-bridge.js).
 *
 * Gemeinsame Schnittstelle — jede Methode liefert { ok, error? }:
 *   charge(currentA)  laden mit diesem Strom je Phase
 *   stop()            nicht laden
 *   release()         Vorgabe zuruecknehmen: die Wallbox macht wieder, was sie
 *                     ohne DVhub machen wuerde
 *   status()          { ok, connected, charging, powerW, currentA, raw }
 * Optional (Fable R1 P2-5) — reine Strom-Obergrenze, ohne den Ladezustand zu
 * ändern (Grenze an einer Box, die DVhub nicht selbst steuert):
 *   limit(currentA, { resume }) höchstens dieser Strom; startet und stoppt nicht —
 *                              mit resume: zugleich DVhubs eigenen Stopp/Ladebefehl
 *                              aufheben, Strom zuerst (nie ungedeckelt frei)
 *   unlimit({ origCurrentA })  eigene Obergrenze zurücknehmen (Strom von vorher)
 *   limitState({ limitA })     { known, active }: steht DVhubs Grenze noch?
 *
 * OpenEVSE (ESP32-Firmware v4/v5, auch Kinetos): Claims-API. Ein Claim ist die
 * Vorgabe eines Clients mit Prioritaet; DVhub meldet sich als eigener Client
 * (Vendor "Unregistered" 0xFFFE) und bekommt API-Prioritaet 500 — ein Eingriff
 * von Hand in der OpenEVSE (Manual, 1000), RFID, OCPP und Sicherheitsgrenzen
 * gewinnen immer. Quelle: openevse_esp32_firmware src/evse_man.h, api.yml.
 *
 * Fronius Wattpilot: nur WebSocket mit Passwort (services/wallbox/wattpilot.js),
 * sonst dieselben Schlüssel wie go-e API v2 (frc, amp, car, nrg).
 *
 * go-e (API v2, in der App "HTTP API v2" aktivieren): GET /api/set mit frc
 * (0 neutral, 1 aus, 2 an) und amp (Strom in A). Quelle: goecharger/
 * go-eCharger-API-v2 apikeys-en.md; evcc charger/go-e.go nutzt bei v2 genauso
 * frc + amp.
 */
import { VICTRON_WALLBOX_BLOCKED_TEXT } from './victron-host.js';
import http from 'node:http';
import https from 'node:https';
import { isReadOnlyMode } from '../../read-only-guard.js';
import { getWattpilotConnection } from './wattpilot.js';
import { checkStep, mayProceed, STEP_ABORTED } from './steps.js';

// Lese-Modus (DVHUB_READ_ONLY=1, read-only-guard.js) auch für die Wallbox:
// eine Zweit-/Testinstanz mit kopierter Prod-Konfiguration darf die echte
// Wallbox nicht steuern. Lesen (status) bleibt erlaubt.
const READ_ONLY = Object.freeze({ ok: false, error: 'read_only' });
function guardWrites(adapter) {
  for (const k of ['charge', 'stop', 'release', 'limit', 'unlimit', 'setPhases', 'restoreCurrent']) {
    const fn = adapter[k];
    if (typeof fn === 'function') adapter[k] = (...a) => (isReadOnlyMode() ? Promise.resolve(READ_ONLY) : fn(...a));
  }
  return adapter;
}

// Vendor 0xFFFE (Unregistered) << 16 | 0x0D01 ("DVhub"). evcc nutzt 0x00040001.
export const OPENEVSE_DVHUB_CLIENT = 0xFFFE0D01;

function request(urlStr, { method = 'GET', body, auth, timeoutMs = 5000 } = {}) {
  return new Promise((resolve) => {
    let url;
    try { url = new URL(urlStr); } catch (e) { resolve({ ok: false, error: `invalid url: ${e.message}` }); return; }
    const client = url.protocol === 'https:' ? https : http;
    const payload = body === undefined ? null : JSON.stringify(body);
    const headers = { accept: 'application/json' };
    if (payload !== null) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    if (auth?.username) headers.authorization = 'Basic ' + Buffer.from(`${auth.username}:${auth.password || ''}`).toString('base64');
    const req = client.request(url, { method, headers, timeout: timeoutMs }, (res) => {
      let raw = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { raw += c; if (raw.length > 1_000_000) req.destroy(new Error('payload too large')); });
      res.on('end', () => {
        let data;
        try { data = raw ? JSON.parse(raw) : null; } catch { data = raw; }
        if (res.statusCode >= 200 && res.statusCode < 300) resolve({ ok: true, status: res.statusCode, data });
        else resolve({ ok: false, status: res.statusCode, error: `HTTP ${res.statusCode}`, data });
      });
    });
    req.on('timeout', () => req.destroy(new Error('wallbox timeout')));
    req.on('error', (e) => resolve({ ok: false, error: e.message }));
    if (payload !== null) req.write(payload);
    req.end();
  });
}

/**
 * Ganze Ampere, nie unter 6 A (Norm-Minimum) — beide Boxen nehmen nur Ganzzahlen.
 * Abgeschnitten, damit nie mehr geladen wird als geplant. Dass 11 kW die
 * 16-A-Stufe meinen (15,94 A), regelt die Brücke (snapToWholeAmps).
 */
export function wholeAmps(currentA) {
  return Math.max(6, Math.floor(Number(currentA)));
}

/**
 * Hält ein ANDERER Regler an der OpenEVSE einen eigenen Auftrag (Claim)? Zwei
 * Regler mit gleicher Priorität blockieren sich: der ältere Auftrag gewinnt.
 * So blieb „Sofort laden 11 kW“ am 06.10.2026 bei 6 A (4,2 kW) — an der Box
 * stand ein fremder Auftrag mit 6 A.
 * @returns {{client:number, priority:number|null, state:string|null, chargeCurrentA:number|null}|null}
 */
export function findForeignClaim(claims, ownClient = OPENEVSE_DVHUB_CLIENT) {
  if (!Array.isArray(claims)) return null;
  const foreign = claims.filter((c) => c && Number(c.client) !== Number(ownClient)
    && (c.state === 'disabled' || Number.isFinite(Number(c.charge_current))));
  if (!foreign.length) return null;
  foreign.sort((a, b) => (Number(b.priority) || 0) - (Number(a.priority) || 0));
  const c = foreign[0];
  return {
    client: Number(c.client),
    priority: Number.isFinite(Number(c.priority)) ? Number(c.priority) : null,
    state: typeof c.state === 'string' ? c.state : null,
    chargeCurrentA: Number.isFinite(Number(c.charge_current)) ? Number(c.charge_current) : null
  };
}

export function createOpenEvseAdapter(getSettings) {
  const base = () => String(getSettings()?.url || '').replace(/\/+$/, '');
  const auth = () => ({ username: getSettings()?.username || '', password: getSettings()?.password || '' });
  const claimUrl = () => `${base()}/claims/${OPENEVSE_DVHUB_CLIENT}`;
  const opts = (extra) => ({ auth: auth(), timeoutMs: Number(getSettings()?.timeoutMs) || 5000, ...extra });

  const post = (body) => request(claimUrl(), opts({ method: 'POST', body: { ...body, auto_release: false } }));
  // Eigener Auftrag: Objekt, null (keiner) oder undefined (nicht lesbar).
  async function ownClaim() {
    const claims = await request(`${base()}/claims`, opts());
    if (!claims.ok || !Array.isArray(claims.data)) return undefined;
    return claims.data.find((c) => c && Number(c.client) === OPENEVSE_DVHUB_CLIENT) || null;
  }

  return guardWrites({
    type: 'openevse',
    isConfigured: () => Boolean(base()),
    // Mit Leistungsgrenze zusätzlich max_current: es begrenzt auch einen
    // Auftrag mit höherem Vorrang (Handbedienung an der Box).
    async charge(currentA, o = {}) {
      const amps = wholeAmps(currentA);
      return post({ state: 'active', charge_current: amps, ...(o.limited ? { max_current: amps } : {}) });
    },
    async stop() {
      return request(claimUrl(), opts({ method: 'POST', body: { state: 'disabled', auto_release: false } }));
    },
    async release() {
      const res = await request(claimUrl(), opts({ method: 'DELETE' }));
      // 404 = es gab keinen Claim — Ziel erreicht.
      return res.ok || res.status === 404 ? { ok: true } : res;
    },
    // Nur Obergrenze: Claim ohne state und charge_current — die Box lädt oder
    // pausiert weiter nach ihrer eigenen Regel (evse_man.cpp: ein Claim ohne
    // state setzt keinen Zustand, max_current deckelt den Strom).
    // Ersetzt auch einen eigenen Stopp-/Lade-Auftrag in einem Schritt (resume).
    // Sonst bleibt der eigene Zustand („Schnell“ bzw. „Aus“) stehen.
    async limit(currentA, { resume = false } = {}) {
      const amps = wholeAmps(currentA);
      const own = resume ? null : await ownClaim();
      if (own === undefined) return { ok: false, error: 'OpenEVSE: Aufträge nicht lesbar' };
      if (own?.state === 'active') return post({ state: 'active', charge_current: amps, max_current: amps });
      if (own?.state === 'disabled') return post({ state: 'disabled', max_current: amps });
      return post({ max_current: amps });
    },
    // Ohne den Claim gilt wieder, was vorher galt; ein eigener Zustand bleibt.
    async unlimit({ origCurrentA } = {}) {
      const own = await ownClaim();
      if (own === undefined) return { ok: false, error: 'OpenEVSE: Aufträge nicht lesbar' };
      if (own?.state === 'active') return post({ state: 'active', charge_current: wholeAmps(Number(origCurrentA) >= 6 ? origCurrentA : own.charge_current) });
      if (own?.state === 'disabled') return post({ state: 'disabled' });
      const res = await request(claimUrl(), opts({ method: 'DELETE' }));
      return res.ok || res.status === 404 ? { ok: true } : res;
    },
    async limitState(ref = {}) {
      const claims = await request(`${base()}/claims`, opts());
      if (!claims.ok || !Array.isArray(claims.data)) return { known: false };
      const own = claims.data.find((c) => c && Number(c.client) === OPENEVSE_DVHUB_CLIENT);
      return { known: true, active: !!own && Number(own.max_current) === wholeAmps(ref.limitA) };
    },
    // Not-Halt: steht DVhubs eigener Auftrag noch auf „aktiv“? Ohne lesbare
    // Auftragsliste: unbekannt.
    async dvhubState() {
      const claims = await request(`${base()}/claims`, opts());
      if (!claims.ok || !Array.isArray(claims.data)) return { known: false };
      const own = claims.data.find((c) => c && Number(c.client) === OPENEVSE_DVHUB_CLIENT);
      return { known: true, active: own?.state === 'active' };
    },
    async status() {
      const res = await request(`${base()}/status`, opts());
      if (!res.ok || typeof res.data !== 'object') return { ok: false, error: res.error || 'no status' };
      const d = res.data;
      // Fremde Aufträge mitlesen (best effort — ohne sie bleibt alles wie bisher).
      let foreignClaim = null;
      try {
        const claims = await request(`${base()}/claims`, opts());
        if (claims.ok) foreignClaim = findForeignClaim(claims.data);
      } catch { /* optional */ }
      return {
        ok: true,
        foreignClaim,
        connected: Number(d.vehicle) === 1,
        charging: String(d.status) === 'active' && Number(d.amp) > 0,
        powerW: Number.isFinite(Number(d.power)) ? Number(d.power) : null,
        currentA: Number.isFinite(Number(d.pilot)) ? Number(d.pilot) : null,
        vehicleSocPct: Number(d.battery_level) > 0 ? Number(d.battery_level) : null,
        raw: { status: d.status, state: d.state, vehicle: d.vehicle, pilot: d.pilot, amp: d.amp, max_current: d.max_current }
      };
    }
  });
}

export function createGoeAdapter(getSettings) {
  const base = () => String(getSettings()?.url || '').replace(/\/+$/, '');
  const opts = () => ({ timeoutMs: Number(getSettings()?.timeoutMs) || 5000 });
  const set = (query) => request(`${base()}/api/set?${query}`, opts());
  const expectOk = (res) => {
    // /api/set antwortet je Schluessel mit true oder einer Fehlermeldung.
    if (!res.ok) return res;
    const bad = res.data && typeof res.data === 'object'
      ? Object.entries(res.data).filter(([, v]) => v !== true)
      : [];
    return bad.length ? { ok: false, error: bad.map(([k, v]) => `${k}: ${v}`).join(', ') } : { ok: true };
  };

  async function ampThen(currentA, then, o) {
    const res = await set(`amp=${wholeAmps(currentA)}`);
    const cur = expectOk(res);
    if (!cur.ok) return cur;
    if (res.data?.amp !== true) return { ok: false, error: 'go-e: Strom nicht bestätigt' };
    return mayProceed(o) ? expectOk(await set(then)) : STEP_ABORTED;
  }

  return guardWrites({
    type: 'goe',
    isConfigured: () => Boolean(base()),
    // Mit Leistungsgrenze erst der Strom (ausdrücklich bestätigt), dann laden.
    async charge(currentA, o = {}) {
      return o.limited ? ampThen(currentA, 'frc=2', o) : expectOk(await set(`amp=${wholeAmps(currentA)}&frc=2`));
    },
    async stop() {
      return expectOk(await set('frc=1'));
    },
    async release() {
      return expectOk(await set('frc=0'));
    },
    // Nur Obergrenze: amp, frc bleibt (von Hand gestoppt bleibt gestoppt).
    // resume: amp und frc=0 in EINER Anfrage — die Box ist nie ohne Grenze frei.
    // stepwise (Brücke): amp zuerst und einzeln bestätigt, dann frc=0.
    async limit(currentA, { resume = false, stepwise = false, proceed } = {}) {
      if (resume && stepwise) return ampThen(currentA, 'frc=0', { proceed });
      return expectOk(await set(`amp=${wholeAmps(currentA)}${resume ? '&frc=0' : ''}`));
    },
    async unlimit({ origCurrentA } = {}) {
      const a = Number(origCurrentA);
      return Number.isFinite(a) && a >= 6 ? expectOk(await set(`amp=${Math.floor(a)}`)) : { ok: true };
    },
    async limitState(ref = {}) {
      const res = await request(`${base()}/api/status?filter=amp,frc`, opts());
      if (!res.ok || typeof res.data !== 'object' || res.data === null) return { known: false };
      return { known: true, active: Number(res.data.amp) === wholeAmps(ref.limitA) };
    },
    // Not-Halt: DVhub lädt mit frc=2 und seinem Strom — beides muss noch stehen
    // (zuletzt bestätigter oder zuletzt versuchter Strom).
    async dvhubState(ref = {}) {
      const res = await request(`${base()}/api/status?filter=amp,frc`, opts());
      if (!res.ok || typeof res.data !== 'object') return { known: false };
      const currents = (ref.currentAs || []).filter((c) => Number.isFinite(Number(c)));
      const ampOk = !currents.length || currents.some((c) => Number(res.data.amp) === wholeAmps(c));
      return { known: true, active: Number(res.data.frc) === 2 && ampOk };
    },
    async status() {
      const res = await request(`${base()}/api/status?filter=car,amp,frc,alw,nrg,fwv`, opts());
      if (!res.ok || typeof res.data !== 'object') return { ok: false, error: res.error || 'no status' };
      const d = res.data;
      const car = Number(d.car);
      const totalW = Array.isArray(d.nrg) && Number.isFinite(Number(d.nrg[11])) ? Number(d.nrg[11]) : null;
      return {
        ok: true,
        connected: car >= 2 && car <= 4,
        charging: car === 2,
        carState: car === 3 ? 'waiting' : car === 4 ? 'complete' : car === 2 ? 'charging' : null,
        powerW: totalW,
        currentA: Number.isFinite(Number(d.amp)) ? Number(d.amp) : null,
        vehicleSocPct: null,
        raw: { car: d.car, amp: d.amp, frc: d.frc, alw: d.alw, fwv: d.fwv }
      };
    }
  });
}

/**
 * Fronius Wattpilot über die gemeinsame WebSocket-Verbindung (wattpilot.js).
 * Gleiche Bedeutung wie beim go-e: frc 0 neutral / 1 aus / 2 an, amp in A.
 */
export function createWattpilotAdapter(getSettings, deps) {
  const conn = () => getWattpilotConnection(getSettings() || {}, deps);
  const configured = () => Boolean(String(getSettings()?.host || '').trim() && getSettings()?.password);

  return guardWrites({
    type: 'wattpilot',
    isConfigured: configured,
    async charge(currentA, o) {
      const c = conn();
      const st = await c.readStatus();
      if (!st.ok) return st;
      // Nie über dem, was die Box selbst erlaubt (ama = Absicherung/Kabel).
      const max = Number(st.status.ama);
      const amps = Number.isFinite(max) && max >= 6 ? Math.min(wholeAmps(currentA), max) : wholeAmps(currentA);
      if (!mayProceed(o)) return STEP_ABORTED;
      const amp = await c.setValue('amp', amps);
      if (!amp.ok) return amp;
      return mayProceed(o) ? c.setValue('frc', 2) : STEP_ABORTED;
    },
    async stop() {
      return conn().setValue('frc', 1);
    },
    async release() {
      return conn().setValue('frc', 0);
    },
    // Nur Obergrenze wie beim go-e: amp (nie über ama), frc bleibt.
    // resume: erst amp (quittiert), dann frc=0 — scheitert amp, bleibt der Stopp.
    async limit(currentA, { resume = false, proceed } = {}) {
      const c = conn();
      const st = await c.readStatus();
      if (!st.ok) return st;
      const max = Number(st.status.ama);
      const amp = await c.setValue('amp', Number.isFinite(max) && max >= 6 ? Math.min(wholeAmps(currentA), max) : wholeAmps(currentA));
      if (!amp.ok || !resume) return amp;
      return mayProceed({ proceed }) ? c.setValue('frc', 0) : STEP_ABORTED;
    },
    async unlimit({ origCurrentA } = {}) {
      const a = Number(origCurrentA);
      return Number.isFinite(a) && a >= 6 ? conn().setValue('amp', Math.floor(a)) : { ok: true };
    },
    async limitState(ref = {}) {
      const res = await conn().readStatus();
      if (!res.ok) return { known: false };
      const max = Number(res.status?.ama);
      const want = Number.isFinite(max) && max >= 6 ? Math.min(wholeAmps(ref.limitA), max) : wholeAmps(ref.limitA);
      return { known: true, active: Number(res.status?.amp) === want };
    },
    // Wie go-e, der Strom nach der Begrenzung durch die Box (ama).
    async dvhubState(ref = {}) {
      const res = await conn().readStatus();
      if (!res.ok) return { known: false };
      const max = Number(res.status?.ama);
      const want = (c) => (Number.isFinite(max) && max >= 6 ? Math.min(wholeAmps(c), max) : wholeAmps(c));
      const currents = (ref.currentAs || []).filter((c) => Number.isFinite(Number(c)));
      const ampOk = !currents.length || currents.some((c) => Number(res.status?.amp) === want(c));
      return { known: true, active: Number(res.status?.frc) === 2 && ampOk };
    },
    async status() {
      const res = await conn().readStatus();
      if (!res.ok) return { ok: false, error: res.error || 'no status' };
      const d = res.status;
      const car = Number(d.car);
      const totalW = Array.isArray(d.nrg) && Number.isFinite(Number(d.nrg[11])) ? Number(d.nrg[11]) : null;
      return {
        ok: true,
        connected: car >= 2 && car <= 4,
        charging: car === 2,
        carState: car === 3 ? 'waiting' : car === 4 ? 'complete' : car === 2 ? 'charging' : null,
        powerW: totalW,
        currentA: Number.isFinite(Number(d.amp)) ? Number(d.amp) : null,
        vehicleSocPct: null,
        raw: { car: d.car, amp: d.amp, frc: d.frc, ama: d.ama, serial: res.serial || null }
      };
    }
  });
}

/**
 * Victron EV Charging Station über den Modbus-TCP-Server des GX
 * (com.victronenergy.evcharger, CCGX-Modbus-TCP-register-list):
 *   3814 Maximalstrom · 3815 Modus (0 Manuell, 1 Automatisch, 2 Zeitplan)
 *   3825 Ladestrom und 3826 Start/Stopp — beide nur im Modus Manuell wirksam.
 * Laden/Stopp schalten deshalb auf Manuell; „Vorgabe zurücknehmen“ gibt die Box
 * an ihren Automatik-Modus zurück (PV-Überschuss nach Victron-Einstellung).
 * Die Unit-ID findet services/victron-gx/devices.js (dynamisch vergeben) oder
 * steht fest in wallbox.victron.unitId. Host/Port sind die des GX (cfg.victron).
 */
const EVCS = Object.freeze({ block: 3814, mode: 3815, setCurrent: 3825, startStop: 3826 });
const EVCS_MANUAL = 0;
const EVCS_AUTO = 1;

export function createVictronEvcsAdapter(getSettings, deps = {}) {
  function target() {
    const transport = deps.getTransport?.() || null;
    const v = deps.getVictron?.() || {};
    if (!v.host || !transport || transport.type === 'mqtt' || typeof transport.mbRequest !== 'function') return null;
    const fixed = Number(getSettings()?.unitId);
    const unitId = Number.isInteger(fixed) && fixed >= 1 && fixed <= 247 ? fixed : deps.findUnit?.('evcharger');
    if (!unitId) return null;
    return { transport, base: { host: v.host, port: v.port || 502, unitId, timeoutMs: Number(v.timeoutMs) || 2000 } };
  }
  const missing = () => ({ ok: false, error: deps.isBlocked?.() ? VICTRON_WALLBOX_BLOCKED_TEXT : 'keine Victron-Wallbox am GX gefunden (Modbus TCP am GX an?)' });
  // Mit diesem Profil nicht steuerbar (victron-host.js): vor jedem Zugriff ein
  // Fehler wie bei einem nicht erreichbaren GX, auch mitten im Befehl.
  const checkProfile = () => { if (deps.isBlocked?.()) throw new Error(VICTRON_WALLBOX_BLOCKED_TEXT); };

  async function readBlock(t) {
    checkProfile();
    const r = await t.transport.mbRequest({ ...t.base, fc: 3, address: EVCS.block, quantity: 13 });
    const regs = Array.isArray(r) ? r : r?.values;
    if (!Array.isArray(regs) || regs.length < 13) throw new Error('Victron-Wallbox: kurze Antwort');
    return { maxCurrentA: regs[0], mode: regs[1], powerW: regs[7], currentA: regs[9], status: regs[10], setCurrentA: regs[11], startStop: regs[12] };
  }
  async function write(t, address, value) {
    checkProfile();
    if (typeof t.transport.mbWriteSingle !== 'function') throw new Error('Modbus-Schreiben nicht verfügbar');
    await t.transport.mbWriteSingle({ ...t.base, address, value });
  }
  async function toManual(t, cur) {
    if (cur.mode !== EVCS_MANUAL) await write(t, EVCS.mode, EVCS_MANUAL);
  }
  async function guarded(fn) {
    const t = target();
    if (!t) return missing();
    try { return await fn(t); } catch (e) { return { ok: false, error: e?.message || String(e) }; }
  }

  return guardWrites({
    type: 'victron',
    isConfigured: () => Boolean(target()),
    charge: (currentA, opts = {}) => guarded(async (t) => {
      const cur = await readBlock(t);
      const max = Number(cur.maxCurrentA);
      const amps = Number.isFinite(max) && max >= 6 && max !== 0xffff ? Math.min(wholeAmps(currentA), max) : wholeAmps(currentA);
      checkStep(opts);
      // Mit Leistungsgrenze den Strom schon vor dem Wechsel auf „Manuell“
      // setzen (wirkt er dort noch nicht, folgt er gleich noch einmal).
      if (opts.limited && cur.mode !== EVCS_MANUAL) {
        try { await write(t, EVCS.setCurrent, amps); } catch { /* in „Automatik“ evtl. nicht schreibbar */ }
        checkStep(opts);
      }
      await toManual(t, cur);
      checkStep(opts);
      await write(t, EVCS.setCurrent, amps);
      checkStep(opts);
      await write(t, EVCS.startStop, 1);
      return { ok: true };
    }),
    stop: () => guarded(async (t) => {
      await toManual(t, await readBlock(t));
      await write(t, EVCS.startStop, 0);
      return { ok: true };
    }),
    release: () => guarded(async (t) => {
      await write(t, EVCS.mode, EVCS_AUTO);
      return { ok: true };
    }),
    // Not-Halt, begrenzte Handladung: nur der Strom, nie Modus oder Start —
    // und nur, solange die Box im Handbetrieb lädt.
    restoreCurrent: (currentA) => guarded(async (t) => {
      const cur = await readBlock(t);
      if (cur.mode !== EVCS_MANUAL || cur.startStop !== 1) return { ok: true, skipped: 'not_charging' };
      const max = Number(cur.maxCurrentA);
      await write(t, EVCS.setCurrent, Number.isFinite(max) && max >= 6 && max !== 0xffff ? Math.min(wholeAmps(currentA), max) : wholeAmps(currentA));
      return { ok: true };
    }),
    // Not-Halt: Manuell + Start und GENAU DVhubs Strom (nach der Begrenzung
    // durch den Maximalstrom der Box) stehen noch?
    dvhubState: async (ref = {}) => {
      const t = target();
      if (!t) return { known: false };
      try {
        const d = await readBlock(t);
        const max = Number(d.maxCurrentA);
        const want = (c) => (Number.isFinite(max) && max >= 6 && max !== 0xffff ? Math.min(wholeAmps(c), max) : wholeAmps(c));
        const currents = (ref.currentAs || []).filter((c) => Number.isFinite(Number(c)));
        const ampOk = !currents.length || currents.some((c) => Number(d.setCurrentA) === want(c));
        return { known: true, active: d.mode === EVCS_MANUAL && d.startStop === 1 && ampOk };
      } catch { return { known: false }; }
    },
    // Geräte-Identität: das wirklich angesprochene Ziel (GX, Port, aufgelöste Unit).
    identity: () => {
      const t = target();
      return t ? `victron|${t.base.host}|${t.base.port}|${t.base.unitId}` : null;
    },
    status: () => guarded(async (t) => {
      const d = await readBlock(t);
      const s = d.status;
      const error = s >= 8 && s <= 14;
      // DVhub-Lademodus wie bei go-e (frc): Automatik → pv, Manuell+Start → now, Manuell+Stopp → off.
      const mode = d.mode === EVCS_AUTO || d.mode === 2 ? 'pv' : d.mode === EVCS_MANUAL ? (d.startStop === 1 ? 'now' : 'off') : null;
      return {
        ok: true,
        connected: error ? null : s !== 0,
        charging: [2, 21, 22, 23].includes(s),
        carState: error ? 'error' : s === 3 ? 'complete' : [4, 5, 6, 7].includes(s) ? 'waiting' : s === 2 ? 'charging' : null,
        powerW: d.powerW === 0xffff ? null : d.powerW,
        currentA: d.currentA === 0xffff ? null : d.currentA,
        vehicleSocPct: null,
        raw: { mode, evcsMode: d.mode, status: s, startStop: d.startStop, setCurrentA: d.setCurrentA, maxCurrentA: d.maxCurrentA, unitId: t.base.unitId }
      };
    })
  });
}

/**
 * evcc als Adapter — dieselbe Schnittstelle ueber die bestehende Anbindung.
 * Stopp-Modus bleibt evcc-spezifisch (off / pv / minpv).
 */
export function createEvccAdapter(evccIntegration, getLoadpoint, getStopMode) {
  // beforeSetMode(mode): Haken der EOS-Brücke, unmittelbar VOR dem echten
  // setMode-Aufruf (nicht vor maxcurrent) — sie merkt sich so jeden Modus, den
  // DVhub gesetzt oder versucht hat (eos-evcc-bridge, Menge dvhubModes).
  const adapter = {
    type: 'evcc',
    modeHook: true,
    beforeSetMode: null,
    isConfigured: () => Boolean(evccIntegration?.getStatus?.().url),
    async charge(currentA, o) {
      const cur = await evccIntegration.setMaxCurrent(getLoadpoint(), currentA);
      if (!cur?.ok) return cur || { ok: false, error: 'maxcurrent failed' };
      if (!mayProceed(o)) return STEP_ABORTED;
      adapter.beforeSetMode?.('now');
      return evccIntegration.setMode(getLoadpoint(), 'now');
    },
    async stop() {
      const mode = getStopMode();
      adapter.beforeSetMode?.(mode);
      return evccIntegration.setMode(getLoadpoint(), mode);
    },
    // Nur den Ladestrom begrenzen (maxcurrent), Modus unverändert — für den
    // Netzanschluss-Deckel, wenn evcc im eigenen Modus lädt.
    async limit(currentA) {
      return evccIntegration.setMaxCurrent(getLoadpoint(), currentA);
    },
    // Phasen umschalten (1 oder 3, zurück auch 0 = automatisch), nur wenn evcc
    // den Ladepunkt als umschaltbar meldet (chargerPhases1p3p) — die Brücke
    // prüft das vorher.
    async setPhases(phases) {
      if (typeof evccIntegration?.setPhases !== 'function') return { ok: false, error: 'phases not supported' };
      return evccIntegration.setPhases(getLoadpoint(), phases);
    },
    async release() {
      // evcc kennt kein "Vorgabe zuruecknehmen". Bewusst nichts tun: so blieb
      // es schon vor den Adaptern — wer die Weitergabe abschaltet, findet evcc
      // im zuletzt gesetzten Modus und schaltet dort selbst um.
      return { ok: true };
    },
    // fresh: erst evcc neu abfragen (Not-Halt prüft so, ob der Modus noch
    // DVhubs ist); ohne frische Antwort kein Ergebnis.
    async status({ fresh = false } = {}) {
      if (fresh) {
        if (typeof evccIntegration?.refresh !== 'function') return { ok: false, error: 'keine frische Abfrage möglich' };
        const ok = await evccIntegration.refresh();
        if (!ok) return { ok: false, error: 'evcc nicht erreichbar' };
      }
      const lp = (evccIntegration?.getLoadpoints?.() || []).find((l) => l.id === getLoadpoint());
      if (!lp) return { ok: false, error: 'Ladepunkt nicht gefunden' };
      // phasesConfigured: eingestellte Phasen (0 = automatisch) — der Not-Halt
      // prüft so frisch, ob DVhubs Phasen-Vorgabe noch steht.
      return { ok: true, connected: lp.connected, charging: lp.charging, powerW: lp.chargePowerW, currentA: null, vehicleSocPct: lp.vehicleSocPct, raw: { mode: lp.mode, phasesConfigured: lp.phasesConfigured ?? null } };
    }
  };
  return guardWrites(adapter);
}
