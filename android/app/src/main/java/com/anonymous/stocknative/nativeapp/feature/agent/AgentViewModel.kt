package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.anonymous.stocknative.nativeapp.core.agent.AGENT_MODEL_DEEPSEEK
import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import com.anonymous.stocknative.nativeapp.core.agent.AgentFileInput
import com.anonymous.stocknative.nativeapp.core.agent.AgentImageInput
import com.anonymous.stocknative.nativeapp.core.agent.AgentModelInfo
import com.anonymous.stocknative.nativeapp.core.agent.AgentPart
import com.anonymous.stocknative.nativeapp.core.agent.AgentPendingQuestion
import com.anonymous.stocknative.nativeapp.core.agent.AgentProject
import com.anonymous.stocknative.nativeapp.core.agent.AgentQuestionAnswer
import com.anonymous.stocknative.nativeapp.core.agent.AgentRepository
import com.anonymous.stocknative.nativeapp.core.agent.AgentSettings
import com.anonymous.stocknative.nativeapp.core.agent.AgentStreamKeepAlive
import com.anonymous.stocknative.nativeapp.core.agent.AgentStreamPacket
import com.anonymous.stocknative.nativeapp.core.agent.BUILTIN_TUKA_TARGET_ID
import com.anonymous.stocknative.nativeapp.core.agent.ChatSession
import com.anonymous.stocknative.nativeapp.core.agent.FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS
import com.anonymous.stocknative.nativeapp.core.agent.MAX_AUTO_SESSION_RETRIES
import com.anonymous.stocknative.nativeapp.core.agent.ONLINE_HEALTH_CHECK_INTERVAL_MS
import com.anonymous.stocknative.nativeapp.core.agent.RunEventsResponse
import com.anonymous.stocknative.nativeapp.core.agent.ImageDimension
import com.anonymous.stocknative.nativeapp.core.agent.SessionDetailResponse
import com.anonymous.stocknative.nativeapp.core.agent.TukaCapabilitiesResponse
import com.anonymous.stocknative.nativeapp.core.agent.TukaConnectionState as CoreTukaConnectionState
import com.anonymous.stocknative.nativeapp.core.agent.TukaTarget
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetHealth
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetStore
import com.anonymous.stocknative.nativeapp.core.agent.agentDocumentMimeType
import com.anonymous.stocknative.nativeapp.core.agent.agentModelSupportsFiles
import com.anonymous.stocknative.nativeapp.core.agent.agentModelSupportsImages
import com.anonymous.stocknative.nativeapp.core.agent.computeHealthRetryDelayMs
import com.anonymous.stocknative.nativeapp.core.agent.computeSessionRetryDelayMs
import com.anonymous.stocknative.nativeapp.core.agent.isConnectivityApiError
import com.anonymous.stocknative.nativeapp.core.agent.nextOnlineHealthCheckDelayMs
import com.anonymous.stocknative.nativeapp.core.agent.shouldRefreshOnlineHealth
import com.anonymous.stocknative.nativeapp.core.agent.tukaTargetHealthKey
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.data.AuthState
import com.anonymous.stocknative.nativeapp.core.data.AppPreferences
import com.anonymous.stocknative.nativeapp.core.network.ApiException
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.catch
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonPrimitive

const val EMPTY_SESSION_TITLE = "新对话"

typealias TukaConnectionState = CoreTukaConnectionState

data class AgentUiState(
    val activeTarget: TukaTarget = TukaTarget(
        id = BUILTIN_TUKA_TARGET_ID,
        name = "云端 Tuka（默认）",
        baseUrl = "",
        token = "",
        isBuiltIn = true,
    ),
    val targets: List<TukaTarget> = emptyList(),
    val targetHealthById: Map<String, TukaTargetHealth> = emptyMap(),
    val connectionState: TukaConnectionState = TukaConnectionState.CHECKING,
    val connectionMessage: String? = null,
    val connectionReconnecting: Boolean = false,
    val authRestoring: Boolean = false,
    val requiresLogin: Boolean = false,
    val capabilities: TukaCapabilitiesResponse? = null,
    val sessions: List<ChatSession> = emptyList(),
    val sessionsLoading: Boolean = true,
    val sessionsLoadingMore: Boolean = false,
    val sessionsHasMore: Boolean = false,
    val sidebarError: String? = null,
    /** null 表示正在撰写新对话（默认状态）。 */
    val activeSessionId: String? = null,
    val events: List<AgentEvent> = emptyList(),
    val imageDimensions: Map<String, ImageDimension> = emptyMap(),
    val conversationLoading: Boolean = false,
    val running: Boolean = false,
    /** 当前会话待用户确认的 ask_user 提问。 */
    val pendingQuestion: AgentPendingQuestion? = null,
    val answeringQuestion: Boolean = false,
    val questionError: String? = null,
    /** 已提交、等待当前回答结束后发送的消息，可在发送前编辑或删除。 */
    val queuedMessages: List<QueuedAgentMessage> = emptyList(),
    /** 原 SSE 已不可用，当前通过活动 run 的临时 event 流同步。 */
    val backgroundSyncing: Boolean = false,
    val streamError: String? = null,
    val sessionQuery: String = "",
    val starredOnly: Boolean = false,
    /** 当前仍在流式生成或后台恢复的会话，用于抽屉状态提示。 */
    val runningSessionIds: Set<String> = emptySet(),
    val defaultModel: String = AGENT_MODEL_DEEPSEEK,
    val selectedModel: String = AGENT_MODEL_DEEPSEEK,
    /** 模型目录来自 Tuka `/api/chat/models`；加载前只兜底 DeepSeek。 */
    val availableModels: List<String> = listOf(AGENT_MODEL_DEEPSEEK),
    val modelInfos: List<AgentModelInfo> = emptyList(),
    val modelSettingsLoading: Boolean = false,
    /** true 表示已拿到服务端设置，或首次请求失败后已确定使用回退值。 */
    val modelSettingsInitialized: Boolean = false,
    val modelSettingsError: String? = null,
    val pendingImages: List<PendingAgentImage> = emptyList(),
    val pendingFiles: List<PendingAgentFile> = emptyList(),
    val imageUploadsInProgress: Int = 0,
    val imageUploadError: String? = null,
    /** 从其他页面（如人气股票「问 AI」）带入的新对话预填草稿，消费后清空。 */
    val pendingComposerPrompt: String? = null,
    val subagentSteps: Map<SubagentProgressKey, Map<Int, SubagentStep>> = emptyMap(),
    val projects: List<AgentProject> = emptyList(),
    val selectedProjectId: String = "",
    val selectedProjectName: String = "",
) {
    val activeSession: ChatSession? get() = sessions.firstOrNull { it.id == activeSessionId }

    val modelEditable: Boolean
        get() = activeSessionId == null && events.isEmpty() && !running

    /** 箭头是否展示只取决于设置已初始化及会话是否可编辑，不受后台刷新 loading 影响。 */
    val showModelDropdown: Boolean
        get() = modelSettingsInitialized && modelEditable

    val modelSelectorEnabled: Boolean
        get() = showModelDropdown && !modelSettingsLoading

    val projectEditable: Boolean get() = modelEditable

    val composerProjectId: String
        get() = activeSession?.projectId ?: selectedProjectId

    val composerProjectFallbackName: String
        get() = if (composerProjectId == selectedProjectId) selectedProjectName else ""

    val targetOfflineOrAuthError: Boolean
        get() = connectionState == TukaConnectionState.OFFLINE ||
            connectionState == TukaConnectionState.AUTH_ERROR

    val filteredSessions: List<ChatSession> get() = sessions

    val queuedMessageCount: Int get() = queuedMessages.size

    fun supportsImages(model: String): Boolean =
        modelInfos.firstOrNull { it.name == model }?.supportsImages ?: agentModelSupportsImages(model)

    fun supportsFiles(model: String): Boolean =
        modelInfos.firstOrNull { it.name == model }?.supportsFiles ?: agentModelSupportsFiles(model)
}

data class PendingAgentImage(
    val localId: String,
    val name: String,
    val mimeType: String,
    val url: String,
    val size: Long,
    val order: Long = 0,
    val uri: String = "",
)

data class PendingAgentFile(
    val localId: String,
    val name: String,
    val mimeType: String,
    val url: String,
    val size: Long,
    val order: Long = 0,
    val uri: String = "",
)

private const val SESSION_KEY_PREFIX = "session:"
private const val DRAFT_KEY_PREFIX = "draft:"

internal data class ConversationView(
    val events: List<AgentEvent> = emptyList(),
    val imageDimensions: Map<String, ImageDimension> = emptyMap(),
    val running: Boolean = false,
    val backgroundSyncing: Boolean = false,
    val streamError: String? = null,
    val queuedMessages: List<QueuedAgentMessage> = emptyList(),
    val pendingQuestion: AgentPendingQuestion? = null,
)

data class QueuedAgentMessage(
    val localId: String,
    val text: String,
    val images: List<PendingAgentImage>,
    val files: List<PendingAgentFile>,
    val model: String,
    val isEditing: Boolean = false,
)

/** 按稳定 key 隔离各会话的实时 View State；新会话收到服务端 ID 后可原子迁移。 */
internal class AgentConversationStore {
    private val views = mutableMapOf<String, ConversationView>()

    fun get(key: String): ConversationView = views[key] ?: ConversationView()

    fun ensure(key: String): ConversationView = views.getOrPut(key) { ConversationView() }

    fun put(key: String, view: ConversationView) {
        views[key] = view
    }

    fun clear() {
        views.clear()
    }

    fun update(key: String, transform: (ConversationView) -> ConversationView): ConversationView {
        return transform(get(key)).also { views[key] = it }
    }

    fun keyForQueuedMessage(localId: String): String? {
        return views.entries.firstOrNull { (_, view) ->
            view.queuedMessages.any { it.localId == localId }
        }?.key
    }

    fun move(fromKey: String, toKey: String): ConversationView {
        val view = views.remove(fromKey) ?: ConversationView()
        views[toKey] = view
        return view
    }
}

private class SessionStream(
    var key: String,
    var sessionId: String?,
    val optimisticEventId: String?,
) {
    var job: Job? = null
    var coalescer: StreamEventCoalescer? = null
    var stopRequested: Boolean = false
    var suppressRecovery: Boolean = false
}

private fun sessionKey(sessionId: String): String = "$SESSION_KEY_PREFIX$sessionId"

private fun sessionIdFromKey(key: String): String? =
    key.takeIf { it.startsWith(SESSION_KEY_PREFIX) }?.removePrefix(SESSION_KEY_PREFIX)

/**
 * AI 助手单页 ViewModel：直连当前选中的 Tuka 目标（默认 k3s 无头 Tuka），支持：
 * - 多 Tuka 目标动态切换与连通性探测
 * - SSE 流式生成 + 断线后 `run_events` fallback 恢复 + 持久 Session 对账
 * - 附件上传（本地内容寻址媒体）与认证图片展示
 * - `ask_user` 人机协同提问（全局 SSE + 工具触发 + `run_events`/`getSession` 三通道同步）
 */
