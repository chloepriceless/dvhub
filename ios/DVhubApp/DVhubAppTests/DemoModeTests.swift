// DemoModeTests.swift — der Demo-Modus in der App (läuft im Prozess der App):
// starten und beenden, die Demo als eigener Eintrag der Anlagenliste, Bedienen
// ohne Bestätigung am Gerät, Stand für Widgets — und vor allem: Solange die
// Demo gewählt ist, führt kein Weg zu einer gekoppelten Anlage.

import XCTest
import DVhubLink
@testable import DVhub

@MainActor
final class DemoModeTests: XCTestCase {
    private var selectedBefore: String?
    private var localBefore: String?

    override func setUp() async throws {
        selectedBefore = SharedStore.selectedSystemId
        localBefore = UserDefaults.standard.string(forKey: AppModel.selectedKey)
        DemoStore.end()
        // Uhr der Demo auf Mittag: Werktags von 07:00 bis 08:30 ist das Auto unterwegs, dann lädt es
        // nicht — die Tests dürfen nicht davon abhängen, wann sie laufen.
        let now = Date()
        let noon = Calendar.current.date(bySettingHour: 12, minute: 0, second: 0, of: now) ?? now
        UserDefaults.standard.set(noon.timeIntervalSince(now) / 3600, forKey: "DVHUB_DEMO_SHIFT")
    }

    override func tearDown() async throws {
        UserDefaults.standard.removeObject(forKey: "DVHUB_DEMO_SHIFT")
        DemoStore.end()
        SystemController.forgetMailbox(DemoPlant.boxId)
        SharedStore.selectedSystemId = selectedBefore
        UserDefaults.standard.set(localBefore, forKey: AppModel.selectedKey)
    }

    /// Wartet, bis `condition` gilt (höchstens `seconds`).
    private func eventually(_ what: String, within seconds: Double = 5, file: StaticString = #filePath, line: UInt = #line, _ condition: () -> Bool) async {
        let deadline = Date().addingTimeInterval(seconds)
        while !condition(), Date() < deadline { try? await Task.sleep(for: .milliseconds(40)) }
        XCTAssert(condition(), what, file: file, line: line)
    }

    /// Ohne Signatur gebaut (CODE_SIGNING_ALLOWED=NO) sperrt iOS der App den Schlüsselbund (-34018). Dann bleibt nur die
    /// Prüfung am Schlüsselbund aus, und der Test meldet sich am Ende als übersprungen statt als bestanden.
    private var keychainBlocked: Bool {
        do { _ = try KeyStore.loadSystems(); return false }
        catch LinkError.keychain(let status) { return status == errSecMissingEntitlement }
        catch { return false }
    }

    private func reportSkippedKeychain() throws {
        if keychainBlocked { throw XCTSkip("Alles geprüft bis auf den Schlüsselbund: Die App ist ohne Signatur gebaut") }
    }

    // MARK: Starten, bedienen, beenden

