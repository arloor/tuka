// Shared read-only view layer of the agent conversation: event/part types,
// upstream payload normalization, the markdown render pipeline, and the
// EventMessage renderer. Extracted from routes/agent.tsx so the public
// /share/:token landing page can reuse the exact same rendering. Route files
// import the pieces they need; agent.css stays imported at the route level.
import { createContext, Fragment, isValidElement, memo, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ComponentPropsWithoutRef, ReactNode, WheelEvent as ReactWheelEvent, PointerEvent as ReactPointerEvent } from "react";
import { createPortal } from "react-dom";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { parseWorkCommand, WorkDocument, workCards, type ReviewActions, type WorkCard } from "./work-panel";
import {
  ArrowDownIcon,
  ArrowPathIcon,
  ArrowUpIcon,
  ArrowUpTrayIcon,
  Bars3Icon,
  ChatBubbleLeftRightIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ClipboardDocumentIcon,
  CodeBracketIcon,
  CommandLineIcon,
  ComputerDesktopIcon,
  CubeTransparentIcon,
  DocumentMagnifyingGlassIcon,
  ExclamationTriangleIcon,
  GlobeAltIcon,
  MagnifyingGlassIcon,
  MinusIcon,
  PaperClipIcon,
  PencilSquareIcon,
  PhotoIcon,
  PlusIcon,
  SparklesIcon,
  StopIcon,
  TrashIcon,
  WrenchScrewdriverIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline";
import {
  DeepSeekLogo,
  GeminiLogo,
  GrokLogo,
  OpenAILogo,
} from "~/components/AgentModelIcons";
import {
  TukaAssetImage,
  useResolvedTukaImageSrc,
} from "~/components/agent/TukaAssetImage";
import {
  activityToolLabel,
  buildAgentTimeline,
  parseUsage,
  resolveActivitySegmentRunningState,
  summarizeActivity,
  toolCallPreview,
  toolExecutionHasError,
  toolExecutionIsInterrupted,
  type ActivityStep,
  type AssistantSegment,
  type CacheAnomaly,
  type ParsedUsage,
  type TimelineBlock,
} from "~/components/agent/agent-timeline";
import {
  browserDisplayName,
  buildSubagentExecutionView,
  extractUnembeddedSubagentScreenshots,
  normalizeMarkdownImageDestinations,
  isSubagentToolName,
  platformDisplayName,
  subagentProgressKey,
  type SelectedSubagentRef,
  type SubagentStep,
} from "~/components/agent/subagent-utils";
import { agentImageProxyUrl } from "~/lib/agent-image-proxy";
import type { ImageProxyUrlBuilder } from "~/lib/agent-image-proxy";
import {
  downloadTukaAttachment,
  isImageUrlDecoded,
  isImageWithinThumbnailBucket,
  markImageUrlDecoded,
  normalizePendingQuestion,
  predecodeImageUrl,
  prewarmTukaImage,
  type ImageDimension,
  type ImageDimensionsMap,
  type TukaPendingQuestion,
} from "~/lib/tuka-client";
import type { TukaTarget } from "~/lib/tuka-targets";

export type JsonRecord = Record<string, unknown>;
// The model list comes from the loader (ultimately tuke's /api/chat/models);
// these helpers only decorate known providers and fall back to the raw name.
export type AgentModel = string;

export function parseAgentModel(value: unknown): AgentModel | undefined {
  return typeof value === "string" && value.trim()
    ? value.trim()
    : undefined;
}

export function modelLabel(model: AgentModel): string {
  if (model === "openai") return "OpenAI";
  if (model === "grok") return "Grok";
  if (model === "deepseek") return "DeepSeek";
  if (model === "gemini") return "Gemini";
  return model;
}

export function modelDescription(model: AgentModel): string {
  if (model === "openai") return "通用对话，支持图片与文档附件";
  if (model === "grok") return "联网搜索与图像理解";
  if (model === "deepseek") return "深度推理，支持图像理解";
  if (model === "gemini") return "多模态推理，支持图片与文档附件";
  return "";
}

export function AgentModelLogo({ model }: { model: AgentModel }) {
  if (model === "openai") return <OpenAILogo />;
  if (model === "grok") return <GrokLogo />;
  if (model === "gemini") return <GeminiLogo />;
  return <DeepSeekLogo />;
}

export const DEFAULT_PROJECT_LABEL = "默认工作区";

export interface TukaProject {
  id: string;
  name: string;
  roots?: string[];
  updatedAt?: string;
}

export function projectRootHint(project: TukaProject): string {
  const roots = (project.roots || []).map((root) => root.trim()).filter(Boolean);
  if (roots.length === 0) return "";
  const first = roots[0].replace(/[\\/]+$/, "");
  const base = first.split(/[\\/]/).filter(Boolean).pop() || first;
  return roots.length > 1 ? `${base} · ${roots.length} 个文件夹` : base;
}

export function projectDisplayName(
  projects: readonly TukaProject[],
  projectId?: string | null,
  fallbackName?: string | null,
): string {
  const id = (projectId || "").trim();
  if (!id) return DEFAULT_PROJECT_LABEL;
  return (
    projects.find((project) => project.id === id)?.name ||
    (fallbackName || "").trim() ||
    "未知项目"
  );
}

export function extractProjects(payload: unknown): TukaProject[] {
  const root = asRecord(payload);
  const raw = root?.projects;
  if (!Array.isArray(raw)) return [];
  return raw.flatMap((item) => {
    const record = asRecord(item);
    const id = firstString(record, ["id"]);
    const name = firstString(record, ["name"]);
    if (!id || !name) return [];
    const roots = Array.isArray(record?.roots)
      ? record.roots.filter((value): value is string => typeof value === "string")
      : [];
    return [
      {
        id,
        name,
        roots,
        updatedAt: firstString(record, ["updatedAt", "updated_at"]),
      },
    ];
  });
}

export interface ChatSession {
  id: string;
  title: string;
  source?: string;
  updatedAt?: string;
  model?: AgentModel;
  starred?: boolean;
  projectId?: string;
}

export interface SessionListPage {
  sessions: ChatSession[];
  nextCursor: string | null;
  hasMore: boolean;
}

export type AgentPartType =
  | "text"
  | "image"
  | "file"
  | "thinking"
  | "tool_call"
  | "tool_result"
  | "work_mode"
  | "hosted_tool_status"
  | "compaction";

export interface AgentPart {
  type: AgentPartType;
  text?: string;
  name?: string;
  callId?: string;
  status?: string;
  args?: unknown;
  result?: unknown;
  data?: string;
  url?: string;
  mimeType?: string;
}

export type HostedToolKind =
  | "web_search"
  | "x_search"
  | "image_search"
  | "image_understanding"
  | "x_video_understanding"
  | "file_search"
  | "code_interpreter"
  | "image_generation"
  | "computer_use"
  | "mcp"
  | "shell"
  | "apply_patch"
  | "other";

export function hostedToolKind(name?: string): HostedToolKind {
  const normalized = (name || "")
    .trim()
    .toLowerCase()
    .replace(/_call$/, "")
    .replace(/_preview$/, "");
  if (normalized === "web_search") return "web_search";
  if (normalized === "x_search") return "x_search";
  if (normalized === "search_images" || normalized === "image_search") {
    return "image_search";
  }
  if (normalized === "view_image" || normalized === "image_understanding") {
    return "image_understanding";
  }
  if (
    normalized === "view_x_video" ||
    normalized === "x_video_understanding"
  ) {
    return "x_video_understanding";
  }
  if (normalized === "file_search") return "file_search";
  if (normalized === "code_interpreter") return "code_interpreter";
  if (normalized === "image_generation") return "image_generation";
  if (normalized === "computer" || normalized === "computer_use") {
    return "computer_use";
  }
  if (normalized === "mcp") return "mcp";
  if (normalized === "shell" || normalized === "local_shell") return "shell";
  if (normalized === "apply_patch") return "apply_patch";
  return "other";
}

export function hostedToolStatusSucceeded(status?: string): boolean {
  return ["completed", "succeeded", "success"].includes(
    (status || "").trim().toLowerCase()
  );
}

export function hostedToolStatusFailed(status?: string): boolean {
  return [
    "failed",
    "error",
    "incomplete",
    "expired",
    "cancelled",
    "canceled",
  ].includes((status || "").trim().toLowerCase());
}

export function hostedToolStatusLabel(name?: string, status?: string): string {
  const kind = hostedToolKind(name);
  const normalizedStatus = (status || "").trim().toLowerCase();
  const action =
    kind === "web_search"
      ? "网页搜索"
      : kind === "x_search"
      ? "X 搜索"
      : kind === "image_search"
      ? "图片搜索"
      : kind === "image_understanding"
      ? "图片理解"
      : kind === "x_video_understanding"
      ? "X 视频理解"
      : kind === "file_search"
      ? "文件搜索"
      : kind === "code_interpreter"
      ? "代码执行"
      : kind === "image_generation"
      ? "图片生成"
      : kind === "computer_use"
      ? "电脑操作"
      : kind === "mcp"
      ? "MCP 工具"
      : kind === "shell"
      ? "命令执行"
      : kind === "apply_patch"
      ? "文件修改"
      : name?.trim()
      ? `托管工具 ${name.trim()}`
      : "托管工具";

  if (hostedToolStatusSucceeded(normalizedStatus)) return `${action}完成`;
  if (["cancelled", "canceled"].includes(normalizedStatus)) {
    return `${action}已取消`;
  }
  if (hostedToolStatusFailed(normalizedStatus)) return `${action}失败`;
  if (["pending", "queued"].includes(normalizedStatus)) {
    return `正在准备${action}`;
  }
  if (kind === "web_search") {
    return normalizedStatus === "searching"
      ? "正在搜索网页"
      : "正在准备联网搜索";
  }
  if (kind === "x_search") return "正在搜索 X";
  if (kind === "image_search") return "正在搜索图片";
  if (kind === "image_understanding") return "正在理解图片";
  if (kind === "x_video_understanding") return "正在理解 X 视频";
  if (kind === "file_search") return "正在搜索文件";
  if (kind === "code_interpreter") return "正在执行代码";
  if (kind === "image_generation") return "正在生成图片";
  if (kind === "computer_use") return "正在操作电脑";
  if (kind === "mcp") return "正在调用 MCP 工具";
  if (kind === "shell") return "正在执行命令";
  if (kind === "apply_patch") return "正在修改文件";
  return `正在使用${action}`;
}

export interface PendingImage {
  id: string;
  name: string;
  mimeType: string;
  url: string;
  size: number;
}

export interface PendingFile {
  id: string;
  name: string;
  mimeType: string;
  url: string;
  size: number;
}

export interface ViewedImage {
  src: string;
  alt: string;
}

export interface ViewedImageSelection {
  images: ViewedImage[];
  initialIndex: number;
}

export interface AgentEvent {
  id: string;
  responseId?: string;
  invocationId?: string;
  author: string;
  partial: boolean;
  reset?: boolean;
  timestamp?: string | number;
  parts: AgentPart[];
  usage?: unknown;
  error?: unknown;
  local?: boolean;
  occurrenceIds?: string[];
}

export interface ToolPartLocation {
  eventIndex: number;
  partIndex: number;
}

export interface ToolExecution {
  call: AgentPart | null;
  result: AgentPart | null;
  callLocation: ToolPartLocation | null;
  resultLocation: ToolPartLocation | null;
  invocationId?: string;
}

export interface ToolExecutionIndex {
  byCallLocation: Map<string, ToolExecution>;
  unmatchedResults: Map<string, ToolExecution>;
  matchedResultLocations: Set<string>;
}

export interface EarlyToolResult {
  invocationId?: string;
  callId: string;
  name?: string;
  result?: unknown;
}

export interface SessionDetail {
  session: ChatSession | null;
  events: AgentEvent[];
  totalEvents?: number;
  eventsOffset?: number;
  hasMoreEvents?: boolean;
  imageDimensions?: ImageDimensionsMap;
  running: boolean;
  share: SessionShare | null;
  pendingQuestion: TukaPendingQuestion | null;
  earlyToolResults: EarlyToolResult[];
}

export interface SessionShare {
  token: string;
  url?: string;
  createdAt?: string;
}

export interface RunEventsDetail {
  events: AgentEvent[];
  nextCursor: number;
  running: boolean;
  pendingQuestion: TukaPendingQuestion | null;
  earlyToolResults: EarlyToolResult[];
}

export interface StreamPacket {
  type: string;
  data: unknown;
}

export const EMPTY_SESSION_TITLE = "新对话";
export const MAX_RECENT_OCCURRENCE_IDS = 64;
export const SESSION_PAGE_SIZE = 20;
export const SESSION_SEARCH_DEBOUNCE_MS = 300;
export const SESSION_KEY_PREFIX = "session:";
export const DRAFT_KEY_PREFIX = "draft:";

export interface ConversationView {
  events: AgentEvent[];
  etag?: string | null;
  imageDimensions?: ImageDimensionsMap;
  running: boolean;
  shareUrl: string | null;
  error: string | null;
  announcement: string;
  scrollState: ConversationScrollState | null;
  queuedMessages: QueuedMessage[];
}

export interface QueuedMessage {
  id: string;
  message: string;
  images: PendingImage[];
  files: PendingFile[];
  model: AgentModel;
}

export interface ConversationScrollState {
  scrollTop: number;
  followOutput: boolean;
}

export interface PendingConversationScroll {
  key: string;
  mode: "saved" | "last-user" | "bottom";
  scrollTop?: number;
}

export interface SessionRun {
  key: string;
  sessionId: string | null;
  controller: AbortController;
  optimisticEventId: string;
}

export function sessionKey(sessionId: string): string {
  return `${SESSION_KEY_PREFIX}${sessionId}`;
}

export function sessionIdFromKey(key: string): string | null {
  return key.startsWith(SESSION_KEY_PREFIX)
    ? key.slice(SESSION_KEY_PREFIX.length)
    : null;
}

export function sessionPath(sessionId: string): string {
  return `/agent/${encodeURIComponent(sessionId)}`;
}

export function makeDraftKey(): string {
  return `${DRAFT_KEY_PREFIX}${makeLocalId()}`;
}

export function emptyConversationView(): ConversationView {
  return {
    events: [],
    etag: null,
    running: false,
    shareUrl: null,
    error: null,
    announcement: "",
    scrollState: null,
    queuedMessages: [],
  };
}

export function asRecord(value: unknown): JsonRecord | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as JsonRecord)
    : null;
}

export function firstString(
  record: JsonRecord | null,
  keys: readonly string[]
): string | undefined {
  if (!record) return undefined;
  for (const key of keys) {
    const value = record[key];
    if (typeof value === "string" && value.trim()) return value.trim();
  }
  return undefined;
}

export function firstBoolean(
  record: JsonRecord | null,
  keys: readonly string[]
): boolean {
  if (!record) return false;
  for (const key of keys) {
    const value = record[key];
    if (value === true || value === 1 || value === "true" || value === "1") {
      return true;
    }
  }
  return false;
}

export function imagePartSource(part: AgentPart): string | undefined {
  if (part.type === "image" && part.url) return part.url;
  return undefined;
}

export function viewedImagesFromEvent(event: AgentEvent): ViewedImage[] {
  if (!isUserEvent(event)) return [];
  return event.parts.flatMap((part) => {
    const source = imagePartSource(part);
    return source ? [{ src: source, alt: part.name || "上传的图片" }] : [];
  });
}

export function formatAgentError(
  value: unknown,
  fallback = "AI 服务返回了一个错误，请稍后重试。"
): string {
  const record = asRecord(value);
  const nested = asRecord(record?.error);
  let code =
    firstString(record, ["code", "errorCode", "error_code"]) ||
    firstString(nested, ["code", "type"]);
  const nestedString =
    typeof record?.error === "string" ? record.error.trim() : undefined;
  const detail =
    firstString(record, ["message", "detail"]) ||
    firstString(nested, ["message", "detail"]) ||
    nestedString ||
    (typeof value === "string" ? value.trim() : undefined);

  if (!code && detail) {
    const separator = detail.indexOf(":");
    const prefix = (separator >= 0 ? detail.slice(0, separator) : detail)
      .trim()
      .toLowerCase();
    if (
      [
        "unavailable",
        "rate_limited",
        "timeout",
        "provider_protocol_error",
      ].includes(prefix)
    ) {
      code = prefix;
    }
  }

  const descriptions: Record<string, string> = {
    unavailable: "模型上游服务暂时不可用或连接中断，请稍后重试。",
    rate_limited: "模型上游请求过多，请稍后重试。",
    timeout: "模型上游响应超时，请稍后重试。",
    cancelled: "请求已取消。",
    auth_required: "模型服务鉴权失败，请联系管理员检查上游凭据。",
    permission_denied: "模型服务拒绝了当前请求，请联系管理员检查上游权限。",
    invalid_argument: "模型服务未接受当前请求，请调整内容后重试。",
    output_limit: "回答达到模型输出上限，请缩小问题范围后重试。",
    provider_protocol_error: "模型上游返回了无法识别的响应，请稍后重试。",
    unsupported_capability: "当前模型不支持这项请求能力。",
    budget_exceeded: "本次请求超出模型资源预算，请缩小问题范围后重试。",
    internal: "AI 服务内部错误，请稍后重试。",
  };
  const normalizedCode = code?.trim().toLowerCase();
  if (normalizedCode && descriptions[normalizedCode]) {
    return `${descriptions[normalizedCode]}（错误代码：${normalizedCode}）`;
  }
  if (detail && detail !== "Agent 运行失败") return detail;
  return fallback;
}

