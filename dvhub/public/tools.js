(function() {
'use strict';
const common = window.DVhubCommon || {};
const { apiFetch } = common;
const tokenFetch = common.tokenFetch || apiFetch;
const tokenErrorText = common.tokenErrorText || (() => null);
// Review 2026-06-10 (P2-4): escapeHtml was used 8× below but never imported —
// every call threw ReferenceError inside try/catch, silently breaking the
// Systeminfo and OS-update panels. Destructure from common with a fallback.
const escapeHtml = common.escapeHtml || ((s) => String(s ?? '')
  .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
  .replace(/"/g, '&quot;').replace(/'/g, '&#39;'));

const HISTORY_FULL_BACKFILL_DEFAULT_LOOKBACK_DAYS = 14;
const HISTORY_FULL_BACKFILL_EXTENDED_LOOKBACK_DEFAULT_DAYS = 365;
const HISTORY_FULL_BACKFILL_MAX_LOOKBACK_DAYS = 365;

let currentHistoryImportStatus = null;
let currentHistoryImportResult = null;
let historyImportBusy = false;
let historyFullBackfillAcknowledged = false;
let historyFullBackfillExtendedLookbackEnabled = false;
let historyFullBackfillLookbackDays = String(HISTORY_FULL_BACKFILL_EXTENDED_LOOKBACK_DEFAULT_DAYS);
let historyImportFormState = {
  start: '',
  end: ''
};

function fmtTs(ts) {
  return ts ? new Date(ts).toLocaleString('de-DE') : '-';
}

function setText(id, text) {
  const el = document.getElementById(id);
  if (el) el.textContent = text;
}

function setBanner(id, text, kind = 'info') {
  const el = document.getElementById(id);
  if (!el) return;
  el.textContent = text;
  el.className = `config-banner ${kind}`;
}

function parseDateTimeLocal(value) {
  if (!value) return null;
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return null;
  return date.toISOString();
}

function buildHistoryImportRequest(formState) {
  return {
    start: parseDateTimeLocal(formState?.start),
    end: parseDateTimeLocal(formState?.end),
    interval: '15mins'
  };
}

function buildHistoryGapBackfillRequest() {
  return {
    mode: 'gap',
    interval: '15mins'
  };
}

function normalizeHistoryFullBackfillLookbackDays(value, fallback = HISTORY_FULL_BACKFILL_EXTENDED_LOOKBACK_DEFAULT_DAYS) {
  const numeric = Math.round(Number(value));
  if (!Number.isFinite(numeric)) return fallback;
  return Math.min(HISTORY_FULL_BACKFILL_MAX_LOOKBACK_DAYS, Math.max(1, numeric));
}

function buildHistoryFullBackfillRequest(options = {}) {
  const extendedLookbackEnabled = options?.extendedLookbackEnabled === true;
  return {
    mode: 'full',
    interval: '15mins',
    maxLookbackDays: extendedLookbackEnabled
      ? normalizeHistoryFullBackfillLookbackDays(options?.maxLookbackDays)
      : HISTORY_FULL_BACKFILL_DEFAULT_LOOKBACK_DAYS
  };
}

function buildMaintenanceBootstrapPlan() {
  return {
    loadSchedule: true,
    loadHistoryImportStatus: true,
    loadHealth: false,
    refreshScan: false,
    scanRefreshMs: 0
  };
}

function buildHistoryImportActionState({ status, form, busy }) {
  if (busy) return { disabled: true, reason: 'Import läuft bereits.' };
  if (!status?.enabled) return { disabled: true, reason: 'History-Import ist in der Konfiguration deaktiviert.' };
  if (!status?.ready) return { disabled: true, reason: 'VRM-Zugang ist noch nicht vollständig konfiguriert.' };
  const payload = buildHistoryImportRequest(form);
  if (!payload.start || !payload.end) return { disabled: true, reason: 'Bitte Start und Ende setzen.' };
  if (new Date(payload.end).getTime() <= new Date(payload.start).getTime()) {
    return { disabled: true, reason: 'Das Ende muss nach dem Start liegen.' };
  }
  return { disabled: false, reason: '' };
}

function buildHistoryBackfillActionState({ status, busy }) {
  if (busy) return { disabled: true, reason: 'Import läuft bereits.' };
  if (status?.backfillRunning) return { disabled: true, reason: 'VRM-Backfill läuft bereits.' };
  if (!status?.enabled) return { disabled: true, reason: 'History-Import ist in der Konfiguration deaktiviert.' };
  if (!status?.ready) return { disabled: true, reason: 'VRM-Zugang ist noch nicht vollständig konfiguriert.' };
  return { disabled: false, reason: '' };
}

function buildHistoryFullBackfillActionState({ status, busy, acknowledged }) {
  const baseState = buildHistoryBackfillActionState({ status, busy });
  if (baseState.disabled) return baseState;
  if (!acknowledged) {
    return {
      disabled: true,
      reason: 'Bitte die Warnung für den Voll-Backfill erst explizit bestätigen.'
    };
  }
  return { disabled: false, reason: '' };
}

function formatHistoryImportResult(result) {
  if (!result) return 'Noch kein Import gestartet.';
  if (!result.ok) return `Import fehlgeschlagen: ${result.error}`;
  if (result.mode === 'full') {
    return `Voll-Backfill gestartet: ${result.importedRows} Werte, ${result.importedWindows}/${result.windowsVisited} Fenster mit Daten, Job ${result.jobId}.`;
  }
  if (result.mode === 'gap') {
    return result.windowsVisited
      ? `Lücken-Backfill gestartet: ${result.importedRows} Werte, ${result.importedWindows}/${result.windowsVisited} offene Fenster bearbeitet, Job ${result.jobId}.`
      : 'Keine offenen VRM-Lücken gefunden.';
  }
  if (result.windowsVisited != null) {
    return `Backfill gestartet: ${result.importedRows} Werte, ${result.importedWindows}/${result.windowsVisited} Fenster mit Daten, Job ${result.jobId}.`;
  }
  return `Import erfolgreich: ${result.importedRows} Werte, Job ${result.jobId}.`;
}

function syncHistoryImportFormState() {
  historyImportFormState = {
    start: document.getElementById('historyImportStart')?.value || '',
    end: document.getElementById('historyImportEnd')?.value || ''
  };
}

function renderHistoryImportState() {
  const actionState = buildHistoryImportActionState({
    status: currentHistoryImportStatus,
    form: historyImportFormState,
    busy: historyImportBusy
  });
  const backfillState = buildHistoryBackfillActionState({
    status: currentHistoryImportStatus,
    busy: historyImportBusy
  });
  const fullBackfillState = buildHistoryFullBackfillActionState({
    status: currentHistoryImportStatus,
    busy: historyImportBusy,
    acknowledged: historyFullBackfillAcknowledged
  });
  const bannerText = !currentHistoryImportStatus
    ? 'VRM-Status wird geladen...'
    : currentHistoryImportStatus.backfillRunning
      ? 'VRM-Backfill laeuft gerade. Leitstand und Regelung bleiben verfuegbar, der Nachimport arbeitet im Hintergrund.'
    : !currentHistoryImportStatus.enabled
      ? 'VRM-Backfill ist derzeit deaktiviert.'
      : !currentHistoryImportStatus.ready
        ? 'VRM-Zugang ist noch nicht vollständig konfiguriert.'
        : `VRM verbunden für Portal ${currentHistoryImportStatus.vrmPortalId || '-'}. Lückenabgleich und manueller Voll-Backfill sind bereit.`;
  const bannerKind = currentHistoryImportStatus?.backfillRunning ? 'warn' : (currentHistoryImportStatus?.ready ? 'success' : 'warn');
  setBanner('historyBanner', bannerText, bannerKind);

  const button = document.getElementById('historyImportBtn');
  if (button) {
    button.disabled = actionState.disabled;
    button.textContent = historyImportBusy ? 'VRM-Job läuft...' : 'VRM-Historie importieren';
  }
  const backfillButton = document.getElementById('historyBackfillBtn');
  if (backfillButton) {
    backfillButton.disabled = backfillState.disabled;
    backfillButton.textContent = historyImportBusy || currentHistoryImportStatus?.backfillRunning ? 'VRM-Job läuft...' : 'VRM-Lücken schließen';
  }
  const fullBackfillButton = document.getElementById('historyFullBackfillBtn');
  if (fullBackfillButton) {
    fullBackfillButton.disabled = fullBackfillState.disabled;
    fullBackfillButton.textContent = historyImportBusy || currentHistoryImportStatus?.backfillRunning ? 'VRM-Job laeuft...' : 'Voll-Backfill starten';
  }
  const fullAck = document.getElementById('historyFullBackfillAck');
  if (fullAck) {
    fullAck.checked = historyFullBackfillAcknowledged;
    fullAck.disabled = historyImportBusy || Boolean(currentHistoryImportStatus?.backfillRunning);
  }
  const extendedLookbackToggle = document.getElementById('historyFullBackfillExtendedLookback');
  if (extendedLookbackToggle) {
    extendedLookbackToggle.checked = historyFullBackfillExtendedLookbackEnabled;
    extendedLookbackToggle.disabled = historyImportBusy || Boolean(currentHistoryImportStatus?.backfillRunning);
  }
  const lookbackField = document.getElementById('historyFullBackfillLookbackField');
  if (lookbackField) {
    lookbackField.hidden = !historyFullBackfillExtendedLookbackEnabled;
  }
  const lookbackInput = document.getElementById('historyFullBackfillLookbackDays');
  if (lookbackInput) {
    lookbackInput.value = historyFullBackfillLookbackDays;
    lookbackInput.disabled = !historyFullBackfillExtendedLookbackEnabled
      || historyImportBusy
      || Boolean(currentHistoryImportStatus?.backfillRunning);
  }
  setText(
    'historyReason',
    actionState.reason
      || backfillState.reason
      || fullBackfillState.reason
      || 'Der normale Backfill prüft nur den letzten Zeitraum auf echte Lücken. Voll-Backfill zieht die komplette Historie erneut.'
  );

  if (currentHistoryImportResult) {
    setBanner(
      'historyResult',
      formatHistoryImportResult(currentHistoryImportResult),
      currentHistoryImportResult.ok ? 'success' : 'error'
    );
  }
}

function renderScan(scan) {
  setText('scanMeta', scan.running ? 'Scan läuft...' : `Last update: ${fmtTs(scan.updatedAt)} | Rows: ${(scan.rows || []).length}`);
  const tbody = document.getElementById('scanRows');
  if (!tbody) return;
  tbody.innerHTML = '';
  const rows = (scan.rows || []).slice(0, 300);
  for (const r of rows) {
    const tr = document.createElement('tr');
    const tdAddr = document.createElement('td');
    tdAddr.textContent = r.addr ?? '-';
    const tdU16 = document.createElement('td');
    tdU16.textContent = Array.isArray(r.regs) ? r.regs.join(', ') : '-';
    const tdS16 = document.createElement('td');
    tdS16.textContent = Array.isArray(r.s16) ? r.s16.join(', ') : '-';
    const tdStatus = document.createElement('td');
    tdStatus.textContent = r.error ? 'ERR: ' + r.error : 'OK';
    tr.appendChild(tdAddr);
    tr.appendChild(tdU16);
    tr.appendChild(tdS16);
    tr.appendChild(tdStatus);
    tbody.appendChild(tr);
  }
}

function renderHealth(payload) {
  const mount = document.getElementById('healthChecks');
  if (!mount) return;
  mount.innerHTML = '';
  const checks = Array.isArray(payload.checks) ? payload.checks : [];
  for (const check of checks) {
    const card = document.createElement('div');
    card.className = 'config-row';
    const label = document.createElement('span');
    label.className = 'config-row-label';
    label.textContent = `${check.ok ? '✓' : '✗'} ${check.label}`;
    label.style.color = check.ok ? 'var(--flow-green)' : 'var(--flow-red, rgba(255,108,99,0.85))';
    const val = document.createElement('strong');
    val.className = 'config-row-value';
    val.textContent = check.detail || '-';
    card.appendChild(label);
    card.appendChild(val);
    mount.appendChild(card);
  }

  const service = payload.service || {};
  setText('serviceMeta', `Service: ${service.name || '-'} | Status: ${service.status || '-'} | Runtime: ${payload.runtime?.node || '-'} | Geprüft: ${fmtTs(payload.checkedAt)}`);
  const restartButton = document.getElementById('restartServiceBtn');
  if (restartButton) restartButton.disabled = !(service.enabled && service.status !== 'unavailable');

  if (!service.enabled) setBanner('healthBanner', 'Restart-Aktionen sind deaktiviert. Aktivierung erfolgt über den Installer bzw. ENV-Variablen.', 'warn');
  else if (service.status === 'unavailable') setBanner('healthBanner', `Service-Check fehlgeschlagen: ${service.detail || 'systemctl nicht erreichbar'}`, 'error');
  else setBanner('healthBanner', `Service ${service.name} ist erreichbar. Status: ${service.status}.`, 'success');
}

async function refreshScan() {
  const res = await apiFetch('/api/meter/scan');
  const scan = await res.json();
  renderScan(scan);
}

async function startScan() {
  const body = {
    unitId: Number(document.getElementById('scanUnit').value),
    start: Number(document.getElementById('scanStart').value),
    end: Number(document.getElementById('scanEnd').value),
    step: Number(document.getElementById('scanStep').value),
    quantity: Number(document.getElementById('scanQty').value)
  };
  await apiFetch('/api/meter/scan', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body)
  });
  await refreshScan();
}

async function loadSchedule() {
  const res = await apiFetch('/api/schedule');
  const data = await res.json();
  const scheduleJson = document.getElementById('scheduleJson');
  if (scheduleJson) scheduleJson.value = JSON.stringify({ rules: data.rules || [] }, null, 2);
  setText('scheduleMeta', `geladen: ${fmtTs(Date.now())}`);
}

// M20 (Feld 19.11.2026): der JSON-Editor zeigt ALLE Regeln (loadSchedule) — die
// Liste ist vollständig, auch für DC-Einspeise-Regeln (feedExcessDcPv). Ohne
// das Kennzeichen behielt der Server die letzte DC-Regel, wenn man sie hier
// löschte. Ein ausdrücklicher Eintrag im JSON gewinnt.
function buildScheduleJsonSavePayload(payload) {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) return payload;
  return { replaceDcFeedRules: true, ...payload };
}

async function saveSchedule() {
  try {
    const payload = buildScheduleJsonSavePayload(JSON.parse(document.getElementById('scheduleJson').value || '{}'));
    const res = await apiFetch('/api/schedule/rules', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(payload)
    });
    const out = await res.json();
    setText('scheduleMeta', out.ok ? `gespeichert (${out.count})` : `Fehler: ${out.detail || out.error || 'unknown'}`);
  } catch (e) {
    setText('scheduleMeta', `JSON Fehler: ${e.message}`);
  }
}

