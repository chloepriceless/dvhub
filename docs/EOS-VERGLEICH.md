# EOS-Vergleich

Der EOS-Vergleich zeigt, wie schnell andere Geräte dieselbe EOS-Aufgabe rechnen wie DVhub. DVhub plant dabei unverändert mit seinem
eingebauten EOS. Ein eigener Dienst holt nach jedem Laufbeginn die Eingaben ab, spielt sie gleichzeitig auf bis zu fünf EOS-Geräten nach und
vergleicht Rechenzeit, Zielwert, Arbeitsspeicher und CPU-Last. Die Pläne der anderen Geräte werden nirgends verwendet, und der Dienst schreibt
nie an DVhub.

## Einrichten

1. In DVhub unter Einstellungen → EOS-Optimierung „EOS-Vergleich: Rechenpaket bereithalten“ einschalten (`optimizer.eosCompareEnabled`, ab
   Werk aus) und einen API-Token bereitlegen.
2. `tools/eos-vergleich/einstellungen.beispiel.json` kopieren und anpassen. Gebraucht wird Python ab 3.9, sonst nichts.
3. Den Token in eine Datei neben den Einstellungen legen (`chmod 600`) und als `token_datei` eintragen, oder als `DVHUB_TOKEN` übergeben.
4. `python3 tools/eos-vergleich/eos_vergleich.py einstellungen.json`, dann http://127.0.0.1:18610/ öffnen. Die Seite ist nur auf dem Rechner
   erreichbar, auf dem der Dienst läuft.

Die Ziele sollten nur für den Vergleich da sein: Der Dienst überschreibt dort Geräte, Prognosen und Messwerte. Ein EOS, das selbst eine Anlage
plant, gehört nicht in die Liste.

EOS speichert übertragene Einstellungen ab Werk nach einer Minute selbst in seine Datei; `POST /v1/config/reset` lädt diese Datei und bringt die
Geräte aus dem Vergleich deshalb wieder zurück. Der Dienst ersetzt jede Gerätegruppe als Ganzes, für ihn sind Reste ohne Belang. Wer das EOS
danach anders nutzt, überträgt die Gruppen ebenso (`PUT /v1/config/devices/batteries` usw.): `PUT /v1/config` und `…/batteries/<id>` ergänzen nur,
und zwei Akkus bei `max_batteries: 1` lehnt EOS beim Rechnen ab („exceeds configured maximum“).

### Arbeitsspeicher und CPU der Ziele

Je Ziel ist eine Messquelle möglich; ohne sie steht „nicht gemessen“ da.

| `messung` | Bedeutung |
|---|---|
| `{"art": "ssh", "ziel": "benutzer@host", "prozess": "eos", "takt_s": 2}` | liest über eine SSH-Verbindung je Lauf aus `/proc`; Anmeldung mit Schlüssel, auf dem Gerät wird nichts abgelegt |
| `{"art": "docker", "container": "eos", "prozess": "eos", "takt_s": 0.2}` | dasselbe über `docker exec` |

Fällt die Messung aus, läuft der Vergleich weiter und der Grund steht in den Hinweisen.

## Was verglichen wird

- **Rechenzeit:** `statistics.seconds`, die eigene Angabe des EOS. „Letzter Lauf“ ist die ganze Anfrage. Übertragung und Gesamtdauer stehen im
  Protokoll.
- **Suchdurchgänge:** Schon ein paar Sekunden späterer Beginn kann die Suche länger oder kürzer machen, auch auf demselben Gerät. Weicht die Zahl
  der Durchgänge von DVhub ab, steht das in den Hinweisen. Für ein Urteil über ein Gerät deshalb das Mittel aus vielen Läufen nehmen.
- **Kalt und warm:** Ein EOS mit passendem vorigem Plan beginnt damit (Warmstart). Beides wird getrennt gemittelt, das Verhältnis zu DVhub nur
  aus Läufen mit gleichem Start.
- **Zielwert in Euro:** kleiner ist besser. Kleine Abweichungen sind normal, weil die Ziele einige Sekunden später beginnen und die laufende
  Viertelstunde dann kürzer ist.
- **Arbeitsspeicher:** belegt plus ausgelagert, vor dem Lauf, als Spitze während des Laufs und danach. Beim Lauf auf DVhub ist es der ganze
  DVhub-Prozess, weil EOS dort eingebaut ist; daneben steht der Zuwachs.
- **CPU:** 100 % eines Kerns bedeutet einen voll beschäftigten Kern. Der zweite Wert bezieht sich auf alle Kerne des Geräts.

Rechnet ein Ziel noch am vorigen Paket, überspringt es das neue; gezählt wird das in der Spalte „Läufe“. Die anderen Ziele warten nicht darauf.
Lehnt ein Ziel einen Teil des Pakets ab, rechnet es dieses Paket nicht, und das Feld steht in den Hinweisen. Nimmt es ein Feld an, ohne es zu
übernehmen, steht auch das dort.

Das Protokoll (`laeufe.jsonl`) enthält je Paket und Ziel eine Zeile, ohne Eingaben und ohne Pläne.

## Das Paket

`GET /api/eos/vergleichspaket` liefert Eingaben und Ergebnis des letzten Laufs, nur mit Token, auch im Heimnetz: Darin stehen Verbrauch,
Ladestände und Abwesenheiten der Autos. Standort, Zugangsdaten und Adressen von Geräten sind nicht enthalten. Das Paket liegt nur im
Arbeitsspeicher; beim Ausschalten wird es verworfen.

Es entsteht beim Start jedes Laufs aus dem Zustand des eingebauten EOS, nicht aus einzelnen mitgeschriebenen Anfragen. DVhub überträgt an sein
EOS nur, was sich geändert hat; ein Mitschnitt wäre nach dem Einschalten unvollständig. `ergebnis` ist leer, solange DVhub noch rechnet.

## Unterschiede zu EOS 0.4.2

Das eingebaute EOS ist dem Stand 0.4.2 voraus. Der Dienst übersetzt:

| Im Paket | Auf EOS 0.4.2 |
|---|---|
| Lauf (`POST /v1/optimize`) | `POST /v1/energy-management/run` |
| Abwesenheiten der Autos als Zeiten | `vehicle_available`, ein Wert je Viertelstunde |
| alte Prognosen | werden vor dem Import gelöscht, sonst verlängerten sie die neuen |
| weiche Reserve, Aufschlag auf den Verbrauch (`reserve_mode`, `battery_reserve_value`) | gibt es nicht; dort gilt die Reserve als feste Untergrenze |

Bei weicher Reserve und beim Aufschlag löst das Ziel deshalb eine andere Aufgabe. Zeiten bleiben ungefähr vergleichbar, der Zielwert nicht; der
Dienst weist bei jedem solchen Lauf darauf hin.

## Prüfen

- `python3 tools/eos-vergleich/test_eos_vergleich.py` (ohne Netz und Gerät)
- `cargo test -p dvhub-optimizer --test eos_vergleich`
- Gegen ein echtes EOS: Pakete mit erfundenen Werten schreiben (`DVHUB_VERGLEICH_DUMP=<ordner>` vor dem Testbefehl), mit
  `eos_vergleich.py einstellungen.json --paket <name>.paket.json --loesungen <ordner>` abspielen, die Lösung als `<name>.fremd.json` daneben
  legen und den Test mit `DVHUB_VERGLEICH_NACH=<ordner>` wiederholen.
