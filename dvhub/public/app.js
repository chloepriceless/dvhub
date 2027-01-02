const { apiFetch, safeRender } = window.DVhubCommon || {};

// Plan 08-07 Task 3: per-widget error boundary. A throw inside one wrapped
// widget's refresh path is caught here, logged to the server via /api/log,
// and visualised by adding a `.widget-error` class to any matching DOM
// element marked with data-widget="<name>". Other widgets keep refreshing.
function withWidgetBoundary(widgetName, fn) {
  return async function widgetBoundaryWrapped(...args) {
    try {
      return await fn(...args);
    } catch (err) {
      console.error(`[widget:${widgetName}]`, err);
      const el = document.querySelector(`[data-widget="${widgetName}"]`);
      if (el) {
        el.classList.add('widget-error');
        el.setAttribute('title', `Widget-Fehler: ${err && err.message ? err.message : String(err)}`);
      }
      try {
        if (typeof apiFetch === 'function') {
          await apiFetch('/api/log', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({
              level: 'error',
              source: 'widget',
              widget: widgetName,
              message: err && err.message ? err.message : String(err),
              stack: err && err.stack ? String(err.stack).slice(0, 4000) : null,
              page: window.location.pathname
            }),
            keepalive: true
          });
        }
      } catch { /* never loop on log post failure */ }
    }
  };
}
const SMALL_MARKET_AUTOMATION_SOURCE = 'small_market_automation';
const SMALL_MARKET_AUTOMATION_LABEL = 'kleine Börsenautomatik';
const SMA_ID_PREFIX = 'sma-';
const FORECAST_OPTIMIZER_SOURCE = 'forecast_optimizer';
const FORECAST_OPTIMIZER_LABEL = 'Optimizer';
const OPT_ID_PREFIX = 'opt-';
function isSmallMarketAutomationRule(rule) {
  if (!rule || typeof rule !== 'object') return false;
  return rule.source === SMALL_MARKET_AUTOMATION_SOURCE
    || (typeof rule.id === 'string' && rule.id.startsWith(SMA_ID_PREFIX));
}
// Optimizer/EOS rules — same detection the rule-table badge uses (source
// 'forecast_optimizer' or id prefix 'opt-'). These carry an exact slotTs so
// the Börsenchart can highlight the precise 15-min slot in the Optimizer tone.
function isOptimizerRule(rule) {
  if (!rule || typeof rule !== 'object') return false;
  return rule.source === FORECAST_OPTIMIZER_SOURCE
    || (typeof rule.id === 'string' && rule.id.startsWith(OPT_ID_PREFIX));
}
// M18 (2026-11-16): EOS/Optimizer rules run a full hour (slotTs … slotEndTs =
// 4×15-min), yet the Börsenchart used to highlight only the single slotTs slot
// → a thin stripe at the start of each hour instead of a band over the whole
// rule. Collect EVERY chart slot whose timestamp falls in [slotTs, slotEndTs).
// Range-check against the ACTUAL chart slot timestamps (robust against the slot
// raster) rather than enumerating a fixed 15-min step. The start slot is always
// marked, so a rule without slotEndTs (old/incomplete) keeps its single slot —
// no regress. Only Optimizer rules qualify (isOptimizerRule); automation/user
// slots are collected separately.
function collectOptimizerSlotTimestamps(rules, slotTimestamps = []) {
  const slots = (Array.isArray(slotTimestamps) ? slotTimestamps : [])
    .map(Number)
    .filter(Number.isFinite);
  const out = new Set();
  for (const rule of (Array.isArray(rules) ? rules : [])) {
    if (!isOptimizerRule(rule)) continue;
    const slotTs = Number(rule?.slotTs);
    if (!Number.isFinite(slotTs)) continue;
    out.add(slotTs); // always mark the start slot (no regress for old rules)
    const slotEndTs = Number(rule?.slotEndTs);
    if (Number.isFinite(slotEndTs) && slotEndTs > slotTs) {
      for (const ts of slots) {
        if (ts >= slotTs && ts < slotEndTs) out.add(ts);
      }
    }
  }
  return [...out];
}

