// InfoScreens.kt: Integrationen (Zustand und Einrichtung), System und Über. Nur zum Ansehen.

package capital.bikinibottom.dvhub.ui.more

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.BuildConfig
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.double
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.CardGrid
import capital.bikinibottom.dvhub.ui.design.CardHead
import capital.bikinibottom.dvhub.ui.design.FormNote
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.ValueRow
import capital.bikinibottom.dvhub.ui.news.openInBrowser
import capital.bikinibottom.dvhub.ui.plan.originName
import java.time.Instant
import kotlinx.serialization.json.JsonElement

private val Tone.color: Color
    @Composable get() = Brand.colors.let {
        when (this) {
            Tone.GOOD -> it.green
            Tone.INFO -> it.cyan
            Tone.WARN -> it.orange
            Tone.BAD -> it.red
            Tone.OFF -> it.dim
            Tone.PRO -> it.violet
        }
    }

private fun symbol(id: String) = when {
    id == "victron" -> Symbols.Battery
    id == "epex" -> Symbols.Market
    id == "mqtt" -> Symbols.Swap
    id == "eos" -> Symbols.Plan
    id == "vpn" -> Symbols.Lock
    id == "ev" || id.startsWith("device.evcharger") -> Symbols.Car
    id == "cap" -> Symbols.ArrowUp
    id == "storage" -> Symbols.System
    else -> Symbols.Plug
}

@Composable
private fun InfoRows(rows: List<InfoRow>) =
    Rows(rows.map { r -> { ValueRow(r.label, r.value, tint = r.tone?.color, hint = r.hint) } })

// ── Integrationen ───────────────────────────────────────────────────────────

/** `refresh` zählt hoch, wenn neu geladen werden soll. */
@Composable
fun IntegrationsScreen(controller: SystemController, plant: PlantUiState, padding: PaddingValues, refresh: Int) {
    var answers by remember(controller) { mutableStateOf(IntegrationAnswers()) }
    var loadedAt by remember(controller) { mutableStateOf<Instant?>(null) }
    var loading by remember(controller) { mutableStateOf(false) }
    LaunchedEffect(controller, plant.isOnline, refresh) {
        if (!plant.isOnline) return@LaunchedEffect
        loading = true
        try {
            // Nacheinander: Die Anlage nimmt je Gerät nur wenige Anfragen zugleich an.
            for ((key, path) in IntegrationAnswers.PATHS) {
                try {
                    controller.get(path).let { answers = answers.with(key, it.status, it.body) }
                } catch (_: LinkException) {
                    // Der letzte Stand dieser Karte bleibt.
                }
            }
            loadedAt = Instant.now()
        } finally {
            loading = false
        }
    }
    val c = Brand.colors
    AuroraPage(padding) { wide ->
        if (!plant.isOnline) NoticeBanner(tr("Der Zustand der Anbindungen braucht eine Verbindung zur Anlage."))
        val now = Instant.now()
        val cards = integrationCards(answers, now)
        if (cards.isEmpty() && loading) {
            Box(Modifier.fillMaxWidth().heightIn(min = 200.dp), Alignment.Center) { CircularProgressIndicator() }
        }
        CardGrid(
            wide,
            cards.map { card ->
                { modifier ->
                    GlassCard(modifier.testTag("integration.${card.id}"), tint = card.tone.color) {
                        CardHead(card.title, symbol(card.id), card.tone.color, card.state, card.tone.color)
                        InfoRows(card.rows)
                    }
                }
            },
        )
        val setup = answers["setup"]
        if (setup != null) {
            SetupCard(setupRows(setup, now), wide)
        } else if (answers.code("setup") != null) {
            NoticeBanner(tr("Was eingerichtet ist, zeigt die App ab einem neueren DVhub-Stand."), icon = Symbols.Info, tint = c.cyan)
        }
        answers["dataflow"]?.let { DataflowCard(it, now) }
        FormNote(tr("Einrichten geht in DVhub unter „Integrationen“. Adressen und Zugangsdaten bleiben auf der Anlage."))
        loadedAt?.let { FormNote(tr("Stand %@", Format.time(it))) }
    }
}

