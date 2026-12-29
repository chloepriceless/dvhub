const common = window.DVhubCommon || {};
const { apiFetch } = common;

const historyChartInstances = {};

const ENERGY_CHART_MODE_KEY = 'dvhub.history.energyChartMode';

const ENERGY_CHART_MODES = ['flows', 'lines', 'sankey'];

function readEnergyChartMode() {
  try {
    const stored = window?.localStorage?.getItem(ENERGY_CHART_MODE_KEY);
    return ENERGY_CHART_MODES.includes(stored) ? stored : 'flows';
  } catch { return 'flows'; }
}

function writeEnergyChartMode(mode) {
  try {
    const normalized = ENERGY_CHART_MODES.includes(mode) ? mode : 'flows';
    window?.localStorage?.setItem(ENERGY_CHART_MODE_KEY, normalized);
  } catch { /* ignore */ }
}

// Karten-Dichte (Christin 2026-06-14): max. Karten pro Reihe auf breiten Schirmen
// (Default 4 = Breite der dv-grid). CSS-Media-Queries kappen --history-cols auf
// schmalen Schirmen; hier wird nur der User-Wunschwert auf :root gesetzt.
const CARD_COLS_KEY = 'dvhub.history.cardCols';
const CARD_COLS_DEFAULT = 4;
function readCardCols() {
  try {
    const n = parseInt(window?.localStorage?.getItem(CARD_COLS_KEY), 10);
    return (n >= 1 && n <= 6) ? n : CARD_COLS_DEFAULT;
  } catch { return CARD_COLS_DEFAULT; }
}
function writeCardCols(n) {
  try { window?.localStorage?.setItem(CARD_COLS_KEY, String(n)); } catch { /* ignore */ }
}
function applyCardCols(n) {
  try { document.documentElement.style.setProperty('--history-cols', String(n)); } catch { /* ignore */ }
}

const historyState = {
  loading: false,
  backfillBusy: false,
  lastSummary: null,
  chartCursorByMount: {},
  aggregateModeByView: {},
  energyChartMode: readEnergyChartMode(),
  detailsExpanded: false,
  statusInfoExpanded: false,
  statusInfoHtml: '',
  dvPriceMode: 'chart'   // DV-Jahreskarte: 'chart' | 'table'
};

// ─── Pro-Gating der Historie-Zeiträume (Christin 2026-07-07) ────────────────
// Nur die Tagesansicht ist frei. Ohne aktive Pro-Lizenz werden Woche/Monat/Jahr/
// Alle im #historyView-Dropdown mit 🔒 markiert; wählt man einen dieser Einträge,
// öffnet sich das Pro-Modal und die Auswahl springt zurück auf „Tag". Der Server
// (routes-api.js) lehnt view!=day ohne Lizenz mit 403 pro_required ab — dieser
// Client-Lock ist die UX-Schicht davor, KEIN Sicherheitsersatz.
const HISTORY_PREMIUM_VIEWS = ['week', 'month', 'year', 'all'];
const HISTORY_PRO_FEATURE = 'history-multiperiod';
const HISTORY_VIEW_LABELS = { day: 'Tag', week: 'Woche', month: 'Monat', year: 'Jahr', all: 'Alle' };
// null = noch unbekannt (fail-open: Auswahl erlaubt, notfalls gated der Server);
// true = Pro aktiv (keine Sperre); false = keine aktive Lizenz (Sperre + 🔒).
let historyProActive = null;