class AgentViewModel(
    private val authManager: AuthManager,
    private val targetStore: TukaTargetStore,
    private val agentRepository: AgentRepository,
    private val keepAlive: AgentStreamKeepAlive,
    private val json: Json,
    private val appPreferences: AppPreferences,
    private val networkChanges: Flow<Unit> = emptyFlow(),
) : ViewModel() {
    private val _uiState = MutableStateFlow(
        AgentUiState(
            activeTarget = targetStore.currentTarget(),
            targets = targetStore.state.value.targets,
        ),
    )
    val uiState: StateFlow<AgentUiState> = _uiState.asStateFlow()

    private var detailJob: Job? = null
    private var sessionSearchJob: Job? = null
    private var sessionListJob: Job? = null
    private var sessionRetryJob: Job? = null
    private var modelSettingsJob: Job? = null
    private var projectsJob: Job? = null
    private var globalEventsJob: Job? = null
    private var targetConnectJob: Job? = null
    private var healthRecoveryJob: Job? = null
    private var onlineHeartbeatJob: Job? = null
    private var probeAllTargetsJob: Job? = null
    private var networkRecheckJob: Job? = null
    private var isForeground: Boolean = false
    private var targetConnectStartedAtMs: Long = 0L
    private var lastAppliedHealthKey: String? = null
    private var lastAppliedHealthState: TukaConnectionState? = null
    private var lastAppliedHealthCheckedAtMs: Long? = null
    private var sessionListGeneration = 0L
    private var sessionListCursor: String? = null
    private var sessionsLoadedSignature: String? = null
    private var projectsLoadedSignature: String? = null
    private var localEventSeq = 0L
    private var localDraftSeq = 0L
    private var keepAliveHolders = 0
    private var modelSettingsGeneration = 0L
    private var imageUploadGeneration = 0L
    private var reservedImageUploadBytes = 0L
    private var lastTargetSignature: String = ""

    private val conversationStore = AgentConversationStore()
    private val sessionStreams = mutableMapOf<String, SessionStream>()
    private val syncJobs = mutableMapOf<String, Job>()
    private var activeConversationKey = newDraftKey().also {
        conversationStore.put(it, ConversationView())
    }

    /** 未收到 Done 的 session；切换会话后仍保留，以便切回来时继续对账。 */
    private val interruptedSessionIds = mutableSetOf<String>()

    /** 正在加载会话详情期间收到的外部 run_started；详情加载完成后再挂载同步，避免覆盖事件列表。 */
    private var pendingExternalRunSessionId: String? = null

    init {
        viewModelScope.launch {
            agentRepository.targetHealth.collect { healthMap ->
                _uiState.update { it.copy(targetHealthById = healthMap) }
                val active = targetStore.currentTarget()
                val expectedSig = lastTargetSignature
                if (expectedSig.isEmpty()) return@collect
                if (active.usesMobileSessionAuth && authManager.state.value.loading) return@collect
                val activeHealth = healthMap[active.id]
                    ?.takeIf { it.targetKey == tukaTargetHealthKey(active) }
                    ?: return@collect
                if (activeHealth.state == TukaConnectionState.CHECKING) return@collect
                val checkedAt = activeHealth.checkedAtMs
                if (checkedAt != null && checkedAt < targetConnectStartedAtMs) return@collect
                applyTargetHealth(
                    target = active,
                    expectedSig = expectedSig,
                    health = activeHealth,
                    reloadSessionsOnOnline = true,
                )
            }
        }
        viewModelScope.launch {
            agentRepository.settingsUpdates.collect { update ->
                val active = targetStore.currentTarget()
                if (update.targetId == active.id && update.baseUrl == active.baseUrl) {
                    applySyncedModelSettings(update.settings, forceFollowDefault = true)
                }
            }
        }
        viewModelScope.launch {
            networkChanges.collect {
                if (!isForeground) return@collect
                networkRecheckJob?.cancel()
                networkRecheckJob = viewModelScope.launch {
                    delay(NETWORK_CHANGE_DEBOUNCE_MS)
                    if (!isForeground) return@launch
                    onNetworkChanged()
                }
            }
        }
        viewModelScope.launch {
            combine(targetStore.state, authManager.state) { targetState, authState ->
                targetState to authState
            }.collect { (targetState, authState) ->
                val active = targetState.activeTarget
                _uiState.update {
                    it.copy(
                        activeTarget = active,
                        targets = targetState.targets,
                    )
                }
                val signature = targetSignature(active, authState)
                if (signature != lastTargetSignature) {
                    lastTargetSignature = signature
                    connectToTarget(active, authState, signature)
                }
            }
        }
    }

    private fun isLoggedIn(authState: AuthState = authManager.state.value): Boolean =
        !authState.token.isNullOrBlank() && authState.user != null

    private fun targetSignature(target: TukaTarget, authState: AuthState): String =
        if (target.usesMobileSessionAuth) {
            val authPart = when {
                authState.loading -> "loading"
                isLoggedIn(authState) -> "user:${authState.user?.id}"
                else -> "anonymous"
            }
            "${target.id}|${target.baseUrl}|$authPart"
        } else {
            "${target.id}|${target.baseUrl}|${target.token}"
        }

    fun retryConnection() {
        val target = targetStore.currentTarget()
        val authState = authManager.state.value
        val signature = targetSignature(target, authState)
        lastTargetSignature = signature
        connectToTarget(target, authState, signature)
    }

    fun probeAllTargets() {
        val list = targetStore.state.value.targets
        if (list.isEmpty()) return
        probeAllTargetsJob?.cancel()
        probeAllTargetsJob = viewModelScope.launch {
            agentRepository.probeAllTargets(list)
        }
    }

    fun cancelProbeAllTargets() {
        probeAllTargetsJob?.cancel()
        probeAllTargetsJob = null
    }

    private fun onNetworkChanged() {
        val state = _uiState.value
        val target = targetStore.currentTarget()
        val expectedSig = lastTargetSignature
        if (expectedSig.isEmpty() || !target.isConfigured) return
        if (target.usesMobileSessionAuth && (authManager.state.value.loading || !isLoggedIn())) return
        when (state.connectionState) {
            TukaConnectionState.OFFLINE, TukaConnectionState.ONLINE -> {
                verifyTargetHealth(
                    target = target,
                    expectedSig = expectedSig,
                    quiet = true,
                    reloadSessionsOnOnline = state.connectionState == TukaConnectionState.OFFLINE,
                )
            }
            TukaConnectionState.AUTH_ERROR, TukaConnectionState.CHECKING -> Unit
        }
    }

    fun onAppResumed() {
        val state = _uiState.value
        val target = targetStore.currentTarget()
        val expectedSig = lastTargetSignature
        if (expectedSig.isEmpty() || !target.isConfigured) return
        when (state.connectionState) {
            TukaConnectionState.OFFLINE -> {
                verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = true)
            }
            TukaConnectionState.ONLINE -> {
                val lastCheckedAt = agentRepository.getTargetHealth(target)?.checkedAtMs
                if (
                    targetConnectJob?.isActive != true &&
                    shouldRefreshOnlineHealth(
                        lastCheckedAtMs = lastCheckedAt,
                        minAgeMs = FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
                    )
                ) {
                    verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = false)
                }
                if (
                    sessionsLoadedSignature != expectedSig &&
                    sessionListJob?.isActive != true
                ) {
                    loadSessions()
                }
                if (globalEventsJob?.isActive != true) {
                    startGlobalEventsSync(target, expectedSig)
                }
                if (isForeground) {
                    startOnlineHeartbeatIfNeeded(target, expectedSig)
                }
            }
            TukaConnectionState.AUTH_ERROR, TukaConnectionState.CHECKING -> Unit
        }
    }

    fun selectTarget(targetId: String) {
        if (targetId == targetStore.currentTarget().id) {
            val currentConn = _uiState.value.connectionState
            if (currentConn == TukaConnectionState.OFFLINE || currentConn == TukaConnectionState.AUTH_ERROR) {
                retryConnection()
            }
            return
        }
        targetStore.selectTarget(targetId)
    }

    fun upsertTarget(
        id: String?,
        name: String,
        baseUrl: String,
        token: String,
    ): Result<TukaTarget> = runCatching {
        targetStore.upsertTarget(
            name = name,
            baseUrl = baseUrl,
            token = token,
            id = id,
            makeActive = true,
        )
    }

    fun deleteTarget(targetId: String) {
        targetStore.deleteTarget(targetId)
    }

    suspend fun testTarget(baseUrl: String, token: String): Result<TukaCapabilitiesResponse> =
        runCatching { agentRepository.testTarget(baseUrl, token) }

    private fun resetForTargetSwitch() {
        sessionStreams.values.toSet().forEach {
            it.suppressRecovery = true
            it.coalescer?.discard()
            it.job?.cancel()
        }
        sessionStreams.clear()
        syncJobs.values.toSet().forEach { it.cancel() }
        syncJobs.clear()
        detailJob?.cancel()
        detailJob = null
        sessionSearchJob?.cancel()
        sessionSearchJob = null
        sessionListJob?.cancel()
        sessionListJob = null
        sessionRetryJob?.cancel()
        sessionRetryJob = null
        modelSettingsJob?.cancel()
        modelSettingsJob = null
        projectsJob?.cancel()
        projectsJob = null
        probeAllTargetsJob?.cancel()
        probeAllTargetsJob = null
        globalEventsJob?.cancel()
        globalEventsJob = null
        targetConnectJob?.cancel()
        targetConnectJob = null
        healthRecoveryJob?.cancel()
        healthRecoveryJob = null
        onlineHeartbeatJob?.cancel()
        onlineHeartbeatJob = null
        networkRecheckJob?.cancel()
        networkRecheckJob = null
        targetConnectStartedAtMs = System.currentTimeMillis()
        lastAppliedHealthKey = null
        lastAppliedHealthState = null
        lastAppliedHealthCheckedAtMs = null
        interruptedSessionIds.clear()
        pendingExternalRunSessionId = null
        conversationStore.clear()
        imageUploadGeneration++
        modelSettingsGeneration++
        sessionListGeneration++
        sessionListCursor = null
        sessionsLoadedSignature = null
        projectsLoadedSignature = null
        if (keepAliveHolders > 0) {
            keepAliveHolders = 0
            keepAlive.release()
        }
        val key = newDraftKey()
        conversationStore.put(key, ConversationView())
        activeConversationKey = key
    }

    private fun connectToTarget(
        target: TukaTarget,
        authState: AuthState,
        expectedSig: String,
    ) {
        resetForTargetSwitch()
        val awaitingAuthRestore = target.usesMobileSessionAuth && authState.loading
        val needsLogin = target.usesMobileSessionAuth && !authState.loading && !isLoggedIn(authState)
        val canConnect = target.isConfigured && !awaitingAuthRestore && !needsLogin
        val initialConnectionState = when {
            awaitingAuthRestore -> TukaConnectionState.CHECKING
            needsLogin -> TukaConnectionState.AUTH_ERROR
            !target.isConfigured -> TukaConnectionState.OFFLINE
            else -> TukaConnectionState.CHECKING
        }
        val initialMessage = when {
            awaitingAuthRestore -> null
            needsLogin -> "请先登录账号后再使用云端默认 Tuka"
            !target.isConfigured -> "尚未配置有效的 Tuka 地址或 Token"
            else -> null
        }
        val cachedProjectId = appPreferences.selectedProjectId(target.id)
        val cachedProjectName = if (cachedProjectId.isNotBlank()) {
            appPreferences.selectedProjectName(target.id)
        } else {
            ""
        }
        _uiState.update {
            it.copy(
                activeTarget = target,
                connectionState = initialConnectionState,
                connectionMessage = initialMessage,
                connectionReconnecting = false,
                authRestoring = awaitingAuthRestore,
                requiresLogin = needsLogin,
                capabilities = null,
                projects = emptyList(),
                selectedProjectId = cachedProjectId,
                selectedProjectName = cachedProjectName,
                sessions = emptyList(),
                sessionsLoading = canConnect || awaitingAuthRestore,
                sessionsLoadingMore = false,
                sessionsHasMore = false,
                sidebarError = null,
                activeSessionId = null,
                events = emptyList(),
                imageDimensions = emptyMap(),
                conversationLoading = false,
                running = false,
                pendingQuestion = null,
                answeringQuestion = false,
                questionError = null,
                queuedMessages = emptyList(),
                backgroundSyncing = false,
                streamError = null,
                runningSessionIds = emptySet(),
                defaultModel = AGENT_MODEL_DEEPSEEK,
                selectedModel = AGENT_MODEL_DEEPSEEK,
                availableModels = listOf(AGENT_MODEL_DEEPSEEK),
                modelInfos = emptyList(),
                modelSettingsLoading = false,
                modelSettingsInitialized = !canConnect && !awaitingAuthRestore,
                modelSettingsError = null,
                pendingImages = emptyList(),
                pendingFiles = emptyList(),
                imageUploadsInProgress = 0,
                imageUploadError = null,
                subagentSteps = emptyMap(),
            )
        }
        if (!canConnect) return

        // 若刚刚在目标切换面板内确认过该节点在线，直接复用新鲜探活结果，避免切入后白等一轮 capabilities 往返。
        val recentOnline = agentRepository.getTargetHealth(target)?.takeIf { health ->
            health.state == TukaConnectionState.ONLINE &&
                !shouldRefreshOnlineHealth(
                    lastCheckedAtMs = health.checkedAtMs,
                    minAgeMs = FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
                )
        }
        if (recentOnline != null) {
            applyTargetHealth(
                target = target,
                expectedSig = expectedSig,
                health = recentOnline,
                reloadSessionsOnOnline = true,
            )
            return
        }

        verifyTargetHealth(target, expectedSig, quiet = false, reloadSessionsOnOnline = true)
    }

    private fun scheduleHealthRecovery(
        target: TukaTarget,
        expectedSig: String,
        consecutiveFailures: Int,
    ) {
        healthRecoveryJob?.cancel()
        val delayMs = computeHealthRetryDelayMs(consecutiveFailures)
        healthRecoveryJob = viewModelScope.launch {
            delay(delayMs)
            if (lastTargetSignature != expectedSig) return@launch
            verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = true)
        }
    }

    private fun startOnlineHeartbeatIfNeeded(
        target: TukaTarget,
        expectedSig: String,
    ) {
        if (!isForeground || !target.isConfigured) return
        if (_uiState.value.connectionState != TukaConnectionState.ONLINE) return
        if (onlineHeartbeatJob?.isActive == true) return
        onlineHeartbeatJob = viewModelScope.launch {
            while (
                isActive &&
                isForeground &&
                lastTargetSignature == expectedSig &&
                _uiState.value.connectionState == TukaConnectionState.ONLINE
            ) {
                val lastCheckedAt = agentRepository.getTargetHealth(target)?.checkedAtMs
                val waitMs = nextOnlineHealthCheckDelayMs(
                    lastCheckedAtMs = lastCheckedAt,
                    intervalMs = ONLINE_HEALTH_CHECK_INTERVAL_MS,
                )
                delay(waitMs)
                if (
                    !isActive ||
                    !isForeground ||
                    lastTargetSignature != expectedSig ||
                    _uiState.value.connectionState != TukaConnectionState.ONLINE
                ) {
                    break
                }
                val refreshedCheckedAt = agentRepository.getTargetHealth(target)?.checkedAtMs
                if (
                    targetConnectJob?.isActive != true &&
                    shouldRefreshOnlineHealth(
                        lastCheckedAtMs = refreshedCheckedAt,
                        minAgeMs = ONLINE_HEALTH_CHECK_INTERVAL_MS,
                    )
                ) {
                    verifyTargetHealth(
                        target = target,
                        expectedSig = expectedSig,
                        quiet = true,
                        reloadSessionsOnOnline = false,
                    )
                }
            }
        }
    }

    private fun triggerQuietHealthRecheckIfIdle(
        target: TukaTarget,
        expectedSig: String,
        reloadSessionsOnOnline: Boolean = false,
    ) {
        if (lastTargetSignature != expectedSig || !target.isConfigured) return
        if (targetConnectJob?.isActive == true) return
        verifyTargetHealth(
            target = target,
            expectedSig = expectedSig,
            quiet = true,
            reloadSessionsOnOnline = reloadSessionsOnOnline,
        )
    }

    private fun applyTargetHealth(
        target: TukaTarget,
        expectedSig: String,
        health: TukaTargetHealth,
        reloadSessionsOnOnline: Boolean,
    ) {
        if (lastTargetSignature != expectedSig) return
        if (health.targetKey != tukaTargetHealthKey(target)) return
        val isDuplicate =
            health.targetKey == lastAppliedHealthKey &&
                health.state == lastAppliedHealthState &&
                health.checkedAtMs != null &&
                health.checkedAtMs == lastAppliedHealthCheckedAtMs
        if (isDuplicate) return
        lastAppliedHealthKey = health.targetKey
        lastAppliedHealthState = health.state
        lastAppliedHealthCheckedAtMs = health.checkedAtMs

        when (health.state) {
            TukaConnectionState.ONLINE -> {
                healthRecoveryJob?.cancel()
                healthRecoveryJob = null
                val wasOffline = _uiState.value.connectionState != TukaConnectionState.ONLINE
                _uiState.update {
                    it.copy(
                        connectionState = TukaConnectionState.ONLINE,
                        connectionMessage = null,
                        connectionReconnecting = false,
                        authRestoring = false,
                        requiresLogin = false,
                        capabilities = health.capabilities ?: it.capabilities,
                    )
                }
                if (!_uiState.value.modelSettingsInitialized || wasOffline) {
                    loadModelSettings(target)
                }
                if (projectsLoadedSignature != expectedSig || wasOffline) {
                    loadProjects(target)
                }
                if (
                    sessionsLoadedSignature != expectedSig ||
                    (reloadSessionsOnOnline && wasOffline)
                ) {
                    loadSessions(quiet = false, retryAttempt = 0)
                }
                if (wasOffline) {
                    refreshPendingQuestions()
                }
                if (globalEventsJob?.isActive != true) {
                    startGlobalEventsSync(target, expectedSig)
                }
                if (isForeground) {
                    startOnlineHeartbeatIfNeeded(target, expectedSig)
                }
            }
            TukaConnectionState.AUTH_ERROR -> {
                val wasAuthError = _uiState.value.connectionState == TukaConnectionState.AUTH_ERROR
                healthRecoveryJob?.cancel()
                healthRecoveryJob = null
                onlineHeartbeatJob?.cancel()
                onlineHeartbeatJob = null
                sessionListJob?.cancel()
                sessionRetryJob?.cancel()
                globalEventsJob?.cancel()
                if (health.requiresLogin && !wasAuthError) {
                    authManager.restoreSession()
                }
                _uiState.update {
                    it.copy(
                        connectionState = TukaConnectionState.AUTH_ERROR,
                        connectionMessage = health.message ?: if (health.requiresLogin) {
                            "登录状态已失效，请重新登录后使用云端默认 Tuka"
                        } else {
                            "目标 Tuka 鉴权失败，请检查 Token"
                        },
                        connectionReconnecting = false,
                        authRestoring = false,
                        requiresLogin = health.requiresLogin,
                        sessionsLoading = false,
                        sessionsLoadingMore = false,
                        sidebarError = null,
                        modelSettingsInitialized = true,
                    )
                }
            }
            TukaConnectionState.OFFLINE, TukaConnectionState.CHECKING -> {
                onlineHeartbeatJob?.cancel()
                onlineHeartbeatJob = null
                sessionListJob?.cancel()
                sessionRetryJob?.cancel()
                globalEventsJob?.cancel()
                _uiState.update {
                    it.copy(
                        connectionState = TukaConnectionState.OFFLINE,
                        connectionMessage = health.message ?: "无法连接到 Tuka",
                        connectionReconnecting = false,
                        authRestoring = false,
                        requiresLogin = false,
                        sessionsLoading = false,
                        sessionsLoadingMore = false,
                        sidebarError = null,
                        modelSettingsInitialized = true,
                    )
                }
                scheduleHealthRecovery(target, expectedSig, health.consecutiveFailures)
            }
        }
    }

    private fun verifyTargetHealth(
        target: TukaTarget,
        expectedSig: String,
        quiet: Boolean,
        reloadSessionsOnOnline: Boolean,
    ) {
        healthRecoveryJob?.cancel()
        healthRecoveryJob = null
        targetConnectJob?.cancel()
        if (quiet && _uiState.value.connectionState == TukaConnectionState.OFFLINE) {
            _uiState.update { it.copy(connectionReconnecting = true) }
        }
        targetConnectJob = viewModelScope.launch {
            val health = try {
                agentRepository.probeTargetHealth(target, markChecking = !quiet)
            } catch (cancel: CancellationException) {
                throw cancel
            }
            applyTargetHealth(
                target = target,
                expectedSig = expectedSig,
                health = health,
                reloadSessionsOnOnline = reloadSessionsOnOnline,
            )
        }
    }

    private fun startGlobalEventsSync(target: TukaTarget, expectedSig: String) {
        globalEventsJob?.cancel()
        globalEventsJob = viewModelScope.launch {
            var consecutiveErrors = 0
            var backoffMs = 2_000L
            while (isActive && lastTargetSignature == expectedSig) {
                var failed = false
                agentRepository.subscribeGlobalEvents(target)
                    .catch { err ->
                        if (err is CancellationException) throw err
                        failed = true
                        consecutiveErrors++
                        val code = (err as? ApiException)?.statusCode
                        if (code == 401 || code == 403 || isConnectivityApiError(err) || consecutiveErrors >= 2) {
                            triggerQuietHealthRecheckIfIdle(
                                target = target,
                                expectedSig = expectedSig,
                                reloadSessionsOnOnline = false,
                            )
                        }
                    }
                    .collect { evt ->
                        if (lastTargetSignature != expectedSig) return@collect
                        consecutiveErrors = 0
                        backoffMs = 2_000L
                        val payloadObj = evt.payload as? JsonObject
                        when (evt.type) {
                            "user_question_requested" -> {
                                val questionElem = payloadObj?.get("question") ?: return@collect
                                val question = runCatching {
                                    json.decodeFromJsonElement<AgentPendingQuestion>(questionElem)
                                }.getOrNull() ?: return@collect
                                if (question.sessionId.isNotBlank()) {
                                    val key = sessionKey(question.sessionId)
                                    updateConversation(key) { it.copy(pendingQuestion = question) }
                                }
                            }
                            "user_question_resolved" -> {
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull.orEmpty()
                                val reqId = payloadObj?.get("requestId")?.jsonPrimitive?.contentOrNull.orEmpty()
                                if (sid.isNotBlank()) {
                                    val key = sessionKey(sid)
                                    updateConversation(key) { view ->
                                        if (reqId.isBlank() || view.pendingQuestion?.requestId == reqId) {
                                            view.copy(pendingQuestion = null)
                                        } else {
                                            view
                                        }
                                    }
                                }
                            }
                            "browser_agent_progress", "computer_agent_progress" -> {
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val invId = payloadObj?.get("invocationId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val callId = payloadObj?.get("callId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val step = payloadObj?.get("step")?.jsonPrimitive?.intOrNull ?: 0
                                val action = payloadObj?.get("action")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val shotPath = payloadObj?.get("screenshotPath")?.jsonPrimitive?.contentOrNull
                                    ?: payloadObj?.get("screenshot_path")?.jsonPrimitive?.contentOrNull
                                if (sid.isNotEmpty() && invId.isNotEmpty() && callId.isNotEmpty() && step > 0 && action.isNotEmpty()) {
                                    val progressKey = SubagentProgressKey(sid, invId, callId)
                                    _uiState.update { current ->
                                        val updated = recordSubagentProgressStep(
                                            existing = current.subagentSteps[progressKey].orEmpty(),
                                            step = step,
                                            action = action,
                                            screenshotPath = shotPath,
                                        )
                                        current.copy(
                                            subagentSteps = current.subagentSteps + (progressKey to updated),
                                        )
                                    }
                                }
                            }
                            "work_mode_changed" -> {
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull ?: return@collect
                                val element = payloadObj["event"] ?: return@collect
                                val event = runCatching { json.decodeFromJsonElement<AgentEvent>(element) }.getOrNull() ?: return@collect
                                _uiState.update { state ->
                                    if (sid != state.activeSessionId || state.events.any { it.id == event.id }) state
                                    else state.copy(events = state.events + event)
                                }
                            }
                            "session_title_updated" -> {
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val title = payloadObj?.get("title")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                if (sid.isNotEmpty() && title.isNotEmpty()) {
                                    _uiState.update { state ->
                                        state.copy(
                                            sessions = state.sessions.map { item ->
                                                if (item.id == sid) item.copy(title = title) else item
                                            },
                                        )
                                    }
                                }
                                loadSessions(quiet = true)
                            }
                            "default_model_updated" -> {
                                val next = (
                                    payloadObj?.get("defaultModel")?.jsonPrimitive?.contentOrNull
                                        ?: payloadObj?.get("default_model")?.jsonPrimitive?.contentOrNull
                                ).orEmpty().trim().lowercase()
                                if (next.isNotEmpty()) {
                                    val state = _uiState.value
                                    val models = state.availableModels.ifEmpty { listOf(next) }
                                    if (next in models) {
                                        applySyncedModelSettings(
                                            settings = AgentSettings(
                                                defaultModel = next,
                                                models = models,
                                                modelInfos = state.modelInfos,
                                            ),
                                            forceFollowDefault = next != state.defaultModel,
                                        )
                                    }
                                }
                            }
                            "run_started" -> {
                                loadSessions(quiet = true)
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                followExternalRun(sid)
                            }
                            "run_finished" -> {
                                loadSessions(quiet = true)
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                val source = payloadObj?.get("source")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                refreshSettledExternalRun(sid, source)
                            }
                            "session_updated" -> {
                                loadSessions(quiet = true)
                                val sid = payloadObj?.get("sessionId")?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                                refreshIdleUpdatedSession(sid)
                            }
                        }
                    }
                if (!isActive || lastTargetSignature != expectedSig) break
                delay(if (failed) backoffMs else 1_500L)
                if (failed) {
                    backoffMs = (backoffMs * 2).coerceAtMost(15_000L)
                }
            }
        }
    }

    fun refreshPendingQuestions(sessionIdFilter: String? = null) {
        if (!hasTargetConfigured()) return
        val expectedSig = lastTargetSignature
        viewModelScope.launch {
            runCatching { agentRepository.listPendingQuestions() }
                .onSuccess { questions ->
                    if (lastTargetSignature != expectedSig) return@onSuccess
                    val bySession = questions.associateBy { it.sessionId }
                    if (sessionIdFilter != null) {
                        val key = sessionKey(sessionIdFilter)
                        updateConversation(key) { it.copy(pendingQuestion = bySession[sessionIdFilter]) }
                    } else {
                        bySession.forEach { (sid, q) ->
                            updateConversation(sessionKey(sid)) { it.copy(pendingQuestion = q) }
                        }
                        val activeSid = _uiState.value.activeSessionId
                        if (activeSid != null && activeSid !in bySession) {
                            updateConversation(sessionKey(activeSid)) { it.copy(pendingQuestion = null) }
                        }
                    }
                }
        }
    }

    fun answerPendingQuestion(
        status: String,
        answers: List<AgentQuestionAnswer> = emptyList(),
        reason: String = "",
    ) {
        val question = _uiState.value.pendingQuestion ?: return
        if (_uiState.value.answeringQuestion) return
        val expectedSig = lastTargetSignature
        _uiState.update { it.copy(answeringQuestion = true, questionError = null) }
        viewModelScope.launch {
            runCatching {
                agentRepository.answerQuestion(
                    sessionId = question.sessionId,
                    requestId = question.requestId,
                    status = status,
                    answers = answers,
                    reason = reason,
                )
            }.onSuccess {
                if (lastTargetSignature != expectedSig) return@onSuccess
                val key = sessionKey(question.sessionId)
                updateConversation(key) { view ->
                    if (view.pendingQuestion?.requestId == question.requestId) {
                        view.copy(pendingQuestion = null)
                    } else {
                        view
                    }
                }
                _uiState.update { it.copy(answeringQuestion = false, questionError = null) }
            }.onFailure { error ->
                if (lastTargetSignature != expectedSig) return@onFailure
                if ((error as? ApiException)?.statusCode == 404) {
                    // 提问已在服务端结束或过期，清掉本地卡片。
                    updateConversation(sessionKey(question.sessionId)) { it.copy(pendingQuestion = null) }
                    _uiState.update { it.copy(answeringQuestion = false, questionError = null) }
                } else {
                    _uiState.update {
                        it.copy(
                            answeringQuestion = false,
                            questionError = error.message ?: "提交回答失败，请重试。",
                        )
                    }
                }
            }
        }
    }

    fun loadSessions(quiet: Boolean = false, retryAttempt: Int = 0) {
        if (!hasTargetConfigured()) return
        val target = targetStore.currentTarget()
        val expectedSig = lastTargetSignature
        if (!quiet && !_uiState.value.modelSettingsInitialized) {
            loadModelSettings(target)
        }
        sessionRetryJob?.cancel()
        sessionRetryJob = null
        sessionListJob?.cancel()
        val generation = ++sessionListGeneration
        val query = _uiState.value.sessionQuery.trim()
        val starredOnly = _uiState.value.starredOnly
        if (!quiet) {
            _uiState.update { it.copy(sessionsLoading = true, sessionsLoadingMore = false, sidebarError = null) }
        }
        sessionListJob = viewModelScope.launch {
            val result = try {
                Result.success(
                    agentRepository.listSessions(
                        query = query,
                        starredOnly = starredOnly,
                        target = target,
                    ),
                )
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Throwable) {
                Result.failure(err)
            }
            if (generation != sessionListGeneration || lastTargetSignature != expectedSig) return@launch

            result
                .onSuccess { response ->
                    sessionListCursor = response.nextCursor
                    sessionsLoadedSignature = expectedSig
                    agentRepository.recordTargetOnline(target)
                    _uiState.update {
                        it.copy(
                            connectionState = TukaConnectionState.ONLINE,
                            connectionMessage = null,
                            connectionReconnecting = false,
                            sessions = response.sessions,
                            // 无论是否 quiet，只要最新会话请求落地即结束骨架屏，避免并发静默刷新导致永久 loading。
                            sessionsLoading = false,
                            sessionsLoadingMore = false,
                            sessionsHasMore = response.hasMore,
                            sidebarError = null,
                        )
                    }
                }
                .onFailure { error ->
                    val statusCode = (error as? ApiException)?.statusCode
                    val isAuth = statusCode == 401 || statusCode == 403
                    if (isAuth) {
                        _uiState.update {
                            it.copy(
                                sessionsLoading = false,
                                sessionsLoadingMore = false,
                                sidebarError = null,
                            )
                        }
                        verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = false)
                        return@onFailure
                    }
                    if (_uiState.value.connectionState == TukaConnectionState.OFFLINE) {
                        _uiState.update {
                            it.copy(
                                sessionsLoading = false,
                                sessionsLoadingMore = false,
                                sidebarError = null,
                            )
                        }
                        return@onFailure
                    }
                    _uiState.update {
                        it.copy(
                            sessionsLoading = false,
                            sessionsLoadingMore = false,
                            sidebarError = error.message ?: "暂时无法加载会话。",
                        )
                    }
                    val isConnFail = isConnectivityApiError(error)
                    val isTransient5xx = statusCode != null && statusCode >= 500
                    if (retryAttempt < MAX_AUTO_SESSION_RETRIES && (isConnFail || isTransient5xx)) {
                        val delayMs = computeSessionRetryDelayMs(retryAttempt)
                        sessionRetryJob = viewModelScope.launch {
                            delay(delayMs)
                            if (lastTargetSignature != expectedSig) return@launch
                            val conn = _uiState.value.connectionState
                            if (conn == TukaConnectionState.OFFLINE || conn == TukaConnectionState.AUTH_ERROR) {
                                return@launch
                            }
                            loadSessions(quiet = false, retryAttempt = retryAttempt + 1)
                        }
                    } else if (isConnFail) {
                        verifyTargetHealth(target, expectedSig, quiet = true, reloadSessionsOnOnline = true)
                    }
                }
        }
    }

    fun loadModelSettings(
        target: TukaTarget = targetStore.currentTarget(),
        quiet: Boolean = false,
    ) {
        if (!hasTargetConfigured()) return
        val expectedSig = lastTargetSignature
        modelSettingsJob?.cancel()
        val generation = ++modelSettingsGeneration
        if (!quiet) {
            _uiState.update { it.copy(modelSettingsLoading = true, modelSettingsError = null) }
        }
        modelSettingsJob = viewModelScope.launch {
            val result = try {
                Result.success(agentRepository.getSettings(target = target))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Throwable) {
                Result.failure(err)
            }
            if (generation != modelSettingsGeneration || lastTargetSignature != expectedSig) {
                return@launch
            }
            result
                .onSuccess { settings ->
                    applySyncedModelSettings(
                        settings = settings,
                        forceFollowDefault = !_uiState.value.modelSettingsInitialized,
                    )
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(
                            modelSettingsLoading = false,
                            modelSettingsInitialized = true,
                            modelSettingsError = if (quiet) it.modelSettingsError else (error.message ?: "无法加载模型设置。"),
                        )
                    }
                    val statusCode = (error as? ApiException)?.statusCode
                    if (statusCode == 401 || statusCode == 403 || isConnectivityApiError(error)) {
                        triggerQuietHealthRecheckIfIdle(
                            target = target,
                            expectedSig = expectedSig,
                            reloadSessionsOnOnline = false,
                        )
                    }
                }
        }
    }

    private fun applySyncedModelSettings(
        settings: AgentSettings,
        forceFollowDefault: Boolean,
    ) {
        val current = _uiState.value
        val resolvedModels = settings.models.ifEmpty { current.availableModels }
        val resolvedInfos = settings.modelInfos.ifEmpty { current.modelInfos }
        val resolvedDefault = settings.defaultModel.takeIf { it.isNotBlank() } ?: current.defaultModel
        val defaultChanged = resolvedDefault != current.defaultModel
        val shouldFollowDefault = current.modelEditable && (
            forceFollowDefault ||
                defaultChanged ||
                current.selectedModel.isBlank() ||
                current.selectedModel == current.defaultModel ||
                (resolvedModels.isNotEmpty() && current.selectedModel !in resolvedModels)
        )
        val nextSelected = when {
            shouldFollowDefault -> resolvedDefault
            resolvedModels.isEmpty() || current.selectedModel in resolvedModels -> current.selectedModel
            else -> resolvedDefault
        }
        if (current.modelEditable && nextSelected != current.selectedModel) {
            val supportsImages = resolvedInfos.firstOrNull { it.name == nextSelected }?.supportsImages
                ?: agentModelSupportsImages(nextSelected)
            val supportsFiles = resolvedInfos.firstOrNull { it.name == nextSelected }?.supportsFiles
                ?: agentModelSupportsFiles(nextSelected)
            if (!supportsImages) {
                discardPendingAttachments()
            } else if (!supportsFiles) {
                discardPendingFiles()
            }
        }
        _uiState.update { state ->
            state.copy(
                defaultModel = resolvedDefault,
                selectedModel = nextSelected,
                availableModels = resolvedModels,
                modelInfos = resolvedInfos,
                modelSettingsLoading = false,
                modelSettingsInitialized = true,
                modelSettingsError = null,
            )
        }
    }

    fun selectModel(model: String) {
        val current = _uiState.value
        if (current.activeSessionId != null || current.events.isNotEmpty() || current.running || model !in current.availableModels) {
            return
        }
        if (!current.supportsImages(model)) {
            discardPendingAttachments()
        } else if (!current.supportsFiles(model)) {
            discardPendingFiles()
        }
        _uiState.update { state ->
            state.copy(selectedModel = model)
        }
    }

    fun selectProject(projectId: String) {
        val current = _uiState.value
        if (!current.projectEditable) return
        val next = projectId.trim()
        val nextName = current.projects.firstOrNull { it.id == next }?.name.orEmpty()
        appPreferences.setSelectedProjectId(current.activeTarget.id, next, nextName)
        _uiState.update { it.copy(selectedProjectId = next, selectedProjectName = nextName) }
    }

    private fun loadProjects(target: TukaTarget = targetStore.currentTarget()) {
        if (!hasTargetConfigured()) return
        val expectedSig = lastTargetSignature
        projectsJob?.cancel()
        projectsJob = viewModelScope.launch {
            val result = try {
                Result.success(agentRepository.listProjects(target = target))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Throwable) {
                Result.failure(err)
            }
            if (lastTargetSignature != expectedSig) return@launch
            result
                .onSuccess { projects ->
                    projectsLoadedSignature = expectedSig
                    val stored = appPreferences.selectedProjectId(target.id)
                    val matched = projects.firstOrNull { it.id == stored }
                    val validStored = stored.isBlank() || matched != null
                    val nextSelected = if (validStored) stored else ""
                    val nextName = matched?.name.orEmpty()
                    if (!validStored) {
                        appPreferences.setSelectedProjectId(target.id, "", "")
                    } else if (nextSelected.isNotBlank() && nextName.isNotBlank()) {
                        appPreferences.setSelectedProjectId(target.id, nextSelected, nextName)
                    }
                    _uiState.update { state ->
                        state.copy(
                            projects = projects,
                            selectedProjectId = if (state.projectEditable) nextSelected else state.selectedProjectId,
                            selectedProjectName = if (state.projectEditable) nextName else state.selectedProjectName,
                        )
                    }
                }
                .onFailure {
                    _uiState.update { it.copy(projects = emptyList()) }
                }
        }
    }

    fun loadMoreSessions() {
        if (!hasTargetConfigured()) return
        val state = _uiState.value
        val cursor = sessionListCursor
        if (state.sessionsLoading || state.sessionsLoadingMore || !state.sessionsHasMore || cursor.isNullOrBlank()) {
            return
        }
        val generation = sessionListGeneration
        val expectedSig = lastTargetSignature
        val query = state.sessionQuery.trim()
        _uiState.update { it.copy(sessionsLoadingMore = true) }
        viewModelScope.launch {
            runCatching { agentRepository.listSessions(query = query, cursor = cursor, starredOnly = state.starredOnly) }
                .onSuccess { response ->
                    if (generation != sessionListGeneration || lastTargetSignature != expectedSig) return@onSuccess
                    sessionListCursor = response.nextCursor
                    _uiState.update { current ->
                        current.copy(
                            sessions = (current.sessions + response.sessions).distinctBy { it.id },
                            sessionsLoadingMore = false,
                            sessionsHasMore = response.hasMore,
                            sidebarError = null,
                        )
                    }
                }
                .onFailure { error ->
                    if (generation != sessionListGeneration || lastTargetSignature != expectedSig) return@onFailure
                    _uiState.update {
                        it.copy(
                            sessionsLoadingMore = false,
                            sidebarError = error.message ?: "暂时无法加载更多会话。",
                        )
                    }
                }
        }
    }

    fun setSessionQuery(query: String) {
        if (query == _uiState.value.sessionQuery) return
        sessionSearchJob?.cancel()
        sessionRetryJob?.cancel()
        sessionListJob?.cancel()
        sessionListGeneration++
        sessionListCursor = null
        val offline = _uiState.value.connectionState == TukaConnectionState.OFFLINE ||
            _uiState.value.connectionState == TukaConnectionState.AUTH_ERROR
        _uiState.update {
            it.copy(
                sessionQuery = query,
                sessions = emptyList(),
                sessionsLoading = !offline,
                sessionsLoadingMore = false,
                sessionsHasMore = false,
                sidebarError = null,
            )
        }
        if (offline) return
        sessionSearchJob = viewModelScope.launch {
            delay(SESSION_SEARCH_DEBOUNCE_MS)
            loadSessions()
        }
    }

    fun setStarredOnly(starredOnly: Boolean) {
        if (starredOnly == _uiState.value.starredOnly) return
        sessionSearchJob?.cancel()
        sessionRetryJob?.cancel()
        sessionListJob?.cancel()
        sessionListGeneration++
        sessionListCursor = null
        val offline = _uiState.value.connectionState == TukaConnectionState.OFFLINE ||
            _uiState.value.connectionState == TukaConnectionState.AUTH_ERROR
        _uiState.update {
            it.copy(
                starredOnly = starredOnly,
                sessions = emptyList(),
                sessionsLoading = !offline,
                sessionsLoadingMore = false,
                sessionsHasMore = false,
                sidebarError = null,
            )
        }
        if (offline) return
        loadSessions()
    }

    private fun updateConversation(
        key: String,
        transform: (ConversationView) -> ConversationView,
    ): ConversationView {
        val next = conversationStore.update(key, transform)
        val sessionId = sessionIdFromKey(key)
        _uiState.update { state ->
            val runningIds = when {
                sessionId == null -> state.runningSessionIds
                next.running -> state.runningSessionIds + sessionId
                else -> state.runningSessionIds - sessionId
            }
            if (activeConversationKey != key) {
                state.copy(runningSessionIds = runningIds)
            } else {
                state.copy(
                    events = next.events,
                    imageDimensions = next.imageDimensions,
                    running = next.running,
                    pendingQuestion = next.pendingQuestion,
                    queuedMessages = next.queuedMessages,
                    backgroundSyncing = next.backgroundSyncing,
                    streamError = next.streamError,
                    runningSessionIds = runningIds,
                )
            }
        }
        return next
    }

    private fun activateConversation(
        key: String,
        sessionId: String?,
        loading: Boolean,
    ) {
        activeConversationKey = key
        val view = conversationStore.ensure(key)
        _uiState.update {
            it.copy(
                activeSessionId = sessionId,
                events = view.events,
                imageDimensions = view.imageDimensions,
                conversationLoading = loading,
                running = view.running,
                pendingQuestion = view.pendingQuestion,
                questionError = null,
                queuedMessages = view.queuedMessages,
                backgroundSyncing = view.backgroundSyncing,
                streamError = view.streamError,
            )
        }
    }

    private fun acquireStreamKeepAlive() {
        keepAliveHolders++
        if (keepAliveHolders == 1) keepAlive.acquire()
    }

    private fun releaseStreamKeepAlive() {
        if (keepAliveHolders == 0) return
        keepAliveHolders--
        if (keepAliveHolders == 0) keepAlive.release()
    }

    /** 回到新对话：只切换视图，其他会话的 SSE 继续在后台接收。 */
    fun startNewConversation() {
        discardPendingAttachments()
        detailJob?.cancel()
        detailJob = null
        val hadSearch = _uiState.value.sessionQuery.isNotEmpty()
        pendingExternalRunSessionId = null
        val key = newDraftKey()
        conversationStore.put(key, ConversationView())
        activateConversation(key, sessionId = null, loading = false)
        if (hadSearch) {
            setSessionQuery("")
        } else {
            _uiState.update { it.copy(sessionQuery = "") }
        }

        _uiState.update { it.copy(selectedModel = it.defaultModel) }
    }

    /** 从其他页面带入提问草稿并切换到新对话，供用户确认或切换模型后发送。 */
    fun openNewConversationWithDraft(prompt: String) {
        val normalized = prompt.trim()
        if (normalized.isEmpty()) return
        startNewConversation()
        _uiState.update { it.copy(pendingComposerPrompt = normalized) }
    }

    fun consumePendingComposerPrompt() {
        _uiState.update { it.copy(pendingComposerPrompt = null) }
    }

    /** 选中会话：已有实时流或 event 同步时直接切换缓存，不中断后台任务。 */
    fun selectSession(sessionId: String) {
        discardPendingAttachments()
        val current = _uiState.value
        if (sessionId == current.activeSessionId && !current.conversationLoading) return
        detailJob?.cancel()
        pendingExternalRunSessionId = null
        val key = sessionKey(sessionId)
        val hasLiveState = sessionStreams.containsKey(key) || syncJobs[key]?.isActive == true
        activateConversation(key, sessionId, loading = !hasLiveState)
        current.sessions.firstOrNull { it.id == sessionId }?.let { session ->
            val projectId = session.projectId.orEmpty()
            val projectName = current.projects.firstOrNull { it.id == projectId }?.name.orEmpty()
            appPreferences.setSelectedProjectId(current.activeTarget.id, projectId, projectName.takeIf { it.isNotBlank() })
            _uiState.update {
                it.copy(
                    selectedModel = session.model?.takeIf { model -> model.isNotBlank() } ?: it.selectedModel,
                    selectedProjectId = projectId,
                    selectedProjectName = projectName,
                )
            }
        }
        if (hasLiveState) {
            detailJob = null
            return
        }
        val expectedSig = lastTargetSignature
        detailJob = viewModelScope.launch {
            runCatching { agentRepository.getSession(sessionId) }
                .onSuccess { detail ->
                    if (lastTargetSignature != expectedSig) return@onSuccess
                    applySessionDetail(sessionId, detail)
                    val deferredRun = pendingExternalRunSessionId == sessionId
                    if (deferredRun) {
                        pendingExternalRunSessionId = null
                    }
                    if (detail.running || deferredRun) {
                        interruptedSessionIds += sessionId
                        startSessionSync(sessionId, pollImmediately = true)
                    } else {
                        interruptedSessionIds -= sessionId
                    }
                }
                .onFailure { error ->
                    if (lastTargetSignature != expectedSig) return@onFailure
                    _uiState.update { state ->
                        if (state.activeSessionId != sessionId) return@update state
                        state.copy(
                            conversationLoading = false,
                            streamError = error.message ?: "加载会话失败。",
                        )
                    }
                }
        }
    }

    fun addImage(name: String, mimeType: String, bytes: ByteArray) {
        val state = _uiState.value
        if (state.targetOfflineOrAuthError) {
            _uiState.update { it.copy(imageUploadError = "当前节点暂不可达，请重连或切换目标后再添加图片。") }
            return
        }
        val supportedMimeType = mimeType in setOf("image/jpeg", "image/png", "image/webp", "image/gif")
        val totalBytes = (state.pendingImages.sumOf { it.size } + state.pendingFiles.sumOf { it.size } +
            reservedImageUploadBytes + bytes.size)
        if (!state.supportsImages(state.selectedModel) ||
            state.pendingImages.size + state.pendingFiles.size + state.imageUploadsInProgress >= 4 || !supportedMimeType ||
            bytes.isEmpty() || bytes.size > 10 * 1024 * 1024 || totalBytes > 20 * 1024 * 1024) {
            return
        }
        val order = ++localEventSeq
        val localId = "upload-$order"
        val generation = imageUploadGeneration
        reservedImageUploadBytes += bytes.size
        _uiState.update { it.copy(imageUploadsInProgress = it.imageUploadsInProgress + 1, imageUploadError = null) }
        viewModelScope.launch {
            try {
                val uploaded = agentRepository.uploadMedia(name, mimeType, bytes)
                if (generation == imageUploadGeneration) {
                    val pending = PendingAgentImage(
                        localId = localId,
                        name = uploaded.name,
                        mimeType = uploaded.mimeType,
                        url = uploaded.url,
                        size = uploaded.size,
                        order = order,
                        uri = uploaded.uri,
                    )
                    _uiState.update { it.copy(pendingImages = (it.pendingImages + pending).sortedBy(PendingAgentImage::order)) }
                }
            } catch (error: Throwable) {
                if (error !is CancellationException && generation == imageUploadGeneration) {
                    _uiState.update { it.copy(imageUploadError = error.message ?: "图片上传失败，请重试。") }
                }
            } finally {
                reservedImageUploadBytes -= bytes.size
                _uiState.update { it.copy(imageUploadsInProgress = (it.imageUploadsInProgress - 1).coerceAtLeast(0)) }
            }
        }
    }

    fun removeImage(localId: String) {
        _uiState.update { it.copy(pendingImages = it.pendingImages.filterNot { image -> image.localId == localId }, imageUploadError = null) }
    }

    fun addFile(name: String, bytes: ByteArray) {
        val state = _uiState.value
        if (state.targetOfflineOrAuthError) {
            _uiState.update { it.copy(imageUploadError = "当前节点暂不可达，请重连或切换目标后再添加附件。") }
            return
        }
        val mimeType = agentDocumentMimeType(name)
        val totalBytes = (state.pendingImages.sumOf { it.size } + state.pendingFiles.sumOf { it.size } +
            reservedImageUploadBytes + bytes.size)
        if (!state.supportsFiles(state.selectedModel) || mimeType == null ||
            state.pendingImages.size + state.pendingFiles.size + state.imageUploadsInProgress >= 4 ||
            bytes.isEmpty() || bytes.size > 10 * 1024 * 1024 || totalBytes > 20 * 1024 * 1024) {
            val message = if (!state.supportsFiles(state.selectedModel)) {
                "当前模型仅支持上传图片。"
            } else {
                "文件格式不受支持，或附件数量/大小超过限制。"
            }
            _uiState.update { it.copy(imageUploadError = message) }
            return
        }
        val order = ++localEventSeq
        val localId = "upload-$order"
        val generation = imageUploadGeneration
        reservedImageUploadBytes += bytes.size
        _uiState.update { it.copy(imageUploadsInProgress = it.imageUploadsInProgress + 1, imageUploadError = null) }
        viewModelScope.launch {
            try {
                val uploaded = agentRepository.uploadMedia(name, mimeType, bytes)
                if (generation == imageUploadGeneration) {
                    val pending = PendingAgentFile(
                        localId = localId,
                        name = uploaded.name,
                        mimeType = uploaded.mimeType,
                        url = uploaded.url,
                        size = uploaded.size,
                        order = order,
                        uri = uploaded.uri,
                    )
                    _uiState.update { it.copy(pendingFiles = (it.pendingFiles + pending).sortedBy(PendingAgentFile::order)) }
                }
            } catch (error: Throwable) {
                if (error !is CancellationException && generation == imageUploadGeneration) {
                    _uiState.update { it.copy(imageUploadError = error.message ?: "文件上传失败，请重试。") }
                }
            } finally {
                reservedImageUploadBytes -= bytes.size
                _uiState.update { it.copy(imageUploadsInProgress = (it.imageUploadsInProgress - 1).coerceAtLeast(0)) }
            }
        }
    }

    fun removeFile(localId: String) {
        _uiState.update { it.copy(pendingFiles = it.pendingFiles.filterNot { file -> file.localId == localId }, imageUploadError = null) }
    }

    private fun discardPendingAttachments() {
        imageUploadGeneration++
        _uiState.update { it.copy(pendingImages = emptyList(), pendingFiles = emptyList(), imageUploadError = null) }
    }

    private fun discardPendingFiles() {
        imageUploadGeneration++
        _uiState.update { it.copy(pendingFiles = emptyList(), imageUploadError = null) }
    }

    fun send(rawText: String): Boolean {
        if (rollbackInProgress) return false
        val message = rawText.trim()
        val state = _uiState.value
        val images = state.pendingImages
        val files = state.pendingFiles
        val key = activeConversationKey
        val selectedModel = state.selectedModel
        val view = conversationStore.get(key)
        if ((message.isEmpty() && images.isEmpty() && files.isEmpty()) ||
            state.conversationLoading || state.imageUploadsInProgress > 0 || !hasTargetConfigured()) return false
        if (state.targetOfflineOrAuthError) {
            updateConversation(key) {
                it.copy(
                    streamError = state.connectionMessage ?: "当前目标 Tuka 已离线，请重连或切换目标后再发送。",
                )
            }
            return false
        }
        if (files.isNotEmpty() && !state.supportsFiles(selectedModel)) {
            _uiState.update { it.copy(imageUploadError = "当前模型仅支持上传图片。") }
            return false
        }
        val queuedMessage = QueuedAgentMessage(
            localId = "queue-${++localEventSeq}",
            text = message,
            images = images,
            files = files,
            model = selectedModel,
        )
        _uiState.update { it.copy(pendingImages = emptyList(), pendingFiles = emptyList(), imageUploadError = null) }
        if (view.running || view.queuedMessages.isNotEmpty()) {
            updateConversation(key) {
                it.copy(queuedMessages = it.queuedMessages + queuedMessage, streamError = null)
            }
            drainQueuedMessage(key)
            return true
        }
        startMessage(key, queuedMessage)
        return true
    }

    fun beginQueuedMessageEdit(localId: String) {
        val key = conversationStore.keyForQueuedMessage(localId) ?: return
        updateConversation(key) { view ->
            view.copy(
                queuedMessages = view.queuedMessages.map { item ->
                    if (item.localId == localId) item.copy(isEditing = true) else item
                },
            )
        }
    }

    fun cancelQueuedMessageEdit(localId: String) {
        val key = conversationStore.keyForQueuedMessage(localId) ?: return
        updateConversation(key) { view ->
            view.copy(
                queuedMessages = view.queuedMessages.map { item ->
                    if (item.localId == localId) item.copy(isEditing = false) else item
                },
            )
        }
        drainQueuedMessage(key)
    }

    fun updateQueuedMessage(localId: String, rawText: String) {
        val key = conversationStore.keyForQueuedMessage(localId) ?: return
        val queuedMessage = conversationStore.get(key).queuedMessages
            .firstOrNull { it.localId == localId } ?: return
        val message = rawText.trim()
        if (message.isEmpty() && queuedMessage.images.isEmpty() && queuedMessage.files.isEmpty()) return
        updateConversation(key) { view ->
            view.copy(
                queuedMessages = view.queuedMessages.map { item ->
                    if (item.localId == localId) {
                        item.copy(text = message, isEditing = false)
                    } else {
                        item
                    }
                },
            )
        }
        drainQueuedMessage(key)
    }

    fun deleteQueuedMessage(localId: String) {
        val key = conversationStore.keyForQueuedMessage(localId) ?: return
        updateConversation(key) { view ->
            view.copy(
                queuedMessages = view.queuedMessages.filterNot { it.localId == localId },
            )
        }
        drainQueuedMessage(key)
    }

    private fun startMessage(key: String, queuedMessage: QueuedAgentMessage) {
        val sessionId = sessionIdFromKey(key)
        val message = queuedMessage.text
        val images = queuedMessage.images
        val files = queuedMessage.files
        val selectedModel = queuedMessage.model
        val imageInputs = images.map { image ->
            AgentImageInput(
                name = image.name,
                mimeType = image.mimeType,
                url = image.uri.ifBlank { image.url },
            )
        }
        val imageParts = images.map { image ->
            AgentPart(type = "image", name = image.name, mimeType = image.mimeType, url = image.url.ifBlank { image.uri })
        }
        val fileInputs = files.map { file ->
            AgentFileInput(
                name = file.name,
                mimeType = file.mimeType,
                url = file.uri.ifBlank { file.url },
            )
        }
        val fileParts = files.map { file ->
            AgentPart(type = "file", name = file.name, mimeType = file.mimeType, url = file.url.ifBlank { file.uri })
        }
        val textParts = message.takeIf { it.isNotEmpty() }?.let { listOf(AgentPart(type = "text", text = it)) }.orEmpty()

        val optimisticEvent = AgentEvent(
            id = newLocalId(),
            author = "user",
            partial = false,
            parts = imageParts + fileParts + textParts,
            local = true,
        )
        updateConversation(key) {
            it.copy(
                events = it.events + optimisticEvent,
                running = true,
                backgroundSyncing = false,
                streamError = null,
                pendingQuestion = null,
            )
        }
        val stream = SessionStream(
            key = key,
            sessionId = sessionId,
            optimisticEventId = optimisticEvent.id,
        )
        val coalescer = StreamEventCoalescer(
            scope = viewModelScope,
            onFlush = { batch ->
                if (!stream.stopRequested && sessionStreams[stream.key] === stream) {
                    mergeEvents(stream.key, batch)
                }
            },
        )
        stream.coalescer = coalescer
        sessionStreams[key] = stream
        stopSessionSync(key)
        var completed = false
        var streamAccepted = false
        var streamReportedFailure = false
        var failureMessage: String? = null
        sessionId?.let { interruptedSessionIds -= it }

        val expectedSig = lastTargetSignature
        // 流式期间前台服务 + wake lock 保活，切后台后流尽量实时继续。
        acquireStreamKeepAlive()
        stream.job = viewModelScope.launch {
            try {
                agentRepository.streamMessage(
                    sessionId = sessionId,
                    message = message,
                    model = selectedModel.takeIf { sessionId == null },
                    projectId = _uiState.value.selectedProjectId.takeIf { sessionId == null && it.isNotBlank() },
                    images = imageInputs,
                    files = fileInputs,
                ).collect { packet ->
                    streamAccepted = true
                    when (packet) {
                        is AgentStreamPacket.Session -> {
                            coalescer.flush()
                            adoptStreamSession(stream, packet)
                            if (stream.stopRequested) {
                                cancelBoundStream(stream)
                                return@collect
                            }
                        }
                        is AgentStreamPacket.Event -> {
                            coalescer.enqueue(packet.event)
                            // 当模型发出 ask_user 工具调用时，主动补拉一次挂起问题，与全局 SSE 形成双保险。
                            if (packet.event.parts.any { it.isToolCall && it.name == "ask_user" }) {
                                stream.sessionId?.let { sid ->
                                    viewModelScope.launch {
                                        delay(150)
                                        refreshPendingQuestions(sid)
                                    }
                                }
                            }
                        }
                        is AgentStreamPacket.Failure -> {
                            coalescer.discard()
                            streamReportedFailure = true
                            failureMessage = packet.message
                            updateConversation(stream.key) {
                                it.copy(
                                    events = it.events.filter { event -> !event.partial },
                                    streamError = packet.message,
                                    pendingQuestion = null,
                                )
                            }
                        }
                        is AgentStreamPacket.Done -> {
                            coalescer.flush()
                            completed = true
                            (packet.sessionId ?: stream.sessionId)?.let { interruptedSessionIds -= it }
                        }
                    }
                }
            } catch (error: CancellationException) {
                throw error
            } catch (error: Throwable) {
                failureMessage = streamErrorMessage(error)
                val statusCode = (error as? ApiException)?.statusCode
                if (!streamAccepted && (statusCode == 401 || statusCode == 403 || isConnectivityApiError(error))) {
                    triggerQuietHealthRecheckIfIdle(
                        target = targetStore.currentTarget(),
                        expectedSig = expectedSig,
                        reloadSessionsOnOnline = false,
                    )
                }
            } finally {
                if (completed && !stream.stopRequested && !stream.suppressRecovery) {
                    coalescer.flush()
                } else {
                    coalescer.discard()
                }
                if (sessionStreams[stream.key] === stream) {
                    sessionStreams.remove(stream.key)
                }
                if (lastTargetSignature == expectedSig) {
                    val shouldRecover =
                        streamAccepted &&
                            !streamReportedFailure &&
                            !completed &&
                            !stream.stopRequested &&
                            !stream.suppressRecovery &&
                            stream.sessionId != null
                    when {
                        shouldRecover -> {
                            val id = checkNotNull(stream.sessionId)
                            interruptedSessionIds += id
                            updateConversation(stream.key) {
                                it.copy(
                                    events = it.events.filter { event -> !event.partial },
                                    running = true,
                                    backgroundSyncing = true,
                                    // 已切换到 run_events 自动恢复，过程中无需打扰用户。
                                    streamError = null,
                                )
                            }
                            startSessionSync(id, pollImmediately = true)
                        }
                        !completed && !stream.stopRequested && !stream.suppressRecovery -> {
                            updateConversation(stream.key) {
                                it.copy(
                                    events = it.events.filter { event ->
                                        !event.partial &&
                                            (streamAccepted || event.id != optimisticEvent.id)
                                    },
                                    running = false,
                                    backgroundSyncing = false,
                                    pendingQuestion = null,
                                    streamError = failureMessage
                                        ?: "连接意外中断，未完成的回答已丢弃，请重试。",
                                )
                            }
                            // 请求在服务端尚未受理即断线/超时：恢复用户输入与附件，避免草稿丢失。
                            if (!streamAccepted && activeConversationKey == stream.key) {
                                _uiState.update { current ->
                                    current.copy(
                                        pendingComposerPrompt = current.pendingComposerPrompt
                                            ?: message.takeIf { it.isNotEmpty() },
                                        pendingImages = if (current.pendingImages.isEmpty()) images else current.pendingImages,
                                        pendingFiles = if (current.pendingFiles.isEmpty()) files else current.pendingFiles,
                                    )
                                }
                            }
                            drainQueuedMessage(stream.key)
                        }
                        completed && !stream.suppressRecovery -> {
                            updateConversation(stream.key) {
                                it.copy(running = false, backgroundSyncing = false, pendingQuestion = null)
                            }
                            drainQueuedMessage(stream.key)
                        }
                    }
                    loadSessions(quiet = true)
                }
                releaseStreamKeepAlive()
            }
        }
    }

    private fun drainQueuedMessage(key: String) {
        if (rollbackSessionId != null && sessionIdFromKey(key) == rollbackSessionId) return
        val view = conversationStore.get(key)
        if (view.running || sessionStreams.containsKey(key) || syncJobs[key]?.isActive == true) return
        val next = view.queuedMessages.firstOrNull() ?: return
        if (next.isEditing) return
        updateConversation(key) { it.copy(queuedMessages = it.queuedMessages.drop(1)) }
        startMessage(key, next)
    }

    /**
     * 停止生成：先显式取消服务端 run，再中断流、丢弃 partial 事件，稍后与服务端对齐。
     */
    fun stopGeneration() {
        val key = activeConversationKey
        val sessionId = sessionIdFromKey(key)
        val stream = sessionStreams[key]
        val hadRun = stream != null || syncJobs[key]?.isActive == true ||
            conversationStore.get(key).running
        if (!hadRun) return

        stopSessionSync(key)
        stream?.coalescer?.discard()
        sessionId?.let { interruptedSessionIds -= it }
        updateConversation(key) {
            it.copy(
                running = false,
                backgroundSyncing = false,
                pendingQuestion = null,
                events = it.events.filter { event -> !event.partial },
                streamError = "已停止本次回答。",
            )
        }

        if (stream != null && stream.sessionId == null) {
            stream.stopRequested = true
            return
        }
        stream?.stopRequested = true
        stream?.let(::cancelBoundStream)
        if (stream == null && sessionId != null) {
            cancelServerRun(sessionId, key)
        }
    }

    /** 回前台时对齐服务端与挂起提问，并启动在线态前台健康心跳。 */
    fun onForeground() {
        isForeground = true
        onAppResumed()
        if (!hasTargetConfigured()) return
        if (_uiState.value.connectionState == TukaConnectionState.ONLINE) {
            loadModelSettings(targetStore.currentTarget(), quiet = true)
        }
        for (sessionId in interruptedSessionIds.toList()) {
            val key = sessionKey(sessionId)
            if (!sessionStreams.containsKey(key)) {
                startSessionSync(sessionId, pollImmediately = true)
            }
        }
        val activeSid = _uiState.value.activeSessionId
        if (activeSid != null && _uiState.value.running) {
            refreshPendingQuestions(activeSid)
        }
    }

    /** 切出 AI 助手页或应用退后台时停止前台健康心跳，避免无谓耗电。 */
    fun onBackground() {
        isForeground = false
        onlineHeartbeatJob?.cancel()
        onlineHeartbeatJob = null
        networkRecheckJob?.cancel()
        networkRecheckJob = null
    }

    fun dismissStreamError() {
        updateConversation(activeConversationKey) { it.copy(streamError = null) }
    }

    private var rollbackInProgress = false
    private var rollbackSessionId: String? = null

    fun exitPlan(ticket: String, onError: () -> Unit) {
        val current = _uiState.value
        val id = current.activeSessionId ?: return
        if (current.running) return
        viewModelScope.launch {
            runCatching { agentRepository.exitPlan(id, ticket) }.onSuccess { detail ->
                val now = _uiState.value
                if (now.activeTarget == current.activeTarget && now.activeSessionId == id && !now.running) {
                    applySessionDetail(id, detail)
                }
            }.onFailure { onError() }
        }
    }

    fun rollbackTurn(event: AgentEvent, onResult: (Result<Unit>) -> Unit) {
        val state = _uiState.value
        val sessionId = state.activeSessionId
        if (sessionId == null || rollbackInProgress) {
            onResult(Result.failure(IllegalStateException("会话正在处理请求，请稍后重试")))
            return
        }
        rollbackInProgress = true
        rollbackSessionId = sessionId
        val key = sessionKey(sessionId)
        stopSessionSync(key)
        interruptedSessionIds -= sessionId
        if (pendingExternalRunSessionId == sessionId) {
            pendingExternalRunSessionId = null
        }
        val oldStream = sessionStreams.remove(key)
        oldStream?.suppressRecovery = true
        oldStream?.coalescer?.discard()
        oldStream?.job?.cancel()
        updateConversation(key) {
            it.copy(queuedMessages = emptyList(), running = false, backgroundSyncing = false, pendingQuestion = null)
        }
        viewModelScope.launch {
            val result = runCatching {
                oldStream?.job?.join()
                val detail = agentRepository.rollbackSession(sessionId, event.id ?: error("消息尚未保存"))
                updateConversation(sessionKey(sessionId)) { it.copy(queuedMessages = emptyList()) }
                applySessionDetail(sessionId, detail, clearErrorOnSuccess = true)
                if (_uiState.value.activeSessionId == sessionId) {
                    _uiState.update { current ->
                        current.copy(
                            pendingImages = event.parts.filter { it.isImage && !it.url.isNullOrBlank() }.map {
                                PendingAgentImage(
                                    localId = UUID.randomUUID().toString(),
                                    name = it.name ?: "图片",
                                    mimeType = it.mimeType ?: "image/jpeg",
                                    url = it.url!!,
                                    size = 0,
                                    uri = it.url,
                                )
                            },
                            pendingFiles = event.parts.filter { it.isFile && !it.url.isNullOrBlank() }.map {
                                PendingAgentFile(
                                    localId = UUID.randomUUID().toString(),
                                    name = it.name ?: "文件",
                                    mimeType = it.mimeType ?: "application/octet-stream",
                                    url = it.url!!,
                                    size = 0,
                                    uri = it.url,
                                )
                            },
                        )
                    }
                }
                loadSessions(quiet = true)
            }
            rollbackInProgress = false
            rollbackSessionId = null
            if (result.isFailure) startSessionSync(sessionId, pollImmediately = true)
            onResult(result)
        }
    }

    fun renameSession(sessionId: String, title: String) {
        val normalized = title.trim()
        if (normalized.isEmpty()) return
        viewModelScope.launch {
            runCatching { agentRepository.renameSession(sessionId, normalized) }
                .onSuccess {
                    _uiState.update { state ->
                        state.copy(
                            sidebarError = null,
                            sessions = state.sessions.map {
                                if (it.id == sessionId) it.copy(title = normalized) else it
                            },
                        )
                    }
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(sidebarError = error.message ?: "重命名失败，请重试。")
                    }
                }
        }
    }

    fun setSessionStarred(sessionId: String, starred: Boolean) {
        val previous = _uiState.value.sessions.firstOrNull { it.id == sessionId } ?: return
        _uiState.update { state ->
            val sessions = state.sessions.map {
                if (it.id == sessionId) it.copy(starred = starred, pinned = starred) else it
            }.let { items ->
                if (state.starredOnly) items.filter { it.isPinned } else items
            }
            state.copy(sidebarError = null, sessions = sessions)
        }
        viewModelScope.launch {
            runCatching { agentRepository.setSessionStarred(sessionId, starred) }
                .onFailure { error ->
                    _uiState.update { state ->
                        val restored = state.sessions
                            .map { if (it.id == sessionId) previous else it }
                            .let { items ->
                                if (items.any { it.id == sessionId }) items else listOf(previous) + items
                            }
                        state.copy(
                            sessions = restored.distinctBy { it.id },
                            sidebarError = error.message ?: "更新置顶状态失败，请重试。",
                        )
                    }
                    loadSessions(quiet = true)
                }
        }
    }

    fun deleteSession(sessionId: String) {
        viewModelScope.launch {
            runCatching { agentRepository.deleteSession(sessionId) }
                .onSuccess {
                    _uiState.update { state ->
                        state.copy(
                            sidebarError = null,
                            sessions = state.sessions.filterNot { it.id == sessionId },
                        )
                    }
                    if (_uiState.value.activeSessionId == sessionId) {
                        startNewConversation()
                    }
                }
                .onFailure { error ->
                    _uiState.update {
                        it.copy(sidebarError = error.message ?: "删除会话失败，请重试。")
                    }
                }
        }
    }

    /** 流式首帧携带会话 ID：新会话缓存和 Job 在此原子迁移到真实 session key。 */
    private fun adoptStreamSession(stream: SessionStream, packet: AgentStreamPacket.Session) {
        val previousKey = stream.key
        val nextKey = sessionKey(packet.sessionId)
        stream.sessionId = packet.sessionId
        if (previousKey != nextKey) {
            conversationStore.move(previousKey, nextKey)
            if (sessionStreams[previousKey] === stream) {
                sessionStreams.remove(previousKey)
                sessionStreams[nextKey] = stream
            }
            stream.key = nextKey
            if (activeConversationKey == previousKey) {
                activeConversationKey = nextKey
            }
        }
        sessionListGeneration++
        _uiState.update { state ->
            val existing = state.sessions.firstOrNull { it.id == packet.sessionId }
            val session = ChatSession(
                id = packet.sessionId,
                title = packet.title.ifBlank { existing?.title ?: EMPTY_SESSION_TITLE },
                source = existing?.source,
                updatedAt = existing?.updatedAt,
                model = packet.model ?: existing?.model ?: _uiState.value.selectedModel,
                starred = existing?.isPinned ?: false,
                pinned = existing?.isPinned ?: false,
                projectId = existing?.projectId ?: _uiState.value.selectedProjectId.takeIf { it.isNotBlank() },
            )
            state.copy(
                sessionsLoading = false,
                sessionsLoadingMore = false,
                activeSessionId = if (activeConversationKey == nextKey) {
                    packet.sessionId
                } else {
                    state.activeSessionId
                },
                sessions = (listOf(session) + state.sessions.filterNot { it.id == packet.sessionId })
                    .let { items -> if (state.starredOnly) items.filter { it.isPinned } else items },
            )
        }
        updateConversation(nextKey) { it.copy(running = !stream.stopRequested) }
    }

    private fun mergeEvents(key: String, incoming: List<AgentEvent>) {
        if (incoming.isEmpty()) return
        updateConversation(key) { view ->
            val merged = incoming.fold(view.events, ::mergeIncomingEvent)
            view.copy(events = merged)
        }
    }

    private fun applySessionDetail(
        sessionId: String,
        detail: SessionDetailResponse,
        clearErrorOnSuccess: Boolean = false,
    ) {
        val key = sessionKey(sessionId)
        updateConversation(key) { view ->
            view.copy(
                events = normalizePersistedEvents(detail.events),
                imageDimensions = detail.imageDimensions,
                running = detail.running,
                backgroundSyncing = detail.running,
                pendingQuestion = detail.pendingQuestion,
                streamError = if (clearErrorOnSuccess) null else view.streamError,
            )
        }
        _uiState.update { state ->
            state.copy(
                conversationLoading = if (activeConversationKey == key) false else state.conversationLoading,
                sessions = detail.session?.let { session ->
                    state.sessions.map {
                        if (it.id == session.id) {
                            session.copy(starred = it.isPinned, pinned = it.isPinned)
                        } else {
                            it
                        }
                    }
                } ?: state.sessions,
                selectedModel = detail.session?.model?.takeIf { it.isNotBlank() } ?: state.selectedModel,
                selectedProjectId = detail.session?.projectId?.let { id ->
                    val name = state.projects.firstOrNull { it.id == id }?.name
                    appPreferences.setSelectedProjectId(state.activeTarget.id, id, name)
                    id
                } ?: state.selectedProjectId,
                selectedProjectName = detail.session?.projectId?.let { id ->
                    state.projects.firstOrNull { it.id == id }?.name ?: state.selectedProjectName
                } ?: state.selectedProjectName,
            )
        }
        if (!detail.running) drainQueuedMessage(key)
    }

    /**
     * 当前打开的会话收到外部 run_started（飞书、定时任务）时，按状态机决定是否立即跟上 run_events。
     * 本端已有 SSE、回滚中或已在同步时不污染 interruptedSessionIds；详情加载中则延后到加载完成再挂载。
     */
    private fun followExternalRun(sessionId: String) {
        val state = _uiState.value
        val key = sessionKey(sessionId)
        when (
            decideExternalRunFollow(
                sessionId = sessionId,
                activeSessionId = state.activeSessionId,
                conversationLoading = state.conversationLoading,
                rollbackSessionId = rollbackSessionId,
                hasLocalStream = sessionStreams.containsKey(key),
                hasActiveSync = syncJobs[key]?.isActive == true,
            )
        ) {
            ExternalRunFollowAction.IGNORE -> return
            ExternalRunFollowAction.DEFER_UNTIL_LOADED -> {
                pendingExternalRunSessionId = sessionId
            }
            ExternalRunFollowAction.START_SYNC -> {
                pendingExternalRunSessionId = null
                interruptedSessionIds += sessionId
                startSessionSync(sessionId, pollImmediately = true)
            }
        }
    }

    /**
     * 仅当外部渠道（飞书、定时任务）结束且当前会话未挂同步（如重连期间错过 run_started）时，
     * 补拉一次持久会话详情完成对账；不干扰本端 SSE 正常结束流程。
     */
    private fun refreshSettledExternalRun(sessionId: String, source: String) {
        if (source != "feishu" && source != "schedule") return
        refreshIdleUpdatedSession(sessionId)
    }

    private fun refreshIdleUpdatedSession(sessionId: String) {
        val state = _uiState.value
        val key = sessionKey(sessionId)
        if (sessionId.isBlank() ||
            state.activeSessionId != sessionId ||
            state.conversationLoading ||
            rollbackSessionId == sessionId ||
            sessionStreams.containsKey(key) ||
            syncJobs[key]?.isActive == true
        ) {
            return
        }
        val expectedSig = lastTargetSignature
        viewModelScope.launch {
            runCatching { agentRepository.getSession(sessionId) }
                .onSuccess { detail ->
                    if (lastTargetSignature != expectedSig) return@onSuccess
                    if (_uiState.value.activeSessionId != sessionId) return@onSuccess
                    if (rollbackSessionId == sessionId ||
                        sessionStreams.containsKey(key) ||
                        syncJobs[key]?.isActive == true
                    ) {
                        return@onSuccess
                    }
                    applySessionDetail(sessionId, detail)
                    if (detail.running) {
                        interruptedSessionIds += sessionId
                        startSessionSync(sessionId, pollImmediately = true)
                    } else {
                        interruptedSessionIds -= sessionId
                    }
                }
        }
    }

    /**
     * 原 SSE 无法重连，或飞书/定时任务在其他端发起 run 时，按 cursor 拉取活动 run 的临时 event 流
     * （含 partial、non-partial 与 pendingQuestion）。临时流结束后再读取一次持久 Session，完成最终权威对账。
     */
    private fun startSessionSync(sessionId: String, pollImmediately: Boolean = false) {
        if (rollbackSessionId == sessionId) return
        val key = sessionKey(sessionId)
        if (sessionStreams.containsKey(key) || syncJobs[key]?.isActive == true) return
        val expectedSig = lastTargetSignature
        updateConversation(key) { it.copy(running = true, backgroundSyncing = true) }
        lateinit var job: Job
        job = viewModelScope.launch(start = CoroutineStart.LAZY) {
            try {
                val shouldContinue = {
                    hasTargetConfigured() && lastTargetSignature == expectedSig && !sessionStreams.containsKey(key)
                }
                val onFailure: (Throwable) -> Unit = { _ ->
                    updateConversation(key) {
                        it.copy(
                            running = true,
                            backgroundSyncing = true,
                            streamError = null,
                        )
                    }
                }
                runSessionRecoveryLoop(
                    pollImmediately = pollImmediately,
                    intervalMs = SESSION_SYNC_INTERVAL_MS,
                    shouldContinue = shouldContinue,
                    fetchEvents = { cursor -> agentRepository.getRunEvents(sessionId, cursor) },
                    fetchSession = { agentRepository.getSession(sessionId) },
                    onFailure = onFailure,
                    onBatch = { batch, replayFromStart ->
                        updateConversation(key) { view ->
                            val base = if (replayFromStart) view.events.filterNot { it.partial } else view.events
                            val merged = batch.events.fold(base) { events, event ->
                                mergeIncomingEvent(events, event)
                            }
                            view.copy(
                                events = merged,
                                running = batch.running,
                                backgroundSyncing = batch.running,
                                pendingQuestion = batch.pendingQuestion,
                                streamError = null,
                            )
                        }
                    },
                    onSessionDetail = { finalDetail ->
                        applySessionDetail(sessionId, finalDetail, clearErrorOnSuccess = true)
                        if (!finalDetail.running) {
                            interruptedSessionIds -= sessionId
                            loadSessions(quiet = true)
                        }
                    },
                )
            } finally {
                if (syncJobs[key] === job) {
                    syncJobs.remove(key)
                    if (lastTargetSignature == expectedSig && !conversationStore.get(key).running) {
                        drainQueuedMessage(key)
                    }
                }
            }
        }
        syncJobs[key] = job
        job.start()
    }

    private fun streamErrorMessage(error: Throwable): String {
        if (error is ApiException) return error.message ?: "发送消息失败，请重试。"
        return "网络连接中断，正在尝试恢复…"
    }

    private fun cancelBoundStream(stream: SessionStream) {
        val sessionId = stream.sessionId ?: return
        sessionStreams.remove(stream.key, stream)
        stream.coalescer?.discard()
        stream.job?.cancel()
        cancelServerRun(sessionId, stream.key)
    }

    private fun cancelServerRun(sessionId: String, key: String) {
        viewModelScope.launch {
            runCatching { agentRepository.cancelRun(sessionId) }
            delay(150)
            runCatching { agentRepository.getSession(sessionId) }
                .onSuccess { detail ->
                    updateConversation(key) { view ->
                        view.copy(
                            events = normalizePersistedEvents(detail.events),
                            imageDimensions = detail.imageDimensions,
                            running = false,
                            backgroundSyncing = false,
                            pendingQuestion = null,
                            streamError = "已停止本次回答。",
                        )
                    }
                    drainQueuedMessage(key)
                }
        }
    }

    private fun stopSessionSync(key: String) {
        syncJobs.remove(key)?.cancel()
    }

    private fun hasTargetConfigured(): Boolean {
        val target = targetStore.currentTarget()
        if (!target.isConfigured) return false
        if (target.usesMobileSessionAuth) {
            val auth = authManager.state.value
            return !auth.loading && isLoggedIn(auth)
        }
        return true
    }

    private fun newLocalId(): String = "local-${++localEventSeq}"

    private fun newDraftKey(): String = "$DRAFT_KEY_PREFIX${++localDraftSeq}"

    override fun onCleared() {
        sessionStreams.values.toSet().forEach {
            it.suppressRecovery = true
            it.coalescer?.discard()
            it.job?.cancel()
        }
        sessionStreams.clear()
        syncJobs.values.toSet().forEach { it.cancel() }
        syncJobs.clear()
        detailJob?.cancel()
        sessionSearchJob?.cancel()
        sessionListJob?.cancel()
        sessionRetryJob?.cancel()
        modelSettingsJob?.cancel()
        projectsJob?.cancel()
        probeAllTargetsJob?.cancel()
        globalEventsJob?.cancel()
        targetConnectJob?.cancel()
        healthRecoveryJob?.cancel()
        onlineHeartbeatJob?.cancel()
        networkRecheckJob?.cancel()
        if (keepAliveHolders > 0) {
            keepAliveHolders = 0
            keepAlive.release()
        }
    }

    companion object {
        private const val SESSION_SEARCH_DEBOUNCE_MS = 300L
        private const val SESSION_SYNC_INTERVAL_MS = 1_500L
        private const val NETWORK_CHANGE_DEBOUNCE_MS = 600L
    }
}

