package com.biubiu.vpn

import android.net.Network
import org.json.JSONObject
import java.net.URL
import java.io.IOException
import java.security.SecureRandom
import java.net.HttpURLConnection

internal class GatewayPending : IOException("VPN 网关切换暂未就绪")
private class GatewayListMissing : IOException("VPN 网关列表不可用")
private class AccessGroupsUnsupported : IOException("服务器不支持查询权限组")
/** 该控制地址暂不可用（入口 502–504，或代际落后的旧主控制器），换下一个地址重试。 */
private class ControllerUnavailable(message: String) : IOException(message)

class ApiError(val code: Int, message: String) : Exception(message) {
    val fatal: Boolean get() = code in setOf(1002, 1004, 1007, 3002)
    val stopsTunnel: Boolean get() = fatal || code in setOf(1006, 2002, 6001)
}

/** One lock serializes refresh and all session changes; normal TLS verification stays enabled. */
class Api(private val vault: CredentialStore, private val exchange: ((String, JSONObject, String?) -> JSONObject)? = null) {
    @Volatile var network: Network? = null
    @Volatile private var connection: HttpURLConnection? = null
    @Volatile private var cancelled = false
    /** 最近一次控制面响应的时钟样本（Date 头与本机收发时间），供数据面校正混淆握手时间戳。 */
    @Volatile var clockSample: JSONObject? = null
        private set
    private var session = vault.read()
    /** 最近一次成功的控制地址；仅存内存，重启后从主地址开始。 */
    @Volatile private var activeOrigin: String? = null
    private val commitLock = Any()
    fun cancel() { synchronized(commitLock) { cancelled = true }; connection?.disconnect() }
    private fun save() { synchronized(commitLock) { check(!cancelled) { "操作已取消" }; vault.write(session) } }
    private fun clearSession() { synchronized(commitLock) { check(!cancelled) { "操作已取消" }; session = JSONObject(); vault.clear() } }
    @Synchronized fun saved(): JSONObject = JSONObject(session.toString())

    private fun deviceIdentity(server: String, username: String, previous: JSONObject): JSONObject {
        return synchronized(commitLock) {
            check(!cancelled) { "操作已取消" }
            vault.deviceIdentity(server, username) {
                val keys = if (previous.optString("server") == server && previous.optString("username") == username && previous.has("private")) previous
                    else Native.request("keys")
                JSONObject().put("private", keys.getString("private")).put("public", keys.getString("public"))
                    .put("deviceKey", keys.optString("deviceKey").ifBlank { ByteArray(32).also(SecureRandom()::nextBytes).toHex() })
            }
        }
    }

    private fun applyDeviceIdentity(identity: JSONObject) {
        session.put("private", identity.getString("private")).put("public", identity.getString("public"))
            .put("deviceKey", identity.getString("deviceKey"))
    }

