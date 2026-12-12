package harness

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/browseragent"
	"github.com/arloor/tuka/daemon/internal/channels/feishu"
	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	"github.com/arloor/tuka/daemon/internal/feishubind"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
	"github.com/arloor/tuka/daemon/internal/processsandbox"
	tukeruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/scheduletask"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/telemetry"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"github.com/arloor/tuka/daemon/internal/work"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

// App is a running local Tuka daemon: loopback HTTP/SSE handler, Feishu
// long-connection worker, scheduled task worker, and memory worker.
type App struct {
	controlRuns  *controlrun.Registry
	Handler      http.Handler
	Addr         string
	AppName      string
	DefaultModel string
	Providers    []string

	logger          *slog.Logger
	feishu          *feishu.Plugin
	scheduler       *scheduletask.Scheduler
	memories        *usermemory.Service
	idleCompactor   *contextcompact.IdleWorker
	httpServer      *http.Server
	remoteManager   *RemoteListenerManager
	remoteInitCfg   localsettings.RemoteAccessConfig
	headless        bool
	eventHub        *api.EventHub
	cancelAPIRuns   context.CancelFunc
	browserSessions *browseragent.Manager
	computerCtl     *computeragent.Manager
	onReady         func(string)
	closers         []func(context.Context)
	closed          atomic.Bool
	closeMu         sync.Mutex
}

// Bootstrap constructs all local services, runners, channels, and the HTTP API.
func Bootstrap(ctx context.Context, cfg Config) (*App, error) {
	app, err := bootstrap(ctx, cfg)
	if err != nil {
		if app != nil {
			closeCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			app.Close(closeCtx)
			cancel()
		}
		return nil, err
	}
	return app, nil
}

