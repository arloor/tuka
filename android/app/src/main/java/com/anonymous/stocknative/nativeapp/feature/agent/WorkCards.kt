package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.intOrNull

internal enum class WorkCommandKind { Plan, Approve, Keep }

internal data class WorkCommand(val kind: WorkCommandKind, val label: String, val body: String, val ticket: String? = null)

private val workCommandPattern = Regex("""^(/plan|/approve|/keep)(?:\s+([\s\S]+))?$""")
private val workTicketPattern = Regex(
    """^([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\s+([\s\S]+))?$""",
    RegexOption.IGNORE_CASE,
)

internal fun parseWorkCommand(text: String): WorkCommand? {
    val (command, rest) = workCommandPattern.matchEntire(text.trim())?.destructured ?: return null
    val ticket = workTicketPattern.matchEntire(rest)
    return when {
        command == "/plan" -> WorkCommand(WorkCommandKind.Plan, "Plan", rest.ifBlank { "进入 Plan 模式" })
        command == "/approve" && ticket != null ->
            WorkCommand(WorkCommandKind.Approve, "✓ 已批准实施方案，开始执行", ticket.groupValues[2], ticket.groupValues[1])
        command == "/keep" && (rest.isEmpty() || ticket?.groupValues?.get(2) == "") ->
            WorkCommand(WorkCommandKind.Keep, "已仅保留实施方案，退出计划模式", "", ticket?.groupValues?.get(1))
        else -> null
    }
}

internal fun approvalCommand(ticket: String, draft: String): String {
    val note = draft.trim()
    return if (note.isEmpty()) "/approve $ticket" else "/approve $ticket $note"
}

internal enum class WorkStatus(val label: String) {
    Pending("待审阅"), Approved("已批准"), Kept("已保留"), Historical("历史版本"), Current("当前版本"),
}

internal data class WorkCard(
    val key: String,
    val location: ToolPartLocation,
    val kind: String,
    val title: String,
    val heading: String,
    val revision: Int,
    val markdown: String,
    val status: WorkStatus,
    val ticket: String? = null,
    val artifactId: String = "",
    val path: String = "",
    val unavailable: Boolean = false,
    val source: String = "",
) {
    val approval: String? get() = ticket?.takeIf { status == WorkStatus.Pending }?.let { approvalCommand(it, "") }
    val defaultExpanded: Boolean get() = status == WorkStatus.Pending ||
        (kind == "walkthrough" && status == WorkStatus.Current)
}

private fun JsonObject.field(name: String) = (get(name) as? JsonPrimitive)?.content.orEmpty()

internal fun workCards(events: List<AgentEvent>, index: ToolExecutionIndex): List<WorkCard> {
    val seen = mutableSetOf<String>()
    val planTickets = mutableMapOf<Int, String>()
    for (execution in index.byCallLocation.values) {
        val call = execution.call ?: continue
        if (call.name != "write_artifact" || (call.args as? JsonObject)?.field("type") != "implementation_plan") continue
        val location = execution.resultLocation ?: continue
        val saved = execution.result?.result as? JsonObject ?: continue
        if (saved.field("work_id").isBlank() || (saved["revision"] as? JsonPrimitive)?.intOrNull == null) continue
        val approval = parseWorkCommand(saved.field("approval"))
        if (approval?.kind == WorkCommandKind.Approve && approval.body.isEmpty() && approval.ticket != null) {
            planTickets[location.eventIndex] = approval.ticket
        }
    }
    var reviewing = false
    var pendingTicket: String? = null
    var lastKeep = -1
    val commands = events.mapIndexedNotNull { eventIndex, event ->
        planTickets[eventIndex]?.let {
            reviewing = true
            pendingTicket = it
        }
        val command = (if (event.isUser) parseWorkCommand(event.text) else null) ?: return@mapIndexedNotNull null
        when (command.kind) {
            WorkCommandKind.Plan -> reviewing = true
            WorkCommandKind.Approve -> {
                if (command.ticket != pendingTicket) return@mapIndexedNotNull null
                reviewing = false
            }
            WorkCommandKind.Keep -> {
                if (!reviewing || (command.ticket != null && command.ticket != pendingTicket)) return@mapIndexedNotNull null
                reviewing = false
                lastKeep = eventIndex
            }
        }
        pendingTicket = null
        eventIndex to command
    }
    return index.byCallLocation.values.toList().asReversed().mapNotNull { execution ->
        val location = execution.callLocation ?: return@mapNotNull null
        val call = execution.call ?: return@mapNotNull null
        val args = call.args as? JsonObject ?: return@mapNotNull null
        val saved = execution.result?.result as? JsonObject ?: return@mapNotNull null
        val id = saved.field("work_id").ifBlank { return@mapNotNull null }
        val revision = (saved["revision"] as? JsonPrimitive)?.intOrNull ?: return@mapNotNull null
        if (call.name == "update_todos") {
            if ((execution.resultLocation ?: location).eventIndex < lastKeep) return@mapNotNull null
            val todos = (args["todos"] as? JsonArray)?.filterIsInstance<JsonObject>() ?: return@mapNotNull null
            if (!seen.add("$id:todos")) return@mapNotNull null
            val done = todos.count { it.field("status") == "completed" }
            val active = todos.firstOrNull { it.field("status") == "in_progress" }?.field("content").orEmpty()
            val heading = "任务清单 $done/${todos.size}" + if (active.isBlank()) "" else " · $active"
            val body = todos.joinToString("\n\n") {
                val mark = when (it.field("status")) {
                    "completed" -> "✓"
                    "in_progress" -> "◉"
                    "blocked" -> "阻塞"
                    "cancelled" -> "取消"
                    else -> "○"
                }
                "$mark  ${it.field("content")} ${it.field("reason")}"
            }
            return@mapNotNull WorkCard("$id:todos:$revision", location, "todos", heading, heading, revision, body, WorkStatus.Current)
        }
        if (call.name != "write_artifact") return@mapNotNull null
        val kind = args.field("type")
        val label = when (kind) {
            "walkthrough" -> "完工说明"
            "implementation_plan" -> "实施方案"
            else -> return@mapNotNull null
        }
        val title = args.field("title")
        val ticket = parseWorkCommand(saved.field("approval"))
            ?.takeIf { kind == "implementation_plan" && it.kind == WorkCommandKind.Approve && it.body.isEmpty() }
            ?.ticket
        val artifactId = saved.field("artifact_id")
        val latest = seen.add(artifactId.ifBlank { kind })
        val close = if (latest && ticket != null) commands.firstOrNull { (eventIndex, command) ->
            eventIndex > (execution.resultLocation ?: location).eventIndex &&
                (command.kind == WorkCommandKind.Plan || command.ticket == ticket ||
                    (command.kind == WorkCommandKind.Keep && command.ticket == null))
        }?.second else null
        val status = when {
            !latest -> WorkStatus.Historical
            artifactId.isNotBlank() && ticket != null && events.drop((execution.resultLocation ?: location).eventIndex + 1).any {
                it.isUser && parseWorkCommand(it.text)?.let { cmd -> cmd.kind == WorkCommandKind.Approve && cmd.ticket == ticket } == true
            } -> WorkStatus.Approved
            artifactId.isBlank() && close?.kind == WorkCommandKind.Plan -> WorkStatus.Historical
            close?.kind == WorkCommandKind.Approve -> WorkStatus.Approved
            close?.kind == WorkCommandKind.Keep -> WorkStatus.Kept
            ticket != null -> WorkStatus.Pending
            else -> WorkStatus.Current
        }
        WorkCard("$id:$kind:$revision", location, kind, title, "$label · $title", revision, args.field("content"), status, ticket, artifactId, saved.field("file_path"), saved.field("file_unavailable") == "true", saved.field("source"))
    }
}

