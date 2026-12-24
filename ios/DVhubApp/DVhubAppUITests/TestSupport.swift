// TestSupport.swift — Hilfen der Oberflächentests: Bildschirmfotos und die Seitenleiste.

import XCTest

enum Shots {
    /// Bildschirmfoto nach `DVHUB_SHOTS` (ohne die Variable: nichts). Der Name
    /// beginnt mit `DVHUB_POSE` (z. B. „zu“, „auf“).
    static func take(_ name: String, app: XCUIApplication, defaultPose: String) {
        guard let dir = ProcessInfo.processInfo.environment["DVHUB_SHOTS"] else { return }
        let pose = ProcessInfo.processInfo.environment["DVHUB_POSE"] ?? defaultPose
        // iPhone Duo: zwei Bildschirme, einer davon aus. `main` ist der, auf dem die App gerade steht; den anderen
        // abzufragen lässt den Test ab iOS 27.3 scheitern.
        let png = XCUIScreen.main.screenshot().pngRepresentation
        print("DVHUB_DUO_DIAG Bild \(name): Fenster \(app.windows.firstMatch.frame.size), \(png.count) Bytes")
        try? png.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(pose)-\(name).png"))
    }
}

enum Demo {
    /// Startargument der Tests an einer gekoppelten Anlage: eine Demo, die auf dem Simulator noch
    /// läuft, vorher beenden. Sie zählte sonst als gewählte Anlage — die Tests liefen dann an der
    /// Beispielanlage statt an der Gegenstelle (und warteten vergeblich auf „Verbunden“).
    static let off = ["-DVHUB_DEMO", "off"]

    static var hasQR: Bool { !(ProcessInfo.processInfo.environment["DVHUB_QR"] ?? "").isEmpty }
    /// Für Tests, die nur Aufbau und Wege der Oberfläche prüfen: mit QR-Code an der Gegenstelle, sonst an der
    /// Beispielanlage. So laufen sie auch ohne Kopplung, statt übersprungen zu werden.
    static var unlessPaired: [String] { hasQR ? off : ["-DVHUB_DEMO", "on"] }
    /// So meldet die Verbindungsanzeige, dass die Anlage antwortet.
    static var connected: String { hasQR ? "Verbunden" : "Demo läuft" }
}

/// Scharnier des iPhone Duo. Ein UI-Test kann es bewegen (`XCUIDevice.hinge`), im Simulator ab iOS 27.3 auch aus der
/// zugeklappten Stellung. Unter 27.2 gibt es die Eigenschaft, aber schon das Lesen lässt den Test scheitern.
@MainActor
enum Hinge {
    static var works: Bool {
        guard #available(iOS 27.3, *) else { return false }
        return XCUIDevice.shared.hinge != nil
    }
    static func unfold() { set(.pi) }
    static func fold() { set(0) }
    private static func set(_ angle: CGFloat) {
        guard works, let hinge = XCUIDevice.shared.hinge, abs(hinge.angle - angle) > 0.01 else { return }
        hinge.angle = angle
        sleep(3)
        print("DVHUB_DUO_DIAG Scharnier \(hinge.angle)")
    }
}

/// Seitenleiste der breiten Fläche (iPhone Duo aufgeklappt, iPad).
struct Sidebar {
    let app: XCUIApplication

    func item(_ id: String) -> XCUIElement { app.descendants(matching: .any)["side.\(id)"].firstMatch }

    var list: XCUIElement {
        let named = app.collectionViews["sidebar"].firstMatch
        return named.exists ? named : app.collectionViews.firstMatch
    }

    /// „Überblick“ steht immer im sichtbaren Teil; tiefere Einträge entstehen auf niedriger Fläche erst beim Rollen.
    var isShown: Bool { item("dashboard").waitForExistence(timeout: 4) }

    /// Eintrag antippen; liegt er außerhalb des sichtbaren Teils (niedrige Fläche), vorher rollen.
    func open(_ id: String, file: StaticString = #filePath, line: UInt = #line) {
        let el = item(id)
        var tries = 0
        while !(el.exists && el.isHittable), tries < 3 { list.swipeUp(); tries += 1 }
        while !(el.exists && el.isHittable), tries < 8 { list.swipeDown(); tries += 1 }
        XCTAssertTrue(el.exists && el.isHittable, "Eintrag \(id) fehlt in der Seitenleiste", file: file, line: line)
        el.tap()
    }
}

extension XCUIApplication {
    /// Bereich öffnen: schmal über den Reiter, breit über die Seitenleiste.
    func openArea(_ title: String, side id: String, file: StaticString = #filePath, line: UInt = #line) {
        let sidebar = Sidebar(app: self)
        if sidebar.item("dashboard").exists { sidebar.open(id, file: file, line: line) } else { buttons[title].firstMatch.tap() }
    }

    /// Das Blatt „Mehr“ schließen, falls es offen ist (schmal liegt es über den Reitern).
    func closeMore() {
        let close = buttons["moreClose"].firstMatch
        if close.exists && close.isHittable { close.tap(); _ = close.waitForNonExistence(timeout: 5) }
    }

    /// Eine Ebene zurück. Den Zurück-Knopf legt das System je nach Pose in die
    /// Navigationsleiste (dort trägt er den Titel der vorigen Ebene) oder in seine Leiste am Rand.
    func goBack(to title: String, file: StaticString = #filePath, line: UInt = #line) {
        let candidates = [buttons["BackButton"].firstMatch, navigationBars.buttons[title].firstMatch, buttons["Zurück"].firstMatch]
        guard let button = candidates.first(where: { $0.exists && $0.isHittable }) else {
            XCTFail("kein Zurück-Knopf: \(buttons.allElementsBoundByIndex.map { "\($0.identifier)|\($0.label)" })", file: file, line: line)
            return
        }
        button.tap()
    }

    /// Artikel-Vorschau verlassen: schmal ein Blatt (Schließen), breit eine Seite im Stapel (Zurück).
    func leaveArticle(file: StaticString = #filePath, line: UInt = #line) {
        let close = buttons["Schließen"].firstMatch
        if close.exists && close.isHittable { close.tap() } else { goBack(to: "Nachrichten", file: file, line: line) }
    }
}