func bootstrap(ctx context.Context, cfg Config) (*App, error) {
	cfg.applyDefaults()
	if err := validateConfig(cfg); err != nil {
		return nil, err
	}
	logger := cfg.Logger
	app := &App{
		Addr:         cfg.HTTP.Addr,
		AppName:      cfg.AppName,
		DefaultModel: cfg.HTTP.DefaultModel,
		logger:       logger,
		onReady:      cfg.OnReady,
	}

	databasePath := cfg.Isolation.DatabasePath
	dataDir := cfg.DataDir
	if strings.TrimSpace(dataDir) == "" {
		dataDir = filepath.Dir(databasePath)
	}
	workDataDir, err := filepath.Abs(dataDir)
	if err != nil {
		return app, err
	}
	workspaceDir := cfg.Isolation.WorkspaceDir
	mediaDir := strings.TrimSpace(cfg.Isolation.MediaDir)
	if mediaDir == "" {
		mediaDir = filepath.Join(dataDir, "media")
	}
	for _, dir := range []string{filepath.Dir(databasePath), workspaceDir, mediaDir} {
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return app, fmt.Errorf("create directory %q: %w", dir, err)
		}
	}
	if err := ValidateWorkspaceIsolation(databasePath, workspaceDir); err != nil {
		return app, err
	}

	runScreenshotDirs := []string{filepath.Join(dataDir, "browser-runs"), filepath.Join(dataDir, "computer-runs")}
	toolDeniedDirectories := []string{filepath.Dir(databasePath)}
	if absData, err := filepath.Abs(dataDir); err == nil {
		if absDBDir, err2 := filepath.Abs(filepath.Dir(databasePath)); err2 == nil && absData != absDBDir {
			toolDeniedDirectories = append(toolDeniedDirectories, absData)
		}
	}

	var shellSandboxExecutable string
	if cfg.Isolation.EnableLandlock && runtime.GOOS == "linux" {
		currentExecutable, executableErr := os.Executable()
		if executableErr != nil {
			logger.Warn("Landlock unavailable; shell runs without Linux Landlock isolation", "error", executableErr)
		} else {
			probeCtx, cancelProbe := context.WithTimeout(ctx, 5*time.Second)
			landlockABI, probeErr := processsandbox.Probe(probeCtx, currentExecutable, toolDeniedDirectories)
			cancelProbe()
			if probeErr != nil {
				logger.Warn("Landlock unavailable; shell runs without Linux Landlock isolation", "error", probeErr)
			} else {
				shellSandboxExecutable = currentExecutable
				logger.Info("Landlock filesystem isolation enabled", "abi", landlockABI, "denied_directories", toolDeniedDirectories)
			}
		}
	}

	services, err := tukeruntime.NewPersistentServices(ctx, databasePath)
	if err != nil {
		return app, err
	}
	app.addCloser(func(context.Context) { _ = services.Close() })
	_ = os.Chmod(databasePath, 0o600)

	mediaStore, err := localmedia.New(ctx, mediaDir, services.DB())
	if err != nil {
		return app, fmt.Errorf("configure local media store: %w", err)
	}
	settingsStore, err := localsettings.New(ctx, dataDir, cfg.ConfigPath, services.DB())
	if err != nil {
		return app, fmt.Errorf("configure local settings: %w", err)
	}
	bindStore, err := feishubind.NewStore(ctx, services.DB())
	if err != nil {
		return app, fmt.Errorf("configure feishu bind store: %w", err)
	}
	feishuBinder, err := feishubind.NewService(bindStore)
	if err != nil {
		return app, fmt.Errorf("configure feishu bind service: %w", err)
	}
	scheduleStore, err := scheduletask.NewStore(ctx, services.DB())
	if err != nil {
		return app, fmt.Errorf("configure scheduled tasks store: %w", err)
	}

	projectStore, err := workspace.NewStore(ctx, services.DB(), toolDeniedDirectories)
	if err != nil {
		return app, fmt.Errorf("configure projects: %w", err)
	}
	home, _ := os.UserHomeDir()
	workspaceLoader := workspace.Loader{Home: home, Fallback: workspaceDir, Denied: toolDeniedDirectories}
	eventHub := api.NewEventHub()
	var recordEarlyToolResult func(userID, sessionID, invocationID, callID, name string, result any)
	app.eventHub = eventHub
	controlRuns := controlrun.New()
	app.controlRuns = controlRuns
	workerExecutable, err := os.Executable()
	if err != nil {
		return app, err
	}
	questionBroker := hitl.NewBroker()
	questionBroker.AddHooks(hitl.Hooks{
		OnRequested: func(q hitl.PendingQuestion) {
			eventHub.Publish("user_question_requested", map[string]any{
				"sessionId": q.SessionID,
				"requestId": q.RequestID,
				"question":  q,
			})
		},
		OnResolved: func(q hitl.PendingQuestion, res hitl.Resolution) {
			eventHub.Publish("user_question_resolved", map[string]any{
				"sessionId": q.SessionID,
				"requestId": q.RequestID,
				"status":    res.Status,
			})
		},
	})
	steerBroker := hitl.NewSteerBroker()
	steerBroker.AddHooks(hitl.SteerHooks{
		OnQueued: func(msg hitl.SteerMessage) {
			eventHub.Publish("run_steered", map[string]any{
				"sessionId": msg.SessionID,
				"steer":     msg,
			})
		},
		OnDelivered: func(_ string, sessionID, target string, messages []hitl.SteerMessage) {
			ids := make([]string, 0, len(messages))
			for _, m := range messages {
				ids = append(ids, m.ID)
			}
			eventHub.Publish("run_steer_delivered", map[string]any{
				"sessionId": sessionID,
				"target":    target,
				"ids":       ids,
				"messages":  messages,
			})
		},
	})

	modelClient := cfg.HTTPClient
	if modelClient == nil {
		modelClient, err = newModelHTTPClient()
		if err != nil {
			return app, err
		}
	}

	var (
		openAIOAuthMgr    *openaioauth.Manager
		openAIOAuthActive bool
	)
	for _, m := range cfg.Models {
		if m.Provider == ProviderOpenAI && m.OpenAIOAuth {
			openAIOAuthActive = true
			break
		}
	}
	if !cfg.Headless {
		mgr, oauthErr := openaioauth.NewManager(openaioauth.Config{
			DataDir:                   dataDir,
			AppName:                   "Tuka",
			Logger:                    logger,
			BackgroundRefreshInterval: openaioauth.DefaultBackgroundRefreshInterval,
			OnChange: func(st openaioauth.Status) {
				if !st.Silent {
					if st.Connected && st.PlanUsageGranted {
						if _, setErr := settingsStore.SetOpenAIAuthMode(context.Background(), localsettings.OpenAIAuthModeChatGPTOAuth); setErr != nil {
							logger.Warn("persist openai chatgpt_oauth mode failed", "error", setErr)
						}
						if !openAIOAuthActive {
							st.RestartRequired = true
						}
					} else if !st.Connected && openAIOAuthActive {
						st.RestartRequired = true
					}
				}
				eventHub.PublishLocalAdmin("openai_oauth_updated", map[string]any{
					"status":          st,
					"restartRequired": st.RestartRequired,
				})
			},
		})
		if oauthErr != nil {
			return app, fmt.Errorf("configure openai oauth manager: %w", oauthErr)
		}
		openAIOAuthMgr = mgr
		app.addCloser(func(context.Context) { mgr.Close() })
	}

	modelStacks := make(map[string]configuredModelStack, len(cfg.Models))
	catalogs := api.NewModelCatalogs(settingsStore.ConfigPath())
	modelRuntimes := make(map[string]api.ModelRuntime, len(cfg.Models))
	providers := make([]string, 0, len(cfg.Models))
	for _, modelCfg := range cfg.Models {
		modelCfg.MediaReader = mediaStore.ReadByURI
		if modelCfg.Provider == ProviderOpenAI && modelCfg.OpenAIOAuth {
			if openAIOAuthMgr == nil {
				return app, fmt.Errorf("openai oauth is unavailable in headless mode")
			}
			modelCfg.BaseURL = openairesponses.DefaultBaseURL
			modelCfg.APIKeyResolver = openAIOAuthMgr.Token
			modelCfg.OnAuthRejected = openAIOAuthMgr.ForceRefresh
		}
		stack, stackErr := buildModelStack(ctx, modelCfg, modelClient, cfg.Telemetry, logger)
		if stackErr != nil {
			return app, stackErr
		}
		id := modelCfg.ID
		if id == "" {
			id = modelCfg.Provider
		}
		modelStacks[id] = stack
		source := modelCfg.Provider
		if modelCfg.GeminiAIStudio && source == ProviderGemini {
			source = "googleAiStudio"
		}
		profile := api.NewCatalogProfile(source, modelCfg.APIKey, modelCfg.BaseURL, modelCfg.Project, modelCfg.Location, modelCfg.CredentialsFile)
		resolveProfile := func() api.CatalogProfile { return profile }
		if modelCfg.OpenAIOAuth && source == ProviderOpenAI {
			resolveProfile = func() api.CatalogProfile {
				return api.OAuthCatalogProfile(openAIOAuthMgr.Status())
			}
		} else if source == ProviderOpenAI && modelCfg.APIKeyResolver != nil {
			resolveProfile = nil // An embedding-supplied resolver has no comparable static credential.
		}
		modelRuntimes[id] = api.ModelRuntime{MainLLM: stack.LLM, ModelSystem: id, CatalogProfile: resolveProfile}
		rt := modelRuntimes[id]
		stack.LLM.ResolveLimits = func(ctx context.Context, name string) tukemodel.TokenLimits {
			return catalogs.RuntimeLimits(ctx, rt, name)
		}
		stack.SubagentLLM.ResolveLimits = stack.LLM.ResolveLimits
		providers = append(providers, id)
	}
	app.Providers = providers
	if storedDefault, err := settingsStore.DefaultModel(ctx, ""); err == nil && storedDefault != "" {
		if _, ok := modelStacks[storedDefault]; ok {
			app.DefaultModel = storedDefault
		}
	}
	if app.DefaultModel == "" && len(providers) > 0 {
		app.DefaultModel = providers[0]
	}

	var runnerPlugins []*plugin.Plugin
	workspacePlugin, wsPluginErr := workspaceLoader.Plugin(services.Sessions)
	if wsPluginErr != nil {
		return app, fmt.Errorf("configure workspace snapshot plugin: %w", wsPluginErr)
	}
	runnerPlugins = append(runnerPlugins, workspacePlugin)
	if cfg.Memory.Enabled && len(providers) > 0 {
		directory := cfg.Memory.Directory
		if directory == "" {
			directory = filepath.Join(filepath.Dir(databasePath), "memory")
		}
		if err := ValidateMemoryIsolation(databasePath, directory); err != nil {
			return app, err
		}
		modelID := cfg.Memory.Model
		if modelID == "" {
			modelID = app.DefaultModel
		}
		stack, ok := modelStacks[modelID]
		if !ok {
			stack = modelStacks[providers[0]]
		}
		memories, memErr := usermemory.New(usermemory.Config{
			Directory: directory, AppName: cfg.AppName, AgentName: cfg.AgentName,
			Sessions: services.Sessions, Model: stack.MemoryLLM, Logger: logger, IdleAfter: cfg.Memory.IdleAfter,
			ProjectName: func(lookupCtx context.Context, userID, projectID string) (string, error) {
				p, lookupErr := projectStore.Get(lookupCtx, userID, projectID)
				if lookupErr != nil {
					return "", lookupErr
				}
				return p.Name, nil
			},
		})
		if memErr != nil {
			return app, fmt.Errorf("configure memory: %w", memErr)
		}
		app.memories = memories
		app.addCloser(func(context.Context) { _ = memories.Close() })
		services.Memory = memories
		memoryPlugin, pluginErr := memories.Plugin()
		if pluginErr != nil {
			return app, pluginErr
		}
		runnerPlugins = append(runnerPlugins, memoryPlugin)
		cfg.Instruction += usermemory.Instruction
	}

	agentTools, builtinSkills, err := assembleTools(
		ctx, cfg, workspaceDir, toolDeniedDirectories, shellSandboxExecutable, questionBroker, logger, openAIOAuthActive,
	)
	if err != nil {
		return app, err
	}
	skillSource := workspaceLoader.SkillSource(builtinSkills)

	if app.memories != nil {
		memoryTools, memToolErr := app.memories.Tools()
		if memToolErr != nil {
			return app, memToolErr
		}
		agentTools = append(agentTools, memoryTools...)
	}

	if cfg.Tools.BrowserAgent {
		app.browserSessions = browseragent.NewManager(browseragent.ManagerConfig{
			OnTakeover:       controlRuns.HandoverBrowser,
			PreferredBrowser: cfg.Tools.Browser.PreferredBrowser,
			ExecutablePath:   cfg.Tools.Browser.ExecutablePath,
			UserDataDir:      cfg.Tools.Browser.UserDataDir,
			DefaultProfile:   cfg.Tools.Browser.Profile,
			AgentBrowserBin:  cfg.Tools.Browser.AgentBrowserBin,
			EnableRelay:      true,
			RelayAddr:        cfg.Tools.Browser.RelayAddr,
			DataDir:          cfg.DataDir,
			Logger:           logger,
		})
		app.addCloser(func(closeCtx context.Context) {
			app.browserSessions.Close(closeCtx)
		})
		if spec, detectErr := app.browserSessions.DetectBrowser(browseragent.SessionRequest{}); detectErr == nil {
			logger.Info("browser subagent ready", "browser", spec.Kind, "profile", spec.ProfileDir, "executable", spec.ExecutablePath)
		} else {
			logger.Warn("browser subagent browser detection deferred", "error", detectErr)
		}
		if abBin, abErr := app.browserSessions.ResolveAgentBrowserBin(); abErr == nil {
			logger.Info("agent-browser CLI ready", "binary", abBin)
		} else {
			logger.Warn("agent-browser CLI detection deferred", "error", abErr)
		}
	}

	if cfg.Tools.ComputerAgent {
		app.computerCtl = computeragent.NewManager(computeragent.ManagerConfig{
			ControlBin: cfg.Tools.Computer.ControlBin,
			Logger:     logger,
		})
		if bin, detectErr := app.computerCtl.ResolveBinary(); detectErr == nil {
			logger.Info("computer subagent ready", "platform", app.computerCtl.Platform(), "binary", bin)
		} else {
			logger.Warn("computer subagent binary detection deferred", "error", detectErr)
		}
	}

	browserTasks := make(map[string]*browseragent.TaskRunner)
	computerTasks := make(map[string]*computeragent.TaskRunner)
	idleTargets := make(map[string]func(context.Context, session.Session) contextcompact.IdleModelTarget, len(modelStacks))
	for _, provider := range providers {
		stack := modelStacks[provider]
		stack.SubagentLLM.ContextEstimator.PDFPages = mediaStore.PDFPages
		workTools, workErr := work.NewToolset()
		if workErr != nil {
			return app, workErr
		}
		providerTools := make([]tool.Tool, 0, len(agentTools))
		for _, candidate := range agentTools {
			if candidate.Name() != webtools.ApplyPatchToolName || stack.EnableApplyPatch {
				providerTools = append(providerTools, candidate)
			}
		}
		// Hosted tools bypass BeforeTool. Route them through a fixed local function
		// for every mode, so Plan can deny them without mutating the prompt prefix.
		if len(stack.LLM.HostedTools) > 0 {
			if stack.WebSearchModel == "" {
				stack.WebSearchModel = provider
				stack.SearchLLM.HostedTools = stack.LLM.HostedTools
			}
			stack.LLM.HostedTools = nil
		}
		if stack.WebSearchModel != "" {
			if searchStack, ok := modelStacks[stack.WebSearchModel]; ok {
				searchTool, searchErr := webtools.NewModelSearchTool(searchStack.SearchLLM)
				if searchErr != nil {
					return app, searchErr
				}
				providerTools = append(providerTools, searchTool)
				logger.Info("model-backed web_search ready", "provider", provider, "search_model", searchStack.ModelName)
			}
		}
		var inspectTool tool.Tool
		var additional []tool.Tool
		if cfg.Tools.InspectImage {
			var inspectErr error
			inspectTool, inspectErr = webtools.NewInspectImageTool(webtools.InspectImageConfig{
				Model:     stack.AuxiliaryLLM,
				ModelName: stack.ModelName,
				Files: webtools.FileServiceConfig{
					WorkingDirectory:  workspaceDir,
					DeniedDirectories: toolDeniedDirectories,
				},
				MediaReader: mediaStore.ReadByURI,
				RunDirs:     runScreenshotDirs,
			})
			if inspectErr != nil {
				return app, fmt.Errorf("configure inspect_image: %w", inspectErr)
			}
			additional = append(additional, inspectTool)
		}
		if app.browserSessions != nil {
			browserConfig := browseragent.ToolConfig{
				WorkerExecutable: workerExecutable,
				ControlRuns:      controlRuns,
				SessionService:   services.Sessions,
				Manager:          app.browserSessions,
				OnProgress: func(sessionID, invocationID, callID string, step int, action string) {
					eventHub.Publish("browser_agent_progress", map[string]any{"sessionId": sessionID, "invocationId": invocationID, "callId": callID, "step": step, "action": action})
				},
				OnScreenshot: func(sessionID, invocationID, callID string, step int, action, screenshotPath string) {
					eventHub.Publish("browser_agent_progress", map[string]any{
						"sessionId":      sessionID,
						"invocationId":   invocationID,
						"callId":         callID,
						"step":           step,
						"action":         action,
						"screenshotPath": screenshotPath,
					})
				},
				OnUsage: func(sessionID, invocationID, callID string, usage subagentrun.UsageSummary) {
					eventHub.Publish("browser_agent_usage", map[string]any{
						"sessionId":    sessionID,
						"invocationId": invocationID,
						"callId":       callID,
						"usage":        usage,
					})
				},
				OnCompaction: func(sessionID, invocationID, callID string, info subagentrun.CompactionSummary) {
					eventHub.Publish("browser_agent_compaction", map[string]any{
						"sessionId": sessionID, "invocationId": invocationID, "callId": callID, "compaction": info,
					})
				},
				Compaction:       stack.SubagentCompaction,
				EstimateBudget:   stack.SubagentLLM.EstimateBudget,
				Model:            stack.SubagentLLM,
				ModelName:        stack.ModelName,
				InspectImageTool: inspectTool,
				Steer:            steerBroker,
				RunLogDir:        filepath.Join(dataDir, "browser-runs"),
				Logger:           logger,
			}
			browserTool, browserErr := browseragent.NewTool(browserConfig)
			if browserErr != nil {
				return app, fmt.Errorf("configure browser_agent: %w", browserErr)
			}
			providerTools = append(providerTools, browserTool)
			taskRunner, err := browseragent.NewTaskRunner(browserConfig)
			if err != nil {
				return app, fmt.Errorf("configure external browser tasks: %w", err)
			}
			browserTasks[provider] = taskRunner
		}
		if app.computerCtl != nil {
			computerConfig := computeragent.ToolConfig{
				WorkerExecutable: workerExecutable,
				ControlRuns:      controlRuns,
				SessionService:   services.Sessions,
				RunLogDir:        filepath.Join(dataDir, "computer-runs"),
				Manager:          app.computerCtl,
				OnProgress: func(sessionID, invocationID, callID string, step int, action string) {
					eventHub.Publish("computer_agent_progress", map[string]any{"sessionId": sessionID, "invocationId": invocationID, "callId": callID, "step": step, "action": action})
				},
				OnScreenshot: func(sessionID, invocationID, callID string, step int, action, screenshotPath string) {
					eventHub.Publish("computer_agent_progress", map[string]any{
						"sessionId":      sessionID,
						"invocationId":   invocationID,
						"callId":         callID,
						"step":           step,
						"action":         action,
						"screenshotPath": screenshotPath,
					})
				},
				OnUsage: func(sessionID, invocationID, callID string, usage subagentrun.UsageSummary) {
					eventHub.Publish("computer_agent_usage", map[string]any{
						"sessionId":    sessionID,
						"invocationId": invocationID,
						"callId":       callID,
						"usage":        usage,
					})
				},
				OnCompaction: func(sessionID, invocationID, callID string, info subagentrun.CompactionSummary) {
					eventHub.Publish("computer_agent_compaction", map[string]any{
						"sessionId": sessionID, "invocationId": invocationID, "callId": callID, "compaction": info,
					})
				},
				Compaction:       stack.SubagentCompaction,
				EstimateBudget:   stack.SubagentLLM.EstimateBudget,
				Model:            stack.SubagentLLM,
				ModelName:        stack.ModelName,
				InspectImageTool: inspectTool,
				Steer:            steerBroker,
				Logger:           logger,
			}
			computerTool, computerErr := computeragent.NewTool(computerConfig)
			if computerErr != nil {
				return app, fmt.Errorf("configure computer_agent: %w", computerErr)
			}
			providerTools = append(providerTools, computerTool)
			taskRunner, err := computeragent.NewTaskRunner(computerConfig)
			if err != nil {
				return app, err
			}
			computerTasks[provider] = taskRunner
		}
		agentSkillToolset, skillErr := newSkillToolset(ctx, skillSource, additional)
		if skillErr != nil {
			return app, skillErr
		}
		skillToolsets := []tool.Toolset{agentSkillToolset, workTools}
		stack.LLM.Steering = steerBroker
		stack.LLM.ContextEstimator.PDFPages = mediaStore.PDFPages
		afterMainToolPublish := func(ctx agent.Context, t tool.Tool, _ map[string]any, result map[string]any, toolErr error) (map[string]any, error) {
			if ctx == nil {
				return nil, nil
			}
			callID := strings.TrimSpace(ctx.FunctionCallID())
			if callID != "" && toolErr == nil && len(result) > 0 {
				hitl.RecordTurnToolResult(ctx, callID, result)
			}
			sessionID := strings.TrimSpace(ctx.SessionID())
			if callID == "" || sessionID == "" {
				return nil, nil
			}
			invocationID := strings.TrimSpace(ctx.InvocationID())
			var toolName string
			if t != nil {
				toolName = t.Name()
			}
			if toolName == "write_artifact" || toolName == "update_todos" {
				return nil, nil
			} // publish only the committed ADK event
			var resultPayload any
			if toolErr != nil {
				resultPayload = map[string]any{"error": toolErr.Error()}
			} else if result != nil {
				if raw, err := json.Marshal(result); err == nil && len(raw) <= 64<<10 {
					resultPayload = result
				}
			}
			if recordEarlyToolResult != nil {
				recordEarlyToolResult(strings.TrimSpace(ctx.UserID()), sessionID, invocationID, callID, toolName, resultPayload)
			}
			if eventHub != nil {
				payload := map[string]any{
					"sessionId": sessionID, "invocationId": invocationID, "callId": callID,
				}
				if t != nil {
					payload["name"] = toolName
				}
				if resultPayload != nil {
					payload["result"] = resultPayload
				}
				eventHub.Publish("tool_completed", payload)
			}
			return nil, nil
		}
		agentCfg := agentapp.Config{
			Name: cfg.AgentName, Description: cfg.Description, Instruction: cfg.Instruction,
			Model: stack.LLM, Tools: providerTools, Toolsets: skillToolsets,
			MaxOutputTokens:      stack.MaxOutputTokens,
			BeforeModelCallbacks: []llmagent.BeforeModelCallback{workspaceLoader.BeforeModel, work.BeforeModel},
			BeforeToolCallbacks:  []llmagent.BeforeToolCallback{work.BeforeTool, workspaceLoader.BeforeTool},
			AfterToolCallbacks:   []llmagent.AfterToolCallback{afterMainToolPublish},
			OnToolErrorCallbacks: []llmagent.OnToolErrorCallback{webtools.RecoverToolError},
		}
		if cfg.Telemetry != nil {
			toolTracker := telemetry.NewToolTracker(cfg.Telemetry.Metrics)
			agentCfg.BeforeToolCallbacks = append(agentCfg.BeforeToolCallbacks, toolTracker.BeforeTool)
			agentCfg.AfterToolCallbacks = append(agentCfg.AfterToolCallbacks, toolTracker.AfterTool)
		}
		rootAgent, agentErr := cfg.NewAgent(agentCfg)
		if agentErr != nil {
			return app, agentErr
		}
		adkRunner, runnerErr := runner.New(runner.Config{
			AppName: cfg.AppName, Agent: rootAgent,
			SessionService: services.Sessions, ArtifactService: services.Artifacts, MemoryService: services.Memory,
			AutoCreateSession: true,
			Compaction:        compactionbridge.RunnerConfig(stack.Compaction),
			PluginConfig:      runner.PluginConfig{Plugins: runnerPlugins},
		})
		if runnerErr != nil {
			return app, fmt.Errorf("create %s ADK runner: %w", provider, runnerErr)
		}
		modelRuntime := modelRuntimes[provider]
		modelRuntime.Runner = adkRunner
		modelRuntime.TitleGenerator = &api.TitleGenerator{
			Model: stack.AuxiliaryLLM, ModelName: stack.ModelName,
			MaxOutputTokens: defaultTitleMaxTokens, Timeout: defaultTitleTimeout,
		}
		modelRuntimes[provider] = modelRuntime
		if stack.Compaction != nil && stack.Compaction.Summarizer != nil && stack.LLM != nil {
			toolDecls := buildIdleToolDeclarations(append(providerTools, workTools...))
			retention := stack.Compaction.EventRetentionSize
			if retention <= 0 {
				retention = defaultEventRetentionSize
			}
			idleTargets[provider] = func(ctx context.Context, sess session.Session) contextcompact.IdleModelTarget {
				choice := api.SessionChatModel(sess)
				modelName := cmp.Or(choice.ID, stack.ModelName)
				limits := catalogs.RuntimeLimits(ctx, modelRuntime, modelName)
				return contextcompact.IdleModelTarget{
					Provider: provider,
					BindSummary: func(ctx context.Context) context.Context {
						if choice.ID != "" {
							ctx = stack.LLM.WithTurnModel(ctx, modelName, choice.ThinkingLevel)
						}
						return stack.LLM.WithTurnBudget(ctx, adkbridge.TurnBudget{Limits: limits})
					},
					Summarizer:         stack.Compaction.Summarizer,
					HardThreshold:      stack.LLM.CompactionThresholdFor(limits, int64(stack.MaxOutputTokens)),
					EventRetentionSize: min(retention, contextcompact.DefaultIdleEventRetentionSize),
					Estimate: func(estCtx context.Context, events []*session.Event) (int, error) {
						if choice.ID != "" {
							estCtx = stack.LLM.WithTurnModel(estCtx, modelName, choice.ThinkingLevel)
						}
						return stack.LLM.EstimateBudget(estCtx, buildIdleEstimateRequest(modelName, cfg.Instruction, toolDecls, events))
					},
				}
			}
		}
	}

	remoteImageFetcher, err := webtools.NewImageFetchService(webtools.FetchServiceConfig{})
	if err != nil {
		return app, fmt.Errorf("configure image proxy: %w", err)
	}
	imageFetcher := &compositeImageFetcher{local: mediaStore, remote: remoteImageFetcher}
	if mediaStore != nil {
		imageFetcher.remote = localmedia.NewRemoteImageCache(mediaStore, remoteImageFetcher.FetchImage)
	}

	var feishuStatusFn func() (string, string)
	if cfg.Feishu.AppID != "" && len(modelRuntimes) > 0 {
		imageFiles, imageFilesErr := webtools.NewFileService(webtools.FileServiceConfig{
			WorkingDirectory:  workspaceDir,
			DeniedDirectories: toolDeniedDirectories,
		})
		if imageFilesErr != nil {
			logger.Warn("Feishu local image reader unavailable", "error", imageFilesErr)
		}
		feishuImages := &feishuImageFetcher{
			compositeImageFetcher: imageFetcher,
			files:                 imageFiles,
			runDirs:               runScreenshotDirs,
		}
		feishuRuntimes := make(map[string]feishu.ModelRuntime, len(modelRuntimes))
		for name, rt := range modelRuntimes {
			feishuRuntimes[name] = feishu.ModelRuntime{
				Runner: rt.Runner, ModelSystem: rt.ModelSystem, BindBudget: rt.MainLLM.BindDefault,
				TitleGenerator: rt.TitleGenerator,
			}
		}
		feishuCfg := feishu.Config{
			AppID: cfg.Feishu.AppID, AppSecret: cfg.Feishu.AppSecret,
			AppName: cfg.AppName, Runtimes: feishuRuntimes, DefaultModel: app.DefaultModel,
			Sessions: services.Sessions, Logger: logger,
			SessionCatalog: services.Catalog, SessionSelections: services.FeishuSelections,
			MaxConcurrentRuns:   cfg.Limits.MaxConcurrentRuns,
			AgentName:           cfg.AgentName,
			Binder:              feishuBinder,
			ModelResolver:       settingsStore,
			Images:              feishuImages,
			Media:               mediaStore,
			StrictAccess:        true,
			AllowUnboundDM:      cfg.Feishu.AllowUnboundDM,
			AllowedGroupChatIDs: cfg.Feishu.AllowedGroupChatIDs,
			OnStatus: func(state, errMsg string) {
				eventHub.Publish("feishu_status", map[string]any{"state": state, "error": errMsg})
			},
			OnBindRequest: func(openID, code string) {
				eventHub.Publish("feishu_bind_request", map[string]any{"openId": openID, "code": code})
			},
			OnRunEvent: func(kind, sessionID, source string) {
				eventHub.Publish(kind, map[string]any{"sessionId": sessionID, "source": source})
			},
			OnTitleUpdated: func(sessionID, title string) {
				eventHub.Publish("session_title_updated", map[string]any{"sessionId": sessionID, "title": title})
			},
			Questions: questionBroker,
		}
		if app.memories != nil {
			feishuCfg.Memories = app.memories
		}
		feishuPlugin, feishuErr := feishu.New(feishuCfg)
		if feishuErr != nil {
			return app, fmt.Errorf("configure Feishu bot: %w", feishuErr)
		}
		app.feishu = feishuPlugin
		feishuStatusFn = feishuPlugin.Status
		app.addCloser(func(context.Context) {
			stopCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			defer cancel()
			if stopErr := feishuPlugin.Stop(stopCtx); stopErr != nil {
				logger.Warn("stop Feishu bot", "error", stopErr)
			}
		})
	} else {
		feishuStatusFn = func() (string, string) { return "disabled", "" }
	}

	scheduleService := scheduletask.NewService(scheduleStore, feishuBinder, logger)
	schedRunner := &hybridScheduleRunner{
		appName:      cfg.AppName,
		sessions:     services.Sessions,
		runtimes:     modelRuntimes,
		defaultModel: app.DefaultModel,
		settings:     settingsStore,
		feishu:       app.feishu,
		events:       eventHub,
	}
	app.scheduler = scheduletask.NewScheduler(scheduleService, schedRunner, logger)
	app.scheduler.SetOnFinished(func(task scheduletask.Task, status, sessionID, lastError string) {
		eventHub.Publish("schedule_finished", map[string]any{
			"taskId":    task.ID,
			"name":      task.Name,
			"status":    status,
			"sessionId": sessionID,
			"error":     lastError,
		})
	})
	scheduleService.BindScheduler(app.scheduler)

	apiContext, cancelAPIRuns := context.WithCancel(context.Background())
	app.cancelAPIRuns = cancelAPIRuns

	if len(idleTargets) > 0 && services.Catalog != nil {
		idleCompactor := contextcompact.NewIdleWorker(contextcompact.IdleWorkerConfig{
			AppName:      cfg.AppName,
			Enabled:      cfg.IdleCompaction.Enabled,
			IdleAfter:    cfg.IdleCompaction.IdleAfter,
			MinTokens:    cfg.IdleCompaction.MinTokens,
			ScanInterval: cfg.IdleCompaction.ScanInterval,
			MaxIdleAge:   cfg.IdleCompaction.MaxIdleAge,
			Sessions:     services.Sessions,
			ListCandidates: func(listCtx context.Context, minActivityAt, maxActivityAt time.Time, after *contextcompact.IdleCursor, limit int) ([]contextcompact.IdleSessionCandidate, error) {
				return services.Catalog.ListIdleCandidates(listCtx, cfg.AppName, minActivityAt, maxActivityAt, after, limit)
			},
			IsSessionBusy: func(userID, sessionID string) bool {
				if guard, ok := services.Sessions.(interface {
					RunActive(string, string, string) bool
				}); ok && guard.RunActive(cfg.AppName, userID, sessionID) {
					return true
				}
				if questionBroker != nil && questionBroker.PendingForSession(userID, sessionID) != nil {
					return true
				}
				return false
			},
			AcquireSessionCommit: func(userID, sessionID string) (func(), bool) {
				guard, ok := services.Sessions.(interface {
					TryAcquireBackgroundCommit(string, string, string) (func(), bool)
				})
				if !ok {
					return func() {}, true
				}
				return guard.TryAcquireBackgroundCommit(cfg.AppName, userID, sessionID)
			},
			ResolveModel: func(ctx context.Context, sess session.Session) (contextcompact.IdleModelTarget, bool) {
				id := api.SessionProvider(sess, "")
				if id == "" {
					if dm, dmErr := settingsStore.DefaultModel(ctx, ""); dmErr == nil && dm != "" {
						id = dm
					} else {
						id = app.DefaultModel
					}
				}
				target, ok := idleTargets[id]
				if !ok {
					return contextcompact.IdleModelTarget{}, false
				}
				return target(ctx, sess), true
			},
			ShouldSkipEvent: usermemory.IsSnapshot,
			OnCompacted: func(evt contextcompact.IdleCompactedEvent) {
				eventHub.PublishForUser(evt.UserID, "session_updated", map[string]any{
					"sessionId":    evt.SessionID,
					"reason":       "idle_compaction",
					"budgetBefore": evt.BudgetBefore,
					"budgetAfter":  evt.BudgetAfter,
				})
			},
			Logger: logger,
		})
		app.idleCompactor = idleCompactor
		app.addCloser(func(context.Context) { idleCompactor.Close() })
	}

	apiConfig := api.Config{
		BrowserTasks:  browserTasks,
		ComputerTasks: computerTasks,
		ControlRuns:   controlRuns,
		BrowserBridgeConnected: func() bool {
			if app.browserSessions == nil {
				return false
			}
			relay := app.browserSessions.Relay()
			return relay != nil && relay.Connected()
		},
		AppName:            cfg.AppName,
		Sessions:           services.Sessions,
		Runtimes:           modelRuntimes,
		Models:             providers,
		DefaultModel:       app.DefaultModel,
		SessionCatalog:     services.Catalog,
		InternalAPIKey:     cfg.HTTP.InternalAPIKey,
		DefaultUserID:      cfg.HTTP.DefaultUserID,
		Logger:             logger,
		SSEWriteTimeout:    cfg.Limits.SSEWriteTimeout,
		MaxConcurrentRuns:  cfg.Limits.MaxConcurrentRuns,
		RunStartsPerMinute: cfg.Limits.RunStartsPerMinute,
		AllowedOrigins:     cfg.HTTP.AllowedOrigins,
		WorkspaceDir:       workspaceDir,
		Projects:           projectStore,
		WorkspaceLoader:    workspaceLoader,
		SubagentRunDirs:    runScreenshotDirs,
		Media:              mediaStore,
		Settings:           settingsStore,
		ModelCatalogs:      catalogs,
		Events:             eventHub,
		DaemonContext:      apiContext,
		Questions:          questionBroker,
		Steer:              steerBroker,
		FeishuStatus:       feishuStatusFn,
		AgentName:          cfg.AgentName,
		Memories:           app.memories,
		FeishuBind:         feishuBinder,
		Schedules:          scheduleService,
		Images:             imageFetcher,
		Version:            cfg.Version,
		Headless:           cfg.Headless,
		WorkDataDir:        workDataDir,
		IdleCompaction:     app.idleCompactor,
		OpenAIOAuth:        openAIOAuthMgr,
		OpenAIOAuthActive:  openAIOAuthActive,
	}
	if app.browserSessions != nil {
		apiConfig.BrowserSessions = app.browserSessions
	}
	productAPI, err := api.NewServer(apiConfig)
	if err != nil {
		return app, err
	}
	recordEarlyToolResult = productAPI.RecordEarlyToolResult
	if app.feishu != nil {
		app.feishu.SetRunObserver(productAPI.ObserveExternalRun)
	}
	schedRunner.SetRunObserver(productAPI.ObserveExternalRun)
	app.headless = cfg.Headless
	app.remoteInitCfg = cfg.HTTP.RemoteAccess
	if !cfg.Headless {
		remoteMgr := newRemoteListenerManager(apiContext, productAPI, eventHub, logger)
		productAPI.SetRemoteController(remoteMgr)
		app.remoteManager = remoteMgr
		app.addCloser(func(closeCtx context.Context) {
			remoteMgr.Close(closeCtx)
		})
	}
	app.Handler = productAPI
	return app, nil
}

