// RootView.swift — Grundgerüst nach Apples Richtlinien für das iPhone Duo
// (HIG „Designing for iPhone Duo“, Tech Talk 111461; siehe ios/README.md).
//
// Zwei Anordnungen, beide aus Standard-Bausteinen, gewählt nach der
// Breiten-Größenklasse (nie nach Gerätetyp):
//   • schmal (zugeklappt, gewöhnliches iPhone): TabView mit fünf Reitern;
//     „Mehr“ ist ein Knopf auf jeder Seite und öffnet ein Blatt mit den
//     übrigen Bereichen (Steuern, Integrationen, System, Anlagen …).
//   • breit (aufgeklappt, iPad): eine NavigationSplitView mit EINER
//     Seitenleiste für alle Bereiche — die Reiter, das E-Auto und die
//     Bereiche, die schmal unter „Mehr“ stehen.
//
// Schmal nutzt die App TabView, NavigationStack und .toolbar.
// Gebaut mit dem iOS-27.1-SDK legt das System deren Leisten selbst um:
//   • zugeklappt (und aufgeklappt im Querformat) an den rechten Rand,
//   • aufgeklappt im Hochformat waagerecht oben und unten — der Inhalt füllt
//     die ganze Fläche und bricht nach Breite in Spalten um (AuroraPage).
// Älteren SDKs fehlt die seitliche Leiste. Dafür gibt es hier einen Ersatz
// mit derselben Anordnung (SideRail): Reiter und Aktionen der Ansicht stehen
// rechts. Er schaltet sich ab, sobald das System die Leisten selbst umlegt.
//
// Auf-/Zuklappen und Drehen bauen nur die Ansicht neu — Verbindung, Auswahl
// und Navigationspfade leben im AppModel bzw. hier im Zustand.

import SwiftUI
import DVhubLink

enum AppTab: String, CaseIterable, Identifiable, Hashable {
    case dashboard, plan, history, market, news
    var id: String { rawValue }

    var title: String {
        switch self {
        case .dashboard: return String(localized: "Überblick")
        case .plan: return String(localized: "Plan")
        case .market: return String(localized: "Markt")
        case .history: return String(localized: "Historie")
        case .news: return String(localized: "Nachrichten")
        }
    }

    var icon: String {
        switch self {
        case .dashboard: return "bolt.circle.fill"
        case .plan: return "calendar.day.timeline.left"
        case .market: return "chart.bar.xaxis"
        case .history: return "calendar"
        case .news: return "newspaper.fill"
        }
    }
}

enum MoreRoute: String, Hashable, Identifiable {
    var id: String { rawValue }
    case integrations, system, control, systems, appearance, about
}

/// Seiten hinter dem Reiter „Plan“.
enum PlanRoute: Hashable { case ev }

/// Eintrag der Seitenleiste auf breiter Fläche: ein Reiter, das E-Auto (schmal
/// hinter „Plan“) oder ein Bereich, der schmal unter „Mehr“ steht.
enum SidebarItem: Hashable {
    case tab(AppTab)
    case ev
    case more(MoreRoute)
}

// MARK: - Leisten

/// Eine Aktion der gerade sichtbaren Ansicht (Aktualisieren, Heute …).
struct ScreenAction: Identifiable, Equatable {
    let id: String
    let title: String
    let icon: String
    var disabled = false
    let run: () -> Void

    static func == (a: ScreenAction, b: ScreenAction) -> Bool {
        a.id == b.id && a.title == b.title && a.icon == b.icon && a.disabled == b.disabled
    }
}

@MainActor
@Observable
final class Chrome {
    /// Aktionen je Reiter — die seitliche Leiste zeigt die des gewählten.
    var actions: [String: [ScreenAction]] = [:]
    /// Die Ersatz-Seitenleiste ist aktiv (dann keine Toolbar-Knöpfe oben).
    var railActive = false
    /// Zählt angetippte Aktionen (Aktualisieren, Heute …) — löst die Haptik aus.
    var actionTaps = 0

    /// „Mehr“: schmal ein Blatt, breit der gewählte Bereich neben der Seitenleiste. Beides liest
    /// denselben Zustand — beim Auf- und Zuklappen bleibt man, wo man war.
    var moreOpen = false
    var moreRoute: MoreRoute?
    func openMore(_ route: MoreRoute? = nil) { moreRoute = route; moreOpen = true }
    func closeMore() { moreOpen = false; moreRoute = nil }

