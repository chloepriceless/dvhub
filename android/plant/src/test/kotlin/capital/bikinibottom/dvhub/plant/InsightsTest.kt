// Börsenpreise, Detailwerte, Historie und Energiefluss. Wie InsightsTests.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.plant.FlowEdge.Node
import kotlinx.serialization.json.JsonArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class InsightsTest {
    // ── Börsenpreise ────────────────────────────────────────────────────────

    @Test
    fun pricesFromStatusWithImportTariff() {
        val status = jsonOf(
            "epex" to jsonOf(
                "data" to listOf(
                    jsonOf("ts" to ms("2026-11-13T10:15:00Z"), "ct_kwh" to 9.5, "eur_mwh" to 95),
                    jsonOf("ts" to ms("2026-11-13T10:00:00Z"), "ct_kwh" to 8.25, "eur_mwh" to 82.5),
                    jsonOf("ts" to ms("2026-11-13T10:30:00Z"), "ct_kwh" to -1.2, "eur_mwh" to -12),
                    jsonOf("ts" to ms("2026-11-13T10:30:00Z"), "ct_kwh" to -1.2, "eur_mwh" to -12), // doppelt
                ),
            ),
            "userEnergyPricing" to jsonOf(
                "slots" to listOf(jsonOf("ts" to ms("2026-11-13T10:00:00Z"), "importPriceCtKwh" to 31.4)),
            ),
        )
        val p = PriceSeries.fromStatus(status)
        assertEquals(3, p.size)
        assertClose(8.25, p[0].ctKwh)
        assertClose(31.4, p[0].importCtKwh)
        assertNull(p[1].importCtKwh)
        assertClose(900.0, p[0].seconds)
        // Der letzte Abschnitt bekommt die übliche Länge.
        assertClose(900.0, p[2].seconds)
        val stats = PriceSeries.stats(p)!!
        assertClose(-1.2, stats.min.ctKwh)
        assertClose(9.5, stats.max.ctKwh)
        assertEquals(1, stats.negativeSlots)
        assertClose((8.25 + 9.5 - 1.2) / 3, stats.average)
        assertClose(9.5, PriceSeries.current(p, iso("2026-11-13T10:20:00Z"))?.ctKwh)
    }

    @Test
    fun hourlyPricesAndGapsDoNotStretch() {
        val rows = listOf("00" to 5, "01" to 6, "02" to 7, "09" to 8) // Lücke vor 09
            .map { (hour, ct) -> jsonOf("ts" to ms("2026-11-13T$hour:00:00Z"), "ct_kwh" to ct) }
        val p = PriceSeries.fromStatus(jsonOf("epex" to jsonOf("data" to rows)))
        assertEquals(listOf(3600.0, 3600.0, 3600.0, 3600.0), p.map { it.seconds })
    }

    @Test
    fun pricesTolerateMissingOrBrokenData() {
        fun prices(row: Any) = PriceSeries.fromStatus(jsonOf("epex" to jsonOf("data" to listOf(row))))
        assertTrue(prices(jsonOf("ts" to "kaputt", "ct_kwh" to 3)).isEmpty())
        assertTrue(PriceSeries.fromStatus(jsonOf()).isEmpty())
        assertNull(PriceSeries.stats(emptyList()))
        // eur_mwh als Rückfall, ISO-Text als Zeitstempel.
        assertClose(12.0, prices(jsonOf("ts" to "2026-11-13T10:00:00.000Z", "eur_mwh" to 120)).first().ctKwh)
    }

    @Test
    fun priceDayFollowsTheGivenZone() {
        val points = listOf("2026-10-24T21:45:00Z", "2026-10-24T22:00:00Z", "2026-10-25T22:45:00Z", "2026-10-25T23:00:00Z")
            .map { PricePoint(iso(it), iso(it).plusSeconds(900), ctKwh = 1.0) }
        // 25.10.2026 hat in Berlin 25 Stunden.
        assertEquals(points.subList(1, 3), PriceSeries.day(points, local(2026, 10, 25), BERLIN))
    }

    // ── Detailwerte ─────────────────────────────────────────────────────────

    @Test
    fun statusDetailReadsSourcesPhasesAndFlows() {
        val status = jsonOf(
            "now" to ms("2026-11-13T12:00:00Z"),
            "victron" to jsonOf(
                "pvTotalW" to 5200, "pvPowerW" to 3100, "pvAcW" to 2100,
                "acPvL1W" to 700, "acPvL2W" to 700, "acPvL3W" to 700,
                "soc" to 61.5, "batteryPowerW" to -800, "minSocPct" to 10, "maxDischargeW" to -1,
                "gridImportW" to 0, "gridExportW" to 2400, "gridSetpointW" to -50, "selfConsumptionW" to 3600,
                "solarDirectUseW" to 2800, "solarToGridW" to 2400, "batteryDirectUseW" to 800,
                "secondBatterySocPct" to null,
            ),
            "meter" to jsonOf(
                "grid_l1_w" to -800, "grid_l2_w" to -800, "grid_l3_w" to -800, "grid_total_w" to -2400,
                "semantics" to jsonOf("positiveMeans" to "grid_import"),
            ),
            "schedule" to jsonOf("active" to jsonOf("gridSetpointW" to jsonOf("value" to -50, "source" to "eos"))),
            "costs" to jsonOf(
                "day" to "2026-11-13", "importKwh" to 1.2, "exportKwh" to 9.8, "costEur" to 0.36, "revenueEur" to 0.88,
                "netEur" to 0.52, "priceNowCtKwh" to 9.1,
            ),
            "userEnergyPricing" to jsonOf("current" to jsonOf("importPriceCtKwh" to 30.2)),
        )
        val d = StatusDetail.from(status)!!
        assertClose(3100.0, d.pvDcW)
        assertEquals(listOf(700.0, 700.0, 700.0), d.pvAcPhasesW)
        assertTrue(d.pvAc2PhasesW.isEmpty())
        assertClose(-800.0, d.batteryPowerW)
        assertNull(d.secondSocPct)
        assertEquals(listOf(-800.0, -800.0, -800.0), d.gridPhasesW)
        assertClose(-800.0, d.gridPhaseAsImport(-800.0))
        assertEquals("eos", d.activeSetpointSource)
        assertClose(0.52, d.today(iso("2026-11-13T12:00:00Z")).netEur)
        assertClose(30.2, d.importPriceNowCtKwh)
        assertClose(3600.0, d.loadW)
        assertNotNull(d.at)
        // Standard in DVhub ist „feed_in“ (positiv = Einspeisung), auch wenn die Angabe fehlt.
        assertClose(-3000.0, d.copy(gridPositiveMeans = "feed_in").gridPhaseAsImport(3000.0))
        assertClose(-3000.0, d.copy(gridPositiveMeans = null).gridPhaseAsImport(3000.0))
        assertNull(StatusDetail.from(JsonArray(emptyList())))
    }

    @Test
    fun missingAlarmSeverityStaysUnknown() {
        val status = jsonOf("victronAlarms" to jsonOf("active" to listOf(jsonOf("key" to "x"))))
        assertEquals(listOf(StatusDetail.Alarm("x", "x", null)), StatusDetail.from(status)!!.alarms)
    }

    // ── Historie ────────────────────────────────────────────────────────────

    private fun day(body: kotlinx.serialization.json.JsonElement, date: String = "2026-11-13") =
        HistorySummary.from(body, HistoryPeriod.DAY, date, BERLIN)!!

    @Test
    fun historyDaySummaryMergesEnergyAndMoneyPerSlot() {
        val ts = "2026-11-13T10:00:00.000Z"
        val s = day(
            jsonOf(
                "kpis" to jsonOf(
                    "pvKwh" to 20, "loadKwh" to 10, "importKwh" to 2, "exportKwh" to 12, "gridShareKwh" to 2,
                    "solarToGridKwh" to 10, "exportRevenueEur" to 1.2, "gridCostEur" to 0.6, "netEur" to 0.4,
                    "estimated" to false,
                ),
                "charts" to jsonOf(
                    "dayEnergyLines" to listOf(
                        jsonOf("ts" to ts, "label" to "11:00", "pvKwh" to 1.5, "loadKwh" to 0.3, "estimated" to false),
                    ),
                    "dayFinancialLines" to listOf(jsonOf("ts" to ts, "exportRevenueEur" to 0.1, "netEur" to 0.08)),
                    "dayPriceLines" to listOf(
                        jsonOf("ts" to ts, "marketPriceCtKwh" to 9.1, "userImportPriceCtKwh" to null),
                    ),
                ),
                "rows" to emptyList<Any>(),
            ),
        )
        assertEquals(1, s.rows.size)
        assertClose(1.5, s.rows[0].value("pvKwh"))
        assertClose(0.1, s.rows[0].value("exportRevenueEur"))
        assertNull("Wahrheitswerte sind keine Zahlen", s.rows[0].value("estimated"))
        assertClose(9.1, s.dayPrices.first().value("marketPriceCtKwh"))
        assertNull(s.dayPrices.first().value("userImportPriceCtKwh"))
        assertClose(0.6, s.importCostEur)
        assertClose(0.4, s.netEur)
        assertClose(80.0, s.autarkyPct)
        assertClose(50.0, s.selfUsePct)
    }

    /** Der Tag der Box kann 23 oder 25 Stunden haben und muss nicht der Tag des Handys sein. */
    @Test
    fun historyDayRangeFromResponseCoversTwentyFiveHourDay() {
        val s = day(
            jsonOf(
                "kpis" to jsonOf("pvKwh" to 1),
                "range" to jsonOf(
                    "startDate" to "2026-10-25", "endDateExclusive" to "2026-10-26",
                    "start" to "2026-10-24T22:00:00.000Z", "end" to "2026-10-25T23:00:00.000Z",
                ),
                "charts" to jsonOf("dayEnergyLines" to emptyList<Any>()),
            ),
            "2026-10-25",
        )
        val domain = s.dayDomain!!
        assertEquals(iso("2026-10-24T22:00:00Z"), domain.start)
        assertClose(25 * 3600.0, secondsBetween(domain.start, domain.endInclusive))
        assertNull("ohne range rechnet die App selbst", day(jsonOf("kpis" to jsonOf("pvKwh" to 1))).dayDomain)
    }

    @Test
    fun historyPeriodRowsUseLocalDates() {
        val body = jsonOf(
            "kpis" to jsonOf("pvKwh" to 300, "importCostEur" to 12.5, "exportRevenueEur" to 20),
            "rows" to listOf(
                jsonOf("key" to "2026-11", "label" to "2026-11", "pvKwh" to 120),
                jsonOf("key" to "2026-10", "label" to "2026-10", "pvKwh" to 180),
            ),
        )
        val s = HistorySummary.from(body, HistoryPeriod.YEAR, "2026-11-13", BERLIN)!!
        assertEquals(listOf("2026-11", "2026-10"), s.rows.map { it.key })
        assertEquals(11, s.rows[0].date!!.atZone(BERLIN).monthValue)
        assertClose(12.5, s.importCostEur, message = "ohne gridCostEur gilt importCostEur")
        assertClose(7.5, s.netEur, message = "ohne netEur: Erlös minus Bezugskosten")
        assertNull(s.autarkyPct)
        assertNull(HistorySummary.from(jsonOf("ok" to false), HistoryPeriod.WEEK, "2026-11-13", BERLIN))
    }

    @Test
    fun missingHistoryValuesNeverBecomeZero() {
        val s = day(jsonOf("kpis" to jsonOf("pvKwh" to 20, "loadKwh" to 10, "gridCostEur" to 2)))
        assertNull("ohne Netzbezug keine Autarkie von 100 %", s.autarkyPct)
        assertNull("ohne Einspeisung keine Quote von 100 %", s.selfUsePct)
        assertNull(s.exportRevenueEur)
        assertNull("ohne Erlös kein Netto", s.netEur)
        assertNull(HistoryRow("x", "x", null, emptyMap()).value("pvKwh"))
    }

    @Test
    fun historyHelpers() {
        assertTrue(
            HistorySummary.isProRequired(403, jsonOf("error" to "pro_required", "feature" to "history-multiperiod")),
        )
        assertFalse(HistorySummary.isProRequired(403, jsonOf("error" to "forbidden")))
        val d = local(2026, 1, 31, 0)
        fun shifted(view: HistoryPeriod, count: Int) =
            HistorySummary.dateParam(HistorySummary.shift(d, view, count, BERLIN), BERLIN)
        assertEquals("2026-01-31", HistorySummary.dateParam(d, BERLIN))
        assertEquals("2026-02-28", shifted(HistoryPeriod.MONTH, 1))
        assertEquals("2026-01-24", shifted(HistoryPeriod.WEEK, -1))
        assertNull(HistorySummary.localDate("kein-datum", BERLIN))
        assertNull(HistorySummary.localDate("2026-13", BERLIN))
        assertEquals("week", HistoryPeriod.WEEK.param)
    }

    // ── Energiemengen je Viertelstunde ──────────────────────────────────────

    private val from: Instant = iso("2026-11-18T23:00:00Z")
    private val to: Instant = from.plusSeconds(86_400)

    private fun energyLines(vararg lines: Any) = day(
        jsonOf("kpis" to jsonOf("pvKwh" to 3), "charts" to jsonOf("dayEnergyLines" to lines.toList())),
        "2026-11-19",
    )

    /** Reihenfolge durcheinander, ein doppelter Zeitstempel, ein Slot nach „jetzt“, einer vom Vortag. */
    private val energyDay = energyLines(
        jsonOf(
            "ts" to "2026-11-19T11:15:00.000Z", "solarDirectUseKwh" to 0.25, "solarToBatteryKwh" to 0.5,
            "solarToGridKwh" to 0.75, "batteryDirectUseKwh" to 0, "batteryToGridKwh" to 0,
            "gridDirectUseKwh" to 0, "gridToBatteryKwh" to 0, "incomplete" to false,
        ),
        jsonOf(
            "ts" to "2026-11-19T11:00:00.000Z", "solarDirectUseKwh" to 0.1, "solarToBatteryKwh" to 0,
            "solarToGridKwh" to 0, "batteryDirectUseKwh" to 0.2, "batteryToGridKwh" to 0.3,
            "gridDirectUseKwh" to 0.4, "gridToBatteryKwh" to 0.5,
        ),
        jsonOf("ts" to "2026-11-19T11:00:00.000Z", "solarDirectUseKwh" to 9),
        jsonOf("ts" to "2026-11-19T11:30:00.000Z", "solarDirectUseKwh" to -1, "gridDirectUseKwh" to null),
        jsonOf("ts" to "2026-11-19T11:45:00.000Z", "solarDirectUseKwh" to 5),
        jsonOf("ts" to "2026-11-18T22:45:00.000Z", "solarDirectUseKwh" to 7),
        jsonOf("label" to "ohne Zeit", "solarDirectUseKwh" to 1),
    )

    @Test
    fun energySlotsKeepOnlyPastSlotsOfTheDayInOrder() {
        val now = iso("2026-11-19T11:40:00Z")
        val slots = EnergyDay.slots(energyDay, from, to, now)
        assertEquals(
            listOf("2026-11-19T11:00:00Z", "2026-11-19T11:15:00Z", "2026-11-19T11:30:00Z").map(::iso),
            slots.map { it.start },
        )
        assertClose(900.0, secondsBetween(slots[0].start, slots[0].end))
        assertClose(0.1, slots[0].solarToHomeKwh, message = "bei doppeltem Zeitstempel gilt die erste Zeile")
        assertClose(0.0, slots[2].solarToHomeKwh, message = "negative Anteile zählen als null")
        assertNull("fehlende Anteile bleiben unbekannt", slots[2].gridToHomeKwh)
        assertNull(slots[2].sourceKwh(EnergyParty.GRID))
        assertNull(slots[2].gridNetKw)
        assertTrue(slots[2].bars.isEmpty())
        assertTrue(EnergyDay.hasFlows(slots))
        assertFalse(EnergyDay.hasFlows(listOf(slots[2])))
        assertTrue("vor Tagesbeginn ist nichts vergangen", EnergyDay.slots(energyDay, from, to, from).isEmpty())
        val week = energyDay.copy(view = HistoryPeriod.WEEK)
        assertTrue("nur die Tagesansicht hat Slots", EnergyDay.slots(week, from, to, now).isEmpty())
        assertNull("ohne Werte keine Summe", EnergyDay.totals(emptyList()).solarKwh)
    }

    @Test
    fun energySlotStacksSourcesUpAndSinksDownInKw() {
        val slots = EnergyDay.slots(energyDay, from, to, to)
        val a = slots[0]
        // Quellen: Solar 0,1 · Akku 0,5 · Netz 0,9 kWh; Ziele: Haus 0,7 · Akku 0,5 · Netz 0,3 kWh.
        assertClose(0.1, a.sourceKwh(EnergyParty.SOLAR))
        assertClose(0.5, a.sourceKwh(EnergyParty.BATTERY))
        assertClose(0.9, a.sourceKwh(EnergyParty.GRID))
        assertClose(0.7, a.sinkKwh(EnergyParty.HOME))
        assertClose(0.5, a.sinkKwh(EnergyParty.BATTERY))
        assertClose(0.3, a.sinkKwh(EnergyParty.GRID))
        assertClose(0.0, a.sourceKwh(EnergyParty.HOME))
        assertClose(0.0, a.sinkKwh(EnergyParty.SOLAR))
        assertClose(0.0, a.batteryNetKw)
        assertClose(2.4, a.gridNetKw, message = "0,6 kWh Bezug netto in 15 min = 2,4 kW")
        val bars = a.bars
        assertEquals(
            listOf(
                EnergyParty.SOLAR, EnergyParty.BATTERY, EnergyParty.GRID,
                EnergyParty.HOME, EnergyParty.BATTERY, EnergyParty.GRID,
            ),
            bars.map { it.party },
        )
        assertEquals(listOf(true, true, true, false, false, false), bars.map { it.isSource })
        val want = listOf(0.0 to 0.4, 0.4 to 2.4, 2.4 to 6.0, 0.0 to -2.8, -2.8 to -4.8, -4.8 to -6.0)
        for ((bar, edge) in bars.zip(want)) {
            assertClose(edge.first, bar.fromKw)
            assertClose(edge.second, bar.toKw)
        }
        assertEquals(bars.size, bars.map { it.id }.toSet().size)
        // Reiner Solar-Slot: nur, was da ist.
        assertEquals(
            listOf(EnergyParty.SOLAR, EnergyParty.HOME, EnergyParty.BATTERY, EnergyParty.GRID),
            slots[1].bars.map { it.party },
        )
        assertClose(2.0, slots[1].batteryNetKw)
        assertClose(-3.0, slots[1].gridNetKw)

        val t = EnergyDay.totals(slots.take(2))
        assertClose(1.6, t.solarKwh)
        assertClose(0.95, t.homeKwh)
        assertClose(0.9, t.importKwh)
        assertClose(1.05, t.exportKwh)
        assertClose(1.0, t.batteryChargeKwh)
        assertClose(0.5, t.batteryDischargeKwh)
        val extent = EnergyDay.extentKw(slots.take(2))
        assertClose(6.0, extent.upKw)
        assertClose(6.0, extent.downKw)
    }

    @Test
    fun energySlotsStayQuarterHoursAcrossGapsAndCountTheSecondBattery() {
        // Zeilen im Halbstundenabstand bleiben Viertelstunden, dazwischen ist eine Lücke.
        val s = energyLines(
            jsonOf("ts" to "2026-11-19T08:00:00.000Z", "solarDirectUseKwh" to 0.5),
            jsonOf(
                "ts" to "2026-11-19T08:30:00.000Z", "solarDirectUseKwh" to 0.25,
                "solarToBatteryKwh" to 0.1, "secondSolarToBatteryKwh" to 0.2,
            ),
            jsonOf(
                "ts" to "2026-11-19T09:00:00.000Z", "secondBatteryDirectUseKwh" to 0.3,
                "secondBatteryToGridKwh" to 0.1, "secondGridToBatteryKwh" to 0.05,
                "batteryToSecondBatteryKwh" to 9, "secondBatteryToBatteryKwh" to 9,
            ),
        )
        val slots = EnergyDay.slots(s, from, to, to)
        assertEquals(listOf(900.0, 900.0, 900.0), slots.map { secondsBetween(it.start, it.end) })
        assertClose(2.0, slots[0].kw(slots[0].sourceKwh(EnergyParty.SOLAR)!!), message = "0,5 kWh in 15 min = 2 kW")
        assertTrue(slots[0].start in slots[0] && slots[0].end !in slots[0])
        assertFalse("08:15 fehlt und bleibt eine Lücke", slots.any { slots[0].end in it })
        assertClose(0.3, slots[1].solarToBatteryKwh, message = "PV in beide Akkus")
        assertClose(0.55, slots[1].sourceKwh(EnergyParty.SOLAR))
        // Nur der zweite Akku arbeitet. Umladen zwischen den Akkus zählt nicht.
        assertClose(0.3, slots[2].batteryToHomeKwh)
        assertClose(0.1, slots[2].batteryToGridKwh)
        assertClose(0.05, slots[2].gridToBatteryKwh)
        assertClose(0.4, slots[2].sourceKwh(EnergyParty.BATTERY))
        assertTrue(slots[2].bars.isNotEmpty())
    }

    // ── Energiefluss ────────────────────────────────────────────────────────

    private fun status(pv: Double, load: Double, battery: Double, bought: Double, sold: Double) = LiveStatus(
        pvTotalW = pv, loadW = load, batteryPowerW = battery, gridImportW = bought, gridExportW = sold,
    )

    private fun edges(status: LiveStatus) = FlowEdge.edges(status).associateBy { it.node }

    @Test
    fun flowDirectionsFollowDVhubSigns() {
        val e = edges(status(5000.0, 900.0, 1500.0, 0.0, 2600.0))
        assertEquals(true, e[Node.PV]?.towardHub)
        assertEquals(false, e[Node.HOME]?.towardHub)
        assertEquals("+ = Laden: von der Mitte in den Akku", false, e[Node.BATTERY]?.towardHub)
        assertEquals("Einspeisung: von der Mitte ins Netz", false, e[Node.GRID]?.towardHub)
        val e2 = edges(status(5000.0, 900.0, -800.0, 400.0, 0.0))
        assertEquals(true, e2[Node.BATTERY]?.towardHub)
        assertEquals(true, e2[Node.GRID]?.towardHub)
        assertClose(800.0, e2[Node.BATTERY]?.watts)
    }

    @Test
    fun flowSpeedAndDensityGrowWithPower() {
        fun pv(watts: Double) = FlowEdge(Node.PV, towardHub = true, watts = watts)
        val idle = pv(10.0)
        assertFalse(idle.active)
        assertEquals(0, idle.particleCount)
        assertClose(0.0, idle.speed)
        val small = pv(150.0)
        val big = pv(9000.0)
        assertTrue(big.speed > small.speed)
        assertTrue(big.particleCount > small.particleCount)
        assertTrue(pv(1e9).particleCount <= FlowEdge.MAX_PARTICLES)
        assertTrue(pv(1e9).speed <= 0.6)
        // Dichte wie im Web-Leitstand proportional zur Leistung.
        assertEquals(18, pv(1000.0).particleCount)
        assertEquals(36, pv(2000.0).particleCount)
        assertTrue(small.particleCount >= 4)
        // Positionen bleiben in 0…1 und laufen in Flussrichtung.
        for (step in 0 until 14) {
            for (i in 0 until big.particleCount) assertIn(0.0..1.0, big.position(i, step * 0.37))
        }
        val out = FlowEdge(Node.HOME, towardHub = false, watts = 2000.0)
        assertTrue("vom Mittelpunkt weg nimmt die Position ab", out.position(0, 0.12) < out.position(0, 0.10))
    }

    /** Partikel tragen die Farbe ihrer Quelle: zum Haus gemischt aus PV, Akku und Netz. */
    @Test
    fun flowSourcesMixLikeTheWebDashboard() {
        var e = edges(status(3000.0, 4000.0, -500.0, 500.0, 0.0))
        assertEquals(mapOf(Node.PV to 1.0), e[Node.PV]?.sources)
        assertEquals("Entladen: der Akku ist selbst die Quelle", mapOf(Node.BATTERY to 1.0), e[Node.BATTERY]?.sources)
        assertEquals(mapOf(Node.GRID to 1.0), e[Node.GRID]?.sources)
        val home = e.getValue(Node.HOME)
        assertClose(0.75, home.sources[Node.PV])
        assertClose(0.125, home.sources[Node.BATTERY])
        assertClose(0.125, home.sources[Node.GRID])
        assertEquals(Node.PV, home.source(0.1))
        assertEquals(Node.BATTERY, home.source(0.8))
        assertEquals(Node.GRID, home.source(0.9))
        assertEquals(Node.GRID, home.source(0.999999))

        // Überschuss: Akku und Netz bekommen PV-Strom, kein Bezug.
        e = edges(status(6000.0, 1000.0, 2000.0, 0.0, 3000.0))
        assertEquals(mapOf(Node.PV to 1.0), e[Node.HOME]?.sources)
        assertEquals(mapOf(Node.PV to 1.0), e[Node.BATTERY]?.sources)
        assertEquals(mapOf(Node.PV to 1.0), e[Node.GRID]?.sources)
        assertEquals(Node.PV, e[Node.GRID]?.source(0.5))

        // Nachts: Der Akku lädt aus dem Netz, das Haus läuft am Netz.
        e = edges(status(0.0, 500.0, 1500.0, 2000.0, 0.0))
        assertEquals(mapOf(Node.GRID to 1.0), e[Node.BATTERY]?.sources)
        assertEquals(Node.GRID, e[Node.HOME]?.source(0.3))

        // Keine Quelle gemessen: Rückfall ohne Absturz.
        assertEquals(Node.GRID, edges(LiveStatus())[Node.HOME]?.source(0.5))
    }

    @Test
    fun missingFlowValuesStayUnknown() {
        assertTrue(FlowEdge.edges(LiveStatus()).all { it.watts == null && !it.active && it.particleCount == 0 })
        assertNull("nur ein Zählerwert ergibt kein Netto", LiveStatus(gridImportW = 0.0).gridNetW)
        assertClose(0.0, edges(status(0.0, 0.0, 0.0, 0.0, 0.0))[Node.GRID]?.watts, message = "gemessene 0 bleibt 0")
    }
}
