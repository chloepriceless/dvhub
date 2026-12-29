// MoreScreens.kt: „Mehr“ mit Steuern (Not-Halt), Anlagen und Darstellung.

package capital.bikinibottom.dvhub.ui.more

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import capital.bikinibottom.dvhub.core.AppModel
import capital.bikinibottom.dvhub.core.AppState
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.core.StopPhase
import capital.bikinibottom.dvhub.core.StorageState
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.link.HaltRelease
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.ui.Area
import capital.bikinibottom.dvhub.ui.ConfirmDialog
import capital.bikinibottom.dvhub.ui.dashboard.ConnectionLine
import capital.bikinibottom.dvhub.ui.design.Appearance
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.Chevron
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.Symbols
import kotlinx.coroutines.launch

@Composable
fun MoreScreen(app: AppState, plant: PlantUiState, padding: PaddingValues, open: (Area) -> Unit) {
    val c = Brand.colors
    val ofApp = listOf(Area.SYSTEMS, Area.APPEARANCE, Area.ABOUT)
    val (forApp, forPlant) = Area.more(plant.canControl).partition { it in ofApp }
    AuroraPage(padding) {
        Column(Modifier.padding(horizontal = 4.dp), Arrangement.spacedBy(4.dp)) {
            Text(plant.credentials.boxName, color = c.text, style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.Bold)
            ConnectionLine(plant)
        }
        for ((title, icon, areas) in listOf(Triple(tr("Anlage"), Symbols.Bolt, forPlant), Triple(tr("App"), Symbols.Info, forApp))) {
            GlassCard {
                Eyebrow(title, icon = icon, tint = c.cyan)
                Rows(areas.map { area ->
                    {
                        Row(
                            Modifier
                                .fillMaxWidth()
                                .clickable(role = Role.Button) { open(area) }
                                .heightIn(min = 60.dp)
                                .testTag("more.${area.name.lowercase()}"),
                            Arrangement.spacedBy(14.dp),
                            Alignment.CenterVertically,
                        ) {
                            // Rot gehört dem Not-Halt.
                            Icon(area.icon, null, Modifier.size(24.dp), if (area == Area.CONTROL) c.red else c.cyan)
                            Column(Modifier.weight(1f)) {
                                Text(area.title, style = MaterialTheme.typography.bodyLarge)
                                Text(subtitle(area, app), color = c.text2, style = MaterialTheme.typography.bodySmall)
                            }
                            Chevron()
                        }
                    }
                })
            }
        }
    }
}

private fun subtitle(area: Area, app: AppState): String = when (area) {
    Area.CONTROL -> tr("Not-Halt")
    Area.INTEGRATIONS -> tr("Zustand und Einrichtung")
    Area.SYSTEM -> tr("Einstellungen ansehen")
    Area.SYSTEMS -> {
        val paired = tr("%@ gekoppelt", app.entries.count { it.id != app.demo?.id })
        if (app.demo != null) tr("%@ · Demo aktiv", paired) else paired
    }
    Area.APPEARANCE -> tr("Hell oder dunkel")
    Area.ABOUT -> tr("Version, Datenschutz")
    else -> ""
}

