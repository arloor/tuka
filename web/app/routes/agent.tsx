import { approvalCommand, parseWorkCommand, WorkPanel, workCards, type WorkCard } from "~/components/agent/work-panel";
import {
  isValidElement,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type {
  ChangeEvent,
  ClipboardEvent as ReactClipboardEvent,
  ComponentPropsWithoutRef,
  FormEvent,
  KeyboardEvent as ReactKeyboardEvent,
  PointerEvent as ReactPointerEvent,
  ReactNode,
  WheelEvent as ReactWheelEvent,
} from "react";
import type {
  HeadersFunction,
  LoaderFunctionArgs,
  MetaFunction,
} from "react-router";
import {
  redirect,
  useNavigate,
  useParams,
  useSearchParams,
} from "react-router";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import {
  ArrowDownIcon,
  ArrowPathIcon,
  ArrowUpIcon,
  ArrowUpTrayIcon,
  Bars3Icon,
  ChatBubbleLeftRightIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronUpDownIcon,
  ClipboardDocumentIcon,
  CloudIcon,
  CodeBracketIcon,
  CommandLineIcon,
  ComputerDesktopIcon,
  CubeTransparentIcon,
  DocumentMagnifyingGlassIcon,
  ExclamationTriangleIcon,
  FolderIcon,
  GlobeAltIcon,
  MagnifyingGlassIcon,
  MinusIcon,
  PaperClipIcon,
  PencilSquareIcon,
  PhotoIcon,
  PlusIcon,
  ShareIcon,
  SparklesIcon,
  StopIcon,
  TrashIcon,
  StarIcon,
  WrenchScrewdriverIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline";

import { StarIcon as StarSolidIcon } from "@heroicons/react/24/solid";

import { TopNavigation } from "~/components/TopNavigation";
import { SiteHeader } from "~/components/SiteHeader";
import { DeepSeekLogo, GrokLogo, OpenAILogo } from "~/components/AgentModelIcons";
import { AskUserCard } from "~/components/agent/AskUserCard";
import { SubagentDetailSidebar } from "~/components/agent/SubagentDetailSidebar";
import { TukaAssetImage } from "~/components/agent/TukaAssetImage";
import { TukaTargetManagerModal } from "~/components/agent/TukaTargetManagerModal";
import { AgentProjectPicker } from "~/components/agent/ProjectPicker";
import {
  recordSubagentProgressStep,
  subagentProgressKey,
  type SelectedSubagentRef,
  type SubagentStep,
} from "~/components/agent/subagent-utils";
import {
  DOCUMENT_ACCEPT,
  DOCUMENT_FORMAT_LABEL,
  MAX_ATTACHMENT_BYTES,
  MAX_ATTACHMENTS_PER_TURN,
  documentMimeType,
  imageMimeType,
  modelSupportsFiles,
  modelSupportsImages,
} from "~/lib/agent-attachments";
import {
  DEFAULT_TUKA_PROBE_TIMEOUT_MS,
  DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
  isAbortError,
  normalizePendingQuestion,
  subscribeTukaGlobalEvents,
  tukaFetch,
  type TukaCapabilities,
  type TukaModelInfo,
  type TukaPendingQuestion,
  type TukaQuestionAnswer,
} from "~/lib/tuka-client";
import {
  FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
  GLOBAL_SSE_IDLE_TIMEOUT_MS,
  MAX_AUTO_SESSION_RETRIES,
  ONLINE_HEALTH_CHECK_INTERVAL_MS,
  computeHealthRetryDelayMs,
  computeSessionRetryDelayMs,
  getCachedTargetDefaultModel,
  getCachedTargetHealth,
  getTukaTargetKey,
  isConnectivityFailure,
  nextOnlineHealthCheckDelayMs,
  probeAndCacheTargetHealth,
  recordTargetDefaultModel,
  recordTargetHealth,
  shouldRefreshOnlineHealth,
  subscribeTargetDefaultModelChange,
  subscribeTargetHealthChange,
  type TukaTargetHealthEntry,
} from "~/lib/tuka-health";
import {
  effectiveConnectionMode,
  parseTukaConnectUri,
  useTukaTargets,
  type TukaTarget,
} from "~/lib/tuka-targets";
import {
  readStoredProjectId,
  readStoredProjectName,
  writeStoredProjectId,
} from "~/lib/tuka-projects";
import { getAuthenticatedAgentUserId } from "~/lib/tuke-agent.server";
import "./agent.css";

export const meta: MetaFunction = () => [
  { title: "AI 助手" },
  { property: "og:title", content: "AI 助手" },
  {
    name: "description",
    content: "支持联网搜索和网页阅读的通用 AI 助手。",
  },
];

const MAX_SESSION_ID_LENGTH = 200;
// Align with desktop/Android STREAM_UI_FLUSH_INTERVAL (~20 fps); first token
// and non-partial/control events flush immediately with 0 ms delay.
const STREAM_UI_FLUSH_INTERVAL_MS = 50;
const MAX_IMAGE_TOTAL_BYTES = 20 * 1024 * 1024;
const IMAGE_MIME_TYPES = new Set([
  "image/jpeg",
  "image/png",
  "image/webp",
  "image/gif",
]);
const IMAGE_ACCEPT = Array.from(IMAGE_MIME_TYPES).join(",");

export async function loader({ request, params }: LoaderFunctionArgs) {
  const sessionId = params.sessionId?.trim();
  if (
    params.sessionId !== undefined &&
    (!sessionId || sessionId.length > MAX_SESSION_ID_LENGTH)
  ) {
    throw new Response("Invalid session ID", { status: 400 });
  }

  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) {
    const url = new URL(request.url);
    const callback = `${url.pathname}${url.search}`;
    return redirect(`/login?callback=${encodeURIComponent(callback)}`);
  }

  return Response.json(
    { ready: true },
    {
      headers: {
        "Cache-Control": "private, no-store",
        Vary: "Cookie",
      },
    }
  );
}

export const headers: HeadersFunction = ({ loaderHeaders }) => loaderHeaders;

import {
  AgentConversationTimeline,
  AgentModelLogo,
  EMPTY_SESSION_TITLE,
  ImageViewer,
  SESSION_PAGE_SIZE,
  SESSION_SEARCH_DEBOUNCE_MS,
  TukaAssetContext,
  asRecord,
  buildToolExecutionIndex,
  consumeEventStream,
  copyTextToClipboard,
  emptyConversationView,
  extractRunEventsDetail,
  extractSessionDetail,
  extractProjects,
  projectDisplayName,
  normalizeEarlyToolResult,
  type EarlyToolResult,
  type SessionDetail,
  type TukaProject,
  extractSessionPage,
  firstString,
  formatAgentError,
  formatSessionTime,
  lastUserEventIndex,
  makeDraftKey,
  makeLocalId,
  mergeIncomingEvent,
  modelDescription,
  modelLabel,
  normalizeEvent,
  normalizeSession,
  parseAgentModel,
  responseError,
  sessionIdFromKey,
  sessionKey,
  sessionPath,
  sessionSourceLabel,
  viewedImagesFromEvent,
} from "~/components/agent/agent-view";
import type {
  AgentEvent,
  AgentModel,
  AgentPart,
  ChatSession,
  ConversationView,
  PendingConversationScroll,
  PendingFile,
  PendingImage,
  QueuedMessage,
  SessionRun,
  StreamPacket,
  ViewedImageSelection,
} from "~/components/agent/agent-view";
export default function AgentPage() {
  const {
    state: targetState,
    hydrated: targetsHydrated,
    selectTarget,
    upsertTarget,
    deleteTarget: deleteTukaTarget,
  } = useTukaTargets();
  const activeTarget = targetState.activeTarget;
  const activeTargetRef = useRef(activeTarget);
  activeTargetRef.current = activeTarget;

  const [searchParams, setSearchParams] = useSearchParams();
  const [targetModalOpen, setTargetModalOpen] = useState(false);
  const [initialImportUri, setInitialImportUri] = useState<string | null>(null);
  const [targetStatus, setTargetStatus] = useState<
    "checking" | "online" | "offline" | "auth_error"
  >("checking");
  const targetStatusRef = useRef(targetStatus);
  targetStatusRef.current = targetStatus;
  const [targetError, setTargetError] = useState<string | null>(null);
  const [targetReconnecting, setTargetReconnecting] = useState(false);
  const [capabilities, setCapabilities] = useState<TukaCapabilities | null>(
    null
  );
  const [defaultModel, setDefaultModel] = useState<AgentModel>("deepseek");
  const defaultModelRef = useRef(defaultModel);
  defaultModelRef.current = defaultModel;
  const [availableModels, setAvailableModels] = useState<AgentModel[]>([
    "deepseek",
  ]);
  const [modelInfos, setModelInfos] = useState<TukaModelInfo[]>([
    { name: "deepseek", supportsImages: true, supportsFiles: false },
  ]);
  const modelInfosRef = useRef(modelInfos);
  modelInfosRef.current = modelInfos;
  const [pendingQuestion, setPendingQuestion] =
    useState<TukaPendingQuestion | null>(null);
  const pendingQuestionRef = useRef(pendingQuestion);
  const updatePendingQuestion = useCallback((question: TukaPendingQuestion | null) => {
    pendingQuestionRef.current = question;
    setPendingQuestion(question);
  }, []);
  const [earlyToolResultsBySession, setEarlyToolResultsBySession] = useState(
    () => new Map<string, EarlyToolResult[]>()
  );
  const updateEarlyToolResults = useCallback((
    sessionId: string,
    items: readonly EarlyToolResult[] | null,
    fallback = false
  ) => {
    if (items?.length === 0) return;
    setEarlyToolResultsBySession((current) => {
      const existing = current.get(sessionId);
      if (!items) {
        if (!existing) return current;
        const next = new Map(current);
        next.delete(sessionId);
        return next;
      }
      const merged = [...(existing ?? [])];
      for (const item of items) {
        if (fallback && merged.some((entry) => entry.callId === item.callId)) continue;
        const index = merged.findIndex((entry) =>
          entry.callId === item.callId &&
          (entry.invocationId === item.invocationId || !entry.invocationId || !item.invocationId)
        );
        if (index < 0) {
          merged.push(item);
        } else {
          const previous = merged[index];
          const record = asRecord(item.result);
          const emptyResult = item.result == null ||
            (record !== null && Object.keys(record).length === 0);
          merged[index] = {
            ...item,
            invocationId: item.invocationId || previous.invocationId,
            name: item.name || previous.name,
            result: emptyResult && previous.result != null ? previous.result : item.result,
          };
        }
      }
      return new Map(current).set(sessionId, merged);
    });
  }, []);
  const [submittingQuestion, setSubmittingQuestion] = useState(false);
  const submittingQuestionRef = useRef(submittingQuestion);
  submittingQuestionRef.current = submittingQuestion;
  const [questionError, setQuestionError] = useState<string | null>(null);
  const askUserRefreshAtRef = useRef<{ sessionId: string; at: number } | null>(
    null
  );

  const checkModelSupportsImages = useCallback((model: AgentModel): boolean => {
    const info = modelInfosRef.current.find((item) => item.name === model);
    return info ? info.supportsImages : modelSupportsImages(model);
  }, []);

  const checkModelSupportsFiles = useCallback((model: AgentModel): boolean => {
    const info = modelInfosRef.current.find((item) => item.name === model);
    return info ? info.supportsFiles : modelSupportsFiles(model);
  }, []);

  useEffect(() => {
    const rawConnect = searchParams.get("connect");
    if (rawConnect && parseTukaConnectUri(rawConnect)) {
      setInitialImportUri(rawConnect);
      setTargetModalOpen(true);
      const next = new URLSearchParams(searchParams);
      next.delete("connect");
      setSearchParams(next, { replace: true });
    }
  }, [searchParams, setSearchParams]);

  const navigate = useNavigate();
  const { sessionId: routeSessionIdParam } = useParams();
  const routeSessionId = routeSessionIdParam?.trim() || null;
  const initialDraftKeyRef = useRef(makeDraftKey());
  const [sessions, setSessions] = useState<ChatSession[]>([]);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const [events, setEvents] = useState<AgentEvent[]>([]);
  const [imageDimensions, setImageDimensions] = useState<SessionDetail["imageDimensions"]>();
  const [input, setInput] = useState("");
  const composerHistoryRef = useRef<{
    messages: string[];
    index: number;
  } | null>(null);
  const [selectedModel, setSelectedModel] = useState<AgentModel>("deepseek");
  const selectedModelRef = useRef(selectedModel);
  selectedModelRef.current = selectedModel;
  const [projects, setProjects] = useState<TukaProject[]>([]);
  const projectsRef = useRef(projects);
  projectsRef.current = projects;
  const [selectedProjectId, setSelectedProjectId] = useState(() =>
    readStoredProjectId(targetState.activeTarget.id),
  );
  const [selectedProjectName, setSelectedProjectName] = useState(() =>
    readStoredProjectName(targetState.activeTarget.id),
  );
  const selectedProjectIdRef = useRef(selectedProjectId);
  selectedProjectIdRef.current = selectedProjectId;
  const [sessionsLoading, setSessionsLoading] = useState(true);
  const [sessionsLoadingMore, setSessionsLoadingMore] = useState(false);
  const [sessionsHasMore, setSessionsHasMore] = useState(false);
  const [conversationLoading, setConversationLoading] = useState(false);
  const [running, setRunning] = useState(false);
  const [queuedMessages, setQueuedMessages] = useState<QueuedMessage[]>([]);
  const [editingQueuedMessageId, setEditingQueuedMessageId] = useState<
    string | null
  >(null);
  const [queuedMessageDraft, setQueuedMessageDraft] = useState("");
  const [runAnnouncement, setRunAnnouncement] = useState("");
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [streamError, setStreamError] = useState<string | null>(null);
  const [sidebarError, setSidebarError] = useState<string | null>(null);
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameValue, setRenameValue] = useState("");
  const [savingTitle, setSavingTitle] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<ChatSession | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [unstarTarget, setUnstarTarget] = useState<ChatSession | null>(null);
  const [unstarring, setUnstarring] = useState(false);
  const [shareState, setShareState] = useState<
    "idle" | "sharing" | "copied" | "failed" | "revoked"
  >("idle");
  // shareLinkUrl is persistent conversation state; closing the link bar must
  // not erase the visible "已公开" status.
  const [shareLinkUrl, setShareLinkUrl] = useState<string | null>(null);
  const [shareLinkOpen, setShareLinkOpen] = useState(false);
  const [revokeState, setRevokeState] = useState<
    "idle" | "revoking" | "failed"
  >("idle");
  const shareResetTimerRef = useRef<number | null>(null);
  const closeShareLinkBar = () => {
    setShareLinkOpen(false);
  };
  useEffect(
    () => () => {
      if (shareResetTimerRef.current !== null) {
        window.clearTimeout(shareResetTimerRef.current);
      }
    },
    []
  );
  // Switching conversations closes transient feedback; applyActiveView loads
  // the selected conversation's persistent share URL.
  useEffect(() => {
    closeShareLinkBar();
    setShareState("idle");
    setRevokeState("idle");
    setSelectedSubagent(null);
  }, [activeSessionId]);
  const [isMobile, setIsMobile] = useState(false);
  const [sessionQuery, setSessionQuery] = useState("");
  const [starredOnly, setStarredOnly] = useState(false);
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const [runningSessionIds, setRunningSessionIds] = useState<Set<string>>(
    () => new Set()
  );
  const [modelMenuOpen, setModelMenuOpen] = useState(false);
  const [modelLockedNoticeId, setModelLockedNoticeId] = useState(0);
  const [pendingImages, setPendingImages] = useState<PendingImage[]>([]);
  const [pendingFiles, setPendingFiles] = useState<PendingFile[]>([]);
  const [imageError, setImageError] = useState<string | null>(null);
  const [readingImages, setReadingImages] = useState(false);
  const [readingFiles, setReadingFiles] = useState(false);
  const [viewedImages, setViewedImages] =
    useState<ViewedImageSelection | null>(null);
  const [selectedSubagent, setSelectedSubagent] =
    useState<SelectedSubagentRef | null>(null);
  const [subagentSteps, setSubagentSteps] = useState<
    Map<string, Map<number, SubagentStep>>
  >(() => new Map());

  const detailAbortRef = useRef<AbortController | null>(null);
  const recoveryAbortRefs = useRef(new Map<string, AbortController>());
  const activeSessionIdRef = useRef<string | null>(null);
  const activeConversationKeyRef = useRef(initialDraftKeyRef.current);
  const conversationViewsRef = useRef(
    new Map<string, ConversationView>([
      [initialDraftKeyRef.current, emptyConversationView()],
    ])
  );
  const runsRef = useRef(new Map<string, SessionRun>());
  const drainQueuedMessagesRef = useRef<(key: string) => void>(() => {});
  const recoverConversationRef = useRef<
    (sessionId: string, key?: string) => Promise<void>
  >(async () => {});
  const pendingExternalRunSessionIdRef = useRef<string | null>(null);
  const editingQueuedMessageIdRef = useRef<string | null>(null);
  const sessionListRequestRef = useRef(0);
  const sessionListAbortRef = useRef<AbortController | null>(null);
  const sessionRetryTimerRef = useRef<number | null>(null);
  const targetEpochRef = useRef(0);
  const sessionsLoadedEpochRef = useRef(-1);
  const modelsLoadedEpochRef = useRef(-1);
  const modelsAbortRef = useRef<AbortController | null>(null);
  const projectsAbortRef = useRef<AbortController | null>(null);
  const projectsLoadedEpochRef = useRef(-1);
  const targetProbeAbortRef = useRef<AbortController | null>(null);
  const healthRetryTimerRef = useRef<number | null>(null);
  const targetConnectStartedAtRef = useRef<number>(0);
  const lastAppliedHealthRef = useRef<{
    targetKey: string;
    status: TukaTargetHealthEntry["status"];
    checkedAt: number | null;
  } | null>(null);
  const bootstrapTargetRef = useRef<
    | ((options?: {
        quiet?: boolean;
        forceReloadSessions?: boolean;
      }) => void)
    | null
  >(null);
  const sessionListCursorRef = useRef<string | null>(null);
  const sessionQueryRef = useRef("");
  const starredOnlyRef = useRef(false);
  const sessionSearchInitializedRef = useRef(false);
  const sessionListElementRef = useRef<HTMLDivElement | null>(null);
  const messageListRef = useRef<HTMLDivElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const attachmentInputRef = useRef<HTMLInputElement | null>(null);
  const imageUploadInFlightRef = useRef(false);
  const modelMenuRef = useRef<HTMLDivElement | null>(null);
  const followOutputRef = useRef(true);
  const scrollFrameRef = useRef<number | null>(null);
  const scrollReadyKeyRef = useRef<string | null>(initialDraftKeyRef.current);
  const pendingConversationScrollRef = useRef<PendingConversationScroll | null>(
    null
  );
  const pendingEventsRef = useRef(new Map<string, AgentEvent[]>());
  const flushTimerRef = useRef<number | null>(null);
  const lastEventFlushAtRef = useRef<number>(0);
  const mobileMenuRef = useRef<HTMLButtonElement | null>(null);
  const drawerCloseRef = useRef<HTMLButtonElement | null>(null);
  const sidebarRef = useRef<HTMLElement | null>(null);
  const newChatRef = useRef<HTMLButtonElement | null>(null);
  const drawerWasOpenRef = useRef(false);
  const deleteDialogRef = useRef<HTMLElement | null>(null);
  const deleteCancelRef = useRef<HTMLButtonElement | null>(null);
  const deleteTriggerRef = useRef<HTMLButtonElement | null>(null);
  const deleteTargetRef = useRef<ChatSession | null>(null);
  const deletingRef = useRef(false);
  const unstarDialogRef = useRef<HTMLElement | null>(null);
  const unstarCancelRef = useRef<HTMLButtonElement | null>(null);
  const unstarTriggerRef = useRef<HTMLButtonElement | null>(null);
  const unstarTargetRef = useRef<ChatSession | null>(null);
  const unstarringRef = useRef(false);
  deleteTargetRef.current = deleteTarget;
  deletingRef.current = deleting;
  unstarTargetRef.current = unstarTarget;
  unstarringRef.current = unstarring;
  sessionQueryRef.current = sessionQuery;
  starredOnlyRef.current = starredOnly;

  const activeSession = sessions.find(
    (session) => session.id === activeSessionId
  );
  const modelEditable =
    activeSessionId === null &&
    events.length === 0 &&
    !running &&
    !conversationLoading;
  const modelEditableRef = useRef(modelEditable);
  modelEditableRef.current = modelEditable;
  const composerModel = activeSession?.model || selectedModel;
  const composerModelRef = useRef(composerModel);
  composerModelRef.current = composerModel;
  const composerProjectId = activeSession
    ? activeSession.projectId || ""
    : selectedProjectId;
  const projectEditable = modelEditable;

  const applyComposerModel = useCallback(
    (model: AgentModel) => {
      setSelectedModel(model);
      if (!checkModelSupportsImages(model)) {
        setPendingImages([]);
        setPendingFiles([]);
        setImageError(null);
      } else if (!checkModelSupportsFiles(model)) {
        setPendingFiles([]);
        setImageError(null);
      }
    },
    [checkModelSupportsFiles, checkModelSupportsImages]
  );

  const applyDefaultModelSync = useCallback(
    (
      nextDefault: AgentModel,
      options?: { forceFollow?: boolean; knownNames?: AgentModel[] },
    ) => {
      const normalized = nextDefault.trim().toLowerCase();
      if (!normalized) return;
      const knownNames = options?.knownNames ?? modelInfosRef.current.map((item) => item.name);
      if (knownNames.length > 0 && !knownNames.includes(normalized)) return;
      const prevDefault = defaultModelRef.current;
      setDefaultModel(normalized);
      if (!modelEditableRef.current) return;
      const currentSelected = selectedModelRef.current;
      const shouldFollow =
        Boolean(options?.forceFollow) ||
        normalized !== prevDefault ||
        !currentSelected ||
        currentSelected === prevDefault ||
        (knownNames.length > 0 && !knownNames.includes(currentSelected));
      if (shouldFollow && currentSelected !== normalized) {
        applyComposerModel(normalized);
      }
    },
    [applyComposerModel],
  );

  const applySelectedProject = useCallback(
    (
      projectId: string,
      options?: { persist?: boolean; projectName?: string },
    ) => {
      const next = projectId.trim();
      const resolvedName =
        options?.projectName !== undefined
          ? options.projectName.trim()
          : next
            ? projectsRef.current.find((project) => project.id === next)?.name ||
              ""
            : "";
      setSelectedProjectId(next);
      setSelectedProjectName(resolvedName);
      if (options?.persist !== false) {
        writeStoredProjectId(
          activeTargetRef.current.id,
          next,
          next ? resolvedName || undefined : "",
        );
      }
    },
    [],
  );

  const refreshModels = useCallback(
    async (
      target: TukaTarget,
      epoch: number,
      options?: { forceFollow?: boolean },
    ) => {
      modelsAbortRef.current?.abort();
      const controller = new AbortController();
      modelsAbortRef.current = controller;
      try {
        const modelsRes = await tukaFetch(target, "models", {
          headers: { Accept: "application/json" },
          cache: "no-store",
          signal: controller.signal,
          timeoutMs: DEFAULT_TUKA_PROBE_TIMEOUT_MS,
        });
        if (
          controller.signal.aborted ||
          targetEpochRef.current !== epoch
        ) {
          return;
        }
        if (!modelsRes.ok) {
          if (
            (modelsRes.status === 401 ||
              modelsRes.status === 403 ||
              isConnectivityFailure(null, modelsRes.status)) &&
            !targetProbeAbortRef.current
          ) {
            bootstrapTargetRef.current?.({
              quiet: true,
              forceReloadSessions: false,
            });
          }
          return;
        }
        const modelsPayload = (await modelsRes.json().catch(() => null)) as {
          defaultModel?: unknown;
          models?: unknown;
        } | null;
        const infos: TukaModelInfo[] = Array.isArray(modelsPayload?.models)
          ? modelsPayload.models.flatMap((item) => {
              if (!item || typeof item !== "object") return [];
              const rec = item as Record<string, unknown>;
              const name = typeof rec.name === "string" ? rec.name.trim() : "";
              if (!name) return [];
              return [
                {
                  name,
                  supportsImages: rec.supportsImages === true,
                  supportsFiles: rec.supportsFiles === true,
                },
              ];
            })
          : [];
        if (
          controller.signal.aborted ||
          targetEpochRef.current !== epoch ||
          infos.length === 0
        ) {
          return;
        }
        const names = infos.map((item) => item.name);
        const nextDefault =
          typeof modelsPayload?.defaultModel === "string" &&
          names.includes(modelsPayload.defaultModel)
            ? modelsPayload.defaultModel
            : names[0];
        const wasLoaded = modelsLoadedEpochRef.current === epoch;
        modelsLoadedEpochRef.current = epoch;
        recordTargetDefaultModel(target, nextDefault, { notify: false });
        setModelInfos(infos);
        setAvailableModels(names);
        applyDefaultModelSync(nextDefault, {
          forceFollow: !wasLoaded || options?.forceFollow,
          knownNames: names,
        });
      } catch (error) {
        if (
          !isAbortError(error) &&
          !controller.signal.aborted &&
          targetEpochRef.current === epoch &&
          isConnectivityFailure(error) &&
          !targetProbeAbortRef.current
        ) {
          bootstrapTargetRef.current?.({
            quiet: true,
            forceReloadSessions: false,
          });
        }
        // Non-fatal: fallback model catalog stays usable.
      } finally {
        if (modelsAbortRef.current === controller) {
          modelsAbortRef.current = null;
        }
      }
    },
    [applyDefaultModelSync],
  );

  const refreshProjects = useCallback(
    async (target: TukaTarget, epoch: number) => {
      projectsAbortRef.current?.abort();
      const controller = new AbortController();
      projectsAbortRef.current = controller;
      try {
        const response = await tukaFetch(target, "projects", {
          method: "GET",
          headers: { Accept: "application/json" },
          cache: "no-store",
          signal: controller.signal,
          timeoutMs: DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
        });
        if (
          controller.signal.aborted ||
          targetEpochRef.current !== epoch
        ) {
          return;
        }
        if (!response.ok) {
          setProjects([]);
          return;
        }
        const nextProjects = extractProjects(await response.json());
        projectsLoadedEpochRef.current = epoch;
        projectsRef.current = nextProjects;
        setProjects(nextProjects);
        const stored = readStoredProjectId(target.id);
        const matched = stored
          ? nextProjects.find((project) => project.id === stored)
          : undefined;
        const validStored = !stored || Boolean(matched);
        if (!validStored) {
          writeStoredProjectId(target.id, "", "");
        } else if (stored && matched?.name) {
          writeStoredProjectId(target.id, stored, matched.name);
        }
        if (modelEditableRef.current) {
          applySelectedProject(validStored ? stored : "", {
            persist: false,
            projectName: matched?.name || "",
          });
        }
      } catch (error) {
        if (
          !isAbortError(error) &&
          !controller.signal.aborted &&
          targetEpochRef.current === epoch
        ) {
          setProjects([]);
        }
      } finally {
        if (projectsAbortRef.current === controller) {
          projectsAbortRef.current = null;
        }
      }
    },
    [applySelectedProject],
  );

  useEffect(() => {
    if (!modelEditable && modelMenuOpen) setModelMenuOpen(false);
  }, [modelEditable, modelMenuOpen]);

  useEffect(() => {
    if (!modelMenuOpen) return;
    const handlePointerDown = (event: PointerEvent) => {
      if (
        modelMenuRef.current &&
        !modelMenuRef.current.contains(event.target as Node)
      ) {
        setModelMenuOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setModelMenuOpen(false);
    };
    document.addEventListener("pointerdown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("pointerdown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [modelMenuOpen]);

  useEffect(() => {
    if (modelLockedNoticeId === 0) return;
    const timer = window.setTimeout(() => setModelLockedNoticeId(0), 2_000);
    return () => window.clearTimeout(timer);
  }, [modelLockedNoticeId]);

  const setSessionRunning = useCallback(
    (sessionId: string | null, isRunning: boolean) => {
      if (!sessionId) return;
      if (!isRunning) updateEarlyToolResults(sessionId, null);
      setRunningSessionIds((current) => {
        if (current.has(sessionId) === isRunning) return current;
        const next = new Set(current);
        if (isRunning) next.add(sessionId);
        else next.delete(sessionId);
        return next;
      });
    },
    [updateEarlyToolResults]
  );

  const applyActiveView = useCallback((view: ConversationView) => {
    setEvents(view.events);
    setImageDimensions(view.imageDimensions);
    setRunning(view.running);
    setShareLinkUrl(view.shareUrl);
    setQueuedMessages(view.queuedMessages);
    setStreamError(view.error);
    setRunAnnouncement(view.announcement);
  }, []);

  const updateConversationView = useCallback(
    (
      key: string,
      update: (current: ConversationView) => ConversationView
    ): ConversationView => {
      const current =
        conversationViewsRef.current.get(key) || emptyConversationView();
      const next = update(current);
      conversationViewsRef.current.set(key, next);
      if (activeConversationKeyRef.current === key) applyActiveView(next);
      return next;
    },
    [applyActiveView]
  );

  const persistActiveConversationScroll = useCallback(
    (element = messageListRef.current) => {
      const key = activeConversationKeyRef.current;
      if (!element || scrollReadyKeyRef.current !== key) return;
      const view = conversationViewsRef.current.get(key);
      if (!view) return;
      conversationViewsRef.current.set(key, {
        ...view,
        scrollState: {
          scrollTop: element.scrollTop,
          followOutput: followOutputRef.current,
        },
      });
    },
    []
  );

  const queueConversationScroll = useCallback(
    (
      key: string,
      view: ConversationView,
      nextEvents: AgentEvent[],
      isRunning: boolean
    ) => {
      scrollReadyKeyRef.current = null;
      setShowScrollBottom(false);
      const saved = view.scrollState;
      if (saved) {
        followOutputRef.current = saved.followOutput;
        pendingConversationScrollRef.current = {
          key,
          mode: "saved",
          scrollTop: saved.scrollTop,
        };
        return;
      }

      if (nextEvents.length === 0) {
        followOutputRef.current = true;
        pendingConversationScrollRef.current = null;
        scrollReadyKeyRef.current = key;
        return;
      }
      if (isRunning) {
        followOutputRef.current = true;
        pendingConversationScrollRef.current = { key, mode: "bottom" };
        return;
      }

      const userIndex = lastUserEventIndex(nextEvents);
      if (userIndex >= 0) {
        followOutputRef.current = false;
        pendingConversationScrollRef.current = { key, mode: "last-user" };
      } else {
        followOutputRef.current = true;
        pendingConversationScrollRef.current = { key, mode: "bottom" };
      }
    },
    []
  );

  const clearSessionRetryTimer = useCallback(() => {
    if (sessionRetryTimerRef.current !== null) {
      window.clearTimeout(sessionRetryTimerRef.current);
      sessionRetryTimerRef.current = null;
    }
  }, []);

  const clearHealthRetryTimer = useCallback(() => {
    if (healthRetryTimerRef.current !== null) {
      window.clearTimeout(healthRetryTimerRef.current);
      healthRetryTimerRef.current = null;
    }
  }, []);

  const loadSessions = useCallback(
    async (
      quiet = false,
      query = sessionQueryRef.current,
      options?: {
        retryAttempt?: number;
        expectedEpoch?: number;
        targetOverride?: TukaTarget;
      },
    ) => {
      const target = options?.targetOverride ?? activeTargetRef.current;
      const epoch = options?.expectedEpoch ?? targetEpochRef.current;
      const retryAttempt = options?.retryAttempt ?? 0;

      clearSessionRetryTimer();
      sessionListAbortRef.current?.abort();
      const controller = new AbortController();
      sessionListAbortRef.current = controller;

      const requestId = ++sessionListRequestRef.current;
      if (!quiet) {
        setSessionsLoading(true);
        setSessionsLoadingMore(false);
        setSidebarError(null);
      }

      let httpStatus: number | undefined;
      try {
        const params = new URLSearchParams({
          limit: String(SESSION_PAGE_SIZE),
          archived: "false",
        });
        if (query.trim()) params.set("q", query.trim());
        if (starredOnlyRef.current) params.set("pinned", "true");
        const response = await tukaFetch(target, `sessions?${params}`, {
          headers: { Accept: "application/json" },
          signal: controller.signal,
          timeoutMs: DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
        });
        httpStatus = response.status;
        if (!response.ok) throw new Error(await responseError(response));
        const payload: unknown = await response.json();
        if (
          controller.signal.aborted ||
          sessionListRequestRef.current !== requestId ||
          targetEpochRef.current !== epoch
        ) {
          return;
        }
        const page = extractSessionPage(payload);
        setSessions(page.sessions);
        sessionListCursorRef.current = page.nextCursor;
        setSessionsHasMore(page.hasMore);
        setSidebarError(null);
        sessionsLoadedEpochRef.current = epoch;
        if (targetStatusRef.current !== "online") {
          setTargetStatus("online");
          setTargetError(null);
          setTargetReconnecting(false);
          clearHealthRetryTimer();
          recordTargetHealth(target, { status: "online", error: null });
        }
      } catch (error) {
        if (
          isAbortError(error) ||
          controller.signal.aborted ||
          sessionListRequestRef.current !== requestId ||
          targetEpochRef.current !== epoch
        ) {
          return;
        }
        const message =
          error instanceof Error ? error.message : "暂时无法加载会话。";
        const isAuthFail = httpStatus === 401 || httpStatus === 403;
        const isConnFail = isConnectivityFailure(error, httpStatus);

        if (isAuthFail) {
          setSidebarError(null);
          bootstrapTargetRef.current?.({
            quiet: true,
            forceReloadSessions: false,
          });
          return;
        }

        // If the active target is already known to be offline, the offline state banner/panel
        // owns the UI instead of duplicating a stale sidebar error.
        if (targetStatusRef.current === "offline") {
          setSidebarError(null);
          return;
        }

        setSidebarError(message);

        const canAutoRetry =
          retryAttempt < MAX_AUTO_SESSION_RETRIES &&
          (isConnFail || (httpStatus !== undefined && httpStatus >= 500));
        if (canAutoRetry) {
          const delayMs = computeSessionRetryDelayMs(retryAttempt);
          sessionRetryTimerRef.current = window.setTimeout(() => {
            sessionRetryTimerRef.current = null;
            if (targetEpochRef.current !== epoch) return;
            if (
              targetStatusRef.current === "offline" ||
              targetStatusRef.current === "auth_error"
            ) {
              return;
            }
            void loadSessions(false, sessionQueryRef.current, {
              retryAttempt: retryAttempt + 1,
              expectedEpoch: epoch,
              targetOverride: target,
            });
          }, delayMs);
        } else if (isConnFail) {
          // Repeated connectivity failures while target appeared online: re-verify health so
          // the status indicator & background auto-recovery kick in promptly.
          bootstrapTargetRef.current?.({
            quiet: true,
            forceReloadSessions: true,
          });
        }
      } finally {
        if (sessionListAbortRef.current === controller) {
          sessionListAbortRef.current = null;
        }
        if (sessionListRequestRef.current === requestId) {
          // Unconditionally clear foreground skeleton when the latest request settles so a
          // quiet refresh can never leave sessionsLoading stuck at true.
          setSessionsLoading(false);
        }
      }
    },
    [clearHealthRetryTimer, clearSessionRetryTimer]
  );

  const loadMoreSessions = useCallback(async () => {
    const cursor = sessionListCursorRef.current;
    if (sessionsLoading || sessionsLoadingMore || !sessionsHasMore || !cursor)
      return;
    const target = activeTargetRef.current;
    const epoch = targetEpochRef.current;
    const controller = new AbortController();
    sessionListAbortRef.current?.abort();
    sessionListAbortRef.current = controller;
    const requestId = ++sessionListRequestRef.current;
    setSessionsLoadingMore(true);
    try {
      const params = new URLSearchParams({
        limit: String(SESSION_PAGE_SIZE),
        archived: "false",
        cursor,
      });
      const query = sessionQueryRef.current.trim();
      if (query) params.set("q", query);
      if (starredOnlyRef.current) params.set("pinned", "true");
      const response = await tukaFetch(target, `sessions?${params}`, {
        headers: { Accept: "application/json" },
        signal: controller.signal,
        timeoutMs: DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
      });
      if (!response.ok) throw new Error(await responseError(response));
      const page = extractSessionPage(await response.json());
      if (
        controller.signal.aborted ||
        sessionListRequestRef.current !== requestId ||
        targetEpochRef.current !== epoch
      ) {
        return;
      }
      setSessions((current) => {
        const ids = new Set(current.map((session) => session.id));
        return [
          ...current,
          ...page.sessions.filter((session) => !ids.has(session.id)),
        ];
      });
      sessionListCursorRef.current = page.nextCursor;
      setSessionsHasMore(page.hasMore);
      setSidebarError(null);
    } catch (error) {
      if (
        isAbortError(error) ||
        controller.signal.aborted ||
        sessionListRequestRef.current !== requestId ||
        targetEpochRef.current !== epoch
      ) {
        return;
      }
      setSidebarError(
        error instanceof Error ? error.message : "暂时无法加载更多会话。"
      );
    } finally {
      if (sessionListAbortRef.current === controller) {
        sessionListAbortRef.current = null;
      }
      if (sessionListRequestRef.current === requestId)
        setSessionsLoadingMore(false);
    }
  }, [sessionsHasMore, sessionsLoading, sessionsLoadingMore]);

  useEffect(() => {
    const element = sessionListElementRef.current;
    if (
      element &&
      sessionsHasMore &&
      !sessionsLoading &&
      !sessionsLoadingMore &&
      element.scrollHeight <= element.clientHeight + 1
    ) {
      void loadMoreSessions();
    }
  }, [
    loadMoreSessions,
    sessions.length,
    sessionsHasMore,
    sessionsLoading,
    sessionsLoadingMore,
  ]);

  const refreshPendingQuestions = useCallback(async (sessionId?: string | null) => {
    const targetSessionId = sessionId ?? activeSessionIdRef.current;
    if (!targetSessionId) {
      updatePendingQuestion(null);
      return null;
    }
    const epoch = targetEpochRef.current;
    try {
      const response = await tukaFetch(
        activeTargetRef.current,
        `questions?sessionId=${encodeURIComponent(targetSessionId)}`,
        { headers: { Accept: "application/json" } }
      );
      if (!response.ok) return null;
      const payload = (await response.json().catch(() => null)) as
        | { questions?: unknown[] }
        | null;
      const list = Array.isArray(payload?.questions) ? payload.questions : [];
      const first =
        list
          .map((item) => normalizePendingQuestion(item))
          .find((item) => item && item.sessionId === targetSessionId) ?? null;
      if (epoch !== targetEpochRef.current) return null;
      if (activeSessionIdRef.current === targetSessionId) {
        updatePendingQuestion(first);
      }
      return first;
    } catch {
      // Non-fatal; global SSE and session detail also deliver pending questions.
      return null;
    }
  }, [updatePendingQuestion]);

  const submitPendingQuestion = useCallback(
    async (answers: TukaQuestionAnswer[]) => {
      const question = pendingQuestionRef.current;
      if (!question || submittingQuestionRef.current) return false;
      submittingQuestionRef.current = true;
      setSubmittingQuestion(true);
      setQuestionError(null);
        const epoch = targetEpochRef.current;
      try {
        const response = await tukaFetch(
          activeTargetRef.current,
          `sessions/${encodeURIComponent(
            question.sessionId
          )}/questions/${encodeURIComponent(question.requestId)}/answer`,
          {
            method: "POST",
            headers: {
              Accept: "application/json",
              "Content-Type": "application/json",
            },
            body: JSON.stringify({ status: "answered", answers }),
          }
        );
        if (!response.ok) throw new Error(await responseError(response));
        if (epoch !== targetEpochRef.current) return false;
        updateEarlyToolResults(question.sessionId, [{
          invocationId: question.invocationId,
          callId: question.callId || question.requestId,
          name: "ask_user",
          result: { status: "answered", answers },
        }]);
        if (pendingQuestionRef.current?.requestId === question.requestId &&
            pendingQuestionRef.current.sessionId === question.sessionId) {
          updatePendingQuestion(null);
        }
        return true;
      } catch (error) {
        setQuestionError(
          error instanceof Error ? error.message : "提交回答失败，请重试。"
        );
        return false;
      } finally {
        submittingQuestionRef.current = false;
        setSubmittingQuestion(false);
      }
    },
    [updateEarlyToolResults, updatePendingQuestion]
  );

  const answerPendingQuestionWithText = useCallback(
    async (sessionId: string, text: string): Promise<"no_question" | "answered" | "failed"> => {
      const trimmed = text.trim();
      if (!trimmed) return "no_question";
      let pending = pendingQuestionRef.current;
      if (!pending || pending.sessionId !== sessionId) {
        pending = await refreshPendingQuestions(sessionId);
      }
      const item = pending?.questions[0];
      if (pending?.sessionId !== sessionId || !item) return "no_question";
      if (pendingQuestionRef.current !== pending) return "failed";
      const answered = await submitPendingQuestion([{
        questionId: item.id,
        question: item.question,
        selected: [],
        customText: trimmed,
      }]);
      return answered ? "answered" : "failed";
    },
    [refreshPendingQuestions, submitPendingQuestion]
  );

  const dismissPendingQuestion = useCallback(async () => {
    const question = pendingQuestionRef.current;
    if (!question || submittingQuestionRef.current) return;
    submittingQuestionRef.current = true;
    setSubmittingQuestion(true);
    setQuestionError(null);
      const epoch = targetEpochRef.current;
    try {
      const response = await tukaFetch(
        activeTargetRef.current,
        `sessions/${encodeURIComponent(
          question.sessionId
        )}/questions/${encodeURIComponent(question.requestId)}/answer`,
        {
          method: "POST",
          headers: {
            Accept: "application/json",
            "Content-Type": "application/json",
          },
          body: JSON.stringify({ status: "dismissed", reason: "用户跳过" }),
        }
      );
      if (!response.ok) throw new Error(await responseError(response));
      if (epoch !== targetEpochRef.current) return;
      updateEarlyToolResults(question.sessionId, [{
        invocationId: question.invocationId,
        callId: question.callId || question.requestId,
        name: "ask_user",
        result: { status: "dismissed", note: "用户跳过" },
      }]);
      if (pendingQuestionRef.current?.requestId === question.requestId &&
          pendingQuestionRef.current.sessionId === question.sessionId) {
        updatePendingQuestion(null);
      }
    } catch (error) {
      setQuestionError(
        error instanceof Error ? error.message : "跳过失败，请重试。"
      );
    } finally {
      submittingQuestionRef.current = false;
      setSubmittingQuestion(false);
    }
  }, [updateEarlyToolResults, updatePendingQuestion]);

  const runTargetBootstrapRef = useRef<
    | ((
        target: TukaTarget,
        epoch: number,
        options?: { quiet?: boolean; forceReloadSessions?: boolean },
      ) => Promise<void>)
    | null
  >(null);

  const applyTargetHealthEntry = useCallback(
    (
      target: TukaTarget,
      epoch: number,
      entry: TukaTargetHealthEntry,
      options?: { forceReloadSessions?: boolean },
    ) => {
      if (targetEpochRef.current !== epoch) return;
      const expectedKey = getTukaTargetKey(target);
      if (entry.targetKey !== expectedKey) return;
      if (entry.status === "checking" || entry.status === "unknown") return;

      const prevApplied = lastAppliedHealthRef.current;
      if (
        prevApplied &&
        prevApplied.targetKey === entry.targetKey &&
        prevApplied.status === entry.status &&
        entry.checkedAt !== null &&
        prevApplied.checkedAt === entry.checkedAt
      ) {
        return;
      }
      lastAppliedHealthRef.current = {
        targetKey: entry.targetKey,
        status: entry.status,
        checkedAt: entry.checkedAt,
      };

      setTargetReconnecting(false);

      if (entry.status === "auth_error") {
        clearHealthRetryTimer();
        if (entry.requiresLogin) {
          const callback = `${window.location.pathname}${window.location.search}`;
          window.location.assign(`/login?callback=${encodeURIComponent(callback)}`);
          return;
        }
        sessionListAbortRef.current?.abort();
        modelsAbortRef.current?.abort();
        projectsAbortRef.current?.abort();
        clearSessionRetryTimer();
        setSessionsLoading(false);
        setSidebarError(null);
        setTargetStatus("auth_error");
        setTargetError(
          entry.error ||
            (target.isDefault
              ? "云端默认 Tuka 鉴权失败，请重新登录或检查服务端配置。"
              : "目标 Tuka 鉴权失败，请检查 Token。"),
        );
        return;
      }

      if (entry.status === "offline") {
        sessionListAbortRef.current?.abort();
        modelsAbortRef.current?.abort();
        projectsAbortRef.current?.abort();
        clearSessionRetryTimer();
        clearHealthRetryTimer();
        setSessionsLoading(false);
        setSidebarError(null);
        setTargetStatus("offline");
        setTargetError(entry.error || "无法连接到目标 Tuka 服务。");

        const delayMs = computeHealthRetryDelayMs(entry.consecutiveFailures);
        healthRetryTimerRef.current = window.setTimeout(() => {
          healthRetryTimerRef.current = null;
          if (targetEpochRef.current !== epoch) return;
          if (typeof document !== "undefined" && document.hidden) return;
          void runTargetBootstrapRef.current?.(target, epoch, {
            quiet: true,
            forceReloadSessions: true,
          });
        }, delayMs);
        return;
      }

      // Target is online!
      clearHealthRetryTimer();
      const wasOffline = targetStatusRef.current !== "online";
      const wasDisconnected =
        targetStatusRef.current === "offline" ||
        targetStatusRef.current === "auth_error";
      setCapabilities(entry.capabilities ?? null);
      setTargetStatus("online");
      setTargetError(null);

      // Refresh model catalog without blocking session recovery or duplicating in-flight startup fetches.
      if (
        (modelsLoadedEpochRef.current !== epoch || wasDisconnected) &&
        !modelsAbortRef.current
      ) {
        void refreshModels(target, epoch);
      }
      if (
        (projectsLoadedEpochRef.current !== epoch || wasDisconnected) &&
        !projectsAbortRef.current
      ) {
        void refreshProjects(target, epoch);
      }

      const needsSessionLoad =
        sessionsLoadedEpochRef.current !== epoch ||
        (wasOffline && options?.forceReloadSessions && !sessionListAbortRef.current);
      if (needsSessionLoad && !sessionListAbortRef.current) {
        void loadSessions(false, sessionQueryRef.current, {
          retryAttempt: 0,
          expectedEpoch: epoch,
          targetOverride: target,
        });
      }
      if (
        wasDisconnected &&
        activeSessionIdRef.current &&
        !detailAbortRef.current
      ) {
        void refreshPendingQuestions(activeSessionIdRef.current);
      }
    },
    [
      clearHealthRetryTimer,
      clearSessionRetryTimer,
      loadSessions,
      refreshModels,
      refreshProjects,
      refreshPendingQuestions,
    ],
  );

  const runTargetBootstrap = useCallback(
    async (
      target: TukaTarget,
      epoch: number,
      options?: { quiet?: boolean; forceReloadSessions?: boolean },
    ) => {
      clearHealthRetryTimer();
      targetProbeAbortRef.current?.abort();
      const abortController = new AbortController();
      targetProbeAbortRef.current = abortController;

      if (!options?.quiet) {
        setTargetStatus("checking");
        setTargetError(null);
      } else if (targetStatusRef.current === "offline") {
        setTargetReconnecting(true);
      }

      try {
        const entry = await probeAndCacheTargetHealth(target, {
          signal: abortController.signal,
          timeoutMs: DEFAULT_TUKA_PROBE_TIMEOUT_MS,
          markChecking: !options?.quiet,
        });

        if (
          !entry ||
          abortController.signal.aborted ||
          targetEpochRef.current !== epoch
        ) {
          return;
        }

        applyTargetHealthEntry(target, epoch, entry, options);
      } finally {
        if (targetProbeAbortRef.current === abortController) {
          targetProbeAbortRef.current = null;
        }
      }
    },
    [applyTargetHealthEntry, clearHealthRetryTimer],
  );
  runTargetBootstrapRef.current = runTargetBootstrap;

  bootstrapTargetRef.current = (options) => {
    void runTargetBootstrap(
      activeTargetRef.current,
      targetEpochRef.current,
      options,
    );
  };

  const retryActiveTargetConnection = useCallback(() => {
    const target = activeTargetRef.current;
    const epoch = targetEpochRef.current;
    clearSessionRetryTimer();
    clearHealthRetryTimer();
    void runTargetBootstrap(target, epoch, {
      quiet: false,
      forceReloadSessions: true,
    });
    void loadSessions(false, sessionQueryRef.current, {
      retryAttempt: 0,
      expectedEpoch: epoch,
      targetOverride: target,
    });
  }, [clearHealthRetryTimer, clearSessionRetryTimer, loadSessions, runTargetBootstrap]);

  const handleSelectTarget = useCallback(
    (id: string) => {
      if (id === activeTargetRef.current.id) {
        if (
          targetStatusRef.current === "offline" ||
          targetStatusRef.current === "auth_error"
        ) {
          retryActiveTargetConnection();
        }
        return;
      }
      selectTarget(id);
    },
    [retryActiveTargetConnection, selectTarget],
  );

  // Reload models, capabilities, and session list whenever the active Tuka target changes.
  const prevTargetKeyRef = useRef<string | null>(null);
  useEffect(() => {
    if (!targetsHydrated) return;
    const targetKey = getTukaTargetKey(activeTarget);
    const isTargetSwitch =
      prevTargetKeyRef.current !== null &&
      prevTargetKeyRef.current !== targetKey;
    prevTargetKeyRef.current = targetKey;

    const epoch = ++targetEpochRef.current;
    targetConnectStartedAtRef.current = Date.now();
    lastAppliedHealthRef.current = null;
    sessionsLoadedEpochRef.current = -1;
    modelsLoadedEpochRef.current = -1;
    projectsLoadedEpochRef.current = -1;
    clearSessionRetryTimer();
    clearHealthRetryTimer();
    sessionListAbortRef.current?.abort();
    sessionListAbortRef.current = null;
    modelsAbortRef.current?.abort();
    modelsAbortRef.current = null;
    projectsAbortRef.current?.abort();
    projectsAbortRef.current = null;
    targetProbeAbortRef.current?.abort();
    targetProbeAbortRef.current = null;

    const cachedDefault = getCachedTargetDefaultModel(activeTarget);
    if (cachedDefault) {
      setDefaultModel(cachedDefault);
      if (modelEditableRef.current) {
        setSelectedModel(cachedDefault);
      }
    }

    if (isTargetSwitch) {
      sessionListRequestRef.current += 1;
      sessionListCursorRef.current = null;
      for (const run of runsRef.current.values()) run.controller.abort();
      runsRef.current.clear();
      detailAbortRef.current?.abort();
      detailAbortRef.current = null;
      for (const controller of recoveryAbortRefs.current.values()) {
        controller.abort();
      }
      recoveryAbortRefs.current.clear();
      pendingExternalRunSessionIdRef.current = null;
      conversationViewsRef.current.clear();
      const draftKey = makeDraftKey();
      const emptyView = emptyConversationView();
      conversationViewsRef.current.set(draftKey, emptyView);
      activeConversationKeyRef.current = draftKey;
      activeSessionIdRef.current = null;
      setActiveSessionId(null);
      setSessions([]);
      setSessionsHasMore(false);
      setSessionsLoadingMore(false);
      setRunningSessionIds(new Set());
      setEarlyToolResultsBySession(new Map());
      setCapabilities(null);
      projectsRef.current = [];
      setProjects([]);
      const cachedProjectId = readStoredProjectId(activeTarget.id);
      applySelectedProject(cachedProjectId, {
        persist: false,
        projectName: cachedProjectId
          ? readStoredProjectName(activeTarget.id)
          : "",
      });
      updatePendingQuestion(null);
      setQuestionError(null);
      setPendingImages([]);
      setPendingFiles([]);
      setImageError(null);
      setSidebarError(null);
      setEvents([]);
      setImageDimensions(undefined);
      setRunning(false);
      setStreamError(null);
      setQueuedMessages([]);
      setShareLinkUrl(null);
      setShareLinkOpen(false);
      setTargetReconnecting(false);
      if (routeSessionId) {
        navigate("/agent", { replace: true });
      }
    }

    const knownOffline = getCachedTargetHealth(activeTarget)?.status === "offline";
    void runTargetBootstrap(activeTarget, epoch, {
      quiet: false,
      forceReloadSessions: true,
    });
    if (!knownOffline) {
      void refreshModels(activeTarget, epoch, { forceFollow: true });
      void loadSessions(false, sessionQueryRef.current, {
        retryAttempt: 0,
        expectedEpoch: epoch,
        targetOverride: activeTarget,
      });
    }

    return () => {
      clearSessionRetryTimer();
      clearHealthRetryTimer();
      sessionListAbortRef.current?.abort();
      sessionListAbortRef.current = null;
      modelsAbortRef.current?.abort();
      modelsAbortRef.current = null;
      targetProbeAbortRef.current?.abort();
      targetProbeAbortRef.current = null;
    };
  }, [
    activeTarget.id,
    activeTarget.baseUrl,
    activeTarget.token,
    activeTarget.connectionMode,
    targetsHydrated,
    clearHealthRetryTimer,
    clearSessionRetryTimer,
    loadSessions,
    navigate,
    refreshModels,
    runTargetBootstrap,
  ]);

  // Immediately sync default model updates saved in Settings (same tab or another tab).
  useEffect(() => {
    if (!targetsHydrated) return;
    return subscribeTargetDefaultModelChange((changedTargetKey, nextDefault) => {
      if (changedTargetKey !== getTukaTargetKey(activeTargetRef.current)) {
        return;
      }
      applyDefaultModelSync(nextDefault, { forceFollow: true });
    });
  }, [applyDefaultModelSync, targetsHydrated]);

  // Sync shared target health cache updates (e.g., from Target Manager modal refresh).
  useEffect(() => {
    if (!targetsHydrated) return;
    return subscribeTargetHealthChange(() => {
      const target = activeTargetRef.current;
      const entry = getCachedTargetHealth(target);
      if (!entry || entry.status === "checking" || entry.status === "unknown") {
        return;
      }
      if (
        entry.checkedAt !== null &&
        entry.checkedAt < targetConnectStartedAtRef.current
      ) {
        return;
      }
      applyTargetHealthEntry(target, targetEpochRef.current, entry, {
        forceReloadSessions: true,
      });
    });
  }, [applyTargetHealthEntry, targetsHydrated]);

  // Periodic quiet heartbeat while active target is online and page is visible.
  useEffect(() => {
    if (!targetsHydrated || targetStatus !== "online") return;
    let timerId: number | null = null;
    let cancelled = false;

    const clearTimer = () => {
      if (timerId !== null) {
        window.clearTimeout(timerId);
        timerId = null;
      }
    };

    const scheduleNext = () => {
      clearTimer();
      if (cancelled || targetStatusRef.current !== "online") return;
      if (typeof document !== "undefined" && document.hidden) return;
      const target = activeTargetRef.current;
      const cached = getCachedTargetHealth(target);
      const waitMs = nextOnlineHealthCheckDelayMs(
        cached?.checkedAt,
        Date.now(),
        ONLINE_HEALTH_CHECK_INTERVAL_MS,
      );
      timerId = window.setTimeout(() => {
        timerId = null;
        if (cancelled || targetStatusRef.current !== "online") return;
        if (typeof document !== "undefined" && document.hidden) return;
        const currentTarget = activeTargetRef.current;
        const currentCached = getCachedTargetHealth(currentTarget);
        if (
          !targetProbeAbortRef.current &&
          shouldRefreshOnlineHealth(
            currentCached?.checkedAt,
            Date.now(),
            ONLINE_HEALTH_CHECK_INTERVAL_MS,
          )
        ) {
          void runTargetBootstrap(currentTarget, targetEpochRef.current, {
            quiet: true,
            forceReloadSessions: false,
          }).finally(() => {
            if (!cancelled) scheduleNext();
          });
          return;
        }
        scheduleNext();
      }, waitMs);
    };

    const onVisibilityChange = () => {
      if (document.hidden) {
        clearTimer();
      } else {
        scheduleNext();
      }
    };

    scheduleNext();
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      cancelled = true;
      clearTimer();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [
    activeTarget.id,
    activeTarget.baseUrl,
    activeTarget.token,
    activeTarget.connectionMode,
    targetStatus,
    targetsHydrated,
    runTargetBootstrap,
  ]);

  // Immediately probe recovery and verify online health when browser regains network or tab returns to foreground.
  useEffect(() => {
    if (!targetsHydrated) return;
    const triggerRecoveryIfNeeded = () => {
      if (typeof document !== "undefined" && document.hidden) return;
      const target = activeTargetRef.current;
      const epoch = targetEpochRef.current;
      if (targetStatusRef.current === "offline") {
        void runTargetBootstrap(target, epoch, {
          quiet: true,
          forceReloadSessions: true,
        });
      } else if (targetStatusRef.current === "online") {
        const cached = getCachedTargetHealth(target);
        if (
          !targetProbeAbortRef.current &&
          shouldRefreshOnlineHealth(
            cached?.checkedAt,
            Date.now(),
            FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
          )
        ) {
          void runTargetBootstrap(target, epoch, {
            quiet: true,
            forceReloadSessions: false,
          });
        }
        void refreshModels(target, epoch);
        if (
          sessionsLoadedEpochRef.current !== epoch &&
          !sessionListAbortRef.current
        ) {
          void loadSessions(false, sessionQueryRef.current, {
            retryAttempt: 0,
            expectedEpoch: epoch,
            targetOverride: target,
          });
        }
      }
    };
    window.addEventListener("online", triggerRecoveryIfNeeded);
    window.addEventListener("focus", triggerRecoveryIfNeeded);
    window.addEventListener("pageshow", triggerRecoveryIfNeeded);
    document.addEventListener("visibilitychange", triggerRecoveryIfNeeded);
    return () => {
      window.removeEventListener("online", triggerRecoveryIfNeeded);
      window.removeEventListener("focus", triggerRecoveryIfNeeded);
      window.removeEventListener("pageshow", triggerRecoveryIfNeeded);
      document.removeEventListener("visibilitychange", triggerRecoveryIfNeeded);
    };
  }, [targetsHydrated, loadSessions, refreshModels, runTargetBootstrap]);

  // Global SSE subscription for live ask_user prompts and session events.
  // Only stays active while target is online; repeated disconnects trigger a fast health re-probe.
  useEffect(() => {
    if (!targetsHydrated || targetStatus !== "online") return;
    setSubagentSteps(new Map());
    setSelectedSubagent(null);
    const controller = new AbortController();
    const expectedEpoch = targetEpochRef.current;
    let backoffMs = 1000;
    let consecutiveErrors = 0;
    let hadConnectedOnce = false;

    const loop = async () => {
      while (!controller.signal.aborted) {
        try {
          await subscribeTukaGlobalEvents(
            activeTarget,
            (event) => {
              if (controller.signal.aborted || targetEpochRef.current !== expectedEpoch) return;
              if (event.type === "tool_completed") {
                const rec = asRecord(event.payload);
                const sessionId = firstString(rec, ["sessionId", "session_id"]);
                const item = normalizeEarlyToolResult(rec);
                if (sessionId && item) updateEarlyToolResults(sessionId, [item]);
              } else if (event.type === "user_question_requested") {
                const q = normalizePendingQuestion(event.payload);
                if (q && q.sessionId === activeSessionIdRef.current) {
                  updatePendingQuestion(q);
                  setQuestionError(null);
                }
              } else if (event.type === "user_question_resolved") {
                const rec = asRecord(event.payload);
                const resolvedReqId = firstString(rec, [
                  "requestId",
                  "request_id",
                ]);
                const resolvedSid = firstString(rec, [
                  "sessionId",
                  "session_id",
                ]);
                if (resolvedSid && resolvedReqId) {
                  updateEarlyToolResults(resolvedSid, [{
                    callId: resolvedReqId,
                    name: "ask_user",
                    result: { status: firstString(rec, ["status"]) || "answered" },
                  }], true);
                }
                const current = pendingQuestionRef.current;
                if (current && (!resolvedSid || current.sessionId === resolvedSid) &&
                    (resolvedReqId ? current.requestId === resolvedReqId : resolvedSid)) {
                  updatePendingQuestion(null);
                }
              } else if (
                event.type === "browser_agent_progress" ||
                event.type === "computer_agent_progress"
              ) {
                const rec = asRecord(event.payload);
                const sid = firstString(rec, ["sessionId", "session_id"]);
                const invId = firstString(rec, [
                  "invocationId",
                  "invocation_id",
                ]);
                const callId = firstString(rec, ["callId", "call_id"]);
                const action = firstString(rec, ["action"]);
                const rawStep = rec?.step;
                const stepNum =
                  typeof rawStep === "number"
                    ? rawStep
                    : typeof rawStep === "string"
                      ? Number(rawStep)
                      : 0;
                const shotPath = firstString(rec, [
                  "screenshotPath",
                  "screenshot_path",
                ]);
                if (sid && invId && callId && action && stepNum > 0) {
                  const key = subagentProgressKey(sid, invId, callId);
                  setSubagentSteps((prev) => {
                    const next = new Map(prev);
                    next.set(
                      key,
                      recordSubagentProgressStep(
                        prev.get(key),
                        stepNum,
                        action,
                        shotPath || undefined
                      )
                    );
                    return next;
                  });
                }
              } else if (event.type === "work_mode_changed") {
                const rec = asRecord(event.payload);
                const sid = firstString(rec, ["sessionId"]);
                const mode = normalizeEvent(rec?.event, makeLocalId());
                if (sid && mode && sid === activeSessionIdRef.current) {
                  updateConversationView(sessionKey(sid), current => current.events.some(e => e.id === mode.id)
                    ? current : { ...current, events: [...current.events, mode] });
                }
              } else if (event.type === "session_title_updated") {
                const rec = asRecord(event.payload);
                const sid = firstString(rec, ["sessionId", "session_id"]);
                const title = firstString(rec, ["title"]);
                if (sid && title) {
                  setSessions((current) =>
                    current.map((session) =>
                      session.id === sid ? { ...session, title } : session
                    )
                  );
                }
                void loadSessions(true);
              } else if (event.type === "default_model_updated") {
                const rec = asRecord(event.payload);
                const next = (
                  firstString(rec, ["defaultModel", "default_model"]) || ""
                ).toLowerCase();
                if (next) {
                  recordTargetDefaultModel(activeTargetRef.current, next, {
                    notify: false,
                  });
                  applyDefaultModelSync(next, {
                    forceFollow: next !== defaultModelRef.current,
                  });
                }
              } else if (event.type === "run_started") {
                void loadSessions(true);
                const rec = asRecord(event.payload);
                const sid = firstString(rec, ["sessionId"]);
                if (sid && activeSessionIdRef.current === sid) {
                  const key = sessionKey(sid);
                  if (
                    !runsRef.current.has(key) &&
                    !recoveryAbortRefs.current.has(key) &&
                    rollbackKeyRef.current !== key
                  ) {
                    if (detailAbortRef.current) {
                      pendingExternalRunSessionIdRef.current = sid;
                    } else {
                      pendingExternalRunSessionIdRef.current = null;
                      void recoverConversationRef.current(sid, key);
                    }
                  }
                }
              } else if (event.type === "run_finished") {
                const sid = firstString(asRecord(event.payload), ["sessionId", "session_id"]);
                if (sid) updateEarlyToolResults(sid, null);
                void loadSessions(true);
              } else if (event.type === "session_updated") {
                void loadSessions(true);
                const rec = asRecord(event.payload);
                const sid = firstString(rec, ["sessionId", "session_id"]);
                if (sid && activeSessionIdRef.current === sid) {
                  const key = sessionKey(sid);
                  if (
                    !runsRef.current.has(key) &&
                    !recoveryAbortRefs.current.has(key) &&
                    rollbackKeyRef.current !== key &&
                    !detailAbortRef.current
                  ) {
                    const currentTarget = activeTargetRef.current;
                    const currentEpoch = targetEpochRef.current;
                    const currentView =
                      conversationViewsRef.current.get(key) ||
                      emptyConversationView();
                    const headers: Record<string, string> = {
                      Accept: "application/json",
                    };
                    if (currentView.etag) {
                      headers["If-None-Match"] = currentView.etag;
                    }
                    void tukaFetch(
                      currentTarget,
                      `sessions/${encodeURIComponent(sid)}`,
                      {
                        headers,
                        signal: controller.signal,
                      }
                    )
                      .then(async (resp) => {
                        if (resp.status === 304 || !resp.ok) return;
                        const nextETag = resp.headers.get("ETag");
                        const detailPayload: unknown = await resp.json();
                        if (
                          controller.signal.aborted ||
                          targetEpochRef.current !== currentEpoch ||
                          activeSessionIdRef.current !== sid ||
                          runsRef.current.has(key) ||
                          recoveryAbortRefs.current.has(key) ||
                          rollbackKeyRef.current === key
                        ) {
                          return;
                        }
                        const detail = extractSessionDetail(detailPayload);
                        updateEarlyToolResults(sid, detail.running ? detail.earlyToolResults : null);
                        updateConversationView(key, (current) => ({
                          ...current,
                          events: detail.events,
                          etag: nextETag,
                          imageDimensions: detail.imageDimensions,
                        }));
                      })
                      .catch(() => {
                        // Ignore transient refresh failures during idle sync.
                      });
                  }
                }
              }
            },
            controller.signal,
            {
              idleTimeoutMs: GLOBAL_SSE_IDLE_TIMEOUT_MS,
              onOpen: () => {
                consecutiveErrors = 0;
                backoffMs = 1000;
                if (hadConnectedOnce && targetEpochRef.current === expectedEpoch) {
                  void loadSessions(true);
                  void refreshModels(activeTargetRef.current, expectedEpoch);
                  if (activeSessionIdRef.current) {
                    void refreshPendingQuestions(activeSessionIdRef.current);
                  }
                }
                hadConnectedOnce = true;
              },
            },
          );
          backoffMs = 1000;
          if (!controller.signal.aborted) {
            await new Promise((resolve) => window.setTimeout(resolve, 1_500));
          }
        } catch (error) {
          if (controller.signal.aborted) break;
          consecutiveErrors += 1;
          const status = (error as { status?: number })?.status;
          if (
            (status === 401 ||
              status === 403 ||
              isConnectivityFailure(error, status) ||
              consecutiveErrors >= 2) &&
            !targetProbeAbortRef.current
          ) {
            bootstrapTargetRef.current?.({
              quiet: true,
              forceReloadSessions: false,
            });
            if (status === 401 || status === 403) break;
          }
          await new Promise((resolve) =>
            window.setTimeout(resolve, backoffMs)
          );
          backoffMs = Math.min(backoffMs * 2, 15_000);
        }
      }
    };

    void loop();
    return () => {
      controller.abort();
    };
  }, [
    activeTarget.id,
    activeTarget.baseUrl,
    activeTarget.token,
    activeTarget.connectionMode,
    targetStatus,
    targetsHydrated,
    applyDefaultModelSync,
    loadSessions,
    refreshModels,
    refreshPendingQuestions,
    updateEarlyToolResults,
    updatePendingQuestion,
  ]);

  useEffect(() => {
    if (!targetsHydrated) return;
    const firstLoad = !sessionSearchInitializedRef.current;
    sessionSearchInitializedRef.current = true;
    if (firstLoad) return;
    clearSessionRetryTimer();
    sessionListAbortRef.current?.abort();
    sessionListAbortRef.current = null;
    sessionListRequestRef.current += 1;
    sessionListCursorRef.current = null;
    setSessions([]);
    setSessionsHasMore(false);
    setSessionsLoadingMore(false);
    if (
      targetStatusRef.current === "offline" ||
      targetStatusRef.current === "auth_error"
    ) {
      setSessionsLoading(false);
      return;
    }
    setSessionsLoading(true);
    const timer = window.setTimeout(
      () => void loadSessions(false, sessionQuery),
      SESSION_SEARCH_DEBOUNCE_MS
    );
    return () => window.clearTimeout(timer);
  }, [clearSessionRetryTimer, loadSessions, sessionQuery, starredOnly, targetsHydrated]);

  useEffect(() => {
    return () => {
      sessionListRequestRef.current += 1;
      clearSessionRetryTimer();
      clearHealthRetryTimer();
      sessionListAbortRef.current?.abort();
      targetProbeAbortRef.current?.abort();
      for (const run of runsRef.current.values()) run.controller.abort();
      runsRef.current.clear();
      detailAbortRef.current?.abort();
      for (const controller of recoveryAbortRefs.current.values()) {
        controller.abort();
      }
      recoveryAbortRefs.current.clear();
      if (scrollFrameRef.current !== null) {
        cancelAnimationFrame(scrollFrameRef.current);
      }
      if (flushTimerRef.current !== null) {
        window.clearTimeout(flushTimerRef.current);
      }
    };
  }, [clearHealthRetryTimer, clearSessionRetryTimer]);

  const flushPendingEvents = useCallback(() => {
    if (flushTimerRef.current !== null) {
      window.clearTimeout(flushTimerRef.current);
      flushTimerRef.current = null;
    }
    const pendingByKey = pendingEventsRef.current;
    if (pendingByKey.size === 0) return;
    pendingEventsRef.current = new Map();
    lastEventFlushAtRef.current = performance.now();
    for (const [key, pending] of pendingByKey) {
      updateConversationView(key, (current) => ({
        ...current,
        events: pending.reduce(mergeIncomingEvent, current.events),
      }));
    }
  }, [updateConversationView]);

  const scheduleEventFlush = useCallback(
    (urgent = false) => {
      if (urgent) {
        flushPendingEvents();
        return;
      }
      const now = performance.now();
      const elapsed = now - lastEventFlushAtRef.current;
      if (
        lastEventFlushAtRef.current === 0 ||
        elapsed >= STREAM_UI_FLUSH_INTERVAL_MS
      ) {
        flushPendingEvents();
        return;
      }
      if (flushTimerRef.current !== null) return;
      const remaining = Math.max(
        1,
        Math.ceil(STREAM_UI_FLUSH_INTERVAL_MS - elapsed)
      );
      flushTimerRef.current = window.setTimeout(() => {
        flushTimerRef.current = null;
        flushPendingEvents();
      }, remaining);
    },
    [flushPendingEvents]
  );

  const discardPendingEvents = useCallback((key: string) => {
    pendingEventsRef.current.delete(key);
    if (pendingEventsRef.current.size === 0) {
      if (flushTimerRef.current !== null) {
        window.clearTimeout(flushTimerRef.current);
        flushTimerRef.current = null;
      }
      lastEventFlushAtRef.current = 0;
    }
  }, []);

  const filteredSessions = sessions;

  const lastUserIndex = useMemo(() => lastUserEventIndex(events), [events]);
  const planModeRequested = useMemo(() => {
    for (let i = events.length - 1; i >= 0; i--) {
      const event = events[i];
      const mode = event.author === "system" && event.parts.find(p => p.type === "work_mode");
      if (mode) return mode.status === "plan";
      if (event.author !== "user") continue;
      const text = event.parts.find(p => p.type === "text")?.text?.trim() ?? "";
      const command = parseWorkCommand(text);
      if (command) return command.kind === "plan";
    }
    return false;
  }, [events]);
  const currentEarlyResults = activeSessionId ? earlyToolResultsBySession.get(activeSessionId) : undefined;
  const toolExecutions = useMemo(
    () => buildToolExecutionIndex(events, currentEarlyResults),
    [events, currentEarlyResults]
  );
  const activeSubagentExecution = useMemo(() => {
    if (!selectedSubagent) return null;
    if (selectedSubagent.callLocation) {
      const key = `${selectedSubagent.callLocation.eventIndex}:${selectedSubagent.callLocation.partIndex}`;
      const match = toolExecutions.byCallLocation.get(key);
      if (match) return match;
    }
    if (selectedSubagent.resultLocation) {
      const key = `${selectedSubagent.resultLocation.eventIndex}:${selectedSubagent.resultLocation.partIndex}`;
      const match = toolExecutions.unmatchedResults.get(key);
      if (match) return match;
    }
    if (selectedSubagent.callId) {
      for (const exec of toolExecutions.byCallLocation.values()) {
        if (
          exec.call?.callId === selectedSubagent.callId &&
          (!selectedSubagent.invocationId ||
            exec.invocationId === selectedSubagent.invocationId)
        ) {
          return exec;
        }
      }
    }
    return selectedSubagent.fallbackExecution as import("~/components/agent/agent-view").ToolExecution;
  }, [selectedSubagent, toolExecutions]);
  const activeSubagentLiveSteps = useMemo(() => {
    if (!activeSubagentExecution || !activeSessionId) return undefined;
    const inv = activeSubagentExecution.invocationId || "";
    const cid =
      activeSubagentExecution.call?.callId ||
      activeSubagentExecution.result?.callId ||
      "";
    if (!inv || !cid) return undefined;
    return subagentSteps.get(subagentProgressKey(activeSessionId, inv, cid));
  }, [activeSubagentExecution, activeSessionId, subagentSteps]);
  const handleToggleSubagent = useCallback(
    (execution: import("~/components/agent/agent-view").ToolExecution) => {
      const callId = execution.call?.callId || execution.result?.callId;
      setSelectedSubagent((current) => {
        if (
          current &&
          ((execution.callLocation &&
            current.callLocation &&
            execution.callLocation.eventIndex ===
              current.callLocation.eventIndex &&
            execution.callLocation.partIndex ===
              current.callLocation.partIndex) ||
            (callId &&
              current.callId === callId &&
              current.invocationId === execution.invocationId))
        ) {
          return null;
        }
        return {
          invocationId: execution.invocationId,
          callId,
          callLocation: execution.callLocation,
          resultLocation: execution.resultLocation,
          fallbackExecution: execution,
        };
      });
    },
    []
  );
  const conversationImageGallery = useMemo(() => {
    const images: ViewedImageSelection["images"] = [];
    const offsets = new Map<string, number>();
    for (const event of events) {
      offsets.set(event.id, images.length);
      images.push(...viewedImagesFromEvent(event));
    }
    return { images, offsets };
  }, [events]);
  const conversationImageGalleryRef = useRef(conversationImageGallery);
  conversationImageGalleryRef.current = conversationImageGallery;
  const handleTimelineImageOpen = useCallback(
    (
      event: AgentEvent | null,
      images: ViewedImageSelection["images"],
      initialIndex: number
    ) => {
      const gallery = conversationImageGalleryRef.current;
      const offset = event ? gallery.offsets.get(event.id) : undefined;
      setViewedImages(
        offset === undefined
          ? { images, initialIndex }
          : {
              images: gallery.images,
              initialIndex: offset + initialIndex,
            }
      );
    },
    []
  );

  useLayoutEffect(() => {
    const pending = pendingConversationScrollRef.current;
    const element = messageListRef.current;
    const key = activeConversationKeyRef.current;
    if (!pending || !element || conversationLoading || pending.key !== key) {
      return;
    }

    if (pending.mode === "saved") {
      element.scrollTop = pending.scrollTop ?? 0;
    } else if (pending.mode === "last-user") {
      const anchor = element.querySelector<HTMLElement>(
        '[data-last-user-message="true"]'
      );
      if (!anchor) return;
      element.scrollTop +=
        anchor.getBoundingClientRect().top -
        element.getBoundingClientRect().top;
    } else {
      element.scrollTop = element.scrollHeight;
    }

    pendingConversationScrollRef.current = null;
    scrollReadyKeyRef.current = key;
    const distanceFromBottom =
      element.scrollHeight - element.scrollTop - element.clientHeight;
    setShowScrollBottom(distanceFromBottom > 240);
    persistActiveConversationScroll(element);
  }, [
    conversationLoading,
    events,
    persistActiveConversationScroll,
  ]);

  useEffect(() => {
    const element = messageListRef.current;
    if (!element || events.length === 0) return;
    if (!followOutputRef.current) {
      const distanceFromBottom =
        element.scrollHeight - element.scrollTop - element.clientHeight;
      setShowScrollBottom(distanceFromBottom > 240);
      return;
    }
    if (scrollFrameRef.current !== null) {
      cancelAnimationFrame(scrollFrameRef.current);
    }
    scrollFrameRef.current = requestAnimationFrame(() => {
      element.scrollTop = element.scrollHeight;
      scrollFrameRef.current = null;
    });
  }, [events, conversationLoading, running]);

  const scrollToLatest = () => {
    const element = messageListRef.current;
    if (!element) return;
    followOutputRef.current = true;
    setShowScrollBottom(false);
    element.scrollTo({ top: element.scrollHeight, behavior: "smooth" });
  };

  useEffect(() => {
    const media = window.matchMedia("(max-width: 760px)");
    const syncViewport = () => {
      setIsMobile(media.matches);
      if (!media.matches) setDrawerOpen(false);
    };
    syncViewport();
    media.addEventListener("change", syncViewport);
    return () => media.removeEventListener("change", syncViewport);
  }, []);

  useEffect(() => {
    if (!isMobile) return;
    if (drawerOpen) {
      drawerWasOpenRef.current = true;
      requestAnimationFrame(() => drawerCloseRef.current?.focus());
      const handleEscape = (event: KeyboardEvent) => {
        if (deleteTargetRef.current || unstarTargetRef.current) return;
        if (event.key === "Escape") {
          event.preventDefault();
          setDrawerOpen(false);
          return;
        }
        if (event.key !== "Tab") return;
        const sidebar = sidebarRef.current;
        if (!sidebar) return;
        const focusable = Array.from(
          sidebar.querySelectorAll<HTMLElement>(
            'button:not([disabled]), a[href], input:not([disabled]), [tabindex]:not([tabindex="-1"])'
          )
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
      document.addEventListener("keydown", handleEscape);
      return () => document.removeEventListener("keydown", handleEscape);
    }
    if (drawerWasOpenRef.current) {
      drawerWasOpenRef.current = false;
      requestAnimationFrame(() => mobileMenuRef.current?.focus());
    }
  }, [drawerOpen, isMobile]);

  useLayoutEffect(() => {
    textareaRef.current?.focus();
  }, []);

  useEffect(() => {
    const textarea = textareaRef.current;
    if (!textarea) return;
    textarea.style.height = "0px";
    textarea.style.height = `${Math.min(textarea.scrollHeight, 184)}px`;
  }, [input]);

  useEffect(() => {
    const mode = deleteTarget ? "delete" : unstarTarget ? "unstar" : null;
    if (!mode) return;
    const dialogRef = mode === "delete" ? deleteDialogRef : unstarDialogRef;
    const cancelRef = mode === "delete" ? deleteCancelRef : unstarCancelRef;
    const triggerRef = mode === "delete" ? deleteTriggerRef : unstarTriggerRef;
    const busyRef = mode === "delete" ? deletingRef : unstarringRef;
    const close = () => {
      if (mode === "delete") setDeleteTarget(null);
      else setUnstarTarget(null);
    };
    requestAnimationFrame(() => cancelRef.current?.focus());
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busyRef.current) {
        event.preventDefault();
        close();
        return;
      }
      if (event.key !== "Tab") return;
      const dialog = dialogRef.current;
      if (!dialog) return;
      const focusable = Array.from(
        dialog.querySelectorAll<HTMLElement>(
          'button:not([disabled]), [href], input:not([disabled]), [tabindex]:not([tabindex="-1"])'
        )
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
      document.removeEventListener("keydown", handleKeyDown);
      const trigger = triggerRef.current;
      triggerRef.current = null;
      requestAnimationFrame(() =>
        (trigger?.isConnected ? trigger : newChatRef.current)?.focus()
      );
    };
  }, [deleteTarget, unstarTarget]);

  const recoverConversation = useCallback(
    async (sessionId: string, key = sessionKey(sessionId)) => {
      if (runsRef.current.has(key) || rollbackKeyRef.current === key) return;
      recoveryAbortRefs.current.get(key)?.abort();
      const controller = new AbortController();
      recoveryAbortRefs.current.set(key, controller);
      let cursor = 0;
      try {
        while (!controller.signal.aborted && !runsRef.current.has(key)) {
          try {
            const response = await tukaFetch(
              activeTargetRef.current,
              `sessions/${encodeURIComponent(
                sessionId
              )}/run_events?cursor=${cursor}`,
              {
                headers: { Accept: "application/json" },
                signal: controller.signal,
              }
            );
            if (!response.ok) throw new Error(await responseError(response));
            const detail = extractRunEventsDetail(await response.json());
            if (controller.signal.aborted) return;
            updateEarlyToolResults(sessionId, detail.running ? detail.earlyToolResults : null);
            if (activeSessionIdRef.current === sessionId) {
              updatePendingQuestion(detail.pendingQuestion);
            }
            const replayFromStart = cursor === 0;
            cursor = detail.nextCursor;
            updateConversationView(key, (current) => ({
              ...current,
              events: detail.events.reduce(
                (events, event) => mergeIncomingEvent(events, event),
                replayFromStart ? current.events.filter((event) => !event.partial) : current.events
              ),
              running: detail.running,
              error: null,
              announcement: detail.running ? "AI 仍在后台生成回答" : "",
            }));
            setSessionRunning(sessionId, detail.running);
            if (!detail.running) {
              const finalResponse = await tukaFetch(
                activeTargetRef.current,
                `sessions/${encodeURIComponent(sessionId)}`,
                {
                  headers: { Accept: "application/json" },
                  signal: controller.signal,
                }
              );
              if (!finalResponse.ok) {
                throw new Error(await responseError(finalResponse));
              }
              const finalETag = finalResponse.headers.get("ETag");
              const finalDetail = extractSessionDetail(
                await finalResponse.json()
              );
              if (controller.signal.aborted) return;
              updateEarlyToolResults(sessionId, finalDetail.running ? finalDetail.earlyToolResults : null);
              if (activeSessionIdRef.current === sessionId) {
                updatePendingQuestion(finalDetail.pendingQuestion);
              }
              updateConversationView(key, (current) => ({
                ...current,
                events: finalDetail.events,
                etag: finalETag,
                imageDimensions: finalDetail.imageDimensions,
                running: finalDetail.running,
                shareUrl: finalDetail.share
                  ? finalDetail.share.url ||
                    `${window.location.origin}/share/${encodeURIComponent(finalDetail.share.token)}`
                  : null,
                error: null,
                announcement: finalDetail.running ? "AI 仍在后台生成回答" : "",
              }));
              setSessionRunning(sessionId, finalDetail.running);
              if (finalDetail.session) {
                setSessions((current) =>
                  current.map((session) =>
                    session.id === finalDetail.session?.id
                      ? finalDetail.session
                      : session
                  )
                );
              }
              if (!finalDetail.running) {
                drainQueuedMessagesRef.current(key);
                break;
              }
              cursor = 0;
            }
          } catch (error) {
            if (
              controller.signal.aborted ||
              (error as { name?: string }).name === "AbortError"
            ) {
              break;
            }
            const message =
              error instanceof Error ? error.message : "恢复会话状态失败。";
            updateConversationView(key, (current) => ({
              ...current,
              running: true,
              error: `${message} 正在继续重试…`,
              announcement: "AI 仍在后台生成回答",
            }));
            setSessionRunning(sessionId, true);
          }
          await new Promise<void>((resolve) => {
            const timeoutId = window.setTimeout(resolve, 1200);
            controller.signal.addEventListener(
              "abort",
              () => {
                window.clearTimeout(timeoutId);
                resolve();
              },
              { once: true }
            );
          });
        }
      } finally {
        if (recoveryAbortRefs.current.get(key) === controller) {
          recoveryAbortRefs.current.delete(key);
          const view = conversationViewsRef.current.get(key);
          if (view && !view.running) {
            drainQueuedMessagesRef.current(key);
          }
        }
      }
    },
    [setSessionRunning, updateConversationView, updateEarlyToolResults, updatePendingQuestion]
  );
  recoverConversationRef.current = recoverConversation;

  const stopGeneration = useCallback(
    (showNotice = true) => {
      const key = activeConversationKeyRef.current;
      const activeId = activeSessionIdRef.current;
      const run = runsRef.current.get(key);
      const current =
        conversationViewsRef.current.get(key) || emptyConversationView();
      if (!run && !current.running) return;

      if (run) {
        run.controller.abort();
        runsRef.current.delete(key);
      }
      recoveryAbortRefs.current.get(key)?.abort();
      recoveryAbortRefs.current.delete(key);
      discardPendingEvents(key);
      updateConversationView(key, (view) => ({
        ...view,
        events: view.events.filter(
          (event) =>
            !event.partial &&
            (activeId !== null || event.id !== run?.optimisticEventId)
        ),
        running: false,
        announcement: "",
        error: showNotice ? "已停止本次回答。" : null,
      }));
      setSessionRunning(activeId, false);

      if (activeId) {
        // 只有显式点击停止才取消服务端 run。切换会话和新建对话不会走这里。
        void tukaFetch(
          activeTargetRef.current,
          `sessions/${encodeURIComponent(activeId)}/cancel`,
          {
            method: "POST",
          }
        ).finally(() => {
          window.setTimeout(() => void recoverConversation(activeId, key), 120);
        });
      } else {
        window.setTimeout(() => drainQueuedMessagesRef.current(key), 0);
      }
    },
    [
      discardPendingEvents,
      recoverConversation,
      setSessionRunning,
      updateConversationView,
    ]
  );

  const resetConversation = useCallback(() => {
    composerHistoryRef.current = null;
    persistActiveConversationScroll();
    detailAbortRef.current?.abort();
    detailAbortRef.current = null;
    pendingExternalRunSessionIdRef.current = null;
    const key = makeDraftKey();
    const view = emptyConversationView();
    conversationViewsRef.current.set(key, view);
    activeConversationKeyRef.current = key;
    activeSessionIdRef.current = null;
    setActiveSessionId(null);
    updatePendingQuestion(null);
    setQuestionError(null);
    applyActiveView(view);
    setConversationLoading(false);
    setDrawerOpen(false);
    setSessionQuery("");
    setRenamingId(null);
    setSelectedModel(defaultModelRef.current);
    setPendingImages([]);
    setPendingFiles([]);
    setImageError(null);
    setShowScrollBottom(false);
    followOutputRef.current = true;
    pendingConversationScrollRef.current = null;
    scrollReadyKeyRef.current = key;
    requestAnimationFrame(() => {
      if (messageListRef.current) messageListRef.current.scrollTop = 0;
      textareaRef.current?.focus();
    });
  }, [applyActiveView, persistActiveConversationScroll, updatePendingQuestion]);

  const startNewConversation = useCallback(() => {
    resetConversation();
    navigate("/agent");
  }, [navigate, resetConversation]);

  useEffect(() => {
    const handleShortcut = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        startNewConversation();
      }
    };
    document.addEventListener("keydown", handleShortcut);
    return () => document.removeEventListener("keydown", handleShortcut);
  }, [startNewConversation]);

  const [rollingBack, setRollingBack] = useState(false);
  const rollbackBusyRef = useRef(false);
  const rollbackKeyRef = useRef<string | null>(null);
  const rollbackTurn = useCallback(async (event: AgentEvent) => {
    const id = activeSessionIdRef.current;
    if (!id || rollbackBusyRef.current) return;
    if (!window.confirm("停止当前生成，删除这轮提问、回答及后续全部对话，清空待发送消息，并将问题和附件恢复到输入框？当前草稿将被替换。已执行的工具操作和已保存的长期记忆不会撤销。")) return;
    rollbackBusyRef.current = true;
    setRollingBack(true);
    const key = sessionKey(id);
    rollbackKeyRef.current = key;
    const oldRun = runsRef.current.get(key);
    runsRef.current.delete(key);
    oldRun?.controller.abort();
    recoveryAbortRefs.current.get(key)?.abort();
    recoveryAbortRefs.current.delete(key);
    discardPendingEvents(key);
    updateConversationView(key, current => ({
      ...current, queuedMessages: [], running: false,
      announcement: "正在停止生成并回滚…", error: null,
    }));
    let failed = false;
    try {
      const response = await tukaFetch(
        activeTargetRef.current,
        `sessions/${encodeURIComponent(id)}/rollback`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ eventId: event.id }),
        }
      );
      if (!response.ok) throw new Error(await responseError(response));
      const detail = extractSessionDetail(await response.json());
      setSessionRunning(id, false);
      updateConversationView(key, (current) => ({
        ...emptyConversationView(),
        shareUrl: current.shareUrl,
        events: detail.events,
        imageDimensions: detail.imageDimensions,
      }));
      if (activeSessionIdRef.current === id) {
        setInput(event.parts.filter(p => p.type === "text").map(p => p.text || "").join(""));
        const attachments = event.parts.filter(p => p.url).map(p => ({
          id: makeLocalId(), name: p.name || "附件", mimeType: p.mimeType || "application/octet-stream", url: p.url!, size: 0,
          type: p.type,
        }));
        setPendingImages(attachments.filter(p => p.type === "image"));
        setPendingFiles(attachments.filter(p => p.type === "file"));
      }
      void loadSessions(true);
    } catch (error) {
      failed = true;
      updateConversationView(key, current => ({ ...current, announcement: "", error: error instanceof Error ? error.message : "回滚失败" }));
    } finally {
      rollbackKeyRef.current = null;
      rollbackBusyRef.current = false;
      setRollingBack(false);
      if (failed) void recoverConversation(id, key);
    }
  }, [
    discardPendingEvents,
    loadSessions,
    recoverConversation,
    setSessionRunning,
    updateConversationView,
  ]);

  const selectSession = useCallback(
    async (sessionId: string) => {
      setPendingImages([]);
      setPendingFiles([]);
      setImageError(null);
      if (sessionId === activeSessionIdRef.current) {
        setDrawerOpen(false);
        return;
      }

      composerHistoryRef.current = null;
      persistActiveConversationScroll();
      detailAbortRef.current?.abort();
      const controller = new AbortController();
      detailAbortRef.current = controller;
      const key = sessionKey(sessionId);
      activeConversationKeyRef.current = key;
      activeSessionIdRef.current = sessionId;
      updatePendingQuestion(null);
      setQuestionError(null);
      pendingExternalRunSessionIdRef.current = null;
      setActiveSessionId(sessionId);
      const cached =
        conversationViewsRef.current.get(key) || emptyConversationView();
      conversationViewsRef.current.set(key, cached);
      applyActiveView(cached);
      setDrawerOpen(false);
      setRenamingId(null);
      const hasCachedEvents = cached.events.length > 0;
      if (!hasCachedEvents) {
        setShowScrollBottom(false);
        followOutputRef.current = false;
        pendingConversationScrollRef.current = null;
        scrollReadyKeyRef.current = null;
      }

      if (runsRef.current.has(key) || recoveryAbortRefs.current.has(key)) {
        void refreshPendingQuestions(sessionId);
        queueConversationScroll(key, cached, cached.events, cached.running);
        setConversationLoading(false);
        return;
      }
      if (hasCachedEvents) {
        // Stale-while-revalidate: render cached conversation immediately while revalidating with ETag.
        queueConversationScroll(key, cached, cached.events, cached.running);
        setConversationLoading(false);
      } else {
        setConversationLoading(true);
      }

      const target = activeTargetRef.current;
      const epoch = targetEpochRef.current;
      const requestHeaders: Record<string, string> = {
        Accept: "application/json",
      };
      if (hasCachedEvents && cached.etag) {
        requestHeaders["If-None-Match"] = cached.etag;
      }
      try {
        const response = await tukaFetch(
          target,
          `sessions/${encodeURIComponent(sessionId)}`,
          {
            headers: requestHeaders,
            signal: controller.signal,
          }
        );
        if (response.status === 304) {
          if (
            detailAbortRef.current !== controller ||
            targetEpochRef.current !== epoch
          ) {
            return;
          }
          const deferredRun =
            pendingExternalRunSessionIdRef.current === sessionId;
          if (deferredRun) {
            pendingExternalRunSessionIdRef.current = null;
          }
          if (cached.running || deferredRun) {
            void recoverConversation(sessionId, key);
          } else {
            drainQueuedMessagesRef.current(key);
          }
          return;
        }
        if (!response.ok) throw new Error(await responseError(response));
        const nextETag = response.headers.get("ETag");
        const payload: unknown = await response.json();
        if (
          detailAbortRef.current !== controller ||
          targetEpochRef.current !== epoch
        ) {
          return;
        }
        const detail = extractSessionDetail(payload);
        updateEarlyToolResults(sessionId, detail.running ? detail.earlyToolResults : null);
        if (detail.session) {
          applySelectedProject(detail.session.projectId || "");
        }
        if (activeSessionIdRef.current === sessionId) {
          updatePendingQuestion(detail.pendingQuestion);
          setQuestionError(null);
        }
        const currentView =
          conversationViewsRef.current.get(key) || emptyConversationView();
        const unchangedCached =
          hasCachedEvents &&
          currentView.events.length === detail.events.length &&
          currentView.events[currentView.events.length - 1]?.id ===
            detail.events[detail.events.length - 1]?.id &&
          currentView.running === detail.running;
        if (!unchangedCached) {
          queueConversationScroll(
            key,
            currentView,
            detail.events,
            detail.running
          );
        }
        updateConversationView(key, (current) => ({
          ...current,
          events: detail.events,
          etag: nextETag,
          imageDimensions: detail.imageDimensions,
          running: detail.running,
          shareUrl: detail.share
            ? detail.share.url ||
              `${window.location.origin}/share/${encodeURIComponent(detail.share.token)}`
            : null,
          error: null,
          announcement: detail.running ? "AI 仍在后台生成回答" : "",
        }));
        setSessionRunning(sessionId, detail.running);
        if (detail.session) {
          setSessions((current) =>
            current.map((session) =>
              session.id === detail.session?.id ? detail.session : session
            )
          );
        }
        const deferredRun =
          pendingExternalRunSessionIdRef.current === sessionId;
        if (deferredRun) {
          pendingExternalRunSessionIdRef.current = null;
        }
        if (detail.running || deferredRun) {
          void recoverConversation(sessionId, key);
        } else {
          drainQueuedMessagesRef.current(key);
        }
      } catch (error) {
        if (
          !isAbortError(error) &&
          !controller.signal.aborted &&
          detailAbortRef.current === controller &&
          targetEpochRef.current === epoch
        ) {
          queueConversationScroll(key, cached, cached.events, cached.running);
          updateConversationView(key, (current) => ({
            ...current,
            error: error instanceof Error ? error.message : "加载会话失败。",
          }));
        }
      } finally {
        if (detailAbortRef.current === controller) {
          detailAbortRef.current = null;
          setConversationLoading(false);
        }
      }
    },
    [
      applyActiveView,
      applySelectedProject,
      persistActiveConversationScroll,
      queueConversationScroll,
      recoverConversation,
      refreshPendingQuestions,
      setSessionRunning,
      updateConversationView,
      updateEarlyToolResults,
      updatePendingQuestion,
    ]
  );

  useEffect(() => {
    if (!targetsHydrated) return;
    if (routeSessionId) {
      void selectSession(routeSessionId);
    } else if (activeSessionIdRef.current) {
      resetConversation();
    }
  }, [resetConversation, routeSessionId, selectSession, targetsHydrated]);

  const handleStreamPacket = useCallback(
    (run: SessionRun, packet: StreamPacket) => {
      if (packet.type === "session") {
        const record = asRecord(packet.data);
        const sessionId = firstString(record, [
          "sessionId",
          "session_id",
          "id",
        ]);
        if (!sessionId) return;
        const title = firstString(record, ["title"]) || EMPTY_SESSION_TITLE;
        const packetModel = firstString(record, ["model"]);
        const model = parseAgentModel(packetModel);
        const previousKey = run.key;
        const nextKey = sessionKey(sessionId);
        flushPendingEvents();
        run.sessionId = sessionId;

        if (previousKey !== nextKey) {
          const previousView =
            conversationViewsRef.current.get(previousKey) ||
            emptyConversationView();
          conversationViewsRef.current.set(nextKey, previousView);
          conversationViewsRef.current.delete(previousKey);
          if (scrollReadyKeyRef.current === previousKey) {
            scrollReadyKeyRef.current = nextKey;
          }
          if (pendingConversationScrollRef.current?.key === previousKey) {
            pendingConversationScrollRef.current = {
              ...pendingConversationScrollRef.current,
              key: nextKey,
            };
          }
          if (runsRef.current.get(previousKey) === run) {
            runsRef.current.delete(previousKey);
            runsRef.current.set(nextKey, run);
          }
          run.key = nextKey;
          if (activeConversationKeyRef.current === previousKey) {
            activeConversationKeyRef.current = nextKey;
            activeSessionIdRef.current = sessionId;
            setActiveSessionId(sessionId);
            navigate(sessionPath(sessionId), { replace: true });
          }
        }

        setSessionRunning(sessionId, true);
        sessionListRequestRef.current += 1;
        setSessionsLoading(false);
        setSessionsLoadingMore(false);
        setSessions((current) => {
          const existing = current.find((session) => session.id === sessionId);
          const nextSession: ChatSession = {
            ...existing,
            id: sessionId,
            title,
            updatedAt: new Date().toISOString(),
            model: model || existing?.model,
            projectId:
              existing?.projectId ||
              selectedProjectIdRef.current ||
              undefined,
          };
          return [
            nextSession,
            ...current.filter((session) => session.id !== sessionId),
          ].filter((session) => !starredOnlyRef.current || session.starred);
        });
        return;
      }

      if (packet.type === "event") {
        const incoming = normalizeEvent(packet.data, makeLocalId());
        if (incoming) {
          const pending = pendingEventsRef.current.get(run.key) || [];
          pending.push(incoming);
          pendingEventsRef.current.set(run.key, pending);
          const urgent =
            !incoming.partial ||
            incoming.reset === true ||
            incoming.error != null;
          scheduleEventFlush(urgent);
          if (
            run.sessionId &&
            incoming.parts.some(
              (p) => p.type === "tool_call" && p.name === "ask_user"
            )
          ) {
            const sessionId = run.sessionId;
            const now = Date.now();
            const last = askUserRefreshAtRef.current;
            if (!last || last.sessionId !== sessionId || now - last.at > 1500) {
              askUserRefreshAtRef.current = { sessionId, at: now };
              void refreshPendingQuestions(sessionId);
              // broker.Ask is registered after the function-call event is
              // streamed, so retry shortly in case the first GET races.
              window.setTimeout(() => {
                if (activeSessionIdRef.current === sessionId) {
                  void refreshPendingQuestions(sessionId);
                }
              }, 400);
              window.setTimeout(() => {
                if (activeSessionIdRef.current === sessionId) {
                  void refreshPendingQuestions(sessionId);
                }
              }, 1600);
            }
          }
        }
        return;
      }

      if (packet.type === "error") {
        updateConversationView(run.key, (current) => ({
          ...current,
          error: formatAgentError(packet.data),
        }));
      }
    },
    [
      flushPendingEvents,
      navigate,
      refreshPendingQuestions,
      scheduleEventFlush,
      setSessionRunning,
      updateConversationView,
    ]
  );

  const addAttachmentFiles = useCallback(
    async (files: File[]) => {
      if (files.length === 0) return;
      if (imageUploadInFlightRef.current) {
        setImageError("附件正在上传，请稍候。");
        return;
      }
      if (!checkModelSupportsImages(composerModel)) {
        setImageError("当前模型不支持图片输入。");
        return;
      }

      const availableSlots =
        MAX_ATTACHMENTS_PER_TURN - pendingImages.length - pendingFiles.length;
      if (availableSlots <= 0) {
        setImageError("每条消息最多上传 4 个附件。");
        return;
      }

      imageUploadInFlightRef.current = true;
      setReadingImages(files.some((file) => imageMimeType(file.name, file.type) !== null));
      setReadingFiles(files.some((file) => imageMimeType(file.name, file.type) === null));
      setImageError(null);
      const imageAdditions: PendingImage[] = [];
      const fileAdditions: PendingFile[] = [];
      let totalBytes = [...pendingImages, ...pendingFiles].reduce(
        (sum, attachment) => sum + attachment.size,
        0
      );
      let nextError =
        files.length > availableSlots ? "每条消息最多上传 4 个附件。" : null;
      try {
        for (const file of files.slice(0, availableSlots)) {
          const resolvedImageType = imageMimeType(file.name, file.type);
          const isImage = resolvedImageType !== null;
          const documentType = isImage ? null : documentMimeType(file.name);
          if (!isImage && !checkModelSupportsFiles(composerModel)) {
            nextError = "当前模型仅支持上传图片。";
            continue;
          }
          if (!isImage && !documentType) {
            nextError = `仅支持 JPEG、PNG、WebP、GIF 图片或 ${DOCUMENT_FORMAT_LABEL}。`;
            continue;
          }
          if (file.size <= 0 || file.size > MAX_ATTACHMENT_BYTES) {
            nextError = "单个附件不能超过 10 MiB。";
            continue;
          }
          if (totalBytes + file.size > MAX_IMAGE_TOTAL_BYTES) {
            nextError = "每条消息的附件总大小不能超过 20 MiB。";
            continue;
          }
          try {
            const body = new FormData();
            body.append("file", file, file.name || "image");
            const response = await tukaFetch(activeTargetRef.current, "media", {
              method: "POST",
              body,
            });
            if (!response.ok) throw new Error(await responseError(response));
            const rawUploaded = (await response.json()) as {
              media?: Record<string, unknown>;
              name?: unknown;
              mimeType?: unknown;
              uri?: unknown;
              url?: unknown;
              size?: unknown;
            };
            const uploaded = (rawUploaded.media ?? rawUploaded) as Record<
              string,
              unknown
            >;
            const uploadedRef =
              typeof uploaded.uri === "string" && uploaded.uri.trim()
                ? uploaded.uri.trim()
                : typeof uploaded.url === "string" && uploaded.url.trim()
                  ? uploaded.url.trim()
                  : "";
            const uploadedMime =
              typeof uploaded.mimeType === "string" && uploaded.mimeType.trim()
                ? uploaded.mimeType.trim()
                : resolvedImageType || documentType || file.type || "application/octet-stream";
            const uploadedSize =
              typeof uploaded.size === "number" ? uploaded.size : file.size;
            if (!uploadedRef) {
              throw new Error("附件上传响应无效。");
            }
            const addition = {
              id: makeLocalId(),
              name:
                typeof uploaded.name === "string" && uploaded.name.trim()
                  ? uploaded.name.trim()
                  : file.name || (isImage ? "image" : "file"),
              mimeType: uploadedMime,
              url: uploadedRef,
              size: uploadedSize,
            };
            if (isImage) imageAdditions.push(addition);
            else fileAdditions.push(addition);
            totalBytes += file.size;
          } catch (error) {
            nextError =
              error instanceof Error ? error.message : "读取附件失败。";
          }
        }
        if (imageAdditions.length > 0) {
          setPendingImages((current) =>
            [...current, ...imageAdditions].slice(0, MAX_ATTACHMENTS_PER_TURN)
          );
        }
        if (fileAdditions.length > 0 && checkModelSupportsFiles(composerModelRef.current)) {
          setPendingFiles((current) =>
            [...current, ...fileAdditions].slice(0, MAX_ATTACHMENTS_PER_TURN)
          );
        } else if (fileAdditions.length > 0) {
          nextError = "当前模型仅支持上传图片。";
        }
        setImageError(nextError);
      } finally {
        imageUploadInFlightRef.current = false;
        setReadingImages(false);
        setReadingFiles(false);
      }
    },
    [checkModelSupportsFiles, checkModelSupportsImages, composerModel, pendingFiles, pendingImages]
  );

  const handleAttachmentSelection = useCallback(
    (event: ChangeEvent<HTMLInputElement>) => {
      const files = Array.from(event.currentTarget.files || []);
      event.currentTarget.value = "";
      void addAttachmentFiles(files);
    },
    [addAttachmentFiles]
  );

  const handleComposerPaste = useCallback(
    (event: ReactClipboardEvent<HTMLTextAreaElement>) => {
      const files = Array.from(event.clipboardData.items)
        .filter(
          (item) =>
            item.kind === "file" && item.type.toLowerCase().startsWith("image/")
        )
        .map((item) => item.getAsFile())
        .filter((file): file is File => file !== null);
      if (files.length === 0) return;

      // Copying an image from a browser can also put its URL/HTML on the
      // clipboard. Once an image is present, treat this as an image paste so
      // the textarea does not receive that incidental text representation.
      event.preventDefault();
      void addAttachmentFiles(files);
    },
    [addAttachmentFiles]
  );

  const removePendingImage = useCallback((id: string) => {
    setPendingImages((current) => current.filter((image) => image.id !== id));
    setImageError(null);
  }, []);

  const removePendingFile = useCallback((id: string) => {
    setPendingFiles((current) => current.filter((file) => file.id !== id));
    setImageError(null);
  }, []);

  const startMessage = useCallback(
    async (initialKey: string, queuedMessage: QueuedMessage) => {
      const { message, images, files, model } = queuedMessage;
      const initialSessionId = sessionIdFromKey(initialKey);
      const initialView =
        conversationViewsRef.current.get(initialKey) || emptyConversationView();
      if (
        (!message && images.length === 0 && files.length === 0) ||
        initialView.running
      ) {
        return;
      }
      if (
        (images.length > 0 || files.length > 0) &&
        !checkModelSupportsImages(model)
      ) {
        updateConversationView(initialKey, (current) => ({
          ...current,
          error: "当前模型不支持附件输入。",
        }));
        return;
      }
      if (files.length > 0 && !checkModelSupportsFiles(model)) {
        updateConversationView(initialKey, (current) => ({
          ...current,
          error: "当前模型仅支持上传图片。",
        }));
        return;
      }

      const requestPayload = {
        ...(initialSessionId ? { sessionId: initialSessionId } : {}),
        ...(!initialSessionId ? { model } : {}),
        message,
        ...(images.length > 0
          ? {
              images: images.map(({ name, mimeType, url }) => ({
                name,
                mimeType,
                url,
              })),
            }
          : {}),
        ...(files.length > 0
          ? {
              files: files.map(({ name, mimeType, url }) => ({
                name,
                mimeType,
                url,
              })),
            }
          : {}),
      };
      const serializedPayload = JSON.stringify(requestPayload);
      const requestLimit = 64 * 1024;
      if (
        new TextEncoder().encode(serializedPayload).byteLength > requestLimit
      ) {
        updateConversationView(initialKey, (current) => ({
          ...current,
          error: "消息或附件数据过大，请缩小后重试。",
        }));
        return;
      }

      const optimisticParts: AgentPart[] = [
        ...(message ? [{ type: "text" as const, text: message }] : []),
        ...images.map((image) => ({
          type: "image" as const,
          name: image.name,
          mimeType: image.mimeType,
          url: image.url,
        })),
        ...files.map((file) => ({
          type: "file" as const,
          name: file.name,
          mimeType: file.mimeType,
          url: file.url,
        })),
      ];

      const optimisticEvent: AgentEvent = {
        id: makeLocalId(),
        author: "user",
        partial: false,
        timestamp: Date.now(),
        parts: optimisticParts,
        local: true,
        occurrenceIds: [],
      };
      followOutputRef.current = true;
      updateConversationView(initialKey, (current) => ({
        ...current,
        events: [...current.events, optimisticEvent],
        running: true,
        error: null,
        announcement: "AI 正在生成回答",
      }));
      setSessionRunning(initialSessionId, true);

      const controller = new AbortController();
      const run: SessionRun = {
        key: initialKey,
        sessionId: initialSessionId,
        controller,
        optimisticEventId: optimisticEvent.id,
      };
      runsRef.current.set(initialKey, run);
      let streamAccepted = false;
      let completedSuccessfully = false;
      let needsRecovery = false;

      let httpStatus: number | undefined;
      try {
        const response = await tukaFetch(activeTargetRef.current, "run_sse", {
          method: "POST",
          headers: {
            Accept: "text/event-stream",
            "Content-Type": "application/json",
          },
          body: serializedPayload,
          signal: controller.signal,
        });
        httpStatus = response.status;

        if (!response.ok) throw new Error(await responseError(response));
        streamAccepted = true;
        let completed = false;
        let streamReportedError = false;
        await consumeEventStream(response, (packet) => {
          if (runsRef.current.get(run.key) !== run) return;
          if (packet.type === "done") completed = true;
          if (packet.type === "error") streamReportedError = true;
          handleStreamPacket(run, packet);
        });
        if (runsRef.current.get(run.key) !== run) return;
        flushPendingEvents();
        if (streamReportedError) {
          updateConversationView(run.key, (current) => ({
            ...current,
            events: current.events.filter((event) => !event.partial),
          }));
          if (!run.sessionId) {
            updateConversationView(run.key, (current) => ({
              ...current,
              events: current.events.filter(
                (event) => event.id !== optimisticEvent.id
              ),
            }));
          }
        } else if (!completed) {
          updateConversationView(run.key, (current) => ({
            ...current,
            events: current.events.filter((event) => !event.partial),
          }));
          if (run.sessionId) {
            needsRecovery = true;
          } else {
            updateConversationView(run.key, (current) => ({
              ...current,
              events: current.events.filter(
                (event) => event.id !== optimisticEvent.id
              ),
            }));
          }
          updateConversationView(run.key, (current) => ({
            ...current,
            error: "连接意外中断，正在等待后台回答完成。",
          }));
        } else {
          completedSuccessfully = true;
        }
      } catch (error) {
        if (runsRef.current.get(run.key) !== run) return;
        if ((error as { name?: string }).name !== "AbortError") {
          if (
            !streamAccepted &&
            activeConversationKeyRef.current === initialKey
          ) {
            setPendingImages((current) =>
              [...images, ...current].slice(0, MAX_ATTACHMENTS_PER_TURN)
            );
            setPendingFiles((current) => [...files, ...current]);
          }
          flushPendingEvents();
          updateConversationView(run.key, (current) => ({
            ...current,
            events: current.events.filter(
              (event) =>
                !event.partial &&
                (streamAccepted || event.id !== optimisticEvent.id)
            ),
          }));
          if (streamAccepted && run.sessionId) {
            needsRecovery = true;
          }
          if (
            !streamAccepted &&
            (httpStatus === 401 ||
              httpStatus === 403 ||
              isConnectivityFailure(error, httpStatus)) &&
            !targetProbeAbortRef.current
          ) {
            bootstrapTargetRef.current?.({
              quiet: true,
              forceReloadSessions: false,
            });
          }
          updateConversationView(run.key, (current) => ({
            ...current,
            error:
              error instanceof Error ? error.message : "发送消息失败，请重试。",
          }));
        }
      } finally {
        if (runsRef.current.get(run.key) === run) {
          runsRef.current.delete(run.key);
          updateConversationView(run.key, (current) => ({
            ...current,
            running: needsRecovery,
            announcement: completedSuccessfully
              ? "AI 回答已完成"
              : needsRecovery
              ? "AI 仍在后台生成回答"
              : "",
          }));
          setSessionRunning(run.sessionId, needsRecovery);
          void loadSessions(true);
          if (needsRecovery && run.sessionId) {
            void recoverConversation(run.sessionId, run.key);
          } else {
            window.setTimeout(
              () => drainQueuedMessagesRef.current(run.key),
              0
            );
          }
        }
      }
    },
    [
      flushPendingEvents,
      handleStreamPacket,
      loadSessions,
      recoverConversation,
      setSessionRunning,
      updateConversationView,
    ]
  );

  const drainQueuedMessage = useCallback(
    (key: string) => {
      const view =
        conversationViewsRef.current.get(key) || emptyConversationView();
      if (
        rollbackKeyRef.current === key ||
        view.running ||
        runsRef.current.has(key) ||
        recoveryAbortRefs.current.has(key)
      ) {
        return;
      }
      const nextMessage = view.queuedMessages[0];
      if (!nextMessage) return;
      if (editingQueuedMessageIdRef.current === nextMessage.id) return;
      updateConversationView(key, (current) => ({
        ...current,
        queuedMessages: current.queuedMessages.slice(1),
      }));
      void startMessage(key, nextMessage);
    },
    [startMessage, updateConversationView]
  );
  drainQueuedMessagesRef.current = drainQueuedMessage;

  const editQueuedMessage = useCallback((queuedMessage: QueuedMessage) => {
    editingQueuedMessageIdRef.current = queuedMessage.id;
    setEditingQueuedMessageId(queuedMessage.id);
    setQueuedMessageDraft(queuedMessage.message);
  }, []);

  const cancelQueuedMessageEdit = useCallback(() => {
    const key = activeConversationKeyRef.current;
    editingQueuedMessageIdRef.current = null;
    setEditingQueuedMessageId(null);
    setQueuedMessageDraft("");
    window.setTimeout(() => drainQueuedMessagesRef.current(key), 0);
  }, []);

  const saveQueuedMessageEdit = useCallback(
    (id: string) => {
      const key = activeConversationKeyRef.current;
      const nextMessage = queuedMessageDraft.trim();
      const queuedMessage = conversationViewsRef.current
        .get(key)
        ?.queuedMessages.find((item) => item.id === id);
      if (
        !queuedMessage ||
        (!nextMessage &&
          queuedMessage.images.length === 0 &&
          queuedMessage.files.length === 0)
      ) {
        return;
      }
      updateConversationView(key, (current) => ({
        ...current,
        queuedMessages: current.queuedMessages.map((item) =>
          item.id === id ? { ...item, message: nextMessage } : item
        ),
      }));
      cancelQueuedMessageEdit();
    },
    [cancelQueuedMessageEdit, queuedMessageDraft, updateConversationView]
  );

  const deleteQueuedMessage = useCallback(
    (id: string) => {
      const key = activeConversationKeyRef.current;
      updateConversationView(key, (current) => ({
        ...current,
        queuedMessages: current.queuedMessages.filter(
          (item) => item.id !== id
        ),
      }));
      if (editingQueuedMessageId === id) cancelQueuedMessageEdit();
      else window.setTimeout(() => drainQueuedMessagesRef.current(key), 0);
    },
    [
      cancelQueuedMessageEdit,
      editingQueuedMessageId,
      updateConversationView,
    ]
  );

  useEffect(() => {
    if (
      editingQueuedMessageId &&
      !queuedMessages.some((item) => item.id === editingQueuedMessageId)
    ) {
      cancelQueuedMessageEdit();
    }
  }, [cancelQueuedMessageEdit, editingQueuedMessageId, queuedMessages]);

  const sendMessage = useCallback(
    (rawMessage: string, preserveDraft = false) => {
      const message = rawMessage.trim();
      if (rollbackBusyRef.current) return;
      const images = pendingImages;
      const files = pendingFiles;
      const key = activeConversationKeyRef.current;
      const view =
        conversationViewsRef.current.get(key) || emptyConversationView();
      if (
        (!message && images.length === 0 && files.length === 0) ||
        readingImages ||
        readingFiles ||
        conversationLoading
      ) {
        return;
      }
      if (
        (images.length > 0 || files.length > 0) &&
        !checkModelSupportsImages(composerModel)
      ) {
        setImageError("当前模型不支持附件输入。");
        return;
      }
      if (files.length > 0 && !checkModelSupportsFiles(composerModel)) {
        setImageError("当前模型仅支持上传图片。");
        return;
      }

      const queuedMessage: QueuedMessage = {
        id: makeLocalId(),
        message,
        images,
        files,
        model: composerModel,
      };
      const sessionId = sessionIdFromKey(key);
      const serializedPayload = JSON.stringify({
        ...(sessionId
          ? { sessionId }
          : {
              model: composerModel,
              ...(selectedProjectIdRef.current
                ? { projectId: selectedProjectIdRef.current }
                : {}),
            }),
        message,
        ...(images.length > 0
          ? {
              images: images.map(({ name, mimeType, url }) => ({
                name,
                mimeType,
                url,
              })),
            }
          : {}),
        ...(files.length > 0
          ? {
              files: files.map(({ name, mimeType, url }) => ({
                name,
                mimeType,
                url,
              })),
            }
          : {}),
      });
      if (new TextEncoder().encode(serializedPayload).byteLength > 64 * 1024) {
        setImageError("消息或附件数据过大，请缩小后重试。");
        return;
      }

      if (!preserveDraft) {
        composerHistoryRef.current = null;
        setInput("");
      }
      setPendingImages([]);
      setPendingFiles([]);
      setImageError(null);
      if (view.running || view.queuedMessages.length > 0) {
        if (
          sessionId &&
          message &&
          images.length === 0 &&
          files.length === 0 &&
          (pendingQuestionRef.current?.sessionId === sessionId ||
            Array.from(buildToolExecutionIndex(view.events, earlyToolResultsBySession.get(sessionId)).byCallLocation.values())
              .some((execution) => execution.call?.name === "ask_user" && execution.result === null))
        ) {
          const epoch = targetEpochRef.current;
          void (async () => {
            const outcome = await answerPendingQuestionWithText(
              sessionId,
              message
            );
            if (epoch !== targetEpochRef.current || outcome === "answered") return;
            if (outcome === "failed") {
              if (activeConversationKeyRef.current === key) setInput(rawMessage);
              return;
            }
            updateConversationView(key, (current) => ({
              ...current,
              queuedMessages: [...current.queuedMessages, queuedMessage],
              error: null,
            }));
            drainQueuedMessage(key);
          })();
          return;
        }
        updateConversationView(key, (current) => ({
          ...current,
          queuedMessages: [...current.queuedMessages, queuedMessage],
          error: null,
        }));
        drainQueuedMessage(key);
        return;
      }
      void startMessage(key, queuedMessage);
    },
    [
      answerPendingQuestionWithText,
      composerModel,
      conversationLoading,
      drainQueuedMessage,
      earlyToolResultsBySession,
      pendingFiles,
      pendingImages,
      readingFiles,
      readingImages,
      startMessage,
      updateConversationView,
    ]
  );
  const cards = useMemo(() => workCards(toolExecutions, events), [toolExecutions, events]);
  const reviewingPlan = planModeRequested;
  const pendingPlan = reviewingPlan ? cards.find((card) => card.status === "pending") : undefined;
  const [switchingMode, setSwitchingMode] = useState(false);
  const exitPlan = async () => {
    const id = activeSessionId;
    if (!id || switchingMode) return;
    const key = sessionKey(id);
    setSwitchingMode(true);
    try {
      const response = await tukaFetch(activeTargetRef.current, `sessions/${encodeURIComponent(id)}/work-mode`, {
        method: "PATCH", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ mode: "auto", ticket: pendingPlan?.ticket }),
      });
      if (!response.ok) throw new Error(await responseError(response));
      const detail = extractSessionDetail(await response.json());
      if (!runsRef.current.has(key)) updateConversationView(key, current => ({ ...current, events: detail.events }));
    } catch (error) {
      updateConversationView(key, current => ({ ...current, error: error instanceof Error ? error.message : "切换失败，请升级服务端" }));
    } finally { setSwitchingMode(false); }
  };
  const review = {
    disabled: running || !!pendingQuestion || !!pendingImages.length || !!pendingFiles.length ||
      readingImages || readingFiles || conversationLoading || rollingBack,
    hasDraft: !!input.trim(),
    approve: (card: WorkCard) => {
      if (card.ticket && !review.disabled) sendMessage(approvalCommand(card.ticket, input));
    },
    comment: (card: WorkCard, quote?: string) => {
      setInput(draft => {
        const prefix = card.artifactId ? `/plan @artifact:${card.artifactId}:${card.revision} ` : "";
        return prefix + (quote ? `关于「${quote}」，请修改：` : "") + draft.replace(/^\/plan (?:@artifact:\S+ )?/, "");
      });
      textareaRef.current?.focus();
    },
  };

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    void sendMessage(input);
  };

  const handleComposerKeyDown = (
    event: ReactKeyboardEvent<HTMLTextAreaElement>
  ) => {
    if (event.nativeEvent.isComposing) return;
    if (
      (event.key === "ArrowUp" || event.key === "ArrowDown") &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.shiftKey
    ) {
      let history = composerHistoryRef.current;
      if (!history && event.key === "ArrowUp" && input.length === 0) {
        const messages = events
          .filter((item) => item.author === "user")
          .map((item) =>
            item.parts
              .filter((part) => part.type === "text" && part.text)
              .map((part) => part.text)
              .join("\n")
              .trim()
          )
          .filter(Boolean);
        if (messages.length === 0) return;
        history = { messages, index: messages.length };
        composerHistoryRef.current = history;
      }
      if (history) {
        event.preventDefault();
        history.index = Math.max(
          0,
          Math.min(
            history.messages.length,
            history.index + (event.key === "ArrowUp" ? -1 : 1)
          )
        );
        const message = history.messages[history.index] ?? "";
        setInput(message);
        if (history.index === history.messages.length) {
          composerHistoryRef.current = null;
        }
        window.requestAnimationFrame(() => {
          const textarea = textareaRef.current;
          textarea?.setSelectionRange(message.length, message.length);
        });
      }
      return;
    }
    if (
      event.key === "Enter" &&
      !event.shiftKey &&
      !event.nativeEvent.isComposing
    ) {
      event.preventDefault();
      event.currentTarget.form?.requestSubmit();
    }
  };

  const beginRename = (session: ChatSession) => {
    setRenamingId(session.id);
    setRenameValue(session.title);
    setSidebarError(null);
  };

  const saveRename = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const title = renameValue.trim();
    if (!renamingId || !title || savingTitle) return;
    setSavingTitle(true);
    try {
      const response = await tukaFetch(
        activeTargetRef.current,
        `sessions/${encodeURIComponent(renamingId)}`,
        {
          method: "PATCH",
          headers: {
            Accept: "application/json",
            "Content-Type": "application/json",
          },
          body: JSON.stringify({ title }),
        }
      );
      if (!response.ok) throw new Error(await responseError(response));
      const payload: unknown = await response.json();
      const root = asRecord(payload);
      const updated = normalizeSession(
        root?.session ?? asRecord(root?.data)?.session
      );
      sessionListRequestRef.current += 1;
      setSessionsLoading(false);
      setSessions((current) =>
        current.map((session) =>
          session.id === renamingId
            ? { ...session, ...(updated || {}), title: updated?.title || title }
            : session
        )
      );
      setRenamingId(null);
      setSidebarError(null);
    } catch (error) {
      setSidebarError(
        error instanceof Error ? error.message : "重命名失败，请重试。"
      );
    } finally {
      setSavingTitle(false);
    }
  };

  const toggleSessionStarred = async (session: ChatSession) => {
    const nextStarred = !session.starred;
    setSessions((current) =>
      current
        .map((item) =>
          item.id === session.id ? { ...item, starred: nextStarred } : item
        )
        .filter((item) => !starredOnlyRef.current || item.starred)
    );
    setSidebarError(null);
    try {
      const response = await tukaFetch(
        activeTargetRef.current,
        `sessions/${encodeURIComponent(session.id)}/navigation`,
        {
          method: "PATCH",
          headers: {
            Accept: "application/json",
            "Content-Type": "application/json",
          },
          body: JSON.stringify({ pinned: nextStarred }),
        }
      );
      if (!response.ok) throw new Error(await responseError(response));
      const payload: unknown = await response.json();
      const root = asRecord(payload);
      const updated = normalizeSession(
        root?.session ?? asRecord(root?.data)?.session
      );
      setSessions((current) =>
        current
          .map((item) =>
            item.id === session.id
              ? { ...item, ...(updated || {}), starred: updated?.starred ?? nextStarred }
              : item
          )
          .filter((item) => !starredOnlyRef.current || item.starred)
      );
    } catch (error) {
      setSessions((current) =>
        current.map((item) =>
          item.id === session.id ? { ...item, starred: session.starred } : item
        )
      );
      setSidebarError(
        error instanceof Error ? error.message : "收藏失败，请重试。"
      );
      void loadSessions(true);
    }
  };

  const confirmUnstar = async () => {
    if (!unstarTarget || unstarring) return;
    const session = unstarTarget;
    setUnstarring(true);
    try {
      await toggleSessionStarred(session);
      setUnstarTarget(null);
    } finally {
      setUnstarring(false);
    }
  };

  const confirmDelete = async () => {
    if (!deleteTarget || deleting) return;
    setDeleting(true);
    try {
      const response = await tukaFetch(
        activeTargetRef.current,
        `sessions/${encodeURIComponent(deleteTarget.id)}`,
        { method: "DELETE", headers: { Accept: "application/json" } }
      );
      if (!response.ok) throw new Error(await responseError(response));
      sessionListRequestRef.current += 1;
      setSessionsLoading(false);
      setSessions((current) =>
        current.filter((session) => session.id !== deleteTarget.id)
      );
      if (activeSessionId === deleteTarget.id) startNewConversation();
      setDeleteTarget(null);
      setSidebarError(null);
    } catch (error) {
      setSidebarError(
        error instanceof Error ? error.message : "删除会话失败，请重试。"
      );
      setDeleteTarget(null);
    } finally {
      setDeleting(false);
    }
  };

  const [exportState, setExportState] = useState<"idle" | "exporting" | "done" | "failed">("idle");
  const exportActiveSession = async () => {
    if (!activeSessionId || exportState === "exporting") return;
    setExportState("exporting");
    try {
      const response = await tukaFetch(
        activeTargetRef.current,
        `sessions/${encodeURIComponent(activeSessionId)}/export`,
        { method: "GET" }
      );
      if (!response.ok) throw new Error(await responseError(response));
      const markdown = await response.text();
      const blob = new Blob([markdown], { type: "text/markdown;charset=utf-8" });
      const blobUrl = URL.createObjectURL(blob);
      const a = document.createElement("a");
      const safeTitle = (activeSession?.title || "conversation")
        .replace(/[\\/:*?"<>|]/g, "_")
        .slice(0, 48);
      a.href = blobUrl;
      a.download = `${safeTitle}.md`;
      document.body.appendChild(a);
      a.click();
      document.body.removeChild(a);
      window.setTimeout(() => URL.revokeObjectURL(blobUrl), 30_000);
      setExportState("done");
      window.setTimeout(() => setExportState("idle"), 2000);
    } catch {
      setExportState("failed");
      window.setTimeout(() => setExportState("idle"), 2500);
    }
  };

  // Sharing mints (or reuses) the session's public link and puts it on the
  // clipboard. tuke keeps the token stable, so repeat clicks copy the same URL.
  const shareActiveSession = async () => {
    if (!activeSessionId || shareState === "sharing") return;
    setShareState("sharing");
    if (shareResetTimerRef.current !== null) {
      window.clearTimeout(shareResetTimerRef.current);
      shareResetTimerRef.current = null;
    }
    let nextState: "idle" | "copied" | "failed" = "failed";
    let url = shareLinkUrl || "";
    try {
      if (!url) {
        const response = await tukaFetch(
          activeTargetRef.current,
          `sessions/${encodeURIComponent(activeSessionId)}/share`,
          { method: "POST" }
        );
        if (!response.ok) throw new Error(await responseError(response));
        const payload = (await response.json()) as {
          url?: unknown;
          token?: unknown;
        };
        const token = typeof payload.token === "string" ? payload.token : "";
        url =
          typeof payload.url === "string" && payload.url
            ? payload.url
            : token
              ? `${window.location.origin}/share/${token}`
              : "";
      }
      if (url) {
        nextState = (await copyTextToClipboard(url)) ? "copied" : "idle";
        updateConversationView(sessionKey(activeSessionId), (current) => ({
          ...current,
          shareUrl: url,
        }));
        setShareLinkOpen(true);
        setRevokeState("idle");
      }
    } catch {
      nextState = "failed";
    }
    setShareState(nextState);
    if (nextState !== "idle" || url) {
      shareResetTimerRef.current = window.setTimeout(() => {
        setShareState("idle");
        closeShareLinkBar();
        shareResetTimerRef.current = null;
      }, 2000);
    }
  };

  // Revoking hides the share; the public link 404s immediately.
  // Sharing again restores the same URL.
  const revokeActiveShare = async () => {
    if (!activeSessionId || revokeState === "revoking") return;
    setRevokeState("revoking");
    try {
      const response = await tukaFetch(
        activeTargetRef.current,
        `sessions/${encodeURIComponent(activeSessionId)}/share`,
        { method: "DELETE" }
      );
      if (!response.ok) throw new Error(await responseError(response));
      setRevokeState("idle");
      updateConversationView(sessionKey(activeSessionId), (current) => ({
        ...current,
        shareUrl: null,
      }));
      closeShareLinkBar();
      if (shareResetTimerRef.current !== null) {
        window.clearTimeout(shareResetTimerRef.current);
      }
      setShareState("revoked");
      shareResetTimerRef.current = window.setTimeout(() => {
        setShareState("idle");
        shareResetTimerRef.current = null;
      }, 2000);
    } catch {
      setRevokeState("failed");
    }
  };

  const dialogOpen = Boolean(deleteTarget || unstarTarget || targetModalOpen);
  const tukaAssetContextValue = useMemo(
    () => ({ target: activeTarget, sessionId: activeSessionId, imageDimensions }),
    [activeTarget, activeSessionId, imageDimensions]
  );

  return (
    <TukaAssetContext.Provider value={tukaAssetContextValue}>
    <div className="agent-page gutter-bleed">
      <SiteHeader inert={dialogOpen || (isMobile && drawerOpen)} />

      <div
        className={`agent-layout ${
          activeSubagentExecution ? "has-subagent-sidebar" : ""
        }`}
      >
        {drawerOpen && (
          <button
            type="button"
            className="agent-drawer-backdrop"
            aria-label="关闭会话列表"
            aria-hidden="true"
            tabIndex={-1}
            onClick={() => setDrawerOpen(false)}
          />
        )}

        <aside
          ref={sidebarRef}
          className={`agent-sidebar ${drawerOpen ? "is-open" : ""}`}
          inert={dialogOpen || (isMobile && !drawerOpen)}
          aria-hidden={
            dialogOpen || (isMobile && !drawerOpen) ? true : undefined
          }
        >
          <div className="agent-sidebar-mobile-head">
            <span>会话</span>
            <button
              ref={drawerCloseRef}
              type="button"
              className="agent-icon-button"
              onClick={() => setDrawerOpen(false)}
              aria-label="关闭会话列表"
            >
              <XMarkIcon />
            </button>
          </div>

          <div className="agent-sidebar-nav">
            <TopNavigation variant="pill" />
          </div>

          <div className="agent-sidebar-header">
            <button
              type="button"
              className={`agent-target-switcher ${
                targetStatus === "offline" || targetStatus === "auth_error"
                  ? "is-offline"
                  : ""
              }`}
              data-testid="agent.targetSelector"
              onClick={() => {
                setInitialImportUri(null);
                setTargetModalOpen(true);
              }}
              title="切换或管理 Tuka 连接目标"
            >
              <span className="agent-target-switcher-icon" aria-hidden="true">
                {activeTarget.isDefault ? <CloudIcon /> : <ComputerDesktopIcon />}
              </span>
              <span className="agent-target-switcher-copy">
                <span className="agent-target-switcher-name">
                  {activeTarget.name}
                </span>
                <span className="agent-target-switcher-meta">
                  <span
                    className={`agent-online-dot ${
                      targetStatus === "offline" || targetStatus === "auth_error"
                        ? "is-offline"
                        : targetStatus === "checking" || targetReconnecting
                          ? "is-checking"
                          : ""
                    }`}
                    aria-hidden="true"
                  />
                  <span>
                    {targetStatus === "auth_error"
                      ? "鉴权失败"
                      : targetStatus === "offline"
                        ? targetReconnecting
                          ? "正在重连…"
                          : "连接异常"
                        : targetStatus === "checking"
                          ? "正在连接…"
                          : activeTarget.isDefault
                            ? "在线 · 云端实例"
                            : effectiveConnectionMode(activeTarget) === "direct"
                              ? "在线 · 本地直连"
                              : "在线 · 远程代理"}
                  </span>
                </span>
              </span>
              <ChevronUpDownIcon
                className="agent-target-switcher-chevron"
                aria-hidden="true"
              />
            </button>
          </div>

          <div className="agent-sidebar-body">
          <button
            ref={newChatRef}
            type="button"
            className="agent-new-chat"
            onClick={startNewConversation}
          >
            <PlusIcon aria-hidden="true" />
            <span>新建对话</span>
            <kbd>⌘ K</kbd>
          </button>

          <div className="agent-history-heading">
            <span>{starredOnly ? "收藏的对话" : "最近对话"}</span>
            <div className="agent-history-heading-actions">
              <button
                type="button"
                className={starredOnly ? "is-on" : ""}
                onClick={() => setStarredOnly((current) => !current)}
                aria-pressed={starredOnly}
                aria-label={starredOnly ? "查看全部对话" : "只看收藏的对话"}
                title={starredOnly ? "查看全部对话" : "只看收藏的对话"}
                data-testid="agent-session-filter-starred"
              >
                {starredOnly ? <StarSolidIcon /> : <StarIcon />}
              </button>
              <button
                type="button"
                onClick={() => {
                  if (
                    targetStatus === "offline" ||
                    targetStatus === "auth_error"
                  ) {
                    retryActiveTargetConnection();
                  } else {
                    void loadSessions(false, sessionQueryRef.current, {
                      retryAttempt: 0,
                      expectedEpoch: targetEpochRef.current,
                    });
                  }
                }}
                aria-label="刷新会话列表"
                title="刷新会话列表"
              >
                <ArrowPathIcon
                  className={
                    sessionsLoading || targetStatus === "checking" || targetReconnecting
                      ? "is-spinning"
                      : ""
                  }
                />
              </button>
            </div>
          </div>

          {(sessions.length > 0 || sessionQuery || starredOnly) && (
            <div className="agent-session-search">
              <MagnifyingGlassIcon aria-hidden="true" />
              <input
                value={sessionQuery}
                onChange={(event) => setSessionQuery(event.target.value)}
                placeholder="搜索对话"
                aria-label="搜索对话"
              />
              {sessionQuery && (
                <button
                  type="button"
                  onClick={() => setSessionQuery("")}
                  aria-label="清除搜索"
                >
                  <XMarkIcon />
                </button>
              )}
            </div>
          )}

          <div
            ref={sessionListElementRef}
            className="agent-session-list"
            aria-live="polite"
            onScroll={(event) => {
              const element = event.currentTarget;
              if (
                element.scrollHeight -
                  element.scrollTop -
                  element.clientHeight <
                120
              ) {
                void loadMoreSessions();
              }
            }}
          >
            {sessionsLoading ? (
              <div
                className="agent-session-skeletons"
                aria-label="正在加载会话"
              >
                <span />
                <span />
                <span />
              </div>
            ) : sessions.length === 0 &&
              (targetStatus === "offline" || targetStatus === "auth_error") ? (
              <div className="agent-no-sessions is-error">
                <ExclamationTriangleIcon aria-hidden="true" />
                <p>
                  {targetStatus === "auth_error"
                    ? "目标鉴权失败"
                    : "当前目标暂不可达"}
                </p>
                <span>
                  {targetError ||
                    "请检查目标是否在线，或切换到其他在线 Tuka 实例。"}
                </span>
                <div className="agent-no-sessions-actions">
                  <button
                    type="button"
                    className="is-primary"
                    onClick={retryActiveTargetConnection}
                    disabled={targetReconnecting}
                  >
                    {targetReconnecting ? "重连中…" : "重试连接"}
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      setInitialImportUri(null);
                      setTargetModalOpen(true);
                    }}
                  >
                    切换目标
                  </button>
                </div>
              </div>
            ) : sessions.length === 0 && sidebarError ? (
              <div className="agent-no-sessions is-error">
                <ExclamationTriangleIcon aria-hidden="true" />
                <p>会话列表加载失败</p>
                <span>{sidebarError}</span>
                <div className="agent-no-sessions-actions">
                  <button
                    type="button"
                    className="is-primary"
                    onClick={() =>
                      void loadSessions(false, sessionQueryRef.current, {
                        retryAttempt: 0,
                        expectedEpoch: targetEpochRef.current,
                      })
                    }
                  >
                    重新加载
                  </button>
                </div>
              </div>
            ) : sessions.length === 0 && sessionQuery ? (
              <div className="agent-no-sessions">
                <MagnifyingGlassIcon aria-hidden="true" />
                <p>{starredOnly ? "收藏里没有匹配的对话" : "没有匹配的对话"}</p>
                <span>换个关键词试试。</span>
              </div>
            ) : sessions.length === 0 ? (
              <div className="agent-no-sessions">
                {starredOnly ? (
                  <StarIcon aria-hidden="true" />
                ) : (
                  <ChatBubbleLeftRightIcon aria-hidden="true" />
                )}
                <p>{starredOnly ? "还没有收藏的对话" : "还没有对话"}</p>
                <span>
                  {starredOnly
                    ? "点会话右侧的星星，就能把它放到这里。"
                    : "发送第一条消息后，会话会保存在这里。"}
                </span>
              </div>
            ) : (
              <>
                {filteredSessions.map((session) => (
                  <div
                    key={session.id}
                    className={`agent-session-row ${
                      activeSessionId === session.id ? "is-active" : ""
                    } ${runningSessionIds.has(session.id) ? "is-running" : ""}${
                      session.starred ? " is-starred" : ""
                    }`}
                  >
                    {renamingId === session.id ? (
                      <form className="agent-rename-form" onSubmit={saveRename}>
                        <input
                          value={renameValue}
                          onChange={(event) =>
                            setRenameValue(event.target.value)
                          }
                          maxLength={100}
                          aria-label="会话名称"
                          autoFocus
                          onKeyDown={(event) => {
                            if (event.key === "Escape") setRenamingId(null);
                          }}
                        />
                        <button
                          type="submit"
                          disabled={!renameValue.trim() || savingTitle}
                          aria-label="保存名称"
                        >
                          <CheckIcon />
                        </button>
                        <button
                          type="button"
                          onClick={() => setRenamingId(null)}
                          aria-label="取消重命名"
                        >
                          <XMarkIcon />
                        </button>
                      </form>
                    ) : (
                      <>
                        <button
                          type="button"
                          className="agent-session-main"
                          onClick={() => {
                            applySelectedProject(session.projectId || "");
                            navigate(sessionPath(session.id));
                          }}
                        >
                          {session.starred ? (
                            <StarSolidIcon aria-hidden="true" />
                          ) : (
                            <ChatBubbleLeftRightIcon aria-hidden="true" />
                          )}
                          <span className="agent-session-copy">
                            <span className="agent-session-heading">
                              <strong>{session.title}</strong>
                              {sessionSourceLabel(session.source) ? (
                                <span className="agent-session-source">
                                  {sessionSourceLabel(session.source)}
                                </span>
                              ) : null}
                            </span>
                            <span className="agent-session-project">
                              <FolderIcon aria-hidden="true" />
                              <span>
                                {projectDisplayName(projects, session.projectId)}
                              </span>
                              {runningSessionIds.has(session.id) ? (
                                <small>正在生成…</small>
                              ) : null}
                            </span>
                          </span>
                          <time>{formatSessionTime(session.updatedAt)}</time>
                        </button>
                        <div className="agent-session-actions">
                          <button
                            type="button"
                            className={`agent-session-star ${session.starred ? "is-starred" : ""}`}
                            onClick={(event) => {
                              if (session.starred) {
                                unstarTriggerRef.current = event.currentTarget;
                                setUnstarTarget(session);
                                return;
                              }
                              void toggleSessionStarred(session);
                            }}
                            aria-pressed={Boolean(session.starred)}
                            aria-label={session.starred ? `取消收藏 ${session.title}` : `收藏 ${session.title}`}
                            title={session.starred ? "取消收藏" : "收藏"}
                            data-testid={`agent-session-star-${session.id}`}
                          >
                            {session.starred ? <StarSolidIcon /> : <StarIcon />}
                          </button>
                          <button
                            type="button"
                            onClick={() => beginRename(session)}
                            disabled={runningSessionIds.has(session.id)}
                            aria-label={`重命名 ${session.title}`}
                            title={
                              runningSessionIds.has(session.id)
                                ? "生成完成后可重命名"
                                : "重命名"
                            }
                          >
                            <PencilSquareIcon />
                          </button>
                          <button
                            type="button"
                            onClick={(event) => {
                              deleteTriggerRef.current = event.currentTarget;
                              setDeleteTarget(session);
                            }}
                            disabled={runningSessionIds.has(session.id)}
                            aria-label={`删除 ${session.title}`}
                            title={
                              runningSessionIds.has(session.id)
                                ? "生成完成后可删除"
                                : "删除"
                            }
                          >
                            <TrashIcon />
                          </button>
                        </div>
                      </>
                    )}
                  </div>
                ))}
                {sessionsHasMore && (
                  <div className="agent-load-more-sessions">
                    <button
                      type="button"
                      onClick={() => void loadMoreSessions()}
                      disabled={sessionsLoadingMore}
                    >
                      {sessionsLoadingMore ? "正在加载…" : "加载更多"}
                    </button>
                  </div>
                )}
              </>
            )}
          </div>

          {sidebarError && sessions.length > 0 && (
            <div className="agent-sidebar-error" role="alert">
              <ExclamationTriangleIcon aria-hidden="true" />
              <span>{sidebarError}</span>
              <button
                type="button"
                className="agent-sidebar-error-retry"
                onClick={() =>
                  void loadSessions(false, sessionQueryRef.current, {
                    retryAttempt: 0,
                    expectedEpoch: targetEpochRef.current,
                  })
                }
              >
                重试
              </button>
            </div>
          )}
          </div>
        </aside>

        <main
          className="agent-chat-panel"
          inert={dialogOpen || (isMobile && drawerOpen)}
          aria-hidden={
            dialogOpen || (isMobile && drawerOpen) ? true : undefined
          }
        >
          <header className="agent-chat-header">
            <button
              ref={mobileMenuRef}
              type="button"
              className="agent-mobile-menu"
              onClick={() => setDrawerOpen(true)}
              aria-label="打开会话列表"
            >
              <Bars3Icon />
            </button>
            <div className="agent-chat-title">
              <span className="agent-session-heading">
                {sessionSourceLabel(activeSession?.source) ? (
                  <span className="agent-session-badge">
                    {sessionSourceLabel(activeSession?.source)}
                  </span>
                ) : null}
                <strong>{activeSession?.title || EMPTY_SESSION_TITLE}</strong>
              </span>
              <span className="agent-chat-meta">
                <span className="agent-chat-project">
                  <FolderIcon aria-hidden="true" />
                  <span>
                    {projectDisplayName(
                      projects,
                      activeSession ? activeSession.projectId : selectedProjectId,
                      activeSession ? "" : selectedProjectName,
                    )}
                  </span>
                </span>
                <span className="agent-chat-status">
                <span
                  className={`agent-online-dot ${
                    targetStatus === "offline" || targetStatus === "auth_error"
                      ? "is-offline"
                      : targetStatus === "checking" || targetReconnecting
                        ? "is-checking"
                        : ""
                  }`}
                  aria-hidden="true"
                />
                {targetStatus === "auth_error"
                  ? "鉴权失败"
                  : targetStatus === "offline"
                    ? targetReconnecting
                      ? "正在重连…"
                      : "连接异常"
                    : targetStatus === "checking"
                      ? "正在连接…"
                      : running
                        ? "正在处理你的请求"
                        : "随时可以开始"}
              </span>
              </span>
            </div>
            {activeSessionId && capabilities?.features?.share && (
              <button
                type="button"
                className={`agent-share-session ${
                  shareState === "failed" ? "is-failed" : ""
                } ${shareLinkUrl ? "is-shared" : ""}`}
                onClick={() => void shareActiveSession()}
                disabled={shareState === "sharing"}
                aria-label={shareLinkUrl ? "已公开，复制公开链接" : "分享会话，复制公开链接"}
                title={
                  shareLinkUrl
                    ? "此会话已公开，点击复制链接"
                    : "生成公开链接，任何人可查看这段对话"
                }
              >
                {shareState === "copied" ? (
                  <CheckIcon aria-hidden="true" />
                ) : shareLinkUrl ? (
                  <GlobeAltIcon aria-hidden="true" />
                ) : (
                  <ShareIcon aria-hidden="true" />
                )}
                <span>
                  {shareState === "sharing"
                    ? "生成中…"
                    : shareState === "copied"
                      ? "已复制链接"
                      : shareState === "failed"
                        ? "分享失败"
                        : shareState === "revoked"
                          ? "已取消分享"
                          : shareLinkUrl
                            ? "已公开"
                            : "分享"}
                </span>
              </button>
            )}
            {activeSessionId && !capabilities?.features?.share && (
              <button
                type="button"
                className={`agent-share-session ${
                  exportState === "failed" ? "is-failed" : ""
                }`}
                onClick={() => void exportActiveSession()}
                disabled={exportState === "exporting"}
                aria-label="导出会话 Markdown"
                title="导出当前会话为 Markdown 文件"
                data-testid="agent.exportMarkdown"
              >
                {exportState === "done" ? (
                  <CheckIcon aria-hidden="true" />
                ) : (
                  <ArrowUpTrayIcon aria-hidden="true" />
                )}
                <span>
                  {exportState === "exporting"
                    ? "导出中…"
                    : exportState === "done"
                      ? "已导出"
                      : exportState === "failed"
                        ? "导出失败"
                        : "导出"}
                </span>
              </button>
            )}
            {shareLinkOpen && shareLinkUrl && (
              <div className="agent-share-link-bar" role="status">
                <span className="agent-share-link-label">公开链接</span>
                <input
                  readOnly
                  value={shareLinkUrl}
                  aria-label="会话公开链接"
                  onFocus={(event) => event.currentTarget.select()}
                />
                <button
                  type="button"
                  className="agent-share-link-revoke"
                  onClick={() => void revokeActiveShare()}
                  disabled={revokeState === "revoking"}
                  title="删除公开链接，链接立即失效"
                >
                  {revokeState === "revoking"
                    ? "取消中…"
                    : revokeState === "failed"
                      ? "取消失败，重试"
                      : "取消分享"}
                </button>
                <button
                  type="button"
                  className="agent-share-link-close"
                  aria-label="关闭公开链接提示"
                  onClick={closeShareLinkBar}
                >
                  <XMarkIcon aria-hidden="true" />
                </button>
              </div>
            )}
          </header>

          {targetError && (
            <div className="agent-target-banner" role="alert">
              <ExclamationTriangleIcon aria-hidden="true" />
              <span>
                {targetError}
                {targetStatus === "offline" && !targetReconnecting
                  ? "（后台将自动检测恢复）"
                  : ""}
              </span>
              <div className="agent-target-banner-actions">
                <button
                  type="button"
                  onClick={retryActiveTargetConnection}
                  disabled={targetStatus === "checking" || targetReconnecting}
                >
                  {targetStatus === "checking" || targetReconnecting
                    ? "重连中…"
                    : "重试连接"}
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setInitialImportUri(null);
                    setTargetModalOpen(true);
                  }}
                >
                  切换目标
                </button>
              </div>
            </div>
          )}

          <div
            className="agent-message-list"
            ref={messageListRef}
            role="log"
            aria-label="对话消息"
            aria-live="off"
            aria-busy={running}
            onScroll={(event) => {
              const element = event.currentTarget;
              const distanceFromBottom =
                element.scrollHeight - element.scrollTop - element.clientHeight;
              followOutputRef.current = distanceFromBottom < 120;
              setShowScrollBottom(distanceFromBottom > 240);
              persistActiveConversationScroll(element);
            }}
          >
            {conversationLoading ? (
              <div className="agent-conversation-loading">
                <span className="agent-loader-orbit">
                  <SparklesIcon />
                </span>
                <p>正在载入对话…</p>
              </div>
            ) : events.length === 0 ? (
              <section className="agent-empty-state">
                <div className="agent-empty-orb" aria-hidden="true">
                  <span />
                  <SparklesIcon />
                </div>
                <p className="agent-eyebrow">通用智能助手</p>
                <h1>
                  今天想一起
                  <span>探索什么？</span>
                </h1>
                <p className="agent-empty-lead">
                  我可以思考复杂问题、搜索实时信息、阅读网页，并将结果整理成清晰的答案。
                </p>
                <AgentProjectPicker
                  projects={projects}
                  selectedProjectId={composerProjectId}
                  fallbackName={
                    composerProjectId === selectedProjectId
                      ? selectedProjectName
                      : ""
                  }
                  locked={!projectEditable}
                  offline={
                    targetStatus === "offline" || targetStatus === "auth_error"
                  }
                  variant="hero"
                  onSelect={applySelectedProject}
                />
              </section>
            ) : (
              <div className="agent-message-column">
                <AgentConversationTimeline
                  events={events}
                  toolExecutions={toolExecutions}
                  cards={cards}
                  review={review}
                  lastUserIndex={lastUserIndex}
                  onRollback={
                    !rollingBack && !conversationLoading
                      ? rollbackTurn
                      : undefined
                  }
                  subagentSteps={subagentSteps}
                  sessionRunning={running}
                  selectedSubagent={selectedSubagent}
                  onOpenSubagent={handleToggleSubagent}
                  showTyping={running && !events.some((event) => event.partial)}
                  onImageOpen={handleTimelineImageOpen}
                />
              </div>
            )}

            {showScrollBottom && (
              <div className="agent-scroll-bottom-wrap">
                <button
                  type="button"
                  className="agent-scroll-bottom"
                  onClick={scrollToLatest}
                  aria-label="回到底部查看最新回复"
                >
                  <ArrowDownIcon aria-hidden="true" />
                  <span>{running ? "新内容" : "回到底部"}</span>
                </button>
              </div>
            )}
          </div>

          <div className="agent-sr-only" role="status" aria-live="polite">
            {runAnnouncement}
          </div>

          <footer
            className="agent-composer-area"
            onClick={(event) => {
              const target = event.target;
              if (
                target instanceof Element &&
                target.closest(
                  "button, input, select, .agent-model-select, .agent-project-picker, .agent-queue-panel"
                )
              ) {
                return;
              }
              textareaRef.current?.focus();
            }}
          >
            {cards.length > 0 && (
              <WorkPanel key={activeSessionId} cards={cards} pending={pendingPlan} review={review} />
            )}
            {pendingQuestion &&
              pendingQuestion.sessionId === activeSessionId && (
                <AskUserCard
                  question={pendingQuestion}
                  submitting={submittingQuestion}
                  error={questionError}
                  onSubmit={(answers) => void submitPendingQuestion(answers)}
                  onDismiss={() => void dismissPendingQuestion()}
                />
              )}
            {streamError && (
              <div
                className={`agent-stream-error ${
                  streamError === "已停止本次回答。" ? "is-neutral" : ""
                }`}
                role="status"
              >
                <ExclamationTriangleIcon aria-hidden="true" />
                <span>{streamError}</span>
                <button
                  type="button"
                  onClick={() => setStreamError(null)}
                  aria-label="关闭提示"
                >
                  <XMarkIcon />
                </button>
              </div>
            )}
            {pendingImages.length > 0 && (
              <div className="agent-pending-images" aria-label="待发送图片">
                {pendingImages.map((image) => (
                  <div
                    className="agent-pending-image"
                    key={image.id}
                    data-testid="agent-pending-image"
                  >
                    <button
                      type="button"
                      className="agent-pending-image-open"
                      onClick={() =>
                        setViewedImages({
                          images: pendingImages.map((pendingImage) => ({
                            src: pendingImage.url,
                            alt: pendingImage.name,
                          })),
                          initialIndex: pendingImages.findIndex(
                            (pendingImage) => pendingImage.id === image.id
                          ),
                        })
                      }
                      aria-label={`放大查看 ${image.name}`}
                      title={`预览 ${image.name}`}
                    >
                      <TukaAssetImage
                        rawSource={image.url}
                        target={activeTarget}
                        sessionId={activeSessionId}
                        thumbnailWidth={240}
                        alt=""
                      />
                    </button>
                    <button
                      type="button"
                      className="agent-pending-image-remove"
                      onClick={() => removePendingImage(image.id)}
                      aria-label={`移除 ${image.name}`}
                      title={`移除 ${image.name}`}
                    >
                      <XMarkIcon aria-hidden="true" />
                    </button>
                  </div>
                ))}
              </div>
            )}
            {pendingFiles.length > 0 && (
              <div className="agent-pending-files" aria-label="待发送文件">
                {pendingFiles.map((file) => (
                  <div
                    className="agent-pending-file"
                    key={file.id}
                    data-testid="agent-pending-file"
                  >
                    <PaperClipIcon aria-hidden="true" />
                    <span title={file.name}>{file.name}</span>
                    <button
                      type="button"
                      onClick={() => removePendingFile(file.id)}
                      aria-label={`移除 ${file.name}`}
                      title={`移除 ${file.name}`}
                    >
                      <XMarkIcon aria-hidden="true" />
                    </button>
                  </div>
                ))}
              </div>
            )}
            {imageError && (
              <div className="agent-image-error" role="status">
                <ExclamationTriangleIcon aria-hidden="true" />
                <span>{imageError}</span>
                <button
                  type="button"
                  onClick={() => setImageError(null)}
                  aria-label="关闭附件提示"
                >
                  <XMarkIcon aria-hidden="true" />
                </button>
              </div>
            )}
            {queuedMessages.length > 0 && (
              <div className="agent-queue-panel">
                <div className="agent-queue-heading">
                  <span role="status" aria-live="polite">
                    已排队 {queuedMessages.length} 条
                  </span>
                  <small>当前回答完成后依次发送</small>
                </div>
                <ol className="agent-queue-list" aria-label="待发送消息">
                  {queuedMessages.map((queuedMessage, index) => {
                    const attachmentCount =
                      queuedMessage.images.length + queuedMessage.files.length;
                    const editing =
                      editingQueuedMessageId === queuedMessage.id;
                    return (
                      <li className="agent-queue-item" key={queuedMessage.id}>
                        <span className="agent-queue-index">{index + 1}</span>
                        {editing ? (
                          <form
                            className="agent-queue-edit"
                            onSubmit={(event) => {
                              event.preventDefault();
                              saveQueuedMessageEdit(queuedMessage.id);
                            }}
                          >
                            <textarea
                              value={queuedMessageDraft}
                              onChange={(event) =>
                                setQueuedMessageDraft(event.target.value)
                              }
                              rows={2}
                              maxLength={32_000}
                              autoFocus
                              aria-label={`修改第 ${index + 1} 条排队消息`}
                            />
                            <div className="agent-queue-edit-actions">
                              <button
                                type="button"
                                onClick={cancelQueuedMessageEdit}
                              >
                                取消
                              </button>
                              <button
                                type="submit"
                                className="is-primary"
                                disabled={
                                  !queuedMessageDraft.trim() &&
                                  attachmentCount === 0
                                }
                              >
                                保存
                              </button>
                            </div>
                          </form>
                        ) : (
                          <>
                            <div className="agent-queue-content">
                              <span title={queuedMessage.message}>
                                {queuedMessage.message || "仅发送附件"}
                              </span>
                              <small>
                                {modelLabel(queuedMessage.model)}
                                {attachmentCount > 0
                                  ? ` · ${attachmentCount} 个附件`
                                  : ""}
                              </small>
                            </div>
                            <div className="agent-queue-actions">
                              <button
                                type="button"
                                onClick={() => editQueuedMessage(queuedMessage)}
                                aria-label={`修改第 ${index + 1} 条排队消息`}
                                title="修改"
                              >
                                <PencilSquareIcon aria-hidden="true" />
                              </button>
                              <button
                                type="button"
                                onClick={() =>
                                  deleteQueuedMessage(queuedMessage.id)
                                }
                                aria-label={`删除第 ${index + 1} 条排队消息`}
                                title="删除"
                              >
                                <TrashIcon aria-hidden="true" />
                              </button>
                            </div>
                          </>
                        )}
                      </li>
                    );
                  })}
                </ol>
              </div>
            )}
            {(activeSessionId || events.length > 0) && (
              <div className="agent-composer-context">
                <AgentProjectPicker
                  projects={projects}
                  selectedProjectId={composerProjectId}
                  fallbackName={
                    composerProjectId === selectedProjectId
                      ? selectedProjectName
                      : ""
                  }
                  locked={!projectEditable}
                  offline={
                    targetStatus === "offline" || targetStatus === "auth_error"
                  }
                  variant="compact"
                  onSelect={applySelectedProject}
                />
              </div>
            )}
            <form
              className="agent-composer"
              aria-busy={conversationLoading}
              onSubmit={handleSubmit}
            >
              <button type="button" className="agent-plan-toggle" title="切换自动执行 / 先制定方案"
                disabled={running || switchingMode || conversationLoading || rollingBack}
                aria-pressed={reviewingPlan || input.startsWith("/plan ")}
                onClick={() => {
                  if (reviewingPlan) { void exitPlan(); return; }
                  setInput(input.startsWith("/plan ") ? input.slice(6) : `/plan ${input}`);
                  textareaRef.current?.focus();
                }}>{reviewingPlan || input.startsWith("/plan ") ? "Plan" : "Auto"}</button>
              <textarea
                ref={textareaRef}
                value={input}
                onChange={(event) => {
                  composerHistoryRef.current = null;
                  setInput(event.target.value);
                }}
                onKeyDown={handleComposerKeyDown}
                onPaste={handleComposerPaste}
                rows={1}
                maxLength={32_000}
                autoFocus
                aria-label="消息"
                placeholder={
                  pendingPlan ? "输入对当前方案的修改意见（发送后仅修订方案，不会修改代码），或点击上方「批准并执行」…" :
                  checkModelSupportsImages(composerModel)
                    ? !checkModelSupportsFiles(composerModel)
                      ? "输入消息，或添加图片"
                      : "输入消息，或添加附件"
                    : "输入消息"
                }
              />
              <input
                ref={attachmentInputRef}
                className="agent-file-input"
                type="file"
                accept={
                  checkModelSupportsFiles(composerModel)
                    ? `${IMAGE_ACCEPT},${DOCUMENT_ACCEPT}`
                    : IMAGE_ACCEPT
                }
                multiple
                onChange={handleAttachmentSelection}
                tabIndex={-1}
                aria-hidden="true"
              />
              {checkModelSupportsImages(composerModel) && (
                <button
                  type="button"
                  className="agent-attach-button"
                  onClick={() => attachmentInputRef.current?.click()}
                  disabled={
                    pendingImages.length + pendingFiles.length >=
                      MAX_ATTACHMENTS_PER_TURN ||
                    readingImages ||
                    readingFiles ||
                    conversationLoading
                  }
                  aria-label={checkModelSupportsFiles(composerModel) ? "添加附件" : "添加图片"}
                  title={checkModelSupportsFiles(composerModel) ? "添加附件" : "添加图片"}
                  data-testid="agent-attach"
                >
                  {readingImages || readingFiles ? (
                    <ArrowPathIcon className="is-spinning" />
                  ) : (
                    <ArrowUpTrayIcon />
                  )}
                </button>
              )}
              <div
                ref={modelMenuRef}
                className={`agent-model-select ${
                  modelEditable ? "" : "is-locked"
                } ${modelMenuOpen ? "is-open" : ""}`}
              >
                <button
                  type="button"
                  className="agent-model-trigger"
                  onClick={() => {
                    if (!modelEditable) {
                      setModelLockedNoticeId((current) => current + 1);
                      return;
                    }
                    setModelMenuOpen((open) => !open);
                  }}
                  aria-haspopup={modelEditable ? "listbox" : undefined}
                  aria-expanded={modelMenuOpen}
                  aria-label={
                    modelEditable ? "选择模型" : "已有对话不能切换模型"
                  }
                  title={
                    modelEditable ? "选择本次对话模型" : "已有对话不能切换模型"
                  }
                >
                  <span className="agent-model-logo">
                    <AgentModelLogo model={composerModel} />
                  </span>
                  {modelEditable && <ChevronDownIcon aria-hidden="true" />}
                </button>
                {modelLockedNoticeId > 0 && (
                  <span
                    key={modelLockedNoticeId}
                    className="agent-model-lock-notice"
                    role="status"
                  >
                    已有对话不能切换模型
                  </span>
                )}
                {modelMenuOpen && modelEditable && (
                  <div
                    className="agent-model-menu"
                    role="listbox"
                    aria-label="选择模型"
                  >
                    {availableModels.map((model: AgentModel) => {
                      const selected = composerModel === model;
                      return (
                        <button
                          key={model}
                          type="button"
                          role="option"
                          aria-selected={selected}
                          className={`agent-model-option ${
                            selected ? "is-selected" : ""
                          }`}
                          onClick={() => {
                            applyComposerModel(model);
                            setModelMenuOpen(false);
                          }}
                        >
                          <span className="agent-model-logo agent-model-logo-menu">
                            <AgentModelLogo model={model} />
                          </span>
                          <span className="agent-model-option-text">
                            <span className="agent-model-option-name">
                              {modelLabel(model)}
                            </span>
                            {modelDescription(model) && (
                              <span className="agent-model-option-desc">
                                {modelDescription(model)}
                              </span>
                            )}
                          </span>
                          {selected && <CheckIcon aria-hidden="true" />}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
              {running && (
                <button
                  type="button"
                  className="agent-stop-button"
                  onClick={() => stopGeneration(true)}
                  aria-label="停止生成"
                  title="停止生成"
                >
                  <StopIcon />
                </button>
              )}
              <button
                  type="submit"
                  className="agent-send-button"
                  disabled={
                    (!input.trim() &&
                      pendingImages.length === 0 &&
                      pendingFiles.length === 0) ||
                    readingImages ||
                    readingFiles ||
                    conversationLoading
                  }
                  aria-label="发送消息"
                  title="发送消息"
                >
                  <ArrowUpIcon />
                </button>
            </form>
            <p className="agent-composer-hint">
              <kbd>Enter</kbd> 发送 · <kbd>Shift + Enter</kbd> 换行 · 空输入时按
              <kbd> ↑ </kbd>恢复上一条消息
            </p>
          </footer>
        </main>
        {activeSubagentExecution && (
          <SubagentDetailSidebar
            execution={activeSubagentExecution}
            liveSteps={activeSubagentLiveSteps}
            sessionRunning={running}
            onClose={() => setSelectedSubagent(null)}
            onOpenGallery={(images, initialIndex) =>
              setViewedImages({ images, initialIndex })
            }
          />
        )}
      </div>

      {viewedImages && (
        <ImageViewer
          selection={viewedImages}
          onClose={() => setViewedImages(null)}
        />
      )}

      {deleteTarget && (
        <div className="agent-modal-layer" role="presentation">
          <button
            type="button"
            className="agent-modal-backdrop"
            aria-label="取消删除"
            aria-hidden="true"
            tabIndex={-1}
            onClick={() => !deleting && setDeleteTarget(null)}
          />
          <section
            ref={deleteDialogRef}
            className="agent-confirm-dialog"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="delete-dialog-title"
            aria-describedby="delete-dialog-description"
          >
            <div className="agent-dialog-icon">
              <TrashIcon aria-hidden="true" />
            </div>
            <h2 id="delete-dialog-title">删除这段对话？</h2>
            <p id="delete-dialog-description">
              “{deleteTarget.title}
              ”及其中的所有消息都将被永久删除，已保存的 Artifact 文件仍保留。
            </p>
            <div className="agent-dialog-actions">
              <button
                ref={deleteCancelRef}
                type="button"
                onClick={() => setDeleteTarget(null)}
                disabled={deleting}
              >
                取消
              </button>
              <button
                type="button"
                className="is-danger"
                onClick={() => void confirmDelete()}
                disabled={deleting}
              >
                {deleting ? "正在删除…" : "删除对话"}
              </button>
            </div>
          </section>
        </div>
      )}

      {unstarTarget && (
        <div className="agent-modal-layer" role="presentation">
          <button
            type="button"
            className="agent-modal-backdrop"
            aria-label="保留收藏"
            aria-hidden="true"
            tabIndex={-1}
            onClick={() => !unstarring && setUnstarTarget(null)}
          />
          <section
            ref={unstarDialogRef}
            className="agent-confirm-dialog"
            role="alertdialog"
            aria-modal="true"
            aria-labelledby="unstar-dialog-title"
            aria-describedby="unstar-dialog-description"
            data-testid="agent-unstar-dialog"
          >
            <div className="agent-dialog-icon is-star">
              <StarSolidIcon aria-hidden="true" />
            </div>
            <h2 id="unstar-dialog-title">取消收藏这段对话？</h2>
            <p id="unstar-dialog-description">
              “{unstarTarget.title}
              ”将从收藏列表中移除，对话本身不会被删除。
            </p>
            <div className="agent-dialog-actions">
              <button
                ref={unstarCancelRef}
                type="button"
                onClick={() => setUnstarTarget(null)}
                disabled={unstarring}
              >
                取消
              </button>
              <button
                type="button"
                className="is-primary"
                onClick={() => void confirmUnstar()}
                disabled={unstarring}
                data-testid="agent-unstar-confirm"
              >
                {unstarring ? "正在取消…" : "取消收藏"}
              </button>
            </div>
          </section>
        </div>
      )}
      <TukaTargetManagerModal
        open={targetModalOpen}
        onClose={() => {
          setTargetModalOpen(false);
          setInitialImportUri(null);
        }}
        targets={targetState.targets}
        activeTargetId={targetState.activeTargetId}
        onSelectTarget={handleSelectTarget}
        onSaveTarget={upsertTarget}
        onDeleteTarget={deleteTukaTarget}
        initialImportUri={initialImportUri}
      />
    </div>
    </TukaAssetContext.Provider>
  );
}
