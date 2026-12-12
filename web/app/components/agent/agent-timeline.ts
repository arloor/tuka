import type {
  AgentEvent,
  AgentPart,
  ToolExecution,
  ToolExecutionIndex,
} from "~/components/agent/agent-view";
import {
  asRecord,
  hostedToolKind,
  hostedToolStatusFailed,
  hostedToolStatusLabel,
  hostedToolStatusSucceeded,
  isUserEvent,
  toolPartLocationKey,
} from "~/components/agent/agent-view";

export interface CacheAnomaly {
  code: string;
  summary: string;
}

export interface ParsedUsage {
  totalTokens: number;
  inputTokens: number;
  outputTokens: number;
  thinkingTokens: number;
  cachedTokens: number;
  cacheHitInputTokens: number;
  cacheHitCachedTokens: number;
  cacheHitEstimated: boolean;
  estimatedInputTokens?: number;
  providerWindowTokens?: number;
  cacheAnomalies?: CacheAnomaly[];
}

function mergeCacheAnomalies(
  existing: CacheAnomaly[] | undefined,
  incoming: CacheAnomaly[] | undefined
): CacheAnomaly[] | undefined {
  if (!incoming?.length) return existing;
  const merged = existing ? [...existing] : [];
  for (const item of incoming) {
    if (!item.code && !item.summary) continue;
    if (
      !merged.some(
        (seen) => seen.code === item.code && seen.summary === item.summary
      )
    ) {
      merged.push(item);
    }
  }
  return merged.length > 0 ? merged : undefined;
}

export type ActivityStep =
  | {
      kind: "thinking";
      key: string;
      text?: string;
      streaming: boolean;
    }
  | {
      kind: "hosted_tool";
      key: string;
      part: AgentPart;
    }
  | {
      kind: "tool_call";
      key: string;
      execution: ToolExecution;
    };

export type AssistantSegment =
  | {
      kind: "activity";
      key: string;
      firstEventIndex: number;
      steps: ActivityStep[];
      isTailSegment: boolean;
    }
  | {
      kind: "thinking";
      key: string;
      firstEventIndex: number;
      thoughts: Extract<ActivityStep, { kind: "thinking" }>[];
      isTailSegment: boolean;
    }
  | {
      kind: "compaction";
      key: string;
      eventIndex: number;
      event: AgentEvent;
      part: AgentPart;
      isTailSegment: boolean;
    }
  | {
      kind: "body";
      key: string;
      eventIndex: number;
      event: AgentEvent;
    };

export type TimelineBlock =
  | {
      kind: "user";
      key: string;
      eventIndex: number;
      event: AgentEvent;
    }
  | {
      kind: "compaction";
      key: string;
      eventIndex: number;
      event: AgentEvent;
      part: AgentPart;
      isTailBlock: boolean;
    }
  | {
      kind: "assistant";
      key: string;
      segments: AssistantSegment[];
      aggregatedUsage: ParsedUsage | null;
      isTailBlock: boolean;
    };

export interface ActivitySummary {
  counts: Array<{ label: string; count: number }>;
  thinkingCount: number;
  toolCallCount: number;
  stopped: number;
  activeTitle: string | null;
  description: string;
}

export interface ActivitySegmentRunningState {
  canHavePendingWork: boolean;
  isTailActive: boolean;
}

/**
 * 区分活动段内的两种“运行态”语义：
 * - canHavePendingWork：只要会话仍在运行且该活动段属于当前最后一轮助手回复，
 *   其中的未返回工具就可能仍在执行（例如模型在同一事件里边输出正文边调用工具）。
 * - isTailActive：只有位于整个对话最末尾的活动段，才在所有步骤都已返回时
 *   继续显示“正在处理…”兜底状态，避免已完成的前置活动段一直转圈。
 */
export function resolveActivitySegmentRunningState(
  segment: Extract<AssistantSegment, { kind: "activity" }>,
  inTailAssistantBlock: boolean,
  sessionRunning: boolean
): ActivitySegmentRunningState {
  return {
    canHavePendingWork: sessionRunning && inTailAssistantBlock,
    isTailActive: sessionRunning && segment.isTailSegment,
  };
}

