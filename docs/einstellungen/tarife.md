# Tarife und Strompreise

Die Einstellungen dieser Seite stehen in den Einstellungen im Bereich **„Strompreise“**. DVhub braucht deinen
echten Bezugspreis für zwei Dinge:

- Der Planer entscheidet danach, wann der Akku lädt und entlädt.
- Die Historie rechnet damit deine Kosten und Ersparnis.

Zurück zur [Übersicht](README.md).

<a id="userEnergyPricing.mode"></a>
## Preislogik

- **Konfig-Pfad:** `userEnergyPricing.mode`
- **Werte:**
  - **Fester Bruttopreis** (`fixed`): ein kompletter Endkundenpreis je kWh, optional mit Zeitzonen.
  - **Dynamisch aus EPEX + Preisbestandteilen** (`dynamic`): DVhub rechnet den Bruttopreis je Viertelstunde aus
    dem Börsenpreis (Day-Ahead) und deinen Zuschlägen.
  - **Vom Stromanbieter** (`provider`): DVhub holt mit deinen Zugangsdaten die Viertelstundenpreise deines eigenen
    Vertrags (Tibber, LichtBlick, LUOX).

**Welche passt?** Hast du einen festen Preis, auch mit Tag- und Nachtzeiten: Fester Bruttopreis. Hast du einen
dynamischen Tarif und dein Anbieter wird unterstützt: Vom Stromanbieter, denn dann stimmen die Preise genau. Sonst:
Dynamisch mit deinen Zuschlägen.

<a id="userEnergyPricing.fixedGrossImportCtKwh"></a>
### Fester Bruttopreis (ct/kWh)

- **Konfig-Pfad:** `userEnergyPricing.fixedGrossImportCtKwh`
- Der vollständige Arbeitspreis mit MwSt, Netzentgelten, Umlagen, Abgaben und Steuern, so wie er auf der Rechnung
  steht. Ohne Grundgebühr.
- **Beispiel:** 32,92 ct/kWh.

<a id="userEnergyPricing.timeBands"></a>
### Zeitzonen (zeitvariabler Festpreis)

- **Konfig-Pfad:** `userEnergyPricing.timeBands`, auch je Preiszeitraum
- **Nur** bei „Fester Bruttopreis“. Höchstens 24 Zeitzonen.

Manche Festpreis-Tarife haben zu bestimmten Uhrzeiten einen anderen Preis, z. B. Octopus Heat oder Octopus Go. Eine
Zeitzone hat Beginn, Ende und Preis, optional Wochentage und Monate. Außerhalb aller Zeitzonen gilt der feste
Bruttopreis oben.

- Über Mitternacht zählt der Tag, an dem die Zeitzone beginnt: Fr 22:00–02:00 gilt auch Sa 01:00.
- Für den ganzen Tag wählst du 00:00 bis 24:00.
- Überschneiden sich Zeitzonen, gewinnt die obere.

Für Octopus Heat und Octopus Go gibt es Vorlagen. Sie setzen nur Zeiten und Namen, die Preise trägst du aus deinem
Vertrag ein. Sie hängen von der Postleitzahl ab.

**Beispiel Octopus Heat:**

| Zone | Zeit | Eintrag in DVhub |
|---|---|---|
| Niedrig | 02–06 und 12–16 Uhr | zwei Zeitzonen mit dem Niedrigpreis |
| Hoch | 18–21 Uhr | eine Zeitzone mit dem Hochpreis |
| Standard | übrige Zeit | fester Bruttopreis oben |

