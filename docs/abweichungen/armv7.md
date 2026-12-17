# Abweichungen armv7 (Tests unter qemu-user)

Stand 09.12.2026, Stufe „Tests armv7 unter qemu-user“ von `scripts/ci.sh voll`. Zeiten unter qemu sind nicht repräsentativ.

| Fall | Ursache | Art | Umgang |
|---|---|---|---|
| `dvhub` (Haupt-Binary druckt die Hilfe) | Die Schleife nahm jede ausführbare Datei aus `deps/`, darunter das normale Binary `dvhub-<hash>` (Bauvoraussetzung der Integrationstests) | CI-Fehler, kein Rust-Fehler | Testprogramme kommen jetzt aus `cargo --message-format=json` (`profile.test`), `scripts/armv7-testprogramme.py` |
| `dvhub-io` `modbus_client::verbindungen_schliessen_bricht_wartende_ab` | Test riet 20 ms bis zum ersten Frame; unter qemu dauert Verbinden länger, `drop_connections` kam vor dem Senden | Test-Timing (qemu), kein 32-Bit-Fehler | Test wartet auf das erste Frame am Gerät (max. 5 s), gilt nativ wie unter qemu |
| `dvhub-read` `crosscheck_client::fehler_wie_mqtt_js` (`tls-selbstsigniert`) | Verbinden + TLS-Handshake + Zertifikatsprüfung dauern unter qemu ~100 ms (nativ wenige ms); der zweite Versuch nach 250 ms Pause fiel aus dem 350-ms-Fenster | Emulationsgeschwindigkeit (qemu) | Fenster auf `target_arch = "arm"` um 200 ms verlängert; nativ unverändert |
| `wattpilot_spur` | Läuft unter qemu ~80 s (Spur mit echten Wartezeiten), wackelte nur wegen Last bei parallelem CI | Geschwindigkeit (qemu) | unverändert (Test ist schon lastfest: Schlüsselableitung vorab); allein unter qemu grün in ~80 s, im Vollauf-Lauf kein Fehlschlag mehr beobachtet |