async function loadHealth() {
  const res = await apiFetch('/api/admin/health');
  const payload = await res.json();
  if (!res.ok || !payload.ok) {
    setBanner('healthBanner', `Health-Status konnte nicht geladen werden: ${payload.error || res.status}`, 'error');
    return;
  }
  renderHealth(payload);
}

async function restartService() {
  const res = await apiFetch('/api/admin/service/restart', { method: 'POST' });
  const payload = await res.json();
  if (!res.ok || !payload.ok) {
    setBanner('healthBanner', `Restart fehlgeschlagen: ${payload.error || res.status}`, 'error');
    return;
  }
  setBanner('healthBanner', 'Restart wurde angefordert. Die Seite versucht sich gleich neu zu verbinden.', 'warn');
  window.setTimeout(() => window.location.reload(), 8000);
}

// B-2 (Go-Live-Review 2026-06-10): API-Token rotieren/zurückziehen aus der UI.
// Vorher gab es nur die Backend-Endpunkte (POST /api/admin/token/{rotate,revoke})
// ohne Bedienoberfläche — ein Endkunde konnte sein Token nicht selbst erneuern.
function showTokenBanner(text, kind) {
  const el = document.getElementById('tokenBanner');
  if (el) el.hidden = false;
  setBanner('tokenBanner', text, kind);
}
async function rotateApiToken() {
  if (!window.confirm('Neuen API-Token erzeugen?\n\nDer bisherige Token wird sofort ungültig — alle externen Integrationen/Skripte müssen danach auf den NEUEN Token umgestellt werden. Der neue Token wird nur EINMAL angezeigt.')) return;
  const res = await tokenFetch('/api/admin/token/rotate', { method: 'POST' }, 'Neues API-Token erzeugen');
  const out = await res.json().catch(() => ({}));
  if (!res.ok || !out.ok) {
    showTokenBanner(tokenErrorText(out) || `Token-Rotation fehlgeschlagen: ${out.error || res.status}`, 'error');
    return;
  }
  // Dieser Browser hat das alte Token bewiesen und arbeitet mit dem neuen weiter.
  common.setStoredApiToken?.(out.token);
  loadAccessToken();
  // setBanner nutzt textContent → der Token wird nicht als HTML interpretiert.
  showTokenBanner(`Neues API-Token, jetzt kopieren und sicher aufbewahren:\n${out.token}`, 'warn');
  document.getElementById('tokenBanner')?.scrollIntoView?.({ block: 'nearest' });
  const meta = document.getElementById('tokenMeta');
  if (meta) meta.textContent = `Neuer Token-Fingerprint: ${out.fingerprint || '-'}`;
}
async function revokeApiToken() {
  if (!window.confirm('API-Token zurückziehen?\n\nZugriffe von außerhalb des Heimnetzes sind danach gesperrt, bis ein neuer Token gesetzt wird. Der Dienst startet dabei neu.')) return;
  const res = await tokenFetch('/api/admin/token/revoke', { method: 'POST' }, 'API-Token zurückziehen');
  const out = await res.json().catch(() => ({}));
  const tokenText = tokenErrorText(out);
  // Zurückgezogen (auch ohne automatischen Neustart): Das gemerkte Token gilt nicht mehr.
  if ((res.ok && out.ok) || out.error === 'service_actions_disabled') {
    common.setStoredApiToken?.('');
    loadAccessToken();
  }
  if (tokenText) {
    showTokenBanner(tokenText, 'error');
  } else if (res.ok && out.ok) {
    showTokenBanner('Token zurückgezogen. Der Dienst startet neu; externe Zugriffe sind bis zum Setzen eines neuen Tokens gesperrt.', 'warn');
  } else if (out.error === 'access_would_lock_out') {
    showTokenBanner(out.detail, 'error');
  } else if (res.status === 503) {
    showTokenBanner('Token wurde geleert, aber der automatische Neustart ist deaktiviert (Service-Aktionen aus). Bitte den Dienst manuell neu starten, damit bestehende Sitzungen ungültig werden.', 'warn');
  } else {
    showTokenBanner(`Zurückziehen fehlgeschlagen: ${out.error || res.status}`, 'error');
  }
  const meta = document.getElementById('tokenMeta');
  if (meta && out.revokedFingerprint) meta.textContent = `Zurückgezogener Fingerprint: ${out.revokedFingerprint}`;
}

// Zugang-Karte: das aktuelle Zugangstoken anzeigen/kopieren, damit der Operator
// es sichern kann (Passwort-Manager / anderes Gerät), bevor der Browser-Speicher
// geleert wird. Quelle ist der im Browser gespeicherte Token (common.js); der
// Config-Payload liefert ihn nur redacted ('***'). Standardmäßig maskiert.
function loadAccessToken() {
  const field = document.getElementById('accessTokenField');
  if (!field) return;
  const hint = document.getElementById('accessTokenHint');
  const token = (common.getStoredApiToken && common.getStoredApiToken()) || '';
  if (token && token !== '***') {
    field.value = token;
    field.dataset.has = '1';
    if (hint) hint.textContent = '';
  } else {
    field.value = '';
    field.dataset.has = '';
    field.type = 'password';
    if (hint) {
      hint.textContent = 'In diesem Browser ist kein API-Token gespeichert. Im Heimnetz geht vieles auch ohne. Braucht eine Aktion das Token, fragt DVhub danach und merkt es sich hier. Du findest es in dem Browser, mit dem DVhub eingerichtet wurde, oder auf der Box in der Datei config.json unter „apiToken“.';
    }
  }
}
window.addEventListener?.('dvhub:token-changed', loadAccessToken); // Einstellungen haben das Token geändert
// Ein anderer Tab hat es geändert: Feld neu, eine alte Meldung mit dem bisherigen Token weg.
window.addEventListener?.('storage', (event) => {
  if (event.key && event.key !== 'dvhub.apiToken') return;
  const banner = document.getElementById('tokenBanner');
  if (banner) { banner.textContent = ''; banner.hidden = true; }
  const meta = document.getElementById('tokenMeta');
  if (meta) meta.textContent = '-';
  loadAccessToken();
});
function toggleAccessTokenReveal() {
  const field = document.getElementById('accessTokenField');
  const btn = document.getElementById('toggleTokenBtn');
  if (!field || !field.dataset.has) return;
  const reveal = field.type === 'password';
  field.type = reveal ? 'text' : 'password';
  if (btn) btn.textContent = reveal ? 'Verbergen' : 'Anzeigen';
}
async function copyAccessToken() {
  const field = document.getElementById('accessTokenField');
  if (!field || !field.dataset.has || !field.value) {
    showTokenBanner('Kein Zugangstoken zum Kopieren vorhanden.', 'warn');
    return;
  }
  if (await common.copyText(field.value)) {
    showTokenBanner('Zugangstoken in die Zwischenablage kopiert. Sicher aufbewahren.', 'info');
  } else {
    showTokenBanner('Kopieren nicht möglich. Bitte „Anzeigen“ wählen, das Feld markieren und kopieren.', 'warn');
  }
}

async function loadHistoryImportStatus() {
  const res = await apiFetch('/api/history/import/status');
  const payload = await res.json();
  if (!res.ok || !payload.ok) {
    currentHistoryImportStatus = {
      enabled: false,
      ready: false,
      provider: 'vrm',
      vrmPortalId: ''
    };
    currentHistoryImportResult = { ok: false, error: payload.error || String(res.status) };
    renderHistoryImportState();
    return;
  }
  currentHistoryImportStatus = payload.historyImport || null;
  renderHistoryImportState();
}

async function triggerHistoryImport() {
  historyImportBusy = true;
  renderHistoryImportState();
  const payload = buildHistoryImportRequest(historyImportFormState);
  const res = await apiFetch('/api/history/import', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(payload)
  });
  const body = await res.json();
  currentHistoryImportResult = body;
  historyImportBusy = false;
  await loadHistoryImportStatus();
  renderHistoryImportState();
  if (!res.ok || !body.ok) throw new Error(body.error || String(res.status));
}

async function triggerHistoryBackfill(mode = 'gap') {
  historyImportBusy = true;
  renderHistoryImportState();
  const payload = mode === 'full'
    ? buildHistoryFullBackfillRequest({
      extendedLookbackEnabled: historyFullBackfillExtendedLookbackEnabled,
      maxLookbackDays: historyFullBackfillLookbackDays
    })
    : buildHistoryGapBackfillRequest();
  const res = await apiFetch('/api/history/backfill/vrm', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(payload)
  });
  const body = await res.json();
  currentHistoryImportResult = body;
  historyImportBusy = false;
  await loadHistoryImportStatus();
  renderHistoryImportState();
  if (!res.ok || !body.ok) throw new Error(body.error || String(res.status));
}

// --- DV Signal Log ---
const DV_SIGNAL_TYPES = new Set([
  'ctrl_off', 'ctrl_on', 'ctrl_lease_expired',
  'dv_victron_write', 'dv_victron_write_error',
  'modbus_fc6', 'modbus_fc16', 'modbus_write_rejected_nothalt',
  'negative_price_protection_on', 'negative_price_protection_off',
  'control_write', 'sma_plan_applied',
  'schedule_auto_disabled', 'schedule_stop_soc_reached'
]);

const DV_SIGNAL_LABELS = {
  ctrl_off: 'Abregelung',
  ctrl_on: 'Freigabe',
  ctrl_lease_expired: 'Lease abgelaufen',
  dv_victron_write: 'Victron Write',
  dv_victron_write_error: 'Victron Write Fehler',
  modbus_fc6: 'Modbus FC6 Write',
  modbus_fc16: 'Modbus FC16 Write',
  modbus_write_rejected_nothalt: 'Modbus Write abgelehnt (Not-Halt)',
  negative_price_protection_on: 'Negativpreis-Schutz AN',
  negative_price_protection_off: 'Negativpreis-Schutz AUS',
  control_write: 'Setpoint Write',
  sma_plan_applied: 'Börsenautomatik Plan',
  schedule_auto_disabled: 'Regel deaktiviert',
  schedule_stop_soc_reached: 'Stop-SoC erreicht'
};

const DV_SIGNAL_FILTER_MAP = {
  all: null,
  ctrl: ['ctrl_off', 'ctrl_on', 'ctrl_lease_expired', 'negative_price_protection_on', 'negative_price_protection_off'],
  modbus: ['modbus_fc6', 'modbus_fc16', 'modbus_write_rejected_nothalt', 'control_write'],
  victron: ['dv_victron_write', 'dv_victron_write_error'],
  sma: ['sma_plan_applied', 'schedule_auto_disabled', 'schedule_stop_soc_reached']
};

let dvLogEntries = [];

async function loadDvSignalLog() {
  setText('dvLogMeta', 'Laden...');
  const source = document.getElementById('dvLogSource')?.value || 'ram';
  try {
    let rawEntries;
    if (source === 'db') {
      const res = await apiFetch('/api/log/dv-signals?limit=500');
      const data = await res.json();
      if (!data.ok) throw new Error(data.error || 'DB-Abfrage fehlgeschlagen');
      rawEntries = (data.rows || []).map((e) => ({
        ...e,
        type: e.event,
        detail: { ...(e.meta || {}), reason: e.reason, source: e.source, target: e.target, value: e.value }
      }));
    } else {
      const res = await apiFetch('/api/log?limit=1000');
      const data = await res.json();
      rawEntries = Array.isArray(data?.rows) ? data.rows : (Array.isArray(data) ? data : []);
      rawEntries = rawEntries.map((e) => ({
        ...e,
        type: e.type || e.event,
        detail: e.detail || e
      }));
    }
    dvLogEntries = source === 'db' ? rawEntries : rawEntries.filter((e) => DV_SIGNAL_TYPES.has(e.type));
    renderDvSignalLog();
    const label = source === 'db' ? 'Datenbank (persistent)' : 'RAM (aktuelle Sitzung)';
    setText('dvLogMeta', `${dvLogEntries.length} DV-Signale aus ${label}`);
  } catch (error) {
    setText('dvLogMeta', `Fehler: ${error.message}`);
  }
}

