// HistoryFiguresTest.kt: Zahlenkarten der Historie, gerechnet wie dvhub/public/history.js, und
// Vergleich nur mit demselben Abschnitt. Wie HistoryFiguresTests.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.plant.HistoryComparison.Scope
import capital.bikinibottom.dvhub.plant.demo.DemoPlant
import capital.bikinibottom.dvhub.plant.demo.DemoState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class HistoryFiguresTest {
    private fun figures(vararg v: Pair<String, Number>) = HistoryFigures(v.associate { (k, n) -> k to n.toDouble() })

    // ── Rechnung wie im Web ─────────────────────────────────────────────────

    @Test
    fun moneyLikeWeb() {
        val f = figures(
            "exportRevenueEur" to 12.345, "gridCostEur" to 4.561, "importCostEur" to 99, "pvCostEur" to 1.2, "batteryCostEur" to 0.8,
            "avoidedImportGrossEur" to 9.5, "netEur" to 5.8,
        )
        assertClose(4.56, f.importCostEur, message = "gridCostEur geht vor importCostEur")
        assertClose(7.79, f.netEur, message = "Einnahmen − gerundeter Netzbezug, nicht das Feld netEur")
        assertClose(7.784, f.netEurUnrounded)
        assertClose(2.0, f.generationCostEur)
        assertClose(15.29, f.grossReturnEur, message = "ohne grossReturnEur: Netto + (vermieden − Gestehung)")
        assertClose(-3.46, figures("grossReturnEur" to -3.456).grossReturnEur)
        assertClose(3.0, figures("importCostEur" to 3).importCostEur)
    }

    @Test
    fun roundingIsSymmetric() {
        assertClose(1.01, HistoryFigures.round2(1.005))
        assertClose(-1.01, HistoryFigures.round2(-1.005))
        assertEquals(0.0, HistoryFigures.round2(-0.001), 0.0)
    }

    @Test
    fun missingValueStaysMissing() {
        val f = figures("exportRevenueEur" to 2)
        for ((name, v) in listOf("netto" to f.netEur, "verlust" to f.batteryLossKwh, "bilanz" to f.grossReturnEur, "autarkie" to f.autarkyPct)) {
            assertNull(name, v)
        }
        assertNull(f.importSplit)
        assertFalse(f.hasCurtailment || f.hasDirectMarketing)
        val empty = HistorySummary(
            HistoryPeriod.DAY, "2026-12-01", mapOf("exportRevenueEur" to 0.0, "gridCostEur" to 0.0, "pvKwh" to 0.0),
            emptyList(), emptyList(), slotCount = 0,
        )
        assertNull("Tag ohne eine einzige Viertelstunde: keine Nullen", HistoryFigures(empty).pvKwh)
        assertNull(HistoryFigures(empty).netEur)
    }

    @Test
    fun importSplitAddsUpToMeter() {
        val f = figures("importKwh" to 10, "gridShareKwh" to 6, "gridToBatteryKwh" to 2.5, "secondGridToBatteryKwh" to 0.5)
        assertEquals(HistoryFigures.ImportSplit(6.0, 3.0, 1.0), f.importSplit)
        assertEquals(
            HistoryFigures.ImportSplit(5.0, 0.0, 0.0),
            figures("importKwh" to 5, "gridShareKwh" to 6, "gridToBatteryKwh" to 2).importSplit,
        )
    }

    /** Die Einnahmen enthalten den zweiten Akku: Die Zeile „Akku“ auch, sonst ergibt Solar + Akku sie nicht. */
    @Test
    fun secondBatteryCountsInTheBatteryRevenue() {
        val f = figures(
            "exportRevenueEur" to 3, "exportPvRevenueEur" to 1, "exportBatteryRevenueEur" to 1, "exportSecondBatteryRevenueEur" to 1,
        )
        assertClose(2.0, f.exportBatteryRevenueEur)
        assertClose(f.revenueEur!!, f.exportPvRevenueEur!! + f.exportBatteryRevenueEur!!)
        assertClose(1.0, figures("exportBatteryRevenueEur" to 1).exportBatteryRevenueEur, message = "ohne zweiten Akku")
        assertNull(figures("exportSecondBatteryRevenueEur" to 1).exportBatteryRevenueEur)
    }

    @Test
    fun batteryLossSubtractsStoredEnergy() {
        val f = figures(
            "batteryChargeKwh" to 20, "batteryDischargeKwh" to 12, "batteryStoredDeltaKwh" to 6,
            "pvKwh" to 30, "importKwh" to 5, "loadKwh" to 20, "exportKwh" to 6,
        )
        assertClose(2.0, f.batteryLossKwh)
        assertClose(85.71, f.batteryEfficiencyPct)
        assertClose(3.0, f.totalLossKwh)
        assertClose(8.0, figures("batteryChargeKwh" to 20, "batteryDischargeKwh" to 12).batteryLossKwh, message = "wie im Web")
    }

    @Test
    fun secondBatteryCountsAsBattery() {
        val f = figures("loadKwh" to 10, "pvShareKwh" to 4, "batteryShareKwh" to 2, "secondBatteryShareKwh" to 1, "gridShareKwh" to 3)
        assertClose(3.0, f.loadFromBatteryKwh)
        assertClose(70.0, f.autarkyPct)
    }

    @Test
    fun curtailmentAndMarketing() {
        val f = figures("curtailedPvKwh" to 4, "negPriceQuarterHourCount" to 8, "avgSpotPriceCtKwh" to 5, "dvRevenueEur" to 3)
        assertTrue(f.hasCurtailment)
        assertClose(0.2, f.curtailedValueEur)
        assertFalse("dvRevenueEur allein ist nur der Börsenerlös", f.hasDirectMarketing)
        assertTrue(figures("dvRevenueEur" to 3, "marketPremiumEur" to 1).hasDirectMarketing)
        assertFalse(figures("curtailedPvKwh" to 0, "negPriceQuarterHourCount" to 0).hasCurtailment)
    }

    @Test
    fun fixedFeedInIsNotDirectMarketing() {
        val f = figures("exportRevenueEur" to 28.74, "fixedFeedInCtKwh" to 28.74)
        assertFalse(f.hasDirectMarketing)
        assertClose(28.74, f.fixedFeedInCt)
        assertNull(figures("dvRevenueEur" to 3, "marketPremiumEur" to 1).fixedFeedInCt)
    }

    // ── Vergleich ───────────────────────────────────────────────────────────

    private fun slots(day: Instant, count: Int, revenue: Double, skip: IntRange = IntRange.EMPTY) =
        (0 until count).filter { it !in skip }.map { i ->
            HistoryRow("$i", "", day.plusSeconds(i * 900L), mapOf("exportRevenueEur" to revenue, "gridCostEur" to 0.01, "pvKwh" to 0.5))
        }

    private fun day(date: String, rows: List<HistoryRow>) =
        HistorySummary(HistoryPeriod.DAY, date, mapOf("exportRevenueEur" to 999.0, "gridCostEur" to 1.0), rows, emptyList())

    private val yesterday = day("2026-12-21", slots(local(2026, 12, 21, 0), 96, 0.1))
    private fun make(cur: HistorySummary, prev: HistorySummary, now: Instant) = HistoryComparison.make(cur, prev, now, BERLIN)

    @Test
    fun runningDayComparesOnlyUpToTheSameTime() {
        val today = day("2026-12-22", slots(local(2026, 12, 22, 0), 43, 0.2))
        // 10:37: Die Viertelstunde ab 10:30 läuft noch.
        val c = make(today, yesterday, local(2026, 12, 22, 10, 37))!!
        assertEquals(Scope.UntilMinute(10 * 60 + 30), c.scope)
        assertClose(4.2, c.delta(HistoryFigures::revenueEur), message = "42 Viertelstunden, nicht der ganze Vortag")
        assertNull("Anteile kennt die Box je Viertelstunde nicht", c.delta(HistoryFigures::autarkyPct))
        assertNull(c.delta(HistoryFigures::batteryLossKwh))
    }

    @Test
    fun nothingToCompareRightAfterMidnightOrWithGaps() {
        val start = local(2026, 12, 22, 0)
        assertNull(make(day("2026-12-22", slots(start, 1, 1.0)), yesterday, local(2026, 12, 22, 0, 9)))
        val gaps = day("2026-12-22", slots(start, 40, 1.0, skip = 4..19))
        assertNull("vier Stunden fehlen", make(gaps, yesterday, local(2026, 12, 22, 10)))
        assertNull(make(day("2026-12-22", slots(start, 40, 1.0)), day("2026-12-21", emptyList()), local(2026, 12, 22, 10)))
    }

    private fun month(y: Int, m: Int, days: Int, revenue: Double, skip: Int? = null, slotCount: Int? = null): HistorySummary {
        val rows = (1..days).filter { it != skip }.map { d ->
            val key = "%04d-%02d-%02d".format(y, m, d)
            HistoryRow(key, key, null, mapOf("exportRevenueEur" to revenue, "gridCostEur" to 1.0, "loadKwh" to 10.0, "gridShareKwh" to 4.0, "cycles" to 0.5))
        }
        return HistorySummary(
            HistoryPeriod.MONTH, "%04d-%02d-01".format(y, m), mapOf("exportRevenueEur" to 500.0, "gridCostEur" to 50.0),
            rows, emptyList(), slotCount = slotCount,
        )
    }

    private val december = month(2026, 12, 22, 3.0)
    private val november = month(2026, 11, 30, 2.0)
    private val tenOClock = local(2026, 12, 22, 10)

    @Test
    fun runningMonthComparesCompletedDays() {
        val c = make(december, november, local(2026, 12, 22, 10, 37))!!
        assertEquals("der heutige Tag zählt nicht", Scope.First(21), c.scope)
        assertClose(21.0, c.delta(HistoryFigures::netEur))
        assertClose(0.0, c.delta(HistoryFigures::autarkyPct))
        assertClose(10.5, c.current.cycles)
    }

    /** Die Zahlen sind von gestern 10 Uhr: Der 22. war damals nicht abgeschlossen, auch wenn er es jetzt ist. */
    @Test
    fun comparisonCountsOnlyWhatWasClosedWhenLoaded() {
        val cur = month(2026, 12, 22, 3.0, slotCount = 21 * 96 + 40).copy(loadedAt = local(2026, 12, 22, 10))
        assertEquals(Scope.First(21), make(cur, november, local(2026, 12, 23, 10))!!.scope)
    }

    @Test
    fun missingDayPreventsComparison() {
        assertNull(make(december, month(2026, 11, 30, 2.0, skip = 7), tenOClock))
        assertNull(make(month(2026, 12, 22, 3.0, skip = 3), november, tenOClock))
    }

    @Test
    fun fieldMissingInOneRowHasNoDelta() {
        val rows = december.rows.mapIndexed { i, r -> if (i == 4) r.copy(values = r.values - "exportRevenueEur") else r }
        val c = make(december.copy(rows = rows), november, tenOClock)!!
        assertNull(c.delta(HistoryFigures::revenueEur))
        assertNull(c.delta(HistoryFigures::netEur))
        assertNotNull(c.delta(HistoryFigures::importCostEur))
    }

    @Test
    fun longerRunningMonthStopsAtLengthOfPrevious() {
        // 31. März gegen Februar: Verglichen werden 28 Tage.
        val c = make(month(2027, 3, 31, 3.0), month(2027, 2, 28, 2.0), local(2027, 3, 31, 12))!!
        assertEquals(Scope.First(28), c.scope)
    }

    @Test
    fun finishedPeriodsUseTheBoxFigures() {
        val cur = month(2026, 11, 30, 3.0, slotCount = 2880)
        val now = local(2026, 12, 22, 0)
        val c = make(cur, month(2026, 10, 31, 2.0, slotCount = 2980), now)!!
        assertEquals(Scope.Whole, c.scope)
        assertClose(500.0, c.current.revenueEur)
        assertNull("zwei Drittel des Vormonats fehlen", make(cur, month(2026, 10, 31, 2.0, slotCount = 900), now))
    }

    @Test
    fun otherPeriodIsRefused() {
        assertNull("nicht der direkt vorige Monat", make(december, month(2026, 10, 31, 2.0), tenOClock))
        assertNull(make(december, day("2026-12-21", emptyList()), tenOClock))
    }

    @Test
    fun batteryLossDeltaNeedsStoredEnergyOnBothSides() {
        val a = figures("batteryChargeKwh" to 20, "batteryDischargeKwh" to 12, "batteryStoredDeltaKwh" to 6)
        val b = figures("batteryChargeKwh" to 20, "batteryDischargeKwh" to 12)
        assertNull(HistoryComparison(Scope.Whole, a, b).delta(HistoryFigures::batteryLossKwh))
        assertClose(0.0, HistoryComparison(Scope.Whole, a, a).delta(HistoryFigures::batteryLossKwh))
    }

    // ── Demo füllt die Karten ───────────────────────────────────────────────

    @Test
    fun demoFillsEveryCard() {
        val plant = DemoPlant(DemoState(local(2026, 11, 24, 10)), BERLIN)
        val now = local(2026, 11, 24, 14)
        for (view in HistoryPeriod.entries) {
            val body = plant.respond("GET", "/api/history/summary?view=${view.param}&date=2026-11-24&lean=1", null, now).body
            val f = HistoryFigures(HistorySummary.from(body, view, "2026-11-24", BERLIN)!!)
            for ((name, v) in listOf(
                "netto" to f.netEur, "vermieden" to f.avoidedEur, "gestehung" to f.generationCostEur, "bilanz" to f.grossReturnEur,
                "autarkie" to f.autarkyPct, "verlust" to f.batteryLossKwh, "zyklen" to f.cycles, "ausPv" to f.loadFromPvKwh,
            )) assertNotNull("$view $name", v)
            // Die Box rechnet die Gesamtbilanz selbst; der Rechenweg der Karte muss dasselbe ergeben.
            assertClose(f.netEur!! + f.avoidedEur!! - f.generationCostEur!!, f.grossReturnEur, 0.03, "$view")
            assertClose(f.loadKwh!!, f.loadFromPvKwh!! + f.loadFromBatteryKwh!! + f.loadFromGridKwh!!, 0.05, "$view")
            assertTrue("$view", f.batteryLossKwh!! >= 0)
            assertEquals("$view", view == HistoryPeriod.MONTH || view == HistoryPeriod.YEAR, f.hasDirectMarketing)
        }
    }
}
