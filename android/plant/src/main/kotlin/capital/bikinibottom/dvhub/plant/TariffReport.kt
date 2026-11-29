// TariffReport.kt: was der Netzbezug in einer Woche, einem Monat oder einem Jahr gekostet hat.
// Beschreibung: ios/docs/ANSICHTEN.md, „Historie: Arbeitspreis“.
//
// Die Zahlen rechnet die Box (history-tariff.js finalizeTariffRow). Welche Felder gelten, steht
// in history.js renderTariffCard.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

data class TariffReport(
    /** Mengengewichteter Arbeitspreis über alle Tarife im Zeitraum. */
    val averageCt: Double?,
    val importKwh: Double?,
    /** Nur dieser Teil des Bezugs hat einen Preis. */
    val pricedKwh: Double?,
    val importCostEur: Double?,
    /** Gezahlt je kWh im dynamischen Tarif. */
    val dynamicAverageCt: Double?,
    /** Mittel aller Viertelstunden im dynamischen Tarif, gleich wie viel bezogen wurde. */
    val slotAverageCt: Double?,
    val compareState: CompareState,
    /** Nur bei `CompareState.COMPARED`. Sonst gibt es keine Ersparnis, auch nicht 0 €. */
    val comparison: Comparison?,
    /** Anteil des Bezugs mit geschätztem Anbieterpreis. */
    val estimatedSharePct: Double?,
    val estimatedImportKwh: Double?,
    /** Geschätzte Viertelstunden sind nicht mitgezählt. */
    val estimatedExcluded: Boolean,
    /** Grundgebühr, getrennt vom Arbeitspreis. Null, wenn sie für einen Tag fehlt. */
    val baseFeeEur: Double?,
    val costWithFeeEur: Double?,
    /** Was die §14a-Fenster im dynamischen Tarif gespart haben. Null ohne Fenster. */
    val p14aSavedEur: Double?,
    /** Marktprämie der Einspeisung. Sie steht für sich und steckt in keinem anderen Wert. */
    val marketPremiumEur: Double?,
) {
    /** Vergleich mit einem Festpreis bei gleichen Mengen. Nie ohne `fixedCt` und beide Beträge zeigen. */
    data class Comparison(
        /** Negativ: Der dynamische Tarif war teurer. */
        val savingsEur: Double,
        val fixedCt: Double,
        val fixedEur: Double?,
        val actualEur: Double?,
        val importKwh: Double?,
    )

    enum class CompareState {
        /** Im Zeitraum galt nur ein Festtarif. */
        FIXED_ONLY,

        /** Börsenpreise fehlen. */
        NO_PRICES,

        /** In DVhub ist kein Vergleichspreis eingetragen. */
        NO_REFERENCE,

        /** Kein Netzbezug im dynamischen Tarif. */
        NO_IMPORT,
        COMPARED,
    }

    /** Lastverschiebung in ct/kWh. Positiv: günstiger als das Mittel der Viertelstunden, negativ: teurer. */
    val shiftCt: Double?
        get() = if (slotAverageCt == null || dynamicAverageCt == null) null
        else rounded((slotAverageCt - dynamicAverageCt) * 100) / 100

    companion object {
        internal fun from(kpis: JsonObject): TariffReport? {
            val tariff = kpis["tariff"] as? JsonObject
            if (tariff == null && "userImportPriceWeightedCtKwh" !in kpis) return null
            // Ohne kpis.tariff (ältere Version) stehen dieselben Werte flach in kpis.
            fun pick(block: JsonElement?, key: String, flat: String): Double? =
                if (tariff != null) block[key].number else kpis[flat].number

            val compare = tariff["fixedCompare"]
            val savings = pick(compare, "savingsEur", "fixedCompareSavingsEur")
            val fixedCt = pick(compare, "ctKwh", "fixedCompareCtKwh")
            val dynamic = positive(kpis["variableTariffSlotCount"])
            val state = when {
                !dynamic -> CompareState.FIXED_ONLY
                savings == null && !positive(kpis["variablePriceSlotCount"]) -> CompareState.NO_PRICES
                savings == null -> CompareState.NO_REFERENCE
                fixedCt == null -> CompareState.NO_IMPORT
                else -> CompareState.COMPARED
            }
            val fee = tariff["baseFee"].takeIf { positive(it["days"]) && it["missingDays"].number == 0.0 }
            val p14a = tariff["p14a"].takeIf { positive(it["slots"]) }
            return TariffReport(
                averageCt = kpis["userImportPriceWeightedCtKwh"].number,
                importKwh = kpis["importKwh"].number,
                pricedKwh = kpis["userImportPriceWeightKwh"].number,
                importCostEur = kpis["importPricedCostEur"].number
                    ?: kpis["gridCostEur"].number ?: kpis["importCostEur"].number,
                dynamicAverageCt = if (dynamic) pick(tariff, "avgImportCtKwh", "variableImportCtKwh") else null,
                slotAverageCt = pick(tariff, "avgSlotCtKwh", "variablePriceAvgCtKwh"),
                compareState = state,
                comparison = if (state != CompareState.COMPARED || savings == null || fixedCt == null) null
                else Comparison(
                    savingsEur = savings,
                    fixedCt = fixedCt,
                    fixedEur = pick(compare, "fixedEur", "fixedCompareFixedEur"),
                    actualEur = pick(compare, "actualEur", "fixedCompareActualEur"),
                    importKwh = pick(compare, "importKwh", "fixedCompareImportKwh"),
                ),
                estimatedSharePct = tariff["estimatedSharePct"].number,
                estimatedImportKwh = tariff["estimatedImportKwh"].number,
                estimatedExcluded = tariff["excludeEstimated"].bool == true,
                baseFeeEur = fee["eur"].number,
                costWithFeeEur = tariff["allCostWithFeeEur"].number,
                p14aSavedEur = p14a["savedDynamicEur"].number,
                marketPremiumEur = kpis["marketPremiumEur"].number,
            )
        }

        private fun positive(count: JsonElement?): Boolean = count.number?.let { it > 0 } ?: false
    }
}
