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
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.LocalTextStyle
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
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import capital.bikinibottom.dvhub.AppGraph
import capital.bikinibottom.dvhub.core.AppState
import capital.bikinibottom.dvhub.core.PairOffer
import capital.bikinibottom.dvhub.core.PairState
import capital.bikinibottom.dvhub.core.StorageState
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.ui.dashboard.ConnectionLine
import capital.bikinibottom.dvhub.ui.dashboard.DashboardScreen
import capital.bikinibottom.dvhub.ui.dashboard.DetailScreen
import capital.bikinibottom.dvhub.ui.design.Appearance
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.DvhubTheme
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.ev.EvScreen
import capital.bikinibottom.dvhub.ui.history.HistoryScreen
import capital.bikinibottom.dvhub.ui.history.HistorySelection
import capital.bikinibottom.dvhub.ui.market.MarketScreen
import capital.bikinibottom.dvhub.ui.more.AboutScreen
import capital.bikinibottom.dvhub.ui.more.AppearanceScreen
import capital.bikinibottom.dvhub.ui.more.ControlScreen
import capital.bikinibottom.dvhub.ui.more.IntegrationsScreen
import capital.bikinibottom.dvhub.ui.more.MoreScreen
import capital.bikinibottom.dvhub.ui.more.SystemScreen
import capital.bikinibottom.dvhub.ui.more.SystemsScreen
import capital.bikinibottom.dvhub.ui.news.ArticleScreen
import capital.bikinibottom.dvhub.ui.news.NewsScreen
import capital.bikinibottom.dvhub.ui.news.shareLink
import capital.bikinibottom.dvhub.ui.pair.PairActions
import capital.bikinibottom.dvhub.ui.pair.PairScreen
import capital.bikinibottom.dvhub.ui.pair.SecureWindow
import capital.bikinibottom.dvhub.ui.plan.PlanScreen
import java.time.ZoneId
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