function fmtTs(ts) { return ts ? new Date(ts).toLocaleString('de-DE') : '-'; }
// Heute nur die Uhrzeit, sonst Tag + Uhrzeit — spart in den schmalen Karten den Umbruch.
function fmtTsShort(ts) {
  if (!ts) return '-';
  const d = new Date(ts);
  if (d.toDateString() === new Date().toDateString()) return d.toLocaleTimeString('de-DE');
  return d.toLocaleString('de-DE', { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' });
}
function fmtHm(ts) { return new Date(ts).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' }); }
function fmtDmHm(ts) { return new Date(ts).toLocaleString('de-DE', { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' }); }
function fmtCentValue(value, maximumFractionDigits = 2) {
  const numericValue = Number(value);
  if (!Number.isFinite(numericValue)) return '-';
  // Show 4 decimals for small values near zero so -0,008 doesn't display as "-0,00"
  const digits = (maximumFractionDigits <= 2 && Math.abs(numericValue) > 0 && Math.abs(numericValue) < 1)
    ? 4 : maximumFractionDigits;
  return `${numericValue.toLocaleString('de-DE', { minimumFractionDigits: 0, maximumFractionDigits: digits })} Cent`;
}

function fmtCentFromCt(ct) {
  return fmtCentValue(ct);
}

function fmtCentFromTenthCt(value) {
  return fmtCentValue(Number(value) / 10);
}

function escapeAttr(value) {
  // Sweep package 6: the single-quote escape was missing — an attribute value
  // broken out of a single-quoted context could inject markup. Now matches the
  // canonical common.js escapeHtml set (& " < > ').
  return String(value)
    .replace(/&/g, '&amp;')
    .replace(/"/g, '&quot;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/'/g, '&#39;');
}
const escapeHtml = (window.DVhubCommon || {}).escapeHtml || escapeAttr;

const VALUE_TINTS = ['ok', 'off', 'warn', 'danger', 'cyan', 'violet', 'dim', 'amber', 'pink'];
function setText(id, text, cls) {
  const el = document.getElementById(id);
  if (!el) return;
  el.textContent = text;
  if (cls !== undefined) {
    VALUE_TINTS.forEach((c) => el.classList.remove(c));
    if (cls) el.classList.add(cls);
  }
}

function setControlMsg(text, isErr = false) {
  const el = document.getElementById('controlMsg');
  if (!el) return;
  el.textContent = text;
  el.classList.remove('ok', 'off');
  el.classList.add(isErr ? 'off' : 'ok');
}

// Zahl aus einem Eingabefeld, das an den Wechselrichter geht (Review 25.10.2026).
// Number('') ist 0 und besteht Number.isFinite — ein leer geräumtes Feld (oder
// eines, das der Browser als ungültig verwirft: dann ist value === '') ging so
// als 0 raus: Laden aus, Max-Entladung 0 = Halten, Netz-Sollwert 0. Leer wird
// deshalb mit Meldung abgelehnt; eine eingetippte 0 bleibt gültig.
function readRequiredNumberInput(rawValue, label) {
  const text = rawValue == null ? '' : String(rawValue).trim();
  if (text === '') return { ok: false, error: `${label}: Bitte einen Wert eingeben` };
  const value = Number(text);
  if (!Number.isFinite(value)) return { ok: false, error: `${label}: Ungültiger Wert` };
  return { ok: true, value };
}

// Kachel „Netz · Zähler“ (05.11.2026): Spannung L1–L3 und Netzfrequenz des
// Netzzählers aus /api/status (gridVoltage = Frische nach der Server-Uhr,
// victron.gridVoltage = Rohwert mit Messzeit). Ohne Werte „–“, nie 0; veraltete
// Werte gedimmt mit Hinweis. Markiert wird eine Phase außerhalb 207–253 V
// (230 V ± 10 %) bzw. eine Frequenz außerhalb 49,8–50,2 Hz — nur bei frischen Werten.
function gridMeterView(status) {
  const fresh = status && status.gridVoltage;
  const raw = status && status.victron && status.victron.gridVoltage;
  const state = fresh && fresh.ok === true ? 'ok' : (fresh && fresh.reason === 'voltage_stale' && raw ? 'stale' : 'none');
  const src = state === 'ok' ? fresh : (state === 'stale' ? raw : null);
  const isNum = (v) => typeof v === 'number' && Number.isFinite(v);
  const cell = (v, digits, unit, lo, hi) => {
    if (!src || !isNum(v)) return { text: '–', cls: 'dim' };
    const text = `${v.toFixed(digits).replace('.', ',')} ${unit}`;
    if (state !== 'ok') return { text, cls: 'dim' };
    return { text, cls: v < lo || v > hi ? 'warn' : '' };
  };
  const rows = {
    l1: cell(src && src.l1, 1, 'V', 207, 253),
    l2: cell(src && src.l2, 1, 'V', 207, 253),
    l3: cell(src && src.l3, 1, 'V', 207, 253),
    freq: cell(src && src.frequencyHz, 2, 'Hz', 49.8, 50.2),
  };
  let chip = null;
  if (state === 'stale') {
    const at = raw && isNum(raw.updatedAt) ? new Date(raw.updatedAt) : null;
    chip = {
      text: at ? `veraltet · Stand ${at.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' })}` : 'veraltet',
      tone: 'warn',
      title: `Keine frischen Werte vom Netzzähler (älter als 2 Minuten)${raw && raw.error ? ` — ${raw.error}` : ''}`,
    };
  } else if (state === 'none') {
    const err = (raw && raw.error) || (fresh && fresh.error) || '';
    chip = {
      text: 'keine Werte',
      tone: '',
      title: `Die Messquelle liefert keine Netzspannung${err ? ` (${err})` : ''}.`,
    };
  } else if ([rows.l1, rows.l2, rows.l3, rows.freq].some((r) => r.cls === 'warn')) {
    chip = { text: 'außerhalb Norm', tone: 'warn', title: 'Spannung außerhalb 207–253 V oder Frequenz außerhalb 49,8–50,2 Hz.' };
  }
  return { state, rows, chip };
}

function renderGridMeterCard(status) {
  const v = gridMeterView(status);
  setText('gridVoltL1', v.rows.l1.text, v.rows.l1.cls);
  setText('gridVoltL2', v.rows.l2.text, v.rows.l2.cls);
  setText('gridVoltL3', v.rows.l3.text, v.rows.l3.cls);
  setText('gridFreq', v.rows.freq.text, v.rows.freq.cls);
  const chip = document.getElementById('gridMeterChip');
  if (!chip) return;
  chip.hidden = !v.chip;
  chip.classList.remove('ok', 'warn', 'danger');
  if (v.chip) {
    if (v.chip.tone) chip.classList.add(v.chip.tone);
    chip.title = v.chip.title || '';
    setText('gridMeterState', v.chip.text);
  }
}

// DVhub Powerflow Constellation — handle to the mounted component.
let powerflowInstance = null;

function updateFlowDiagram(status) {
  const batPower = Number(status?.victron?.batteryPowerW || 0);
  const pvPower = Number(status?.victron?.pvTotalW || status?.victron?.pvPowerW || 0);
  const loadW = Number(status?.victron?.selfConsumptionW || 0);
  const soc = Number(status?.victron?.soc || 0);
  const gridExportW = Number(status?.victron?.gridExportW || 0);
  const gridImportW = Number(status?.victron?.gridImportW || 0);

  // Component contract: pv ≥ 0 kW, house ≥ 0 kW,
  // bat: + = entlädt, − = lädt, grid: + = Bezug, − = Export.
  // DVhub reports batteryPowerW with the OPPOSITE convention (positive = laden,
  // i.e. power flowing into the battery), so flip the sign for the component.
  // Day's net Euro balance — positive = earned, negative = paid. Pulled from
  // /api/status .costs.netEur so the powerflow center can show it instead of
  // duplicating the grid direction (which already lives in the bottom Netz node).
  const netEur = (status && status.costs && Number.isFinite(Number(status.costs.netEur)))
    ? Number(status.costs.netEur)
    : null;

  if (powerflowInstance) {
    powerflowInstance.update({
      pv:    pvPower / 1000,
      bat:   -batPower / 1000,
      house: loadW / 1000,
      grid:  (gridImportW - gridExportW) / 1000,
      soc:   soc,
      costEur: netEur
    });
    // Tag/Nacht-Foto-Hintergrund (Christin 2026-07-08): Klasse nach status.isDay
    // (serverseitig aus Location + Sonnenzeiten). Nur bei bekanntem Boolean umschalten.
    const pfEl = document.getElementById('leitstandPowerflow');
    if (pfEl && typeof status?.isDay === 'boolean') pfEl.classList.toggle('pf-daybg', status.isDay);
  }

  // SOC progress bar (left rail) still updated independently. Strip
  // progress-fill-init once we have a real value so any stale cached
  // CSS rule with !important cannot pin the bar at 0% while the text
  // readout shows e.g. 18 %.
  const socPct = Math.max(0, Math.min(100, soc));
  const socBar = document.getElementById('socBar');
  if (socBar) {
    socBar.classList.remove('progress-fill-init');
    socBar.style.width = `${socPct}%`;
  }
  const socMid = document.getElementById('socMid');
  if (socMid) socMid.textContent = `SOC ${socPct.toFixed(0)}%`;

  // Battery mode chip (CHARGE / DISCHARGE / IDLE) — mockup parity
  const chip = document.getElementById('batModeChip');
  const modeEl = document.getElementById('batMode');
  if (chip && modeEl) {
    const w = Number(status?.victron?.batteryPowerW || 0);
    let label;
    let tone;
    // M9: deutsche Statusworte (nicht „CHARGE/DISCHARGE/IDLE").
    if (w > 50) { label = 'Laden'; tone = 'info'; }
    else if (w < -50) { label = 'Entladen'; tone = 'ok'; }
    else { label = 'Leerlauf'; tone = ''; }
    modeEl.textContent = label;
    chip.classList.remove('info', 'ok', 'warn');
    if (tone) chip.classList.add(tone);
    chip.hidden = false;
  }
}

function initFlowDiagram() {
  if (typeof window.DVhubPowerflow === 'undefined') return;
  const mountEl = document.getElementById('leitstandPowerflow');
  if (!mountEl) return;
  if (powerflowInstance) powerflowInstance.destroy();
  powerflowInstance = window.DVhubPowerflow.mount(mountEl);
}

function cssVar(name, fallback) {
  const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return value || fallback;
}

// Plan 09.1-04: Aurora chart-color reader with alpha — converts a hex token
// (#rgb / #rrggbb) read from CSS variables into an rgba() string so Chart.js
// dataset / annotation configs can carry transparency without baking the
// alpha into the design token. Mirrors DVhubCommon.aurChartColorAlpha but
// stays in-file so the chart builder doesn't need to await common.js loading.
function cssVarAlpha(name, alpha, fallback) {
  const v = cssVar(name, fallback);
  if (typeof v !== 'string') return fallback || v;
  let hex = v.replace('#', '');
  if (/^[0-9a-fA-F]{3}$/.test(hex)) hex = hex.split('').map((c) => c + c).join('');
  if (/^[0-9a-fA-F]{6}$/.test(hex)) {
    return 'rgba(' +
      parseInt(hex.slice(0, 2), 16) + ',' +
      parseInt(hex.slice(2, 4), 16) + ',' +
      parseInt(hex.slice(4, 6), 16) + ',' +
      alpha + ')';
  }
  return v;
}

function roundCt(value) {
  return Number(Number(value || 0).toFixed(2));
}

function formatChartCentValue(value) {
  if (!Number.isFinite(Number(value))) return '-';
  return fmtCentValue(Number(value) * 100, 0);
}

function getChartHighlightSets(values, { highCount = 4, lowCount = 8, timestamps = [] } = {}) {
  const ranked = (Array.isArray(values) ? values : [])
    .map((value, index) => ({ value: Number(value), index }))
    .filter((entry) => Number.isFinite(entry.value));

  // Group entries by calendar day (00:00-24:00) when timestamps are available
  const hasTimestamps = Array.isArray(timestamps) && timestamps.length === (Array.isArray(values) ? values : []).length;
  const dayGroups = new Map();
  if (hasTimestamps) {
    for (const entry of ranked) {
      const ts = Number(timestamps[entry.index]);
      if (!Number.isFinite(ts)) continue;
      const dateKey = new Date(ts).toLocaleDateString('en-CA'); // YYYY-MM-DD
      if (!dayGroups.has(dateKey)) dayGroups.set(dateKey, []);
      dayGroups.get(dateKey).push(entry);
    }
  }

  const high = new Set();
  const low = new Set();

  if (dayGroups.size > 0) {
    // Per-day highlights
    for (const [, group] of dayGroups) {
      group
        .slice()
        .sort((left, right) => right.value - left.value)
        .slice(0, highCount)
        .forEach((entry) => high.add(entry.index));
      group
        .slice()
        .filter((entry) => entry.value < 0)
        .sort((left, right) => left.value - right.value)
        .slice(0, lowCount)
        .forEach((entry) => low.add(entry.index));
    }
  } else {
    // Fallback: global highlights (no timestamps)
    ranked
      .slice()
      .sort((left, right) => right.value - left.value)
      .slice(0, highCount)
      .forEach((entry) => high.add(entry.index));
    ranked
      .slice()
      .filter((entry) => entry.value < 0)
      .sort((left, right) => left.value - right.value)
      .slice(0, lowCount)
      .forEach((entry) => low.add(entry.index));
  }

  return { high, low };
}

function createPriceChartScale({
  min,
  max,
  top,
  bottom,
  enableFocusBand = true,
  focusBandCeiling = 0.01,
  focusBandFloor = -0.01,
  focusBandHeightRatio
} = {}) {
  const chartTop = Number(top);
  const chartBottom = Number(bottom);
  const minValue = Number(min);
  const maxValue = Number(max);
  const chartHeight = chartBottom - chartTop;

  const linearY = (value) => {
    if (maxValue === minValue) return chartTop + (chartHeight / 2);
    return chartTop + ((maxValue - value) * chartHeight) / (maxValue - minValue);
  };

  if (!Number.isFinite(minValue) || !Number.isFinite(maxValue) || !Number.isFinite(chartHeight) || chartHeight <= 0) {
    return { y: () => chartTop };
  }
  if (maxValue <= minValue) return { y: linearY };

  const hasFocusBand =
    enableFocusBand &&
    maxValue > focusBandFloor &&
    minValue < focusBandCeiling &&
    focusBandCeiling > focusBandFloor;
  if (!hasFocusBand) return { y: linearY };

  const ceiling = Math.min(Math.max(focusBandCeiling, minValue), maxValue);
  const floor = Math.max(Math.min(focusBandFloor, maxValue), minValue);
  if (ceiling <= floor) return { y: linearY };

  const upperSpan = Math.max(maxValue - ceiling, 0);
  const focusSpan = Math.max(ceiling - floor, 0);
  const lowerSpan = Math.max(floor - minValue, 0);
  if (focusSpan <= 0) return { y: linearY };

  const bothOuterBands = upperSpan > 0 && lowerSpan > 0;
  const singleOuterBand = (upperSpan > 0) !== (lowerSpan > 0);
  const focusRatio = Number.isFinite(focusBandHeightRatio)
    ? Math.max(0, Math.min(Number(focusBandHeightRatio), 1))
    : (bothOuterBands ? 0.18 : (singleOuterBand ? 0.24 : 1));
  const focusHeight = chartHeight * focusRatio;
  const remainingHeight = Math.max(chartHeight - focusHeight, 0);
  const outerSpan = upperSpan + lowerSpan;
  const upperHeight = outerSpan > 0 ? remainingHeight * (upperSpan / outerSpan) : 0;
  const lowerHeight = outerSpan > 0 ? remainingHeight * (lowerSpan / outerSpan) : 0;
  const focusTop = chartTop + upperHeight;
  const focusBottom = chartBottom - lowerHeight;

  const mapSegment = (value, fromValue, toValue, fromY, toY) => {
    if (fromValue === toValue) return (fromY + toY) / 2;
    return fromY + ((value - fromValue) * (toY - fromY)) / (toValue - fromValue);
  };

  return {
    y(value) {
      const numericValue = Number(value);
      if (!Number.isFinite(numericValue)) return chartBottom;
      if (numericValue >= ceiling) {
        return upperSpan > 0
          ? mapSegment(Math.min(numericValue, maxValue), maxValue, ceiling, chartTop, focusTop)
          : focusTop;
      }
      if (numericValue <= floor) {
        return lowerSpan > 0
          ? mapSegment(Math.max(numericValue, minValue), floor, minValue, focusBottom, chartBottom)
          : focusBottom;
      }
      return mapSegment(numericValue, ceiling, floor, focusTop, focusBottom);
    }
  };
}

function hhmmToMinutes(value) {
  if (typeof value !== 'string' || !/^\d{2}:\d{2}$/.test(value)) return null;
  const [hours, minutes] = value.split(':').map((part) => Number(part));
  if (!Number.isInteger(hours) || !Number.isInteger(minutes)) return null;
  return hours * 60 + minutes;
}

function computeDynamicGrossImportCtKwh({ marketCtKwh = 0, components = {} } = {}) {
  const base =
    Number(marketCtKwh || 0)
    // Prozentaufschlag auf den Börsenpreis, vom Betrag (wie im Dienst).
    + Math.abs(Number(marketCtKwh || 0)) * Number(components.energyMarkupPct || 0) / 100
    + Number(components.energyMarkupCtKwh || 0)
    + Number(components.gridChargesCtKwh || 0)
    + Number(components.leviesAndFeesCtKwh || 0);
  const vatFactor = 1 + (Number(components.vatPct || 0) / 100);
  return roundCt(base * vatFactor);
}

function isScheduleWindowExpired(windowLike, nowTs = Date.now()) {
  const startMin = hhmmToMinutes(windowLike?.start);
  const endMin = hhmmToMinutes(windowLike?.end);
  if (startMin == null || endMin == null) return false;

  const now = new Date(nowTs);
  const nowMin = now.getHours() * 60 + now.getMinutes();

  if (startMin <= endMin) return nowMin >= endMin;
  return nowMin >= endMin && nowMin < startMin;
}

function createRefreshCoordinator({ refreshTask }) {
  let inFlight = null;
  let queued = false;

  async function runLoop() {
    do {
      queued = false;
      await refreshTask();
    } while (queued);
  }

  return {
    async run() {
      if (inFlight) {
        queued = true;
        return inFlight;
      }
      inFlight = runLoop().finally(() => {
        inFlight = null;
      });
      return inFlight;
    },
    isRunning() {
      return Boolean(inFlight);
    }
  };
}

// Grenze für hängende Anfragen des Leitstands. Großzügig, weil ein kleines Gerät für die Historie viele Sekunden braucht.
const DASHBOARD_FETCH_LIMIT_MS = 60_000;

/** JSON einer GET-Anfrage; bricht nach limitMs ab und wirft dann. */
async function fetchJsonWithin(url, limitMs = DASHBOARD_FETCH_LIMIT_MS) {
  // Ohne AbortController (ältere Browser) bleibt die Anfrage offen, der Leitstand wartet aber nicht mehr auf sie.
  const abort = typeof AbortController === 'function' ? new AbortController() : null;
  let timer;
  const limit = new Promise((_, reject) => {
    timer = setTimeout(() => {
      reject(new Error('Zeitgrenze überschritten: ' + url));
      if (abort) abort.abort();
    }, limitMs);
  });
  const load = async () => (await apiFetch(url, abort ? { signal: abort.signal } : {})).json();
  try {
    return await Promise.race([load(), limit]);
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Lädt Historie und Prognose für die Preiskurve, höchstens eine Abfrage zugleich: Der 3-s-Takt stapelte auf langsamen
 * Geräten sonst Anfragen, bis nichts mehr durchkam. Ein Takt während der Abfrage ersetzt nur, womit gezeichnet wird.
 */
function createChartOverlayLoader() {
  let running = false;
  let draw = null;
  return {
    run(urls, onLoaded) {
      draw = onLoaded;
      if (running) return;
      running = true;
      Promise.all(urls.map((url) => fetchJsonWithin(url).catch(() => null)))
        .then((parts) => draw(parts))
        .catch((err) => console.error('[preiskurve]', err))
        .finally(() => { running = false; });
    }
  };
}

const chartOverlayLoader = createChartOverlayLoader();

const CHART_DEFAULT_SLOT_MS = 60 * 60 * 1000;
const chartSelectionState = {
  data: [],
  barElements: [],
  selectedTimestamps: new Set(),
  hoveredIndex: null,
  pointerDown: false,
  anchorIndex: null,
  didDrag: false,
  anchorWasSelected: false,
  anchorPriorSelectionSize: 0,
  activePointerId: null
};
const dashboardState = {
  lastMinSocReadback: null,
  minSocEditorOpen: false,
  pendingMinSocWrite: null,
  // T-0118: live readback + inline editor for the Cerbo AC discharge cap (reg 2704).
  lastMaxDischargeReadback: null,
  maxDischargeEditorOpen: false
};

function normalizeChartSelectionIndices(data, indices) {
  if (!Array.isArray(data) || !Array.isArray(indices)) return [];
  return Array.from(new Set(indices))
    .filter((index) => Number.isInteger(index) && index >= 0 && index < data.length)
    .sort((left, right) => left - right);
}

function inferChartSlotMs(data) {
  if (!Array.isArray(data) || data.length < 2) return CHART_DEFAULT_SLOT_MS;
  const durations = [];
  for (let index = 1; index < data.length; index++) {
    const previousTs = Number(data[index - 1]?.ts);
    const currentTs = Number(data[index]?.ts);
    const diff = currentTs - previousTs;
    if (Number.isFinite(diff) && diff > 0) durations.push(diff);
  }
  return durations.length ? Math.min(...durations) : CHART_DEFAULT_SLOT_MS;
}

function getChartSlotEndTimestamp(data, index, slotMs = inferChartSlotMs(data)) {
  const currentTs = Number(data[index]?.ts);
  const nextTs = Number(data[index + 1]?.ts);
  if (Number.isFinite(nextTs) && nextTs > currentTs && (nextTs - currentTs) <= slotMs * 1.5) {
    return nextTs;
  }
  return currentTs + slotMs;
}

// Zusammenhängende Fenster der Auswahl mit echten Zeiten ({ startTs, endTs }).
function selectionSpans(data, indices) {
  const normalized = normalizeChartSelectionIndices(data, indices);
  if (!normalized.length) return [];

  const slotMs = inferChartSlotMs(data);
  const windows = [];
  let groupStart = normalized[0];
  let previousIndex = normalized[0];

  for (const currentIndex of normalized.slice(1)) {
    const previousTs = Number(data[previousIndex]?.ts);
    const currentTs = Number(data[currentIndex]?.ts);
    const isContinuous =
      currentIndex === previousIndex + 1 &&
      Number.isFinite(previousTs) &&
      Number.isFinite(currentTs) &&
      (currentTs - previousTs) <= slotMs * 1.5;

    if (!isContinuous) {
      windows.push({
        startTs: Number(data[groupStart].ts),
        endTs: getChartSlotEndTimestamp(data, previousIndex, slotMs)
      });
      groupStart = currentIndex;
    }

    previousIndex = currentIndex;
  }

  windows.push({
    startTs: Number(data[groupStart].ts),
    endTs: getChartSlotEndTimestamp(data, previousIndex, slotMs)
  });

  return windows;
}

function buildScheduleWindowsFromSelection(data, indices) {
  return selectionSpans(data, indices).map(({ startTs, endTs }) => ({ start: fmtHm(startTs), end: fmtHm(endTs) }));
}

/**
 * Grund, warum aus dieser Auswahl keine Regel werden darf, sonst ''. Regeln kennen nur die Uhrzeit: Für morgen angelegt, liefe
 * sie schon heute, wenn die Uhrzeit heute noch kommt oder gerade läuft. Mehr als ein Tag passt gar nicht hinein.
 */
function chartSelectionTooEarly(data, indices, now = Date.now()) {
  const minutes = (ts) => { const d = new Date(ts); return d.getHours() * 60 + d.getMinutes(); };
  const spans = selectionSpans(data, indices);
  if (spans.some(({ startTs, endTs }) => endTs - startTs >= 86400000)) return 'Zeitplan-Regeln kennen nur die Uhrzeit, keinen Tag: Bitte weniger als 24 Stunden markieren.';
  const early = spans.some(({ startTs, endTs }) => {
    if (startTs <= now) return false;
    const [start, end, at] = [minutes(startTs), minutes(endTs), minutes(now)];
    // Wie schedule_match auf der Box, auch über Mitternacht.
    const runsNow = start <= end ? at >= start && at < end : at >= start || at < end;
    const next = new Date(now);
    if (at >= start) next.setDate(next.getDate() + 1);
    return runsNow || next.setHours(0, start, 0, 0) < startTs;
  });
  return early
    ? 'Zeitplan-Regeln kennen nur die Uhrzeit, keinen Tag: Diese Auswahl würde schon früher laufen als markiert. Bitte anlegen, wenn die Uhrzeit heute vorbei ist.'
    : '';
}

function getSelectedChartIndices(data = chartSelectionState.data) {
  return normalizeChartSelectionIndices(
    data,
    data.map((row, index) => (chartSelectionState.selectedTimestamps.has(Number(row.ts)) ? index : -1))
  );
}

function updateChartBarStates() {
  // Trigger redraw so the selectionHighlight plugin paints the overlay
  if (priceChartInstance) {
    cancelAnimationFrame(updateChartBarStates._raf);
    updateChartBarStates._raf = requestAnimationFrame(() => {
      if (priceChartInstance) priceChartInstance.draw();
    });
  }
}

function updateChartSelectionCallout() {
  if (typeof document === 'undefined') return;

  const callout = document.getElementById('chartScheduleCallout');
  const summary = document.getElementById('chartSelectionSummary');
  const detail = document.getElementById('chartSelectionDetail');
  const button = document.getElementById('createSelectionScheduleBtn');
  if (!callout || !summary || !detail || !button) return;

  const selectedIndices = getSelectedChartIndices();
  const windows = buildScheduleWindowsFromSelection(chartSelectionState.data, selectedIndices);
  const isVisible = selectedIndices.length >= 1;

  callout.hidden = !isVisible;
  callout.classList.toggle('is-visible', isVisible);
  button.disabled = !selectedIndices.length;

  if (!isVisible) {
    summary.textContent = 'Keine Auswahl aktiv';
    detail.textContent = 'Klicke einen Slot im Chart, um einen Zeitplan-Eintrag vorzubereiten.';
    return;
  }

  if (selectedIndices.length === 1) {
    summary.textContent = '1 Slot markiert';
  } else {
    summary.textContent = `${selectedIndices.length} Balken markiert`;
  }
  detail.textContent = windows.map((window) => `${window.start} - ${window.end}`).join(' | ');
  const tooEarly = chartSelectionTooEarly(chartSelectionState.data, selectedIndices);
  if (tooEarly) {
    detail.textContent += ` · ${tooEarly}`;
    button.disabled = true;
  }
}

function setChartSelection(data, indices) {
  const normalized = normalizeChartSelectionIndices(data, indices);
  chartSelectionState.data = Array.isArray(data) ? data : [];
  chartSelectionState.selectedTimestamps = new Set(normalized.map((index) => Number(data[index].ts)));
  updateChartBarStates();
  updateChartSelectionCallout();
  return normalized;
}

function clearChartSelection() {
  chartSelectionState.selectedTimestamps.clear();
  chartSelectionState.anchorIndex = null;
  chartSelectionState.didDrag = false;
  updateChartBarStates();
  updateChartSelectionCallout();
}

function buildChartSelectionRange(startIndex, endIndex) {
  const low = Math.min(startIndex, endIndex);
  const high = Math.max(startIndex, endIndex);
  const range = [];
  for (let index = low; index <= high; index++) range.push(index);
  return range;
}

function fmtCt(value, digits = 2) {
  const v = Number(value);
  if (!Number.isFinite(v)) return '-';
  // Show 4 decimals for small values near zero for better readability
  const d = (digits <= 2 && Math.abs(v) > 0 && Math.abs(v) < 1) ? 4 : digits;
  return `${v.toLocaleString('de-DE', { minimumFractionDigits: 0, maximumFractionDigits: d })} ct/kWh`;
}

function fmtSignedCt(value, digits = 2) {
  if (!Number.isFinite(Number(value))) return '-';
  const prefix = Number(value) > 0 ? '+' : '';
  return `${prefix}${fmtCt(value, digits)}`;
}

function updateChartComparisonSummary(pricing) {
  const summary = document.getElementById('chartComparisonSummary');
  const detail = document.getElementById('chartComparisonDetail');
  if (!summary || !detail) return;

  if (!pricing?.configured) {
    summary.textContent = 'Eigener Strompreis noch nicht konfiguriert';
    detail.textContent = 'Lege in den Einstellungen deinen Bruttopreis, Preisbestandteile und interne Kosten an, damit DVhub jeden Börsenslot gegen Netzbezug, PV und Akku bewerten kann.';
    return;
  }

  if (!pricing.current) {
    summary.textContent = 'Eigener Strompreis ist konfiguriert';
    detail.textContent = 'Sobald aktuelle EPEX-Slots vorliegen, zeigt DVhub hier den Vergleich zwischen Börse, Netzbezug, PV und Akku für den aktiven Zeitslot.';
    return;
  }

  const current = pricing.current;
  summary.textContent = `Jetzt: Börse ${fmtCt(current.exportPriceCtKwh)} | Bezug ${fmtCt(current.importPriceCtKwh)}`;
  detail.textContent = [
    `Spread ${fmtSignedCt(current.spreadToImportCtKwh)}`,
    `PV ${fmtSignedCt(current.pvMarginCtKwh)}`,
    `Akku ${fmtSignedCt(current.batteryMarginCtKwh)}`,
    `Gemischt ${fmtSignedCt(current.mixedMarginCtKwh)}`,
    current.bestSource ? `Beste Quelle: ${current.bestSource}` : ''
  ].filter(Boolean).join(' | ');
}

// (tooltip functions removed - using external Chart.js tooltip)

function appendScheduleRowsFromChartSelection(data, indices) {
  const windows = buildScheduleWindowsFromSelection(data, indices);
  windows.forEach(({ start, end }) => addScheduleRow({ start, end }));
  return windows;
}

function createScheduleRowsFromChartSelection(indices = getSelectedChartIndices()) {
  const tooEarly = chartSelectionTooEarly(chartSelectionState.data, indices);
  if (tooEarly) {
    setControlMsg(tooEarly, true);
    updateChartSelectionCallout();
    return [];
  }
  const windows = appendScheduleRowsFromChartSelection(chartSelectionState.data, indices);
  if (!windows.length) return [];

  const message =
    windows.length === 1
      ? `Schedule aus Chart ergänzt: ${windows[0].start} - ${windows[0].end}`
      : `${windows.length} Schedule-Fenster aus der Chartauswahl ergänzt`;
  setControlMsg(message);
  clearChartSelection();
  return windows;
}

let priceChartInstance = null;
/** Letzte Antwort von /api/price/outlook (für die Zeile unter der Preiskurve). */
let lastPriceOutlook = null;

/**
 * Zeile unter der Preiskurve: Stand der festen Börsenpreise und — seit 1.0.11 —
 * der Preisprognose (bis wann, Stand, oder seit wann sie fehlt).
 */
function priceChartMetaText(status, outlook) {
  const epd = status?.epex?.data || [];
  const distinctDays = Array.from(new Set(epd.map((r) => r.day).filter(Boolean))).sort();
  const daysLabel = distinctDays.length
    ? distinctDays.map((d) => d.slice(5)).join(' + ')
    : '—';
  const tomorrowHint = (distinctDays.length < 2 && status?.epex?.nextDate)
    ? ` · Morgen (${status.epex.nextDate.slice(5)}) wird nach EPEX-Clearing ~13:00 verfügbar`
    : '';
  let text = `EPEX Update: ${fmtTs(status?.epex?.updatedAt)} | ${epd.length} Slots · ${daysLabel}${tomorrowHint}`;
  const o = outlook;
  const dm = (iso) => {
    const d = new Date(iso);
    return Number.isFinite(d.getTime()) ? d.toLocaleString('de-DE', { weekday: 'short', day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' }) : '—';
  };
  if (o && (o.status === 'live' || o.status === 'cached') && Array.isArray(o.hours) && o.hours.length) {
    const last = o.hours[o.hours.length - 1];
    text += ` | Preisprognose (gestrichelt) liegt vor bis ${dm(Number(last.ts) + 3600000)}, Stand ${dm(o.issuedAt)}${o.status === 'cached' ? ' (gespeichert, neue nicht abrufbar)' : ''}`;
    // Bezugspreis-Prognose (19.11.2026): nur nennen, wenn sich ein Bezugspreis ergibt.
    const hasImport = Array.isArray(o.importSlots) && o.importSlots.some((s) => s && s.p50 !== null && Number.isFinite(Number(s.p50)));
    if (hasImport) text += ' · Bezugspreis-Prognose nach deinem Tarif';
  } else if (o && o.status === 'unavailable' && o.unavailableSince) {
    text += ` | Preisprognose nicht verfügbar seit ${dm(o.unavailableSince)}`;
  }
  return text;
}

/**
 * Prognose-Zeilen für die Preiskurve (1.0.11): Stunden aus /api/price/outlook
 * hinter dem letzten festen Preis, im Raster der festen Preise (15 oder 60 min),
 * bis jetzt + 36 h. Preise in ct/kWh (Börse).
 * Seit 19.11.2026 mit Bezugspreis-Prognose (importP50/P10/P90, ct/kWh brutto)
 * aus `importSlots` je Viertelstunde — Wert der Viertelstunde am Zeilenbeginn,
 * wie der feste Bezugspreis je Slot; fehlt er, null.
 * @returns {Array<{ts:number, ct_kwh:null, forecast:true, p50:number, p10:number|null, p90:number|null,
 *   importP50:number|null, importP10:number|null, importP90:number|null}>}
 */
function buildPriceForecastRows(realData, outlook, nowTs) {
  const hours = Array.isArray(outlook?.hours) ? outlook.hours : [];
  if (!hours.length || !Array.isArray(realData) || !realData.length || !Number.isFinite(Number(nowTs))) return [];
  const ts = realData.map((d) => Number(d.ts)).filter(Number.isFinite).sort((a, b) => a - b);
  if (!ts.length) return [];
  let stepMs = Infinity;
  for (let i = 1; i < ts.length; i += 1) stepMs = Math.min(stepMs, ts[i] - ts[i - 1]);
  if (!Number.isFinite(stepMs) || stepMs <= 0 || stepMs > 3600000) stepMs = 900000;
  const realEnd = ts[ts.length - 1] + stepMs;
  const winTo = Number(nowTs) + 36 * 3600000;
  const byHour = new Map(hours.map((h) => [Number(h.ts), h]));
  const importByTs = new Map((Array.isArray(outlook?.importSlots) ? outlook.importSlots : [])
    .filter((s) => s && Number.isFinite(Number(s.ts)))
    .map((s) => [Number(s.ts), s]));
  const num = (v) => (v !== null && v !== undefined && Number.isFinite(Number(v)) ? Number(v) : null);
  const out = [];
  for (let t = realEnd; t < winTo; t += stepMs) {
    const h = byHour.get(t - (t % 3600000));
    if (!h || !Number.isFinite(Number(h.p50))) break; // Lücke: Prognose endet
    const imp = importByTs.get(t);
    const importP50 = num(imp?.p50);
    out.push({
      ts: t,
      ct_kwh: null,
      forecast: true,
      p50: Number(h.p50),
      p10: Number.isFinite(Number(h.p10)) && h.p10 !== null ? Number(h.p10) : null,
      p90: Number.isFinite(Number(h.p90)) && h.p90 !== null ? Number(h.p90) : null,
      importP50,
      importP10: importP50 === null ? null : num(imp?.p10),
      importP90: importP50 === null ? null : num(imp?.p90)
    });
  }
  return out;
}

/**
 * Bezugspreis-Reihe der Preiskurve: feste Slots aus dem Preisvergleich
 * (/api/status userEnergyPricing.slots), Prognose-Zeilen aus der
 * Bezugspreis-Prognose (importP50). Fehlt ein Wert: null (Lücke).
 */
function priceChartImportSeries(data, comparisons) {
  const byTs = new Map((comparisons || []).filter(Boolean).map((row) => [Number(row.ts), row]));
  return (Array.isArray(data) ? data : []).map((d) => {
    const v = d?.forecast ? d.importP50 : byTs.get(Number(d?.ts))?.importPriceCtKwh;
    return v !== null && v !== undefined && Number.isFinite(Number(v)) ? Number(v) : null;
  });
}

/**
 * Spanne der Bezugspreis-Prognose als zwei Reihen (Christin 19.11.2026: „zweite
 * blasse Linie“): P10 (lo) und P90 (hi) nur in Prognose-Zeilen mit echter
 * Spanne. Fällt sie zusammen (fester Preis, bekannter Anbieterpreis) oder fehlt
 * sie, null — die Linien lägen sonst genau auf P50.
 */
function priceChartImportBandSeries(data) {
  const has = (v) => v !== null && v !== undefined && Number.isFinite(Number(v));
  const lo = [];
  const hi = [];
  for (const d of Array.isArray(data) ? data : []) {
    const ok = d?.forecast && has(d.importP50) && has(d.importP10) && has(d.importP90)
      && Math.abs(Number(d.importP90) - Number(d.importP10)) >= 0.005;
    lo.push(ok ? Number(d.importP10) : null);
    hi.push(ok ? Number(d.importP90) : null);
  }
  return { lo, hi };
}

/**
 * Legenden-Klick der Preiskurve: wie Chart.js (Datensatz ein/aus), dazu alle
 * Datensätze mit `legendGroup` = Bezeichnung des Eintrags — die Spannen-Linien
 * des Bezugspreises haben keinen eigenen Eintrag und folgen „Bezugspreis“.
 */
function togglePriceChartLegend(chart, datasetIndex) {
  const sets = chart?.data?.datasets || [];
  const main = sets[datasetIndex];
  if (!main) return;
  const hide = chart.isDatasetVisible(datasetIndex);
  sets.forEach((ds, k) => {
    if (k === datasetIndex || (main.label && ds.legendGroup === main.label)) chart.getDatasetMeta(k).hidden = hide;
  });
  chart.update();
}

/**
 * Art eines Abschnitts der Bezugspreis-Linie (Chart.js-Segment-Kontext):
 *   'real'     endet in einer festen Zeile — Stil der Linie wie bisher;
 *   'forecast' endet in einer Prognose-Zeile — feiner gestrichelt;
 *   'gap'      endet in einer Prognose-Zeile, und einer der beiden Punkte hat
 *              keinen Bezugspreis — nicht zeichnen, sonst überbrückt die Linie
 *              (spanGaps) die Lücke mit einem erfundenen Preis (Codex ff257d67).
 * Chart.js 4 ruft den Segment-Stil für jedes benachbarte Paar auf, auch über
 * übersprungene Punkte; die Lücke steckt in p0.skip/p1.skip, nicht im
 * Index-Abstand (Codex 82843151). Der Abschnitt über die Lücke wird damit
 * insgesamt unsichtbar.
 */
function priceChartImportSegmentKind(data, segCtx) {
  if (!data?.[segCtx?.p1DataIndex]?.forecast) return 'real';
  return segCtx?.p0?.skip || segCtx?.p1?.skip ? 'gap' : 'forecast';
}

/**
 * Tooltip-Zeilen für eine Prognose-Zeile der Preiskurve: Börse und — seit
 * 19.11.2026 — Bezug, je ganze Cent mit Spanne (keine Scheingenauigkeit).
 * Hängt der Bezugspreis nicht von der Börse ab (fester Preis, bekannter
 * Anbieterpreis: Spanne fällt zusammen), steht er genau da, ohne Spanne.
 */
function priceForecastTooltipLines(row) {
  const r0 = (v) => Math.round(Number(v));
  const has = (v) => v !== null && v !== undefined && Number.isFinite(Number(v));
  const lines = [`Börse (Prognose): ≈ ${r0(row.p50)} ct/kWh`];
  if (has(row.p10) && has(row.p90)) lines.push(`Spanne: ${r0(row.p10)}–${r0(row.p90)} ct/kWh`);
  if (has(row.importP50)) {
    if (has(row.importP10) && has(row.importP90)) {
      if (Math.abs(Number(row.importP90) - Number(row.importP10)) < 0.005) {
        lines.push(`Bezug (Prognose): ${fmtCt(row.importP50, 2)} (unabhängig von der Börse)`);
      } else {
        lines.push(`Bezug (Prognose): ≈ ${r0(row.importP50)} ct/kWh (${r0(row.importP10)}–${r0(row.importP90)})`);
      }
    } else {
      lines.push(`Bezug (Prognose): ≈ ${r0(row.importP50)} ct/kWh`);
    }
  }
  lines.push('Börsenpreis noch nicht fest');
  return lines;
}

function drawPriceChart(data, nowTs, comparisons = [], automationSlotTimestamps = [], forecast = null, historySlots = [], userSlotTimestamps = [], sunTimes = null, optimizerSlotTimestamps = [], priceOutlook = null) {
  const canvas = document.getElementById('priceChartCanvas');
  const container = document.getElementById('priceChartContainer');
  const tooltip = document.getElementById('tooltip');
  if (!canvas || typeof Chart === 'undefined') return;

  // Schwebender Tooltip folgt der ECHTEN Maus (nicht dem daten-gemittelten
  // Chart-Caret von mode:'index', der nach unten zu den Energie-Balken driftete
  // und den Tooltip „ganz unten" kleben ließ). Letzte Cursor-Position auf dem
  // Canvas-Element gespeichert, damit der Listener Chart-Rebuilds überlebt und
  // nur EINMAL registriert wird.
  if (!canvas._pointerTracked) {
    canvas._pointerTracked = true;
    canvas.addEventListener('mousemove', (e) => { canvas._lastPointer = { x: e.clientX, y: e.clientY }; });
    canvas.addEventListener('mouseleave', () => { canvas._lastPointer = null; });
  }
  // ECHTE Ursache (2026-06-25): #tooltip lag im <div class="card"> (chart-card),
  // und .card hat backdrop-filter (dvhub-app.css). backdrop-filter erzeugt einen
  // CONTAINING-BLOCK für position:fixed-Kinder → left/top des Tooltips wurden
  // relativ zur CARD aufgelöst, nicht zum Viewport, während wir Viewport-Koords
  // (clientX/Y) setzen → konstanter Versatz, "nicht direkt neben der Maus". Der
  // 06-23-_lastPointer-Ansatz war also korrekt, scheiterte aber am Containing-
  // Block. Fix: Tooltip an <body> hängen, damit position:fixed wieder gegen den
  // Viewport auflöst. Gleiche ID → alle getElementById('tooltip')-Refs bleiben gültig.
  if (tooltip && tooltip.parentElement !== document.body) {
    document.body.appendChild(tooltip);
  }

  // Window: now − 12h … now + 36h, but never past the last published price slot
  // (operator request 2026-06-22: "36h anzeigen — immer so viel wie der Preis").
  // The old now+24h cut off tomorrow's afternoon + evening peak the moment the
  // day-ahead prices were out; 36h clamped to the last available slot shows
  // tomorrow's full day-ahead curve without trailing empty space. The slot-
  // selection / automation-overlay code below operates on this same clipped
  // array, so highlights still line up correctly.
  if (Array.isArray(data) && Number.isFinite(nowTs)) {
    const _winFrom = nowTs - 12 * 3600000;
    let _lastTs = 0;
    for (const d of data) {
      const ts = Number(d?.ts);
      if (Number.isFinite(ts) && ts > _lastTs) _lastTs = ts;
    }
    const _winTo = Math.min(nowTs + 36 * 3600000, _lastTs + 1);
    data = data.filter((d) => {
      const ts = Number(d?.ts);
      return Number.isFinite(ts) && ts >= _winFrom && ts < _winTo;
    });
  }
  // Preisprognose (1.0.11, /api/price/outlook): hinter den festen Börsenpreisen
  // bis jetzt + 36 h als eigene, gestrichelte Reihe mit Band P10–P90. Die
  // Prognose-Zeilen hängen hinten an `data` (forecast: true, ct_kwh null) —
  // auswählen lassen sie sich nicht, Zeitpläne entstehen nur aus festen Preisen.
  const realData = Array.isArray(data) ? data : [];
  const realCount = realData.length;
  const fcRows = buildPriceForecastRows(realData, priceOutlook, nowTs);
  if (fcRows.length) data = realData.concat(fcRows);
  chartSelectionState.data = realData;
  chartSelectionState.barElements = [];
  chartSelectionState.hoveredIndex = null;
  chartSelectionState.pointerDown = false;
  chartSelectionState.anchorIndex = null;
  chartSelectionState.didDrag = false;
  updateChartSelectionCallout();
  if (!Array.isArray(data) || data.length === 0) { canvas.style.display = 'none'; return; }
  canvas.style.display = '';

  // Preserve legend hidden state across redraws so user toggles survive the 3s refresh
  const prevHiddenDatasets = new Set();
  if (priceChartInstance) {
    priceChartInstance.data.datasets.forEach((ds, i) => {
      if (priceChartInstance.getDatasetMeta(i).hidden) prevHiddenDatasets.add(ds.label);
    });
    priceChartInstance.destroy();
    priceChartInstance = null;
  }

  // --- Colors ---
  const chartPositive = cssVar('--chart-positive', '#0077ff');
  const chartAutomation = cssVar('--schedule-automation-yellow', '#eab308');
  const chartUserSlot = cssVar('--schedule-user-cyan', '#56d4e0');
  // Optimizer/EOS rule highlight — same Aurora --violet token the
  // "Optimizer" rule-table badge uses, so chart and badge stay in lockstep
  // across light/dark themes.
  const chartOptimizer = cssVar('--violet', '#a78bff');
  const chartPositiveHighlight = cssVar('--chart-positive-highlight', '#a8f000');
  const chartNegativeHighlight = cssVar('--chart-negative-highlight', '#ff7a59');
  const chartImport = cssVar('--chart-import', '#22c55e');
  // Plan 09.1-04: PV-forecast accent (☀ PV Forecast line + kW axis) now from
  // Aurora --orange token; falls back to amber-500 if not present.
  const fcColor = cssVar('--orange', '#f59e0b');
  // Aurora chart-axis / chart-grid / chart-label hues — shared across all
  // axes, ticks, gridlines, and tooltip surfaces in this chart so theme
  // switches repaint the whole frame, not just the bars.
  const chartAxis = cssVar('--chart-axis', '#9ca3af');
  const chartLabel = cssVar('--chart-label', '#9ca3af');
  const chartGrid = cssVar('--chart-grid', '#e5e7eb20');
  const chartNow = cssVar('--chart-now', '#facc15');
  // VRM/Sunset/Sunrise overlay accents (annotation lines) — mapped to Aurora
  // semantic colour tokens. Each falls back to the pre-Aurora literal so a
  // failure to find the var still paints something sensible.
  const chartVrmCyan = cssVar('--cyan', '#22d3ee');
  const chartLoadDim = cssVarAlpha('--chart-axis', 0.7, 'rgba(191,199,210,0.7)');
  const chartSunset = cssVarAlpha('--orange', 0.7, 'rgba(251,146,60,0.7)');
  const chartSunrise = cssVarAlpha('--yellow', 0.6, 'rgba(250,204,21,0.6)');
  const chartNegativeTint = cssVarAlpha('--chart-negative', 0.1, 'rgba(239, 68, 68, 0.10)');
  const chartNegativeRule = cssVarAlpha('--chart-negative', 0.4, 'rgba(239, 68, 68, 0.40)');
  const chartSelectionDim = cssVarAlpha('--bg-0', 0.6, 'rgba(10, 20, 40, 0.6)');
  const chartSelectionStroke = cssVar('--text', '#ffffff');

  // --- Data prep ---
  const comparisonByTs = new Map((comparisons || []).filter(Boolean).map((row) => [Number(row.ts), row]));
  const automationSlots = new Set((automationSlotTimestamps || []).map(Number));
  const userSlots = new Set((userSlotTimestamps || []).map(Number));
  const optimizerSlots = new Set((optimizerSlotTimestamps || []).map(Number));
  // Hoch-/Tiefpunkte nur aus festen Preisen (Prognose-Zeilen hängen hinten an).
  const vals = realData.map((d) => Number(d.ct_kwh) / 100);
  const { high: highHighlights, low: lowHighlights } = getChartHighlightSets(vals, { timestamps: realData.map((d) => d.ts) });

  const labels = data.map(d => new Date(d.ts));
  const prices = data.map(d => (d.forecast ? null : Number(d.ct_kwh)));
  // Bezugspreis: feste Slots aus dem Preisvergleich, im Prognosebereich die
  // Bezugspreis-Prognose (19.11.2026) — dieselbe Linie läuft weiter.
  const importPrices = priceChartImportSeries(data, comparisons);

  // Build forecast series (interpolation from hourly to 15-min)
  let solarFc = data.map(() => null);
  if (forecast && Array.isArray(forecast.solar) && forecast.solar.length > 1) {
    const rawPoints = forecast.solar
      .map(p => ({ ts: new Date(p.ts).getTime(), kw: p.w / 1000 }))
      .sort((a, b) => a.ts - b.ts);
    const firstNonZero = rawPoints.findIndex(p => p.kw > 0);
    let lastNonZero = rawPoints.length - 1;
    while (lastNonZero > 0 && rawPoints[lastNonZero].kw <= 0) lastNonZero--;
    const fcPoints = firstNonZero >= 0 ? rawPoints.slice(firstNonZero, lastNonZero + 1) : [];
    solarFc = data.map(d => {
      const ts = Number(d.ts);
      if (fcPoints.length < 2) return null;
      if (ts < fcPoints[0].ts || ts > fcPoints[fcPoints.length - 1].ts) return null;
      for (let j = 0; j < fcPoints.length - 1; j++) {
        if (ts >= fcPoints[j].ts && ts <= fcPoints[j + 1].ts) {
          const ratio = (ts - fcPoints[j].ts) / (fcPoints[j + 1].ts - fcPoints[j].ts);
          const val = fcPoints[j].kw + ratio * (fcPoints[j + 1].kw - fcPoints[j].kw);
          return val > 0 ? val : null;
        }
      }
      if (ts === fcPoints[fcPoints.length - 1].ts) {
        const v = fcPoints[fcPoints.length - 1].kw;
        return v > 0 ? v : null;
      }
      return null;
    });
  }

  // T-0128: parse a #rgb / #rrggbb hex (or pass through an existing rgb/rgba
  // string) into an rgba() with the given alpha. Used for the energy-bar
  // overlay bands and slot highlights.
  const hexToRgba = (hex, alpha) => {
    if (typeof hex !== 'string') return `rgba(148,163,184,${alpha})`;
    if (hex.startsWith('rgb')) return hex; // already a colour string — leave as-is
    let h = hex.replace('#', '').trim();
    if (h.length === 3) h = h.split('').map((c) => c + c).join('');
    if (h.length < 6) return `rgba(148,163,184,${alpha})`;
    const r = parseInt(h.slice(0, 2), 16);
    const g = parseInt(h.slice(2, 4), 16);
    const b = parseInt(h.slice(4, 6), 16);
    return `rgba(${r},${g},${b},${alpha})`;
  };

  // --- Price LINE styling (T-0128: Börsenpreis als Linie statt Balken) ---
  // Per-point highlight dots mark the day's most valuable (high) slots and its
  // negative-price (low) slots; the line itself is one colour and negative
  // windows are tinted full-height by the negativeZone plugin. The past portion
  // of the line is dimmed so the "JETZT"-marker reads as the pivot between the
  // realised energy bars (left) and the forecast lines (right).
  chartSelectionState.baseBarColors = null;
  const pricePointRadius = data.map((d, i) => (highHighlights.has(i) || lowHighlights.has(i)) ? 3.5 : 0);
  const pricePointColors = data.map((d, i) => {
    if (lowHighlights.has(i)) return chartNegativeHighlight;   // negative-price slot
    if (highHighlights.has(i)) return chartPositiveHighlight;  // most valuable slot
    return chartPositive;
  });
  const pricePastColor = hexToRgba(chartPositive, 0.4);
  const priceSegmentColor = (segCtx) => {
    const idx = segCtx?.p0DataIndex;
    const ts = Number(data[idx]?.ts);
    return (Number.isFinite(ts) && ts < nowTs) ? pricePastColor : chartPositive;
  };

  const hasSolarFc = solarFc.some(v => v != null && v > 0);
  const hasImport = importPrices.some(v => v != null);

  // --- Datasets ---
  const datasets = [
    {
      label: 'Börsenpreis',
      type: 'line',
      data: prices,
      borderColor: chartPositive,
      backgroundColor: chartPositive,
      borderWidth: 2,
      pointRadius: pricePointRadius,
      pointHoverRadius: 4,
      pointBackgroundColor: pricePointColors,
      pointBorderColor: pricePointColors,
      tension: 0,
      fill: false,
      spanGaps: true,
      segment: { borderColor: priceSegmentColor },
      yAxisID: 'y',
      order: 2
    }
  ];

  // Preisprognose: P50 gestrichelt (beginnt am letzten festen Preis, damit die
  // Linie anschließt), darunter das Band P10–P90 — „so ungefähr“, keine
  // Scheingenauigkeit.
  if (fcRows.length) {
    const p50 = data.map((d, i) => (d.forecast ? d.p50 : (i === realCount - 1 ? Number(d.ct_kwh) : null)));
    const hasBand = fcRows.some((r) => r.p10 != null && r.p90 != null);
    datasets.push({
      label: 'Preisprognose',
      type: 'line',
      data: p50,
      borderColor: hexToRgba(chartPositive, 0.75),
      backgroundColor: 'transparent',
      borderWidth: 2,
      borderDash: [6, 4],
      pointRadius: 0,
      pointHoverRadius: 3,
      tension: 0,
      fill: false,
      spanGaps: false,
      yAxisID: 'y',
      order: 2
    });
    if (hasBand) {
      datasets.push({
        label: '',
        type: 'line',
        data: data.map((d) => (d.forecast ? d.p10 : null)),
        borderColor: 'transparent',
        backgroundColor: 'transparent',
        borderWidth: 0,
        pointRadius: 0,
        pointHoverRadius: 0,
        fill: false,
        spanGaps: false,
        yAxisID: 'y',
        order: 3
      });
      datasets.push({
        label: 'Prognose-Spanne',
        type: 'line',
        data: data.map((d) => (d.forecast ? d.p90 : null)),
        borderColor: 'transparent',
        backgroundColor: hexToRgba(chartPositive, 0.12),
        borderWidth: 0,
        pointRadius: 0,
        pointHoverRadius: 0,
        fill: '-1',
        spanGaps: false,
        yAxisID: 'y',
        order: 3
      });
    }
  }

  if (hasImport) {
    // Im Prognosebereich (Segmente, die in einer Prognose-Zeile enden) läuft
    // die Linie in derselben Farbe weiter, feiner gestrichelt und etwas
    // blasser. Eine Linie, ein Legenden-Eintrag: Ausblenden wirkt auf beides.
    // Prognose-Zeilen ohne Bezugspreis bleiben leer (keine Überbrückung).
    const importForecastColor = hexToRgba(chartImport, 0.5);
    const importSegKind = (segCtx) => priceChartImportSegmentKind(data, segCtx);
    datasets.push({
      label: 'Bezugspreis',
      type: 'line',
      data: importPrices,
      borderColor: chartImport + '90',
      borderWidth: 1.5,
      borderDash: [6, 4],
      pointRadius: 0,
      pointHoverRadius: 3,
      fill: false,
      spanGaps: true,
      segment: {
        borderDash: (segCtx) => (importSegKind(segCtx) === 'real' ? undefined : [3, 4]),
        borderColor: (segCtx) => {
          const kind = importSegKind(segCtx);
          if (kind === 'gap') return 'transparent';
          return kind === 'forecast' ? importForecastColor : undefined;
        }
      },
      yAxisID: 'y',
      order: 1
    });
    // Spanne P10/P90 der Bezugspreis-Prognose: zwei dünne, blassere Linien ohne
    // Füllung (das Börsen-Band bleibt die einzige Fläche). Keine Überbrückung
    // von Lücken (spanGaps: false); bei festem Preis gibt es keine Werte, also
    // keine Linien. Kein eigener Legenden-Eintrag: sie folgen „Bezugspreis“.
    const importBand = priceChartImportBandSeries(data);
    if (importBand.hi.some((v) => v !== null)) {
      const bandColor = hexToRgba(chartImport, 0.28);
      for (const [label, values] of [['Bezugspreis-Spanne unten', importBand.lo], ['Bezugspreis-Spanne oben', importBand.hi]]) {
        datasets.push({
          label,
          legendGroup: 'Bezugspreis',
          type: 'line',
          data: values,
          borderColor: bandColor,
          backgroundColor: 'transparent',
          borderWidth: 1,
          borderDash: [2, 3],
          pointRadius: 0,
          pointHoverRadius: 0,
          fill: false,
          spanGaps: false,
          yAxisID: 'y',
          order: 1
        });
      }
    }
  }

  if (hasSolarFc) {
    datasets.push({
      label: '☀ PV Forecast',
      type: 'line',
      data: solarFc,
      borderColor: fcColor,
      backgroundColor: fcColor + '18',
      borderWidth: 2,
      borderDash: [6, 3],
      pointRadius: 0,
      pointHoverRadius: 3,
      fill: true,
      spanGaps: false,
      yAxisID: 'kw',
      order: 0
    });
  }

  // VRM-Prognose overlay (independent of active model — lets users see Victron's
  // PV forecast even when the active source is solcast/pvlib/ML).
  let vrmFc = data.map(() => null);
  if (forecast && Array.isArray(forecast.vrmSolar) && forecast.vrmSolar.length > 1) {
    const vrmPoints = forecast.vrmSolar
      .map(p => ({ ts: Number(p.ts), kw: Number(p.w || 0) / 1000 }))
      .filter(p => Number.isFinite(p.ts))
      .sort((a, b) => a.ts - b.ts);
    if (vrmPoints.length >= 2) {
      vrmFc = data.map(d => {
        const ts = Number(d.ts);
        if (ts < vrmPoints[0].ts || ts > vrmPoints[vrmPoints.length - 1].ts) return null;
        for (let j = 0; j < vrmPoints.length - 1; j++) {
          if (ts >= vrmPoints[j].ts && ts <= vrmPoints[j + 1].ts) {
            const dt = vrmPoints[j + 1].ts - vrmPoints[j].ts || 1;
            const ratio = (ts - vrmPoints[j].ts) / dt;
            const v = vrmPoints[j].kw + ratio * (vrmPoints[j + 1].kw - vrmPoints[j].kw);
            return v > 0 ? v : null;
          }
        }
        return null;
      });
    }
  }
  // Show VRM-Prognose whenever any value is present (even 0 at night) so the
  // line is in the legend ready to receive daylight values without a page
  // reload.
  if (vrmFc.some(v => v != null)) {
    datasets.push({
      label: '☀ VRM-Prognose',
      type: 'line',
      data: vrmFc,
      borderColor: chartVrmCyan,
      backgroundColor: 'transparent',
      borderWidth: 1.5,
      borderDash: [3, 3],
      pointRadius: 0,
      pointHoverRadius: 3,
      fill: false,
      spanGaps: true,
      yAxisID: 'kw',
      order: 0
    });
  }

  // --- Consumption forecast (Lastvorhersage) ---
  if (forecast && Array.isArray(forecast.consumption) && forecast.consumption.length > 1) {
    const consFcRaw = forecast.consumption
      .map(p => ({ ts: new Date(p.ts).getTime(), kw: p.w / 1000 }))
      .sort((a, b) => a.ts - b.ts);
    const consFc = data.map(d => {
      const ts = Number(d.ts);
      if (consFcRaw.length < 2) return null;
      for (let j = 0; j < consFcRaw.length - 1; j++) {
        if (ts >= consFcRaw[j].ts && ts <= consFcRaw[j + 1].ts) {
          const ratio = (ts - consFcRaw[j].ts) / (consFcRaw[j + 1].ts - consFcRaw[j].ts);
          return consFcRaw[j].kw + ratio * (consFcRaw[j + 1].kw - consFcRaw[j].kw);
        }
      }
      return null;
    });
    if (consFc.some(v => v != null)) {
      datasets.push({
        label: '⚡ Lastvorhersage',
        type: 'line',
        data: consFc,
        borderColor: chartLoadDim,
        borderWidth: 1.5,
        borderDash: [4, 3],
        pointRadius: 0,
        pointHoverRadius: 3,
        fill: false,
        spanGaps: true,
        yAxisID: 'kw',
        order: 0
      });
    }
  }

  // --- Realised energy as stacked bars (T-0128b) ---
  // Christin: the past portion of the chart shows the SAME 7-flow stacking as the
  // Historie day-flow view (renderDayFlowStackedBars) — supply above zero (Solar
  // zum Verbrauch / zur Batterie / ins Netz, Batterie ins Netz), consumption +
  // charge below zero (Batterie zum Verbrauch, Netz zum Verbrauch, Netz zur
  // Batterie). Identical labels + colours so both pages read the same. Future
  // stays line-only (forecast overlays above). Energy per 15-min slot (kWh) →
  // average kW so the bars line up with the kW forecast lines.
  if (Array.isArray(historySlots) && historySlots.length > 0) {
    const slotMap = new Map(historySlots.map(s => [new Date(s.ts).getTime(), s]));
    const pastKw = (fn) => data.map(d => {
      const ts = Number(d.ts);
      if (!(ts < nowTs)) return null;          // future stays line-only
      const slot = slotMap.get(ts);
      if (!slot) return null;
      const v = fn(slot);
      return Number.isFinite(v) ? v : null;
    });
    const kw = (x) => Number(x || 0) * 4;       // kWh per 15min → kW average
    const posFlow = (key) => pastKw(s => Math.max(0, kw(s[key])));
    const negFlow = (key) => pastKw(s => -Math.max(0, kw(s[key])));
    // Same order + colours as history.js renderDayFlowStackedBars.
    const energyBars = [
      { label: 'Solar zum Verbrauch',    data: posFlow('solarDirectUseKwh'),   color: '#f5c451' },
      { label: 'Solar zur Batterie',     data: posFlow('solarToBatteryKwh'),   color: '#34d399' },
      { label: 'Solar ins Netz',         data: posFlow('solarToGridKwh'),      color: '#f59e0b' },
      { label: 'Batterie ins Netz',      data: posFlow('batteryToGridKwh'),    color: '#22d3ee' },
      { label: 'Batterie zum Verbrauch', data: negFlow('batteryDirectUseKwh'), color: '#67a5ff' },
      { label: 'Netz zum Verbrauch',     data: negFlow('gridDirectUseKwh'),    color: '#f472b6' },
      { label: 'Netz zur Batterie',      data: negFlow('gridToBatteryKwh'),    color: '#c084fc' }
    ];
    for (const b of energyBars) {
      if (!b.data.some(v => v != null)) continue;
      datasets.push({
        label: b.label,
        type: 'bar',
        data: b.data,
        backgroundColor: b.color,
        borderColor: b.color,
        borderWidth: 0,
        borderSkipped: false,
        barPercentage: 0.9,
        categoryPercentage: 1.0,
        stack: 'energie',
        yAxisID: 'energy',
        order: 10
      });
    }
  }

  // --- "Jetzt" annotation line ---
  // Find closest data index for the now line
  let nowIdx = 0;
  for (let i = 0; i < data.length; i++) {
    if (Number(data[i].ts) <= nowTs) nowIdx = i;
  }

  // --- Sunset / sunrise annotation lines (dynamic SOC-floor boundary) ---
  function findClosestDataIdx(tsMs) {
    if (tsMs == null || !Number.isFinite(tsMs)) return null;
    let best = null;
    let bestDiff = Infinity;
    for (let i = 0; i < data.length; i++) {
      const diff = Math.abs(Number(data[i].ts) - tsMs);
      if (diff < bestDiff) { bestDiff = diff; best = i; }
    }
    // Only use the index if the slot is within ±2h of the given timestamp
    return best !== null && bestDiff <= 2 * 3600000 ? best : null;
  }
  const sunsetIdx = sunTimes?.sunsetTs ? findClosestDataIdx(Date.parse(sunTimes.sunsetTs)) : null;
  const sunriseIdx = sunTimes?.sunriseTs ? findClosestDataIdx(Date.parse(sunTimes.sunriseTs)) : null;

  // --- Day-boundary annotation: vertical divider where slot day changes ---
  const dayBoundaryAnnotations = {};
  {
    const dayBoundaryColor = cssVarAlpha('--cyan', 0.55, 'rgba(52,219,255,0.55)');
    const dayBoundaryBg = cssVarAlpha('--cyan', 0.18, 'rgba(52,219,255,0.18)');
    for (let i = 1; i < data.length; i++) {
      const prev = data[i - 1]?.day;
      const cur = data[i]?.day;
      if (!prev || !cur || prev === cur) continue;
      const dayLabel = new Date(data[i].ts).toLocaleDateString('de-DE', { day: '2-digit', month: '2-digit' });
      dayBoundaryAnnotations[`dayBoundary_${i}`] = {
        type: 'line',
        xMin: i - 0.5,
        xMax: i - 0.5,
        borderColor: dayBoundaryColor,
        borderWidth: 1.5,
        borderDash: [4, 3],
        drawTime: 'beforeDatasetsDraw',
        label: {
          display: true,
          content: `→ ${dayLabel}`,
          position: 'start',
          backgroundColor: dayBoundaryBg,
          color: cssVar('--cyan', '#34dbff'),
          font: { size: 10, weight: 'bold' },
          padding: { top: 2, bottom: 2, left: 6, right: 6 },
          borderRadius: 4
        }
      };
    }
  }

  // --- Negative-price window annotations (box per contiguous segment) ---
  const negWindowFill = cssVarAlpha('--chart-negative', 0.12, 'rgba(239,68,68,0.12)');
  const negWindowBorder = cssVarAlpha('--chart-negative', 0.5, 'rgba(239,68,68,0.5)');
  const negWindowLabelBg = cssVarAlpha('--chart-negative', 0.78, 'rgba(239,68,68,0.78)');
  const negWindowAnnotations = {};
  {
    let segStart = null;
    const flush = (start, end) => {
      const startTs = Number(data[start].ts);
      const endTs = Number(data[end].ts) + 15 * 60 * 1000;
      const key = `negWindow_${start}`;
      negWindowAnnotations[key] = {
        type: 'box',
        xMin: start - 0.5,
        xMax: end + 0.5,
        backgroundColor: negWindowFill,
        borderColor: negWindowBorder,
        borderWidth: 1,
        drawTime: 'beforeDatasetsDraw',
        label: {
          display: true,
          content: `${fmtHm(startTs)}–${fmtHm(endTs)}`,
          position: { x: 'center', y: 'start' },
          backgroundColor: negWindowLabelBg,
          color: '#fff',
          font: { size: 10, weight: 'bold' },
          padding: { top: 2, bottom: 2, left: 6, right: 6 },
          borderRadius: 4
        }
      };
    };
    for (let i = 0; i < data.length; i++) {
      const ct = Number(data[i].ct_kwh);
      if (ct < 0) {
        if (segStart == null) segStart = i;
      } else if (segStart != null) {
        flush(segStart, i - 1);
        segStart = null;
      }
    }
    if (segStart != null) flush(segStart, data.length - 1);
  }

  // --- Schedule slot overlays as background bands (T-0128) ---
  // Replaces the old per-bar colouring: contiguous runs of Optimizer / Automatik
  // / Plan slots are drawn as tinted boxes behind the data, exactly like the
  // negative-price windows above.
  const slotOverlayAnnotations = {};
  {
    const overlayDefs = [
      { set: optimizerSlots, color: chartOptimizer, key: 'optSlot' },
      { set: automationSlots, color: chartAutomation, key: 'autoSlot' },
      { set: userSlots, color: chartUserSlot, key: 'userSlot' }
    ];
    for (const def of overlayDefs) {
      if (!def.set || def.set.size === 0) continue;
      let segStart = null;
      const flush = (start, end) => {
        slotOverlayAnnotations[`${def.key}_${start}`] = {
          type: 'box',
          xMin: start - 0.5,
          xMax: end + 0.5,
          backgroundColor: hexToRgba(def.color, 0.14),
          borderColor: hexToRgba(def.color, 0.5),
          borderWidth: 1,
          drawTime: 'beforeDatasetsDraw'
        };
      };
      for (let i = 0; i < data.length; i++) {
        if (def.set.has(Number(data[i].ts))) {
          if (segStart == null) segStart = i;
        } else if (segStart != null) { flush(segStart, i - 1); segStart = null; }
      }
      if (segStart != null) flush(segStart, data.length - 1);
    }
  }

  // --- kW-axis bounds: the energy bars are stacked, so the axis must span the
  // per-slot positive sum (PV+Import+Akku⁺) and negative sum (Last+Export+Akku⁻),
  // plus any forecast-line peak. ---
  const kwAxisBounds = (() => {
    const energieDs = datasets.filter(d => d.stack === 'energie');
    const kwLineDs = datasets.filter(d => d.yAxisID === 'kw' && d.stack !== 'energie');
    let posMax = 1;
    let negMin = 0;
    for (let i = 0; i < data.length; i++) {
      let pos = 0;
      let neg = 0;
      for (const d of energieDs) {
        const v = Number(d.data[i]);
        if (Number.isFinite(v)) { if (v >= 0) pos += v; else neg += v; }
      }
      if (pos > posMax) posMax = pos;
      if (neg < negMin) negMin = neg;
    }
    for (const d of kwLineDs) {
      for (const raw of d.data) {
        const v = Number(raw);
        if (Number.isFinite(v) && v > posMax) posMax = v;
      }
    }
    return { max: posMax * 1.15, min: negMin * 1.15 };
  })();

  // --- Chart.js config ---
  const config = {
    type: 'bar',
    data: { labels, datasets },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      layout: { padding: { top: 32, right: 8, bottom: 0, left: 0 } },
      interaction: {
        mode: 'index',
        intersect: false
      },
      plugins: {
        legend: {
          display: true,
          position: 'bottom',
          labels: {
            color: chartLabel,
            font: { size: 11 },
            usePointStyle: true,
            padding: 16,
            // Untere Kante des Prognose-Bands hat keinen eigenen Eintrag, die
            // Spannen-Linien des Bezugspreises (legendGroup) auch nicht.
            filter: (item, chartData) => !!item.text && !chartData?.datasets?.[item.datasetIndex]?.legendGroup
          },
          onClick: (_e, item, legend) => togglePriceChartLegend(legend.chart, item.datasetIndex)
        },
        tooltip: {
          enabled: false,
          external: (context) => {
            const tt = document.getElementById('tooltip');
            if (!tt) return;
            const { tooltip: tip } = context;
            if (tip.opacity === 0) { tt.style.display = 'none'; return; }
            const idx = tip.dataPoints?.[0]?.dataIndex;
            if (idx == null) { tt.style.display = 'none'; return; }
            const row = data[idx];
            if (!row) { tt.style.display = 'none'; return; }
            const parts = [fmtDmHm(row.ts)];
            if (row.forecast) {
              // Prognose: Börse und Bezug in ganzen Cent, mit Spanne — keine Scheingenauigkeit.
              parts.push(...priceForecastTooltipLines(row));
            } else {
              parts.push(`Börse: ${fmtCt(row.ct_kwh, 2)}`);
            }
            const comp = comparisonByTs.get(Number(row.ts));
            if (comp) {
              if (comp.importPriceCtKwh != null) parts.push(`Bezug: ${fmtCt(comp.importPriceCtKwh, 2)}`);
              if (comp.pvMarginCtKwh != null) parts.push(`PV Marge: ${fmtSignedCt(comp.pvMarginCtKwh)}`);
              if (comp.batteryMarginCtKwh != null) parts.push(`Akku: ${fmtSignedCt(comp.batteryMarginCtKwh)}`);
            }
            for (const dp of (tip.dataPoints || [])) {
              if (dp.dataset?.label?.includes('Forecast') && dp.raw != null) {
                parts.push(`PV Fc: ${Number(dp.raw).toFixed(1)} kW`);
              }
              // Realised-energy stacked bars (T-0128): show magnitude in kW.
              if (dp.dataset?.stack === 'energie' && dp.raw != null && Number(dp.raw) !== 0) {
                parts.push(`${dp.dataset.label}: ${Math.abs(Number(dp.raw)).toFixed(1)} kW`);
              }
            }
            // Zeilen als Text-Knoten (textContent), kein HTML aus Daten.
            tt.replaceChildren(...parts.map((p) => {
              const line = document.createElement('div');
              line.className = 'tooltip-row';
              line.textContent = p;
              return line;
            }));
            tt.style.display = 'block';
            // 20px-Offset zur ECHTEN Maus (Operator-Wunsch). Fällt auf das
            // Chart-Caret zurück, falls noch keine Cursor-Position bekannt ist.
            // Flip nach links/oben + Clamp am Viewport, damit der Tooltip nie
            // abdriftet (vorher klebte er ganz unten).
            const cv = context.chart.canvas;
            const rect = cv.getBoundingClientRect();
            // PRIMÄR: echte Cursorposition (clientX/Y vom mousemove-Listener) — jetzt
            // korrekt, da #tooltip an <body> hängt (position:fixed = Viewport). Das
            // daten-gemittelte Caret (driftet zu den Energie-Balken) nur als Fallback,
            // falls noch keine Cursorposition bekannt ist.
            const ptr = cv._lastPointer;
            const px = ptr ? ptr.x : (rect.left + tip.caretX);
            const py = ptr ? ptr.y : (rect.top + tip.caretY);
            const OFF = 8;  // direkt neben dem Cursor (Operator: 20 war zu weit weg)
            const vw = window.innerWidth, vh = window.innerHeight;
            const tw = tt.offsetWidth, th = tt.offsetHeight;
            let left = px + OFF;
            if (left + tw + 8 > vw) left = px - OFF - tw;   // nach links spiegeln
            left = Math.max(8, Math.min(left, vw - tw - 8));
            let top = py + OFF;
            if (top + th + 8 > vh) top = py - OFF - th;       // nach oben spiegeln
            top = Math.max(8, Math.min(top, vh - th - 8));
            tt.style.left = left + 'px';
            tt.style.top = top + 'px';
          }
        },
        annotation: {
          annotations: {
            ...(fcRows.length ? {
              priceForecastZone: {
                type: 'box',
                xMin: realCount - 0.5,
                xMax: data.length - 0.5,
                backgroundColor: hexToRgba(chartAxis, 0.06),
                borderWidth: 0,
                drawTime: 'beforeDatasetsDraw',
                label: {
                  display: true,
                  content: 'Prognose',
                  position: { x: 'start', y: 'start' },
                  color: chartLabel,
                  font: { size: 10 }
                }
              }
            } : {}),
            ...slotOverlayAnnotations,
            ...dayBoundaryAnnotations,
            ...negWindowAnnotations,
            nowLine: {
              type: 'line',
              xMin: nowIdx,
              xMax: nowIdx,
              borderColor: chartNow,
              borderWidth: 2.5,
              borderDash: [],
              label: {
                display: true,
                content: 'JETZT',
                position: 'start',
                yAdjust: -2,
                backgroundColor: chartNow,
                color: '#0a0f1e',
                font: { weight: 'bold', size: 12, family: 'JetBrains Mono, monospace' },
                padding: { top: 4, bottom: 4, left: 8, right: 8 },
                borderRadius: 4
              }
            },
            ...(sunsetIdx != null ? {
              sunsetLine: {
                type: 'line',
                xMin: sunsetIdx,
                xMax: sunsetIdx,
                borderColor: chartSunset,
                borderWidth: 2,
                borderDash: [5, 4],
                label: {
                  display: true,
                  content: '🌇 Sonnenuntergang',
                  position: 'end',
                  yAdjust: -2,
                  backgroundColor: cssVar('--orange', '#f59e0b'),
                  color: '#0a0f1e',
                  font: { size: 11, weight: 'bold', family: 'JetBrains Mono, monospace' },
                  padding: { top: 3, bottom: 3, left: 7, right: 7 },
                  borderRadius: 4
                }
              }
            } : {}),
            ...(sunriseIdx != null ? {
              sunriseLine: {
                type: 'line',
                xMin: sunriseIdx,
                xMax: sunriseIdx,
                borderColor: chartSunrise,
                borderWidth: 2,
                borderDash: [5, 4],
                label: {
                  display: true,
                  content: '🌅 Sonnenaufgang',
                  position: 'end',
                  yAdjust: -2,
                  backgroundColor: cssVar('--yellow', '#facc15'),
                  color: '#0a0f1e',
                  font: { size: 11, weight: 'bold', family: 'JetBrains Mono, monospace' },
                  padding: { top: 3, bottom: 3, left: 7, right: 7 },
                  borderRadius: 4
                }
              }
            } : {})
          }
        },
        zoom: {
          pan: {
            enabled: true,
            mode: 'x',
            modifierKey: 'shift'
          },
          zoom: {
            wheel: { enabled: true, modifierKey: null },
            pinch: { enabled: true },
            drag: { enabled: false },
            mode: 'x'
          },
          limits: {
            x: { minRange: 4 }
          }
        }
      },
      scales: {
        x: {
          type: 'category',
          stacked: true,
          ticks: {
            color: chartAxis,
            font: { size: 10 },
            maxRotation: 0,
            autoSkip: false,
            callback: function(value) {
              const d = data[value];
              if (!d) return null;
              const date = new Date(d.ts);
              if (date.getMinutes() !== 0) return null;
              const h = date.getHours();
              if (data.length > 100 && h % 2 !== 0) return null;
              // Schmale Anzeige (Handy): nur alle 4 bzw. 6 Stunden, sonst überlappen die Uhrzeiten.
              const chartWidth = this?.chart?.width || 0;
              if (chartWidth > 0 && chartWidth < 520 && h % (data.length > 100 ? 6 : 4) !== 0) return null;
              return date.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit', hour12: false });
            }
          },
          grid: { color: chartGrid, lineWidth: 1 }
        },
        y: {
          position: 'left',
          title: { display: true, text: 'ct/kWh', color: chartAxis, font: { size: 11 } },
          ticks: { color: chartAxis, font: { size: 10 } },
          grid: { color: chartGrid, lineWidth: 1 },
          beginAtZero: true
        },
        kw: {
          position: 'right',
          display: datasets.some(d => d.yAxisID === 'kw'),
          title: { display: true, text: 'kW', color: fcColor, font: { size: 11 } },
          ticks: { color: fcColor + '90', font: { size: 10 } },
          grid: { display: false },
          min: kwAxisBounds.min,
          max: kwAxisBounds.max
        },
        // Hidden axis for the stacked realised-energy bars (T-0128). Shares the
        // exact min/max of the visible 'kw' axis so a value sits at the same
        // pixel on both — the energy bars and the forecast lines stay aligned.
        energy: {
          position: 'right',
          stacked: true,
          display: false,
          min: kwAxisBounds.min,
          max: kwAxisBounds.max
        }
      }
    }
  };

  // Set canvas container height
  container.style.height = '380px';

  // x-scale helper: half the category width in pixels (for full-height bands
  // now that the price is a line, not bars).
  const halfCategoryPx = (chart) => {
    const xScale = chart.scales.x;
    if (!xScale) return 0;
    if (data.length > 1) return Math.abs(xScale.getPixelForValue(1) - xScale.getPixelForValue(0)) / 2;
    return (chart.chartArea.right - chart.chartArea.left) / 2;
  };

  // Negative zone plugin - highlights negative-price time slots with a full-height
  // red tint and draws a dashed zero line when negative values are visible.
  const negativeZonePlugin = {
    id: 'negativeZone',
    beforeDatasetsDraw(chart) {
      const yScale = chart.scales.y;
      const xScale = chart.scales.x;
      const ctx = chart.ctx;
      const { top, bottom, left, right } = chart.chartArea;
      if (!xScale) return;

      // Full-height red tint behind each negative-price slot (x-scale based,
      // since the price is now a line rather than per-slot bars).
      const halfW = halfCategoryPx(chart);
      ctx.save();
      ctx.fillStyle = chartNegativeTint;
      for (let i = 0; i < data.length; i++) {
        if (Number(data[i]?.ct_kwh) < 0) {
          const cx = xScale.getPixelForValue(i);
          ctx.fillRect(cx - halfW, top, halfW * 2, bottom - top);
        }
      }
      ctx.restore();

      // Dashed zero line when negative values exist
      if (yScale && yScale.min < 0) {
        const zeroPixel = yScale.getPixelForValue(0);
        if (zeroPixel < bottom) {
          ctx.save();
          ctx.strokeStyle = chartNegativeRule;
          ctx.lineWidth = 1;
          ctx.setLineDash([4, 4]);
          ctx.beginPath();
          ctx.moveTo(left, zeroPixel);
          ctx.lineTo(right, zeroPixel);
          ctx.stroke();
          ctx.restore();
        }
      }
    }
  };

  // Selection overlay plugin - draws full-height highlight bands over the
  // selected slots (x-scale based, works for future slots that have no bars).
  const selectionHighlightPlugin = {
    id: 'selectionHighlight',
    afterDatasetsDraw(chart) {
      const selected = new Set(getSelectedChartIndices());
      if (!selected.size) return;
      const xScale = chart.scales.x;
      if (!xScale) return;
      const ctx = chart.ctx;
      const { top, bottom } = chart.chartArea;
      const halfW = halfCategoryPx(chart);
      // Dim all non-selected slots
      ctx.save();
      ctx.fillStyle = chartSelectionDim;
      for (let i = 0; i < data.length; i++) {
        if (!selected.has(i)) {
          const cx = xScale.getPixelForValue(i);
          ctx.fillRect(cx - halfW, top, halfW * 2, bottom - top);
        }
      }
      ctx.restore();
      // Outline the selected slots
      ctx.save();
      ctx.strokeStyle = chartSelectionStroke;
      ctx.lineWidth = 2;
      for (let i = 0; i < data.length; i++) {
        if (selected.has(i)) {
          const cx = xScale.getPixelForValue(i);
          ctx.strokeRect(cx - halfW, top, halfW * 2, bottom - top);
        }
      }
      ctx.restore();
    }
  };
  config.plugins = [negativeZonePlugin, selectionHighlightPlugin, ...(config.plugins || [])];

  priceChartInstance = new Chart(canvas, config);

  // Restore legend hidden state from previous chart instance
  if (prevHiddenDatasets.size) {
    priceChartInstance.data.datasets.forEach((ds, i) => {
      // Gruppen-Datensätze (Spannen-Linien) folgen ihrem Eintrag — auch wenn
      // sie beim letzten Zeichnen noch nicht da waren.
      if (prevHiddenDatasets.has(ds.label) || (ds.legendGroup && prevHiddenDatasets.has(ds.legendGroup))) {
        priceChartInstance.getDatasetMeta(i).hidden = true;
      }
    });
    priceChartInstance.update('none');
  }

  // --- Pointer-based slot selection (works on touch + mouse) ---
  // touch-action:none lets us own all pointer gestures inside the chart;
  // otherwise the browser intercepts taps as scroll/zoom on mobile.
  canvas.style.touchAction = 'none';

  canvas.addEventListener('pointerleave', () => {
    const tt = document.getElementById('tooltip');
    if (tt) tt.style.display = 'none';
  });

  canvas.addEventListener('pointerdown', (e) => {
    if (e.shiftKey) return; // shift+drag = pan (let zoom plugin handle it)
    const elements = priceChartInstance.getElementsAtEventForMode(e, 'index', { intersect: false }, false);
    if (!elements.length) return;
    const idx = elements[0].index;
    if (idx < 0 || idx >= data.length) return;
    if (data[idx]?.forecast) return; // Prognose: nicht auswählbar
    // Capture so we keep getting pointermove/up even if finger leaves canvas
    try { canvas.setPointerCapture(e.pointerId); } catch { /* unsupported */ }
    e.preventDefault();
    e.stopPropagation();
    chartSelectionState.pointerDown = true;
    chartSelectionState.activePointerId = e.pointerId;
    chartSelectionState.anchorIndex = idx;
    chartSelectionState.didDrag = false;
    chartSelectionState.hoveredIndex = idx;
    // Remember pre-click state for tap-to-toggle behaviour
    const ts = Number(data[idx]?.ts);
    chartSelectionState.anchorWasSelected = chartSelectionState.selectedTimestamps?.has(ts) || false;
    chartSelectionState.anchorPriorSelectionSize = chartSelectionState.selectedTimestamps?.size || 0;
    setChartSelection(data, [idx]);
  });

  canvas.addEventListener('pointermove', (e) => {
    if (e.shiftKey) return;
    const elements = priceChartInstance.getElementsAtEventForMode(e, 'index', { intersect: false }, false);
    if (!elements.length) return;
    const idx = elements[0].index;
    if (idx < 0 || idx >= data.length) return;
    if (data[idx]?.forecast) return; // Prognose: nicht auswählbar
    chartSelectionState.hoveredIndex = idx;
    if (chartSelectionState.pointerDown && chartSelectionState.anchorIndex != null) {
      e.preventDefault();
      chartSelectionState.didDrag = chartSelectionState.didDrag || idx !== chartSelectionState.anchorIndex;
      setChartSelection(data, buildChartSelectionRange(chartSelectionState.anchorIndex, idx));
    }
  });

  const endPointer = (e) => {
    if (!chartSelectionState.pointerDown) return;
    // Tap-to-toggle: a click/tap (no drag) on the sole selected slot deselects it.
    if (
      !chartSelectionState.didDrag &&
      chartSelectionState.anchorWasSelected &&
      chartSelectionState.anchorPriorSelectionSize === 1
    ) {
      clearChartSelection();
    }
    chartSelectionState.pointerDown = false;
    chartSelectionState.anchorWasSelected = false;
    chartSelectionState.anchorPriorSelectionSize = 0;
    if (e && e.pointerId != null) {
      try { canvas.releasePointerCapture(e.pointerId); } catch { /* ignore */ }
    }
    chartSelectionState.activePointerId = null;
  };
  canvas.addEventListener('pointerup', endPointer);
  canvas.addEventListener('pointercancel', endPointer);

  // Double-tap to reset zoom (Hammer.js dblclick works on touch via chartjs-plugin-zoom)
  canvas.addEventListener('dblclick', () => {
    if (priceChartInstance) priceChartInstance.resetZoom();
  });
}

function resolveDvControlIndicators(status) {
  const dcReadback = status.victron?.feedExcessDcPv;
  const acReadback = status.victron?.dontFeedExcessAcPv;
  if (dcReadback != null || acReadback != null) {
    return {
      dc: {
        text: dcReadback == null ? '-' : (Number(dcReadback) === 1 ? 'EIN' : 'AUS'),
        tone: dcReadback == null ? undefined : (Number(dcReadback) === 1 ? 'ok' : 'off')
      },
      ac: {
        text: acReadback == null ? '-' : (Number(acReadback) === 1 ? 'Ja' : 'Nein'),
        tone: acReadback == null ? undefined : (Number(acReadback) === 1 ? 'off' : 'ok')
      }
    };
  }

  const dvc = status.ctrl?.dvControl;
  if (!dvc) return { dc: { text: '-', tone: undefined }, ac: { text: '-', tone: undefined } };

  const dcOk = dvc.feedExcessDcPv?.ok;
  const acOk = dvc.dontFeedExcessAcPv?.ok;
  return {
    dc: {
      text: dcOk != null ? (dvc.feedIn ? 'EIN' : 'AUS') : '-',
      tone: dcOk != null ? (dvc.feedIn ? 'ok' : 'off') : undefined
    },
    ac: {
      text: acOk != null ? (dvc.feedIn ? 'Nein' : 'Ja') : '-',
      tone: acOk != null ? (dvc.feedIn ? 'ok' : 'off') : undefined
    }
  };
}

function createMinSocPendingState({ currentReadback, submittedValue, submittedAt = Date.now() }) {
  return {
    previousReadback: currentReadback,
    targetValue: submittedValue,
    submittedAt
  };
}

function resolveMinSocPendingState({ pendingState, readbackValue }) {
  if (!pendingState) return null;
  if (readbackValue == null) return pendingState;
  if (readbackValue === pendingState.targetValue) return null;
  if (readbackValue !== pendingState.previousReadback) return null;
  return pendingState;
}

function computeMinSocRenderState({ readbackValue, pendingState }) {
  const nextPendingState = resolveMinSocPendingState({ pendingState, readbackValue });
  return {
    pendingState: nextPendingState,
    shouldBlink: Boolean(nextPendingState)
  };
}

// M9: reine Anzeige-Logik der Akku-Kachel für zwei Sungrow-WR (testbar, ohne DOM). Liefert die anzuzeigenden
// Zeichenketten; der Renderer setzt sie per textContent. socBig = echter System-SoC (energyBalance.battery.socPct),
// nie der gemeldete fensterrelative Wert; Grid-Setpoint aus ctrl.sungrowEms.target (bzw. schedule.active), nicht
// victron.gridSetpointW (bei Sungrow null); wirksame Grenze real; Statusworte deutsch.
function computeSungrowBatteryView(status) {
  const s = status || {};
  const sec = s.sungrowSecond;
  if (!sec) return { isSungrow: false };
  const vic = s.victron || {};
  const dev = vic.device || {};
  const ems = s.sungrowEms;
  const split = ems && ems.decision && ems.decision.split;
  const eb = s.energyBalance && s.energyBalance.battery;
  const fin = (v) => v != null && v !== '' && Number.isFinite(Number(v));
  const deNum = (v, d = 1) => (fin(v) ? Number(v).toLocaleString('de-DE', { maximumFractionDigits: d }) : null);
  const realSoc = (rep, mn, mx) => {
    if (!fin(rep)) return null;
    const r = Number(rep);
    if (!fin(mn) || !fin(mx) || Number(mx) <= Number(mn)) return Math.max(0, Math.min(100, r));
    return Math.max(0, Math.min(100, Number(mn) + (r * (Number(mx) - Number(mn))) / 100));
  };
  const realSys = eb && fin(eb.socPct) ? Number(eb.socPct) : null;
  const reported = fin(vic.soc) ? Number(vic.soc) : null;
  const floor = eb && fin(eb.minSocPct) ? Number(eb.minSocPct) : null;
  const devMin = fin(dev.minSocPctDevice) ? Number(dev.minSocPctDevice) : null;
  const marks = [];
  if (devMin != null) marks.push(`Geräte-Untergrenze ${deNum(devMin, 0)} %`);
  if (floor != null) marks.push(`DVhub-Boden ${deNum(floor)} %`);
  const spW = ems && ems.target && fin(ems.target.setpointW) ? Number(ems.target.setpointW)
    : (fin(s.schedule && s.schedule.active && s.schedule.active.gridSetpointW && s.schedule.active.gridSetpointW.value) ? Number(s.schedule.active.gridSetpointW.value) : null);
  const spSrc = (ems && ems.target && ems.target.source) || (s.schedule && s.schedule.active && s.schedule.active.gridSetpointW && s.schedule.active.gridSetpointW.source) || null;
  const srcDe = { default: 'Standard', schedule: 'Zeitplan', rule: 'Zeitplan', eos: 'EOS', forecast_optimizer: 'EOS', eos_grid_hold: 'EOS', api_manual_write: 'Hand' };
  const wrLine = (real, powerW, shareW, emergency) => {
    const parts = [real == null ? 'SoC –' : `SoC ${deNum(real)} %`];
    if (fin(powerW)) { const p = Number(powerW); parts.push(p > 0 ? `lädt ${Math.round(p)} W` : p < 0 ? `entlädt ${Math.round(-p)} W` : '0 W'); }
    if (fin(shareW)) parts.push(`Anteil ${Math.round(Number(shareW))} W`);
    if (emergency) parts.push('Notladung');
    return parts.join(' · ');
  };
  const effW = (d, b) => { const c = [Number(d), Number(b)].filter((x) => Number.isFinite(x) && x > 0); return c.length ? Math.min(...c) : null; };
  // M24: woher der Minimum-SoC kommt. Puffer 0 → „(Gerät)"; Gerät + Puffer → „(Gerät 10 % + Puffer 1 %)"; liegt der
  // harte Boden höher → „(DVhub-Boden, Gerät 10 %)". Ohne Pufferangabe (älterer Stand) wie bisher „(Gerät … + Puffer)".
  const minSocSourceText = (fl, dm, buf) => {
    if (dm == null) return '';
    const same = (a, b) => Math.abs(Number(a) - Number(b)) < 0.05;
    if (!fin(buf)) return same(fl, dm) ? ' (Gerät)' : ` (Gerät ${deNum(dm, 0)} % + Puffer)`;
    if (same(fl, dm + Number(buf))) return Number(buf) > 0 ? ` (Gerät ${deNum(dm, 0)} % + Puffer ${deNum(buf)} %)` : ' (Gerät)';
    return ` (DVhub-Boden, Gerät ${deNum(dm, 0)} %)`;
  };
  const sOnline = sec.online === true;
  // Codex 2c6c70d0 (P2): der Boden nimmt wie die EOS-Planung die HÖHERE Geräte-Untergrenze beider WR (Slave nur, wenn
  // erreichbar und aggregiert) — die Herkunft „(Gerät …)" muss dieselbe Grenze vergleichen.
  const slaveDevMin = sOnline && sec.aggregate !== false && fin(sec.minSocPctDevice) ? Number(sec.minSocPctDevice) : null;
  // Codex 50deb8d3/4fc6e8da (P2): bevorzugt die Angabe aus energyBalance.battery — je Status frisch, dieselben Eingänge
  // wie der angezeigte Boden (der EMS-Status kann bei ruhender Steuerung veraltet sein); sonst lokal geschätzt.
  const devMinEff = eb && fin(eb.deviceMinSocPct) ? Number(eb.deviceMinSocPct)
    : (devMin != null && slaveDevMin != null ? Math.max(devMin, slaveDevMin) : (devMin != null ? devMin : slaveDevMin));
  const floorBuffer = eb && fin(eb.floorBufferPct) ? Number(eb.floorBufferPct) : (ems ? ems.socFloorBufferPct : null);
  const mReal = realSoc(vic.sungrowMasterSocPct != null ? vic.sungrowMasterSocPct : vic.soc, dev.minSocPctDevice, dev.maxSocPctDevice);
  const sReal = sOnline ? realSoc(sec.socPct, sec.minSocPctDevice, sec.maxSocPctDevice) : null;
  const mDis = effW(dev.maxDischargeWDevice, dev.bdcRatedW);
  const sDis = sOnline ? effW(sec.maxDischargeWDevice, sec.bdcRatedW) : null;
  const maxDischarge = (mDis != null || sDis != null) ? `${deNum(((mDis || 0) + (sDis || 0)) / 1000, 1)} kW (Summe beider WR)` : null;
  return {
    isSungrow: true,
    socBig: realSys != null ? `${deNum(realSys)} %` : null,
    socReported: reported != null ? `Sungrow-Anzeige ${deNum(reported)} %` : null,
    socBarPct: realSys != null ? Math.max(0, Math.min(100, realSys)) : null,
    socMid: realSys != null ? `SoC ${deNum(realSys)} %` : null,
    marks: marks.join(' · '),
    gridSetpoint: spW == null ? '–' : `${Math.round(spW)} W${spSrc ? ` (${srcDe[spSrc] || spSrc})` : ''}`,
    minSoc: floor != null ? `${deNum(floor)} %${minSocSourceText(floor, devMinEff, floorBuffer)}` : null,
    master: wrLine(mReal, vic.sungrowMasterBatteryW != null ? vic.sungrowMasterBatteryW : vic.batteryPowerW, split ? split.masterW : null, vic.emergencyCharge === true),
    slave: sOnline ? wrLine(sReal, sec.batteryPowerW, split ? split.slaveW : null, sec.emergencyCharge === true) : 'Nicht erreichbar',
    maxDischarge,
  };
}

function syncMinSocEditorPreview(value) {
  const numericValue = Number(value);
  const preview = document.getElementById('minSocEditorValue');
  if (!preview) return;
  preview.textContent = Number.isFinite(numericValue) ? `${Math.round(numericValue)} %` : '-';
}

function syncMinSocEditorFromReadback(value) {
  const slider = document.getElementById('minSocSlider');
  if (!slider) return;
  const fallbackValue = Number(slider.value);
  const normalizedValue = Number.isFinite(Number(value))
    ? Math.round(Number(value) / 5) * 5
    : (Number.isFinite(fallbackValue) ? Math.round(fallbackValue / 5) * 5 : 20);
  slider.value = String(normalizedValue);
  syncMinSocEditorPreview(normalizedValue);
}

function setMinSocEditorOpen(isOpen) {
  dashboardState.minSocEditorOpen = Boolean(isOpen);
  const row = document.getElementById('minSocRow');
  const editor = document.getElementById('minSocEditor');
  if (row) row.setAttribute('aria-expanded', dashboardState.minSocEditorOpen ? 'true' : 'false');
  if (editor) editor.hidden = !dashboardState.minSocEditorOpen;
}

function openMinSocEditor() {
  syncMinSocEditorFromReadback(dashboardState.lastMinSocReadback);
  setMinSocEditorOpen(true);
}

function closeMinSocEditor() {
  setMinSocEditorOpen(false);
}

function toggleMinSocEditor() {
  if (dashboardState.minSocEditorOpen) {
    closeMinSocEditor();
    return;
  }
  openMinSocEditor();
}

function handleMinSocRowKeydown(event) {
  if (!event) return;
  if (event.key !== 'Enter' && event.key !== ' ') return;
  event.preventDefault();
  toggleMinSocEditor();
}

function applyMinSocPendingVisualState(shouldBlink) {
  document.getElementById('minSoc')?.classList.toggle('min-soc-pending', Boolean(shouldBlink));
}

async function submitMinSocUpdate({ sliderValue, currentReadback, apiFetchImpl = apiFetch }) {
  const parsed = readRequiredNumberInput(sliderValue, 'Min SOC');
  if (!parsed.ok) return { ok: false, error: parsed.error };
  const value = parsed.value;
  const request = {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ target: 'minSocPct', value })
  };
  const response = await apiFetchImpl('/api/control/write', request);
  const payload = await response.json();
  if (!response.ok || !payload.ok) {
    return { ok: false, error: `MinSOC Write Fehler: ${payload.error || response.status}` };
  }
  return {
    ok: true,
    closeEditor: true,
    pendingState: createMinSocPendingState({ currentReadback, submittedValue: value }),
    request
  };
}

async function handleMinSocSubmit() {
  const slider = document.getElementById('minSocSlider');
  const outcome = await submitMinSocUpdate({
    sliderValue: slider?.value,
    currentReadback: dashboardState.lastMinSocReadback
  });
  if (!outcome.ok) {
    setControlMsg(outcome.error, true);
    return;
  }
  dashboardState.pendingMinSocWrite = outcome.pendingState;
  closeMinSocEditor();
  setControlMsg(`Min SOC geschrieben: ${outcome.pendingState.targetValue} %`);
  await requestDashboardRefresh();
}

// === T-0118: Max-Discharge (reg 2704) live readback + inline editor ===========
// Mirrors the Min-SOC row pattern. The value is the AC discharge cap (Akku->Haus):
// -1 = unbegrenzt, 0 = Hold (no discharge), positive = cap in W. Caps how much the
// battery may contribute to house load — too low forces grid import during PV dips.
function formatMaxDischarge(value) {
  if (value == null) return '-';
  const n = Number(value);
  if (!Number.isFinite(n)) return '-';
  if (n < 0) return 'unbegrenzt';
  if (n === 0) return 'Hold (0 W)';
  if (n >= 1000) return `${(n / 1000).toLocaleString('de-DE', { maximumFractionDigits: 1 })} kW`;
  return `${n} W`;
}

function setMaxDischargeEditorOpen(isOpen) {
  dashboardState.maxDischargeEditorOpen = Boolean(isOpen);
  const row = document.getElementById('maxDischargeRow');
  const editor = document.getElementById('maxDischargeEditor');
  if (row) row.setAttribute('aria-expanded', dashboardState.maxDischargeEditorOpen ? 'true' : 'false');
  if (editor) editor.hidden = !dashboardState.maxDischargeEditorOpen;
}

function openMaxDischargeEditor() {
  const input = document.getElementById('maxDischargeInput');
  const rb = dashboardState.lastMaxDischargeReadback;
  if (input && rb != null && Number.isFinite(Number(rb))) input.value = String(Number(rb));
  setMaxDischargeEditorOpen(true);
}

function closeMaxDischargeEditor() {
  setMaxDischargeEditorOpen(false);
}

function toggleMaxDischargeEditor() {
  if (dashboardState.maxDischargeEditorOpen) {
    closeMaxDischargeEditor();
    return;
  }
  openMaxDischargeEditor();
}

function handleMaxDischargeRowKeydown(event) {
  if (!event) return;
  if (event.key !== 'Enter' && event.key !== ' ') return;
  event.preventDefault();
  toggleMaxDischargeEditor();
}

async function submitMaxDischargeUpdate({ rawValue, apiFetchImpl = apiFetch }) {
  const parsed = readRequiredNumberInput(rawValue, 'Max Entladung');
  if (!parsed.ok) return { ok: false, error: parsed.error };
  const value = parsed.value;
  // Operator sanity check — mirrors manualWriteMaxDischarge: typos above the
  // inverter's typical rating get a confirm. -1 / 0 / normal caps pass silently.
  if (value > 15000 && typeof window !== 'undefined' && typeof window.confirm === 'function') {
    const proceed = window.confirm(`Max Entladung auf ${value} W setzen? Wert liegt über typischer Wechselrichter-Größe — Tippfehler?`);
    if (!proceed) return { ok: false, error: null, cancelled: true };
  }
  const request = {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ target: 'maxDischargeW', value })
  };
  const response = await apiFetchImpl('/api/control/write', request);
  const payload = await response.json();
  if (!response.ok || !payload.ok) {
    return { ok: false, error: `Max-Entladung Write Fehler: ${payload.error || response.status}` };
  }
  return { ok: true, value };
}

async function handleMaxDischargeSubmit() {
  const input = document.getElementById('maxDischargeInput');
  const outcome = await submitMaxDischargeUpdate({ rawValue: input?.value });
  if (!outcome.ok) {
    if (outcome.error) setControlMsg(outcome.error, true);
    return;
  }
  closeMaxDischargeEditor();
  setControlMsg(`Max Entladung geschrieben: ${formatMaxDischarge(outcome.value)}`);
  await requestDashboardRefresh();
}

// Review 2026-06-10 (B7 Lösung 2): persistenter, unübersehbarer Banner solange
// der Support-Tunnel offen ist. Quelle: /api/status.supportTunnel (3s-Poll) —
// erscheint im Leitstand, egal von wo der Tunnel geöffnet wurde.
function renderSupportTunnelBanner(st) {
  let el = document.getElementById('supportTunnelBanner');
  if (!st || !st.open) { if (el) el.remove(); return; }
  if (!el) {
    el = document.createElement('div');
    el.id = 'supportTunnelBanner';
    el.className = 'support-tunnel-banner';
    document.body.prepend(el);
  }
  const mins = st.ttlRemainingSec != null ? Math.max(0, Math.round(st.ttlRemainingSec / 60)) : null;
  // Aufgabe 10: vor Ablauf warnen — ≤ 5 min Restzeit hebt das Banner hervor.
  const soon = st.expiringSoon === true;
  el.classList.toggle('support-tunnel-banner-soon', soon);
  // Fern-Support-Protokoll (2026-11-04): Token-, Kopplungs- und
  // Sicherheitsänderungen seit dem Öffnen gleich im Banner.
  const changes = Array.isArray(st.recentChanges) ? st.recentChanges : [];
  const changeText = changes.length
    ? ' Zuletzt geändert: ' + changes.map((c) => {
      const d = new Date(c.ts);
      const hhmm = Number.isFinite(d.getTime()) ? d.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' }) : '';
      return `${c.label || c.kind}${hhmm ? ` (${hhmm})` : ''}`;
    }).join(', ') + '.'
    : '';
  const ttlText = mins != null
    ? (soon ? `, schließt bald automatisch (~${mins} min)` : `, schließt automatisch in ~${mins} min`)
    : '';
  el.textContent = (soon ? '⏳' : '🔓') + ' Support-Tunnel aktiv — Fernzugriff für den Support möglich'
    + ttlText + '.' + changeText + ' Alle Aktionen und Schließen: Einstellungen → Fern-Support.';
}

// Gescheiterter Druck auf Not-Halt oder Fortsetzen: steht direkt unter dem Knopf und im Banner, neben den Hinweisen zum Not-Halt
// selbst; controlMsg allein ist in der Ansicht „Einfach“ ausgeblendet (30.12.2026).
let emergencyActive = false;
let emergencyWanted = null;
function showEmergencyError(text) {
  for (const id of ['emergencyStopError', 'emergencyStopBannerError']) {
    const el = document.getElementById(id);
    if (el) { el.textContent = text; el.hidden = !text; }
  }
}
// before: Stand der Box beim Druck. Hat die Abfrage den gewünschten Stand inzwischen bestätigt, kam der Druck an.
function emergencyFailed(what, before, reason, then) {
  const wanted = what === 'Not-Halt';
  if (before !== wanted && emergencyActive === wanted) return;
  emergencyWanted = wanted;
  setControlMsg(`${what} fehlgeschlagen: ${reason}`, true);
  showEmergencyError(`${what} nicht bestätigt (${new Date().toLocaleTimeString('de-DE')}): ${String(reason).replace(/\.$/, '')}. ${then}`);
}
// fetch meldet fehlendes Netz als TypeError, der Wortlaut hängt vom Browser ab.
function noAnswerText(e) { return e.name === 'TypeError' ? 'keine Antwort von der DVhub-Box' : e.message; }
const STOP_AGAIN = 'DVhub steuert vielleicht weiter. Bitte noch einmal drücken.';
const RESUME_AGAIN = 'Bitte noch einmal drücken.';

// T-0099 NOT-HALT: sticky Banner solange der Not-Halt aktiv ist (Quelle:
// /api/status.emergencyStop, 3s-Poll) + Button-Zustand in der Steuerung-Karte.
// Der Banner bekommt seinen Resume-Button einmalig beim Erstellen — der Poll
// aktualisiert nur den Text-Span (kein Listener-Verlust durch re-render).
function renderEmergencyStop(es, eebus) {
  const active = !!(es && es.active);
  if (active !== emergencyActive && active === emergencyWanted) showEmergencyError('');
  emergencyActive = active;
  window.DVhubCommon?.setNotHalt?.(es);
  // Fable R2 P2-6 (Christin 10.11.2026: so gewollt, „als ob aus“): DVhubs
  // Herzschlag zu den EEBUS-Geräten endet im Not-Halt — sie gehen nach kurzer
  // Zeit in ihren eigenen Rückfallbetrieb, genau wie bei ausgeschaltetem DVhub.
  const eebusNote = eebus && eebus.enabled
    ? ' EEBUS-Geräte (z. B. Wärmepumpe, Wallbox) gehen nach kurzer Zeit in ihren eigenen Rückfallbetrieb (Failsafe-Wert des Geräts) — wie bei ausgeschaltetem DVhub.'
    : '';
  const stopBtn = document.getElementById('emergencyStopBtn');
  const resumeBtn = document.getElementById('emergencyResumeBtn');
  const meta = document.getElementById('emergencyStopMeta');
  if (stopBtn) stopBtn.hidden = active;
  if (resumeBtn) resumeBtn.hidden = !active;
  if (meta) {
    meta.hidden = !active;
    if (active) meta.textContent = 'Not-Halt aktiv' + (es.pausedAt ? ` seit ${fmtTs(es.pausedAt)}` : '') + ' — DVhub steuert nichts (als wäre es aus). Ausgesetzt: '
      + (Array.isArray(es.suspended) && es.suspended.length ? es.suspended.join(' · ') : 'alle Steuerungen') + '.' + eebusNote;
  }
  let banner = document.getElementById('emergencyStopBanner');
  if (!active) { if (banner) banner.remove(); return; }
  if (!banner) {
    banner = document.createElement('div');
    banner.id = 'emergencyStopBanner';
    banner.className = 'nothalt-banner';
    const text = document.createElement('span');
    text.id = 'emergencyStopBannerText';
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'btn sm nothalt-banner-resume';
    btn.textContent = 'Fortsetzen';
    btn.addEventListener('click', handleEmergencyResume);
    const error = document.createElement('strong');
    error.id = 'emergencyStopBannerError';
    error.hidden = true;
    banner.append(error, text, btn);
    document.body.prepend(banner);
  }
  const textEl = document.getElementById('emergencyStopBannerText');
  if (textEl) {
    // Christin 10.11.2026: „als ob die Kiste aus ist“ — auch § 51, DV-Abregelung,
    // § 14a und der SoC-Boden-Schutz sind ausgesetzt; der Betreiber ist selbst
    // verantwortlich. Startet DVhub wegen einer unlesbaren control_state.json im
    // Not-Halt, steht das hier ausdrücklich.
    const why = es.reason === 'control_state_unreadable'
      ? ' — beim Start gesetzt, weil der gespeicherte Not-Halt-Zustand unlesbar war. Bitte prüfen und bewusst fortsetzen.'
      : '';
    textEl.textContent = '\u{1F6D1} NOT-HALT aktiv' + (es.pausedAt ? ` seit ${fmtTs(es.pausedAt)}` : '') + why
      + ' DVhub steuert nichts, nur Messwerte und Protokoll laufen. Ausgesetzt: '
      + (Array.isArray(es.suspended) && es.suspended.length ? es.suspended.join(' · ') : 'alle Steuerungen')
      + ' — du bist für die Anlage selbst verantwortlich.' + eebusNote;
  }
}

// Victron device-alarm banner (read-only). Source: /api/status.victronAlarms
// (3 s poll). Sticky, info-only (no action button), coexists with the Not-Halt
// banner. Severity → colour: warn (sev 1) gelb, alarm (sev 2) rot. When the
// alarm poll is stale (no fresh Cerbo read) the banner degrades to a neutral
// grey "veraltet" state — a stale "all clear" would be more dangerous than none.
function renderVictronAlarms(va) {
  const id = 'victronAlarmBanner';
  const existing = document.getElementById(id);
  const data = va && typeof va === 'object' ? va : null;
  const active = data && Array.isArray(data.active) ? data.active : [];
  const stale = !!(data && data.configured && data.stale);
  // nothing to show: not configured, or fresh with no active alarms
  if (!data || !data.configured || (!stale && active.length === 0)) {
    if (existing) existing.remove();
    return;
  }
  let cls;
  let text;
  if (stale) {
    cls = 'victron-alarm-banner stale';
    const last = active.length ? ' — letzter Stand: ' + active.map((a) => a.label).join(' · ') : '';
    text = '⏳ Victron-Alarm-Überwachung veraltet — keine frische Verbindung zum Cerbo' + last + '.';
  } else {
    const sev = Number(data.severity) || active.reduce((m, a) => Math.max(m, Number(a.severity) || 0), 0);
    const parts = active.map((a) => a.label
      + (a.text ? ` (${a.text})` : '')
      + (a.since ? ` seit ${fmtTs(a.since)}` : ''));
    if (sev >= 2) {
      cls = 'victron-alarm-banner alarm';
      text = '\u{1F534} Victron-Alarm: ' + parts.join(' · ');
    } else {
      cls = 'victron-alarm-banner warn';
      text = '⚠️ Victron-Warnung: ' + parts.join(' · ');
    }
  }
  let banner = existing;
  if (!banner) {
    banner = document.createElement('div');
    banner.id = id;
    const span = document.createElement('span');
    span.id = 'victronAlarmBannerText';
    banner.append(span);
    document.body.prepend(banner);
  }
  banner.className = cls;
  const span = document.getElementById('victronAlarmBannerText');
  if (span) span.textContent = text;
}

// Systemhinweise (2026-10-20). Quelle: /api/status.systemWarnings — z. B.
// „Einspeisegrenze nicht angegeben“, unbekannter Befehl des Direktvermarkters,
// Speicherplatz. Gelb wie Victron-Warnungen, nur Hinweis (keine Aktion).
// severity 'error' (z. B. „Datenbank ohne Kompression“, 23.11.2026): rot und zuerst.
function renderSystemWarnings(list, doc = document) {
  const id = 'systemWarningsBanner';
  const existing = doc.getElementById(id);
  const items = Array.isArray(list) ? list.filter((w) => w && w.message) : [];
  if (!items.length) { if (existing) existing.remove(); return; }
  let banner = existing;
  if (!banner) {
    banner = doc.createElement('div');
    banner.id = id;
    doc.body.prepend(banner);
  }
  const hasError = items.some((w) => w.severity === 'error');
  banner.className = hasError ? 'victron-alarm-banner alarm' : 'victron-alarm-banner warn';
  const sorted = [...items.filter((w) => w.severity === 'error'), ...items.filter((w) => w.severity !== 'error')];
  banner.replaceChildren(...sorted.map((w) => {
    const line = doc.createElement('div');
    line.textContent = (w.severity === 'error' ? '\u{1F534} ' : '⚠️ ') + w.message;
    return line;
  }));
}

// T-FREEZE Einfrier-Wächter-Banner (2026-07-24, GX-Modbus-Zwischenfall). Quelle:
// /api/status.telemetryFreeze. Der Zwischenfall lief 2,5 h STILL — die Werte sahen
// frisch aus, waren aber eingefroren. Das Banner ist die sichtbare Hälfte des
// Alarms (die andere: Push-Notification + Log-Eintrag „critical"). Nutzt die
// bestehende Alarm-Banner-Klasse, kein eigenes CSS.
function renderTelemetryFreeze(tf) {
  const id = 'telemetryFreezeBanner';
  const existing = document.getElementById(id);
  if (!tf || tf.active !== true) {
    if (existing) existing.remove();
    return;
  }
  const mins = Math.round(Number(tf.stalledForMs || 0) / 60000);
  const text = tf.reason === 'soc_no_step'
    ? `\u{1F534} Ladestand eingefroren — der Ladestand steht seit ${mins} min still, obwohl Akku-Leistung gemeldet wird. Erzwungene Entladungen sind angehalten. Bitte die Anlage (GX/Wechselrichter) prüfen.`
    : `\u{1F534} Live-Daten eingefroren — die Messwerte stehen seit ${mins} min unverändert still. DVhub hat die Verbindung neu aufgebaut und erzwungene Entladungen angehalten. Bitte die Anlage (GX/Wechselrichter) prüfen.`;
  let banner = existing;
  if (!banner) {
    banner = document.createElement('div');
    banner.id = id;
    const span = document.createElement('span');
    span.id = 'telemetryFreezeBannerText';
    banner.append(span);
    document.body.prepend(banner);
  }
  banner.className = 'victron-alarm-banner alarm';
  const span = document.getElementById('telemetryFreezeBannerText');
  if (span) span.textContent = text;
}

// T-CROSSCHECK Widerspruchs-Banner (2026-07-25). Quelle: /api/status.telemetrySourceMismatch.
// Der Zwischenfall vom 24.07. war über den Modbus-Weg allein unsichtbar — dieses
// Banner ist die sichtbare Hälfte der Zweitquellen-Kreuzprobe.
function renderSourceMismatch(sm) {
  const id = 'sourceMismatchBanner';
  const existing = document.getElementById(id);
  if (!sm || sm.active !== true) {
    if (existing) existing.remove();
    return;
  }
  const parts = (sm.mismatches || []).map((m) => `${m.label}: ${m.mqtt}${m.unit} vs. ${m.modbus}${m.unit}`);
  const text = '\u{1F534} Anlagendaten widersprüchlich — die Anlage meldet über zwei getrennte Wege '
    + `unterschiedliche Werte (${parts.join(' · ')}). Die Modbus-Werte sind vermutlich veraltet; `
    + 'DVhub setzt keine neuen Entladebefehle mehr ab. Bitte am Gerät prüfen.';
  let banner = existing;
  if (!banner) {
    banner = document.createElement('div');
    banner.id = id;
    const span = document.createElement('span');
    span.id = 'sourceMismatchBannerText';
    banner.append(span);
    document.body.prepend(banner);
  }
  banner.className = 'victron-alarm-banner alarm';
  const span = document.getElementById('sourceMismatchBannerText');
  if (span) span.textContent = text;
}

async function handleEmergencyStop() {
  const go = typeof window !== 'undefined' && typeof window.confirm === 'function'
    // Christin 10.11.2026: „Netz-Sollwert – das was in Victron drinsteht –
    // nichts ändern.“ Der Text verspricht deshalb keinen Sollwert 0 mehr.
    ? window.confirm('NOT-HALT aktivieren?\n\nDVhub steuert dann nichts mehr — als wäre es aus —, bis du fortsetzt: keine Markt-, Optimizer- oder Hand-Steuerbefehle, auch §51-Abregelung, Direktvermarkter-Abregelung, §14a und der SoC-Boden-Schutz sind ausgesetzt. Von DVhub gesetzte Abregelungen und Gerätevorgaben werden einmal zurückgenommen.\n\nDen Netz-Sollwert schreibt DVhub nicht: es bleibt, was in der Anlage steht (wie bei ausgeschaltetem DVhub). Messwerte und Protokoll laufen weiter.')
    : true;
  if (!go) return;
  const before = emergencyActive;
  showEmergencyError('');
  try {
    const res = await apiFetch('/api/control/stop', { method: 'POST' });
    const payload = await res.json();
    if (!res.ok || !payload.ok) {
      emergencyFailed('Not-Halt', before, payload.text || payload.error || res.status, STOP_AGAIN);
      return;
    }
    // Seit 10.11.2026 kein Sollwert-Write beim Eintritt (neutralize.reason
    // 'setpoint_unchanged'); Fehlschläge einzelner Rücknahmen stehen im Protokoll.
    setControlMsg('NOT-HALT aktiv — Steuerung pausiert, Netz-Sollwert unverändert (was in der Anlage steht, bleibt).');
  } catch (e) {
    emergencyFailed('Not-Halt', before, noAnswerText(e), STOP_AGAIN);
    return;
  }
  await requestDashboardRefresh();
}

async function handleEmergencyResume() {
  const before = emergencyActive;
  showEmergencyError('');
  try {
    const res = await apiFetch('/api/control/resume', { method: 'POST' });
    const payload = await res.json();
    if (!res.ok || !payload.ok) {
      if (payload.error === 'newer_emergency_stop') {
        emergencyFailed('Fortsetzen', before, 'inzwischen hat jemand erneut Not-Halt gedrückt', 'Bitte erst klären, warum.');
      } else {
        emergencyFailed('Fortsetzen', before, payload.text || payload.error || res.status, payload.text ? '' : RESUME_AGAIN);
      }
      return;
    }
    setControlMsg('Steuerung fortgesetzt — Zeitplan übernimmt beim nächsten Takt (~15 s).');
  } catch (e) {
    emergencyFailed('Fortsetzen', before, noAnswerText(e), RESUME_AGAIN);
    return;
  }
  await requestDashboardRefresh();
}

function renderDashboardStatus(status) {
  // Plan 09-04: each top-level dashboard card update is wrapped in
  // DVhubCommon.safeRender(...) so a throw in ONE card does NOT abort the
  // sibling card updates inside the same refresh tick. The OUTER
  // withWidgetBoundary('dashboard', refresh) wrapper from Plan 08-07 stays
  // (see line ~1589) and remains the catch-all for anything safeRender
  // misses (e.g., throws in the refresh control flow itself).
  // safeRender returns a Promise but a synchronous throw inside fn() is
  // caught synchronously, so the fire-and-forget pattern below is safe.

  safeRender('dashboard.support-tunnel-banner', () => {
    renderSupportTunnelBanner(status.supportTunnel);
  });

  safeRender('dashboard.emergency-stop', () => {
    renderEmergencyStop(status.emergencyStop, status.eebus);
  });

  safeRender('dashboard.victron-alarms', () => {
    renderVictronAlarms(status.victronAlarms);
    renderSystemWarnings(status.systemWarnings);
  });

  safeRender('dashboard.telemetry-freeze', () => {
    renderTelemetryFreeze(status.telemetryFreeze);
  });

  // Lizenz umgezogen / von anderer Box übernommen (1.0.10, license-banner.js).
  safeRender('dashboard.license-binding', () => {
    window.DVhubLicenseBanner?.render(status.licenseBinding);
  });

  safeRender('dashboard.source-mismatch', () => {
    renderSourceMismatch(status.telemetrySourceMismatch);
  });

  safeRender('dashboard.dv-status', () => {
    const dvOn = Number(status.dvControlValue) === 1;
    setText('dvStatus', dvOn ? 'EIN (Freigabe)' : 'AUS (Sperre)', dvOn ? 'ok' : 'off');
    // Topbar clock: time-only (placeholder is "--:--"). The full date+seconds
    // string made .topbar-right wider than a phone viewport — the page could
    // be pinch-zoomed out past the cards (operator screenshot 2026-06-12).
    setText('nowTime', status.now ? new Date(status.now).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit', second: '2-digit' }) : '--:--');
    setText('dvValue', String(status.dvControlValue));
    setText('offUntil', status.ctrl?.offUntil ? fmtTs(status.ctrl.offUntil) : '-');
    setText('kaModbus', status.keepalive?.modbusLastQuery?.ts ? fmtTsShort(status.keepalive.modbusLastQuery.ts) : '-');
  });

  safeRender('dashboard.vpn', () => {
    // VPN Rail-Card
    renderVpnCard(status.vpn);

    // VPN status in DV card
    const dvVpnRow = document.getElementById('dvVpnRow');
    if (dvVpnRow) {
      const vpn = status.vpn;
      if (vpn && vpn.enabled) {
        dvVpnRow.style.display = '';
        const labels = { connected: 'Verbunden', connecting: 'Verbinde...', disconnected: 'Getrennt', error: 'Fehler' };
        const text = labels[vpn.status] || vpn.status || '-';
        const extra = vpn.tunIp ? ` (${vpn.tunIp})` : '';
        setText('dvVpnStatus', text + extra, vpn.status === 'connected' ? 'ok' : (vpn.status === 'error' ? 'off' : ''));
      } else {
        dvVpnRow.style.display = 'none';
      }
    }
  });

  safeRender('dashboard.dv-indicators', () => {
    const dvIndicators = resolveDvControlIndicators(status);
    setText('dvDcPv', dvIndicators.dc.text, dvIndicators.dc.tone);
    setText('dvAcPv', dvIndicators.ac.text, dvIndicators.ac.tone);
  });

  safeRender('dashboard.market', () => {
    const s = status.epex?.summary;
    const rows = Array.isArray(status.epex?.data) ? status.epex.data : [];
    const todayDate = s?.today || status.epex?.date;
    const todayRows = todayDate ? rows.filter((r) => r.day === todayDate) : rows;

    // Current spot — tint by sign
    const currentCt = s?.current ? Number(s.current.ct_kwh) : null;
    setText('priceNow', s?.current ? fmtCentFromCt(s.current.ct_kwh) : '-',
      currentCt == null ? '' : (currentCt < 0 ? 'off' : (currentCt > 12 ? 'warn' : 'ok')));

    // Min / Max with times — derived from today's slots
    let minRow = null;
    let maxRow = null;
    let sum = 0;
    let count = 0;
    for (const r of todayRows) {
      const ct = Number(r.ct_kwh);
      if (!Number.isFinite(ct)) continue;
      sum += ct; count += 1;
      if (!minRow || ct < Number(minRow.ct_kwh)) minRow = r;
      if (!maxRow || ct > Number(maxRow.ct_kwh)) maxRow = r;
    }
    setText('priceMinTime', minRow ? fmtHm(minRow.ts) : '--:--');
    setText('priceMin', minRow ? fmtCentFromCt(minRow.ct_kwh) : '-',
      minRow && Number(minRow.ct_kwh) < 0 ? 'ok' : 'cyan');
    setText('priceMaxTime', maxRow ? fmtHm(maxRow.ts) : '--:--');
    setText('priceMax', maxRow ? fmtCentFromCt(maxRow.ct_kwh) : '-',
      maxRow && Number(maxRow.ct_kwh) > 12 ? 'warn' : '');
    const avgCt = count ? sum / count : null;
    setText('priceAvg', avgCt != null ? fmtCentFromCt(avgCt) : '-', 'cyan');

    // Negativ-Fenster: earliest negative slot start → latest negative slot end (+15min)
    const negSlots = todayRows.filter((r) => Number(r.ct_kwh) < 0);
    if (negSlots.length) {
      const startTs = Math.min(...negSlots.map((r) => Number(r.ts)));
      const endTs = Math.max(...negSlots.map((r) => Number(r.ts))) + 15 * 60 * 1000;
      setText('negWindow', `${fmtHm(startTs)}–${fmtHm(endTs)}`, 'ok');
    } else {
      setText('negWindow', 'keine', 'dim');
    }

    // Next slot — split time and value
    setText('priceNextTime', s?.next ? fmtHm(s.next.ts) : '--:--');
    setText('priceNext', s?.next ? fmtCentFromCt(s.next.ct_kwh) : '-',
      s?.next && Number(s.next.ct_kwh) < 0 ? 'ok' : '');

    // Eigenbezug (user import price for current slot)
    const eigenCt = Number(status.userEnergyPricing?.current?.importPriceCtKwh);
    setText('priceEigenbezug',
      Number.isFinite(eigenCt) && eigenCt > 0 ? fmtCentFromCt(eigenCt) : '-',
      'violet');

    // Avg delta chip — show vs current spot
    const chip = document.getElementById('priceAvgChip');
    if (chip) {
      if (avgCt != null && currentCt != null && Math.abs(avgCt) > 0.01) {
        const deltaPct = ((currentCt - avgCt) / Math.abs(avgCt)) * 100;
        const sign = deltaPct >= 0 ? '+' : '';
        setText('priceAvgDelta', `${sign}${deltaPct.toFixed(0)}% Ø`);
        chip.hidden = false;
        chip.classList.remove('ok', 'warn');
        chip.classList.add(deltaPct < 0 ? 'ok' : 'warn');
      } else {
        chip.hidden = true;
      }
    }

    // Negativpreis-Schutz status
    const negActive = status.ctrl?.negativePriceActive;
    setText('negPriceProtection', negActive ? 'AKTIV (Abregelung)' : 'Inaktiv', negActive ? 'off' : 'ok');

    // Tomorrow min/max (kept; less prominent)
    setText(
      'tomorrowMinMax',
      s && s.tomorrowMin != null && s.tomorrowMax != null
        ? `${fmtCentFromTenthCt(Number(s.tomorrowMin))} / ${fmtCentFromTenthCt(Number(s.tomorrowMax))}`
        : '-'
    );

    // Hidden bookkeeping spans (kept for backward compat with binding-contract)
    setText('todayMinMax',
      s && s.todayMin != null && s.todayMax != null
        ? `${fmtCentFromTenthCt(Number(s.todayMin))} / ${fmtCentFromTenthCt(Number(s.todayMax))}`
        : '-');
    setText('negLater', s ? (s.hasFutureNegative ? 'Ja' : 'Nein') : '-');
    setText('negTomorrow', s ? (s.tomorrowNegative ? 'Ja' : 'Nein') : '-');
  });

  safeRender('dashboard.dv-luox', () => {
    // DV-Signale · LUOX is merged into the DV-Status card on the left rail.
    // Existing rows (Control Value, Lease bis, Letzte Modbus-Abfrage,
    // VPN-Tunnel) already act as liveness/heartbeat indicators. We only
    // additionally populate Curtailment (negativ-price window) and
    // Replan-Trigger (last SMA plan computed time).
    const negActive = status.ctrl?.negativePriceActive;
    const negStart = status.ctrl?.negativePriceWindow?.start || status.ctrl?.negativePriceStart;
    const negEnd = status.ctrl?.negativePriceWindow?.end || status.ctrl?.negativePriceEnd;
    if (negActive && negStart && negEnd) {
      setText('dvCurtailment', `${fmtHm(negStart)}–${fmtHm(negEnd)}`, 'warn');
    } else if (negActive) {
      setText('dvCurtailment', 'aktiv', 'warn');
    } else {
      setText('dvCurtailment', 'keine', 'dim');
    }

    const planTs = Number(status?.schedule?.smallMarketAutomation?.plan?.computedAt
      || status?.schedule?.smallMarketAutomation?.lastPlanComputedAt || 0);
    if (planTs) {
      setText('dvReplanTrigger', `${fmtHm(planTs)} · auto`);
    } else {
      setText('dvReplanTrigger', '-', 'dim');
    }
  });

  safeRender('dashboard.eebus', () => {
    // §14a / §9: Vorgaben des Netzbetreibers — EEBUS-Steuerbox (LPC Bezug, LPP
    // Einspeisung) und/oder Relais einer FNN-Steuerbox — und ihre Umsetzung
    // (services/paragraph14a). Sichtbar, sobald EEBUS oder das Relais aktiv ist.
    const eb = status.eebus?.enabled ? status.eebus : null;
    const p = status.p14a || null;
    const relayOn = p?.relay?.enabled === true;
    const card = document.getElementById('eebusCard');
    if (!card) return;
    card.hidden = !eb && !relayOn && !p?.active;
    if (card.hidden) return;
    const kw = (w) => `${(Number(w) / 1000).toLocaleString('de-DE', { maximumFractionDigits: 2 })} kW`;
    const STATE = {
      init: 'Start', unlimited_controlled: 'frei', limited: 'begrenzt',
      failsafe: 'Failsafe', unlimited_autonomous: 'frei (autonom)', disabled: '-',
    };
    const lpText = (lp) => {
      if (!lp) return ['-', 'dim'];
      const label = STATE[lp.state] || lp.state;
      if (lp.limitW == null) return [label, lp.state === 'unlimited_autonomous' ? 'warn' : 'ok'];
      const until = lp.until ? ` bis ${fmtHm(lp.until)}` : '';
      return [`${label} ≤ ${kw(lp.limitW)}${until}`, lp.state === 'failsafe' ? 'danger' : 'warn'];
    };
    const failsafe = eb && (eb.lpc?.state === 'failsafe' || eb.lpp?.state === 'failsafe');
    let chip = ['info', 'ohne Steuerbox'];
    // Not-Halt (Christin 10.11.2026): § 14a ausgesetzt — DVhub gibt den Geräten nichts vor.
    const p14aSuspended = p?.suspended === 'not_halt' || eb?.notHalt?.suspended === true;
    if (p14aSuspended) chip = ['danger', '§14a im Not-Halt ausgesetzt'];
    else if (eb?.status === 'error') chip = ['danger', 'Fehler'];
    else if (eb?.status === 'not_installed') chip = ['warn', 'nicht installiert'];
    else if (eb?.status === 'read_only') chip = ['warn', 'Lese-Modus: aus'];
    else if (eb && eb.status !== 'running') chip = ['warn', 'startet'];
    else if (failsafe) chip = ['danger', 'Failsafe'];
    else if (eb?.issues?.length) chip = ['danger', '§14a gestört'];
    else if (p?.active) chip = ['warn', p.source === 'relay' ? 'Relais: gedimmt' : 'begrenzt'];
    else if (eb?.grid) chip = eb.grid.connected ? ['ok', 'verbunden'] : ['warn', 'getrennt'];
    else if (relayOn) chip = p.relay.level == null ? ['warn', 'Relais unbekannt'] : ['ok', 'Relais frei'];
    const chipEl = document.getElementById('eebusChip');
    if (chipEl) chipEl.className = `chip sm ${chip[0]}`;
    setText('eebusChipText', chip[1]);

    let headline = ['frei', 'ok'];
    if (p14aSuspended) headline = [p?.active ? `Vorgabe ≤ ${kw(p.limitW)} — nicht umgesetzt (Not-Halt)` : '§14a im Not-Halt ausgesetzt', 'danger'];
    else if (p?.active) headline = [`Bezug ≤ ${kw(p.limitW)}`, failsafe ? 'danger' : 'warn'];
    else if (eb?.lpp?.limitW != null) headline = [`Einspeisung ≤ ${kw(eb.lpp.limitW)}`, failsafe ? 'danger' : 'warn'];
    else if (!eb?.grid && !relayOn) headline = ['keine Steuerbox', 'dim'];
    setText('eebusHeadline', headline[0], headline[1]);

    const gridRow = document.getElementById('eebusGridRow');
    if (gridRow) gridRow.hidden = !eb;
    if (eb) {
      setText('eebusGrid', eb.grid ? `${eb.grid.name || 'gekoppelt'}${eb.grid.connected ? '' : ' · getrennt'}` : 'nicht gekoppelt',
        eb.grid ? (eb.grid.connected ? 'ok' : 'warn') : 'dim');
    }
    const relayRow = document.getElementById('p14aRelayRow');
    if (relayRow) relayRow.hidden = !relayOn;
    if (relayOn) {
      const lvl = p.relay.level;
      const dimmed = lvl != null && lvl === p.relay.activeWhen;
      setText('p14aRelay', lvl == null ? 'kein Signal' : dimmed ? 'gedimmt' : 'frei', lvl == null ? 'warn' : dimmed ? 'warn' : 'ok');
    }

    // §14a Bezug: die geltende Grenze (EEBUS oder Relais), sonst der EEBUS-Zustand.
    if (p?.active) {
      const until = p.source === 'eebus' && eb?.lpc?.until ? ` bis ${fmtHm(eb.lpc.until)}` : '';
      setText('eebusLpc', `≤ ${kw(p.limitW)}${until} (${p.source === 'relay' ? 'Relais' : 'EEBUS'})`, failsafe ? 'danger' : 'warn');
    } else {
      setText('eebusLpc', ...(eb?.grid ? lpText(eb.lpc) : ['frei', 'ok']));
    }
    if (p?.belowPmin) {
      setText('p14aPmin', `${kw(p.pminW)} — Vorgabe liegt darunter`, 'danger');
    } else if (p?.n > 0) {
      setText('p14aPmin', `${kw(p.pminW)} · ${p.n} ${p.n === 1 ? 'Gerät' : `Geräte, GZF ${String(p.gzf).replace('.', ',')}`}`);
    } else {
      setText('p14aPmin', 'keine SteuVE', 'dim');
    }
    const lppRow = document.getElementById('eebusLppRow');
    if (lppRow) lppRow.hidden = !eb;
    if (eb) setText('eebusLpp', ...lpText(eb.grid ? eb.lpp : null));

    const NAMES = { wallbox: 'Wallbox', speicher: 'Akku' };
    const parts = [];
    if (p?.active) {
      for (const d of p.devices || []) {
        if (!d.controllable) continue;
        const w = p.shares?.[d.id];
        if (w == null) continue;
        parts.push(`${NAMES[d.id] || d.name || 'Gerät'} ${w > 0 ? `≤ ${kw(w)}` : 'aus dem Netz gesperrt'}`);
      }
    }
    const a = eb?.applied || {};
    if (a.productionBlock) parts.push('Einspeisung gesperrt');
    else if (a.productionLimitW != null) parts.push(`Einspeisebegrenzer ${kw(a.productionLimitW)}`);
    setText('eebusApplied', parts.length ? parts.join(' · ') : 'keine Eingriffe', parts.length ? 'warn' : 'dim');

    const devRow = document.getElementById('eebusDevicesRow');
    if (devRow) devRow.hidden = !(eb?.devices?.total > 0);
    if (eb?.devices?.total > 0) {
      const all = eb.devices.connected === eb.devices.total;
      setText('eebusDevices', `${eb.devices.connected} von ${eb.devices.total} verbunden`, all ? '' : 'warn');
    }
    // Störung der §14a-Gerätesteuerung (Gerät nicht erreichbar, Vorgabe nicht
    // umgesetzt oder abgelehnt): deutlich, mit Zeitpunkt — nicht nur im Protokoll.
    const issues = eb?.issues || [];
    const issueRow = document.getElementById('p14aIssuesRow');
    if (issueRow) issueRow.hidden = !issues.length;
    if (issues.length) {
      setText('p14aIssues', issues.map((i) => `${i.text} (seit ${fmtHm(i.since)})`).join(' · '), 'danger');
    }
  });

  safeRender('dashboard.meter-flow', () => {
    setText('l1', `${status.meter?.grid_l1_w ?? '-'} W`);
    setText('l2', `${status.meter?.grid_l2_w ?? '-'} W`);
    setText('l3', `${status.meter?.grid_l3_w ?? '-'} W`);
    setText('total', `${status.meter?.grid_total_w ?? '-'} W`, status.meter?.grid_total_w < 0 ? 'ok' : (status.meter?.grid_total_w > 0 ? 'off' : ''));
    updateFlowDiagram(status);
  });

  safeRender('dashboard.grid-meter', () => renderGridMeterCard(status));

  safeRender('dashboard.victron-battery', () => {
    const vic = status.victron || {};
    setText('soc', vic.soc == null ? '-' : `${vic.soc} %`);
    setText('batP', vic.batteryPowerW == null ? '-' : `${vic.batteryPowerW} W`);
    // Netzstrom im Akku (services/optimizer/grid-share.js): Anteil + Sperre.
    const gs = status.gridShare;
    const gsRow = document.getElementById('gridShareRow');
    if (gsRow) {
      // M10: nach einem Boden-Reset (leerer Akku, Netzanteil verbraucht/verloren) die Zeile kurz (2 min) sichtbar
      // halten und den Grund anzeigen, auch wenn der Anteil schon 0 und die Sperre weg ist.
      const resetRecent = !!(gs && gs.floorResetAt) && (Date.now() - new Date(gs.floorResetAt).getTime() < 120_000);
      const showGs = !!gs && (gs.gridChargeEnabled === true || Number(gs.gridKwh) > 0 || gs.locked === true || resetRecent);
      gsRow.hidden = !showGs;
      if (showGs) {
        const kwh = Number(gs.gridKwh || 0).toLocaleString('de-DE', { minimumFractionDigits: 1, maximumFractionDigits: 2 });
        const pct = gs.sharePct == null ? '–' : Number(gs.sharePct).toLocaleString('de-DE', { maximumFractionDigits: 1 });
        // Ohne eingestellte Akkukapazität bucht der Zähler nicht ab (die Sperre
        // bleibt) — das muss sichtbar sein (Gesamtprüfung Release 1.0.9, Befund 3).
        const capHint = gs.capacityMissing ? ' · Akkukapazität fehlt (Einstellungen)' : '';
        // M10: nach dem Boden-Reset kurz anzeigen, dass der Netzanteil verbraucht/als Verlust gebucht wurde.
        const resetHint = (resetRecent && !gs.locked) ? ' · Netzanteil verbraucht, Rest als Verlust gebucht' : '';
        // Unsichere Akkuwerte (Feld Nebeling 19.11.): nichts wird abgebucht, die Sperre kann so nicht fallen.
        const uncLabels = { soc: 'Ladestand', battery_power: 'Akkuleistung', telemetry: 'eingefroren', source: 'Kreuzprobe', second: 'zweiter Akku' };
        const uncWhat = gs.uncertain && Array.isArray(gs.uncertain.reasons)
          ? [...new Set(gs.uncertain.reasons.map((r) => uncLabels[Object.keys(uncLabels).find((k) => String(r).startsWith(k))] || r))].join(', ')
          : '';
        const uncHint = gs.uncertain && Number(gs.gridKwh) > 0 ? ` · Akkuwerte unsicher (${uncWhat}): keine Abbuchung` : '';
        setText('gridShare', `${kwh} kWh (${pct} %)${gs.locked ? ' · Einspeisung gesperrt' : ''}${uncHint}${resetHint}${capHint}`, gs.locked || gs.capacityMissing || uncHint ? 'warn' : null);
      }
    }
    setText('pvP', vic.pvPowerW == null ? '-' : `${vic.pvPowerW} W`);
    setText('pvAc', vic.pvAcW == null ? '-' : `${vic.pvAcW} W`);
    setText('pvTotal', vic.pvTotalW == null ? '-' : `${vic.pvTotalW} W`);
    setText('gridSetpoint', vic.gridSetpointW == null ? '-' : `${vic.gridSetpointW} W`);
    const minSocRenderState = computeMinSocRenderState({
      readbackValue: vic.minSocPct,
      pendingState: dashboardState.pendingMinSocWrite
    });
    dashboardState.pendingMinSocWrite = minSocRenderState.pendingState;
    dashboardState.lastMinSocReadback = vic.minSocPct;
    setText('minSoc', vic.minSocPct == null ? '-' : `${vic.minSocPct} %`);
    applyMinSocPendingVisualState(minSocRenderState.shouldBlink);
    if (!dashboardState.minSocEditorOpen) syncMinSocEditorFromReadback(vic.minSocPct);
    // T-0118: live readback of the Cerbo AC discharge cap (reg 2704).
    dashboardState.lastMaxDischargeReadback = vic.maxDischargeW == null ? null : Number(vic.maxDischargeW);
    setText('maxDischargeReadback', formatMaxDischarge(vic.maxDischargeW), Number(vic.maxDischargeW) === 0 ? 'off' : null);

    // M9: Akku-Kachel für zwei Sungrow-WR (reine Logik in computeSungrowBatteryView, hier nur ins DOM gesetzt).
    const setHidden = (id, h) => { const el = document.getElementById(id); if (el) el.hidden = h; };
    const sgBat = computeSungrowBatteryView(status);
    if (!sgBat.isSungrow) {
      for (const id of ['socReported', 'sungrowSocMarks', 'sungrowBatMasterRow', 'sungrowBatSlaveRow']) setHidden(id, true);
    } else {
      if (sgBat.socBig != null) setText('soc', sgBat.socBig);
      const socRep = document.getElementById('socReported');
      if (socRep) { socRep.hidden = sgBat.socReported == null; socRep.textContent = sgBat.socReported || ''; }
      const bar = document.getElementById('socBar');
      if (bar && sgBat.socBarPct != null) { bar.classList.remove('progress-fill-init'); bar.style.width = `${sgBat.socBarPct}%`; }
      if (sgBat.socMid != null) { const mid = document.getElementById('socMid'); if (mid) mid.textContent = sgBat.socMid; }
      const marks = document.getElementById('sungrowSocMarks');
      if (marks) { marks.hidden = !sgBat.marks; marks.textContent = sgBat.marks || ''; }
      setText('gridSetpoint', sgBat.gridSetpoint);
      if (sgBat.minSoc != null) setText('minSoc', sgBat.minSoc);
      setText('sungrowBatMaster', sgBat.master); setHidden('sungrowBatMasterRow', false);
      setText('sungrowBatSlave', sgBat.slave); setHidden('sungrowBatSlaveRow', false);
      // Kann-2 (Feld 16.11.): der Summenwert beider WR ist korrekt — nicht rot färben. Die rote „off"-Tönung
      // aus der Victron-Zeile oben (maxDischargeW === 0) hier bewusst zurücknehmen (null = neutrale Farbe).
      if (sgBat.maxDischarge != null) setText('maxDischargeReadback', sgBat.maxDischarge, null);
    }
  });

  // Zweite Victron-Anlage am selben Anschluss (second-gx-view.js).
  safeRender('dashboard.second-gx', () => {
    window.DVhubSecondGx?.render(status.multiGx);
    window.DVhubSungrowInverters?.render(status);
  });

  // „Laut EOS-Plan“ (eos-plan-summary.js, Issue #27): Uhrzeit, Börsenpreise und
  // Spitzenkappung aus dem Status; den Plan liefert leitstand-charts.js.
  safeRender('dashboard.eos-plan-summary', () => {
    window.DVhubEosPlanSummary?.render({ status });
  });

  // Peak Shaving: Bezugsgrenze und Viertelstunden-Spitzen (peak-shaving-view.js).
  safeRender('dashboard.peak-shaving', () => {
    window.DVhubPeakShaving?.render(status.peakShaving);
  });

  // Netzanschluss: Bezug gegen die Grenze des Hausanschlusses (grid-connection-view.js).
  safeRender('dashboard.grid-connection', () => {
    window.DVhubGridConnection?.render(status.gridConnection);
  });

  safeRender('dashboard.costs', () => {
    const c = status.costs || {};
    setText('costImport', c.importKwh == null ? '-' : `${c.importKwh} kWh`);
    setText('costExport', c.exportKwh == null ? '-' : `${c.exportKwh} kWh`);
    setText('costCost', c.costEur == null ? '-' : `${c.costEur.toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} \u20ac`);
    setText('costRevenue', c.revenueEur == null ? '-' : `${c.revenueEur.toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} \u20ac`);
    setText('costNet', c.netEur == null ? '-' : `${c.netEur.toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} \u20ac`, c.netEur >= 0 ? 'ok' : 'off');
  });

  safeRender('dashboard.schedule', () => {
    const sch = status.schedule || {};
    const ag = sch.active?.gridSetpointW;
    const ac = sch.active?.chargeCurrentA;
    const am = sch.active?.minSocPct;
    const amd = sch.active?.maxDischargeW;
    const lwG = sch.lastWrite?.gridSetpointW;
    const lwC = sch.lastWrite?.chargeCurrentA;
    const lwM = sch.lastWrite?.minSocPct;
    const lwMD = sch.lastWrite?.maxDischargeW;
    setText('activeGridSetpoint', ag?.value == null ? '-' : `${ag.value} W (${ag.source || '-'})`);
    setText('activeChargeCurrent', ac?.value == null ? '-' : `${ac.value} A (${ac.source || '-'})`);
    // Kann-3 (Feld 16.11.): bei zwei Sungrow-WR bleibt schedule.active.minSocPct/maxDischargeW leer (die Grenzen
    // stehen im Geräte-/Energiebilanz-Pfad). Dann dieselben Werte wie die Akku-Kachel zeigen — aus derselben Quelle
    // (computeSungrowBatteryView), nicht neu gerechnet.
    const sgCtrl = computeSungrowBatteryView(status);
    if (am?.value == null && sgCtrl.isSungrow && sgCtrl.minSoc != null) setText('activeMinSoc', `${sgCtrl.minSoc} (Sungrow)`);
    else setText('activeMinSoc', am?.value == null ? '-' : `${am.value} % (${am.source || '-'})`);
    // Max Discharge: prominent so the operator sees the cap before manually changing it.
    // 0 = Hold (no discharge), -1 = unlimited (default), positive = AC cap in W.
    let mdLabel = '-';
    let mdClass = null;
    if (amd?.value != null) {
      if (Number(amd.value) === 0) { mdLabel = `HOLD (${amd.source || '-'})`; mdClass = 'off'; }
      else if (Number(amd.value) === -1) { mdLabel = `unbegrenzt (${amd.source || '-'})`; }
      else { mdLabel = `${amd.value} W (${amd.source || '-'})`; mdClass = 'ok'; }
    }
    if (amd?.value == null && sgCtrl.isSungrow && sgCtrl.maxDischarge != null) setText('activeMaxDischarge', `${sgCtrl.maxDischarge} (Sungrow)`, null);
    else setText('activeMaxDischarge', mdLabel, mdClass);
    const adc = sch.active?.feedExcessDcPv;
    setText('activeDcFeed', adc?.value == null ? '-' : `${adc.value ? 'EIN' : 'AUS'} (${adc.source || '-'})`);
    const lwParts = [];
    if (lwG?.at) lwParts.push(`Grid ${lwG.value} W · ${fmtTsShort(lwG.at)}`);
    if (lwC?.at) lwParts.push(`Charge ${lwC.value} A · ${fmtTsShort(lwC.at)}`);
    if (lwM?.at) lwParts.push(`Min-SoC ${lwM.value} % · ${fmtTsShort(lwM.at)}`);
    if (lwMD?.at) lwParts.push(`Max Discharge ${lwMD.value} W · ${fmtTsShort(lwMD.at)}`);
    setText('lastControlWrite', lwParts.length ? lwParts.join('\n') : '-');
    applyScheduleRowStates(status.now);
    // Per-slot economics: cache the EPEX slots from /api/status and refresh
    // the price/€ cells (cheap textContent updates — no table re-render).
    lastEpexData = status.epex?.data || [];
    lastStatusNow = Number(status.now) || Date.now();
    updateScheduleEconomicsCells(lastStatusNow);
    updateChartComparisonSummary(status.userEnergyPricing);
  });

  safeRender('dashboard.price-chart', () => {
    // Don't redraw mid-interaction: a 3 s tick replacing the bar elements
    // while the operator is dragging a selection aborts the drag (operator
    // report 2026-06-13). The selection itself is timestamp-based and
    // survives redraws — this only protects the live pointer interaction.
    if (chartSelectionState.pointerDown) return;
    // Fetch forecast + history slots for chart overlay. T-0128: the past-12h
    // energy bars can reach into yesterday (window = now−12h … now+24h), so we
    // fetch both yesterday and today and merge the slots.
    const nowMs = Number(status.now);
    const dayStr = (ms) => new Date(ms).toISOString().slice(0, 10);
    const today = dayStr(nowMs);
    const yesterday = dayStr(nowMs - 24 * 3600 * 1000);
    const activeRules = (status.schedule?.rules || []).filter(r => r.enabled !== false);
    // Optimizer/EOS rules carry an exact slotTs…slotEndTs window (1 h = 4×15-min)
    // → mark every chart slot inside that window so the band spans the whole rule
    // (M18), not just the opening 15-min slot. Range-checked against the real epex
    // slot timestamps; no cross-day false matches. Manual user rules have no
    // slotTs, so they keep the HH:MM-vs-epex matching below.
    const optimizerSlotTimestamps = collectOptimizerSlotTimestamps(
      activeRules,
      (status.epex?.data || []).map(s => Number(s.ts))
    );
    const userSlotTimestamps = activeRules
      .filter(r => !isSmallMarketAutomationRule(r) && !isOptimizerRule(r))
      .flatMap(r => {
        const epexData = status.epex?.data || [];
        return epexData.filter(s => {
          const slotTime = new Date(s.ts).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit', hour12: false });
          return slotTime >= (r.start || '') && slotTime < (r.end || '');
        }).map(s => Number(s.ts));
      });
    const baseChartArgs = [status.epex?.data || [], status.now, status.userEnergyPricing?.slots || [], status?.schedule?.smallMarketAutomation?.selectedSlotTimestamps || []];
    const smaPlan = status.schedule?.smallMarketAutomation?.plan;
    const sunTimes = (smaPlan?.sunsetTs || smaPlan?.sunriseTs)
      ? { sunsetTs: smaPlan.sunsetTs ?? null, sunriseTs: smaPlan.sunriseTs ?? null }
      : null;
    chartOverlayLoader.run([
      '/api/forecast',
      `/api/history/summary?view=day&date=${yesterday}`,
      `/api/history/summary?view=day&date=${today}`,
      // Preisprognose hinter den festen Börsenpreisen (1.0.11).
      '/api/price/outlook'
    ], ([fc, histYesterday, histToday, outlook]) => {
      const mergedSlots = [...(histYesterday?.slots || []), ...(histToday?.slots || [])];
      lastPriceOutlook = outlook?.ok ? outlook : null;
      try {
        drawPriceChart(...baseChartArgs, fc?.ok ? fc : null, mergedSlots, userSlotTimestamps, sunTimes, optimizerSlotTimestamps, lastPriceOutlook);
      } catch {
        drawPriceChart(...baseChartArgs, null, [], userSlotTimestamps, sunTimes, optimizerSlotTimestamps);
      }
      setText('chartMeta', priceChartMetaText(status, lastPriceOutlook));
    });
    setText('chartMeta', priceChartMetaText(status, lastPriceOutlook));
  }, { placeholderTarget: document.getElementById('priceChartContainer') });

  safeRender('dashboard.automation', () => {
    renderAutomationStatus(status.schedule);
  });
}

// Plan 09-06 (D-09): UI log level filter state. Persisted in-memory only —
// reverts to 'all' on page reload. The level dropdown is injected lazily by
// renderDashboardLog so existing pages without a dedicated container still work.
const dashboardLogState = { rows: [], filter: 'all' };

function ensureLogLevelFilterUi() {
  const logBox = document.getElementById('logBox');
  if (!logBox) return null;
  let select = document.getElementById('log-level-filter');
  if (!select) {
    // Inject the dropdown right above the logBox. Container/styling stays
    // minimal — the existing .bottom-card layout absorbs it inline.
    select = document.createElement('select');
    select.id = 'log-level-filter';
    select.className = 'level-filter';
    // CSP-safe: individual property setters (cssText blocked by style-src).
    select.style.marginBottom = '6px';
    select.style.padding = '2px 8px';
    select.style.fontSize = '0.85em';
    const levels = [
      ['all', 'Alle Level'],
      ['debug', 'DEBUG'],
      ['info', 'INFO'],
      ['warn', 'WARN'],
      ['error', 'ERROR']
    ];
    for (const [value, label] of levels) {
      const opt = document.createElement('option');
      opt.value = value;
      opt.textContent = label;
      if (value === dashboardLogState.filter) opt.selected = true;
      select.appendChild(opt);
    }
    // Insert dropdown right before the <pre id="logBox">.
    logBox.parentNode.insertBefore(select, logBox);
  }
  // Change-Handler IMMER (einmalig) binden — auch am STATISCHEN Markup aus
  // index.html. Der frühere Code hängte den Handler nur an sein selbst
  // injiziertes Element; seit das Dropdown fest im Card-Head steht, bewirkte
  // ein Wechsel darum nichts (Operator-Report 2026-07-12: „bleibt immer
  // gleich"). dataset.bound verhindert Doppel-Registrierung über die 3-s-Polls.
  if (!select.dataset.bound) {
    select.dataset.bound = '1';
    select.addEventListener('change', () => {
      // Statisches Markup nutzt value="" für „Alle Level" → auf 'all'
      // normalisieren, sonst filtert (r.level === '') alles weg.
      dashboardLogState.filter = select.value || 'all';
      rerenderDashboardLog();
    });
  }
  return select;
}

// Plan 09-06 (D-09): supported badge classes. Listed as static class names
// alongside the dynamic template literal so a CSS/JS audit grep
// (e.g., grep -E 'log-level-(debug|info|warn|error)') finds them. The
// constant is also used as the level allowlist when sanitising row.level.

function rerenderDashboardLog() {
  const logBox = document.getElementById('logBox');
  if (!logBox) return;
  const filter = dashboardLogState.filter || 'all';
  const all = dashboardLogState.rows;
  // Skip the innerHTML rebuild when nothing changed (same filter, same rows).
  // The 3 s poll used to replace the whole log block every tick, which reset
  // the operator's scroll-back position in the <pre> and broke iOS momentum
  // scrolling (operator report 2026-06-13). first/last ts + length identifies
  // the 20-row window reliably (ms-precision timestamps).
  const sig = `${filter}|${all.length}|${all[0]?.ts || ''}|${all[all.length - 1]?.ts || ''}`;
  if (sig === dashboardLogState.renderedSig) return;
  dashboardLogState.renderedSig = sig;
  // Plan 09-06 (D-09): default missing level to 'info' so rows that predate
  // this plan stay visible under the INFO filter (backward compat).
  const visibleRows = (filter === 'all')
    ? all
    : all.filter((r) => (r.level || 'info') === filter);
  if (visibleRows.length === 0) {
    logBox.innerHTML = '-';
    return;
  }
  // Render with level badges. The <pre>-style monospaced log block is
  // preserved — each row is a single line so existing operator muscle memory
  // (scroll-back, copy-paste) survives.
  logBox.innerHTML = visibleRows.map((r) => {
    const level = (r.level || 'info').toLowerCase();
    const safeLevel = ['debug', 'info', 'warn', 'error'].includes(level) ? level : 'info';
    const badge = `<span class="log-level-badge log-level-${escapeHtml(safeLevel)}">${escapeHtml(safeLevel.toUpperCase())}</span>`;
    const { level: _omit, ...rest } = r;
    void _omit; // suppress unused-destructure lint
    return `${badge} ${escapeHtml(JSON.stringify(rest))}`;
  }).join('\n');
}

function renderDashboardLog(logs) {
  // Plan 09-06 (D-09): cache rows so the level dropdown can re-filter without
  // re-fetching, and ensure the dropdown UI is present.
  dashboardLogState.rows = (logs.rows || []).slice(-20).reverse();
  ensureLogLevelFilterUi();
  rerenderDashboardLog();
}

function getDashboardLogUrl(limit = 20) {
  const normalizedLimit = Number.isFinite(Number(limit)) && Number(limit) > 0 ? Math.floor(Number(limit)) : 20;
  return `/api/log?limit=${normalizedLimit}`;
}

function createDashboardRefreshTask({
  fetchStatus,
  fetchLog,
  applyStatus,
  applyLog
}) {
  return async function runDashboardRefresh() {
    const logTask = Promise.resolve()
      .then(() => fetchLog())
      .then((result) => (result && typeof result.json === 'function' ? result.json() : result))
      .then((payload) => applyLog(payload));

    const statusPayload = await Promise.resolve()
      .then(() => fetchStatus())
      .then((result) => (result && typeof result.json === 'function' ? result.json() : result));

    await applyStatus(statusPayload);
    await logTask;
  };
}

const refreshDashboardTask = createDashboardRefreshTask({
  fetchStatus: () => fetchJsonWithin('/api/status'),
  fetchLog: () => fetchJsonWithin(getDashboardLogUrl()),
  applyStatus: async (status) => renderDashboardStatus(status),
  applyLog: async (logs) => renderDashboardLog(logs)
});

const refresh = withWidgetBoundary('dashboard', async function refresh() {
  await refreshDashboardTask();
});

const dashboardRefreshCoordinator = createRefreshCoordinator({
  refreshTask: refresh
});

function requestDashboardRefresh() {
  return dashboardRefreshCoordinator.run();
}

const refreshEpex = withWidgetBoundary('epex', async function refreshEpex() {
  await apiFetch('/api/epex/refresh', { method: 'POST' });
  await requestDashboardRefresh();
});

/* --- Manual Write (separate buttons) --- */

async function manualWriteGrid() {
  const parsed = readRequiredNumberInput(document.getElementById('manualGridValue')?.value, 'Grid Setpoint');
  if (!parsed.ok) return setControlMsg(parsed.error, true);
  const value = parsed.value;
  const res = await apiFetch('/api/control/write', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ target: 'gridSetpointW', value })
  });
  const out = await res.json();
  if (!res.ok || !out.ok) return setControlMsg(`Grid Write Fehler: ${out.error || res.status}`, true);
  setControlMsg(`Grid Setpoint geschrieben: ${value} W`);
  await requestDashboardRefresh();
}

async function manualWriteCharge() {
  const parsed = readRequiredNumberInput(document.getElementById('manualChargeValue')?.value, 'Charge Current');
  if (!parsed.ok) return setControlMsg(parsed.error, true);
  const value = parsed.value;
  const res = await apiFetch('/api/control/write', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ target: 'chargeCurrentA', value })
  });
  const out = await res.json();
  if (!res.ok || !out.ok) return setControlMsg(`Charge Write Fehler: ${out.error || res.status}`, true);
  setControlMsg(`Charge Current geschrieben: ${value} A`);
  await requestDashboardRefresh();
}

async function manualWriteMaxDischarge() {
  const parsed = readRequiredNumberInput(document.getElementById('manualMaxDischargeValue')?.value, 'Max Discharge');
  if (!parsed.ok) return setControlMsg(parsed.error, true);
  const value = parsed.value;
  // Operator sanity check — prevents accidentally typing 24000 when the inverter
  // is rated 18 kW. Only triggers above 15 kW; -1 / 0 / typical caps pass silently.
  if (value > 15000) {
    const proceed = window.confirm(`Max Discharge auf ${value} W setzen? Wert liegt über typischer Wechselrichter-Größe — Tippfehler?`);
    if (!proceed) return;
  }
  const res = await apiFetch('/api/control/write', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ target: 'maxDischargeW', value })
  });
  const out = await res.json();
  if (!res.ok || !out.ok) return setControlMsg(`Max Discharge Write Fehler: ${out.error || res.status}`, true);
  const label = value === 0 ? 'HOLD' : value === -1 ? 'unbegrenzt' : `${value} W`;
  setControlMsg(`Max Discharge geschrieben: ${label}`);
  await requestDashboardRefresh();
}

