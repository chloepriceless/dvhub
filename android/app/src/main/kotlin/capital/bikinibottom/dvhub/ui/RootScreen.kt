// RootScreen.kt: Wurzel mit Navigation, Demo-Band und Kopplung.
//
// Schmal: Leiste unten. Breit (Foldable, Tablet, Querformat): Leiste an der Seite. Der gewählte
// Bereich bleibt beim Drehen sowie Auf- und Zuklappen erhalten.

package capital.bikinibottom.dvhub.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationRail
import androidx.compose.material3.NavigationRailItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import capital.bikinibottom.dvhub.AppGraph
import capital.bikinibottom.dvhub.core.AppState
import capital.bikinibottom.dvhub.core.PairOffer
import capital.bikinibottom.dvhub.core.PairState
import capital.bikinibottom.dvhub.core.StorageState
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.ui.dashboard.DashboardScreen
import capital.bikinibottom.dvhub.ui.design.Appearance
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.DvhubTheme
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.more.AppearanceScreen
import capital.bikinibottom.dvhub.ui.more.ControlScreen
import capital.bikinibottom.dvhub.ui.more.MoreScreen
import capital.bikinibottom.dvhub.ui.more.SystemsScreen
import capital.bikinibottom.dvhub.ui.pair.PairActions
import capital.bikinibottom.dvhub.ui.pair.PairScreen
import capital.bikinibottom.dvhub.ui.pair.SecureWindow
import kotlinx.coroutines.delay

class RootActions(
    val pair: () -> Unit,
    val openLockSettings: () -> Unit,
    /** Bestätigung am Gerät (Fingerabdruck, Gesicht oder Gerätesperre). */
    val confirm: suspend (reason: String) -> Boolean,
)

/** Bereiche der App. `top`: eigener Eintrag in der Navigation, sonst unter „Mehr“. */
enum class Area(val icon: ImageVector, val top: Boolean = false) {
    DASHBOARD(Symbols.Dashboard, top = true),
    MORE(Symbols.More, top = true),
    CONTROL(Symbols.Stop),
    SYSTEMS(Symbols.Plants),
    APPEARANCE(Symbols.Palette),
    PAIR(Symbols.Camera);

    val title: String
        get() = when (this) {
            DASHBOARD -> tr("Leitstand")
            MORE -> tr("Mehr")
            CONTROL -> tr("Steuern")
            SYSTEMS -> tr("Anlagen")
            APPEARANCE -> tr("Darstellung")
            PAIR -> tr("Anlage koppeln")
        }
}

@Composable
fun RootScreen(graph: AppGraph, actions: RootActions) {
    val app by graph.model.state.collectAsStateWithLifecycle()
    val pairState by graph.pairing.state.collectAsStateWithLifecycle()
    var appearance by rememberSaveable { mutableStateOf(graph.display.appearance) }

    DvhubTheme(Appearance.entries.firstOrNull { it.name.equals(appearance, true) } ?: Appearance.SYSTEM) {
        val offer by graph.pairing.offer.collectAsStateWithLifecycle()
        val pairActions = PairActions(
            recognize = graph.pairing::recognize,
            discard = graph.pairing::discard,
            start = actions.pair,
            openLockSettings = actions.openLockSettings,
            acceptWeakKey = graph.pairing::acceptWeakKey,
        )
        when {
            // Erst nach dem Lesen etwas zeigen, sonst blitzt der Startbildschirm auf.
            !app.loaded -> Box(Modifier.fillMaxSize().background(Brand.colors.bg0))
            app.selectedId == null -> Onboarding(app, pairState, offer, pairActions, graph)
            else -> MainShell(graph, app, pairState, offer, actions, pairActions, appearance) { choice ->
                appearance = choice
                graph.display.appearance = choice
            }
        }
    }
}

