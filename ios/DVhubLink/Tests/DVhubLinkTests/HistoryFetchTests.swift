import XCTest
@testable import DVhubLink

/// Abruf der Historie gegen eine nachgestellte Anlage mit falscher Uhr: Sie braucht je Antwort `took` Sekunden.
@MainActor
final class HistoryFetchTests: XCTestCase {
    private var clock: TimeInterval = 0
    private var asked: [(path: String, timeout: TimeInterval, at: TimeInterval)] = []
    private let computing = LinkResponse(status: 202, body: ["ok": false, "error": "computing"])
    private let done = LinkResponse(status: 200, body: ["ok": true])
    private var path: String { HistoryFetch.path(view: .year, date: "2026-12-23") }

    /// `answers`: je Abruf eine Antwort, die letzte gilt weiter.
    private func load(_ answers: [LinkResponse], took: TimeInterval = 120, retry: Bool = true, wanted: (() -> Bool)? = nil) async throws -> HistoryFetch.Outcome {
        try await HistoryFetch.load(path: path, retry: retry, now: { self.clock }, pause: { self.clock += $0 }, wanted: wanted ?? { true }) { path, timeout in
            self.asked.append((path, timeout, self.clock))
            guard took <= timeout else { self.clock += timeout; throw LinkError.timeout }
            self.clock += took
            return answers[min(self.asked.count, answers.count) - 1]
        }
    }

    func testAsksThePlantToWaitAndWaitsLongerItself() async throws {
        let outcome = try await load([done])
        XCTAssertEqual(outcome, .response(done))
        XCTAssertEqual(asked.map(\.path), ["/api/history/summary?view=year&date=2026-12-23&lean=1&wait=120"])
        XCTAssertEqual(asked.map(\.timeout), [130])
    }

    func testAsksAgainWhileThePlantIsComputing() async throws {
        let outcome = try await load([computing, computing, done])
        XCTAssertEqual(outcome, .response(done))
        XCTAssertEqual(asked.count, 3)
        XCTAssertEqual(Set(asked.map(\.path)).count, 1, "derselbe Abruf, damit die Anlage ihre laufende Rechnung erkennt")
    }

    private func computing(retryAfter: JSONValue) -> LinkResponse {
        LinkResponse(status: 202, body: ["ok": false, "error": "computing", "retryAfterS": retryAfter])
    }

    /// Pause zwischen zwei Versuchen, wenn die erste Antwort `first` ist und `took` Sekunden braucht.
    private func gap(_ first: LinkResponse, took: TimeInterval = 120) async throws -> TimeInterval {
        asked = []
        clock = 0
        _ = try await load([first, done], took: took)
        XCTAssertEqual(asked.count, 2)
        return asked[1].at - asked[0].at - took
    }

    func testThePauseIsWhatThePlantAsksFor() async throws {
        let pause = try await gap(computing(retryAfter: 10))
        XCTAssertEqual(pause, 10, accuracy: 0.001)
    }

    func testThePauseStaysBetweenTwoAndThirtySeconds() async throws {
        for (field, expected) in [(JSONValue.int(9999), 30.0), (.int(0), 2), (.int(-5), 2), (.string("bald"), 2), (.null, 2)] {
            let pause = try await gap(computing(retryAfter: field))
            XCTAssertEqual(pause, expected, accuracy: 0.001, "\(field)")
        }
    }

    func testWithoutTheFieldThePauseIsTwoSeconds() async throws {
        let pause = try await gap(computing)
        XCTAssertEqual(pause, 2, accuracy: 0.001)
    }

    /// Antwortet eine Anlage sofort mit 202, darf die App sie nicht im 2-s-Takt befragen (60 Anfragen je Minute).
    func testAQuickAnswerIsNotAskedAgainForTenSeconds() async throws {
        for (answer, expected) in [(computing, 10.0), (computing(retryAfter: 2), 10), (computing(retryAfter: 20), 20)] {
            let pause = try await gap(answer, took: 0)
            XCTAssertEqual(pause, expected, accuracy: 0.001)
        }
        let slowEnough = try await gap(computing, took: 5)
        XCTAssertEqual(slowEnough, 2, accuracy: 0.001)
    }

    func testAnotherPeriodDuringThePauseAsksNoMore() async throws {
        var shown = true
        let outcome = try await HistoryFetch.load(path: path, now: { self.clock }, pause: { self.clock += $0; shown = false }, wanted: { shown }) { path, timeout in
            self.asked.append((path, timeout, self.clock))
            return self.computing(retryAfter: 10)
        }
        XCTAssertEqual(outcome, .abandoned)
        XCTAssertEqual(asked.count, 1)
    }

    func testAnotherPeriodEndsTheRepetition() async throws {
        var shown = true
        let outcome = try await load([computing], wanted: { defer { if self.asked.count == 2 { shown = false } }; return shown })
        XCTAssertEqual(outcome, .abandoned)
        XCTAssertLessThanOrEqual(asked.count, 3)
        XCTAssertGreaterThanOrEqual(asked.count, 2)
    }

    func testCancellingTheTaskEndsTheRepetition() async throws {
        let outcome = try await HistoryFetch.load(path: path, now: { self.clock }, pause: { _ in throw CancellationError() }) { path, timeout in
            self.asked.append((path, timeout, self.clock))
            return self.computing
        }
        XCTAssertEqual(outcome, .abandoned)
        XCTAssertEqual(asked.count, 1)
    }

    func testGivesUpAfterTenMinutes() async throws {
        let outcome = try await load([computing])
        XCTAssertEqual(outcome, .stillComputing)
        XCTAssertEqual(clock, 600, accuracy: 0.001)
        XCTAssertEqual(asked.count, 5)
    }

    func testOtherAnswersAreNotRepeated() async throws {
        for status in [200, 403, 413, 429, 500, 502, 503] {
            asked = []
            let answer = LinkResponse(status: status, body: ["error": "loopback_timeout"])
            let outcome = try await load([answer], took: 20)
            XCTAssertEqual(outcome, .response(answer), "\(status)")
            XCTAssertEqual(asked.count, 1, "\(status)")
        }
    }

    func testATimeoutOfTheAppIsNotRepeated() async {
        do {
            _ = try await load([done], took: 500)
            XCTFail("keine Zeitüberschreitung")
        } catch { XCTAssertEqual(error as? LinkError, .timeout) }
        XCTAssertEqual(asked.count, 1)
    }

    func testWithoutRepetitionItAsksOnce() async throws {
        let outcome = try await load([computing], retry: false)
        XCTAssertEqual(outcome, .stillComputing)
        XCTAssertEqual(asked.count, 1)
    }
}