/* --- M14b Feldtest: Abregelung testen (X min) --- */
let curtailTestPollTimer = null;
let curtailTestLastRaw = null;

function fmtW(v) {
  if (v == null || !Number.isFinite(Number(v))) return '–';
  return `${Math.round(Number(v))} W`;
}
function fmtSecs(ms) {
  const s = Math.max(0, Math.round(Number(ms || 0) / 1000));
  const mm = Math.floor(s / 60); const ss = s % 60;
  return `${mm}:${String(ss).padStart(2, '0')}`;
}

async function startCurtailTest(mode) {
  const minsEl = document.getElementById('curtailTestMinutes');
  const minutes = Math.round(Number(minsEl?.value));
  if (!(minutes >= 1 && minutes <= 60)) return setControlMsg('Testdauer 1–60 Minuten.', true);
  const blockCharge = document.getElementById('curtailTestBlockCharge')?.checked === true;
  const label = mode === 'negativePrice' ? 'Negativpreis-Abregelung' : 'Direktvermarkter-Abregelung';
  const go = typeof window !== 'undefined' && typeof window.confirm === 'function'
    ? window.confirm(`${label} für ${minutes} min testen?\n\nLäuft über den echten Abregel-Pfad${blockCharge ? ' und sperrt das Laden beider WR (Entladen fürs Haus bleibt)' : ''}. Der Test endet garantiert nach ${minutes} min von selbst (selbst-ablaufendes Lease). Messwerte im 1-Sekunden-Takt werden protokolliert.`)
    : true;
  if (!go) return;
  try {
    const res = await apiFetch('/api/control/curtailment-test', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ mode, minutes, blockCharge })
    });
    const out = await res.json();
    if (!res.ok || !out.ok) return setControlMsg(`Test fehlgeschlagen: ${out.error || res.status}`, true);
    setControlMsg(`${label}-Test läuft (${minutes} min)${blockCharge ? ', Laden beider WR gesperrt' : ''}.`);
    renderCurtailTest(out.test);
    startCurtailTestPolling();
  } catch (e) {
    setControlMsg(`Test fehlgeschlagen: ${e.message}`, true);
  }
}