Passend dazu kannst du die [Reserve des Akkus](akku.md#optimizer.eosReserveWindows) auf die teuren Zeiten legen.

<a id="userEnergyPricing.periods"></a>
### Preiszeiträume

- **Konfig-Pfad:** `userEnergyPricing.periods`
- Für einen Tarifwechsel: Ein Zeitraum gilt von einem Tag bis zu einem Tag und hat eigenen Preis, eigene
  Grundgebühr und eigene Zeitzonen. Ohne Zeitraum gilt der Standard-Tarif.
- **Beispiel:** Bis 08.01. ein dynamischer Tarif, ab 09.01. ein Festpreis mit Zeitzonen. Den alten Tarif legst du als
  Zeitraum an, damit die Historie die alten Tage richtig rechnet.

<a id="userEnergyPricing.validFrom"></a>
### Standard-Tarif gilt ab

- **Konfig-Pfad:** `userEnergyPricing.validFrom` (JJJJ-MM-TT)
- Erster Tag, an dem der dynamische Tarif bzw. der Anbieterpreis des Standard-Tarifs gilt. Davor rechnet DVhub an
  Tagen ohne eigenen Zeitraum mit dem festen Bruttopreis, nie rückwirkend mit dem dynamischen Tarif.
- **Vorgabe:** leer = automatisch, ab dem ersten gespeicherten Anbieterpreis bzw. ab dem Tag nach dem letzten
  Festpreis-Zeitraum.

<a id="userEnergyPricing.baseFeeEurMonth"></a>
### Grundgebühr (€/Monat)

- **Konfig-Pfad:** `userEnergyPricing.baseFeeEurMonth`
- Feste Grundgebühr je Monat, brutto. Die Historie verteilt sie tageweise auf die Energiekosten. Der
  durchschnittliche Arbeitspreis bleibt ohne Grundgebühr. Ein Preiszeitraum hat seine eigene Grundgebühr.
- **Vorgabe:** leer = unbekannt.

<a id="userEnergyPricing.comparisonFixedCtKwh"></a>
### Vergleichs-Festpreis (ct/kWh)

- **Konfig-Pfad:** `userEnergyPricing.comparisonFixedCtKwh`, dazu `userEnergyPricing.comparisonFixedBaseFeeEurMonth`
- Mit diesem Festpreis vergleicht die Historie deinen dynamischen Tarif: Hättest du mit einem Festpreis mehr oder
  weniger bezahlt?
- **Vorgabe:** leer = automatisch. DVhub nimmt den Festpreis des letzten Festpreis-Zeitraums vor dem dynamischen
  Tarif, sonst den festen Bruttopreis des Standard-Tarifs.

## Dynamischer Tarif

Bei „Dynamisch aus EPEX + Preisbestandteilen“ rechnet DVhub je Viertelstunde:
(Börsenpreis + Aufschlag in Prozent + Energie-Aufschlag + Netzentgelte + Umlagen) × (1 + MwSt).

<a id="userEnergyPricing.dynamicComponents.energyMarkupPct"></a>
### Aufschlag auf den Börsenpreis (%)

- **Konfig-Pfad:** `userEnergyPricing.dynamicComponents.energyMarkupPct`, auch je Preiszeitraum
- **Werte:** 0 bis 100. Leer = 0.
- Manche Tarife rechnen Börsenpreis plus 3 %. Dann hier 3 eintragen. Bei negativem Börsenpreis zählt der Betrag: der
  Aufschlag macht den Preis nicht noch negativer. Jeder Preiszeitraum hat seinen eigenen Wert.
- **Beispiel:** Börse 7,97 ct, 3 %, Energie-Aufschlag 2,739 ct, Netzentgelte 8,5 ct, Umlagen 3 ct, MwSt 19 %:
  (7,97 × 1,03 + 2,739 + 8,5 + 3) × 1,19 = 26,71 ct/kWh.
- Beim Preis vom Stromanbieter rechnet DVhub diesen Aufschlag nicht.

<a id="userEnergyPricing.dynamicComponents.energyMarkupCtKwh"></a>
### Energie-Aufschlag (ct/kWh)

- **Konfig-Pfad:** `userEnergyPricing.dynamicComponents.energyMarkupCtKwh`
- Der Aufschlag deines Anbieters je kWh, ohne Netzentgelte und Umlagen.

<a id="userEnergyPricing.dynamicComponents.gridChargesCtKwh"></a>
### Netzentgelte (ct/kWh)

- **Konfig-Pfad:** `userEnergyPricing.dynamicComponents.gridChargesCtKwh`
- Netzentgelte und vergleichbare Netzbestandteile je kWh. Mit § 14a Modul 3 gilt in dessen Fenstern stattdessen der
  Wert des Fensters (siehe unten).

<a id="userEnergyPricing.dynamicComponents.leviesAndFeesCtKwh"></a>
### Umlagen und Abgaben (ct/kWh)

- **Konfig-Pfad:** `userEnergyPricing.dynamicComponents.leviesAndFeesCtKwh`
- Alle weiteren verbrauchsabhängigen Bestandteile, die nicht im Börsenpreis stecken, z. B. Stromsteuer und Umlagen.

<a id="userEnergyPricing.dynamicComponents.vatPct"></a>
### MwSt (%)

- **Konfig-Pfad:** `userEnergyPricing.dynamicComponents.vatPct`
- Mehrwertsteuer auf die Summe aus Börsenpreis und Bestandteilen, in Deutschland 19 %.

## Preis vom Stromanbieter

<a id="userEnergyPricing.provider.name"></a>
### Anbieter

- **Konfig-Pfad:** `userEnergyPricing.provider.name`
- **Werte:**
  - **Tibber:** über die offizielle Schnittstelle, mit einem Zugangsschlüssel von developer.tibber.com.
  - **LichtBlick ÖkoStrom Dynamic:** über das Backend der LichtBlick-App, inoffiziell.
  - **LUOX Dynamisch:** über das Kundenportal, inoffiziell. Die Zugangsdaten stehen unter Einstellungen → LUOX.

Zugangsdaten bleiben auf deiner Box. Inoffizielle Wege können ausfallen, wenn der Anbieter seine App ändert.

<a id="userEnergyPricing.provider.priceBasis"></a>
### Der Anbieterpreis ist …

- **Konfig-Pfad:** `userEnergyPricing.provider.priceBasis`
- **Werte:**
  - **der Endpreis** (`gross_total`): DVhub nimmt den Preis, wie er ist. Ein § 14a Modul 3 wird dann nicht
    zusätzlich verrechnet.
  - **nur der Energiepreis netto** (`net_energy`): DVhub rechnet wie beim dynamischen Tarif, mit dem Anbieterpreis
    statt des Börsenpreises.

<a id="userEnergyPricing.usesParagraph14aModule3"></a>
## § 14a Modul 3 (zeitvariables Netzentgelt)

- **Konfig-Pfad:** `userEnergyPricing.usesParagraph14aModule3`, dazu `userEnergyPricing.module3Windows.window1` bis
  `window3`
- Mit Modul 3 berechnet dein Netzbetreiber zu bestimmten Zeiten ein anderes Netzentgelt. Bis zu drei Fenster mit
  Beginn, Ende (HH:MM), Name und Preis.
- **Preis im Fenster:** das Brutto-Netzentgelt des Netzbetreibers. Beim dynamischen Tarif ersetzt es das normale
  Netzentgelt. Beim Festpreis gilt der Wert als kompletter Bezugspreis im Fenster.

Ob dein Anbieter Modul 3 überhaupt weitergibt, steht in deinem Vertrag. Viele Anbieter geben nur Modul 1 (pauschale
Ermäßigung) weiter. Dann trägst du hier nichts ein.

## Interne Kosten

<a id="userEnergyPricing.costs.pvCtKwh"></a>
### PV-Kosten (ct/kWh)

- **Konfig-Pfad:** `userEnergyPricing.costs.pvCtKwh`
- Deine eigenen Stromgestehungskosten je kWh PV-Strom.

<a id="userEnergyPricing.costs.batteryBaseCtKwh"></a>
### Akku-Basispreis (ct/kWh)

- **Konfig-Pfad:** `userEnergyPricing.costs.batteryBaseCtKwh`
- Was eine kWh aus dem Akku kostet, z. B. durch Verschleiß, ohne Verlustaufschlag. Der Planer rechnet genau mit
  diesem Wert. Je höher er ist, desto größer muss ein Preisunterschied sein, damit sich das Entladen lohnt.

<a id="userEnergyPricing.costs.batteryLossMarkupPct"></a>
### Akku-Verlustaufschlag (%)

- **Konfig-Pfad:** `userEnergyPricing.costs.batteryLossMarkupPct`
- Nur für DVhubs eigene Kostenrechnung (Preisvergleich, Historie). Der Planer bekommt ihn nicht, denn Lade- und
  Entladeverluste rechnet er selbst über den Wirkungsgrad. Sonst zählten sie doppelt.

## Marktprämie und Einspeisung

<a id="optimizer.tariff.feedInMode"></a>
### Einspeise-Modus

- **Konfig-Pfad:** `optimizer.tariff.feedInMode` (in den Einstellungen unter „Einspeisung & Tarif“)
- **Werte:**
  - **Spot** (`spot`): Direktvermarktung, die Einspeisung zählt zum Börsenpreis.
  - **Fest (EEG)** (`fixed`): feste Einspeisevergütung.
- **Vorgabe:** Der Planer rechnet ohne Eintrag mit „Fest“. Die Historie rechnet erst dann mit einer festen Vergütung,
  wenn der Modus gespeichert **und** ein Satz eingetragen ist. Sonst nimmt sie den Börsenpreis.

<a id="optimizer.tariff.feedInCtKwh"></a>
### Feste Einspeisevergütung (ct/kWh)

- **Konfig-Pfad:** `optimizer.tariff.feedInCtKwh`, 0 bis 100
- Dein Satz laut Abrechnung des Netzbetreibers. Planer, Historie, „Erlös heute“ und die Karten der Historie rechnen mit
  demselben Wert. Er geht auch vor einem von Hand eingetragenen anzulegenden Wert. Änderst du den Satz oder sein Datum in
  der Oberfläche, speichert sie den angezeigten Modus „Fest“ mit. Über die Schnittstelle setzt du beides.
- Die Historie rechnet jede Viertelstunde ungerundet und rundet erst die Summe. Änderst du den Satz, rechnet sie alle
  Monate und Jahre neu.
- Zur festen Vergütung gibt es keine Marktprämie. War der ganze Zeitraum fest vergütet, zeigt die Historie nur die
  Einspeisevergütung. Liegt ein Wechsel aus der Direktvermarktung darin, bleiben Marktprämie und Vergleichswerte
  stehen, nur „DV-Mehrerlös“, „DV-Kosten“ und „Netto DV-Vorteil“ entfallen.
- **Negative Börsenpreise:** Kürzt § 51 EEG deine Anlage (nach Inbetriebnahme und Größe in „Meine Anlage“), zählt die
  Einspeisung in diesen Zeiten 0 ct. Sonst gilt der feste Satz weiter. Der Planer rechnet bei negativen Preisen immer mit
  0 ct, er speist dann also eher weniger ein.
- **Fehlt ein Börsenpreis:** Ohne § 51-Kürzung zählt der feste Satz trotzdem. Mit Kürzung ist offen, ob es Geld gab, und
  die Viertelstunde zählt als „Preis fehlt“.
- **Vorgabe:** leer. Der Planer nimmt dann 7,78 ct, die Historie den Börsenpreis.
- **Beispiel:** 28,74 ct/kWh.

<a id="optimizer.tariff.feedInValidFrom"></a>
### Feste Vergütung gilt ab

- **Konfig-Pfad:** `optimizer.tariff.feedInValidFrom` (JJJJ-MM-TT)
- Davor zählt der Börsenpreis, in der Historie und im Planer. Der Tag beginnt um Mitternacht in der eingestellten
  Zeitzone der Anlage.
- **Vorgabe:** leer = für die ganze Historie, denn eine EEG-Vergütung gilt ab Inbetriebnahme 20 Jahre.
- Trag den Tag ein, wenn du aus der Direktvermarktung in die feste Vergütung gewechselt bist.

<a id="userEnergyPricing.marketValueMode"></a>
### Marktwert-Modus

- **Konfig-Pfad:** `userEnergyPricing.marketValueMode`
- Ob DVhub die Marktprämie mit dem Jahres- oder dem Monatsmarktwert rechnet. Fehlt der amtliche Wert noch, rechnet
  DVhub vorläufig mit dem laufenden Wert und kennzeichnet das.

<a id="referenceData.applicableValueSource"></a>
### Quelle der anzulegenden Werte

- **Konfig-Pfad:** `referenceData.applicableValueSource`
- **DVhub (dvhub.online):** fertig geprüfte Werte, eine kleine Anfrage pro Woche. Ist dvhub.online nicht
  erreichbar, holt DVhub sie direkt bei der Bundesnetzagentur.
- **Direkt von der Bundesnetzagentur:** ohne dvhub.online. DVhub lädt die Veröffentlichungen selbst.
- Geholt wird nur, wenn in „Meine Anlage“ Inbetriebnahme und Anlagengröße eingetragen sind.

<a id="userEnergyPricing.applicableValueOverrideCtKwh"></a>
### Anzulegender Wert (ct/kWh), manuell

- **Konfig-Pfad:** `userEnergyPricing.applicableValueOverrideCtKwh`
- Leer = automatisch aus den Daten der Bundesnetzagentur und deinen PV-Anlagen. Nur eintragen, wenn diese Daten fehlen
  oder falsch sind.
- **Beispiel:** 29,7 kWp, Inbetriebnahme 01/2026, Teile mit 10 kWp und 19,7 kWp:
  (10 × 8,26 + 19,7 × 7,20) / 29,7 = 7,56 ct/kWh. Nicht der Satz der festen Vergütung, der liegt 0,4 ct darunter.