type compositeImageFetcher struct {
	local  *localmedia.Store
	remote api.ImageFetcher
}

func (c *compositeImageFetcher) FetchImageVariant(ctx context.Context, rawURL string, requestedWidth int) (localmedia.CachedRemoteImage, error) {
	if _, local := localmedia.ParseReference(rawURL); !local {
		if remote, ok := c.remote.(api.VariantImageFetcher); ok {
			return remote.FetchImageVariant(ctx, rawURL, requestedWidth)
		}
	}
	data, mimeType, err := c.FetchImage(ctx, rawURL)
	if err != nil {
		return localmedia.CachedRemoteImage{}, err
	}
	return localmedia.RemoteImageVariant(data, mimeType, requestedWidth), nil
}

func (c *compositeImageFetcher) LookupDimensions(ctx context.Context, urls []string) map[string]localmedia.ImageDimension {
	if remote, ok := c.remote.(api.ImageDimensionLookup); ok {
		return remote.LookupDimensions(ctx, urls)
	}
	return nil
}

func (c *compositeImageFetcher) FetchImage(ctx context.Context, rawURL string) ([]byte, string, error) {
	if c.local != nil {
		if _, ok := localmedia.ParseReference(rawURL); ok {
			return c.local.ReadByURI(ctx, rawURL)
		}
	}
	if c.remote == nil {
		return nil, "", fmt.Errorf("remote image fetcher unavailable")
	}
	return c.remote.FetchImage(ctx, rawURL)
}

