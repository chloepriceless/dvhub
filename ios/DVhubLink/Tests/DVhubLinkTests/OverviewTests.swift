import XCTest
@testable import DVhubLink

/// Statussatz, nächstes günstiges Fenster und E-Auto-Zeile des Überblicks.
final class OverviewTests: XCTestCase {
    private let cal: Calendar = {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = TimeZone(identifier: "Europe/Berlin")!
        return c
    }()
    private var now: Date { at(10, 5) }
    private func at(_ h: Int, _ m: Int = 0, day: Int = 22) -> Date { cal.date(from: DateComponents(year: 2026, month: 12, day: day, hour: h, minute: m))! }
    private func hhmm(_ d: Date) -> String {
        let c = cal.dateComponents([.hour, .minute], from: d)
        return String(format: "%02d:%02d", c.hour!, c.minute!)
    }

    override func setUpWithError() throws {
        // Der geprüfte Wortlaut ist deutsch, gleich in welcher Sprache der Rechner läuft.
        catalogBundle = Bundle(for: OverviewTests.self)
    }
    override func tearDown() { catalogBundle = .module }

    private func status(pv: Double? = 0, load: Double? = 500, battery: Double? = 0, imp: Double? = 0, exp: Double? = 0,
                        stop: Bool? = false, frozen: Bool? = false, alarms: Int? = 0, controls: LiveStatus.Controls? = nil) -> LiveStatus {
        var s = LiveStatus()
        s.pvTotalW = pv; s.loadW = load; s.batteryPowerW = battery; s.gridImportW = imp; s.gridExportW = exp
        s.emergencyStop = stop; s.telemetryFrozen = frozen; s.alarmsActive = alarms; s.controls = controls
        return s
    }
    private func detail(source: String?, alarms: [String] = []) -> StatusDetail? {
        StatusDetail.from(status: [
            "schedule": ["active": ["gridSetpointW": ["value": -50, "source": source.map { .string($0) } ?? .null]]],
            "victronAlarms": ["configured": true, "active": .array(alarms.map { .object(["label": .string($0)]) })],
        ])
    }
    private func make(_ s: LiveStatus?, online: Bool = true, connecting: Bool = false, source: String? = nil, schedule: JSONValue? = nil, plan: EosPlan? = nil) -> PlantSentence {
        // Regeln und Quelle stehen in der Antwort der Box nebeneinander.
        var whole = schedule?.object ?? ["rules": []]
        if let source, whole["active"] == nil { whole["active"] = ["gridSetpointW": ["value": -50, "source": .string(source)]] }
        return PlantSentence.make(.init(status: s, statusAt: at(9, 58), online: online, connecting: connecting, detail: detail(source: source), schedule: .object(whole), plan: plan),
                           now: now, calendar: cal, time: hhmm)
    }
    private func plan(_ rows: [(Int, Int, String?, String?)]) throws -> EosPlan {
        let list: [JSONValue] = rows.map { h, m, action, label in
            ["ts_utc": .string(ISO8601DateFormatter().string(from: at(h, m))), "zeitplanAction": action.map { .string($0) } ?? .null,
             "zeitplanLabel": label.map { .string($0) } ?? .null, "socPct": 50]
        }
        guard case .plan(let p) = EosPlan.answer(status: 200, body: ["available": true, "output": ["slotMinutes": 15, "rows": .array(list)]]) else { throw CocoaError(.coderInvalidValue) }
        return p
    }
    private let eosRules: JSONValue = ["rules": [["id": "opt-1", "enabled": true, "target": "gridSetpointW", "source": "forecast_optimizer", "optimizer": "eos", "start": "11:00", "end": "12:00", "value": 5000]]]

    // MARK: Vorrang

