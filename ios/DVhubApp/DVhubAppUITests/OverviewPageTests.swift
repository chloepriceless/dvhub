// OverviewPageTests.swift — Überblick und Historie an der Demo: alles auf einem
// Bildschirm, Not-Halt erreichbar, „Mehr“ auf jeder Seite, Karten klappen auf.
// Braucht nichts von außen.

import XCTest

final class OverviewPageTests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        XCUIDevice.shared.orientation = .portrait
    }

    override func tearDown() {
        app = XCUIApplication()
        app.launchArguments = Demo.off
        app.launch()
        app.terminate()
    }

    private func launch(_ args: [String]) {
        app = XCUIApplication()
        app.launchArguments = ["-AppleLanguages", "(de)", "-AppleLocale", "de_DE", "-navPlacement", "auto", "-DVHUB_DEMO", "on"] + args
        app.launch()
    }

    private func any(_ id: String) -> XCUIElement { app.descendants(matching: .any)[id].firstMatch }

    /// Bei normaler Schrift steht alles vom Statussatz bis zum Not-Halt auf dem ersten Bildschirm — ohne Rollen.
    func testOverviewFitsOnOneScreen() throws {
        launch(["-DVHUB_TAB", "dashboard", "-DVHUB_DEMO_STOP", "off", "-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryL"])
        let sentence = any("statusSentence")
        XCTAssertTrue(sentence.waitForExistence(timeout: 30), "Statussatz fehlt")
        XCTAssertFalse(sentence.label.isEmpty)
        let ev = any("evRow"), stop = any("controlRow")
        XCTAssertTrue(ev.waitForExistence(timeout: 20), "E-Auto der Demo fehlt")
        let win = app.windows.firstMatch.frame
        let tabs = app.tabBars.firstMatch
        // Unten endet die Fläche am Rand oder an der Leiste, wenn sie quer unten steht.
        let bottom = tabs.exists && tabs.frame.width > tabs.frame.height ? tabs.frame.minY : win.maxY
        for id in ["statusSentence", "flowNode.pv", "flowNode.battery", "moneyCard", "card.PV", "card.Haus", "card.Netzbezug", "card.Einspeisung", "marketCard", "evRow", "controlRow"] {
            let el = any(id)
            XCTAssertTrue(el.exists, "\(id) fehlt")
            XCTAssertGreaterThanOrEqual(el.frame.minY, win.minY, id)
            XCTAssertLessThanOrEqual(el.frame.maxY, bottom, "\(id) liegt unter dem Rand: \(el.frame), Rand \(bottom)")
        }
        XCTAssertTrue(stop.isHittable)
        // Der Not-Halt schaltet hier nichts: Die Zeile führt zur Seite mit Rückfrage.
        stop.tap()
        XCTAssertTrue(app.buttons["Not-Halt auslösen"].firstMatch.waitForExistence(timeout: 10), "Seite zum Not-Halt öffnet nicht")
    }

    func testStatusSentenceNamesEmergencyStopFirst() throws {
        launch(["-DVHUB_TAB", "dashboard", "-DVHUB_DEMO_STOP", "on"])
        let sentence = any("statusSentence")
        XCTAssertTrue(sentence.waitForExistence(timeout: 30))
        expectation(for: NSPredicate(format: "label BEGINSWITH 'Not-Halt aktiv'"), evaluatedWith: sentence)
        waitForExpectations(timeout: 20)
    }

    /// Not-Halt mit offenem Gerät: Überblick und Steuern sagen es, statt nur „DVhub gibt nichts vor“.
    func testOpenReleaseIsShownDuringEmergencyStop() throws {
        let open = ["-DVHUB_DEMO_STOP", "on", "-DVHUB_DEMO_RELEASE", "YES"]
        launch(["-DVHUB_TAB", "dashboard"] + open)
        let sentence = any("statusSentence")
        XCTAssertTrue(sentence.waitForExistence(timeout: 30))
        expectation(for: NSPredicate(format: "label CONTAINS 'Akku nicht zurückgesetzt'"), evaluatedWith: sentence)
        waitForExpectations(timeout: 20)
        Shots.take("nothalt-offen-ueberblick", app: app, defaultPose: "ui")
        launch(["-DVHUB_TAB", "control"] + open)
        XCTAssertTrue(any("haltRelease.device").waitForExistence(timeout: 30))
        XCTAssertEqual(app.descendants(matching: .any).matching(identifier: "haltRelease.device").count, 3)
        // Erneut auslösen geht nur über dieselbe Rückfrage.
        app.buttons["haltRelease.again"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["Not-Halt auslösen?"].waitForExistence(timeout: 5), "Rückfrage fehlt")
        Shots.take("nothalt-offen-steuern", app: app, defaultPose: "ui")
    }

    /// „Mehr“ ist auf jeder Seite erreichbar, kein Reiter — und alte Namen öffnen weiter ihre Bereiche.
    func testMoreIsReachableFromEveryPage() throws {
        for tab in ["dashboard", "plan", "history", "market", "news", "ev"] {
            launch(["-DVHUB_TAB", tab])
            if Sidebar(app: app).isShown { throw XCTSkip("Breite Fläche: Die Bereiche stehen in der Seitenleiste") }
            let more = app.buttons["moreButton"].firstMatch
            XCTAssertTrue(more.waitForExistence(timeout: 20), "„Mehr“ fehlt auf \(tab)")
            more.tap()
            XCTAssertTrue(any("more.control").waitForExistence(timeout: 10), "„Mehr“ öffnet nicht auf \(tab)")
            app.closeMore()
            XCTAssertTrue(more.waitForExistence(timeout: 10))
        }
        for (name, title) in [("integrations", "Integrationen"), ("system", "System"), ("systems", "Anlagen"), ("control", "Steuern"), ("ev", "E-Auto")] {
            launch(["-DVHUB_TAB", name])
            XCTAssertTrue(app.navigationBars[title].firstMatch.waitForExistence(timeout: 20), "\(name) öffnet nicht mehr")
        }
    }

    /// „Plan“ beginnt mit den nächsten Schritten; der erste kommende ist derselbe wie im Statussatz.
    func testPlanStartsWithTheNextStepsOfTheSentence() throws {
        // Beide Seiten müssen dieselbe Viertelstunde sehen: kurz vor dem Wechsel erst ihn abwarten.
        let into = Int(Date().timeIntervalSince1970) % 900
        if into > 840 { sleep(UInt32(905 - into)) }
        launch(["-DVHUB_TAB", "dashboard", "-DVHUB_DEMO_STOP", "off"])
        let sentence = any("statusSentence")
        XCTAssertTrue(sentence.waitForExistence(timeout: 30))
        expectation(for: NSPredicate(format: "label CONTAINS ', ab '"), evaluatedWith: sentence)
        waitForExpectations(timeout: 30)
        // „…, ab 18:15 Akku ins Netz“ oder „…, ab morgen 11:30 Akku ins Netz“
        // Die Überschrift kann selbst ein Komma tragen („Akku hält, Überschuss ins Netz“): Der Grund steht zuletzt vor „, ab “.
        let head = sentence.label.components(separatedBy: ", ab ").first ?? ""
        let reason = head.components(separatedBy: ", ").last ?? ""
        // Unter einem negativen Preis (Demo: an sonnigen Mittagen) ist der Grund das, was messbar geschieht.
        let limited = head.hasPrefix("Negativer Preis")
        // Die Box der Demo meldet als Quelle den Plan, unter der Begrenzung auch die Grundeinstellung.
        let origins = ["EOS-Plan", "Grundeinstellung"]
        let next = sentence.label.components(separatedBy: ", ab ").last?.replacingOccurrences(of: "morgen ", with: "") ?? ""
        let time = String(next.prefix(5)), what = String(next.dropFirst(6))
        launch(["-DVHUB_TAB", "plan", "-DVHUB_DEMO_STOP", "off"])
        let steps = app.descendants(matching: .any).matching(identifier: "planStep")
        XCTAssertTrue(steps.firstMatch.waitForExistence(timeout: 30), "Liste der Schritte fehlt")
        let labels = steps.allElementsBoundByIndex.map(\.label)
        XCTAssertTrue(labels.contains { $0.contains(time + " bis ") && $0.contains(what) }, "„\(next)“ fehlt in \(labels)")
        let current = labels.first { $0.hasPrefix("jetzt") } ?? ""
        if !limited {
            XCTAssertTrue(origins.contains(reason) && current.contains(reason), "Statussatz nennt „\(reason)“, der laufende Schritt: \(current)")
        }
        XCTAssertTrue(origins.contains { current.contains($0) }, "laufender Schritt ohne Grund: \(current)")
        XCTAssertTrue(labels.filter { !$0.hasPrefix("jetzt") }.allSatisfy { $0.contains("EOS-Plan") }, "Schritt ohne Grund: \(labels)")
        let chart = any("eosPlanCard")
        XCTAssertTrue(chart.waitForExistence(timeout: 10))
        XCTAssertLessThan(steps.firstMatch.frame.maxY, chart.frame.minY, "die Schritte stehen nicht über dem Diagramm")
    }

    /// Im Not-Halt sagt die Liste, dass nichts davon ausgeführt wird.
    func testPlanSaysThatNothingRunsDuringEmergencyStop() throws {
        launch(["-DVHUB_TAB", "plan", "-DVHUB_DEMO_STOP", "on"])
        XCTAssertTrue(any("planSteps.stopped").waitForExistence(timeout: 30))
    }

    /// Die Tageskarten enden vor der Leiste am Rand; der Knopf zum Neuladen liegt auf keiner Karte.
    func testMarketDaysStayClearOfBarsAndButtons() throws {
        launch(["-DVHUB_TAB", "market"])
        let first = app.buttons.matching(NSPredicate(format: "identifier BEGINSWITH 'marketDay.'")).firstMatch
        XCTAssertTrue(first.waitForExistence(timeout: 30))
        let strip = any("dayStrip"), chart = any("priceChart")
        guard strip.exists else { throw XCTSkip("Breite Fläche: alle Tage stehen nebeneinander, nichts rollt") }
        let reload = app.buttons["Aktualisieren"].firstMatch
        XCTAssertTrue(reload.exists)
        XCTAssertFalse(strip.frame.intersects(reload.frame), "Neu laden \(reload.frame) liegt auf den Tageskarten \(strip.frame)")
        for name in ["Überblick", "Plan", "Historie", "Markt", "Nachrichten"] {
            let tab = app.tabBars.buttons[name].firstMatch
            if tab.exists { XCTAssertFalse(strip.frame.intersects(tab.frame), "Reiter \(name) \(tab.frame) liegt auf \(strip.frame)") }
        }
        XCTAssertTrue(chart.exists)
        XCTAssertLessThanOrEqual(strip.frame.maxX, app.windows.firstMatch.frame.maxX - 15, "die Karten laufen in den Rand")
    }

    /// Karten klappen auf; ein laufender Zeitraum nennt den Abschnitt, mit dem er verglichen wird.
    func testHistoryCardsExpandAndNameTheirComparison() throws {
        launch(["-DVHUB_TAB", "history", "-DVHUB_HISTORY", "year"])
        XCTAssertTrue(app.staticTexts["historyNet"].firstMatch.waitForExistence(timeout: 60))
        let gross = app.buttons["history.card.gross"].firstMatch
        XCTAssertFalse(any("history.items.gross").exists)
        gross.tap()
        XCTAssertTrue(any("history.items.gross").waitForExistence(timeout: 5), "Einzelposten klappen nicht auf")
        gross.tap()
        XCTAssertTrue(any("history.items.gross").waitForNonExistence(timeout: 5), "Einzelposten klappen nicht zu")
        // Im Januar ist noch kein Monat abgeschlossen: Dann steht dort zu Recht kein Vergleich.
        if Calendar.current.component(.month, from: Date()) > 1 {
            let note = any("historyComparison")
            XCTAssertTrue(note.waitForExistence(timeout: 30), "Vergleich fehlt")
            XCTAssertTrue(note.label.contains("Vorjahr, beide"), "Der laufende Zeitraum nennt seinen Abschnitt nicht: \(note.label)")
            // Netzbezug: mehr ist schlechter, weniger besser — VoiceOver sagt es dazu.
            let imports = app.buttons["history.card.imports"].firstMatch.label
            XCTAssertTrue(imports.contains("im vorigen Zeitraum") || imports.contains("unverändert"), imports)
            if imports.contains(" mehr als") { XCTAssertTrue(imports.contains("schlechter"), imports) }
            if imports.contains(" weniger als") { XCTAssertTrue(imports.contains("besser"), imports) }
        }
    }
}
