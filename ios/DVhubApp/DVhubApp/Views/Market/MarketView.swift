// MarketView.swift — Markt: Börsenpreise und die Vorhersage der nächsten Tage.
//
// Drei Dinge, mehr nicht:
//   1. die Tage als Karten — Datum, Tagesmittel, Spanne, Ampel und die Lage
//      des Tagesmittels im üblichen Bereich. Prognosetage tragen die Einstufung
//      der Schnittstelle; heute und morgen dieselbe Regel aus den Börsenpreisen,
//   2. Einspeisung und Bezug in EINEM Diagramm: Balken = was die Einspeisung
//      bringt (Börsenpreis je Viertelstunde von heute bzw. morgen), Linie = was
//      der Bezug kostet (eigener Tarif aus DVhub). Der Abstand ist die Spanne.
//      Was gerade gilt, steht klein darüber. Direkt darunter, auf derselben
//      Zeitachse, die Energiemengen des Tages wie im Leitstand: woher der Strom
//      kam (oben) und wohin er ging (unten). Zwei Diagramme, weil ct/kWh und kW
//      nicht auf eine Achse gehören — eine Auswahl gilt für beide,
//   3. getrennt davon die Preisprognose der nächsten Tage mit Band.
// Daten: dvhub.online (öffentlich), eigener Bezugspreis aus der Box
// (/api/status → userEnergyPricing.slots), Energiemengen aus der Tages-Historie
// der Box (/api/history/summary?view=day).

import SwiftUI
import Charts
import DVhubLink

struct MarketView: View {
    let controller: SystemController?
    @Environment(MarketStore.self) private var market
    @Environment(Chrome.self) private var chrome
    @State private var selectedKey: String
    /// Was von der Box kommt, liegt je Anlage: Jede Anfrage schreibt nur in das
    /// Fach ihrer Anlage. So zeigt die Seite nach einem Wechsel nie die Werte
    /// der vorigen, und eine verspätete Antwort (auch aus einem noch laufenden
    /// „Aktualisieren“ der alten Ansicht) kann die der neuen nicht überschreiben.
    /// Bezugstarif je Viertelstunde; ein Eintrag heißt: geladen.
    @State private var boxPricesBySystem: [String: [PricePoint]] = [:]
    /// Prognose des Bezugspreises (nur DVhub-Versionen, die sie freigeben).
    @State private var outlookBySystem: [String: ImportOutlook] = [:]
    @State private var debugDayApplied = false

    /// Der gewählte Tag beginnt dort, wo man zuletzt war (`Chrome`) — auch wenn
    /// Auf- oder Zuklappen die Ansicht neu aufbaut. Ein vergangener Tag fällt auf heute zurück (unten).
    init(controller: SystemController?, chrome: Chrome) {
        self.controller = controller
        _selectedKey = State(initialValue: chrome.marketDay ?? MarketTime.key(Date()))
    }

    var body: some View {
        AuroraPage(inlineTitle: true) { width in
            let days = self.days
            if let err = market.priceError, market.prices.isEmpty { NoticeBanner(text: err, icon: "wifi.slash") }
            if !days.isEmpty {
                DayStrip(days: days, selected: $selectedKey, outlook: market.outlook, width: width)
                ExchangeCard(days: days.filter { !$0.slots.isEmpty }, box: boxPrices, now: currentPoint, tariffState: tariffState,
                             energy: energy, energyState: energyState, selectedKey: $selectedKey)
                if let o = market.outlook, days.contains(where: { !$0.isFixed }) {
                    ForecastCard(days: days.filter { !$0.isFixed }, hours: o.hours, importOutlook: outlookBySystem[systemKey], fixedPrices: boxPrices,
                                 selectedKey: $selectedKey, wide: Layout.isWide(width))
                }
            } else if market.loading {
                ProgressView().frame(maxWidth: .infinity, minHeight: 200)
            }
            if let o = market.outlook, o.isStale() {
                NoticeBanner(text: "Die Prognose ist älter als 18 Stunden und kann überholt sein.")
            } else if let err = market.outlookError, market.outlook == nil {
                NoticeBanner(text: "Prognose nicht verfügbar: \(err)", icon: "wifi.slash")
            }
            if market.isSample {
                Text("Preise und Prognose der Demo sind Beispielwerte, keine Börsendaten. Einspeisung zum Börsenpreis, wie DVhub die Erlöse rechnet – ohne Marktprämie. Bezug: der Tarif der Beispielanlage mit Netzentgelten, Abgaben und Steuern.")
                    .font(.caption2)
                    .foregroundStyle(Brand.dim)
            } else {
                Text("Börsenpreise (Day-Ahead DE-LU) und Prognose: dvhub.online\(market.pricesAt.map { " · Stand \(Format.dateTime($0))" } ?? ""). Einspeisung zum Börsenpreis, wie DVhub die Erlöse rechnet – ohne Marktprämie. Bezug: dein Tarif aus DVhub mit Netzentgelten, Abgaben und Steuern. Prognose ohne Gewähr.")
                    .font(.caption2)
                    .foregroundStyle(Brand.dim)
            }
        }
        .navigationTitle("Markt")
        .screenActions(.market, [
            ScreenAction(id: "refresh", title: String(localized: "Aktualisieren"), icon: "arrow.clockwise", disabled: market.loading) {
                Task { await refreshAll() }
            },
        ])
        .refreshable { await refreshAll() }
        .task { await market.refresh() }
        .task(id: BoxKey(system: systemID, online: controller?.isOnline)) { await loadBoxPrices() }
        .task(id: BoxKey(system: systemID, online: controller?.isOnline)) {
            // Die Historie wächst alle Viertelstunde um einen Slot — solange die Seite offen ist, nachladen.
            while !Task.isCancelled {
                await controller?.refreshEnergy()
                await loadImportOutlook()
                try? await Task.sleep(for: .seconds(300))
            }
        }
        .onChange(of: selectedKey) { _, k in chrome.marketDay = k }
        .onChange(of: days.map(\.key), initial: true) { _, keys in
            #if DEBUG
            // Nur für Bildschirmfotos: -DVHUB_MARKET_DAY <n> wählt den n-ten Tag der Leiste.
            if let n = Int(UserDefaults.standard.string(forKey: "DVHUB_MARKET_DAY") ?? ""), keys.indices.contains(n), !debugDayApplied {
                debugDayApplied = true
                selectedKey = keys[n]
                return
            }
            #endif
            if !keys.contains(selectedKey), let first = keys.first { selectedKey = first }
        }
    }

