// Die Modelle der Ansichten gegen die gemeinsamen Testdaten (resources/ansichten, siehe
// HERKUNFT.txt). Die erwarteten Werte rechnet der echte Server- und Web-Code.
// Wie ViewModelTests.swift und ImportOutlookTests.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.long
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.present
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.TariffReport.CompareState
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class ViewModelTest {
    private fun cases(file: String): List<JsonElement> =
        parsed(javaClass.getResource("/ansichten/$file")!!.readText())["cases"].array!!

    private fun millis(v: JsonElement?): Instant = Instant.ofEpochMilli(v.long!!)

    // ── Netzbezug heute ─────────────────────────────────────────────────────

    private val unknown = StatusDetail.DayCosts()

    private fun costs(day: Any?, timeZone: String? = null, vararg values: Pair<String, Any?>) = StatusDetail.from(
        jsonOf("timeZone" to timeZone, "costs" to jsonOf("day" to day, *values)),
    )!!

    @Test
    fun todayIsUnknownWithoutMeterValues() {
        val now = iso("2026-11-29T13:00:00Z")
        // So antwortet ein echter DVhub ohne Zählerwerte: kein Tag, aber überall 0.
        val zeros = arrayOf<Pair<String, Any?>>(
            "importKwh" to 0, "exportKwh" to 0, "costEur" to 0, "revenueEur" to 0, "netEur" to 0,
        )
        for (day in listOf(null, "", "kaputt", "2026-11", 20261129, "2026-11-28", "2026-11-30")) {
            assertEquals("Tag $day", unknown, costs(day, null, *zeros).today(now))
        }
        assertEquals(unknown, StatusDetail.from(jsonOf("costs" to jsonOf(*zeros)))!!.today(now))
        assertEquals(unknown, StatusDetail.from(jsonOf())!!.today(now))
        assertEquals(StatusDetail.DayCosts(0.0, 0.0, 0.0, 0.0, 0.0), costs("2026-11-29", null, *zeros).today(now))
    }

    @Test
    fun todayIsNeverNettedAndEndsWithTheDay() {
        val d = costs("2026-11-29", null, "importKwh" to 12.5, "exportKwh" to 0)
        val today = d.today(iso("2026-11-29T22:59:00Z"))
        assertClose(12.5, today.importKwh)
        assertClose(0.0, today.exportKwh, message = "gemessene 0 bleibt 0")
        assertNull("nicht gemeldet bleibt unbekannt", today.costEur)
        assertEquals("in Deutschland ist schon der 30.11.", unknown, d.today(iso("2026-11-29T23:01:00Z")))
    }

    @Test
    fun todayFollowsTheZoneOfTheBox() {
        val late = iso("2026-11-29T23:30:00Z")
        fun importKwh(timeZone: String?) = costs("2026-11-29", timeZone, "importKwh" to 3).today(late).importKwh
        assertClose(3.0, importKwh("America/New_York"))
        assertNull(importKwh("Europe/Berlin"))
        assertNull("unbekannte Zone: Europe/Berlin", importKwh("Mond/Krater"))
    }

    @Test
    fun courseIsHiddenWhenItContradictsTheMeter() {
        val start = iso("2026-11-29T08:00:00Z")
        val points = List(12) { PowerSample(start.plusSeconds(it * 300L), 2000.0) }
        assertNotNull(DayEnergy.matchingMeter(points, 2.1))
        assertNull("Verlauf 2 kWh, Zähler 9 kWh: nur der Wert", DayEnergy.matchingMeter(points, 9.0))
        assertNull(DayEnergy.matchingMeter(points, null))
        assertNull(DayEnergy.matchingMeter(emptyList(), 2.0))
        // Der Verlauf ergibt 2 kWh, zehn Minuten Spitze sind ⅓ kWh. Nach unten gelten dazu
        // 0,5 kWh, nach oben 20 % des Zählerwerts (größer als 0,5 kWh).
        val lowest = 2 - 0.5 - 1.0 / 3
        val highest = (2 + 1.0 / 3) / 0.8
        assertNotNull(DayEnergy.matchingMeter(points, lowest + 0.01))
        assertNull(DayEnergy.matchingMeter(points, lowest - 0.01))
        assertNotNull(DayEnergy.matchingMeter(points, highest - 0.01))
        assertNull(DayEnergy.matchingMeter(points, highest + 0.01))
    }

    // ── EOS-Plan ────────────────────────────────────────────────────────────

    private fun answer(status: Int, body: JsonElement) = EosPlanAnswer.from(LinkResponse(status, body))

    private fun plan(body: JsonElement?): EosPlan = (answer(200, body!!) as EosPlanAnswer.Plan).plan

    @Test
    fun eosPlanMatchesTheWeb() {
        val series = mapOf<String, (EosPlan.Row) -> Double?>(
            "soc" to { it.socPct }, "pv" to { it.pvKw }, "load" to { it.loadKw },
            "feed" to { it.feedInKw }, "import" to { it.importKw },
        )
        val cases = cases("eos-plan.json")
        assertEquals(2, cases.size)
        for (c in cases) {
            val name = c["name"].string
            val plan = plan(c["input"])
            for ((key, value) in series) {
                val want = c["expected"][key].array!!
                assertEquals("$name $key", want.map { millis(it["x"]) }, plan.rows.map { it.start })
                assertEquals("$name $key", want.map { it["y"].number }, plan.rows.map(value))
            }
            assertEquals(name, parseIsoInstant(c["expected"]["estimatedFrom"].string), plan.estimatedFrom)
            assertEquals(name, iso("2026-11-29T12:58:00Z"), plan.generatedAt)
            assertEquals(name, iso("2026-11-29T13:00:00Z"), plan.fetchedAt)
        }
    }

    @Test
    fun eosPlanGapsSlotsAndRecalculation() {
        val (quarter, hourly) = cases("eos-plan.json").map { plan(it["input"]) }
        assertEquals("ein fehlender Wert trennt die Linie", listOf(1, 1), quarter.runs { it.pvKw }.map { it.size })
        assertEquals(listOf(3), quarter.runs { it.loadKw }.map { it.size })
        assertClose(0.5, quarter.rows[0].kwh(quarter.rows[0].pvKw))
        assertTrue(quarter.isCurrent)
        assertClose(3600.0, secondsBetween(hourly.rows[0].start, hourly.rows[0].end))
        assertEquals(listOf(false, true), hourly.rows.map { it.priceEstimated })
        assertFalse(hourly.isCurrent)
        val missingRow = quarter.copy(rows = quarter.rows - quarter.rows[1])
        assertEquals("eine fehlende Zeile trennt die Linie", listOf(1, 1), missingRow.runs { it.loadKw }.map { it.size })
    }

    @Test
    fun eosPlanStates() {
        val forbidden = EosPlanAnswer.Unavailable(403)
        assertEquals(EosPlanAnswer.ProRequired, answer(403, jsonOf("error" to "pro_required")))
        assertEquals("nicht jedes 403 heißt Pro", forbidden, answer(403, jsonOf("error" to "forbidden")))
        assertEquals(forbidden, answer(403, jsonOf()))
        assertEquals(EosPlanAnswer.Unavailable(500), answer(500, jsonOf("error" to "pro_required")))
        assertEquals(EosPlanAnswer.Off, answer(200, parsed("""{"available":false,"reason":"eos_off","output":null}""")))
        assertEquals(
            EosPlanAnswer.NotAnswering,
            answer(200, jsonOf("available" to false, "reason" to "eos_not_answering")),
        )
        assertEquals(EosPlanAnswer.NoPlan, answer(200, parsed("""{"available":true,"output":{"rows":[]}}""")))
        assertEquals(EosPlanAnswer.NoPlan, answer(200, parsed("""{"available":true,"output":null}""")))
    }

    // ── Ladeplan ────────────────────────────────────────────────────────────

    @Test
    fun chargePlanMatchesServerAndWeb() {
        val cases = cases("eauto-ladeplan.json")
        assertEquals(3, cases.size)
        for (c in cases) {
            val name = c["name"].string
            val want = c["expected"]
            val state = EVState.from(c["input"])!!.chargePlanState(iso(c["now"].string!!))
            if (want["hasEv"].bool != true) {
                assertEquals(name, ChargePlanState.NoPlan(null), state)
                continue
            }
            val p = (state as ChargePlanState.Plan).plan
            assertEquals(name, want["energyKwh"].number, p.energyKwh)
            assertEquals(name, want["socAtDeparture"].number, p.socAtDeparture)
            assertEquals(name, parseIsoInstant(want["targetReachedAt"].string), p.targetReachedAt)
            val windows = want["windows"].array!!.map {
                ChargePlan.Window(iso(it["start"].string!!), iso(it["end"].string!!), it["maxW"].number, it["kwh"].number)
            }
            assertEquals(name, windows, p.windows)
            val steps = want["steps"].array!!.map {
                ChargePlan.Step(millis(it["start"]), millis(it["end"]), it["powerW"].number!!)
            }
            assertEquals(name, steps, p.steps)
            assertFalse(name, p.droppedBeforeArrival)
        }
    }

    /** Der erste Testfall, aber das Auto ist unterwegs und kommt erst um `arrival`. */
    private fun planWithArrival(arrival: String, now: String, vararg vehicle: Pair<String, Any?>): ChargePlan {
        val input = cases("eauto-ladeplan.json")[0]["input"] as JsonObject
        val away = jsonOf(
            "connected" to false, "plugged" to false, "registered" to true, "registrationMode" to "always", *vehicle,
        )
        val departure = jsonOf(
            "enabled" to true,
            "resolved" to jsonOf(
                "enabled" to true, "arrivalAt" to arrival,
                "departureAt" to "2026-11-30T06:00:00.000Z", "targetSocPct" to 60,
            ),
        )
        val ev = EVState.from(JsonObject(input + ("vehicle" to away) + ("departure" to departure)))!!
        return (ev.chargePlanState(iso(now)) as ChargePlanState.Plan).plan
    }

    @Test
    fun noChargingBeforeArrival() {
        // Zwei Ladefenster sind geplant, eines davon vor der Ankunft.
        val arrival = iso("2026-11-29T20:15:00Z")
        val p = planWithArrival("2026-11-29T20:15:00.000Z", now = "2026-11-29T19:01:00Z")
        assertEquals(listOf(iso("2026-11-29T20:45:00Z")), p.windows.map { it.start })
        assertTrue(p.slots.all { it.start >= arrival })
        assertTrue(p.steps.isNotEmpty() && p.steps.all { it.start >= arrival })
        assertTrue(p.droppedBeforeArrival)
        assertNull("die Summe der Box enthält Ladung, die nicht stattfinden kann", p.energyKwh)
        assertNull(p.socAtDeparture)
        assertNull(p.targetReachedAt)
    }

    @Test
    fun sumsStayWhenNoChargingIsLost() {
        // Vor 19:30 ist nichts geplant: Die Abschnitte entfallen trotzdem, die Summen gelten.
        val arrival = iso("2026-11-29T19:30:00Z")
        val p = planWithArrival("2026-11-29T19:30:00.000Z", now = "2026-11-29T19:01:00Z")
        assertEquals(arrival, p.slots.first().start)
        assertEquals(2, p.windows.size)
        assertFalse(p.droppedBeforeArrival)
        assertClose(9.1, p.energyKwh)
        // Ist die Ankunft vorbei oder das Auto da, gilt der ganze Plan.
        val arrived = planWithArrival("2026-11-29T20:15:00.000Z", now = "2026-11-29T20:15:00Z")
        val plugged = planWithArrival("2026-11-29T20:15:00.000Z", "2026-11-29T19:01:00Z", "plugged" to true)
        val connected = planWithArrival("2026-11-29T20:15:00.000Z", "2026-11-29T19:01:00Z", "connected" to true)
        for (whole in listOf(arrived, plugged, connected)) {
            assertEquals(9, whole.slots.size)
            assertClose(9.1, whole.energyKwh)
        }
    }

    @Test
    fun chargePlanStatesFollowTheWeb() {
        fun state(text: String) = EVState.from(parsed(text))!!.chargePlanState(iso("2026-11-29T19:00:00Z"))
        assertEquals(ChargePlanState.NotPlanned, state("""{"optimizeEv":false}"""))
        assertEquals(
            ChargePlanState.Blocked("Vorplanung braucht EOS mit Ladestart"),
            state("""{"optimizeEv":true,"vehicle":{"registered":false,"preplanBlocked":"Vorplanung braucht EOS mit Ladestart"}}"""),
        )
        assertEquals(
            ChargePlanState.WaitingForPlug,
            state("""{"optimizeEv":true,"onlyWhenPlugged":true,"vehicle":{"registered":false,"plugged":false,"preplanBlocked":""}}"""),
        )
        assertEquals(
            ChargePlanState.NotRegistered("kein Ladestand"),
            state("""{"optimizeEv":true,"onlyWhenPlugged":true,"vehicle":{"registered":false,"plugged":true,"registrationReason":"kein Ladestand"}}"""),
        )
        assertEquals(
            ChargePlanState.NoPlan("EOS antwortet nicht"),
            state("""{"optimizeEv":true,"plan":null,"planError":"EOS antwortet nicht"}"""),
        )
    }

    // ── Arbeitspreis ────────────────────────────────────────────────────────

    private fun report(body: JsonElement?, view: HistoryPeriod = HistoryPeriod.MONTH): TariffReport? =
        HistorySummary.from(body, view, "2026-11-29", BERLIN)!!.tariff

    /** Zahl vor der Einheit; „mehr bezahlt“ und „teurer“ bedeuten ein negatives Vorzeichen. */
    private fun amount(v: JsonElement?): Double? {
        val text = v.string.orEmpty()
        val value = text.substringBefore(' ').toDoubleOrNull() ?: return null
        return if (text.endsWith("mehr bezahlt") || text.endsWith("teurer")) -value else value
    }

    @Test
    fun tariffReportMatchesTheWeb() {
        val cases = cases("arbeitspreis.json")
        assertEquals(5, cases.size)
        for (c in cases) {
            val name = c["name"].string
            val want = c["expected"]
            val t = report(c["input"])!!
            assertEquals(name, amount(want["historyTariffAvg"]), t.averageCt)
            assertEquals(name, amount(want["historyTariffImportCost"]), t.importCostEur)
            assertEquals(name, amount(want["historyTariffDynAvg"]), t.dynamicAverageCt)
            assertEquals(name, amount(want["historyTariffDynTimeAvg"]), t.slotAverageCt)
            assertEquals(name, amount(want["historyTariffShift"]), t.shiftCt)
            // Ohne Netzbezug schreibt das Web „0 EUR“. Nach ANSICHTEN.md gibt es ohne Vergleich keine Ersparnis.
            val compared = t.compareState == CompareState.COMPARED
            fun wanted(key: String) = if (compared) amount(want[key]) else null
            assertEquals(name, wanted("historyTariffSavings"), t.comparison?.savingsEur)
            assertEquals(name, wanted("historyTariffFixedCost"), t.comparison?.fixedEur)
            assertEquals(name, wanted("historyTariffActualCost"), t.comparison?.actualEur)
        }
    }

    @Test
    fun tariffStatesEstimatesAndPremium() {
        val inputs = cases("arbeitspreis.json").map { it["input"] }
        val reports = inputs.map { report(it)!! }
        assertEquals(
            listOf(
                CompareState.COMPARED, CompareState.COMPARED, CompareState.NO_REFERENCE,
                CompareState.FIXED_ONLY, CompareState.NO_IMPORT,
            ),
            reports.map { it.compareState },
        )
        assertEquals("Ersparnis nur mit Vergleich", listOf(0.2, -0.4, null, null, null), reports.map { it.comparison?.savingsEur })
        assertClose(-5.0, reports[1].shiftCt, message = "teurer als der Durchschnitt")
        assertClose(25.0, reports[0].estimatedSharePct)
        assertClose(12.34, reports[0].marketPremiumEur, message = "steht für sich")
        assertNull("wie im Web nur Woche, Monat und Jahr", report(inputs[0], HistoryPeriod.DAY))
    }

    @Test
    fun tariffReadsFeesWindowsAndOlderAnswers() {
        fun report(kpis: String) = report(parsed("""{"kpis":$kpis}"""))
        fun fee(block: String) = report("""{"tariff":{"baseFee":$block}}""")!!.baseFeeEur
        assertClose(7.5, fee("""{"eur":7.5,"days":30,"missingDays":0}"""))
        assertNull("für einen Tag fehlt sie", fee("""{"eur":7.5,"days":30,"missingDays":1}"""))
        assertNull("unbekannt ist nicht vollständig", fee("""{"eur":7.5,"days":30}"""))
        assertNull(fee("""{"eur":0,"days":0,"missingDays":0}"""))
        fun saved(slots: Int) = report("""{"tariff":{"p14a":{"slots":$slots,"savedDynamicEur":1.2}}}""")!!.p14aSavedEur
        assertClose(1.2, saved(4))
        assertNull("ohne Fenster", saved(0))

        val older = report(
            """{"userImportPriceWeightedCtKwh":28,"variableTariffSlotCount":9,"variablePriceSlotCount":9,
               "variableImportCtKwh":27.5,"variablePriceAvgCtKwh":26,"fixedCompareSavingsEur":-3,"fixedCompareCtKwh":25,
               "fixedCompareFixedEur":30,"fixedCompareActualEur":33,"fixedCompareImportKwh":120}""",
        )!!
        assertEquals(TariffReport.Comparison(-3.0, 25.0, 30.0, 33.0, 120.0), older.comparison)
        assertClose(-1.5, older.shiftCt)
        assertEquals(
            CompareState.NO_PRICES,
            report("""{"userImportPriceWeightedCtKwh":null,"variableTariffSlotCount":9,"variablePriceSlotCount":0}""")!!.compareState,
        )
        assertNull("sehr alte Version ohne diese Felder", report("""{"pvKwh":1}"""))
    }

    // ── Doppelachse ─────────────────────────────────────────────────────────

    @Test
    fun bothAxesShareZeroAndGridLines() {
        val a = DualAxis.fit(ct = -3.0..34.0, kw = -8.0..11.0)!!
        assertTrue(a.maxCt >= 34 && a.kwStep * a.stepsUp >= 11 && a.kwStep * a.stepsDown >= 8)
        assertTrue(a.minCt <= -3)
        // 0 kW liegt auf 0 ct, und jede Leistung auf der Höhe ihrer Rasterlinie.
        assertClose(0.0, a.plot(0.0))
        assertClose(a.ctStep * 2, a.plot(a.kwStep * 2))
        assertEquals(a.ctTicks.size, a.kwTicks.size)
        for ((ct, kw) in a.ctTicks.zip(a.kwTicks)) assertClose(ct, a.plot(kw))
        assertTrue(a.ctTicks.size <= 8)
    }

    /** Werte der Swift-Fassung (ViewModels.swift, 9e4d50da), mit ihr ausgerechnet. */
    @Test
    fun axisChoosesTheSameStepsAsOnTheIPhone() {
        val cases = listOf(
            Triple(-3.0..34.0, -8.0..11.0, DualAxis(10.0, 5.0, 4, 2)),
            Triple(5.0..28.0, null, DualAxis(5.0, 1.0, 6, 0)),
            Triple(-12.0..-2.0, null, DualAxis(2.0, 1.0, 1, 6)),
            Triple(0.0..0.0, 0.0..0.0, DualAxis(0.01, 0.01, 1, 0)),
            Triple(null, -4.0..6.0, DualAxis(1.0, 2.0, 3, 2)),
            Triple(-13.0..45.0, -12.0..0.4, DualAxis(25.0, 2.5, 2, 5)),
            Triple(8.2..31.7, -0.3..0.2, DualAxis(10.0, 0.1, 4, 3)),
            Triple(1.0..2.0, -20.0..25.0, DualAxis(0.5, 10.0, 4, 2)),
            Triple(-0.4..99.9, -9.0..9.0, DualAxis(50.0, 5.0, 2, 2)),
        )
        for ((ct, kw, expected) in cases) assertEquals("$ct und $kw", expected, DualAxis.fit(ct, kw))
    }

    @Test
    fun axisWithoutEnergyNegativeOrEmptyValues() {
        assertEquals(0, DualAxis.fit(ct = 5.0..28.0, kw = null)!!.stepsDown)
        val negative = DualAxis.fit(ct = -12.0..-2.0, kw = null)!!
        assertTrue(negative.minCt <= -12)
        assertTrue(negative.stepsUp >= 1)
        assertNotNull(DualAxis.fit(ct = 0.0..0.0, kw = 0.0..0.0))
        assertNull(DualAxis.fit(ct = null, kw = null))
        assertNull(DualAxis.fit(ct = Double.NaN..1.0, kw = null))
        val energyOnly = DualAxis.fit(ct = null, kw = -4.0..6.0)!!
        assertClose(energyOnly.ctStep, energyOnly.plot(energyOnly.kwStep))
    }

    // ── Bezugspreis-Prognose ────────────────────────────────────────────────

    private fun outlook(c: JsonElement) = ImportOutlook.from(LinkResponse(c["http"].long!!.toInt(), c["input"]!!))

    @Test
    fun importOutlookMatchesServerAndWeb() {
        val cases = cases("bezugspreis-prognose.json")
        assertEquals(5, cases.size)
        for (c in cases) {
            val name = c["name"].string
            val want = c["expected"]
            val o = outlook(c)
            if (!want.present) {
                assertNull(name, o)
                continue
            }
            assertEquals(name, want["status"].string, o!!.status.id)
            assertEquals(name, parseIsoInstant(want["issuedAt"].string), o.issuedAt)
            assertEquals(name, parseIsoInstant(want["realUntil"].string), o.realUntil)
            val slots = want["slots"].array!!
            assertEquals(name, slots.map { millis(it["ts"]) }, o.slots.map { it.start })
            assertEquals(name, slots.map { it["p50"].number }, o.slots.map { it.ct })
            assertEquals(name, slots.map { it["bandLow"].number }, o.slots.map { it.band?.low })
            assertEquals(name, slots.map { it["bandHigh"].number }, o.slots.map { it.band?.high })
        }
        assertEquals("ohne Preis gibt es nichts zu zeigen", listOf(true, true, false, false, null), cases.map { outlook(it)?.hasPrices })
    }

    private val t0 = 1_796_000_400_000L // volle Viertelstunde

    private fun slot(i: Int, p50: Any?, p10: Any? = null, p90: Any? = null) =
        jsonOf("ts" to t0 + i * 900_000L, "p50" to p50, "p10" to p10, "p90" to p90)

    private fun outlookOf(status: String, vararg slots: JsonObject) =
        ImportOutlook.from(LinkResponse(200, jsonOf("ok" to true, "status" to status, "importSlots" to slots.toList())))!!

    @Test
    fun fixedPricesWinAndMissingPricesStayGaps() {
        val o = outlookOf("cached", slot(0, 30), slot(1, 31), slot(2, null), slot(3, 33))
        assertEquals(ImportOutlook.Status.CACHED, o.status)
        fun prices(vararg fixed: PricePoint) = o.runs(fixed.toList()).map { run -> run.map { it.ct } }
        // Für die erste Viertelstunde gibt es schon einen festen Preis.
        val start = Instant.ofEpochMilli(t0)
        val fixed = PricePoint(start, start.plusSeconds(900), ctKwh = 8.0, importCtKwh = 29.0)
        assertEquals("die Lücke wird nicht überbrückt", listOf(listOf(31.0), listOf(33.0)), prices(fixed))
        // Ein fester Börsenpreis allein ist kein Bezugspreis, eine feste Stunde gilt für alle vier.
        assertEquals(listOf(listOf(30.0, 31.0), listOf(33.0)), prices(fixed.copy(importCtKwh = null)))
        assertTrue(prices(fixed.copy(end = start.plusSeconds(3600))).isEmpty())
    }

    @Test
    fun bandNeedsAllThreeValuesAndADistance() {
        val o = outlookOf(
            "live", slot(0, -2, -5, 1), slot(1, 30, 30, 30.0049), slot(2, 30, 30, 30.01),
            slot(3, 30, null, 31), slot(4, 30, 29, null), slot(5, null, 29, 31),
        )
        assertEquals(
            listOf(CtRange(-5.0, 1.0), null, CtRange(30.0, 30.01), null, null, null),
            o.slots.map { it.band },
        )
    }

    @Test
    fun otherAnswersAreNoForecast() {
        fun status(code: Int, vararg body: Pair<String, Any?>) =
            ImportOutlook.from(LinkResponse(code, jsonOf(*body)))?.status
        assertNull("ältere DVhub-Version", status(403, "error" to "forbidden"))
        assertNull(status(500))
        assertNull(status(200, "ok" to false))
        assertNull("ohne Verbindung", ImportOutlook.from(null))
        assertNull(ImportOutlook.from(LinkResponse(200, json("kaputt"))))
        assertEquals(ImportOutlook.Status.OFF, status(200, "ok" to true, "status" to "off"))
        assertEquals("unbekannt gilt nicht als verfügbar", ImportOutlook.Status.UNAVAILABLE, status(200, "ok" to true, "status" to "neu"))
        // Auch wenn Preise dabei sind, wird bei „off“ und „unavailable“ nichts gezeigt.
        for (off in listOf("off", "unavailable", "neu")) {
            assertFalse(off, outlookOf(off, slot(0, 30)).hasPrices)
            assertTrue(off, outlookOf(off, slot(0, 30)).runs(emptyList()).isEmpty())
        }
    }
}