export function activityToolLabel(name?: string): string {
  switch (name?.trim()) {
    case "read_artifact":
      return "读取工作产物";
    case "update_todos":
      return "更新任务清单";
    case "Read":
      return "读取文件";
    case "Write":
      return "写入文件";
    case "Edit":
      return "编辑文件";
    case "Grep":
    case "Glob":
      return "搜索文件";
    case "shell":
    case "bash":
    case "bash_session":
      return "执行命令";
    case "inspect_image":
      return "查看图片";
    case "load_skill":
      return "加载技能";
    case "browser_agent":
      return "浏览器任务";
    case "computer_agent":
      return "桌面任务";
    case "ask_user":
      return "询问用户";
    case "web_search":
    case "x_search":
      return "搜索网页";
    case "web_fetch":
      return "读取网页";
    case "code_interpreter":
      return "执行代码";
    default:
      return name?.trim() || "工具调用";
  }
}

function hostedToolActionLabel(name?: string): string {
  const kind = hostedToolKind(name);
  switch (kind) {
    case "web_search":
      return "网页搜索";
    case "x_search":
      return "X 搜索";
    case "image_search":
      return "图片搜索";
    case "image_understanding":
      return "图片理解";
    case "x_video_understanding":
      return "X 视频理解";
    case "file_search":
      return "文件搜索";
    case "code_interpreter":
      return "代码执行";
    case "image_generation":
      return "图片生成";
    case "computer_use":
      return "电脑操作";
    case "mcp":
      return "MCP 工具";
    case "shell":
      return "命令执行";
    case "apply_patch":
      return "文件修改";
    default:
      return name?.trim() || "托管工具";
  }
}

export function toolExecutionIsInterrupted(execution: ToolExecution): boolean {
  const resObj = asRecord(execution.result?.result);
  if (!resObj) return false;
  if (
    typeof resObj.stop_reason === "string" &&
    ["cancelled", "user_steer", "human_takeover"].includes(resObj.stop_reason.toLowerCase())
  ) {
    return true;
  }
  if (
    typeof resObj.error_code === "string" &&
    resObj.error_code.trim().toLowerCase() === "cancelled"
  ) {
    return true;
  }
  if (
    typeof resObj.error === "string" &&
    resObj.error.trim().toLowerCase().startsWith("interrupted:")
  ) {
    return true;
  }
  return false;
}

export function toolExecutionHasError(execution: ToolExecution): boolean {
  if (toolExecutionIsInterrupted(execution)) return false;
  const resObj = asRecord(execution.result?.result);
  if (!resObj) return false;
  if (resObj.error !== undefined && resObj.error !== null) return true;
  if (typeof resObj.exit_code === "number" && resObj.exit_code !== 0) {
    return true;
  }
  if (resObj.timed_out === true) return true;
  return false;
}

const SHELL_BOILERPLATE_PREFIXES = [
  "$ErrorActionPreference='Stop';",
  "$ErrorActionPreference = 'Stop';",
  "$env:PYTHONUTF8=1;",
  "$env:PYTHONUTF8 = 1;",
  "[Console]::OutputEncoding=[Text.UTF8Encoding]::new();",
  "[Console]::OutputEncoding = [Text.UTF8Encoding]::new();",
  "[Console]::InputEncoding=[Text.UTF8Encoding]::new();",
  "$OutputEncoding=[Text.UTF8Encoding]::new();",
  "$OutputEncoding = [Text.UTF8Encoding]::new();",
  "chcp 65001 > $null;",
];

export function cleanShellPreview(raw: string): string {
  let s = raw.trim();
  while (true) {
    const before = s;
    for (const prefix of SHELL_BOILERPLATE_PREFIXES) {
      if (s.startsWith(prefix)) {
        s = s.slice(prefix.length).trimStart();
      }
    }
    if (
      s.startsWith("[Console]::OutputEncoding=") ||
      s.startsWith("$OutputEncoding=")
    ) {
      const semi = s.indexOf(";");
      if (semi >= 0) {
        s = s.slice(semi + 1).trimStart();
      }
    }
    if (s === before) break;
  }
  const firstLine =
    s
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) => line.length > 0 && line !== "@'" && line !== '@"') ??
    raw.trim();
  return firstLine || raw.split(/\r?\n/)[0]?.trim() || "";
}

