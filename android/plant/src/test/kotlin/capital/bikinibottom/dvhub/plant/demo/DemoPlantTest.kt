// Die Beispielanlage der Demo: plausible Werte rund um die Uhr, Energie bleibt erhalten, jede
// Ansicht rechnet denselben Tag gleich, Bedienen ändert den Zustand, und die Antworten liest
// derselbe Code wie die der echten Box. Wie DemoPlantTests.swift.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.ControlOutcome
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.MailboxState
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.decodeJson
import capital.bikinibottom.dvhub.link.encoded
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.obj
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.DayEnergy
import capital.bikinibottom.dvhub.plant.EVEdit
import capital.bikinibottom.dvhub.plant.EVEdit.WeekChange
import capital.bikinibottom.dvhub.plant.EVEdit.WeekDraft
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.plant.EnergyDay
import capital.bikinibottom.dvhub.plant.HistoryFigures
import capital.bikinibottom.dvhub.plant.HistoryPeriod
import capital.bikinibottom.dvhub.plant.HistorySummary
import capital.bikinibottom.dvhub.plant.OverrideOutcome
import capital.bikinibottom.dvhub.plant.OverrideOutcome.Action
import capital.bikinibottom.dvhub.plant.PowerSample
import capital.bikinibottom.dvhub.plant.PriceSeries
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import capital.bikinibottom.dvhub.plant.ScheduleEdit.Change
import capital.bikinibottom.dvhub.plant.ScheduleEdit.Draft
import capital.bikinibottom.dvhub.plant.ScheduleRule
import capital.bikinibottom.dvhub.plant.StatusDetail
import capital.bikinibottom.dvhub.plant.WriteOutcome
import capital.bikinibottom.dvhub.plant.assertClose
import capital.bikinibottom.dvhub.plant.assertIn
import capital.bikinibottom.dvhub.plant.body
import capital.bikinibottom.dvhub.plant.local
import capital.bikinibottom.dvhub.plant.number
import capital.bikinibottom.dvhub.plant.startIn
import capital.bikinibottom.dvhub.plant.twoDigits
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import kotlin.math.abs
import kotlin.math.max

class DemoPlantTest {
    /** Demo, gestartet an einem Dienstag im November. */
    private val start = local(2026, 11, 24, 10)
    private val berlin: ZoneId = ZoneId.of("Europe/Berlin")

    private fun plant(startedAt: Instant = start, zone: ZoneId = berlin) = DemoPlant(DemoState(startedAt), zone)

    private fun DemoPlant.get(path: String, now: Instant = start): JsonElement {
        val r = respond("GET", path, now = now)
        assertEquals(path, 200, r.status)
        return r.body
    }

    private fun DemoPlant.post(path: String, body: JsonElement, now: Instant = start): LinkResponse =
        respond("POST", path, body, now)

    private fun DemoPlant.write(path: String, body: JsonElement, now: Instant = start) =
        assertEquals(WriteOutcome.Done, WriteOutcome.from(post(path, body, now), canControl = true))

    private fun DemoPlant.ev(now: Instant): EVState = EVState.from(get("/api/ev", now))!!

    private fun DemoPlant.rules(now: Instant): List<ScheduleRule> = ScheduleEdit.rules(get("/api/schedule", now))

    /** Mit demselben Aufbau, den die App für die Box nutzt. */
    private fun DemoPlant.changeRule(change: Change, now: Instant, id: String = "app-test") =
        write("/api/schedule/rules", ScheduleEdit.payload(get("/api/schedule", now), change) { id }.body(), now)

    private fun DemoPlant.changeWeek(change: WeekChange, now: Instant) =
        write("/api/ev", EVEdit.weekPlan(ev(now), change).body(), now)

    private fun DemoPlant.override(body: JsonObject?, action: Action, now: Instant): OverrideOutcome = OverrideOutcome.from(
        if (action == Action.END) respond("DELETE", "/api/ev/override", now = now) else post("/api/ev/override", body!!, now),
        action,
        canControl = true,
    )

    // ── Plausible Werte ─────────────────────────────────────────────────────

    @Test
    fun liveValuesArePlausibleAroundTheClock() {
        // Winter und Sommer, je zwei Tage in Schritten von 20 Minuten.
        for (begin in listOf(start, local(2026, 6, 20, 9))) {
            val p = plant(begin)
            var sawSun = false
            var sawCharging = false
            var sawDischarging = false
            val midnight = p.world.dayContaining(begin).start
            for (step in 0 until 2 * 72) {
                val now = midnight.plusSeconds(step * 1200L + 7)
                val l = p.live(now)
                val hour = p.world.dayContaining(now).hourOf(now)
                assertIn(DemoPlant.MIN_SOC_PCT - 0.01..100.0, l.soc, "Ladestand um $hour")
                assertIn(0.0..DemoPlant.KWP * 1000, l.pvW, "PV")
                assertIn(100.0..16_000.0, l.loadW, "Das Haus verbraucht immer etwas")
                if (hour < 3 || hour > 23) assertClose(0.0, l.pvW, message = "nachts keine Sonne ($hour)")
                // Mittags scheint die Sonne, außer der Negativpreis-Schutz regelt gerade ab.
                if (hour > 12 && hour < 13) {
                    assertTrue("mittags scheint die Sonne: ${l.pvW}", l.pvW > 1500 || l.negativePriceActive)
                    sawSun = sawSun || l.pvW > 1500
                }
                // Was hineingeht, kommt heraus.
                val inW = l.pvW + l.gridImportW + max(0.0, -l.batteryW)
                val outW = l.loadW + l.gridExportW + max(0.0, l.batteryW)
                assertClose(outW, inW, 1.0, "Bilanz um $hour")
                assertTrue("Einspeisegrenze", l.gridExportW <= DemoPlant.FEED_IN_LIMIT_W + 1)
                assertFalse("nicht zugleich beziehen und einspeisen", l.gridImportW > 30 && l.gridExportW > 30)
                if (l.batteryW > 200) sawCharging = true
                if (l.batteryW < -200) sawDischarging = true
                val s = LiveStatus.from(p.compactStatus(now))!!
                assertClose(l.soc, s.soc, 0.06)
                assertClose(l.pvW, s.pvTotalW, 0.6)
                assertNotNull(s.todayNetEur)
                assertEquals(false, s.emergencyStop)
                assertEquals(0, s.alarmsActive)
                assertNotNull(s.controls?.negativePrice?.protection)
            }
            assertTrue("Tag und Nacht, Laden und Entladen kommen vor", sawSun && sawCharging && sawDischarging)
        }
    }

