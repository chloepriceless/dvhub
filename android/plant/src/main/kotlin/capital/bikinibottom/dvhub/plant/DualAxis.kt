// DualAxis.kt: ct/kWh links und kW rechts mit gemeinsamer Nulllinie und gemeinsamem Raster.
// Beschreibung: ios/docs/ANSICHTEN.md, „Preis und Energie in einem Diagramm“.

package capital.bikinibottom.dvhub.plant

import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.log10
import kotlin.math.max
import kotlin.math.pow

/** Gezeichnet wird auf der ct-Achse. `plot` rechnet eine Leistung auf sie um. */
data class DualAxis(
    /** Teilung je Rasterschritt. */
    val ctStep: Double,
    val kwStep: Double,
    /** Rasterschritte über und unter der Nulllinie. */
    val stepsUp: Int,
    val stepsDown: Int,
) {
    val minCt: Double get() = -stepsDown * ctStep
    val maxCt: Double get() = stepsUp * ctStep

    /** Rasterlinien von unten nach oben. Beide Listen meinen dieselben Linien. */
    val ctTicks: List<Double> get() = (-stepsDown..stepsUp).map { it * ctStep }
    val kwTicks: List<Double> get() = (-stepsDown..stepsUp).map { it * kwStep }

    fun plot(kw: Double): Double = kw / kwStep * ctStep

    /** Ausschlag einer Reihe von null aus, beide Werte positiv. */
    private class Extent(val down: Double, val up: Double) {
        val span: Double get() = down + up

        fun candidates(): List<Double> {
            val base = 10.0.pow(floor(log10(max(span, MIN_SPAN))) - 1)
            return DIVISIONS.map { it * base }
        }

        /** Anteil der Höhe, den die Reihe nutzt. */
        fun use(steps: Int, step: Double): Double = max(span, 1e-6) / (steps * step)
    }

    companion object {
        private val DIVISIONS = listOf(1.0, 2.0, 2.5, 5.0, 10.0, 20.0, 25.0, 50.0)
        private const val MAX_STEPS = 7
        private const val MIN_SPAN = 0.5

        /**
         * Die Teilung, bei der beide Reihen die Höhe am besten nutzen. Bei Gleichstand gewinnt
         * das feinere Raster. `ct` und `kw` sind der kleinste und größte Wert der Reihe, null
         * ohne Werte. Ohne beide Reihen gibt es keine Achse.
         */
        fun fit(ct: ClosedFloatingPointRange<Double>?, kw: ClosedFloatingPointRange<Double>?): DualAxis? {
            val price = extent(ct)
            val power = extent(kw)
            if (price == null && power == null) return null
            var best: DualAxis? = null
            var bestScore = 0.0
            for (ctStep in price?.candidates() ?: listOf(1.0)) {
                for (kwStep in power?.candidates() ?: listOf(1.0)) {
                    val up = maxOf(1, steps(price?.up, ctStep), steps(power?.up, kwStep))
                    val down = max(steps(price?.down, ctStep), steps(power?.down, kwStep))
                    val steps = up + down
                    if (steps > MAX_STEPS) continue
                    val use = (price?.use(steps, ctStep) ?: 1.0) * (power?.use(steps, kwStep) ?: 1.0)
                    val score = use + steps * 1e-6
                    if (best == null || score > bestScore + 1e-12) {
                        best = DualAxis(ctStep, kwStep, up, down)
                        bestScore = score
                    }
                }
            }
            return best
        }

        private fun extent(range: ClosedFloatingPointRange<Double>?): Extent? =
            range?.takeIf { it.start.isFinite() && it.endInclusive.isFinite() }
                ?.let { Extent(down = max(0.0, -it.start), up = max(0.0, it.endInclusive)) }

        private fun steps(value: Double?, step: Double): Int =
            if (value == null) 0 else ceil(value / step - 1e-9).toInt()
    }
}
