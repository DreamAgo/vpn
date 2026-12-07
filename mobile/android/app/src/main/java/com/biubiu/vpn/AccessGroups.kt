package com.biubiu.vpn

import org.json.JSONArray
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter

/** 当前账号的权限组。expiresAt 为 Unix 毫秒的独占截止时间；null 表示管理员手工分配、长期有效。 */
data class AccessGroup(val id: String, val name: String, val expiresAt: Long?) {
    enum class Tone { PERMANENT, OK, WARN, EXPIRED }
    data class Expiry(val tone: Tone, val label: String)

    fun expiry(now: Long, zone: ZoneId = ZoneId.systemDefault()): Expiry {
        val at = expiresAt ?: return Expiry(Tone.PERMANENT, "长期有效")
        val date = FORMAT.withZone(zone).format(Instant.ofEpochMilli(at))
        val left = at - now
        if (left <= 0) return Expiry(Tone.EXPIRED, "已于 $date 到期")
        val tone = if (left < WARN_DAYS * DAY) Tone.WARN else Tone.OK
        return Expiry(tone, "$date 到期 · ${remaining(left)}")
    }

    companion object {
        private const val DAY = 86_400_000L
        const val WARN_DAYS = 7L
        private val FORMAT = DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm")

        fun remaining(ms: Long): String = when {
            ms >= DAY -> "剩 ${ms / DAY} 天"
            ms >= 3_600_000L -> "剩 ${ms / 3_600_000L} 小时"
            else -> "剩 ${maxOf(1L, (ms + 59_999L) / 60_000L)} 分钟"
        }

        fun parse(items: JSONArray?): List<AccessGroup> {
            if (items == null) return emptyList()
            return (0 until items.length()).map { index ->
                val item = items.getJSONObject(index)
                AccessGroup(
                    item.getString("group_id"),
                    item.optString("group_name").ifBlank { item.getString("group_id") },
                    if (item.isNull("expires_at")) null else item.getLong("expires_at"),
                )
            }
        }
    }
}