class RootActions(
    val pair: () -> Unit,
    val openLockSettings: () -> Unit,
    /** Bestätigung am Gerät (Fingerabdruck, Gesicht oder Gerätesperre). */
    val confirm: suspend (reason: String) -> Boolean,
)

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
    val market by graph.market.state.collectAsStateWithLifecycle()
    val news by graph.news.state.collectAsStateWithLifecycle()
    var trail by rememberSaveable(stateSaver = TrailSaver) { mutableStateOf(Trail()) }
    val area = trail.current
    val open = { to: Area -> trail = trail.open(to) }
    val back = { trail = trail.back() }
    BackHandler(trail.canGoBack, back)
    val selection = rememberSaveable(saver = HistorySelection.Saver) { HistorySelection() }
    var historyRefresh by remember { mutableIntStateOf(0) }
    var integrationsRefresh by remember { mutableIntStateOf(0) }
    var marketDay by rememberSaveable { mutableStateOf<String?>(null) }
    var articleId by rememberSaveable { mutableStateOf<String?>(null) }
    val article = news.items.firstOrNull { it.id == articleId }
    val scope = rememberCoroutineScope()
    val context = LocalContext.current

    LaunchedEffect(app.pairRequested) {
        if (app.pairRequested) {
            trail = trail.open(Area.PAIR)
            graph.model.requestPairing(false)
        }
    }
    LaunchedEffect(pairState) {
        if (area == Area.PAIR && pairState is PairState.Done) {
            delay(1_200)
            trail = Trail()
        }
    }
    val openPairing = {
        graph.pairing.discard()
        open(Area.PAIR)
    }
    val refresh: () -> Unit = {
        when (area) {
            Area.HISTORY -> historyRefresh++
            Area.INTEGRATIONS -> integrationsRefresh++
            Area.EV -> scope.launch { controller.refreshEv() }
            Area.PLAN -> scope.launch {
                controller.refreshSchedule()
                controller.refreshDetail()
                controller.refreshExtras(ZoneId.systemDefault(), force = true)
            }
            Area.NEWS -> scope.launch { graph.news.refresh(force = true) }
            Area.MARKET -> {
                scope.launch { graph.market.refresh(force = true) }
                scope.launch {
                    controller.refreshDetail()
                    controller.refreshMarketExtras(force = true)
                }
            }
            else -> scope.launch {
                controller.refreshDetail()
                controller.refreshExtras(ZoneId.systemDefault(), force = true)
            }
        }
    }

    // Die Titelzeile hat eine feste Höhe: bei größerer Schrift steht die Verbindung darunter.
    val tallText = LocalDensity.current.fontScale > 1.15f

    BoxWithConstraints(Modifier.fillMaxSize().background(Brand.colors.bg0)) {
        val rail = maxWidth >= 600.dp
        Row(Modifier.fillMaxSize()) {
            if (rail) Rail(trail, plant.canControl, news.unseenCount) { trail = trail.jump(it) }
            Scaffold(
                Modifier.weight(1f),
                containerColor = Color.Transparent,
                topBar = {
                    Column(Modifier.background(Brand.colors.bg1)) {
                        TopAppBar(
                            title = {
                                if (area == Area.DASHBOARD) {
                                    Column {
                                        Text(
                                            plant.credentials.boxName, fontWeight = FontWeight.Bold, maxLines = 1,
                                            overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleLarge,
                                        )
                                        if (!tallText) ConnectionLine(plant)
                                    }
                                } else {
                                    Text(
                                        article?.source.takeIf { area == Area.ARTICLE } ?: area.title,
                                        fontWeight = FontWeight.Bold, maxLines = 1, overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            },
                            navigationIcon = {
                                if (trail.canGoBack && area !in Area.tabs && !(rail && area.kind == Area.Kind.MORE)) {
                                    IconButton(back) { Icon(Symbols.Back, tr("Zurück")) }
                                }
                            },
                            actions = {
                                if (area in Area.tabs || area == Area.EV || area == Area.INTEGRATIONS || area == Area.SYSTEM) {
                                    // Markt und Nachrichten kommen auch ohne die Anlage.
                                    val canRefresh = when (area) {
                                        Area.MARKET -> !market.loading
                                        Area.NEWS -> !news.loading
                                        else -> plant.isOnline
                                    }
                                    IconButton(refresh, enabled = canRefresh) { Icon(Symbols.Refresh, tr("Aktualisieren")) }
                                    if (!rail && area in Area.tabs) {
                                        IconButton({ open(Area.MORE) }, Modifier.testTag("more")) { Icon(Symbols.More, tr("Mehr")) }
                                    }
                                }
                                if (area == Area.ARTICLE && article?.linkUrl != null && !news.isSample) {
                                    IconButton({ shareLink(context, article) }) { Icon(Symbols.Share, tr("Teilen")) }
                                }
                            },
                            colors = TopAppBarDefaults.topAppBarColors(containerColor = Color.Transparent),
                        )
                        if (tallText && area == Area.DASHBOARD) {
                            ConnectionLine(plant, Modifier.padding(start = 16.dp, end = 16.dp, bottom = 8.dp))
                        }
                        if (app.demoSelected) DemoStrip(graph.model::endDemo, openPairing)
                    }
                },
                bottomBar = { if (!rail) Bar(trail, news.unseenCount) { trail = trail.jump(it) } },
            ) { padding ->
                // Jede Seite beginnt oben, statt den Rollstand der vorigen zu übernehmen.
                key(area) {
                    when (area) {
                        Area.DASHBOARD -> DashboardScreen(controller, plant, graph.market, market, padding, open, onRepair = openPairing)
                        Area.PLAN -> PlanScreen(controller, plant, padding, actions.confirm, open)
                        Area.HISTORY -> HistoryScreen(controller, plant, padding, selection, historyRefresh)
                        Area.MARKET -> MarketScreen(controller, plant, graph.market, market, padding, marketDay) { marketDay = it }
                        Area.NEWS -> NewsScreen(graph.news, news, padding) {
                            articleId = it.id
                            open(Area.ARTICLE)
                        }
                        // Die Meldung kann mit der Quelle verschwunden sein (Demo beendet, Neustart der App).
                        Area.ARTICLE -> if (article != null) ArticleScreen(article, news.isSample, padding) else LaunchedEffect(Unit) { back() }
                        Area.EV -> EvScreen(controller, plant, padding, actions.confirm)
                        Area.PV, Area.BATTERY, Area.GRID, Area.HOME, Area.MONEY, Area.STATE ->
                            DetailScreen(area, controller, plant, padding) { trail = trail.jump(Area.HISTORY) }
                        Area.MORE -> MoreScreen(app, plant, padding, open)
                        Area.CONTROL -> ControlScreen(controller, plant, padding, actions.confirm)
                        Area.INTEGRATIONS -> IntegrationsScreen(controller, plant, padding, integrationsRefresh)
                        Area.SYSTEM -> SystemScreen(controller, plant, padding)
                        Area.ABOUT -> AboutScreen(padding)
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
    }
    // Nachrichten verlassen: Gesehenes gilt als gesehen.
    val reading = area == Area.NEWS || area == Area.ARTICLE
    var wasReading by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(reading) {
        if (wasReading && !reading) graph.news.markSeen()
        wasReading = reading
    }
    // Ansicht verlassen: Ein wartender Code wird samt Geheimnis verworfen. Ein Link ist davon
    // ausgenommen, er öffnet die Ansicht gerade erst.
    LaunchedEffect(area) { if (area != Area.PAIR && !app.pairRequested) graph.pairing.leave() }
}

@Composable
private fun Bar(trail: Trail, unseen: Int, open: (Area) -> Unit) {
    NavigationBar(containerColor = Brand.colors.bg1) {
        for (tab in Area.tabs) {
            NavigationBarItem(
                tab == trail.highlighted(Area.tabs), { open(tab) }, { TabIcon(tab, unseen) },
                Modifier.testTag("tab.${tab.name.lowercase()}"), label = { TabLabel(tab.title) },
            )
        }
    }
}

/** Fünf Namen nebeneinander: Reicht der Platz nicht, wird die Schrift kleiner, statt das Wort abzuschneiden. */
@Composable
private fun TabLabel(text: String) {
    val style = LocalTextStyle.current
    val color = LocalContentColor.current
    BasicText(
        text, style = style.copy(textAlign = TextAlign.Center, letterSpacing = 0.sp), color = { color }, maxLines = 1, softWrap = false,
        autoSize = TextAutoSize.StepBased(minFontSize = 5.sp, maxFontSize = style.fontSize, stepSize = 0.5.sp),
    )
}

/** An „Nachrichten“ steht, wie viele Meldungen seit dem letzten Besuch dazukamen. */
@Composable
private fun TabIcon(area: Area, unseen: Int) {
    if (area != Area.NEWS || unseen == 0) return Icon(area.icon, null)
    val spoken = tr("%@ neue", unseen)
    BadgedBox({ Badge { Text("$unseen", Modifier.semantics { contentDescription = spoken }) } }) { Icon(area.icon, null) }
}

/** Breit ist Platz für alles: unter den Reitern steht, was schmal hinter „Mehr“ liegt. */
@Composable
private fun Rail(trail: Trail, canControl: Boolean, unseen: Int, open: (Area) -> Unit) {
    val more = Area.more(canControl)
    NavigationRail(containerColor = Brand.colors.bg1) {
        Column(
            Modifier.verticalScroll(rememberScrollState()).padding(vertical = 8.dp),
            Arrangement.spacedBy(8.dp),
        ) {
            for (entry in Area.tabs + more) {
                if (entry == more.first()) HorizontalDivider(Modifier.width(56.dp).align(Alignment.CenterHorizontally), color = Brand.colors.border)
                NavigationRailItem(
                    entry == trail.highlighted(Area.tabs + more), { open(entry) }, { TabIcon(entry, unseen) },
                    Modifier.testTag("tab.${entry.name.lowercase()}"), label = { TabLabel(entry.title) },
                )
            }
        }
    }
}

private val TrailSaver = listSaver<Trail, String>(
    save = { it.areas.map(Area::name) },
    restore = { Trail(it.map(Area::valueOf)) },
)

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
