// PairView.swift — Koppeln per QR-Code, Link oder eingefügtem Text.

import SwiftUI
import VisionKit
import DVhubLink

struct PairView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    let onboarding: Bool
    var initialText: String?

    @State private var text = ""
    @State private var scanning = false

    private var scannerAvailable: Bool {
        DataScannerViewController.isSupported && DataScannerViewController.isAvailable
    }

    var body: some View {
        Form {
            if onboarding {
                SwiftUI.Section {
                    VStack(alignment: .leading, spacing: 8) {
                        Image(systemName: "bolt.horizontal.circle.fill").font(.largeTitle).imageScale(.large).foregroundStyle(Brand.auroraLinear)
                            .accessibilityHidden(true)
                        Text("DVhub koppeln").font(.title2.bold())
                        Text("Öffne in der DVhub-Oberfläche Einstellungen → Reiter „Freigaben“ → „Handy-App“. Schalte „Handy-App erlauben“ ein und speichere. Tippe dann auf „Handy koppeln“ und scanne den QR-Code.")
                            .foregroundStyle(.secondary)
                    }
                    .padding(.vertical, 6)
                }
                // Ohne Anlage: die App erst einmal mit der Beispielanlage ansehen.
                SwiftUI.Section { DemoInvite() }
            }

            SwiftUI.Section("QR-Code") {
                if scannerAvailable {
                    Button { scanning = true } label: { Label("QR-Code scannen", systemImage: "qrcode.viewfinder") }
                } else {
                    Text("Die Kamera ist hier nicht verfügbar. Den Text des QR-Codes unten einfügen.")
                        .font(.footnote).foregroundStyle(.secondary)
                }
                TextField("dvhub://pair?…", text: $text, axis: .vertical)
                    .lineLimit(2...5)
                    .font(.footnote.monospaced())
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .accessibilityIdentifier("pairText")
                HStack {
                    Button("Einfügen") { if let s = UIPasteboard.general.string { text = s } }
                    Spacer()
                    Button("Koppeln") { start(text) }
                        .buttonStyle(.borderedProminent)
                        .disabled(text.isEmpty || busy)
                        .accessibilityIdentifier("pairButton")
                }
            }

            if let p = parsed {
                SwiftUI.Section {
                    LabeledContent("Anlage", value: p.name.isEmpty ? "DVhub" : p.name)
                    LabeledContent("Kennung", value: p.boxId)
                        .font(.footnote.monospaced())
                    if !p.lan.isEmpty { LabeledContent("Heimnetz", value: Self.hosts(p.lan).joined(separator: ", ")) }
                    LabeledContent("Relay", value: p.relay.flatMap { URL(string: $0)?.host } ?? "–")
                    if p.expires < Date() {
                        Label("Dieser Code ist abgelaufen.", systemImage: "clock.badge.xmark").foregroundStyle(.orange)
                    }
                } header: {
                    Text("Diese Anlage wird gekoppelt")
                } footer: {
                    Text("Nur koppeln, wenn du den Code selbst in deiner DVhub-Oberfläche erzeugt hast.")
                }
                .accessibilityIdentifier("pairSummary")
            }

            if let err = model.storageError {
                SwiftUI.Section { Label(err, systemImage: "exclamationmark.triangle").foregroundStyle(.orange) }
            }

            SwiftUI.Section { status }
        }
        .navigationTitle(onboarding ? String(localized: "Willkommen") : String(localized: "Anlage koppeln"))
        .auroraList(demoStrip: false)
        .toolbar {
            if !onboarding {
                // Symbol und Titel: So kann das System den Knopf auch in eine senkrechte Leiste legen.
                ToolbarItem(placement: .cancellationAction) { Button { dismiss() } label: { Label("Schließen", systemImage: "xmark") } }
            }
        }
        .sheet(isPresented: $scanning) {
            QRScannerView { code in
                scanning = false
                text = code
                start(code)
            }
            .ignoresSafeArea()
        }
        .onAppear {
            if let link = initialText ?? model.pendingPairLink, text.isEmpty { take(link) }
        }
        .onChange(of: model.pendingPairLink) { _, link in
            if let link { take(link) }
        }
        .onChange(of: model.pairState) { _, s in
            if case .done = s, !onboarding {
                Task { try? await Task.sleep(nanoseconds: 1_200_000_000); dismiss() }
            }
        }
    }

    private var parsed: PairPayload? { try? PairPayload(text) }

    static func hosts(_ urls: [String]) -> [String] {
        urls.compactMap { URL(string: $0) }.compactMap { u -> String? in
            guard let host = u.host else { return nil }
            return u.port.map { "\(host):\($0)" } ?? host
        }
    }

    /// Link von außen: nur anzeigen. Starten erst nach „Koppeln“ — außer im
    /// Debug-Test mit Startargument.
    private func take(_ link: String) {
        text = link
        if model.pendingPairAutoStart {
            model.pendingPairAutoStart = false
            start(link)
        }
    }

    private var busy: Bool {
        if model.pairInFlight { return true }
        switch model.pairState {
        case .connecting, .waitingForApproval: return true
        default: return false
        }
    }

    @ViewBuilder private var status: some View {
        switch model.pairState {
        case .idle:
            Text("Der Code gilt 5 Minuten und nur für ein Gerät.").font(.footnote).foregroundStyle(.secondary)
        case .connecting:
            HStack { ProgressView(); Text("Verbinde mit der Anlage …") }
        case .waitingForApproval(let name, let code):
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .top) {
                    ProgressView()
                    VStack(alignment: .leading) {
                        Text("Warte auf Freigabe in DVhub …").font(.headline)
                        Text("Bestätige die Kopplung in der Oberfläche von \(name.isEmpty ? "DVhub" : name).")
                            .font(.footnote).foregroundStyle(.secondary)
                    }
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text("Vergleichscode").font(.caption).foregroundStyle(.secondary)
                    Text(Self.grouped(code))
                        .font(.system(.largeTitle, design: .monospaced).weight(.semibold))
                        .lineLimit(1).minimumScaleFactor(0.5)
                        // Ziffer für Ziffer vorlesen, nicht als Zahl.
                        .accessibilityLabel(Text(code.map(String.init).joined(separator: " ")))
                        .accessibilityIdentifier("pairCode")
                    Text("Muss in DVhub genauso stehen. Steht dort ein anderer Code: ablehnen.")
                        .font(.footnote).foregroundStyle(.secondary)
                }
            }
            .accessibilityIdentifier("waitingForApproval")
        case .done(let name):
            Label("Gekoppelt mit \(name)", systemImage: "checkmark.seal.fill").foregroundStyle(.green)
        case .failed(let msg):
            Label(msg, systemImage: "xmark.octagon.fill").foregroundStyle(.red)
        }
    }

    /// „637690“ → „637 690“
    static func grouped(_ code: String) -> String {
        code.count == 6 ? String(code.prefix(3)) + " " + String(code.suffix(3)) : code
    }

    private func start(_ code: String) {
        guard !busy else { return }
        let c = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !c.isEmpty else { return }
        model.pendingPairLink = nil
        model.startPairing(qr: c)
    }
}

/// Kamera-Scanner für QR-Codes (VisionKit). Nur auf echten Geräten verfügbar.
struct QRScannerView: UIViewControllerRepresentable {
    let onCode: (String) -> Void

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let vc = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])],
            qualityLevel: .balanced, recognizesMultipleItems: false,
            isHighFrameRateTrackingEnabled: false, isHighlightingEnabled: true
        )
        vc.delegate = context.coordinator
        try? vc.startScanning()
        return vc
    }

    func updateUIViewController(_ vc: DataScannerViewController, context: Context) {}

    func makeCoordinator() -> Coordinator { Coordinator(onCode: onCode) }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        let onCode: (String) -> Void
        private var delivered = false
        init(onCode: @escaping (String) -> Void) { self.onCode = onCode }

        func dataScanner(_ scanner: DataScannerViewController, didAdd items: [RecognizedItem], allItems: [RecognizedItem]) {
            for item in items {
                if case .barcode(let b) = item, let s = b.payloadStringValue, s.hasPrefix(pairPrefix), !delivered {
                    delivered = true
                    scanner.stopScanning()
                    onCode(s)
                }
            }
        }
    }
}