    // MARK: Daten

    /// Was von der Anlage kommt, gehört zu genau dieser Anlage und ihrem Verbindungsstand.
    private struct BoxKey: Equatable { let system: String?; let online: Bool? }

    private var systemID: String? { controller?.credentials.id }
    /// Fach der gewählten Anlage („“ = keine gekoppelt).
    private var systemKey: String { systemID ?? "" }
    private var boxPrices: [PricePoint] { boxPricesBySystem[systemKey] ?? [] }
    private var boxLoaded: Bool { boxPricesBySystem[systemKey] != nil }
    private var energy: MarketEnergy { controller?.energy ?? MarketEnergy() }

    /// Beide Wege zum Aktualisieren (Knopf und Herunterziehen) laden alles neu.
    private func refreshAll() async {
        await market.refresh(force: true)
        await controller?.refreshEnergy(maxAge: 0)
        await loadBoxPrices()
        await loadImportOutlook()
    }

    /// Heute, morgen (sobald fest) und die Prognosetage (Aufbau im Paket, dort getestet).
    private var days: [MarketDay] {
        MarketDay.build(today: market.today, tomorrow: market.tomorrow, prices: { market.prices(on: $0) }, outlook: market.outlook)
    }

    private var currentPoint: PricePoint? { market.currentPrice ?? PriceSeries.current(boxPrices) }

    /// Warum (noch) kein Bezugstarif im Diagramm steht — nil, wenn er da ist.
    private var tariffState: String? {
        if boxPrices.contains(where: { $0.importCtKwh != nil }) { return nil }
        guard let controller else { return String(localized: "Den Bezugstarif zeigt das Diagramm, sobald eine Anlage gekoppelt ist.") }
        if !controller.isOnline { return String(localized: "Der Bezugstarif kommt von der Anlage – sie ist gerade nicht verbunden.") }
        return boxLoaded ? String(localized: "Kein Bezugstarif eingerichtet. Das geht nur in DVhub unter „Strompreise“.") : nil
    }

    /// Warum (noch) keine Energiemengen im Diagramm stehen — nil, wenn sie da sind oder noch laden.
    private var energyState: String? {
        if energy.key == MarketTime.key(Date()), EnergyDay.hasFlows(energy.slots) { return nil }
        guard let controller else { return String(localized: "Die Energiemengen zeigt das Diagramm, sobald eine Anlage gekoppelt ist.") }
        if !controller.isOnline { return String(localized: "Die Energiemengen kommen von der Anlage – sie ist gerade nicht verbunden.") }
        if let e = energy.error { return e }
        return energy.key == MarketTime.key(Date()) ? String(localized: "Für heute liegen noch keine Energiemengen vor.") : nil
    }

    /// Bezugspreis-Prognose der Box. Ältere DVhub-Versionen antworten mit 403:
    /// Dann bleibt die Prognosekarte, wie sie ist — ohne Fehlermeldung.
    private func loadImportOutlook() async {
        guard let controller, controller.isOnline else { return }
        let system = controller.credentials.id
        guard let r = try? await controller.request("GET", "/api/price/outlook"), !Task.isCancelled else { return }
        // Eine kurze Störung lässt die letzte Prognose stehen; ein 403 entfernt sie.
        if r.status == 200 || r.status == 403 { outlookBySystem[system] = ImportOutlook.from(status: r.status, body: r.body) }
    }

    /// Eigener Bezugspreis je Viertelstunde aus der Box (Tarif aus DVhub).
    private func loadBoxPrices() async {
        guard let controller, controller.isOnline else { return }
        let system = controller.credentials.id
        guard let r = try? await controller.request("GET", "/api/status"), r.status == 200 else { return }
        boxPricesBySystem[system] = PriceSeries.from(status: r.body)
    }
}

/// Energiemengen eines Börsentags, wie sie zuletzt von der Box kamen.
struct MarketEnergy: Equatable {
    /// Tag (YYYY-MM-DD, deutsche Zeit), zu dem `slots` gehören; nil = noch nichts geladen.
    var key: String?
    var slots: [EnergySlot] = []
    var error: String?
    /// Erzeugt und verbraucht an diesem Tag, dieselben Zahlen wie in der Historie.
    var pvKwh: Double?
    var loadKwh: Double?
}

// MARK: - Farben und Texte

enum MarketStyle {
    static func color(_ c: PriceClass?) -> Color {
        switch c {
        case .cheap: return Brand.green
        case .expensive: return Brand.red
        case .normal: return Brand.yellow
        case nil: return Brand.dim
        }
    }

    /// Farbe nach Lage im üblichen Bereich: grün (unten) über gelb zu rot (oben).
    static func color(zone z: PriceBandZone?) -> Color {
        switch z {
        case .below: return Brand.green
        case .low: return Brand.lime
        case .middle: return Brand.yellow
        case .high: return Brand.orange
        case .above: return Brand.red
        case nil: return Brand.dim
        }
    }

    /// Lage in Worten — eine Darstellung, keine zweite Einstufung.
    static func zoneText(_ z: PriceBandZone?) -> String {
        switch z {
        case .below: return String(localized: "unter dem üblichen Bereich")
        case .low: return String(localized: "nahe günstig")
        case .middle: return String(localized: "mittig")
        case .high: return String(localized: "nahe teuer")
        case .above: return String(localized: "über dem üblichen Bereich")
        case nil: return " "
        }
    }

