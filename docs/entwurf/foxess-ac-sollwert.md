# Entwurf: FoxESS-Sollwert als AC-Wort (21.12.2026, Fassung 2)

Anlass: Codex-Runden 1–3 fanden immer neue Randfälle an derselben Stelle. Ursache: Register 44002 ist die **AC-Leistung**
(PV + Entladung), der gemeinsame Regler (`decide_ems_command`) denkt in **Akku-Leistung** an älterer Telemetrie, und der Besitz
wurde aus verstreuten Teilbeweisen geschlossen. Fassung 1 hat Codex geprüft (13 Befunde, Rohtext im Scratchpad); diese Fassung
zieht sie ein. AM GERÄT UNGEPRÜFT.

## 1. Ein Vertrag statt Grenzenliste: `foxess_h1::ac_word(cmd, pv, &Bounds) -> u16`
Der Befehl des Reglers (Richtung charge/discharge/stop, Betrag P, die Grenzen schon enthalten) wird mit der frischen PV
(31002+31005, einmal je Schritt in `apply` gelesen) in das AC-Wort umgerechnet. **Invarianten** (Eigenschaftstest über ein Raster aus
PV, Last, Decke, P, Sperren, auch mit unbekannter Last/Decke):
- I1 Richtung: Ladebefehl ⇒ Akku lädt (Wort ≤ PV); Entladebefehl ⇒ Akku entlädt (Wort ≥ PV); Stop ⇒ Wort = PV.
- I2 Betrag: Akku-Leistung ≤ P (nie mehr als der Regler wollte).
- I3 „Laden nur aus Überschuss“ (Ziel ≤ 0, Netzladen gesperrt): Ladung ≤ max(PV − Last, 0); **ohne bekannte Last: keine Ladung (Stop)**.
- I4 „Entladen nur für die Last“ (Ziel ≥ 0, Einspeisung/Laden gesperrt, **Grid-Share-Sperre**): Entladung ≤ max(Last − PV, 0); **ohne Last: Stop**.
- I5 Netzdecke: wirkt nur **verkleinernd auf Ladung** (Bezug = Last − Wort ≤ Decke, höchstens bis Stop), nie als Zwang zur Entladung; Decke
  ohne bekannte Last ⇒ Ladung Stop.
Grundsatz: fehlt eine Information, schreibt der Treiber nie mehr, als der Regler ohne sie erlaubt hätte; im Zweifel Stop. Quellen von
`Bounds`: `decide()` setzt sie **vor jedem** Forced-Rückgabepfad (nicht nur dem letzten); `CoreDeps::grid_guard()` (neu, Standard „keine
Sperre“) liefert Grid-Share-Sperre und Decke aus `ports.grid_hooks`. Wortvergleiche immer als i16.

## 2. Überholt (21.12.2026)

Die früheren Abschnitte (Dedup auf dem AC-Wort, Besitz als Zustandsmaschine, Neustart-Kennzeichen, Kandidaten) sind **verworfen**:
Christins Grundsatz „kann das Gerät es nicht belegen, vertrauen wir dem Kunden“. Es gilt `docs/hersteller/foxess-h1.md`: zwei strenge
Schalter, jeder Regelschritt schreibt, Rückgabe = Enable 0 einmal. Gültig bleibt nur Abschnitt 1 (ein Vertrag für die Umrechnung).