    func testDemoIsItsOwnMarkedEntryAndEndsCleanly() async throws {
        let model = AppModel()
        model.activate()
        let paired = model.systems
        XCTAssertFalse(model.demoActive)
        XCTAssertFalse(model.entries.contains { $0.isDemo })

        model.startDemo()
        XCTAssert(model.demoActive)
        XCTAssert(model.selectedIsDemo)
        XCTAssertEqual(model.entries.filter(\.isDemo).count, 1, "genau ein Eintrag, als Demo erkennbar")
        XCTAssertEqual(model.systems, paired, "die gekoppelten Anlagen bleiben, wie sie sind")
        XCTAssert(DemoStore.isSelected)
        let demo = try XCTUnwrap(model.selected)
        XCTAssert(demo.isDemo)
        XCTAssert(demo.credentials.routes.isEmpty, "die Demo hat keinen Weg nach außen")
        XCTAssertNil(demo.credentials.keyRef)

        await eventually("die Demo verbindet sich sofort") { demo.state == .online(.demo) }
        await eventually("Live-Werte kommen") { demo.displayStatus?.soc != nil }
        XCTAssert(demo.canControl)
        await demo.refreshDetail(maxAge: 0)
        XCTAssertNotNil(demo.detail?.pvTotalW)
        await demo.refreshToday(maxAge: 0)
        XCTAssertFalse(demo.todayValues(BoxData.socKey).isEmpty)
        if case .ok(let day) = await BoxData.history(demo, view: .day, date: Date()) { XCTAssertNotNil(day.kpi("loadKwh")) } else { XCTFail("Historie fehlt") }
        await eventually("die Meldungen der Demo stehen im Briefkasten") { !demo.events.isEmpty }

        // Im Schlüsselbund steht von der Demo nichts.
        if !keychainBlocked { XCTAssertFalse(try KeyStore.loadSystems().contains { $0.isDemo }) }

        // Neustart der App: Die Demo ist noch da und gewählt.
        let again = AppModel()
        again.activate()
        XCTAssert(again.demoActive)
        XCTAssert(again.selectedIsDemo)
        again.deactivate()

        model.endDemo()
        XCTAssertFalse(model.demoActive)
        XCTAssertFalse(model.entries.contains { $0.isDemo })
        XCTAssertNil(model.controllers[DemoPlant.boxId])
        XCTAssertEqual(model.selectedId, paired.first?.id)
        XCTAssertFalse(DemoStore.isActive)
        XCTAssertFalse(DemoStore.isSelected)
        XCTAssertNil(UserDefaults.standard.data(forKey: "mailbox.\(DemoPlant.boxId)"), "Meldungen der Demo sind fort")
        model.deactivate()
        try reportSkippedKeychain()
    }

    func testControlsWorkWithoutDeviceConfirmationAndChangeOnlyTheDemo() async throws {
        let model = AppModel()
        model.activate()
        model.startDemo()
        let demo = try XCTUnwrap(model.selected)
        await eventually("verbunden") { demo.isOnline }

        // Not-Halt: keine Rückfrage per Face ID / Code (im Test gäbe es niemanden, der sie beantwortet).
        let stop = await demo.confirmedPost("/api/control/stop", body: [:], reason: "Not-Halt auslösen")
        XCTAssert(stop.ok, stop.text)
        await eventually("der Leitstand zeigt den Not-Halt") { demo.displayStatus?.emergencyStop == true }
        let resume = await demo.confirmedPost("/api/control/resume", body: [:], reason: "Not-Halt aufheben")
        XCTAssert(resume.ok, resume.text)
        await eventually("aufgehoben") { demo.displayStatus?.emergencyStop == false }

        // Sofort laden: Das Haus zieht entsprechend mehr.
        let before = try XCTUnwrap(demo.displayStatus?.loadW)
        let charge = await demo.confirmed("Sofort laden") {
            let r = try await demo.request("POST", "/api/ev/override", body: EVEdit.chargeNow(powerW: 11_000, durationMin: nil))
            let out = OverrideOutcome.from(r, action: .charge)
            return WriteFeedback(ok: out.ok, text: out.message)
        }
        XCTAssert(charge.ok, charge.text)
        await eventually("die Wallbox lädt sichtbar") { (demo.displayStatus?.loadW ?? 0) > before + 6000 }
        let answer = try await demo.request("GET", "/api/ev")
        let ev = try XCTUnwrap(EVState.from(answer.body))
        XCTAssertEqual(ev.override?.stop, false)

        // Der Zustand überlebt einen Neustart der App (gespeichert, nicht im Schlüsselbund).
        XCTAssertNotNil(DemoStore.loadState()?.evOverride)
        // … und nach dem Beenden beginnt eine neue Demo frisch.
        model.endDemo()
        model.startDemo()
        XCTAssertNil(DemoStore.loadState()?.evOverride)
        model.endDemo()
        model.deactivate()
    }