    /// Lage mit Zahl: „nahe günstig · 8 %“ (0 % = untere, 100 % = obere Schwelle).
    /// Außerhalb des Bereichs sagt der Text schon alles; `short` für die schmale Tageskarte.
    static func zoneDetail(_ d: MarketDay, short: Bool = false) -> String {
        guard let z = d.zone, let p = d.position else { return " " }
        if z == .below { return short ? String(localized: "unter dem Üblichen") : zoneText(z) }
        if z == .above { return short ? String(localized: "über dem Üblichen") : zoneText(z) }
        return "\(zoneText(z)) · \(pct(p))"
    }

    /// Herkunft und Einstufung: „Börse · günstig“, „Prognose · normal“.
    static func classLine(_ d: MarketDay) -> String {
        let source = d.isFixed ? String(localized: "Börse") : String(localized: "Prognose")
        guard let c = d.priceClass else { return source }
        return "\(source) · \(c.title)"
    }

    static func icon(_ c: PriceClass?) -> String {
        switch c {
        case .cheap: return "arrow.down.circle.fill"
        case .expensive: return "exclamationmark.triangle.fill"
        default: return "equal.circle.fill"
        }
    }

    static func weekday(_ d: Date) -> String {
        let cal = MarketTime.calendar
        if cal.isDateInToday(d) { return String(localized: "Heute") }
        if cal.isDateInTomorrow(d) { return String(localized: "Morgen") }
        var f = Date.FormatStyle.dateTime.weekday(.abbreviated).locale(Format.locale)
        f.timeZone = MarketTime.zone
        return d.formatted(f)
    }

    static func dayMonth(_ d: Date) -> String {
        var f = Date.FormatStyle.dateTime.day().month(.twoDigits).locale(Format.locale)
        f.timeZone = MarketTime.zone
        return d.formatted(f)
    }

    static func longDay(_ d: Date) -> String {
        var f = Date.FormatStyle.dateTime.weekday(.wide).day().month(.wide).locale(Format.locale)
        f.timeZone = MarketTime.zone
        return d.formatted(f)
    }

    static func hour(_ d: Date) -> String {
        var f = Date.FormatStyle.dateTime.hour(.twoDigits(amPM: .omitted)).minute(.twoDigits).locale(Format.locale)
        f.timeZone = MarketTime.zone
        return d.formatted(f)
    }

    static func range(_ a: Date, _ b: Date) -> String { "\(hour(a))–\(hour(b))" }

    static func ct1(_ v: Double?) -> String {
        guard let v, v.isFinite else { return "–" }
        return v.formatted(.number.precision(.fractionLength(1)).locale(Format.locale))
    }

    /// Leistung ohne Einheit, eine Nachkommastelle; unter 10 W „0“ statt „0,0“.
    static func kw1(_ v: Double?) -> String {
        guard let v, v.isFinite else { return "–" }
        return abs(v) < 0.05 ? "0" : abs(v).formatted(.number.precision(.fractionLength(1)).locale(Format.locale))
    }

    static func pct(_ v: Double?) -> String {
        guard let v, v.isFinite else { return "–" }
        return v.formatted(.percent.precision(.fractionLength(0)).locale(Format.locale))
    }
}

/// Stundenachse in deutscher Zeit.
func MarketHourAxis(everyHours: Int = 6) -> some AxisContent {
    AxisMarks(values: .stride(by: .hour, count: everyHours, calendar: MarketTime.calendar)) { value in
        AxisGridLine().foregroundStyle(Brand.hairline)
        if let d = value.as(Date.self) {
            AxisValueLabel {
                Text(String(format: "%02d", MarketTime.calendar.component(.hour, from: d)))
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(Brand.text2)
            }
        }
    }
}

/// `labelWidth`: feste Breite der Beschriftung — zwei Diagramme untereinander
/// bekommen so dieselbe Zeichenfläche, ihre Zeitachsen liegen genau übereinander.
/// `magnitude`: Beträge zeigen (unter der Nulllinie liegt eine Menge, kein Minus).
func CtAxis(labelWidth: CGFloat? = nil, magnitude: Bool = false) -> some AxisContent {
    AxisMarks(position: .leading, values: .automatic(desiredCount: 4)) { value in
        AxisGridLine().foregroundStyle(Brand.hairline)
        AxisValueLabel {
            if let v = value.as(Double.self) {
                Text((magnitude ? abs(v) : v).formatted(.number.precision(.fractionLength(0)).locale(Format.locale)))
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(Brand.dim)
                    .lineLimit(1)
                    .minimumScaleFactor(0.6)
                    .frame(width: labelWidth, alignment: .trailing)
            }
        }
    }
}

// MARK: - Tagesleiste

private struct DayStrip: View {
    let days: [MarketDay]
    @Binding var selected: String
    let outlook: ResidualOutlook?
    /// Breite der Seite (Spaltenwahl von AuroraPage).
    let width: CGFloat
    /// Kachelbreite wächst mit der Schriftgröße mit.
    @ScaledMetric(relativeTo: .title2) private var tileWidth: CGFloat = 118
    @Environment(\.dynamicTypeSize) private var typeSize