function renderDvSignalLog() {
  const tbody = document.getElementById('dvLogRows');
  if (!tbody) return;
  const filterKey = document.getElementById('dvLogFilter')?.value || 'all';
  const allowed = DV_SIGNAL_FILTER_MAP[filterKey];
  const filtered = allowed ? dvLogEntries.filter((e) => allowed.includes(e.type)) : dvLogEntries;

  tbody.innerHTML = '';
  for (const entry of filtered.slice(0, 200)) {
    const tr = document.createElement('tr');
    const isError = entry.type.includes('error') || entry.type === 'ctrl_off' || entry.type === 'neg_price_cutoff' || entry.type === 'schedule_auto_disabled' || entry.type === 'schedule_stop_soc_reached';
    const isOk = entry.type === 'ctrl_on' || entry.type === 'neg_price_restore' || entry.type === 'sma_plan_applied';
    const isInfo = entry.type === 'control_write';
    tr.style.color = isError ? '#ef4444' : (isOk ? '#22c55e' : (isInfo ? '#3b82f6' : ''));

    const tdTime = document.createElement('td');
    tdTime.textContent = fmtTs(entry.ts);
    tr.appendChild(tdTime);

    const tdType = document.createElement('td');
    tdType.textContent = DV_SIGNAL_LABELS[entry.type] || entry.type;
    tr.appendChild(tdType);

    const tdDetail = document.createElement('td');
    const detail = entry.detail || entry.data || {};
    const parts = [];
    if (detail.reason) parts.push(`Grund: ${detail.reason}`);
    if (detail.register) parts.push(`Register: ${detail.register}`);
    if (detail.address !== undefined) parts.push(`Addr: ${detail.address}`);
    if (detail.value !== undefined) parts.push(`Wert: ${detail.value}`);
    if (detail.remote) parts.push(`Remote: ${detail.remote}`);
    if (detail.feedIn !== undefined) parts.push(`Feed-In: ${detail.feedIn}`);
    if (detail.forcedOff !== undefined) parts.push(`Abgeregelt: ${detail.forcedOff}`);
    if (detail.price !== undefined) parts.push(`Preis: ${detail.price} ct/kWh`);
    if (detail.limit !== undefined) parts.push(`Limit: ${detail.limit} W`);
    if (detail.error) parts.push(`Fehler: ${detail.error}`);
    if (detail.offUntil) parts.push(`Bis: ${fmtTs(detail.offUntil)}`);
    if (detail.values) parts.push(`Values: [${detail.values}]`);
    if (detail.qty !== undefined) parts.push(`Qty: ${detail.qty}`);
    if (detail.target) parts.push(`Ziel: ${detail.target}`);
    if (detail.source) parts.push(`Quelle: ${detail.source}`);
    if (detail.raw !== undefined) parts.push(`Raw: ${detail.raw}`);
    if (detail.scaled !== undefined) parts.push(`Skaliert: ${detail.scaled}`);
    if (detail.writeType) parts.push(`Typ: ${detail.writeType === 'http_pickup' ? 'HTTP-Abholung (kein MQTT)' : detail.writeType}`);
    if (detail.fc !== undefined) parts.push(`FC: ${detail.fc}`);
    if (detail.slots !== undefined) parts.push(`Slots: ${detail.slots}`);
    if (detail.energyKwh !== undefined) parts.push(`Energie: ${detail.energyKwh} kWh`);
    if (detail.estimatedRevenueEur !== undefined) parts.push(`Erlös: ${detail.estimatedRevenueEur} €`);
    if (detail.soc !== undefined) parts.push(`SoC: ${detail.soc}%`);
    if (detail.id) parts.push(`Regel: ${detail.id}`);
    tdDetail.textContent = parts.length > 0 ? parts.join(' | ') : JSON.stringify(detail);
    tr.appendChild(tdDetail);

    tbody.appendChild(tr);
  }
  if (filtered.length === 0) {
    const tr = document.createElement('tr');
    const td = document.createElement('td');
    td.colSpan = 3;
    td.textContent = 'Keine DV-Signale im aktuellen Log.';
    td.style.textAlign = 'center';
    td.style.color = '#888';
    tr.appendChild(td);
    tbody.appendChild(tr);
  }
}

// --- Software Update ---
// T-COMMIT-PIN: das Commit-Feld ist nur im Dev-Channel sinnvoll (Stable folgt
// Release-Tags). Sichtbarkeit zentral an den aktiven Channel koppeln.
function updatePinRefVisibility(channel) {
  const row = document.getElementById('updatePinRefRow');
  if (row) row.hidden = channel !== 'dev';
}

// Version und Laufzeit (Container oder Betriebssystem) neben dem Update-Kasten:
// Ein Docker-Container wird nicht per Update aktualisiert, sondern durch ein
// neues Image ersetzt.
async function renderAppRuntimeLine() {
  const el = document.getElementById('appRuntimeLine');
  if (!el) return;
  try {
    const res = await apiFetch('/api/admin/health');
    const j = await res.json();
    if (!res.ok || !j.ok) return;
    const rt = j.runtime || {};
    const version = j.app?.versionLabel || '';
    let text = `Läuft als: ${rt.label || '—'}${version ? ` · ${version}` : ''}`;
    if (rt.kind === 'container') text += ' — Updates mit dem Installer: curl -fsSL https://raw.githubusercontent.com/chloepriceless/dvhub/main/docker/install.sh | bash -s -- --dir <installationsordner>';
    el.textContent = text;
  } catch { /* Anzeige ist optional */ }
}

async function checkForUpdate() {
  setBanner('updateBanner', 'Prüfe auf Updates...', 'info');
  document.getElementById('updateChangelog').style.display = 'none';
  document.getElementById('updateActions').style.display = 'none';
  try {
    const res = await apiFetch('/api/admin/update/check');
    const data = await res.json();
    if (!data.ok) {
      if (data.code === 'container_runtime') {
        setBanner('updateBanner', 'Docker-Container: DVhub wird durch ein neues Image aktualisiert, nicht hier.', 'info');
      } else {
        setBanner('updateBanner', `Fehler: ${data.error}`, 'error');
      }
      setText('updateMeta', '-');
      return;
    }
    try { sessionStorage.setItem('dvhub_update_check_result', JSON.stringify(data)); } catch (_) { /* ohne Speicher wird eben neu geprüft */ }
    renderUpdateCheck(data);
  } catch (error) {
    setBanner('updateBanner', `Update-Check fehlgeschlagen: ${error.message}`, 'error');
  }
}

// Automatische Prüfung beim Öffnen: höchstens alle 10 Minuten neu abfragen,
// dazwischen das letzte Ergebnis zeigen. Ohne das blieb nach einem erneuten
// Öffnen der Seite „Version wird geprüft..." stehen, obwohl nichts lief.
function autoCheckForUpdate() {
  const cooldownMs = 10 * 60 * 1000;
  let lastCheck = 0;
  let cached;
  try {
    lastCheck = Number(sessionStorage.getItem('dvhub_update_check_at') || 0);
    cached = JSON.parse(sessionStorage.getItem('dvhub_update_check_result') || 'null');
  } catch (_) { cached = null; }
  if (cached && cached.ok && Date.now() - lastCheck <= cooldownMs) {
    try { renderUpdateCheck(cached); return; } catch (_) { /* dann eben neu prüfen */ }
  }
  try { sessionStorage.setItem('dvhub_update_check_at', String(Date.now())); } catch (_) { /* noop */ }
  checkForUpdate().catch(() => {});
}

// Bleeding Edge für Paket-Boxen (Christin, 05.11.2026): ob es ein
// veröffentlichtes dev-Paket gibt, weiß nur der Server (signierter dev-Index).
// Lehnt er ab, zeigt die Seite seine Meldung und bleibt beim alten Kanal.
// dev_requires_git: Antwort eines 1.0.9-Servers (Seite aus dem Cache).
const PACKAGE_DEV_NOTICE = 'Für Paket-Installationen ist derzeit kein Bleeding-Edge-Paket veröffentlicht. Die Box bleibt auf Stabil.';
const PACKAGE_DEV_NOTICE_109 = 'Bleeding Edge gibt es nur für git-Installationen. Paket-Installationen bleiben auf Stabil.';
let updateInstallMode = null;
function channelRejectNotice(data) {
  if (!data || data.ok) return null;
  if (data.error === 'dev_package_unavailable') return data.message || PACKAGE_DEV_NOTICE;
  if (data.error === 'dev_requires_git') return data.message || PACKAGE_DEV_NOTICE_109;
  return null;
}

// Release-Paket (docs/release-pakete.md): Versionen statt Commits, Rückweg
// auf die vorige Version ohne Download.
function renderPackageUpdateCheck(data) {
  const channelSelect = document.getElementById('updateChannel');
  if (channelSelect && data.channel) channelSelect.value = data.channel;
  updatePinRefVisibility('stable');
  const cur = data.current?.release || data.current?.version || '?';
  const latest = data.latest?.release || '?';
  setText('updateMeta', `Channel: ${data.channel === 'dev' ? 'Dev' : 'Stable'} | Paket: ${cur} | Neueste: ${latest}`);
  // data.notice: Kanal dev eingestellt, aber kein Bleeding-Edge-Paket
  // veröffentlicht — geprüft wurde Stabil.
  const pre = data.notice ? `${data.notice} ` : '';
  if (data.updateAvailable) setBanner('updateBanner', `${pre}Neue Version verfügbar: ${latest}`, 'warning');
  else setBanner('updateBanner', `${pre}DVhub ist aktuell — ${cur}`, data.notice ? 'info' : 'success');
  const rb = document.getElementById('rollbackUpdateBtn');
  if (rb) {
    rb.hidden = !data.previous;
    rb.textContent = data.previous ? `Vorige Version wiederherstellen (${data.previous})` : 'Vorige Version wiederherstellen';
    rb.dataset.previous = data.previous || '';
  }
  const changelogDiv = document.getElementById('updateChangelog');
  if (data.updateAvailable && data.changelog && data.changelog.length) {
    changelogDiv.innerHTML = '<p class="tools-updates-changelog-head">Änderungen:</p>' +
      data.changelog.map((line) => { const el = document.createElement('div'); el.className = 'config-row'; el.textContent = line; return el.outerHTML; }).join('');
    changelogDiv.style.display = 'block';
  }
  if (data.updateAvailable) document.getElementById('updateActions').style.display = 'flex';
}

const RELEASE_PHASES = {
  queued: 'Auftrag gestartet', start: 'Vorbereitung', index: 'Kanal-Index prüfen', download: 'Paket laden',
  verify: 'Prüfsumme und Signatur prüfen', unpack: 'Entpacken', 'verify-files': 'Dateien prüfen',
  switch: 'Umschalten', unit: 'Dienst umstellen', provision: 'Einrichten', restart: 'Neustart',
  health: 'Gesundheitsprüfung', rollback: 'Rückweg',
};

// Gehört ein Stand aus /api/admin/update/status zum gerade gestarteten
// Auftrag? Ohne Uhrvergleich zwischen Browser und Box (Gesamtprüfung 1.0.9):
// `started` stammt von der Box-Uhr. Neu ist ein Stand, dessen `started` sich
// gegenüber dem Stand vor dem Auftrag geändert hat; ist der unbekannt, zählt
// ein Ergebnis erst, nachdem der Auftrag laufend gesehen wurde.
// → 'ignore' | 'active' | 'done'
function releaseJobVerdict(st, baseline, seenActive) {
  if (!st || !st.state) return 'ignore';
  const active = st.state === 'running' || st.state === 'queued';
  // Anker = erster Stand nach dem Start (Box-Uhr): dieser und jeder spätere
  // gehört zum Auftrag — beides Zeiten der Box, kein Vergleich mit dem Browser.
  if (baseline && baseline.anchor) {
    const ours = st.started === baseline.anchor || Date.parse(st.started) >= Date.parse(baseline.anchor);
    if (!ours) return 'ignore';
    return active ? 'active' : 'done';
  }
  if (baseline && baseline.known) {
    if (baseline.started && st.started === baseline.started) return 'ignore';
    return active ? 'active' : 'done';
  }
  if (active) return 'active';
  return seenActive ? 'done' : 'ignore';
}

// Stand vor dem Auftrag festhalten (Vergleichsbasis für releaseJobVerdict).
async function releaseJobBaseline() {
  try {
    const res = await apiFetch('/api/admin/update/status');
    const data = await res.json();
    return { known: true, started: (data && data.status && data.status.started) || null };
  } catch (_) {
    return { known: false };
  }
}

// Auftrag des Helfers verfolgen: Fortschritt, Neustart überbrücken, Ergebnis.
async function trackReleaseJob(label, baseline) {
  let seenActive = false;
  // Stand vor dem Auftrag unbekannt: den ersten Stand nach dem Start als Anker
  // nehmen — der Helfer schreibt „queued“, bevor er den Start bestätigt. So
  // geht auch ein schnell scheiternder Auftrag nicht verloren (Gegenprüfung
  // ce629829, P3).
  if (!(baseline && baseline.known)) {
    try {
      const res = await apiFetch('/api/admin/update/status');
      const data = await res.json();
      const a = data && data.status;
      if (a && a.started) baseline = { known: true, started: null, anchor: a.started };
    } catch (_) { /* weiter wie bisher: Ergebnis erst nach „läuft“ */ }
  }
  const deadline = Date.now() + 20 * 60 * 1000;
  while (Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 2000));
    let data;
    try {
      const res = await apiFetch('/api/admin/update/status');
      data = await res.json();
    } catch (_) {
      setBanner('updateBanner', `${label}: DVhub startet neu …`, 'info');
      continue;
    }
    const st = data && data.status;
    const verdict = releaseJobVerdict(st, baseline, seenActive);
    if (verdict === 'ignore') continue;
    if (verdict === 'active') {
      seenActive = true;
      let text = `${label}: ${RELEASE_PHASES[st.phase] || st.phase}`;
      if (st.phase === 'download' && st.progress && st.progress.total) {
        text += ` (${Math.round((st.progress.bytes / st.progress.total) * 100)} %)`;
      }
      if (st.message) text += ` — ${st.message}`;
      setBanner('updateBanner', text, 'info');
      continue;
    }
    if (st.state === 'ok') {
      setBanner('updateBanner', `${st.message || 'Fertig'} — Seite lädt neu …`, 'success');
      setTimeout(() => window.location.reload(), 3000);
    } else {
      setBanner('updateBanner', `${label} fehlgeschlagen: ${st.message || st.state}`, 'error');
    }
    try { sessionStorage.removeItem('dvhub_update_check_result'); } catch (_) { /* */ }
    return st;
  }
  setBanner('updateBanner', `${label}: keine Rückmeldung — bitte Seite neu laden`, 'warning');
  return null;
}

async function rollbackUpdate() {
  const rb = document.getElementById('rollbackUpdateBtn');
  const prev = rb?.dataset.previous || '';
  if (!(await window.dvConfirm(
    `Vorige Version ${prev} wiederherstellen?\n\nDVhub schaltet ohne Download auf ${prev} zurück, startet neu und prüft danach den Zustand.`,
    { title: 'Vorige Version', okLabel: 'Wiederherstellen', variant: 'primary' }
  ))) return;
  if (rb) rb.disabled = true;
  try {
    const baseline = await releaseJobBaseline();
    const res = await apiFetch('/api/admin/update/rollback', { method: 'POST' });
    const data = await res.json();
    if (!data.ok) { setBanner('updateBanner', `Rückweg fehlgeschlagen: ${data.message || data.error}`, 'error'); return; }
    await trackReleaseJob('Rückweg', baseline);
  } catch (error) {
    setBanner('updateBanner', `Rückweg fehlgeschlagen: ${error.message}`, 'error');
  } finally {
    if (rb) rb.disabled = false;
  }
}

