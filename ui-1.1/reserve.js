// reserve.js -- DVhub 1.1: Reserve fuer ungeplanten Verbrauch (optimizer.eosReserveSocPct, eosReserveMode) in settings.html.
// Wird wie mehrere-autos.js von scripts/ui-einhaengen.py eingehaengt (Klassen .ma-* aus mehrere-autos.css). Auswahl Aus / Weich /
// Fest und Prozentfeld in der Karte „Akku-Grenzen“ (data-group="batteryLimits"), gespeichert ueber GET/POST /api/config mit base (Dreiwege-Abgleich).
(function () {
  'use strict';

  var ERRORS = {
    config_conflict: 'Die Einstellung wurde inzwischen anderswo geändert. Lade die Seite neu und versuch es noch einmal.',
    config_broken: 'Die config.json auf dem Gerät ist beschädigt. Bitte unter Einstellungen prüfen.'
  };
  // Aus = kein eosReserveSocPct. Fehlt eosReserveMode, gilt weich (wie im Planer).
  var MODES = [
    ['off', 'Aus', 'EOS darf den Akku bis zur unteren Akku-Grenze verplanen.'],
    ['soft', 'Weich', 'Bei unerwartetem Verbrauch darf der Akku die Reserve nutzen. Die Automatik lädt bei günstigen Tarifzeiten oder Börsenpreisen nach. Bei konstantem Preis nutzt sie dafür nur Solarüberschuss.'],
    ['window', 'Fest', 'EOS plant den Akku nie unter die Reserve. Ist sie erreicht, kommt der geplante Verbrauch aus dem Netz, auch wenn der Strom gerade teuer ist.']
  ];
  var select = null, input = null, pctField = null, hint = null, status = null, windows = null;
  var valueField = null, price = null;
  // Config, wie sie angezeigt wird: Basis für den Abgleich beim Speichern.
  var shown = null;

  function api(path, opts) {
    var c = window.DVhubCommon;
    return c && c.apiFetch ? c.apiFetch(path, opts) : fetch(path, opts);
  }
  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  }
  function say(text, kind) {
    status.textContent = text;
    status.className = 'ma-status' + (kind ? ' is-' + kind : '');
    status.hidden = !text;
  }
  function load() {
    return api('/api/config').then(function (r) { return r.ok ? r.json() : null; }).then(function (cur) {
      if (!cur || !cur.config) throw new Error('Einstellungen nicht lesbar.');
      return cur.config;
    });
  }
  function showMode() {
    var mode = select.value;
    pctField.hidden = mode === 'off';
    valueField.hidden = mode !== 'soft';
    MODES.forEach(function (m) { if (m[0] === mode) hint.textContent = m[2]; });
    windows.hidden = mode === 'off' || windows.dataset.own === '1';
  }
  function modeOf(config) {
    var o = config.optimizer || {};
    return o.eosReserveSocPct == null ? 'off' : (o.eosReserveMode === 'window' ? 'window' : 'soft');
  }
  function show(config) {
    shown = config;
    var o = config.optimizer || {};
    input.value = o.eosReserveSocPct != null ? o.eosReserveSocPct : '';
    price.value = o.eosReserveValueCtKwh != null ? o.eosReserveValueCtKwh : '';
    price.disabled = false;
    select.value = modeOf(config);
    select.disabled = false;
    input.disabled = false;
    windows.dataset.own = Array.isArray(o.eosReserveWindows) && o.eosReserveWindows.length > 0 ? '1' : '';
    showMode();
  }

  function save() {
    showMode();
    var mode = select.value, text = input.value.trim(), v = text === '' ? null : Number(text);
    // Ungueltige Eingaben meldet ein Zahlenfeld als leer: die duerfen die Reserve nicht abschalten.
    if (mode !== 'off' && (input.validity.badInput || (v !== null && !(v >= 0 && v <= 100)))) {
      say('Die Reserve liegt zwischen 0 und 100 %.', 'error');
      return;
    }
    if (mode !== 'off' && v === null) {
      say('Trag noch ein, wie viel Prozent der Akku als Reserve behalten soll.');
      input.focus();
      return;
    }
    var ct = price.value.trim() === '' ? null : Number(price.value);
    if (mode === 'soft' && (price.validity.badInput || (ct !== null && (!Number.isFinite(ct) || ct < 0)))) {
      say('Trag einen Wert ab 0 ct/kWh ein oder lass das Feld für die Automatik leer.', 'error');
      return;
    }
    select.disabled = true;
    input.disabled = true;
    price.disabled = true;
    say('Speichere …');
    // Nur, was hier geändert wurde: Eine Änderung von anderswo bleibt, am selben Feld meldet der Server einen Konflikt.
    var next = JSON.parse(JSON.stringify(shown));
    if (!next.optimizer || typeof next.optimizer !== 'object') next.optimizer = {};
    if (mode === 'off') {
      delete next.optimizer.eosReserveSocPct;
      delete next.optimizer.eosReserveMode;
      delete next.optimizer.eosReserveValueCtKwh;
    } else {
      if (v !== next.optimizer.eosReserveSocPct) next.optimizer.eosReserveSocPct = v;
      if (mode !== modeOf(shown)) next.optimizer.eosReserveMode = mode;
      if (mode !== 'soft' || ct === null) delete next.optimizer.eosReserveValueCtKwh;
      else next.optimizer.eosReserveValueCtKwh = ct;
    }
    api('/api/config', {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ config: next, base: shown })
    }).then(function (res) {
      return res.json().catch(function () { return {}; }).then(function (p) {
        if (!res.ok || !p.ok) throw new Error(p.detail || ERRORS[p.error] || ('Fehler ' + (p.error || res.status)));
        if (p.config) show(p.config);
        say('Gespeichert.' + (p.restartRequired ? ' Neustart empfohlen.' : ''), 'ok');
      });
    }).catch(function (e) {
      say('Nicht gespeichert: ' + (e && e.message ? e.message : e), 'error');
    }).then(function () { input.disabled = false; select.disabled = false; price.disabled = false; });
  }

  function mount() {
    var body = document.querySelector('details.sa-cfg-card[data-group="batteryLimits"] .sa-cfg-card-body');
    if (!body || document.getElementById('reserveSettings')) return;
    var sec = el('div', 'ma-section');
    sec.id = 'reserveSettings';
    var label = el('label', 'ma-field');
    label.appendChild(el('span', 'ma-field-l', 'Reserve für ungeplanten Verbrauch'));
    select = el('select', 'input');
    MODES.forEach(function (m) {
      var opt = el('option', null, m[1]);
      opt.value = m[0];
      select.appendChild(opt);
    });
    select.addEventListener('change', save);
    label.appendChild(select);
    hint = el('span', 'ma-hint');
    label.appendChild(hint);
    sec.appendChild(label);
    pctField = el('label', 'ma-field');
    pctField.appendChild(el('span', 'ma-field-l', 'Höhe der Reserve (% Ladestand)'));
    input = el('input', 'input mono ma-num');
    input.type = 'number'; input.min = '0'; input.max = '100'; input.step = '1';
    input.addEventListener('change', save);
    pctField.appendChild(input);
    windows = el('span', 'ma-hint', 'Die Reserve gilt täglich von 6 bis 22 Uhr.');
    pctField.appendChild(windows);
    sec.appendChild(pctField);
    valueField = el('label', 'ma-field');
    valueField.appendChild(el('span', 'ma-field-l', 'Wert der Reserve (ct/kWh)'));
    price = el('input', 'input mono ma-num');
    price.type = 'number'; price.min = '0'; price.step = 'any'; price.placeholder = 'Automatisch';
    price.addEventListener('change', save);
    valueField.appendChild(price);
    valueField.appendChild(el('span', 'ma-hint', 'Leer lassen für die Automatik. Der Wert gibt an, wie viel eine fehlende kWh Reserve im Plan kostet. Ein hoher Wert kann auch bei konstantem Tarif Netzladen auslösen.'));
    sec.appendChild(valueField);
    status = el('p', 'ma-status'); status.hidden = true;
    sec.appendChild(status);
    body.appendChild(sec);
    showMode();
    select.disabled = true;
    input.disabled = true;
    price.disabled = true;
    load().then(show).catch(function (e) { say(e.message, 'error'); });
  }

  function start() {
    var pending = false;
    new MutationObserver(function () {
      if (pending) return;
      pending = true;
      requestAnimationFrame(function () { pending = false; mount(); });
    }).observe(document.body, { childList: true, subtree: true });
    mount();
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start); else start();
})();
