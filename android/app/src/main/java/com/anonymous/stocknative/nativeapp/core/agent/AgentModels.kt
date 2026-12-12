package com.anonymous.stocknative.nativeapp.core.agent

import com.anonymous.stocknative.nativeapp.R
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonElement

/**
 * AI 助手会话摘要，与 Tuka `/api/chat/sessions` 返回的 SessionListItem/SessionSummary 对齐。
 * 保留 `starred` 兼容字段并映射到 Tuka 的 `pinned` 置顶/收藏标记。
 */
@Serializable
data class ChatSession(
    val id: String,
    val title: String = "",
    val source: String? = null,
    val updatedAt: String? = null,
    val model: String? = null,
    val starred: Boolean = false,
    val pinned: Boolean = false,
    val archived: Boolean = false,
    val unread: Boolean = false,
    val projectId: String? = null,
) {
    val isPinned: Boolean get() = pinned || starred
}

const val SESSION_SOURCE_SCHEDULE = "schedule"
const val SESSION_SOURCE_FEISHU = "feishu"

fun ChatSession.isScheduled(): Boolean = source == SESSION_SOURCE_SCHEDULE

/** 会话来源角标文案；普通会话返回 null 不显示。 */
fun ChatSession.sourceLabel(): String? = when (source) {
    SESSION_SOURCE_SCHEDULE -> "定时"
    SESSION_SOURCE_FEISHU -> "飞书"
    else -> null
}

const val DEFAULT_PROJECT_NAME = "默认工作区"

@Serializable
data class AgentProject(
    val id: String,
    val name: String,
    val roots: List<String> = emptyList(),
    val updatedAt: String = "",
)

@Serializable
data class AgentProjectListResponse(
    val projects: List<AgentProject> = emptyList(),
)

fun projectDisplayName(
    projects: List<AgentProject>,
    projectId: String?,
    fallbackName: String? = null,
): String {
    val id = projectId?.trim().orEmpty()
    if (id.isEmpty()) return DEFAULT_PROJECT_NAME
    return projects.firstOrNull { it.id == id }?.name
        ?: fallbackName?.trim()?.takeIf { it.isNotEmpty() }
        ?: "未知项目"
}

fun AgentProject.rootHint(): String {
    val cleaned = roots.map { it.trim() }.filter { it.isNotEmpty() }
    if (cleaned.isEmpty()) return ""
    val first = cleaned.first().trimEnd('/', '\\')
    val base = first.substringAfterLast('/').substringAfterLast('\\').ifBlank { first }
    return if (cleaned.size > 1) "$base · ${cleaned.size} 个文件夹" else base
}

const val AGENT_MODEL_DEEPSEEK = "deepseek"
const val AGENT_MODEL_OPENAI = "openai"
const val AGENT_MODEL_GROK = "grok"
const val AGENT_MODEL_GEMINI = "gemini"

fun agentModelLabel(model: String): String = when (model.lowercase()) {
    AGENT_MODEL_OPENAI -> "OpenAI"
    AGENT_MODEL_GROK -> "Grok"
    AGENT_MODEL_DEEPSEEK -> "DeepSeek"
    AGENT_MODEL_GEMINI -> "Gemini"
    else -> model
}

/** 模型选择面板中的简介文案；未知模型不展示简介。 */
fun agentModelSubtitle(model: String): String = when (model.lowercase()) {
    AGENT_MODEL_OPENAI -> "通用对话，支持图片与文档"
    AGENT_MODEL_GROK -> "联网搜索与图像理解"
    AGENT_MODEL_DEEPSEEK -> "深度推理，支持图像理解"
    AGENT_MODEL_GEMINI -> "Google Gemini 多模态与推理"
    else -> ""
}

/** 模型品牌 Logo 资源。 */
fun agentModelIcon(model: String): Int = when (model.lowercase()) {
    AGENT_MODEL_OPENAI -> R.drawable.ic_model_openai
    AGENT_MODEL_GROK -> R.drawable.ic_model_grok
    AGENT_MODEL_GEMINI -> R.drawable.ic_model_gemini
    else -> R.drawable.ic_model_deepseek
}

@Serializable
data class AgentModelInfo(
    val name: String,
    val supportsImages: Boolean = true,
    val supportsFiles: Boolean = false,
)

@Serializable
data class AgentModelCatalogResponse(
    val defaultModel: String = AGENT_MODEL_DEEPSEEK,
    val models: List<AgentModelInfo> = emptyList(),
)

