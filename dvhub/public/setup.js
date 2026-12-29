const common = typeof window !== 'undefined' ? window.DVhubCommon || {} : {};
const { apiFetch, setStoredApiToken } = common;
const tokenFetch = (...args) => (common.tokenFetch || common.apiFetch)(...args);

let setupDefinition = null;

const REVIEW_STEP_ID = 'review';

let setupWizardState = createSetupWizardState();
let setupDiscoveryStates = {};

function clone(value) {
  return value == null ? value : JSON.parse(JSON.stringify(value));
}

function getParts(path) {
  return String(path).split('.').filter(Boolean);
}

function hasPath(obj, path) {
  let current = obj;
  for (const part of getParts(path)) {
    if (!current || typeof current !== 'object' || !(part in current)) return false;
    current = current[part];
  }
  return true;
}

function getPath(obj, path, fallback = undefined) {
  let current = obj;
  for (const part of getParts(path)) {
    if (!current || typeof current !== 'object' || !(part in current)) return fallback;
    current = current[part];
  }
  return current;
}

function setPath(obj, path, value) {
  const parts = getParts(path);
  let current = obj;
  while (parts.length > 1) {
    const part = parts.shift();
    if (!current[part] || typeof current[part] !== 'object' || Array.isArray(current[part])) current[part] = {};
    current = current[part];
  }
  current[parts[0]] = value;
}

function inferSetupFieldValueType(field) {
  if (field.type === 'number') return 'number';
  if (field.type === 'boolean') return 'boolean';
  if (field.type === 'select' && Array.isArray(field.options) && field.options.length && field.options.every((option) => typeof option.value === 'number')) return 'number';
  return 'string';
}

function getSetupStepDefinitions(definitionLike = setupDefinition) {
  return (definitionLike?.setupWizard?.steps || [])
    .map((step, index) => ({
      ...step,
      index: Number.isInteger(step.index) ? step.index : index
    }))
    .sort((left, right) => left.index - right.index);
}

function getSetupFieldDefinitions(definitionLike = setupDefinition) {
  return (definitionLike?.fields || [])
    .filter((field) => field?.setup?.stepId)
    .map((field) => ({
      ...field,
      help: field.setup?.help || field.help || '',
      valueType: inferSetupFieldValueType(field)
    }))
    .sort((left, right) => {
      if (left.setup.stepId !== right.setup.stepId) return left.setup.stepId.localeCompare(right.setup.stepId);
      return (left.setup.order || 0) - (right.setup.order || 0);
    });
}

function resolveSetupStepId(stepId, steps = getSetupStepDefinitions()) {
  const validIds = new Set((steps || []).map((step) => step.id));
  if (validIds.has(stepId)) return stepId;
  return steps[0]?.id || '';
}

function getSetupFieldsForStep(stepId, definitionLike = setupDefinition) {
  return getSetupFieldDefinitions(definitionLike).filter((field) => field.setup?.stepId === stepId);
}

function matchesSetupVisibilityRule(state, rule) {
  if (!rule?.path) return true;
  return resolveWizardValue(state, rule.path) === rule.equals;
}

function isSetupFieldVisible(state, field) {
  const setup = field?.setup || {};
  if (Array.isArray(setup.visibleWhenTransport) && setup.visibleWhenTransport.length && !setup.visibleWhenTransport.includes(getSetupTransportMode(state))) return false;
  if (setup.visibleWhenPath && !matchesSetupVisibilityRule(state, setup.visibleWhenPath)) return false;
  if (setup.hiddenWhenPath && matchesSetupVisibilityRule(state, setup.hiddenWhenPath)) return false;
  if (!window.DVhubConnection.visible(resolveSetupManufacturer(state), field.path)) return false;
  return true;
}

function resolveSetupManufacturer(state) {
  return String(resolveWizardValue(state, 'manufacturer', '') || 'victron');
}

// Liste, „(Beta)“ im Namen und der Hinweis kommen vom Server, wie in den Einstellungen.
function setupManufacturerOptions(field) {
  return window.DVhubConnection.options(field?.options);
}

function setupBetaHint(field, manufacturer) {
  return window.DVhubConnection.hint(field?.options, field?.betaHint, manufacturer);
}

// Felder, die nur manche Hersteller haben: ohne Eingabe bleiben sie leer.
const isMqttPath = (path) => path.startsWith('victron.mqtt.');

// Was der Assistent speichert. Victron und vorhandene Configs wie bisher. Bei
// einem anderen Hersteller ohne Config nur die Eingaben, wie in den
// Einstellungen — sonst stünden die Victron-Vorgaben in der neuen config.json.
function buildSetupConfig(state) {
  const config = clone(state?.draftConfig || {});
  const manufacturer = resolveSetupManufacturer(state);
  const fields = getSetupFieldDefinitions(state?.definition || setupDefinition);
  const loaded = state?.baseConfig || state?.effectiveConfig || {};
  // Felder eines anderen Herstellers: Stand beim Laden, nicht die Eingabe.
  for (const field of fields.filter((f) => !window.DVhubConnection.visible(manufacturer, f.path))) {
    if (hasPath(loaded, field.path)) setPath(config, field.path, clone(getPath(loaded, field.path)));
    else deletePath(config, field.path, loaded);
  }
  if (manufacturer === 'victron' || state?.baseConfig) return config;
  const own = { manufacturer };
  // Nur der Schritt, den der Assistent zeigt.
  for (const field of fields.filter((f) => f.setup.stepId === 'transport')) {
    if (field.path === 'manufacturer' || !isSetupFieldVisible(state, field)) continue;
    const value = getPath(config, field.path);
    if (!isBlankValue(value)) setPath(own, field.path, value);
  }
  for (const path of ['optimizer.allowGridCharge', 'optimizer.allowGridDischarge']) {
    if (hasPath(config, path)) setPath(own, path, getPath(config, path));
  }
  return own;
}