internal fun isUserEvent(event: AgentEvent): Boolean = event.isUser

internal fun eventText(event: AgentEvent): String = event.text

internal suspend fun runEventSyncLoop(
    pollImmediately: Boolean,
    intervalMs: Long,
    shouldContinue: () -> Boolean,
    fetch: suspend () -> RunEventsResponse,
    onFailure: (Throwable) -> Unit,
    onBatch: (RunEventsResponse) -> Unit,
) {
    var waitBeforeAttempt = !pollImmediately
    while (shouldContinue()) {
        if (waitBeforeAttempt) delay(intervalMs)
        waitBeforeAttempt = true
        if (!shouldContinue()) break

        val batch = try {
            fetch()
        } catch (error: CancellationException) {
            throw error
        } catch (error: Throwable) {
            onFailure(error)
            continue
        }
        onBatch(batch)
        if (!batch.running) break
    }
}

internal suspend fun runSessionRecoveryLoop(
    pollImmediately: Boolean,
    intervalMs: Long,
    shouldContinue: () -> Boolean,
    fetchEvents: suspend (cursor: Long) -> RunEventsResponse,
    fetchSession: suspend () -> SessionDetailResponse,
    onFailure: (Throwable) -> Unit,
    onBatch: (RunEventsResponse, replayFromStart: Boolean) -> Unit,
    onSessionDetail: (SessionDetailResponse) -> Unit,
) {
    var cursor = 0L
    var immediate = pollImmediately
    while (shouldContinue()) {
        runEventSyncLoop(
            pollImmediately = immediate,
            intervalMs = intervalMs,
            shouldContinue = shouldContinue,
            fetch = { fetchEvents(cursor) },
            onFailure = onFailure,
            onBatch = { batch ->
                onBatch(batch, cursor == 0L)
                cursor = batch.nextCursor
            },
        )
        if (!shouldContinue()) break

        val detail = try {
            fetchSession()
        } catch (error: CancellationException) {
            throw error
        } catch (error: Throwable) {
            onFailure(error)
            delay(intervalMs)
            immediate = true
            continue
        }
        onSessionDetail(detail)
        if (!detail.running) break

        cursor = 0
        immediate = true
    }
}

