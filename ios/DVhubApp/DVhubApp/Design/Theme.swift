// Theme.swift — Bausteine des Aurora-Designs: Glas-Karten, Überzeilen in
// Monospace-Versalien, große runde Ziffern, Pillen. Farben: Shared/Brand.swift.

import SwiftUI
import DVhubLink

// MARK: Karte

struct GlassCard<Content: View>: View {
    var tint: Color? = nil
    var padding: CGFloat = 16
    @ViewBuilder var content: Content

    var body: some View {
        content
            .padding(padding)
            .frame(maxWidth: .infinity, alignment: .topLeading)
            .background(CardBackground(tint: tint))
    }
}

struct CardBackground: View {
    var tint: Color? = nil
    var radius: CGFloat = 22
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: radius, style: .continuous)
        shape
            .fill(.ultraThinMaterial)
            .overlay(shape.fill(Brand.glass))
            .overlay(alignment: .topLeading) {
                // Farbiger Lichtschein in der Ecke — die Karte „gehört“ ihrer Energieart.
                if let tint {
                    shape.fill(RadialGradient(colors: [tint.opacity(scheme == .dark ? 0.20 : 0.12), .clear],
                                              center: .topLeading, startRadius: 0, endRadius: 180))
                }
            }
            .overlay(shape.strokeBorder(LinearGradient(colors: [(tint ?? Brand.cyan).opacity(0.45), Brand.border, Brand.hairline],
                                                       startPoint: .topLeading, endPoint: .bottomTrailing), lineWidth: 1))
            .shadow(color: .black.opacity(scheme == .dark ? 0.28 : 0.08), radius: 14, y: 8)
    }
}

/// Drückt sich leicht ein — für antippbare Karten.
struct CardButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? 0.97 : 1)
            .opacity(configuration.isPressed ? 0.85 : 1)
            .animation(.spring(response: 0.25, dampingFraction: 0.7), value: configuration.isPressed)
    }
}

// MARK: Text
//
// Beschriftungen nehmen wie SwiftUIs `Text` entweder ein Literal (Schlüssel im
// String-Katalog, wird übersetzt) oder einen fertigen String (bleibt, wie er ist).

/// Überzeile wie in der Weboberfläche: Monospace, Versalien, gesperrt.
struct Eyebrow: View {
    private let label: Text
    var icon: String? = nil
    var tint: Color = Brand.dim
    @Environment(\.dynamicTypeSize) private var typeSize

    init(text: LocalizedStringKey, icon: String? = nil, tint: Color = Brand.dim) {
        label = Text(text); self.icon = icon; self.tint = tint
    }

    @_disfavoredOverload
    init<S: StringProtocol>(text: S, icon: String? = nil, tint: Color = Brand.dim) {
        label = Text(text); self.icon = icon; self.tint = tint
    }

    var body: some View {
        HStack(spacing: 6) {
            if let icon { Image(systemName: icon).imageScale(.small) }
            label
                .textCase(.uppercase)
                .tracking(1.4)
                // Bedienungshilfen-Größen: umbrechen statt mit „…“ abschneiden.
                .lineLimit(typeSize.isAccessibilitySize ? nil : 1)
                .minimumScaleFactor(0.7)
                .fixedSize(horizontal: false, vertical: typeSize.isAccessibilitySize)
        }
        .font(.caption2.monospaced().weight(.semibold))
        .foregroundStyle(tint)
        .accessibilityElement(children: .combine)
        .accessibilityLabel(label)
    }
}

struct MetricValue: View {
    let value: String
    var style: Font.TextStyle = .title
    var color: Color = Brand.text
    var id: String? = nil

    var body: some View {
        Text(value)
            .font(.system(style, design: .rounded).weight(.semibold))
            .monospacedDigit()
            .foregroundStyle(color)
            .contentTransition(.numericText())
            .lineLimit(1)
            .minimumScaleFactor(0.55)
            .accessibilityIdentifier(id ?? "")
    }
}

struct Pill: View {
    private let label: Text
    var icon: String? = nil
    var tint: Color = Brand.cyan
    var filled = false

    init(text: LocalizedStringKey, icon: String? = nil, tint: Color = Brand.cyan, filled: Bool = false) {
        label = Text(text); self.icon = icon; self.tint = tint; self.filled = filled
    }

    @_disfavoredOverload
    init<S: StringProtocol>(text: S, icon: String? = nil, tint: Color = Brand.cyan, filled: Bool = false) {
        label = Text(text); self.icon = icon; self.tint = tint; self.filled = filled
    }

