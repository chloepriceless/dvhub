import XCTest
@testable import DVhubLink

/// Not-Halt mit Geräten, die DVhub noch nicht zurückgesetzt hat (`emergencyStopRelease` im Kurzstatus).
final class HaltReleaseTests: XCTestCase {
    override func setUpWithError() throws { catalogBundle = Bundle(for: HaltReleaseTests.self) }
    override func tearDown() { catalogBundle = .module }

    private func status(_ release: JSONValue?) -> LiveStatus? {
        var o: [String: JSONValue] = ["emergencyStop": true]
        o["emergencyStopRelease"] = release
        return LiveStatus.from(.object(o))
    }
    /// Form wie `Releases::slice` in halt_retry.rs.
    private func device(_ label: String, _ kind: String, _ state: String, outcome: String? = nil) -> JSONValue {
        var d: [String: JSONValue] = ["device": "x", "label": .string(label), "kind": .string(kind), "state": .string(state)]
        if state == "retrying" || state == "failed" { d["attempts"] = 2; d["maxAttempts"] = 5; d["nextAttemptAt"] = .null; d["error"] = "timeout" }
        if let outcome { d["outcome"] = .string(outcome) }
        return .object(d)
    }

    func testWithoutOpenDevicesNothingIsClaimed() {
        XCTAssertNil(status(nil)?.haltRelease, "ältere Box ohne das Feld")
        XCTAssertNil(status(["open": false, "devices": []])?.haltRelease)
        XCTAssertNil(status(["open": false, "devices": [device("Akku", "Akku", "released")]])?.haltRelease)
        XCTAssertEqual(PlantSentence.make(.init(status: status(nil), online: true)).reason, "DVhub gibt der Anlage nichts vor")
    }

    func testDevicesThatAreNotReset() throws {
        let r = try XCTUnwrap(status(["open": true, "devices": [
            device("Akku", "Akku", "retrying", outcome: "notDelivered"), device("Wallbox", "Wallbox", "failed"), device("Heizstab", "Heizstab", "released"),
        ]])?.haltRelease)
        XCTAssertEqual(r.devices.map(\.text), ["nicht zurückgesetzt, Befehl kam nicht an · Versuch 2 von 5", "nicht zurückgesetzt · aufgegeben", "zurückgesetzt"])
        XCTAssertEqual(r.headline, "Akku und Wallbox nicht zurückgesetzt, bitte am Gerät abschalten")
        XCTAssertTrue(r.advice.contains("kann dort noch wirken"))
        XCTAssertTrue(r.advice.hasSuffix("DVhub versucht es weiter, nur mit dem Abschaltbefehl."))
    }

    func testUnprovenIsNotTheSameAsNotReset() throws {
        let r = try XCTUnwrap(status(["open": true, "devices": [device("Akku (LG)", "Akku", "failed", outcome: "unknown")]])?.haltRelease)
        XCTAssertEqual(r.headline, "Akku: nicht feststellbar, ob zurückgesetzt, bitte am Gerät prüfen")
        XCTAssertFalse(r.advice.contains("kann dort noch wirken"))
        XCTAssertTrue(r.advice.contains("Not-Halt noch einmal auslösen"))
        let sma = try XCTUnwrap(status(["open": true, "devices": [device("Akku", "Akku", "failed", outcome: "accepted")]])?.haltRelease)
        XCTAssertEqual(sma.devices.first?.text, "Abschaltbefehl angenommen, vom Gerät nicht bestätigt")
    }

    func testFirstPassAndUnreadableAnswers() throws {
        let p = try XCTUnwrap(status(["open": false, "pending": true, "devices": [device("Akku", "Akku", "running")]])?.haltRelease)
        XCTAssertEqual(p.headline, "DVhub setzt die Geräte gerade zurück")
        XCTAssertTrue(p.open.isEmpty)
        // Offen gemeldet, aber nichts Lesbares dabei: nie „alles zurückgesetzt“.
        XCTAssertEqual(status(["open": true, "devices": "?"])?.haltRelease?.open.count, 1)
        XCTAssertEqual(status(["open": true, "devices": [device("Akku", "Akku", "neuer_zustand")]])?.haltRelease?.open.count, 1)
    }

    func testSentenceNamesTheDevice() {
        let s = status(["open": true, "devices": [device("Akku", "Akku", "failed")]])
        let on = PlantSentence.make(.init(status: s, online: true))
        XCTAssertEqual(on.headline, "Not-Halt aktiv")
        XCTAssertEqual(on.reason, "Akku nicht zurückgesetzt, bitte am Gerät abschalten")
        XCTAssertTrue(PlantSentence.make(.init(status: s, online: false)).reason?.hasPrefix("keine Verbindung") == true, "ohne Verbindung ist der Stand alt")
    }

    /// Die Antwort kommt spätestens nach 0,7 s, die Rücknahme läuft dann noch: kein Fehlschlag.
    func testStopAnswerWhileDevicesAreStillBeingReset() {
        let body: JSONValue = ["ok": true, "paused": true, "releasePending": true, "neutralize": ["ok": false, "pending": true, "error": "Rücknahme läuft noch"]]
        let o = ControlOutcome.from(LinkResponse(status: 200, body: body))
        XCTAssertEqual(o, .stoppedStillReleasing)
        XCTAssertTrue(o.applied)
    }
}
