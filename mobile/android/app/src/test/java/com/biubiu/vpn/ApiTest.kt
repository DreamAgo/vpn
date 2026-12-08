package com.biubiu.vpn

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.util.concurrent.CountDownLatch

class ApiTest {
    @Test fun explicitHttpOriginIsAcceptedButUnsafeAddressesAreRejected() {
        assertEquals("http://vpn.example:8080", Api.validServer(" http://vpn.example:8080/ "))
        assertEquals("https://vpn.example", Api.validServer("vpn.example"))
        for (bad in listOf("ftp://vpn.example", "http://u:p@vpn.example", "http://vpn.example/path", "http://vpn.example?q=1", "http://vpn.example#x")) {
            try { Api.validServer(bad); fail(bad) } catch (_: IllegalArgumentException) {} catch (_: java.net.MalformedURLException) {}
        }
    }

    private class MemoryStore : CredentialStore {
        var value = JSONObject().put("server", "https://example.com").put("access", "old").put("refresh", "refresh").put("public", "public")
        var writes = 0
        override fun read() = JSONObject(value.toString())
        override fun write(value: JSONObject) { this.value = JSONObject(value.toString()); writes++ }
        override fun clear() { value = JSONObject() }
    }
    private fun ok(data: JSONObject? = JSONObject()) = JSONObject().put("code", 0).put("data", data ?: JSONObject.NULL)
    private fun expired() = JSONObject().put("code", 1002)
    @Test fun cancelledCompletedFeishuLoginRevokesNewSessionWithoutPersisting() {
        val store = MemoryStore(); val entered = CountDownLatch(1); val release = CountDownLatch(1)
        var revoked = false
        val api = Api(store) { path, body, _ ->
            if (path == "/auth/feishu/poll") {
                entered.countDown(); release.await()
                ok(JSONObject().put("status", "complete").put("username", "real-user").put("login", JSONObject().put("access_token", "new-access").put("refresh_token", "new-refresh")))
            } else {
                assertEquals("/auth/logout", path); assertEquals("new-refresh", body.getString("refresh_token")); revoked = true; ok()
            }
        }
        val worker = Thread { try { api.publicRequest("https://example.com", "/auth/feishu/poll") } catch (_: Exception) {} }.apply { start() }
        assertTrue(entered.await(5, java.util.concurrent.TimeUnit.SECONDS)); api.cancel(); release.countDown(); worker.join(5000)
        assertFalse(worker.isAlive); assertTrue(revoked); assertEquals(0, store.writes); assertEquals("refresh", store.value.getString("refresh"))
    }
    @Test fun failedFeishuPersistenceRevokesIssuedSessionAndKeepsPrevious() {
        val previous = JSONObject().put("server", "https://example.com").put("username", "real-user").put("private", "private").put("public", "public").put("refresh", "old-refresh")
        var revoked = false
        val api = Api(object : CredentialStore {
            override fun read() = previous
            override fun write(value: JSONObject) { throw java.io.IOException("storage failure") }
            override fun clear() { fail("must not clear existing account") }
        }) { path, body, _ -> assertEquals("/auth/logout", path); assertEquals("new-refresh", body.getString("refresh_token")); revoked = true; ok() }
        try { api.acceptFeishu("https://example.com", JSONObject().put("username", "real-user").put("login", JSONObject().put("access_token", "new-access").put("refresh_token", "new-refresh"))); fail() } catch (_: java.io.IOException) {}
        assertTrue(revoked); assertEquals("old-refresh", api.saved().getString("refresh"))
    }
    @Test fun feishuUsesServerUsernameAndReusesOnlyMatchingKeys() {
        val store = MemoryStore(); store.value.put("username", "real-user").put("private", "old-private")
        val api = Api(store)
        api.acceptFeishu("https://example.com", JSONObject().put("username", "real-user").put("login", JSONObject().put("access_token", "new-access").put("refresh_token", "new-refresh")))
        assertEquals("real-user", store.value.getString("username")); assertEquals("new-refresh", store.value.getString("refresh")); assertEquals("old-private", store.value.getString("private"))
    }
    @Test fun gatewayConnectSendsCompatibilityFieldsButConfirmationDoesNot() {
        val requests = mutableMapOf<String, JSONObject>()
        val api = Api(MemoryStore()) { path, body, _ -> requests[path] = body; ok() }
        val choice = GatewayChoice("branch-gateway", 9)
        api.selectGateway(choice)
        api.confirmGateway(choice)
        val connect = requests.getValue("/cluster/connect")
        assertEquals(BuildConfig.VERSION_NAME, connect.getString("client_version"))
        assertEquals("obfs-v1", connect.getJSONArray("capabilities").getString(0))
        val confirmation = requests.getValue("/cluster/confirm")
        assertEquals("branch-gateway", confirmation.getString("gateway_id"))
        assertEquals(9L, confirmation.getLong("revision"))
        assertFalse(confirmation.has("client_version"))
        assertFalse(confirmation.has("capabilities"))
        assertFalse(confirmation.has("quality"))
    }
    @Test fun gatewayQualityReportsUseTheConfirmedGatewayRevisionAndNullableLatency() {
        val requests = mutableListOf<JSONObject>()
        val api = Api(MemoryStore()) { path, body, _ ->
            assertEquals("/cluster/confirm", path)
            requests.add(body)
            ok()
        }
        val choice = GatewayChoice("east", 12)
        api.confirmGateway(choice, GatewayQualityStats(0L, 10))
        api.confirmGateway(choice, GatewayQualityStats(null, 100))
        assertTrue(requests.all { it.getString("gateway_id") == choice.id && it.getLong("revision") == choice.revision })
        assertEquals(0L, requests[0].getJSONObject("quality").getLong("rtt_ms"))
        assertEquals(10, requests[0].getJSONObject("quality").getInt("loss_pct"))
        assertTrue(requests[1].getJSONObject("quality").isNull("rtt_ms"))
        assertEquals(100, requests[1].getJSONObject("quality").getInt("loss_pct"))
    }
    @Test fun expiredAccessRefreshesOnceAndRetriesWithNewToken() {
        val store = MemoryStore(); val calls = mutableListOf<String>()
        val api = Api(store) { path, _, token ->
            calls.add(path)
            if (path == "/auth/refresh") ok(JSONObject().put("access_token", "new"))
            else if (token == "old") expired() else ok(null)
        }
        assertEquals(0, api.heartbeat().length())
        assertEquals(listOf("/peers/heartbeat", "/auth/refresh", "/peers/heartbeat"), calls)
        assertEquals("new", store.value.getString("access"))
    }
    @Test fun accessGroupsRefreshesWithoutPersistingTokens() {
        val store = MemoryStore(); val calls = mutableListOf<String>()
        val api = Api(store) { path, _, token ->
            calls.add(path)
            when {
                path == "/auth/refresh" -> ok(JSONObject().put("access_token", "new"))
                token == "old" -> expired()
                else -> JSONObject().put("code", 0).put("data", org.json.JSONArray()
                    .put(JSONObject().put("group_id", "g1").put("group_name", "研发").put("expires_at", 1_800_000_000_000L))
                    .put(JSONObject().put("group_id", "g2").put("group_name", "办公网").put("expires_at", JSONObject.NULL)))
            }
        }
        val groups = api.accessGroups()!!
        assertEquals(listOf("研发", "办公网"), groups.map { it.name })
        assertEquals(listOf(1_800_000_000_000L, null), groups.map { it.expiresAt })
        assertEquals(listOf("/auth/me/groups", "/auth/refresh", "/auth/me/groups"), calls)
        assertEquals(0, store.writes)
        assertEquals("old", api.saved().getString("access"))
    }
    @Test fun failedRefreshClearsSessionAndDoesNotLoop() {
        val store = MemoryStore(); var count = 0
        val api = Api(store) { _, _, _ -> count++; expired() }
        try { api.heartbeat(); fail() } catch (e: ApiError) { assertTrue(e.fatal) }
        assertEquals(2, count); assertEquals(0, store.value.length())
    }
    @Test fun revokedSessionClearsCredentialsWithoutRefresh() {
        val store = MemoryStore(); var count = 0
        val api = Api(store) { _, _, _ -> count++; JSONObject().put("code", 1007) }
        try { api.heartbeat(); fail() } catch (_: ApiError) {}
        assertEquals(1, count); assertEquals(0, store.value.length())
    }
    @Test fun passwordChangeClearsRevokedTokens() {
        val store = MemoryStore()
        val api = Api(store) { path, body, _ -> assertEquals("/auth/change-password", path); assertEquals("new password", body.getString("new_password")); ok(null) }
        api.changePassword("old password", "new password")
        assertEquals(0, store.value.length()); assertEquals(0, api.saved().length())
    }
    @Test fun cancellationDuringRefreshCannotPersistTokens() {
        val store = MemoryStore(); val entered = CountDownLatch(1); val release = CountDownLatch(1)
        val api = Api(store) { path, _, _ ->
            if (path == "/auth/refresh") { entered.countDown(); release.await(); ok(JSONObject().put("access_token", "new")) } else expired()
        }
        var failure: Exception? = null
        val worker = Thread { try { api.heartbeat() } catch (e: Exception) { failure = e } }.apply { start() }
        assertTrue(entered.await(5, java.util.concurrent.TimeUnit.SECONDS))
        api.cancel(); release.countDown(); worker.join(5000)
        assertFalse(worker.isAlive); assertTrue(failure is IllegalStateException); assertEquals(0, store.writes)
    }
    @Test fun networkFailureDoesNotEraseRefreshToken() {
        val store = MemoryStore(); val api = Api(store) { _, _, _ -> throw java.io.IOException("offline") }
        try { api.heartbeat(); fail() } catch (_: java.io.IOException) {}
        assertEquals("refresh", store.value.getString("refresh"))
    }
    @Test fun logoutUsesRotatedRefreshTokenAfterRetry() {
        val store = MemoryStore(); var logoutCalls = 0
        val api = Api(store) { path, body, token ->
            if (path == "/auth/refresh") ok(JSONObject().put("access_token", "new").put("refresh_token", "rotated"))
            else {
                logoutCalls++
                if (token == "old") expired() else { assertEquals("rotated", body.getString("refresh_token")); ok(null) }
            }
        }
        api.logout(); assertEquals(2, logoutCalls); assertEquals(0, store.value.length())
    }