function renderUpdateCheck(data) {
  updateInstallMode = data.mode === 'package' ? 'package' : 'git';
  if (data.mode === 'package') { renderPackageUpdateCheck(data); return; }
  {
    // Sync channel dropdown with server state
    const channelSelect = document.getElementById('updateChannel');
    if (channelSelect && data.channel) channelSelect.value = data.channel;
    updatePinRefVisibility(data.channel);

    if (data.channel === 'stable') {
      const currentLabel = data.current.tag || data.current.revision;
      // Pre-Release (T-UPDATE-ANCHOR): noch kein Release-Tag erreichbar — der
      // Server meldet Branch-Drift (latest.tag=null, latest.revision gesetzt,
      // prerelease:true). Revision statt "null" anzeigen.
      const latestLabel = data.latest.tag || data.latest.revision || 'unbekannt';
      const preNote = data.prerelease ? ' (Pre-Release: folgt main bis zum ersten Release)' : '';
      setText('updateMeta', `Channel: Stable | Aktuell: ${currentLabel} | Neueste Version: ${latestLabel}${preNote}`);
      if (data.updateAvailable) {
        setBanner('updateBanner', `Neue Version verfügbar: ${latestLabel}`, 'warning');
      } else {
        setBanner('updateBanner', `DVhub ist aktuell — ${currentLabel}`, 'success');
      }
    } else {
      setText('updateMeta', `Channel: Dev | Aktuell: ${data.current.revision} | Remote: ${data.latest.revision}${data.behind ? ` | ${data.behind} Commits hinter main` : ''}${data.ahead ? ` | ${data.ahead} voraus` : ''}`);
      if (data.updateAvailable) {
        setBanner('updateBanner', `Update verfügbar! ${data.behind} Commit${data.behind > 1 ? 's' : ''} hinter origin/main.`, 'warning');
      } else {
        setBanner('updateBanner', 'DVhub ist aktuell — keine Updates verfügbar.', 'success');
      }
    }

    if (data.updateAvailable) {
      const changelogDiv = document.getElementById('updateChangelog');
      if (data.changelog && data.changelog.length) {
        changelogDiv.innerHTML = '<p class="tools-updates-changelog-head">Änderungen:</p>' +
          data.changelog.map(line => {
            const el = document.createElement('div');
            el.className = 'config-row';
            el.textContent = line;
            return el.outerHTML;
          }).join('');
        changelogDiv.style.display = 'block';
      }
      // .svc-actions-block / .svc-changelog-block default to display:none in CSS,
      // so style.display='' would fall back to none (button stays hidden). Set an
      // explicit visible value — matches the working systemUpdatesActions reveal.
      document.getElementById('updateActions').style.display = 'flex';
    }
  }
}

async function applyUpdate() {
  // T-COMMIT-PIN: optionaler gezielter Commit (nur Dev-Channel). Leer = Channel-HEAD.
  const pinInput = document.getElementById('updatePinRef');
  const pinRow = document.getElementById('updatePinRefRow');
  const pinRef = (pinRow && !pinRow.hidden && pinInput) ? pinInput.value.trim() : '';
  if (pinRef) {
    if (!/^[0-9a-fA-F]{7,40}$/.test(pinRef)) {
      setBanner('updateBanner', 'Ungültiger Commit: 7–40 Hex-Zeichen (z. B. 0ae0128).', 'error');
      return;
    }
    if (!(await window.dvConfirm(
      `Gezielten Commit installieren?\n\nDVhub wird exakt auf Commit ${pinRef} gesetzt (statt des neuesten Dev-Stands) und neu gestartet. Der Commit muss von origin/main erreichbar sein.`,
      { title: 'Gezielten Commit installieren', okLabel: 'Installieren', variant: 'primary' }
    ))) return;
  }

  const btn = document.getElementById('applyUpdateBtn');
  if (btn) { btn.disabled = true; btn.textContent = 'Update läuft...'; }
  setBanner('updateBanner', pinRef ? `Commit ${pinRef} wird installiert — bitte warten...` : 'Update wird installiert — bitte warten...', 'info');
  try {
    const postApply = (allowDowngrade) => apiFetch('/api/admin/update/apply', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ...(pinRef ? { ref: pinRef } : {}), ...(allowDowngrade ? { allowDowngrade: true } : {}) })
    });
    // Stand vor dem Auftrag: daran erkennt die Verfolgung den neuen (ohne Uhrvergleich).
    const baseline = await releaseJobBaseline();
    let data = await (await postApply(false)).json();
    // Paket-Box: ein „Update“, das zurückstufen würde, nur nach Bestätigung.
    if (!data.ok && data.error === 'downgrade_blocked') {
      if (await window.dvConfirm(
        `Das Update wäre ein Rückschritt: installiert ist ${data.current}, Ziel ist ${data.target || data.requested}.\n\nTrotzdem die ältere Fassung installieren?`,
        { title: 'Ältere Fassung installieren?', okLabel: 'Zurückstufen', variant: 'danger' }
      )) {
        data = await (await postApply(true)).json();
      } else {
        setBanner('updateBanner', `Kein Update: ${data.target || data.requested} wäre älter als ${data.current}.`, 'info');
        if (btn) { btn.disabled = false; btn.textContent = 'Update installieren & neu starten'; }
        return;
      }
    }
    if (data.ok && data.noop) {
      // Schon aktuell: kein Job gestartet — klare Rückmeldung statt scheinbar
      // totem Button (Tester-Fund 1.0.10).
      setBanner('updateBanner', data.message || 'DVhub ist bereits auf der neuesten Version.', 'success');
      if (btn) { btn.disabled = false; btn.textContent = 'Update installieren & neu starten'; }
      return;
    }
    if (data.ok && data.mode === 'package') {
      document.getElementById('updateActions').style.display = 'none';
      const st = await trackReleaseJob('Update', baseline);
      if (btn && (!st || st.state !== 'ok')) { btn.disabled = false; btn.textContent = 'Update installieren & neu starten'; }
    } else if (data.ok) {
      setBanner('updateBanner', 'Update installiert! Service startet neu — Seite lädt in 10 Sekunden automatisch neu.', 'success');
      document.getElementById('updateActions').style.display = 'none';
      setTimeout(() => window.location.reload(), 10000);
    } else {
      setBanner('updateBanner', `Update fehlgeschlagen: ${data.message || data.error}`, 'error');
      if (btn) { btn.disabled = false; btn.textContent = 'Update installieren & neu starten'; }
    }
  } catch (error) {
    setBanner('updateBanner', `Update fehlgeschlagen: ${error.message}`, 'error');
    if (btn) { btn.disabled = false; btn.textContent = 'Update installieren & neu starten'; }
  }
}

async function switchUpdateChannel(newChannel) {
  const channelSelect = document.getElementById('updateChannel');
  const previousChannel = newChannel === 'stable' ? 'dev' : 'stable';
  const revertDropdown = () => { if (channelSelect) channelSelect.value = previousChannel; updatePinRefVisibility(previousChannel); };
  // Commit-Feld sofort auf den Zielchannel spiegeln (revert setzt es zurück).
  updatePinRefVisibility(newChannel);

  const label = newChannel === 'stable' ? 'Stable (Releases)' : 'Bleeding Edge (Dev Commits)';
  // Plan 08-11 Task 1: replace native confirm() with branded dvConfirm modal.
  if (!(await window.dvConfirm(
    `Wechsel zu ${label}?\n\nDVhub wird auf ${updateInstallMode === 'package'
      ? (newChannel === 'stable' ? 'das neueste stabile Paket' : 'das neueste Bleeding-Edge-Paket')
      : (newChannel === 'stable' ? 'den neuesten Release-Tag' : 'den aktuellen main-Branch')} umgestellt und neu gestartet.`,
    { title: 'Update-Channel wechseln', okLabel: 'Wechseln', variant: 'primary' }
  ))) {
    revertDropdown();
    return;
  }
  setBanner('updateBanner', `Wechsel zu ${label} — bitte warten...`, 'info');
  try {
    const postSwitch = (allowDowngrade) => apiFetch('/api/admin/update/channel', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(allowDowngrade ? { channel: newChannel, allowDowngrade: true } : { channel: newChannel })
    });
    // Stand vor dem Auftrag: daran erkennt die Verfolgung den neuen (ohne Uhrvergleich).
    const baseline = await releaseJobBaseline();
    let data = await (await postSwitch(false)).json();
    const rejected = channelRejectNotice(data);
    if (rejected) {
      updateInstallMode = 'package';
      setBanner('updateBanner', rejected, 'info');
      revertDropdown();
      return;
    }
    // Strix R-0003: der Wechsel stuft nicht mehr still auf eine ältere Fassung
    // zurück — nur nach ausdrücklicher Bestätigung.
    if (!data.ok && data.error === 'downgrade_blocked') {
      const target = String(data.target || '').replace(/^origin\/main$/, 'main-Branch');
      if (await window.dvConfirm(
        `Der Wechsel zu ${label} wäre ein Rückschritt: installiert ist ${data.current}, Ziel ist ${target}.`
        + (/Commits/.test(String(data.detail || '')) ? `\n${String(data.detail).replace(/^downgrade_blocked:\s*/, '')} — diese Änderungen gingen verloren.` : '')
        + '\n\nTrotzdem auf die ältere Fassung wechseln?',
        { title: 'Ältere Fassung installieren?', okLabel: 'Zurückstufen', variant: 'danger' }
      )) {
        setBanner('updateBanner', `Wechsel zu ${label} — bitte warten...`, 'info');
        data = await (await postSwitch(true)).json();
      } else {
        setBanner('updateBanner', `Kanal bleibt: ${label} hätte die installierte Fassung ${data.current} zurückgestuft.`, 'info');
        revertDropdown();
        return;
      }
    }
    if (data.ok && data.mode === 'package') {
      // Kanal ließ sich nicht speichern (Auftrag läuft trotzdem): vor dem
      // Verfolgen sichtbar machen — nach Erfolg lädt die Seite neu.
      if (data.warning) {
        await window.dvConfirm(
          `Die Installation läuft, aber der Kanal ${label} konnte nicht gespeichert werden (${data.warning}).\n\nBitte nach dem Neustart den Kanal erneut wählen, sonst prüft DVhub weiter im bisherigen Kanal.`,
          { title: 'Kanal nicht gespeichert', okLabel: 'Verstanden', variant: 'danger' }
        );
      }
      const st = await trackReleaseJob(`Wechsel zu ${label}`, baseline);
      if (!st || st.state !== 'ok') revertDropdown();
      // Den Kanal setzt der Server selbst zurück (Status → channelSwitch).
      if (st && st.state !== 'ok') {
        setBanner('updateBanner', `Wechsel zu ${label} fehlgeschlagen: ${st.message || st.state} — der bisherige Kanal bleibt eingestellt.`, 'error');
      }
    } else if (data.ok) {
      setBanner('updateBanner', `Channel gewechselt zu ${label}. Service startet neu — Seite lädt in 10 Sekunden automatisch neu.`, 'success');
      setTimeout(() => window.location.reload(), 10000);
    } else {
      setBanner('updateBanner', `Channel-Wechsel fehlgeschlagen: ${data.message || data.error}`, 'error');
      revertDropdown();
    }
  } catch (error) {
    setBanner('updateBanner', `Channel-Wechsel fehlgeschlagen: ${error.message}`, 'error');
    revertDropdown();
  }
}

// System Updates (loadSystemInfo/checkSystemUpdates/applySystemUpdates): owned
// by settings.js — see the wiring note near initToolsPage() below. Was
// duplicated here with the pre-redesign text-status-*/tools-updates-table CSS
// classes; since tools.js loads AFTER settings.js on settings.html, this
// definition silently shadowed settings.js's ob-Look-styled version (sa-*
// classes) for every caller, and both files' addEventListener wiring fired the
// handler twice per click. Removed — settings.js is now the sole owner.

// ── VPN Diagnose ──────────────────────────────────────────────────────
let vpnLogData = [];

async function loadVpnStatus() {
  const banner = document.getElementById('vpnToolStatus');
  if (!banner) return;
  try {
    const r = await apiFetch('/api/vpn/status');
    const vpn = await r.json();
    if (!vpn || !vpn.enabled) { banner.textContent = 'VPN ist deaktiviert.'; return; }
    const labels = { connected: 'Verbunden', connecting: 'Verbinde...', disconnected: 'Getrennt', error: 'Fehler' };
    // Review 2026-06-10 (P2-5): status/tunIp/profileName/lastError come from the
    // VPN subsystem (daemon error strings!) — escape before the innerHTML sink.
    // The settings.js twin of this function already escapes; keep them aligned.
    let html = `<strong>${labels[vpn.status] || escapeHtml(vpn.status)}</strong>`;
    if (vpn.tunIp) html += ` | IP: ${escapeHtml(vpn.tunIp)}`;
    if (vpn.profileName) html += ` | Profil: ${escapeHtml(vpn.profileName)}`;
    if (vpn.uptimeSeconds > 0) {
      const h = Math.floor(vpn.uptimeSeconds / 3600);
      const m = Math.floor((vpn.uptimeSeconds % 3600) / 60);
      html += ` | Uptime: ${h > 0 ? h + 'h ' : ''}${m}m`;
    }
    if (vpn.reconnectAttempts) html += ` | Reconnects: ${escapeHtml(vpn.reconnectAttempts)}`;
    if (vpn.certDaysRemaining != null && vpn.certDaysRemaining <= 30) {
      html += ` | <span class="text-status-warn">Cert: ${escapeHtml(vpn.certDaysRemaining)}d</span>`;
    }
    if (vpn.lastError) html += ` | Fehler: ${escapeHtml(vpn.lastError)}`;
    const mb = globalThis.DVhubSettingsVpn?.vpnModbusInfo?.(vpn);
    if (mb) {
      html += `<br>${escapeHtml(mb.activity)}`;
      if (mb.portHint) html += `<br><span class="text-status-warn">${escapeHtml(mb.portHint)}</span>`;
    }
    banner.innerHTML = html;
  } catch {
    banner.textContent = 'VPN-Status konnte nicht geladen werden.';
  }
}

async function vpnAction(action) {
  try {
    await apiFetch(`/api/vpn/${action}`, { method: 'POST' });
    await loadVpnStatus();
  } catch (e) {
    const banner = document.getElementById('vpnToolStatus');
    if (banner) banner.textContent = `Fehler: ${e.message}`;
  }
}

async function loadVpnLog() {
  try {
    const r = await apiFetch('/api/vpn/history');
    vpnLogData = await r.json();
    renderVpnLog();
  } catch {
    vpnLogData = [];
    renderVpnLog();
  }
}

