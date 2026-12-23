// AccessibilityTests.swift — Bedienungshilfen-Schriftgröße: Karten stehen
// untereinander statt nebeneinander und bleiben bedienbar.
// Läuft gegen ios/interop/harness.mjs (TEST_RUNNER_DVHUB_QR wie RotationTests), ohne QR-Code an der Demo.

import XCTest

final class AccessibilityTests: XCTestCase {
    override func setUp() { continueAfterFailure = false }

    private func shot(_ name: String) {
        guard let dir = ProcessInfo.processInfo.environment["DVHUB_SHOTS"] else { return }
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent(name + ".png"))
    }

    /// Langsam ziehen und halten, damit die Seite nicht weiterrollt.
    private func drag(_ win: XCUIElement, from: CGFloat, to: CGFloat) {
        win.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: from))
            .press(forDuration: 0.05, thenDragTo: win.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: to)), withVelocity: .slow, thenHoldForDuration: 0.1)
    }

    func testAccessibilitySizeStacksCards() throws {
        let app = XCUIApplication()
        app.launchArguments += ["-AppleLanguages", "(de)", "-AppleLocale", "de_DE", "-navPlacement", "auto",
                                "-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXL"]
        if let qr = ProcessInfo.processInfo.environment["DVHUB_QR"], !qr.isEmpty { app.launchArguments += ["-DVHUB_PAIR", qr] }
        XCUIDevice.shared.orientation = .portrait
        app.launchArguments += Demo.unlessPaired
        app.launch()
        let state = app.descendants(matching: .any)["connectionState"].firstMatch
        guard state.waitForExistence(timeout: 30) else { throw XCTSkip("Keine gekoppelte Anlage") }
        shot("ax-ueberblick")

        let pv = app.buttons["card.PV"].firstMatch
        let home = app.buttons["card.Haus"].firstMatch
        // Bei großer Schrift entstehen die Zeilen erst beim Rollen: in kleinen Stücken, damit beide im Bild bleiben.
        let win = app.windows.firstMatch
        for _ in 0..<16 where !(pv.exists && home.exists) {
            drag(win, from: 0.7, to: 0.55)
        }
        XCTAssertTrue(home.exists && pv.exists)
        // Eine Spalte: „Verbraucht“ beginnt unter „Erzeugt“, beide gleich breit.
        XCTAssertGreaterThanOrEqual(home.frame.minY, pv.frame.maxY, "Werte stehen nebeneinander: \(pv.frame) \(home.frame)")
        XCTAssertEqual(home.frame.width, pv.frame.width, accuracy: 1)
        XCTAssertGreaterThan(pv.frame.width, app.windows.firstMatch.frame.width * 0.6)

        // Antippen funktioniert auch in dieser Größe. Die Zeile kann nach dem Rollen oben oder unten aus dem freien
        // Bild liegen: ganz zwischen Titelzeile (in der Demo: Band) und Reiterleiste holen, in die passende Richtung.
        let strip = app.buttons["demoStrip"].firstMatch
        let top = strip.exists ? strip.frame.maxY : app.navigationBars.firstMatch.frame.maxY
        let tabs = app.tabBars.firstMatch
        let bottom = tabs.exists ? tabs.frame.minY : win.frame.maxY
        for _ in 0..<12 where home.frame.minY < top || home.frame.maxY > bottom {
            drag(win, from: 0.55, to: home.frame.minY < top ? 0.7 : 0.4)
        }
        XCTAssertTrue(home.frame.minY >= top && home.frame.maxY <= bottom && home.isHittable,
                      "„Verbraucht“ lässt sich nicht frei ins Bild rollen: \(home.frame), frei \(top)–\(bottom)")
        shot("ax-karten")
        home.tap()
        XCTAssertTrue(app.navigationBars["Haus"].waitForExistence(timeout: 5), "Detailansicht Haus fehlt")
        shot("ax-haus")
        app.goBack(to: "Überblick")

        app.openArea("Markt", side: "market")
        XCTAssertTrue(app.staticTexts["marketNowPrice"].waitForExistence(timeout: 15))
        shot("ax-markt")
    }
}