/** Not-Halt. Den Zustand zeigt allein die Anlage, nie eine Vermutung nach dem Tippen. */
@Composable
fun ControlScreen(
    controller: SystemController,
    plant: PlantUiState,
    padding: PaddingValues,
    confirm: suspend (String) -> Boolean,
) {
    val c = Brand.colors
    val scope = rememberCoroutineScope()
    val emergencyStop = controller.emergencyStop
    val operation by emergencyStop.operation.collectAsStateWithLifecycle()
    var asking by rememberSaveable { mutableStateOf<Boolean?>(null) }
    // Nur die Abfrage am Gerät gehört zur Ansicht: Wird sie abgebrochen, geht nichts hinaus.
    var confirming by remember(controller) { mutableStateOf(false) }
    val busy = confirming || operation.running
    val stopped = plant.displayStatus?.emergencyStop
    val current = plant.isOnline && plant.live != null

    AuroraPage(padding) {
        GlassCard(tint = if (stopped == true) c.red else c.cyan) {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Eyebrow(tr("Not-Halt"), icon = Symbols.Stop, tint = if (stopped == true) c.red else c.cyan)
                val (title, text) = when (stopped) {
                    true -> tr("Not-Halt ist aktiv") to tr("DVhub schreibt keine Sollwerte an die Anlage.")
                    false -> tr("Regelung läuft") to tr("DVhub regelt die Anlage normal.")
                    null -> tr("Zustand unbekannt") to tr("Die Anlage hat ihren Zustand noch nicht gemeldet.")
                }
                Column(Modifier.semantics(mergeDescendants = true) {}.testTag("stopState")) {
                    Text(title, style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
                    Text(text, color = c.text2, style = MaterialTheme.typography.bodyMedium)
                    if (stopped != null && !current) {
                        Text(
                            tr("Letzter bekannter Zustand, nicht aktuell."),
                            color = c.orange, style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
                val enabled = plant.canControl && plant.isOnline && !busy
                // Geräte, die trotz Not-Halt noch nicht zurückgesetzt sind.
                plant.displayStatus?.haltRelease?.takeIf { stopped == true }?.let { release ->
                    ReleaseSection(release, enabled) { asking = true }
                }
                if (stopped != true) {
                    Button(
                        { asking = true }, Modifier.fillMaxWidth().testTag("stopButton"), enabled = enabled,
                        colors = ButtonDefaults.buttonColors(containerColor = c.red, contentColor = c.bg0),
                    ) { Text(tr("Not-Halt auslösen")) }
                }
                if (stopped != false) {
                    OutlinedButton(
                        { asking = false }, Modifier.fillMaxWidth().testTag("resumeButton"), enabled = enabled,
                    ) { Text(tr("Not-Halt aufheben")) }
                }
                if (busy) {
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                        CircularProgressIndicator(Modifier.size(20.dp))
                        Text(
                            when (val phase = operation.phase) {
                                is StopPhase.Waiting ->
                                    if (phase.active) tr("Noch nicht ausgelöst. Warte auf die Verbindung …")
                                    else tr("Noch nicht aufgehoben. Warte auf die Verbindung …")
                                is StopPhase.Sending -> tr("Befehl gesendet, der Zustand wird geprüft …")
                                StopPhase.Idle -> tr("Noch nichts gesendet. Bestätige am Gerät …")
                            },
                            Modifier.semantics { liveRegion = LiveRegionMode.Polite }.testTag("stopPhase"),
                        )
                    }
                    if (operation.phase is StopPhase.Waiting) {
                        TextButton(emergencyStop::drop, Modifier.testTag("stopDrop")) { Text(tr("Abbrechen")) }
                    }
                }
            }
        }
        operation.result?.let {
            NoticeBanner(
                it.message,
                Modifier.semantics { liveRegion = LiveRegionMode.Assertive }.testTag("stopResult"),
                icon = if (it.ok) Symbols.Check else Symbols.Warning,
                tint = if (it.ok) c.green else c.orange,
            )
        }
        when {
            !plant.canControl -> NoticeBanner(
                tr(
                    "Dieses Gerät darf nur anzeigen. Zum Ändern in DVhub unter Einstellungen → Freigaben → „Handy-App“ die Freigabe " +
                        "„Anzeigen und steuern“ vergeben.",
                ),
                icon = Symbols.Lock, tint = c.cyan,
            )
            !plant.isOnline -> NoticeBanner(tr("Schalten geht nur, wenn die Anlage verbunden ist."))
        }
        Text(
            if (controller.confirmsOnDevice) {
                tr("Jede Schaltung bestätigst du am Gerät. Sie steht mit dem Namen dieses Geräts im DVhub-Protokoll.")
            } else {
                tr("In der Demo ändert sich nur die Beispielanlage. Es wird nichts geschaltet.")
            },
            color = c.text2,
            style = MaterialTheme.typography.bodySmall,
        )
    }

    asking?.let { activate ->
        val action = if (activate) tr("Not-Halt auslösen") else tr("Not-Halt aufheben")
        ConfirmDialog(
            title = "$action?",
            text = if (activate) tr("DVhub hört auf, Sollwerte an die Anlage zu schreiben.")
            else tr("DVhub regelt die Anlage danach wieder."),
            confirm = action,
            destructive = activate,
            onClose = { asking = null },
            onConfirm = {
                if (!busy) {
                    confirming = true
                    scope.launch {
                        try {
                            val reason = tr("%@ an %@", action, plant.credentials.boxName)
                            val allowed = !controller.confirmsOnDevice || confirm(reason)
                            if (allowed) emergencyStop.start(activate) else emergencyStop.notConfirmed()
                        } finally {
                            confirming = false
                        }
                    }
                }
            },
        )
    }
}

/** Was der Not-Halt an den Geräten schon bewirkt hat, und was zu tun ist. */
@Composable
private fun ReleaseSection(release: HaltRelease, enabled: Boolean, again: () -> Unit) {
    val c = Brand.colors
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Rows(
            release.devices.map { d ->
                {
                    val (icon, tint) = when {
                        d.isOpen -> Symbols.Warning to c.red
                        d.state == HaltRelease.State.Running -> Symbols.Clock to c.orange
                        else -> Symbols.Check to c.green
                    }
                    Row(
                        Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}.testTag("haltRelease.device"),
                        Arrangement.spacedBy(10.dp),
                    ) {
                        Icon(icon, null, Modifier.size(20.dp), tint)
                        Column {
                            Text(d.name, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold)
                            Text(d.text, color = c.text2, style = MaterialTheme.typography.bodyMedium)
                        }
                    }
                }
            },
        )
        Text(release.advice, Modifier.testTag("haltRelease.advice"), style = MaterialTheme.typography.bodyMedium)
        // Ein erneuter Druck beginnt die Versuche neu, mit derselben Rückfrage und Bestätigung.
        if (release.open.isNotEmpty() && !release.isRetrying) {
            TextButton(again, Modifier.testTag("haltRelease.again"), enabled = enabled) { Text(tr("Not-Halt noch einmal auslösen")) }
        }
    }
}

