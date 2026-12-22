package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.double
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonElement
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ScheduleWritesTest {
    private val evening = jsonOf(
        "id" to "m1", "target" to "gridSetpointW", "start" to "18:00", "end" to "20:00", "value" to -3000, "enabled" to true, "source" to "manual",
    )
    private val night = jsonOf(
        "id" to "m2", "target" to "chargeCurrentA", "start" to "01:00", "end" to "03:00", "value" to 40, "enabled" to true, "source" to "manual",
    )
    private val planned = jsonOf(
        "id" to "opt-1", "target" to "gridSetpointW", "start" to "05:00", "end" to "06:00", "value" to 0, "source" to "forecast_optimizer",
    )

    private inner class Box(var rules: List<JsonElement> = listOf(evening, night, planned)) : PlantAccess {
        override val canControl = true
        var getStatus = 200
        var answer = LinkResponse(200, jsonOf("ok" to true))
        val log = ArrayList<String>()
        var sent: JsonElement? = null
        override suspend fun read(path: String): LinkResponse {
            log += "GET $path"
            return LinkResponse(getStatus, jsonOf("rules" to rules))
        }
        override suspend fun write(method: String, path: String, body: JsonElement?): LinkResponse {
            log += "$method $path"
            sent = body
            return answer
        }
    }

    private fun rule(box: Box, id: String) = ScheduleEdit.rules(jsonOf("rules" to box.rules)).first { it.id == id || it.ruleId == id }

    private val draft = ScheduleEdit.Draft("gridSetpointW", "18:00", "21:00", -4000.0)

    @Test
    fun oneRuleChangesAndTheOthersGoBackUnchanged() = runTest {
        val box = Box()
        assertTrue(box.saveRule(ScheduleEdit.Change.Update(rule(box, "m1"), draft)).ok)
        assertEquals(listOf("GET /api/schedule", "POST /api/schedule/rules"), box.log)
        val sent = box.sent["rules"].array!!
        assertEquals("ohne Plan-Regeln", listOf("m1", "m2"), sent.map { it["id"].string })
        assertEquals(-4000.0, sent[0]["value"].double!!, 0.0)
        assertEquals(night, sent[1])
    }

    /** In der Weboberfläche geändert, während der Editor offen war: nichts senden, Entwurf schließen. */
    @Test
    fun aRuleChangedMeanwhileSendsNothingAndClosesTheEditor() = runTest {
        val box = Box()
        val opened = rule(box, "m1")
        box.rules = listOf(night, planned)
        for (change in listOf(ScheduleEdit.Change.Update(opened, draft), ScheduleEdit.Change.Remove(opened))) {
            val r = box.saveRule(change)
            assertFalse(r.ok)
            assertTrue(r.closesEditor)
        }
        assertEquals(listOf("GET /api/schedule", "GET /api/schedule"), box.log)
    }

    @Test
    fun anUnreadableScheduleSendsNothingAndKeepsTheDraft() = runTest {
        val box = Box().apply { getStatus = 503 }
        val r = box.saveRule(ScheduleEdit.Change.Add(draft))
        assertFalse(r.ok)
        assertFalse(r.closesEditor)
        assertTrue(r.text, "503" in r.text)
        assertEquals(listOf("GET /api/schedule"), box.log)
    }

    @Test
    fun togglingNamesExactlyOneRule() = runTest {
        val box = Box()
        assertTrue(box.toggleRule("opt-1", false).ok)
        assertEquals(listOf("POST /api/schedule/rules/toggle"), box.log)
        assertEquals(jsonOf("ids" to listOf("opt-1"), "enabled" to false), box.sent)
        box.answer = LinkResponse(403, jsonOf("error" to "control_not_allowed"))
        assertFalse(box.toggleRule("opt-1", true).ok)
    }

    @Test
    fun replanningSaysHowManyRulesCameOut() = runTest {
        val box = Box()
        fun answer(n: Int?) = LinkResponse(200, if (n == null) jsonOf("ok" to true) else jsonOf("ok" to true, "generatedRuleCount" to n))
        val texts = listOf(1, 3, 0, null).map { box.answer = answer(it); box.replan() }
        assertEquals(listOf("Neu geplant: 1 Regel.", "Neu geplant: 3 Regeln.", "Neu geplant: 0 Regeln.", "Neu geplant."), texts.map { it.text })
        assertTrue("ein offener Entwurf bleibt", texts.none { it.closesEditor })
        box.answer = LinkResponse(200, jsonOf("ok" to false, "error" to "no_prices"))
        assertFalse(box.replan().ok)
    }
}