    /// Alle Tage nebeneinander nur, wenn jede Kachel ihre volle Breite bekommt —
    /// sonst rollt die Leiste (schmaler würden die Texte abgeschnitten).
    private var wide: Bool {
        let n = CGFloat(max(1, days.count))
        return typeSize.pageWidth(width) - 32 >= n * tileWidth + (n - 1) * 10
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            SectionTitle(text: "Die nächsten Tage")
            if wide {
                HStack(spacing: 10) { ForEach(days) { tile($0).frame(maxWidth: .infinity) } }
            } else {
                ScrollViewReader { proxy in
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 10) { ForEach(days) { tile($0).frame(width: tileWidth).id($0.key) } }
                            .scrollTargetLayout()
                    }
                    .scrollTargetBehavior(.viewAligned)
                    // Die Leiste endet an derselben Kante wie die Karten darunter: Zugeklappt liegen rechts daneben die
                    // Leiste des Systems und ihre Knöpfe. Der weiche Rand zeigt, dass es weitergeht.
                    .mask {
                        HStack(spacing: 0) {
                            Rectangle()
                            LinearGradient(colors: [.black, .clear], startPoint: .leading, endPoint: .trailing).frame(width: 14)
                        }
                    }
                    .accessibilityIdentifier("dayStrip")
                    .onChange(of: selected) { _, k in withAnimation { proxy.scrollTo(k, anchor: .center) } }
                }
            }
        }
    }

    private func tile(_ d: MarketDay) -> some View {
        let isSel = d.key == selected
        let tint = MarketStyle.color(zone: d.zone)
        let shape = RoundedRectangle(cornerRadius: 18, style: .continuous)
        return Button { withAnimation(.snappy) { selected = d.key } } label: {
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .top) {
                    VStack(alignment: .leading, spacing: 0) {
                        Text(MarketStyle.weekday(d.date)).font(.subheadline.weight(.bold)).foregroundStyle(Brand.text)
                            .lineLimit(1).minimumScaleFactor(0.7)
                        Text(MarketStyle.dayMonth(d.date)).font(.caption2.monospacedDigit()).foregroundStyle(Brand.dim)
                    }
                    Spacer(minLength: 2)
                    Ampel(priceClass: d.priceClass, zone: d.zone)
                }
                HStack(alignment: .firstTextBaseline, spacing: 3) {
                    Text(MarketStyle.ct1(d.meanCt))
                        .font(.system(.title2, design: .rounded).weight(.bold)).monospacedDigit()
                        .foregroundStyle(Brand.text)
                    Text("ct").font(.caption2).foregroundStyle(Brand.text2)
                }
                .lineLimit(1).minimumScaleFactor(0.7)
                if let r = d.rangeCt {
                    Text("\(MarketStyle.ct1(r.0))–\(MarketStyle.ct1(r.1))").font(.caption2.monospacedDigit()).foregroundStyle(Brand.text2)
                        .lineLimit(1).minimumScaleFactor(0.7)
                }
                PositionScale(position: d.position)
                DaySpark(hours: outlook?.hours(on: d.key) ?? [], slots: d.slots, tint: tint)
                    .frame(height: 20)
                VStack(alignment: .leading, spacing: 0) {
                    // Herkunft und Einstufung in der Farbe der Lage, darunter die Lage selbst.
                    Text(MarketStyle.classLine(d)).foregroundStyle(d.priceClass == nil ? Brand.text2 : tint)
                    Text(MarketStyle.zoneDetail(d, short: true)).foregroundStyle(Brand.text2)
                }
                .font(.caption2.weight(.semibold))
                .lineLimit(1).minimumScaleFactor(0.6)
            }
            .padding(10)
            .background(shape.fill(.ultraThinMaterial))
            .background(shape.fill(tint.opacity(isSel ? 0.24 : 0.10)))
            // Prognose gestrichelt: Sie ist eine Schätzung, kein Börsenpreis.
            .overlay(shape.strokeBorder(isSel ? tint : tint.opacity(d.zone == nil ? 0 : 0.35),
                                        style: StrokeStyle(lineWidth: isSel ? 2 : 1, dash: d.isFixed ? [] : [5, 3])))
            .overlay { if !isSel, d.zone == nil { shape.strokeBorder(Brand.border, style: StrokeStyle(lineWidth: 1, dash: d.isFixed ? [] : [5, 3])) } }
        }
        .buttonStyle(CardButtonStyle())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(a11y(d))
        .accessibilityAddTraits(isSel ? [.isSelected, .isButton] : .isButton)
        .accessibilityIdentifier("marketDay.\(d.key)")
    }

    private func a11y(_ d: MarketDay) -> String {
        let day = MarketStyle.longDay(d.date), mean = Format.ct(d.meanCt)
        var s = d.isFixed ? String(localized: "\(day), Börsenpreis im Mittel \(mean)") : String(localized: "\(day), Prognose im Mittel \(mean)")
        if let r = d.rangeCt { s += String(localized: ", Spanne \(Format.ct(r.0)) bis \(Format.ct(r.1))") }
        if let c = d.priceClass { s += String(localized: ", Einstufung \(c.title)") }
        if d.zone != nil { s += ", \(MarketStyle.zoneText(d.zone))" }
        return s
    }
}

/// Ampel: günstig (grün), normal (gelb), teuer (rot) — das Licht der Einstufung
/// leuchtet. Liegt ein normaler Tag nahe an einer Schwelle, glimmt das
/// Nachbarlicht mit: gelb mit grün = normal, nahe günstig.
struct Ampel: View {
    let priceClass: PriceClass?
    var zone: PriceBandZone? = nil

    /// Wohin der Tag neigt, ohne so eingestuft zu sein.
    private var leaning: PriceClass? {
        guard priceClass == .normal else { return nil }
        switch zone {
        case .low, .below: return .cheap
        case .high, .above: return .expensive
        default: return nil
        }
    }

    var body: some View {
        VStack(spacing: 3) {
            light(.expensive, Brand.red)
            light(.normal, Brand.yellow)
            light(.cheap, Brand.green)
        }
        .padding(.horizontal, 4)
        .padding(.vertical, 4)
        .background(Brand.bg0.opacity(0.55), in: Capsule())
        .overlay(Capsule().strokeBorder(Brand.border, lineWidth: 1))
        .accessibilityHidden(true)
    }

    private func light(_ c: PriceClass, _ color: Color) -> some View {
        let on = priceClass == c
        let glow = leaning == c
        return Circle()
            .fill(on ? color : color.opacity(glow ? 0.6 : 0.14))
            .frame(width: 9, height: 9)
            .shadow(color: on ? color.opacity(0.9) : (glow ? color.opacity(0.5) : .clear), radius: on ? 4 : 2)
    }
}

/// Lage des Tagesmittels zwischen den Schwellen der Einstufung: links günstig
/// (unter P20), rechts teuer (über P80), dazwischen der übliche Bereich.
private struct PositionScale: View {
    let position: Double?

