package capital.bikinibottom.dvhub

import android.content.ActivityNotFoundException
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.fragment.app.FragmentActivity
import capital.bikinibottom.dvhub.core.AuthResult
import capital.bikinibottom.dvhub.core.DeviceAuth
import capital.bikinibottom.dvhub.link.PAIR_PREFIX
import capital.bikinibottom.dvhub.ui.RootActions
import capital.bikinibottom.dvhub.ui.RootScreen
import kotlinx.coroutines.launch
import java.time.Duration

class MainActivity : FragmentActivity() {
    private val graph get() = (application as DvhubApplication).graph

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Nach dem Drehen nicht noch einmal auswerten: Der Link wäre sonst wieder da.
        if (savedInstanceState == null) handle(intent)
        val actions = RootActions(
            pair = { graph.scope.launch { graph.pairing.start() } },
            openLockSettings = ::openLockSettings,
            confirm = { reason -> DeviceAuth.confirm(this, reason) is AuthResult.Confirmed },
        )
        setContent { RootScreen(graph, actions) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handle(intent)
    }

    override fun onStart() {
        super.onStart()
        graph.model.activate()
    }

    override fun onStop() {
        super.onStop()
        // Beim Drehen bleibt die Verbindung bestehen.
        if (!isChangingConfigurations) graph.model.deactivate()
    }

    private fun handle(intent: Intent?) {
        val link = intent?.takeIf { it.action == Intent.ACTION_VIEW }?.dataString
        if (link != null && link.startsWith(PAIR_PREFIX)) {
            graph.pairing.recognizeLink(link)
            graph.model.requestPairing(true)
            // Das Kopplungsgeheimnis nicht im gespeicherten Intent lassen.
            setIntent(Intent(this, MainActivity::class.java))
        }
        if (BuildConfig.DEBUG && intent != null) debugExtras(intent)
    }

    /** Nur Debug-Build, für Tests und Screenshots: Demo starten, ihre Uhr verstellen, Geräte im Not-Halt offen lassen. */
    private fun debugExtras(intent: Intent) {
        if (intent.hasExtra("demoShiftHours")) {
            graph.demo.shift = Duration.ofHours(intent.getIntExtra("demoShiftHours", 0).toLong())
        }
        graph.demo.openRelease = intent.getBooleanExtra("demoRelease", false)
        if (intent.getBooleanExtra("demo", false)) graph.model.startDemo()
    }

    private fun openLockSettings() {
        val direct = Intent(
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) Settings.ACTION_BIOMETRIC_ENROLL
            else Settings.ACTION_SECURITY_SETTINGS,
        ).apply {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                putExtra(
                    Settings.EXTRA_BIOMETRIC_AUTHENTICATORS_ALLOWED,
                    androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL,
                )
            }
        }
        try {
            startActivity(direct)
        } catch (_: ActivityNotFoundException) {
            startActivity(Intent(Settings.ACTION_SETTINGS))
        }
    }
}