// feishuImageFetcher also serves native paths emitted by the agent. The HTTP
// image proxy uses compositeImageFetcher directly and accepts no native paths.
type feishuImageFetcher struct {
	*compositeImageFetcher
	files   *webtools.FileService
	runDirs []string
}

func (f *feishuImageFetcher) FetchImage(ctx context.Context, source string) ([]byte, string, error) {
	if _, ok := localmedia.ParseReference(source); !ok && filepath.IsAbs(source) {
		if f.files == nil {
			return nil, "", fmt.Errorf("local image reader unavailable")
		}
		return f.files.ReadLocalImage(ctx, source, f.runDirs, 0)
	}
	return f.compositeImageFetcher.FetchImage(ctx, source)
}

func assembleTools(
	ctx context.Context,
	cfg Config,
	workspaceDir string,
	toolDeniedDirectories []string,
	shellSandboxExecutable string,
	questionBroker *hitl.Broker,
	logger *slog.Logger,
	enableApplyPatch bool,
) ([]tool.Tool, skill.Source, error) {
	var agentTools []tool.Tool
	if cfg.Tools.AskUser && questionBroker != nil {
		askUserTool, err := webtools.NewAskUserTool(questionBroker)
		if err != nil {
			return nil, nil, fmt.Errorf("configure ask_user: %w", err)
		}
		agentTools = append(agentTools, askUserTool)
	}
	if cfg.Tools.CurrentTime {
		currentTimeTool, err := webtools.NewCurrentTimeTool()
		if err != nil {
			return nil, nil, fmt.Errorf("configure current_time: %w", err)
		}
		agentTools = append(agentTools, currentTimeTool)
	}
	if cfg.Tools.WebFetch {
		fetchTool, err := webtools.NewFetchTool()
		if err != nil {
			return nil, nil, fmt.Errorf("configure web_fetch: %w", err)
		}
		agentTools = append(agentTools, fetchTool)
	}
	if cfg.Tools.Files {
		fileTools, err := webtools.NewFileTools(webtools.FileServiceConfig{
			WorkingDirectory:  workspaceDir,
			DeniedDirectories: toolDeniedDirectories,
			EnableApplyPatch:  enableApplyPatch,
		})
		if err != nil {
			return nil, nil, fmt.Errorf("configure file tools: %w", err)
		}
		agentTools = append(agentTools, fileTools...)
	}

	var builtinSkills skill.Source
	if strings.TrimSpace(cfg.Tools.SkillsDir) != "" {
		if info, statErr := os.Stat(cfg.Tools.SkillsDir); statErr == nil && info.IsDir() {
			var excludedSkills []string
			if !cfg.Tools.BrowserAgent {
				excludedSkills = append(excludedSkills, "agent-browser")
			}
			if !cfg.Tools.ComputerAgent {
				excludedSkills = append(excludedSkills, "computer-use")
			}
			builtinSkillSource, names, err := loadBuiltinSkillsFiltered(ctx, cfg.Tools.SkillsDir, cfg.Tools.RequiredSkills, excludedSkills)
			if err != nil {
				return nil, nil, fmt.Errorf("configure builtin skills: %w", err)
			}
			builtinSkills = builtinSkillSource
			logger.Info("builtin skills ready", "names", names)
		} else {
			logger.Warn("builtin skills directory not found; using workspace and user skill directories", "dir", cfg.Tools.SkillsDir)
		}
	}

	if cfg.Tools.Shell {
		shellConfig := webtools.ShellServiceConfig{WorkingDirectory: workspaceDir, LocalEnvironment: !cfg.Headless}
		if shellSandboxExecutable != "" {
			shellConfig.SandboxExecutable = shellSandboxExecutable
			shellConfig.DeniedDirectories = toolDeniedDirectories
		}
		shellTool, err := webtools.NewShellTool(shellConfig)
		if err != nil {
			logger.Warn("shell tool unavailable, agent runs without it", "error", err)
		} else {
			agentTools = append(agentTools, shellTool)
		}
	}
	return agentTools, builtinSkills, nil
}