    func testPriority() {
        let all = LiveStatus.Controls.sample(dv: true, p14a: true, negative: true)
        XCTAssertEqual(make(status(stop: true, frozen: true, alarms: 2, controls: all)).level, .emergencyStop)
        XCTAssertEqual(make(status(stop: true, frozen: true, alarms: 2, controls: all)).headline, "Not-Halt aktiv")
        XCTAssertEqual(make(status(frozen: true, alarms: 2, controls: all)).level, .frozen)
        XCTAssertEqual(make(status(frozen: true, alarms: 2, controls: all), online: false).level, .noConnection)
        XCTAssertEqual(make(status(alarms: 2, controls: all)).level, .alarm)
        XCTAssertTrue(make(status(controls: all)).headline.contains("Direktvermarkter"))
        XCTAssertTrue(make(status(controls: .sample(dv: false, p14a: true, negative: true))).headline.contains("§14a"))
        XCTAssertTrue(make(status(controls: .sample(dv: false, p14a: false, negative: true))).headline.contains("Negativer Preis"))
        XCTAssertEqual(make(status()).level, .normal)
    }

    func testEmergencyStopSurvivesLostConnection() {
        let s = make(status(stop: true), online: false)
        XCTAssertEqual(s.level, .emergencyStop)
        XCTAssertEqual(s.reason, "keine Verbindung, Stand 09:58")
    }

    func testWithoutConnectionNothingIsClaimedAboutNow() {
        let s = make(status(battery: 3000), online: false, source: "eos_plan", schedule: eosRules)
        XCTAssertEqual(s.headline, "Keine Verbindung zur Anlage")
        XCTAssertNil(s.next)
        XCTAssertFalse(s.spoken.contains("Akku"))
        XCTAssertEqual(make(nil, connecting: true).headline, "Verbinde …")
        XCTAssertEqual(make(nil, online: false).level, .noConnection)
    }

    // MARK: Was gemessen ist

    func testActivityFromMeasuredValues() {
        func a(_ s: LiveStatus) -> String? { PlantSentence.activity(s) }
        XCTAssertEqual(a(status(pv: 5000, load: 500, battery: 4400)), "Akku lädt mit Solarstrom")
        XCTAssertEqual(a(status(pv: 0, load: 500, battery: 4000, imp: 4500)), "Akku lädt aus dem Netz")
        XCTAssertEqual(a(status(pv: 2500, load: 500, battery: 4000, imp: 2000)), "Akku lädt", "gemischt: keine Quelle behaupten")
        XCTAssertEqual(a(status(pv: nil, load: 500, battery: 4000, imp: 4500)), "Akku lädt", "ohne Solarwert keine Quelle behaupten")
        XCTAssertEqual(a(status(load: 800, battery: -800)), "Akku versorgt das Haus")
        XCTAssertEqual(a(status(load: 800, battery: -5000, exp: 4200)), "Akku speist ins Netz ein")
        XCTAssertEqual(a(status(load: 5000, battery: -1000, imp: 4000)), "Akku versorgt das Haus")
        XCTAssertEqual(a(status(load: 800, battery: 0, imp: 800)), "Akku hält, Haus am Netz")
        XCTAssertEqual(a(status(pv: 5000, load: 800, battery: 5, exp: 4200)), "Akku hält, Überschuss ins Netz")
        XCTAssertEqual(a(status(battery: 0, imp: nil, exp: nil)), "Akku hält")
        XCTAssertEqual(a(status(battery: nil, imp: 700)), "Strom kommt aus dem Netz")
        XCTAssertNil(a(status(battery: nil, imp: nil, exp: nil)))
        XCTAssertEqual(make(status(battery: nil, imp: nil, exp: nil)).headline, "Keine Leistungswerte")
    }

    // MARK: Warum

    func testReasonComesFromTheSourceAndIsNeverInvented() {
        XCTAssertEqual(make(status(), source: "eos_optimization").reason, "EOS-Plan")
        XCTAssertEqual(make(status(), source: "default").reason, "Grundeinstellung")
        XCTAssertEqual(make(status(), source: "manual_override").reason, "von Hand gesetzt")
        XCTAssertEqual(make(status(), source: "rule:opt-1", schedule: eosRules).reason, "EOS-Plan", "die Regel sagt, wer geplant hat")
        XCTAssertEqual(make(status(), source: "rule:opt-9").reason, "Optimierer", "ohne Regel ist der Planer unbekannt")
        XCTAssertEqual(make(status(), source: "rule:sma-3").reason, "Börsenautomatik")
        XCTAssertEqual(make(status(), source: "rule:abend").reason, "Zeitplan")
        XCTAssertNil(make(status(), source: "peak_shaving_restore").reason)
        XCTAssertNil(make(status(), source: nil).reason)
    }