function renderVpnLog() {
  const tbody = document.getElementById('vpnLogRows');
  if (!tbody) return;
  const filter = document.getElementById('vpnLogFilter')?.value || 'all';

  let rows = vpnLogData;
  if (filter !== 'all') {
    rows = rows.filter(e => e.event && e.event.includes(filter));
  }

  // Review 2026-06-10 (P2-5): event names and detail key/values are free text
  // from the VPN event log — escape everything before the innerHTML sink
  // (JSON.stringify does NOT neutralise </> for HTML).
  tbody.innerHTML = rows.slice().reverse().map(e => {
    const ts = e.ts ? new Date(e.ts).toLocaleString('de-DE') : '-';
    const details = Object.entries(e)
      .filter(([k]) => k !== 'ts' && k !== 'event')
      .map(([k, v]) => `${k}: ${typeof v === 'object' ? JSON.stringify(v) : v}`)
      .join(', ');
    return `<tr><td>${escapeHtml(ts)}</td><td>${escapeHtml(e.event || '-')}</td><td>${escapeHtml(details || '-')}</td></tr>`;
  }).join('');
}

// T-0113 Tier 1: pull the redacted support bundle and save it. Uses apiFetch
// (Bearer header — NOT a token-in-URL download, which would leak into history)
// and the server's Content-Disposition filename. CSP-safe: anchor + click, no
// inline handlers.
async function downloadSupportBundle() {
  const btn = document.getElementById('supportBundleBtn');
  const result = document.getElementById('supportBundleResult');
  const win = document.getElementById('supportBundleWindow')?.value || '';
  const origLabel = btn ? btn.textContent : '';
  if (btn) { btn.disabled = true; btn.textContent = 'Erzeuge Bundle…'; }
  if (result) result.textContent = 'Sammle Logs, System & Health (redigiert)…';
  try {
    const path = '/api/support/bundle' + (win ? `?sinceHours=${encodeURIComponent(win)}` : '');
    const res = await apiFetch(path);
    if (!res.ok) {
      let msg = `HTTP ${res.status}`;
      try { const j = await res.json(); if (j && j.error) msg = j.error; } catch { /* non-json */ }
      throw new Error(msg);
    }
    const blob = await res.blob();
    const cd = res.headers.get('Content-Disposition') || '';
    const m = cd.match(/filename="([^"]+)"/);
    const filename = m ? m[1] : 'dvhub-support.json';
    const objUrl = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = objUrl;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(objUrl);
    if (result) result.textContent = `✓ ${filename} (${Math.round(blob.size / 1024)} KB) heruntergeladen — Passwörter/Tokens entfernt, öffentliche IPs maskiert.`;
  } catch (e) {
    if (result) result.textContent = 'Fehler: ' + (e && e.message ? e.message : String(e));
  } finally {
    if (btn) { btn.disabled = false; btn.textContent = origLabel || 'Support-Bundle erzeugen & herunterladen'; }
  }
}

// --- T-0113 Tier 3: customer-controlled reverse-SSH support tunnel -------------
// Transparency first: the customer sees which key can reach them, the relay
// endpoint, and the live tunnel state. Opening is an explicit, time-bounded,
// killable action — the box is OFF by default and unreachable behind NAT.
let supportTunnelTimer = null;

function fmtTunnelState(st) {
  if (!st) return '—';
  if (st.open) {
    const mins = st.ttlRemainingSec != null ? Math.max(0, Math.round(st.ttlRemainingSec / 60)) : null;
    if (mins == null) return '🟢 OFFEN';
    // Aufgabe 10: vor Ablauf warnen (≤ 5 min Restzeit).
    return st.expiringSoon === true
      ? `⏳ OFFEN — schließt bald automatisch (~${mins} min)`
      : `🟢 OFFEN — schließt in ~${mins} min automatisch`;
  }
  if (!st.provisioned) return '⚪ Nicht freigeschaltet (Support muss die Box erst registrieren)';
  return '🔒 Geschlossen (Support hat keinen Zugang)';
}

// Review 2026-06-10 (B7): one-time CSRF token from the status response — sent
// back automatically on open. The customer never sees or types anything.
let supportTunnelUiToken = null;

async function refreshSupportTunnelStatus() {
  try {
    const res = await apiFetch('/api/support/tunnel/status');
    if (!res.ok) return;
    const st = await res.json();
    supportTunnelUiToken = st.uiToken || null;
    setText('supportTunnelState', fmtTunnelState(st));
    setText('supportTunnelKey', st.localUserEnabled === false
      ? 'Deaktiviert — kein Support-Login (kein Fern-Support möglich)'
      : (st.applianceKeyFingerprint ? `✓ ${st.applianceKeyFingerprint}` : '✓ hinterlegt'));
    setText('supportTunnelApplianceId', st.applianceId || '— (noch nicht generiert)');
    const r = st.relay || {};
    setText('supportTunnelRelay', r.host
      ? `${r.user || 'dvhub-support'}@${r.host}:${r.port || ''}${(r.shellPort ? ` (Ports ${r.shellPort}/${r.webPort})` : ' (Ports nicht zugeteilt)')}`
      : '—');
    renderSupportTunnelActions(st.recentActions);
    const openBtn = document.getElementById('supportTunnelOpenBtn');
    const closeBtn = document.getElementById('supportTunnelCloseBtn');
    if (openBtn) openBtn.disabled = !!st.open || !st.provisioned;
    if (closeBtn) closeBtn.disabled = !st.open;
  } catch { /* status is best-effort */ }
}

// Letzte Aktionen des Fern-Supports (2026-11-04): jede Änderung über den
// Tunnel mit Zeit, Route und geänderten Feldern — nie Werte. Token-,
// Kopplungs- und Sicherheitsänderungen hervorgehoben.
function renderSupportTunnelActions(actions) {
  const list = document.getElementById('supportTunnelActions');
  if (!list) return;
  list.replaceChildren();
  // Token-, Kopplungs- und Sicherheitsänderungen immer, übrige die letzten 20.
  let plainShown = 0;
  const items = (Array.isArray(actions) ? actions : []).filter((a) => a && (a.kind || plainShown++ < 20));
  if (!items.length) {
    const li = document.createElement('li');
    li.className = 'svc-meta';
    li.textContent = 'Noch keine Änderungen über den Fern-Support.';
    list.append(li);
    return;
  }
  for (const a of items) {
    const li = document.createElement('li');
    const d = new Date(a.ts);
    const when = Number.isFinite(d.getTime()) ? d.toLocaleString('de-DE', { dateStyle: 'short', timeStyle: 'short' }) : '';
    const fields = Array.isArray(a.changedPaths) && a.changedPaths.length ? a.changedPaths : (Array.isArray(a.keys) ? a.keys : []);
    const what = fields.length ? ` — ${fields.slice(0, 8).join(', ')}${fields.length > 8 ? ', …' : ''}` : '';
    if (a.kind) {
      const strong = document.createElement('strong');
      strong.textContent = `${a.label || a.kind}: `;
      li.append(strong);
    }
    li.append(document.createTextNode(`${when} ${a.method || ''} ${a.route || ''}${what}`));
    list.append(li);
  }
}

async function openSupportTunnel() {
  const btn = document.getElementById('supportTunnelOpenBtn');
  const result = document.getElementById('supportTunnelResult');
  const ttlMin = Number(document.getElementById('supportTunnelTtl')?.value) || 60;
  if (btn) btn.disabled = true;
  if (result) result.textContent = 'Öffne Support-Tunnel…';
  try {
    const postOpen = () => apiFetch('/api/support/tunnel/open', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ttlMin, uiToken: supportTunnelUiToken }),
    });
    let res = await postOpen();
    let j = await res.json().catch(() => ({}));
    // B7: nonce stale (page sat open > token TTL)? Fetch a fresh status —
    // which re-issues the token — and retry once, invisibly.
    if (res.status === 403 && j.error === 'ui_token_required') {
      await refreshSupportTunnelStatus();
      res = await postOpen();
      j = await res.json().catch(() => ({}));
    }
    if (!res.ok || !j.ok) {
      const detail = j.detail || j.error || `HTTP ${res.status}`;
      if (result) result.textContent = 'Konnte nicht öffnen: ' + detail;
    } else if (result) {
      result.textContent = `✓ Tunnel offen — Support erreicht die Box für ~${ttlMin} min. Du kannst jederzeit schließen.`;
    }
  } catch (e) {
    if (result) result.textContent = 'Fehler: ' + (e && e.message ? e.message : String(e));
  } finally {
    await refreshSupportTunnelStatus();
  }
}

async function closeSupportTunnel() {
  const result = document.getElementById('supportTunnelResult');
  if (result) result.textContent = 'Schließe Tunnel…';
  try {
    const res = await apiFetch('/api/support/tunnel/close', { method: 'POST' });
    const j = await res.json().catch(() => ({}));
    if (result) result.textContent = (res.ok && j.ok)
      ? '🔒 Tunnel geschlossen — Support hat keinen Zugang mehr.'
      : 'Fehler beim Schließen: ' + (j.error || `HTTP ${res.status}`);
  } catch (e) {
    if (result) result.textContent = 'Fehler: ' + (e && e.message ? e.message : String(e));
  } finally {
    await refreshSupportTunnelStatus();
  }
}

// --- T-INSTALLER-PORTAL: Installateurs-Portal-Kachel ---------------------------
// Kunden-Sicht auf die /api/installer/*-Kopplungen: Zugang an/aus, offene
// Kopplungsanfragen (Name + Fingerprint — den 6-stelligen Code nennt der
// Installateur dem Kunden z. B. am Telefon), Bestätigen, Widerrufen.
// Rein DOM-API-Rendering (kein innerHTML — CSP-/XSS-Hausregel).
let installerPortalTimer = null;
// CSRF-Nonce aus GET /api/installer/settings — wird bei koppeln/bestätigen/
// freigeben automatisch mitgeschickt (fremde Webseiten können ihn nicht lesen).
let installerPortalUiToken = null;

async function fetchInstallerUiToken() {
  try {
    const res = await apiFetch('/api/installer/settings');
    if (res.ok) installerPortalUiToken = (await res.json()).uiToken || null;
  } catch { /* best-effort */ }
  return installerPortalUiToken;
}

// POST mit Nonce; ist er abgelaufen (403 ui_token_required), einmal frisch
// holen und wiederholen.
async function installerPortalFetch(path, body) {
  const send = () => apiFetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ ...(body || {}), uiToken: installerPortalUiToken || undefined }),
  });
  if (!installerPortalUiToken) await fetchInstallerUiToken();
  let res = await send();
  if (res.status === 403) {
    const j = await res.clone().json().catch(() => ({}));
    if (j.error === 'ui_token_required') { await fetchInstallerUiToken(); res = await send(); }
  }
  return res;
}

function installerPortalEl(id) { return document.getElementById(id); }

function fmtInstallerRow(i) {
  const fp = (i.fingerprint || '').slice(0, 16).match(/.{2}/g)?.join(':') || '—';
  const seen = i.lastSeenAt ? new Date(i.lastSeenAt).toLocaleString('de-DE') : 'noch nie';
  return { fp, seen };
}

function renderInstallerList(installers) {
  const box = installerPortalEl('installerPortalList');
  if (!box) return;
  box.replaceChildren();
  const pending = installers.filter((i) => i.status === 'pending');
  const active = installers.filter((i) => i.status === 'active');
  const pendingRow = installerPortalEl('installerPortalPendingRow');
  if (pendingRow) pendingRow.hidden = pending.length === 0;
  // Bestaetigungsfelder (Installateur-ID + Code) nur bei offener Direkt-Anfrage zeigen;
  // bei genau einer Anfrage die ID gleich vorbelegen.
  const confirmBox = installerPortalEl('installerPortalConfirmBox');
  if (confirmBox) confirmBox.hidden = pending.length === 0;
  const pairIdEl = installerPortalEl('installerPortalPairId');
  if (pairIdEl && pending.length === 1 && !pairIdEl.value) pairIdEl.value = pending[0].id;
  setText('installerPortalPending', pending.length
    ? `${pending.length} Anfrage${pending.length > 1 ? 'n' : ''} warten auf deine Bestätigung — den Kopplungs-Code nennt dir dein Installateur.`
    : '—');
  const mk = (tag, cls, text) => {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text != null) el.textContent = text;
    return el;
  };
  const section = (title, list, action) => {
    if (!list.length) return;
    box.appendChild(mk('div', 'installer-portal-head', title));
    for (const i of list) {
      const { fp, seen } = fmtInstallerRow(i);
      const row = mk('div', 'installer-portal-row');
      row.appendChild(mk('span', 'installer-portal-name', `${i.name}${i.company ? ' · ' + i.company : ''}`));
      row.appendChild(mk('span', 'installer-portal-meta', `ID ${i.id} · Key ${fp} · zuletzt: ${seen}`));
      if (action) {
        const btn = mk('button', 'btn btn-small ' + (action.danger ? 'btn-danger' : 'btn-primary'), action.label);
        btn.type = 'button';
        btn.addEventListener('click', () => action.onClick(i));
        row.appendChild(btn);
      }
      box.appendChild(row);
    }
  };
  section('Warten auf deine Bestätigung', pending, {
    label: 'Code eingeben',
    onClick: (i) => {
      // Bestätigung braucht den Code — das Eingabefeld unten ist der Weg.
      setText('installerPortalResult', `Bitte den 6-stelligen Code für „${i.name}“ unten eintragen und „Kopplung bestätigen“ drücken.`);
      const idEl = installerPortalEl('installerPortalPairId');
      const codeEl = installerPortalEl('installerPortalPairCode');
      if (idEl) idEl.value = i.id;
      if (codeEl) codeEl.focus();
    },
  });
  section('Aktive Installateure', active, {
    label: 'Widerrufen',
    danger: true,
    onClick: async (i) => {
      if (!window.confirm(`Zugang von „${i.name}“ wirklich widerrufen? Das Portal verliert sofort den Zugriff.`)) return;
      await installerPortalPost('/api/installer/revoke', { installerId: i.id }, `Zugang von „${i.name}“ widerrufen.`);
    },
  });
  if (!installers.length) {
    box.appendChild(mk('div', 'installer-portal-meta', 'Noch kein Installateur gekoppelt. Der Installateur erzeugt im Portal mit der Appliance-ID oben einen Kopplungs-Code — den zusammen mit der Portal-URL oben eintragen und „Kopplung starten“.'));
  }
}

async function refreshInstallerPortal() {
  try {
    const res = await apiFetch('/api/installer/list');
    if (res.ok) {
      const j = await res.json();
      setText('installerPortalApplianceId', j.applianceId || '—');
      renderInstallerList(Array.isArray(j.installers) ? j.installers : []);
    }
  } catch { /* best-effort, wie Support-Tunnel-Status */ }
  try {
    const res = await apiFetch('/api/installer/settings');
    if (res.ok) {
      const j = await res.json();
      installerPortalUiToken = j.uiToken || installerPortalUiToken;
      const set = (id, v) => { const cb = installerPortalEl(id); if (cb) cb.checked = v === true; };
      set('installerPortalEnabled', j.enabled);
      set('installerPortalAllowTunnel', j.allowTunnel);
      set('installerPortalAllowUpdates', j.allowUpdates);
    }
  } catch { /* best-effort */ }
  refreshPortalClientState();
}