func validateConfig(cfg Config) error {
	if strings.TrimSpace(cfg.AppName) == "" {
		return fmt.Errorf("app name is required")
	}
	if strings.TrimSpace(cfg.Isolation.DatabasePath) == "" {
		return fmt.Errorf("database path is required")
	}
	if strings.TrimSpace(cfg.Isolation.WorkspaceDir) == "" {
		return fmt.Errorf("workspace directory is required")
	}
	if strings.TrimSpace(cfg.HTTP.InternalAPIKey) == "" {
		return fmt.Errorf("internal API key is required")
	}
	seen := map[string]struct{}{}
	for _, modelCfg := range cfg.Models {
		id := modelCfg.ID
		if id == "" {
			id = modelCfg.Provider
		}
		if strings.TrimSpace(id) == "" {
			return fmt.Errorf("model id is required")
		}
		if _, ok := seen[id]; ok {
			return fmt.Errorf("duplicate model id %q", id)
		}
		seen[id] = struct{}{}
		if modelCfg.Provider == ProviderOpenAI && modelCfg.OpenAIOAuth {
			if cfg.Headless {
				return fmt.Errorf("model %q ChatGPT OAuth is forbidden in headless mode", id)
			}
		} else if modelCfg.Provider == ProviderOpenAI && modelCfg.APIKeyResolver != nil {
			// Dynamic credential resolver supplied explicitly.
		} else if modelCfg.Provider == ProviderGemini && !modelCfg.GeminiAIStudio {
			if strings.TrimSpace(modelCfg.APIKey) == "" &&
				strings.TrimSpace(modelCfg.Project) == "" &&
				strings.TrimSpace(modelCfg.CredentialsFile) == "" &&
				strings.TrimSpace(modelCfg.BaseURL) == "" {
				return fmt.Errorf("model %q requires an API key, GCP project/credentials, or base URL", id)
			}
		} else if strings.TrimSpace(modelCfg.APIKey) == "" {
			return fmt.Errorf("model %q API key is required", id)
		}
	}
	if cfg.HTTP.DefaultModel != "" && len(seen) > 0 {
		if _, ok := seen[cfg.HTTP.DefaultModel]; !ok {
			return fmt.Errorf("default model %q is not configured", cfg.HTTP.DefaultModel)
		}
	}
	if (cfg.Feishu.AppID == "") != (cfg.Feishu.AppSecret == "") {
		return fmt.Errorf("Feishu app id and app secret must be configured together")
	}
	return nil
}

