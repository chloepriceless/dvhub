// OverlayTests.swift — Überblick mit Netzwerten, Markt mit überlagertem Preis-
// und Energiediagramm, EOS-Plan im Reiter Plan. Läuft an der Demo: ohne Netz,
// ohne gekoppelte Anlage. Bildschirmfotos mit DVHUB_SHOTS (siehe Shots).

import UIKit
import XCTest

final class OverlayTests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        XCUIDevice.shared.orientation = .portrait
    }

    override func tearDown() {
        // Keine laufende Demo hinterlassen.
        app = XCUIApplication()
        app.launchArguments = Demo.off
        app.launch()
        app.terminate()
    }

    private func launch(_ tab: String, appearance: String, shiftHours: Double? = nil, extra: [String] = []) {
        app = XCUIApplication()
        // Mittags: Die Beispielanlage hat dann Erzeugung, Bezug und Einspeisung hinter sich.
        let hour = Calendar.current.component(.hour, from: Date())
        app.launchArguments = ["-AppleLanguages", "(de)", "-AppleLocale", "de_DE", "-navPlacement", "auto", "-appearance", appearance,
                               "-DVHUB_DEMO", "on", "-DVHUB_TAB", tab] + (shiftHours.map { ["-DVHUB_DEMO_SHIFT", String($0)] } ?? (hour < 9 ? ["-DVHUB_DEMO_SHIFT", String(15 - hour)] : [])) + extra
        // Bilder mit „Transparenz reduzieren“ zählen nur, wenn die Einstellung auf dem Gerät wirklich an ist.
        if ProcessInfo.processInfo.environment["DVHUB_REDUCE_TRANSPARENCY"] == "YES" {
            XCTAssertTrue(UIAccessibility.isReduceTransparencyEnabled, "„Transparenz reduzieren“ ist nicht an")
        }
        app.launch()
    }

    private func any(_ id: String) -> XCUIElement { app.descendants(matching: .any)[id].firstMatch }

    /// Rollen, bis `el` frei zwischen Titel und unterer Leiste steht.
    private func reveal(_ el: XCUIElement, tries: Int = 14) {
        let win = app.windows.firstMatch
        for _ in 0..<tries {
            if el.exists, el.frame.minY > 120, el.frame.maxY < win.frame.maxY - 100 { return }
            let up = !el.exists || el.frame.maxY >= win.frame.maxY - 100
            win.coordinate(withNormalizedOffset: CGVector(dx: 0.97, dy: up ? 0.68 : 0.45))
                .press(forDuration: 0.02, thenDragTo: win.coordinate(withNormalizedOffset: CGVector(dx: 0.97, dy: up ? 0.45 : 0.6)),
                       withVelocity: .slow, thenHoldForDuration: 0.1)
        }
    }

    func testDashboardLight() throws { try dashboard("light") }
    func testDashboardDark() throws { try dashboard("dark") }
    func testMarketLight() throws { try market("light") }
    func testMarketDark() throws { try market("dark") }

    private func dashboard(_ mode: String) throws {
        launch("dashboard", appearance: mode)
        XCTAssertTrue(any("connectionState").waitForExistence(timeout: 60))

        // Bezug und Einspeisung: zwei Kacheln mit eigenem Zählerwert.
        let imported = app.staticTexts["importToday"].firstMatch
        XCTAssertTrue(imported.waitForExistence(timeout: 30), "Kachel Netzbezug fehlt")
        expectation(for: NSPredicate(format: "label CONTAINS 'kWh'"), evaluatedWith: imported)
        expectation(for: NSPredicate(format: "label CONTAINS 'kWh'"), evaluatedWith: app.staticTexts["exportToday"].firstMatch)
        waitForExpectations(timeout: 40)
        XCTAssertTrue(app.buttons["card.Netzbezug"].exists)
        XCTAssertTrue(app.buttons["card.Einspeisung"].exists)
        Shots.take("ueberblick-\(mode)", app: app, defaultPose: "ui")

        // Preis und Energie in einem Diagramm stehen im Markt (testMarket…): Die Preiszeile führt dorthin.
        let price = app.buttons["marketCard"].firstMatch
        expectation(for: NSPredicate(format: "label CONTAINS 'ct'"), evaluatedWith: price)
        waitForExpectations(timeout: 30)
        reveal(price, tries: 4)
        price.tap()
        XCTAssertTrue(app.staticTexts["marketNowPrice"].firstMatch.waitForExistence(timeout: 20), "Preiszeile öffnet den Markt nicht")
        app.terminate()

        // Der EOS-Plan steht im Reiter „Plan“, mit Diagramm und Zeitpunkt.
        launch("plan", appearance: mode)
        let plan = any("eosPlanChart")
        XCTAssertTrue(plan.waitForExistence(timeout: 60), "EOS-Plan fehlt im Plan")
        XCTAssertTrue(app.navigationBars["Plan"].exists)
        reveal(plan)
        XCTAssertTrue(any("eosPlanInfo").exists, "Zeitpunkt des Plans fehlt")
        Shots.take("plan-eos-\(mode)", app: app, defaultPose: "ui")
    }

    private func market(_ mode: String) throws {
        launch("market", appearance: mode)
        XCTAssertTrue(app.staticTexts["marketNowPrice"].firstMatch.waitForExistence(timeout: 60))
        try tapChangesReadout(chart: "priceChart", shot: "markt-\(mode)")
        XCTAssertFalse(any("energyChart").exists, "Energie steht noch in einem eigenen Diagramm")
        let totals = any("energyTotals")
        reveal(totals)
        XCTAssertTrue(totals.exists)
        let forecast = any("forecastChart")
        reveal(forecast)
        XCTAssertTrue(forecast.exists, "Preisprognose bleibt eine eigene Karte")
        Shots.take("markt-prognose-\(mode)", app: app, defaultPose: "ui")
    }

    func testChargePlanAndTariffLight() throws { try chargePlanAndTariff("light") }
    func testChargePlanAndTariffDark() throws { try chargePlanAndTariff("dark") }

    private func chargePlanAndTariff(_ mode: String) throws {
        // E-Auto an einem Werktag um 9:30 Uhr: Nach der Fahrt plant die Beispielanlage das Laden.
        var day = Calendar.current.startOfDay(for: Date())
        repeat { day = Calendar.current.date(byAdding: .day, value: 1, to: day)! } while Calendar.current.isDateInWeekend(day)
        let morning = Calendar.current.date(bySettingHour: 9, minute: 30, second: 0, of: day)!
        launch("ev", appearance: mode, shiftHours: morning.timeIntervalSinceNow / 3600)
        XCTAssertTrue(any("ev.plan").waitForExistence(timeout: 60), "Ladeplan fehlt")
        let chart = any("ev.planChart")
        XCTAssertTrue(chart.waitForExistence(timeout: 20))
        reveal(chart)
        XCTAssertTrue(any("ev.planSteps").exists, "keine Ladezeiten")
        let readout = any("ev.planReadout")
        let before = readout.label
        chart.coordinate(withNormalizedOffset: CGVector(dx: 0.7, dy: 0.5)).tap()
        wait(for: [expectation(for: NSPredicate { _, _ in readout.label != before }, evaluatedWith: nil)], timeout: 10)
        XCTAssertTrue(readout.label.contains("kWh"), readout.label)
        Shots.take("eauto-\(mode)", app: app, defaultPose: "ui")
        app.terminate()

        // Historie, Monat: Durchschnitt, Vergleich mit Vorzeichen und Bezug.
        launch("history", appearance: mode, extra: ["-DVHUB_HISTORY", "month"])
        let average = app.staticTexts["tariffAverage"].firstMatch
        XCTAssertTrue(average.waitForExistence(timeout: 90), "Arbeitspreis fehlt")
        XCTAssertTrue(average.label.contains("ct/kWh"), average.label)
        let compare = any("tariffCompare")
        reveal(compare)
        XCTAssertTrue(compare.label.contains("Festpreis"), compare.label)
        Shots.take("historie-\(mode)", app: app, defaultPose: "ui")
    }

    // MARK: Ohne Werte

    func testEmptyValuesLight() throws { try emptyValues("light") }
    func testEmptyValuesDark() throws { try emptyValues("dark") }

    /// Ohne Werte steht „–“ oder ein Hinweis, nie eine 0, und es erscheint kein Fehler.
    private func emptyValues(_ mode: String) throws {
        let empty = ["-DVHUB_DEMO_EMPTY", "YES"]
        launch("dashboard", appearance: mode, extra: empty)
        let imported = app.staticTexts["importToday"].firstMatch, exported = app.staticTexts["exportToday"].firstMatch
        XCTAssertTrue(imported.waitForExistence(timeout: 60))
        // Erst wenn der volle Status da ist, sagt „–“ etwas aus: So lange warten, dass er sicher gelesen wurde.
        sleep(6)
        XCTAssertEqual(imported.label, "–")
        XCTAssertEqual(exported.label, "–")
        // Auch Erlös und Kosten: Die 0 der Box ist ohne Zählerwert kein Messwert.
        let money = app.buttons["moneyCard"].firstMatch
        reveal(money)
        XCTAssertTrue(money.label.contains("–") && !money.label.contains("€"), money.label)
        Shots.take("leer-ueberblick-\(mode)", app: app, defaultPose: "ui")
        app.terminate()

        launch("plan", appearance: mode, extra: empty)
        XCTAssertTrue(any("eosPlanState").waitForExistence(timeout: 60), "keine Auskunft zum EOS-Plan")
        XCTAssertTrue(any("eosPlanState").label.contains("antwortet gerade nicht"), any("eosPlanState").label)
        Shots.take("leer-plan-eos-\(mode)", app: app, defaultPose: "ui")
        app.terminate()

        launch("market", appearance: mode, extra: empty)
        XCTAssertTrue(any("priceChart").waitForExistence(timeout: 60), "Börsenpreise gibt es auch ohne Werte der Anlage")
        XCTAssertTrue(any("energyState").waitForExistence(timeout: 30), "kein Hinweis zu den fehlenden Energiemengen")
        reveal(any("priceChart"))
        Shots.take("leer-markt-\(mode)", app: app, defaultPose: "ui")
        reveal(any("forecastChart"))
        XCTAssertTrue(any("forecastChart").exists)
        XCTAssertFalse(any("importOutlookState").exists, "403 zur Prognose ist kein Fehler und kein Hinweis")
        app.terminate()

        launch("ev", appearance: mode, extra: empty)
        XCTAssertTrue(any("ev.planState").waitForExistence(timeout: 60), "keine Auskunft zum Ladeplan")
        XCTAssertFalse(any("ev.planChart").exists)
        reveal(any("ev.planState"))
        Shots.take("leer-eauto-\(mode)", app: app, defaultPose: "ui")
        app.terminate()

        launch("history", appearance: mode, extra: empty + ["-DVHUB_HISTORY", "month"])
        let average = app.staticTexts["tariffAverage"].firstMatch
        XCTAssertTrue(average.waitForExistence(timeout: 60))
        // VoiceOver liest Wert und Beschreibung zusammen: „–, Durchschnitt je bezogener kWh …“.
        XCTAssertTrue(average.label.hasPrefix("–"), average.label)
        XCTAssertNil(average.label.rangeOfCharacter(from: .decimalDigits), "keine Zahl ohne Wert: \(average.label)")
        XCTAssertFalse(any("tariffSavings").exists, "ohne Vergleich keine Ersparnis, auch nicht 0 €")
        reveal(any("tariffCompare"))
        Shots.take("leer-historie-\(mode)", app: app, defaultPose: "ui")
    }

    // MARK: Karte an verschiedenen Stellen des Hintergrunds

    func testCardPositionsLight() throws { try cardPositions("light") }
    func testCardPositionsDark() throws { try cardPositions("dark") }

    /// Die Karten sind durchscheinend. Dahinter liegt nur der feste Hintergrund mit Lichtflecken oben links,
    /// rechts und unten — wie hell die Karte ist, hängt davon ab, wie weit man gerollt hat.
    private func cardPositions(_ mode: String) throws {
        // Der Überblick hat kein Diagramm mehr und rollt nicht: Die Lage der Karte zählt nur noch im Markt.
        for (tab, ready) in [("market", "marketNowPrice")] {
            launch(tab, appearance: mode)
            XCTAssertTrue(any(ready).waitForExistence(timeout: 60))
            let readout = any("priceEnergyReadout"), height = app.windows.firstMatch.frame.height
            reveal(readout)
            XCTAssertTrue(readout.exists)
            var places: [CGFloat] = []
            for (name, share) in [("oben", 0.19), ("mitte", 0.42), ("unten", 0.64)] {
                place(readout, y: height * share)
                places.append(readout.frame.minY)
                Shots.take("lage-\(tab)-\(name)-\(mode)", app: app, defaultPose: "ui")
            }
            print("DVHUB_LAGE \(tab) \(mode) Höhe \(height): \(places)")
            XCTAssertGreaterThan((places.max() ?? 0) - (places.min() ?? 0), 150, "Karte stand überall gleich: \(places)")
            app.terminate()
        }
    }

    /// Rollen, bis die Oberkante von `el` ungefähr bei `y` steht (oder das Ende der Seite erreicht ist).
    private func place(_ el: XCUIElement, y: CGFloat) {
        let win = app.windows.firstMatch
        for _ in 0..<10 {
            let delta = y - el.frame.minY
            if abs(delta) < 25 { return }
            let step = max(-200, min(200, delta)), before = el.frame.minY
            let start = win.coordinate(withNormalizedOffset: CGVector(dx: 0.97, dy: 0.5))
            start.press(forDuration: 0.02, thenDragTo: start.withOffset(CGVector(dx: 0, dy: step)), withVelocity: .slow, thenHoldForDuration: 0.2)
            if abs(el.frame.minY - before) < 2 { return }
        }
    }

    // MARK: Große Schrift

    func testLargeTextLight() throws { try largeText("light") }
    func testLargeTextDark() throws { try largeText("dark") }

    private func largeText(_ mode: String) throws {
        let large = ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXL"]
        launch("dashboard", appearance: mode, extra: large)
        let imported = app.buttons["card.Netzbezug"].firstMatch, exported = app.buttons["card.Einspeisung"].firstMatch
        XCTAssertTrue(any("connectionState").waitForExistence(timeout: 60))
        // Das Demo-Band bleibt beim Rollen stehen: Es darf nicht zu viel Platz nehmen.
        let strip = any("demoStrip")
        XCTAssertTrue(strip.exists)
        XCTAssertLessThan(strip.frame.height, app.windows.firstMatch.frame.height * 0.17, "Demo-Band zu hoch: \(strip.frame.height)")
        // Der Text steht bei großer Schrift in voller Breite unter der Marke: nie eingeengt und abgeschnitten („nichts wir…“).
        let stripText = strip.staticTexts["Beispielanlage · nichts wird geschaltet"].firstMatch
        XCTAssertTrue(stripText.exists, "Text des Demo-Bands fehlt")
        // Breit passt er in eine Zeile und braucht die volle Breite nicht: Dann bleibt rechts sichtbar Platz.
        let room = strip.frame.width - stripText.frame.width > 200 && stripText.frame.height < 50
        XCTAssertTrue(room || stripText.frame.width > strip.frame.width * 0.75,
                             "Text des Demo-Bands eingeengt: \(stripText.frame.width) von \(strip.frame.width)")
        // Die Kacheln entstehen erst beim Rollen (LazyVGrid).
        reveal(imported, tries: 24)
        XCTAssertTrue(imported.exists)
        XCTAssertGreaterThan(imported.frame.width, app.windows.firstMatch.frame.width * 0.6, "Kacheln stehen nebeneinander")
        Shots.take("gross-ueberblick-werte-\(mode)", app: app, defaultPose: "ui")
        reveal(exported, tries: 24)
        XCTAssertEqual(exported.frame.width, imported.exists ? imported.frame.width : exported.frame.width, accuracy: 1)
        // Auch die unterste Zeile ist mit Rollen erreichbar.
        let stop = app.buttons["controlRow"].firstMatch
        reveal(stop, tries: 30)
        XCTAssertTrue(stop.exists && stop.isHittable, "Not-Halt bei großer Schrift nicht erreichbar")
        Shots.take("gross-ueberblick-unten-\(mode)", app: app, defaultPose: "ui")
        app.terminate()

        launch("market", appearance: mode, extra: large)
        let marketChart = any("priceChart"), readout = any("priceEnergyReadout")
        XCTAssertTrue(readout.waitForExistence(timeout: 60))
        reveal(readout, tries: 24)
        Shots.take("gross-markt-werte-\(mode)", app: app, defaultPose: "ui")
        reveal(marketChart, tries: 30)
        XCTAssertTrue(marketChart.exists)
        Shots.take("gross-markt-\(mode)", app: app, defaultPose: "ui")
        app.terminate()

        launch("history", appearance: mode, extra: large + ["-DVHUB_HISTORY", "month"])
        let average = app.staticTexts["tariffAverage"].firstMatch
        XCTAssertTrue(average.waitForExistence(timeout: 90))
        reveal(average, tries: 24)
        Shots.take("gross-historie-\(mode)", app: app, defaultPose: "ui")
    }

    /// Antippen wählt einen Abschnitt, die Werte (kW und kWh) ändern sich.
    private func tapChangesReadout(chart id: String, shot: String) throws {
        let chart = any(id), readout = any("priceEnergyReadout")
        XCTAssertTrue(chart.waitForExistence(timeout: 40), "\(id) fehlt")
        XCTAssertTrue(readout.waitForExistence(timeout: 10))
        reveal(chart)
        let before = readout.label
        XCTAssertTrue(before.contains("kWh"), "Ablesezeile ohne Energie: \(before)")
        chart.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.5)).tap()
        let changed = expectation(for: NSPredicate { _, _ in readout.label != before }, evaluatedWith: nil)
        wait(for: [changed], timeout: 10)
        XCTAssertTrue(readout.label.contains("kW") && readout.label.contains("ct"), readout.label)
        Shots.take(shot, app: app, defaultPose: "ui")
    }
}
