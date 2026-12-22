// DashboardView.swift — Leitstand. Jede Angabe steht genau einmal:
//   • der Energiefluss sagt, was JETZT fließt (Leistung an jedem Knoten),
//   • die Karten darunter sagen, was HEUTE zusammenkam (Energie, Spitze,
//     Tagesverlauf) — keine zweite Anzeige der Momentanwerte,
//   • dazu Erlös und Kosten, der Preisverlauf, Zustand und Meldungen.

import SwiftUI
import Charts
import DVhubLink

enum DetailKind: String, Hashable, CaseIterable {
    case pv, battery, grid, home, money, state

    static func from(_ n: FlowEdge.Node) -> DetailKind {
        switch n {
        case .pv: return .pv
        case .battery: return .battery
        case .grid: return .grid
        case .home: return .home
        }
    }
}

struct DashboardView: View {
    let controller: SystemController
    var open: (DetailKind) -> Void
    var openMarket: () -> Void
    var openPlan: () -> Void = {}
    @State private var priceSelection: Date?
    @State private var planSelection: Date?
    @Environment(MarketStore.self) private var market
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        AuroraPage { width in
            HStack {
                ConnectionBadge(controller: controller)
                if let at = controller.displayAt {
                    Text(Format.time(at)).font(.caption.monospacedDigit()).foregroundStyle(Brand.dim)
                        .accessibilityLabel("Stand \(Format.dateTime(at))")
                }
            }
            if let banner { NoticeBanner(text: banner) }
            if let s = controller.displayStatus {
                // Spaltenwahl nach `width`, Maße nach der tatsächlichen Breite.
                let pageWidth = typeSize.pageWidth(width)
                if Layout.isWide(width) {
                    HStack(alignment: .top, spacing: 14) {
                        // Höhe folgt der Spaltenbreite — im Querformat ist wenig Höhe da.
                        flowCard(s, height: max(320, min(440, (pageWidth - max(300, pageWidth * 0.44)) * 1.12)))
                        VStack(alignment: .leading, spacing: 14) {
                            todayGrid
                            moneyCard()
                        }
                        .frame(width: max(300, pageWidth * 0.44))
                    }
                    HStack(alignment: .top, spacing: 14) {
                        marketCard
                        eosCard
                    }
                    stateCard(s)
                } else {
                    flowCard(s, height: min(380, max(290, pageWidth * 0.84)))
                    todayGrid
                    moneyCard()
                    marketCard
                    eosCard
                    stateCard(s)
                }
                if !controller.events.isEmpty { eventsCard }
            } else {
                GlassCard {
                    EmptyState(title: "Noch keine Werte", icon: "antenna.radiowaves.left.and.right",
                               text: String(localized: "Sobald die Anlage antwortet, erscheinen hier die Live-Werte."))
                }
            }
        }
        .navigationTitle(controller.credentials.boxName)
        .animation(.default, value: controller.displayStatus)
        .task(id: controller.isOnline) {
            // Tageswerte der Karten: beim Öffnen und dann alle zehn Minuten.
            // Der volle Status liefert den eigenen Bezugspreis für die Preis-Karte.
            while !Task.isCancelled && controller.isOnline {
                await controller.refreshDetail(maxAge: 600)
                await controller.refreshToday()
                await controller.refreshEnergy()
                await controller.refreshEosPlan()
                try? await Task.sleep(nanoseconds: 600 * 1_000_000_000)
            }
        }
        .task { await market.refresh() }
    }

    private var banner: String? {
        switch controller.state {
        case .boxOffline, .offline:
            if let at = controller.mailboxAt { return String(localized: "Anlage gerade nicht erreichbar – letzter Stand von \(Format.dateTime(at)).") }
            return String(localized: "Anlage gerade nicht erreichbar.")
        default: return nil
        }
    }

    // MARK: Energiefluss

    private func flowCard(_ s: LiveStatus, height: CGFloat) -> some View {
        GlassCard(tint: Brand.cyan, padding: 14) {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Eyebrow(text: "Energiefluss", tint: Brand.cyan)
                    Spacer()
                    if let w = s.gridSetpointW, abs(w) > 0 {
                        Text("Sollwert \(Format.signedPower(w))").font(.caption2.monospacedDigit()).foregroundStyle(Brand.dim)
                    }
                }
                EnergyFlowView(status: s) { open(.from($0)) }
                    .frame(height: height - 40)
            }
        }
    }

    // MARK: Karten

    /// Energie und Spitze eines Tages aus dem Verlauf (5-Minuten-Mittel der Box).
    private func energy(_ key: String, _ part: (Double) -> Double = { $0 }) -> DayEnergy? {
        DayEnergy.from(controller.todayValues(key).map { (date: $0.date, watts: part($0.value)) })
    }

    private static func peak(_ e: DayEnergy?) -> String {
        guard let e, e.peakW > 0 else { return String(localized: "noch kein Verlauf") }
        return String(localized: "Spitze \(Format.power(e.peakW)) · \(Format.time(e.peakAt))")
    }

    /// Was heute zusammenkam. Die Momentanwerte stehen im Energiefluss — hier
    /// stehen Tagesenergie, Spitze und Verlauf, also nichts doppelt.
    private var todayGrid: some View {
        let loadKey = controller.todayValues("load_power_w").isEmpty ? "self_consumption_w" : "load_power_w"
        let pv = energy("pv_total_w"), load = energy(loadKey)
        // DVhub: Akku + = Laden, − = Entladen.
        let charged = energy("battery_power_w") { max(0, $0) }, discharged = energy("battery_power_w") { max(0, -$0) }
        // Bezug und Einspeisung zählt die Box, jede Richtung für sich.
        let grid = controller.detail?.gridToday()
        // In den Bedienungshilfen-Größen eine Karte je Zeile.
        let columns = Array(repeating: GridItem(.flexible(), spacing: 12), count: typeSize.isAccessibilitySize ? 1 : 2)
        return VStack(alignment: .leading, spacing: 8) {
            Eyebrow(text: "Heute bisher", icon: "sun.horizon", tint: Brand.text2)
            LazyVGrid(columns: columns, spacing: 12) {
                MetricCard(cardId: "PV", title: String(localized: "Erzeugt"), tint: Brand.pv, value: Format.energy(pv?.kwh), caption: Self.peak(pv),
                           spark: controller.todayValues("pv_total_w"), valueId: "pvToday") { open(.pv) }
                MetricCard(cardId: "Haus", title: String(localized: "Verbraucht"), tint: Brand.home, value: Format.energy(load?.kwh), caption: Self.peak(load),
                           spark: controller.todayValues(loadKey), valueId: "loadToday") { open(.home) }
                gridCard("Netzbezug", String(localized: "Netzbezug"), Brand.red, grid?.importKwh, "grid_import_w", valueId: "importToday")
                gridCard("Einspeisung", String(localized: "Eingespeist"), Brand.grid, grid?.exportKwh, "grid_export_w", valueId: "exportToday")
            }
            MetricCard(cardId: "Akku", title: String(localized: "Akku geladen"), tint: Brand.battery, value: Format.energy(charged?.kwh),
                       caption: String(localized: "entladen \(Format.energy(discharged?.kwh))"),
                       spark: controller.todayValues(BoxData.socKey), sparkRange: 0...100, sparkLabel: String(localized: "Ladestand")) { open(.battery) }
                .padding(.top, 4)
        }
    }

    /// Netzbezug bzw. Einspeisung: Zählerwert der Box. Verlauf und Spitze nur, wenn sie dazu passen.
    private func gridCard(_ id: String, _ title: String, _ tint: Color, _ kwh: Double?, _ key: String, valueId: String) -> some View {
        let points = controller.todayValues(key)
        let course = GridToday.course(points.map { (date: $0.date, watts: $0.value) }, matching: kwh)
        let caption = kwh == nil ? String(localized: "kein Zählerwert") : (course == nil ? String(localized: "Zählerwert")
            : (course?.peakW == 0 ? String(localized: "heute noch nichts") : Self.peak(course)))
        return MetricCard(cardId: id, title: title, tint: tint, value: Format.energy(kwh), caption: caption,
                          spark: course == nil ? [] : points, valueId: valueId) { open(.grid) }
    }

    private func moneyCard() -> some View {
        let money = controller.todayMoney
        let net = money.net, revenue = money.revenue, cost = money.cost
        let tint = (net ?? 0) >= 0 ? Brand.money : Brand.red
        return Button { open(.money) } label: {
            GlassCard(tint: tint) {
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Eyebrow(text: "Erlös und Kosten heute", icon: "eurosign.circle.fill", tint: tint)
                        Spacer()
                        Image(systemName: "chevron.right").font(.caption.weight(.bold)).foregroundStyle(Brand.dim)
                    }
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        MetricValue(value: Format.signedEuro(net), style: .largeTitle, color: tint)
                        Text(net.map { $0 >= 0 ? String(localized: "verdient") : String(localized: "gekostet") } ?? String(localized: "kein Zählerwert")).font(.subheadline).foregroundStyle(Brand.text2)
                    }
                    if let revenue, let cost { MoneyBar(revenue: revenue, cost: cost) }
                    HStack {
                        Label("Erlös \(Format.euro(revenue))", systemImage: "arrow.up.right").foregroundStyle(Brand.money)
                        Spacer(minLength: 8)
                        Label("Kosten \(Format.euro(cost))", systemImage: "arrow.down.right").foregroundStyle(Brand.red)
                    }
                    .font(.footnote.weight(.semibold))
                    .lineLimit(1)
                    .minimumScaleFactor(0.75)
                }
            }
        }
        .buttonStyle(CardButtonStyle())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Heute \(Format.euro(net)) netto, Erlös \(Format.euro(revenue)), Kosten \(Format.euro(cost))")
        .accessibilityAddTraits(.isButton)
        .accessibilityHint("Zeigt Erlöse und Kosten im Detail")
        .accessibilityIdentifier("moneyCard")
    }

    /// Börsenpreis, Bezugspreis und Energie des Tages in einem Diagramm, darüber, was vorausliegt.
    private var marketCard: some View {
        let today = market.prices(on: market.today)
        // Die kommenden Tage wie im Markt: morgen aus Börsenpreisen eingestuft, danach die Prognose.
        let ahead = MarketDay.build(today: market.today, tomorrow: market.tomorrow, prices: { market.prices(on: $0) }, outlook: market.outlook)
            .filter { $0.date > market.today }
        let warn = ahead.first { $0.priceClass == .expensive }
        let points = Tariff.points(market: today, box: controller.detail?.prices ?? [])
        let slots = controller.energy.key == MarketTime.key(Date()) ? controller.energy.slots : []
        let hasEnergy = EnergyDay.hasFlows(slots)
        // Nur die Kopfzeile öffnet den Markt — im Diagramm liest man Werte ab.
        return GlassCard(tint: Brand.blue) {
            VStack(alignment: .leading, spacing: 8) {
                Button(action: openMarket) {
                    HStack {
                        Eyebrow(text: "Preise und Energie", icon: "chart.bar.xaxis", tint: Brand.blue)
                        Spacer()
                        Image(systemName: "chevron.right").font(.caption.weight(.bold)).foregroundStyle(Brand.dim)
                    }
                    .frame(minHeight: 30)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityHint("Öffnet den Markt")
                .accessibilityIdentifier("marketCard")
                if let warn {
                    Label("Teurer Tag voraus: \(MarketStyle.weekday(warn.date)) ⌀ \(Format.ct(warn.meanCt))", systemImage: "exclamationmark.triangle.fill")
                        .font(.subheadline.weight(.semibold)).foregroundStyle(Brand.red)
                } else if let cheap = ahead.first(where: { $0.priceClass == .cheap }) {
                    Label("Günstiger Tag voraus: \(MarketStyle.weekday(cheap.date)) ⌀ \(Format.ct(cheap.meanCt))", systemImage: "arrow.down.circle.fill")
                        .font(.subheadline.weight(.semibold)).foregroundStyle(Brand.green)
                } else if market.outlook != nil {
                    Label("Keine teuren Tage in Sicht", systemImage: "checkmark.seal").font(.subheadline.weight(.semibold)).foregroundStyle(Brand.text)
                }
                if points.isEmpty && !hasEnergy {
                    Text(market.priceError ?? String(localized: "Noch keine Börsenpreise geladen.")).font(.footnote).foregroundStyle(Brand.text2)
                } else {
                    PriceEnergyReadout(points: points, energy: hasEnergy ? slots : [], selection: priceSelection)
                    VStack(spacing: 2) {
                        AxisUnits(showsEnergy: hasEnergy)
                        PriceEnergyChart(points: points, energy: hasEnergy ? slots : [], domain: market.today...MarketTime.dayEnd(market.today),
                                         selection: $priceSelection, compact: true)
                            .frame(height: 190)
                            .accessibilityIdentifier("dashboardPriceChart")
                    }
                    if hasEnergy {
                        Text("Balken über der Nulllinie: woher der Strom kam. Darunter: wohin er ging.").font(.caption2).foregroundStyle(Brand.text2)
                    } else {
                        Text(controller.energy.error ?? String(localized: "Für heute liegen noch keine Energiemengen vor.")).font(.caption2).foregroundStyle(Brand.text2)
                    }
                }
            }
        }
    }

    private var eosCard: some View { EosPlanCard(controller: controller, openPlan: openPlan, selection: $planSelection) }

    private func stateCard(_ s: LiveStatus) -> some View {
        let tint = StateLines.color(s)
        return Button { open(.state) } label: {
            GlassCard(tint: tint) {
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Eyebrow(text: "Zustand", icon: "checkmark.shield.fill", tint: tint)
                        Spacer()
                        Image(systemName: "chevron.right").font(.caption.weight(.bold)).foregroundStyle(Brand.dim)
                    }
                    StateLines(status: s)
                }
            }
        }
        .buttonStyle(CardButtonStyle())
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("stateCard")
    }

    /// Meldungen aus dem Briefkasten (Alarme, Not-Halt), neueste zuerst.
    private var eventsCard: some View {
        GlassCard(tint: Brand.violet) {
            VStack(alignment: .leading, spacing: 8) {
                Eyebrow(text: "Meldungen", icon: "bell.badge", tint: Brand.violet)
                EventList(events: Array(controller.events.prefix(4)))
            }
        }
        .accessibilityIdentifier("eventsList")
    }
}