@Composable
private fun Onboarding(
    app: AppState,
    pairState: PairState,
    offer: PairOffer?,
    actions: PairActions,
    graph: AppGraph,
) {
    var resetting by rememberSaveable { mutableStateOf(false) }
    Scaffold(containerColor = Brand.colors.bg0) { padding ->
        when (app.storage) {
            StorageState.OK -> {
                SecureWindow()
                PairScreen(pairState, offer, padding, actions.copy(showDemo = graph.model::startDemo))
            }
            StorageState.LOCKED -> AuroraPage(padding) {
                NoticeBanner(
                    tr(
                        "Deine Anlagen sind gerade nicht lesbar, vermutlich war das Gerät gesperrt. Sie sind noch " +
                            "da. Tippe auf „Erneut versuchen“ oder öffne die App noch einmal.",
                    ),
                    icon = Symbols.Lock,
                ) { TextButton(graph.model::activate) { Text(tr("Erneut versuchen")) } }
            }
            StorageState.DAMAGED -> AuroraPage(padding) {
                NoticeBanner(
                    tr(
                        "Die gespeicherten Zugangsdaten lassen sich nicht mehr öffnen. Das kann passieren, wenn " +
                            "die Bildschirmsperre entfernt oder das Gerät zurückgesetzt wurde. An deiner Anlage " +
                            "ist nichts passiert. Kopple sie einfach neu.",
                    ),
                    icon = Symbols.Warning,
                ) { TextButton({ resetting = true }, Modifier.testTag("repair")) { Text(tr("Neu koppeln")) } }
            }
        }
    }
    if (resetting) {
        ConfirmDialog(
            title = tr("Neu koppeln?"),
            text = tr("Die nicht mehr lesbaren Zugangsdaten werden von diesem Gerät gelöscht."),
            confirm = tr("Löschen und neu koppeln"),
            onConfirm = graph.model::resetDamagedStorage,
            onClose = { resetting = false },
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun MainShell(
    graph: AppGraph,
    app: AppState,
    pairState: PairState,
    offer: PairOffer?,
    actions: RootActions,
    pairActions: PairActions,
    appearance: String,
    onAppearance: (String) -> Unit,
) {
    val controller = graph.model.selected ?: return
    val plant by controller.state.collectAsStateWithLifecycle()
    var area by rememberSaveable { mutableStateOf(Area.DASHBOARD) }
    val back = { area = if (area.top) Area.DASHBOARD else Area.MORE }
    BackHandler(area != Area.DASHBOARD, back)

    LaunchedEffect(app.pairRequested) {
        if (app.pairRequested) {
            area = Area.PAIR
            graph.model.requestPairing(false)
        }
    }
    LaunchedEffect(pairState) {
        if (area == Area.PAIR && pairState is PairState.Done) {
            delay(1_200)
            area = Area.DASHBOARD
        }
    }
    val openPairing = {
        graph.pairing.discard()
        area = Area.PAIR
    }

    BoxWithConstraints(Modifier.fillMaxSize().background(Brand.colors.bg0)) {
        val rail = maxWidth >= 600.dp
        Row(Modifier.fillMaxSize()) {
            if (rail) Rail(area) { area = it }
            Scaffold(
                Modifier.weight(1f),
                containerColor = Color.Transparent,
                topBar = {
                    Column(Modifier.background(Brand.colors.bg1)) {
                        TopAppBar(
                            title = {
                                Text(
                                    if (area == Area.DASHBOARD) plant.credentials.boxName else area.title,
                                    fontWeight = FontWeight.Bold,
                                )
                            },
                            navigationIcon = {
                                if (!area.top) IconButton(back) { Icon(Symbols.Back, tr("Zurück")) }
                            },
                            colors = TopAppBarDefaults.topAppBarColors(containerColor = Color.Transparent),
                        )
                        if (app.demoSelected) DemoStrip(graph.model::endDemo, openPairing)
                    }
                },
                bottomBar = { if (!rail) Bar(area) { area = it } },
            ) { padding ->
                when (area) {
                    Area.DASHBOARD -> DashboardScreen(plant, padding, onRepair = openPairing)
                    Area.MORE -> MoreScreen(padding) { area = it }
                    Area.CONTROL -> ControlScreen(controller, plant, padding, actions.confirm)
                    Area.SYSTEMS -> SystemsScreen(app, plant, graph.model, padding, openPairing)
                    Area.APPEARANCE -> AppearanceScreen(padding, appearance, onAppearance)
                    Area.PAIR -> {
                        SecureWindow()
                        PairScreen(pairState, offer, padding, pairActions)
                    }
                }
            }
        }
    }
    // Ansicht verlassen: Ein wartender Code wird samt Geheimnis verworfen. Ein Link ist davon
    // ausgenommen, er öffnet die Ansicht gerade erst.
    LaunchedEffect(area) { if (area != Area.PAIR && !app.pairRequested) graph.pairing.leave() }
}

private val tabs = Area.entries.filter { it.top }

private fun selected(tab: Area, area: Area) = tab == area || (tab == Area.MORE && !area.top)

@Composable
private fun Bar(area: Area, open: (Area) -> Unit) {
    NavigationBar(containerColor = Brand.colors.bg1) {
        for (tab in tabs) NavItem(tab, selected(tab, area)) { open(tab) }
    }
}

@Composable
private fun RowScope.NavItem(tab: Area, selected: Boolean, onClick: () -> Unit) {
    NavigationBarItem(
        selected, onClick, { Icon(tab.icon, null) },
        Modifier.testTag("tab.${tab.name.lowercase()}"), label = { Text(tab.title) },
    )
}

@Composable
private fun Rail(area: Area, open: (Area) -> Unit) {
    NavigationRail(containerColor = Brand.colors.bg1) {
        Column(
            Modifier.verticalScroll(rememberScrollState()).padding(vertical = 8.dp),
            Arrangement.spacedBy(8.dp),
        ) {
            for (tab in tabs) {
                NavigationRailItem(
                    selected(tab, area), { open(tab) }, { Icon(tab.icon, null) },
                    Modifier.testTag("tab.${tab.name.lowercase()}"), label = { Text(tab.title) },
                )
            }
        }
    }
}

/** Band auf jeder Seite, solange die Demo gewählt ist. Es bleibt beim Rollen stehen. */
@Composable
private fun DemoStrip(end: () -> Unit, pair: () -> Unit) {
    var info by rememberSaveable { mutableStateOf(false) }
    val c = Brand.colors
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(onClickLabel = tr("Demo erklären oder beenden"), role = Role.Button) { info = true }
            .background(c.violet.copy(alpha = 0.16f))
            .heightIn(min = 48.dp)
            .padding(horizontal = 16.dp, vertical = 6.dp)
            .semantics(mergeDescendants = true) {}
            .testTag("demoStrip"),
        Arrangement.spacedBy(10.dp),
        Alignment.CenterVertically,
    ) {
        Text(
            "DEMO",
            Modifier
                .background(Brand.aurora, RoundedCornerShape(50))
                .padding(horizontal = 8.dp, vertical = 2.dp)
                .semantics { contentDescription = "Demo" },
            color = Color(0xFF030610),
            style = MaterialTheme.typography.labelSmall,
            fontWeight = FontWeight.ExtraBold,
        )
        Text(
            tr("Beispielanlage · nichts wird geschaltet"),
            color = c.text,
            style = MaterialTheme.typography.labelMedium,
            fontWeight = FontWeight.SemiBold,
        )
    }
    if (info) {
        AlertDialog(
            onDismissRequest = { info = false },
            title = { Text(tr("Demo")) },
            text = {
                Text(
                    tr(
                        "Alle Werte stammen von einer Beispielanlage in der App. Es gibt keine Verbindung nach " +
                            "außen. Beendest du die Demo, verschwindet sie mit allem, was du darin geändert hast. " +
                            "Unter „Anlagen“ lässt sie sich jederzeit wieder starten.",
                    ),
                )
            },
            confirmButton = {
                TextButton({ info = false; end() }, Modifier.testTag("demoEnd")) { Text(tr("Demo beenden")) }
            },
            dismissButton = { TextButton({ info = false; pair() }) { Text(tr("Anlage koppeln")) } },
        )
    }
}

/** Rückfrage mit genau einer Aktion. */
@Composable
fun ConfirmDialog(
    title: String,
    text: String,
    confirm: String,
    onConfirm: () -> Unit,
    onClose: () -> Unit,
    destructive: Boolean = true,
) {
    AlertDialog(
        onDismissRequest = onClose,
        title = { Text(title) },
        text = { Text(text) },
        confirmButton = {
            TextButton({ onClose(); onConfirm() }, Modifier.testTag("confirm")) {
                Text(confirm, color = if (destructive) Brand.colors.red else Brand.colors.blue)
            }
        },
        dismissButton = { TextButton(onClose, Modifier.testTag("cancel")) { Text(tr("Abbrechen")) } },
    )
}
