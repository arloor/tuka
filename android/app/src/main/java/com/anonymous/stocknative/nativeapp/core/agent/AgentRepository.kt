package com.anonymous.stocknative.nativeapp.core.agent

import com.anonymous.stocknative.nativeapp.core.data.SessionStore
import com.anonymous.stocknative.nativeapp.core.network.ApiException
import java.io.EOFException
import java.io.IOException
import java.net.SocketTimeoutException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.add
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import okio.BufferedSource
import okhttp3.Call
import okhttp3.Callback
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.MultipartBody
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response

/**
 * AI 助手接口仓库：
 * - 内置默认云端目标走 android-bff `/api/agent/tuka/...` 代理并校验移动账号登录态；
 * - 自定义目标直连对应 Tuka 守护进程（`/api/chat/` 与 `/healthz`）。
 */
class AgentRepository(
    httpClient: OkHttpClient,
    private val json: Json,
    private val targetStore: TukaTargetStore,
    private val sessionStore: SessionStore,
) {
    private val httpClient = httpClient.newBuilder()
        .connectTimeout(10, TimeUnit.SECONDS)
        // Rollback may wait up to 15 seconds for the active run to stop.
        .readTimeout(35, TimeUnit.SECONDS)
        .writeTimeout(120, TimeUnit.SECONDS)
        .build()

    /** 快速健康探测客户端：离线目标在 8s 内快速失败，不长时间阻塞切换体验。 */
    private val probeClient = httpClient.newBuilder()
        .connectTimeout(5, TimeUnit.SECONDS)
        .readTimeout(8, TimeUnit.SECONDS)
        .callTimeout(10, TimeUnit.SECONDS)
        .build()

    /** SSE 需要无限读取超时，单独派生一个 client（用于 /api/chat/run_sse）。 */
    private val sseClient = httpClient.newBuilder()
        .connectTimeout(10, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.SECONDS)
        .build()

    /**
     * 全局事件流（/api/chat/events）服务端每 25s 发送 `: ping` 保活；
     * 超过 55s 无任何字节即判定连接失效，避免远端离线/休眠导致半开 TCP 永久挂死。
     */
    private val globalSseClient = httpClient.newBuilder()
        .connectTimeout(10, TimeUnit.SECONDS)
        .readTimeout(GLOBAL_SSE_READ_TIMEOUT_SECONDS, TimeUnit.SECONDS)
        .build()

    private val healthRegistry = TukaTargetHealthRegistry()
    val targetHealth: StateFlow<Map<String, TukaTargetHealth>> = healthRegistry.healthByTargetId

    fun getTargetHealth(target: TukaTarget): TukaTargetHealth? = healthRegistry.get(target)

    data class TargetSettingsUpdate(
        val targetId: String,
        val baseUrl: String,
        val settings: AgentSettings,
    )

    private val _settingsUpdates = MutableSharedFlow<TargetSettingsUpdate>(extraBufferCapacity = 8)
    val settingsUpdates: SharedFlow<TargetSettingsUpdate> = _settingsUpdates.asSharedFlow()

    fun recordTargetOnline(
        target: TukaTarget,
        capabilities: TukaCapabilitiesResponse? = null,
        latencyMs: Long? = null,
    ) {
        healthRegistry.recordOnline(target, capabilities = capabilities, latencyMs = latencyMs)
    }

    /** 探测指定 TukaTarget 的健康状态与延迟，并同步写入共享健康缓存。 */
    suspend fun probeTargetHealth(
        target: TukaTarget,
        markChecking: Boolean = true,
    ): TukaTargetHealth = withContext(Dispatchers.IO) {
        val normalizedUrl = normalizeTukaBaseUrl(target.baseUrl)
        if (normalizedUrl.isEmpty()) {
            return@withContext healthRegistry.recordFailure(
                target = target,
                state = TukaConnectionState.OFFLINE,
                message = "尚未配置有效的 Tuka 连接地址",
            )
        }
        val bearer = try {
            resolveBearerToken(target)
        } catch (err: ApiException) {
            val isAuth = err.statusCode == 401 || err.statusCode == 403
            return@withContext healthRegistry.recordFailure(
                target = target,
                state = if (isAuth) TukaConnectionState.AUTH_ERROR else TukaConnectionState.OFFLINE,
                message = err.message,
                requiresLogin = isAuth && target.usesMobileSessionAuth,
            )
        }
        if (markChecking) {
            healthRegistry.markChecking(target)
        }
        val startedNs = System.nanoTime()
        try {
            val request = Request.Builder()
                .url("$normalizedUrl/api/chat/capabilities")
                .header("Authorization", "Bearer $bearer")
                .get()
                .build()
            val body = execute(request, client = probeClient)
            val latencyMs = ((System.nanoTime() - startedNs) / 1_000_000L).coerceAtLeast(1L)
            val caps = json.decodeFromString<TukaCapabilitiesResponse>(body)
            healthRegistry.recordOnline(target, capabilities = caps, latencyMs = latencyMs)
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (err: Throwable) {
            val latencyMs = ((System.nanoTime() - startedNs) / 1_000_000L).coerceAtLeast(1L)
            val statusCode = (err as? ApiException)?.statusCode
            val isAuth = statusCode == 401 || statusCode == 403
            val requiresLogin = isAuth && target.usesMobileSessionAuth
            val msg = when {
                requiresLogin -> err.message ?: "登录状态已失效，请重新登录后使用云端默认 Tuka"
                isAuth -> err.message ?: "目标 Tuka 鉴权失败，请检查 Token"
                else -> err.message ?: "无法连接到目标 Tuka"
            }
            healthRegistry.recordFailure(
                target = target,
                state = if (isAuth) TukaConnectionState.AUTH_ERROR else TukaConnectionState.OFFLINE,
                message = msg,
                requiresLogin = requiresLogin,
                latencyMs = latencyMs,
            )
        }
    }

    /** 并发探测所有已配置目标的健康状态，每个目标独立回调更新 targetHealth。 */
    suspend fun probeAllTargets(targets: List<TukaTarget>) = coroutineScope {
        targets.map { target ->
            async {
                runCatching { probeTargetHealth(target, markChecking = true) }
            }
        }.awaitAll()
        Unit
    }

    private fun resolveBearerToken(target: TukaTarget): String {
        if (target.usesMobileSessionAuth) {
            return target.resolveBearerToken(sessionStore.getToken())
                ?: throw ApiException("请先登录账号后再使用默认云端 Tuka", statusCode = 401)
        }
        return target.resolveBearerToken(null)
            ?: throw ApiException("尚未配置有效的 Tuka 连接目标，请先设置地址与 Token。")
    }

    private fun requireTarget(): TukaTarget {
        val target = targetStore.currentTarget()
        if (normalizeTukaBaseUrl(target.baseUrl).isEmpty()) {
            throw ApiException("尚未配置有效的 Tuka 连接目标，请先设置地址。")
        }
        resolveBearerToken(target)
        return target
    }

    private fun Request.Builder.withTukaAuth(target: TukaTarget): Request.Builder =
        header("Authorization", "Bearer ${resolveBearerToken(target)}")

    /** 探测指定 Tuka 目标的连通性与能力（用于新增/编辑目标时的“测试连接”）。 */
    suspend fun testTarget(baseUrl: String, token: String): TukaCapabilitiesResponse =
        withContext(Dispatchers.IO) {
            val normalized = normalizeTukaBaseUrl(baseUrl)
            if (normalized.isEmpty()) {
                throw ApiException("请输入有效的 http:// 或 https:// 地址")
            }
            val trimmedToken = token.trim()
            if (trimmedToken.length < MIN_TUKA_TOKEN_LENGTH) {
                throw ApiException("Token 至少需要 $MIN_TUKA_TOKEN_LENGTH 位字符")
            }
            val probeTarget = TukaTarget(
                id = "probe",
                name = "probe",
                baseUrl = normalized,
                token = trimmedToken,
            )
            execute(Request.Builder().url("${probeTarget.baseUrl}/healthz").get().build(), client = probeClient)
            val capReq = Request.Builder()
                .url("${probeTarget.baseUrl}/api/chat/capabilities")
                .withTukaAuth(probeTarget)
                .get()
                .build()
            json.decodeFromString<TukaCapabilitiesResponse>(execute(capReq, client = probeClient))
        }

    suspend fun getCapabilities(target: TukaTarget = requireTarget()): TukaCapabilitiesResponse =
        withContext(Dispatchers.IO) {
            val request = Request.Builder()
                .url("${target.baseUrl}/api/chat/capabilities")
                .withTukaAuth(target)
                .get()
                .build()
            json.decodeFromString<TukaCapabilitiesResponse>(execute(request, client = probeClient))
        }

    suspend fun listSessions(
        query: String = "",
        cursor: String? = null,
        limit: Int = 20,
        starredOnly: Boolean = false,
        target: TukaTarget = requireTarget(),
    ): SessionListResponse = withContext(Dispatchers.IO) {
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addQueryParameter("limit", limit.toString())
            .addQueryParameter("archived", "false")
            .apply {
                if (query.isNotBlank()) addQueryParameter("q", query.trim())
                if (!cursor.isNullOrBlank()) addQueryParameter("cursor", cursor)
            }
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .get()
            .build()
        val body = execute(request)
        val parsed = json.decodeFromString<SessionListResponse>(body)
        val normalized = parsed.sessions.map { item ->
            item.copy(starred = item.isPinned, pinned = item.isPinned)
        }
        val filtered = if (starredOnly) normalized.filter { it.isPinned } else normalized
        parsed.copy(
            sessions = filtered,
            nextCursor = parsed.nextCursor?.takeIf { it.isNotBlank() },
        )
    }

    suspend fun getSession(sessionId: String): SessionDetailResponse = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .get()
            .build()
        val body = execute(request)
        json.decodeFromString<SessionDetailResponse>(body)
    }

    suspend fun listProjects(target: TukaTarget = requireTarget()): List<AgentProject> =
        withContext(Dispatchers.IO) {
            val request = Request.Builder()
                .url("${target.baseUrl}/api/chat/projects")
                .withTukaAuth(target)
                .get()
                .build()
            json.decodeFromString<AgentProjectListResponse>(execute(request)).projects
        }

    suspend fun getSettings(target: TukaTarget = requireTarget()): AgentSettings = withContext(Dispatchers.IO) {
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/models")
            .withTukaAuth(target)
            .get()
            .build()
        val catalog = json.decodeFromString<AgentModelCatalogResponse>(execute(request))
        val names = catalog.models.map { it.name }.ifEmpty { listOf(AGENT_MODEL_DEEPSEEK) }
        val defaultModel = catalog.defaultModel.takeIf { it.isNotBlank() && it in names }
            ?: names.first()
        AgentSettings(
            defaultModel = defaultModel,
            models = names,
            modelInfos = catalog.models,
        )
    }

    suspend fun updateDefaultModel(model: String): AgentSettings = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject { put("defaultModel", model) }.toString()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/settings")
            .withTukaAuth(target)
            .put(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        val updated = getSettings(target = target)
        _settingsUpdates.tryEmit(
            TargetSettingsUpdate(
                targetId = target.id,
                baseUrl = target.baseUrl,
                settings = updated,
            ),
        )
        updated
    }

    suspend fun listSkills(): AgentSkillListResponse = AgentSkillListResponse(emptyList())

    suspend fun getSkill(name: String): AgentSkillDetailResponse = AgentSkillDetailResponse(null)

    suspend fun listSchedules(): AgentScheduleListResponse = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/schedules")
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<AgentScheduleListResponse>(execute(request))
    }

    suspend fun createSchedule(draft: AgentScheduleDraft): AgentSchedule = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/schedules")
            .withTukaAuth(target)
            .post(json.encodeToString(draft).toRequestBody(JSON_MEDIA_TYPE))
            .build()
        json.decodeFromString<AgentScheduleResponse>(execute(request)).schedule
            ?: throw ApiException("创建定时任务失败")
    }

    suspend fun updateSchedule(id: Long, draft: AgentScheduleDraft): AgentSchedule =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val request = Request.Builder()
                .url("${target.baseUrl}/api/chat/schedules/$id")
                .withTukaAuth(target)
                .put(json.encodeToString(draft).toRequestBody(JSON_MEDIA_TYPE))
                .build()
            json.decodeFromString<AgentScheduleResponse>(execute(request)).schedule
                ?: throw ApiException("更新定时任务失败")
        }

    suspend fun deleteSchedule(id: Long) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/schedules/$id")
            .withTukaAuth(target)
            .delete()
            .build()
        execute(request)
        Unit
    }

    suspend fun runSchedule(id: Long): AgentSchedule = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/schedules/$id/run")
            .withTukaAuth(target)
            .post("".toRequestBody(JSON_MEDIA_TYPE))
            .build()
        json.decodeFromString<AgentScheduleResponse>(execute(request)).schedule
            ?: throw ApiException("执行定时任务失败")
    }

    /** 当前 Tuka 目标的全部长期记忆（元数据，不含正文）。 */
    suspend fun listMemories(): AgentMemoryListResponse = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/memories")
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<AgentMemoryListResponse>(execute(request))
    }

    suspend fun readMemory(path: String): AgentMemoryFile = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url(memoryFileUrl(target, path))
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<AgentMemoryFile>(execute(request))
    }

    /** 新建时 expectedRevision 为空；修改必须带上读取到的 revision，过期返回 409。 */
    suspend fun writeMemory(path: String, content: String, expectedRevision: String) =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val payload = buildJsonObject {
                put("content", content)
                put("expectedRevision", expectedRevision)
            }.toString()
            val request = Request.Builder()
                .url(memoryFileUrl(target, path))
                .withTukaAuth(target)
                .put(payload.toRequestBody(JSON_MEDIA_TYPE))
                .build()
            execute(request)
            Unit
        }

    suspend fun deleteMemory(path: String, expectedRevision: String) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject { put("expectedRevision", expectedRevision) }.toString()
        val request = Request.Builder()
            .url(memoryFileUrl(target, path))
            .withTukaAuth(target)
            .delete(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        Unit
    }

    private fun memoryFileUrl(target: TukaTarget, path: String) =
        "${target.baseUrl}/api/chat/memories/files/notes".toHttpUrl().newBuilder()
            .addPathSegment(path.removePrefix("notes/"))
            .build()

    suspend fun getFeishuBind(): FeishuBindStatus = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/feishu/bind")
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<FeishuBindStatus>(execute(request))
    }

    suspend fun confirmFeishuBind(code: String): FeishuBindStatus = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject { put("code", code.trim()) }.toString()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/feishu/bind")
            .withTukaAuth(target)
            .post(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        json.decodeFromString<FeishuBindStatus>(execute(request))
    }

    suspend fun unbindFeishu() = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/feishu/bind")
            .withTukaAuth(target)
            .delete()
            .build()
        execute(request)
        Unit
    }

    suspend fun getRunEvents(sessionId: String, cursor: Long): RunEventsResponse =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
                .addPathSegment(sessionId)
                .addPathSegment("run_events")
                .addQueryParameter("cursor", cursor.toString())
                .build()
            val request = Request.Builder()
                .url(url)
                .withTukaAuth(target)
                .get()
                .build()
            val body = execute(request)
            json.decodeFromString<RunEventsResponse>(body)
        }

    suspend fun listPendingQuestions(): List<AgentPendingQuestion> = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/questions")
            .withTukaAuth(target)
            .get()
            .build()
        json.decodeFromString<PendingQuestionsResponse>(execute(request)).questions
    }

    suspend fun answerQuestion(
        sessionId: String,
        requestId: String,
        status: String,
        answers: List<AgentQuestionAnswer> = emptyList(),
        reason: String = "",
    ) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .addPathSegment("questions")
            .addPathSegment(requestId)
            .addPathSegment("answer")
            .build()
        val payload = buildJsonObject {
            put("status", status)
            if (reason.isNotBlank()) put("reason", reason)
            if (answers.isNotEmpty()) {
                putJsonArray("answers") {
                    answers.forEach { ans ->
                        add(
                            buildJsonObject {
                                put("questionId", ans.questionId)
                                if (ans.question.isNotBlank()) put("question", ans.question)
                                if (ans.selected.isNotEmpty()) {
                                    putJsonArray("selected") {
                                        ans.selected.forEach { add(it) }
                                    }
                                }
                                if (ans.customText.isNotBlank()) put("customText", ans.customText)
                            },
                        )
                    }
                }
            }
        }.toString()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .post(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        Unit
    }

    suspend fun renameSession(sessionId: String, title: String) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject { put("title", title) }.toString()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .patch(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        Unit
    }

    suspend fun setSessionStarred(sessionId: String, starred: Boolean) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val payload = buildJsonObject { put("pinned", starred) }.toString()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .addPathSegment("navigation")
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .patch(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()
        execute(request)
        Unit
    }

    suspend fun deleteSession(sessionId: String) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .delete()
            .build()
        execute(request)
        Unit
    }

    suspend fun exitPlan(sessionId: String, ticket: String): SessionDetailResponse =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val payload = buildJsonObject { put("mode", "auto"); put("ticket", ticket) }.toString()
            val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
                .addPathSegment(sessionId)
                .addPathSegment("work-mode")
                .build()
            val request = Request.Builder()
                .url(url)
                .withTukaAuth(target)
                .patch(payload.toRequestBody(JSON_MEDIA_TYPE))
                .build()
            json.decodeFromString<SessionDetailResponse>(execute(request))
        }

    suspend fun rollbackSession(sessionId: String, eventId: String): SessionDetailResponse =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val payload = buildJsonObject { put("eventId", eventId) }.toString()
            val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
                .addPathSegment(sessionId)
                .addPathSegment("rollback")
                .build()
            val request = Request.Builder()
                .url(url)
                .withTukaAuth(target)
                .post(payload.toRequestBody(JSON_MEDIA_TYPE))
                .build()
            json.decodeFromString<SessionDetailResponse>(execute(request))
        }

    suspend fun cancelRun(sessionId: String) = withContext(Dispatchers.IO) {
        val target = requireTarget()
        val url = "${target.baseUrl}/api/chat/sessions".toHttpUrl().newBuilder()
            .addPathSegment(sessionId)
            .addPathSegment("cancel")
            .build()
        val request = Request.Builder()
            .url(url)
            .withTukaAuth(target)
            .post("".toRequestBody(null))
            .build()
        execute(request)
        Unit
    }

    suspend fun uploadMedia(name: String, mimeType: String, bytes: ByteArray): UploadedAgentMedia =
        withContext(Dispatchers.IO) {
            val target = requireTarget()
            val body = MultipartBody.Builder()
                .setType(MultipartBody.FORM)
                .addFormDataPart("file", name, bytes.toRequestBody(mimeType.toMediaType()))
                .build()
            val request = Request.Builder()
                .url("${target.baseUrl}/api/chat/media")
                .withTukaAuth(target)
                .post(body)
                .build()
            val media = json.decodeFromString<TukaUploadMediaResponse>(execute(request)).media
            UploadedAgentMedia(
                name = media.name.ifBlank { name },
                mimeType = media.mimeType.ifBlank { mimeType },
                url = media.url.ifBlank { media.uri },
                uri = media.uri.ifBlank { media.url },
                size = if (media.size > 0L) media.size else bytes.size.toLong(),
                sha256 = media.id,
            )
        }

    /** 订阅 Tuka 全局 SSE 事件流（实时接收 user_question_requested / user_question_resolved / run_started / run_finished）。 */
    fun subscribeGlobalEvents(target: TukaTarget): Flow<AgentGlobalEvent> = callbackFlow {
        val bearer = try {
            resolveBearerToken(target)
        } catch (err: Throwable) {
            close(err)
            return@callbackFlow
        }
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/events")
            .header("Authorization", "Bearer $bearer")
            .header("Accept", "text/event-stream")
            .get()
            .build()
        val call = globalSseClient.newCall(request)
        val thread = Thread {
            try {
                call.execute().use { response ->
                    if (!response.isSuccessful) {
                        val err = runCatching { response.body?.string().orEmpty() }.getOrDefault("")
                        close(ApiException(errorMessage(err, response.code), statusCode = response.code))
                        return@Thread
                    }
                    val source = response.body?.source()
                    if (source == null) {
                        close(ApiException("事件流为空"))
                        return@Thread
                    }
                    readRawSseFrames(source) { _, data ->
                        val evt = runCatching { json.decodeFromString<AgentGlobalEvent>(data) }.getOrNull()
                        if (evt != null && evt.type.isNotBlank()) {
                            trySend(evt)
                        }
                    }
                    close()
                }
            } catch (error: Exception) {
                if (call.isCanceled()) close() else close(error)
            }
        }
        thread.start()
        awaitClose {
            call.cancel()
            thread.interrupt()
        }
    }.flowOn(Dispatchers.IO)

    /**
     * 发送消息并流式返回 SSE 帧。sessionId 为空时开启新会话，首帧 Session 携带服务端分配的会话 ID。
     */
    fun streamMessage(
        sessionId: String?,
        message: String,
        model: String? = null,
        projectId: String? = null,
        images: List<AgentImageInput> = emptyList(),
        files: List<AgentFileInput> = emptyList(),
    ): Flow<AgentStreamPacket> = callbackFlow {
        val target = try {
            requireTarget()
        } catch (err: Throwable) {
            close(err)
            return@callbackFlow
        }
        val payload = buildJsonObject {
            sessionId?.let { put("sessionId", it) }
            put("message", message)
            model?.let { put("model", it) }
            projectId?.takeIf { it.isNotBlank() && sessionId == null }?.let { put("projectId", it) }
            if (images.isNotEmpty()) {
                putJsonArray("images") {
                    images.forEach { image ->
                        add(buildJsonObject {
                            put("name", image.name)
                            put("mimeType", image.mimeType)
                            put("url", image.url)
                        })
                    }
                }
            }
            if (files.isNotEmpty()) {
                putJsonArray("files") {
                    files.forEach { file ->
                        add(buildJsonObject {
                            put("name", file.name)
                            put("mimeType", file.mimeType)
                            put("url", file.url)
                        })
                    }
                }
            }
        }.toString()
        val request = Request.Builder()
            .url("${target.baseUrl}/api/chat/run_sse")
            .withTukaAuth(target)
            .header("Accept", "text/event-stream")
            .post(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()

        val call = sseClient.newCall(request)
        val thread = Thread {
            try {
                call.execute().use { response ->
                    if (!response.isSuccessful) {
                        val body = runCatching { response.body?.string().orEmpty() }.getOrDefault("")
                        close(ApiException(errorMessage(body, response.code), statusCode = response.code))
                        return@Thread
                    }
                    val source = response.body?.source()
                    if (source == null) {
                        close(ApiException("响应为空"))
                        return@Thread
                    }
                    readAgentSse(source, json) { packet -> trySend(packet) }
                    close()
                }
            } catch (error: Exception) {
                if (call.isCanceled()) {
                    close()
                } else {
                    close(error)
                }
            }
        }
        thread.start()
        awaitClose {
            call.cancel()
            thread.interrupt()
        }
    }.flowOn(Dispatchers.IO)

    private suspend fun execute(
        request: Request,
        client: OkHttpClient = httpClient,
    ): String = suspendCancellableCoroutine { continuation ->
        val call = client.newCall(request)
        continuation.invokeOnCancellation {
            call.cancel()
        }
        call.enqueue(
            object : Callback {
                override fun onFailure(call: Call, e: IOException) {
                    if (!continuation.isActive) return
                    val message = when (e) {
                        is SocketTimeoutException -> "连接目标 Tuka 超时，请检查目标是否在线"
                        else -> "网络请求失败：${e.message ?: "无法连接到 Tuka"}"
                    }
                    continuation.resumeWithException(ApiException(message, e))
                }

                override fun onResponse(call: Call, response: Response) {
                    try {
                        response.use { res ->
                            val body = res.body?.string().orEmpty()
                            if (!continuation.isActive) return
                            if (!res.isSuccessful) {
                                continuation.resumeWithException(
                                    ApiException(errorMessage(body, res.code), statusCode = res.code),
                                )
                            } else {
                                continuation.resume(body)
                            }
                        }
                    } catch (e: IOException) {
                        if (!continuation.isActive) return
                        val message = when (e) {
                            is SocketTimeoutException -> "读取目标 Tuka 响应超时，请稍后重试"
                            else -> "网络请求失败：${e.message ?: "无法连接到 Tuka"}"
                        }
                        continuation.resumeWithException(ApiException(message, e))
                    } catch (e: Throwable) {
                        if (!continuation.isActive) return
                        continuation.resumeWithException(e)
                    }
                }
            },
        )
    }

    private fun errorMessage(body: String, code: Int): String {
        val record = runCatching { json.parseToJsonElement(body).jsonObject }.getOrNull()
        val fromBody = listOf("message", "error", "detail")
            .firstNotNullOfOrNull { key ->
                record?.get(key)?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotBlank() }
            }
        return fromBody ?: when (code) {
            401 -> "Tuka Token 无效或已过期（401）"
            404 -> "目标资源不存在（404）"
            else -> "请求失败($code)"
        }
    }

    companion object {
        private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()
    }
}