// sessionSourceLabel maps a session's origin marker onto its badge text.
// Plain web/App conversations carry no source and render no badge.
export function sessionSourceLabel(source?: string): string | null {
  if (source === "schedule") return "定时任务";
  if (source === "feishu") return "飞书";
  return null;
}

export function normalizeSession(value: unknown): ChatSession | null {
  const record = asRecord(value);
  if (!record) return null;

  const id = firstString(record, ["id", "sessionId", "session_id"]);
  if (!id) return null;

  const state = asRecord(record.state);
  const title =
    firstString(record, ["title", "name"]) ||
    firstString(state, ["title", "name"]) ||
    EMPTY_SESSION_TITLE;
  const rawUpdatedAt =
    record.updatedAt ??
    record.updated_at ??
    record.lastUpdateTime ??
    record.last_update_time;
  const rawModel =
    firstString(record, ["model", "modelProvider", "model_provider"]) ||
    firstString(state, ["model", "modelProvider", "model_provider"]);
  const source = firstString(record, ["source"]) || firstString(state, ["source"]);
  const projectId =
    firstString(record, ["projectId", "project_id"]) ||
    firstString(state, ["projectId", "project_id"]);
  return {
    id,
    title,
    source: source === "schedule" || source === "feishu" ? source : undefined,
    updatedAt:
      typeof rawUpdatedAt === "string" || typeof rawUpdatedAt === "number"
        ? String(rawUpdatedAt)
        : undefined,
    model: parseAgentModel(rawModel),
    starred:
      firstBoolean(record, ["pinned", "starred"]) ||
      firstBoolean(state, ["pinned", "starred"]),
    projectId: projectId || undefined,
  };
}

export function extractSessionPage(payload: unknown): SessionListPage {
  const root = asRecord(payload);
  const data = asRecord(root?.data);
  const candidates = [
    payload,
    root?.sessions,
    root?.items,
    root?.data,
    data?.sessions,
  ];
  const rawSessions = candidates.find(Array.isArray);
  const sessions = !Array.isArray(rawSessions)
    ? []
    : rawSessions
        .map(normalizeSession)
        .filter((session): session is ChatSession => session !== null)
        .sort((a, b) => {
          const aTime = a.updatedAt ? Date.parse(a.updatedAt) : 0;
          const bTime = b.updatedAt ? Date.parse(b.updatedAt) : 0;
          return (
            (Number.isFinite(bTime) ? bTime : 0) -
            (Number.isFinite(aTime) ? aTime : 0)
          );
        });

  return {
    sessions,
    nextCursor:
      firstString(root, ["nextCursor", "next_cursor"]) ||
      firstString(data, ["nextCursor", "next_cursor"]) ||
      null,
    hasMore:
      root?.hasMore === true ||
      root?.has_more === true ||
      data?.hasMore === true,
  };
}

export function normalizePart(value: unknown): AgentPart | null {
  const record = asRecord(value);
  if (!record) return null;

  const explicitType = firstString(record, ["type"]);
  if (
    explicitType === "text" ||
    explicitType === "image" ||
    explicitType === "file" ||
    explicitType === "thinking" ||
    explicitType === "tool_call" ||
    explicitType === "tool_result" ||
    explicitType === "work_mode" ||
    explicitType === "hosted_tool_status" ||
    explicitType === "compaction"
  ) {
    return {
      type: explicitType,
      text: typeof record.text === "string" ? record.text : undefined,
      name: firstString(record, ["name"]),
      callId: firstString(record, ["callId", "call_id", "id"]),
      status: firstString(record, ["status"]),
      args: record.args,
      result: record.result,
      data: firstString(record, ["data"]),
      url: firstString(record, ["url"]),
      mimeType: firstString(record, ["mimeType", "mime_type"]),
    };
  }

  const functionCall = asRecord(record.functionCall ?? record.function_call);
  if (functionCall) {
    return {
      type: "tool_call",
      name: firstString(functionCall, ["name"]),
      callId: firstString(functionCall, ["id", "callId", "call_id"]),
      args: functionCall.args ?? functionCall.arguments,
    };
  }

  const functionResponse = asRecord(
    record.functionResponse ?? record.function_response
  );
  if (functionResponse) {
    return {
      type: "tool_result",
      name: firstString(functionResponse, ["name"]),
      callId: firstString(functionResponse, ["id", "callId", "call_id"]),
      result: functionResponse.response ?? functionResponse.result,
    };
  }

  if (typeof record.text === "string") {
    return {
      type: record.thought === true ? "thinking" : "text",
      text: record.text,
    };
  }

  return null;
}

export function normalizeEvent(value: unknown, fallbackId: string): AgentEvent | null {
  const outer = asRecord(value);
  const record = asRecord(outer?.event) || outer;
  if (!record) return null;

  const content = asRecord(record.content);
  const rawParts = Array.isArray(record.parts)
    ? record.parts
    : Array.isArray(content?.parts)
    ? content.parts
    : [];
  const parts = rawParts
    .map(normalizePart)
    .filter((part): part is AgentPart => part !== null);

  if (parts.length === 0 && typeof record.text === "string") {
    parts.push({ type: "text", text: record.text });
  }

  const rawAuthor =
    firstString(record, ["author", "role"]) ||
    firstString(content, ["role"]) ||
    "assistant";
  const author = rawAuthor === "model" ? "assistant" : rawAuthor;
  const id =
    firstString(record, ["id", "eventId", "event_id"]) ||
    firstString(record, ["responseId", "response_id"]) ||
    fallbackId;
  const rawTimestamp =
    record.timestamp ?? record.createdAt ?? record.created_at;

  return normalizeCompletedEvent({
    id,
    responseId: firstString(record, ["responseId", "response_id"]),
    invocationId: firstString(record, ["invocationId", "invocation_id"]),
    author,
    partial: record.partial === true,
    reset: record.reset === true,
    timestamp:
      typeof rawTimestamp === "string" || typeof rawTimestamp === "number"
        ? rawTimestamp
        : undefined,
    parts,
    usage: record.usage,
    error: record.error,
    occurrenceIds: [id],
  });
}

export function normalizeEarlyToolResult(value: unknown): EarlyToolResult | null {
  const record = asRecord(value);
  const callId = firstString(record, ["callId", "call_id"]);
  if (!callId) return null;
  return {
    invocationId: firstString(record, ["invocationId", "invocation_id"]),
    callId,
    name: firstString(record, ["name"]),
    result: record?.result,
  };
}

function normalizeEarlyToolResults(value: unknown): EarlyToolResult[] {
  return Array.isArray(value)
    ? value.map(normalizeEarlyToolResult).filter((item) => item !== null)
    : [];
}

export function extractSessionDetail(payload: unknown): SessionDetail {
  const root = asRecord(payload);
  const data = asRecord(root?.data);
  const rawSession = root?.session ?? data?.session ?? root?.data;
  const session = normalizeSession(rawSession);
  const sessionRecord = asRecord(rawSession);
  const rawEvents =
    (Array.isArray(root?.events) && root?.events) ||
    (Array.isArray(data?.events) && data?.events) ||
    (Array.isArray(sessionRecord?.events) && sessionRecord?.events) ||
    [];
  const shareRecord = asRecord(root?.share ?? data?.share);
  const shareToken = firstString(shareRecord, ["token"]);
  const rawDimensions = asRecord(root?.imageDimensions ?? data?.imageDimensions);
  const imageDimensions = rawDimensions
    ? Object.fromEntries(Object.entries(rawDimensions).flatMap(([url, value]) => {
        const dim = asRecord(value);
        const width = dim?.width;
        const height = dim?.height;
        return typeof width === "number" && Number.isFinite(width) && width > 0 &&
          typeof height === "number" && Number.isFinite(height) && height > 0
          ? [[url, { width, height }] as const]
          : [];
      }))
    : undefined;

  const normalizedEvents = rawEvents
    .map((event, index) => normalizeEvent(event, `history-${index}`))
    .filter((event): event is AgentEvent => event !== null);
  const rawEventsOffset = root?.eventsOffset ?? data?.eventsOffset;
  const eventsOffset =
    typeof rawEventsOffset === "number" &&
    Number.isSafeInteger(rawEventsOffset) &&
    rawEventsOffset >= 0
      ? rawEventsOffset
      : undefined;
  const rawTotalEvents = root?.totalEvents ?? data?.totalEvents;
  const totalEvents =
    typeof rawTotalEvents === "number" &&
    Number.isSafeInteger(rawTotalEvents) &&
    rawTotalEvents >= 0
      ? rawTotalEvents
      : undefined;
  const hasMoreEvents =
    root?.hasMoreEvents === true ||
    data?.hasMoreEvents === true ||
    (eventsOffset !== undefined && eventsOffset > 0);

  return {
    session,
    imageDimensions,
    running: root?.running === true || data?.running === true,
    share: shareToken
      ? {
          token: shareToken,
          url: firstString(shareRecord, ["url"]),
          createdAt: firstString(shareRecord, ["createdAt", "created_at"]),
        }
      : null,
    earlyToolResults: normalizeEarlyToolResults(
      root?.earlyToolResults ?? data?.earlyToolResults
    ),
    pendingQuestion: normalizePendingQuestion(
      root?.pendingQuestion ?? data?.pendingQuestion
    ),
    events: normalizedEvents,
    ...(totalEvents !== undefined ? { totalEvents } : {}),
    ...(eventsOffset !== undefined ? { eventsOffset } : {}),
    ...(eventsOffset !== undefined ? { hasMoreEvents } : {}),
  };
}

export function extractRunEventsDetail(payload: unknown): RunEventsDetail {
  const root = asRecord(payload);
  const data = asRecord(root?.data);
  const rawEvents =
    (Array.isArray(root?.events) && root.events) ||
    (Array.isArray(data?.events) && data.events) ||
    [];
  const rawCursor = root?.nextCursor ?? data?.nextCursor;
  const nextCursor =
    typeof rawCursor === "number" &&
    Number.isSafeInteger(rawCursor) &&
    rawCursor >= 0
      ? rawCursor
      : 0;

  return {
    events: rawEvents
      .map((event, index) =>
        normalizeEvent(event, `run-${nextCursor}-${index}`)
      )
      .filter((event): event is AgentEvent => event !== null),
    nextCursor,
    running: root?.running === true || data?.running === true,
    earlyToolResults: normalizeEarlyToolResults(
      root?.earlyToolResults ?? data?.earlyToolResults
    ),
    pendingQuestion: normalizePendingQuestion(
      root?.pendingQuestion ?? data?.pendingQuestion
    ),
  };
}

export function eventText(event: AgentEvent): string {
  return event.parts
    .filter((part) => part.type === "text")
    .map((part) => part.text || "")
    .join("");
}

export function sameEventImages(left: AgentEvent, right: AgentEvent): boolean {
  const leftImages = left.parts.filter((part) => part.type === "image");
  const rightImages = right.parts.filter((part) => part.type === "image");
  return (
    leftImages.length === rightImages.length &&
    leftImages.every((part, index) => {
      const other = rightImages[index];
      return (
        part.name === other.name &&
        part.mimeType === other.mimeType &&
        part.data === other.data &&
        part.url === other.url
      );
    })
  );
}

export function isUserEvent(event: AgentEvent): boolean {
  return ["user", "human"].includes(event.author.toLowerCase());
}

export function lastUserEventIndex(events: AgentEvent[]): number {
  for (let index = events.length - 1; index >= 0; index -= 1) {
    if (isUserEvent(events[index])) return index;
  }
  return -1;
}

export function toolPartLocationKey(location: ToolPartLocation): string {
  return `${location.eventIndex}:${location.partIndex}`;
}

export function toolInvocationKey(event: AgentEvent, part: AgentPart): string | null {
  if (!event.invocationId || !part.callId) return null;
  return `${event.invocationId}\u0000${part.callId}`;
}

export function buildToolExecutionIndex(
  events: AgentEvent[],
  earlyToolResults?: readonly EarlyToolResult[]
): ToolExecutionIndex {
  const byCallLocation = new Map<string, ToolExecution>();
  const unmatchedResults = new Map<string, ToolExecution>();
  const matchedResultLocations = new Set<string>();
  const pendingCalls = new Map<string, ToolExecution[]>();

  events.forEach((event, eventIndex) => {
    event.parts.forEach((part, partIndex) => {
      const location = { eventIndex, partIndex };
      const locationKey = toolPartLocationKey(location);
      const invocationKey = toolInvocationKey(event, part);

      if (part.type === "tool_call") {
        const execution: ToolExecution = {
          call: part,
          result: null,
          callLocation: location,
          resultLocation: null,
          invocationId: event.invocationId,
        };
        byCallLocation.set(locationKey, execution);
        if (invocationKey) {
          const calls = pendingCalls.get(invocationKey) || [];
          calls.push(execution);
          pendingCalls.set(invocationKey, calls);
        }
        return;
      }

      if (part.type !== "tool_result") return;
      const candidates = invocationKey ? pendingCalls.get(invocationKey) : null;
      let matchingCall: ToolExecution | undefined;
      if (candidates) {
        for (let index = candidates.length - 1; index >= 0; index -= 1) {
          if (candidates[index].result === null) {
            matchingCall = candidates[index];
            break;
          }
        }
      }
      if (matchingCall) {
        matchingCall.result = part;
        matchingCall.resultLocation = location;
        matchedResultLocations.add(locationKey);
      } else {
        unmatchedResults.set(locationKey, {
          call: null,
          result: part,
          callLocation: null,
          resultLocation: location,
          invocationId: event.invocationId,
        });
      }
    });
  });

  if (earlyToolResults?.length) {
    for (const execution of byCallLocation.values()) {
      if (execution.result !== null) continue;
      const callId = execution.call?.callId;
      const invocationId = execution.invocationId;
      const early = earlyToolResults.find(
        (item) => item.callId === callId && item.invocationId === invocationId
      ) ?? earlyToolResults.find(
        (item) => item.callId === callId && (!invocationId || !item.invocationId)
      );
      if (early) {
        execution.result = {
          type: "tool_result",
          name: early.name || execution.call?.name,
          callId: early.callId,
          result: early.result,
        };
      }
    }
  }

  return { byCallLocation, unmatchedResults, matchedResultLocations };
}

export function assertToolExecutionFixtures(): void {
  const paired = buildToolExecutionIndex([
    {
      id: "call",
      invocationId: "inv-1",
      author: "assistant",
      partial: false,
      parts: [{ type: "tool_call", callId: "call-1", name: "search" }],
    },
    {
      id: "result",
      invocationId: "inv-1",
      author: "assistant",
      partial: false,
      parts: [{ type: "tool_result", callId: "call-1", name: "search" }],
    },
  ]);
  const execution = paired.byCallLocation.get("0:0");
  const isolated = buildToolExecutionIndex([
    {
      id: "call",
      invocationId: "inv-1",
      author: "assistant",
      partial: false,
      parts: [{ type: "tool_call", callId: "shared" }],
    },
    {
      id: "result",
      invocationId: "inv-2",
      author: "assistant",
      partial: false,
      parts: [{ type: "tool_result", callId: "shared" }],
    },
  ]);
  if (
    !execution?.result ||
    !paired.matchedResultLocations.has("1:0") ||
    isolated.byCallLocation.get("0:0")?.result ||
    !isolated.unmatchedResults.has("1:0")
  ) {
    throw new Error("Agent tool execution grouping invariant failed");
  }
}

function matchesHostedToolStatus(part: AgentPart, status: AgentPart): boolean {
  if (part.type !== "hosted_tool_status") return false;
  if (part.callId || status.callId) return part.callId === status.callId;
  return part.name === status.name;
}

// responseId identifies one model call in the agent loop. Coalesce each call's
// semantic lanes while keeping different response IDs as independent events.
export function aggregateTurnParts(parts: AgentPart[]): AgentPart[] {
  let thinkingText = "";
  let bodyText = "";
  const hostedStatuses: AgentPart[] = [];
  const toolCalls: AgentPart[] = [];
  const otherParts: AgentPart[] = [];
  for (const part of parts) {
    if (part.type === "thinking") {
      thinkingText += part.text || "";
    } else if (part.type === "hosted_tool_status") {
      const index = hostedStatuses.findIndex((item) =>
        matchesHostedToolStatus(item, part)
      );
      if (index >= 0) hostedStatuses[index] = part;
      else hostedStatuses.push(part);
    } else if (part.type === "tool_call") {
      toolCalls.push(part);
    } else if (part.type === "text") {
      bodyText += part.text || "";
    } else {
      otherParts.push(part);
    }
  }
  return [
    ...(thinkingText ? [{ type: "thinking" as const, text: thinkingText }] : []),
    ...hostedStatuses,
    ...toolCalls,
    ...(bodyText ? [{ type: "text" as const, text: bodyText }] : []),
    ...otherParts,
  ];
}

// Session replay contains canonical non-partial events. Normalize those at
// the protocol boundary so initial detail loads render exactly like SSE final
// reconciliation. Partial events stay untouched and continue streaming as
// soon as each delta arrives.
export function normalizeCompletedEvent(event: AgentEvent): AgentEvent {
  if (event.partial || isUserEvent(event)) return event;
  return { ...event, parts: aggregateTurnParts(event.parts) };
}

