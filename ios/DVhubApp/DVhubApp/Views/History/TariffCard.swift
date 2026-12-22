// TariffCard.swift — Historie „Arbeitspreis“ (Woche, Monat, Jahr): was der
// Netzbezug je kWh gekostet hat, was die Lastverschiebung gebracht hat und wie
// ein Festpreis abgeschnitten hätte. Alle Zahlen kommen fertig von der Box;
// Auswahl und Zustände: TariffReport im Paket, ios/docs/ANSICHTEN.md.

import SwiftUI
import DVhubLink

struct TariffCard: View {
    let report: TariffReport

    var body: some View {
        GlassCard(tint: Brand.pink) {
            VStack(alignment: .leading, spacing: 10) {
                Eyebrow(text: "Arbeitspreis", icon: "eurosign.arrow.circlepath", tint: Brand.pink)
                VStack(alignment: .leading, spacing: 2) {
                    MetricValue(value: Format.ctPerKwh(report.averageCt), style: .largeTitle, id: "tariffAverage")
                    Text("Durchschnitt je bezogener kWh, über alle Tarife").font(.subheadline).foregroundStyle(Brand.text2)
                }
                .accessibilityElement(children: .combine)
                rows
                comparison
                notes
            }
        }
        // Behälter: Sonst überschreibt die Kennung der Karte die ihrer Inhalte.
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tariffCard")
    }

    private var rows: some View {
        RowStack {
            ValueRow(label: "Bezugskosten", value: Format.euro(report.importCostEur), hint: pricedHint)
            if report.hasDynamic {
                ValueRow(label: "Dynamischer Tarif, bezahlt je kWh", value: Format.ctPerKwh(report.dynamicAverageCt))
                ValueRow(label: "Durchschnitt je Viertelstunde", value: Format.ctPerKwh(report.slotAverageCt),
                         hint: String(localized: "jede Viertelstunde zählt gleich, egal wie viel bezogen wurde"))
                ValueRow(label: "Lastverschiebung", value: shiftText, tint: tint(report.shiftCt),
                         hint: String(localized: "bezahlter Preis im Vergleich zum Durchschnitt je Viertelstunde"))
            }
            if let fee = report.baseFeeEur { ValueRow(label: "Grundgebühr (nicht im Arbeitspreis)", value: Format.euro(fee)) }
            if let cost = report.costWithFeeEur { ValueRow(label: "Kosten mit Grundgebühr", value: Format.euro(cost)) }
            if let saved = report.p14aSavedEur {
                ValueRow(label: "§14a im dynamischen Tarif", value: savingsText(saved), tint: tint(saved))
            }
        }
    }

    /// Fehlt für einen Teil des Bezugs der Preis, steht es dabei (wie im Web).
    private var pricedHint: String? {
        guard let all = report.importKwh else { return nil }
        guard let priced = report.pricedKwh, priced < all - 0.005 else { return Format.energy(all) }
        return String(localized: "\(Format.energy(all)), davon \(Format.energy(priced)) mit Preis")
    }

    private var shiftText: String {
        guard let shift = report.shiftCt else { return Format.none }
        if shift == 0 { return Format.ctPerKwh(0) }
        return shift > 0 ? String(localized: "\(Format.ctPerKwh(shift)) günstiger") : String(localized: "\(Format.ctPerKwh(-shift)) teurer")
    }

    private func savingsText(_ eur: Double) -> String {
        if eur == 0 { return Format.euro(0) }
        return eur > 0 ? String(localized: "\(Format.euro(eur)) gespart") : String(localized: "\(Format.euro(-eur)) mehr bezahlt")
    }

    private func tint(_ v: Double?) -> Color? {
        guard let v, v != 0 else { return nil }
        return v > 0 ? Brand.green : Brand.orange
    }

    @ViewBuilder private var comparison: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Vergleich mit einem Festpreis").font(.subheadline.weight(.semibold)).foregroundStyle(Brand.text)
            switch report.compareState {
            case .fixedOnly: Text("Im Zeitraum galt nur ein Festtarif – kein Vergleich.")
            case .noPrices: Text("Für den dynamischen Tarif fehlen Preise – kein Vergleich möglich.")
            case .noReference: Text("Kein Vergleichspreis eingetragen. Das geht nur in DVhub unter „Strompreise“.")
            case .noImport: Text("Kein Netzbezug im dynamischen Tarif – nichts zu vergleichen.")
            case .compared:
                if let c = report.comparison {
                    Label(savingsText(c.savingsEur), systemImage: c.savingsEur < 0 ? "arrow.up.right.circle.fill" : "checkmark.circle.fill")
                        .font(.headline).foregroundStyle(tint(c.savingsEur) ?? Brand.text)
                        .accessibilityIdentifier("tariffSavings")
                    Text("Dynamisch bezahlt: \(Format.euro(c.actualEur)). Mit Festpreis \(Format.ctPerKwh(c.fixedCt)) bei gleicher Menge (\(Format.energy(c.importKwh))): \(Format.euro(c.fixedEur)). Nur Arbeitspreis, ohne Grundgebühr.")
                }
            }
        }
        .font(.footnote)
        .foregroundStyle(Brand.text2)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("tariffCompare")
    }

    @ViewBuilder private var notes: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let share = report.estimatedSharePct, share > 0 {
                let amount = "\(Format.percent(share)) (\(Format.energy(report.estimatedImportKwh)))"
                Label(report.estimatedExcluded
                      ? String(localized: "\(amount) des Bezugs haben nur einen geschätzten Anbieterpreis und sind nicht mitgezählt.")
                      : String(localized: "\(amount) des Bezugs sind mit geschätztem Anbieterpreis gerechnet."),
                      systemImage: "questionmark.circle")
            }
            if let premium = report.marketPremiumEur, abs(premium) > 0.004 {
                Text("Marktprämie der Einspeisung: \(Format.euro(premium)). Sie steht für sich und steckt in keinem Wert dieser Karte.")
            }
        }
        .font(.caption2)
        .foregroundStyle(Brand.text2)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityIdentifier("tariffNotes")
    }
}
