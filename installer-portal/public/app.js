// installer-portal/public/app.js — Frontend-Logik (vanilla JS, kein Framework)
// Pull-Modell: die Anlage meldet sich bei uns; hier erzeugt der Installateur
// den Kopplungs-Code zur Appliance-ID und gibt eingehende Anfragen frei.
'use strict';

const $ = (sel, el) => (el || document).querySelector(sel);
const $$ = (sel, el) => Array.from((el || document).querySelectorAll(sel));

let mode = 'login'; // auth-Tab (Registrieren nur auf frischem Portal oder mit ALLOW_SELF_REGISTER)
let mustChangePassword = false;
let pairings = [];
let refreshTimer = null;
let isAdminUser = false;
let pairingsLoaded = false; // erst nach der ersten Antwort entscheiden, ob „Anlage koppeln“ offen ist
let addOpen = false;        // per „+“ geöffnet (bei 0 Anlagen immer offen)

async function api(path, opts = {}) {
  const res = await fetch(path, {
    method: opts.method || 'GET',
    headers: opts.body ? { 'content-type': 'application/json' } : undefined,
    body: opts.body ? JSON.stringify(opts.body) : undefined,
    credentials: 'same-origin',
  });
  let j = {};
  try { j = await res.json(); } catch { /* html oder leer */ }
  return { status: res.status, j };
}

function setView() {
  const authed = !!localStorage.getItem('dvportal-name');
  const pwOnly = authed && mustChangePassword;
  $('#authView').hidden = authed;
  $('#pwView').hidden = !pwOnly;
  $('#mainView').hidden = !authed || pwOnly;
  $('#adminView').hidden = true;
  $('#accountView').hidden = true;
  $('#logoutBtn').hidden = !authed;
  $('#adminBtn').hidden = !(authed && isAdminUser) || pwOnly;
  $('#accountBtn').hidden = !authed || pwOnly;
  $('#whoami').textContent = authed ? localStorage.getItem('dvportal-name') : '';
  if (refreshTimer) { clearInterval(refreshTimer); refreshTimer = null; }
  if (authed && !pwOnly) {
    refreshPairings();
    refreshTimer = setInterval(refreshPairings, 10000);
  }
}

// Angemeldete Ansichten: 'main' (Anlagen), 'account' (Konto), 'admin'.
function showView(name) {
  $('#mainView').hidden = name !== 'main';
  $('#accountView').hidden = name !== 'account';
  $('#adminView').hidden = name !== 'admin';
  if (name === 'admin') refreshAdmin();
  window.scrollTo({ top: 0 });
}
$('#adminBtn')?.addEventListener('click', () => showView('admin'));
$('#adminBackBtn')?.addEventListener('click', () => showView('main'));
$('#accountBtn')?.addEventListener('click', () => showView('account'));
$('#accountBackBtn')?.addEventListener('click', () => showView('main'));

// „Anlage koppeln“: offen bei 0 Anlagen, sonst nur nach Klick auf „+“.
function syncAddCard() {
  const none = pairings.length === 0;
  $('#addCard').hidden = !pairingsLoaded || (!none && !addOpen);
  $('#addCloseBtn').hidden = none;
}
function openAddCard() {
  addOpen = true;
  syncAddCard();
  $('#addCard').scrollIntoView({ behavior: 'smooth', block: 'start' });
  $('#addApplianceId').focus({ preventScroll: true });
}
$('#addCloseBtn')?.addEventListener('click', () => {
  addOpen = false;
  $('#addForm').reset();
  $('#addMsg').textContent = '';
  syncAddCard();
});

// ── Auth ─────────────────────────────────────────────────────────────────────
function setMode(m) {
  mode = m;
  $('#tabRegister').classList.toggle('active', m === 'register');
  $('#tabLogin').classList.toggle('active', m === 'login');
  $('#companyField').hidden = m === 'login';
  $('#setupField').hidden = m === 'login';
  $('#totpField').hidden = m !== 'login';
  $('#passkeyLoginBtn').hidden = m !== 'login';
  $('#authSubmit').textContent = m === 'register' ? 'Registrieren' : 'Anmelden';
  $('#authMsg').textContent = '';
}
$('#tabRegister').addEventListener('click', () => setMode('register'));
$('#tabLogin').addEventListener('click', () => setMode('login'));
setMode('login');

$('#authForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const name = $('#authName').value.trim();
  const password = $('#authPass').value;
  const msg = $('#authMsg');
  msg.textContent = '…';
  const { status, j } = mode === 'register'
    ? await api('/api/account', { method: 'POST', body: { name, company: $('#authCompany').value.trim(), password, setupToken: $('#authSetupToken').value || undefined } })
    : await api('/api/login', { method: 'POST', body: { name, password, totp: $('#authTotp').value.trim() || undefined } });
  if (!j.ok) {
    // 2FA: Feld einblenden und Fokus — der Nutzer hat das Passwort schon
    // korrekt eingetragen, jetzt fehlt/nur der Authenticator-Code.
    if (j.error === 'totp_ausstaendig' || j.error === 'totp_falsch') {
      $('#totpField').hidden = false;
      $('#authTotp').focus();
      msg.textContent = j.error === 'totp_falsch' ? '2FA-Code falsch — noch einmal versuchen.' : 'Bitte 2FA-Code aus deiner Authenticator-App eingeben.';
      return;
    }
    msg.textContent = { 'konto_existiert_bereits': 'Konto existiert bereits — bitte anmelden.',
      'name_reserviert': 'Dieser Username ist für Admins reserviert (Admin-Setup-Token nötig).',
      'anmeldung_fehlgeschlagen': 'Anmeldung fehlgeschlagen — Username oder Passwort falsch.',
      'rate_limited': 'Zu viele Versuche — bitte eine Minute warten.',
      'name_ungueltig': 'Username ungültig (max. 80 Zeichen, keine Steuerzeichen).',
      'registrierung_nur_durch_admin': 'Konten legt DVhub an — bitte beim DVhub-Team einen Zugang anfragen.',
    }[j.error] || `Fehler: ${j.error || status}`;
    return;
  }
  localStorage.setItem('dvportal-name', j.name);
  $('#authPass').value = ''; $('#authTotp').value = '';
  await refreshMe();
  setView();
});

// ── Passkeys (WebAuthn) ──────────────────────────────────────────────────────
const b64ToBuf = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));
const bufToB64 = (b) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');

$('#passkeyLoginBtn').addEventListener('click', async () => {
  const msg = $('#authMsg');
  const name = $('#authName').value.trim();
  if (!name) { msg.textContent = 'Erst den Username eintragen.'; return; }
  try {
    msg.textContent = 'Warte auf Passkey…';
    const { status, j } = await api('/api/passkey/login-begin', { method: 'POST', body: { name } });
    if (!j.ok) { msg.textContent = 'Passkey-Login für dieses Konto nicht verfügbar.'; return; }
    const assert = await navigator.credentials.get({ publicKey: {
      challenge: b64ToBuf(j.challenge),
      allowCredentials: (j.allow || []).map((id) => ({ id: b64ToBuf(id), type: 'public-key' })),
      userVerification: 'required', timeout: 60000,
    } });
    const r = await api('/api/passkey/login-finish', { method: 'POST', body: {
      name, id: assert.id, challenge: j.challenge,
      authenticatorData: bufToB64(assert.response.authenticatorData),
      clientDataJSON: bufToB64(assert.response.clientDataJSON),
      signature: bufToB64(assert.response.signature),
    } });
    if (!r.j.ok) { msg.textContent = `Passkey abgelehnt: ${r.j.error || r.status}`; return; }
    localStorage.setItem('dvportal-name', r.j.name);
    await refreshMe();
    setView();
  } catch (e) {
    msg.textContent = e.name === 'NotAllowedError' ? 'Passkey-Abbruch.' : `Passkey-Fehler: ${e.message}`;
  }
});

$('#logoutBtn').addEventListener('click', async () => {
  await api('/api/logout', { method: 'POST' });
  localStorage.removeItem('dvportal-name');
  setView();
});

// Zweite Bestätigung (Passwort bzw. 2FA-Code) für Passkey anlegen / 2FA einrichten.
const CONFIRM_ERR = {
  bestaetigung_noetig: 'Bitte zuerst bestätigen.', passwort_falsch: 'Passwort falsch.', totp_falsch: '2FA-Code falsch.',
  totp_bereits_benutzt: 'Dieser 2FA-Code ist schon benutzt — bitte den nächsten Code abwarten (höchstens 30 s).',
  zu_viele_versuche: 'Zu viele Fehlversuche — bitte 15 Minuten warten.', totp_gesperrt: '2FA vorübergehend gesperrt (zu viele falsche Codes).',
  rate_limited: 'Zu viele Versuche — eine Minute warten.',
};
function confirmInput(totpEnabled) {
  const i = document.createElement('input');
  i.style.maxWidth = '200px';
  if (totpEnabled) { i.placeholder = '2FA-Code zur Bestätigung'; i.inputMode = 'numeric'; i.maxLength = 6; i.autocomplete = 'one-time-code'; }
  else { i.type = 'password'; i.placeholder = 'Passwort zur Bestätigung'; i.autocomplete = 'current-password'; }
  return i;
}
const confirmBody = (totpEnabled, input) => (totpEnabled ? { code: input.value.trim() } : { password: input.value });