// MARK: - Bausteine

struct MetricCard: View {
    /// Feste Kennung für Tests — unabhängig von der Sprache.
    let cardId: String
    let title: String
    let tint: Color
    let value: String
    let caption: String
    var spark: [SeriesPoint] = []
    var sparkRange: ClosedRange<Double>? = nil
    /// Was die Linie zeigt, wenn es nicht der Wert darüber ist (z. B. Ladestand).
    var sparkLabel: String? = nil
    var valueId: String? = nil
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Eyebrow(text: title, tint: tint)
                    Spacer(minLength: 4)
                    Image(systemName: "chevron.right").font(.caption2.weight(.bold)).foregroundStyle(Brand.dim)
                }
                MetricValue(value: value, id: valueId)
                Text(caption).font(.footnote).foregroundStyle(Brand.text2).lineLimit(1).minimumScaleFactor(0.8)
                Sparkline(points: spark, tint: tint, range: sparkRange)
                    .frame(height: 30)
                    .padding(.top, 2)
                if let sparkLabel {
                    Text(sparkLabel).font(.caption2).foregroundStyle(Brand.dim).lineLimit(1).minimumScaleFactor(0.7)
                }
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .topLeading)
            .background(CardBackground(tint: tint))
        }
        .buttonStyle(CardButtonStyle())
        // Kinder bleiben einzeln erreichbar (Wert mit eigener Kennung für UI-Tests);
        // VoiceOver liest die Karte als einen Knopf.
        .accessibilityElement(children: .combine)
        .accessibilityHint("Zeigt Detailwerte")
        .accessibilityIdentifier("card.\(cardId)")
    }
}