    @Test
    fun liveMovesGentlyBetweenTicks() {
        val p = plant()
        val noon = local(2026, 11, 24, 12, 20)
        val a = p.live(noon)
        val b = p.live(noon.plusSeconds(2))
        assertNotEquals("Werte bewegen sich", a.pvW, b.pvW)
        assertTrue("… aber leicht", abs(a.pvW - b.pvW) < a.pvW * 0.03)
        assertTrue(abs(a.loadW - b.loadW) < max(150.0, a.loadW * 0.08))
    }

    @Test
    fun everyQuarterHourConservesEnergy() {
        val p = plant()
        for (offset in listOf(-200, -30, -1, 0, 1, 2, 170, 215)) {
            val day = p.world.dayAfter(p.world.dayContaining(start), offset)
            val run = p.dayRun(day)
            assertEquals(day.slotCount, run.slots.size)
            var soc = run.slots[0].socStart
            for (s in run.slots) {
                assertClose(s.solarToHomeKwh + s.solarToBatteryKwh + s.solarToGridKwh, s.pvKwh, message = "Solar wird verteilt")
                assertClose(s.solarToHomeKwh + s.batteryToHomeKwh + s.gridToHomeKwh, s.loadKwh, message = "Verbrauch ist gedeckt")
                assertClose(soc, s.socStart, message = "Ladestand läuft durch")
                assertIn(DemoPlant.MIN_SOC_PCT - 0.01..100.0001, s.socEnd)
                val amounts = listOf(
                    s.pvKwh, s.loadKwh, s.solarToGridKwh, s.batteryToHomeKwh, s.batteryToGridKwh,
                    s.gridToHomeKwh, s.gridToBatteryKwh, s.curtailedKwh,
                )
                assertTrue("keine negativen Mengen: $amounts", amounts.all { it >= 0 })
                if (s.spotCt < 0) assertClose(0.0, s.exportKwh, message = "bei negativem Preis wird nicht eingespeist")
                assertClose(DemoWorld.importCt(s.spotCt), s.importCt, 0.005)
                soc = s.socEnd
            }
        }
    }

    @Test
    fun yearIsTypicalForTwentyKilowattPeak() {
        // 2025 liegt lange vor dem Start der Demo: das übliche Wetter der Jahreszeiten.
        val p = plant()
        val months = (1..12).map { month ->
            generateSequence(LocalDate.of(2025, month, 1)) { it.plusDays(1) }
                .takeWhile { it.monthValue == month }
                .fold(DemoTotals()) { sum, date -> sum + p.totals(p.dayRun(p.world.dayOf(date)), Instant.MAX) }
        }
        val year = months.fold(DemoTotals()) { a, b -> a + b }
        assertIn(13_000.0..21_000.0, year.pvKwh, "Jahresertrag")
        assertIn(5000.0..10_000.0, year.loadKwh, "Jahresverbrauch")
        assertTrue("mit Akku meist aus eigener Erzeugung", year.importKwh < year.loadKwh * 0.35)
        assertTrue("Juni bringt ein Vielfaches vom Dezember", months[5].pvKwh > months[11].pvKwh * 2.5)
        assertTrue("im Sommer verdient die Anlage", months[6].netEur > 0)
        assertTrue("im Januar kostet sie", months[0].netEur < 0)
        assertIn(5.0..14.0, year.meanSpotCt, "Börsenpreis im Jahresmittel")
        assertIn(100.0..900.0, year.negativeSlots / 4, "Stunden mit negativem Preis")
    }

    @Test
    fun pricesHaveEveningPeakAndNegativeNoonOnDemoDays() {
        val p = plant()
        val today = p.world.dayContaining(start)
        var negativeDays = 0
        for (offset in 0 until 6) {
            val spots = p.dayRun(p.world.dayAfter(today, offset)).slots.map { it.spotCt }
            val evening = spots.subList(72, 80).max()
            val night = spots.subList(8, 16).max()
            val noon = spots.subList(48, 56).min()
            assertTrue("Abendspitze", evening > night + 3)
            assertTrue("Mittagstief", noon < night)
            if (noon < 0) negativeDays += 1
            assertTrue(spots.min() > -13.01)
            assertTrue(spots.max() < 45)
        }
        assertTrue("negative Mittagspreise kommen vor", negativeDays >= 2)
        // Heute oder morgen ist einer dabei.
        assertTrue(p.dayRuns(today, 2).flatMap { it.slots }.any { it.spotCt < 0 })
    }

    @Test
    fun demoDaysAreFriendlyAndHistoryIsNot() {
        val p = plant()
        val today = p.world.dayContaining(start)
        for (offset in -2..10) assertTrue(p.world.dayAfter(today, offset).weather >= 0.74)
        assertTrue("vor der Demo gibt es auch graue Tage", (3..60).minOf { p.world.dayAfter(today, -it).weather } < 0.3)
        assertTrue(p.totals(p.dayRun(today), Instant.MAX).pvKwh > 20)
    }

    // ── Fest und überall gleich ─────────────────────────────────────────────

    @Test
    fun sameMomentGivesSameValuesEverywhere() {
        val a = plant()
        val warm = plant()
        // `warm` rechnet vorher ganz andere Tage (Historie). Das Ergebnis hängt davon nicht ab.
        warm.get("/api/history/summary?view=year&date=2026-11-24&lean=1")
        warm.get("/api/history/summary?view=month&date=2026-03-15&lean=1")
        for (minutes in 0 until 48 * 60 step 37) {
            val now = start.plusSeconds(minutes * 60L)
            assertEquals(a.compactStatus(now), warm.compactStatus(now))
        }
        // Nach Speichern und Laden des Zustands ebenso.
        val restored = DemoPlant(DemoState.fromJson(decodeJson(a.state.toJson().encoded()))!!, berlin)
        assertEquals(a.compactStatus(start), restored.compactStatus(start))
    }

