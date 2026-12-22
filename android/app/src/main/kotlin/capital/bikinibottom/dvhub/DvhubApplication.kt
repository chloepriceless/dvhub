package capital.bikinibottom.dvhub

import android.app.Application
import android.content.Context
import android.os.SystemClock
import capital.bikinibottom.dvhub.core.AppModel
import capital.bikinibottom.dvhub.core.Connect
import capital.bikinibottom.dvhub.core.DemoPlantAccess
import capital.bikinibottom.dvhub.core.DemoOnline
import capital.bikinibottom.dvhub.core.FileOnlineCache
import capital.bikinibottom.dvhub.core.LinkDialer
import capital.bikinibottom.dvhub.core.LiveOnline
import capital.bikinibottom.dvhub.core.MarketStore
import capital.bikinibottom.dvhub.core.NewsBookmarks
import capital.bikinibottom.dvhub.core.NewsStore
import capital.bikinibottom.dvhub.core.OnlineSource
import capital.bikinibottom.dvhub.core.Pairing
import capital.bikinibottom.dvhub.core.PairingKeys
import capital.bikinibottom.dvhub.core.PlantDialer
import capital.bikinibottom.dvhub.core.Preferences
import capital.bikinibottom.dvhub.core.ProcessHold
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.MailboxState
import capital.bikinibottom.dvhub.link.decodeJsonOrNull
import capital.bikinibottom.dvhub.link.encoded
import capital.bikinibottom.dvhub.link.pairDevice
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.demo.DemoBox
import capital.bikinibottom.dvhub.plant.demo.DemoConnection
import capital.bikinibottom.dvhub.plant.demo.DemoMarket
import capital.bikinibottom.dvhub.plant.demo.DemoState
import capital.bikinibottom.dvhub.plant.demo.demoCredentials
import capital.bikinibottom.dvhub.shared.CredentialRepository
import capital.bikinibottom.dvhub.shared.CredentialStore
import capital.bikinibottom.dvhub.shared.DeviceKeys
import capital.bikinibottom.dvhub.shared.DisplayStore
import capital.bikinibottom.dvhub.shared.PlantSnapshot
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import java.time.Duration
import java.time.Instant
import java.time.ZoneId

class DvhubApplication : Application() {
    /** Ein Exemplar je Prozess, auch für Widgets und Hintergrundabruf. */
    val graph: AppGraph by lazy { AppGraph(this) }
}

class AppGraph(context: Context) {
    val display = DisplayStore(context)
    val keys = DeviceKeys(context)
    val repository = CredentialRepository(CredentialStore(context))
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    val demo = Demo(display)

    val model = AppModel(
        repository, StoredPreferences(display), demo, keys::delete, LinkDialer(keys::load), scope,
        SystemClock::elapsedRealtime, holdProcess = { ProcessHold.until(context, it) },
    )

    private val onlineCache = FileOnlineCache(context.cacheDir)
    val market = MarketStore(onlineCache)
    val news = NewsStore(
        onlineCache,
        object : NewsBookmarks {
            override fun load(source: String) = display.newsSeen(source)
            override fun save(source: String, at: Instant) = display.saveNewsSeen(source, at)
        },
    )

    init {
        // Markt und Nachrichten folgen der Auswahl: in der Demo Beispielwerte ohne Netz, sonst dvhub.online.
        scope.launch {
            model.state.map { if (it.demoSelected) "demo" else it.selectedId?.let { "live" } }.distinctUntilChanged().collect {
                val source = when (it) {
                    "demo" -> demo.online()
                    "live" -> LiveOnline()
                    else -> null
                }
                market.use(source)
                news.use(source)
            }
        }
    }

    val pairing = Pairing(
        keys = object : PairingKeys {
            override val hasScreenLock get() = keys.hasScreenLock
            override fun create(): PairingKeys.Key {
                val key = keys.create()
                val protection = keys.protection(key.keyRef)
                val hardware = protection == DeviceKeys.Protection.STRONGBOX ||
                    protection == DeviceKeys.Protection.TRUSTED_ENVIRONMENT
                return PairingKeys.Key(key.signer, key.keyRef, hardware)
            }
            override fun delete(ref: String) = keys.delete(ref)
        },
        pair = { payload, signer, onWait ->
            pairDevice(payload, signer, android.os.Build.MODEL, android.os.Build.MODEL, onWait = onWait)
        },
        adopt = model::adopt,
        scope = scope,
        elapsed = SystemClock::elapsedRealtime,
    )
}

private class StoredPreferences(private val display: DisplayStore) : Preferences {
    override var selectedId by display::selectedId
    override fun load(boxId: String): MailboxState = display.mailbox(boxId)
    override fun save(boxId: String, state: MailboxState) = display.saveMailbox(boxId, state)
    override fun forget(boxId: String) = display.forget(boxId)
    override fun clearSnapshot() = display.clearSnapshot()
    override fun saveStatus(boxId: String, boxName: String, status: LiveStatus, at: Instant) {
        display.saveSnapshot(PlantSnapshot(status, at, boxName, boxId))
    }
}

/** Die Demo-Anlage der App. Ihr bedienter Zustand liegt im Anzeigespeicher, sie hat keine Schlüssel. */
class Demo(private val display: DisplayStore) : DemoPlantAccess {
    /** Nur für Screenshots und Tests im Debug-Build: verstellt die Uhr der Demo. */
    @Volatile
    var shift: Duration = Duration.ZERO
        set(value) {
            field = if (BuildConfig.DEBUG) value else Duration.ZERO
        }

    /** Nur Debug-Build: Im Not-Halt bleiben Geräte offen. Das zeigt die Beispielanlage sonst nie. */
    @Volatile
    var openRelease = false

    private val lock = Any()
    private var box: DemoBox? = null

    private fun now(): Instant = Instant.now().plus(shift)

    override val credentials = demoCredentials(tr("Demo-Anlage"))

    override val isActive get() = display.demoState != null

    override fun start() {
        box()
    }

    /** Eine alte Verbindung darf eine beendete Demo nicht wieder anlegen: Prüfen und Speichern unter einer Sperre. */
    override fun end() = synchronized(lock) {
        box = null
        display.demoState = null
        display.saveNewsSeen("demo", null)
    }

    /** Preise und Beispielmeldungen, die zur Beispielanlage passen. */
    fun online(): OnlineSource = DemoOnline(DemoMarket(box().world), ::now)

    private fun box(): DemoBox = synchronized(lock) {
        box ?: run {
            val state = DemoState.fromJson(display.demoState?.let(::decodeJsonOrNull)) ?: DemoState(now())
            display.demoState = state.toJson().encoded()
            lateinit var created: DemoBox
            created = DemoBox(state, ZoneId.systemDefault(), ::now) { changed ->
                synchronized(lock) { if (box === created) display.demoState = changed.toJson().encoded() }
            }
            created.also { box = it }
        }
    }

    override val dialer = object : PlantDialer {
        override val confirmsOnDevice = false
        override fun routes(credentials: LinkCredentials) = listOf(LinkRoute("demo://anlage", LinkRoute.Kind.DEMO))
        override fun prepare(credentials: LinkCredentials) = Connect {
            val demo = DemoConnection(box(), credentials.boxName)
            if (BuildConfig.DEBUG && openRelease) OpenReleaseDemo(demo) else demo
        }
    }
}
