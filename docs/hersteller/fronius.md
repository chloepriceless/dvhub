# Fronius GEN24 — Abregeln über die Akkusteuerung (Beta)

Stand 01.01.2027. Profil `fronius` (`dvhub/hersteller/fronius.json`).

Beim Abregeln zwingt DVhub den PV-Überschuss in den Akku (SunSpec Model 124: `StorCtl_Mod` = 2, `OutWRte` = −100 %).

**Rückfall:** DVhub setzt dazu `InOutWRte_RvrtTms` auf 300 s und erneuert die Folge alle 2 Minuten. Fällt DVhub während einer
Sperre aus, endet das Zwangsladen nach höchstens 5 Minuten im Gerät. Nimmt der Wechselrichter die Ablaufzeit nicht an, meldet
DVhub das; dann bleibt der Akku bei einem Ausfall auf Laden, bis DVhub wieder läuft.

**Was Fronius dazu schreibt:** Die Ablaufzeit beginnt mit jeder empfangenen Modbus-Nachricht neu („The timer is restarted with every
Modbus message received“), 0 heißt: gilt, bis es zurückgenommen wird
([Anleitung GEN24 Modbus](https://manuals.fronius.com/html/4204102649/en-US.html), Stand 01.01.2027). Fragt ein **anderes Programm** den
Wechselrichter per Modbus ab, kann das die Ablaufzeit deshalb offenhalten.

**Lehnt der Wechselrichter die Ablaufzeit ab,** regelt DVhub trotzdem ab und meldet das.

**Ungeprüft:** Am Gerät ist das mit DVhub nicht gemessen. Bitte prüfen: Abregeln auslösen, DVhub stoppen, nach 5 Minuten in Solar.web
nachsehen, ob der Akku wieder normal arbeitet.