@Serializable
data class TukaCapabilitiesFeatures(
    val projects: Boolean = false,
    val workspaceFiles: Boolean = false,
    val git: Boolean = false,
    val browserAgent: Boolean = false,
    val computerAgent: Boolean = false,
    val askUser: Boolean = false,
    val steer: Boolean = false,
    val memories: Boolean = false,
    val schedules: Boolean = false,
    val feishu: Boolean = false,
    val mediaThumbnails: Boolean = false,
    val mediaTickets: Boolean = false,
)

@Serializable
data class TukaCapabilitiesResponse(
    val app: String = "tuka",
    val version: String = "",
    val mode: String = "headless",
    val features: TukaCapabilitiesFeatures = TukaCapabilitiesFeatures(),
)

/**
 * 模型设置视图，由 Tuka `GET /api/chat/models` 组装。
 */
@Serializable
data class AgentSettings(
    val defaultModel: String = AGENT_MODEL_DEEPSEEK,
    val models: List<String> = listOf(AGENT_MODEL_DEEPSEEK),
    val modelInfos: List<AgentModelInfo> = emptyList(),
) {
    fun supportsImages(model: String): Boolean =
        modelInfos.firstOrNull { it.name == model }?.supportsImages ?: agentModelSupportsImages(model)

    fun supportsFiles(model: String): Boolean =
        modelInfos.firstOrNull { it.name == model }?.supportsFiles ?: agentModelSupportsFiles(model)
}

/**
 * `/api/chat/feishu/bind` 响应：当前 Tuka 实例的飞书绑定状态。
 */
@Serializable
data class FeishuBindStatus(
    val bound: Boolean = false,
    val openId: String? = null,
    val boundAt: String? = null,
)

fun agentModelSupportsImages(model: String): Boolean =
    model in setOf(AGENT_MODEL_DEEPSEEK, AGENT_MODEL_OPENAI, AGENT_MODEL_GROK, AGENT_MODEL_GEMINI)

fun agentModelSupportsFiles(model: String): Boolean =
    model in setOf(AGENT_MODEL_OPENAI, AGENT_MODEL_GEMINI)

fun agentImageMimeType(name: String, declaredMimeType: String?): String? {
    val declared = declaredMimeType?.trim()?.lowercase().orEmpty()
    if (declared in setOf("image/jpeg", "image/png", "image/webp", "image/gif")) return declared
    return when (name.substringAfterLast('.', "").lowercase()) {
        "jpg", "jpeg" -> "image/jpeg"
        "png" -> "image/png"
        "webp" -> "image/webp"
        "gif" -> "image/gif"
        else -> null
    }
}

@Serializable
data class SessionListResponse(
    val sessions: List<ChatSession> = emptyList(),
    val nextCursor: String? = null,
    val hasMore: Boolean = false,
)

@Serializable
data class AgentQuestionOption(
    val label: String,
    val description: String = "",
)

@Serializable
data class AgentQuestionItem(
    val id: String = "",
    val header: String = "",
    val question: String,
    val options: List<AgentQuestionOption> = emptyList(),
    val multiSelect: Boolean = false,
    val placeholder: String = "",
)

@Serializable
data class AgentPendingQuestion(
    val requestId: String,
    val sessionId: String,
    val invocationId: String = "",
    val callId: String = "",
    val questions: List<AgentQuestionItem> = emptyList(),
    val createdAt: String = "",
)

@Serializable
data class AgentQuestionAnswer(
    val questionId: String,
    val question: String = "",
    val selected: List<String> = emptyList(),
    val customText: String = "",
)

@Serializable
data class PendingQuestionsResponse(
    val questions: List<AgentPendingQuestion> = emptyList(),
)

@Serializable
data class AgentGlobalEvent(
    val type: String = "",
    val timestamp: String = "",
    val payload: JsonElement? = null,
)

@Serializable
data class ImageDimension(val width: Int = 0, val height: Int = 0)

@Serializable
data class SessionDetailResponse(
    val session: ChatSession? = null,
    val events: List<AgentEvent> = emptyList(),
    val imageDimensions: Map<String, ImageDimension> = emptyMap(),
    /** 瞬时运行态，由 Tuka 活动 run 注册表提供。 */
    val running: Boolean = false,
    /** 当前会话阻塞等待用户确认的 ask_user 提问。 */
    val pendingQuestion: AgentPendingQuestion? = null,
)