    var body: some View {
        HStack(spacing: 5) {
            if let icon { Image(systemName: icon).imageScale(.small) }
            label.lineLimit(1)
        }
        .font(.caption.weight(.semibold))
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .foregroundStyle(filled ? Brand.bg0 : tint)
        .background(Capsule().fill(filled ? AnyShapeStyle(tint) : AnyShapeStyle(tint.opacity(0.16))))
        .overlay(Capsule().strokeBorder(tint.opacity(filled ? 0 : 0.35), lineWidth: 1))
    }
}

/// Zeile „Bezeichnung … Wert“ in Detailansichten.
struct ValueRow: View {
    private let label: Text
    let value: String
    var tint: Color? = nil
    var hint: String? = nil

    init(label: LocalizedStringKey, value: String, tint: Color? = nil, hint: String? = nil) {
        self.label = Text(label); self.value = value; self.tint = tint; self.hint = hint
    }

    @_disfavoredOverload
    init<S: StringProtocol>(label: S, value: String, tint: Color? = nil, hint: String? = nil) {
        self.label = Text(label); self.value = value; self.tint = tint; self.hint = hint
    }

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                label.font(.subheadline).foregroundStyle(Brand.text2)
                if let hint { Text(hint).font(.caption2).foregroundStyle(Brand.text2) }
            }
            Spacer(minLength: 8)
            Text(value)
                .font(.system(.body, design: .rounded).weight(.semibold))
                .monospacedDigit()
                .foregroundStyle(tint ?? Brand.text)
                .multilineTextAlignment(.trailing)
        }
        .padding(.vertical, 7)
        .accessibilityElement(children: .combine)
    }
}

struct Hairline: View {
    var body: some View { Rectangle().fill(Brand.hairline).frame(height: 1) }
}

/// Zeilen mit Haarlinien dazwischen.
struct RowStack<Content: View>: View {
    @ViewBuilder var content: Content
    var body: some View {
        _VariadicView.Tree(RowStackLayout()) { content }
    }
}

private struct RowStackLayout: _VariadicView_MultiViewRoot {
    func body(children: _VariadicView.Children) -> some View {
        let last = children.last?.id
        VStack(spacing: 0) {
            ForEach(children) { child in
                child
                if child.id != last { Hairline() }
            }
        }
    }
}

struct SectionTitle: View {
    private let label: Text
    init(text: LocalizedStringKey) { label = Text(text) }
    @_disfavoredOverload
    init<S: StringProtocol>(text: S) { label = Text(text) }

    var body: some View {
        label
            .font(.title3.weight(.bold))
            .foregroundStyle(Brand.text)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.top, 6)
            .accessibilityAddTraits(.isHeader)
    }
}

/// Hinweis-Band (veraltete Werte, Fehler, Lizenz).
struct NoticeBanner: View {
    private let label: Text
    var icon: String = "clock.arrow.circlepath"
    var tint: Color = Brand.orange

    init(text: LocalizedStringKey, icon: String = "clock.arrow.circlepath", tint: Color = Brand.orange) {
        label = Text(text); self.icon = icon; self.tint = tint
    }

    @_disfavoredOverload
    init<S: StringProtocol>(text: S, icon: String = "clock.arrow.circlepath", tint: Color = Brand.orange) {
        label = Text(text); self.icon = icon; self.tint = tint
    }

    var body: some View {
        Label { label } icon: { Image(systemName: icon) }
            .font(.footnote)
            .foregroundStyle(Brand.text)
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(tint.opacity(0.16), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(tint.opacity(0.4), lineWidth: 1))
    }
}

struct EmptyState: View {
    private let title: Text
    let icon: String
    var text: String? = nil

    init(title: LocalizedStringKey, icon: String, text: String? = nil) {
        self.title = Text(title); self.icon = icon; self.text = text
    }

    @_disfavoredOverload
    init<S: StringProtocol>(title: S, icon: String, text: String? = nil) {
        self.title = Text(title); self.icon = icon; self.text = text
    }

    var body: some View {
        VStack(spacing: 10) {
            Image(systemName: icon).font(.largeTitle).imageScale(.large).foregroundStyle(Brand.auroraLinear)
                .accessibilityHidden(true)
            title.font(.headline).foregroundStyle(Brand.text)
            if let text { Text(text).font(.footnote).foregroundStyle(Brand.text2).multilineTextAlignment(.center) }
        }
        .frame(maxWidth: .infinity, minHeight: 180)
        .padding()
    }
}

// MARK: Zeilen in Karten