    enum Placement: String, CaseIterable, Identifiable {
        case auto, bottom, side
        var id: String { rawValue }
        var title: String {
            switch self {
            case .auto: return String(localized: "Automatisch")
            case .bottom: return String(localized: "Unten")
            case .side: return String(localized: "Rechts")
            }
        }
    }

    /// Legt das System die Leisten selbst seitlich (Build mit iOS-27.1-SDK oder neuer)?
    static let systemPlacesBars: Bool = {
        guard let sdk = Bundle.main.object(forInfoDictionaryKey: "DTSDKName") as? String else { return false }
        // „iphoneos27.1“, „iphonesimulator27.0“ …
        let digits = sdk.drop { !$0.isNumber }
        let parts = digits.split(separator: ".").compactMap { Int($0) }
        guard let major = parts.first else { return false }
        return major > 27 || (major == 27 && (parts.count > 1 ? parts[1] : 0) >= 1)
    }()

    /// Auswahl in Historie und Markt. Sie überdauert das Auf- und Zuklappen:
    /// Der Wechsel zwischen Reitern und Seitenleiste baut die Ansichten neu auf.
    var historyPeriod: HistoryPeriod = .day
    /// nil = heute — ein Datum würde über Nacht veralten (Chrome lebt so lange wie die App).
    var historyDate: Date?
    var historyMetric: HistoryView.Metric = .pv
    var marketDay: String?

    /// Fläche, Bildschirm und Größenklassen als Text — unter Mehr → Darstellung
    /// ablesbar, um das Verhalten am echten Gerät nachzuvollziehen.
    var diagnostics = ""

    /// Seitenleiste statt Leiste unten? Zugeklappt (Außendisplay) und überall,
    /// wo die Fläche niedrig ist (Querformat) — aufgeklappt hochkant nie: Dort
    /// stehen die Leisten waagerecht, und der Inhalt füllt die Fläche. Nur nach
    /// Fläche und Größenklasse, nie nach Gerätetyp (BarPlacementRule im Paket).
    static func wantsRail(size: CGSize, screen: CGSize = .zero, vertical: UserInterfaceSizeClass?, placement: Placement) -> Bool {
        switch placement {
        case .side: return true
        case .bottom: return false
        case .auto:
            if systemPlacesBars { return false }
            // Die Regel selbst liegt im Paket DVhubLink (BarPlacementRule) und ist dort getestet.
            return BarPlacementRule.sideRail(windowWidth: size.width, windowHeight: size.height, screenWidth: screen.width,
                                             screenHeight: screen.height, verticalCompact: vertical == .compact)
        }
    }
}

private struct ScreenActionsModifier: ViewModifier {
    /// nil: ein Bereich unter „Mehr“. Er steht schmal in einem Blatt, neben dem es keine Seitenleiste gibt.
    let owner: AppTab?
    let actions: [ScreenAction]
    @Environment(Chrome.self) private var chrome
    private var key: String { owner?.rawValue ?? "more" }

    func body(content: Content) -> some View {
        content
            .toolbar {
                // Mit Seitenleiste stehen die Aktionen dort, nicht doppelt oben.
                if !chrome.railActive || owner == nil {
                    ToolbarItemGroup(placement: .topBarTrailing) {
                        ForEach(actions) { a in
                            Button { chrome.actionTaps += 1; a.run() } label: { Label(a.title, systemImage: a.icon) }
                                .disabled(a.disabled)
                        }
                    }
                }
            }
            .onAppear { chrome.actions[key] = actions }
            .onChange(of: actions) { _, new in chrome.actions[key] = new }
            // Nur die eigenen Aktionen abräumen: In der geteilten Ansicht kann die
            // nächste Seite schon erschienen sein, bevor diese verschwindet.
            .onDisappear { if chrome.actions[key] == actions { chrome.actions[key] = nil } }
    }
}

extension View {
    /// Aktionen dieser Ansicht: als Toolbar-Knöpfe (Label mit Symbol und
    /// Titel — das System legt sie auf dem iPhone Duo an die Seite) bzw. in
    /// der Ersatz-Seitenleiste.
    func screenActions(_ owner: AppTab?, _ actions: [ScreenAction]) -> some View {
        modifier(ScreenActionsModifier(owner: owner, actions: actions))
    }