async function stopCurtailTest() {
  try {
    const res = await apiFetch('/api/control/curtailment-test/stop', { method: 'POST' });
    const out = await res.json();
    if (!res.ok || !out.ok) return setControlMsg(`Test-Stopp fehlgeschlagen: ${out.error || res.status}`, true);
    setControlMsg('Abregelungs-Test beendet — Freigabe beim nächsten Takt (~15 s).');
    renderCurtailTest(out.test);
  } catch (e) {
    setControlMsg(`Test-Stopp fehlgeschlagen: ${e.message}`, true);
  }
}

function startCurtailTestPolling() {
  if (curtailTestPollTimer) clearInterval(curtailTestPollTimer);
  curtailTestPollTimer = setInterval(pollCurtailTest, 1000);
}

async function pollCurtailTest() {
  try {
    const res = await apiFetch('/api/control/curtailment-test');
    const out = await res.json();
    if (res.ok && out.ok) renderCurtailTest(out.test);
    if (!out.test || out.test.active !== true) {
      if (curtailTestPollTimer) { clearInterval(curtailTestPollTimer); curtailTestPollTimer = null; }
    }
  } catch { /* nächster Tick */ }
}

function renderCurtailTest(test) {
  curtailTestLastRaw = test;
  const statusEl = document.getElementById('curtailTestStatus');
  const protoEl = document.getElementById('curtailTestProtocol');
  const stopBtn = document.getElementById('curtailTestStopBtn');
  const negBtn = document.getElementById('curtailTestNegBtn');
  const dvBtn = document.getElementById('curtailTestDvBtn');
  if (!statusEl || !protoEl) return;
  if (!test) {
    statusEl.hidden = true; protoEl.hidden = true;
    if (stopBtn) stopBtn.hidden = true;
    if (negBtn) negBtn.disabled = false;
    if (dvBtn) dvBtn.disabled = false;
    return;
  }
  const modeLabel = test.mode === 'negativePrice' ? 'Negativpreis' : 'Direktvermarkter';
  const active = test.active === true;
  statusEl.hidden = false;
  if (active) {
    statusEl.textContent = `Test aktiv: ${modeLabel}${test.blockCharge ? ' · Laden gesperrt' : ''} · Restzeit ${fmtSecs(test.remainingMs)} · ${test.sampleCount} Messwerte`;
  } else {
    statusEl.textContent = `Test beendet (${modeLabel}${test.stopReason === 'expired' ? ', Zeit abgelaufen' : ', gestoppt'}) · ${test.sampleCount} Messwerte`;
  }
  if (stopBtn) stopBtn.hidden = !active;
  if (negBtn) negBtn.disabled = active;
  if (dvBtn) dvBtn.disabled = active;
  // Protokoll: letzter 1-s-Messwert + Abregel-Zustand + Sequenz-Ereignisse.
  const samples = Array.isArray(test.samples) ? test.samples : [];
  const last = samples.length ? samples[samples.length - 1] : null;
  const lines = [];
  if (last) {
    lines.push(`Netz ${fmtW(last.gridTotalW)} · PV M ${fmtW(last.pvMasterW)} / S ${fmtW(last.pvSlaveW)} · Akku M ${fmtW(last.battMasterW)} / S ${fmtW(last.battSlaveW)}`);
    const zust = [];
    if (last.blocked === true) zust.push('Einspeisung gesperrt');
    else if (last.blocked === false) zust.push('Einspeisung frei');
    if (Array.isArray(last.saved) && last.saved.length) zust.push(`gesichert: ${last.saved.join(', ')}`);
    if (last.forcedOff) zust.push('forcedOff');
    if (last.negativePriceActive) zust.push('§51 aktiv');
    if (zust.length) lines.push(zust.join(' · '));
  }
  const events = Array.isArray(test.events) ? test.events : [];
  if (events.length) {
    const tail = events.slice(-6).map(e => `${(e.ts || '').slice(11, 19)} ${e.event}${e.error ? ` (${e.error})` : ''}`);
    lines.push('Sequenz: ' + tail.join(' | '));
  }
  protoEl.hidden = lines.length === 0;
  protoEl.textContent = lines.join('\n');
  protoEl.title = 'Klicken: Rohdaten (JSON) in die Zwischenablage kopieren';
}

