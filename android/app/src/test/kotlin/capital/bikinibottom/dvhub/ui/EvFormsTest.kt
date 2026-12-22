package capital.bikinibottom.dvhub.ui

import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.ui.ev.PlanningDraft
import capital.bikinibottom.dvhub.ui.ev.WeekForm
import capital.bikinibottom.dvhub.ui.ev.evWhen
import capital.bikinibottom.dvhub.ui.ev.weekRowDetail
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant
import java.time.ZoneId
import java.util.Locale

class EvFormsTest {
    init { Locale.setDefault(Locale.GERMANY) }

    private val base = PlanningDraft(departures = false, minSoc = 80, maxOn = false, maxSoc = 80)

    @Test
    fun onlyChangedFieldsAreSent() {
        assertNull(base.body(base))
        assertNull("ohne „Höchstens bis“ zählt der Schieber nicht", base.copy(maxSoc = 95).body(base))
        assertEquals(jsonOf("departure" to jsonOf("enabled" to true)), base.copy(departures = true).body(base))
        assertEquals(jsonOf("departure" to jsonOf("maxSocPct" to 90)), base.copy(maxOn = true, maxSoc = 90).body(base))
        assertEquals(jsonOf("departure" to jsonOf("maxSocPct" to null)), base.body(base.copy(maxOn = true, maxSoc = 90)))
        assertTrue(base.copy(maxOn = true, maxSoc = 70).maxBelowMin)
        assertFalse(base.copy(maxSoc = 70).maxBelowMin)
    }

    /** Anderswo geändert, während ein Entwurf offen ist: „Speichern“ nimmt das nicht zurück. */
    @Test
    fun aNewPlantStateKeepsOwnChangesAndFollowsTheRest() {
        val draft = base.copy(minSoc = 60)
        val elsewhere = base.copy(departures = true)
        val next = draft.rebased(base, elsewhere)
        assertEquals(PlanningDraft(true, 60, false, 80), next)
        assertEquals(jsonOf("departure" to jsonOf("targetMode" to "percent", "targetValue" to 60)), next.body(elsewhere))
    }

    @Test
    fun timesReadLikeInTheIphoneApp() {
        val zone = ZoneId.of("Europe/Berlin")
        val now = Instant.parse("2026-12-22T12:40:00Z")
        fun at(s: String, inSentence: Boolean = false) = evWhen(Instant.parse(s), now, zone, inSentence)
        assertEquals("Heute 18:00", at("2026-12-22T17:00:00Z"))
        assertEquals("morgen 07:00", at("2026-12-23T06:00:00Z", inSentence = true))
        assertEquals("Fr 07:00", at("2026-12-25T06:00:00Z"))
        assertEquals("4.01. 07:00", at("2027-01-04T06:00:00Z"))
    }

    @Test
    fun homeFollowsTheClockUntilChosen() {
        val ev = EVState(defaultMinSocPct = 70.0)
        val form = WeekForm.new(2, ev).copy(homeOn = true)
        assertEquals(70.0, form.minSoc, 0.0)
        assertNull("ohne eigenes Ziel gilt das allgemeine", form.draft.minSocPct)
        assertTrue(form.showsPrevDay)
        assertFalse(form.copy(home = "05:00").showsPrevDay)
        assertEquals(false, form.copy(homePrevDay = false).draft.homeFromPrevDay)
    }

    @Test
    fun weekRowsNameHomeAndTrip() {
        val row = EVState.from(
            jsonOf("departure" to jsonOf("weeklyDepartures" to listOf(
                jsonOf("day" to 1, "departure" to "07:00", "homeFrom" to "18:00", "homeFromPrevDay" to true, "tripSocPct" to 20),
                jsonOf("day" to 2, "departure" to ""),
            ))),
        )!!.week
        assertEquals("zuhause ab 18:00 am Vortag · Fahrt braucht 20 %", weekRowDetail(row[0])?.replace('\u00a0', ' '))
        assertNull(weekRowDetail(row[1]))
    }
}