    /// Der Knopf „Mehr“ — auf jeder Seite der Reiter. Mit Ersatz-Seitenleiste steht er dort,
    /// auf breiter Fläche zeigt die Seitenleiste dieselben Bereiche.
    func moreButton() -> some View { modifier(MoreButtonModifier()) }
}

private struct MoreButtonModifier: ViewModifier {
    @Environment(Chrome.self) private var chrome
    @Environment(\.horizontalSizeClass) private var hSize

    func body(content: Content) -> some View {
        content.toolbar {
            if hSize != .regular, !chrome.railActive {
                ToolbarItem(placement: .topBarTrailing) {
                    Button { chrome.openMore() } label: { Label("Mehr", systemImage: "ellipsis") }
                        .accessibilityIdentifier("moreButton")
                }
            }
        }
    }
}

/// Leiste am rechten Rand: Reiter oben, Aktionen der Ansicht unten.
struct SideRail: View {
    @Binding var tab: AppTab
    let actions: [ScreenAction]
    let badges: [AppTab: Int]
    var compact = false
    /// Schmales Fenster (Außendisplay mit Systemspalte, 386 pt): Leiste schlanker.
    var narrow = false
    let reselect: (AppTab) -> Void
    @Environment(Chrome.self) private var chrome
    private var width: CGFloat { narrow ? 56 : 66 }
    // Wie die Leisten des Systems wächst diese nicht mit der Schriftgröße mit
    // (feste Maße unten). Dafür zeigt langes Drücken jeden Eintrag groß an
    // (Large Content Viewer) — so macht es auch die Tab-Leiste des Systems.

