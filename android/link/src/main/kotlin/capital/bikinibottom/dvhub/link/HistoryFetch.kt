// HistoryFetch.kt: Abruf der Historie (/api/history/summary). Wie HistoryFetch.swift.
//
// Große Zeiträume rechnet die Anlage lange (Jahr auf kleiner Hardware: Minuten). `wait` sagt ihr,
// wie lange sie die Antwort offen halten darf. Ist sie dann nicht fertig, antwortet sie mit 202 und
// rechnet weiter; derselbe Abruf bekommt später das Ergebnis dieser Rechnung. Im 202 steht mit
// `retryAfterS`, wann die App wieder fragen soll. Ältere Anlagen kennen `wait` nicht und antworten
// nach 20 s mit 502 `loopback_timeout`. Das wird nicht wiederholt, sonst finge die Anlage jedes Mal
// von vorn an.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive

object HistoryFetch {
    /** So lange darf die Anlage die Antwort offen halten. */
    private const val PLANT_WAIT_S = 120

    /** Die App wartet etwas länger, damit deren Antwort noch ankommt. */
    private const val TIMEOUT_MS = 130_000L

    /** Obergrenze über alle Versuche. */
    private const val LIMIT_MS = 600_000L

    /** Abstand zwischen zwei Versuchen (`retryAfterS` der Anlage, in diesen Grenzen). */
    private const val GAP_MIN_MS = 2_000L
    private const val GAP_MAX_MS = 30_000L

    /** Kommt ein 202 schneller, mindestens so lange warten: Die Anlage lässt je Handy nur 60 Anfragen je Minute zu. */
    private const val QUICK_ANSWER_MS = 5_000L
    private const val GAP_AFTER_QUICK_ANSWER_MS = 10_000L

    sealed interface Outcome {
        data class Response(val response: LinkResponse) : Outcome

        /** Die Anlage rechnet noch (202) und die App fragt nicht weiter. */
        data object StillComputing : Outcome

        /** Der Zeitraum wird nicht mehr angezeigt. */
        data object Abandoned : Outcome
    }

    /** `view`: day, week, month oder year. `date`: YYYY-MM-DD. */
    fun path(view: String, date: String): String =
        "/api/history/summary?view=$view&date=$date&lean=1&wait=$PLANT_WAIT_S"

    /** Pause nach einem 202, das `tookMs` gebraucht hat. */
    private fun gap(response: LinkResponse, tookMs: Long): Long {
        val asked = response.body["retryAfterS"].double?.times(1000)?.toLong() ?: GAP_MIN_MS
        val gap = asked.coerceIn(GAP_MIN_MS, GAP_MAX_MS)
        return if (tookMs < QUICK_ANSWER_MS) maxOf(gap, GAP_AFTER_QUICK_ANSWER_MS) else gap
    }

    /**
     * `retry`: bei 202 erneut fragen, solange `wanted` gilt und die Obergrenze nicht erreicht ist.
     * `now` und `pause` zählen Millisekunden. `request` bekommt Pfad und Zeitgrenze.
     */
    suspend fun load(
        path: String,
        retry: Boolean = true,
        now: () -> Long = { System.nanoTime() / 1_000_000 },
        pause: suspend (Long) -> Unit = { delay(it) },
        wanted: () -> Boolean = { true },
        request: suspend (String, Long) -> LinkResponse,
    ): Outcome {
        val end = now() + LIMIT_MS
        var computing = false
        while (true) {
            val sent = now()
            val left = end - sent
            if (computing && left <= 0) return Outcome.StillComputing
            val response = try {
                request(path, minOf(TIMEOUT_MS, left))
            } catch (e: LinkException.Timeout) {
                // Nur durch die Obergrenze gekürzt: Die Anlage hat eben noch gerechnet.
                if (computing && left < TIMEOUT_MS) return Outcome.StillComputing
                throw e
            }
            if (response.status != 202) return Outcome.Response(response)
            if (!retry) return Outcome.StillComputing
            computing = true
            currentCoroutineContext().ensureActive()
            if (!wanted()) return Outcome.Abandoned
            pause(minOf(gap(response, now() - sent), maxOf(0, end - now())))
            currentCoroutineContext().ensureActive()
            if (!wanted()) return Outcome.Abandoned
        }
    }
}