export function toolCallPreview(
  execution: ToolExecution,
  maxChars = 72
): string {
  const argsObj = asRecord(execution.call?.args);
  if ((execution.call?.name || execution.result?.name) === "read_artifact") {
    return typeof argsObj?.type === "string" && argsObj.type.trim() === "walkthrough" ? "完工说明" : "实施方案";
  }
  if (!argsObj) return "";
  if (execution.call?.name === "update_todos" && Array.isArray(argsObj.todos)) {
    return `${argsObj.todos.filter((todo) => asRecord(todo)?.status === "completed").length}/${argsObj.todos.length}`;
  }
  const keys = [
    "command",
    "cmd",
    "path",
    "file_path",
    "pattern",
    "query",
    "url",
    "task",
    "name",
  ];
  let target = "";
  for (const key of keys) {
    const value = argsObj[key];
    if (typeof value === "string" && value.trim()) {
      target = value.trim();
      break;
    }
  }
  if (!target) return "";
  const cleaned = cleanShellPreview(target).split(/\r?\n/)[0]?.trim() || "";
  if (cleaned.length <= maxChars) return cleaned;
  return `${cleaned.slice(0, maxChars - 1)}…`;
}

export function summarizeActivity(
  steps: ActivityStep[],
  running: boolean
): ActivitySummary {
  const countsMap = new Map<string, number>();
  let thinkingCount = 0;
  let toolCallCount = 0;
  let stopped = 0;
  let activeTitle: string | null = null;

  for (const step of steps) {
    if (step.kind === "thinking") {
      thinkingCount += 1;
      if (running && step.streaming && activeTitle !== "等待你的回复") {
        activeTitle = "正在思考";
      }
      continue;
    }

    if (step.kind === "tool_call") {
      toolCallCount += 1;
      const toolName = step.execution.call?.name || step.execution.result?.name;
      const label = activityToolLabel(toolName);
      countsMap.set(label, (countsMap.get(label) || 0) + 1);
      const completed = step.execution.result !== null;
      if (
        toolExecutionIsInterrupted(step.execution) ||
        (!completed && !running)
      ) {
        stopped += 1;
      }
      if (!completed && running) {
        if (toolName === "ask_user") {
          activeTitle = "等待你的回复";
        } else if (activeTitle !== "等待你的回复") {
          const preview = toolCallPreview(step.execution, 56);
          activeTitle = preview ? `正在${label} · ${preview}` : `正在${label}`;
        }
      }
      continue;
    }

    // hosted_tool
    toolCallCount += 1;
    const label = hostedToolActionLabel(step.part.name);
    countsMap.set(label, (countsMap.get(label) || 0) + 1);
    const normalizedStatus = (step.part.status || "").trim().toLowerCase();
    const succeeded = hostedToolStatusSucceeded(normalizedStatus);
    const failed = hostedToolStatusFailed(normalizedStatus);
    const terminal = succeeded || failed;
    if (!terminal && running && activeTitle !== "等待你的回复") {
      activeTitle = hostedToolStatusLabel(step.part.name, step.part.status);
    }
    if (failed) {
      if (normalizedStatus === "cancelled" || normalizedStatus === "canceled") {
        stopped += 1;
      }
    } else if (!terminal && !running) {
      stopped += 1;
    }
  }

  const counts = Array.from(countsMap.entries()).map(([label, count]) => ({
    label,
    count,
  }));
  const parts = counts.map(({ label, count }) => `${label} ${count} 次`);
  if (thinkingCount > 0) {
    parts.push(`思考 ${thinkingCount} 段`);
  }

  return {
    counts,
    thinkingCount,
    toolCallCount,
    stopped,
    activeTitle,
    description: parts.join(" · "),
  };
}