    // MARK: Was als Nächstes kommt

    func testNextStepFromEosPlan() throws {
        let p = try plan([(10, 0, "hold", "Eigenverbrauch"), (10, 15, "hold", "Eigenverbrauch"), (10, 30, "unknown", "Unbekannt"), (13, 45, "grid_charge", "Akku lädt aus dem Netz")])
        XCTAssertEqual(make(status(), schedule: eosRules, plan: p).next, "ab 13:45 Akku aus dem Netz laden")
        XCTAssertEqual(make(status(), schedule: ["rules": []], plan: p).next, nil, "steuert EOS nicht, ist sein Plan nur eine Vorschau")
        let old = try plan([(10, 0, nil, "Eigenverbrauch"), (12, 0, nil, "Netzbezug")])
        XCTAssertEqual(make(status(), schedule: eosRules, plan: old).next, "ab 12:00 Netzbezug", "ohne zeitplanAction gilt das Etikett")
        let same = try plan([(10, 0, "hold", nil), (10, 15, "hold", nil)])
        XCTAssertEqual(make(status(), schedule: eosRules, plan: same).next, "ab 11:00 mit \(PlantSentence.kw(5000)) aus dem Netz", "der Plan ändert nichts mehr: dann die nächste Regel")
    }

    // MARK: Liste der nächsten Schritte

    private func steps(_ schedule: JSONValue?, _ plan: EosPlan? = nil, now: Date? = nil) -> [String] {
        PlanSteps.list(schedule: schedule, plan: plan, now: now ?? self.now, calendar: cal).map { "\(hhmm($0.start))–\(hhmm($0.end)) \($0.text) (\($0.origin?.title ?? "–"))" }
    }

    func testStepsMergeEqualPlanRowsAndStartWithTheCurrentOne() throws {
        let p = try plan([(9, 45, "charge", nil), (10, 0, "hold", nil), (10, 15, "hold", nil), (10, 30, "grid_charge", nil), (10, 45, "grid_charge", nil),
                          (11, 0, "unknown", nil), (11, 15, "grid_charge", nil)])
        XCTAssertEqual(steps(eosRules, p), ["10:00–10:30 Eigenverbrauch (EOS-Plan)", "10:30–11:00 Akku aus dem Netz laden (EOS-Plan)", "11:15–11:30 Akku aus dem Netz laden (EOS-Plan)"])
        XCTAssertEqual(PlanSteps.list(schedule: eosRules, plan: p, now: now, calendar: cal).map { $0.isNow(now) }, [true, false, false])
        XCTAssertEqual(PlanSteps.list(schedule: eosRules, plan: p, now: now, calendar: cal).last?.socPct, 50)
        XCTAssertNil(PlanSteps.list(schedule: eosRules, plan: p, now: now, calendar: cal).last?.averageCt, "ohne Preis im Plan kein Mittel")
        // Der Statussatz nennt genau den ersten kommenden Schritt der Liste.
        XCTAssertEqual(make(status(), schedule: eosRules, plan: p).next, "ab 10:30 Akku aus dem Netz laden")
    }

    func testStepsIgnoreAPlanThatDoesNotSteer() throws {
        let p = try plan([(10, 0, "hold", nil), (12, 0, "grid_charge", nil)])
        XCTAssertEqual(steps(["rules": []], p), [])
        XCTAssertEqual(steps(nil, p), [])
    }