func (a *App) addCloser(fn func(context.Context)) {
	a.closeMu.Lock()
	defer a.closeMu.Unlock()
	a.closers = append(a.closers, fn)
}

// Close releases process-owned resources safely.
func (a *App) Close(ctx context.Context) {
	if a == nil || !a.closed.CompareAndSwap(false, true) {
		return
	}
	a.stopAPI()
	if a.controlRuns != nil {
		a.controlRuns.Close()
	}
	a.closeMu.Lock()
	closers := append([]func(context.Context){}, a.closers...)
	a.closeMu.Unlock()
	if ctx == nil {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
	}
	for i := len(closers) - 1; i >= 0; i-- {
		closers[i](ctx)
	}
}

func (a *App) stopAPI() {
	a.eventHub.Close()
	if a.cancelAPIRuns != nil {
		a.cancelAPIRuns()
	}
}

// Run serves the loopback HTTP API and background Feishu/scheduler/memory workers.
func (a *App) Run(ctx context.Context) error {
	if a == nil || a.Handler == nil {
		return fmt.Errorf("app handler is not initialized")
	}
	ln, err := net.Listen("tcp", a.Addr)
	if err != nil {
		return fmt.Errorf("listen %s: %w", a.Addr, err)
	}
	boundAddr := ln.Addr().String()
	a.Addr = boundAddr

	httpServer := &http.Server{
		Addr: boundAddr, Handler: a.Handler,
		BaseContext:       func(net.Listener) context.Context { return ctx },
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       2 * time.Minute, MaxHeaderBytes: 1 << 20,
		ErrorLog: slog.NewLogLogger(a.logger.Handler(), slog.LevelError),
	}
	a.httpServer = httpServer
	if a.memories != nil {
		a.memories.Start(ctx)
	}
	if a.idleCompactor != nil {
		a.idleCompactor.Start(ctx)
	}
	if a.remoteManager != nil && a.remoteInitCfg.Enabled {
		a.remoteManager.Apply(ctx, a.remoteInitCfg)
	}
	if a.onReady != nil {
		a.onReady(boundAddr)
	}
	serveErrors := make(chan error, 3)
	go func() {
		a.logger.Info("tuka daemon listening",
			"app", a.AppName, "address", boundAddr,
			"default_model_provider", a.DefaultModel,
			"model_providers", a.Providers)
		serveErrors <- httpServer.Serve(ln)
	}()
	if a.feishu != nil {
		go func() {
			if feishuErr := a.feishu.Start(ctx); feishuErr != nil && ctx.Err() == nil {
				a.logger.Error("Feishu bot stopped unexpectedly", "error", feishuErr)
			}
		}()
	}
	if a.scheduler != nil {
		go func() {
			if schedErr := a.scheduler.Start(ctx); schedErr != nil {
				serveErrors <- fmt.Errorf("scheduled task worker stopped: %w", schedErr)
			}
		}()
	}
	select {
	case err := <-serveErrors:
		if errors.Is(err, http.ErrServerClosed) {
			return nil
		}
		return err
	case <-ctx.Done():
		a.stopAPI()
		shutdownContext, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		return httpServer.Shutdown(shutdownContext)
	}
}

func buildIdleToolDeclarations(tools []tool.Tool) []*genai.Tool {
	var decls []*genai.FunctionDeclaration
	for _, candidate := range tools {
		declarer, ok := candidate.(interface {
			Declaration() *genai.FunctionDeclaration
		})
		if !ok {
			continue
		}
		if decl := declarer.Declaration(); decl != nil {
			decls = append(decls, decl)
		}
	}
	if len(decls) == 0 {
		return nil
	}
	return []*genai.Tool{{FunctionDeclarations: decls}}
}

func buildIdleEstimateRequest(modelName, instruction string, toolDecls []*genai.Tool, events []*session.Event) *adkmodel.LLMRequest {
	req := &adkmodel.LLMRequest{
		Model:  modelName,
		Config: &genai.GenerateContentConfig{Tools: toolDecls},
	}
	if strings.TrimSpace(instruction) != "" {
		req.Config.SystemInstruction = genai.NewContentFromText(instruction, genai.RoleUser)
	}
	contents := make([]*genai.Content, 0, len(events))
	for _, ev := range events {
		if ev == nil || ev.Partial || ev.Content == nil || usermemory.IsSnapshot(ev) {
			continue
		}
		contents = append(contents, ev.Content)
	}
	req.Contents = contents
	return req
}
