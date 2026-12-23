# E3/DC-Farm (Master + Slave) — Hilfsskript für die Anzeige (Beta)

Stand 21.12.2026. Für Anlagen mit zwei E3/DC-Hauskraftwerken im Farm-Betrieb (ein Master am Netzanschluss, ein Slave,
der über AC in den Master einspeist).

**Nur Anzeige, keine Steuerung.** Das Skript liest beide Geräte über Modbus und schreibt nichts an die E3/DC. DVhub
steuert E3/DC ohnehin nicht (siehe [e3dc.md](e3dc.md)).

## Warum ein Skript

Liest DVhub nur den Master, stimmen PV, Akku und Hausverbrauch nicht: Die PV- und Akkuleistung des Slaves fehlen, und
seine AC-Einspeisung in den Master verfälscht dessen Hausverbrauch. Die zusammengefassten Werte der Farm-Software auf
dem Master gibt es nach heutigem Wissen weder über Modbus noch über RSCP.

Das Skript rechnet die Farm deshalb selbst zusammen:

| Wert an DVhub | Herkunft |
|---|---|
| Netz (`grid_w`, Bezug +) | nur Master: er misst den ganzen Netzanschluss |
| PV (`pv_w`) | Master + Slave |
| Akku (`battery_w`, Laden +) | Master + Slave |
| Ladestand (`soc_pct`) | nach Akkugröße gewichtetes Mittel beider Geräte |
| Hausverbrauch | wird nicht gesendet; DVhub rechnet ihn aus Netz, PV und Akku selbst |

Fällt eines der beiden Geräte aus, schickt das Skript in diesem Durchlauf nichts — lieber kein Wert als ein halber.

## Voraussetzungen

- An **beiden** Geräten Modbus eingeschaltet, Protokoll **„E3/DC Simple-Mode“**, Port 502 (wie in [e3dc.md](e3dc.md)).
  Jedes Gerät braucht eine eigene, feste IP-Adresse im Hausnetz.
- Ein Rechner im Hausnetz, der dauerhaft läuft und Python 3 hat (z. B. der DVhub-Rechner selbst, ein Raspberry Pi oder
  ein NAS). Zusatzpakete braucht das Skript nicht.
- DVhub ab 1.0.10 mit dem Herstellerprofil **„Universal (DVhub-MQTT-Schema: HA/Loxone)“**. Nur mit diesem Profil
  nimmt DVhub Werte über den Eingang an. Ein MQTT-Broker ist dafür nicht nötig.

## Einrichten

Die Befehle unten gelten für einen Raspberry Pi oder einen anderen Linux-Rechner und lassen sich Zeile für Zeile
kopieren. Am Skript selbst wird nichts geändert: Alle Einstellungen und der Push-Schlüssel stehen in **einer** Datei,
`/etc/e3dc-farm.env`.

1. In DVhub: **Einstellungen → Verbindung → Hersteller:** „Universal (DVhub-MQTT-Schema: HA/Loxone)“.
2. **Einstellungen → Freigaben → Kachel „Eingang für Home Assistant / Loxone“ → „Push-Schlüssel erzeugen“.** Der
   Schlüssel erscheint nur einmal — sofort kopieren. Ein neuer Schlüssel macht den alten ungültig.
3. Skript herunterladen:

   ```bash
   sudo mkdir -p /opt/e3dc-farm
   sudo curl -fsSL -o /opt/e3dc-farm/e3dc-farm.py \
     https://raw.githubusercontent.com/chloepriceless/dvhub/main/docs/hersteller/e3dc-farm.py
   ```

4. Einstellungsdatei anlegen — mit `sudo nano /etc/e3dc-farm.env` öffnen, Folgendes einfügen und die Werte anpassen
   (speichern mit Strg+O, Enter, beenden mit Strg+X):

   ```ini
   E3DC_MASTER=192.168.1.50
   E3DC_SLAVE=192.168.1.51
   E3DC_MASTER_KWH=13
   E3DC_SLAVE_KWH=13
   DVHUB_URL=http://192.168.1.10
   DVHUB_PUSH_KEY=hier-den-schlüssel-einfügen
   ```

   - `E3DC_MASTER`, `E3DC_SLAVE`: IP-Adressen der beiden Hauskraftwerke (optional mit Port, z. B. `192.168.1.50:502`)
   - `E3DC_MASTER_KWH`, `E3DC_SLAVE_KWH`: nutzbare Akkugröße je Gerät, nur für den gemeinsamen Ladestand
     (Zahl in kWh ohne Einheit, Komma oder Punkt: `13,5` oder `13.5`)
   - `DVHUB_URL`: Adresse von DVhub, wie im Browser, z. B. `http://192.168.1.10`
   - `DVHUB_PUSH_KEY`: der Schlüssel aus Schritt 2, ohne Anführungszeichen

   Danach die Datei vor anderen Benutzern schützen, weil sie den Schlüssel enthält:

   ```bash
   sudo chmod 600 /etc/e3dc-farm.env
   ```

