package capital.bikinibottom.dvhub.ui

import capital.bikinibottom.dvhub.plant.HistoryAnswer
import capital.bikinibottom.dvhub.plant.HistoryPeriod
import capital.bikinibottom.dvhub.plant.HistoryPeriod.MONTH
import capital.bikinibottom.dvhub.plant.HistoryPeriod.WEEK
import capital.bikinibottom.dvhub.ui.history.HistoryLoader
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Test
import java.time.LocalDate

/** Gegenprüfung Runde 2, R2-2-4: Blättern fragt nur den Zeitraum ab, bei dem man stehen bleibt. */
@OptIn(ExperimentalCoroutinesApi::class)
class HistoryLoaderTest {
    private val day = LocalDate.of(2026, 12, 1)

    @Test
    fun quickBrowsingAsksOnlyForThePeriodOneStaysOn() = runTest {
        val asked = mutableListOf<Pair<HistoryPeriod, LocalDate>>()
        val loader = HistoryLoader { p, d -> asked += p to d; awaitCancellation() } // die Anlage antwortet nicht
        val selection = MutableStateFlow(MONTH to day)
        // Wie der Bildschirm: Eine neue Auswahl bricht den laufenden Abruf ab.
        backgroundScope.launch { selection.collectLatest { (p, d) -> loader.load(p, d) } }
        runCurrent()
        assertEquals("erstes Öffnen fragt sofort", listOf(MONTH to day), asked)

        repeat(4) { i -> // viermal „Zurück“ im Abstand von 60 ms
            selection.value = MONTH to day.minusMonths(i + 1L)
            advanceTimeBy(60)
        }
        advanceTimeBy(1_000)
        assertEquals(listOf(MONTH to day, MONTH to day.minusMonths(4)), asked)
    }

    @Test
    fun reloadAndReconnectAskAtOnceOnlyAChangeWaits() = runTest {
        val asked = mutableListOf<Pair<HistoryPeriod, LocalDate>>()
        val loader = HistoryLoader { p, d -> asked += p to d; HistoryAnswer.ProRequired }
        loader.load(MONTH, day) // erstes Öffnen
        loader.load(MONTH, day) // neu laden, Verbindung wieder da, Fünf-Minuten-Takt: dieselbe Auswahl
        assertEquals(0L, currentTime)
        loader.load(WEEK, day)  // anderer Zeitraum
        assertEquals(HistoryLoader.SETTLE_MS, currentTime)
        loader.load(WEEK, day.minusWeeks(1)) // anderes Datum
        assertEquals(2 * HistoryLoader.SETTLE_MS, currentTime)
        assertEquals(listOf(MONTH to day, MONTH to day, WEEK to day, WEEK to day.minusWeeks(1)), asked)
    }
}
