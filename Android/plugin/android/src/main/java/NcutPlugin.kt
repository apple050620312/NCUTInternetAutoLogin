package tw.edu.ncut.autologin.mobile

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.appcompat.app.AppCompatActivity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Executors

private const val RELEASES = "https://github.com/apple050620312/NCUTInternetAutoLogin/releases/latest"

@InvokeArg
class SaveArgs {
    var username: String = ""
    var password: String? = null
    var interval: Long = 30
    var portalUrl: String? = null
}

@TauriPlugin
class NcutPlugin(private val activity: Activity) : Plugin(activity) {
    private val store = Store(activity)
    private val executor = Executors.newSingleThreadExecutor()
    override fun onResume(activity: AppCompatActivity) {
        if (store.enabled) {
            try { ContextCompat.startForegroundService(activity, Intent(activity, NcutService::class.java)) }
            catch (_: Exception) { store.enabled = false; store.record("stopped") }
        }
    }
    private fun resolve(invoke: Invoke) { invoke.resolve(JSObject(store.snapshot().toString())) }
    @Command fun snapshot(invoke: Invoke) { resolve(invoke) }
    @Command fun save(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(SaveArgs::class.java)
            store.save(args.username.trim(), args.password, args.interval, args.portalUrl)
            if (store.enabled) ContextCompat.startForegroundService(activity, Intent(activity, NcutService::class.java))
            resolve(invoke)
        } catch (error: IllegalArgumentException) { invoke.reject(error.message ?: "請確認帳號設定") }
        catch (_: Exception) { invoke.reject("設定未儲存，請稍後重試") }
    }
    @Command fun start(invoke: Invoke) {
        if (store.username.isEmpty() || store.password().isNullOrEmpty()) { invoke.reject("請先儲存帳號與密碼"); return }
        if (Build.VERSION.SDK_INT >= 33 && ContextCompat.checkSelfPermission(activity, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            ActivityCompat.requestPermissions(activity, arrayOf(Manifest.permission.POST_NOTIFICATIONS), 204)
            invoke.reject("請允許連線通知後，再啟動自動連線"); return
        }
        try {
            store.enabled = true
            store.record("checking")
            ContextCompat.startForegroundService(activity, Intent(activity, NcutService::class.java))
            resolve(invoke)
        } catch (_: Exception) { store.enabled = false; invoke.reject("無法啟動自動連線，請稍後重試") }
    }
    @Command fun stop(invoke: Invoke) {
        store.enabled = false
        activity.stopService(Intent(activity, NcutService::class.java))
        store.record("stopped")
        resolve(invoke)
    }
    @Command fun check(invoke: Invoke) { network(invoke, false) }
    @Command fun connect(invoke: Invoke) { network(invoke, true) }
    private fun network(invoke: Invoke, login: Boolean) {
        val revision = store.settingsRevision
        executor.execute {
            try {
                NativeBridge.run(store, login, showProgress = true) { store.settingsRevision == revision }
                resolve(invoke)
            } catch (_: Exception) { invoke.reject("無法確認連線，請稍後重試") }
        }
    }
    // Runs apart from the login executor, so a slow release server cannot delay it.
    @Command fun latestVersion(invoke: Invoke) {
        Thread {
            try {
                val connection = URL("$RELEASES/download/latest.json").openConnection() as HttpURLConnection
                try {
                    connection.connectTimeout = 10_000
                    connection.readTimeout = 10_000
                    val manifest = JSONObject(connection.inputStream.bufferedReader().use { it.readText() })
                    invoke.resolve(JSObject().put("version", manifest.getString("version")))
                } finally { connection.disconnect() }
            } catch (_: Exception) { invoke.reject("無法檢查更新，請稍後重試") }
        }.start()
    }
    @Command fun openRelease(invoke: Invoke) {
        try {
            activity.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(RELEASES)))
            resolve(invoke)
        } catch (_: Exception) { invoke.reject("無法開啟下載頁面") }
    }
    @Command fun forget(invoke: Invoke) {
        store.enabled = false
        activity.stopService(Intent(activity, NcutService::class.java))
        try { store.forget(); resolve(invoke) } catch (_: Exception) { invoke.reject("無法移除帳號，請稍後重試") }
    }
}