/** 活动 run 的临时 event 流快照；cursor 只在该 run 生命周期内有效。 */
@Serializable
data class RunEventsResponse(
    val events: List<AgentEvent> = emptyList(),
    val nextCursor: Long = 0,
    val running: Boolean = false,
    val pendingQuestion: AgentPendingQuestion? = null,
)

/** Tuka EventView 的 part: text / thinking / tool_call / tool_result / hosted_tool_status / image / file。 */
@Serializable
data class AgentPart(
    val type: String,
    val text: String? = null,
    val name: String? = null,
    val callId: String? = null,
    val status: String? = null,
    val args: JsonElement? = null,
    val result: JsonElement? = null,
    val data: String? = null,
    val url: String? = null,
    val mimeType: String? = null,
) {
    val isText: Boolean get() = type == "text"
    val isThinking: Boolean get() = type == "thinking"
    val isToolCall: Boolean get() = type == "tool_call"
    val isToolResult: Boolean get() = type == "tool_result"
    val isHostedToolStatus: Boolean get() = type == "hosted_tool_status"
    val isCompaction: Boolean get() = type == "compaction"
    val isImage: Boolean get() = type == "image"
    val isFile: Boolean get() = type == "file"
}

enum class HostedToolKind {
    WebSearch,
    XSearch,
    ImageSearch,
    ImageUnderstanding,
    XVideoUnderstanding,
    FileSearch,
    CodeInterpreter,
    ImageGeneration,
    ComputerUse,
    Mcp,
    Shell,
    ApplyPatch,
    Other,
}

/** 将 provider 的 hosted tool 名称归一成稳定的前端展示类型。 */
fun agentHostedToolKind(name: String?): HostedToolKind {
    val normalized = name
        ?.trim()
        ?.lowercase()
        ?.removeSuffix("_call")
        ?.removeSuffix("_preview")
        .orEmpty()
    return when (normalized) {
        "web_search" -> HostedToolKind.WebSearch
        "x_search" -> HostedToolKind.XSearch
        "search_images", "image_search" -> HostedToolKind.ImageSearch
        "view_image", "image_understanding" -> HostedToolKind.ImageUnderstanding
        "view_x_video", "x_video_understanding" -> HostedToolKind.XVideoUnderstanding
        "file_search" -> HostedToolKind.FileSearch
        "code_interpreter" -> HostedToolKind.CodeInterpreter
        "image_generation" -> HostedToolKind.ImageGeneration
        "computer", "computer_use" -> HostedToolKind.ComputerUse
        "mcp" -> HostedToolKind.Mcp
        "shell", "local_shell" -> HostedToolKind.Shell
        "apply_patch" -> HostedToolKind.ApplyPatch
        else -> HostedToolKind.Other
    }
}

fun agentHostedToolStatusLabel(name: String?, status: String?): String {
    val kind = agentHostedToolKind(name)
    val action = when (kind) {
        HostedToolKind.WebSearch -> "网页搜索"
        HostedToolKind.XSearch -> "X 搜索"
        HostedToolKind.ImageSearch -> "图片搜索"
        HostedToolKind.ImageUnderstanding -> "图片理解"
        HostedToolKind.XVideoUnderstanding -> "X 视频理解"
        HostedToolKind.FileSearch -> "文件搜索"
        HostedToolKind.CodeInterpreter -> "代码执行"
        HostedToolKind.ImageGeneration -> "图片生成"
        HostedToolKind.ComputerUse -> "电脑操作"
        HostedToolKind.Mcp -> "MCP 工具"
        HostedToolKind.Shell -> "命令执行"
        HostedToolKind.ApplyPatch -> "文件修改"
        HostedToolKind.Other -> name?.trim()?.takeIf { it.isNotEmpty() }
            ?.let { "托管工具 $it" }
            ?: "托管工具"
    }
    return when (status?.trim()?.lowercase()) {
        "completed", "succeeded", "success" -> "${action}完成"
        "failed", "error", "incomplete", "expired" -> "${action}失败"
        "cancelled", "canceled" -> "${action}已取消"
        "pending", "queued" -> "正在准备$action"
        else -> when (kind) {
            HostedToolKind.WebSearch -> if (status == "searching") "正在搜索网页" else "正在准备联网搜索"
            HostedToolKind.XSearch -> "正在搜索 X"
            HostedToolKind.ImageSearch -> "正在搜索图片"
            HostedToolKind.ImageUnderstanding -> "正在理解图片"
            HostedToolKind.XVideoUnderstanding -> "正在理解 X 视频"
            HostedToolKind.FileSearch -> "正在搜索文件"
            HostedToolKind.CodeInterpreter -> "正在执行代码"
            HostedToolKind.ImageGeneration -> "正在生成图片"
            HostedToolKind.ComputerUse -> "正在操作电脑"
            HostedToolKind.Mcp -> "正在调用 MCP 工具"
            HostedToolKind.Shell -> "正在执行命令"
            HostedToolKind.ApplyPatch -> "正在修改文件"
            HostedToolKind.Other -> "正在使用$action"
        }
    }
}

