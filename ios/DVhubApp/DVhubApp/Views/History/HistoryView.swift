// HistoryView.swift — Historie: Tag, Woche, Monat, Jahr aus /api/history/summary
// als kompakte Zahlenkarten, gerechnet wie die Weboberfläche (HistoryFigures
// im Paket). Antippen klappt die Einzelposten auf. Jede Karte trägt den
// Unterschied zum vorigen Zeitraum — ein laufender Zeitraum steht dabei nur
// gegen denselben Abschnitt (HistoryComparison). Ein kleines Diagramm bleibt,
// die übrigen gibt es im Browser. Woche/Monat/Jahr brauchen in DVhub Pro.

import SwiftUI
import Charts
import DVhubLink

/// Laden der Historie, getrennt von der Ansicht, damit Tests es prüfen.
@MainActor
@Observable
final class HistoryLoader {
    struct Key: Equatable { let period: HistoryPeriod; let day: String; let online: Bool }

    private(set) var summary: HistorySummary?
    /// Voriger Zeitraum — nur für den Vergleich, er kommt nach den Hauptzahlen.
    private(set) var previous: HistorySummary?
    private(set) var loading = false
    private(set) var message: String?
    private(set) var proRequired = false
    /// Nummer der jüngsten Ladung. Nicht der Zeitraum: Nach Jahr → Monat → Jahr gleicht er dem der abgebrochenen
    /// ersten Ladung, und die schaltete den Ladekreis der dritten aus.
    private var run = 0
    /// Beim Blättern erst so lange warten, dann fragen (die Weboberfläche wartet ebenso): Die Anlage erfährt
    /// vom Weiterblättern nichts und rechnete jeden übersprungenen Zeitraum mit, ältere sperren dabei für Status
    /// und Bedienung.
    private static let settle = Duration.milliseconds(500)
    private var asked: (period: HistoryPeriod, day: String)?

    /// Nur zeigen, was zum gewählten Zeitraum gehört — nie Werte eines anderen.
    func shown(period: HistoryPeriod, date: Date) -> HistorySummary? {
        guard let s = summary, s.view == period, s.date == HistorySummary.dateParam(date) else { return nil }
        return s
    }

    func load(_ controller: SystemController, period: HistoryPeriod, date: Date, force: Bool) async {
        run += 1
        let mine = run
        let day = HistorySummary.dateParam(date)
        // Nicht beim ersten Öffnen und nicht, wenn nur die Verbindung wiederkommt.
        let browsing = !force && asked.map { $0 != (period, day) } == true
        asked = (period, day)
        let shown = shown(period: period, date: date)
        guard controller.isOnline else {
            loading = false
            if shown == nil { message = String(localized: "Die Historie braucht eine Verbindung zur Anlage.") }
            return
        }
        // Ein laufender Zeitraum wird neu geholt, auch wenn das gewählte Datum nicht „heute“ ist (Monat aus der Jahrestabelle).
        if !force, shown?.isFinal() == true {
            // Eine abgebrochene Ladung eines anderen Zeitraums darf den Kreis nicht stehen lassen.
            loading = false
            await loadPrevious(controller, period: period, date: date, run: mine)
            return
        }
        loading = true
        defer { if mine == run { loading = false } }
        // Meldungen des vorigen Zeitraums nicht über der neuen Rechnung stehen lassen.
        if shown == nil { message = nil; proRequired = false }
        if browsing {
            try? await Task.sleep(for: Self.settle)
            guard mine == run, !Task.isCancelled else { return }
        }
        let result = await BoxData.history(controller, view: period, date: date) { mine == self.run }
        // Inzwischen anderer Zeitraum gewählt: Antwort verwerfen.
        guard mine == run, !Task.isCancelled else { return }
        switch result {
        case .ok(let s):
            summary = s
            proRequired = false
            message = s.kpis.isEmpty ? String(localized: "Für diesen Zeitraum liegen keine Werte vor.") : nil
        case .proRequired:
            summary = nil
            proRequired = true
            message = nil
        case .failed(let m):
            proRequired = false
            message = m
        case .abandoned:
            return
        }
        loading = false
        guard case .ok = result else { return }
        await loadPrevious(controller, period: period, date: date, run: mine)
    }

    /// Voriger Zeitraum, erst wenn die Hauptzahlen stehen. Scheitert das, fehlt nur der Vergleich.
    private func loadPrevious(_ controller: SystemController, period: HistoryPeriod, date: Date, run mine: Int) async {
        let before = HistoryComparison.previousDate(date, view: period)
        // Schon da: Abgeschlossene Zeiträume ändern sich nicht mehr.
        if let p = previous, p.view == period, p.date == HistorySummary.dateParam(before) { return }
        previous = nil
        guard case .ok(let p) = await BoxData.history(controller, view: period, date: before, wanted: { mine == self.run }),
              mine == run, !Task.isCancelled else { return }
        previous = p
    }
}

struct HistoryView: View {
    let controller: SystemController

    @State private var period: HistoryPeriod
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(Chrome.self) private var chrome
    @Environment(\.scenePhase) private var scenePhase
    @State private var date: Date
    @State private var loader = HistoryLoader()
    /// Zählt hoch, wenn die App zurückkommt und die gezeigten Zahlen noch wachsen.
    @State private var wake = 0
    @State private var expanded: Figure?
    @State private var showRows = false
    @State private var showPicker = false
    @State private var metric: Metric

    /// Zeitraum, Datum und Kennzahl beginnen dort, wo man zuletzt war
    /// (`Chrome`) — auch wenn Auf- oder Zuklappen die Ansicht neu aufbaut.
    init(controller: SystemController, chrome: Chrome) {
        self.controller = controller
        _period = State(initialValue: chrome.historyPeriod)
        _date = State(initialValue: chrome.historyDate ?? Date())
        _metric = State(initialValue: chrome.historyMetric)
    }

    /// „Heute“ folgt dem Kalender; ein bewusst gewählter früherer Tag (`chrome.historyDate`) bleibt stehen.
    private func followToday() {
        if chrome.historyDate == nil, !Calendar.current.isDateInToday(date) { date = Date() }
    }

    /// Wann die Ansicht von selbst lädt.
    private struct Trigger: Equatable { let key: HistoryLoader.Key; let wake: Int }

    private var key: HistoryLoader.Key { HistoryLoader.Key(period: period, day: HistorySummary.dateParam(date), online: controller.isOnline) }