internal enum class ExternalRunFollowAction {
    IGNORE,
    DEFER_UNTIL_LOADED,
    START_SYNC,
}

internal fun decideExternalRunFollow(
    sessionId: String,
    activeSessionId: String?,
    conversationLoading: Boolean,
    rollbackSessionId: String?,
    hasLocalStream: Boolean,
    hasActiveSync: Boolean,
): ExternalRunFollowAction {
    if (sessionId.isBlank() || activeSessionId != sessionId) return ExternalRunFollowAction.IGNORE
    if (rollbackSessionId == sessionId || hasLocalStream || hasActiveSync) return ExternalRunFollowAction.IGNORE
    if (conversationLoading) return ExternalRunFollowAction.DEFER_UNTIL_LOADED
    return ExternalRunFollowAction.START_SYNC
}

private fun sameResponse(current: AgentEvent, incoming: AgentEvent): Boolean {
    val responseId = current.responseId ?: return false
    if (responseId != incoming.responseId) return false
    if (!current.author.equals(incoming.author, ignoreCase = true)) return false
    if (
        current.invocationId != null &&
        incoming.invocationId != null &&
        current.invocationId != incoming.invocationId
    ) {
        return false
    }
    return true
}

private fun matchesHostedToolStatus(part: AgentPart, status: AgentPart): Boolean {
    if (!part.isHostedToolStatus) return false
    if (!part.callId.isNullOrEmpty() || !status.callId.isNullOrEmpty()) {
        return part.callId == status.callId
    }
    return part.name == status.name
}