    var body: some View {
        GeometryReader { g in
            // Ein Fünftel Rand je Seite für Werte außerhalb des Bereichs.
            let p = max(-0.25, min(1.25, position ?? 0.5))
            let x = CGFloat((p + 0.25) / 1.5) * g.size.width
            ZStack(alignment: .leading) {
                Capsule().fill(LinearGradient(stops: [
                    .init(color: Brand.green, location: 0), .init(color: Brand.green, location: 0.16),
                    .init(color: Brand.yellow, location: 0.5),
                    .init(color: Brand.red, location: 0.84), .init(color: Brand.red, location: 1),
                ], startPoint: .leading, endPoint: .trailing))
                .opacity(position == nil ? 0.2 : 0.9)
                .frame(height: 6)
                // Marken für P20 und P80.
                Rectangle().fill(Brand.bg0).frame(width: 1.5, height: 11).offset(x: g.size.width / 6)
                Rectangle().fill(Brand.bg0).frame(width: 1.5, height: 11).offset(x: g.size.width * 5 / 6)
                if position != nil {
                    Circle().fill(Brand.text).frame(width: 11, height: 11)
                        .overlay(Circle().strokeBorder(Brand.bg0, lineWidth: 2))
                        .offset(x: min(g.size.width - 11, max(0, x - 5.5)))
                }
            }
            .frame(height: 11)
        }
        .frame(height: 11)
        .accessibilityHidden(true)
    }
}

/// Stündlicher Verlauf als Mini-Balken; die vier günstigsten (grün) und
/// teuersten (rot) Stunden sind markiert — ▼/▲ der Webseite.
private struct DaySpark: View {
    let hours: [ResidualOutlook.Hour]
    let slots: [PricePoint]
    let tint: Color

    var body: some View {
        // Feste Tage: die Börsenpreise selbst, nie die Prognose für denselben Tag.
        let values: [Double] = !slots.isEmpty ? hourly(slots) : hours.compactMap(\.ct)
        Canvas { ctx, size in
            guard values.count > 1, let lo = values.min(), let hi = values.max() else { return }
            let span = max(0.0001, hi - lo)
            let order = values.enumerated().sorted { $0.element < $1.element }.map(\.offset)
            let cheap = Set(order.prefix(4)), dear = Set(order.suffix(4))
            let w = size.width / CGFloat(values.count)
            for (i, v) in values.enumerated() {
                let h = max(2, CGFloat((v - lo) / span) * (size.height - 2) + 2)
                let rect = CGRect(x: CGFloat(i) * w + 0.5, y: size.height - h, width: max(1, w - 1), height: h)
                let c = cheap.contains(i) ? Brand.green : (dear.contains(i) ? Brand.red : tint.opacity(0.45))
                ctx.fill(Path(roundedRect: rect, cornerRadius: 1), with: .color(c))
            }
        }
        .accessibilityHidden(true)
    }

    private func hourly(_ s: [PricePoint]) -> [Double] {
        var byHour: [Int: [Double]] = [:]
        for p in s { byHour[MarketTime.calendar.component(.hour, from: p.start), default: []].append(p.ctKwh) }
        return byHour.keys.sorted().map { k in byHour[k]!.reduce(0, +) / Double(byHour[k]!.count) }
    }
}

// MARK: - Einspeisung und Bezug (heute / morgen)

/// Feste Viertelstunden eines Börsentags: Balken = Einspeisung (Börsenpreis),
/// Linie = eigener Bezugstarif. Zum Ablesen und Auswerten.
private struct ExchangeCard: View {
    let days: [MarketDay]
    /// Preise der Box mit dem eigenen Bezugstarif je Slot.
    let box: [PricePoint]
    let now: PricePoint?
    /// Hinweis, warum kein Bezugstarif da ist (nil = vorhanden oder noch unklar).
    let tariffState: String?
    /// Energiemengen von heute; für andere Tage gibt es (noch) keine.
    let energy: MarketEnergy
    /// Hinweis, warum keine Energiemengen da sind (nil = vorhanden oder noch unklar).
    let energyState: String?
    @Binding var selectedKey: String
    @State private var shownKey: String?
    @State private var selection: Date?

    @Environment(\.dynamicTypeSize) private var typeSize

    private var day: MarketDay? { days.first { $0.key == shownKey } ?? days.first }

    var body: some View {
        GlassCard(tint: Brand.blue) {
            VStack(alignment: .leading, spacing: 10) {
                ViewThatFits(in: .horizontal) {
                    HStack { title; Spacer(); dayPicker }
                    VStack(alignment: .leading, spacing: 8) { title; dayPicker }
                }
                if let d = day {
                    let points = Tariff.points(market: d.slots, box: box)
                    nowLine(points)
                    let slots = slots(d)
                    PriceEnergyReadout(points: points, energy: slots, selection: selection)
                    VStack(spacing: 2) {
                        AxisUnits(showsEnergy: !slots.isEmpty)
                        PriceEnergyChart(points: points, energy: slots, domain: d.date...MarketTime.dayEnd(d.date), selection: $selection)
                            .frame(height: 260)
                            .accessibilityIdentifier("priceChart")
                    }
                    legend(points, hasEnergy: !slots.isEmpty)
                    energySection(d)
                    stats(d, points)
                } else {
                    Text("Noch keine Börsenpreise geladen.").font(.footnote).foregroundStyle(Brand.text2)
                }
            }
        }
        // Tageskarte gewählt: fester Tag → hier zeigen.
        .onChange(of: selectedKey, initial: true) { _, k in
            if days.contains(where: { $0.key == k }) { shownKey = k; selection = nil }
        }
    }

    private var title: some View { Eyebrow(text: "Einspeisung und Bezug", icon: "arrow.up.arrow.down", tint: Brand.blue) }

    @ViewBuilder private var dayPicker: some View {
        if days.count > 1 {
            Picker("Tag", selection: Binding(get: { day?.key ?? "" }, set: { shownKey = $0; selectedKey = $0 })) {
                ForEach(days) { Text(MarketStyle.weekday($0.date)).tag($0.key) }
            }
            .pickerStyle(.segmented)
            .frame(maxWidth: 190)
        } else if let d = day {
            Text("\(MarketStyle.weekday(d.date)) \(MarketStyle.dayMonth(d.date))").font(.caption.monospacedDigit()).foregroundStyle(Brand.text2)
        }
    }

