# Fronius GEN24 — Abregeln über die Akkusteuerung (Beta)

Stand 01.01.2027. Profil `fronius` (`dvhub/hersteller/fronius.json`).

Beim Abregeln zwingt DVhub den PV-Überschuss in den Akku (SunSpec Model 124: `StorCtl_Mod` = 2, `OutWRte` = −100 %).

**Rückfall:** DVhub setzt dazu `InOutWRte_RvrtTms` auf 300 s und erneuert die Folge alle 2 Minuten. Fällt DVhub während einer
Sperre aus, soll das Zwangsladen nach höchstens 5 Minuten im Gerät enden. Lehnt der Wechselrichter die Ablaufzeit ab, fehlt das
Register oder steht dort 0, meldet DVhub das; dann bleibt der Akku bei einem Ausfall auf Laden, bis DVhub wieder läuft.

**Was Fronius dazu schreibt:** Im allgemeinen Teil der Anleitung: Die Ablaufzeit beginnt mit jeder empfangenen Modbus-Nachricht neu
(„The timer is restarted with every Modbus message received“), 0 heißt: gilt, bis es zurückgenommen wird
([Anleitung GEN24 Modbus](https://manuals.fronius.com/html/4204102649/en-US.html), Stand 01.01.2027). Fragt ein **anderes Programm** den
Wechselrichter per Modbus ab, kann das die Ablaufzeit deshalb offenhalten. **Lücke:** Das Kapitel zu Model 124 nennt
`InOutWRte_RvrtTms` nicht.

**Zurück auf 1.1.1:** vorher die Abregelung enden lassen. Sonst bleiben im Gerät 300 s Ablaufzeit statt Ihres eigenen Werts stehen,
und eine spätere Abregelung kann nach 5 Minuten im Gerät enden. Das Geräteprofil darf liegen bleiben: 1.1.1 übergeht den neuen
Block darin.

**Lehnt der Wechselrichter die Ablaufzeit ab,** regelt DVhub trotzdem ab und meldet das.

**Ungeprüft:** Am Gerät ist das mit DVhub nicht gemessen. Bitte prüfen: Abregeln auslösen, DVhub stoppen, nach 5 Minuten in Solar.web
nachsehen, ob der Akku wieder normal arbeitet.