    var body: some View {
        AuroraPage(spacing: 10, inlineTitle: true) { width in
            Picker("Zeitraum", selection: $period) {
                Text("Tag").tag(HistoryPeriod.day)
                Text("Woche").tag(HistoryPeriod.week)
                Text("Monat").tag(HistoryPeriod.month)
                Text("Jahr").tag(HistoryPeriod.year)
            }
            .pickerStyle(.segmented)
            .accessibilityIdentifier("historyPeriod")
            navigator
            if loader.proRequired {
                NoticeBanner(text: "Woche, Monat und Jahr gibt es mit DVhub Pro. Die Tagesansicht ist frei.", icon: "lock.fill", tint: Brand.violet)
            } else if let message = loader.message {
                NoticeBanner(text: message)
            }
            if let s = shown {
                figureCards(s, HistoryFigures(s), comparison(s), width: width)
                chartCard(s)
                if s.view != .day {
                    if let tariff = s.tariff { TariffCard(report: tariff) }
                    rowsTable(s)
                }
            } else if loader.loading {
                VStack(spacing: 12) {
                    ProgressView()
                    ComputingHint(year: period == .year)
                        .id("\(period.rawValue) \(HistorySummary.dateParam(date))")
                }
                .frame(maxWidth: .infinity, minHeight: 240)
            }
        }
        .navigationTitle("Historie")
        .screenActions(.history, [
            ScreenAction(id: "today", title: String(localized: "Heute"), icon: "calendar.badge.clock", disabled: Calendar.current.isDateInToday(date)) { date = Date() },
        ])
        .refreshable { await load(force: true) }
        .task(id: Trigger(key: key, wake: wake)) { await load(force: false) }
        .onChange(of: period) { _, p in chrome.historyPeriod = p }
        .onChange(of: date) { _, d in chrome.historyDate = Calendar.current.isDateInToday(d) ? nil : d }
        .onChange(of: metric) { _, m in chrome.historyMetric = m }
        // Stand die Historie auf „heute“ und der Tag hat gewechselt: wieder heute zeigen — beim
        // Zurückkommen in die App, beim Öffnen des Reiters und um Mitternacht bei offener App.
        .onChange(of: scenePhase) { _, phase in
            guard phase == .active else { return }
            followToday()
            if !loader.loading, shown?.isFinal() == false { wake += 1 }
        }
        .onAppear { followToday() }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.significantTimeChangeNotification)) { _ in followToday() }
        #if DEBUG
        // Nur für Bildschirmfotos: -DVHUB_HISTORY week|month|year
        //                             -DVHUB_EXPAND net|gross|… (Karte aufgeklappt)
        .onAppear {
            if let p = UserDefaults.standard.string(forKey: "DVHUB_HISTORY").flatMap(HistoryPeriod.init(rawValue:)) { period = p }
            if let f = UserDefaults.standard.string(forKey: "DVHUB_EXPAND").flatMap(Figure.init(rawValue:)) { expanded = f }
        }
        #endif
        .sheet(isPresented: $showPicker) {
            NavigationStack {
                DatePicker(String(localized: "Datum"), selection: $date, in: ...Date(), displayedComponents: .date)
                    .datePickerStyle(.graphical)
                    .environment(\.locale, Format.locale)
                    .padding()
                    .navigationTitle("Datum wählen")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Fertig") { showPicker = false } } }
            }
            .presentationDetents([.medium, .large])
        }
    }

    /// Nur zeigen, was zum gewählten Zeitraum gehört — nie Werte eines anderen.
    private var shown: HistorySummary? { loader.shown(period: period, date: date) }

    // MARK: Zeitraum

    private var navigator: some View {
        HStack(spacing: 10) {
            Button { date = HistorySummary.shift(date, view: period, by: -1) } label: {
                Image(systemName: "chevron.left").font(.headline).frame(width: 44, height: 44)
            }
            .accessibilityLabel("Zurück")
            Button { showPicker = true } label: {
                VStack(spacing: 1) {
                    Text(rangeTitle).font(.headline).foregroundStyle(Brand.text)
                    if let sub = rangeSubtitle { Text(sub).font(.caption2).foregroundStyle(Brand.dim) }
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 6)
            }
            .accessibilityHint("Datum wählen")
            Button { date = min(Date(), HistorySummary.shift(date, view: period, by: 1)) } label: {
                Image(systemName: "chevron.right").font(.headline).frame(width: 44, height: 44)
            }
            .disabled(isCurrent)
            .accessibilityLabel("Weiter")
        }
        .tint(Brand.cyan)
        .padding(.horizontal, 4)
        .background(CardBackground(radius: 16))
        // Ohne Zahlen steht schon der große Kreis da.
        .overlay(alignment: .bottom) { if loader.loading, shown != nil { ProgressView().controlSize(.mini).padding(.bottom, 2) } }
    }

    private var isCurrent: Bool {
        let cal = Calendar.current
        let unit: Calendar.Component = switch period {
        case .day: .day
        case .week: .weekOfYear
        case .month: .month
        case .year: .year
        }
        return cal.isDate(date, equalTo: Date(), toGranularity: unit) || date > Date()
    }

    /// Heute oder gestern (dann steht das Wort als Titel, das Datum darunter).
    private var isRecentDay: Bool { Calendar.current.isDateInToday(date) || Calendar.current.isDateInYesterday(date) }

    private var rangeTitle: String {
        switch period {
        case .day: return isRecentDay
            ? Format.day(date) : date.formatted(.dateTime.weekday(.wide).day().month(.wide).locale(Format.locale))
        case .week:
            let cal = Calendar.current
            let w = cal.component(.weekOfYear, from: date)
            return String(localized: "KW \(String(w)) · \(String(cal.component(.yearForWeekOfYear, from: date)))", comment: "Kalenderwoche und Jahr")
        case .month: return date.formatted(.dateTime.month(.wide).year().locale(Format.locale))
        case .year: return date.formatted(.dateTime.year().locale(Format.locale))
        }
    }

    private var rangeSubtitle: String? {
        switch period {
        case .day:
            return isRecentDay ? date.formatted(.dateTime.weekday(.wide).day().month(.wide).locale(Format.locale)) : nil
        case .week:
            var cal = Calendar.current
            cal.firstWeekday = 2
            guard let iv = cal.dateInterval(of: .weekOfYear, for: date) else { return nil }
            let f = Date.FormatStyle.dateTime.day().month(.abbreviated).locale(Format.locale)
            return "\(iv.start.formatted(f)) – \(iv.end.addingTimeInterval(-1).formatted(f))"
        default: return nil
        }
    }

    // MARK: Laden

    private func load(force: Bool) async {
        await loader.load(controller, period: period, date: date, force: force)
    }

    /// Gehört die Antwort nicht zum direkt vorigen Zeitraum, gibt `make` nil zurück.
    private func comparison(_ s: HistorySummary) -> HistoryComparison? {
        loader.previous.flatMap { HistoryComparison.make(current: s, previous: $0, now: Date()) }
    }

    // MARK: Zahlenkarten

    /// Karten, die sich aufklappen lassen.
    enum Figure: String { case net, gross, revenue, imports, avoided, generation, energy, autarky, loss, cycles, hours, curtailed, marketing }

    /// Ein Posten im aufgeklappten Teil.
    struct Item: Identifiable {
        let name: String
        let value: String
        var hint: String? = nil
        var id: String { name }
    }

    private struct Card: Identifiable {
        let id: Figure
        let title: String
        let tint: Color
        let value: String
        var valueColor: Color = Brand.text
        /// Zweite Größe derselben Karte, z. B. die Energie zum Betrag.
        var note: String? = nil
        var change: FigureChange? = nil
        let items: [Item]
    }

    @ViewBuilder
    private func figureCards(_ s: HistorySummary, _ f: HistoryFigures, _ c: HistoryComparison?, width: CGFloat) -> some View {
        let columns = typeSize.isAccessibilitySize ? 1 : (Layout.isWide(width) ? 3 : 2)
        comparisonNote(s, c)
        grid(moneyCards(f, c), columns: columns)
        energyCard(f, c)
        grid(plantCards(f, c), columns: columns == 3 ? 4 : columns)
        if f.hasCurtailment { grid([curtailedCard(f, c)], columns: 1) }
        if f.hasDirectMarketing { grid([marketingCard(f, c)], columns: 1) }
        if let ct = f.fixedFeedInCt { grid([fixedFeedInCard(f, c, ct: ct)], columns: 1) }
    }

    /// Womit verglichen wird — einmal für alle Karten.
    @ViewBuilder
    private func comparisonNote(_ s: HistorySummary, _ c: HistoryComparison?) -> some View {
        if let c {
            Label(scopeText(c.scope, s.view), systemImage: "arrow.up.arrow.down")
                .font(.caption).foregroundStyle(Brand.text2)
                .accessibilityIdentifier("historyComparison")
        }
    }

    private func scopeText(_ scope: HistoryComparison.Scope, _ view: HistoryPeriod) -> String {
        switch (scope, view) {
        case (.whole, .day): return String(localized: "Vergleich mit dem Vortag")
        case (.whole, .week): return String(localized: "Vergleich mit der Vorwoche")
        case (.whole, .month): return String(localized: "Vergleich mit dem Vormonat")
        case (.whole, .year): return String(localized: "Vergleich mit dem Vorjahr")
        case (.untilMinute(let m), _):
            let t = Calendar.current.date(bySettingHour: min(23, m / 60), minute: m / 60 > 23 ? 59 : m % 60, second: 0, of: Date()) ?? Date()
            return String(localized: "Vergleich mit gestern, beide bis \(Format.time(t))")
        case (.first(let n), .week): return n == 1 ? String(localized: "Vergleich mit der Vorwoche, beide nur Montag")
            : String(localized: "Vergleich mit der Vorwoche, beide Montag bis \(Self.weekday(n))")
        case (.first(let n), .year): return n == 1 ? String(localized: "Vergleich mit dem Vorjahr, beide nur Januar")
            : String(localized: "Vergleich mit dem Vorjahr, beide Januar bis \(Self.month(n))")
        case (.first(let n), _): return String(localized: "Vergleich mit dem Vormonat, beide 1. bis \(n).")
        }
    }

    /// n-ter Tag der Woche ab Montag bzw. n-ter Monat in der Gerätesprache.
    private static func weekday(_ n: Int) -> String {
        let f = DateFormatter(); f.locale = Format.locale
        return f.standaloneWeekdaySymbols[n % 7]
    }
    private static func month(_ n: Int) -> String {
        let f = DateFormatter(); f.locale = Format.locale
        return f.standaloneMonthSymbols[max(0, min(11, n - 1))]
    }

    /// Kosten stehen wie im Web mit Minus.
    private static func negative(_ v: Double?) -> Double? { v.map { -$0 } }

    private func card(_ id: Figure, _ title: String, _ tint: Color, _ value: String, valueColor: Color = Brand.text, note: String? = nil,
                      change: FigureChange?, items: [Item]) -> Card {
        Card(id: id, title: title, tint: tint, value: value, valueColor: valueColor, note: note, change: change, items: items)
    }

    private func moneyCards(_ f: HistoryFigures, _ c: HistoryComparison?) -> [Card] {
        func sign(_ v: Double?) -> Color { v.map { $0 >= 0 ? Brand.money : Brand.red } ?? Brand.text }
        let split = f.importSplit
        return [
            card(.net, String(localized: "Netto"), sign(f.netEur), Format.signedEuro(f.netEur), valueColor: sign(f.netEur), change: c?.change(\.netEur, format: Format.euro), items: [
                Item(name: String(localized: "Einnahmen"), value: Format.signedEuro(f.revenueEur)),
                Item(name: String(localized: "Netzbezug"), value: Format.signedEuro(Self.negative(f.importCostEur))),
            ]),
            card(.gross, String(localized: "Gesamtbilanz"), sign(f.grossReturnEur), Format.signedEuro(f.grossReturnEur), valueColor: sign(f.grossReturnEur), change: c?.change(\.grossReturnEur, format: Format.euro), items: [
                Item(name: String(localized: "Netto"), value: Format.signedEuro(f.netEur)),
                Item(name: String(localized: "Vermiedene Kosten"), value: Format.signedEuro(f.avoidedEur)),
                Item(name: String(localized: "Gestehungskosten"), value: Format.signedEuro(Self.negative(f.generationCostEur))),
            ]),
            card(.revenue, String(localized: "Einnahmen"), Brand.money, Format.euro(f.revenueEur), note: Format.energy(f.exportKwh), change: c?.change(\.revenueEur, format: Format.euro), items: [
                Item(name: String(localized: "Solar"), value: Format.euro(f.exportPvRevenueEur), hint: Format.energy(f.exportFromPvKwh)),
                Item(name: String(localized: "Akku"), value: Format.euro(f.exportBatteryRevenueEur), hint: Format.energy(f.exportFromBatteryKwh)),
            ]),
            card(.imports, String(localized: "Netzbezug"), Brand.red, Format.signedEuro(Self.negative(f.importCostEur)), note: Format.energy(f.importKwh),
                 change: c?.change(\.importCostEur, format: Format.euro), items: [
                Item(name: String(localized: "Fürs Haus"), value: Format.energy(split?.homeKwh)),
                Item(name: String(localized: "In den Akku"), value: Format.energy(split?.batteryKwh)),
                Item(name: String(localized: "Übriger Bezug"), value: Format.energy(split?.restKwh)),
            ]),
            card(.avoided, String(localized: "Vermiedene Kosten"), Brand.cyan, Format.signedEuro(f.avoidedEur), change: c?.change(\.avoidedEur, format: Format.euro), items: [
                Item(name: String(localized: "Solar"), value: Format.euro(f.avoidedPvEur), hint: Format.energy(f.loadFromPvKwh)),
                Item(name: String(localized: "Akku"), value: Format.euro(f.avoidedBatteryEur), hint: Format.energy(f.loadFromBatteryKwh)),
            ]),
            card(.generation, String(localized: "Gestehungskosten"), Brand.orange, Format.signedEuro(Self.negative(f.generationCostEur)),
                 change: c?.change(\.generationCostEur, format: Format.euro), items: [
                Item(name: String(localized: "Solar"), value: Format.signedEuro(Self.negative(f.pvCostEur))),
                Item(name: String(localized: "Akku"), value: Format.signedEuro(Self.negative(f.batteryCostEur))),
            ]),
        ]
    }

    private func plantCards(_ f: HistoryFigures, _ c: HistoryComparison?) -> [Card] {
        [
            card(.autarky, String(localized: "Autarkie"), Brand.green, Format.percent(f.autarkyPct), change: c?.change(\.autarkyPct, format: { String(localized: "\(Format.number($0, digits: 0)) Punkte", comment: "Unterschied zweier Prozentwerte in Prozentpunkten") }), items: [
                Item(name: String(localized: "Verbrauch"), value: Format.energy(f.loadKwh)),
                Item(name: String(localized: "davon aus dem Netz"), value: Format.energy(f.loadFromGridKwh)),
            ]),
            card(.loss, String(localized: "Akku-Verlust"), Brand.battery, Format.energy(f.batteryLossKwh), change: c?.change(\.batteryLossKwh, format: Format.energy), items: [
                Item(name: String(localized: "Geladen"), value: Format.energy(f.batteryChargeKwh)),
                Item(name: String(localized: "Entladen"), value: Format.energy(f.batteryDischargeKwh)),
                Item(name: String(localized: "Mehr im Akku als zu Beginn"), value: Format.energy(f.batteryStoredDeltaKwh),
                     hint: f.batteryStoredDeltaKwh == nil && f.batteryLossKwh != nil ? String(localized: "unbekannt, im Verlust noch enthalten") : nil),
                Item(name: String(localized: "Wirkungsgrad"), value: Format.percent(f.batteryEfficiencyPct)),
            ]),
            card(.cycles, String(localized: "Zyklen"), Brand.battery, Format.number(f.cycles, digits: 2), change: c?.change(\.cycles, format: { Format.number($0, digits: 2) }), items: [
                Item(name: String(localized: "Entladen"), value: Format.energy(f.batteryDischargeKwh)),
            ]),
            card(.hours, String(localized: "Volllaststunden"), Brand.pv, f.fullLoadHours == nil ? Format.none : Format.number(f.fullLoadHours) + " h", change: c?.change(\.fullLoadHours, format: { Format.number($0) + " h" }), items: [
                Item(name: String(localized: "Erzeugt"), value: Format.energy(f.pvKwh)),
            ]),
        ]
    }

    private func curtailedCard(_ f: HistoryFigures, _ c: HistoryComparison?) -> Card {
        var items = [
            Item(name: String(localized: "Negative Preise"), value: Format.hours(f.negativeSlots.map { $0 / 4 })),
            Item(name: f.fixedFeedInCt == nil ? String(localized: "Entgangener Börsenwert") : String(localized: "Entgangene Vergütung"), value: Format.euro(f.curtailedValueEur),
                 hint: f.fixedFeedInCt == nil ? String(localized: "zum mittleren Börsenpreis") : String(localized: "zum mittleren Einspeisesatz")),
        ]
        if let v = f.curtailedPerHourKwh { items.append(Item(name: String(localized: "Je Stunde"), value: Format.energy(v))) }
        if let v = f.fullLoadQuarterHours { items.append(Item(name: String(localized: "Volllast-Viertelstunden"), value: Format.number(v, digits: 0))) }
        if let v = f.extensionMonths { items.append(Item(name: String(localized: "Förderung verlängert um"), value: String(localized: "\(Format.number(v)) Monate"))) }
        return card(.curtailed, String(localized: "Abgeregelt"), Brand.orange, Format.energy(f.curtailedKwh), change: c?.change(\.curtailedKwh, format: Format.energy), items: items)
    }

    /// Statt der Karte „Direktvermarktung“, wenn im ganzen Zeitraum die feste Einspeisevergütung galt.
    private func fixedFeedInCard(_ f: HistoryFigures, _ c: HistoryComparison?, ct: Double) -> Card {
        card(.marketing, String(localized: "Einspeisevergütung"), Brand.violet, Format.euro(f.revenueEur), note: Format.ctPerKwh(ct),
             change: c?.change(\.revenueEur, format: Format.euro), items: [
            Item(name: String(localized: "Einspeisevergütung Solar"), value: Format.euro(f.exportPvRevenueEur)),
            Item(name: String(localized: "Einspeisevergütung Akku"), value: Format.euro(f.exportBatteryRevenueEur)),
        ])
    }

    private func marketingCard(_ f: HistoryFigures, _ c: HistoryComparison?) -> Card {
        var items = [
            Item(name: String(localized: "Börsenerlös Solar"), value: Format.euro(f.exportPvRevenueEur)),
            Item(name: String(localized: "Börsenerlös Akku"), value: Format.euro(f.exportBatteryRevenueEur)),
            Item(name: String(localized: "Marktprämie"), value: Format.euro(f.marketPremiumEur), hint: f.marketPremiumCt.map(Format.ctPerKwh)),
        ]
        if let v = f.marketValueCt { items.append(Item(name: String(localized: "Marktwert"), value: Format.ctPerKwh(v))) }
        if let v = f.applicableValueCt { items.append(Item(name: String(localized: "Anzulegender Wert"), value: Format.ctPerKwh(v))) }
        if let v = f.fixedSurplusEur { items.append(Item(name: String(localized: "Feste Vergütung, Überschuss"), value: Format.euro(v))) }
        if let v = f.fixedFullEur { items.append(Item(name: String(localized: "Feste Vergütung, Volleinspeisung"), value: Format.euro(v))) }
        if let v = f.dvCostEur, abs(v) > 0.004 { items.append(Item(name: String(localized: "Kosten der Direktvermarktung"), value: Format.signedEuro(-v))) }
        if let v = f.dvAdvantageEur ?? f.dvExcessEur { items.append(Item(name: String(localized: "Vorteil gegenüber fester Vergütung"), value: Format.signedEuro(v))) }
        return card(.marketing, String(localized: "Direktvermarktung"), Brand.violet, Format.euro(f.dvRevenueEur), note: f.dvRevenueCt.map(Format.ctPerKwh),
                    change: c?.change(\.dvRevenueEur, format: Format.euro), items: items)
    }

    /// Karten in Zeilen; die Posten der aufgeklappten stehen in voller Breite unter ihrer Zeile.
    private func grid(_ cards: [Card], columns: Int) -> some View {
        let rows = stride(from: 0, to: cards.count, by: columns).map { Array(cards[$0..<min($0 + columns, cards.count)]) }
        return VStack(spacing: 8) {
            ForEach(rows, id: \.first?.id) { row in
                HStack(alignment: .top, spacing: 8) {
                    ForEach(row) { c in figureButton(c) }
                    // Letzte Zeile nicht voll: gleiche Breite behalten.
                    ForEach(0..<(columns - row.count), id: \.self) { _ in Color.clear.frame(maxWidth: .infinity, maxHeight: 1) }
                }
                .fixedSize(horizontal: false, vertical: true)
                if let open = row.first(where: { $0.id == expanded }) { itemsCard(open.items, title: open.title, tint: open.tint, id: open.id) }
            }
        }
    }

    private func toggle(_ id: Figure) { withAnimation(.snappy) { expanded = expanded == id ? nil : id } }

    private func figureButton(_ c: Card) -> some View {
        Button { toggle(c.id) } label: {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 4) {
                    Text(c.title).font(.caption).foregroundStyle(Brand.text2).lineLimit(typeSize.isAccessibilitySize ? 2 : 1).minimumScaleFactor(0.8)
                    Spacer(minLength: 2)
                    Image(systemName: "chevron.down").font(.caption2.weight(.bold)).foregroundStyle(Brand.dim)
                        .rotationEffect(.degrees(expanded == c.id ? 180 : 0)).accessibilityHidden(true)
                }
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    MetricValue(value: c.value, style: .title3, color: c.valueColor, id: c.id == .net ? "historyNet" : "history.value.\(c.id.rawValue)").layoutPriority(1)
                    Spacer(minLength: 0)
                    if let n = c.note {
                        // Passt der Zusatz nicht ganz hin, fällt er weg statt abgeschnitten zu werden: Die Mengen stehen auch in der Energiebilanz.
                        ViewThatFits(in: .horizontal) {
                            Text(n).font(.caption).monospacedDigit().foregroundStyle(Brand.text2).lineLimit(1).fixedSize()
                            Text(n).font(.caption2).monospacedDigit().foregroundStyle(Brand.text2).lineLimit(1).fixedSize()
                            Color.clear.frame(width: 0, height: 0)
                        }
                    }
                }
                Group { if let d = c.change { ChangeLabel(change: d) } else { Text(verbatim: " ").accessibilityHidden(true) } }
                // Ohne Vergleich bleibt die Zeile leer stehen: Die Karten sind gleich hoch, nichts springt, wenn er nachkommt.
                .font(.caption).monospacedDigit().foregroundStyle(Brand.text2).lineLimit(1).minimumScaleFactor(0.7)
                .frame(minHeight: 14)
            }
            .padding(10)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .background(CardBackground(tint: c.tint, radius: 16))
        }
        .buttonStyle(CardButtonStyle())
        .accessibilityElement(children: .combine)
        .accessibilityValue(expanded == c.id ? Text("aufgeklappt") : Text("zugeklappt"))
        .accessibilityHint("Zeigt die Einzelposten")
        .accessibilityIdentifier("history.card.\(c.id.rawValue)")
    }

    private func itemsCard(_ items: [Item], title: String, tint: Color, id: Figure) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(title).font(.caption).foregroundStyle(Brand.text2).accessibilityAddTraits(.isHeader)
            RowStack { ForEach(items) { ValueRow(label: $0.name, value: $0.value, hint: $0.hint) } }
        }
        .padding(.horizontal, 12)
        .padding(.top, 10)
        .padding(.bottom, 4)
        .background(CardBackground(tint: tint, radius: 16))
        .transition(.opacity)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("history.items.\(id.rawValue)")
    }

    // MARK: Energiebilanz

    private func energyCard(_ f: HistoryFigures, _ c: HistoryComparison?) -> some View {
        func change(_ k: KeyPath<HistoryFigures, Double?>) -> FigureChange? { c?.change(k, format: Format.energy) }
        let cells: [(String, Color, Double?, FigureChange?)] = [
            (String(localized: "Erzeugt"), Brand.pv, f.pvKwh, change(\.pvKwh)),
            (String(localized: "Verbraucht"), Brand.home, f.loadKwh, change(\.loadKwh)),
            (String(localized: "Bezug"), Brand.red, f.importKwh, change(\.importKwh)),
            (String(localized: "Eingespeist"), Brand.grid, f.exportKwh, change(\.exportKwh)),
        ]
        let columns = Array(repeating: GridItem(.flexible(), spacing: 6, alignment: .leading), count: typeSize.isAccessibilitySize ? 1 : (typeSize > .xLarge ? 2 : 4))
        return VStack(spacing: 8) {
            Button { toggle(.energy) } label: {
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("Energiebilanz").font(.caption).foregroundStyle(Brand.text2)
                        Spacer()
                        Image(systemName: "chevron.down").font(.caption2.weight(.bold)).foregroundStyle(Brand.dim)
                            .rotationEffect(.degrees(expanded == .energy ? 180 : 0)).accessibilityHidden(true)
                    }
                    LazyVGrid(columns: columns, alignment: .leading, spacing: 6) {
                        ForEach(cells, id: \.0) { name, tint, value, change in
                            VStack(alignment: .leading, spacing: 1) {
                                HStack(spacing: 4) {
                                    Circle().fill(tint).frame(width: 7, height: 7)
                                    Text(name).font(.caption)
                                }
                                Text(Format.energy(value)).font(.system(.subheadline, design: .rounded).weight(.semibold)).monospacedDigit().foregroundStyle(Brand.text)
                                // Vier Spalten: nur Pfeil und Menge, das Wort „mehr“ passt nicht daneben.
                                Group { if let change { ChangeLabel(change: change, short: true) } else { Text(verbatim: " ").accessibilityHidden(true) } }.font(.caption).monospacedDigit()
                            }
                            .foregroundStyle(Brand.text2).lineLimit(1).minimumScaleFactor(0.7)
                        }
                    }
                    originBar(f)
                }
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(CardBackground(tint: Brand.home, radius: 16))
            }
            .buttonStyle(CardButtonStyle())
            .accessibilityElement(children: .combine)
            .accessibilityValue(expanded == .energy ? Text("aufgeklappt") : Text("zugeklappt"))
            .accessibilityHint("Zeigt die Einzelposten")
            .accessibilityIdentifier("history.card.energy")
            if expanded == .energy {
                itemsCard([
                    Item(name: String(localized: "Verbrauch aus Solar"), value: Format.energy(f.loadFromPvKwh)),
                    Item(name: String(localized: "Verbrauch aus dem Akku"), value: Format.energy(f.loadFromBatteryKwh)),
                    Item(name: String(localized: "Verbrauch aus dem Netz"), value: Format.energy(f.loadFromGridKwh)),
                    Item(name: String(localized: "Eingespeist aus Solar"), value: Format.energy(f.exportFromPvKwh)),
                    Item(name: String(localized: "Eingespeist aus dem Akku"), value: Format.energy(f.exportFromBatteryKwh)),
                    Item(name: String(localized: "Gesamtverlust"), value: Format.energy(f.totalLossKwh)),
                ], title: String(localized: "Energiebilanz"), tint: Brand.home, id: .energy)
            }
        }
    }

    /// Woher der Verbrauch kam, als Balken mit Prozenten, die zusammen 100 ergeben. Fehlt ein Anteil, fehlt der ganze Balken.
    @ViewBuilder
    private func originBar(_ f: HistoryFigures) -> some View {
        if let pv = f.loadFromPvKwh, let battery = f.loadFromBatteryKwh, let grid = f.loadFromGridKwh, let shares = Shares.percent([pv, battery, grid]) {
            let names = [String(localized: "Solar"), String(localized: "Akku"), String(localized: "Netz")]
            VStack(alignment: .leading, spacing: 4) {
                // Netz in der Farbe von „Bezug“, nicht im Blau von „Eingespeist“.
                SegmentBar(parts: zip(shares, [Brand.pv, Brand.battery, Brand.red]).map { ($0, $1) })
                Text("Verbrauch aus \(zip(names, shares).map { "\($0) \(Format.percent(Double($1)))" }.joined(separator: " · "))")
                    .font(.caption).monospacedDigit().foregroundStyle(Brand.text2).multilineTextAlignment(.leading)
            }
        }
    }

    // MARK: Das eine Diagramm

    @ViewBuilder
    private func chartCard(_ s: HistorySummary) -> some View {
        if s.view == .day {
            SlotChartCard(title: String(localized: "Leistung"), unit: "kW", tint: Brand.pv, lines: dayLines(s), day: date, domain: s.dayDomain, height: 130)
        } else {
            periodChart(s)
        }
    }

    /// Viertelstunden-Energie (kWh) als mittlere Leistung (kW).
    private func dayLines(_ s: HistorySummary) -> [SlotChartCard.Line] {
        func line(_ name: String, _ key: String, _ c: Color, area: Bool = false) -> SlotChartCard.Line {
            .init(name: name, color: c, points: s.rows.compactMap { r in
                guard let d = r.date, let v = r.values[key] else { return nil }
                return (d, v * 4)
            }, area: area)
        }
        return [line("PV", "pvKwh", Brand.pv, area: true), line(String(localized: "Haus"), "loadKwh", Brand.home),
                line(String(localized: "Bezug"), "importKwh", Brand.red), line(String(localized: "Einspeisung"), "exportKwh", Brand.cyan)]
            .filter { !$0.points.isEmpty }
    }

    // MARK: Woche / Monat / Jahr

    enum Metric: String, CaseIterable, Identifiable {
        case pv, load, imp, exp, net
        var id: String { rawValue }
        var title: String {
            switch self {
            case .pv: return "PV"
            case .load: return String(localized: "Verbrauch")
            case .imp: return String(localized: "Bezug")
            case .exp: return String(localized: "Einspeisung")
            case .net: return String(localized: "Netto €")
            }
        }
        var key: String {
            switch self {
            case .pv: return "pvKwh"
            case .load: return "loadKwh"
            case .imp: return "importKwh"
            case .exp: return "exportKwh"
            case .net: return "netEur"
            }
        }
        /// „Netto“ wie auf der Karte: Einnahmen minus Netzbezug, ohne Gestehungskosten.
        func value(_ r: HistoryRow) -> Double? { self == .net ? HistoryFigures(values: r.values).netEur : r.values[key] }
        var color: Color {
            switch self {
            case .pv: return Brand.pv
            case .load: return Brand.home
            case .imp: return Brand.red
            case .exp: return Brand.cyan
            case .net: return Brand.money
            }
        }
        var isMoney: Bool { self == .net }
    }

    private func periodChart(_ s: HistorySummary) -> some View {
        GlassCard {
            VStack(alignment: .leading, spacing: 10) {
                Eyebrow(text: s.view == .year ? String(localized: "Je Monat") : String(localized: "Je Tag"), icon: "chart.bar.fill", tint: metric.color)
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(Metric.allCases) { m in
                            Button { withAnimation(.snappy) { metric = m } } label: {
                                Pill(text: m.title, tint: m.color, filled: metric == m)
                            }
                            .buttonStyle(.plain)
                            .accessibilityAddTraits(metric == m ? .isSelected : [])
                        }
                    }
                }
                PeriodBarChart(rows: s.rows, metric: metric, view: s.view)
                    .frame(height: 150)
            }
        }
    }

    private func rowsTable(_ s: HistorySummary) -> some View {
        GlassCard {
            VStack(alignment: .leading, spacing: 0) {
                Button { withAnimation(.snappy) { showRows.toggle() } } label: {
                    HStack {
                        Text(s.view == .year ? String(localized: "Monate einzeln") : String(localized: "Tage einzeln")).font(.subheadline).foregroundStyle(Brand.text)
                        Spacer()
                        Image(systemName: "chevron.down").font(.caption2.weight(.bold)).foregroundStyle(Brand.dim)
                            .rotationEffect(.degrees(showRows ? 180 : 0)).accessibilityHidden(true)
                    }
                    .frame(minHeight: 28)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityValue(showRows ? Text("aufgeklappt") : Text("zugeklappt"))
                .accessibilityIdentifier("historyRows")
                if showRows {
                Grid(alignment: .trailing, horizontalSpacing: 10, verticalSpacing: 0) {
                    GridRow {
                        Text("").gridColumnAlignment(.leading)
                        Text("PV"); Text("Verbr."); Text("Netto")
                        Text("")
                    }
                    .font(.caption2.monospaced().weight(.semibold)).foregroundStyle(Brand.dim).padding(.vertical, 6)
                    ForEach(s.rows.reversed()) { r in
                        Divider().overlay(Brand.hairline).gridCellUnsizedAxes(.horizontal)
                        GridRow {
                            Text(rowLabel(r, s.view)).font(.subheadline).foregroundStyle(Brand.text).gridColumnAlignment(.leading)
                            Text(Format.number(r.values["pvKwh"], digits: r.value("pvKwh") >= 100 ? 0 : 1))
                            Text(Format.number(r.values["loadKwh"], digits: r.value("loadKwh") >= 100 ? 0 : 1))
                            let net = Metric.net.value(r)
                            Text(Format.signedEuro(net)).foregroundStyle((net ?? 0) >= 0 ? Brand.money : Brand.red)
                            Image(systemName: "chevron.right").font(.caption2.weight(.bold)).foregroundStyle(Brand.dim)
                        }
                        .font(.subheadline.monospacedDigit())
                        .foregroundStyle(Brand.text2)
                        .padding(.vertical, 9)
                        .contentShape(Rectangle())
                        .onTapGesture { drill(r, s.view) }
                        .accessibilityElement(children: .combine)
                        .accessibilityAddTraits(.isButton)
                        .accessibilityHint("Öffnet diesen Zeitraum")
                    }
                }
                Text("PV und Verbrauch in kWh").font(.caption2).foregroundStyle(Brand.text2).padding(.top, 6)
                }
            }
        }
    }

    private func rowLabel(_ r: HistoryRow, _ view: HistoryPeriod) -> String {
        guard let d = r.date else { return r.label }
        if view == .year { return d.formatted(.dateTime.month(.wide).locale(Format.locale)) }
        return d.formatted(.dateTime.weekday(.abbreviated).day().month(.twoDigits).locale(Format.locale))
    }

    /// Zeile antippen: Woche/Monat → Tag, Jahr → Monat.
    private func drill(_ r: HistoryRow, _ view: HistoryPeriod) {
        guard let d = r.date, d <= Date() else { return }
        date = d
        period = view == .year ? .month : .day
    }
}

