# Was passiert, wenn DVhub ausfällt

Stand 01.01.2027. Ausfall: DVhub ist weg und kann nichts mehr tun. Rückfall: Das Gerät beendet den Befehl selbst. Nur der
Rückfall schützt beim Ausfall. Die Angaben stammen aus Herstellerunterlagen oder Quellen Dritter; **keine ist mit DVhub an einem
Gerät gemessen.**

| Gerät | Rückfall im Gerät | DVhub frischt auf | Quelle |
|---|---|---|---|
| AlphaESS SMILE | ja, nach 300 s (Dauer im Befehl) | alle 60 s | [alphaess-smile.md](alphaess-smile.md) |
| Deye HP3/LP3 | ja, Watchdog 1101 = 60 s | alle 20 s | Deye „MODBUS RTU“ V105, <https://download.axilogi.com/DEYE/Other/MODBUS_RTU.pdf> |
| Deye LP1 | DVhub steuert nicht | – | Profil `deye-lp1` |
| FoxESS H1 | ja, 40 s | mindestens alle 10 s | [foxess-h1.md](foxess-h1.md) |
| Fronius GEN24 (Zwangsladen beim Abregeln) | ja, 300 s, wenn das Gerät die Ablaufzeit annimmt | alle 2 min | [fronius.md](fronius.md) |
| GoodWe ET/EH/BT/BH | je nach 47505: Eigenverbrauch, Abschalten oder der Befehl bleibt stehen | alle 10 s | [goodwe-et.md](goodwe-et.md) |
| Growatt SPH mit VPP | ja, nach höchstens 5 min | vor Ablauf | [growatt-sph.md](growatt-sph.md) |
| Growatt SPH mit Zeitfenstern | **nein**, das Fenster bleibt aktiv | – | [growatt-sph.md](growatt-sph.md) |
| Huawei SUN2000 | ja, Zwangsladen endet nach höchstens 5 min | alle 3 min | [huawei-sun2000.md](huawei-sun2000.md) |
| Kostal Plenticore | ja, nach der im Webserver eingestellten Rückfallzeit | alle 5 s | [kostal-plenticore.md](kostal-plenticore.md) |
| LG ESS Home | **nein**, der Zustand bleibt unbegrenzt | – | [LG-ESS-HTTPS.md](../LG-ESS-HTTPS.md) |
| SMA | laut SMA nach der eingestellten Zeit (41195, empfohlen 360 s) | alle 45 s | [sma-speedwire.md](sma-speedwire.md) |
| Sofar HYD | ja, 120 s, zurück in den vorherigen Modus | alle 45 s | [sofar.md](sofar.md) |
| SolarEdge StorEdge | ja, 60 s, auf den Rückfallmodus (0xE00A) | alle 20 s | [solaredge-storedge.md](solaredge-storedge.md) |
| SolaX G4 | ja, WaitTimeout 30 s | alle 10 s | [solax-g4.md](solax-g4.md) |
| Solis | ja, Frist aus 43282 (Werk 5 min) | jede Minute | [solis.md](solis.md) |
| Sungrow, External EMS | ja, Herzschlag (30 s) | in jedem Takt | Sungrow „Communication Protocol of Residential Hybrid Inverter“ V1.1.9 |
| Sungrow, Forced Mode | **nein** | – | [SUNGROW-BETA.md](../SUNGROW-BETA.md) |
