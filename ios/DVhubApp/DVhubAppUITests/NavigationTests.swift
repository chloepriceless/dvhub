// NavigationTests.swift — Reiter, Detailansichten und Seitenleiste.
// Läuft gegen ios/interop/harness.mjs (TEST_RUNNER_DVHUB_QR wie RotationTests), ohne QR-Code an der Demo.

import XCTest

final class NavigationTests: XCTestCase {
    override func setUp() { continueAfterFailure = false }

    private func launch(_ args: [String] = []) throws -> XCUIApplication {
        let app = XCUIApplication()
        // Die Tests suchen deutsche Beschriftungen — unabhängig von der Sprache des Simulators.
        app.launchArguments += ["-AppleLanguages", "(de)", "-AppleLocale", "de_DE"]
        if let qr = ProcessInfo.processInfo.environment["DVHUB_QR"], !qr.isEmpty { app.launchArguments += ["-DVHUB_PAIR", qr] }
        app.launchArguments += args
        XCUIDevice.shared.orientation = .portrait
        app.launchArguments += Demo.unlessPaired
        app.launch()
        let state = app.descendants(matching: .any)["connectionState"].firstMatch
        guard state.waitForExistence(timeout: 20) else { throw XCTSkip("Keine gekoppelte Anlage") }
        expectation(for: NSPredicate(format: "label CONTAINS %@", Demo.connected), evaluatedWith: state)
        waitForExpectations(timeout: 30)
        return app
    }

    /// Karte antippen → Detailwerte; zurück; Markt und Historie über die Reiter.
    func testCardsOpenDetailsAndTabsWork() throws {
        let app = try launch(["-navPlacement", "bottom"])
        // Der Akku hat keine eigene Karte mehr: Seine Werte öffnet der Knoten im Energiefluss.
        let card = app.buttons["flowNode.battery"].firstMatch
        XCTAssertTrue(card.waitForExistence(timeout: 10))
        card.tap()
        XCTAssertTrue(app.navigationBars["Akku"].waitForExistence(timeout: 5), "Detailansicht Akku fehlt")
        XCTAssertTrue(app.staticTexts["Min-SoC"].waitForExistence(timeout: 10), "Detailwerte fehlen")
        app.goBack(to: "Überblick")
        XCTAssertTrue(card.waitForExistence(timeout: 5))

        // Knoten im Energiefluss öffnen dieselben Details.
        app.buttons["flowNode.pv"].firstMatch.tap()
        XCTAssertTrue(app.navigationBars["PV"].waitForExistence(timeout: 5))
        app.goBack(to: "Überblick")
        let home = app.buttons["card.Haus"].firstMatch
        XCTAssertTrue(home.waitForExistence(timeout: 5))
        home.tap()
        XCTAssertTrue(app.navigationBars["Haus"].waitForExistence(timeout: 5), "Detailansicht Haus fehlt")
        app.goBack(to: "Überblick")

        app.openArea("Markt", side: "market")
        XCTAssertTrue(app.navigationBars["Markt"].waitForExistence(timeout: 5))
        app.openArea("Historie", side: "history")
        XCTAssertTrue(app.staticTexts["historyNet"].waitForExistence(timeout: 20), "Historie lädt nicht")
        // Woche: die Gegenstelle liefert Tageszeilen.
        app.segmentedControls.buttons["Woche"].tap()
        XCTAssertTrue(app.staticTexts.matching(NSPredicate(format: "label ==[c] 'Je Tag'")).firstMatch.waitForExistence(timeout: 20), "Wochenansicht ohne Diagramm")
    }

    /// Erzwungene Seitenleiste: Reiter rechts, keine Leiste unten; die Verbindung bleibt beim Wechsel.
    func testSideRailReplacesTabBar() throws {
        let app = try launch(["-navPlacement", "side"])
        if Sidebar(app: app).item("dashboard").exists { throw XCTSkip("Breite Fläche: Seitenleiste statt Reiter, die Einstellung gilt nur schmal") }
        let market = app.buttons["rail.market"].firstMatch
        XCTAssertTrue(market.waitForExistence(timeout: 10), "Seitenleiste fehlt")
        XCTAssertFalse(app.tabBars.firstMatch.isHittable, "Leiste unten sollte ausgeblendet sein")
        // Die Leiste steht am rechten Rand.
        // Auf dem zugeklappten iPhone Duo liegt rechts daneben noch die Spalte des Systems (Uhr, Kamera, 80 pt).
        let window = app.windows.firstMatch.frame
        let systemColumn: CGFloat = ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] == "iPhone19,4" ? 80 : 0
        XCTAssertGreaterThan(market.frame.midX, (window.width - systemColumn) * 0.8)
        market.tap()
        XCTAssertTrue(app.staticTexts["marketNowPrice"].waitForExistence(timeout: 10))
        app.buttons["rail.dashboard"].firstMatch.tap()
        let state = app.descendants(matching: .any)["connectionState"].firstMatch
        XCTAssertTrue(state.waitForExistence(timeout: 5))
        XCTAssertTrue(state.label.contains(Demo.connected))
        if let dir = ProcessInfo.processInfo.environment["DVHUB_SHOTS"] {
            try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("ui-rail.png"))
        }
    }
}
