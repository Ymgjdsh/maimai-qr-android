package app.maimai.qr

import android.content.Context
import android.util.Log
import java.time.Instant

internal class FlowLog(context: Context) {
    private val preferences = context.getSharedPreferences("flow_log.v1", Context.MODE_PRIVATE)
    private val entries = ArrayDeque<Entry>()

    init {
        preferences.getString("entries", null)?.lineSequence()?.mapNotNull { line ->
            val separator = line.indexOf(' ')
            if (separator < 0) return@mapNotNull null
            val stage = line.substring(separator + 1)
            if (stage !in stages) return@mapNotNull null
            val time = line.substring(0, separator).toLongOrNull()?.takeIf { it in 0L..253_402_300_799L }
                ?: return@mapNotNull null
            Entry(time, stage)
        }?.toList()?.takeLast(MAX_EVENTS)?.let(entries::addAll)
    }

    @Synchronized
    fun record(stage: String) {
        if (!BuildConfig.EXPERIMENTAL_LOGIN || stage !in stages) return
        Log.i("MaimaiFlow", stage)
        if (entries.size == MAX_EVENTS) entries.removeFirst()
        entries.addLast(Entry(Instant.now().epochSecond, stage))
        preferences.edit().putString("entries", entries.joinToString("\n") { "${it.time} ${it.stage}" }).apply()
    }

    @Synchronized
    fun report(): String = buildString {
        appendLine("MaimaiFlow · ${BuildConfig.VERSION_NAME}")
        appendLine("UTC · App stage events only · last $MAX_EVENTS")
        for ((time, stage) in entries) {
            appendLine("${Instant.ofEpochSecond(time)} $stage")
        }
    }

    private data class Entry(val time: Long, val stage: String)

    private companion object {
        const val MAX_EVENTS = 96
        val stages = setOf(
            "app_started", "native_unavailable", "login_qr_ready", "login_starting", "login_scanned",
            "login_rejected", "login_failed", "login_expired", "login_cooldown", "login_lan_waiting",
            "login_lan_failed", "login_approved", "login_service_rejected", "login_certificate_error",
            "login_issue_failed", "login_poll_failed", "login_network_timeout", "login_exchange_unknown",
            "login_exchange_failed", "login_cancelled", "login_identity_mismatch", "session_saved", "session_saved_paused",
            "session_restoring", "session_renewing", "session_renewed", "session_revalidation_required",
            "session_restore_failed", "session_storage_error", "restore_existing_session", "online",
            "account_restricted", "account_restriction_storage_error", "safeguard_storage_error",
            "observation_hold", "menu_loading", "menu_unconfirmed", "menu_unavailable", "menu_not_click",
            "menu_click", "click_preparing", "click_sending", "click_accepted", "click_unknown",
            "click_rejected", "click_preflight_failed", "click_cooldown", "reply_unknown",
            "reply_interrupted_unknown", "reply_not_image", "reply_window_complete", "reply_image_candidate",
            "image_downloading", "image_unavailable", "image_verified", "zxing_unexpected_image",
            "zxing_game_qr_ready",
        )
    }
}
