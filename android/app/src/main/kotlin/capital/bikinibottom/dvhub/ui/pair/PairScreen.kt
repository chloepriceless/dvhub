// PairScreen.kt: Koppeln per QR-Code, Link oder eingefügtem Text (wie PairView.swift).

package capital.bikinibottom.dvhub.ui.pair

import android.Manifest
import android.content.pm.PackageManager
import android.view.WindowManager
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.SecureFlagPolicy
import androidx.core.content.ContextCompat
import capital.bikinibottom.dvhub.core.PairOffer
import capital.bikinibottom.dvhub.core.PairState
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.SectionTitle
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.ValueRow
import java.time.Instant

data class PairActions(
    /** Text übergeben. Bei true ist er als Code erkannt, und die Ansicht behält ihn nicht. */
    val recognize: (String) -> Boolean,
    val discard: () -> Unit,
    val start: () -> Unit,
    val openLockSettings: () -> Unit,
    val acceptWeakKey: (Boolean) -> Unit,
    /** Nur ohne gekoppelte Anlage. */
    val showDemo: (() -> Unit)? = null,
)

/**
 * Kein Screenshot, kein Teilen des Bildschirms und kein Vorschaubild in der App-Übersicht,
 * solange die Ansicht zum Koppeln offen ist. Gilt auch für den Vergleichscode: Er ist kein
 * Geheimnis, steht aber auf derselben Seite.
 */
@Composable
fun SecureWindow() {
    val window = LocalActivity.current?.window
    DisposableEffect(window) {
        window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        onDispose { window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE) }
    }
}

/**
 * Gekoppelt wird erst nach „Koppeln“. Nur ein Treffer des eigenen Scanners startet sofort. Der
 * Text eines erkannten Codes (mit dem Geheimnis) bleibt nie in der Ansicht.
 */
@Composable
fun PairScreen(
    state: PairState,
    offer: PairOffer?,
    padding: PaddingValues,
    actions: PairActions,
    now: Instant = Instant.now(),
) {
    // Bewusst nicht `rememberSaveable`: Auch ein halb eingefügter Code gehört nicht in den gespeicherten Zustand.
    var text by remember { mutableStateOf("") }
    var scanning by remember { mutableStateOf(false) }
    var noCamera by remember { mutableStateOf(false) }
    val context = LocalContext.current
    val askCamera = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) scanning = true else noCamera = true
    }
    val busy = state is PairState.Connecting || state is PairState.WaitingForApproval || state is PairState.WeakKey

    AuroraPage(padding) {
        if (actions.showDemo != null) Welcome(actions.showDemo)
        PairStatus(state, actions)
        GlassCard(tint = Brand.colors.cyan) {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Eyebrow(tr("QR-Code"), icon = Symbols.Camera, tint = Brand.colors.cyan)
                if (noCamera) {
                    Text(
                        tr("Die Kamera ist nicht verfügbar. Füge stattdessen den Text des QR-Codes ein."),
                        color = Brand.colors.text2,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
                Button(
                    onClick = {
                        val granted = ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                            PackageManager.PERMISSION_GRANTED
                        if (granted) scanning = true else askCamera.launch(Manifest.permission.CAMERA)
                    },
                    Modifier.fillMaxWidth(),
                    enabled = !busy,
                ) { Text(tr("QR-Code scannen")) }
                if (offer == null) {
                    OutlinedTextField(
                        value = text,
                        onValueChange = { text = if (actions.recognize(it)) "" else it },
                        modifier = Modifier.fillMaxWidth().testTag("pairText"),
                        enabled = !busy,
                        label = { Text(tr("Oder Text des QR-Codes einfügen")) },
                        textStyle = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                        singleLine = true,
                        isError = text.isNotEmpty(),
                        supportingText = {
                            if (text.isNotEmpty()) Text(tr("Das ist kein vollständiger DVhub-Kopplungscode."))
                        },
                        // Immer verdeckt, auch für TalkBack. Und nichts für Wörterbuch oder
                        // Vorschläge der Tastatur.
                        visualTransformation = PasswordVisualTransformation(),
                        keyboardOptions = KeyboardOptions(
                            capitalization = KeyboardCapitalization.None,
                            autoCorrectEnabled = false,
                            keyboardType = KeyboardType.Password,
                        ),
                    )
                } else {
                    // Ein erkannter Code enthält das Kopplungsgeheimnis: nicht anzeigen (Bildschirm
                    // teilen, Screenshots, TalkBack). Zu sehen sind nur Name, Kennung und Wege.
                    PairTarget(offer, now)
                    TextButton(actions.discard, Modifier.testTag("pairOther"), enabled = !busy) {
                        Text(tr("Anderen Code verwenden"))
                    }
                }
                OutlinedButton(
                    onClick = actions.start,
                    Modifier.fillMaxWidth().testTag("pairButton"),
                    enabled = offer != null && !busy,
                ) { Text(tr("Koppeln")) }
                Text(
                    tr("Der Code gilt 5 Minuten und nur für ein Gerät."),
                    color = Brand.colors.dim,
                    style = MaterialTheme.typography.bodySmall,
                )
            }
        }
    }

    if (scanning) {
        Dialog(
            { scanning = false },
            DialogProperties(usePlatformDefaultWidth = false, securePolicy = SecureFlagPolicy.SecureOn),
        ) {
            Box(Modifier.fillMaxSize()) {
                QrScanner(
                    onCode = { code ->
                        scanning = false
                        if (actions.recognize(code)) actions.start()
                    },
                    onUnavailable = {
                        scanning = false
                        noCamera = true
                    },
                )
                Button(
                    onClick = { scanning = false },
                    Modifier.align(Alignment.BottomCenter).padding(32.dp),
                ) { Text(tr("Schließen")) }
            }
        }
    }
}

