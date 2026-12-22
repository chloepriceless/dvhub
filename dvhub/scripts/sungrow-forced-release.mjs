// scripts/sungrow-forced-release.mjs — ehemals ExecStopPost-Rücknahme des Sungrow Forced mode (Absicherung C2).
//
// SG-1 a (Christin 06.12.2026): Kein Schreibweg mehr außerhalb des Schreibtors. Freigabe, Not-Halt und Neustart
// stellen den Sungrow zurück wie bei allen Herstellern (sungrow_ems_state.json). sungrow-provision.sh entfernt das
// Drop-in beim Update. Die Datei bleibt als wirkungsloser Platzhalter, damit ein noch eingetragenes ExecStopPost (Update
// mitten im Lauf, fehlgeschlagenes Aufräumen) den Dienst-Stopp nicht als Fehler meldet. Kein Modbus, Exit 0.
console.log('sungrow-forced-release: entfällt seit SG-1 (06.12.2026), nichts zu tun.');
process.exit(0);
