(function () {
  const STORAGE_KEY = 'dvhub.apiToken';
  const LEGACY_STORAGE_KEY = ['plex', 'lite.apiToken'].join('');

  // Token persistence (operator decision, Christin 2026-06-27): the API token is
  // stored in localStorage so it SURVIVES closing the tab/browser. Otherwise an
  // operator who set the box up via the onboarding wizard would be silently
  // logged out — and locked out of Settings under lanTrust='restricted' — the
  // next time they reopen the page, with no way to recover the token (the
  // onboarding does not re-run once setupCompleted=true, and the config payload
  // only ever returns the token redacted). Only an explicit "clear site data"
  // removes it now. Tradeoff vs. the earlier sessionStorage hardening:
  // localStorage is readable by any script on the origin, so this leans on the
  // app's strict CSP (no 'unsafe-inline', no third-party scripts) to keep XSS
  // exfiltration off the table. The token can be viewed/copied any time from
  // Settings → Zugang.
  function tokenStore() {
    try { return window.localStorage; } catch { return null; }
  }

  function migrateLegacyToken() {
    // One-time migration into the canonical localStorage slot from the previous
    // sessionStorage home (XSS-era) and the very-old localStorage "plexlite" key.
    try {
      const store = tokenStore();
      if (store && store.getItem(STORAGE_KEY)) return store.getItem(STORAGE_KEY);
      let legacy = '';
      try { legacy = window.sessionStorage.getItem(STORAGE_KEY) || ''; } catch { /* ignore */ }
      if (!legacy) {
        try { legacy = window.localStorage.getItem(LEGACY_STORAGE_KEY) || ''; } catch { /* ignore */ }
      }
      if (legacy && store) store.setItem(STORAGE_KEY, legacy);
      // Clear the old sessionStorage + legacy localStorage homes so a stale value
      // never shadows the canonical token.
      try { window.sessionStorage.removeItem(STORAGE_KEY); } catch { /* ignore */ }
      try { window.localStorage.removeItem(LEGACY_STORAGE_KEY); } catch { /* ignore */ }
      return legacy;
    } catch {
      return '';
    }
  }

  // Nimmt der Browser nichts an (Speicher gesperrt oder voll), gilt das Token wenigstens bis zum Verlassen der Seite –
  // sonst wäre man direkt nach „Token neu erzeugen“ ausgesperrt.
  let unsavedToken = '';

  function getStoredApiToken() {
    if (unsavedToken) return unsavedToken;
    try {
      const store = tokenStore();
      const fromStore = store ? store.getItem(STORAGE_KEY) : null;
      return fromStore || migrateLegacyToken() || '';
    } catch {
      return '';
    }
  }

  function setStoredApiToken(token) {
    unsavedToken = '';
    try {
      const store = tokenStore();
      if (!store) { unsavedToken = token || ''; return; }
      if (token) store.setItem(STORAGE_KEY, token);
      else store.removeItem(STORAGE_KEY);
      // Keep the old sessionStorage home cleared so a stale value never shadows
      // the canonical localStorage token.
      try { window.sessionStorage.removeItem(STORAGE_KEY); } catch { /* ignore */ }
    } catch {
      unsavedToken = token || '';
    }
  }

  /**
   * In die Zwischenablage kopieren. Über http im Heimnetz gibt es `navigator.clipboard` nicht, dann geht es über ein
   * Hilfsfeld. `true` nur, wenn wirklich kopiert wurde.
   * @returns {Promise<boolean>}
   */
  async function copyText(text) {
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch { /* verboten: Hilfsfeld versuchen */ }
    let field = null;
    try {
      field = document.createElement('textarea');
      field.value = text;
      field.setAttribute('readonly', '');
      field.style.position = 'fixed';
      field.style.opacity = '0';
      document.body.appendChild(field);
      field.select();
      return document.execCommand('copy') === true;
    } catch {
      return false;
    } finally {
      field?.remove();
    }
  }

  function syncTokenFromUrl() {
    const url = new URL(window.location.href);
    const token = url.searchParams.get('token');
    if (!token) return;
    // Plan 08-03 Task 3: persist the token BEFORE we rewrite the URL so a
    // navigation/race can never lose the value.
    setStoredApiToken(token);
    url.searchParams.delete('token');
    // Defensive: also strip `token=` from any hash fragment that might carry it.
    if (url.hash && url.hash.includes('token=')) {
      const hashParts = url.hash.replace(/^#/, '').split('&').filter((p) => !/^token=/.test(p));
      url.hash = hashParts.length ? '#' + hashParts.join('&') : '';
    }
    try {
      const rewritten = url.pathname + (url.search || '') + (url.hash || '');
      window.history.replaceState(null, '', rewritten);
    } catch (err) {
      // history API may be unavailable in some embedded contexts (file://, sandboxed iframe)
      console.warn('[syncTokenFromUrl] history.replaceState failed', err);
    }
  }

  // Das Token gehört nie in eine Adresse (Verlauf, Downloadliste, Protokolle): Es reist nur im Authorization-Kopf
  // (apiFetch, tokenFetch), auch bei Downloads.
  function buildApiUrl(path) {
    return new URL(path, window.location.origin).toString();
  }

  // T-0423: jede API-Antwort an Beobachter (build-watch.js) — die Kopfzeile
  // x-dvhub-build verrät nach einem Update die neue Oberflächen-Version, ein
  // erfolgreicher Schreibaufruf heißt „gespeichert“. So reichen die
  // vorhandenen Status-Abfragen jeder Seite, kein eigener Dauer-Poll.
  const apiResponseObservers = [];
  function onApiResponse(fn) {
    if (typeof fn === 'function') apiResponseObservers.push(fn);
  }
  function notifyApiResponse(path, method, response) {
    if (!apiResponseObservers.length) return;
    let build = null;
    try { build = response.headers.get('x-dvhub-build'); } catch { /* ignore */ }
    const info = { build, ok: response.ok, status: response.status, url: String(path), write: method !== 'GET' && method !== 'HEAD' };
    for (const fn of apiResponseObservers) {
      try { fn(info); } catch (err) { console.debug('[apiFetch] observer failed', err); }
    }
  }

  async function apiFetch(path, options = {}) {
    return sendApi(path, options, false);
  }

  // quiet401: tokenFetch fragt selbst nach dem Token, die allgemeine Meldung
  // „Zugriff abgelehnt“ käme sonst zusätzlich.
  async function sendApi(path, options, quiet401) {
    const headers = new Headers(options.headers || {});
    const token = getStoredApiToken();
    if (token && !headers.has('authorization')) headers.set('authorization', `Bearer ${token}`);
    const response = await fetch(path, { ...options, headers });
    if (response.status === 401 && !quiet401) {
      window.dispatchEvent(new CustomEvent('dvhub:unauthorized'));
    }
    notifyApiResponse(path, String(options.method || 'GET').toUpperCase(), response);
    return response;
  }

  // Zugriff ganz abgelehnt: Die Einstellungen fragen beim Öffnen nach dem Token (tokenFetch).
  const ACCESS_DENIED = 'Zugriff abgelehnt: Diesem Browser fehlt das API-Token dieser DVhub-Box, oder es stimmt nicht mehr. '
    + 'Öffne die Einstellungen, dort fragt DVhub danach.';

  const TOKEN_WRONG = 'Das eingegebene API-Token stimmt nicht. Es wurde nichts ausgeführt.';

  /** Satz der Box, wenn das API-Token fehlt oder nicht stimmt, sonst null. */
  function tokenErrorText(body) {
    const b = body || {};
    if (b.error !== 'token_required' && b.error !== 'api_token_not_configured') return null;
    return b.detail || 'Dafür ist das API-Token dieser DVhub-Box nötig.';
  }

  /**
   * Wie apiFetch, für Aufrufe, die auch im Heimnetz das API-Token brauchen
   * (Sicherung mit Geheimnissen, Datenbank, VPN-Profil, Token, Sicherungsziel).
   * Fehlt es oder stimmt das gespeicherte nicht, fragt die Seite EINMAL danach
   * und wiederholt den Aufruf. Gemerkt wird nur ein Token, das die Box annimmt.
   * @param {string|function(object): string} action  was der Nutzer gerade tut
   */
  async function tokenFetch(path, options = {}, action = 'Diese Aktion') {
    const first = await sendApi(path, options, true);
    if (first.status !== 401) return first;
    const body = await first.json().catch(() => ({}));
    const answer = (b) => ({ ok: false, status: 401, headers: first.headers, json: async () => b });
    // „unauthorized“: Die Box verlangt das Token für jeden Zugriff (nicht im Heimnetz oder Zugriff eingeschränkt).
    if (body.error !== 'token_required' && body.error !== 'unauthorized') {
      window.dispatchEvent(new CustomEvent('dvhub:unauthorized'));
      return answer(body);
    }
    if (typeof window.dvPrompt !== 'function') return answer(body);
    const what = typeof action === 'function' ? action(body) : action;
    const storedWrong = body.reason === 'bearer_invalid' || (body.error === 'unauthorized' && getStoredApiToken());
    const entered = await window.dvPrompt(
      (storedWrong ? 'Das in diesem Browser gespeicherte API-Token stimmt nicht (mehr). ' : '')
      + `Für „${what}“ brauchst du das API-Token dieser DVhub-Box, auch im Heimnetz. `
      + 'Du findest es in dem Browser, mit dem DVhub eingerichtet wurde, unter Einstellungen → System → Zugang, '
      + 'oder auf der Box in der Datei /etc/dvhub/config.json unter „apiToken“ (auch bei Docker; Debian-Paket /var/lib/dvhub/config/config.json, Kombi-Container /data/config/config.json). '
      + 'Stimmt es, merkt sich dieser Browser das Token.',
      { title: 'API-Token eingeben', okLabel: 'Weiter', inputType: 'password' }
    );
    const token = String(entered ?? '').trim();
    if (!token) return answer(body);
    const wrong = () => answer({ ok: false, error: 'token_required', reason: 'bearer_invalid', detail: TOKEN_WRONG });
    // Umlaute oder Leerzeichen kann ein Token nicht enthalten (und ein Kopf nicht übertragen).
    if (!/^[\x21-\x7e]+$/.test(token)) return wrong();
    const headers = new Headers(options.headers || {});
    headers.set('authorization', `Bearer ${token}`);
    const second = await sendApi(path, { ...options, headers }, true);
    if (second.status === 401) return wrong();
    setStoredApiToken(token);
    return second;
  }

  /** Beim Speichern/Einspielen der Einstellungen: welcher Teil das Token braucht (Antwort der Box, `path`). */
  function configTokenAction(body) {
    if (body?.path === 'dbBackup') return 'Ziel der automatischen Sicherung ändern';
    if (body?.path === 'security') return 'Zugriffsschutz ändern';
    return 'API-Token ändern';
  }

  function escapeHtml(value) {
    return String(value ?? '')
      .replaceAll('&', '&amp;')
      .replaceAll('<', '&lt;')
      .replaceAll('>', '&gt;')
      .replaceAll('"', '&quot;')
      .replaceAll("'", '&#39;');
  }

  // Sweep package 6: shared frontend 2-decimal rounding helper.
  // Was a local round2 duplicate in history.js; sign-aware + EPSILON-corrected,
  // matching the server-side server-utils.js round2 default behavior.
  function round2(value) {
    const numeric = Number(value || 0);
    const sign = numeric < 0 ? -1 : 1;
    return sign * (Math.round((Math.abs(numeric) + Number.EPSILON) * 100) / 100);
  }

  // Plan 08-07 Task 3: global frontend error boundary.
  // Surfaces uncaught exceptions and unhandled promise rejections to /api/log
  // so widget crashes are observable in the operator log instead of dying silently
  // in the console. keepalive:true lets POST survive page-navigation away.
  function installGlobalErrorBoundary() {
    if (window.__dvhubErrorBoundaryInstalled) return;
    window.__dvhubErrorBoundaryInstalled = true;

    function postFrontendError(payload) {
      if (!getStoredApiToken()) return; // no auth — server would 401 anyway
      try {
        apiFetch('/api/log', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            level: 'error',
            source: 'frontend',
            page: window.location.pathname,
            ts: new Date().toISOString(),
            ...payload
          }),
          keepalive: true
        }).catch(() => { /* never loop on log post failure */ });
      } catch { /* defensive: never let error logging itself throw */ }
    }

    window.addEventListener('error', (event) => {
      postFrontendError({
        type: 'window.onerror',
        message: event.message,
        filename: event.filename,
        lineno: event.lineno,
        colno: event.colno,
        stack: event.error && event.error.stack ? String(event.error.stack).slice(0, 4000) : null
      });
    });

    window.addEventListener('unhandledrejection', (event) => {
      const reason = event.reason;
      postFrontendError({
        type: 'unhandledrejection',
        reason: reason && reason.message ? reason.message : String(reason),
        stack: reason && reason.stack ? String(reason.stack).slice(0, 4000) : null
      });
    });
  }

  // Plan 09-04: per-sub-widget error boundary. Operates BELOW the coarse
  // withWidgetBoundary('dashboard', refresh) wrapper that Plan 08-07 shipped:
  // each individual widget update inside the refresh cycle is wrapped so one
  // failure does NOT abort the sibling widgets in the same tick. On throw,
  // safeRender POSTs to /api/log (same endpoint Plan 08-07 created) with
  // event='widget_error' and renders an inline placeholder if a target is given.
  async function safeRender(widgetName, fn, opts = {}) {
    const placeholderTarget = opts && opts.placeholderTarget ? opts.placeholderTarget : null;
    try {
      const ret = fn();
      if (ret && typeof ret.then === 'function') await ret;
      return { ok: true };
    } catch (err) {
      try {
        // Best-effort log; do not throw if /api/log is unreachable. Same payload
        // shape as Plan 08-07 frontend_* events, with event='widget_error' so
        // audit-log filters can distinguish per-widget from page-level errors.
        apiFetch('/api/log', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            event: 'widget_error',
            level: 'error',
            source: 'widget',
            widget: widgetName,
            message: String(err && err.message ? err.message : err),
            stack: String(err && err.stack ? err.stack : '').slice(0, 500),
            page: typeof location !== 'undefined' ? location.pathname : null
          })
        }).catch(() => { /* never loop on log post failure */ });
      } catch { /* defensive: never let error logging itself throw */ }
      if (placeholderTarget && typeof placeholderTarget.appendChild === 'function') {
        try {
          const span = document.createElement('span');
          span.className = 'dvhub-widget-error';
          span.title = `${widgetName}: ${err && err.message ? err.message : err}`;
          span.textContent = 'Widget aktuell nicht verfügbar';
          if (typeof placeholderTarget.replaceChildren === 'function') {
            placeholderTarget.replaceChildren(span);
          } else {
            placeholderTarget.appendChild(span);
          }
        } catch { /* ignore DOM errors in placeholder render */ }
      }
      return { ok: false, error: err };
    }
  }

  // ---------------------------------------------------------------------------
  // Aurora chart-color readers (Plan 09.1-04 — port Chart.js dataset colors
  // off hardcoded hex/rgba literals onto Aurora CSS tokens). Chart.js v3+
  // does NOT resolve `var(--token)` strings in dataset/options values, so we
  // resolve them at chart-construction time via getComputedStyle. Both app.js
  // and leitstand-charts.js call these helpers; placing them on
  // DVhubCommon means common.js (loaded BEFORE app.js + leitstand-charts.js
  // in index.html) is the single source of the colour-shim.
  // ---------------------------------------------------------------------------
  function aurChartColor(name, fallback) {
    if (typeof document === 'undefined' || !document.documentElement) {
      return fallback || '#fff';
    }
    var v = getComputedStyle(document.documentElement).getPropertyValue(name);
    v = (v || '').trim();
    return v || fallback || '#fff';
  }
  function aurChartColorAlpha(name, alpha, fallback) {
    var v = aurChartColor(name, fallback);
    // Best-effort: convert hex (#rgb / #rrggbb) to rgba(); pass through
    // anything else (already-rgba, already-hsl, named colors, etc.).
    if (typeof v !== 'string') return fallback || v;
    var hex = v.replace('#', '');
    if (/^[0-9a-fA-F]{3}$/.test(hex)) hex = hex.split('').map(function (c) { return c + c; }).join('');
    if (/^[0-9a-fA-F]{6}$/.test(hex)) {
      return 'rgba(' +
        parseInt(hex.slice(0, 2), 16) + ',' +
        parseInt(hex.slice(2, 4), 16) + ',' +
        parseInt(hex.slice(4, 6), 16) + ',' +
        alpha + ')';
    }
    return v;
  }

  // Plan 09.1-05 (Wave 4): wire the Aurora topbar burger toggle on every page
  // that uses `<button id="navToggle"> + <nav id="topbarNav">`. Previously the
  // wiring lived in app.js#wireNavToggle() (index-only); settings.html + setup.html
  // also adopt the Aurora topbar in this wave and need the same behaviour, so
  // hoist the wiring to common.js. Idempotent — a missing #navToggle or
  // #topbarNav is the canonical "page has no burger" state (e.g. family.html
  // kiosk) and the function no-ops.
  function wireAuroraTopbarNavToggle() {
    var toggle = document.getElementById('navToggle');
    var nav = document.getElementById('topbarNav');
    if (!toggle || !nav) return;
    // Vor der Klick-Sperre: auf index.html verdrahtet app.js den Klick ggf. zuerst.
    wireNavOverflowCollapse(toggle, nav);
    // Idempotent: app.js#wireNavToggle (index-only) may also try to wire the
    // same nodes after this common.js call. Mark via data-attr so the second
    // call short-circuits and we don't end up with two click listeners that
    // each toggle the open state (net no-op + flicker).
    if (toggle.dataset.navToggleWired === '1') return;
    toggle.dataset.navToggleWired = '1';
    toggle.addEventListener('click', function () {
      var isOpen = nav.classList.toggle('is-open');
      toggle.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
    });
    var links = nav.querySelectorAll('a');
    for (var i = 0; i < links.length; i++) {
      links[i].addEventListener('click', function () {
        nav.classList.remove('is-open');
        toggle.setAttribute('aria-expanded', 'false');
      });
    }
  }

  // Passen die Menüpunkte nicht mehr neben Logo + Status-Chips, klappt das
  // Menü in den Hamburger (.topbar.nav-collapsed) — statt unsichtbar hinter
  // den Chips abgeschnitten zu werden. Gemessen wird im ausgeklappten Zustand
  // (Klasse kurz weg, Messung, Klasse wieder dran — im selben Frame, kein
  // Flackern), weil nur dort nav.scrollWidth > clientWidth „passt nicht“ heißt.
  function wireNavOverflowCollapse(toggle, nav) {
    var bar = nav.closest('.topbar');
    if (!bar || bar.dataset.navCollapseWired === '1') return;
    bar.dataset.navCollapseWired = '1';
    var pending = false;
    function check() {
      pending = false;
      bar.classList.remove('nav-collapsed');
      var over = nav.scrollWidth > nav.clientWidth + 1;
      bar.classList.toggle('nav-collapsed', over);
      // Wieder ausgeklappt (breites Fenster): offenen Drawer-Zustand abräumen.
      if (!over && window.innerWidth > 760 && nav.classList.contains('is-open')) {
        nav.classList.remove('is-open');
        toggle.setAttribute('aria-expanded', 'false');
      }
    }
    function schedule() {
      if (pending) return;
      pending = true;
      window.requestAnimationFrame(check);
    }
    window.addEventListener('resize', schedule);
    window.addEventListener('load', schedule);
    if (document.fonts && document.fonts.ready) document.fonts.ready.then(schedule);
    // Status-Chips (MQTT, Tesla, Uhr …) kommen später dazu oder ändern die Breite.
    var right = bar.querySelector('.topbar-right');
    if (right && typeof window.ResizeObserver === 'function') new window.ResizeObserver(schedule).observe(right);
    schedule();
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', wireAuroraTopbarNavToggle);
  } else {
    wireAuroraTopbarNavToggle();
  }

  // Not-Halt: eine Quelle, /api/status.emergencyStop. Die Klasse am <body>
  // blendet alle Hinweise [data-nothalt-hinweis] ein, auch neu gebaute.
  let notHalt = false;
  let unreset = false;
  const notHaltText = (warn) => (warn ? `Not-Halt aktiv. ${warn}` : 'Not-Halt aktiv: DVhub steuert gerade nichts.')
    + ' Der EOS-Plan ist nur eine Anzeige.';
  let hint = notHaltText();
  const notHaltListeners = [];
  function notHaltInfo() { return { active: notHalt, unreset, text: hint }; }
  function onNotHalt(listener) { notHaltListeners.push(listener); }
  /** `es` = /api/status.emergencyStop. */
  function setNotHalt(es) {
    const release = es?.release;
    const before = `${notHalt}|${hint}`;
    notHalt = !!es?.active;
    unreset = notHalt && !!(release?.open || release?.pending);
    // Die Warnung kommt aus nothalt.js (ui-1.1), wie im Leitstand. Fehlt sie, trotzdem nicht beruhigen.
    hint = notHaltText(unreset
      ? (window.DVhubNotHalt?.warnung?.(release) || 'Die Geräte sind noch nicht zurückgesetzt. Stand: siehe Leitstand.')
      : null);
    document.body?.classList?.toggle('not-halt-aktiv', notHalt);
    document.querySelectorAll?.('[data-nothalt-hinweis]').forEach((el) => { el.textContent = hint; });
    if (before !== `${notHalt}|${hint}`) notHaltListeners.forEach((listener) => listener(notHaltInfo()));
  }
  function notHaltActive() { return notHalt; }

  // Für Seiten, die den Status nicht ohnehin abfragen (Einstellungen, Integrationen).
  let notHaltTimer = null;
  let asked = 0;
  let applied = 0;
  async function readNotHalt() {
    const request = ++asked;
    try {
      const res = await apiFetch('/api/status');
      if (!res.ok) return;
      const body = await res.json();
      if (request < applied) return; // eine spätere Anfrage hat schon geantwortet
      applied = request;
      setNotHalt(body?.emergencyStop);
    } catch { /* letzter Stand bleibt */ }
  }
  function watchNotHalt() {
    if (notHaltTimer === null) notHaltTimer = setInterval(readNotHalt, 5000);
    return readNotHalt();
  }

  syncTokenFromUrl();
  installGlobalErrorBoundary();

  // Issue #60: Grund einer Pro-Sperre in Worten. Body der 403 wie ihn der
  // Lizenzdienst baut ({error:'pro_required', reason?, maxKwp?}); ohne reason
  // fehlt die Lizenz, mit reason ist eine da und nur gerade nicht nutzbar.
  // null = keine Pro-Sperre. subject z. B. „Der EOS-Fahrplan“.
  function proDeniedText(body, subject) {
    if (!body || body.error !== 'pro_required') return null;
    const reason = body.reason;
    if (!reason) return { text: subject + ' braucht DVhub Pro.', linkLabel: 'Lizenz aktivieren' };
    let text = subject + ' ist mit deiner Lizenz gerade nicht verfügbar.';
    if (reason === 'license_unverified_offline') {
      text = subject + ' pausiert: Deine Lizenz ließ sich seit längerem nicht online prüfen.';
    } else if (['bound_to_other_box', 'machine_slot_taken', 'adopted_from_other_box'].includes(reason)) {
      text = subject + ' pausiert: Deine Lizenz ist nicht an diese Box gebunden.';
    } else if (reason === 'capacity_exceeded' || reason === 'plant_exceeds_license') {
      const max = Number(body.maxKwp);
      // Zu große Messwerte heißen nicht, dass die Anlage zu groß ist (oft doppelt gezählte PV).
      const measured = reason === 'plant_exceeds_license';
      text = subject + (measured
        ? ' pausiert: Gemessen wurde mehr PV-Leistung, als deine Lizenz erlaubt'
        : ' pausiert: Deine Anlage ist größer, als deine Lizenz erlaubt')
        + (max > 0 ? ' (bis ' + max.toLocaleString('de-DE') + ' kWp).' : '.')
        + (measured ? ' Bitte prüfe die PV-Messung oder deinen Tarif.' : '');
    }
    return { text, linkLabel: 'Zur Lizenz' };
  }

  // Issue #60: Kurzname des eingestellten Herstellers ({manufacturer, label} vom
  // Server, label = Name aus dem Herstellerprofil ohne den Zusatz „— …“).
  function vendorName(plant) {
    const id = plant && plant.manufacturer;
    if (!id || id === 'victron') return 'Victron';
    let name = String(plant.label || '').split(' — ')[0].trim();
    if (!name) return id.charAt(0).toUpperCase() + id.slice(1);
    if (!/^Universal/.test(name)) name = name.replace(/\s*\([^)]*\)$/, '');
    return name;
  }

  window.DVhubCommon = {
    apiFetch,
    vendorName,
    proDeniedText,
    tokenFetch,         // 1.1.1 — Aufrufe mit Tokenpflicht: fragt einmal nach dem API-Token
    configTokenAction,
    tokenErrorText,
    ACCESS_DENIED,
    setNotHalt,         // #58 — Leitstand reicht den Stand aus seinem Status-Poll weiter
    watchNotHalt,       // #58 — Seiten ohne eigenen Status-Poll
    notHaltActive,
    notHaltInfo,
    onNotHalt,
    onApiResponse,      // T-0423 — build-watch.js: Build-Kennung + Speichern aus jeder Antwort
    buildApiUrl,
    escapeHtml,
    round2,             // Sweep package 6 — shared frontend 2-decimal rounding helper
    getStoredApiToken,
    setStoredApiToken,
    copyText,
    safeRender,         // Plan 09-04 — per-sub-widget error boundary
    aurChartColor,      // Plan 09.1-04 — Aurora chart token reader (resolves CSS variables at chart-build time)
    aurChartColorAlpha  // Plan 09.1-04 — Aurora chart token reader with alpha (hex→rgba conversion)
  };

  // Unregister any old service workers — DVhub is a LAN app, SW caching causes stale UI
  if (typeof navigator !== 'undefined' && 'serviceWorker' in navigator) {
    navigator.serviceWorker.getRegistrations().then(regs => {
      for (const reg of regs) reg.unregister();
    });
  }
})();