    @Test
    fun clockOfTheDeviceDrivesTheSun() {
        // In Kalifornien steht die Sonne der Demo nach der dortigen Uhr.
        val zone = ZoneId.of("America/Los_Angeles")
        val p = plant(local(2026, 11, 24, 10, zone = zone), zone)
        assertTrue(p.live(local(2026, 11, 24, 12, 30, zone)).pvW > 1500)
        assertClose(0.0, p.live(local(2026, 11, 24, 23, 0, zone)).pvW)
    }

    // ── Die App liest die Antworten wie von der Box ─────────────────────────

    @Test
    fun statusReadsLikeTheBox() {
        val p = plant()
        val now = local(2026, 11, 24, 12, 40)
        val status = p.get("/api/status", now)
        val d = StatusDetail.from(status)!!
        val l = p.live(now)
        assertClose(l.pvW, d.pvTotalW, 0.6)
        assertClose(d.pvTotalW!!, d.pvDcW!! + d.pvAcW!!, 1.1)
        assertEquals(3, d.pvAcPhasesW.size)
        assertEquals(3, d.gridPhasesW.size)
        assertEquals("grid_import", d.gridPositiveMeans)
        assertEquals(3, d.gridVoltagesV.size)
        assertEquals("Europe/Berlin", d.timeZone)
        assertEquals(false, d.emergencyStop)
        assertNotNull(d.activeSetpointW)
        assertClose(DemoWorld.importCt(d.spotNowCtKwh!!), d.importPriceNowCtKwh, 0.011)
        assertClose(d.pvTotalW, d.solarDirectUseW!! + d.solarToBatteryW!! + d.solarToGridW!!, 2.0)
        // Preise für heute und morgen, je Viertelstunde mit eigenem Bezugspreis.
        assertEquals(192, d.prices.size)
        assertTrue(d.prices.all { it.importCtKwh != null && it.seconds == 900.0 })
        assertNotNull(PriceSeries.current(d.prices, now)?.importCtKwh)
        assertEquals("dynamic", status["userEnergyPricing"]["mode"].string)
        assertEquals(true, status["epex"]["ok"].bool)
    }

    @Test
    fun seriesFeedsTheDashboardCards() {
        val p = plant()
        val now = local(2026, 11, 24, 15, 5)
        val dayStart = local(2026, 11, 24, 0)
        val dayEnd = local(2026, 11, 25, 0)
        val path = "/api/telemetry/series?keys=pv_total_w,load_power_w,grid_import_w,grid_export_w,battery_power_w," +
            "battery_soc_pct&start=$dayStart&end=$dayEnd&maxResolution=300"
        val body = p.get(path.replace(":", "%3A"), now)
        val rows = body["data"].array!!
        assertEquals(true, body["ok"].bool)
        // Bis jetzt 61 Viertelstunden mal sechs Reihen.
        assertEquals(61 * 6, rows.size)
        fun values(key: String) = rows.filter { it["key"].string == key }
            .map { PowerSample(parseIsoInstant(it["ts"].string)!!, it["value"].number!!) }
        val pv = values("pv_total_w")
        assertEquals(61, pv.size)
        assertTrue(pv.all { it.at >= dayStart && it.at <= now })
        val energy = DayEnergy.from(pv)!!
        assertIn(10.0..60.0, energy.kwh, "Erzeugung bis 15 Uhr")
        // Passt zur Tages-Historie (dieselben Viertelstunden).
        val kpi = p.get("/api/history/summary?view=day&date=2026-11-24&lean=1", now)["kpis"]["pvKwh"].number!!
        assertClose(kpi, energy.kwh, kpi * 0.05)
        for (soc in values("battery_soc_pct")) assertIn(9.9..100.0, soc.watts)
        // Ein „+“ in der Zeitzone bleibt ein „+“.
        val shifted = p.get("/api/telemetry/series?keys=pv_total_w&start=2026-11-24T08:00:00+01:00&end=2026-11-24T09:00:00%2B01:00", now)
        assertEquals("2026-11-24T07:00:00.000Z", shifted["start"].string)
        assertEquals(4, shifted["data"].array?.size)
    }

    @Test
    fun historyViewsAgreeWithEachOtherAndWithNow() {
        val p = plant()
        val now = local(2026, 11, 24, 16, 20)
        fun summary(view: HistoryPeriod, date: String): HistorySummary =
            HistorySummary.from(p.get("/api/history/summary?view=${view.param}&date=$date&lean=1", now), view, date, berlin)!!

        // Heute: Summe der Viertelstunden = Kennzahl = Live-Stand.
        val today = summary(HistoryPeriod.DAY, "2026-11-24")
        assertEquals("bis 16:20 sind 66 Viertelstunden begonnen", 66, today.rows.size)
        assertClose(today.kpi("pvKwh")!!, today.rows.sumOf { it.value("pvKwh")!! }, 0.01)
        assertEquals(66, today.dayPrices.size)
        assertTrue(today.dayPrices.all { it.value("marketPriceCtKwh") != null && it.value("userImportPriceCtKwh") != null })
        val live = p.live(now)
        assertClose(live.today.netEur, HistoryFigures(today).netEur, 0.006)
        assertClose(live.today.pvKwh, today.kpi("pvKwh"), 0.001)
        assertClose(HistoryFigures(today).netEur!!, StatusDetail.from(p.get("/api/status", now))!!.today(now).netEur, 0.011)
        assertIn(0.0..100.0, today.autarkyPct)
        assertIn(0.0..100.0, today.selfUsePct)
        // Energieflüsse je Viertelstunde für den Markt.
        val slots = EnergyDay.slots(today, local(2026, 11, 24, 0), local(2026, 11, 25, 0), now)
        assertEquals(66, slots.size)
        assertTrue(EnergyDay.hasFlows(slots))
        assertClose(today.kpi("pvKwh")!!, EnergyDay.totals(slots).solarKwh, 0.02)

        // Woche: Zeile eines Tages = dessen Tagesansicht, Summe der Zeilen = Kennzahl.
        val week = summary(HistoryPeriod.WEEK, "2026-11-24")
        assertEquals("Montag bis heute", listOf("2026-11-23", "2026-11-24"), week.rows.map { it.key })
        val monday = summary(HistoryPeriod.DAY, "2026-11-23")
        assertEquals(96, monday.rows.size)
        val keys = listOf(
            "pvKwh", "loadKwh", "importKwh", "exportKwh", "netEur",
            "batteryChargeKwh", "batteryDischargeKwh", "exportRevenueEur", "gridCostEur",
        )
        for (key in keys) {
            assertClose(monday.kpi(key)!!, week.rows[0].value(key), 0.002, key)
            assertClose(week.kpi(key)!!, week.rows.sumOf { it.value(key)!! }, 0.01, key)
        }
        assertEquals("vergangene Woche", 7, summary(HistoryPeriod.WEEK, "2026-11-18").rows.size)

        // Monat und Jahr.
        val month = summary(HistoryPeriod.MONTH, "2026-11-24")
        assertEquals(24, month.rows.size)
        assertEquals("2026-11-24", month.rows.last().key)
        assertClose(monday.kpi("pvKwh")!!, month.rows[22].value("pvKwh"), 0.002)
        val year = summary(HistoryPeriod.YEAR, "2026-11-24")
        assertEquals((1..11).map { "2026-${twoDigits(it)}" }, year.rows.map { it.key })
        assertClose(month.kpi("pvKwh")!!, year.rows[10].value("pvKwh"), 0.02)
        assertEquals(LocalDate.of(2026, 1, 1).startIn(berlin), year.rows[0].date)
        assertEquals(12, summary(HistoryPeriod.YEAR, "2025-06-01").rows.size)
        assertTrue(year.kpi("pvKwh")!! > 10_000)
    }

