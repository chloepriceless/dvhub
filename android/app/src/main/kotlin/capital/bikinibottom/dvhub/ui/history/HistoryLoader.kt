// HistoryLoader.kt: Holt die Historie zur Auswahl. Wie die Abfrage in HistoryView.swift.

package capital.bikinibottom.dvhub.ui.history

import capital.bikinibottom.dvhub.plant.HistoryAnswer
import capital.bikinibottom.dvhub.plant.HistoryPeriod
import kotlinx.coroutines.delay
import java.time.LocalDate

/**
 * Holt die Historie zum gewählten Zeitraum. Der Bildschirm bricht den laufenden Aufruf ab, sobald sich
 * die Auswahl ändert (LaunchedEffect).
 *
 * Beim Blättern wartet die Abfrage kurz: Die Anlage rechnet einen angefangenen Zeitraum auch dann zu
 * Ende, wenn die App nicht mehr zuhört. Ohne Pause rechnete sie jeden Monat, über den man hinwegtippt.
 * Erstes Öffnen, neu laden und Wiederverbinden fragen sofort.
 */
internal class HistoryLoader(private val fetch: suspend (HistoryPeriod, LocalDate) -> HistoryAnswer) {
    private var asked: Pair<HistoryPeriod, LocalDate>? = null

    suspend fun load(period: HistoryPeriod, date: LocalDate): HistoryAnswer {
        val browsing = asked != null && asked != period to date
        asked = period to date
        if (browsing) delay(SETTLE_MS)
        return fetch(period, date)
    }

    companion object {
        /** So lange muss die Auswahl stehen, bevor die Anlage gefragt wird. */
        const val SETTLE_MS = 500L
    }
}
