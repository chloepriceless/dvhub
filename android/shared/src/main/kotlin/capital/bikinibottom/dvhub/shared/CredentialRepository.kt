// CredentialRepository.kt: die einzige Stelle, die gespeicherte Anlagen ändert.
//
// App, Widgets, Hintergrundabruf und Kurzbefehle laufen im selben Prozess (kein android:process
// im Manifest) und benutzen dieselbe Instanz. Jede Änderung liest unter einer Sperre den
// gespeicherten Stand neu, prüft ihn und schreibt ihn als Ganzes (AtomicFile). Endet der Prozess
// mittendrin, gilt der alte Stand. Dessen Ticket bleibt gültig, die Box stellt bei jeder Sitzung
// ein neues für 365 Tage aus.

package capital.bikinibottom.dvhub.shared

import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.verifyTicket
import capital.bikinibottom.dvhub.shared.CredentialStore.Loaded
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Verschlüsselte Ablage (in der App: CredentialStore). */
interface SealedStorage {
    fun load(): Loaded

    /** Alles oder nichts. */
    fun save(list: List<LinkCredentials>): Boolean
    fun reset()
}

class CredentialRepository(private val storage: SealedStorage) {
    enum class Renewal {
        SAVED,

        /** Inzwischen entkoppelt, neu gekoppelt oder anderswo erneuert: nichts gespeichert. */
        OUTDATED,

        /** Passt nicht zu dieser Kopplung (andere Kennung, anderer Schlüssel, ungültiges Ticket). */
        REJECTED,

        /** Gerade nicht les- oder schreibbar (z. B. Gerät gesperrt): später wiederholen. */
        UNAVAILABLE,
    }

    private val lock = Any()
    private val mutable = MutableStateFlow<Loaded?>(null)

    /** Zuletzt gelesener oder geschriebener Stand, null vor dem ersten `load`. */
    val state: StateFlow<Loaded?> = mutable.asStateFlow()

    fun load(): Loaded = synchronized(lock) { storage.load().also { mutable.value = it } }

    private fun stored(): List<LinkCredentials>? = (storage.load() as? Loaded.Systems)?.list

    private fun write(list: List<LinkCredentials>): Boolean {
        if (!storage.save(list)) return false
        mutable.value = Loaded.Systems(list)
        return true
    }

    /**
     * Übernimmt, was die Box in der verschlüsselten Begrüßung erneuert hat (Ticket, Relay-Adresse,
     * Rechte, Name). `expected` ist der Stand, mit dem verbunden wurde: Nur wenn er noch genauso
     * gespeichert ist, wird geschrieben. Eine entkoppelte Anlage taucht so nie wieder auf.
     */
    fun renew(expected: LinkCredentials, renewed: LinkCredentials): Renewal = synchronized(lock) {
        val samePairing = expected.boxId == renewed.boxId && expected.boxPub == renewed.boxPub &&
            expected.devId == renewed.devId && expected.keyRef == renewed.keyRef &&
            expected.mailboxKey == renewed.mailboxKey
        if (!samePairing) return Renewal.REJECTED
        if (expected.ticket != renewed.ticket) {
            // Ablauf hier nicht prüfen: Geht die Uhr des Geräts falsch, ginge ein gutes Ticket verloren.
            val ticket = verifyTicket(renewed.ticket, nowSeconds = 0)
            if (ticket?.boxId != renewed.boxId || ticket.devId != renewed.devId) return Renewal.REJECTED
        }
        val list = stored() ?: return Renewal.UNAVAILABLE
        if (expected !in list) {
            mutable.value = Loaded.Systems(list)
            return Renewal.OUTDATED
        }
        if (expected == renewed) return Renewal.SAVED
        if (write(list.map { if (it == expected) renewed else it })) Renewal.SAVED else Renewal.UNAVAILABLE
    }

    class Adopted(val replaced: LinkCredentials?)

    /** Neue oder erneuerte Kopplung. Null: nicht gespeichert, der bisherige Stand gilt weiter. */
    fun adopt(new: LinkCredentials): Adopted? = synchronized(lock) {
        val list = stored() ?: return null
        val old = list.firstOrNull { it.id == new.id }
        val next = if (old == null) list + new else list.map { if (it.id == new.id) new else it }
        if (write(next)) Adopted(old) else null
    }

    /** Liefert die entfernte Anlage. Null: unbekannt oder nicht gespeichert. */
    fun remove(id: String): LinkCredentials? = synchronized(lock) {
        val list = stored() ?: return null
        val old = list.firstOrNull { it.id == id } ?: return null
        if (write(list - old)) old else null
    }

    /** Nur wenn wirklich nichts mehr lesbar ist, und nur auf ausdrücklichen Wunsch. */
    fun resetDamaged(): Boolean = synchronized(lock) {
        if (storage.load() != Loaded.Damaged) return false
        storage.reset()
        load()
        true
    }
}