    @Test
    fun planScheduleAndIntegrationsHaveContent() {
        val p = plant()
        val now = local(2026, 11, 24, 10, 0)
        val plan = p.get("/api/eos/plan?rows=192", now)
        assertEquals(true, plan["available"].bool)
        val rows = plan["output"]["rows"].array!!
        assertEquals(192, rows.size)
        assertEquals("der Plan beginnt mit der laufenden Viertelstunde", now, parseIsoInstant(rows[0]["ts_utc"].string))
        for (row in rows) {
            assertIn(0.0..100.0, row["socPct"].number)
            assertNotNull(row["priceCtKwh"].number)
        }
        assertTrue("der Plan gibt etwas vor", rows.any { it["zeitplanLabel"].string != null })
        // Über Mitternacht läuft der Ladestand ohne Sprung weiter.
        for ((a, b) in rows.map { it["socPct"].number!! }.zipWithNext()) {
            assertTrue("Sprung im geplanten Ladestand", abs(a - b) < 14)
        }
        assertNotNull(parseIsoInstant(plan["plan"]["fetchedAt"].string))

        val schedule = p.get("/api/schedule", now)
        val rules = ScheduleEdit.rules(schedule)
        assertTrue("eine Regel von Hand", rules.any { !it.isAutomation && it.isEditable })
        assertTrue("eine Regel aus dem Plan", rules.any { it.isAutomation && it.canToggle })
        assertNotNull(schedule["active"]["gridSetpointW"]["value"].number)
        assertNotNull(schedule["config"]["defaultGridSetpointW"].number)
        assertEquals(false, p.get("/api/schedule/automation/config", now)["config"]["enabled"].bool)

        val paths = listOf(
            "/api/integrations/health", "/api/integrations/dataflow", "/api/eos/status", "/api/vpn/status", "/api/devices",
            "/api/victron/devices", "/api/feed-in-cap/status", "/api/storage/status", "/api/mobile-link/integrations", "/api/costs",
        )
        // Nichts, was nach einer Adresse im Heimnetz aussieht.
        val address = Regex("""\b[0-9]{1,3}(\.[0-9]{1,3}){3}\b|://""")
        for (path in paths) {
            val body = p.get(path, now)
            assertTrue(path, body.obj?.isNotEmpty() == true || body.array?.isNotEmpty() == true)
            assertNull(path, address.find(body.encoded())?.value)
        }
        assertEquals("was die Box nicht gibt, gibt die Demo auch nicht", 404, p.respond("GET", "/api/config", now = now).status)
    }

    // ── Bedienen ────────────────────────────────────────────────────────────

    @Test
    fun emergencyStopChangesStateAndLeavesAMessage() {
        val p = plant()
        val before = p.mailbox().size
        fun stopped() = LiveStatus.from(p.compactStatus(start))?.emergencyStop
        assertEquals(ControlOutcome.Done, ControlOutcome.from(p.post("/api/control/stop", jsonOf())))
        assertEquals(true, stopped())
        assertEquals(true, StatusDetail.from(p.get("/api/status"))?.emergencyStop)
        assertEquals(true, p.get("/api/integrations/dataflow")["out"]["control"]["paused"].bool)
        // Zweimal auslösen: kein zweiter Eintrag.
        p.post("/api/control/stop", jsonOf())
        assertEquals(before + 1, p.mailbox().size)
        var box = MailboxState().merge(p.mailbox()).state
        assertEquals("die jüngste Meldung ist der Not-Halt", true, box.events.first().emergencyStop)
        val resume = p.post("/api/control/resume", jsonOf(), start.plusSeconds(30))
        assertEquals(ControlOutcome.Done, ControlOutcome.from(resume))
        assertEquals(false, stopped())
        box = box.merge(p.mailbox()).state
        assertEquals(false, box.events.first().emergencyStop)
        assertEquals(before + 2, box.events.size)
    }