5. Einmal von Hand testen (Ende mit Strg+C):

   ```bash
   sudo bash -c 'set -a; . /etc/e3dc-farm.env; python3 /opt/e3dc-farm/e3dc-farm.py'
   ```

   Jede Zeile zeigt die gesendeten Werte und die Antwort von DVhub (`{'ok': True, ...}`). In der Kachel „Eingang für
   Home Assistant / Loxone“ erscheinen jetzt Netz, PV, Akku und Ladestand mit Alter.

> **Warum nicht `DVHUB_PUSH_KEY='…' python3 e3dc-farm.py`?** So gilt der Schlüssel nur für dieses eine Terminal.
> Schließt man es oder startet der Rechner neu, läuft das Skript nicht mehr. Dauerhaft geht es nur als Dienst (nächster
> Abschnitt), der seine Werte aus `/etc/e3dc-farm.env` liest.

### Dauerhaft laufen lassen (auch nach einem Neustart)

Mit `sudo nano /etc/systemd/system/e3dc-farm.service` die Dienstdatei anlegen und Folgendes einfügen — hier wird
nichts angepasst, der Schlüssel steht **nicht** in dieser Datei:

```ini
[Unit]
Description=E3/DC-Farm an DVhub
After=network-online.target
Wants=network-online.target

[Service]
EnvironmentFile=/etc/e3dc-farm.env
ExecStart=/usr/bin/python3 /opt/e3dc-farm/e3dc-farm.py
Restart=always
RestartSec=10
DynamicUser=yes

[Install]
WantedBy=multi-user.target
```

Dann einschalten und starten:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now e3dc-farm
```

Prüfen:

- `systemctl status e3dc-farm` zeigt **active (running)**.
- `journalctl -u e3dc-farm -f` zeigt laufend die gesendeten Werte (Ende mit Strg+C).
- Nach einem Neustart des Rechners (`sudo reboot`) läuft der Dienst von selbst wieder an.

Ändert man später etwas in `/etc/e3dc-farm.env` (z. B. einen neuen Push-Schlüssel), danach
`sudo systemctl restart e3dc-farm`. Eine neue Skript-Version holt derselbe `curl`-Befehl aus Schritt 3, danach ebenfalls
neu starten.

**Wer den Schlüssel schon in `e3dc-farm.service` (Zeile `Environment=`) eingetragen hat:** Das läuft auch, die Datei
ist aber für alle Benutzer lesbar. Besser die Zeile durch `EnvironmentFile=/etc/e3dc-farm.env` ersetzen, die Werte wie
in Schritt 4 dort eintragen und `sudo systemctl daemon-reload && sudo systemctl restart e3dc-farm` ausführen.

## Prüfen

- Bei Sonne die PV-Summe mit der E3/DC-App vergleichen (Farm-Ansicht).
- Akku laden lassen: DVhub zeigt die Akkuleistung **positiv**.
- Netzbezug erscheint **positiv**, Einspeisung negativ — mit dem Netzzähler vergleichen.
- Der Hausverbrauch in DVhub sollte jetzt zum Farm-Wert der E3/DC passen.

## Was fehlt

| Lücke | Folge |
|---|---|
| Weitere E3/DC-Leistungsmesser (z. B. Wärmepumpe) | werden nicht gelesen; im Simple-Mode nicht einzeln belegt |
| Wallbox (Dok. 40078/40080) | wird nicht gelesen |
| Steuerung | keine, E3/DC nimmt Steuerbefehle nur über RSCP an |

Eine eingebaute Unterstützung für ein zweites Gerät ist für DVhub 1.1 geplant; bis dahin ist dieses Skript der Weg.

Getestet gegen zwei nachgebildete Geräte (Modbus-Attrappe, Register wie oben), nicht an einer echten Farm.
Rückmeldungen gern als Issue.