fun agentHostedToolStatusSucceeded(status: String?): Boolean =
    status?.trim()?.lowercase() in setOf("completed", "succeeded", "success")

fun agentHostedToolStatusFailed(status: String?): Boolean =
    status?.trim()?.lowercase() in setOf(
        "failed",
        "error",
        "incomplete",
        "expired",
        "cancelled",
        "canceled",
    )

fun agentHostedToolStatusTerminal(status: String?): Boolean =
    agentHostedToolStatusSucceeded(status) || agentHostedToolStatusFailed(status)

data class AgentImageInput(
    val name: String,
    val mimeType: String,
    /** 发送给 Tuka `run_sse` 时传 `tuka-media://<sha256>` 或 `/api/chat/media/<sha256>`。 */
    val url: String,
)

data class AgentFileInput(
    val name: String,
    val mimeType: String,
    val url: String,
)

@Serializable
data class TukaMediaObject(
    val id: String = "",
    val uri: String = "",
    val url: String = "",
    val mimeType: String = "",
    val size: Long = 0,
    val width: Int = 0,
    val height: Int = 0,
    val name: String = "",
    val createdAt: String = "",
)

@Serializable
data class TukaUploadMediaResponse(
    val media: TukaMediaObject,
)

@Serializable
data class UploadedAgentMedia(
    val name: String,
    val mimeType: String,
    /** Tuka 展示路径（如 `/api/chat/media/<sha256>`）或内部 URI。 */
    val url: String,
    /** Tuka 内部稳定 URI（如 `tuka-media://<sha256>`），发给 `run_sse`。 */
    val uri: String = "",
    val size: Long = 0,
    val sha256: String = "",
    val deduplicated: Boolean = false,
    val expiresAt: String = "",
)

fun agentDocumentMimeType(name: String): String? = when (name.substringAfterLast('.', "").lowercase()) {
    "pdf" -> "application/pdf"
    "md", "markdown" -> "text/markdown"
    "csv" -> "text/csv"
    "tsv" -> "text/tsv"
    "json" -> "application/json"
    "xml" -> "text/xml"
    "html", "htm" -> "text/html"
    "yaml", "yml" -> "application/yaml"
    "txt", "text", "log", "conf", "ini", "toml",
    "c", "cc", "cpp", "cxx", "h", "hpp", "java", "kt", "kts",
    "go", "rs", "py", "rb", "php", "swift", "dart", "lua", "r",
    "js", "mjs", "jsx", "ts", "tsx", "css", "sql", "sh", "bash",
    "zsh", "ps1", "tex" -> "text/plain"
    else -> null
}

@Serializable
data class AgentCacheAnomaly(
    val code: String = "",
    val summary: String = "",
)

@Serializable
data class AgentUsage(
    val inputTokens: Int = 0,
    val outputTokens: Int = 0,
    val thinkingTokens: Int = 0,
    val cachedTokens: Int = 0,
    val totalTokens: Int = 0,
    val estimatedInputTokens: Int = 0,
    val providerWindowTokens: Int = 0,
    val cacheAnomalies: List<AgentCacheAnomaly> = emptyList(),
)

/**
 * 对话事件。流式期间 partial 事件按 responseId 合并;非 partial 事件是同一份
 * 回复的权威快照。reset 撤销失败 attempt 的 partial preview。local 标记仅用于
 * 发送中的本地乐观消息,不参与序列化。
 */