/// Tagesverlauf als feine Linie ohne Achsen.
struct Sparkline: View {
    let points: [SeriesPoint]
    let tint: Color
    var range: ClosedRange<Double>? = nil

    var body: some View {
        Canvas { ctx, size in
            let pts = Self.thin(points, to: 120)
            guard pts.count > 1, let t0 = pts.first?.date.timeIntervalSince1970 else {
                var base = Path()
                base.move(to: CGPoint(x: 0, y: size.height - 1))
                base.addLine(to: CGPoint(x: size.width, y: size.height - 1))
                ctx.stroke(base, with: .color(Brand.hairline), lineWidth: 1)
                return
            }
            // Zeitachse: ganzer Tag, damit die Linie im Tagesverlauf „wächst“.
            let dayStart = Calendar.current.startOfDay(for: pts[0].date).timeIntervalSince1970
            let span = max(86400, (pts.last!.date.timeIntervalSince1970 - min(t0, dayStart)))
            let lo = range?.lowerBound ?? min(0, pts.map(\.value).min() ?? 0)
            let hi = range?.upperBound ?? max(pts.map(\.value).max() ?? 1, lo + 1)
            let x = { (d: Date) in CGFloat((d.timeIntervalSince1970 - min(t0, dayStart)) / span) * size.width }
            let y = { (v: Double) in size.height - 1 - CGFloat((v - lo) / (hi - lo)) * (size.height - 2) }
            var line = Path()
            line.move(to: CGPoint(x: x(pts[0].date), y: y(pts[0].value)))
            for p in pts.dropFirst() { line.addLine(to: CGPoint(x: x(p.date), y: y(p.value))) }
            var area = line
            let zero = y(max(lo, min(hi, 0)))
            area.addLine(to: CGPoint(x: x(pts.last!.date), y: zero))
            area.addLine(to: CGPoint(x: x(pts[0].date), y: zero))
            area.closeSubpath()
            ctx.fill(area, with: .linearGradient(Gradient(colors: [tint.opacity(0.35), tint.opacity(0.02)]),
                                                 startPoint: .zero, endPoint: CGPoint(x: 0, y: size.height)))
            ctx.stroke(line, with: .color(tint), style: StrokeStyle(lineWidth: 1.6, lineCap: .round, lineJoin: .round))
            let last = CGPoint(x: x(pts.last!.date), y: y(pts.last!.value))
            ctx.fill(Path(ellipseIn: CGRect(x: last.x - 2.5, y: last.y - 2.5, width: 5, height: 5)), with: .color(tint))
        }
        .accessibilityHidden(true)
    }

