// onboarding.js — Erst-Setup-Assistent (Aurora)
//
// Token-freier First-Run-Flow für eine frische / vorinstallierte Box. Spricht
// ausschließlich die self-guarded Setup-Endpunkte an (GET /api/setup/state,
// POST /api/setup/complete) sowie die LAN-sichere Geräte-Discovery. Beim
// Abschluss beansprucht der Browser den echten Box-Token (setStoredApiToken),
// danach greift die normale (restricted) Authentifizierung wieder.
(function () {
  'use strict';

  const common = (typeof window !== 'undefined' && window.DVhubCommon) || {};
  const apiFetch = common.apiFetch || ((p, o) => fetch(p, o));
  const setStoredApiToken = common.setStoredApiToken || function () {};

  const STEPS = ['welcome', 'plant', 'location', 'done'];
  const DOT_STEPS = ['welcome', 'plant', 'location'];
  let stepIndex = 0;
  let discovering = false;

  const byId = (id) => document.getElementById(id);
  // Felder und Prüfung je Hersteller: wie im Einrichtungs-Assistenten (connection-setup.js).
  const connection = window.DVhubConnection;
  let manufacturers = [];
  let betaHint = '';
  // Hersteller und MQTT-Felder nur bei echter Ersteinrichtung (Server: chooseManufacturer).
  let choose = false;
  // Fertige Box, deren Profil sich nicht laden lässt: hier nicht zu beheben.
  let profileNotice = '';
  // Nur angefasste MQTT-Felder gehen mit; was in der Box steht, kennt diese Seite nicht.
  const touched = new Set();

  // ── Navigation ───────────────────────────────────────────────────────
  function showStep(name) {
    const idx = STEPS.indexOf(name);
    if (idx < 0) return;
    stepIndex = idx;
    document.querySelectorAll('.ob-step').forEach((el) => {
      el.hidden = el.getAttribute('data-step') !== name;
    });
    renderDots();
    hideBanner();
    const active = document.querySelector('.ob-step[data-step="' + name + '"]');
    const focusable = active && active.querySelector('input, button');
    if (focusable) { try { focusable.focus({ preventScroll: true }); } catch (_) { /* noop */ } }
  }

  function renderDots() {
    const wrap = byId('obDots');
    if (!wrap) return;
    wrap.innerHTML = '';
    const here = (stepIndex >= STEPS.length - 1)
      ? DOT_STEPS.length
      : DOT_STEPS.indexOf(STEPS[stepIndex]);
    DOT_STEPS.forEach((_, i) => {
      const dot = document.createElement('span');
      if (i < here) dot.classList.add('is-done');
      else if (i === here) dot.classList.add('is-active');
      wrap.appendChild(dot);
    });
  }

  function next() {
    if (STEPS[stepIndex] === 'plant' && !checkPlant()) return;
    showStep(STEPS[Math.min(stepIndex + 1, STEPS.length - 1)]);
  }

  function back() {
    showStep(STEPS[Math.max(stepIndex - 1, 0)]);
  }

  // ── Banner / Feldfehler ──────────────────────────────────────────────
  function showBanner(msg, kind) {
    const b = byId('obBanner');
    if (!b) return;
    b.textContent = msg;
    b.className = 'ob-banner' + (kind === 'info' ? ' is-info' : '');
    b.hidden = false;
  }
  // Kaputte config.json (Paritätsfund): Warnung bleibt über alle Schritte stehen,
  // Abschließen ersetzt die Datei erst nach ausdrücklicher Rückfrage.
  let brokenConfigNotice = '';
  let brokenConfigConfirmed = false;
  function hideBanner() {
    const b = byId('obBanner');
    if (!b) return;
    if (brokenConfigNotice || profileNotice) { showBanner(brokenConfigNotice || profileNotice); return; }
    b.hidden = true;
  }
  function noteBrokenConfig(brokenCopy) {
    brokenConfigNotice = brokenCopy
      ? 'Achtung: Die vorhandene config.json ist kaputt (kein gültiges JSON) und wurde als „' + brokenCopy + '“ gesichert. Reparieren und neu starten stellt die Einstellungen wieder her; die Einrichtung hier ersetzt sie durch die Vorgaben.'
      : 'Achtung: Die vorhandene config.json ist kaputt (kein gültiges JSON). Die Einrichtung hier ersetzt sie durch die Vorgaben.';
    showBanner(brokenConfigNotice);
  }

  function fieldErr(id, msg) {
    const el = byId(id);
    if (!el) return;
    if (msg) { el.textContent = msg; el.hidden = false; }
    else { el.hidden = true; }
  }

  // ── Hersteller ───────────────────────────────────────────────────────
  const vendor = () => byId('obVendor').value || 'victron';
  const value = (id) => (byId(id).value || '').trim();

  function showVendorFields() {
    const m = vendor();
    byId('obHostField').hidden = !connection.visible(m, 'victron.host');
    // venus.local ist der Name des Victron-GX (#60).
    byId('obHost').placeholder = 'z.\u00a0B. 192.168.1.20' + (m === 'victron' ? ' oder venus.local' : '');
    byId('obBrokerField').hidden = !connection.visible(m, 'victron.mqtt.broker');
    byId('obTopicField').hidden = !connection.visible(m, 'victron.mqtt.topicPrefix');
    // Die Netzwerksuche gibt es nur für Victron.
    byId('obDiscover').hidden = m !== 'victron';
    byId('obDiscovery').innerHTML = '';
    const note = connection.hint(manufacturers, betaHint, m);
    byId('obVendorHint').textContent = note;
    byId('obVendorHint').hidden = !note;
    fieldErr('obHostErr', '');
    fieldErr('obBrokerErr', '');
    fieldErr('obTopicErr', '');
  }

  function fillVendors(list, current) {
    manufacturers = connection.options(list);
    const select = byId('obVendor');
    select.innerHTML = '';
    manufacturers.forEach((m) => {
      const option = document.createElement('option');
      option.value = m.value;
      option.textContent = m.label;
      select.appendChild(option);
    });
    select.value = manufacturers.some((m) => m.value === current) ? current : 'victron';
    showVendorFields();
  }

  function checkPlant() {
    const errors = connection.validate({ manufacturer: vendor(), host: value('obHost'), broker: value('obBroker'), topicPrefix: value('obTopic') });
    const search = vendor() === 'victron' && errors.host ? ' Oder im Netzwerk suchen.' : '';
    fieldErr('obHostErr', errors.host ? errors.host + search : '');
    fieldErr('obBrokerErr', errors.broker || '');
    fieldErr('obTopicErr', errors.topicPrefix || '');
    if (errors.host) byId('obHost').focus();
    else if (errors.broker) byId('obBroker').focus();
    return !Object.keys(errors).length;
  }

  // ── Prefill ──────────────────────────────────────────────────────────
  async function loadState() {
    try {
      const res = await apiFetch('/api/setup/state');
      if (!res.ok) return;
      const data = await res.json();
      if (data && data.needsSetup === false) {
        // Bereits eingerichtet (z.B. Reload nach Abschluss) → Leitstand.
        window.location.replace('/');
        return;
      }
      if (data && data.configBroken === true) noteBrokenConfig(data.brokenCopy || null);
      choose = data?.chooseManufacturer === true;
      byId('obVendorField').hidden = !choose;
      if (choose) {
        betaHint = data.betaHint || '';
        fillVendors(data.manufacturers, data.manufacturer);
      } else {
        showVendorFields(); // nur Victron-Adresse, wie vor #59
        if (data.profileError) {
          profileNotice = 'Dieses Profil lässt sich nicht laden: ' + data.profileError + '. Den Hersteller änderst du in den Einstellungen.';
          hideBanner();
        }
      }
      if (data && typeof data.victronHost === 'string' && data.victronHost) {
        byId('obHost').value = data.victronHost;
      }
      if (data && data.location) {
        if (data.location.latitude != null) byId('obLat').value = data.location.latitude;
        if (data.location.longitude != null) byId('obLon').value = data.location.longitude;
      }
    } catch (_) {
      // Frischer Boot / offline — der Assistent wird trotzdem angezeigt.
    }
  }

  // ── Discovery ────────────────────────────────────────────────────────
  async function runDiscovery() {
    if (discovering) return;
    discovering = true;
    const btn = byId('obDiscover');
    const list = byId('obDiscovery');
    btn.classList.add('is-loading');
    list.innerHTML = '';
    fieldErr('obHostErr', '');
    try {
      const res = await apiFetch('/api/discovery/systems?manufacturer=victron');
      const data = await res.json().catch(() => ({}));
      if (!res.ok || !data || data.ok === false) {
        throw new Error((data && data.error) || String(res.status));
      }
      // Inzwischen anderer Hersteller gewählt: Ergebnis verwerfen.
      if (vendor() === 'victron') renderDiscovery(Array.isArray(data.systems) ? data.systems : []);
    } catch (_) {
      if (vendor() === 'victron') list.innerHTML = '<p class="ob-disc-empty">Automatische Suche nicht möglich. Bitte die Adresse manuell eingeben.</p>';
    } finally {
      btn.classList.remove('is-loading');
      discovering = false;
    }
  }

  function renderDiscovery(systems) {
    const list = byId('obDiscovery');
    list.innerHTML = '';
    if (!systems.length) {
      list.innerHTML = '<p class="ob-disc-empty">Kein System gefunden. Bitte die Adresse manuell eingeben.</p>';
      return;
    }
    systems.forEach((sys) => {
      const ip = sys.ipv4 || sys.ip || sys.ipv6 || sys.host || '';
      const item = document.createElement('button');
      item.type = 'button';
      item.className = 'ob-disc-item';
      const title = document.createElement('strong');
      title.textContent = sys.label || sys.host || 'Victron System';
      const sub = document.createElement('span');
      sub.textContent = ip || '–';
      item.appendChild(title);
      item.appendChild(sub);
      item.addEventListener('click', () => {
        byId('obHost').value = ip;
        Array.from(list.children).forEach((c) => {
          if (c.classList) c.classList.remove('is-selected');
        });
        item.classList.add('is-selected');
        fieldErr('obHostErr', '');
      });
      list.appendChild(item);
    });
  }

  // ── Abschluss ────────────────────────────────────────────────────────
  async function finish() {
    if (!checkPlant()) {
      showStep('plant');
      checkPlant();
      return;
    }
    const latRaw = (byId('obLat').value || '').trim();
    const lonRaw = (byId('obLon').value || '').trim();
    const m = vendor();
    const payload = choose ? { manufacturer: m } : {};
    for (const [key, id, path] of [['victronHost', 'obHost', 'victron.host'], ['mqttBroker', 'obBroker', 'victron.mqtt.broker'],
      ['topicPrefix', 'obTopic', 'victron.mqtt.topicPrefix']]) {
      if (connection.visible(m, path) && (touched.has(id) || (id === 'obHost' && value(id)))) payload[key] = value(id);
    }
    if (brokenConfigNotice && !brokenConfigConfirmed) {
      if (!window.confirm(brokenConfigNotice + '\n\nTrotzdem einrichten und die kaputte config.json ersetzen?')) return;
      brokenConfigConfirmed = true;
    }
    if (brokenConfigConfirmed) payload.confirmOverwriteBrokenConfig = true;
    if (latRaw !== '' || lonRaw !== '') {
      const lat = Number(latRaw);
      const lon = Number(lonRaw);
      if (!Number.isFinite(lat) || lat < -90 || lat > 90
        || !Number.isFinite(lon) || lon < -180 || lon > 180) {
        fieldErr('obLocErr', 'Bitte gültige Koordinaten eingeben oder das Feld leer lassen.');
        return;
      }
      payload.location = { latitude: lat, longitude: lon };
    }
    fieldErr('obLocErr', '');

    const btn = byId('obFinish');
    const skip = byId('obSkip');
    btn.disabled = true;
    if (skip) skip.disabled = true;
    btn.textContent = 'Wird gespeichert…';
    try {
      const res = await apiFetch('/api/setup/complete', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(payload)
      });
      const data = await res.json().catch(() => ({}));
      if (res.status === 409 && data && data.error === 'config_broken' && !brokenConfigConfirmed) {
        // Erst jetzt bekannt (Zustand beim Laden war älter): Hinweis zeigen, neu fragen.
        noteBrokenConfig(data.brokenCopy || null);
        btn.disabled = false;
        if (skip) skip.disabled = false;
        btn.textContent = 'Einrichtung abschließen';
        return finish();
      }
      if (!res.ok || !data || data.ok === false) {
        throw new Error((data && data.error) || ('HTTP ' + res.status));
      }
      if (data.apiToken) setStoredApiToken(data.apiToken);
      if (data.needsSetup) {
        btn.disabled = false;
        if (skip) skip.disabled = false;
        btn.textContent = 'Einrichtung abschließen';
        showBanner('Gespeichert, aber die Box braucht weiter eine Einrichtung. ' + profileNotice);
        return;
      }
      showStep('done');
      if (data.restartRequired) {
        byId('obDoneSub').textContent =
          'Dein Zugang ist gesichert. Einige Verbindungswerte werden nach einem kurzen Dienst-Neustart aktiv. Weiterleitung zum Leitstand…';
      }
      window.setTimeout(() => { window.location.replace('/'); }, 2200);
    } catch (e) {
      btn.disabled = false;
      if (skip) skip.disabled = false;
      btn.textContent = 'Einrichtung abschließen';
      showBanner('Einrichtung fehlgeschlagen: ' + (e.message || 'unbekannter Fehler') + '. Bitte erneut versuchen.');
    }
  }

  // ── Verdrahtung ──────────────────────────────────────────────────────
  function wire() {
    document.querySelectorAll('[data-next]').forEach((b) => b.addEventListener('click', next));
    document.querySelectorAll('[data-back]').forEach((b) => b.addEventListener('click', back));
    const skip = byId('obSkip');
    if (skip) skip.addEventListener('click', () => {
      byId('obLat').value = '';
      byId('obLon').value = '';
      finish();
    });
    const finishBtn = byId('obFinish');
    if (finishBtn) finishBtn.addEventListener('click', finish);
    byId('obVendor').addEventListener('change', showVendorFields);
    byId('obBroker').addEventListener('input', () => { touched.add('obBroker'); fieldErr('obBrokerErr', ''); fieldErr('obHostErr', ''); });
    byId('obTopic').addEventListener('input', () => { touched.add('obTopic'); fieldErr('obTopicErr', ''); });
    const discover = byId('obDiscover');
    if (discover) discover.addEventListener('click', runDiscovery);
    const hostInput = byId('obHost');
    if (hostInput) {
      hostInput.addEventListener('input', () => { touched.add('obHost'); fieldErr('obHostErr', ''); });
      hostInput.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') { e.preventDefault(); next(); }
      });
    }
    window.addEventListener('dvhub:unauthorized', () => {
      showBanner('Während der Einrichtung ist kein Zugriff möglich. Bitte sicherstellen, dass du im selben Netzwerk wie die Box bist.');
    });
  }

  function init() {
    wire();
    showStep('welcome');
    loadState();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