/// Karte mit Überzeile und Zeilen darunter — der Ersatz für die Abschnitte einer Systemliste.
struct RowCard<Content: View>: View {
    let title: LocalizedStringKey
    var icon: String? = nil
    var tint: Color = Brand.cyan
    @ViewBuilder var content: Content

    var body: some View {
        GlassCard {
            VStack(alignment: .leading, spacing: 6) {
                Eyebrow(text: title, icon: icon, tint: tint).accessibilityAddTraits(.isHeader)
                RowStack { content }.padding(.bottom, -8)
            }
        }
    }
}

/// Inhalt einer antippbaren Zeile: Symbol, Titel, Zusatz.
struct RowLabel<Trailing: View>: View {
    let title: String
    var subtitle: String? = nil
    let icon: String
    var tint: Color = Brand.cyan
    var titleColor: Color = Brand.text
    @ViewBuilder var trailing: Trailing
    @ScaledMetric(relativeTo: .body) private var iconWidth: CGFloat = 28

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: icon).font(.body).foregroundStyle(tint).frame(width: iconWidth).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(.subheadline.weight(.semibold)).foregroundStyle(titleColor)
                if let subtitle { Text(subtitle).font(.caption).foregroundStyle(Brand.text2) }
            }
            .multilineTextAlignment(.leading)
            Spacer(minLength: 4)
            trailing
        }
        .padding(.vertical, 8)
        .frame(minHeight: 44)
        .contentShape(Rectangle())
    }
}

extension RowLabel where Trailing == EmptyView {
    init(title: String, subtitle: String? = nil, icon: String, tint: Color = Brand.cyan, titleColor: Color = Brand.text) {
        self.init(title: title, subtitle: subtitle, icon: icon, tint: tint, titleColor: titleColor) { EmptyView() }
    }
}

// MARK: Seite

/// Rollbare Seite auf dem Aurora-Hintergrund. `width` meldet die Inhaltsbreite,
/// damit Ansichten nach Platz statt nach Gerät umbrechen (iPhone Duo auf/zu).
struct AuroraPage<Content: View>: View {
    var spacing: CGFloat = 14
    /// Detailseiten: kleiner Titel.
    var inlineTitle = false
    @ViewBuilder var content: (CGFloat) -> Content
    @State private var width: CGFloat = 0
    @State private var fold = FoldInsets()
    @Environment(Chrome.self) private var chrome
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var typeSize

    /// Breite, nach der die Ansichten umbrechen. In den Bedienungshilfen-Größen
    /// braucht Text deutlich mehr Platz — dann zählt die Fläche entsprechend
    /// schmaler, und zweispaltige Anordnungen werden einspaltig.
    private var layoutWidth: CGFloat { typeSize.isAccessibilitySize ? width / Layout.accessibilityFactor : width }

    var body: some View {
        // Ein Pfad für beide Fälle: Die Seite behält ihre Identität (Rollposition,
        // Zustand), wenn die Seitenleiste beim Drehen oder Auf-/Zuklappen kommt
        // oder geht. Mit Seitenleiste ist die Höhe knapp: dann immer kleiner Titel.
        page.navigationBarTitleDisplayMode(chrome.railActive || inlineTitle ? .inline : .automatic)
    }

    private var page: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: spacing) {
                content(layoutWidth)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            .frame(maxWidth: 1100)
            .frame(maxWidth: .infinity)
            .background(GeometryReader { g in
                Color.clear
                    .onAppear { width = g.size.width }
                    .onChange(of: g.size.width) { _, w in width = w }
            })
            // Falz (iPhone Duo): Der Inhalt rückt so ein, dass seine Mitte auf dem
            // Falz liegt. Die Breite oben misst den eingerückten Inhalt.
            .padding(.leading, fold.leading)
            .padding(.trailing, fold.trailing)
        }
        #if DEBUG
        // Nur für Bildschirmfotos: -DVHUB_SCROLL bottom
        .defaultScrollAnchor(UserDefaults.standard.string(forKey: "DVHUB_SCROLL") == "bottom" ? .bottom : nil)
        #endif
        // Die Fläche der Rollansicht hängt nicht vom Einzug ab — hier wird gemessen.
        .background(GeometryReader { g in
            // Nur einrücken, wenn danach zwei Spalten bleiben (große Schrift braucht mehr Breite).
            Color.clear.onChange(of: FoldInsets(g, minContent: Layout.twoColumns * (typeSize.isAccessibilitySize ? Layout.accessibilityFactor : 1)), initial: true) { _, f in fold = f }
        })
        // Demo gewählt: Jede Seite trägt oben das Band „DEMO“ — es bleibt beim Rollen stehen.
        .safeAreaInset(edge: .top, spacing: 0) { if model.selectedIsDemo { DemoStrip() } }
        .scrollContentBackground(.hidden)
        .background(AuroraBackground())
        .toolbarBackground(.ultraThinMaterial, for: .navigationBar)
    }
}

