// TariffCard.kt: „Arbeitspreis“ (Woche, Monat, Jahr). Alle Zahlen kommen fertig von der Box;
// Auswahl und Zustände: TariffReport, Beschreibung: ios/docs/ANSICHTEN.md. Wie TariffCard.swift.

package capital.bikinibottom.dvhub.ui.history

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.TariffReport
import capital.bikinibottom.dvhub.plant.TariffReport.CompareState
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.MetricValue
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.ValueRow
import kotlin.math.abs

@Composable
private fun tint(v: Double?): Color? = when {
    v == null || v == 0.0 -> null
    v > 0 -> Brand.colors.green
    else -> Brand.colors.orange
}

private fun savings(eur: Double?): String = when {
    eur == null -> Format.NONE
    eur == 0.0 -> Format.euro(0.0)
    eur > 0 -> tr("%@ gespart", Format.euro(eur))
    else -> tr("%@ mehr bezahlt", Format.euro(-eur))
}

private fun shift(ct: Double?): String = when {
    ct == null -> Format.NONE
    ct == 0.0 -> Format.ctPerKwh(0.0)
    ct > 0 -> tr("%@ günstiger", Format.ctPerKwh(ct))
    else -> tr("%@ teurer", Format.ctPerKwh(-ct))
}

/** Fehlt für einen Teil des Bezugs der Preis, steht es dabei (wie im Web). */
private fun pricedHint(r: TariffReport): String? {
    val all = r.importKwh ?: return null
    val priced = r.pricedKwh
    return if (priced == null || priced >= all - 0.005) Format.energy(all)
    else tr("%@, davon %@ mit Preis", Format.energy(all), Format.energy(priced))
}

@Composable
fun TariffCard(r: TariffReport) {
    val c = Brand.colors
    val small = MaterialTheme.typography.bodySmall
    GlassCard(Modifier.testTag("tariffCard"), tint = c.pink) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Eyebrow(tr("Arbeitspreis"), icon = Symbols.Euro, tint = c.pink)
            Column(Modifier.semantics(mergeDescendants = true) {}) {
                MetricValue(Format.ctPerKwh(r.averageCt))
                Text(tr("Durchschnitt je bezogener kWh, über alle Tarife"), color = c.text2, style = MaterialTheme.typography.bodyMedium)
            }
            val shiftTint = tint(r.shiftCt)
            val p14aTint = tint(r.p14aSavedEur)
            Column {
                Rows(
                    buildList {
                        add { ValueRow(tr("Bezugskosten"), Format.euro(r.importCostEur), hint = pricedHint(r)) }
                        if (r.dynamicAverageCt != null || r.slotAverageCt != null) {
                            add { ValueRow(tr("Dynamischer Tarif, bezahlt je kWh"), Format.ctPerKwh(r.dynamicAverageCt)) }
                            add {
                                ValueRow(
                                    tr("Durchschnitt je Viertelstunde"), Format.ctPerKwh(r.slotAverageCt),
                                    hint = tr("jede Viertelstunde zählt gleich, egal wie viel bezogen wurde"),
                                )
                            }
                            add {
                                ValueRow(
                                    tr("Lastverschiebung"), shift(r.shiftCt), tint = shiftTint,
                                    hint = tr("bezahlter Preis im Vergleich zum Durchschnitt je Viertelstunde"),
                                )
                            }
                        }
                        r.baseFeeEur?.let { add { ValueRow(tr("Grundgebühr (nicht im Arbeitspreis)"), Format.euro(it)) } }
                        r.costWithFeeEur?.let { add { ValueRow(tr("Kosten mit Grundgebühr"), Format.euro(it)) } }
                        r.p14aSavedEur?.let { add { ValueRow(tr("§14a im dynamischen Tarif"), savings(it), tint = p14aTint) } }
                    },
                )
            }
            Compare(r)
            r.estimatedSharePct?.takeIf { it > 0 }?.let {
                val amount = "${Format.percent(it)} (${Format.energy(r.estimatedImportKwh)})"
                Text(
                    if (r.estimatedExcluded) tr("%@ des Bezugs haben nur einen geschätzten Anbieterpreis und sind nicht mitgezählt.", amount)
                    else tr("%@ des Bezugs sind mit geschätztem Anbieterpreis gerechnet.", amount),
                    color = c.text2, style = small,
                )
            }
            r.marketPremiumEur?.takeIf { abs(it) > 0.004 }?.let {
                Text(
                    tr("Marktprämie der Einspeisung: %@. Sie steht für sich und steckt in keinem Wert dieser Karte.", Format.euro(it)),
                    color = c.text2, style = small,
                )
            }
        }
    }
}

@Composable
private fun Compare(r: TariffReport) {
    val c = Brand.colors
    val best = r.comparison
    Column(Modifier.semantics(mergeDescendants = true) {}.testTag("tariffCompare"), Arrangement.spacedBy(4.dp)) {
        Text(tr("Vergleich mit einem Festpreis"), style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold)
        if (r.compareState == CompareState.COMPARED && best != null) {
            Text(
                savings(best.savingsEur), color = tint(best.savingsEur) ?: c.text,
                style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold,
            )
        }
        val text = when (r.compareState) {
            CompareState.FIXED_ONLY -> tr("Im Zeitraum galt nur ein Festtarif – kein Vergleich.")
            CompareState.NO_PRICES -> tr("Für den dynamischen Tarif fehlen Preise – kein Vergleich möglich.")
            CompareState.NO_REFERENCE -> tr("Kein Vergleichspreis eingetragen. Das geht nur in DVhub unter „Strompreise“.")
            CompareState.NO_IMPORT -> tr("Kein Netzbezug im dynamischen Tarif – nichts zu vergleichen.")
            CompareState.COMPARED -> best?.let {
                tr(
                    "Dynamisch bezahlt: %@. Mit Festpreis %@ bei gleicher Menge (%@): %@. Nur Arbeitspreis, ohne Grundgebühr.",
                    Format.euro(it.actualEur), Format.ctPerKwh(it.fixedCt), Format.energy(it.importKwh), Format.euro(it.fixedEur),
                )
            }.orEmpty()
        }
        Text(text, color = c.text2, style = MaterialTheme.typography.bodySmall)
    }
}
