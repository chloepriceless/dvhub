# DVhub MQTT-Schema — Status, Steuerbefehle, Eingänge

Stand: 2026-09-14 | Zielgruppe: Betreiber mit Home Assistant, Loxone, Node-RED o. ä. | Voraussetzung: ein gemeinsamer MQTT-Broker (Integrationen → MQTT Hub)

DVhub spricht über MQTT in drei Richtungen. Alle Topics liegen unter dem **Topic-Prefix** (Standard `dvhub`, einstellbar unter Integrationen → MQTT Hub → Einstellungen):

| Richtung | Topic-Muster | Wer publiziert | Wozu |
|---|---|---|---|
| Status nach außen | `dvhub/energy/…`, `dvhub/battery/…`, `dvhub/solar/…`, `dvhub/price/…`, `dvhub/optimizer/…`, `dvhub/system/…` | DVhub, retained, alle 5 s | Messwerte und Zähler für Dashboards |
| **Steuerbefehle nach außen** | `dvhub/control/<ziel>` | DVhub, retained, alle 5 s | Was DVhub gerade will (Sollwerte), damit ein fremder Akku/Wechselrichter in HA oder Loxone daran hängen kann |
| **Eingänge von außen** | `dvhub/input/…` (Lesewerte) und `dvhub/control/<ziel>/set` (Befehle an die Anlage) | HA/Loxone liefern `input`, DVhub sendet `…/set` | Anlagen, deren Akku/PV/Zähler nur in HA oder Loxone existieren (Profil „Universal (DVhub-MQTT-Schema)") |
| **Befehle AN DVhub** | `dvhub/cmd/<ziel>` | HA/Loxone/Node-RED senden, DVhub führt aus | Bidirektionale Steuerung: die Regler der DVhub-Oberfläche als bedienbare HA-Entitäten (Akku-Sollwerte, Not-Halt, E-Auto, Wallbox, Geräte). Nur bei aktiver HA-Discovery, siehe Abschnitt 2b |

Payload ist überall eine **nackte Zahl** (`-2500`, `17.5`) bzw. `null`, wenn ein Wert unbekannt ist; Zeichenketten und Objekte sind JSON-kodiert. DVhub erfindet keine 0: `null` heißt „kein Wert", nicht „0 W".

---

## 1. Steuerbefehle nach außen: `dvhub/control/*`

DVhub schreibt seine Sollwerte über Modbus oder die MQTT-Bridge an die Anlage. Diese Topics **spiegeln** denselben Zustand — transparent, retained, alle `publishIntervalMs` (Standard 5 s). Sie sind die Schnittstelle, um einen Home-Assistant-Akku oder eine Loxone-Logik an die DVhub-/EOS-Entscheidungen zu hängen, ohne dass DVhub die Anlage selbst kennen muss.

| Topic | Einheit | Bedeutung |
|---|---|---|
| `dvhub/control/grid_setpoint_w` | W | Netz-Sollwert am Einspeisepunkt. Negativ = einspeisen/entladen, positiv = beziehen/laden, 0 = Nulleinspeisung |
| `dvhub/control/charge_current_a` | A | Maximaler Ladestrom (DC) |
| `dvhub/control/min_soc_pct` | % | Untere SoC-Grenze, unter die der Speicher nicht entladen werden soll |
| `dvhub/control/max_discharge_w` | W | Entladegrenze (AC). `0` = Entladung halten, `-1` = unbegrenzt |
| `dvhub/control/source` | Text | Herkunft des Sollwerts: `eos` (EOS-Plan), `optimizer` (interner Prognose-Optimizer), `market_automation` (Kleinmarkt-Automation), `rule` (manuelle Zeitplan-Regel), `override` (manueller Eingriff über die API), `default` (Grundzustand), `runtime` (Laufzeit-Schutz wie Abregelung/SoC-Boden), `none` |
| `dvhub/control/rule` | Text | Regel-ID, wenn eine Regel den Sollwert bestimmt (z. B. `opt-1789…-3`), sonst `null` |
| `dvhub/control/updated_at` | ISO-8601 | Zeitpunkt der letzten Sollwert-Änderung (Europe/Berlin-Anlage, UTC-Zeitstempel) |
| `dvhub/control/paused` | bool | `true`, wenn der Not-Halt aktiv ist — DVhub schreibt dann nichts an die Anlage (seit 1.0.10 auch keine §51-/DV-Abregelung, kein §14a) und gibt hier keine Vorgabe heraus (siehe „Im Not-Halt: keine Vorgabe“) |
| `dvhub/control/state` | JSON | Alle vier Ziele mit `{ value, source, at, origin }` in einem Objekt (`origin`: `active` = aktiver Sollwert, `readback` = Rücklesung der Anlage) |

### Grenzen des Netzbetreibers (§14a / EEBUS-Steuerbox)

Begrenzt der Netzbetreiber den Bezug (§14a, über die EEBUS-Steuerbox oder den Dimm-Eingang) oder die Einspeisung, setzt DVhub das selbst für Speicher, Wallbox und Einspeisebegrenzer um. Diese Topics spiegeln die Grenze, damit auch Geräte ohne EEBUS ihr folgen können — z. B. eine Wärmepumpe über Home Assistant oder eine Loxone-Logik.

| Topic | Einheit | Bedeutung |
|---|---|---|
| `dvhub/control/grid_limit/active` | bool | `true`, solange eine Bezugs- oder Einspeisegrenze gilt |
| `dvhub/control/grid_limit/source` | Text | `eebus` (Steuerbox), `relay` (Dimm-Eingang) oder `none` |
| `dvhub/control/grid_limit/consumption_w` | W | Bezugsgrenze am Netzanschluss für alle steuerbaren Verbraucher zusammen, `null` = keine Grenze |
| `dvhub/control/grid_limit/production_w` | W | Einspeisegrenze, `null` = keine Grenze |
| `dvhub/control/grid_limit/production_blocked` | bool | `true`, wenn die Einspeisung ganz gesperrt ist (Grenze ohne Einspeisebegrenzer) |
| `dvhub/control/grid_limit/state` | JSON | Alles in einem Objekt, dazu `budgetW`, `belowMinimum` und `shares` (Anteil je Gerät in W, wie DVhub die Bezugsgrenze aufteilt) |

`null` heißt „keine Grenze“ — nicht 0 W. Die Aufteilung in `shares` nennt nur Geräte, die DVhub kennt; ein eigenes Gerät richtet sich nach `consumption_w` abzüglich dessen, was die anderen gerade ziehen. Loxone bekommt dieselben Werte als `dvhub_control_grid_limit_*`-Zeilen.

Auflösung je Ziel: zuerst der zuletzt **gewollte** Wert aus dem Steuerpfad (auch wenn er gerade unverändert gehalten wird), sonst die Rücklesung der Anlage, sonst `null`.

Nicht im Schema: `feedExcessDcPv` und `dontFeedExcessAcPv`. Das sind Victron-Register (OvervoltageFeedIn, PreventFeedback) und ergeben für andere Hersteller keinen Sinn. Wer sie braucht, hat einen Victron-GX und damit Modbus.

### Im Not-Halt: keine Vorgabe

Wer diese Topics abholt und umsetzt, steuert mit. Deshalb gibt DVhub sie in drei Lagen **nicht** heraus — wie bei ausgeschaltetem DVhub („Werte laufen weiter“):

| Lage | Sollwert-Topics (`control/grid_setpoint_w` … `control/state`) | Grenzen-Topics (`control/grid_limit/*`) |
|---|---|---|
| Not-Halt aktiv (`control/paused` = `true`) | keine Vorgabe | keine Grenze (§14a ist im Not-Halt ausgesetzt) |
| Konfiguration ungültig (kaputtes oder fehlendes Herstellerprofil, kaputte `config.json`) | keine Vorgabe | laufen weiter |
| Lese-Modus (`DVHUB_READ_ONLY=1`) | keine Vorgabe | keine Grenze |

„Keine Vorgabe“ ist dieselbe Nutzlast wie bei einem DVhub ohne jeden Sollwert, auf denselben Topics (keins kommt dazu, keins fällt weg, weiter retained): die vier Sollwerte `null`, `control/source` = `none`, `control/rule` und `control/updated_at` = `null`, in `control/state` je Ziel `{ "value": null, "source": null, "at": null, "origin": null }`; bei den Grenzen `active` = `false`, `source` = `none`, Werte `null`, `production_blocked` = `false`, `shares` = `{}`. `control/paused` und alle Messwert-Topics (`energy/…`, `battery/…` samt `battery/min_soc_pct`, `solar/…`) laufen unverändert weiter. Nach dem Aufheben bzw. mit gültiger Konfiguration kommen die Sollwerte mit dem nächsten Takt wieder.

Den Grund gibt es per MQTT **nicht** als eigenes Topic: ein nur zeitweise gesetztes retained Topic bliebe nach dem Aufheben stehen, ein ständiges wäre im Normalbetrieb neu. Im Not-Halt zeigt ihn `control/paused`; für ungültige Konfiguration und Lese-Modus steht er in `GET /api/integration/loxone` bzw. `/api/integration/home-assistant` (`dvhub_control_suspended`: `not_halt`, `read_only`, `config_unsafe`) und in der Datenfluss-Übersicht. Eine Automation, die einen Akku nachführt, muss bei `null` in den eigenen Grundzustand gehen — die Beispiel-Automation unten tut bei `null` nichts, der Wechselrichter behält dann seinen letzten Wert; wer das nicht will, ergänzt einen Zweig für `null`.

**Direktvermarkter-Signal:** Per MQTT gibt DVhub das Signal des Direktvermarkters nicht heraus. In `GET /api/integration/loxone` bzw. `/api/integration/home-assistant` (`dvControlValue`, `forcedOff`) steht es im Not-Halt und im Lese-Modus auf `null`; bei ungültiger Konfiguration läuft es dort weiter, weil DVhub dann selbst nicht abregeln kann und die Weitergabe der einzige Weg ist, der Abregelung zu folgen ([LOXONE.md](LOXONE.md) A.4).

**Plan-Topics sind kein Steuerbefehl:** `optimizer/plan`, `optimizer/plan/ranges`, `optimizer/plan/current`, `optimizer/plan/next`, `optimizer/plan/next_start` und `optimizer/plan/slot_count` (Abschnitt 3) laufen im Not-Halt, bei ungültiger Konfiguration und im Lese-Modus **unverändert weiter** — mit den Slot-Werten, die der Optimizer geplant hat. Sie tragen nur Information; DVhub führt im Not-Halt nichts davon aus. Eine Automation darf sie deshalb **nicht als Steuerbefehl** benutzen (etwa den Wert von `plan/current` an einen Akku weiterreichen) — wer nachführen will, nimmt die `control/*`-Topics oben, die im Not-Halt „keine Vorgabe“ tragen.

### Home Assistant

Mit aktivierter Auto-Discovery (Integrationen → Home Assistant) erscheinen die Sollwerte automatisch als Sensoren `sensor.dvhub_control_grid_setpoint_w`, `…_charge_current_a`, `…_min_soc_pct`, `…_max_discharge_w`, `…_source`, `…_updated_at`. Beispiel-Automation, die einen fremden Akku (hier eine `number`-Entität des Wechselrichters) nachführt:

```yaml
automation:
  - alias: DVhub Netz-Sollwert an Akku weiterreichen
    trigger:
      - platform: state
        entity_id: sensor.dvhub_control_grid_setpoint_w
    condition:
      - condition: template
        value_template: "{{ states('sensor.dvhub_control_grid_setpoint_w') not in ['unknown', 'unavailable', 'null'] }}"
    action:
      - service: number.set_value
        target:
          entity_id: number.mein_wechselrichter_grid_setpoint
        data:
          value: "{{ states('sensor.dvhub_control_grid_setpoint_w') | int }}"
```

### Loxone

Der Text-Endpunkt `GET /api/integration/loxone` liefert dieselben Werte als flache Zeilen für einen **Virtual HTTP Input** (Kommando-Erkennung `dvhub_control_grid_setpoint_w=\v`):

```
dvhub_control_grid_setpoint_w=-2500
dvhub_control_charge_current_a=50
dvhub_control_min_soc_pct=20
dvhub_control_max_discharge_w=-1
dvhub_control_source=rule:abend-entladen
dvhub_control_rule=abend-entladen
dvhub_control_updated_at=2026-09-14T11:02:10.000Z
dvhub_control_paused=false
```

Im Not-Halt, bei ungültiger Konfiguration und im Lese-Modus stehen dort dieselben „keine Vorgabe“-Werte wie oben (`null`, `none`) und zusätzlich `dvhub_control_suspended=<Grund>`; die Zeile gibt es nur dann. Anleitung für Loxone: [LOXONE.md](LOXONE.md) A.4.

Die bisherigen Felder (`gridSetpointW`, `minSocPct`, `soc`, …) bleiben unverändert; `gridSetpointW` ist dort die Rücklesung der Anlage, `dvhub_control_grid_setpoint_w` der aktive Sollwert.

---

## 2. Eingänge von außen: Profil „Universal (DVhub-MQTT-Schema: HA/Loxone)"

Für Anlagen, deren Speicher, PV oder Zähler nur in Home Assistant oder Loxone erreichbar sind. Einstellungen → Verbindung → Hersteller: **Universal (DVhub-MQTT-Schema: HA/Loxone) — Beta**; Broker-URL und Topic-Prefix unter „MQTT-Bridge (Universal)". Das Profil ist die herstellerneutrale Alternative zur Venus-Bridge (`docs/DEYE-NODERED-BRIDGE.md`), gleicher Funktionsumfang.

> **Deye LP3:** Dafür gibt es einen fertigen Node-RED-Flow (Beta, noch an keinem echten Gerät getestet). Er nutzt **nicht** dieses Profil und nicht die Topics von dieser Seite, sondern „Universal (MQTT-Bridge)“: [DEYE-NODERED-BRIDGE.md](DEYE-NODERED-BRIDGE.md). Dort steht auch, wie du einen MQTT-Broker einrichtest.

### 2.1 Lesewerte, die der Lieferant publiziert (`dvhub/input/…`)

| Topic | Einheit | Pflicht | Bedeutung |
|---|---|---|---|
| `dvhub/input/grid/total_w` | W | ja* | Leistung am Netzübergabepunkt gesamt, **Bezug positiv**, Einspeisung negativ |
| `dvhub/input/grid/l1_w`, `l2_w`, `l3_w` | W | ja* | alternativ je Phase, Bezug positiv (* `total_w` **oder** Phasen) |
| `dvhub/input/battery/soc_pct` | % | ja | Ladezustand |
| `dvhub/input/battery/power_w` | W | ja | Batterieleistung, Laden positiv |
| `dvhub/input/pv/total_w` | W | empfohlen | PV-Leistung gesamt (ein Wert) — **oder** `dc_w` + `ac_*_w`, nicht beides |
| `dvhub/input/pv/dc_w` | W | empfohlen | PV-Leistung DC (MPPT) |
| `dvhub/input/pv/ac_l1_w`, `ac_l2_w`, `ac_l3_w` | W | optional | AC-gekoppelte PV je Phase |
| `dvhub/input/consumption/total_w` | W | optional | Hausverbrauch gesamt (Lastprognose, EOS) |
| `dvhub/input/consumption/l1_w`, `l2_w`, `l3_w` | W | optional | alternativ je Phase. Fehlt der Verbrauch ganz, leitet DVhub ihn ab: **PV + Bezug − Einspeisung − Batterie (Laden +)** |
| `dvhub/input/control/grid_setpoint_w`, `min_soc_pct`, `charge_current_a`, `max_discharge_w` | W / % / A / W | optional | Rücklesung der Sollwerte, wie die Anlage sie wirklich fährt (Schreib-Verifikation) |

Regeln:

- **Periodisch publizieren, nicht retained.** DVhub verwirft retained Replays bewusst (ein Replay beweist keine Frische). Ein Wert, der älter als `staleMaxAgeMs` ist (Profil: 90 s), gilt als unbekannt; dann hält DVhub die Entladung an, statt mit einem eingefrorenen SoC zu rechnen. Empfehlung: alle 5–10 s.
- Payload: nackte Zahl (`4200`, `-350.5`). JSON `{"value": 4200}` wird ebenfalls verstanden. `unavailable`, leer oder Text werden ignoriert.
- Phasen, die es nicht gibt, einfach nicht publizieren (1-phasige Anlage: nur `l1_w`).
- **Fällt der Zufluss aus** (keine frischen Netzwerte), meldet DVhub den Zähler als *ungültig* (Leitstand: „Netzwerte fehlen oder sind veraltet“) — nicht als 0 W. Die Regelung verlässt sich dann nicht auf erfundene Werte.
- **Broker:** Ist unter „MQTT-Bridge (Universal)“ keine Broker-URL eingetragen, nutzt DVhub den Broker der DVhub-MQTT-Integration (Integrationen → MQTT: eingebauter Broker oder dort hinterlegte Broker-URL). Home Assistant verbindet sich dann mit DVhub als MQTT-Broker bzw. mit demselben Mosquitto. Ist die MQTT-Integration aus und keine URL eingetragen, läuft der Eingang im **reinen HTTP-Push-Modus** (§2.3).

Home-Assistant-Beispiel (`configuration.yaml`, publiziert alle 10 s ohne retain):

```yaml
automation:
  - alias: DVhub Eingänge publizieren
    trigger:
      - platform: time_pattern
        seconds: "/10"
    action:
      - service: mqtt.publish
        data: { topic: dvhub/input/battery/soc_pct, payload: "{{ states('sensor.akku_soc') }}", retain: false }
      - service: mqtt.publish
        data: { topic: dvhub/input/battery/power_w, payload: "{{ states('sensor.akku_leistung') }}", retain: false }
      - service: mqtt.publish
        data: { topic: dvhub/input/grid/total_w, payload: "{{ states('sensor.netz_leistung') }}", retain: false }
      - service: mqtt.publish
        data: { topic: dvhub/input/pv/total_w, payload: "{{ states('sensor.pv_leistung') }}", retain: false }
      - service: mqtt.publish
        data: { topic: dvhub/input/consumption/total_w, payload: "{{ states('sensor.hausverbrauch') }}", retain: false }
```

### 2.2 Befehle, die DVhub an die Anlage sendet (`dvhub/control/<ziel>/set`)

| Topic | Einheit | Payload |
|---|---|---|
| `dvhub/control/grid_setpoint_w/set` | W | nackte Zahl |
| `dvhub/control/charge_current_a/set` | A | nackte Zahl |
| `dvhub/control/min_soc_pct/set` | % | nackte Zahl |
| `dvhub/control/max_discharge_w/set` | W | nackte Zahl (`0` halten, `-1` unbegrenzt) |

`…/set` ist der **Befehl** (nicht retained, QoS aus dem Profil), `dvhub/control/<ziel>` ohne `/set` der **retained Zustandsspiegel** aus Abschnitt 1 — dieselbe Trennung wie bei HA-Entitäten (command_topic / state_topic). Der Lieferant setzt den Befehl an seinem Gerät um und publiziert die Rücklesung nach `dvhub/input/control/<ziel>`; fehlt sie, kann DVhub den Schreibvorgang nicht verifizieren, steuert aber weiter.

Home-Assistant-Beispiel: Befehl entgegennehmen und an den Wechselrichter geben.

```yaml
automation:
  - alias: DVhub Befehl Netz-Sollwert ausführen
    trigger:
      - platform: mqtt
        topic: dvhub/control/grid_setpoint_w/set
    action:
      - service: number.set_value
        target: { entity_id: number.mein_wechselrichter_grid_setpoint }
        data: { value: "{{ trigger.payload | int }}" }
```

Loxone: ein **Virtual Output** mit MQTT-Gateway (z. B. Loxberry MQTT-Plugin) auf `dvhub/control/grid_setpoint_w/set` abonnieren; Lesewerte über dasselbe Gateway nach `dvhub/input/…` publizieren.

---

### 2.3 HTTP-Push (Loxone Virtueller Ausgang, HA `rest_command`, Skripte)

> Schritt-für-Schritt-Anleitung für Loxone (beide Richtungen, Fehlersuche): [LOXONE.md](LOXONE.md)

Dieselben Werte können statt per MQTT per HTTP an DVhub geschickt werden — ohne MQTT-Broker. Sie landen im selben Zwischenspeicher wie die MQTT-Eingänge (gleiche Frische-Regeln, gleiche Ableitungen).

1. Einstellungen → Freigaben → Kachel **„Eingang für Home Assistant / Loxone“** → **Push-Schlüssel erzeugen** (wird nur einmal angezeigt).
2. Senden an `http://<dvhub>/api/input/push` — `GET` mit Parametern (Loxone) oder `POST` mit JSON.
3. **Header `X-DVhub-Push-Key: <Schlüssel>`** ist Pflicht (alternativ `Authorization: Bearer <apiToken>`). Es gibt bewusst keinen LAN-Freibrief: gefälschte SoC-/Netzwerte würden die Batteriesteuerung beeinflussen.

| Feld | Einheit | Bedeutung |
|---|---|---|
| `grid_w` (`grid_l1_w` … `grid_l3_w`) | W | Netzübergabepunkt, **Bezug positiv** |
| `pv_w` | W | PV-Leistung gesamt |
| `battery_w` | W | Batterie, **Laden positiv** |
| `soc_pct` | % | Ladezustand (0–100) |
| `load_w` (`load_l1_w` … `load_l3_w`) | W | Hausverbrauch (optional, sonst abgeleitet) |

Antwort: `{"ok":true,"accepted":[…],"errors":[…]}` — unbekannte Felder und Werte außerhalb der Grenzen stehen in `errors`.

**Loxone:** Virtueller Ausgang, Adresse `http://<dvhub>`; je Wert ein Befehl oder alles in einem, z. B. Befehl bei EIN
`/api/input/push?grid_w=<v>&pv_w=<v2>&battery_w=<v3>&soc_pct=<v4>&load_w=<v5>`, im Feld **HTTP-Header** `X-DVhub-Push-Key: <Schlüssel>`. Alle 5–10 s senden (Werte gelten 90 s). Sollwerte von DVhub liest Loxone über `GET /api/integration/loxone` (`dvhub_control_*`).

**Home Assistant** (ohne MQTT), `configuration.yaml`:

```yaml
rest_command:
  dvhub_push:
    url: http://<dvhub>/api/input/push
    method: POST
    headers: { X-DVhub-Push-Key: !secret dvhub_push_key }
    content_type: application/json
    payload: >-
      {"grid_w": {{ states('sensor.netz_leistung') }}, "pv_w": {{ states('sensor.pv_leistung') }},
       "battery_w": {{ states('sensor.akku_leistung') }}, "soc_pct": {{ states('sensor.akku_soc') }}}
```
(dazu eine Automation mit `time_pattern` alle 10 s, die `rest_command.dvhub_push` aufruft.)

## 2b. Steuerbefehle AN DVhub: `dvhub/cmd/*` (bidirektional)

Seit 2026-09-26 nimmt DVhub Steuerbefehle über MQTT entgegen — damit erscheinen die Regler, die die DVhub-Oberfläche steuert, in Home Assistant als **bedienbare** Entitäten (`number`, `switch`, `select`) statt nur als Sensoren. Der Befehls-Namensraum `dvhub/cmd/…` ist bewusst getrennt von `dvhub/control/<ziel>` (retained Zustandsspiegel, Ausgang) und `dvhub/control/<ziel>/set` (Befehl an eine **fremde** Anlage, Ausgang) — keine Richtung kollidiert mit einer anderen.

**Aktivierung:** Die Steuerung ist genau dann scharf, wenn **Home-Assistant-Auto-Discovery aktiv** ist (Integrationen → Home Assistant) **und** DVhub nicht im Lese-Modus (`DVHUB_READ_ONLY=1`) läuft. Ist eine der Bedingungen nicht erfüllt, werden eingehende `cmd/*`-Nachrichten ignoriert (Audit-Log `mqtt_command_ignored`).

Payload: nackte Zahl (`number`), `ON`/`OFF` (`switch`; zusätzlich `true/false`, `1/0`) bzw. der Options-Text (`select`). Befehle **nicht retained** senden — ein Befehl ist eine einmalige Anweisung. DVhub verwirft retained `cmd/*`-Zustellungen (sonst würde der Broker sie bei jedem Reconnect erneut ausführen, z. B. einen alten Not-Halt aufheben).

| Command-Topic | HA-Entität | Payload | Wirkung (identisch zur API) |
|---|---|---|---|
| `dvhub/cmd/grid_setpoint_w` | `number.dvhub_set_grid_setpoint_w` | W | Netz-Sollwert setzen (wie `POST /api/control/write`) |
| `dvhub/cmd/charge_current_a` | `number.dvhub_set_charge_current_a` | A | Ladestrom-Grenze setzen |
| `dvhub/cmd/min_soc_pct` | `number.dvhub_set_min_soc_pct` | % | Min-SoC setzen (auf 5 %-Raster geklemmt) |
| `dvhub/cmd/max_discharge_w` | `number.dvhub_set_max_discharge_w` | W | Entladegrenze setzen (`0` halten, `-1` unbegrenzt) |
| `dvhub/cmd/emergency_stop` | `switch.dvhub_emergency_stop` | ON/OFF | Not-Halt an/aus (`POST /api/control/stop` bzw. `/resume`) |
| `dvhub/cmd/ev/optimize` | `switch.dvhub_ev_optimize` | ON/OFF | E-Auto von EOS mitplanen lassen |
| `dvhub/cmd/ev/only_when_plugged` | `switch.dvhub_ev_only_when_plugged` | ON/OFF | EV nur planen, wenn angesteckt |
| `dvhub/cmd/ev/target_soc_pct` | `number.dvhub_ev_target_soc_pct` | % | Ziel-Ladestand bei Abfahrt |
| `dvhub/cmd/ev/mode` | `select.dvhub_ev_mode` | off\|pv\|minpv\|now | Wallbox-Modus (evcc-Loadpoint aus der Config) |
| `dvhub/cmd/device/<id>` | `switch.dvhub_device_<id>` | ON/OFF | Schaltbares Gerät (Shelly) an/aus |

`<id>` ist die echte Geräte-ID aus der Geräteliste. Für jedes schaltbare Gerät (mit Relais-Zustand) legt die HA-Discovery automatisch einen `switch` an.

**Sicherheit:** Jeder `cmd/*`-Befehl läuft durch **denselben geprüften Pfad wie die HTTP-API** — der `applyControlTarget`-Chokepoint (`schedule-eval.js`) mit Wertegrenzen, Not-Halt-Gate, SoC-Boden-Clamp und `enabled`-Gate. Was MQTT nicht kann, kann auch die API nicht. Der **Broker-Zugang ist die Vertrauensgrenze**: Wer den Broker erreicht und HA-Discovery ist aktiv, kann steuern — den Broker also absichern (eigene Zugangsdaten, kein offener Port). Jeder ausgeführte, abgelehnte oder ignorierte Befehl landet im Audit-Log (`control_write`, `mqtt_command_rejected`, `mqtt_command_ignored`).

### Home-Assistant-Beispiel

Mit aktiver Auto-Discovery erscheinen die Entitäten automatisch unter dem Gerät „DVhub". Der Zustand wird aus den Spiegel-Topics (`control/*`, `ev/*`, `device/<id>/state`) zurückgelesen, sodass die HA-Bedienelemente den echten Wert zeigen. Manuell (ohne Discovery):

```yaml
mqtt:
  number:
    - name: DVhub Min-SoC
      command_topic: dvhub/cmd/min_soc_pct
      state_topic: dvhub/control/min_soc_pct
      min: 0
      max: 100
      step: 5
      unit_of_measurement: "%"
  switch:
    - name: DVhub Not-Halt
      command_topic: dvhub/cmd/emergency_stop
      state_topic: dvhub/control/paused
      payload_on: "ON"
      payload_off: "OFF"
      state_on: "true"
      state_off: "false"
```

---

## 3. Status nach außen (Bestand)

Unverändert seit INTG-02: `dvhub/energy/grid_power_w`, `grid_l1_w`…`l3_w`, `import_wh`, `export_wh`, `cost_eur`, `revenue_eur`; `dvhub/battery/soc_pct`, `power_w`, `min_soc_pct`; `dvhub/solar/pv_total_w`, `pv_dc_w`; `dvhub/price/epex_current_ct_kwh`; `dvhub/system/uptime_sec`, `meter_ok`, `victron_updated_at`. Alle retained, alle `publishIntervalMs`.

Optimizer (seit 2026-09-14 aus dem echten Optimizer-Zustand, nicht mehr nur aus der Kleinmarkt-Automation):

| Topic | Werte |
|---|---|
| `dvhub/optimizer/source` | `eos`, `internal` (Prognose-Optimizer), `auto` (Konfiguration „best", noch kein Lauf), `market_automation` (nur Kleinmarkt-Automation aktiv), `gated` (Lizenz fehlt), `none` |
| `dvhub/optimizer/status` | `active`, `starting` (aktiviert, erster Lauf steht aus), `error`, `disabled` |
| `dvhub/optimizer/last_run_at` | ISO-8601 des letzten Optimizer-Laufs (Kleinmarkt-Automation: Datum) oder `null` |
| `dvhub/optimizer/rules_count` | Anzahl der vom Optimizer erzeugten Zeitplan-Regeln |
| `dvhub/optimizer/error` | Fehlertext des letzten Laufs oder `null` |

Kodierung: Zeichenketten werden **roh** gesendet (`eos`, nicht `"eos"`), Zahlen, Booleans und `null` als JSON, Objekte als JSON. Die HA-Discovery-Entitäten tragen ein `value_template`, das `null` in „unbekannt" übersetzt.

### Der Plan: `dvhub/optimizer/plan`

Der Plan ist die Liste der vom Optimizer (EOS, interner Optimizer, Kleinmarkt-Automation) erzeugten Zeitplan-Slots, also das, was DVhub ausführen wird: „von … bis … → Befehl". Abgelaufene Slots fallen heraus, der laufende bleibt drin. Retained, alle `publishIntervalMs`.

Die Plan-Topics sind **Information, kein Steuerbefehl**: Sie laufen auch im Not-Halt, bei ungültiger Konfiguration und im Lese-Modus unverändert weiter, obwohl DVhub dann nichts davon ausführt. Eine Automation, die einen Akku nachführt, nimmt die `control/*`-Topics (Abschnitt 1), nicht den Plan.

| Topic | Inhalt |
|---|---|
| `dvhub/optimizer/plan` | JSON `{ source, generatedAt, slotMinutes, validFrom, validUntil, slotCount, rangeCount, slots: [...], devices: [] }` |
| `dvhub/optimizer/plan/ranges` | JSON mit `ranges: [...]`: aufeinanderfolgende Slots mit gleichem Befehl zu Bereichen „von … bis …" zusammengefasst (`{ start, end, action, value, slots }`, dazu `chargeReserveW` und `source`, wenn sie vom Plan abweicht). Kompakt, ohne Regel-IDs; das ist das Attribut-Topic für Home Assistant (16-KB-Grenze für Attribute) |
| `dvhub/optimizer/plan/current` | der gerade laufende Slot oder `null` |
| `dvhub/optimizer/plan/next` | der nächste Slot mit `startsInMin`, oder `null` |
| `dvhub/optimizer/plan/next_start` | ISO-8601 des nächsten Slot-Beginns oder `null` |
| `dvhub/optimizer/plan/slot_count` | Anzahl Slots |

Der Batterie-/Netz-Plan (`optimizer/plan`) enthält je Slot `target`, `value`, `action`, `start`, `end` — also **welcher Wert wann** gesetzt wird. Der EV-Ladeplan als eigenes Topic (`optimizer/plan/ev` mit den Ladestufen) ist als Folgearbeit vorgesehen: er wird sinnvoll dort erzeugt, wo der Optimizer ohnehin EOS abfragt (kein zusätzlicher EOS-Lauf im 5-s-Publisher). Bis dahin zeigt `dvhub/ev/mode` den aktiven Wallbox-Modus.

### E-Auto-Zustand (Rücklesung für die bidirektionalen `cmd/ev/*`)

| Topic | Werte |
|---|---|
| `dvhub/ev/optimize` | bool — E-Auto wird von EOS mitgeplant |
| `dvhub/ev/only_when_plugged` | bool — nur planen, wenn angesteckt |
| `dvhub/ev/target_soc_pct` | Ziel-SoC in % (nur wenn in Prozent geführt, sonst `null`) |
| `dvhub/ev/mode` | aktueller Wallbox-Modus (`off`/`pv`/`minpv`/`now`) oder `null` |
| `dvhub/device/<id>/state` | `ON`/`OFF` je schaltbarem Gerät (Shelly) |

Ein Slot:

```json
{ "start": "2026-09-14T16:00:00.000Z", "end": "2026-09-14T16:15:00.000Z",
  "target": "gridSetpointW", "value": -4000, "action": "export",
  "source": "eos", "rule": "opt-1789…-3" }
```

`action`: `export` (Netz-Sollwert < 0, einspeisen/entladen), `import` (> 0, beziehen/laden), `hold` (0), `export_surplus` (PV-Überschuss über die Ladereserve einspeisen; dann zusätzlich `chargeReserveW`, ggf. `targetSocPct`). `devices` ist reserviert für Geräte-Slots (`{ device, start, end, action: "on" | "off" }`), sobald EOS flexible Verbraucher (Geschirrspüler, Heizstab, Wallbox) plant.

Home Assistant: `sensor.dvhub_optimizer_plan` (Zustand = Anzahl Slots, Attribute = die Bereiche aus `plan/ranges`) und `sensor.dvhub_optimizer_plan_next` (Zeitstempel des nächsten Slots, Attribute = der Slot). Beispiel für eine Template-Karte:

```yaml
type: markdown
content: >-
  {% for r in state_attr('sensor.dvhub_optimizer_plan', 'ranges') %}
  {{ as_timestamp(r.start) | timestamp_custom('%H:%M') }}–{{ as_timestamp(r.end) | timestamp_custom('%H:%M') }}
  **{{ r.action }}** {{ r.value }} W
  {% endfor %}
```

Wer die Einzel-Slots braucht (eigene Automation, Node-RED), liest `dvhub/optimizer/plan` direkt vom Broker.

---

## 4. Sicherheit und Grenzen

- Der Steuerpfad bleibt DVhubs Verantwortung: Not-Halt, SoC-Boden, Negativpreis-Schutz und Frische-Disziplin greifen vor jedem `…/set`. Was nach außen geht, ist bereits geprüft.
- Wer `dvhub/control/<ziel>` (ohne `/set`) selbst publiziert, überschreibt nur den Spiegel — DVhub liest ihn nicht zurück.
- **Befehle an DVhub** gibt es seit 2026-09-26 über `dvhub/cmd/*` (Abschnitt 2b), aber nur bei aktiver Home-Assistant-Auto-Discovery und außerhalb des Lese-Modus. Sie laufen durch dieselben Gates wie die API; der Broker-Zugang ist die Vertrauensgrenze und gehört abgesichert. Die HTTP-API bleibt der zweite, unabhängige Weg.
- Im Lese-Modus (`DVHUB_READ_ONLY=1`) sendet DVhub keine `…/set`-Befehle und **führt keine `dvhub/cmd/*`-Befehle aus**; die `dvhub/control/<ziel>`-Spiegel werden weiter publiziert, tragen aber „keine Vorgabe“ (Abschnitt 1) — eine mitlesende Zweit-Instanz soll über abholende Geräte nicht mitsteuern.
- Broker-Zugang: der Hub verbindet mit den Zugangsdaten aus Integrationen → MQTT Hub; für das Eingangs-Profil gelten die Bridge-Einstellungen unter Einstellungen → Verbindung (eigene Verbindung, eigener Broker möglich).