@Composable
private fun SetupCard(rows: List<SetupRow>, wide: Boolean) {
    val c = Brand.colors
    val column: @Composable (List<SetupRow>, Modifier) -> Unit = { part, modifier ->
        Column(modifier) {
            Rows(part.map { r ->
                {
                    Row(
                        Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}.padding(vertical = 7.dp).testTag("setup.${r.id}"),
                        Arrangement.spacedBy(12.dp),
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text(r.title, style = MaterialTheme.typography.bodyMedium)
                            r.detail?.let { Text(it, color = c.text2, style = MaterialTheme.typography.bodySmall) }
                        }
                        Text(
                            r.state, Modifier.weight(0.45f), r.tone.color, style = MaterialTheme.typography.bodyMedium,
                            fontWeight = FontWeight.SemiBold, textAlign = TextAlign.End,
                        )
                    }
                }
            })
        }
    }
    GlassCard(Modifier.testTag("integration.setup"), tint = c.cyan) {
        CardHead(tr("Eingerichtet"), Symbols.Check, c.cyan)
        if (wide) {
            Row(horizontalArrangement = Arrangement.spacedBy(24.dp)) {
                for (part in rows.chunked((rows.size + 1) / 2)) column(part, Modifier.weight(1f))
            }
        } else {
            column(rows, Modifier)
        }
    }
}

@Composable
private fun DataflowCard(flow: JsonElement, now: Instant) {
    val c = Brand.colors
    val control = flow["out"]["control"]
    val paused = control["paused"].bool == true
    GlassCard(Modifier.testTag("integration.dataflow"), tint = c.cyan) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            CardHead(tr("Datenfluss"), Symbols.Swap, c.cyan, if (paused) tr("Steuerung pausiert") else null, c.red)
            flow["in"]["source"]["label"].string?.let { FormNote(tr("Quelle: %@", it)) }
            for (check in flow["checks"].array.orEmpty()) {
                val text = check["text"].string ?: continue
                NoticeBanner(text, icon = Symbols.Warning, tint = if (check["level"].string == "error") c.red else c.orange)
            }
            fun values(rows: List<JsonElement>, hint: (JsonElement) -> String?) =
                rows.map { InfoRow(it["label"].string ?: Format.NONE, flowValue(it["value"].double, it["unit"].string), hint(it)) }
            Part(tr("So versteht DVhub die Werte"), values(flow["seen"].array.orEmpty()) { it["note"].string })
            Part(tr("Was DVhub vorgibt"), values(control["rows"].array.orEmpty()) { originName(it["source"].string) })
            Part(tr("Zuletzt geschrieben"), lastWrites(flow, now))
        }
    }
}

@Composable
private fun Part(title: String, rows: List<InfoRow>) {
    if (rows.isEmpty()) return
    Column {
        Text(title, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.Bold)
        InfoRows(rows)
    }
}

// ── System ──────────────────────────────────────────────────────────────────