    @Synchronized fun ensureDeviceIdentity() {
        if (!session.has("deviceKey")) {
            applyDeviceIdentity(deviceIdentity(session.getString("server"), session.getString("username"), session))
            save()
        }
    }
    @Synchronized fun login(server: String, username: String, password: String): Boolean {
        val url = URL(validServer(server))
        val previous = session
        session = JSONObject().put("server", url.toString().trimEnd('/'))
        try {
            val data = post("/auth/login", JSONObject().put("username", username).put("password", password), false)
            session.put("access", data.getString("access_token")).put("refresh", data.getString("refresh_token"))
                .put("mustChange", data.optBoolean("must_change_password"))
            applyDeviceIdentity(deviceIdentity(session.getString("server"), username, previous))
            session.put("username", username)
            save()
            return session.getBoolean("mustChange")
        } catch (e: Exception) { session = previous; throw e }
    }
    @Synchronized fun publicRequest(server: String, path: String, body: JSONObject = JSONObject(), method: String = "POST"): JSONObject {
        val previous = session
        session = JSONObject().put("server", validServer(server))
        try { return once(path, body, false, method) } finally { session = previous }
    }
    @Synchronized fun acceptFeishu(server: String, response: JSONObject) {
        val normalized = validServer(server)
        val previous = session
        try {
            val user = response.getString("username").also { require(it.isNotBlank()) }
            val login = response.getJSONObject("login")
            val identity = deviceIdentity(normalized, user, previous)
            session = JSONObject().put("server", normalized).put("username", user)
                .put("access", login.getString("access_token")).put("refresh", login.getString("refresh_token"))
                .put("mustChange", login.optBoolean("must_change_password"))
            applyDeviceIdentity(identity)
            save()
        } catch (e: Exception) { revokeFeishu(server, response); session = previous; throw e }
    }
    fun revokeFeishu(server: String, response: JSONObject) {
        val login = response.optJSONObject("login") ?: return
        try {
            val cleanup = Api(object : CredentialStore {
                override fun read() = JSONObject().put("server", server).put("access", login.getString("access_token")).put("refresh", login.getString("refresh_token"))
                override fun write(value: JSONObject) {}
                override fun clear() {}
            }, exchange).also { it.network = network }
            cleanup.logout()
        } catch (_: Exception) { /* best effort: never persist a late session */ }
    }
    /** 当前账号的权限组与到期时间；旧服务器无该接口时返回 null。只读查询：刷新出的令牌不落盘，避免与登出等会话变更竞争。 */
    fun accessGroups(via: Network? = network): List<AccessGroup>? {
        val snapshot = saved()
        if (!snapshot.has("refresh")) return null
        val reader = Api(object : CredentialStore {
            override fun read() = JSONObject(snapshot.toString())
            override fun write(value: JSONObject) {}
            override fun clear() {}
        }, exchange).also { it.network = via }
        return try { AccessGroup.parse(reader.post(ACCESS_GROUPS, JSONObject(), method = "GET").optJSONArray("items")) }
        catch (_: AccessGroupsUnsupported) { null }
    }
    private fun ensureResponseActive(path: String, response: JSONObject) {
        if (cancelled) { if (path == "/auth/feishu/poll") revokeFeishu(session.getString("server"), response.optJSONObject("data") ?: JSONObject()); error("操作已取消") }
    }
    companion object {
        private const val ACCESS_GROUPS = "/auth/me/groups"
        /** 会话中保存的备用控制地址（不含主地址 server），随账号一起清除。 */
        internal const val KEY_CONTROL_URLS = "controlUrls"
        private const val KEY_EPOCH = "controllerEpoch"
        private const val CONTROL_URLS_HEADER = "X-Vpn-Control-Urls"
        private const val EPOCH_HEADER = "X-Vpn-Controller-Epoch"
        internal const val MAX_CONTROL_ORIGINS = 8

        /** 从服务端通告中学习备用地址：同协议降级被拒绝（HTTPS 主地址只接受 HTTPS），去重，总数不超过 8。 */
        internal fun learnedOrigins(server: String, advertised: Iterable<String>): List<String> {
            val https = server.startsWith("https://")
            val origins = mutableListOf(server)
            for (raw in advertised) {
                val origin = try { validServer(raw) } catch (_: Exception) { continue }
                if (origins.size >= MAX_CONTROL_ORIGINS) break
                if ((!https || origin.startsWith("https://")) && origin !in origins) origins += origin
            }
            return origins.drop(1)
        }

        /** 依次尝试的地址：先用上次成功的，再按配置顺序轮转。 */
        internal fun attemptOrder(server: String, extras: List<String>, active: String?): List<String> {
            val origins = listOf(server) + extras.filter { it != server }
            val start = origins.indexOf(active).coerceAtLeast(0)
            return origins.indices.map { origins[(start + it) % origins.size] }
        }

        /** 连接层失败（拒绝、超时、DNS、连接重置）与入口网关错误才换地址；业务错误、重定向等照常抛出。 */
        internal fun shouldFailover(error: IOException): Boolean = error is ControllerUnavailable ||
            error is java.net.SocketException || error is java.net.SocketTimeoutException || error is java.net.UnknownHostException
        /** 数组型 data 包装为 {"items": [...]}，便于沿用对象返回值。 */
        private fun data(response: JSONObject): JSONObject = response.optJSONObject("data")
            ?: response.optJSONArray("data")?.let { JSONObject().put("items", it) } ?: JSONObject()
        fun validServer(input: String): String {
            val value = input.trim().trimEnd('/')
            val url = URL(if (value.contains("://")) value else "https://$value")
            require(url.protocol in setOf("http", "https") && url.host.isNotEmpty() && url.userInfo == null && url.query == null && url.ref == null && (url.path.isEmpty() || url.path == "/")) { "请输入 HTTP/HTTPS 服务器地址（不含路径）" }
            return url.toString().trimEnd('/')
        }
    }
    @Synchronized fun changePassword(old: String, new: String) {
        post("/auth/change-password", JSONObject().put("old_password", old).put("new_password", new))
        clearSession()
    }
    @Synchronized fun logout() {
        try { if (session.has("refresh")) post("/auth/logout", JSONObject().put("refresh_token", session.getString("refresh"))) }
        finally { clearSession() }
    }
    @Synchronized fun register(): JSONObject {
        check(!session.optBoolean("mustChange")) { "请先修改密码" }
        return post("/peers/register", JSONObject().put("wg_public_key", session.getString("public"))
            .put("device_name", "Android ${android.os.Build.MANUFACTURER} ${android.os.Build.MODEL}")
            .put("os_info", "Android ${android.os.Build.VERSION.RELEASE}").put("client_version", BuildConfig.VERSION_NAME)
            .put("capabilities", org.json.JSONArray().put("obfs-v1")))
    }
    @Synchronized fun heartbeat(): JSONObject = post("/peers/heartbeat", peerBody())
    private fun peerBody() = JSONObject().put("wg_public_key", session.getString("public"))
    @Synchronized internal fun candidates(): GatewayCandidates? = try {
        GatewayCandidates.parse(post("/cluster/candidates", peerBody()))
    } catch (_: GatewayListMissing) { null }
    @Synchronized internal fun selectGateway(choice: GatewayChoice): JSONObject =
        post("/cluster/connect", choice.addTo(peerBody())
            .put("client_version", BuildConfig.VERSION_NAME)
            .put("capabilities", org.json.JSONArray().put("obfs-v1")))
    @Synchronized internal fun confirmGateway(choice: GatewayChoice, quality: GatewayQualityStats? = null) {
        val body = choice.addTo(peerBody())
        if (quality != null) body.put("quality", quality.toJson())
        post("/cluster/confirm", body)
    }
    @Synchronized private fun post(path: String, body: JSONObject, auth: Boolean = true, method: String = "POST"): JSONObject {
        try { return once(path, body, auth, method) }
        catch (e: ApiError) {
            if (auth && e.code == 1002 && session.has("refresh")) {
                try {
                    val data = once("/auth/refresh", JSONObject().put("refresh_token", session.getString("refresh")), false)
                    session.put("access", data.getString("access_token"))
                    if (data.has("refresh_token")) session.put("refresh", data.getString("refresh_token"))
                    save()
                    return once(path, if (path == "/auth/logout") JSONObject().put("refresh_token", session.getString("refresh")) else body, true, method)
                } catch (refreshError: ApiError) {
                    if (refreshError.fatal) { clearSession() }
                    throw refreshError
                }
            }
            if (auth && e.fatal) { clearSession() }
            throw e
        }
    }
    private fun once(path: String, body: JSONObject, auth: Boolean, method: String = "POST"): JSONObject {
        check(!cancelled) { "操作已取消" }
        if (exchange != null) {
            val response = exchange.invoke(path, body, if (auth) session.getString("access") else null)
            ensureResponseActive(path, response)
            val code = response.getInt("code")
            if (code != 0) throw ApiError(code, response.optString("message", "请求失败 ($code)"))
            return data(response)
        }
        val physical = network ?: throw java.io.IOException("没有可用物理网络")
        val server = validServer(session.getString("server"))
        val extras = session.optJSONArray(KEY_CONTROL_URLS)?.let { list -> learnedOrigins(server, (0 until list.length()).map { list.optString(it) }) }.orEmpty()
        var failure: IOException? = null
        for (origin in attemptOrder(server, extras, activeOrigin)) {
            check(!cancelled) { "操作已取消" }
            try { return attempt(physical, server, origin, path, body, auth, method) }
            catch (e: IOException) { if (!shouldFailover(e)) throw e; failure = failure ?: e }
        }
        throw failure ?: IOException("没有可用的控制地址")
    }

