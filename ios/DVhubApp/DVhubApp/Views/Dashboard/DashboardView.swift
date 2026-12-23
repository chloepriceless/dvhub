// DashboardView.swift — Überblick: auf einem Bildschirm, was die Anlage tut,
// warum, und was als Nächstes kommt.
//   • Statussatz (PlantSentence im Paket): Störungen und Vorgaben zuerst,
//   • Energiefluss mit Ladestand (jetzt),
//   • Heute: Ergebnis und die vier Energiemengen,
//   • Preis und nächstes günstiges Fenster, E-Auto, Not-Halt,
//   • nur breit: Tagesverlauf und nächste Schritte in zwei Spalten.
// Verläufe und Diagramme stehen eine Ebene tiefer: Jede Zeile öffnet ihre Seite.
//
// Der Energiefluss bekommt die Höhe, die die übrigen Karten lassen. So passt
// alles ohne Rollen auf das zugeklappte iPhone Duo und füllt größere Flächen.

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
    /// Ziele außerhalb der eigenen Detailseiten.
    enum Destination { case market, ev, control, plan }

    let controller: SystemController
    var open: (DetailKind) -> Void
    var go: (Destination) -> Void
    @State private var viewport: CGSize = .zero
    /// Höhe der Karten über und unter dem Energiefluss.
    @State private var above: CGFloat = 0
    @State private var below: CGFloat = 0
    @Environment(MarketStore.self) private var market
    @Environment(\.dynamicTypeSize) private var typeSize

    private static let gap: CGFloat = 10

    var body: some View {
        AuroraPage(spacing: Self.gap, inlineTitle: true) { width in
            if let s = controller.displayStatus {
                if Layout.isWide(width) {
                    statusCard.onGeometryChange(for: CGFloat.self) { $0.size.height } action: { above = $0 }
                    // Zwei Spalten ohne Lücken: links, was fließt und floss, rechts die Zahlen und was als Nächstes kommt.
                    HStack(alignment: .top, spacing: 14) {
                        VStack(spacing: Self.gap) {
                            flowCard(s, height: wideFlowHeight)
                            courseCard
                        }
                        VStack(spacing: Self.gap) {
                            lowerCards
                            PlanStepsCard(controller: controller, schedule: controller.statusRaw?["schedule"], limit: max(4, Int((wideRest - 90) / 56))) { go(.plan) }
                        }
                    }
                } else {
                    statusCard.onGeometryChange(for: CGFloat.self) { $0.size.height } action: { above = $0 }
                    flowCard(s, height: flowHeight)
                    lowerCards
                }
            } else {
                statusCard
                GlassCard {
                    EmptyState(title: "Noch keine Werte", icon: "antenna.radiowaves.left.and.right",
                               text: String(localized: "Sobald die Anlage antwortet, erscheinen hier die Live-Werte."))
                }
            }
        }
        .onGeometryChange(for: CGSize.self) { $0.size } action: { viewport = $0 }
        .navigationTitle(controller.credentials.boxName)
        .toolbar {
            // Name und Verbindung in der Titelzeile: Dort kosten sie auf der Seite keinen Platz.
            ToolbarItem(placement: .principal) {
                VStack(alignment: .leading, spacing: 1) {
                    Text(controller.credentials.boxName).font(.headline).foregroundStyle(Brand.text).lineLimit(1)
                    ConnectionBadge(controller: controller, plain: true)
                }
                // Die Titelzeile fragt nach der Wunschbreite: volle Spalte, damit der Name wie auf den anderen Seiten links steht.
                .frame(idealWidth: max(200, viewport.width - 32), maxWidth: .infinity, alignment: .leading)
            }
        }
        .animation(.default, value: controller.displayStatus)
        .task(id: controller.isOnline) {
            // Grund der Vorgabe, Plan und E-Auto jede Minute, die Tageswerte alle zehn Minuten.
            while !Task.isCancelled && controller.isOnline {
                await controller.refreshDetail(maxAge: 50)
                await controller.refreshEosPlan()
                await controller.refreshEV()
                await controller.refreshToday()
                await controller.refreshEnergy()
                try? await Task.sleep(nanoseconds: 60 * 1_000_000_000)
            }
        }
        // Neue Vorgabe oder Not-Halt: den Grund gleich mitlesen, sonst stünde der alte daneben.
        .onChange(of: controller.displayStatus?.gridSetpointW) { _, _ in Task { await controller.refreshDetail(maxAge: 5) } }
        .task { await market.refresh() }
    }

    /// Was zwischen den Karten übrig bleibt. Zu wenig (große Schrift, Querformat): Dann rollt die Seite.
    private var flowHeight: CGFloat {
        let strip: CGFloat = controller.isDemo ? 40 : 0
        let rest = viewport.height - strip - above - below - 2 * Self.gap - 24
        // Größere Schrift braucht mehr Abstand zwischen den Beschriftungen.
        return min(360, max(typeSize > .large ? 290 : 196, rest))
    }

    /// Breit: so hoch wie die Karten daneben, auf hohen Flächen (iPad) mehr.
    private var wideFlowHeight: CGFloat { max(260, below, min(420, viewport.height * 0.32)) }

    /// Breit: was unter dem Energiefluss für Tagesverlauf und nächste Schritte bleibt. Zu wenig: Dann rollt die Seite.
    private var wideRest: CGFloat {
        let strip: CGFloat = controller.isDemo ? 40 : 0
        return min(480, max(290, viewport.height - strip - above - wideFlowHeight - 2 * Self.gap - 24))
    }

    private var lowerCards: some View {
        VStack(spacing: Self.gap) {
            todayCard
            linksCard
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { below = $0 }
    }

    // MARK: Statussatz

    private func sentence(_ now: Date) -> PlantSentence {
        var plan: EosPlan?
        if case .plan(let p) = controller.eosPlan { plan = p }
        // Ein alter voller Status nennt womöglich den Grund einer Vorgabe, die nicht mehr gilt.
        let fresh = controller.detailIsFresh(now)
        return PlantSentence.make(.init(status: controller.displayStatus, statusAt: controller.displayAt, online: controller.isOnline,
                                        connecting: controller.state == .connecting || controller.state == .idle,
                                        detail: fresh ? controller.detail : nil, schedule: fresh ? controller.statusRaw?["schedule"] : nil, plan: plan),
                                  now: now, time: Format.time)
    }

    private static func look(_ l: PlantSentence.Level) -> (icon: String, tint: Color) {
        switch l {
        case .emergencyStop: return ("exclamationmark.octagon.fill", Brand.red)
        case .alarm: return ("bell.badge.fill", Brand.red)
        case .noConnection: return ("wifi.slash", Brand.orange)
        case .frozen: return ("snowflake", Brand.orange)
        case .limited: return ("arrow.down.to.line.circle.fill", Brand.orange)
        case .normal: return ("checkmark.circle.fill", Brand.green)
        }
    }

    private var statusCard: some View {
        // Der Satz nennt Uhrzeiten: Er wird jede Minute neu gebildet, auch ohne neue Messwerte.
        TimelineView(.everyMinute) { _ in
            let s = sentence(Date())
            let look = Self.look(s.level)
            Button { open(.state) } label: {
                GlassCard(tint: look.tint, padding: 12) {
                    HStack(alignment: .top, spacing: 10) {
                        Image(systemName: look.icon).font(.headline).foregroundStyle(look.tint)
                        VStack(alignment: .leading, spacing: 3) {
                            Text(s.headline).font(.headline).foregroundStyle(Brand.text)
                            if let line = [s.reason, s.next].compactMap({ $0 }).nonEmpty?.joined(separator: " · ") {
                                Text(line).font(.footnote).foregroundStyle(Brand.text2)
                            }
                        }
                        .multilineTextAlignment(.leading)
                        .fixedSize(horizontal: false, vertical: true)
                        Spacer(minLength: 0)
                        Chevron()
                    }
                }
            }
            .buttonStyle(CardButtonStyle())
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(s.spoken)
            .accessibilityAddTraits(.isButton)
            .accessibilityHint("Zeigt Zustand und Meldungen")
            .accessibilityIdentifier("statusSentence")
        }
    }

    // MARK: Energiefluss

    private func flowCard(_ s: LiveStatus, height: CGFloat) -> some View {
        EnergyFlowView(status: s) { open(.from($0)) }
            .padding(10)
            .frame(height: height)
            .frame(maxWidth: .infinity)
            .background(CardBackground(tint: Brand.cyan))
    }

    // MARK: Breit: Tagesverlauf

    private var courseCard: some View {
        func line(_ name: String, _ key: String, _ c: Color, area: Bool = false) -> SlotChartCard.Line {
            .init(name: name, color: c, points: Thinning.thin(controller.todayValues(key), to: 144).map { ($0.date, $0.value / 1000) }, area: area)
        }
        let load = controller.todayValues("load_power_w").isEmpty ? "self_consumption_w" : "load_power_w"
        return SlotChartCard(title: String(localized: "Tagesverlauf"), unit: "kW", tint: Brand.pv,
                             lines: [line("PV", "pv_total_w", Brand.pv, area: true), line(String(localized: "Haus"), load, Brand.home),
                                     line(String(localized: "Bezug"), "grid_import_w", Brand.red), line(String(localized: "Einspeisung"), "grid_export_w", Brand.cyan)]
                                .filter { !$0.points.isEmpty },
                             day: Date(), height: wideRest - 90)
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("dayCourse")
    }

    // MARK: Heute

    /// Tagesenergie aus der Historie der Box, damit hier dieselbe Zahl steht wie dort — solange sie
    /// fehlt, aus dem Verlauf (5-Minuten-Mittel).
    private func energy(_ key: String, _ counted: Double?) -> Double? {
        if controller.energy.key == MarketTime.key(Date()), let counted { return counted }
        return DayEnergy.from(controller.todayValues(key).map { (date: $0.date, watts: $0.value) })?.kwh
    }

    private var todayCard: some View {
        let money = controller.todayMoney
        let tint = (money.net ?? 0) >= 0 ? Brand.money : Brand.red
        // Bezug und Einspeisung zählt die Box, jede Richtung für sich.
        let grid = controller.detail?.gridToday()
        let loadKey = controller.todayValues("load_power_w").isEmpty ? "self_consumption_w" : "load_power_w"
        let columns = Array(repeating: GridItem(.flexible(), spacing: 6, alignment: .leading), count: typeSize.isAccessibilitySize ? 1 : (typeSize > .xLarge ? 2 : 4))
        return GlassCard(tint: tint, padding: 12) {
            VStack(alignment: .leading, spacing: 8) {
                Button { open(.money) } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        HStack {
                            Eyebrow(text: "Heute", icon: "eurosign.circle.fill", tint: tint)
                            Spacer()
                            Chevron()
                        }
                        ViewThatFits(in: .horizontal) {
                            HStack(alignment: .firstTextBaseline) { netText(money, tint); Spacer(minLength: 8); moneyParts(money) }
                            VStack(alignment: .leading, spacing: 2) { netText(money, tint); moneyParts(money) }
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityElement(children: .ignore)
                .accessibilityLabel("Heute \(Format.euro(money.net)) netto, Einnahmen \(Format.euro(money.revenue)), Netzbezug \(Format.euro(money.cost))")
                .accessibilityAddTraits(.isButton)
                .accessibilityHint("Zeigt Erlöse und Kosten im Detail")
                .accessibilityIdentifier("moneyCard")
                Hairline()
                LazyVGrid(columns: columns, alignment: .leading, spacing: 6) {
                    amount("PV", String(localized: "Erzeugt"), Brand.pv, energy("pv_total_w", controller.energy.pvKwh), valueId: "pvToday") { open(.pv) }
                    amount("Haus", String(localized: "Verbraucht"), Brand.home, energy(loadKey, controller.energy.loadKwh), valueId: "loadToday") { open(.home) }
                    amount("Netzbezug", String(localized: "Bezug"), Brand.red, grid?.importKwh, valueId: "importToday") { open(.grid) }
                    amount("Einspeisung", String(localized: "Eingespeist"), Brand.grid, grid?.exportKwh, valueId: "exportToday") { open(.grid) }
                }
            }
        }
    }

    private func netText(_ m: TodayMoney, _ tint: Color) -> some View {
        MetricValue(value: Format.signedEuro(m.net), style: .title2, color: tint)
    }

    private func moneyParts(_ m: TodayMoney) -> some View {
        Text(m.net == nil && m.revenue == nil ? String(localized: "kein Zählerwert") : String(localized: "ein \(Format.euro(m.revenue)) · aus \(Format.euro(m.cost))", comment: "Einnahmen und Ausgaben heute, kurz"))
            .font(.subheadline).monospacedDigit().foregroundStyle(Brand.text2)
    }

    private func amount(_ id: String, _ title: String, _ tint: Color, _ kwh: Double?, valueId: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 4) {
                    Circle().fill(tint).frame(width: 7, height: 7)
                    Text(title).font(.caption2).foregroundStyle(Brand.text2).lineLimit(1).minimumScaleFactor(0.8)
                }
                Text(Format.energy(kwh)).font(.system(.subheadline, design: .rounded).weight(.semibold)).monospacedDigit().foregroundStyle(Brand.text)
                    .lineLimit(1).minimumScaleFactor(0.7).contentTransition(.numericText())
                    .accessibilityIdentifier(valueId)
            }
            .frame(maxWidth: .infinity, minHeight: 34, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .combine)
        .accessibilityHint("Zeigt Detailwerte")
        .accessibilityIdentifier("card.\(id)")
    }

    // MARK: Preis, E-Auto, Steuern

    private var linksCard: some View {
        // Jede Minute neu: Ohne Verbindung verfällt der Stand des Autos, ohne dass sich sonst etwas ändert.
        TimelineView(.everyMinute) { _ in linksContent(controller.ev(at: Date())) }
    }

    private func linksContent(_ car: EVState?) -> some View {
        GlassCard(padding: 0) {
            RowStack {
                priceRow
                // E-Auto und Not-Halt teilen sich eine Zeile; bei großer Schrift stehen sie untereinander.
                if typeSize > .xLarge {
                    if let ev = car, ev.isPresent { evRow(ev) }
                    if controller.canControl { stopRow }
                } else {
                    HStack(spacing: 0) {
                        if let ev = car, ev.isPresent {
                            evRow(ev)
                            if controller.canControl { Rectangle().fill(Brand.hairline).frame(width: 1, height: 30) }
                        }
                        // Schmal wie sein Text: Den Platz braucht das Auto (Name, Ladestand, Ladeleistung).
                        if controller.canControl { stopRow.fixedSize(horizontal: car?.isPresent == true, vertical: false) }
                    }
                }
            }
        }
    }

    /// Zum Not-Halt — nur mit der Freigabe zum Steuern, wie unter „Mehr“.
    private var stopRow: some View {
        link("controlRow", icon: "exclamationmark.octagon.fill", tint: Brand.red, title: String(localized: "Not-Halt"),
             detail: controller.displayStatus?.emergencyStop == true ? String(localized: "aktiv") : nil, chevron: false) { go(.control) }
    }

    private var priceRow: some View {
        TimelineView(.everyMinute) { _ in
            let now = Date()
            let p = PriceGlance.make(box: controller.detail?.prices ?? [], market: market.prices(on: market.today) + market.prices(on: market.tomorrow), now: now)
            link("marketCard", icon: "eurosign.arrow.circlepath", tint: Brand.blue,
                 title: p.map { $0.isImport ? String(localized: "Strompreis \(Format.ct($0.nowCt))") : String(localized: "Börsenpreis \(Format.ct($0.nowCt))") } ?? String(localized: "Strompreis –"),
                 detail: p.flatMap { cheapText($0, now) }) { go(.market) }
        }
    }

    private func cheapText(_ p: PriceGlance, _ now: Date) -> String? {
        guard let w = p.cheap else { return nil }
        if p.isCheapNow(now) { return String(localized: "günstig bis \(Format.time(w.end)) · ⌀ \(Format.ct(w.averageCt))") }
        let tomorrow = Calendar.current.isDateInTomorrow(w.start)
        return tomorrow ? String(localized: "günstig morgen \(Format.time(w.start))–\(Format.time(w.end)) · ⌀ \(Format.ct(w.averageCt))")
            : String(localized: "günstig \(Format.time(w.start))–\(Format.time(w.end)) · ⌀ \(Format.ct(w.averageCt))")
    }

    private func evRow(_ ev: EVState) -> some View {
        let name = ev.vehicle.title.flatMap { $0.isEmpty ? nil : $0 } ?? String(localized: "E-Auto")
        return link("evRow", icon: "car.fill", tint: Brand.green, title: "\(name) \(Format.percent(ev.vehicle.socPct))", detail: ev.glance, chevron: false) { go(.ev) }
    }

    /// Eine Zeile, die zu ihrer Seite führt.
    private func link(_ id: String, icon: String, tint: Color, title: String, detail: String?, chevron: Bool = true, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: icon).font(.subheadline).foregroundStyle(tint).frame(minWidth: 22)
                VStack(alignment: .leading, spacing: 1) { linkTitle(title); linkDetail(detail) }
                    .multilineTextAlignment(.leading)
                Spacer(minLength: 0)
                if chevron { Chevron() }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .frame(minHeight: 40)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier(id)
    }

    private func linkTitle(_ t: String) -> some View {
        Text(t).font(.subheadline.weight(.semibold)).monospacedDigit().foregroundStyle(Brand.text)
    }

    @ViewBuilder
    private func linkDetail(_ t: String?) -> some View {
        if let t { Text(t).font(.caption).monospacedDigit().foregroundStyle(Brand.text2) }
    }
}

private extension Array {
    var nonEmpty: Self? { isEmpty ? nil : self }
}

/// „Führt weiter“ am rechten Rand einer Karte oder Zeile.
struct Chevron: View {
    var body: some View {
        Image(systemName: "chevron.right").font(.caption2.weight(.bold)).foregroundStyle(Brand.dim).accessibilityHidden(true)
    }
}

// MARK: - Bausteine

/// Lange Messreihen für Diagramme ausdünnen; der letzte Wert bleibt immer dabei.
enum Thinning {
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