private fun mergeParts(current: List<AgentPart>, incoming: List<AgentPart>): List<AgentPart> {
    val parts = current.toMutableList()

    fun trailingActivityIndex(predicate: (AgentPart) -> Boolean): Int {
        var matchingIndex = -1
        for (index in parts.lastIndex downTo 0) {
            val candidate = parts[index]
            val isActivity = candidate.isThinking || candidate.isHostedToolStatus
            if (!isActivity) break
            if (predicate(candidate)) matchingIndex = index
        }
        return matchingIndex
    }

    for (part in incoming) {
        if (part.isThinking) {
            val hasHostedToolStatus = parts.any { it.isHostedToolStatus }
            val thinkingIndex = if (hasHostedToolStatus) {
                parts.indexOfLast { it.isThinking }
            } else {
                trailingActivityIndex { it.isThinking }
            }
            if (thinkingIndex >= 0) {
                val thinking = parts[thinkingIndex]
                parts[thinkingIndex] = thinking.copy(
                    text = (thinking.text ?: "") + (part.text ?: ""),
                )
            } else {
                parts += part
            }
            continue
        }
        if (part.isText) {
            val last = parts.lastOrNull()
            if (last != null && last.type == part.type) {
                parts[parts.lastIndex] = last.copy(text = (last.text ?: "") + (part.text ?: ""))
            } else {
                parts += part
            }
            continue
        }
        if (part.isHostedToolStatus) {
            val hostedToolIndex = parts.indexOfLast {
                matchesHostedToolStatus(it, part)
            }
            if (hostedToolIndex >= 0) {
                parts[hostedToolIndex] = part
            } else {
                val thinkingIndex = parts.indexOfLast { it.isThinking }
                if (thinkingIndex >= 0) {
                    var insertIndex = thinkingIndex + 1
                    while (insertIndex < parts.size && parts[insertIndex].isHostedToolStatus) {
                        insertIndex += 1
                    }
                    parts.add(insertIndex, part)
                } else {
                    parts += part
                }
            }
            continue
        }
        val matchIndex = parts.indexOfFirst {
            it.type == part.type && part.callId != null && it.callId == part.callId
        }
        if (matchIndex >= 0) {
            parts[matchIndex] = part
        } else {
            parts += part
        }
    }
    return aggregateTurnParts(parts)
}

