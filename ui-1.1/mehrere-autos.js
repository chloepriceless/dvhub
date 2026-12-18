// mehrere-autos.js -- DVhub 1.1: weitere E-Autos (optimizer.evCars) in der Oberflaeche.
// Wird beim Bau von scripts/ui-einhaengen.py in die public-Kopie des Node-Stands eingehaengt; die Node-Dateien bleiben
// unveraendert. Zwei Stellen, eine Datei:
//   * settings.html: Abschnitt „Weitere Autos“ in der Gruppe „EOS -> E-Auto“ (data-group="eosEv"):
//     je evcc-Ladepunkt (ausser dem des ersten Autos) ein Schalter „mitplanen“.
//   * index.html (Leitstand): unter der E-Auto-Kachel je weiteres Auto Name, angesteckt, Ladestand, geplante Ladung;
//     unter dem EOS-Fahrplan eine Karte „Ladeleistung je Auto“ (kW je Slot aus dem Plan, dvhub#34).
// Gespeichert wird ueber den vorhandenen Config-Weg (GET/POST /api/config, mit base = Dreiwege-Abgleich), nur der
// Schluessel optimizer.evCars; fremde Schluessel und Felder eines Eintrags bleiben unberuehrt.
// Ohne optimizer.evCars (oder mit nur einem Ladepunkt) bleibt die Seite wie im Node-Stand.
(function () {
  'use strict';

  var POLL_MS = 60000;
  var SAVE_ERRORS = {
    config_conflict: 'Die Einstellung wurde inzwischen anderswo geändert. Lade die Seite neu und versuch es noch einmal.',
    config_broken: 'Die config.json auf dem Gerät ist beschädigt. Bitte unter Einstellungen prüfen.'
  };

  function api(path, opts) {
    var c = window.DVhubCommon;
    return c && c.apiFetch ? c.apiFetch(path, opts) : fetch(path, opts);
  }
  function getJson(path) {
    return api(path).then(function (r) { return r.ok ? r.json() : null; }).catch(function () { return null; });
  }
  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  }
  function num(v) { var n = Number(v); return v === null || v === '' || v === undefined || !isFinite(n) ? null : n; }
  function clone(v) { return JSON.parse(JSON.stringify(v)); }
  function deNum(v, d) { return Number(v).toLocaleString('de-DE', { maximumFractionDigits: d == null ? 0 : d }); }
  function carName(lp) { return (lp && (lp.vehicleTitle || lp.title)) || 'Auto'; }

  // ---------------------------------------------------------------------------------------------------------------
  // Einstellungen: Abschnitt „Weitere Autos“
  // ---------------------------------------------------------------------------------------------------------------
  var S = { lps: null, evcc: null, cars: [], first: 1, pro: null, busy: false, msg: '', msgKind: '', open: {}, loaded: false };

  function loadSettingsData() {
    return Promise.all([getJson('/api/integrations/evcc'), getJson('/api/config'), getJson('/api/license/state')]).then(function (r) {
      S.evcc = r[0];
      S.lps = r[0] && Array.isArray(r[0].loadpoints) ? r[0].loadpoints : [];
      var opt = (r[1] && r[1].config && r[1].config.optimizer) || {};
      S.cars = Array.isArray(opt.evCars) ? opt.evCars.filter(function (c) { return c && typeof c === 'object'; }) : [];
      var f = num(opt.evEvccLoadpoint);
      S.first = f && f >= 1 && f === Math.floor(f) ? f : 1;
      S.pro = r[2] ? r[2].status === 'active' : null;
      S.loaded = true;
    });
  }

  function carOf(id) {
    for (var i = 0; i < S.cars.length; i++) if (num(S.cars[i].loadpoint) === id) return S.cars[i];
    return null;
  }

  function saveCars(mutate) {
    if (S.busy) return Promise.resolve(false);
    S.busy = true; S.msg = 'Speichere …'; S.msgKind = ''; renderSettings();
    return getJson('/api/config').then(function (cur) {
      if (!cur || !cur.config) throw new Error('Einstellungen nicht lesbar.');
      var base = clone(cur.config), next = clone(cur.config);
      if (!next.optimizer || typeof next.optimizer !== 'object') next.optimizer = {};
      var list = Array.isArray(next.optimizer.evCars) ? next.optimizer.evCars : [];
      next.optimizer.evCars = mutate(list);
      return api('/api/config', {
        method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ config: next, base: base })
      });
    }).then(function (res) {
      return res.json().catch(function () { return {}; }).then(function (p) {
        if (!res.ok || !p.ok) {
          var why = p.detail || SAVE_ERRORS[p.error] || ('Fehler ' + (p.error || res.status));
          throw new Error(why);
        }
        var o = (p.config && p.config.optimizer) || {};
        S.cars = Array.isArray(o.evCars) ? o.evCars : [];
        S.msg = 'Gespeichert.'; S.msgKind = 'ok';
        if (p.restartRequired) S.msg += ' Neustart empfohlen.';
        return true;
      });
    }).catch(function (e) {
      S.msg = 'Nicht gespeichert: ' + (e && e.message ? e.message : e); S.msgKind = 'error';
      return false;
    }).then(function (ok) { S.busy = false; renderSettings(); return ok; });
  }

  // Gespeichert wird auf den frisch gelesenen Stand. Ein inzwischen anderswo entferntes Auto legt nur der Schalter
  // „mitplanen“ (create) neu an; jede andere Aenderung meldet dann einen Konflikt.
  function conflict() { return new Error(SAVE_ERRORS.config_conflict); }
  function setCar(id, patch, create) {
    return saveCars(function (list) {
      var found = false;
      list = list.map(function (c) {
        if (c && num(c.loadpoint) === id) { found = true; return patch(Object.assign({}, c)); }
        return c;
      });
      if (!found) { if (!create) throw conflict(); list.push(patch({ loadpoint: id })); }
      return list;
    });
  }
  function removeCar(id) {
    return saveCars(function (list) { return list.filter(function (c) { return !(c && num(c.loadpoint) === id); }); });
  }

  function lpStateText(lp) {
    if (!lp) return 'nicht in evcc gefunden';
    var p = [lp.title ? lp.title : 'Ladepunkt ' + lp.id];
    p.push(lp.connected ? 'angesteckt' : 'nicht angesteckt');
    if (lp.vehicleSocPct != null) p.push(deNum(lp.vehicleSocPct) + ' %');
    return p.join(' · ');
  }

  function field(label, input, hint) {
    var w = el('label', 'ma-field');
    w.appendChild(el('span', 'ma-field-l', label));
    w.appendChild(input);
    if (hint) w.appendChild(el('span', 'ma-hint', hint));
    return w;
  }

  // Ziel zur taeglichen Abfahrt, wie DVhub es rechnet (cars.rs car_cfg): Tagesziel der (ersten) Abfahrt (minSocPct, sonst
  // targetValue in der Einheit von evTargetMode), Mindest-Ladestand des Autos, sonst Zielwert in % (evTargetValue), sonst
  // 80 % (buildEvTrips). Umrechnung mit denselben Vorgaben wie resolve_ev_departure: Akkugroesse aus dem Eintrag (auch ein
  // leerer Wert ueberdeckt evcc), sonst aus evcc, sonst 50 kWh; km nur mit eigenem Verbrauch (sonst nicht berechenbar).
  function rowTargetPct(car, lp, v) {
    var mode = car.evTargetMode || 'percent', pct = null;
    var own = Object.prototype.hasOwnProperty.call(car, 'evCapacityWh');
    var cap = (own ? num(car.evCapacityWh) : lp ? num(lp.vehicleCapacityWh) : null) || 50000;
    var cons = num(car.evConsumptionKwhPer100km);
    if (v < 0) return null;
    if (mode === 'percent') pct = v;
    else if (mode === 'kwh' && cap > 0) pct = v * 1000 / cap * 100;
    else if (mode === 'km' && cap > 0 && cons > 0) pct = v * cons / 100 * 1000 / cap * 100;
    return pct === null ? null : Math.max(0, Math.min(100, Math.round(pct)));
  }
  function departureTarget(car, lp) {
    var rows = departureRows(car);
    if (rows.length && num(rows[0].minSocPct) !== null) return num(rows[0].minSocPct);
    if (rows.length && num(rows[0].targetValue) !== null) {
      var r = rowTargetPct(car, lp, num(rows[0].targetValue));
      // Nicht berechenbar: der Mindest-Ladestand gilt, sonst zeigt die Seite kein Ziel.
      return r !== null ? r : num(car.evMinSocPct);
    }
    var m = num(car.evMinSocPct);
    if (m !== null) return m;
    var t = num(car.evTargetValue), mode = car.evTargetMode;
    if (t !== null) return !mode || mode === 'percent' ? t : null;
    return 80;
  }
  function departureRows(car) {
    return (Array.isArray(car.evWeeklyDepartures) ? car.evWeeklyDepartures : []).filter(function (r) { return r && r.departure; });
  }
  function departureOf(car) {
    var rows = departureRows(car);
    return rows.length && car.evDepartureEnabled !== false ? String(rows[0].departure) : '';
  }
  // Nicht jeden Tag dieselbe Abfahrt (anderswo eingetragen): das Zeitfeld zeigt dann nur die erste.
  function departuresDiffer(car) {
    var rows = departureRows(car);
    return rows.length > 0 && (rows.length !== 7 || rows.some(function (r) { return r.departure !== rows[0].departure; }));
  }
  // Uhrzeit fuer jeden Tag setzen; Rueckkehr, Fahrtverbrauch und Ziel eines Tages bleiben. Leer schaltet nur ab.
  function setDailyDeparture(c, t) {
    if (!t) { c.evDepartureEnabled = false; return c; }
    var rows = departureRows(c);
    c.evWeeklyDepartures = [1, 2, 3, 4, 5, 6, 7].map(function (d) {
      var old = rows.filter(function (r) { return num(r.day) === d; })[0];
      return Object.assign({}, old, { day: d, departure: t });
    });
    c.evDepartureEnabled = true;
    return c;
  }

  function detailBlock(id, lp, car) {
    var box = el('div', 'ma-detail');
    var inSoc = el('input', 'input mono ma-num'); inSoc.type = 'number'; inSoc.min = '0'; inSoc.max = '100'; inSoc.step = '5';
    inSoc.placeholder = 'z. B. 60'; inSoc.value = car.evMinSocPct != null ? car.evMinSocPct : '';
    inSoc.addEventListener('change', function () {
      var v = num(inSoc.value);
      if (v !== null && (v < 0 || v > 100)) { S.msg = 'Der Mindest-Ladestand liegt zwischen 0 und 100 %.'; S.msgKind = 'error'; renderSettings(); return; }
      setCar(id, function (c) { if (v === null) delete c.evMinSocPct; else c.evMinSocPct = v; return c; });
    });
    var depT = departureOf(car) ? departureTarget(car, lp) : null;
    box.appendChild(field('Mindest-Ladestand (%)', inSoc, depT !== null && num(car.evMinSocPct) === null
      ? 'leer = ' + deNum(depT) + ' % zur Abfahrt' : 'leer = kein fester Wert'));

    var inDep = el('input', 'input mono ma-time'); inDep.type = 'time'; inDep.value = departureOf(car);
    inDep.addEventListener('change', function () {
      var t = inDep.value;
      setCar(id, function (c) { return setDailyDeparture(c, t); });
    });
    box.appendChild(field('Abfahrt (täglich)', inDep, inDep.value && departuresDiffer(car)
      ? 'je Tag verschieden eingetragen; eine Änderung gilt für alle Tage' : 'leer = keine feste Abfahrt'));

    var inMax = el('input', 'input mono ma-num'); inMax.type = 'number'; inMax.min = '10'; inMax.max = '100'; inMax.step = '5';
    inMax.placeholder = lp && lp.limitSocPct != null ? String(lp.limitSocPct) : 'z. B. 80';
    inMax.value = car.evMaxSocPct != null ? car.evMaxSocPct : '';
    inMax.addEventListener('change', function () {
      var v = num(inMax.value);
      if (v !== null && (v < 10 || v > 100)) { S.msg = 'Der Höchst-Ladestand liegt zwischen 10 und 100 %.'; S.msgKind = 'error'; renderSettings(); return; }
      setCar(id, function (c) { if (v === null) delete c.evMaxSocPct; else c.evMaxSocPct = v; return c; });
    });
    var maxV = num(car.evMaxSocPct);
    box.appendChild(field('Höchst-Ladestand (%)', inMax, maxV !== null && depT !== null && maxV < depT
      ? 'liegt unter dem Ziel zur Abfahrt (' + deNum(depT) + ' %); das Ziel zur Abfahrt geht vor'
      : lp && lp.limitSocPct != null
      ? 'wird angestrebt, wenn Strom günstig ist (wirkt mit einer Abfahrt); leer = Ladegrenze aus evcc (' + deNum(lp.limitSocPct) + ' %)'
      : 'wird angestrebt, wenn Strom günstig ist (wirkt mit einer Abfahrt)'));

    box.appendChild(onceBlock(id, lp, car));

    var evccWh = lp && lp.vehicleCapacityWh != null ? lp.vehicleCapacityWh : null;
    // Ein eigener Wert geht vor dem von evcc: er muss sichtbar und loeschbar bleiben.
    if (evccWh === null || car.evCapacityWh != null) {
      var inCap = el('input', 'input mono ma-num'); inCap.type = 'number'; inCap.min = '1'; inCap.step = '1';
      inCap.placeholder = 'z. B. 52'; inCap.value = car.evCapacityWh != null ? deNumPlain(car.evCapacityWh / 1000) : '';
      inCap.addEventListener('change', function () {
        var v = num(inCap.value);
        if (v !== null && v <= 0) { S.msg = 'Die Akkugröße muss größer als 0 sein.'; S.msgKind = 'error'; renderSettings(); return; }
        setCar(id, function (c) { if (v === null) delete c.evCapacityWh; else c.evCapacityWh = Math.round(v * 1000); return c; });
      });
      box.appendChild(field('Akkugröße (kWh)', inCap, evccWh === null ? 'evcc meldet sie nicht'
        : 'evcc meldet ' + deNum(evccWh / 1000, 1) + ' kWh; leer = Wert von evcc'));
    }
    return box;
  }
  function deNumPlain(v) { return String(Math.round(v * 100) / 100); }

  // Einmal-Ziel „y % bis x Uhr“ ohne den Wochenplan zu aendern (evDepartureOnce + evDepartureOnceMinSocPct im Eintrag).
  // Ohne eigenes Ziel gilt eine Planung aus evcc; die Wache raeumt ein abgelaufenes eigenes Ziel selbst ab.
  function localInputValue(iso) {
    var d = new Date(iso);
    if (!iso || isNaN(d.getTime())) return '';
    var p = function (n) { return (n < 10 ? '0' : '') + n; };
    return d.getFullYear() + '-' + p(d.getMonth() + 1) + '-' + p(d.getDate()) + 'T' + p(d.getHours()) + ':' + p(d.getMinutes());
  }
  function onceBlock(id, lp, car) {
    var w = el('div', 'ma-once');
    w.appendChild(el('span', 'ma-field-l', 'Einmal-Ziel'));
    var row = el('div', 'ma-once-row');
    var inPct = el('input', 'input mono ma-num'); inPct.type = 'number'; inPct.min = '1'; inPct.max = '100'; inPct.step = '5';
    inPct.placeholder = '%'; inPct.value = car.evDepartureOnceMinSocPct != null ? car.evDepartureOnceMinSocPct : '';
    inPct.setAttribute('aria-label', 'Einmal-Ziel Ladestand in Prozent');
    var inAt = el('input', 'input mono'); inAt.type = 'datetime-local'; inAt.value = localInputValue(car.evDepartureOnce);
    inAt.setAttribute('aria-label', 'Einmal-Ziel bis');
    row.appendChild(inPct); row.appendChild(el('span', 'ma-once-sep', '% bis')); row.appendChild(inAt);
    var save = el('button', 'ma-more', 'Übernehmen'); save.type = 'button';
    save.addEventListener('click', function () {
      var v = num(inPct.value), t = inAt.value ? new Date(inAt.value) : null;
      if (v === null || v <= 0 || v > 100) { S.msg = 'Für das Einmal-Ziel einen Ladestand zwischen 1 und 100 % eintragen.'; S.msgKind = 'error'; renderSettings(); return; }
      // Kuerzer als 10 min vor der Abfahrt plant DVhub nicht mehr (DEPARTURE_LEAD_MS).
      if (!t || isNaN(t.getTime()) || t.getTime() < Date.now() + 10 * 60000) { S.msg = 'Das Einmal-Ziel muss mindestens 10 Minuten in der Zukunft liegen.'; S.msgKind = 'error'; renderSettings(); return; }
      setCar(id, function (c) {
        var iso = t.toISOString(), same = c.evDepartureOnce && new Date(c.evDepartureOnce).getTime() === t.getTime();
        // Gleiche Abfahrt, nur anderer Ladestand: Fahrtverbrauch und Abfahrts-Merker bleiben.
        if (!same) { delete c.evDepartureOnceLeftAt; delete c.evDepartureOnceTripSocPct; }
        c.evDepartureOnce = iso; c.evDepartureOnceMinSocPct = v;
        return c;
      });
    });
    row.appendChild(save);
    if (car.evDepartureOnce) {
      var del = el('button', 'ma-more', 'Löschen'); del.type = 'button';
      var shownAt = car.evDepartureOnce, shownPct = num(car.evDepartureOnceMinSocPct);
      del.addEventListener('click', function () {
        setCar(id, function (c) {
          // Inzwischen anderswo ein anderes Einmal-Ziel gesetzt (andere Abfahrt oder anderer Ladestand): nicht
          // stillschweigend mitloeschen.
          if (c.evDepartureOnce !== shownAt || num(c.evDepartureOnceMinSocPct) !== shownPct) throw conflict();
          ['evDepartureOnce', 'evDepartureOnceMinSocPct', 'evDepartureOnceTripSocPct', 'evDepartureOnceLeftAt'].forEach(function (k) { delete c[k]; });
          return c;
        });
      });
      row.appendChild(del);
    }
    w.appendChild(row);
    var hint = car.evDepartureOnce ? 'gilt einmalig, danach wieder der Wochenplan'
      : (lp && lp.planTimeAt ? 'evcc plant gerade ' + (lp.planSocPct != null ? deNum(lp.planSocPct) + ' % ' : '') + 'bis '
        + new Date(lp.planTimeAt).toLocaleString('de-DE', { timeZone: 'Europe/Berlin', weekday: 'short', hour: '2-digit', minute: '2-digit' })
        + '; ein eigenes Ziel geht vor' : 'leer = kein Einmal-Ziel');
    w.appendChild(el('span', 'ma-hint', hint));
    return w;
  }

  function carRow(lp, id) {
    var car = carOf(id);
    var row = el('div', 'ma-row' + (car ? ' is-on' : ''));
    var head = el('div', 'ma-row-head');
    var text = el('div', 'ma-row-text');
    text.appendChild(el('strong', 'ma-name', lp ? carName(lp) : 'Ladepunkt ' + id));
    text.appendChild(el('span', 'ma-sub', lp ? lpStateText(lp) + ' · Ladepunkt ' + id : 'Ladepunkt ' + id + ' · nicht in evcc gefunden'));
    head.appendChild(text);
    var sw = el('label', 'ma-switch-wrap');
    sw.appendChild(el('span', 'ma-switch-l', 'mitplanen'));
    var sp = el('span', 'switch');
    var cb = document.createElement('input'); cb.type = 'checkbox'; cb.checked = !!car; cb.disabled = S.busy;
    cb.setAttribute('aria-label', 'Auto an Ladepunkt ' + id + ' mitplanen');
    cb.addEventListener('change', function () {
      if (cb.checked) { S.open[id] = !(lp && lp.vehicleCapacityWh != null) ? true : S.open[id]; setCar(id, function (c) { return c; }, true); }
      else removeCar(id);
    });
    sp.appendChild(cb); sp.appendChild(el('span', 'track')); sp.appendChild(el('span', 'thumb'));
    sw.appendChild(sp);
    head.appendChild(sw);
    row.appendChild(head);
    if (car) {
      var more = el('button', 'ma-more', S.open[id] ? 'Weniger' : 'Mehr Angaben');
      more.type = 'button';
      more.addEventListener('click', function () { S.open[id] = !S.open[id]; renderSettings(); });
      row.appendChild(more);
      if (S.open[id]) row.appendChild(detailBlock(id, lp, car));
    }
    return row;
  }

  function renderSettings() {
    var sec = document.getElementById('maSettings');
    if (!sec) return;
    sec.textContent = '';
    var lps = S.lps || [];
    var others = lps.filter(function (l) { return Number(l.id) !== S.first; });
    var orphans = S.cars.map(function (c) { return num(c.loadpoint); }).filter(function (id) {
      return id !== null && !lps.some(function (l) { return Number(l.id) === id; });
    });
    var unreachable = lps.length === 0;
    // Nur ein Ladepunkt (oder evcc nicht eingerichtet) und keine weiteren Autos: Abschnitt bleibt weg.
    sec.hidden = others.length === 0 && S.cars.length === 0;
    if (sec.hidden) return;

    sec.appendChild(el('div', 'ma-title', 'Weitere Autos'));
    sec.appendChild(el('p', 'ma-intro', 'Hast du mehr als ein Auto an evcc, plant EOS die weiteren mit. Sie laden nur über evcc; Ladestand, Strom und Ladegrenze kommen von dort.'));
    if (unreachable) sec.appendChild(el('p', 'ma-note is-warn', 'evcc ist gerade nicht erreichbar. Die Ladepunkte sind unbekannt; schon eingetragene Autos bleiben erhalten.'));
    if (S.pro === false) sec.appendChild(el('p', 'ma-note is-warn', 'Mitplanen und Steuern der Wallbox braucht DVhub Pro. Du kannst die Autos schon eintragen.'));
    others.forEach(function (lp) { sec.appendChild(carRow(lp, Number(lp.id))); });
    orphans.forEach(function (id) { sec.appendChild(carRow(null, id)); });
    if (S.msg) sec.appendChild(el('p', 'ma-status ' + (S.msgKind ? 'is-' + S.msgKind : ''), S.msg));
  }

  var settingsTimer = null;
  function mountSettings() {
    var body = document.querySelector('details.sa-cfg-card[data-group="eosEv"] .sa-cfg-card-body');
    if (!body || document.getElementById('maSettings')) return;
    var sec = el('div', 'ma-section'); sec.id = 'maSettings'; sec.hidden = true;
    body.appendChild(sec);
    if (S.loaded) renderSettings();
    refreshSettings();
  }
  // Während jemand tippt, nicht neu aufbauen: das Feld verlöre Eingabe und Fokus.
  function typing() {
    var sec = document.getElementById('maSettings'), a = document.activeElement;
    return !!(sec && a && sec.contains(a) && a.tagName === 'INPUT' && a.type !== 'checkbox');
  }
  function refreshSettings() {
    if (S.busy || typing()) return;
    loadSettingsData().then(function () { if (!typing()) renderSettings(); });
  }
  function initSettings() {
    var pending = false;
    new MutationObserver(function () {
      if (pending) return; pending = true;
      requestAnimationFrame(function () { pending = false; mountSettings(); });
    }).observe(document.body, { childList: true, subtree: true });
    mountSettings();
    if (!settingsTimer) settingsTimer = setInterval(function () { if (!document.hidden && document.getElementById('maSettings')) refreshSettings(); }, 30000);
  }

  // ---------------------------------------------------------------------------------------------------------------
  // Leitstand: weitere Autos unter der E-Auto-Kachel
  // ---------------------------------------------------------------------------------------------------------------
  function planText(c) {
    var p = c.plan;
    if (c.registered === false) {
      if (c.plugged === false) return 'wartet aufs Anstecken';
      return 'nicht bei EOS' + (c.registrationReason ? ': ' + c.registrationReason : '');
    }
    if (!p || !p.hasEv) return 'noch kein EOS-Plan';
    var t = deNum(p.energyKwh, 1) + ' kWh';
    var w = Array.isArray(p.windows) && p.windows[0];
    if (w && w.start) {
      var hm = function (iso) { return new Date(iso).toLocaleTimeString('de-DE', { timeZone: 'Europe/Berlin', hour: '2-digit', minute: '2-digit' }); };
      t += ' · ' + hm(w.start) + '–' + hm(w.end);
    }
    return t;
  }

  function carCard(c) {
    var card = el('div', 'ma-car');
    var head = el('div', 'ma-car-head');
    var name = el('span', 'ma-car-name');
    name.appendChild(el('span', 'ma-dot'));
    name.appendChild(document.createTextNode(c.title || 'Auto an Ladepunkt ' + c.loadpoint));
    head.appendChild(name);
    var chip = c.plugged === true ? 'angesteckt' : (c.plugged === false ? 'nicht angesteckt' : 'unbekannt');
    head.appendChild(el('span', 'ma-chip' + (c.plugged === true ? ' is-on' : ''), chip));
    card.appendChild(head);
    card.appendChild(el('div', 'ma-soc', c.socPct != null ? deNum(c.socPct) + ' %' : '— %'));
    var row = el('div', 'ma-car-row');
    row.appendChild(el('span', 'ma-car-l', 'Plan'));
    row.appendChild(el('strong', 'ma-car-v', planText(c)));
    card.appendChild(row);
    if (c.lastCommandError) card.appendChild(el('div', 'ma-car-err', 'Wallbox: ' + c.lastCommandError));
    return card;
  }

  var lt = { host: null, timer: null };
  function renderLeit(data) {
    var cars = data && Array.isArray(data.cars) ? data.cars : [];
    if (!cars.length) { if (lt.host) lt.host.hidden = true; return; }
    if (!lt.host) {
      var tile = document.getElementById('evTile');
      if (!tile || !tile.parentNode) return;
      lt.host = el('div', 'ma-leit');
      lt.host.id = 'maLeit';
      tile.parentNode.insertBefore(lt.host, tile.nextSibling);
    }
    lt.host.textContent = '';
    lt.host.hidden = false;
    lt.host.appendChild(el('div', 'ma-leit-title', cars.length === 1 ? 'Weiteres Auto' : 'Weitere Autos'));
    cars.forEach(function (c) { lt.host.appendChild(carCard(c)); });
  }
  function pollLeit() { getJson('/api/ev').then(renderLeit); }
  function initLeit() {
    pollLeit();
    lt.timer = setInterval(function () { if (!document.hidden) pollLeit(); }, POLL_MS);
  }

  // ---------------------------------------------------------------------------------------------------------------
  // Leitstand: Ladeleistung je Auto unter dem EOS-Fahrplan (nur mit weiteren Autos)
  // ---------------------------------------------------------------------------------------------------------------
  var CAR_COLORS = ['#a78bff', '#2fb5a8', '#f0883e', '#e3b341', '#58a6ff', '#ff7ac6', '#39e06f', '#d2a8ff', '#ff5d5d'];
  var pc = { host: null, chart: null, last: '' };

  // Plan-Zeilen + /api/ev → je Auto kW je Slot: Faktor des Slots × Hoechstleistung des Autos (wie die Bruecke rechnet).
  function carPowerSeries(plan, ev) {
    var out = plan && plan.output;
    var rows = out && Array.isArray(out.rows) ? out.rows : [];
    var slotH = (Number(out && out.slotMinutes) || 15) / 60;
    var cars = [{ id: 'ev11', title: (ev.vehicle && ev.vehicle.title) || 'Auto 1', maxW: num(ev.maxChargeWEffective) || num(ev.maxChargeW) }];
    (ev.cars || []).forEach(function (c) { cars.push({ id: c.id, title: c.title || ('Auto an Ladepunkt ' + c.loadpoint), maxW: num(c.maxChargeW) }); });
    return cars.map(function (c) {
      var pts = [], kwh = 0, any = false;
      rows.forEach(function (r) {
        var x = new Date(r.ts_utc).getTime();
        if (!isFinite(x)) return;
        var f = c.id === 'ev11' ? num(r.evChargeFactor) : num(r.evCars && r.evCars[c.id] && r.evCars[c.id].chargeFactor);
        var kw = f === null || c.maxW === null ? null : f * c.maxW / 1000;
        if (kw !== null) { any = true; kwh += kw * slotH; }
        pts.push({ x: x, y: kw });
      });
      // Treppe: der Wert eines Slots gilt bis zum naechsten Punkt; ein Endpunkt am Slot-Ende zeigt auch den letzten Slot
      // (ohne zusaetzliche Energie).
      if (pts.length) pts.push({ x: pts[pts.length - 1].x + slotH * 3600000, y: pts[pts.length - 1].y });
      return { id: c.id, title: c.title, points: pts, kwh: kwh, known: any };
    });
  }

  function renderPlanCars(plan, ev) {
    var canvasPlan = document.getElementById('eosPlanChart');
    var cars = ev && Array.isArray(ev.cars) ? ev.cars : [];
    if (!canvasPlan || !cars.length || typeof Chart === 'undefined') { if (pc.host) pc.host.hidden = true; return; }
    if (!pc.host) {
      var anchor = canvasPlan.parentNode;
      pc.host = el('div', 'ma-plan');
      pc.host.id = 'maPlanCars';
      pc.host.appendChild(el('div', 'ma-leit-title', 'Ladeleistung je Auto (EOS-Plan)'));
      pc.sum = el('div', 'ma-plan-sum');
      pc.host.appendChild(pc.sum);
      var wrap = el('div', 'ma-plan-canvas');
      var cv = document.createElement('canvas'); cv.id = 'maPlanCarsChart';
      wrap.appendChild(cv);
      pc.host.appendChild(wrap);
      anchor.parentNode.insertBefore(pc.host, anchor.nextSibling);
    }
    pc.host.hidden = false;
    var series = carPowerSeries(plan, ev);
    pc.sum.textContent = '';
    series.forEach(function (s, i) {
      var item = el('span', 'ma-plan-item');
      var dot = el('span', 'ma-dot'); dot.style.background = CAR_COLORS[i % CAR_COLORS.length];
      item.appendChild(dot);
      item.appendChild(document.createTextNode(s.title + ': ' + (s.known ? deNum(s.kwh, 1) + ' kWh geplant' : 'nicht im Plan')));
      pc.sum.appendChild(item);
    });
    var datasets = series.map(function (s, i) {
      var col = CAR_COLORS[i % CAR_COLORS.length];
      return { label: s.title, data: s.points, borderColor: col, backgroundColor: col + '22', borderWidth: 1.6, pointRadius: 0,
        stepped: 'before', fill: true, spanGaps: false };
    });
    var all = series.reduce(function (a, s) { return a.concat(s.points); }, []);
    var xmin = all.length ? Math.min.apply(null, all.map(function (p) { return p.x; })) : Date.now();
    var xmax = all.length ? Math.max.apply(null, all.map(function (p) { return p.x; })) : Date.now() + 86400000;
    var options = {
      responsive: true, maintainAspectRatio: false, animation: false,
      interaction: { mode: 'index', intersect: false },
      plugins: { legend: { display: false }, tooltip: { callbacks: {
        title: function (items) { return items.length ? new Date(items[0].parsed.x).toLocaleString('de-DE', { timeZone: 'Europe/Berlin', day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' }) : ''; },
        label: function (c) { return c.dataset.label + ': ' + (c.parsed.y != null ? c.parsed.y.toFixed(1).replace('.', ',') + ' kW' : '—'); }
      } } },
      scales: {
        x: { type: 'linear', min: xmin, max: xmax, ticks: { maxRotation: 0, callback: function (v) {
          return new Date(v).toLocaleTimeString('de-DE', { timeZone: 'Europe/Berlin', hour: '2-digit', minute: '2-digit' }); } } },
        y: { beginAtZero: true, title: { display: true, text: 'kW' } }
      }
    };
    var canvas = document.getElementById('maPlanCarsChart');
    if (pc.chart) { pc.chart.data = { datasets: datasets }; pc.chart.options = options; pc.chart.update('none'); }
    else pc.chart = new Chart(canvas, { type: 'line', data: { datasets: datasets }, options: options });
  }
  function pollPlanCars() {
    getJson('/api/ev').then(function (ev) {
      if (!ev || !Array.isArray(ev.cars) || !ev.cars.length) { renderPlanCars(null, null); return null; }
      return getJson('/api/eos/plan?rows=768').then(function (plan) { renderPlanCars(plan, ev); });
    });
  }
  function initPlanCars() {
    pollPlanCars();
    setInterval(function () { if (!document.hidden) pollPlanCars(); }, POLL_MS);
  }

  function start() {
    if (document.querySelector('script[src*="/settings.js"]')) initSettings();
    if (document.getElementById('evTile')) initLeit();
    if (document.getElementById('eosPlanChart')) initPlanCars();
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start); else start();
})();