// Pfad entfernen, samt dadurch leer gewordener Blöcke, die es vorher nicht gab.
function deletePath(obj, path, loaded) {
  const parts = getParts(path);
  for (let i = parts.length; i > 0; i--) {
    const parent = i > 1 ? getPath(obj, parts.slice(0, i - 1).join('.')) : obj;
    if (!parent || typeof parent !== 'object') continue;
    const key = parts[i - 1];
    if (i === parts.length) delete parent[key];
    else if (!hasPath(loaded, parts.slice(0, i).join('.')) && Object.keys(parent[key] || {}).length === 0) delete parent[key];
  }
}

function getVisibleSetupFieldsForStep(state, stepId) {
  return getSetupFieldsForStep(stepId, state?.definition || setupDefinition).filter((field) => isSetupFieldVisible(state, field));
}

function buildSetupSteps(definitionLike = setupDefinition) {
  const steps = getSetupStepDefinitions(definitionLike);
  const reviewStep = steps.find((step) => step.id === REVIEW_STEP_ID) || {
    id: REVIEW_STEP_ID,
    index: steps.length,
    label: `Schritt ${steps.length + 1}`,
    title: 'Prüfen & speichern',
    description: 'Die Zusammenfassung ist noch nicht gespeichert. Kontrolliere die wichtigsten Werte und klicke dann auf Jetzt speichern.'
  };
  return [...steps, reviewStep].map((step, index) => {
    const fields = getSetupFieldsForStep(step.id, definitionLike);
    return {
      ...step,
      index,
      fields: fields.map((field) => field.path),
      fieldCount: fields.length
    };
  });
}

function resolveWizardValue(state, path, fallback = undefined) {
  if (hasPath(state?.draftConfig, path)) return getPath(state.draftConfig, path);
  if (hasPath(state?.effectiveConfig, path)) return getPath(state.effectiveConfig, path);
  return fallback;
}