    // MARK: Kein Weg zu einer gekoppelten Anlage

    func testWhileTheDemoIsSelectedNothingReachesAPairedPlant() async throws {
        let model = AppModel()
        model.activate()
        model.startDemo()

        // Widgets, Kurzbefehle und Hintergrundabruf fragen hier nach Zugangsdaten: Es gibt keine.
        XCTAssertThrowsError(try LinkAccess.selected()) { XCTAssertEqual($0 as? LinkAccess.Failure, .demo) }
        // Der Abruf rechnet stattdessen den Stand der Demo.
        guard case .fresh(let snap) = await SnapshotRefresher.refresh(timeout: 3) else { return XCTFail("kein Stand der Demo") }
        XCTAssert(snap.isDemo)
        XCTAssertEqual(snap.boxName, DemoStore.name)
        XCTAssert((0...100).contains(snap.soc ?? -1))
        XCTAssertLessThan(abs(snap.at.timeIntervalSince(DemoStore.now)), 5)

        // Der Not-Halt-Kurzbefehl schaltet nur die Demo.
        XCTAssertEqual(EmergencyStopAction.Target.current, .demo)
        let outcome = try await EmergencyStopAction.run(stop: true, confirmed: .demo)
        XCTAssertEqual(outcome, .done)
        XCTAssertEqual(DemoStore.loadState()?.emergencyStop, true)
        XCTAssertEqual(DemoStore.snapshot()?.emergencyStop, true)
        _ = try await EmergencyStopAction.run(stop: false, confirmed: .demo)
        XCTAssertEqual(DemoStore.loadState()?.emergencyStop, false)

        // Vorausgezeichnete Stände für die Widgets: acht Viertelstunden, alle als Demo gekennzeichnet.
        let ahead = SnapshotRefresher.ahead()
        XCTAssertEqual(ahead.count, 8)
        XCTAssert(ahead.allSatisfy(\.isDemo))
        XCTAssertEqual(ahead[1].at.timeIntervalSince(ahead[0].at), 900, accuracy: 0.01)

        model.endDemo()
        XCTAssert(SnapshotRefresher.ahead().isEmpty, "ohne Demo zeichnet kein Widget voraus")
        XCTAssertNil(DemoStore.snapshot())
        // Jetzt gilt wieder die übliche Antwort: keine Anlage — oder die erste gekoppelte.
        if model.systems.isEmpty, !keychainBlocked {
            XCTAssertThrowsError(try LinkAccess.selected()) { XCTAssertEqual($0 as? LinkAccess.Failure, .noSystem) }
        }
        model.deactivate()
        try reportSkippedKeychain()
    }

    /// Gegenprüfung adb63bc9 (P1): Zwischen Rückfrage und Ausführung kann sich die Auswahl ändern
    /// (eine Kopplung wird fertig, die Demo endet). Geschaltet wird nur das Ziel aus der Rückfrage.
    func testEmergencyStopActsOnlyOnTheConfirmedTarget() async throws {
        let model = AppModel()
        model.activate()

        // „Nur die Demo“ bestätigt, dann endet die Demo: Es schaltet nichts — und sie lebt nicht wieder auf.
        model.startDemo()
        let demo = EmergencyStopAction.Target.current
        XCTAssertEqual(demo, .demo)
        model.endDemo()
        do {
            _ = try await EmergencyStopAction.run(stop: true, confirmed: demo)
            XCTFail("die Demo gibt es nicht mehr — es darf nichts geschaltet werden")
        } catch IntentFailure.targetChanged {} catch { XCTFail("unerwartet: \(error)") }
        XCTAssertFalse(DemoStore.isActive, "der Kurzbefehl legt die Demo nicht neu an")
        XCTAssertNil(DemoStore.existingBox)

        // Eine Anlage bestätigt, dann wird die Demo gewählt: Die Demo wird nicht geschaltet (und keine Anlage erreicht).
        let plant = EmergencyStopAction.Target.current
        XCTAssertEqual(plant, .plant(model.selectedId))
        model.startDemo()
        do {
            _ = try await EmergencyStopAction.run(stop: true, confirmed: plant)
            XCTFail("inzwischen ist die Demo gewählt — es darf nichts geschaltet werden")
        } catch IntentFailure.targetChanged {} catch { XCTFail("unerwartet: \(error)") }
        XCTAssertEqual(DemoStore.loadState()?.emergencyStop, false)
        // Eine andere Anlage als die bestätigte gilt ebenso als geändert.
        model.endDemo()
        do {
            _ = try await EmergencyStopAction.run(stop: true, confirmed: .plant("eine-andere-anlage"))
            XCTFail("andere Anlage als bestätigt")
        } catch IntentFailure.targetChanged {} catch { XCTFail("unerwartet: \(error)") }
        model.deactivate()
    }

