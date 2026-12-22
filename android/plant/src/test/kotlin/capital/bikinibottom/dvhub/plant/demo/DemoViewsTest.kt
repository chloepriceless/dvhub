// Die Demo liefert Daten für die neuen Ansichten, gelesen mit denselben Modellen wie von der
// Box. Sie passen zu Leitstand, Historie, Fahrplan und Markt.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.BERLIN
import capital.bikinibottom.dvhub.plant.ChargePlan
import capital.bikinibottom.dvhub.plant.ChargePlanState
import capital.bikinibottom.dvhub.plant.DayEnergy
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.plant.EosPlan
import capital.bikinibottom.dvhub.plant.EosPlanAnswer
import capital.bikinibottom.dvhub.plant.HistoryPeriod
import capital.bikinibottom.dvhub.plant.HistorySummary
import capital.bikinibottom.dvhub.plant.ImportOutlook
import capital.bikinibottom.dvhub.plant.PowerSample
import capital.bikinibottom.dvhub.plant.ResidualOutlook
import capital.bikinibottom.dvhub.plant.StatusDetail
import capital.bikinibottom.dvhub.plant.TariffReport.CompareState
import capital.bikinibottom.dvhub.plant.assertClose
import capital.bikinibottom.dvhub.plant.local
import capital.bikinibottom.dvhub.plant.number
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class DemoViewsTest {
    private val start = local(2026, 11, 24, 10)
    private val plant = DemoPlant(DemoState(start), BERLIN)

    private fun get(path: String, now: Instant): LinkResponse = plant.respond("GET", path, now = now)

    private fun eosPlan(now: Instant): EosPlan =
        (EosPlanAnswer.from(get("/api/eos/plan?rows=192", now)) as EosPlanAnswer.Plan).plan

    private fun ev(now: Instant): EVState = EVState.from(get("/api/ev", now).body)!!

    private fun chargePlan(now: Instant): ChargePlan = (ev(now).chargePlanState(now) as ChargePlanState.Plan).plan

    @Test
    fun todayCountersMatchHistoryAndTheirCourse() {
        for (now in listOf(local(2026, 11, 24, 0, 20), local(2026, 11, 24, 9, 5), local(2026, 11, 24, 18, 50))) {
            val status = StatusDetail.from(get("/api/status", now).body)!!
            val today = status.today(now)
            val kpis = get("/api/history/summary?view=day", now).body["kpis"]
            assertClose(kpis["importKwh"].number!!, today.importKwh, 0.006)
            assertClose(kpis["exportKwh"].number!!, today.exportKwh, 0.006)
            assertNull("morgen gelten sie nicht mehr", status.today(now.plusSeconds(86_400)).importKwh)
            for ((key, kwh) in listOf("grid_import_w" to today.importKwh, "grid_export_w" to today.exportKwh)) {
                val samples = get("/api/telemetry/series?keys=$key", now).body["data"].array!!
                    .map { PowerSample(parseIsoInstant(it["ts"].string)!!, it["value"].number!!) }
                assertNotNull("$key passt um $now zum Zähler", DayEnergy.matchingMeter(samples, kwh))
            }
        }
    }

    @Test
    fun eosPlanMarksEstimatedPrices() {
        val now = local(2026, 11, 24, 10, 5)
        val plan = eosPlan(now)
        val realUntil = local(2026, 11, 26, 0)
        assertEquals(realUntil, plan.estimatedFrom)
        assertTrue(plan.rows.any { it.priceEstimated } && plan.rows.any { !it.priceEstimated })
        assertTrue(plan.rows.all { it.priceEstimated == (it.start >= realUntil) })
        assertTrue(plan.isCurrent)
        assertTrue(plan.generatedAt!! <= plan.fetchedAt!! && plan.fetchedAt <= now)
        assertEquals("lückenlos", 1, plan.runs { it.pvKw }.size)
    }

    @Test
    fun chargePlanMatchesTheEosPlan() {
        // Werktag 09:30: Das Auto ist zurück und lädt mittags aus der Sonne.
        val now = local(2026, 11, 25, 9, 30)
        val p = chargePlan(now)
        val window = p.windows.single()
        assertEquals(local(2026, 11, 25, 11, 30), window.start)
        assertEquals(local(2026, 11, 25, 12, 30), window.end)
        assertClose(4200.0, window.maxW)
        assertClose(4.2, window.kwh)
        assertClose(4.2, p.energyKwh)
        assertEquals(window.end, p.targetReachedAt)
        assertClose(80.0, p.socAtDeparture)
        assertEquals(ChargePlan.Step(window.start, window.end, 4200.0), p.steps.first())
        val labelled = eosPlan(now).rows.filter { it.label == "E-Auto laden" && it.start < window.end }
        assertEquals(p.slots.filter { it.powerW!! > 0 && it.start < window.end }.map { it.start }, labelled.map { it.start })
        val car = ev(now).vehicle
        assertEquals(true, car.registered)
        assertEquals("plugged", car.registrationMode)
        assertClose(p.slots.first().socPct!!, car.socPct)
    }

    @Test
    fun chargePlanWaitsForTheArrivalAndCanBeOff() {
        // Werktag 07:30: unterwegs, zurück um 08:30.
        val now = local(2026, 11, 25, 7, 30)
        val back = local(2026, 11, 25, 8, 30)
        val ev = ev(now)
        assertEquals(back, ev.arrivalAt)
        assertEquals("preplan", ev.vehicle.registrationMode)
        assertEquals(back, ev.vehicle.chargeStartAt)
        val p = chargePlan(now)
        assertTrue("vor der Ankunft ist nichts geplant", p.slots.none { it.start < back && it.powerW!! > 0 })
        assertClose(1.4, p.energyKwh, message = "wie auf dem iPhone: bis zum Ziel vom jetzigen Stand aus")
        assertTrue("die Ankunft ist vorbei, der Plan gilt", ev(back).arrivalAt!! <= back)
        assertTrue(ev(back).chargePlanState(back) is ChargePlanState.Plan)
        plant.respond("POST", "/api/ev", jsonOf("optimizeEv" to false), now)
        assertEquals(ChargePlanState.NotPlanned, ev(now).chargePlanState(now))
    }

    @Test
    fun tariffReportMatchesTheHistory() {
        val now = local(2026, 11, 24, 16, 20)
        fun summary(view: HistoryPeriod, date: String) = HistorySummary.from(
            get("/api/history/summary?view=${view.param}&date=$date", now).body, view, date, BERLIN,
        )!!
        // In der sonnigen Woche der Demo kommt bisher nichts aus dem Netz: kein Vergleich, auch nicht 0 €.
        val sunny = summary(HistoryPeriod.WEEK, "2026-11-24").tariff!!
        assertEquals(CompareState.NO_IMPORT, sunny.compareState)
        assertNull(sunny.averageCt)
        assertNull(sunny.comparison)

        val periods = listOf(
            HistoryPeriod.WEEK to "2026-11-11", HistoryPeriod.MONTH to "2026-11-24", HistoryPeriod.YEAR to "2026-11-24",
        )
        for ((view, date) in periods) {
            val s = summary(view, date)
            val t = s.tariff!!
            assertEquals(CompareState.COMPARED, t.compareState)
            assertClose(s.importCostEur!!, t.importCostEur, 0.006)
            assertClose(s.importCostEur!! / s.kpi("importKwh")!! * 100, t.averageCt, 0.01)
            assertEquals(t.averageCt, t.dynamicAverageCt)
            assertClose(DemoWorld.importCt(s.kpi("avgSpotPriceCtKwh")!!), t.slotAverageCt, 0.02)
            val compare = t.comparison!!
            assertClose(compare.fixedEur!! - compare.actualEur!!, compare.savingsEur, 0.001)
            assertClose(compare.importKwh!! * compare.fixedCt / 100, compare.fixedEur, 0.02)
            // Die Marktprämie kennt die Box nur für Monat und Jahr.
            assertEquals("$view", view != HistoryPeriod.WEEK, t.marketPremiumEur != null)
        }
    }

    @Test
    fun importOutlookContinuesTheFixedPrices() {
        val now = local(2026, 11, 24, 14, 10)
        val outlook = ImportOutlook.from(get("/api/price/outlook", now))!!
        assertEquals(ImportOutlook.Status.LIVE, outlook.status)
        assertTrue(outlook.issuedAt!! <= now)
        val fixed = StatusDetail.from(get("/api/status", now).body)!!.prices
        assertEquals("schließt an die festen Preise an", fixed.last().end, outlook.realUntil)
        val run = outlook.runs(fixed).single()
        assertEquals(outlook.realUntil, run.first().start)
        assertEquals(7 * 96, run.size)
        // Dieselben Börsenpreise wie im Markt, umgerechnet mit dem Tarif der Demo.
        val market = ResidualOutlook.from(DemoMarket(plant.world).outlook(now))!!.hours.associateBy { it.start }
        for (slot in run) {
            val hour = market[slot.start] ?: continue
            assertClose(DemoWorld.importCt(hour.band!!.p50), slot.ct, 0.02)
            assertTrue(slot.band!!.low < slot.ct!! && slot.ct < slot.band.high)
        }
    }

    /** Tage mit Zeitumstellung: Die Prognose beginnt genau dort, wo die festen Preise enden. */
    @Test
    fun importOutlookHasNoGapAcrossDaylightSaving() {
        for (now in listOf(local(2026, 3, 27, 9), local(2026, 10, 23, 9))) {
            val p = DemoPlant(DemoState(now), BERLIN)
            val fixed = StatusDetail.from(p.respond("GET", "/api/status", now = now).body)!!.prices
            val run = ImportOutlook.from(p.respond("GET", "/api/price/outlook", now = now))!!.runs(fixed).single()
            assertEquals(fixed.last().end, run.first().start)
            val changed = if (now == local(2026, 3, 27, 9)) -4 else 4
            assertEquals(7 * 96 + changed, run.size)
        }
    }
}