    /// Was gerade gilt — bewusst klein: Der Verlauf darunter sagt mehr als die eine Zahl.
    @ViewBuilder
    private func nowLine(_ points: [TariffPoint]) -> some View {
        if let now {
            let importNow = (PriceSeries.current(box)?.importCtKwh) ?? points.first { $0.contains(Date()) }?.importCt
            // Bedienungshilfen-Größen: untereinander und umbrechend, sonst endet die Zeile in „…“.
            let large = typeSize.isAccessibilitySize
            let row = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2)) : AnyLayout(HStackLayout(spacing: 4))
            row {
                Text("Gerade gilt:")
                // Zahl und Einheit bleiben in einer Zeile beisammen.
                HStack(alignment: .firstTextBaseline, spacing: 4) {
                    Text(verbatim: MarketStyle.ct1(now.ctKwh)).accessibilityIdentifier("marketNowPrice")
                    Text(importNow.map { String(localized: "ct Einspeisung · \(MarketStyle.ct1($0)) ct Bezug") } ?? String(localized: "ct/kWh an der Börse"))
                }
            }
            .font(.caption.monospacedDigit())
            .foregroundStyle(Brand.text2)
            .lineLimit(large ? nil : 1)
            .minimumScaleFactor(0.7)
            .accessibilityElement(children: .combine)
        }
    }

    @ViewBuilder
    private func legend(_ points: [TariffPoint], hasEnergy: Bool) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text("Börse: so viel bringt die Einspeisung. Bezug: dein Tarif, brutto.")
            if hasEnergy { Text("Balken über der Nulllinie: woher der Strom kam. Darunter: wohin er ging.") }
            if !points.contains(where: { $0.importCt != nil }), let tariffState { Text(tariffState) }
        }
        .font(.caption2)
        .foregroundStyle(Brand.text2)
        .accessibilityIdentifier("tariffLegend")
    }

    // MARK: Energie des Tages

    /// Energie gibt es nur für heute; sie wird gemessen, nicht vorhergesagt.
    private func slots(_ d: MarketDay) -> [EnergySlot] {
        d.key == MarketTime.key(Date()) && energy.key == d.key && EnergyDay.hasFlows(energy.slots) ? energy.slots : []
    }

    @ViewBuilder
    private func energySection(_ d: MarketDay) -> some View {
        let slots = slots(d)
        if !slots.isEmpty {
            let t = EnergyDay.totals(slots)
            RowStack {
                ValueRow(label: "Solar erzeugt", value: Format.energy(t.solarKwh))
                ValueRow(label: "Haus verbraucht", value: Format.energy(t.homeKwh))
                ValueRow(label: "Aus dem Netz bezogen", value: Format.energy(t.importKwh))
                ValueRow(label: "Ins Netz eingespeist", value: Format.energy(t.exportKwh))
            }
            .accessibilityIdentifier("energyTotals")
        } else if d.key != MarketTime.key(Date()) {
            Text("Energiemengen werden gemessen, nicht vorhergesagt – für diesen Tag gibt es noch keine.")
                .font(.caption2).foregroundStyle(Brand.text2).accessibilityIdentifier("energyState")
        } else if let energyState {
            Text(energyState).font(.caption2).foregroundStyle(Brand.text2).accessibilityIdentifier("energyState")
        }
    }

    /// Einstufung des Börsentags: Tagesmittel gegen den üblichen Bereich der letzten vier Wochen.
    private func classRow(_ d: MarketDay) -> ValueRow? {
        guard let c = d.priceClass, let p20 = d.p20Ct, let p80 = d.p80Ct else { return nil }
        return ValueRow(label: "Einstufung des Tagesmittels", value: c.title, tint: MarketStyle.color(zone: d.zone),
                        hint: String(localized: "\(MarketStyle.zoneDetail(d)) · üblich \(MarketStyle.ct1(p20))–\(MarketStyle.ct1(p80)) ct"))
    }

    @ViewBuilder
    private func stats(_ d: MarketDay, _ points: [TariffPoint]) -> some View {
        if let t = Tariff.stats(points) {
            RowStack {
                ValueRow(label: "Einspeisung im Mittel", value: Format.ct(t.meanExportCt), tint: Brand.priceUp)
                ValueRow(label: "Bezug im Mittel", value: Format.ct(t.meanImportCt), tint: Brand.orange)
                ValueRow(label: "Spanne im Mittel", value: Format.ct(t.meanSpreadCt),
                         hint: String(localized: "kleinste \(MarketStyle.ct1(t.minSpread.spreadCt)) ct um \(MarketStyle.hour(t.minSpread.start)) · größte \(MarketStyle.ct1(t.maxSpread.spreadCt)) ct um \(MarketStyle.hour(t.maxSpread.start))"))
            }
            .accessibilityIdentifier("tariffStats")
            Text("Börsenpreise im Einzelnen").font(.caption.weight(.bold)).foregroundStyle(Brand.text).padding(.top, 2)
        }
        if d.slotsAreFallback {
            // Ersatz-Stunden aus der Prognose-Antwort: Tageswerte des Servers zeigen,
            // nicht aus (womöglich lückenhaften) Stunden neu rechnen.
            RowStack {
                if let r = d.rangeCt { ValueRow(label: "Tief", value: Format.ct(r.0), tint: Brand.green) }
                if let m = d.meanCt { ValueRow(label: "Mittel", value: Format.ct(m)) }
                if let r = d.rangeCt { ValueRow(label: "Hoch", value: Format.ct(r.1), tint: Brand.orange) }
                if let row = classRow(d) { row }
            }
            if d.slotsIncomplete {
                Text("Für diesen Tag liegen noch nicht alle Stunden vor.").font(.caption).foregroundStyle(Brand.dim)
            }
        } else if let s = PriceSeries.stats(d.slots) {
            let cheap = OnlinePrices.window(d.slots, hours: 3, cheapest: true)
            let dear = OnlinePrices.window(d.slots, hours: 3, cheapest: false)
            RowStack {
                ValueRow(label: "Tief", value: "\(Format.ct(s.min.ctKwh)) · \(MarketStyle.hour(s.min.start))", tint: Brand.green)
                ValueRow(label: "Mittel", value: Format.ct(s.average))
                ValueRow(label: "Hoch", value: "\(Format.ct(s.max.ctKwh)) · \(MarketStyle.hour(s.max.start))", tint: Brand.orange)
                if let cheap {
                    ValueRow(label: "Günstigste 3 Stunden", value: String(localized: "\(MarketStyle.range(cheap.start, cheap.end)) · ⌀ \(MarketStyle.ct1(cheap.averageCt)) ct"), tint: Brand.green)
                }
                if let dear {
                    ValueRow(label: "Teuerste 3 Stunden", value: String(localized: "\(MarketStyle.range(dear.start, dear.end)) · ⌀ \(MarketStyle.ct1(dear.averageCt)) ct"), tint: Brand.orange)
                }
                if s.negativeSlots > 0 {
                    let step = d.slots.first.map { $0.end.timeIntervalSince($0.start) } ?? 900
                    ValueRow(label: "Negative Preise", value: Format.hours(Double(s.negativeSlots) * step / 3600), tint: Brand.red)
                }
                if let row = classRow(d) { row }
            }
        }
    }
}

