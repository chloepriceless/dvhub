// AppModel.kt: gekoppelte Anlagen, Auswahl und Demo (wie AppModel.swift).
//
// Lebt so lange wie der Prozess, nicht wie eine Ansicht. Verbunden ist immer nur die gewählte
// Anlage, und nur im Vordergrund. Ist die Demo gewählt, ruht jede echte Verbindung.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.shared.CredentialRepository
import capital.bikinibottom.dvhub.shared.CredentialStore.Loaded
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import java.time.Instant

/** In der App: DisplayStore. */
interface Preferences : MailboxStorage {
    var selectedId: String?
    fun forget(boxId: String)
    fun saveStatus(boxId: String, boxName: String, status: LiveStatus, at: Instant)
    fun clearSnapshot()
}

/** Die eingebaute Beispielanlage. Sie hat keine Zugangsdaten und öffnet keine Verbindung. */
interface DemoPlantAccess {
    val credentials: LinkCredentials
    val dialer: PlantDialer
    val isActive: Boolean
    fun start()

    /** Verwirft die Demo mit allem, was darin geändert wurde. */
    fun end()
}

enum class StorageState {
    OK,

    /** Gerade nicht lesbar (Gerät gesperrt). Wird beim nächsten Öffnen von selbst neu versucht. */
    LOCKED,

    /** Nicht mehr entschlüsselbar. Die App erklärt es und bietet „Neu koppeln“ an. */
    DAMAGED,
}

data class AppState(
    val loaded: Boolean = false,
    val storage: StorageState = StorageState.OK,
    val systems: List<LinkCredentials> = emptyList(),
    val demo: LinkCredentials? = null,
    val selectedId: String? = null,
    /** Ein Link möchte koppeln: Die Wurzel öffnet die Ansicht. Den Code selbst hält `Pairing`. */
    val pairRequested: Boolean = false,
) {
    val entries: List<LinkCredentials> get() = systems + listOfNotNull(demo)
    val demoSelected: Boolean get() = demo != null && demo.id == selectedId
}