export function completeResponseEvent(
  current: AgentEvent,
  incoming: AgentEvent
): AgentEvent {
  const parts = [...incoming.parts];
  for (const status of current.parts.filter(
    (part) => part.type === "hosted_tool_status"
  )) {
    if (!parts.some((part) => matchesHostedToolStatus(part, status))) {
      parts.push({ ...status, status: "completed" });
    }
  }
  return normalizeCompletedEvent({
    ...incoming,
    id: current.id,
    parts,
    occurrenceIds: boundedOccurrenceIds(current, incoming),
  });
}

export function mergePartialEvent(current: AgentEvent, delta: AgentEvent): AgentEvent {
  const parts = [...current.parts];

  const lastPartIndex = (
    predicate: (part: AgentPart) => boolean
  ): number => {
    for (let index = parts.length - 1; index >= 0; index -= 1) {
      if (predicate(parts[index])) return index;
    }
    return -1;
  };

  const trailingActivityIndex = (
    predicate: (part: AgentPart) => boolean
  ): number => {
    let matchingIndex = -1;
    for (let index = parts.length - 1; index >= 0; index -= 1) {
      const part = parts[index];
      const isActivity =
        part.type === "thinking" || part.type === "hosted_tool_status";
      if (!isActivity) break;
      if (predicate(part)) matchingIndex = index;
    }
    return matchingIndex;
  };

  for (const incoming of delta.parts) {
    if (incoming.type === "thinking") {
      const hasHostedToolStatus = parts.some(
        (part) => part.type === "hosted_tool_status"
      );
      const thinkingIndex = hasHostedToolStatus
        ? lastPartIndex((part) => part.type === "thinking")
        : trailingActivityIndex((part) => part.type === "thinking");
      if (thinkingIndex >= 0) {
        const thinking = parts[thinkingIndex];
        parts[thinkingIndex] = {
          ...thinking,
          ...incoming,
          text: `${thinking.text || ""}${incoming.text || ""}`,
        };
      } else {
        parts.push(incoming);
      }
      continue;
    }

    if (incoming.type === "text") {
      const lastIndex = parts.length - 1;
      const last = parts[lastIndex];
      if (last?.type === incoming.type) {
        parts[lastIndex] = {
          ...last,
          ...incoming,
          text: `${last.text || ""}${incoming.text || ""}`,
        };
      } else {
        parts.push(incoming);
      }
      continue;
    }

    if (incoming.type === "hosted_tool_status") {
      const hostedToolIndex = lastPartIndex(
        (part) => matchesHostedToolStatus(part, incoming)
      );
      if (hostedToolIndex >= 0) {
        parts[hostedToolIndex] = { ...parts[hostedToolIndex], ...incoming };
      } else {
        // A hosted lifecycle event can arrive after provisional output_text.
        // Keep that text visible, but anchor the tool immediately below the
        // nearest thinking block instead of letting it split the narration.
        const thinkingIndex = lastPartIndex(
          (part) => part.type === "thinking"
        );
        if (thinkingIndex >= 0) {
          let insertIndex = thinkingIndex + 1;
          while (parts[insertIndex]?.type === "hosted_tool_status") {
            insertIndex += 1;
          }
          parts.splice(insertIndex, 0, incoming);
        } else {
          parts.push(incoming);
        }
      }
      continue;
    }

    const matchingIndex = parts.findIndex(
      (part) =>
        part.type === incoming.type &&
        Boolean(incoming.callId) &&
        part.callId === incoming.callId
    );
    if (matchingIndex >= 0) {
      parts[matchingIndex] = { ...parts[matchingIndex], ...incoming };
    } else {
      parts.push(incoming);
    }
  }

  return {
    ...current,
    ...delta,
    id: current.id,
    parts: aggregateTurnParts(parts),
    partial: true,
    local: false,
    occurrenceIds: boundedOccurrenceIds(current, delta),
  };
}

export function assertHostedToolStatusFixtures(): void {
  const base: AgentEvent = {
    id: "hosted-start",
    responseId: "response-1",
    invocationId: "invocation-1",
    author: "assistant",
    partial: true,
    parts: [
      {
        type: "thinking",
        text: "first thought",
      },
      {
        type: "hosted_tool_status",
        name: "web_search",
        callId: "ws-1",
        status: "in_progress",
      },
    ],
  };
  const merged = mergePartialEvent(base, {
    ...base,
    id: "hosted-searching",
    parts: [
      {
        type: "thinking",
        text: " second thought",
      },
      {
        type: "hosted_tool_status",
        name: "web_search",
        callId: "ws-2",
        status: "searching",
      },
    ],
  });
  const separated = mergePartialEvent(merged, {
    ...base,
    id: "hosted-separator",
    parts: [{ type: "text", text: "visible answer" }],
  });
  const nextActivity = mergePartialEvent(separated, {
    ...base,
    id: "hosted-next-activity",
    parts: [
      { type: "thinking", text: "third thought" },
      {
        type: "hosted_tool_status",
        name: "web_search",
        callId: "ws-3",
        status: "in_progress",
      },
    ],
  });
  if (
    merged.parts.length !== 3 ||
    merged.parts[0]?.type !== "thinking" ||
    merged.parts[0]?.text !== "first thought second thought" ||
    merged.parts[1]?.type !== "hosted_tool_status" ||
    merged.parts[1]?.callId !== "ws-1" ||
    merged.parts[2]?.callId !== "ws-2" ||
    merged.parts[2]?.status !== "searching" ||
    nextActivity.parts.length !== 5 ||
    nextActivity.parts[0]?.type !== "thinking" ||
    nextActivity.parts[0]?.text !==
      "first thought second thoughtthird thought" ||
    nextActivity.parts[1]?.type !== "hosted_tool_status" ||
    nextActivity.parts[3]?.callId !== "ws-3" ||
    nextActivity.parts[4]?.type !== "text" ||
    nextActivity.parts[4]?.text !== "visible answer"
  ) {
    throw new Error("Hosted tool status reconciliation invariant failed");
  }

  const lateStatusBase: AgentEvent = {
    ...base,
    id: "hosted-late-base",
    parts: [
      { type: "thinking", text: "thinking" },
      { type: "text", text: "visible progress" },
    ],
  };
  const lateStatus = mergePartialEvent(lateStatusBase, {
    ...base,
    id: "hosted-late-status",
    parts: [
      {
        type: "hosted_tool_status",
        name: "web_search",
        callId: "ws-late",
        status: "searching",
      },
    ],
  });
  if (
    lateStatus.parts.map((part) => part.type).join(",") !==
      "thinking,hosted_tool_status,text" ||
    lateStatus.parts[2]?.text !== "visible progress"
  ) {
    throw new Error("Late hosted tool anchoring invariant failed");
  }

  const mixedHostedBase: AgentEvent = {
    ...base,
    id: "hosted-mixed-base",
    parts: [
      { type: "thinking", text: "using tools" },
      {
        type: "hosted_tool_status",
        name: "file_search",
        callId: "fs-1",
        status: "in_progress",
      },
    ],
  };
  const mixedHosted = mergePartialEvent(
    mergePartialEvent(mixedHostedBase, {
      ...base,
      id: "hosted-image",
      parts: [
        {
          type: "hosted_tool_status",
          name: "image_generation",
          callId: "ig-1",
          status: "generating",
        },
      ],
    }),
    {
      ...base,
      id: "hosted-file-completed",
      parts: [
        {
          type: "hosted_tool_status",
          name: "file_search",
          callId: "fs-1",
          status: "completed",
        },
      ],
    }
  );
  if (
    mixedHosted.parts.map((part) => part.type).join(",") !==
      "thinking,hosted_tool_status,hosted_tool_status" ||
    mixedHosted.parts[1]?.name !== "file_search" ||
    mixedHosted.parts[1]?.status !== "completed" ||
    mixedHosted.parts[2]?.name !== "image_generation" ||
    hostedToolStatusLabel("file_search", "completed") !== "文件搜索完成" ||
    hostedToolStatusLabel("code_interpreter", "in_progress") !==
      "正在执行代码" ||
    hostedToolStatusLabel("search_images", "in_progress") !==
      "正在搜索图片" ||
    hostedToolStatusLabel("view_image", "completed") !== "图片理解完成" ||
    hostedToolStatusLabel("view_x_video", "in_progress") !==
      "正在理解 X 视频" ||
    hostedToolStatusLabel("vector_lookup", "running") !==
      "正在使用托管工具 vector_lookup"
  ) {
    throw new Error("Hosted tool kind reconciliation invariant failed");
  }

  const completed = completeResponseEvent(nextActivity, {
    ...base,
    id: "hosted-completed",
    partial: false,
    parts: [
      { type: "text", text: "first body" },
      { type: "thinking", text: "canonical thought" },
      { type: "tool_call", name: "local_search", callId: "call-1" },
      { type: "text", text: " second body" },
    ],
  });
  if (
    completed.parts.map((part) => part.type).join(",") !==
      "thinking,hosted_tool_status,hosted_tool_status,hosted_tool_status,tool_call,text" ||
    completed.parts[0]?.text !== "canonical thought" ||
    completed.parts[1]?.status !== "completed" ||
    completed.parts[5]?.text !== "first body second body"
  ) {
    throw new Error("Completed response type aggregation invariant failed");
  }
}

export function boundedOccurrenceIds(
  current: AgentEvent,
  incoming: AgentEvent
): string[] {
  const recent = [
    ...(current.occurrenceIds || [current.id]),
    ...(incoming.occurrenceIds || [incoming.id]),
  ];
  if (recent.length > MAX_RECENT_OCCURRENCE_IDS) {
    recent.splice(0, recent.length - MAX_RECENT_OCCURRENCE_IDS);
  }
  return Array.from(new Set(recent));
}

export function sameResponse(current: AgentEvent, incoming: AgentEvent): boolean {
  if (!current.responseId || current.responseId !== incoming.responseId) {
    return false;
  }
  if (current.author.toLowerCase() !== incoming.author.toLowerCase()) {
    return false;
  }
  if (
    current.invocationId &&
    incoming.invocationId &&
    current.invocationId !== incoming.invocationId
  ) {
    return false;
  }
  return true;
}

export function mergeIncomingEvent(
  currentEvents: AgentEvent[],
  incoming: AgentEvent
): AgentEvent[] {
  if (incoming.reset) {
    return currentEvents.filter(
      (event) => !(event.partial && sameResponse(event, incoming))
    );
  }
  const duplicateIndex = currentEvents.findIndex(
    (event) =>
      !(incoming.partial && event.partial && sameResponse(event, incoming)) &&
      (event.id === incoming.id || event.occurrenceIds?.includes(incoming.id) === true)
  );

  if (duplicateIndex >= 0) {
    const current = currentEvents[duplicateIndex];
    if (current.partial && !incoming.partial) {
      const next = [...currentEvents];
      next[duplicateIndex] = completeResponseEvent(current, incoming);
      return next;
    }
    if (!incoming.partial && !current.partial && incoming.responseId) {
      const completed = incoming.parts.find(
        (part) => part.type === "compaction" && part.status === "completed"
      );
      const stored = current.parts.find(
        (part) => part.type === "compaction" && part.status === "completed"
      );
      if (completed && stored) {
        // History knows the durable ID; replay also links it to the live attempt.
        // Keep the history position while retiring the preview for that attempt.
        const next = [...currentEvents];
        next[duplicateIndex] = {
          ...current,
          responseId: incoming.responseId,
          invocationId: incoming.invocationId || current.invocationId,
          parts: current.parts.map((part) =>
            part === stored
              ? {
                  ...stored,
                  text: stored.text || completed.text,
                  result: { ...asRecord(stored.result), ...asRecord(completed.result) },
                }
              : part
          ),
        };
        return next.filter((event) => !(event.partial && sameResponse(event, incoming)));
      }
    }
    return currentEvents;
  }

  const responseIndex = currentEvents.findIndex((event) =>
    sameResponse(event, incoming)
  );
  const existingIndex = responseIndex;

  if (existingIndex >= 0) {
    const next = [...currentEvents];
    const current = currentEvents[existingIndex];
    if (!current.partial && incoming.partial) return currentEvents;
    next[existingIndex] = incoming.partial
      ? mergePartialEvent(current, incoming)
      : completeResponseEvent(current, incoming);
    return next;
  }

  if (isUserEvent(incoming)) {
    const incomingText = eventText(incoming).trim();
    let optimisticIndex = -1;
    for (let index = currentEvents.length - 1; index >= 0; index -= 1) {
      const event = currentEvents[index];
      if (
        event.local === true &&
        isUserEvent(event) &&
        eventText(event).trim() === incomingText &&
        sameEventImages(event, incoming)
      ) {
        optimisticIndex = index;
        break;
      }
    }
    if (optimisticIndex >= 0) {
      const next = [...currentEvents];
      next[optimisticIndex] = incoming;
      return next;
    }
  }

  return [...currentEvents, normalizeCompletedEvent(incoming)];
}

export function assertReplayAggregationFixture(): void {
  const partial = normalizeEvent(
    {
      id: "fixture-streaming",
      responseId: "fixture-response",
      invocationId: "fixture-invocation",
      author: "assistant",
      partial: true,
      parts: [{ type: "text", text: "我先核对一下价格数字，避免把预览价和今天的现" }],
    },
    "fixture-streaming"
  );
  const replayed = normalizeEvent(
    {
      id: "fixture-replayed",
      responseId: "fixture-response",
      invocationId: "fixture-invocation",
      author: "assistant",
      partial: false,
      parts: [
        { type: "text", text: "我先核对一下价格数字，避免把预览价和今天的现" },
        { type: "tool_call", name: "web_fetch", callId: "call-1" },
        { type: "text", text: "价混在一起。" },
      ],
    },
    "fixture-replayed"
  );
  const firstRound = normalizeEvent(
    {
      id: "fixture-first-round",
      responseId: "fixture-first-response",
      invocationId: "fixture-invocation",
      author: "assistant",
      partial: false,
      parts: [
        { type: "text", text: "first body" },
        { type: "text", text: "second body" },
      ],
    },
    "fixture-first-round"
  );
  const secondRound = normalizeEvent(
    {
      id: "fixture-second-round",
      responseId: "fixture-second-response",
      invocationId: "fixture-invocation",
      author: "assistant",
      partial: false,
      parts: [
        { type: "text", text: "next body part one" },
        { type: "text", text: " next body part two" },
      ],
    },
    "fixture-second-round"
  );
  const loopRounds =
    firstRound && secondRound
      ? mergeIncomingEvent([firstRound], secondRound)
      : [];
  if (
    !partial?.partial ||
    eventText(partial) !== "我先核对一下价格数字，避免把预览价和今天的现" ||
    !replayed ||
    replayed.partial ||
    replayed.parts.map((part) => part.type).join(",") !== "tool_call,text" ||
    eventText(replayed) !== "我先核对一下价格数字，避免把预览价和今天的现价混在一起。" ||
    loopRounds.length !== 2 ||
    eventText(loopRounds[0]) !== "first bodysecond body" ||
    eventText(loopRounds[1]) !== "next body part one next body part two"
  ) {
    throw new Error("Agent replay aggregation invariant failed");
  }
}

export function assertResponseMergeFixture(): void {
  const base = {
    responseId: "fixture-response",
    invocationId: "fixture-invocation",
    author: "assistant",
    timestamp: 1,
  };
  const delta: AgentEvent = { ...base, id: "shared", partial: true, parts: [{ type: "text", text: "A" }] };
  if (eventText(mergeIncomingEvent([delta], delta)[0]) !== "AA") {
    throw new Error("Agent dropped a partial with a shared ADK event ID");
  }
  const fixture = [
    {
      ...base,
      id: "fixture-id-1",
      partial: true,
      parts: [{ type: "text" as const, text: "draft" }],
      occurrenceIds: ["fixture-id-1"],
    },
    {
      ...base,
      id: "fixture-id-2",
      partial: true,
      parts: [{ type: "text" as const, text: " copy" }],
      occurrenceIds: ["fixture-id-2"],
    },
    {
      ...base,
      id: "fixture-id-2",
      partial: true,
      parts: [{ type: "text" as const, text: " duplicate" }],
      occurrenceIds: ["fixture-id-2"],
    },
    {
      ...base,
      id: "fixture-id-3",
      partial: false,
      parts: [{ type: "text" as const, text: "canonical" }],
      usage: { canonical: true },
      occurrenceIds: ["fixture-id-3"],
    },
    {
      ...base,
      id: "fixture-id-4",
      partial: true,
      parts: [{ type: "text" as const, text: " stale" }],
      occurrenceIds: ["fixture-id-4"],
    },
  ].reduce<AgentEvent[]>(mergeIncomingEvent, []);

  const usage = asRecord(fixture[0]?.usage);
  if (
    fixture.length !== 1 ||
    eventText(fixture[0]) !== "canonical" ||
    fixture[0].partial ||
    fixture[0].id !== "fixture-id-1" ||
    usage?.canonical !== true
  ) {
    throw new Error("Agent response delta reconciliation invariant failed");
  }
}

export function assertResponseResetFixture(): void {
  const base = {
    responseId: "fixture-reset-response",
    invocationId: "fixture-reset-invocation",
    author: "assistant",
    timestamp: 1,
  };
  const fixture = [
    {
      ...base,
      id: "fixture-reset-1",
      partial: true,
      parts: [{ type: "text" as const, text: "discarded draft" }],
    },
    {
      ...base,
      id: "fixture-reset-2",
      partial: true,
      reset: true,
      parts: [],
    },
    {
      ...base,
      id: "fixture-reset-3",
      partial: true,
      parts: [{ type: "text" as const, text: "fresh answer" }],
    },
  ].reduce<AgentEvent[]>(mergeIncomingEvent, []);

  if (fixture.length !== 1 || eventText(fixture[0]) !== "fresh answer") {
    throw new Error("Agent response reset invariant failed");
  }
}