// MARK: - Preisprognose der nächsten Tage

/// Prognose je Stunde mit Band (10–90 %) über die Prognosetage.
private struct ForecastCard: View {
    let days: [MarketDay]
    let hours: [ResidualOutlook.Hour]
    /// Prognose des eigenen Bezugspreises; nil = diese Anlage liefert keine.
    let importOutlook: ImportOutlook?
    /// Feste Preise haben Vorrang vor der Prognose.
    let fixedPrices: [PricePoint]
    @Binding var selectedKey: String
    let wide: Bool
    @State private var selection: Date?

    /// Nur der Zeitraum, den die Karte zeigt.
    private var importRuns: [[ImportOutlook.Slot]] {
        guard let from = days.first?.date, let last = days.last?.date else { return [] }
        let end = MarketTime.dayEnd(last)
        return (importOutlook?.runs(excluding: fixedPrices) ?? []).map { $0.filter { $0.start >= from && $0.start < end } }.filter { !$0.isEmpty }
    }

    private var forecast: [ResidualOutlook.Hour] {
        guard let from = days.first?.date else { return [] }
        return hours.filter { $0.band != nil && $0.start >= from }
    }

    private var selectedDay: MarketDay? { days.first { $0.key == selectedKey } }

    var body: some View {
        GlassCard(tint: Brand.cyan) {
            VStack(alignment: .leading, spacing: 10) {
                Eyebrow(text: "Preisprognose · nächste Tage", icon: "scope", tint: Brand.cyan)
                HStack(spacing: 4) {
                    RoundedRectangle(cornerRadius: 2).fill(Brand.cyan.opacity(0.35)).frame(width: 12, height: 8)
                        .overlay { Rectangle().fill(Brand.cyan).frame(height: 2) }
                    Text("Börse: Mitte und Band 10–90 %").font(.caption2).foregroundStyle(Brand.text2)
                }
                .accessibilityHidden(true)
                readout
                chart.frame(height: wide ? 240 : 200)
                importState
                if let d = selectedDay, let f = d.forecast {
                    Hairline()
                    Text(MarketStyle.longDay(d.date)).font(.caption.weight(.bold)).foregroundStyle(Brand.text)
                    RowStack {
                        ValueRow(label: "Erwartetes Tagesmittel", value: Format.ct(f.band.p50), tint: Brand.cyan)
                        ValueRow(label: "Spanne (10–90 %)", value: String(localized: "\(MarketStyle.ct1(f.band.p10))–\(MarketStyle.ct1(f.band.p90)) ct"))
                        if let lo = f.minHourCt, let hi = f.maxHourCt {
                            ValueRow(label: "Günstigste / teuerste Stunde", value: String(localized: "\(MarketStyle.ct1(lo)) / \(MarketStyle.ct1(hi)) ct"))
                        }
                        ValueRow(label: "Einstufung", value: f.priceClass?.title ?? "–", tint: MarketStyle.color(zone: d.zone),
                                 hint: d.zone == nil ? nil : MarketStyle.zoneDetail(d))
                        if let p20 = f.p20Ct, let p80 = f.p80Ct {
                            ValueRow(label: "Üblicher Bereich", value: String(localized: "\(MarketStyle.ct1(p20))–\(MarketStyle.ct1(p80)) ct"), hint: String(localized: "Tagesmittel der letzten vier Wochen"))
                        }
                    }
                }
            }
        }
    }

    /// Achse wie im Diagramm darüber, passend zu Börse und Bezugspreis samt Spanne.
    private var priceAxis: DualAxis? {
        let own = importRuns.joined().flatMap { [$0.ct, $0.band?.low, $0.band?.high].compactMap { $0 } }
        let all = forecast.flatMap { h in h.band.map { [$0.p10, $0.p90] } ?? [] } + own
        guard let low = all.min(), let high = all.max() else { return nil }
        return DualAxis.fit(ct: min(0, low)...max(0, high), kw: nil, maxSteps: 7)
    }

    /// Stand und Zustand der Bezugspreis-Prognose; ohne Freigabe (403) nichts.
    @ViewBuilder private var importState: some View {
        if let o = importOutlook {
            VStack(alignment: .leading, spacing: 4) {
                if !importRuns.isEmpty {
                    HStack(spacing: 6) {
                        LineSample(color: Brand.pink, dash: [5, 3])
                        Text("Bezugspreis-Prognose (dein Tarif, brutto), blass: Spanne 10–90 %")
                    }
                    if let at = selection, let s = importRuns.joined().first(where: { at >= $0.start && at < $0.end }) {
                        Text("Prognose Bezug \(MarketStyle.range(s.start, s.end)): \(Format.ct(s.ct))\(s.band.map { String(localized: " (Spanne \(MarketStyle.ct1($0.low))–\(MarketStyle.ct1($0.high)) ct)") } ?? "")")
                            .foregroundStyle(Brand.text).monospacedDigit()
                    }
                    if let at = o.issuedAt { Text("Prognose, Stand \(Format.dateTime(at))") }
                    if o.status == .cached { Text("Gespeicherte Prognose, eine neue ist gerade nicht abrufbar.") }
                } else if let since = o.unavailableSince {
                    Text("Bezugspreis-Prognose nicht verfügbar seit \(Format.dateTime(since)).")
                } else {
                    Text("Bezugspreis-Prognose nicht verfügbar.")
                }
            }
            .font(.caption2)
            .foregroundStyle(Brand.text2)
            .accessibilityElement(children: .combine)
            .accessibilityIdentifier("importOutlookState")
        }
    }

