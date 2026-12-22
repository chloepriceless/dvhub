// OverviewTest.kt: Statussatz, nächste Schritte, günstiges Fenster und E-Auto-Zeile. Wie OverviewTests.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.plant.PlantSentence.Level
import capital.bikinibottom.dvhub.plant.demo.DemoPlant
import capital.bikinibottom.dvhub.plant.demo.DemoState
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class OverviewTest {
    private fun at(h: Int, m: Int = 0, day: Int = 22) = local(2026, 12, day, h, m)
    private val now = at(10, 5)
    private fun clock(t: Instant) = PlantSentence.clock(t, BERLIN)
    private fun kw(w: Int) = PlantSentence.kwText(w.toDouble())

    private fun status(
        pv: Int? = 0, load: Int? = 500, battery: Int? = 0, imp: Int? = 0, exp: Int? = 0,
        stop: Boolean = false, frozen: Boolean = false, alarms: Int = 0, controls: LiveStatus.Controls? = null,
    ) = LiveStatus(
        pvTotalW = pv?.toDouble(), loadW = load?.toDouble(), batteryPowerW = battery?.toDouble(),
        gridImportW = imp?.toDouble(), gridExportW = exp?.toDouble(),
        emergencyStop = stop, telemetryFrozen = frozen, alarmsActive = alarms, controls = controls,
    )

    private fun controls(dv: Boolean, p14a: Boolean, negative: Boolean) = LiveStatus.Controls(
        dv = LiveStatus.Dv(dv, if (dv) 0.0 else null),
        p14a = LiveStatus.P14a(p14a, 4200.0),
        negativePrice = LiveStatus.NegativePrice(true, negative),
    )

    private fun make(
        s: LiveStatus?, online: Boolean = true, connecting: Boolean = false, source: String? = null,
        schedule: JsonObject = jsonOf("rules" to emptyList<Any>()), plan: EosPlan? = null,
    ): PlantSentence {
        val active = if (source == null || "active" in schedule) emptyMap()
        else mapOf("active" to jsonOf("gridSetpointW" to jsonOf("value" to -50, "source" to source)))
        return PlantSentence.make(
            PlantSentence.Input(s, at(9, 58), online, connecting, null, JsonObject(schedule + active), plan), now, BERLIN,
        )
    }

    private fun plan(vararg rows: Triple<Int, Int, String?>, label: String? = null): EosPlan {
        val list = rows.map { (h, m, action) ->
            jsonOf("ts_utc" to at(h, m).toString(), "zeitplanAction" to action, "zeitplanLabel" to label, "socPct" to 50)
        }
        val body = jsonOf("available" to true, "output" to jsonOf("slotMinutes" to 15, "rows" to list))
        return (EosPlanAnswer.from(LinkResponse(200, body)) as EosPlanAnswer.Plan).plan
    }

    private fun rule(id: String, start: String, end: String, w: Int, vararg more: Pair<String, Any?>) =
        jsonOf("id" to id, "enabled" to true, "target" to "gridSetpointW", "start" to start, "end" to end, "value" to w, *more)

    private fun rules(vararg r: JsonElement) = jsonOf("rules" to r.toList())
    private val eosRule = rule("opt-1", "11:00", "12:00", 5000, "source" to "forecast_optimizer", "optimizer" to "eos")
    private val eosRules = rules(eosRule)

    // ── Vorrang ─────────────────────────────────────────────────────────────

    @Test
    fun priority() {
        val all = controls(dv = true, p14a = true, negative = true)
        assertEquals(Level.EMERGENCY_STOP, make(status(stop = true, frozen = true, alarms = 2, controls = all)).level)
        assertEquals("DVhub gibt der Anlage nichts vor", make(status(stop = true)).reason)
        assertEquals(Level.FROZEN, make(status(frozen = true, alarms = 2, controls = all)).level)
        assertEquals(Level.NO_CONNECTION, make(status(frozen = true, alarms = 2, controls = all), online = false).level)
        assertEquals(Level.ALARM, make(status(alarms = 2, controls = all)).level)
        assertTrue("Direktvermarkter" in make(status(controls = all)).headline)
        assertTrue("§14a" in make(status(controls = controls(false, true, true))).headline)
        assertTrue("Negativer Preis" in make(status(controls = controls(false, false, true))).headline)
        assertEquals(Level.NORMAL, make(status()).level)
    }

    @Test
    fun emergencyStopSurvivesLostConnectionAndNamesOpenDevices() {
        val stopped = make(status(stop = true), online = false)
        assertEquals(Level.EMERGENCY_STOP, stopped.level)
        assertEquals("keine Verbindung, Stand 09:58", stopped.reason)
        val s = LiveStatus.from(
            jsonOf(
                "emergencyStop" to true,
                "emergencyStopRelease" to jsonOf("open" to true, "devices" to listOf(jsonOf("kind" to "Akku", "state" to "failed"))),
            ),
        )
        assertEquals("Akku nicht zurückgesetzt, bitte am Gerät abschalten", make(s).reason)
        assertTrue("ohne Verbindung ist der Stand alt", make(s, online = false).reason!!.startsWith("keine Verbindung"))
    }

    @Test
    fun withoutConnectionNothingIsClaimedAboutNow() {
        val s = make(status(battery = 3000), online = false, source = "eos_plan", schedule = eosRules)
        assertEquals("Keine Verbindung zur Anlage", s.headline)
        assertNull(s.next)
        assertFalse("Akku" in s.spoken)
        assertEquals("Verbinde …", make(null, connecting = true).headline)
        assertEquals(Level.NO_CONNECTION, make(null, online = false).level)
    }

    // ── Was gemessen ist ────────────────────────────────────────────────────

    @Test
    fun activityFromMeasuredValues() {
        fun a(s: LiveStatus) = PlantSentence.activity(s)
        assertEquals("Akku lädt mit Solarstrom", a(status(pv = 5000, load = 500, battery = 4400)))
        assertEquals("Akku lädt aus dem Netz", a(status(pv = 0, load = 500, battery = 4000, imp = 4500)))
        assertEquals("gemischt: keine Quelle behaupten", "Akku lädt", a(status(pv = 2500, load = 500, battery = 4000, imp = 2000)))
        assertEquals("ohne Solarwert keine Quelle", "Akku lädt", a(status(pv = null, load = 500, battery = 4000, imp = 4500)))
        assertEquals("Akku versorgt das Haus", a(status(load = 800, battery = -800)))
        assertEquals("Akku speist ins Netz ein", a(status(load = 800, battery = -5000, exp = 4200)))
        assertEquals("Akku versorgt das Haus", a(status(load = 5000, battery = -1000, imp = 4000)))
        assertEquals("Akku hält, Haus am Netz", a(status(load = 800, battery = 0, imp = 800)))
        assertEquals("Akku hält, Überschuss ins Netz", a(status(pv = 5000, load = 800, battery = 5, exp = 4200)))
        assertEquals("Akku hält", a(status(battery = 0, imp = null, exp = null)))
        assertEquals("Strom kommt aus dem Netz", a(status(battery = null, imp = 700)))
        assertNull(a(status(battery = null, imp = null, exp = null)))
        assertEquals("Keine Leistungswerte", make(status(battery = null, imp = null, exp = null)).headline)
    }

    @Test
    fun reasonComesFromTheSourceAndIsNeverInvented() {
        fun reason(source: String?, schedule: JsonObject = rules()) = make(status(), source = source, schedule = schedule).reason
        assertEquals("EOS-Plan", reason("eos_optimization"))
        assertEquals("Grundeinstellung", reason("default"))
        assertEquals("von Hand gesetzt", reason("manual_override"))
        assertEquals("die Regel sagt, wer geplant hat", "EOS-Plan", reason("rule:opt-1", eosRules))
        assertEquals("ohne Regel ist der Planer unbekannt", "Optimierer", reason("rule:opt-9"))
        assertEquals("Börsenautomatik", reason("rule:sma-3"))
        assertEquals("Zeitplan", reason("rule:abend"))
        assertNull(reason("peak_shaving_restore"))
        assertNull(reason(null))
    }

    // ── Nächste Schritte ────────────────────────────────────────────────────

    @Test
    fun nextStepFromEosPlan() {
        val p = plan(Triple(10, 0, "hold"), Triple(10, 15, "hold"), Triple(10, 30, "unknown"), Triple(13, 45, "grid_charge"))
        assertEquals("ab 13:45 Akku aus dem Netz laden", make(status(), schedule = eosRules, plan = p).next)
        assertNull("steuert EOS nicht, ist sein Plan nur eine Vorschau", make(status(), plan = p).next)
        val old = plan(Triple(12, 0, null), label = "Netzbezug")
        assertEquals("ohne zeitplanAction gilt das Etikett", "ab 12:00 Netzbezug", make(status(), schedule = eosRules, plan = old).next)
        val same = plan(Triple(10, 0, "hold"), Triple(10, 15, "hold"))
        assertEquals("dann die nächste Regel", "ab 11:00 mit ${kw(5000)} aus dem Netz", make(status(), schedule = eosRules, plan = same).next)
    }

    private fun steps(schedule: JsonObject?, plan: EosPlan? = null, now: Instant = this.now) =
        PlanSteps.list(schedule, plan, now, BERLIN)
            .map { "${clock(it.start)}–${clock(it.end)} ${it.text} (${it.origin?.title ?: "–"})" }

    @Test
    fun stepsMergeEqualPlanRowsAndStartWithTheCurrentOne() {
        val p = plan(
            Triple(9, 45, "charge"), Triple(10, 0, "hold"), Triple(10, 15, "hold"), Triple(10, 30, "grid_charge"),
            Triple(10, 45, "grid_charge"), Triple(11, 0, "unknown"), Triple(11, 15, "grid_charge"),
        )
        assertEquals(
            listOf(
                "10:00–10:30 Eigenverbrauch (EOS-Plan)", "10:30–11:00 Akku aus dem Netz laden (EOS-Plan)",
                "11:15–11:30 Akku aus dem Netz laden (EOS-Plan)",
            ),
            steps(eosRules, p),
        )
        val list = PlanSteps.list(eosRules, p, now, BERLIN)
        assertEquals(listOf(true, false, false), list.map { it.isNow(now) })
        assertClose(50.0, list.last().socPct)
        assertNull("ohne Preis im Plan kein Mittel", list.last().averageCt)
        assertEquals("genau der erste kommende Schritt", "ab 10:30 Akku aus dem Netz laden", make(status(), schedule = eosRules, plan = p).next)
        assertEquals(emptyList<String>(), steps(rules(), p))
        assertEquals(emptyList<String>(), steps(null, p))
    }

    @Test
    fun stepsFromRulesRepeatDailyAndMergeSlots() {
        fun slot(m: Int) = rule(
            "sma-$m", "18:${twoDigits(m)}", if (m == 45) "19:00" else "18:${m + 15}", -4000,
            "source" to "small_market_automation", "slotTs" to at(18, m).toEpochMilli(),
        )
        val schedule = rules(
            slot(0), slot(15), slot(30), slot(45), rule("a", "10:00", "10:30", 3000), rule("n", "23:00", "01:00", 0),
        )
        assertEquals(
            listOf(
                "10:00–10:30 mit ${kw(3000)} aus dem Netz (Zeitplan)", "18:00–19:00 mit ${kw(4000)} einspeisen (Börsenautomatik)",
                "23:00–01:00 Eigenverbrauch (Zeitplan)", "10:00–10:30 mit ${kw(3000)} aus dem Netz (Zeitplan)",
            ),
            steps(schedule),
        )
        assertEquals("die Regel von gestern Abend läuft noch", "23:00–01:00 Eigenverbrauch (Zeitplan)", steps(schedule, now = at(0, 30)).first())
    }

    /** Wie die Box: Je Zeitpunkt gilt eine Regel, von Hand vor Automatik, sonst die erste der Liste. */
    @Test
    fun overlappingRulesFollowTheOrderOfTheBox() {
        assertEquals(
            listOf("18:00–18:30 mit ${kw(4000)} einspeisen (Börsenautomatik)", "18:30–20:00 mit ${kw(2000)} aus dem Netz (Zeitplan)"),
            steps(rules(rule("sma-1", "18:00", "19:00", -4000), rule("hand", "18:30", "20:00", 2000))),
        )
        assertEquals(
            listOf("18:00–20:00 mit ${kw(3000)} einspeisen (Zeitplan)"),
            steps(rules(rule("a", "18:00", "20:00", -3000), rule("b", "18:30", "19:00", 2000))),
        )
        assertEquals("Ende = Beginn: gilt in der Box nie", emptyList<String>(), steps(rules(rule("leer", "18:00", "18:00", -3000))))
        val p = plan(Triple(10, 0, "hold"), Triple(10, 15, "hold"), Triple(10, 30, "grid_charge"), Triple(10, 45, "grid_charge"))
        assertEquals(
            listOf(
                "10:00–10:15 Eigenverbrauch (EOS-Plan)", "10:15–10:45 mit ${kw(2000)} aus dem Netz (Zeitplan)",
                "10:45–11:00 Akku aus dem Netz laden (EOS-Plan)",
            ),
            steps(rules(eosRule, rule("hand", "10:15", "10:45", 2000)), p).take(3),
        )
    }

    /** Statussatz und laufender Schritt der Liste nennen denselben Grund. */
    @Test
    fun sentenceAndCurrentStepNameTheSameReason() {
        val holding = plan(Triple(10, 0, "hold"), Triple(10, 15, "grid_charge"))
        val charging = plan(Triple(10, 0, "grid_charge"), Triple(10, 15, "hold"))
        fun both(source: String, p: EosPlan, value: Int = -50, at: Instant? = null): List<String?> {
            val active = jsonOf("gridSetpointW" to jsonOf("value" to value, "source" to source, "at" to at?.toEpochMilli()))
            val schedule = JsonObject(eosRules + ("active" to active))
            val step = PlanSteps.list(schedule, p, now, BERLIN).first()
            return listOf(make(status(), schedule = schedule, plan = p).reason, step.origin?.title, step.text)
        }
        val plain = listOf("Grundeinstellung", "Grundeinstellung", "Eigenverbrauch")
        val loading = listOf("EOS-Plan", "EOS-Plan", "Akku aus dem Netz laden")
        // „Eigenverbrauch“ braucht keine Regel: Die Box meldet die Grundeinstellung, vorgesehen hat es EOS.
        assertEquals(listOf("EOS-Plan", "EOS-Plan", "Eigenverbrauch"), both("default", holding))
        assertEquals("der Schritt wird nicht ausgeführt", plain, both("default", charging))
        assertEquals(
            listOf("von Hand gesetzt", "von Hand gesetzt", "mit ${kw(3000)} aus dem Netz"), both("manual_override", holding, 3000),
        )
        assertEquals(loading, both("rule:opt-1", charging, 5000))
        assertEquals("die Meldung stammt noch vom Schritt davor", loading, both("default", charging, at = at(9, 59)))
        assertEquals(plain, both("default", charging, at = at(10, 4)))
        assertEquals("unbekannte Quelle: kein Grund", listOf(null, null, "mit ${kw(4000)} aus dem Netz"), both("peak_shaving_restore", holding, 4000))
    }

    @Test
    fun stepsAcrossMidnightNameBothDays() {
        fun step(a: Instant, b: Instant) = PlanStep(a, b, "x", SetpointOrigin.EOS).let { it.dayText(now, BERLIN) to it.spokenTime(now, BERLIN) }
        assertEquals("heute bis morgen" to "heute 19:00 bis morgen 11:30", step(at(19), at(11, 30, day = 23)))
        assertEquals("heute" to "heute 18:00 bis 19:00", step(at(18), at(19)))
        assertEquals("Mitternacht gehört zum alten Tag", "heute" to "heute 22:00 bis 00:00", step(at(22), at(0, day = 23)))
        assertEquals("jetzt" to "jetzt, bis 12:00", step(at(10), at(12)))
        assertEquals("jetzt bis morgen" to "jetzt, bis morgen 06:00", step(at(10), at(6, day = 23)))
        assertEquals("morgen" to "morgen 09:00 bis 12:00", step(at(9, day = 23), at(12, day = 23)))
        assertEquals("morgen bis Do" to "morgen 20:00 bis Donnerstag 06:00", step(at(20, day = 23), at(6, day = 24)))
    }

    @Test
    fun nextStepFromScheduleRules() {
        val schedule = rules(
            rule("a", "18:00", "20:00", -4000), rule("b", "11:00", "12:00", 5000, "enabled" to false),
            rule("c", "11:30", "12:00", 20, "target" to "minSocPct"), rule("d", "09:00", "09:30", 3000),
        )
        assertEquals("ausgeschaltete und andere Ziele zählen nicht", "ab 18:00 mit ${kw(4000)} einspeisen", make(status(), schedule = schedule).next)
        assertEquals("ab morgen 09:00 mit ${kw(3000)} aus dem Netz", make(status(), schedule = rules(rule("a", "09:00", "09:30", 3000))).next)
        assertNull("ohne Zeitplan kein nächster Schritt", make(status()).next)
        assertNull("im Not-Halt gilt kein Zeitplan", make(status(stop = true), schedule = schedule).next)
    }

    // ── Preis ───────────────────────────────────────────────────────────────

    private fun prices(vararg ct: Number, from: Instant, own: Boolean = true) = ct.mapIndexed { i, c ->
        val start = from.plusSeconds(i * 3600L)
        PricePoint(start, start.plusSeconds(3600), c.toDouble() / 2, if (own) c.toDouble() else null)
    }

    @Test
    fun cheapWindowUsesOwnTariffFirst() {
        val g = PriceGlance.make(prices(30, 28, 12, 10, 25, 33, from = at(10)), prices(1, 1, 1, from = at(10), own = false), now)!!
        assertTrue(g.isImport)
        assertClose(30.0, g.nowCt)
        assertEquals(PriceWindow(at(12), at(14), 11.0), g.cheap)
        assertFalse(g.isCheapNow(now))
        assertTrue(g.isCheapNow(at(12, 30)))
    }

    @Test
    fun fixedPriceHasNoCheapWindow() {
        val g = PriceGlance.make(prices(*Array(12) { 29.9 }, from = at(10)), emptyList(), now)!!
        assertNull(g.cheap)
        assertClose(29.9, g.nowCt)
    }

    @Test
    fun marketPriceOnlyWithoutOwnTariff() {
        val g = PriceGlance.make(emptyList(), prices(20, 10, 4, 4, 20, from = at(10), own = false), now)!!
        assertFalse(g.isImport)
        assertClose(10.0, g.nowCt)
        assertNull(PriceGlance.make(emptyList(), emptyList(), now))
        assertNull("nur vergangene Preise", PriceGlance.make(prices(1, 2, from = at(3)), emptyList(), now))
        val later = PriceGlance.make(emptyList(), prices(20, 4, 4, 20, from = at(14), own = false), now)!!
        assertNull("für jetzt gibt es keinen Preis", later.nowCt)
    }

    // ── E-Auto ──────────────────────────────────────────────────────────────

    @Test
    fun evGlance() {
        fun ev(charging: Boolean?, plugged: Boolean?) = EVState(
            vehicle = EVState.Vehicle(socPct = 61.0, connected = plugged, charging = charging, chargePowerW = 11000.0, plugged = plugged),
        )
        assertFalse(EVState().isPresent)
        assertTrue(ev(true, true).isPresent)
        assertEquals("lädt mit ${kw(11000)}", ev(true, true).glance)
        assertEquals("angesteckt", ev(false, true).glance)
        assertEquals("nicht angesteckt", ev(false, false).glance)
        assertNull(ev(false, null).glance)
    }

    // ── Demo ────────────────────────────────────────────────────────────────

    @Test
    fun demoSaysSomethingAllDayLong() {
        val plant = DemoPlant(DemoState(local(2026, 11, 24, 10)), BERLIN)
        val reasons = HashSet<String>()
        var next = 0
        for (i in 0 until 96) {
            val t = local(2026, 11, 24, 0, 20).plusSeconds(i * 1800L)
            val raw = plant.respond("GET", "/api/status", now = t).body
            val eos = EosPlanAnswer.from(plant.respond("GET", "/api/eos/plan", now = t)) as? EosPlanAnswer.Plan
            val s = PlantSentence.make(
                PlantSentence.Input(
                    LiveStatus.from(plant.compactStatus(t)), t, online = true, detail = StatusDetail.from(raw),
                    schedule = raw["schedule"], plan = eos?.plan,
                ),
                t, BERLIN,
            )
            assertEquals("$t: ${s.spoken}", Level.NORMAL, s.level)
            assertNotEquals("$t", "Keine Leistungswerte", s.headline)
            s.reason?.let(reasons::add)
            if (s.next != null) next++
        }
        assertTrue("$reasons", "EOS-Plan" in reasons)
        assertTrue("$next", next > 48)
    }
}
