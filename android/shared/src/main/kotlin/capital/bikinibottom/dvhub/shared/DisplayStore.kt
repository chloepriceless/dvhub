// DisplayStore.kt: Anzeigewerte und Einstellungen (keine Zugangsdaten, keine Schlüssel).
//
// App, Widgets und Hintergrundabruf laufen im selben Prozess und teilen sich diese Ablage.

package capital.bikinibottom.dvhub.shared

import android.content.Context
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.MailboxState
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.decodeJsonOrNull
import capital.bikinibottom.dvhub.link.double
import capital.bikinibottom.dvhub.link.encoded
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.long
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.time.Instant

/** Letzter Stand der gewählten Anlage für Widgets, Kurzbefehle und die Schnelleinstellung. */
data class PlantSnapshot(
    val boxName: String,
    /** Damit ein Stand nie der falschen Anlage zugeordnet wird. */
    val boxId: String,
    val at: Instant,
    val soc: Double? = null,
    val pvW: Double? = null,
    val loadW: Double? = null,
    val gridImportW: Double? = null,
    val gridExportW: Double? = null,
    val batteryW: Double? = null,
    val todayNetEur: Double? = null,
    val todayRevenueEur: Double? = null,
    val todayCostEur: Double? = null,
    val emergencyStop: Boolean? = null,
    val alarmsActive: Int? = null,
) {
    constructor(s: LiveStatus, at: Instant, boxName: String, boxId: String) : this(
        boxName, boxId, at, s.soc, s.pvTotalW, s.loadW, s.gridImportW, s.gridExportW, s.batteryPowerW,
        s.todayNetEur, s.todayRevenueEur, s.todayCostEur, s.emergencyStop, s.alarmsActive,
    )

    fun toJson(): JsonObject = jsonOf(
        "boxName" to boxName, "boxId" to boxId, "at" to at.toString(), "soc" to soc, "pvW" to pvW,
        "loadW" to loadW, "gridImportW" to gridImportW, "gridExportW" to gridExportW, "batteryW" to batteryW,
        "todayNetEur" to todayNetEur, "todayRevenueEur" to todayRevenueEur, "todayCostEur" to todayCostEur,
        "emergencyStop" to emergencyStop, "alarmsActive" to alarmsActive,
    )

    companion object {
        fun fromJson(v: JsonElement?): PlantSnapshot? {
            return PlantSnapshot(
                boxName = v["boxName"].string ?: return null,
                boxId = v["boxId"].string ?: return null,
                at = parseIsoInstant(v["at"].string) ?: return null,
                soc = v["soc"].double, pvW = v["pvW"].double, loadW = v["loadW"].double,
                gridImportW = v["gridImportW"].double, gridExportW = v["gridExportW"].double,
                batteryW = v["batteryW"].double, todayNetEur = v["todayNetEur"].double,
                todayRevenueEur = v["todayRevenueEur"].double, todayCostEur = v["todayCostEur"].double,
                emergencyStop = v["emergencyStop"].bool, alarmsActive = v["alarmsActive"].long?.toInt(),
            )
        }
    }
}

class DisplayStore(context: Context) {
    private val prefs = context.getSharedPreferences("display", Context.MODE_PRIVATE)

    var selectedId: String?
        get() = prefs.getString(SELECTED, null)
        set(value) = put(SELECTED, value)

    /** „system“, „light“ oder „dark“. */
    var appearance: String
        get() = prefs.getString(APPEARANCE, null) ?: "system"
        set(value) = put(APPEARANCE, value)

    /** Bedienter Zustand der Demo. Nicht vorhanden: keine Demo in der Anlagenliste. */
    var demoState: String?
        get() = prefs.getString(DEMO, null)
        set(value) = put(DEMO, value)

    /** Neueste gesehene Nachricht, je Quelle ein eigenes Lesezeichen. */
    fun newsSeen(source: String): Instant? = parseIsoInstant(prefs.getString(NEWS_SEEN + source, null))
    fun saveNewsSeen(source: String, at: Instant?) = put(NEWS_SEEN + source, at?.toString())

    fun mailbox(boxId: String): MailboxState =
        MailboxState.fromJson(prefs.getString(MAILBOX + boxId, null)?.let(::decodeJsonOrNull))

    /** `commit` statt `apply`: Quittiert wird erst, wenn der Stand wirklich gespeichert ist. */
    fun saveMailbox(boxId: String, state: MailboxState): Boolean =
        prefs.edit().putString(MAILBOX + boxId, state.toJson().encoded()).commit()

    fun forget(boxId: String) {
        prefs.edit().remove(MAILBOX + boxId).apply()
        synchronized(this) { if (snapshot()?.boxId == boxId) clearSnapshot() }
    }

    fun snapshot(): PlantSnapshot? =
        PlantSnapshot.fromJson(prefs.getString(SNAPSHOT, null)?.let(::decodeJsonOrNull))

    /**
     * Speichert den Stand, wenn er zur gewählten Anlage gehört und keinen jüngeren derselben
     * Anlage ersetzt (App und Hintergrundabruf können sich überholen).
     */
    @Synchronized
    fun saveSnapshot(s: PlantSnapshot): Boolean {
        if (s.boxId != selectedId) return false
        val old = snapshot()
        if (old != null && old.boxId == s.boxId && old.at > s.at) return false
        put(SNAPSHOT, s.toJson().encoded())
        return true
    }

    @Synchronized
    fun clearSnapshot() = put(SNAPSHOT, null)

    private fun put(key: String, value: String?) = prefs.edit().putString(key, value).apply()

    private companion object {
        const val SELECTED = "selectedSystem"
        const val APPEARANCE = "appearance"
        const val DEMO = "demo.state"
        const val SNAPSHOT = "snapshot"
        const val MAILBOX = "mailbox."
        const val NEWS_SEEN = "news.lastSeen."
    }
}
