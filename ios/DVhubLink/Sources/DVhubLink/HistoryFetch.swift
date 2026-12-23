// HistoryFetch.swift — Abruf der Historie (/api/history/summary).
//
// Große Zeiträume rechnet die Anlage lange (Jahr auf kleiner Hardware: Minuten).
// `wait` sagt ihr, wie lange sie die Antwort offen halten darf. Ist sie dann nicht
// fertig, antwortet sie mit 202 und rechnet weiter; derselbe Abruf bekommt später
// das Ergebnis dieser Rechnung. Ältere Anlagen kennen `wait` nicht und antworten
// nach 20 s mit 502 `loopback_timeout`. Das wird nicht wiederholt, sonst finge die
// Anlage jedes Mal von vorn an.

import Foundation

public enum HistoryFetch {
    /// So lange darf die Anlage die Antwort offen halten.
    static let plantWaitSeconds = 120
    /// Die App wartet etwas länger, damit deren Antwort noch ankommt.
    static let timeout: TimeInterval = 130
    /// Obergrenze über alle Versuche.
    static let limit: TimeInterval = 600
    /// Abstand zwischen zwei Versuchen, falls eine Anlage sofort mit 202 antwortet.
    static let gap: TimeInterval = 2

    public enum Outcome: Equatable, Sendable {
        case response(LinkResponse)
        /// Die Anlage rechnet noch (202) und die App fragt nicht weiter.
        case stillComputing
        /// Der Zeitraum wird nicht mehr angezeigt.
        case abandoned
    }

    public static func path(view: HistoryPeriod, date: String) -> String {
        "/api/history/summary?view=\(view.rawValue)&date=\(date)&lean=1&wait=\(plantWaitSeconds)"
    }

    /// `retry`: bei 202 erneut fragen, solange `wanted` gilt und die Obergrenze nicht erreicht ist.
    @MainActor
    public static func load(path: String, retry: Bool = true,
                            now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
                            pause: (TimeInterval) async throws -> Void = { try await Task.sleep(for: .seconds($0)) },
                            wanted: () -> Bool = { true },
                            request: (String, TimeInterval) async throws -> LinkResponse) async throws -> Outcome {
        let end = now() + limit
        var computing = false
        while true {
            let left = end - now()
            if computing, left <= 0 { return .stillComputing }
            let response: LinkResponse
            do {
                response = try await request(path, min(timeout, left))
            } catch LinkError.timeout where computing && left < timeout {
                // Nur durch die Obergrenze gekürzt: Die Anlage hat eben noch gerechnet.
                return .stillComputing
            }
            guard response.status == 202 else { return .response(response) }
            guard retry else { return .stillComputing }
            computing = true
            guard !Task.isCancelled, wanted() else { return .abandoned }
            do { try await pause(min(gap, max(0, end - now()))) } catch { return .abandoned }
            guard !Task.isCancelled, wanted() else { return .abandoned }
        }
    }
}