// MARK: - Bausteine

/// Linien über einen Tag (Zeitstempel aus der Historie), mit Ablesen.
/// Unterschied zum vorigen Zeitraum: Pfeil und Menge, dazu Daumen hoch oder runter in Grün oder Rot, wenn sich sagen
/// lässt, ob das gut ist (`FigureChange` im Paket). Der Text bleibt neutral, damit er immer genug Kontrast hat.
struct ChangeLabel: View {
    let change: FigureChange
    /// Nur Pfeil und Menge, ohne „mehr“ oder „weniger“.
    var short = false

    private var tint: Color {
        switch change.verdict {
        case .better: return Brand.green
        case .worse: return Brand.red
        case .none: return Brand.text2
        }
    }

    var body: some View {
        HStack(spacing: 3) {
            switch change.direction {
            case .up: Image(systemName: "arrow.up").fontWeight(.bold).foregroundStyle(tint)
            case .down: Image(systemName: "arrow.down").fontWeight(.bold).foregroundStyle(tint)
            case .same: Image(systemName: "equal").foregroundStyle(tint)
            }
            Text(short ? change.amount : change.text).foregroundStyle(Brand.text2)
            if change.verdict != .none {
                Image(systemName: change.verdict == .better ? "hand.thumbsup.fill" : "hand.thumbsdown.fill").imageScale(.small).foregroundStyle(tint)
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(change.spoken)
    }
}

struct SlotChartCard: View {
    struct Line: Identifiable {
        let name: String
        let color: Color
        let points: [(Date, Double)]
        var area = false
        var id: String { name }
    }

    let title: String
    let unit: String
    let tint: Color
    var range: ClosedRange<Double>? = nil
    let lines: [Line]
    let day: Date
    var step = false
    /// Zeitachse des Tages aus der Antwort der Box (`HistorySummary.dayDomain`); nil: Kalendertag des Telefons.
    var domain: ClosedRange<Date>? = nil
    var height: CGFloat = 180
    @State private var selection: Date?

    var body: some View {
        GlassCard {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .firstTextBaseline) {
                    Eyebrow(text: title, icon: "chart.xyaxis.line", tint: tint)
                    Spacer()
                    Text(selection.map(readout) ?? unit).font(.caption.monospacedDigit()).foregroundStyle(selection == nil ? Brand.dim : Brand.text)
                        .lineLimit(1).minimumScaleFactor(0.6)
                }
                if lines.allSatisfy({ $0.points.isEmpty }) {
                    Text("Keine Werte für diesen Tag.").font(.footnote).foregroundStyle(Brand.dim).frame(maxWidth: .infinity, minHeight: height * 0.66)
                } else {
                    chart.frame(height: height)
                    if lines.count > 1 {
                        HStack(spacing: 10) {
                            ForEach(lines) { l in
                                HStack(spacing: 4) { Circle().fill(l.color).frame(width: 7, height: 7); Text(l.name) }
                            }
                        }
                        .font(.caption2).foregroundStyle(Brand.text2)
                    }
                }
            }
        }
    }