async function copyCurtailTestRaw() {
  if (!curtailTestLastRaw) return;
  if (await window.DVhubCommon.copyText(JSON.stringify(curtailTestLastRaw, null, 2))) {
    setControlMsg('Test-Protokoll (Rohdaten) in die Zwischenablage kopiert.');
  } else {
    setControlMsg('Kopieren in diesem Browser nicht möglich.', true);
  }
}

/* --- Schedule --- */


function collectScheduleRulesFromRowState(rows) {
  if (!Array.isArray(rows)) return [];
  const rules = [];
  let idx = 1;

  for (const row of rows) {
    const start = row?.start;
    const end = row?.end;
    if (!start || !end) {
      idx++;
      continue;
    }

    const rowEnabled = row?.rowEnabled ?? row?.enabled ?? true;
    // Der Aus-Zustand gehört zur Regel (D1-2): schaltet die Box nur eine Regel des Fensters ab, bleiben die anderen an.
    // Was der Bediener selbst geändert hat, gilt als eingeschaltet (isRuleTouched).
    const ruleEnabled = (target) => rowEnabled && !isRuleOffByBox(row, target);
    const gridEnabled = row?.gridEnabled ?? row?.grid != null;
    const chargeEnabled = row?.chargeEnabled ?? row?.charge != null;
    const stopSocEnabled = row?.stopSocEnabled ?? row?.stopSocPct != null;

    const gridVal = Number(row?.gridVal ?? row?.grid);
    const chargeVal = Number(row?.chargeVal ?? row?.charge);
    const stopSocVal = Number(row?.stopSocVal ?? row?.stopSocPct);

    if (gridEnabled && Number.isFinite(gridVal)) {
      const gridRule = {
        id: `grid_${idx}`,
        enabled: ruleEnabled('gridSetpointW'),
        target: 'gridSetpointW',
        start,
        end,
        value: gridVal
      };
      if (row?.source) gridRule.source = row.source;
      if (row?.autoManaged != null) gridRule.autoManaged = Boolean(row.autoManaged);
      if (row?.displayTone) gridRule.displayTone = row.displayTone;
      if (row?.activeDate) gridRule.activeDate = row.activeDate;
      if (stopSocEnabled && Number.isFinite(stopSocVal)) {
        gridRule.stopSocPct = stopSocVal;
      }
      rules.push(gridRule);
    }

    if (chargeEnabled && Number.isFinite(chargeVal)) {
      const chargeRule = {
        id: `charge_${idx}`,
        enabled: ruleEnabled('chargeCurrentA'),
        target: 'chargeCurrentA',
        start,
        end,
        value: chargeVal
      };
      if (row?.source) chargeRule.source = row.source;
      if (row?.autoManaged != null) chargeRule.autoManaged = Boolean(row.autoManaged);
      if (row?.displayTone) chargeRule.displayTone = row.displayTone;
      if (row?.activeDate) chargeRule.activeDate = row.activeDate;
      rules.push(chargeRule);
    }

    // DC Export Mode rule
    if (row?.dcExportEnabled) {
      rules.push({
        id: `dcexport_${idx}`,
        enabled: ruleEnabled('dcExportMode'),
        target: 'dcExportMode',
        start,
        end,
        value: 1,
        // Lade-Vorrang (Teileinspeisung) hat keine eigene Spalte, gehört aber zur Regel.
        ...(Number(row.chargeReserveW) > 0 ? { chargeReserveW: Number(row.chargeReserveW) } : {})
      });
    }

    // M20 (Feld 19.11.2026): DC-Einspeise-Regeln (feedExcessDcPv) der Zeile gehen
    // unverändert mit — nur Zeitfenster und Aktiv-Schalter der Zeile gelten auch für
    // sie. Vorher fielen sie hier weg, der Server behielt sie, und eine im Leitstand
    // gelöschte Zeile („abregel-sperre“) blieb stehen.
    // Den Aktiv-Schalter der Zeile bekommt sie nur, wenn der Operator ihn umgeschaltet oder das Fenster verlegt hat
    // (Codex c49d6e82 und e245fe0a P2): eine Zeile ist „aus“, sobald eine ihrer Regeln aus ist — ohne Umschalten behält jede DC-Regel
    // ihren eigenen Schalter (sonst schaltete eine ausgeschaltete Netz-Regel im selben Fenster sie still aus);
    // umgeschaltet gilt der Endstand, auch nach an → aus.
    const keepOwnEnabled = row?.enabledTouched !== true;
    for (const dcRule of Array.isArray(row?.dcFeedRules) ? row.dcFeedRules : []) {
      if (!dcRule || typeof dcRule !== 'object') continue;
      const enabled = keepOwnEnabled ? dcRule.enabled !== false : rowEnabled;
      rules.push({ ...dcRule, target: 'feedExcessDcPv', start, end, enabled });
    }
    for (const other of Array.isArray(row?.otherRules) ? row.otherRules : []) {
      rules.push({ ...other, start, end, enabled: keepOwnEnabled ? other.enabled !== false : rowEnabled });
    }

    idx++;
  }

  return rules;
}

