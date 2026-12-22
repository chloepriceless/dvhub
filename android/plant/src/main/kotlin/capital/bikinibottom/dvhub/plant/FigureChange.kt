// FigureChange.kt: der Unterschied einer Kennzahl zum vorigen Zeitraum, wohin er geht (Pfeil) und
// ob das gut ist. Dazu Anteile, die zusammen 100 % ergeben. Regeln für beide Apps:
// ios/docs/ANSICHTEN.md. Wie FigureChange.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.tr
import kotlin.math.abs
import kotlin.math.floor

data class FigureChange(
    val direction: Direction,
    val verdict: Verdict,
    /** Betrag des Unterschieds, fertig formatiert („0,31 €“). */
    val amount: String,
) {
    enum class Direction { UP, DOWN, SAME }

    /** NONE: Die Größe ist weder gut noch schlecht, oder sie hat sich nicht geändert. */
    enum class Verdict { BETTER, WORSE, NONE }

    /**
     * Kurz auf der Karte: „0,31 € mehr“. Die Richtung meint immer die Größe selbst, nie das
     * Vorzeichen auf der Karte: Kosten stehen dort mit Minus, „mehr“ heißt trotzdem höhere Kosten.
     */
    val text: String
        get() = when (direction) {
            Direction.UP -> tr("%@ mehr", amount)
            Direction.DOWN -> tr("%@ weniger", amount)
            Direction.SAME -> tr("unverändert")
        }

    /** Für die Sprachausgabe, samt Wertung: „0,31 € mehr als im vorigen Zeitraum, schlechter“. */
    val spoken: String
        get() {
            val what = when (direction) {
                Direction.UP -> tr("%@ mehr als im vorigen Zeitraum", amount)
                Direction.DOWN -> tr("%@ weniger als im vorigen Zeitraum", amount)
                Direction.SAME -> tr("unverändert zum vorigen Zeitraum")
            }
            return when (verdict) {
                Verdict.BETTER -> "$what, ${tr("besser")}"
                Verdict.WORSE -> "$what, ${tr("schlechter")}"
                Verdict.NONE -> what
            }
        }

    companion object {
        private val moreIsGood: Set<Figure> = setOf(
            HistoryFigures::netEur, HistoryFigures::grossReturnEur, HistoryFigures::revenueEur,
            HistoryFigures::avoidedEur, HistoryFigures::autarkyPct, HistoryFigures::pvKwh,
            HistoryFigures::fullLoadHours, HistoryFigures::dvRevenueEur,
        )
        private val moreIsBad: Set<Figure> = setOf(
            HistoryFigures::importCostEur, HistoryFigures::importKwh, HistoryFigures::batteryLossKwh,
            HistoryFigures::curtailedKwh,
        )

        /**
         * `format`: wie die Zahl auf der Karte steht. Was dort auf 0 gerundet würde, gilt als
         * unverändert. Verbrauch, Einspeisung, Zyklen und Gestehungskosten bleiben ohne Wertung.
         */
        fun make(figure: Figure, delta: Double, format: (Double) -> String): FigureChange {
            val amount = format(abs(delta))
            if (amount == format(0.0)) return FigureChange(Direction.SAME, Verdict.NONE, amount)
            val up = delta > 0
            val verdict = when (figure) {
                in moreIsGood -> if (up) Verdict.BETTER else Verdict.WORSE
                in moreIsBad -> if (up) Verdict.WORSE else Verdict.BETTER
                else -> Verdict.NONE
            }
            return FigureChange(if (up) Direction.UP else Direction.DOWN, verdict, amount)
        }
    }
}

object Shares {
    /**
     * Ganze Prozente, die zusammen genau 100 ergeben: Erst wird abgerundet, die fehlenden Punkte
     * gehen an die größten Reste (bei Gleichstand an den größeren Anteil). null ohne Summe oder
     * mit einem negativen Teil.
     */
    fun percent(parts: List<Double>): List<Int>? {
        val total = parts.sum()
        if (!(total > 0 && total.isFinite()) || parts.any { it < 0 }) return null
        val exact = parts.map { it / total * 100 }
        val out = exact.map { floor(it).toInt() }.toMutableList()
        val order = exact.indices.sortedWith { a, b ->
            val ra = exact[a] - floor(exact[a])
            val rb = exact[b] - floor(exact[b])
            if (abs(ra - rb) > 1e-9) rb.compareTo(ra) else exact[b].compareTo(exact[a])
        }
        for (i in order.take((100 - out.sum()).coerceAtLeast(0))) out[i]++
        return out
    }

    /**
     * Breiten der Abschnitte eines Balkens: genau die angezeigten Prozente der Breite, die nach
     * den Lücken bleibt. 0 % ist kein Abschnitt und braucht auch keine Lücke.
     */
    fun widths(percents: List<Int>, total: Double, gap: Double): List<Double> {
        val room = (total - gap * (percents.count { it > 0 } - 1).coerceAtLeast(0)).coerceAtLeast(0.0)
        return percents.map { room * it.coerceAtLeast(0) / 100 }
    }
}