if (import.meta.env?.DEV) {
  assertReplayAggregationFixture();
  assertResponseMergeFixture();
  assertResponseResetFixture();
}

export async function responseError(response: Response): Promise<string> {
  try {
    const payload: unknown = await response.json();
    return formatAgentError(payload, `请求失败（${response.status}）`);
  } catch {
    return `请求失败（${response.status}）`;
  }
}

export function formatSessionTime(value?: string): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  const elapsed = Date.now() - date.getTime();
  if (elapsed >= 0 && elapsed < 60_000) return "刚刚";
  if (elapsed >= 0 && elapsed < 60 * 60_000) {
    return `${Math.max(1, Math.floor(elapsed / 60_000))} 分钟前`;
  }

  const today = new Date();
  if (date.toDateString() === today.toDateString()) {
    return new Intl.DateTimeFormat("zh-CN", {
      hour: "2-digit",
      minute: "2-digit",
    }).format(date);
  }
  return new Intl.DateTimeFormat("zh-CN", {
    month: "numeric",
    day: "numeric",
  }).format(date);
}

export function formatStructured(value: unknown): string {
  if (value === undefined || value === null || value === "") return "";
  if (typeof value === "string") {
    try {
      return JSON.stringify(JSON.parse(value), null, 2);
    } catch {
      return value;
    }
  }
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

export function makeLocalId(): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return `local-${globalThis.crypto.randomUUID()}`;
  }
  return `local-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

export function formatUsageTokens(usage: ParsedUsage | null): string | null {
  if (!usage) return null;
  const formatCount = (value: number): string => {
    if (value >= 1_000_000) {
      return `${(value / 1_000_000).toFixed(2).replace(/\.?0+$/, "")}M`;
    }
    if (value >= 1000) {
      return `${(value / 1000).toFixed(1).replace(/\.0$/, "")}k`;
    }
    return `${value}`;
  };
  const {
    totalTokens,
    inputTokens,
    outputTokens,
    thinkingTokens,
    cachedTokens,
    cacheHitInputTokens,
    cacheHitCachedTokens,
    cacheHitEstimated,
  } = usage;
  const effectiveTotal = totalTokens > 0 ? totalTokens : inputTokens + outputTokens;
  const cacheHitRatio =
    cacheHitInputTokens > 0
      ? `${Math.min(100, Math.max(0, Math.round((cacheHitCachedTokens / cacheHitInputTokens) * 100)))}%`
      : "0%";
  const breakdown = [
    `${formatCount(effectiveTotal)} tok`,
    `↑ ${formatCount(inputTokens)}`,
    `↓ ${formatCount(outputTokens)}`,
    ...(thinkingTokens > 0 ? [`思考 ${formatCount(thinkingTokens)}`] : []),
    `缓存 ${formatCount(cachedTokens)} (${cacheHitRatio}${cacheHitEstimated ? " 预估" : ""})`,
  ];
  return breakdown.join(" · ");
}

export async function copyTextToClipboard(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall through to the legacy path for non-secure contexts.
  }
  const textarea = document.createElement("textarea");
  textarea.value = text;
  textarea.setAttribute("readonly", "");
  textarea.style.position = "fixed";
  textarea.style.opacity = "0";
  document.body.appendChild(textarea);
  textarea.select();
  try {
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    textarea.remove();
  }
}

export function decodeSseBlock(block: string): StreamPacket | null {
  let eventType = "message";
  const dataLines: string[] = [];

  for (const rawLine of block.split("\n")) {
    const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
    if (!line || line.startsWith(":")) continue;
    if (line.startsWith("event:")) {
      eventType = line.slice(6).trim() || "message";
    } else if (line.startsWith("data:")) {
      dataLines.push(line.slice(5).replace(/^ /, ""));
    }
  }

  if (dataLines.length === 0) return null;
  const rawData = dataLines.join("\n");
  if (rawData === "[DONE]") return { type: "done", data: {} };

  let data: unknown = rawData;
  try {
    data = JSON.parse(rawData) as unknown;
  } catch {
    // Plain string SSE payloads are valid and remain strings.
  }

  if (eventType === "message") {
    const envelope = asRecord(data);
    const embeddedType = firstString(envelope, ["type", "event"]);
    if (embeddedType) {
      return {
        type: embeddedType,
        data: envelope?.data ?? envelope?.payload ?? data,
      };
    }
  }

  return { type: eventType, data };
}

export async function consumeEventStream(
  response: Response,
  onPacket: (packet: StreamPacket) => void
): Promise<void> {
  if (!response.body) throw new Error("AI 服务没有返回可读取的数据流。");

  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";

  while (true) {
    const { done, value } = await reader.read();
    buffer += decoder.decode(value, { stream: !done });
    buffer = buffer.replace(/\r\n/g, "\n");

    let boundary = buffer.indexOf("\n\n");
    while (boundary >= 0) {
      const block = buffer.slice(0, boundary);
      buffer = buffer.slice(boundary + 2);
      const packet = decodeSseBlock(block);
      if (packet) onPacket(packet);
      boundary = buffer.indexOf("\n\n");
    }

    if (done) break;
  }

  if (buffer.trim()) {
    const packet = decodeSseBlock(buffer);
    if (packet) onPacket(packet);
  }
}

export type MarkdownRenderBlock = { kind: "markdown"; content: string };

export const TABLE_DIVIDER = /^\s*\|?\s*:?-{3,}:?\s*(?:\|\s*:?-{3,}:?\s*)+\|?\s*$/;
export const REFERENCE_DEFINITION = /^\s{0,3}\[(?:\^)?[^\]]+\]:/m;
export const LIST_ITEM = /^\s{0,3}(?:[-+*]|\d+[.)])\s+/m;
export const CONTAINER_CONTINUATION = /^(?:\s{2,}\S|\s*>\s?)/;
export const NESTED_LIST_BLOCK = /^\s{2,}(?:`{3,}|~{3,}|\|)/m;