@Serializable
data class AgentEvent(
    val id: String? = null,
    val responseId: String? = null,
    val invocationId: String? = null,
    val author: String = "assistant",
    val partial: Boolean = false,
    val reset: Boolean = false,
    val timestamp: String? = null,
    val parts: List<AgentPart> = emptyList(),
    val usage: AgentUsage? = null,
    val error: JsonElement? = null,
    val local: Boolean = false,
) {
    val isUser: Boolean
        get() = author.equals("user", ignoreCase = true) || author.equals("human", ignoreCase = true)

    /** 拼接所有正式文本 part;思考与工具 part 不包含在内。 */
    val text: String
        get() = parts.filter { it.isText }.mapNotNull { it.text }.joinToString("")

    val stableId: String
        get() = id ?: responseId ?: "event-${hashCode()}"
}

@Serializable
data class AgentSkillMetadata(
    val id: Long? = null,
    val name: String,
    val description: String = "",
    val license: String? = null,
    val compatibility: String? = null,
    val resourceCount: Int = 0,
    val createdAt: String? = null,
    val updatedAt: String? = null,
)

@Serializable
data class AgentSkillListResponse(
    val skills: List<AgentSkillMetadata> = emptyList(),
)

@Serializable
data class AgentSkillResource(
    val path: String,
    val url: String = "",
    val size: Long = 0,
    val contentType: String = "",
    val sha256: String = "",
)

@Serializable
data class AgentSkillDetail(
    val id: Long? = null,
    val name: String,
    val description: String = "",
    val license: String? = null,
    val compatibility: String? = null,
    val resourceCount: Int = 0,
    val createdAt: String? = null,
    val updatedAt: String? = null,
    val metadata: Map<String, String>? = null,
    val allowedTools: List<String>? = null,
    val instructions: String = "",
    val resources: List<AgentSkillResource> = emptyList(),
)

@Serializable
data class AgentSkillDetailResponse(
    val skill: AgentSkillDetail? = null,
)

/** `/api/chat/schedules` 中的一条定时任务。 */
@Serializable
data class AgentSchedule(
    val id: Long,
    val name: String,
    val prompt: String = "",
    val scheduleKind: String,
    val timeOfDay: String,
    val weekday: Int? = null,
    val timezone: String = "Asia/Shanghai",
    val enabled: Boolean = true,
    val scheduleLabel: String = "",
    val lastRunAt: String? = null,
    val nextRunAt: String? = null,
    val lastStatus: String? = null,
    val lastError: String? = null,
    val lastSessionId: String? = null,
    val createdAt: String? = null,
    val updatedAt: String? = null,
)

@Serializable
data class AgentScheduleListResponse(
    val schedules: List<AgentSchedule> = emptyList(),
)

@Serializable
data class AgentScheduleResponse(
    val schedule: AgentSchedule? = null,
)

@Serializable
data class AgentScheduleDraft(
    val name: String,
    val prompt: String,
    val scheduleKind: String,
    val timeOfDay: String,
    val weekday: Int? = null,
    val enabled: Boolean,
)

/** `/api/chat/memories` 中的一条长期记忆。 */
@Serializable
data class AgentMemoryNote(
    val path: String,
    val name: String = "",
    val summary: String = "",
    val category: String = "",
    val scope: String = "global",
    val revision: String = "",
    val updatedAt: String? = null,
)

@Serializable
data class AgentMemoryListResponse(
    val notes: List<AgentMemoryNote> = emptyList(),
)

/** 记忆文件原文（含服务端 frontmatter）及其当前版本。 */
@Serializable
data class AgentMemoryFile(
    val path: String,
    val content: String = "",
    val revision: String = "",
)

fun agentScheduleStatusLabel(status: String?): String = when (status) {
    "success" -> "上次成功"
    "error" -> "上次失败"
    "running" -> "执行中"
    "skipped" -> "已跳过"
    else -> "未执行"
}

/** `/api/chat/run_sse` SSE 帧。 */
sealed interface AgentStreamPacket {
    /** 新会话或既有会话的标识帧,流式回复开始前到达。 */
    data class Session(
        val sessionId: String,
        val title: String,
        val isNew: Boolean,
        val model: String? = null,
    ) : AgentStreamPacket

    data class Event(val event: AgentEvent) : AgentStreamPacket

    /** 上游以 error 帧通报失败(模型错误、限流等),流随后结束。 */
    data class Failure(val message: String) : AgentStreamPacket

    data class Done(val sessionId: String?) : AgentStreamPacket
}