private fun aggregateTurnParts(parts: List<AgentPart>): List<AgentPart> {
    val thinkingText = StringBuilder()
    val bodyText = StringBuilder()
    val hostedStatuses = mutableListOf<AgentPart>()
    val toolCalls = mutableListOf<AgentPart>()
    val otherParts = mutableListOf<AgentPart>()
    for (part in parts) {
        when {
            part.isThinking -> thinkingText.append(part.text.orEmpty())
            part.isHostedToolStatus -> {
                val index = hostedStatuses.indexOfFirst { matchesHostedToolStatus(it, part) }
                if (index >= 0) hostedStatuses[index] = part else hostedStatuses += part
            }
            part.isToolCall -> toolCalls += part
            part.isText -> bodyText.append(part.text.orEmpty())
            else -> otherParts += part
        }
    }
    return buildList {
        if (thinkingText.isNotEmpty()) add(AgentPart(type = "thinking", text = thinkingText.toString()))
        addAll(hostedStatuses)
        addAll(toolCalls)
        if (bodyText.isNotEmpty()) add(AgentPart(type = "text", text = bodyText.toString()))
        addAll(otherParts)
    }
}

internal fun normalizePersistedEvents(events: List<AgentEvent>): List<AgentEvent> =
    events.map(::normalizeCompletedEvent)

