// Tariff.kt: was die Einspeisung bringt und was der Bezug kostet. Wie Control.swift.
//
// Quelle: userEnergyPricing.slots → dvhub/user-energy-pricing.js slotComparison()

package capital.bikinibottom.dvhub.plant

import java.time.Instant

/** Eine Viertelstunde (oder Stunde) mit beiden Preisen. */
data class TariffPoint(
    val start: Instant,
    val end: Instant,
    /** Was die Einspeisung bringt: der Börsenpreis (so rechnet DVhub die Erlöse). */
    val exportCt: Double,
    /** Was der Bezug kostet: der eigene Tarif brutto, falls in DVhub eingerichtet. */
    val importCt: Double?,
) {
    val spreadCt: Double? get() = importCt?.let { it - exportCt }
    val seconds: Double get() = secondsBetween(start, end)

    operator fun contains(at: Instant): Boolean = at >= start && at < end
}

data class TariffStats(
    val meanExportCt: Double,
    val meanImportCt: Double,
    val meanSpreadCt: Double,
    val minSpread: TariffPoint,
    val maxSpread: TariffPoint,
)

object Tariff {
    /**
     * Börsenpreise eines Tages mit dem Bezugspreis der Box. Die Box kann in einem anderen Raster
     * liefern (Stunden statt Viertelstunden). Es zählt ihr Abschnitt, in dem der Beginn liegt.
     */
    fun points(market: List<PricePoint>, box: List<PricePoint>): List<TariffPoint> {
        val priced = box.filter { it.importCtKwh != null }.sortedBy { it.start }
        return market.map { m ->
            val own = priced.lastOrNull { m.start in it }
            TariffPoint(m.start, m.end, exportCt = m.ctKwh, importCt = own?.importCtKwh ?: m.importCtKwh)
        }
    }

    /** Zeitgewichtete Mittel über die Abschnitte mit Bezugspreis; ohne solche null. */
    fun stats(points: List<TariffPoint>): TariffStats? {
        class Both(val point: TariffPoint, val importCt: Double, val spread: Double)

        val both = points.mapNotNull { p -> p.importCt?.let { Both(p, it, it - p.exportCt) } }
        val low = both.minByOrNull { it.spread } ?: return null
        val high = both.maxByOrNull { it.spread } ?: return null
        val weight = both.sumOf { it.point.seconds }
        if (weight <= 0) return null
        val export = both.sumOf { it.point.exportCt * it.point.seconds } / weight
        val import = both.sumOf { it.importCt * it.point.seconds } / weight
        return TariffStats(export, import, import - export, low.point, high.point)
    }
}