    var body: some View {
        VStack(spacing: compact ? 2 : 6) {
            ForEach(AppTab.allCases) { t in
                Button {
                    if tab == t { reselect(t) } else { tab = t }
                } label: {
                    VStack(spacing: 2) {
                        ZStack {
                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                .fill(tab == t ? AnyShapeStyle(Brand.cyan.opacity(0.22)) : AnyShapeStyle(Color.clear))
                                .frame(width: 44, height: compact ? 30 : 34)
                            Image(systemName: t.icon).font(.system(size: 18, weight: .semibold))
                                .foregroundStyle(tab == t ? Brand.cyan : Brand.text2)
                        }
                        .overlay(alignment: .topTrailing) {
                            if let n = badges[t], n > 0 {
                                Text(n > 9 ? "9+" : "\(n)").font(.system(size: 9, weight: .bold)).foregroundStyle(.white)
                                    .padding(.horizontal, 4).padding(.vertical, 1)
                                    .background(Brand.red, in: Capsule()).offset(x: 4, y: -3)
                            }
                        }
                        Text(t.title).font(.system(size: 9.5, weight: .semibold)).foregroundStyle(tab == t ? Brand.cyan : Brand.dim)
                            .lineLimit(1).minimumScaleFactor(0.55).frame(width: width - 6)
                    }
                    .frame(width: width - 6)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(t.title)
                .accessibilityAddTraits(tab == t ? [.isSelected, .isButton] : .isButton)
                .accessibilityShowsLargeContentViewer { Label(t.title, systemImage: t.icon) }
                .accessibilityIdentifier("rail.\(t.rawValue)")
            }
            Spacer(minLength: 4)
            Button { chrome.openMore() } label: {
                Image(systemName: "ellipsis").font(.system(size: 18, weight: .semibold))
                    .frame(width: 44, height: compact ? 34 : 40)
                    .background(Brand.glassStrong, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
            .buttonStyle(.plain)
            .foregroundStyle(Brand.text)
            .accessibilityLabel("Mehr")
            .accessibilityShowsLargeContentViewer { Label("Mehr", systemImage: "ellipsis") }
            .accessibilityIdentifier("rail.more")
            if !actions.isEmpty {
                Rectangle().fill(Brand.border).frame(width: 30, height: 1)
                ForEach(actions) { a in
                    Button { chrome.actionTaps += 1; a.run() } label: {
                        Image(systemName: a.icon).font(.system(size: 18, weight: .semibold))
                            .frame(width: 44, height: 40)
                            .background(Brand.glassStrong, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(a.disabled ? Brand.dim : Brand.text)
                    .disabled(a.disabled)
                    .accessibilityLabel(a.title)
                    .accessibilityShowsLargeContentViewer { Label(a.title, systemImage: a.icon) }
                }
            }
        }
        .padding(.vertical, 10)
        .frame(width: width)
        .frame(maxHeight: .infinity)
        .background(
            Rectangle().fill(.ultraThinMaterial)
                .overlay(Brand.bg0.opacity(0.35))
                .overlay(alignment: .leading) { Rectangle().fill(Brand.border).frame(width: 1) }
                .ignoresSafeArea()
        )
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Seitenleiste")
    }
}

// MARK: - Wurzel

struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(NewsStore.self) private var news
    @Environment(\.verticalSizeClass) private var vSize
    @Environment(\.horizontalSizeClass) private var hSize
    @AppStorage("navPlacement") private var placementRaw = Chrome.Placement.auto.rawValue
    @State private var columns: NavigationSplitViewVisibility = .all
    @Environment(\.dynamicTypeSize) private var typeSize
    @State private var chrome = Chrome()
    @State private var tab: AppTab = .dashboard
    @State private var dashboardPath: [DetailKind] = []
    /// Schmal: Ebenen über „Plan“.
    @State private var planPath: [PlanRoute] = []
    /// Breit: Das E-Auto ist ein eigener Eintrag der Seitenleiste, also eine eigene Seite. Als Ebene über „Plan“
    /// nähme das System sie beim Wechsel der Auswahl sofort wieder weg.
    @State private var evPage = false
    @State private var showPairing = false
    @State private var size: CGSize = .zero
    @State private var screen: CGSize = .zero

    /// Breite Fläche (aufgeklappt, iPad): Seitenleiste des Systems statt Reiter.
    private var wide: Bool { hSize == .regular }

    /// Ersatz-Seitenleiste rechts — nur schmal; breit führt die Seitenleiste links.
    private var rail: Bool {
        !wide && Chrome.wantsRail(size: size, screen: screen, vertical: vSize, placement: Chrome.Placement(rawValue: placementRaw) ?? .auto)
    }

    var body: some View {
        Group {
            if !model.loaded {
                ZStack { AuroraBackground(); ProgressView() }
            } else {
                shell
            }
        }
        .background(GeometryReader { g in
            Color.clear
                .onAppear { size = g.size; logGeometry(g) }
                .onChange(of: g.size) { _, s in size = s; logGeometry(g) }
                // Auf-/Zuklappen kann den Falz ändern, ohne dass sich die Fläche ändert.
                .onChange(of: g.reservedRegionsText) { _, _ in logGeometry(g) }
        }.ignoresSafeArea())
        .environment(chrome)
        // Auf- und Zuklappen: Wer beim E-Auto war, bleibt dort.
        .onChange(of: wide) { _, w in
            if w, planPath.last == .ev { planPath = []; evPage = true } else if !w, evPage { evPage = false; planPath = [.ev] }
        }
        .onChange(of: rail, initial: true) { _, r in chrome.railActive = r }
        // Nachrichten verlassen (Reiter oder Seitenleiste): Gesehenes gilt als gesehen.
        .onChange(of: tab) { old, _ in if old == .news { news.markSeen() } }
        // Haptik des Systems: leichter Anschlag beim Auslösen einer Aktion
        // (Aktualisieren …), Erfolg bzw. Fehler am Ende einer Kopplung.
        .sensoryFeedback(.impact(weight: .light), trigger: chrome.actionTaps)
        .sensoryFeedback(trigger: model.pairState) { _, new in
            switch new {
            case .done: return .success
            case .failed: return .error
            default: return nil
            }
        }
        .sheet(isPresented: moreSheet) { moreStack }
        // Steht das Blatt „Mehr“ offen, kommt das Koppeln aus ihm heraus (moreStack): Eine Ansicht zeigt nur ein Blatt.
        .sheet(isPresented: Binding(get: { showPairing && !moreSheet.wrappedValue }, set: { if !$0, !moreSheet.wrappedValue { showPairing = false } })) { pairSheet }
        .onChange(of: model.pendingPairLink) { _, link in
            if link != nil { showPairing = true }
        }
        // Link, Widget, Live-Aktivität oder Kontrollzentrum wollen einen Bereich öffnen.
        .onChange(of: model.pendingOpen, initial: true) { _, target in
            guard let target else { return }
            model.pendingOpen = nil
            open(target)
        }
        .onChange(of: showPairing) { _, shown in
            if !shown { model.pendingPairLink = nil; model.resetPairState() }
        }
        .onAppear {
            model.activate()
            #if DEBUG
            applyDebugArguments()
            #endif
        }
    }

    /// Fläche und Bildschirm merken; als Diagnose ablegen (Mehr → Darstellung)
    /// und im Debug-Build in die Konsole schreiben
    /// (`xcrun devicectl device process launch --console …`).
    private func logGeometry(_ g: GeometryProxy) {
        let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first
        let win = scene?.windows.first
        if let b = scene?.screen.bounds.size { screen = b }
        let sdk = Bundle.main.object(forInfoDictionaryKey: "DTSDKName") as? String ?? "?"
        // Diagnosezeile für Rückfragen — bewusst nicht übersetzt.
        let text = "Fenster \(Int(g.size.width))×\(Int(g.size.height)) pt · Bildschirm \(Int(screen.width))×\(Int(screen.height)) pt · Breite \(win?.traitCollection.horizontalSizeClass == .regular ? "regular" : "compact"), Höhe \(vSize == .compact ? "compact" : "regular") · SDK \(sdk)\(g.reservedRegionsText.isEmpty ? "" : " · " + g.reservedRegionsText)"
        chrome.diagnostics = text
        #if DEBUG
        print("DVHUB_GEOMETRY \(text) rail=\(rail)")
        #endif
    }

    /// Schmal: Reiter (und bei Bedarf die Ersatz-Seitenleiste rechts daneben —
    /// nicht darüber gelegt, die Navigationsleisten der Reiter enden an ihr).
    /// Breit: geteilte Ansicht mit einer Seitenleiste für alle Bereiche.
    private var shell: some View {
        Group {
            if wide {
                split
            } else {
                HStack(spacing: 0) {
                    tabs
                    if rail {
                        SideRail(tab: $tab, actions: chrome.actions[tab.rawValue] ?? [], badges: [.news: news.unseenCount],
                                 compact: size.height < 520, narrow: size.width < 420) { t in
                            // Gewählten Reiter erneut antippen: zurück zur ersten Ebene.
                            if t == .dashboard { dashboardPath = [] }
                            if t == .plan { openPlan() }
                        }
                        .transition(.move(edge: .trailing))
                    }
                }
                .animation(.snappy, value: rail)
            }
        }
        .tint(Brand.cyan)
    }

    // MARK: Breit — eine Seitenleiste für alles

    /// Auswahl der Seitenleiste, abgeleitet aus Reiter und Bereich: Beim
    /// Auf- und Zuklappen bleibt man, wo man war.
    private var sidebarSelection: Binding<SidebarItem?> {
        Binding(
            get: {
                if chrome.moreOpen { return chrome.moreRoute.map(SidebarItem.more) }
                return tab == .plan && evPage ? .ev : .tab(tab)
            },
            set: { new in
                switch new {
                case .tab(let t): chrome.closeMore(); if t == .plan { openPlan() }; tab = t
                case .ev: chrome.closeMore(); openEV()
                case .more(let r): chrome.openMore(r)
                case nil: break
                }
            })
    }

    private var split: some View {
        NavigationSplitView(columnVisibility: $columns) {
            SidebarView(selection: sidebarSelection, newsBadge: news.unseenCount)
                // Bei sehr großer Schrift breiter, sonst brechen die Bereiche mitten im Wort um.
                .navigationSplitViewColumnWidth(min: 200, ideal: typeSize.isAccessibilitySize ? 330 : 236, max: typeSize.isAccessibilitySize ? 360 : 280)
        } detail: {
            if chrome.moreOpen {
                NavigationStack {
                    if let route = chrome.moreRoute {
                        moreDestination(route)
                    } else {
                        MoreOverview()
                    }
                }
                // Je Bereich ein eigener Stapel: kein Zustand des vorigen Bereichs bleibt stehen.
                .id(chrome.moreRoute)
            } else {
                switch tab {
                case .dashboard: dashboardStack
                case .plan:
                    if evPage {
                        NavigationStack {
                            if let c = model.selected { EVView(controller: c).id(c.credentials.boxId) } else { needsSystem(String(localized: "diesen Bereich")) }
                        }
                    } else {
                        planStack
                    }
                case .history: historyStack
                case .market: marketStack
                case .news: newsStack
                }
            }
        }
        // Seitenleiste und Inhalt nebeneinander — auch hochkant, wo das System
        // sie sonst über den Inhalt legt. Einklappen kann man sie mit dem Knopf des Systems.
        .navigationSplitViewStyle(.balanced)
    }

    // MARK: Schmal — Reiter

    /// Reiter als System-TabView; auf dem zugeklappten iPhone Duo legt das
    /// System die Leiste an den rechten Rand.
    private var tabs: some View {
        TabView(selection: $tab) {
            Tab(AppTab.dashboard.title, systemImage: AppTab.dashboard.icon, value: AppTab.dashboard) {
                dashboardStack.tabBarHidden(rail)
            }
            Tab(AppTab.plan.title, systemImage: AppTab.plan.icon, value: AppTab.plan) {
                planStack.tabBarHidden(rail)
            }
            Tab(AppTab.history.title, systemImage: AppTab.history.icon, value: AppTab.history) {
                historyStack.tabBarHidden(rail)
            }
            Tab(AppTab.market.title, systemImage: AppTab.market.icon, value: AppTab.market) {
                marketStack.tabBarHidden(rail)
            }
            Tab(AppTab.news.title, systemImage: AppTab.news.icon, value: AppTab.news) {
                newsStack.tabBarHidden(rail)
            }
            .badge(news.unseenCount)
        }
        // Wie bisher: Stil, mit dem das System die Leiste selbst passend legt.
        .tabViewStyle(.sidebarAdaptable)
    }

    /// „Mehr“ als Blatt — nur schmal; breit steht derselbe Bereich neben der Seitenleiste.
    private var moreSheet: Binding<Bool> {
        // Beim Aufklappen schließt das System das Blatt: Der gewählte Bereich bleibt dann stehen.
        Binding(get: { chrome.moreOpen && !wide }, set: { if !$0, !wide { chrome.closeMore() } })
    }

    /// Liste, die in den Bereich hineinführt.
    private var moreStack: some View {
        NavigationStack(path: Binding(get: { chrome.moreRoute.map { [$0] } ?? [] }, set: { chrome.moreRoute = $0.last })) {
            MoreView()
                .toolbar { closeMoreItem }
                .navigationDestination(for: MoreRoute.self) { moreDestination($0).toolbar { closeMoreItem } }
        }
        .environment(chrome)
        .tint(Brand.cyan)
        .sheet(isPresented: $showPairing) { pairSheet }
    }

    @ToolbarContentBuilder
    private var closeMoreItem: some ToolbarContent {
        ToolbarItem(placement: .confirmationAction) {
            Button("Fertig") { chrome.closeMore() }.accessibilityIdentifier("moreClose")
        }
    }

    private var pairSheet: some View {
        NavigationStack { PairView(onboarding: false, initialText: model.pendingPairLink) }
    }

    // MARK: Bereiche (für beide Anordnungen dieselben)

    private var dashboardStack: some View {
        NavigationStack(path: $dashboardPath) {
            dashboardRoot
                .moreButton()
                .navigationDestination(for: DetailKind.self) { kind in
                    if let c = model.selected {
                        DetailView(kind: kind, controller: c) { tab = .history }
                            .id(c.credentials.boxId)
                            .moreButton()
                    }
                }
        }
    }

    private var planStack: some View {
        NavigationStack(path: $planPath) {
            Group {
                if let c = model.selected {
                    PlanView(controller: c, openEV: openEV).id(c.credentials.boxId)
                } else {
                    needsSystem(String(localized: "Plan"))
                }
            }
            .moreButton()
            .navigationDestination(for: PlanRoute.self) { _ in
                if let c = model.selected { EVView(controller: c).id(c.credentials.boxId).moreButton() }
            }
        }
    }

    private var marketStack: some View {
        NavigationStack { MarketView(controller: model.selected, chrome: chrome).moreButton() }
    }

    private var historyStack: some View {
        NavigationStack {
            Group {
                if let c = model.selected {
                    // Je Anlage eigene Ansichts-Identität: Werte der vorigen
                    // Anlage dürfen nach dem Wechsel nicht stehen bleiben.
                    HistoryView(controller: c, chrome: chrome).id(c.credentials.boxId)
                } else {
                    needsSystem(String(localized: "Historie"))
                }
            }
            .moreButton()
        }
    }

    private var newsStack: some View {
        // Mit der Quelle (Demo gewählt bzw. verlassen) beginnt der Leser neu: Ein Filter auf eine Quelle
        // der Beispielmeldungen blendete sonst alle echten aus, eine geöffnete Beispielmeldung bliebe stehen.
        NavigationStack { NewsView().id(news.epoch).moreButton() }
    }

    @ViewBuilder
    private var dashboardRoot: some View {
        if let c = model.selected {
            DashboardView(controller: c, open: { dashboardPath = [$0] }, go: { target in
                switch target {
                case .market: tab = .market
                case .ev: open("ev")
                case .control: open("control")
                case .plan: openPlan(); tab = .plan
                }
            })
                .id(c.credentials.boxId)
                .toolbar {
                    if model.entries.count > 1 {
                        ToolbarItem(placement: .topBarLeading) { systemMenu }
                    }
                }
        } else {
            PairView(onboarding: true)
        }
    }

    private var systemMenu: some View {
        Menu {
            ForEach(model.entries) { sys in
                Button { model.select(sys.id) } label: {
                    Label(sys.isDemo ? String(localized: "\(sys.boxName) (Demo)") : sys.boxName,
                          systemImage: sys.id == model.selectedId ? "checkmark" : (sys.isDemo ? "sparkles" : "house"))
                }
            }
        } label: {
            Label("Anlage wechseln", systemImage: "house.and.flag")
        }
    }

    private func needsSystem(_ title: String) -> some View {
        AuroraPage { _ in
            GlassCard {
                VStack(spacing: 12) {
                    EmptyState(title: "Noch keine Anlage gekoppelt", icon: "qrcode.viewfinder",
                               text: String(localized: "Markt und Nachrichten gehen ohne Anlage. Für \(title) koppelst du DVhub per QR-Code."))
                    Button { showPairing = true } label: { Label("Anlage koppeln", systemImage: "qrcode.viewfinder") }
                        .buttonStyle(.borderedProminent)
                    // Ohne Anlage: die App mit der Beispielanlage ansehen.
                    DemoStartButton(compact: true)
                }
            }
        }
        .navigationTitle(title)
    }

    @ViewBuilder
    private func moreDestination(_ route: MoreRoute) -> some View {
        switch route {
        case .systems: SystemsView(showPairing: $showPairing)
        case .appearance: AppearanceView()
        case .about: AboutView()
        default:
            if let c = model.selected {
                Group {
                    switch route {
                    case .integrations: IntegrationsView(controller: c)
                    case .system: SystemInfoView(controller: c)
                    default: ControlView(controller: c)
                    }
                }
                .id(c.credentials.boxId)
            } else {
                needsSystem(String(localized: "diesen Bereich"))
            }
        }
    }

    /// „Plan“ von vorn, ohne E-Auto.
    private func openPlan() { planPath = []; evPage = false }

    private func openEV() {
        if wide { evPage = true } else { planPath = [.ev] }
        tab = .plan
    }

    /// Bereich nach Namen öffnen: Reiter (`market`), E-Auto (`ev`), „Mehr“ (`more`), ein Bereich
    /// darunter (`control`) oder eine Detailansicht des Überblicks (`money`).
    private func open(_ name: String) {
        if name == "pair" {
            // „Eigene Anlage koppeln“ (aus der Demo heraus).
            showPairing = true
            return
        }
        if name == "more" { chrome.openMore(); return }
        if let route = MoreRoute(rawValue: name) { chrome.openMore(route); return }
        if let known = AppTab(rawValue: name == "overview" ? "dashboard" : name) {
            tab = known
            if known == .dashboard { dashboardPath = [] }
            if known == .plan { openPlan() }
        } else if name == "ev" {
            openEV()
        } else if let detail = DetailKind(rawValue: name) {
            tab = .dashboard
            dashboardPath = [detail]
        } else {
            return
        }
        chrome.closeMore()
    }

    #if DEBUG
    /// Nur für Simulator-Tests und Bildschirmfotos:
    ///   -DVHUB_DEMO on|off        Demo starten bzw. beenden
    ///   -DVHUB_DEMO_SHIFT <h>     Uhr der Demo um so viele Stunden verstellen (Shared/DemoStore.swift)
    ///   -DVHUB_DEMO_EMPTY YES     die Demo antwortet wie eine Anlage ohne Werte (EmptyDemo.swift)
    ///   -DVHUB_DEMO_STOP on|off   Not-Halt der Demo auslösen bzw. aufheben (an einer echten Anlage ohne Wirkung)
    ///   -DVHUB_DEMO_RELEASE YES   im Not-Halt der Demo sind Geräte noch nicht zurückgesetzt (EmptyDemo.swift)
    ///   -DVHUB_SCROLL bottom      Seiten am unteren Ende beginnen (Design/Theme.swift)
    ///   -DVHUB_PAIR '<QR-Text>'   beim Start koppeln
    ///   -DVHUB_TAB  dashboard|market|history|news|more|plan|ev|integrations|system|control|systems
    ///   -DVHUB_OPEN pv|battery|grid|home|money|state
    private func applyDebugArguments() {
        let d = UserDefaults.standard
        // -DVHUB_DEMO on|off: Demo starten bzw. beenden (Bildschirmfotos, sauberer Anfang für Tests).
        switch d.string(forKey: "DVHUB_DEMO") {
        case "on": if !model.selectedIsDemo { model.startDemo() }
        case "off": model.endDemo()
        default: break
        }
        if let stop = d.string(forKey: "DVHUB_DEMO_STOP"), model.selectedIsDemo, let demo = model.selected, demo.isDemo {
            Task {
                while !demo.isOnline { try? await Task.sleep(nanoseconds: 200_000_000) }
                _ = try? await demo.request("POST", stop == "on" ? "/api/control/stop" : "/api/control/resume")
            }
        }
        if let t = d.string(forKey: "DVHUB_TAB") { open(t) }
        if let o = d.string(forKey: "DVHUB_OPEN"), DetailKind(rawValue: o) != nil { open(o) }
        if let qr = d.string(forKey: "DVHUB_PAIR"), !qr.isEmpty, model.pendingPairLink == nil,
           !model.systems.contains(where: { (try? PairPayload(qr).boxId) == $0.id }) {
            model.pendingPairAutoStart = true
            model.pendingPairLink = qr
        }
    }
    #endif
}

private extension View {
    /// Mit Seitenleiste entfällt die Leiste unten.
    func tabBarHidden(_ hidden: Bool) -> some View {
        toolbar(hidden ? .hidden : .automatic, for: .tabBar)
    }
}

#if DEBUG
/// Bildschirmfotos ohne iPhone-Duo-Simulator (den gibt es erst ab Xcode 27.1):
/// zeigt die App in der Fläche des Außen- bzw. Innendisplays.
///   -DVHUB_DUO closed   466 × 678 pt (Annahme, aus 1398 × 2034 px bei @3x)
///   -DVHUB_DUO open     669 × 951 pt (Annahme, aus 2007 × 2853 px bei @3x)
///   -DVHUB_DUO closed-27.0 | open-landscape   am Gerät gemessene Flächen (iOS-27.0-SDK)
struct DuoPreviewFrame<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        switch UserDefaults.standard.string(forKey: "DVHUB_DUO") {
        case "closed-27.0": framed(CGSize(width: 386, height: 678), .compact, "iPhone Duo zugeklappt, Build mit iOS-27.0-SDK · 386 × 678 pt (am Gerät gemessen)")
        case "open-landscape": framed(CGSize(width: 871, height: 669), .regular, "iPhone Duo aufgeklappt quer · 871 × 669 pt (am Gerät gemessen)")
        case "closed": framed(CGSize(width: 466, height: 678), .compact, "iPhone Duo zugeklappt · 466 × 678 pt (Nachbildung)")
        case "closed-landscape": framed(CGSize(width: 678, height: 466), .compact, "iPhone Duo zugeklappt quer · 678 × 466 pt (Nachbildung)", vertical: .compact)
        case "open": framed(CGSize(width: 669, height: 951), .regular, "iPhone Duo aufgeklappt · 669 × 951 pt (Nachbildung)")
        default: content
        }
    }

    private func framed(_ s: CGSize, _ h: UserInterfaceSizeClass, _ label: String, vertical: UserInterfaceSizeClass = .regular) -> some View {
        ZStack {
            Color.black.ignoresSafeArea()
            VStack(spacing: 10) {
                content
                    .environment(\.horizontalSizeClass, h)
                    .environment(\.verticalSizeClass, vertical)
                    .frame(width: s.width, height: s.height)
                    .clipShape(RoundedRectangle(cornerRadius: 34, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 34, style: .continuous).strokeBorder(Color.white.opacity(0.25), lineWidth: 2))
                Text(label).font(.caption.monospaced()).foregroundStyle(.white.opacity(0.6))
            }
        }
    }
}
#endif
