// PlantDialer.kt: wie eine Verbindung zur Anlage entsteht. Nur hier unterscheiden sich
// gekoppelte Anlage und Demo; alles darüber nutzt denselben Code.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.DeviceConnection
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.LinkSigner
import capital.bikinibottom.dvhub.link.PlantConnection

fun interface Connect {
    suspend operator fun invoke(route: LinkRoute): PlantConnection
}

interface PlantDialer {
    /** Änderungen bestätigt man am Gerät (Fingerabdruck, Gesicht oder Gerätesperre). */
    val confirmsOnDevice: Boolean

    /** Wege in der Reihenfolge, in der sie versucht werden. */
    fun routes(credentials: LinkCredentials): List<LinkRoute>

    /** Prüft, was zum Verbinden nötig ist (Geräteschlüssel), bevor ein Weg versucht wird. */
    fun prepare(credentials: LinkCredentials): Connect
}

/** Gekoppelte Anlage: Heimnetz zuerst (2,5 s), dann das Relay (8 s). */
class LinkDialer(private val loadSigner: (keyRef: String) -> LinkSigner) : PlantDialer {
    override val confirmsOnDevice = true

    override fun routes(credentials: LinkCredentials) = credentials.routes

    override fun prepare(credentials: LinkCredentials): Connect {
        val signer = loadSigner(credentials.keyRef ?: throw LinkException.KeyUnavailable("fehlt"))
        return Connect { route ->
            val timeout = if (route.kind == LinkRoute.Kind.LAN) 2_500L else 8_000L
            DeviceConnection.connect(credentials, signer, route, timeout)
        }
    }
}
