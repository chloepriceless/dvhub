# OHMRAKEL42 und die weiche Reserve in DVhub 1.1

Stand 17. Dezember 2026 · [EOS-PR #1689](https://github.com/Akkudoktor-EOS/EOS/pull/1689) bis [`bbbb9df7`](https://github.com/Akkudoktor-EOS/EOS/commit/bbbb9df7e600f9c81cd50139a14d9ea5039c1647). Die Umsetzung läuft im Rust-Planer von DVhub.

## Einrichtung

Unter **Einstellungen → Akku-Grenzen → Reserve für ungeplanten Verbrauch** die Option **Weich** auswählen, den gewünschten Ladestand eintragen und **Wert der Reserve** leer lassen. Bei einem zeitvariablen Festpreis nutzt OHMRAKEL die hinterlegten Preisbänder. Bei einem dynamischen Tarif nutzt es die für das jeweilige Zeitintervall berechneten Bezugspreise. Die Freigabe für Netzladen bleibt erforderlich.

Der Prozentwert ist ein Planungsziel. Der Akku darf bei zusätzlichem Verbrauch darunter fallen. Die untere Akku-Grenze bleibt verbindlich. Ohne eigenen Zeitplan gilt das Ziel täglich von 6 bis 22 Uhr Ortszeit. Ein Beispiel für eine Reserve von 50 % von 5 Uhr bis Mitternacht ist dieser Auszug aus der Konfiguration.

```json
{
  "optimizer": {
    "eosReserveMode": "soft",
    "eosReserveSocPct": 50,
    "eosReserveWindows": [{"start": "05:00", "end": "00:00"}]
  }
}
```

Eine explizite Angabe in **ct/kWh** ersetzt die Automatik. Beispielsweise entsprechen `optimizer.eosReserveValueCtKwh = 20` in DVhub dem EOS-Wert `optimization.penalties.battery_reserve_value = 0.20` in EUR/kWh. Der Wert bewertet eine fehlende kWh und ist keine direkte Preisgrenze für den Einkauf. Ein hoher Wert kann auch bei konstantem Bezugspreis Netzladen auslösen. Null setzt den Wert auf null. Ein leeres Feld schaltet zurück auf Automatik.

## Was die Automatik entscheidet

- Die günstigste kWh kostet nach Lade- und Entladeverlusten mehr als der Einkaufspreis. Ist sie günstiger als der teuerste Bezug im Plan, verwendet die Automatik den Mittelwert dieser beiden Kosten, mindestens null. Bei 16,5 und 26,5 ct/kWh sowie 90 % Gesamtwirkungsgrad ergibt das rund 22,42 ct/kWh. Für die Reserve lohnt dann ein Netzbezug unter rund 20,18 ct/kWh.
- Deckt die Preisspanne die Verluste nicht, berücksichtigt die Automatik die entgangene Einspeisevergütung. Nur Solarüberschuss kann dann die Reserve wirtschaftlich auffüllen. Das gilt auch bei konstantem positivem Preis.
- Je Akku wird simuliert, wie viel sich durch Halten, PV und günstigen Netzbezug erreichen lässt. Der Plan bewertet höchstens diesen Ladestand. Ein verpasstes Nachtfenster löst deshalb keine teure Ersatzladung allein für die Reserve aus. Laden für eine spätere Preisspitze bleibt möglich.
- Fenster ohne ausreichende Nachlademöglichkeit dazwischen teilen sich die gespeicherte Energie. Der größte Fehlbetrag zählt einmal. Erst mehr als ein Prozentpunkt möglicher Nachladung trennt die Fenster. In den Lücken gilt kein zusätzliches Ziel.
- Bei der nächsten Planung zählen Abweichungen außerhalb des durch Plan und Entladefreigabe erwarteten Bereichs. Eine Abweichung bis zu einem Prozentpunkt wird vorgemerkt. Kleine Abweichungen summieren sich mit Vorzeichen, damit gerundete Messungen und anhaltender Mehrverbrauch unterschiedlich wirken.

## Prüfung und Grenzen

Die [Integrationstests](../../../crates/dvhub/tests/review_11.rs) nutzen simulierte Marktpreise, die DVhub-Tarifberechnung, den lokalen OHMRAKEL-Dienst und die Übergabe an einen simulierten Scheduler. Der Akku hat 10 kWh, startet bei 50 % und soll von 19 bis 22 Uhr 75 % halten. Der Verbrauch liegt bei 70 W ohne PV. Der Bezug kostet 30 ct/kWh, in der günstigen Stunde 10 ct/kWh.

| Tarif | Günstig | Erwartete Ladung für die Reserve |
| --- | --- | --- |
| Zeitvariabler Festpreis bei gegenläufigem Börsenpreis | 15–16 Uhr | Nur im Zeitband |
| Dynamisch | 15–16 Uhr | Nur in dieser Stunde |
| Dynamisch mit verschobenem Preisfenster | 18–19 Uhr | Nur in dieser Stunde |

Jeder Fall läuft zusätzlich ohne Reserve und mit gesperrtem Netzladen. In diesen Kontrollläufen genügt der Startstand für den Verbrauch und es gibt keine Netzladung.

Ein separater Vergleich prüft 29 ct/kWh vor einer Preisspitze von 40 ct/kWh. Die Ladung für den späteren Verbrauch bleibt erhalten. Die zusätzliche Reserve löst in der teureren Phase keine wesentliche Mehrladung aus.

Die [Tagesläufe](../../../crates/dvhub-optimizer/tests/weiche_reserve.rs) prüfen auch Heat, Go, Modul 3, PV, zusätzliche Last und Neuplanung. Die [Kerntests](../../../crates/eos-ohmrakel/tests/weiche_reserve.rs) prüfen unter anderem mehrere Fenster und Akkus.

DVhub behält seine eigene Suche und die lokale Halteregel für einen einzelnen Akku. Bei einem Neustart geht der bisherige Verlauf verloren. Die Tests simulieren Prognosen und Messwerte. Eine Messung am realen Wechselrichter steht aus.

## Ergebnis vom 17. Dezember 2026

195 ausgewählte Rust-Tests und 16 Tests für Oberfläche und Einbindung bestanden. Drei als Übersicht oder Laufzeitmessung markierte Hilfsaufrufe blieben deaktiviert. Die Formatprüfung der geänderten Rust-Dateien und Clippy für die geprüften DVhub-Komponenten liefen ohne Fehler.

## Tests wiederholen

Im Rust-Worktree mit eingerichtetem Builder und der passenden Node-Referenz für den Einbindungstest liefen diese Prüfungen.

```sh
scripts/in-builder.sh cargo test --locked -p dvhub-optimizer -p dvhub-config --lib
scripts/in-builder.sh cargo test --locked --workspace --no-fail-fast \
  --test review_11 --test weiche_reserve --test zeitzonen_eos --test eos_config_sync \
  --test vektoren_ohm --test ohm_engine --test ohm_kernel -- --test-threads=10
node scripts/test-ui-reserve.js
NODE_PUBLIC="$NODE_REF_DIR/public" python3 -I scripts/test-ui-einhaengen.py
```