export function parseUsage(event: AgentEvent): ParsedUsage | null {
  const record = asRecord(event.usage);
  if (!record) return null;
  const readNumber = (keys: readonly string[]): number | undefined => {
    for (const key of keys) {
      const value = record[key];
      if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
        return value;
      }
    }
    return undefined;
  };
  const input = readNumber(["inputTokens", "input_tokens"]);
  const output = readNumber(["outputTokens", "output_tokens"]);
  const total = readNumber(["totalTokens", "total_tokens"]);
  const estimated = readNumber(["estimatedInputTokens"]);
  const window = readNumber(["providerWindowTokens"]);
  const rawAnomalies = Array.isArray(record.cacheAnomalies)
    ? record.cacheAnomalies
    : [];
  const cacheAnomalies: CacheAnomaly[] = [];
  for (const item of rawAnomalies) {
    const entry = asRecord(item);
    if (!entry) continue;
    const code = typeof entry.code === "string" ? entry.code.trim() : "";
    const summary =
      typeof entry.summary === "string" ? entry.summary.trim() : "";
    if (!code && !summary) continue;
    cacheAnomalies.push({ code, summary });
  }
  if (
    input === undefined &&
    output === undefined &&
    total === undefined &&
    !estimated &&
    !window &&
    cacheAnomalies.length === 0
  ) {
    return null;
  }

  const thinking =
    readNumber([
      "thinkingTokens",
      "thinking_tokens",
      "reasoningTokens",
      "reasoning_tokens",
    ]) ?? 0;
  const cached =
    readNumber([
      "cachedTokens",
      "cached_tokens",
      "cacheReadTokens",
      "cache_read_tokens",
    ]) ?? 0;

  const cacheHitEstimate = event.parts.some((part) => part.type === "hosted_tool_status")
    ? estimated
    : undefined;
  const cacheHitInput = cacheHitEstimate || input || 0;
  const resolvedInput = input ?? 0;
  const resolvedOutput = output ?? 0;
  return {
    totalTokens: total && total > 0 ? total : resolvedInput + resolvedOutput,
    inputTokens: resolvedInput,
    outputTokens: resolvedOutput,
    thinkingTokens: thinking,
    cachedTokens: cached,
    cacheHitInputTokens: cacheHitInput,
    cacheHitCachedTokens: cacheHitEstimate ? Math.min(cached, cacheHitInput) : cached,
    cacheHitEstimated: Boolean(cacheHitEstimate),
    ...(estimated ? { estimatedInputTokens: estimated } : {}),
    ...(window ? { providerWindowTokens: window } : {}),
    ...(cacheAnomalies.length > 0 ? { cacheAnomalies } : {}),
  };
}

function eventHasBody(event: AgentEvent): boolean {
  if (event.error !== undefined && event.error !== null) return true;
  if (event.partial && event.parts.length === 0) return true;
  return event.parts.some(
    (part) =>
      (part.type === "text" && Boolean(part.text?.trim())) ||
      (part.type === "image" && Boolean(part.url)) ||
      (part.type === "file" && Boolean(part.url))
  );
}

/**
 * 将平铺的 AgentEvent 序列投影为紧凑的对话块：
 * - 用户消息单独成块
 * - 同一轮助手回复内，连续的思考/工具调用事件合并为单个可折叠的 ActivitySegment
 * - 不跨越正文、图片、文件或错误，避免丢失过程播报的时序
 * - 提取本轮最后一次 LLM 调用的 Token 用量，在助手块末尾统一展示一次
 */
