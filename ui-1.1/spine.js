// spine.js -- DVhub 1.1 auf dem SPiNE EnergyLink: Geraete aus dem SPiNE-Portal und der SPiNE-Netzsuche (GET /api/spine/devices)
// auf der Seite "Geraete" der Einstellungen. Nur Anzeige. Ohne EnergyLink (available: false) erscheint nichts.
// Eingehaengt von scripts/ui-einhaengen.py, Klassen .ma-* aus mehrere-autos.css.
(function () {
  'use strict';

  var ERRORS = {
    unreachable: 'Der EnergyLink antwortet nicht.',
    timeout: 'Der EnergyLink antwortet zu langsam. Versuch es gleich noch einmal.',
    not_spine: 'Unter der Adresse antwortet kein EnergyLink.'
  };
  var KINDS = { meter: 'Zähler', inverter: 'Wechselrichter', pv: 'PV', battery: 'Akku', charger: 'Wallbox', evse: 'Wallbox', wallbox: 'Wallbox', heatpump: 'Wärmepumpe', site: 'Haus' };
  var VALUES = [
    ['active:power:+', 'Bezug'], ['active:power:-', 'Abgabe'], ['active:power', 'Leistung'], ['soc', 'Ladestand'],
    ['total:active:power:+', 'Bezug gesamt'], ['total:active:power:-', 'Einspeisung gesamt'], ['household:active:power:+', 'Haus']
  ];
  var sec = null, list = null, status = null, button = null, loading = false, loaded = false, again = 0;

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
  function kind(k) { return KINDS[k] || k; }
  function row(name, parts) {
    var r = el('div', 'ma-row');
    r.appendChild(el('span', 'ma-name', name));
    r.appendChild(el('span', 'ma-sub', parts.filter(Boolean).join(' · ')));
    list.appendChild(r);
  }
  function measured(a) {
    return VALUES.map(function (v) {
      var p = (a.values || {})[v[0]];
      if (!p || typeof p.value !== 'number') return null;
      return v[1] + ' ' + p.value.toLocaleString('de-DE', { maximumFractionDigits: 1 }) + (p.unit ? ' ' + p.unit : '');
    });
  }
  function show(d) {
    list.textContent = '';
    var assets = d.assets || [], net = d.network || [], scan = d.scan || {};
    list.appendChild(el('span', 'ma-title', 'Im SPiNE-Portal angelegt'));
    if (!assets.length) list.appendChild(el('p', 'ma-intro', 'Noch keine Geräte angelegt.'));
    assets.forEach(function (a) {
      row(a.name || kind(a.category) + ' ' + a.instance, [kind(a.category), a.reachable === false ? 'nicht erreichbar' : null]
        .concat(measured(a), [a.setpoints && a.setpoints.length ? 'steuerbar' : 'nur Messwerte']));
    });
    list.appendChild(el('span', 'ma-title', 'Im Heimnetz gefunden'));
    if (!net.length) list.appendChild(el('p', 'ma-intro', 'Keine Geräte mit Modbus oder EEBUS gefunden.'));
    net.forEach(function (n) {
      // Ohne Modell ist der Hersteller oft nur der des Netzwerkchips, dann sagt der Name mehr.
      var name = n.model ? [n.manufacturer, n.model].filter(Boolean).join(' ') : n.name || n.manufacturer || n.ip;
      row(name, [n.model ? null : n.name && n.manufacturer, n.ip, (n.categories || []).map(kind).join(', '), (n.protocols || []).filter(function (p) {
        return p === 'modbus' || p === 'sunspec' || p === 'eebus';
      }).join(', '), n.modbusUnitId != null ? 'Port ' + n.modbusPort + ', Adresse ' + n.modbusUnitId : null]);
    });
    var at = scan.at ? new Date(scan.at) : null;
    say(at && !isNaN(at) ? 'Netzsuche vom ' + at.toLocaleString('de-DE', { dateStyle: 'short', timeStyle: 'short' }) + ': ' + scan.found + ' Geräte insgesamt.' : '');
  }
  function load() {
    if (loading) return;
    loading = true;
    button.disabled = true;
    if (loaded) say('Lese …');
    var c = window.DVhubCommon;
    (c && c.apiFetch ? c.apiFetch('/api/spine/devices') : fetch('/api/spine/devices')).then(function (r) {
      if (!r.ok) throw new Error('Fehler ' + r.status);
      return r.json();
    }).then(function (d) {
      if (!d.available) return;
      sec.hidden = false;
      if (!d.ok) throw new Error(ERRORS[d.error] || 'Fehler ' + d.error);
      show(d);
      // Hersteller und Modell liest der EnergyLink langsam, sie kommen nach.
      if (d.detailsPending && again < 20 && !document.getElementById('tab-devices').hidden) {
        again += 1;
        setTimeout(load, 4000);
      }
    }).catch(function (e) {
      say('Geräteliste nicht gelesen: ' + (e && e.message ? e.message : e), 'error');
    }).then(function () { loading = false; loaded = true; button.disabled = false; });
  }
  function mount() {
    var tab = document.getElementById('tab-devices');
    if (!tab || sec) return;
    sec = el('div', 'ma-section');
    sec.id = 'spineDevices';
    sec.hidden = true;
    sec.appendChild(el('span', 'ma-title', 'Geräte im EnergyLink'));
    sec.appendChild(el('p', 'ma-intro', 'Geräte aus dem SPiNE-Portal und der Netzsuche des EnergyLink. DVhub liest diese Liste nur.'));
    list = el('div', 'ma-leit');
    sec.appendChild(list);
    status = el('p', 'ma-status'); status.hidden = true;
    sec.appendChild(status);
    button = el('button', 'ma-more', 'Neu laden');
    button.type = 'button';
    button.addEventListener('click', function () { again = 0; load(); });
    sec.appendChild(button);
    // Ueber den Einstellkarten, sonst steht die Liste unter allen E-Auto-Feldern.
    tab.insertBefore(sec, document.getElementById('areaGrid-devices'));
    // Erst lesen, wenn die Seite "Geraete" offen ist.
    var check = function () { if (!tab.hidden && !loaded) load(); };
    new MutationObserver(check).observe(tab, { attributes: true, attributeFilter: ['hidden'] });
    check();
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', mount); else mount();
})();