/// Einzug um den Falz des iPhone Duo. Das System meldet ihn als reservierte
/// Fläche der Art „division“ (`GeometryProxy.reservedRegions`, ab iOS 27.1) —
/// nur solange sie aktiv ist. Die Rechnung liegt im Paket (FoldRule, getestet).
struct FoldInsets: Equatable {
    var leading: CGFloat = 0
    var trailing: CGFloat = 0

    init() {}

    /// `minContent`: So breit muss der Inhalt nach dem Einzug noch sein, damit er
    /// zweispaltig steht — sonst kein Einzug (eine einzelne Spalte läge mittig über dem Falz).
    init(_ g: GeometryProxy, minContent: CGFloat) {
        guard let d = g.verticalDivision else { return }
        let r = FoldRule.insets(width: g.size.width, divisionMinX: d.minX, divisionMaxX: d.maxX, minContent: minContent)
        leading = r.leading
        trailing = r.trailing
    }
}

extension GeometryProxy {
    /// Aktiver senkrechter Falz in den Koordinaten dieser Ansicht. Ein
    /// waagerechter Falz (aufgeklappt hochkant) teilt nur die Rollrichtung und
    /// braucht keinen Einzug.
    var verticalDivision: CGRect? {
        guard #available(iOS 27.1, *) else { return nil }
        return reservedRegions(kind: .division).first { $0.isActive && $0.frame.height > $0.frame.width }?.frame
    }

    /// Reservierte Flächen als Text für die Diagnose (Mehr → Darstellung).
    var reservedRegionsText: String {
        guard #available(iOS 27.1, *) else { return "" }
        func list(_ kind: ReservedRegion.Kind, _ name: String) -> [String] {
            reservedRegions(kind: kind, options: .includeInactive).map { r in
                "\(name) \(Int(r.frame.minX)),\(Int(r.frame.minY)) \(Int(r.frame.width))×\(Int(r.frame.height))\(r.isActive ? "" : " (inaktiv)")"
            }
        }
        let all = list(.division, "Falz") + list(.occlusion, "Verdeckt")
        return all.isEmpty ? "keine reservierten Flächen" : all.joined(separator: ", ")
    }
}

enum Layout {
    /// Ab dieser Inhaltsbreite stehen zwei Spalten nebeneinander: iPhone Duo
    /// aufgeklappt (669 pt, auch wenn ein älteres SDK rechts eine Spalte abzieht)
    /// und iPad. Gewöhnliche iPhones (≤ 440 pt) und das Außendisplay bleiben einspaltig.
    static let twoColumns = CGFloat(BarPlacementRule.wideWidth)
    static func isWide(_ w: CGFloat) -> Bool { w >= twoColumns }
    /// In den Bedienungshilfen-Schriftgrößen zählt die Breite für die Spaltenwahl um diesen Faktor schmaler.
    static let accessibilityFactor: CGFloat = 1.6
}

extension DynamicTypeSize {
    /// Tatsächliche Inhaltsbreite für Maße. Die Breite, die AuroraPage an ihren
    /// Inhalt übergibt, dient der Spaltenwahl und ist bei großer Schrift kleiner.
    func pageWidth(_ layoutWidth: CGFloat) -> CGFloat {
        isAccessibilitySize ? layoutWidth * Layout.accessibilityFactor : layoutWidth
    }
}

extension View {
    /// Karten-Liste im Formular-Stil auf Aurora-Hintergrund. `demoStrip`: Band „DEMO“ wie auf
    /// jeder Seite der Demo — nur nicht beim Koppeln, dort geht es um eine echte Anlage.
    func auroraList(demoStrip: Bool = true) -> some View {
        modifier(AuroraListStyle(demoStrip: demoStrip))
    }
}

private struct AuroraListStyle: ViewModifier {
    let demoStrip: Bool
    @Environment(AppModel.self) private var model

    func body(content: Content) -> some View {
        content
            .safeAreaInset(edge: .top, spacing: 0) { if demoStrip, model.selectedIsDemo { DemoStrip() } }
            .scrollContentBackground(.hidden)
            .background(AuroraBackground())
            .toolbarBackground(.ultraThinMaterial, for: .navigationBar)
    }
}