export function buildAgentTimeline(
  events: AgentEvent[],
  toolExecutions: ToolExecutionIndex,
  running: boolean
): TimelineBlock[] {
  const blocks: TimelineBlock[] = [];

  let assistantKey: string | null = null;
  let assistantSegments: AssistantSegment[] = [];
  let assistantUsage: ParsedUsage | null = null;
  let assistantHasPartial = false;

  let pendingSteps: ActivityStep[] = [];
  let pendingFirstEventIndex: number | null = null;
  let pendingAnchorId: string | null = null;

  const flushPending = (isTailSegment: boolean) => {
    if (pendingSteps.length === 0) return;
    const firstIndex = pendingFirstEventIndex ?? 0;
    const anchor = pendingAnchorId ?? `idx-${firstIndex}`;
    const stepsSnapshot = pendingSteps;
    const hasTools = stepsSnapshot.some(
      (step) => step.kind === "tool_call" || step.kind === "hosted_tool"
    );
    if (hasTools) {
      assistantSegments.push({
        kind: "activity",
        key: `activity:${anchor}`,
        firstEventIndex: firstIndex,
        steps: stepsSnapshot,
        isTailSegment,
      });
    } else {
      const thoughts = stepsSnapshot.filter(
        (step): step is Extract<ActivityStep, { kind: "thinking" }> =>
          step.kind === "thinking"
      );
      if (thoughts.length > 0) {
        assistantSegments.push({
          kind: "thinking",
          key: `thinking:${anchor}`,
          firstEventIndex: firstIndex,
          thoughts,
          isTailSegment,
        });
      }
    }
    pendingSteps = [];
    pendingFirstEventIndex = null;
    pendingAnchorId = null;
  };

  const flushAssistantBlock = (isTailBlock: boolean) => {
    flushPending(isTailBlock);
    if (assistantSegments.length === 0 && !assistantUsage) {
      assistantKey = null;
      assistantUsage = null;
      assistantHasPartial = false;
      return;
    }
    const showUsage = !(isTailBlock && running) && !assistantHasPartial;
    if (assistantSegments.length > 0 || (showUsage && assistantUsage)) {
      blocks.push({
        kind: "assistant",
        key: `assistant:${assistantKey ?? "group"}`,
        segments: assistantSegments,
        aggregatedUsage: showUsage ? assistantUsage : null,
        isTailBlock,
      });
    }
    assistantKey = null;
    assistantSegments = [];
    assistantUsage = null;
    assistantHasPartial = false;
  };

  events.forEach((event, eventIndex) => {
    const isTailOfConversation = eventIndex === events.length - 1;
    if (isUserEvent(event)) {
      flushAssistantBlock(false);
      blocks.push({
        kind: "user",
        key: `user:${event.id}`,
        eventIndex,
        event,
      });
      return;
    }

    const compactionPart = event.parts.find(
      (part) => part.type === "compaction"
    );
    if (compactionPart) {
      if (assistantKey === null) {
        blocks.push({
          kind: "compaction",
          key: `compaction:${event.id}`,
          eventIndex,
          event,
          part: compactionPart,
          isTailBlock: isTailOfConversation,
        });
      } else {
        flushPending(false);
        assistantSegments.push({
          kind: "compaction",
          key: `compaction:${event.id}`,
          eventIndex,
          event,
          part: compactionPart,
          isTailSegment: isTailOfConversation,
        });
        const isGroupEnd =
          isTailOfConversation || isUserEvent(events[eventIndex + 1]);
        if (isGroupEnd) {
          flushAssistantBlock(isTailOfConversation);
        }
      }
      return;
    }

    if (assistantKey === null) {
      assistantKey = event.id;
    }
    if (!event.partial) {
      const eventUsage = parseUsage(event);
      if (eventUsage) {
        const mergedAnomalies = mergeCacheAnomalies(
          assistantUsage?.cacheAnomalies,
          eventUsage.cacheAnomalies
        );
        assistantUsage = mergedAnomalies
          ? { ...eventUsage, cacheAnomalies: mergedAnomalies }
          : eventUsage;
      }
    }
    if (event.partial) {
      assistantHasPartial = true;
    }

    const eventSteps: ActivityStep[] = [];
    event.parts.forEach((part, partIndex) => {
      const locationKey = toolPartLocationKey({ eventIndex, partIndex });
      if (part.type === "thinking") {
        if (event.partial || Boolean(part.text?.trim())) {
          eventSteps.push({
            kind: "thinking",
            key: `${event.id}:thinking:${partIndex}`,
            text: part.text,
            streaming: event.partial,
          });
        }
      } else if (part.type === "hosted_tool_status") {
        eventSteps.push({
          kind: "hosted_tool",
          key: `${event.id}:hosted:${part.name || partIndex}:${partIndex}`,
          part,
        });
      } else if (part.type === "tool_call") {
        const execution = toolExecutions.byCallLocation.get(locationKey);
        if (execution) {
          eventSteps.push({
            kind: "tool_call",
            key: `${event.id}:tool:${execution.call?.callId || partIndex}:${partIndex}`,
            execution,
          });
        }
      } else if (
        part.type === "tool_result" &&
        !toolExecutions.matchedResultLocations.has(locationKey)
      ) {
        const execution = toolExecutions.unmatchedResults.get(locationKey);
        if (execution) {
          eventSteps.push({
            kind: "tool_call",
            key: `${event.id}:result:${execution.result?.callId || partIndex}:${partIndex}`,
            execution,
          });
        }
      }
    });

    if (eventSteps.length > 0) {
      if (pendingFirstEventIndex === null) {
        pendingFirstEventIndex = eventIndex;
        pendingAnchorId = event.id;
      }
      pendingSteps.push(...eventSteps);
    }

    const hasBody = eventHasBody(event);
    if (hasBody) {
      flushPending(false);
      assistantSegments.push({
        kind: "body",
        key: `body:${event.id}`,
        eventIndex,
        event,
      });
    }

    const isGroupEnd =
      isTailOfConversation || isUserEvent(events[eventIndex + 1]);
    if (isGroupEnd) {
      flushAssistantBlock(isTailOfConversation);
    }
  });

  return blocks;
}
