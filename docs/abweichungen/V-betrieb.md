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