    private func readout(_ d: Date) -> String {
        let vals = lines.compactMap { l -> String? in
            guard let p = l.points.min(by: { abs($0.0.timeIntervalSince(d)) < abs($1.0.timeIntervalSince(d)) }) else { return nil }
            return (lines.count > 1 ? l.name + " " : "") + Format.number(p.1, digits: unit == "%" ? 0 : 1)
        }
        return ([Format.time(d)] + vals).joined(separator: " · ")
    }

    private var chart: some View {
        let start = Calendar.current.startOfDay(for: day)
        return Chart {
            ForEach(lines) { l in
                ForEach(Array(l.points.enumerated()), id: \.offset) { _, p in
                    if l.area {
                        AreaMark(x: .value("Zeit", p.0), y: .value(unit, p.1), series: .value("Reihe", l.name + "-Fläche"))
                            .interpolationMethod(step ? .stepEnd : .monotone)
                            .foregroundStyle(LinearGradient(colors: [l.color.opacity(0.3), l.color.opacity(0.02)], startPoint: .top, endPoint: .bottom))
                    }
                    LineMark(x: .value("Zeit", p.0), y: .value(unit, p.1), series: .value("Reihe", l.name))
                        .interpolationMethod(step ? .stepEnd : .monotone)
                        .foregroundStyle(l.color)
                        .lineStyle(StrokeStyle(lineWidth: 2))
                }
            }
            if let selection {
                RuleMark(x: .value("Auswahl", selection)).foregroundStyle(Brand.text.opacity(0.5)).lineStyle(StrokeStyle(lineWidth: 1, dash: [3, 3]))
            }
        }
        .chartXSelection(value: $selection)
        // 23/25-Stunden-Tage: Ende ist der nächste Kalendertag, nicht start + 86 400 s.
        .chartXScale(domain: domain ?? start...(Calendar.current.date(byAdding: .day, value: 1, to: start) ?? start.addingTimeInterval(86400)))
        .modifier(YDomain(range: range))
        .chartXAxis { DayHourAxis() }
        .chartYAxis { PlainYAxis() }
        .accessibilityLabel(title)
        .accessibilityChartDescriptor(TimeSeriesDescriptor(
            title: title, yTitle: unit,
            series: lines.map { .init(name: $0.name, points: $0.points) },
            format: { "\(Format.number($0, digits: unit == "%" ? 0 : 1)) \(unit)" }))
    }

