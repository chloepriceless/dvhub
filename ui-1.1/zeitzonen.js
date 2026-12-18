// zeitzonen.js -- DVhub 1.1: Zeitzonen-Tarife (userEnergyPricing.timeBands, A-P14-22), Paket Z4.
// Wird von scripts/ui-einhaengen.py hinter settings.js (Einstellungen) bzw. ev-tile.js (Leitstand) eingehaengt.
//
// Einstellungen: Im Preis-Editor von settings.js (Standard-Tarif und jeder Preiszeitraum, nur Modus „fest“) eine
// Tabelle der Bänder, eine 24-h-Leiste und Vorlagen. Die Bänder leben im Entwurf von settings.js
// (pricingPeriodsDraft[i].timeBands bzw. currentDraftConfig.userEnergyPricing.timeBands) und gehen mit dem normalen
// Speichern der Seite raus: POST /api/config mit base = geladener Stand (Dreiwege-Abgleich im Server, Konflikt-
// Rückfrage von settings.js). Ein eigener Speicherweg mit frisch geholtem Stand als base würde hier fremde Änderungen
// mit dem älteren Entwurf überschreiben; deshalb derselbe Weg wie der Zeitraum-Editor, zu dem die Bänder gehören.
// Dafür werden drei Funktionen von settings.js umhüllt (globale Funktionsdeklarationen eines klassischen Skripts):
//   serializePricingPeriods  -- nimmt timeBands mit (sonst gingen sie bei jedem Speichern verloren),
//   validatePricingPeriods   -- meldet fehlerhafte Bänder und sperrt das Speichern (Regeln wie der Sanitizer),
//   collectConfigFromForm    -- Bänder des Standard-Tarifs als Zahlen, ohne Modus „fest“ entfernt.
// Leitstand: aktuelle Zone und nächster Wechsel unter „Eigenbezug“, wenn userEnergyPricing.current.tariffKind == "tou".
(function () {
  'use strict';

  var MAX_BANDS = 24;
  var WARN_CT = 99;
  var STEP = 15;
  var DAY_NAMES = ['Mo', 'Di', 'Mi', 'Do', 'Fr', 'Sa', 'So'];
  var MONTH_NAMES = ['Jan', 'Feb', 'Mär', 'Apr', 'Mai', 'Jun', 'Jul', 'Aug', 'Sep', 'Okt', 'Nov', 'Dez'];
  var COLORS = ['green', 'red', 'violet', 'yellow', 'cyan', 'blue'];
  // Vorlagen setzen nur Zeiten und Namen; Preise je PLZ trägt der Nutzer aus seinem Vertrag ein.
  var PRESETS = {
    heat: {
      title: 'Octopus Heat',
      bands: [['Niedrig', '02:00', '06:00'], ['Niedrig', '12:00', '16:00'], ['Hoch', '18:00', '21:00']],
      note: 'Octopus Heat: „Standard“ (06–12, 16–18 und 21–02 Uhr) ist der feste Bruttopreis oben. Trag die Preise für Niedrig und Hoch aus deinem Vertrag ein.'
    },
    go: {
      title: 'Octopus Go',
      bands: [['Go', '00:00', '05:00']],
      note: 'Octopus Go: Die Standard-Zone (05–24 Uhr) ist der feste Bruttopreis oben. Trag den Go-Preis aus deinem Vertrag ein.'
    },
    own: { title: 'Eigene', bands: [], note: 'Eigene Zeitzonen: Leg mit „+ Zeitzone“ die Zeiten an, in denen ein anderer Preis gilt.' }
  };

  // ── reine Logik (auch für scripts/test-ui-zeitzonen.js) ─────────────────────────────────────────────────────────

  function pad2(n) { return (n < 10 ? '0' : '') + n; }
  function hhmm(min) { return pad2(Math.floor(min / 60)) + ':' + pad2(min % 60); }
  // „HH:MM“ wie der Sanitizer (zwei Ziffern, 00:00–23:59; als Ende auch 24:00) → Minute, sonst null.
  function parseHhmm(v, allow24) {
    if (typeof v !== 'string') return null;
    var s = v.trim();
    if (allow24 && s === '24:00') return 1440;
    var m = /^(\d\d):(\d\d)$/.exec(s);
    if (!m) return null;
    var h = Number(m[1]), mi = Number(m[2]);
    return h <= 23 && mi <= 59 ? h * 60 + mi : null;
  }
  // ct-Eingabe mit Komma oder Punkt („25,91“, „-1,2“, „30“) → Zahl; leer → ''; sonst null (keine Zahl).
  function parseCt(text) {
    // Nur außen Leerraum weg; „2 5,91“ ist keine Zahl (wie im Sanitizer), nicht still 25,91.
    var s = String(text == null ? '' : text).trim();
    if (s === '') return '';
    if (!/^[-+]?(\d+([.,]\d*)?|[.,]\d+)$/.test(s)) return null;
    var n = Number(s.replace(',', '.'));
    return Number.isFinite(n) ? n : null;
  }
  function fmtCt(n) {
    return Number(n).toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
  }
  // Preis eines Bandes so, wie der Server ihn annimmt: Zahl oder Zahl als Text (mit Punkt); sonst null.
  function bandPrice(v) {
    if (typeof v === 'number') return Number.isFinite(v) ? v : null;
    if (typeof v === 'string') { var p = parseCt(v); return typeof p === 'number' && v.indexOf(',') < 0 ? p : null; }
    return null;
  }
  function intSet(v, lo, hi) {
    if (v == null) return { ok: true, set: null };
    if (!Array.isArray(v) || v.length === 0) return { ok: false };
    var out = [];
    for (var i = 0; i < v.length; i++) {
      var x = v[i];
      if (typeof x !== 'number' || Math.floor(x) !== x || x < lo || x > hi) return { ok: false };
      if (out.indexOf(x) < 0) out.push(x);
    }
    out.sort(function (a, b) { return a - b; });
    return { ok: true, set: out };
  }

  // Ein Band prüfen wie sanitize_time_band (dvhub-config/src/sanitize.rs): Liste der Fehler (leer = gültig) + Warnungen.
  function checkBand(b) {
    var errors = [], warnings = [];
    if (!b || typeof b !== 'object' || Array.isArray(b)) return { errors: ['ist kein gültiger Eintrag'], warnings: warnings, timeOk: false };
    var s = parseHhmm(b.start, false), e = parseHhmm(b.end, true);
    if (s == null) errors.push('Beginn fehlt oder ist keine Uhrzeit (HH:MM)');
    if (e == null) errors.push('Ende fehlt oder ist keine Uhrzeit (HH:MM oder 24:00)');
    if (s != null && e != null) {
      if (s === e) errors.push('Beginn und Ende sind gleich – für den ganzen Tag 00:00 bis 24:00 wählen');
      else if (s % STEP || e % STEP) errors.push('Beginn und Ende müssen auf einer Viertelstunde liegen (:00, :15, :30, :45)');
    }
    var timeErrors = errors.length;
    var raw = b.priceCtKwh;
    var price = bandPrice(raw);
    if (raw === '' || raw == null) errors.push('Preis fehlt (ct/kWh brutto)');
    else if (price == null) errors.push('Preis „' + raw + '“ ist keine Zahl (z. B. 25,91)');
    else if (price > WARN_CT) warnings.push('Preis über ' + WARN_CT + ' ct/kWh – bitte prüfen');
    var priceErrors = errors.length - timeErrors;
    if (!intSet(b.days, 1, 7).ok) errors.push('mindestens einen Wochentag wählen');
    if (!intSet(b.months, 1, 12).ok) errors.push('mindestens einen Monat wählen');
    // timeOk: Zeiten, Tage und Monate stimmen (die Leiste zeigt das Band dann, auch wenn der Preis noch fehlt).
    return { errors: errors, warnings: warnings, timeOk: errors.length === priceErrors };
  }

  // Ganze Liste: Fehler je Band, Höchstzahl, Überlappungen (erstes Band gewinnt), nie genutzte Bänder.
  function checkBands(bands) {
    var list = Array.isArray(bands) ? bands : [];
    var perBand = list.map(checkBand);
    var general = [];
    if (bands != null && !Array.isArray(bands)) general.push('Zeitzonen sind keine Liste');
    if (list.length > MAX_BANDS) general.push('höchstens ' + MAX_BANDS + ' Zeitzonen (jetzt ' + list.length + ')');
    var shadow = shadowing(list, perBand);
    shadow.forEach(function (sh, j) {
      if (!sh) return;
      if (sh.never) perBand[j].warnings.push('wird nie verwendet: die Zeitzone(n) ' + sh.by.map(function (i) { return i + 1; }).join(', ') + ' darüber gelten zur selben Zeit und gewinnen');
      else perBand[j].warnings.push('überschneidet sich mit Zeitzone ' + sh.by.map(function (i) { return i + 1; }).join(', ') + ' – dort gilt die obere');
    });
    var ok = general.length === 0 && perBand.every(function (r) { return r.errors.length === 0; });
    return { ok: ok, general: general, perBand: perBand };
  }

  // Trifft Band b eine Ortsminute an einem Tag mit ISO-Wochentag wd und Monat mo? (Vortag wdPrev/moPrev für den Teil
  // nach Mitternacht; es zählt der Tag, an dem das Band beginnt -- wie TimeBand::matches.)
  function bandHits(b, minute, wd, mo, wdPrev, moPrev) {
    var s = parseHhmm(b.start, false), e = parseHhmm(b.end, true);
    if (s == null || e == null || s === e) return false;
    var prev;
    if (s < e) { if (minute < s || minute >= e) return false; prev = false; }
    else if (minute >= s) prev = false;
    else if (minute < e) prev = true;
    else return false;
    var d = intSet(b.days, 1, 7).set, m = intSet(b.months, 1, 12).set;
    var w = prev ? wdPrev : wd, mm = prev ? moPrev : mo;
    return (!d || d.indexOf(w) >= 0) && (!m || m.indexOf(mm) >= 0);
  }

  // Wer gilt in den 96 Viertelstunden eines Tages? [{owner: Index|-1, also: [weitere treffende Bänder]}]
  function daySlots(bands, valid, wd, mo, wdPrev, moPrev) {
    var out = [];
    for (var q = 0; q < 96; q++) {
      var hit = [];
      for (var i = 0; i < bands.length; i++) if (valid[i] && bandHits(bands[i], q * STEP, wd, mo, wdPrev, moPrev)) hit.push(i);
      out.push({ owner: hit.length ? hit[0] : -1, also: hit.slice(1) });
    }
    return out;
  }

  // Über alle Wochentage und Monate: welches gültige Band wird (teils/ganz) von einem früheren überdeckt?
  function shadowing(bands, perBand) {
    var valid = perBand.map(function (r) { return r.timeOk; });
    var used = bands.map(function () { return false; }), hitAny = bands.map(function () { return false; });
    var by = bands.map(function () { return []; });
    // Jeder Wochentag in jedem Monat, einmal mitten im Monat und einmal am Ersten (Vortag im Vormonat).
    for (var mo = 1; mo <= 12; mo++) {
      for (var wd = 1; wd <= 7; wd++) {
        for (var first = 0; first < 2; first++) {
        var slots = daySlots(bands, valid, wd, mo, wd === 1 ? 7 : wd - 1, first ? (mo === 1 ? 12 : mo - 1) : mo);
        slots.forEach(function (s) {
          if (s.owner < 0) return;
          used[s.owner] = true;
          hitAny[s.owner] = true;
          s.also.forEach(function (j) {
            hitAny[j] = true;
            if (by[j].indexOf(s.owner) < 0) by[j].push(s.owner);
          });
        });
        }
      }
    }
    return bands.map(function (b, j) {
      if (!valid[j] || !by[j].length) return null;
      by[j].sort(function (a, c) { return a - c; });
      return { by: by[j], never: hitAny[j] && !used[j] };
    });
  }

  // Band so, wie es gespeichert wird (Reihenfolge der Felder wie die Ausgabe des Sanitizers).
  function serializeBand(b) {
    if (!b || typeof b !== 'object' || Array.isArray(b)) return b;
    var out = { id: b.id, label: b.label == null ? '' : String(b.label), start: b.start, end: b.end };
    var p = typeof b.priceCtKwh === 'string' ? parseCt(b.priceCtKwh) : b.priceCtKwh;
    out.priceCtKwh = typeof p === 'number' ? p : b.priceCtKwh;
    if (b.days != null) out.days = b.days;
    if (b.months != null) out.months = b.months;
    return out;
  }

  function newId(bands) {
    var used = {};
    (bands || []).forEach(function (b) { if (b && b.id != null) used[String(b.id)] = true; });
    for (var n = 1; ; n++) if (!used['zone-' + n]) return 'zone-' + n;
  }

  function presetBands(key) {
    var p = PRESETS[key];
    var out = [];
    (p ? p.bands : []).forEach(function (x) {
      out.push({ id: newId(out), label: x[0], start: x[1], end: x[2], priceCtKwh: '' });
    });
    return out;
  }

  // ISO-Wochentag und Monat eines Datums „YYYY-MM-DD“ (Kalender, ohne Zeitzone).
  function dayInfo(iso) {
    var m = /^(\d{4})-(\d\d)-(\d\d)$/.exec(iso || '');
    if (!m) return null;
    var d = new Date(Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3])));
    var p = new Date(d.getTime() - 86400000);
    var iw = function (x) { return ((x.getUTCDay() + 6) % 7) + 1; };
    return { wd: iw(d), mo: d.getUTCMonth() + 1, wdPrev: iw(p), moPrev: p.getUTCMonth() + 1 };
  }

  function summaryOf(b) {
    var d = intSet(b.days, 1, 7), m = intSet(b.months, 1, 12);
    var parts = [];
    if (!d.ok) parts.push('kein Tag');
    else if (d.set && d.set.length < 7) parts.push(rangeText(d.set, DAY_NAMES));
    if (!m.ok) parts.push('kein Monat');
    else if (m.set && m.set.length < 12) parts.push(rangeText(m.set, MONTH_NAMES));
    return parts.length ? parts.join(' · ') : 'täglich';
  }
  function rangeText(set, names) {
    var out = [], i = 0;
    while (i < set.length) {
      var j = i;
      while (j + 1 < set.length && set[j + 1] === set[j] + 1) j++;
      out.push(j - i >= 2 ? names[set[i] - 1] + '–' + names[set[j] - 1] : set.slice(i, j + 1).map(function (x) { return names[x - 1]; }).join(', '));
      i = j + 1;
    }
    return out.join(', ');
  }

  var logic = {
    parseHhmm: parseHhmm, parseCt: parseCt, checkBand: checkBand, checkBands: checkBands, daySlots: daySlots,
    serializeBand: serializeBand, presetBands: presetBands, dayInfo: dayInfo, summaryOf: summaryOf, PRESETS: PRESETS,
    m3Windows: m3Windows, m3Hits: m3Hits, mergedModule3: mergedModule3, zoned: zoned, fmtWhen: fmtWhen
  };
  if (typeof window !== 'undefined') window.DVhubZeitzonen = logic;

  // ── Einstellungen ───────────────────────────────────────────────────────────────────────────────────────────────

  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  }
  function g(name) {
    // Globale Bindungen von settings.js (let/function auf oberster Ebene); fehlen sie, bleibt alles aus.
    try {
      switch (name) {
        case 'draft': return typeof currentDraftConfig !== 'undefined' ? currentDraftConfig : undefined; // eslint-disable-line no-undef
        case 'raw': return typeof currentRawConfig !== 'undefined' ? currentRawConfig : undefined; // eslint-disable-line no-undef
        case 'periods': return typeof pricingPeriodsDraft !== 'undefined' ? pricingPeriodsDraft : undefined; // eslint-disable-line no-undef
      }
    } catch (e) { /* noch nicht initialisiert */ }
    return undefined;
  }
  function settingsReady() {
    return typeof window.serializePricingPeriods === 'function' && typeof window.validatePricingPeriods === 'function'
      && typeof window.collectConfigFromForm === 'function' && Array.isArray(g('periods'));
  }
  function stdPricing() {
    var d = g('draft');
    if (!d || typeof d !== 'object') return null;
    if (!d.userEnergyPricing || typeof d.userEnergyPricing !== 'object') d.userEnergyPricing = {};
    return d.userEnergyPricing;
  }
  function isFixed(mode) { return mode == null || mode === '' || mode === 'fixed'; }
  function periodName(p, i) { return p.label ? '„' + p.label + '“' : (p.id || 'Nr. ' + (i + 1)); }

  function installWrappers() {
    if (window.__dvhubZeitzonenWrapped) return;
    window.__dvhubZeitzonenWrapped = true;
    var origSerialize = window.serializePricingPeriods;
    window.serializePricingPeriods = function (periods) {
      var out = origSerialize.apply(this, arguments);
      var src = Array.isArray(periods) ? periods : [];
      out.forEach(function (p, i) {
        var s = src[i];
        if (!s || s.timeBands === undefined || p.mode !== 'fixed') return;
        // Reihenfolge wie sanitize_periods (… module3Windows, timeBands, costs): Der Dreiwege-Abgleich vergleicht
        // JSON-Text, ein unveränderter Zeitraum muss gleich aussehen.
        var costs = p.costs, hasCosts = Object.prototype.hasOwnProperty.call(p, 'costs');
        if (hasCosts) delete p.costs;
        p.timeBands = Array.isArray(s.timeBands) ? s.timeBands.map(serializeBand) : s.timeBands;
        if (hasCosts) p.costs = costs;
      });
      return out;
    };
    var origValidate = window.validatePricingPeriods;
    window.validatePricingPeriods = function (periods) {
      var r = origValidate.apply(this, arguments);
      var extra = [];
      var add = function (prefix, bands) {
        // Geprüft wird, was gespeichert würde (Preis mit Komma schon als Zahl).
        var c = checkBands(Array.isArray(bands) ? bands.map(serializeBand) : bands);
        c.general.forEach(function (m) { extra.push(prefix + ': ' + m + '.'); });
        c.perBand.forEach(function (pb, j) {
          pb.errors.forEach(function (m) { extra.push(prefix + ', Zeitzone ' + (j + 1) + bandName(bands[j]) + ': ' + m + '.'); });
        });
      };
      var u = stdPricing();
      if (u && isFixed(u.mode) && u.timeBands !== undefined) {
        add('Standard-Tarif', u.timeBands);
        var std = bandPrice(u.fixedGrossImportCtKwh);
        if (Array.isArray(u.timeBands) && u.timeBands.length && std == null) {
          extra.push('Standard-Tarif: Fester Bruttopreis fehlt – er gilt außerhalb der Zeitzonen.');
        } else if (Array.isArray(u.timeBands) && u.timeBands.length && std < 0) {
          // Eigene Feldgrenze (fields.json: userEnergyPricing.fixedGrossImportCtKwh min 0): sonst verwirft der Server den
          // Preis und nimmt 30 ct. Bandpreise und der Festpreis eines Zeitraums dürfen negativ sein.
          extra.push('Standard-Tarif: Fester Bruttopreis darf nicht negativ sein – er gilt außerhalb der Zeitzonen.');
        }
      }
      (Array.isArray(periods) ? periods : []).forEach(function (p, i) {
        if (p && (p.mode || 'fixed') === 'fixed' && p.timeBands !== undefined) add('Zeitraum ' + periodName(p, i), p.timeBands);
      });
      if (!extra.length) return r;
      return { valid: false, messages: extra.concat(r.messages || []), periods: r.periods };
    };
    var origCollect = window.collectConfigFromForm;
    window.collectConfigFromForm = function () {
      var next = origCollect.apply(this, arguments);
      var u = next && next.userEnergyPricing;
      if (u && u.timeBands !== undefined) {
        if (!isFixed(u.mode)) delete u.timeBands;
        else if (Array.isArray(u.timeBands)) u.timeBands = u.timeBands.map(serializeBand);
      }
      return next;
    };
  }
  function bandName(b) { return b && b.label ? ' „' + b.label + '“' : ''; }

  // Der Speicherleiste zeigen, dass sich etwas geändert hat (sie vergleicht currentDraftConfig mit dem Stand).
  function changed() {
    var u = stdPricing();
    var ps = g('periods');
    if (u && Array.isArray(ps)) u.periods = window.serializePricingPeriods(ps);
    if (typeof window.updateSaveBar === 'function') window.updateSaveBar();
  }

  function timeSelect(value, isEnd) {
    var s = el('select', 'config-select zv-time');
    var known = false;
    for (var q = isEnd ? 1 : 0; q <= (isEnd ? 96 : 95); q++) {
      var t = hhmm(q * STEP);
      var o = el('option', null, t);
      o.value = t;
      if (t === value) { o.selected = true; known = true; }
      s.appendChild(o);
    }
    if (!known) {
      // Alter oder fremder Wert bleibt sichtbar (ungültige werden als Fehler gemeldet), statt still ersetzt zu werden;
      // als Ende ist auch 00:00 gültig (= Mitternacht, wie 24:00).
      var m = parseHhmm(value, isEnd);
      var fine = m != null && m % STEP === 0;
      var x = el('option', null, value ? value + (fine ? '' : ' (ungültig)') : '– wählen –');
      x.value = value == null ? '' : String(value);
      x.selected = true;
      s.insertBefore(x, s.firstChild);
    }
    return s;
  }

  // Editor für eine Liste. ctx: {key, title, getBands(), setBands(list|undefined), basePrice(), inherited(), range}
  function buildEditor(ctx) {
    var box = el('div', 'zv-box');
    box.dataset.zvFor = ctx.key;
    // Der gerade gezeichnete Editor (rerender sucht ihn, falls die eingefangene Box schon abgelöst ist); schwach, damit
    // der zwischengespeicherte Kontext keinen entfernten Editorbaum festhält.
    ctx.box = typeof WeakRef === 'function' ? new WeakRef(box) : { deref: function () { return box; } };
    var bands = ctx.getBands();
    var inherited = ctx.inherited ? ctx.inherited() : null;
    var head = el('div', 'zv-head');
    head.appendChild(el('span', 'zv-title', 'Zeitzonen (zeitvariabler Festpreis)'));
    box.appendChild(head);

    if (bands === undefined && inherited && inherited.length) {
      box.appendChild(el('p', 'zv-intro', 'Dieser Zeitraum übernimmt die ' + inherited.length + ' Zeitzone(n) des Standard-Tarifs; außerhalb gilt der feste Bruttopreis dieses Zeitraums.'));
      box.appendChild(buildBar(inherited, checkBands(inherited), ctx));
      var acts = el('div', 'zv-actions');
      var own = el('button', 'btn btn-ghost btn-small', 'Eigene Zeitzonen für diesen Zeitraum');
      own.type = 'button';
      own.addEventListener('click', function () { var cur = ctx.inherited() || []; ctx.setBands(JSON.parse(JSON.stringify(cur))); rerender(box, ctx); });
      var off = el('button', 'btn btn-ghost btn-small', 'Hier keine Zeitzonen');
      off.type = 'button';
      off.addEventListener('click', function () { ctx.setBands([]); rerender(box, ctx); });
      acts.appendChild(own); acts.appendChild(off);
      box.appendChild(acts);
      return box;
    }

    var list = Array.isArray(bands) ? bands : [];
    var check = checkBands(bands);
    box.appendChild(el('p', 'zv-intro', list.length
      ? 'In diesen Zeiten gilt statt des festen Bruttopreises der Preis der Zeitzone (brutto, Gesamtpreis). Überschneiden sich zwei Zeitzonen, gilt die obere. Zeiten ohne Zeitzone kosten den festen Bruttopreis.'
      : (Array.isArray(bands) && inherited && inherited.length
        ? 'Dieser Zeitraum hat ausdrücklich keine Zeitzonen (die ' + inherited.length + ' des Standard-Tarifs gelten hier nicht).'
        : 'Keine Zeitzonen: Es gilt rund um die Uhr der feste Bruttopreis. Für Tarife wie Octopus Heat oder Go eine Vorlage wählen oder „+ Zeitzone“.')));

    // Vorlagen
    var pre = el('div', 'zv-actions');
    var lab = el('label', 'zv-preset');
    lab.appendChild(el('span', 'zv-l', 'Vorlage'));
    var sel = el('select', 'config-select zv-preset-select');
    [['', '– wählen –'], ['heat', PRESETS.heat.title], ['go', PRESETS.go.title], ['own', PRESETS.own.title]].forEach(function (o) {
      var x = el('option', null, o[1]); x.value = o[0]; sel.appendChild(x);
    });
    sel.addEventListener('change', function () {
      var key = sel.value;
      if (!key) return;
      var cur = Array.isArray(ctx.getBands()) ? ctx.getBands() : [];
      var apply = function () {
        ctx.setBands(presetBands(key));
        ctx.note = PRESETS[key].note;
        rerender(box, ctx);
      };
      if (cur.length && typeof window.dvConfirm === 'function') {
        window.dvConfirm('Die Vorlage „' + PRESETS[key].title + '“ ersetzt die ' + cur.length + ' Zeitzone(n) hier. Preise trägst du danach neu ein.', {
          title: 'Vorlage übernehmen?', okLabel: 'Ersetzen', cancelLabel: 'Abbrechen'
        }).then(function (ok) { if (ok) apply(); else sel.value = ''; });
      } else if (!cur.length || window.confirm('Die Vorlage ersetzt die Zeitzonen hier. Fortfahren?')) apply();
      else sel.value = '';
    });
    lab.appendChild(sel);
    pre.appendChild(lab);
    var addBtn = el('button', 'btn btn-ghost btn-small zv-add', '+ Zeitzone');
    addBtn.type = 'button';
    addBtn.disabled = list.length >= MAX_BANDS;
    addBtn.addEventListener('click', function () {
      // Aktueller Entwurf, nicht die Liste beim Zeichnen: eine eben getippte Änderung (Neuzeichnen kommt erst nach dem
      // Klick) bliebe sonst auf der Strecke.
      var cur = ctx.getBands();
      var next = Array.isArray(cur) ? cur.slice() : [];
      if (next.length >= MAX_BANDS) return;
      next.push({ id: newId(next), label: '', start: '00:00', end: '06:00', priceCtKwh: '' });
      ctx.setBands(next);
      ctx.focusKey = (next.length - 1) + '-name';
      rerender(box, ctx);
    });
    pre.appendChild(addBtn);
    if (Array.isArray(bands) && inherited && inherited.length) {
      var back = el('button', 'btn btn-ghost btn-small', 'Wieder vom Standard-Tarif übernehmen');
      back.type = 'button';
      back.addEventListener('click', function () { ctx.setBands(undefined); rerender(box, ctx); });
      pre.appendChild(back);
    }
    box.appendChild(pre);
    if (ctx.note) box.appendChild(el('p', 'zv-note', ctx.note));
    if (list.length) box.appendChild(el('p', 'zv-hint', 'Die Preise je Zone stehen in deinem Vertrag (je Postleitzahl verschieden), z. B. 25,91.'));

    check.general.forEach(function (m) { box.appendChild(el('p', 'zv-msg is-error', m)); });
    if (list.length) {
      box.appendChild(buildTable(list, check, ctx, box));
      box.appendChild(buildBar(list, check, ctx));
    }
    var errs = check.perBand.reduce(function (n, r) { return n + r.errors.length; }, check.general.length);
    if (errs) box.appendChild(el('p', 'zv-msg is-error zv-sum', errs === 1 ? '1 Fehler – so lässt sich nicht speichern.' : errs + ' Fehler – so lässt sich nicht speichern.'));
    return box;
  }

  function buildTable(list, check, ctx, box) {
    var wrap = el('div', 'zv-table-wrap');
    var t = el('table', 'zv-table');
    var hr = el('tr');
    ['', 'Name', 'von', 'bis', 'ct/kWh', 'gilt', ''].forEach(function (h) { hr.appendChild(el('th', null, h)); });
    var thead = el('thead'); thead.appendChild(hr); t.appendChild(thead);
    var tb = el('tbody');
    // silent: nur den Entwurf nachführen (bei jeder Eingabe), ohne neu zu zeichnen; so speichert auch Strg+S den
    // gerade getippten Wert, bevor das Feld verlassen wurde.
    var update = function (i, patch, structural, silent) {
      var next = list.map(function (b) { return b; });
      var b = {};
      Object.keys(next[i] || {}).forEach(function (k) { b[k] = next[i][k]; });
      Object.keys(patch).forEach(function (k) { if (patch[k] === undefined) delete b[k]; else b[k] = patch[k]; });
      next[i] = b;
      ctx.setBands(next);
      // Auch ohne sofortiges Neuzeichnen: Knöpfe dieser Tabelle (Löschen, Reihenfolge) sehen den neuen Stand.
      list = next;
      if (silent) { changed(); return; }
      rerender(box, ctx, structural ? i : null);
    };
    list.forEach(function (b, i) {
      var r = check.perBand[i];
      var tr = el('tr', r.errors.length ? 'is-error' : (r.warnings.length ? 'is-warn' : ''));
      tr.dataset.zvRow = String(i);
      var sw = el('td', 'zv-sw');
      var dot = el('span', 'zv-dot');
      dot.style.background = colorVar(colorOf(list, i));
      sw.appendChild(dot);
      sw.appendChild(el('span', 'zv-n', String(i + 1)));
      tr.appendChild(sw);
      var tdN = el('td');
      var name = el('input', 'config-input zv-name');
      name.type = 'text'; name.value = b && b.label != null ? b.label : ''; name.placeholder = 'z. B. Niedrig';
      name.maxLength = 40; name.dataset.zvKey = i + '-name';
      name.addEventListener('input', function () { update(i, { label: name.value.trim() }, false, true); });
      name.addEventListener('change', function () { update(i, { label: name.value.trim() }); });
      tdN.appendChild(name); tr.appendChild(tdN);
      var tdS = el('td'); var s = timeSelect(b && b.start, false); s.dataset.zvKey = i + '-start';
      s.addEventListener('change', function () { update(i, { start: s.value }); });
      tdS.appendChild(s); tr.appendChild(tdS);
      var tdE = el('td'); var e = timeSelect(b && b.end, true); e.dataset.zvKey = i + '-end';
      e.addEventListener('change', function () { update(i, { end: e.value }); });
      tdE.appendChild(e); tr.appendChild(tdE);
      var tdP = el('td');
      var p = el('input', 'config-input zv-price');
      p.dataset.zvKey = i + '-price';
      p.type = 'text'; p.inputMode = 'decimal'; p.autocomplete = 'off'; p.placeholder = 'z. B. 25,91';
      var pv = b ? b.priceCtKwh : '';
      p.value = typeof pv === 'number' ? String(pv).replace('.', ',') : (pv == null ? '' : String(pv));
      var priceOf = function () { var v = parseCt(p.value); return typeof v === 'number' ? v : p.value.trim(); };
      p.addEventListener('input', function () { update(i, { priceCtKwh: priceOf() }, false, true); });
      p.addEventListener('change', function () { update(i, { priceCtKwh: priceOf() }); });
      tdP.appendChild(p); tr.appendChild(tdP);
      var tdG = el('td', 'zv-when');
      var more = el('button', 'zv-more', summaryOf(b || {}));
      more.type = 'button'; more.dataset.zvKey = i + '-when';
      more.title = 'Wochentage und Monate wählen';
      tdG.appendChild(more); tr.appendChild(tdG);
      var tdA = el('td', 'zv-act');
      [['↑', 'nach oben (hat dann Vorrang)', i > 0, -1], ['↓', 'nach unten', i < list.length - 1, 1]].forEach(function (a) {
        var btn = el('button', 'zv-icon', a[0]); btn.type = 'button'; btn.title = a[1]; btn.disabled = !a[2];
        btn.setAttribute('aria-label', a[1]);
        btn.addEventListener('click', function () {
          var next = list.slice(), j = i + a[3];
          var x = next[i]; next[i] = next[j]; next[j] = x;
          ctx.setBands(next); rerender(box, ctx);
        });
        tdA.appendChild(btn);
      });
      var del = el('button', 'zv-icon is-del', '✕'); del.type = 'button'; del.title = 'Zeitzone löschen';
      del.setAttribute('aria-label', 'Zeitzone ' + (i + 1) + ' löschen');
      del.addEventListener('click', function () {
        var next = list.slice(); next.splice(i, 1);
        ctx.setBands(next.length || !ctx.dropWhenEmpty || !ctx.dropWhenEmpty() ? next : undefined);
        rerender(box, ctx);
      });
      tdA.appendChild(del);
      tr.appendChild(tdA);
      tb.appendChild(tr);

      var detail = el('tr', 'zv-detail');
      detail.hidden = ctx.open !== i;
      var td = el('td'); td.colSpan = 7;
      td.appendChild(chipGroup('Wochentage', DAY_NAMES, b && b.days, 7, function (set) { update(i, { days: set }, true); }, i));
      td.appendChild(chipGroup('Monate', MONTH_NAMES, b && b.months, 12, function (set) { update(i, { months: set }, true); }, i));
      td.appendChild(el('p', 'zv-hint', 'Über Mitternacht zählt der Tag, an dem die Zeitzone beginnt (Fr 22:00–02:00 gilt auch Sa 01:00).'));
      detail.appendChild(td);
      more.addEventListener('click', function () { detail.hidden = !detail.hidden; ctx.open = detail.hidden ? null : i; });
      tb.appendChild(detail);

      if (r.errors.length || r.warnings.length) {
        var mr = el('tr', 'zv-msgrow');
        var mtd = el('td'); mtd.colSpan = 7;
        r.errors.forEach(function (m) { mtd.appendChild(el('p', 'zv-msg is-error', 'Zeitzone ' + (i + 1) + ': ' + m + '.')); });
        r.warnings.forEach(function (m) { mtd.appendChild(el('p', 'zv-msg is-warn', 'Zeitzone ' + (i + 1) + ': ' + m + '.')); });
        mr.appendChild(mtd);
        tb.appendChild(mr);
      }
    });
    t.appendChild(tb);
    wrap.appendChild(t);
    return wrap;
  }

  function chipGroup(title, names, value, n, onSet, keyPrefix) {
    var grp = el('div', 'zv-chips');
    grp.appendChild(el('span', 'zv-l', title));
    var cur = intSet(value, 1, n);
    var set = cur.ok ? (cur.set || names.map(function (_, i) { return i + 1; })) : [];
    names.forEach(function (nm, i) {
      var lab = el('label', 'zv-chip');
      var cb = el('input'); cb.type = 'checkbox'; cb.checked = set.indexOf(i + 1) >= 0;
      cb.addEventListener('change', function () {
        var next = [];
        grp.querySelectorAll('input').forEach(function (x, k) { if (x.checked) next.push(k + 1); });
        // Alle gewählt = keine Einschränkung (Feld fällt weg); keins = Fehler wie im Sanitizer.
        onSet(next.length === n ? undefined : next);
      });
      cb.dataset.zvKey = keyPrefix + '-' + title + '-' + i;
      lab.appendChild(cb); lab.appendChild(el('span', null, nm));
      grp.appendChild(lab);
    });
    return grp;
  }

  function colorOf(list, i) {
    var labels = [];
    for (var k = 0; k <= i; k++) {
      var l = (list[k] && list[k].label) || ('#' + (k + 1));
      if (labels.indexOf(l) < 0) labels.push(l);
    }
    var mine = (list[i] && list[i].label) || ('#' + (i + 1));
    return COLORS[labels.indexOf(mine) % COLORS.length];
  }
  function colorVar(c) { return 'var(--' + c + ', #888)'; }

  // §14a-Modul-3-Fenster wie configured_module3_windows (user_energy_pricing.rs): nur mit usesParagraph14aModule3,
  // Fenster aktiv, Preis eine Zahl, Uhrzeit H:MM oder HH:MM; über Mitternacht erlaubt, start = end trifft nie.
  function hm3(v) {
    var m = typeof v === 'string' ? /^(\d{1,2}):(\d\d)$/.exec(v) : null;
    if (!m) return null;
    var h = Number(m[1]), mi = Number(m[2]);
    return h <= 23 && mi <= 59 ? h * 60 + mi : null;
  }
  function m3Windows(pricing) {
    if (!pricing || pricing.usesParagraph14aModule3 !== true) return [];
    var map = pricing.module3Windows;
    if (!map || typeof map !== 'object') return [];
    var keys = Object.keys(map);
    var out = [];
    keys.forEach(function (k) {
      var w = map[k];
      if (!w || w.enabled !== true) return;
      // Wie js::number im Auflöser (= JS Number()): leer oder null zählt als 0 ct, nicht als „kein Fenster“.
      var price = Number(w.priceCtKwh);
      var a = hm3(w.start), e = hm3(w.end);
      if (!Number.isFinite(price) || a == null || e == null) return;
      out.push({ label: w.label ? String(w.label) : k, start: a, end: e, price: price });
    });
    return out;
  }
  function m3Hits(w, minute) {
    return w.start <= w.end ? minute >= w.start && minute < w.end : minute >= w.start || minute < w.end;
  }
  // Modul 3 eines Zeitraums: wie deep_merge(Standard, Zeitraum) für die beiden Schlüssel.
  function mergedModule3(std, period) {
    var uses = period && period.usesParagraph14aModule3 !== undefined ? period.usesParagraph14aModule3 : (std && std.usesParagraph14aModule3);
    var win = {};
    [std && std.module3Windows, period && period.module3Windows].forEach(function (m) {
      if (!m || typeof m !== 'object') return;
      Object.keys(m).forEach(function (k) {
        var cur = win[k], v = m[k];
        win[k] = cur && typeof cur === 'object' && v && typeof v === 'object' && !Array.isArray(v) ? Object.assign({}, cur, v) : v;
      });
    });
    return { usesParagraph14aModule3: uses === true, module3Windows: win };
  }

  function priceText(b) {
    var p = bandPrice(serializeBand(b).priceCtKwh);
    return p == null ? '(Preis fehlt)' : fmtCt(p) + ' ct';
  }

  function todayIso() {
    var d = new Date();
    return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate());
  }

  function buildBar(list, check, ctx) {
    var wrap = el('div', 'zv-bar-wrap');
    var valid = check.perBand.map(function (r) { return r.timeOk; });
    var restricted = list.some(function (b) { return b && (b.days != null || b.months != null); });
    var head = el('div', 'zv-bar-head');
    head.appendChild(el('span', 'zv-l', 'Tagesverlauf'));
    var date = null;
    if (restricted) {
      date = el('input', 'config-input zv-date');
      date.type = 'date';
      var r = ctx.range ? ctx.range() : null;
      var d = ctx.previewDate || todayIso();
      if (r && r.start && d < r.start) d = r.start;
      if (r && r.end && d > r.end) d = r.end;
      date.value = d;
      head.appendChild(el('span', 'zv-hint', 'für den'));
      head.appendChild(date);
    } else {
      head.appendChild(el('span', 'zv-hint', 'gilt jeden Tag gleich'));
    }
    wrap.appendChild(head);
    var bar = el('div', 'zv-bar');
    bar.setAttribute('role', 'img');
    var legend = el('div', 'zv-legend');
    var notes = el('div', 'zv-bar-notes');
    var draw = function () {
      bar.textContent = ''; legend.textContent = ''; notes.textContent = '';
      var info = date ? dayInfo(date.value) : null;
      var slots = info
        ? daySlots(list, valid, info.wd, info.mo, info.wdPrev, info.moPrev)
        : daySlots(list, valid, 1, 1, 1, 1);
      var base = ctx.basePrice ? ctx.basePrice() : null;
      // Aktive §14a-Modul-3-Fenster gehen im Modus fest jeder Zeitzone und dem Grundpreis vor (wie der Auflöser).
      var m3 = ctx.module3 ? ctx.module3() : [];
      var m3Used = {};
      // Stücke auf Minuten genau: Zeitzonen liegen im Viertelstunden-Raster, §14a-Fenster dürfen dazwischen liegen.
      var cuts = {};
      for (var c = 0; c <= 96; c++) cuts[c * STEP] = true;
      m3.forEach(function (w) { cuts[w.start] = true; cuts[w.end] = true; });
      var pts = Object.keys(cuts).map(Number).filter(function (x) { return x >= 0 && x <= 1440; }).sort(function (x, y) { return x - y; });
      var pieces = [];
      for (var pi = 0; pi + 1 < pts.length; pi++) {
        var a0 = pts[pi], e0 = pts[pi + 1], owner = -1, also = [];
        for (var w = 0; w < m3.length; w++) if (m3Hits(m3[w], a0)) { owner = -2 - w; m3Used[w] = true; break; }
        if (owner === -1) { var sl = slots[Math.floor(a0 / STEP)]; owner = sl.owner; also = sl.also; }
        var last = pieces[pieces.length - 1];
        if (last && last.owner === owner && last.also.join(',') === also.join(',')) last.to = e0;
        else pieces.push({ from: a0, to: e0, owner: owner, also: also });
      }
      var aria = [];
      pieces.forEach(function (pc) {
        var o = pc.owner, ov = pc.also.join(',');
        var seg = el('div', 'zv-seg' + (o === -1 ? ' is-gap' : '') + (o <= -2 ? ' is-m3' : '') + (ov ? ' is-overlap' : ''));
        seg.style.flex = String(pc.to - pc.from);
        var from = hhmm(pc.from), to = hhmm(pc.to);
        var text;
        if (o === -1) {
          text = from + '–' + to + ': fester Bruttopreis' + (base != null ? ' ' + fmtCt(base) + ' ct' : '');
        } else if (o <= -2) {
          var mw = m3[-2 - o];
          text = from + '–' + to + ': §14a Modul 3 „' + mw.label + '“ ' + fmtCt(mw.price) + ' ct (geht der Zeitzone vor)';
        } else {
          var b = list[o];
          seg.style.background = colorVar(colorOf(list, o));
          text = from + '–' + to + ': ' + ((b.label) || 'Zeitzone ' + (o + 1)) + ' ' + priceText(b);
          if (ov) {
            text += ' (überschneidet sich mit ' + pc.also.map(function (j) { return 'Zeitzone ' + (j + 1); }).join(', ') + ', es gilt Zeitzone ' + (o + 1) + ')';
            notes.appendChild(el('p', 'zv-msg is-warn', 'Überschneidung ' + from + '–' + to + ': es gilt Zeitzone ' + (o + 1) + bandName(b) + ', nicht ' + pc.also.map(function (j) { return (j + 1) + bandName(list[j]); }).join(', ') + '.'));
          }
        }
        seg.title = text;
        aria.push(text);
        if (pc.to - pc.from >= 120) seg.appendChild(el('span', 'zv-seg-l', o === -1 ? 'Grundpreis' : (o <= -2 ? '§14a' : ((list[o].label) || String(o + 1)))));
        bar.appendChild(seg);
      });
      bar.setAttribute('aria-label', aria.join('; '));
      var seen = {};
      list.forEach(function (b, i) {
        if (!valid[i]) return;
        var key = (b.label || '#' + (i + 1)) + '|' + priceText(b);
        if (seen[key]) return;
        seen[key] = true;
        var it = el('span', 'zv-leg');
        var dt = el('span', 'zv-dot'); dt.style.background = colorVar(colorOf(list, i));
        it.appendChild(dt);
        it.appendChild(document.createTextNode((b.label || 'Zeitzone ' + (i + 1)) + ' ' + priceText(b)));
        legend.appendChild(it);
      });
      m3.forEach(function (mw, w) {
        if (!m3Used[w]) return;
        var it = el('span', 'zv-leg');
        it.appendChild(el('span', 'zv-dot is-m3'));
        it.appendChild(document.createTextNode('§14a Modul 3 „' + mw.label + '“ ' + fmtCt(mw.price) + ' ct (geht vor)'));
        legend.appendChild(it);
      });
      var gi = el('span', 'zv-leg');
      gi.appendChild(el('span', 'zv-dot is-gap'));
      gi.appendChild(document.createTextNode('ohne Zeitzone: fester Bruttopreis' + (base != null ? ' ' + fmtCt(base) + ' ct' : '')));
      legend.appendChild(gi);
      if (check.perBand.some(function (r) { return !r.timeOk; })) legend.appendChild(el('span', 'zv-leg zv-hint', 'Zeitzonen mit falscher Zeit fehlen in der Leiste.'));
    };
    if (date) date.addEventListener('change', function () { ctx.previewDate = date.value; draw(); });
    draw();
    wrap.appendChild(bar);
    var ticks = el('div', 'zv-ticks');
    for (var h = 0; h <= 24; h += 3) {
      var tk = el('span', null, pad2(h));
      tk.style.left = (h / 24 * 100) + '%';
      ticks.appendChild(tk);
    }
    wrap.appendChild(ticks);
    wrap.appendChild(legend);
    wrap.appendChild(notes);
    return wrap;
  }

  // Neu zeichnen erst nach dem Ereignis und nie mitten in einem Klick: Verlässt man ein Feld per Klick auf einen Knopf,
  // kommt „change“ schon beim Drücken; ersetzt man den Editor dann, ginge der Klick ins Leere. Darum wartet das Neuzeichnen
  // bis nach dem Loslassen (der Klick läuft in derselben Aufgabe davor). Der Fokus wird im neuen Editor wiederhergestellt
  // (gleicher data-zv-key), statt mit dem alten Feld zu verschwinden.
  var pointerDown = false, pending = [];
  if (typeof document !== 'undefined' && document.addEventListener) {
    document.addEventListener('pointerdown', function () { pointerDown = true; }, true);
    var release = function () { pointerDown = false; setTimeout(flush, 0); };
    document.addEventListener('pointerup', release, true);
    document.addEventListener('pointercancel', release, true);
  }
  function flush() {
    if (pointerDown) return;
    var jobs = pending; pending = [];
    jobs.forEach(function (j) { j(); });
  }
  function later(job) { pending.push(job); setTimeout(flush, 0); }

  // Hängt der Knoten noch im Dokument? `parentNode` allein reicht nicht: settings.js leert beim Neuzeichnen den ganzen
  // Bereich (`innerHTML = ''`), der alte Editor hängt dann weiter an seinem ebenfalls abgelösten Block.
  function live(n) {
    if (!n || !n.parentNode) return false;
    if (typeof n.isConnected === 'boolean') return n.isConnected;
    return !!(document.documentElement && document.documentElement.contains(n));
  }

  // Einen gezeichneten Editor durch einen frischen ersetzen, Fokus mitnehmen.
  function rebuild(box, ctx) {
    if (!live(box)) return null;
    var a = document.activeElement;
    var key = ctx.focusKey || (a && box.contains(a) && a.dataset ? a.dataset.zvKey : null);
    ctx.focusKey = null;
    var nb = buildEditor(ctx);
    box.parentNode.replaceChild(nb, box);
    if (key) {
      var f = nb.querySelector('[data-zv-key="' + key + '"]');
      if (f) f.focus({ preventScroll: true });
    }
    return nb;
  }

  function rerender(box, ctx, openRow) {
    if (openRow != null) ctx.open = openRow;
    changed();
    // Die Box schon beim Vormerken auflösen: Ist sie dann abgelöst (Neuzeichnen kam während einer Rückfrage dazwischen),
    // den aktuellen Editor des Kontexts nehmen, sonst bliebe die Anzeige alt und ein altes Feld überschriebe den
    // Entwurf. Zwei gleichzeitig vorgemerkte Neuzeichnungen bleiben so bei einer (die zweite findet ihre Box abgelöst).
    var target = box;
    if (!live(box)) {
      var cur = ctx.box && ctx.box.deref();
      target = live(cur) ? cur : null;
    }
    if (!target) return;
    later(function () {
      if (!rebuild(target, ctx)) return;
      // Zeiträume zeigen die Zeitzonen des Standard-Tarifs (Vererbung, „Wieder übernehmen“): alle mitziehen.
      if (ctx.key === 'std') refreshAll(true);
    });
  }

  // Alle (bzw. nur die vom Standard-Tarif abhängigen) Editoren neu zeichnen, z. B. nach einer Änderung am festen
  // Bruttopreis oder an §14a-Fenstern, die settings.js ohne Neuaufbau der Seite übernimmt.
  function refreshAll(onlyPeriods) {
    document.querySelectorAll('.zv-box[data-zv-for]').forEach(function (box) {
      var ctx = ctxCache[box.dataset.zvFor];
      if (!ctx) return;
      if (onlyPeriods && ctx.key === 'std') return;
      rebuild(box, ctx);
    });
  }

  var ctxCache = {};
  function ctxFor(key, make) {
    var c = ctxCache[key] || (ctxCache[key] = { key: key });
    make(c);
    return c;
  }

  // Zeitraum an Position idx (Reihenfolge wie im Editor von settings.js); die Kennung muss noch passen. Über die
  // Position statt nur die Kennung, weil Kennungen doppelt vorkommen können.
  function periodAt(idx, id) {
    var ps = g('periods') || [];
    var p = ps[idx];
    return p && p.id === id ? p : null;
  }

  function mountSettings() {
    if (!settingsReady()) return;
    installWrappers();
    var addBtn = document.getElementById('addPricingPeriodBtn');
    var section = addBtn && addBtn.closest('section');
    if (!section) return;
    var u = stdPricing();
    if (!u) return;
    var stdBands = function () { var x = stdPricing(); return x && isFixed(x.mode) && Array.isArray(x.timeBands) ? x.timeBands : null; };

    // Standard-Tarif
    if (!section.querySelector('[data-zv-for="std"]')) {
      if (isFixed(u.mode)) {
        var priceInput = section.querySelector('input[data-std-path="fixedGrossImportCtKwh"]');
        var grid = priceInput && priceInput.closest('.config-row-grid');
        if (grid) {
          var c = ctxFor('std', function (c) {
            c.getBands = function () { var x = stdPricing(); return x ? x.timeBands : undefined; };
            c.setBands = function (list) {
              var x = stdPricing();
              if (!x) return;
              if (list === undefined) delete x.timeBands; else x.timeBands = list;
            };
            c.basePrice = function () { var x = stdPricing(); return x ? bandPrice(x.fixedGrossImportCtKwh) : null; };
            c.module3 = function () { return m3Windows(stdPricing()); };
            c.inherited = null;
            c.range = null;
            // Standard-Tarif ohne Zeitzonen: Feld weglassen, wenn es vorher auch fehlte (kein Scheinänderung).
            c.dropWhenEmpty = function () { var raw = g('raw'); return !(raw && raw.userEnergyPricing && raw.userEnergyPricing.timeBands !== undefined); };
          });
          grid.parentNode.insertBefore(buildEditor(c), grid.nextSibling);
        }
      } else if (Array.isArray(u.timeBands) && u.timeBands.length) {
        var modeSel = section.querySelector('select[data-std-path="mode"]');
        var mg = modeSel && modeSel.closest('.config-row-grid');
        if (mg) {
          var n = el('p', 'zv-msg is-warn', 'Zeitzonen gibt es nur beim festen Bruttopreis. Die ' + u.timeBands.length + ' Zeitzone(n) des Standard-Tarifs werden beim Speichern entfernt.');
          n.dataset.zvFor = 'std';
          mg.parentNode.insertBefore(n, mg.nextSibling);
        }
      }
    }

    // Preiszeiträume
    section.querySelectorAll('button[data-remove-period]').forEach(function (btn, idx) {
      var id = btn.dataset.removePeriod;
      var key = 'p:' + idx + ':' + id;
      var periodById = function () { return periodAt(idx, id); };
      var holder = btn.closest('.sa-pad-tight') || btn;
      var block = holder.parentNode;
      if (!block || block.querySelector('[data-zv-for="' + cssEscape(key) + '"]')) return;
      var p = periodById(id);
      if (!p) return;
      if ((p.mode || 'fixed') !== 'fixed') {
        if (Array.isArray(p.timeBands) && p.timeBands.length) {
          var w = el('p', 'zv-msg is-warn', 'Zeitzonen gibt es nur beim festen Bruttopreis; die ' + p.timeBands.length + ' Zeitzone(n) dieses Zeitraums werden beim Speichern entfernt.');
          w.dataset.zvFor = key;
          block.insertBefore(w, holder);
        }
        return;
      }
      var c = ctxFor(key, function (c) {
        c.getBands = function () { var x = periodById(id); return x ? x.timeBands : undefined; };
        c.setBands = function (list) {
          var x = periodById(id);
          if (!x) return;
          if (list === undefined) delete x.timeBands; else x.timeBands = list;
        };
        c.basePrice = function () { var x = periodById(id); return x ? bandPrice(x.fixedGrossImportCtKwh === '' ? null : Number(x.fixedGrossImportCtKwh)) : null; };
        c.inherited = function () { var s = stdBands(); return s && s.length ? s : null; };
        c.module3 = function () { return m3Windows(mergedModule3(stdPricing(), periodById(id))); };
        c.range = function () { var x = periodById(id); return x ? { start: x.startDate, end: x.endDate } : null; };
        // Ohne Zeitzonen im Standard-Tarif heißt „keine“ dasselbe wie „Feld fehlt“.
        c.dropWhenEmpty = function () { var s = stdBands(); return !(s && s.length); };
      });
      block.insertBefore(buildEditor(c), holder);
    });
  }
  function cssEscape(s) { return window.CSS && CSS.escape ? CSS.escape(s) : String(s).replace(/["\\]/g, '\\$&'); }

  // ── Leitstand ───────────────────────────────────────────────────────────────────────────────────────────────────

  // Ortszeit der Anlage (status.timeZone, wie der Server rechnet), nicht die des Browsers.
  function zoned(ms, tz) {
    var parts = {};
    try {
      new Intl.DateTimeFormat('en-GB', { timeZone: tz || undefined, year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', weekday: 'short', hourCycle: 'h23' })
        .formatToParts(new Date(ms)).forEach(function (x) { parts[x.type] = x.value; });
    } catch (e) { return zoned(ms, null); }
    var wd = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'].indexOf(parts.weekday) + 1;
    return { date: parts.year + '-' + parts.month + '-' + parts.day, d: parts.day, m: parts.month, h: Number(parts.hour), mi: Number(parts.minute), wd: wd };
  }

  function fmtWhen(iso, nowMs, tz) {
    var t = new Date(iso).getTime();
    if (!Number.isFinite(t)) return null;
    var z = zoned(t, tz), now = zoned(nowMs, tz);
    var hm = pad2(z.h) + ':' + pad2(z.mi);
    if (z.date === now.date) return hm;
    var nd = now.date.split('-').map(Number);
    var tomorrow = new Date(Date.UTC(nd[0], nd[1] - 1, nd[2] + 1)).toISOString().slice(0, 10);
    if (z.date === tomorrow) return 'morgen ' + hm;
    return DAY_NAMES[z.wd - 1] + ' ' + z.d + '.' + z.m + '. ' + hm;
  }

  function leitRows() {
    var anchor = document.getElementById('priceEigenbezug');
    var row = anchor && anchor.closest('.rail-row');
    if (!row) return null;
    var zone = document.getElementById('zvZoneRow');
    if (!zone) {
      zone = el('div', 'rail-row'); zone.id = 'zvZoneRow'; zone.hidden = true;
      zone.appendChild(el('span', 'l', 'Zone jetzt'));
      var v = el('strong', 'v violet'); v.id = 'zvZone'; zone.appendChild(v);
      var next = el('div', 'rail-row'); next.id = 'zvNextRow'; next.hidden = true;
      var l = el('span', 'l'); l.appendChild(document.createTextNode('Nächster Wechsel · '));
      var nt = el('span'); nt.id = 'zvNextTime'; l.appendChild(nt);
      next.appendChild(l);
      var nv = el('strong', 'v'); nv.id = 'zvNext'; next.appendChild(nv);
      row.parentNode.insertBefore(zone, row.nextSibling);
      row.parentNode.insertBefore(next, zone.nextSibling);
    }
    return { zone: zone, next: document.getElementById('zvNextRow') };
  }

  function showZone(status) {
    var rows = leitRows();
    if (!rows) return;
    var cur = status && status.userEnergyPricing && status.userEnergyPricing.current;
    var tou = cur && cur.tariffKind === 'tou';
    var nowMs = Number(status && status.now) || Date.now();
    rows.zone.hidden = !tou;
    rows.next.hidden = true;
    if (!tou) return;
    var price = Number(cur.importPriceCtKwh);
    var label = cur.bandLabel;
    if (!label) {
      // Ohne Zone kann ein §14a-Modul-3-Fenster gelten (geht vor); sonst der feste Bruttopreis.
      var uep = status.userEnergyPricing;
      var zn = zoned(nowMs, status.timeZone), minute = zn.h * 60 + zn.mi;
      var wins = uep.usesParagraph14aModule3 && Array.isArray(uep.module3Windows) ? uep.module3Windows : [];
      var hit = wins.filter(function (w) { return typeof w.start === 'number' && typeof w.end === 'number' && m3Hits(w, minute); })[0];
      label = hit ? '§14a Modul 3' + (hit.label ? ' „' + hit.label + '“' : '') : 'keine Zone (Grundpreis)';
    }
    document.getElementById('zvZone').textContent = label + (Number.isFinite(price) ? ' · ' + fmtCt(price) + ' ct' : '');
    var when = cur.nextChangeAt ? fmtWhen(cur.nextChangeAt, nowMs, status.timeZone) : null;
    if (when) {
      rows.next.hidden = false;
      document.getElementById('zvNextTime').textContent = when;
      var np = Number(cur.nextPriceCtKwh);
      document.getElementById('zvNext').textContent = cur.nextPriceCtKwh != null && Number.isFinite(np) ? fmtCt(np) + ' ct' : '–';
    }
  }

  function startLeitstand() {
    if (typeof window.renderDashboardStatus !== 'function' || window.__dvhubZeitzonenLeit) return;
    window.__dvhubZeitzonenLeit = true;
    var orig = window.renderDashboardStatus;
    window.renderDashboardStatus = function (status) {
      var r = orig.apply(this, arguments);
      try { showZone(status); } catch (e) { /* Anzeige darf den Leitstand nie stören */ }
      return r;
    };
  }

  function start() {
    startLeitstand();
    if (!document.getElementById('addPricingPeriodBtn') && typeof window.serializePricingPeriods !== 'function') return;
    // Fester Bruttopreis und §14a-Fenster des Standard-Tarifs übernimmt settings.js ohne Neuaufbau: Leisten nachziehen
    // (der Handler von settings.js am Feld läuft vorher, der Entwurf ist dann schon aktuell).
    document.addEventListener('change', function (ev) {
      var t = ev.target, path = t && t.dataset ? t.dataset.stdPath : null;
      if (path && (path === 'fixedGrossImportCtKwh' || path.indexOf('module3Windows.') === 0)) later(function () { refreshAll(false); });
    });
    var pending = false;
    new MutationObserver(function () {
      if (pending) return;
      pending = true;
      requestAnimationFrame(function () { pending = false; mountSettings(); });
    }).observe(document.body, { childList: true, subtree: true });
    mountSettings();
  }
  if (typeof document === 'undefined') return;
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start); else start();
})();