    /** 记录可用地址与代际，并保存服务端通告的备用地址；只读副本（write 为空实现）不会落盘。 */
    private fun accept(server: String, origin: String, epoch: Long?, advertised: String?) {
        activeOrigin = origin
        var changed = false
        if (epoch != null && epoch > session.optLong(KEY_EPOCH, -1)) { session.put(KEY_EPOCH, epoch); changed = true }
        if (advertised != null) {
            val learned = learnedOrigins(server, advertised.split(','))
            val current = session.optJSONArray(KEY_CONTROL_URLS)?.let { list -> (0 until list.length()).map { list.optString(it) } }.orEmpty()
            if (learned != current) { session.put(KEY_CONTROL_URLS, org.json.JSONArray(learned)); changed = true }
        }
        if (changed && session.has("refresh")) {
            try { save() } catch (_: Exception) { /* 下次会话保存时一并写入 */ }
        }
    }

    private fun attempt(physical: Network, server: String, origin: String, path: String, body: JSONObject, auth: Boolean, method: String): JSONObject {
        val conn = physical.openConnection(URL(origin + "/api/v1" + path)) as HttpURLConnection
        connection = conn
        try {
            check(!cancelled) { "操作已取消" }
            conn.instanceFollowRedirects = false
            conn.connectTimeout = 10000; conn.readTimeout = 10000
            conn.requestMethod = method; conn.doOutput = method != "GET"
            conn.setRequestProperty("Content-Type", "application/json")
            if (auth) {
                conn.setRequestProperty("Authorization", "Bearer " + session.getString("access"))
                if (path.startsWith("/cluster/") || path == "/peers/register" || path == "/peers/heartbeat") {
                    session.optString("deviceKey").takeIf { it.isNotBlank() }?.let { conn.setRequestProperty("X-Vpn-Device-Key", it) }
                }
            }
            val sentMs = System.currentTimeMillis()
            if (method != "GET") conn.outputStream.use { it.write(body.toString().toByteArray(Charsets.UTF_8)) }
            val status = conn.responseCode
            val receivedMs = System.currentTimeMillis()
            val epoch = conn.getHeaderField(EPOCH_HEADER)?.trim()?.toLongOrNull()
            // 代际随会话保存，换服务器登录时自然清空。
            if (epoch != null && epoch < session.optLong(KEY_EPOCH, -1)) throw ControllerUnavailable("控制面代际过旧，已忽略")
            if (status in 502..504) throw ControllerUnavailable("控制面暂不可用 (HTTP $status)")
            accept(server, origin, epoch, conn.getHeaderField(CONTROL_URLS_HEADER))
            conn.date.takeIf { it > 0 }?.let { dateMs ->
                clockSample = JSONObject().put("date_ms", dateMs).put("sent_ms", sentMs).put("received_ms", receivedMs)
            }
            val legacySpa = status in 200..299 && conn.contentType?.substringBefore(';')?.trim().equals("text/html", ignoreCase = true)
            if (path == "/cluster/candidates" && (status == 404 || legacySpa)) throw GatewayListMissing()
            if (path == ACCESS_GROUPS && (status == 404 || legacySpa)) throw AccessGroupsUnsupported()
            if (status == 409 && (path == "/cluster/connect" || path == "/cluster/confirm")) throw GatewayPending()
            if (status in 300..399) throw java.io.IOException("服务器重定向被拒绝")
            val stream = if (status >= 400) conn.errorStream else conn.inputStream
            val text = stream?.use { stream ->
                val output = java.io.ByteArrayOutputStream(); val buffer = ByteArray(8192)
                while (true) { val count = stream.read(buffer); if (count < 0) break; require(output.size() + count <= 1048576) { "响应过大" }; output.write(buffer, 0, count) }
                output.toString("UTF-8") } ?: ""
            val result = try { JSONObject(text) } catch (_: Exception) {
                if (status == 401) throw ApiError(1002, "登录已过期")
                throw java.io.IOException("服务器响应无效 ($status)")
            }
            ensureResponseActive(path, result)
            val code = result.getInt("code")
            if (status == 409 && path == "/peers/register" && code == 6001) throw GatewayPending()
            if (code != 0) throw ApiError(code, result.optString("message", "请求失败 ($code)"))
            if (status !in 200..299) throw java.io.IOException("HTTP $status")
            return data(result)
        } finally { conn.disconnect(); if (connection === conn) connection = null }
    }
}