    func testStepsFromRulesRepeatDailyAndMergeSlots() {
        let kw4 = PlantSentence.kw(4000), kw3 = PlantSentence.kw(3000)
        func slot(_ m: Int) -> JSONValue {
            ["id": .string("sma-\(m)"), "enabled": true, "target": "gridSetpointW", "source": "small_market_automation", "start": .string("18:\(String(format: "%02d", m))"),
             "end": .string(m == 45 ? "19:00" : "18:\(m + 15)"), "value": -4000, "slotTs": .double(at(18, m).timeIntervalSince1970 * 1000)]
        }
        let schedule: JSONValue = ["rules": [slot(0), slot(15), slot(30), slot(45),
                                             ["id": "a", "enabled": true, "target": "gridSetpointW", "start": "10:00", "end": "10:30", "value": 3000],
                                             ["id": "n", "enabled": true, "target": "gridSetpointW", "start": "23:00", "end": "01:00", "value": 0]]]
        XCTAssertEqual(steps(schedule), [
            "10:00–10:30 mit \(kw3) aus dem Netz (Zeitplan)", "18:00–19:00 mit \(kw4) einspeisen (Börsenautomatik)",
            "23:00–01:00 Eigenverbrauch (Zeitplan)", "10:00–10:30 mit \(kw3) aus dem Netz (Zeitplan)",
        ])
        XCTAssertEqual(steps(schedule, now: at(0, 30)).first, "23:00–01:00 Eigenverbrauch (Zeitplan)", "die Regel von gestern Abend läuft noch")
    }

    /// Wie die Box: Je Zeitpunkt gilt eine Regel, von Hand vor Automatik, sonst die erste der Liste.
    func testOverlappingRulesFollowTheOrderOfTheBox() throws {
        func rule(_ id: String, _ start: String, _ end: String, _ w: Double) -> JSONValue {
            ["id": .string(id), "enabled": true, "target": "gridSetpointW", "start": .string(start), "end": .string(end), "value": .double(w)]
        }
        let (kw2, kw3, kw4) = (PlantSentence.kw(2000), PlantSentence.kw(3000), PlantSentence.kw(4000))
        XCTAssertEqual(steps(["rules": [rule("sma-1", "18:00", "19:00", -4000), rule("hand", "18:30", "20:00", 2000)]]), [
            "18:00–18:30 mit \(kw4) einspeisen (Börsenautomatik)", "18:30–20:00 mit \(kw2) aus dem Netz (Zeitplan)",
        ])
        XCTAssertEqual(steps(["rules": [rule("a", "18:00", "20:00", -3000), rule("b", "18:30", "19:00", 2000)]]), ["18:00–20:00 mit \(kw3) einspeisen (Zeitplan)"])
        XCTAssertEqual(steps(["rules": [rule("leer", "18:00", "18:00", -3000)]]), [], "Ende = Beginn: gilt in der Box nie")
        // Auch der EOS-Plan weicht einer Regel von Hand.
        let p = try plan([(10, 0, "hold", nil), (10, 15, "hold", nil), (10, 30, "grid_charge", nil), (10, 45, "grid_charge", nil)])
        let eos = try XCTUnwrap(eosRules["rules"]?.array)
        XCTAssertEqual(steps(["rules": .array(eos + [rule("hand", "10:15", "10:45", 2000)])], p).prefix(3), [
            "10:00–10:15 Eigenverbrauch (EOS-Plan)", "10:15–10:45 mit \(kw2) aus dem Netz (Zeitplan)", "10:45–11:00 Akku aus dem Netz laden (EOS-Plan)",
        ])
    }

