package com.anonymous.stocknative.nativeapp.feature.agent

import com.anonymous.stocknative.nativeapp.core.agent.AgentCacheAnomaly
import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import com.anonymous.stocknative.nativeapp.core.agent.AgentPart
import com.anonymous.stocknative.nativeapp.core.agent.AgentUsage
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentTimelineTest {
    @Test
    fun planReviewOnlyShowsActionOnLatestUnansweredRevision() {
        val ticket = "/approve 12345678-1234-1234-1234-123456789012"
        val events = (1..2).map { revision ->
            AgentEvent(invocationId = "turn", parts = listOf(
                AgentPart(type = "tool_call", name = "write_artifact", callId = "$revision", args = buildJsonObject {
                    put("type", JsonPrimitive("implementation_plan"))
                    put("content", JsonPrimitive("plan $revision"))
                }),
                AgentPart(type = "tool_result", name = "write_artifact", callId = "$revision", result = buildJsonObject {
                    put("work_id", JsonPrimitive("work"))
                    put("file_path", JsonPrimitive("/测试 files/v$revision.md"))
                    put("revision", JsonPrimitive(revision))
                    put("approval", JsonPrimitive(ticket))
                }),
            ))
        }
        val cards = workCards(events, buildToolExecutionIndex(events))
        assertEquals(listOf("/测试 files/v2.md", "/测试 files/v1.md"), cards.map { it.path })
        assertEquals(listOf("plan 2", "plan 1"), cards.map { it.markdown })
        assertEquals(listOf(ticket, null), cards.map { it.approval })
        assertEquals(listOf(WorkStatus.Pending, WorkStatus.Historical), cards.map { it.status })

        val todos = AgentEvent(invocationId = "turn", parts = listOf(
            AgentPart(type = "tool_call", name = "update_todos", callId = "todos", args = buildJsonObject {
                put("todos", buildJsonArray {
                    add(buildJsonObject {
                        put("content", JsonPrimitive("验证"))
                        put("status", JsonPrimitive("pending"))
                    })
                })
            }),
            AgentPart(type = "tool_result", name = "update_todos", callId = "todos", result = buildJsonObject {
                put("work_id", JsonPrimitive("work"))
                put("revision", JsonPrimitive(1))
            }),
        ))
        fun replayCommand(text: String): List<WorkCard> {
            val updated = events + todos + AgentEvent(author = "user", parts = listOf(AgentPart(type = "text", text = text)))
            return workCards(updated, buildToolExecutionIndex(updated))
        }
        fun afterCommand(text: String): WorkCard = replayCommand(text).first { it.kind == "implementation_plan" }
        for (command in listOf("/keep", ticket.replace("/approve", "/keep"))) {
            val kept = replayCommand(command)
            assertFalse(kept.any { it.kind == "todos" })
            assertEquals(WorkStatus.Kept, kept.first().status)
            assertEquals("plan 2", kept.first().markdown)
        }
        val staleKeep = replayCommand("/keep aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        assertEquals("todos", staleKeep.first().kind)
        assertEquals(WorkStatus.Pending, staleKeep[1].status)
        assertEquals(WorkStatus.Approved, afterCommand("$ticket 执行附注").status)
        assertEquals(WorkStatus.Kept, afterCommand(ticket.replace("/approve", "/keep")).status)
        assertNull(afterCommand("/keep").approval)
        assertEquals(WorkStatus.Historical, afterCommand("/plan 新需求").status)
        assertEquals(WorkStatus.Pending, afterCommand("/approve aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").status)
    }

    @Test
    fun artifactReadsShowTheRequestedDocumentType() {
        assertEquals("读取工作产物", activityToolLabel("read_artifact"))
        val planRead = ToolExecution(
            call = AgentPart(type = "tool_call", name = "read_artifact"),
            result = null,
            callLocation = null,
            resultLocation = null,
        )
        assertEquals("实施方案", toolCallPreview(planRead))
        val reportRead = planRead.copy(call = planRead.call?.copy(args = buildJsonObject {
            put("type", JsonPrimitive("walkthrough"))
        }))
        assertEquals("完工说明", toolCallPreview(reportRead))
    }

    @Test
    fun workCommandsHideTicketsAndPreserveNotes() {
        val ticket = "12345678-1234-1234-1234-123456789012"
        assertEquals("/approve $ticket", approvalCommand(ticket, "  "))
        val approval = parseWorkCommand(approvalCommand(ticket, "  附注\n第二行  "))
        assertEquals("附注\n第二行", approval?.body)
        assertEquals("✓ 已批准实施方案，开始执行", approval?.label)
        val keep = parseWorkCommand("/keep $ticket")
        assertEquals("", keep?.body)
        assertEquals("已仅保留实施方案，退出计划模式", keep?.label)
        assertEquals(WorkCommandKind.Keep, parseWorkCommand("/keep")?.kind)
        assertEquals("新需求", parseWorkCommand("/plan 新需求")?.body)
        assertEquals("进入 Plan 模式", parseWorkCommand("/plan")?.body)
        assertNull(parseWorkCommand("/approve invalid"))
        assertNull(parseWorkCommand("/keep $ticket extra"))
    }

    @Test
    fun countsInterruptedToolResultsAsStopped() {
        for (reason in listOf("CANCELLED", "User_Steer", "human_takeover")) {
            val execution = ToolExecution(
                call = null,
                result = AgentPart(
                    type = "tool_result",
                    name = "browser_agent",
                    result = buildJsonObject {
                        put("stop_reason", JsonPrimitive(reason))
                        put("error", JsonPrimitive("Stopped by the user"))
                    },
                ),
                callLocation = null,
                resultLocation = null,
            )
            assertTrue(toolExecutionIsInterrupted(execution))
            assertFalse(toolExecutionHasError(execution))
            val summary = summarizeActivity(listOf(ActivityStep.ToolCall(reason, execution)), running = true)
            assertEquals(1, summary.stopped)
            assertEquals(
                SubagentStatus.INTERRUPTED,
                buildSubagentExecutionView(execution, liveSteps = null, sessionRunning = true).status,
            )
        }
    }

    @Test
    fun collapsesConsecutiveThinkingAndToolCallsAcrossTurnsAndAggregatesUsage() {
        val events = listOf(
            AgentEvent(
                id = "u1",
                author = "user",
                parts = listOf(AgentPart(type = "text", text = "检查 GCP 流量和费用")),
            ),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "先查 SSH 配置"),
                    AgentPart(
                        type = "tool_call",
                        name = "shell",
                        callId = "c1",
                        args = buildJsonObject { put("command", JsonPrimitive("cat ~/.ssh/config")) },
                    ),
                    AgentPart(type = "text", text = "我先查一下本机配置。"),
                ),
                usage = AgentUsage(inputTokens = 15_000, outputTokens = 300, thinkingTokens = 200, cachedTokens = 1_000),
            ),
            AgentEvent(
                id = "r1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_result",
                        name = "shell",
                        callId = "c1",
                        result = buildJsonObject { put("exit_code", JsonPrimitive(0)) },
                    ),
                ),
            ),
            AgentEvent(
                id = "a2",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "连上 gcp 查 vnstat"),
                    AgentPart(
                        type = "tool_call",
                        name = "shell",
                        callId = "c2",
                        args = buildJsonObject { put("command", JsonPrimitive("ssh gcp vnstat -m")) },
                    ),
                ),
                usage = AgentUsage(inputTokens = 20_000, outputTokens = 120, thinkingTokens = 80, cachedTokens = 18_000),
            ),
            AgentEvent(
                id = "r2",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_result",
                        name = "shell",
                        callId = "c2",
                        result = buildJsonObject { put("exit_code", JsonPrimitive(0)) },
                    ),
                ),
            ),
            AgentEvent(
                id = "a3",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "再查账单"),
                    AgentPart(
                        type = "tool_call",
                        name = "Read",
                        callId = "c3",
                        args = buildJsonObject { put("path", JsonPrimitive("billing.json")) },
                    ),
                ),
                usage = AgentUsage(inputTokens = 25_000, outputTokens = 180, thinkingTokens = 100, cachedTokens = 24_000),
            ),
            AgentEvent(
                id = "r3",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_result",
                        name = "Read",
                        callId = "c3",
                        result = buildJsonObject { put("content", JsonPrimitive("{}")) },
                    ),
                ),
            ),
            AgentEvent(
                id = "a4",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "整理结论"),
                    AgentPart(type = "text", text = "本月流量 12 GiB，费用 \$1.20。"),
                ),
                usage = AgentUsage(inputTokens = 30_000, outputTokens = 400, thinkingTokens = 120, cachedTokens = 28_000),
            ),
        )

        val index = buildToolExecutionIndex(events)
        val timeline = buildAgentTimeline(events, index, running = false)

        // Expected: User -> Activity(a1) -> Assistant(a1) -> Activity(a2+a3+a4 thinking) -> Assistant(a4 with last-call usage)
        assertEquals(5, timeline.size)
        assertTrue(timeline[0] is AgentTimelineItem.UserMessage)

        val firstActivity = timeline[1] as AgentTimelineItem.ActivityGroup
        assertEquals("activity:a1", firstActivity.key)
        assertTrue(firstActivity.isFirstInAssistantTurn)
        assertEquals("执行命令 1 次 · 思考 1 段", summarizeActivity(firstActivity.steps, running = false).description)

        val firstProse = timeline[2] as AgentTimelineItem.AssistantMessage
        assertNull(firstProse.aggregatedUsage)
        assertEquals(false, firstProse.isFirstInAssistantTurn)

        val secondActivity = timeline[3] as AgentTimelineItem.ActivityGroup
        assertEquals("activity:a2", secondActivity.key)
        assertEquals(false, secondActivity.isFirstInAssistantTurn)
        val summary2 = summarizeActivity(secondActivity.steps, running = false)
        assertEquals("执行命令 1 次 · 读取文件 1 次 · 思考 3 段", summary2.description)
        assertEquals(0, summary2.stopped)

        val finalProse = timeline[4] as AgentTimelineItem.AssistantMessage
        assertNotNull(finalProse.aggregatedUsage)
        assertEquals(30_000, finalProse.aggregatedUsage?.reported?.inputTokens)
        assertEquals(400, finalProse.aggregatedUsage?.reported?.outputTokens)
        assertEquals(120, finalProse.aggregatedUsage?.reported?.thinkingTokens)
        assertEquals(28_000, finalProse.aggregatedUsage?.reported?.cachedTokens)
    }

    @Test
    fun pureThinkingWithoutToolsEmitsThinkingGroup() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "你好"))),
            AgentEvent(
                id = "a1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "简单打招呼"),
                    AgentPart(type = "text", text = "你好！有什么可以帮你的？"),
                ),
                usage = AgentUsage(inputTokens = 100, outputTokens = 20, thinkingTokens = 10, cachedTokens = 0),
            ),
        )
        val timeline = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        assertEquals(3, timeline.size)
        assertTrue(timeline[0] is AgentTimelineItem.UserMessage)
        val thinking = timeline[1] as AgentTimelineItem.ThinkingGroup
        assertEquals("thinking:a1", thinking.key)
        assertEquals(1, thinking.thoughts.size)
        val msg = timeline[2] as AgentTimelineItem.AssistantMessage
        assertEquals(100, msg.aggregatedUsage?.reported?.inputTokens)
    }

    @Test
    fun activeRunningTailActivityShowsLivePreviewAndHidesUsageUntilStopped() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "跑命令"))),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "准备执行"),
                    AgentPart(
                        type = "tool_call",
                        name = "shell",
                        callId = "c1",
                        args = buildJsonObject {
                            put(
                                "command",
                                JsonPrimitive("\$ErrorActionPreference='Stop'; ssh gcp 'vnstat -m'"),
                            )
                        },
                    ),
                ),
                usage = AgentUsage(inputTokens = 10_000, outputTokens = 50, thinkingTokens = 30, cachedTokens = 9_000),
            ),
        )
        val index = buildToolExecutionIndex(events)

        val runningTimeline = buildAgentTimeline(events, index, running = true)
        assertEquals(2, runningTimeline.size)
        val runningGroup = runningTimeline[1] as AgentTimelineItem.ActivityGroup
        assertNull(runningGroup.trailingUsage)
        val runningSummary = summarizeActivity(runningGroup.steps, running = true)
        assertEquals("正在执行命令 · ssh gcp 'vnstat -m'", runningSummary.activeTitle)

        val stoppedTimeline = buildAgentTimeline(events, index, running = false)
        val stoppedGroup = stoppedTimeline[1] as AgentTimelineItem.ActivityGroup
        assertEquals(10_000, stoppedGroup.trailingUsage?.reported?.inputTokens)
        val stoppedSummary = summarizeActivity(stoppedGroup.steps, running = false)
        assertNull(stoppedSummary.activeTitle)
        assertEquals(1, stoppedSummary.stopped)
    }

    @Test
    fun pendingToolWithProseInSameTailEventStaysRunningUntilSessionStops() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "测速截图"))),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "先检查截图结果"),
                    AgentPart(
                        type = "tool_call",
                        name = "inspect_image",
                        callId = "img1",
                        args = buildJsonObject {
                            put("path", JsonPrimitive("shot-14.png"))
                        },
                    ),
                    AgentPart(type = "text", text = "测速已经跑完。我先核对截图上的数字，再把结果页给你。"),
                ),
            ),
        )
        val index = buildToolExecutionIndex(events)
        val timeline = buildAgentTimeline(events, index, running = true)

        assertEquals(3, timeline.size)
        val activity = timeline[1] as AgentTimelineItem.ActivityGroup
        assertEquals(false, activity.isTailGroup)
        assertTrue(activity.isInTailAssistantTurn)

        val liveSummary = summarizeActivity(activity.steps, running = activity.isInTailAssistantTurn)
        assertEquals(0, liveSummary.stopped)
        assertEquals("正在查看图片 · shot-14.png", liveSummary.activeTitle)

        val stoppedSummary = summarizeActivity(activity.steps, running = false)
        assertEquals(1, stoppedSummary.stopped)
        assertNull(stoppedSummary.activeTitle)
    }

    @Test
    fun historicalUnfinishedToolBeforeNextUserTurnRemainsStoppedWhileNewTurnRuns() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "第一轮"))),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_call",
                        name = "inspect_image",
                        callId = "old1",
                        args = buildJsonObject { put("path", JsonPrimitive("old.png")) },
                    ),
                ),
            ),
            AgentEvent(id = "u2", author = "user", parts = listOf(AgentPart(type = "text", text = "第二轮"))),
            AgentEvent(
                id = "a2",
                invocationId = "inv2",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_call",
                        name = "shell",
                        callId = "new1",
                        args = buildJsonObject { put("command", JsonPrimitive("echo hi")) },
                    ),
                ),
            ),
        )
        val timeline = buildAgentTimeline(events, buildToolExecutionIndex(events), running = true)

        val oldActivity = timeline[1] as AgentTimelineItem.ActivityGroup
        assertEquals(false, oldActivity.isTailGroup)
        assertEquals(false, oldActivity.isInTailAssistantTurn)
        assertEquals(1, summarizeActivity(oldActivity.steps, running = oldActivity.isInTailAssistantTurn).stopped)

        val newActivity = timeline[3] as AgentTimelineItem.ActivityGroup
        assertTrue(newActivity.isTailGroup)
        assertTrue(newActivity.isInTailAssistantTurn)
        assertEquals(0, summarizeActivity(newActivity.steps, running = newActivity.isInTailAssistantTurn).stopped)
    }

    @Test
    fun replyUsageUsesOnlyLastCallReadings() {
        val events = listOf(
            AgentEvent(
                id = "step1",
                author = "assistant",
                parts = listOf(AgentPart(type = "thinking", text = "step 1")),
                usage = AgentUsage(inputTokens = 100_000, outputTokens = 500, totalTokens = 100_500, estimatedInputTokens = 6_000, providerWindowTokens = 8_000),
            ),
            AgentEvent(
                id = "step2",
                author = "assistant",
                parts = listOf(AgentPart(type = "text", text = "done")),
                usage = AgentUsage(inputTokens = 80_000, outputTokens = 1_200, thinkingTokens = 300, cachedTokens = 40_000, totalTokens = 81_200, estimatedInputTokens = 7_000, providerWindowTokens = 9_000),
            ),
        )
        val timeline = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        val usage = (timeline.last() as AgentTimelineItem.AssistantMessage).aggregatedUsage
        assertEquals(80_000, usage?.reported?.inputTokens)
        assertEquals(7_000, usage?.reported?.estimatedInputTokens)
        assertEquals(9_000, usage?.reported?.providerWindowTokens)
        assertEquals(
            "↑ 80k · ↓ 1.2k · 思考 300 · 缓存 40k (50%)",
            formatUsageTokens(usage),
        )
    }

    @Test
    fun cacheHitRateReflectsOnlyLastCallAndLabelsEstimatedWhenHosted() {
        val hosted = AgentEvent(
            id = "search",
            author = "assistant",
            parts = listOf(AgentPart(type = "hosted_tool_status", name = "web_search", status = "completed")),
            usage = AgentUsage(inputTokens = 50_000, cachedTokens = 8_000, estimatedInputTokens = 5_000),
        )
        val plain = AgentEvent(
            id = "answer",
            author = "assistant",
            parts = listOf(AgentPart(type = "text", text = "Done")),
            usage = AgentUsage(inputTokens = 15_000, cachedTokens = 4_000, estimatedInputTokens = 10_000),
        )
        val plainLast = listOf(hosted, plain)
        val plainTimeline = buildAgentTimeline(plainLast, buildToolExecutionIndex(plainLast), running = false)
        val plainUsage = (plainTimeline.last() as AgentTimelineItem.AssistantMessage).aggregatedUsage
        assertEquals(15_000, plainUsage?.reported?.inputTokens)
        assertEquals(4_000, plainUsage?.reported?.cachedTokens)
        assertEquals(10_000, plainUsage?.reported?.estimatedInputTokens)
        assertEquals("↑ 15k · ↓ 0 · 缓存 4k (27%)", formatUsageTokens(plainUsage))

        val hostedLast = listOf(plain, hosted)
        val hostedTimeline = buildAgentTimeline(hostedLast, buildToolExecutionIndex(hostedLast), running = false)
        val hostedUsage = (hostedTimeline.last() as AgentTimelineItem.ActivityGroup).trailingUsage
        assertEquals(50_000, hostedUsage?.reported?.inputTokens)
        assertEquals(8_000, hostedUsage?.reported?.cachedTokens)
        assertEquals(5_000, hostedUsage?.reported?.estimatedInputTokens)
        assertEquals("↑ 50k · ↓ 0 · 缓存 8k (100% 预估)", formatUsageTokens(hostedUsage))
    }

    @Test
    fun cacheHitRateRequiresAHostedCallAndAnEstimateToLabelItEstimated() {
        val raw = AgentUsage(inputTokens = 50_000, cachedTokens = 8_000, estimatedInputTokens = 5_000)
        val plain = replyUsageFor(raw)
        val missingEstimate = replyUsageFor(raw.copy(estimatedInputTokens = 0), hasHostedTool = true)
        val cacheMiss = replyUsageFor(raw.copy(cachedTokens = 0), hasHostedTool = true)
        assertTrue(formatUsageTokens(plain)?.endsWith("缓存 8k (16%)") == true)
        assertTrue(formatUsageTokens(missingEstimate)?.endsWith("缓存 8k (16%)") == true)
        assertTrue(formatUsageTokens(cacheMiss)?.endsWith("缓存 0 (0% 预估)") == true)
    }

    @Test
    fun formatUsageTokensSupportsMillionsWithoutOverflow() {
        val formatted = formatUsageTokens(
            replyUsageFor(
                AgentUsage(
                    inputTokens = 25_000_000,
                    outputTokens = 12_500,
                    thinkingTokens = 3_000,
                    cachedTokens = 23_750_000,
                ),
            ),
        )
        assertEquals("↑ 25M · ↓ 12.5k · 思考 3k · 缓存 23.75M (95%)", formatted)
    }

    @Test
    fun buildFormattedUsageMetricsSeparatesCacheBadgeAndSummary() {
        val metrics = buildFormattedUsageMetrics(
            replyUsageFor(
                AgentUsage(
                    inputTokens = 37_600,
                    outputTokens = 283,
                    thinkingTokens = 60,
                    cachedTokens = 31_600,
                    totalTokens = 37_900,
                ),
            ),
        )
        assertNotNull(metrics)
        assertEquals("↑ 37.6k", metrics?.inputLabel)
        assertEquals("↓ 283", metrics?.outputLabel)
        assertEquals("思考 60", metrics?.thinkingLabel)
        assertEquals("缓存 31.6k", metrics?.cacheTokensLabel)
        assertEquals(84, metrics?.cacheHitPercent)
        assertEquals("84%", metrics?.cacheHitBadge)
        assertEquals("↑ 37.6k · ↓ 283 · 思考 60 · 缓存 31.6k (84%)", metrics?.summaryText)

        val estimated = buildFormattedUsageMetrics(
            replyUsageFor(
                AgentUsage(
                    inputTokens = 50_000,
                    cachedTokens = 8_000,
                    estimatedInputTokens = 5_000,
                ),
                hasHostedTool = true,
            ),
        )
        assertEquals(100, estimated?.cacheHitPercent)
        assertEquals("100% 预估", estimated?.cacheHitBadge)
        assertNull(estimated?.thinkingLabel)

        assertNull(buildFormattedUsageMetrics(replyUsageFor(AgentUsage(estimatedInputTokens = 5_000))))
        assertNull(buildFormattedUsageMetrics(replyUsageFor(AgentUsage(totalTokens = 500))))
    }

    @Test
    fun cacheAnomaliesAggregateAcrossMultiCallAssistantTurn() {
        val anomaly = AgentCacheAnomaly(
            code = "system_mutated",
            summary = "系统提示词发生变化（100B → 120B）",
        )
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "查一下"))),
            AgentEvent(
                id = "a1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "tool_call", callId = "c1", name = "Read"),
                    AgentPart(type = "tool_result", callId = "c1", name = "Read"),
                ),
                usage = AgentUsage(
                    inputTokens = 6_000,
                    outputTokens = 80,
                    cachedTokens = 0,
                    totalTokens = 6_080,
                    cacheAnomalies = listOf(anomaly),
                ),
            ),
            AgentEvent(
                id = "a2",
                author = "assistant",
                parts = listOf(AgentPart(type = "text", text = "完成")),
                usage = AgentUsage(
                    inputTokens = 6_500,
                    outputTokens = 100,
                    cachedTokens = 5_800,
                    totalTokens = 6_600,
                ),
            ),
        )
        val items = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        val reply = items.filterIsInstance<AgentTimelineItem.AssistantMessage>().single()
        assertEquals(listOf(anomaly), reply.aggregatedUsage?.cacheAnomalies)
        val metrics = buildFormattedUsageMetrics(reply.aggregatedUsage)
        assertEquals(listOf(anomaly), metrics?.cacheAnomalies)
        assertTrue(metrics?.summaryText?.contains("⚠ 缓存异常：系统提示词发生变化") == true)
    }

    @Test
    fun compactionEventsAppearInChronologicalOrderAndPreserveAssistantHeader() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "继续"))),
            AgentEvent(
                id = "c1",
                invocationId = "inv1",
                author = "system",
                parts = listOf(
                    AgentPart(
                        type = "compaction",
                        callId = "c1",
                        status = "completed",
                        text = "handoff summary",
                        result = buildJsonObject {
                            put("budgetBefore", JsonPrimitive(162_000))
                            put("budgetAfter", JsonPrimitive(24_000))
                        },
                    ),
                ),
            ),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(AgentPart(type = "text", text = "好的，继续执行。")),
                usage = AgentUsage(inputTokens = 24_000, outputTokens = 100),
            ),
        )
        val timeline = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        assertEquals(3, timeline.size)
        assertTrue(timeline[0] is AgentTimelineItem.UserMessage)
        val compaction = timeline[1] as AgentTimelineItem.Compaction
        assertEquals("completed", compaction.part.status)
        assertFalse(isIdleCompaction(compaction.part))
        assertEquals("162k → 24k", formatCompactionDetail(compaction.part))
        val idlePart = AgentPart(
            type = "compaction",
            callId = "c2",
            status = "completed",
            text = "idle handoff",
            result = buildJsonObject {
                put("trigger", JsonPrimitive("idle"))
                put("budgetBefore", JsonPrimitive(248_500))
                put("budgetAfter", JsonPrimitive(14_500))
            },
        )
        assertTrue(isIdleCompaction(idlePart))
        assertEquals("248.5k → 14.5k", formatCompactionDetail(idlePart))
        val msg = timeline[2] as AgentTimelineItem.AssistantMessage
        assertTrue(msg.isFirstInAssistantTurn)
        assertEquals(24_000, msg.aggregatedUsage?.reported?.inputTokens)
    }
}