@Composable
fun SystemScreen(controller: SystemController, plant: PlantUiState, padding: PaddingValues) {
    val c = Brand.colors
    val raw = plant.rawStatus
    LaunchedEffect(controller, plant.isOnline) { if (plant.isOnline) controller.refreshDetail(maxAgeSeconds = 30) }
    AuroraPage(padding) { wide ->
        if (!plant.isOnline) {
            NoticeBanner(
                if (raw == null) tr("Die Einstellungen brauchen eine Verbindung zur Anlage.")
                else tr("Nicht verbunden. Das ist der letzte bekannte Stand."),
            )
        }
        val now = Instant.now()
        val operation = listOfNotNull(
            InfoRow(tr("Anlage"), plant.credentials.boxName),
            InfoRow(tr("DVhub-Version"), plant.boxVersion ?: plant.displayStatus?.version ?: Format.NONE),
        ) + operationRows(raw, now) +
            InfoRow(tr("Rechte dieses Geräts"), if (plant.canControl) tr("Anzeigen und steuern") else tr("Nur anzeigen"))
        val cards = listOfNotNull(
            Triple(tr("Betrieb"), Symbols.System to c.cyan, operation),
            pricingRows(raw)?.let { Triple(tr("Strompreise"), Symbols.Euro to c.blue, it) },
            exchangeRows(raw, now)?.let { Triple(tr("Börsenpreise"), Symbols.Market to c.blue, it) },
            controlRows(raw, plant.displayStatus?.minSocPct)?.let { Triple(tr("Steuerung"), Symbols.Plan to c.violet, it) },
        )
        CardGrid(
            wide,
            cards.map { (title, look, rows) ->
                { modifier ->
                    GlassCard(modifier, tint = look.second) {
                        CardHead(title, look.first, look.second)
                        InfoRows(rows)
                    }
                }
            },
        )
        FormNote(tr("Nur zum Ansehen. Einrichten geht in DVhub unter „Einstellungen“."))
    }
}

// ── Über ────────────────────────────────────────────────────────────────────

@Composable
fun AboutScreen(padding: PaddingValues) {
    val c = Brand.colors
    val context = LocalContext.current
    var failed by remember { mutableStateOf(false) }
    AuroraPage(padding) {
        GlassCard(tint = c.cyan) {
            Text("DVhub", color = c.cyan, style = MaterialTheme.typography.displaySmall, fontWeight = FontWeight.ExtraBold)
            Text("The unofficial DV interface", color = c.text2, style = MaterialTheme.typography.bodyMedium)
            Text(tr("Version %@ (%@)", BuildConfig.VERSION_NAME, BuildConfig.VERSION_CODE), color = c.dim, style = MaterialTheme.typography.bodySmall)
        }
        GlassCard {
            CardHead(tr("Womit die App spricht"), Symbols.Lock, c.cyan)
            Column(Modifier.padding(top = 8.dp), Arrangement.spacedBy(10.dp)) {
                Partner(
                    tr("Deine Anlage"),
                    tr("Ende zu Ende verschlüsselt, im Heimnetz direkt, unterwegs über das Relay. Das Relay sieht nur verschlüsselte Daten."),
                )
                Partner(
                    tr("Demo"),
                    tr("Die Beispielanlage rechnet im Gerät. Solange sie gewählt ist, verbindet sich die App mit keiner Anlage und holt auch Preise und Meldungen nicht aus dem Netz."),
                )
                Partner(
                    "dvhub.online",
                    tr("Börsenpreise, Residuallast-Frühwarnung und Nachrichten. Öffentliche Daten. Es gehen keine Anlagendaten, keine Kennung und keine Cookies mit."),
                )
                Partner(tr("Redaktionen"), tr("Vorschaubilder und Artikel der Nachrichten kommen direkt von den genannten Seiten."))
            }
        }
        GlassCard {
            CardHead(tr("Links"), Symbols.Forward, c.cyan)
            for ((title, url) in listOf(
                "dvhub.online" to "https://dvhub.online",
                tr("Residuallast-Frühwarnung") to "https://dvhub.online/tools/residuallast/",
            )) {
                TextButton({ failed = !openInBrowser(context, url) }) { Text(title) }
            }
        }
        if (failed) NoticeBanner(tr("Auf diesem Gerät ist kein Browser eingerichtet."))
    }
}

@Composable
private fun Partner(name: String, text: String) = Column(Modifier.semantics(mergeDescendants = true) {}) {
    Text(name, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold)
    Text(text, color = Brand.colors.text2, style = MaterialTheme.typography.bodyMedium)
}