    /// Eine Regel mit Stopp-Stand schaltet sich ab und bleibt aus, auch wenn der Akku wieder steigt.
    /// Das gilt auch für die Stände, die Widgets im Voraus zeichnen.
    func testWidgetStatesKeepARuleOffOnceItStopped() throws {
        let cal = Calendar.current
        let rule: JSONValue = ["id": "t", "enabled": true, "target": "gridSetpointW", "start": "00:00", "end": "23:59",
                               "value": -3000, "stopSocPct": 60, "source": "manual"]
        var compared = 0
        for day in 0..<10 {
            let from = cal.date(byAdding: .day, value: day, to: cal.startOfDay(for: Date()))!.addingTimeInterval(7 * 3600)
            var without = DemoPlant.State(startedAt: cal.startOfDay(for: Date()))
            without.manualRules = []
            var with = without
            with.manualRules = [rule]
            let plain = DemoPlant(state: without), ruled = DemoPlant(state: with)
            // Erst unter dem Stopp-Stand (die Regel schaltet sich ab), später wieder darüber.
            guard plain.live(at: from.addingTimeInterval(900)).soc < 60 else { continue }
            DemoStore.save(with)
            for (i, snap) in DemoStore.ahead(from: from, count: 40).enumerated() {
                let at = from.addingTimeInterval(Double(i + 1) * 900)
                let off = plain.live(at: at), on = ruled.live(at: at)
                guard off.soc > 61, abs(off.gridExportW - on.gridExportW) > 200 else { continue }
                compared += 1
                XCTAssertEqual(snap.gridExportW ?? -1, off.gridExportW, accuracy: 1, "\(at): die abgeschaltete Regel wirkt wieder")
            }
            if compared > 0 { break }
        }
        XCTAssertGreaterThan(compared, 0, "kein Zeitpunkt, an dem die Regel einen Unterschied machte")
    }

    func testAnEndedDemoIsNotRevivedByALateAnswer() async {
        DemoStore.start()
        let box = DemoStore.box
        XCTAssert(DemoStore.isActive)
        DemoStore.end()
        // Eine alte Verbindung antwortet noch — ihr Zustand darf die Demo nicht wieder anlegen.
        _ = await box.request("POST", "/api/control/stop", body: [:])
        XCTAssertFalse(DemoStore.isActive)
        XCTAssertNil(DemoStore.loadState())
    }

    // MARK: Markt und Nachrichten

    func testDemoSourceFeedsMarketAndNewsOffline() async throws {
        DemoStore.start()
        let plant = try XCTUnwrap(DemoStore.plant())
        let source = DemoOnline(market: DemoMarket(world: plant.world))
        let market = MarketStore(source: source)
        XCTAssert(market.isSample)
        await market.refresh()
        XCTAssertEqual(market.prices(on: market.today).count, 96)
        XCTAssert(market.hasTomorrow)
        XCTAssertNotNil(market.outlook)
        XCTAssertNil(market.priceError)
        XCTAssertNil(market.outlookError)
        let news = NewsStore(source: source)
        XCTAssert(news.isSample)
        await news.refresh()
        XCTAssertEqual(news.items.count, 8)
        XCTAssert(news.items.allSatisfy { $0.source.hasPrefix("Beispiel") || $0.source.hasPrefix("Example") })
        XCTAssertNil(news.error)
    }

