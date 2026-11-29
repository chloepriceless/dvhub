// DeviceAuth.kt: Bestätigung am Gerät vor jeder Änderung an einer echten Anlage.

package capital.bikinibottom.dvhub.core

import android.os.Build
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_WEAK
import androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import capital.bikinibottom.dvhub.link.tr
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlin.coroutines.resume

sealed interface AuthResult {
    data object Confirmed : AuthResult
    data class Refused(val reason: String) : AuthResult
}

object DeviceAuth {
    /**
     * Fingerabdruck, Gesicht oder Gerätesperre, einmal je Änderung. BIOMETRIC_STRONG zusammen
     * mit der Gerätesperre gibt es laut AndroidX auf Android 9 und 10 nicht, dort gilt WEAK.
     */
    private val allowed =
        (if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) BIOMETRIC_STRONG else BIOMETRIC_WEAK) or
            DEVICE_CREDENTIAL

    suspend fun confirm(activity: FragmentActivity, reason: String): AuthResult {
        if (BiometricManager.from(activity).canAuthenticate(allowed) == BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED) {
            return AuthResult.Refused(tr("Richte zuerst eine Bildschirmsperre ein, damit nur du schalten kannst."))
        }
        return suspendCancellableCoroutine { cont ->
            val callback = object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    if (cont.isActive) cont.resume(AuthResult.Confirmed)
                }

                override fun onAuthenticationError(code: Int, text: CharSequence) {
                    if (cont.isActive) cont.resume(AuthResult.Refused(text.toString()))
                }
            }
            val prompt = BiometricPrompt(activity, ContextCompat.getMainExecutor(activity), callback)
            cont.invokeOnCancellation { activity.runOnUiThread(prompt::cancelAuthentication) }
            prompt.authenticate(
                BiometricPrompt.PromptInfo.Builder()
                    .setTitle(tr("Änderung bestätigen"))
                    .setSubtitle(reason)
                    .setAllowedAuthenticators(allowed)
                    .build(),
            )
        }
    }
}
