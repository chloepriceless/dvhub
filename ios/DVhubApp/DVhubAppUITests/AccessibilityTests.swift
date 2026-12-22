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
            win.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.7))
                .press(forDuration: 0.05, thenDragTo: win.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.55)), withVelocity: .slow, thenHoldForDuration: 0.1)
        }
        XCTAssertTrue(home.exists && pv.exists)
        // Eine Spalte: „Verbraucht“ beginnt unter „Erzeugt“, beide gleich breit.
        XCTAssertGreaterThanOrEqual(home.frame.minY, pv.frame.maxY, "Werte stehen nebeneinander: \(pv.frame) \(home.frame)")
        XCTAssertEqual(home.frame.width, pv.frame.width, accuracy: 1)
        XCTAssertGreaterThan(pv.frame.width, app.windows.firstMatch.frame.width * 0.6)

        // Antippen funktioniert auch in dieser Größe.
        for _ in 0..<4 where !home.isHittable { app.swipeUp() }
        shot("ax-karten")
        home.tap()
        XCTAssertTrue(app.navigationBars["Haus"].waitForExistence(timeout: 5), "Detailansicht Haus fehlt")
        shot("ax-haus")
        app.goBack(to: "Überblick")

        app.buttons["Markt"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["marketNowPrice"].waitForExistence(timeout: 15))
        shot("ax-markt")
    }
}