// Hinweis auf neue Passkeys der letzten 14 Tage (bis „Gesehen“ geklickt).
const SEC_EVENT_TEXT = { passkey_added: 'Neuer Passkey angelegt', totp_enabled: '2FA eingeschaltet', totp_disabled: '2FA ausgeschaltet',
  passkey_removed: 'Passkey entfernt', logout_all: 'Überall abgemeldet' };
function renderSecNotice(me) {
  const box = $('#secNotice');
  if (!box) return;
  // Pro Konto merken — sonst blendet „Gesehen“ an Konto A die Hinweise von Konto B aus.
  const seenKey = `dvportal-sec-seen:${String(me.name || '').toLowerCase()}`;
  let seen = '';
  try { seen = localStorage.getItem(seenKey) || ''; } catch { /* egal */ }
  const recent = (me.securityEvents || []).filter((e) => e.type === 'passkey_added'
    && Date.parse(e.at) > Date.now() - 14 * 86400_000 && String(e.at) > seen);
  box.replaceChildren();
  box.hidden = !recent.length;
  if (!recent.length) return;
  const last = recent[recent.length - 1];
  const t = document.createElement('span');
  t.textContent = `🔑 Neuer Passkey „${last.label || 'Passkey'}“ angelegt am ${new Date(last.at).toLocaleString('de-DE')}. `
    + 'Warst du das nicht? Unter „Konto“ den Passkey entfernen, „Überall abmelden“ und das Passwort ändern.';
  const ok = document.createElement('button');
  ok.type = 'button'; ok.className = 'btn tiny'; ok.textContent = 'Gesehen';
  ok.addEventListener('click', () => { try { localStorage.setItem(seenKey, String(last.at)); } catch { /* egal */ } box.hidden = true; });
  box.append(t, ok);
}

// ── Pairings ─────────────────────────────────────────────────────────────────
$('#addForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const msg = $('#addMsg');
  msg.textContent = 'Erzeuge Kopplungs-Code…';
  const body = {
    applianceId: $('#addApplianceId').value.trim(),
    name: $('#addName').value.trim(),
    customer: $('#addCustomer').value.trim(),
    sizeKwp: $('#addSize')?.value.trim() || undefined,
  };
  let { j } = await api('/api/pairings', { method: 'POST', body });
  // Eigene, schon gekoppelte Anlage (z. B. nach Neuinstallation): auf Wunsch
  // neu koppeln. Name, Kunde und Ertragsverlauf bleiben (2026-10-15).
  const own = (pairings || []).find((x) => x.applianceId === body.applianceId.toLowerCase());
  if (!j.ok && j.error === 'anlage_bereits_gekoppelt' && own
    && confirm('Diese Anlage ist schon gekoppelt. Neu koppeln? Die Anlage braucht dann den neuen Code; Name, Kunde und Ertragsverlauf bleiben erhalten.')) {
    ({ j } = await api('/api/pairings', { method: 'POST', body: { ...body, replace: true } }));
  }
  if (!j.ok) {
    msg.textContent = { 'anlage_bereits_gekoppelt': 'Diese Anlage ist bereits gekoppelt.',
      'anlage_bei_anderem_installateur_in_kopplung': 'Für diese Anlage läuft gerade eine Kopplung eines anderen Installateurs.',
      'appliance_id_ungültig': 'Appliance-ID ungültig — steht in der DVhub-Oberfläche unter Einstellungen → Status.',
    }[j.error] || `Fehler: ${j.error || 'unbekannt'}`;
    return;
  }
  $('#addForm').reset();
  msg.textContent = '';
  addOpen = false; // die neue Anlage erscheint als Karte mit Kopplungs-Code
  refreshPairings();
});

// Live-Anzeige (2026-10-21): Altersangaben ticken jede Sekunde; nach einem
// Kommando eine Minute lang alle 3 s nachfragen — die Anlage holt Kommandos
// beim nächsten Melden (≤ 30 s), das Ergebnis soll ohne Neuladen erscheinen.
let fastUntil = 0;
let lastRefreshAt = 0;
function refreshSoon() {
  fastUntil = Date.now() + 60_000;
  setTimeout(refreshPairings, 3000);
}
function tickAges() {
  for (const el of document.querySelectorAll('[data-age-iso]')) {
    el.textContent = (el.dataset.agePrefix || '') + fmtAge(el.dataset.ageIso || null);
  }
  if (Date.now() < fastUntil && Date.now() - lastRefreshAt >= 3000 && !$('#mainView').hidden) refreshPairings();
}
setInterval(tickAges, 1000);

async function refreshPairings() {
  lastRefreshAt = Date.now();
  const { status, j } = await api('/api/pairings');
  if (status === 401) { localStorage.removeItem('dvportal-name'); setView(); return; }
  pairings = j.pairings || [];
  pairingsLoaded = true;
  render();
}

const fmtW = (w) => w == null ? '–' : `${Math.round(w)} W`;
const fmtKw = (w) => w == null ? '–' : `${(Number(w) / 1000).toLocaleString('de-DE', { maximumFractionDigits: 2 })} kW`;
const P14A_KINDS = { ladepunkt: 'Ladepunkt', waermepumpe: 'Wärmepumpe', klima: 'Raumkühlung', speicher: 'Stromspeicher' };
const LP_STATES = { init: 'Start', unlimited_controlled: 'frei', limited: 'begrenzt', failsafe: 'Failsafe', unlimited_autonomous: 'frei (autonom)', disabled: '–' };

// Welche Steuerungen und Abregelungen für den Kunden gelten (DVhub meldet sie
// im Status, ältere Versionen nicht — dann bleibt der Block verborgen).
function renderControls(box, c) {
  if (!box) return;
  box.hidden = !c;
  if (!c) return;
  const ul = box.querySelector('ul');
  ul.replaceChildren();
  const row = (key, text, on = false) => {
    const li = document.createElement('li');
    if (on) li.className = 'on';
    const k = document.createElement('span');
    k.className = 'k';
    k.textContent = key;
    li.append(k, document.createTextNode(text));
    ul.append(li);
  };
  const time = (ts) => ts ? new Date(ts).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' }) : null;

  const dv = c.dv || {};
  const dvName = dv.profile === 'luox' ? 'LUOX' : 'Plexlog';
  if (dv.curtailed) row(`Direktvermarktung (${dvName})`, `abgeregelt${dv.until ? ` bis ${time(dv.until)}` : ''}`, true);
  else if (dv.limitPct != null && dv.limitPct < 100) row(`Direktvermarktung (${dvName})`, `Teilvorgabe ${dv.limitPct} %${dv.until ? ` bis ${time(dv.until)}` : ''}`, true);
  else row(`Direktvermarktung (${dvName})`, 'Freigabe');

  const np = c.negativePrice || {};
  row('§51 Negativpreise', np.active ? 'Abregelung aktiv' : (np.protection ? 'Schutz an, nicht aktiv' : 'Schutz aus'), np.active === true);

  const fl = c.feedInLimit || {};
  if (fl.blocked) row('Einspeisung', 'gesperrt (§9, kein Begrenzer)', true);
  else if (fl.limitW != null) {
    const SRC = { dv: 'DV-Teilvorgabe', eebus_lpp: '§9 EEBUS' };
    const src = Object.keys(fl.sources || {}).map((k) => SRC[k] || k).join(', ');
    row('Einspeisebegrenzung', `${fmtKw(fl.limitW)}${src ? ` (${src})` : ''}`, true);
  }

  const p = c.p14a;
  const eb = c.eebus;
  if (p || eb) {
    const via = [];
    if (eb) via.push(eb.gridPeer ? `EEBUS-Steuerbox ${eb.connected ? 'verbunden' : 'getrennt'}` : 'EEBUS ohne Steuerbox');
    if (p?.relay) via.push(`Relais ${p.relay.level == null ? 'ohne Signal' : p.relay.dimmed ? 'gedimmt' : 'frei'}`);
    if (p?.active) row('§14a Bezug', `begrenzt ≤ ${fmtKw(p.limitW)} (${p.source === 'relay' ? 'Relais' : 'EEBUS'})${p.belowPmin ? ` — unter der Mindestleistung ${fmtKw(p.pminW)}!` : ''}`, true);
    else row('§14a Bezug', `frei${via.length ? ` · ${via.join(', ')}` : ''}`);
    if (p?.active && via.length) row('§14a Quelle', via.join(', '));
    if (p && p.n > 0) {
      row('§14a Mindestleistung', `${fmtKw(p.pminW)} · ${p.n} ${p.n === 1 ? 'SteuVE' : `SteuVE, GZF ${String(p.gzf).replace('.', ',')}`}`);
      const devs = (p.devices || []).map((d) => `${d.name || P14A_KINDS[d.kind] || d.kind} ${fmtKw(d.powerW)}${d.control === 'direct' ? ' (Direktsteuerung)' : d.controllable ? '' : ' (nicht von DVhub gesteuert)'}`);
      if (devs.length) row('§14a Geräte', devs.join(', '));
    }
    if (eb?.lpp) row('§9 Einspeisung', eb.lpp.limitW != null ? `${LP_STATES[eb.lpp.state] || eb.lpp.state} ≤ ${fmtKw(eb.lpp.limitW)}` : (LP_STATES[eb.lpp.state] || eb.lpp.state), eb.lpp.limitW != null);
  }
}
const fmtEur = (v, sign = false) => v == null ? '–'
  : `${sign && v > 0 ? '+' : ''}${Number(v).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} €`;