@Composable
private fun Welcome(showDemo: () -> Unit) {
    SectionTitle(tr("DVhub koppeln"))
    Text(
        tr(
            "Öffne in der DVhub-Oberfläche Einstellungen → Reiter „Freigaben“ → „Handy-App“. " +
                "Schalte „Handy-App erlauben“ ein und speichere. Tippe dann auf „Handy koppeln“ und scanne den QR-Code.",
        ),
        color = Brand.colors.text2,
        style = MaterialTheme.typography.bodyMedium,
    )
    OutlinedButton(showDemo, Modifier.fillMaxWidth().testTag("showDemo")) { Text(tr("Demo ansehen")) }
}

@Composable
private fun PairTarget(offer: PairOffer, now: Instant) {
    Column(Modifier.testTag("pairSummary")) {
        Text(tr("Diese Anlage wird gekoppelt"), fontWeight = FontWeight.SemiBold, color = Brand.colors.text)
        ValueRow(tr("Anlage"), offer.name.ifEmpty { "DVhub" })
        ValueRow(tr("Kennung"), offer.boxId)
        if (offer.lan.isNotEmpty()) ValueRow(tr("Heimnetz"), offer.lan.joinToString(", "))
        ValueRow(tr("Relay"), offer.relay ?: "–")
        if (offer.expires <= now) NoticeBanner(tr("Dieser Code ist abgelaufen."), icon = Symbols.Clock)
        Text(
            tr("Nur koppeln, wenn du den Code selbst in deiner DVhub-Oberfläche erzeugt hast."),
            color = Brand.colors.dim,
            style = MaterialTheme.typography.bodySmall,
        )
    }
}

@Composable
private fun PairStatus(state: PairState, actions: PairActions) {
    val c = Brand.colors
    Box(Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite }) {
        when (state) {
            PairState.Idle -> Unit
            PairState.NeedsScreenLock -> NoticeBanner(
                tr(
                    "Richte zuerst eine Bildschirmsperre ein (PIN, Muster oder Passwort). Sie schützt den " +
                        "Schlüssel zu deiner Anlage. Komm danach hierher zurück und tippe auf „Koppeln“: Der " +
                        "Code gilt noch, aber höchstens 5 Minuten. Danach brauchst du in DVhub einen neuen.",
                ),
                icon = Symbols.Lock,
            ) { Button(actions.openLockSettings) { Text(tr("Bildschirmsperre einrichten")) } }
            PairState.WeakKey -> NoticeBanner(
                tr(
                    "Dieses Gerät kann den Schlüssel nicht in geschützter Hardware ablegen, nur per Software. " +
                        "Er ist dann schwächer geschützt. Auf einem neueren Gerät ist er sicherer.",
                ),
                icon = Symbols.Warning,
            ) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button({ actions.acceptWeakKey(false) }) { Text(tr("Abbrechen")) }
                    OutlinedButton({ actions.acceptWeakKey(true) }) { Text(tr("Trotzdem koppeln")) }
                }
            }
            PairState.Connecting -> Row(
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                CircularProgressIndicator(Modifier.size(24.dp))
                Text(tr("Verbinde mit der Anlage …"), color = c.text)
            }
            is PairState.WaitingForApproval -> WaitingCard(state)
            is PairState.Done -> NoticeBanner(tr("Gekoppelt mit %@", state.name), icon = Symbols.Check, tint = c.green)
            is PairState.Failed -> NoticeBanner(state.message, icon = Symbols.Warning, tint = c.red)
        }
    }
}

@Composable
private fun WaitingCard(state: PairState.WaitingForApproval) {
    val c = Brand.colors
    GlassCard(Modifier.testTag("waitingForApproval"), tint = c.cyan) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(tr("Warte auf Freigabe in DVhub …"), color = c.text, style = MaterialTheme.typography.titleMedium)
            Text(
                tr("Bestätige die Kopplung in der Oberfläche von %@.", state.name.ifEmpty { "DVhub" }),
                color = c.text2,
                style = MaterialTheme.typography.bodyMedium,
            )
            Eyebrow(tr("Vergleichscode"))
            // Ziffer für Ziffer vorlesen, nicht als Zahl.
            val spoken = state.code.toList().joinToString(" ")
            Text(
                state.code.chunked(3).joinToString(" "),
                Modifier.testTag("pairCode").semantics { contentDescription = spoken },
                color = c.text,
                style = MaterialTheme.typography.displaySmall,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold,
            )
            Text(
                tr("Muss in DVhub genauso stehen. Steht dort ein anderer Code: ablehnen."),
                color = c.text,
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
}
