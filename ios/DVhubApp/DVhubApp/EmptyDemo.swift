// EmptyDemo.swift — nur im Debug-Build: die Demo antwortet wie eine Anlage ohne
// Werte (`-DVHUB_DEMO_EMPTY YES`) oder meldet im Not-Halt Geräte, die noch nicht
// zurückgesetzt sind (`-DVHUB_DEMO_RELEASE YES`) oder an der Historie endlos rechnet
// (`-DVHUB_DEMO_COMPUTING YES`). Für Tests und Bildschirmfotos der Zustände
// „kein Wert“, die die Beispielanlage sonst nie zeigt. Nur für die Demo: Sie
// hüllt ausschließlich deren Verbindung ein.

#if DEBUG
import Foundation
import DVhubLink

actor EmptyDemoConnection: PlantConnection {
    static var isWanted: Bool { isEmpty || hasOpenRelease || isComputing }
    private static var isComputing: Bool { UserDefaults.standard.bool(forKey: "DVHUB_DEMO_COMPUTING") }
    private static var isEmpty: Bool { UserDefaults.standard.bool(forKey: "DVHUB_DEMO_EMPTY") }
    private static var hasOpenRelease: Bool { UserDefaults.standard.bool(forKey: "DVHUB_DEMO_RELEASE") }

    /// Form wie `emergencyStop.release` in DVhub 1.1 (halt_retry.rs).
    private static let openRelease: JSONValue = ["open": true, "devices": [
        ["device": "gridSetpointW", "label": "Akku (Netz-Sollwert am Wechselrichter)", "kind": "Akku", "state": "failed", "attempts": 5, "maxAttempts": 5,
         "nextAttemptAt": .null, "error": "timeout", "outcome": "notDelivered"],
        ["device": "wallbox", "label": "Wallbox", "kind": "Wallbox", "state": "failed", "attempts": 5, "maxAttempts": 5, "nextAttemptAt": .null,
         "error": "nicht feststellbar", "outcome": "unknown"],
        ["device": "heater", "label": "Heizstab", "kind": "Heizstab", "state": "released"],
    ]]

    private let inner: DemoConnection
    nonisolated let events: AsyncStream<LinkEvent>
    nonisolated let route: LinkRoute

    init(_ inner: DemoConnection) {
        self.inner = inner
        route = inner.route
        // Auch der Kurzstatus meldet dann 0 € — ohne zu sagen, dass nichts gezählt wurde.
        let source = inner.events
        events = AsyncStream { out in
            let task = Task {
                for await event in source {
                    if case .live(let status, let ts) = event, var o = status.object {
                        if Self.isEmpty { for key in ["todayNetEur", "todayRevenueEur", "todayCostEur"] { o[key] = 0 } }
                        if Self.hasOpenRelease, o["emergencyStop"]?.bool == true { o["emergencyStopRelease"] = Self.openRelease }
                        out.yield(.live(status: .object(o), ts: ts))
                    } else {
                        out.yield(event)
                    }
                }
                out.finish()
            }
            out.onTermination = { _ in task.cancel() }
        }
    }

    var isSessionReady: Bool { get async { await inner.isSessionReady } }
    func subscribe(live: Bool, intervalMs: Int) async throws { await inner.subscribe(live: live, intervalMs: intervalMs) }
    func fetchMailbox(timeout: TimeInterval) async throws -> [MailboxItem] { try await inner.fetchMailbox(timeout: timeout) }
    func ackMailbox(_ ids: [String]) async throws { await inner.ackMailbox(ids) }
    func close() async { await inner.close() }

    func request(_ method: String, _ path: String, body: JSONValue?, timeout: TimeInterval) async throws -> LinkResponse {
        if Self.isComputing, path.hasPrefix("/api/history/") { return LinkResponse(status: 202, body: ["ok": false, "error": "computing"]) }
        let answer = try await inner.request(method, path, body: body, timeout: timeout)
        guard Self.isEmpty, method == "GET", var o = answer.body.object else { return answer }
        switch path.split(separator: "?").first.map(String.init) {
        case "/api/status":
            // Wie ein DVhub, dessen Zähler noch nichts geliefert hat: day null, Mengen 0.
            o["costs"] = ["day": .null, "importKwh": 0, "exportKwh": 0, "costEur": 0, "revenueEur": 0, "netEur": 0]
            o["userEnergyPricing"] = ["configured": false, "slots": []]
        case "/api/telemetry/series":
            o["data"] = []
        case "/api/history/summary":
            o["charts"] = [:]
            o["rows"] = []
            o["kpis"] = ["importKwh": 0, "userImportPriceWeightedCtKwh": .null, "variableTariffSlotCount": 0]
            // So kennzeichnet die Box die Nullen: keine einzige Viertelstunde ausgewertet.
            o["meta"] = ["unresolved": ["slotCount": 0]]
        case "/api/eos/plan":
            return LinkResponse(status: 200, body: ["ok": true, "available": false, "reason": "eos_not_answering", "output": .null])
        case "/api/ev":
            o["plan"] = .null
            o["planError"] = "noch kein EOS-Plan"
        case "/api/price/outlook":
            // Ältere DVhub-Versionen geben den Pfad nicht frei.
            return LinkResponse(status: 403, body: ["error": "forbidden"])
        default:
            return answer
        }
        return LinkResponse(status: answer.status, body: .object(o))
    }
}
#endif