    @Test
    fun scheduleRulesCanBeAddedChangedAndRemovedLikeOnTheBox() {
        val p = plant()
        val now = local(2026, 11, 24, 16, 30)
        fun toggle(id: String?, on: Boolean) =
            p.post("/api/schedule/rules/toggle", jsonOf("ids" to listOf(id), "enabled" to on), now)

        val draft = Draft("gridSetpointW", "16:00", "18:00", -3000.0)
        p.changeRule(Change.Add(draft), now)
        val mine = p.rules(now).first { it.ruleId == "app-test" }
        assertClose(-3000.0, mine.value)
        assertEquals("die vorhandene Regel bleibt", 2, p.rules(now).count { !it.isAutomation })

        // Die Regel gilt jetzt: DVhub regelt auf 3 kW Einspeisung, der Akku gleicht aus.
        val l = p.live(now)
        assertClose(-3000.0, l.gridSetpointW)
        assertEquals("manual", l.setpointSource)
        assertClose(3000.0, l.gridExportW - l.gridImportW, 5.0)
        assertClose(-3000.0, p.get("/api/schedule", now)["active"]["gridSetpointW"]["value"].number)

        // Ändern und ausschalten.
        p.changeRule(Change.Update(mine, draft.copy(value = -1500.0)), now)
        assertClose(-1500.0, p.live(now).gridSetpointW)
        assertEquals(WriteOutcome.Done, WriteOutcome.from(toggle("app-test", false), canControl = true))
        assertEquals("default", p.live(now).setpointSource)

        // Regel aus dem Plan umschalten.
        val planned = p.rules(now).first { it.isAutomation }
        assertEquals(WriteOutcome.Done, WriteOutcome.from(toggle(planned.ruleId, false), canControl = true))
        assertEquals(false, p.rules(now).first { it.ruleId == planned.ruleId }.enabled)
        assertEquals(404, toggle("gibt-es-nicht", true).status)

        p.changeRule(Change.Remove(p.rules(now).first { it.ruleId == "app-test" }), now)
        assertNull(p.rules(now).firstOrNull { it.ruleId == "app-test" })
        // Unbrauchbares lehnt die Demo ab wie die Box.
        val broken = jsonOf("rules" to listOf(jsonOf("value" to 1)))
        assertEquals(400, p.post("/api/schedule/rules", broken, now).status)
    }

    @Test
    fun defaultsAndMarketAutomation() {
        val p = plant()
        val now = local(2026, 11, 24, 13, 0)
        val config = "/api/schedule/automation/config"
        fun replanned() = p.post("/api/schedule/automation/replan", jsonOf(), now).body["generatedRuleCount"].number

        p.write("/api/schedule/config", jsonOf("defaultGridSetpointW" to -120, "defaultChargeCurrentA" to 50), now)
        val defaults = p.get("/api/schedule", now)["config"]
        assertClose(-120.0, defaults["defaultGridSetpointW"].number)
        assertClose(50.0, defaults["defaultChargeCurrentA"].number)
        assertEquals(400, p.post("/api/schedule/config", jsonOf("defaultGridSetpointW" to "viel"), now).status)

        // Ausgeschaltet plant die Automatik nichts. Es gelten nur benannte Felder.
        assertClose(0.0, replanned())
        assertEquals(400, p.post(config, jsonOf("location" to jsonOf("latitude" to 1)), now).status)
        p.write(config, jsonOf("enabled" to true, "minSocPct" to 30), now)
        val view = p.get(config, now)["config"]
        assertEquals(true, view["enabled"].bool)
        assertClose(30.0, view["minSocPct"].number)
        val count = replanned()!!
        assertTrue(count > 0)
        val made = p.rules(now).filter { it.source == "small_market_automation" }
        assertEquals(count.toInt(), made.size)
        assertTrue(made.all { it.isAutomation && it.value!! < 0 && it.stopSocPct == 30.0 })
        assertClose(count, p.get("/api/schedule", now)["smallMarketAutomation"]["generatedRuleCount"].number)
        // Ausschalten räumt die Regeln ab.
        p.write(config, jsonOf("enabled" to false), now)
        assertTrue(p.rules(now).none { it.source == "small_market_automation" })
    }

    @Test
    fun carPlanningWeekPlanAndChargeNow() {
        val p = plant()
        // Dienstag 15 Uhr: Das Auto steht angesteckt zuhause.
        val now = local(2026, 11, 24, 15, 0)
        var ev = p.ev(now)
        assertEquals(true, ev.vehicle.plugged)
        assertEquals(false, ev.vehicle.charging)
        assertEquals(7, ev.week.size)
        assertEquals("nächste Abfahrt: Mittwoch 07:00", local(2026, 11, 25, 7, 0), ev.nextDeparture)
        assertEquals("weekly", ev.nextSource)
        assertNotNull(ev.overrideLimits)
        assertIn(10.0..100.0, ev.vehicle.socPct)

        // Planung ändern (ein Körper, wie die App ihn zusammenlegt).
        p.write("/api/ev", EVEdit.merge(listOf(EVEdit.optimize(false), EVEdit.minSoc(70.0)!!, EVEdit.maxSoc(null)!!)), now)
        ev = p.ev(now)
        assertFalse(ev.optimizeEv)
        assertClose(70.0, ev.defaultMinSocPct)
        assertNull(ev.maxSocPct)
        assertNull("ohne Planung kein Plan", ev.chargePlan)

        // Einmal-Ziel: Zu knapp lehnt die Demo ab wie die Box, morgen früh geht.
        assertEquals(400, p.post("/api/ev", EVEdit.once(now.plusSeconds(600), 90.0, now)!!, now).status)
        val once = local(2026, 11, 25, 5, 30)
        p.write("/api/ev", EVEdit.once(once, 90.0, now)!!, now)
        ev = p.ev(now)
        assertEquals(once, ev.once)
        assertEquals("once", ev.nextSource)
        assertClose(90.0, ev.nextTargetSocPct)
        assertEquals("nach dem Termin gilt der Wochenplan", "weekly", p.ev(once.plusSeconds(60)).nextSource)
        p.write("/api/ev", EVEdit.clearOnce(), now)

        // Wochenplan: Samstag 09:00 anlegen, ergänzen und wieder löschen.
        p.changeWeek(WeekChange.Add(WeekDraft(6, "9:00", minSocPct = 95.0, homeFrom = "20:00")), now)
        ev = p.ev(now)
        assertEquals("die leere Zeile des Samstags ist ersetzt", 7, ev.week.size)
        val saturday = ev.week.first { it.day == 6 }
        assertEquals("09:00", saturday.departure)
        assertClose(95.0, saturday.minSocPct)
        assertTrue("20:00 liegt nicht vor 09:00, also am Vortag", saturday.homeFromPrevDay)
        p.changeWeek(WeekChange.Add(WeekDraft(6, "18:30")), now)
        ev = p.ev(now)
        assertEquals("nach Uhrzeit geordnet", listOf("09:00", "18:30"), ev.week.filter { it.day == 6 }.map { it.departure })
        p.changeWeek(WeekChange.Remove(ev.week.first { it.departure == "18:30" }), now)
        assertEquals(1, p.ev(now).week.count { it.day == 6 })
        val badDay = jsonOf("departure" to jsonOf("weeklyDepartures" to listOf(jsonOf("day" to 9, "departure" to "07:00"))))
        assertEquals(400, p.post("/api/ev", badDay, now).status)
        assertEquals(400, p.post("/api/ev", jsonOf(), now).status)

        // Sofort laden: Die Wallbox lädt, das Haus zieht entsprechend mehr.
        val idle = p.live(now)
        assertEquals(
            OverrideOutcome.Done(Action.CHARGE),
            p.override(EVEdit.chargeNow(20_000.0, 60), Action.CHARGE, now),
        )
        ev = p.ev(now.plusSeconds(600))
        assertClose(11_000.0, ev.activeOverride?.powerW, message = "auf die Grenze der Wallbox begrenzt")
        assertEquals(false, ev.activeOverride?.stop)
        assertEquals(now.plusSeconds(3600), ev.activeOverride?.until)
        assertEquals(true, ev.vehicle.charging)
        assertClose(11_000.0, ev.vehicle.chargePowerW)
        val busy = p.live(now)
        assertClose(11_000.0, busy.loadW - idle.loadW, 1.0)
        assertClose(11_000.0, busy.evW)
        assertEquals(true, p.get("/api/victron/devices", now)["devices"].array?.first()["charging"].bool)
        assertNull("nach einer Stunde endet es von selbst", p.ev(now.plusSeconds(3601)).activeOverride)

        // Laden stoppen und beenden.
        assertEquals(OverrideOutcome.Done(Action.STOP), p.override(EVEdit.stopCharging(null), Action.STOP, now))
        assertEquals(true, p.ev(now).activeOverride?.stop)
        assertEquals(OverrideOutcome.Done(Action.END), p.override(null, Action.END, now))
        assertNull(p.ev(now).activeOverride)
        assertEquals(400, p.post("/api/ev/override", jsonOf("kind" to "charge", "powerW" to 0), now).status)

        // Im Not-Halt: gespeichert, wirkt aber nicht. „Laden stoppen“ bleibt stehen.
        p.post("/api/control/stop", jsonOf(), now)
        assertEquals(
            OverrideOutcome.SavedButPaused(Action.CHARGE),
            p.override(EVEdit.chargeNow(11_000.0, null), Action.CHARGE, now),
        )
        assertFalse(p.vehicle(now.plusSeconds(60)).charging)
        p.override(EVEdit.stopCharging(null), Action.STOP, now)
        assertEquals(OverrideOutcome.KeptByEmergencyStop, p.override(null, Action.END, now))
    }

