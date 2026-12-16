# E3/DC-Farm (Master + Slave) — Hilfsskript für die Anzeige (Beta)

Stand 16.12.2026. Für Anlagen mit zwei E3/DC-Hauskraftwerken im Farm-Betrieb (ein Master am Netzanschluss, ein Slave,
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
- DVhub mit dem Herstellerprofil **„Universal (DVhub-MQTT-Schema: HA/Loxone)“** (Beta, sichtbar mit Update-Kanal
  „dev“: Einstellungen → Status → Updates). Nur mit diesem Profil nimmt DVhub Werte über den Eingang an.

## Einrichten

1. In DVhub: **Einstellungen → Verbindung → Hersteller:** „Universal (DVhub-MQTT-Schema: HA/Loxone) — Beta“.
2. **Einstellungen → Status → Kachel „Eingang für Home Assistant / Loxone“ → „Push-Schlüssel erzeugen“.** Der
   Schlüssel erscheint nur einmal — sofort kopieren. Ein neuer Schlüssel macht den alten ungültig.
3. Das Skript [e3dc-farm.py](e3dc-farm.py) herunterladen und oben im Abschnitt „hier anpassen“ eintragen:
   - `MASTER`, `SLAVE`: IP-Adressen der beiden Hauskraftwerke (optional mit Port, z. B. `"192.168.1.50:502"`)
   - `MASTER_KWH`, `SLAVE_KWH`: nutzbare Akkugröße je Gerät, nur für den gemeinsamen Ladestand
   - `DVHUB`: Adresse von DVhub, z. B. `"http://192.168.1.10"`
4. Starten, den Push-Schlüssel als Umgebungsvariable übergeben (nicht ins Skript schreiben):

   ```bash
   DVHUB_PUSH_KEY='<schlüssel>' python3 e3dc-farm.py
   ```

   Jede Zeile zeigt die gesendeten Werte und die Antwort von DVhub (`{'ok': True, ...}`).
5. In der Kachel „Eingang für Home Assistant / Loxone“ erscheinen jetzt Netz, PV, Akku und Ladestand mit Alter.

### Dauerhaft laufen lassen (Linux mit systemd)

`/etc/systemd/system/e3dc-farm.service`:

```ini
[Unit]
Description=E3/DC-Farm an DVhub
After=network-online.target
Wants=network-online.target

[Service]
Environment=DVHUB_PUSH_KEY=<schlüssel>
ExecStart=/usr/bin/python3 /opt/e3dc-farm/e3dc-farm.py
Restart=always
RestartSec=10
DynamicUser=yes

[Install]
WantedBy=multi-user.target
```

Dann `sudo systemctl enable --now e3dc-farm` und mit `journalctl -u e3dc-farm -f` zusehen. Die Datei enthält den
Push-Schlüssel; sie gehört nur root (`chmod 600`).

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