    private struct YDomain: ViewModifier {
        let range: ClosedRange<Double>?
        func body(content: Content) -> some View {
            if let range { content.chartYScale(domain: range) } else { content }
        }
    }
}

private func periodAxisLabel(_ r: HistoryRow, _ view: HistoryPeriod) -> String {
    guard let d = r.date else { return r.label }
    switch view {
    case .year: return d.formatted(.dateTime.month(.narrow).locale(Format.locale))
    case .week: return d.formatted(.dateTime.weekday(.short).locale(Format.locale))
    default: return String(Calendar.current.component(.day, from: d))
    }
}

/// Eine Kennzahl je Tag bzw. Monat als Balken, mit Ablesen.
private struct PeriodBarChart: View {
    let rows: [HistoryRow]
    let metric: HistoryView.Metric
    let view: HistoryPeriod
    @State private var selection: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(readout).font(.caption.monospacedDigit()).foregroundStyle(selection == nil ? Brand.dim : Brand.text)
            Chart {
                ForEach(rows) { r in
                    if let v = metric.value(r) {
                        BarMark(x: .value("Zeitraum", r.key), y: .value(metric.title, v))
                            .foregroundStyle(metric.isMoney && v < 0 ? Brand.red : metric.color)
                            .opacity(selection == nil || selection == r.key ? 1 : 0.4)
                            .cornerRadius(3)
                            .accessibilityLabel(r.label)
                            .accessibilityValue(metric.isMoney ? Format.euro(v) : Format.energy(v))
                    }
                }
            }
            .chartXSelection(value: $selection)
            .chartXAxis {
                AxisMarks(values: axisKeys) { value in
                    AxisValueLabel {
                        if let k = value.as(String.self), let r = rows.first(where: { $0.key == k }) {
                            Text(periodAxisLabel(r, view)).font(.caption2.monospacedDigit()).foregroundStyle(Brand.dim)
                        }
                    }
                }
            }
            .chartYAxis { PlainYAxis() }
            .accessibilityLabel(metric.title)
            .accessibilityChartDescriptor(CategoryDescriptor(
                title: metric.title, summary: readoutSum,
                xTitle: view == .year ? String(localized: "Monat") : String(localized: "Tag"),
                yTitle: metric.isMoney ? String(localized: "Euro") : String(localized: "Kilowattstunden"),
                categories: rows.map(longLabel),
                series: [.init(name: metric.title, values: rows.map { metric.value($0) ?? 0 })],
                format: { metric.isMoney ? Format.signedEuro($0) : Format.energy($0) }))
        }
    }

    private func longLabel(_ r: HistoryRow) -> String {
        r.date.map { view == .year ? $0.formatted(.dateTime.month(.wide).locale(Format.locale)) : $0.formatted(.dateTime.weekday(.abbreviated).day().month().locale(Format.locale)) } ?? r.label
    }

    private var readoutSum: String {
        let known = rows.compactMap(metric.value)
        let sum: Double? = known.isEmpty ? nil : known.reduce(0, +)
        return String(localized: "Summe \(metric.isMoney ? Format.signedEuro(sum) : Format.energy(sum))")
    }

    /// Im Monat nur jeden fünften Tag beschriften.
    private var axisKeys: [String] {
        rows.count <= 12 ? rows.map(\.key) : rows.enumerated().filter { $0.offset % 5 == 0 }.map(\.element.key)
    }

    private var readout: String {
        guard let selection, let r = rows.first(where: { $0.key == selection }) else { return readoutSum }
        let v = metric.value(r)
        return "\(longLabel(r)) · " + (metric.isMoney ? Format.signedEuro(v) : Format.energy(v))
    }
}

/// Unter dem Ladekreis, wenn die Anlage länger als ein paar Sekunden rechnet. Der Platz ist von Anfang an
/// belegt, damit nichts springt.
private struct ComputingHint: View {
    let year: Bool
    @State private var visible = false

    var body: some View {
        VStack(spacing: 4) {
            Text("Die Anlage rechnet\u{00A0}…")
            if year { Text("Beim ersten Mal kann das ein paar Minuten dauern.") }
        }
        .font(.footnote)
        .foregroundStyle(Brand.text2)
        .multilineTextAlignment(.center)
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal)
        .opacity(visible ? 1 : 0)
        .accessibilityHidden(!visible)
        .accessibilityIdentifier("historyComputing")
        .task {
            do { try await Task.sleep(for: .seconds(4)) } catch { return }
            visible = true
        }
    }
}
