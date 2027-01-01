# Fronius GEN24 — Abregeln über die Akkusteuerung (Beta)

Stand 01.01.2027. Profil `fronius` (`dvhub/hersteller/fronius.json`).

Beim Abregeln zwingt DVhub den PV-Überschuss in den Akku (SunSpec Model 124: `StorCtl_Mod` = 2, `OutWRte` = −100 %).

**Rückfall:** DVhub setzt dazu `InOutWRte_RvrtTms` auf 300 s und erneuert die Folge alle 2 Minuten. Fällt DVhub während einer
Sperre aus, endet das Zwangsladen nach höchstens 5 Minuten im Gerät. Nimmt der Wechselrichter die Ablaufzeit nicht an, meldet
DVhub das; dann bleibt der Akku bei einem Ausfall auf Laden, bis DVhub wieder läuft.

**Ungeprüft:** Ob erneutes Schreiben die Ablaufzeit neu startet und was am Gerät nach dem Ablauf genau gilt, ist mit DVhub an
keinem Gerät gemessen. Bitte prüfen: Abregeln auslösen, DVhub stoppen, nach 5 Minuten in Solar.web nachsehen, ob der Akku
wieder normal arbeitet.
