const common = typeof window !== 'undefined' ? window.DVhubCommon || {} : {};
const { apiFetch, escapeHtml, setStoredApiToken } = common;
// Aufrufe mit Tokenpflicht (common.js); in Tests ohne common.js wie apiFetch.
const tokenFetch = (...args) => (common.tokenFetch || apiFetch)(...args);
const tokenErrorText = (body) => (common.tokenErrorText ? common.tokenErrorText(body) : null);

let definition = null;
let currentRawConfig = {};
let currentDraftConfig = {};
let currentEffectiveConfig = {};
let currentMeta = null;
let currentHistoryImportStatus = null;
let currentHistoryImportResult = null;
let historyImportBusy = false;
let historyImportFormState = {
  start: '',
  end: ''
};
let pricingPeriodsDraft = [];
let pricingPeriodsValidation = [];
let pvPlantsValidation = [];
let pvPlantApplyMessages = [];
let pendingCommissioningJump = false;
// M34: PV-Anlagen der neuen Speicherform (userEnergyPricing.pvPlantSet, services/pv-plants.js).
// pvPlantState.list ist die Liste, die gerade bearbeitet wird: die alte pvPlants-Liste ('legacy') oder die
// festen Anlagen in pvPlantSet ('set'). Der Marktwert-Modus hat keinen eigenen Entwurf mehr: es gibt ihn
// nur noch als Feld in „Strompreise → Marktprämie“ (vorher doppelt, der Editor überschrieb das Feld).
let pvPlantState = { rawPvPlants: [], set: undefined, locked: false, lockReason: null, listTarget: 'legacy', list: [], linkedDate: '', linkIsNew: false, sizeAnswer: null, sizeMissing: false, dirty: false };
let batteryStagesDraft = [];
let batteryStagesValidation = [];
let forecastStringsValidation = [];
// MiSpeL-Rumpfjahre (2026-10-18): Änderungen an der Anlage, die das Jahr teilen.
let mispelChangesDraft = [];
let mispelChangesValidation = [];
let settingsShellState = createSettingsShellState();
let settingsDiscoveryStates = {};
let forecastStringsDraft = [];

// Beschriftungen kommen aus config-model.js (definition.fields) — eine Quelle
// für Auto-Form und die handgebauten Editoren hier. Der Fallback greift nur,
// solange die Definition noch nicht geladen ist (und in den vm-Unit-Tests).
function findFieldDefinition(path) {
  return (definition?.fields || []).find((field) => field.path === path) || null;
}

function fieldLabel(path, fallback = path) {
  return findFieldDefinition(path)?.label || fallback;
}

function fieldOptionLabel(path, value, fallback = String(value)) {
  const option = (findFieldDefinition(path)?.options || []).find((entry) => entry.value === value);
  return option?.label || fallback;
}

function fieldLabelHtml(path, fallback) {
  return escapeHtml(fieldLabel(path, fallback));
}

function fieldOptionLabelHtml(path, value, fallback) {
  return escapeHtml(fieldOptionLabel(path, value, fallback));
}



function createConfigRow(label, inputEl, opts) {
  const row = document.createElement('div');
  row.className = 'config-row';
  const labelSpan = document.createElement('span');
  labelSpan.className = 'config-row-label';
  labelSpan.textContent = label;
  if (opts?.required) {
    const req = document.createElement('span');
    req.className = 'config-required';
    req.textContent = '*';
    labelSpan.appendChild(req);
  }
  if (opts?.help) {
    const tip = document.createElement('span');
    tip.className = 'config-help-icon';
    tip.textContent = '\u24D8';
    tip.dataset.tooltip = opts.help;
    labelSpan.appendChild(tip);
  }
  row.appendChild(labelSpan);
  if (typeof inputEl === 'string') {
    const val = document.createElement('strong');
    val.className = 'config-row-value';
    val.textContent = inputEl;
    row.appendChild(val);
  } else {
    row.appendChild(inputEl);
  }
  return row;
}

function createConfigInput(field, value, inherited) {
  let input;
  if (field.type === 'boolean') {
    input = document.createElement('input');
    input.type = 'checkbox';
    input.className = 'config-checkbox';
    input.checked = Boolean(value);
  } else if (field.type === 'select') {
    input = document.createElement('select');
    input.className = 'config-select';
    for (const opt of field.options || []) {
      const option = document.createElement('option');
      option.value = String(opt.value);
      option.textContent = opt.label;
      input.appendChild(option);
    }
    // Fallback auf field.default, wenn kein Wert gesetzt ist. Ohne das würde
    // String(undefined)="undefined" den selectedIndex auf -1 setzen → leeres
    // Select (EPEX-Preisquelle/Strahlungsquelle zeigten nichts). Ohne default
    // gar nicht setzen → Browser wählt die erste Option statt „nichts".
    const hasValue = value !== null && value !== undefined && value !== '';
    const effectiveSelectValue = hasValue ? value
      : (field.showEffective && inherited !== undefined && inherited !== null ? inherited : fieldDefaultValue(field));
    if (effectiveSelectValue !== undefined) input.value = String(effectiveSelectValue);
  } else if (field.type === 'dynamicSelect') {
    input = document.createElement('select');
    input.className = 'config-select';
    const placeholder = document.createElement('option');
    placeholder.value = String(value || '');
    placeholder.textContent = value ? String(value) : 'Laden...';
    input.appendChild(placeholder);
    if (field.dynamicOptionsUrl) {
      apiFetch(field.dynamicOptionsUrl).then(r => r.json()).then(data => {
        // Zwei Antwortformen: { zones: [{zone}] } (Preiszonen) und
        // { options: [{value, label}] } (z. B. LUOX-Verträge, T-0417).
        if (Array.isArray(data?.options)) {
          input.innerHTML = '';
          const current = value == null ? '' : String(value);
          const list = data.options.slice();
          // Gespeicherten Wert nie still verlieren (Liste nicht ladbar/Vertrag weg).
          if (current && !list.some((o) => String(o.value) === current)) list.push({ value: current, label: `${current} (gespeichert)` });
          for (const o of list) {
            const opt = document.createElement('option');
            opt.value = String(o.value);
            opt.textContent = String(o.label ?? o.value);
            input.appendChild(opt);
          }
          input.value = current;
          if (data.ok === false && data.error) input.title = String(data.error);
          return;
        }
        input.innerHTML = '';
        for (const z of (data?.zones || [])) {
          const opt = document.createElement('option');
          opt.value = z.zone;
          opt.textContent = z.zone;
          input.appendChild(opt);
        }
        input.value = String(value || 'DE-LU');
      }).catch(() => { placeholder.textContent = value || 'Fehler'; });
    }
  } else {
    input = document.createElement('input');
    input.type = field.type === 'number' ? 'number' : (field.type === 'time' ? 'time' : (field.type === 'date' ? 'date' : 'text'));
    input.className = 'config-input';
    if (field.min !== undefined) input.min = field.min;
    if (field.max !== undefined) input.max = field.max;
    if (field.step !== undefined) input.step = field.step;
    // stringList: eine Liste von Adressen/Namen wird als kommagetrennter Text
    // bedient. Der generische Renderer kennt sonst nur Skalare, und `array`
    // ist bewusst ausgenommen (die zwei vorhandenen Array-Felder haben eigene
    // Editoren). Ohne diesen Zweig stünde in einem Listenfeld "1.2.3.4,5.6.7.8"
    // als JavaScript-Array-Text — oder gar nichts.
    input.value = field.type === 'stringList'
      ? (Array.isArray(value) ? value.join(', ') : (value == null ? '' : String(value)))
      : (value === null || value === undefined ? '' : String(value));
    if ((input.value === '') && inherited !== null && inherited !== undefined && inherited !== '') {
      if (field.empty === 'delete') {
        input.placeholder = `Vererbt: ${inherited}`;
      } else {
        input.placeholder = String(inherited);
      }
    } else if (input.value === '') {
      // T-DEFAULT-PLACEHOLDER (Christin 2026-07-20): leeres Feld ohne Vererbung
      // → den WIRKSAMEN Default als Platzhalter zeigen („Standard: X"), damit
      // aktive Defaults nicht unsichtbar sind (16000-Muster). Quelle:
      // field.default (Feld-Definition), sonst definition.defaults (kanonisches
      // Default-Objekt aus config-model). Reine Anzeige — der D-05
      // empty:'blank'-Contract (leer bleibt gültig/gespeichert) ist unberührt.
      const def = field.default !== undefined
        ? field.default
        : getPath(definition && definition.defaults, field.path);
      if (def !== undefined && def !== null && def !== '') {
        input.placeholder = `Standard: ${def}`;
      }
    }
    // Width is governed by CSS (.settings-aurora .config-input) — keeps the look uniform.
  }
  input.id = fieldId(field.path);
  input.dataset.path = field.path;
  input.dataset.type = field.type;
  // Was das Feld beim Zeichnen zeigt — für „nicht angefasst“ beim Speichern.
  input.dataset.initialValue = JSON.stringify(parseInputElement(field, input) ?? null);
  if (field.readOnly) {
    input.readOnly = true;
    input.disabled = true;
    input.title = field.help || 'Dieses Feld wird automatisch uebernommen';
  }
  if (field.type === 'number' && Array.isArray(field.presets) && field.presets.length && !field.readOnly) {
    return withNumberPresets(field, input);
  }
  return input;
}

// Zahlenfeld mit Vorgaben (field.presets, z. B. EOS-Generationen „200
// (Standard)“ / „100 (schwache Hardware …)“, 05.11.2026): eine Auswahl davor,
// das Zahlenfeld erscheint nur bei „Eigener Wert …“. Gespeichert wird weiter
// über das Zahlenfeld (id, data-path) — die Auswahl schreibt nur hinein. Die
// Standard-Vorgabe leert das Feld: dann gilt der Standard, nichts wird
// gespeichert. Die Auswahl trägt data-path, damit ihre Änderung über den
// Container-Listener als Feldänderung zählt; ihr eigener Listener läuft davor.
const PRESET_CUSTOM = 'custom';
function presetChoiceFor(field, rawValue) {
  const presets = field.presets || [];
  const standard = presets.find((p) => p.standard) || null;
  const text = String(rawValue ?? '').trim();
  if (!text || Number(text) === 0) return standard ? String(standard.value) : PRESET_CUSTOM;
  const hit = presets.find((p) => Number(p.value) === Number(text));
  return hit ? String(hit.value) : PRESET_CUSTOM;
}
function withNumberPresets(field, input) {
  const wrap = document.createElement('span');
  wrap.className = 'config-preset';
  const select = document.createElement('select');
  select.className = 'config-select';
  select.dataset.path = field.path;
  select.dataset.presetFor = field.path;
  for (const p of field.presets) {
    const option = document.createElement('option');
    option.value = String(p.value);
    option.textContent = p.label;
    select.appendChild(option);
  }
  const custom = document.createElement('option');
  custom.value = PRESET_CUSTOM;
  custom.textContent = field.presetCustomLabel || 'Eigener Wert …';
  select.appendChild(custom);
  select.value = presetChoiceFor(field, input.value);
  input.hidden = select.value !== PRESET_CUSTOM;
  select.addEventListener('change', () => {
    const choice = select.value;
    if (choice === PRESET_CUSTOM) {
      input.hidden = false;
      if (!String(input.value || '').trim()) {
        const standard = field.presets.find((p) => p.standard);
        if (standard) input.value = String(standard.value);
      }
      return;
    }
    const preset = field.presets.find((p) => String(p.value) === choice);
    input.value = preset && !preset.standard ? String(preset.value) : '';
    input.hidden = true;
  });
  wrap.appendChild(select);
  wrap.appendChild(input);
  return wrap;
}

function clone(value) {
  return value == null ? value : JSON.parse(JSON.stringify(value));
}

let _settingsToastTimer = null;
function showSettingsToast(msg) {
  if (typeof document === 'undefined') return;
  const t = document.getElementById('settingsAuroraToast');
  if (!t) return;
  t.textContent = String(msg || '');
  t.classList.add('show');
  if (_settingsToastTimer) clearTimeout(_settingsToastTimer);
  _settingsToastTimer = setTimeout(() => t.classList.remove('show'), 2400);
}

// Sets a status class on an element (replaces inline el.style.color = 'var(--ok|err|warn)').
// Status values: 'ok', 'err', 'warn', or '' to clear.
function setStatusClass(el, status) {
  if (!el) return;
  el.classList.remove('sa-text-ok', 'sa-text-err', 'sa-text-warn');
  if (status === 'ok') el.classList.add('sa-text-ok');
  else if (status === 'err') el.classList.add('sa-text-err');
  else if (status === 'warn') el.classList.add('sa-text-warn');
}

function getSettingsSectionFields(definitionLike, sectionId) {
  return (definitionLike?.fields || []).filter((field) => field.section === sectionId);
}

function countSettingsGroups(fields) {
  return new Set(fields.map((field) => field.group || 'main')).size;
}

function getDestinationMeta(definitionLike, destinationId) {
  return (definitionLike?.destinations || []).find((destination) => destination.id === destinationId) || null;
}

function buildSectionDestination(section, fields) {
  return {
    id: section.id,
    kind: 'section',
    label: section.label,
    description: section.description || '',
    intro: section.description || '',
    fieldCount: fields.length,
    groupCount: countSettingsGroups(fields),
    sectionCount: 1,
    sectionIds: [section.id],
    sections: [section]
  };
}

function buildSettingsDestinations(definitionLike) {
  const sectionsWithFields = (definitionLike?.sections || [])
    .map((section) => {
      const fields = getSettingsSectionFields(definitionLike, section.id);
      if (!fields.length) return null;
      return { ...section, fields, fieldCount: fields.length, groupCount: countSettingsGroups(fields) };
    })
    .filter(Boolean);

  const destinationDefinitions = definitionLike?.destinations || [];
  if (!destinationDefinitions.length) {
    return sectionsWithFields.map((section) => buildSectionDestination(section, section.fields));
  }

  const sectionDestinations = destinationDefinitions
    .map((destination) => {
      const sections = sectionsWithFields.filter((section) => section.destination === destination.id);
      if (!sections.length) return null;
      return {
        id: destination.id,
        kind: 'destination',
        label: destination.label,
        description: destination.description || '',
        intro: destination.intro || destination.description || '',
        fieldCount: sections.reduce((sum, section) => sum + section.fieldCount, 0),
        groupCount: sections.reduce((sum, section) => sum + section.groupCount, 0),
        sectionCount: sections.length,
        sectionIds: sections.map((section) => section.id),
        sections
      };
    })
    .filter(Boolean);

  for (const section of sectionsWithFields) {
    if (sectionDestinations.some((destination) => destination.sectionIds.includes(section.id))) continue;
    sectionDestinations.push(buildSectionDestination(section, section.fields));
  }

  return sectionDestinations;
}

function resolveActiveSettingsSection(destinations, requestedId) {
  const ids = Array.from((destinations || []).map((destination) => destination.id));
  if (ids.includes(requestedId)) return requestedId;
  return ids[0] || '';
}

function createSettingsShellState(definitionLike, requestedId = '') {
  const destinations = buildSettingsDestinations(definitionLike);
  return {
    destinations,
    activeSectionId: resolveActiveSettingsSection(destinations, requestedId)
  };
}

function setActiveSettingsSection(state, requestedId) {
  return {
    ...state,
    activeSectionId: resolveActiveSettingsSection(state?.destinations || [], requestedId)
  };
}

// buildDisclosureSummaryMarkup removed — replaced by config-group cards

const settingsShellHelpers = {
  applyDiscoveredSystemToDraft,
  buildDestinationWorkspace,
  buildFieldRenderModel,
  buildSettingsDestinations,
  createDiscoveryState,
  createSettingsShellState,
  formatDiscoveredSystemOption,
  getDestinationMeta,
  getSettingsSectionFields,
  legalGatesFlippedOn,
  resolveActiveSettingsSection,
  setActiveSettingsSection,
  shouldOpenSettingsGroup
};

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsShell = settingsShellHelpers;
}

function shouldRenderHistoryImportPanel(destinationId) {
  return destinationId === 'services';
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

function buildHistoryBackfillRequest() {
  return {
    mode: 'backfill',
    interval: '15mins'
  };
}

function buildHistoryImportActionState({ destinationId, status, form, busy }) {
  const visible = shouldRenderHistoryImportPanel(destinationId);
  if (!visible) return { visible: false, disabled: true, reason: '' };
  if (busy) return { visible: true, disabled: true, reason: 'Import läuft bereits.' };
  if (!status?.enabled) return { visible: true, disabled: true, reason: 'History-Import ist in der Konfiguration deaktiviert.' };
  if (!status?.ready) return { visible: true, disabled: true, reason: 'VRM-Zugang ist noch nicht vollständig konfiguriert.' };
  const payload = buildHistoryImportRequest(form);
  if (!payload.start || !payload.end) return { visible: true, disabled: true, reason: 'Bitte Start und Ende setzen.' };
  if (new Date(payload.end).getTime() <= new Date(payload.start).getTime()) {
    return { visible: true, disabled: true, reason: 'Das Ende muss nach dem Start liegen.' };
  }
  return { visible: true, disabled: false, reason: '' };
}

function buildHistoryBackfillActionState({ destinationId, status, busy }) {
  const visible = shouldRenderHistoryImportPanel(destinationId);
  if (!visible) return { visible: false, disabled: true, reason: '' };
  if (busy) return { visible: true, disabled: true, reason: 'Import läuft bereits.' };
  if (!status?.enabled) return { visible: true, disabled: true, reason: 'History-Import ist in der Konfiguration deaktiviert.' };
  if (!status?.ready) return { visible: true, disabled: true, reason: 'VRM-Zugang ist noch nicht vollständig konfiguriert.' };
  return { visible: true, disabled: false, reason: '' };
}

function formatHistoryImportResult(result) {
  if (!result) return 'Noch kein Import gestartet.';
  if (!result.ok) return `Import fehlgeschlagen: ${result.error}`;
  if (result.windowsVisited != null) {
    return `Backfill gestartet: ${result.importedRows} Werte, ${result.importedWindows}/${result.windowsVisited} Fenster mit Daten, Job ${result.jobId}.`;
  }
  return `Import erfolgreich: ${result.importedRows} Werte, Job ${result.jobId}.`;
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsHistory = {
    buildHistoryImportActionState,
    buildHistoryBackfillActionState,
    buildHistoryBackfillRequest,
    buildHistoryImportRequest,
    shouldRenderHistoryImportPanel
  };
}

function createEmptyPricingPeriod(index = 0) {
  return {
    id: `period-${index + 1}`,
    label: '',
    startDate: '',
    endDate: '',
    mode: 'fixed',
    fixedGrossImportCtKwh: '',
    dynamicComponents: {
      energyMarkupCtKwh: '',
      gridChargesCtKwh: '',
      leviesAndFeesCtKwh: '',
      vatPct: '19'
    }
  };
}

function addPricingPeriod(periods = []) {
  return [...periods, createEmptyPricingPeriod(periods.length)];
}

function removePricingPeriod(periods = [], periodId) {
  return periods.filter((period) => period.id !== periodId);
}

const DYNAMIC_COMPONENT_LABELS = {
  energyMarkupPct: 'Aufschlag auf den Börsenpreis',
  energyMarkupCtKwh: 'Energie-Aufschlag',
  gridChargesCtKwh: 'Netzentgelte',
  leviesAndFeesCtKwh: 'Umlagen & Abgaben',
  vatPct: 'MwSt'
};

function filledDynamicComponents(period) {
  const dc = {};
  for (const key of Object.keys(DYNAMIC_COMPONENT_LABELS)) {
    const raw = period.dynamicComponents?.[key];
    if (raw !== '' && raw != null && Number.isFinite(Number(raw))) dc[key] = Number(raw);
  }
  return dc;
}

function serializePricingPeriods(periods = []) {
  return periods.map((period, index) => {
    const next = {
      id: period.id || `period-${index + 1}`,
      label: period.label || '',
      startDate: period.startDate || '',
      endDate: period.endDate || '',
      mode: period.mode || 'fixed'
    };
    if (next.mode === 'fixed') {
      next.fixedGrossImportCtKwh = period.fixedGrossImportCtKwh === '' || period.fixedGrossImportCtKwh == null
        ? null
        : Number(period.fixedGrossImportCtKwh);
    } else if (next.mode === 'provider') {
      // Preis vom Stromanbieter: Bestandteile freiwillig, leere Felder weglassen.
      const dc = filledDynamicComponents(period);
      if (Object.keys(dc).length) next.dynamicComponents = dc;
    } else {
      // Leer bleibt leer (T13-2): 0 ct rechnete vorher still mit; validatePricingPeriods meldet die Lücke.
      next.dynamicComponents = filledDynamicComponents(period);
    }
    // Grundgebühr je Monat (23.11.2026, T5): leer fällt weg (= unbekannt).
    const fee = period.baseFeeEurMonth;
    if (fee !== '' && fee != null && Number.isFinite(Number(fee))) next.baseFeeEurMonth = Number(fee);
    // Ohne eigenes Eingabefeld, aber Teil des Zeitraums: unverändert zurückschicken
    // (sonst gingen sie bei jedem Speichern verloren, Audit 2026-10-14).
    for (const key of ['usesParagraph14aModule3', 'module3Windows', 'costs']) {
      if (period[key] !== undefined) next[key] = period[key];
    }
    return next;
  });
}

function validatePricingPeriods(periods = []) {
  const messages = [];
  const serialized = serializePricingPeriods(periods);
  const validPeriods = [];

  for (const period of serialized) {
    if (!period.startDate || !period.endDate) {
      messages.push(`Zeitraum ${period.id}: Start- und Enddatum sind Pflicht.`);
      continue;
    }
    if (period.startDate > period.endDate) {
      messages.push(`Zeitraum ${period.id}: Startdatum muss vor dem Enddatum liegen.`);
      continue;
    }
    if (period.mode === 'fixed' && (period.fixedGrossImportCtKwh == null || !Number.isFinite(Number(period.fixedGrossImportCtKwh)))) {
      messages.push(`Zeitraum ${period.id}: Fester Bruttopreis fehlt.`);
      continue;
    }
    if (period.mode === 'dynamic') {
      const components = period.dynamicComponents || {};
      // Der Prozentaufschlag ist freiwillig (fehlt = 0), aber nur von 0 bis 100.
      const pct = components.energyMarkupPct;
      if (pct !== undefined && (pct < 0 || pct > 100)) {
        messages.push(`Zeitraum ${period.label || period.id}: Der Aufschlag auf den Börsenpreis muss zwischen 0 und 100 % liegen.`);
        continue;
      }
      const missing = Object.keys(DYNAMIC_COMPONENT_LABELS)
        .filter((key) => key !== 'energyMarkupPct' && components[key] === undefined);
      if (missing.length) {
        messages.push(`Zeitraum ${period.label || period.id}: Dynamische Preisbestandteile sind unvollständig, es fehlt: `
          + `${missing.map((key) => DYNAMIC_COMPONENT_LABELS[key]).join(', ')}. Fällt nichts an, bitte 0 eintragen.`);
        continue;
      }
    }
    validPeriods.push(period);
  }

  const sorted = [...validPeriods].sort((left, right) => left.startDate.localeCompare(right.startDate));
  for (let index = 1; index < sorted.length; index += 1) {
    if (sorted[index].startDate <= sorted[index - 1].endDate) {
      messages.push(`Zeitraum ${sorted[index].id}: überschneidet sich mit ${sorted[index - 1].id}.`);
    }
  }

  return {
    valid: messages.length === 0,
    messages,
    periods: serialized
  };
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsPricingPeriods = {
    addPricingPeriod,
    createEmptyPricingPeriod,
    removePricingPeriod,
    serializePricingPeriods,
    validatePricingPeriods,
    tariffProviderStatsText,
    tariffProviderStateText,
    tariffProviderStatsCacheHit,
    tariffProviderStatsCacheable,
    bindTariffProviderBlock
  };
}

function createEmptyPvPlant(index = 0) {
  return {
    id: `pv-plant-${index + 1}`,
    kwp: '',
    commissionedAt: ''
  };
}

function serializeMarketValueMode(value) {
  return value === 'monthly' ? 'monthly' : 'annual';
}

function getDraftMarketValueMode(config) {
  return serializeMarketValueMode(config?.userEnergyPricing?.marketValueMode);
}

function addPvPlant(plants = []) {
  return [...plants, createEmptyPvPlant(plants.length)];
}

function removePvPlant(plants = [], plantId) {
  return plants.filter((plant) => plant.id !== plantId);
}

// Felder einer PV-Anlage ohne eigenes Eingabefeld (Prognose-Geometrie, pvnode-
// Verschattung): beim Laden in den Entwurf übernehmen und unverändert zurück-
// schicken — sonst gingen sie bei jedem Speichern verloren (Audit 2026-10-14).
const PV_PLANT_KEPT_FIELDS = ['tiltDeg', 'azimuthDeg', 'skyObstructionConfig', 'shadingConfig'];

function deserializePvPlants(plants = []) {
  return (Array.isArray(plants) ? plants : []).map((plant, index) => {
    const draft = { ...createEmptyPvPlant(index), kwp: plant?.kwp ?? '', commissionedAt: plant?.commissionedAt || '' };
    for (const key of PV_PLANT_KEPT_FIELDS) if (plant?.[key] !== undefined) draft[key] = plant[key];
    return draft;
  });
}

function serializePvPlants(plants = []) {
  return plants.map((plant) => {
    const out = {
      kwp: plant.kwp === '' || plant.kwp == null ? null : Number(plant.kwp),
      commissionedAt: plant.commissionedAt || ''
    };
    for (const key of PV_PLANT_KEPT_FIELDS) if (plant[key] !== undefined) out[key] = plant[key];
    return out;
  });
}

// ── M34: Inbetriebnahme in „Meine Anlage“ (pvPlantSet) ───────────────────────
const isCalendarDateText = (v) => {
  if (typeof v !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(v)) return false;
  const d = new Date(`${v}T00:00:00Z`);
  return !Number.isNaN(d.getTime()) && d.toISOString().slice(0, 10) === v;
};

/** Anlagengröße wie plantSizeKwp() des Servers (services/forecast/effective-pv.js), aus dem Entwurf. */
function draftPlantSizeKwp(cfg) {
  const pv = cfg?.forecast?.pv || {};
  const strings = (Array.isArray(pv.strings) ? pv.strings : [])
    .reduce((sum, item) => sum + (Number(item?.kwp) > 0 ? Number(item.kwp) : 0), 0);
  if (strings > 0) return Math.round(strings * 100) / 100;
  const total = Number(pv.totalKwp);
  if (!Number.isFinite(total) || total <= 0) return null;
  const si = cfg?.manufacturer === 'sungrow' ? cfg?.sungrow?.secondInverter : null;
  const second = si && String(si.host || '').trim() ? Number(si.pvKwp) : 0;
  return Math.round((total + (Number.isFinite(second) && second > 0 ? second : 0)) * 1e6) / 1e6;
}

const linkedPlantOfSet = (set) => (Array.isArray(set?.plants) ? set.plants.find((p) => p?.kwpSource === 'plant') : null) || null;
const plantExtras = (plant) => Object.fromEntries(PV_PLANT_KEPT_FIELDS.filter((k) => plant?.[k] !== undefined).map((k) => [k, plant[k]]));

/**
 * Entwurf aus gespeicherter Konfiguration und Serverzustand (effectiveConfig.userEnergyPricing.pvPlantsState).
 * Ein ungültiges oder in einer älteren Version überholtes pvPlantSet wird nie angefasst ('locked').
 */
function createPvPlantState(rawConfig, serverState) {
  const pricing = rawConfig?.userEnergyPricing || {};
  const rawPvPlants = clone(Array.isArray(pricing.pvPlants) ? pricing.pvPlants : []);
  const set = pricing.pvPlantSet === undefined ? undefined : clone(pricing.pvPlantSet);
  const locked = set !== undefined && serverState?.active !== 'set';
  const linked = locked ? null : linkedPlantOfSet(set);
  const listTarget = set !== undefined && !locked && !linked ? 'set' : 'legacy';
  return {
    rawPvPlants,
    set,
    locked,
    lockReason: locked ? (serverState?.reason || 'invalid') : null,
    listTarget,
    list: deserializePvPlants(listTarget === 'set' ? set.plants : rawPvPlants),
    linkedDate: linked?.commissionedAt || '',
    linkIsNew: false,
    sizeAnswer: null,
    sizeMissing: Boolean(serverState?.sizeMissing),
    dirty: false
  };
}

/** 'linked' (ein Datum zur Anlage aus „Meine Anlage“), 'simple' (noch nichts eingetragen) oder 'list'. */
function pvPlantModeOf(st) {
  if (st.locked || st.listTarget === 'set') return 'list';
  if (linkedPlantOfSet(st.set)) return 'linked';
  return st.list.length > 0 ? 'list' : 'simple';
}

/**
 * Schreibt den Entwurf in die zu speichernde Konfiguration. pvPlants bleibt mit pvPlantSet so, wie es
 * gespeichert war (zählt dort nie mit). Liefert Meldungen, die das Speichern anhalten.
 */
function applyPvPlantState(next, st) {
  next.userEnergyPricing = next.userEnergyPricing || {};
  const pricing = next.userEnergyPricing;
  const messages = [];
  const mode = pvPlantModeOf(st);
  if (mode === 'list') {
    const checked = validatePvPlants(st.list);
    messages.push(...checked.messages);
    if (st.listTarget === 'set' && !st.locked) {
      pricing.pvPlants = clone(st.rawPvPlants);
      if (checked.plants.length) pricing.pvPlantSet = { ...clone(st.set), plants: checked.plants };
      else {
        // Alle Anlagen entfernt: auch die frühere Liste leeren, sonst würde sie wieder gelten (Codex b1352130).
        delete pricing.pvPlantSet;
        pricing.pvPlants = [];
      }
    } else {
      pricing.pvPlants = checked.plants;
      if (st.set !== undefined) pricing.pvPlantSet = clone(st.set);
      else delete pricing.pvPlantSet;
    }
    return { messages };
  }
  const date = st.linkedDate || '';
  const linked = linkedPlantOfSet(st.set);
  pricing.pvPlants = linked ? clone(st.rawPvPlants) : [];
  if (!date) {
    // Datum gelöscht: nur diese Anlage entfällt; eine frühere feste Liste gilt dann wieder.
    delete pricing.pvPlantSet;
    if (linked) pricing.pvPlants = clone(st.rawPvPlants);
    return { messages };
  }
  if (!isCalendarDateText(date)) {
    messages.push('Inbetriebnahme: bitte ein gültiges Datum eintragen.');
    return { messages };
  }
  const size = draftPlantSizeKwp(next);
  if (linked) {
    const plant = { ...clone(linked), commissionedAt: date };
    if ((st.linkIsNew || st.sizeAnswer === 'correction') && size !== null) plant.confirmedKwp = size;
    pricing.pvPlantSet = { ...clone(st.set), plants: [plant] };
    return { messages };
  }
  if (size === null) {
    messages.push('Für die Inbetriebnahme fehlt noch die Anlagengröße: bitte „Gesamt kWp“ eintragen.');
    return { messages };
  }
  pricing.pvPlantSet = { v: 1, legacy: [], plants: [{ commissionedAt: date, kwpSource: 'plant', confirmedKwp: size }] };
  return { messages };
}

/**
 * Offene Größenänderung einer verknüpften Anlage, aus dem Entwurf (nicht aus dem beim Laden gemeldeten Stand):
 * so stimmen Frage und Zubau-Größe auch, wenn „Gesamt kWp“ gerade geändert wurde (Codex b1352130).
 */
function pvSizeChangeOf(st, size) {
  const linked = st.locked ? null : linkedPlantOfSet(st.set);
  if (!linked || st.linkIsNew || size === null || size === undefined || size === linked.confirmedKwp) return null;
  return { confirmedKwp: linked.confirmedKwp, currentKwp: size };
}

/** „Aus Meine Anlage übernehmen“: nur bei genau einer festen Anlage in der alten Liste. */
function canLinkPvPlant(st, size) {
  return !st.locked && st.set === undefined && st.listTarget === 'legacy' && st.list.length === 1
    && st.rawPvPlants.length === 1 && size !== null;
}

function linkPvPlantFromList(st, size) {
  const fixed = st.list[0];
  return {
    ...st,
    set: { v: 1, legacy: clone(st.rawPvPlants), plants: [{ commissionedAt: fixed.commissionedAt || '', kwpSource: 'plant', confirmedKwp: size, ...plantExtras(fixed) }] },
    listTarget: 'legacy',
    list: [],
    linkedDate: fixed.commissionedAt || '',
    linkIsNew: true
  };
}

/** „Weitere PV-Anlage“ oder „Ja, Zubau“: aus der Verknüpfung werden feste Anlagen (Datum der zweiten leer). */
function splitPvPlants(st, firstKwp, secondKwp = '') {
  const linked = linkedPlantOfSet(st.set);
  const set = st.set === undefined ? { v: 1, legacy: [], plants: [] } : clone(st.set);
  const first = { ...createEmptyPvPlant(0), ...plantExtras(linked), kwp: firstKwp ?? '', commissionedAt: st.linkedDate || '' };
  const second = { ...createEmptyPvPlant(1), kwp: secondKwp };
  return { ...st, set, listTarget: 'set', list: [first, second], linkedDate: '', sizeAnswer: null };
}

/** Anzeigezeile für „Strompreise → Marktprämie“, z. B. „24,2 kWp · Inbetriebnahme fehlt“. */
function pvPlantSummaryText(st, size) {
  const kwp = (v) => `${Number(v).toLocaleString('de-DE', { maximumFractionDigits: 2 })} kWp`;
  const day = (iso) => (isCalendarDateText(iso) ? `${iso.slice(8, 10)}.${iso.slice(5, 7)}.${iso.slice(0, 4)}` : '');
  const mode = pvPlantModeOf(st);
  if (mode !== 'list') {
    const sizeText = size === null ? 'Anlagengröße fehlt' : kwp(size);
    return { text: `${sizeText} · ${st.linkedDate ? `Inbetriebnahme ${day(st.linkedDate)}` : 'Inbetriebnahme fehlt'}`, complete: Boolean(st.linkedDate) && size !== null };
  }
  const valid = st.list.filter((p) => Number(p.kwp) > 0);
  const total = valid.reduce((sum, p) => sum + Number(p.kwp), 0);
  const missing = st.list.some((p) => !p.commissionedAt);
  const count = st.list.length === 1 ? '1 Anlage' : `${st.list.length} Anlagen`;
  return { text: `${count} · ${kwp(Math.round(total * 100) / 100)}${missing ? ' · Inbetriebnahme fehlt' : ''}`, complete: !missing && st.list.length > 0 };
}

function validatePvPlants(plants = []) {
  const messages = [];
  const serialized = serializePvPlants(plants);

  serialized.forEach((plant, index) => {
    const label = `Anlage ${index + 1}`;
    if (!Number.isFinite(plant.kwp) || Number(plant.kwp) <= 0) {
      messages.push(`${label}: kWp fehlt oder ist ungültig.`);
    }
    if (!plant.commissionedAt) {
      messages.push(`${label}: Inbetriebnahme fehlt.`);
    }
  });

  return {
    valid: messages.length === 0,
    messages,
    plants: serialized
  };
}

/**
 * Lizenz-kWp-Eingabe-Warnung (T-LICENSE-KWP-GATING Increment 4, Christin
 * 2026-07-02). Gibt einen Hinweistext zurück, wenn die SUMME der konfigurierten
 * PV-kWp den lizenzierten Tarif-Deckel (`license.max_kwp`) übersteigt — sonst
 * null. NICHT-blockierend: der Betreiber darf seine reale Anlage eintragen; die
 * Warnung erklärt nur die Folge (Pro aus, Anzeige/Prognose mit max_kwp) und
 * nudged zum Upgrade. max_kwp==null (Community/Legacy) → null (kein Cap).
 *
 * @param {Array} plants  Draft-PV-Anlagen ({ kwp } je Eintrag)
 * @param {object|null} licenseState  window._licenseStateCache (mit max_kwp)
 * @returns {string|null} Warntext oder null
 */
function pvPlantsLicenseCapWarning(plants = [], licenseState = null) {
  const maxKwp = Number(licenseState?.max_kwp);
  if (!(Number.isFinite(maxKwp) && maxKwp > 0)) return null; // Community/Legacy
  const totalKwp = (Array.isArray(plants) ? plants : []).reduce((sum, p) => {
    const k = Number(p?.kwp);
    return sum + (Number.isFinite(k) && k > 0 ? k : 0);
  }, 0);
  // Nur die Zahl vor dem Komma zählt (wie services/license/kwp-tier.js); vorher
  // binäre Reste vom Addieren entfernen.
  if (Math.floor(Math.round(totalKwp * 1e6) / 1e6) <= maxKwp) return null;
  const total = Math.round(totalKwp * 100) / 100;
  return `Ihre Lizenz deckt ${maxKwp} kWp ab, konfiguriert sind ${total} kWp. `
    + `Solange das so ist, sind die Pro-Funktionen aus, auch die Steuerung durch EOS. Anzeige und Prognose rechnen `
    + `mit ${maxKwp} kWp. Bitte auf einen größeren Pro-Tarif wechseln.`;
}

/**
 * Lizenz-Tarif-Deckel-Hinweis für die Lizenz-Sektion (T-LICENSE-KWP-GATING
 * Increment 5, reiner Helper). Deckt beide Über-Tarif-Fälle ab:
 *   - DECLARED: capacity_ok===false → eingetragene kWp > Tarif (sofort gegated).
 *   - MEASURED: plant_exceeds_license → gemessener PV-Peak > Tarif. Während der
 *     Kulanzfrist nur Upgrade-Nudge; nach Ablauf (plant_gate_active) Pro-Gate zu.
 * Nur bei status==='active' UND gesetztem Tarif (max_kwp) relevant; sonst null
 * (Community/Legacy). Gibt reinen Text zurück (Aufrufer escaped). Ist Pro nur
 * wegen der Größe gesperrt (support_eligible), sagt er, dass Fernsupport und
 * Updates über das Installateurs-Portal weiter gehen.
 *
 * @param {object|null} state  license getState() payload
 * @returns {string|null}
 */
function licenseCapacityMessage(state) {
  if (!state || state.status !== 'active') return null;
  const maxKwp = Number(state.max_kwp);
  if (!(Number.isFinite(maxKwp) && maxKwp > 0)) return null;
  const support = state.support_eligible === true
    ? ' Fernsupport und Updates über das Installateurs-Portal bleiben mit Ihrer Freigabe möglich.'
    : '';
  if (state.capacity_ok === false) {
    const sys = Number(state.system_kwp);
    const sysLabel = Number.isFinite(sys) && sys > 0 ? `${sys} kWp` : 'die eingetragene Leistung';
    return `Eingetragene PV-Leistung (${sysLabel}) übersteigt Ihren Tarif (${maxKwp} kWp). `
      + `Pro-Funktionen (EOS/Steuerung) sind deaktiviert — bitte auf ein größeres Pro-Tarif upgraden.${support}`;
  }
  if (state.plant_exceeds_license && state.pv_peak_implausible === true) {
    // Gemessener Peak passt nicht zur eingetragenen kWp (> 1,3×): meist falsch
    // zugeordnete PV-Messung. Beide Ursachen nennen; die Frist läuft trotzdem.
    const peakKw = Math.round(Number(state.observed_peak_w) / 100) / 10;
    const base = `Gemessen werden bis ${peakKw} kW PV, eingetragen sind ${Number(state.system_kwp)} kWp — das passt nicht zusammen. `
      + 'Meist ist die PV-Messung falsch zugeordnet (z. B. doppelt gezählt): bitte die PV-Werte im Herstellerprofil prüfen. '
      + `Stimmt die Messung, ist die eingetragene Leistung zu niedrig, und Ihr Tarif (${maxKwp} kWp) reicht nicht.`;
    if (state.plant_gate_active === true) {
      return `${base} Die Kulanzfrist ist abgelaufen, Pro-Funktionen sind deaktiviert.${support}`;
    }
    const until = state.plant_exceeds_grace_until ? String(state.plant_exceeds_grace_until).slice(0, 10) : null;
    return `${base} Ohne Korrektur werden Pro-Funktionen nach der Kulanzfrist${until ? ` (bis ${until})` : ''} deaktiviert.`;
  }
  if (state.plant_exceeds_license) {
    const peakW = Number(state.observed_peak_w);
    const peakLabel = Number.isFinite(peakW) && peakW > 0 ? `bis ${Math.round(peakW / 100) / 10} kW` : 'mehr';
    const base = `Ihre Anlage erzeugt gemessen ${peakLabel} — mehr als Ihr Tarif (${maxKwp} kWp) abdeckt.`;
    if (state.plant_gate_active === true) {
      return `${base} Die Kulanzfrist ist abgelaufen, Pro-Funktionen sind deaktiviert — bitte upgraden.${support}`;
    }
    const until = state.plant_exceeds_grace_until ? String(state.plant_exceeds_grace_until).slice(0, 10) : null;
    return `${base} Bitte auf ein größeres Pro-Tarif upgraden${until ? ` (Kulanzfrist bis ${until})` : ''} — `
      + `andernfalls werden Pro-Funktionen danach deaktiviert.`;
  }
  return null;
}

/**
 * Hinweis zur Box-Bindung bzw. Online-Prüfung (Strix L-0001/L-0002/L-0005,
 * 30.10.2026). Reiner Text oder null.
 *   - unverified_offline: unsignierter Schlüssel > 14 Tage nicht online geprüft
 *   - blocked: eine andere Box hält die Lizenz → Pro hier aus
 *   - unbound mit Fehler: Bindung gescheitert → Pro bleibt, Tarif-Grenze gilt
 * @param {object|null} state  license getState() payload
 * @returns {string|null}
 */
function licenseBindingMessage(state) {
  if (!state || state.status !== 'active') return null;
  if (state.effective_status === 'unverified_offline') {
    return 'Die Lizenz konnte seit über 14 Tagen nicht bei license.dvhub.de geprüft werden. '
      + 'Pro-Funktionen sind pausiert, bis die Box die Prüfung wieder erreicht („Jetzt prüfen“).';
  }
  const b = state.binding || {};
  if (b.state === 'blocked' && b.block === 'machine_slot_taken') {
    return 'Diese Lizenz ist gerade an eine andere Box gebunden — auf dieser Box sind Pro-Funktionen aus. '
      + 'Mit „An diese Box binden“ übernimmst du sie, frühestens 24 Stunden nach der letzten Bindung der anderen Box. '
      + 'Gehört dir die andere Box nicht, melde dich beim Support.';
  }
  // 1.0.10: Zustand von einer anderen Box (kopiert) — nicht automatisch gebunden.
  if (b.state === 'blocked' && b.block === 'adopted_from_other_box') {
    return 'Lizenz von anderer Box übernommen – an diese Box binden? Bis dahin sind hier die Pro-Funktionen aus, '
      + 'die andere Box behält die Lizenz. Mit „An diese Box binden“ holst du sie auf diese Box; '
      + 'die andere Box verliert dann Pro.';
  }
  if (b.state === 'blocked') {
    return 'Deine Lizenz ist jetzt auf einer anderen Box — hier sind Pro-Funktionen aus. '
      + 'Mit „An diese Box binden“ holst du sie auf diese Box; die andere Box verliert dann Pro.';
  }
  if (b.state === 'unbound' && b.error) {
    return `Die Box ist noch nicht an die Lizenz gebunden (letzter Versuch: ${b.error}). `
      + 'Pro läuft weiter, die Tarif-Grenze gilt trotzdem; DVhub versucht es bei der nächsten Prüfung erneut '
      + 'oder sofort über „An diese Box binden“.';
  }
  return null;
}

/**
 * Die Lizenz ließ sich zuletzt nicht eindeutig prüfen (Lizenzserver gestört):
 * Pro läuft bis zum Ende der Kulanzzeit weiter. Sonst null.
 */
function licenseCheckProblemMessage(state) {
  const p = state && state.status === 'active' && state.effective_status !== 'unverified_offline' ? state.check_problem : null;
  if (!p) return null;
  const d = p.until ? new Date(p.until) : null;
  const until = d && !Number.isNaN(d.getTime())
    ? ` bis ${d.toLocaleDateString('de-DE', { day: '2-digit', month: '2-digit', year: 'numeric' })}` : '';
  return `Die Lizenz ließ sich zuletzt nicht prüfen, der Lizenzserver gab keine klare Antwort. Pro-Funktionen laufen weiter${until}. `
    + 'DVhub versucht es von selbst erneut, du musst nichts tun.';
}

/** Neuer Schlüssel abgelehnt, die bisherige Lizenz gilt weiter: Satz der Box. Sonst null. */
function licenseKeptText(r) {
  if (!r || (r.error !== 'key_rejected' && !r.keptLicense)) return null;
  return r.detail || 'Der neue Schlüssel wurde nicht angenommen. Die bisherige Lizenz gilt weiter.';
}

/**
 * Toast-Text für einen gescheiterten Bindungsversuch mit 409 (Gegenprüfung zu
 * 717f227b): „andere Box“ nur mit Nachweis (boundToOtherBox), „nächste
 * Prüfung“ nur, wenn die Box nicht gesperrt bleibt. Sonst null.
 * @param {object} r  Antwort von /api/license/activate-node-lock
 * @returns {string|null}
 */
function licenseBindErrorText(r) {
  if (!r || r.error !== 'machine_slot_taken') return null;
  if (r.boundToOtherBox) {
    return 'Die Lizenz ist gerade an eine andere Box gebunden. Übernehmen geht frühestens 24 Stunden nach deren letzter Bindung.';
  }
  if (r.blocked) {
    return 'Bindung gerade nicht möglich. Pro bleibt auf dieser Box aus, bis „An diese Box binden“ gelingt — bitte später erneut versuchen.';
  }
  return 'Bindung gerade nicht möglich. DVhub versucht es bei der nächsten Prüfung erneut.';
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsLicense = { licenseCapacityMessage, licenseBindingMessage, licenseBindErrorText, licenseCheckProblemMessage, licenseKeptText };
}

/**
 * VPN-Bereich (Support-Fall 2026-10-15, LUOX): letzte Modbus-Abfrage und Hinweis,
 * wenn DVhub nicht auf 502 lauscht — Direktvermarkter fragen meist 502 ab.
 * Reiner Helper (Einstellungen und VPN-Diagnose), Text unescaped.
 * @returns {{ activity: string, portHint: string|null }}
 */
function vpnModbusInfo(vpn, nowMs = Date.now()) {
  const q = vpn && vpn.lastModbusActivity;
  let activity = 'Letzte Modbus-Abfrage: noch keine seit dem Start';
  if (q && Number.isFinite(Number(q.ts))) {
    const s = Math.max(0, Math.round((nowMs - Number(q.ts)) / 1000));
    const age = s < 60 ? `${s} s` : s < 3600 ? `${Math.round(s / 60)} min` : `${Math.round(s / 3600)} h`;
    activity = `Letzte Modbus-Abfrage: vor ${age}${q.remote ? ` von ${q.remote}` : ''}`;
  }
  const port = Number(vpn && vpn.modbusListenPort);
  const portHint = Number.isFinite(port) && port > 0 && port !== 502
    ? `DVhub lauscht auf Port ${port} — Direktvermarkter wie LUOX fragen meist Port 502 ab (Einstellungen → System → Modbus Listen Port).`
    : null;
  return { activity, portHint };
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsVpn = { vpnModbusInfo };
}

/**
 * Anzulegende Werte (19.11.2026): Quelle und Stand als Hinweis unter der
 * Einstellung, z. B. „Anzulegende Werte: dvhub.online, Stand 19.11.2026 ·
 * Inbetriebnahme 07/2022 bis 12/2026“. Reiner Helper (Text unescaped).
 * @param {object|null} status  GET /api/config referenceData.applicableValues
 * @returns {{ text: string, warn: boolean }|null}
 */
function applicableValueStatusText(status, missing = 'commissioning') {
  if (!status) return null;
  const day = (iso) => {
    const t = Date.parse(iso || '');
    if (!Number.isFinite(t)) return null;
    return new Date(t).toLocaleDateString('de-DE', { timeZone: 'Europe/Berlin', day: '2-digit', month: '2-digit', year: 'numeric' });
  };
  const month = (key) => (typeof key === 'string' && /^\d{4}-\d{2}$/.test(key) ? `${key.slice(5, 7)}/${key.slice(0, 4)}` : '?');
  const failedAt = status.lastAttemptOk === false ? day(status.lastAttemptAt) : null;
  // N8 (M34): Werden die Werte nicht gebraucht, steht das zuerst, auch wenn schon Werte gespeichert sind.
  // Ein alter Fehlschlag oder „dvhub.online nicht erreichbar“ gehört dann nicht dazu.
  if (!status.needed) {
    const why = missing === 'size'
      ? 'Wird noch nicht gebraucht, weil die Anlagengröße fehlt („Meine Anlage → Gesamt kWp“).'
      : 'Wird noch nicht gebraucht, weil die Inbetriebnahme fehlt („Meine Anlage → PV-Anlage“).';
    const stored = status.months?.count
      ? ` Vorhanden: Stand ${day(status.updatedAt) || '?'} · Inbetriebnahme ${month(status.months.first)} bis ${month(status.months.last)}.`
      : '';
    return { text: `Anzulegende Werte: ${why}${stored}`, warn: false };
  }
  if (!status.months?.count) {
    if (failedAt) return { text: `Anzulegende Werte: noch keine geladen — der letzte Abruf am ${failedAt} ist fehlgeschlagen. DVhub versucht es stündlich erneut; bis dahin fehlen Marktprämie und Einspeisevergütung (oder unten den Wert manuell eintragen).`, warn: true };
    return { text: 'Anzulegende Werte: werden gerade geladen.', warn: false };
  }
  const via = status.via === 'dvhub_online' ? 'dvhub.online' : 'direkt von der Bundesnetzagentur';
  const parts = [`Anzulegende Werte: ${via}, Stand ${day(status.updatedAt) || '?'} · Inbetriebnahme ${month(status.months.first)} bis ${month(status.months.last)}`];
  let warn = false;
  if (status.source === 'dvhub' && status.via !== 'dvhub_online') parts.push('(dvhub.online war beim letzten Abruf nicht erreichbar oder noch nicht gefragt)');
  if (status.source === 'public' && status.via === 'dvhub_online') parts.push('(Umstellung auf die Bundesnetzagentur folgt in den nächsten Minuten)');
  if (failedAt) {
    parts.push(`— letzter Abruf am ${failedAt} fehlgeschlagen, es gelten die gespeicherten Werte`);
    warn = true;
  }
  return { text: parts.join(' '), warn };
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsApplicableValues = { applicableValueStatusText };
}

function buildMarketPremiumEditorMarkup({ plants = [], validationHtml = '', linkHtml = '' }) {
  return `
    <div class="config-group-kicker" data-accent="purple">PV-Anlagen mit eigener Inbetriebnahme</div>
    ${validationHtml}
    <div class="config-row-grid">
      <div class="config-row" data-path="plant.pvPlants" data-search="pv-anlagen inbetriebnahme zubau mehrere anlagen marktprämie anzulegender wert">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.pvPlants', 'PV-Anlagen')}</span>
        <strong class="config-row-value">${plants.length} eingetragen</strong>
      </div>
    </div>
    ${linkHtml}
    <div class="sa-pad">
      <button id="addPvPlantBtn" class="btn btn-ghost btn-small" type="button">+ PV-Anlage</button>
    </div>
    ${plants.map((plant) => `
      <div class="config-row-grid sa-divider-top" data-pv-plant-id="${escapeHtml(plant.id)}">
        <div class="config-row">
          <span class="config-row-label">Leistung (kWp)</span>
          <input class="config-input sa-w-num" data-pv-plant-id="${escapeHtml(plant.id)}" data-pv-plant-path="kwp" type="number" step="0.01" min="0" value="${escapeHtml(plant.kwp ?? '')}" />
        </div>
        <div class="config-row">
          <span class="config-row-label">Inbetriebnahme</span>
          <input class="config-input sa-w-date" data-pv-plant-id="${escapeHtml(plant.id)}" data-pv-plant-path="commissionedAt" type="date" value="${escapeHtml(plant.commissionedAt || '')}" />
        </div>
      </div>
      <div class="sa-pad-tight"><button class="btn btn-danger btn-small" type="button" data-remove-pv-plant="${escapeHtml(plant.id)}">Entfernen</button></div>
    `).join('')}
  `;
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsPvPlants = {
    addPvPlant,
    buildMarketPremiumEditorMarkup,
    createEmptyPvPlant,
    deserializePvPlants,
    getDraftMarketValueMode,
    pvPlantsLicenseCapWarning,
    draftPlantSizeKwp,
    createPvPlantState,
    pvPlantModeOf,
    applyPvPlantState,
    canLinkPvPlant,
    linkPvPlantFromList,
    splitPvPlants,
    pvPlantSummaryText,
    pvSizeChangeOf,
    removePvPlant,
    serializeMarketValueMode,
    serializePvPlants,
    validatePvPlants
  };
}

// ---------------------------------------------------------------------------
// Akku-Ausbaustufen (Christin 2026-08-07)
//
// Datierte Kapazitätsstufen. Gleiche Machart wie die PV-Anlagenliste darüber:
// Draft-Array im Speicher, beim Speichern serialisiert, Validierung
// nicht-blockierend als Banner. Die Zyklenberechnung nutzt für jeden Tag der
// Historie die damals gültige Kapazität — ohne das verschiebt jeder Ausbau
// rückwirkend sämtliche früheren Zyklenwerte.
// ---------------------------------------------------------------------------
function createEmptyBatteryStage(index = 0) {
  return {
    id: `battery-stage-${index + 1}`,
    label: '',
    startDate: '',
    capacityKwh: ''
  };
}

function addBatteryStage(stages = []) {
  return [...stages, createEmptyBatteryStage(stages.length)];
}

function removeBatteryStage(stages = [], stageId) {
  return stages.filter((stage) => stage.id !== stageId);
}

// Die UI arbeitet in kWh (so denkt der Betreiber über Akkublöcke), die Config
// in Wh (so lesen es EOS und Optimizer). Umgerechnet wird genau hier.
function serializeBatteryStages(stages = []) {
  return stages.map((stage, index) => ({
    id: stage.id || `battery-stage-${index + 1}`,
    label: stage.label || '',
    startDate: stage.startDate || '',
    capacityWh: stage.capacityKwh === '' || stage.capacityKwh == null
      ? null
      : Math.round(Number(stage.capacityKwh) * 1000)
  }));
}

function deserializeBatteryStages(stages = []) {
  return (Array.isArray(stages) ? stages : []).map((stage, index) => ({
    id: stage?.id || `battery-stage-${index + 1}`,
    label: stage?.label || '',
    startDate: stage?.startDate || '',
    capacityKwh: Number.isFinite(Number(stage?.capacityWh)) && Number(stage.capacityWh) > 0
      ? Math.round((Number(stage.capacityWh) / 1000) * 1000) / 1000
      : ''
  }));
}

function validateBatteryStages(stages = []) {
  const messages = [];
  const serialized = serializeBatteryStages(stages);
  const seenDates = new Set();

  serialized.forEach((stage, index) => {
    const name = stage.label ? `„${stage.label}"` : `Stufe ${index + 1}`;
    if (!stage.startDate) {
      messages.push(`${name}: Datum fehlt.`);
    } else if (seenDates.has(stage.startDate)) {
      messages.push(`${name}: Für den ${stage.startDate} gibt es schon eine Stufe.`);
    } else {
      seenDates.add(stage.startDate);
    }
    if (!Number.isFinite(stage.capacityWh) || stage.capacityWh <= 0) {
      messages.push(`${name}: Kapazität fehlt oder ist nicht größer als 0.`);
    }
  });

  return { valid: messages.length === 0, messages, stages: serialized };
}

// Die heute gültige Stufe — dieselbe Regel wie im Server-Resolver
// (battery-stages.js): jüngste Stufe, deren Datum nicht in der Zukunft liegt;
// vor der ältesten Stufe gilt deren Wert rückwärts weiter.
function currentBatteryStage(stages = [], today = new Date().toISOString().slice(0, 10)) {
  const dated = (Array.isArray(stages) ? stages : [])
    .filter((stage) => stage?.startDate && Number(stage?.capacityKwh) > 0)
    .sort((left, right) => String(left.startDate).localeCompare(String(right.startDate)));
  if (!dated.length) return null;
  if (today < dated[0].startDate) return dated[0];
  let match = dated[0];
  for (const stage of dated) {
    if (stage.startDate <= today) match = stage;
    else break;
  }
  return match;
}

function buildBatteryStagesEditorMarkup({ stages = [], validationHtml = '', today = new Date().toISOString().slice(0, 10) }) {
  const active = currentBatteryStage(stages, today);
  const activeText = active
    ? `${active.capacityKwh} kWh (seit ${active.startDate})`
    : 'keine Stufen — der Einzelwert oben gilt';
  return `
    <div class="config-group-kicker" data-accent="teal">${fieldLabelHtml('optimizer.batteryStages', 'Akku-Ausbaustufen')}</div>
    ${validationHtml}
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">Aktuell gültig</span>
        <strong class="config-row-value">${escapeHtml(activeText)}</strong>
      </div>
      <div class="config-row">
        <span class="config-row-label">Stufen</span>
        <strong class="config-row-value">${stages.length} definiert</strong>
      </div>
    </div>
    <div class="sa-pad">
      <button id="addBatteryStageBtn" class="btn btn-ghost btn-small" type="button">+ Ausbaustufe</button>
    </div>
    ${stages.map((stage) => `
      <div class="config-row-grid sa-divider-top" data-battery-stage-id="${escapeHtml(stage.id)}">
        <div class="config-row">
          <span class="config-row-label">Gültig ab</span>
          <input class="config-input sa-w-date" data-battery-stage-id="${escapeHtml(stage.id)}" data-battery-stage-path="startDate" type="date" value="${escapeHtml(stage.startDate || '')}" />
        </div>
        <div class="config-row">
          <span class="config-row-label">Kapazität (kWh)</span>
          <input class="config-input sa-w-num" data-battery-stage-id="${escapeHtml(stage.id)}" data-battery-stage-path="capacityKwh" type="number" step="0.1" min="0" value="${escapeHtml(stage.capacityKwh ?? '')}" />
        </div>
        <div class="config-row">
          <span class="config-row-label">Bezeichnung</span>
          <input class="config-input" data-battery-stage-id="${escapeHtml(stage.id)}" data-battery-stage-path="label" type="text" placeholder="z. B. Erweiterung 3. Turm" value="${escapeHtml(stage.label || '')}" />
        </div>
      </div>
      <div class="sa-pad-tight"><button class="btn btn-danger btn-small" type="button" data-remove-battery-stage="${escapeHtml(stage.id)}">Entfernen</button></div>
    `).join('')}
  `;
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsBatteryStages = {
    addBatteryStage,
    buildBatteryStagesEditorMarkup,
    createEmptyBatteryStage,
    currentBatteryStage,
    deserializeBatteryStages,
    removeBatteryStage,
    serializeBatteryStages,
    validateBatteryStages
  };
}

// Speichern schickt den Stand beim Öffnen als `base` mit: Der Server übernimmt
// nur, was im Formular geändert wurde, und lässt alles andere (Zeitplan-Regeln,
// Dashboard-Sollwerte, Schalter anderer Wege) so, wie die Box es jetzt hat.
// Ein Import bringt eine ganze Datei und schickt deshalb keinen Stand mit.
function buildConfigSaveBody(config, source, opts = {}, base = null) {
  const body = { config };
  if (source !== 'import' && base && typeof base === 'object') body.base = base;
  // opts.password unlocks an `_encryptedSecrets` migration bundle on import.
  if (typeof opts.password === 'string' && opts.password) body.password = opts.password;
  // Geräte-Tausch: Token + Schlüssel-Dateien aus dem Bundle übernehmen.
  if (opts.migrate === true) body.migrate = true;
  // Nach Rückfrage: Konflikte (Feld auch auf der Box geändert) überschreiben.
  if (opts.overwriteConflicts === true) body.overwriteConflicts = true;
  // Nach Rückfrage: eine kaputte config.json auf der Box ersetzen (HTTP 409 config_broken).
  if (opts.overwriteBroken === true) body.confirmOverwriteBrokenConfig = true;
  // Ersatzwerte von Schutzgrenzen, die der Bediener an genau diesem Feld übernommen hat (showOpenFields).
  if (source !== 'import' && confirmedFields.size) body.confirmFields = [...confirmedFields];
  return body;
}

// Rückfrage bei HTTP 409 config_broken: die config.json auf der Box ist kaputt,
// DVhub läuft mit Vorgaben. Speichern ersetzt sie — nur ausdrücklich.
function brokenConfigNotice(brokenCopy) {
  return brokenCopy
    ? `Die config.json auf der Box ist kaputt (kein gültiges JSON). DVhub läuft mit Vorgaben. Der kaputte Stand ist als „${brokenCopy}“ neben der config.json gesichert — reparieren und neu starten stellt die Einstellungen wieder her.`
    : 'Die config.json auf der Box ist kaputt (kein gültiges JSON). DVhub läuft mit Vorgaben.';
}

async function confirmOverwriteBrokenConfig(brokenCopy) {
  const intro = brokenConfigNotice(brokenCopy);
  const outro = 'Mit „Ersetzen“ wird sie durch die Vorgaben plus deine Eingabe ersetzt; alle anderen bisherigen Einstellungen fehlen dann.';
  if (typeof window.dvConfirm === 'function') {
    const wrap = document.createElement('div');
    for (const text of [intro, outro]) {
      const p = document.createElement('p');
      p.textContent = text;
      wrap.appendChild(p);
    }
    return window.dvConfirm(wrap, { title: 'config.json ist kaputt', okLabel: 'Ersetzen', cancelLabel: 'Abbrechen', variant: 'danger' });
  }
  return window.confirm(`${intro}\n\n${outro}`);
}

// Zeilen für die Rückfrage bei HTTP 409 config_conflict.
function describeConfigConflicts(conflicts = [], labelFor = (path) => fieldLabel(path, path)) {
  const show = (v) => (v === undefined || v === null || v === '' ? '(nicht gesetzt)'
    : v === true ? 'an' : v === false ? 'aus'
      : typeof v === 'object' ? JSON.stringify(v) : String(v));
  return (Array.isArray(conflicts) ? conflicts : []).map((c) => (c.secret
    ? `${labelFor(c.path)}: auf der Box geändert (Wert verborgen)`
    : `${labelFor(c.path)}: deine Eingabe ${show(c.yours)}, auf der Box jetzt ${show(c.box)}`));
}

async function confirmConfigConflicts(conflicts) {
  const lines = describeConfigConflicts(conflicts);
  const intro = 'Seit du die Seite geöffnet hast, wurden diese Einstellungen auch auf der Box geändert:';
  const outro = 'Mit „Trotzdem speichern“ gilt deine Eingabe. Mit „Abbrechen“ bleibt das Formular, wie es ist — Seite neu laden zeigt den Stand der Box.';
  if (typeof window.dvConfirm === 'function') {
    const wrap = document.createElement('div');
    const p1 = document.createElement('p');
    p1.textContent = intro;
    wrap.appendChild(p1);
    const ul = document.createElement('ul');
    for (const line of lines) {
      const li = document.createElement('li');
      li.textContent = line;
      ul.appendChild(li);
    }
    wrap.appendChild(ul);
    const p2 = document.createElement('p');
    p2.textContent = outro;
    wrap.appendChild(p2);
    return window.dvConfirm(wrap, { title: 'Inzwischen auf der Box geändert', okLabel: 'Trotzdem speichern', cancelLabel: 'Abbrechen', variant: 'primary' });
  }
  return window.confirm(`${intro}\n\n${lines.join('\n')}\n\n${outro}`);
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsSave = { buildConfigSaveBody, describeConfigConflicts };
}

function getParts(path) {
  return String(path).split('.').filter(Boolean);
}

function hasPath(obj, path) {
  let cur = obj;
  for (const part of getParts(path)) {
    if (!cur || typeof cur !== 'object' || !(part in cur)) return false;
    cur = cur[part];
  }
  return true;
}

function getPath(obj, path, fallback = undefined) {
  let cur = obj;
  for (const part of getParts(path)) {
    if (!cur || typeof cur !== 'object' || !(part in cur)) return fallback;
    cur = cur[part];
  }
  return cur;
}

function setPath(obj, path, value) {
  const parts = getParts(path);
  let cur = obj;
  while (parts.length > 1) {
    const part = parts.shift();
    if (!cur[part] || typeof cur[part] !== 'object' || Array.isArray(cur[part])) cur[part] = {};
    cur = cur[part];
  }
  cur[parts[0]] = value;
}

function deletePath(obj, path) {
  const parts = getParts(path);
  let cur = obj;
  while (parts.length > 1) {
    const part = parts.shift();
    if (!cur[part] || typeof cur[part] !== 'object') return;
    cur = cur[part];
  }
  delete cur[parts[0]];
}

function fmtTs(ts) {
  // Phase 21 (2026-05-23): lock to Europe/Berlin so operators get appliance-
  // local times regardless of their browser TZ. de-DE locale formats as
  // "23.05.2026, 14:32:05".
  if (!ts) return '-';
  try {
    const d = new Date(ts);
    if (isNaN(d.getTime())) return '-';
    return new Intl.DateTimeFormat('de-DE', {
      year: 'numeric', month: '2-digit', day: '2-digit',
      hour: '2-digit', minute: '2-digit', second: '2-digit',
      timeZone: 'Europe/Berlin', hour12: false,
    }).format(d);
  } catch (_) { return '-'; }
}

function fieldId(path) {
  return `cfg_${path.replace(/[^a-zA-Z0-9]+/g, '_')}`;
}

function setBanner(message, kind = 'info') {
  const el = document.getElementById('settingsBanner');
  if (!el) return;
  el.textContent = message;
  el.className = `config-banner ${kind}`;
}

function showSettingsRestartButton() {
  const el = document.getElementById('settingsBanner');
  if (!el) return;
  if (el.querySelector('#settingsRestartBtn')) return;
  const btn = document.createElement('button');
  btn.id = 'settingsRestartBtn';
  btn.className = 'btn btn-danger btn-small sa-restart-btn';
  btn.textContent = 'Jetzt neu starten';
  btn.addEventListener('click', async () => {
    btn.disabled = true;
    btn.textContent = 'Wird neu gestartet...';
    try {
      await restartService();
    } catch (e) {
      setBanner('Restart fehlgeschlagen: ' + e.message, 'error');
      btn.disabled = false;
      btn.textContent = 'Jetzt neu starten';
    }
  });
  el.appendChild(btn);
}

function buildMetaText(meta) {
  const parts = [
    `Datei: ${meta.path || '-'}`,
    `Vorhanden: ${meta.exists ? 'Ja' : 'Nein'}`,
    `Gültig: ${meta.valid ? 'Ja' : 'Nein'}`
  ];
  if (meta.parseError) parts.push(`Parse Fehler: ${meta.parseError}`);
  if (Array.isArray(meta.warnings) && meta.warnings.length) parts.push(`Warnungen: ${meta.warnings.join('; ')}`);
  parts.push(`Zuletzt geladen: ${fmtTs(Date.now())}`);
  return parts.join(' | ');
}


function renderFieldValueFromConfigs(field, {
  draftConfig = currentDraftConfig,
  effectiveConfig = currentEffectiveConfig
} = {}) {
  const draftDefined = hasPath(draftConfig, field.path);
  const draftValue = draftDefined ? getPath(draftConfig, field.path) : undefined;
  const effectiveValue = getPath(effectiveConfig, field.path);
  const optionalOverride = field.empty === 'delete';

  // inheritFrom: auto-populate from another config path if current value is empty/zero
  if (field.inheritFrom && (!draftDefined || draftValue === 0 || draftValue === null || draftValue === undefined || draftValue === '')) {
    const inheritedVal = getPath(effectiveConfig, field.inheritFrom) || getPath(draftConfig, field.inheritFrom);
    if (inheritedVal !== undefined && inheritedVal !== null && inheritedVal !== 0) {
      return { value: inheritedVal, inherited: null };
    }
  }

  // Ein Schalter hat keinen „leeren" Zustand: ohne gespeicherten Wert ist der
  // WIRKSAME Wert die Wahrheit. Vorher wurde '' zurückgegeben → checked=false →
  // die GUI zeigte AUS, während die Funktion lief (so war „Aktive
  // Anlagensteuerung" unsichtbar aktiv). Ein Platzhalter-Hinweis wie bei
  // Textfeldern existiert für Checkboxen nicht, deshalb inherited: null.
  if (field.type === 'boolean' && !draftDefined) {
    return { value: Boolean(effectiveValue ?? fieldDefaultValue(field)), inherited: null };
  }

  if (optionalOverride && !draftDefined) {
    return { value: '', inherited: effectiveValue };
  }
  if (draftValue === null || draftValue === undefined) return { value: '', inherited: effectiveValue };
  return { value: draftValue, inherited: draftDefined ? null : effectiveValue };
}

function valuesEqual(left, right) {
  if (left === right) return true;
  if (typeof left === 'boolean' || typeof right === 'boolean') return Boolean(left) === Boolean(right);
  return String(left) === String(right);
}

function getVisibilityValue(path) {
  if (hasPath(currentDraftConfig, path)) return getPath(currentDraftConfig, path);
  return getPath(currentEffectiveConfig, path);
}

function isFieldVisible(field) {
  if (field.hidden) return false;

  // Beta-Gate (29.07.2026): ein Feld mit `beta: true` gehört zu einem Feature,
  // das noch im Feldtest ist. Es erscheint nur im Bleeding-Edge-Kanal (die
  // Beta-Herstellerprofile stehen dagegen in jedem Kanal zur Wahl, #59). Das Verstecken ist
  // nur die halbe Miete; wirkungslos gemacht werden die Schalter serverseitig
  // in beta-features.js, damit ein Kanalwechsel sie auch wirklich abschaltet.
  if (field.beta === true && getVisibilityValue('updateChannel') !== 'dev') return false;

  // visibleWhenAny: sichtbar, sobald EINE der Bedingungen zutrifft (gleiche
  // Form wie visibleWhenPath). Beispiel Kleine Börsenautomatik: Details zeigen,
  // wenn die Optimierung aus ist ODER die Automatik eingeschaltet ist.
  if (Array.isArray(field.visibleWhenAny) && field.visibleWhenAny.length) {
    const matches = (rule) => {
      const value = getVisibilityValue(rule.path);
      if ('equals' in rule && !valuesEqual(value, rule.equals)) return false;
      if ('notEquals' in rule && valuesEqual(value, rule.notEquals)) return false;
      if (Array.isArray(rule.oneOf) && !rule.oneOf.some((v) => valuesEqual(value, v))) return false;
      return true;
    };
    if (!field.visibleWhenAny.some(matches)) return false;
  }

  if (field.visibleWhenPath) {
    const currentValue = getVisibilityValue(field.visibleWhenPath.path);
    // Support 'equals' (show when value matches) and 'notEquals' (show when value differs)
    if ('equals' in field.visibleWhenPath) {
      if (!valuesEqual(currentValue, field.visibleWhenPath.equals)) return false;
    }
    if ('notEquals' in field.visibleWhenPath) {
      if (valuesEqual(currentValue, field.visibleWhenPath.notEquals)) return false;
    }
    // Support 'oneOf' (show when value is in the array)
    if (Array.isArray(field.visibleWhenPath.oneOf)) {
      if (!field.visibleWhenPath.oneOf.some(v => valuesEqual(currentValue, v))) return false;
    }
  }

  if (Array.isArray(field.visibleWhenTransport) && field.visibleWhenTransport.length) {
    const transport = getVisibilityValue('victron.transport');
    if (!field.visibleWhenTransport.includes(transport)) return false;
  }

  return true;
}

// Laufzeit-Hinweise an einzelnen Feldern (Feldfall BIGGE 2026-10-16: Netzladen
// stand auf „an“, wirkte aber nicht — EOS bekam max_ac_charge_power_w = 0).
// Spiegelt grid-storage.js isMispelReleased()/isGridChargeLicensed().
const FIELD_NOTE_PATHS = ['optimizer.allowGridCharge', 'optimizer.gridChargeWithoutMispel', 'optimizer.gridStorageOnly', 'optimizer.mispel.mode'];
function fieldRuntimeNote(path) {
  const v = (p) => getVisibilityValue(p);
  const optionOn = v('optimizer.mispel.mode') === 'pauschal' || v('optimizer.mispel.mode') === 'abgrenzung';
  const released = v('optimizer.gridStorageOnly') === true || v('optimizer.gridChargeWithoutMispel') === true || optionOn;
  if (path === 'optimizer.allowGridCharge' && v(path) === true && !released) {
    return 'Wirkt gerade nicht: Mit PV-Anlage lädt DVhub erst aus dem Netz, wenn eine MiSpeL-Option gewählt ist '
      + 'oder „Netzladen auch ohne Pauschal-/Abgrenzungsoption“ eingeschaltet ist. Bis dahin plant EOS kein Netzladen. '
      + 'Handeingaben und eigene Regeln laden trotzdem aus dem Netz; DVhub zählt das als Netzstrom im Akku.';
  }
  if (path === 'optimizer.gridChargeWithoutMispel' && v(path) === true && v('optimizer.allowGridCharge') !== true) {
    return 'Wirkt erst zusammen mit „Netzladen erlaubt“.';
  }
  if (path === 'optimizer.mispel.mode' && optionOn && v('optimizer.allowGridCharge') !== true) {
    return 'Netzladen bleibt aus, bis „Netzladen erlaubt“ eingeschaltet ist.';
  }
  return '';
}

// Grundtarif und Preis-Zeiträume haben je eigene Bestandteile (Feldfall BIGGE:
// 4/8,9/3,9 ct oben, 0/8,5/3 ct im Zeitraum „Dynamisch Sommer“ — welcher gilt?).
// Es gilt der Zeitraum, der den Tag enthält, zusammengeführt mit dem Grundtarif:
// was er nicht selbst setzt, erbt er (config-model.js cachedEffectivePricingForTimestamp,
// deepMerge). Das sagen wir hier.
function pricingPeriodNote(periods, timezone, now = new Date()) {
  const list = Array.isArray(periods) ? periods.filter((p) => p && p.startDate && p.endDate) : [];
  if (!list.length) return '';
  let today;
  try {
    today = new Intl.DateTimeFormat('en-CA', { timeZone: timezone || 'Europe/Berlin', year: 'numeric', month: '2-digit', day: '2-digit' }).format(now);
  } catch { today = now.toISOString().slice(0, 10); }
  const fmt = (d) => `${d.slice(8, 10)}.${d.slice(5, 7)}.${d.slice(0, 4)}`;
  const active = list.find((p) => p.startDate <= today && p.endDate >= today);
  if (active) {
    return `Heute gilt der Zeitraum „${active.label || active.id}“ (${fmt(active.startDate)}–${fmt(active.endDate)}): was er selbst festlegt, gilt statt der Werte hier; `
      + 'alles andere (z. B. §14a Modul 3) übernimmt er vom Standard-Tarif.';
  }
  const next = list.filter((p) => p.startDate > today).sort((a, b) => a.startDate.localeCompare(b.startDate))[0];
  return 'Heute gilt dieser Grundtarif.' + (next ? ` Ab ${fmt(next.startDate)} gilt der Zeitraum „${next.label || next.id}“ mit eigenen Werten.` : '');
}

function fieldAffectsVisibility(path) {
  if (FIELD_NOTE_PATHS.includes(path)) return true;
  return (definition?.fields || []).some((field) => (
    field.visibleWhenPath?.path === path
    || (Array.isArray(field.visibleWhenAny) && field.visibleWhenAny.some((rule) => rule.path === path))
    || (path === 'victron.transport' && Array.isArray(field.visibleWhenTransport) && field.visibleWhenTransport.length)
  ));
}

function createDiscoveryState({
  manufacturer = '',
  systems = [],
  loading = false,
  error = '',
  selectedSystemId = ''
} = {}) {
  const normalizedSystems = Array.isArray(systems) ? systems.filter((system) => system && typeof system === 'object') : [];
  const normalizedError = String(error || '').trim();
  let message;
  if (loading) message = 'Suche nach Systemen läuft...';
  else if (normalizedError) message = 'Discovery fehlgeschlagen. Du kannst die Adresse weiter manuell eintragen.';
  else if (normalizedSystems.length) message = `${normalizedSystems.length} System${normalizedSystems.length === 1 ? '' : 'e'} gefunden.`;
  else if (manufacturer) message = 'Kein System gefunden. Du kannst die Adresse weiter manuell eintragen.';
  else message = 'Wähle zuerst einen Hersteller. Du kannst die Adresse weiter manuell eintragen.';

  return {
    manufacturer: String(manufacturer || '').trim(),
    systems: normalizedSystems,
    loading: Boolean(loading),
    error: normalizedError,
    selectedSystemId: selectedSystemId || '',
    disabled: false,
    message
  };
}

function getFieldDiscoveryState(fieldPath) {
  return settingsDiscoveryStates[fieldPath] || createDiscoveryState();
}

function setFieldDiscoveryState(fieldPath, state) {
  settingsDiscoveryStates = {
    ...settingsDiscoveryStates,
    [fieldPath]: state
  };
}

function resolveDiscoveryManufacturer(field, {
  draftConfig = currentDraftConfig,
  effectiveConfig = currentEffectiveConfig
} = {}) {
  const manufacturerPath = field?.discovery?.manufacturerPath;
  if (!manufacturerPath) return '';
  return String(
    getPath(draftConfig, manufacturerPath, '')
    || getPath(effectiveConfig, manufacturerPath, '')
    || ''
  ).trim();
}

function buildFieldRenderModel(field, {
  draftConfig = currentDraftConfig,
  effectiveConfig = currentEffectiveConfig,
  discoveryState = getFieldDiscoveryState(field.path)
} = {}) {
  const valueModel = renderFieldValueFromConfigs(field, { draftConfig, effectiveConfig });
  if (!field?.discovery) {
    return {
      ...valueModel,
      discovery: {
        visible: false,
        manufacturer: '',
        actionLabel: '',
        systems: [],
        loading: false,
        error: '',
        selectedSystemId: '',
        disabled: false,
        message: ''
      }
    };
  }

  const manufacturer = resolveDiscoveryManufacturer(field, { draftConfig, effectiveConfig });
  const nextDiscoveryState = createDiscoveryState({
    ...discoveryState,
    manufacturer
  });

  return {
    ...valueModel,
    discovery: {
      ...nextDiscoveryState,
      visible: true,
      actionLabel: field.discovery.actionLabel || 'Find System IP'
    }
  };
}

function applyDiscoveredSystemToDraft({ draftConfig, fieldPath, selectedSystemId, discoveryState } = {}) {
  const selected = (discoveryState?.systems || []).find((system) => system.id === selectedSystemId);
  const next = clone(draftConfig || {});
  setPath(next, fieldPath, selected?.ipv4 || selected?.ip || selected?.ipv6 || '');
  return next;
}

function formatDiscoveredSystemOption(system = {}) {
  const parts = [system.label || 'System', system.host || '-'];
  if (system.ipv4) parts.push(`IPv4: ${system.ipv4}`);
  if (system.ipv6) parts.push(`IPv6: ${system.ipv6}`);
  if (!system.ipv4 && !system.ipv6 && system.ip) parts.push(system.ip);
  return parts.join(' • ');
}

// renderField removed — replaced by createConfigInput + createConfigRow

/* ---------- OpenStreetMap location picker modal ---------- */
function openLocationPicker(locationBasePath) {
  const latPath = locationBasePath + '.latitude';
  const lonPath = locationBasePath + '.longitude';
  // Über die id, nicht über [data-path=…]: das trägt seit der Suche (eac147f)
  // auch die umschließende Zeile, und die steht im DOM vor dem Eingabefeld.
  const latInput = document.getElementById(fieldId(latPath));
  const lonInput = document.getElementById(fieldId(lonPath));
  // Startpunkt: der eingetragene Standort; leer, 0/0 oder der Werkswert der
  // Automatik (Deutschland-Mitte) heißt „nicht gesetzt“. Dann der Standort der
  // anderen Gruppe (Anlage ↔ Kleinanlagen-Automatik), sonst Deutschland-Mitte
  // als Übersicht zum Hineinzoomen.
  const usable = (lat, lon) => Number.isFinite(lat) && Number.isFinite(lon) && !(lat === 0 && lon === 0)
    && !(lat === SMA_LOCATION_DEFAULT.latitude && lon === SMA_LOCATION_DEFAULT.longitude)
    && Math.abs(lat) <= 90 && Math.abs(lon) <= 180;
  const fromConfig = (base) => {
    for (const cfg of [currentDraftConfig, currentEffectiveConfig]) {
      const lat = Number(getPath(cfg, `${base}.latitude`));
      const lon = Number(getPath(cfg, `${base}.longitude`));
      if (usable(lat, lon)) return [lat, lon];
    }
    return null;
  };
  const typedLat = parseFloat(latInput?.value);
  const typedLon = parseFloat(lonInput?.value);
  const start = usable(typedLat, typedLon) ? [typedLat, typedLon]
    : fromConfig('forecast.location') || fromConfig('schedule.smallMarketAutomation.location');
  const currentLat = start ? start[0] : 51.0;
  const currentLon = start ? start[1] : 10.0;
  const startZoom = start ? 15 : 6;

  // Create modal overlay
  const overlay = document.createElement('div');
  overlay.className = 'location-picker-overlay';
  overlay.innerHTML = `
    <div class="location-picker-modal">
      <div class="location-picker-header">
        <strong>Standort auf Karte w\u00e4hlen</strong>
        <button type="button" class="btn btn-ghost location-picker-close">\u2715</button>
      </div>
      <div id="location-picker-map"></div>
      <div class="location-picker-footer">
        <span id="location-picker-coords">${start ? `${currentLat.toFixed(6)}, ${currentLon.toFixed(6)}` : 'Bitte das Haus auf der Karte anklicken.'}</span>
        <button type="button" class="btn btn-primary" id="location-picker-apply"${start ? '' : ' disabled'}>\u00dcbernehmen</button>
      </div>
    </div>
  `;
  document.body.appendChild(overlay);

  let selectedLat = currentLat;
  let selectedLon = currentLon;

  // Load Leaflet CSS + JS dynamically (no API key needed)
  function initLeafletMap() {
    const mapContainer = document.getElementById('location-picker-map');
    if (!mapContainer) return;
    const map = L.map(mapContainer).setView([currentLat, currentLon], startZoom);
    L.tileLayer('https://{s}.tile.openstreetmap.org/{z}/{x}/{y}.png', {
      attribution: '&copy; OpenStreetMap',
      maxZoom: 19
    }).addTo(map);
    // Fix: Leaflet needs a size recalculation after the container becomes visible
    setTimeout(() => map.invalidateSize(), 200);

    const marker = L.marker([currentLat, currentLon], { draggable: true }).addTo(map);

    function updateCoords(lat, rawLon) {
      // Leaflet zählt nach einer Weltumrundung über ±180° hinaus weiter.
      const lon = ((((rawLon + 180) % 360) + 360) % 360) - 180;
      selectedLat = lat;
      selectedLon = lon;
      document.getElementById('location-picker-coords').textContent =
        `${lat.toFixed(6)}, ${lon.toFixed(6)}`;
      document.getElementById('location-picker-apply').disabled = false;
    }

    marker.on('dragend', () => {
      const pos = marker.getLatLng();
      updateCoords(pos.lat, pos.lng);
    });

    map.on('click', (e) => {
      marker.setLatLng(e.latlng);
      updateCoords(e.latlng.lat, e.latlng.lng);
    });
  }

  // Leaflet already loaded from a previous open?
  if (typeof L !== 'undefined') {
    initLeafletMap();
  } else {
    if (!document.querySelector('link[href*="leaflet"]')) {
      const link = document.createElement('link');
      link.rel = 'stylesheet';
      link.href = '/vendor/leaflet/leaflet.css';
      document.head.appendChild(link);
    }
    const script = document.createElement('script');
    script.src = '/vendor/leaflet/leaflet.js';
    script.onload = () => initLeafletMap();
    document.head.appendChild(script);
  }

  // Close
  overlay.querySelector('.location-picker-close').addEventListener('click', () => {
    overlay.remove();
  });
  overlay.addEventListener('click', (e) => {
    if (e.target === overlay) overlay.remove();
  });

  // Apply
  // Die Einstellungsseite hört auf 'change' (Entwurf + Speichern-Leiste), nicht auf 'input'.
  document.getElementById('location-picker-apply').addEventListener('click', () => {
    for (const [input, value] of [[latInput, selectedLat], [lonInput, selectedLon]]) {
      if (!input) continue;
      input.value = value.toFixed(6);
      input.dispatchEvent(new Event('input', { bubbles: true }));
      input.dispatchEvent(new Event('change', { bubbles: true }));
    }
    overlay.remove();
  });
}

function groupFields(fields) {
  const map = new Map();
  for (const field of fields) {
    const key = field.group || 'main';
    if (!map.has(key)) {
      map.set(key, {
        id: key,
        label: field.groupLabel || key,
        description: field.groupDescription || '',
        order: Number.isFinite(field.groupOrder) ? field.groupOrder : null,
        collapseWhenPro: field.groupCollapseWhenPro === true,
        fields: []
      });
    }
    map.get(key).fields.push(field);
  }
  // Stable ordering: groups that declare an explicit `groupOrder` sort by it;
  // groups without one keep their insertion order. Legacy sections set no
  // groupOrder, so their group order is unchanged.
  return [...map.values()]
    .map((group, index) => ({ group, index }))
    .sort((a, b) => {
      const ao = a.group.order == null ? 1000 + a.index : a.group.order;
      const bo = b.group.order == null ? 1000 + b.index : b.group.order;
      return ao - bo;
    })
    .map((entry) => entry.group);
}

function shouldOpenSettingsGroup({ sectionIndex = 0, groupIndex = 0 }) {
  return sectionIndex === 0 && groupIndex === 0;
}

function buildDestinationWorkspace(definitionLike, destinationId, { licenseActive = false } = {}) {
  const destination = buildSettingsDestinations(definitionLike).find((entry) => entry.id === destinationId);
  if (!destination) return null;

  const sections = (destination.sections || [])
    .map((section, sectionIndex) => {
      const sectionFields = getSettingsSectionFields(definitionLike, section.id);
      if (!sectionFields.length) return null;

      const groups = groupFields(sectionFields).map((group, groupIndex) => ({
        ...group,
        fieldCount: group.fields.length,
        // Pro-gated groups (e.g. Kleine Börsenautomatik) collapse once a Pro
        // license is active; without Pro they stay open so the feature stays
        // discoverable. Other groups follow the default first-group-open rule.
        openByDefault: group.collapseWhenPro
          ? !licenseActive
          : shouldOpenSettingsGroup({ sectionIndex, groupIndex })
      }));

      return {
        ...section,
        fieldCount: sectionFields.length,
        groupCount: groups.length,
        groups
      };
    })
    .filter(Boolean);

  return {
    ...destination,
    sections
  };
}


// --- Forecast section helpers ---

/**
 * Render multi-string editor for PV detailed configuration mode (D-11).
 * Dynamic list of { label, kwp, tiltDeg, azimuthDeg } entries.
 */
// Eingabe eines Zahlenfelds: leer oder ungültig → null („fehlt“), nie still 0
// (Richtung 0 hieße Norden). Kommastellen bleiben.
function parseStringNumber(value) {
  const text = String(value ?? '').trim().replace(',', '.');
  if (!text) return null;
  const n = Number(text);
  return Number.isFinite(n) ? n : null;
}

// Himmelsrichtung zum Wert im Feld „Richtung°“ (Kompass: 0 = Nord, im
// Uhrzeigersinn), auf 45° gerundet. Leer oder außerhalb 0–360 → Zuordnung als Hinweis.
const AZIMUTH_DIRECTIONS = ['Nord', 'Nordost', 'Ost', 'Südost', 'Süd', 'Südwest', 'West', 'Nordwest'];
function azimuthDirectionText(value) {
  if (!(typeof value === 'number' && Number.isFinite(value) && value >= 0 && value <= 360)) {
    return '0 = Nord, 90 = Ost, 180 = Süd, 270 = West';
  }
  return `${value}° = ${AZIMUTH_DIRECTIONS[Math.round(value / 45) % 8]}`;
}

function validateForecastStrings(strings = []) {
  const messages = [];
  const inRange = (v, min, max) => typeof v === 'number' && Number.isFinite(v) && v >= min && v <= max;
  (Array.isArray(strings) ? strings : []).forEach((s, index) => {
    const name = `String „${s?.label || index + 1}“`;
    if (!(typeof s?.kwp === 'number' && Number.isFinite(s.kwp) && s.kwp > 0)) messages.push(`${name}: kWp fehlt oder ist nicht größer als 0.`);
    if (!inRange(s?.tiltDeg, 0, 90)) messages.push(`${name}: Neigung fehlt oder liegt nicht zwischen 0 und 90°.`);
    if (!inRange(s?.azimuthDeg, 0, 360)) messages.push(`${name}: Richtung fehlt oder liegt nicht zwischen 0 und 360°.`);
  });
  return { valid: messages.length === 0, messages };
}

// Hinweis über der Dachflächen-Liste: ohne Fläche rechnen alle Prognosen mit
// 35° Neigung nach Süden (180°) für die ganze kWp; Flächen, die in der Config
// stehen, aber nicht gelten (configLevel ≠ detailed), werden ebenfalls genannt.
function forecastStringsNote(strings = forecastStringsDraft) {
  if (!strings.length) {
    return 'Noch keine Dachfläche eingetragen: Die PV-Prognose rechnet dann mit einer einzigen Fläche '
      + '(35° Neigung, Süd 180°) für die gesamte kWp. Bei Ost/West-Dächern oder mehreren Flächen liegt sie daneben — '
      + 'trag jede Fläche mit Neigung und Richtung ein (0° = Nord, 90° = Ost, 180° = Süd, 270° = West).';
  }
  if ((getVisibilityValue('forecast.pv.configLevel') || 'simple') !== 'detailed') {
    return 'Diese Dachflächen gelten noch nicht für die Prognose — einmal speichern, dann rechnet sie damit.';
  }
  return '';
}

function renderForecastStringEditor() {
  // Entwurf aus der Config übernehmen. Ohne Strings bleibt die Liste leer —
  // früher stand hier ein Beispiel „String 1, 5 kWp“, das beim Speichern als
  // echter String in der Config landete.
  if (!forecastStringsDraft.length) {
    const cfgStrings = getVisibilityValue('forecast.pv.strings');
    if (Array.isArray(cfgStrings) && cfgStrings.length > 0) {
      forecastStringsDraft = cfgStrings.map(s => ({ ...s }));
    }
  }

  const section = document.createElement('div');
  section.className = 'config-group';
  section.dataset.accent = 'green';

  const kicker = document.createElement('div');
  kicker.className = 'config-group-kicker';
  kicker.textContent = 'Dachflächen (PV-Strings)';
  section.appendChild(kicker);

  const desc = document.createElement('p');
  desc.className = 'sa-help';
  desc.textContent = 'Jede Dachflaeche mit eigener Ausrichtung als separaten String anlegen. Beispiel: Sued-Dach 15 kWp + Ost-Garage 5 kWp.';
  section.appendChild(desc);

  if (forecastStringsValidation.length) {
    const banner = document.createElement('div');
    banner.className = 'config-banner error';
    for (const message of forecastStringsValidation) {
      const line = document.createElement('div');
      line.textContent = message;
      banner.appendChild(line);
    }
    section.appendChild(banner);
  }
  const legacyBanner = renderLegacyGeometryBanner();
  if (legacyBanner) section.appendChild(legacyBanner);
  const stringsNote = forecastStringsNote();
  if (stringsNote) {
    const empty = document.createElement('p');
    empty.className = 'sa-field-note warn';
    empty.textContent = stringsNote;
    section.appendChild(empty);
  }

  // Column headers
  const headerRow = document.createElement('div');
  headerRow.className = 'sa-grid-strings sa-grid-strings-header';
  headerRow.innerHTML = '<span>Bezeichnung</span><span class="sa-text-right">kWp</span><span class="sa-text-right">Neigung°</span><span class="sa-text-right">Richtung°</span><span></span>';
  section.appendChild(headerRow);

  const list = document.createElement('div');
  list.id = 'forecastStringsList';
  list.className = 'sa-pad-list';

  for (let i = 0; i < forecastStringsDraft.length; i++) {
    list.appendChild(renderStringRow(i));
  }
  section.appendChild(list);

  const addRow = document.createElement('div');
  addRow.className = 'sa-pad';
  const addBtn = document.createElement('button');
  addBtn.type = 'button';
  addBtn.className = 'btn btn-ghost btn-small';
  addBtn.textContent = '+ Dachfläche hinzufügen';
  addBtn.addEventListener('click', () => {
    forecastStringsDraft.push({
      label: `String ${forecastStringsDraft.length + 1}`,
      kwp: 5,
      tiltDeg: 35,
      azimuthDeg: 180
    });
    syncForecastStringsToDraft();
    renderSettingsShell();
    updateSaveBar();
  });
  addRow.appendChild(addBtn);
  section.appendChild(addRow);

  return section;
}

// Aus älteren Versionen stehen an manchen Dachflächen noch `tilt`/`azimuth`. Keine Prognose liest sie; weichen sie von
// Neigung° und Richtung° ab, sagt die Oberfläche das und bietet an, sie zu entfernen.
function hasStaleGeometry(s) {
  const differs = (old, now) => old !== undefined && old !== null && old !== '' && Number(old) !== now;
  return Boolean(s) && (differs(s.tilt, s.tiltDeg) || differs(s.azimuth, s.azimuthDeg));
}

function renderLegacyGeometryBanner() {
  const affected = forecastStringsDraft.filter(hasStaleGeometry);
  if (!affected.length) return null;
  const box = document.createElement('div');
  box.className = 'config-banner info';
  const text = document.createElement('div');
  text.textContent = `Alte Neigung/Richtung bei ${affected.map((s) => `„${s.label || '?'}“`).join(', ')}: Es gelten nur Neigung° und Richtung° unten.`;
  box.appendChild(text);
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'btn btn-ghost btn-small';
  btn.textContent = 'Alte Angaben verwerfen';
  btn.addEventListener('click', () => {
    forecastStringsDraft = forecastStringsDraft.map(({ tilt, azimuth, ...rest }) => rest);
    syncForecastStringsToDraft();
    renderSettingsShell();
    updateSaveBar();
  });
  box.appendChild(btn);
  return box;
}

function renderStringRow(index) {
  const s = forecastStringsDraft[index];
  const row = document.createElement('div');
  row.className = 'sa-grid-strings-row';

  const labelInput = document.createElement('input');
  labelInput.type = 'text';
  labelInput.className = 'config-input';
  labelInput.placeholder = 'z.B. Sued-Dach, Ost-Garage';
  labelInput.title = 'Name dieser Dachflaeche (frei waehlbar)';
  labelInput.value = s.label || '';
  labelInput.addEventListener('input', () => {
    forecastStringsDraft[index].label = labelInput.value;
    syncForecastStringsToDraft();
    updateSaveBar();
  });
  row.appendChild(labelInput);

  const kwpInput = document.createElement('input');
  kwpInput.type = 'number';
  kwpInput.className = 'config-input';
  kwpInput.placeholder = 'kWp';
  kwpInput.min = '0.1';
  kwpInput.step = '0.1';
  kwpInput.value = s.kwp ?? '';
  kwpInput.style.textAlign = 'right';
  kwpInput.title = 'Installierte Leistung dieser Dachflaeche in kWp';
  kwpInput.addEventListener('input', () => {
    forecastStringsDraft[index].kwp = parseStringNumber(kwpInput.value);
    syncForecastStringsToDraft();
    updateSaveBar();
  });
  row.appendChild(kwpInput);

  const tiltInput = document.createElement('input');
  tiltInput.type = 'number';
  tiltInput.className = 'config-input';
  tiltInput.placeholder = 'Neigung°';
  tiltInput.min = '0';
  tiltInput.max = '90';
  tiltInput.value = s.tiltDeg ?? '';
  tiltInput.style.textAlign = 'right';
  tiltInput.title = 'Dachneigung in Grad (0=flach, 35=typisch, 90=senkrecht)';
  tiltInput.addEventListener('input', () => {
    forecastStringsDraft[index].tiltDeg = parseStringNumber(tiltInput.value);
    syncForecastStringsToDraft();
    updateSaveBar();
  });
  row.appendChild(tiltInput);

  const azInput = document.createElement('input');
  azInput.type = 'number';
  azInput.className = 'config-input';
  azInput.placeholder = 'Richtung°';
  azInput.min = '0';
  azInput.max = '360';
  azInput.value = s.azimuthDeg ?? '';
  azInput.style.textAlign = 'right';
  azInput.title = 'Himmelsrichtung (0=Nord, 90=Ost, 180=Sued, 270=West)';
  // Himmelsrichtung sichtbar unter der Zeile, nicht nur im Tooltip (#25).
  const azHint = document.createElement('div');
  azHint.className = 'sa-field-note';
  azHint.style.gridColumn = '1 / -1';
  azHint.textContent = `Richtung: ${azimuthDirectionText(s.azimuthDeg)}`;
  azInput.addEventListener('input', () => {
    forecastStringsDraft[index].azimuthDeg = parseStringNumber(azInput.value);
    azHint.textContent = `Richtung: ${azimuthDirectionText(forecastStringsDraft[index].azimuthDeg)}`;
    syncForecastStringsToDraft();
    updateSaveBar();
  });
  row.appendChild(azInput);

  const removeBtn = document.createElement('button');
  removeBtn.type = 'button';
  removeBtn.className = 'btn btn-ghost btn-small sa-remove-btn';
  removeBtn.textContent = 'X';
  removeBtn.addEventListener('click', () => {
    forecastStringsDraft.splice(index, 1);
    syncForecastStringsToDraft();
    renderSettingsShell();
    updateSaveBar();
  });
  row.appendChild(removeBtn);
  row.appendChild(azHint);

  return row;
}

function syncForecastStringsToDraft() {
  // Keine Strings und nie welche gespeichert → nichts anlegen.
  if (!forecastStringsDraft.length && getPath(currentRawConfig, 'forecast.pv.strings') === undefined
    && getPath(currentDraftConfig, 'forecast.pv.strings') === undefined) return;
  if (!currentDraftConfig.forecast) currentDraftConfig.forecast = {};
  if (!currentDraftConfig.forecast.pv) currentDraftConfig.forecast.pv = {};
  currentDraftConfig.forecast.pv.strings = forecastStringsDraft.map(s => ({ ...s }));
  // Erst mit 'detailed' rechnen die Prognosen mit den Flächen (pv-forecast.js,
  // open-meteo-solar.js, pvnode-client.js) — wer eine Fläche anlegt, meint das.
  if (forecastStringsDraft.length) currentDraftConfig.forecast.pv.configLevel = 'detailed';
}

// getActiveSettingsDestination, buildSectionMeta, renderSidebarNavigation removed — replaced by renderDestinationGrid

// Fields hidden from UI (managed automatically, user should not edit)
const HIDDEN_FIELD_PATHS = [
  // Betriebsart-Schalter (Bereich „Betriebsart“): er stellt diese beiden
  // Schalter gemeinsam — einzeln stünden sie im Widerspruch dazu.
  'optimizer.enabled',
  'schedule.smallMarketAutomation.enabled',
  'telemetry.database.host',
  'telemetry.database.port',
  'telemetry.database.name',
  'telemetry.database.user',
  'telemetry.database.password',
  // Phase 20-05 (T-20-05-10 single editor): the VRM credential fields are
  // edited via the dedicated /integrations VRM-drawer. The schema entries in
  // config-model.js are kept (validation + loadHistoryImportStatus still
  // resolve against them); hiding them here removes the duplicate auto-form
  // rows under /settings#tab-system so operators only have one canonical
  // editor surface.
  'telemetry.historyImport.vrmPortalId',
  'telemetry.historyImport.vrmToken',
  // Phase 20-06 (single-editor): the Solcast + pvnode apiKey fields are
  // edited via the dedicated /integrations Forecast-Provider drawer. The
  // schema rows for forecast.solcast.enabled, forecast.solcast.siteId, and
  // forecast.pvnode.nowcastEnabled stay visible in the auto-form as a
  // power-user fallback (siteId is not a secret per D-10; the booleans
  // are pure flags).
  'forecast.solcast.apiKey',
  'forecast.pvnode.apiKey',
  // Phase 20-04 (single-editor follow-up, 20-VERIFICATION gap 2): monitoring
  // pushUrl + interval are edited via the /integrations Uptime-Kuma drawer.
  // The schema rows remain in config-model.js (still validated/persisted) so
  // hiding them here removes the duplicate auto-form rows under
  // /settings#tab-system, matching the VRM (20-05) and Solcast/pvnode (20-06)
  // treatment.
  'monitoring.pushUrl',
  'monitoring.pushIntervalSec',
  // #3 (Christin 2026-06-21): merge the two price-entry surfaces into ONE editor.
  // The global import-price fields are hidden from the auto-form card and instead
  // rendered as the non-deletable "Standard-Tarif (immer gültig)" entry at the top
  // of renderPricingPeriodsEditor, with the date-range periods below as
  // "Abweichungen (optional)". Pure UI: no data-model/resolution change. The schema
  // rows stay in config-model.js (still validated/persisted). syncRenderedFieldsToDraft
  // skips inputs that aren't rendered, so hiding them preserves the values in
  // currentDraftConfig; the editor's change-handlers write them back via setPath.
  // §14a Modul 3 (Christin 2026-06-21): zeitabhängige reduzierte Brutto-Bezugspreise
  // sind eine KOMPONENTE des Strompreises — daher ebenfalls in den vereinten
  // Preis-Editor gefaltet (nicht in der Auto-Form-Karte). Karte bleibt durch AW /
  // costs / dvCost trotzdem nicht-leer → Pricing-Editor wird weiter gemountet.
  'userEnergyPricing.mode',
  'userEnergyPricing.fixedGrossImportCtKwh',
  // Vergleichs-Festpreis der Historie (1.0.11): im Preis-Editor unter den Zeiträumen.
  'userEnergyPricing.comparisonFixedCtKwh',
  // „gilt ab“ und Grundgebühren (23.11.2026): ebenfalls im Preis-Editor.
  'userEnergyPricing.validFrom',
  'userEnergyPricing.baseFeeEurMonth',
  'userEnergyPricing.comparisonFixedBaseFeeEurMonth',
  'userEnergyPricing.dynamicComponents.energyMarkupPct',
  'userEnergyPricing.dynamicComponents.energyMarkupCtKwh',
  'userEnergyPricing.dynamicComponents.gridChargesCtKwh',
  'userEnergyPricing.dynamicComponents.leviesAndFeesCtKwh',
  'userEnergyPricing.dynamicComponents.vatPct',
  'userEnergyPricing.usesParagraph14aModule3',
  'userEnergyPricing.module3Windows.window1.enabled',
  'userEnergyPricing.module3Windows.window1.label',
  'userEnergyPricing.module3Windows.window1.start',
  'userEnergyPricing.module3Windows.window1.end',
  'userEnergyPricing.module3Windows.window1.priceCtKwh',
  'userEnergyPricing.module3Windows.window2.enabled',
  'userEnergyPricing.module3Windows.window2.label',
  'userEnergyPricing.module3Windows.window2.start',
  'userEnergyPricing.module3Windows.window2.end',
  'userEnergyPricing.module3Windows.window2.priceCtKwh',
  'userEnergyPricing.module3Windows.window3.enabled',
  'userEnergyPricing.module3Windows.window3.label',
  'userEnergyPricing.module3Windows.window3.start',
  'userEnergyPricing.module3Windows.window3.end',
  'userEnergyPricing.module3Windows.window3.priceCtKwh',
  // Preis vom Stromanbieter (2026-10-21): im Preis-Editor (tariffProviderBlockHtml).
  'userEnergyPricing.provider.name',
  'userEnergyPricing.provider.priceBasis',
  'userEnergyPricing.provider.tibber.token',
  'userEnergyPricing.provider.tibber.homeId',
  'userEnergyPricing.provider.lichtblick.email',
  'userEnergyPricing.provider.lichtblick.password',
  // #2 (Christin 2026-06-21): rein technische Schutz-Parameter, die den User nicht
  // interessieren. Ausblenden — die sinnvollen Defaults (90 s / 5 s) greifen
  // garantiert über die Runtime-Fallbacks auch bei leerem/fehlendem Feld
  // (schedule-eval: `?? 90000`, createModbusTransport: `?? 5000`). Schema-Zeilen
  // bleiben in config-model.js (weiter validiert/persistiert).
  'victron.telemetryMaxAgeMs',
  'victron.modbusConnectTimeoutMs'
];

// Onboarding-styled, per-group collapsible cards. Renders one card per field
// group (collapse via grp.openByDefault) plus the section-level extras
// (discovery rows, PV-plant/pricing editors, forecast string editor,
// history-import panel). Used for ALL config destinations.
// ── Aktionen einer Einstellungs-Gruppe ───────────────────────────────────────
// Christin, 29.07.2026: die vier Datenbank-Schaltflächen lagen in der Kopfzeile
// der HISTORIE, direkt neben „CSV-Export" — darunter „DB wiederherstellen", das
// die Datenbank überschreibt und nicht umkehrbar ist. Auf einer Seite, die man
// täglich zum Anschauen öffnet. Ihre EINSTELLUNGEN standen längst hier unter
// „Geplantes Datenbank-Backup"; die zugehörigen Handlungen gehören daneben.
//
// Registrierung nach Gruppen-Id; renderGroupedCardsOb hängt sie unter die Felder.
const GROUP_ACTIONS = {
  dbBackup: [
    {
      id: 'dbBackupFull',
      label: 'Backup herunterladen',
      title: 'Komplette Datenbank als pg_dump-Backup (.dump, per pg_restore wiederherstellbar) herunterladen',
      run: ({ setMessage }) => {
        return downloadDbBackup('full', setMessage);
      }
    },
    {
      id: 'dbBackup15m',
      label: 'Nur 15-Minuten-Werte',
      title: 'Nur die 15-min-Energiewerte (energy_slots_15m) als .dump herunterladen',
      run: ({ setMessage }) => {
        return downloadDbBackup('energy15m', setMessage);
      }
    },
    {
      id: 'dbBackupRun',
      label: 'Geplantes Backup jetzt',
      title: 'Das oben eingestellte Backup sofort ins Ziel schreiben — zum Prüfen des Netzwerk-Ziels',
      busyLabel: 'Sichern …',
      run: async ({ setMessage }) => {
        const r = await apiFetch('/api/db/backup/run', {
          method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}'
        });
        const j = await r.json().catch(() => ({}));
        if (r.ok && j.ok) {
          const pruned = Array.isArray(j.pruned) && j.pruned.length ? ` (${j.pruned.length} alte gelöscht)` : '';
          setMessage(`Backup ins Ziel geschrieben: ${j.file || ''}${pruned}`, 'ok');
        } else {
          setMessage(`Geplantes Backup fehlgeschlagen: ${j.error || ('HTTP ' + r.status)}`, 'err');
        }
      }
    },
    {
      id: 'dbRestore',
      label: 'Datenbank wiederherstellen',
      title: 'Datenbank aus einer .dump-Backupdatei einspielen — überschreibt vorhandene Daten, nicht umkehrbar',
      danger: true,
      busyLabel: 'Wiederherstellen …',
      run: ({ setMessage, pickFile }) => pickFile(async (file) => {
        const sizeMb = (file.size / (1024 * 1024)).toFixed(1);
        const ok = typeof window.dvConfirm === 'function'
          ? await window.dvConfirm(
              `Aus „${file.name}" (${sizeMb} MB) wiederherstellen? Vorhandene Daten werden überschrieben. `
              + 'Dieser Schritt ist NICHT umkehrbar; danach ist ein Neustart nötig.',
              { title: 'Datenbank wiederherstellen?', okLabel: 'Wiederherstellen', danger: true })
          : window.confirm(`Datenbank wirklich aus „${file.name}" (${sizeMb} MB) wiederherstellen? Nicht umkehrbar.`);
        if (!ok) return;
        await restoreDbBackup(file, setMessage);
      })
    }
  ]
};

// LUOX/Lumenaza (T-0417): Verbindung prüfen, Stand und Abgleich der
// Direktvermarktung. Zugangsdaten kommen aus dem Entwurf ('***' = gespeichert).
GROUP_ACTIONS.luox = [
  {
    id: 'luoxTest',
    label: 'Verbindung testen',
    busyLabel: 'Prüfe …',
    run: async ({ setMessage }) => {
      syncRenderedFieldsToDraft();
      const l = currentDraftConfig?.luox || {};
      const r = await apiFetch('/api/luox/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ email: l.email || '', password: l.password || '' }) });
      const j = await r.json().catch(() => ({}));
      setMessage(luoxTestText(j), j.ok ? 'ok' : 'err');
    }
  },
  {
    id: 'luoxRefresh',
    label: 'Jetzt abrufen',
    title: 'Verträge, Day-Ahead-Preise und — falls eingeschaltet — Endkundenpreis und Abgleich der Direktvermarktung jetzt holen (gespeicherte Einstellungen)',
    busyLabel: 'Abrufen …',
    run: async ({ setMessage }) => {
      const r = await apiFetch('/api/luox/refresh', { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' });
      const j = await r.json().catch(() => ({}));
      setMessage(luoxStateText(j.state, j), j.ok ? 'ok' : 'warn');
    }
  },
  {
    id: 'luoxSettlement',
    label: 'Abgleich Direktvermarktung',
    title: 'LUOX-Abrechnung (Einspeisung × Day-Ahead) neben DVhubs eigener Einspeisung, letzte 30 Tage',
    busyLabel: 'Laden …',
    run: async ({ setMessage }) => {
      const r = await apiFetch('/api/luox/settlement?days=30');
      const j = await r.json().catch(() => ({}));
      setMessage(luoxSettlementText(j), j.ok ? 'ok' : 'warn');
    }
  }
];

function luoxTestText(j) {
  if (!j || !j.ok) return `Fehlgeschlagen: ${(j && (j.error || j.code)) || 'unbekannt'}`;
  const list = (j.contracts || []).map((c) => `${c.id} (${c.kind === 'producer' ? 'Erzeugung' : 'Bezug'}, ${c.status || '–'})`);
  return [`Verbindung in Ordnung. Verträge: ${list.length ? list.join(', ') : 'keine'}`, j.notice || ''].filter(Boolean).join('\n');
}

function luoxStateText(state, result = {}) {
  if (!state) return 'Kein Stand verfügbar.';
  const de = (iso) => (iso ? new Date(iso).toLocaleString('de-DE') : '–');
  const lines = [];
  if (!state.portal?.configured) lines.push('Zugangsdaten fehlen (eintragen und speichern).');
  const d = state.dayAhead || {};
  if (d.lastSuccessAt) lines.push(`Day-Ahead zuletzt ${de(d.lastSuccessAt)} (${d.source === 'luox_partner' ? 'Partner-API' : 'Kundenportal'}): heute ${d.todayCount ?? '–'}, morgen ${d.tomorrowCount ?? '–'} Viertelstunden`);
  if (d.error) lines.push(`Day-Ahead: ${d.error}`);
  if (state.tariff) {
    const t = state.tariff;
    lines.push(t.complete
      ? `Endkundenpreis ${t.displayName || ''} (vorbereitet, ungeprüft): (Spot + ${t.percentOfSpot} % vom Betrag) × ${100 + Number(t.vatPct)} % + ${String(t.perKwh?.gross ?? '–').replace('.', ',')} ct/kWh brutto`
      : `Endkundenpreis nicht berechenbar: ${(t.notes || [])[0] || 'unvollständig'}`);
  }
  const st = state.settlement || {};
  if (state.dvSync?.enabled) {
    lines.push(st.lastSuccessAt
      ? `Abgleich zuletzt ${de(st.lastSuccessAt)}: ${st.rows ?? 0} Viertelstunden (${st.from} – ${st.to}), ${String(st.totals?.feedKwh ?? '–').replace('.', ',')} kWh`
      : 'Abgleich noch nicht gelaufen (täglich ab 10 Uhr).');
    if (st.error) lines.push(`Abgleich: ${st.error}`);
  }
  if (state.partner?.enabled) {
    lines.push(state.partner.active
      ? `Partner-API aktiv (${state.partner.environment})${state.partner.error ? ` — Fehler: ${state.partner.error}` : ''}`
      : 'Partner-API eingeschaltet, aber ohne Zugangsdaten — es gilt das Kundenportal.');
  }
  if (state.authBlockedUntil) lines.push(`Zugangsdaten abgelehnt — neuer Versuch ab ${de(state.authBlockedUntil)} oder nach Änderung.`);
  for (const k of ['contractsError', 'dayAheadError', 'tariffError']) if (result[k]) lines.push(result[k]);
  if (state.notice) lines.push(state.notice);
  return lines.join('\n');
}

function luoxSettlementText(j) {
  if (!j) return 'Abgleich nicht abrufbar.';
  if (!j.ok) return `Abgleich: ${j.error || j.code || 'nicht möglich'}`;
  const days = j.days || [];
  if (!days.length) return 'Noch keine Abrechnungsdaten von LUOX gespeichert (Abgleich einschalten, „Jetzt abrufen“).';
  const n = (v, d = 2) => (v == null ? '–' : Number(v).toLocaleString('de-DE', { minimumFractionDigits: d, maximumFractionDigits: d }));
  const t = j.totals || {};
  const lines = [`${days.length} Tage: LUOX ${n(t.luoxFeedKwh, 1)} kWh / ${n(t.luoxRevenueEur)} € · DVhub ${n(t.dvhubExportKwh, 1)} kWh / ${n(t.dvhubRevenueEur)} €`];
  for (const d of days.slice(-7)) {
    lines.push(`${d.date}: LUOX ${n(d.luoxFeedKwh, 1)} kWh (${n(d.luoxRevenueEur)} €)${d.luoxPortalDayKwh != null ? `, Tagessumme ${n(d.luoxPortalDayKwh, 1)} kWh` : ''} · DVhub ${n(d.dvhubExportKwh, 1)} kWh (${n(d.dvhubRevenueEur)} €)`);
  }
  if (j.note) lines.push(j.note);
  return lines.join('\n');
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsLuox = { luoxTestText, luoxStateText, luoxSettlementText };
}

// Eine Sicherung kann mehrere GB groß sein: Nur ein gewöhnlicher Link zieht sie
// direkt auf die Platte, ohne sie im Browser zu puffern. Ein Link kann aber kein
// Token mitschicken, deshalb stellt die Box (mit Token) einen Link aus, der
// einmal und zwei Minuten lang gilt.
async function downloadDbBackup(scope, setMessage = () => {}) {
  const r = await tokenFetch(`/api/db/backup/ticket?scope=${encodeURIComponent(scope)}`, { method: 'POST' }, 'Datenbank herunterladen');
  const j = await r.json().catch(() => ({}));
  if (!r.ok || !j.ok || !j.url) {
    setMessage(tokenErrorText(j) || `Download nicht möglich: ${j.hint || j.detail || j.error || ('HTTP ' + r.status)}`, 'err');
    return;
  }
  const a = document.createElement('a');
  a.href = j.url;
  a.download = '';
  a.rel = 'noopener';
  document.body.appendChild(a);
  a.click();
  a.remove();
  setMessage('Der Download startet gleich. Bei einer großen Datenbank kann es etwas dauern, bis die ersten Daten kommen.', 'ok');
}

async function restoreDbBackup(file, setMessage) {
  // Erst ohne Datei fragen: Sonst liefe der ganze Upload, bevor das fehlende Token auffällt.
  const probe = await tokenFetch('/api/db/restore', { method: 'POST', headers: { 'content-type': 'application/octet-stream' } }, 'Datenbank wiederherstellen');
  const p = await probe.json().catch(() => ({}));
  if (p.error !== 'invalid_dump') {
    setMessage(tokenErrorText(p) || `Wiederherstellung nicht möglich: ${p.detail || p.error || ('HTTP ' + probe.status)}`, 'err');
    return;
  }
  setMessage(`Datenbank wird aus „${file.name}" wiederhergestellt — bitte warten und die Seite nicht schließen …`, 'warn');
  const r = await tokenFetch('/api/db/restore', {
    method: 'POST', headers: { 'content-type': 'application/octet-stream' }, body: file
  }, 'Datenbank wiederherstellen');
  const j = await r.json().catch(() => ({}));
  if (r.ok && j.ok) {
    const warn = j.ignoredErrors ? ` (${j.ignoredErrors} nicht-fatale Warnungen ignoriert)` : '';
    setMessage(`Datenbank wiederhergestellt${warn}. Bitte DVhub neu starten, damit alle Verbindungen frisch aufsetzen.`,
      j.ignoredErrors ? 'warn' : 'ok');
  } else {
    setMessage(tokenErrorText(j) || `Wiederherstellung fehlgeschlagen: ${j.error || ('HTTP ' + r.status)}`
      + (j.detail ? ' — ' + String(j.detail).slice(0, 200) : ''), 'err');
  }
}

function renderGroupActions(groupId) {
  const actions = GROUP_ACTIONS[groupId];
  if (!actions || !actions.length) return null;

  const wrap = document.createElement('div');
  wrap.className = 'sa-group-actions';

  const message = document.createElement('div');
  message.className = 'sa-group-actions-msg';
  message.hidden = true;

  const setMessage = (text, kind) => {
    message.hidden = false;
    message.style.whiteSpace = 'pre-line';
    const cls = kind === 'err' ? 'sa-text-err' : (kind === 'warn' ? 'sa-text-warn' : 'sa-text-ok');
    message.innerHTML = `<span class="${cls}"></span>`;
    message.firstChild.textContent = text;
  };

  const fileInput = document.createElement('input');
  fileInput.type = 'file';
  fileInput.accept = '.dump,application/octet-stream';
  fileInput.hidden = true;
  let pendingFileHandler = null;
  fileInput.addEventListener('change', (ev) => {
    const file = ev.target.files && ev.target.files[0];
    ev.target.value = '';           // erlaubt erneute Auswahl derselben Datei
    const handler = pendingFileHandler;
    pendingFileHandler = null;
    if (file && handler) handler(file);
  });
  const pickFile = (handler) => { pendingFileHandler = handler; fileInput.click(); };

  const row = document.createElement('div');
  row.className = 'sa-group-actions-row';
  for (const action of actions) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = action.danger ? 'btn btn-small btn-danger' : 'btn btn-ghost btn-small';
    btn.textContent = action.label;
    if (action.title) btn.title = action.title;
    btn.addEventListener('click', async () => {
      const original = btn.textContent;
      if (action.busyLabel) { btn.disabled = true; btn.textContent = action.busyLabel; }
      try {
        await action.run({ setMessage, pickFile, button: btn });
      } catch (error) {
        setMessage(`Fehlgeschlagen: ${error && error.message ? error.message : String(error)}`, 'err');
      } finally {
        btn.disabled = false;
        btn.textContent = original;
      }
    });
    row.appendChild(btn);
  }

  wrap.appendChild(row);
  wrap.appendChild(message);
  wrap.appendChild(fileInput);
  return wrap;
}

function renderGroupedCardsOb(mount, destination, destinationId) {
  for (const section of destination.sections) {
    for (const grp of section.groups || []) {
      const fields = (grp.fields || []).filter((f) =>
        f.type !== 'array' && isFieldVisible(f) && !HIDDEN_FIELD_PATHS.includes(f.path) && !isDuplicateOfPlantValue(f.path));
      const groupActions = renderGroupActions(grp.id);
      if (!fields.length && !groupActions) continue;

      const card = document.createElement('details');
      card.className = 'sa-cfg-card';
      card.dataset.group = grp.id;
      if (grp.openByDefault) card.open = true;

      const head = document.createElement('summary');
      head.className = 'sa-cfg-card-head';
      const title = document.createElement('span');
      title.className = 'sa-cfg-card-title';
      title.textContent = grp.label;
      head.appendChild(title);
      const count = document.createElement('span');
      count.className = 'sa-cfg-card-count';
      count.textContent = String(fields.length);
      head.appendChild(count);
      const chev = document.createElement('span');
      chev.className = 'sa-cfg-card-chev';
      chev.setAttribute('aria-hidden', 'true');
      head.appendChild(chev);
      card.appendChild(head);

      const body = document.createElement('div');
      body.className = 'sa-cfg-card-body';
      if (grp.description) {
        const desc = document.createElement('p');
        desc.className = 'sa-cfg-card-desc';
        desc.textContent = grp.description;
        body.appendChild(desc);
      }

      for (const field of fields) {
        const model = buildFieldRenderModel(field);
        const input = createConfigInput(field, model.value, model.inherited);
        const row = createConfigRow(field.label, input, { help: field.help });
        row.dataset.path = field.path;
        row.dataset.search = `${field.label} ${grp.label} ${field.help || ''} ${field.path}`.toLowerCase();
        if (field.path === 'forecast.pv.totalKwp') {
          // M34: Gesamt kWp und Inbetriebnahme nebeneinander (schmal untereinander).
          const pair = document.createElement('div');
          pair.className = 'sa-pair';
          pair.appendChild(row);
          pair.appendChild(renderPlantCommissioningRow());
          body.appendChild(pair);
        } else {
          body.appendChild(row);
        }
        if (field.path === 'userEnergyPricing.marketValueMode') body.insertBefore(renderPremiumPlantSummaryRow(), row);
        const note = fieldRuntimeNote(field.path);
        if (note) {
          const noteEl = document.createElement('p');
          noteEl.className = 'sa-field-note warn';
          noteEl.textContent = note;
          row.appendChild(noteEl);
        }
        const info = fieldInfoNote(field.path);
        if (info) {
          const infoEl = document.createElement('p');
          infoEl.className = 'sa-field-note' + (info.warn ? ' warn' : '');
          infoEl.dataset.infoNote = field.path;
          infoEl.textContent = info.text;
          row.appendChild(infoEl);
        }
        if (model.discovery && model.discovery.visible) {
          const discoveryRow = document.createElement('div');
          discoveryRow.className = 'sa-discovery-row';
          const discBtn = document.createElement('button');
          discBtn.type = 'button';
          discBtn.className = 'btn btn-ghost btn-small';
          discBtn.dataset.discoveryRun = field.path;
          discBtn.disabled = model.discovery.loading || !model.discovery.manufacturer;
          discBtn.textContent = model.discovery.loading ? 'Suche...' : model.discovery.actionLabel;
          discoveryRow.appendChild(discBtn);
          if (model.discovery.systems.length) {
            for (const system of model.discovery.systems) {
              const pickBtn = document.createElement('button');
              pickBtn.type = 'button';
              pickBtn.className = 'btn btn-ghost btn-small';
              pickBtn.dataset.discoveryFieldPath = field.path;
              pickBtn.dataset.discoverySelectSystem = system.id;
              pickBtn.textContent = formatDiscoveredSystemOption(system);
              if (system.id === model.discovery.selectedSystemId) pickBtn.classList.add('is-active');
              discoveryRow.appendChild(pickBtn);
            }
          }
          body.appendChild(discoveryRow);
        }
      }

      // Verweis zur passenden Stelle unter Integrationen (definition.groupLinks).
      const groupLink = definition?.groupLinks?.[grp.id];
      if (groupLink) {
        const link = document.createElement('a');
        link.className = 'sa-group-link';
        link.href = groupLink.href;
        link.textContent = groupLink.label;
        body.appendChild(link);
      }

      // Handlungen der Gruppe (z. B. Backup herunterladen / wiederherstellen)
      // ans Ende der Karte, unter die Einstellungen, zu denen sie gehören.
      if (groupActions) body.appendChild(groupActions);

      // Map picker if this group carries location fields (e.g. SMA-Standort).
      const locationField = fields.find((f) => f.path && f.path.endsWith('.location.latitude'));
      if (locationField) {
        const basePath = locationField.path.replace('.latitude', '');
        const mapRow = document.createElement('div');
        mapRow.className = 'sa-map-row';
        const mapBtn = document.createElement('button');
        mapBtn.type = 'button';
        mapBtn.className = 'btn btn-ghost btn-small';
        mapBtn.textContent = '\u{1F5FA}️ Auf Karte wählen';
        mapBtn.addEventListener('click', () => openLocationPicker(basePath));
        mapRow.appendChild(mapBtn);
        body.appendChild(mapRow);
      }

      card.appendChild(body);
      mount.appendChild(card);
    }

    // Section-level editors after the group cards.
    if (section.id === 'pricing') {
      mount.appendChild(renderPricingPeriodsEditor());
    }
    // Direkt unter den Akku-Grenzen, weil die Stufen den Kapazitätswert dort
    // ablösen, sobald mindestens eine gepflegt ist.
    if (section.id === 'schedule') {
      mount.appendChild(renderBatteryStagesEditor());
    }
    // Dachflächen immer anbieten (2026-10-18): der Editor hing an
    // forecast.pv.configLevel = 'detailed', für das es kein Feld gibt — ohne
    // Handeintrag in der config.json kam niemand an die Eingabe (Feldfall BIGGE).
    if (section.id === 'forecast') {
      mount.appendChild(renderForecastStringEditor());
    }
  }

  if (shouldRenderHistoryImportPanel(destinationId)) {
    mount.appendChild(renderHistoryImportPanel(destinationId));
  }
}

// ── Bereiche (Menüführung nach Aufgabe, definition.areas) ────────────────────
// Ein Bereich sammelt Gruppen aus allen Sektionen. Direkt sichtbar sind die
// `groups`, eingeklappt unter „Erweitert“ die `advanced`. Die Karten selbst
// zeichnet weiterhin renderGroupedCardsOb.
function collectSettingsGroupsById() {
  const byId = new Map();
  for (const section of definition?.sections || []) {
    const fields = getSettingsSectionFields(definition, section.id);
    for (const group of groupFields(fields)) byId.set(group.id, group);
  }
  return byId;
}

function renderAreaEditor(name) {
  if (name === 'pvPlants') return renderPvPlantsEditor();
  if (name === 'pricingPeriods') return renderPricingPeriodsEditor();
  if (name === 'batteryStages') return renderBatteryStagesEditor();
  if (name === 'forecastStrings') return renderForecastStringEditor();
  if (name === 'mispelChanges') return renderMispelChangesEditor();
  if (name === 'historyImport') return renderHistoryImportPanel('services');
  return null;
}

// ── Ein Wert, eine Stelle ───────────────────────────────────────────────────
// Der Standort steht unter „Meine Anlage“. Die Kleine Börsenautomatik hat ihn
// (für Sonnenauf- und -untergang) ein zweites Mal — der zweite Satz Felder
// erscheint nur, solange der Anlagen-Standort fehlt, und folgt ihm beim Speichern.
const SMA_LOCATION_DEFAULT = { latitude: 51.1657, longitude: 10.4515 };
// Vom Server: Hinweis „mit der Preisprognose Tage im Voraus planen“ samt
// Laufzeit-Schätzung für dieses Gerät (1.0.11, /api/price/outlook horizonHint).
let eosHorizonHint = null;
// Quelle und Stand der anzulegenden Werte (GET /api/config referenceData.applicableValues,
// 19.11.2026) — Hinweis unter „Quelle der anzulegenden Werte“.
let applicableValueStatus = null;
// Nach jedem Speichern neu laden (Codex b1afb66c, P3): Steuerzeitraum oder
// Preisprognose geändert → Hinweis neu oder weg; nur bei Änderung neu zeichnen.
function loadEosHorizonHint() {
  return apiFetch('/api/price/outlook').then((res) => res.json()).then((data) => {
    const next = data && data.horizonHint && data.horizonHint.text ? data.horizonHint : null;
    const changed = JSON.stringify(next) !== JSON.stringify(eosHorizonHint);
    eosHorizonHint = next;
    if (definition && changed) renderSettingsShell();
  }).catch(() => {});
}
// Was den anzulegenden Werten fehlt, nach dem gespeicherten Stand (wie der Server ihn rechnet).
function plantMissingForApplicableValues() {
  const plants = currentEffectiveConfig?.userEnergyPricing?.pvPlants;
  const list = Array.isArray(plants) ? plants : [];
  if (!list.some((p) => typeof p?.commissionedAt === 'string' && p.commissionedAt)) return 'commissioning';
  return list.some((p) => Number(p?.kwp) > 0) ? null : 'size';
}
// Info-Hinweis unter einem Feld (kein Warnhinweis): nur Text vom Server.
function fieldInfoNote(path) {
  if (path === 'manufacturer') {
    // Derselbe Hinweis wie im Einrichtungs-Assistenten (Text vom Server).
    const field = findFieldDefinition(path);
    const chosen = String(getVisibilityValue(path) || 'victron');
    return (field?.options || []).some((o) => o.value === chosen && o.beta) ? { text: field.betaHint, warn: true } : null;
  }
  if (path === 'referenceData.applicableValueSource') return applicableValueStatusText(applicableValueStatus, plantMissingForApplicableValues());
  if (!eosHorizonHint) return null;
  if (path === 'optimizer.eosControlHorizonMaxHours') return { text: eosHorizonHint.text, warn: eosHorizonHint.slow === true };
  if (path === 'optimizer.eosPredictionHours') {
    return { text: `Mit der Preisprognose reichen Preise hier bis etwa ${eosHorizonHint.targetHours} h voraus — Hinweis zur Rechenzeit beim Steuerzeitraum.`, warn: false };
  }
  return null;
}
// Vom Server: Akku-Werte der Anlage samt gemessenem Wirkungsgrad (falls vorhanden).
let plantBatteryInfo = null;
function loadPlantBatteryInfo() {
  return apiFetch('/api/schedule/automation/config').then((res) => res.json()).then((data) => {
    plantBatteryInfo = data && data.plantBattery ? data.plantBattery : null;
    if (definition) renderSettingsShell();
  }).catch(() => {});
}
function plantLocation(config) {
  const lat = Number(getPath(config, 'forecast.location.latitude'));
  const lon = Number(getPath(config, 'forecast.location.longitude'));
  const set = (v) => v !== null && v !== undefined && v !== '';
  if (!set(getPath(config, 'forecast.location.latitude')) || !set(getPath(config, 'forecast.location.longitude'))) return null;
  return Number.isFinite(lat) && Number.isFinite(lon) ? { latitude: lat, longitude: lon } : null;
}
function isDuplicateOfPlantValue(path) {
  // Akku: Kapazität und Entladeleistung stehen unter „Meine Anlage → Akku-Grenzen“
  // und gelten auch für die Automatik (resolvePlantBattery im Server).
  if (path === 'schedule.smallMarketAutomation.batteryCapacityKwh') return Number(getVisibilityValue('optimizer.batteryCapacityWh')) > 0;
  // Wirkungsgrad: sobald gemessen (wie für EOS), gilt der Messwert.
  if (path === 'schedule.smallMarketAutomation.inverterEfficiencyPct') return plantBatteryInfo?.efficiencyPct != null;
  if (path === 'schedule.smallMarketAutomation.maxDischargeW') {
    return Math.abs(Number(getVisibilityValue('optimizer.maxDischargeW'))) > 0 || Math.abs(Number(getVisibilityValue('optimizer.inverterMaxPowerW'))) > 0;
  }
  if (!path.startsWith('schedule.smallMarketAutomation.location.')) return false;
  return plantLocation(currentDraftConfig) !== null || plantLocation(currentEffectiveConfig) !== null;
}
// Beim Speichern: Standort der Automatik nachziehen, wenn der Anlagen-Standort
// in dieser Sitzung geändert wurde oder die Automatik noch den Werkswert hat.
function syncPlantLocation(next) {
  const plant = plantLocation(next);
  if (!plant) return next;
  const before = plantLocation(currentRawConfig);
  const smaLat = Number(getPath(next, 'schedule.smallMarketAutomation.location.latitude'));
  const smaLon = Number(getPath(next, 'schedule.smallMarketAutomation.location.longitude'));
  const smaUnset = !Number.isFinite(smaLat) || !Number.isFinite(smaLon)
    || getPath(next, 'schedule.smallMarketAutomation.location.latitude') === undefined
    || (smaLat === SMA_LOCATION_DEFAULT.latitude && smaLon === SMA_LOCATION_DEFAULT.longitude);
  const changed = !before || before.latitude !== plant.latitude || before.longitude !== plant.longitude;
  if (changed || smaUnset) {
    setPath(next, 'schedule.smallMarketAutomation.location.latitude', plant.latitude);
    setPath(next, 'schedule.smallMarketAutomation.location.longitude', plant.longitude);
  }
  return next;
}

// ── Betriebsart-Schalter (Aus · Kleine Börsenautomatik · EOS) ────────────────
// Liest und stellt drei Konfigurationswerte gemeinsam:
//   optimizer.enabled, optimizer.primarySource, schedule.smallMarketAutomation.enabled
// 'internal' = Optimierung an, aber mit dem eingebauten Planer statt EOS —
// keine eigene Stellung, wird nur angezeigt, bis jemand den Schalter bewegt.
function getOperatingMode() {
  const optimizerOn = getVisibilityValue('optimizer.enabled') === true;
  const smaOn = getVisibilityValue('schedule.smallMarketAutomation.enabled') === true;
  if (optimizerOn) {
    const source = getVisibilityValue('optimizer.primarySource') || 'internal';
    return { mode: source === 'eos' || source === 'best' ? 'eos' : 'internal', both: smaOn };
  }
  return { mode: smaOn ? 'sma' : 'off', both: false };
}

function setOperatingMode(mode) {
  syncRenderedFieldsToDraft();
  const next = clone(currentDraftConfig || {});
  setPath(next, 'optimizer.enabled', mode === 'eos');
  setPath(next, 'schedule.smallMarketAutomation.enabled', mode === 'sma');
  if (mode === 'eos') {
    setPath(next, 'optimizer.primarySource', 'eos');
    setPath(next, 'optimizer.eosProxy.enabled', true);
  }
  currentDraftConfig = next;
  renderSettingsShell();
}

function renderModeSwitch(area) {
  const def = area.modeSwitch;
  const { mode, both } = getOperatingMode();
  const wrap = document.createElement('section');
  wrap.className = 'sa-mode';
  const title = document.createElement('div');
  title.className = 'sa-mode-title';
  title.textContent = area.label || 'Betriebsart';
  wrap.appendChild(title);

  const track = document.createElement('div');
  track.className = 'sa-mode-track';
  track.setAttribute('role', 'radiogroup');
  track.setAttribute('aria-label', area.label || 'Betriebsart');
  const shown = mode === 'internal' ? 'eos' : mode;
  track.dataset.pos = String(Math.max(0, def.positions.findIndex((p) => p.id === shown)));
  const thumb = document.createElement('span');
  thumb.className = 'sa-mode-thumb';
  thumb.setAttribute('aria-hidden', 'true');
  track.appendChild(thumb);
  for (const pos of def.positions) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'sa-mode-pos' + (pos.id === shown ? ' is-active' : '');
    btn.setAttribute('role', 'radio');
    btn.setAttribute('aria-checked', pos.id === shown ? 'true' : 'false');
    btn.dataset.mode = pos.id;
    btn.textContent = pos.label;
    btn.addEventListener('click', () => { if (pos.id !== mode) setOperatingMode(pos.id); });
    track.appendChild(btn);
  }
  wrap.appendChild(track);

  const text = document.createElement('p');
  text.className = 'sa-mode-text';
  text.textContent = (def.positions.find((p) => p.id === shown) || {}).text || '';
  wrap.appendChild(text);

  const notes = [];
  if (mode === 'internal') notes.push('Zurzeit plant der eingebaute Planer, nicht EOS. Ein Klick auf „EOS“ stellt auf den EOS-Optimierer um.');
  if (both) notes.push('Zusätzlich ist die Kleine Börsenautomatik eingeschaltet. Ein Klick auf eine Stellung räumt das auf — es gilt dann nur noch die gewählte Betriebsart.');
  for (const line of notes) {
    const note = document.createElement('p');
    note.className = 'sa-mode-note';
    note.textContent = line;
    wrap.appendChild(note);
  }
  return wrap;
}

// Karten der gewählten Betriebsart hervorheben und öffnen, die der anderen
// abblenden. Nichts wird versteckt: wer umstellen will, sieht vorher, was ihn erwartet.
function markModeCards(mount, area, firstRender) {
  const groups = area.modeSwitch.groups || {};
  const { mode } = getOperatingMode();
  const active = mode === 'internal' ? 'eos' : mode;
  const labelOf = (id) => (area.modeSwitch.positions.find((p) => p.id === id) || {}).label || id;
  for (const [modeId, ids] of Object.entries(groups)) {
    for (const id of ids) {
      const card = mount.querySelector('.sa-cfg-card[data-group="' + id + '"]');
      if (!card) continue;
      const isActive = modeId === active;
      card.classList.add(isActive ? 'sa-mode-on' : 'sa-mode-dim');
      const badge = document.createElement('span');
      badge.className = 'sa-mode-badge';
      badge.textContent = isActive ? 'aktiv' : 'nur bei „' + labelOf(modeId) + '“';
      const head = card.querySelector('.sa-cfg-card-head');
      head.insertBefore(badge, head.querySelector('.sa-cfg-card-count'));
      if (firstRender || mount.dataset.lastMode !== active) card.open = isActive;
    }
  }
  mount.dataset.lastMode = active;
}

function renderAreaGrid(area) {
  const mount = document.getElementById('areaGrid-' + area.id);
  if (!mount) return;
  // Offene Karten und „Erweitert“ über ein Neuzeichnen hinweg merken.
  const openCards = new Set([...mount.querySelectorAll('details.sa-cfg-card[open]')].map((c) => c.dataset.group));
  const advancedWasOpen = !!mount.querySelector('details.sa-advanced[open]');
  const firstRender = mount.dataset.rendered !== '1';
  mount.innerHTML = '';
  mount.dataset.rendered = '1';
  const sub = document.getElementById('areaSub-' + area.id);
  if (sub) sub.textContent = area.description || '';

  const byId = collectSettingsGroupsById();
  const pick = (ids) => (ids || []).map((id) => byId.get(id)).filter(Boolean);
  const main = pick(area.groups).map((group, index) => ({
    ...group,
    // Erste Anzeige: alles Wichtige eines Bereichs steht offen (höchstens zwei
    // Klappstufen: Bereich → „Erweitert“). Danach gilt, was der Nutzer auf- oder zuklappt.
    openByDefault: firstRender ? true : openCards.has(group.id)
  }));
  if (area.modeSwitch) mount.appendChild(renderModeSwitch(area));
  renderGroupedCardsOb(mount, { sections: [{ id: 'area-' + area.id, groups: main }] }, area.id);
  if (area.modeSwitch) markModeCards(mount, area, firstRender);
  for (const name of area.editors || []) {
    const editor = renderAreaEditor(name);
    if (!editor) continue;
    // Die Anlagenliste gehört direkt unter die Karte „PV-Anlage“ (M34).
    const pvCard = name === 'pvPlants' ? mount.querySelector('.sa-cfg-card[data-group="pv"]') : null;
    if (pvCard) pvCard.after(editor);
    else mount.appendChild(editor);
  }

  const advanced = pick(area.advanced).map((group) => ({ ...group, openByDefault: openCards.has(group.id) }));
  if (advanced.length) {
    const inner = document.createElement('div');
    inner.className = 'config-grid sa-advanced-grid';
    renderGroupedCardsOb(inner, { sections: [{ id: 'area-' + area.id + '-advanced', groups: advanced }] }, area.id);
    if (inner.children.length) {
      const wrap = document.createElement('details');
      wrap.className = 'sa-advanced';
      wrap.open = advancedWasOpen;
      const head = document.createElement('summary');
      head.className = 'sa-advanced-head';
      const title = document.createElement('span');
      title.className = 'sa-advanced-title';
      title.textContent = 'Erweitert';
      const hint = document.createElement('span');
      hint.className = 'sa-advanced-hint';
      hint.textContent = [...inner.querySelectorAll('.sa-cfg-card-title')].map((t) => t.textContent).join(' · ');
      head.appendChild(title);
      head.appendChild(hint);
      wrap.appendChild(head);
      wrap.appendChild(inner);
      mount.appendChild(wrap);
    }
  }

  if (area.id === 'shares') {
    // Die beiden Fern-Support-Karten gehören zusammen: Voreinstellungen direkt
    // hinter die Karte, mit der der Tunnel geöffnet wird.
    const extra = document.getElementById('areaExtra-shares');
    const supportCard = mount.querySelector('.sa-cfg-card[data-group="support"]');
    if (extra && supportCard) supportCard.open = true;
  }

  if (area.id === 'plant' && commissioningFocusUntil > Date.now()) {
    const input = mount.querySelector('#plantCommissionedAt');
    if (input) {
      for (let el = input.parentElement; el && el !== mount; el = el.parentElement) if (el.tagName === 'DETAILS') el.open = true;
      input.focus?.({ preventScroll: true });
    }
  }

  if (!mount.children.length) {
    const empty = document.createElement('p');
    empty.className = 'sa-area-empty';
    empty.textContent = 'Für die aktuelle Konfiguration gibt es hier nichts einzustellen.';
    mount.appendChild(empty);
  }
}

// ── Suche über alle Bereiche ────────────────────────────────────────────────
function openSettingsField(path) {
  const row = [...document.querySelectorAll('.sa-area-grid .config-row')].find((r) => r.dataset.path === path);
  if (!row) return;
  const panel = row.closest('.settings-tab-panel');
  const tab = panel && document.querySelector('.settings-tab[data-tab="' + panel.id.replace('tab-', '') + '"]');
  if (tab && !tab.classList.contains('is-active')) tab.click();
  for (let el = row.parentElement; el && el !== panel; el = el.parentElement) {
    if (el.tagName === 'DETAILS') el.open = true;
  }
  const results = document.getElementById('settingsSearchResults');
  if (results) results.hidden = true;
  setTimeout(() => {
    row.scrollIntoView({ block: 'center', behavior: 'smooth' });
    row.classList.add('sa-row-found');
    setTimeout(() => row.classList.remove('sa-row-found'), 2600);
  }, 60);
}

function applySettingsSearch() {
  const input = document.getElementById('settingsSearch');
  const results = document.getElementById('settingsSearchResults');
  if (!input || !results) return;
  const words = input.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
  results.innerHTML = '';
  if (!words.length || words.join('').length < 2) { results.hidden = true; return; }
  const hits = [...document.querySelectorAll('.sa-area-grid .config-row')]
    .filter((row) => row.dataset.search && words.every((w) => row.dataset.search.includes(w)))
    .slice(0, 30);
  const head = document.createElement('div');
  head.className = 'sa-search-head';
  head.textContent = hits.length ? `${hits.length === 30 ? 'Die ersten 30' : hits.length} Treffer` : 'Kein Treffer — die Suche findet nur Einstellungen, die zur aktuellen Konfiguration passen.';
  results.appendChild(head);
  for (const row of hits) {
    const panel = row.closest('.settings-tab-panel');
    const card = row.closest('.sa-cfg-card');
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'sa-search-hit';
    const where = document.createElement('span');
    where.className = 'sa-search-where';
    where.textContent = [panel?.querySelector('.sa-section-head h2')?.textContent, row.closest('.sa-advanced') ? 'Erweitert' : null,
      card?.querySelector('.sa-cfg-card-title')?.textContent].filter(Boolean).join(' › ');
    const what = document.createElement('span');
    what.className = 'sa-search-what';
    what.textContent = row.querySelector('.config-row-label')?.firstChild?.textContent || row.dataset.path;
    btn.appendChild(what);
    btn.appendChild(where);
    btn.addEventListener('click', () => openSettingsField(row.dataset.path));
    results.appendChild(btn);
  }
  results.hidden = false;
}

function buildHistoryImportSummary(status) {
  if (!status) return 'Status wird geladen...';
  if (!status.enabled) return 'VRM-Backfill ist derzeit deaktiviert.';
  if (!status.ready) return 'VRM-Zugang ist noch nicht vollständig konfiguriert.';
  return `VRM verbunden für Portal ${escapeHtml(status.vrmPortalId || '-')}. Historischer Nachimport ist bereit.`;
}

function renderHistoryImportPanel(destinationId) {
  const panel = document.createElement('section');
  panel.className = 'config-group config-group--full';
  panel.dataset.accent = 'yellow';

  const actionState = buildHistoryImportActionState({
    destinationId,
    status: currentHistoryImportStatus,
    form: historyImportFormState,
    busy: historyImportBusy
  });
  const backfillState = buildHistoryBackfillActionState({
    destinationId,
    status: currentHistoryImportStatus,
    busy: historyImportBusy
  });

  panel.innerHTML = `
    <div class="config-group-kicker" data-accent="yellow">VRM Backfill</div>
    <div class="config-banner sa-banner-inline ${currentHistoryImportStatus?.ready ? 'ok' : 'warn'}">
      ${buildHistoryImportSummary(currentHistoryImportStatus)}
    </div>
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('telemetry.historyImport.provider', 'Import Quelle')}</span>
        <strong class="config-row-value">VRM Portal</strong>
      </div>
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('telemetry.historyImport.vrmPortalId', 'VRM-Portal-ID oder Site-ID')}</span>
        <strong class="config-row-value">${escapeHtml(currentHistoryImportStatus?.vrmPortalId || '-')}</strong>
      </div>
    </div>
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">Von</span>
        <input id="historyImportStart" type="datetime-local" class="config-input sa-w-datetime" value="${historyImportFormState.start || ''}" />
      </div>
      <div class="config-row">
        <span class="config-row-label">Bis</span>
        <input id="historyImportEnd" type="datetime-local" class="config-input sa-w-datetime" value="${historyImportFormState.end || ''}" />
      </div>
    </div>
    <div class="config-row">
      <span class="config-row-label">Intervall</span>
      <strong class="config-row-value">15 Minuten</strong>
    </div>
    <div class="sa-actions">
      <button id="historyImportBtn" type="button" class="btn btn-primary btn-small" ${actionState.disabled ? 'disabled' : ''}>
        ${historyImportBusy ? 'VRM-Job läuft...' : 'VRM-Historie importieren'}
      </button>
      <button id="historyBackfillBtn" type="button" class="btn btn-ghost btn-small" ${backfillState.disabled ? 'disabled' : ''}>
        ${historyImportBusy ? 'VRM-Job läuft...' : 'VRM-Backfill starten'}
      </button>
    </div>
    <p class="sa-help-tight">
      ${actionState.reason || backfillState.reason || 'Importiert einen expliziten Zeitraum oder startet einen automatischen VRM-Backfill.'}
    </p>
    <div id="historyImportResult" class="config-banner sa-banner-inline-bottom ${currentHistoryImportResult?.ok ? 'ok' : currentHistoryImportResult?.error ? 'error' : 'info'}">
      ${formatHistoryImportResult(currentHistoryImportResult)}
    </div>
  `;

  bindHistoryImportControls(panel);
  return panel;
}

function syncHistoryImportForm(panel) {
  historyImportFormState = {
    start: panel.querySelector('#historyImportStart')?.value || '',
    end: panel.querySelector('#historyImportEnd')?.value || ''
  };
}

function updatePricingPeriodField(periodId, path, value) {
  pricingPeriodsDraft = pricingPeriodsDraft.map((period) => {
    if (period.id !== periodId) return period;
    const next = clone(period);
    setPath(next, path, value);
    return next;
  });
}

// Ein Datumsfeld meldet „change" schon, sobald beim Tippen ein gültiges Datum
// dasteht — beim Jahr also nach der ersten Ziffer (0002). Das Neuzeichnen riss
// dann die Eingabe ab (Issue #18). Datumsfelder werden deshalb erst beim
// Verlassen oder mit Enter übernommen; alle anderen Felder wie bisher.
function onDraftFieldCommit(input, commit) {
  if (input.type !== 'date') {
    input.addEventListener('change', commit);
    return;
  }
  let committed = input.value;
  const commitIfChanged = () => {
    if (input.value === committed) return;
    committed = input.value;
    commit();
  };
  input.addEventListener('blur', commitIfChanged);
  input.addEventListener('keydown', (event) => { if (event.key === 'Enter') commitIfChanged(); });
}

function updatePvPlantField(plantId, path, value) {
  pvPlantState = { ...pvPlantState, dirty: true, list: pvPlantState.list.map((plant) => {
    if (plant.id !== plantId) return plant;
    const next = clone(plant);
    setPath(next, path, value);
    return next;
  }) };
}

function updateBatteryStageField(stageId, path, value) {
  batteryStagesDraft = batteryStagesDraft.map((stage) => {
    if (stage.id !== stageId) return stage;
    const next = clone(stage);
    setPath(next, path, value);
    return next;
  });
}

// ── MiSpeL-Rumpfjahre ────────────────────────────────────────────────────────
// Jede bestimmungsrelevante Änderung teilt das Kalenderjahr (Anlage 2,
// Abschnitt 9); der Tag der Änderung zählt zum Rumpfjahr davor. kWp/Speicher
// gelten NACH der Änderung (leer = unverändert bzw. aus den Akku-Ausbaustufen).
function mispelOptionOn() {
  const mode = getVisibilityValue('optimizer.mispel.mode');
  return mode === 'pauschal' || mode === 'abgrenzung';
}

function serializeMispelChanges(list = []) {
  const num = (v) => (v === '' || v === null || v === undefined ? null : Number(v));
  return list.map((c) => ({ date: String(c.date || ''), label: String(c.label || ''), kwp: num(c.kwp), storageKwh: num(c.storageKwh) }));
}

function validateMispelChanges(list = []) {
  const messages = [];
  const seen = new Set();
  list.forEach((c, i) => {
    const name = `Rumpfjahr ${i + 1}`;
    if (!/^\d{4}-\d{2}-\d{2}$/.test(String(c?.date || ''))) messages.push(`${name}: Datum der Änderung fehlt.`);
    else if (seen.has(c.date)) messages.push(`${name}: Am ${c.date} steht schon eine Änderung.`);
    seen.add(c?.date);
    for (const [key, label] of [['kwp', 'kWp'], ['storageKwh', 'Speicher']]) {
      const v = c?.[key];
      if (v !== '' && v !== null && v !== undefined && !(Number(v) > 0)) messages.push(`${name}: ${label} muss größer als 0 sein oder leer bleiben.`);
    }
  });
  return { valid: messages.length === 0, messages };
}

// Akku-Ausbaustufen ab dem Start der Option, die noch nicht als Änderung
// eingetragen sind — eine Speichererweiterung ist bestimmungsrelevant. Der Tag
// VOR der neuen Stufe ist der letzte Tag des alten Rumpfjahres.
function mispelStageSuggestions(stages = batteryStagesDraft, changes = mispelChangesDraft, startDate = getVisibilityValue('optimizer.mispel.startDate')) {
  const have = new Set(changes.map((c) => c.date));
  return (stages || [])
    .filter((st) => st && /^\d{4}-\d{2}-\d{2}$/.test(String(st.startDate || '')))
    .map((st) => {
      const d = new Date(`${st.startDate}T00:00:00Z`);
      d.setUTCDate(d.getUTCDate() - 1);
      return { date: d.toISOString().slice(0, 10), stage: st };
    })
    .filter((x) => (!startDate || x.date >= startDate) && !have.has(x.date));
}

function renderMispelChangesEditor() {
  if (!mispelOptionOn()) return null;
  const section = document.createElement('section');
  section.className = 'config-group config-group--full';
  section.dataset.accent = 'yellow';
  const validation = mispelChangesValidation.length
    ? `<div class="config-banner error">${mispelChangesValidation.map((m) => `<div>${escapeHtml(m)}</div>`).join('')}</div>`
    : '';
  const suggestions = mispelStageSuggestions();
  const kwhOf = (st) => Number(st?.capacityKwh ?? (Number(st?.capacityWh) / 1000));
  section.innerHTML = `
    <div class="config-group-kicker" data-accent="yellow">MiSpeL — Rumpfjahre</div>
    <div class="svc-meta">Jede Änderung an Speicher, Solaranlage, Ladepunkt, Messkonzept oder Zuordnung teilt das Kalenderjahr in Rumpfjahre mit eigenen Grenzen. Der Tag der Änderung zählt zum Rumpfjahr davor. Im ersten Jahr beginnt das Rumpfjahr mit „MiSpeL-Option gilt seit“. Die Auswertung steht in der Historie.</div>
    ${validation}
    ${suggestions.length ? `<div class="config-banner info">${suggestions.map((x) => `<div>Akku-Ausbaustufe ab ${escapeHtml(x.stage.startDate)}${Number.isFinite(kwhOf(x.stage)) ? ` (${escapeHtml(String(kwhOf(x.stage)))} kWh)` : ''} ist noch kein Rumpfjahr. <button type="button" class="btn btn-ghost btn-small" data-mispel-adopt="${escapeHtml(x.date)}" data-mispel-adopt-kwh="${escapeHtml(String(kwhOf(x.stage) || ''))}">Als Änderung am ${escapeHtml(x.date)} übernehmen</button></div>`).join('')}</div>` : ''}
    ${mispelChangesDraft.map((c, i) => `
      <div class="sa-divider-top">
        <div class="config-row-grid">
          <div class="config-row"><span class="config-row-label">Datum der Änderung</span>
            <input class="config-input sa-w-date" type="date" data-mispel-index="${i}" data-mispel-path="date" value="${escapeHtml(c.date || '')}" /></div>
          <div class="config-row"><span class="config-row-label">Was wurde geändert?</span>
            <input class="config-input sa-w-label" type="text" maxlength="80" data-mispel-index="${i}" data-mispel-path="label" value="${escapeHtml(c.label || '')}" placeholder="z. B. Speicher erweitert" /></div>
        </div>
        <div class="config-row-grid">
          <div class="config-row"><span class="config-row-label">PV danach (kWp, leer = gleich)</span>
            <input class="config-input sa-w-num" type="number" min="0" step="0.01" data-mispel-index="${i}" data-mispel-path="kwp" value="${escapeHtml(c.kwp ?? '')}" /></div>
          <div class="config-row"><span class="config-row-label">Speicher danach (kWh, leer = aus Ausbaustufen)</span>
            <input class="config-input sa-w-num" type="number" min="0" step="0.1" data-mispel-index="${i}" data-mispel-path="storageKwh" value="${escapeHtml(c.storageKwh ?? '')}" /></div>
        </div>
        <button type="button" class="btn btn-ghost btn-small" data-mispel-remove="${i}">Entfernen</button>
      </div>`).join('')}
    <div class="sa-pad"><button type="button" id="addMispelChangeBtn" class="btn btn-ghost btn-small">+ Rumpfjahr (Änderung) anlegen</button></div>
  `;
  // Liste in den Entwurf spiegeln, damit die Speichern-Leiste die Änderung
  // anzeigt (updateSaveBar vergleicht currentDraftConfig, Codex 2026-10-18).
  const rerender = () => {
    mispelChangesValidation = [];
    currentDraftConfig.optimizer = currentDraftConfig.optimizer || {};
    currentDraftConfig.optimizer.mispel = currentDraftConfig.optimizer.mispel || {};
    currentDraftConfig.optimizer.mispel.changes = serializeMispelChanges(mispelChangesDraft);
    renderSettingsShell();
    updateSaveBar();
  };
  section.querySelector('#addMispelChangeBtn')?.addEventListener('click', () => {
    mispelChangesDraft = [...mispelChangesDraft, { date: '', label: '', kwp: null, storageKwh: null }];
    rerender();
  });
  section.querySelectorAll('[data-mispel-remove]').forEach((b) => b.addEventListener('click', () => {
    mispelChangesDraft = mispelChangesDraft.filter((_, i) => i !== Number(b.dataset.mispelRemove));
    rerender();
  }));
  section.querySelectorAll('[data-mispel-adopt]').forEach((b) => b.addEventListener('click', () => {
    // Speicher leer lassen: der Rechner nimmt dann die Ausbaustufe (nutzbare kWh);
    // wer die installierte Kapazität kennt, trägt sie ein.
    mispelChangesDraft = [...mispelChangesDraft, { date: b.dataset.mispelAdopt, label: 'Speicher geändert', kwp: null, storageKwh: null }]
      .sort((a, c) => String(a.date).localeCompare(String(c.date)));
    rerender();
  }));
  section.querySelectorAll('[data-mispel-index][data-mispel-path]').forEach((input) => {
    onDraftFieldCommit(input, () => {
      const i = Number(input.dataset.mispelIndex);
      mispelChangesDraft = mispelChangesDraft.map((c, k) => (k === i ? { ...c, [input.dataset.mispelPath]: input.value } : c));
      rerender();
    });
  });
  return section;
}

function renderBatteryStagesEditor() {
  const section = document.createElement('section');
  section.className = 'config-group config-group--full';
  section.dataset.accent = 'teal';
  const validation = batteryStagesValidation.length
    ? `<div class="config-banner error">${batteryStagesValidation.map((message) => `<div>${escapeHtml(message)}</div>`).join('')}</div>`
    : '<div class="config-banner info">Ohne Ausbaustufen rechnet die Historie jeden vergangenen Tag mit der HEUTIGEN Akkugröße — nach einem Ausbau stimmen alle früheren Zyklenwerte nicht mehr. Mit Stufen bleibt jeder Tag bei der Kapazität, die damals verbaut war. Ein Rückbau ist dieselbe Eingabe mit kleinerem Wert.</div>';
  section.innerHTML = buildBatteryStagesEditorMarkup({
    stages: batteryStagesDraft,
    validationHtml: validation
  });

  section.querySelector('#addBatteryStageBtn')?.addEventListener('click', () => {
    batteryStagesDraft = addBatteryStage(batteryStagesDraft);
    batteryStagesValidation = [];
    renderSettingsShell();
  });

  section.querySelectorAll('[data-remove-battery-stage]').forEach((button) => {
    button.addEventListener('click', () => {
      batteryStagesDraft = removeBatteryStage(batteryStagesDraft, button.dataset.removeBatteryStage);
      batteryStagesValidation = [];
      renderSettingsShell();
    });
  });

  section.querySelectorAll('[data-battery-stage-id][data-battery-stage-path]').forEach((input) => {
    onDraftFieldCommit(input, () => {
      updateBatteryStageField(input.dataset.batteryStageId, input.dataset.batteryStagePath, input.value);
      batteryStagesValidation = [];
      renderSettingsShell();
    });
  });

  return section;
}

function renderPvPlantsEditor() {
  // Nur bei festen oder mehreren Anlagen; sonst steht das eine Datumsfeld in der Karte „PV-Anlage“.
  if (pvPlantModeOf(pvPlantState) !== 'list') return null;
  const section = document.createElement('section');
  section.className = 'config-group config-group--full';
  section.dataset.accent = 'purple';
  section.id = 'pvPlantsEditor';
  const st = pvPlantState;
  const banners = [];
  if (pvPlantsValidation.length) {
    banners.push(`<div class="config-banner error">${pvPlantsValidation.map((message) => `<div>${escapeHtml(message)}</div>`).join('')}</div>`);
  }
  if (st.locked && st.lockReason === 'legacy_changed') {
    const kwpList = (plants) => (plants || []).map((p) => `${escapeHtml(String(p.kwp ?? '?'))} kWp ab ${escapeHtml(p.commissionedAt || '?')}`).join(', ') || 'keine';
    banners.push(`<div class="config-banner warn" id="pvPlantsLegacyQuestion">
      <div>Die Anlagenliste wurde in einer älteren DVhub-Version geändert. Bis zu deiner Antwort gilt diese Liste.</div>
      <div>Liste: ${kwpList(st.rawPvPlants)} · gespeicherte Anlagen: ${linkedPlantOfSet(st.set) ? 'mit „Meine Anlage“ verknüpft' : kwpList(st.set?.plants)}</div>
      <div class="sa-pad-tight"><button class="btn btn-ghost btn-small" type="button" data-pv-action="use-list">Liste verwenden</button>
      <button class="btn btn-ghost btn-small" type="button" data-pv-action="use-set">Gespeicherte Anlagen verwenden</button></div>
    </div>`);
  } else if (st.locked) {
    banners.push('<div class="config-banner warn">Die gespeicherten Anlagen dieser Version sind ungültig und bleiben unverändert in der Datei. Es gilt die Liste unten.</div>');
  } else if (!pvPlantsValidation.length) {
    banners.push('<div class="config-banner info">Mehrere PV-Anlagen werden über Leistung und Inbetriebnahme für die Marktprämie gewichtet.</div>');
  }
  // T-LICENSE-KWP-GATING Increment 4: nicht-blockierende Lizenz-kWp-Warnung.
  const capWarning = pvPlantsLicenseCapWarning(st.list, (typeof window !== 'undefined' ? window._licenseStateCache : null));
  if (capWarning) banners.push(`<div class="config-banner warn">${escapeHtml(capWarning)}</div>`);
  const size = draftPlantSizeKwp(currentDraftConfigWithStrings());
  const fmt = (v) => Number(v).toLocaleString('de-DE', { maximumFractionDigits: 2 });
  const linkHtml = canLinkPvPlant(st, size)
    ? `<div class="sa-pad"><button class="btn btn-ghost btn-small" type="button" data-pv-action="link">Aus Meine Anlage übernehmen</button>
       <p class="sa-field-note">Die Anlage nimmt dann immer die Größe aus „Gesamt kWp“: ${escapeHtml(fmt(st.list[0].kwp))} kWp → ${escapeHtml(fmt(size))} kWp. Das Datum bleibt.</p></div>`
    : '';
  section.innerHTML = buildMarketPremiumEditorMarkup({ plants: st.list, validationHtml: banners.join(''), linkHtml });

  section.querySelector('#addPvPlantBtn')?.addEventListener('click', () => {
    pvPlantState = { ...pvPlantState, dirty: true, list: addPvPlant(pvPlantState.list) };
    pvPlantsValidation = [];
    renderSettingsShell();
  });
  section.querySelectorAll('[data-remove-pv-plant]').forEach((button) => {
    button.addEventListener('click', () => {
      pvPlantState = { ...pvPlantState, dirty: true, list: removePvPlant(pvPlantState.list, button.dataset.removePvPlant) };
      pvPlantsValidation = [];
      renderSettingsShell();
    });
  });
  section.querySelectorAll('[data-pv-plant-id][data-pv-plant-path]').forEach((input) => {
    onDraftFieldCommit(input, () => {
      updatePvPlantField(input.dataset.pvPlantId, input.dataset.pvPlantPath, input.value);
      pvPlantsValidation = [];
      renderSettingsShell();
    });
  });
  section.querySelectorAll('[data-pv-action]').forEach((button) => {
    button.addEventListener('click', () => handlePvPlantAction(button.dataset.pvAction));
  });
  return section;
}

// Entwurf mit den gerade bearbeiteten Dachflächen (die Größe hängt an ihnen).
function currentDraftConfigWithStrings() {
  const cfg = clone(currentDraftConfig || {});
  cfg.forecast = cfg.forecast || {};
  cfg.forecast.pv = { ...(cfg.forecast.pv || {}), strings: clone(forecastStringsDraft || []) };
  return cfg;
}

function handlePvPlantAction(action) {
  const size = draftPlantSizeKwp(currentDraftConfigWithStrings());
  const st = pvPlantState;
  if (action === 'link' && canLinkPvPlant(st, size)) pvPlantState = linkPvPlantFromList(st, size);
  else if (action === 'more') pvPlantState = splitPvPlants(st, linkedPlantOfSet(st.set)?.confirmedKwp ?? size ?? '');
  else if (action === 'correction') pvPlantState = { ...st, sizeAnswer: 'correction' };
  else if (action === 'extension' && pvSizeChangeOf(st, size)) {
    const change = pvSizeChangeOf(st, size);
    const added = Math.round((change.currentKwp - change.confirmedKwp) * 100) / 100;
    pvPlantState = splitPvPlants(st, change.confirmedKwp, added > 0 ? added : '');
  } else if (action === 'use-list') pvPlantState = { ...st, set: undefined, locked: false, lockReason: null, listTarget: 'legacy' };
  else if (action === 'use-set' && st.set !== undefined) {
    const set = { ...clone(st.set), legacy: clone(st.rawPvPlants) };
    const linked = linkedPlantOfSet(set);
    pvPlantState = {
      ...st, set, locked: false, lockReason: null,
      listTarget: linked ? 'legacy' : 'set',
      list: linked ? [] : deserializePvPlants(set.plants),
      linkedDate: linked?.commissionedAt || ''
    };
  } else return;
  pvPlantState = { ...pvPlantState, dirty: true };
  pvPlantsValidation = [];
  renderSettingsShell();
  if (action === 'more' || action === 'extension') setTimeout(() => jumpToCommissioning(), 0);
}

/** Datumsfeld (oder bei mehreren Anlagen die Liste) unter „Meine Anlage → PV-Anlage“, direkt bei „Gesamt kWp“. */
function renderPlantCommissioningRow() {
  const st = pvPlantState;
  const mode = pvPlantModeOf(st);
  const wrap = document.createElement('div');
  wrap.className = 'sa-pv-commissioning';
  if (mode === 'list') {
    const row = createConfigRow('Inbetriebnahme', `${st.list.length} PV-Anlage${st.list.length === 1 ? '' : 'n'} mit eigener Inbetriebnahme, siehe Liste unten`);
    row.dataset.path = 'plant.inbetriebnahme';
    row.dataset.search = 'inbetriebnahme datum marktprämie marktstammdatenregister einspeisevergütung negative preise pv-anlage zubau';
    row.id = 'plantCommissioningRow';
    wrap.appendChild(row);
    return wrap;
  }
  const input = document.createElement('input');
  input.type = 'date';
  input.id = 'plantCommissionedAt';
  input.className = 'config-input sa-w-date';
  input.value = st.linkedDate || '';
  input.addEventListener('change', () => {
    pvPlantState = { ...pvPlantState, linkedDate: input.value, dirty: true };
    pvPlantsValidation = [];
    updateSaveBar();
  });
  const row = createConfigRow('Inbetriebnahme (freiwillig)', input);
  row.dataset.path = 'plant.inbetriebnahme';
  row.dataset.search = 'inbetriebnahme datum marktprämie marktstammdatenregister einspeisevergütung negative preise pv-anlage zubau';
  row.id = 'plantCommissioningRow';
  const help = document.createElement('p');
  help.className = 'sa-field-note';
  help.textContent = 'Steht im Marktstammdatenregister. DVhub braucht das Datum z. B. für Marktprämie, Einspeisevergütung und die Regel bei negativen Preisen.';
  row.appendChild(help);
  for (const message of pvPlantsValidation) {
    const el = document.createElement('p');
    el.className = 'sa-field-note warn';
    el.textContent = message;
    row.appendChild(el);
  }
  const linked = linkedPlantOfSet(st.set);
  if (linked && Object.keys(plantExtras(linked)).length) {
    const el = document.createElement('p');
    el.className = 'sa-field-note';
    el.textContent = 'Wird das Datum gelöscht, entfallen auch Neigung, Ausrichtung und Verschattung, die zu dieser Anlage gespeichert sind.';
    row.appendChild(el);
  }
  const sizeChange = pvSizeChangeOf(st, draftPlantSizeKwp(currentDraftConfigWithStrings()));
  if (sizeChange && st.sizeAnswer !== 'correction') {
    const fmt = (v) => Number(v).toLocaleString('de-DE', { maximumFractionDigits: 2 });
    const q = document.createElement('div');
    q.className = 'sa-field-note warn';
    q.id = 'pvPlantSizeQuestion';
    const grew = sizeChange.currentKwp > sizeChange.confirmedKwp;
    q.textContent = grew
      ? `${fmt(sizeChange.confirmedKwp)} → ${fmt(sizeChange.currentKwp)} kWp: Ist das ein Zubau mit eigener Inbetriebnahme? Bis dahin rechnet die Marktprämie mit ${fmt(sizeChange.confirmedKwp)} kWp.`
      : `${fmt(sizeChange.confirmedKwp)} → ${fmt(sizeChange.currentKwp)} kWp: Bitte bestätigen, dass die neue Größe stimmt. Bis dahin rechnet die Marktprämie mit ${fmt(sizeChange.confirmedKwp)} kWp.`;
    const buttons = document.createElement('div');
    buttons.className = 'sa-pad-tight';
    const add = (action, label) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'btn btn-ghost btn-small';
      b.dataset.pvAction = action;
      b.textContent = label;
      b.addEventListener('click', () => handlePvPlantAction(action));
      buttons.appendChild(b);
    };
    if (grew) add('extension', 'Ja, Zubau');
    add('correction', grew ? 'Nein, nur korrigiert' : 'Ja, Größe stimmt');
    q.appendChild(buttons);
    row.appendChild(q);
  } else if (sizeChange && st.sizeAnswer === 'correction') {
    const el = document.createElement('p');
    el.className = 'sa-field-note';
    el.textContent = 'Wird mit dem Speichern übernommen: Die Marktprämie rechnet dann mit der neuen Größe, auch für frühere Zeiträume.';
    row.appendChild(el);
  }
  const more = document.createElement('a');
  more.href = '#plant/inbetriebnahme';
  more.className = 'sa-field-note sa-pv-more';
  more.dataset.pvAction = 'more';
  more.textContent = 'Weitere PV-Anlage mit anderer Inbetriebnahme';
  more.addEventListener('click', (event) => { event.preventDefault(); handlePvPlantAction('more'); });
  row.appendChild(more);
  wrap.appendChild(row);
  return wrap;
}

/** Sprung zum Datumsfeld (bei mehreren Anlagen zur Liste): Reiter öffnen, Karte aufklappen, Fokus setzen. */
let commissioningFocusUntil = 0;
function jumpToCommissioning() {
  if (typeof document === 'undefined') return false;
  // Lädt die Seite danach noch Daten nach und zeichnet neu, setzt renderAreaGrid den Fokus erneut.
  commissioningFocusUntil = Date.now() + 3000;
  const tab = document.querySelector('.settings-tab[data-tab="plant"]');
  if (tab && !tab.classList.contains('is-active')) tab.click();
  const target = document.getElementById('plantCommissionedAt') || document.getElementById('pvPlantsEditor') || document.getElementById('plantCommissioningRow');
  if (!target) return false;
  for (let el = target.parentElement; el; el = el.parentElement) if (el.tagName === 'DETAILS') el.open = true;
  target.scrollIntoView?.({ block: 'center', behavior: 'smooth' });
  const focusable = target.matches?.('input') ? target : target.querySelector?.('input');
  focusable?.focus?.({ preventScroll: true });
  return true;
}

/** Zeile in „Strompreise → Marktprämie“: Größe und Inbetriebnahme aus „Meine Anlage“ mit Link dorthin. */
function renderPremiumPlantSummaryRow() {
  const size = draftPlantSizeKwp(currentDraftConfigWithStrings());
  const { text, complete } = pvPlantSummaryText(pvPlantState, size);
  const row = createConfigRow('PV-Anlage (aus Meine Anlage)', text);
  row.id = 'premiumPlantSummary';
  row.dataset.search = 'pv-anlage inbetriebnahme kwp marktprämie meine anlage';
  row.dataset.path = 'prices.premiumPlant';
  const link = document.createElement('a');
  link.href = '#plant/inbetriebnahme';
  link.className = 'sa-field-note sa-pv-more';
  link.textContent = complete ? 'In Meine Anlage ändern' : 'In Meine Anlage eintragen';
  link.addEventListener('click', (event) => { event.preventDefault(); jumpToCommissioning(); });
  row.appendChild(link);
  return row;
}

function renderPricingPeriodsEditor() {
  const section = document.createElement('section');
  section.className = 'config-group config-group--full';
  section.dataset.accent = 'yellow';
  const validation = pricingPeriodsValidation.length
    ? `<div class="config-banner error">${pricingPeriodsValidation.map((message) => `<div>${escapeHtml(message)}</div>`).join('')}</div>`
    : '';

  // #3 (Christin 2026-06-21): the global import price ("Standard-Tarif") is now the
  // first, non-deletable entry of THIS editor — bound directly to
  // currentDraftConfig.userEnergyPricing (the hidden schema fields). One canonical
  // price editor: Standard-Tarif on top, date-range "Abweichungen" below.
  const uep = (currentDraftConfig && currentDraftConfig.userEnergyPricing) || {};
  const stdMode = uep.mode === 'dynamic' || uep.mode === 'provider' ? uep.mode : 'fixed';
  const stdDc = uep.dynamicComponents || {};
  const providerInUse = stdMode === 'provider' || pricingPeriodsDraft.some((period) => period.mode === 'provider');
  const providerBasis = uep.provider?.priceBasis === 'net_energy' ? 'net_energy' : 'gross_total';
  const stdProviderNote = stdMode !== 'provider' ? '' : `<div class="svc-meta">${providerBasis === 'net_energy'
    ? 'Diese Bestandteile kommen auf den Energiepreis des Anbieters, danach die MwSt.'
    : 'Nur für die Schätzung, solange der Anbieter für einen Zeitraum noch keinen Preis geliefert hat. Nach ein paar Tagen schätzt DVhub aus den echten Anbieterpreisen.'}</div>`;
  // Grundgebühr (alle Modi) und „gilt ab“ (nur dynamisch/Anbieter) — 23.11.2026, T1/T5.
  const stdFeeHtml = `
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.baseFeeEurMonth', 'Grundgebühr (€/Monat)')}</span>
        <input class="config-input sa-w-num" data-std-path="baseFeeEurMonth" type="number" step="0.01" min="0" placeholder="unbekannt" value="${escapeHtml(uep.baseFeeEurMonth ?? '')}" />
      </div>
    </div>
  `;
  const stdValidFromHtml = stdMode === 'fixed' ? '' : `
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.validFrom', 'Standard-Tarif gilt ab')}</span>
        <input class="config-input sa-w-date" data-std-path="validFrom" data-std-type="text" type="date" value="${escapeHtml(uep.validFrom || '')}" />
      </div>
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.fixedGrossImportCtKwh', 'Fester Bruttopreis davor (ct/kWh)')}</span>
        <input class="config-input sa-w-num" data-std-path="fixedGrossImportCtKwh" type="number" step="0.01" value="${escapeHtml(uep.fixedGrossImportCtKwh ?? '')}" />
      </div>
    </div>
    <div class="svc-meta">Ein dynamischer Tarif zählt erst ab diesem Tag. Davor rechnet DVhub an Tagen ohne eigenen Zeitraum mit dem festen Bruttopreis davor, nie rückwirkend dynamisch. Leer = automatisch: ab dem ersten gespeicherten Anbieterpreis bzw. ab dem Tag nach dem letzten Festpreis-Zeitraum (die Historie nennt das Datum).</div>
  `;
  // Aufschlag in Prozent nur beim eigenen dynamischen Tarif: beim Anbieterpreis rechnet DVhub ihn nicht.
  const marketPctHint = 'Manche Tarife rechnen Börsenpreis plus 3 %. Dann hier 3 eintragen. Leer = kein Aufschlag in Prozent.';
  const stdPctHtml = stdMode !== 'dynamic' ? '' : `
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.energyMarkupPct', 'Aufschlag auf den Börsenpreis (%)')}</span>
        <input class="config-input sa-w-num" data-std-path="dynamicComponents.energyMarkupPct" type="number" step="0.01" min="0" max="100" value="${escapeHtml(stdDc.energyMarkupPct ?? '')}" />
      </div>
    </div>
    <div class="svc-meta">${marketPctHint}</div>
  `;
  const stdFieldsHtml = stdMode === 'fixed' ? `
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.fixedGrossImportCtKwh', 'Fester Bruttopreis (ct/kWh)')}</span>
        <input class="config-input sa-w-num" data-std-path="fixedGrossImportCtKwh" type="number" step="0.01" value="${escapeHtml(uep.fixedGrossImportCtKwh ?? '')}" />
      </div>
    </div>
  ` : `${stdPctHtml}
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.energyMarkupCtKwh', 'Energie-Aufschlag (ct/kWh)')}</span>
        <input class="config-input sa-w-num" data-std-path="dynamicComponents.energyMarkupCtKwh" type="number" step="0.01" value="${escapeHtml(stdDc.energyMarkupCtKwh ?? '')}" />
      </div>
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.gridChargesCtKwh', 'Netzentgelte (ct/kWh)')}</span>
        <input class="config-input sa-w-num" data-std-path="dynamicComponents.gridChargesCtKwh" type="number" step="0.01" value="${escapeHtml(stdDc.gridChargesCtKwh ?? '')}" />
      </div>
    </div>
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.leviesAndFeesCtKwh', 'Umlagen & Abgaben (ct/kWh)')}</span>
        <input class="config-input sa-w-num" data-std-path="dynamicComponents.leviesAndFeesCtKwh" type="number" step="0.01" value="${escapeHtml(stdDc.leviesAndFeesCtKwh ?? '')}" />
      </div>
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.vatPct', 'MwSt (%)')}</span>
        <input class="config-input sa-w-num" data-std-path="dynamicComponents.vatPct" type="number" step="0.01" value="${escapeHtml(stdDc.vatPct ?? '')}" />
      </div>
    </div>
  `;

  // #3 (Christin 2026-06-21): §14a Modul 3 ist eine Komponente des Strompreises
  // (zeitabhängige reduzierte Brutto-Bezugspreise) → ebenfalls hier im vereinten
  // Editor, gebunden an currentDraftConfig.userEnergyPricing.
  const m3Active = uep.usesParagraph14aModule3 === true;
  const m3Win = uep.module3Windows || {};
  const m3WindowHtml = (n) => {
    const w = m3Win[`window${n}`] || {};
    return `
      <div class="sa-divider-top">
        <div class="config-row-grid">
          <div class="config-row">
            <span class="config-row-label">${fieldLabelHtml(`userEnergyPricing.module3Windows.window${n}.enabled`, `Fenster ${n} aktiv`)}</span>
            <input class="config-checkbox" type="checkbox" data-std-path="module3Windows.window${n}.enabled"${w.enabled ? ' checked' : ''} />
          </div>
          <div class="config-row">
            <span class="config-row-label">${fieldLabelHtml(`userEnergyPricing.module3Windows.window${n}.label`, `Fenster ${n} Bezeichnung`)}</span>
            <input class="config-input sa-w-label" type="text" data-std-path="module3Windows.window${n}.label" data-std-type="text" value="${escapeHtml(w.label || '')}" />
          </div>
        </div>
        <div class="config-row-grid">
          <div class="config-row">
            <span class="config-row-label">${fieldLabelHtml(`userEnergyPricing.module3Windows.window${n}.start`, `Fenster ${n} Start`)}</span>
            <input class="config-input sa-w-date" type="text" placeholder="HH:MM" data-std-path="module3Windows.window${n}.start" data-std-type="text" value="${escapeHtml(w.start || '')}" />
          </div>
          <div class="config-row">
            <span class="config-row-label">${fieldLabelHtml(`userEnergyPricing.module3Windows.window${n}.end`, `Fenster ${n} Ende`)}</span>
            <input class="config-input sa-w-date" type="text" placeholder="HH:MM" data-std-path="module3Windows.window${n}.end" data-std-type="text" value="${escapeHtml(w.end || '')}" />
          </div>
        </div>
        <div class="config-row-grid">
          <div class="config-row">
            <span class="config-row-label">${fieldLabelHtml(`userEnergyPricing.module3Windows.window${n}.priceCtKwh`, `Fenster ${n} Brutto-Netzentgelt (ct/kWh)`)}</span>
            <input class="config-input sa-w-num" type="number" step="0.01" data-std-path="module3Windows.window${n}.priceCtKwh" value="${escapeHtml(w.priceCtKwh ?? '')}" />
          </div>
        </div>
      </div>`;
  };
  const m3Html = `
    <div class="sa-divider-top"></div>
    <div class="config-group-kicker" data-accent="yellow">§14a Modul 3 — zeitabhängige Netzentgelte (optional)</div>
    <div class="svc-meta">Zeitvariable Brutto-Netzentgelte des Netzbetreibers je Tageszeitfenster — ersetzen beim dynamischen Tarif das Standard-Netzentgelt (beim Festpreis-Tarif: finaler Bezugspreis im Fenster).</div>
    <div class="config-row">
      <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.usesParagraph14aModule3', '§14a Modul 3 aktiv')}</span>
      <input class="config-checkbox" type="checkbox" data-std-path="usesParagraph14aModule3" data-std-rerender="1"${m3Active ? ' checked' : ''} />
    </div>
    ${m3Active ? m3WindowHtml(1) + m3WindowHtml(2) + m3WindowHtml(3) : ''}
  `;

  section.innerHTML = `
    <div class="config-group-kicker" data-accent="yellow">Standard-Tarif (gilt an Tagen ohne eigenen Zeitraum)</div>
    <div class="svc-meta">Basis-Bezugspreis für alle Tage, die in keinem der Zeiträume unten liegen. Ein Zeitraum übernimmt von hier alles, was er nicht selbst festlegt (z. B. §14a Modul 3).</div>
    ${(() => { const n = pricingPeriodNote(uep.periods, getVisibilityValue('schedule.timezone')); return n ? `<p class="sa-field-note warn">${escapeHtml(n)}</p>` : ''; })()}
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.mode', 'Preislogik')}</span>
        <select class="config-select" data-std-path="mode" data-std-rerender="1">
          <option value="fixed"${stdMode === 'fixed' ? ' selected' : ''}>${fieldOptionLabelHtml('userEnergyPricing.mode', 'fixed', 'Fester Bruttopreis')}</option>
          <option value="dynamic"${stdMode === 'dynamic' ? ' selected' : ''}>${fieldOptionLabelHtml('userEnergyPricing.mode', 'dynamic', 'Dynamisch aus EPEX + Preisbestandteilen')}</option>
          <option value="provider"${stdMode === 'provider' ? ' selected' : ''}>${fieldOptionLabelHtml('userEnergyPricing.mode', 'provider', 'Vom Stromanbieter (Tibber, LichtBlick, LUOX)')}</option>
        </select>
      </div>
    </div>
    ${stdProviderNote}
    ${stdFieldsHtml}
    ${stdValidFromHtml}
    ${stdFeeHtml}
    ${providerInUse ? tariffProviderBlockHtml(uep) : ''}
    ${m3Html}
    <div class="sa-divider-top"></div>
    <div class="config-group-kicker" data-accent="yellow">Abweichungen nach Zeitraum (optional)</div>
    <div class="config-row">
      <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.periods', 'Preiszeiträume')}</span>
      <strong class="config-row-value">${pricingPeriodsDraft.length} definiert</strong>
    </div>
    ${validation}
    <div class="sa-pad">
      <button id="addPricingPeriodBtn" class="btn btn-ghost btn-small" type="button">+ Zeitraum</button>
    </div>
    ${pricingPeriodsDraft.map((period) => `
      <div class="sa-divider-top">
        <div class="config-row-grid">
          <div class="config-row">
            <span class="config-row-label">Bezeichnung</span>
            <input class="config-input sa-w-label" data-period-id="${escapeHtml(period.id)}" data-period-path="label" type="text" value="${escapeHtml(period.label || '')}" />
          </div>
          <div class="config-row">
            <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.mode', 'Preislogik')}</span>
            <select class="config-select" data-period-id="${escapeHtml(period.id)}" data-period-path="mode">
              <option value="fixed"${period.mode === 'fixed' ? ' selected' : ''}>${fieldOptionLabelHtml('userEnergyPricing.mode', 'fixed', 'Fester Bruttopreis')}</option>
              <option value="dynamic"${period.mode === 'dynamic' ? ' selected' : ''}>${fieldOptionLabelHtml('userEnergyPricing.mode', 'dynamic', 'Dynamisch aus EPEX + Preisbestandteilen')}</option>
              <option value="provider"${period.mode === 'provider' ? ' selected' : ''}>${fieldOptionLabelHtml('userEnergyPricing.mode', 'provider', 'Vom Stromanbieter (Tibber, LichtBlick, LUOX)')}</option>
            </select>
          </div>
        </div>
        <div class="config-row-grid">
          <div class="config-row">
            <span class="config-row-label">Start</span>
            <input class="config-input sa-w-date" data-period-id="${escapeHtml(period.id)}" data-period-path="startDate" type="date" value="${escapeHtml(period.startDate || '')}" />
          </div>
          <div class="config-row">
            <span class="config-row-label">Ende</span>
            <input class="config-input sa-w-date" data-period-id="${escapeHtml(period.id)}" data-period-path="endDate" type="date" value="${escapeHtml(period.endDate || '')}" />
          </div>
        </div>
        ${period.mode === 'fixed' ? `
          <div class="config-row-grid">
            <div class="config-row">
              <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.fixedGrossImportCtKwh', 'Fester Bruttopreis (ct/kWh)')}</span>
              <input class="config-input sa-w-num" data-period-id="${escapeHtml(period.id)}" data-period-path="fixedGrossImportCtKwh" type="number" step="0.01" value="${escapeHtml(period.fixedGrossImportCtKwh ?? '')}" />
            </div>
          </div>
        ` : `${period.mode !== 'dynamic' ? '' : `
          <div class="config-row-grid">
            <div class="config-row">
              <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.energyMarkupPct', 'Aufschlag auf den Börsenpreis (%)')}</span>
              <input class="config-input sa-w-num" data-period-id="${escapeHtml(period.id)}" data-period-path="dynamicComponents.energyMarkupPct" type="number" step="0.01" min="0" max="100" value="${escapeHtml(period.dynamicComponents?.energyMarkupPct ?? '')}" />
            </div>
          </div>
          <div class="svc-meta">${marketPctHint}</div>`}
          <div class="config-row-grid">
            <div class="config-row">
              <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.energyMarkupCtKwh', 'Energie-Aufschlag (ct/kWh)')}</span>
              <input class="config-input sa-w-num" data-period-id="${escapeHtml(period.id)}" data-period-path="dynamicComponents.energyMarkupCtKwh" type="number" step="0.01" value="${escapeHtml(period.dynamicComponents?.energyMarkupCtKwh ?? '')}" />
            </div>
            <div class="config-row">
              <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.gridChargesCtKwh', 'Netzentgelte (ct/kWh)')}</span>
              <input class="config-input sa-w-num" data-period-id="${escapeHtml(period.id)}" data-period-path="dynamicComponents.gridChargesCtKwh" type="number" step="0.01" value="${escapeHtml(period.dynamicComponents?.gridChargesCtKwh ?? '')}" />
            </div>
          </div>
          <div class="config-row-grid">
            <div class="config-row">
              <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.leviesAndFeesCtKwh', 'Umlagen & Abgaben (ct/kWh)')}</span>
              <input class="config-input sa-w-num" data-period-id="${escapeHtml(period.id)}" data-period-path="dynamicComponents.leviesAndFeesCtKwh" type="number" step="0.01" value="${escapeHtml(period.dynamicComponents?.leviesAndFeesCtKwh ?? '')}" />
            </div>
            <div class="config-row">
              <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.dynamicComponents.vatPct', 'MwSt (%)')}</span>
              <input class="config-input sa-w-num" data-period-id="${escapeHtml(period.id)}" data-period-path="dynamicComponents.vatPct" type="number" step="0.01" value="${escapeHtml(period.dynamicComponents?.vatPct ?? '')}" />
            </div>
          </div>
        `}
        <div class="config-row-grid">
          <div class="config-row">
            <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.baseFeeEurMonth', 'Grundgebühr (€/Monat)')}</span>
            <input class="config-input sa-w-num" data-period-id="${escapeHtml(period.id)}" data-period-path="baseFeeEurMonth" type="number" step="0.01" min="0" placeholder="unbekannt" value="${escapeHtml(period.baseFeeEurMonth ?? '')}" />
          </div>
        </div>
        <div class="sa-pad-tight"><button class="btn btn-danger btn-small" type="button" data-remove-period="${escapeHtml(period.id)}">Entfernen</button></div>
      </div>
    `).join('')}
    <div class="sa-divider-top"></div>
    <div class="config-group-kicker" data-accent="yellow">Vergleich mit Festpreis (Historie)</div>
    <div class="svc-meta">Die Historie zeigt, was der Netzbezug im dynamischen Tarif mit diesem Festpreis gekostet hätte – mit denselben Mengen, einmal nur Arbeitspreis und einmal mit Grundgebühr. Wo §14a Modul 3 galt, rechnet er dieselben Zeitfenster mit (Festpreis ± Netzentgelt-Abweichung) und zeigt zusätzlich, was beide Tarife ohne §14a gekostet hätten. Leer = automatisch: Festpreis (und Grundgebühr) des letzten Festpreis-Zeitraums vor dem dynamischen Tarif, sonst der feste Bruttopreis des Standard-Tarifs.</div>
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.comparisonFixedCtKwh', 'Vergleichs-Festpreis (ct/kWh)')}</span>
        <input class="config-input sa-w-num" data-std-path="comparisonFixedCtKwh" type="number" step="0.01" min="0" placeholder="automatisch" value="${escapeHtml(uep.comparisonFixedCtKwh ?? '')}" />
      </div>
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.comparisonFixedBaseFeeEurMonth', 'Vergleichs-Grundgebühr (€/Monat)')}</span>
        <input class="config-input sa-w-num" data-std-path="comparisonFixedBaseFeeEurMonth" type="number" step="0.01" min="0" placeholder="automatisch" value="${escapeHtml(uep.comparisonFixedBaseFeeEurMonth ?? '')}" />
      </div>
    </div>
  `;

  if (providerInUse) bindTariffProviderBlock(section, uep);

  section.querySelector('#addPricingPeriodBtn')?.addEventListener('click', () => {
    pricingPeriodsDraft = addPricingPeriod(pricingPeriodsDraft);
    pricingPeriodsValidation = [];
    renderSettingsShell();
  });

  section.querySelectorAll('[data-remove-period]').forEach((button) => {
    button.addEventListener('click', () => {
      pricingPeriodsDraft = removePricingPeriod(pricingPeriodsDraft, button.dataset.removePeriod);
      pricingPeriodsValidation = [];
      renderSettingsShell();
    });
  });

  section.querySelectorAll('[data-period-id][data-period-path]').forEach((input) => {
    onDraftFieldCommit(input, () => {
      updatePricingPeriodField(input.dataset.periodId, input.dataset.periodPath, input.value);
      pricingPeriodsValidation = [];
      renderSettingsShell();
    });
  });

  // #3: Standard-Tarif fields write straight into currentDraftConfig.userEnergyPricing
  // (the hidden schema paths). Flipping the mode re-renders to swap fixed/dynamic
  // fields; for that we first sync the visible auto-form inputs so no unsaved edit is
  // lost on rebuild. Value fields just setPath + refresh the save bar (no rebuild →
  // no focus jump). collectConfigFromForm clones currentDraftConfig, so these persist.
  section.querySelectorAll('[data-std-path]').forEach((input) => {
    input.addEventListener('change', () => {
      const path = input.dataset.stdPath;
      const fullPath = `userEnergyPricing.${path}`;
      const rerender = input.dataset.stdRerender === '1';
      let value;
      if (input.type === 'checkbox') value = input.checked;
      else if (path === 'mode') value = input.value === 'dynamic' || input.value === 'provider' ? input.value : 'fixed';
      else if (input.dataset.stdType === 'text') value = String(input.value ?? '');
      else { const raw = String(input.value ?? '').trim(); value = raw === '' ? null : Number(raw); }
      if (rerender) {
        // Toggles that change which fields are shown (mode, §14a master) rebuild
        // the form — sync visible auto-form inputs first so no unsaved edit is lost.
        syncRenderedFieldsToDraft();
        setPath(currentDraftConfig, fullPath, value);
        renderSettingsShell();
      } else {
        setPath(currentDraftConfig, fullPath, value);
        updateSaveBar();
      }
    });
  });

  return section;
}

// Preis vom Stromanbieter (services/tariff-provider, 2026-10-21): Anbieter,
// Lesart des Preises, Zugangsdaten. Gespeicherte Geheimnisse kommen als '***'
// zurück und bleiben beim Speichern erhalten (restoreRedacted).
function tariffProviderBlockHtml(uep) {
  const p = uep.provider || {};
  const name = p.name === 'tibber' || p.name === 'lichtblick' || p.name === 'luox' ? p.name : '';
  const basis = p.priceBasis === 'net_energy' ? 'net_energy' : 'gross_total';
  const secretAttrs = (value) => `value="${escapeHtml(value || '')}" placeholder="${value === '***' ? 'gespeichert' : ''}" autocomplete="new-password"`;
  const credentials = name === 'tibber' ? `
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.provider.tibber.token', 'Tibber-Zugangsschlüssel')}</span>
        <input class="config-input" type="password" data-std-path="provider.tibber.token" data-std-type="text" ${secretAttrs(p.tibber?.token)} />
      </div>
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.provider.tibber.homeId', 'Tibber-Zuhause (Home-ID, optional)')}</span>
        <input class="config-input" type="text" data-std-path="provider.tibber.homeId" data-std-type="text" value="${escapeHtml(p.tibber?.homeId || '')}" />
      </div>
    </div>` : name === 'lichtblick' ? `
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.provider.lichtblick.email', 'E-Mail (LichtBlick-App)')}</span>
        <input class="config-input" type="text" data-std-path="provider.lichtblick.email" data-std-type="text" ${secretAttrs(p.lichtblick?.email)} />
      </div>
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.provider.lichtblick.password', 'Passwort (LichtBlick-App)')}</span>
        <input class="config-input" type="password" data-std-path="provider.lichtblick.password" data-std-type="text" ${secretAttrs(p.lichtblick?.password)} />
      </div>
    </div>` : name === 'luox' ? `
    <div class="svc-meta">LUOX-Zugangsdaten und Vertrag stehen unter Strompreise → „LUOX / Lumenaza“. „Nur der Energiepreis netto“ = Day-Ahead-Spot je Viertelstunde (Bestandteile + MwSt kommen hier dazu). „Endpreis“ = vorbereiteter Endkundenpreis „LUOX Dynamisch“ aus den Produktangaben im Portal — dort erst einschalten (ungeprüft bis zur ersten Abrechnung). Inoffizielle Portal-Schnittstelle, kann sich ändern.</div>` : '';
  return `
    <div class="sa-divider-top"></div>
    <div class="config-group-kicker" data-accent="yellow">Preis vom Stromanbieter</div>
    <div class="svc-meta">DVhub holt mit deinen eigenen Zugangsdaten die Viertelstundenpreise deines Vertrags und rechnet damit Kosten, Historie und EOS-Planung. Die Zugangsdaten bleiben auf dieser Box und werden nur an deinen Anbieter geschickt.</div>
    <div class="config-row-grid">
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.provider.name', 'Anbieter')}</span>
        <select class="config-select" data-std-path="provider.name" data-std-type="text" data-std-rerender="1">
          <option value=""${name === '' ? ' selected' : ''}>— bitte wählen —</option>
          <option value="tibber"${name === 'tibber' ? ' selected' : ''}>Tibber</option>
          <option value="lichtblick"${name === 'lichtblick' ? ' selected' : ''}>LichtBlick ÖkoStrom Dynamic</option>
          <option value="luox"${name === 'luox' ? ' selected' : ''}>LUOX Dynamisch</option>
        </select>
      </div>
      <div class="config-row">
        <span class="config-row-label">${fieldLabelHtml('userEnergyPricing.provider.priceBasis', 'Der Anbieterpreis ist …')}</span>
        <select class="config-select" data-std-path="provider.priceBasis" data-std-type="text" data-std-rerender="1">
          <option value="gross_total"${basis === 'gross_total' ? ' selected' : ''}>der Endpreis (brutto, alles enthalten)</option>
          <option value="net_energy"${basis === 'net_energy' ? ' selected' : ''}>nur der Energiepreis netto (Bestandteile + MwSt kommen dazu)</option>
        </select>
      </div>
    </div>
    ${credentials}
    ${name ? `
    <div class="sa-pad">
      <button class="btn btn-ghost btn-small" type="button" data-tariff-provider-action="test">Verbindung testen</button>
      <button class="btn btn-ghost btn-small" type="button" data-tariff-provider-action="refresh">Jetzt abrufen</button>
    </div>` : ''}
    <div class="svc-meta" data-tariff-provider-status>Stand wird geladen …</div>
    ${name ? `
    <div class="config-row-grid">
    <div class="config-row">
      <span class="config-row-label">Auswertung gegen Day-Ahead</span>
      <select class="config-select" data-tariff-provider-stats-days aria-label="Zeitraum der Auswertung">
        ${['7', '30', '90', '365'].map((d) => `<option value="${d}"${d === tariffProviderStatsDays ? ' selected' : ''}>letzte ${d} Tage</option>`).join('')}
      </select>
    </div>
    </div>
    <div class="svc-meta" data-tariff-provider-stats>Auswertung wird geladen …</div>` : ''}
  `;
}

// Gewählter Zeitraum und letztes Ergebnis: Die Einstellungen zeichnen den Block
// beim Laden mehrfach neu — nicht jedes Mal neu abfragen (eine Minute gültig).
let tariffProviderStatsDays = '30';
let tariffProviderStatsCache = null;   // { provider, days, at, data }

// Lader des zuletzt gezeichneten Blocks: „Jetzt abrufen“ eines inzwischen neu
// gezeichneten Blocks lädt dort nach, wo es sichtbar ist.
let tariffProviderStatsReload = null;

function tariffProviderStatsCacheHit(cache, provider, days, nowMs) {
  return !!cache && cache.provider === provider && cache.days === days && nowMs - cache.at < 60_000;
}

// Gilt die Antwort für den angezeigten Anbieter? Die Auswertung rechnet mit dem
// gespeicherten, der Block zeigt evtl. einen ungespeicherten Entwurf.
function tariffProviderStatsCacheable(data, provider) {
  return !!data?.ok && data.provider === provider;
}

// Auswertung Anbieterpreis ↔ Day-Ahead (Christin 01.11.2026, /api/tariff-provider/stats):
// LichtBlick rechnet IDA1 × Risikofaktor + feste Umlagen, Tibber Day-Ahead +
// Aufschlag — die Formel netto ≈ a + b × Börsenpreis macht beides sichtbar.
function tariffProviderStatsText(stats) {
  if (!stats) return 'Auswertung nicht abrufbar.';
  if (!stats.ok) return `Auswertung: ${stats.error || stats.code || 'nicht möglich'}`;
  const num = (v, digits = 2) => Number(v).toLocaleString('de-DE', { minimumFractionDigits: digits, maximumFractionDigits: digits });
  const label = stats.providerLabel || 'Anbieter';
  const basis = stats.priceBasis === 'net_energy' ? 'netto' : 'brutto';
  if (!stats.pairs) return `Noch keine Viertelstunde mit Anbieter- und Day-Ahead-Preis in den letzten ${stats.days} Tagen.`;
  const lines = [
    `Letzte ${stats.days} Tage, ${num(stats.pairs, 0)} Viertelstunden mit beiden Preisen:`,
    `${label} Ø ${num(stats.meanProviderCtKwh)} ct/kWh ${basis} · Day-Ahead Ø ${num(stats.meanMarketCtKwh)} ct/kWh · Abstand Ø ${num(stats.meanSpreadCtKwh)} ct`
  ];
  const f = stats.formula;
  if (!f) {
    lines.push('Für eine Formel sind es noch zu wenige Viertelstunden (oder der Börsenpreis schwankte nicht).');
  } else {
    lines.push(`Formel netto ≈ ${num(f.net.interceptCtKwh)} ct + ${num(f.net.slope, 3)} × Börsenpreis`
      + (stats.priceBasis === 'net_energy' ? '' : ` (brutto: ${num(f.gross.interceptCtKwh)} ct + ${num(f.gross.slope, 3)} × Börsenpreis, MwSt ${num(stats.vatPct, 0)} %)`));
    lines.push(`Abweichung von der Formel: Ø ${num(f.meanAbsDeviationCtKwh)} ct, höchstens ${num(f.maxAbsDeviationCtKwh)} ct (R² ${num(f.r2)})`);
  }
  return lines.join('\n');
}

function formatTariffProviderSummary(summary) {
  if (!summary) return '';
  const ct = (v) => (Number.isFinite(Number(v)) ? `${Number(v).toFixed(2).replace('.', ',')} ct` : '–');
  const parts = [`heute ${summary.todaySlots} Preise, morgen ${summary.tomorrowSlots}`];
  if (summary.resolutionMinutes) parts.push(`${summary.resolutionMinutes}-min-Takt`);
  if (summary.currentCtKwh != null) parts.push(`jetzt ${ct(summary.currentCtKwh)}/kWh`);
  if (summary.minCtKwh != null) parts.push(`${ct(summary.minCtKwh)} bis ${ct(summary.maxCtKwh)}`);
  return parts.join(' · ');
}

function tariffProviderStateText(state) {
  if (!state) return 'Kein Stand verfügbar.';
  if (!state.provider) return 'Noch kein Anbieter gespeichert.';
  if (!state.configured) return 'Zugangsdaten fehlen (nach dem Eintragen speichern).';
  const lines = [];
  if (state.lastSuccessAt) lines.push(`Zuletzt abgerufen: ${new Date(state.lastSuccessAt).toLocaleString('de-DE')}${state.summary ? ` — ${formatTariffProviderSummary(state.summary)}` : ''}`);
  if (state.account?.label) lines.push(`Vertrag: ${state.account.label}`);
  if (state.error) lines.push(`Hinweis: ${state.error}`);
  if (state.authBlockedUntil) lines.push(`Neuer Versuch ab ${new Date(state.authBlockedUntil).toLocaleString('de-DE')} oder nach Änderung der Zugangsdaten.`);
  if (state.logging === 'pending' && state.lastSuccessAt) lines.push('Abgleich mit der Datenbank steht noch aus — neue Preise werden noch nicht gespeichert. Hält das an, Datenbank prüfen bzw. DVhub neu starten.');
  if (state.estimate) lines.push(`Schätzung für fehlende Zeiten: ${String(state.estimate.slope).replace('.', ',')} × Börsenpreis + ${String(state.estimate.interceptCtKwh).replace('.', ',')} ct (aus ${state.estimate.pairs} Viertelstunden)`);
  if (!state.active) lines.push('Abruf ruht: Die Preislogik „Vom Stromanbieter“ gilt weder heute noch in einem künftigen Zeitraum (gespeicherter Stand).');
  if (!lines.length) lines.push('Noch nicht abgerufen.');
  return lines.join('\n');
}

function bindTariffProviderBlock(section, uep) {
  const statusEl = section.querySelector('[data-tariff-provider-status]');
  const show = (text) => { if (statusEl) { statusEl.textContent = text; statusEl.style.whiteSpace = 'pre-line'; } };
  apiFetch('/api/tariff-provider').then((r) => r.json()).then((data) => show(tariffProviderStateText(data?.state))).catch(() => show('Stand nicht abrufbar.'));
  const statsEl = section.querySelector('[data-tariff-provider-stats]');
  const statsDays = section.querySelector('[data-tariff-provider-stats-days]');
  const statsProvider = uep?.provider?.name || '';
  let statsSeq = 0;   // je Block: nur die jüngste eigene Abfrage wird angezeigt
  const loadStats = ({ fresh = false } = {}) => {
    if (!statsEl) return;
    const days = statsDays?.value || '30';
    tariffProviderStatsDays = days;
    statsEl.style.whiteSpace = 'pre-line';
    // Nur die jüngste Abfrage anzeigen (eine langsame ältere überschreibt keine
    // neuere, auch nicht bei gleichem Zeitraum nach „Jetzt abrufen“).
    const seq = ++statsSeq;
    const showIfCurrent = (data) => { if (seq === statsSeq) statsEl.textContent = tariffProviderStatsText(data); };
    if (!fresh && tariffProviderStatsCacheHit(tariffProviderStatsCache, statsProvider, days, Date.now())) {
      Promise.resolve(tariffProviderStatsCache.data).then(showIfCurrent);
      return;
    }
    statsEl.textContent = 'Auswertung wird geladen …';
    const request = apiFetch(`/api/tariff-provider/stats?days=${encodeURIComponent(days)}`)
      .then((r) => r.json())
      .catch(() => null);
    tariffProviderStatsCache = { provider: statsProvider, days, at: Date.now(), data: request };
    request.then((data) => {
      if (!tariffProviderStatsCacheable(data, statsProvider) && tariffProviderStatsCache?.data === request) tariffProviderStatsCache = null;
      showIfCurrent(data);
    });
  };
  statsDays?.addEventListener('change', () => loadStats());
  if (statsEl) tariffProviderStatsReload = loadStats;
  loadStats();
  section.querySelectorAll('[data-tariff-provider-action]').forEach((button) => {
    button.addEventListener('click', async () => {
      const action = button.dataset.tariffProviderAction;
      button.disabled = true;
      show(action === 'test' ? 'Verbindung wird geprüft …' : 'Preise werden abgerufen …');
      try {
        if (action === 'test') {
          syncRenderedFieldsToDraft();
          const provider = (currentDraftConfig?.userEnergyPricing || uep || {}).provider || {};
          const res = await apiFetch('/api/tariff-provider/test', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(provider) });
          const data = await res.json();
          show(data.ok
            ? `Verbindung in Ordnung${data.account?.label ? ` (${data.account.label})` : ''}: ${formatTariffProviderSummary(data.summary)}${data.summary?.todaySlots || data.summary?.tomorrowSlots ? '' : ` — noch keine Preise${data.account?.status && data.account.status !== 'running' ? ` (Vertragsstatus: ${data.account.status})` : ' (vor dem Lieferbeginn normal)'}.`}`
            : `Fehlgeschlagen: ${data.error || data.code || 'unbekannt'}`);
        } else {
          const res = await apiFetch('/api/tariff-provider/refresh', { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' });
          const data = await res.json();
          show(data.ok ? tariffProviderStateText(data.state) : `Fehlgeschlagen: ${data.error || data.code || 'unbekannt'}`);
          if (data.ok) (tariffProviderStatsReload || loadStats)({ fresh: true });
        }
      } catch (error) {
        show(`Fehlgeschlagen: ${error.message}`);
      } finally {
        button.disabled = false;
      }
    });
  });
}

function bindHistoryImportControls(panel) {
  const handleChange = () => {
    syncHistoryImportForm(panel);
    renderSettingsShell();
  };

  panel.querySelector('#historyImportStart')?.addEventListener('change', handleChange);
  panel.querySelector('#historyImportEnd')?.addEventListener('change', handleChange);
  panel.querySelector('#historyImportBtn')?.addEventListener('click', () => {
    triggerHistoryImport().catch((error) => {
      currentHistoryImportResult = { ok: false, error: error.message };
      historyImportBusy = false;
      renderSettingsShell();
    });
  });
  panel.querySelector('#historyBackfillBtn')?.addEventListener('click', () => {
    triggerHistoryBackfill().catch((error) => {
      currentHistoryImportResult = { ok: false, error: error.message };
      historyImportBusy = false;
      renderSettingsShell();
    });
  });
}

// renderActiveSettingsDestination removed — each grid is rendered independently via renderDestinationGrid

function renderSettingsShell() {
  settingsShellState = createSettingsShellState(definition, settingsShellState.activeSectionId);
  for (const area of definition?.areas || []) renderAreaGrid(area);
  applySettingsSearch();
  updateSaveBar();
  showOpenFields();
}

// In der config.json steht für eine Schutzgrenze ein ungültiger Wert, es gilt ein sicherer Ersatz (`meta.review`). Der
// Hinweis bleibt über jedes andere Speichern hinweg stehen, bis der Bediener dieses Feld ändert oder den Wert übernimmt.
const confirmedFields = new Set();
function showOpenFields() {
  for (const item of Array.isArray(currentMeta?.review) ? currentMeta.review : []) {
    const path = String(item?.path || '');
    // Ein ganzer Abschnitt mit falschem Typ („security“) hat kein eigenes Feld: Hinweis und Knopf an sein erstes Feld.
    const input = document.getElementById(fieldId(path)) || (definition?.fields || [])
      .filter((field) => path && field.path.startsWith(`${path}.`))
      .map((field) => document.getElementById(fieldId(field.path)))
      .find(Boolean);
    const row = input?.closest?.('.config-row') || input?.parentElement;
    if (!row) continue;
    const note = document.createElement('p');
    note.className = 'config-field-error config-field-open';
    const text = document.createElement('span');
    text.textContent = `${item.message} `;
    const accept = document.createElement('button');
    accept.type = 'button';
    accept.className = 'btn sm';
    const confirmField = () => {
      confirmedFields.add(item.path);
      accept.disabled = true;
      updateSaveBar();
    };
    const label = () => { accept.textContent = confirmedFields.has(item.path) ? 'Wird beim Speichern übernommen' : 'Wert übernehmen'; };
    accept.addEventListener('click', () => { confirmField(); label(); });
    input.addEventListener('input', () => { confirmField(); label(); });
    accept.disabled = confirmedFields.has(item.path);
    label();
    note.appendChild(text);
    note.appendChild(accept);
    row.appendChild(note);
  }
}

function syncRenderedFieldsToDraft() {
  const next = clone(currentDraftConfig || {});
  for (const field of definition?.fields || []) {
    const input = document.getElementById(fieldId(field.path));
    if (!input) continue;
    const parsed = parseFieldInput(field);
    if (parsed === undefined) continue; // json-type fields return undefined — skip
    // Ein leeres Feld, für das nie etwas gespeichert war, bleibt ungesetzt:
    // dann gilt weiter der Standard (als Platzhalter angezeigt). Sonst stünde
    // nach dem Speichern ein leerer Wert in der Konfiguration, und bei manchen
    // Feldern ist „leer“ etwas anderes als der Standard (0 statt 100 W, leere
    // statt der üblichen Liste).
    if (isUntouchedEmptyField(field, parsed, next)) continue;
    if (parsed && parsed.action === 'delete') deletePath(next, field.path);
    else setPath(next, field.path, parsed);
  }
  currentDraftConfig = next;
  return next;
}

function isEmptyFieldValue(value) {
  return value === '' || value === null || (Array.isArray(value) && value.length === 0)
    || (value && typeof value === 'object' && value.action === 'delete');
}

// Weder gespeichert noch im Entwurf je gesetzt UND (leer im Formular ODER
// unverändert seit dem Zeichnen). Dann bleibt das Feld ungesetzt und es gilt
// weiter der Standard im Code. Sonst schrieb ein Speichern für jeden Schalter
// und jedes Auswahlfeld ohne Wert das fest, was die Seite zeigte — bei
// fehlendem Standard „aus“ bzw. die erste Option (Prüftest 2026-10-14:
// Support-Login aus, Einspeisung auf Spot, MILP → Greedy).
function isUntouchedEmptyField(field, parsed, draft) {
  if (getPath(currentRawConfig, field.path) !== undefined || getPath(draft, field.path) !== undefined) return false;
  if (field.type !== 'boolean' && isEmptyFieldValue(parsed)) return true;
  const input = typeof document !== 'undefined' ? document.getElementById(fieldId(field.path)) : null;
  return !!input?.dataset && input.dataset.initialValue === JSON.stringify(parsed ?? null);
}

// Standard eines Felds für die Anzeige: Feld-Definition, sonst die Standards
// der Konfiguration (wie beim Platzhalter der Textfelder).
function fieldDefaultValue(field) {
  if (field.default !== undefined) return field.default;
  return getPath(definition && definition.defaults, field.path);
}

function activateSettingsDestination(sectionId) {
  syncRenderedFieldsToDraft();
}

function updateSaveBar() {
  if (!definition) return;
  // PV-Anlagen (M34) haben keinen Pfad in currentDraftConfig, sie zählen als eine Änderung (Codex b1352130).
  const changed = JSON.stringify(currentDraftConfig) !== JSON.stringify(currentRawConfig) || pvPlantsDirty() || confirmedFields.size > 0;
  document.body.classList.toggle('has-changes', changed);
  const text = document.getElementById('saveBarText');
  if (text) {
    const count = countChangedFields();
    text.textContent = changed ? `${count} Feld${count === 1 ? '' : 'er'} geändert` : '';
  }
}

// PV-Anlagen geändert? Verglichen wird, was gespeichert würde, mit dem gespeicherten Stand; eine
// zurückgenommene Änderung zählt also nicht mehr (Codex 43f21982: sonst blieb has-changes stehen).
function pvPlantsDirty() {
  if (!pvPlantState.dirty) return false;
  const stable = (v) => JSON.stringify(v, (key, value) => (value && typeof value === 'object' && !Array.isArray(value)
    ? Object.fromEntries(Object.keys(value).sort().map((k) => [k, value[k]])) : value));
  const next = clone(currentRawConfig || {});
  next.forecast = clone(currentDraftConfig?.forecast || next.forecast || {});
  next.forecast.pv = { ...(next.forecast.pv || {}), strings: clone(forecastStringsDraft || []) };
  // Lässt sich der Entwurf (noch) nicht speichern, z. B. Datum ohne Anlagengröße, gilt er als geändert;
  // sonst verschwände die Speicherleiste und build-watch dürfte neu laden (Codex af618340).
  if (applyPvPlantState(next, pvPlantState).messages.length) return true;
  const saved = currentRawConfig?.userEnergyPricing || {};
  return stable([next.userEnergyPricing.pvPlants ?? [], next.userEnergyPricing.pvPlantSet ?? null])
    !== stable([saved.pvPlants ?? [], saved.pvPlantSet ?? null]);
}

function countChangedFields() {
  let count = 0;
  for (const field of definition?.fields || []) {
    const input = document.getElementById(fieldId(field.path));
    if (!input) continue;
    const draft = parseFieldInput(field);
    if (draft === undefined) continue;
    if (isUntouchedEmptyField(field, draft, currentDraftConfig)) continue;
    const saved = getPath(currentRawConfig, field.path);
    if (JSON.stringify(draft) !== JSON.stringify(saved)) count++;
  }
  // MiSpeL-Rumpfjahre: eigene Liste ohne Eingabefeld je Pfad — zählt als eine Änderung.
  if (JSON.stringify(serializeMispelChanges(mispelChangesDraft)) !== JSON.stringify(currentRawConfig?.optimizer?.mispel?.changes || [])) count++;
  if (pvPlantsDirty()) count++;
  // Der Betriebsart-Schalter hat keine eigenen Eingabefelder — er zählt als eine Änderung.
  const modePaths = ['optimizer.enabled', 'schedule.smallMarketAutomation.enabled', 'optimizer.primarySource', 'optimizer.eosProxy.enabled'];
  if (modePaths.some((path) => !document.getElementById(fieldId(path))
    && JSON.stringify(getPath(currentDraftConfig, path)) !== JSON.stringify(getPath(currentRawConfig, path)))) count++;
  return count;
}

function parseFieldInput(field) {
  // JSON fields (e.g. forecast.pv.strings) are managed by custom handlers, not form inputs
  if (field.type === 'json') return undefined;
  return parseInputElement(field, document.getElementById(fieldId(field.path)));
}

function parseInputElement(field, input) {
  if (field.type === 'json' || !input) return undefined;

  if (field.type === 'boolean') return input.checked;

  const rawValue = String(input.value ?? '').trim();
  if (!rawValue) {
    if (field.empty === 'delete') return { action: 'delete' };
    if (field.empty === 'null') return null;
    // Ein leergeräumtes Listenfeld ist die LEERE LISTE, nicht der leere Text.
    // Sonst stünde nach dem Speichern ein "" dort, wo der Code ein Array
    // erwartet — und jede Prüfung „Liste leer? dann alles erlauben" liefe
    // plötzlich in den falschen Zweig.
    if (field.type === 'stringList') return [];
    // Ein leergeräumtes Zahlenfeld heißt „zurück auf den Standard“, den der
    // Platzhalter zeigt — also den gespeicherten Wert löschen. Ein '' machte
    // der Server früher zu einer gespeicherten 0 (Review 25.10.2026).
    if (field.type === 'number') return { action: 'delete' };
    return '';
  }

  if (field.type === 'stringList') {
    return rawValue.split(/[,;\s]+/).map((v) => v.trim()).filter(Boolean);
  }
  if (field.type === 'number') return Number(rawValue);
  if (field.type === 'select') {
    const allNumeric = (field.options || []).every((option) => typeof option.value === 'number');
    return allNumeric ? Number(rawValue) : rawValue;
  }
  return rawValue;
}

function collectConfigFromForm() {
  syncRenderedFieldsToDraft();
  syncForecastStringsToDraft(); // MUST run after syncRenderedFieldsToDraft to override string-coerced value
  const next = syncPlantLocation(clone(currentDraftConfig || {}));
  next.userEnergyPricing = next.userEnergyPricing || {};
  next.userEnergyPricing.periods = serializePricingPeriods(pricingPeriodsDraft);
  pvPlantApplyMessages = applyPvPlantState(next, pvPlantState).messages;
  next.optimizer = next.optimizer || {};
  next.optimizer.batteryStages = serializeBatteryStages(batteryStagesDraft);
  // Nur schreiben, wenn es Einträge gibt oder schon einmal welche gab — sonst
  // meldete der Settings-Diff eine Änderung, die niemand gemacht hat.
  if (mispelChangesDraft.length || Array.isArray(currentRawConfig?.optimizer?.mispel?.changes)) {
    next.optimizer.mispel = next.optimizer.mispel || {};
    next.optimizer.mispel.changes = serializeMispelChanges(mispelChangesDraft);
  }
  // Wer am festen Einspeisesatz oder seinem Datum etwas ändert, meint den angezeigten Modus „Fest“. Ohne diesen Schritt
  // bliebe der Modus ungespeichert, und die Historie rechnete weiter mit dem Börsenpreis (sie verlangt den Modus
  // ausdrücklich, Issue #49). Erst hier, nicht im Entwurf: Es zählt, was am Ende gespeichert wird.
  const tariff = next.optimizer.tariff;
  const changed = (key) => (tariff[key] ?? '') !== (getPath(currentRawConfig, `optimizer.tariff.${key}`) ?? '');
  if (typeof tariff?.feedInCtKwh === 'number' && tariff.feedInMode === undefined && (changed('feedInCtKwh') || changed('feedInValidFrom'))) {
    tariff.feedInMode = 'fixed';
  }
  return next;
}

// Zustand der Seite aus der Antwort von GET /api/config (ohne Zeichnen) —
// getrennt, damit der Prüftest Laden → Formular → Speichern denselben Weg geht.
function loadConfigPayloadState(payload) {
  definition = payload.definition || definition;
  currentRawConfig = payload.config || {};
  currentDraftConfig = clone(currentRawConfig);
  confirmedFields.clear();
  currentEffectiveConfig = payload.effectiveConfig || {};
  currentMeta = payload.meta || {};
  // Nur ersetzen, wenn die Antwort den Stand mitbringt (GET /api/config und
  // POST-Antwort ab 19.11.2026) — sonst bliebe der Hinweis nach dem Speichern leer.
  if (payload.referenceData && 'applicableValues' in payload.referenceData) {
    applicableValueStatus = payload.referenceData.applicableValues || null;
  }
  settingsDiscoveryStates = {};
  pricingPeriodsDraft = clone(currentRawConfig?.userEnergyPricing?.periods || []);
  pvPlantState = createPvPlantState(currentRawConfig, currentEffectiveConfig?.userEnergyPricing?.pvPlantsState || null);
  batteryStagesDraft = deserializeBatteryStages(currentRawConfig?.optimizer?.batteryStages);
  mispelChangesDraft = clone(currentRawConfig?.optimizer?.mispel?.changes || []);
  mispelChangesValidation = [];
  pricingPeriodsValidation = [];
  pvPlantsValidation = [];
  batteryStagesValidation = [];
  forecastStringsValidation = [];
  forecastStringsDraft = clone(currentRawConfig?.forecast?.pv?.strings || []);
  settingsShellState = createSettingsShellState(definition);
}

function applyConfigPayload(payload) {
  loadConfigPayloadState(payload);
  // Do NOT clobber a real stored token with the redacted placeholder: the config
  // payload always redacts apiToken to '***' (config-redaction.js), so the only
  // genuine source of the token is the onboarding claim / ?token= / localStorage.
  // Updating storage here only when a real value arrives keeps Settings → Zugang
  // (and every authenticated write) working after a config reload.
  if (currentEffectiveConfig.apiToken && currentEffectiveConfig.apiToken !== '***') {
    setStoredApiToken(currentEffectiveConfig.apiToken);
  }
  document.getElementById('configMeta').textContent = buildMetaText(currentMeta);
  renderSettingsShell();
}

function setHealthBanner(message, kind = 'info') {
  const el = document.getElementById('healthBanner');
  if (!el) return;
  el.textContent = message;
  el.className = `config-banner ${kind}`;
}

function renderHealth(payload) {
  const mount = document.getElementById('healthChecks');
  if (!mount) return;
  mount.innerHTML = '';
  const checks = Array.isArray(payload.checks) ? payload.checks : [];
  for (const check of checks) {
    const card = document.createElement('div');
    card.className = 'summary-card';
    const strong = document.createElement('strong');
    strong.textContent = `${check.ok ? 'OK' : 'Check'}: ${check.label}`;
    const text = document.createElement('span');
    text.textContent = check.detail || '-';
    card.appendChild(strong);
    card.appendChild(text);
    mount.appendChild(card);
  }

  const service = payload.service || {};
  const serviceMeta = document.getElementById('serviceMeta');
  if (serviceMeta) {
    serviceMeta.textContent =
      `Service: ${service.name || '-'} | Status: ${service.status || '-'} | Runtime: ${payload.runtime?.node || '-'} | Geprüft: ${fmtTs(payload.checkedAt)}`;
  }

  const restartButton = document.getElementById('restartServiceBtn');
  if (restartButton) restartButton.disabled = !(service.enabled && service.status !== 'unavailable');

  if (!service.enabled) setHealthBanner('Restart-Aktionen sind deaktiviert. Aktivierung erfolgt über den Installer bzw. ENV-Variablen.', 'warn');
  else if (service.status === 'unavailable') setHealthBanner(`Service-Check fehlgeschlagen: ${service.detail || 'systemctl nicht erreichbar'}`, 'error');
  else setHealthBanner(`Service ${service.name} ist erreichbar. Status: ${service.status}.`, 'success');
}

async function loadConfig() {
  const tokenBefore = common.getStoredApiToken?.();
  const res = await tokenFetch('/api/config', {}, 'Einstellungen öffnen');
  const payload = await res.json();
  if (!res.ok || !payload.ok) {
    const denied = res.status === 401 ? 'das API-Token fehlt oder stimmt nicht. Lade die Seite neu, dann fragt DVhub danach.' : null;
    setBanner(`Konfiguration konnte nicht geladen werden: ${denied || payload.error || res.status}`, 'error');
    return;
  }
  // Gerade eingegeben: Die übrigen Abfragen der Seite liefen noch ohne Token.
  if (common.getStoredApiToken?.() !== tokenBefore) { window.location.reload(); return; }
  applyConfigPayload(payload);
  if (pendingCommissioningJump) {
    pendingCommissioningJump = false;
    setTimeout(() => jumpToCommissioning(), 0);
  }
  if (currentMeta.broken) setBanner(`Achtung: ${brokenConfigNotice(currentMeta.brokenCopy)} Speichern ersetzt sie erst nach Rückfrage.`, 'error');
  else if (currentMeta.needsSetup) setBanner('Es wurde noch keine gültige Config gefunden. Du kannst sie hier direkt anlegen oder den Setup-Assistenten nutzen.', 'warn');
  else setBanner('Konfiguration geladen. Änderungen können jetzt im Menü bearbeitet werden.', 'success');
}

async function loadHealth() {
  const res = await apiFetch('/api/admin/health');
  const payload = await res.json();
  if (!res.ok || !payload.ok) {
    setHealthBanner(`Health-Status konnte nicht geladen werden: ${payload.error || res.status}`, 'error');
    return;
  }
  renderHealth(payload);
}

async function loadHistoryImportStatus() {
  const res = await apiFetch('/api/history/import/status');
  const payload = await res.json();
  if (!res.ok || !payload.ok) {
    currentHistoryImportStatus = {
      enabled: false,
      ready: false,
      provider: 'vrm',
      mode: 'vrm_only',
      vrmPortalId: ''
    };
    currentHistoryImportResult = { ok: false, error: payload.error || String(res.status) };
    return;
  }
  currentHistoryImportStatus = payload.historyImport || null;
}

// Abgelehnte Werte (400 invalid_config_values) am Feld zeigen und zum ersten springen. Der eingegebene
// Wert bleibt stehen; die Meldung verschwindet, sobald das Feld geändert wird.
let shownFieldErrors = [];
function clearFieldError(entry) {
  entry.input.removeAttribute?.('aria-invalid');
  entry.note.remove?.();
}
function showFieldErrors(fields) {
  shownFieldErrors.forEach(clearFieldError);
  shownFieldErrors = [];
  for (const item of Array.isArray(fields) ? fields : []) {
    const input = document.getElementById(fieldId(String(item?.path || '')));
    const row = input?.closest?.('.config-row') || input?.parentElement;
    if (!row) continue;
    const note = document.createElement('p');
    note.className = 'config-field-error';
    note.setAttribute('role', 'alert');
    note.textContent = item.message || 'Dieser Wert ist nicht erlaubt.';
    row.appendChild(note);
    input.setAttribute('aria-invalid', 'true');
    const entry = { input, note };
    input.addEventListener('input', () => clearFieldError(entry), { once: true });
    if (!shownFieldErrors.length) openSettingsField(item.path);
    shownFieldErrors.push(entry);
  }
}

// Fehlercode des letzten gescheiterten saveConfig (z. B. migrate_token_required).
let lastSaveError = null;
// Hinweis der Box zum letzten erfolgreichen saveConfig, wenn ein Teil nicht dauerhaft gespeichert ist (persisted: false).
let lastSaveNotice = '';
// Das Token der Box hat sich geändert, ohne dass dieser Browser das neue kennt (Geräte-Tausch).
let lastSaveTokenForgotten = false;
// Hinweis der Box zum letzten erfolgreichen saveConfig, der kein Fehler ist (Import: Sicherung ohne Netz-Standard).
let lastSaveHint = '';

// Ein selbst gewähltes erstes Token nimmt eine fertig eingerichtete Box nicht an; das erste erzeugt sie selbst.
function saveErrorText(payload, status) {
  if (payload.error === 'bootstrap_token_required_or_invalid' || payload.error === 'setup_already_completed') {
    return 'Diese Box hat noch kein API-Token. Bitte zuerst unter System → Zugang „Token neu erzeugen“, danach lässt sich ein eigenes eintragen.';
  }
  return payload.detail || payload.error || status;
}

async function saveConfig(config, source = 'settings', opts = {}) {
  const headers = { 'content-type': 'application/json' };
  // EEG/§14a legal-gate confirmation: forwarded ONLY after the operator accepted
  // the inline confirmation dialog (see confirmLegalGatesBeforeSave). The server
  // requires this header to ENABLE optimizer.allowGridCharge/allowGridDischarge —
  // surfaced at the toggle in Einstellungen, not in a one-time setup step.
  if (opts.confirmLegalGate) headers['x-confirm-legal-gate'] = 'true';
  // Geräte-Tausch: der Server verlangt das API-Token dieser Box
  // (migrate_token_required) — apiFetch nimmt ein gespeichertes Token, sonst das hier.
  if (typeof opts.bearer === 'string' && opts.bearer) headers.authorization = `Bearer ${opts.bearer}`;
  if (typeof opts.bootstrapToken === 'string' && opts.bootstrapToken) headers['x-bootstrap-token'] = opts.bootstrapToken;
  lastSaveError = null;
  lastSaveNotice = '';
  lastSaveTokenForgotten = false;
  lastSaveHint = '';
  const reqBody = buildConfigSaveBody(config, source, opts, currentRawConfig);
  const res = await tokenFetch(source === 'import' ? '/api/config/import' : '/api/config', {
    method: 'POST',
    headers,
    body: JSON.stringify(reqBody)
  }, common.configTokenAction);
  const payload = await res.json();
  if (res.status === 409 && payload?.error === 'config_broken') {
    if (opts.overwriteBroken !== true && await confirmOverwriteBrokenConfig(payload.brokenCopy)) {
      return saveConfig(config, source, { ...opts, overwriteBroken: true });
    }
    lastSaveError = 'config_broken';
    setBanner(`Nicht gespeichert — ${brokenConfigNotice(payload.brokenCopy)}`, 'error');
    return false;
  }
  if (res.status === 409 && payload?.error === 'config_conflict' && source !== 'import' && opts.overwriteConflicts !== true) {
    if (await confirmConfigConflicts(payload.conflicts)) return saveConfig(config, source, { ...opts, overwriteConflicts: true });
    setBanner('Nicht gespeichert — einige Einstellungen wurden inzwischen auf der Box geändert.', 'warn');
    return false;
  }
  if (!res.ok || !payload.ok) {
    lastSaveError = payload?.error || null;
    setBanner(`Speichern fehlgeschlagen: ${saveErrorText(payload, res.status)}`, 'error');
    if (source !== 'import') showFieldErrors(payload.fields);
    return false;
  }

  // Die Antwort enthält nur „***“: Ein neu eingegebenes (oder gelöschtes) Token merkt sich der Browser aus der Eingabe,
  // sonst zeigte „Zugang“ weiter das alte. Kennt er das neue nicht (Geräte-Tausch: es kam aus dem verschlüsselten Teil
  // der Sicherung, in der Datei steht „***“), vergisst er das alte: es gilt nicht mehr.
  if (payload.changedPaths?.includes('apiToken')) {
    const known = typeof config?.apiToken === 'string' && config.apiToken !== '***';
    common.setStoredApiToken?.(known ? config.apiToken : '');
    window.dispatchEvent?.(new CustomEvent('dvhub:token-changed'));
    lastSaveTokenForgotten = !known;
  }

  confirmedFields.clear();
  applyConfigPayload({
    ok: true,
    definition,
    config: payload.config,
    effectiveConfig: payload.effectiveConfig,
    meta: payload.meta,
    referenceData: payload.referenceData
  });

  lastSaveHint = typeof payload.hint === 'string' ? payload.hint.trim() : '';
  const hintText = lastSaveHint ? ` ${lastSaveHint}` : '';
  if (payload.restartRequired) {
    setBanner(`Konfiguration gespeichert. Neustart empfohlen für: ${payload.restartRequiredPaths.join(', ')}${lastSaveHint ? `.${hintText}` : ''}`, 'warn');
    showSettingsRestartButton();
  } else {
    setBanner(`Konfiguration gespeichert.${hintText}`, lastSaveHint ? 'warn' : 'success');
  }
  // Import: die Einstellungen sind gespeichert, die Zeitplan-Regeln gelten aber nur bis zum Neustart.
  if (payload.persisted === false) {
    lastSaveNotice = payload.notice || 'Ein Teil gilt nur bis zum Neustart.';
    setBanner(`Konfiguration gespeichert. ${lastSaveNotice}${hintText}`, 'error');
  }
  await loadHistoryImportStatus();
  tariffProviderStatsCache = null;   // Anbieter oder Lesart evtl. geändert
  renderSettingsShell();
  loadEosHorizonHint();
  return true;
}

async function triggerHistoryImport() {
  historyImportBusy = true;
  renderSettingsShell();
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
  renderSettingsShell();
  if (!res.ok || !body.ok) throw new Error(body.error || String(res.status));
}

async function triggerHistoryBackfill() {
  historyImportBusy = true;
  renderSettingsShell();
  const payload = buildHistoryBackfillRequest();
  const res = await apiFetch('/api/history/backfill/vrm', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(payload)
  });
  const body = await res.json();
  currentHistoryImportResult = body;
  historyImportBusy = false;
  await loadHistoryImportStatus();
  renderSettingsShell();
  if (!res.ok || !body.ok) throw new Error(body.error || String(res.status));
}

async function triggerFieldDiscovery(fieldPath) {
  const field = (definition?.fields || []).find((entry) => entry.path === fieldPath);
  if (!field?.discovery) return;
  const manufacturer = resolveDiscoveryManufacturer(field);
  if (!manufacturer) {
    setFieldDiscoveryState(fieldPath, createDiscoveryState({
      manufacturer: '',
      error: 'manufacturer required'
    }));
    renderSettingsShell();
    return;
  }

  setFieldDiscoveryState(fieldPath, createDiscoveryState({
    manufacturer,
    loading: true
  }));
  renderSettingsShell();

  try {
    const res = await apiFetch(`/api/discovery/systems?manufacturer=${encodeURIComponent(manufacturer)}`);
    const payload = await res.json();
    if (!res.ok || !payload.ok) {
      throw new Error(payload.error || String(res.status));
    }
    setFieldDiscoveryState(fieldPath, createDiscoveryState({
      manufacturer,
      systems: payload.systems || []
    }));
  } catch (error) {
    setFieldDiscoveryState(fieldPath, createDiscoveryState({
      manufacturer,
      error: error.message || 'Discovery failed'
    }));
  }

  renderSettingsShell();
}

function applyFieldDiscoverySelection(fieldPath, selectedSystemId) {
  const discoveryState = getFieldDiscoveryState(fieldPath);
  currentDraftConfig = applyDiscoveredSystemToDraft({
    draftConfig: currentDraftConfig,
    fieldPath,
    selectedSystemId,
    discoveryState
  });
  setFieldDiscoveryState(fieldPath, createDiscoveryState({
    ...discoveryState,
    selectedSystemId
  }));
  renderSettingsShell();
}

// EEG/§14a legal gates: ENABLING these (false→true) is regulatorily sensitive,
// so the server (routes-api.js) requires the header x-confirm-legal-gate: true.
// We surface that confirmation INLINE at the toggle in Einstellungen → Steuerung
// instead of a hidden one-time setup step.
const LEGAL_GATE_FIELDS = [
  { path: 'optimizer.allowGridCharge', label: 'Netzladen (Netz → Akku)' },
  { path: 'optimizer.allowGridDischarge', label: 'Netzentladung aus Speicher (Akku → Netz)' },
  { path: 'optimizer.gridChargeWithoutMispel', label: 'Netzladen auch ohne Pauschal-/Abgrenzungsoption — Netzstrom im Akku kann die EEG-Förderung der eingespeisten Menge gefährden' },
  { path: 'optimizer.mispel.mode', label: 'MiSpeL-Option (Pauschal / Abgrenzung) — gibt Netzladen trotz PV-Anlage frei; nur wählen, wenn die Option für deine Anlage gilt' }
];

// „An“ = true, bei der MiSpeL-Option eine gewählte Option (wie der Server).
function legalGateOn(path, value) {
  if (path === 'optimizer.mispel.mode') return value === 'pauschal' || value === 'abgrenzung';
  return value === true;
}

function legalGatesFlippedOn(nextConfig, baseConfig = currentRawConfig) {
  return LEGAL_GATE_FIELDS.filter(({ path }) => {
    const before = getPath(baseConfig, path);
    const after = getPath(nextConfig, path);
    // mirror the server: only the ENABLE transition is gated (undefined/false → true)
    return legalGateOn(path, after) && !legalGateOn(path, before);
  });
}

function buildLegalGateDialogBody(flipped) {
  const wrap = document.createElement('div');
  const intro = document.createElement('p');
  intro.textContent = 'Du aktivierst eine Betriebsweise, die nur zulässig ist, wenn sie genau so bei deinem Netzbetreiber gemeldet und freigegeben ist:';
  wrap.appendChild(intro);
  const ul = document.createElement('ul');
  for (const f of flipped) {
    const li = document.createElement('li');
    li.textContent = f.label;
    ul.appendChild(li);
  }
  wrap.appendChild(ul);
  const note = document.createElement('p');
  note.textContent = 'Ob Netzbezug (Laden des Speichers aus dem Netz) bzw. Einspeisung aus dem Speicher ins Netz erlaubt ist, hängt davon ab, wie deine Anlage beim Netzbetreiber angemeldet ist — nicht von DVhub. § 14a EnWG erlaubt dem Netzbetreiber zudem, steuerbare Einrichtungen temporär zu drosseln. Für die Einhaltung der gemeldeten Betriebsweise bist du selbst verantwortlich.';
  wrap.appendChild(note);
  return wrap;
}

// Shows the legal-gate confirmation for the given flipped fields. Returns true if
// the operator confirmed. Shared by the form-save and the import path.
async function confirmLegalGateDialog(flipped) {
  return typeof window.dvConfirm === 'function'
    ? await window.dvConfirm(buildLegalGateDialogBody(flipped), {
        title: 'Rechtlicher Hinweis — beim Netzbetreiber gemeldet?',
        okLabel: 'Gemeldet — jetzt aktivieren',
        cancelLabel: 'Abbrechen',
        variant: 'primary'
      })
    : window.confirm('Netzbezug/Einspeisung aus dem Speicher aktivieren? Nur zulässig, wenn so beim Netzbetreiber gemeldet.');
}

// Form-save path: confirm + (on decline) revert the toggle(s) to OFF and abort.
async function confirmLegalGatesBeforeSave(nextConfig) {
  const flipped = legalGatesFlippedOn(nextConfig);
  if (flipped.length === 0) return { proceed: true, confirmLegalGate: false };
  const accepted = await confirmLegalGateDialog(flipped);
  if (!accepted) {
    // Schalter zurück auf aus; die MiSpeL-Option (Auswahlfeld) zurück auf „Keine“ —
    // false ist dort kein gültiger Wert (Codex 2026-10-18).
    for (const f of flipped) setPath(currentDraftConfig, f.path, f.path === 'optimizer.mispel.mode' ? 'none' : false);
    renderSettingsShell();
    setBanner('Aktivierung abgebrochen — Betriebsweise nicht beim Netzbetreiber gemeldet.', 'info');
    return { proceed: false, confirmLegalGate: false };
  }
  return { proceed: true, confirmLegalGate: true };
}

// true nur, wenn die Box gespeichert hat: der Kopfknopf meldet sonst „gespeichert“, obwohl nichts ankam.
async function saveCurrentForm() {
  const config = collectConfigFromForm();
  const pricingValidation = validatePricingPeriods(pricingPeriodsDraft);
  // M34: Liste oder Datumsfeld, wie applyPvPlantState sie beim Auslesen geprüft hat.
  const pvValidation = { valid: pvPlantApplyMessages.length === 0, messages: pvPlantApplyMessages };
  // Blockierend, nicht verwerfend: der Server-Sanitizer würde eine Stufe ohne
  // Datum oder Kapazität kommentarlos aus der Liste kippen. Dann fehlte
  // rückwirkend eine Kapazitätsperiode, ohne dass es jemand merkt.
  const batteryValidation = validateBatteryStages(batteryStagesDraft);
  // PV-Strings: ein fehlender Wert würde sonst als 0 gerechnet (Richtung 0 = Norden).
  const stringsValidation = validateForecastStrings(forecastStringsDraft);
  pricingPeriodsValidation = pricingValidation.messages;
  pvPlantsValidation = pvValidation.messages;
  batteryStagesValidation = batteryValidation.messages;
  forecastStringsValidation = stringsValidation.messages;
  const mispelValidation = validateMispelChanges(mispelChangesDraft);
  mispelChangesValidation = mispelValidation.messages;
  if (!pricingValidation.valid || !pvValidation.valid || !batteryValidation.valid || !stringsValidation.valid || !mispelValidation.valid) {
    renderSettingsShell();
    const firstMessage = pricingValidation.messages[0]
      || pvValidation.messages[0]
      || batteryValidation.messages[0]
      || stringsValidation.messages[0]
      || mispelValidation.messages[0];
    setBanner(`Speichern blockiert: ${firstMessage}`, 'error');
    return false;
  }
  const legal = await confirmLegalGatesBeforeSave(config);
  if (!legal.proceed) return false;
  return saveConfig(config, 'settings', { confirmLegalGate: legal.confirmLegalGate });
}

async function importConfigFromFile(file) {
  if (!file) return;
  // Local feedback right at the import controls (#importBanner). Re-query the
  // element each time: saveConfig() calls renderSettingsShell(), which may
  // re-render the panel, so a captured reference could go stale.
  const setImportBanner = (text, kind) => {
    const el = document.getElementById('importBanner');
    if (el) { el.textContent = text; el.className = `config-banner ${kind}`; }
  };
  try {
    const parsed = JSON.parse(await file.text());
    // Password-protected migration bundle: ask for the password so the server can
    // decrypt `_encryptedSecrets` and restore the API keys / passwords.
    let password;
    if (parsed && typeof parsed === 'object' && parsed._encryptedSecrets) {
      const count = Array.isArray(parsed._encryptedSecrets.paths) ? parsed._encryptedSecrets.paths.length : 0;
      password = typeof window.dvPrompt === 'function'
        ? await window.dvPrompt(`Diese Datei enthält ${count} verschlüsselte Geheimnisse (API-Keys, Passwörter). Export-Passwort eingeben, um sie wiederherzustellen:`, {
            title: 'Import-Passwort', okLabel: 'Importieren', inputType: 'password'
          })
        : null;
      if (password == null) { setImportBanner('Import abgebrochen.', 'info'); return; }
    }
    // Voller Export (Geräte-Tausch): enthält API-Token und Schlüssel-Dateien.
    // Nur übernehmen, wenn diese Box die alte ERSETZT — sonst liefen zwei Geräte
    // mit derselben Kennung, Lizenz und Portal-Kopplung.
    let migrate = false;
    const bundlePaths = Array.isArray(parsed?._encryptedSecrets?.paths) ? parsed._encryptedSecrets.paths : [];
    if (bundlePaths.some((p) => p === 'apiToken' || /^(data|config)\//.test(p)) && typeof window.dvConfirm === 'function') {
      migrate = await window.dvConfirm('Ersetzt dieses Gerät das alte (Geräte-Tausch)? Dann werden zusätzlich API-Token, Lizenz, Geräte-Kennung, Datenspende-Schlüssel, Installateur-Portal-Kopplung, HTTPS-Zertifikat und VPN-Profile (z. B. Direktvermarkter) übernommen. Das alte Gerät danach nicht mehr parallel betreiben.', {
        title: 'Geräte-Tausch?',
        okLabel: 'Ja, Gerät ersetzen',
        cancelLabel: 'Nein, nur Einstellungen',
        variant: 'primary'
      });
    }
    // An imported config that ENABLES a legal gate (allowGridCharge/Discharge,
    // false→true vs the current config) would otherwise be rejected by the server
    // with legal_gate_flip_requires_confirmation. Surface the same confirmation
    // and forward x-confirm-legal-gate via saveConfig.
    const flipped = legalGatesFlippedOn(parsed);
    let confirmLegalGate = false;
    if (flipped.length > 0) {
      const accepted = await confirmLegalGateDialog(flipped);
      if (!accepted) {
        setImportBanner('Import abgebrochen — Netzbezug/Einspeisung nicht beim Netzbetreiber gemeldet.', 'info');
        return;
      }
      confirmLegalGate = true;
    }
    setImportBanner('Importiere Konfiguration …', 'info');
    // saveConfig('import') persists server-side, re-hydrates the form with the
    // imported values, sets the main banner and — when restartRequired — shows
    // the "Neustart empfohlen" button. We mirror a concise result here.
    // Geräte-Tausch nur mit dem API-Token dieser Box (Server: migrate_token_required).
    let bearer = '';
    if (migrate && !common.getStoredApiToken?.() && typeof window.dvPrompt === 'function') {
      bearer = await window.dvPrompt('Ein Geräte-Tausch übernimmt Kopplungen, Schlüssel und Support-Zugang. Dafür das API-Token DIESER Box eingeben (steht in /etc/dvhub/config.json unter apiToken):', {
        title: 'API-Token dieser Box', okLabel: 'Weiter', inputType: 'password'
      });
      if (bearer == null) { setImportBanner('Import abgebrochen.', 'info'); return; }
    }
    let ok = await saveConfig(parsed, 'import', { confirmLegalGate, password, migrate, bearer });
    // Gespeichertes Token falsch (z. B. von einer früheren Box unter derselben
    // Adresse) oder Box ohne API-Token: einmal nachfragen und neu senden.
    if (!ok && migrate && /^migrate_(setup_)?token_required$/.test(lastSaveError || '') && typeof window.dvPrompt === 'function') {
      const setup = lastSaveError === 'migrate_setup_token_required';
      const entered = await window.dvPrompt(setup
        ? 'Diese Box hat kein API-Token. Für den Geräte-Tausch das Setup-Token eingeben (Datei bootstrap.token im Datenordner, z. B. /var/lib/dvhub/bootstrap.token):'
        : 'Das API-Token passt nicht. API-Token DIESER Box eingeben (/etc/dvhub/config.json, apiToken):', {
        title: setup ? 'Setup-Token' : 'API-Token dieser Box', okLabel: 'Weiter', inputType: 'password'
      });
      if (entered) ok = await saveConfig(parsed, 'import', { confirmLegalGate, password, migrate, ...(setup ? { bootstrapToken: entered } : { bearer: entered }) });
    }
    setImportBanner(
      ok ? (migrate
        ? 'Geräte-Tausch importiert — bitte DVhub neu starten, damit Lizenz, Kennung und Kopplungen greifen.'
        : 'Config importiert und angewendet — Werte oben aktualisiert.')
        + (lastSaveTokenForgotten ? ' Das API-Token dieser Box ist jetzt das der alten Box. Dieser Browser kennt es noch nicht und fragt bei Bedarf danach.' : '')
        + (lastSaveNotice ? ` ${lastSaveNotice}` : '')
        + (lastSaveHint ? ` ${lastSaveHint}` : '') : 'Nicht importiert, es wurde nichts geändert — Details im Banner oben.',
      !ok || lastSaveNotice ? 'error' : lastSaveHint ? 'warn' : 'success'
    );
  } catch (error) {
    setImportBanner(`Import fehlgeschlagen: ${error.message}`, 'error');
  }
}

function downloadJsonFile(filename, obj) {
  downloadBlob(filename, new Blob([JSON.stringify(obj, null, 2)], { type: 'application/json' }));
}

function downloadBlob(filename, blob) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

async function exportConfig() {
  const setExportBanner = (text, kind) => {
    const el = document.getElementById('importBanner');
    if (el) { el.textContent = text; el.className = `config-banner ${kind}`; }
  };
  // Offer a password-protected migration export: the secrets (forecast API keys,
  // DB password, MQTT/notification creds — not apiToken) are sealed in an
  // encrypted bundle so a FRESH box can restore them on import. Otherwise the
  // plain export keeps them redacted ('***') as before.
  const withSecrets = typeof window.dvConfirm === 'function'
    ? await window.dvConfirm('Voller Export mit allen Geheimnissen und Schlüsseln (API-Keys, Passwörter, API-Token, Lizenz, Geräte-Kennung, Portal-Kopplung, HTTPS-Zertifikat, VPN-Profile) — verschlüsselt mit einem Passwort, für Umzug oder Geräte-Tausch? Sonst werden sie wie bisher geschwärzt.', {
        title: 'Konfiguration exportieren',
        okLabel: 'Mit Geheimnissen (Passwort)',
        cancelLabel: 'Ohne (geschwärzt)',
        variant: 'primary'
      })
    : false;
  if (!withSecrets) {
    // Nicht als Link: Der könnte das Token nur in der Adresse mitgeben.
    try {
      const res = await tokenFetch('/api/config/export', {}, 'Einstellungen exportieren');
      if (!res.ok) {
        const err = await res.json().catch(() => ({}));
        setExportBanner(tokenErrorText(err) || `Export fehlgeschlagen: ${err.error || res.status}`, 'error');
        return;
      }
      downloadBlob('dvhub-config.json', await res.blob());
    } catch (error) {
      setExportBanner(`Export fehlgeschlagen: ${error.message}`, 'error');
    }
    return;
  }
  const password = typeof window.dvPrompt === 'function'
    ? await window.dvPrompt('Passwort zum Schutz der Geheimnisse (min. 8 Zeichen). Dieses Passwort brauchst du beim Import — sicher aufbewahren:', {
        title: 'Export-Passwort', okLabel: 'Exportieren', inputType: 'password'
      })
    : null;
  if (password == null) return; // cancelled
  if (password.length < 8) { setExportBanner('Passwort zu kurz (min. 8 Zeichen).', 'error'); return; }
  try {
    const res = await tokenFetch('/api/config/export', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ password })
    }, 'Export mit Geheimnissen');
    if (!res.ok) {
      const err = await res.json().catch(() => ({}));
      setExportBanner(tokenErrorText(err) || `Export fehlgeschlagen: ${err.error || res.status}`, 'error');
      return;
    }
    const data = await res.json();
    const count = Array.isArray(data?._encryptedSecrets?.paths) ? data._encryptedSecrets.paths.length : 0;
    downloadJsonFile('dvhub-config-secrets.json', data);
    setExportBanner(`Verschlüsselter Export erstellt (${count} Geheimnisse). Passwort sicher aufbewahren — ohne es ist der Import nicht möglich.`, 'success');
  } catch (error) {
    setExportBanner(`Export fehlgeschlagen: ${error.message}`, 'error');
  }
}

// ── System Updates (OS packages) ──

async function loadSystemInfo() {
  const banner = document.getElementById('systemInfoBanner');
  if (!banner) return;
  try {
    const r = await apiFetch('/api/admin/system/info');
    const info = await r.json();
    if (!info.ok) { banner.textContent = 'Systeminfo nicht verfügbar'; return; }
    let html = `<strong>${escapeHtml(info.hostname)}</strong>`;
    if (info.runtime?.label) html += ` | ${escapeHtml(info.runtime.label)}`;
    html += ` | Kernel: ${escapeHtml(info.kernel)}`;
    html += ` | Node: ${escapeHtml(info.nodeVersion)}`;
    html += ` | Uptime: ${escapeHtml(info.uptime)}`;
    if (info.memory) html += ` | RAM: ${info.memory.usedMb}/${info.memory.totalMb} MB`;
    if (info.disk) html += ` | Disk: ${escapeHtml(info.disk.used)}/${escapeHtml(info.disk.size)} (${escapeHtml(info.disk.usePct)})`;
    banner.innerHTML = html;
  } catch {
    banner.textContent = 'Systeminfo konnte nicht geladen werden.';
  }
}

async function checkSystemUpdates() {
  const banner = document.getElementById('systemUpdatesBanner');
  const list = document.getElementById('systemUpdatesList');
  const actions = document.getElementById('systemUpdatesActions');
  const meta = document.getElementById('systemUpdatesMeta');
  if (!banner) return;
  // #systemUpdatesBanner/#systemUpdatesList/#systemUpdatesActions carry the
  // svc-*-classes with CSS display:none (settings.css:1695-1697) — reveals need
  // an EXPLICIT value; style.display='' falls back to the CSS none and the
  // element never appears (the 0c926128 install-button lesson, same class family).
  banner.style.display = 'block';
  banner.textContent = 'Prüfe auf System-Updates...';
  if (list) list.style.display = 'none';
  if (actions) actions.style.display = 'none';
  try {
    const r = await apiFetch('/api/admin/system/updates/check');
    const data = await r.json();
    if (!data.ok) { banner.textContent = 'Fehler: ' + (data.error || 'unbekannt'); return; }
    if (data.totalCount === 0) {
      banner.innerHTML = '<span class="sa-text-ok">System ist aktuell — keine Updates verfügbar.</span>';
      if (meta) meta.textContent = `Geprüft: ${fmtTs(data.checkedAt)}`;
      return;
    }
    const secNote = data.securityCount > 0 ? ` (davon ${data.securityCount} Sicherheits-Updates)` : '';
    banner.innerHTML = `<strong class="sa-text-warn">${data.totalCount} Updates verfügbar${secNote}</strong>`;
    if (list && data.packages.length > 0) {
      list.style.display = 'block';
      let html = '<table class="sa-pkg-table">';
      html += '<tr class="sa-pkg-table-head"><td>Paket</td><td>Aktuell</td><td>Neu</td></tr>';
      for (const p of data.packages) {
        html += `<tr><td class="sa-pkg-table-cell">${escapeHtml(p.name)}</td><td class="sa-pkg-table-cell--old">${escapeHtml(p.currentVersion)}</td><td>${escapeHtml(p.newVersion)}</td></tr>`;
      }
      html += '</table>';
      list.innerHTML = html;
    }
    if (actions) actions.style.display = 'flex';
    if (meta) meta.textContent = `Geprüft: ${fmtTs(data.checkedAt)}`;
  } catch (e) {
    banner.textContent = 'Fehler beim Prüfen: ' + e.message;
  }
}

async function applySystemUpdates() {
  const banner = document.getElementById('systemUpdatesBanner');
  const actions = document.getElementById('systemUpdatesActions');
  const btn = document.getElementById('applySystemUpdatesBtn');
  if (!banner) return;
  if (btn) { btn.disabled = true; btn.textContent = 'Updates werden installiert...'; }
  banner.innerHTML = '<span class="sa-text-warn">Updates werden installiert — das kann einige Minuten dauern...</span>';
  try {
    const r = await apiFetch('/api/admin/system/updates/apply', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({}) });
    const data = await r.json();
    if (data.ok) {
      banner.innerHTML = `<span class="sa-text-ok">${data.upgraded} Pakete aktualisiert.</span>`;
      if (actions) actions.style.display = 'none';
      const list = document.getElementById('systemUpdatesList');
      if (list) list.style.display = 'none';
    } else {
      banner.innerHTML = `<span class="sa-text-err">Fehler: ${escapeHtml(data.error || 'unbekannt')}</span>`;
    }
  } catch (e) {
    banner.innerHTML = `<span class="sa-text-err">Update fehlgeschlagen: ${escapeHtml(e.message)}</span>`;
  } finally {
    if (btn) { btn.disabled = false; btn.textContent = 'Alle Updates installieren'; }
  }
}

/**
 * Ansicht der Karte „Datenbank-Engine“ (rein, testbar). j = /api/db/timescale/status,
 * comp = compression aus /api/storage/status (Prüfung der Platz-Wache).
 * 23.11.2026 (Kundenfall Apache-Box): nie grün „aktuell“, wenn die Messwerte
 * nicht komprimiert werden — Edition und Kompression ehrlich anzeigen.
 * @returns {{hidden:boolean, html?:string, showUpgrade?:boolean, upgradeLabel?:string, meta?:string}}
 */
function dbEngineCardView(j, comp) {
  const tsOk = !!(j && j.available && j.extVersion);
  const checked = !!(comp && comp.checkedAt);
  // Der Job meldet Fehler, es bleibt aber nichts liegen: warnen, ohne „nicht komprimiert“ und Wachstum zu behaupten.
  const keepsUp = checked && comp.ok === false && comp.keepsUp === true;
  const compOff = checked && comp.ok === false && !keepsUp;
  const apache = !!((j && j.edition && j.edition !== 'timescale') || (comp && comp.reason === 'apache'));
  if (!tsOk && !compOff && !keepsUp) return { hidden: true };
  const growth = 'Die Datenbank wächst dadurch um etwa 110–230 MB pro Tag.';
  const why = comp && comp.label ? ` (${escapeHtml(comp.label)}${comp.detail ? ': ' + escapeHtml(comp.detail) : ''})` : '';
  const prov = j && j.provision;
  const provText = prov && (prov.result === 'apache' || prov.result === 'failed') && prov.error
    ? ` Letzter Umstellungsversuch auf die Community-Edition${prov.at ? ' (' + fmtTs(prov.at) + ')' : ''}: ${escapeHtml(prov.error)}.` : '';
  const view = { hidden: false, showUpgrade: false };
  if (!tsOk) {
    view.html = `<strong class="sa-text-err">Messwerte werden nicht komprimiert${why}.</strong> ${growth}`;
  } else {
    const provisionFailed = prov && prov.result === 'failed';
    if (j.loadOk === false || provisionFailed) {
      // 21.10.2026: Bibliothek zur Katalog-Version fehlt bzw. die Nachrüstung ist
      // gescheitert — nie „aktuell“ zeigen. Repariert wird beim DVhub-Start.
      const w = j.loadOk === false
        ? `TimescaleDB ${escapeHtml(j.extVersion)} lädt nicht${j.loadError ? ': ' + escapeHtml(j.loadError) : ''}.`
        : `Nachrüstung fehlgeschlagen${prov.at ? ' (' + fmtTs(prov.at) + ')' : ''}: ${escapeHtml(prov.error || 'unbekannt')}.`;
      view.html = `<strong class="sa-text-err">${w}</strong> Ein Neustart von DVhub startet die Reparatur; das Protokoll steht in timescale-provision.log im Datenverzeichnis.`;
    } else if (apache || compOff) {
      const ed = apache ? ' (Apache-Edition)' : '';
      view.html = `<strong class="sa-text-err">TimescaleDB ${escapeHtml(j.extVersion)}${ed} — Messwerte werden nicht komprimiert${why}.</strong> ${growth}`
        + (apache ? ' Komprimieren kann nur die Community-Edition; DVhub stellt nicht von selbst darauf um.' + provText : '');
      view.showUpgrade = !!(j.updatePending && j.binaryVersion);
    } else if (keepsUp) {
      view.html = `<strong class="sa-text-warn">TimescaleDB ${escapeHtml(j.extVersion)} meldet Fehler, komprimiert aber weiter${comp.reason === 'timescale_too_old' ? why : ''}.</strong>`;
      view.showUpgrade = !!(j.updatePending && j.binaryVersion);
    } else if (j.probeOk === false) {
      view.html = `<span class="sa-text-warn">TimescaleDB ${escapeHtml(j.extVersion)} — Live-Prüfung nicht möglich${j.probeError ? ' (' + escapeHtml(j.probeError) + ')' : ''}. Angezeigt ist der Stand der letzten Prüfung.</span>`;
    } else if (j.updatePending && j.binaryVersion) {
      view.html = `<strong class="sa-text-warn">Update verfügbar: TimescaleDB ${escapeHtml(j.binaryVersion)}</strong> — installiert ist ${escapeHtml(j.extVersion)}.`;
      view.showUpgrade = true;
    } else if (!checked) {
      view.html = `<span class="sa-text-warn">TimescaleDB ${escapeHtml(j.extVersion)} — Kompression noch nicht geprüft.</span>`;
    } else {
      view.html = `<span class="sa-text-ok">TimescaleDB ${escapeHtml(j.extVersion)} — aktuell, Kompression an.</span>`;
    }
    if (view.showUpgrade) view.upgradeLabel = `Auf ${j.binaryVersion} aktualisieren`;
  }
  const parts = [];
  const edition = (j && j.edition) || (comp && comp.edition) || null;
  if (edition) parts.push(`Edition: ${escapeHtml(edition)}`);
  parts.push(`Kompression: ${!checked ? 'unbekannt' : keepsUp ? 'an, mit Fehlern' : (comp.ok ? 'an' : 'aus')}`);
  if (j && j.lastChecked) parts.push(`geprüft: ${fmtTs(j.lastChecked)}`);
  view.meta = parts.join(' · ');
  return view;
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsDbEngine = { dbEngineCardView };
}

// --- Datenbank-Engine (TimescaleDB) ---------------------------------------
// Zeigt die aktive Extension-Version und — wenn die installierte Paketversion
// neuer ist (updatePending) — einen "aktualisieren"-Button. Die Pakete werden
// nächtlich automatisch aktuell gehalten (pkg-maintain-Timer); der eigentliche
// Versions-Bump (kurzer DB-Neustart) bleibt ein bewusster Klick. Die Gruppe
// bleibt ausgeblendet, wenn TimescaleDB nicht aktiv ist (reiner Postgres/SQLite),
// außer die Platz-Wache meldet fehlende Kompression (dann rot).
async function loadDbEngineStatus() {
  const group = document.getElementById('dbEngineGroup');
  const banner = document.getElementById('dbEngineBanner');
  const actions = document.getElementById('dbEngineActions');
  const btn = document.getElementById('dbEngineUpgradeBtn');
  const meta = document.getElementById('dbEngineMeta');
  if (!group) return;
  try {
    const [r, rs] = await Promise.all([
      apiFetch('/api/db/timescale/status'),
      apiFetch('/api/storage/status').catch(() => null),
    ]);
    const j = r.ok ? await r.json().catch(() => ({})) : {};
    const st = rs && rs.ok ? await rs.json().catch(() => null) : null;
    const view = dbEngineCardView(j, st && st.compression);
    if (view.hidden) { group.hidden = true; return; }
    group.hidden = false;
    banner.innerHTML = view.html;
    // .svc-actions-block hat CSS display:none (0c926128-Lektion) → explizit zeigen.
    if (actions) actions.style.display = view.showUpgrade ? 'flex' : 'none';
    if (view.showUpgrade && btn) { btn.disabled = false; btn.textContent = view.upgradeLabel; }
    if (meta) meta.textContent = view.meta || '-';
  } catch {
    group.hidden = true;
  }
}

// --- Speicher (Speicher-Konzept 23.11.2026, Schritt 4) ----------------------
const STORAGE_ROLE_LABEL = { db: 'Datenbank', data: 'DVhub-Ordner', system: 'System (/)', logs: 'Protokolle (/var/log)' };
const STORAGE_PROFILE_LABEL = { gross: 'groß', mittel: 'mittel', klein: 'klein', winzig: 'winzig' };
const fmtMb = (mb) => (mb == null || !Number.isFinite(Number(mb)) ? '-' : Number(mb) >= 1024 ? `${(Number(mb) / 1024).toFixed(1).replace('.', ',')} GB` : `${Math.round(Number(mb))} MB`);

/**
 * Ansicht der Karte „Speicher“ (rein, testbar) aus /api/storage/status.
 * @returns {{hidden:boolean, bannerHtml?:string, rowsHtml?:string, profileText?:string, showApply?:boolean, applyLabel?:string, dbText?:string, hints?:string[]}}
 */
function storageCardView(st) {
  if (!st || !st.ok || !Array.isArray(st.mounts) || !st.mounts.length) return { hidden: true };
  const lvl = st.level || 'unbekannt';
  const days = st.daysLeft != null && Number.isFinite(Number(st.daysLeft)) ? Math.round(Number(st.daysLeft)) : null;
  const reach = days != null ? `voll in etwa ${days} Tagen` + (Number(st.growthMbPerDay) > 0 ? ` (wächst ${fmtMb(st.growthMbPerDay)} pro Tag)` : '')
    : (st.growthMbPerDay === 0 ? 'wächst gerade nicht' : 'Wachstum wird noch gemessen (ab einer Woche)');
  const free = `${fmtMb(st.freeMb)} frei von ${fmtMb(st.totalMb)}`;
  const stages = ['ok', 'knapp', 'wenig', 'kritisch'];
  const forecast = days != null && stages.includes(st.measuredLevel) && stages.indexOf(lvl) > stages.indexOf(st.measuredLevel);
  let bannerHtml;
  if (st.dbUnmeasured) bannerHtml = '<span class="sa-text-warn">Die Platte der Datenbank ist nicht messbar — DVhub räumt in der Datenbank nichts auf.</span>';
  else if (lvl === 'kritisch') bannerHtml = `<strong class="sa-text-err">Speicher kritisch: ${free}, ${reach}.</strong> Alte 5-s-Rohwerte werden stufenweise entfernt; die 15-min-Werte bleiben.`;
  // Stufe nur aus der Hochrechnung (measuredLevel = Stufe aus dem freien Platz): kein „Speicher wenig“ bei viel freiem Platz.
  else if (forecast) bannerHtml = `<strong class="sa-text-warn">Speicher: bei gleichem Zuwachs ${reach}, ${free}.</strong>`;
  else if (lvl === 'wenig' || lvl === 'knapp') bannerHtml = `<strong class="sa-text-warn">Speicher ${lvl}: ${free}, ${reach}.</strong>`;
  else if (lvl === 'ok') bannerHtml = `<span class="sa-text-ok">Speicher ok: ${free}, ${reach}.</span>`;
  else bannerHtml = '<span class="sa-text-warn">Speicher nicht messbar.</span>';
  const rowsHtml = st.mounts.map((m) => {
    const roles = (m.roles || []).map((r) => STORAGE_ROLE_LABEL[r] || r).join(', ') + (m.dbAssumed ? ' (angenommen)' : '');
    const cls = m.level === 'kritisch' ? 'sa-text-err' : (m.level === 'wenig' || m.level === 'knapp') ? 'sa-text-warn' : 'sa-text-ok';
    return `<tr><td>${escapeHtml(roles)}</td><td>${fmtMb(m.totalMb)}</td><td>${fmtMb(m.freeMb)} (${escapeHtml(String(m.freePct ?? '-'))} %)</td><td class="${cls}">${escapeHtml(m.level || '-')}</td></tr>`;
  }).join('');
  const p = st.profile || {};
  const v = p.values || {};
  let profileText = '-';
  if (p.effective) {
    const raw = v.rawKeepDays ? `${v.rawKeepDays} Tage` : 'für immer';
    const m1 = v.tier1mKeepDays ? `${v.tier1mKeepDays} Tage` : 'für immer';
    profileText = `Speicherprofil: ${STORAGE_PROFILE_LABEL[p.effective] || p.effective}${p.reason ? ` — ${p.reason}` : ''}. `
      + `Komprimiert nach ${v.compressAfter || '-'}, 5-s-Rohwerte ${raw}, 1-min-Werte ${m1}, 15-min-Werte für immer, Schreibpuffer bis ${fmtMb(v.maxWalMb)}.`;
  }
  // Noch nicht umgesetzt (Hintergrund-Lauf, Codex 30313bfc): sichtbar machen, nicht als aktiv zeigen.
  if (p.pending) profileText = `Wird übernommen — ${profileText}`;
  const showApply = !!p.suggested && !p.pending;
  const applyLabel = showApply ? `Vorschlag übernehmen: ${STORAGE_PROFILE_LABEL[p.suggested] || p.suggested} (passend zur Plattengröße)` : '';
  const c = st.compression || {};
  const d = st.db || {};
  const parts = [];
  if (Number.isFinite(Number(st.dbMb))) parts.push(`Datenbank ${fmtMb(st.dbMb)}`);
  if (Number.isFinite(Number(d.samplesMb))) {
    parts.push(`Messwerte ${fmtMb(d.samplesMb)}` + (d.chunks ? ` (${d.compressedChunks} von ${d.chunks} Blöcken komprimiert${Number(d.rawBeforeMb) > 0 ? `, ${fmtMb(d.rawBeforeMb)} → ${fmtMb(d.rawAfterMb)}` : ''})` : ''));
  }
  const t = d.tables || {};
  if (Number.isFinite(Number(t.timeseries_samples_1m))) parts.push(`1-min-Werte ${fmtMb(t.timeseries_samples_1m)}`);
  const q15 = (Number(t.timeseries_samples_15m) || 0) + (Number(t.energy_slots_15m) || 0);
  if (t.timeseries_samples_15m != null || t.energy_slots_15m != null) parts.push(`15-min-Werte ${fmtMb(q15)}`);
  const logs = (Number(t.control_events) || 0) + (Number(t.audit_log) || 0);
  if (logs) parts.push(`Protokolle ${fmtMb(logs)}`);
  const opt = (Number(t.optimizer_run_series) || 0) + (Number(t.optimizer_runs) || 0);
  if (opt) parts.push(`Optimierer-Läufe ${fmtMb(opt)}`);
  const comp = !c.checkedAt ? 'Kompression: noch nicht geprüft' : c.ok ? `Kompression: an${c.edition ? ` (${escapeHtml(c.edition)})` : ''}` : c.keepsUp ? 'Kompression: an, der Hintergrundjob meldet aber Fehler' : `Kompression: aus — ${escapeHtml(c.label || c.reason || 'unbekannt')}`;
  const dbText = [comp, ...parts].join(' · ');
  const hints = [];
  if (st.logMode === 'full') {
    hints.push('Datenvorhaltung „Vollständig“ kostet etwa 15–20 MB pro Tag zusätzlich'
      + (days != null ? `; Reichweite heute etwa ${days} Tage` : '')
      + '. Ist wirklich wenig Platz frei, gilt automatisch Standard, bis wieder Platz ist.');
  }
  if (st.container) {
    hints.push('Docker: Alte Images nach Updates belegen oft mehrere GB. Auf dem Host prüfen mit „docker system df“, aufräumen mit „docker image prune“.');
  }
  return { hidden: false, bannerHtml, rowsHtml, profileText, showApply, applyLabel, dbText, hints, pending: !!p.pending };
}

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSettingsStorage = { storageCardView, applyStorageProfileSuggestion };
}

let storagePendingTimer = null;
async function loadStorageStatus() {
  const group = document.getElementById('storageGroup');
  if (!group) return;
  try {
    const r = await apiFetch('/api/storage/status');
    const st = r.ok ? await r.json().catch(() => null) : null;
    const view = storageCardView(st);
    if (view.hidden) { group.hidden = true; return; }
    group.hidden = false;
    document.getElementById('storageBanner').innerHTML = view.bannerHtml;
    document.getElementById('storageMounts').innerHTML = view.rowsHtml;
    document.getElementById('storageProfile').textContent = view.profileText;
    const actions = document.getElementById('storageProfileActions');
    const btn = document.getElementById('storageProfileApplyBtn');
    // .svc-actions-block hat CSS display:none → explizit zeigen.
    if (actions) actions.style.display = view.showApply ? 'flex' : 'none';
    if (btn && view.showApply) { btn.disabled = false; btn.textContent = view.applyLabel; }
    document.getElementById('storageDb').innerHTML = view.dbText;
    document.getElementById('storageHints').textContent = view.hints.join(' ');
    // Profil noch in Arbeit: später erneut laden, bis es umgesetzt ist.
    if (view.pending) {
      window.clearTimeout(storagePendingTimer);
      storagePendingTimer = window.setTimeout(() => { loadStorageStatus().catch(() => {}); }, 10000);
    }
  } catch {
    group.hidden = true;
  }
}

async function applyStorageProfileSuggestion() {
  const btn = document.getElementById('storageProfileApplyBtn');
  if (!(await window.dvConfirm('DVhub stellt das Speicherprofil passend zur Plattengröße ein. Bei kleineren Profilen werden Messwerte früher komprimiert und alte 5-s-Rohwerte nach der Aufbewahrung des Profils entfernt; die 15-min-Werte bleiben.', {
    title: 'Speicherprofil übernehmen?',
    okLabel: 'Übernehmen'
  }))) return;
  if (btn) { btn.disabled = true; btn.textContent = 'Wird übernommen...'; }
  let error = null;
  try {
    const r = await apiFetch('/api/storage/profile', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ choice: 'auto' }) });
    const j = await r.json().catch(() => ({}));
    if (!r.ok || !j.ok) throw new Error(j.detail || j.error || `HTTP ${r.status}`);
    // Der Stand kommt (im Worker-Betrieb über den Schnappschuss) kurz danach an:
    // ein paar Mal nachfragen, bis der Vorschlag weg ist (Codex 246e360a).
    for (let i = 0; i < 8; i++) {
      const rs = await apiFetch('/api/storage/status').catch(() => null);
      const st = rs && rs.ok ? await rs.json().catch(() => null) : null;
      if (st && st.profile && !st.profile.suggested && !st.profile.pending) break;
      await new Promise((res) => window.setTimeout(res, 1500));
    }
  } catch (e) {
    error = e;
  }
  await loadStorageStatus();
  // Fehler NACH dem Neuladen zeigen, sonst überschriebe ihn die Karte (Codex 246e360a).
  if (error) {
    const banner = document.getElementById('storageBanner');
    if (banner) banner.innerHTML = `<span class="sa-text-err">Übernehmen fehlgeschlagen: ${escapeHtml(error.message)}</span>`;
    if (btn) { btn.disabled = false; }
  }
}

async function upgradeTimescale() {
  const banner = document.getElementById('dbEngineBanner');
  const btn = document.getElementById('dbEngineUpgradeBtn');
  if (!(await window.dvConfirm('Die Datenbank wird dabei kurz neu gestartet (~15 s) und DVhub verbindet sich anschließend automatisch neu. Laufende Auswertungen können kurz aussetzen.', {
    title: 'TimescaleDB jetzt aktualisieren?',
    okLabel: 'Aktualisieren'
  }))) return;
  if (btn) { btn.disabled = true; btn.textContent = 'Wird aktualisiert...'; }
  if (banner) banner.innerHTML = '<span class="sa-text-warn">TimescaleDB wird aktualisiert — Datenbank startet kurz neu, bitte warten...</span>';
  try {
    const r = await apiFetch('/api/db/timescale/upgrade', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({}) });
    const j = await r.json().catch(() => ({}));
    if (r.ok && j.ok) {
      if (banner) banner.innerHTML = j.alreadyCurrent
        ? `<span class="sa-text-ok">TimescaleDB ist bereits aktuell (${escapeHtml(j.from)}).</span>`
        : `<span class="sa-text-ok">TimescaleDB auf ${escapeHtml(j.to)} aktualisiert. DVhub startet neu, damit alle Verbindungen frisch aufsetzen...</span>`;
      // Nach kurzer Wartezeit Status neu laden (App/DB kommen wieder hoch).
      window.setTimeout(() => { loadDbEngineStatus().catch(() => {}); }, 9000);
    } else {
      const hint = j.error === 'timescaledb_library_missing'
        ? ' Die Bibliothek zur installierten Version fehlt; ein Neustart von DVhub repariert das.'
        : '';
      if (banner) banner.innerHTML = `<span class="sa-text-err">Aktualisierung fehlgeschlagen: ${escapeHtml(j.error || ('HTTP ' + r.status))}${j.detail ? ' — ' + escapeHtml(String(j.detail).slice(0, 200)) : ''}${hint}</span>`;
      if (btn) { btn.disabled = false; btn.textContent = 'TimescaleDB aktualisieren'; }
    }
  } catch (e) {
    if (banner) banner.innerHTML = `<span class="sa-text-err">Aktualisierung fehlgeschlagen: ${escapeHtml(e.message)}</span>`;
    if (btn) { btn.disabled = false; btn.textContent = 'TimescaleDB aktualisieren'; }
  }
}

async function restartService() {
  const res = await apiFetch('/api/admin/service/restart', { method: 'POST' });
  const payload = await res.json();
  if (!res.ok || !payload.ok) {
    setHealthBanner(`Restart fehlgeschlagen: ${payload.error || res.status}`, 'error');
    return;
  }
  setHealthBanner('Restart wurde angefordert. Die Seite versucht sich gleich neu zu verbinden.', 'warn');
  window.setTimeout(() => {
    window.location.reload();
  }, 8000);
}

function renderVpnUploadPanel() {
  const panel = document.createElement('section');
  panel.className = 'config-group';
  panel.dataset.accent = 'purple';

  const kicker = document.createElement('div');
  kicker.className = 'config-group-kicker';
  kicker.textContent = 'VPN-Profil hochladen';
  panel.appendChild(kicker);

  const desc = document.createElement('p');
  desc.className = 'sa-help-vpn';
  desc.textContent = '.ovpn- oder WireGuard .conf-Datei hochladen. Bei OpenVPN optional separate Zertifikate. Private Keys werden sicher gespeichert und nie per API zurückgegeben.';
  panel.appendChild(desc);

  const form = document.createElement('div');
  form.className = 'sa-pad-form';
  form.innerHTML = `
    <div class="sa-vpn-form">
      <label class="sa-vpn-label">VPN-Konfiguration (.ovpn / .conf)</label>
      <input type="file" id="vpnOvpnFile" accept=".ovpn,.conf" class="sa-file-input">
      <label class="sa-vpn-label sa-mt-tight">Optionale Dateien</label>
      <div class="sa-vpn-file-grid">
        <div class="sa-file-input-cell"><span>ca.crt</span><input type="file" id="vpnCaFile" accept=".crt,.pem"></div>
        <div class="sa-file-input-cell"><span>client.crt</span><input type="file" id="vpnCertFile" accept=".crt,.pem"></div>
        <div class="sa-file-input-cell"><span>client.key</span><input type="file" id="vpnKeyFile" accept=".key,.pem"></div>
        <div class="sa-file-input-cell"><span>ta.key / ipsec.secrets</span><input type="file" id="vpnTaFile" accept=".key,.pem,.secrets"></div>
      </div>
      <button id="vpnUploadBtn" type="button" class="btn btn-small sa-btn-vpn sa-self-start">
        Hochladen
      </button>
      <div id="vpnUploadResult" class="sa-action-result"></div>
    </div>
  `;
  panel.appendChild(form);

  // VPN status summary
  const statusDiv = document.createElement('div');
  statusDiv.id = 'vpnSettingsStatus';
  statusDiv.className = 'sa-pad-status';
  panel.appendChild(statusDiv);

  // VPN action buttons
  const actionsDiv = document.createElement('div');
  actionsDiv.className = 'sa-pad-actions';
  actionsDiv.innerHTML = `
    <button id="vpnSettingsStart" class="btn btn-small sa-btn-vpn">Verbinden</button>
    <button id="vpnSettingsStop" class="btn btn-small btn-ghost sa-btn-vpn-ghost">Trennen</button>
    <button id="vpnSettingsRestart" class="btn btn-small btn-ghost sa-btn-vpn-ghost">Reconnect</button>
    <span id="vpnSettingsActionResult" class="sa-action-result-inline"></span>
  `;
  panel.appendChild(actionsDiv);

  async function vpnSettingsAction(action, btn) {
    const resultEl = document.getElementById('vpnSettingsActionResult');
    btn.disabled = true;
    if (resultEl) { resultEl.textContent = '...'; setStatusClass(resultEl, ''); }
    try {
      const r = await apiFetch('/api/vpn/' + action, { method: 'POST' });
      const out = await r.json();
      if (resultEl) {
        resultEl.textContent = out.ok ? (action === 'stop' ? 'Getrennt' : 'OK') : (out.error || 'Fehler');
        setStatusClass(resultEl, out.ok ? 'ok' : 'err');
      }
      refreshVpnSettingsStatus();
    } catch (e) {
      if (resultEl) { resultEl.textContent = e.message; setStatusClass(resultEl, 'err'); }
    } finally {
      btn.disabled = false;
    }
  }

  setTimeout(() => {
    document.getElementById('vpnSettingsStart')?.addEventListener('click', function() { vpnSettingsAction('start', this); });
    document.getElementById('vpnSettingsStop')?.addEventListener('click', function() { vpnSettingsAction('stop', this); });
    document.getElementById('vpnSettingsRestart')?.addEventListener('click', function() { vpnSettingsAction('restart', this); });
  }, 0);

  // fetch VPN status
  function refreshVpnSettingsStatus() {
    apiFetch('/api/vpn/status').then(r => r.json()).then(vpn => {
      if (vpn && vpn.error === 'pro_required') {
        statusDiv.innerHTML = '<span class="sa-text-warn">Der VPN-Manager ist ein DVhub-Pro-Feature. <a href="#license">Lizenz aktivieren</a></span>';
        return;
      }
      const labels = { connected: 'Verbunden', connecting: 'Verbinde...', disconnected: 'Getrennt', error: 'Fehler' };
      const status = vpn.status || 'unknown';
      let html = `<span class="sa-vpn-dot" data-status="${status}"></span>`;
      html += `<strong class="sa-vpn-label" data-status="${status}">${labels[vpn.status] || vpn.status || 'unbekannt'}</strong>`;
      if (vpn.tunIp) html += ` | IP: ${escapeHtml(vpn.tunIp)}`;
      if (vpn.profileName) html += ` | Profil: ${escapeHtml(vpn.profileName)}`;
      if (vpn.uptimeSeconds > 0) {
        const h = Math.floor(vpn.uptimeSeconds / 3600);
        const m = Math.floor((vpn.uptimeSeconds % 3600) / 60);
        html += ` | Uptime: ${h > 0 ? h + 'h ' : ''}${m}m`;
      }
      if (vpn.reconnectAttempts > 0) html += ` | Reconnects: ${vpn.reconnectAttempts}`;
      if (vpn.certDaysRemaining != null && vpn.certDaysRemaining <= 30) {
        html += ` | <span class="sa-text-warn">Zertifikat: ${vpn.certDaysRemaining} Tage</span>`;
      }
      if (vpn.lastError) html += ` | <span class="sa-text-err">${escapeHtml(vpn.lastError)}</span>`;
      const mb = vpnModbusInfo(vpn);
      html += `<br><span>${escapeHtml(mb.activity)}</span>`;
      if (mb.portHint) html += `<br><span class="sa-text-warn">${escapeHtml(mb.portHint)}</span>`;
      statusDiv.innerHTML = html;
    }).catch(() => {
      statusDiv.textContent = 'VPN-Status konnte nicht abgerufen werden.';
    });
  }
  refreshVpnSettingsStatus();

  // fetch VPN config details
  const configDiv = document.createElement('div');
  configDiv.className = 'sa-vpn-config';
  panel.appendChild(configDiv);

  apiFetch('/api/vpn/config').then(r => r.json()).then(cfg => {
    if (cfg && cfg.error === 'pro_required') {
      configDiv.innerHTML = '<span class="sa-empty">Der VPN-Manager ist ein DVhub-Pro-Feature und benötigt eine aktive Lizenz.</span>';
      return;
    }
    if (!cfg || !cfg.configExists) {
      configDiv.innerHTML = '<span class="sa-empty">Kein VPN-Profil importiert.</span>';
      return;
    }
    if (!cfg.fields || !cfg.fields.length) return;

    let html = '<div class="sa-vpn-config-frame">';
    html += '<div class="sa-vpn-config-title">Importierte VPN-Konfiguration</div>';
    html += '<table class="sa-vpn-config-table">';
    cfg.fields.forEach((f, i) => {
      const rowAttrs = `data-zebra="${i % 2 === 0 ? 'even' : 'odd'}"`;
      const labelClass = f.forced ? 'sa-drift-cell-key sa-text-mute' : 'sa-drift-cell-key';
      const valClass   = f.warn   ? 'sa-drift-cell-value sa-text-warn' : (f.forced ? 'sa-drift-cell-value sa-text-mute' : 'sa-drift-cell-value');
      const badge = f.forced ? ' <span class="sa-vpn-badge-forced">forced</span>' : '';
      html += `<tr ${rowAttrs}><td class="${labelClass}">${escapeHtml(f.key)}${badge}</td><td class="${valClass}">${escapeHtml(f.value)}</td></tr>`;
    });
    html += '</table></div>';
    configDiv.innerHTML = html;
  }).catch(() => {});

  // upload handler (deferred to avoid event timing issues)
  setTimeout(() => {
    document.getElementById('vpnUploadBtn')?.addEventListener('click', handleVpnUpload);
  }, 0);

  return panel;
}

async function handleVpnUpload() {
  const resultEl = document.getElementById('vpnUploadResult');
  const ovpnInput = document.getElementById('vpnOvpnFile');
  if (!ovpnInput?.files?.length) {
    if (resultEl) resultEl.textContent = 'Bitte .ovpn- oder .conf-Datei auswaehlen.';
    return;
  }

  const formData = new FormData();
  formData.append('config', ovpnInput.files[0]);

  const caInput = document.getElementById('vpnCaFile');
  if (caInput?.files?.length) formData.append('ca', caInput.files[0]);
  const certInput = document.getElementById('vpnCertFile');
  if (certInput?.files?.length) formData.append('cert', certInput.files[0]);
  const keyInput = document.getElementById('vpnKeyFile');
  if (keyInput?.files?.length) formData.append('key', keyInput.files[0]);
  const taInput = document.getElementById('vpnTaFile');
  if (taInput?.files?.length) {
    const file = taInput.files[0];
    // Route to correct field based on filename
    if (file.name === 'ipsec.secrets' || file.name.endsWith('.secrets')) {
      formData.append('secrets', file);
    } else {
      formData.append('ta', file);
    }
  }

  if (resultEl) resultEl.textContent = 'Hochladen...';

  try {
    const r = await tokenFetch('/api/vpn/config/upload', { method: 'POST', body: formData }, 'VPN-Profil hochladen');
    const out = await r.json();
    if (resultEl) {
      resultEl.textContent = out.ok
        ? `Profil "${out.profile}" importiert.`
        : tokenErrorText(out) || `Fehler: ${(out.errors || [out.error]).join(', ')}`;
      setStatusClass(resultEl, out.ok ? 'ok' : 'err');
    }
  } catch (e) {
    if (resultEl) { resultEl.textContent = `Upload fehlgeschlagen: ${e.message}`; setStatusClass(resultEl, 'err'); }
  }
}

// ============================================================================
// VPN settings tab (08-12) — separate tab with toggles + reuses renderVpnUploadPanel
// Acceptance: data-tab="vpn" panel in settings.html with pattern="[A-Za-z0-9_-]+"
// ============================================================================
var vpnTabInitialized = false;
function initVpnTab() {
  // Mount the existing renderVpnUploadPanel into the new VPN tab (idempotent).
  const mount = document.getElementById('vpnUploadMount');
  if (mount && !mount.firstChild) {
    try {
      mount.appendChild(renderVpnUploadPanel());
    } catch {
      // Defensive: do not break tab switching if panel render fails.
      mount.innerHTML = '<div class="config-banner error">VPN-Panel konnte nicht geladen werden.</div>';
    }
  }

  // Wire the four data-path inputs to currentDraftConfig + save bar.
  // Initial population from currentEffectiveConfig (loaded by loadConfig()).
  const eff = currentEffectiveConfig || {};
  const vpn = eff.vpn || {};
  const enabledEl = document.getElementById('vpnEnabled');
  const protoEl = document.getElementById('vpnProtocol');
  const nameEl = document.getElementById('vpnProfileName');
  const autoEl = document.getElementById('vpnAutoConnect');
  if (enabledEl && typeof vpn.enabled === 'boolean') enabledEl.checked = vpn.enabled;
  if (protoEl && typeof vpn.protocol === 'string') protoEl.value = vpn.protocol;
  if (nameEl && typeof vpn.profileName === 'string') nameEl.value = vpn.profileName;
  if (autoEl && typeof vpn.autoConnect === 'boolean') autoEl.checked = vpn.autoConnect;

  // Client-side profileName sanity (server-side is authoritative via sanitizeProfileName).
  if (nameEl && !nameEl.dataset.vpnSanitizerWired) {
    nameEl.dataset.vpnSanitizerWired = '1';
    nameEl.addEventListener('input', function (e) {
      const cleaned = e.target.value.replace(/[^A-Za-z0-9_-]/g, '');
      if (cleaned !== e.target.value) {
        e.target.value = cleaned;
      }
    });
  }

  // Change listeners → write into currentDraftConfig (mirrors patterns used by other tabs).
  if (!vpnTabInitialized) {
    vpnTabInitialized = true;
    function pushDraft(path, value) {
      if (!currentDraftConfig.vpn || typeof currentDraftConfig.vpn !== 'object') {
        currentDraftConfig.vpn = Object.assign({}, (currentRawConfig && currentRawConfig.vpn) || {});
      }
      const key = path.split('.').slice(1).join('.');
      currentDraftConfig.vpn[key] = value;
      if (typeof updateSaveBar === 'function') updateSaveBar();
    }
    enabledEl?.addEventListener('change', function (e) { pushDraft('vpn.enabled', !!e.target.checked); });
    protoEl?.addEventListener('change', function (e) { pushDraft('vpn.protocol', String(e.target.value || 'openvpn')); });
    nameEl?.addEventListener('change', function (e) { pushDraft('vpn.profileName', String(e.target.value || '')); });
    autoEl?.addEventListener('change', function (e) { pushDraft('vpn.autoConnect', !!e.target.checked); });
  }
}

// Die handgebauten Karten der früheren Sammelseite „Status“ dorthin setzen, wo
// man sie sucht. Es werden nur die Knoten umgehängt — alle IDs und damit alle
// Skripte bleiben unverändert. Zuordnung über die Kartenüberschrift.
const STATUS_CARD_TARGETS = {
  'areaExtra-sys': ['Zugang', 'Config', 'Software', 'Betriebssystem', 'Datenbank-Engine', 'Dienst', 'Historie', 'Support-Bundle'],
  'areaExtra-shares': ['Handy-App', 'Installateurs-Portal', 'Fern-Support (Remote-Zugang)', 'Datenspende für die Forschung', 'Ortsnetz-Auslastung', 'Eingang für Home Assistant / Loxone']
};
const STATUS_CARD_TITLES = { Config: 'Konfiguration sichern & einspielen', Software: 'Updates', Dienst: 'Neustart', Historie: 'Historie importieren', Zugang: 'Zugangstoken' };

function relocateStatusCards() {
  const source = document.querySelector('#tab-system .config-grid');
  if (!source) return;
  const byTitle = new Map();
  for (const card of source.querySelectorAll(':scope > .config-group')) {
    const title = card.querySelector(':scope > .config-group-kicker')?.textContent.trim();
    if (title) byTitle.set(title, card);
  }
  for (const [targetId, titles] of Object.entries(STATUS_CARD_TARGETS)) {
    const target = document.getElementById(targetId);
    if (!target) continue;
    for (const title of titles) {
      const card = byTitle.get(title);
      if (!card) continue;
      const kicker = card.querySelector(':scope > .config-group-kicker');
      if (kicker && STATUS_CARD_TITLES[title]) kicker.textContent = STATUS_CARD_TITLES[title];
      target.appendChild(card);
    }
  }
}

function initSettingsPage() {
  relocateStatusCards();
  // Delegated change listeners on the three grid containers
  document.getElementById('settingsSearch')?.addEventListener('input', applySettingsSearch);
  for (const grid of document.querySelectorAll('.sa-area-grid')) {
    grid.addEventListener('change', (event) => {
      const input = event.target;
      if (!input?.dataset?.path) return;
      syncRenderedFieldsToDraft();
      updateSaveBar();
      if (input.dataset.path === 'manufacturer') settingsDiscoveryStates = {};
      if (fieldAffectsVisibility(input.dataset.path)) renderSettingsShell();
    });

    grid.addEventListener('click', (event) => {
      const runButton = event.target.closest('[data-discovery-run]');
      if (runButton) {
        triggerFieldDiscovery(runButton.dataset.discoveryRun).catch((error) => {
          setBanner(`Discovery fehlgeschlagen: ${error.message}`, 'error');
        });
        return;
      }

      const selectionButton = event.target.closest('[data-discovery-select-system]');
      if (!selectionButton) return;
      applyFieldDiscoverySelection(
        selectionButton.dataset.discoveryFieldPath,
        selectionButton.dataset.discoverySelectSystem
      );
    });
  }

  // Discard button resets draft to saved config and re-renders
  document.getElementById('discardBtn')?.addEventListener('click', () => {
    currentDraftConfig = clone(currentRawConfig);
    confirmedFields.clear();
    pricingPeriodsDraft = clone(currentRawConfig?.userEnergyPricing?.periods || []);
    pvPlantState = createPvPlantState(currentRawConfig, currentEffectiveConfig?.userEnergyPricing?.pvPlantsState || null);
    batteryStagesDraft = deserializeBatteryStages(currentRawConfig?.optimizer?.batteryStages);
    mispelChangesDraft = clone(currentRawConfig?.optimizer?.mispel?.changes || []);
    mispelChangesValidation = [];
    pricingPeriodsValidation = [];
    pvPlantsValidation = [];
    batteryStagesValidation = [];
    forecastStringsValidation = [];
    forecastStringsDraft = clone(currentRawConfig?.forecast?.pv?.strings || []);
    renderSettingsShell();
    updateSaveBar();
    setBanner('Änderungen verworfen.', 'info');
  });

  document.getElementById('reloadConfigBtn')?.addEventListener('click', () => loadConfig().catch((error) => {
    setBanner(`Neu laden fehlgeschlagen: ${error.message}`, 'error');
  }));

  document.getElementById('saveConfigBtn')?.addEventListener('click', () => saveCurrentForm().catch((error) => {
    setBanner(`Speichern fehlgeschlagen: ${error.message}`, 'error');
  }));

  // Aurora-Header "Speichern · ⌘S" — leitet auf die bestehende Save-Logik um
  function triggerHeaderSave() {
    saveCurrentForm().then((ok) => {
      showSettingsToast(ok === true ? 'Einstellungen gespeichert' : 'Nicht gespeichert');
    }).catch((error) => {
      setBanner(`Speichern fehlgeschlagen: ${error.message}`, 'error');
      showSettingsToast('Speichern fehlgeschlagen');
    });
  }
  document.getElementById('saveAllHeaderBtn')?.addEventListener('click', triggerHeaderSave);
  document.addEventListener('keydown', (e) => {
    if ((e.metaKey || e.ctrlKey) && (e.key === 's' || e.key === 'S')) {
      // nur, wenn die Settings-Seite aktiv im DOM ist
      if (!document.querySelector('.settings-aurora')) return;
      e.preventDefault();
      triggerHeaderSave();
    }
  });

  document.getElementById('exportConfigBtn')?.addEventListener('click', exportConfig);
  document.getElementById('refreshHealthBtn')?.addEventListener('click', () => loadHealth().catch((error) => {
    setHealthBanner(`Health-Status konnte nicht geladen werden: ${error.message}`, 'error');
  }));
  document.getElementById('restartServiceBtn')?.addEventListener('click', () => restartService().catch((error) => {
    setHealthBanner(`Restart fehlgeschlagen: ${error.message}`, 'error');
  }));

  // System Updates (OS packages)
  document.getElementById('checkSystemUpdatesBtn')?.addEventListener('click', checkSystemUpdates);
  document.getElementById('applySystemUpdatesBtn')?.addEventListener('click', applySystemUpdates);
  document.getElementById('dbEngineUpgradeBtn')?.addEventListener('click', upgradeTimescale);
  document.getElementById('rebootSystemBtn')?.addEventListener('click', async () => {
    // Plan 08-11 Task 1: replace native confirm() with branded dvConfirm modal.
    if (!(await window.dvConfirm('System wirklich neu starten? DVhub ist danach kurz nicht erreichbar.', {
      title: 'System neu starten',
      okLabel: 'Neu starten',
      variant: 'danger'
    }))) return;
    const resultEl = document.getElementById('rebootResult');
    if (resultEl) { resultEl.textContent = 'Neustart...'; setStatusClass(resultEl, 'warn'); }
    try {
      await apiFetch('/api/admin/system/reboot', { method: 'POST' });
      if (resultEl) { resultEl.textContent = 'System startet neu — Seite wird in 30s neu geladen...'; }
      setTimeout(() => window.location.reload(), 30000);
    } catch (e) {
      if (resultEl) { resultEl.textContent = 'Fehler: ' + e.message; setStatusClass(resultEl, 'err'); }
    }
  });
  loadSystemInfo();
  loadDbEngineStatus();
  loadStorageStatus();
  document.getElementById('storageProfileApplyBtn')?.addEventListener('click', applyStorageProfileSuggestion);

  document.getElementById('importConfigBtn')?.addEventListener('click', () => {
    document.getElementById('importConfigFile')?.click();
  });

  document.getElementById('importConfigFile')?.addEventListener('change', async (event) => {
    const file = event.target.files?.[0];
    await importConfigFromFile(file);
    event.target.value = '';
  });

  window.addEventListener('dvhub:unauthorized', () => {
    setBanner('Zugriff abgelehnt: Diesem Browser fehlt das API-Token dieser DVhub-Box, oder es stimmt nicht mehr. Lade die Seite neu, dann fragt DVhub danach.', 'error');
  });

  // Connection status banner
  apiFetch('/api/status').then(res => res.json()).then(status => {
    const banner = document.getElementById('connectionBanner');
    if (!banner) return;
    const ok = status?.victron?.connected;
    const vendor = window.DVhubCommon?.vendorName(status?.setup?.plant) || 'Anlage';
    banner.className = `config-banner ${ok ? 'success' : 'warn'}`;
    banner.textContent = ok
      ? `Verbunden mit ${status.victron?.host || vendor}`
      : `Keine Verbindung zur Anlage (${vendor}).`;
  }).catch(() => {
    const banner = document.getElementById('connectionBanner');
    if (banner) {
      banner.className = 'config-banner error';
      banner.textContent = 'Status konnte nicht geladen werden.';
    }
  });

  // Subpage-style nav (mockup port · 2026-05-13 follow-up).
  // Each rail item shows ONE section ("Unterseite") at a time and hides the
  // others — same behavior as the pre-mockup tab-switch but presented with
  // the new left-rail sidebar + section-head + field-pattern aesthetic.
  // Lazy inits still fire once at page-load: the panels exist in the DOM
  // (just `hidden`), so initVpnTab / loadHealth can populate
  // them eagerly without waiting for the user to click.
  const tabContainer = document.querySelector('.settings-tabs');
  if (tabContainer) {
    setTimeout(function () {
      try { initVpnTab(); } catch (_) { /* best-effort lazy-init */ }
      try { loadHealth().catch(function(){}); } catch (_) { /* best-effort lazy-init */ }
    }, 300);

    tabContainer.addEventListener('click', function (e) {
      var tab = e.target.closest('.settings-tab');
      if (!tab) return;
      var target = tab.dataset.tab;
      document.querySelectorAll('.settings-tab').forEach(function (t) { t.classList.remove('is-active'); });
      tab.classList.add('is-active');
      document.querySelectorAll('.settings-tab-panel').forEach(function (p) { p.hidden = true; });
      var panel = document.getElementById('tab-' + target);
      if (panel) panel.hidden = false;
      // New "subpage" starts at the top — matches macOS System Preferences UX.
      window.scrollTo({ top: 0, behavior: 'smooth' });
      history.replaceState(null, '', '#' + target);
      syncRenderedFieldsToDraft();
      // Phase 19: Forecast tab lazy-init — fires once per page load via the
      // window._forecastTabInit guard inside initForecastTab.
      if (target === 'forecast') {
        setTimeout(function () { try { initForecastTab(); } catch (_) { /* best-effort lazy-init */ } }, 0);
      }
      // Phase 21: EOS tab — bind the sync button on first activation.
      if (target === 'eos') {
        setTimeout(function () { try { initEosTab(); } catch (_) { /* best-effort lazy-init */ } }, 0);
      }
    });

    // Restore tab from URL hash on load.
    var hash = location.hash.replace('#', '');
    // M34: #plant/inbetriebnahme springt nach dem Laden der Konfiguration zum Datumsfeld.
    if (hash === 'plant/inbetriebnahme') { pendingCommissioningJump = true; hash = 'plant'; }
    // Alte Sprungmarken (vor der Gliederung nach Bereichen) weiterleiten.
    hash = ({ connection: 'plant', control: 'mode', services: 'prices' })[hash] || hash;
    window.addEventListener('hashchange', function () {
      if (location.hash === '#plant/inbetriebnahme') jumpToCommissioning();
    });
    if (hash) {
      var tabFromHash = document.querySelector('.settings-tab[data-tab="' + hash + '"]');
      if (tabFromHash) tabFromHash.click();
    }
  }

  loadConfig().catch((error) => {
    setBanner(`Konfiguration konnte nicht geladen werden: ${error.message}`, 'error');
  });
  loadPlantBatteryInfo();
  loadEosHorizonHint();
  loadHistoryImportStatus().then(() => {
    renderSettingsShell();
  }).catch((error) => {
    currentHistoryImportResult = { ok: false, error: error.message };
    renderSettingsShell();
  });
}

if (typeof document !== 'undefined') {
  initSettingsPage();
}

window.DVhubSettings = {
  activate: activateSettingsDestination,
  onTabSwitch: function(tabId) { syncRenderedFieldsToDraft(); }
};

/* =========================================================================
   Phase 19 — Forecast Inspector (initForecastTab)
   Polls /api/forecast/inspector/* every 30s while the tab is visible.
   License-aware: pre-fetches /api/license/state once and gates the 3 Pro
   sections (B4/B5) by toggling [data-pro-gated] + the .inspector-live-scaffold
   sibling. Stub renderers are placeholders that Plans 19-02..19-06 replace.
   The Pro-CTA click handler is delegated and idempotent.
   ========================================================================= */
var FORECAST_INSPECTOR_POLL_MS = 30000;
var FORECAST_INSPECTOR_COLD_YELLOW_DAYS = 2;
var FORECAST_INSPECTOR_COLD_RED_DAYS = 5;
var forecastInspectorPollTimer = null;
var forecastInspectorVisibilityHandler = null;
// Lazy chart.js instances keyed by data-inspector-spark slug. Sparklines are
// created on first render and updated in-place thereafter (no flicker).
var forecastInspectorSparkCharts = {};
// Plan 19-02 — fixed column order for the B1 PV-Provider table. `combined` is
// the ensemble output and rendered separately as the rightmost column.
var PV_INSPECTOR_PROVIDER_COLUMNS = ['solcast', 'forecast_solar', 'open_meteo', 'pvnode', 'vrm', 'pvlib'];

function setInspectorPollState(slug, state) {
  // Both the gated overlay and the live scaffold may exist for Pro sections.
  // Update all matching pills so the visible state is consistent regardless of
  // which scaffold is currently shown.
  var pills = document.querySelectorAll(
    '.config-group[data-inspector="' + slug + '"] .inspector-poll-state, ' +
    '.inspector-live-scaffold[data-inspector="' + slug + '"] .inspector-poll-state'
  );
  if (!pills || pills.length === 0) return;
  var labels = { live: 'LIVE', loading: 'LÄDT …', paused: 'PAUSIERT — TAB VERDECKT', error: 'FEHLER' };
  pills.forEach(function (pill) {
    pill.setAttribute('data-state', state);
    pill.textContent = labels[state] || '--';
  });
}

function setAllInspectorPollState(state) {
  ['pv-providers', 'load', 'eos'].forEach(function (s) { setInspectorPollState(s, state); });
}

function renderOptimizerColdBanner(payload) {
  var banner = document.getElementById('optimizerColdBanner');
  if (!banner) return;
  if (!payload || payload.ok === false) { banner.hidden = true; banner.textContent = ''; return; }
  var days = payload.daysSinceLastRun;
  if (days == null || days < FORECAST_INSPECTOR_COLD_YELLOW_DAYS) {
    banner.hidden = true;
    banner.classList.remove('warn', 'error');
    banner.textContent = '';
    return;
  }
  banner.hidden = false;
  var dateStr = '';
  if (payload.lastRunAt) {
    var d = new Date(payload.lastRunAt);
    if (!isNaN(d.getTime())) {
      dateStr = ('0' + d.getDate()).slice(-2) + '.' + ('0' + (d.getMonth() + 1)).slice(-2) + '.' + d.getFullYear();
    }
  }
  if (days >= FORECAST_INSPECTOR_COLD_RED_DAYS) {
    banner.classList.remove('warn'); banner.classList.add('error');
    banner.textContent = 'Optimizer ist seit ' + Math.floor(days) + ' Tagen kalt. Stage-2-Automatik liefert keine neuen Pläne mehr — bitte Optimizer-Status prüfen.';
  } else {
    banner.classList.remove('error'); banner.classList.add('warn');
    banner.textContent = 'Optimizer kalt seit ' + Math.floor(days) + ' Tagen.' + (dateStr ? ' Stage-2-Plan wurde zuletzt am ' + dateStr + ' berechnet.' : '');
  }
}

/* Stub renderers — Plans 19-03..19-05 replace these once their body methods ship. */

// Plan 19-02 helpers — kept local to the Forecast-Inspector block so they don't
// collide with other tabs. esc / format / sparkline helpers consumed only by
// renderPvProvidersInspector (and 19-03..05 once they ship — they can lift
// these to a shared util then).

function escHtmlForecastInspector(s) {
  // Mirror common.js escapeHtml() but avoid relying on it being globally
  // available at parse time (settings.js loads after common.js but renderers
  // are referenced from polling code that may fire before common.js evaluates
  // in older browsers).
  return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) {
    return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c];
  });
}

function formatBerlinTimeForecastInspector(isoTs) {
  try {
    var d = new Date(isoTs);
    if (isNaN(d.getTime())) return '--';
    return new Intl.DateTimeFormat('de-DE', {
      hour: '2-digit', minute: '2-digit',
      timeZone: 'Europe/Berlin', hour12: false,
    }).format(d);
  } catch (_) {
    return '--';
  }
}

function formatPowerForecastInspector(w) {
  if (w == null) return '--';
  var n = Number(w);
  if (!isFinite(n)) return '--';
  if (n === 0) return '--';
  return Math.round(n) + ' W';
}

function relativeAgeHoursForecastInspector(isoTs) {
  if (!isoTs) return '—';
  var d = new Date(isoTs);
  if (isNaN(d.getTime())) return '—';
  var hrs = Math.max(0, (Date.now() - d.getTime()) / 3600000);
  if (hrs < 1) return 'vor < 1 h';
  return 'vor ' + Math.floor(hrs) + ' h';
}

// Lazy chart.js sparkline — first call creates the chart, subsequent calls
// update the data without re-instantiating (avoids flicker on 30s polls).
function renderInspectorSparkline(canvas, points, color, fillColor) {
  if (!canvas || typeof Chart === 'undefined') return;
  var slug = canvas.getAttribute('data-inspector-spark');
  var labels = points.map(function (p) { return p.ts_utc; });
  var data = points.map(function (p) { return Number(p.power_w) || 0; });
  var existing = forecastInspectorSparkCharts[slug];
  if (existing) {
    existing.data.labels = labels;
    existing.data.datasets[0].data = data;
    existing.update('none');
    return;
  }
  forecastInspectorSparkCharts[slug] = new Chart(canvas.getContext('2d'), {
    type: 'line',
    data: {
      labels: labels,
      datasets: [{
        data: data,
        borderColor: color,
        backgroundColor: fillColor,
        borderWidth: 1.5,
        pointRadius: 0,
        tension: 0.3,
        fill: true,
      }],
    },
    options: {
      animation: false,
      responsive: true,
      maintainAspectRatio: false,
      plugins: { legend: { display: false }, tooltip: { enabled: false } },
      scales: { x: { display: false }, y: { display: false, beginAtZero: true } },
    },
  });
}

// Christin 19.11.2026: Zeilen für den Hinweis „Nicht im Ensemble“ im PV-Provider-Inspektor —
// je Dienst außerhalb des aktuellen Ensembles der Grund (providerStatus vom Server, dieselbe
// Einrichtungs-Regel wie der Prognose-Lauf). Pure → test/pv-provider-setup.test.js.
function pvProvidersOutOfEnsembleLines(payload, outOfEnsemble) {
  var lines = [];
  var fb = payload && payload.modelFallback;
  var labelOf = function (k) {
    var st = payload && payload.providerStatus && payload.providerStatus[k];
    return (st && st.label) || k;
  };
  if (fb) {
    lines.push('Gewählt ist „Nur ' + labelOf(fb.model) + '“, der Dienst ist aber nicht eingerichtet'
      + (fb.hint ? ' (' + fb.hint + ')' : '') + ' — DVhub rechnet mit den eingerichteten Diensten.');
  }
  var list = (outOfEnsemble || []).map(function (st) {
    if (st.status === 'not_configured') return st.label + ': nicht eingerichtet' + (st.hint ? ' – ' + st.hint : '');
    if (st.status === 'single' || st.status === 'leaving') return st.label + ': ' + (st.hint || '');
    return st.label + ': nicht im Ensemble' + (st.hint ? ' – ' + st.hint : '');
  });
  if (list.length) {
    lines.push('Nicht im Ensemble:');
    lines = lines.concat(list);
  }
  return lines;
}

// Zeilen der Tabelle „Prognose-Korrektur“. Pure → test/settings-pv-correction.test.js.
function pvCorrectionRows(payload) {
  return ((payload && payload.correction) || []).map(function (r) {
    var factor = r.factor == null
      ? (r.days < 5 ? 'lernt ' + r.days + '/5 Tage' : '–')
      : Number(r.factor).toFixed(2).replace('.', ',');
    var weight = r.weight == null ? '–' : Math.round(Number(r.weight) * 100) + ' %';
    var d = String(r.since || '').split('-');
    return [r.label || r.provider, factor, weight, d.length === 3 ? d[2] + '.' + d[1] + '.' + d[0].slice(2) : '–'];
  });
}

function renderPvCorrection(payload) {
  var box = document.querySelector('[data-inspector-box="pv-correction"]');
  var tbody = document.querySelector('[data-inspector-tbody="pv-correction"]');
  if (!box || !tbody) return;
  var rows = pvCorrectionRows(payload);
  box.classList.toggle('u-hidden', !rows.length);
  tbody.innerHTML = rows.map(function (r) {
    return '<tr>' + r.map(function (c) { return '<td>' + escHtmlForecastInspector(c) + '</td>'; }).join('') + '</tr>';
  }).join('');
}

function renderPvProvidersInspector(payload) {
  if (!payload || !payload.providers) return;
  var providers = payload.providers || {};

  // 1. Per-provider stats: active count + all-zero detection (Phase 18-01i regression flag).
  // Christin 19.11.2026: „aktiv“ heißt im Ensemble (providerStatus vom Server), nicht „hat Zeilen“ —
  // alte Zeilen nicht (mehr) eingerichteter Dienste zählten sonst mit.
  var pvStatus = payload.providerStatus || null;
  var activeProviders = 0;
  var allZeroByProvider = {};
  PV_INSPECTOR_PROVIDER_COLUMNS.concat(['combined']).forEach(function (m) {
    var slots = providers[m] || [];
    var hasNonZero = slots.some(function (s) { return Number(s.power_w) > 0; });
    if (!pvStatus && m !== 'combined' && hasNonZero) activeProviders++;
    allZeroByProvider[m] = slots.length > 0 && !hasNonZero;
  });
  var configuredProviders = 0;
  var outOfEnsemble = [];
  if (pvStatus) {
    activeProviders = (payload.meta && Number.isFinite(Number(payload.meta.ensembleMemberCount)))
      ? Number(payload.meta.ensembleMemberCount)
      : (payload.ensembleMembers || []).length;
    PV_INSPECTOR_PROVIDER_COLUMNS.forEach(function (m) {
      var st = pvStatus[m];
      if (!st) return;
      if (st.configured) configuredProviders++;
      if (st.status !== 'member') outOfEnsemble.push(st);
    });
  }
  // Spalten von Diensten, deren Zeilen nur noch Reste sind (nicht eingerichtet / nicht verwendbar).
  function pvColumnStale(m) {
    var st = pvStatus && pvStatus[m];
    return !!st && (st.status === 'not_configured' || st.status === 'not_applicable');
  }

  // 2. Union of timestamps across all providers (sorted ascending).
  var tsSet = {};
  Object.keys(providers).forEach(function (m) {
    (providers[m] || []).forEach(function (s) { tsSet[s.ts_utc] = true; });
  });
  var ts = Object.keys(tsSet).sort();

  // 3. Slot → model → power_w lookup so each row can index by provider O(1).
  var byTs = {};
  Object.keys(providers).forEach(function (m) {
    (providers[m] || []).forEach(function (s) {
      if (!byTs[s.ts_utc]) byTs[s.ts_utc] = {};
      byTs[s.ts_utc][m] = s.power_w;
    });
  });

  // 4. Summary-Karten — Aktive Provider, Ensemble aktiv, Datenalter.
  var oldestAcross = null;
  Object.keys(payload.oldestFetchedAt || {}).forEach(function (m) {
    if (pvColumnStale(m)) return; // Reste alter Einrichtungen machen die Daten nicht „alt“
    var fa = payload.oldestFetchedAt[m];
    if (!oldestAcross || (fa && fa < oldestAcross)) oldestAcross = fa;
  });
  var weightsLine = '';
  if (payload.ensembleActive && payload.ensembleWeights) {
    weightsLine = Object.keys(payload.ensembleWeights).map(function (k) {
      var v = Number(payload.ensembleWeights[k]);
      return escHtmlForecastInspector(k) + ' ' + (isFinite(v) ? v.toFixed(2) : '?');
    }).join(' · ');
  }
  // 19.1-08: build per-provider resolution badge line "open_meteo 60m · vrm 60m · forecast_solar 60m · solcast 30m"
  var resolutionLine = '';
  var resMap = payload.resolutionMinByProvider || {};
  var resKeys = Object.keys(resMap);
  if (resKeys.length) {
    resolutionLine = resKeys.map(function (k) {
      return escHtmlForecastInspector(k) + ' ' + escHtmlForecastInspector(String(resMap[k])) + 'm';
    }).join(' · ');
  }
  var summary = document.getElementById('inspector-summary-pv-providers');
  if (summary) {
    summary.innerHTML =
      '<div class="stat-card"><div class="stat-label">' + (pvStatus ? 'Im Ensemble' : 'Aktive Provider') + '</div>' +
        '<div class="stat-val">' + activeProviders + '</div>' +
        '<div class="stat-delta">' + (pvStatus
          ? 'von ' + configuredProviders + ' eingerichtet'
          : 'von ' + PV_INSPECTOR_PROVIDER_COLUMNS.length) + '</div></div>' +
      '<div class="stat-card"><div class="stat-label">Ensemble aktiv</div>' +
        '<div class="stat-val">' + (payload.ensembleActive ? 'ja' : 'nein') + '</div>' +
        '<div class="stat-delta">' + weightsLine + '</div></div>' +
      '<div class="stat-card"><div class="stat-label">Datenalter</div>' +
        '<div class="stat-val">' + escHtmlForecastInspector(relativeAgeHoursForecastInspector(oldestAcross)) + '</div>' +
        '<div class="stat-delta" title="Auflösung der Originaldaten pro Provider — 60m/30m werden in der Tabelle auf 15m-Slots forward-gefüllt.">' + resolutionLine + '</div></div>';
  }

  // 4b. Wer nicht im Ensemble ist, und warum (Christin 19.11.2026).
  var pvBanner = document.querySelector('[data-inspector-banner="pv-providers"]');
  if (pvBanner) {
    var lines = pvProvidersOutOfEnsembleLines(payload, outOfEnsemble);
    if (lines.length) {
      pvBanner.classList.remove('u-hidden');
      pvBanner.classList.toggle('warn', !!payload.modelFallback);
      pvBanner.innerHTML = lines.map(function (l) { return '<div>' + escHtmlForecastInspector(l) + '</div>'; }).join('');
    } else {
      pvBanner.classList.add('u-hidden');
      pvBanner.innerHTML = '';
    }
  }

  renderPvCorrection(payload);

  // 5. Detail-meta — slot count + window length.
  var meta = document.querySelector('[data-inspector-meta="pv-providers"]');
  if (meta) meta.textContent = ts.length + ' Slots · 24 h';

  // 6. Detail-Tabelle — 1 row per slot, 5 provider cols + 1 ensemble col.
  // Provider-column cells get .data-row--warning when that provider had
  // power_w=0 across all 24 h slots (Solcast 18-01i regression indicator).
  // Tooltip via title="" attribute, escHtml for all interpolated values.
  var tbody = document.querySelector('[data-inspector-tbody="pv-providers"]');
  if (tbody) {
    var html = '';
    for (var i = 0; i < ts.length; i++) {
      var t = ts[i];
      var slot = byTs[t] || {};
      html += '<tr>';
      html += '<td>' + escHtmlForecastInspector(formatBerlinTimeForecastInspector(t)) + '</td>';
      PV_INSPECTOR_PROVIDER_COLUMNS.forEach(function (m) {
        var v = slot[m];
        if (pvColumnStale(m)) {
          // Rest eines früheren Laufs: gedimmt, Grund im Tooltip — kein Ensemble-Mitglied.
          html += '<td class="data-cell--stale" title="' + escHtmlForecastInspector('Nicht im Ensemble: ' + (pvStatus[m].hint || 'nicht eingerichtet')) + '">' +
            escHtmlForecastInspector(formatPowerForecastInspector(v)) + '</td>';
        } else if (allZeroByProvider[m]) {
          html += '<td class="data-row--warning" title="Provider lieferte 0 W für 24 h. Siehe Phase 18-01i.">' +
            escHtmlForecastInspector(formatPowerForecastInspector(v)) + '</td>';
        } else {
          html += '<td>' + escHtmlForecastInspector(formatPowerForecastInspector(v)) + '</td>';
        }
      });
      html += '<td>' + escHtmlForecastInspector(formatPowerForecastInspector(slot.combined)) + '</td>';
      html += '</tr>';
    }
    if (!ts.length) {
      html = '<tr><td colspan="8" class="dv-log-empty">Keine PV-Forecast-Daten — prüfe Phase 18-01i.</td></tr>';
    }
    tbody.innerHTML = html;
  }

  // 7. Sparkline — combined (ensemble) if present, else first non-empty provider.
  // Aurora cyan accent (#34dbff) per UI-SPEC §"B1 PV-Providers".
  var sparkPoints = (providers.combined && providers.combined.length)
    ? providers.combined
    : (providers.solcast && providers.solcast.length
        ? providers.solcast
        : []);
  var canvas = document.querySelector('canvas[data-inspector-spark="pv-ensemble"]');
  renderInspectorSparkline(canvas, sparkPoints, '#34dbff', 'rgba(52,219,255,0.10)');
}

// Plan 19.1-05 — table shows ONE 'sql_weekday' column that merges real-rollup
// (model='sql_weekday') and cold-start fallback (model='sql_weekday_fallback').
// Per-slot the renderer prefers the real value if present, else falls back to
// the fallback row, AND tags the cell as cold-start so the visual warning
// surfaces only where it's still active. statsforecast keeps its own column.
var LOAD_INSPECTOR_MODEL_COLUMNS = ['sql_weekday', 'statsforecast'];

function renderLoadInspector(payload) {
  if (!payload || !payload.models) return;
  var models = payload.models || {};
  var actual = payload.actual || [];
  var fallbackActive = !!(payload.meta && payload.meta.sqlWeekdayFallbackActive);

  // 19.1-05: collect timestamps from ALL model rows (incl. fallback) + actual.
  var SQL_BACKING_KEYS = ['sql_weekday', 'sql_weekday_fallback'];
  var tsSet = {};
  SQL_BACKING_KEYS.concat(['statsforecast']).forEach(function (m) {
    (models[m] || []).forEach(function (s) { tsSet[s.ts_utc] = true; });
  });
  actual.forEach(function (a) { tsSet[a.ts_utc] = true; });
  var ts = Object.keys(tsSet).sort();

  // 2. Slot → {column: power_w, actual: power_w, isColdStart: bool} lookup.
  //    For the merged 'sql_weekday' column, prefer real-rollup over fallback
  //    per slot and remember which one provided the value (isColdStart flag
  //    drives the per-cell warning tint).
  var byTs = {};
  (models.statsforecast || []).forEach(function (s) {
    if (!byTs[s.ts_utc]) byTs[s.ts_utc] = {};
    byTs[s.ts_utc].statsforecast = s.power_w;
  });
  (models.sql_weekday_fallback || []).forEach(function (s) {
    if (!byTs[s.ts_utc]) byTs[s.ts_utc] = {};
    byTs[s.ts_utc].sql_weekday = s.power_w;
    byTs[s.ts_utc].isColdStart = true;
  });
  // Real-rollup wins over fallback for the same ts.
  (models.sql_weekday || []).forEach(function (s) {
    if (!byTs[s.ts_utc]) byTs[s.ts_utc] = {};
    byTs[s.ts_utc].sql_weekday = s.power_w;
    byTs[s.ts_utc].isColdStart = false;
  });
  actual.forEach(function (a) {
    if (!byTs[a.ts_utc]) byTs[a.ts_utc] = {};
    byTs[a.ts_utc].actual = a.power_w;
  });

  // 3. Summary-Karten — SQL-weekday state, Actuals geladen, Forecast-Slots.
  var summary = document.getElementById('inspector-summary-load');
  if (summary) {
    var sqlWeekdayState = fallbackActive
      ? 'Fallback'
      : ((models.sql_weekday && models.sql_weekday.length) ? 'aktiv' : 'aus');
    summary.innerHTML =
      '<div class="stat-card"><div class="stat-label">SQL weekday</div>' +
        '<div class="stat-val">' + escHtmlForecastInspector(sqlWeekdayState) + '</div>' +
        (fallbackActive
          ? '<div class="stat-delta" title="Siehe Phase 18-01k">Fallback 800 W</div>'
          : '<div class="stat-delta"></div>') +
      '</div>' +
      '<div class="stat-card"><div class="stat-label">Actuals geladen</div>' +
        '<div class="stat-val">' + actual.length + '</div>' +
        '<div class="stat-delta">Slots</div></div>' +
      '<div class="stat-card"><div class="stat-label">Forecast-Slots</div>' +
        '<div class="stat-val">' + (payload.meta ? (payload.meta.rowCount || 0) : 0) + '</div>' +
        '<div class="stat-delta"></div></div>';
  }

  // 4. Detail-meta — slot count + window length.
  var meta = document.querySelector('[data-inspector-meta="load"]');
  if (meta) meta.textContent = ts.length + ' Slots · 24 h';

  // 5. Detail-Tabelle — 1 row per slot, 2 forecast cols + 1 actual col.
  // 19.1-05: per-cell warning tint on 'sql_weekday' only when THAT slot came
  // from the fallback (isColdStart=true), not all slots.
  var tbody = document.querySelector('[data-inspector-tbody="load"]');
  if (tbody) {
    var html = '';
    for (var i = 0; i < ts.length; i++) {
      var t = ts[i];
      var slot = byTs[t] || {};
      html += '<tr>';
      html += '<td>' + escHtmlForecastInspector(formatBerlinTimeForecastInspector(t)) + '</td>';
      LOAD_INSPECTOR_MODEL_COLUMNS.forEach(function (m) {
        var v = slot[m];
        if (m === 'sql_weekday' && slot.isColdStart) {
          html += '<td class="data-row--warning" title="Kaltstart: weniger als 7 Stunden mit gemessenem Hausverbrauch — Konstante (Standard 800 W).">' +
            escHtmlForecastInspector(formatPowerForecastInspector(v)) + ' ⚠</td>';
        } else {
          html += '<td>' + escHtmlForecastInspector(formatPowerForecastInspector(v)) + '</td>';
        }
      });
      html += '<td>' + escHtmlForecastInspector(formatPowerForecastInspector(slot.actual)) + '</td>';
      html += '</tr>';
    }
    if (!ts.length) {
      html = '<tr><td colspan="4" class="dv-log-empty">Keine Load-Forecast-Daten — sql_weekday und sf laden gerade.</td></tr>';
    }
    tbody.innerHTML = html;
  }

  // 6. Sparkline — statsforecast preferred (B2 accent --blue/#1f8dff per UI-SPEC);
  //    sql_weekday fallback when sf is empty.
  var sparkData = (models.statsforecast && models.statsforecast.length)
    ? models.statsforecast
    : (models.sql_weekday || []);
  var canvas = document.querySelector('canvas[data-inspector-spark="load-sf"]');
  renderInspectorSparkline(canvas, sparkData, '#1f8dff', 'rgba(31,141,255,0.10)');
}
// Phase 19 Plan 19-05 — B4 EOS-Output Inspector renderer.
//
// Consumes the GET /api/forecast/inspector/eos envelope built by
// services/forecast/inspector.js#getEos(). Reason-aware empty-state banners
// per 19-UI-SPEC §Empty States ("EOS-Service deaktiviert"). All untrusted
// payload values pass through escHtmlForecastInspector before innerHTML
// (T-19-22 XSS mitigation per 19-05 §threat_model).
// T-RESERVE-VISIBILITY (Christin 2026-07-20): Die Übernacht-Reserve-Gates des
// EOS-Forks (price-aware Release, Wasserfall) sind systemd-Env der eos.service
// — sie waren in der GUI komplett unsichtbar, obwohl aktiv. Diese Karte zeigt
// den WIRKSAMEN Zustand read-only; konfiguriert wird weiterhin über
// /etc/systemd/system/eos.service.d/ (bewusst: Deploy-Kopplung an EOS-Restart).
// available:false (EOS remote / Verzeichnis nicht lesbar) → ehrlich "?" zeigen.
function renderEosReserveCard(reserve) {
  var val, delta;
  if (!reserve || !reserve.available) {
    val = '?';
    delta = 'nicht ermittelbar (EOS remote?)';
  } else {
    var g = reserve.gates || {};
    if (!g.priceAware && !g.waterfall && g.overnightReserve !== true) {
      val = 'aus';
      delta = 'keine Reserve-Gates gesetzt';
    } else {
      val = 'aktiv' + (g.waterfall ? ' · Wasserfall' : '');
      var parts = [];
      if (typeof g.releaseMargin === 'number') parts.push('Marge ' + Math.round(g.releaseMargin * 100) + ' %');
      if (typeof g.safetyFloorWh === 'number') parts.push('Puffer ' + (g.safetyFloorWh / 1000).toFixed(1).replace('.', ',') + ' kWh');
      parts.push('via eos.service (systemd)');
      delta = parts.join(' · ');
    }
  }
  return '<div class="stat-card">' +
    '<div class="stat-label">Nacht-Reserve</div>' +
    '<div class="stat-val">' + escHtmlForecastInspector(val) + '</div>' +
    '<div class="stat-delta">' + escHtmlForecastInspector(delta) + '</div>' +
  '</div>';
}

// EOS antwortet, rechnet aber nicht mehr (Feldfall 2026-10-15): „online“ und ein
// Plan vom Vorabend. Ab 2 h Planalter oder einem hängenden Lauf zeigt die Karte
// einen Hinweis mit Knopf „EOS neu starten“ (POST /api/eos/restart).
var EOS_PLAN_STALE_MS = 2 * 3600 * 1000;

function eosStaleInfoForecastInspector(payload) {
  var run = payload.run || {};
  var rs = payload.restart || null;
  var gen = payload.output && payload.output.generatedAt ? Date.parse(payload.output.generatedAt) : NaN;
  var done = run.lastDoneAt ? Date.parse(run.lastDoneAt) : NaN;
  var newest = Math.max(isFinite(gen) ? gen : 0, isFinite(done) ? done : 0);
  var ageMs = newest ? Date.now() - newest : null;
  var stalledMin = rs && typeof rs.stalledForMin === 'number' ? rs.stalledForMin : null;
  return {
    stale: (ageMs !== null && ageMs > EOS_PLAN_STALE_MS) || stalledMin !== null,
    ageMs: ageMs,
    stalledMin: stalledMin,
    lastError: run.lastError || null,
    restart: rs
  };
}

function eosRestartHintForecastInspector(rs) {
  if (!rs) return '';
  if (rs.restarting) return 'EOS wird gerade neu gestartet …';
  if (!rs.canRestart) {
    // Docker ohne Wächter (ältere docker/compose.yml): Container von Hand neu starten
    // oder die Compose-Datei aktualisieren, dann kann DVhub es selbst (2026-10-18).
    if (rs.reason === 'container') return 'EOS läuft als eigener Container ohne Wächter — bitte dort neu starten (docker compose restart eos) oder docker/compose.yml aktualisieren, dann startet DVhub EOS selbst neu.';
    if (rs.reason === 'remote') return 'EOS läuft auf einem anderen Gerät — bitte dort neu starten.';
    return '';
  }
  var last = rs.lastRestart;
  if (last && last.ok === false && last.error) return 'Letzter Neustart fehlgeschlagen: ' + last.error;
  return rs.stallRestartMin > 0
    ? 'DVhub startet EOS automatisch neu, wenn ein Lauf länger als ' + rs.stallRestartMin + ' min dauert.'
    : '';
}

function appendEosRestartControlForecastInspector(banner, rs) {
  if (!banner || !rs) return;
  var hint = eosRestartHintForecastInspector(rs);
  if (hint) {
    var p = document.createElement('div');
    p.className = 'eos-restart-hint';
    p.textContent = hint;
    banner.appendChild(p);
  }
  if (!rs.canRestart || rs.restarting) return;
  var btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'btn btn-small';
  btn.textContent = 'EOS neu starten';
  var result = document.createElement('span');
  result.className = 'eos-restart-result';
  btn.addEventListener('click', async function () {
    btn.disabled = true;
    result.textContent = ' EOS wird neu gestartet …';
    try {
      var r = await apiFetch('/api/eos/restart', { method: 'POST' });
      var j = await r.json().catch(function () { return {}; });
      if (r.status === 429) result.textContent = ' Gerade erst neu gestartet — bitte einen Moment warten.';
      else if (!r.ok) result.textContent = ' Neustart nicht möglich: ' + (j.detail || j.error || r.status);
      else result.textContent = ' Neustart angestoßen. Der neue Plan erscheint nach dem nächsten Lauf (einige Minuten).';
    } catch (e) {
      result.textContent = ' Neustart fehlgeschlagen: ' + (e && e.message ? e.message : e);
    }
  });
  var row = document.createElement('div');
  row.className = 'eos-restart-row';
  row.appendChild(btn);
  row.appendChild(result);
  banner.appendChild(row);
}

// OHMRAKEL42 (Beta): gesperrte Läufe (mit Feldnamen) und nicht abbildbare Werte.
function appendOhmNoticeForecastInspector(banner, notice) {
  if (!banner || !notice || !notice.text) return;
  banner.classList.remove('u-hidden');
  if (notice.severity === 'error') { banner.classList.remove('warn'); banner.classList.add('error'); }
  else if (!banner.classList.contains('error')) banner.classList.add('warn');
  var line = document.createElement('div');
  line.textContent = notice.text;
  banner.appendChild(line);
}

function renderEosInspector(payload) {
  if (!payload) return;

  var summary = document.getElementById('inspector-summary-eos');
  var banner = document.querySelector('[data-inspector-banner="eos"]');
  var tbody = document.querySelector('[data-inspector-tbody="eos"]');
  var meta = document.querySelector('[data-inspector-meta="eos"]');

  // available:false → render empty-state. EOS-off is the most common case on
  // dev hosts (eos.service is opt-in) and during EOS upgrades on prod.
  if (!payload.available) {
    if (summary) {
      summary.innerHTML =
        '<div class="stat-card"><div class="stat-label">EOS</div><div class="stat-val">' + (payload.reason === 'eos_not_answering' ? 'antwortet nicht' : 'aus') + '</div></div>' +
        '<div class="stat-card"><div class="stat-label">Push</div><div class="stat-val">--</div></div>' +
        '<div class="stat-card"><div class="stat-label">Pull-Slots</div><div class="stat-val">--</div></div>';
    }
    if (banner) {
      banner.classList.remove('u-hidden');
      banner.classList.remove('error');
      banner.classList.add('warn');
      banner.textContent = (payload.reason === 'eos_not_answering')
        ? 'EOS ist eingeschaltet, antwortet aber gerade nicht — es rechnet, startet neu oder ist überlastet. DVhub fährt solange den letzten Plan weiter. Diese Ansicht füllt sich, sobald EOS wieder antwortet.'
        : (payload.reason === 'eos_off')
          ? 'EOS ist ausgeschaltet. Einschalten unter Einstellungen → Betriebsart (Stellung „EOS“).'
          : 'EOS-Daten nicht verfügbar.';
      if (payload.reason === 'eos_not_answering') appendEosRestartControlForecastInspector(banner, payload.restart);
      appendOhmNoticeForecastInspector(banner, payload.ohmNotice);
    }
    if (tbody) tbody.innerHTML = '<tr><td colspan="4" class="dv-log-empty">' + (payload.reason === 'eos_not_answering' ? 'EOS antwortet gerade nicht.' : 'EOS aus.') + '</td></tr>';
    if (meta) meta.textContent = '--';
    return;
  }

  // Phase 19.1-01: available:true + reason:'eos_not_configured' → EOS läuft,
  // aber automatische Optimierung ist in EOS' eigener Config nicht aktiviert.
  // Surfaced as a yellow .warn banner with actionable text. Distinct from 'eos_off' which means the service is
  // not running at all.
  if (payload.reason === 'eos_not_configured') {
    if (banner) {
      banner.classList.remove('u-hidden');
      banner.classList.remove('error');
      banner.classList.add('warn');
      banner.textContent = 'Die automatische Optimierung ist noch nicht eingerichtet. Bitte unter Einstellungen → EOS-Daten „Mit DVhub-Werten synchronisieren“ drücken.';
    }
  } else if (banner) {
    // available:true — clear banner if it was previously visible.
    banner.classList.add('u-hidden');
    banner.classList.remove('warn');
    banner.classList.remove('error');
    banner.textContent = '';
  }

  var staleInfo = eosStaleInfoForecastInspector(payload);
  if (staleInfo.stale && banner && payload.reason !== 'eos_not_configured') {
    banner.classList.remove('u-hidden');
    banner.classList.remove('error');
    banner.classList.add('warn');
    var ageH = staleInfo.ageMs !== null ? Math.floor(staleInfo.ageMs / 3600000) : null;
    banner.textContent = staleInfo.stalledMin !== null
      ? ('EOS rechnet seit ' + staleInfo.stalledMin + ' min an einem Lauf, der sonst wenige Minuten dauert — vermutlich hängt EOS. Bis dahin gilt der letzte Plan.')
      : ('Der EOS-Plan ist ' + (ageH !== null ? ageH + ' h' : 'lange') + ' alt — EOS antwortet, rechnet aber keinen neuen Plan.' +
         (staleInfo.lastError ? ' Letzter Fehler: ' + staleInfo.lastError + '.' : ''));
    appendEosRestartControlForecastInspector(banner, staleInfo.restart);
  }

  appendOhmNoticeForecastInspector(banner, payload.ohmNotice);

  var push = payload.push || {};
  var pull = payload.pull || {};
  var slots = (pull && Array.isArray(pull.slots)) ? pull.slots : [];

  if (summary) {
    var pushStateLabel = push.ok ? 'ok' : ('Fehler: ' + (push.error || 'unbekannt'));
    var pushDelta = push.payloadSummary
      ? ('pv ' + (push.payloadSummary.pvSlotCount || 0) +
         ' · load ' + (push.payloadSummary.loadSlotCount || 0) +
         ' · preis ' + (push.payloadSummary.priceSlotCount || 0))
      : '';
    var pullDelta = pull.ok ? '' : (pull.error || 'unbekannt');
    // Plan und Push-Ergebnis kommen aus DVhubs Ablage, nicht live von EOS:
    // die Zeiten sagen, von wann sie sind.
    var hhmm = function (iso) {
      var d = iso ? new Date(iso) : null;
      return d && !isNaN(d.getTime()) ? d.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' }) : null;
    };
    var eosStatus = payload.eos && payload.eos.status;
    var eosStateLabel = staleInfo.stalledMin !== null ? 'hängt'
      : eosStatus === 'busy' ? 'rechnet' : eosStatus === 'down' ? 'antwortet nicht'
      : staleInfo.stale ? 'online, Plan veraltet' : 'online';
    var planStand = hhmm(pull.at) ? ('Plan von ' + hhmm(pull.at)) : 'noch kein Plan';
    if (hhmm(push.at)) pushDelta += (pushDelta ? ' · ' : '') + hhmm(push.at);
    summary.innerHTML =
      '<div class="stat-card">' +
        '<div class="stat-label">EOS</div>' +
        '<div class="stat-val">' + escHtmlForecastInspector(eosStateLabel) + '</div>' +
        '<div class="stat-delta">' + escHtmlForecastInspector(planStand) + '</div>' +
      '</div>' +
      '<div class="stat-card">' +
        '<div class="stat-label">Push</div>' +
        '<div class="stat-val">' + escHtmlForecastInspector(pushStateLabel) + '</div>' +
        (pushDelta ? ('<div class="stat-delta">' + escHtmlForecastInspector(pushDelta) + '</div>') : '') +
      '</div>' +
      '<div class="stat-card">' +
        '<div class="stat-label">Pull-Slots</div>' +
        '<div class="stat-val">' + slots.length + '</div>' +
        (pullDelta ? ('<div class="stat-delta">' + escHtmlForecastInspector(pullDelta) + '</div>') : '') +
      '</div>' +
      renderEosReserveCard(payload.reserve);
  }

  if (meta) meta.textContent = slots.length + ' Slots · 24 h';

  // EOS OUTPUT view (operator request 2026-05-29): this card shows what EOS
  // *delivers* — its optimised trajectory (predicted battery SoC, grid flows,
  // per-slot costs) from /v1/energy-management/optimization/solution, at 15-min
  // resolution. The input forecasts WE push (PV/Last/Preis) live in the
  // PV-Provider card, so they are intentionally NOT repeated here.
  var detailsBody = document.getElementById('inspector-table-eos');
  if (!detailsBody) return;

  var output = payload.output || null;
  var outRows = (output && Array.isArray(output.rows)) ? output.rows : [];
  var kpis = (output && output.kpis) ? output.kpis : {};

  function eur(v) { return (typeof v === 'number' && isFinite(v)) ? v.toFixed(2) + ' €' : '–'; }
  function kwh(v) { return (typeof v === 'number' && isFinite(v)) ? (v / 1000).toFixed(1) + ' kWh' : '–'; }
  var slotLbl = (output && output.slotMinutes) ? (output.slotMinutes + '-min') : '';
  var genLbl = (output && output.generatedAt) ? formatBerlinTimeForecastInspector(output.generatedAt) : '';
  var summaryLine = outRows.length
    ? ('EOS-Ergebnis: Kosten ' + eur(kpis.totalCostsAmt) + ' · Erlös ' + eur(kpis.totalRevenuesAmt) +
       ' · Verluste ' + kwh(kpis.totalLossesWh) + '  ·  ' + outRows.length + ' Slots' +
       (slotLbl ? ' (' + slotLbl + ')' : '') + (genLbl ? '  ·  Stand ' + genLbl : ''))
    : '';

  if (!outRows.length) {
    var hint = push.ok
      ? 'EOS hat seit dem letzten Start von DVhub noch kein Ergebnis geliefert. Ein Lauf dauert je nach Gerät 5 bis 15 Minuten; danach erscheint der Plan hier.'
      : ('EOS-Push fehlgeschlagen: ' + escHtmlForecastInspector(push.error || 'unbekannt') + '. Ohne Eingangsdaten rechnet EOS keinen Plan.');
    detailsBody.innerHTML = '<div class="eos-subtbl-empty">' + hint + '</div>';
    return;
  }

  // What EOS plans to DO per slot — derived from its own predicted SoC trajectory
  // (Δ vs previous 15-min slot) combined with the grid flow + PV. Clearer than
  // the raw operation_mode_id and works even though the solution frame reports
  // dispatch implicitly via SoC/grid rather than a single action field.
  // The real Zeitplan-Hebel EOS' slot maps to (backend: eos-zeitplan-map.js) —
  // the actual lever the kleine Börsenautomatik / Zeitplan would pull, so the
  // operator can judge "macht EOS in der Vorhersage die richtigen Sachen?".
  // Falls back to the old SoC-delta heuristic if the backend predates this.
  function actionCell(r, prevSocPct) {
    if (typeof r.zeitplanAction === 'string') {
      switch (r.zeitplanAction) {
        case 'co_export':  return { html: '⚡ PV+Akku einspeisen', cls: 'plan-export' };
        case 'battery_export': return { html: '⚡ Akku einspeisen', cls: 'plan-export' };
        case 'pv_export':  return { html: '⚡ PV-Überschuss', cls: 'plan-export' };
        case 'pv_charge_export': return { html: '☀⚡ Akku lädt + Überschuss', cls: 'plan-export' };
        case 'charge':     return { html: '☀ Akku lädt (PV)', cls: 'plan-pv-charge' };
        case 'grid_draw':  return { html: '⊘ Netzbezug', cls: 'plan-grid-disabled' };
        // Echtes Halten (Entladen verboten, Netz deckt Last) — Text vom Server,
        // er unterscheidet „Akku halten“ mit und ohne Netzbezug.
        case 'battery_hold': return { html: '⏸ ' + (r.zeitplanLabel || 'Akku halten'), cls: 'plan-grid-disabled' };
        // 'hold' = Eigenverbrauch: Netz ≈ 0, der Akku versorgt das Haus (24.11.2026).
        case 'hold':       return { html: '→ Eigenverbrauch', cls: 'plan-self' };
        default:           return { html: escHtmlForecastInspector(r.zeitplanLabel || r.zeitplanAction), cls: 'plan-self' };
      }
    }
    var soc = r.socPct;
    var d = (typeof soc === 'number' && typeof prevSocPct === 'number') ? soc - prevSocPct : 0;
    var feedin = (typeof r.gridFeedinWh === 'number' && r.gridFeedinWh > 1);
    var bezug = (typeof r.gridConsumptionWh === 'number' && r.gridConsumptionWh > 1);
    var pv = (typeof r.pvWh === 'number' && r.pvWh > 50);
    if (feedin) return { html: '⚡ Einspeisen', cls: 'plan-export' };
    if (d >= 1) return pv ? { html: '☀ PV-Laden', cls: 'plan-pv-charge' }
                          : { html: '⤵ Netz-Laden', cls: 'plan-grid-charge' };
    if (d <= -1) return { html: '↓ Entladen', cls: 'plan-self' };
    if (bezug) return { html: '⊘ Halten (Netz)', cls: 'plan-grid-disabled' };
    return { html: '→ Eigenverbrauch', cls: 'plan-self' };
  }
  // Grid flow per slot: consumption (Bezug) vs feed-in (Einspeisung), Wh.
  // Label kept short (arrow + value) — direction is in the arrow, the
  // "Bezug/Einspeisung" wording is already implied by the Handlung column.
  function gridCell(bezugWh, einspWh) {
    var b = (typeof bezugWh === 'number' && bezugWh > 1) ? bezugWh : 0;
    var e = (typeof einspWh === 'number' && einspWh > 1) ? einspWh : 0;
    if (e > b) return { html: '↑ ' + Math.round(e) + ' Wh', cls: 'plan-export' };
    if (b > 0) return { html: '↓ ' + Math.round(b) + ' Wh', cls: 'plan-grid-charge' };
    return { html: '–', cls: '' };
  }

  var trs = '';
  var prevSoc = null;
  for (var x = 0; x < outRows.length; x++) {
    var r = outRows[x];
    var when = formatBerlinTimeForecastInspector(r.ts_utc);
    var act = actionCell(r, prevSoc);
    var grid = gridCell(r.gridConsumptionWh, r.gridFeedinWh);
    // Net cost per slot in ct: costs minus revenue (negative = net earnings).
    var costNum = (typeof r.costsAmt === 'number' ? r.costsAmt : 0) - (typeof r.revenueAmt === 'number' ? r.revenueAmt : 0);
    var costStr = isFinite(costNum) ? (costNum * 100).toFixed(1) + ' ct' : '–';
    var pvStr = (typeof r.pvWh === 'number' && isFinite(r.pvWh) && r.pvWh > 1) ? Math.round(r.pvWh) + ' Wh' : '–';
    var loadStr = (typeof r.loadWh === 'number' && isFinite(r.loadWh) && r.loadWh > 0) ? Math.round(r.loadWh) + ' Wh' : '–';
    var priceStr = (typeof r.priceCtKwh === 'number' && isFinite(r.priceCtKwh)) ? r.priceCtKwh.toFixed(1) + ' ct' : '–';
    // Spot / Börsenpreis = what export (Einspeisung) earns; shown next to the
    // fixed import price so the buy-vs-sell gap per slot is visible.
    var feedInStr = (typeof r.feedInCtKwh === 'number' && isFinite(r.feedInCtKwh)) ? r.feedInCtKwh.toFixed(1) + ' ct' : '–';
    // WS1: DVhub→Victron grid setpoint this slot WOULD command if EOS drove the
    // battery (display only — EOS is still display-only, nothing is written).
    // +W = Bezug/Laden (draw from grid), -W = Einspeisen/Entladen (feed grid).
    // Prefer the Zeitplan-Hebel setpoint (what the lever would command); fall
    // back to the raw net-grid setpoint for an older backend. For PV+Akku
    // co-export, append the battery share so the operator sees how much of the
    // export is battery (≤16 kW AC) vs PV.
    var sp = (typeof r.zeitplanGridSetpointW === 'number') ? r.zeitplanGridSetpointW : r.dvhubSetpointW;
    var spStr = '–', spCls = '';
    if (typeof sp === 'number' && isFinite(sp)) {
      if (sp <= -1) {
        spStr = '↑ ' + Math.abs(sp) + ' W';
        if ((r.zeitplanAction === 'co_export' || r.zeitplanAction === 'battery_export') && typeof r.zeitplanBatteryExportW === 'number' && r.zeitplanBatteryExportW > 0) {
          spStr += ' (Akku ' + Math.round(r.zeitplanBatteryExportW) + ')';
        }
        spCls = 'plan-export';
      }
      else if (sp >= 1) { spStr = '↓ ' + sp + ' W'; spCls = 'plan-grid-charge'; }
      else { spStr = '0 W'; spCls = 'plan-self'; }
    }
    trs += '<tr>' +
      '<td>' + escHtmlForecastInspector(when) + '</td>' +
      '<td class="num">' + escHtmlForecastInspector(r.socPct != null ? (r.socPct + ' %') : '–') + '</td>' +
      '<td class="' + act.cls + '">' + escHtmlForecastInspector(act.html) + '</td>' +
      '<td class="' + grid.cls + '">' + escHtmlForecastInspector(grid.html) + '</td>' +
      '<td class="' + spCls + ' num">' + escHtmlForecastInspector(spStr) + '</td>' +
      '<td class="num">' + escHtmlForecastInspector(priceStr) + '</td>' +
      '<td class="num">' + escHtmlForecastInspector(feedInStr) + '</td>' +
      '<td class="num">' + escHtmlForecastInspector(pvStr) + '</td>' +
      '<td class="num">' + escHtmlForecastInspector(loadStr) + '</td>' +
      '<td class="num">' + escHtmlForecastInspector(costStr) + '</td>' +
      '</tr>';
    if (r.socPct != null) prevSoc = r.socPct;
  }
  detailsBody.innerHTML =
    // Layout/compaction for all 8 columns lives in settings.css
    // (.eos-merged-table + .eos-merged-scroll). CSP forbids inline <style> and
    // style= attributes here — earlier inline attempts were silently blocked
    // (style-src), which is why the cached 600px min-width kept clipping the
    // table. Keep all styling in the stylesheet. (2026-05-29)
    '<div class="eos-merged-meta">' + escHtmlForecastInspector(summaryLine) + '</div>' +
    '<div class="data-table-scroll eos-merged-scroll" tabindex="0">' +
      '<table class="data-table dv-log-table eos-merged-table">' +
        '<thead><tr>' +
          '<th scope="col">Zeit</th>' +
          '<th scope="col" class="num">SoC</th>' +
          '<th scope="col">Handlung</th>' +
          '<th scope="col">Netz</th>' +
          '<th scope="col" class="num">Sollwert</th>' +
          '<th scope="col" class="num">Bezug</th>' +
          '<th scope="col" class="num">Börse</th>' +
          '<th scope="col" class="num">PV</th>' +
          '<th scope="col" class="num">Last</th>' +
          '<th scope="col" class="num">Kosten</th>' +
        '</tr></thead>' +
        '<tbody>' + trs + '</tbody>' +
      '</table>' +
    '</div>' +
    (output && output.truncated
      ? ('<div class="eos-subtbl-empty">… ' + (output.totalCount - outRows.length) + ' weitere Slots (Anzeige gekürzt)</div>')
      : '');
}
// renderStage2BacktestResult ENTFERNT 2026-05-23 — Backtest-Karte aus Settings
// raus. Backend (getStage2 / /api/forecast/inspector/stage2) 2026-07-02
// ebenfalls entfernt (Stage 2++ / predictivePreEmpty komplett aus dem Code).

function isInspectorProActive() {
  var cache = window._licenseStateCache;
  return !!(cache && cache.status === 'active');
}

function inspectorWindowParams() {
  // Default window per CONTEXT D-03: now → now + 24h
  var now = new Date();
  var end = new Date(now.getTime() + 24 * 3600 * 1000);
  return '?from=' + encodeURIComponent(now.toISOString()) + '&to=' + encodeURIComponent(end.toISOString());
}

function pollOnceForecastInspector() {
  if (typeof apiFetch !== 'function') return;
  setAllInspectorPollState('loading');
  var qs = inspectorWindowParams();

  apiFetch('/api/forecast/inspector/optimizer-cold').then(function (r) { return r.json(); }).then(function (j) {
    if (j && j.ok !== false) renderOptimizerColdBanner(j);
  }).catch(function () { /* swallow — banner stays in last state */ });

  apiFetch('/api/forecast/inspector/pv-providers' + qs).then(function (r) { return r.ok ? r.json() : { ok: false }; }).then(function (j) {
    if (j && j.ok) { renderPvProvidersInspector(j); setInspectorPollState('pv-providers', 'live'); }
    else if (j && j.error === 'not_implemented') { setInspectorPollState('pv-providers', 'loading'); }
    else { setInspectorPollState('pv-providers', 'error'); }
  }).catch(function () { setInspectorPollState('pv-providers', 'error'); });

  apiFetch('/api/forecast/inspector/load' + qs).then(function (r) { return r.ok ? r.json() : { ok: false }; }).then(function (j) {
    if (j && j.ok) { renderLoadInspector(j); setInspectorPollState('load', 'live'); }
    else if (j && j.error === 'not_implemented') { setInspectorPollState('load', 'loading'); }
    else { setInspectorPollState('load', 'error'); }
  }).catch(function () { setInspectorPollState('load', 'error'); });

  if (isInspectorProActive()) {
    apiFetch('/api/forecast/inspector/eos' + qs).then(function (r) { return r.ok ? r.json() : { ok: false }; }).then(function (j) {
      if (j && j.ok) { renderEosInspector(j); setInspectorPollState('eos', 'live'); }
      else if (j && j.error === 'not_implemented') { setInspectorPollState('eos', 'loading'); }
      else { setInspectorPollState('eos', 'error'); }
    }).catch(function () { setInspectorPollState('eos', 'error'); });
  }
}

function startInspectorPoll() {
  if (forecastInspectorPollTimer != null) return;
  pollOnceForecastInspector();
  forecastInspectorPollTimer = setInterval(pollOnceForecastInspector, FORECAST_INSPECTOR_POLL_MS);
}

function stopInspectorPoll() {
  if (forecastInspectorPollTimer == null) return;
  clearInterval(forecastInspectorPollTimer);
  forecastInspectorPollTimer = null;
}

function applyProGateState() {
  var active = isInspectorProActive();
  ['eos'].forEach(function (slug) {
    var section = document.querySelector('.config-group[data-inspector="' + slug + '"]');
    if (!section) return;
    var liveScaffold = section.querySelector('.inspector-live-scaffold[data-inspector="' + slug + '"]');
    if (active) {
      section.removeAttribute('data-pro-gated');
      if (liveScaffold) liveScaffold.hidden = false;
    } else {
      section.setAttribute('data-pro-gated', 'true');
      if (liveScaffold) liveScaffold.hidden = true;
    }
  });
}

function bindProGateCta() {
  // Delegated handler — survives content swaps; idempotent guard so we don't
  // double-bind if initForecastTab is called twice.
  if (window._forecastTabProCtaBound) return;
  window._forecastTabProCtaBound = true;
  document.addEventListener('click', function (e) {
    var btn = e.target && e.target.closest ? e.target.closest('.pro-gate-banner-cta') : null;
    if (!btn) return;
    var feat = btn.dataset.proFeature || '';
    e.preventDefault();
    if (typeof window.openProRequired === 'function') {
      try { window.openProRequired(feat); return; } catch (_) { /* fall through */ }
    }
    // Fallback when Phase 17-06 Pro-Modal is not yet shipped: navigate to the
    // license anchor on the same settings page.
    window.location.hash = '#license';
  });
}

// bindBacktestForm ENTFERNT 2026-05-23 — Backtest-Karte aus Settings raus.

function initForecastTab() {
  if (typeof apiFetch !== 'function') return;
  if (window._forecastTabInit) return;
  window._forecastTabInit = true;

  // 1. License pre-fetch — caches state for the page lifetime so the 30s
  // polling loop can skip Pro endpoints when license is inactive (saves a
  // wasted round-trip + a noisy 403 in /api/log).
  apiFetch('/api/license/state').then(function (r) { return r.ok ? r.json() : { status: 'none' }; }).then(function (state) {
    window._licenseStateCache = state || { status: 'none' };
  }).catch(function () {
    window._licenseStateCache = { status: 'none' };
  }).then(function () {
    applyProGateState();
    bindProGateCta();
    startInspectorPoll();
  });

  // 2. Visibility-gate listener (idempotent — single attach per page load)
  if (!forecastInspectorVisibilityHandler) {
    forecastInspectorVisibilityHandler = function () {
      if (document.visibilityState === 'visible') {
        startInspectorPoll();
      } else {
        stopInspectorPoll();
        setAllInspectorPollState('paused');
      }
    };
    document.addEventListener('visibilitychange', forecastInspectorVisibilityHandler);
  }
}

/* =========================================================================
   Phase 17 Plan 17-05 — License section bindings
   =========================================================================
   Wires the License-section markup added to settings.html in Plan 17-05
   Task 1 against the four backend endpoints introduced by Plan 17-03:
     - GET  /api/license/state      → load + render current state on page open
     - POST /api/license/activate   → submit a new key (trimmed)
     - POST /api/license/revalidate → "Jetzt prüfen" (D-20 optimistic loading)
     - POST /api/license/remove     → dvConfirm + clear local license
   All DOM updates are CSP-clean: textContent + classList + hidden +
   dataset.status. No innerHTML and no inline-style mutation paths (the
   csp-lint + plan verification grep enforce this contract).
   Plaintext key is never displayed — only the masked fingerprint from the
   backend (key_fingerprint, last-4 chars).
   ========================================================================= */
(function initLicenseSection() {
  if (typeof document === 'undefined') return;
  const section = document.getElementById('license');
  if (!section) return;
  const chip = section.querySelector('.chip.license-status');
  const chipLabel = section.querySelector('.license-status-label');
  const input = section.querySelector('#licenseKeyInput');
  const inputField = input ? input.closest('.field') : null;
  const meta = section.querySelector('.license-meta');
  const fingerprintEl = section.querySelector('.license-fingerprint');
  const lastCheckEl = section.querySelector('.license-last-check');
  const expiryEl = section.querySelector('.license-expiry');
  const activateBtn = section.querySelector('#licenseActivateBtn');
  const recheckBtn = section.querySelector('#licenseRecheckBtn');
  const bindBtn = section.querySelector('#licenseBindBtn');
  const removeBtn = section.querySelector('#licenseRemoveBtn');
  const bindingEl = section.querySelector('.license-binding');

  // Status → German label (per UI-SPEC §Copywriting Contract).
  const LABELS = {
    active: 'Aktiv',
    expired: 'Abgelaufen',
    suspended: 'Pausiert',
    invalid: 'Ungültig',
    none: 'Keine Lizenz'
  };

  // 25 hours: per UI-SPEC, a status of "active" with last_check_ok_at older
  // than 25h means the daily poller has missed a beat (permissive-offline
  // window). Render an explicit "letzte Prüfung fehlgeschlagen" suffix.
  const STALE_CHECK_MS = 25 * 60 * 60 * 1000;

  function formatRelativeTime(iso) {
    if (!iso) return '';
    const then = new Date(iso).getTime();
    if (!Number.isFinite(then)) return '';
    const diffMin = Math.max(0, Math.floor((Date.now() - then) / 60000));
    if (diffMin < 1) return 'gerade eben';
    if (diffMin < 60) return `vor ${diffMin} ${diffMin === 1 ? 'Minute' : 'Minuten'}`;
    const diffH = Math.floor(diffMin / 60);
    if (diffH < 24) return `vor ${diffH} ${diffH === 1 ? 'Stunde' : 'Stunden'}`;
    const diffD = Math.floor(diffH / 24);
    return `vor ${diffD} ${diffD === 1 ? 'Tag' : 'Tagen'}`;
  }

  function formatDate(iso) {
    if (!iso) return '';
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return '';
    try {
      return new Intl.DateTimeFormat('de-DE', { day: '2-digit', month: '2-digit', year: 'numeric' }).format(d);
    } catch {
      return d.toLocaleDateString('de-DE');
    }
  }

  function render(state) {
    const status = (state && state.status) || 'none';
    if (chip) chip.dataset.status = status;

    let label = LABELS[status] || status;
    if (status === 'active' && state.last_check_ok_at) {
      const ageMs = Date.now() - new Date(state.last_check_ok_at).getTime();
      if (Number.isFinite(ageMs) && ageMs > STALE_CHECK_MS) {
        label = 'Aktiv (letzte Prüfung fehlgeschlagen)';
      }
    }
    if (chipLabel) chipLabel.textContent = label;

    // State-table per UI-SPEC §"1. License-Section":
    //   none     → input visible, only Activate button, no meta
    //   invalid  → input visible (preserves user input), only Activate, no meta
    //   active/expired/suspended → input hidden, Recheck + Remove visible, meta visible
    const showInput = (status === 'none' || status === 'invalid');
    // Stufe-C node-lock: the "An diese Box binden" action only makes sense for
    // an ACTIVE license that is NOT yet bound (no machine_id). Once bound, the
    // button is replaced by a "gebunden"-state line in the meta block.
    // Strix L-0002: „gebunden“ meldet der Dienst selbst (gültiges Machine-File
    // DIESER Box) — eine stehen gebliebene machine_id allein reicht nicht.
    const isBound = state && state.binding ? state.binding.state === 'bound' : !!(state && state.machine_id);
    if (inputField) inputField.hidden = !showInput;
    if (activateBtn) activateBtn.hidden = !showInput;
    if (recheckBtn) recheckBtn.hidden = showInput;
    if (bindBtn) bindBtn.hidden = showInput || status !== 'active' || isBound;
    if (removeBtn) removeBtn.hidden = showInput;
    if (meta) meta.hidden = showInput;

    if (meta && !meta.hidden) {
      const fp = state.key_fingerprint || 'XXXX';
      if (fingerprintEl) fingerprintEl.textContent = `Aktiver Schlüssel: DVHB-…${fp}`;
      if (lastCheckEl) {
        lastCheckEl.textContent = state.last_check_ok_at
          ? `Zuletzt geprüft: ${formatRelativeTime(state.last_check_ok_at)}`
          : '';
      }
      if (expiryEl) {
        expiryEl.textContent = state.subscription_until
          ? `Gültig bis: ${formatDate(state.subscription_until)}`
          : '';
      }
      if (bindingEl) {
        bindingEl.textContent = isBound ? '🔒 An diese Box gebunden' : '';
      }
    }

    // T-LICENSE-KWP-GATING Increment 4/5: Tarif-Deckel-Hinweis (Upgrade-Nudge).
    // Dynamisch erzeugtes/aktualisiertes Warn-Banner — kein HTML-Template-Eingriff
    // nötig. Deckt DECLARED (capacity_ok=false) + MEASURED (plant_exceeds_license,
    // Kulanzfrist/Gate) ab. Kein Cap-Tarif / kein Über-Tarif → Banner ausblenden.
    const capMsg = licenseCapacityMessage(state);
    let capWarn = section.querySelector('.license-capacity-warn');
    if (capMsg) {
      if (!capWarn) {
        capWarn = document.createElement('div');
        capWarn.className = 'config-banner warn license-capacity-warn';
        if (meta && meta.parentNode) meta.parentNode.insertBefore(capWarn, meta.nextSibling);
        else section.appendChild(capWarn);
      }
      capWarn.textContent = capMsg;
      capWarn.hidden = false;
    } else if (capWarn) {
      capWarn.hidden = true;
      capWarn.textContent = '';
    }

    // Strix L-0001/L-0002/L-0005: Bindung / Online-Prüfung — klarer Hinweis
    // statt still „unbegrenzt“ oder kommentarlos ohne Pro.
    const bindMsg = [licenseBindingMessage(state), licenseCheckProblemMessage(state)].filter(Boolean).join(' ');
    let bindWarn = section.querySelector('.license-binding-warn');
    if (bindMsg) {
      if (!bindWarn) {
        bindWarn = document.createElement('div');
        bindWarn.className = 'config-banner warn license-binding-warn';
        if (meta && meta.parentNode) meta.parentNode.insertBefore(bindWarn, meta.nextSibling);
        else section.appendChild(bindWarn);
      }
      bindWarn.textContent = bindMsg;
      bindWarn.hidden = false;
    } else if (bindWarn) {
      bindWarn.hidden = true;
      bindWarn.textContent = '';
    }
  }

  function mapErrorToToast(result, httpStatus) {
    const r = result || {};
    const kept = licenseKeptText(r);
    if (kept) return kept;
    if (r.status === 'invalid') return 'Lizenzschlüssel ungültig. Bitte prüfe die Eingabe.';
    if (r.status === 'expired') return 'Diese Lizenz ist abgelaufen.';
    if (r.status === 'suspended') return 'Diese Lizenz wurde pausiert. Kontaktiere den Support.';
    if (r.error === 'server_error') return 'license.dvhub.de aktuell nicht erreichbar. Der Status bleibt unverändert.';
    if (r.error === 'keygen_account_not_configured') return 'Lizenz-Server ist nicht konfiguriert. Setze licensing.keygenAccount in der config.';
    if (r.error === 'no_license_active') return 'Keine Lizenz aktiv — bitte zuerst aktivieren.';
    if (r.error === 'empty_key') return 'Bitte Lizenzschlüssel eingeben.';
    if (r.error === 'invalid_json') return 'Ungültige Anfrage.';
    // Stufe-C node-lock (activate-node-lock) errors.
    const bindText = licenseBindErrorText(r);
    if (bindText) return bindText;
    if (r.error === 'no_appliance_id') return 'Keine Appliance-ID gefunden — Box-Bindung nicht möglich.';
    if (r.error === 'fingerprint_mismatch') return 'Die gebundene Kennung passt nicht zu dieser Box.';
    if (r.error === 'machine_file_invalid') return 'Das erhaltene Bindungs-Zertifikat ist ungültig.';
    if (r.error === 'no_machine_file' || r.error === 'no_account_public_key') return 'Box-Bindung fehlgeschlagen — bitte später erneut versuchen.';
    return `Lizenz-Fehler (${httpStatus || '?'}).`;
  }

  async function loadState() {
    if (typeof apiFetch !== 'function') return;
    try {
      const r = await apiFetch('/api/license/state');
      if (!r.ok) return;
      const state = await r.json();
      render(state);
    } catch {
      // silent — keep the markup default "none" until the operator acts
    }
  }

  if (activateBtn && input) {
    activateBtn.addEventListener('click', async () => {
      // T-LICENSE-KEYPASTE: Mail-Clients brechen lange Keys um — ALLE
      // Whitespaces (auch mitten im Key) entfernen, Keys enthalten selbst nie
      // welche. Backend normalisiert identisch (defense in depth).
      const key = (input.value || '').replace(/\s+/g, '');
      if (!key) {
        setBanner('Bitte Lizenzschlüssel eingeben', 'error');
        return;
      }
      activateBtn.disabled = true;
      const original = activateBtn.textContent;
      activateBtn.textContent = 'Wird geprüft …';
      try {
        const r = await apiFetch('/api/license/activate', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ key })
        });
        let result = {};
        try { result = await r.json(); } catch { /* keep default */ }
        if (r.ok && result.ok) {
          // T-LICENSE-AUTOBIND: die Aktivierung kaskadiert backend-seitig in
          // die Box-Bindung — das Ergebnis reist als result.nodeLock mit.
          if (result.nodeLock && result.nodeLock.ok) {
            showSettingsToast('Lizenz aktiviert und an diese Box gebunden.');
          } else if (result.nodeLock && !result.nodeLock.ok) {
            showSettingsToast('Lizenz aktiviert. Automatische Box-Bindung fehlgeschlagen ('
              + (result.nodeLock.reason || result.nodeLock.error || 'unbekannt')
              + ') — bitte unten "An diese Box binden" nutzen.');
          } else {
            showSettingsToast('Lizenz erfolgreich aktiviert.');
          }
          input.value = '';
        } else {
          showSettingsToast(mapErrorToToast(result, r.status));
        }
        await loadState();
      } catch (e) {
        showSettingsToast('Lizenz-Fehler: ' + (e && e.message ? e.message : 'unbekannt'));
      } finally {
        activateBtn.disabled = false;
        activateBtn.textContent = original;
      }
    });
  }

  if (recheckBtn) {
    recheckBtn.addEventListener('click', async () => {
      recheckBtn.disabled = true;
      const original = recheckBtn.textContent;
      recheckBtn.textContent = 'Wird geprüft …';
      try {
        const r = await apiFetch('/api/license/revalidate', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: '{}'
        });
        let result = {};
        try { result = await r.json(); } catch { /* keep default */ }
        if (r.ok && result.ok) {
          showSettingsToast('Lizenz erfolgreich geprüft.');
        } else {
          showSettingsToast(mapErrorToToast(result, r.status));
        }
        await loadState();
      } catch (e) {
        showSettingsToast('Lizenz-Fehler: ' + (e && e.message ? e.message : 'unbekannt'));
      } finally {
        recheckBtn.disabled = false;
        recheckBtn.textContent = original;
      }
    });
  }

  if (bindBtn) {
    bindBtn.addEventListener('click', async () => {
      const ok = await window.dvConfirm(
        'Damit wird diese Lizenz fest an diese Box gebunden. Auf einer anderen Box lässt sie sich danach nicht mehr aktivieren, ohne die Bindung zurückzusetzen.',
        { title: 'An diese Box binden?', okLabel: 'Binden', cancelLabel: 'Abbrechen' }
      );
      if (!ok) return;
      bindBtn.disabled = true;
      const original = bindBtn.textContent;
      bindBtn.textContent = 'Wird gebunden …';
      try {
        const r = await apiFetch('/api/license/activate-node-lock', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: '{}'
        });
        let result = {};
        try { result = await r.json(); } catch { /* keep default */ }
        if (r.ok && result.ok) {
          showSettingsToast('Lizenz an diese Box gebunden.');
        } else {
          showSettingsToast(mapErrorToToast(result, r.status));
        }
        await loadState();
      } catch (e) {
        showSettingsToast('Lizenz-Fehler: ' + (e && e.message ? e.message : 'unbekannt'));
      } finally {
        bindBtn.disabled = false;
        bindBtn.textContent = original;
      }
    });
  }

  if (removeBtn) {
    removeBtn.addEventListener('click', async () => {
      // dvConfirm signature is (message, opts) — see dvhub/public/dv-modal.js:113.
      const ok = await window.dvConfirm(
        'Damit verlierst du Zugriff auf alle Pro-Features. Du kannst die Lizenz jederzeit wieder aktivieren.',
        { title: 'Lizenz entfernen?', okLabel: 'Entfernen', cancelLabel: 'Abbrechen', variant: 'danger' }
      );
      if (!ok) return;
      try {
        await apiFetch('/api/license/remove', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: '{}'
        });
        showSettingsToast('Lizenz entfernt.');
      } catch {
        showSettingsToast('Fehler beim Entfernen.');
      }
      await loadState();
    });
  }

  // Initial fetch + anchor-scroll handling for /settings.html#license
  // (the Pro-Required-Modal CTA target — Plan 17-06).
  loadState();
  if (typeof window !== 'undefined' && window.location && window.location.hash === '#license') {
    const target = document.getElementById('license');
    if (target && typeof target.scrollIntoView === 'function') {
      try { target.scrollIntoView({ behavior: 'smooth', block: 'start' }); } catch { /* noop */ }
    }
  }

})();

// Not-Halt-Hinweis in den EOS-Einstellungen (Quelle: /api/status, common.js).
if (typeof window !== 'undefined') window.DVhubCommon?.watchNotHalt?.();

// Phase 21 (operator request 2026-05-23) — EOS-Settings-Sync.
// Hängt sich an den "Mit DVhub-Werten synchronisieren"-Button im neuen
// Settings → EOS-Tab. Beim Klick: POST /api/eos/sync-from-dvhub, das
// backend pusht DVhubs Batterie/Standort/EMS-Mode in die EOS-Config.
// WICHTIG: Modul-Scope (NICHT in der initLicenseSection-IIFE), damit der
// Aufruf in initSettingsPage() (EOS-Tab-Klick, ~Z.3484) die Funktion via
// Hoisting erreicht. Vorher lag die Definition in der IIFE → der Aufruf warf
// still einen ReferenceError (vom leeren catch verschluckt) und der Sync-Button
// wurde nie gebunden.
function initEosTab() {
  if (window._eosTabInit) return;
  window._eosTabInit = true;
  var btn = document.getElementById('eosSyncBtn');
  var result = document.getElementById('eosSyncResult');
  if (!btn || !result) return;
  btn.addEventListener('click', async function () {
    btn.disabled = true;
    var prevLabel = btn.textContent;
    btn.textContent = 'Synchronisiere ...';
    result.classList.remove('u-hidden', 'ok', 'warn', 'error');
    result.textContent = '';
    try {
      var resp = await apiFetch('/api/eos/sync-from-dvhub', { method: 'POST' });
      var body = await resp.json().catch(function () { return null; });
      if (!body) {
        result.classList.add('error');
        result.textContent = 'Antwort konnte nicht gelesen werden (HTTP ' + resp.status + ').';
        return;
      }
      var lines = [];
      for (var k in (body.results || {})) {
        var r = body.results[k];
        lines.push((r && r.ok ? '✓' : '✗') + ' ' + k +
          (r && !r.ok ? ' — ' + (r.body || r.error || 'HTTP ' + r.status) : ''));
      }
      result.classList.add(body.ok ? 'ok' : 'warn');
      result.textContent = (body.ok ? 'Sync erfolgreich:' : 'Sync mit Warnungen:') + '\n' + lines.join('\n');
    } catch (e) {
      result.classList.add('error');
      result.textContent = 'Netzwerkfehler beim Sync: ' + (e && e.message ? e.message : e);
    } finally {
      btn.disabled = false;
      btn.textContent = prevLabel;
    }
  });
}