function formatSlotDate(slotTs) {
  if (!slotTs) return '';
  const d = new Date(Number(slotTs));
  if (isNaN(d.getTime())) return '';
  const now = new Date();
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const slotDay = new Date(d.getFullYear(), d.getMonth(), d.getDate());
  const diffDays = Math.round((slotDay - today) / 86400000);
  if (diffDays === 0) return 'Heute';
  if (diffDays === 1) return 'Morgen';
  if (diffDays === 2) return '\u00dcberm.';
  return d.toLocaleDateString('de-DE', { day: '2-digit', month: '2-digit' });
}

// Behavioral CATEGORY of a slot, used to decide whether two adjacent slots may
// collapse into one "von–bis" block. Deliberately categorical (not the exact
// wattage) so a 3 h charge/hold stretch with slightly varying power still merges
// into a single block. The enabled state is part of the key so a per-slot
// optimizer-disable stays visible as its own block instead of silently hiding
// inside a big active block.
function slotBehaviorKey(slot) {
  const on = slot?.enabled !== false ? 'on' : 'off';
  let cat;
  if (slot?.dcExport === true) {
    cat = (Number(slot.chargeReserveW) > 0) ? 'feedin-partial' : 'feedin-full';
  } else if (slot?.grid != null && Number.isFinite(Number(slot.grid))) {
    const g = Number(slot.grid);
    // Include the setpoint magnitude in the key. Without it, consecutive export
    // slots of very different size coalesce into ONE block that then shows only
    // the FIRST slot's value — e.g. an 18:15 −1.1 kW PV tail merged with the
    // 18:30 −20.8 kW battery dump and hid the 20 kW in the table (T-0126b). Bucket
    // to 250 W so pure plan-split jitter still merges but real steps stay separate.
    const bucket = Math.round(g / 250) * 250;
    cat = g < 0 ? `export:${bucket}` : (g > 0 ? `import:${bucket}` : 'hold');
  } else if (slot?.charge != null && Number.isFinite(Number(slot.charge))) {
    cat = `charge:${Math.round(Number(slot.charge))}`;
  } else if (slot?.stopSocPct != null && Number.isFinite(Number(slot.stopSocPct))) {
    cat = 'stopsoc';
  } else {
    cat = 'other';
  }
  return `${on}|${cat}`;
}

const COALESCE_SLOT_MS = 15 * 60000;
const COALESCE_GAP_TOL_MS = 60000; // <1 min rounding tolerance between adjacent slots

// Coalesce the AUTO-managed slots (optimizer / kleine Börsenautomatik) into
// contiguous "von–bis" blocks and FILL the holes between them with explicit
// "Eigenverbrauch — Akku lädt / hält" gap blocks, so the operator sees a
// gap-free plan instead of a sparse list that looks like "nothing is planned".
// Display-only: the executed rules (state.schedule.rules) stay 15-min granular;
// this only reshapes what the table renders. Manual (user) rules are left
// untouched and individually editable — they are not part of the auto plan.
function coalesceScheduleSlots(slots, nowTs = Date.now()) {
  if (!Array.isArray(slots) || !slots.length) return slots || [];

  const auto = [];
  const manual = [];
  for (const s of slots) {
    const win = (isOptimizerSlot(s) || isSmaSlot(s)) ? scheduleSlotWindowMs(s, nowTs) : null;
    if (win) auto.push({ slot: s, win });
    else manual.push(s);
  }
  if (!auto.length) return slots; // nothing to coalesce → leave as-is

  auto.sort((a, b) => a.win.startMs - b.win.startMs);

  const makeGap = (startMs, endMs, startHHMM, endHHMM) => ({
    isGap: true,
    source: 'gap',
    start: startHHMM,
    end: endHHMM,
    slotTs: startMs,
    slotEndTs: endMs,
    slotCount: Math.max(1, Math.round((endMs - startMs) / COALESCE_SLOT_MS)),
    enabled: true,
    activeDate: formatSlotDate(startMs) || ''
  });

  const out = [];
  let block = null;      // current coalesced block (shallow clone of first slot)
  let blockEndMs = 0;    // absolute end of current block
  let blockEndHHMM = ''; // HH:MM end label of current block

  const finalize = () => {
    if (!block) return;
    out.push(block);
    block = null;
  };

  // Leading gap: from "now" to the first planned auto-slot (the exact case that
  // read as "nothing planned, next window at 18/19h").
  const nowHHMM = new Date(nowTs).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit', hour12: false });
  if (auto[0].win.startMs - nowTs > COALESCE_SLOT_MS) {
    out.push(makeGap(nowTs, auto[0].win.startMs, nowHHMM, auto[0].slot.start));
  }

  for (const { slot, win } of auto) {
    const key = slotBehaviorKey(slot);
    if (block && key === block._key && Math.abs(win.startMs - blockEndMs) <= COALESCE_GAP_TOL_MS) {
      // Extend current block: same behavior AND contiguous in time.
      block.end = slot.end;
      block.slotEndTs = win.endMs;
      block.slotCount += 1;
      const ids = Array.isArray(slot.ruleIds) ? slot.ruleIds : (slot.ruleId ? [slot.ruleId] : []);
      if (ids.length) block.ruleIds = (block.ruleIds || []).concat(ids);
      // Partial feed-in reserve varies per slot — keep the largest for the badge.
      if (Number(slot.chargeReserveW) > Number(block.chargeReserveW || 0)) block.chargeReserveW = Number(slot.chargeReserveW);
      blockEndMs = win.endMs;
      blockEndHHMM = slot.end;
      continue;
    }
    // Close the previous block, then emit a gap block if there is a hole.
    if (block) {
      const prevEndMs = blockEndMs;
      const prevEndHHMM = blockEndHHMM;
      finalize();
      if (win.startMs - prevEndMs > COALESCE_GAP_TOL_MS) {
        out.push(makeGap(prevEndMs, win.startMs, prevEndHHMM, slot.start));
      }
    }
    block = { ...slot };
    block._key = key;
    block.slotCount = 1;
    block.ruleIds = Array.isArray(slot.ruleIds) ? slot.ruleIds.slice() : (slot.ruleId ? [slot.ruleId] : []);
    blockEndMs = win.endMs;
    blockEndHHMM = slot.end;
  }
  finalize();

  // Strip the private grouping key before returning.
  for (const b of out) { if (b && b._key) delete b._key; }

  // Manual rules first (editable), then the contiguous auto plan with gaps.
  return [...manual, ...out];
}

// Ziele mit eigenem Feld in der Zeitplan-Tabelle. Regeln mit anderem Ziel (z. B. minSocPct aus App oder API) reisen
// als `otherRules` mit ihrer Zeile, sonst löschte „Speichern“ sie still (UI-1).
const SCHEDULE_TABLE_TARGETS = ['gridSetpointW', 'chargeCurrentA', 'dcExportMode', 'feedExcessDcPv'];

function groupScheduleRulesForDashboard(rules) {
  if (!Array.isArray(rules)) return [];

  const timeSlots = new Map();
  for (const rule of rules) {
    if (!rule || typeof rule !== 'object') continue;
    // Date-aware grouping: automation rules with slotTs include the date
    // so same time on different days stays separate
    const datePrefix = rule.slotTs ? new Date(Number(rule.slotTs)).toISOString().slice(0, 10) : '';
    const key = `${datePrefix}|${rule.start}|${rule.end}`;
    if (!timeSlots.has(key)) {
      timeSlots.set(key, {
        start: rule.start,
        end: rule.end,
        grid: null,
        charge: null,
        stopSocPct: null,
        dcExport: false
      });
    }
    const slot = timeSlots.get(key);
    if (rule.target === 'gridSetpointW') {
      slot.grid = rule.value;
      const stopSocPct = Number(rule.stopSocPct);
      slot.stopSocPct = Number.isFinite(stopSocPct) ? stopSocPct : null;
    }
    if (rule.target === 'chargeCurrentA') slot.charge = rule.value;
    if (rule.target === 'dcExportMode') {
      slot.dcExport = true;
      // T-CURTAIL-CHARGE: a dcExportMode rule that carries chargeReserveW is a
      // PARTIAL feed-in — EOS charges the battery in this surplus slot and exports
      // only the surplus ABOVE the reserve. Carry it so the table shows a
      // "Teileinspeisung" badge instead of the misleading "100% Einspeisung".
      const reserve = Number(rule.chargeReserveW);
      if (Number.isFinite(reserve) && reserve > 0) slot.chargeReserveW = reserve;
    }
    // M20: DC-Einspeise-Regeln reisen mit ihrer Zeile (collectScheduleRows). Ohne die
    // Laufzeit-Markierung _wasActive — die bestimmt nur der Server.
    if (rule.target === 'feedExcessDcPv') {
      if (!Array.isArray(slot.dcFeedRules)) slot.dcFeedRules = [];
      const copy = { ...rule };
      delete copy._wasActive;
      slot.dcFeedRules.push(copy);
    }
    if (!SCHEDULE_TABLE_TARGETS.includes(rule.target)) {
      if (!Array.isArray(slot.otherRules)) slot.otherRules = [];
      const copy = { ...rule };
      delete copy._wasActive;
      slot.otherRules.push(copy);
    }
    if (rule.enabled === false) slot.anyOff = true;
    else slot.anyOn = true;
    if (SCHEDULE_TABLE_TARGETS.includes(rule.target) && rule.target !== 'feedExcessDcPv') {
      slot.ruleOff = { ...slot.ruleOff, [rule.target]: rule.enabled === false };
    }
    if (!slot.ruleId && rule.id) slot.ruleId = rule.id;
    // All rule ids of the window — the optimizer slot-disable toggle must flip
    // EVERY rule sharing the window (grid + dcExport can coexist).
    if (rule.id) {
      if (!Array.isArray(slot.ruleIds)) slot.ruleIds = [];
      slot.ruleIds.push(rule.id);
    }
    // Absolute window for per-slot economics (optimizer/SMA rules carry it).
    if (slot.slotTs == null && Number.isFinite(Number(rule.slotTs))) {
      slot.slotTs = Number(rule.slotTs);
      if (Number.isFinite(Number(rule.slotEndTs))) slot.slotEndTs = Number(rule.slotEndTs);
    }
    if (!slot.source && rule.source) slot.source = rule.source;
    if (!slot.displayTone && rule.displayTone) slot.displayTone = rule.displayTone;
    if (slot.autoManaged !== true && rule.autoManaged === true) slot.autoManaged = true;
    // Compute activeDate from slotTs (Heute/Morgen/Überm.) or use existing
    if (!slot.activeDate) {
      slot.activeDate = rule.activeDate || formatSlotDate(rule.slotTs) || '';
    }
  }

  for (const slot of timeSlots.values()) {
    // Hand-Zeile: aus erst, wenn keine Regel mehr an ist. Plan-Zeilen schalten immer alle Regeln zusammen.
    const planned = isOptimizerSlot(slot) || isSmaSlot(slot);
    slot.enabled = planned ? !slot.anyOff : slot.anyOn === true;
    if (planned) delete slot.ruleOff;
    delete slot.anyOn;
    delete slot.anyOff;
  }

  return coalesceScheduleSlots(Array.from(timeSlots.values()));
}

function updateScheduleRowVisualState(tr, nowTs = Date.now()) {
  if (!tr) return false;
  const enabled = tr.querySelector('.sched-row-enabled')?.checked ?? true;
  const expired = isScheduleWindowExpired({
    start: tr.dataset.start,
    end: tr.dataset.end
  }, nowTs);
  const isAutomationRule =
    tr.dataset.ruleSource === SMALL_MARKET_AUTOMATION_SOURCE
    || tr.dataset.ruleSource === FORECAST_OPTIMIZER_SOURCE
    || tr.dataset.displayTone === 'yellow'
    || tr.dataset.displayTone === 'blue'
    || (tr.dataset.ruleId || '').startsWith(SMA_ID_PREFIX)
    || (tr.dataset.ruleId || '').startsWith(OPT_ID_PREFIX);

  tr.classList.toggle('sched-row-expired', expired);
  tr.classList.toggle('sched-row-automation', isAutomationRule);
  tr.classList.toggle('sched-row-user', !isAutomationRule);
  tr.style.opacity = enabled ? (expired ? '0.55' : '1') : '0.4';
  return expired;
}

function applyScheduleRowStates(nowTs = Date.now()) {
  const tbody = document.getElementById('scheduleRowsDash');
  if (!tbody) return;
  for (const tr of tbody.querySelectorAll('tr[data-slot-idx]')) {
    updateScheduleRowVisualState(tr, nowTs);
  }
}

/* --- Compact schedule table (operator redesign 2026-06-12) ---------------
   The table is rendered read-only from `scheduleRowsState` (slot objects in
   the groupScheduleRulesForDashboard shape). Editing happens in a dv-modal
   editor with touch-sized inputs — the old per-cell mini inputs were
   unusable on a phone. Optimizer rows stay server-managed but their Aktiv
   checkbox now toggles the slot live (POST /api/schedule/rules/toggle). */

let scheduleRowsState = [];
let lastEpexData = [];
let lastStatusNow = null;

function isSmaSlot(slot) {
  return slot?.source === SMALL_MARKET_AUTOMATION_SOURCE
    || (typeof slot?.ruleId === 'string' && slot.ruleId.startsWith(SMA_ID_PREFIX));
}

function isOptimizerSlot(slot) {
  return slot?.source === FORECAST_OPTIMIZER_SOURCE
    || (typeof slot?.ruleId === 'string' && slot.ruleId.startsWith(OPT_ID_PREFIX));
}

/**
 * Merker des Bedieners nach „Übernehmen“ im Editor (R3-2-1). Eine Regel für alles: Was er seit dem Laden geändert hat,
 * gilt als eingeschaltet, alles andere behält den Zustand der Box, egal wann sie abgeschaltet hat. Ein verlegtes Fenster
 * betrifft wie der Haken die ganze Zeile (`enabledTouched`), sonst zählt die einzelne Regel (`touchedRules`). Der Stop-SoC
 * gehört zur Netz-Regel. Neu laden baut die Zeilen neu auf, damit verfallen die Merker.
 */
function touchedAfterEdit(before, after) {
  if (!before) return {};
  const differs = (a, b) => (a == null || b == null ? (a == null) !== (b == null) : Number(a) !== Number(b));
  const touched = new Set(before.touchedRules);
  if (differs(before.grid, after.grid) || differs(before.stopSocPct, after.stopSocPct)) touched.add('gridSetpointW');
  if (differs(before.charge, after.charge)) touched.add('chargeCurrentA');
  if ((before.dcExport === true) !== (after.dcExport === true)) touched.add('dcExportMode');
  const moved = before.start !== after.start || before.end !== after.end;
  return { enabledTouched: before.enabledTouched === true || moved, touchedRules: [...touched] };
}

/** Hat der Bediener diese Regel seit dem Laden selbst geändert (allein oder mit der ganzen Zeile)? */
function isRuleTouched(slot, target) {
  return slot?.enabledTouched === true || slot?.touchedRules?.includes(target) === true;
}

/** Von der Box abgeschaltet und vom Bediener nicht angefasst. `ruleOff` hält nur den Zustand der Box fest. */
function isRuleOffByBox(slot, target) {
  return !isRuleTouched(slot, target) && slot?.ruleOff?.[target] === true;
}

/** Nur diese Regel der sonst eingeschalteten Zeile ist aus (D1-2). */
function isRuleShownOff(slot, target) {
  return slot?.enabled !== false && isRuleOffByBox(slot, target);
}

function describeSlotControl(slot) {
  const parts = [];
  const off = (isOff) => (isOff ? ' (aus)' : '');
  const gridOff = off(isRuleShownOff(slot, 'gridSetpointW'));
  const ownOff = (r) => off(slot?.enabled !== false && slot?.enabledTouched !== true && r?.enabled === false);
  if (slot?.grid != null && Number.isFinite(Number(slot.grid))) {
    const g = Number(slot.grid);
    if (g < 0) parts.push(`Einspeisen ${Math.abs(g).toLocaleString('de-DE')} W${gridOff}`);
    else if (g > 0) parts.push(`Netzbezug ${g.toLocaleString('de-DE')} W${gridOff}`);
    else parts.push(`Halten (0 W)${gridOff}`);
  }
  if (slot?.charge != null && Number.isFinite(Number(slot.charge))) {
    parts.push(`Laden ${Number(slot.charge).toLocaleString('de-DE')} A${off(isRuleShownOff(slot, 'chargeCurrentA'))}`);
  }
  if (slot?.stopSocPct != null && Number.isFinite(Number(slot.stopSocPct))) {
    parts.push(`Stop-SoC ${Number(slot.stopSocPct)}%${gridOff}`);
  }
  // M20: DC-Einspeise-Regeln (feedExcessDcPv) — vorher zeigte die Zeile nur „—“.
  for (const r of Array.isArray(slot?.dcFeedRules) ? slot.dcFeedRules : []) {
    const text = `${Number(r?.value) === 1 ? 'DC-Einspeisung erlaubt' : 'DC-Einspeisung aus'}${ownOff(r)}`;
    if (!parts.includes(text)) parts.push(text);
  }
  for (const r of Array.isArray(slot?.otherRules) ? slot.otherRules : []) {
    parts.push(`${r.target === 'minSocPct' ? `Mindest-SoC ${Number(r.value)}%` : `${r.target}: ${r.value}`}${ownOff(r)}`);
  }
  // dcExport (Voll-/Teileinspeisung) wird in renderScheduleTable als eigenes
  // Badge gerendert (sched-feedin-badge), nicht mehr als Inline-Text.
  return parts.join(' · ') || '—';
}

// Resolve a slot to an absolute [startMs, endMs) window. Automation slots
// carry slotTs/slotEndTs; manual HH:MM rules recur daily and are resolved
// against "today" of nowTs (windows crossing midnight extend into tomorrow).
function scheduleSlotWindowMs(slot, nowTs = Date.now()) {
  const ts = Number(slot?.slotTs);
  const endTs = Number(slot?.slotEndTs);
  if (Number.isFinite(ts) && Number.isFinite(endTs) && endTs > ts) {
    return { startMs: ts, endMs: endTs };
  }
  const parse = (s) => {
    const m = /^(\d{1,2}):(\d{2})$/.exec(String(s || ''));
    return m ? (Number(m[1]) * 60 + Number(m[2])) : null;
  };
  const sMin = parse(slot?.start);
  const eMin = parse(slot?.end);
  if (sMin == null || eMin == null) return null;
  const base = new Date(nowTs);
  base.setHours(0, 0, 0, 0);
  const startMs = base.getTime() + sMin * 60000;
  let endMs = base.getTime() + eMin * 60000;
  if (endMs <= startMs) endMs += 86400000;
  return { startMs, endMs };
}

// Per-slot economics estimate: window energy × time-weighted day-ahead price.
// Export (grid<0) = revenue (+), import (grid>0) = cost (−). Slots without a
// fixed wattage (100% Einspeisung, charger-amps- or SOC-only rules) get a
// price but NO € estimate — anything else would be fake precision.
function estimateSlotEconomics(slot, epexData, nowTs = Date.now()) {
  const win = scheduleSlotWindowMs(slot, nowTs);
  if (!win) return null;
  const EPEX_SLOT_MS = 15 * 60000;
  let weightedCt = 0;
  let coveredMs = 0;
  for (const row of (Array.isArray(epexData) ? epexData : [])) {
    const ts = Number(row?.ts);
    const ct = Number(row?.ct_kwh);
    if (!Number.isFinite(ts) || !Number.isFinite(ct)) continue;
    const oStart = Math.max(ts, win.startMs);
    const oEnd = Math.min(ts + EPEX_SLOT_MS, win.endMs);
    if (oEnd <= oStart) continue;
    weightedCt += ct * (oEnd - oStart);
    coveredMs += oEnd - oStart;
  }
  if (!coveredMs) return null;
  const avgCt = weightedCt / coveredMs;
  const gridW = isRuleShownOff(slot, 'gridSetpointW') ? NaN : Number(slot?.grid);
  if (!Number.isFinite(gridW) || gridW === 0) return { avgCt, kwh: null, eur: null };
  const hours = (win.endMs - win.startMs) / 3600000;
  const kwh = Math.abs(gridW) * hours / 1000;
  const eur = (gridW < 0 ? 1 : -1) * kwh * avgCt / 100;
  return { avgCt, kwh, eur };
}