    /// Statussatz und laufender Schritt der Liste nennen denselben Grund.
    func testSentenceAndCurrentStepNameTheSameReason() throws {
        let holding = try plan([(10, 0, "hold", nil), (10, 15, "grid_charge", nil)])
        let charging = try plan([(10, 0, "grid_charge", nil), (10, 15, "hold", nil)])
        func both(_ source: String, _ p: EosPlan, value: Double = -50, at when: Date? = nil) -> [String?] {
            var o = eosRules.object ?? [:]
            var active: [String: JSONValue] = ["value": .double(value), "source": .string(source)]
            if let when { active["at"] = .double(when.timeIntervalSince1970 * 1000) }
            o["active"] = ["gridSetpointW": .object(active)]
            let step = PlanSteps.list(schedule: .object(o), plan: p, now: now, calendar: cal).first
            return [make(status(), source: source, schedule: .object(o), plan: p).reason, step?.origin?.title, step?.text]
        }
        // „Eigenverbrauch“ braucht keine Regel: Die Box meldet die Grundeinstellung, vorgesehen hat es EOS.
        XCTAssertEqual(both("default", holding), ["EOS-Plan", "EOS-Plan", "Eigenverbrauch"])
        // Der Plan will laden, die Box schreibt aber nur den Grundwert: Der Schritt wird nicht ausgeführt.
        XCTAssertEqual(both("default", charging), ["Grundeinstellung", "Grundeinstellung", "Eigenverbrauch"])
        XCTAssertEqual(both("manual_override", holding, value: 3000), ["von Hand gesetzt", "von Hand gesetzt", "mit \(PlantSentence.kw(3000)) aus dem Netz"])
        XCTAssertEqual(both("rule:opt-1", charging, value: 5000), ["EOS-Plan", "EOS-Plan", "Akku aus dem Netz laden"])
        // Kurz nach dem Wechsel stammt die Meldung noch vom Schritt davor.
        XCTAssertEqual(both("default", charging, at: at(9, 59)), ["EOS-Plan", "EOS-Plan", "Akku aus dem Netz laden"])
        XCTAssertEqual(both("default", charging, at: at(10, 4)), ["Grundeinstellung", "Grundeinstellung", "Eigenverbrauch"])
        XCTAssertEqual(both("peak_shaving_restore", holding, value: 4000), [nil, nil, "mit \(PlantSentence.kw(4000)) aus dem Netz"], "unbekannte Quelle: kein Grund")
    }

    func testStepsAcrossMidnightNameBothDays() {
        func step(_ a: Date, _ b: Date) -> [String] {
            let s = PlanStep(start: a, end: b, text: "x", origin: .eos)
            return [s.dayText(now: now, calendar: cal), s.spokenTime(now: now, calendar: cal, time: hhmm)]
        }
        XCTAssertEqual(step(at(19), at(11, 30, day: 23)), ["heute bis morgen", "heute 19:00 bis morgen 11:30"])
        XCTAssertEqual(step(at(18), at(19)), ["heute", "heute 18:00 bis 19:00"])
        XCTAssertEqual(step(at(22), at(0, day: 23)), ["heute", "heute 22:00 bis 00:00"], "Mitternacht gehört zum alten Tag")
        XCTAssertEqual(step(at(10), at(12)), ["jetzt", "jetzt, bis 12:00"])
        XCTAssertEqual(step(at(10), at(6, day: 23)), ["jetzt bis morgen", "jetzt, bis morgen 06:00"])
        XCTAssertEqual(step(at(9, day: 23), at(12, day: 23)), ["morgen", "morgen 09:00 bis 12:00"])
        // Sichtbar kurz („morgen bis Do“), sonst schneidet die schmale Spalte ab; VoiceOver sagt den ganzen Namen.
        let far = step(at(20, day: 23), at(6, day: 24))
        let short = at(6, day: 24).formatted(.dateTime.weekday(.abbreviated)), wide = at(6, day: 24).formatted(.dateTime.weekday(.wide))
        XCTAssertEqual(far, ["morgen bis \(short)", "morgen 20:00 bis \(wide) 06:00"])
    }

    func testNextStepTomorrowSaysSo() {
        let schedule: JSONValue = ["rules": [["id": "a", "enabled": true, "target": "gridSetpointW", "start": "09:00", "end": "09:30", "value": 3000]]]
        XCTAssertEqual(make(status(), schedule: schedule).next, "ab morgen 09:00 mit \(PlantSentence.kw(3000)) aus dem Netz")
    }