private fun normalizeCompletedEvent(event: AgentEvent): AgentEvent {
    if (event.partial || event.isUser) return event
    return event.copy(parts = aggregateTurnParts(event.parts))
}

private fun completeResponseEvent(current: AgentEvent, incoming: AgentEvent): AgentEvent {
    val parts = incoming.parts.toMutableList()
    current.parts.filter { it.isHostedToolStatus }.forEach { status ->
        if (parts.none { matchesHostedToolStatus(it, status) }) {
            parts += status.copy(status = "completed")
        }
    }
    return normalizeCompletedEvent(incoming.copy(id = current.id, parts = parts))
}

internal fun mergeIncomingEvent(
    currentEvents: List<AgentEvent>,
    incoming: AgentEvent,
): List<AgentEvent> {
    if (incoming.reset) {
        return currentEvents.filterNot { it.partial && sameResponse(it, incoming) }
    }
    val duplicateIndex = currentEvents.indexOfFirst {
        it.id != null && it.id == incoming.id &&
            !(it.partial && incoming.partial && sameResponse(it, incoming))
    }
    if (duplicateIndex >= 0) {
        val current = currentEvents[duplicateIndex]
        if (current.partial && !incoming.partial) {
            return currentEvents.toMutableList().also {
                it[duplicateIndex] = completeResponseEvent(current, incoming)
            }
        }
        if (!current.partial && !incoming.partial && !incoming.responseId.isNullOrEmpty()) {
            val completed = incoming.parts.firstOrNull { it.isCompaction && it.status == "completed" }
            val storedIndex = current.parts.indexOfFirst { it.isCompaction && it.status == "completed" }
            if (completed != null && storedIndex >= 0) {
                // Keep the history position; replay links the durable ID to the live attempt.
                val parts = current.parts.toMutableList()
                val stored = parts[storedIndex]
                val liveDetails = completed.result as? JsonObject
                parts[storedIndex] = stored.copy(
                    text = stored.text?.takeIf { it.isNotEmpty() } ?: completed.text,
                    result = if (liveDetails == null) stored.result else {
                        JsonObject((stored.result as? JsonObject).orEmpty() + liveDetails)
                    },
                )
                return currentEvents.mapIndexedNotNull { index, event ->
                    when {
                        index == duplicateIndex -> current.copy(
                            responseId = incoming.responseId,
                            invocationId = incoming.invocationId ?: current.invocationId,
                            parts = parts,
                        )
                        event.partial && sameResponse(event, incoming) -> null
                        else -> event
                    }
                }
            }
        }
        return currentEvents
    }

    val responseIndex = currentEvents.indexOfFirst { sameResponse(it, incoming) }
    if (responseIndex >= 0) {
        val current = currentEvents[responseIndex]
        if (!current.partial && incoming.partial) return currentEvents
        val merged = if (incoming.partial) {
            current.copy(
                parts = mergeParts(current.parts, incoming.parts),
                partial = true,
                timestamp = incoming.timestamp ?: current.timestamp,
                usage = incoming.usage ?: current.usage,
                error = incoming.error ?: current.error,
                local = false,
            )
        } else {
            completeResponseEvent(current, incoming)
        }
        return currentEvents.toMutableList().also { it[responseIndex] = merged }
    }

    if (isUserEvent(incoming)) {
        val incomingText = eventText(incoming).trim()
        val incomingImages = incoming.parts.filter { it.isImage }.map { "${it.name}|${it.mimeType}" }
        val incomingFiles = incoming.parts.filter { it.isFile }.map { "${it.name}|${it.mimeType}" }
        val optimisticIndex = currentEvents.indexOfLast {
            it.local && isUserEvent(it) && eventText(it).trim() == incomingText &&
                it.parts.filter { part -> part.isImage }.map { part -> "${part.name}|${part.mimeType}" } == incomingImages &&
                it.parts.filter { part -> part.isFile }.map { part -> "${part.name}|${part.mimeType}" } == incomingFiles
        }
        if (optimisticIndex >= 0) {
            return currentEvents.toMutableList().also { it[optimisticIndex] = incoming }
        }
    }

    return currentEvents + normalizeCompletedEvent(incoming)
}

internal fun formatSessionTime(value: String?, now: Long = System.currentTimeMillis()): String {
    if (value.isNullOrBlank()) return ""
    val time = runCatching {
        val parser = SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss", Locale.US)
        parser.timeZone = TimeZone.getTimeZone("UTC")
        val text = value.substringBefore('.').ifBlank { value }
        parser.parse(text)?.time
    }.getOrNull() ?: return ""
    val elapsed = now - time
    if (elapsed in 0 until 60_000) return "刚刚"
    if (elapsed in 0 until 60 * 60_000) return "${(elapsed / 60_000).coerceAtLeast(1)} 分钟前"
    val sameDay = run {
        val fmt = SimpleDateFormat("yyyyMMdd", Locale.US)
        fmt.format(Date(time)) == fmt.format(Date(now))
    }
    return if (sameDay) {
        SimpleDateFormat("HH:mm", Locale.US).format(Date(time))
    } else {
        SimpleDateFormat("M月d日", Locale.US).format(Date(time))
    }
}