    /// Antwortet mit festen Preisen, auf Wunsch verzögert.
    private struct StubOnline: OnlineSource {
        let id: String
        let caches = false
        let isSample = false
        let price: Double
        let delay: Duration
        var newsSeenKey: String { "test.news.lastSeen.\(id)" }
        /// Zeitpunkt der einen Meldung dieser Quelle.
        var newsAt = Date(timeIntervalSince1970: 1_800_000_000)

        func get(_ path: String, query: [URLQueryItem]) async throws -> JSONValue {
            try await Task.sleep(for: delay)
            if path == "api/news" {
                return ["items": [["title": .string("Meldung \(id)"), "excerpt": "", "link": .string("https://example.org/\(id)"),
                                   "source_name": .string("Quelle \(id)"), "published_at": .string(ISO.string(newsAt))]], "total": 1]
            }
            guard path == "api/prices" else { throw Online.Failure.status(404) }
            let start = MarketTime.startOfDay(Date())
            let rows: [JSONValue] = (0..<96).map { i in
                ["ts": .string(ISO.string(start.addingTimeInterval(Double(i) * 900))), "price": .double(price), "resolution": "15min"]
            }
            return ["data": .array(rows)]
        }
    }

    func testSwitchingTheSourceNeverMixesAnswers() async {
        let slow = StubOnline(id: "langsam", price: 100, delay: .milliseconds(400))
        let fast = StubOnline(id: "schnell", price: 500, delay: .milliseconds(10))
        let market = MarketStore(source: slow)
        let running = Task { await market.refresh(force: true) }
        try? await Task.sleep(for: .milliseconds(60))
        // Quelle wechseln, während die alte noch lädt (Demo gewählt bzw. verlassen).
        market.use(fast)
        await eventually("die neue Quelle lädt") { market.prices.count == 96 }
        XCTAssertEqual(market.prices.first?.ctKwh, 50)
        await running.value
        try? await Task.sleep(for: .milliseconds(500))
        XCTAssertEqual(market.prices.first?.ctKwh, 50, "die späte Antwort der alten Quelle überschreibt nichts")
        XCTAssertFalse(market.loading)
    }

    /// Gegenprüfung adb63bc9: Beispielmeldungen der Demo dürfen das Lesezeichen der echten Nachrichten
    /// nicht verschieben, und der Leser beginnt mit der Quelle neu.
    func testNewsKeepOneReadCursorPerSource() async {
        var live = StubOnline(id: "echt", price: 1, delay: .zero)
        live.newsAt = Date(timeIntervalSince1970: 1_800_000_000)
        var demo = StubOnline(id: "beispiel", price: 1, delay: .zero)
        demo.newsAt = Date(timeIntervalSince1970: 1_900_000_000)   // jünger als jede echte Meldung
        for key in [live.newsSeenKey, demo.newsSeenKey] { UserDefaults.standard.removeObject(forKey: key) }
        defer { for key in [live.newsSeenKey, demo.newsSeenKey] { UserDefaults.standard.removeObject(forKey: key) } }

        let news = NewsStore(source: live)
        await news.refresh(force: true)
        XCTAssertEqual(news.lastSeen, live.newsAt, "beim ersten Laden gilt alles als gesehen")
        let epoch = news.epoch

        news.use(demo)
        XCTAssertNil(news.lastSeen, "die Demo beginnt mit eigenem Lesezeichen")
        XCTAssertEqual(news.epoch, epoch + 1, "der Leser beginnt neu (Filter, geöffnete Meldung)")
        await eventually("die Beispielmeldungen laden") { news.items.first?.source == "Quelle beispiel" }
        news.markSeen()
        XCTAssertEqual(news.lastSeen, demo.newsAt)

        news.use(live)
        XCTAssertEqual(news.lastSeen, live.newsAt, "das Lesezeichen der echten Nachrichten steht, wo es war")
        XCTAssertEqual(UserDefaults.standard.object(forKey: live.newsSeenKey) as? Date, live.newsAt)
        await eventually("die echten Meldungen laden") { news.items.first?.source == "Quelle echt" }
        XCTAssertEqual(news.unseenCount, 0)
    }
}


