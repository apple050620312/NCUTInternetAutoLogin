package tw.edu.ncut.autologin.mobile

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import org.json.JSONArray
import org.json.JSONObject
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal class NetworkSettings(
    val revision: Long,
    val username: String,
    val portalUrl: String,
    val discoveredPortalUrl: String,
)

class Store(context: Context) {
    companion object {
        private val lock = Any()
        // Both the activity and foreground service use the same preferences.
        private var revision = 0L
        // The last stored value known to decrypt, so status polling skips the Keystore.
        private var readablePassword: String? = null
    }
    private val prefs = context.getSharedPreferences("ncut", Context.MODE_PRIVATE)
    internal val settingsRevision: Long get() = synchronized(lock) { revision }
    var enabled: Boolean
        get() = prefs.getBoolean("enabled", false)
        set(value) = synchronized(lock) {
            prefs.edit().putBoolean("enabled", value).apply()
            revision++
        }
    val username: String get() = prefs.getString("username", "") ?: ""
    val interval: Long get() = prefs.getLong("interval", 30)
    val status: String get() = prefs.getString("status", "stopped") ?: "stopped"
    private val portalUrl: String get() = prefs.getString("portal_url", "").orEmpty()
    private val discoveredPortalUrl: String get() = prefs.getString("discovered_portal_url", "").orEmpty()

    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey("ncut.credentials.v1", null) as? SecretKey)?.let { return it }
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply {
            init(KeyGenParameterSpec.Builder("ncut.credentials.v1", KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM).setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build())
        }.generateKey()
    }
    fun password(): String? = runCatching {
        val stored = prefs.getString("password", null) ?: return null
        val parts = stored.split(':', limit = 2)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, Base64.decode(parts[0], Base64.NO_WRAP)))
        String(cipher.doFinal(Base64.decode(parts[1], Base64.NO_WRAP)), Charsets.UTF_8)
    }.getOrNull()

    private fun hasPassword(): Boolean {
        val stored = prefs.getString("password", null) ?: return false
        if (stored != readablePassword) {
            if (password() == null) return false
            readablePassword = stored
        }
        return true
    }

    fun save(username: String, password: String?, interval: Long, portalUrl: String?) {
        require(username.isNotBlank() && username.length <= 256) { "請輸入校園帳號" }
        require(interval in 15..3600) { "檢查間隔須介於 15 至 3600 秒" }
        val normalizedPortal = portalUrl?.let { address ->
            NativeBridge.normalizePortalUrl(address)
                ?: throw IllegalArgumentException("請輸入完整的 HTTP 或 HTTPS 校園入口網址")
        }
        synchronized(lock) {
            val secret = password?.takeIf { it.isNotEmpty() } ?: if (username == this.username) password() else null
            require(!secret.isNullOrEmpty()) { "請輸入密碼" }
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, key())
            val encrypted = Base64.encodeToString(cipher.iv, Base64.NO_WRAP) + ":" + Base64.encodeToString(cipher.doFinal(secret.toByteArray(Charsets.UTF_8)), Base64.NO_WRAP)
            val editor = prefs.edit().putString("username", username).putString("password", encrypted).putLong("interval", interval)
            normalizedPortal?.let { editor.putString("portal_url", it) }
            revision++
            check(editor.commit()) { "設定未儲存，請稍後重試" }
        }
    }

    internal fun networkSettings(showProgress: Boolean, isCurrent: () -> Boolean): NetworkSettings? =
        synchronized(lock) {
            if (!isCurrent()) return null
            if (showProgress) recordLocked("checking")
            NetworkSettings(revision, username, portalUrl, discoveredPortalUrl)
        }

    internal fun passwordForTick(revisionAtStart: Long, isCurrent: () -> Boolean): String? =
        synchronized(lock) {
            if (revisionAtStart != revision || !isCurrent()) return null
            password()
        }

    internal fun recordTick(revisionAtStart: Long, status: String, learnedPortal: String?, isCurrent: () -> Boolean): Boolean =
        synchronized(lock) {
            if (revisionAtStart != revision || !isCurrent()) return false
            recordLocked(status, learnedPortal?.takeIf { portalUrl.isEmpty() })
            true
        }

    fun record(status: String) = synchronized(lock) { recordLocked(status) }

    private fun recordLocked(status: String, learnedPortal: String? = null) {
        val history = runCatching { JSONArray(prefs.getString("history", "[]")) }.getOrDefault(JSONArray())
        if (status != this.status) {
            history.put(JSONObject().put("at", System.currentTimeMillis() / 1000).put("status", status))
            while (history.length() > 100) history.remove(0)
        }
        val editor = prefs.edit().putString("status", status).putString("history", history.toString())
        learnedPortal?.let { editor.putString("discovered_portal_url", it) }
        editor.apply()
    }

    fun snapshot(): JSONObject = synchronized(lock) {
        JSONObject().put("username", username).put("interval", interval)
            .put("portalUrl", portalUrl).put("discoveredPortalUrl", discoveredPortalUrl)
            .put("enabled", enabled).put("status", status).put("hasPassword", hasPassword())
            .put("history", runCatching { JSONArray(prefs.getString("history", "[]")) }.getOrDefault(JSONArray()))
    }

    fun forget() = synchronized(lock) {
        revision++
        check(prefs.edit().clear().commit())
        val keyStore = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        keyStore.deleteEntry("ncut.credentials.v1")
    }
}
