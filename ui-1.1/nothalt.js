// Not-Halt im Leitstand (nur 1.1): solange ein Gerät nicht zurückgesetzt ist, steht das deutlich da – nie nur
// „DVhub steuert nichts“. Umhüllt renderEmergencyStop aus app.js; Quelle: /api/status emergencyStop.release.
(function () {
  'use strict';
  var STILL = [/DVhub steuert nichts \(als wäre es aus\)\./, /DVhub steuert nichts, nur Messwerte und Protokoll laufen\./];

  // Warntext oder null (alles zurückgesetzt).
  function warnung(release) {
    if (!release) return null;
    // Die Karte liegt im Leitstand (nur dort gibt es den Not-Halt-Knopf).
    var wo = typeof document !== 'undefined' && document.getElementById('emergencyStopBtn') ? 'unten' : 'im Leitstand';
    var all = Array.isArray(release.devices) ? release.devices : [];
    // running = läuft, released = zurückgesetzt, retrying/failed = nicht zurückgesetzt
    var devices = all.filter(function (d) { return d.state !== 'running' && d.state !== 'released'; });
    if (release.open === true && devices.length) {
      // outcome (1.1.1): accepted = Abschaltbefehl angenommen, aber nicht nachweisbar; unknown = nicht feststellbar; notDelivered = kam nicht an
      var unklar = devices.filter(function (d) { return d.outcome === 'accepted' || d.outcome === 'unknown'; });
      devices = devices.filter(function (d) { return unklar.indexOf(d) < 0; });
      var kinds = devices.map(function (d) { return d.kind || 'Gerät'; }).filter(function (k, i, a) { return a.indexOf(k) === i; });
      var again = devices.some(function (d) { return d.state === 'retrying'; });
      return (devices.length ? kinds.join(' und ') + ' nicht zurückgesetzt! '
        + 'Die letzte Vorgabe von DVhub kann dort noch wirken. Bitte am Gerät selbst abschalten: '
        + devices.map(function (d) {
          return (d.label || d.device) + ' (' + (d.outcome === 'notDelivered' ? 'Befehl kam nicht an, ' : '') + (d.state === 'retrying' ? 'Versuch ' + Math.max(1, d.attempts) + ' von ' + d.maxAttempts : 'aufgegeben')
            + (d.error ? ', ' + d.error : '') + ')';
        }).join('; ')
        + '. ' : '')
        + unklar.map(function (d) {
          return (d.label || d.device) + ': ' + d.error + '. Bitte am Gerät prüfen, ob es wieder selbst regelt. ';
        }).join('')
        + (again ? 'DVhub versucht es weiter, nur mit dem Abschaltbefehl.'
          : 'DVhub versucht es nicht weiter. Neu versuchen: ' + wo + ' in der Karte „Steuerung“ oder über die App erneut Not-Halt auslösen.')
        + ' Neue Vorgaben sendet DVhub nicht.';
    }
    if (release.pending === true) {
      var namen = function (state) {
        return all.filter(function (d) { return d.state === state; }).map(function (d) { return d.label || d.device; }).join(', ');
      };
      var laeuft = namen('running'), fertig = namen('released');
      return 'Gesperrt: Neue Vorgaben sendet DVhub nicht mehr. DVhub setzt die Geräte gerade zurück'
        + (laeuft ? ' (läuft: ' + laeuft + ')' : '') + (fertig ? ' (zurückgesetzt: ' + fertig + ')' : '') + '.';
    }
    return null;
  }

  // „DVhub steuert nichts …“ durch die Warnung ersetzen; fehlt der Satz (anderer Node-Stand), steht sie davor.
  function mitWarnung(text, warn) {
    for (var i = 0; i < STILL.length; i++) if (STILL[i].test(text)) return text.replace(STILL[i], function () { return warn; });
    return warn + ' ' + text;
  }

  var logic = { warnung: warnung, mitWarnung: mitWarnung };
  if (typeof window === 'undefined') return;
  window.DVhubNotHalt = logic;

  function start() {
    var orig = window.renderEmergencyStop;
    if (typeof orig !== 'function' || window.__dvhubNotHalt) return;
    window.__dvhubNotHalt = true;
    window.renderEmergencyStop = function (es) {
      var r = orig.apply(this, arguments);
      var offen = !!(es && es.active && es.release && es.release.open === true);
      var warn = es && es.active ? warnung(es.release) : null;
      if (warn) {
        ['emergencyStopMeta', 'emergencyStopBannerText'].forEach(function (id) {
          var el = document.getElementById(id);
          if (el) el.textContent = mitWarnung(el.textContent, warn);
        });
      }
      // Erneuter Druck beginnt die Versuche neu: dafür bleibt der Knopf bei offenem Gerät sichtbar.
      var btn = document.getElementById('emergencyStopBtn');
      if (btn && offen) btn.hidden = false;
      return r;
    };
  }
  start();
})();