/// Historie gegen eine nachgestellte Anlage: Sie verhält sich wie die Demo, beantwortet aber die Historie
/// mit den vorgegebenen Antworten (die letzte gilt weiter).
private actor ScriptedPlant: PlantConnection {
    private let inner: DemoConnection
    private var answers: [LinkResponse]
    private(set) var asked: [(path: String, timeout: TimeInterval)] = []
    /// Angehalten: Historie-Abfragen warten auf `release` — wie bei der echten Anlage nicht abbrechbar.
    private var holding = false
    private var held: [CheckedContinuation<Void, Never>] = []
    func hold(_ on: Bool) { holding = on }
    /// Die älteste wartende Abfrage beantworten.
    func release() { if !held.isEmpty { held.removeFirst().resume() } }
    nonisolated let events: AsyncStream<LinkEvent>
    nonisolated let route: LinkRoute

    init(_ inner: DemoConnection, _ answers: [LinkResponse]) {
        self.inner = inner
        self.answers = answers
        events = inner.events
        route = inner.route
    }

    var isSessionReady: Bool { get async { await inner.isSessionReady } }
    func subscribe(live: Bool, intervalMs: Int) async throws { await inner.subscribe(live: live, intervalMs: intervalMs) }
    func fetchMailbox(timeout: TimeInterval) async throws -> [MailboxItem] { [] }
    func ackMailbox(_ ids: [String]) async throws {}
    func close() async { await inner.close() }

    func request(_ method: String, _ path: String, body: JSONValue?, timeout: TimeInterval) async throws -> LinkResponse {
        asked.append((path, timeout))
        guard path.hasPrefix("/api/history/") else { return try await inner.request(method, path, body: body, timeout: timeout) }
        if holding { await withCheckedContinuation { held.append($0) } }
        return answers.count > 1 ? answers.removeFirst() : answers[0]
    }
}

private struct ScriptedDialer: PlantDialer {
    let plant: ScriptedPlant
    let confirmsOnDevice = false
    func routes(for credentials: LinkCredentials) -> [LinkRoute] { [plant.route] }
    func prepare(_ credentials: LinkCredentials) throws -> (LinkRoute) async throws -> any PlantConnection {
        let plant = plant
        return { _ in plant }
    }
}

@MainActor
final class HistoryLoadingTests: XCTestCase {
    private let computing = LinkResponse(status: 202, body: ["ok": false, "error": "computing"])
    private let empty = LinkResponse(status: 200, body: ["ok": true, "view": "day", "date": "2026-12-23", "kpis": [:], "charts": [:], "rows": []])
    private var controller: SystemController?

    override func tearDown() async throws {
        controller?.stop()
        SystemController.forgetMailbox(DemoPlant.boxId)
    }

