// Bedienen aus der App: Zeitplan-Regeln, E-Auto, Tarif-Spanne und Tagesenergie.
// Wie ControlLogicTests.swift. Antwortformen wie in dvhub/routes-api.js.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.ControlOutcome
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.encoded
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.EVEdit.WeekChange
import capital.bikinibottom.dvhub.plant.EVEdit.WeekDraft
import capital.bikinibottom.dvhub.plant.EVEdit.WeekProblem
import capital.bikinibottom.dvhub.plant.FlowEdge.Node
import capital.bikinibottom.dvhub.plant.OverrideOutcome.Action
import capital.bikinibottom.dvhub.plant.ScheduleEdit.Change
import capital.bikinibottom.dvhub.plant.ScheduleEdit.Draft
import capital.bikinibottom.dvhub.plant.ScheduleEdit.Problem
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ControlTest {
    // ── Zeitplan ────────────────────────────────────────────────────────────

    private val schedule = parsed(
        """
        {"rules":[
          {"id":"opt-1763110800000-0","enabled":true,"target":"gridSetpointW","start":"11:00","end":"11:15","value":-3000,
           "source":"forecast_optimizer","slotTs":1763110800000,"closedLoopExport":true},
          {"id":"grid_1","enabled":true,"target":"gridSetpointW","start":"00:00","end":"05:00","value":2000,
           "stopSocPct":80,"activeDate":"2026-11-15","_wasActive":true},
          {"id":"sma-3","enabled":true,"target":"gridSetpointW","start":"18:00","end":"18:15","value":-4000,"source":"small_market_automation"},
          {"id":"charge_1","enabled":false,"target":"chargeCurrentA","start":"00:00","end":"05:00","value":70},
          {"id":"dc_1","enabled":true,"target":"feedExcessDcPv","start":"10:00","end":"16:00","value":1}]}
        """,
    )
    private val rules = ScheduleEdit.rules(schedule)

    private fun sent(schedule: JsonElement, change: Change, newId: String = "app-test"): List<JsonElement> =
        ScheduleEdit.payload(schedule, change) { newId }.body()["rules"].array!!

    private fun refused(schedule: JsonElement?, change: Change) = ScheduleEdit.payload(schedule, change).problem()

    @Test
    fun rulesAreClassifiedLikeOnTheBox() {
        assertEquals(5, rules.size)
        assertEquals(listOf(true, false, true, false, false), rules.map { it.isAutomation })
        // Von Hand angelegte Netz-Sollwerte und Ladeströme sind änderbar, alles andere nur umschaltbar.
        assertEquals(listOf(false, true, false, true, false), rules.map { it.isEditable })
        assertTrue(rules.all { it.canToggle })
        assertClose(80.0, rules[1].stopSocPct)
        assertFalse(rules[3].enabled)
        assertEquals(5, rules.map { it.id }.toSet().size)
    }

    @Test
    fun updateSendsAllManualRulesAndKeepsUnknownFields() {
        val draft = Draft("gridSetpointW", "1:30", "05:00", 2500.0)
        val sent = sent(schedule, Change.Update(rules[1], draft))
        // Plan-Regeln verwaltet die Box selbst: Sie gehen nicht mit.
        assertEquals(listOf("grid_1", "charge_1", "dc_1"), sent.map { it["id"].string })
        assertEquals("01:30", sent[0]["start"].string)
        assertClose(2500.0, sent[0]["value"].number)
        // Unbekannte Felder bleiben, die Laufzeit-Markierung und das entfernte Stopp-Ziel nicht.
        assertEquals("2026-11-15", sent[0]["activeDate"].string)
        assertNull(sent[0]["stopSocPct"])
        assertNull(sent[0]["_wasActive"])
        // Die anderen Regeln gehen unverändert zurück.
        assertEquals(rules[3].raw, sent[1])
        assertEquals(rules[4].raw, sent[2])
    }

    @Test
    fun addAndRemove() {
        val added = sent(schedule, Change.Add(Draft("chargeCurrentA", "22:00", "06:00", 40.0)))
        assertEquals(4, added.size)
        assertEquals(
            jsonOf(
                "id" to "app-test", "source" to "manual", "target" to "chargeCurrentA",
                "start" to "22:00", "end" to "06:00", "value" to 40, "enabled" to true,
            ),
            added[3],
        )
        // Die neue Regel zählt auf der Box als Regel von Hand.
        assertFalse(ScheduleEdit.isAutomation(added[3]))
        assertEquals(listOf("grid_1", "dc_1"), sent(schedule, Change.Remove(rules[3])).map { it["id"].string })
    }

    @Test
    fun nothingIsSentWhenTheRuleChangedMeanwhile() {
        // Inzwischen hat jemand in der Weboberfläche den Wert geändert.
        val newer = parsed("""{"rules":[{"id":"grid_1","enabled":true,"target":"gridSetpointW","start":"00:00","end":"05:00","value":9999}]}""")
        val draft = Draft("gridSetpointW", "00:00", "05:00", 1000.0)
        assertEquals(Problem.ChangedMeanwhile, refused(newer, Change.Update(rules[1], draft)))
        assertEquals(Problem.ChangedMeanwhile, refused(newer, Change.Remove(rules[1])))
        // Nur die Laufzeit-Markierung ist anders: Das ist dieselbe Regel.
        val same = parsed(
            """{"rules":[{"id":"grid_1","enabled":true,"target":"gridSetpointW","start":"00:00","end":"05:00","value":2000,
               "stopSocPct":80,"activeDate":"2026-11-15"}]}""",
        )
        assertTrue(sent(same, Change.Remove(rules[1])).isEmpty())
    }

    @Test
    fun wholeNumbersMatchByValueAndKeepTheirText() {
        // `2000` und `2000.0` sind derselbe Wert, auch verschachtelt.
        val same = parsed(
            """{"rules":[
               {"id":"grid_1","enabled":true,"target":"gridSetpointW","start":"00:00","end":"05:00","value":2000.0,
                "stopSocPct":80.0,"activeDate":"2026-11-15"},
               {"id":"x","target":"foo","value":1.0,"big":12345678901234567890,"nested":{"n":[1,2.50]}}]}""",
        )
        val left = sent(same, Change.Remove(rules[1]))
        assertEquals(
            """[{"id":"x","target":"foo","value":1.0,"big":12345678901234567890,"nested":{"n":[1,2.50]}}]""",
            json(left).encoded(),
        )
        // Geschriebene ganze Zahlen tragen kein „.0“.
        val body = ScheduleEdit.payload(same, Change.Add(Draft("gridSetpointW", "1:00", "2:00", -50.0, 20.0))).body()
        assertTrue(body.encoded().contains(""""value":-50,"""))
        assertTrue(body.encoded().contains(""""stopSocPct":20}"""))
        assertTrue(sameJson(parsed("""{"a":[1,{"b":1e2}]}"""), parsed("""{"a":[1.0,{"b":100}]}""")))
        assertFalse(sameJson(parsed("""{"a":1}"""), parsed("""{"a":"1"}""")))
        assertFalse(sameJson(parsed("""{"a":1}"""), parsed("""{"a":1,"b":null}""")))
    }

    @Test
    fun nothingIsSentWithoutTheRulesOfTheBox() {
        // Ein Speichern mit leerer Ausgangsliste würde alle Regeln von Hand löschen.
        val add = Change.Add(Draft("gridSetpointW", "10:00", "11:00", 0.0))
        for (broken in listOf(null, jsonOf(), jsonOf("rules" to null), jsonOf("rules" to "x"))) {
            assertEquals(Problem.ChangedMeanwhile, refused(broken, add))
        }
        assertEquals("eine leere Liste ist gültig", 1, sent(jsonOf("rules" to emptyList<Any>()), add).size)
    }

    @Test
    fun automationAndForeignTargetsAreNeverRewritten() {
        val draft = Draft("gridSetpointW", "11:00", "11:15", 0.0)
        assertEquals(Problem.NotEditable, refused(schedule, Change.Update(rules[0], draft)))
        assertEquals(Problem.NotEditable, refused(schedule, Change.Remove(rules[2])))
        assertEquals(Problem.NotEditable, refused(schedule, Change.Remove(rules[4])))
    }

    @Test
    fun validation() {
        fun problem(
            target: String = "gridSetpointW", start: String = "10:00", end: String = "11:00",
            value: Double = 0.0, stop: Double? = null,
        ) = ScheduleEdit.validate(Draft(target, start, end, value, stop))

        val gridRange = Problem.ValueOutOfRange(100_000.0)
        assertNull(problem())
        assertNull(problem(start = "22:00", end = "06:00", value = -100_000.0, stop = 20.0))
        assertEquals(Problem.BadTarget, problem("minSocPct"))
        assertEquals(Problem.BadTime, problem(start = "24:00"))
        assertEquals(Problem.SameTime, problem(end = "10:0"))
        assertEquals(gridRange, problem(value = 100_001.0))
        assertEquals(gridRange, problem(value = Double.NaN))
        assertEquals(Problem.ValueOutOfRange(1000.0), problem("chargeCurrentA", value = -1.0))
        assertEquals(Problem.BadStopSoc, problem("chargeCurrentA", value = 10.0, stop = 50.0))
        assertEquals(Problem.BadStopSoc, problem(stop = 101.0))
        assertEquals("Der Wert liegt außerhalb des erlaubten Bereichs (höchstens 100000).", gridRange.message)
        assertEquals("07:05", ScheduleEdit.normalizeTime(" 7:5 "))
        for (bad in listOf("", "7", "7:60", "-1:00", "07:05:00", "a:b", "007:05", "7:", "٠٧:٠٥")) {
            assertNull(bad, ScheduleEdit.normalizeTime(bad))
        }
    }

    /**
     * Die Box schaltet eine Regel ab, sobald der Akku unter den Stopp-Stand fällt. Gespeichert
     * wird, was der Schalter zeigt. Er muss also sichtbar sein, wo einer gesetzt ist.
     */
    @Test
    fun stopLevelIsNeverHidden() {
        assertTrue(ScheduleEdit.offersStop(-3000.0, hasStop = false))
        assertTrue(ScheduleEdit.offersStop(0.0, hasStop = false))
        assertFalse("neue Laderegel", ScheduleEdit.offersStop(2000.0, hasStop = false))
        assertTrue("umgestellte Einspeise-Regel", ScheduleEdit.offersStop(2000.0, hasStop = true))
        assertTrue(ScheduleEdit.stopNeedsWarning(2000.0, hasStop = true))
        assertFalse(ScheduleEdit.stopNeedsWarning(2000.0, hasStop = false))
        assertFalse(ScheduleEdit.stopNeedsWarning(-3000.0, hasStop = true))
        assertFalse(ScheduleEdit.stopNeedsWarning(0.0, hasStop = true))
    }

    private fun response(status: Int, vararg body: Pair<String, Any?>) = LinkResponse(status, jsonOf(*body))

    @Test
    fun writeOutcome() {
        fun outcome(status: Int, vararg body: Pair<String, Any?>) =
            WriteOutcome.from(response(status, *body), canControl = true)
        val late = "departure.once must be more than 30 min in the future"
        assertEquals(WriteOutcome.Done, outcome(200, "ok" to true))
        assertEquals(WriteOutcome.Failed(200, "x"), outcome(200, "ok" to false, "error" to "x"))
        assertEquals(WriteOutcome.Invalid(late), outcome(400, "ok" to false, "error" to late))
        assertEquals(WriteOutcome.ProRequired, outcome(403, "ok" to false, "error" to "pro_required"))
        assertEquals(WriteOutcome.NotAllowed, outcome(403, "error" to "control_not_allowed"))
        assertEquals(WriteOutcome.Busy, outcome(429, "error" to "too_many_requests"))
        assertEquals(WriteOutcome.Failed(500, "save failed"), outcome(500, "ok" to false, "error" to "save failed"))
        assertTrue(WriteOutcome.Done.ok)
        assertFalse(WriteOutcome.ProRequired.ok)
    }

    /**
     * permissions.js: `control_not_allowed` heißt, dass die Freigabe „Steuern“ fehlt. `forbidden`
     * (bei DELETE 405) heißt, dass der Pfad unbekannt ist. Ein Beleg für ein zu altes DVhub ist
     * das erst, wenn dieses Gerät steuern darf.
     */
    @Test
    fun rejectionsNameOnlyAProvenReason() {
        class Case(val status: Int, val error: String?, val withControl: WriteOutcome, val readOnly: WriteOutcome)

        fun both(status: Int, error: String?, outcome: WriteOutcome) = Case(status, error, outcome, outcome)
        val cases = listOf(
            both(403, "pro_required", WriteOutcome.ProRequired),
            both(403, "control_not_allowed", WriteOutcome.NotAllowed),
            Case(403, "forbidden", WriteOutcome.UpdateRequired, WriteOutcome.Refused),
            Case(405, "method_not_allowed", WriteOutcome.UpdateRequired, WriteOutcome.Refused),
            both(403, "etwas_anderes", WriteOutcome.Refused),
            both(403, null, WriteOutcome.Refused),
            // Die Codes zählen nur mit ihrem Status.
            both(403, "method_not_allowed", WriteOutcome.Refused),
            both(405, "forbidden", WriteOutcome.Failed(405, "forbidden")),
            both(405, null, WriteOutcome.Failed(405, null)),
        )
        for (case in cases) {
            for ((canControl, expected) in listOf(true to case.withControl, false to case.readOnly)) {
                val where = "${case.status} ${case.error}, steuern: $canControl"
                val answer = if (case.error == null) response(case.status) else response(case.status, "error" to case.error)
                assertEquals(where, expected, WriteOutcome.from(answer, canControl))
                for (action in Action.entries) {
                    assertEquals(where, OverrideOutcome.Failed(expected), OverrideOutcome.from(answer, action, canControl))
                }
            }
        }
        assertEquals(ControlOutcome.REFUSED_TEXT, WriteOutcome.Refused.message)
        assertTrue(WriteOutcome.NotAllowed.message.contains("Freigabe „Steuern“"))
        assertTrue(WriteOutcome.UpdateRequired.message.contains("DVhub aktualisieren"))
        assertFalse("schickt niemanden zu den Freigaben", WriteOutcome.UpdateRequired.message.contains("Freigabe"))
    }

    // ── E-Auto ──────────────────────────────────────────────────────────────

    private val ev = EVState.from(
        parsed(
            """
            {"ok":true,"optimizeEv":true,"onlyWhenPlugged":false,"chargerConfigured":true,
             "departure":{"enabled":true,"once":"2026-11-15T06:30:00.000Z","onceMinSocPct":90,"maxSocPct":80,"defaultMinSocPct":60,
               "weeklyDepartures":[
                 {"day":1,"departure":"07:00","homeFrom":"18:00","homeFromPrevDay":true,"minSocPct":70,"tripSocPct":25},
                 {"day":2,"departure":"","homeFrom":"","homeFromPrevDay":false,"minSocPct":null,"tripSocPct":null}],
               "resolved":{"enabled":true,"departureAt":"2026-11-15T06:30:00.000Z","source":"once","targetSocPct":90}},
             "vehicle":{"title":"Model Y","socPct":64,"rangeKm":268,"connected":true,"charging":false,"chargePowerW":0,"plugged":true},
             "plan":{"hasEv":true,"energyKwh":12.4,"socAtDeparture":91},"planError":null,
             "override":{"kind":"charge","powerW":11000,"until":"2026-11-14T20:00:00.000Z"},"lastCommandError":null}
            """,
        ),
    )!!

    private fun withWeek(rows: String) =
        EVState.from(parsed("""{"ok":true,"departure":{"weeklyDepartures":$rows}}"""))!!

    private fun week(state: EVState, change: WeekChange): List<JsonElement> =
        EVEdit.weekPlan(state, change).body()["departure"]["weeklyDepartures"].array!!

    @Test
    fun evStateReadsNamedFields() {
        assertTrue(ev.optimizeEv)
        assertFalse(ev.onlyWhenPlugged)
        assertTrue(ev.departureEnabled)
        assertClose(60.0, ev.defaultMinSocPct)
        assertClose(80.0, ev.maxSocPct)
        assertEquals(iso("2026-11-15T06:30:00Z"), ev.once)
        assertClose(90.0, ev.onceMinSocPct)
        assertEquals(iso("2026-11-15T06:30:00Z"), ev.nextDeparture)
        assertEquals("once", ev.nextSource)
        assertEquals(listOf(1, 2), ev.week.map { it.day })
        assertEquals("", ev.week[1].departure)
        assertClose(64.0, ev.vehicle.socPct)
        assertClose(12.4, ev.chargePlan?.energyKwh)
        assertEquals(EVState.Override(false, 11000.0, iso("2026-11-14T20:00:00Z")), ev.activeOverride)
        // Fehlende Blöcke: sichere Vorgaben, kein Absturz.
        val bare = EVState.from(jsonOf("ok" to true))!!
        assertFalse(bare.optimizeEv)
        assertTrue(bare.onlyWhenPlugged)
        assertNull(bare.maxSocPct)
        assertNull(bare.activeOverride)
        assertNull(EVState.from(jsonOf("ok" to false, "error" to "x")))
        assertNull(EVState.from(json("kaputt")))
    }

    @Test
    fun evEditBodiesCarryOnlyTheChangedFields() {
        fun departure(vararg fields: Pair<String, Any?>) = jsonOf("departure" to jsonOf(*fields))
        assertEquals(jsonOf("optimizeEv" to false), EVEdit.optimize(false))
        assertEquals(jsonOf("onlyWhenPlugged" to true), EVEdit.onlyWhenPlugged(true))
        assertEquals(departure("enabled" to true), EVEdit.departurePlanning(true))
        assertEquals(departure("targetMode" to "percent", "targetValue" to 65), EVEdit.minSoc(64.6))
        assertNull(EVEdit.minSoc(5.0))
        assertNull(EVEdit.minSoc(Double.NaN))
        assertEquals(departure("maxSocPct" to 80), EVEdit.maxSoc(80.0))
        assertEquals(departure("maxSocPct" to null), EVEdit.maxSoc(null))
        assertNull(EVEdit.maxSoc(101.0))
        // Bei ,5 wird wie in Swift aufgerundet, nicht zur geraden Zahl.
        assertEquals(departure("maxSocPct" to 63), EVEdit.maxSoc(62.5))
        val now = iso("2026-11-14T18:00:00Z")
        val later = iso("2026-11-15T06:30:00Z")
        assertEquals(
            departure("once" to "2026-11-15T06:30:00Z", "onceMinSocPct" to 90),
            EVEdit.once(later, 90.0, now),
        )
        assertNull(EVEdit.once(iso("2026-11-14T17:00:00Z"), 90.0, now))
        assertNull(EVEdit.once(later, 120.0, now))
        assertEquals(departure("once" to "", "onceMinSocPct" to null), EVEdit.clearOnce())
        // Mehrere Änderungen gehen als eine Anfrage.
        assertEquals(
            jsonOf(
                "optimizeEv" to true,
                "departure" to jsonOf(
                    "enabled" to false, "maxSocPct" to null, "targetMode" to "percent", "targetValue" to 70,
                ),
            ),
            EVEdit.merge(
                listOf(
                    EVEdit.optimize(true), EVEdit.departurePlanning(false), EVEdit.maxSoc(null)!!, EVEdit.minSoc(70.0)!!,
                ),
            ),
        )
        assertEquals(jsonOf(), EVEdit.merge(emptyList()))
    }

    @Test
    fun weekPlanChangesExactlyOneRow() {
        assertEquals("18:00", ev.week[0].homeFrom)
        assertTrue(ev.week[0].homeFromPrevDay)
        assertClose(25.0, ev.week[0].tripSocPct)
        val draft = WeekDraft(1, "6:45", 85.0, 30.0, "17:30", true)
        val rows = week(ev, WeekChange.Update(ev.week[0], draft))
        assertEquals(2, rows.size)
        assertEquals(
            jsonOf(
                "day" to 1, "departure" to "06:45", "homeFrom" to "17:30", "homeFromPrevDay" to true,
                "minSocPct" to 85, "tripSocPct" to 30,
            ),
            rows[0],
        )
        assertEquals(ev.week[1].raw, rows[1])
        // Nur die Zeit geändert: Krumme Werte und unbekannte Felder der Box bleiben, wie sie sind.
        val odd = withWeek(
            """[{"day":1,"departure":"07:00","minSocPct":72.5,"tripSocPct":12.5,"homeFrom":"","homeFromPrevDay":false,"neuesFeld":"x"}]""",
        )
        assertEquals(
            parsed("""{"day":1,"departure":"08:00","minSocPct":72.5,"tripSocPct":12.5,"homeFrom":"","homeFromPrevDay":false,"neuesFeld":"x"}"""),
            week(odd, WeekChange.Update(odd.week[0], WeekDraft(1, "08:00", 72.5, 12.5))).single(),
        )
    }

    @Test
    fun weekPlanAddAndRemove() {
        // An einem Tag ohne Abfahrt wird die leere Zeile zur Abfahrt.
        var rows = week(ev, WeekChange.Add(WeekDraft(2, "09:15", tripSocPct = 10.0)))
        assertEquals(2, rows.size)
        assertEquals(
            jsonOf(
                "day" to 2, "departure" to "09:15", "homeFrom" to "", "homeFromPrevDay" to false,
                "minSocPct" to null, "tripSocPct" to 10,
            ),
            rows[1],
        )
        // Eine zweite Abfahrt am selben Tag kommt dazu. 12:00 liegt vor 16:00, also derselbe Tag.
        rows = week(ev, WeekChange.Add(WeekDraft(1, "16:00", homeFrom = "12:00")))
        assertEquals(3, rows.size)
        assertEquals("12:00", rows[2]["homeFrom"].string)
        assertEquals(false, rows[2]["homeFromPrevDay"].bool)
        // Die einzige Abfahrt gelöscht: Der Tag bleibt, ohne Abfahrt.
        rows = week(ev, WeekChange.Remove(ev.week[0]))
        assertEquals(2, rows.size)
        assertEquals(EVEdit.emptyDeparture(1), rows[0])
        // Eine von zwei Abfahrten gelöscht: Die Zeile verschwindet.
        val two = withWeek("""[{"day":1,"departure":"07:00"},{"day":1,"departure":"16:00"}]""")
        assertEquals(parsed("""[{"day":1,"departure":"07:00"}]"""), json(week(two, WeekChange.Remove(two.week[1]))))
    }

    @Test
    fun weekPlanSendsNothingWhenTheRowChangedOrThePlanIsMissing() {
        val update = WeekChange.Update(ev.week[0], WeekDraft(1, "08:00"))
        val shown = ev.week[0].raw.encoded()
        // Dieselbe Zeile mit „70.0“ statt „70“ ist unverändert, eine andere Uhrzeit nicht.
        assertEquals(1, week(withWeek("[${shown.replace(":70,", ":70.0,")}]"), update).size)
        val changed = withWeek("[${shown.replace("07:00", "07:15")}]")
        assertEquals(WeekProblem.UNKNOWN_ROW, EVEdit.weekPlan(changed, update).problem())
        assertEquals(WeekProblem.UNKNOWN_ROW, EVEdit.weekPlan(changed, WeekChange.Remove(ev.week[0])).problem())
        // Ohne Plan der Box geht auch kein Anlegen hinaus: Es würde den ganzen Plan ersetzen.
        val unread = EVState.from(jsonOf("ok" to true))!!
        assertEquals(WeekProblem.UNKNOWN_ROW, EVEdit.weekPlan(unread, WeekChange.Add(WeekDraft(1, "07:00"))).problem())
    }

    @Test
    fun weekPlanKeepsRowsTheAppDoesNotUnderstand() {
        val state = withWeek("""[{"day":"feiertag","x":1.0},{"day":1,"departure":"07:00"}]""")
        assertEquals(1, state.week.size)
        val rows = week(state, WeekChange.Update(state.week[0], WeekDraft(1, "08:00")))
        assertEquals("""{"day":"feiertag","x":1.0}""", rows[0].encoded())
        assertEquals("08:00", rows[1]["departure"].string)
    }

    @Test
    fun weekPlanValidationMirrorsTheBox() {
        fun update(
            departure: String, min: Double? = null, trip: Double? = null, home: String = "", prevDay: Boolean? = null,
        ) = EVEdit.weekPlan(ev, WeekChange.Update(ev.week[0], WeekDraft(1, departure, min, trip, home, prevDay))).problem()

        assertNull(update("07:00"))
        assertEquals(WeekProblem.BAD_TIME, update("25:00"))
        assertEquals(WeekProblem.BAD_TIME, update(""))
        assertEquals(WeekProblem.BAD_TIME, update("07:00", home = "7"))
        assertEquals(WeekProblem.BAD_PERCENT, update("07:00", min = 140.0))
        assertEquals(WeekProblem.BAD_PERCENT, update("07:00", trip = -1.0))
        // Am selben Tag muss „Zuhause ab“ vor der Abfahrt liegen, am Vortag ist jede Uhrzeit recht.
        assertEquals(WeekProblem.HOME_NOT_BEFORE_DEPARTURE, update("07:00", home = "18:00", prevDay = false))
        assertNull(update("07:00", home = "18:00", prevDay = true))
        assertNull("ohne Angabe: Vortag, wie auf der Box", update("07:00", home = "18:00"))
        assertTrue(EVEdit.defaultHomeFromPrevDay("19:15", "08:30"))
        assertFalse(EVEdit.defaultHomeFromPrevDay("06:00", "08:30"))
        val gone = ev.week[0].copy(index = 9)
        assertEquals(WeekProblem.UNKNOWN_ROW, EVEdit.weekPlan(ev, WeekChange.Update(gone, WeekDraft(1, "07:00"))).problem())
        assertEquals(WeekProblem.UNKNOWN_ROW, EVEdit.weekPlan(ev, WeekChange.Remove(gone)).problem())
        assertEquals(WeekProblem.BAD_DAY, EVEdit.weekPlan(ev, WeekChange.Add(WeekDraft(8, "07:00"))).problem())
        // Höchstens 14 Abfahrten in der Woche.
        val full = withWeek(
            List(14) { """{"day":${it % 7 + 1},"departure":"${twoDigits(6 + it)}:00"}""" }.joinToString(",", "[", "]"),
        )
        assertEquals(WeekProblem.TOO_MANY, EVEdit.weekPlan(full, WeekChange.Add(WeekDraft(3, "22:00"))).problem())
        assertEquals(14, week(full, WeekChange.Update(full.week[3], WeekDraft(4, "23:00"))).size)
    }

    @Test
    fun chargeNowBodies() {
        fun body(vararg fields: Pair<String, Any?>): JsonObject = jsonOf(*fields)
        assertEquals(body("kind" to "charge", "powerW" to 7360), EVEdit.chargeNow(7360.4, null))
        assertEquals(
            body("kind" to "charge", "powerW" to 11000, "durationMin" to 120),
            EVEdit.chargeNow(11000.0, 120),
        )
        assertNull(EVEdit.chargeNow(0.0, null))
        assertNull(EVEdit.chargeNow(Double.NaN, null))
        assertNull(EVEdit.chargeNow(11000.0, 0))
        assertNull(EVEdit.chargeNow(11000.0, 48 * 60 + 1))
        assertEquals(body("kind" to "stop"), EVEdit.stopCharging(null))
        assertEquals(body("kind" to "stop", "durationMin" to 60), EVEdit.stopCharging(60))
        assertNull(EVEdit.stopCharging(-5))
        val s = EVState.from(
            parsed("""{"ok":true,"overrideLimits":{"minPowerW":1380,"maxPowerW":11000},"override":{"kind":"stop","powerW":0,"until":null}}"""),
        )!!
        assertEquals(EVState.OverrideLimits(1380.0, 11000.0), s.overrideLimits)
        assertEquals(EVState.Override(true, 0.0, null), s.activeOverride)
        assertNull(EVState.from(parsed("""{"ok":true,"overrideLimits":{"minPowerW":0,"maxPowerW":0}}"""))!!.overrideLimits)
    }

    /** „Gespeichert“ ist nicht „geschehen“. Antworten wie eos-evcc-bridge.js setOverride/clearOverride. */
    @Test
    fun overrideOutcomeReadsWhatTheWallboxDid() {
        fun outcome(action: Action, body: String, status: Int = 200) =
            OverrideOutcome.from(LinkResponse(status, parsed(body)), action, canControl = true)

        val ov = """"override":{"kind":"charge","powerW":11000,"requestedW":50000}"""
        val done = outcome(Action.CHARGE, """{"ok":true,$ov,"result":{"ok":true,"override":true,"sent":{"action":"charge"}}}""")
        assertEquals(OverrideOutcome.Done(Action.CHARGE), done)
        assertTrue(done.ok)
        assertEquals("Die Wallbox hat den Ladebefehl angenommen.", done.message)
        // Not-Halt aktiv: gespeichert, aber die Box steuert nicht.
        val paused = outcome(Action.CHARGE, """{"ok":true,$ov,"result":{"ok":false,"skipped":"paused"}}""")
        assertEquals(OverrideOutcome.SavedButPaused(Action.CHARGE), paused)
        assertFalse(paused.ok)
        assertEquals(
            OverrideOutcome.SavedButNoPro(Action.STOP),
            outcome(Action.STOP, """{"ok":true,$ov,"result":{"skipped":"pro required"}}"""),
        )
        // Die Wallbox antwortet nicht.
        val dead = outcome(Action.CHARGE, """{"ok":true,$ov,"result":{"ok":false,"error":"timeout"}}""")
        assertEquals(OverrideOutcome.ChargerError(Action.CHARGE, "timeout"), dead)
        assertFalse(dead.ok)
        // Ohne Beleg gilt nichts als gesendet: kein result, kein Befehl, ein anderer Befehl oder einer von EOS.
        val unproven = listOf(
            "null", "{}", """{"ok":true}""", """{"ok":true,"override":true}""",
            """{"ok":true,"override":true,"sent":{"action":"pause"}}""", """{"ok":true,"sent":{"action":"charge"}}""",
            """{"override":true,"sent":{"action":"charge"}}""",
        )
        for (result in unproven) {
            assertEquals(result, OverrideOutcome.Unconfirmed(Action.CHARGE), outcome(Action.CHARGE, """{"ok":true,$ov,"result":$result}"""))
        }
        val wrong = """{"ok":true,$ov,"result":{"ok":true,"override":true,"sent":{"action":"charge"}}}"""
        assertEquals(OverrideOutcome.Unconfirmed(Action.STOP), outcome(Action.STOP, wrong))
        assertEquals(
            OverrideOutcome.Unconfirmed(Action.STOP),
            outcome(Action.STOP, """{"ok":true,"override":{"kind":"stop","powerW":0}}"""),
        )
        assertFalse(OverrideOutcome.Unconfirmed(Action.STOP).ok)
        // Beenden.
        assertEquals(
            OverrideOutcome.Done(Action.END),
            outcome(Action.END, """{"ok":true,"override":null,"result":{"ok":true},"error":null}"""),
        )
        assertEquals(
            OverrideOutcome.ChargerError(Action.END, "Wallbox hat nicht geantwortet"),
            outcome(Action.END, """{"ok":true,"override":null,"result":null,"error":"Wallbox hat nicht geantwortet"}"""),
        )
        assertEquals(
            OverrideOutcome.KeptByEmergencyStop,
            outcome(Action.END, """{"ok":false,"error":"emergency_stop_active","override":{"kind":"stop"}}"""),
        )
        assertFalse(OverrideOutcome.KeptByEmergencyStop.ok)
        // Abgelehnt.
        assertEquals(
            OverrideOutcome.Failed(WriteOutcome.ProRequired),
            outcome(Action.CHARGE, """{"ok":false,"error":"pro_required"}""", 403),
        )
        assertEquals(
            OverrideOutcome.Failed(WriteOutcome.Invalid("until must be within 48 h")),
            outcome(Action.CHARGE, """{"ok":false,"error":"until must be within 48 h"}""", 400),
        )
        assertEquals(
            OverrideOutcome.Failed(WriteOutcome.NotAllowed),
            outcome(Action.END, """{"error":"control_not_allowed"}""", 403),
        )
    }

    /** Echte Antworten von eos-evcc-bridge.js, aufgezeichnet mit einer simulierten Wallbox. */
    private val recorded = parsed(javaClass.getResource("/override-antworten.json")!!.readText())["cases"].array!!

    private fun recordedOutcome(case: JsonElement): OverrideOutcome {
        val action = when (case["name"].string!!.substringBefore(' ').removeSuffix(",")) {
            "laden" -> Action.CHARGE
            "stoppen" -> Action.STOP
            else -> Action.END
        }
        return OverrideOutcome.from(LinkResponse(200, case["body"]!!), action, canControl = true)
    }

    /** Auch ein angenommener Befehl belegt keine Ladung: Das Auto kann fehlen oder eine Teilgrenze gelten. */
    @Test
    fun chargingIsNeverClaimed() {
        assertEquals(17, recorded.size)
        val claims = recorded.map { "${it["name"].string}: ${recordedOutcome(it).message}" }
            .filter { it.contains("Lädt jetzt") || it.contains("läuft") }
        assertEquals("", claims.joinToString("\n"))
    }

    /** Erfolg heißt: Genau der gewünschte Befehl ging an die Wallbox. */
    @Test
    fun successNeedsTheRightCommandAtTheWallbox() {
        val wrong = recorded.filter { case ->
            val name = case["name"].string!!
            val sent = case["calls"].array!!.mapNotNull { it.array?.first().string }
            val expected = when {
                name.startsWith("beenden") -> true
                name.contains("abgesteckt") || name.contains("Fehler") -> false
                name.startsWith("laden") -> "charge" in sent
                else -> "stop" in sent
            }
            recordedOutcome(case).ok != expected
        }
        assertEquals("", wrong.joinToString("\n") { it["name"].string!! })
    }

    @Test
    fun recordedAnswersKeepTheirReason() {
        val held = { watts: Double? -> OverrideOutcome.ChargingHeld(watts) }
        val expected = mapOf(
            "laden, normal" to OverrideOutcome.Done(Action.CHARGE),
            "laden, kein Auto angesteckt" to OverrideOutcome.Done(Action.CHARGE),
            "laden, Grenze 3000 W (unter Mindeststrom)" to held(3000.0),
            "laden, Grenze 0 W" to held(0.0),
            "laden, Grenze 5000 W (Teilgrenze)" to OverrideOutcome.Done(Action.CHARGE),
            "laden, einphasig unmoeglich" to held(null),
            "laden, nicht eingerichtet" to OverrideOutcome.Skipped(Action.CHARGE, "evcc not configured"),
            "stoppen, nicht eingerichtet" to OverrideOutcome.Skipped(Action.STOP, "evcc not configured"),
            "laden, Not-Halt" to OverrideOutcome.SavedButPaused(Action.CHARGE),
            "laden, ohne Pro" to OverrideOutcome.SavedButNoPro(Action.CHARGE),
            "laden, Wallbox-Fehler" to OverrideOutcome.ChargerError(Action.CHARGE, "timeout"),
            "stoppen, normal" to OverrideOutcome.Done(Action.STOP),
            "laden, inzwischen abgesteckt" to OverrideOutcome.EndedAtOnce(Action.CHARGE),
            "stoppen, inzwischen abgesteckt" to OverrideOutcome.EndedAtOnce(Action.STOP),
            // Beendet ist beendet, auch wenn EOS die Wallbox danach nicht steuert.
            "beenden, Weitergabe aus" to OverrideOutcome.Skipped(Action.END, "disabled"),
            "beenden, Grenze 3000 W" to OverrideOutcome.Skipped(Action.END, "disabled"),
            "beenden ohne laufende Vorgabe" to OverrideOutcome.Done(Action.END),
        )
        assertEquals(expected, recorded.associate { it["name"].string to recordedOutcome(it) })
        assertTrue(OverrideOutcome.Skipped(Action.CHARGE, "evcc not configured").message.contains("evcc not configured"))
        assertTrue(held(3000.0).message.contains("3 kW"))
        assertFalse(held(null).message.contains("kW"))
    }

    // ── Tarif ───────────────────────────────────────────────────────────────

    private fun price(at: String, ct: Double, minutes: Long = 15, importCt: Double? = null) =
        PricePoint(iso(at), iso(at).plusSeconds(minutes * 60), ct, importCt)

    @Test
    fun tariffJoinsBoxImportPriceAlsoAcrossDifferentGrids() {
        val market = listOf(
            price("2026-11-14T10:00:00Z", 8.0), price("2026-11-14T10:15:00Z", 10.0),
            price("2026-11-14T11:00:00Z", -2.0), price("2026-11-14T12:00:00Z", 5.0),
        )
        // Die Box liefert hier Stunden. 12 Uhr fehlt ihr.
        val box = listOf(
            price("2026-11-14T10:00:00Z", 9.0, 60, 30.0),
            price("2026-11-14T11:00:00Z", -2.0, 60, 22.0),
        )
        val points = Tariff.points(market, box)
        assertEquals(listOf(30.0, 30.0, 22.0, null), points.map { it.importCt })
        assertEquals(listOf(8.0, 10.0, -2.0, 5.0), points.map { it.exportCt })
        assertClose(24.0, points[2].spreadCt)
        assertNull(points[3].spreadCt)
        val stats = Tariff.stats(points)!!
        assertClose((8 + 10 - 2) / 3.0, stats.meanExportCt)
        assertClose((30 + 30 + 22) / 3.0, stats.meanImportCt)
        assertClose(stats.meanImportCt - stats.meanExportCt, stats.meanSpreadCt)
        assertEquals(iso("2026-11-14T10:15:00Z"), stats.minSpread.start)
        assertEquals(iso("2026-11-14T11:00:00Z"), stats.maxSpread.start)
        // Ohne Bezugstarif keine Spanne, die Einspeisung bleibt.
        assertNull(Tariff.stats(Tariff.points(market, emptyList())))
        assertEquals(4, Tariff.points(market, emptyList()).size)
    }

    // ── Energiefluss: Richtung wie im Web-Leitstand ─────────────────────────

    /**
     * dvhub/public/app.js updateFlowDiagram: grid = gridImportW − gridExportW (+ = Bezug),
     * bat = −batteryPowerW (DVhub: + = Laden), house = selfConsumptionW.
     */
    @Test
    fun flowDirectionsMatchTheWebControlRoom() {
        fun edges(pv: Int, load: Int, bat: Int, bought: Int, sold: Int): Map<Node, FlowEdge> = FlowEdge.edges(
            LiveStatus.from(
                jsonOf(
                    "pvTotalW" to pv, "loadW" to load, "batteryPowerW" to bat,
                    "gridImportW" to bought, "gridExportW" to sold,
                ),
            )!!,
        ).associateBy { it.node }

        // Mittags: PV 6 kW, Haus 1 kW, Akku lädt 2 kW, 3 kW gehen ins Netz.
        val noon = edges(6000, 1000, 2000, 0, 3000)
        assertEquals(true, noon[Node.PV]?.towardHub)
        assertEquals(false, noon[Node.HOME]?.towardHub)
        assertClose(1000.0, noon[Node.HOME]?.watts)
        assertEquals(false, noon[Node.BATTERY]?.towardHub)
        assertEquals(false, noon[Node.GRID]?.towardHub)
        assertClose(3000.0, noon[Node.GRID]?.watts)
        assertEquals(mapOf(Node.PV to 1.0), noon[Node.GRID]?.sources)
        // Nachts: Haus 800 W, Akku entlädt 300 W, 500 W kommen aus dem Netz.
        val night = edges(0, 800, -300, 500, 0)
        assertEquals(true, night[Node.GRID]?.towardHub)
        assertClose(500.0, night[Node.GRID]?.watts)
        assertEquals(true, night[Node.BATTERY]?.towardHub)
        assertEquals(false, night[Node.HOME]?.towardHub)
        assertClose(500.0 / 800, night[Node.HOME]?.sources?.get(Node.GRID))
        // Beide Zähler ungleich null: Es zählt netto, wie im Web.
        val both = edges(4000, 1000, 0, 200, 3200)
        assertEquals(false, both[Node.GRID]?.towardHub)
        assertClose(3000.0, both[Node.GRID]?.watts)
        assertNull("kein Netzstrom im Haus, wenn netto eingespeist wird", both[Node.HOME]?.sources?.get(Node.GRID))
    }

    // ── Tagesenergie ────────────────────────────────────────────────────────

    @Test
    fun dayEnergyIntegratesPowerAndFindsThePeak() {
        val t0 = iso("2026-11-14T10:00:00Z")
        // Eine Stunde mit 1 kW in 5-Minuten-Werten, dann eine Spitze.
        val samples = List(12) { PowerSample(t0.plusSeconds(it * 300L), 1000.0) } + PowerSample(t0.plusSeconds(3600), 6000.0)
        val e = DayEnergy.from(samples)!!
        assertClose(1.0 + 6.0 * 300 / 3600, e.kwh)
        assertClose(6000.0, e.peakW)
        assertEquals(t0.plusSeconds(3600), e.peakAt)
        assertNull(DayEnergy.from(emptyList()))
    }

    @Test
    fun dayEnergyDoesNotBridgeGapsOrCountNegativeValues() {
        val t0 = iso("2026-11-14T10:00:00Z")
        fun at(seconds: Long, watts: Double) = PowerSample(t0.plusSeconds(seconds), watts)
        // Zwei Stunden Lücke: Der Wert davor zählt höchstens eine halbe Stunde.
        assertClose(1.0, DayEnergy.from(listOf(at(0, 2000.0), at(7200, 0.0)))?.kwh)
        val e = DayEnergy.from(listOf(at(0, -500.0), at(300, Double.NaN), at(600, 1200.0)))!!
        assertClose(1200.0 * 600 / 3600 / 1000, e.kwh)
        assertClose(1200.0, e.peakW)
    }
}
