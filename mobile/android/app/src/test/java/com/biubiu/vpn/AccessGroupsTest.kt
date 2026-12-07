package com.biubiu.vpn

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.time.ZoneId

class AccessGroupsTest {
    private val zone = ZoneId.of("Asia/Shanghai")
    private val day = 86_400_000L
    private val now = java.time.ZonedDateTime.of(2026, 12, 7, 10, 0, 0, 0, zone).toInstant().toEpochMilli()

    @Test fun parsesManualGroupsAsPermanent() {
        val items = JSONArray()
            .put(JSONObject().put("group_id", "g1").put("group_name", "研发").put("expires_at", now + 3 * day))
            .put(JSONObject().put("group_id", "g2").put("group_name", "办公网").put("expires_at", JSONObject.NULL))
            .put(JSONObject().put("group_id", "g3").put("group_name", "旧服务"))
        val groups = AccessGroup.parse(items)
        assertEquals(listOf(now + 3 * day, null, null), groups.map { it.expiresAt })
        assertEquals(AccessGroup.Expiry(AccessGroup.Tone.PERMANENT, "长期有效"), groups[1].expiry(now, zone))
        assertTrue(AccessGroup.parse(null).isEmpty())
    }

    @Test fun expiryWarnsWithinSevenDaysAndMarksPastGrants() {
        assertEquals(AccessGroup.Expiry(AccessGroup.Tone.WARN, "2026-12-10 10:00 到期 · 剩 3 天"), AccessGroup("g", "g", now + 3 * day).expiry(now, zone))
        assertEquals(AccessGroup.Tone.OK, AccessGroup("g", "g", now + 30 * day).expiry(now, zone).tone)
        assertEquals(AccessGroup.Expiry(AccessGroup.Tone.EXPIRED, "已于 2026-12-06 10:00 到期"), AccessGroup("g", "g", now - day).expiry(now, zone))
        assertEquals(AccessGroup.Tone.EXPIRED, AccessGroup("g", "g", now).expiry(now, zone).tone)
        assertEquals("剩 5 小时", AccessGroup.remaining(5 * 3_600_000L + 1))
        assertEquals("剩 2 分钟", AccessGroup.remaining(90_000L))
    }
}