    @Test
    fun carFollowsItsWeek() {
        val p = plant()
        // Werktag 07:30: unterwegs. Mittags an einem sonnigen Werktag: lädt aus der Sonne.
        assertFalse(p.vehicle(local(2026, 11, 25, 7, 30)).plugged)
        val noon = p.vehicle(local(2026, 11, 25, 12, 0))
        assertTrue(noon.charging)
        assertClose(4200.0, noon.chargePowerW)
        // Abends wieder beim Ziel. Am Wochenende steht es.
        assertClose(80.0, p.vehicle(local(2026, 11, 25, 20, 0)).socPct, 0.01)
        val saturday = p.vehicle(local(2026, 11, 28, 7, 30))
        assertTrue(saturday.plugged)
        assertFalse(saturday.charging)
    }

    // ── Bedienen wirkt, Zeiten stimmen, Tage schließen aneinander an ────────

    @Test
    fun changedDefaultSetpointMovesTheFlow() {
        val p = plant()
        val now = local(2026, 11, 24, 16, 30)
        assertClose(0.0, p.live(now).gridImportW, 1.0, "ab Werk deckt der Akku das Haus")
        p.write("/api/schedule/config", jsonOf("defaultGridSetpointW" to 3000), now)
        val l = p.live(now)
        assertClose(3000.0, l.gridSetpointW)
        assertEquals("default", l.setpointSource)
        assertClose(3000.0, l.gridImportW - l.gridExportW, 5.0, "DVhub regelt auf den neuen Grundwert")
        assertTrue("der Akku lädt dabei aus dem Netz", l.batteryW > 1000)
        // Im Not-Halt schreibt DVhub nichts: wieder schlichter Eigenverbrauch.
        p.post("/api/control/stop", jsonOf(), now)
        assertClose(0.0, p.live(now).gridImportW, 1.0)
    }

    @Test
    fun chargeCurrentLimitsHowFastTheBatteryCharges() {
        val p = plant()
        // 11:15: Die Sonne lädt den Akku kräftig, der Börsenpreis ist positiv.
        val now = local(2026, 11, 24, 11, 15)
        val free = p.live(now)
        assertTrue(free.batteryW > 3000)
        // Regel von Hand: 20 A ≈ 1 kW.
        p.changeRule(Change.Add(Draft("chargeCurrentA", "10:00", "12:00", 20.0)), now)
        val limited = p.live(now)
        assertClose(20.0 * 52, limited.batteryW, 2.0)
        assertClose(free.gridExportW + free.batteryW - limited.batteryW, limited.gridExportW, 2.0, "der Rest geht ins Netz")
        assertClose(20.0, p.get("/api/schedule", now)["active"]["chargeCurrentA"]["value"].number)
        // Außerhalb der Regel gilt der Grundwert. Bei null lädt der Akku gar nicht.
        val later = local(2026, 11, 24, 12, 30)
        assertTrue(p.live(later).batteryW > 1000)
        p.write("/api/schedule/config", jsonOf("defaultChargeCurrentA" to 0), later)
        assertTrue(p.live(later).batteryW <= 0.5)
    }

    @Test
    fun stopSocRuleStaysOffOnceTheBatteryFellBelow() {
        val p = plant()
        fun DemoPlant.enabled(now: Instant) = rules(now).first { it.ruleId == "app-stopp" }.enabled
        val add = Change.Add(Draft("gridSetpointW", "09:00", "17:00", -2000.0, stopSocPct = 50.0))
        val morning = local(2026, 11, 24, 9, 5)
        p.changeRule(add, local(2026, 11, 24, 8, 0), "app-stopp")
        assertTrue(p.live(morning).soc < 50)
        // Um 09:05 liegt der Akku unter dem Stopp-Stand: Die Regel schaltet sich ab …
        assertFalse(p.enabled(morning))
        assertEquals("default", p.live(morning).setpointSource)
        // … und bleibt aus, auch wenn er am Nachmittag wieder voll ist.
        val afternoon = local(2026, 11, 24, 15, 30)
        assertTrue(p.live(afternoon).soc > 50)
        assertFalse(p.enabled(afternoon))
        assertEquals("default", p.live(afternoon).setpointSource)
        // Über dem Stopp-Stand angelegt, gilt eine solche Regel.
        val q = plant()
        q.changeRule(add, afternoon, "app-stopp")
        assertEquals("manual", q.live(afternoon).setpointSource)
        assertTrue(q.enabled(afternoon))
    }