@Composable
internal fun WorkBadge(label: String, emphasized: Boolean = false) {
    val colors = MaterialTheme.colorScheme
    Text(
        text = label,
        style = MaterialTheme.typography.labelSmall,
        color = if (emphasized) colors.onPrimaryContainer else colors.onSurfaceVariant,
        modifier = Modifier
            .background(if (emphasized) colors.primaryContainer else colors.surfaceVariant, RoundedCornerShape(8.dp))
            .padding(horizontal = 8.dp, vertical = 4.dp),
    )
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun WorkReviewButtons(
    enabled: Boolean,
    hasDraft: Boolean,
    approve: () -> Unit,
    secondaryLabel: String,
    secondaryAction: () -> Unit,
) {
    FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        Button(enabled = enabled, onClick = approve) { Text(if (hasDraft) "附注并批准" else "批准并执行") }
        TextButton(onClick = secondaryAction) { Text(secondaryLabel) }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun WorkDocument(
    card: WorkCard,
    onOpen: (() -> Unit)?,
    initiallyExpanded: Boolean = card.defaultExpanded,
    body: @Composable () -> Unit,
    actions: @Composable () -> Unit,
) {
    var expanded by rememberSaveable(card.key, initiallyExpanded) { mutableStateOf(initiallyExpanded) }
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(14.dp),
        color = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.55f),
    ) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(card.heading, style = MaterialTheme.typography.titleSmall)
            if (card.kind != "todos") {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    WorkBadge("v${card.revision}")
                    if (card.source.isNotBlank()) WorkBadge("导入自 ${card.source}")
                    WorkBadge(card.status.label, card.status == WorkStatus.Pending || card.status == WorkStatus.Approved)
                }
            }
            FlowRow {
                TextButton(onClick = { expanded = !expanded }) { Text(if (expanded) "折叠" else "展开") }
                if (card.unavailable) Text("文件不可用")
                if (card.path.isNotBlank()) {
                    val context = androidx.compose.ui.platform.LocalContext.current
                    TextButton(onClick = {
                        val clipboard = context.getSystemService(android.content.ClipboardManager::class.java)
                        clipboard?.setPrimaryClip(android.content.ClipData.newPlainText("Tuka", card.path))
                        android.widget.Toast.makeText(context, "已复制服务端路径，请在同一目标使用", android.widget.Toast.LENGTH_SHORT).show()
                    }) { Text("复制服务端路径") }
                }
                if (onOpen != null) TextButton(onClick = onOpen) { Text("弹窗细看") }
            }
            if (expanded) body()
            actions()
        }
    }
}