function fmtEur(value) {
  return `${value >= 0 ? '+' : '−'}${Math.abs(value).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} €`;
}

function updateScheduleEconomicsCells(nowTs = lastStatusNow || Date.now()) {
  const tbody = document.getElementById('scheduleRowsDash');
  if (!tbody) return;
  let total = 0;
  let hasTotal = false;
  for (const tr of tbody.querySelectorAll('tr[data-slot-idx]')) {
    const slot = scheduleRowsState[Number(tr.dataset.slotIdx)];
    if (!slot) continue;
    const econ = estimateSlotEconomics(slot, lastEpexData, nowTs);
    const priceTd = tr.querySelector('.sched-price');
    const eurTd = tr.querySelector('.sched-eur');
    if (priceTd) {
      priceTd.textContent = econ ? econ.avgCt.toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 }) : '—';
    }
    if (!eurTd) continue;
    if (econ?.eur != null) {
      eurTd.textContent = fmtEur(econ.eur);
      eurTd.classList.toggle('ok', econ.eur >= 0);
      eurTd.classList.toggle('off', econ.eur < 0);
      eurTd.title = `≈ ${econ.kwh.toLocaleString('de-DE', { maximumFractionDigits: 2 })} kWh × ${econ.avgCt.toLocaleString('de-DE', { maximumFractionDigits: 2 })} ct/kWh (Börsenpreis)`;
      // Total = every ENABLED row that shows a € estimate — including windows
      // that already ran today. Excluding expired rows made the footer smaller
      // than a single visible row value (operator report 2026-06-13: row +0,13 €
      // vs total +0,03 €) — the row and the total must tell the same story.
      if (slot.enabled !== false) {
        total += econ.eur;
        hasTotal = true;
      }
    } else {
      eurTd.textContent = '—';
      eurTd.title = '';
      eurTd.classList.remove('ok', 'off');
    }
  }
  const totalRow = document.getElementById('scheduleEconTotalRow');
  const totalEl = document.getElementById('scheduleEconTotal');
  if (totalRow && totalEl) {
    totalRow.hidden = !hasTotal;
    if (hasTotal) {
      totalEl.textContent = fmtEur(total);
      totalEl.classList.toggle('ok', total >= 0);
      totalEl.classList.toggle('off', total < 0);
    }
  }
}

async function handleRowEnabledToggle(slot, cb, tr) {
  if (!isOptimizerSlot(slot)) {
    slot.enabled = cb.checked;
    slot.enabledTouched = true; // M20: vom Bediener entschieden → gilt für alle Regeln der Zeile
    updateScheduleRowVisualState(tr);
    updateScheduleEconomicsCells();
    renderScheduleTable(); // „(aus)“ an einzelnen Regeln gilt jetzt nicht mehr
    setControlMsg('Aktiv-Status geändert — mit „Speichern“ übernehmen.');
    return;
  }
  // Optimizer slots are server-managed: toggle live, the replan inherits the
  // disable per slotTs|target (insertOptimizerRules), so it survives replans.
  const ids = Array.isArray(slot.ruleIds) && slot.ruleIds.length
    ? slot.ruleIds
    : (slot.ruleId ? [slot.ruleId] : []);
  if (!ids.length) {
    cb.checked = !cb.checked;
    setControlMsg('Optimizer-Slot ohne Regel-ID — nicht umschaltbar.', true);
    return;
  }
  const desired = cb.checked;
  cb.disabled = true;
  try {
    const r = await apiFetch('/api/schedule/rules/toggle', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ ids, enabled: desired })
    });
    const out = await r.json();
    if (!r.ok || !out.ok) throw new Error(out.error || String(r.status));
    slot.enabled = desired;
    updateScheduleRowVisualState(tr);
    updateScheduleEconomicsCells();
    setControlMsg(`Optimizer-Slot ${slot.start}–${slot.end} ${desired ? 'aktiviert' : 'deaktiviert'} (überlebt Neuplanung)${out.notice ? `. ${out.notice}` : ''}`, out.persisted === false);
  } catch (e) {
    cb.checked = !desired;
    setControlMsg(`Fehler beim Umschalten: ${e.message}`, true);
  } finally {
    cb.disabled = false;
  }
}

// Human duration label for a coalesced block ("1 h 15 min", "11 h", "45 min").
function formatSlotSpanLabel(slotCount) {
  const mins = Math.max(1, Number(slotCount) || 1) * 15;
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  if (h && m) return `${h} h ${m} min`;
  if (h) return `${h} h`;
  return `${m} min`;
}

// Render a coalesced "gap" block — the stretch between two planned market
// actions where the plant just runs on self-consumption (Akku lädt aus PV bzw.
// hält). Purely informational: no toggle, no edit/remove, and deliberately NO
// data-slot-idx so the economics/visual-state passes skip it.
function renderScheduleGapRow(slot) {
  const tr = document.createElement('tr');
  tr.className = 'sched-row-gap';
  tr.title = 'Kein geplanter Markteingriff — der Akku lädt aus PV bzw. hält (Eigenverbrauch). Fasst die Viertelstunden ohne Einspeise-/Entlade-Regel zusammen.';

  const tdIcon = document.createElement('td');
  tdIcon.className = 'sched-gap-icon';
  tdIcon.textContent = '·';
  tr.appendChild(tdIcon);

  const tdWindow = document.createElement('td');
  tdWindow.className = 'sched-window';
  tdWindow.textContent = `${slot.activeDate ? `${slot.activeDate} · ` : ''}${slot.start || '—'}–${slot.end || '—'}`;
  if (Number(slot.slotCount) > 1) {
    const span = document.createElement('span');
    span.className = 'sched-slot-span';
    span.textContent = formatSlotSpanLabel(slot.slotCount);
    tdWindow.appendChild(span);
  }
  tr.appendChild(tdWindow);

  const tdControl = document.createElement('td');
  tdControl.className = 'sched-control sched-gap-control';
  tdControl.textContent = 'Akku lädt / hält · Eigenverbrauch';
  tr.appendChild(tdControl);

  const tdPrice = document.createElement('td');
  tdPrice.className = 'num sched-col-price';
  tdPrice.textContent = '—';
  tr.appendChild(tdPrice);

  const tdEur = document.createElement('td');
  tdEur.className = 'num sched-col-eur';
  tdEur.textContent = '—';
  tr.appendChild(tdEur);

  const tdActions = document.createElement('td');
  tdActions.className = 'sched-actions';
  tr.appendChild(tdActions);

  return tr;
}

function renderScheduleTable() {
  const tbody = document.getElementById('scheduleRowsDash');
  if (!tbody) return;
  tbody.textContent = '';

  scheduleRowsState.forEach((slot, idx) => {
    if (slot?.isGap) {
      tbody.appendChild(renderScheduleGapRow(slot, idx));
      return;
    }
    const isSma = isSmaSlot(slot);
    const isOptimizer = isOptimizerSlot(slot);
    const tr = document.createElement('tr');
    tr.dataset.slotIdx = String(idx);
    tr.dataset.ruleId = slot.ruleId || '';
    tr.dataset.ruleSource = slot.source || '';
    tr.dataset.displayTone = slot.displayTone || '';
    tr.dataset.autoManaged = slot.autoManaged ? 'true' : 'false';
    tr.dataset.activeDate = slot.activeDate || '';
    tr.dataset.start = slot.start || '';
    tr.dataset.end = slot.end || '';
    if (isOptimizer) tr.classList.add('sched-row-optimizer');
    if (isSma) {
      tr.title = `${SMALL_MARKET_AUTOMATION_LABEL}${slot.activeDate ? ` (${slot.activeDate})` : ''} — automatisch verwaltet`;
    } else if (isOptimizer) {
      tr.title = `${FORECAST_OPTIMIZER_LABEL} — automatisch verwaltet; über „Aktiv“ einzeln deaktivierbar`;
    }

    const tdActive = document.createElement('td');
    const cb = document.createElement('input');
    cb.type = 'checkbox';
    cb.className = 'sched-row-enabled';
    cb.checked = slot.enabled !== false;
    if (isSma) {
      cb.disabled = true;
      cb.title = 'Von der kleinen Börsenautomatik verwaltet';
    } else if (isOptimizer) {
      cb.title = 'Optimizer-Slot deaktivieren/aktivieren — bleibt auch nach Neuplanung erhalten';
    } else {
      cb.title = 'Aktiv';
    }
    cb.addEventListener('change', () => handleRowEnabledToggle(slot, cb, tr));
    tdActive.appendChild(cb);
    tr.appendChild(tdActive);

    const tdWindow = document.createElement('td');
    tdWindow.className = 'sched-window';
    tdWindow.textContent = `${slot.activeDate ? `${slot.activeDate} · ` : ''}${slot.start || '—'}–${slot.end || '—'}`;
    if (Number(slot.slotCount) > 1) {
      const span = document.createElement('span');
      span.className = 'sched-slot-span';
      span.textContent = formatSlotSpanLabel(slot.slotCount);
      span.title = `${slot.slotCount} zusammengefasste 15-Min-Slots`;
      tdWindow.appendChild(span);
    }
    tr.appendChild(tdWindow);

    const tdControl = document.createElement('td');
    tdControl.className = 'sched-control';
    const controlText = document.createElement('span');
    controlText.textContent = describeSlotControl(slot);
    // Wenn der Slot NUR einspeist (kein Grid-/Charge-/SoC-Teil), kein führendes
    // "—" vor dem Einspeise-Badge zeigen.
    if (slot.dcExport === true && controlText.textContent === '—') controlText.textContent = '';
    tdControl.appendChild(controlText);
    if (slot.dcExport === true) {
      // Voll- vs. Teileinspeisung: chargeReserveW>0 ⇒ EOS lädt den Akku im selben
      // Überschuss-Slot und speist nur den Überschuss oberhalb der Reserve ein.
      const reserveW = Number(slot.chargeReserveW) || 0;
      const partial = reserveW > 0;
      const feedBadge = document.createElement('span');
      feedBadge.className = `sched-feedin-badge${partial ? ' sched-feedin-partial' : ''}`;
      feedBadge.textContent = `${partial ? 'Teileinspeisung' : '100% Einspeisung'}${isRuleShownOff(slot, 'dcExportMode') ? ' (aus)' : ''}`;
      feedBadge.title = partial
        ? `Teileinspeisung — EOS lädt in diesem Slot den Akku und speist nur den Überschuss oberhalb der Ladereserve ein (≈ ${Math.round(reserveW).toLocaleString('de-DE')} W Reserve).`
        : 'Volleinspeisung — der gesamte PV-Überschuss (PV − Hausverbrauch − Puffer) wird eingespeist, Akku-Nettostrom ~0.';
      tdControl.appendChild(feedBadge);
    }
    if (isSma || isOptimizer) {
      const badge = document.createElement('span');
      badge.className = `sched-auto-badge${isOptimizer ? ' sched-badge-optimizer' : ''}`;
      badge.textContent = isOptimizer ? FORECAST_OPTIMIZER_LABEL : 'Auto';
      badge.title = isOptimizer ? 'Vom Optimizer verwaltet' : 'Von der kleinen Börsenautomatik verwaltet';
      tdControl.appendChild(badge);
    }
    tr.appendChild(tdControl);

    const tdPrice = document.createElement('td');
    tdPrice.className = 'num sched-col-price sched-price';
    tdPrice.textContent = '—';
    tr.appendChild(tdPrice);

    const tdEur = document.createElement('td');
    tdEur.className = 'num sched-col-eur sched-eur';
    tdEur.textContent = '—';
    tr.appendChild(tdEur);

    const tdActions = document.createElement('td');
    tdActions.className = 'sched-actions';
    if (!isSma && !isOptimizer) {
      const editBtn = document.createElement('button');
      editBtn.type = 'button';
      editBtn.className = 'icon-btn sched-edit';
      editBtn.title = 'Zeile bearbeiten';
      editBtn.textContent = '✎';
      editBtn.addEventListener('click', () => { openSlotEditor(idx); });
      const removeBtn = document.createElement('button');
      removeBtn.type = 'button';
      removeBtn.className = 'icon-btn sched-remove';
      removeBtn.title = 'Zeile entfernen';
      removeBtn.textContent = '−';
      removeBtn.addEventListener('click', () => {
        scheduleRowsState.splice(idx, 1);
        closeSlotEditor(); // an open editor may point at the removed/old index
        renderScheduleTable();
        setControlMsg('Zeile entfernt — mit „Speichern“ übernehmen.');
      });
      tdActions.appendChild(editBtn);
      tdActions.appendChild(removeBtn);
    }
    tr.appendChild(tdActions);

    tbody.appendChild(tr);
    updateScheduleRowVisualState(tr);
  });

  if (!scheduleRowsState.length) {
    const tr = document.createElement('tr');
    const td = document.createElement('td');
    td.colSpan = 6;
    td.className = 'sched-empty';
    td.textContent = 'Keine Zeitpläne — „+ Zeile“ legt einen an.';
    tr.appendChild(td);
    tbody.appendChild(tr);
  }

  updateScheduleEconomicsCells();
}

// Inline slot editor — renders directly under the schedule table (operator
// feedback 2026-06-12: the dv-modal dialog landed unstyled at the page end on
// the Leitstand; the old "editable row under the table" placement was right).
// Desktop: compact field grid in place. Phone: stacked fields with 16px
// inputs (no iOS auto-zoom). Field classes mirror the old per-cell input
// classes (sched-grid-val, sched-stop-soc-en, …) so styling/tests stay
// anchored.
function closeSlotEditor() {
  const host = document.getElementById('schedEditorHost');
  if (host) host.textContent = '';
}

function openSlotEditor(idx = null) {
  const host = document.getElementById('schedEditorHost');
  if (!host) return;
  host.textContent = ''; // only one editor at a time — reopen replaces
  const slot = idx != null ? scheduleRowsState[idx] : null;

  const panel = document.createElement('div');
  panel.className = 'sched-editor sched-editor-panel';

  const title = document.createElement('div');
  title.className = 'sched-editor-title';
  title.textContent = idx != null
    ? `Zeitplan bearbeiten (${slot?.start || '—'}–${slot?.end || '—'})`
    : 'Neuer Zeitplan';
  panel.appendChild(title);

  const mkInput = (type, className, value, attrs = {}) => {
    const input = document.createElement('input');
    input.type = type;
    input.className = className;
    if (type === 'checkbox') input.checked = Boolean(value);
    else input.value = value == null ? '' : String(value);
    for (const [k, v] of Object.entries(attrs)) input.setAttribute(k, String(v));
    return input;
  };
  // One field card per value: header line [checkbox? + label], input below.
  const mkField = (labelText, input, { titleText = '', enableCb = null } = {}) => {
    const field = document.createElement('div');
    field.className = 'sched-editor-field';
    if (titleText) field.title = titleText;
    const head = document.createElement('label');
    head.className = 'sched-editor-field-head';
    if (enableCb) head.appendChild(enableCb);
    const span = document.createElement('span');
    span.textContent = labelText;
    head.appendChild(span);
    field.appendChild(head);
    field.appendChild(input);
    if (enableCb) {
      const syncDim = () => { field.classList.toggle('sched-editor-field-off', !enableCb.checked); };
      enableCb.addEventListener('change', syncDim);
      syncDim();
    }
    return field;
  };

  const startIn = mkInput('time', 'sched-start', slot?.start ?? '06:45');
  const endIn = mkInput('time', 'sched-end', slot?.end ?? '07:15');
  const gridEn = mkInput('checkbox', 'sched-grid-en', slot ? slot.grid != null : true);
  const gridVal = mkInput('number', 'sched-grid-val', slot?.grid ?? -40, { step: 10 });
  const chargeEn = mkInput('checkbox', 'sched-charge-en', slot?.charge != null);
  const chargeVal = mkInput('number', 'sched-charge-val', slot?.charge ?? '', { step: 1 });
  const stopSocEn = mkInput('checkbox', 'sched-stop-soc-en', slot?.stopSocPct != null);
  const stopSocVal = mkInput('number', 'sched-stop-soc-val', slot?.stopSocPct ?? '', { min: 0, max: 100, step: 5 });
  const dcExportEn = mkInput('checkbox', 'sched-dc-export', slot?.dcExport === true);

  const fields = document.createElement('div');
  fields.className = 'sched-editor-fields';
  fields.appendChild(mkField('Beginn', startIn));
  fields.appendChild(mkField('Ende', endIn));
  fields.appendChild(mkField('Grid-Setpoint (W)', gridVal, {
    enableCb: gridEn,
    titleText: 'Negativ = Einspeisen, positiv = Netzbezug, 0 = Halten.'
  }));
  fields.appendChild(mkField('Charger-Leistung (A)', chargeVal, {
    enableCb: chargeEn,
    titleText: 'DC-seitige Batterie-Ladestrom-Begrenzung (Cerbo GX SystemSetup/MaxChargeCurrent). Bei ~55,2 V Batteriespannung sind 100 A ≈ 5,5 kW, 300 A ≈ 16,5 kW. HW-Max typisch 350 A.'
  }));
  fields.appendChild(mkField('STOP-SOC (%)', stopSocVal, {
    enableCb: stopSocEn,
    titleText: 'Entladung stoppt, wenn der Akku-SoC unter diese Grenze fällt.'
  }));
  const dcField = document.createElement('label');
  dcField.className = 'sched-editor-check';
  dcField.title = 'Setzt Grid-Setpoint = -(PV − live Hausverbrauch − Puffer), speist also den echten PV-Überschuss ins Netz; der Akku-Nettostrom bleibt ~0 A. Hausverbrauch-Abzug abschaltbar in den Einstellungen. OvervoltageFeedIn wird hier NICHT angefasst (das macht ausschließlich die DV-Vermarktungs-Schnittstelle).';
  dcField.appendChild(dcExportEn);
  const dcSpan = document.createElement('span');
  dcSpan.textContent = '100% Einspeisung';
  dcField.appendChild(dcSpan);
  fields.appendChild(dcField);
  panel.appendChild(fields);

  const actions = document.createElement('div');
  actions.className = 'sched-editor-actions';
  const applyBtn = document.createElement('button');
  applyBtn.type = 'button';
  applyBtn.className = 'btn primary sm';
  applyBtn.textContent = 'Übernehmen';
  const cancelBtn = document.createElement('button');
  cancelBtn.type = 'button';
  cancelBtn.className = 'btn ghost sm';
  cancelBtn.textContent = 'Abbrechen';
  actions.appendChild(applyBtn);
  actions.appendChild(cancelBtn);
  panel.appendChild(actions);

  cancelBtn.addEventListener('click', closeSlotEditor);
  applyBtn.addEventListener('click', () => {
    const num = (input) => {
      const v = Number(input.value);
      return input.value !== '' && Number.isFinite(v) ? v : null;
    };
    const next = {
      start: startIn.value || '06:45',
      end: endIn.value || '07:15',
      grid: gridEn.checked ? num(gridVal) : null,
      charge: chargeEn.checked ? num(chargeVal) : null,
      stopSocPct: stopSocEn.checked ? num(stopSocVal) : null,
      dcExport: dcExportEn.checked,
      // Lade-Vorrang (Teileinspeisung) hat kein Feld im Editor und bleibt deshalb erhalten.
      chargeReserveW: slot?.chargeReserveW,
      // M20: DC-Einspeise-Regeln der Zeile bleiben beim Bearbeiten erhalten.
      dcFeedRules: Array.isArray(slot?.dcFeedRules) ? slot.dcFeedRules : undefined,
      otherRules: slot?.otherRules,
      ruleOff: slot?.ruleOff,
      enabled: slot ? slot.enabled !== false : true,
      ruleId: slot?.ruleId || '',
      ruleIds: slot?.ruleIds,
      slotTs: slot?.slotTs,
      slotEndTs: slot?.slotEndTs,
      source: slot?.source || '',
      displayTone: slot?.displayTone || '',
      autoManaged: slot?.autoManaged === true,
      activeDate: slot?.activeDate || ''
    };
    Object.assign(next, touchedAfterEdit(slot, next));
    if (idx != null) scheduleRowsState[idx] = next;
    else scheduleRowsState.push(next);
    closeSlotEditor();
    renderScheduleTable();
    setControlMsg('Zeile übernommen — mit „Speichern“ aktivieren.');
  });

  host.appendChild(panel);
  try { panel.scrollIntoView({ block: 'nearest', behavior: 'smooth' }); } catch { /* older engines */ }
  try { startIn.focus(); } catch { /* non-interactive contexts */ }
}

function addScheduleRow(opts = {}) {
  const {
    start = '06:45', end = '07:15',
    gridVal = -40, chargeVal = '', stopSocVal = '',
    gridEnabled = true, chargeEnabled = false, stopSocEnabled = false,
    dcExportEnabled = false,
    rowEnabled = true,
    ruleId = '',
    source = '',
    displayTone = '',
    autoManaged = false,
    activeDate = ''
  } = opts;
  const num = (v) => {
    const n = Number(v);
    return v !== '' && v != null && Number.isFinite(n) ? n : null;
  };
  scheduleRowsState.push({
    start,
    end,
    grid: gridEnabled ? num(gridVal) : null,
    charge: chargeEnabled ? num(chargeVal) : null,
    stopSocPct: stopSocEnabled ? num(stopSocVal) : null,
    dcExport: dcExportEnabled === true,
    enabled: rowEnabled !== false,
    ruleId: ruleId || '',
    ruleIds: opts.ruleIds,
    slotTs: opts.slotTs,
    slotEndTs: opts.slotEndTs,
    source: source || '',
    displayTone: displayTone || '',
    autoManaged: autoManaged === true,
    activeDate: activeDate || ''
  });
  renderScheduleTable();
}

function clearScheduleRows() {
  scheduleRowsState = [];
  const tbody = document.getElementById('scheduleRowsDash');
  if (tbody) tbody.textContent = '';
}

function collectScheduleRows() {
  const rowState = scheduleRowsState
    // Automation rows (SMA + Optimizer) are server-managed — never round-trip
    // them through the manual save. Before 2026-06-12 optimizer rows WERE
    // collected here and re-imported without slotTs/closedLoopExport, which
    // silently degraded them to daily rules until the next replan.
    .filter((slot) => !slot.isGap && !isSmaSlot(slot) && !isOptimizerSlot(slot))
    .filter((slot) => slot.start && slot.end)
    .map((slot) => ({
      start: slot.start,
      end: slot.end,
      rowEnabled: slot.enabled !== false,
      gridEnabled: slot.grid != null,
      gridVal: slot.grid,
      chargeEnabled: slot.charge != null,
      chargeVal: slot.charge,
      stopSocEnabled: slot.stopSocPct != null,
      stopSocVal: slot.stopSocPct,
      dcExportEnabled: slot.dcExport === true,
      chargeReserveW: slot.chargeReserveW,
      dcFeedRules: Array.isArray(slot.dcFeedRules) ? slot.dcFeedRules : [],
      otherRules: slot.otherRules,
      ruleOff: slot.ruleOff,
      enabledTouched: slot.enabledTouched === true,
      touchedRules: slot.touchedRules,
      source: slot.source || '',
      displayTone: slot.displayTone || '',
      autoManaged: slot.autoManaged === true,
      activeDate: slot.activeDate || ''
    }));
  return collectScheduleRulesFromRowState(rowState);
}

// Hand-Regeln der Box beim letzten erfolgreichen Laden; null = unbekannt. „Speichern“ ersetzt ALLE Hand-Regeln der
// Box, ohne diesen Stand löschte es also Regeln, die die Seite nie gesehen hat (UI-1).
let scheduleLoadedRules = null;

/** Vergleichbare Hand-Regeln einer Antwort: ohne Automatik-/Plan-Regeln und Laufzeit-Merker (`_…`), Text je Regel. */
function comparableManualRules(rules) {
  return new Map(rules
    .filter((rule) => rule && !isSmallMarketAutomationRule(rule) && !isOptimizerRule(rule))
    .map((rule) => [manualRuleText(rule), rule]));
}

function manualRuleText(rule) {
  const full = { ...rule, enabled: rule.enabled !== false };
  return JSON.stringify(Object.keys(full).filter((key) => !key.startsWith('_')).sort().map((key) => [key, full[key]]));
}

/**
 * Regeln, die die Box seit dem Laden nur ausgeschaltet hat (abgelaufenes Fenster): das übernimmt die Seite still.
 * Ohne Kennung findet sie die Zeile dazu nicht, dann gilt es als Änderung von anderswo und es wird nachgefragt.
 */
function rulesSwitchedOffOnBox(before, now) {
  const known = comparableManualRules(before);
  return [...comparableManualRules(now).values()]
    .filter((rule) => rule.id && rule.enabled === false && !known.has(manualRuleText(rule)) && known.has(manualRuleText({ ...rule, enabled: true })));
}

// Nur für Regeln, die der Bediener nicht selbst geändert hat. Das Fenster gehört zur Zuordnung: gleiche Kennung, gleiche Zeit.
// Die Tabelle wird danach neu gezeichnet: Scheitert das Speichern, zeigt sie sonst noch den Haken einer Zeile, die schon aus ist.
function adoptSwitchedOffRules(rules) {
  let adopted = false;
  for (const rule of rules) {
    const slot = scheduleRowsState.find((s) => Array.isArray(s.ruleIds) && s.ruleIds.includes(rule.id)
      && s.start === rule.start && s.end === rule.end);
    if (!slot || isRuleTouched(slot, rule.target)) continue;
    adopted = true;
    const own = [...(slot.dcFeedRules || []), ...(slot.otherRules || [])];
    for (const r of own) if (r.id === rule.id) r.enabled = false;
    if (SCHEDULE_TABLE_TARGETS.includes(rule.target) && rule.target !== 'feedExcessDcPv') {
      slot.ruleOff = { ...slot.ruleOff, [rule.target]: true };
    }
    const tableRuleOn = [['gridSetpointW', slot.grid != null], ['chargeCurrentA', slot.charge != null], ['dcExportMode', slot.dcExport === true]]
      .some(([target, present]) => present && !isRuleOffByBox(slot, target));
    slot.enabled = tableRuleOn || own.some((r) => r.enabled !== false);
  }
  if (adopted) renderScheduleTable();
}

/** Regeln, die nur in einem der beiden Stände stehen (geändert = in beiden, je Fassung einmal; genannt wird die der Box). */
function changedManualRules(before, now) {
  const a = comparableManualRules(before);
  const b = comparableManualRules(now);
  const onBox = [...b].filter(([text]) => !a.has(text)).map(([, rule]) => rule);
  const ids = new Set(onBox.map((rule) => rule.id));
  const gone = [...a].filter(([text, rule]) => !b.has(text) && !ids.has(rule.id)).map(([, rule]) => rule);
  return { onBox, gone };
}

function setScheduleLoaded(rules) {
  scheduleLoadedRules = rules;
  const button = document.getElementById('saveScheduleBtn');
  if (!button) return;
  button.disabled = rules === null;
  button.title = rules === null ? 'Erst laden: Der Zeitplan der Box ist nicht bekannt.' : '';
}

async function fetchSchedule() {
  const res = await apiFetch('/api/schedule');
  const data = await res.json().catch(() => null);
  if (!res.ok || !Array.isArray(data?.rules)) throw new Error(data?.error || `Antwort ${res.status}`);
  return data;
}

/** Zeitplan laden; false = gescheitert, dann ist „Speichern“ gesperrt und die Tabelle bleibt, wie sie ist. */
async function loadScheduleDash() {
  let data;
  try {
    data = await fetchSchedule();
  } catch (e) {
    setScheduleLoaded(null);
    setControlMsg(`Zeitplan nicht geladen (${e.message}). „Speichern“ ist gesperrt, bitte „Laden“ drücken.`, true);
    return false;
  }
  setScheduleLoaded(data.rules);
  clearScheduleRows();
  const rules = data.rules;

  // Update Optimizer Schedule rule-count chip
  const chip = document.getElementById('schedRuleCountChip');
  if (chip) {
    if (rules.length > 0) {
      setText('schedRuleCount', String(rules.length));
      chip.hidden = false;
    } else {
      chip.hidden = true;
    }
  }

  // State-driven table (2026-06-12): the grouped slots ARE the row state.
  scheduleRowsState = groupScheduleRulesForDashboard(rules);
  closeSlotEditor(); // fresh server state — an open editor would edit stale indices
  renderScheduleTable();

  showScheduleDefaults(data?.config);

  setControlMsg(`Schedule geladen (${fmtTs(Date.now())})`);
  applyScheduleRowStates();
  return true;
}

// Zahl aus einem optionalen Feld: leer (oder vom Browser verworfen, dann value === '') → null.
// Number('') wäre 0.
function readOptionalNumberInput(id) {
  const raw = document.getElementById(id)?.value;
  const text = raw == null ? '' : String(raw).trim();
  if (text === '') return null;
  const value = Number(text);
  return Number.isFinite(value) ? value : null;
}

// Standard-Sollwerte des Zeitplans: Feld und Name in /api/schedule/config. Leer = kein Standard,
// außer beim Netz-Sollwert: ohne ihn bliebe nach einer Regel deren Sollwert am Gerät stehen.
const SCHEDULE_DEFAULT_FIELDS = [
  { id: 'defaultGridSetpointInput', key: 'defaultGridSetpointW', label: 'Grid', unit: 'W' },
  { id: 'defaultChargeCurrentInput', key: 'defaultChargeCurrentA', label: 'Charge', unit: 'A' },
  { id: 'defaultFeedExcessDcPvInput', key: 'defaultFeedExcessDcPv', label: 'DC', unit: '' }
];
// Zuletzt von der Box geladene Standards; null = nie geladen, dann wird keiner gespeichert.
let scheduleDefaultsLoaded = null;

function showScheduleDefaults(config) {
  scheduleDefaultsLoaded = {};
  for (const { id, key } of SCHEDULE_DEFAULT_FIELDS) {
    const value = config?.[key] ?? null;
    scheduleDefaultsLoaded[key] = value;
    const input = document.getElementById(id);
    if (input) input.value = value === null ? '' : value;
  }
}

// Nur, was gegenüber dem geladenen Stand geändert wurde (T12-1): Das Speichern einer Regel schrieb sonst
// jedes Mal alle Standards fest, auch eine bloße Vorbelegung. Ein geleertes Ladestromfeld hebt den Standard auf (null).
function changedScheduleDefaults() {
  const body = {};
  if (!scheduleDefaultsLoaded) return { body };
  for (const { id, key, label } of SCHEDULE_DEFAULT_FIELDS) {
    const input = document.getElementById(id);
    if (!input) continue;
    const text = String(input.value ?? '').trim();
    // Der Browser liefert '' auch für unlesbare Eingaben: die heben nichts auf.
    if (input.validity?.badInput || (text !== '' && !Number.isFinite(Number(text)))) return { error: `${label}: keine gültige Zahl.` };
    const value = text === '' ? null : Number(text);
    if (value === scheduleDefaultsLoaded[key]) continue;
    if (key === 'defaultGridSetpointW' && value === null) return { error: 'Grid darf nicht leer sein, der Wert gilt ohne aktive Regel. Für „weder beziehen noch einspeisen“ 0 eintragen.' };
    if (key === 'defaultFeedExcessDcPv' && value !== 0 && value !== 1) return { error: 'DC: nur 0 oder 1.' };
    body[key] = value;
  }
  return { body };
}

function describeScheduleDefaults(body) {
  return SCHEDULE_DEFAULT_FIELDS.filter(({ key }) => key in body)
    .map(({ key, label, unit }) => (body[key] === null ? `${label} aufgehoben` : `${label} ${body[key]} ${unit}`.trim())).join(', ');
}

async function postSchedule(path, body) {
  const res = await apiFetch(path, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body)
  });
  const out = await res.json().catch(() => ({}));
  if (!res.ok || !out.ok) throw new Error(out.detail || out.error || String(res.status));
  return out;
}