    @Test
    fun chargeNowCountsOnlyTimeItReallyCharged() {
        val chargeNow = EVEdit.chargeNow(11_000.0, null)
        val halfHour = 11.0 * 0.5 / 60 * 100
        // Im Not-Halt gespeichert: Es lädt nichts, auch nicht rückwirkend nach dem Aufheben.
        val p = plant()
        val three = local(2026, 11, 24, 15, 0)
        val four = local(2026, 11, 24, 16, 0)
        p.post("/api/control/stop", jsonOf(), three)
        p.override(chargeNow, Action.CHARGE, three)
        assertClose(80.0, p.vehicle(four).socPct, 0.01)
        p.post("/api/control/resume", jsonOf(), four)
        assertClose(80.0, p.vehicle(four).socPct, 0.01, "kein Sprung beim Aufheben")
        assertClose(80 + halfHour, p.vehicle(four.plusSeconds(1800)).socPct, 0.05, "ab jetzt lädt es")

        // Unterwegs (werktags 07:00–08:30) lädt es nicht.
        val q = plant()
        val trip = DemoWorld.EV_TRIP_PCT
        q.override(chargeNow, Action.CHARGE, local(2026, 11, 25, 6, 30))
        assertClose(80 + halfHour, q.vehicle(local(2026, 11, 25, 7, 0)).socPct, 0.05)
        val back = q.vehicle(local(2026, 11, 25, 8, 30))
        assertClose(80 - trip + halfHour, back.socPct, 0.05, "die Fahrt kostet, unterwegs wurde nichts geladen")
        // Beendet: Was geladen ist, bleibt im Auto bis zur nächsten Fahrt.
        val nine = local(2026, 11, 25, 9, 0)
        val before = q.vehicle(nine).socPct
        assertEquals(OverrideOutcome.Done(Action.END), q.override(null, Action.END, nine))
        val after = q.vehicle(nine.plusSeconds(60))
        assertClose(before, after.socPct, 0.01, "kein Rücksprung beim Beenden")
        assertFalse(after.charging)
        assertClose(80 - trip, q.vehicle(local(2026, 11, 26, 8, 30)).socPct, 0.01, "nach der nächsten Fahrt gilt der Plan")

        // Voll ist voll.
        val r = plant()
        r.override(chargeNow, Action.CHARGE, three)
        val full = r.vehicle(three.plusSeconds(4 * 3600))
        assertClose(100.0, full.socPct)
        assertFalse(full.charging)
    }

    @Test
    fun timesFollowTheWallClockOnDaylightSavingDays() {
        // Sonntag, 29.03.2026: Um 02:00 springt die Uhr in Berlin auf 03:00. Der Tag hat 23 Stunden.
        val p = plant(local(2026, 3, 27, 10))
        val sunday = p.world.dayContaining(local(2026, 3, 29, 12))
        assertEquals(92, sunday.slotCount)
        assertEquals(92, p.dayRun(sunday).slots.size)
        assertClose(18.5, sunday.hourOf(local(2026, 3, 29, 18, 30)))
        assertEquals(local(2026, 3, 29, 7, 0), sunday.atHour(7.0))
        assertEquals("18:30", sunday.clockOf(local(2026, 3, 29, 18, 30)))
        // Abfahrt am Sonntag um 07:00 ist 07:00 an der Wand.
        val saturday = local(2026, 3, 28, 20, 0)
        p.changeWeek(WeekChange.Add(WeekDraft(7, "07:00")), saturday)
        assertEquals(local(2026, 3, 29, 7, 0), p.ev(saturday).nextDeparture)
        // Eine Regel 18:00–19:00 gilt von 18:00 bis 19:00 an der Wand.
        p.changeRule(Change.Add(Draft("gridSetpointW", "18:00", "19:00", -2000.0)), saturday)
        assertEquals("manual", p.live(local(2026, 3, 29, 18, 30)).setpointSource)
        assertNotEquals("manual", p.live(local(2026, 3, 29, 17, 30)).setpointSource)
        assertNotEquals("manual", p.live(local(2026, 3, 29, 19, 30)).setpointSource)
        // Die Sonne steht mittags am höchsten, nicht eine Stunde daneben.
        val peak = p.dayRun(sunday).slots.maxBy { it.pvKw + it.curtailedKwh * 4 }
        assertIn(12.0..14.5, sunday.hourOf(peak.start), "Spitze um ${sunday.clockOf(peak.start)}")
        // Herbst: 25 Stunden.
        assertEquals(100, p.dayRunAt(local(2026, 10, 25, 12)).slots.size)
        // Vorgaben des Plans tragen die Uhrzeit an der Wand.
        for (rule in p.dayRun(sunday).rules) assertEquals(sunday.clockOf(sunday.slotStart(rule.firstSlot)), rule.start)
    }

    /** In Swift rechnet `/api/status` an diesen Tagen nach der Umstellung mit der falschen Stunde. */
    @Test
    fun statusPricesMatchThePlanOnDaylightSavingDays() {
        for (noon in listOf(local(2026, 3, 29, 12), local(2026, 10, 25, 12))) {
            val p = plant(noon.minusSeconds(2 * 86_400L))
            val prices = PriceSeries.fromStatus(p.get("/api/status", noon)).associateBy { it.start }
            for (slot in p.dayRunAt(noon).slots) {
                assertClose(slot.spotCt, prices.getValue(slot.start).ctKwh, 0.006, "${slot.start}")
            }
            val range = p.get("/api/history/summary?view=day", noon)["range"]
            assertEquals(p.world.dayContaining(noon).start, parseIsoInstant(range["start"].string))
            assertEquals(p.world.dayContaining(noon).end, parseIsoInstant(range["end"].string))
        }
    }