class AppModel(
    private val repository: CredentialRepository,
    private val preferences: Preferences,
    private val demo: DemoPlantAccess,
    private val deleteKey: (String) -> Unit,
    private val linkDialer: PlantDialer,
    private val scope: CoroutineScope,
    /** Millisekunden, die auch im Ruhezustand weiterlaufen und nicht von der Uhrzeit abhängen. */
    private val elapsed: () -> Long,
    /** Hält die App am Laufen, bis der Auftrag fertig ist (höchstens 5 s). */
    private val holdProcess: (Job) -> Unit = {},
) {
    private val mutable = MutableStateFlow(AppState(demo = demo.credentials.takeIf { demo.isActive }))
    val state: StateFlow<AppState> = mutable.asStateFlow()

    private val current get() = mutable.value
    private val controllers = HashMap<String, SystemController>()

    /** Je Anlage, über neue Kopplungen hinweg (siehe `SystemController`). */
    private val turns = HashMap<String, Mutex>()
    private var foreground = false

    val selected: SystemController? get() = current.selectedId?.let { controllers[it] }

    // ── Vordergrund und Hintergrund ─────────────────────────────────────────

    fun activate() {
        foreground = true
        if (!current.loaded || current.storage == StorageState.LOCKED) load()
        selected?.start()
    }

    fun deactivate() {
        foreground = false
        // Wartende Befehle enden mit: Nach der Rückkehr geht nichts verspätet hinaus.
        controllers.values.forEach(::release)
    }

    /**
     * Trennt und verwirft einen Befehl, der noch auf die Verbindung wartet. Ein schon übergebener
     * Not-Halt behält seine kurze Frist, so lange muss die App weiterlaufen.
     */
    private fun release(controller: SystemController) {
        controller.emergencyStop.drop()
        controller.writes.drop()
        controller.stop()?.let(holdProcess)
    }

    /** Wie `release`, aber endgültig: Diese Kopplung gibt es nicht mehr. */
    private fun retire(id: String) {
        val controller = controllers.remove(id) ?: return
        controller.emergencyStop.retire()
        release(controller)
    }

    init {
        // Widgets und Hintergrundabruf erneuern über dieselbe Stelle: ihren Stand übernehmen.
        scope.launch {
            repository.state.collect { stored ->
                if (stored is Loaded.Systems && current.storage == StorageState.OK) mirror(stored.list)
            }
        }
    }

    private fun mirror(stored: List<LinkCredentials>) {
        mutable.update { it.copy(systems = stored) }
        for (entry in stored) controllers[entry.id]?.replaceCredentials(entry)
    }

    private fun load() {
        when (val result = repository.load()) {
            is Loaded.Systems -> {
                mutable.update { it.copy(loaded = true, storage = StorageState.OK, systems = result.list) }
                current.entries.forEach(::attach)
                val remembered = preferences.selectedId
                val known = current.entries.any { it.id == remembered }
                choose(if (known) remembered else current.entries.firstOrNull()?.id)
            }
            // Die gemerkte Auswahl bleibt unangetastet. Nur eine gewählte Demo läuft auch jetzt.
            Loaded.Locked -> unreadable(StorageState.LOCKED)
            Loaded.Damaged -> unreadable(StorageState.DAMAGED)
        }
    }

    private fun unreadable(state: StorageState) {
        mutable.update { it.copy(loaded = true, storage = state) }
        val demoEntry = current.demo ?: return
        attach(demoEntry)
        if (preferences.selectedId == demoEntry.id) mutable.update { it.copy(selectedId = demoEntry.id) }
    }

    private fun attach(credentials: LinkCredentials) {
        if (credentials.id in controllers) return
        val isDemo = credentials.id == demo.credentials.id
        controllers[credentials.id] = SystemController(
            credentials,
            if (isDemo) demo.dialer else linkDialer,
            preferences,
            scope,
            elapsed,
            // Von der Demo kommt nichts in den Schlüsselspeicher.
            renew = { expected, renewed -> if (isDemo) expected else renew(expected, renewed) },
            onStatus = { status, at ->
                if (current.selectedId == credentials.id) {
                    preferences.saveStatus(credentials.id, nameOf(credentials.id), status, at)
                }
            },
            turn = turns.getOrPut(credentials.id) { Mutex() },
        )
    }

    private fun nameOf(id: String) = current.entries.firstOrNull { it.id == id }?.boxName.orEmpty()

    /**
     * Liefert, was jetzt gespeichert ist. Klappt das Speichern nicht (Gerät gesperrt), gilt der
     * alte Stand weiter. Die nächste Begrüßung bringt die Erneuerung noch einmal.
     */
    private fun renew(expected: LinkCredentials, renewed: LinkCredentials): LinkCredentials =
        when (repository.renew(expected, renewed)) {
            CredentialRepository.Renewal.SAVED -> renewed
            CredentialRepository.Renewal.OUTDATED ->
                (repository.state.value as? Loaded.Systems)?.list?.firstOrNull { it.id == expected.id } ?: expected
            CredentialRepository.Renewal.REJECTED, CredentialRepository.Renewal.UNAVAILABLE -> expected
        }

    // ── Auswahl ─────────────────────────────────────────────────────────────

    fun select(id: String) {
        if (id != current.selectedId && current.entries.any { it.id == id }) choose(id)
    }

    /** Erst die alte Verbindung trennen, dann wechseln. Ein alter Stand bleibt nirgends stehen. */
    private fun choose(id: String?) {
        if (id != current.selectedId) selected?.let(::release)
        val changed = preferences.selectedId != id
        preferences.selectedId = id
        if (changed) preferences.clearSnapshot()
        mutable.update { it.copy(selectedId = id) }
        if (foreground) selected?.start()
    }

    // ── Demo ────────────────────────────────────────────────────────────────

    fun startDemo() {
        demo.start()
        mutable.update { it.copy(demo = demo.credentials) }
        attach(demo.credentials)
        choose(demo.credentials.id)
    }

    fun endDemo() {
        val id = current.demo?.id ?: return
        val wasSelected = current.demoSelected
        retire(id)
        preferences.forget(id)
        demo.end()
        mutable.update { it.copy(demo = null) }
        if (!wasSelected) return
        if (current.storage == StorageState.OK) choose(current.systems.firstOrNull()?.id)
        else mutable.update { it.copy(selectedId = null) }
    }

    // ── Kopplung ────────────────────────────────────────────────────────────

    fun requestPairing(requested: Boolean) = mutable.update { it.copy(pairRequested = requested) }

    /**
     * Neue oder erneuerte Kopplung. Erst speichern, dann den alten Schlüssel löschen: Scheitert
     * das Speichern, bleibt die bisherige Kopplung vollständig erhalten.
     */
    fun adopt(new: LinkCredentials): Boolean {
        if (!current.loaded || current.storage != StorageState.OK) return false
        val adopted = repository.adopt(new) ?: return false
        retire(new.id)
        adopted.replaced?.keyRef?.takeIf { it != new.keyRef }?.let(deleteKey)
        mutable.update { it.copy(systems = stored(), pairRequested = false) }
        attach(new)
        choose(new.id)
        // Mit der eigenen Anlage ist die Demo erledigt; sie lässt sich jederzeit neu starten.
        endDemo()
        return true
    }

    /** Nur auf diesem Gerät. In DVhub bleibt die Kopplung, bis sie dort entfernt wird. */
    fun remove(id: String): Boolean {
        if (id == current.demo?.id) {
            endDemo()
            return true
        }
        if (current.storage != StorageState.OK) return false
        val removed = repository.remove(id) ?: return false
        retire(id)
        removed.keyRef?.let(deleteKey)
        preferences.forget(id)
        mutable.update { it.copy(systems = stored()) }
        if (current.selectedId == id) choose(current.entries.firstOrNull()?.id)
        return true
    }

    /** „Neu koppeln“, wenn die gespeicherten Anlagen nicht mehr lesbar sind. Sonst ohne Wirkung. */
    fun resetDamagedStorage() {
        if (current.storage == StorageState.DAMAGED && repository.resetDamaged()) load()
    }

    private fun stored() = (repository.state.value as? Loaded.Systems)?.list.orEmpty()
}