// Endet eine Ladestrom-Regel, schreibt DVhub nur den Standard zurück. Ohne ihn bliebe ihr Wert am Gerät stehen (0 A = lädt nicht mehr).
const CHARGE_DEFAULT_MISSING = 'Bitte unter „Standards“ bei „Charge (A)“ den Ladestrom eintragen, der nach der Regel wieder gelten soll. Sonst bliebe der Akku auf dem Wert der Regel.';
function chargeRuleWithoutDefault(rules, body) {
  const after = 'defaultChargeCurrentA' in body ? body.defaultChargeCurrentA : scheduleDefaultsLoaded?.defaultChargeCurrentA;
  return after == null && rules.some((r) => r.target === 'chargeCurrentA' && r.enabled !== false);
}

// Knopf „Defaults speichern“. Die Regeltabelle bleibt, wie sie ist (auch ungespeicherte Zeilen).
async function saveScheduleDefaults() {
  if (!scheduleDefaultsLoaded) { setControlMsg('Nicht gespeichert: Die Standards sind noch nicht geladen. Bitte „Laden“ drücken.', true); return; }
  const { body, error } = changedScheduleDefaults();
  if (error) { setControlMsg(`Nicht gespeichert: ${error}`, true); return; }
  if (!Object.keys(body).length) { setControlMsg('Keine geänderten Standards.'); return; }
  if (body.defaultChargeCurrentA === null && scheduleLoadedRules === null) {
    setControlMsg('Nicht gespeichert: Der Zeitplan der Box ist nicht geladen. Bitte „Laden“ drücken.', true);
    return;
  }
  if (body.defaultChargeCurrentA === null && chargeRuleWithoutDefault(scheduleLoadedRules, body)) {
    setControlMsg(`Nicht gespeichert: ${CHARGE_DEFAULT_MISSING}`, true);
    return;
  }
  try {
    const out = await postSchedule('/api/schedule/config', body);
    showScheduleDefaults(out.config || { ...scheduleDefaultsLoaded, ...body });
    const done = out.persisted === false ? 'Standards übernommen' : 'Standards gespeichert';
    setControlMsg([`${done}: ${describeScheduleDefaults(body)}`, out.notice].filter(Boolean).join('. '), out.persisted === false);
  } catch (e) { setControlMsg(`Standards nicht gespeichert: ${e.message}`, true); }
}

/** Vor dem Ersetzen: Hat jemand anderes (App, zweiter Tab) den Zeitplan geändert? Grund zum Abbruch oder null. */
async function scheduleReplaceBlocked() {
  if (scheduleLoadedRules === null) return 'Der Zeitplan der Box ist nicht geladen. Bitte „Laden“ drücken.';
  let now;
  try {
    now = await fetchSchedule();
  } catch (e) { return `Der aktuelle Zeitplan ließ sich nicht prüfen (${e.message}).`; }
  const off = rulesSwitchedOffOnBox(scheduleLoadedRules, now.rules);
  adoptSwitchedOffRules(off);
  const offIds = new Set(off.map((rule) => manualRuleText({ ...rule, enabled: true })));
  const loaded = scheduleLoadedRules.map((rule) => (offIds.has(manualRuleText(rule)) ? { ...rule, enabled: false } : rule));
  const { onBox, gone } = changedManualRules(loaded, now.rules);
  if (!onBox.length && !gone.length) return null;
  const list = (rules) => rules.map((rule) => `${rule.start || '?'}–${rule.end || '?'}`).join(', ');
  const parts = [];
  if (onBox.length) parts.push(`neu oder geändert: ${list(onBox)}`);
  if (gone.length) parts.push(`gelöscht: ${list(gone)}`);
  const replace = typeof window.dvConfirm === 'function' && await window.dvConfirm(
    `Der Zeitplan wurde inzwischen anderswo geändert (${parts.join('; ')}). Mit deinem Stand ersetzen? Die Änderungen von dort gehen dann verloren.`,
    { title: 'Zeitplan geändert', okLabel: 'Ersetzen', cancelLabel: 'Abbrechen', variant: 'danger' });
  return replace ? null : 'Der Zeitplan wurde inzwischen anderswo geändert. „Laden“ zeigt den neuen Stand, eigene ungespeicherte Zeilen gehen dabei verloren.';
}

async function saveScheduleDash() {
  const blocked = await scheduleReplaceBlocked();
  if (blocked) return setControlMsg(`Nicht gespeichert: ${blocked}`, true);
  const rules = collectScheduleRows();
  const defaults = changedScheduleDefaults();
  if (defaults.error) return setControlMsg(`Nicht gespeichert: ${defaults.error}`, true);
  if (chargeRuleWithoutDefault(rules, defaults.body)) return setControlMsg(`Nicht gespeichert: ${CHARGE_DEFAULT_MISSING}`, true);

  // M20: der Leitstand schickt die vollständige DC-Einspeise-Liste — eine
  // gelöschte Zeile löscht ihre DC-Regel (auch die letzte).
  const answers = [];
  try {
    answers.push(await postSchedule('/api/schedule/rules', { rules, replaceDcFeedRules: true }));
  } catch (e) { return setControlMsg(`Regeln nicht gespeichert: ${e.message}`, true); }

  const changed = Object.keys(defaults.body).length > 0;
  if (changed) {
    try {
      answers.push(await postSchedule('/api/schedule/config', defaults.body));
    } catch (e) { return setControlMsg(`Regeln gespeichert, Standards nicht: ${e.message}`, true); }
  }

  const gridCount = rules.filter((r) => r.target === 'gridSetpointW').length;
  const chargeCount = rules.filter((r) => r.target === 'chargeCurrentA').length;
  const dcExportCount = rules.filter((r) => r.target === 'dcExportMode').length;
  const dcFeedCount = rules.filter((r) => r.target === 'feedExcessDcPv').length;
  const dcPart = `${dcExportCount ? ` + ${dcExportCount} DC-Export` : ''}${dcFeedCount ? ` + ${dcFeedCount} DC-Einspeisung` : ''}`;
  const otherCount = rules.filter((r) => !SCHEDULE_TABLE_TARGETS.includes(r.target)).length;
  // Hinweise der Box, z. B. „gilt nur bis zum Neustart“ (persisted: false).
  const unsaved = answers.some((out) => out.persisted === false);
  const notices = [...new Set(answers.map((out) => out.notice).filter(Boolean))].join(' ');
  const saved = `${unsaved ? 'Übernommen' : 'Gespeichert'}: ${gridCount} Grid + ${chargeCount} Charge${dcPart}${otherCount ? ` + ${otherCount} weitere` : ''} Regeln`
    + (changed ? `; Standards: ${describeScheduleDefaults(defaults.body)}` : '')
    + (notices ? `. ${notices}` : '');
  if (await loadScheduleDash()) setControlMsg(saved, unsaved);
  else setControlMsg(`${saved}. Der neue Stand ließ sich nicht laden, bitte „Laden“ drücken.`, true);
}

function handleGlobalChartMouseUp() {
  if (!chartSelectionState.pointerDown) return;

  chartSelectionState.pointerDown = false;
  const selectedIndices = getSelectedChartIndices();
  const shouldCreateSingleSlot = selectedIndices.length === 1 && !chartSelectionState.didDrag;
  chartSelectionState.anchorIndex = null;
  chartSelectionState.didDrag = false;

  if (shouldCreateSingleSlot) {
    createScheduleRowsFromChartSelection(selectedIndices);
    const _tt = document.getElementById('tooltip'); if (_tt) _tt.style.display = 'none';
    return;
  }

  updateChartSelectionCallout();
}

// --- Kleine Börsenautomatik Dashboard Panel ---
let automationStagesDraft = [];

function createEmptyAutomationStage(index = 0) {
  return {
    id: `sma-stage-${index + 1}`,
    dischargeW: '',
    dischargeSlots: '',
    cooldownW: '',
    cooldownSlots: ''
  };
}

function addAutomationStage() {
  automationStagesDraft = [...automationStagesDraft, createEmptyAutomationStage(automationStagesDraft.length)];
  renderAutomationStages();
}

function removeAutomationStage(stageId) {
  automationStagesDraft = automationStagesDraft.filter((s) => s.id !== stageId);
  renderAutomationStages();
}

function serializeAutomationStages(stages = []) {
  return stages.map((stage) => ({
    dischargeW: stage.dischargeW === '' || stage.dischargeW == null ? null : Number(stage.dischargeW),
    dischargeSlots: stage.dischargeSlots === '' || stage.dischargeSlots == null ? null : Number(stage.dischargeSlots),
    cooldownW: stage.cooldownW === '' || stage.cooldownW == null ? null : Number(stage.cooldownW),
    cooldownSlots: stage.cooldownSlots === '' || stage.cooldownSlots == null ? null : Number(stage.cooldownSlots)
  }));
}

function renderAutomationStages() {
  const container = document.getElementById('automationStagesContainer');
  if (!container) return;
  container.innerHTML = '';

  automationStagesDraft.forEach((stage, index) => {
    const card = document.createElement('article');
    card.className = 'pricing-period-card';
    card.dataset.automationStageId = stage.id;
    card.innerHTML = `
      <div class="pricing-period-grid">
        <label class="settings-field">
          <span>Entladeleistung (W, negativ = Einspeisung)</span>
          <input type="number" data-stage-field="dischargeW" value="${escapeAttr(stage.dischargeW)}" />
        </label>
        <label class="settings-field">
          <span>Entlade-Slots (je 15 Min.)</span>
          <input type="number" min="0" data-stage-field="dischargeSlots" value="${escapeAttr(stage.dischargeSlots)}" />
        </label>
        <label class="settings-field">
          <span>Cooldown-Leistung (W, negativ = Einspeisung)</span>
          <input type="number" data-stage-field="cooldownW" value="${escapeAttr(stage.cooldownW)}" />
        </label>
        <label class="settings-field">
          <span>Cooldown-Slots (je 15 Min.)</span>
          <input type="number" min="0" data-stage-field="cooldownSlots" value="${escapeAttr(stage.cooldownSlots)}" />
        </label>
      </div>
      <button class="btn-small btn-danger remove-stage-btn" data-remove-stage="${escapeAttr(stage.id)}">Stufe entfernen</button>
    `;
    container.appendChild(card);
  });

  // Bind events
  container.querySelectorAll('.remove-stage-btn').forEach((btn) => {
    btn.addEventListener('click', () => removeAutomationStage(btn.dataset.removeStage));
  });
  container.querySelectorAll('[data-stage-field]').forEach((input) => {
    input.addEventListener('change', (e) => {
      const card = e.target.closest('[data-automation-stage-id]');
      const stageId = card?.dataset.automationStageId;
      const field = e.target.dataset.stageField;
      const stage = automationStagesDraft.find((s) => s.id === stageId);
      if (stage) { stage[field] = e.target.value; }
    });
  });
}

let automationGlobalMinSocPct = null;
let automationLastPlan = null;

function readAutomationMinSocPct() {
  const raw = document.getElementById('automationMinSocPct')?.value;
  const value = Number(raw);
  return raw === '' || raw == null || !Number.isFinite(value) ? 30 : Math.min(100, Math.max(0, value));
}

function readAutomationSafetyMargin() {
  const raw = document.getElementById('automationSafetyMargin')?.value;
  const value = Number(raw);
  return raw === '' || raw == null || !Number.isFinite(value) || value < 0 ? 1.5 : Math.min(100, value);
}

// Klartext zur Reserve: was bleibt im Akku, wohin sinkt die Grenze über Nacht,
// und was die Prognose-Anpassung gerade daraus macht.
function renderAutomationReserveNote() {
  const note = document.getElementById('automationReserveNote');
  if (!note) return;
  const reserve = readAutomationMinSocPct();
  const floor = automationGlobalMinSocPct;
  const aware = document.getElementById('automationForecastAware')?.checked === true;
  const marginWrap = document.getElementById('automationSafetyMarginWrap');
  if (marginWrap) marginWrap.hidden = !aware;
  const parts = [];
  parts.push(`Verkauft wird nur, was über der Reserve liegt: ${reserve} % bei Sonnenuntergang`
    + (floor != null && floor < reserve
      ? `, gleichmäßig sinkend bis eine Stunde nach Sonnenaufgang auf ${floor} % (Mindest-Ladestand des Wechselrichters).`
      : '.'));
  parts.push(aware
    ? `Prognose-Anpassung an: reicht die Sonne morgen, darf mehr verkauft werden; reicht die Energie nicht, wird nichts verkauft. ${readAutomationSafetyMargin()} kWh bleiben dabei als Sicherheitspuffer zusätzlich im Akku. Jede Verkaufsregel stoppt weiterhin an der eingestellten Reserve.`
    : 'Prognose-Anpassung aus: es gilt immer die eingestellte Reserve.');
  const plan = automationLastPlan;
  if (plan && plan.effectiveMinSocPct != null) {
    const reason = plan.forecastReserve?.hoardingActive ? ' — Prognose: Energie reicht nicht, kein Verkauf'
      : (plan.forecastAware && plan.forecastReserve?.reason === 'forecast_relaxed' ? ' (nach Prognose gesenkt)' : '');
    parts.push(`Letzter Plan: verkauft bis ${plan.effectiveMinSocPct} % Ladestand${reason}.`);
  }
  note.textContent = parts.join(' ');
}

async function loadAutomationConfig() {
  try {
    const res = await apiFetch('/api/schedule/automation/config');
    const data = await res.json();
    if (!data.ok) return;
    const c = data.config || {};

    const el = (id) => document.getElementById(id);
    if (el('automationEnabled')) el('automationEnabled').checked = !!c.enabled;
    if (el('automationSearchStart')) el('automationSearchStart').value = c.searchWindowStart || '14:00';
    if (el('automationSearchEnd')) el('automationSearchEnd').value = c.searchWindowEnd || '09:00';
    if (el('automationBatteryCapacity')) el('automationBatteryCapacity').value = c.batteryCapacityKwh ?? '';
    if (el('automationInverterEfficiency')) el('automationInverterEfficiency').value = c.inverterEfficiencyPct ?? 85;
    if (el('automationMaxDischargeW')) el('automationMaxDischargeW').value = c.maxDischargeW ?? -12000;
    if (el('automationMinSocPct')) el('automationMinSocPct').value = c.minSocPct ?? 30;
    // Akku-Werte der Anlage gelten auch für die Automatik: dann nur anzeigen.
    const plant = data.plantBattery || {};
    const lockTo = (id, value, text) => {
      const input = el(id);
      if (!input) return;
      input.disabled = value != null;
      input.title = value != null ? 'Kommt aus Einstellungen → Meine Anlage → Akku-Grenzen' : '';
      if (value != null) input.value = text;
    };
    lockTo('automationBatteryCapacity', plant.capacityKwh, plant.capacityKwh);
    lockTo('automationMaxDischargeW', plant.maxDischargeW, -plant.maxDischargeW);
    lockTo('automationInverterEfficiency', plant.efficiencyPct, plant.efficiencyPct);
    if (plant.efficiencyPct != null && el('automationInverterEfficiency')) el('automationInverterEfficiency').title = 'Gemessener Wirkungsgrad Akku → Netz, derselbe wie für EOS';
    if (el('automationForecastAware')) el('automationForecastAware').checked = c.forecastAware === true;
    if (el('automationSafetyMargin')) el('automationSafetyMargin').value = c.forecastSafetyMarginKwh ?? 1.5;
    automationGlobalMinSocPct = Number.isFinite(Number(data.globalMinSocPct)) ? Number(data.globalMinSocPct) : null;
    if (el('automationOptimizerNote')) el('automationOptimizerNote').hidden = data.optimizerEnabled !== true;
    // Betriebsart wird in den Einstellungen gestellt (Aus · Kleine Börsenautomatik
    // · EOS). Läuft die Optimierung, lässt sich die Automatik hier nicht
    // zusätzlich einschalten — ausschalten geht immer.
    if (el('automationEnabled')) {
      el('automationEnabled').disabled = data.optimizerEnabled === true && !c.enabled;
      el('automationEnabled').title = el('automationEnabled').disabled ? 'Betriebsart ist „EOS“ — umstellen unter Einstellungen → Betriebsart' : '';
    }
    renderAutomationReserveNote();

    // Load stages
    automationStagesDraft = (c.stages || []).map((s, i) => ({
      id: `sma-stage-${i + 1}`,
      dischargeW: s.dischargeW ?? '',
      dischargeSlots: s.dischargeSlots ?? '',
      cooldownW: s.cooldownW ?? '',
      cooldownSlots: s.cooldownSlots ?? ''
    }));
    renderAutomationStages();
  } catch (e) {
    console.error('Failed to load automation config:', e);
  }
}

async function saveAutomationConfig() {
  const el = (id) => document.getElementById(id);
  const config = {
    enabled: el('automationEnabled')?.checked ?? false,
    searchWindowStart: el('automationSearchStart')?.value || '14:00',
    searchWindowEnd: el('automationSearchEnd')?.value || '09:00',
    ...(el('automationBatteryCapacity')?.disabled ? {} : { batteryCapacityKwh: el('automationBatteryCapacity')?.value ? Number(el('automationBatteryCapacity').value) : null }),
    // Eine eingetippte 0 bleibt 0 — nur ein leeres Feld fällt zurück
    // (vorher machte `Number(v) || -12000` aus 0 W wieder -12000 W).
    ...(el('automationInverterEfficiency')?.disabled ? {} : { inverterEfficiencyPct: readOptionalNumberInput('automationInverterEfficiency') ?? 85 }),
    ...(el('automationMaxDischargeW')?.disabled ? {} : { maxDischargeW: readOptionalNumberInput('automationMaxDischargeW') ?? -12000 }),
    // 0 ist ein gültiger Wert (keine Reserve) — nur ein leeres Feld fällt auf 30 zurück.
    minSocPct: readAutomationMinSocPct(),
    forecastAware: el('automationForecastAware')?.checked === true,
    forecastSafetyMarginKwh: readAutomationSafetyMargin(),
    stages: serializeAutomationStages(automationStagesDraft)
  };

  try {
    const res = await apiFetch('/api/schedule/automation/config', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(config)
    });
    const data = await res.json();
    if (data.ok) {
      setControlMsg('Automation gespeichert \u2713 ' + new Date().toLocaleTimeString('de-DE'));
      // Reload schedule to see regenerated rules
      loadScheduleDash();
    }
  } catch (e) {
    console.error('Failed to save automation config:', e);
  }
}

async function replanAutomation() {
  const btn = document.getElementById('replanAutomationBtn');
  if (btn) { btn.disabled = true; btn.textContent = '…'; }
  try {
    const r = await apiFetch('/api/schedule/automation/replan', { method: 'POST' });
    const out = await r.json();
    if (!r.ok || !out.ok) {
      setControlMsg(`Replan fehlgeschlagen: ${out.error || r.status}`, true);
      return;
    }
    const kwhInfo = out.availableEnergyKwh != null ? ` (${out.availableEnergyKwh} kWh)` : '';
    setControlMsg(`Neu geplant: ${out.generatedRuleCount} Regeln${kwhInfo}`);
    await requestDashboardRefresh();
  } catch (e) {
    setControlMsg(`Replan-Fehler: ${e.message}`, true);
  } finally {
    if (btn) { btn.disabled = false; btn.textContent = 'Neu planen'; }
  }
}

// Render-signature of the last-built automation plan table. The 3 s status
// poll used to rebuild the tbody via innerHTML on EVERY tick even when the
// plan was unchanged — on iOS a DOM mutation burst kills momentum scrolling
// and "resets the view" while the operator is reading/scrolling the SMA panel
// (operator report 2026-06-13). Rebuild only when the plan actually changed.
let automationPlanRenderSig = null;

function renderAutomationStatus(scheduleData) {
  const sma = scheduleData?.smallMarketAutomation;
  if (!sma) return;

  const titleEl = document.getElementById('automationStatusTitle');
  const outcomeEl = document.getElementById('automationOutcome');
  const countEl = document.getElementById('automationRuleCount');
  const energyEl = document.getElementById('automationAvailableEnergy');

  const enabledEl = document.getElementById('automationEnabled');
  const isEnabled = enabledEl?.checked;

  if (titleEl) titleEl.textContent = sma.fallbackForEos ? 'Ersatz für EOS' : (isEnabled ? 'Aktiv' : 'Inaktiv');
  const optNote = document.getElementById('automationOptimizerNote');
  if (optNote && sma.fallbackForEos) {
    optNote.hidden = false;
    optNote.textContent = 'EOS liefert gerade keinen Plan. Die Kleine Börsenautomatik plant ersatzweise mit den Einstellungen unten, bis EOS wieder liefert.';
  }
  automationLastPlan = sma.plan || null;
  renderAutomationReserveNote();

  const outcomeLabels = {
    idle: 'Warte auf Ausführung',
    disabled: 'Deaktiviert',
    generated: 'Regeln generiert',
    no_slots: 'Keine passenden Slots',
    missing_sun_times_cache: 'Sonnendaten fehlen'
  };
  if (outcomeEl) outcomeEl.textContent = outcomeLabels[sma.lastOutcome] || sma.lastOutcome || '\u2014';
  if (countEl) countEl.textContent = sma.generatedRuleCount != null ? `${sma.generatedRuleCount} Regeln aktiv` : '';
  if (energyEl) {
    if (sma.availableEnergyKwh != null) {
      const plan = sma.plan;
      const dynInfo = plan?.dynamicSocFloor
        ? ` (Min-SOC ${plan.effectiveMinSocPct}% statt ${plan.minSocPct}%)`
        : '';
      const pvInfo = plan?.pvFeedInW > 0 ? ` + ${plan.pvFeedInW} W PV` : '';
      energyEl.textContent = `${sma.availableEnergyKwh} kWh verfügbar${pvInfo}${dynInfo}`;
    } else {
      energyEl.textContent = '';
    }
  }

  // Render plan summary
  const planContainer = document.getElementById('automationPlanSummary');
  const plan = sma.plan;
  if (!planContainer) return;

  // The container ships with `class="u-hidden"` (rule `display: none !important`).
  // Toggling `style.display` alone cannot override !important — must add/remove
  // the class. Regression from 08-11 (style="display:none" → class="u-hidden").
  if (!plan || !plan.selectedSlots?.length) {
    planContainer.classList.add('u-hidden');
    return;
  }

  planContainer.classList.remove('u-hidden');
  const computedEl = document.getElementById('planComputedAt');
  const budgetEl = document.getElementById('planEnergyBudget');
  const revenueEl = document.getElementById('planEstimatedRevenue');

  if (computedEl) {
    const d = new Date(plan.computedAt);
    computedEl.textContent = `Berechnet: ${d.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' })}`;
  }
  if (budgetEl) {
    const parts = [];
    if (plan.availableEnergyKwh != null) parts.push(`${plan.availableEnergyKwh} kWh Batterie`);
    if (plan.pvFeedInW > 0) parts.push(`${plan.pvFeedInW} W PV`);
    if (plan.currentSocPct != null) {
      const effectiveMin = plan.effectiveMinSocPct ?? plan.minSocPct ?? 0;
      const configuredMin = plan.minSocPct ?? 0;
      let socText = `SOC ${plan.currentSocPct}% \u2192 ${effectiveMin}%`;
      if (plan.dynamicSocFloor) {
        socText += ` (statt ${configuredMin}%, Sonnenaufgang)`;
      }
      parts.push(socText);
    }
    budgetEl.textContent = parts.join(' \u2022 ') || '\u2014';
  }
  if (revenueEl) {
    const eur = plan.estimatedRevenueCt != null ? (Math.round(plan.estimatedRevenueCt * 100) / 100).toFixed(2) : null;
    revenueEl.textContent = eur != null ? `\u2248 ${eur} \u20ac Erl\u00f6s` : '';
  }

  const tbody = document.getElementById('planSlotRows');
  if (tbody) {
    const sig = `${plan.computedAt}|${plan.selectedSlots.length}|${plan.estimatedRevenueCt ?? ''}`;
    if (sig !== automationPlanRenderSig) {
      automationPlanRenderSig = sig;
      tbody.innerHTML = '';
      for (const slot of plan.selectedSlots) {
        const tr = document.createElement('tr');
        tr.className = 'sched-row-automation';
        const powerLabel = slot.powerW != null ? `${Number(slot.powerW).toLocaleString('de-DE')} W` : '\u2014';
        tr.innerHTML = `<td>${escapeAttr(slot.time || '\u2014')}</td><td>${escapeAttr(powerLabel)}</td><td>${escapeAttr(slot.priceCtKwh != null ? (Number(slot.priceCtKwh)).toFixed(2) : '\u2014')} ct/kWh</td>`;
        tbody.appendChild(tr);
      }
    }
  }
}

function renderVpnCard(vpn) {
  const card = document.getElementById('vpnCard');
  if (!card) return;
  if (!vpn || !vpn.enabled) { card.style.display = 'none'; return; }
  card.style.display = '';

  const statusLabels = {
    connected: 'Verbunden',
    connecting: 'Verbinde...',
    disconnected: 'Getrennt',
    error: 'Fehler'
  };
  const statusTone = vpn.status === 'connected' ? 'ok' : (vpn.status === 'error' ? 'off' : '');
  setText('vpnStatus', statusLabels[vpn.status] || vpn.status || '-', statusTone);
  setText('vpnTunIp', vpn.tunIp || '-');

  if (vpn.uptimeSeconds != null && vpn.uptimeSeconds > 0) {
    const h = Math.floor(vpn.uptimeSeconds / 3600);
    const m = Math.floor((vpn.uptimeSeconds % 3600) / 60);
    setText('vpnUptime', h > 0 ? `${h}h ${m}m` : `${m}m`);
  } else {
    setText('vpnUptime', '-');
  }

  setText('vpnReconnects', String(vpn.reconnectAttempts || 0));

  const certWarn = document.getElementById('vpnCertWarn');
  if (certWarn) {
    if (vpn.certDaysRemaining != null && vpn.certDaysRemaining <= 30) {
      certWarn.style.display = '';
      setText('vpnCertDays', `${vpn.certDaysRemaining} Tage`);
    } else {
      certWarn.style.display = 'none';
    }
  }
}

function wireNavToggle() {
  const toggle = document.getElementById('navToggle');
  const nav = document.getElementById('topbarNav');
  if (!toggle || !nav) return;
  // Plan 09.1-05: common.js now also wires this on every page that ships
  // the Aurora topbar. Honour its dataset guard so we don't double-bind
  // on index.html (would produce a no-op + class flicker on each click).
  if (toggle.dataset.navToggleWired === '1') return;
  toggle.dataset.navToggleWired = '1';
  toggle.addEventListener('click', () => {
    const isOpen = nav.classList.toggle('is-open');
    toggle.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
  });
  nav.querySelectorAll('a').forEach((a) => {
    a.addEventListener('click', () => {
      nav.classList.remove('is-open');
      toggle.setAttribute('aria-expanded', 'false');
    });
  });
}

function initDashboard() {
  initFlowDiagram();
  wireNavToggle();
  document.getElementById('vpnReconnectBtn')?.addEventListener('click', async () => {
    try {
      await apiFetch('/api/vpn/restart', { method: 'POST' });
    } catch { /* ignore */ }
  });
  document.getElementById('refreshEpex')?.addEventListener('click', refreshEpex);
  document.getElementById('loadScheduleBtn')?.addEventListener('click', () => loadScheduleDash());
  document.getElementById('saveScheduleBtn')?.addEventListener('click', saveScheduleDash);
  document.getElementById('addScheduleRowBtn')?.addEventListener('click', () => { openSlotEditor(null); });
  document.getElementById('emergencyStopBtn')?.addEventListener('click', handleEmergencyStop);
  document.getElementById('emergencyResumeBtn')?.addEventListener('click', handleEmergencyResume);
  document.getElementById('manualGridBtn')?.addEventListener('click', manualWriteGrid);
  document.getElementById('manualChargeBtn')?.addEventListener('click', manualWriteCharge);
  document.getElementById('manualMaxDischargeBtn')?.addEventListener('click', manualWriteMaxDischarge);
  // M14b Feldtest: Abregelung testen (X min) — echter Pfad, selbst-ablaufendes Lease.
  document.getElementById('curtailTestNegBtn')?.addEventListener('click', () => startCurtailTest('negativePrice'));
  document.getElementById('curtailTestDvBtn')?.addEventListener('click', () => startCurtailTest('dv'));
  document.getElementById('curtailTestStopBtn')?.addEventListener('click', stopCurtailTest);
  document.getElementById('curtailTestProtocol')?.addEventListener('click', copyCurtailTestRaw);
  // Laufenden Test nach einem Reload wieder aufgreifen (Status + Protokoll).
  pollCurtailTest().then(() => { if (curtailTestLastRaw?.active) startCurtailTestPolling(); });
  // T-0118: Max-Discharge readback row -> inline editor (mirrors Min-SOC row).
  document.getElementById('maxDischargeRow')?.addEventListener('click', toggleMaxDischargeEditor);
  document.getElementById('maxDischargeRow')?.addEventListener('keydown', handleMaxDischargeRowKeydown);
  document.getElementById('maxDischargeSubmitBtn')?.addEventListener('click', handleMaxDischargeSubmit);
  document.querySelectorAll('#maxDischargeEditor [data-md]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const input = document.getElementById('maxDischargeInput');
      if (input) input.value = btn.getAttribute('data-md');
    });
  });
  document.getElementById('minSocRow')?.addEventListener('click', toggleMinSocEditor);
  document.getElementById('minSocRow')?.addEventListener('keydown', handleMinSocRowKeydown);
  document.getElementById('minSocSlider')?.addEventListener('input', (event) => {
    syncMinSocEditorPreview(event?.target?.value);
  });

  // --- Dedicated "Defaults speichern" button ---
  document.getElementById('saveDefaultsBtn')?.addEventListener('click', saveScheduleDefaults);
  document.getElementById('minSocSubmitBtn')?.addEventListener('click', handleMinSocSubmit);
  document.getElementById('createSelectionScheduleBtn')?.addEventListener('click', () => {
    createScheduleRowsFromChartSelection();
  });

  window.addEventListener('mouseup', handleGlobalChartMouseUp);
  window.addEventListener('dvhub:unauthorized', () => {
    setControlMsg(window.DVhubCommon.ACCESS_DENIED, true);
  });

  document.getElementById('addAutomationStageBtn')?.addEventListener('click', addAutomationStage);
  document.getElementById('saveAutomationConfigBtn')?.addEventListener('click', saveAutomationConfig);
  document.getElementById('automationMinSocPct')?.addEventListener('input', renderAutomationReserveNote);
  document.getElementById('automationForecastAware')?.addEventListener('change', renderAutomationReserveNote);
  document.getElementById('automationSafetyMargin')?.addEventListener('input', renderAutomationReserveNote);

  // SMA <details> summary contains the Aktiv toggle — stop the click from
  // bubbling so toggling 'Aktiv' doesn't also collapse/expand the panel.
  document.getElementById('automationEnabledLabel')?.addEventListener('click', (e) => {
    e.stopPropagation();
  });
  document.getElementById('replanAutomationBtn')?.addEventListener('click', replanAutomation);

  updateChartSelectionCallout();
  syncMinSocEditorPreview(document.getElementById('minSocSlider')?.value);
  loadAutomationConfig();
  loadScheduleDash().catch(() => {});
  requestDashboardRefresh().catch(() => {});
  setInterval(() => {
    requestDashboardRefresh().catch(() => {});
  }, 3000);
}

const dashboardApi = {
  buildScheduleWindowsFromSelection,
  collectScheduleRulesFromRowState,
  computeMinSocRenderState,
  computeSungrowBatteryView,
  computeDynamicGrossImportCtKwh,
  describeSlotControl,
  estimateSlotEconomics,
  scheduleSlotWindowMs,
  createPriceChartScale,
  createMinSocPendingState,
  createDashboardRefreshTask,
  createRefreshCoordinator,
  createChartOverlayLoader,
  fetchJsonWithin,
  formatChartCentValue,
  getDashboardLogUrl,
  getChartHighlightSets,
  collectOptimizerSlotTimestamps,
  buildPriceForecastRows,
  priceChartImportSeries,
  priceChartImportBandSeries,
  togglePriceChartLegend,
  priceForecastTooltipLines,
  priceChartMetaText,
  groupScheduleRulesForDashboard,
  inferChartSlotMs,
  isScheduleWindowExpired,
  normalizeChartSelectionIndices,
  resolveMinSocPendingState,
  resolveDvControlIndicators,
  renderSystemWarnings,
  submitMinSocUpdate
};

if (typeof window !== 'undefined') {
  window.DVhubDashboard = dashboardApi;
}
if (typeof globalThis !== 'undefined') {
  globalThis.DVhubDashboard = dashboardApi;
}
if (typeof document !== 'undefined' && typeof document.getElementById === 'function') {
  initDashboard();
}
