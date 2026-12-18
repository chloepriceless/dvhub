// reserve.js -- DVhub 1.1: Reserve fuer ungeplanten Verbrauch (optimizer.eosReserveSocPct, eosReserveMode, eosReserveWindows) in
// settings.html, mit Zeitfenstern je Wochentag, Monat oder Datum und eigenem Prozentwert (Tabelle + Schnelleingabe).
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
  // Schwelle fuer gleichmaessiges Netzladen (optimizer.eosChargeEqualizeCtKwh, leer = aus) in derselben Karte.
  var equal = null, equalStatus = null, equalNote = null;
  // Config, wie sie angezeigt wird: Basis für den Abgleich beim Speichern.
  var shown = null;
  // Zählt erfolgreiche Speichervorgänge: ein Ladevorgang, der davor begann, zeigt nichts mehr an.
  var saveGen = 0;
  // Zählt Ladevorgänge (auch nach Neuzeichnen): nur der jüngste zeigt etwas an.
  var loadGen = 0;
  // Zeitfenster (optimizer.eosReserveWindows): Entwurf der Tabelle, gespeichert erst mit „Fenster speichern“.
  // base: die Fenster des Stands, aus dem der Entwurf stammt (Basis des Dreiwege-Abgleichs, auch wenn oben inzwischen
  // anderes gespeichert wurde); busy: Fenster werden gerade gespeichert, der Editor ist gesperrt.
  var win = { controls: [], quickButtons: null, box: null, body: null, msg: null, rows: [], draft: [], base: undefined, dirty: false, busy: false, quick: null, save: null, reset: null, add: null };

  // ── reine Logik (auch für scripts/test-ui-reserve.js) ─────────────────────────────────────────────────────────
  // Regeln wie sanitize_reserve_window (dvhub-config/src/sanitize.rs) und der OHMRAKEL-Kern (resolve.rs ReserveIn):
  // je Zeitpunkt gilt das erste passende Fenster der Liste; dessen Prozent, sonst die Höhe oben; außerhalb keine Reserve.
  var MAX_WINDOWS = 64, MAX_DAYS = 62;
  var DAYS = ['Montag', 'Dienstag', 'Mittwoch', 'Donnerstag', 'Freitag', 'Samstag', 'Sonntag'];
  var DAYS_EN = ['monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday', 'sunday'];
  var MONTHS = ['Januar', 'Februar', 'März', 'April', 'Mai', 'Juni', 'Juli', 'August', 'September', 'Oktober', 'November', 'Dezember'];

  function pad2(n) { return (n < 10 ? '0' : '') + n; }
  function isHhmm(v) {
    var m = /^\s*(\d{1,2}):(\d{1,2})\s*$/.exec(typeof v === 'string' ? v : '');
    return !!m && Number(m[1]) <= 23 && Number(m[2]) <= 59;
  }
  function isDate(v) {
    var m = /^(\d{4})-(\d\d)-(\d\d)$/.exec(typeof v === 'string' ? v.trim() : '');
    if (!m) return false;
    var d = new Date(Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3])));
    return d.getUTCFullYear() === Number(m[1]) && d.getUTCMonth() === Number(m[2]) - 1 && d.getUTCDate() === Number(m[3]);
  }
  // Uhrzeit, wie das Zeitfeld sie braucht („7:00“ → „07:00“); Ungültiges bleibt, wie es ist.
  function canonTime(v) {
    if (!isHhmm(v)) return v;
    var p = v.trim().split(':');
    return pad2(Number(p[0])) + ':' + pad2(Number(p[1]));
  }
  function blank(v) { return v == null || (typeof v === 'string' && v.trim() === ''); }
  // Zahl aus Zahl oder Text (auch mit Komma); leer → null; sonst NaN.
  function numberOf(v) {
    if (blank(v)) return null;
    if (typeof v === 'number') return v;
    var t = String(v).trim().replace(',', '.');
    return /^[-+]?(\d+(\.\d*)?|\.\d+)$/.test(t) ? Number(t) : NaN;
  }
  // Wochentag als Index 0 (Montag) … 6 (Sonntag); englischer Name wie im Kern; leer → null; sonst NaN.
  function dayOf(v) {
    if (blank(v)) return null;
    if (typeof v === 'string' && DAYS_EN.indexOf(v.trim().toLowerCase()) >= 0) return DAYS_EN.indexOf(v.trim().toLowerCase());
    var n = numberOf(v);
    return n !== null && Math.floor(n) === n && n >= 0 && n <= 6 ? n : NaN;
  }
  function monthOf(v) {
    var n = numberOf(v);
    if (n === null) return null;
    return Math.floor(n) === n && n >= 1 && n <= 12 ? n : NaN;
  }

  // Fehler eines Fensters (leer = gültig).
  function checkWindow(w) {
    var e = [];
    if (!w || typeof w !== 'object' || Array.isArray(w)) return ['ist kein gültiges Fenster'];
    if (!isHhmm(w.start)) e.push('Beginn fehlt oder ist keine Uhrzeit');
    if (!isHhmm(w.end)) e.push('Ende fehlt oder ist keine Uhrzeit');
    if (Number.isNaN(dayOf(w.dayOfWeek))) e.push('Wochentag unbekannt');
    if (Number.isNaN(monthOf(w.month))) e.push('Monat muss 1 bis 12 sein');
    if (!blank(w.date) && !isDate(w.date)) e.push('Datum ist kein Kalendertag');
    var v = numberOf(w.value);
    if (v !== null && !(v >= 0 && v <= 100)) e.push('Prozent müssen 0 bis 100 sein');
    // Der Kern verlangt, dass alle Angaben am selben Starttag passen; sonst gilt das Fenster nie.
    if (isDate(w.date)) {
      var t = w.date.trim(), m = monthOf(w.month), d = dayOf(w.dayOfWeek);
      var wd = (new Date(Date.UTC(+t.slice(0, 4), +t.slice(5, 7) - 1, +t.slice(8, 10))).getUTCDay() + 6) % 7;
      if (typeof m === 'number' && !Number.isNaN(m) && m !== +t.slice(5, 7)) e.push('Monat passt nicht zum Datum – das Fenster gälte nie');
      if (typeof d === 'number' && !Number.isNaN(d) && d !== wd) e.push('Wochentag passt nicht zum Datum – das Fenster gälte nie');
    }
    return e;
  }
  // Enthält das Fenster keinen Beginn eines Planungsschritts? Der Kern prüft nur Schrittanfänge (Raster wie der Abgleich:
  // 900 oder 3600 s, 1800 rechnet als 900, sonst 3600).
  function slotless(w, intervalSec) {
    if (!w || !isHhmm(w.start) || !isHhmm(w.end)) return false;
    var step = intervalSec === 900 || intervalSec === 1800 ? 15 : 60;
    var p = function (x) { var a = x.trim().split(':'); return Number(a[0]) * 60 + Number(a[1]); };
    var a = p(w.start), b = p(w.end);
    if (b <= a) b += 1440;
    return Math.ceil(a / step) * step >= b;
  }
  // Fenster so, wie es gespeichert wird: Zahlen als Zahl, leere Zusatzfelder weg, fremde Schlüssel bleiben.
  function serializeWindow(w) {
    var out = {};
    Object.keys(w).forEach(function (k) { out[k] = w[k]; });
    out.start = canonTime(String(w.start));
    out.end = canonTime(String(w.end));
    var d = dayOf(w.dayOfWeek), m = monthOf(w.month), v = numberOf(w.value);
    if (d === null) delete out.dayOfWeek; else out.dayOfWeek = d;
    if (m === null) delete out.month; else out.month = m;
    if (blank(w.date)) delete out.date; else out.date = String(w.date).trim();
    if (v === null) delete out.value; else out.value = v;
    return out;
  }
  // Je gewähltem Monat ein Fenster (ein Fenster kennt im Kern genau einen Monat).
  function monthWindows(months, pct, start, end) {
    return months.slice().sort(function (a, b) { return a - b; }).map(function (m) {
      return { start: start || '00:00', end: end || '00:00', month: m, value: pct };
    });
  }
  // Je Kalendertag von „from“ bis „to“ ein Fenster mit Datum; null, wenn der Zeitraum ungültig oder zu lang ist.
  function dateWindows(from, to, pct, start, end) {
    if (!isDate(from) || !isDate(to)) return null;
    var a = Date.UTC(+from.slice(0, 4), +from.slice(5, 7) - 1, +from.slice(8, 10));
    var b = Date.UTC(+to.slice(0, 4), +to.slice(5, 7) - 1, +to.slice(8, 10));
    if (b < a || (b - a) / 86400000 + 1 > MAX_DAYS) return null;
    var out = [];
    for (var t = a; t <= b; t += 86400000) {
      var d = new Date(t);
      out.push({ start: start || '00:00', end: end || '00:00', date: d.getUTCFullYear() + '-' + pad2(d.getUTCMonth() + 1) + '-' + pad2(d.getUTCDate()), value: pct });
    }
    return out;
  }
  // Wohin neue Fenster kommen, damit sie gelten: einzelne Tage ganz nach oben, Monate vor das erste Fenster ohne Monat
  // und ohne Datum (das sonst als oberstes passendes Fenster gewinnen würde).
  // Reine Wochentagsfenster bleiben darüber (sie sind enger als ein ganzer Monat, Opus 18.12.).
  function insertIndex(list, kind) {
    if (kind === 'date') return 0;
    for (var i = 0; i < list.length; i++) if (blank(list[i].date) && blank(list[i].month) && blank(list[i].dayOfWeek)) return i;
    return list.length;
  }
  // Datumsfenster, die sicher vorbei sind: Starttag mindestens zwei Tage vor heute (Browser-Datum). Der Abstand deckt
  // Fenster über Mitternacht (enden am Folgetag) und eine andere Zeitzone als die der Anlage ab.
  function cutoff() { var d = new Date(Date.now() - 2 * 86400000); return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate()); }
  function expired(w) { return !blank(w.date) && isDate(String(w.date).trim()) && String(w.date).trim() < cutoff(); }
  // Kurzbeschreibung eines Fensters für Hinweise („Januar, Mo, 06:00–22:00“).
  function describe(w) {
    var parts = [];
    if (!blank(w.date)) parts.push(String(w.date).trim());
    var m = monthOf(w.month), d = dayOf(w.dayOfWeek);
    if (typeof m === 'number' && !Number.isNaN(m)) parts.push(MONTHS[m - 1]);
    if (typeof d === 'number' && !Number.isNaN(d)) parts.push(DAYS[d]);
    parts.push(String(w.start) + '–' + String(w.end));
    return parts.join(', ');
  }

  var logic = {
    checkWindow: checkWindow, slotless: slotless, serializeWindow: serializeWindow, monthWindows: monthWindows, dateWindows: dateWindows,
    insertIndex: insertIndex, describe: describe, MAX_WINDOWS: MAX_WINDOWS,
    // nur für scripts/test-ui-reserve.js
    _showLoaded: function (c, g, l) { showLoaded(c, g, l === undefined ? loadGen : l); }
  };
  if (typeof window !== 'undefined') window.DVhubReserve = logic;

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
  function sayEqual(text, kind) {
    equalStatus.textContent = text;
    equalStatus.className = 'ma-status' + (kind ? ' is-' + kind : '');
    equalStatus.hidden = !text;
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
    if (win.box) win.box.hidden = mode === 'off';
  }
  function modeOf(config) {
    var o = config.optimizer || {};
    return o.eosReserveSocPct == null ? 'off' : (o.eosReserveMode === 'window' ? 'window' : 'soft');
  }
  function pctOf(config) { var o = config.optimizer || {}; return o.eosReserveSocPct != null ? o.eosReserveSocPct : ''; }
  function valueOf(config) { var o = config.optimizer || {}; return o.eosReserveValueCtKwh != null ? o.eosReserveValueCtKwh : ''; }
  // discard: „Verwerfen“ – dann zählen unfertige Eingaben nicht.
  function show(config, discard) {
    shown = config;
    var o = config.optimizer || {};
    input.value = o.eosReserveSocPct != null ? o.eosReserveSocPct : '';
    price.value = o.eosReserveValueCtKwh != null ? o.eosReserveValueCtKwh : '';
    // Läuft noch ein Speichervorgang (z. B. nach Neuzeichnen der Seite), bleibt alles gesperrt bis zu seiner Antwort.
    price.disabled = win.busy;
    select.value = modeOf(config);
    select.disabled = win.busy;
    input.disabled = win.busy;
    equal.value = o.eosChargeEqualizeCtKwh != null ? o.eosChargeEqualizeCtKwh : '';
    equal.disabled = win.busy;
    windows.dataset.own = Array.isArray(o.eosReserveWindows) && o.eosReserveWindows.length > 0 ? '1' : '';
    // Ein ungespeicherter Entwurf bleibt samt seiner Basis (und unfertigen Eingaben), auch wenn oben etwas gespeichert wurde.
    // Nach gespeichertem „Aus“ ist der Entwurf verworfen: dann ebenfalls nichts übernehmen.
    if (!discard && !win.dropNext) capture();
    win.dropNext = false;
    if (!win.dirty) {
      win.base = o.eosReserveWindows === undefined ? undefined : JSON.parse(JSON.stringify(o.eosReserveWindows));
      win.draft = (Array.isArray(o.eosReserveWindows) ? o.eosReserveWindows : []).map(function (w) {
        if (!w || typeof w !== 'object' || Array.isArray(w)) return w;
        var c = JSON.parse(JSON.stringify(w));
        c.start = canonTime(c.start);
        c.end = canonTime(c.end);
        return c;
      });
    }
    renderWindows();
    showMode();
  }

  function showLoaded(config, gen, mine) {
    if (gen === saveGen && mine === loadGen) show(config);
  }

  function save() {
    if (win.busy) return;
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
    equal.disabled = true;
    say('Speichere …');
    // Nur, was hier geändert wurde: Eine Änderung von anderswo bleibt, am selben Feld meldet der Server einen Konflikt.
    var next = JSON.parse(JSON.stringify(shown));
    if (!next.optimizer || typeof next.optimizer !== 'object') next.optimizer = {};
    // Aus verbirgt den Fenster-Editor: ein ungespeicherter Entwurf wird verworfen (die gespeicherten Fenster bleiben).
    var dropped = mode === 'off' && win.dirty;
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
    // Der Entwurf fällt erst weg, wenn das Ausschalten gespeichert ist; scheitert es, bleiben Auswahl und Entwurf.
    post(next, undefined, function () { if (dropped) { win.dirty = false; win.dropNext = true; } }).then(function (ok) {
      if (ok && dropped) say('Gespeichert. Die nicht gespeicherten Änderungen an den Fenstern wurden verworfen.', 'ok');
      if (!ok) { select.value = modeOf(shown); showMode(); }
    });
  }

  // Speichern über GET/POST /api/config mit base (Dreiwege-Abgleich); danach zeigt die Seite den gespeicherten Stand.
  // onOk läuft vor dem Anzeigen des neuen Stands.
  // tell: Meldung an den Teil, der speichert (Vorgabe: Reserve oben).
  // pending: beim Absenden festgehaltene, noch ungespeicherte Eingaben der Reserve (nur beim Speichern der Schwelle).
  function post(next, base, onOk, tell, pending) {
    var ok = false;
    tell = tell || say;
    // Immer nur ein Speichervorgang: Fenster-Editor und Auswahl oben sind bis zur Antwort gesperrt.
    win.busy = true;
    refresh();
    return api('/api/config', {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ config: next, base: base || shown })
    }).then(function (res) {
      return res.json().catch(function () { return {}; }).then(function (p) {
        if (!res.ok || !p.ok) throw new Error(p.detail || ERRORS[p.error] || ('Fehler ' + (p.error || res.status)));
        saveGen++;
        if (onOk) onOk();
        if (p.config) {
          show(p.config);
          // Speichert nur die Schwelle, bleiben offene (ungespeicherte) Eingaben der Reserve oben stehen, aber nur, wo der
          // gespeicherte Wert sich nicht geändert hat; unberührte Felder zeigen den neuen Stand. Die Eingaben sind beim
          // Absenden festgehalten (die Karte kann inzwischen neu aufgebaut sein).
          var kept = false;
          (pending || []).forEach(function (e) {
            if (String(e.of(p.config)) === e.base) { e.field().value = e.mine; kept = true; }
          });
          if (kept) showMode();
        }
        ok = true;
        tell('Gespeichert.' + (p.restartRequired ? ' Neustart empfohlen.' : ''), 'ok');
      });
    }).catch(function (e) {
      tell('Nicht gespeichert: ' + (e && e.message ? e.message : e), 'error');
    }).then(function () {
      input.disabled = false; select.disabled = false; price.disabled = false; equal.disabled = false;
      win.busy = false;
      refresh();
      return ok;
    });
  }

  // Leer = Vorgabe (Feld weg), 0 = aus, sonst 0 bis 5 ct/kWh. Speichert über post(): solange irgendein Teil speichert,
  // ist alles gesperrt.
  function saveEqualize() {
    if (win.busy) return;
    // Eine halbe Eingabe oben (z. B. „1e“) meldet sich als leer: erst klären, sonst ginge sie beim Auffrischen verloren.
    if (input.validity.badInput || price.validity.badInput) {
      sayEqual('Bitte zuerst die ungültige Eingabe bei der Reserve korrigieren.', 'error');
      return;
    }
    var pending = [
      { field: function () { return select; }, of: modeOf, mine: select.value },
      { field: function () { return input; }, of: pctOf, mine: input.value },
      { field: function () { return price; }, of: valueOf, mine: price.value }
    ].map(function (e) { e.base = String(e.of(shown)); return e; }).filter(function (e) { return e.mine !== e.base; });
    var text = equal.value.trim(), ct = text === '' ? null : Number(text);
    if (equal.validity.badInput || (ct !== null && !(Number.isFinite(ct) && ct >= 0 && ct <= 5))) {
      sayEqual('Trag einen Wert von 0 bis 5 ct/kWh ein oder lass das Feld leer (aus).', 'error');
      return;
    }
    var next = JSON.parse(JSON.stringify(shown));
    if (!next.optimizer || typeof next.optimizer !== 'object') next.optimizer = {};
    if (ct === null) delete next.optimizer.eosChargeEqualizeCtKwh;
    else next.optimizer.eosChargeEqualizeCtKwh = ct;
    select.disabled = true;
    input.disabled = true;
    price.disabled = true;
    equal.disabled = true;
    sayEqual('Speichere …');
    post(next, undefined, undefined, sayEqual, pending);
  }

  // ── Zeitfenster ─────────────────────────────────────────────────────────────────────────────────────────────────

  function winMsg(text, kind) {
    win.msg.textContent = text;
    win.msg.className = 'ma-hint' + (kind ? ' ma-rw-' + kind : '');
    win.msg.hidden = !text;
  }
  function touched() {
    win.dirty = true;
  }
  function option(sel, value, text, current) {
    var o = el('option', null, text);
    o.value = value;
    if (String(current) === value) o.selected = true;
    sel.appendChild(o);
  }
  function cellInput(row, i, key, type, cls, value) {
    var x = el('input', 'input mono ' + cls);
    x.type = type;
    x.value = value == null ? '' : String(value);
    x.dataset.i = String(i);
    x.dataset.k = key;
    x.disabled = win.busy;
    win.controls.push(x);
    var edit = function () {
      // Eine unfertige Eingabe meldet das Feld als leer (badInput): als Fehler merken, nicht als „kein Wert“.
      win.draft[i][key] = x.validity && x.validity.badInput ? 'ungültig' : x.value;
      touched();
      refresh();
    };
    // Schon beim Tippen (input), nicht erst beim Verlassen (change): sonst gilt der Entwurf noch als unverändert.
    x.addEventListener('input', edit);
    x.addEventListener('change', edit);
    var td = el('td');
    td.appendChild(x);
    row.appendChild(td);
    return x;
  }
  function cellSelect(row, i, key, items, value) {
    var x = el('select', 'input ma-rw-sel');
    x.dataset.i = String(i);
    x.dataset.k = key;
    option(x, '', 'alle', value == null ? '' : value);
    items.forEach(function (name, j) { option(x, String(key === 'month' ? j + 1 : j), name, value == null ? '' : value); });
    x.value = value == null ? '' : String(value);
    x.disabled = win.busy;
    win.controls.push(x);
    x.addEventListener('change', function () { win.draft[i][key] = x.value === '' ? null : Number(x.value); touched(); refresh(); });
    var td = el('td');
    td.appendChild(x);
    row.appendChild(td);
  }
  function cellButton(td, text, title, disabled, fn) {
    var b = el('button', 'btn btn-ghost btn-small ma-rw-btn', text);
    b.type = 'button';
    b.title = title;
    b.disabled = disabled || win.busy;
    b.dataset.off = disabled ? '1' : '';
    win.controls.push(b);
    b.addEventListener('click', fn);
    td.appendChild(b);
  }
  // Unfertige Eingaben (badInput ohne „change“) als Fehler in den Entwurf übernehmen – vor jeder Änderung an der Liste,
  // solange die Zeilennummern der Felder noch stimmen. Verwerfen übernimmt nichts.
  function capture() {
    win.controls.forEach(function (c) {
      var w = c.dataset.k ? win.draft[Number(c.dataset.i)] : null;
      if (w && typeof w === 'object' && c.validity && c.validity.badInput) { w[c.dataset.k] = 'ungültig'; touched(); }
    });
  }
  function move(i, by) {
    capture();
    var j = i + by, list = win.draft, x = list[i];
    list[i] = list[j]; list[j] = x;
    touched(); renderWindows();
  }

  function renderWindows() {
    if (!win.body) return;
    var list = win.draft, rows = [];
    win.controls = [];
    var global = shown && shown.optimizer && shown.optimizer.eosReserveSocPct != null ? shown.optimizer.eosReserveSocPct + ' %' : 'Höhe oben';
    list.forEach(function (w, i) {
      var tr = el('tr');
      if (!w || typeof w !== 'object' || Array.isArray(w)) {
        // Fremder Eintrag: sichtbar lassen, damit er gelöscht werden kann.
        var td = el('td', null, 'ungültiger Eintrag');
        td.colSpan = 7;
        tr.appendChild(td);
      } else {
        var day = dayOf(w.dayOfWeek), mon = monthOf(w.month);
        cellInput(tr, i, 'start', 'time', 'ma-time', canonTime(w.start));
        cellInput(tr, i, 'end', 'time', 'ma-time', canonTime(w.end));
        cellSelect(tr, i, 'dayOfWeek', DAYS, Number.isNaN(day) ? w.dayOfWeek : day);
        cellSelect(tr, i, 'month', MONTHS, Number.isNaN(mon) ? w.month : mon);
        cellInput(tr, i, 'date', 'date', 'ma-rw-date', w.date);
        var pct = cellInput(tr, i, 'value', 'number', 'ma-num', w.value);
        pct.min = '0'; pct.max = '100'; pct.step = '1'; pct.placeholder = global;
      }
      var act = el('td', 'ma-rw-act');
      tr.appendChild(act);
      cellButton(act, '↑', 'Nach oben: hat Vorrang vor den Fenstern darunter', i === 0, function () { move(i, -1); });
      cellButton(act, '↓', 'Nach unten', i === list.length - 1, function () { move(i, 1); });
      cellButton(act, '✕', 'Fenster löschen', false, function () { capture(); list.splice(i, 1); touched(); renderWindows(); });
      rows.push(tr);
    });
    win.rows = rows;
    win.body.replaceChildren.apply(win.body, rows);
    refresh();
  }

  // Fehler, Hinweise und Knöpfe nachführen, ohne die Tabelle neu zu bauen (Fokus und angefangene Klicks bleiben).
  function refresh() {
    if (!win.body) return;
    var list = win.draft, bad = 0;
    list.forEach(function (w, i) {
      var tr = win.rows[i], errs = checkWindow(w);
      if (errs.length) bad++;
      if (tr) { tr.className = errs.length ? 'is-error' : ''; tr.title = errs.join(', '); }
    });
    win.empty.hidden = list.length > 0;
    var proxy = shown && shown.optimizer && shown.optimizer.eosProxy;
    if (win.genetic) win.genetic.hidden = !(proxy && proxy.mode === 'local-native');
    if (win.add) win.add.disabled = win.busy;
    // Auch die Schwelle fürs gleichmäßige Laden wartet auf jede laufende Speicherung (Codex Sammelreview 18.12.).
    if (equal) equal.disabled = win.busy;
    // Die Schwelle wirkt nur mit OHMRAKEL42 und auf dem Viertelstundenraster (30 min plant DVhub in Viertelstunden).
    if (equalNote) {
      var stepSec = shown && shown.optimizer ? Number(shown.optimizer.eosOptimizationIntervalSec) : undefined;
      var why = proxy && proxy.mode === 'local-native' ? 'Wirkt nicht mit dem Planer GENETIC, nur mit OHMRAKEL42.'
        : stepSec === 900 || stepSec === 1800 ? '' : 'Wirkt nur mit Planungsschritten von 15 oder 30 Minuten; eingestellt ist 1 Stunde.';
      equalNote.textContent = why;
      equalNote.hidden = !why;
    }
    win.controls.forEach(function (c) { c.disabled = win.busy || c.dataset.off === '1'; });
    if (win.quickButtons) win.quickButtons.forEach(function (b) { b.disabled = win.busy; });
    var interval = shown && shown.optimizer ? Number(shown.optimizer.eosOptimizationIntervalSec) : undefined;
    var empty = [];
    list.forEach(function (w, i) { if (!checkWindow(w).length && slotless(w, interval)) empty.push(i + 1); });
    if (bad) winMsg(bad + ' Fenster mit Fehler (rot markiert, Hinweis beim Darüberfahren). So wird nichts gespeichert.', 'error');
    else if (list.length > MAX_WINDOWS) winMsg('Höchstens ' + MAX_WINDOWS + ' Fenster (jetzt ' + list.length + ').', 'error');
    else if (empty.length) winMsg('Fenster ' + empty.join(', ') + ' enthält keinen Beginn eines Planungsschritts (' + (interval === 900 || interval === 1800 ? '15 min' : '1 h') + ') und wirkt deshalb nie.' + (win.dirty ? ' Noch nicht gespeichert.' : ''), 'error');
    else winMsg(win.dirty ? 'Noch nicht gespeichert.' : '');
    if (win.save) win.save.disabled = win.busy || !win.dirty || bad > 0 || list.length > MAX_WINDOWS;
    if (win.reset) win.reset.disabled = win.busy || !win.dirty;
  }

  function saveWindows() {
    var list = win.draft;
    if (win.busy) return;
    if (list.some(function (w) { return checkWindow(w).length; }) || list.length > MAX_WINDOWS) { refresh(); return; }
    // Ein unfertig getipptes Feld meldet sich nicht immer mit „change“: die Felder selbst fragen.
    if (win.controls.some(function (c) { return c.validity && c.validity.badInput; })) {
      winMsg('Eine Eingabe in der Tabelle ist unvollständig. Bitte vervollständigen oder leeren.', 'error');
      return;
    }
    // Oben steht noch etwas anderes als gespeichert (z. B. ungültig oder leer): erst das klären, sonst gälten die Fenster
    // mit der alten Auswahl und die Anzeige oben spränge still zurück.
    var o = shown.optimizer || {};
    var pending = select.value !== modeOf(shown) ||
      (select.value !== 'off' && (input.validity.badInput || input.value.trim() !== (o.eosReserveSocPct != null ? String(o.eosReserveSocPct) : '')));
    if (pending) {
      winMsg(select.value !== 'off' && input.value.trim() === ''
        ? 'Trag oben erst die Höhe der Reserve ein (sie wird sofort gespeichert). Ohne sie wirken die Fenster nicht.'
        : 'Die Einstellungen oben sind noch nicht gespeichert. Korrigier oder speichere sie zuerst.', 'error');
      return;
    }
    // Ohne gespeicherte Höhe ist die Reserve aus und der Planer übergeht alle Fenster.
    if (modeOf(shown) === 'off') {
      winMsg('Trag oben erst die Höhe der Reserve ein (sie wird sofort gespeichert). Ohne sie wirken die Fenster nicht.', 'error');
      return;
    }
    var withWindows = function (list) {
      var c = JSON.parse(JSON.stringify(shown));
      if (!c.optimizer || typeof c.optimizer !== 'object') c.optimizer = {};
      if (list === undefined) delete c.optimizer.eosReserveWindows;
      else c.optimizer.eosReserveWindows = JSON.parse(JSON.stringify(list));
      return c;
    };
    var next = withWindows(list.length ? list.map(serializeWindow) : undefined);
    // Basis = der Stand, aus dem der Entwurf stammt: hat jemand die Fenster inzwischen geändert, meldet der Server einen
    // Konflikt, statt sie zu überschreiben.
    var base = withWindows(win.base);
    select.disabled = true; input.disabled = true; price.disabled = true;
    say('Speichere …');
    post(next, base, function () { win.dirty = false; });
  }

  function quickAdd(kind) {
    if (win.busy) return;
    var q = win.quick, bad = function (x) { return x.validity && x.validity.badInput; };
    if (bad(q.start) || bad(q.end) || bad(q.pct)) { winMsg('Eine Eingabe der Schnelleingabe ist unvollständig.', 'error'); return; }
    var pct = numberOf(q.pct.value), start = q.start.value || '00:00', end = q.end.value || '00:00';
    if (pct === null || !(pct >= 0 && pct <= 100)) { winMsg('Trag für die Schnelleingabe Prozent zwischen 0 und 100 ein.', 'error'); return; }
    if (!isHhmm(start) || !isHhmm(end)) { winMsg('Beginn und Ende der Schnelleingabe sind keine Uhrzeiten.', 'error'); return; }
    var add;
    if (kind === 'month') {
      var months = q.months.filter(function (c) { return c.checked; }).map(function (c) { return Number(c.dataset.month); });
      if (!months.length) { winMsg('Wähl mindestens einen Monat.', 'error'); return; }
      add = monthWindows(months, pct, start, end);
    } else {
      add = dateWindows(q.from.value, q.to.value, pct, start, end);
      if (!add) { winMsg('Der Zeitraum braucht ein gültiges Von- und Bis-Datum, höchstens ' + MAX_DAYS + ' Tage.', 'error'); return; }
    }
    capture();
    // Erst eine neue Liste bauen und nur bei Erfolg übernehmen: die Tabelle hängt am alten Feld (Codex zu 5581ca74).
    // Abgelaufene Tage räumen, sonst füllt sich die Liste mit jedem Urlaub bis zur Höchstzahl.
    var kept = win.draft.filter(function (w) { return !expired(w); });
    var dropped = win.draft.length - kept.length;
    // Ohne eigene Fenster gilt im Kern täglich 6–22 Uhr; sobald Fenster da sind, nicht mehr. Damit die Reserve
    // außerhalb der neuen Monate/Tage nicht still entfällt, das Vorgabe-Fenster mit anlegen (Opus 18.12.) – nur, wenn
    // die Liste wirklich leer war (eine Liste nur aus alten Tagen hatte außerhalb keine Reserve).
    if (!win.draft.length) kept.push({ start: '06:00', end: '22:00' });
    if (kept.length + add.length > MAX_WINDOWS) {
      winMsg('Höchstens ' + MAX_WINDOWS + ' Fenster: Es sind ' + kept.length + ', dazu kämen ' + add.length + '.', 'error');
      return;
    }
    var at = insertIndex(kept, kind);
    Array.prototype.splice.apply(kept, [at, 0].concat(add));
    win.draft.splice.apply(win.draft, [0, win.draft.length].concat(kept));
    q.months.forEach(function (c) { c.checked = false; });
    touched();
    renderWindows();
    // Ein Fehler- oder Raster-Hinweis aus refresh() bleibt stehen; die Bestätigung kommt davor.
    var plain = win.msg.hidden || win.msg.className === 'ma-hint';
    var shownMsg = plain ? '' : win.msg.textContent;
    var extra = dropped ? ' ' + dropped + ' abgelaufene Tagesfenster entfernt.' : '';
    winMsg(add.length + ' Fenster angelegt.' + extra + (shownMsg ? ' ' + shownMsg : ' Prüf die Reihenfolge und speichere.'), shownMsg ? 'error' : 'ok');
  }

  function buildWindows() {
    var box = el('div', 'ma-rw');
    box.appendChild(el('span', 'ma-field-l', 'Zeitfenster der Reserve'));
    box.appendChild(el('span', 'ma-hint', 'Die Reserve gilt nur in diesen Fenstern; außerhalb hält EOS keine. Gelten zur selben Zeit mehrere Fenster, zählt nur das oberste – auch wenn ein unteres mehr Prozent hätte. Ohne eigene Prozent gilt im Fenster die Höhe oben. Wochentag, Monat und Datum beziehen sich auf den Tag, an dem das Fenster beginnt. Ende vor oder gleich Beginn heißt bis zum nächsten Tag (00:00 bis 00:00 = ganzer Tag). Ohne eigene Fenster gilt täglich 6 bis 22 Uhr; die Schnelleingabe legt dieses Fenster dann als unterstes mit an, damit die Reserve außerhalb der gewählten Monate und Tage weiter gilt. Abgelaufene Tagesfenster räumt sie weg.'));
    var wrap = el('div', 'ma-rw-wrap');
    var table = el('table', 'ma-rw-table');
    var head = el('tr');
    ['Beginn', 'Ende', 'Wochentag', 'Monat', 'Datum', 'Prozent', ''].forEach(function (t) { head.appendChild(el('th', null, t)); });
    var thead = el('thead');
    thead.appendChild(head);
    table.appendChild(thead);
    win.body = el('tbody');
    table.appendChild(win.body);
    wrap.appendChild(table);
    box.appendChild(wrap);
    win.genetic = el('span', 'ma-hint ma-rw-error', 'Der lokale Planer (GENETIC) nutzt die Reserve und ihre Zeitfenster nicht; sie wirken nur mit OHMRAKEL42.');
    win.genetic.hidden = true;
    box.appendChild(win.genetic);
    win.empty = el('span', 'ma-hint', 'Noch keine eigenen Fenster.');
    box.appendChild(win.empty);

    var acts = el('div', 'ma-rw-acts');
    var addOne = el('button', 'btn btn-ghost btn-small', '+ Fenster');
    win.add = addOne;
    addOne.type = 'button';
    addOne.addEventListener('click', function () { capture(); win.draft.push({ start: '06:00', end: '22:00' }); touched(); renderWindows(); });
    win.save = el('button', 'btn btn-small', 'Fenster speichern');
    win.save.type = 'button';
    win.save.disabled = true;
    win.save.addEventListener('click', saveWindows);
    win.reset = el('button', 'btn btn-ghost btn-small', 'Verwerfen');
    win.reset.type = 'button';
    win.reset.disabled = true;
    win.reset.addEventListener('click', function () { win.dirty = false; show(shown, true); });
    acts.appendChild(addOne); acts.appendChild(win.save); acts.appendChild(win.reset);
    box.appendChild(acts);
    win.msg = el('span', 'ma-hint');
    win.msg.hidden = true;
    box.appendChild(win.msg);

    // Schnelleingabe: Monat(e) → Prozent und Zeitraum → Prozent.
    var q = { months: [] };
    var quick = el('div', 'ma-rw-quick');
    quick.appendChild(el('span', 'ma-field-l', 'Schnelleingabe'));
    quick.appendChild(el('span', 'ma-hint', 'Legt je Monat ein Fenster an (ein Fenster kennt genau einen Monat) bzw. je Tag eines Zeitraums ein Fenster mit Datum. Monatsfenster kommen vor das erste Fenster ohne Monat und Datum, Tagesfenster ganz nach oben, damit sie Vorrang haben. Ein Datum gilt nur in seinem Jahr.'));
    var chips = el('div', 'ma-rw-chips');
    MONTHS.forEach(function (name, j) {
      var l = el('label', 'ma-rw-chip');
      var cb = el('input');
      cb.type = 'checkbox';
      cb.dataset.month = String(j + 1);
      l.appendChild(cb);
      l.appendChild(el('span', null, name.slice(0, 3)));
      chips.appendChild(l);
      q.months.push(cb);
    });
    quick.appendChild(chips);
    var line = el('div', 'ma-rw-acts');
    var field = function (label, x) { var f = el('label', 'ma-rw-q'); f.appendChild(el('span', 'ma-field-l', label)); f.appendChild(x); line.appendChild(f); return x; };
    q.pct = field('Prozent', el('input', 'input mono ma-num')); q.pct.type = 'number'; q.pct.min = '0'; q.pct.max = '100'; q.pct.step = '1';
    q.start = field('Beginn', el('input', 'input mono ma-time')); q.start.type = 'time'; q.start.value = '00:00';
    q.end = field('Ende', el('input', 'input mono ma-time')); q.end.type = 'time'; q.end.value = '00:00';
    quick.appendChild(line);
    var byMonth = el('button', 'btn btn-ghost btn-small', 'Monate anlegen');
    byMonth.type = 'button';
    byMonth.addEventListener('click', function () { quickAdd('month'); });
    var line2 = el('div', 'ma-rw-acts');
    line2.appendChild(byMonth);
    var f2 = function (label, x) { var f = el('label', 'ma-rw-q'); f.appendChild(el('span', 'ma-field-l', label)); f.appendChild(x); line2.appendChild(f); return x; };
    q.from = f2('Von', el('input', 'input mono ma-rw-date')); q.from.type = 'date';
    q.to = f2('Bis', el('input', 'input mono ma-rw-date')); q.to.type = 'date';
    var byDate = el('button', 'btn btn-ghost btn-small', 'Tage anlegen');
    byDate.type = 'button';
    byDate.addEventListener('click', function () { quickAdd('date'); });
    line2.appendChild(byDate);
    win.quickButtons = [byMonth, byDate];
    quick.appendChild(line2);
    box.appendChild(quick);
    win.quick = q;
    win.box = box;
    return box;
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
    sec.appendChild(buildWindows());
    sec.appendChild(status);
    body.appendChild(sec);
    var eq = el('div', 'ma-section');
    eq.id = 'chargeEqualizeSettings';
    var eqField = el('label', 'ma-field');
    eqField.appendChild(el('span', 'ma-field-l', 'Netzladen gleichmäßig verteilen (ct/kWh)'));
    equal = el('input', 'input mono ma-num');
    equal.type = 'number'; equal.min = '0'; equal.max = '5'; equal.step = 'any'; equal.placeholder = 'aus'; equal.dataset.equal = '1';
    equal.addEventListener('change', saveEqualize);
    eqField.appendChild(equal);
    eqField.appendChild(el('span', 'ma-hint', 'Neu, standardmäßig aus; Vorschlag 0,5 ct/kWh. Lädt der Akku aus dem Netz und liegen die Viertelstundenpreise dabei höchstens so viele ct/kWh auseinander, lädt er gleichmäßig über diese Zeit statt mit voller Leistung in einzelnen Viertelstunden. Teurer wird das je geladener kWh höchstens um diesen Wert. Leer oder 0 = aus. Wirkt nur mit einem Akku.'));
    equalNote = el('span', 'ma-hint is-warn');
    equalNote.dataset.equalNote = '1';
    equalNote.hidden = true;
    eqField.appendChild(equalNote);
    eq.appendChild(eqField);
    equalStatus = el('p', 'ma-status'); equalStatus.hidden = true;
    eq.appendChild(equalStatus);
    body.appendChild(eq);
    showMode();
    select.disabled = true;
    input.disabled = true;
    price.disabled = true;
    equal.disabled = true;
    var gen = saveGen, mine = ++loadGen;
    load().then(function (c) { showLoaded(c, gen, mine); }).catch(function (e) { if (mine === loadGen) say(e.message, 'error'); });
  }

  // Ein ungespeicherter Fenster-Entwurf hält das automatische Neuladen nach einem Update auf (build-watch.js).
  if (typeof window !== 'undefined' && window.DVhubBuildWatch && typeof window.DVhubBuildWatch.registerUnsavedCheck === 'function') {
    window.DVhubBuildWatch.registerUnsavedCheck(function () { return win.dirty; });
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