    private var readout: some View {
        HStack(alignment: .firstTextBaseline) {
            if let selection, let h = forecast.last(where: { $0.start <= selection }), let b = h.band {
                Text("\(MarketStyle.weekday(h.start)) \(MarketStyle.hour(h.start))").foregroundStyle(Brand.text2)
                Spacer()
                Text("\(MarketStyle.ct1(b.p10))–\(MarketStyle.ct1(b.p90))").font(.caption).foregroundStyle(Brand.dim)
                Text(Format.ct(b.p50)).font(.system(.title3, design: .rounded).weight(.bold)).foregroundStyle(Brand.cyan)
            } else {
                Text("Antippen zeigt die Stunde.").foregroundStyle(Brand.text2)
                Spacer()
            }
        }
        .font(.subheadline.monospacedDigit())
        .lineLimit(1)
        .minimumScaleFactor(0.7)
        .frame(minHeight: 26)
        .accessibilityElement(children: .combine)
    }

    private var chart: some View {
        let start = days.first?.date ?? MarketTime.startOfDay(Date())
        let end = MarketTime.dayEnd(days.last?.date ?? start)
        return Chart {
            if let d = selectedDay {
                RectangleMark(xStart: .value("a", d.date), xEnd: .value("b", MarketTime.dayEnd(d.date)))
                    .foregroundStyle(Brand.text.opacity(0.07))
            }
            ForEach(forecast) { h in
                if let b = h.band {
                    AreaMark(x: .value("Zeit", h.start), yStart: .value("P10", b.p10), yEnd: .value("P90", b.p90))
                        .interpolationMethod(.monotone)
                        .foregroundStyle(Brand.cyan.opacity(0.22))
                    LineMark(x: .value("Zeit", h.start), y: .value("ct/kWh", b.p50))
                        .interpolationMethod(.monotone)
                        .foregroundStyle(Brand.cyan)
                        .lineStyle(StrokeStyle(lineWidth: 2.5))
                }
            }
            ForEach(Array(importRuns.enumerated()), id: \.offset) { i, run in
                ForEach(run) { s in
                    if let ct = s.ct {
                        LineMark(x: .value("Zeit", s.start), y: .value("ct/kWh", ct), series: .value("Reihe", "Bezug-\(i)"))
                            .interpolationMethod(.stepEnd).foregroundStyle(Brand.pink).lineStyle(StrokeStyle(lineWidth: 2, dash: [5, 3]))
                    }
                }
                // Spanne als zwei blasse Linien, wie im Web.
                ForEach(run.filter { $0.band != nil }) { s in
                    LineMark(x: .value("Zeit", s.start), y: .value("ct/kWh", s.band?.low ?? 0), series: .value("Reihe", "Bezug-unten-\(i)"))
                        .interpolationMethod(.stepEnd).foregroundStyle(Brand.pink.opacity(0.4)).lineStyle(StrokeStyle(lineWidth: 1))
                    LineMark(x: .value("Zeit", s.start), y: .value("ct/kWh", s.band?.high ?? 0), series: .value("Reihe", "Bezug-oben-\(i)"))
                        .interpolationMethod(.stepEnd).foregroundStyle(Brand.pink.opacity(0.4)).lineStyle(StrokeStyle(lineWidth: 1))
                }
            }
            if let selection {
                RuleMark(x: .value("Auswahl", selection)).foregroundStyle(Brand.text.opacity(0.6)).lineStyle(StrokeStyle(lineWidth: 1, dash: [3, 3]))
            }
        }
        .chartTouchSelection($selection, slots: forecast.map(\.start))
        .chartXScale(domain: start...end)
        .chartYScale(domain: priceAxis?.ctDomain ?? 0...10)
        .chartXAxis {
            AxisMarks(values: .stride(by: .day, calendar: MarketTime.calendar)) { value in
                AxisGridLine().foregroundStyle(Brand.border)
                if let d = value.as(Date.self) {
                    AxisValueLabel { Text(MarketStyle.weekday(d)).font(.caption2.weight(.bold)).foregroundStyle(Brand.text2) }
                }
            }
        }
        .chartYAxis {
            AxisMarks(position: .leading, values: priceAxis?.ctTicks ?? []) { value in
                AxisGridLine().foregroundStyle(Brand.hairline)
                AxisValueLabel {
                    if let v = value.as(Double.self) { Text(Format.number(v, digits: v == v.rounded() ? 0 : 1)).font(.caption2.monospacedDigit()).foregroundStyle(Brand.text2) }
                }
            }
        }
        .accessibilityLabel("Preisprognose je Stunde mit Bandbreite")
        .accessibilityChartDescriptor(TimeSeriesDescriptor(
            title: String(localized: "Preisprognose der nächsten Tage"),
            summary: ChartSummary.lowHigh(forecast.compactMap { h in h.band.map { (h.start, $0.p50) } }, format: Format.ct),
            yTitle: String(localized: "Cent je Kilowattstunde"),
            series: [
                .init(name: String(localized: "Mitte der Prognose"), points: forecast.compactMap { h in h.band.map { (h.start, $0.p50) } }),
                .init(name: String(localized: "Untere Grenze (10 %)"), points: forecast.compactMap { h in h.band.map { (h.start, $0.p10) } }),
                .init(name: String(localized: "Obere Grenze (90 %)"), points: forecast.compactMap { h in h.band.map { (h.start, $0.p90) } }),
            ],
            format: Format.ct))
        .accessibilityIdentifier("forecastChart")
    }
}