    private func connected(_ answers: [LinkResponse]) async throws -> (SystemController, ScriptedPlant) {
        let box = DemoBox(state: .init(startedAt: Date()), clock: { Date() }, onChange: { _ in })
        let plant = ScriptedPlant(DemoConnection(box: box, name: "Probe"), answers)
        let c = SystemController(credentials: .demo(name: "Probe"), dialer: ScriptedDialer(plant: plant))
        controller = c
        c.start()
        let deadline = Date().addingTimeInterval(5)
        while !c.isOnline, Date() < deadline { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssert(c.isOnline)
        return (c, plant)
    }

    private func history(_ plant: ScriptedPlant) async -> [(path: String, timeout: TimeInterval)] {
        await plant.asked.filter { $0.path.hasPrefix("/api/history/") }
    }

    func testHistoryWaitsForThePlantOtherRequestsDoNot() async throws {
        let (c, plant) = try await connected([empty])
        _ = await BoxData.history(c, view: .day, date: Date())
        _ = try await c.request("GET", "/api/status")
        let asked = await plant.asked
        let history = try XCTUnwrap(asked.first { $0.path.hasPrefix("/api/history/") })
        XCTAssert(history.path.hasSuffix("&wait=120"), history.path)
        XCTAssertEqual(history.timeout, 130)
        let status = try XCTUnwrap(asked.last { $0.path == "/api/status" })
        XCTAssertEqual(status.timeout, 20)
    }

    func testResultArrivesAfterThePlantWasStillComputing() async throws {
        let (c, plant) = try await connected([computing, computing, empty])
        let result = await BoxData.history(c, view: .day, date: Date()) { true }
        guard case .ok = result else { return XCTFail("\(result)") }
        let asked = await history(plant)
        XCTAssertEqual(asked.count, 3)
    }

    func testAnOlderPlantIsAskedOnceAndTheMessageIsUnderstandable() async throws {
        let (c, plant) = try await connected([LinkResponse(status: 502, body: ["error": "loopback_timeout"])])
        let result = await BoxData.history(c, view: .year, date: Date())
        guard case .failed(let message) = result else { return XCTFail("\(result)") }
        XCTAssertFalse(message.contains("502"), message)
        let asked = await history(plant)
        XCTAssertEqual(asked.count, 1)
    }

    /// Markt und Details fragen einmal; der Markt darf an einer rechnenden Anlage nicht hängen bleiben.
    func testMarketDoesNotRepeatWhileThePlantIsComputing() async throws {
        let (c, plant) = try await connected([computing])
        await c.refreshEnergy(maxAge: 0)
        let asked = await history(plant)
        XCTAssertEqual(asked.count, 1)
        XCTAssertNotNil(c.energy.error)
    }

    // MARK: Laden der Ansicht (HistoryLoader)

    private func day(_ y: Int, _ m: Int, _ d: Int = 1) -> Date {
        Calendar.current.date(from: DateComponents(year: y, month: m, day: d, hour: 12))!
    }

    private func until(_ what: String, file: StaticString = #filePath, line: UInt = #line, _ condition: () async -> Bool) async throws {
        let deadline = Date().addingTimeInterval(5)
        while !(await condition()), Date() < deadline { try await Task.sleep(for: .milliseconds(20)) }
        let ok = await condition()
        XCTAssert(ok, what, file: file, line: line)
    }

    /// Jahr → Monat → Jahr, während das erste Jahr noch rechnet: Endet die erste, abgebrochene Ladung,
    /// bleibt der Ladekreis der dritten stehen.
    func testAnOldLoadDoesNotTurnOffTheSpinnerOfTheNewOne() async throws {
        let (c, plant) = try await connected([empty])
        await plant.hold(true)
        let loader = HistoryLoader()
        let year = day(2025, 1), month = day(2025, 3)
        let first = Task { await loader.load(c, period: .year, date: year, force: false) }
        try await until("erste Abfrage") { await self.history(plant).count == 1 }
        first.cancel()
        let second = Task { await loader.load(c, period: .month, date: month, force: false) }
        try await until("zweite Abfrage") { await self.history(plant).count == 2 }
        second.cancel()
        let third = Task { await loader.load(c, period: .year, date: year, force: false) }
        try await until("dritte Abfrage") { await self.history(plant).count == 3 }
        await plant.release()
        await first.value
        XCTAssert(loader.loading, "die dritte Ladung läuft noch")
        third.cancel()
        await plant.release()
        await plant.release()
        await second.value
        await third.value
    }

    /// Viermal schnell „Zurück“: Die Anlage bekommt nur den Zeitraum, bei dem man stehen bleibt. Jede Abfrage
    /// belegt an älteren Anlagen 20 s lang einen der vier Plätze, die auch Status und Bedienung brauchen.
    func testQuickBrowsingAsksOnlyForThePeriodOneStaysOn() async throws {
        let (c, plant) = try await connected([empty])
        let loader = HistoryLoader()
        await loader.load(c, period: .month, date: day(2025, 8), force: false)
        let before = await history(plant).count
        await plant.hold(true)
        var tasks: [Task<Void, Never>] = []
        for month in [7, 6, 5, 4] {
            tasks.last?.cancel()
            let date = day(2025, month)
            tasks.append(Task { await loader.load(c, period: .month, date: date, force: false) })
            try await Task.sleep(for: .milliseconds(60))
        }
        try await Task.sleep(for: .milliseconds(1200))
        let asked = await history(plant).dropFirst(before).map(\.path)
        XCTAssertEqual(asked.count, 1, "\(asked)")
        XCTAssert(asked.last?.contains("date=2025-04-01") == true, "\(asked)")
        XCTAssert(loader.loading)
        tasks.last?.cancel()
        await plant.hold(false)
        for _ in 0..<4 { await plant.release() }
        for task in tasks { await task.value }
    }

    /// Der laufende Zeitraum wächst weiter, auch wenn das gewählte Datum nicht „heute“ ist (Monat aus der
    /// Jahrestabelle: Datum = Monatserster). Ein abgeschlossener wird nicht noch einmal geholt.
    func testARunningPeriodIsLoadedAgainAFinishedOneIsNot() async throws {
        let (c, plant) = try await connected([empty])
        let loader = HistoryLoader()
        let year = Calendar.current.component(.year, from: Date())
        func asked(_ date: Date) async -> Int {
            let param = "date=\(HistorySummary.dateParam(date))&"
            return await history(plant).filter { $0.path.contains(param) }.count
        }
        for (date, expected) in [(day(year, 1), 2), (day(year - 2, 1), 1)] {
            await loader.load(c, period: .year, date: date, force: false)
            await loader.load(c, period: .year, date: date, force: false)
            let count = await asked(date)
            XCTAssertEqual(count, expected, "\(date)")
        }
    }

    // MARK: Überblick (SystemController)

    /// Die Historie von heute rechnet lange: Status, Plan und E-Auto kommen trotzdem jede Minute.
    func testASlowHistoryDoesNotHoldUpStatus() async throws {
        let (c, plant) = try await connected([empty])
        await plant.hold(true)
        var now = Date()
        c.clock = { now }
        let loop = Task {
            await c.keepOverviewFresh(pause: {
                now += 61
                try? await Task.sleep(for: .milliseconds(30))
            })
        }
        try await until("Status kommt weiter") { await plant.asked.filter { $0.path == "/api/status" }.count >= 4 }
        let history = await history(plant)
        XCTAssertEqual(history.count, 1, "die hängende Historie wird nicht ein zweites Mal gefragt")
        loop.cancel()
        await plant.hold(false)
        await plant.release()
        await loop.value
    }

    /// Ohne Verbindung darf die E-Auto-Zeile nicht stundenlang „lädt mit 11 kW“ behaupten.
    func testAnOldCarStandIsNotShownAsNow() async throws {
        let (c, _) = try await connected([empty])
        await c.refreshEV()
        XCTAssertNotNil(c.ev(at: Date()))
        c.stop()
        XCTAssertNotNil(c.ev(at: Date().addingTimeInterval(240)), "kurz bleibt der Stand stehen")
        XCTAssertNil(c.ev(at: Date().addingTimeInterval(600)))
    }
}