// Das Portal erkennt die Box gerade nicht an (z. B. Störung dort). Die Kopplung
// bleibt bestehen, bis das über längere Zeit so ist.
function portalAuthRejectedText(j) {
  const a = j && j.authRejected;
  if (!a) return null;
  const day = (v) => {
    const d = v ? new Date(v) : null;
    return d && !Number.isNaN(d.getTime()) ? d.toLocaleDateString('de-DE', { day: '2-digit', month: '2-digit', year: 'numeric' }) : '';
  };
  const since = day(a.since);
  const ends = day(a.endsAt);
  return `Das Portal erkennt diese Anlage gerade nicht an${since ? ` (seit ${since})` : ''}. DVhub versucht es weiter.`
    + (ends ? ` Bleibt es dabei, endet die Kopplung am ${ends}.` : '')
    + ' Hält es länger als einen Tag an, frag bitte deinen Installateur.';
}

// Portal-Kopplung (Pull/NAT-Modell): Zustand der ausgehenden Verbindung
// zum Online-Portal anzeigen + Formular ein-/ausblenden.
async function refreshPortalClientState() {
  try {
    const res = await apiFetch('/api/installer/client/status');
    if (!res.ok) return;
    const j = await res.json();
    const urlEl = installerPortalEl('installerPortalUrl');
    if (urlEl && !urlEl.value && j.portalUrl) urlEl.value = j.portalUrl;
    const form = installerPortalEl('installerPortalPairForm');
    let text = 'Nicht gekoppelt — Code im Portal erzeugen und hier eintragen.';
    if (j.paired && j.revoked) {
      text = 'Das Portal hat die Kopplung beendet oder abgelehnt — bitte „Portal-Kopplung trennen“ und bei Bedarf neu koppeln.';
      if (form) form.hidden = true;
    } else if (j.paired && j.approved) {
      const seen = j.lastPollAt ? new Date(j.lastPollAt).toLocaleString('de-DE') : '…';
      text = portalAuthRejectedText(j) || (j.lastError
        ? `Gekoppelt, aber letzter Poll fehlgeschlagen: ${j.lastError}`
        : `✓ Verbunden mit dem Portal — letzte Übertragung: ${seen}`);
      if (form) form.hidden = true;
    } else if (j.paired) {
      text = portalAuthRejectedText(j) || 'Anfrage gesendet — warte auf Freigabe im Portal…';
      if (form) form.hidden = true;
    } else if (form) {
      form.hidden = false;
    }
    setText('installerPortalClientState', text);
  } catch { /* best-effort */ }
}

async function startPortalPairing() {
  const urlEl = installerPortalEl('installerPortalUrl');
  const codeEl = installerPortalEl('installerPortalClientCode');
  const result = installerPortalEl('installerPortalResult');
  const portalUrl = String(urlEl?.value || '').trim();
  const pairingCode = String(codeEl?.value || '').trim();
  if (!/^https?:\/\//.test(portalUrl)) {
    setText('installerPortalResult', 'Bitte die Portal-URL mit https:// eintragen.');
    return;
  }
  if (!/^\d{6}$/.test(pairingCode)) {
    setText('installerPortalResult', 'Der Kopplungs-Code sind 6 Ziffern (aus dem Portal).');
    return;
  }
  if (result) result.textContent = 'Kopplung wird zum Portal gesendet…';
  try {
    const allowTunnel = installerPortalEl('installerPortalPairAllowTunnel')?.checked === true;
    const res = await installerPortalFetch('/api/installer/client/pair', { portalUrl, pairingCode, allowTunnel });
    const j = await res.json().catch(() => ({}));
    if (!res.ok || !j.ok) {
      const hints = {
        portal_url_not_allowed: 'Portal-URL nicht erlaubt — https oder http im lokalen Netz.',
        pairing_not_found: 'Code nicht gefunden — im Portal neu erzeugen lassen.',
        pairing_code_mismatch: 'Code stimmt nicht mit der Anfrage im Portal überein.',
        pairing_already_claimed: 'Diese Anlage wurde bereits anderweitig gekoppelt.',
        pairing_declined: 'Die Anfrage wurde im Portal abgelehnt.',
        appliance_id_missing: 'Appliance-ID fehlt auf der Box (Neuinstallation?).',
        pairing_code_expired: 'Code abgelaufen — im Portal neu erzeugen lassen.',
        pairing_locked: 'Zu viele falsche Codes — im Portal einen neuen Code erzeugen lassen.',
      };
      if (result) result.textContent = 'Fehler: ' + (hints[j.error] || j.error || `HTTP ${res.status}`);
      return;
    }
    if (codeEl) codeEl.value = '';
    if (result) result.textContent = j.status === 'approved'
      ? '✓ Gekoppelt und freigegeben — die Anlage meldet sich jetzt regelmäßig beim Portal.'
      : '✓ Anlage hat sich beim Portal gemeldet — der Installateur muss die Anfrage noch freigeben.';
  } catch (e) {
    if (result) result.textContent = 'Fehler: ' + (e && e.message ? e.message : String(e));
  } finally {
    // Volle Aktualisierung: die Kopplung schaltet den Portal-Schalter ggf. ein.
    refreshInstallerPortal();
  }
}

async function installerPortalPost(path, body, okText) {
  const result = installerPortalEl('installerPortalResult');
  if (result) result.textContent = '…';
  try {
    const res = await installerPortalFetch(path, body);
    const j = await res.json().catch(() => ({}));
    if (!res.ok || !j.ok) {
      const hints = {
        ui_token_required: 'Sicherheits-Token abgelaufen — bitte Seite neu laden.',
        pairing_code_invalid: 'Kopplungs-Code stimmt nicht — bitte beim Installateur rückfragen.',
        installer_not_found: 'Installateur-ID unbekannt — nutze die ID aus der Liste oben.',
        installer_not_pending: 'Diese Kopplungsanfrage wurde bereits bestätigt oder widerrufen.',
        installer_portal_disabled: 'Der Portal-Zugang ist deaktiviert — zuerst oben aktivieren.',
        pairing_code_expired: 'Der Kopplungs-Code ist abgelaufen (30 min) — der Installateur muss neu anfragen.',
      };
      if (result) result.textContent = 'Fehler: ' + (hints[j.error] || j.error || `HTTP ${res.status}`);
    } else if (result) {
      result.textContent = '✓ ' + okText;
    }
  } catch (e) {
    if (result) result.textContent = 'Fehler: ' + (e && e.message ? e.message : String(e));
  } finally {
    await refreshInstallerPortal();
  }
}

/** Portal-Kopplung trennen; liefert den Satz für die Seite. „Getrennt“ nur, wenn die Box es bestätigt. */
async function disconnectPortal() {
  try {
    const res = await apiFetch('/api/installer/client/disconnect', { method: 'POST' });
    const body = await res.json().catch(() => ({}));
    if (res.ok && body?.ok === true) return 'Portal-Kopplung getrennt.';
    return `Trennen nicht bestätigt (${body?.detail || body?.error || `HTTP ${res.status}`}): Das Portal hat vielleicht noch Zugriff. Bitte noch einmal versuchen.`;
  } catch (e) {
    return `Trennen nicht bestätigt (${e.name === 'TypeError' ? 'keine Antwort von der DVhub-Box' : e.message}): Das Portal hat vielleicht noch Zugriff. Bitte noch einmal versuchen.`;
  }
}

function wireInstallerPortal() {
  if (!installerPortalEl('installerPortalEnabled')) return;
  installerPortalEl('installerPortalEnabled')?.addEventListener('change', async (e) => {
    await installerPortalPost('/api/installer/settings', { enabled: !!e.target.checked },
      e.target.checked ? 'Portal-Zugang aktiviert.' : 'Portal-Zugang deaktiviert — kein Installateur kommt mehr durch.');
  });
  installerPortalEl('installerPortalAllowTunnel')?.addEventListener('change', async (e) => {
    await installerPortalPost('/api/installer/settings', { allowTunnel: !!e.target.checked },
      e.target.checked ? 'Installateur darf den Support-Tunnel öffnen.' : 'Support-Tunnel durch den Installateur gesperrt.');
  });
  installerPortalEl('installerPortalAllowUpdates')?.addEventListener('change', async (e) => {
    await installerPortalPost('/api/installer/settings', { allowUpdates: !!e.target.checked },
      e.target.checked ? 'Installateur darf Updates einspielen.' : 'Updates durch den Installateur gesperrt.');
  });
  installerPortalEl('installerPortalConfirmBtn')?.addEventListener('click', async () => {
    const installerId = String(installerPortalEl('installerPortalPairId')?.value || '').trim();
    const pairingCode = String(installerPortalEl('installerPortalPairCode')?.value || '').trim();
    if (!installerId || !/^\d{6}$/.test(pairingCode)) {
      setText('installerPortalResult', 'Bitte Installateur-ID und den 6-stelligen Kopplungs-Code ausfüllen.');
      return;
    }
    await installerPortalPost('/api/installer/confirm', { installerId, pairingCode }, 'Kopplung bestätigt — der Installateur hat jetzt Zugriff.');
    const codeEl = installerPortalEl('installerPortalPairCode');
    if (codeEl) codeEl.value = '';
  });
  installerPortalEl('installerPortalRefreshBtn')?.addEventListener('click', () => refreshInstallerPortal());
  installerPortalEl('installerPortalPairBtn')?.addEventListener('click', () => startPortalPairing());
  installerPortalEl('installerPortalDisconnectBtn')?.addEventListener('click', async () => {
    if (!window.confirm('Portal-Kopplung wirklich trennen? Das Portal verliert den Zugriff auf diese Anlage.')) return;
    setText('installerPortalResult', await disconnectPortal());
    refreshPortalClientState();
  });
  refreshInstallerPortal();
  if (installerPortalTimer) clearInterval(installerPortalTimer);
  installerPortalTimer = setInterval(refreshInstallerPortal, 30000);
}

// --- Messwert-Eingang Home Assistant / Loxone -----------------------------------
let inUiToken = null;
let inTimer = null;
const IN_LABELS = {
  grid_total: 'Netz gesamt (Bezug +)', grid_l1: 'Netz L1', grid_l2: 'Netz L2', grid_l3: 'Netz L3',
  pv_total: 'PV gesamt', battery_power: 'Batterie (Laden +)', battery_soc: 'SoC',
  consumption_total: 'Hausverbrauch', consumption_l1: 'Verbrauch L1', consumption_l2: 'Verbrauch L2', consumption_l3: 'Verbrauch L3',
};
async function refreshInputPush() {
  try {
    const res = await apiFetch('/api/input/status');
    if (!res.ok) return;
    const st = await res.json();
    inUiToken = st.uiToken || inUiToken;
    setText('inState', st.active
      ? `✓ aktiv · Topic-Prefix „${st.prefix}/input/…“ · ${st.broker} · Werte gelten ${Math.round((st.staleMaxAgeMs || 0) / 1000)} s`
      : 'Nicht aktiv — Hersteller-Profil „Universal (DVhub-MQTT-Schema: HA/Loxone)“ wählen.');
    const box = document.getElementById('inInputs');
    if (box) {
      box.replaceChildren();
      for (const [key, inp] of Object.entries(st.inputs || {})) {
        const row = document.createElement('div');
        row.className = 'installer-portal-row';
        const name = document.createElement('span');
        name.className = 'installer-portal-name';
        name.textContent = IN_LABELS[key] || key;
        const meta = document.createElement('span');
        meta.className = 'installer-portal-meta';
        meta.textContent = `${inp.topic} · ${inp.value == null ? 'noch kein Wert' : `${inp.value} (vor ${Math.round(inp.ageMs / 1000)} s${inp.fresh ? '' : ', VERALTET'})`}`;
        row.append(name, meta);
        box.appendChild(row);
      }
    }
    setText('inPushUrl', `${location.origin}/api/input/push?grid_w=<v>&pv_w=<v>&battery_w=<v>&soc_pct=<v>&load_w=<v>`);
    setText('inPushHeader', st.pushHeader || 'X-DVhub-Push-Key');
    setText('inKeyState', st.pushKeySet ? 'Push-Schlüssel ist gesetzt (aus Sicherheitsgründen nicht erneut anzeigbar).' : 'Noch kein Push-Schlüssel — Loxone-Push ist gesperrt.');
  } catch { /* best effort */ }
}
function wireInputPush() {
  if (!document.getElementById('inState')) return;
  document.getElementById('inKeyBtn')?.addEventListener('click', async () => {
    if (!window.confirm('Neuen Push-Schlüssel erzeugen? Ein vorhandener Schlüssel wird ungültig — Loxone muss den neuen bekommen.')) return;
    const send = () => apiFetch('/api/input/push-key', {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ uiToken: inUiToken || undefined }),
    });
    let res = await send();
    if (res.status === 403) { await refreshInputPush(); res = await send(); }
    const j = await res.json().catch(() => ({}));
    setText('inResult', j.ok ? `Neuer Schlüssel (nur jetzt sichtbar, bitte in Loxone eintragen): ${j.key}` : `Fehler: ${j.error || res.status}`);
    refreshInputPush();
  });
  refreshInputPush();
  if (inTimer) clearInterval(inTimer);
  inTimer = setInterval(refreshInputPush, 15000);
}

// --- Datenspende (COMSYS, RWTH Aachen) -----------------------------------------
// Opt-in-Kachel: Konto verknüpfen (mit Einwilligung), Quellen wählen, Status +
// Vorschau der gerade gespendeten Werte. Rein DOM-API (kein innerHTML).
let dsUiToken = null;
let dsTimer = null;
const DS_SOURCE_LABELS = {
  grid: 'Netzanschluss', gridVoltage: 'Netzspannung (L1–L3)', pv: 'PV-Erzeugung', load: 'Hausverbrauch', battery: 'Batterie',
  devices: 'Geräte (Shelly/MQTT)', mqttTiles: 'MQTT-Kacheln (W)', wallbox: 'Wallbox (evcc)',
};
// Quellen mit eigener Zustimmung (Fable R3, P2-3): ab Werk aus, das Kästchen
// fragt beim Einschalten ausdrücklich nach. Gleiche Liste wie der Server
// (services/datenspende CONSENT_SOURCE_GROUPS).
const DS_CONSENT_SOURCES = {
  gridVoltage: {
    hint: '(nur mit deiner Zustimmung, ab Werk aus)',
    question: 'Netzspannung mitspenden?\n\nDann sendet DVhub zusätzlich zu den Leistungswerten die am Netzzähler gemessene Spannung je Phase (L1–L3, in Volt) an das Forschungsprojekt der RWTH Aachen — dafür legt es dort drei weitere Zähler „Netzspannung L1/L2/L3“ an. Die Spannung zeigt, wie stark dein Ortsnetz belastet ist. Du kannst das jederzeit wieder abwählen.',
  },
};
const dsEl = (id) => document.getElementById(id);