    @Test fun cancelledLogoutFinallyCannotClearNewCredentials() {
        val store = MemoryStore()
        val api = Api(store) { _, _, _ -> ok(null) }
        api.cancel()
        store.value.put("access", "new-session")
        try { api.logout(); fail() } catch (_: IllegalStateException) {}
        assertEquals("new-session", store.value.getString("access"))
    }
    @Test fun lateFatalResponseAfterCancellationCannotClearStore() {
        val store = MemoryStore(); val entered = CountDownLatch(1); val release = CountDownLatch(1)
        val api = Api(store) { _, _, _ -> entered.countDown(); release.await(); JSONObject().put("code", 1007) }
        val worker = Thread { try { api.heartbeat() } catch (_: Exception) {} }.apply { start() }
        assertTrue(entered.await(5, java.util.concurrent.TimeUnit.SECONDS))
        api.cancel(); store.value.put("access", "new-session"); release.countDown(); worker.join(5000)
        assertFalse(worker.isAlive); assertEquals("new-session", store.value.getString("access"))
    }

    @Test fun standbyOriginsKeepSchemeAndLimit() {
        val server = "https://a.example"
        assertEquals(listOf("https://b.example:8443"),
            Api.learnedOrigins(server, listOf(" https://a.example/ ", "http://c.example", "https://b.example:8443", "https://b.example:8443", "ftp://d.example", "https://e.example/path")))
        assertEquals(listOf("http://c.example", "https://b.example"), Api.learnedOrigins("http://a.example", listOf("http://c.example", "https://b.example")))
        val many = (1..20).map { "https://n$it.example" }
        assertEquals(Api.MAX_CONTROL_ORIGINS - 1, Api.learnedOrigins(server, many).size)
    }
    @Test fun attemptsStartFromLastWorkingOrigin() {
        val extras = listOf("https://b.example", "https://c.example")
        assertEquals(listOf("https://a.example", "https://b.example", "https://c.example"), Api.attemptOrder("https://a.example", extras, null))
        assertEquals(listOf("https://b.example", "https://c.example", "https://a.example"), Api.attemptOrder("https://a.example", extras, "https://b.example"))
        assertEquals(listOf("https://a.example", "https://b.example", "https://c.example"), Api.attemptOrder("https://a.example", extras, "https://gone.example"))
    }
    @Test fun onlyTransportFailuresSwitchOrigin() {
        assertTrue(Api.shouldFailover(java.net.ConnectException("refused")))
        assertTrue(Api.shouldFailover(java.net.SocketTimeoutException("timeout")))
        assertTrue(Api.shouldFailover(java.net.UnknownHostException("dns")))
        assertFalse(Api.shouldFailover(GatewayPending()))
        assertFalse(Api.shouldFailover(java.io.IOException("服务器重定向被拒绝")))
    }
}
