// eos-plan-summary.js — „Laut EOS-Plan“ unter dem Day-Ahead-Chart (Issue #27,
// Richtungswechsel 26.10.2026: statt eigener Schwellen und Menge zählt, was EOS
// wirklich plant).
//
// Für heute (nur Slots ab jetzt, der laufende zählt mit) und morgen je:
//   Einspeisung — geplante kWh, Stunden mit Einspeisung, höchste Leistung und der
//                 niedrigste Einspeisewert dieser Slots („niedrigster
//                 Einspeisewert X ct (Börse + Marktprämie)“);
//   Netzbezug   — geplante kWh, Stunden mit Bezug, höchste Leistung (Spitze) und
//                 der höchste Bezugspreis dieser Slots („höchster Bezugspreis Y ct“);
//   beides sind KEINE Schwellen (früher „EOS verkauft ab / kauft bis“, las sich
//   so — Christin 02.11.2026), sondern Werte der Slots, die EOS ohnehin plant.
//   Die Grundlage des Einspeisewerts liefert /api/eos/plan (priceBasis.feedIn);
//   Erklärung als title an den Zeilen und am Info-Zeichen (HELP);
//   mit Spitzenkappung (status.peakShaving, eigener Zweig) die Slots, in denen der
//   geplante Bezug über der Grenze liegt.
// Quelle sind die Zeilen aus /api/eos/plan (output.rows, Wh je Slot), die
// leitstand-charts.js für den EOS-Fahrplan ohnehin alle 30 s holt — kein eigener
// Abruf. Preise: feedInCtKwh / priceCtKwh aus dem Plan (das, womit EOS rechnet,
// beim Bezug der Endkundenpreis). Der Börsenpreis aus /api/status (epex.data) ist
// ein anderer Preis: er erscheint nur, wenn kein Slot einen Plan-Preis hat, und
// heißt dann „Börse …“ (Gegenprüfung 14e131b4).
// summarize()/view() sind reine Logik (test/eos-plan-summary.test.js), render()
// füllt den Block in index.html. Nur Anzeige, keine Steuerung.
(function () {
  'use strict';

  // Ab dieser mittleren Leistung zählt ein Slot als Einspeise- bzw. Bezugsslot
  // (Stunden, Preis). Dieselbe Schwelle, ab der DVhub einen EOS-Slot überhaupt als
  // Einspeisung/Bezug stellt (eos-adapter pullGridSetpoints, bandW = 300 W);
  // darunter liegen Rundungsreste der EOS-Lösung (0,003 Wh) und gemischte Slots.
  // Die kWh zählen alle Slots — das ist die Energie, die der Plan bewegt.
  const BAND_W = 300;
  const DEFAULT_TZ = 'Europe/Berlin';

  const num = (v) => (v === null || v === undefined || v === '' ? null : (Number.isFinite(Number(v)) ? Number(v) : null));
  const round = (n, d) => { const f = 10 ** d; return Math.round(n * f) / f; };

  function fmtParts(tz) {
    return {
      day: new Intl.DateTimeFormat('en-CA', { timeZone: tz, year: 'numeric', month: '2-digit', day: '2-digit' }),
      time: new Intl.DateTimeFormat('de-DE', { timeZone: tz, hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }),
    };
  }
  function nextDayKey(key) {
    const [y, m, d] = key.split('-').map(Number);
    return new Date(Date.UTC(y, m - 1, d + 1)).toISOString().slice(0, 10);
  }

  // Slot-Länge: output.slotMinutes; fehlt sie (Lösung mit einer Zeile), der
  // kleinste Abstand zweier Zeilen; sonst das 15-min-Raster von EOS/DVhub.
  function slotMinutesOf(output, ts) {
    const given = num(output && output.slotMinutes);
    if (given && given > 0) return given;
    let min = null;
    for (let i = 1; i < ts.length; i += 1) {
      const d = ts[i] - ts[i - 1];
      if (d > 0 && (min === null || d < min)) min = d;
    }
    return min ? Math.round(min / 60000) : 15;
  }

  // Börsenpreis für einen Slot: exakter Zeitstempel, sonst die volle Stunde
  // (Stundenpreise bei 15-min-Plan).
  function spotLookup(epex) {
    const map = new Map();
    for (const r of Array.isArray(epex) ? epex : []) {
      const ct = num(r && r.ct_kwh);
      const ts = Number(r && r.ts);
      if (ct !== null && Number.isFinite(ts)) map.set(ts, ct);
    }
    return (ts) => (map.has(ts) ? map.get(ts) : (map.get(ts - (ts % 3600000)) ?? null));
  }

  function side(rows, slotH, whKey, priceKey, spot, pickMin) {
    let wh = 0; let slots = 0; let peakW = 0; let peakAt = null; let ct = null; let spotCt = null;
    const better = (p, cur) => p !== null && (cur === null || (pickMin ? p < cur : p > cur));
    for (const r of rows) {
      const e = num(r[whKey]);
      if (e === null || e <= 0) continue;
      wh += e;
      const w = e / (slotH * (r.slotFraction || 1)); // angebrochener erster Slot (OHMRAKEL42)
      if (w > peakW) { peakW = w; peakAt = r.ts; }
      if (w < BAND_W) continue;
      slots += 1;
      const p = num(r[priceKey]);
      if (better(p, ct)) ct = p;
      const sp = spot(r.ts);
      if (better(sp, spotCt)) spotCt = sp;
    }
    const out = { kwh: round(wh / 1000, 3), hours: round(slots * slotH, 2), peakKw: round(peakW / 1000, 3), peakAt };
    out[pickMin ? 'minCt' : 'maxCt'] = ct;
    // Börsenpreis nur, wenn der Plan keinen eigenen Preis hat.
    out[pickMin ? 'minSpotCt' : 'maxSpotCt'] = ct === null ? spotCt : null;
    return out;
  }

  function peakOver(rows, slotH, limitW) {
    if (!(limitW > 0)) return null;
    let slots = 0; let maxW = 0;
    for (const r of rows) {
      const w = (num(r.gridConsumptionWh) || 0) / (slotH * (r.slotFraction || 1));
      if (w > limitW) { slots += 1; if (w > maxW) maxW = w; }
    }
    return { limitKw: round(limitW / 1000, 3), slots, hours: round(slots * slotH, 2), maxKw: round(maxW / 1000, 3) };
  }

  function daySummary(rows, slotMs, slotH, dayKeyOf, spot, peakLimitW) {
    if (!rows.length) return null;
    const last = rows[rows.length - 1];
    const until = last.ts + slotMs;
    // E-Auto-Frist (1.0.10): erster Slot dieses Tages mit geschätzten Preisen
    // (/api/eos/plan kennzeichnet ihn mit priceEstimated).
    const est = rows.find((r) => r.priceEstimated === true);
    return {
      from: rows[0].ts,
      until,
      estimatedFrom: est ? est.ts : null,
      // Der Plan reicht bis Tagesende, wenn der Slot nach dem letzten schon zum
      // nächsten Tag gehört (sommerzeitfest, ohne Mitternacht auszurechnen).
      complete: dayKeyOf(until) !== dayKeyOf(last.ts),
      export: side(rows, slotH, 'gridFeedinWh', 'feedInCtKwh', spot, true),
      import: side(rows, slotH, 'gridConsumptionWh', 'priceCtKwh', spot, false),
      peak: peakOver(rows, slotH, peakLimitW),
    };
  }

  /**
   * @param {object|null} planResponse  Antwort von /api/eos/plan (null = nicht abrufbar)
   * @param {{now:number, epex?:Array, peakLimitW?:number|null, timeZone?:string}} opts
   */
  function summarize(planResponse, { now, epex = null, peakLimitW = null, timeZone = DEFAULT_TZ } = {}) {
    const p = planResponse || null;
    const output = p && p.output;
    const raw = output && Array.isArray(output.rows) ? output.rows : [];
    const pb = (p && p.priceBasis) || {};
    const feedInBasis = FEED_IN_BASIS[pb.feedIn] ? { kind: pb.feedIn, fixedCt: num(pb.fixedCtKwh) } : null;
    // Steuerzeitraum bis zur Abfahrt in geschätzte Preise (/api/eos/plan control).
    const c = (p && p.control) || null;
    const evDeadline = c && c.reason === 'ev_deadline' && Number.isFinite(Date.parse(c.estimatedFrom))
      ? { estimatedFrom: Date.parse(c.estimatedFrom), at: Date.parse(c.deadline && c.deadline.at), covered: c.deadlineCovered !== false }
      : null;
    // Steuerzeitraum bis in die Preisprognose (1.0.11): Vorschau über mehrere Tage.
    const forecastPlan = c && c.reason === 'price_forecast' && Number.isFinite(Date.parse(c.estimatedFrom))
      ? { estimatedFrom: Date.parse(c.estimatedFrom) }
      : null;
    // M17: Terminal-Wert aus der EOS-Lösung (output.terminalValue, von
    // services/optimizer/terminal-value.js). Gilt für den ganzen Plan, nicht je
    // Tag. null, wenn EOS keinen Wert liefert.
    const terminal = output && output.terminalValue && output.terminalValue.available ? output.terminalValue : null;
    const base = { available: false, reason: (p && p.reason) || null, stale: !!(p && p.plan && p.plan.current === false), timeZone, feedInBasis, evDeadline, forecastPlan, terminal };
    const rows = raw
      .map((r) => ({ ...r, ts: Date.parse(r && r.ts_utc) }))
      .filter((r) => Number.isFinite(r.ts))
      .sort((a, b) => a.ts - b.ts);
    if (!p || p.available === false || !rows.length) return { ...base, today: null, tomorrow: null };
    if (base.evDeadline) base.evDeadline.planEnd = rows[rows.length - 1].ts + slotMinutesOf(output, rows.map((r) => r.ts)) * 60000;

    const slotMin = slotMinutesOf(output, rows.map((r) => r.ts));
    const slotMs = slotMin * 60000;
    const slotH = slotMin / 60;
    const f = fmtParts(timeZone);
    const dayKeyOf = (ms) => f.day.format(new Date(ms));
    const today = dayKeyOf(now);
    const tomorrow = nextDayKey(today);
    const spot = spotLookup(epex);
    const ahead = rows.filter((r) => r.ts + slotMs > now); // vergangene Slots zählen nicht
    const of = (key) => ahead.filter((r) => dayKeyOf(r.ts) === key);
    return {
      ...base,
      available: true,
      slotMinutes: slotMin,
      today: daySummary(of(today), slotMs, slotH, dayKeyOf, spot, peakLimitW) || { empty: true },
      tomorrow: daySummary(of(tomorrow), slotMs, slotH, dayKeyOf, spot, peakLimitW),
    };
  }

  const de = (n, d) => String(round(n, d)).replace('.', ',');

  // „keine“ nur, wenn auch die Energie (auf 0,1 kWh) null ist — sonst zeigt die
  // Zeile die Energie, bei Slots unter 300 W ohne Stunden (Gegenprüfung 14e131b4).
  const none = (x) => round(x.kwh, 1) === 0;
  const inHours = (x) => (x.hours ? ` in ${de(x.hours, 2)} h` : '');
  // Womit EOS die eingespeiste kWh bewertet (eos-forecast-bridge.js
  // eosFeedInBasis): Börse + Marktprämie, Börse oder feste Vergütung.
  const FEED_IN_BASIS = {
    spot_premium: 'Börse + Marktprämie',
    spot: 'Börse',
    fixed: 'feste Vergütung',
  };
  const HELP = 'Was EOS für die geplanten Slots ansetzt — keine Schwellen. '
    + 'Einspeisung: der niedrigste Einspeisewert unter den Slots, in denen EOS einspeist '
    + '(je nach Einstellung Börse + Marktprämie, Börse oder feste Vergütung). '
    + 'Netzbezug: der höchste Bezugspreis (Endkundenpreis) unter den Slots, in denen EOS aus dem Netz bezieht.';
  // Grundlage genau des gezeigten Werts: Bei fester Vergütung bekommt ein Slot
  // mit negativem Börsenpreis 0 ct, bei Börse + Marktprämie gibt es die Prämie
  // nur auf nicht-negative Preise (eos-forecast-bridge.js, §51) — der
  // niedrigste Wert ist oft genau so ein Slot (Gegenprüfung 63b36983).
  function basisText(basis, ct) {
    if (!basis || ct === null || ct === undefined) return '';
    if (basis.kind === 'fixed' && basis.fixedCt !== null && Math.abs(ct - basis.fixedCt) > 0.005) {
      // 0 ct = Slot mit negativem Börsenpreis; ein anderer Wert (z. B. Plan
      // noch mit altem Satz) bekommt keinen Zusatz statt eines falschen.
      return Math.abs(ct) < 0.005 ? 'negativer Börsenpreis' : '';
    }
    if (basis.kind === 'spot_premium' && ct < 0) return 'Börse, negativ: ohne Marktprämie';
    return FEED_IN_BASIS[basis.kind];
  }
  function priceText(planCt, spotCt, planWord, spotWord, basis) {
    if (planCt !== null && planCt !== undefined) return ` · ${planWord} ${de(planCt, 1)} ct${basis ? ` (${basis})` : ''}`;
    if (spotCt !== null && spotCt !== undefined) return ` · ${spotWord} ${de(spotCt, 1)} ct`;
    return '';
  }
  function exportLine(e, basis) {
    if (none(e)) return 'Einspeisung: keine geplant';
    const ct = priceText(e.minCt, e.minSpotCt, 'niedrigster Einspeisewert', 'niedrigster Börsenpreis', basisText(basis, e.minCt));
    return `Einspeisung ${de(e.kwh, 1)} kWh${inHours(e)} · bis ${de(e.peakKw, 1)} kW${ct}`;
  }
  function importLine(i, time) {
    if (none(i)) return 'Netzbezug: keiner geplant';
    const ct = priceText(i.maxCt, i.maxSpotCt, 'höchster Bezugspreis', 'höchster Börsenpreis');
    return `Netzbezug ${de(i.kwh, 1)} kWh${inHours(i)} · Spitze ${de(i.peakKw, 1)} kW um ${time(i.peakAt)}${ct}`;
  }
  function exportTitle(e, basis) {
    if (none(e)) return '';
    if (e.minCt === null || e.minCt === undefined) {
      return e.minSpotCt === null || e.minSpotCt === undefined ? ''
        : 'Der Plan enthält keinen Einspeisewert; gezeigt ist der niedrigste Börsenpreis der geplanten Einspeise-Slots — keine Schwelle.';
    }
    const b = basisText(basis, e.minCt);
    return 'Der niedrigste Einspeisewert unter den Slots, in denen EOS Einspeisung plant'
      + (b ? ` (${b})` : '')
      + ' — keine Schwelle: EOS speist nicht „ab diesem Preis“ ein, der Wert ergibt sich aus dem Plan.';
  }
  function importTitle(i) {
    if (none(i)) return '';
    if (i.maxCt === null || i.maxCt === undefined) {
      return i.maxSpotCt === null || i.maxSpotCt === undefined ? ''
        : 'Der Plan enthält keinen Bezugspreis; gezeigt ist der höchste Börsenpreis der geplanten Bezugs-Slots — keine Schwelle.';
    }
    return 'Der höchste Bezugspreis (Endkundenpreis, mit dem EOS rechnet) unter den Slots, in denen EOS Netzbezug plant'
      + ' — keine Schwelle: EOS kauft nicht „bis zu diesem Preis“, der Wert ergibt sich aus dem Plan.';
  }
  function peakLine(pk) {
    if (!pk) return null;
    const head = `Spitzenkappung ${de(pk.limitKw, 1)} kW`;
    if (!pk.slots) return `${head}: Plan bleibt darunter`;
    return `${head}: ${pk.slots} ${pk.slots === 1 ? 'Slot' : 'Slots'} darüber (${de(pk.hours, 2)} h, bis ${de(pk.maxKw, 1)} kW)`;
  }

  // M17: „EOS bewertet die Akkuladung am Planende mit X ct/kWh". Der Wert kommt
  // aus EOS' eigenem Terminal-Wert (terminal-value.js) — keine Schwelle, keine
  // DVhub-Preisannahme. Liegt der Einspeisewert darunter, lohnt Entladen nicht:
  // der Akku bleibt geladen, und bei festem Bezugspreis kostet Halten nichts.
  const TERMINAL_HELP = 'Womit EOS die am Ende des Plans noch im Akku gespeicherte Energie bewertet — '
    + 'aus der EOS-Lösung, keine Schwelle. Liegt der Einspeisewert darunter, lohnt sich Entladen nicht, '
    + 'also bleibt der Akku geladen. Bei festem Bezugspreis ist eine gespeicherte kWh heute so viel wert '
    + 'wie morgen: Halten kostet dann ohne PV-Überschuss nichts. So erklärt sich, dass EOS den Akku hält, '
    + 'statt ihn zu entladen.';
  function terminalLine(t) {
    if (!t || t.ctPerKwh === null || t.ctPerKwh === undefined) return null;
    const ct = `${de(t.ctPerKwh, 1)} ct/kWh`;
    // Plant EOS den Akku am Planende (nahezu) leer, ist „Akku halten" nicht das
    // Thema — dann ehrlich den Wert der (letzten) kWh nennen, ohne Halte-Aussage.
    if (t.heldCharge === false) {
      return `EOS bewertet eine am Planende gespeicherte kWh mit ${ct} (Akku am Planende ~leer)`;
    }
    return `EOS bewertet die Akkuladung am Planende mit ${ct}`;
  }

  const REASON_TEXT = { eos_off: 'EOS ist aus', eos_not_answering: 'EOS antwortet nicht' };
  const ESTIMATED_HELP = 'Die festen Börsenpreise enden hier. Bis zur Abfahrt des E-Autos rechnet EOS mit der Preisprognose von dvhub.online, '
    + 'damit das Auto nicht schon vor Mitternacht teuer geladen wird. Sobald die festen Preise da sind (gegen 13 Uhr), '
    + 'rechnet EOS neu. Aus Slots mit Prognosepreisen setzt DVhub keine Akku-Regeln um.';
  const FORECAST_HELP = 'Die festen Börsenpreise enden hier. Dahinter plant EOS mit der Preisprognose von dvhub.online — eine Vorschau. '
    + 'Umgesetzt wird nur, was auf festen Preisen liegt; alle 15 Minuten rechnet EOS neu.';

  function view(s) {
    if (!s || !s.available) {
      const why = s && REASON_TEXT[s.reason];
      return { note: why ? `Kein EOS-Plan (${why})` : 'Kein EOS-Plan', terminal: null, terminalTitle: '', today: null, tomorrow: null };
    }
    const time = (ms) => fmtParts(s.timeZone || DEFAULT_TZ).time.format(new Date(ms));
    const day = (d, label, missing) => {
      if (!d || d.empty) return { head: missing, headTitle: '', export: null, import: null, peak: null, exportTitle: '', importTitle: '' };
      let est = '';
      if (d.estimatedFrom !== null && d.estimatedFrom !== undefined) {
        est = d.estimatedFrom <= d.from ? ' · Preisprognose' : ` · ab ${time(d.estimatedFrom)} Preisprognose`;
      }
      return {
        head: `${label}${d.complete ? '' : ` bis ${time(d.until)}`}${est}`,
        headTitle: est ? (s.forecastPlan ? FORECAST_HELP : ESTIMATED_HELP) : '',
        export: exportLine(d.export, s.feedInBasis),
        import: importLine(d.import, time),
        peak: peakLine(d.peak),
        exportTitle: exportTitle(d.export, s.feedInBasis),
        importTitle: importTitle(d.import),
      };
    };
    const notes = [];
    if (s.stale) notes.push('EOS rechnet neu');
    if (s.evDeadline) {
      const at = Number.isFinite(s.evDeadline.at) ? ` (${time(s.evDeadline.at)})` : '';
      // Prognosehorizont reicht nicht bis zur Abfahrt (deadlineCovered false):
      // das tatsächliche Ende nennen (Codex-Gegenprüfung 3a14d90c).
      const reach = s.evDeadline.covered || !Number.isFinite(s.evDeadline.planEnd)
        ? `Plan reicht bis zur Abfahrt des E-Autos${at}`
        : `Plan reicht Richtung Abfahrt des E-Autos${at}, aber nur bis ${time(s.evDeadline.planEnd)}`;
      notes.push(`${reach} — ab ${time(s.evDeadline.estimatedFrom)} mit Preisprognose`);
    } else if (s.forecastPlan) {
      notes.push(`Plan reicht bis in die Preisprognose (ab ${time(s.forecastPlan.estimatedFrom)}) — Vorschau, umgesetzt wird nur mit festen Preisen`);
    }
    const terminal = terminalLine(s.terminal);
    return {
      note: notes.join(' · '),
      noteTitle: s.evDeadline ? ESTIMATED_HELP : (s.forecastPlan ? FORECAST_HELP : ''),
      terminal,
      terminalTitle: terminal ? TERMINAL_HELP : '',
      today: day(s.today, 'Heute ab jetzt', 'Heute: kein Plan mehr ab jetzt'),
      tomorrow: day(s.tomorrow, 'Morgen', 'Morgen: noch nicht im Plan'),
    };
  }

  // Spitzenkappung (feat/peak-shaving): status.peakShaving = { enabled, limitW, … }
  // oder null/fehlend. Nur eine eingeschaltete Grenze > 0 zählt.
  function peakLimitOf(status) {
    const ps = status && status.peakShaving;
    if (!ps || ps.enabled !== true) return null;
    const w = num(ps.limitW);
    return w !== null && w > 0 ? w : null;
  }

  // --- DOM -------------------------------------------------------------------
  let lastPlan; // undefined = noch nie geholt, null = nicht abrufbar
  let lastStatus = null;

  function render({ plan, status } = {}, doc) {
    const d = doc || (typeof document !== 'undefined' ? document : null);
    if (!d || !d.getElementById('eosPlanSummary')) return;
    if (plan !== undefined) lastPlan = plan;
    if (status) lastStatus = status;
    const set = (id, text) => {
      const el = d.getElementById(id);
      if (!el) return;
      el.textContent = text || '';
      el.hidden = !text;
    };
    const setTitle = (id, text) => {
      const el = d.getElementById(id);
      if (el) el.title = text || '';
    };
    setTitle('eosPlanSummaryInfo', HELP);
    // title erreicht Touch und Tastatur nicht (Gegenprüfung 63b36983): das
    // Info-Zeichen (ein Knopf) klappt den Erklärtext sichtbar auf und zu.
    const info = d.getElementById('eosPlanSummaryInfo');
    const help = d.getElementById('eosPlanSummaryHelp');
    if (help) help.textContent = HELP;
    if (info && help && typeof info.addEventListener === 'function' && !(info.dataset && info.dataset.bound)) {
      if (info.dataset) info.dataset.bound = '1';
      info.addEventListener('click', () => {
        help.hidden = !help.hidden;
        if (typeof info.setAttribute === 'function') info.setAttribute('aria-expanded', help.hidden ? 'false' : 'true');
      });
    }
    if (lastPlan === undefined) { set('eosPlanSummaryNote', 'EOS-Plan wird geladen …'); return; }
    const st = lastStatus || {};
    const v = view(summarize(lastPlan, {
      now: Number(st.now) || Date.now(),
      epex: st.epex && st.epex.data,
      peakLimitW: peakLimitOf(st),
      // Eingestellte Zeitzone (schedule.timezone) kommt als status.timeZone.
      timeZone: st.timeZone || DEFAULT_TZ,
    }));
    set('eosPlanSummaryNote', v.note);
    setTitle('eosPlanSummaryNote', v.noteTitle);
    // M17: Terminal-Wert-Zeile (ct/kWh, mit der EOS die Rest-Ladung bewertet).
    set('eosPlanSummaryTerminal', v.terminal);
    setTitle('eosPlanSummaryTerminal', v.terminalTitle);
    for (const [key, prefix] of [['today', 'eosPlanSummaryToday'], ['tomorrow', 'eosPlanSummaryTomorrow']]) {
      const dv = v[key] || {};
      const box = d.getElementById(prefix);
      if (box) box.hidden = !v[key];
      set(`${prefix}Head`, dv.head);
      setTitle(`${prefix}Head`, dv.headTitle);
      set(`${prefix}Export`, dv.export);
      set(`${prefix}Import`, dv.import);
      setTitle(`${prefix}Export`, dv.exportTitle);
      setTitle(`${prefix}Import`, dv.importTitle);
      set(`${prefix}Peak`, dv.peak);
    }
  }

  window.DVhubEosPlanSummary = { summarize, view, peakLimitOf, render, BAND_W, HELP };
})();
