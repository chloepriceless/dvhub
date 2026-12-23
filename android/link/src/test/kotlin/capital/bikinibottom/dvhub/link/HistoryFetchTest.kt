// Abruf der Historie gegen eine nachgestellte Anlage mit falscher Uhr: Sie braucht je Antwort
// `took` Millisekunden. Dieselben Fälle wie HistoryFetchTests.swift.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonElement
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class HistoryFetchTest {
    private class Asked(val path: String, val timeout: Long, val at: Long)

    private var clock = 0L
    private val asked = ArrayList<Asked>()
    private val computing = LinkResponse(202, jsonOf("ok" to false, "error" to "computing"))
    private val done = LinkResponse(200, jsonOf("ok" to true))
    private val path get() = HistoryFetch.path("year", "2026-12-23")

    /** `answers`: je Abruf eine Antwort, die letzte gilt weiter. */
    private suspend fun load(
        vararg answers: LinkResponse,
        took: Long = 120_000,
        retry: Boolean = true,
        wanted: () -> Boolean = { true },
    ) = HistoryFetch.load(path, retry, now = { clock }, pause = { clock += it }, wanted = wanted) { path, timeout ->
        asked += Asked(path, timeout, clock)
        if (took > timeout) {
            clock += timeout
            throw LinkException.Timeout()
        }
        clock += took
        answers[minOf(asked.size, answers.size) - 1]
    }

    @Test
    fun asksThePlantToWaitAndWaitsLongerItself() = runTest {
        assertEquals(HistoryFetch.Outcome.Response(done), load(done))
        assertEquals(listOf("/api/history/summary?view=year&date=2026-12-23&lean=1&wait=120"), asked.map { it.path })
        assertEquals(listOf(130_000L), asked.map { it.timeout })
    }

    @Test
    fun asksAgainWhileThePlantIsComputing() = runTest {
        assertEquals(HistoryFetch.Outcome.Response(done), load(computing, computing, done))
        assertEquals(3, asked.size)
        assertEquals("derselbe Abruf, damit die Anlage ihre laufende Rechnung erkennt", 1, asked.map { it.path }.toSet().size)
    }

    private fun computing(retryAfter: Any?) =
        LinkResponse(202, jsonOf("ok" to false, "error" to "computing", "retryAfterS" to retryAfter))

    /** Pause zwischen zwei Versuchen, wenn die erste Antwort `first` ist und `took` ms braucht. */
    private suspend fun gap(first: LinkResponse, took: Long = 120_000): Long {
        asked.clear()
        clock = 0
        load(first, done, took = took)
        assertEquals(2, asked.size)
        return asked[1].at - asked[0].at - took
    }

    @Test
    fun thePauseIsWhatThePlantAsksFor() = runTest { assertEquals(10_000L, gap(computing(10))) }

    @Test
    fun thePauseStaysBetweenTwoAndThirtySeconds() = runTest {
        for ((field, expected) in listOf<Pair<Any?, Long>>(9999 to 30_000, 0 to 2000, -5 to 2000, "bald" to 2000, null to 2000)) {
            assertEquals("$field", expected, gap(computing(field)))
        }
    }

    @Test
    fun withoutTheFieldThePauseIsTwoSeconds() = runTest { assertEquals(2000L, gap(computing)) }

    /** Antwortet eine Anlage sofort mit 202, darf die App sie nicht im 2-s-Takt befragen (60 Anfragen je Minute). */
    @Test
    fun aQuickAnswerIsNotAskedAgainForTenSeconds() = runTest {
        for ((answer, expected) in listOf(computing to 10_000L, computing(2) to 10_000L, computing(20) to 20_000L)) {
            assertEquals(expected, gap(answer, took = 0))
        }
        assertEquals(2000L, gap(computing, took = 5000))
    }

    @Test
    fun anotherPeriodDuringThePauseAsksNoMore() = runTest {
        var shown = true
        val outcome = HistoryFetch.load(
            path, now = { clock }, pause = { clock += it; shown = false }, wanted = { shown },
        ) { path, timeout ->
            asked += Asked(path, timeout, clock)
            computing(10)
        }
        assertEquals(HistoryFetch.Outcome.Abandoned, outcome)
        assertEquals(1, asked.size)
    }

    @Test
    fun anotherPeriodEndsTheRepetition() = runTest {
        var shown = true
        val outcome = load(computing, wanted = { shown.also { if (asked.size == 2) shown = false } })
        assertEquals(HistoryFetch.Outcome.Abandoned, outcome)
        assertTrue("${asked.size}", asked.size in 2..3)
    }

    /** Anders als auf iOS wird der Abbruch nicht geschluckt: Er geht wie in Coroutinen üblich weiter. */
    @Test
    fun cancellingTheTaskEndsTheRepetition() = runTest {
        try {
            HistoryFetch.load(path, now = { clock }, pause = { throw CancellationException() }) { path, timeout ->
                asked += Asked(path, timeout, clock)
                computing
            }
            fail("kein Abbruch")
        } catch (_: CancellationException) {
        }
        assertEquals(1, asked.size)
    }

    @Test
    fun givesUpAfterTenMinutes() = runTest {
        assertEquals(HistoryFetch.Outcome.StillComputing, load(computing))
        assertEquals(600_000L, clock)
        assertEquals(5, asked.size)
    }

    @Test
    fun otherAnswersAreNotRepeated() = runTest {
        for (status in listOf(200, 403, 413, 429, 500, 502, 503)) {
            asked.clear()
            val answer = LinkResponse(status, jsonOf("error" to "loopback_timeout"))
            assertEquals("$status", HistoryFetch.Outcome.Response(answer), load(answer, took = 20_000))
            assertEquals("$status", 1, asked.size)
        }
    }

    @Test
    fun aTimeoutOfTheAppIsNotRepeated() = runTest {
        try {
            load(done, took = 500_000)
            fail("keine Zeitüberschreitung")
        } catch (_: LinkException.Timeout) {
        }
        assertEquals(1, asked.size)
    }

    @Test
    fun withoutRepetitionItAsksOnce() = runTest {
        assertEquals(HistoryFetch.Outcome.StillComputing, load(computing, retry = false))
        assertEquals(1, asked.size)
    }
}