internal fun readRawSseFrames(
    source: BufferedSource,
    onFrame: (eventName: String, data: String) -> Unit,
) {
    var eventName = "message"
    val dataLines = mutableListOf<String>()

    fun flush() {
        val name = eventName
        val data = dataLines.joinToString("\n")
        eventName = "message"
        dataLines.clear()
        if (data.isNotEmpty()) {
            onFrame(name, data)
        }
    }

    while (true) {
        val rawLine = try {
            source.readUtf8Line()
        } catch (_: EOFException) {
            null
        } ?: break
        val line = rawLine.removeSuffix("\r")
        when {
            line.isEmpty() -> flush()
            line.startsWith(":") -> Unit
            line.startsWith("event:") -> eventName = line.removePrefix("event:").trim().ifEmpty { "message" }
            line.startsWith("data:") -> {
                val payload = line.removePrefix("data:")
                dataLines += if (payload.startsWith(" ")) payload.substring(1) else payload
            }
        }
    }
    flush()
}

/**
 * 按 SSE 帧解析 `/api/chat/run_sse` 响应，事件分发与 Tuka/Web 端对齐：
 * 命名事件(session/event/error/done)按名分发；无名 message 帧若内嵌 type 字段则按内嵌类型分发。
 */
internal fun readAgentSse(
    source: BufferedSource,
    json: Json,
    onPacket: (AgentStreamPacket) -> Unit,
) {
    readRawSseFrames(source) { name, data ->
        if (data == "[DONE]") {
            onPacket(AgentStreamPacket.Done(null))
            return@readRawSseFrames
        }
        val record = runCatching { json.parseToJsonElement(data).jsonObject }.getOrNull()

        var type = name
        var payload = record
        if (type == "message" && record != null) {
            val embedded = record["type"]?.jsonPrimitive?.contentOrNull
                ?: record["event"]?.jsonPrimitive?.contentOrNull
            if (!embedded.isNullOrBlank()) {
                type = embedded
                payload = (record["data"] ?: record["payload"])?.jsonObject ?: record
            }
        }

        when (type) {
            "session" -> {
                val sessionPayload = payload
                val sessionId = sessionPayload?.get("sessionId")?.jsonPrimitive?.contentOrNull
                    ?: sessionPayload?.get("session_id")?.jsonPrimitive?.contentOrNull
                    ?: sessionPayload?.get("id")?.jsonPrimitive?.contentOrNull
                if (!sessionId.isNullOrBlank() && sessionPayload != null) {
                    onPacket(
                        AgentStreamPacket.Session(
                            sessionId = sessionId,
                            title = sessionPayload["title"]?.jsonPrimitive?.contentOrNull.orEmpty(),
                            isNew = sessionPayload["isNew"]?.jsonPrimitive?.contentOrNull == "true",
                            model = sessionPayload["model"]?.jsonPrimitive?.contentOrNull,
                        ),
                    )
                }
            }
            "event", "message" -> {
                val eventJson = payload?.toString() ?: data
                val event = runCatching { json.decodeFromString<AgentEvent>(eventJson) }.getOrNull()
                if (event != null) {
                    onPacket(AgentStreamPacket.Event(event))
                }
            }
            "error" -> {
                val message = payload?.get("message")?.jsonPrimitive?.contentOrNull
                    ?: payload?.get("error")?.jsonPrimitive?.contentOrNull
                    ?: data
                onPacket(AgentStreamPacket.Failure(message.ifBlank { "Agent 执行失败" }))
            }
            "done" -> {
                val sessionId = payload?.get("sessionId")?.jsonPrimitive?.contentOrNull
                    ?: payload?.get("session_id")?.jsonPrimitive?.contentOrNull
                onPacket(AgentStreamPacket.Done(sessionId))
            }
        }
    }
}