    func testNextStepFromScheduleRules() {
        let schedule: JSONValue = ["rules": [
            ["id": "a", "enabled": true, "target": "gridSetpointW", "start": "18:00", "end": "20:00", "value": -4000],
            ["id": "b", "enabled": false, "target": "gridSetpointW", "start": "11:00", "end": "12:00", "value": 5000],
            ["id": "c", "enabled": true, "target": "minSocPct", "start": "11:30", "end": "12:00", "value": 20],
            ["id": "d", "enabled": true, "target": "gridSetpointW", "start": "09:00", "end": "09:30", "value": 3000],
        ]]
        XCTAssertEqual(make(status(), schedule: schedule).next, "ab 18:00 mit \(PlantSentence.kw(4000)) einspeisen", "ausgeschaltete und andere Ziele zählen nicht")
        XCTAssertNil(make(status()).next, "ohne Zeitplan kein nächster Schritt")
        XCTAssertNil(make(status(stop: true), schedule: schedule).next, "im Not-Halt gilt kein Zeitplan")
    }

    // MARK: Preis

    private func prices(_ cts: [Double], from start: Date, own: Bool = true) -> [PricePoint] {
        cts.enumerated().map { i, c in
            PricePoint(start: start.addingTimeInterval(Double(i) * 3600), end: start.addingTimeInterval(Double(i + 1) * 3600), ctKwh: c / 2, importCtKwh: own ? c : nil)
        }
    }

    func testCheapWindowUsesOwnTariffFirst() throws {
        let box = prices([30, 28, 12, 10, 25, 33], from: at(10))
        let g = try XCTUnwrap(PriceGlance.make(box: box, market: prices([1, 1, 1], from: at(10), own: false), now: now))
        XCTAssertTrue(g.isImport)
        XCTAssertEqual(g.nowCt, 30)
        XCTAssertEqual(g.cheap?.start, at(12))
        XCTAssertEqual(g.cheap?.end, at(14))
        XCTAssertEqual(g.cheap?.averageCt, 11)
        XCTAssertFalse(g.isCheapNow(now))
        XCTAssertTrue(g.isCheapNow(at(12, 30)))
    }

    func testFixedPriceHasNoCheapWindow() throws {
        let g = try XCTUnwrap(PriceGlance.make(box: prices(Array(repeating: 29.9, count: 12), from: at(10)), market: [], now: now))
        XCTAssertNil(g.cheap)
        XCTAssertEqual(g.nowCt, 29.9)
    }

    func testMarketPriceOnlyWithoutOwnTariff() throws {
        let g = try XCTUnwrap(PriceGlance.make(box: [], market: prices([20, 10, 4, 4, 20], from: at(10), own: false), now: now))
        XCTAssertFalse(g.isImport)
        XCTAssertEqual(g.nowCt, 10)
        XCTAssertNil(PriceGlance.make(box: [], market: [], now: now))
        XCTAssertNil(PriceGlance.make(box: prices([1, 2], from: at(3)), market: [], now: now), "nur vergangene Preise")
        let later = try XCTUnwrap(PriceGlance.make(box: [], market: prices([20, 4, 4, 20], from: at(14), own: false), now: now))
        XCTAssertNil(later.nowCt, "für jetzt gibt es keinen Preis")
    }

    // MARK: E-Auto

    func testEVGlance() {
        XCTAssertFalse(EVState().isPresent)
        var s = EVState()
        s.vehicle = .init(title: "Ioniq", socPct: 61, rangeKm: nil, connected: true, charging: true, chargePowerW: 11000, plugged: true)
        XCTAssertTrue(s.isPresent)
        XCTAssertEqual(s.glance, "lädt mit \(PlantSentence.kw(11000))")
        s.vehicle.charging = false
        XCTAssertEqual(s.glance, "angesteckt")
        s.vehicle.plugged = false; s.vehicle.connected = false
        XCTAssertEqual(s.glance, "nicht angesteckt")
        s.vehicle.plugged = nil; s.vehicle.connected = nil
        XCTAssertNil(s.glance)
    }

    // MARK: Demo