const fmtNum = (v, digits = 0) => v == null ? '–' : Number(v).toLocaleString('de-DE', { maximumFractionDigits: digits });
const fmtDay = (iso) => iso ? `${iso.slice(8, 10)}.${iso.slice(5, 7)}.` : '';
const fmtStand = (iso) => {
  if (!iso) return '';
  if (iso.length <= 10) return fmtDay(iso);
  const d = new Date(iso);
  return `${d.toLocaleDateString('de-DE', { day: '2-digit', month: '2-digit' })} ${d.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' })}`;
};
const MONTHS = ['Jan', 'Feb', 'Mär', 'Apr', 'Mai', 'Jun', 'Jul', 'Aug', 'Sep', 'Okt', 'Nov', 'Dez'];
const fmtPct = (v) => v == null ? '–' : `${Math.round(v)} %`;
const fmtAge = (iso) => {
  if (!iso) return 'noch nie';
  const s = Math.round((Date.now() - Date.parse(iso)) / 1000);
  if (s < 60) return `vor ${s} s`;
  if (s < 3600) return `vor ${Math.round(s / 60)} min`;
  return `vor ${Math.round(s / 3600)} h`;
};

// M30 E8: Schutz des Sungrow Forced mode (nur wenn die Anlage ihn in bekannter Fassung meldet). Nie „OK“: es wird nur
// beschrieben, was die Anlage weiß. Alter Status (> 5 min) wird als veraltet markiert.
const FG_CAUSE_TEXT = { watchdog: 'vom Box-Watchdog zurückgenommen', probable: 'vermutlich vom Box-Watchdog', unknown: 'Ursache unbekannt' };
const fmtWhen = (iso) => { const d = new Date(iso); return Number.isFinite(d.getTime()) ? d.toLocaleString('de-DE', { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' }) : '?'; };
function renderForcedGuard(el, s) {
  const g = s && s.sungrowForcedGuard;
  if (!el) return;
  if (!g || g.v !== 1) { el.hidden = true; el.textContent = ''; return; }
  const hb = g.heartbeat || {};
  const parts = [];
  if (hb.alarm) parts.push(`⚠ Lebenszeichen für den Box-Watchdog wird nicht geschrieben${hb.failingSince ? ` (seit ${fmtWhen(hb.failingSince)})` : ''}`);
  else if (hb.dataOk === true) parts.push('Lebenszeichen wird geschrieben');
  else if (hb.runOk === true) parts.push('Lebenszeichen wird nur nach /run geschrieben (Datenordner nicht beschreibbar)');
  else parts.push('Lebenszeichen: unbekannt');
  const r = g.lastRelease;
  if (r && r.at) {
    parts.push(`⚠ Rücknahme durch den Box-Watchdog ${fmtWhen(r.at)}${r.ageS != null ? ` (Lebenszeichen ${r.ageS} s alt)` : ''}${r.modeWritten ? '' : ', Modus-Write nicht bestätigt'}`);
  } else parts.push('keine Rücknahme durch den Box-Watchdog bekannt (seit Systemstart der Box)');
  const f = g.lastFallback;
  if (f && FG_CAUSE_TEXT[f.cause]) parts.push(`letzter Rückfall ${fmtWhen(f.at)}: ${FG_CAUSE_TEXT[f.cause]}`);
  // Alter: wann DVhub den Stand gebildet hat (g.at); ältere DVhub ohne g.at → Zeit der Statusmeldung.
  const stand = g.at || s.ts;
  const ts = Date.parse(stand);
  if (!Number.isFinite(ts) || Date.now() - ts > 5 * 60_000) parts.push(`Stand ${Number.isFinite(ts) ? fmtWhen(stand) : 'unbekannt'}, veraltet`);
  el.hidden = false;
  el.textContent = `Sungrow Forced-Schutz: ${parts.join(' · ')}`;
}

// Fernzugriff fehlt der Lizenz wegen (Fehlercodes aus server.js, remoteLicenseError).
const REMOTE_LICENSE_HINT = {
  lizenz_erforderlich: 'Ohne gültige Pro-Lizenz sind Fern-Support und Update-Suche nicht möglich.',
  dvhub_update_erforderlich: 'Diese DVhub-Version lehnt Fern-Support und Update-Suche ab, solange Pro gesperrt ist. '
    + 'Bitte DVhub zuerst direkt auf der Box auf die neueste Version aktualisieren, das geht im Browser: '
    + 'Einstellungen → System → Updates (Docker: neues Image). '
    + 'Ist die Lizenz gültig und nur die Anlage zu groß, geht danach beides.',
};
// Lizenzzeile der Karte. Drei Fälle ohne Pro: gültige Lizenz bei zu großer
// Anlage (Support geht), ältere DVhub-Version (erst aktualisieren), keine gültige Lizenz.
function licenseText(lic, blocked) {
  const upTo = lic.maxKwp ? ` · bis ${fmtNum(lic.maxKwp, 1)} kWp` : '';
  if (lic.proActive) {
    return `Lizenz: Pro${upTo}${lic.systemKwp ? ` · in DVhub eingetragen ${fmtNum(lic.systemKwp, 2)} kWp` : ''}`;
  }
  if (!blocked) {
    return `Lizenz gültig${upTo}, aber ${lic.capacityOk === false
      ? 'die Anlage ist größer als die Lizenz' : 'die gemessene PV-Leistung ist höher, als die Lizenz abdeckt, und die Frist ist abgelaufen'}. `
      + 'Fern-Support und Update-Suche sind möglich, Pro-Funktionen und Live-Werte sind gesperrt. Für Pro eine größere Lizenz einspielen.';
  }
  if (blocked === 'dvhub_update_erforderlich') {
    return `${lic.capacityOk === false
      ? 'Lizenz vorhanden, aber die Anlage ist größer als die Lizenz: Pro-Funktionen sind gesperrt.'
      : 'Lizenz vorhanden, aber Pro-Funktionen sind gesperrt.'} ${REMOTE_LICENSE_HINT.dvhub_update_erforderlich}`;
  }
  return 'Keine gültige Pro-Lizenz — Status, Support-Tunnel und Updates erst mit Lizenz. Du kannst sie hier einspielen.';
}

const STATUS = {
  waiting:   ['wartet auf Anlage', 'warn'],
  requested: ['Anfrage eingetroffen', 'teal'],
  approved:  ['verbunden', 'ok'],
  declined:  ['abgelehnt', 'err'],
};

async function toggleErrors(aid, box, type = '') {
  const mk = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
  if (!box.hidden && !type) { box.hidden = true; return; }
  box.hidden = false;
  box.replaceChildren(mk('p', 'muted', 'Lade Fehlerprotokoll …'));
  const r = await api(`/api/pairings/${aid}/errors?limit=200${type ? `&type=${encodeURIComponent(type)}` : ''}`);
  box.replaceChildren();
  if (!r.j?.ok) { box.append(mk('p', 'muted', `Fehler: ${r.j?.error || r.status}`)); return; }
  if (!r.j.summary.length) { box.append(mk('p', 'muted', 'Keine Fehler gemeldet.')); return; }
  const sum = mk('table', 'err-summary');
  const head = mk('tr'); for (const h of ['Fehlerart', 'Anzahl', 'Zuerst', 'Zuletzt']) head.append(mk('th', '', h));
  sum.append(head);
  for (const s of r.j.summary) {
    const tr = mk('tr', type === s.type ? 'sel' : '');
    const tdType = mk('td'); const a = mk('a', '', s.type); a.href = '#';
    a.addEventListener('click', (e) => { e.preventDefault(); toggleErrors(aid, box, type === s.type ? '' : s.type); });
    tdType.append(a);
    tr.append(tdType, mk('td', 'num', String(s.count)), mk('td', '', fmtStand(s.first)), mk('td', '', fmtStand(s.last)));
    sum.append(tr);
  }
  box.append(sum);
  box.append(mk('p', 'muted', type ? `Neueste ${r.j.errors.length} von „${type}“ (Klick auf die Art = alle):` : `Neueste ${r.j.errors.length} Einträge (Klick auf eine Art filtert):`));
  const list = mk('table', 'err-list');
  for (const e of r.j.errors) {
    const tr = mk('tr');
    tr.append(mk('td', 'nowrap', fmtStand(e.ts)), mk('td', '', e.type), mk('td', 'mono', e.msg));
    list.append(tr);
  }
  box.append(list);
}

function render() {
  const list = $('#pairingList');
  // Offene Fehlerprotokolle überleben das Neuzeichnen (alle 10 s bzw. 3 s nach
  // einem Kommando) — sonst klappt das Panel beim Lesen zu.
  const openErrors = new Map();
  for (const box of list.querySelectorAll('.appliance[data-aid] .ap-errors')) {
    if (!box.hidden) openErrors.set(box.closest('.appliance').dataset.aid, box);
  }
  list.replaceChildren();
  const tpl = $('#pairTpl');
  for (const pr of pairings) {
    // Eine fehlerhafte Karte darf die übrigen (und die Aktualisierung) nicht anhalten.
    try { renderCard(list, tpl, pr, openErrors); } catch (e) {
      console.error('Karte', pr.applianceId, e);
      const p = document.createElement('p');
      p.className = 'sub';
      p.textContent = `Anlage ${pr.applianceId}: Anzeige fehlgeschlagen (${e.message}).`;
      list.appendChild(p);
    }
  }
  renderEmptyAndAdd(list);
}

function renderCard(list, tpl, pr, openErrors) {
  {
    const node = tpl.content.cloneNode(true);
    const card = node.querySelector('.appliance');
    card.dataset.aid = pr.applianceId;
    // Anzeige: Installateur-Vergabe hat Vorrang, dann Anlagen-Reportierung.
    $('.ap-name', card).textContent = pr.name || pr.applianceName || 'Anlage';
    const custEl = $('.ap-customer', card);
    if (pr.customer) { custEl.hidden = false; custEl.textContent = `Kunde: ${pr.customer}`; }
    $('.ap-meta', card).textContent = `Appliance-ID ${pr.applianceId}` + (pr.sizeKwp ? ` · ${pr.sizeKwp} kWp` : '');
    // Worauf läuft die Anlage? Ein Container wird durch ein neues Image ersetzt,
    // nicht über „Updates prüfen/einspielen“.
    const rt = pr.runtime;
    const rtEl = $('.ap-runtime', card);
    if (rt && (rt.label || rt.version)) {
      rtEl.hidden = false;
      const isCt = rt.kind === 'container';
      rtEl.className = `ap-runtime ${isCt ? 'rt-container' : 'rt-native'}`;
      rtEl.textContent = `${isCt ? '🐳 Docker-Container' : `🖥 ${rt.label || 'native Installation'}`}`
        + (rt.version ? ` · ${rt.version}` : '')
        + (rt.arch ? ` · ${rt.arch}` : '')
        + (isCt ? ' — Update durch neues Image, nicht über „Updates“' : '');
    }
    const badge = $('.badge', card);
    let [label, cls] = STATUS[pr.status] || [pr.status, ''];
    // Gekoppelt heißt nicht erreichbar: ohne Meldung seit 5 min „offline“, nach
    // 30 Tagen „verwaist“ (abgebaut, neu installiert, Docker ohne Volume).
    if (pr.status === 'approved' && pr.orphaned) [label, cls] = [`verwaist · keine Meldung ${fmtAge(pr.seenAt)}`, 'err'];
    else if (pr.status === 'approved' && pr.online === false) [label, cls] = [`offline · ${pr.seenAt ? `zuletzt ${fmtAge(pr.seenAt)}` : 'noch nie gemeldet'}`, 'warn'];
    badge.textContent = label;
    badge.classList.add(cls);
    $('.ap-waiting', card).hidden = pr.status !== 'waiting';
    $('.ap-requested', card).hidden = pr.status !== 'requested';
    $('.ap-live', card).hidden = pr.status !== 'approved';
    $('.ap-declined', card).hidden = pr.status !== 'declined';
    if (pr.status === 'waiting') $('strong', $('.paircode', card)).textContent = pr.code;

    // Lizenz der Anlage + Größenprüfung (ältere DVhub melden keine Lizenz → nichts zeigen).
    const lic = pr.license;
    const licEl = $('.ap-license', card);
    if (lic) {
      licEl.hidden = false;
      licEl.className = `ap-license ${lic.proActive ? 'lic-ok' : 'lic-none'}`;
      licEl.textContent = licenseText(lic, pr.remoteBlocked);
    }
    const sc = pr.sizeCheck;
    const warnEl = $('.ap-sizewarn', card);
    if (sc && !sc.ok) {
      warnEl.hidden = false;
      warnEl.textContent = sc.reason === 'size_exceeds_license'
        ? `⚠ Angegebene Anlagengröße ${fmtNum(sc.sizeKwp, 2)} kWp ist größer als die Lizenz (bis ${fmtNum(sc.maxKwp, 1)} kWp).`
        : `⚠ DVhub meldet: die Anlage (${fmtNum(sc.systemKwp, 2)} kWp) ist größer als die Lizenz${sc.maxKwp ? ` (bis ${fmtNum(sc.maxKwp, 1)} kWp)` : ''}.`;
    }

    const msg = (t) => flash(card, t);
    $('.copyCode', card)?.addEventListener('click', (e) => {
      navigator.clipboard?.writeText(pr.code || '');
      e.target.textContent = 'Kopiert ✓';
      setTimeout(() => { e.target.textContent = 'Kopieren'; }, 1500);
    });
    $('.accept', card)?.addEventListener('click', async () => {
      const r = await api(`/api/pairings/${pr.applianceId}/accept`, { method: 'POST' });
      if (!r.j.ok) msg(`Fehler: ${r.j.error || r.status}`); else refreshPairings();
    });
    $('.decline', card)?.addEventListener('click', async () => {
      const r = await api(`/api/pairings/${pr.applianceId}/decline`, { method: 'POST' });
      if (!r.j.ok) msg(`Fehler: ${r.j.error || r.status}`); else refreshPairings();
    });
    $('.rename', card)?.addEventListener('click', async () => {
      const name = prompt('Name der Anlage (leer = Standardname der Anlage):', pr.name || pr.applianceName || '');
      if (name === null) return;
      const customer = prompt('Kunde:', pr.customer || '');
      if (customer === null) return;
      const sizeKwp = prompt('Anlagengröße in kWp (leer = keine Angabe):', pr.sizeKwp ?? '');
      if (sizeKwp === null) return;
      const r = await api(`/api/pairings/${pr.applianceId}/rename`, { method: 'POST', body: { name, customer, sizeKwp } });
      if (!r.j.ok) msg(`Fehler: ${r.j.error || r.status}`); else refreshPairings();
    });
    $('.remove', card).addEventListener('click', async () => {
      if (!confirm(`Kopplung von ${pr.applianceId} entfernen?`)) return;
      await api(`/api/pairings/${pr.applianceId}`, { method: 'DELETE' });
      refreshPairings();
    });

    if (pr.status === 'approved') {
      const s = pr.lastStatus || {};
      const pro = !lic || lic.proActive;   // ältere DVhub ohne Lizenz-Meldung: wie bisher
      for (const el of card.querySelectorAll('.ap-pro')) el.hidden = !pro;
      // Fern-Support und Update-Suche auch bei gültiger, aber zu kleiner Lizenz.
      for (const el of card.querySelectorAll('.ap-remote')) el.hidden = !!pr.remoteBlocked;
      $('.licenseSet', card).classList.toggle('primary', !pro);
      $('.today', card).textContent = fmtEur(s.todayNetEur, true);
      $('.today', card).title = s.todayNetEur == null ? '' : `Einspeisung ${fmtEur(s.todayRevenueEur)} · Bezug ${fmtEur(s.todayCostEur)}`;
      // Gespeicherte Tagesberichte: gestern + DV-Erlös des Monats.
      const yieldEl = $('.ap-yield', card);
      const parts2 = [];
      if (pr.lastDay) parts2.push(`${fmtDay(pr.lastDay.day)}: ${fmtEur(pr.lastDay.netEur, true)} (Einspeisung ${fmtEur(pr.lastDay.exportRevenueEur)})`);
      const monthKeys = Object.keys(pr.months || {}).sort();
      const mk = monthKeys[monthKeys.length - 1];
      if (mk) {
        const m = pr.months[mk];
        parts2.push(`${MONTHS[Number(mk.slice(5, 7)) - 1]} DV-Erlös: ${fmtEur(m.dvRevenueEur)} · ${fmtNum(m.exportKwh)} kWh${m.dvRevenueCtKwh != null ? ` · ${fmtNum(m.dvRevenueCtKwh, 2)} ct/kWh` : ''} (Stand ${fmtStand(m.asOf)})`);
      }
      yieldEl.hidden = parts2.length === 0;
      yieldEl.textContent = parts2.join('  ·  ');
      renderControls($('.ap-controls', card), s.controls);
      $('.soc', card).textContent = fmtPct(s.soc);
      $('.bat', card).textContent = fmtW(s.batteryPowerW);
      $('.pv', card).textContent = fmtW(s.pvTotalW);
      $('.grid', card).textContent = fmtW(s.gridSetpointW);
      // Netz: Bezug bzw. Einspeisung am Übergabepunkt (ältere DVhub melden es nicht).
      const gridEl = $('.gridNow', card);
      const imp = Number(s.gridImportW), exp = Number(s.gridExportW);
      if (s.gridImportW == null && s.gridExportW == null) { gridEl.textContent = '–'; gridEl.title = ''; }
      else if (exp > imp) { gridEl.textContent = `↑ ${fmtW(exp - (imp || 0))}`; gridEl.title = 'Einspeisung'; }
      else { gridEl.textContent = `↓ ${fmtW(imp - (exp || 0))}`; gridEl.title = 'Bezug'; }
      $('.load', card).textContent = fmtW(s.loadW);
      $('.minsoc', card).textContent = fmtPct(s.minSocPct);
      const alarmP = $('.alarms', card);
      const n = Number(s.alarmsActive) || 0;
      // „Veraltet“ unabhängig von der Anzahl zeigen — 0 Alarme bei stehender
      // Alarm-Abfrage heißt nicht „alles gut“.
      const parts = [];
      if (n) parts.push(`⚠ ${n} aktive Alarme (Schweregrad ${s.alarmsSeverity ?? '?'})`);
      if (s.alarmsStale) parts.push('⚠ Alarm-Überwachung liefert keine aktuellen Daten');
      alarmP.hidden = parts.length === 0;
      alarmP.textContent = parts.join(' · ');
      renderForcedGuard($('.ap-forced-guard', card), s);
      const flags = [];
      if (s.emergencyStop) flags.push('🛑 Not-Halt aktiv');
      if (s.telemetryFrozen) flags.push('❄ Telemetrie eingefroren');
      if (s.supportTunnelOpen) flags.push('🔓 Support-Tunnel offen');
      if (s.version) flags.push(`Stand ${s.version}`);
      $('.flags', card).textContent = flags.join('  ·  ');
      const seenEl = $('.seen', card);
      seenEl.dataset.ageIso = pr.seenAt || '';
      seenEl.dataset.agePrefix = 'Zuletzt gehört: ';
      seenEl.textContent = `Zuletzt gehört: ${fmtAge(pr.seenAt)}`;

      const queueCmd = async (type, args) => {
        const r = await api(`/api/pairings/${pr.applianceId}/command`, { method: 'POST', body: { type, args } });
        if (!r.j.ok) return msg(REMOTE_LICENSE_HINT[r.j.error] || `Kommando-Fehler: ${r.j.error || r.status}`);
        msg(r.j.alreadyQueued
          ? 'Ist schon eingereiht — die Anlage holt es beim nächsten Melden ab (≤ 30 s).'
          : `Kommando eingereiht — die Anlage holt es beim nächsten Melden ab (≤ 30 s)${pr.online === false ? ', sie meldet sich aber gerade nicht' : ''}…`);
      };
      // Fern-Support: Zustand, den die Anlage meldet.
      const sp = pr.support;
      const spEl = $('.ap-support', card);
      if (!sp) {
        spEl.textContent = 'Fern-Support: Die Anlage meldet noch nichts dazu (DVhub-Update nötig).';
      } else if (sp.open) {
        // Anmeldung über das Relay (nur mit dem Support-Schlüssel): Shell und Weboberfläche.
        const user = sp.loginUser || 'dvhub-support';
        spEl.textContent = `🔓 Fern-Support offen${sp.expiresAt ? ` bis ${new Date(sp.expiresAt).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' })}` : ''}`
          + (pr.relay
            ? (sp.shellAvailable === false ? ' · keine Shell (vom Kunden abgeschaltet oder auf der Box nicht bereit)' : ` · Shell: ssh -J root@support.dvhub.de -p ${pr.relay.shellPort} ${user}@127.0.0.1`)
              + ` · Web: ssh -N -L 8080:127.0.0.1:${pr.relay.webPort} root@support.dvhub.de → http://localhost:8080`
            : '');
      } else if (sp.capable === false) {
        spEl.textContent = 'Fern-Support: in dieser Installation nicht möglich (kein ssh — z. B. Docker-Container). Zugriff hier nur über das Heimnetz oder ein VPN.';
      } else if (!sp.allowTunnel) {
        spEl.textContent = 'Fern-Support: vom Kunden nicht erlaubt (in DVhub: Einstellungen → Freigaben → „Installateur darf Support-Tunnel öffnen“).';
      } else if (!sp.keyKnown) {
        spEl.textContent = 'Fern-Support: Die Anlage hat keinen Relay-Schlüssel (z. B. Docker-Container ohne Fern-Support).';
      } else {
        spEl.textContent = 'Fern-Support: erlaubt, geschlossen'
          + (pr.relay ? ` · beim Relay eingetragen (Ports ${pr.relay.shellPort}/${pr.relay.webPort})` : ' · wird beim ersten Öffnen beim Relay eingetragen')
          + (sp.portsSaved === false ? ' · Ports nur bis zum Neustart der Box gespeichert' : '')
          + (sp.lastErrorCode ? ` · älterer Fehler (${sp.lastErrorAt ? `Versuch vom ${fmtStand(new Date(sp.lastErrorAt).toISOString())}` : 'Zeitpunkt unbekannt'}): ${tunnelCodeText(sp.lastErrorCode)}` : '');
      }
      $('.tunnelOpen', card).disabled = !!sp && (sp.capable === false || !sp.allowTunnel || !sp.keyKnown);
      $('.tunnelOpen', card).addEventListener('click', async () => {
        const ttl = prompt('Wie lange soll der Fern-Support offen bleiben? Minuten (5–240):', '60');
        if (ttl == null) return;
        msg('Fern-Support wird eingerichtet…');
        const r = await api(`/api/pairings/${pr.applianceId}/support-open`, { method: 'POST', body: { ttlMin: Number(ttl) || 60 } });
        if (!r.j.ok) {
          const hints = {
            kunde_hat_fernsupport_nicht_erlaubt: 'Der Kunde hat den Fern-Support nicht erlaubt.',
            fernsupport_hier_nicht_moeglich: 'In dieser Installation ist kein Fern-Support-Tunnel möglich (kein ssh, z. B. Docker-Container).',
            anlage_hat_keinen_relay_schluessel: 'Die Anlage hat keinen Relay-Schlüssel.',
            relay_freischaltung_nicht_eingerichtet: 'Die Relay-Freischaltung ist auf dem Server nicht eingerichtet.',
            relay_antwortet_nicht: 'Das Relay hat nicht rechtzeitig geantwortet — bitte erneut versuchen.',
            relay_key_mismatch: 'Beim Relay ist für diese Anlage ein anderer Schlüssel eingetragen (Neuinstallation?). Bitte von Hand prüfen.',
            ...REMOTE_LICENSE_HINT,
          };
          return msg(`Fern-Support: ${hints[r.j.error] || r.j.error || r.status}${r.j.detail ? ` (${r.j.detail})` : ''}`);
        }
        msg(`Fern-Support angefordert — die Anlage öffnet den Tunnel beim nächsten Melden (≤ 30 s). Ports ${r.j.relay.shellPort}/${r.j.relay.webPort}.`);
        refreshSoon();
      });
      $('.tunnelClose', card).addEventListener('click', async () => {
        await queueCmd('close_tunnel');
        refreshSoon();
      });
      $('.licenseSet', card).addEventListener('click', async () => {
        const key = prompt(`Lizenzschlüssel für ${pr.name || pr.applianceName || pr.applianceId} einspielen:`, '');
        if (!key || !key.trim()) return;
        await queueCmd('license_activate', { key: key.trim() });
        refreshSoon();
      });
      // Fehlerprotokoll: die Anlage meldet ihre Fehler mit jedem Poll, das
      // Portal hebt sie dauerhaft auf (lokal behält DVhub dann nur 24 h / 7 Tage).
      const errBtn = $('.errorsBtn', card);
      errBtn.textContent = pr.errorCount ? `Fehlerprotokoll (${pr.errorCount})` : 'Fehlerprotokoll';
      errBtn.title = pr.lastErrorAt ? `Letzter Fehler: ${fmtStand(pr.lastErrorAt)}` : 'Keine Fehler gemeldet';
      errBtn.addEventListener('click', () => toggleErrors(pr.applianceId, $('.ap-errors', card)));
      $('.loadUpdates', card).addEventListener('click', async () => {
        await queueCmd('updates_check');
        // Ergebnis erscheint, sobald die Anlage es geliefert hat.
        refreshSoon();
      });
      const pre = $('.ap-detail', card);
      // Ergebnisse der Befehle — eigene Überschrift, neueste zuerst: ohne sie las sich die Liste unter dem
      // Knopf „Fehlerprotokoll (N)“ wie dessen Inhalt (Portal 19.11.).
      const done = Object.values(pr.results || {}).slice().reverse();
      if (done.length) {
        const head = $('.ap-detail-head', card);
        if (head) head.hidden = false;
        pre.hidden = false;
        pre.textContent = done.map(commandResultText).join('\n\n');
      }
    }
    const keep = openErrors.get(pr.applianceId);
    const fresh = $('.ap-errors', card);
    if (keep && fresh) fresh.replaceWith(keep);
    list.appendChild(node);
  }
}

// Feste Codes des Fern-Supports (server.js) als verständlicher Text.
const TUNNEL_CODE_TEXT = {
  disk_full: 'Speicher der Box voll',
  runtime_full: 'Arbeitsspeicher-Bereich der Box voll',
  quota_full: 'Speicherlimit der Box erreicht',
  read_only: 'Speicher der Box ist schreibgeschützt',
  permission_denied: 'DVhub darf die Datei auf der Box nicht schreiben',
  io_error: 'Speicherfehler auf der Box',
  relay_unreadable: 'Fern-Support-Einstellungen auf der Box sind nicht lesbar (Rechte oder Dateityp prüfen)',
  relay_changed: 'Fern-Support-Einstellungen wurden gerade geändert — bitte noch einmal versuchen',
  lock_busy: 'Die Box richtet den Fern-Support gerade ein — bitte noch einmal versuchen',
  lock_unavailable: 'Auf der Box fehlt das Programm „flock“',
  local_web_unreachable: 'Web-Zugang von DVhub war auf der Box nicht erreichbar (der Tunnel selbst stand)',
  local_shell_unreachable: 'SSH war auf der Box nicht erreichbar (der Tunnel selbst stand)',
  host_key_failed: 'Schlüssel des Relays passt nicht',
  key_rejected: 'Relay hat den Schlüssel der Box abgelehnt',
  relay_unreachable: 'Relay nicht erreichbar',
  port_rejected: 'Relay hat die Ports abgelehnt',
  unknown: 'Grund nicht gemeldet',
};
const TUNNEL_ERROR_TEXT = {
  license_required: 'Lizenz fehlt',
  tunnel_not_permitted: 'Der Kunde erlaubt den Fern-Support nicht',
  invalid_ports: 'Ungültige Relay-Ports',
  ports_not_saved: 'Relay-Ports nicht gespeichert',
  write_failed: 'Box konnte nicht schreiben',
  helper_failed: 'Box konnte nicht schreiben',
  not_provisioned: 'Fern-Support ist auf der Box noch nicht eingerichtet',
  misconfigured: 'Fern-Support ist auf der Box falsch eingerichtet',
  spawn_failed: 'Tunnel ließ sich nicht starten',
  tunnel_failed: 'Tunnel wurde gleich wieder beendet',
  close_failed: 'Tunnel ließ sich nicht schließen',
  support_web_port_conflict: 'Port für den Fern-Support ist schon belegt',
};
const COMMAND_TEXT = {
  open_tunnel: 'Fern-Support öffnen', close_tunnel: 'Fern-Support schließen',
  updates_check: 'Nach Updates suchen', license_activate: 'Lizenz einspielen',
};
const codeText = (map, code) => (Object.hasOwn(map, code) ? map[code] : null);
const tunnelCodeText = (code) => codeText(TUNNEL_CODE_TEXT, code) || TUNNEL_CODE_TEXT.unknown;
// Eine Zeile je Antwort: Zeit, Befehl, Ergebnis. Nur bei Updates und Lizenz steht
// darunter die Antwort der Box.
function commandResultText(r) {
  const cmd = codeText(COMMAND_TEXT, r.type) || 'Befehl unbekannt';
  const head = `${r.at} · ${cmd} · ${r.ok ? 'OK' : 'FEHLER'}`;
  if (r.type && r.type !== 'open_tunnel' && r.type !== 'close_tunnel') return `${head}:\n${JSON.stringify(r.result, null, 2)}`;
  const x = r.result || {};
  if (r.ok) {
    return head + (x.open && x.expiresAt ? ` · offen bis ${new Date(x.expiresAt).toLocaleString('de-DE')}` : '')
      + (x.portsSaved === false ? ` · ${x.detail ? `${tunnelCodeText(x.detail)}, ` : ''}Ports nur bis zum Neustart der Box gespeichert` : '');
  }
  const why = codeText(TUNNEL_ERROR_TEXT, x.error) || codeText(TUNNEL_CODE_TEXT, x.error) || 'Fehler unbekannt';
  return `${head} · ${why}${x.detail && x.detail !== x.error ? `: ${tunnelCodeText(x.detail)}` : (x.error === 'write_failed' && !x.detail ? ', Grund nicht gemeldet' : '')}`;
}

function renderEmptyAndAdd(list) {
  if (!pairings.length) {
    const p = document.createElement('p');
    p.className = 'sub empty';
    p.textContent = 'Noch keine Anlage gekoppelt.';
    list.appendChild(p);
  }
  // „+“ neben den bestehenden Anlagen öffnet „Anlage koppeln“.
  if (pairings.length > 0) {
    const add = document.createElement('button');
    add.type = 'button';
    add.className = 'card add-tile';
    add.setAttribute('aria-label', 'Anlage hinzufügen');
    const plus = document.createElement('span'); plus.className = 'add-plus'; plus.textContent = '+';
    const label = document.createElement('span'); label.className = 'add-label'; label.textContent = 'Anlage hinzufügen';
    add.append(plus, label);
    add.addEventListener('click', openAddCard);
    list.appendChild(add);
  }
  syncAddCard();
}

function flash(card, text) {
  const el = $('.ap-msg', card);
  if (el) { el.textContent = text; setTimeout(() => { if (el.textContent === text) el.textContent = ''; }, 8000); }
}

setView();
// Sessioncheck beim Start: wenn Cookie abgelaufen, liefert /api/me 401 → zurück zu Login
async function refreshMe() {
  const { status, j } = await api('/api/me');
  if (status === 401) { localStorage.removeItem('dvportal-name'); mustChangePassword = false; setView(); return; }
  isAdminUser = j.role === 'admin';
  mustChangePassword = !!j.mustChangePassword;
  renderSecurity(j);
  renderSecNotice(j);
}
(async () => {
  // Frisches Portal? Import-Hinweis auf der Login-Karte zeigen.
  try {
    const info = await (await fetch('/api/portal-info')).json();
    const hint = $('#firstRunImport');
    if (hint) hint.hidden = !!info.hasAccounts;
    // Registrieren nur anbieten, wo der Server es zulaesst (frisches Portal / ALLOW_SELF_REGISTER)
    $('#authTabs').hidden = !info.selfRegister;
    if (!info.hasAccounts) {
      $('#authIntro').textContent = 'Frisches Portal: lege zuerst das Admin-Konto an (Name „admin“ + Admin-Setup-Token) oder importiere ein Backup.';
      setMode('register');
    } else setMode('login');
  } catch { /* egal */ }
  if (localStorage.getItem('dvportal-name')) {
    await refreshMe();
    setView();
  }
})();

// ── Passwort ändern (Pflicht nach Startpasswort, sonst unter „Konto“) ──
const PW_ERR = { altes_passwort_falsch: 'Bisheriges Passwort falsch.', passwort_zu_kurz: 'Mindestens 8 Zeichen.',
  passwort_unveraendert: 'Neues Passwort muss sich unterscheiden.', rate_limited: 'Zu viele Versuche — eine Minute warten.' };
async function changePassword(oldPassword, newPassword, newPassword2, msgEl) {
  if (newPassword !== newPassword2) { msgEl.textContent = 'Die beiden neuen Passwörter stimmen nicht überein.'; return false; }
  const { status, j } = await api('/api/password', { method: 'POST', body: { oldPassword, newPassword } });
  if (!j.ok) { msgEl.textContent = PW_ERR[j.error] || `Fehler: ${j.error || status}`; return false; }
  msgEl.textContent = '✓ Passwort geändert.';
  return true;
}
$('#pwForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  if (await changePassword($('#pwOld').value, $('#pwNew').value, $('#pwNew2').value, $('#pwMsg'))) {
    $('#pwOld').value = $('#pwNew').value = $('#pwNew2').value = '';
    await refreshMe();
    setView();
  }
});

// ── Sicherheit-Kachel: Passwort, TOTP einrichten, Passkeys verwalten ────
function renderSecurity(me) {
  const mk = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
  const btn = (label, cls, fn) => { const b = mk('button', 'btn ' + (cls || ''), label); b.type = 'button'; b.addEventListener('click', fn); return b; };

  // ── Passwort ──
  const pwBox = $('#pwBox');
  if (pwBox) {
    pwBox.replaceChildren();
    pwBox.appendChild(mk('b', null, 'Passwort'));
    const inp = (ph, ac) => { const i = document.createElement('input'); i.type = 'password'; i.placeholder = ph; i.autocomplete = ac; i.style.maxWidth = '220px'; return i; };
    const o = inp('bisheriges Passwort', 'current-password'), n1 = inp('neues Passwort', 'new-password'), n2 = inp('wiederholen', 'new-password');
    const m = mk('span', 'admin-sub');
    const row = mk('div', 'admin-actions');
    row.append(o, n1, n2, btn('Ändern', '', async () => {
      if (await changePassword(o.value, n1.value, n2.value, m)) { o.value = n1.value = n2.value = ''; }
    }), m);
    pwBox.appendChild(row);
  }

  // ── TOTP ──
  const totpBox = $('#totpBox');
  if (totpBox) {
    totpBox.replaceChildren();
    totpBox.appendChild(mk('b', null, 'Zwei-Faktor (Authenticator-App)'));
    if (me.totpEnabled) {
      totpBox.appendChild(mk('span', 'badge ok', 'aktiv'));
      const code = document.createElement('input');
      code.placeholder = 'Code zum Deaktivieren'; code.inputMode = 'numeric'; code.maxLength = 6; code.style.maxWidth = '180px';
      totpBox.appendChild(document.createElement('br'));
      totpBox.appendChild(code);
      totpBox.appendChild(btn('Deaktivieren', '', async () => {
        const r = await api('/api/totp/disable', { method: 'POST', body: { code: code.value.trim() } });
        if (!r.j.ok) alert(r.j.error === 'code_falsch' ? 'Code falsch.' : `Fehler: ${r.j.error}`);
        else renderSecurity(await (await api('/api/me')).j);
      }));
    } else {
      totpBox.appendChild(mk('span', 'badge warn', 'aus'));
      const pwConfirm = confirmInput(false);
      totpBox.appendChild(pwConfirm);
      totpBox.appendChild(btn('Einrichten', 'primary', async () => {
        const { j } = await api('/api/totp/setup', { method: 'POST', body: confirmBody(false, pwConfirm) });
        if (!j.ok) return alert(CONFIRM_ERR[j.error] || `Fehler: ${j.error}`);
        totpBox.replaceChildren();
        totpBox.appendChild(mk('b', null, '1 · Secret in der App anlegen'));
        totpBox.appendChild(document.createElement('br'));
        const secretEl = mk('code', 'totpsecret', j.secret);
        totpBox.appendChild(secretEl);
        totpBox.appendChild(btn('Kopieren', 'tiny', () => navigator.clipboard?.writeText(j.secret)));
        totpBox.appendChild(mk('div', 'admin-sub', `oder manuell: ${j.otpauth}`));
        totpBox.appendChild(document.createElement('br'));
        const code = document.createElement('input');
        code.placeholder = 'Dann Code bestätigen'; code.inputMode = 'numeric'; code.maxLength = 6;
        totpBox.appendChild(code);
        totpBox.appendChild(btn('Aktivieren', 'primary', async () => {
          const r = await api('/api/totp/enable', { method: 'POST', body: { code: code.value.trim() } });
          if (!r.j.ok) alert(r.j.error === 'code_falsch' ? 'Code falsch — neu versuchen.' : `Fehler: ${r.j.error}`);
          else renderSecurity(await (await api('/api/me')).j);
        }));
      }));
    }
  }

  // ── Passkeys ──
  const pkBox = $('#passkeyBox');
  if (pkBox) {
    pkBox.replaceChildren();
    pkBox.appendChild(mk('b', null, 'Passkeys (Touch-ID, Windows Hello, Security-Key)'));
    const list = (me.passkeys || []);
    if (!list.length) pkBox.appendChild(mk('div', 'admin-sub', 'Noch kein Passkey — anmelden geht weiter mit Passwort' + (me.totpEnabled ? ' + 2FA' : '') + '.'));
    for (const k of list) {
      const row = mk('div', 'admin-ap');
      row.appendChild(mk('span', null, `🔑 ${k.label}${k.lastUsed ? ` · zuletzt ${new Date(k.lastUsed).toLocaleString('de-DE')}` : ''}`));
      row.appendChild(btn('Entfernen', 'tiny', async () => {
        if (!confirm(`Passkey „${k.label}“ entfernen?`)) return;
        await api(`/api/passkeys/${encodeURIComponent(k.id)}`, { method: 'DELETE' });
        renderSecurity(await (await api('/api/me')).j);
      }));
      pkBox.appendChild(row);
    }
    const pkConfirm = confirmInput(!!me.totpEnabled);
    pkBox.appendChild(pkConfirm);
    pkBox.appendChild(btn('➕ Passkey hinzufügen', 'primary', async () => {
      try {
        const { j } = await api('/api/passkey/register-begin', { method: 'POST', body: confirmBody(!!me.totpEnabled, pkConfirm) });
        if (!j.ok) return alert(CONFIRM_ERR[j.error] || `Fehler: ${j.error}`);
        const label = prompt('Name für den Passkey (z. B. „MacBook Touch-ID“):', '') || 'Passkey';
        const cred = await navigator.credentials.create({ publicKey: {
          challenge: b64ToBuf(j.challenge),
          rp: { name: 'DVhub Installateurs-Portal', id: j.rpId },
          user: { id: new TextEncoder().encode(j.userId || 'user'), name: me.name, displayName: me.name },
          pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
          authenticatorSelection: { residentKey: 'preferred', userVerification: 'required' },
          timeout: 60000, attestation: 'none',
        } });
        const r = await api('/api/passkey/register-finish', { method: 'POST', body: {
          label,
          attestationObject: bufToB64(cred.response.attestationObject),
          clientDataJSON: bufToB64(cred.response.clientDataJSON),
        } });
        if (!r.j.ok) alert(`Registrierung abgelehnt: ${r.j.error || r.status}`);
        else {
          alert('Passkey angelegt. Andere Geräte sind jetzt abgemeldet und müssen sich neu anmelden.');
          renderSecurity(await (await api('/api/me')).j);
        }
      } catch (e) {
        if (e.name !== 'NotAllowedError') alert(`Passkey-Fehler: ${e.message}`);
      }
    }));
  }

  // ── Sitzungen: Notbremse + letzte Ereignisse ──
  const sessBox = $('#sessionBox');
  if (sessBox) {
    sessBox.replaceChildren();
    sessBox.appendChild(mk('b', null, 'Sitzungen'));
    sessBox.appendChild(mk('span', 'admin-sub', '„Abmelden“ oben beendet nur dieses Gerät. Hier meldest du alle Geräte ab (z. B. Laptop verloren).'));
    sessBox.appendChild(btn('Überall abmelden', '', async () => {
      if (!confirm('Alle Geräte abmelden, auch dieses?')) return;
      await api('/api/logout-all', { method: 'POST' });
      localStorage.removeItem('dvportal-name');
      setView();
    }));
    const evs = (me.securityEvents || []).slice(-5).reverse();
    if (evs.length) {
      const list = mk('div', 'admin-sub');
      list.textContent = 'Zuletzt: ' + evs.map((e) => `${SEC_EVENT_TEXT[e.type] || e.type}${e.label ? ` („${e.label}“)` : ''} ${new Date(e.at).toLocaleString('de-DE')}`).join(' · ');
      sessBox.appendChild(list);
    }
  }
}

// ── Admin: Übersicht, Umverteilung, Backup ──────────────────────────
const ADMIN_STATUS_LABEL = { waiting: 'wartet', requested: 'Anfrage', approved: 'live', declined: 'abgelehnt' };

async function refreshAdmin() {
  const { status, j } = await api('/api/admin/overview');
  const box = $('#adminOverview');
  if (status === 403) { $('#adminMsg').textContent = 'Nur für Admin-Konten (ADMIN_ACCOUNTS).'; box.replaceChildren(); return; }
  if (!j.ok) return;
  box.replaceChildren();
  const mk = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
  const table = mk('table', 'admin-table');
  const thead = mk('thead');
  const hr = mk('tr');
  for (const h of ['Installateur', 'Anlagen', 'live', 'kWp gesamt', 'Anlagen im Detail', 'Konto']) hr.appendChild(mk('th', null, h));
  thead.appendChild(hr); table.appendChild(thead);
  const tbody = mk('tbody');
  for (const ins of j.installers) {
    const tr = mk('tr');
    const nameTd = mk('td');
    nameTd.appendChild(mk('div', 'admin-name', ins.name));
    if (ins.company) nameTd.appendChild(mk('div', 'admin-sub', ins.company));
    if (ins.role === 'admin') nameTd.appendChild(mk('span', 'badge teal', 'Admin'));
    tr.appendChild(nameTd);
    tr.appendChild(mk('td', 'admin-num', String(ins.counts.total)));
    tr.appendChild(mk('td', 'admin-num', String(ins.counts.live)));
    tr.appendChild(mk('td', 'admin-num', ins.totalKwp ? `${ins.totalKwp}` : '–'));
    const det = mk('td', 'admin-det');
    if (!ins.appliances.length) det.appendChild(mk('span', 'admin-sub', '—'));
    for (const ap of ins.appliances) {
      const row = mk('div', 'admin-ap');
      row.appendChild(mk('span', null, `${ap.name || ap.applianceId}${ap.customer ? ' · ' + ap.customer : ''}`));
      row.appendChild(mk('span', `badge ${ap.status === 'approved' ? 'ok' : 'warn'}`, ADMIN_STATUS_LABEL[ap.status] || ap.status));
      if (ap.sizeKwp) row.appendChild(mk('span', 'admin-sub', `${ap.sizeKwp} kWp`));
      // Umverteilen
      const others = j.installers.filter((x) => x.key !== ins.key);
      if (others.length) {
        const sel = document.createElement('select');
        for (const o of others) {
          const opt = document.createElement('option');
          opt.value = o.key; opt.textContent = o.name;
          sel.appendChild(opt);
        }
        const btn = mk('button', 'btn tiny', 'Umverteilen');
        btn.type = 'button';
        btn.addEventListener('click', async () => {
          if (!confirm(`Anlage „${ap.name || ap.applianceId}“ zu ${others.find((o) => o.key === sel.value)?.name} verschieben?`)) return;
          const r = await api('/api/admin/reassign', { method: 'POST', body: { applianceId: ap.applianceId, toAccount: sel.value } });
          const m = $('#adminMsg');
          m.textContent = r.j.ok ? '✓ Umverteilt.' : `Fehler: ${r.j.error || r.status}`;
          if (r.j.ok) refreshAdmin();
        });
        row.appendChild(sel); row.appendChild(btn);
      }
      det.appendChild(row);
    }
    tr.appendChild(det);
    // Konto: Status + Passwort zuruecksetzen / loeschen
    const acc = mk('td', 'admin-det');
    const st = mk('div', 'admin-actions');
    if (ins.mustChangePassword) st.appendChild(mk('span', 'badge warn', 'Startpasswort offen'));
    if (ins.totpEnabled) st.appendChild(mk('span', 'badge ok', '2FA'));
    if (ins.passkeys) st.appendChild(mk('span', 'badge ok', `${ins.passkeys} Passkey${ins.passkeys > 1 ? 's' : ''}`));
    acc.appendChild(st);
    if (ins.role !== 'admin') {
      const acts = mk('div', 'admin-actions');
      const reset = mk('button', 'btn tiny', 'Passwort zurücksetzen'); reset.type = 'button';
      reset.addEventListener('click', async () => {
        if (!confirm(`Neues Startpasswort für „${ins.name}“ erzeugen? Laufende Anmeldungen werden beendet.`)) return;
        const resetSecurity = (ins.totpEnabled || ins.passkeys) ? confirm('Auch 2FA und Passkeys entfernen (z. B. Handy verloren)?') : false;
        const r = await api('/api/admin/accounts/reset', { method: 'POST', body: { account: ins.key, resetSecurity } });
        if (!r.j.ok) { $('#adminMsg').textContent = `Fehler: ${r.j.error || r.status}`; return; }
        showCredentials(r.j.name, r.j.password, 'Passwort zurückgesetzt');
        refreshAdmin();
      });
      const del = mk('button', 'btn tiny', 'Löschen'); del.type = 'button';
      if (ins.counts.total) { del.disabled = true; del.title = 'Erst die Anlagen umverteilen'; }
      del.addEventListener('click', async () => {
        if (!confirm(`Konto „${ins.name}“ endgültig löschen? Schlüsselpaar wird entfernt.`)) return;
        const r = await api('/api/admin/accounts/delete', { method: 'POST', body: { account: ins.key } });
        $('#adminMsg').textContent = r.j.ok ? '✓ Konto gelöscht.' : (r.j.error === 'konto_hat_anlagen' ? 'Konto hat noch Anlagen — erst umverteilen.' : `Fehler: ${r.j.error || r.status}`);
        if (r.j.ok) refreshAdmin();
      });
      acts.append(reset, del);
      acc.appendChild(acts);
    }
    tr.appendChild(acc);
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  box.appendChild(table);
}

// Zugangsdaten einmalig anzeigen (Anlegen/Reset)
function showCredentials(name, password, title) {
  const box = $('#credBox');
  const text = `DVhub Installateurs-Portal\n${location.origin}\nUsername: ${name}\nStartpasswort: ${password}\n(Beim ersten Login muss das Passwort geändert werden.)`;
  box.replaceChildren();
  const h = document.createElement('b'); h.textContent = `${title} — wird nur jetzt angezeigt:`;
  const pre = document.createElement('pre'); pre.textContent = text;
  const copy = document.createElement('button'); copy.type = 'button'; copy.className = 'btn small'; copy.textContent = 'Kopieren';
  copy.addEventListener('click', async () => { try { await navigator.clipboard.writeText(text); copy.textContent = '✓ Kopiert'; } catch { copy.textContent = 'Bitte markieren und kopieren'; } });
  box.append(h, pre, copy);
  box.hidden = false;
}
$('#newInstForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const r = await api('/api/admin/accounts', { method: 'POST', body: { name: $('#newInstName').value.trim(), company: $('#newInstCompany').value.trim() } });
  if (!r.j.ok) {
    $('#adminMsg').textContent = { konto_existiert_bereits: 'Diesen Username gibt es schon.', name_reserviert: 'Username ist für Admins reserviert.', name_ungueltig: 'Username ungültig.' }[r.j.error] || `Fehler: ${r.j.error || r.status}`;
    return;
  }
  $('#newInstName').value = ''; $('#newInstCompany').value = '';
  showCredentials(r.j.name, r.j.password, 'Konto angelegt');
  refreshAdmin();
});

$('#exportBtn')?.addEventListener('click', async () => {
  const res = await fetch('/api/admin/export', { credentials: 'same-origin' });
  if (!res.ok) { $('#backupMsg').textContent = 'Export fehlgeschlagen.'; return; }
  const blob = await res.blob();
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = `dvhub-portal-backup-${new Date().toISOString().slice(0, 10)}.json`;
  a.click();
  URL.revokeObjectURL(a.href);
  $('#backupMsg').textContent = '✓ Backup heruntergeladen — Private Keys enthalten, sicher aufbewahren!';
});

async function doImport(inputEl) {
  const f = inputEl.files?.[0];
  if (!f) return;
  // Auf der Anmeldeseite (frisches Portal) ist #backupMsg im versteckten
  // Admin-Bereich — die Meldung muss dort landen, wo der Nutzer gerade ist.
  const msgEl = inputEl.id === 'importFileFresh' ? $('#authMsg') : $('#backupMsg');
  try {
    const text = await f.text();
    const body = JSON.parse(text);
    if (inputEl.id === 'importFileFresh') body.setupToken = $('#authSetupToken').value || undefined;
    const { status, j } = await api('/api/admin/import', { method: 'POST', body });
    if (msgEl) msgEl.textContent = j.ok
      ? `✓ Importiert: ${j.accounts} Konten. Seite neu laden.`
      : `Import-Fehler: ${{ setup_token_noetig: 'Auf einem frischen Portal braucht der Import das Admin-Setup-Token (Feld oben).' }[j.error] || j.error || status}`;
    if (j.ok) setTimeout(() => location.reload(), 1200);
  } catch (e) {
    if (msgEl) msgEl.textContent = `Import-Fehler: ${e.message}`;
  } finally { inputEl.value = ''; }
}
$('#importFile')?.addEventListener('change', (e) => doImport(e.target));
$('#importFileFresh')?.addEventListener('change', (e) => doImport(e.target));