function createSetupDiscoveryState({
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

function getSetupFieldDiscoveryState(fieldPath) {
  return setupDiscoveryStates[fieldPath] || createSetupDiscoveryState();
}

function setSetupFieldDiscoveryState(fieldPath, state) {
  setupDiscoveryStates = {
    ...setupDiscoveryStates,
    [fieldPath]: state
  };
}

function resolveSetupDiscoveryManufacturer(state, field) {
  const manufacturerPath = field?.discovery?.manufacturerPath;
  if (!manufacturerPath) return '';
  return String(resolveWizardValue(state, manufacturerPath, '') || '').trim();
}

function buildSetupFieldRenderModel(state, field) {
  // MQTT-Felder zeigen nur Eingetragenes: die wirksame Vorgabe ist die Beispieladresse aus dem Victron-Profil.
  const value = isMqttPath(field.path)
    ? getPath(state?.draftConfig, field.path, '')
    : resolveWizardValue(state, field.path, field.type === 'boolean' ? false : '');
  // Die Netzwerksuche gibt es nur für Victron.
  if (!field?.discovery || resolveSetupManufacturer(state) !== 'victron') {
    return {
      value,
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

  const manufacturer = resolveSetupDiscoveryManufacturer(state, field);
  const discoveryState = createSetupDiscoveryState({
    ...getSetupFieldDiscoveryState(field.path),
    manufacturer
  });

  return {
    value,
    discovery: {
      ...discoveryState,
      visible: true,
      actionLabel: field.discovery.actionLabel || 'Find System IP'
    }
  };
}

function getSetupTransportMode(state) {
  return resolveWizardValue(state, 'victron.transport', 'modbus') === 'mqtt' ? 'mqtt' : 'modbus';
}

function buildValidationResult(summary, steps = []) {
  const fields = {};
  const stepState = {};
  for (const step of steps) {
    stepState[step.id] = { valid: true, errors: [] };
  }
  for (const entry of summary) {
    if (!stepState[entry.stepId]) stepState[entry.stepId] = { valid: true, errors: [] };
    stepState[entry.stepId].valid = false;
    stepState[entry.stepId].errors.push(entry.message);
    if (!fields[entry.path]) fields[entry.path] = [];
    fields[entry.path].push(entry.message);
  }
  return {
    fields,
    steps: stepState,
    summary,
    isBlocking: summary.length > 0
  };
}

function pushValidationError(summary, stepId, path, message) {
  summary.push({ stepId, path, message });
}

function isBlankValue(value) {
  return value === '' || value === null || value === undefined || (typeof value === 'string' && value.trim() === '');
}

function validateIntegerInRange(value, min, max) {
  if (isBlankValue(value)) return false;
  const normalized = Number(value);
  return Number.isInteger(normalized) && normalized >= min && normalized <= max;
}

function validateSetupWizardState(state) {
  const steps = buildSetupSteps(state?.definition || setupDefinition);
  const summary = [];
  const requireText = (stepId, path, message) => {
    if (String(resolveWizardValue(state, path, '') || '').trim()) return;
    pushValidationError(summary, stepId, path, message);
  };
  const requireInteger = (stepId, path, min, max, message) => {
    if (validateIntegerInRange(resolveWizardValue(state, path), min, max)) return;
    pushValidationError(summary, stepId, path, message);
  };
  const requireOption = (stepId, path, options, message) => {
    if (options.includes(resolveWizardValue(state, path))) return;
    pushValidationError(summary, stepId, path, message);
  };

  requireInteger('basics', 'httpPort', 1, 65535, 'Bitte einen gültigen Port zwischen 1 und 65535 eingeben.');

  const transportFields = getSetupFieldsForStep('transport', state?.definition || setupDefinition);
  const manufacturers = setupManufacturerOptions(transportFields.find((f) => f.path === 'manufacturer')).filter((o) => !o.error).map((o) => o.value);
  requireOption('transport', 'manufacturer', manufacturers, 'Bitte einen gültigen Hersteller wählen.');
  const broker = getPath(state?.draftConfig, 'victron.mqtt.broker', '');
  const errors = window.DVhubConnection.validate({
    manufacturer: resolveSetupManufacturer(state),
    host: resolveWizardValue(state, 'victron.host', ''),
    broker,
    topicPrefix: getPath(state?.draftConfig, 'victron.mqtt.topicPrefix', '')
  });
  if (errors.topicPrefix) pushValidationError(summary, 'transport', 'victron.mqtt.topicPrefix', errors.topicPrefix);
  if (errors.host) pushValidationError(summary, 'transport', 'victron.host', errors.host);
  // Ein unveränderter Altwert blockiert das Speichern nicht.
  if (errors.broker && broker !== getPath(state?.baseConfig, 'victron.mqtt.broker', undefined)) {
    pushValidationError(summary, 'transport', 'victron.mqtt.broker', errors.broker);
  }

  requireText('dv', 'modbusListenHost', 'Bitte den Modbus-Listen-Host angeben.');
  requireInteger('dv', 'modbusListenPort', 1, 65535, 'Bitte einen gültigen Port zwischen 1 und 65535 eingeben.');
  requireOption('dv', 'gridPositiveMeans', ['feed_in', 'grid_import'], 'Bitte eine gültige Vorzeichenlogik wählen.');

  requireText('services', 'schedule.timezone', 'Bitte eine Zeitzone für den Zeitplan angeben.');
  if (resolveWizardValue(state, 'epex.enabled', false)) {
    requireText('services', 'epex.bzn', 'Bitte die BZN für den EPEX-Dienst angeben.');
  }
  return {
    ...state,
    definition: clone(state?.definition || setupDefinition || {}),
    steps,
    stepOrder: steps.map((step) => step.id),
    activeStepId: resolveSetupStepId(state?.activeStepId, steps),
    transportMode: getSetupTransportMode(state),
    validation: buildValidationResult(summary, steps)
  };
}

function createSetupWizardState(payload = {}) {
  const definition = clone(payload.definition || setupDefinition || {});
  const steps = buildSetupSteps(definition);
  const freshDraft = !(payload.config && Object.keys(payload.config).length > 0);
  const initialStepId = resolveSetupStepId(payload.activeStepId, steps);
  const state = {
    definition,
    draftConfig: clone(
      payload.config && Object.keys(payload.config).length > 0
        ? payload.config
        : payload.effectiveConfig || {}
    ),
    effectiveConfig: clone(payload.effectiveConfig || {}),
    // Stand beim Laden (nur bei vorhandener Config): geht beim Speichern als
    // `base` mit, damit der Server nur Geändertes übernimmt (config-base-merge.js).
    baseConfig: payload.config && Object.keys(payload.config).length > 0 ? clone(payload.config) : null,
    meta: clone(payload.meta || {}),
    steps,
    stepOrder: steps.map((step) => step.id),
    activeStepId: initialStepId,
    visitedStepIds: Array.from(new Set(initialStepId ? [initialStepId] : [])),
    completedStepIds: [],
    transportMode: 'modbus',
    validation: buildValidationResult([], steps)
  };
  if (freshDraft) {
    for (const field of getSetupFieldDefinitions(definition).filter((f) => isMqttPath(f.path))) {
      deletePath(state.draftConfig, field.path, {});
    }
  }
  return validateSetupWizardState(state);
}

function updateSetupDraftValue(state, path, value) {
  const nextDraft = clone(state?.draftConfig || {});
  setPath(nextDraft, path, value);
  if (path === 'schedule.timezone') setPath(nextDraft, 'epex.timezone', value);
  return validateSetupWizardState({
    ...state,
    draftConfig: nextDraft
  });
}

function applyDiscoveredSystemToSetupState({ state, fieldPath, selectedSystem } = {}) {
  const nextState = updateSetupDraftValue(state, fieldPath, selectedSystem?.ipv4 || selectedSystem?.ip || selectedSystem?.ipv6 || '');
  setSetupFieldDiscoveryState(fieldPath, createSetupDiscoveryState({
    ...getSetupFieldDiscoveryState(fieldPath),
    manufacturer: resolveWizardValue(nextState, 'manufacturer', ''),
    selectedSystemId: selectedSystem?.id || ''
  }));
  return nextState;
}

function formatSetupDiscoveredSystemOption(system = {}) {
  const parts = [system.label || 'System', system.host || '-'];
  if (system.ipv4) parts.push(`IPv4: ${system.ipv4}`);
  if (system.ipv6) parts.push(`IPv6: ${system.ipv6}`);
  if (!system.ipv4 && !system.ipv6 && system.ip) parts.push(system.ip);
  return parts.join(' • ');
}

function setActiveSetupStep(state, requestedStepId) {
  const steps = state?.steps?.length ? state.steps : buildSetupSteps(state?.definition || setupDefinition);
  const activeStepId = resolveSetupStepId(requestedStepId, steps);
  return {
    ...state,
    steps,
    stepOrder: steps.map((step) => step.id),
    activeStepId,
    visitedStepIds: Array.from(new Set([...(state?.visitedStepIds || []), activeStepId]))
  };
}

function getCurrentStepIndex(state) {
  return Math.max(0, (state?.stepOrder || []).indexOf(state?.activeStepId));
}

function goToNextSetupStep(state) {
  const validatedState = validateSetupWizardState(state);
  const currentStepId = validatedState.activeStepId;
  if (!validatedState.validation.steps[currentStepId]?.valid) return validatedState;
  const currentIndex = getCurrentStepIndex(validatedState);
  const nextStepId = validatedState.stepOrder[currentIndex + 1] || currentStepId;
  if (nextStepId === REVIEW_STEP_ID && validatedState.validation.isBlocking) {
    validatedState.blockingMessage = 'Prüfung ist erst verfügbar, wenn alle Pflichtfelder ausgefüllt sind.';
    return validatedState;
  }
  return {
    ...setActiveSetupStep(validatedState, nextStepId),
    completedStepIds: Array.from(new Set([...(validatedState.completedStepIds || []), currentStepId]))
  };
}

function goToPreviousSetupStep(state) {
  const currentIndex = getCurrentStepIndex(state);
  const previousStepId = state?.stepOrder?.[currentIndex - 1] || state?.activeStepId;
  return setActiveSetupStep(state, previousStepId);
}


function hasOwnDraftValue(state, path) {
  return hasPath(state?.draftConfig, path) && !isBlankValue(getPath(state?.draftConfig, path));
}

function collectInheritedMeterNotes(state) {
  const effectiveHost = resolveWizardValue(state, 'meter.host', '');
  const effectivePort = resolveWizardValue(state, 'meter.port', '');
  const effectiveUnitId = resolveWizardValue(state, 'meter.unitId', '');
  const effectiveTimeout = resolveWizardValue(state, 'meter.timeoutMs', '');
  const notes = [];

  if (!hasOwnDraftValue(state, 'meter.host') && !isBlankValue(effectiveHost)) {
    notes.push(`Meter Host folgt automatisch der Victron-Verbindung: ${effectiveHost}.`);
  }
  if (!hasOwnDraftValue(state, 'meter.port') && !isBlankValue(effectivePort)) {
    notes.push(`Meter Port bleibt auf dem wirksamen Standard ${effectivePort}.`);
  }
  if (!hasOwnDraftValue(state, 'meter.unitId') && !isBlankValue(effectiveUnitId)) {
    notes.push(`Meter Unit ID übernimmt den wirksamen Wert ${effectiveUnitId}.`);
  }
  if (!hasOwnDraftValue(state, 'meter.timeoutMs') && !isBlankValue(effectiveTimeout)) {
    notes.push(`Meter Timeout bleibt beim wirksamen Wert ${effectiveTimeout} ms.`);
  }

  return notes;
}

function collectInheritedDvControlNotes(state) {
  const effectiveHost = resolveWizardValue(state, 'dvControl.feedExcessDcPv.host', '');
  const effectivePort = resolveWizardValue(state, 'dvControl.feedExcessDcPv.port', '');
  const effectiveUnitId = resolveWizardValue(state, 'dvControl.feedExcessDcPv.unitId', '');
  const notes = [];

  const usesInheritedConnection = !hasOwnDraftValue(state, 'dvControl.feedExcessDcPv.host')
    && !hasOwnDraftValue(state, 'dvControl.feedExcessDcPv.port')
    && !hasOwnDraftValue(state, 'dvControl.feedExcessDcPv.unitId')
    && !hasOwnDraftValue(state, 'dvControl.dontFeedExcessAcPv.host')
    && !hasOwnDraftValue(state, 'dvControl.dontFeedExcessAcPv.port')
    && !hasOwnDraftValue(state, 'dvControl.dontFeedExcessAcPv.unitId');

  if (usesInheritedConnection && !isBlankValue(effectiveHost)) {
    const target = `${effectiveHost}${isBlankValue(effectivePort) ? '' : `:${effectivePort}`}`;
    const unit = isBlankValue(effectiveUnitId) ? '' : ` (Unit ${effectiveUnitId})`;
    notes.push(`Die DV-Register folgen automatisch der wirksamen Victron-Verbindung ${target}${unit}.`);
  }

  return notes;
}


function validateSetupSubmissionConfig(config, state = setupWizardState) {
  const baseState = state || setupWizardState || {};
  return createSetupWizardState({
    definition: baseState.definition || setupDefinition,
    config: clone(config || {}),
    effectiveConfig: clone(config || {}),
    meta: clone(baseState.meta || {}),
    activeStepId: baseState.activeStepId
  });
}

function describeRestartPath(path) {
  if (path === 'httpPort') return 'Webserver-Port';
  if (path === 'modbusListenHost' || path === 'modbusListenPort') return 'DV Modbus Proxy';
  if (path === 'manufacturer') return 'Herstellerprofil';
  if (path === 'victron.host') return 'Anlagenadresse';
  return path;
}

function buildSetupSaveOutcome(payload, source = 'setup') {
  const warnings = Array.isArray(payload?.meta?.warnings) ? payload.meta.warnings : [];
  const restartItems = Array.from(new Set((Array.isArray(payload?.restartRequiredPaths) ? payload.restartRequiredPaths : []).map(describeRestartPath)));
  const title = source === 'import' ? 'Config importiert' : 'Setup gespeichert';
  // Hinweis der Box zum Import, kein Fehler (z. B. Sicherung ohne Netz-Standard: welcher Wert jetzt gilt).
  const hint = typeof payload?.hint === 'string' ? payload.hint.trim() : '';
  // Nicht dauerhaft gespeichert (Import: Zeitplan-Regeln gelten nur bis zum Neustart): ein Fehler, wie in den Einstellungen.
  const notice = payload?.persisted === false ? payload.notice || 'Ein Teil gilt nur bis zum Neustart.' : '';
  const kind = notice ? 'error' : payload?.restartRequired || warnings.length || hint ? 'warn' : 'success';
  const summary = payload?.restartRequired
    ? 'Ein Teil der Änderungen ist gespeichert, wird aber erst nach einem Dienst-Neustart oder einer neuen Verbindung wirksam.'
    : 'Die Kernkonfiguration ist gespeichert und die naechsten Schritte liegen jetzt in der Einrichtung.';
  const bannerParts = notice ? [`${title}.`, notice] : [title];
  if (payload?.restartRequired) bannerParts.push('Einige Einstellungen werden erst nach einem Dienst-Neustart aktiv.');
  if (warnings.length) bannerParts.push(`Bitte ${warnings.length === 1 ? 'die Warnung' : 'die Warnungen'} unten prüfen.`);
  if (hint) bannerParts.push(hint);
  bannerParts.push('Weiterleitung zum Leitstand...');
  const nextSteps = payload?.restartRequired
    ? ['Im Leitstand prüfen, ob alle Verbindungswerte aktiv sind.', 'Danach den DVhub-Dienst oder die betroffene Verbindung neu starten.']
    : ['Der Leitstand zeigt jetzt die Live-Daten deiner Anlage.'];
  return {
    title,
    kind,
    summary,
    banner: bannerParts.join(' '),
    warnings,
    restartItems,
    nextSteps,
    hint,
    redirectUrl: '/',
    // Mit Meldung oder Hinweis länger warten: Nach der Weiterleitung sind sie nicht mehr zu sehen.
    redirectDelayMs: notice || hint ? 9000 : payload?.restartRequired || warnings.length ? 2600 : 1800
  };
}

const setupWizardHelpers = {
  buildSetupConfig,
  setupBetaHint,
  setupManufacturerOptions,
  applyDiscoveredSystemToSetupState,
  buildSetupFieldRenderModel,
  buildSetupSaveOutcome,
  buildSetupSteps,
  collectInheritedDvControlNotes,
  collectInheritedMeterNotes,
  createSetupDiscoveryState,
  createSetupWizardState,
  formatSetupDiscoveredSystemOption,
  getSetupFieldsForStep,
  getSetupFieldDefinitions,
  getSetupStepDefinitions,
  getSetupTransportMode,
  getVisibleSetupFieldsForStep,
  goToNextSetupStep,
  goToPreviousSetupStep,
  resolveWizardValue,
  setActiveSetupStep,
  updateSetupDraftValue,
  validateSetupSubmissionConfig,
  validateSetupWizardState
};

if (typeof globalThis !== 'undefined') {
  globalThis.DVhubSetupWizard = setupWizardHelpers;
}

function buildSetupSaveBody(config, source, state) {
  const body = { config };
  // Der Assistent überschreibt bewusst, was eingetragen wurde (Konflikte ohne
  // Rückfrage); Unangetastetes behält den Stand der Box.
  if (source !== 'import' && state?.baseConfig) Object.assign(body, { base: state.baseConfig, overwriteConflicts: true });
  // Kaputte config.json auf der Box: nur nach ausdrücklicher Rückfrage ersetzen.
  if (state?.overwriteBrokenConfig === true) body.confirmOverwriteBrokenConfig = true;
  return body;
}

function brokenConfigSetupNotice(brokenCopy) {
  return brokenCopy
    ? `Die vorhandene config.json ist kaputt (kein gültiges JSON) und wurde als „${brokenCopy}“ gesichert. Reparieren und neu starten stellt die Einstellungen wieder her; der Assistent ersetzt sie sonst durch die Vorgaben plus deine Eingabe.`
    : 'Die vorhandene config.json ist kaputt (kein gültiges JSON). Der Assistent ersetzt sie durch die Vorgaben plus deine Eingabe.';
}

if (typeof globalThis !== 'undefined') globalThis.DVhubSetupWizard.buildSetupSaveBody = buildSetupSaveBody;

function setSetupWizardState(nextState) {
  setupDefinition = clone(nextState?.definition || setupDefinition || {});
  setupWizardState = validateSetupWizardState(nextState);
  return setupWizardState;
}

const SETUP_GROUP_ACCENTS = {
  basics: 'cyan',
  transport: 'green',
  dv: 'yellow',
  services: 'blue'
};

function createConfigGroup(label, accent) {
  const group = document.createElement('div');
  group.className = 'config-group';
  if (accent) group.dataset.accent = accent;
  const kicker = document.createElement('div');
  kicker.className = 'config-group-kicker';
  kicker.style.color = `var(--flow-${accent || 'green'})`;
  kicker.textContent = label;
  group.appendChild(kicker);
  return group;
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

function createConfigInput(field, value) {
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
    input.value = String(value);
  } else if (field.type === 'dynamicSelect') {
    input = document.createElement('select');
    input.className = 'config-select';
    const placeholder = document.createElement('option');
    placeholder.value = String(value || '');
    placeholder.textContent = value ? String(value) : 'Laden...';
    input.appendChild(placeholder);
    if (field.dynamicOptionsUrl) {
      (apiFetch ? apiFetch(field.dynamicOptionsUrl).then(r => r.json()) : fetch(field.dynamicOptionsUrl).then(r => r.json())).then(data => {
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
    input.type = field.type === 'number' ? 'number' : (field.type === 'time' ? 'time' : 'text');
    input.className = 'config-input';
    if (field.min !== undefined) input.min = field.min;
    if (field.max !== undefined) input.max = field.max;
    if (field.step !== undefined) input.step = field.step;
    input.value = value === null || value === undefined ? '' : String(value);
    const valStr = String(input.value);
    const charW = field.type === 'number' ? 10 : 8;
    input.style.width = `${Math.max(field.type === 'number' ? 80 : 120, valStr.length * charW + 30)}px`;
  }
  input.id = getFieldInputId(field.path);
  input.dataset.path = field.path;
  input.dataset.type = field.type;
  return input;
}

function buildMetaText(meta) {
  const parts = [
    `Datei: ${meta.path || '-'}`,
    `Vorhanden: ${meta.exists ? 'Ja' : 'Nein'}`,
    `Gültig: ${meta.valid ? 'Ja' : 'Nein'}`
  ];
  if (meta.parseError) parts.push(`Parse Fehler: ${meta.parseError}`);
  if (Array.isArray(meta.warnings) && meta.warnings.length) parts.push(`Warnungen: ${meta.warnings.length}`);
  return parts.join(' | ');
}

function setBanner(message, kind = 'info') {
  const element = document.getElementById('setupBanner');
  if (!element) return;
  element.textContent = message;
  element.className = `status-banner ${kind}`;
}

function updateMeta() {
  const element = document.getElementById('setupMeta');
  if (!element) return;
  element.textContent = buildMetaText(setupWizardState.meta || {});
}

function getFieldInputId(path) {
  return `setup_field_${path.replace(/[^a-zA-Z0-9]+/g, '_')}`;
}

function parseFieldElementValue(field, element) {
  if (!element) return undefined;
  if (field.type === 'boolean') return element.checked;
  if (field.valueType === 'number') return element.value === '' ? '' : Number(element.value);
  return String(element.value ?? '');
}

function summarizeBlockingErrors(state) {
  return state.validation.summary
    .slice(0, 2)
    .map((entry) => entry.message)
    .join(' ');
}


function renderSetupForm() {
  const grid = document.getElementById('setupGrid');
  if (!grid) return;
  grid.innerHTML = '';

  // Setup only shows the transport step (Victron plant connection)
  // All other settings are in /settings.html
  const SETUP_ONLY_STEPS = ['transport'];

  const steps = getSetupStepDefinitions();
  for (const step of steps) {
    if (!SETUP_ONLY_STEPS.includes(step.id)) continue;
    const fields = getVisibleSetupFieldsForStep(setupWizardState, step.id);
    if (!fields.length) continue;

    const accent = SETUP_GROUP_ACCENTS[step.id] || 'green';
    const group = createConfigGroup(step.title, accent);

    for (const field of fields) {
      const model = buildSetupFieldRenderModel(setupWizardState, field);
      const isManufacturer = field.path === 'manufacturer';
      const input = createConfigInput(isManufacturer ? { ...field, options: setupManufacturerOptions(field) } : field, model.value);
      const required = field.setup?.required || false;
      group.appendChild(createConfigRow(field.label, input, { required }));
      const betaHint = isManufacturer ? setupBetaHint(field, String(model.value)) : '';
      if (betaHint) {
        const note = document.createElement('p');
        note.className = 'setup-beta-hint';
        note.textContent = betaHint;
        group.appendChild(note);
      }

      // Discovery button — prominent styling
      if (model.discovery.visible) {
        const actions = document.createElement('div');
        actions.className = 'setup-discovery-actions';
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'btn btn-primary setup-discovery-btn';
        btn.dataset.discoveryRun = field.path;
        btn.disabled = model.discovery.loading || !model.discovery.manufacturer;
        btn.textContent = model.discovery.loading ? 'Suche laeuft...' : (model.discovery.actionLabel || 'System suchen');
        actions.appendChild(btn);

        if (model.discovery.systems.length) {
          for (const system of model.discovery.systems) {
            const pickBtn = document.createElement('button');
            pickBtn.type = 'button';
            pickBtn.className = 'btn btn-ghost setup-discovery-pick-btn';
            pickBtn.dataset.discoveryFieldPath = field.path;
            pickBtn.dataset.discoverySelectSystem = system.id;
            pickBtn.textContent = formatSetupDiscoveredSystemOption(system);
            if (system.id === model.discovery.selectedSystemId) {
              pickBtn.style.borderColor = '#4CE36C';
              pickBtn.style.color = '#4CE36C';
            }
            actions.appendChild(pickBtn);
          }
        }
        group.appendChild(actions);
      }
    }

    grid.appendChild(group);
  }

  // Hint: link to full settings
  const hint = document.createElement('p');
  hint.className = 'setup-hint-footer';
  hint.innerHTML = 'Weitere Einstellungen unter <a href="/settings.html" class="setup-hint-footer-link">Einstellungen</a>';
  grid.appendChild(hint);

  updateSetupSaveBar();
}

function updateSetupSaveBar() {
  const text = document.getElementById('setupSaveBarText');
  if (!text) return;
  const required = getSetupFieldDefinitions().filter(f => f.setup?.required);
  const empty = required.filter(f => {
    const input = document.getElementById(getFieldInputId(f.path));
    if (!input) return true;
    return f.type === 'boolean' ? false : !String(input.value).trim();
  });
  text.textContent = empty.length ? `${empty.length} Pflichtfeld${empty.length === 1 ? '' : 'er'} offen` : 'Bereit';
  document.body.classList.add('has-changes');
}

function renderSetupWizard() {
  renderSetupForm();
  updateMeta();
}

function syncActiveWorkspaceFieldsToDraft() {
  const nextDraft = clone(setupWizardState.draftConfig || {});
  const steps = getSetupStepDefinitions();
  for (const step of steps) {
    for (const field of getVisibleSetupFieldsForStep(setupWizardState, step.id)) {
      const input = document.getElementById(getFieldInputId(field.path));
      if (!input) continue;
      setPath(nextDraft, field.path, parseFieldElementValue(field, input));
    }
  }
  if (hasPath(nextDraft, 'schedule.timezone')) {
    setPath(nextDraft, 'epex.timezone', getPath(nextDraft, 'schedule.timezone'));
  }
  return setSetupWizardState({
    ...setupWizardState,
    draftConfig: nextDraft
  });
}

async function triggerSetupFieldDiscovery(fieldPath) {
  const field = getSetupFieldDefinitions(setupWizardState.definition).find((entry) => entry.path === fieldPath);
  if (!field?.discovery) return;
  const manufacturer = resolveSetupDiscoveryManufacturer(setupWizardState, field);
  if (!manufacturer) {
    setSetupFieldDiscoveryState(fieldPath, createSetupDiscoveryState({
      manufacturer: '',
      error: 'manufacturer required'
    }));
    renderSetupWizard();
    return;
  }

  setSetupFieldDiscoveryState(fieldPath, createSetupDiscoveryState({
    manufacturer,
    loading: true
  }));
  renderSetupWizard();

  try {
    const response = await apiFetch(`/api/discovery/systems?manufacturer=${encodeURIComponent(manufacturer)}`);
    const payload = await response.json();
    if (!response.ok || !payload.ok) {
      throw new Error(payload.error || String(response.status));
    }
    setSetupFieldDiscoveryState(fieldPath, createSetupDiscoveryState({
      manufacturer,
      systems: payload.systems || []
    }));
  } catch (error) {
    setSetupFieldDiscoveryState(fieldPath, createSetupDiscoveryState({
      manufacturer,
      error: error.message || 'Discovery failed'
    }));
  }

  renderSetupWizard();
}

function applySetupFieldDiscoverySelection(fieldPath, selectedSystemId) {
  const discoveryState = getSetupFieldDiscoveryState(fieldPath);
  const selectedSystem = discoveryState.systems.find((system) => system.id === selectedSystemId) || null;
  setSetupWizardState(applyDiscoveredSystemToSetupState({
    state: setupWizardState,
    fieldPath,
    selectedSystem
  }));
  renderSetupWizard();
}

function moveToFirstInvalidStep(state) {
  const firstInvalid = state.stepOrder.find((stepId) => !state.validation.steps[stepId].valid);
  if (!firstInvalid) return state;
  return setSetupWizardState(setActiveSetupStep(state, firstInvalid));
}

function hydrateSetupWizardState(payload) {
  setupDiscoveryStates = {};
  setSetupWizardState(createSetupWizardState({
    definition: payload?.definition || setupDefinition,
    config: payload?.config || {},
    effectiveConfig: payload?.effectiveConfig || {},
    meta: payload?.meta || {},
    activeStepId: setupWizardState.activeStepId
  }));
  renderSetupWizard();
  return setupWizardState;
}

async function saveSetup(config, source = 'setup', { overwriteBrokenConfig = false } = {}) {
  // The server gates only the ENABLE transition of the EEG/§14a toggles
  // (allowGridCharge/allowGridDischarge → true) behind x-confirm-legal-gate
  // (since 2026-06-28; previously any undefined → false also tripped it). We
  // forward the confirmation header whenever the operator has ticked #legalAck,
  // so enabling a gate from the wizard succeeds; leaving them off needs nothing.
  const headers = { 'content-type': 'application/json' };
  if (document.getElementById('legalAck')?.checked === true) {
    headers['x-confirm-legal-gate'] = 'true';
  }
  const response = await tokenFetch(source === 'import' ? '/api/config/import' : '/api/config', {
    method: 'POST',
    headers,
    body: JSON.stringify(buildSetupSaveBody(config, source, { ...setupWizardState, overwriteBrokenConfig }))
  }, common.configTokenAction);
  const payload = await response.json();
  if (response.status === 409 && payload?.error === 'config_broken') {
    const text = `${brokenConfigSetupNotice(payload.brokenCopy)} Jetzt ersetzen?`;
    const confirmed = !overwriteBrokenConfig && (typeof window.dvConfirm === 'function'
      ? await window.dvConfirm(text, { title: 'config.json ist kaputt', okLabel: 'Ersetzen', cancelLabel: 'Abbrechen', variant: 'danger' })
      : window.confirm(text));
    if (confirmed) return saveSetup(config, source, { overwriteBrokenConfig: true });
    setBanner(`Nicht gespeichert — ${brokenConfigSetupNotice(payload.brokenCopy)}`, 'error');
    return false;
  }
  if (!response.ok || !payload.ok) {
    setBanner(`Setup konnte nicht gespeichert werden: ${payload.detail || payload.error || response.status}`, 'error');
    return false;
  }

  // Die Box schickt ein vorhandenes Token nur als *** zurück. Hat es sich geändert (Import), merkt sich der Browser das
  // eingetragene wie in den Einstellungen; kennt er das neue nicht, vergisst er das alte. Sonst bleibt das gespeicherte,
  // nur bei einer Box ganz ohne Token wird ein altes entfernt.
  if (payload.changedPaths?.includes('apiToken')) {
    setStoredApiToken(typeof config?.apiToken === 'string' && config.apiToken !== '***' ? config.apiToken : '');
    window.dispatchEvent?.(new CustomEvent('dvhub:token-changed'));
  } else if (!payload.effectiveConfig?.apiToken) {
    setStoredApiToken('');
  }
  hydrateSetupWizardState({
    config: payload.config,
    effectiveConfig: payload.effectiveConfig,
    meta: payload.meta
  });
  const outcome = buildSetupSaveOutcome(payload, source);
  setSetupWizardState({
    ...setupWizardState,
    lastSaveOutcome: outcome
  });
  renderSetupWizard();
  setBanner(outcome.banner, outcome.kind);
  window.setTimeout(() => {
    window.location.href = outcome.redirectUrl;
  }, outcome.redirectDelayMs);
  return true;
}

async function loadSetup() {
  const response = await apiFetch('/api/config');
  const payload = await response.json();
  if (!response.ok || !payload.ok) {
    setBanner(`Setup konnte nicht geladen werden: ${payload.error || response.status}`, 'error');
    return;
  }
  hydrateSetupWizardState(payload);
  if (payload.meta.broken) setBanner(`Achtung: ${brokenConfigSetupNotice(payload.meta.brokenCopy)}`, 'error');
  else if (payload.meta.needsSetup) setBanner('Noch keine gültige Config gefunden. Bitte die Basisdaten eintragen oder eine vorhandene Config importieren.', 'warn');
  else setBanner('Es existiert bereits eine gültige Config. Der Assistent kann trotzdem zum schnellen Ueberschreiben genutzt werden.', 'success');
  // Plan 08-11 Task 2: paint EEG/§14a section with the *current* (loaded)
  // toggle values so the operator sees the actual state. Does NOT auto-tick
  // the checkboxes — they remain disabled until #legalAck is checked.
  paintLegalToggles(payload);
  renderSetupProgress();
}

// Plan 08-11 Task 2: EEG/§14a wizard-step plumbing
//
// Per project_grid_charge_legal.md (user memory rule), the wizard must NEVER
// auto-flip allowGridCharge/allowGridDischarge. They both default to false.
// The operator must:
//   1. Read the EEG/§14a explainer copy
//   2. Tick #legalAck to acknowledge legal responsibility
//   3. THEN tick allowGridCharge / allowGridDischarge if desired
// On save, the legal toggle values are merged into draftConfig.optimizer.

function paintLegalToggles(payload) {
  const config = payload?.effectiveConfig || payload?.config || {};
  const optimizer = (config && typeof config === 'object' && config.optimizer) || {};
  const ackEl = document.getElementById('legalAck');
  const chargeEl = document.getElementById('allowGridCharge');
  const dischargeEl = document.getElementById('allowGridDischarge');
  if (!ackEl || !chargeEl || !dischargeEl) return;

  // Reflect actual current values (read-only paint; not an auto-flip — the
  // checkbox is still disabled until #legalAck is ticked).
  chargeEl.checked = Boolean(optimizer.allowGridCharge);
  dischargeEl.checked = Boolean(optimizer.allowGridDischarge);

  // If either flag is already true in the saved config, the operator must
  // have already accepted the legal text in the past — pre-check #legalAck
  // so they aren't forced to re-acknowledge on every visit. The toggles
  // remain interactive in this case.
  if (optimizer.allowGridCharge || optimizer.allowGridDischarge) {
    ackEl.checked = true;
    chargeEl.disabled = false;
    dischargeEl.disabled = false;
  } else {
    ackEl.checked = false;
    chargeEl.disabled = true;
    dischargeEl.disabled = true;
  }
}

function wireLegalSection() {
  const ackEl = document.getElementById('legalAck');
  const chargeEl = document.getElementById('allowGridCharge');
  const dischargeEl = document.getElementById('allowGridDischarge');
  if (!ackEl || !chargeEl || !dischargeEl) return;

  ackEl.addEventListener('change', () => {
    const acknowledged = ackEl.checked;
    chargeEl.disabled = !acknowledged;
    dischargeEl.disabled = !acknowledged;
    if (!acknowledged) {
      // Ack revoked: defensively un-tick both toggles so they cannot stay
      // active behind a now-untrusted acknowledgement.
      chargeEl.checked = false;
      dischargeEl.checked = false;
    }
    syncLegalTogglesToDraft();
  });
  chargeEl.addEventListener('change', syncLegalTogglesToDraft);
  dischargeEl.addEventListener('change', syncLegalTogglesToDraft);
}

function syncLegalTogglesToDraft() {
  const chargeEl = document.getElementById('allowGridCharge');
  const dischargeEl = document.getElementById('allowGridDischarge');
  if (!chargeEl || !dischargeEl) return;
  const nextDraft = clone(setupWizardState.draftConfig || {});
  if (!nextDraft.optimizer || typeof nextDraft.optimizer !== 'object') nextDraft.optimizer = {};
  nextDraft.optimizer.allowGridCharge = Boolean(chargeEl.checked);
  nextDraft.optimizer.allowGridDischarge = Boolean(dischargeEl.checked);
  setSetupWizardState({ ...setupWizardState, draftConfig: nextDraft });
  updateSetupSaveBar();
}

function renderSetupProgress() {
  const el = document.getElementById('setupProgress');
  if (!el) return;
  const steps = setupWizardState?.steps || [];
  const total = steps.length || 1;
  const currentIndex = Math.max(0, steps.findIndex((step) => step.id === setupWizardState?.activeStepId));
  const stepNumber = currentIndex + 1;
  const pct = Math.min(100, Math.max(0, Math.round((stepNumber / total) * 100)));
  el.innerHTML = '';
  const text = document.createElement('span');
  text.className = 'wizard-progress-text';
  text.textContent = `Schritt ${stepNumber} von ${total}`;
  el.appendChild(text);
  const bar = document.createElement('span');
  bar.className = 'wizard-progress-bar';
  const fill = document.createElement('span');
  fill.className = 'wizard-progress-fill';
  fill.style.setProperty('width', `${pct}%`);
  bar.appendChild(fill);
  el.appendChild(bar);
}

async function importSetupFile(file) {
  if (!file) return;
  try {
    const parsed = JSON.parse(await file.text());
    const submissionState = validateSetupSubmissionConfig(parsed);
    setSetupWizardState(submissionState);
    if (submissionState.validation.isBlocking) {
      moveToFirstInvalidStep(submissionState);
      renderSetupWizard();
      setBanner(`Import enthaelt noch fehlende Pflichtangaben. ${summarizeBlockingErrors(setupWizardState)}`, 'error');
      return;
    }
    await saveSetup(parsed, 'import');
  } catch (error) {
    setBanner(`Import fehlgeschlagen: ${error.message}`, 'error');
  }
}

if (typeof document !== 'undefined') {
  document.getElementById('setupImportLink')?.addEventListener('click', (event) => {
    event.preventDefault();
    document.getElementById('setupImportFile')?.click();
  });

  document.getElementById('setupImportFile')?.addEventListener('change', async (event) => {
    const file = event.target.files?.[0];
    await importSetupFile(file);
    event.target.value = '';
  });

  document.getElementById('setupSaveBtn')?.addEventListener('click', () => {
    const syncedState = syncActiveWorkspaceFieldsToDraft();
    const nextState = validateSetupWizardState(syncedState);
    setSetupWizardState(nextState);
    if (nextState.validation.isBlocking) {
      moveToFirstInvalidStep(nextState);
      renderSetupWizard();
      setBanner(`Bitte zuerst alle Pflichtangaben korrigieren. ${summarizeBlockingErrors(setupWizardState)}`, 'error');
      return;
    }
    saveSetup(buildSetupConfig(nextState)).catch((error) => {
      setBanner(`Setup konnte nicht gespeichert werden: ${error.message}`, 'error');
    });
  });

  document.getElementById('setupGrid')?.addEventListener('change', (event) => {
    const path = event.target?.dataset?.path;
    if (!path) return;
    if (path === 'manufacturer') setupDiscoveryStates = {};
    syncActiveWorkspaceFieldsToDraft();
    if (path === 'victron.transport' || path === 'manufacturer') {
      renderSetupWizard();
      return;
    }
    updateSetupSaveBar();
  });

  document.getElementById('setupGrid')?.addEventListener('input', (event) => {
    const path = event.target?.dataset?.path;
    if (!path) return;
    syncActiveWorkspaceFieldsToDraft();
    updateSetupSaveBar();
  });

  document.getElementById('setupGrid')?.addEventListener('click', (event) => {
    const runButton = event.target.closest('[data-discovery-run]');
    if (runButton) {
      triggerSetupFieldDiscovery(runButton.dataset.discoveryRun).catch((error) => {
        setBanner(`Discovery fehlgeschlagen: ${error.message}`, 'error');
      });
      return;
    }

    const selectionButton = event.target.closest('[data-discovery-select-system]');
    if (!selectionButton) return;
    applySetupFieldDiscoverySelection(
      selectionButton.dataset.discoveryFieldPath,
      selectionButton.dataset.discoverySelectSystem
    );
  });

  window.addEventListener('dvhub:unauthorized', () => {
    setBanner(common.ACCESS_DENIED, 'error');
  });

  // Plan 08-11 Task 2: wire EEG/§14a legal section once the DOM exists.
  // paintLegalToggles() is called inside loadSetup() once the config arrives.
  wireLegalSection();

  loadSetup().catch((error) => setBanner(`Setup konnte nicht geladen werden: ${error.message}`, 'error'));
}
