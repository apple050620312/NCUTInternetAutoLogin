package tw.edu.ncut.autologin.mobile

import org.json.JSONObject
import java.util.concurrent.Callable
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

object NativeBridge {
    init { System.loadLibrary("ncut_android") }
    private val operation = ReentrantLock()
    private external fun tick(
        username: String,
        passwordSupplier: Callable<String?>?,
        portalUrl: String,
        discoveredPortalUrl: String,
        revision: Long,
        monitoring: Boolean,
    ): String
    external fun normalizePortalUrl(address: String): String?

    // The service monitors in the background. A login from the app shows progress and is sent at once.
    fun run(store: Store, login: Boolean, showProgress: Boolean = false, isCurrent: () -> Boolean): String? =
        operation.withLock {
            val settings = store.networkSettings(showProgress, isCurrent) ?: return null
            val passwordSupplier = if (login) Callable { store.passwordForTick(settings.revision, isCurrent) } else null
            val result = runCatching {
                val response = tick(settings.username, passwordSupplier, settings.portalUrl, settings.discoveredPortalUrl, settings.revision, !showProgress)
                val json = JSONObject(response)
                json.getString("status") to (json.opt("discoveredPortalUrl") as? String)
            }
            val (status, learnedPortal) = result.getOrDefault("unstable" to null)
            if (!store.recordTick(settings.revision, status, learnedPortal, isCurrent)) return null
            result.getOrThrow()
            status
        }
}