    @Test
    fun daysConnectWithoutAJumpInTheBattery() {
        val p = plant()
        var day = p.world.dayOf(LocalDate.of(2025, 8, 20))
        repeat(120) {
            val next = p.world.dayAfter(day)
            assertClose(p.dayRun(day).endSoc, p.dayRun(next).slots[0].socStart, message = "Mitternacht vor ${next.date}")
            day = next
        }
        // Ein einzelner Tag allein gerechnet ergibt dasselbe.
        val alone = plant()
        val target = alone.world.dayOf(LocalDate.of(2025, 9, 27))
        assertEquals(p.dayRun(target), alone.dayRun(target))
        // Auch heute schließt an gestern an.
        val today = p.world.dayContaining(start)
        assertClose(p.dayRun(p.world.dayAfter(today, -1)).endSoc, p.dayRun(today).slots[0].socStart)
    }

    @Test
    fun olderSavedStateKeepsItsEdits() {
        val p = plant()
        p.post("/api/control/stop", jsonOf())
        p.override(EVEdit.stopCharging(null), Action.STOP, start)
        p.write("/api/schedule/config", jsonOf("defaultGridSetpointW" to -120))
        p.write("/api/ev", EVEdit.maxSoc(null)!!)
        assertNull(p.state.evMaxSocPct)
        val saved = p.state.toJson()
        // So hat ein früherer Stand gespeichert: ohne die später ergänzten und ohne die leeren Felder.
        val override = JsonObject(saved["evOverride"].obj!! - setOf("chargedPct", "accountedAt"))
        val old = JsonObject(saved - setOf("evExtraPct", "evMaxSocPct", "evOnce") + ("evOverride" to override))
        val restored = DemoState.fromJson(decodeJson(old.encoded()))!!
        assertEquals("was bedient wurde, bleibt", p.state, restored)
        assertTrue(restored.emergencyStop)
        assertClose(-120.0, restored.defaultGridSetpointW)
        assertEquals("stop", restored.evOverride?.kind)
        assertEquals(restored.evOverride?.startedAt, restored.evOverride?.accountedAt)
        assertClose(0.0, restored.evExtraPct)
        assertNull("Ausgeschaltetes bleibt aus", restored.evMaxSocPct)
        assertNull(restored.evOnce)
        // Der heutige Stand liest sich unverändert, Unlesbares gar nicht.
        assertEquals(p.state, DemoState.fromJson(decodeJson(saved.encoded())))
        assertNull(DemoState.fromJson(null))
        assertNull(DemoState.fromJson(jsonOf()))
        assertNull(DemoState.fromJson(JsonObject(saved + ("emergencyStop" to jsonOf()))))
    }

    @Test
    fun rejectedOverrideLeavesTheRunningOneAlone() {
        val p = plant()
        val now = local(2026, 11, 24, 15, 0)
        val later = now.plusSeconds(60)
        p.override(EVEdit.stopCharging(null), Action.STOP, now)
        val before = p.state
        assertEquals(400, p.post("/api/ev/override", jsonOf("kind" to "charge", "powerW" to 0), later).status)
        val noTime = jsonOf("kind" to "charge", "powerW" to 7000, "durationMin" to 0)
        assertEquals(400, p.post("/api/ev/override", noTime, later).status)
        assertEquals("eine abgelehnte Anfrage ändert nichts", before, p.state)
        assertEquals(true, p.ev(now.plusSeconds(120)).activeOverride?.stop)
    }

    @Test
    fun timesInTheDaylightSavingGapMoveForward() {
        val p = plant(local(2026, 3, 27, 10))
        // 29.03.2026: 02:30 gibt es nicht. Es gilt der erste Augenblick danach (03:00).
        val three = local(2026, 3, 29, 3, 0)
        val spring = p.world.dayContaining(local(2026, 3, 29, 12))
        assertEquals(three, spring.atHour(2.5))
        assertEquals(local(2026, 3, 29, 1, 30), spring.atHour(1.5))
        assertEquals(local(2026, 3, 29, 3, 15), spring.atHour(3.25))
        val saturday = local(2026, 3, 28, 20, 0)
        p.changeWeek(WeekChange.Add(WeekDraft(7, "02:30")), saturday)
        assertEquals(three, p.ev(saturday).nextDeparture)
        assertEquals("nicht übersprungen", three, p.ev(local(2026, 3, 29, 1, 45)).nextDeparture)
        // 25.10.2026: 02:30 gibt es zweimal. Es gilt das erste Mal, danach stimmt die Uhr wieder.
        val autumn = p.world.dayContaining(local(2026, 10, 25, 12))
        assertEquals(autumn.start.plusSeconds(9000), autumn.atHour(2.5))
        assertEquals(local(2026, 10, 25, 7, 0), autumn.atHour(7.0))
        assertClose(7.0, autumn.hourOf(autumn.atHour(7.0)))
    }

    @Test
    fun chargedEnergyNeverShrinksWhenAskedLater() {
        val p = plant()
        // Mittwoch 06:58: zwei Minuten laden, dann fährt das Auto (07:00–08:30).
        val begin = local(2026, 11, 25, 6, 58)
        p.override(EVEdit.chargeNow(11_000.0, null), Action.CHARGE, begin)
        val o = p.state.evOverride!!
        val twoMinutes = 11.0 * (2.0 / 60) / 60 * 100
        fun charged(hour: Int, minute: Int) = p.overrideCharged(o, local(2026, 11, 25, hour, minute))
        assertClose(twoMinutes, charged(7, 0), 1e-6)
        val course = (0..120).map { p.overrideCharged(o, begin.plusSeconds(it * 60L)) }
        assertTrue("wächst nur", course.zipWithNext().all { (a, b) -> b >= a - 1e-9 })
        assertClose(twoMinutes, charged(7, 2), 1e-6, "unterwegs kommt nichts dazu und nichts weg")
        assertClose(2 * twoMinutes, charged(8, 32), 1e-6, "ab 08:30 lädt es weiter")
    }

    @Test
    fun unknownRequestsAreRejected() {
        val p = plant()
        fun status(method: String, path: String) = p.respond(method, path, jsonOf(), start).status
        assertEquals(404, status("GET", "/api/irgendwas"))
        assertEquals(404, status("POST", "/api/status"))
        assertEquals(400, status("GET", "/api/history/summary?view=quartal&date=2026-11-24"))
        assertEquals(400, status("GET", "/api/history/summary?view=day&date=gestern"))
    }
}