async function dsPost(path, body) {
  const send = () => apiFetch(path, {
    method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ ...(body || {}), uiToken: dsUiToken || undefined }),
  });
  let res = await send();
  if (res.status === 403) {
    const j = await res.clone().json().catch(() => ({}));
    if (j.error === 'ui_token_required') { await refreshDatenspende(); res = await send(); }
  }
  const j = await res.json().catch(() => ({}));
  return { ok: res.ok && j.ok, status: res.status, j };
}

function dsFmtTime(iso) { return iso ? new Date(iso).toLocaleString('de-DE') : '—'; }

function renderDatenspende(st) {
  const linked = !!st.linked;
  dsEl('dsLinkForm').hidden = linked;
  dsEl('dsLinked').hidden = !linked;
  let text = 'Nicht verbunden — Teilnahme ist freiwillig.';
  if (linked) {
    text = `${st.enabled ? '✓ Spende aktiv' : 'Spende pausiert'} · Konto „${st.username || '?'}“ · `
      + `${Number(st.donated || 0).toLocaleString('de-DE')} Werte gespendet · letzte Übertragung: ${dsFmtTime(st.lastFlushAt)}`
      + (st.queued ? ` · ${st.queued} in der Warteschlange` : '')
      + (st.lastError ? ` · letzter Fehler: ${st.lastError}` : '');
  }
  setText('dsState', text);
  const bf = st.backfill;
  const bfLabels = { running: 'läuft', done: 'fertig', stopped: 'angehalten', error: 'angehalten (Fehler)' };
  setText('dsBackfillState', !bf ? 'Noch nicht gestartet.'
    : `${bfLabels[bf.status] || bf.status} · ${Number(bf.sent || 0).toLocaleString('de-DE')} Werte · Stand: ${bf.cursor ? new Date(bf.cursor).toLocaleDateString('de-DE') : '—'} von ${bf.firstData ? new Date(bf.firstData).toLocaleDateString('de-DE') : '—'} bis ${bf.until ? new Date(bf.until).toLocaleDateString('de-DE') : '—'}${bf.error ? ` · ${bf.error}` : ''}`);
  const bfStart = dsEl('dsBackfillStartBtn');
  const bfStop = dsEl('dsBackfillStopBtn');
  if (bfStart) bfStart.hidden = bf?.status === 'running' || bf?.status === 'done';
  if (bfStop) bfStop.hidden = bf?.status !== 'running';
  const en = dsEl('dsEnabled');
  if (en) en.checked = st.enabled === true;
  const src = dsEl('dsSources');
  if (src) {
    src.replaceChildren();
    for (const [key, label] of Object.entries(DS_SOURCE_LABELS)) {
      const lab = document.createElement('label');
      const cb = document.createElement('input');
      cb.type = 'checkbox';
      cb.checked = st.sources?.[key] === true;
      const consent = DS_CONSENT_SOURCES[key];
      cb.addEventListener('change', async () => {
        if (consent && cb.checked && !(await window.dvConfirm(consent.question, { title: 'Zustimmung', okLabel: 'Ja, mitspenden', variant: 'primary' }))) {
          cb.checked = false;
          return;
        }
        const r = await dsPost('/api/datenspende/settings', { sources: { [key]: cb.checked } });
        setText('dsResult', r.ok ? `✓ ${label} ${cb.checked ? 'wird gespendet' : 'wird nicht mehr gespendet'}.` : `Fehler: ${r.j.error || r.status}`);
        refreshDatenspende();
      });
      lab.append(cb, ` ${label} `);
      if (consent) {
        const hint = document.createElement('small');
        hint.className = 'config-row-stack-small';
        hint.textContent = consent.hint;
        lab.append(hint, ' ');
      }
      src.appendChild(lab);
    }
  }
  const pv = dsEl('dsPreview');
  if (pv) {
    pv.replaceChildren();
    for (const p of st.preview || []) {
      const row = document.createElement('div');
      row.className = 'installer-portal-row';
      const name = document.createElement('span');
      name.className = 'installer-portal-name';
      name.textContent = p.name;
      const val = document.createElement('span');
      val.className = 'installer-portal-meta';
      val.textContent = p.voltage != null
        ? `${Number(p.voltage).toLocaleString('de-DE', { minimumFractionDigits: 1, maximumFractionDigits: 1 })} V`
        : `${Math.round(p.power)} W${p.energy != null ? ` · ${p.energy} kWh` : ''}`;
      row.append(name, val);
      pv.appendChild(row);
    }
    if (!(st.preview || []).length) {
      const empty = document.createElement('div');
      empty.className = 'installer-portal-meta';
      empty.textContent = 'Keine Werte verfügbar.';
      pv.appendChild(empty);
    }
  }
}

// ── Ortsnetz-Auslastung (ortsnetz-auslastung.de) ─────────────────────────────
let onUiToken = null;
const onEl = (id) => document.getElementById(id);
const ON_SKIP = {
  disabled: 'aus',
  source_unsupported: 'Messquelle liefert keine Netzspannung',
  voltage_unavailable: 'Keine Spannungswerte — die Messquelle liefert keine Netzspannung',
  voltage_stale: 'Spannungswerte veraltet (älter als 2 Minuten) — nicht gesendet',
  location_missing: 'Standort fehlt — Breiten-/Längengrad eintragen',
  voltage_missing: 'Netzzähler liefert keine Spannungen',
  voltage_out_of_range: 'Spannung außerhalb 150–300 V — nicht gesendet',
};
const ON_ERRORS = {
  standort_gesperrt: 'Standort vom Projekt gesperrt',
  grid_meter_not_found: 'Netzzähler am Victron GX nicht gefunden (keine Unit mit Netzspannung)',
};
const ON_LIGHT = { green: '🟢 normal', yellow: '🟡 Warnung', red: '🔴 kritisch' };
const ON_STORAGE = { none: 'keine Aktion', charge: 'Speicher laden (Überspannung)', discharge: 'Speicher entladen (Unterspannung)' };
const onNum = (v, d) => (v == null ? '–' : Number(v).toLocaleString('de-DE', { minimumFractionDigits: d, maximumFractionDigits: d }));

async function onPost(path, body) {
  const send = () => apiFetch(path, {
    method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ ...(body || {}), uiToken: onUiToken || undefined }),
  });
  let res = await send();
  if (res.status === 403) { await refreshOrtsnetz(); res = await send(); }
  const j = await res.json().catch(() => ({}));
  return { ok: res.ok && j.ok, status: res.status, j };
}

function renderOrtsnetz(st) {
  let state;
  if (!st.enabled) state = 'aus';
  else if (st.lastError) state = ON_ERRORS[st.lastError] ? `⚠ ${ON_ERRORS[st.lastError]}` : `⚠ Fehler: ${st.lastError}`;
  else if (st.lastSkip) state = `⚠ ${ON_SKIP[st.lastSkip] || st.lastSkip}`;
  else if (st.lastSentAt) state = `aktiv — zuletzt gesendet ${new Date(st.lastSentAt).toLocaleString('de-DE')} (${st.sentCount} seit Start)`;
  else state = 'aktiv — erste Messung folgt in Kürze';
  onEl('onState').textContent = state;
  onEl('onEnabled').checked = !!st.enabled;
  onEl('onForecast').checked = st.sendPvForecast !== false;
  const loc = st.location;
  const own = loc && loc.source === 'ortsnetz';
  if (document.activeElement !== onEl('onLat')) onEl('onLat').value = own ? String(loc.latitude) : '';
  if (document.activeElement !== onEl('onLon')) onEl('onLon').value = own ? String(loc.longitude) : '';
  onEl('onLat').placeholder = loc && !own ? `Prognose-Standort: ${loc.latitude}` : 'Breitengrad';
  onEl('onLon').placeholder = loc && !own ? `Prognose-Standort: ${loc.longitude}` : 'Längengrad';
  const m = st.lastMeasurement;
  onEl('onMeasure').textContent = m
    ? `L1 ${onNum(m.l1, 1)} V · L2 ${onNum(m.l2, 1)} V · L3 ${onNum(m.l3, 1)} V · ${onNum(m.frequencyHz, 2)} Hz`
    : '—';
  const r = st.lastResponse;
  onEl('onResponse').textContent = r && r.status
    ? `${ON_LIGHT[r.status.overall] || r.status.overall} (L1 ${ON_LIGHT[r.status.l1] || r.status.l1 || '–'}, L2 ${ON_LIGHT[r.status.l2] || r.status.l2 || '–'}, L3 ${ON_LIGHT[r.status.l3] || r.status.l3 || '–'}) · Empfehlung: ${ON_STORAGE[r.storageRecommendation] || r.storageRecommendation || '–'}`
    : '—';
}

async function refreshOrtsnetz() {
  try {
    const res = await apiFetch('/api/ortsnetz/status');
    if (!res.ok) return;
    const st = await res.json();
    onUiToken = st.uiToken || onUiToken;
    renderOrtsnetz(st);
  } catch { /* best effort */ }
}

function wireOrtsnetz() {
  if (!onEl('onState')) return;
  const msg = (t) => { onEl('onResult').textContent = t; };
  onEl('onSaveBtn').addEventListener('click', async () => {
    const r = await onPost('/api/ortsnetz/settings', {
      enabled: onEl('onEnabled').checked,
      sendPvForecast: onEl('onForecast').checked,
      latitude: onEl('onLat').value.trim() || null,
      longitude: onEl('onLon').value.trim() || null,
    });
    if (!r.ok) { msg(`Speichern fehlgeschlagen: ${r.j.error || r.status}`); return; }
    msg(r.j.enabled ? 'Gespeichert — die erste Messung wird gleich gesendet.' : 'Gespeichert — es wird nichts gesendet.');
    renderOrtsnetz(r.j);
    setTimeout(refreshOrtsnetz, 5000);
  });
  onEl('onSendBtn').addEventListener('click', async () => {
    msg('Sende …');
    const r = await onPost('/api/ortsnetz/send-now', {});
    if (!r.ok) { msg(`Fehler: ${r.j.error || r.status}`); return; }
    msg(r.j.result?.ok ? 'Gesendet.' : `Nicht gesendet: ${ON_SKIP[r.j.result?.skipped] || r.j.result?.skipped || r.j.lastError || 'unbekannt'}`);
    renderOrtsnetz(r.j);
  });
  refreshOrtsnetz();
  setInterval(refreshOrtsnetz, 60_000);
}

async function refreshDatenspende() {
  try {
    const res = await apiFetch('/api/datenspende/status');
    if (!res.ok) return;
    const st = await res.json();
    dsUiToken = st.uiToken || dsUiToken;
    renderDatenspende(st);
  } catch { /* best effort */ }
}

// GH #31: Fehlermeldung der Einrichtung — Schritt, fester Hinweis (falls es
// einen gibt) und die Details vom Server bzw. der Verbindungsgrund.
function datenspendeFailureText(r, hints) {
  const j = r && r.j ? r.j : {};
  const where = j.stepLabel ? ` (Schritt „${j.stepLabel}“)` : '';
  const hint = hints[j.error] || '';
  const detail = j.detail ? String(j.detail) : '';
  const body = hint && detail ? `${hint} (${detail})` : (hint || detail || j.error || `HTTP ${r && r.status}`);
  // Der Haushalt war schon angelegt, als Client/Schlüssel scheiterte.
  const leftover = j.step === 'clients' || j.step === 'api-key'
    ? ' Dabei kann im Konto ein leerer Haushalt zurückgeblieben sein — den kannst du im Datenportal (datenspende.comsys.rwth-aachen.de/portal) löschen.'
    : '';
  return `Fehler${where}: ${body}${leftover}`;
}

