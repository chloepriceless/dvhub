// scripts/sungrow-forced-watchdog.mjs — ehemals unabhängiger Box-Watchdog des Sungrow Forced mode (Absicherung C4).
//
// SG-1 a (Christin 06.12.2026): Kein Schreibweg mehr außerhalb des Schreibtors. Freigabe, Not-Halt und Neustart
// stellen den Sungrow zurück wie bei allen Herstellern. sungrow-provision.sh entfernt Timer und Unit beim Update. Die
// Datei bleibt als wirkungsloser Platzhalter, falls ein Timer noch läuft (Update mitten im Lauf, fehlgeschlagenes
// Aufräumen). Kein Modbus, kein Ordner, Exit 0 — auch mit `--prepare`.
console.log('sungrow-forced-watchdog: entfällt seit SG-1 (06.12.2026), nichts zu tun.');
process.exit(0);
