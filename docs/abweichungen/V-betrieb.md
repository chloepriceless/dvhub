# Abweichungen: Korrekturrunde 13-betrieb (14.12.2026)

Alle Punkte, bei denen 1.1 bewusst anders als Node 84694cce arbeitet, weil Node denselben Fehler hat (Codex-Befund
„besteht bereits im Node-Vorbild“) oder 1.1 einen eigenen Fehler hatte.

- **P1-1 Lizenz, gemessene PV-Leistung**: neu angeschlossen wie Node (`server.js:2916–2939`): 10 min nach dem Start, dann
  alle 24 h, 14 Tage, 75-%-Quantil je 5-min-Fenster, Tagesmaximum, 95-%-Quantil über die Tage, mindestens 5 Tage Signal,
  sonst nie flaggen. Kein Strengeres: ohne Pro-`max_kwp` ist der Verdikt immer „nein“. Die Anlagengröße-Regel („nur die Zahl vor
  dem Komma“, Commit 068971ef) betrifft `system_kwp` und ist unverändert.
- **P1-2 Lizenz, verspätete Antwort**: Antwort einer Prüfung, die vor Entfernen/Neu-Aktivieren begann, wird verworfen
  (`error: license_changed`). Node übernimmt sie.
- **P1-4 Lizenz entfernen**: scheitert das Schreiben der Lizenzdatei, antwortet die Route 503 `license_persist_failed` und der
  Zustand bleibt wie auf der Platte. Node antwortet 200.
- **P1-5 Modbus-Umleitung**: bekannte, nicht entfernbare Regel bleibt vermerkt, Fehler in `modbusRedirect.error`, Löschung
  wird bei jedem Abgleich wiederholt. Ohne bekannte Regel (Aufräumversuch nach Absturz) unverändert wie Node.
- **P1-6/7/8 VPN-Wächter**: Zähler wird bei erkanntem Fehler nicht mehr im selben Durchlauf gelöscht; ein bestätigtes
  unerwartetes OpenVPN-Ende löst sofort die Wiederverbindung aus; ein manueller Stopp setzt `manual_stop`, bis zum nächsten Start.
- **P1-9 VPN-Stopp**: scheitert der Abschaltbefehl und der Tunnel steht noch (WireGuard: Interface vorhanden, IPsec: SA da),
  antwortet `/api/vpn/stop` 500 und der Status bleibt `connected`; Überwachung läuft weiter.
- **P1-10 `/api/vpn/stop`** braucht keine Pro-Lizenz (Node: 403). Automatischer Aufbau ohne Lizenz bleibt wie Node
  (nicht an die Lizenz gekoppelt, sonst verlöre ein Kunde den Zugang zum Direktvermarkter).
- **P1-11 Support-Tunnel**: Öffnen im Prozessmodus läuft einzeln (Sperre).
- **P1-12 Installateur**: über den Support-Tunnel eingehende Delegierung von `tunnel/open` wird mit 403
  `support_tunnel_self_extend` abgewiesen.
- **P1-13 Trennen**: bleibt die Kopplungsdatei liegen, antwortet `client/disconnect` 500 `disconnect_not_persisted`, die
  Kopplung ist im Speicher gesperrt (Poll überspringt sie).
- **P1-14**: interne Aufrufe (Installateur-Befehle, Delegierung) nehmen den gebundenen Port aus `ctx.ports.serve_info`,
  sonst `httpPort`.
- **P2-1/2/3 Datenspende**: Schreibfehler der Kopplungsdatei brechen Verknüpfen, Versand-Commit und Nachversand ab
  (Node wirft ebenso); alle Lesen-Ändern-Schreiben-Schritte laufen unter einer Sperre.
- **P2-4**: Minutentabellen-Prüfung über die gehaltene Verbindung; Abfragefehler ist ein Fehler.
- **P2-5**: `device_offline` bekommt die Geräteliste aus dem Port `device_service`.
- **P2-6**: Versand läuft in eigener Aufgabe, die 1-s-Messwertaufnahme wartet nicht.
- **P1-10 Schema**: `schema/routes.json` führt `/api/vpn/stop` ohne Pro (Node: `vpn-manager`).

## V-T10-3: Adressen in Fehlertext, Protokoll und Diagnosepaket (abweichend von Node, 1.1.1)

Fehlertexte ausgehender Anfragen nennen nur Schema, Name und Port (`https://ntfy.sh/***`), weil bei Telegram, Uptime Kuma, ntfy und
Adressen mit Suche (`?token=`) die Adresse selbst der Zugang ist (`dvhub_core::outbound::error_text`). Das Diagnosepaket kürzt
`monitoring.pushUrl` und das ntfy-Thema genauso, verbirgt die Benutzerkennung bei LUOX und schwärzt solche Adressen auch in
Einträgen älterer Versionen. Die Einstellungen zeigen den vollen Wert weiter, sonst ließe er sich nicht zurückspeichern.

## V-O1-4: Unklare Antworten des Lizenzservers (abweichend von Node, 1.1.1)

Node wertet jede Antwort außer `valid: true` als ungültig und schaltet Pro sofort ab. Jetzt:

| Antwort | Folge |
|---|---|
| `SUSPENDED`, `BANNED`, `EXPIRED` | wirkt sofort |
| ohne `meta.valid`, kein JSON, HTTP-Fehler, kein Netz | wie „Server nicht erreichbar“: nichts ändert sich, nächste Prüfung nach 1 h |
| `valid: false` mit anderem oder ohne Code | Lizenz gilt 14 Tage weiter, stündliche Prüfung, einmal Ereignis und Meldung (`license_check_unclear`), danach ungültig |
| `NOT_FOUND` bei einem Schlüssel ohne gültige Signatur | wirkt sofort |

Die 14 Tage stehen in `license_state.json` (`check_problem`: `code`, `since`), laufen über Neustarts und ohne Netz weiter und enden nach
der vertrauenswürdigen Zeit. Nur eine gültige Antwort löscht sie. `GET /api/license/state` liefert dazu `check_problem.until`.
Soll eine Lizenz sofort enden, muss sie im Lizenzserver gesperrt werden, nicht gelöscht.

## V-O1-6: Abgelehnter Schlüssel verdrängt keine gültige Lizenz (abweichend von Node, 1.1.1)

Gilt für Oberfläche, Portal und Umgebung: Wird ein neuer Schlüssel abgelehnt oder lässt er sich nicht an die Box binden, bleibt die
bisherige gültige Lizenz (`error: key_rejected` bzw. `server_error`, `keptLicense: true`, `detail`). Der eigene, gesperrte Schlüssel
wird weiter gesperrt.

## V-O2-1: Ein 401 des Portals beendet die Kopplung erst nach Bestätigung (abweichend von Node, 1.1.1)

Node setzt die Kopplung beim ersten 401 dauerhaft auf „widerrufen“; ein Lesefehler im Portal trennt so alle Anlagen. Jetzt gilt sie
erst als beendet, wenn das Portal 24 h lang und bei mindestens zehn Abrufen hintereinander ablehnt. Bis dahin fragt die Box in
wachsendem Abstand (30 s bis 30 min) nach und schickt nur ihre Kennung mit. Stand in der Kopplungsdatei (`authRejected`: `since`,
`count`) und in `GET /api/installer/client/status` (dazu `endsAt`). Ein 410 mit `pairing_declined` ist eindeutig und wirkt sofort.