function wireDatenspende() {
  if (!dsEl('dsState')) return;
  dsEl('dsLinkBtn')?.addEventListener('click', async () => {
    if (!dsEl('dsConsent').checked) {
      setText('dsResult', 'Bitte zuerst die Einwilligung bestätigen — ohne sie findet keine Spende statt.');
      return;
    }
    const mode = dsEl('dsMode').value;
    const username = dsEl('dsUsername').value.trim();
    const password = dsEl('dsPassword').value;
    const apiKey = dsEl('dsApiKey').value.trim();
    if (mode === 'apikey' ? !apiKey : (!username || !password)) {
      setText('dsResult', mode === 'apikey' ? 'Schlüssel aus dem Datenportal eintragen.' : 'Benutzername und Passwort eintragen.');
      return;
    }
    setText('dsResult', 'Verbinde mit dem Projekt…');
    const inhabitants = Number(dsEl('dsInhabitants').value);
    const r = mode === 'apikey'
      ? await dsPost('/api/datenspende/link', { mode, apiKey, consent: true })
      : await dsPost('/api/datenspende/link', {
      mode: dsEl('dsMode').value, username, password,
      email: dsEl('dsEmail').value.trim() || undefined,
      secret: dsEl('dsSecret').value.trim() || undefined,
      consent: true,
      household: {
        name: dsEl('dsHouseName').value.trim() || undefined,
        numberInhabitants: Number.isInteger(inhabitants) && inhabitants > 0 ? inhabitants : undefined,
        zip: dsEl('dsZip').value.trim() || undefined,
        country: dsEl('dsCountry').value.trim() || undefined,
      },
    });
    dsEl('dsPassword').value = '';
    dsEl('dsApiKey').value = '';
    const hints = {
      taken_username: 'Benutzername ist beim Projekt schon vergeben — „Vorhandenes Konto verwenden“ wählen oder anderen Namen nehmen.',
      invalid_credentials: 'Benutzername oder Passwort falsch.',
      password_too_short: 'Passwort zu kurz.',
      invalid_secret: 'Anmelde-Schlüssel ungültig.',
      taken_email: 'Diese E-Mail-Adresse gehört schon zu einem Konto beim Projekt — je E-Mail gibt es nur ein Konto. „Vorhandenes Konto verwenden“ wählen (weitere Anlagen gehören in dasselbe Konto) oder das Feld E-Mail leer lassen.',
      invalid_api_key: 'Schlüssel unvollständig oder mit Leerzeichen kopiert — im Datenportal erneut kopieren.',
      unauthorized: 'Schlüssel wird vom Projekt nicht angenommen — im Datenportal einen neuen Schlüssel erzeugen.',
      connection_error: 'Projekt-Server nicht erreichbar — Internetverbindung prüfen.',
    };
    setText('dsResult', r.ok ? '✓ Verbunden — die Spende läuft. Danke!' : datenspendeFailureText(r, hints));
    refreshDatenspende();
  });
  dsEl('dsEnabled')?.addEventListener('change', async (e) => {
    const r = await dsPost('/api/datenspende/settings', { enabled: !!e.target.checked });
    setText('dsResult', r.ok ? (e.target.checked ? '✓ Spende wieder aktiv.' : 'Spende pausiert — es wird nichts mehr gesendet.') : `Fehler: ${r.j.error || r.status}`);
    refreshDatenspende();
  });
  dsEl('dsUnlinkBtn')?.addEventListener('click', async () => {
    if (!window.confirm('Verbindung zum Datenspende-Projekt trennen? DVhub vergisst den Zugang und sendet nichts mehr. Bereits gespendete Daten kannst du beim Projekt löschen lassen.')) return;
    const r = await dsPost('/api/datenspende/unlink', {});
    setText('dsResult', r.ok ? 'Verbindung getrennt.' : `Fehler: ${r.j.error || r.status}`);
    refreshDatenspende();
  });
  dsEl('dsRefreshBtn')?.addEventListener('click', () => refreshDatenspende());
  // API-Key-Modus: nur das Key-Feld zeigen, Konto-/Haushaltsfelder ausblenden.
  const syncMode = () => {
    const mode = dsEl('dsMode').value;
    const apikey = mode === 'apikey';
    for (const id of ['dsUsername', 'dsPassword', 'dsPasswordHelp', 'dsMultiHelp']) dsEl(id).hidden = apikey;
    // E-Mail nur beim Anlegen eines Kontos (sign-up), wie der Anmelde-Schlüssel.
    for (const id of ['dsEmail', 'dsEmailHelp']) dsEl(id).hidden = mode !== 'signup';
    // Anmelde-Schlüssel gilt nur beim Anlegen eines Kontos (COMSYS sign-up).
    for (const id of ['dsSecret', 'dsSecretHelp']) { const f = dsEl(id); if (f) f.hidden = mode !== 'signup'; }
    dsEl('dsApiKey').hidden = !apikey;
    dsEl('dsApiKeyHelp').hidden = !apikey;
    // Portal-Schlüssel: Haushalt ist im Datenportal angelegt.
    dsEl('dsHouseholdRow').hidden = apikey;
  };
  dsEl('dsMode')?.addEventListener('change', syncMode);
  syncMode();
  dsEl('dsBackfillStartBtn')?.addEventListener('click', async () => {
    if (!window.confirm('Alle in DVhub gespeicherten älteren Messwerte an das Datenspende-Projekt nachsenden? Das läuft schonend im Hintergrund und kann einige Stunden dauern.')) return;
    const r = await dsPost('/api/datenspende/backfill', { action: 'start' });
    setText('dsResult', r.ok ? '✓ Nachversand gestartet.' : `Fehler: ${r.j.detail || r.j.error || r.status}`);
    refreshDatenspende();
  });
  dsEl('dsBackfillStopBtn')?.addEventListener('click', async () => {
    const r = await dsPost('/api/datenspende/backfill', { action: 'stop' });
    setText('dsResult', r.ok ? 'Nachversand angehalten — „nachsenden“ macht am Stand weiter.' : `Fehler: ${r.j.error || r.status}`);
    refreshDatenspende();
  });
  refreshDatenspende();
  if (dsTimer) clearInterval(dsTimer);
  dsTimer = setInterval(refreshDatenspende, 30000);
}

function initToolsPage() {
  const bootstrapPlan = buildMaintenanceBootstrapPlan();
  document.getElementById('startScan')?.addEventListener('click', () => {
    startScan().catch((error) => setText('scanMeta', `Scan fehlgeschlagen: ${error.message}`));
  });
  document.getElementById('loadSchedule')?.addEventListener('click', () => {
    loadSchedule().catch((error) => setText('scheduleMeta', `Laden fehlgeschlagen: ${error.message}`));
  });
  document.getElementById('saveSchedule')?.addEventListener('click', () => {
    saveSchedule().catch((error) => setText('scheduleMeta', `Speichern fehlgeschlagen: ${error.message}`));
  });
  document.getElementById('refreshHealthBtn')?.addEventListener('click', () => {
    loadHealth().catch((error) => setBanner('healthBanner', `Health-Status konnte nicht geladen werden: ${error.message}`, 'error'));
  });
  document.getElementById('restartServiceBtn')?.addEventListener('click', () => {
    restartService().catch((error) => setBanner('healthBanner', `Restart fehlgeschlagen: ${error.message}`, 'error'));
  });
  document.getElementById('rotateTokenBtn')?.addEventListener('click', () => {
    rotateApiToken().catch((error) => setBanner('tokenBanner', `Fehler: ${error.message}`, 'error'));
  });
  document.getElementById('revokeTokenBtn')?.addEventListener('click', () => {
    revokeApiToken().catch((error) => setBanner('tokenBanner', `Fehler: ${error.message}`, 'error'));
  });
  document.getElementById('toggleTokenBtn')?.addEventListener('click', toggleAccessTokenReveal);
  document.getElementById('copyTokenBtn')?.addEventListener('click', () => {
    copyAccessToken().catch((error) => setBanner('tokenBanner', `Fehler: ${error.message}`, 'error'));
  });
  loadAccessToken();
  document.getElementById('checkUpdateBtn')?.addEventListener('click', () => checkForUpdate());
  document.getElementById('applyUpdateBtn')?.addEventListener('click', () => applyUpdate());
  document.getElementById('rollbackUpdateBtn')?.addEventListener('click', () => rollbackUpdate());
  document.getElementById('updateChannel')?.addEventListener('change', (e) => switchUpdateChannel(e.target.value));
  // Sync channel dropdown with server config on page load
  apiFetch('/api/config').then(r => r.json()).then(data => {
    const ch = data?.effectiveConfig?.updateChannel || 'stable';
    const sel = document.getElementById('updateChannel');
    if (sel) sel.value = ch;
    updatePinRefVisibility(ch);
  }).catch(() => {});
  document.getElementById('loadDvLog')?.addEventListener('click', () => loadDvSignalLog());
  document.getElementById('refreshDvLog')?.addEventListener('click', () => loadDvSignalLog());
  document.getElementById('dvLogFilter')?.addEventListener('change', () => renderDvSignalLog());
  document.getElementById('dvLogSource')?.addEventListener('change', () => loadDvSignalLog());

  // T-0113 Tier 1: support bundle download
  document.getElementById('supportBundleBtn')?.addEventListener('click', () => downloadSupportBundle());

  // T-0113 Tier 3 support tunnel — only wire + poll when the panel is present.
  if (document.getElementById('supportTunnelOpenBtn')) {
    document.getElementById('supportTunnelOpenBtn')?.addEventListener('click', () => openSupportTunnel());
    document.getElementById('supportTunnelCloseBtn')?.addEventListener('click', () => closeSupportTunnel());
    refreshSupportTunnelStatus();
    if (supportTunnelTimer) clearInterval(supportTunnelTimer);
    supportTunnelTimer = setInterval(refreshSupportTunnelStatus, 15000);
  }

  // T-INSTALLER-PORTAL — Kachel nur verdrahten, wenn sie im DOM liegt.
  wireInstallerPortal();
  // Datenspende-Kachel (COMSYS, RWTH Aachen).
  wireDatenspende();
  wireOrtsnetz();
  // Messwert-Eingang HA/Loxone.
  wireInputPush();

  // VPN tools
  document.getElementById('vpnToolStart')?.addEventListener('click', () => vpnAction('start'));
  document.getElementById('vpnToolStop')?.addEventListener('click', () => vpnAction('stop'));
  document.getElementById('vpnToolRestart')?.addEventListener('click', () => vpnAction('restart'));
  document.getElementById('loadVpnLog')?.addEventListener('click', () => loadVpnLog());
  document.getElementById('refreshVpnLog')?.addEventListener('click', () => loadVpnLog());
  document.getElementById('vpnLogFilter')?.addEventListener('change', () => renderVpnLog());
  loadVpnStatus();
  // checkSystemUpdatesBtn/applySystemUpdatesBtn/loadSystemInfo() are wired by
  // settings.js (see the note near the removed System-Updates block above) —
  // wiring them here too fired every handler twice per click.
  // Config export/import buttons are owned by settings.js (which can re-hydrate
  // the form + surface the restart button). Previously BOTH scripts wired them
  // here AND in settings.js → double download on export, double POST + a weak
  // "Config importiert" banner with no re-render on import. Wiring removed.
  document.getElementById('refreshHistoryBtn')?.addEventListener('click', () => {
    loadHistoryImportStatus().catch((error) => {
      currentHistoryImportResult = { ok: false, error: error.message };
      renderHistoryImportState();
    });
  });
  document.getElementById('historyImportStart')?.addEventListener('change', () => {
    syncHistoryImportFormState();
    renderHistoryImportState();
  });
  document.getElementById('historyImportEnd')?.addEventListener('change', () => {
    syncHistoryImportFormState();
    renderHistoryImportState();
  });
  document.getElementById('historyFullBackfillAck')?.addEventListener('change', (event) => {
    historyFullBackfillAcknowledged = event.target.checked === true;
    renderHistoryImportState();
  });
  document.getElementById('historyFullBackfillExtendedLookback')?.addEventListener('change', (event) => {
    historyFullBackfillExtendedLookbackEnabled = event.target.checked === true;
    if (historyFullBackfillExtendedLookbackEnabled && !historyFullBackfillLookbackDays) {
      historyFullBackfillLookbackDays = String(HISTORY_FULL_BACKFILL_EXTENDED_LOOKBACK_DEFAULT_DAYS);
    }
    renderHistoryImportState();
  });
  document.getElementById('historyFullBackfillLookbackDays')?.addEventListener('change', (event) => {
    historyFullBackfillLookbackDays = String(
      normalizeHistoryFullBackfillLookbackDays(
        event.target.value,
        HISTORY_FULL_BACKFILL_EXTENDED_LOOKBACK_DEFAULT_DAYS
      )
    );
    renderHistoryImportState();
  });
  document.getElementById('historyImportBtn')?.addEventListener('click', () => {
    triggerHistoryImport().catch((error) => {
      currentHistoryImportResult = { ok: false, error: error.message };
      historyImportBusy = false;
      renderHistoryImportState();
    });
  });
  document.getElementById('historyBackfillBtn')?.addEventListener('click', () => {
    triggerHistoryBackfill('gap').catch((error) => {
      currentHistoryImportResult = { ok: false, error: error.message };
      historyImportBusy = false;
      renderHistoryImportState();
    });
  });
  document.getElementById('historyFullBackfillBtn')?.addEventListener('click', () => {
    triggerHistoryBackfill('full').catch((error) => {
      currentHistoryImportResult = { ok: false, error: error.message };
      historyImportBusy = false;
      renderHistoryImportState();
    });
  });

  window.addEventListener('dvhub:unauthorized', () => {
    setText('scanMeta', common.ACCESS_DENIED);
    setText('scheduleMeta', common.ACCESS_DENIED);
    setBanner('healthBanner', common.ACCESS_DENIED, 'error');
    setBanner('importBanner', common.ACCESS_DENIED, 'error');
    setBanner('historyBanner', common.ACCESS_DENIED, 'error');
  });

  syncHistoryImportFormState();
  if (bootstrapPlan.loadSchedule) {
    loadSchedule().catch((error) => setText('scheduleMeta', `Laden fehlgeschlagen: ${error.message}`));
  }
  if (bootstrapPlan.refreshScan) {
    refreshScan().catch((error) => setText('scanMeta', `Scan fehlgeschlagen: ${error.message}`));
  }
  if (bootstrapPlan.loadHealth) {
    loadHealth().catch((error) => setBanner('healthBanner', `Health-Status konnte nicht geladen werden: ${error.message}`, 'error'));
  }
  // Auto-check for updates: only when System tab is visible (tools page or settings #system)
  // In den Einstellungen liegt die Karte in einem Reiter, der beim Öffnen
  // verborgen ist — die Prüfung startet deshalb, sobald die Karte sichtbar wird
  // (Issue #19: vorher blieb dort „Version wird geprüft..." stehen).
  const updateBannerEl = document.getElementById('updateBanner');
  if (document.getElementById('checkUpdateBtn') && updateBannerEl) {
    if (typeof IntersectionObserver === 'function') {
      const seen = new IntersectionObserver((entries) => {
        if (!entries.some((entry) => entry.isIntersecting)) return;
        seen.disconnect();
        autoCheckForUpdate();
        renderAppRuntimeLine();
      });
      seen.observe(updateBannerEl);
    } else {
      autoCheckForUpdate();
      renderAppRuntimeLine();
    }
  }
  if (bootstrapPlan.loadHistoryImportStatus) {
    loadHistoryImportStatus().catch((error) => {
      currentHistoryImportResult = { ok: false, error: error.message };
      renderHistoryImportState();
    });
  }
  if (bootstrapPlan.scanRefreshMs > 0) {
    window.setInterval(() => {
      refreshScan().catch((error) => setText('scanMeta', `Scan fehlgeschlagen: ${error.message}`));
    }, bootstrapPlan.scanRefreshMs);
  }
}

if (typeof document !== 'undefined') {
  initToolsPage();
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubToolsHistory = {
    releaseJobVerdict,
    buildMaintenanceBootstrapPlan,
    buildHistoryImportRequest,
    buildHistoryGapBackfillRequest,
    buildHistoryFullBackfillRequest,
    normalizeHistoryFullBackfillLookbackDays,
    buildHistoryImportActionState,
    buildHistoryBackfillActionState,
    buildHistoryFullBackfillActionState,
    formatHistoryImportResult,
    buildScheduleJsonSavePayload
  };
  globalThis.DVhubToolsUpdate = { channelRejectNotice };
}
})();
