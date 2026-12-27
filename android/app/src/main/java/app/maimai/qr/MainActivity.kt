package app.maimai.qr

import android.app.Activity
import android.app.AlertDialog
import android.app.Dialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.os.PersistableBundle
import android.os.SystemClock
import android.util.Log
import android.view.Gravity
import android.view.View
import android.view.WindowInsets
import android.view.WindowManager
import android.widget.Button
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.io.ByteArrayOutputStream
import java.util.concurrent.Executors
import org.json.JSONArray
import org.json.JSONObject

class MainActivity : Activity() {
    private val app get() = application as QrApplication
    private val worker = Executors.newSingleThreadExecutor()
    private lateinit var status: TextView
    private lateinit var menuText: TextView
    private lateinit var account: EditText
    private lateinit var loadMenu: Button
    private lateinit var click: Button
    private lateinit var copy: Button
    private lateinit var demoButton: Button
    private lateinit var importButton: Button
    private lateinit var diagnosticButton: Button
    private var loginButton: Button? = null
    private var restoreButton: Button? = null
    private var cancelButton: Button? = null
    private var exportLogButton: Button? = null
    private lateinit var candidates: LinearLayout
    private lateinit var loginImage: ImageView
    private lateinit var pass: DxPassCard
    private var passDialog: Dialog? = null
    private var reopenPass = false
    private lateinit var payload: TextView
    private lateinit var limitsText: TextView
    private var online = false
    private var menu: Pair<Int, Int>? = null
    private var current: String? = null
    private var visible = false
    private var limitsReady = false
    private var storageBlocked = false
    private var observationUntil = 0L
    private var cooldownUntil = 0L
    private var restrictedUntil = 0L
    private var needsRevalidation = false
    private var menuPending = false
    private var clickPending = false
    private val requestedImages = mutableSetOf<String>()
    private val refreshLimits = Runnable { updateButtons() }
    private var imageGeneration = 0
    private var loginPending = false
    private var scanPending = false
    private var loginCooldownUntil = 0L
    private val listener: (NativeEvent) -> Unit = ::render

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(24), dp(20), dp(24), dp(24))
        }
        val scroll = ScrollView(this).apply { addView(column) }
        setContentView(scroll)
        @Suppress("DEPRECATION")
        scroll.setOnApplyWindowInsetsListener { _, insets ->
            if (Build.VERSION.SDK_INT >= 30) {
                val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
                column.setPadding(dp(24) + bars.left, dp(20) + bars.top,
                    dp(24) + bars.right, dp(24) + bars.bottom)
            } else {
                column.setPadding(dp(24), dp(20) + insets.systemWindowInsetTop,
                    dp(24), dp(24) + insets.systemWindowInsetBottom)
            }
            insets
        }
        column.label("舞萌二维码", 26f)
        status = column.label(
            when {
                app.handle == 0L -> "Rust 桥接未加载。"
                BuildConfig.EXPERIMENTAL_LOGIN -> "实验登录默认关闭。仅限隔离测试小号，可能触发风控或限制。"
                else -> "离线验证版：可打开本地二维码，或运行内置样例。"
            }, 16f)
        if (BuildConfig.EXPERIMENTAL_LOGIN) {
            loginButton = column.action("启用一次扫码登录") { confirmLogin(restore = false) }
            restoreButton = column.action("恢复本地测试会话") { confirmLogin(restore = true) }
            cancelButton = column.action("取消扫码") {
                if (dispatch { NativeBridge.nativeCancel(it) }) status.text = "正在停止扫码。"
            }
            exportLogButton = column.action("导出脱敏日志") { exportLog() }
        }
        limitsText = column.label("", 14f).apply { visibility = View.GONE }
        diagnosticButton = column.action("运行真机离线诊断") {
            if (dispatch { NativeBridge.nativeOfflineDiagnostics(it) }) status.text = "正在检查 JNI 和本地存储。"
        }
        demoButton = column.action("运行内置二维码样例") { demo() }
        importButton = column.action("打开本地二维码图片") { chooseImage() }

        column.label("公众号 · 待真机核验", 20f)
        account = EditText(this).also {
            it.hint = "已核实的公众号原始 ID（gh_…）"
            it.isSingleLine = true
            it.isSaveEnabled = false
            column.addView(it)
        }
        loadMenu = column.action("只读加载菜单") {
            menu = null
            val id = account.text.toString().trim()
            menuPending = dispatch { NativeBridge.nativeLoadOfficialMenu(it, id) }
            updateButtons()
        }
        menuText = column.label("尚未核实服务端菜单类型。", 15f)
        click = column.action("提交一次玩家二维码请求") { confirmClick() }
        candidates = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        column.addView(candidates)
        loginImage = ImageView(this).apply {
            contentDescription = "微信扫码登录二维码"
            scaleType = ImageView.ScaleType.FIT_CENTER
            adjustViewBounds = true
            maxHeight = dp(300)
            visibility = View.GONE
        }
        if (BuildConfig.EXPERIMENTAL_LOGIN) {
            column.addView(loginImage, column.indexOfChild(limitsText), LinearLayout.LayoutParams(-1, -2))
        }
        pass = DxPassCard(this)
        column.addView(pass, LinearLayout.LayoutParams(dp(244), -2).apply {
            gravity = Gravity.CENTER_HORIZONTAL
            topMargin = dp(8)
        })
        payload = column.label("", 16f)
        copy = column.action("复制二维码字符串") { copyPayload() }
        app.host.listener = listener
        updateButtons()
    }

    override fun onStart() {
        super.onStart()
        visible = true
        if (BuildConfig.EXPERIMENTAL_LOGIN && app.handle != 0L) {
            if (app.host.scanInProgress && !scanPending) {
                scanPending = true
                loginPending = true
                app.host.scanImage?.let(::render)
            }
            app.host.scanStatus?.let { renderStatus(it.fields.optString("code")) }
            app.host.acknowledgeFinishedScan()
            limitsReady = false
            dispatch { NativeBridge.nativeSetForeground(it, true) }
        }
        if (reopenPass) {
            reopenPass = false
            pass.performClick()
        }
        updateButtons()
    }

    override fun onStop() {
        visible = false
        reopenPass = passDialog?.isShowing == true
        passDialog?.dismiss()
        limitsText.removeCallbacks(refreshLimits)
        if (BuildConfig.EXPERIMENTAL_LOGIN && app.handle != 0L) {
            NativeBridge.nativeSetForeground(app.handle, false)
            val wasOnline = online || (loginPending && !scanPending)
            val wasWaiting = clickPending || (current == null && candidates.childCount > 0)
            online = false
            if (!scanPending) loginPending = false
            menuPending = false
            clickPending = false
            menu = null
            menuText.text = "恢复会话后，请重新只读加载菜单。"
            candidates.removeAllViews()
            requestedImages.clear()
            if (!scanPending && wasWaiting) {
                status.text = "图片尚未取回，后台已停止接收。结果未知，不会自动补发。"
            } else if (!scanPending && wasOnline) {
                status.text = if (current == null) "已退出联网界面。返回后可手动恢复本地会话。"
                              else "已显示的舞萌二维码仍可查看。联网会话可手动恢复。"
            }
        }
        super.onStop()
    }

    override fun onDestroy() {
        passDialog?.dismiss()
        if (app.host.listener === listener) app.host.listener = null
        worker.shutdownNow()
        super.onDestroy()
    }

    private fun updateButtons() {
        val ready = app.handle != 0L
        val now = SystemClock.elapsedRealtime()
        val restricted = restrictedUntil > now
        val allowed = ready && visible && limitsReady && !storageBlocked && !restricted
        val observing = observationUntil > now
        val cooling = cooldownUntil > now
        loginButton?.isEnabled = allowed && !online && !loginPending && loginCooldownUntil <= now
        restoreButton?.isEnabled = allowed && !online && !loginPending
        cancelButton?.isEnabled = ready && visible && scanPending
        exportLogButton?.isEnabled = visible && !loginPending
        diagnosticButton.isEnabled = ready && !loginPending
        demoButton.isEnabled = ready && !loginPending
        importButton.isEnabled = ready && !loginPending
        account.isEnabled = allowed && online && !loginPending && !menuPending
        loadMenu.isEnabled = allowed && online && !loginPending && !menuPending && !clickPending
        click.isEnabled = allowed && online && menu != null && !observing && !cooling && !clickPending
        copy.isEnabled = current != null && !loginPending
        limitsText.removeCallbacks(refreshLimits)
        if (BuildConfig.EXPERIMENTAL_LOGIN) {
            limitsText.text = when {
                storageBlocked -> "安全状态无法保存或读取。联网操作已停止。"
                restricted -> "账号受限保护中：约 ${(restrictedUntil - now + 3_599_999) / 3_600_000} 小时后才可手动重新验证。"
                !online && !loginPending && loginCooldownUntil > now -> "下次可手动申请登录码：${(loginCooldownUntil - now + 999) / 1000} 秒后。"
                needsRevalidation -> "会话需重新验证。请手动恢复，或在需要时用同一隔离小号扫码。"
                online && observing -> "观察模式：约 ${(observationUntil - now + 3_599_999) / 3_600_000} 小时后可请求二维码；现在可只读查看菜单。"
                cooling -> "单次请求冷却中，剩余 ${(cooldownUntil - now + 999) / 1000} 秒。只读刷新不会解除冷却。"
                else -> ""
            }
            limitsText.visibility = if (limitsText.text.isEmpty()) View.GONE else View.VISIBLE
            val next = listOf(restrictedUntil, observationUntil, cooldownUntil, loginCooldownUntil).filter { it > now }.minOrNull()
            if (visible && next != null) {
                val tick = if (!online && !restricted && loginCooldownUntil > now) 1_000L else 60_000L
                limitsText.postDelayed(refreshLimits, (next - now).coerceAtMost(tick))
            }
        }
    }

    private fun confirmLogin(restore: Boolean) {
        if (!BuildConfig.EXPERIMENTAL_LOGIN || loginPending || !visible || !limitsReady || storageBlocked ||
            restrictedUntil > SystemClock.elapsedRealtime()) return
        AlertDialog.Builder(this)
            .setTitle(if (restore) "联网恢复测试会话" else "联网请求一次登录二维码")
            .setMessage("仅限隔离测试小号，可能触发风控或限制。此 Android 实验配置尚未获服务端验证。")
            .setNegativeButton("取消", null)
            .setPositiveButton("确认联网") { _, _ ->
                if (restore) {
                    loginPending = dispatch { NativeBridge.nativeRestoreSession(it) }
                    updateButtons()
                } else if (loginButton?.isEnabled == true && dispatch { NativeBridge.nativeStartLogin(it, true) }) {
                    app.host.beginScan()
                    loginPending = true
                    scanPending = true
                    clearPass()
                    updateButtons()
                }
            }.show()
    }

    private fun dispatch(action: (Long) -> Int): Boolean {
        val rc = if (app.handle != 0L) action(app.handle) else -1
        if (rc == 0) return true
        status.text = when (rc) {
            -2 -> "输入无效或文件超出限制。"
            -3 -> "正在处理，请稍后。"
            -4 -> "请在二维码界面内操作。"
            else -> "Rust 桥接未就绪。"
        }
        return false
    }

    private fun confirmClick() {
        val selected = menu ?: return
        AlertDialog.Builder(this)
            .setTitle("只发送一次请求")
            .setMessage("请核实这是 Click 类型的「玩家二维码」菜单，且预期回复聊天图片。只提交一次，最多等待 30 秒，至少 5 分钟内不能再次发送。")
            .setNegativeButton("取消", null)
            .setPositiveButton("确认并提交") { _, _ ->
                if (!click.isEnabled || menu != selected) return@setPositiveButton
                if (dispatch { NativeBridge.nativeRequestGameQr(it, selected.first, selected.second, true) }) {
                    clickPending = true
                    updateButtons()
                }
            }.show()
    }

    private fun render(event: NativeEvent) {
        if (BuildConfig.EXPERIMENTAL_LOGIN && !visible && event.name != "limits" &&
            !(scanPending && event.name in setOf("status", "login_qr"))) return
        when (event.name) {
            "diagnostic" -> {
                val jni = event.fields.optBoolean("jni") && android.os.Looper.myLooper() == android.os.Looper.getMainLooper()
                val storage = event.fields.optBoolean("storage")
                Log.i("MaimaiOfflineCheck", "jni_attach_detach_and_main=$jni keystore_and_atomic_cursor=$storage")
                status.text = "JNI / 主线程：${if (jni) "通过" else "失败"}；本地存储：${if (storage) "通过" else "失败"}。"
            }
            "status" -> {
                renderStatus(event.fields.optString("code"))
                if (visible) app.host.acknowledgeFinishedScan()
            }
            "limits" -> {
                val now = SystemClock.elapsedRealtime()
                observationUntil = now + event.fields.optLong("observationMs").coerceIn(0L, 86_400_000L)
                cooldownUntil = now + event.fields.optLong("cooldownMs").coerceIn(0L, 360_000L)
                restrictedUntil = now + event.fields.optLong("restrictedMs").coerceIn(0L, 86_400_000L)
                loginCooldownUntil = now + event.fields.optLong("loginCooldownMs").coerceIn(0L, 300_000L)
                needsRevalidation = event.fields.optBoolean("needsRevalidation")
                limitsReady = true
                updateButtons()
            }
            "menu" -> renderMenu(event.fields)
            "candidates" -> {
                candidates.removeAllViews()
                val ids = event.fields.optJSONArray("ids") ?: return
                if (ids.length() > 0 && current == null) status.text = "收到候选图片，点下方按钮下载并打开 DXPASS。"
                for (i in 0 until ids.length()) {
                    val id = ids.optString(i)
                    val button = candidates.action("下载候选图片 ${i + 1}") {}
                    button.isEnabled = id !in requestedImages
                    button.setOnClickListener {
                        if (id !in requestedImages && dispatch { NativeBridge.nativeFetchImage(it, id) }) {
                            requestedImages.add(id)
                            button.isEnabled = false
                        }
                    }
                }
            }
            "image" -> if (!loginPending) {
                event.image?.let { display(it, event.fields.optString("id") == "offline-fixture") }
            }
            "login_qr" -> if (scanPending) event.image?.let { bytes ->
                current = null
                payload.text = ""
                loginImage.setImageBitmap(BitmapFactory.decodeByteArray(bytes, 0, bytes.size))
                loginImage.visibility = View.VISIBLE
                status.text = "请使用隔离测试号扫码确认。切回本页可继续确认同一次扫码。"
                updateButtons()
            }
        }
    }

    private fun renderMenu(fields: JSONObject) {
        menuPending = false
        val buttons = fields.optJSONArray("buttons") ?: JSONArray()
        val listed = mutableListOf<String>()
        val eligible = mutableListOf<Int>()
        fun read(items: JSONArray, indent: String) {
            for (i in 0 until items.length()) {
                val item = items.optJSONObject(i) ?: continue
                val name = item.optString("name")
                val kind = item.optString("kind")
                listed += "$indent$name · $kind"
                if (name == "玩家二维码" && kind == "click") eligible += item.optInt("slot", -1)
                item.optJSONArray("children")?.let { read(it, "$indent  ") }
            }
        }
        read(buttons, "")
        menu = eligible.singleOrNull()?.takeIf { it >= 0 }?.let { fields.optInt("generation") to it }
        val displayName = fields.optString("displayName").ifEmpty { fields.optString("account") }
        val items = listed.joinToString("\n").ifEmpty { "没有可显示的菜单。" }
        menuText.text = "$displayName\n$items"
        status.text = if (menu != null) "菜单类型为 Click，等待确认图片回复依据。"
                      else "未找到唯一符合条件的 Click 菜单，已停止。"
        if (BuildConfig.EXPERIMENTAL_LOGIN) app.flowLog.record(if (menu == null) "menu_not_click" else "menu_click")
        updateButtons()
    }

    private fun renderStatus(code: String) {
        if (loginPending && code in pendingAuthEnd) {
            loginPending = false
            scanPending = false
            loginImage.setImageDrawable(null)
            loginImage.visibility = View.GONE
        }
        when (code) {
            "online", "already_active" -> online = true
            "account_restricted", "account_restriction_storage_error", "safeguard_storage_error",
            "session_revalidation_required", "session_restore_failed", "session_renewing",
            "session_required", "session_storage_error" -> {
                online = false
                menu = null
                menuPending = false
                clickPending = false
                candidates.removeAllViews()
                clearPass()
            }
        }
        if (code == "safeguard_storage_error" || code == "account_restriction_storage_error") storageBlocked = true
        if (code == "menu_unavailable" || code == "reply_in_progress") menuPending = false
        if (code in setOf("click_rejected", "click_unknown", "click_preflight_failed", "observation_hold",
                "click_accepted", "click_cooldown", "menu_unconfirmed", "reply_unknown", "reply_window_complete")) {
            clickPending = false
        }
        status.text = when (code) {
            "login_offline_only" -> "离线版不会联网登录。"
            "login_starting" -> "正在请求一次登录二维码。"
            "login_scanned" -> "已扫码。请在扫码的微信设备上点确认，并让此 App 保持前台。"
            "login_lan_waiting" -> "微信要求局域网验证。请让两台设备保持在同一 Wi‑Fi，等待本次验证完成。"
            "login_lan_failed" -> "微信要求的局域网验证未完成。已停止联网，不会自动重试。"
            "login_approved" -> "已收到微信确认，正在建立本地会话。"
            "login_service_rejected" -> "微信服务端拒绝了本次登录。已停止联网，不会再次请求确认。"
            "login_issue_failed" -> "未能申请登录二维码。请检查网络。"
            "login_poll_failed" -> "登录确认阶段失败，尚未建立会话。"
            "login_exchange_failed" -> "已收到微信确认，但建立会话失败。"
            "login_exchange_unknown" -> "微信确认后建立会话超时，结果未知。不会自动重发。"
            "login_network_timeout" -> "登录连接超时，尚未建立会话。"
            "login_certificate_error" -> "连接证书与服务地址不符，已停止。"
            "login_rejected" -> "登录验证未获批准，已停止。"
            "login_failed" -> "登录请求未完成，已停止；没有自动重试。"
            "login_identity_mismatch" -> "验证设备或账号与已保存会话不一致，已停止。"
            "login_expired" -> "登录二维码已过期，已停止。"
            "login_cancelled" -> "已取消扫码。"
            "login_cooldown" -> "申请登录码冷却中。倒计时结束后可手动申请。"
            "session_saved" -> "测试会话已加密保存，正在连接。"
            "session_saved_paused" -> "测试会话已加密保存。请手动恢复本地会话。"
            "session_restoring" -> "正在核验本地测试会话。"
            "session_restore_failed" -> "无法恢复本地会话。请先检查网络。"
            "session_revalidation_required" -> "会话过期或需重新验证。请手动使用同一隔离测试小号。"
            "session_renewed" -> "已续期并保存原设备会话。"
            "restore_existing_session" -> "已有本地测试会话，请使用恢复入口。"
            "online", "already_active" -> "已连接。可只读加载公众号菜单。"
            "menu_loading" -> "正在只读加载公众号菜单。"
            "menu_unconfirmed" -> "只允许提交已核实的 Click 菜单。"
            "menu_unavailable" -> "未能只读加载菜单。核对公众号 ID 和关注状态。"
            "click_preparing" -> "正在同步并记录本次请求的位置。"
            "click_sending" -> {
                requestedImages.clear()
                clearPass()
                "正在提交单次请求。"
            }
            "click_accepted" -> "点击已受理，等待候选图片。"
            "click_unknown" -> "结果未知。继续等待图片，不会自动重试。"
            "click_rejected" -> "提交被拒绝，未自动重试。"
            "click_cooldown" -> "仍在等待回复或冷却中，未提交。"
            "click_preflight_failed" -> "无法建立接收连接或保存同步位置。请检查网络和本地存储。"
            "reply_unknown", "reply_interrupted_unknown" -> "结果未知：未收到可用回复。请检查网络或只读刷新；冷却期间不会重新提交。"
            "reply_in_progress" -> "仍在等待本次回复，窗口结束后可只读刷新。"
            "reply_not_image" -> {
                menu = null
                candidates.removeAllViews()
                clearPass()
                "公众号回复不是图片（文本、卡片或链接）。已停止，请核对菜单。"
            }
            "reply_window_complete" -> if (current != null) "已识别舞萌二维码，可展示或复制。" else "等待结束。请从候选图片中选择。"
            "observation_hold" -> "账号正处于观察期，仅允许只读操作。"
            "account_restricted" -> "服务端拒绝登录或会话。已停止所有联网操作并开启 24 小时保护；到期才可手动重新验证。"
            "account_restriction_storage_error" -> "检测到服务端拒绝，但无法保存限制。本次运行已停止联网，请勿继续登录。"
            "safeguard_storage_error" -> "无法读取或保存安全限制，已停止联网。"
            "session_renewing" -> "正在尝试本地会话续期。"
            "session_required" -> "需要已连接的隔离测试会话。"
            "session_storage_error" -> "无法读写会话或同步记录。"
            "image_downloading" -> "正在下载并校验候选图片。"
            "image_unavailable" -> "图片无效、超出限制或已失效。"
            "native_unavailable" -> "Rust 运行时不可用。"
            "idle" -> "没有已保存的测试会话；如未被限制，请用扫码登录。"
            "no_login_in_progress" -> "没有正在进行的登录。"
            else -> "当前操作未能完成。"
        }
        updateButtons()
    }

    private fun display(bytes: ByteArray, offline: Boolean) {
        val generation = ++imageGeneration
        current = null
        payload.text = ""
        pass.clear()
        updateButtons()
        status.text = "正在识别图片。"
        worker.execute {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            val w = bounds.outWidth
            val h = bounds.outHeight
            val bitmap = if (w > 0 && h > 0 && w.toLong() * h <= 12_000_000) {
                val opts = BitmapFactory.Options().apply {
                    while (w / inSampleSize.coerceAtLeast(1) > 2400 || h / inSampleSize.coerceAtLeast(1) > 2400) {
                        inSampleSize = inSampleSize.coerceAtLeast(1) * 2
                    }
                }
                BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts)
            } else null
            val found = bitmap?.let {
                runCatching {
                    val pixels = IntArray(it.width * it.height)
                    it.getPixels(pixels, 0, it.width, 0, 0, it.width, it.height)
                    QrDecoder.decode(pixels, it.width, it.height)
                }.getOrNull()
            }
            runOnUiThread {
                if (isDestroyed || generation != imageGeneration) return@runOnUiThread
                current = found?.takeIf(QrDecoder::isGamePayload)
                pass.show(bitmap, current != null, offline)
                if (bitmap != null) {
                    pass.setOnClickListener { showFullPass(bitmap, offline) }
                    if (current != null) showFullPass(bitmap, offline)
                } else {
                    pass.setOnClickListener(null)
                }
                payload.text = current ?: ""
                if (!offline && BuildConfig.EXPERIMENTAL_LOGIN) {
                    app.flowLog.record(if (current == null) "zxing_unexpected_image" else "zxing_game_qr_ready")
                    pass.requestRectangleOnScreen(android.graphics.Rect(0, 0, pass.width, pass.height), false)
                }
                status.text = when {
                    bitmap == null -> "无法读取原图。"
                    found == null -> "图片中没有识别出二维码。"
                    current == null -> "识别到二维码，但不是预期的 SGWCMAID 格式。"
                    offline -> "本地图片已离线识别。"
                    else -> "已识别候选舞萌二维码。"
                }
                updateButtons()
            }
        }
    }

    private fun clearPass() {
        reopenPass = false
        passDialog?.dismiss()
        imageGeneration++
        current = null
        payload.text = ""
        pass.clear()
        pass.setOnClickListener(null)
    }

    private fun showFullPass(bitmap: Bitmap, offline: Boolean) {
        if (!visible || isDestroyed) return
        passDialog?.dismiss()
        val dialog = Dialog(this, android.R.style.Theme_Material_NoActionBar)
        val body = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.rgb(15, 25, 41))
        }
        val card = DxPassCard(this)
        card.show(bitmap, current != null, offline)
        body.addView(card, LinearLayout.LayoutParams(-1, 0, 1f))
        val actions = LinearLayout(this).apply { gravity = Gravity.CENTER }
        actions.action("返回") { dialog.dismiss() }
        if (current != null) {
            val copyButton = Button(this).apply {
                text = "复制二维码字符串"
                setOnClickListener {
                    copyPayload()
                    text = "已复制"
                }
            }
            actions.addView(copyButton, LinearLayout.LayoutParams(-2, -2))
        }
        body.addView(actions, LinearLayout.LayoutParams(-1, -2))
        dialog.setContentView(body)
        dialog.window?.apply {
            addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
        passDialog = dialog
        dialog.setOnDismissListener { if (passDialog === dialog) passDialog = null }
        dialog.show()
        dialog.window?.setLayout(-1, -1)
    }

    private fun demo() {
        worker.execute {
            val size = 384
            val png = ByteArrayOutputStream()
            Bitmap.createBitmap(QrDecoder.samplePixels(size), size, size, Bitmap.Config.ARGB_8888)
                .compress(Bitmap.CompressFormat.PNG, 100, png)
            submitLocal(png.toByteArray())
        }
    }

    @Suppress("DEPRECATION")
    private fun exportLog() {
        if (!BuildConfig.EXPERIMENTAL_LOGIN || loginPending) return
        val report = app.flowLog.report()
        AlertDialog.Builder(this)
            .setTitle("导出脱敏日志")
            .setItems(arrayOf("保存为 .txt 文件", "复制日志文本", "通过系统分享文本")) { _, option ->
                when (option) {
                    0 -> startActivityForResult(Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                        addCategory(Intent.CATEGORY_OPENABLE)
                        type = "text/plain"
                        putExtra(Intent.EXTRA_TITLE, "maimai-flow-log.txt")
                    }, EXPORT_LOG)
                    1 -> {
                        val clip = ClipData.newPlainText("舞萌阶段日志", report)
                        getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
                        status.text = "已复制脱敏日志，可以粘贴发送。"
                    }
                    2 -> startActivity(Intent.createChooser(Intent(Intent.ACTION_SEND).apply {
                        type = "text/plain"
                        putExtra(Intent.EXTRA_TEXT, report)
                    }, "分享舞萌阶段日志"))
                }
            }
            .setNegativeButton("取消", null)
            .show()
    }

    @Suppress("DEPRECATION")
    private fun chooseImage() {
        startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            type = "image/*"
            addCategory(Intent.CATEGORY_OPENABLE)
        }, PICK_IMAGE)
    }

    @Deprecated("Activity file picker result")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == EXPORT_LOG && BuildConfig.EXPERIMENTAL_LOGIN) {
            if (resultCode != RESULT_OK) return
            val target = data?.data ?: return
            val report = app.flowLog.report()
            worker.execute {
                val saved = runCatching {
                    checkNotNull(contentResolver.openOutputStream(target, "wt")).bufferedWriter().use { it.write(report) }
                }.isSuccess
                runOnUiThread {
                    if (!isDestroyed) status.text = if (saved) "已保存脱敏日志。" else "无法保存日志，请选择复制日志文本。"
                }
            }
            return
        }
        if (requestCode != PICK_IMAGE || resultCode != RESULT_OK) return
        val uri = data?.data ?: return
        worker.execute {
            val result = runCatching {
                contentResolver.openInputStream(uri)?.use { stream ->
                    val contents = ByteArrayOutputStream()
                    val buffer = ByteArray(8192)
                    while (true) {
                        val length = stream.read(buffer)
                        if (length < 0) break
                        check(contents.size() + length <= QrDecoder.MAX_BYTES)
                        contents.write(buffer, 0, length)
                    }
                    contents.toByteArray()
                }
            }.getOrNull()
            if (result != null) submitLocal(result)
            else runOnUiThread { if (!isDestroyed) status.text = "无法读取本地图片或图片过大。" }
        }
    }

    private fun submitLocal(bytes: ByteArray) = runOnUiThread {
        if (!isDestroyed) dispatch { NativeBridge.nativeShowFixture(it, bytes) }
    }

    private fun copyPayload() {
        val value = current ?: return
        val clip = ClipData.newPlainText("舞萌二维码", value)
        if (Build.VERSION.SDK_INT >= 24) {
            clip.description.extras = PersistableBundle().apply {
                putBoolean("android.content.extra.IS_SENSITIVE", true)
            }
        }
        getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        status.text = "已复制二维码字符串。"
    }

    private fun dp(size: Int) = (size * resources.displayMetrics.density).toInt()

    private fun LinearLayout.label(value: String, size: Float): TextView = TextView(context).also {
        it.text = value
        it.textSize = size
        it.setPadding(0, dp(8), 0, dp(8))
        addView(it)
    }

    private fun LinearLayout.action(value: String, run: () -> Unit): Button = Button(context).also {
        it.text = value
        it.setOnClickListener { run() }
        addView(it)
    }

    private companion object {
        const val PICK_IMAGE = 100
        const val EXPORT_LOG = 101
    }
}
