// HaltRelease.kt: Not-Halt, welche Geräte DVhub noch nicht zurückgesetzt hat. Wie HaltRelease.swift.
//
// Quelle: Kurzstatus `emergencyStopRelease` (ab DVhub 1.1, crates/dvhub-kern/src/halt_retry.rs).
// Er kommt nur, solange etwas offen ist oder der erste Durchgang läuft. Wortlaut nach ui-1.1/nothalt.js.

package capital.bikinibottom.dvhub.link

import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

data class HaltRelease(
    val devices: List<Device>,
    /** Der erste Durchgang läuft noch. */
    val pending: Boolean,
) {
    sealed interface State {
        data object Running : State
        data object Released : State

        /** Nicht zurückgesetzt; DVhub versucht es weiter. */
        data class Retrying(val attempt: Int?, val of: Int?) : State

        /** Nicht zurückgesetzt; DVhub versucht es nicht weiter. So zählt auch ein Zustand, den die App nicht kennt. */
        data object Failed : State
    }

    enum class Outcome(val id: String) { ACCEPTED("accepted"), UNKNOWN("unknown"), NOT_DELIVERED("notDelivered") }

    data class Device(
        /** Name aus der Box: „Akku (Netz-Sollwert am Wechselrichter)“. */
        val name: String,
        /** Kurz: „Akku“. */
        val kind: String,
        val state: State,
        val outcome: Outcome?,
    ) {
        val isOpen: Boolean get() = state != State.Running && state != State.Released

        /** Befehl angenommen oder Wirkung nicht feststellbar: etwas anderes als „nicht zurückgesetzt“. */
        val isUnproven: Boolean get() = isOpen && (outcome == Outcome.ACCEPTED || outcome == Outcome.UNKNOWN)

        val text: String
            get() {
                if (state == State.Running) return tr("wird zurückgesetzt")
                if (state == State.Released) return tr("zurückgesetzt")
                val what = when (outcome) {
                    Outcome.ACCEPTED -> tr("Abschaltbefehl angenommen, vom Gerät nicht bestätigt")
                    Outcome.UNKNOWN -> tr("nicht feststellbar, ob zurückgesetzt")
                    Outcome.NOT_DELIVERED -> tr("nicht zurückgesetzt, Befehl kam nicht an")
                    null -> tr("nicht zurückgesetzt")
                }
                val then = when {
                    state is State.Retrying && state.attempt != null && state.of != null ->
                        tr("Versuch %@ von %@", state.attempt, state.of)
                    state is State.Retrying -> tr("DVhub versucht es weiter")
                    isUnproven -> null
                    else -> tr("aufgegeben")
                }
                return listOfNotNull(what, then).joinToString(" · ")
            }
    }

    val open: List<Device> get() = devices.filter { it.isOpen }
    val isRetrying: Boolean get() = open.any { it.state is State.Retrying }

    /** Für den Statussatz: „Akku und Wallbox nicht zurückgesetzt …“. */
    val headline: String
        get() {
            val failed = open.filterNot { it.isUnproven }
            return when {
                failed.isNotEmpty() -> tr("%@ nicht zurückgesetzt, bitte am Gerät abschalten", kinds(failed))
                open.isNotEmpty() -> tr("%@: nicht feststellbar, ob zurückgesetzt, bitte am Gerät prüfen", kinds(open))
                else -> tr("DVhub setzt die Geräte gerade zurück")
            }
        }

    /** Was zu tun ist und was DVhub noch tut. */
    val advice: String
        get() {
            val open = open
            if (open.isEmpty()) return tr("Neue Vorgaben sendet DVhub nicht mehr.")
            return buildList {
                if (open.any { !it.isUnproven }) {
                    add(tr("Die letzte Vorgabe von DVhub kann dort noch wirken. Bitte am Gerät selbst abschalten."))
                }
                if (open.any { it.isUnproven }) add(tr("Bitte am Gerät prüfen, ob es wieder selbst regelt."))
                add(
                    if (isRetrying) tr("DVhub versucht es weiter, nur mit dem Abschaltbefehl.")
                    else tr("DVhub versucht es nicht weiter. Neu versuchen: Not-Halt noch einmal auslösen."),
                )
            }.joinToString(" ")
        }

    companion object {
        /** null, wenn die Box nichts Offenes meldet. */
        fun from(v: JsonElement?): HaltRelease? {
            if (v !is JsonObject) return null
            val devices = v["devices"].array.orEmpty().filterIsInstance<JsonObject>().map(::device)
            val r = HaltRelease(devices, pending = Loose.bool(v["pending"]) == true)
            // „open“ ohne lesbares Gerät: Trotzdem nie so tun, als wäre alles zurückgesetzt.
            if (r.open.isEmpty() && Loose.bool(v["open"]) == true) {
                return r.copy(devices = devices + Device(tr("Gerät"), tr("Gerät"), State.Failed, null))
            }
            return r.takeIf { it.open.isNotEmpty() || it.pending }
        }

        private fun device(d: JsonObject): Device {
            fun text(key: String) = d[key].string?.takeIf { it.isNotEmpty() }
            val kind = text("kind") ?: tr("Gerät")
            return Device(
                name = text("label") ?: text("device") ?: kind,
                kind = kind,
                state = when (d["state"].string) {
                    "running" -> State.Running
                    "released" -> State.Released
                    "retrying" -> State.Retrying(Loose.int(d["attempts"])?.coerceAtLeast(1), Loose.int(d["maxAttempts"]))
                    else -> State.Failed
                },
                outcome = Outcome.entries.firstOrNull { it.id == d["outcome"].string },
            )
        }

        private fun kinds(devices: List<Device>): String {
            val names = devices.map { it.kind }.distinct()
            return if (names.size > 1) tr("%@ und %@", names.dropLast(1).joinToString(", "), names.last())
            else names.firstOrNull() ?: tr("Gerät")
        }
    }
}
