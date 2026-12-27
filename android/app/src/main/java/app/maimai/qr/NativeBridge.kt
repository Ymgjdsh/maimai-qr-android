package app.maimai.qr

import android.app.Application
import android.content.Context
import android.os.Handler
import android.os.Looper
import org.json.JSONObject

object NativeBridge {
    init { System.loadLibrary("maimai_bridge") }

    external fun nativeCreate(host: NativeHost, experimental: Boolean): Long
    external fun nativeClose(handle: Long)
    external fun nativeSetForeground(handle: Long, foreground: Boolean): Int
    external fun nativeStartLogin(handle: Long, confirmed: Boolean): Int
    external fun nativeRestoreSession(handle: Long): Int
    external fun nativeCancel(handle: Long): Int
    external fun nativeLoadOfficialMenu(handle: Long, account: String): Int
    external fun nativeRequestGameQr(handle: Long, generation: Int, slot: Int, confirmed: Boolean): Int
    external fun nativeFetchImage(handle: Long, reference: String): Int
    external fun nativeShowFixture(handle: Long, image: ByteArray): Int
    external fun nativeOfflineDiagnostics(handle: Long): Int
}

data class NativeEvent(val name: String, val fields: JSONObject, val image: ByteArray?)

internal val pendingAuthEnd = setOf(
    "session_saved", "session_saved_paused", "session_storage_error", "login_failed",
    "login_rejected", "login_expired", "login_cancelled", "login_cooldown", "login_issue_failed",
    "login_poll_failed", "login_exchange_failed", "login_network_timeout", "login_exchange_unknown",
    "login_service_rejected", "login_lan_failed", "login_certificate_error", "restore_existing_session",
    "native_unavailable", "login_offline_only", "online", "already_active", "idle", "account_restricted",
    "safeguard_storage_error", "session_restore_failed", "session_revalidation_required",
    "account_restriction_storage_error", "login_identity_mismatch",
)

class NativeHost internal constructor(private val context: Context, private val flowLog: FlowLog) {
    private val store = SessionStore(context)
    private val main = Handler(Looper.getMainLooper())
    var listener: ((NativeEvent) -> Unit)? = null
    // Only accessed on the main thread. Never put a login QR in a Bundle or on disk.
    internal var scanInProgress = false
        private set
    internal var scanImage: NativeEvent? = null
        private set
    internal var scanStatus: NativeEvent? = null
        private set

    internal fun beginScan() {
        scanInProgress = true
        scanImage = null
        scanStatus = null
    }

    internal fun acknowledgeFinishedScan() {
        if (!scanInProgress) scanStatus = null
    }

    @Suppress("unused") // JNI callback.
    fun onNativeEvent(name: String, fields: String, image: ByteArray?) {
        main.post {
            val value = runCatching { JSONObject(fields) }.getOrNull() ?: return@post
            if (BuildConfig.EXPERIMENTAL_LOGIN) {
                when (name) {
                    "status" -> flowLog.record(value.optString("code"))
                    "login_qr" -> flowLog.record("login_qr_ready")
                    "candidates" -> if ((value.optJSONArray("ids")?.length() ?: 0) > 0) flowLog.record("reply_image_candidate")
                    "image" -> if (value.optString("id") != "offline-fixture") flowLog.record("image_verified")
                }
            }
            val event = NativeEvent(name, value, image)
            if (scanInProgress) {
                when (name) {
                    "login_qr" -> {
                        scanImage = event
                        scanStatus = null
                    }
                    "status" -> {
                        scanStatus = event
                        if (value.optString("code") in pendingAuthEnd) {
                            scanInProgress = false
                            scanImage = null
                        }
                    }
                }
            }
            listener?.invoke(event)
        }
    }

    @Suppress("unused") // JNI callback. Exceptions signal a storage failure rather than an empty session.
    fun loadNativeData(kind: Int): ByteArray? = store.read(kind)

    @Suppress("unused") // JNI callback from the native worker, in an isolated storage namespace.
    fun runNativeStorageDiagnostics(): Boolean =
        Looper.myLooper() != Looper.getMainLooper() &&
            runCatching { SessionStore.diagnose(context) }.isSuccess

    @Suppress("unused") // JNI callback.
    fun saveNativeData(kind: Int, data: ByteArray): Boolean {
        return try {
            store.write(kind, data)
            true
        } catch (_: Exception) {
            false
        } finally {
            data.fill(0)
        }
    }
}

class QrApplication : Application() {
    internal lateinit var flowLog: FlowLog
        private set
    lateinit var host: NativeHost
        private set
    var handle: Long = 0
        private set

    override fun onCreate() {
        super.onCreate()
        flowLog = FlowLog(this)
        flowLog.record("app_started")
        host = NativeHost(this, flowLog)
        handle = try {
            NativeBridge.nativeCreate(host, BuildConfig.EXPERIMENTAL_LOGIN)
        } catch (_: LinkageError) {
            0
        }
        if (handle == 0L) flowLog.record("native_unavailable")
    }
}