function currentDateValue() {
  const now = new Date();
  return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, '0')}-${String(now.getDate()).padStart(2, '0')}`;
}

function byId(id) {
  return typeof document !== 'undefined' ? document.getElementById(id) : null;
}

function setText(id, value) {
  const element = byId(id);
  if (!element) return;
  element.textContent = value;
  // „—“ (kein Wert) immer in normaler Textfarbe, nie grün/rot wie ein Betrag (M34).
  element.classList?.toggle('is-empty', value === NO_VALUE);
}

function setHtml(id, value) {
  const element = byId(id);
  if (element) element.innerHTML = value;
}

function setHidden(id, hidden) {
  const element = byId(id);
  if (element) element.hidden = Boolean(hidden);
}

function numField(item, key) {
  return Number(item?.[key] || 0);
}

function setBanner(text, kind = 'info') {
  const banner = byId('historyBanner');
  if (!banner) return;
  banner.className = `status-banner ${kind}`;
  setText('historyBannerText', text);
}

function renderStatusInfo() {
  const toggle = byId('historyStatusInfoToggle');
  const info = byId('historyStatusInfo');
  if (toggle) {
    toggle.hidden = !historyState.statusInfoHtml;
    toggle.textContent = historyState.statusInfoExpanded ? 'Info ausblenden' : 'Info';
    toggle.ariaExpanded = historyState.statusInfoExpanded ? 'true' : 'false';
  }
  if (info) {
    info.innerHTML = historyState.statusInfoHtml;
    info.hidden = !historyState.statusInfoExpanded;
  }
}

function setStatusInfo(html = '') {
  historyState.statusInfoHtml = html;
  renderStatusInfo();
}

// Sweep package 6: delegate to the shared common.js round2 (no local duplicate).
// Falls back to an inline copy if common.js is unavailable at call time.
const round2 = common.round2 || ((value) => {
  const numeric = Number(value || 0);
  const sign = numeric < 0 ? -1 : 1;
  return sign * (Math.round((Math.abs(numeric) + Number.EPSILON) * 100) / 100);
});

function hasFiniteNumber(value) {
  return value !== null && value !== '' && Number.isFinite(Number(value));
}

function fmtEur(value) {
  if (!Number.isFinite(Number(value))) return '-';
  return `${Number(value).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} €`;
}

// Netzbezug = Hauslast-Anteil + Netz→Akku + übriger Bezug. Ohne Werte (z. B. alte Zeiträume) keine
// Aufschlüsselung. Der übrige Bezug ist nicht nur Eigenverbrauch/Verluste: Die Hauslast ist anteilig je
// Viertelstunde verteilt — lädt PV gleichzeitig den Akku, landet ein Teil des Netzstroms rechnerisch dort
// (Codex 8f89b1a2 P2). Daher „übriger Netzbezug“ mit Erklärung, nicht „Verluste“. Reste unter 0 zählen als 0.
function importBreakdown(kpis) {
  if (!hasFiniteNumber(kpis?.importKwh) || !hasFiniteNumber(kpis?.gridShareKwh)) return null;
  const importKwh = Number(kpis.importKwh);
  const homeKwh = Math.min(Number(kpis.gridShareKwh), importKwh);
  // Beide Akkus (zweite GX-Anlage: secondGridToBatteryKwh, Codex 8f89b1a2 P2).
  const toBatteries = (hasFiniteNumber(kpis?.gridToBatteryKwh) ? Number(kpis.gridToBatteryKwh) : 0) + Number(kpis?.secondGridToBatteryKwh || 0);
  const batteryKwh = Math.max(0, Math.min(toBatteries, importKwh - homeKwh));
  const lossKwh = Math.max(0, round2(importKwh - homeKwh - batteryKwh));
  return { homeKwh: round2(homeKwh), batteryKwh: round2(batteryKwh), lossKwh };
}

function fmtKwh(value) {
  if (!Number.isFinite(Number(value))) return '-';
  return `${Number(value).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} kWh`;
}

function fmtCt(value) {
  if (!Number.isFinite(Number(value))) return '-';
  return `${Number(value).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} ct/kWh`;
}

function fmtHours(value) {
  if (!Number.isFinite(Number(value))) return '-';
  return `${Number(value).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} h`;
}

function fmtPct(value) {
  if (!Number.isFinite(Number(value))) return '-';
  return `${Number(value).toLocaleString('de-DE', { minimumFractionDigits: 1, maximumFractionDigits: 1 })} %`;
}

// Sweep package 6: delegate to the canonical common.js escapeHtml (no local
// duplicate). Falls back to an inline copy if common.js is unavailable.
const escapeHtml = common.escapeHtml || ((value) => String(value ?? '')
  .replaceAll('&', '&amp;')
  .replaceAll('<', '&lt;')
  .replaceAll('>', '&gt;')
  .replaceAll('"', '&quot;')
  .replaceAll("'", '&#39;'));

function renderBackfillButtonState() {
  const button = byId('historyBackfillBtn');
  if (!button) return;
  button.disabled = historyState.backfillBusy;
  button.textContent = historyState.backfillBusy ? 'Preise werden geladen...' : 'Preise nachladen';
}

function renderKpis(summary) {
  const kpis = summary?.kpis;
  const cost = importCostEur(kpis);
  const pvCost = kpis?.pvCostEur || 0;
  const batCost = kpis?.batteryCostEur || 0;
  const revenue = kpis?.exportRevenueEur || 0;
  const net = cashNetEur(kpis);
  const avoided = kpis?.avoidedImportGrossEur || 0;
  const gross = grossReturnEur(kpis);

  // Karte 1: Energiekosten (reiner Netzbezug) + Karte 2: Gestehungskosten (PV + Akku)
  setText('historyKpiTotalCost', fmtEur(-Math.abs(cost)));
  setText('historyKpiCost', fmtEur(-Math.abs(cost)));
  setText('historyKpiImportKwh', fmtKwh(kpis?.importKwh || 0));
  // Netzbezug aufgeschlüsselt (Christin 05.12.2026): Hauslast + in den Akku + Rest (Eigenverbrauch der
  // Geräte, Verluste) ergeben genau den Netzbezug am Zähler. Die Hauslast ist derselbe Wert wie
  // „Verbrauch → davon aus Netz“, damit beide Karten zusammenpassen.
  const importSplit = importBreakdown(kpis);
  setText('historyKpiImportHome', importSplit ? fmtKwh(importSplit.homeKwh) : '-');
  setText('historyKpiImportBattery', importSplit ? fmtKwh(importSplit.batteryKwh) : '-');
  setText('historyKpiImportLoss', importSplit ? fmtKwh(importSplit.lossKwh) : '-');
  setText('historyKpiGestehungTotal', fmtEur(-Math.abs(pvCost + batCost)));
  setText('historyKpiAvoidedPvCost', fmtEur(-Math.abs(pvCost)));
  setText('historyKpiAvoidedBatteryCost', fmtEur(-Math.abs(batCost)));

  // Karte 2: Energieeinnahmen
  setText('historyKpiTotalRevenue', fmtEur(revenue));
  setText('historyKpiRevenue', fmtEur(revenue));

  // Karte 3: Netto Cashflow
  setText('historyKpiNet', fmtEur(net));
  setText('historyKpiCashIn', fmtEur(revenue));
  setText('historyKpiCashOut', fmtEur(-Math.abs(cost)));

  // Karte 4: Vermiedene Kosten (Bezugspreis-Modus)
  const oppCost = kpis?.opportunityCostEur || 0;
  const oppCostPv = kpis?.opportunityCostPvEur || 0;
  const oppCostBat = kpis?.opportunityCostBatteryEur || 0;
  const avoidedPv = kpis?.avoidedImportPvGrossEur || 0;
  const avoidedBat = kpis?.avoidedImportBatteryGrossEur || 0;
  // Store for toggle
  window._historyKpiCache = { avoided, avoidedPv, avoidedBat, oppCost, oppCostPv, oppCostBat, net, gross, pvCost, batCost };
  setText('historyKpiAvoided', fmtEur(avoided));
  setText('historyKpiAvoidedPvGross', fmtEur(avoidedPv));
  setText('historyKpiAvoidedBatteryGross', fmtEur(avoidedBat));
  // Marktwert-Modus Werte
  setText('historyKpiAvoidedPvMarket', fmtEur(round2(avoidedPv - oppCostPv)));
  setText('historyKpiAvoidedBatMarket', fmtEur(round2(avoidedBat - oppCostBat)));
  setText('historyKpiOppCost', fmtEur(-Math.abs(oppCost)));

  // Karte 5: Energiebilanz — Verbrauch (Hauslast) nach Quelle aufgeschlüsselt.
  // loadKwh ist der gemessene Hausverbrauch; pvShareKwh/batteryShareKwh/
  // gridShareKwh sind die proportional auf die Last verteilten Anteile aus
  // PV-direkt, Akku und Netzbezug — sie summieren sich zu loadKwh.
  // (NICHT selfConsumptionKwh verwenden: das ist eine pro-Slot doppelt
  // gerundete Summe und driftet über ein Jahr um ~1-2 kWh von loadKwh ab —
  // genau die "Werte gehen nicht überein"-Diskrepanz.)
  setText('historyKpiPv', fmtKwh(kpis?.pvKwh));
  setText('historyKpiConsumption', fmtKwh(kpis?.loadKwh));
  setText('historyKpiConsPv', fmtKwh(kpis?.pvShareKwh));
  // Akku der zweiten GX-Anlage (21.10.2026, Chrissi: „kannst die Akkus dort
  // getrennt aufzeigen“): „davon aus Akku“ zeigt dann beide Akkus, die Zeile
  // „davon Akku 2“ darunter seinen Teil. Ohne Akku-2-Werte bleibt die Zeile
  // versteckt und die Akku-Zeile genau wie bisher.
  const secondConsKwh = Number(kpis?.secondBatteryShareKwh || 0);
  setText('historyKpiConsBattery', fmtKwh(secondConsKwh > 0 ? round2(Number(kpis?.batteryShareKwh || 0) + secondConsKwh) : kpis?.batteryShareKwh));
  setText('historyKpiConsBattery2', fmtKwh(secondConsKwh));
  setHidden('historyKpiConsBattery2Row', !(secondConsKwh > 0));
  setText('historyKpiConsGrid', fmtKwh(kpis?.gridShareKwh));
  setText('historyKpiExport', fmtKwh(kpis?.exportKwh));
  // Einspeisung aufschlüsseln: PV→Netz vs Akku→Netz (Arbitrage). Akku-Export war
  // bisher in der Gesamt-Einspeisung unsichtbar (Christin 2026-06-14).
  setText('historyKpiExportPv', hasFiniteNumber(kpis?.solarToGridKwh) ? fmtKwh(kpis.solarToGridKwh) : '-');
  const secondExportKwh = Number(kpis?.secondBatteryToGridKwh || 0);
  setText('historyKpiExportBattery', hasFiniteNumber(kpis?.batteryToGridKwh)
    ? fmtKwh(secondExportKwh > 0 ? round2(Number(kpis.batteryToGridKwh) + secondExportKwh) : kpis.batteryToGridKwh)
    : '-');
  setText('historyKpiExportBattery2', fmtKwh(secondExportKwh));
  setHidden('historyKpiExportBattery2Row', !(secondExportKwh > 0));
  // Energieverluste:
  //  - Akku-Verlust = geladen − entladen (Round-Trip-Verlust des Akkus)
  //  - Akku-Wirkungsgrad = entladen / geladen
  //  - Gesamtverlust = (PV + Bezug) − (Verbrauch + Einspeisung) — die
  //    Energie-Bilanz-Differenz: alles was rein ging und nicht als Nutz-
  //    energie wieder raus kam (Akku-Round-Trip + Wechselrichter + Standby).
  const batChargeKwh = Number(kpis?.batteryChargeKwh || 0);
  const batDischargeKwh = Number(kpis?.batteryDischargeKwh || 0);
  // SoC-Randkorrektur (Christin 2026-06-14): der Akku-Ladestand am Anfang/Ende
  // des Fensters überträgt Energie über die Grenze (abends voll aus dem Vormonat,
  // Akku mit in den Folgemonat). batteryStoredDeltaKwh = (SoC_Ende − SoC_Start) ×
  // Kapazität wird von Akku- UND Gesamtverlust abgezogen, sonst zählt gespeicherte
  // (nicht verlorene) Energie als Verlust. Fehlt das Feld (kein SoC, z.B. vor
  // 2026-03-26) → 0 → unkorrigiert wie früher.
  const storedDeltaKwh = Number(kpis?.batteryStoredDeltaKwh || 0);
  const batteryLoss = round2(batChargeKwh - batDischargeKwh - storedDeltaKwh);
  // Wirkungsgrad über die abgeschlossenen Zyklen: entladen / (geladen − gespeichert).
  const effDenom = batChargeKwh - storedDeltaKwh;
  const batteryEff = effDenom > 0 ? round2((batDischargeKwh / effDenom) * 100) : null;
  // Akku 2 (zweite GX-Anlage) steckt nicht im Hausverbrauch: was er im Fenster
  // mehr gespeichert hat, ist ebenfalls kein Verlust (Codex Runde 4). Das
  // Backend liefert nur den Anteil der lokalen Abschnitte: in VRM-Slots steckt
  // Akku 2 schon im Verbrauch (Review 25.10.2026).
  const secondStoredDeltaKwh = Number(kpis?.secondBatteryStoredDeltaKwh || 0);
  const totalLoss = round2(
    (Number(kpis?.pvKwh || 0) + Number(kpis?.importKwh || 0))
    - (Number(kpis?.loadKwh || 0) + Number(kpis?.exportKwh || 0))
    - storedDeltaKwh
    - secondStoredDeltaKwh
  );
  setText('historyKpiBatteryLoss', fmtKwh(batteryLoss));
  setText('historyKpiBatteryEff', batteryEff != null ? fmtPct(batteryEff) : '-');
  setText('historyKpiTotalLoss', fmtKwh(totalLoss));
  // Transparenz: SoC-Korrektur im Tooltip, wenn angewandt.
  const lossEl = document.getElementById('historyKpiBatteryLoss');
  if (lossEl) {
    if (kpis?.batteryStoredDeltaKwh != null && hasFiniteNumber(kpis?.batterySocStartPct)) {
      lossEl.title = `SoC-korrigiert: Ladestand ${fmtPct(kpis.batterySocStartPct)} → ${fmtPct(kpis.batterySocEndPct)} `
        + `(ΔSpeicher ${fmtKwh(storedDeltaKwh)} abgezogen). Roh: geladen ${fmtKwh(batChargeKwh)} − entladen ${fmtKwh(batDischargeKwh)}.`;
    } else {
      lossEl.title = 'Akku-Verlust = geladen − entladen. (Keine SoC-Daten für dieses Fenster → ohne Randkorrektur.)';
    }
  }
  setText('historyKpiVbh', hasFiniteNumber(kpis?.pvFullLoadHours) ? fmtHours(kpis?.pvFullLoadHours) : '-');
  const cyclesEl = byId('historyKpiCycles');
  const cyclesLabelEl = byId('historyKpiCyclesLabel');
  if (cyclesEl) {
    if (hasFiniteNumber(kpis?.cycles)) {
      cyclesEl.textContent = `${Number(kpis.cycles).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} Zyklen`;
      if (cyclesLabelEl && hasFiniteNumber(kpis?.batteryNominalCapacityKwh)) {
        cyclesLabelEl.title = `Vollzyklen = kumulative Entladung ÷ ${Number(kpis.batteryNominalCapacityKwh).toFixed(1)} kWh Nennkapazität (0–100 %)`;
      }
    } else {
      cyclesEl.textContent = '-';
    }
  }

  // Karte 6: Gesamtbilanz + Gesamteinnahmen-Toggle
  // Default-Modus: gross (Einnahmen − Gestehungskosten).
  // Income-Modus: nur Brutto-Einnahmen (Energieeinnahmen + Vermiedene Kosten),
  // plus Marktwert-Erlös in Monat/Jahr/Alles-View.
  const exportRevenueEur = round2(Number(kpis?.exportRevenueEur || 0));
  setText('historyKpiBilanzAvoided', fmtEur(avoided));
  setText('historyKpiBilanzNet', fmtEur(net));
  setText('historyKpiBilanzGestehung', fmtEur(-Math.abs(pvCost + batCost)));
  setText('historyKpiBilanzExportRevenue', fmtEur(exportRevenueEur));
  setText('historyKpiBilanzAvoidedB', fmtEur(avoided));

  // Marktwert-Erlös (nur Monat/Jahr/Alles). Quelle:
  //   - month: periodMarketValueCtKwh (Monatsmarktwert, falls verfügbar) ODER Fallback
  //            auf annualMarketValueCtKwh (vorläufiger JMW aus laufenden Monatswerten)
  //   - year (laufendes Jahr): derived_monthly_running JMW (Fallback aus Monaten)
  //   - year (Vorjahr): official_annual JMW
  //   - all: Backend liefert aggregated value falls implementiert; sonst Anzeige "noch nicht verfügbar"
  // Wir vertrauen der Backend-Auflösung (history-runtime.js: applyPeriodPremiumDisplay)
  // und nutzen `periodMarketValueCtKwh` mit Fallback auf `annualMarketValueCtKwh`.
  const summaryView = String(summary?.view || '');
  const showMarketRow = summaryView === 'month' || summaryView === 'year' || summaryView === 'all';
  const marketRow = document.getElementById('historyKpiBilanzMarketRow');
  if (marketRow) marketRow.hidden = !showMarketRow;
  // Marktprämie (M34): eine Rechnung auf dem Server für linke Karte, „Tatsächlich (DV)“ und
  // „Gesamteinnahmen“. Der Browser rechnet nichts nach und holt keine Jahresansicht mehr.
  const marketPremiumEur = kpis?.marketPremiumEur;
  let marketRevenueEur = 0;
  let marketRevenueAvailable = false;
  if (showMarketRow) {
    if (hasFiniteNumber(marketPremiumEur)) {
      marketRevenueEur = round2(Number(marketPremiumEur));
      marketRevenueAvailable = true;
      setText('historyKpiBilanzMarketRevenue', fmtEur(marketRevenueEur));
    } else {
      setText('historyKpiBilanzMarketRevenue', NO_VALUE);
    }
    setText('historyKpiBilanzMarketLabel', 'Marktprämie');
  }

  const incomeBase = round2(exportRevenueEur + avoided);
  const incomeWithMarket = round2(incomeBase + (marketRevenueAvailable ? marketRevenueEur : 0));

  // Cache erweitern für beide Toggles (Marktwert + Bilanz/Einnahmen)
  window._historyKpiCache = {
    ...window._historyKpiCache,
    exportRevenueEur,
    incomeBase,
    incomeWithMarket,
    marketRevenueEur: marketRevenueAvailable ? marketRevenueEur : 0,
    marketRevenueAvailable,
    showMarketRow,
    gross
  };

  // Anzeige des Big-Numbers: respektiert den aktuellen Bilanz-Toggle-Modus.
  const bilanzToggle = document.getElementById('historyBilanzToggle');
  const incomeMode = bilanzToggle && bilanzToggle.dataset.mode === 'income';
  const displayedTotal = incomeMode ? incomeWithMarket : gross;
  setText('historyKpiGrossReturn', fmtEur(displayedTotal));

  // Karte: grün bei positiv, orange bei negativ (für aktuell angezeigten Wert)
  const bilanzCard = document.getElementById('historyKpiBilanzCard');
  if (bilanzCard) {
    const isPositive = displayedTotal >= 0;
    bilanzCard.dataset.accent = isPositive ? 'green' : 'orange';
    const bilanzValue = document.getElementById('historyKpiGrossReturn');
    if (bilanzValue) bilanzValue.style.color = isPositive ? 'var(--flow-green)' : 'var(--flow-orange)';
    const bilanzKicker = bilanzCard.querySelector('.calc-kicker');
    if (bilanzKicker) bilanzKicker.style.color = isPositive ? 'var(--flow-green)' : 'var(--flow-orange)';
  }

  // Netto Cashflow Karte: Farbe nach Vorzeichen
  const netValue = document.getElementById('historyKpiNet');
  if (netValue) netValue.style.color = net >= 0 ? 'var(--flow-green)' : 'var(--flow-orange)';

  // Karte 6a: §51 Förderverlängerung (umgestellt 2026-06-14).
  // Prominent: Volllastviertelstunden (§51a Abs. 2: Negativpreis-15min × 0,5).
  // Zeilen: Negativpreis-Viertelstunden (+ Stunden), VLV (+ Stunden),
  // Förderverlängerung in Monaten NUR in der Jahresansicht. Nebenzeilen:
  // kalibrierte abgeregelte Energie, tatsächliche Erzeugung, Pot. Erlös.
  // „Erwartet (Soll)" entfernt — war der alte statische PVGIS-Wert von vor der
  // Kalibrier-Umstellung. Sichtbar nur wenn die Anlage §51-betroffen ist.
  const negSlots = hasFiniteNumber(kpis?.negPriceQuarterHourCount) ? Number(kpis.negPriceQuarterHourCount) : null;
  const vlv = hasFiniteNumber(kpis?.volllastViertelstunden) ? Number(kpis.volllastViertelstunden) : null;
  const actualPvKwh = hasFiniteNumber(kpis?.pvKwh) ? Number(kpis.pvKwh) : null;
  const curtailedKwh = hasFiniteNumber(kpis?.curtailedPvKwh) ? Number(kpis.curtailedPvKwh) : null;
  // Pot. Erlös der abgeregelten Energie: bewertet mit dem Börsen-Durchschnittspreis
  // des Zeitraums (Christin 2026-06-14) — NICHT mit Produktionskosten/Marktwert.
  const avgSpotCtKwh = hasFiniteNumber(kpis?.avgSpotPriceCtKwh) ? Number(kpis.avgSpotPriceCtKwh) : null;
  // Bewertungsbasis des Börsen-Ø (Christin 2026-06-14): export-gewichteter
  // Spotpreis = identisch zur DV-Karte. Tag→Monatsfenster, sonst View-Periode.
  const spotBasis = kpis?.avgSpotPriceBasis;
  const spotBasisLabel = spotBasis === 'year' ? 'Jahr'
    : spotBasis === 'all' ? 'Gesamt'
    : spotBasis === 'week' ? 'Woche'
    : spotBasis === 'day' ? 'Tag'
    : 'Monat';
  const curtailedRevenueEur = (curtailedKwh != null && avgSpotCtKwh != null)
    ? (curtailedKwh * avgSpotCtKwh) / 100
    : null;
  // Ø abgeregelte Energie je abgeregelter Stunde (Christin 2026-06-14): zeigt,
  // wie sich der Gesamtwert zusammenbaut (z.B. Mai 689 / 78,75 h = 8,75 kWh/h).
  const curtailedPerHourKwh = (curtailedKwh != null && negSlots != null && negSlots > 0)
    ? curtailedKwh / (negSlots * 0.25)
    : null;
  const negRule = kpis?.negPriceRule;
  const curtailCard = document.getElementById('historyKpiCurtailmentCard');
  if (curtailCard) {
    const visible = !!negRule && negRule !== 'none';
    curtailCard.style.display = visible ? '' : 'none';
    if (visible) {
      // Prominent (große Zahl): kalibrierte abgeregelte Energie.
      setText('historyKpiCurtailedKwh', curtailedKwh != null ? fmtKwh(curtailedKwh) : '-');
      // Negativpreis-Viertelstunden + Stunden in Klammern.
      setText('historyKpiNegSlots', negSlots != null
        ? `${negSlots.toLocaleString('de-DE')} (${fmtHours(negSlots * 0.25)})` : '-');
      // Volllastviertelstunden + Stunden in Klammern.
      setText('historyKpiVlvDetail', vlv != null
        ? `${vlv.toLocaleString('de-DE')} (${fmtHours(vlv * 0.25)})` : '-');
      setText('historyKpiActualPv', actualPvKwh != null ? fmtKwh(actualPvKwh) : '-');
      // Ø je abgeregelter Stunde — macht den Aufbau des Gesamtwerts sichtbar.
      setText('historyKpiCurtailedPerHour',
        curtailedPerHourKwh != null ? `${fmtKwh(curtailedPerHourKwh)}/h` : '-');
      // Pot. Erlös via Börsen-Durchschnittspreis auf Monats-/Jahresbasis (Rate + Basis im Label).
      setText('historyKpiCurtailedRevenueLabel',
        avgSpotCtKwh != null ? `Pot. Erlös (${kpis?.fixedFeedIn ? 'Einspeisung' : 'Börse'} Ø ${spotBasisLabel} ${fmtCt(avgSpotCtKwh)})` : 'Pot. Erlös (Börsen-Ø)');
      setText('historyKpiCurtailedRevenue',
        curtailedRevenueEur != null ? fmtEur(curtailedRevenueEur) : NO_VALUE);
      // Akzent: orange wenn im Zeitraum §51-Viertelstunden auftraten.
      const isHigh = (vlv || 0) > 0;
      curtailCard.dataset.accent = isHigh ? 'orange' : 'green';
      const totalEl = document.getElementById('historyKpiCurtailedKwh');
      if (totalEl) totalEl.style.color = isHigh ? 'var(--flow-orange)' : 'var(--flow-green)';

      // Förderverlängerung in Monaten — NUR Jahresansicht (Backend liefert
      // eegExtensionMonthsVlv nur dann ≠ null; Monatsverteilung der VVL zu ungleich).
      const eegRow = document.getElementById('historyKpiEegExtensionRow');
      if (eegRow) {
        const extMonths = hasFiniteNumber(kpis?.eegExtensionMonthsVlv) ? Number(kpis.eegExtensionMonthsVlv) : null;
        const subject = summaryView === 'year' && extMonths != null;
        eegRow.hidden = !subject;
        if (subject) {
          setText('historyKpiEegExtension',
            `${extMonths.toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} Mon.`);
        }
      }
    }
  }

  // DV-Card: now hosts 4 columns — Marktprämie (1), Tatsächlich DV (2),
  // Hypothetisch EEG (3), Vergleich (4). The Marktprämie column is
  // available on week/month/year; DV-comparison columns 2-4 require
  // month/year (DV revenue + hypothetical EEG only computed then).
  // Card is shown if EITHER set of data exists; columns that don't
  // apply for the current view just show '-' per the existing pattern.
  const view = String(summary?.view || '');
  // 'all'-Ansicht zeigt die DV-Karte immer, auch wenn einzelne Jahre noch keine
  // offiziellen Werte haben — Felder die fehlen erscheinen als "noch nicht
  // verfügbar" (statt die ganze Karte zu verstecken).
  const premiumVisible = view === 'week' || view === 'month' || view === 'year' || view === 'all';
  const dvVisible = view === 'all'
    || ((view === 'week' || view === 'month' || view === 'year')
        && (kpis?.dvRevenueEur != null || kpis?.hypFullFeedInEur != null || kpis?.fixedFeedIn != null));
  const cardVisible = premiumVisible || dvVisible;

  const dvCard = document.getElementById('historyDvCard');
  if (dvCard) {
    dvCard.classList.toggle('history-dv-card-hidden', !cardVisible);
    dvCard.style.display = '';
  }

  if (!cardVisible) return;

  // Mit fester Vergütung im Zeitraum stammt der Erlös nicht (nur) von der Börse: neutrale Beschriftung.
  const fixedFeedIn = !!kpis?.fixedFeedIn;
  // Rein fest vergütet: Der Server schickt keine Werte der Direktvermarktung, also auch keine Spalten dafür.
  const onlyFixed = fixedFeedIn && kpis.dvRevenueEur == null;
  for (const id of ['historyDvPremiumSection', 'historyDvHypSection', 'historyDvCompareSection', 'historyDvPremiumEurRow',
    'historyDvPremiumRateRow', 'historyDvCombinedRateRow', 'historyDvMarketValueRow', 'historyDvApplicableRow']) setHidden(id, onlyFixed);
  setText('historyDvCardTitle', fixedFeedIn ? 'Einspeisung' : 'Direktvermarktung');
  setText('historyDvCardSub', fixedFeedIn ? (onlyFixed ? fixedFeedInText(kpis) : 'Feste Einspeisevergütung') : 'Einspeisevergütung durch DV');
  setText('historyDvActualLabel', fixedFeedIn ? 'Tatsächlich' : 'Tatsächlich (DV)');
  setText('historyDvSpotRevenueLabel', fixedFeedIn ? 'Einspeiseerlös' : 'Börsenerlös');
  setText('historyDvPriceTitle', `Monatsverlauf: Marktwert Solar vs. erzielter ${fixedFeedIn ? 'Einspeisesatz' : 'Börsenpreis'}`);
  setText('historyDvSpotRateLabel', fixedFeedIn ? '∅ Einspeisung ct/kWh' : '∅ Börse ct/kWh');

  // --- Column 1: Marktprämie (Berechnungs-Komponenten) ---
  // Alle Werte kommen aus kpis/meta.marketPremium (eine Rechnung auf dem Server, M34).
  const premiumMeta = summary?.meta?.marketPremium || {};
  const premiumScopeLabel = { week: 'Marktprämie · Woche', month: 'Marktprämie · Monat', year: 'Marktprämie · Jahr', all: 'Marktprämie · Gesamt' }[view] || 'Marktprämie';
  setText('historyPremiumScopeLabel', premiumScopeLabel);
  setText('historyPremiumMarketValueLabel', marketValueLabelFor(premiumMeta));
  setText('historyPremiumRateLabel', 'Marktprämie ct/kWh');
  // Ohne Wert: neutrales „—“; der Grund steht einmal im Hinweis darunter (M34, Bilder 02.12.).
  setText('historyKpiAnnualMarketValue',
    hasFiniteNumber(summary?.kpis?.periodMarketValueCtKwh) ? fmtCt(summary.kpis.periodMarketValueCtKwh) : NO_VALUE);
  setText('historyKpiPremiumApplicableValue',
    hasFiniteNumber(summary?.kpis?.weightedApplicableValueCtKwh)
      ? fmtCt(summary.kpis.weightedApplicableValueCtKwh) : NO_VALUE);
  setText('historyKpiPremiumEligibleExport',
    hasFiniteNumber(summary?.kpis?.premiumEligibleExportKwh)
      ? fmtKwh(summary.kpis.premiumEligibleExportKwh) : '-');
  setText('historyKpiMarketPremium',
    hasFiniteNumber(summary?.kpis?.marketPremiumEur) ? fmtEur(summary.kpis.marketPremiumEur) : NO_VALUE);
  setText('historyKpiMarketPremiumRate',
    hasFiniteNumber(summary?.kpis?.marketPremiumCtKwh) ? fmtCt(summary.kpis.marketPremiumCtKwh) : NO_VALUE);
  const hint = premiumHintText(premiumMeta, summary);
  setText('historyPremiumHint', hint);
  setHidden('historyPremiumHint', !hint);
  const premiumLink = document.getElementById('historyPremiumPlantLink');
  if (premiumLink) premiumLink.hidden = !['commissioning_missing', 'size_missing'].includes(premiumMeta.reason);

  // --- Columns 2-4: DV-Vergleich (week/month/year) ---
  if (dvVisible) {
    // Kopfzahl = kombiniert (Börsenerlös + Marktprämie). Darunter getrennt:
    //  - Börsenerlös: was du REIN durch den Börsenverkauf erlöst hast
    //    (exportKwh × Spotpreis) — vergleichbar mit einer "normalen"
    //    Einspeisevergütung.
    //  - ⌀ kombiniert: effektiver ct/kWh inkl. Netzbetreiber-Marktprämie.
    const dvExportKwh = Number(kpis?.exportKwh || 0);
    const spotRevenueEur = Number(kpis?.exportRevenueEur || 0);
    // Mit fester Vergütung den Durchschnitt des Servers: Aus den gerundeten Summen kämen bei kleinen Mengen falsche Sätze.
    const spotRateCtKwh = fixedFeedIn ? kpis.avgSpotPriceCtKwh : dvExportKwh > 0 ? (spotRevenueEur / dvExportKwh) * 100 : null;

    // Effektive DV-Zahlen: genau die Werte des Servers (M34, eine Rechnung für alle Anzeigen).
    const effDvRevenueEur = onlyFixed ? spotRevenueEur : (hasFiniteNumber(kpis?.dvRevenueEur) ? Number(kpis.dvRevenueEur) : null);
    const effDvRevenueCtKwh = hasFiniteNumber(kpis?.dvRevenueCtKwh) ? Number(kpis.dvRevenueCtKwh) : null;
    const effMarketPremiumEur = hasFiniteNumber(kpis?.marketPremiumEur) ? Number(kpis.marketPremiumEur) : null;
    const effMarketPremiumCtKwh = hasFiniteNumber(kpis?.marketPremiumCtKwh) ? Number(kpis.marketPremiumCtKwh) : null;
    const effMarketValueCt = hasFiniteNumber(kpis?.periodMarketValueCtKwh) ? Number(kpis.periodMarketValueCtKwh) : null;
    const effMarketValueLabel = `Tatsächlicher ${marketValueLabelFor(summary?.meta?.marketPremium || {})}`;

    setText('historyKpiDvRevenue', hasFiniteNumber(effDvRevenueEur) ? fmtEur(effDvRevenueEur) : '-');
    setText('historyKpiDvSpotRevenue', fmtEur(spotRevenueEur));
    setText('historyKpiDvSpotRate', hasFiniteNumber(spotRateCtKwh) ? fmtCt(spotRateCtKwh) : '-');
    // Börsenerlös je Quelle (Backend: exportBatteryRevenueEur/-CtKwh,
    // exportPvRevenueEur/-CtKwh). Satz null = nichts bepreist eingespeist.
    const spotSplit = (revenueEur, ctKwh) => (hasFiniteNumber(revenueEur)
      ? `${fmtEur(revenueEur)}${hasFiniteNumber(ctKwh) ? ` · ${fmtCt(ctKwh)}` : ''}`
      : '-');
    setText('historyKpiDvSpotBattery', spotSplit(kpis?.exportBatteryRevenueEur, kpis?.exportBatteryCtKwh));
    setText('historyKpiDvSpotPv', spotSplit(kpis?.exportPvRevenueEur, kpis?.exportPvCtKwh));
    setText('historyKpiDvRevenueRate', hasFiniteNumber(effDvRevenueCtKwh) ? fmtCt(effDvRevenueCtKwh) : '-');
    setText('historyKpiDvMarketPremiumEur', hasFiniteNumber(effMarketPremiumEur) ? fmtEur(effMarketPremiumEur) : NO_VALUE);
    setText('historyKpiDvMarketPremiumRate', hasFiniteNumber(effMarketPremiumCtKwh) ? fmtCt(effMarketPremiumCtKwh) : NO_VALUE);
    setText('historyKpiDvMarketValueLabel', effMarketValueLabel);
    setText('historyKpiDvMarketValue', hasFiniteNumber(effMarketValueCt) ? fmtCt(effMarketValueCt) : NO_VALUE);
    setText('historyKpiDvApplicableValue', hasFiniteNumber(kpis?.weightedApplicableValueCtKwh) ? fmtCt(kpis.weightedApplicableValueCtKwh) : NO_VALUE);

    // Volleinspeisung: per Definition kein Eigenverbrauch -> jede PV-kWh waere
    // grundsaetzlich verguetet. ABER §51 EEG gilt auch hier: in zusammenhaengenden
    // Negativpreis-15min-Bloecken faellt die Verguetung weg.
    // -> Basis = negPriceEligiblePvKwh (alle PV-Slots ausserhalb §51-Bloecke).
    // Das ist konzeptionell die "Foerderfaehige Einspeisemenge" fuer Volleinspeisung
    // (PV-basiert) — analog zu premiumEligibleExportKwh fuer Ueberschuss-DV
    // (export-basiert). Backend-EUR-Summe kpis.hypFullFeedInEur ist genau so
    // gerechnet (negPriceEligiblePvKwh × evFullCtKwh), passt 1:1 zur Anzeige.
    const fullRate = kpis?.hypFullFeedInCtKwh;
    const fullKwh = kpis?.negPriceEligiblePvKwh;
    // Ohne Satz: „—“ statt „0,00 €“ (fmtEur(null) wäre 0,00 €, M34). Hat die Volleinspeisung einen eigenen
    // Grund (z. B. kein Wert für einen Monat, während die Überschuss-Einspeisung einen hat), steht er klein darunter.
    setText('historyKpiHypFullFeedIn', hasFiniteNumber(kpis?.hypFullFeedInEur) ? fmtEur(kpis.hypFullFeedInEur) : NO_VALUE);
    const fullFeedOwnReason = !hasFiniteNumber(kpis?.hypFullFeedInEur) && fullFeedReasonDiffers(summary) ? fullFeedReasonText(summary) : null;
    // Foerderfaehig-Badge an die kWh-Anzeige: macht klar dass die kWh-Basis
    // bereits §51-bereinigt ist (PV-kWh ohne Negativpreis-Bloecke), nicht die
    // volle pvKwh. setHtml statt setText weil wir hier eine span einbetten —
    // alle interpolierten Werte (fmtCt, fmtKwh) sind streng nummerische
    // Formatter, keine User-Eingabe, daher kein XSS-Risiko.
    setHtml('historyKpiHypFullDetail',
      hasFiniteNumber(fullRate) && hasFiniteNumber(fullKwh)
        ? `${fmtCt(fullRate)} × ${fmtKwh(fullKwh)} <span class="dv-detail-badge" title="PV-Erzeugung ohne §51-Negativpreis-Blöcke">Förderfähig</span>`
        : (fullFeedOwnReason ? escapeHtml(fullFeedOwnReason) : ' '));
    const surplusRate = kpis?.hypSurplusFeedInCtKwh;
    const surplusKwh = kpis?.negPriceEligibleExportKwh;
    setText('historyKpiHypSurplusDetail',
      hasFiniteNumber(surplusRate) && hasFiniteNumber(surplusKwh)
        ? `${fmtCt(surplusRate)} × ${fmtKwh(surplusKwh)}`
        : ' ');

    // DV-Mehrerlös und Netto-Vorteil neu rechnen wenn Fallback aktiv ist —
    // sonst zeigen wir die Backend-Werte, die mit den eigentlichen kpis-DV-Zahlen
    // konsistent sind.
    const hypSurplusEur = hasFiniteNumber(kpis?.hypSurplusFeedInEur) ? Number(kpis.hypSurplusFeedInEur) : null;
    // Bugfix (Christin 2026-06-14): der Überschuss-Einspeisung-WERT wurde nie
    // gesetzt (nur die Detail-Formel oben) → Karte zeigte „—" trotz Formel.
    // Analog zur Voll-Einspeisung (historyKpiHypFullFeedIn) jetzt befüllt.
    setText('historyKpiHypSurplusFeedIn', hypSurplusEur != null ? fmtEur(hypSurplusEur) : NO_VALUE);
    const dvCostEur = hasFiniteNumber(kpis?.dvCostEur) ? Number(kpis.dvCostEur) : null;
    const effDvExcessEur = hasFiniteNumber(kpis?.dvExcessEur) ? Number(kpis.dvExcessEur) : null;
    const effDvNetAdvantageEur = hasFiniteNumber(kpis?.dvNetAdvantageEur) ? Number(kpis.dvNetAdvantageEur) : null;

    const dvExcessEl = document.getElementById('historyKpiDvExcess');
    if (dvExcessEl) {
      // Ohne Wert „—“ in normaler Textfarbe (nicht grün wie ein Gewinn, M34).
      dvExcessEl.textContent = hasFiniteNumber(effDvExcessEur) ? fmtEur(effDvExcessEur) : NO_VALUE;
      dvExcessEl.classList.toggle('is-empty', effDvExcessEur == null);
      dvExcessEl.style.color = effDvExcessEur == null ? '' : (effDvExcessEur >= 0 ? 'var(--flow-green)' : 'var(--flow-orange)');
    }
    setText('historyKpiDvCost', hasFiniteNumber(dvCostEur) ? fmtEur(dvCostEur) : NO_VALUE);
    const dvNetEl = document.getElementById('historyKpiDvNetAdvantage');
    if (dvNetEl) {
      dvNetEl.textContent = hasFiniteNumber(effDvNetAdvantageEur) ? fmtEur(effDvNetAdvantageEur) : NO_VALUE;
      dvNetEl.classList.toggle('is-empty', effDvNetAdvantageEur == null);
      dvNetEl.style.color = effDvNetAdvantageEur == null ? '' : (effDvNetAdvantageEur >= 0 ? 'var(--flow-green)' : 'var(--flow-orange)');
    }
  } else {
    // Reset DV-only columns to placeholders when DV data is unavailable
    // (premium columns shown, but no dvRevenue/hypFeedIn for this period)
    for (const id of ['historyKpiDvRevenue', 'historyKpiDvSpotRevenue', 'historyKpiDvSpotRate', 'historyKpiDvSpotBattery', 'historyKpiDvSpotPv', 'historyKpiDvRevenueRate', 'historyKpiDvMarketValue', 'historyKpiDvApplicableValue',
                       'historyKpiDvMarketPremiumEur', 'historyKpiDvMarketPremiumRate',
                       'historyKpiHypFullFeedIn', 'historyKpiHypSurplusFeedIn', 'historyKpiDvExcess', 'historyKpiDvCost', 'historyKpiDvNetAdvantage']) {
      setText(id, NO_VALUE);
    }
    setText('historyKpiHypFullDetail', ' ');
    setText('historyKpiHypSurplusDetail', ' ');
  }
}

// ── Marktprämie: Bezeichnungen und Gründe (M34) ─────────────────────────────
function marketValueLabelFor(meta) {
  // Kurz halten: „vorläufig, laufend (N Monate)“ steht einmal im Hinweis darunter (premiumHintText),
  // sonst bricht die Bezeichnung in der schmalen Spalte über mehrere Zeilen.
  const source = String(meta?.source || '');
  if (source === 'official_monthly') return 'Monatsmarktwert';
  if (source === 'mixed') return meta?.marketValueMode === 'monthly' ? 'Monatsmarktwerte' : 'Jahresmarktwerte';
  if (source) return 'Jahresmarktwert';
  return meta?.marketValueMode === 'monthly' ? 'Monatsmarktwert' : 'Jahresmarktwert';
}

function monthLabelDe(key) {
  const m = /^(\d{4})-(\d{2})/.exec(String(key || ''));
  return m ? `${m[2]}/${m[1]}` : String(key || '');
}


function fullFeedReasonText(summary) {
  const av = summary?.meta?.applicableValue || {};
  if (av.fullFeedStatus === 'commissioning_missing') return 'Inbetriebnahme fehlt';
  if (av.fullFeedStatus === 'aw_month_missing') return `kein Wert für ${(av.fullFeedMissingMonths || []).map(monthLabelDe).join(', ')}`;
  if (av.fullFeedStatus === 'size_missing') return 'Anlagengröße fehlt';
  if (av.fullFeedStatus === 'aw_data_missing') return 'Werte werden geladen';
  return '-';
}


const NO_VALUE = '—';

// Hat die Volleinspeisung einen anderen Grund als die Marktprämie? Nur dann steht er eigens unter ihr.
function fullFeedReasonDiffers(summary) {
  const av = summary?.meta?.applicableValue || {};
  if (!av.fullFeedStatus || av.fullFeedStatus === 'ok') return false;
  if (av.fullFeedStatus !== summary?.meta?.marketPremium?.reason) return true;
  return av.fullFeedStatus === 'aw_month_missing'
    && (av.fullFeedMissingMonths || []).join() !== (av.missingMonths || []).join();
}

// Der Grund ohne Wert steht genau einmal hier; die Wertzellen zeigen „—“ (M34, Bilder 02.12.).
// Feste Einspeisevergütung im Zeitraum (kpis.fixedFeedIn, Issue #49): ein Satz für die DV-Karte, sonst ''.
function fixedFeedInText(kpis) {
  const fixed = kpis?.fixedFeedIn;
  if (!hasFiniteNumber(fixed?.ctKwh)) return '';
  const ct = `${Number(fixed.ctKwh).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 4 })} ct/kWh`;
  const from = fixed.validFrom?.split('-').reverse().join('.');
  // Mit Werten der Direktvermarktung ist der Zeitraum gemischt: Sie galt bis zum Datum.
  if (kpis.dvRevenueEur != null) return `Seit ${from} gilt die feste Einspeisevergütung von ${ct}, ab dann ohne Marktprämie.`;
  return `Feste Einspeisevergütung ${ct}${from ? ` seit ${from}` : ''}. Dazu gibt es keine Marktprämie.`;
}

function premiumHintText(meta, summary) {
  const fixedText = fixedFeedInText(summary?.kpis);
  // Nur feste Vergütung im Zeitraum: Hinweise zu fehlenden Marktwerten wären hier falsch.
  if (fixedText && summary.kpis.dvRevenueEur == null) return fixedText;
  const parts = fixedText ? [fixedText] : [];
  const av = summary?.meta?.applicableValue || {};
  const months = (av.missingMonths || []).map(monthLabelDe).join(', ');
  if (meta?.reason === 'commissioning_missing') parts.push('Für den anzulegenden Wert fehlt nur noch die Inbetriebnahme.');
  else if (meta?.reason === 'size_missing') parts.push('Für den anzulegenden Wert fehlt die Anlagengröße.');
  else if (meta?.reason === 'aw_month_missing') parts.push(`Für ${months || 'diesen Zeitraum'} gibt es noch keinen anzulegenden Wert der Bundesnetzagentur.`);
  else if (meta?.reason === 'aw_data_missing') parts.push('Die anzulegenden Werte werden gerade geladen.');
  else if (meta?.reason === 'aw_missing') parts.push('Der anzulegende Wert fehlt.');
  else if (meta?.reason === 'market_value_missing') parts.push('Der Marktwert für diesen Zeitraum ist noch nicht veröffentlicht.');
  if (meta?.provisional) {
    if (meta.source === 'running_annual') parts.push(`Vorläufig: laufender Jahresmarktwert${Number(meta.runningMonths) > 0 ? ` (${meta.runningMonths} Monate)` : ''}. Der amtliche Wert erscheint Anfang des Folgejahres.`);
    else if (meta.source === 'derived_annual') parts.push('Vorläufig: aus den veröffentlichten Monatsmarktwerten geschätzt, bis der Jahresmarktwert vorliegt.');
    else if (meta.source === 'mixed' && meta.marketValueMode !== 'monthly') parts.push('Vorläufig: Für einen Teil des Zeitraums gilt noch ein laufender oder geschätzter Jahresmarktwert.');
    else if (meta.source === 'mixed') parts.push('Vorläufig: Für einen Teil des Zeitraums fehlt der Monatsmarktwert noch, dort gilt der Jahresmarktwert.');
    else parts.push('Vorläufig: Der Monatsmarktwert fehlt noch, bis dahin gilt der Jahresmarktwert.');
  }
  if (meta?.unchecked) parts.push('Für diesen Zeitraum ist die Rechtslage nicht geprüft. DVhub rechnet wie bisher, auch ohne Untergrenze 0.');
  if (!summary?.meta?.marketPremium) return '';
  return parts.join(' ');
}

function chartBadge(item) {
  const badges = [];
  if (item?.estimated) badges.push('<span class="history-point-badge">geschätzt</span>');
  if (item?.incomplete) badges.push('<span class="history-point-badge history-point-badge-warn">offen</span>');
  return badges.join('');
}

function sourceStatusLabel(item) {
  const explicit = String(item?.sourceKind || '').trim();
  const sourceKinds = Array.isArray(item?.sourceKinds)
    ? item.sourceKinds.map((entry) => String(entry || '').trim()).filter(Boolean)
    : [];
  // Eigene Messwerte gehen vor, VRM füllt nur Lücken (05.11.2026) — „vorläufig/bestätigt“ passte nicht mehr.
  if (explicit === 'local_live') return 'eigene Messwerte';
  if (explicit === 'vrm_import') return 'aus VRM';
  if (explicit === 'mixed') return 'teils eigene Messwerte, teils VRM';
  if (sourceKinds.includes('local_live') && sourceKinds.includes('vrm_import')) return 'teils eigene Messwerte, teils VRM';
  if (sourceKinds.includes('vrm_import')) return 'aus VRM';
  if (sourceKinds.includes('local_live')) return 'eigene Messwerte';
  return '';
}

function sourceSummary(summary) {
  const metaSummary = summary?.meta?.sourceSummary;
  if (metaSummary && (metaSummary.localLiveSlots != null || metaSummary.vrmImportSlots != null)) {
    return {
      localLiveSlots: Number(metaSummary.localLiveSlots || 0),
      vrmImportSlots: Number(metaSummary.vrmImportSlots || 0)
    };
  }
  const slots = Array.isArray(summary?.slots) ? summary.slots : [];
  let localLiveSlots = 0;
  let vrmImportSlots = 0;
  for (const slot of slots) {
    const kinds = new Set(Array.isArray(slot?.sourceKinds) ? slot.sourceKinds : []);
    if (slot?.sourceKind === 'local_live') kinds.add('local_live');
    if (slot?.sourceKind === 'vrm_import') kinds.add('vrm_import');
    if (kinds.has('local_live')) localLiveSlots += 1;
    if (kinds.has('vrm_import')) vrmImportSlots += 1;
  }
  return {
    localLiveSlots,
    vrmImportSlots
  };
}

function dateParts(dateString) {
  const [year, month, day] = String(dateString).split('-').map(Number);
  return { year, month, day };
}

function shiftDate(dateString, view, delta) {
  const { year, month, day } = dateParts(dateString);
  const date = new Date(Date.UTC(year, month - 1, day));
  if (view === 'day') date.setUTCDate(date.getUTCDate() + delta);
  if (view === 'week') date.setUTCDate(date.getUTCDate() + (delta * 7));
  if (view === 'month') date.setUTCMonth(date.getUTCMonth() + delta);
  if (view === 'year') date.setUTCFullYear(date.getUTCFullYear() + delta);
  return date.toISOString().slice(0, 10);
}

function baselineTotalCostEur(item) {
  if (!item) return 0;
  if (hasFiniteNumber(item?.selfConsumptionCostEur)) return round2(Number(item.selfConsumptionCostEur));
  return actualCostEur(item);
}

function actualCostEur(item) {
  if (!item) return 0;
  return round2(importCostEur(item) + numField(item, 'pvCostEur') + numField(item, 'batteryCostEur'));
}

function importCostEur(item) {
  if (!item) return 0;
  return round2(Number(item?.gridCostEur ?? item?.importCostEur ?? 0));
}

function cashNetEur(item) {
  if (!item) return 0;
  return round2(numField(item, 'exportRevenueEur') - importCostEur(item));
}

function savedMoneyEur(item) {
  if (!item) return 0;
  return round2(numField(item, 'avoidedImportGrossEur') - numField(item, 'pvCostEur') - numField(item, 'batteryCostEur'));
}

function grossReturnEur(item) {
  if (!item) return 0;
  if (hasFiniteNumber(item?.grossReturnEur)) return round2(Number(item.grossReturnEur));
  return round2(cashNetEur(item) + savedMoneyEur(item));
}

function actualNetEur(item) {
  const explicit = Number(item?.netEur);
  if (Number.isFinite(explicit)) return round2(explicit);
  return round2(numField(item, 'exportRevenueEur') - actualCostEur(item));
}

function isAggregateView(view) {
  return String(view || '') !== 'day';
}

function defaultAggregateMode(view) {
  return String(view || '') === 'week' ? 'overview' : 'table';
}

function aggregateModeForView(view) {
  const normalizedView = String(view || '');
  if (!isAggregateView(normalizedView)) return null;
  if (!historyState.aggregateModeByView[normalizedView]) {
    historyState.aggregateModeByView[normalizedView] = defaultAggregateMode(normalizedView);
  }
  return historyState.aggregateModeByView[normalizedView];
}

function setAggregateMode(view, mode) {
  const normalizedView = String(view || '');
  if (!isAggregateView(normalizedView)) return;
  historyState.aggregateModeByView[normalizedView] = mode === 'table' ? 'table' : 'overview';
}

function parseIsoDate(value) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(String(value || ''))) return null;
  const [year, month, day] = String(value).split('-').map(Number);
  return { year, month, day };
}

function formatShortDate(value) {
  const parsed = parseIsoDate(value);
  if (!parsed) return String(value || '-');
  return `${String(parsed.day).padStart(2, '0')}.${String(parsed.month).padStart(2, '0')}.`;
}

function utcDateOnly(value) {
  const parsed = parseIsoDate(value);
  if (!parsed) return null;
  return new Date(Date.UTC(parsed.year, parsed.month - 1, parsed.day));
}

function startOfWeekDateOnly(value) {
  const date = utcDateOnly(value);
  if (!date) return null;
  const weekday = (date.getUTCDay() + 6) % 7;
  date.setUTCDate(date.getUTCDate() - weekday);
  return date.toISOString().slice(0, 10);
}

// „Eigenverbrauch Akku“ in den Zusammenfassungen = beide Akkus (Akku 2 der
// zweiten GX-Anlage, 21.10.2026). Ohne Akku-2-Anteil genau der bisherige Wert.
function storageShareKwh(row) {
  const second = Number(row?.secondBatteryShareKwh || 0);
  return second > 0 ? round2(Number(row?.batteryShareKwh || 0) + second) : (row?.batteryShareKwh ?? 0);
}

const aggregateTableColumns = [
  { key: 'pvKwh', label: 'PV-Erzeugung', formatter: fmtKwh },
  { key: 'importKwh', label: 'Import', formatter: fmtKwh },
  { key: 'loadKwh', label: 'Verbrauch', formatter: fmtKwh },
  { key: 'pvShareKwh', label: 'Eigenverbrauch PV', formatter: fmtKwh },
  { key: 'batteryShareKwh', derived: storageShareKwh, label: 'Eigenverbrauch Akku', formatter: fmtKwh },
  { key: 'exportKwh', label: 'Einspeisung', formatter: fmtKwh },
  { key: 'exportRevenueEur', label: 'Erlös Einspeisung', formatter: fmtEur },
  { key: 'gridCostEur', fallbackKey: 'importCostEur', label: 'Bezugskosten', formatter: fmtEur },
  { key: 'pvCostEur', label: 'PV-Kosten', formatter: fmtEur },
  { key: 'batteryCostEur', label: 'Akku-Kosten', formatter: fmtEur },
  { key: 'avoidedImportGrossEur', label: 'Vermiedene Bezugskosten', formatter: fmtEur },
  { key: 'netEur', derived: actualNetEur, label: 'Netto', formatter: fmtEur },
  { key: 'grossReturnEur', derived: grossReturnEur, label: 'Brutto-Erlös', formatter: fmtEur }
];

const aggregateMetricKeys = [
  'pvKwh',
  'importKwh',
  'loadKwh',
  'pvShareKwh',
  'batteryShareKwh',
  'secondBatteryShareKwh',
  'exportKwh',
  'exportRevenueEur',
  'gridCostEur',
  'importCostEur',
  'pvCostEur',
  'batteryCostEur',
  'avoidedImportGrossEur',
  'premiumEligibleExportKwh',
  'premiumValuedExportKwh',
  'marketPremiumCtTotal',
  'netEur',
  'estimatedSlots',
  'incompleteSlots'
];

function aggregateColumnValue(row, column) {
  if (typeof column.derived === 'function') return column.derived(row);
  if (column.fallbackKey != null) {
    return row?.[column.key] ?? row?.[column.fallbackKey] ?? 0;
  }
  return row?.[column.key] ?? 0;
}

function buildAggregateRow(label, rows) {
  const nextRow = { label };
  for (const key of aggregateMetricKeys) nextRow[key] = 0;
  for (const row of rows) {
    for (const key of aggregateMetricKeys) {
      nextRow[key] = round2(Number(nextRow[key] || 0) + Number(row?.[key] || 0));
    }
  }
  return nextRow;
}

function aggregateSummaryLabel(view) {
  if (view === 'month') return 'Gesamt Monat';
  if (view === 'year') return 'Gesamt Jahr';
  if (view === 'all') return 'Gesamt';
  return 'Gesamt Woche';
}

function buildAggregateSummaryRow(summary) {
  const view = String(summary?.view || '');
  const kpis = summary?.kpis || {};
  return {
    label: aggregateSummaryLabel(view),
    pvKwh: Number(kpis.pvKwh || 0),
    importKwh: Number(kpis.importKwh || 0),
    loadKwh: Number(kpis.loadKwh || 0),
    // „Eigenverbrauch Akku“ = beide Akkus (Akku 2 der zweiten GX-Anlage seit
    // 21.10.2026; selfConsumptionKwh enthält ihn) — sonst landete sein Anteil
    // rechnerisch bei der PV.
    pvShareKwh: Number(kpis.selfConsumptionKwh || 0)
      ? Number(kpis.selfConsumptionKwh || 0) - Number(kpis.importKwh || 0) - Number(kpis.batteryShareKwh || 0) - Number(kpis.secondBatteryShareKwh || 0)
      : Number(kpis.pvShareKwh || 0),
    batteryShareKwh: Number(kpis.batteryShareKwh || 0) + Number(kpis.secondBatteryShareKwh || 0),
    exportKwh: Number(kpis.exportKwh || 0),
    exportRevenueEur: Number(kpis.exportRevenueEur || 0),
    gridCostEur: Number(kpis.gridCostEur ?? kpis.importCostEur ?? 0),
    importCostEur: Number(kpis.importCostEur || kpis.gridCostEur || 0),
    pvCostEur: Number(kpis.pvCostEur || 0),
    batteryCostEur: Number(kpis.batteryCostEur || 0),
    avoidedImportGrossEur: Number(kpis.avoidedImportGrossEur || 0),
    premiumEligibleExportKwh: Number(kpis.premiumEligibleExportKwh || 0),
    premiumValuedExportKwh: Number(kpis.premiumValuedExportKwh || 0),
    marketPremiumCtTotal: Number(kpis.marketPremiumCtTotal || 0),
    netEur: Number(actualNetEur(kpis)),
    grossReturnEur: Number(grossReturnEur(kpis)),
    marketPremiumEur: hasFiniteNumber(kpis.marketPremiumEur) ? Number(kpis.marketPremiumEur) : null,
    marketPremiumCtKwh: hasFiniteNumber(kpis.marketPremiumCtKwh) ? Number(kpis.marketPremiumCtKwh) : null
  };
}

function buildAggregateDisplayRows(summary) {
  const view = String(summary?.view || '');
  const rows = Array.isArray(summary?.rows) ? summary.rows.slice() : [];
  if (!rows.length) return [];
  if (view === 'week' || view === 'year' || view === 'all') {
    return rows.map((row) => ({
      ...row,
      label: row.label || row.key || '-'
    }));
  }
  if (view !== 'month') {
    return rows;
  }

  const groups = new Map();
  const sortedRows = rows.slice().sort((left, right) => String(left?.label || '').localeCompare(String(right?.label || '')));
  for (const row of sortedRows) {
    const rowLabel = String(row?.label || row?.key || '');
    const groupKey = startOfWeekDateOnly(rowLabel) || rowLabel;
    const group = groups.get(groupKey) || {
      key: groupKey,
      start: rowLabel,
      end: rowLabel,
      rows: []
    };
    group.rows.push(row);
    if (rowLabel < group.start) group.start = rowLabel;
    if (rowLabel > group.end) group.end = rowLabel;
    groups.set(groupKey, group);
  }

  return Array.from(groups.values())
    .sort((left, right) => left.key.localeCompare(right.key))
    .map((group, index) => ({
      ...buildAggregateRow(`Woche ${index + 1} · ${formatShortDate(group.start)}-${formatShortDate(group.end)}`, group.rows),
      key: group.key
    }));
}

function renderAggregateSummaryTable(summary) {
  const summaryRow = buildAggregateSummaryRow(summary);
  const summaryColumns = [
    aggregateTableColumns[6],
    aggregateTableColumns[7],
    aggregateTableColumns[8],
    aggregateTableColumns[9],
    aggregateTableColumns[10],
    aggregateTableColumns[11],
    aggregateTableColumns[12]
  ];

  return `
    <table class="history-summary-table">
      <thead>
        <tr>
          <th>Zeitraum</th>
          ${summaryColumns.map((column) => `<th>${escapeHtml(column.label)}</th>`).join('')}
        </tr>
      </thead>
      <tbody>
        <tr>
          <th>${escapeHtml(summaryRow.label)}</th>
          ${summaryColumns.map((column) => `<td>${column.formatter(aggregateColumnValue(summaryRow, column))}</td>`).join('')}
        </tr>
      </tbody>
    </table>
  `;
}

function renderAggregateTrend(items) {
  if (!Array.isArray(items) || !items.length) return '<div class="history-chart-empty">Keine Daten für diese Ansicht.</div>';
  const width = 520;
  const height = 180;
  const marginLeft = 46;
  const marginRight = 18;
  const marginTop = 12;
  const marginBottom = 30;
  const innerWidth = width - marginLeft - marginRight;
  const innerHeight = height - marginTop - marginBottom;
  const series = [
    { key: 'netEur', label: 'Netto', className: 'history-series-net', formatter: fmtEur, derived: actualNetEur },
    { key: 'importKwh', label: 'Import', className: 'history-series-import', formatter: fmtKwh },
    { key: 'exportKwh', label: 'Einspeisung', className: 'history-series-export', formatter: fmtKwh }
  ];
  const values = series.flatMap((entry) => items.map((item) => Number(typeof entry.derived === 'function' ? entry.derived(item) : item?.[entry.key] || 0)));
  const min = Math.min(0, ...(values.length ? values : [0]));
  const max = Math.max(1, ...(values.length ? values : [1]));
  const ticks = axisTickMeta(min, max, 4, (value) => Number(value).toLocaleString('de-DE', { maximumFractionDigits: 1 }));
  const xTicks = xAxisTickMeta(items, 6);

  return `
    <div class="history-aggregate-trend">
      <div class="history-chart-legend">
        ${series.map((entry) => `<span><i class="history-legend-swatch ${entry.className}"></i>${escapeHtml(entry.label)}</span>`).join('')}
      </div>
      <svg viewBox="0 0 ${width} ${height}" class="history-line-svg" aria-hidden="true">
        ${ticks.map((tick) => {
          const y = marginTop + (tick.ratio * innerHeight);
          return `
            <path class="history-grid-line" d="M${marginLeft},${y.toFixed(2)} L${(marginLeft + innerWidth).toFixed(2)},${y.toFixed(2)}" />
            <text class="history-axis-label" x="0" y="${(y + 4).toFixed(2)}">${escapeHtml(tick.label)}</text>
          `;
        }).join('')}
        <path class="history-axis-baseline" d="M${marginLeft},${(marginTop + innerHeight).toFixed(2)} L${(marginLeft + innerWidth).toFixed(2)},${(marginTop + innerHeight).toFixed(2)}" />
        ${xTicks.map((tick) => {
          const x = items.length === 1 ? marginLeft + (innerWidth / 2) : marginLeft + ((tick.index / Math.max(items.length - 1, 1)) * innerWidth);
          return `<text class="history-axis-label history-x-axis-label" x="${x.toFixed(2)}" y="${(height - 6).toFixed(2)}">${escapeHtml(tick.label)}</text>`;
        }).join('')}
        ${series.map((entry) => {
          const points = items.map((item) => Number(typeof entry.derived === 'function' ? entry.derived(item) : item?.[entry.key] || 0));
          return `<path class="history-series-line ${entry.className}" d="${linePathWithOffset(points, innerWidth, innerHeight, min, max, marginLeft, marginTop)}" />`;
        }).join('')}
      </svg>
    </div>
  `;
}

function renderAggregateBreakdownTable(summary) {
  const view = String(summary?.view || '');
  const rows = buildAggregateDisplayRows(summary);
  if (!rows.length) {
    return '<div class="history-chart-empty">Keine Daten für diese Ansicht.</div>';
  }
  const includeSummary = view === 'month' || view === 'year' || view === 'all';
  const summaryRow = buildAggregateSummaryRow(summary);
  const displayRows = includeSummary ? [summaryRow, ...rows] : rows;

  return `
    <table class="history-aggregate-breakdown-table">
      <thead>
        <tr>
          <th>Periode</th>
          ${aggregateTableColumns.map((column) => `<th>${escapeHtml(column.label)}</th>`).join('')}
        </tr>
      </thead>
      <tbody>
        ${displayRows.map((row, index) => `
          <tr class="${index === 0 && includeSummary ? 'history-aggregate-summary-row' : ''}">
            <th>${escapeHtml(row.label || '-')}</th>
            ${aggregateTableColumns.map((column) => `<td>${column.formatter(aggregateColumnValue(row, column))}</td>`).join('')}
          </tr>
        `).join('')}
      </tbody>
    </table>
  `;
}

function renderAggregateOverview(mountId, summary) {
  const mount = byId(mountId);
  if (!mount) return;
  const rows = buildAggregateDisplayRows(summary);
  if (!rows.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Daten für diese Ansicht.</div>';
    return;
  }
  mount.innerHTML = `
    <div class="history-aggregate-overview">
      ${renderAggregateSummaryTable(summary)}
      ${renderAggregateTrend(rows)}
    </div>
  `;
}

function renderAggregateTable(mountId, summary) {
  const mount = byId(mountId);
  if (!mount) return;
  mount.innerHTML = renderAggregateBreakdownTable(summary);
}




function linePathWithOffset(points, width, height, min, max, xOffset, yOffset = 0) {
  if (!points.length) return '';
  const span = max - min || 1;
  return points.map((point, index) => {
    const x = points.length === 1 ? xOffset + (width / 2) : xOffset + (index / (points.length - 1)) * width;
    const y = yOffset + height - (((point - min) / span) * height);
    return `${index === 0 ? 'M' : 'L'}${x.toFixed(2)},${y.toFixed(2)}`;
  }).join(' ');
}

function axisTickMeta(min, max, count, formatter) {
  const span = max - min || 1;
  return Array.from({ length: count }, (_, index) => {
    const ratio = index / Math.max(count - 1, 1);
    const value = max - (span * ratio);
    return {
      label: formatter(value),
      ratio,
      value
    };
  });
}

function compactAxisLabel(label) {
  const value = String(label || '');
  if (/^\d{4}-\d{2}-\d{2}$/.test(value)) {
    const [, month, day] = value.split('-');
    return `${day}.${month}.`;
  }
  if (/^\d{4}-\d{2}$/.test(value)) {
    const [year, month] = value.split('-');
    return `${month}/${year.slice(2)}`;
  }
  if (/^\d{2}:\d{2}$/.test(value)) {
    return value;
  }
  return value.length > 8 ? `${value.slice(0, 8)}…` : value;
}

function selectedChartIndex(mountId, items) {
  return Math.max(0, Math.min(
    Number(historyState.chartCursorByMount[mountId] ?? (items.length - 1)),
    items.length - 1
  ));
}

function xAxisTickMeta(items, maxLabels = 6) {
  if (!Array.isArray(items) || !items.length) return [];
  const step = Math.max(1, Math.ceil(items.length / maxLabels));
  return items.map((item, index) => ({
    index,
    label: compactAxisLabel(item?.label || item?.key || '-')
  })).filter((entry, idx, list) => (
    entry.index === 0
      || entry.index === list.length - 1
      || entry.index % step === 0
  ));
}


function bindBarChartPointer(mount, mountId, items, rerender) {
  if (typeof mount.querySelectorAll !== 'function') return;
  const targets = mount.querySelectorAll('.history-chart-hover-surface[data-history-index]');
  if (!targets || typeof targets.forEach !== 'function') return;
  targets.forEach((target) => {
    if (typeof target.addEventListener !== 'function') return;
    const setActive = () => {
      historyState.chartCursorByMount[mountId] = Number(target.dataset.historyIndex || 0);
      rerender();
    };
    target.addEventListener('mouseenter', setActive);
    target.addEventListener('click', setActive);
    target.addEventListener('touchstart', setActive, { passive: true });
  });
}

// CSS class → color mapping for Chart.js series
const seriesColorMap = {
  'history-series-cost': '#00A8FF',
  'history-series-import': '#00A8FF',
  'history-series-market': '#00A8FF',
  'history-series-user': '#00A8FF',
  'history-series-revenue': '#39E06F',
  'history-series-export': '#39E06F',
  'history-series-net': '#A8F000',
  'history-series-load': 'rgba(191,199,210,0.92)',
  'history-series-load-gray': 'rgba(191,199,210,0.92)',
  'history-series-pv': '#f5c451',
  'history-series-pv-ac': '#ff9f43',
  'history-series-import-red': '#ff6b6b',
  'history-series-battery': '#67a5ff'
};

function renderLineChart(mountId, items, series, formatter, unitLabel, options = {}) {
  const mount = byId(mountId);
  if (!mount) return;
  if (!Array.isArray(items) || !items.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Daten für diese Ansicht.</div>';
    return;
  }
  if (typeof Chart === 'undefined') return; // fallback: skip if Chart.js not loaded

  // Destroy previous chart
  if (historyChartInstances[mountId]) { historyChartInstances[mountId].destroy(); delete historyChartInstances[mountId]; }

  const chartHeight = Number(options.height || 220);
  const labels = items.map(item => compactAxisLabel(item?.label || '-'));
  // options.keepGaps: fehlende Werte bleiben Lücken (null) statt als 0 zu
  // erscheinen — für Sätze in ct/kWh wäre eine 0 eine falsche Aussage.
  const datasets = series.map(entry => {
    const color = entry.color || seriesColorMap[entry.className] || '#9ca3af';
    return {
      label: entry.label,
      data: items.map(item => (options.keepGaps
        ? (hasFiniteNumber(item?.[entry.key]) ? Number(item[entry.key]) : null)
        : (Number(item?.[entry.key]) || 0))),
      borderColor: color,
      backgroundColor: color + '18',
      borderWidth: entry.width || 2,
      borderDash: entry.dash || [],
      pointRadius: options.pointRadius || 0,
      pointHoverRadius: 4,
      fill: false,
      tension: 0.3
    };
  });

  mount.innerHTML = `<div class="history-chart-mount-container"><canvas id="${mountId}Canvas"></canvas></div>`;

  mount.firstElementChild.style.height = `${chartHeight}px`;
  const canvas = document.getElementById(mountId + 'Canvas');
  if (!canvas) return;

  historyChartInstances[mountId] = new Chart(canvas, {
    type: 'line',
    data: { labels, datasets },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      interaction: { mode: 'index', intersect: false },
      plugins: {
        legend: {
          display: true,
          position: 'top',
          labels: { color: '#9ca3af', font: { size: 10 }, usePointStyle: true, padding: 10 }
        },
        tooltip: {
          enabled: true,
          backgroundColor: '#1a1a2eee',
          titleColor: '#e5e7eb',
          bodyColor: '#e5e7eb',
          borderColor: '#334155',
          borderWidth: 1,
          padding: 8,
          displayColors: true,
          callbacks: {
            label: (ctx) => {
              const entry = series[ctx.datasetIndex];
              const val = ctx.raw;
              if (val == null) return `${ctx.dataset.label}: –`;
              const fmt = entry?.formatter || formatter;
              return `${ctx.dataset.label}: ${fmt(val)}`;
            }
          }
        }
      },
      scales: {
        x: {
          ticks: { color: '#9ca3af', font: { size: 9 }, maxRotation: 0, autoSkip: true, maxTicksLimit: options.maxTicks || 8 },
          grid: { color: '#e5e7eb20' }
        },
        y: {
          title: { display: true, text: unitLabel, color: '#9ca3af', font: { size: 10 } },
          ticks: { color: '#9ca3af', font: { size: 9 }, callback: (v) => formatter(v) },
          grid: { color: '#e5e7eb20' },
          beginAtZero: options.min === 0,
          min: Number.isFinite(options.min) ? options.min : undefined
        }
      }
    }
  });
}

// DV-Karte, Jahresansicht: je Monat der Marktwert Solar gegen die real
// erzielten Börsensätze (PV direkt, Speicher, beides kombiniert) und das
// Zeitmittel der Börse. Liegt „Kombiniert" über dem Marktwert Solar, hat die
// Einspeisung mehr als eine typische PV-Anlage erlöst.
// Tabellenansicht derselben Monatswerte, ergänzt um die Erlöse in € — die
// Übersicht der Einspeiseerlöse je Monat und Quelle.
function renderDvMonthlyPriceTable(mountId, rows) {
  const mount = byId(mountId);
  if (!mount) return;
  const withData = rows.filter((row) => Number(row?.exportKwh || 0) > 0 || hasFiniteNumber(row?.solarMarketValueCtKwh));
  if (!withData.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Daten für diese Ansicht.</div>';
    return;
  }
  const sum = (key) => withData.reduce((acc, row) => acc + (Number(row?.[key]) || 0), 0);
  const pvKwh = sum('exportPvValuedKwh');
  const batKwh = sum('exportBatteryValuedKwh');
  const pvEur = sum('exportPvRevenueEur');
  const batEur = sum('exportBatteryRevenueEur');
  // Akku 2 (zweite GX-Anlage, 21.10.2026) gehört zur Einspeisung: in „Kombiniert“
  // mitgezählt (Backend-Satz exportSpotCtKwh rechnet ihn ebenso ein).
  const bat2Kwh = sum('exportSecondBatteryValuedKwh');
  const bat2Eur = sum('exportSecondBatteryRevenueEur');
  const rate = (eur, kwh) => (kwh > 0 ? (eur / kwh) * 100 : null);
  const cell = (eur, ct) => `${fmtEur(eur)}${hasFiniteNumber(ct) ? ` · ${fmtCt(ct)}` : ''}`;
  // Noch kein Wert (z.B. Monatsmarktwert des laufenden Monats) ist „–", nicht 0 ct.
  const ctOrDash = (ct) => (hasFiniteNumber(ct) ? fmtCt(ct) : '–');
  mount.innerHTML = `
    <table class="history-data-table">
      <thead>
        <tr>
          <th>Monat</th>
          <th>Marktwert Solar</th>
          <th>Ø Börse</th>
          <th>PV direkt</th>
          <th>Speicher</th>
          <th>Kombiniert</th>
        </tr>
      </thead>
      <tbody>
        ${withData.map((row) => `
          <tr>
            <td>${escapeHtml(compactAxisLabel(row.label || row.key || '-'))}</td>
            <td>${ctOrDash(row.solarMarketValueCtKwh)}</td>
            <td>${ctOrDash(row.spotPriceAvgCtKwh)}</td>
            <td>${cell(row.exportPvRevenueEur, row.exportPvCtKwh)}</td>
            <td>${cell(row.exportBatteryRevenueEur, row.exportBatteryCtKwh)}</td>
            <td>${cell((Number(row.exportPvRevenueEur) || 0) + (Number(row.exportBatteryRevenueEur) || 0) + (Number(row.exportSecondBatteryRevenueEur) || 0), row.exportSpotCtKwh)}</td>
          </tr>
        `).join('')}
      </tbody>
      <tfoot>
        <tr>
          <td>Jahr</td>
          <td></td>
          <td></td>
          <td>${cell(pvEur, rate(pvEur, pvKwh))}</td>
          <td>${cell(batEur, rate(batEur, batKwh))}</td>
          <td>${cell(pvEur + batEur + bat2Eur, rate(pvEur + batEur + bat2Eur, pvKwh + batKwh + bat2Kwh))}</td>
        </tr>
      </tfoot>
    </table>
  `;
}

function renderDvMonthlyPrices(rows) {
  const isTable = historyState.dvPriceMode === 'table';
  const chartMount = byId('historyDvPriceChart');
  const tableMount = byId('historyDvPriceTable');
  if (chartMount) chartMount.hidden = isTable;
  if (tableMount) tableMount.hidden = !isTable;
  byId('historyDvPriceChartBtn')?.classList.toggle('is-active', !isTable);
  byId('historyDvPriceTableBtn')?.classList.toggle('is-active', isTable);
  if (isTable) renderDvMonthlyPriceTable('historyDvPriceTable', rows);
  else renderDvMonthlyPriceChart('historyDvPriceChart', rows);
}

function renderDvMonthlyPriceChart(mountId, rows) {
  const series = [
    { key: 'solarMarketValueCtKwh', label: 'Marktwert Solar', color: '#f5c451', width: 2.5 },
    { key: 'exportPvCtKwh', label: 'PV direkt', color: '#ff9f43' },
    { key: 'exportBatteryCtKwh', label: 'Speicher', color: '#67a5ff' },
    { key: 'exportSpotCtKwh', label: 'Kombiniert', color: '#39E06F', width: 3 },
    { key: 'spotPriceAvgCtKwh', label: 'Ø Börsenpreis', color: '#9ca3af', dash: [5, 4] }
  ];
  const hasAny = rows.some((row) => series.some((entry) => hasFiniteNumber(row?.[entry.key])));
  renderLineChart(mountId, hasAny ? rows : [], series, fmtCt, 'ct/kWh', { keepGaps: true, pointRadius: 3, height: 260, maxTicks: 12 });
}

function renderDetailedDayChart(mountId, items) {
  const series = [
    { key: 'pvKwh', label: 'PV', className: 'history-series-pv', formatter: fmtKwh },
    { key: 'pvAcKwh', label: 'PV AC', className: 'history-series-pv-ac', formatter: fmtKwh },
    { key: 'importKwh', label: 'Import', className: 'history-series-import-red', formatter: fmtKwh },
    { key: 'batteryKwh', label: 'Akku', className: 'history-series-battery', formatter: fmtKwh },
    { key: 'exportKwh', label: 'Export', className: 'history-series-export', formatter: fmtKwh },
    { key: 'loadKwh', label: 'Last', className: 'history-series-load-gray', formatter: fmtKwh }
  ];
  renderLineChart(mountId, items, series, fmtKwh, 'kWh', {
    width: 580,
    height: 220,
    min: 0,
    tickCount: 5,
    detail: true,
    interactive: true,
    maxLabels: 8,
    inspectorExtras: (item) => [
      ['PV AC', item?.pvAcKwh],
      ['PV direkt', item?.solarDirectUseKwh],
      ['PV → Akku', item?.solarToBatteryKwh],
      ['PV → Netz', item?.solarToGridKwh],
      ['Netz direkt', item?.gridDirectUseKwh],
      ['Netz → Akku', item?.gridToBatteryKwh],
      ['Akku direkt', item?.batteryDirectUseKwh],
      ['Akku → Netz', item?.batteryToGridKwh]
    ]
      .filter(([, value]) => Number.isFinite(Number(value)) && Number(value) !== 0)
      .map(([label, value]) => `<span>${escapeHtml(label)} ${fmtKwh(value)}</span>`)
      .join(''),
    badgeRenderer: chartBadge
  });
}

function stackHeight(value, max) {
  if (!Number.isFinite(Number(value)) || max <= 0) return 0;
  return Math.max(12, Math.round((Number(value) / max) * 128));
}


function renderCombinedPeriodBars(mountId, items) {
  const mount = byId(mountId);
  if (!mount) return;
  if (!Array.isArray(items) || !items.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Daten für diese Ansicht.</div>';
    return;
  }

  const energyMax = Math.max(...items.flatMap((item) => [
    Number(item?.importKwh || 0),
    Number(item?.exportKwh || 0),
    Number(item?.pvShareKwh || 0),
    Number(item?.batteryShareKwh || 0)
  ]), 0.01);
  const financeMax = Math.max(...items.flatMap((item) => [
    Number(item?.exportRevenueEur || 0),
    Number(item?.gridCostEur ?? item?.importCostEur ?? 0),
    Number(item?.pvCostEur || 0),
    Number(item?.batteryCostEur || 0),
    baselineTotalCostEur(item),
    Math.abs(actualNetEur(item))
  ]), 0.01);
  const selectedIndex = selectedChartIndex(mountId, items);
  const selectedItem = items[selectedIndex] || items[0];
  const energyMetrics = [
    { key: 'importKwh', label: 'Import', formatter: fmtKwh, className: 'history-bar-grid' },
    { key: 'pvShareKwh', label: 'Eigenverbrauch PV', formatter: fmtKwh, className: 'history-bar-pv' },
    { key: 'batteryShareKwh', label: 'Eigenverbrauch Akku', formatter: fmtKwh, className: 'history-bar-battery' },
    { key: 'exportKwh', label: 'Einspeisung', formatter: fmtKwh, className: 'history-bar-export' }
  ];
  const financeMetrics = [
    { key: 'exportRevenueEur', label: 'Erlös Einspeisung', formatter: fmtEur, className: 'history-bar-revenue' },
    { key: 'gridCostEur', fallbackKey: 'importCostEur', label: 'Bezugskosten', formatter: fmtEur, className: 'history-bar-cost' },
    { key: 'pvCostEur', label: 'PV-Kosten', formatter: fmtEur, className: 'history-bar-pv' },
    { key: 'batteryCostEur', label: 'Akku-Kosten', formatter: fmtEur, className: 'history-bar-battery' }
  ];
  const renderMetricBar = (item, metric, max) => {
    const rawValue = metric.fallbackKey != null
      ? (item?.[metric.key] ?? item?.[metric.fallbackKey] ?? 0)
      : (item?.[metric.key] ?? 0);
    return `
      <div class="history-period-bar-slot" title="${escapeHtml(metric.label)} ${escapeHtml(metric.formatter(rawValue))}">
        <div class="history-period-bar-shell">
          <div class="history-bar history-bar-slim ${metric.className}" data-bar-height="${stackHeight(rawValue, max)}"></div>
        </div>
        <span class="history-period-bar-label">${escapeHtml(metric.label)}</span>
      </div>
    `;
  };
  const renderMetricValues = (item, metrics) => `
    <dl class="history-period-value-list">
      ${metrics.map((metric) => {
        const rawValue = metric.fallbackKey != null
          ? (item?.[metric.key] ?? item?.[metric.fallbackKey] ?? 0)
          : (item?.[metric.key] ?? 0);
        return `
          <div class="history-period-value-item">
            <dt>${escapeHtml(metric.label)}</dt>
            <dd>${metric.formatter(rawValue)}</dd>
          </div>
        `;
      }).join('')}
    </dl>
  `;

  mount.innerHTML = `
    <div class="history-stack-chart history-stack-chart-combined">
      <div class="history-chart-summary">
        <span>Vermiedene Bezugskosten ${fmtEur(selectedItem?.avoidedImportGrossEur)}</span>
        <span>Energie-Skala bis ${fmtKwh(energyMax)}</span>
        <span>Finanz-Skala bis ${fmtEur(financeMax)}</span>
      </div>
      <div class="history-period-grid">
        ${items.map((item, index) => `
          <article class="history-period-card ${index === selectedIndex ? 'is-active' : ''} history-chart-hover-surface" data-history-index="${index}" aria-hidden="true">
            <div class="history-period-header">
              <strong>${escapeHtml(item.label || '-')}</strong>
              ${chartBadge(item)}
            </div>
            <section class="history-period-bar-group">
              <div class="history-period-section-title">Energie</div>
              <div class="history-period-bars">
                ${energyMetrics.map((metric) => renderMetricBar(item, metric, energyMax)).join('')}
              </div>
              ${renderMetricValues(item, energyMetrics)}
            </section>
            <section class="history-period-bar-group">
              <div class="history-period-section-title">Finanzen</div>
              <div class="history-period-bars">
                ${financeMetrics.map((metric) => renderMetricBar(item, metric, financeMax)).join('')}
              </div>
              ${renderMetricValues(item, financeMetrics)}
            </section>
          </article>
        `).join('')}
      </div>
      <div class="history-chart-inspector">
        <strong>${escapeHtml(selectedItem?.label || '-')}</strong>
        <span>Import ${fmtKwh(selectedItem?.importKwh)}</span>
        <span>Verbrauch ${fmtKwh(selectedItem?.loadKwh)}</span>
        <span>Eigenverbrauch PV ${fmtKwh(selectedItem?.pvShareKwh)}</span>
        <span>Eigenverbrauch Akku ${fmtKwh(selectedItem?.batteryShareKwh)}</span>
        <span>Erlös Einspeisung ${fmtEur(selectedItem?.exportRevenueEur)}</span>
        <span>Vermiedene Bezugskosten ${fmtEur(selectedItem?.avoidedImportGrossEur)}</span>
        <span>Bezugskosten ${fmtEur(selectedItem?.gridCostEur ?? selectedItem?.importCostEur)}</span>
        <span>PV-Kosten ${fmtEur(selectedItem?.pvCostEur)}</span>
        <span>Akku-Kosten ${fmtEur(selectedItem?.batteryCostEur)}</span>
        <span class="history-inspector-emphasis">Netto ${fmtEur(actualNetEur(selectedItem))}</span>
        ${chartBadge(selectedItem)}
      </div>
    </div>
  `;
  // CSP-safe bar heights (mirror of renderRevenueCostBars walk above).
  mount.querySelectorAll('[data-bar-height]').forEach((el) => { el.style.height = el.dataset.barHeight + 'px'; });

  bindBarChartPointer(mount, mountId, items, () => renderCombinedPeriodBars(mountId, items));
}


function renderAggregatePriceHint(mountId) {
  const mount = byId(mountId);
  if (!mount) return;
  mount.innerHTML = '<div class="history-chart-empty">Preisvergleich nur in der Tagesansicht. In aggregierten Ansichten liegt der Fokus auf dem kombinierten Finanzchart.</div>';
}

function renderMonthDailyStackedChart(mountId, items) {
  const mount = byId(mountId);
  if (!mount) return;
  if (typeof Chart === 'undefined') return;
  if (historyChartInstances[mountId]) { historyChartInstances[mountId].destroy(); delete historyChartInstances[mountId]; }
  if (!Array.isArray(items) || !items.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Daten für diesen Monat.</div>';
    return;
  }

  const labels = items.map((item) => compactAxisLabel(item?.label || '-'));
  const selfConsumption = items.map((item) => Math.max(0, Number(item?.pvKwh || 0) - Number(item?.exportKwh || 0)));
  const exportKwh = items.map((item) => Number(item?.exportKwh || 0));
  const yieldEur = items.map((item) => Number(item?.exportRevenueEur || 0));

  mount.innerHTML = `<div class="history-chart-mount-container"><canvas id="${mountId}Canvas"></canvas></div>`;

  mount.firstElementChild.style.height = `280px`;
  const canvas = document.getElementById(mountId + 'Canvas');
  if (!canvas) return;

  historyChartInstances[mountId] = new Chart(canvas, {
    data: {
      labels,
      datasets: [
        {
          type: 'bar',
          label: 'Eigenverbrauch',
          data: selfConsumption,
          backgroundColor: '#f5c451',
          borderColor: '#f5c451',
          borderWidth: 0,
          stack: 'erzeugung',
          yAxisID: 'yKwh',
          order: 2
        },
        {
          type: 'bar',
          label: 'Einspeisung',
          data: exportKwh,
          backgroundColor: '#34d399',
          borderColor: '#34d399',
          borderWidth: 0,
          stack: 'erzeugung',
          yAxisID: 'yKwh',
          order: 2
        },
        {
          type: 'line',
          label: 'Einspeise-Erlös',
          data: yieldEur,
          borderColor: '#67a5ff',
          backgroundColor: '#67a5ff33',
          borderWidth: 2,
          pointRadius: 2,
          pointHoverRadius: 4,
          tension: 0.3,
          yAxisID: 'yEur',
          order: 1
        }
      ]
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      interaction: { mode: 'index', intersect: false },
      plugins: {
        legend: {
          display: true,
          position: 'top',
          labels: { color: '#9ca3af', font: { size: 10 }, usePointStyle: true, padding: 10 }
        },
        tooltip: {
          enabled: true,
          backgroundColor: '#1a1a2eee',
          titleColor: '#e5e7eb',
          bodyColor: '#e5e7eb',
          borderColor: '#334155',
          borderWidth: 1,
          padding: 8,
          displayColors: true,
          callbacks: {
            label: (ctx) => {
              const v = ctx.raw;
              if (ctx.dataset.label === 'Einspeise-Erlös') return `Einspeise-Erlös: ${fmtEur(v)}`;
              return `${ctx.dataset.label}: ${fmtKwh(v)}`;
            },
            afterBody: (ctxs) => {
              const i = ctxs?.[0]?.dataIndex;
              if (i == null) return '';
              const total = (selfConsumption[i] || 0) + (exportKwh[i] || 0);
              return `Erzeugung: ${fmtKwh(total)}`;
            }
          }
        }
      },
      scales: {
        x: {
          stacked: true,
          ticks: { color: '#9ca3af', font: { size: 9 }, maxRotation: 0, autoSkip: true, maxTicksLimit: 16 },
          grid: { color: '#e5e7eb20' }
        },
        yKwh: {
          stacked: true,
          position: 'left',
          beginAtZero: true,
          title: { display: true, text: 'kWh', color: '#9ca3af', font: { size: 10 } },
          ticks: { color: '#9ca3af', font: { size: 9 }, callback: (v) => fmtKwh(v) },
          grid: { color: '#e5e7eb20' }
        },
        yEur: {
          position: 'right',
          beginAtZero: true,
          title: { display: true, text: 'EUR', color: '#9ca3af', font: { size: 10 } },
          ticks: { color: '#9ca3af', font: { size: 9 }, callback: (v) => fmtEur(v) },
          grid: { drawOnChartArea: false }
        }
      }
    }
  });
}

// Segmente der Tages-Flussbalken. Akku 2 (zweite GX-Anlage, 21.10.2026) bekommt
// eigene Segmente — jedes nur, wenn es am Tag Werte hat; ohne zweite Anlage
// bleiben es die bisherigen sieben.
function dayFlowDatasets(items) {
  const list = Array.isArray(items) ? items : [];
  const pickPositive = (key) => list.map((item) => Math.max(0, Number(item?.[key] || 0)));
  const pickNegative = (key) => list.map((item) => -Math.max(0, Number(item?.[key] || 0)));
  const hasValues = (ds) => ds.data.some((v) => v !== 0);
  const secondBattery = [
    { label: 'Solar zu Akku 2',      data: pickPositive('secondSolarToBatteryKwh'), backgroundColor: '#86efac' },
    { label: 'Akku 2 ins Netz',      data: pickPositive('secondBatteryToGridKwh'),  backgroundColor: '#a5f3fc' },
    { label: 'Akku 2 zum Verbrauch', data: pickNegative('secondBatteryDirectUseKwh'), backgroundColor: '#818cf8' },
    { label: 'Netz zu Akku 2',       data: pickNegative('secondGridToBatteryKwh'),  backgroundColor: '#e9d5ff' }
  ].filter(hasValues);
  return [
    { label: 'Solar zum Verbrauch', data: pickPositive('solarDirectUseKwh'), backgroundColor: '#f5c451' },
    { label: 'Solar zur Batterie',  data: pickPositive('solarToBatteryKwh'), backgroundColor: '#34d399' },
    { label: 'Solar ins Netz',      data: pickPositive('solarToGridKwh'),    backgroundColor: '#f59e0b' },
    { label: 'Batterie ins Netz',   data: pickPositive('batteryToGridKwh'),  backgroundColor: '#22d3ee' },
    { label: 'Batterie zum Verbrauch', data: pickNegative('batteryDirectUseKwh'), backgroundColor: '#67a5ff' },
    { label: 'Netz zum Verbrauch',  data: pickNegative('gridDirectUseKwh'),  backgroundColor: '#f472b6' },
    { label: 'Netz zur Batterie',   data: pickNegative('gridToBatteryKwh'),  backgroundColor: '#c084fc' },
    ...secondBattery
  ].map((ds) => ({
    type: 'bar',
    stack: 'flows',
    borderWidth: 0,
    borderSkipped: false,
    yAxisID: 'yKwh',
    ...ds
  }));
}

function renderDayFlowStackedBars(mountId, items) {
  const mount = byId(mountId);
  if (!mount) return;
  if (typeof Chart === 'undefined') {
    renderDetailedDayChart(mountId, items);
    return;
  }
  if (historyChartInstances[mountId]) { historyChartInstances[mountId].destroy(); delete historyChartInstances[mountId]; }
  if (!Array.isArray(items) || !items.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Daten für diesen Tag.</div>';
    return;
  }

  const labels = items.map((item) => compactAxisLabel(item?.label || '-'));
  const datasets = dayFlowDatasets(items);

  mount.innerHTML = `<div class="history-chart-mount-container"><canvas id="${mountId}Canvas"></canvas></div>`;

  mount.firstElementChild.style.height = `280px`;
  const canvas = document.getElementById(mountId + 'Canvas');
  if (!canvas) return;

  historyChartInstances[mountId] = new Chart(canvas, {
    data: { labels, datasets },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      interaction: { mode: 'index', intersect: false },
      plugins: {
        legend: {
          display: true,
          position: 'bottom',
          labels: { color: '#9ca3af', font: { size: 10 }, usePointStyle: true, padding: 10, boxWidth: 10, boxHeight: 10 }
        },
        tooltip: {
          enabled: true,
          backgroundColor: '#1a1a2eee',
          titleColor: '#e5e7eb',
          bodyColor: '#e5e7eb',
          borderColor: '#334155',
          borderWidth: 1,
          padding: 8,
          displayColors: true,
          callbacks: {
            label: (ctx) => `${ctx.dataset.label}: ${fmtKwh(Math.abs(Number(ctx.raw) || 0))}`,
            afterBody: (ctxs) => {
              const i = ctxs?.[0]?.dataIndex;
              if (i == null) return '';
              const item = items[i] || {};
              const solarTotal = (Number(item.solarDirectUseKwh) || 0) + (Number(item.solarToBatteryKwh) || 0)
                + (Number(item.secondSolarToBatteryKwh) || 0) + (Number(item.solarToGridKwh) || 0);
              const loadTotal = (Number(item.solarDirectUseKwh) || 0) + (Number(item.batteryDirectUseKwh) || 0)
                + (Number(item.secondBatteryDirectUseKwh) || 0) + (Number(item.gridDirectUseKwh) || 0);
              return [`Gesamt Solar: ${fmtKwh(solarTotal)}`, `Gesamtverbrauch: ${fmtKwh(loadTotal)}`];
            }
          }
        }
      },
      scales: {
        x: {
          stacked: true,
          ticks: { color: '#9ca3af', font: { size: 9 }, maxRotation: 0, autoSkip: true, maxTicksLimit: 13 },
          grid: { color: '#e5e7eb20' }
        },
        yKwh: {
          stacked: true,
          position: 'left',
          title: { display: true, text: 'kWh', color: '#9ca3af', font: { size: 10 } },
          ticks: { color: '#9ca3af', font: { size: 9 }, callback: (v) => fmtKwh(v) },
          grid: { color: '#e5e7eb20' }
        }
      }
    }
  });
}

function renderPeriodGroupedBars(mountId, items) {
  const mount = byId(mountId);
  if (!mount) return;
  if (typeof Chart === 'undefined') return;
  if (historyChartInstances[mountId]) { historyChartInstances[mountId].destroy(); delete historyChartInstances[mountId]; }
  if (!Array.isArray(items) || !items.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Daten für diese Ansicht.</div>';
    return;
  }

  const labels = items.map((it) => compactAxisLabel(it?.label || '-'));
  const consumption = items.map((it) => Math.max(0, Number(it?.loadKwh) || 0));
  // PV → Akku 2 (zweite GX-Anlage, 21.10.2026) ist ebenfalls Eigenverbrauch der PV.
  const solarSelf = items.map((it) => Math.max(0, (Number(it?.solarDirectUseKwh) || 0) + (Number(it?.solarToBatteryKwh) || 0)
    + (Number(it?.secondSolarToBatteryKwh) || 0)));
  const solarExport = items.map((it) => Math.max(0, Number(it?.solarToGridKwh) || 0));
  const battery = items.map((it) => Math.max(0, Number(it?.batteryDischargeKwh) || 0));
  // Akku 2: eigenes Segment im Batterie-Stapel, nur wenn er entladen hat.
  const secondBattery = items.map((it) => Math.max(0, Number(it?.secondBatteryDischargeKwh) || 0));
  const secondBatteryDatasets = secondBattery.some((v) => v > 0)
    ? [{
      type: 'bar', label: 'Akku 2',
      data: secondBattery, yAxisID: 'yKwh', order: 2, stack: 'battery',
      backgroundColor: '#818cf8', borderColor: '#818cf8', borderWidth: 0
    }]
    : [];
  const gridDirect = items.map((it) => Math.max(0, Number(it?.gridDirectUseKwh) || 0));
  // Netz → Akku 2 gehört zum Netzbezug für Akkus (ohne zweite Anlage 0).
  const gridToBattery = items.map((it) => Math.max(0, (Number(it?.gridToBatteryKwh) || 0) + (Number(it?.secondGridToBatteryKwh) || 0)));
  const autarky = items.map((it) => {
    const load = Number(it?.loadKwh) || 0;
    const grid = Number(it?.gridDirectUseKwh) || 0;
    if (load <= 0) return null;
    return Math.max(0, Math.min(100, ((load - grid) / load) * 100));
  });

  mount.innerHTML = `<div class="history-chart-mount-container"><canvas id="${mountId}Canvas"></canvas></div>`;

  mount.firstElementChild.style.height = `340px`;
  const canvas = document.getElementById(mountId + 'Canvas');
  if (!canvas) return;

  historyChartInstances[mountId] = new Chart(canvas, {
    data: {
      labels,
      datasets: [
        {
          type: 'line', label: 'Autarkie',
          data: autarky, yAxisID: 'yPct', order: 0,
          borderColor: '#67a5ff', backgroundColor: 'rgba(103,165,255,0.15)',
          fill: true, tension: 0.3, pointRadius: 1.5, pointHoverRadius: 4, borderWidth: 1.5, spanGaps: true
        },
        {
          type: 'bar', label: 'Verbrauch',
          data: consumption, yAxisID: 'yKwh', order: 2, stack: 'load',
          backgroundColor: '#f472b6', borderColor: '#f472b6', borderWidth: 0
        },
        {
          type: 'bar', label: 'Solar (Eigenverbrauch)',
          data: solarSelf, yAxisID: 'yKwh', order: 2, stack: 'solar',
          backgroundColor: '#f5c451', borderColor: '#f5c451', borderWidth: 0
        },
        {
          type: 'bar', label: 'Solar (Einspeisung)',
          data: solarExport, yAxisID: 'yKwh', order: 2, stack: 'solar',
          backgroundColor: '#f59e0b', borderColor: '#f59e0b', borderWidth: 0
        },
        {
          type: 'bar', label: 'Batterie',
          data: battery, yAxisID: 'yKwh', order: 2, stack: 'battery',
          backgroundColor: '#67a5ff', borderColor: '#67a5ff', borderWidth: 0
        },
        ...secondBatteryDatasets,
        {
          type: 'bar', label: 'Netzbezug (Verbrauch)',
          data: gridDirect, yAxisID: 'yKwh', order: 2, stack: 'grid',
          backgroundColor: '#22c55e', borderColor: '#22c55e', borderWidth: 0
        },
        {
          type: 'bar', label: 'Netzbezug (Akku)',
          data: gridToBattery, yAxisID: 'yKwh', order: 2, stack: 'grid',
          backgroundColor: '#16a34a', borderColor: '#16a34a', borderWidth: 0
        }
      ]
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      interaction: { mode: 'index', intersect: false },
      plugins: {
        legend: {
          display: true, position: 'bottom',
          labels: { color: '#9ca3af', font: { size: 10 }, usePointStyle: true, padding: 10, boxWidth: 10, boxHeight: 10 }
        },
        tooltip: {
          backgroundColor: '#1a1a2eee', titleColor: '#e5e7eb', bodyColor: '#e5e7eb',
          borderColor: '#334155', borderWidth: 1, padding: 8, displayColors: true,
          callbacks: {
            label: (ctx) => {
              if (ctx.dataset.label === 'Autarkie') {
                const v = ctx.parsed.y;
                return v == null ? null : `Autarkie: ${v.toFixed(0)} %`;
              }
              return `${ctx.dataset.label}: ${fmtKwh(ctx.raw)}`;
            }
          }
        }
      },
      scales: {
        x: {
          stacked: false,
          ticks: { color: '#9ca3af', font: { size: 9 }, maxRotation: 45, minRotation: 0, autoSkip: true, maxTicksLimit: 32 },
          grid: { color: '#e5e7eb20' }
        },
        yKwh: {
          stacked: false, position: 'left', beginAtZero: true,
          title: { display: true, text: 'kWh', color: '#9ca3af', font: { size: 10 } },
          ticks: { color: '#9ca3af', font: { size: 9 }, callback: (v) => fmtKwh(v) },
          grid: { color: '#e5e7eb20' }
        },
        yPct: {
          position: 'right', beginAtZero: true, min: 0, max: 100,
          title: { display: true, text: '% Autarkie', color: '#9ca3af', font: { size: 10 } },
          ticks: { color: '#9ca3af', font: { size: 9 }, callback: (v) => `${v} %` },
          grid: { display: false }
        }
      }
    }
  });
}

// Kanten des Energiefluss-Sankeys. „Akku2“ (zweite GX-Anlage, 21.10.2026) ist ein
// eigener Knoten; seine Kanten fallen wie alle anderen unter 0,01 kWh weg, ohne
// zweite Anlage gibt es ihn also nicht.
function energyFlowSankeyEdges(items) {
  const list = Array.isArray(items) ? items : [];
  const sumOf = (key) => list.reduce((acc, it) => acc + Math.max(0, Number(it?.[key]) || 0), 0);
  return [
    { from: 'PV',       to: 'Verbrauch', flow: sumOf('solarDirectUseKwh'),  color: '#f5c451' },
    { from: 'PV',       to: 'Akku',      flow: sumOf('solarToBatteryKwh'),  color: '#34d399' },
    { from: 'PV',       to: 'Netz',      flow: sumOf('solarToGridKwh'),     color: '#f59e0b' },
    { from: 'Akku',     to: 'Verbrauch', flow: sumOf('batteryDirectUseKwh'), color: '#67a5ff' },
    { from: 'Akku',     to: 'Netz',      flow: sumOf('batteryToGridKwh'),   color: '#22d3ee' },
    { from: 'NetzImp',  to: 'Verbrauch', flow: sumOf('gridDirectUseKwh'),   color: '#f472b6' },
    { from: 'NetzImp',  to: 'Akku',      flow: sumOf('gridToBatteryKwh'),   color: '#c084fc' },
    { from: 'PV',       to: 'Akku2',     flow: sumOf('secondSolarToBatteryKwh'),  color: '#86efac' },
    { from: 'NetzImp',  to: 'Akku2',     flow: sumOf('secondGridToBatteryKwh'),   color: '#e9d5ff' },
    { from: 'Akku2',    to: 'Verbrauch', flow: sumOf('secondBatteryDirectUseKwh'), color: '#818cf8' },
    { from: 'Akku2',    to: 'Netz',      flow: sumOf('secondBatteryToGridKwh'),   color: '#a5f3fc' },
    // Akku→Akku-Verschiebung (Codex Runde 4): netto in die überwiegende Richtung —
    // zwei Gegenkanten wären ein Kreis, den das Sankey nicht zeichnen kann.
    transferEdge(sumOf('batteryToSecondBatteryKwh') - sumOf('secondBatteryToBatteryKwh'))
  ].filter((edge) => edge && edge.flow > 0.01);
  function transferEdge(net) {
    if (net > 0) return { from: 'Akku', to: 'Akku2', flow: round2(net), color: '#a7f3d0' };
    if (net < 0) return { from: 'Akku2', to: 'Akku', flow: round2(-net), color: '#a7f3d0' };
    return null;
  }
}

function renderEnergyFlowSankey(mountId, items) {
  const mount = byId(mountId);
  if (!mount) return;
  if (typeof Chart === 'undefined' || !Chart.controllers || !Chart.controllers.sankey) {
    mount.innerHTML = '<div class="history-chart-empty">Sankey-Plugin konnte nicht geladen werden.</div>';
    return;
  }
  if (historyChartInstances[mountId]) { historyChartInstances[mountId].destroy(); delete historyChartInstances[mountId]; }
  if (!Array.isArray(items) || !items.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Daten für diese Ansicht.</div>';
    return;
  }

  const flows = energyFlowSankeyEdges(items);

  if (!flows.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Flussdaten für diese Periode.</div>';
    return;
  }

  const data = flows.map((edge) => ({ from: edge.from, to: edge.to, flow: Math.round(edge.flow * 100) / 100 }));
  const colors = {};
  flows.forEach((edge) => {
    colors[edge.from] = colors[edge.from] || (edge.from === 'PV' ? '#f5c451' : edge.from === 'Akku' ? '#67a5ff' : edge.from === 'Akku2' ? '#818cf8' : '#f472b6');
    colors[edge.to]   = colors[edge.to]   || (edge.to === 'Verbrauch' ? '#9ca3af' : edge.to === 'Akku' ? '#67a5ff' : edge.to === 'Akku2' ? '#818cf8' : '#22d3ee');
  });
  const labels = { PV: 'Solar ☀', Akku: 'Akku 🔋', Akku2: 'Akku 2 🔋', Netz: 'Netz ➡', NetzImp: 'Netz ⬅', Verbrauch: 'Verbrauch 🏠' };

  mount.innerHTML = `<div class="history-chart-mount-container"><canvas id="${mountId}Canvas"></canvas></div>`;

  mount.firstElementChild.style.height = `340px`;
  const canvas = document.getElementById(mountId + 'Canvas');
  if (!canvas) return;

  historyChartInstances[mountId] = new Chart(canvas, {
    type: 'sankey',
    data: {
      datasets: [{
        label: 'Energiefluss',
        data,
        colorFrom: (ctx) => colors[ctx.dataset.data[ctx.dataIndex]?.from] || '#9ca3af',
        colorTo:   (ctx) => colors[ctx.dataset.data[ctx.dataIndex]?.to]   || '#9ca3af',
        colorMode: 'gradient',
        labels,
        priority: { PV: 1, NetzImp: 2, Akku: 3, Akku2: 4, Verbrauch: 1, Netz: 2 },
        column:   { PV: 0, NetzImp: 0, Akku: 1, Akku2: 1, Verbrauch: 2, Netz: 2 },
        size: 'max'
      }]
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      plugins: {
        legend: { display: false },
        tooltip: {
          backgroundColor: '#1a1a2eee',
          titleColor: '#e5e7eb',
          bodyColor: '#e5e7eb',
          borderColor: '#334155',
          borderWidth: 1,
          padding: 8,
          callbacks: {
            label: (ctx) => {
              const d = ctx.dataset.data[ctx.dataIndex];
              const from = labels[d.from] || d.from;
              const to = labels[d.to] || d.to;
              return `${from} → ${to}: ${fmtKwh(d.flow)}`;
            }
          }
        }
      }
    }
  });
}

function renderCharts(summary) {
  const charts = summary?.charts || {};
  const dayEnergyLines = Array.isArray(charts.dayEnergyLines) ? charts.dayEnergyLines : [];
  const dayFinancialLines = Array.isArray(charts.dayFinancialLines) ? charts.dayFinancialLines : [];
  const dayPriceLines = Array.isArray(charts.dayPriceLines) ? charts.dayPriceLines : [];
  const periodCombinedBars = Array.isArray(charts.periodCombinedBars) ? charts.periodCombinedBars : [];
  const view = String(summary?.view || '');

  if (view === 'month') {
    renderMonthDailyStackedChart('historyMonthDailyChart', periodCombinedBars);
  } else if (historyChartInstances['historyMonthDailyChart']) {
    historyChartInstances['historyMonthDailyChart'].destroy();
    delete historyChartInstances['historyMonthDailyChart'];
  }

  if (view === 'day') {
    renderLineChart('historyFinancialChart', dayFinancialLines.map((item) => ({
      ...item,
      actualCostEur: baselineTotalCostEur(item),
      actualNetEur: actualNetEur(item)
    })), [
      { key: 'actualCostEur', label: 'Kosten', className: 'history-series-cost' },
      { key: 'exportRevenueEur', label: 'Erlöse', className: 'history-series-revenue' },
      { key: 'actualNetEur', label: 'Netto', className: 'history-series-net' }
    ], fmtEur, 'EUR');
    if (historyState.energyChartMode === 'lines') {
      renderDetailedDayChart('historyEnergyChart', dayEnergyLines);
    } else if (historyState.energyChartMode === 'sankey') {
      renderEnergyFlowSankey('historyEnergyChart', dayEnergyLines);
    } else {
      renderDayFlowStackedBars('historyEnergyChart', dayEnergyLines);
    }
    renderLineChart('historyPriceChart', dayPriceLines, [
      { key: 'marketPriceCtKwh', label: 'Marktpreis', className: 'history-series-market' },
      { key: 'userImportPriceCtKwh', label: 'Bezugspreis', className: 'history-series-user' }
    ], fmtCt, 'ct/kWh');
    setHtml('historyPriceList', '');
    setHtml('historyAggregatePriceHint', '');
    setHtml('historySolarSummary', '');
    return;
  }

  if (view === 'year') {
    renderDvMonthlyPrices(Array.isArray(summary?.rows) ? summary.rows : []);
  }

  if (aggregateModeForView(view) === 'table') {
    renderAggregateTable('historyFinancialChart', summary);
  } else {
    renderAggregateOverview('historyFinancialChart', summary);
  }
  if (historyState.energyChartMode === 'sankey') {
    renderEnergyFlowSankey('historyEnergyChart', periodCombinedBars);
  } else if (historyState.energyChartMode === 'lines') {
    // Lines mode in period views falls back to the legacy detailed cards
    // (no useful "lines" abstraction for already-aggregated period data).
    renderCombinedPeriodBars('historyEnergyChart', periodCombinedBars);
  } else {
    renderPeriodGroupedBars('historyEnergyChart', periodCombinedBars);
  }
  setHtml('historyPriceChart', '');
  setHtml('historyPriceList', '');
  renderAggregatePriceHint('historyAggregatePriceHint');
  // Plan 09.4 — the three Solar-Marktwert cards under the year table
  // (Jahres-Marktwert Solar / Ausgleich auf Einspeisung / Status) were
  // removed: the market value + premium already live in the
  // Direktvermarktung card, so the cards were a duplicate.
  setHtml('historySolarSummary', '');
}

function renderRows(summary) {
  const rowsMount = byId('historyRows');
  if (!rowsMount) return;
  const rows = Array.isArray(summary?.rows) ? summary.rows : [];
  const includeSolar = String(summary?.view || '') === 'year';
  // Akku der zweiten GX-Anlage (21.10.2026): eigene Spalten, nur wenn eine Zeile
  // Werte hat — ohne zweite Anlage bleibt die Tabelle wie sie war.
  const secondBatteryCols = [
    ['PV → Akku 2', 'secondSolarToBatteryKwh', fmtKwh],
    ['Netz → Akku 2', 'secondGridToBatteryKwh', fmtKwh],
    ['Akku 2 direkt', 'secondBatteryDirectUseKwh', fmtKwh],
    ['Akku 2 → Netz', 'secondBatteryToGridKwh', fmtKwh],
    ['Akku 2 geladen', 'secondBatteryChargeKwh', fmtKwh],
    ['Akku 2 entladen', 'secondBatteryDischargeKwh', fmtKwh],
    ['Erlös Akku 2', 'exportSecondBatteryRevenueEur', fmtEur]
  ];
  const includeSecondBattery = rows.some((row) => secondBatteryCols.some(([, key]) => Number(row?.[key] || 0) !== 0));
  const secondBatteryHead = includeSecondBattery ? secondBatteryCols.map(([label]) => `<th>${escapeHtml(label)}</th>`).join('') : '';
  const secondBatteryCells = (row) => (includeSecondBattery
    ? secondBatteryCols.map(([, key, fmt]) => `<td>${fmt(row?.[key])}</td>`).join('')
    : '');

  rowsMount.innerHTML = `
    <table class="history-data-table">
      <thead>
        <tr>
          <th>Periode</th>
          <th>Import</th>
          <th>Verbrauch</th>
          <th>PV erzeugt</th>
          <th>PV AC</th>
          <th>PV direkt</th>
          <th>PV → Akku</th>
          <th>PV → Netz</th>
          <th>Netz direkt</th>
          <th>Netz → Akku</th>
          <th>Akku direkt</th>
          <th>Akku → Netz</th>
          <th>Akku geladen</th>
          <th>Akku entladen</th>
          ${secondBatteryHead}
          <th>Eigenverbrauch</th>
          <th>Eigenverbrauch Netz</th>
          <th>Eigenverbrauch PV</th>
          <th>Eigenverbrauch Akku</th>
          <th>Export</th>
          <th>Netzkosten</th>
          <th>PV-Kosten</th>
          <th>Akku-Kosten</th>
          <th>Vermiedener Bezug</th>
          <th>Erlös Einspeisung</th>
          <th title="Börsenerlös der Speicher-Einspeisung · Satz je bepreister kWh">Erlös Speicher</th>
          <th title="Börsenerlös der PV-Direkt-Einspeisung · Satz je bepreister kWh">Erlös PV direkt</th>
          <th>Kosten</th>
          <th>Netto</th>
          <th>Brutto-Erlös</th>
          ${includeSolar ? '<th>Marktwert Solar</th><th>Solar-Ausgleich</th>' : ''}
          <th>Status</th>
        </tr>
      </thead>
      <tbody>
        ${rows.map((row) => `
          <tr>
            <td>${escapeHtml(row.label || row.key || '-')}</td>
            <td>${fmtKwh(row.importKwh)}</td>
            <td>${fmtKwh(row.loadKwh)}</td>
            <td>${fmtKwh(row.pvKwh)}</td>
            <td>${fmtKwh(row.pvAcKwh)}</td>
            <td>${fmtKwh(row.solarDirectUseKwh)}</td>
            <td>${fmtKwh(row.solarToBatteryKwh)}</td>
            <td>${fmtKwh(row.solarToGridKwh)}</td>
            <td>${fmtKwh(row.gridDirectUseKwh)}</td>
            <td>${fmtKwh(row.gridToBatteryKwh)}</td>
            <td>${fmtKwh(row.batteryDirectUseKwh)}</td>
            <td>${fmtKwh(row.batteryToGridKwh)}</td>
            <td>${fmtKwh(row.batteryChargeKwh)}</td>
            <td>${fmtKwh(row.batteryDischargeKwh)}</td>
            ${secondBatteryCells(row)}
            <td>${fmtKwh(row.selfConsumptionKwh)}</td>
            <td>${fmtKwh(row.gridShareKwh)}</td>
            <td>${fmtKwh(row.pvShareKwh)}</td>
            <td>${fmtKwh(row.batteryShareKwh)}</td>
            <td>${fmtKwh(row.exportKwh)}</td>
            <td>${fmtEur(row.gridCostEur ?? row.importCostEur)}</td>
            <td>${fmtEur(row.pvCostEur)}</td>
            <td>${fmtEur(row.batteryCostEur)}</td>
            <td>${fmtEur(row.avoidedImportGrossEur)}</td>
            <td>${fmtEur(row.exportRevenueEur)}</td>
            <td>${fmtEur(row.exportBatteryRevenueEur)}${hasFiniteNumber(row.exportBatteryCtKwh) ? ` · ${fmtCt(row.exportBatteryCtKwh)}` : ''}</td>
            <td>${fmtEur(row.exportPvRevenueEur)}${hasFiniteNumber(row.exportPvCtKwh) ? ` · ${fmtCt(row.exportPvCtKwh)}` : ''}</td>
            <td>${fmtEur(baselineTotalCostEur(row))}</td>
            <td>${fmtEur(actualNetEur(row))}</td>
            <td>${fmtEur(grossReturnEur(row))}</td>
            ${includeSolar ? `<td>${fmtCt(row.solarMarketValueCtKwh)}</td><td>${fmtEur(row.solarCompensationEur)}</td>` : ''}
            <td>${[
              sourceStatusLabel(row),
              row.incompleteSlots ? `${row.incompleteSlots} offen` : 'vollstaendig',
              row.estimatedSlots ? `${row.estimatedSlots} geschätzt` : ''
            ].filter(Boolean).join(' · ')}</td>
          </tr>
        `).join('')}
      </tbody>
    </table>
  `;
}

function renderLayout(summary) {
  const view = String(summary?.view || '');
  const isDayView = view === 'day';
  const chartGrid = byId('historyChartGrid');
  const financialPanel = byId('historyFinancialPanel');
  const energyPanel = byId('historyEnergyPanel');
  const pricePanel = byId('historyPricePanel');
  const monthDailyPanel = byId('historyMonthDailyPanel');
  const aggregateMode = byId('historyAggregateMode');
  const overviewButton = byId('historyAggregateOverviewBtn');
  const tableButton = byId('historyAggregateTableBtn');
  if (chartGrid) {
    chartGrid.className = `history-chart-grid reveal ${isDayView ? 'history-chart-grid-day' : 'history-chart-grid-aggregated'}`;
  }
  if (financialPanel) {
    financialPanel.hidden = false;
    financialPanel.className = `panel history-chart-panel ${isDayView ? '' : 'history-chart-panel-wide'}`.trim();
  }
  // Energy panel stays visible in all views — Sankey aggregates work for
  // week/month/year too. Day-only renderers (Flüsse stacked / Linien detail)
  // are gated by the per-button `hidden` flag below.
  if (energyPanel) energyPanel.hidden = false;
  if (pricePanel) pricePanel.hidden = !isDayView;
  if (monthDailyPanel) monthDailyPanel.hidden = view !== 'month';
  if (aggregateMode) {
    aggregateMode.hidden = isDayView;
    aggregateMode.className = `history-aggregate-mode ${isDayView ? '' : 'is-visible'}`.trim();
  }
  if (overviewButton) {
    const isOverview = aggregateModeForView(view) === 'overview';
    overviewButton.className = `btn btn-secondary btn-inline history-aggregate-mode-btn ${isOverview ? 'is-active' : ''}`.trim();
    overviewButton.ariaPressed = isOverview ? 'true' : 'false';
  }
  if (tableButton) {
    const isTable = aggregateModeForView(view) === 'table';
    tableButton.className = `btn btn-secondary btn-inline history-aggregate-mode-btn ${isTable ? 'is-active' : ''}`.trim();
    tableButton.ariaPressed = isTable ? 'true' : 'false';
  }
  const energyMode = byId('historyEnergyMode');
  const flowsButton = byId('historyEnergyFlowsBtn');
  const linesButton = byId('historyEnergyLinesBtn');
  const sankeyButton = byId('historyEnergySankeyBtn');
  // All three modes work everywhere now: Flüsse renders Victron-style stacked
  // bars (15-min in day, per-day in week/month, per-month in year), Sankey
  // shows aggregated flows, Linien is day-only (line chart with 96 datapoints
  // per series — no useful equivalent for aggregated periods, falls back to
  // the legacy period-cards layout).
  if (energyMode) {
    energyMode.hidden = false;
    energyMode.className = 'history-aggregate-mode is-visible';
  }
  if (flowsButton) {
    const isFlows = historyState.energyChartMode === 'flows';
    flowsButton.className = `btn btn-secondary btn-inline history-aggregate-mode-btn ${isFlows ? 'is-active' : ''}`.trim();
    flowsButton.ariaPressed = isFlows ? 'true' : 'false';
    flowsButton.hidden = false;
  }
  if (linesButton) {
    const isLines = historyState.energyChartMode === 'lines';
    linesButton.className = `btn btn-secondary btn-inline history-aggregate-mode-btn ${isLines ? 'is-active' : ''}`.trim();
    linesButton.ariaPressed = isLines ? 'true' : 'false';
    linesButton.hidden = !isDayView;
  }
  if (sankeyButton) {
    const isSankey = historyState.energyChartMode === 'sankey';
    sankeyButton.className = `btn btn-secondary btn-inline history-aggregate-mode-btn ${isSankey ? 'is-active' : ''}`.trim();
    sankeyButton.ariaPressed = isSankey ? 'true' : 'false';
  }
}

function bindHistoryToggle(id, handler) {
  const element = byId(id);
  if (!element || element.__historyBound) return;
  element.addEventListener('click', handler);
  element.__historyBound = true;
}

function renderDetailsSection() {
  const toggle = byId('historyDetailsToggle');
  const content = byId('historyDetailsContent');
  if (toggle) {
    toggle.textContent = historyState.detailsExpanded ? 'Details ausblenden' : 'Details anzeigen';
    toggle.ariaExpanded = historyState.detailsExpanded ? 'true' : 'false';
  }
  if (content) content.hidden = !historyState.detailsExpanded;
}

function slotLabel(count, singular, plural = `${singular}s`) {
  return `${count} ${count === 1 ? singular : plural}`;
}

// ─── Arbeitspreis-Karte (Christin 13.11.2026, Ziel 1.0.11) ─────────────────
// „Wie war unser dynamischer Tarif im Durchschnitt beim Arbeitspreis, und was
// hätte ein Festpreis gebracht?“ Alle Zahlen kommen fertig vom Backend
// (history-runtime.js rechnet je Slot, nur Slots mit variablem Tarif werden
// verglichen). Nur Arbeitspreis, Grundgebühren bleiben außen vor.
const TARIFF_CARD_VIEWS = new Set(['week', 'month', 'year', 'all']);
const MONTH_SHORT = ['Jan', 'Feb', 'Mär', 'Apr', 'Mai', 'Jun', 'Jul', 'Aug', 'Sep', 'Okt', 'Nov', 'Dez'];

function tariffPeriodLabel(row, view) {
  const key = String(row?.key || row?.label || '');
  if (view === 'year' && /^\d{4}-\d{2}$/.test(key)) {
    // Die Jahresansicht zeigt ein Jahr — der Monatsname reicht (schmal fürs Handy).
    const month = key.slice(5, 7);
    return MONTH_SHORT[Number(month) - 1] || month;
  }
  return key || '-';
}

function tariffSavingsText(eur) {
  if (!hasFiniteNumber(eur)) return '-';
  const value = Number(eur);
  if (value > 0) return `${fmtEur(value)} gespart`;
  if (value < 0) return `${fmtEur(Math.abs(value))} mehr bezahlt`;
  return fmtEur(0);
}

function tariffSourceText(sources) {
  const list = Array.isArray(sources) ? sources.filter((s) => hasFiniteNumber(s?.ctKwh)) : [];
  const origin = (s) => {
    if (s.source === 'configured') return 'eigener Wert aus den Einstellungen';
    if (s.source === 'base') return 'aus dem Standard-Tarif';
    return s.label ? `aus Zeitraum ‚${s.label}‘` : 'aus einem Festpreis-Zeitraum';
  };
  if (list.length === 0) return '';
  if (list.length === 1) return `Vergleich: Festpreis ${fmtCt(list[0].ctKwh)} ${origin(list[0])}.`;
  return `Vergleich je Zeitraum: ${list.map((s) => `${fmtCt(s.ctKwh)} ${origin(s)}`).join('; ')}.`;
}

function renderTariffTable(summary) {
  const view = String(summary?.view || '');
  const wrap = byId('historyTariffTableWrap');
  const mount = byId('historyTariffTable');
  const rows = Array.isArray(summary?.rows) ? summary.rows : [];
  const show = (view === 'year' || view === 'all') && rows.length > 0;
  if (wrap) wrap.hidden = !show;
  if (!show || !mount) return;
  setText('historyTariffTableLabel', view === 'year' ? 'Monate' : 'Jahre');
  const kpis = summary?.kpis || {};
  const ctOrDash = (ct) => (hasFiniteNumber(ct) ? fmtCt(ct) : '–');
  const savingsCell = (item) => {
    if (!hasFiniteNumber(item?.fixedCompareSavingsEur)) {
      return Number(item?.variableTariffSlotCount || 0) > 0 ? '–' : '<span class="tariff-muted">Festtarif</span>';
    }
    const value = Number(item.fixedCompareSavingsEur);
    const cls = value > 0 ? 'tariff-gain' : (value < 0 ? 'tariff-loss' : '');
    return `<span class="${cls}">${fmtEur(value)}</span>`;
  };
  const fixedCell = (item) => (hasFiniteNumber(item?.fixedCompareFixedEur) ? fmtEur(item.fixedCompareFixedEur) : '–');
  // Mit kpis.tariff / rows[].tariff (23.11.2026) folgen Vergleich und Ø je ¼ h
  // dem Schalter „geschätzte Anbieterpreise“.
  const withTariff = (item) => (item?.tariff ? {
    ...item,
    variablePriceAvgCtKwh: item.tariff.avgSlotCtKwh,
    fixedCompareSavingsEur: item.tariff.fixedCompare?.savingsEur ?? null,
    fixedCompareFixedEur: item.tariff.fixedCompare?.fixedEur ?? null
  } : item);
  const line = (label, raw) => {
    const item = withTariff(raw);
    return `
          <td>${escapeHtml(label)}</td>
          <td class="tariff-col-opt">${fmtKwh(item?.importKwh || 0)}</td>
          <td>${ctOrDash(item?.userImportPriceWeightedCtKwh)}</td>
          <td class="tariff-col-opt">${ctOrDash(item?.variablePriceAvgCtKwh)}</td>
          <td class="tariff-col-opt">${fixedCell(item)}</td>
          <td>${savingsCell(item)}</td>`;
  };
  mount.innerHTML = `
    <table class="history-data-table">
      <thead>
        <tr>
          <th>${view === 'year' ? 'Monat' : 'Jahr'}</th>
          <th class="tariff-col-opt">Netzbezug</th>
          <th>Ø Arbeitspreis</th>
          <th class="tariff-col-opt" title="Mittel aller Viertelstunden im dynamischen Tarif">Ø je ¼ h</th>
          <th class="tariff-col-opt">Mit Festpreis</th>
          <th>Ersparnis</th>
        </tr>
      </thead>
      <tbody>
        ${rows.map((row) => `<tr>${line(tariffPeriodLabel(row, view), row)}</tr>`).join('')}
      </tbody>
      <tfoot>
        <tr>${line(view === 'year' ? 'Jahr' : 'Gesamt', kpis)}</tr>
      </tfoot>
    </table>
  `;
}

function renderTariffCard(summary) {
  const card = byId('historyTariffCard');
  const view = String(summary?.view || '');
  const kpis = summary?.kpis;
  const visible = TARIFF_CARD_VIEWS.has(view) && kpis && typeof kpis === 'object';
  if (card) card.hidden = !visible;
  if (!visible) return;

  // 1: Ø Arbeitspreis über den ganzen Zeitraum (alle Tarife).
  setText('historyTariffAvg', hasFiniteNumber(kpis.userImportPriceWeightedCtKwh) ? fmtCt(kpis.userImportPriceWeightedCtKwh) : '-');
  // Bezugskosten = Zähler des Ø (nur bepreiste Viertelstunden, ungerundet
  // summiert); fehlt für einen Teil des Bezugs der Preis, steht das dabei.
  const importKwh = Number(kpis.importKwh || 0);
  const pricedKwh = hasFiniteNumber(kpis.userImportPriceWeightKwh) ? Number(kpis.userImportPriceWeightKwh) : importKwh;
  setText('historyTariffImportKwh', pricedKwh < importKwh - 0.005
    ? `${fmtKwh(importKwh)} · davon ${fmtKwh(pricedKwh)} mit Preis`
    : fmtKwh(importKwh));
  setText('historyTariffImportCost', fmtEur(hasFiniteNumber(kpis.importPricedCostEur) ? kpis.importPricedCostEur : importCostEur(kpis)));

  // 2: dynamischer Tarif — mengengewichtet vs. je Viertelstunde. kpis.tariff
  // (23.11.2026) beachtet den Schalter „geschätzte Anbieterpreise“; ohne ihn
  // (ältere Antwort) die Felder aus feat/arbeitspreis-vergleich.
  const t = kpis.tariff && typeof kpis.tariff === 'object' ? kpis.tariff : null;
  const hasVariable = Number(kpis.variableTariffSlotCount || 0) > 0;
  const pick = (fromTariff, legacy) => (t ? fromTariff : legacy);
  const dynAvgRaw = pick(t?.avgImportCtKwh, kpis.variableImportCtKwh);
  const timeAvgRaw = pick(t?.avgSlotCtKwh, kpis.variablePriceAvgCtKwh);
  const dynAvg = hasFiniteNumber(dynAvgRaw) ? Number(dynAvgRaw) : null;
  const timeAvg = hasFiniteNumber(timeAvgRaw) ? Number(timeAvgRaw) : null;
  setText('historyTariffDynAvg', hasVariable ? (dynAvg != null ? fmtCt(dynAvg) : '-') : 'Festtarif');
  setText('historyTariffDynTimeAvg', timeAvg != null ? fmtCt(timeAvg) : '-');
  let shiftText = '-';
  if (dynAvg != null && timeAvg != null) {
    const diff = round2(timeAvg - dynAvg);
    shiftText = diff > 0 ? `${fmtCt(diff)} günstiger` : (diff < 0 ? `${fmtCt(Math.abs(diff))} teurer` : fmtCt(0));
  }
  setText('historyTariffShift', shiftText);
  setText('historyTariffDynKwh', hasVariable ? fmtKwh(pick(t?.importKwh, kpis.variableImportKwh) || 0) : '-');
  // Tarifwechsel im Zeitraum: an den Viertelstunden gemessen, nicht an den kWh
  // (Codex ec0c105c) — fehlende Preise sind kein Festtarif.
  const slotCount = Number(summary?.meta?.unresolved?.slotCount || 0);
  const variableSlots = Number(kpis.variableTariffSlotCount || 0);
  const unpricedSlots = Math.max(0, variableSlots - Number(kpis.variablePriceSlotCount || 0));
  const dynHints = [];
  if (hasVariable && slotCount > variableSlots) dynHints.push('Nur die Tage mit dynamischem Tarif; im Zeitraum galt auch ein Festtarif.');
  if (unpricedSlots > 0) dynHints.push(`${unpricedSlots.toLocaleString('de-DE')} Viertelstunden ohne Preis sind nicht enthalten.`);
  setText('historyTariffDynHint', dynHints.join(' '));
  setHidden('historyTariffDynHint', dynHints.length === 0);

  // 3: Vergleich mit Festpreis (gleiche Mengen, T6).
  const savingsEl = byId('historyTariffSavings');
  const cmp = t ? (t.fixedCompare ? {
    savingsEur: t.fixedCompare.savingsEur, ctKwh: t.fixedCompare.ctKwh, importKwh: t.fixedCompare.importKwh,
    fixedEur: t.fixedCompare.fixedEur, actualEur: t.fixedCompare.actualEur
  } : null) : {
    savingsEur: kpis.fixedCompareSavingsEur, ctKwh: kpis.fixedCompareCtKwh, importKwh: kpis.fixedCompareImportKwh,
    fixedEur: kpis.fixedCompareFixedEur, actualEur: kpis.fixedCompareActualEur
  };
  const compared = hasFiniteNumber(cmp?.savingsEur);
  const savings = compared ? Number(cmp.savingsEur) : null;
  let compareText;
  if (!hasVariable) {
    compareText = 'Im Zeitraum galt nur ein Festtarif – kein Vergleich.';
  } else if (!compared && Number(kpis.variablePriceSlotCount || 0) === 0) {
    compareText = 'Börsenpreise fehlen für den dynamischen Tarif – kein Vergleich möglich („Preise nachladen“).';
  } else if (!compared) {
    compareText = 'Kein Vergleichspreis: unter Einstellungen → Strompreise einen Vergleichs-Festpreis eintragen.';
  } else if (!hasFiniteNumber(cmp.ctKwh)) {
    compareText = 'Kein Netzbezug im dynamischen Tarif – nichts zu vergleichen.';
  } else {
    compareText = `Mit Festpreis ${fmtCt(cmp.ctKwh)} hätte der Netzbezug (${fmtKwh(cmp.importKwh)}) `
      + `${fmtEur(cmp.fixedEur)} gekostet → ${tariffSavingsText(savings)}.`;
  }
  if (savingsEl) {
    savingsEl.textContent = hasVariable ? tariffSavingsText(savings) : 'Festtarif';
    savingsEl.style.color = savings > 0 ? 'var(--green)' : (savings < 0 ? 'var(--orange)' : '');
  }
  setText('historyTariffFixedLabel', hasFiniteNumber(cmp?.ctKwh) ? `Mit Festpreis ${fmtCt(cmp.ctKwh)}` : 'Mit Festpreis');
  setText('historyTariffFixedCost', compared ? fmtEur(cmp.fixedEur) : '-');
  setText('historyTariffActualCost', compared ? fmtEur(cmp.actualEur) : '-');
  setText('historyTariffCompareText', compareText);
  const sourceText = hasVariable ? tariffSourceText(kpis.fixedCompareSources) : '';
  setText('historyTariffSource', sourceText);
  setHidden('historyTariffSource', !sourceText);

  renderTariffTable(summary);
}

// ─── Dynamischer Tarif: Formel, Grundgebühr, Monatsvergleich, Streudiagramm,
// Eigenverbrauch bewertet (Christin 23.11.2026) ─────────────────────────────
// Die Zahlen rechnet das Backend (history-tariff.js) je Viertelstunde. Die
// Oberfläche zeigt sie nur an.
const TARIFF_ESTIMATED_KEY = 'dvhub.history.tariffEstimated';
const TARIFF_MONTH_MODE_KEY = 'dvhub.history.tariffMonthMode';
const TARIFF_MONTH_MODES = ['qty', 'cost', 'price'];

function readStoredChoice(key, allowed, fallback) {
  try {
    const stored = window?.localStorage?.getItem(key);
    return allowed.includes(stored) ? stored : fallback;
  } catch { return fallback; }
}

function writeStoredChoice(key, value) {
  try { window?.localStorage?.setItem(key, value); } catch { /* ignore */ }
}

function fmtFactor(value) {
  if (!hasFiniteNumber(value)) return '-';
  return Number(value).toLocaleString('de-DE', { minimumFractionDigits: 3, maximumFractionDigits: 4 });
}

function fmtSignedPct(value) {
  if (!hasFiniteNumber(value)) return '-';
  const n = Number(value);
  const text = Math.abs(n).toLocaleString('de-DE', { minimumFractionDigits: 1, maximumFractionDigits: 1 });
  return `${n < 0 ? '−' : '+'}${text} %`;
}

// Nullbare Kennzahlen: unbekannt bleibt „-“ (fmtCt(null) wäre 0,00 ct, Codex 6c0f6c64).
function ctOrDash(value) {
  return hasFiniteNumber(value) ? fmtCt(value) : '-';
}

function eurOrDash(value) {
  return hasFiniteNumber(value) ? fmtEur(value) : '-';
}

function fmtSignedCt(value) {
  if (!hasFiniteNumber(value)) return '-';
  const n = Number(value);
  return `${n < 0 ? '−' : '+'}${fmtCt(Math.abs(n))}`;
}

function tariffValidFromText(validFrom) {
  if (!validFrom || !validFrom.source) return '';
  const date = validFrom.date ? fmtDateDe(validFrom.date) : null;
  if (validFrom.source === 'configured') return `Dynamischer Standard-Tarif zählt ab ${date} (Einstellung „gilt ab“).`;
  if (validFrom.source === 'provider_data') return `Dynamischer Standard-Tarif zählt ab ${date}: erster gespeicherter Anbieterpreis. Ändern unter Einstellungen → Strompreise → „gilt ab“.`;
  if (validFrom.source === 'fixed_period') return `Dynamischer Standard-Tarif zählt ab ${date}: Tag nach dem letzten Festpreis-Zeitraum. Ändern unter Einstellungen → Strompreise → „gilt ab“.`;
  if (validFrom.source === 'none') return 'Ohne „gilt ab“ zählt der dynamische Standard-Tarif für die ganze Historie. Seit wann gilt er? Einstellungen → Strompreise → „gilt ab“.';
  return '';
}

function tariffFitLabel(entry) {
  const parts = [entry.tariffLabel || 'Tarif'];
  if (entry.windowLabel) parts.push(`Fenster ${entry.windowLabel}`);
  return parts.join(' · ');
}

// „Endpreis ≈ 17,85 ct + 1,190 × Börse · fest 17,85 ct · +19,0 % (netto +0,0 %) · R² 1,000“
function tariffFitHtml(entry) {
  const fit = entry?.fit;
  const head = `<strong>${escapeHtml(tariffFitLabel(entry))}</strong> <span class="tariff-muted">(${Number(entry.n || 0).toLocaleString('de-DE')} Viertelstunden, Börse ≥ 0)</span>`;
  // Negative Börse unabhängig von der Formel über Börse ≥ 0 (Codex 6c0f6c64).
  const negativeHtml = entry.negative
    ? `<br><span class="tariff-muted">Negative Börse: ${Number(entry.negative.n).toLocaleString('de-DE')} Viertelstunden, Ø Aufschlag ${ctOrDash(entry.negative.avgMarkupCtKwh)}${entry.negative.fit ? `, Faktor ${fmtFactor(entry.negative.fit.gross.slope)}` : ''} (nicht in der Formel).</span>`
    : '';
  if (!fit) {
    const reason = Number(entry.n || 0) > 0
      ? `: zu wenige Viertelstunden oder Börse ohne Streuung – keine Formel. Ø Aufschlag ${ctOrDash(entry.avgMarkupCtKwh)}.`
      : ': keine Viertelstunden mit Börse ≥ 0 – keine Formel.';
    return `<li>${head}${reason}${negativeHtml}</li>`;
  }
  const spread = [];
  if (entry.atP10 && entry.atP90) {
    spread.push(`bei Börse ${fmtCt(entry.atP10.spotCtKwh)}: ${fmtSignedCt(entry.atP10.markupCtKwh)} · bei ${fmtCt(entry.atP90.spotCtKwh)}: ${fmtSignedCt(entry.atP90.markupCtKwh)}`);
  }
  if (hasFiniteNumber(entry.markupMinCtKwh) && hasFiniteNumber(entry.markupMaxCtKwh)) {
    spread.push(`Aufschlag je Viertelstunde ${fmtCt(entry.markupMinCtKwh)} bis ${fmtCt(entry.markupMaxCtKwh)}`);
  }
  return `<li>${head}<br>Endpreis ≈ ${fmtCt(fit.gross.interceptCtKwh)} + ${fmtFactor(fit.gross.slope)} × Börse`
    + ` · fester Anteil ${fmtCt(fit.gross.interceptCtKwh)} (netto ${fmtCt(fit.net.interceptCtKwh)})`
    + ` · Faktor ${fmtFactor(fit.gross.slope)} = ${fmtSignedPct(fit.markupPctGross)} auf die Börse (ohne MwSt ${fmtSignedPct(fit.markupPctNet)})`
    + ` · R² ${fmtFactor(fit.r2)}`
    + (spread.length ? `<br><span class="tariff-muted">${spread.join(' · ')}</span>` : '')
    + negativeHtml
    + '</li>';
}

function renderTariffExtras(summary) {
  const kpis = summary?.kpis || {};
  const t = kpis.tariff;
  const has = t && typeof t === 'object';
  setHidden('historyTariffExtras', !has);
  if (!has) return;
  const variable = Number(t.variableSlots || 0) > 0;
  // Ø Börse und Aufschlag (mengengewichtet).
  setText('historyTariffSpotAvg', variable && hasFiniteNumber(t.avgSpotWeightedCtKwh) ? fmtCt(t.avgSpotWeightedCtKwh) : '-');
  setText('historyTariffMarkup', variable && hasFiniteNumber(t.avgMarkupCtKwh) ? fmtCt(t.avgMarkupCtKwh) : '-');
  const houseText = hasFiniteNumber(t.house?.avgCtKwh) ? `Haus ${fmtCt(t.house.avgCtKwh)}` : '';
  const battText = hasFiniteNumber(t.battery?.avgCtKwh) && Number(t.battery.importKwh) > 0 ? `Akku ${fmtCt(t.battery.avgCtKwh)}` : '';
  setText('historyTariffHouseBatt', [houseText, battText].filter(Boolean).join(' · ') || '-');

  // Grundgebühr und Monatskosten (T5): getrennt vom Ø-Arbeitspreis.
  const fee = t.baseFee || {};
  let feeText;
  if (!fee.days) feeText = '-';
  else if (fee.missingDays > 0 && fee.missingDays === fee.days) feeText = 'nicht eingetragen';
  else feeText = `${fmtEur(fee.eur)}${fee.missingDays > 0 ? ` (für ${fee.missingDays} von ${fee.days} Tagen fehlt sie)` : ` (${fee.days} Tage)`}`;
  setText('historyTariffFee', feeText);
  setText('historyTariffCostWithFee', hasFiniteNumber(t.allCostWithFeeEur) ? fmtEur(t.allCostWithFeeEur) : '-');
  setText('historyTariffDynCostWithFee', variable && hasFiniteNumber(t.variableCostWithFeeEur) ? fmtEur(t.variableCostWithFeeEur) : '-');

  // Festpreis-Vergleich mit Grundgebühr (T5/T6).
  const withFee = t.fixedCompareWithFee;
  let feeCompare = '-';
  if (withFee) {
    feeCompare = `${tariffSavingsText(withFee.savingsEur)} (Festpreis ${fmtEur(withFee.fixedEur)} gegen ${fmtEur(withFee.actualEur)})`;
  } else if (t.fixedCompare && Number(t.compareFeeMissingDays || 0) > 0) {
    // Fehlen kann die Gebühr des eigenen Tarifs oder die des Vergleichs (Codex 6c0f6c64).
    feeCompare = Number(t.baseFee?.variableMissingDays || 0) > 0
      ? 'Grundgebühr des dynamischen Tarifs fehlt (Einstellungen → Strompreise)'
      : 'Grundgebühr des Festpreis-Tarifs fehlt (Einstellungen → Strompreise)';
  }
  setText('historyTariffCompareFee', feeCompare);

  // §14a Modul 3 im Vergleich (T11): nur wenn im Zeitraum ein Fenster aktiv war.
  const p14a = t.p14a && Number(t.p14a.slots || 0) > 0 ? t.p14a : null;
  const without = t.fixedCompare?.withoutP14a || null;
  setHidden('historyTariffP14aRow', !p14a);
  setHidden('historyTariffP14aWithoutRow', !(p14a && without));
  setText('historyTariffP14aSaved', p14a
    ? `dynamisch ${eurOrDash(p14a.savedDynamicEur)} · Festpreis ${eurOrDash(p14a.savedFixedEur)} (${fmtKwh(p14a.importKwh)} im Fenster)`
    : '-');
  // Gleiche Basis wie die Zeile darüber (Codex 3cbbdef3): mit Grundgebühr,
  // wenn der Vergleich mit Grundgebühr steht, sonst nur Arbeitspreis.
  const withoutFee = withFee?.withoutP14a || null;
  const shown = withoutFee || without;
  setText('historyTariffP14aWithout', p14a && shown
    ? `dynamisch ${fmtEur(shown.actualEur)} · Festpreis ${fmtEur(shown.fixedEur)} → ${tariffSavingsText(shown.savingsEur)}${withoutFee ? ' (inkl. Grundgebühr)' : ' (nur Arbeitspreis)'}`
    : '-');
  const p14aHints = [];
  if (p14a && t.fixedCompare && hasFiniteNumber(t.fixedCompare.ctKwhWithP14a) && hasFiniteNumber(t.fixedCompare.ctKwh)) {
    p14aHints.push(`Festpreis mit denselben §14a-Fenstern: Ø ${fmtCt(t.fixedCompare.ctKwhWithP14a)} statt ${fmtCt(t.fixedCompare.ctKwh)}.`);
  }
  if (t.p14a && Number(t.p14a.unknownSlots || 0) > 0) {
    p14aHints.push(`${Number(t.p14a.unknownSlots).toLocaleString('de-DE')} Viertelstunden im §14a-Fenster ohne Netzentgelt im Tarif – dort ohne Abweichung gerechnet.`);
  }
  setText('historyTariffP14aHint', p14aHints.join(' '));
  setHidden('historyTariffP14aHint', p14aHints.length === 0);

  // Geschätzte Anbieter-Endpreise (T3): mitgezählt, Anteil sichtbar, Schalter.
  const estSlots = Number(t.estimatedSlots || 0);
  setHidden('historyTariffEstimatedRow', estSlots === 0 && !t.excludeEstimated);
  setText('historyTariffEstimated', estSlots > 0
    ? `${estSlots.toLocaleString('de-DE')} Viertelstunden mit geschätztem Anbieterpreis (${fmtKwh(t.estimatedImportKwh)}, ${fmtPct(t.estimatedSharePct)} des Bezugs)${t.excludeEstimated ? ' – nicht mitgezählt' : ' – mitgezählt'}.`
    : 'Keine geschätzten Anbieterpreise im Zeitraum.');
  const toggle = byId('historyTariffEstimatedToggle');
  if (toggle) toggle.checked = !t.excludeEstimated;

  const validText = tariffValidFromText(t.validFrom);
  setText('historyTariffValidFrom', validText);
  setHidden('historyTariffValidFrom', !validText);

  // Formel je Tarif und Modul-3-Fenster (T2/T10).
  const fits = Array.isArray(t.fits) ? t.fits.filter((entry) => Number(entry.n || 0) > 0 || entry.negative) : [];
  setHidden('historyTariffFormulaWrap', !variable || fits.length === 0);
  setHtml('historyTariffFormula', fits.map(tariffFitHtml).join(''));
}

// ── Monate im Vergleich (Jahr/Alle) ─────────────────────────────────────────
function tariffMonthLabel(key) {
  const text = String(key || '');
  if (!/^\d{4}-\d{2}$/.test(text)) return text;
  return `${MONTH_SHORT[Number(text.slice(5, 7)) - 1]} ${text.slice(2, 4)}`;
}

function renderTariffMonthChart(summary) {
  const view = String(summary?.view || '');
  const rows = Array.isArray(summary?.tariffMonthRows) ? summary.tariffMonthRows : [];
  const show = (view === 'year' || view === 'all') && rows.length > 0;
  setHidden('historyTariffMonthWrap', !show);
  const mountId = 'historyTariffMonthChart';
  if (!show) {
    if (historyChartInstances[mountId]) { historyChartInstances[mountId].destroy(); delete historyChartInstances[mountId]; }
    return;
  }
  const mode = historyState.tariffMonthMode;
  for (const [id, m] of [['historyTariffMonthQtyBtn', 'qty'], ['historyTariffMonthCostBtn', 'cost'], ['historyTariffMonthPriceBtn', 'price']]) {
    byId(id)?.classList.toggle('is-active', mode === m);
  }
  const mount = byId(mountId);
  if (!mount || typeof Chart === 'undefined') return;
  if (historyChartInstances[mountId]) { historyChartInstances[mountId].destroy(); delete historyChartInstances[mountId]; }
  const labels = rows.map((row) => tariffMonthLabel(row.key));
  const isFixed = (row) => Number(row.variableSlots || 0) === 0;
  const val = (v) => (hasFiniteNumber(v) ? Number(v) : null);
  const datasets = [];
  if (mode === 'qty') {
    datasets.push({ type: 'bar', label: 'Netzbezug dynamisch', data: rows.map((r) => (isFixed(r) ? null : val(r.importKwh))), backgroundColor: '#67a5ff', yAxisID: 'yLeft', stack: 'a', order: 2 });
    datasets.push({ type: 'bar', label: 'Festtarif', data: rows.map((r) => (isFixed(r) ? val(r.allImportKwh) : null)), backgroundColor: '#9ca3af55', yAxisID: 'yLeft', stack: 'a', order: 2 });
  } else if (mode === 'cost') {
    datasets.push(...tariffMonthCostDatasets(rows));
  }
  const line = (label, key, color, dash = []) => ({
    type: 'line', label, data: rows.map((r) => (isFixed(r) ? null : val(typeof key === 'function' ? key(r) : r[key]))),
    borderColor: color, backgroundColor: color, borderWidth: 2, borderDash: dash, pointRadius: 3, spanGaps: false,
    yAxisID: mode === 'price' ? 'yLeft' : 'yRight', order: 1
  });
  datasets.push(line('Ø Bezugspreis', 'avgImportCtKwh', '#ff9f43'));
  datasets.push(line('Ø Börse (mengengewichtet)', 'avgSpotWeightedCtKwh', '#34d399'));
  datasets.push(line('Vergleichs-Festpreis', (r) => r.fixedCompare?.ctKwh, '#e5e7eb', [5, 4]));
  const leftUnit = mode === 'qty' ? 'kWh' : (mode === 'cost' ? 'EUR' : 'ct/kWh');
  const leftFmt = mode === 'qty' ? fmtKwh : (mode === 'cost' ? fmtEur : fmtCt);
  mount.innerHTML = `<div class="history-chart-mount-container"><canvas id="${mountId}Canvas"></canvas></div>`;
  mount.firstElementChild.style.height = '280px';
  const canvas = document.getElementById(`${mountId}Canvas`);
  if (!canvas) return;
  const scales = {
    x: { stacked: true, ticks: { color: '#9ca3af', font: { size: 9 }, maxRotation: 0, autoSkip: true, maxTicksLimit: 14 }, grid: { color: '#e5e7eb20' } },
    yLeft: { stacked: mode !== 'price', position: 'left', beginAtZero: mode !== 'price', title: { display: true, text: leftUnit, color: '#9ca3af', font: { size: 10 } }, ticks: { color: '#9ca3af', font: { size: 9 }, callback: (v) => leftFmt(v) }, grid: { color: '#e5e7eb20' } }
  };
  if (mode !== 'price') {
    scales.yRight = { position: 'right', title: { display: true, text: 'ct/kWh', color: '#9ca3af', font: { size: 10 } }, ticks: { color: '#9ca3af', font: { size: 9 }, callback: (v) => fmtCt(v) }, grid: { drawOnChartArea: false } };
  }
  historyChartInstances[mountId] = new Chart(canvas, {
    data: { labels, datasets },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      interaction: { mode: 'index', intersect: false },
      plugins: {
        legend: { display: true, position: 'top', labels: { color: '#9ca3af', font: { size: 10 }, usePointStyle: true, padding: 10 } },
        tooltip: {
          backgroundColor: '#1a1a2eee', titleColor: '#e5e7eb', bodyColor: '#e5e7eb', borderColor: '#334155', borderWidth: 1, padding: 8,
          callbacks: {
            label: (ctx) => {
              if (ctx.raw == null) return null;
              const isLine = ctx.dataset.type === 'line';
              const fmt = isLine ? fmtCt : leftFmt;
              return `${ctx.dataset.label}: ${fmt(ctx.raw)}`;
            },
            afterBody: (items) => {
              const row = rows[items?.[0]?.dataIndex];
              if (!row) return '';
              const lines = [];
              const missing = isFixed(row) ? row.baseFee?.missingDays : row.baseFee?.variableMissingDays;
              if (Number(missing || 0) > 0) lines.push(`Grundgebühr fehlt für ${missing} Tage`);
              if (isFixed(row)) return ['Festtarif – kein dynamischer Tarif in diesem Monat', ...lines].join('\n');
              if (Number(row.estimatedSlots || 0) > 0) lines.push(`geschätzt: ${fmtPct(row.estimatedSharePct)} des Bezugs`);
              if (row.fixedCompare) lines.push(`Festpreis: ${tariffSavingsText(row.fixedCompare.savingsEur)}`);
              return lines.join('\n');
            }
          }
        }
      },
      scales
    }
  });
}

// Kosten je Monat: Arbeitspreis + Grundgebühr, auch im Festtarif (Codex
// 6c0f6c64). Ist die Gebühr nicht für alle Tage bekannt, bleibt ihr Balken
// leer (Tooltip sagt es) statt einen Teilbetrag als ganzen Monat zu zeigen.
function tariffMonthCostDatasets(rows) {
  const isFixed = (row) => Number(row.variableSlots || 0) === 0;
  const val = (v) => (hasFiniteNumber(v) ? Number(v) : null);
  const fee = (row) => {
    const f = row.baseFee;
    if (!f) return null;
    if (isFixed(row)) return f.days > 0 && f.missingDays === 0 ? val(f.eur) : null;
    return f.variableDays > 0 && f.variableMissingDays === 0 ? val(f.variableEur) : null;
  };
  return [
    { type: 'bar', label: 'Arbeitspreis', data: rows.map((r) => (isFixed(r) ? null : val(r.importCostEur))), backgroundColor: '#67a5ff', yAxisID: 'yLeft', stack: 'a', order: 2 },
    { type: 'bar', label: 'Festtarif', data: rows.map((r) => (isFixed(r) ? val(r.allImportCostEur) : null)), backgroundColor: '#9ca3af55', yAxisID: 'yLeft', stack: 'a', order: 2 },
    { type: 'bar', label: 'Grundgebühr', data: rows.map(fee), backgroundColor: '#f5c451', yAxisID: 'yLeft', stack: 'a', order: 2 }
  ];
}

function setTariffMonthMode(mode) {
  if (!TARIFF_MONTH_MODES.includes(mode)) return;
  historyState.tariffMonthMode = mode;
  writeStoredChoice(TARIFF_MONTH_MODE_KEY, mode);
  if (historyState.lastSummary) renderTariffMonthChart(historyState.lastSummary);
}

// ── Streudiagramm Endpreis gegen Börse (Woche/Monat/Jahr/Alle) ──────────────
// Streudaten: gemerkt je Abfrage (Darstellungswechsel zeichnen renderSummary
// neu, ohne neu zu holen, Codex 6c0f6c64). Gezeigt wird nur die Antwort der
// zuletzt gewünschten Abfrage; eine noch laufende gleiche Anfrage wird
// übernommen, statt verworfen (Codex 63d6a96f). Eine frisch geladene
// Zusammenfassung macht den Stand ungültig (Epoche).
let tariffScatterCache = { key: null, data: null };
let tariffScatterPending = null;   // { key, epoch }
let tariffScatterWanted = null;
let tariffScatterEpoch = 0;
let scatterFetchImpl = null;
function setScatterFetch(fn) {
  scatterFetchImpl = typeof fn === 'function' ? fn : null;
  invalidateTariffScatter();
}
function invalidateTariffScatter() {
  tariffScatterEpoch += 1;
  tariffScatterCache = { key: null, data: null };
  tariffScatterPending = null;
}
const SCATTER_FIT_COLORS = ['#ff9f43', '#67a5ff', '#f5c451', '#34d399'];

function tariffScatterDatasets(data) {
  const datasets = [];
  const points = Array.isArray(data?.points) ? data.points : null;
  const bins = Array.isArray(data?.bins) ? data.bins : [];
  let xs = [];
  if (points && points.length) {
    const radius = (kwh) => Math.max(1.5, Math.min(6, 1.5 + Math.sqrt(Math.max(0, kwh)) * 3));
    const real = points.filter((p) => !p[3]);
    const est = points.filter((p) => p[3]);
    const pos = real.filter((p) => p[0] >= 0);
    const neg = real.filter((p) => p[0] < 0);
    datasets.push({ type: 'scatter', label: 'Viertelstunden', data: pos.map((p) => ({ x: p[0], y: p[1], kwh: p[2] })), backgroundColor: '#67a5ff88', pointRadius: pos.map((p) => radius(p[2])) });
    if (neg.length) datasets.push({ type: 'scatter', label: 'Börse negativ', data: neg.map((p) => ({ x: p[0], y: p[1], kwh: p[2] })), backgroundColor: '#f8717188', pointRadius: neg.map((p) => radius(p[2])) });
    if (est.length) datasets.push({ type: 'scatter', label: 'geschätzt', data: est.map((p) => ({ x: p[0], y: p[1], kwh: p[2] })), backgroundColor: '#9ca3af88', pointRadius: est.map((p) => radius(p[2])) });
    xs = points.map((p) => p[0]);
  } else if (bins.length) {
    const radius = (kwh) => Math.max(2, Math.min(9, 2 + Math.sqrt(Math.max(0, kwh)) * 0.6));
    datasets.push({ type: 'scatter', label: 'Ø je 1 ct Börse', data: bins.map((b) => ({ x: b.avgSpotCt, y: b.avgCt, kwh: b.importKwh, n: b.n, min: b.minCt, max: b.maxCt })), backgroundColor: bins.map((b) => (b.avgSpotCt < 0 ? '#f87171aa' : '#67a5ffaa')), pointRadius: bins.map((b) => radius(b.importKwh)) });
    // Min/Max je Klasse als senkrechte Striche (Linien-Datensatz mit Lücken).
    const whiskers = [];
    for (const b of bins) {
      if (b.maxCt - b.minCt < 0.01) continue;
      whiskers.push({ x: b.avgSpotCt, y: b.minCt }, { x: b.avgSpotCt, y: b.maxCt }, { x: null, y: null });
    }
    if (whiskers.length) datasets.push({ type: 'line', label: 'Spanne je Klasse', data: whiskers, borderColor: '#9ca3af88', borderWidth: 1, pointRadius: 0, spanGaps: false });
    xs = bins.map((b) => b.avgSpotCt);
  }
  if (!xs.length) return datasets;
  const minX = Math.min(...xs);
  const maxX = Math.max(...xs);
  const fits = (Array.isArray(data?.fits) ? data.fits : []).filter((entry) => entry.fit).slice(0, SCATTER_FIT_COLORS.length);
  fits.forEach((entry, index) => {
    const from = Math.max(0, minX);
    const a = entry.fit.gross.interceptCtKwh;
    const b = entry.fit.gross.slope;
    datasets.push({ type: 'line', label: `Formel ${tariffFitLabel(entry)}`, data: [{ x: from, y: a + b * from }, { x: maxX, y: a + b * maxX }], borderColor: SCATTER_FIT_COLORS[index], borderWidth: 2, pointRadius: 0 });
  });
  datasets.push({ type: 'line', label: 'ohne Aufschlag (Endpreis = Börse)', data: [{ x: minX, y: minX }, { x: maxX, y: maxX }], borderColor: '#e5e7eb66', borderDash: [4, 4], borderWidth: 1, pointRadius: 0 });
  return datasets;
}

function renderTariffScatter(data) {
  const mountId = 'historyTariffScatterChart';
  const mount = byId(mountId);
  if (historyChartInstances[mountId]) { historyChartInstances[mountId].destroy(); delete historyChartInstances[mountId]; }
  if (!mount) return;
  const datasets = tariffScatterDatasets(data);
  if (!datasets.length) {
    mount.innerHTML = '<div class="history-chart-empty">Keine Viertelstunden mit dynamischem Tarif und Börsenpreis.</div>';
    setText('historyTariffScatterLegend', '');
    return;
  }
  if (typeof Chart === 'undefined') return;
  mount.innerHTML = `<div class="history-chart-mount-container"><canvas id="${mountId}Canvas"></canvas></div>`;
  mount.firstElementChild.style.height = '300px';
  const canvas = document.getElementById(`${mountId}Canvas`);
  if (!canvas) return;
  historyChartInstances[mountId] = new Chart(canvas, {
    type: 'scatter',
    data: { datasets },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      plugins: {
        legend: { display: true, position: 'top', labels: { color: '#9ca3af', font: { size: 10 }, usePointStyle: true, padding: 10 } },
        tooltip: {
          backgroundColor: '#1a1a2eee', titleColor: '#e5e7eb', bodyColor: '#e5e7eb', borderColor: '#334155', borderWidth: 1, padding: 8,
          callbacks: {
            label: (ctx) => {
              const r = ctx.raw || {};
              if (r.x == null || r.y == null) return null;
              const base = `Börse ${fmtCt(r.x)} → Endpreis ${fmtCt(r.y)} (Aufschlag ${fmtSignedCt(r.y - r.x)})`;
              if (r.n != null) return `${base} · ${r.n} Viertelstunden, ${fmtKwh(r.kwh)}, ${fmtCt(r.min)}–${fmtCt(r.max)}`;
              return r.kwh != null ? `${base} · ${fmtKwh(r.kwh)}` : `${ctx.dataset.label}: ${fmtCt(r.y)}`;
            }
          }
        }
      },
      scales: {
        x: { type: 'linear', title: { display: true, text: 'Börse ct/kWh', color: '#9ca3af', font: { size: 10 } }, ticks: { color: '#9ca3af', font: { size: 9 } }, grid: { color: '#e5e7eb20' } },
        y: { title: { display: true, text: 'Endpreis ct/kWh', color: '#9ca3af', font: { size: 10 } }, ticks: { color: '#9ca3af', font: { size: 9 } }, grid: { color: '#e5e7eb20' } }
      }
    }
  });
  const legend = [];
  if (data?.points == null) legend.push('Je 1 ct Börse ein Punkt: Ø Endpreis, Größe nach kWh, Strich = günstigste bis teuerste Viertelstunde.');
  else if (data?.thinned) legend.push('Für die Anzeige gleichmäßig auf 3000 Punkte ausgedünnt.');
  else legend.push('Jede Viertelstunde ein Punkt, Größe nach Netzbezug.');
  if (data?.overallFit?.fit && (data.fits || []).length > 1) legend.push('Je Tarif und §14a-Fenster eine eigene Formel.');
  setText('historyTariffScatterLegend', legend.join(' '));
}

async function loadTariffScatter(summary) {
  const view = String(summary?.view || '');
  const visible = TARIFF_CARD_VIEWS.has(view) && Number(summary?.kpis?.tariff?.variableSlots || 0) > 0;
  setHidden('historyTariffScatterWrap', !visible);
  const scatterFetch = scatterFetchImpl || apiFetch;
  if (!visible || typeof scatterFetch !== 'function') { tariffScatterWanted = null; return; }
  const date = String(summary?.date || byId('historyDate')?.value || '');
  const estimated = historyState.tariffEstimated === 'exclude' ? '&estimated=exclude' : '';
  const key = `${view}|${date}|${estimated}`;   // Cache-Schlüssel der Abfrage
  tariffScatterWanted = key;
  if (tariffScatterCache.key === key && tariffScatterCache.data) {
    renderTariffScatter(tariffScatterCache.data);
    return;
  }
  // Läuft dieselbe Abfrage schon, zeigt ihre Antwort das Ergebnis.
  if (tariffScatterPending && tariffScatterPending.key === key && tariffScatterPending.epoch === tariffScatterEpoch) return;
  const epoch = tariffScatterEpoch;
  tariffScatterPending = { key, epoch };
  const settle = () => {
    if (tariffScatterPending && tariffScatterPending.key === key && tariffScatterPending.epoch === epoch) tariffScatterPending = null;
  };
  try {
    // URL als Literal im Aufruf: tests/endpoint-inventory.mjs liest sie so.
    const response = await scatterFetch(`/api/history/tariff-scatter?view=${encodeURIComponent(view)}&date=${encodeURIComponent(date)}${estimated}`);
    const payload = await response.json();
    settle();
    if (epoch !== tariffScatterEpoch) return;   // inzwischen ungültig, neue Anfrage folgt
    if (!response.ok) {
      if (tariffScatterWanted === key) setText('historyTariffScatterLegend', `Streudiagramm nicht geladen: ${payload?.error || response.status}`);
      return;
    }
    tariffScatterCache = { key, data: payload };
    if (tariffScatterWanted === key) renderTariffScatter(payload);
  } catch (error) {
    settle();
    if (epoch === tariffScatterEpoch && tariffScatterWanted === key) {
      setText('historyTariffScatterLegend', `Streudiagramm nicht geladen: ${error.message}`);
    }
  }
}

function setTariffEstimated(include) {
  historyState.tariffEstimated = include ? 'include' : 'exclude';
  writeStoredChoice(TARIFF_ESTIMATED_KEY, historyState.tariffEstimated);
  loadHistorySummary();
}

// ── Eigenverbrauch bewertet (T4/T7), zusätzlich zum Schalter „Marktwert“ ────
function renderSelfUseCard(summary) {
  const view = String(summary?.view || '');
  const kpis = summary?.kpis || {};
  const s = kpis.tariff?.selfUse;
  const visible = TARIFF_CARD_VIEWS.has(view) && s && Number(s.slots || 0) > 0;
  setHidden('historySelfUseCard', !visible);
  if (!visible) return;
  const b = s.battery || {};
  setText('historySelfUsePeff', ctOrDash(s.peffCtKwh));
  setText('historySelfUsePeffNoOpp', ctOrDash(s.peffWithoutOpportunityCtKwh));
  setText('historySelfUseLoadAvg', ctOrDash(s.loadAvgCtKwh));
  setText('historySelfUseLoad', fmtKwh(s.loadKwh));
  setText('historySelfUseAdvantage', eurOrDash(s.advantageEur));
  setText('historySelfUsePvGain', eurOrDash(s.pvDirectGainEur));
  setText('historySelfUsePvKwh', fmtKwh(s.pvDirectKwh));
  setText('historySelfUsePvRate', ctOrDash(s.pvDirectGainCtKwh));
  setText('historySelfUseBattResult', eurOrDash(b.resultEur));
  setText('historySelfUseBattIn', `${fmtKwh(b.chargedPvKwh)} PV · ${fmtKwh(b.chargedGridKwh)} Netz`);
  setText('historySelfUseBattOut', `${fmtKwh(b.dischargedHouseKwh)} Haus · ${fmtKwh(b.dischargedGridKwh)} Netz`);
  setText('historySelfUseBattPrices', `${ctOrDash(b.inCtKwh)} → ${ctOrDash(b.outCtKwh)}`);
  setText('historySelfUseBattEta', hasFiniteNumber(b.etaPct) ? fmtPct(b.etaPct) : '-');
  const soc = hasFiniteNumber(b.storedDeltaKwh) && Number(b.storedDeltaKwh) !== 0
    ? `Ladestand am Rand ${fmtKwh(b.storedDeltaKwh)} zum Einstandspreis: ${fmtEur(b.socCorrectionEur)} (im Ergebnis).`
    : '';
  setText('historySelfUseSoc', soc);
  setHidden('historySelfUseSoc', !soc);
  renderSelfUseSystem(b.system);
  // T13 B (Christin 24.11.2026): mit gemessenem Speicherweg bewertet die Karte den
  // Akku mit Wandlung; zum Vergleich die bisherige Bewertung aus den Flüssen.
  const f = s.flowsValuation || {};
  const acb = b.acBasis || {};
  const valuation = s.valuation === 'ac'
    ? `Mit Wandlung bewertet: Entladung × ${fmtPct(acb.dischargeEtaPct)}, `
      + (hasFiniteNumber(acb.chargerEtaPct) ? `Netzladung ÷ ${fmtPct(acb.chargerEtaPct)}` : 'Netzladung ohne Korrektur (zu wenig gemessen)')
      + `, Hausverbrauch gemessen. Ohne Wandlung (aus den Flüssen) wären es Akku-Ergebnis ${eurOrDash(f.batteryResultEur)}, `
      + `Vorteil ${eurOrDash(f.advantageEur)}, effektiver Preis ${ctOrDash(f.peffCtKwh)} bei ${fmtKwh(f.loadKwh)}.`
      + (hasFiniteNumber(s.otherConversionCostEur) && Number(s.otherConversionCostEur) !== 0
        ? ` Wechselrichter außerhalb des Akku-Wegs (Leerlauf, PV-Wandlung): ${fmtEur(s.otherConversionCostEur)}, im Vorteil schon abgezogen.`
        : '')
    : '';
  setText('historySelfUseValuation', valuation);
  setHidden('historySelfUseValuation', !valuation);
  setText('historySelfUsePremium', hasFiniteNumber(kpis.marketPremiumEur) ? fmtEur(kpis.marketPremiumEur) : '-');
  const skipped = Number(s.skippedNoFlowSlots || 0) + Number(s.skippedNoPriceSlots || 0);
  const notes = [];
  if (Number(s.skippedNoFlowSlots || 0) > 0) notes.push(`${Number(s.skippedNoFlowSlots).toLocaleString('de-DE')} Viertelstunden ohne Flussdaten`);
  if (Number(s.skippedNoPriceSlots || 0) > 0) notes.push(`${Number(s.skippedNoPriceSlots).toLocaleString('de-DE')} ohne Preis`);
  setText('historySelfUseSkipped', skipped > 0 ? `Nicht bewertet: ${notes.join(', ')}.` : '');
  setHidden('historySelfUseSkipped', skipped === 0);
}

// Speicherweg mit Wandlung (T12, Christin 23.11.2026): Systemwirkungsgrad (AC)
// = Laden × Akku (DC) × Entladen, Verluste in kWh und €. Nicht messbar → Grund,
// nie ein geratener Wert.
function selfUseKwhEur(kwh, eur) {
  return hasFiniteNumber(eur) ? `${fmtKwh(kwh)} · ${fmtEur(eur)}` : fmtKwh(kwh);
}

function renderSelfUseSystem(sys) {
  const ok = Boolean(sys && sys.status === 'ok');
  setHidden('historySelfUseSystem', !ok);
  const unavailable = sys && !ok
    ? `Systemwirkungsgrad (AC): ${sys.reason || 'nicht verfügbar'}.`
    : '';
  setText('historySelfUseSysUnavailable', unavailable);
  setHidden('historySelfUseSysUnavailable', !unavailable);
  if (!ok) return;
  const pct = (value) => (hasFiniteNumber(value) ? fmtPct(value) : '-');
  setText('historySelfUseSysEta', pct(sys.systemEtaPct));
  setText('historySelfUseSysCharge', hasFiniteNumber(sys.chargerEtaPct)
    ? `${pct(sys.chargeEtaPct)} (Lader ${pct(sys.chargerEtaPct)})`
    : pct(sys.chargeEtaPct));
  setText('historySelfUseSysDc', pct(sys.dcEtaPct));
  setText('historySelfUseSysDischarge', pct(sys.dischargeEtaPct));
  const l = sys.losses || {};
  setText('historySelfUseSysLossTotal', `${selfUseKwhEur(l.totalKwh, l.totalEur)}${l.complete === false ? ' (unvollständig)' : ''}`);
  setText('historySelfUseSysLossDc', selfUseKwhEur(l.dcKwh, l.dcEur));
  setText('historySelfUseSysLossCharge', selfUseKwhEur(l.chargeKwh, l.chargeEur));
  setText('historySelfUseSysLossDischarge', selfUseKwhEur(l.dischargeKwh, l.dischargeEur));
  const pr = sys.prices || {};
  const chargeBasis = pr.chargeBasis === 'pv' ? 'zur Ø Börse des PV-Stroms' : 'zum Ø Preis der Netzladung';
  setText('historySelfUseSysPrices', `Bewertet wie oben: Laden-Verlust ${chargeBasis} (${ctOrDash(pr.chargeCtKwh)}), `
    + `Akku- und Entlade-Verlust zum Einstandspreis je geladener kWh (${ctOrDash(pr.storedCtKwh)}).`
    + (l.complete === false
      ? ` Akku (DC) nur über ${fmtPct(l.dcCoveragePct)} der Messzeit (Ladestand fehlte zeitweise) – die Summe ist unvollständig.`
      : ''));
  const basis = sys.basis || {};
  const range = basis.firstDay && basis.lastDay
    ? (basis.firstDay === basis.lastDay ? fmtDateDe(basis.firstDay) : `${fmtDateDe(basis.firstDay)} bis ${fmtDateDe(basis.lastDay)}`)
    : '-';
  const e = sys.energy || {};
  const flow = hasFiniteNumber(e.inputKwh)
    ? ` Eingesetzt ${fmtKwh(e.inputKwh)}, AC aus dem Akku ${fmtKwh(e.acOutKwh)}, Ladestand ${fmtKwh(e.storedDeltaKwh)}.`
    : '';
  setText('historySelfUseSysBasis', `Gemessen aus den Rohwerten: ${Number(basis.days || 0).toLocaleString('de-DE')} Tage (${range}), `
    + `${hasFiniteNumber(basis.hours) ? fmtHours(basis.hours) : '-'} Messzeit. Laden/Entladen erst ab 100 W.${flow}`);
  const converter = hasFiniteNumber(sys.converterLossKwh)
    ? `Wechselrichter insgesamt in der Messzeit (mit Leerlauf und PV-Wandlung): ${fmtKwh(sys.converterLossKwh)}.`
    : '';
  setText('historySelfUseSysConverter', converter);
  setHidden('historySelfUseSysConverter', !converter);
  const note = sys.note || (sys.verified ? '' : `${sys.label || 'Dieses Profil'}: am Gerät noch nicht gegengeprüft.`);
  setText('historySelfUseSysNote', note);
  setHidden('historySelfUseSysNote', !note);
}

historyState.tariffEstimated = readStoredChoice(TARIFF_ESTIMATED_KEY, ['include', 'exclude'], 'include');
historyState.tariffMonthMode = readStoredChoice(TARIFF_MONTH_MODE_KEY, TARIFF_MONTH_MODES, 'qty');

function renderSummaryStatus(summary) {
  const unresolved = summary?.meta?.unresolved || {};
  const warningCount = Number(unresolved.incompleteSlots || 0);
  const estimatedCount = Number(unresolved.estimatedSlots || 0);
  const sources = sourceSummary(summary);
  const summaryParts = [];
  // „geschätzt“ = ein Grundwert fehlte und wurde aus der Energiebilanz aufgefüllt; exakt berechnete Werte
  // (Akku-Leistung = Entladen − Laden) zählen nicht (Christin 05.12.2026).
  if (warningCount > 0) summaryParts.push(`${slotLabel(warningCount, 'Viertelstunde', 'Viertelstunden')} unvollständig`);
  if (estimatedCount > 0) summaryParts.push(`${slotLabel(estimatedCount, 'Viertelstunde', 'Viertelstunden')} geschätzt (Lücke aus der Energiebilanz aufgefüllt)`);
  setBanner(summaryParts.length ? `${summaryParts.join(', ')}.` : 'Historie geladen.', warningCount ? 'warn' : 'success');

  // Zahlen sind Viertelstunden. Erklärungen als Hinweis beim Darüberfahren (Christin 05.12.2026).
  const infoParts = [];
  const info = (text, title) => infoParts.push(`<span title="${escapeHtml(title)}">${escapeHtml(text)}</span>`);
  // Gezählt wird, wofür eine Quelle VORLIEGT (beide möglich) — nicht, welche genutzt wurde (Codex 1a99e33d P2).
  if (sources.localLiveSlots > 0) info(`${sources.localLiveSlots} mit eigenen Messwerten`, 'Viertelstunden, für die DVhub eigene Messwerte hat. Eigene Messwerte gehen vor.');
  if (sources.vrmImportSlots > 0) info(`${sources.vrmImportSlots} mit VRM-Daten`, 'Viertelstunden, für die Daten aus dem VRM-Import (Victron-Portal) vorliegen. Genutzt werden sie dort, wo eigene Messwerte fehlen oder unvollständig sind.');
  if (Number(unresolved.missingImportPriceSlots || 0) > 0) {
    info(`${unresolved.missingImportPriceSlots} ohne Bezugspreis`, 'Für diese Viertelstunden ist kein Strompreis für den Bezug hinterlegt; ihre Kosten fehlen in der Summe.');
  }
  if (Number(unresolved.missingMarketPriceSlots || 0) > 0) {
    info(`${unresolved.missingMarketPriceSlots} ohne Marktpreis`, 'Für diese Viertelstunden fehlt der Börsenpreis; ihr Einspeiseerlös fehlt in der Summe.');
  }
  historyState.statusInfoExpanded = false;
  setStatusInfo(infoParts.join(''));
}

function renderSummary(summary) {
  historyState.lastSummary = summary;
  historyState.detailsExpanded = false;
  renderKpis(summary);
  renderTariffCard(summary);
  renderTariffExtras(summary);
  renderTariffMonthChart(summary);
  renderSelfUseCard(summary);
  loadTariffScatter(summary);
  renderLayout(summary);
  renderCharts(summary);
  renderDetailsSection();
  renderSummaryStatus(summary);
  const versionLabel = summary?.app?.versionLabel ? ` · ${summary.app.versionLabel}` : '';
  setText('historyMeta', `${String(summary?.view || '').toUpperCase()} · ${summary?.date || currentDateValue()}${versionLabel}`);
  bindHistoryToggle('historyStatusInfoToggle', () => {
    historyState.statusInfoExpanded = !historyState.statusInfoExpanded;
    renderStatusInfo();
  });
  const setDvPriceMode = (mode) => {
    historyState.dvPriceMode = mode;
    const summary = historyState.lastSummary;
    if (String(summary?.view || '') === 'year') {
      renderDvMonthlyPrices(Array.isArray(summary?.rows) ? summary.rows : []);
    }
  };
  bindHistoryToggle('historyTariffMonthQtyBtn', () => setTariffMonthMode('qty'));
  bindHistoryToggle('historyTariffMonthCostBtn', () => setTariffMonthMode('cost'));
  bindHistoryToggle('historyTariffMonthPriceBtn', () => setTariffMonthMode('price'));
  const estimatedToggle = byId('historyTariffEstimatedToggle');
  if (estimatedToggle && !estimatedToggle.__historyBound) {
    estimatedToggle.addEventListener('change', () => setTariffEstimated(estimatedToggle.checked));
    estimatedToggle.__historyBound = true;
  }
  bindHistoryToggle('historyDvPriceChartBtn', () => setDvPriceMode('chart'));
  bindHistoryToggle('historyDvPriceTableBtn', () => setDvPriceMode('table'));
  bindHistoryToggle('historyAggregateOverviewBtn', () => {
    const currentView = String(historyState.lastSummary?.view || '');
    if (!isAggregateView(currentView)) return;
    setAggregateMode(currentView, 'overview');
    renderSummary(historyState.lastSummary);
  });
  bindHistoryToggle('historyAggregateTableBtn', () => {
    const currentView = String(historyState.lastSummary?.view || '');
    if (!isAggregateView(currentView)) return;
    setAggregateMode(currentView, 'table');
    renderSummary(historyState.lastSummary);
  });
  bindHistoryToggle('historyEnergyFlowsBtn', () => {
    if (historyState.energyChartMode === 'flows') return;
    historyState.energyChartMode = 'flows';
    writeEnergyChartMode('flows');
    if (historyState.lastSummary) renderSummary(historyState.lastSummary);
  });
  bindHistoryToggle('historyEnergyLinesBtn', () => {
    if (historyState.energyChartMode === 'lines') return;
    historyState.energyChartMode = 'lines';
    writeEnergyChartMode('lines');
    if (historyState.lastSummary) renderSummary(historyState.lastSummary);
  });
  bindHistoryToggle('historyEnergySankeyBtn', () => {
    if (historyState.energyChartMode === 'sankey') return;
    historyState.energyChartMode = 'sankey';
    writeEnergyChartMode('sankey');
    if (historyState.lastSummary) renderSummary(historyState.lastSummary);
  });
}

// Nur die jüngste Summary-Anfrage zählt: eine neue bricht die vorige ab, und
// eine verspätete Antwort eines übersprungenen Zeitraums wird verworfen.
let summaryAbort = null;
let summaryGeneration = 0;
let summaryDebounceTimer = null;
const SUMMARY_DEBOUNCE_MS = 500;

function scheduleHistorySummary() {
  clearTimeout(summaryDebounceTimer);
  if (summaryAbort) summaryAbort.abort();
  setBanner('Historie wird geladen...');
  summaryDebounceTimer = setTimeout(() => { loadHistorySummary(); }, SUMMARY_DEBOUNCE_MS);
}

async function loadHistorySummary() {
  clearTimeout(summaryDebounceTimer);
  const view = byId('historyView')?.value || 'day';
  const date = byId('historyDate')?.value || currentDateValue();
  if (summaryAbort) summaryAbort.abort();
  const controller = typeof AbortController === 'function' ? new AbortController() : null;
  summaryAbort = controller;
  const generation = ++summaryGeneration;
  const isStale = () => generation !== summaryGeneration;
  historyState.loading = true;
  setBanner('Historie wird geladen...');
  try {
    const response = await apiFetch(
      `/api/history/summary?view=${encodeURIComponent(view)}&date=${encodeURIComponent(date)}${historyState.tariffEstimated === 'exclude' ? '&estimated=exclude' : ''}`,
      controller ? { signal: controller.signal } : {}
    );
    const payload = await response.json();
    if (isStale()) return;
    if (!response.ok) {
      if (response.status === 403 && payload && payload.error === 'pro_required') {
        // Zeitraum-Ansicht ist Pro — Fallnetz, falls die Lizenz zwischenzeitlich
        // abgelaufen ist oder der Client-Cache veraltet war. Sperre nachziehen,
        // zurück auf die freie Tagesansicht und Pro-Modal zeigen.
        historyProActive = false;
        applyHistoryViewGating(true);
        const sel = byId('historyView');
        if (sel && sel.value !== 'day') {
          sel.value = 'day';
          // Change dispatchen, damit Summary + Viz auf die Tagesansicht
          // zurückfallen (der Capture-Listener lässt „day" passieren).
          sel.dispatchEvent(new Event('change', { bubbles: true }));
        }
        if (typeof window.openProRequired === 'function') {
          window.openProRequired(HISTORY_PRO_FEATURE);
        }
        return;
      }
      setBanner(`Historie konnte nicht geladen werden: ${payload.error || response.status}`, 'error');
      return;
    }
    // Frische Zusammenfassung (Navigation, „Preise nachladen“): Streudaten neu holen.
    invalidateTariffScatter();
    renderSummary(payload);
    loadMispelOverview();
    loadGridShareCard();
    loadPeakBillingCard();
  } catch (error) {
    if (error?.name === 'AbortError' || isStale()) return;
    setBanner(`Historie konnte nicht geladen werden: ${error.message}`, 'error');
  } finally {
    if (!isStale()) historyState.loading = false;
  }
}

async function triggerBackfill() {
  historyState.backfillBusy = true;
  renderBackfillButtonState();
  setBanner('Preis-Backfill läuft...', 'warn');
  try {
    const response = await apiFetch('/api/history/backfill/prices', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        view: byId('historyView')?.value || 'day',
        date: byId('historyDate')?.value || currentDateValue()
      })
    });
    const payload = await response.json();
    if (!response.ok) {
      setBanner(`Preis-Backfill fehlgeschlagen: ${payload.error || response.status}`, 'error');
      return;
    }
    // Neue Preise ändern die MiSpeL-Summen (negativer Preis, fehlender Preis) —
    // die Übersicht mit der Historie neu laden (Codex 2026-10-18).
    mispelLoadedYear = null;
    await loadHistorySummary();
    if (payload.partial) {
      setBanner(`Preis-Backfill teilweise abgeschlossen: ${payload.importedRows} Preise importiert, offen: ${(payload.openDays || []).join(', ') || '-'}.`, 'warn');
      return;
    }
    setBanner(`Preis-Backfill abgeschlossen: ${payload.importedRows} Preise importiert.`, 'success');
  } catch (error) {
    setBanner(`Preis-Backfill fehlgeschlagen: ${error.message}`, 'error');
  } finally {
    historyState.backfillBusy = false;
    renderBackfillButtonState();
  }
}

function stepCurrentRange(delta) {
  const view = byId('historyView');
  const date = byId('historyDate');
  if (!view || !date) return;
  date.value = shiftDate(date.value || currentDateValue(), view.value || 'day', delta);
  // A programmatic `.value =` assignment does NOT fire a `change` event, so
  // history-viz.js's applyView-on-`change` listener never runs — the viz cards
  // would stay stuck on the date the page loaded with. Dispatch the event
  // explicitly so the viz module follows prev/next navigation. history.js's own
  // `change` listener loads the summary (debounced) — no second call here.
  date.dispatchEvent(new Event('change', { bubbles: true }));
}

async function triggerCsvExport() {
  const view = byId('historyView')?.value || 'day';
  const date = byId('historyDate')?.value || currentDateValue();
  const button = byId('historyExportCsvBtn');
  if (button) { button.disabled = true; button.textContent = 'Export...'; }
  try {
    const response = await apiFetch(`/api/history/export?view=${encodeURIComponent(view)}&date=${encodeURIComponent(date)}`);
    if (!response.ok) {
      const text = await response.text();
      setBanner(`CSV-Export fehlgeschlagen: ${response.status} ${text.slice(0, 200)}`, 'error');
      return;
    }
    const blob = await response.blob();
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `dvhub-history-${view}-${date}.csv`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    setBanner('CSV-Export gespeichert.', 'success');
  } catch (error) {
    setBanner(`CSV-Export fehlgeschlagen: ${error.message}`, 'error');
  } finally {
    if (button) { button.disabled = false; button.textContent = 'CSV-Export'; }
  }
}

// Protokoll „Netzstrom im Akku“ als CSV — mit Token über apiFetch statt als
// schlichter Link (Gesamtprüfung 1.0.9): außerhalb des Heimnetzes bzw. unter
// lanTrust „restricted“ hätte der Browser sonst die 401-Antwort gespeichert.
async function downloadGridShareProtocol() {
  const button = byId('historyGridShareCsv');
  if (button) button.disabled = true;
  try {
    const response = await apiFetch('/api/battery/grid-share/protocol.csv');
    if (!response.ok) {
      const text = await response.text();
      setBanner(`Protokoll-Download fehlgeschlagen: ${response.status} ${text.slice(0, 200)}`, 'error');
      return;
    }
    const blob = await response.blob();
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = 'netzstrom-im-akku-protokoll.csv';
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  } catch (error) {
    setBanner(`Protokoll-Download fehlgeschlagen: ${error.message}`, 'error');
  } finally {
    if (button) button.disabled = false;
  }
}

// Die vier Datenbank-Handlungen (Backup herunterladen, 15-min-Auszug, geplantes
// Backup sofort, Wiederherstellen) sind am 29.07.2026 in die EINSTELLUNGEN
// gewandert, unter „Geplantes Datenbank-Backup" — dorthin, wo auch ihre
// Konfiguration steht. Auf einer Seite, die man täglich zum Anschauen öffnet,
// hatte besonders das nicht umkehrbare „Wiederherstellen" nichts zu suchen.
// Siehe GROUP_ACTIONS in public/settings.js.


// Ermittelt, ob eine aktive Pro-Lizenz vorliegt. Nutzt den geteilten Cache
// window._licenseStateCache (auch von pro-modal.js/settings.js gesetzt); sonst
// ein einmaliger Fetch. Fehler/Unbekannt ⇒ fail-open (true): ein zahlender Kunde
// wird bei Netzfehlern nicht fälschlich ausgesperrt — die harte Schranke sitzt
// serverseitig, und das reaktive 403-Handling in loadHistorySummary fängt einen
// echten Non-Pro-Zugriff ohnehin ab.
function resolveHistoryProActive() {
  const cached = window._licenseStateCache;
  if (cached && typeof cached.status === 'string') {
    return Promise.resolve(cached.status === 'active');
  }
  if (typeof apiFetch !== 'function') return Promise.resolve(true);
  return apiFetch('/api/license/state')
    .then((r) => (r && r.ok ? r.json() : { status: 'unknown' }))
    .then((state) => {
      if (state && state.status && state.status !== 'unknown') {
        window._licenseStateCache = state;
      }
      return !!(state && state.status === 'active');
    })
    .catch(() => true);
}

// Markiert die Premium-Optionen im Dropdown mit 🔒 (locked) bzw. entfernt es
// wieder (Pro aktiv). Rein visuell — die Auswahl-Sperre erledigt der
// Capture-change-Listener. CSP-safe: nur textContent, kein innerHTML.
function applyHistoryViewGating(locked) {
  const sel = byId('historyView');
  if (!sel) return;
  Array.from(sel.options).forEach((opt) => {
    const base = HISTORY_VIEW_LABELS[opt.value] || opt.value;
    const isPremium = HISTORY_PREMIUM_VIEWS.includes(opt.value);
    opt.textContent = (locked && isPremium) ? `${base} \u{1F512}` : base;
  });
}

// Setzt die Auswahl-Sperre auf. Ein Capture-Listener fängt die Auswahl einer
// Premium-Ansicht OHNE Lizenz ab: zurück auf „Tag", Pro-Modal öffnen und die
// beiden Bubble-change-Listener (loadHistorySummary + history-viz applyView)
// gar nicht erst laufen lassen (stopImmediatePropagation). Bei Pro/Unbekannt
// läuft alles normal durch (fail-open).
function initHistoryViewGating() {
  const sel = byId('historyView');
  if (!sel) return;
  sel.addEventListener('change', (e) => {
    if (historyProActive === false && HISTORY_PREMIUM_VIEWS.includes(sel.value)) {
      sel.value = 'day';
      e.stopImmediatePropagation();
      e.preventDefault();
      if (typeof window.openProRequired === 'function') {
        window.openProRequired(HISTORY_PRO_FEATURE);
      }
    }
  }, true); // Capture-Phase — VOR den Bubble-Listenern
  resolveHistoryProActive().then((active) => {
    historyProActive = active;
    applyHistoryViewGating(!active);
  });
}

function bindHistoryControls() {
  const view = byId('historyView');
  const date = byId('historyDate');
  const backfill = byId('historyBackfillBtn');
  const exportBtn = byId('historyExportCsvBtn');
  const gridShareCsv = byId('historyGridShareCsv');
  if (gridShareCsv) gridShareCsv.addEventListener('click', () => { downloadGridShareProtocol(); });
  const prev = byId('historyPrevBtn');
  const next = byId('historyNextBtn');
  // Karten-Dichte: persistierten Wert anwenden + Selektor spiegeln + binden.
  const cardCols = byId('historyCardCols');
  const cols = readCardCols();
  applyCardCols(cols);
  if (cardCols) {
    cardCols.value = String(cols);
    cardCols.addEventListener('change', () => {
      const n = parseInt(cardCols.value, 10) || CARD_COLS_DEFAULT;
      writeCardCols(n);
      applyCardCols(n);
    });
  }
  if (view) view.addEventListener('change', loadHistorySummary);
  if (date) date.addEventListener('change', scheduleHistorySummary);
  if (backfill) backfill.addEventListener('click', triggerBackfill);
  if (exportBtn) exportBtn.addEventListener('click', triggerCsvExport);
  if (prev) prev.addEventListener('click', () => stepCurrentRange(-1));
  if (next) next.addEventListener('click', () => stepCurrentRange(1));
}

// T-0004: §51a lifetime Förder-Verlängerung seit Inbetriebnahme. View-
// independent — fetched once per page load; the row lives on the
// Abregelungs-KPI card next to the per-view §51 counter.
// ── MiSpeL-Übersicht (2026-10-18) ────────────────────────────────────────────
// Je (Rumpf-)Jahr die Pauschalgrenzen und die gemessenen Mengen, bei der
// Abgrenzungsoption zusätzlich Formelsatz A1 je Monat. Lädt nur bei einem
// Jahreswechsel neu (die Rechnung geht über das ganze Jahr).
let mispelLoadedYear = null;
let mispelGeneration = 0;
function fmtDateDe(iso) {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(String(iso || ''));
  return m ? `${m[3]}.${m[2]}.${m[1]}` : String(iso || '');
}
function mispelKwh(value) {
  return Number.isFinite(Number(value)) ? `${Math.round(Number(value)).toLocaleString('de-DE')} kWh` : '–';
}
function renderMispelOverview(data) {
  const card = byId('historyMispelCard');
  const body = byId('historyMispelBody');
  if (!card || !body) return;
  if (!data?.ok || data.mode === 'none' || !Array.isArray(data.perioden) || !data.perioden.length) {
    card.hidden = true;
    return;
  }
  const modeLabel = data.mode === 'abgrenzung' ? 'Abgrenzungsoption' : 'Pauschaloption';
  setText('historyMispelSub', `${modeLabel} ${data.year} · ${data.festlegung} · aus den Messwerten dieser Anlage (keine Abrechnung)`);
  const rows = data.perioden.map((p) => {
    const g = p.grenzen || {};
    const w = p.werte || {};
    const name = `${fmtDateDe(p.von)} – ${fmtDateDe(p.bis)}${p.rumpf ? ' (Rumpfjahr)' : ''}${p.laufend ? ' · läuft' : ''}${p.zukunft ? ' · noch nicht begonnen' : ''}`;
    const change = p.change?.label ? `<br><small>endet mit: ${escapeHtml(p.change.label)}</small>` : '';
    return `<tr><td>${escapeHtml(name)}${change}</td>`
      + `<td>${mispelKwh(g.P1)}</td><td>${mispelKwh(g.P4)}</td>`
      + `<td>${p.zukunft ? '–' : mispelKwh(w.P7)}</td><td>${p.zukunft ? '–' : mispelKwh(w.P15)}</td>`
      + `<td>${p.zukunft ? '–' : mispelKwh(w.P9)}</td><td>${p.zukunft ? '–' : mispelKwh(w.P10)}</td><td>${p.zukunft ? '–' : mispelKwh(w.P11)}</td></tr>`;
  }).join('');
  let html = `<table class="history-summary-table"><thead><tr><th>Zeitraum</th><th>förderfähig bis (P1)</th><th>Erstattung ab (P4)</th>`
    + `<th>Einspeisung (P7)</th><th>förderfähig (P15)</th><th>Netzbezug (P9)</th><th>saldiert (P10)</th><th>voll belastet (P11)</th></tr></thead><tbody>${rows}</tbody></table>`;
  const a = data.abgrenzung;
  if (data.mode === 'abgrenzung' && a && Array.isArray(a.monate) && a.monate.length) {
    const mrows = a.monate.map((m) => `<tr><td>${escapeHtml(m.monat)}</td><td>${mispelKwh(m.f3)}</td><td>${mispelKwh(m.f4)}</td>`
      + `<td>${mispelKwh(m.f5)} / ${mispelKwh(m.f6)}</td><td>${Number.isFinite(m.f14) ? (m.f14 * 100).toFixed(0) + ' %' : '–'}</td>`
      + `<td>${mispelKwh(m.f16)}</td><td>${mispelKwh(m.f20)}</td><td>${mispelKwh(m.f32)}</td></tr>`).join('');
    html += `<p class="card-sub">Abgrenzungsoption, Formelsatz A1 je Monat — Speicherzähler genähert aus der Akku-Leistung.</p>`
      + `<table class="history-summary-table"><thead><tr><th>Monat</th><th>Netzbezug (3)</th><th>Einspeisung (4)</th><th>Speicher lädt / gibt ab</th>`
      + `<th>Wirkungsgrad (14)</th><th>saldierbar (16)</th><th>umlagereduziert (20)</th><th>förderfähig (32)</th></tr></thead><tbody>${mrows}`
      + `<tr><td>Jahr</td><td>${mispelKwh(a.jahr.f3)}</td><td>${mispelKwh(a.jahr.f4)}</td><td>${mispelKwh(a.jahr.f5)} / ${mispelKwh(a.jahr.f6)}</td><td></td>`
      + `<td>${mispelKwh(a.jahr.f16)}</td><td>${mispelKwh(a.jahr.f20)}</td><td>${mispelKwh(a.jahr.f33)}</td></tr></tbody></table>`;
  }
  const notes = [...(data.hinweise || [])];
  const ohnePreis = data.perioden.reduce((n, p) => n + (p.ohnePreis || 0), 0);
  if (ohnePreis > 0) notes.push(`${ohnePreis} Viertelstunden ohne Börsenpreis — dort zählt die Einspeisung wie bei positivem Preis („Preise nachladen“ hilft).`);
  if (notes.length) html += notes.map((n) => `<p class="card-sub">${escapeHtml(n)}</p>`).join('');
  body.innerHTML = html;
  card.hidden = false;
}
async function loadMispelOverview(force = false) {
  const date = byId('historyDate')?.value || currentDateValue();
  const year = Number(String(date).slice(0, 4));
  if (!force && year === mispelLoadedYear) return;
  mispelLoadedYear = year;
  // Schneller Jahreswechsel: nur die Antwort der letzten Anfrage zeichnen.
  const generation = ++mispelGeneration;
  try {
    const r = await apiFetch(`/api/history/mispel?year=${year}`);
    const data = r.ok ? await r.json() : null;
    if (generation !== mispelGeneration) return;
    renderMispelOverview(data);
  } catch (_) {
    if (generation === mispelGeneration) renderMispelOverview(null);
  }
}

// Netzstrom im Akku (services/optimizer/grid-share.js, 02.11.2026): Verlauf des
// virtuellen Zählers am gewählten Tag + Tagesprotokoll (Nachweis für die
// Direktvermarktung). Nur sichtbar, wenn Netzladen erlaubt ist oder Netzstrom
// im Akku steckt bzw. das Protokoll Einträge hat.
let gridShareGeneration = 0;
// Protokoll ausklappbar (23.11.2026): Bei einem Wechsel der Ansicht gilt der
// Standard — seit 05.12.2026 in jeder Ansicht zu, auch am Tag (Christin);
// innerhalb derselben Ansicht bleibt, was man selbst auf- oder zugeklappt hat
// (Blättern lädt neu).
let gridShareDetailsView = null;
function gridShareDetailsDefaultOpen() {
  return false;
}
function applyGridShareDetailsDefault(view) {
  const details = byId('historyGridShareDetails');
  if (!details || gridShareDetailsView === view) return;
  gridShareDetailsView = view;
  details.open = gridShareDetailsDefaultOpen(view);
}
const GRID_SHARE_KEYS = ['battery_grid_share_wh', 'grid_to_battery_w', 'battery_grid_share_to_home_w', 'battery_grid_share_to_grid_w'];
function fmtGs(v, digits = 2) {
  return Number.isFinite(Number(v)) ? Number(v).toLocaleString('de-DE', { minimumFractionDigits: digits, maximumFractionDigits: digits }) : '–';
}
// ── Peak Shaving P4: Leistungsentgelt (RLM) in Monat und Jahr ───────────────
let peakBillingGeneration = 0;
const psEur = (v) => (Number.isFinite(Number(v)) && v !== null ? `${Number(v).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} €` : '–');
const psKw = (w) => (Number.isFinite(Number(w)) && w !== null ? `${(Number(w) / 1000).toLocaleString('de-DE', { minimumFractionDigits: 1, maximumFractionDigits: 1 })} kW` : '–');
const psNum = (v, d = 0) => (Number.isFinite(Number(v)) && v !== null ? Number(v).toLocaleString('de-DE', { minimumFractionDigits: d, maximumFractionDigits: d }) : '–');

function peakBillingHtml(data) {
  const b = data.billing || {};
  const monthModel = data.model === 'month';
  const tier = b.tier === 'high' ? 'ab 2.500 h' : b.tier === 'low' ? 'unter 2.500 h' : '–';
  const rows = [];
  const row = (l, v, t = '') => rows.push(`<tr${t ? ` title="${escapeHtml(t)}"` : ''}><td>${escapeHtml(l)}</td><td>${escapeHtml(v)}</td></tr>`);
  if (data.view === 'month' && data.month) {
    const m = data.month;
    row('Spitze im Monat (15 min)', psKw(m.peakW));
    row('Netzbezug im Monat', `${psNum(m.energyKwh)} kWh`);
    if (monthModel) {
      row('Leistungsentgelt Monat', psEur(m.demandChargeEur));
      row('Arbeitsentgelt Monat', psEur(m.energyChargeEur));
      row('Netzentgelt Monat', psEur(m.totalEur));
      row('Vermieden (Monat)', psEur(m.avoidedEur), 'Gegenüber der Monatsspitze ohne Akku-Beitrag (Bezug + Akku-Entladung je Viertelstunde).');
    } else {
      row('Arbeitsentgelt Monat', psEur(m.energyChargeEur), 'In der Stufe des Jahres. Der Leistungspreis fällt einmal im Jahr auf die Jahresspitze an.');
      row('Spitze ohne Akku (Monat)', psKw(m.uncappedPeakW));
    }
    rows.push('<tr><td colspan="2"><strong>Jahr</strong></td></tr>');
  }
  row('Spitze im Jahr (15 min)', psKw(b.peakW));
  row('Netzbezug im Jahr', `${psNum(b.energyKwh)} kWh${b.running ? ' (bisher)' : ''}`);
  row('Benutzungsdauer', b.running ? `${psNum(b.usageHours)} h bisher · ${psNum(b.usageHoursProjected)} h hochgerechnet` : `${psNum(b.usageHours)} h`, 'Jahresarbeit ÷ Jahresspitze.');
  if (!monthModel) row('Stufe', tier);
  row('Leistungsentgelt', psEur(b.demandChargeEur));
  row(b.running ? 'Arbeitsentgelt bisher' : 'Arbeitsentgelt', psEur(b.energyChargeEur));
  row(b.running ? 'Netzentgelt bisher' : 'Netzentgelt', psEur(b.totalEur));
  row('Netzentgelt effektiv', Number.isFinite(Number(b.effectiveCtPerKwh)) && b.effectiveCtPerKwh !== null ? `${psNum(b.effectiveCtPerKwh, 2)} ct/kWh` : '–', 'Arbeitspreis + Leistungspreis ÷ Benutzungsdauer.');
  row('Spitze ohne Akku-Beitrag', psKw(b.uncappedPeakW), 'Höchste Viertelstunde aus Bezug + Akku-Entladung.');
  row('Vermieden gegenüber ungekappter Spitze', psEur(b.avoidedEur), 'Gleiche Arbeit, Spitze ohne Akku-Beitrag (Stufe neu gerechnet). Obergrenze: entladen hätte der Akku auch ohne Peak Shaving.');
  const note = data.tariffComplete ? '' : '<p class="card-sub">Für € fehlen die Netzentgelt-Preise: Einstellungen → Peak Shaving (Preisblatt des Netzbetreibers).</p>';
  return `<table class="history-summary-table"><tbody>${rows.join('')}</tbody></table>${note}`
    + '<p class="card-sub">Aus DVhubs Viertelstunden-Werten; maßgeblich für die Rechnung ist der Zähler des Netzbetreibers.</p>';
}

async function loadPeakBillingCard() {
  const card = byId('historyPeakBillingCard');
  if (!card) return;
  const view = byId('historyView')?.value || 'day';
  const generation = ++peakBillingGeneration;
  if (view !== 'month' && view !== 'year') { card.hidden = true; return; }
  const date = byId('historyDate')?.value || currentDateValue();
  try {
    const r = await apiFetch(`/api/history/peak-billing?view=${encodeURIComponent(view)}&date=${encodeURIComponent(date)}`);
    const data = r.ok ? await r.json() : null;
    if (generation !== peakBillingGeneration) return;
    if (!data?.ok || !data.enabled) { card.hidden = true; return; }
    card.hidden = false;
    const body = byId('historyPeakBillingBody');
    if (body) body.innerHTML = peakBillingHtml(data);
  } catch (_) {
    if (generation === peakBillingGeneration) card.hidden = true;
  }
}

// Netz → Akku → Haus im gewählten Zeitraum (Christin 05.12.2026). Die Summe rechnet der Server über das ganze
// Protokoll (?from=&to=, Codex 7b7de795 P2). Beginnt der Zeitraum vor dem ersten aufgezeichneten Tag →
// sinceDate für „seit …“. Ohne Tage im Zeitraum: null (Zeile ausblenden).
// Das Protokoll misst am Akku (vor Wandlungsverlusten), „davon aus Akku“ ist anteilige Hauslast: als
// Unterzeile höchstens so viel wie die Oberzeile (Codex 7b7de795 P2).
function gridShareHomeInRange(range, rangeSum, parentKwh = null) {
  const start = range?.startDate;
  if (!start || !rangeSum || !(Number(rangeSum.days) > 0) || !hasFiniteNumber(rangeSum.batteryToHomeFromGridKwh)) return null;
  let kwh = Number(rangeSum.batteryToHomeFromGridKwh);
  if (hasFiniteNumber(parentKwh)) kwh = Math.min(kwh, Math.max(0, Number(parentKwh)));
  const firstDate = typeof rangeSum.firstDate === 'string' ? rangeSum.firstDate : null;
  return { kwh: round2(kwh), sinceDate: firstDate && start < firstDate ? firstDate : null };
}

function renderConsBatteryGrid(result) {
  setHidden('historyKpiConsBatteryGridRow', !result);
  if (!result) return;
  setText('historyKpiConsBatteryGrid', fmtKwh(result.kwh));
  const since = result.sinceDate ? ` (seit ${result.sinceDate.slice(8, 10)}.${result.sinceDate.slice(5, 7)}.${result.sinceDate.slice(0, 4)})` : '';
  setText('historyKpiConsBatteryGridLabel', `davon Netzstrom${since}`);
}

async function loadGridShareCard() {
  const card = byId('historyGridShareCard');
  if (!card) return;
  const generation = ++gridShareGeneration;
  const date = byId('historyDate')?.value || currentDateValue();
  try {
    const range = historyState.lastSummary?.range;
    const rangeQs = range?.startDate && range?.endDateExclusive
      ? `&from=${encodeURIComponent(range.startDate)}&to=${encodeURIComponent(range.endDateExclusive)}` : '';
    const r = await apiFetch(`/api/battery/grid-share?limit=400${rangeQs}`);
    const data = r.ok ? await r.json() : null;
    if (generation !== gridShareGeneration) return;
    const protocol = Array.isArray(data?.protocol) ? data.protocol : [];
    const kpis = historyState.lastSummary?.kpis;
    const parentKwh = hasFiniteNumber(kpis?.batteryShareKwh) ? Number(kpis.batteryShareKwh) + Number(kpis?.secondBatteryShareKwh || 0) : null;
    renderConsBatteryGrid(data?.ok ? gridShareHomeInRange(range, data.range, parentKwh) : null);
    if (!data?.ok || !(data.gridChargeEnabled || Number(data.gridKwh) > 0 || protocol.length)) {
      card.hidden = true;
      return;
    }
    card.hidden = false;
    applyGridShareDetailsDefault(byId('historyView')?.value || 'day');
    const sub = byId('historyGridShareSub');
    if (sub) {
      sub.textContent = `Jetzt ${fmtGs(data.gridKwh)} kWh Netzstrom im Akku`
        + (data.sharePct == null ? '' : ` (${fmtGs(data.sharePct, 1)} %)`)
        + (data.locked ? ' — Akku-Einspeisung gesperrt' : ' — Akku-Einspeisung frei')
        + ` · Schwelle ${fmtGs(data.thresholdKwh, 1)} kWh`
        + (data.capacityMissing ? ' · Akkukapazität fehlt: Entladen wird nicht abgebucht, die Sperre bleibt, bis sie unter Einstellungen → Meine Anlage eingetragen ist' : '');
    }
    // Nur Tage im gewählten Zeitraum (Christin 06.12.: im Dezember standen November und Dezember in der Tabelle).
    const view = byId('historyView')?.value || 'day';
    const inRange = range?.startDate && range?.endDateExclusive
      ? (d) => typeof d === 'string' && d >= range.startDate && d < range.endDateExclusive
      : () => true;
    const closedDays = Array.isArray(data.range?.dayRows)
      ? data.range.dayRows
      : protocol.filter((e) => e.event === 'day' && inRange(e.date));
    const days = closedDays.slice().reverse();
    const t = data.today || {};
    const todayInRange = inRange(t.date) && !closedDays.some((d) => d.date === t.date);
    const row = (d) => `<tr><td>${escapeHtml(d.date || '')}</td><td>${fmtGs(d.gridToBatteryKwh)}</td><td>${fmtGs(d.batteryToHomeFromGridKwh)}</td>`
      + `<td>${fmtGs(d.batteryToGridFromGridKwh)}</td><td>${fmtGs(d.lossFromGridKwh)}</td><td>${fmtGs(d.endGridKwh ?? d.gridKwh)}</td><td>${Number(d.lockedMinutes) || 0}</td><td>${Number(d.uncertainMinutes) || 0}</td></tr>`;
    const todayRow = row({ ...t, endGridKwh: data.gridKwh, date: `${t.date || ''} (läuft)` });
    const body = byId('historyGridShareBody');
    if (body) {
      body.innerHTML = '<table class="history-summary-table"><thead><tr><th>Tag</th><th>Netz→Akku kWh</th><th>Akku→Haus aus Netzstrom kWh</th>'
        + '<th>Akku→Netz aus Netzstrom kWh</th><th>Verlust kWh</th><th>Netzstrom Tagesende kWh</th><th>Sperre min</th><th title="Akkuwerte unsicher (Lesefehler, veraltet, eingefroren): in dieser Zeit wurde nichts abgebucht">Unsicher min</th></tr></thead>'
        + `<tbody>${todayInRange ? todayRow : ''}${days.map(row).join('')}</tbody></table>`
        + (days.length || todayInRange ? '' : '<p class="card-sub">Im gewählten Zeitraum gibt es keine Protokolltage.</p>')
        + '<p class="card-sub">Netz→Akku erhöht den Netzstrom-Anteil. Entladen ins Haus senkt ihn 1:1 (Netzstrom zuerst ins Haus); '
        + 'Einspeisung aus dem Akku nimmt zuerst den PV-Anteil und zählt erst als Netzstrom, wenn kein PV mehr im Akku ist. '
        + 'Mehr Netzstrom als der Akku-Inhalt über der Entlade-Grenze ist Verlust. '
        + 'Es zählt jede Netzladung, gleich wer sie auslöst — wenn innerhalb von 30 s im Mittel mindestens 150 W und mindestens 10 s lang 150 W oder mehr fließen (Regelpendeln und kurze Regelvorgänge nicht). '
        + 'Solange mehr als die Schwelle im Akku ist, speist der Akku nicht ins Netz ein; PV-Einspeisung bleibt. „Akku→Netz aus Netzstrom“ soll 0 sein '
        + '(Rest: Regelpuffer des Standard-Sollwerts, wenn kein PV mehr im Akku ist).</p>';
    }
    if (view === 'day') {
      await renderGridShareChart(date, generation);
    } else {
      const series = closedDays.slice();
      if (todayInRange) series.push({ ...t, endGridKwh: data.gridKwh });
      renderGridSharePeriodChart(series, view);
    }
  } catch (_) {
    if (generation === gridShareGeneration) { card.hidden = true; renderConsBatteryGrid(null); }
  }
}
// Monat/Jahr/Alle (06.12.): Tages- bzw. Monatswerte aus dem Protokoll statt des Tagesverlaufs eines einzelnen Tags.
function gridSharePeriodBuckets(dayRows, view) {
  const byMonth = view === 'year' || view === 'all';
  const buckets = new Map();
  for (const d of dayRows) {
    if (typeof d?.date !== 'string') continue;
    const key = byMonth ? d.date.slice(0, 7) : d.date;
    const b = buckets.get(key) || { key, gridToBatteryKwh: 0, batteryToHomeFromGridKwh: 0, batteryToGridFromGridKwh: 0, endGridKwh: null };
    b.gridToBatteryKwh += Number(d.gridToBatteryKwh) || 0;
    b.batteryToHomeFromGridKwh += Number(d.batteryToHomeFromGridKwh) || 0;
    b.batteryToGridFromGridKwh += Number(d.batteryToGridFromGridKwh) || 0;
    const end = Number(d.endGridKwh ?? d.gridKwh);
    if (Number.isFinite(end)) b.endGridKwh = end; // Tage aufsteigend: der letzte Tag des Monats gewinnt
    buckets.set(key, b);
  }
  const rnd = (v) => (v == null ? null : Math.round(v * 1000) / 1000);
  return [...buckets.values()].sort((a, b) => (a.key < b.key ? -1 : 1)).map((b) => ({
    label: byMonth ? `${b.key.slice(5, 7)}.${b.key.slice(0, 4)}` : `${b.key.slice(8, 10)}.${b.key.slice(5, 7)}.`,
    gridToBatteryKwh: rnd(b.gridToBatteryKwh),
    batteryToHomeFromGridKwh: rnd(b.batteryToHomeFromGridKwh),
    batteryToGridFromGridKwh: rnd(b.batteryToGridFromGridKwh),
    endGridKwh: rnd(b.endGridKwh)
  }));
}
function renderGridSharePeriodChart(dayRows, view) {
  const mount = byId('historyGridShareChart');
  if (!mount || typeof Chart !== 'function') return;
  if (historyChartInstances.historyGridShareChart) {
    historyChartInstances.historyGridShareChart.destroy();
    delete historyChartInstances.historyGridShareChart;
  }
  const buckets = gridSharePeriodBuckets(dayRows, view);
  if (!buckets.length) {
    mount.innerHTML = '<p class="card-sub">Für diesen Zeitraum gibt es noch keine Protokolltage.</p>';
    return;
  }
  mount.innerHTML = '<div class="history-chart-mount-container"><canvas id="historyGridShareChartCanvas"></canvas></div>';
  mount.firstElementChild.style.height = '260px';
  const canvas = document.getElementById('historyGridShareChartCanvas');
  if (!canvas) return;
  // Gleiche Gruppierung wie gridSharePeriodBuckets: nur Jahr/Alle fassen Monate zusammen (Codex 1fd65d41 P3).
  const endLabel = (view === 'year' || view === 'all') ? 'Netzstrom Monatsende (kWh)' : 'Netzstrom Tagesende (kWh)';
  historyChartInstances.historyGridShareChart = new Chart(canvas, {
    data: {
      labels: buckets.map((b) => b.label),
      datasets: [
        { type: 'bar', label: 'Netz→Akku (kWh)', data: buckets.map((b) => b.gridToBatteryKwh), backgroundColor: '#ff6b6b', borderRadius: 3 },
        { type: 'bar', label: 'Akku→Haus aus Netzstrom (kWh)', data: buckets.map((b) => b.batteryToHomeFromGridKwh), backgroundColor: '#67a5ff', borderRadius: 3 },
        { type: 'bar', label: 'Akku→Netz aus Netzstrom (kWh)', data: buckets.map((b) => b.batteryToGridFromGridKwh), backgroundColor: '#d946ef', borderRadius: 3 },
        { type: 'line', label: endLabel, data: buckets.map((b) => b.endGridKwh), borderColor: '#f5c451', backgroundColor: '#f5c451', pointRadius: 2, borderWidth: 2 }
      ]
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      interaction: { mode: 'index', intersect: false },
      plugins: { legend: { display: true, position: 'bottom', labels: { color: '#9ca3af', font: { size: 10 }, usePointStyle: true, boxWidth: 10, boxHeight: 10 } } },
      scales: {
        x: { ticks: { color: '#9ca3af', font: { size: 9 }, maxRotation: 0, autoSkip: true }, grid: { color: '#e5e7eb20' } },
        y: { beginAtZero: true, title: { display: true, text: 'kWh', color: '#9ca3af', font: { size: 10 } }, ticks: { color: '#9ca3af', font: { size: 9 } }, grid: { color: '#e5e7eb20' } }
      }
    }
  });
}
async function renderGridShareChart(date, generation) {
  const mount = byId('historyGridShareChart');
  if (!mount || typeof Chart !== 'function') return;
  const start = new Date(`${date}T00:00:00`);
  if (Number.isNaN(start.getTime())) return;
  const end = new Date(start.getTime());
  end.setDate(end.getDate() + 1);
  const qs = `keys=${GRID_SHARE_KEYS.join(',')}&start=${encodeURIComponent(start.toISOString())}&end=${encodeURIComponent(end.toISOString())}&maxResolution=300`;
  const r = await apiFetch(`/api/telemetry/series?${qs}`);
  const payload = r.ok ? await r.json() : null;
  if (generation !== gridShareGeneration) return;
  const rows = Array.isArray(payload?.data) ? payload.data : [];
  if (historyChartInstances.historyGridShareChart) {
    historyChartInstances.historyGridShareChart.destroy();
    delete historyChartInstances.historyGridShareChart;
  }
  if (!rows.some((x) => x.key === 'battery_grid_share_wh')) {
    mount.innerHTML = '<p class="card-sub">Für diesen Tag gibt es noch keinen Verlauf des Zählers.</p>';
    return;
  }
  const byTs = new Map();
  for (const x of rows) {
    const ts = String(x.ts);
    if (!byTs.has(ts)) byTs.set(ts, {});
    byTs.get(ts)[x.key] = Number(x.value);
  }
  const tsList = [...byTs.keys()].sort();
  const labels = tsList.map((ts) => new Date(ts).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' }));
  const pick = (key, scale) => tsList.map((ts) => {
    const v = byTs.get(ts)[key];
    return Number.isFinite(v) ? Math.round((v / scale) * 1000) / 1000 : null;
  });
  mount.innerHTML = '<div class="history-chart-mount-container"><canvas id="historyGridShareChartCanvas"></canvas></div>';
  mount.firstElementChild.style.height = '260px';
  const canvas = document.getElementById('historyGridShareChartCanvas');
  if (!canvas) return;
  historyChartInstances.historyGridShareChart = new Chart(canvas, {
    type: 'line',
    data: {
      labels,
      datasets: [
        { label: 'Netzstrom im Akku (kWh)', data: pick('battery_grid_share_wh', 1000), yAxisID: 'yKwh', borderColor: '#f5c451', backgroundColor: '#f5c45133', fill: true, pointRadius: 0, borderWidth: 2 },
        { label: 'Netz→Akku (kW)', data: pick('grid_to_battery_w', 1000), yAxisID: 'yKw', borderColor: '#ff6b6b', pointRadius: 0, borderWidth: 1.5 },
        { label: 'Akku→Haus aus Netzstrom (kW)', data: pick('battery_grid_share_to_home_w', 1000), yAxisID: 'yKw', borderColor: '#67a5ff', pointRadius: 0, borderWidth: 1.5 },
        { label: 'Akku→Netz aus Netzstrom (kW)', data: pick('battery_grid_share_to_grid_w', 1000), yAxisID: 'yKw', borderColor: '#d946ef', pointRadius: 0, borderWidth: 1.5 }
      ]
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      interaction: { mode: 'index', intersect: false },
      plugins: { legend: { display: true, position: 'bottom', labels: { color: '#9ca3af', font: { size: 10 }, usePointStyle: true, boxWidth: 10, boxHeight: 10 } } },
      scales: {
        x: { ticks: { color: '#9ca3af', font: { size: 9 }, maxRotation: 0, autoSkip: true, maxTicksLimit: 13 }, grid: { color: '#e5e7eb20' } },
        yKwh: { position: 'left', beginAtZero: true, title: { display: true, text: 'kWh', color: '#9ca3af', font: { size: 10 } }, ticks: { color: '#9ca3af', font: { size: 9 } }, grid: { color: '#e5e7eb20' } },
        yKw: { position: 'right', beginAtZero: true, title: { display: true, text: 'kW', color: '#9ca3af', font: { size: 10 } }, ticks: { color: '#9ca3af', font: { size: 9 } }, grid: { display: false } }
      }
    }
  });
}

async function loadEegLifetimeExtension() {
  const row = byId('historyKpiEegLifetimeRow');
  const valueEl = byId('historyKpiEegLifetime');
  if (!row || !valueEl) return;
  try {
    const r = await apiFetch('/api/eeg/extension');
    if (!r.ok) return;
    const data = await r.json();
    if (!data?.ok || data.applicable !== true) {
      // Not applicable (no commissioning date / legacy hour-rule plant) —
      // keep the row hidden; the per-view counter still covers hour rules.
      return;
    }
    const months = Number(data.extension?.accruedMonths) || 0;
    const vlvs = Number(data.vollastViertelstunden) || 0;
    const slots = Number(data.negQuarterSlots) || 0;
    valueEl.textContent = `${months.toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 })} Mon. (${vlvs.toLocaleString('de-DE')} VLVS)`;
    const coverageFrom = data.coverage?.firstPriceTs ? new Date(data.coverage.firstPriceTs) : null;
    const commissioned = data.commissionedAt ? new Date(`${String(data.commissionedAt).slice(0, 10)}T00:00:00`) : null;
    const coverageGap = coverageFrom && commissioned && (coverageFrom.getTime() - commissioned.getTime()) > 7 * 86400000;
    row.title = `§51a Abs. 2 EEG — seit Inbetriebnahme ${data.commissionedAt ? String(data.commissionedAt).slice(0, 10) : '—'}: `
      + `${slots.toLocaleString('de-DE')} Negativpreis-Viertelstunden × 0,5 (aufgerundet) = ${vlvs.toLocaleString('de-DE')} Vollastviertelstunden. `
      + `Gesetzliche Verlängerung: ${Number(data.extension?.legalMonths) || 0} Monat(e) (bis Monatsende), angesammelt ${months.toLocaleString('de-DE', { maximumFractionDigits: 2 })} Monate via §51a-Monatstabelle.`
      + (coverageGap ? ` Hinweis: lokale Preis-Historie erst ab ${coverageFrom.toLocaleDateString('de-DE')} — ggf. "Preise nachladen".` : '');
    row.hidden = false;
  } catch (_) {
    // endpoint unavailable → row stays hidden
  }
}

function initHistoryPage() {
  const date = byId('historyDate');
  if (date && !date.value) date.value = currentDateValue();
  renderBackfillButtonState();
  bindHistoryControls();
  initHistoryViewGating();
  loadEegLifetimeExtension();
  // Marktwert toggle on Vermiedene Kosten card
  const marketToggle = byId('historyMarketToggle');
  if (marketToggle) {
    let marketMode = false;
    marketToggle.addEventListener('click', function() {
      marketMode = !marketMode;
      const defPanel = byId('historyAvoidedDefault');
      const mktPanel = byId('historyAvoidedMarket');
      const label = byId('historyAvoidedLabel');
      if (defPanel) defPanel.hidden = marketMode;
      if (mktPanel) mktPanel.hidden = !marketMode;
      if (label) label.textContent = marketMode ? 'Vermiedene Kosten (Marktwert)' : 'Vermiedene Kosten';
      marketToggle.textContent = marketMode ? 'Bezugspreis' : 'Marktwert';
      marketToggle.style.opacity = marketMode ? '1' : '0.6';
      // Update Vermiedene Kosten + Gesamtbilanz / Gesamteinnahmen
      const c = window._historyKpiCache;
      if (c) {
        const avoidedVal = marketMode ? round2(c.avoided - c.oppCost) : c.avoided;
        const savedMoney = round2(avoidedVal - c.pvCost - c.batCost);
        const adjustedGross = round2(c.net + savedMoney);
        setText('historyKpiAvoided', fmtEur(avoidedVal));
        setText('historyKpiBilanzAvoided', fmtEur(avoidedVal));
        setText('historyKpiBilanzAvoidedB', fmtEur(avoidedVal));
        // Big-number depends on the active Bilanz-Toggle-Modus.
        const bilanzToggleEl = byId('historyBilanzToggle');
        const incomeMode = bilanzToggleEl && bilanzToggleEl.dataset.mode === 'income';
        const adjustedIncome = round2(c.exportRevenueEur + avoidedVal + (c.marketRevenueAvailable ? c.marketRevenueEur : 0));
        const displayed = incomeMode ? adjustedIncome : adjustedGross;
        setText('historyKpiGrossReturn', fmtEur(displayed));
        // Update Karten-Akzent
        const bilanzCard = byId('historyKpiBilanzCard');
        if (bilanzCard) {
          const pos = displayed >= 0;
          bilanzCard.dataset.accent = pos ? 'green' : 'orange';
          const bv = byId('historyKpiGrossReturn');
          if (bv) bv.style.color = pos ? 'var(--flow-green)' : 'var(--flow-orange)';
          const bk = bilanzCard.querySelector('.calc-kicker');
          if (bk) bk.style.color = pos ? 'var(--flow-green)' : 'var(--flow-orange)';
        }
      }
    });
  }

  // Bilanz/Einnahmen toggle on Gesamtbilanz card.
  // Switches between "Gesamtbilanz" (Einnahmen − Kosten) and "Gesamteinnahmen"
  // (nur Brutto-Einnahmen: Energieeinnahmen + Vermiedene Kosten + optional
  // Marktwert-Erlös in Monat/Jahr/Alles-View).
  const bilanzToggle = byId('historyBilanzToggle');
  if (bilanzToggle) {
    bilanzToggle.dataset.mode = 'gross'; // 'gross' = Bilanz, 'income' = Gesamteinnahmen
    bilanzToggle.addEventListener('click', function() {
      const next = bilanzToggle.dataset.mode === 'income' ? 'gross' : 'income';
      bilanzToggle.dataset.mode = next;
      const defPanel = byId('historyBilanzDefault');
      const incPanel = byId('historyBilanzIncome');
      const label = byId('historyBilanzLabel');
      const isIncome = next === 'income';
      if (defPanel) defPanel.hidden = isIncome;
      if (incPanel) incPanel.hidden = !isIncome;
      if (label) label.textContent = isIncome ? 'Gesamteinnahmen' : 'Gesamtbilanz';
      bilanzToggle.textContent = isIncome ? 'Bilanz' : 'Einnahmen';
      bilanzToggle.style.opacity = isIncome ? '1' : '0.6';

      // Big-Number umschalten — berücksichtigt den aktuellen Vermiedene-Kosten-Toggle
      // (falls dort gerade auf Marktwert umgeschaltet ist, übernehmen wir den
      // gleichen avoided-Wert wie die Karte 4 ihn anzeigt).
      const c = window._historyKpiCache;
      if (!c) return;
      const marketToggleEl = byId('historyMarketToggle');
      const marketMode = marketToggleEl && marketToggleEl.textContent === 'Bezugspreis';
      const avoidedVal = marketMode ? round2(c.avoided - c.oppCost) : c.avoided;
      let displayed;
      if (isIncome) {
        displayed = round2(c.exportRevenueEur + avoidedVal + (c.marketRevenueAvailable ? c.marketRevenueEur : 0));
      } else {
        const savedMoney = round2(avoidedVal - c.pvCost - c.batCost);
        displayed = round2(c.net + savedMoney);
      }
      setText('historyKpiGrossReturn', fmtEur(displayed));

      const bilanzCard = byId('historyKpiBilanzCard');
      if (bilanzCard) {
        const pos = displayed >= 0;
        bilanzCard.dataset.accent = pos ? 'green' : 'orange';
        const bv = byId('historyKpiGrossReturn');
        if (bv) bv.style.color = pos ? 'var(--flow-green)' : 'var(--flow-orange)';
        const bk = bilanzCard.querySelector('.calc-kicker');
        if (bk) bk.style.color = pos ? 'var(--flow-green)' : 'var(--flow-orange)';
      }
    });
  }
  loadHistorySummary().catch((error) => setBanner(`Historie konnte nicht initialisiert werden: ${error.message}`, 'error'));
}

const historyHelpers = {
  fmtCt,
  fmtEur,
  fmtKwh,
  dayFlowDatasets,          // Akku 2 (21.10.2026): Segmente der Tages-Flussbalken (testbar)
  energyFlowSankeyEdges,    // Akku 2 (21.10.2026): Kanten des Energiefluss-Sankeys (testbar)
  renderBackfillButtonState,
  renderRows,
  renderSummary,
  applyHistoryViewGating,   // Pro-Gating: 🔒-Markierung der Premium-Ansichten (testbar)
  tariffScatterDatasets,    // Dynamischer Tarif (23.11.2026): Streudiagramm (testbar)
  tariffMonthCostDatasets,
  loadTariffScatter,
  setScatterFetch,
  invalidateTariffScatter,
  tariffFitHtml,
  tariffValidFromText,
  renderTariffScatter,
  applyGridShareDetailsDefault, // Netzstrom im Akku: Protokoll auf/zu je Ansicht (testbar)
  gridSharePeriodBuckets, // Netzstrom im Akku: Monat/Jahr als Tages-/Monatswerte (testbar)
  gridShareHomeInRange,         // Netz → Akku → Haus im Zeitraum (testbar)
  renderConsBatteryGrid,
  historyState
};

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubHistoryPage = historyHelpers;
}

if (typeof window !== 'undefined' && typeof document !== 'undefined' && !window.__DVHUB_HISTORY_TEST__) {
  initHistoryPage();

  // Live-resize: Chart.js 4.x uses ResizeObserver internally, but a handful
  // of our 5 chart canvases live inside grid columns whose width changes
  // only when an @media breakpoint flips (e.g. .history-kpi-row-grid going
  // from 6 → 3 columns at 1280px). The ResizeObserver picks up the new
  // container width on the NEXT macrotask, but Chart.js's internal
  // _resizeFunction has a 16ms throttle that — in our config with
  // animation:false — sometimes misses the new dimensions until the next
  // explicit redraw. Force a .resize() on every chart 60ms after every
  // window resize event; debounced so dragging the window doesn't fire
  // hundreds of redraws.
  let resizeDebounce = null;
  window.addEventListener('resize', () => {
    clearTimeout(resizeDebounce);
    resizeDebounce = setTimeout(() => {
      for (const chart of Object.values(historyChartInstances)) {
        try { chart?.resize?.(); } catch (_) { /* dead chart, ignore */ }
      }
    }, 60);
  });
  // Also handle orientationchange (mobile rotation — separate event from
  // resize on iOS Safari).
  window.addEventListener('orientationchange', () => {
    setTimeout(() => {
      for (const chart of Object.values(historyChartInstances)) {
        try { chart?.resize?.(); } catch (_) { /* */ }
      }
    }, 200);
  });
}


// ── Datum in Teilen: Tag, Monat, Jahr einzeln (2026-10-07) ───────────────────
// Drei Auswahlfelder neben dem Kalender. Sie stellen das Datumsfeld und lösen
// dessen `change` aus — alles Weitere (Zusammenfassung, Diagramme) hängt daran.
function clampDayToMonth(year, month, day) {
  const last = new Date(Date.UTC(year, month, 0)).getUTCDate();   // month: 1–12
  return Math.min(Math.max(1, day), last);
}
function composeDateParts(year, month, day) {
  const d = clampDayToMonth(year, month, day);
  return `${String(year).padStart(4, '0')}-${String(month).padStart(2, '0')}-${String(d).padStart(2, '0')}`;
}

function initHistoryDateParts() {
  const date = document.getElementById('historyDate');
  const dayEl = document.getElementById('historyDay');
  const monthEl = document.getElementById('historyMonth');
  const yearEl = document.getElementById('historyYear');
  const view = document.getElementById('historyView');
  if (!date || !dayEl || !monthEl || !yearEl) return;
  // Nur im echten Browser: Testumgebungen stellen ein unvollständiges DOM.
  if (typeof document.createElement !== 'function' || typeof dayEl.replaceChildren !== 'function') return;
  const MONTHS = ['Januar', 'Februar', 'März', 'April', 'Mai', 'Juni', 'Juli', 'August', 'September', 'Oktober', 'November', 'Dezember'];
  const thisYear = new Date().getFullYear();
  const option = (value, label) => { const o = document.createElement('option'); o.value = String(value); o.textContent = label; return o; };
  monthEl.replaceChildren(...MONTHS.map((name, i) => option(i + 1, name)));

  let shown = '';
  function sync() {
    const value = date.value || '';
    const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
    // Je nach Ansicht zählen nicht alle Teile.
    const mode = view ? view.value : 'day';
    dayEl.disabled = mode === 'month' || mode === 'year' || mode === 'all';
    monthEl.disabled = mode === 'year' || mode === 'all';
    yearEl.disabled = mode === 'all';
    if (!m || value === shown) return;
    shown = value;
    const year = Number(m[1]), month = Number(m[2]), day = Number(m[3]);
    const first = Math.min(year, thisYear - 8);
    yearEl.replaceChildren(...Array.from({ length: Math.max(year, thisYear) - first + 1 }, (_, i) => option(first + i, String(first + i))));
    const last = clampDayToMonth(year, month, 31);
    dayEl.replaceChildren(...Array.from({ length: last }, (_, i) => option(i + 1, String(i + 1).padStart(2, '0') + '.')));
    yearEl.value = String(year); monthEl.value = String(month); dayEl.value = String(day);
  }
  function apply() {
    const next = composeDateParts(Number(yearEl.value), Number(monthEl.value), Number(dayEl.value));
    if (next === date.value) return;
    date.value = next;
    date.dispatchEvent(new Event('change', { bubbles: true }));
    sync();
  }
  for (const el of [dayEl, monthEl, yearEl]) el.addEventListener('change', apply);
  date.addEventListener('change', sync);
  if (view) view.addEventListener('change', sync);
  // Das Datumsfeld wird auch per Skript gesetzt (Laden, Pfeile) — ohne Ereignis.
  setInterval(sync, 400);
  sync();
}
if (typeof document !== 'undefined') {
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', initHistoryDateParts);
  else initHistoryDateParts();
}
