// FigureChangeTest.kt: Vergleich mit Pfeil und Wertung, Anteile zu 100 %. Wie FigureChangeTests.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.plant.FigureChange.Direction
import capital.bikinibottom.dvhub.plant.FigureChange.Verdict
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.util.Locale
import kotlin.random.Random

class FigureChangeTest {
    private fun euro(v: Double) = "%.2f €".format(Locale.ROOT, v)
    private fun change(f: Figure, d: Double) = FigureChange.make(f, d, ::euro)

    @Test
    fun directionOfJudgementPerFigure() {
        val good = listOf<Figure>(
            HistoryFigures::netEur, HistoryFigures::grossReturnEur, HistoryFigures::revenueEur, HistoryFigures::avoidedEur,
            HistoryFigures::autarkyPct, HistoryFigures::pvKwh, HistoryFigures::fullLoadHours, HistoryFigures::dvRevenueEur,
        )
        val bad = listOf<Figure>(
            HistoryFigures::importCostEur, HistoryFigures::importKwh, HistoryFigures::batteryLossKwh, HistoryFigures::curtailedKwh,
        )
        val neutral = listOf<Figure>(
            HistoryFigures::loadKwh, HistoryFigures::exportKwh, HistoryFigures::cycles, HistoryFigures::generationCostEur,
        )
        for (f in good) assertEquals(f.name, listOf(Verdict.BETTER, Verdict.WORSE), listOf(1.0, -1.0).map { change(f, it).verdict })
        for (f in bad) assertEquals(f.name, listOf(Verdict.WORSE, Verdict.BETTER), listOf(1.0, -1.0).map { change(f, it).verdict })
        for (f in neutral) {
            assertEquals(f.name, Verdict.NONE, change(f, 1.0).verdict)
            assertEquals(Direction.UP, change(f, 1.0).direction)
        }
    }

    /** „Netzbezug −46,84 €“ und darunter „0,31 € mehr“: höhere Kosten, schlechter. */
    @Test
    fun costsReadAsMoreOrLessNotAsSign() {
        val c = change(HistoryFigures::importCostEur, 0.31)
        assertEquals("0.31 € mehr", c.text)
        assertEquals("0.31 € mehr als im vorigen Zeitraum, schlechter", c.spoken)
        assertEquals("2.00 € weniger als im vorigen Zeitraum, schlechter", change(HistoryFigures::netEur, -2.0).spoken)
        assertEquals("2.00 € mehr als im vorigen Zeitraum", change(HistoryFigures::loadKwh, 2.0).spoken)
    }

    @Test
    fun belowTheShownDigitNothingChanged() {
        assertEquals(FigureChange(Direction.SAME, Verdict.NONE, "0.00 €"), change(HistoryFigures::netEur, 0.004))
        assertEquals("unverändert", change(HistoryFigures::netEur, 0.004).text)
    }

    @Test
    fun missingFigureHasNoChange() {
        val c = HistoryComparison(
            HistoryComparison.Scope.Whole, HistoryFigures(mapOf("importKwh" to 5.0)), HistoryFigures(emptyMap()),
        )
        assertNull(c.change(HistoryFigures::importKwh, ::euro))
    }

    @Test
    fun sharesAddUpToHundred() {
        assertEquals(listOf(34, 33, 33), Shares.percent(listOf(1.0, 1.0, 1.0)))
        assertEquals("einzeln gerundet wären es 101 %", listOf(43, 28, 29), Shares.percent(listOf(42.5, 28.5, 29.0)))
        assertEquals(listOf(0, 100, 0), Shares.percent(listOf(0.0, 5.0, 0.0)))
        val random = Random(7)
        repeat(500) {
            val parts = List(3) { random.nextDouble(50.0) }
            assertEquals("$parts", 100, Shares.percent(parts)!!.sum())
        }
        assertNull(Shares.percent(listOf(0.0, 0.0, 0.0)))
        assertNull(Shares.percent(listOf(5.0, -1.0)))
    }

    /** Die Abschnitte des Balkens sind genau so breit wie die Prozente daneben. */
    @Test
    fun barWidthsMatchTheShownPercents() {
        assertEquals(listOf(30.0, 44.0, 26.0), Shares.widths(listOf(30, 44, 26), 104.0, 2.0))
        assertEquals("0 % ist kein Abschnitt", listOf(70.0, 30.0, 0.0), Shares.widths(listOf(70, 30, 0), 102.0, 2.0))
        assertEquals(listOf(297.0, 3.0, 0.0), Shares.widths(listOf(99, 1, 0), 302.0, 2.0))
        assertEquals(listOf(50.0, 0.0, 0.0), Shares.widths(listOf(100, 0, 0), 50.0, 2.0))
    }
}