    static func thin(_ p: [SeriesPoint], to n: Int) -> [SeriesPoint] {
        guard p.count > n else { return p }
        let step = Double(p.count) / Double(n)
        return (0..<n).map { p[min(p.count - 1, Int(Double($0) * step))] } + [p[p.count - 1]]
    }
}

/// Erlös gegen Kosten als zweifarbiger Balken.
struct MoneyBar: View {
    let revenue: Double
    let cost: Double

    var body: some View {
        GeometryReader { g in
            let total = max(0.0001, abs(revenue) + abs(cost))
            let w = g.size.width * CGFloat(abs(revenue) / total)
            HStack(spacing: 2) {
                Capsule().fill(Brand.money).frame(width: max(3, w - 1))
                Capsule().fill(Brand.red.opacity(0.85))
            }
        }
        .frame(height: 6)
        .accessibilityHidden(true)
    }
}

struct StateLines: View {
    let status: LiveStatus

    static func color(_ s: LiveStatus) -> Color {
        if s.emergencyStop == true || (s.alarmsActive ?? 0) > 0 { return Brand.red }
        if s.telemetryFrozen == true || s.alarmsStale == true { return Brand.orange }
        return Brand.green
    }

    var body: some View {
        let s = status
        let alarms = s.alarmsActive ?? 0
        VStack(alignment: .leading, spacing: 5) {
            if s.emergencyStop == true {
                Label("Not-Halt aktiv", systemImage: "exclamationmark.octagon.fill").foregroundStyle(Brand.red).fontWeight(.semibold)
            }
            Label(alarms == 0 ? String(localized: "Keine Alarme") : MailboxEvent.text(alarms: alarms, emergencyStop: false),
                  systemImage: alarms == 0 ? "bell" : "bell.badge.fill")
                .foregroundStyle(alarms == 0 ? Brand.text2 : Brand.red)
            if s.alarmsStale == true { Label("Alarm-Überwachung veraltet", systemImage: "clock.badge.exclamationmark").foregroundStyle(Brand.orange) }
            if s.controls?.dv?.curtailed == true {
                Label("Abregelung durch Direktvermarkter\(s.controls?.dv?.limitPct.map { " (\(Format.percent($0)))" } ?? "")", systemImage: "arrow.down.to.line")
                    .foregroundStyle(Brand.orange)
            }
            if s.controls?.negativePrice?.active == true { Label("Negativpreis-Schutz aktiv", systemImage: "minus.circle").foregroundStyle(Brand.orange) }
            if s.controls?.p14a?.active == true { Label("§14a-Begrenzung aktiv", systemImage: "gauge.with.dots.needle.33percent").foregroundStyle(Brand.orange) }
            if s.controls?.feedInLimit?.blocked == true { Label("Einspeisung gesperrt", systemImage: "nosign").foregroundStyle(Brand.orange) }
            if s.telemetryFrozen == true { Label("Messwerte eingefroren", systemImage: "snowflake").foregroundStyle(Brand.orange) }
            if s.emergencyStop != true && alarms == 0 { Label("Regelung läuft", systemImage: "checkmark.circle").foregroundStyle(Brand.green) }
        }
        .font(.footnote)
    }
}

struct EventList: View {
    let events: [MailboxEvent]

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            ForEach(events) { e in
                let bad = e.emergencyStop || e.alarmsActive > 0
                HStack(alignment: .firstTextBaseline) {
                    Image(systemName: bad ? "exclamationmark.triangle.fill" : "checkmark.circle")
                        .foregroundStyle(bad ? Brand.red : Brand.green)
                    Text(e.text).foregroundStyle(Brand.text)
                    Spacer(minLength: 8)
                    Text(Format.dateTime(e.at)).foregroundStyle(Brand.dim).monospacedDigit()
                }
                .font(.footnote)
                .accessibilityElement(children: .combine)
            }
        }
    }
}