    func testDemoSaysSomethingAllDayLong() throws {
        var p = DemoPlant(state: .init(startedAt: demoDate(2026, 11, 24, 10)), calendar: demoCalendar())
        var reasons = Set<String>(), nexts = 0
        for h in 0..<96 {
            let t = demoDate(2026, 11, 24, 0, 20).addingTimeInterval(Double(h) * 1800)
            let raw = p.respond("GET", "/api/status", now: t).body
            let eos = p.respond("GET", "/api/eos/plan", now: t)
            var plan: EosPlan?
            if case .plan(let x) = EosPlan.answer(status: eos.status, body: eos.body) { plan = x }
            let s = PlantSentence.make(.init(status: LiveStatus.from(p.compactStatus(at: t)), statusAt: t, online: true, detail: StatusDetail.from(status: raw), schedule: raw["schedule"], plan: plan),
                                       now: t, calendar: cal, time: hhmm)
            XCTAssertEqual(s.level, .normal, "\(t): \(s.spoken)")
            XCTAssertNotEqual(s.headline, "Keine Leistungswerte", "\(t)")
            if let r = s.reason { reasons.insert(r) }
            if s.next != nil { nexts += 1 }
        }
        XCTAssertTrue(reasons.contains("EOS-Plan"), "\(reasons)")
        XCTAssertGreaterThan(nexts, 48)
    }

    /// Satz und Liste sagen zu jeder Uhrzeit dasselbe: derselbe Grund wie der laufende Schritt, derselbe nächste
    /// Schritt. Mit fester Uhr, denn die Oberflächentests sehen nur die Stunde, zu der sie laufen.
    func testDemoSentenceAndPlanAgreeAroundTheClock() throws {
        var limited = 0, commas = 0
        // Ein Winter- und ein Sommertag im Stundenraster, jedes Mal eine frisch gestartete Demo wie im Oberflächentest.
        for (year, month, day) in [(2026, 12, 23), (2027, 6, 21)] {
            for hour in 0..<24 {
                let t = demoDate(year, month, day, hour, 7)
                var p = DemoPlant(state: .init(startedAt: t), calendar: demoCalendar())
                let raw = p.respond("GET", "/api/status", now: t).body
                let eos = p.respond("GET", "/api/eos/plan?rows=192", now: t)
                var plan: EosPlan?
                if case .plan(let x) = EosPlan.answer(status: eos.status, body: eos.body) { plan = x }
                let s = PlantSentence.make(.init(status: LiveStatus.from(p.compactStatus(at: t)), statusAt: t, online: true, detail: StatusDetail.from(status: raw), schedule: raw["schedule"], plan: plan),
                                           now: t, calendar: cal, time: hhmm)
                let steps = PlanSteps.list(schedule: raw["schedule"], plan: plan, now: t, calendar: cal)
                let current = try XCTUnwrap(steps.first { $0.isNow(t) }, "\(t)")
                // Unter einer Begrenzung nennt der Satz als Grund, was messbar geschieht, nicht die Quelle.
                if s.level == .limited { limited += 1 } else { XCTAssertEqual(s.reason, current.origin?.title, "\(t): \(s.spoken)") }
                let next = try XCTUnwrap(steps.first { $0.start > t }, "\(t)")
                XCTAssertTrue(s.next?.hasSuffix("\(hhmm(next.start)) \(next.text)") == true, "\(t): \(s.spoken) / \(next)")
                if s.headline.contains(", ") { commas += 1 }
            }
        }
        // Beide Fälle, an denen der Oberflächentest je nach Uhrzeit scheiterte, kommen vor.
        XCTAssertGreaterThan(limited, 0)
        XCTAssertGreaterThan(commas, 0)
    }
}

private extension LiveStatus.Controls {
    static func sample(dv: Bool, p14a: Bool, negative: Bool) -> LiveStatus.Controls? {
        let s: JSONValue = ["controls": ["dv": ["curtailed": .bool(dv), "limitPct": dv ? 0 : .null], "p14a": ["active": .bool(p14a), "limitW": 4200],
                                         "negativePrice": ["active": .bool(negative), "protection": true]]]
        return LiveStatus.from(s)?.controls
    }
}
