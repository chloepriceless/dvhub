package capital.bikinibottom.dvhub

import capital.bikinibottom.dvhub.link.LinkEvent
import capital.bikinibottom.dvhub.link.PlantConnection
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.map
import kotlinx.serialization.json.JsonObject

/** Demo-Verbindung für Bilder und Tests: Im Not-Halt sind Geräte noch nicht zurückgesetzt (Form wie halt_retry.rs). */
class OpenReleaseDemo(inner: PlantConnection) : PlantConnection by inner {
    override val events: Flow<LinkEvent> = inner.events.map { event ->
        val status = (event as? LinkEvent.Live)?.status as? JsonObject
        if (status == null || status["emergencyStop"].bool != true) event
        else event.copy(status = JsonObject(status + ("emergencyStopRelease" to release)))
    }

    private companion object {
        val release = jsonOf(
            "open" to true,
            "devices" to listOf(
                jsonOf(
                    "device" to "gridSetpointW", "label" to "Akku (Netz-Sollwert am Wechselrichter)", "kind" to "Akku",
                    "state" to "failed", "attempts" to 5, "maxAttempts" to 5, "error" to "timeout", "outcome" to "notDelivered",
                ),
                jsonOf(
                    "device" to "wallbox", "label" to "Wallbox", "kind" to "Wallbox", "state" to "failed", "attempts" to 5,
                    "maxAttempts" to 5, "error" to "nicht feststellbar", "outcome" to "unknown",
                ),
                jsonOf("device" to "heater", "label" to "Heizstab", "kind" to "Heizstab", "state" to "released"),
            ),
        )
    }
}