@Composable
fun SystemsScreen(
    app: AppState,
    plant: PlantUiState,
    model: AppModel,
    padding: PaddingValues,
    openPairing: () -> Unit,
) {
    var removing by rememberSaveable { mutableStateOf<String?>(null) }
    var failed by rememberSaveable { mutableStateOf(false) }
    AuroraPage(padding) {
        if (app.storage != StorageState.OK) NoticeBanner(tr("Deine gekoppelten Anlagen sind gerade nicht lesbar."), icon = Symbols.Lock)
        if (failed) NoticeBanner(tr("Das hat nicht geklappt. Entsperre das Gerät und versuche es noch einmal."), icon = Symbols.Warning)
        for (entry in app.entries) {
            val isDemo = entry.id == app.demo?.id
            SystemCard(
                entry, isDemo, selected = entry.id == app.selectedId, plant,
                choose = { model.select(entry.id) }, remove = { removing = entry.id },
            )
        }
        Button(openPairing, Modifier.fillMaxWidth()) { Text(tr("Anlage koppeln")) }
        if (app.demo == null) {
            OutlinedButton(model::startDemo, Modifier.fillMaxWidth().testTag("showDemo")) { Text(tr("Demo ansehen")) }
        }
        Text(
            tr(
                "Entfernen löscht die Zugangsdaten nur auf diesem Gerät. In DVhub unter Einstellungen → " +
                    "Freigaben → „Handy-App“ die Kopplung ebenfalls entfernen.",
            ),
            color = Brand.colors.text2,
            style = MaterialTheme.typography.bodySmall,
        )
    }
    removing?.let { id ->
        val isDemo = id == app.demo?.id
        ConfirmDialog(
            title = if (isDemo) tr("Demo beenden?") else tr("Anlage von diesem Gerät entfernen?"),
            text = if (isDemo) tr("Die Beispielanlage verschwindet mit allem, was du darin geändert hast.")
            else tr("Zum erneuten Verbinden musst du sie neu koppeln."),
            confirm = if (isDemo) tr("Demo beenden") else tr("Entfernen"),
            onConfirm = { failed = !model.remove(id) },
            onClose = { removing = null },
        )
    }
}

@Composable
private fun SystemCard(
    entry: LinkCredentials,
    isDemo: Boolean,
    selected: Boolean,
    plant: PlantUiState,
    choose: () -> Unit,
    remove: () -> Unit,
) {
    val c = Brand.colors
    GlassCard(Modifier.testTag("system.${entry.id}"), tint = if (selected) c.cyan else null) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(
                Modifier.fillMaxWidth().selectable(selected, role = Role.RadioButton, onClick = choose).heightIn(min = 48.dp),
                Arrangement.spacedBy(8.dp),
                Alignment.CenterVertically,
            ) {
                RadioButton(selected, onClick = null)
                Text(
                    if (isDemo) tr("%@ (Demo)", entry.boxName) else entry.boxName,
                    style = MaterialTheme.typography.titleMedium,
                )
            }
            Text(
                when {
                    isDemo -> tr("Beispielwerte, kein Weg nach außen, nichts wird geschaltet")
                    entry.canControl -> tr("Anzeigen und steuern")
                    else -> tr("Nur anzeigen")
                },
                color = c.text2, style = MaterialTheme.typography.bodyMedium,
            )
            if (selected) ConnectionLine(plant)
            TextButton(remove) { Text(if (isDemo) tr("Demo beenden") else tr("Entfernen"), color = c.red) }
        }
    }
}

@Composable
fun AppearanceScreen(padding: PaddingValues, current: String, choose: (String) -> Unit) {
    AuroraPage(padding) {
        GlassCard {
            Column(Modifier.selectableGroup()) {
                for (option in Appearance.entries) {
                    val selected = option.name.equals(current, ignoreCase = true)
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .selectable(selected, role = Role.RadioButton) { choose(option.name.lowercase()) }
                            .heightIn(min = 56.dp)
                            .testTag("appearance.${option.name.lowercase()}"),
                        Arrangement.spacedBy(12.dp),
                        Alignment.CenterVertically,
                    ) {
                        RadioButton(selected, onClick = null)
                        Text(
                            when (option) {
                                Appearance.SYSTEM -> tr("Wie das Gerät")
                                Appearance.LIGHT -> tr("Hell")
                                Appearance.DARK -> tr("Dunkel")
                            },
                            style = MaterialTheme.typography.bodyLarge,
                        )
                    }
                }
            }
        }
    }
}