export function splitMarkdownBlocks(text: string): MarkdownRenderBlock[] {
  // Reference definitions and footnotes can resolve content across otherwise safe
  // paragraph boundaries, so keep those uncommon documents in one active block.
  if (REFERENCE_DEFINITION.test(text)) {
    return [{ kind: "markdown", content: text }];
  }
  if (LIST_ITEM.test(text) && NESTED_LIST_BLOCK.test(text)) {
    return [{ kind: "markdown", content: text }];
  }

  const lines = text.split("\n");
  const blocks: MarkdownRenderBlock[] = [];
  let regularLines: string[] = [];

  const flushRegular = () => {
    const content = regularLines.join("\n").trimEnd();
    if (content) blocks.push({ kind: "markdown", content });
    regularLines = [];
  };

  let index = 0;
  while (index < lines.length) {
    const line = lines[index];

    if (!line.trim()) {
      let nextContentIndex = index + 1;
      while (
        nextContentIndex < lines.length &&
        !lines[nextContentIndex].trim()
      ) {
        nextContentIndex += 1;
      }
      const nextContentLine = lines[nextContentIndex] || "";
      const currentIsContainer = regularLines.some(
        (current) => LIST_ITEM.test(current) || /^\s*>/.test(current)
      );
      if (
        currentIsContainer &&
        (LIST_ITEM.test(nextContentLine) ||
          CONTAINER_CONTINUATION.test(nextContentLine))
      ) {
        regularLines.push("");
        index += 1;
        continue;
      }
      flushRegular();
      index += 1;
      continue;
    }

    const fenceMatch = line.match(/^\s*(`{3,}|~{3,})\s*([\w-]*)/);
    if (fenceMatch) {
      flushRegular();
      const fenceCharacter = fenceMatch[1][0];
      const fenceLength = fenceMatch[1].length;
      const fenceLines = [line];
      index += 1;
      const closingFence = new RegExp(
        `^\\s*${fenceCharacter}{${fenceLength},}\\s*$`
      );
      while (index < lines.length) {
        const current = lines[index];
        fenceLines.push(current);
        index += 1;
        if (closingFence.test(current)) {
          break;
        }
      }
      blocks.push({ kind: "markdown", content: fenceLines.join("\n") });
      continue;
    }

    const nextLine = lines[index + 1];
    if (
      line.includes("|") &&
      typeof nextLine === "string" &&
      TABLE_DIVIDER.test(nextLine)
    ) {
      flushRegular();
      const tableLines = [line, nextLine];
      index += 2;
      while (
        index < lines.length &&
        lines[index].trim() &&
        lines[index].includes("|")
      ) {
        tableLines.push(lines[index]);
        index += 1;
      }
      blocks.push({ kind: "markdown", content: tableLines.join("\n") });
      continue;
    }

    regularLines.push(line);
    index += 1;
  }

  flushRegular();
  return blocks;
}

// Pages choose how external answer images reach tuke's proxy: the chat page
// uses TukaAssetContext (target-aware Tuka media/proxy/workspace resolution),
// while the public share page falls back to ImageProxyContext.
export const ImageProxyContext =
  createContext<ImageProxyUrlBuilder>(agentImageProxyUrl);

export const TukaAssetContext = createContext<{
  target: TukaTarget | null;
  sessionId: string | null;
  imageDimensions?: ImageDimensionsMap;
}>({ target: null, sessionId: null });

function MarkdownImage({ src, alt }: { src?: string; alt?: string }) {
  const proxyUrl = useContext(ImageProxyContext);
  const { target, sessionId, imageDimensions } = useContext(TukaAssetContext);
  const [failed, setFailed] = useState(false);
  const [viewing, setViewing] = useState(false);
  const label = alt?.trim() || "图片";
  const rawSrc = src ?? "";
  const dims = imageDimensions?.[rawSrc];
  const placeholderStyle = dims
    ? { width: dims.width, maxWidth: "100%", height: "auto", aspectRatio: `${dims.width} / ${dims.height}` }
    : undefined;
  const imgStyle = dims ? { height: "auto" } : undefined;
  const tukaResolved = useResolvedTukaImageSrc(
    target ? rawSrc : undefined,
    target,
    { sessionId, thumbnailWidth: 960 }
  );

  useEffect(() => {
    setFailed(false);
  }, [rawSrc, target?.id, sessionId]);

  const displaySrc = target ? tukaResolved.src : proxyUrl(rawSrc);
  const cannotResolve = target
    ? !tukaResolved.loading && !tukaResolved.src && tukaResolved.error
    : !displaySrc;

  if (cannotResolve) {
    return (
      <span className="agent-markdown-image-note" role="note">
        [图片无法显示：{label}]
      </span>
    );
  }
  if (failed || (target && tukaResolved.error)) {
    return (
      <a
        className="agent-markdown-image-note"
        href={/^https?:\/\//i.test(rawSrc) ? rawSrc : undefined}
        target="_blank"
        rel="noreferrer noopener"
        title="图片加载失败"
      >
        [图片加载失败：{label}]
      </a>
    );
  }
  if (!displaySrc) {
    if (placeholderStyle) {
      return <span className="agent-markdown-image" style={placeholderStyle} role="status" aria-label={`图片加载中：${label}`} />;
    }
    return (
      <span className="agent-markdown-image-note" role="status">
        [图片加载中：{label}]
      </span>
    );
  }
  return (
    <>
      <button
        type="button"
        className="agent-markdown-image-button"
        onPointerDown={(event) => {
          if (event.button === 0 && target && !isImageWithinThumbnailBucket(dims)) {
            prewarmTukaImage(rawSrc, target, { sessionId, original: true });
          }
        }}
        onClick={() => setViewing(true)}
        aria-label={`放大查看 ${label}`}
        title={label}
      >
        <img
          className="agent-markdown-image"
          src={displaySrc}
          alt={label}
          width={dims?.width}
          height={dims?.height}
          style={imgStyle}
          loading="lazy"
          decoding="async"
          referrerPolicy="no-referrer"
          onError={() => setFailed(true)}
        />
      </button>
      {viewing &&
        createPortal(
          <ImageViewer
            selection={{
              images: [{ src: target ? rawSrc : displaySrc, alt: label }],
              initialIndex: 0,
            }}
            onClose={() => setViewing(false)}
          />,
          document.body
        )}
    </>
  );
}

function safeMarkdownUrlTransform(url: string, key: string): string {
  const trimmed = url.trim();
  if (!trimmed) return "";
  if (key === "src") {
    if (
      /^https?:\/\//i.test(trimmed) ||
      /^tuka-media:\/\//i.test(trimmed) ||
      /^file:\/\//i.test(trimmed) ||
      /^[a-zA-Z]:[\\/]/.test(trimmed) ||
      /^data:image\/(?:png|jpeg|jpg|webp|gif);base64,/i.test(trimmed) ||
      trimmed.startsWith("/") ||
      !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)
    ) {
      return trimmed;
    }
    return "";
  }
  if (
    /^https?:\/\//i.test(trimmed) ||
    /^mailto:/i.test(trimmed) ||
    trimmed.startsWith("#")
  ) {
    return trimmed;
  }
  return "";
}

const MARKDOWN_REMARK_PLUGINS = [remarkGfm];

const MARKDOWN_SHARED_COMPONENTS = {
  a: ({
    node: _node,
    href,
    children,
    ...props
  }: ComponentPropsWithoutRef<"a"> & { node?: unknown }) => {
    const external = typeof href === "string" && /^https?:\/\//i.test(href);
    const fragment =
      typeof href === "string" && /^#[A-Za-z0-9_.:-]+$/.test(href);
    const safeHref = external || fragment ? href : null;
    if (!safeHref) return <span>{children}</span>;
    return (
      <a
        {...props}
        href={safeHref}
        target={external ? "_blank" : undefined}
        rel={external ? "noreferrer noopener" : undefined}
      >
        {children}
      </a>
    );
  },
  img: ({ src, alt }: { src?: string; alt?: string }) => (
    <MarkdownImage
      key={typeof src === "string" ? src : undefined}
      src={typeof src === "string" ? src : undefined}
      alt={alt}
    />
  ),
  table: ({
    node: _node,
    ...props
  }: ComponentPropsWithoutRef<"table"> & { node?: unknown }) => (
    <CopyableTable {...props} />
  ),
};

const MARKDOWN_COMPONENTS_IDLE = {
  ...MARKDOWN_SHARED_COMPONENTS,
  pre: ({
    node: _node,
    children,
    ...props
  }: ComponentPropsWithoutRef<"pre"> & { node?: unknown }) => {
    const language = codeBlockLanguage(children)?.toLowerCase();
    const source = codeBlockText(children).replace(/\n$/, "");
    if (language === "mermaid") {
      return <MermaidDiagram source={source} />;
    }
    return <CopyableCodeBlock {...props}>{children}</CopyableCodeBlock>;
  },
};

const MARKDOWN_COMPONENTS_STREAMING = {
  ...MARKDOWN_SHARED_COMPONENTS,
  pre: ({
    node: _node,
    children,
    ...props
  }: ComponentPropsWithoutRef<"pre"> & { node?: unknown }) => (
    <CopyableCodeBlock {...props}>{children}</CopyableCodeBlock>
  ),
};

export const MarkdownBlock = memo(function MarkdownBlock({
  content,
  streaming,
}: {
  content: string;
  streaming: boolean;
}) {
  const normalizedContent = useMemo(
    () => normalizeMarkdownImageDestinations(content),
    [content]
  );
  return (
    <Markdown
      remarkPlugins={MARKDOWN_REMARK_PLUGINS}
      skipHtml
      urlTransform={safeMarkdownUrlTransform}
      components={
        streaming ? MARKDOWN_COMPONENTS_STREAMING : MARKDOWN_COMPONENTS_IDLE
      }
    >
      {normalizedContent}
    </Markdown>
  );
});

let mermaidRenderSequence = 0;

export const MermaidDiagram = memo(function MermaidDiagram({
  source,
}: {
  source: string;
}) {
  const [svg, setSvg] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    let active = true;
    setSvg("");
    setError("");

    const render = async () => {
      try {
        const { default: mermaid } = await import("mermaid");
        mermaid.initialize({
          startOnLoad: false,
          securityLevel: "strict",
          suppressErrorRendering: true,
          theme: "base",
          themeVariables: {
            primaryColor: "#f3f0ff",
            primaryTextColor: "#34304a",
            primaryBorderColor: "#8a79df",
            lineColor: "#7568af",
            secondaryColor: "#eef1f8",
            tertiaryColor: "#faf9fe",
            background: "#ffffff",
            mainBkg: "#f3f0ff",
            secondBkg: "#eef1f8",
            tertiaryBkg: "#faf9fe",
            fontFamily:
              'Inter, ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif',
          },
          flowchart: { useMaxWidth: true, htmlLabels: true },
          sequence: { useMaxWidth: true },
        });
        await mermaid.parse(source);
        const id = `agent-mermaid-${++mermaidRenderSequence}`;
        const result = await mermaid.render(id, source);
        if (active) setSvg(result.svg);
      } catch (cause) {
        if (!active) return;
        const message = cause instanceof Error ? cause.message : String(cause);
        setError(message || "Mermaid 图表语法无效");
      }
    };

    void render();
    return () => {
      active = false;
    };
  }, [source]);

  if (error) {
    return (
      <div className="agent-mermaid-error" role="note">
        <div>流程图渲染失败，已显示 Mermaid 源码。</div>
        <CopyableCodeBlock>
          <code className="language-mermaid">{`${source}\n`}</code>
        </CopyableCodeBlock>
      </div>
    );
  }

  return (
    <div
      className={`agent-mermaid-diagram ${svg ? "is-ready" : "is-loading"}`}
      data-testid="agent-mermaid-diagram"
      data-mermaid-status={svg ? "ready" : "loading"}
      role="img"
      aria-label="Mermaid 流程图"
    >
      {svg ? (
        <div
          className="agent-mermaid-scroll"
          // Mermaid runs with strict security, which sanitizes diagram labels.
          dangerouslySetInnerHTML={{ __html: svg }}
        />
      ) : (
        <div className="agent-mermaid-loading" aria-label="正在渲染流程图">
          正在渲染流程图…
        </div>
      )}
    </div>
  );
});

export function codeBlockText(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") {
    return String(node);
  }
  if (Array.isArray(node)) {
    return node.map(codeBlockText).join("");
  }
  if (isValidElement<{ children?: ReactNode }>(node)) {
    return codeBlockText(node.props.children);
  }
  return "";
}

export function codeBlockLanguage(node: ReactNode): string | null {
  if (Array.isArray(node)) {
    for (const child of node) {
      const language = codeBlockLanguage(child);
      if (language) return language;
    }
    return null;
  }
  if (isValidElement<{ className?: string; children?: ReactNode }>(node)) {
    const match = node.props.className?.match(/(?:^|\s)language-([^\s]+)/);
    return match?.[1] || codeBlockLanguage(node.props.children);
  }
  return null;
}

export const CopyableCodeBlock = memo(function CopyableCodeBlock({
  children,
  ...props
}: ComponentPropsWithoutRef<"pre">) {
  const language = codeBlockLanguage(children) || "code";
  const [copied, setCopied] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  const copyTimerRef = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    },
    []
  );

  const handleCopy = async () => {
    const text = codeBlockText(children).replace(/\n$/, "");
    const succeeded = await copyTextToClipboard(text);
    setCopied(succeeded);
    setCopyFailed(!succeeded);
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = window.setTimeout(() => {
      setCopied(false);
      setCopyFailed(false);
      copyTimerRef.current = null;
    }, 1500);
  };

  return (
    <div className="agent-code-block">
      <div className="agent-code-toolbar">
        <span className="agent-code-language">{language}</span>
        <button
          type="button"
          className={`agent-code-copy-button ${copyFailed ? "is-failed" : ""}`}
          onClick={() => void handleCopy()}
          aria-label={copied ? "代码已复制" : "复制代码"}
          title={
            copyFailed ? "复制失败，请重试" : copied ? "代码已复制" : "复制代码"
          }
        >
          {copied ? (
            <CheckIcon aria-hidden="true" />
          ) : (
            <ClipboardDocumentIcon aria-hidden="true" />
          )}
        </button>
      </div>
      <pre {...props}>{children}</pre>
    </div>
  );
});

export function tableToClipboardText(table: HTMLTableElement): string {
  const rows = Array.from(table.rows);
  const header = rows[0];
  if (!header) return "";

  const formatCell = (cell: HTMLTableCellElement) =>
    cell.innerText
      .replace(/\s*\n\s*/g, " ")
      .replace(/\t/g, " ")
      .replace(/\|/g, "\\|")
      .trim();
  const formatRow = (row: HTMLTableRowElement) =>
    `| ${Array.from(row.cells).map(formatCell).join(" | ")} |`;
  const delimiter = Array.from(header.cells).map((cell) => {
    const alignment = cell.style.textAlign || cell.getAttribute("align") || "";
    if (alignment === "center") return ":---:";
    if (alignment === "right" || alignment === "end") return "---:";
    return "---";
  });

  return [
    formatRow(header),
    `| ${delimiter.join(" | ")} |`,
    ...rows.slice(1).map(formatRow),
  ].join("\n");
}

export const CopyableTable = memo(function CopyableTable({
  children,
  ...props
}: ComponentPropsWithoutRef<"table">) {
  const tableRef = useRef<HTMLTableElement>(null);
  const [copied, setCopied] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  const copyTimerRef = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    },
    []
  );

  const handleCopy = async () => {
    if (!tableRef.current) return;
    const succeeded = await copyTextToClipboard(
      tableToClipboardText(tableRef.current)
    );
    setCopied(succeeded);
    setCopyFailed(!succeeded);
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = window.setTimeout(() => {
      setCopied(false);
      setCopyFailed(false);
      copyTimerRef.current = null;
    }, 1500);
  };

  return (
    <div className="agent-markdown-table-wrap">
      <button
        type="button"
        className={`agent-table-copy-button ${copyFailed ? "is-failed" : ""}`}
        onClick={() => void handleCopy()}
        aria-label={copied ? "表格已复制" : "复制表格"}
        title={
          copyFailed ? "复制失败，请重试" : copied ? "表格已复制" : "复制表格"
        }
      >
        {copied ? (
          <CheckIcon aria-hidden="true" />
        ) : (
          <ClipboardDocumentIcon aria-hidden="true" />
        )}
      </button>
      <div className="agent-markdown-table-scroll">
        <table {...props} ref={tableRef}>
          {children}
        </table>
      </div>
    </div>
  );
});

export function assertMarkdownBlockFixtures(): void {
  const referenceBlocks = splitMarkdownBlocks(
    "使用 [参考资料][source]。\n\n[source]:\n  https://example.com"
  );
  const looseListBlocks = splitMarkdownBlocks(
    "- 第一项\n\n  延续说明\n\n- 第二项"
  );
  const markdownTableBlocks = splitMarkdownBlocks(
    "| 项目 | 状态 |\n| --- | --- |\n| Markdown 表格 | 正常 |\n\n**结论**"
  );
  const nestedListBlocks = splitMarkdownBlocks(
    "- 第一项\n\n  ```ts\n  const nested = true\n  ```"
  );
  if (
    referenceBlocks.length !== 1 ||
    looseListBlocks.length !== 1 ||
    markdownTableBlocks.length !== 2 ||
    markdownTableBlocks[0]?.kind !== "markdown" ||
    markdownTableBlocks[1]?.kind !== "markdown" ||
    nestedListBlocks.length !== 1
  ) {
    throw new Error("Agent Markdown block reconciliation invariant failed");
  }
}

if (import.meta.env?.DEV) {
  assertMarkdownBlockFixtures();
  assertToolExecutionFixtures();
  assertHostedToolStatusFixtures();
}

export const StreamingMarkdown = memo(function StreamingMarkdown({
  text,
  streaming,
}: {
  text: string;
  streaming: boolean;
}) {
  const blocks = useMemo(() => splitMarkdownBlocks(text), [text]);
  const fallbackShots = useMemo(
    () => (streaming ? [] : extractUnembeddedSubagentScreenshots(text)),
    [text, streaming]
  );
  return (
    <div className="agent-markdown">
      {blocks.map((block, index) => (
        <MarkdownBlock
          key={`markdown-${index}`}
          content={block.content}
          streaming={streaming}
        />
      ))}
      {fallbackShots.length > 0 && (
        <div className="agent-fallback-screenshots">
          {fallbackShots.map((shotPath, idx) => {
            const fileName =
              shotPath.replace(/\\/g, "/").split("/").pop() || `截图 ${idx + 1}`;
            return (
              <MarkdownImage
                key={`fallback-shot-${shotPath}-${idx}`}
                src={shotPath}
                alt={fileName}
              />
            );
          })}
        </div>
      )}
    </div>
  );
});

export const ThinkingPart = memo(function ThinkingPart({
  part,
  streaming,
}: {
  part: AgentPart;
  streaming: boolean;
}) {
  return (
    <details className="agent-thinking">
      <summary>
        <span className="agent-thinking-icon">
          <SparklesIcon aria-hidden="true" />
        </span>
        <span>{streaming ? "思考中" : "已完成思考"}</span>
        {streaming && <span className="agent-live-dot" aria-hidden="true" />}
        <ChevronDownIcon
          className="agent-thinking-chevron"
          aria-hidden="true"
        />
      </summary>
      <div className="agent-thinking-content">
        {part.text ||
          (streaming ? "正在分析…" : "已完成思考，模型未返回可展示的文本。")}
      </div>
    </details>
  );
});

export const HostedToolStatusPart = memo(function HostedToolStatusPart({
  part,
}: {
  part: AgentPart;
}) {
  const kind = hostedToolKind(part.name);
  const succeeded = hostedToolStatusSucceeded(part.status);
  const failed = hostedToolStatusFailed(part.status);
  const terminal = succeeded || failed;
  const runningIcon =
    kind === "web_search" ? (
      <GlobeAltIcon />
    ) : kind === "x_search" ? (
      <MagnifyingGlassIcon />
    ) : kind === "image_search" || kind === "image_understanding" ? (
      <PhotoIcon />
    ) : kind === "x_video_understanding" ? (
      <PhotoIcon />
    ) : kind === "file_search" ? (
      <DocumentMagnifyingGlassIcon />
    ) : kind === "code_interpreter" ? (
      <CodeBracketIcon />
    ) : kind === "image_generation" ? (
      <PhotoIcon />
    ) : kind === "computer_use" ? (
      <ComputerDesktopIcon />
    ) : kind === "mcp" ? (
      <CubeTransparentIcon />
    ) : kind === "shell" ? (
      <CommandLineIcon />
    ) : kind === "apply_patch" ? (
      <PencilSquareIcon />
    ) : (
      <WrenchScrewdriverIcon />
    );
  return (
    <div
      className={`agent-hosted-tool-status ${
        succeeded ? "is-completed" : failed ? "is-failed" : "is-running"
      }`}
      role="status"
      aria-live="polite"
    >
      <span className="agent-hosted-tool-icon" aria-hidden="true">
        {succeeded ? <CheckIcon /> : failed ? <XMarkIcon /> : runningIcon}
      </span>
      <span>{hostedToolStatusLabel(part.name, part.status)}</span>
      {!terminal && <span className="agent-live-dot" aria-hidden="true" />}
    </div>
  );
});

function formatCompactTokenCount(value: number): string {
  if (value >= 1_000_000) {
    return `${(value / 1_000_000).toFixed(2).replace(/\.?0+$/, "")}M`;
  }
  if (value >= 1000) {
    return `${(value / 1000).toFixed(1).replace(/\.0$/, "")}k`;
  }
  return `${value}`;
}

function readCompactionDetail(part: AgentPart): string | null {
  const result = asRecord(part.result);
  if (!result) return null;
  const before =
    typeof result.budgetBefore === "number" && result.budgetBefore > 0
      ? result.budgetBefore
      : null;
  const after =
    typeof result.budgetAfter === "number" && result.budgetAfter > 0
      ? result.budgetAfter
      : null;
  const eventCount =
    typeof result.eventCount === "number" && result.eventCount > 0
      ? result.eventCount
      : null;
  if (before && after) {
    return `${formatCompactTokenCount(before)} → ${formatCompactTokenCount(after)}`;
  }
  if (before) {
    return `预计 ${formatCompactTokenCount(before)}`;
  }
  if (eventCount) {
    return `${eventCount} 条历史`;
  }
  return null;
}

export const CompactionStatusBanner = memo(function CompactionStatusBanner({
  part,
  sessionRunning,
  inline = false,
}: {
  part: AgentPart;
  sessionRunning: boolean;
  inline?: boolean;
}) {
  const [expanded, setExpanded] = useState(false);
  const status = (part.status || "completed").trim().toLowerCase();
  const isCompacting = status === "compacting" && sessionRunning;
  const isStopped = status === "compacting" && !sessionRunning;
  const isFailed = status === "failed";
  const summary = part.text?.trim() || "";
  const canExpand = summary.length > 0;
  const detail = readCompactionDetail(part);

  const isIdle =
    (typeof asRecord(part.result)?.trigger === "string"
      ? (asRecord(part.result)?.trigger as string).trim().toLowerCase()
      : "") === "idle";
  const label = isCompacting
    ? "正在压缩上下文…"
    : isStopped
      ? "上下文压缩已停止"
      : isFailed
        ? "上下文压缩失败，继续使用完整上下文"
        : isIdle
          ? "空闲时已压缩上下文"
          : "已压缩上下文";
  const fullLabel = detail ? `${label} · ${detail}` : label;
  const stateClass = isCompacting
    ? "is-compacting"
    : isFailed
      ? "is-failed"
      : isStopped
        ? "is-stopped"
        : "is-completed";

  const icon = isCompacting ? (
    <ArrowPathIcon className="agent-compaction-spin" />
  ) : isStopped ? (
    <StopIcon />
  ) : isFailed ? (
    <ExclamationTriangleIcon />
  ) : (
    <CheckIcon />
  );

  const pillContent = (
    <>
      <span className="agent-compaction-icon" aria-hidden="true">
        {icon}
      </span>
      <span className="agent-compaction-label">{fullLabel}</span>
      {isCompacting && <span className="agent-live-dot" aria-hidden="true" />}
      {canExpand && (
        <span className="agent-compaction-chevron" aria-hidden="true">
          {expanded ? <ChevronDownIcon /> : <ChevronRightIcon />}
        </span>
      )}
    </>
  );

  return (
    <div
      className={`agent-compaction-notice ${inline ? "is-inline" : ""} ${stateClass}`}
      role="status"
      aria-live="polite"
    >
      <div className="agent-compaction-row">
        <span className="agent-compaction-line" aria-hidden="true" />
        {canExpand ? (
          <button
            type="button"
            className="agent-compaction-pill is-interactive"
            aria-expanded={expanded}
            onClick={() => setExpanded((open) => !open)}
          >
            {pillContent}
          </button>
        ) : (
          <div className="agent-compaction-pill">{pillContent}</div>
        )}
        <span className="agent-compaction-line" aria-hidden="true" />
      </div>
      {expanded && canExpand && (
        <div className="agent-compaction-summary">{summary}</div>
      )}
    </div>
  );
});

export const SubagentCard = memo(function SubagentCard({
  execution,
  liveSteps,
  sessionRunning,
  selected,
  onOpen,
}: {
  execution: ToolExecution;
  liveSteps: Map<number, SubagentStep> | undefined;
  sessionRunning: boolean;
  selected: boolean;
  onOpen?: (execution: ToolExecution) => void;
}) {
  const view = useMemo(
    () => buildSubagentExecutionView(execution, liveSteps, sessionRunning),
    [execution, liveSteps, sessionRunning]
  );
  const bodyPreview =
    view.status === "running"
      ? view.latestStepLabel ||
        view.taskPreview ||
        (view.isComputer ? "正在执行桌面操控…" : "正在执行浏览器操作…")
      : view.taskPreview ||
        (view.isComputer ? "桌面应用操控任务" : "浏览器自动化任务");

  const metaPills: { label: string; isShot?: boolean }[] = [];
  if (view.stepsCount !== null) {
    metaPills.push({ label: `${view.stepsCount} 步` });
  }
  if (view.totalScreenshotCount > 0) {
    metaPills.push({
      label: `${view.totalScreenshotCount} 张截图`,
      isShot: true,
    });
  }
  if (view.isComputer) {
    if (view.targetApp) metaPills.push({ label: view.targetApp });
    else if (view.platform)
      metaPills.push({ label: platformDisplayName(view.platform) });
    if (view.targetTitle) metaPills.push({ label: view.targetTitle });
  } else {
    if (view.browser)
      metaPills.push({ label: browserDisplayName(view.browser) });
    if (view.tabGroup) metaPills.push({ label: view.tabGroup });
    if (view.pageTitle) metaPills.push({ label: view.pageTitle });
    else if (view.shortUrl) metaPills.push({ label: view.shortUrl });
  }

  return (
    <button
      type="button"
      className={`agent-subagent-card is-${view.status} ${
        selected ? "is-selected" : ""
      }`}
      onClick={() => onOpen?.(execution)}
      aria-expanded={selected}
      data-testid="agent-subagent-card"
    >
      <div className="agent-subagent-card-head">
        <div className="agent-subagent-card-title-wrap">
          <span
            className={`agent-subagent-icon-badge is-${view.status}`}
            aria-hidden="true"
          >
            {view.isComputer ? <ComputerDesktopIcon /> : <GlobeAltIcon />}
          </span>
          <strong className="agent-subagent-card-title">{view.title}</strong>
        </div>
        <div className="agent-subagent-card-right">
          <span className={`agent-subagent-pill is-${view.status}`}>
            {view.status === "running" && (
              <span className="agent-live-dot" aria-hidden="true" />
            )}
            {view.status === "completed" && <CheckIcon aria-hidden="true" />}
            {view.status === "interrupted" && <StopIcon aria-hidden="true" />}
            {(view.status === "error" || view.status === "partial") && (
              <ExclamationTriangleIcon aria-hidden="true" />
            )}
            <span>{view.statusLabel}</span>
          </span>
          <span className="agent-subagent-card-cta">
            <span>{selected ? "已打开" : "详情"}</span>
            <ChevronRightIcon aria-hidden="true" />
          </span>
        </div>
      </div>
      <p className="agent-subagent-card-preview">{bodyPreview}</p>
      {metaPills.length > 0 && (
        <div className="agent-subagent-card-meta">
          {metaPills.map((pill, idx) => (
            <span
              key={`${pill.label}-${idx}`}
              className={`agent-subagent-meta-tag ${
                pill.isShot ? "is-shot" : ""
              }`}
            >
              {pill.isShot && <PhotoIcon aria-hidden="true" />}
              <span>{pill.label}</span>
            </span>
          ))}
        </div>
      )}
    </button>
  );
});

export const ToolExecutionGroup = memo(function ToolExecutionGroup({
  executions,
}: {
  executions: ToolExecution[];
}) {
  const executing = executions.some((execution) => !execution.result);
  const [expanded, setExpanded] = useState(false);
  return (
    <details
      className="agent-execution-group"
      open={expanded}
      onToggle={(event) => setExpanded(event.currentTarget.open)}
    >
      <summary className="agent-execution-summary">
        <span
          className={`agent-execution-icon ${executing ? "is-running" : ""}`}
        >
          {executing ? (
            <WrenchScrewdriverIcon aria-hidden="true" />
          ) : (
            <CheckIcon aria-hidden="true" />
          )}
        </span>
        <span>{executing ? "工具执行中" : "工具调用完成"}</span>
        {executing && <span className="agent-live-dot" aria-hidden="true" />}
        <ChevronDownIcon
          className="agent-execution-chevron"
          aria-hidden="true"
        />
      </summary>
      <div className="agent-execution-content">
        {executions.map((execution, index) => (
          <ToolExecutionItem
            execution={execution}
            executing={executing}
            key={
              execution.call?.callId ||
              execution.result?.callId ||
              `${execution.callLocation?.eventIndex ?? "result"}-${index}`
            }
          />
        ))}
      </div>
    </details>
  );
});

export const ToolExecutionItem = memo(function ToolExecutionItem({
  execution,
  executing,
}: {
  execution: ToolExecution;
  executing: boolean;
}) {
  const [expanded, setExpanded] = useState(true);
  const call = execution.call;
  const result = execution.result;
  const args = formatStructured(call?.args);
  const output = formatStructured(result?.result);
  const name = call?.name || result?.name || "工具";
  return (
    <details
      className="agent-execution-tool"
      open={expanded}
      onToggle={(event) => setExpanded(event.currentTarget.open)}
    >
      <summary>
        <WrenchScrewdriverIcon aria-hidden="true" />
        <span>调用工具</span>
        <strong>{name}</strong>
        <ChevronDownIcon aria-hidden="true" />
      </summary>
      <div className="agent-execution-tool-body">
        {call && (
          <section>
            <span>参数</span>
            <pre>{args || "无参数"}</pre>
          </section>
        )}
        <section>
          <span>结果</span>
          <pre>
            {result
              ? output || "无可展示结果"
              : executing
              ? "等待工具返回…"
              : "未返回可展示结果"}
          </pre>
        </section>
      </div>
    </details>
  );
});

export const IMAGE_VIEWER_MIN_SCALE = 0.5;
export const IMAGE_VIEWER_MAX_SCALE = 4;
export const IMAGE_VIEWER_SCALE_STEP = 0.25;
const IMAGE_VIEWER_PAN_CLICK_THRESHOLD = 6;
const useIsomorphicLayoutEffect =
  typeof window !== "undefined" ? useLayoutEffect : useEffect;

/**
 * Returns adjacent neighbor indices `[next, prev]` in lightbox prefetch order
 * (forward navigation first, matching desktop's `prefetch_neighbors`).
 */
export function lightboxNeighborIndices(currentIndex: number, total: number): number[] {
  if (total <= 1 || currentIndex < 0 || currentIndex >= total) return [];
  const neighbors: number[] = [];
  if (currentIndex + 1 < total) neighbors.push(currentIndex + 1);
  if (currentIndex > 0) neighbors.push(currentIndex - 1);
  return neighbors;
}

type DisplayedViewerImage = {
  itemKey: string;
  src: string;
  alt: string;
  dims?: ImageDimension;
};

function ImageViewerImage({
  itemKey,
  image,
  target,
  sessionId,
  dims,
  transform,
  onSettled,
}: {
  itemKey: string;
  image: ViewedImageSelection["images"][number];
  target: TukaTarget | null;
  sessionId: string | null;
  dims?: ImageDimension;
  transform: string;
  onSettled?: (settledKey: string) => void;
}) {
  const reuseThumbnail = isImageWithinThumbnailBucket(dims);
  const { src, error } = useResolvedTukaImageSrc(image.src, target, {
    sessionId,
    thumbnailWidth: 960,
    original: !reuseThumbnail,
  });
  const [displayed, setDisplayed] = useState<DisplayedViewerImage | null>(null);
  const [failedKey, setFailedKey] = useState<string | null>(null);
  const [showSpinner, setShowSpinner] = useState(false);
  const pendingImgRef = useRef<HTMLImageElement | null>(null);
  const activeKeyRef = useRef(itemKey);
  activeKeyRef.current = itemKey;

  const failed = Boolean(error || failedKey === itemKey);
  const currentDisplayed =
    !failed &&
    displayed !== null &&
    displayed.itemKey === itemKey &&
    displayed.src === src;
  const holdImage = !failed && !currentDisplayed ? displayed : null;

  const applyDisplayed = useCallback(
    (commitKey: string, commitSrc: string, commitAlt: string, commitDims?: ImageDimension) => {
      if (activeKeyRef.current !== commitKey) return;
      markImageUrlDecoded(commitSrc);
      setFailedKey((prev) => (prev === commitKey ? null : prev));
      setDisplayed((prev) =>
        prev && prev.itemKey === commitKey && prev.src === commitSrc
          ? prev
          : { itemKey: commitKey, src: commitSrc, alt: commitAlt, dims: commitDims }
      );
    },
    []
  );

  const commitReady = useCallback(
    (
      imgEl: HTMLImageElement | null,
      commitKey: string,
      commitSrc: string,
      commitAlt: string,
      commitDims?: ImageDimension
    ) => {
      if (isImageUrlDecoded(commitSrc)) {
        applyDisplayed(commitKey, commitSrc, commitAlt, commitDims);
        return;
      }
      if (imgEl && typeof imgEl.decode === "function") {
        imgEl.decode().then(
          () => applyDisplayed(commitKey, commitSrc, commitAlt, commitDims),
          () => applyDisplayed(commitKey, commitSrc, commitAlt, commitDims)
        );
      } else {
        applyDisplayed(commitKey, commitSrc, commitAlt, commitDims);
      }
    },
    [applyDisplayed]
  );

  // If the browser already has the target image loaded/decoded in cache, promote it
  // before paint (or right after decode) so switching never flashes the dark backdrop.
  useIsomorphicLayoutEffect(() => {
    if (currentDisplayed || failed || !src) return;
    const imgEl = pendingImgRef.current;
    if (imgEl && imgEl.complete && imgEl.naturalWidth > 0) {
      commitReady(imgEl, itemKey, src, image.alt, dims);
    }
  }, [currentDisplayed, failed, src, itemKey, image.alt, dims, commitReady]);

  useEffect(() => {
    setShowSpinner(false);
    if (currentDisplayed || failed) return;
    const timer = window.setTimeout(() => setShowSpinner(true), 200);
    return () => window.clearTimeout(timer);
  }, [itemKey, currentDisplayed, failed]);

  useEffect(() => {
    if (currentDisplayed || failed) {
      onSettled?.(itemKey);
    }
  }, [currentDisplayed, failed, itemKey, onSettled]);

  const visibleImage = currentDisplayed ? displayed : holdImage;

  return (
    <>
      {visibleImage && !failed && (
        <img
          className="agent-image-viewer-image"
          src={visibleImage.src}
          alt={visibleImage.alt}
          width={visibleImage.dims?.width}
          height={visibleImage.dims?.height}
          draggable={false}
          style={{
            transform: currentDisplayed ? transform : "translate3d(0px, 0px, 0) scale(1)",
            height: visibleImage.dims ? "auto" : undefined,
            aspectRatio: visibleImage.dims
              ? `${visibleImage.dims.width} / ${visibleImage.dims.height}`
              : undefined,
          }}
        />
      )}
      {!currentDisplayed && !failed && src && (
        <img
          key={itemKey}
          ref={pendingImgRef}
          className="agent-image-viewer-image is-pending"
          src={src}
          alt=""
          aria-hidden="true"
          decoding="async"
          draggable={false}
          onLoad={(event) => {
            commitReady(event.currentTarget, itemKey, src, image.alt, dims);
          }}
          onError={() => {
            if (activeKeyRef.current === itemKey) {
              setFailedKey(itemKey);
            }
          }}
        />
      )}
      {failed && <span className="agent-image-viewer-status" role="status">图片加载失败</span>}
      {!currentDisplayed && !failed && showSpinner && (
        <span
          className={`agent-image-viewer-spinner ${holdImage ? "is-corner" : ""}`}
          role="status"
          aria-label="正在加载原图"
        />
      )}
    </>
  );
}

export function ImageViewer({
  selection,
  onClose,
}: {
  selection: ViewedImageSelection;
  onClose: () => void;
}) {
  const [imageIndex, setImageIndex] = useState(() =>
    Math.min(
      Math.max(selection.initialIndex, 0),
      Math.max(selection.images.length - 1, 0)
    )
  );
  const [scale, setScale] = useState(1);
  const [offset, setOffset] = useState({ x: 0, y: 0 });
  const [dragging, setDragging] = useState(false);
  const [settledKey, setSettledKey] = useState<string | null>(null);
  const closeButtonRef = useRef<HTMLButtonElement | null>(null);
  const dialogRef = useRef<HTMLDivElement | null>(null);
  const dragRef = useRef({ pointerId: -1, x: 0, y: 0, originX: 0, originY: 0 });
  const suppressStageClickRef = useRef(false);
  const { target: viewerTarget, sessionId: viewerSessionId, imageDimensions } =
    useContext(TukaAssetContext);
  const image = selection.images[imageIndex] ?? selection.images[0];
  const hasPrevious = imageIndex > 0;
  const hasNext = imageIndex < selection.images.length - 1;
  const currentItemKey = image
    ? JSON.stringify([viewerTarget?.id, viewerSessionId, imageIndex, image.src])
    : "";

  const updateScale = useCallback(
    (next: number | ((current: number) => number)) => {
      setScale((current) => {
        const requested = typeof next === "function" ? next(current) : next;
        const clamped = Math.min(
          IMAGE_VIEWER_MAX_SCALE,
          Math.max(IMAGE_VIEWER_MIN_SCALE, requested)
        );
        if (clamped <= 1) setOffset({ x: 0, y: 0 });
        return clamped;
      });
    },
    []
  );

  const resetView = useCallback(() => {
    setScale(1);
    setOffset({ x: 0, y: 0 });
  }, []);

  const showPrevious = useCallback(() => {
    setImageIndex((current) => Math.max(0, current - 1));
    setScale(1);
    setOffset({ x: 0, y: 0 });
  }, []);

  const showNext = useCallback(() => {
    setImageIndex((current) =>
      Math.min(selection.images.length - 1, current + 1)
    );
    setScale(1);
    setOffset({ x: 0, y: 0 });
  }, [selection.images.length]);

  useEffect(() => {
    resetView();
  }, [imageIndex, resetView]);

  // Once the current lightbox image has settled, prewarm & predecode `[next, prev]`
  // so flipping images switches immediately without blanking to the dark backdrop.
  useEffect(() => {
    if (!currentItemKey || settledKey !== currentItemKey) return;
    for (const neighborIdx of lightboxNeighborIndices(imageIndex, selection.images.length)) {
      const neighbor = selection.images[neighborIdx];
      if (!neighbor?.src) continue;
      const neighborDims = imageDimensions?.[neighbor.src];
      const neighborReuseThumb = isImageWithinThumbnailBucket(neighborDims);
      if (viewerTarget) {
        prewarmTukaImage(neighbor.src, viewerTarget, {
          sessionId: viewerSessionId,
          original: !neighborReuseThumb,
        });
      } else {
        predecodeImageUrl(neighbor.src);
      }
    }
  }, [
    currentItemKey,
    settledKey,
    imageIndex,
    selection.images,
    imageDimensions,
    viewerTarget,
    viewerSessionId,
  ]);

  useEffect(() => {
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    requestAnimationFrame(() => closeButtonRef.current?.focus());
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
        return;
      }
      if (event.key === "ArrowLeft" && hasPrevious) {
        event.preventDefault();
        showPrevious();
        return;
      }
      if (event.key === "ArrowRight" && hasNext) {
        event.preventDefault();
        showNext();
        return;
      }
      if (event.key === "+" || event.key === "=") {
        event.preventDefault();
        updateScale((current) => current + IMAGE_VIEWER_SCALE_STEP);
        return;
      }
      if (event.key === "-") {
        event.preventDefault();
        updateScale((current) => current - IMAGE_VIEWER_SCALE_STEP);
        return;
      }
      if (event.key === "0") {
        event.preventDefault();
        resetView();
        return;
      }
      if (event.key !== "Tab") return;
      const dialog = dialogRef.current;
      if (!dialog) return;
      const focusable = Array.from(
        dialog.querySelectorAll<HTMLButtonElement>("button:not([disabled])")
      );
      if (focusable.length === 0) return;
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.body.style.overflow = previousOverflow;
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [
    hasNext,
    hasPrevious,
    onClose,
    resetView,
    showNext,
    showPrevious,
    updateScale,
  ]);

  const handleWheel = (event: ReactWheelEvent<HTMLDivElement>) => {
    event.preventDefault();
    updateScale(
      (current) =>
        current +
        (event.deltaY < 0 ? IMAGE_VIEWER_SCALE_STEP : -IMAGE_VIEWER_SCALE_STEP)
    );
  };

  const handlePointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    event.currentTarget.setPointerCapture(event.pointerId);
    dragRef.current = {
      pointerId: event.pointerId,
      x: event.clientX,
      y: event.clientY,
      originX: offset.x,
      originY: offset.y,
    };
    suppressStageClickRef.current = event.target !== event.currentTarget;
    setDragging(scale > 1);
  };

  const handlePointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (dragRef.current.pointerId !== event.pointerId) return;
    const deltaX = event.clientX - dragRef.current.x;
    const deltaY = event.clientY - dragRef.current.y;
    if (
      Math.abs(deltaX) >= IMAGE_VIEWER_PAN_CLICK_THRESHOLD ||
      Math.abs(deltaY) >= IMAGE_VIEWER_PAN_CLICK_THRESHOLD
    ) {
      suppressStageClickRef.current = true;
    }
    if (scale <= 1) return;
    setOffset({
      x: dragRef.current.originX + deltaX,
      y: dragRef.current.originY + deltaY,
    });
  };

  const stopDragging = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (dragRef.current.pointerId !== event.pointerId) return;
    if (event.type !== "pointercancel" && scale <= 1) {
      const deltaX = event.clientX - dragRef.current.x;
      const deltaY = event.clientY - dragRef.current.y;
      if (Math.abs(deltaX) >= 56 && Math.abs(deltaX) > Math.abs(deltaY)) {
        suppressStageClickRef.current = true;
        if (deltaX > 0 && hasPrevious) showPrevious();
        if (deltaX < 0 && hasNext) showNext();
      }
    }
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    dragRef.current.pointerId = -1;
    setDragging(false);
  };

  if (!image) return null;

  return (
    <div
      ref={dialogRef}
      className="agent-image-viewer"
      role="dialog"
      aria-modal="true"
      aria-label={`查看图片：${image.alt}`}
      data-testid="agent-image-viewer"
    >
      <div className="agent-image-viewer-toolbar">
        <span className="agent-image-viewer-name">
          {image.alt}
          {selection.images.length > 1 && (
            <span className="agent-image-viewer-position">
              {imageIndex + 1} / {selection.images.length}
            </span>
          )}
        </span>
        <div className="agent-image-viewer-controls" aria-label="图片缩放控制">
          <button
            type="button"
            onClick={() =>
              updateScale((current) => current - IMAGE_VIEWER_SCALE_STEP)
            }
            disabled={scale <= IMAGE_VIEWER_MIN_SCALE}
            aria-label="缩小图片"
            title="缩小（-）"
          >
            <MinusIcon aria-hidden="true" />
          </button>
          <button
            type="button"
            className="agent-image-viewer-scale"
            onClick={resetView}
            aria-label={`恢复原始视图，当前缩放 ${Math.round(scale * 100)}%`}
            title="恢复原始视图（0）"
          >
            {Math.round(scale * 100)}%
          </button>
          <button
            type="button"
            onClick={() =>
              updateScale((current) => current + IMAGE_VIEWER_SCALE_STEP)
            }
            disabled={scale >= IMAGE_VIEWER_MAX_SCALE}
            aria-label="放大图片"
            title="放大（+）"
          >
            <PlusIcon aria-hidden="true" />
          </button>
          <button
            ref={closeButtonRef}
            type="button"
            className="agent-image-viewer-close"
            onClick={onClose}
            aria-label="关闭图片查看器"
            title="关闭（Esc）"
          >
            <XMarkIcon aria-hidden="true" />
          </button>
        </div>
      </div>
      {selection.images.length > 1 && (
        <>
          <button
            type="button"
            className="agent-image-viewer-nav is-previous"
            onClick={showPrevious}
            disabled={!hasPrevious}
            aria-label="上一张图片"
            title="上一张（←）"
          >
            <ChevronLeftIcon aria-hidden="true" />
          </button>
          <button
            type="button"
            className="agent-image-viewer-nav is-next"
            onClick={showNext}
            disabled={!hasNext}
            aria-label="下一张图片"
            title="下一张（→）"
          >
            <ChevronRightIcon aria-hidden="true" />
          </button>
        </>
      )}
      <div
        className={`agent-image-viewer-stage ${scale > 1 ? "is-zoomed" : ""} ${
          dragging ? "is-dragging" : ""
        }`}
        onClick={(event) => {
          if (suppressStageClickRef.current) {
            suppressStageClickRef.current = false;
            return;
          }
          if (event.target === event.currentTarget) onClose();
        }}
        onDoubleClick={() => (scale === 1 ? updateScale(2) : resetView())}
        onWheel={handleWheel}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={stopDragging}
        onPointerCancel={stopDragging}
        aria-label="图片查看区域，可使用滚轮缩放，放大后拖动"
      >
        <ImageViewerImage
          itemKey={currentItemKey}
          image={image}
          target={viewerTarget}
          sessionId={viewerSessionId}
          dims={imageDimensions?.[image.src]}
          transform={`translate3d(${offset.x}px, ${offset.y}px, 0) scale(${scale})`}
          onSettled={setSettledKey}
        />
      </div>
      <p className="agent-image-viewer-hint">
        {selection.images.length > 1 && "左右滑动或方向键切换 · "}
        滚轮或按钮缩放 · 放大后拖动 · 双击缩放 · Esc 关闭
      </p>
    </div>
  );
}

export const EventMessage = memo(function EventMessage({
  event,
  eventIndex,
  toolExecutions,
  isLastUser = false,
  onRollback,
  onImageOpen,
  subagentSteps,
  sessionRunning = false,
  selectedSubagent = null,
  onOpenSubagent,
}: {
  event: AgentEvent;
  eventIndex: number;
  toolExecutions: ToolExecutionIndex;
  isLastUser?: boolean;
  onRollback?: (event: AgentEvent) => void;
  onImageOpen: (images: ViewedImage[], initialIndex: number) => void;
  subagentSteps?: Map<string, Map<number, SubagentStep>>;
  sessionRunning?: boolean;
  selectedSubagent?: SelectedSubagentRef | null;
  onOpenSubagent?: (execution: ToolExecution) => void;
}) {
  const [copied, setCopied] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  const copyTimerRef = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    },
    []
  );

  const rawText = eventText(event).trim();
  const workCommand = isUserEvent(event) ? parseWorkCommand(rawText) : null;
  const copyableText = workCommand ? [workCommand.label, workCommand.body].filter(Boolean).join("\n") : rawText;

  const handleCopy = async () => {
    if (!copyableText) return;
    const succeeded = await copyTextToClipboard(copyableText);
    setCopied(succeeded);
    setCopyFailed(!succeeded);
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = window.setTimeout(() => {
      setCopied(false);
      setCopyFailed(false);
      copyTimerRef.current = null;
    }, 1500);
  };

  const { target: activeTukaTarget, sessionId: activeAssetSessionId } =
    useContext(TukaAssetContext);
  const userEvent = isUserEvent(event);
  if (userEvent) {
    const userImages = viewedImagesFromEvent(event);
    const textParts = event.parts.filter(
      (part) => part.type === "text" && Boolean(part.text)
    );
    const userFiles = event.parts.filter(
      (part) => part.type === "file" && Boolean(part.url)
    );
    return (
      <article
        className="agent-message is-user"
        aria-label="你的消息"
        data-last-user-message={isLastUser ? "true" : undefined}
      >
        <div className="agent-user-content">
          {userImages.length > 0 && (
            <div className="agent-user-images" aria-label="提问图片">
              {userImages.map((image, index) => (
                <button
                  key={`${event.id}-image-${index}`}
                  type="button"
                  className="agent-user-image-button"
                  onClick={() => onImageOpen(userImages, index)}
                  aria-label={`放大查看 ${image.alt}`}
                  title="点击放大查看"
                >
                  <TukaAssetImage
                    className="agent-user-image"
                    rawSource={image.src}
                    target={activeTukaTarget}
                    sessionId={activeAssetSessionId}
                    thumbnailWidth={480}
                    alt={image.alt}
                  />
                </button>
              ))}
            </div>
          )}
          {userFiles.length > 0 && (
            <div className="agent-user-files" aria-label="提问文件">
              {userFiles.map((file, index) =>
                activeTukaTarget ? (
                  <button
                    key={`${event.id}-file-${index}`}
                    type="button"
                    className="agent-user-file"
                    onClick={() =>
                      void downloadTukaAttachment(
                        activeTukaTarget,
                        file.url || "",
                        file.name || "文件",
                        activeAssetSessionId
                      )
                    }
                    title={`下载/打开 ${file.name || "文件"}`}
                  >
                    <PaperClipIcon aria-hidden="true" />
                    <span>{file.name || "文件"}</span>
                  </button>
                ) : (
                  <a
                    key={`${event.id}-file-${index}`}
                    className="agent-user-file"
                    href={file.url}
                    target="_blank"
                    rel="noreferrer"
                    title={`打开 ${file.name || "文件"}`}
                  >
                    <PaperClipIcon aria-hidden="true" />
                    <span>{file.name || "文件"}</span>
                  </a>
                )
              )}
            </div>
          )}
          {textParts.length > 0 && (
            <div className="agent-user-bubble">
              {workCommand ? <>
                <span className="agent-work-badge agent-work-command">{workCommand.label}</span>
                {workCommand.body && <div>{workCommand.body}</div>}
              </> : textParts.map((part, index) => (
                <span key={`${event.id}-text-${index}`}>{part.text}</span>
              ))}
            </div>
          )}
          {(copyableText || onRollback) && (
            <div className="agent-message-tools">
              {copyableText && (
                <button
                  type="button"
                  className={`agent-copy-button ${copyFailed ? "is-failed" : ""}`}
                  onClick={() => void handleCopy()}
                  aria-label="复制提问内容"
                  title={copyFailed ? "复制失败，请重试" : "复制提问内容"}
                >
                  {copied ? (
                    <CheckIcon aria-hidden="true" />
                  ) : (
                    <ClipboardDocumentIcon aria-hidden="true" />
                  )}
                  <span>
                    {copied ? "已复制" : copyFailed ? "复制失败" : "复制"}
                  </span>
                </button>
              )}
              {onRollback && (
                <button
                  type="button"
                  className="agent-copy-button"
                  onClick={() => onRollback(event)}
                  aria-label="回滚并编辑"
                  title="回滚并编辑"
                >
                  <PencilSquareIcon aria-hidden="true" />
                  <span>编辑</span>
                </button>
              )}
            </div>
          )}
        </div>
      </article>
    );
  }

  const parsedUsage = parseUsage(event);
  const usageLabel = formatUsageTokens(parsedUsage);
  const eventCacheAnomalies = parsedUsage?.cacheAnomalies;
  const renderedParts: ReactNode[] = [];
  let partIndex = 0;
  while (partIndex < event.parts.length) {
    const part = event.parts[partIndex];
    const key = `${event.id}-${part.type}-${part.callId || partIndex}`;
    if (part.type === "thinking") {
      renderedParts.push(
        <ThinkingPart key={key} part={part} streaming={event.partial} />
      );
      partIndex += 1;
      continue;
    }
    if (part.type === "hosted_tool_status") {
      renderedParts.push(<HostedToolStatusPart key={key} part={part} />);
      partIndex += 1;
      continue;
    }
    if (part.type === "tool_call" || part.type === "tool_result") {
      const executions: ToolExecution[] = [];
      const groupStart = partIndex;
      while (partIndex < event.parts.length) {
        const toolPart = event.parts[partIndex];
        if (toolPart.type !== "tool_call" && toolPart.type !== "tool_result") {
          break;
        }
        const locationKey = toolPartLocationKey({ eventIndex, partIndex });
        if (toolPart.type === "tool_call") {
          const execution = toolExecutions.byCallLocation.get(locationKey);
          if (execution) executions.push(execution);
        } else if (!toolExecutions.matchedResultLocations.has(locationKey)) {
          const execution = toolExecutions.unmatchedResults.get(locationKey);
          if (execution) executions.push(execution);
        }
        partIndex += 1;
      }
      if (executions.length > 0) {
        let regularBatch: ToolExecution[] = [];
        let batchIdx = 0;
        const flushRegular = () => {
          if (regularBatch.length === 0) return;
          renderedParts.push(
            <ToolExecutionGroup
              key={`${event.id}-tool-group-${groupStart}-${batchIdx++}`}
              executions={regularBatch}
            />
          );
          regularBatch = [];
        };
        for (const execution of executions) {
          const toolName = execution.call?.name || execution.result?.name;
          if (isSubagentToolName(toolName)) {
            flushRegular();
            const invId = execution.invocationId || "";
            const callId = execution.call?.callId || execution.result?.callId || "";
            const liveSteps =
              subagentSteps && activeAssetSessionId && invId && callId
                ? subagentSteps.get(
                    subagentProgressKey(activeAssetSessionId, invId, callId)
                  )
                : undefined;
            const isSelected = Boolean(
              selectedSubagent &&
                ((execution.callLocation &&
                  selectedSubagent.callLocation &&
                  execution.callLocation.eventIndex ===
                    selectedSubagent.callLocation.eventIndex &&
                  execution.callLocation.partIndex ===
                    selectedSubagent.callLocation.partIndex) ||
                  (callId &&
                    selectedSubagent.callId === callId &&
                    selectedSubagent.invocationId === execution.invocationId))
            );
            renderedParts.push(
              <SubagentCard
                key={`${event.id}-subagent-${callId || groupStart}-${batchIdx++}`}
                execution={execution}
                liveSteps={liveSteps}
                sessionRunning={sessionRunning}
                selected={isSelected}
                onOpen={onOpenSubagent}
              />
            );
          } else {
            regularBatch.push(execution);
          }
        }
        flushRegular();
      }
      continue;
    }
    if (part.type === "image" && part.url) {
      const alt = part.name || "图片";
      renderedParts.push(
        <button
          key={key}
          type="button"
          className="agent-markdown-image-button"
          onClick={() => onImageOpen([{ src: part.url || "", alt }], 0)}
          aria-label={`放大查看 ${alt}`}
          title={alt}
        >
          <TukaAssetImage
            className="agent-markdown-image"
            rawSource={part.url}
            target={activeTukaTarget}
            sessionId={activeAssetSessionId}
            thumbnailWidth={960}
            alt={alt}
          />
        </button>
      );
      partIndex += 1;
      continue;
    }
    if (part.text) {
      renderedParts.push(
        <StreamingMarkdown
          key={key}
          text={part.text}
          streaming={event.partial}
        />
      );
    }
    partIndex += 1;
  }

  if (
    renderedParts.length === 0 &&
    event.error == null &&
    !usageLabel &&
    !copyableText &&
    !(event.partial && event.parts.length === 0)
  ) {
    return null;
  }

  return (
    <article className="agent-message is-assistant" aria-label="AI 助手回复">
      <div className="agent-avatar" aria-hidden="true">
        <img src="/tuka.svg" alt="" className="agent-avatar-img" />
      </div>
      <div className="agent-response">
        {renderedParts}
        {event.partial && event.parts.length === 0 && (
          <div className="agent-typing" aria-label="AI 正在回复">
            <span />
            <span />
            <span />
          </div>
        )}
        {event.error !== undefined && event.error !== null && (
          <div className="agent-inline-error">
            <ExclamationTriangleIcon aria-hidden="true" />
            <span>{formatAgentError(event.error)}</span>
          </div>
        )}
        {!event.partial && (copyableText || usageLabel || Boolean(eventCacheAnomalies?.length)) && (
          <div className="agent-message-tools">
            {copyableText && (
              <button
                type="button"
                className={`agent-copy-button ${copyFailed ? "is-failed" : ""}`}
                onClick={() => void handleCopy()}
                aria-label="复制回复内容"
                title={copyFailed ? "复制失败，请重试" : "复制回复内容"}
              >
                {copied ? (
                  <CheckIcon aria-hidden="true" />
                ) : (
                  <ClipboardDocumentIcon aria-hidden="true" />
                )}
                <span>
                  {copied ? "已复制" : copyFailed ? "复制失败" : "复制"}
                </span>
              </button>
            )}
            {usageLabel && (
              <span className="agent-usage-label">{usageLabel}</span>
            )}
            <CacheAnomalyBadge anomalies={eventCacheAnomalies} />
          </div>
        )}
      </div>
    </article>
  );
});

function useCopyFeedback(text: string) {
  const [copied, setCopied] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
    },
    []
  );

  const handleCopy = useCallback(async () => {
    if (!text) return;
    const succeeded = await copyTextToClipboard(text);
    setCopied(succeeded);
    setCopyFailed(!succeeded);
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
    }
    timerRef.current = window.setTimeout(() => {
      setCopied(false);
      setCopyFailed(false);
      timerRef.current = null;
    }, 1500);
  }, [text]);

  return { copied, copyFailed, handleCopy };
}

const CompactThinkingStep = memo(function CompactThinkingStep({
  step,
}: {
  step: Extract<ActivityStep, { kind: "thinking" }>;
}) {
  const charCount = step.text?.length ?? 0;
  const label = step.streaming
    ? "思考分析中…"
    : charCount > 0
    ? `思考过程 · ${charCount} 字`
    : "思考过程";
  return (
    <details className="agent-activity-step is-thinking">
      <summary className="agent-activity-step-summary">
        <span className="agent-activity-step-icon">
          <SparklesIcon aria-hidden="true" />
        </span>
        <span className="agent-activity-step-label">{label}</span>
        {step.streaming && <span className="agent-live-dot" aria-hidden="true" />}
        <ChevronRightIcon
          className="agent-activity-step-chevron"
          aria-hidden="true"
        />
      </summary>
      <div className="agent-activity-thinking-body">
        {step.text ||
          (step.streaming
            ? "正在分析…"
            : "已完成思考，模型未返回可展示的文本。")}
      </div>
    </details>
  );
});

const CompactToolCallStep = memo(function CompactToolCallStep({
  execution,
  running,
}: {
  execution: ToolExecution;
  running: boolean;
}) {
  const rawName = execution.call?.name || execution.result?.name || "工具";
  const label = activityToolLabel(rawName);
  const preview = useMemo(() => toolCallPreview(execution, 72), [execution]);
  const completed = execution.result !== null;
  const interrupted = useMemo(
    () => toolExecutionIsInterrupted(execution),
    [execution]
  );
  const hasError = useMemo(() => toolExecutionHasError(execution), [execution]);
  const inProgress = !completed && running;
  const args = useMemo(
    () => formatStructured(execution.call?.args),
    [execution.call?.args]
  );
  const output = useMemo(
    () => formatStructured(execution.result?.result),
    [execution.result?.result]
  );

  return (
    <details className="agent-activity-step is-tool">
      <summary className="agent-activity-step-summary">
        <span
          className={`agent-activity-step-icon ${
            inProgress
              ? "is-running"
              : hasError
              ? "is-error"
              : interrupted || !completed
              ? "is-stopped"
              : "is-done"
          }`}
        >
          {inProgress ? (
            <WrenchScrewdriverIcon aria-hidden="true" />
          ) : hasError ? (
            <XMarkIcon aria-hidden="true" />
          ) : interrupted || !completed ? (
            <StopIcon aria-hidden="true" />
          ) : (
            <CheckIcon aria-hidden="true" />
          )}
        </span>
        <span className="agent-activity-step-label">{label}</span>
        {preview && (
          <code className="agent-activity-step-preview">{preview}</code>
        )}
        {inProgress && <span className="agent-live-dot" aria-hidden="true" />}
        <ChevronRightIcon
          className="agent-activity-step-chevron"
          aria-hidden="true"
        />
      </summary>
      <div className="agent-execution-tool-body agent-activity-tool-body">
        {rawName !== label && rawName !== "read_artifact" && (
          <div className="agent-activity-raw-name">{rawName}</div>
        )}
        {execution.call && (
          <section>
            <span>参数</span>
            <pre>{args || "无参数"}</pre>
          </section>
        )}
        <section>
          <span>结果</span>
          <pre>
            {execution.result
              ? output || "无可展示结果"
              : inProgress
              ? "等待工具返回…"
              : "未返回可展示结果"}
          </pre>
        </section>
      </div>
    </details>
  );
});

const ActivitySegmentView = memo(function ActivitySegmentView({
  segment,
  sessionRunning,
  inTailAssistantBlock,
  subagentSteps,
  selectedSubagent,
  onOpenSubagent,
}: {
  segment: Extract<AssistantSegment, { kind: "activity" }>;
  sessionRunning: boolean;
  inTailAssistantBlock: boolean;
  subagentSteps?: Map<string, Map<number, SubagentStep>>;
  selectedSubagent?: SelectedSubagentRef | null;
  onOpenSubagent?: (execution: ToolExecution) => void;
}) {
  const { sessionId: activeAssetSessionId } = useContext(TukaAssetContext);
  const [expanded, setExpanded] = useState(false);
  const { canHavePendingWork, isTailActive } =
    resolveActivitySegmentRunningState(
      segment,
      inTailAssistantBlock,
      sessionRunning
    );

  const renderSubagent = (execution: ToolExecution, key: string) => {
    const invId = execution.invocationId || "";
    const callId = execution.call?.callId || execution.result?.callId || "";
    const liveSteps =
      subagentSteps && activeAssetSessionId && invId && callId
        ? subagentSteps.get(
            subagentProgressKey(activeAssetSessionId, invId, callId)
          )
        : undefined;
    const isSelected = Boolean(
      selectedSubagent &&
        ((execution.callLocation &&
          selectedSubagent.callLocation &&
          execution.callLocation.eventIndex ===
            selectedSubagent.callLocation.eventIndex &&
          execution.callLocation.partIndex ===
            selectedSubagent.callLocation.partIndex) ||
          (callId &&
            selectedSubagent.callId === callId &&
            selectedSubagent.invocationId === execution.invocationId))
    );
    return (
      <SubagentCard
        key={key}
        execution={execution}
        liveSteps={liveSteps}
        sessionRunning={canHavePendingWork}
        selected={isSelected}
        onOpen={onOpenSubagent}
      />
    );
  };

  const allSubagents =
    segment.steps.length > 0 &&
    segment.steps.every(
      (step) =>
        step.kind === "tool_call" &&
        isSubagentToolName(
          step.execution.call?.name || step.execution.result?.name
        )
    );

  if (allSubagents) {
    return (
      <div className="agent-subagent-stack">
        {segment.steps.map((step) =>
          step.kind === "tool_call"
            ? renderSubagent(step.execution, step.key)
            : null
        )}
      </div>
    );
  }

  const summary = useMemo(
    () => summarizeActivity(segment.steps, canHavePendingWork),
    [segment.steps, canHavePendingWork]
  );
  const isActive = summary.activeTitle !== null || isTailActive;
  const primaryTitle =
    summary.activeTitle ??
    (isTailActive ? "正在处理…" : summary.description || "执行过程");
  const collapsedSubagents = useMemo(
    () =>
      segment.steps.filter(
        (step): step is Extract<ActivityStep, { kind: "tool_call" }> =>
          step.kind === "tool_call" &&
          isSubagentToolName(
            step.execution.call?.name || step.execution.result?.name
          ) &&
          !toolExecutionHasError(step.execution)
      ),
    [segment.steps]
  );

  return (
    <div className="agent-activity-wrap">
      <div
        className={`agent-activity-group ${expanded ? "is-open" : ""} ${
          isActive ? "is-active" : ""
        }`}
      >
        <button
          type="button"
          className="agent-activity-summary"
          aria-expanded={expanded}
          onClick={() => setExpanded((open) => !open)}
        >
          <span
            className={`agent-activity-icon ${isActive ? "is-running" : "is-done"}`}
            aria-hidden="true"
          >
            {isActive ? <WrenchScrewdriverIcon /> : <CheckIcon />}
          </span>
          <span className="agent-activity-title">{primaryTitle}</span>
          {isActive && summary.toolCallCount > 1 && (
            <span className="agent-activity-count">
              共 {summary.toolCallCount} 步
            </span>
          )}
          {isActive && <span className="agent-live-dot" aria-hidden="true" />}
          {summary.stopped > 0 && (
            <span className="agent-activity-badge is-stopped">
              {summary.stopped} 停止
            </span>
          )}
          <ChevronRightIcon
            className="agent-activity-chevron"
            aria-hidden="true"
          />
        </button>

        {expanded && (
          <div className="agent-activity-details">
            {segment.steps.map((step) => {
              if (step.kind === "thinking") {
                return <CompactThinkingStep key={step.key} step={step} />;
              }
              if (step.kind === "hosted_tool") {
                return <HostedToolStatusPart key={step.key} part={step.part} />;
              }
              const toolName =
                step.execution.call?.name || step.execution.result?.name;
              if (isSubagentToolName(toolName)) {
                return renderSubagent(step.execution, step.key);
              }
              return (
                <CompactToolCallStep
                  key={step.key}
                  execution={step.execution}
                  running={canHavePendingWork}
                />
              );
            })}
          </div>
        )}
      </div>

      {!expanded && collapsedSubagents.length > 0 && (
        <div className="agent-subagent-stack">
          {collapsedSubagents.map((step) =>
            renderSubagent(step.execution, step.key)
          )}
        </div>
      )}
    </div>
  );
});

const ThinkingSegmentView = memo(function ThinkingSegmentView({
  segment,
  sessionRunning,
}: {
  segment: Extract<AssistantSegment, { kind: "thinking" }>;
  sessionRunning: boolean;
}) {
  const [expanded, setExpanded] = useState(false);
  const streaming =
    sessionRunning &&
    segment.isTailSegment &&
    segment.thoughts.some((t) => t.streaming);
  const totalChars = useMemo(
    () => segment.thoughts.reduce((sum, item) => sum + (item.text?.length || 0), 0),
    [segment.thoughts]
  );
  const label = streaming
    ? "思考中"
    : segment.thoughts.length > 1
    ? `已完成思考 · ${segment.thoughts.length} 段`
    : totalChars > 0
    ? `已完成思考 · ${totalChars} 字`
    : "已完成思考";

  return (
    <div
      className={`agent-activity-group is-thinking ${
        expanded ? "is-open" : ""
      } ${streaming ? "is-active" : ""}`}
    >
      <button
        type="button"
        className="agent-activity-summary"
        aria-expanded={expanded}
        onClick={() => setExpanded((open) => !open)}
      >
        <span className="agent-activity-icon is-thinking" aria-hidden="true">
          <SparklesIcon />
        </span>
        <span className="agent-activity-title">{label}</span>
        {streaming && <span className="agent-live-dot" aria-hidden="true" />}
        <ChevronRightIcon
          className="agent-activity-chevron"
          aria-hidden="true"
        />
      </button>
      {expanded && (
        <div className="agent-activity-details agent-activity-thinking-list">
          {segment.thoughts.map((thought) => (
            <div key={thought.key} className="agent-activity-thinking-body">
              {thought.text ||
                (thought.streaming
                  ? "正在分析…"
                  : "已完成思考，模型未返回可展示的文本。")}
            </div>
          ))}
        </div>
      )}
    </div>
  );
});

const CacheAnomalyBadge = memo(function CacheAnomalyBadge({
  anomalies,
}: {
  anomalies?: CacheAnomaly[] | null;
}) {
  const [expanded, setExpanded] = useState(false);
  if (!anomalies || anomalies.length === 0) return null;
  const details = anomalies.map((item) => item.summary || item.code);
  const label =
    anomalies.length === 1
      ? "⚠ 缓存异常"
      : `⚠ 缓存异常 · ${anomalies.length}`;
  const title = `上下文缓存异常：\n${details.map((line) => `• ${line}`).join("\n")}`;

  return (
    <span className="agent-cache-anomaly-wrap">
      <button
        type="button"
        className="agent-cache-anomaly-badge"
        title={title}
        aria-expanded={expanded}
        onClick={() => setExpanded((open) => !open)}
      >
        {label}
      </button>
      {expanded && (
        <span className="agent-cache-anomaly-detail" role="status">
          {details.join("；")}
        </span>
      )}
    </span>
  );
});

const AssistantBodySegmentView = memo(function AssistantBodySegmentView({
  event,
  onImageOpen,
  footerUsageLabel,
  footerCacheAnomalies,
}: {
  event: AgentEvent;
  onImageOpen: (images: ViewedImage[], initialIndex: number) => void;
  footerUsageLabel: string | null;
  footerCacheAnomalies?: CacheAnomaly[] | null;
}) {
  const { target: activeTukaTarget, sessionId: activeAssetSessionId } =
    useContext(TukaAssetContext);
  const copyableText = eventText(event).trim();
  const { copied, copyFailed, handleCopy } = useCopyFeedback(copyableText);

  const renderedParts: ReactNode[] = [];
  event.parts.forEach((part, partIndex) => {
    const key = `${event.id}-${part.type}-${partIndex}`;
    if (part.type === "image" && part.url) {
      const alt = part.name || "图片";
      renderedParts.push(
        <button
          key={key}
          type="button"
          className="agent-markdown-image-button"
          onClick={() => onImageOpen([{ src: part.url || "", alt }], 0)}
          aria-label={`放大查看 ${alt}`}
          title={alt}
        >
          <TukaAssetImage
            className="agent-markdown-image"
            rawSource={part.url}
            target={activeTukaTarget}
            sessionId={activeAssetSessionId}
            thumbnailWidth={960}
            alt={alt}
          />
        </button>
      );
      return;
    }
    if (part.type === "file" && part.url) {
      renderedParts.push(
        activeTukaTarget ? (
          <button
            key={key}
            type="button"
            className="agent-user-file"
            onClick={() =>
              void downloadTukaAttachment(
                activeTukaTarget,
                part.url || "",
                part.name || "文件",
                activeAssetSessionId
              )
            }
            title={`下载/打开 ${part.name || "文件"}`}
          >
            <PaperClipIcon aria-hidden="true" />
            <span>{part.name || "文件"}</span>
          </button>
        ) : (
          <a
            key={key}
            className="agent-user-file"
            href={part.url}
            target="_blank"
            rel="noreferrer"
            title={`打开 ${part.name || "文件"}`}
          >
            <PaperClipIcon aria-hidden="true" />
            <span>{part.name || "文件"}</span>
          </a>
        )
      );
      return;
    }
    if (part.type === "text" && part.text) {
      renderedParts.push(
        <StreamingMarkdown
          key={key}
          text={part.text}
          streaming={event.partial}
        />
      );
    }
  });

  const showTools =
    !event.partial &&
    Boolean(
      copyableText ||
        footerUsageLabel ||
        (footerCacheAnomalies && footerCacheAnomalies.length > 0)
    );

  return (
    <div className="agent-body-segment">
      {renderedParts}
      {event.partial && event.parts.length === 0 && (
        <div className="agent-typing" aria-label="AI 正在回复">
          <span />
          <span />
          <span />
        </div>
      )}
      {event.error !== undefined && event.error !== null && (
        <div className="agent-inline-error">
          <ExclamationTriangleIcon aria-hidden="true" />
          <span>{formatAgentError(event.error)}</span>
        </div>
      )}
      {showTools && (
        <div className="agent-message-tools">
          {copyableText && (
            <button
              type="button"
              className={`agent-copy-button ${copyFailed ? "is-failed" : ""}`}
              onClick={() => void handleCopy()}
              aria-label="复制回复内容"
              title={copyFailed ? "复制失败，请重试" : "复制回复内容"}
            >
              {copied ? (
                <CheckIcon aria-hidden="true" />
              ) : (
                <ClipboardDocumentIcon aria-hidden="true" />
              )}
              <span>
                {copied ? "已复制" : copyFailed ? "复制失败" : "复制"}
              </span>
            </button>
          )}
          {footerUsageLabel && (
            <span className="agent-usage-label">{footerUsageLabel}</span>
          )}
          <CacheAnomalyBadge anomalies={footerCacheAnomalies} />
        </div>
      )}
    </div>
  );
});

const AssistantTimelineBlockView = memo(function AssistantTimelineBlockView({
  block,
  onImageOpen,
  subagentSteps,
  sessionRunning,
  selectedSubagent,
  onOpenSubagent,
  showTrailingTyping,
  documents,
  review,
}: {
  documents: Map<string, { card: WorkCard; previous?: WorkCard }>;
  review?: ReviewActions;
  block: Extract<TimelineBlock, { kind: "assistant" }>;
  onImageOpen: (images: ViewedImage[], initialIndex: number) => void;
  subagentSteps?: Map<string, Map<number, SubagentStep>>;
  sessionRunning: boolean;
  selectedSubagent?: SelectedSubagentRef | null;
  onOpenSubagent?: (execution: ToolExecution) => void;
  showTrailingTyping: boolean;
}) {
  const usageLabel = useMemo(
    () => formatUsageTokens(block.aggregatedUsage),
    [block.aggregatedUsage]
  );
  const cacheAnomalies = block.aggregatedUsage?.cacheAnomalies;
  const lastSegment = block.segments[block.segments.length - 1];
  const usageAttachedToLastBody =
    (Boolean(usageLabel) || Boolean(cacheAnomalies?.length)) &&
    lastSegment?.kind === "body" &&
    !lastSegment.event.partial;

  return (
    <article className="agent-message is-assistant" aria-label="AI 助手回复">
      <div className="agent-avatar" aria-hidden="true">
        <img src="/tuka.svg" alt="" className="agent-avatar-img" />
      </div>
      <div className="agent-response">
        {block.segments.map((segment, index) => {
          if (segment.kind === "activity") {
            const inline = segment.steps.flatMap((step) => {
              const location = step.kind === "tool_call" && step.execution.callLocation;
              const document = location && documents.get(toolPartLocationKey(location));
              return document ? [{ step, document }] : [];
            });
            const regular = segment.steps.filter((step) => !inline.some((entry) => entry.step === step));
            return (
              <Fragment key={segment.key}>
                {regular.length > 0 && <ActivitySegmentView
                  key={segment.key}
                  segment={regular.length === segment.steps.length ? segment : { ...segment, steps: regular }}
                  sessionRunning={sessionRunning}
                  inTailAssistantBlock={block.isTailBlock}
                  subagentSteps={subagentSteps}
                  selectedSubagent={selectedSubagent}
                  onOpenSubagent={onOpenSubagent}
                />}
                {inline.map(({ document }) => <WorkDocument key={document.card.key} {...document} review={review} />)}
              </Fragment>
            );
          }
          if (segment.kind === "thinking") {
            return (
              <ThinkingSegmentView
                key={segment.key}
                segment={segment}
                sessionRunning={sessionRunning}
              />
            );
          }
          if (segment.kind === "compaction") {
            return (
              <CompactionStatusBanner
                key={segment.key}
                part={segment.part}
                sessionRunning={sessionRunning}
                inline
              />
            );
          }
          const isLast = index === block.segments.length - 1;
          return (
            <AssistantBodySegmentView
              key={segment.key}
              event={segment.event}
              onImageOpen={onImageOpen}
              footerUsageLabel={
                isLast && usageAttachedToLastBody ? usageLabel : null
              }
              footerCacheAnomalies={
                isLast && usageAttachedToLastBody ? cacheAnomalies : null
              }
            />
          );
        })}
        {showTrailingTyping && (
          <div className="agent-typing" aria-label="AI 正在回复">
            <span />
            <span />
            <span />
          </div>
        )}
        {(usageLabel || Boolean(cacheAnomalies?.length)) && !usageAttachedToLastBody && (
          <div className="agent-message-tools">
            {usageLabel && (
              <span className="agent-usage-label">{usageLabel}</span>
            )}
            <CacheAnomalyBadge anomalies={cacheAnomalies} />
          </div>
        )}
      </div>
    </article>
  );
});

export const AgentConversationTimeline = memo(function AgentConversationTimeline({
  events,
  toolExecutions,
  lastUserIndex,
  onRollback,
  onImageOpen,
  subagentSteps,
  sessionRunning = false,
  selectedSubagent = null,
  onOpenSubagent,
  showTyping = false,
  cards,
  review,
}: {
  cards?: WorkCard[];
  review?: ReviewActions;
  events: AgentEvent[];
  toolExecutions: ToolExecutionIndex;
  lastUserIndex: number;
  onRollback?: (event: AgentEvent) => void;
  onImageOpen: (
    event: AgentEvent | null,
    images: ViewedImage[],
    initialIndex: number
  ) => void;
  subagentSteps?: Map<string, Map<number, SubagentStep>>;
  sessionRunning?: boolean;
  selectedSubagent?: SelectedSubagentRef | null;
  onOpenSubagent?: (execution: ToolExecution) => void;
  showTyping?: boolean;
}) {
  const blocks = useMemo(
    () => buildAgentTimeline(events, toolExecutions, sessionRunning),
    [events, toolExecutions, sessionRunning]
  );
  const documents = useMemo(() => {
    const all = cards ?? workCards(toolExecutions, events);
    const next = new Map<string, WorkCard>();
    const byLocation = new Map<string, { card: WorkCard; previous?: WorkCard }>();
    for (const card of [...all].reverse()) {
      if (card.kind === "todos") continue;
      byLocation.set(card.location, { card, previous: next.get(card.group) });
      next.set(card.group, card);
    }
    return byLocation;
  }, [cards, events, toolExecutions]);
  const lastBlock = blocks[blocks.length - 1];
  const attachTypingToLastAssistant =
    showTyping && lastBlock?.kind === "assistant";

  return (
    <>
      {blocks.map((block, index) => {
        if (block.kind === "user") {
          return (
            <EventMessage
              key={block.key}
              event={block.event}
              eventIndex={block.eventIndex}
              toolExecutions={toolExecutions}
              isLastUser={block.eventIndex === lastUserIndex}
              onRollback={!block.event.local ? onRollback : undefined}
              onImageOpen={(images, initialIndex) =>
                onImageOpen(block.event, images, initialIndex)
              }
            />
          );
        }
        if (block.kind === "compaction") {
          return (
            <CompactionStatusBanner
              key={block.key}
              part={block.part}
              sessionRunning={sessionRunning}
            />
          );
        }
        return (
          <AssistantTimelineBlockView
            key={block.key}
            block={block}
            documents={documents}
            review={review}
            onImageOpen={(images, initialIndex) =>
              onImageOpen(null, images, initialIndex)
            }
            subagentSteps={subagentSteps}
            sessionRunning={sessionRunning}
            selectedSubagent={selectedSubagent}
            onOpenSubagent={onOpenSubagent}
            showTrailingTyping={
              attachTypingToLastAssistant && index === blocks.length - 1
            }
          />
        );
      })}
      {showTyping && !attachTypingToLastAssistant && (
        <article className="agent-message is-assistant">
          <div className="agent-avatar" aria-hidden="true">
            <img src="/tuka.svg" alt="" className="agent-avatar-img" />
          </div>
          <div className="agent-response">
            <div className="agent-typing" aria-label="AI 正在回复">
              <span />
              <span />
              <span />
            </div>
          </div>
        </article>
      )}
    </>
  );
});
