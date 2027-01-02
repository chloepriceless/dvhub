(function () {
  'use strict';

  // ---------------------------------------------------------------------------
  // Constants
  // ---------------------------------------------------------------------------
  // Plan 09.1-04: chart palette is now sourced from Aurora CSS tokens via the
  // window.DVhubCommon.aurChartColor / aurChartColorAlpha helpers (exported
  // from common.js). The legacy CHART_COLORS const-object was resolved once
  // at module load, which meant theme switches (dark ⇄ light) could not
  // repaint charts because Chart.js had already cached the hex strings.
  // getChartColors() runs at chart-construction time and reads live CSS
  // variables, so the existing apply()/refresh() pipeline carries theme
  // switches through to the chart datasets without any extra plumbing.
  function _aur(name, fallback) {
    var c = window.DVhubCommon;
    return (c && c.aurChartColor) ? c.aurChartColor(name, fallback) : fallback;
  }
  function _aurA(name, alpha, fallback) {
    var c = window.DVhubCommon;
    return (c && c.aurChartColorAlpha) ? c.aurChartColorAlpha(name, alpha, fallback) : fallback;
  }

  const REFRESH_MS = 30000;

  // CHART_DEFAULTS is now a getter — colors must be resolved per chart-build
  // so theme switches re-paint via the existing apply()/refresh() pipeline.
  function getChartDefaults() {
    return {
      responsive: true,
      maintainAspectRatio: false,
      interaction: {
        mode: 'index',
        intersect: false
      },
      hover: {
        mode: 'index',
        intersect: false
      },
      plugins: {
        legend: { display: false },
        tooltip: {
          backgroundColor: _aurA('--bg-elev', 0.95, 'rgba(11, 15, 26, 0.95)'),
          titleColor: _aur('--text', '#e8eaf0'),
          bodyColor: _aur('--text-2', '#c8cdd8'),
          borderColor: _aurA('--glass-brd', 0.3, 'rgba(99, 102, 241, 0.3)'),
          borderWidth: 1,
          padding: 8,
          cornerRadius: 6,
          titleFont: { family: 'Inter', size: 11 },
          bodyFont: { family: 'JetBrains Mono', size: 10 }
        },
        zoom: {
          pan: {
            enabled: true,
            mode: 'x'
          },
          zoom: {
            wheel: { enabled: true, modifierKey: 'ctrl' },
            pinch: { enabled: true },
            mode: 'x',
            onZoomComplete: function (ctx) {
              // Show reset hint on first zoom
              var card = ctx.chart.canvas.closest('.chart-span-card, .metric-card');
              if (card && !card.querySelector('.zoom-reset-hint')) {
                var hint = document.createElement('div');
                hint.className = 'zoom-reset-hint';
                hint.textContent = 'Ctrl+Scroll = Zoom, Doppelklick = Reset';
                // CSP-safe: individual property setters (cssText is blocked
                // by style-src without 'unsafe-inline').
                hint.style.position = 'absolute';
                hint.style.top = '4px';
                hint.style.right = '8px';
                hint.style.fontSize = '9px';
                hint.style.color = _aur('--chart-axis', '#5a6a8a');
                hint.style.opacity = '0.7';
                hint.style.pointerEvents = 'none';
                card.style.position = 'relative';
                card.appendChild(hint);
                setTimeout(function () { hint.remove(); }, 3000);
              }
            }
          }
        }
      },
      scales: {
        x: {
          grid: { color: _aur('--chart-grid', 'rgba(90, 106, 138, 0.15)') },
          ticks: { color: _aur('--chart-axis', '#5a6a8a'), font: { family: 'JetBrains Mono', size: 9 } }
        },
        y: {
          grid: { color: _aur('--chart-grid', 'rgba(90, 106, 138, 0.15)') },
          ticks: { color: _aur('--chart-axis', '#5a6a8a'), font: { family: 'JetBrains Mono', size: 9 } }
        }
      }
    };
  }

  // ---------------------------------------------------------------------------
  // Zoom reset: double-click on canvas resets zoom/pan to original view
  // ---------------------------------------------------------------------------
  function enableZoomReset(chart) {
    if (!chart || !chart.canvas) return;
    if (chart.canvas._zoomResetBound) return; // don't double-bind
    chart.canvas.addEventListener('dblclick', function () { chart.resetZoom(); });
    chart.canvas._zoomResetBound = true;
  }

  // ---------------------------------------------------------------------------
  // Chart instances (module scope — reuse on refresh, never recreate)
  // ---------------------------------------------------------------------------

  // ---------------------------------------------------------------------------
  // Data fetching helpers
  // ---------------------------------------------------------------------------
  function apiFetch(path, opts) {
    var common = window.DVhubCommon;
    if (common && typeof common.apiFetch === 'function') return common.apiFetch(path, opts);
    return fetch(path, opts);
  }
  async function fetchForecastData() {
    try {
      const res = await apiFetch('/api/forecast');
      if (!res.ok) return null;
      const data = await res.json();
      return data.ok ? data : null;
    } catch {
      return null;
    }
  }

  async function fetchOptimizerData() {
    // The Gantt chart used to read optimizer.lastSchedule, but that path is
    // empty when the optimizer is disabled (the typical case for SMA-only
    // setups) and even when active the slot shape ({ts, endTs, powerW})
    // doesn't match what the renderer expects (rule.start/end/source). Pull
    // the live schedule rules directly — they cover all sources (manual,
    // small-market-automation, forecast_optimizer) and have the right shape.
    try {
      const res = await apiFetch('/api/schedule');
      if (!res.ok) return null;
      const body = await res.json();
      const rules = Array.isArray(body?.rules) ? body.rules : [];
      // Adapt to the shape the gantt renderer expects: surface a numeric
      // start/end via slotTs / slotEndTs when present (SMA rules carry them).
      // For manual rules only HH:MM is available — those are skipped because
      // they recur daily and a Gantt timeline expects absolute timestamps.
      const ganttRules = rules
        .filter((r) => Number.isFinite(Number(r?.slotTs)) && Number.isFinite(Number(r?.slotEndTs)))
        .map((r) => ({
          ...r,
          start: new Date(Number(r.slotTs)).toISOString(),
          end: new Date(Number(r.slotEndTs)).toISOString()
        }));
      return { lastSchedule: ganttRules };
    } catch {
      return null;
    }
  }

  async function fetchStatusData() {
    try {
      const res = await apiFetch('/api/status');
      if (!res.ok) return null;
      return await res.json();
    } catch {
      return null;
    }
  }

  // PV-Forecast standalone chart removed (Aurora 09.1-04 follow-up): PV and
  // Last forecast are now shown together in the Forecast-Vergleich chart
  // further below. The previous standalone canvas was never wired into
  // refreshAllCharts and rendered a perpetual loading skeleton.

  // ---------------------------------------------------------------------------
  // 2. Gantt Timeline (D-06 type 2) — horizontal bar chart
  // ---------------------------------------------------------------------------
  // Gantt timeline removed (Aurora 09.1-04 follow-up): the Optimizer Schedule
  // table already shows the schedule chronologically and more legibly than the
  // 3-row gantt visualisation could.

  // ---------------------------------------------------------------------------
  // 3. EPEX Overlay Toggle (D-06 type 3) — reuse existing price chart
  // ---------------------------------------------------------------------------
  function initOverlayToggle() {
    var toggle = document.getElementById('overlay-toggle');
    if (!toggle) return;

    function isForecastLabel(label) {
      if (!label) return false;
      var l = label.toLowerCase();
      return (
        l.indexOf('solar') !== -1 ||
        l.indexOf('forecast') !== -1 ||
        l.indexOf('prognose') !== -1 ||
        l.indexOf('pv') !== -1 ||
        l.indexOf('consumption') !== -1 ||
        l.indexOf('load') !== -1 ||
        l.indexOf('last') !== -1
      );
    }

    toggle.addEventListener('change', function () {
      var hidden = !toggle.checked;

      // 1) EPEX/Börsenchart overlay (pricing chart — D-06 type 3 original target)
      var priceChart = Chart.getChart('priceChartCanvas');
      if (priceChart) {
        priceChart.data.datasets.forEach(function (ds) {
          if (isForecastLabel(ds.label)) ds.hidden = hidden;
        });
        priceChart.update('none');
      }

      // 2) PV-Prognose-vs-Ist chart — toggle between PV-only and PV+Load view
      //    This is the chart the checkbox physically sits next to; users expect
      //    clicking it to affect THIS chart in addition to the EPEX overlay.
      var pvChart = Chart.getChart('pv-forecast-chart');
      if (pvChart) {
        pvChart.data.datasets.forEach(function (ds) {
          if (ds.label && ds.label.toLowerCase().indexOf('last') !== -1) {
            // Toggle flag is "Overlay: PV / Last" — when ON, show Last overlay
            ds.hidden = hidden;
          }
        });
        pvChart.update('none');
      }
    });

    // Initial sync: default checkbox state is unchecked → hide "Last" dataset
    // on pv-forecast-chart so it starts as PV-only (matches the kicker label
    // "PV-PROGNOSE VS. IST" — load is an opt-in overlay).
    setTimeout(function () {
      var pvChart = Chart.getChart('pv-forecast-chart');
      if (!pvChart) return;
      pvChart.data.datasets.forEach(function (ds) {
        if (ds.label && ds.label.toLowerCase().indexOf('last') !== -1) {
          ds.hidden = !toggle.checked;
        }
      });
      pvChart.update('none');
    }, 500);
  }

  // ---------------------------------------------------------------------------
  // 4. Savings Card — REMOVED (operator request 2026-06-12): the card duplicated
  //    the "Kosten heute" rail card which renders the same /api/costs data.
  // ---------------------------------------------------------------------------

  // ---------------------------------------------------------------------------
  // 5. Badge updates (moved from Plan 07 to avoid modifying this file twice)
  // ---------------------------------------------------------------------------
  function setBadgeState(id, active) {
    var badge = document.getElementById(id);
    if (!badge) return;
    if (active) {
      badge.removeAttribute('hidden');
      var dot = badge.querySelector('.dot');
      if (dot) {
        dot.classList.remove('dot-danger');
        dot.classList.add('dot-ok');
      }
    } else {
      badge.setAttribute('hidden', '');
    }
  }

  async function updateBadges() {
    try {
      var res = await apiFetch('/api/integrations/status');
      if (!res.ok) return;
      var data = await res.json();
      setBadgeState('badge-mqtt', data.mqtt?.connected);
      setBadgeState('badge-tesla', data.tesla?.enabled && data.tesla?.state);
      setBadgeState('badge-ha', data.homeAssistant?.haDiscovery);
      setBadgeState('badge-loxone', data.loxone?.configured);
    } catch {
      // /api/integrations/status not yet available — badges stay hidden
    }
  }

  // ---------------------------------------------------------------------------
  // 6. Forecast Comparison Chart (D-21, D-22, D-23) — 6 overlaid forecast lines
  // ---------------------------------------------------------------------------
  var forecastCompChart = null;

  // Forecast-Vergleich: only show what /api/forecast actually exposes today.
  // Individual source curves (pvlib/solcast/vrm) aren't broken out by the API —
  // they're merged internally in pv-forecast.js before the response.
  // To re-add them, extend buildForecastResponse() to expose per-source slot arrays.
  // Plan 09.1-04: colours resolved per-build via Aurora tokens, not stored in the
  // const. Each call re-reads tokens so theme switches repaint the legend + lines.
  // PV-Forecast provider overlay lines (operator request 2026-06-21): the
  // Forecast-Vergleich chart historically showed only Ist / Prognose-historisch /
  // Basis-Prognose because /api/forecast merges the per-source curves before the
  // response. We now overlay each provider as its own thin line, fed from
  // /api/forecast/inspector/pv-providers (see renderForecastProviders), resampled
  // onto the SAME 15-min grid as the base datasets so peaks line up on the X axis.
  var FORECAST_PROVIDER_SERIES = [
    { key: 'solcast',        label: 'Solcast',        color: '#ff9f1c' },
    { key: 'pvlib',          label: 'pvlib',          color: '#ff6b9d' },
    { key: 'vrm',            label: 'VRM',            color: '#1dd1a1' },
    { key: 'forecast_solar', label: 'Forecast.Solar', color: '#feca57' },
    { key: 'open_meteo',     label: 'Open-Meteo',     color: '#c8d6e5' },
    { key: 'pvnode',         label: 'pvnode',         color: '#54a0ff' }
  ];
  // Zeitfenster des Forecast-Vergleichs (Issue #54): 12 h zurück, voraus nach
  // Wahl (je Browser gemerkt). Achse, Raster, Anbieter-Abfrage und Untertitel
  // lesen alle von hier.
  var FORECAST_PAST_H = 12;
  var FORECAST_DEFAULT_H = 24;
  // Höchstens 7 Tage voraus: mehr nimmt /api/forecast/inspector/pv-providers
  // nicht an, und ein verirrter Zeitstempel baut so kein riesiges Raster.
  var FORECAST_MAX_H = 168;
  var FORECAST_HORIZONS = ['24', '48', '72', '120', 'all'];
  var FORECAST_HORIZON_KEY = 'dvhub.leitstand.forecastHorizon';
  function readForecastHorizon() {
    try {
      var stored = window.localStorage.getItem(FORECAST_HORIZON_KEY);
      return FORECAST_HORIZONS.indexOf(stored) >= 0 ? stored : String(FORECAST_DEFAULT_H);
    } catch { return String(FORECAST_DEFAULT_H); }
  }
  function writeForecastHorizon(value) {
    try { window.localStorage.setItem(FORECAST_HORIZON_KEY, value); } catch { /* ignore */ }
  }
  var forecastHorizon = readForecastHorizon();
  var lastForecastData = null;
  var lastProviderSlots = {};

  // Ende der längsten vorhandenen Reihe (für „alles“).
  function forecastDataEndMs() {
    var end = 0;
    function take(list, field) {
      (list || []).forEach(function (s) {
        var t = Date.parse(s && s[field]);
        if (t > end) end = t;
      });
    }
    var d = lastForecastData;
    take(d && d.pv && d.pv.slots, 'start');
    take(d && d.rawPv && d.rawPv.slots, 'start');
    take(d && d.load && d.load.slots, 'start');
    Object.keys(lastProviderSlots).forEach(function (k) { take(lastProviderSlots[k], 'ts_utc'); });
    return end;
  }
  // Ende des letzten Slots einer Reihe; ohne eigenes Ende gilt der Abstand zum
  // vorigen Slot (höchstens 1 h). 0 = keine Daten.
  function forecastSeriesEndMs(list, field) {
    var starts = [], end = 0;
    (list || []).forEach(function (s) {
      var t = Date.parse(s && s[field]);
      if (!(t > 0)) return;
      starts.push(t);
      if (t === Math.max.apply(null, starts)) end = Date.parse(s.end) || 0;
    });
    if (!starts.length || end) return end;
    starts.sort(function (a, b) { return a - b; });
    var last = starts[starts.length - 1];
    var step = last - starts[starts.length - 2] || 15 * 60000;
    return last + Math.min(step, 3600000);
  }
  // Satz unter dem Diagramm, wenn eine Prognose vor dem gewählten Zeitraum endet.
  function forecastReachText(windowEnd) {
    var d = lastForecastData || {};
    var pv = Math.max.apply(null, [
      forecastSeriesEndMs(d.pv && d.pv.slots, 'start'),
      forecastSeriesEndMs(d.rawPv && d.rawPv.slots, 'start')
    ].concat(Object.keys(lastProviderSlots).map(function (k) { return forecastSeriesEndMs(lastProviderSlots[k], 'ts_utc'); })));
    var load = forecastSeriesEndMs(d.load && d.load.slots, 'start');
    // Nur nennen, was vorher endet: Die Anbieterabfrage reicht höchstens bis zum gewählten Zeitraum, ein Ende dahinter ist unbekannt.
    // Eine Stunde Spielraum: Die Slots enden zur vollen Viertelstunde, der Zeitraum minutengenau.
    var limit = windowEnd - 3600000, pvShort = pv && pv <= limit, loadShort = load && load <= limit;
    if (!pvShort && !loadShort) return '';
    function at(ms) { return berlinDayLabel(ms) + ', ' + BERLIN_CLOCK.format(new Date(ms)) + ' Uhr'; }
    if (pvShort && loadShort && pv === load) return 'Die Prognose reicht zurzeit bis ' + at(pv) + '.';
    if (!loadShort) return 'Die PV-Prognose reicht zurzeit bis ' + at(pv) + '.';
    if (!pvShort) return 'Die Verbrauchsprognose reicht zurzeit bis ' + at(load) + '.';
    return 'Die PV-Prognose reicht zurzeit bis ' + at(pv) + ', die Verbrauchsprognose bis ' + at(load) + '.';
  }
  function forecastWindow(nowMs) {
    var H = 3600000;
    var end = nowMs + (Number(forecastHorizon) || FORECAST_DEFAULT_H) * H;
    if (forecastHorizon === 'all') {
      var dataEnd = forecastDataEndMs();
      if (dataEnd > nowMs) end = Math.min(dataEnd, nowMs + FORECAST_MAX_H * H);
    }
    return { min: nowMs - FORECAST_PAST_H * H, max: end };
  }
  function forecastChartGridTs(win) {
    var SLOT = 15 * 60 * 1000;
    var ts = [];
    for (var t = Math.floor(win.min / SLOT) * SLOT; t <= Math.ceil(win.max / SLOT) * SLOT; t += SLOT) ts.push(t);
    return ts;
  }
  // Abfragefenster der Anbieterkurven: ab der vollen Stunde, weil der Inspektor
  // Stundenzeilen erst nach der Abfrage auf Viertelstunden füllt.
  function forecastProviderQuery(nowMs) {
    var H = 3600000;
    var from = Math.floor(nowMs / H) * H;
    var hours = forecastHorizon === 'all' ? FORECAST_MAX_H : Number(forecastHorizon) || FORECAST_DEFAULT_H;
    return { from: from, to: Math.min(nowMs + hours * H, from + FORECAST_MAX_H * H) };
  }

  // Achse in Berliner Zeit. Schrittweite nach Spanne und Breite, damit die
  // Beschriftung auch am Handy lesbar bleibt.
  var BERLIN_CLOCK = new Intl.DateTimeFormat('de-DE', { timeZone: 'Europe/Berlin', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
  var BERLIN_WEEKDAY = new Intl.DateTimeFormat('de-DE', { timeZone: 'Europe/Berlin', weekday: 'short' });
  var BERLIN_DATE = new Intl.DateTimeFormat('de-DE', { timeZone: 'Europe/Berlin', day: '2-digit', month: '2-digit' });
  var BERLIN_DAY_KEY = new Intl.DateTimeFormat('en-CA', { timeZone: 'Europe/Berlin', year: 'numeric', month: '2-digit', day: '2-digit' });
  function berlinDayLabel(ms) {
    return BERLIN_WEEKDAY.format(new Date(ms)).replace('.', '') + ' ' + BERLIN_DATE.format(new Date(ms));
  }
  function forecastTicks(min, max, width) {
    var H = 3600000;
    var fit = Math.max(3, Math.floor((width || 600) / 56));
    var steps = [1, 3, 6, 12, 24, 48, 96]; // 1 h nur hineingezoomt
    var step = steps[steps.length - 1];
    for (var i = 0; i < steps.length; i += 1) {
      if ((max - min) / H / steps[i] <= fit) { step = steps[i]; break; }
    }
    var ticks = [];
    var days = 0;
    for (var t = Math.ceil(min / H) * H; t <= max; t += H) {
      var hour = parseInt(BERLIN_CLOCK.format(new Date(t)), 10);
      if (step <= 24 ? hour % step === 0 : (hour === 0 && days++ % (step / 24) === 0)) ticks.push({ value: t });
    }
    return ticks;
  }
  // Bei mehr als 24 h Vorschau (Fenster > 36 h) steht an Mitternacht der Tag.
  function forecastTickLabel(val, spanMs) {
    var clock = BERLIN_CLOCK.format(new Date(val));
    return spanMs > (FORECAST_PAST_H + 24) * 3600000 && clock === '00:00' ? berlinDayLabel(val) : clock;
  }
  function forecastResampleToGrid(points, gridTs) {
    if (!points.length) return gridTs.map(function (ts) { return { x: ts, y: null }; });
    points.sort(function (a, b) { return a.x - b.x; });
    var first = points[0].x, last = points[points.length - 1].x, i = 0;
    return gridTs.map(function (ts) {
      if (ts < first || ts > last) return { x: ts, y: null };
      while (i < points.length - 1 && points[i + 1].x < ts) i++;
      if (points[i].x === ts) return { x: ts, y: points[i].y };
      if (i >= points.length - 1) return { x: ts, y: points[i].y };
      var a = points[i], b = points[i + 1], r = (ts - a.x) / (b.x - a.x);
      // Über Lücken von mehr als 2 h wird nichts erfunden.
      if (ts < b.x && b.x - a.x > 2 * 3600000) return { x: ts, y: null };
      return { x: ts, y: a.y + r * (b.y - a.y) };
    });
  }

  function getComparisonDatasets() {
    return [
      { key: 'actual', label: 'Ist (gemessen)',        color: _aur('--green', 'rgba(46, 204, 113, 1)'),       dash: [],     width: 2   },
      { key: 'past',   label: 'Prognose (historisch)', color: _aurA('--green', 0.55, 'rgba(46, 204, 113, 0.55)'), dash: [3, 3], width: 1.5 },
      { key: 'merged', label: 'Basis-Prognose',        color: _aur('--cyan', '#22D3EE'),                       dash: [4, 3], width: 1.8 },
      { key: 'load',   label: 'Last-Prognose',         color: _aur('--blue', '#58a6ff'),                       dash: [4, 3], width: 1.5 }
    ];
  }

  function initForecastComparisonChart() {
    var canvas = document.getElementById('forecastComparisonChart');
    if (!canvas || typeof Chart === 'undefined') return;

    var datasets = getComparisonDatasets().map(function (ds) {
      return {
        label: ds.label,
        data: [],
        borderColor: ds.color,
        backgroundColor: 'transparent',
        borderWidth: ds.width,
        borderDash: ds.dash,
        pointRadius: 0,
        // tension:0 — straight segments between data points; tension:0.3 was
        // producing visual peak-position drift because the spline overshoots
        // between sparse (30/60-min) forecast slots vs the dense (15-min)
        // actual slots, making peaks appear shifted relative to the X-axis.
        tension: 0,
        // spanGaps:false — draw a gap rather than connecting across null
        // entries, so the padded historical/null sections (see below) are
        // visually clear, not interpolated through.
        spanGaps: false,
        fill: false
      };
    });

    // Overlay one thin line per PV-forecast provider (data filled each cycle by
    // renderForecastProviders from the inspector endpoint). Tagged dvProvider so
    // the update can find each by key — these live at indices 5+, which the base
    // updateForecastComparisonChart never writes (it only sets datasets[0..4]).
    FORECAST_PROVIDER_SERIES.forEach(function (ps) {
      datasets.push({
        label: ps.label, data: [], dvProvider: ps.key,
        borderColor: ps.color, backgroundColor: 'transparent',
        borderWidth: 1.2, borderDash: [], pointRadius: 0, tension: 0,
        spanGaps: false, fill: false
      });
    });

    var nowMs = Date.now();
    var config = {
      type: 'line',
      data: { datasets: datasets },
      options: JSON.parse(JSON.stringify(getChartDefaults()))
    };
    // Linear X axis with ms timestamps (no date adapter needed); Fenster aus
    // forecastWindow(), Ticks auf vollen Berliner Uhrzeiten (forecastTicks).
    var win = forecastWindow(nowMs);
    config.options.scales.x = {
      type: 'linear',
      min: win.min,
      max: win.max,
      grid: { color: _aur('--chart-grid', 'rgba(90, 106, 138, 0.15)') },
      afterBuildTicks: function (axis) {
        axis.ticks = forecastTicks(axis.min, axis.max, axis.width);
      },
      ticks: {
        maxRotation: 0,
        autoSkip: false,
        color: _aur('--chart-axis', '#5a6a8a'),
        font: { family: 'JetBrains Mono', size: 10 },
        callback: function (val) {
          return forecastTickLabel(val, this.max - this.min);
        }
      }
    };
    config.options.scales.y.title = {
      display: true,
      text: 'Leistung (kW)',
      color: _aur('--chart-axis', '#5a6a8a'),
      font: { size: 10 }
    };
    config.options.scales.y.beginAtZero = true;
    config.options.plugins.tooltip.callbacks = {
      label: function (ctx) {
        return ctx.dataset.label + ': ' + ctx.parsed.y.toFixed(2) + ' kW';
      },
      title: function (items) {
        if (!items.length) return '';
        return berlinDayLabel(items[0].parsed.x) + ', ' + BERLIN_CLOCK.format(new Date(items[0].parsed.x));
      }
    };
    // Now-marker vertical dashed line (D-B2) — Aurora orange via --chart-now (yellow)
    // or --orange depending on theme. Use --chart-now (= --yellow) for parity with
    // app.js Jetzt-line which also reads --chart-now.
    config.options.plugins.annotation = {
      annotations: {
        nowLine: {
          type: 'line',
          xMin: nowMs,
          xMax: nowMs,
          borderColor: _aurA('--chart-now', 0.8, 'rgba(255, 165, 0, 0.8)'),
          borderWidth: 2,
          borderDash: [6, 3],
          label: {
            display: true,
            content: 'jetzt',
            position: 'start',
            backgroundColor: _aurA('--chart-now', 0.7, 'rgba(255, 165, 0, 0.7)'),
            color: _aur('--text', '#fff'),
            font: { size: 11 }
          }
        }
      }
    };

    forecastCompChart = new Chart(canvas, config);
    enableZoomReset(forecastCompChart);
    buildComparisonLegend();
  }

  function buildComparisonLegend() {
    var container = document.getElementById('forecastCompLegend');
    if (!container || !forecastCompChart) return;
    container.innerHTML = '';
    container.style.display = 'flex';
    container.style.gap = '10px';
    container.style.flexWrap = 'wrap';
    container.style.padding = '8px 0 0';
    container.style.fontSize = '10px';

    getComparisonDatasets().forEach(function (ds, i) {
      var item = document.createElement('span');
      // Tag with the dataset index so updateForecastComparison can find and
      // hide this legend item when its dataset has no data.
      item.dataset.dsIndex = String(i);
      item.style.display = 'inline-flex';
      item.style.alignItems = 'center';
      item.style.gap = '4px';
      item.style.cursor = 'pointer';
      item.style.color = ds.color;
      item.style.fontWeight = '600';
      item.style.userSelect = 'none';

      var swatch = document.createElement('span');
      swatch.style.display = 'inline-block';
      swatch.style.width = '12px';
      swatch.style.height = '3px';
      swatch.style.background = ds.color;
      swatch.style.borderRadius = '2px';

      item.appendChild(swatch);
      item.appendChild(document.createTextNode(ds.label));

      item.addEventListener('click', function () {
        var meta = forecastCompChart.getDatasetMeta(i);
        meta.hidden = !meta.hidden;
        item.style.opacity = meta.hidden ? '0.3' : '1';
        forecastCompChart.update('none');
      });

      container.appendChild(item);
    });

    // Provider overlay lines (datasets 5+) — same toggle behaviour, offset index.
    var baseCount = getComparisonDatasets().length;
    FORECAST_PROVIDER_SERIES.forEach(function (ps, j) {
      var dsIndex = baseCount + j;
      var item = document.createElement('span');
      item.dataset.dsIndex = String(dsIndex);
      item.style.display = 'inline-flex';
      item.style.alignItems = 'center';
      item.style.gap = '4px';
      item.style.cursor = 'pointer';
      item.style.color = ps.color;
      item.style.fontWeight = '600';
      item.style.userSelect = 'none';

      var swatch = document.createElement('span');
      swatch.style.display = 'inline-block';
      swatch.style.width = '12px';
      swatch.style.height = '3px';
      swatch.style.background = ps.color;
      swatch.style.borderRadius = '2px';

      item.appendChild(swatch);
      item.appendChild(document.createTextNode(ps.label));

      item.addEventListener('click', function () {
        var meta = forecastCompChart.getDatasetMeta(dsIndex);
        if (!meta) return;
        meta.hidden = !meta.hidden;
        item.style.opacity = meta.hidden ? '0.3' : '1';
        forecastCompChart.update('none');
      });

      container.appendChild(item);
    });
  }

  function updateForecastComparisonChart(forecastData) {
    var card = document.getElementById('forecastComparisonCard');
    var skeleton = document.getElementById('forecastCompSkeleton');

    if (!forecastCompChart) initForecastComparisonChart();
    if (!forecastCompChart) return;

    lastForecastData = forecastData; // auch leer: alte Kurven nicht aufheben
    var pvSlots = forecastData && forecastData.pv && forecastData.pv.slots ? forecastData.pv.slots : [];
    // rawPv: gleiche Reihe wie pv (Feld der /api/forecast-Antwort)
    var rawPvSlots = forecastData && forecastData.rawPv && forecastData.rawPv.slots ? forecastData.rawPv.slots : [];

    if (pvSlots.length === 0 && rawPvSlots.length === 0) {
      // Show empty state — alte Kurven, Legende und Tageszeile weg.
      forecastCompChart.data.datasets.forEach(function (ds) { ds.data = []; });
      forecastCompChart.update('none');
      lastProviderSlots = {};
      var oldLegend = document.getElementById('forecastCompLegend');
      if (oldLegend) oldLegend.style.display = 'none';
      var oldSummary = document.getElementById('forecastDaySummary');
      if (oldSummary) oldSummary.textContent = '';
      var oldNote = document.getElementById('forecastReachNote');
      if (oldNote) oldNote.textContent = '';
      if (card) card.style.display = '';
      if (skeleton) {
        skeleton.style.display = '';
        skeleton.textContent = 'Noch keine Vergleichsdaten vorhanden';
        skeleton.style.lineHeight = '200px';
        skeleton.style.textAlign = 'center';
        skeleton.style.color = _aur('--chart-axis', '#5a6a8a');
        skeleton.style.fontSize = '0.85rem';
        skeleton.style.animation = 'none';
      }
      return;
    }

    // ─── REBUILD 2026-05-22: common 15-min grid ──────────────────────────
    // Operator complaint after 4 iterations: forecast lines still appear
    // visually shifted relative to the Ist line. Root cause: each dataset
    // arrived from /api/forecast at its own native resolution (actual:15min,
    // pastForecast:30min, pv/rawPv:30min, load:60min). Chart.js drew each
    // line through its own stützpunkte, so peaks landed at different X
    // positions depending on which dataset happened to have a slot at the
    // exact peak time.
    //
    // Solution: project ALL datasets onto a shared 15-min grid spanning the
    // chart's locked window (forecastWindow). Every line then has the SAME
    // x-coordinates; comparisons happen at identical X-pixels.
    var nowMs = Date.now();
    var win = forecastWindow(nowMs);
    var gridTs = forecastChartGridTs(win);

    // Map slot-array -> sorted [{x, y}] in kW.
    function toPoints(slots) {
      if (!Array.isArray(slots)) return [];
      var pts = slots.map(function (s) {
        return { x: new Date(s.start).getTime(), y: (s.powerW || 0) / 1000 };
      }).filter(function (p) { return Number.isFinite(p.x); });
      pts.sort(function (a, b) { return a.x - b.x; });
      return pts;
    }

    // Null outside the source range: a line ends where its series ends.
    function resample(points) { return forecastResampleToGrid(points, gridTs); }

    var actualPoints    = toPoints(forecastData && forecastData.actual);
    var pastFcPoints    = toPoints(forecastData && forecastData.pastForecast);
    var mergedRawPoints = toPoints(rawPvSlots);
    var loadRawPoints   = toPoints(forecastData && forecastData.load && forecastData.load.slots);

    // Stitch past+future for the forecast lines so they span the chart.
    var mergedAllPoints = pastFcPoints.concat(mergedRawPoints.filter(function (p) {
      return pastFcPoints.length === 0 || p.x > pastFcPoints[pastFcPoints.length - 1].x;
    }));

    var actualData       = resample(actualPoints);
    var pastForecastData = resample(pastFcPoints);
    var mergedData       = resample(mergedAllPoints);
    var loadData         = resample(loadRawPoints);

    forecastCompChart.data.datasets[0].data = actualData;        // Ist (gemessen)
    forecastCompChart.data.datasets[1].data = pastForecastData;  // Prognose (historisch)
    forecastCompChart.data.datasets[2].data = mergedData;        // Basis-Prognose
    forecastCompChart.data.datasets[3].data = loadData;          // Last-Prognose
    // With common 15-min grid + linear interpolation, spanGaps is irrelevant
    // — null values are explicit gaps where the source dataset had no data.
    forecastCompChart.data.datasets.forEach(function (ds) { ds.spanGaps = false; });

    // Operator complaint 2026-05-22: the forecast chart's X-axis was sliding
    // with data extent (was: min(allTimestamps) - 1h → max(allTimestamps) + 1h)
    // so its left edge wandered every refresh as pastForecast/actual arrived
    // and dropped off. That made it impossible to visually compare against
    // the EPEX price chart sitting directly above it, which uses today's
    // midnight as a stable left edge. Lock the forecast chart to the window
    // its subtitle advertises so the coordinate system is deterministic.
    var xScale = forecastCompChart.options.scales.x;
    xScale.min = win.min;
    xScale.max = win.max;
    var subtitle = document.getElementById('forecastCompSubtitle');
    if (subtitle) {
      subtitle.textContent = '-' + FORECAST_PAST_H + 'h / ' + (forecastHorizon === 'all'
        ? 'bis ' + berlinDayLabel(win.max)
        : '+' + forecastHorizon + 'h');
    }
    var ann = forecastCompChart.options.plugins.annotation;
    if (ann && ann.annotations && ann.annotations.nowLine) {
      ann.annotations.nowLine.xMin = nowMs;
      ann.annotations.nowLine.xMax = nowMs;
    }

    applyProviderCurves(gridTs);
    forecastCompChart.update('none');
    var note = document.getElementById('forecastReachNote');
    if (note) note.textContent = forecastReachText(win.max);
    var legend = document.getElementById('forecastCompLegend');
    if (legend) legend.style.display = 'flex';

    // Show card, hide skeleton
    if (card) card.style.display = '';
    if (skeleton) skeleton.style.display = 'none';

    // Update per-day forecast summary cards (#17)
    updateForecastSummaryCards(forecastData);
  }

  // ---------------------------------------------------------------------------
  // 6b. Forecast Summary Cards per day (#17: Heute/Morgen/Uebermorgen)
  // ---------------------------------------------------------------------------
  function updateForecastSummaryCards(forecastData) {
    var container = document.getElementById('forecastDaySummary');
    if (!container) return;

    var pvSlots = forecastData && forecastData.pv && forecastData.pv.slots ? forecastData.pv.slots : [];
    if (pvSlots.length === 0) {
      container.textContent = '';
      return;
    }

    // Group PV slots by LOCAL day and sum energy (kWh)
    var dayBuckets = {};
    var res = forecastData.pv && forecastData.pv.resolution === '1h' ? 1 : 0.25;
    pvSlots.forEach(function (s) {
      var d = new Date(s.start);
      if (isNaN(d.getTime())) return;
      var dayKey = BERLIN_DAY_KEY.format(d);
      if (!dayBuckets[dayKey]) dayBuckets[dayKey] = 0;
      var durationH = res;
      if (s.end && s.start) {
        var diff = (new Date(s.end) - new Date(s.start)) / 3600000;
        if (Number.isFinite(diff) && diff > 0) durationH = diff;
      }
      dayBuckets[dayKey] += ((s.powerW || 0) / 1000) * durationH; // kWh
    });

    // Mittag der Folgetage, damit die 23-/25-Stunden-Tage nicht verrutschen.
    var now = Date.now();
    var noon = berlinMidnightAfter(now) + 12 * 3600000;
    var labels = [
      { key: BERLIN_DAY_KEY.format(new Date(now)), name: 'Heute' },
      { key: BERLIN_DAY_KEY.format(new Date(noon)), name: 'Morgen' },
      { key: BERLIN_DAY_KEY.format(new Date(noon + 24 * 3600000)), name: 'Ueberm.' }
    ];

    // After sunset (hour >= 18 or today PV is 0), show Morgen first
    var currentHour = parseInt(BERLIN_CLOCK.format(new Date(now)), 10);
    var todayKwh = dayBuckets[labels[0].key] || 0;
    if (currentHour >= 18 || todayKwh === 0) {
      // Swap Heute and Morgen order — Morgen first
      var tmp = labels[0];
      labels[0] = labels[1];
      labels[1] = tmp;
    }

    var parts = [];
    labels.forEach(function (l) {
      var kwh = dayBuckets[l.key];
      if (kwh != null) {
        parts.push(l.name + ': ' + kwh.toFixed(1) + ' kWh');
      }
    });

    // If no forecast data bucketed into named days, show raw bucket keys
    if (parts.length === 0) {
      Object.keys(dayBuckets).sort().forEach(function (k) {
        var d = new Date(k + 'T12:00:00');
        var label = d.toLocaleDateString('de-DE', { day: '2-digit', month: '2-digit' });
        parts.push(label + ': ' + dayBuckets[k].toFixed(1) + ' kWh');
      });
    }

    container.textContent = parts.length > 0 ? parts.join(' | ') : '';
  }

  // ---------------------------------------------------------------------------
  // Optimizer-Plan chart (Phase 05 follow-up) — shows latest optimizer run
  // as 48h curves: battery plan (charge/discharge), PV forecast, load forecast,
  // and price curve on a secondary axis.
  // ---------------------------------------------------------------------------
  var optimizerPlanChart = null;

  async function fetchOptimizerPlan() {
    try {
      var res = await apiFetch('/api/optimizer/runs/latest');
      if (!res.ok) return null;
      var data = await res.json();
      return data && data.ok ? data.run : null;
    } catch {
      return null;
    }
  }

  function renderOptimizerPlanChart(run) {
    var card = document.getElementById('optimizerPlanCard');
    var canvas = document.getElementById('optimizerPlanChart');
    var skeleton = document.getElementById('optimizerPlanSkeleton');
    var subtitle = document.getElementById('optimizerPlanSubtitle');
    if (!canvas || !card || typeof Chart === 'undefined') return;

    if (!run || !run.seriesByKey) {
      card.style.display = 'none';
      return;
    }

    card.style.display = '';
    if (skeleton) skeleton.style.display = 'none';

    var batterySeries = run.seriesByKey.battery_power_w || [];
    var pvSeries = run.seriesByKey.pv_power_w || [];
    var loadSeries = run.seriesByKey.load_power_w || [];
    var priceSeries = run.seriesByKey.price_import_ct_kwh || [];

    if (batterySeries.length === 0) {
      card.style.display = 'none';
      return;
    }

    var labels = batterySeries.map(function (s) {
      var d = new Date(s.ts);
      return d.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit', day: 'numeric', month: 'short' });
    });

    function alignToBattery(series) {
      var map = {};
      for (var i = 0; i < series.length; i++) map[series[i].ts] = series[i].value;
      return batterySeries.map(function (b) { return map[b.ts] != null ? map[b.ts] : null; });
    }

    var batteryKw = batterySeries.map(function (s) { return (s.value || 0) / 1000; });
    var pvKw = alignToBattery(pvSeries).map(function (v) { return v != null ? v / 1000 : null; });
    var loadKw = alignToBattery(loadSeries).map(function (v) { return v != null ? v / 1000 : null; });
    var priceCt = alignToBattery(priceSeries);

    var datasets = [
      {
        label: 'Batterie-Plan (+lade/-entlade)',
        data: batteryKw,
        borderColor: _aur('--violet', '#A78BFA'),
        backgroundColor: _aurA('--violet', 0.15, 'rgba(167, 139, 250, 0.15)'),
        borderWidth: 2.5,
        pointRadius: 0,
        tension: 0.1,
        fill: true,
        yAxisID: 'y'
      },
      {
        label: 'PV-Prognose',
        data: pvKw,
        borderColor: _aur('--yellow', '#e3b341'),
        backgroundColor: 'transparent',
        borderWidth: 1.5,
        borderDash: [4, 3],
        pointRadius: 0,
        tension: 0.3,
        yAxisID: 'y'
      },
      {
        label: 'Last-Prognose',
        data: loadKw,
        borderColor: _aur('--blue', '#58a6ff'),
        backgroundColor: 'transparent',
        borderWidth: 1.5,
        borderDash: [4, 3],
        pointRadius: 0,
        tension: 0.3,
        yAxisID: 'y'
      },
      {
        label: 'Preis (ct/kWh)',
        data: priceCt,
        borderColor: _aur('--green', '#39E06F'),
        backgroundColor: 'transparent',
        borderWidth: 1.5,
        pointRadius: 0,
        tension: 0.1,
        yAxisID: 'y1'
      }
    ];

    var config = {
      type: 'line',
      data: { labels: labels, datasets: datasets },
      options: JSON.parse(JSON.stringify(getChartDefaults()))
    };
    // Dual-axis setup: y = kW (battery/PV/load), y1 = ct/kWh (price)
    config.options.scales = {
      x: {
        grid: { color: _aur('--chart-grid', 'rgba(90, 106, 138, 0.15)') },
        ticks: { color: _aur('--chart-axis', '#5a6a8a'), font: { family: 'JetBrains Mono', size: 9 }, maxTicksLimit: 12, maxRotation: 45 }
      },
      y: {
        position: 'left',
        grid: { color: _aur('--chart-grid', 'rgba(90, 106, 138, 0.15)') },
        ticks: { color: _aur('--chart-axis', '#5a6a8a'), font: { family: 'JetBrains Mono', size: 9 } },
        title: { display: true, text: 'kW', color: _aur('--chart-axis', '#5a6a8a'), font: { size: 10 } }
      },
      y1: {
        position: 'right',
        grid: { drawOnChartArea: false },
        ticks: { color: _aur('--green', '#39E06F'), font: { family: 'JetBrains Mono', size: 9 } },
        title: { display: true, text: 'ct/kWh', color: _aur('--green', '#39E06F'), font: { size: 10 } }
      }
    };
    config.options.plugins.tooltip.callbacks = {
      label: function (ctx) {
        var unit = ctx.dataset.yAxisID === 'y1' ? ' ct/kWh' : ' kW';
        return ctx.dataset.label + ': ' + (ctx.parsed.y != null ? ctx.parsed.y.toFixed(2) : '--') + unit;
      }
    };

    if (optimizerPlanChart) {
      optimizerPlanChart.data = config.data;
      optimizerPlanChart.options = config.options;
      optimizerPlanChart.update('none');
    } else {
      optimizerPlanChart = new Chart(canvas, config);
      enableZoomReset(optimizerPlanChart);
    }

    // Subtitle: optimizer source + runtime
    if (subtitle) {
      var ts = new Date(run.runStartedAt);
      var tsLabel = ts.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' });
      subtitle.textContent = (run.optimizer || '--') + ' @ ' + tsLabel;
    }

    // Custom legend with click-to-toggle
    var legendEl = document.getElementById('optimizerPlanLegend');
    if (legendEl) {
      legendEl.innerHTML = '';
      datasets.forEach(function (ds, idx) {
        var item = document.createElement('span');
        item.className = 'chart-legend-item';
        item.style.cursor = 'pointer';
        item.style.marginRight = '10px';
        item.style.fontSize = '0.75rem';
        item.innerHTML = '<span class="leitstand-legend-swatch"></span>' + ds.label;
        item.querySelector('.leitstand-legend-swatch').style.background = ds.borderColor;
        item.addEventListener('click', function () {
          var meta = optimizerPlanChart.getDatasetMeta(idx);
          meta.hidden = meta.hidden === null ? !optimizerPlanChart.data.datasets[idx].hidden : !meta.hidden;
          item.style.opacity = meta.hidden ? '0.4' : '1';
          optimizerPlanChart.update();
        });
        legendEl.appendChild(item);
      });
    }
  }

  // ---------------------------------------------------------------------------
  // Refresh orchestrator
  // ---------------------------------------------------------------------------
  // ---------------------------------------------------------------------------
  // Forecast Summary Cards (PV-Tagesprognose, Verbrauch, Überschuss)
  // ---------------------------------------------------------------------------
  // Hinweis für die Kachel „Erwarteter Verbrauch“ (Support-Fall 2026-10-15):
  // meta.loadColdStart kommt vom Server, solange die Lastprognose mangels
  // Messwerten (< 7 Stunden) eine Konstante liefert. Rückfall für ältere
  // Server: alle Werte des Tages gleich. → { text, detail } oder null.
  var LOAD_MIN_HOURS = 7;
  function loadForecastHint(meta, loadSlots) {
    var cs = meta && meta.loadColdStart;
    if (cs) {
      var detail = cs.hoursWithData == null
        ? 'Gemessener Hausverbrauch ist gerade nicht lesbar.'
        : cs.hoursWithData + ' von ' + LOAD_MIN_HOURS + ' nötigen Stunden mit Hausverbrauch gemessen. '
          + 'Bleibt das länger als einen Tag so, kommt kein Verbrauchswert an – Zuordnung prüfen.';
      return { text: '⚠ Lernt noch – vorläufig konstant ' + cs.defaultPowerW + ' W', detail: detail };
    }
    var slots = loadSlots || [];
    var allSame = slots.length > 1 && slots.every(function (s) { return s.powerW === slots[0].powerW; });
    if (allSame) return { text: '⚠ Konstant ' + (slots[0].powerW || 0) + ' W – keine echte Prognose', detail: '' };
    return null;
  }
  // Kachel „Überschuss / Defizit“ (Christin 02.11.2026): Hauptzahl ist der
  // Rest heute (PV-Rest − Verbrauchs-Rest, ab jetzt bis Mitternacht), darunter
  // klein der ganze Tag. Akku aus status.energyBalance.battery (so, wie EOS ihn
  // sieht); ohne Akkugröße keine kWh — früher Ersatzwerte 43 kWh / 5 %, auf
  // Prod (77 kWh) zeigte 43 % dann 18,5 statt 33,1 kWh. Verfügbar = Rest heute
  // + nutzbarer Akku (Ladestand über der Untergrenze).
  function energyBalanceSummary(input) {
    var i = input || {};
    var n = function (v) { return v === null || v === undefined || v === '' || !isFinite(Number(v)) ? null : Number(v); };
    // Fehlt eine Reihe (keine Last- oder PV-Prognose), ist der Rest unbekannt —
    // nicht 0 (sonst grüner Überschuss ohne Verbrauch, Gegenprüfung 527906fc).
    var pvRest = n(i.pvRestKwh), loadRest = n(i.loadRestKwh);
    var restKwh = pvRest !== null && loadRest !== null ? pvRest - loadRest : null;
    // Ganzer Tag nur mit beiden Tagessummen (VRM); ohne sie gibt es ihn nicht.
    var pvDay = n(i.pvDayKwh), loadDay = n(i.loadDayKwh);
    var dayKwh = pvDay !== null && loadDay !== null ? pvDay - loadDay : null;
    var b = i.battery || null;
    var soc = b ? n(b.socPct) : null;
    var cap = b ? n(b.capacityWh) : null;
    if (cap !== null && cap <= 0) cap = null;
    var minSoc = b ? n(b.minSocPct) : null;
    if (minSoc === null) minSoc = 0;
    var battKwh = soc !== null && cap !== null ? (soc / 100) * cap / 1000 : null;
    var usableKwh = soc !== null && cap !== null ? Math.max(0, ((soc - minSoc) / 100) * cap / 1000) : null;
    return {
      restKwh: restKwh,
      dayKwh: dayKwh,
      socPct: soc,
      battKwh: battKwh,
      usableKwh: usableKwh,
      availableKwh: usableKwh !== null && restKwh !== null ? restKwh + usableKwh : null,
    };
  }
  // Zeitspannen der Prognosezeilen aus den Daten. Liefert nur ein Dienst,
  // liegen seine Rohzeilen vor (Solcast 30 min, VRM stündlich), /api/forecast
  // meldet trotzdem '15min' (Gegenprüfung 527906fc). forecast.solar setzt
  // zusätzlich Punkte zu Sonnenauf- und -untergang (07:22:57 …) — deshalb gilt
  // jede Zeile bis zur nächsten, höchstens den üblichen Abstand (unterer
  // Median); die letzte den üblichen Abstand. Eine Zeile allein: die gemeldete
  // Auflösung (Gegenprüfung e07271be).
  function rowSpans(slots, fallbackH) {
    var rows = (slots || []).map(function (s) { return { t: Date.parse(s && s.start), w: Number(s && s.powerW) || 0 }; })
      .filter(function (r) { return isFinite(r.t); })
      .sort(function (a, b) { return a.t - b.t; });
    // Üblicher Abstand: unterer Median der Abstände zwischen Zeilen auf dem
    // Viertelstundenraster — Zwischenpunkte (Sonnenauf-/-untergang) zählen
    // nicht mit; ohne solche Paare alle Abstände, ohne Abstände die gemeldete
    // Auflösung.
    var Q_MS = 900000;
    var lowerMedian = function (list) { list.sort(function (a, b) { return a - b; }); return list[Math.floor((list.length - 1) / 2)]; };
    var grid = rows.filter(function (r) { return r.t % Q_MS === 0; });
    var gridGaps = [], gaps = [];
    for (var k = 1; k < grid.length; k += 1) { var gg = grid[k].t - grid[k - 1].t; if (gg > 0) gridGaps.push(gg); }
    for (var m = 1; m < rows.length; m += 1) { var g = rows[m].t - rows[m - 1].t; if (g > 0) gaps.push(g); }
    var typical = gridGaps.length ? lowerMedian(gridGaps) : (gaps.length ? lowerMedian(gaps) : fallbackH * 3600000);
    // Zeilen auf dem Raster (Vielfaches des üblichen Abstands) behalten ihre
    // volle Dauer — forecast.solar liefert Wh je Stunde, ein folgender
    // Sonnenuntergangspunkt (16:47:12, 19:00:15) darf sie nicht kürzen
    // (Gegenprüfung ffa322f1). Zwischenpunkte gelten bis zur nächsten Zeile.
    return rows.map(function (r, idx) {
      var next = idx + 1 < rows.length ? rows[idx + 1].t - r.t : typical;
      var onGrid = typical > 0 && r.t % typical === 0;
      var ms = onGrid ? typical : (next > 0 ? Math.min(next, typical) : 0);
      return { t: r.t, ms: ms, w: r.w };
    });
  }
  // Deckt die Reihe [fromMs, untilMs) lückenlos ab? Für die Last Pflicht bis
  // Mitternacht: endet sie vorher oder hat sie Lücken (Telemetrie steht,
  // SQL-Fehler, VRM-Abruf hängt), zählten die fehlenden Stunden als 0 kWh —
  // dann ist der Rest unbekannt (Gegenprüfungen ffa322f1, 27a172cb). PV darf
  // zum Sonnenuntergang enden (seriesCoversToday).
  // Erste Zeile nach nowMs, höchstens eine Zeilenlänge entfernt, und keine
  // Zeile, die jetzt schon läuft: der Abstand davor gilt als abgedeckt.
  function leadingGapRow(spans, nowMs) {
    for (var k = 0; k < spans.length; k += 1) {
      var r = spans[k];
      if (r.t + r.ms <= nowMs) continue;
      return r.t > nowMs && r.t - nowMs <= r.ms ? r : null;
    }
    return null;
  }
  function seriesCoversUntil(slots, fallbackH, fromMs, untilMs) {
    var spans = rowSpans(slots, fallbackH);
    // Abstand am Anfang bis zu einer Zeilenlänge erlaubt (Reihe ab der
    // nächsten vollen Stunde, Gegenprüfung 290a70dc); dazwischen streng.
    var lead = leadingGapRow(spans, fromMs);
    var cursor = lead ? lead.t : fromMs;
    for (var k = 0; k < spans.length && cursor < untilMs; k += 1) {
      var r = spans[k];
      var end = r.t + r.ms;
      if (end <= cursor) continue;
      if (r.t > cursor + 60000) return false; // Lücke (> 1 min)
      cursor = end;
    }
    return cursor >= untilMs;
  }
  // Nächste Mitternacht in Berliner Zeit nach nowMs (MEZ 23:00Z, MESZ 22:00Z).
  function berlinMidnightAfter(nowMs) {
    var fmt = new Intl.DateTimeFormat('en-CA', { timeZone: 'Europe/Berlin', year: 'numeric', month: '2-digit', day: '2-digit' });
    var hourFmt = new Intl.DateTimeFormat('de-DE', { timeZone: 'Europe/Berlin', hour: '2-digit', hourCycle: 'h23' });
    var parts = fmt.format(new Date(nowMs)).split('-').map(Number);
    for (var utcH = 21; utcH <= 23; utcH += 1) {
      var t = Date.UTC(parts[0], parts[1] - 1, parts[2], utcH);
      if (parseInt(hourFmt.format(new Date(t)), 10) === 0 && t > nowMs) return t;
    }
    return Date.UTC(parts[0], parts[1] - 1, parts[2] + 1, 0) - 3600000;
  }
  function kwhOf(slots, fallbackH) {
    var kwh = 0;
    rowSpans(slots, fallbackH).forEach(function (r) { kwh += r.w / 1000 * (r.ms / 3600000); });
    return kwh;
  }
  // Energie ab nowMs: vergangene Zeilen zählen nicht, die laufende anteilig
  // (/api/forecast liefert die Reihe ab dem letzten Abruf, nicht ab jetzt).
  // untilMs (Mitternacht): Energie danach zählt nicht — Abdeckung und Summe
  // sehen so dieselbe ganze Reihe (Gegenprüfung 5ccbf355).
  function restKwhFrom(slots, fallbackH, nowMs, untilMs) {
    var until = isFinite(untilMs) ? untilMs : Infinity;
    var kwh = 0;
    var spans = rowSpans(slots, fallbackH);
    // Beginnt die Reihe erst zur nächsten vollen Stunde (StatsForecast, VRM),
    // zählt die angebrochene Stunde mit dem Wert der ersten Zeile
    // (Gegenprüfung 290a70dc).
    var lead = leadingGapRow(spans, nowMs);
    if (lead) kwh += lead.w / 1000 * ((Math.min(lead.t, until) - nowMs) / 3600000);
    spans.forEach(function (r) {
      var end = Math.min(r.t + r.ms, until);
      var from = Math.max(r.t, nowMs);
      if (end <= from) return;
      kwh += r.w / 1000 * ((end - from) / 3600000);
    });
    return Math.round(kwh * 1000) / 1000;
  }
  // Hat die Reihe Zeilen für heute oder später? Nur gestrige (veraltete
  // Reihe) → unbekannt; heutige, auch schon vergangene, → bekannt
  // (Gegenprüfung e07271be). Tagesschlüssel YYYY-MM-DD in Berliner Zeit.
  function seriesCoversToday(slots, todayKey) {
    var fmt = new Intl.DateTimeFormat('en-CA', { timeZone: 'Europe/Berlin', year: 'numeric', month: '2-digit', day: '2-digit' });
    return (slots || []).some(function (s) {
      var t = Date.parse(s && s.start);
      return isFinite(t) && fmt.format(new Date(t)) >= todayKey;
    });
  }
  var ENERGY_BALANCE_TITLE = 'Hauptzahl: Rest heute — erwartete PV ab jetzt bis Mitternacht minus erwarteter Verbrauch '
    + 'im selben Zeitraum. „ganzer Tag“: dasselbe für den ganzen Tag (auch schon Vergangenes). '
    + 'Verfügbar: Rest heute plus nutzbarer Akku (Ladestand über der Untergrenze, mit der EOS plant).';
  function energyBalanceView(sum) {
    var signed = function (x) { return x === null ? '--' : (x >= 0 ? '+' : '') + x.toFixed(1) + ' kWh'; };
    var battery = null;
    if (sum.socPct !== null) {
      battery = sum.battKwh !== null
        ? '\ud83d\udd0b ' + sum.socPct + ' % = ' + sum.battKwh.toFixed(1) + ' kWh (' + sum.usableKwh.toFixed(1) + ' nutzbar)'
        : '\ud83d\udd0b ' + sum.socPct + ' % · Akkugröße nicht eingestellt';
    }
    return {
      main: signed(sum.restKwh),
      positive: sum.restKwh === null ? null : sum.restKwh >= 0,
      day: sum.dayKwh !== null ? 'ganzer Tag: ' + signed(sum.dayKwh) : null,
      battery: battery,
      available: sum.availableKwh !== null ? 'Verfügbar: ' + signed(sum.availableKwh) : null,
      title: ENERGY_BALANCE_TITLE,
    };
  }
  // Nebelmodus: fertiger Satz vom Server (meta.nebel.hinweis), sonst nichts.
  function nebelHint(meta) {
    var text = meta && meta.nebel && meta.nebel.hinweis;
    return typeof text === 'string' && text ? text : null;
  }
  // Tageskorrektur: nur wenn gerade gekürzt wird (meta.pvCorrection).
  function pvCorrectionHint(meta) {
    var c = meta && meta.pvCorrection;
    if (!c || c.stage === 'none') return null;
    var f = Math.min(typeof c.factor === 'number' ? c.factor : 1, typeof c.carryFactor === 'number' ? c.carryFactor : 1);
    if (!(f < 0.995)) return null;
    return (c.stage === 'carry' ? 'Schnee: PV-Prognose auf ' : 'Weniger PV als erwartet: Prognose auf ') + Math.round(f * 100) + ' % gekürzt';
  }
  window.DVhubLeitstand = Object.assign(window.DVhubLeitstand || {}, {
    pvCorrectionHint: pvCorrectionHint, nebelHint: nebelHint, loadForecastHint: loadForecastHint, eosPlanSeries: eosPlanSeries, eosPlanTicks: eosPlanTicks,
    energyBalanceSummary: energyBalanceSummary, energyBalanceView: energyBalanceView, restKwhFrom: restKwhFrom, seriesCoversToday: seriesCoversToday, seriesCoversUntil: seriesCoversUntil, berlinMidnightAfter: berlinMidnightAfter,
  });

  function updateForecastSummary(forecastData, statusData) {
    var pvEl = document.getElementById('pv-daily-kwh');
    var detailEl = document.getElementById('pv-daily-detail');
    var loadEl = document.getElementById('load-daily-kwh');
    var loadDetailEl = document.getElementById('load-daily-detail');
    var surplusEl = document.getElementById('surplus-daily-kwh');
    var surplusDetailEl = document.getElementById('surplus-daily-detail');
    if (!pvEl || !loadEl || !surplusEl) return;

    if (!forecastData) {
      pvEl.textContent = '--';
      loadEl.textContent = '--';
      surplusEl.textContent = '--';
      // Bilanz neutral, alte Detailzeilen weg (Gegenprüfungen e07271be, ffa322f1).
      surplusEl.style.color = '';
      if (surplusDetailEl) surplusDetailEl.textContent = '';
      if (loadDetailEl) loadDetailEl.textContent = '';
      if (detailEl) detailEl.textContent = '';
      return;
    }

    var pvSlotsAll = forecastData.pv?.slots || [];
    var loadSlotsAll = forecastData.load?.slots || [];
    var pvRes = forecastData.pv?.resolution || '1h';
    var loadRes = forecastData.load?.resolution || '1h';
    var pvH = pvRes === '15min' ? 0.25 : 1;
    var loadH = loadRes === '15min' ? 0.25 : 1;

    // "Tagesprognose" must be a single calendar day (Berlin local), not the
    // whole 36–72h forecast horizon. Pick today's local YYYY-MM-DD and bucket
    // slots by their local date — surplus card also reports "morgen".
    var berlinTodayKey = new Intl.DateTimeFormat('en-CA', {
      timeZone: 'Europe/Berlin', year: 'numeric', month: '2-digit', day: '2-digit'
    }).format(new Date());
    // Mittag des Folgetags: +24 h träfe am 25-Stunden-Tag abends noch heute.
    var berlinTomorrow = new Date(berlinMidnightAfter(Date.now()) + 12 * 3600 * 1000);
    var berlinTomorrowKey = new Intl.DateTimeFormat('en-CA', {
      timeZone: 'Europe/Berlin', year: 'numeric', month: '2-digit', day: '2-digit'
    }).format(berlinTomorrow);
    function localDateKey(isoStart) {
      if (!isoStart) return '';
      try {
        return new Intl.DateTimeFormat('en-CA', {
          timeZone: 'Europe/Berlin', year: 'numeric', month: '2-digit', day: '2-digit'
        }).format(new Date(isoStart));
      } catch { return ''; }
    }
    function filterToday(slots) {
      return slots.filter(function (s) { return localDateKey(s.start) === berlinTodayKey; });
    }
    function filterTomorrow(slots) {
      return slots.filter(function (s) { return localDateKey(s.start) === berlinTomorrowKey; });
    }
    var loadSlots = filterToday(loadSlotsAll);
    var pvSlotsTomorrow = filterTomorrow(pvSlotsAll);
    var loadSlotsTomorrow = filterTomorrow(loadSlotsAll);

    // "Rest" = ab jetzt: vergangene Slots nicht, den laufenden anteilig — die
    // Reihen beginnen beim letzten Prognose-Abruf, nicht bei „jetzt“.
    var nowMs = Date.now();
    var midnightMs = berlinMidnightAfter(nowMs);
    var pvKwhRest = restKwhFrom(pvSlotsAll, pvH, nowMs, midnightMs);
    var loadKwhRest = restKwhFrom(loadSlotsAll, loadH, nowMs, midnightMs);
    // Last bis Mitternacht lückenlos? Bilanz und Warnung der Verbrauchskachel
    // nutzen dieselbe Prüfung (Gegenprüfung fbb39194).
    var loadKnown = seriesCoversUntil(loadSlotsAll, loadH, nowMs, midnightMs);
    var pvKwhTomorrow = kwhOf(pvSlotsTomorrow, pvH);
    var loadKwhTomorrow = kwhOf(loadSlotsTomorrow, loadH);

    // Tagesgesamt aus dailyTotals, aber nur mit Slots — ohne Zeilen steht dort 0
    // statt null (Gegenprüfung 527906fc). Verbrauch: eigene Prognose, sonst VRM
    // (entscheidet der Server, meta.dailyLoadSource). Sonst Rückfall auf den
    // Rest; „ganzer Tag“ entfällt dann in der Bilanz.
    var totals = forecastData.dailyTotals || null;
    var pvDayKwh = totals?.today?.pvSlots > 0 ? Number(totals.today.pvKwh) : null;
    var loadDayKwh = totals?.today?.loadSlots > 0 ? Number(totals.today.loadKwh) : null;
    var pvKwh = pvDayKwh !== null ? pvDayKwh : pvKwhRest;
    var loadKwh = loadDayKwh !== null ? loadDayKwh : loadKwhRest;
    if (totals?.tomorrow?.pvSlots > 0 && totals.tomorrow.pvKwh > 0) pvKwhTomorrow = totals.tomorrow.pvKwh;
    if (totals?.tomorrow?.loadSlots > 0 && totals.tomorrow.loadKwh > 0) loadKwhTomorrow = totals.tomorrow.loadKwh;

    // Akku aus /api/status (status.energyBalance.battery, wie EOS ihn sieht);
    // ältere Server ohne das Feld: nur der Ladestand, keine erfundene Größe.
    var battery = statusData?.energyBalance?.battery
      || (statusData?.victron?.soc != null ? { socPct: statusData.victron.soc, capacityWh: null, minSocPct: null } : null);
    var balance = energyBalanceSummary({
      pvRestKwh: seriesCoversToday(pvSlotsAll, berlinTodayKey) ? pvKwhRest : null,
      loadRestKwh: loadKnown ? loadKwhRest : null,
      pvDayKwh: pvDayKwh, loadDayKwh: loadDayKwh, battery: battery
    });
    var balanceView = energyBalanceView(balance);

    pvEl.textContent = pvKwh.toFixed(1) + ' kWh';
    loadEl.textContent = loadKwh.toFixed(1) + ' kWh';
    var loadLabel = document.getElementById('load-daily-label');
    if (loadLabel) loadLabel.textContent = 'Erwarteter Verbrauch' + (loadDayKwh === null ? ' · Rest heute' : '');

    // Rest heute: green if positive, red if negative — via Aurora chart tokens
    // so the same hue maps the EPEX chart in both light and dark themes.
    surplusEl.textContent = balanceView.main;
    surplusEl.title = balanceView.title;
    surplusEl.style.color = balanceView.positive === null ? ''
      : balanceView.positive
        ? _aur('--chart-positive', '#39E06F')
        : _aur('--chart-negative', '#ff7b72');

    // Aurora text-dim / danger hues shared across all detail spans below
    var _dimColor = _aur('--chart-axis', '#5a6a8a');
    var _dangerColor = _aur('--chart-negative', '#ff7b72');

    // Detail lines
    if (detailEl) {
      var pvParts = ['Rest heute: ' + pvKwhRest.toFixed(1) + ' kWh'];
      if (pvKwhTomorrow > 0) pvParts.push('Morgen: ' + pvKwhTomorrow.toFixed(1) + ' kWh');
      detailEl.innerHTML = '<span class="leitstand-forecast-detail">' + pvParts.join(' · ') + '</span>';
      detailEl.firstChild.style.color = _dimColor;
      var nebel = nebelHint(forecastData.meta);
      if (nebel) {
        var nebelEl = document.createElement('div');
        nebelEl.className = 'leitstand-forecast-detail';
        nebelEl.id = 'pv-nebel-hint';
        nebelEl.textContent = nebel;
        nebelEl.style.color = _dimColor;
        detailEl.appendChild(nebelEl);
      }
      var correction = pvCorrectionHint(forecastData.meta);
      if (correction) {
        var correctionEl = document.createElement('div');
        correctionEl.className = 'leitstand-forecast-detail';
        correctionEl.id = 'pv-correction-hint';
        correctionEl.textContent = correction;
        correctionEl.style.color = _dimColor;
        detailEl.appendChild(correctionEl);
      }
    }

    // Load detail: warn if flat baseload
    if (loadDetailEl) {
      var hasTotalsLoad = !!(totals && totals.today && totals.today.loadKwh > 0);
      var loadHint = loadForecastHint(forecastData.meta, loadSlots);
      if (loadHint) {
        loadDetailEl.textContent = '';
        var hintEl = document.createElement('span');
        hintEl.className = 'leitstand-forecast-detail';
        hintEl.textContent = loadHint.text;
        hintEl.style.color = _dangerColor;
        loadDetailEl.appendChild(hintEl);
        if (loadHint.detail) {
          var hintDetailEl = document.createElement('div');
          hintDetailEl.className = 'leitstand-forecast-detail';
          hintDetailEl.textContent = loadHint.detail;
          hintDetailEl.style.color = _dimColor;
          loadDetailEl.appendChild(hintDetailEl);
        }
      } else if (!loadKnown && !hasTotalsLoad) {
        loadDetailEl.innerHTML = '<span class="leitstand-forecast-detail">'
          + (loadSlots.length ? '⚠ Load-Forecast reicht nicht bis Mitternacht' : '⚠ Kein Load-Forecast für heute') + '</span>';
        loadDetailEl.firstChild.style.color = _dangerColor;
      } else {
        var loadParts = ['Rest heute: ' + loadKwhRest.toFixed(1) + ' kWh'];
        if (loadKwhTomorrow > 0) loadParts.push('Morgen: ' + loadKwhTomorrow.toFixed(1) + ' kWh');
        loadDetailEl.innerHTML = '<span class="leitstand-forecast-detail">' + loadParts.join(' · ') + '</span>';
        loadDetailEl.firstChild.style.color = _dimColor;
      }
    }

    // Detail: ganzer Tag (klein), darunter Akku und Verfügbar
    if (surplusDetailEl) {
      surplusDetailEl.textContent = '';
      surplusDetailEl.title = balanceView.title;
      var lines = [balanceView.day, [balanceView.battery, balanceView.available].filter(Boolean).join(' · ')];
      lines.forEach(function (text) {
        if (!text) return;
        var line = document.createElement('div');
        line.className = 'leitstand-forecast-detail';
        line.textContent = text;
        line.style.color = _dimColor;
        surplusDetailEl.appendChild(line);
      });
    }
  }

  // PV-Forecast-Provider card (operator request 2026-06-21) — surfaces the
  // Settings Forecast-Inspector provider breakdown in the Leitstand: which PV
  // forecast providers feed (incl. pvlib), each one's day-peak (kW), how fresh it
  // is, and whether the inverse-MAE ensemble is active. Self-contained: own fetch
  // of /api/forecast/inspector/pv-providers (the merged /api/forecast does NOT
  // expose per-source series), own render, errors swallowed so it can never abort
  // the chart refresh cycle. Provider keys are server-defined (no user input).
  var FORECAST_PROVIDER_LABELS = {
    solcast: 'Solcast', pvlib: 'pvlib', pvnode: 'pvnode', vrm: 'VRM',
    forecast_solar: 'Forecast.Solar', open_meteo: 'Open-Meteo',
    'eos-akkudoktor': 'EOS', combined: 'Ensemble'
  };
  function forecastProviderAgeLabel(iso) {
    if (!iso) return '';
    var t = new Date(iso).getTime();
    if (!isFinite(t)) return '';
    var min = Math.max(0, Math.round((Date.now() - t) / 60000));
    if (min < 1) return 'gerade eben';
    if (min < 60) return 'vor ' + min + ' min';
    var h = Math.floor(min / 60);
    return 'vor ' + h + ' h' + (min % 60 ? ' ' + (min % 60) + ' min' : '');
  }
  // Expected PV energy (kWh) the provider predicts within [fromMs, toMs] — the
  // integral of power over time. Computed from the real Δt between consecutive
  // slots (robust to a provider's native resolution / a short horizon like
  // forecast_solar's 18h), with a guard so a large gap never inflates the sum.
  // Gezählt wird nur die Überlappung mit dem Fenster; peakW ebenso.
  function providerForecastWindow(slots, fromMs, toMs) {
    var s = (slots || []).slice().sort(function (a, b) { return new Date(a.ts_utc) - new Date(b.ts_utc); });
    var kwh = 0, peakW = 0, hit = false;
    for (var i = 0; i < s.length; i++) {
      var w = Number(s[i].power_w) || 0;
      var t = Date.parse(s[i].ts_utc);
      var dtH;
      if (i < s.length - 1) dtH = (new Date(s[i + 1].ts_utc) - new Date(s[i].ts_utc)) / 3600000;
      else if (i > 0) dtH = (new Date(s[i].ts_utc) - new Date(s[i - 1].ts_utc)) / 3600000;
      else dtH = 0.25;
      if (!isFinite(dtH) || dtH <= 0 || dtH > 1) dtH = 0.25;
      var ms = Math.min(t + dtH * 3600000, toMs) - Math.max(t, fromMs);
      if (!(ms > 0)) continue;
      hit = true;
      kwh += w * ms / 3600000 / 1000;
      if (w > peakW) peakW = w;
    }
    return { kwh: kwh, peakW: peakW, hit: hit };
  }
  function fpEsc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c];
    });
  }
  function fpPct(w) {
    var v = Math.round(Number(w) * 100);
    return isFinite(v) ? v + ' %' : '';
  }
  // Christin 19.11.2026: „nicht eingerichtet → nicht ins Ensemble“. Die Karte zählt als
  // Ensemble-Mitglieder nur, wer im aktuellen Lauf ein Gewicht hat (providerStatus/ensembleMembers
  // aus /api/forecast/inspector/pv-providers) — nicht jedes Modell mit Zeilen (vorher „6 Modelle“
  // inkl. 'combined' und alter Forecast.Solar-Zeilen, obwohl 4 im Ensemble waren). Dienste außerhalb
  // des Ensembles stehen gedimmt mit Grund da; nicht eingerichtete nur, wenn noch alte Zeilen da sind.
  // Pure (ohne DOM) → test/leitstand-forecast-providers.test.js.
  var FP_ACTIVE_STATUS = { member: 1, leaving: 1, single: 1 };
  var FP_STALE_DATA_STATUS = { not_configured: 1, not_applicable: 1 };
  function forecastProvidersView(j, nowMs) {
    var now = Number.isFinite(nowMs) ? nowMs : Date.now();
    var providers = (j && j.providers) || {};
    var status = (j && j.providerStatus) || {};
    var fetched = (j && j.oldestFetchedAt) || {};
    var weights = (j && j.ensembleWeights) || {};
    var keys = Object.keys(providers);
    Object.keys(status).forEach(function (k) {
      if (keys.indexOf(k) < 0 && status[k] && status[k].status !== 'not_configured') keys.push(k);
    });
    var rows = keys.map(function (key) {
      var slots = providers[key] || [];
      var st = status[key] || null;
      var code = st ? st.status : (key === 'combined' ? 'combined' : 'unknown');
      // Peak und Energie: die nächsten 24 h, auch wenn die Kurve weiter reicht.
      var day = providerForecastWindow(slots, now, now + 24 * 3600000);
      var ageMin = null;
      if (fetched[key]) {
        var t = new Date(fetched[key]).getTime();
        if (isFinite(t)) ageMin = Math.max(0, (now - t) / 60000);
      }
      var has = slots.length > 0;
      // Zeilen nicht eingerichteter / nicht verwendbarer Dienste sind Reste früherer Läufe — keine Werte zeigen.
      var showValues = has && !FP_STALE_DATA_STATUS[code];
      var active = code === 'combined' ? (has && !!(j && j.ensembleActive))
        : code === 'unknown' ? has
        : !!FP_ACTIVE_STATUS[code];
      var note = '';
      if (code === 'member') note = 'im Ensemble' + (st && st.weight != null ? ' · Gewicht ' + fpPct(st.weight) : '');
      else if (code === 'leaving' || code === 'single') note = (st && st.hint) || '';
      else if (code === 'not_configured') note = 'nicht eingerichtet' + (st && st.hint ? ' – ' + st.hint : '');
      else if (st) note = 'nicht im Ensemble' + (st.hint ? ' – ' + st.hint : '');
      var dot = !active || !has ? 'is-off' : (code === 'leaving' || (ageMin != null && ageMin > 180)) ? 'is-stale' : 'is-live';
      return {
        key: key,
        label: FORECAST_PROVIDER_LABELS[key] || (st && st.label) || key,
        status: code,
        active: active,
        peakKw: day.peakW / 1000,
        energyKwh: day.kwh,
        age: showValues ? fetched[key] : null,
        dot: dot,
        has: has,
        showValues: showValues,
        dayValues: showValues && day.hit,
        // Kurve im Forecast-Vergleich nur für Dienste, deren Daten noch gelten.
        showCurve: has && !FP_STALE_DATA_STATUS[code],
        note: note
      };
    });
    // Aktive zuerst (Ensemble-Zeile vorn), dann nach Tages-Peak.
    rows.sort(function (a, b) {
      return (b.active - a.active) || ((b.status === 'combined') - (a.status === 'combined')) || (b.showValues - a.showValues) || (b.peakKw - a.peakKw);
    });
    var memberCount = (j && j.meta && Number.isFinite(Number(j.meta.ensembleMemberCount)))
      ? Number(j.meta.ensembleMemberCount)
      : Object.keys(weights).filter(function (k) { return k !== 'combined' && Number(weights[k]) > 0; }).length;
    var ensembleText;
    if (j && j.ensembleActive) {
      ensembleText = 'Ensemble: aktiv · ' + memberCount + (memberCount === 1 ? ' Modell' : ' Modelle');
    } else {
      var single = rows.filter(function (r) { return r.status === 'single'; })[0];
      ensembleText = 'Ensemble: inaktiv' + (single ? ' · Quelle: ' + single.label : '');
    }
    var fb = j && j.modelFallback;
    var note = fb
      ? 'Gewählt ist „Nur ' + (FORECAST_PROVIDER_LABELS[fb.model] || fb.model) + '“, der Dienst ist aber nicht eingerichtet'
        + (fb.hint ? ' (' + fb.hint + ')' : '') + ' — DVhub rechnet mit den eingerichteten Diensten.'
      : '';
    return { rows: rows, ensembleText: ensembleText, ensembleActive: !!(j && j.ensembleActive), memberCount: memberCount, note: note };
  }
  if (typeof window !== 'undefined') window.DVhubLeitstand = Object.assign(window.DVhubLeitstand || {}, { forecastProvidersView: forecastProvidersView });

  // Anbieterkurven auf dasselbe Raster wie die übrigen Reihen.
  function applyProviderCurves(gridTs) {
    var dss = forecastCompChart && forecastCompChart.data && forecastCompChart.data.datasets;
    if (!dss) return;
    dss.forEach(function (ds, idx) {
      if (!ds.dvProvider) return;
      var pts = (lastProviderSlots[ds.dvProvider] || []).map(function (s) {
        return { x: new Date(s.ts_utc).getTime(), y: (Number(s.power_w) || 0) / 1000 };
      }).filter(function (pt) { return isFinite(pt.x); });
      ds.data = forecastResampleToGrid(pts, gridTs);
      // Hide the legend chip for a provider with no data (e.g. pvnode while
      // deactivated) so there's no dangling toggle. Only the chip — NOT
      // meta.hidden — so a user's manual show/hide toggle is never overridden.
      var legItem = document.querySelector('#forecastCompLegend [data-ds-index="' + idx + '"]');
      if (legItem) legItem.style.display = pts.length ? 'inline-flex' : 'none';
    });
  }

  function initForecastHorizonSelect() {
    var select = document.getElementById('forecastHorizonSelect');
    if (!select) return;
    select.value = forecastHorizon;
    select.addEventListener('change', function () {
      if (FORECAST_HORIZONS.indexOf(select.value) < 0) return;
      forecastHorizon = select.value;
      writeForecastHorizon(forecastHorizon);
      // Gezoomter Ausschnitt gehört zum alten Fenster.
      // Ohne Animation: sonst behält Chart.js die Linienpfade eines Zwischenbilds.
      if (forecastCompChart && forecastCompChart.resetZoom) forecastCompChart.resetZoom('none');
      if (lastForecastData) updateForecastComparisonChart(lastForecastData);
      renderForecastProviders();
    });
  }

  // Nur die jüngste Abfrage zählt: eine langsame ältere überschreibt nichts.
  var forecastProviderRequest = 0;
  function dropProviderCurves() {
    lastProviderSlots = {};
    if (lastForecastData) updateForecastComparisonChart(lastForecastData);
  }
  async function renderForecastProviders() {
    var body = document.getElementById('forecastProvidersBody');
    var ensEl = document.getElementById('forecastProvidersEnsemble');
    if (!body) return;
    var request = ++forecastProviderRequest;
    try {
      var range = forecastProviderQuery(Date.now());
      var qs = '?from=' + encodeURIComponent(new Date(range.from).toISOString())
        + '&to=' + encodeURIComponent(new Date(range.to).toISOString());
      var res = await apiFetch('/api/forecast/inspector/pv-providers' + qs);
      var j = (res && res.ok) ? await res.json() : null;
      if (request !== forecastProviderRequest) return;
      if (!j || !j.ok || !j.providers) {
        body.innerHTML = '<div class="forecast-providers-empty">Keine Provider-Daten verf&uuml;gbar.</div>';
        if (ensEl) { ensEl.textContent = ''; ensEl.classList.remove('is-active'); }
        dropProviderCurves();
        return;
      }
      var view = forecastProvidersView(j);
      var rows = view.rows;
      var headerRow = '<div class="fp-row fp-head">' +
        '<span></span><span class="fp-name">Provider</span>' +
        '<span class="fp-peak">Tages-Peak</span>' +
        '<span class="fp-energy">Energie</span>' +
        '<span class="fp-age">aktualisiert</span></div>';
      body.innerHTML = headerRow + rows.map(function (r) {
        return '<div class="fp-row' + (r.active ? '' : ' is-out') + '">' +
          '<span class="fp-dot ' + r.dot + '"></span>' +
          '<span class="fp-name">' + fpEsc(r.label) + (r.note ? '<span class="fp-note">' + fpEsc(r.note) + '</span>' : '') + '</span>' +
          '<span class="fp-peak">' + (r.dayValues ? r.peakKw.toFixed(1).replace('.', ',') + ' kW' : r.showValues ? 'nicht verfügbar' : '—') + '</span>' +
          '<span class="fp-energy">' + (r.dayValues ? r.energyKwh.toFixed(1).replace('.', ',') + ' kWh' : '—') + '</span>' +
          '<span class="fp-age">' + forecastProviderAgeLabel(r.age) + '</span>' +
          '</div>';
      }).join('') + (view.note ? '<div class="forecast-providers-empty">' + fpEsc(view.note) + '</div>' : '');
      if (ensEl) {
        ensEl.textContent = view.ensembleText;
        ensEl.classList.toggle('is-active', view.ensembleActive);
      }
      // Overlay the provider curves on the Forecast-Vergleich chart (operator
      // request 2026-06-21). Alte Zeilen nicht (mehr) eingerichteter Dienste
      // nicht als Kurve zeigen.
      var hidden = {};
      rows.forEach(function (r) { if (!r.showCurve) hidden[r.key] = true; });
      lastProviderSlots = {};
      FORECAST_PROVIDER_SERIES.forEach(function (ps) {
        lastProviderSlots[ps.key] = hidden[ps.key] ? [] : (j.providers[ps.key] || []);
      });
      // Ganzes Diagramm neu: „alles“ kann durch diese Reihen länger werden.
      if (lastForecastData) updateForecastComparisonChart(lastForecastData);
    } catch {
      if (request !== forecastProviderRequest) return;
      body.innerHTML = '<div class="forecast-providers-empty">Forecast-Provider nicht erreichbar.</div>';
      dropProviderCurves();
    }
  }

  // ---------------------------------------------------------------------------
  // DV-EOS day plan (operator request 2026-06-21) — the EOS optimiser's Fahrplan
  // for the full horizon: planned battery SoC trajectory (right axis) + PV
  // forecast + grid feed-in (left kW axis), plus the run's KPIs. Sourced from
  // /api/eos/plan (output.rows are 15-min slots): the plan DVhub already holds
  // (EOS monitor), no live EOS round trip and no forecast push (2026-10-03,
  // vorher /api/forecast/inspector/eos mit 6–15 s). Stays visible across an EOS
  // restart. Distinct from the existing optimizerPlanCard, which charts the
  // DVhub /api/optimizer run.
  // ---------------------------------------------------------------------------
  var eosPlanChart = null;

  // Plan-Zeilen → Chart-Punkte. Wh je Slot → mittlere kW des Slots:
  // Wh / (slotMin/60 h) / 1000. Ein fehlender Wert (null) bleibt eine Lücke statt
  // 0 kW bzw. 0 % (spanGaps:false). Netzbezug und Last (Issue #27, 26.10.2026)
  // zeigen den geplanten Lastgang neben PV, Einspeisung und Akku-SoC.
  function eosPlanSeries(output) {
    var rows = (output && Array.isArray(output.rows)) ? output.rows : [];
    var slotMin = Number(output && output.slotMinutes) || 15;
    function n(v) { return (v === null || v === undefined || v === '' || !isFinite(Number(v))) ? null : Number(v); }
    // share: Anteil des angebrochenen ersten Slots, für den die Netzflüsse gelten (OHMRAKEL42).
    function kw(wh, share) { var v = n(wh); return v === null ? null : v / (slotMin / 60) / (share || 1) / 1000; }
    var out = { soc: [], pv: [], feed: [], import: [], load: [] };
    for (var i = 0; i < rows.length; i++) {
      var r = rows[i];
      var x = new Date(r.ts_utc).getTime();
      if (!isFinite(x)) continue;
      out.soc.push({ x: x, y: n(r.socPct) });
      out.pv.push({ x: x, y: kw(r.pvWh) });
      out.feed.push({ x: x, y: kw(r.gridFeedinWh, r.slotFraction) });
      out.import.push({ x: x, y: kw(r.gridConsumptionWh, r.slotFraction) });
      out.load.push({ x: x, y: kw(r.loadWh) });
    }
    return out;
  }

  // Achsenmarken des EOS-Fahrplans: bis 40 h alle 3 h ab der nächsten vollen
  // Stunde; mehrtägig (Steuerzeitraum bis in die Preisprognose) alle 6 bzw.
  // 12 h ab Ortsmitternacht, damit jede Mitternacht eine Marke (mit Datum)
  // bekommt (Codex 27983aca). setHours rechnet in Ortszeit, Zeitumstellung inklusive.
  function eosPlanTicks(min, max) {
    var span = max - min;
    var stepH = span > 72 * 3600000 ? 12 : span > 40 * 3600000 ? 6 : 3;
    var d = new Date(min);
    if (stepH === 3) {
      d.setMinutes(0, 0, 0);
      if (d.getTime() < min) d.setHours(d.getHours() + 1);
    } else {
      d.setHours(0, 0, 0, 0);
    }
    var ticks = [];
    for (var guard = 0; d.getTime() <= max && guard < 500; guard += 1) {
      if (d.getTime() >= min) ticks.push({ value: d.getTime() });
      d.setHours(d.getHours() + stepH);
    }
    return ticks;
  }

  async function fetchEosPlan() {
    try {
      // Bis 8 Tage à 96 Slots: Steuerzeitraum „bis in die Preisprognose“ (bis
      // 120 h = 480 Zeilen) passt nicht in den Standard von 300 (Codex 27983aca).
      var res = await apiFetch('/api/eos/plan?rows=768');
      if (res && res.ok) return await res.json();
      return (res && res.status === 403) ? await eosPlanDenied(res) : null;
    } catch { return null; }
  }
  // Issue #60: Pro-Sperre merken. Ist EOS ohnehin aus, ist die Lizenz nicht der
  // Grund — dann bleibt es beim gewohnten „Kein EOS-Fahrplan verfügbar“.
  async function eosPlanDenied(res) {
    var body = await res.json();
    if (!body || body.error !== 'pro_required') return null;
    try {
      var st = await apiFetch('/api/eos/status');
      if (st && st.ok && (await st.json()).enabled === false) return null;
    } catch { /* Status nicht abrufbar: Sperre trotzdem nennen */ }
    return { available: false, proDenied: body };
  }
  // EOS-Rechendienst (Fernbetrieb): Status, letzter Lauf und EOS-Hinweise aus
  // eos.remote (/api/eos/plan). Nur textContent — Texte stammen vom Dienst.
  var EOS_REMOTE_ERRORS = {
    service_unreachable: 'Rechendienst nicht erreichbar',
    service_timeout: 'kein Ergebnis innerhalb der Wartezeit',
    service_error: 'Fehler beim Rechendienst',
    quota_exceeded: 'Kontingent für diese Stunde erschöpft',
    licence_missing: 'keine aktive, an diese Box gebundene Pro-Lizenz',
    licence_rejected: 'Lizenz vom Rechendienst abgelehnt',
    enroll_rejected: 'Anmeldung beim Rechendienst abgelehnt',
    no_endpoint: 'keine Adresse des Rechendienstes eingestellt',
    no_solution: 'EOS fand keine Lösung',
    invalid_payload: 'Auftrag vom Rechendienst abgelehnt',
    deadline_passed: 'Auftrag kam nicht rechtzeitig an die Reihe'
  };
  var EOS_REMOTE_PHASES = {
    idle: 'bereit', starting: 'startet', enrolling: 'meldet sich an', submitting: 'sendet Auftrag',
    queued: 'Auftrag wartet', running: 'rechnet', receiving: 'holt Ergebnis'
  };
  function eosRemoteTime(iso) {
    var d = iso ? new Date(iso) : null;
    return d && !isNaN(d.getTime()) ? d.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' }) : '—';
  }
  function renderEosRemoteInfo(remote) {
    var box = document.getElementById('eosRemoteInfo');
    if (!box) return;
    if (!remote) { box.hidden = true; return; }
    box.hidden = false;
    var statusEl = document.getElementById('eosRemoteStatus');
    var runEl = document.getElementById('eosRemoteRun');
    var warnEl = document.getElementById('eosRemoteWarnings');
    var err = remote.lastError;
    var status = 'Status: ' + (EOS_REMOTE_PHASES[remote.phase] || remote.phase || '—');
    if (remote.phase === 'queued' && remote.queuePosition) status += ' (Platz ' + remote.queuePosition + ')';
    var cls = '';
    if (err && remote.fallback === 'local') {
      status = 'Rechendienst: ' + (EOS_REMOTE_ERRORS[err.code] || err.code) + ' — diesmal lokal gerechnet';
      cls = 'is-warn';
    } else if (err) {
      status = '⚠ ' + (EOS_REMOTE_ERRORS[err.code] || err.code) + ' (' + eosRemoteTime(err.at) + ')'
        + (remote.usingLastPlan ? ' — letzter Plan bleibt aktiv' : ' — noch kein Plan');
      cls = remote.usingLastPlan ? 'is-warn' : 'is-error';
    }
    if (statusEl) { statusEl.textContent = status; statusEl.className = 'eos-remote-status' + (cls ? ' ' + cls : ''); }
    var d = remote.diagnostics || {};
    var parts = ['Letzter Lauf: ' + eosRemoteTime(remote.lastOkAt)];
    var ms = Number(d.runMs || remote.lastRunMs);
    if (ms > 0) parts.push(Math.round(ms / 1000) + ' s');
    if (d.workers) parts.push(d.workers + ' Rechenprozesse');
    if (d.eosVersion || remote.eosVersion) parts.push('EOS ' + (d.eosVersion || remote.eosVersion));
    var net = d.costs && typeof d.costs.netAmt === 'number' ? d.costs.netAmt : null;
    if (net !== null) parts.push('Saldo ' + net.toLocaleString('de-DE', { minimumFractionDigits: 2, maximumFractionDigits: 2 }) + ' €');
    if (runEl) runEl.textContent = parts.join(' · ');
    if (warnEl) {
      while (warnEl.firstChild) warnEl.removeChild(warnEl.firstChild);
      var ws = Array.isArray(d.warnings) ? d.warnings.slice(0, 5) : [];
      for (var i = 0; i < ws.length; i++) {
        var li = document.createElement('li');
        li.textContent = 'EOS: ' + String(ws[i]);
        warnEl.appendChild(li);
      }
    }
  }

  // Hinweis bei langen Läufen (runHint aus /api/eos/plan): nur Text, nichts
  // wird umgestellt.
  function renderEosRunHint(eos) {
    var el = document.getElementById('eosPlanHint');
    if (!el) return;
    var text = eos && eos.runHint && eos.runHint.text ? String(eos.runHint.text) : '';
    // OHMRAKEL42 (Beta): gesperrte Läufe (mit Feldnamen) und nicht abbildbare Werte zuerst.
    if (eos && eos.ohmNotice && eos.ohmNotice.text) text = String(eos.ohmNotice.text) + (text ? ' ' + text : '');
    el.textContent = text;
    el.hidden = !text;
  }

  // Preisschwanz (1.0.11): Zeile unter dem EOS-Fahrplan — wie weit EOS
  // vorausschaut, woher die Preise hinter den festen Börsenpreisen kommen und,
  // ohne Prognose, seit wann sie fehlt. Nur textContent.
  var EOS_LIMITED_BY = { pv: 'PV-Prognose', load: 'Verbrauchsprognose', prices: 'Preisprognose', prediction: 'eingestellten Prognosehorizont', tail: 'Schwanzlänge (Prognosehorizont)' };
  var EOS_TAIL_OFF = {
    zone: 'Preisprognose gibt es nur für die Preiszone DE-LU — EOS plant bis zum Ende der festen Börsenpreise.',
    source_public: 'Preisprognose aus (Preisquelle „Öffentlich“) — EOS plant bis zum Ende der festen Börsenpreise. Einschaltbar unter Einstellungen → EPEX → „Preisprognose von dvhub.online“.',
    switched_off: 'Preisprognose ausgeschaltet — EOS plant bis zum Ende der festen Börsenpreise (Einstellungen → EPEX → „Preisprognose von dvhub.online“).',
    prices_off: 'Börsenpreise sind abgeschaltet.'
  };
  function eosTailTime(iso) {
    var d = iso ? new Date(iso) : null;
    return d && !isNaN(d.getTime()) ? d.toLocaleString('de-DE', { weekday: 'short', day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' }) : '—';
  }
  function eosPriceTailText(tail) {
    if (!tail) return { text: '', warn: false };
    var look = tail.lookahead || null;
    var reach = look && look.until
      ? 'EOS schaut voraus bis ' + eosTailTime(look.until) + (look.limitedBy && look.limitedBy !== 'prediction' && look.limitedBy !== 'tail' && EOS_LIMITED_BY[look.limitedBy] ? ' (begrenzt durch ' + EOS_LIMITED_BY[look.limitedBy] + ')' : '')
      : '';
    if (tail.used) {
      var src = 'Preise ab ' + eosTailTime(tail.from) + ': Prognose dvhub.online, Stand ' + eosTailTime(tail.issuedAt)
        + (tail.status === 'cached' ? ' (gespeichert, neue nicht abrufbar)' : '');
      return { text: [reach, src].filter(Boolean).join(' · '), warn: tail.status === 'cached' };
    }
    if (tail.status === 'off') return { text: EOS_TAIL_OFF[tail.reason] || '', warn: false };
    if (tail.status === 'unavailable') {
      return {
        text: 'Preisprognose nicht verfügbar' + (tail.unavailableSince ? ' seit ' + eosTailTime(tail.unavailableSince) : '')
          + ' — EOS plant nur bis zum Ende der festen Börsenpreise' + (tail.realUntil ? ' (' + eosTailTime(tail.realUntil) + ')' : '') + '.',
        warn: true
      };
    }
    return { text: reach, warn: false };
  }
  function renderEosPriceTail(eos) {
    var el = document.getElementById('eosPriceTail');
    if (!el) return;
    var r = eosPriceTailText(eos && eos.priceTail);
    el.textContent = r.text;
    el.hidden = !r.text;
    el.className = 'eos-price-tail' + (r.warn ? ' is-warn' : '');
  }
  // Hinweis „mit der Preisprognose Tage im Voraus planen“ (1.0.11,
  // /api/eos/plan horizonHint): Text vom Server, nur textContent.
  function eosHorizonHintText(hint) {
    if (!hint || !hint.text) return { text: '', warn: false };
    return { text: String(hint.text), warn: hint.slow === true };
  }
  function renderEosHorizonHint(eos) {
    var el = document.getElementById('eosHorizonHint');
    if (!el) return;
    var r = eosHorizonHintText(eos && eos.horizonHint);
    el.textContent = r.text;
    el.hidden = !r.text;
    el.className = 'eos-horizon-hint' + (r.warn ? ' is-warn' : '');
  }
  if (typeof window !== 'undefined') window.DVhubLeitstand = Object.assign(window.DVhubLeitstand || {}, { eosPriceTailText: eosPriceTailText, eosHorizonHintText: eosHorizonHintText, fetchEosPlan: fetchEosPlan, renderEosPlanChart: renderEosPlanChart });

  function renderEosPlanChart(eos) {
    renderEosRemoteInfo(eos && eos.remote ? eos.remote : null);
    renderEosPriceTail(eos);
    renderEosHorizonHint(eos);
    var canvas = document.getElementById('eosPlanChart');
    var skeleton = document.getElementById('eosPlanSkeleton');
    var subtitle = document.getElementById('eosPlanSubtitle');
    var kpiEl = document.getElementById('eosPlanKpis');
    if (!canvas || typeof Chart === 'undefined') return;

    var output = eos && eos.output;
    var rows = (output && Array.isArray(output.rows)) ? output.rows : [];
    if (!eos || eos.available === false || rows.length === 0) {
      // Kein Plan: ein früher gezeichnetes Diagramm entfernen, sonst stünde die
      // Meldung über einem alten Fahrplan.
      if (eosPlanChart) { eosPlanChart.destroy(); eosPlanChart = null; }
      if (skeleton) {
        skeleton.style.display = '';
        var eosReasonText = {
          eos_not_answering: 'EOS antwortet gerade nicht — der Fahrplan erscheint nach dem nächsten Lauf.',
          eos_off: 'EOS ist ausgeschaltet.'
        };
        var denied = eos && eos.proDenied && window.DVhubCommon
          ? window.DVhubCommon.proDeniedText(eos.proDenied, 'Der EOS-Fahrplan') : null;
        skeleton.textContent = denied ? denied.text + ' '
          : (eos && eos.reason)
            ? (eosReasonText[eos.reason] || ('Kein EOS-Fahrplan: ' + eos.reason))
            : 'Kein EOS-Fahrplan verfügbar';
        // Text mit Link darf umbrechen (Handy): keine 200px-Zeilenhöhe.
        if (denied) {
          var link = document.createElement('a');
          link.href = '/settings.html#license';
          link.textContent = denied.linkLabel;
          link.style.color = _aur('--accent', '#34dbff');
          link.style.textDecoration = 'underline';
          skeleton.append(link);
        }
        // Die Fläche ist ein Flex-Kasten ohne Zeigerereignisse (.chart-skeleton).
        skeleton.style.lineHeight = denied ? '1.6' : '200px';
        skeleton.style.flexDirection = denied ? 'column' : '';
        skeleton.style.padding = denied ? '0 16px' : '';
        skeleton.style.pointerEvents = denied ? 'auto' : '';
        skeleton.style.textAlign = 'center';
        skeleton.style.color = _aur('--chart-axis', '#5a6a8a');
        skeleton.style.fontSize = '0.85rem';
        skeleton.style.animation = 'none';
      }
      if (kpiEl) kpiEl.textContent = '';
      renderEosRunHint(eos);
      return;
    }
    if (skeleton) skeleton.style.display = 'none';
    renderEosRunHint(eos);

    var series = eosPlanSeries(output);
    var socPts = series.soc;

    var datasets = [
      { label: 'PV-Prognose', data: series.pv, yAxisID: 'kw',
        borderColor: _aur('--yellow', '#e3b341'), backgroundColor: _aurA('--yellow', 0.12, 'rgba(227,179,65,.12)'),
        borderWidth: 1.2, pointRadius: 0, tension: 0, fill: true, spanGaps: false },
      { label: 'Last (geplant)', data: series.load, yAxisID: 'kw',
        borderColor: _aur('--blue', '#58a6ff'), backgroundColor: 'transparent',
        borderWidth: 1.4, borderDash: [4, 3], pointRadius: 0, tension: 0, fill: false, spanGaps: false },
      { label: 'Netz-Einspeisung', data: series.feed, yAxisID: 'kw',
        borderColor: _aur('--pink', '#ff7ac6'), backgroundColor: 'transparent',
        borderWidth: 1.2, borderDash: [3, 3], pointRadius: 0, tension: 0, fill: false, spanGaps: false },
      { label: 'Netzbezug', data: series.import, yAxisID: 'kw',
        borderColor: _aur('--red', '#ff5d5d'), backgroundColor: _aurA('--red', 0.10, 'rgba(255,93,93,.10)'),
        borderWidth: 1.4, pointRadius: 0, tension: 0, fill: true, spanGaps: false },
      { label: 'Akku-SoC', data: socPts, yAxisID: 'soc',
        borderColor: _aur('--green', '#39E06F'), backgroundColor: 'transparent',
        borderWidth: 2.4, pointRadius: 0, tension: 0.1, fill: false, spanGaps: false }
    ];

    var xmin = socPts.length ? socPts[0].x : Date.now();
    var xmax = socPts.length ? socPts[socPts.length - 1].x : (Date.now() + 24 * 3600000);
    var nowMs = Date.now();

    var options = JSON.parse(JSON.stringify(getChartDefaults()));
    options.scales = {
      x: {
        type: 'linear', min: xmin, max: xmax,
        grid: { color: _aur('--chart-grid', 'rgba(90,106,138,0.15)') },
        afterBuildTicks: function (axis) { axis.ticks = eosPlanTicks(axis.min, axis.max); },
        ticks: { maxRotation: 0, color: _aur('--chart-axis', '#5a6a8a'), font: { family: 'JetBrains Mono', size: 10 },
          callback: function (v) {
            var d = new Date(v);
            // Über 40 h: Mitternacht mit Wochentag, sonst nur die Uhrzeit.
            if (xmax - xmin > 40 * 3600000 && d.getHours() === 0) return d.toLocaleDateString('de-DE', { weekday: 'short', day: '2-digit', month: '2-digit' });
            return d.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' });
          } }
      },
      kw: {
        position: 'left', beginAtZero: true,
        grid: { color: _aur('--chart-grid', 'rgba(90,106,138,0.15)') },
        ticks: { color: _aur('--chart-axis', '#5a6a8a'), font: { family: 'JetBrains Mono', size: 9 } },
        title: { display: true, text: 'kW', color: _aur('--chart-axis', '#5a6a8a'), font: { size: 10 } }
      },
      soc: {
        position: 'right', min: 0, max: 100,
        grid: { drawOnChartArea: false },
        ticks: { color: _aur('--green', '#39E06F'), font: { family: 'JetBrains Mono', size: 9 }, callback: function (v) { return v + ' %'; } },
        title: { display: true, text: 'Akku-SoC', color: _aur('--green', '#39E06F'), font: { size: 10 } }
      }
    };
    options.plugins.tooltip.callbacks = {
      label: function (ctx) {
        var soc = ctx.dataset.yAxisID === 'soc';
        return ctx.dataset.label + ': ' + (ctx.parsed.y != null ? ctx.parsed.y.toFixed(soc ? 0 : 2) : '--') + (soc ? ' %' : ' kW');
      },
      title: function (items) { return items.length ? new Date(items[0].parsed.x).toLocaleString('de-DE', { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' }) : ''; }
    };
    options.plugins.annotation = {
      annotations: { nowLine: {
        type: 'line', xMin: nowMs, xMax: nowMs,
        borderColor: _aurA('--chart-now', 0.8, 'rgba(255,165,0,0.8)'), borderWidth: 2, borderDash: [6, 3],
        label: { display: true, content: 'jetzt', position: 'start',
          backgroundColor: _aurA('--chart-now', 0.7, 'rgba(255,165,0,0.7)'), color: _aur('--text', '#fff'), font: { size: 11 } }
      } }
    };
    // E-Auto-Frist (1.0.10): Plan reicht bis zur Abfahrt in geschätzte Preise
    // (/api/eos/plan control.estimatedFrom) — den Bereich sichtbar abheben.
    var estFromMs = eos.control && eos.control.estimatedFrom ? new Date(eos.control.estimatedFrom).getTime() : NaN;
    if (isFinite(estFromMs) && estFromMs < xmax) {
      options.plugins.annotation.annotations.estimatedPrices = {
        type: 'box', xMin: Math.max(estFromMs, xmin), xMax: xmax,
        backgroundColor: _aurA('--text-dim', 0.10, 'rgba(140,150,170,0.10)'), borderWidth: 0,
        label: { display: true, content: 'Preisprognose', position: { x: 'start', y: 'start' },
          color: _aur('--text-2', '#8b95a8'), font: { size: 10 } }
      };
    }

    var config = { type: 'line', data: { datasets: datasets }, options: options };
    if (eosPlanChart) {
      eosPlanChart.data = config.data;
      eosPlanChart.options = config.options;
      eosPlanChart.update('none');
    } else {
      eosPlanChart = new Chart(canvas, config);
      enableZoomReset(eosPlanChart);
    }

    var kpis = output.kpis || {};
    if (kpiEl) {
      var rev = Number(kpis.totalRevenuesAmt), cost = Number(kpis.totalCostsAmt), lossKwh = Number(kpis.totalLossesWh) / 1000;
      var parts = [];
      if (isFinite(rev)) parts.push('Erlös ' + rev.toFixed(2).replace('.', ',') + ' €');
      if (isFinite(cost) && cost > 0.005) parts.push('Kosten ' + cost.toFixed(2).replace('.', ',') + ' €');
      if (isFinite(lossKwh)) parts.push('Verluste ' + lossKwh.toFixed(1).replace('.', ',') + ' kWh');
      // Mittlere Laufdauer der letzten EOS-Läufe (eos-run-trigger.js).
      var avgS = eos.run && Number(eos.run.avgDurationS);
      if (avgS > 0) parts.push('Laufzeit Ø ' + (avgS < 120 ? Math.round(avgS) + ' s' : (avgS / 60).toFixed(1).replace('.', ',') + ' min'));
      kpiEl.textContent = parts.join('  ·  ');
    }
    if (subtitle && output.validFrom && output.validUntil) {
      var fmtHm = function (d) { return new Date(d).toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit' }); };
      var multiDay = new Date(output.validUntil).getTime() - new Date(output.validFrom).getTime() > 24 * 3600000;
      var text = fmtHm(output.validFrom) + ' → ' + (multiDay ? eosTailTime(output.validUntil) : fmtHm(output.validUntil)) + ' · ' + (Number(output.slotMinutes) || 15) + '-Min';
      if (output.generatedAt) text += ' · gerechnet ' + fmtHm(output.generatedAt);
      // Steuerzeitraum bis zur Abfahrt des E-Autos in geschätzte Preise (1.0.10).
      var ctl = eos.control;
      if (ctl && ctl.reason === 'ev_deadline' && ctl.estimatedFrom) {
        var depText = ctl.deadline && ctl.deadline.at ? ' ' + fmtHm(ctl.deadline.at) : '';
        text += (ctl.deadlineCovered === false ? ' · Richtung Abfahrt E-Auto' + depText + ' (nicht ganz erreicht)' : ' · bis Abfahrt E-Auto' + depText)
          + ', ab ' + fmtHm(ctl.estimatedFrom) + ' Preisprognose';
      } else if (ctl && ctl.reason === 'price_forecast' && ctl.estimatedFrom) {
        // Steuerzeitraum bis in die Preisprognose (1.0.11): umgesetzt wird nur der Teil mit festen Preisen.
        text += ' · bis in die Preisprognose (ab ' + eosTailTime(ctl.estimatedFrom) + ', nur Vorschau)';
      }
      // Nach einem EOS-Neustart bleibt der letzte Plan sichtbar, bis EOS neu gerechnet hat.
      if (eos.plan && eos.plan.current === false) text += ' · EOS rechnet neu';
      subtitle.textContent = text;
    }
  }

  async function refreshAllCharts() {
    var results = await Promise.allSettled([
      fetchForecastData(),
      fetchOptimizerData(),
      fetchOptimizerPlan(),
      fetchStatusData(),
      fetchEosPlan()
    ]);

    var forecastData = results[0].status === 'fulfilled' ? results[0].value : null;
    var optimizerPlan = results[2].status === 'fulfilled' ? results[2].value : null;
    var statusData = results[3].status === 'fulfilled' ? results[3].value : null;
    var eosPlan = results[4].status === 'fulfilled' ? results[4].value : null;

    // Plan 09-04: each chart render is wrapped in DVhubCommon.safeRender so a
    // throw in ONE chart does NOT abort the sibling charts in the same refresh
    // cycle. safeRender is a defensive sibling-isolation layer — Promise.allSettled
    // above already isolates the FETCHES; this isolates the RENDERS.
    var sr = (window.DVhubCommon && window.DVhubCommon.safeRender) || function (_, fn) { try { fn(); } catch (e) { console.error('[leitstand-chart-fallback]', _, e); } };

    sr('leitstand.forecast-summary', function () { updateForecastSummary(forecastData, statusData); });
    sr('leitstand.forecast-providers', function () { renderForecastProviders(); });
    sr('leitstand.eos-plan', function () { renderEosPlanChart(eosPlan); });
    // „Laut EOS-Plan“ unter dem Preis-Chart (eos-plan-summary.js) nutzt denselben
    // Plan — kein zweiter Abruf; null = nicht abrufbar → „Kein EOS-Plan“.
    sr('leitstand.eos-plan-summary', function () {
      if (window.DVhubEosPlanSummary) window.DVhubEosPlanSummary.render({ plan: eosPlan && eosPlan.proDenied ? null : eosPlan });
    });
    // PV-Prognose vs. Ist Chart: merged into the Forecast-Vergleich chart below
    // (Ist + Last-Prognose are now both there) — keeping the call would draw
    // duplicate datasets in a removed canvas anyway.
    // Gantt timeline removed in Aurora 09.1-04 follow-up — the Optimizer Schedule
    // table already shows the schedule by time, more legibly than a 3-row gantt.
    // Savings card removed 2026-06-12 (duplicate of the "Kosten heute" rail card).
    sr('leitstand.badges', function () { updateBadges(); });

    if (forecastData) sr('leitstand.forecast-comparison', function () { updateForecastComparisonChart(forecastData); });

    // Optimizer-Plan chart (Phase 05 follow-up)
    sr('leitstand.optimizer-plan', function () { renderOptimizerPlanChart(optimizerPlan); });
  }

  // ---------------------------------------------------------------------------
  // Init on DOMContentLoaded
  // ---------------------------------------------------------------------------
  function init() {
    initOverlayToggle();
    initForecastComparisonChart();
    initForecastHorizonSelect();
    refreshAllCharts();
    setInterval(refreshAllCharts, REFRESH_MS);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
