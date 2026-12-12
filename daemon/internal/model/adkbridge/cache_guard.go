package adkbridge

import (
	"container/list"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"hash"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
)

type promptCacheToolScopeKey struct{}

// WithPromptCacheToolScope marks an intentional permission boundary for tool declarations.
func WithPromptCacheToolScope(ctx context.Context, scope string) context.Context {
	return context.WithValue(ctx, promptCacheToolScopeKey{}, scope)
}

func promptCacheToolScope(ctx context.Context) string {
	scope, _ := ctx.Value(promptCacheToolScopeKey{}).(string)
	return scope
}

// PromptCacheAnomaly describes a cache-prefix change without retaining prompt content.
type PromptCacheAnomaly struct {
	Code, CacheKey, Model, ToolScope, PrevToolScope string
	AddedTools, RemovedTools, SchemaChangedTools    []string
	ToolsReordered                                  bool
	PrevSystemBytes, CurrSystemBytes                int
	SystemDiffOffset, MutatedHistoryIndex           int
	InputTokens, CacheReadTokens, PrevInputTokens   int64
	Elapsed                                         time.Duration
}

// Summary returns a concise, privacy-safe Chinese diagnostic message for UI alerts.
func (a PromptCacheAnomaly) Summary() string {
	switch a.Code {
	case contracts.CacheAnomalyMissingKey:
		return "多轮调用缺少 PromptCacheKey（缓存亲和路由可能失效）"
	case contracts.CacheAnomalySystemMutated:
		if a.SystemDiffOffset >= 0 {
			return fmt.Sprintf("系统提示词发生变化（%dB → %dB，首处差异约 %dB）", a.PrevSystemBytes, a.CurrSystemBytes, a.SystemDiffOffset)
		}
		return fmt.Sprintf("系统提示词发生变化（%dB → %dB）", a.PrevSystemBytes, a.CurrSystemBytes)
	case contracts.CacheAnomalyToolsMutated:
		var details []string
		if len(a.AddedTools) > 0 {
			details = append(details, "新增 "+strings.Join(a.AddedTools, ", "))
		}
		if len(a.RemovedTools) > 0 {
			details = append(details, "移除 "+strings.Join(a.RemovedTools, ", "))
		}
		if len(a.SchemaChangedTools) > 0 {
			details = append(details, "Schema 变更 "+strings.Join(a.SchemaChangedTools, ", "))
		}
		if a.ToolsReordered {
			details = append(details, "顺序变化")
		}
		if len(details) > 0 {
			return "工具列表发生变化（" + strings.Join(details, "；") + "）"
		}
		return "工具列表发生变化"
	case contracts.CacheAnomalyHistoryPrefixMutated:
		if a.MutatedHistoryIndex >= 0 {
			return fmt.Sprintf("历史消息前缀被改写（第 %d 条）", a.MutatedHistoryIndex+1)
		}
		return "历史消息前缀被改写"
	case contracts.CacheAnomalyUnexpectedMiss:
		return fmt.Sprintf("前缀未变但缓存 0 命中（输入 %d tok，距上轮 %ds）", a.InputTokens, max(int64(0), int64(a.Elapsed/time.Second)))
	default:
		return a.Code
	}
}

// Record converts the anomaly into its compact, privacy-safe persistence/UI payload.
func (a PromptCacheAnomaly) Record() contracts.PromptCacheAnomalyRecord {
	return contracts.PromptCacheAnomalyRecord{Code: a.Code, Summary: a.Summary()}
}

const (
	cacheGuardCapacity = 128
	systemChunkSize    = 1024
)

type promptCacheGuard struct {
	mu      sync.Mutex
	lru     list.List
	entries map[string]*list.Element
}

type cacheFingerprint struct {
	model, toolScope string
	systemHash       [32]byte
	systemBytes      int
	systemChunks     [][16]byte
	toolsHash        [32]byte
	// Prefix each name with its tool kind to distinguish hosted tools from
	// functions with the same name.
	toolNames        []string
	toolSchemaHashes map[string][16]byte
	history          [][32]byte
}

type cacheGuardEntry struct {
	key string
	cacheFingerprint
	at          time.Time
	inputTokens int64
}

type cacheGuardCheck struct {
	current                                                             cacheFingerprint
	anomalies                                                           []PromptCacheAnomaly
	hasPrev, compacted, modelStable, toolScopeStable, localPrefixStable bool
	prevAt                                                              time.Time
	prevInputTokens                                                     int64
}

func (c cacheGuardCheck) anomaly(code, key, prevScope string) PromptCacheAnomaly {
	return PromptCacheAnomaly{
		Code: code, CacheKey: key, Model: c.current.model,
		ToolScope: c.current.toolScope, PrevToolScope: prevScope,
		SystemDiffOffset: -1, MutatedHistoryIndex: -1,
	}
}

func (g *promptCacheGuard) checkBefore(key string, req tukemodel.Request, toolScope string, compacted bool, _ time.Time) cacheGuardCheck {
	messages := req.Messages
	systemEnd := 0
	for systemEnd < len(messages) && messages[systemEnd].Role == "system" {
		systemEnd++
	}
	history := messages[systemEnd:]
	check := cacheGuardCheck{compacted: compacted}
	if key == "" {
		check.current.model, check.current.toolScope = req.Model, toolScope
		if len(history) >= 3 && slices.ContainsFunc(history, func(m tukemodel.Message) bool { return m.Role == "assistant" }) {
			check.anomalies = append(check.anomalies, check.anomaly(contracts.CacheAnomalyMissingKey, key, ""))
		}
		return check
	}
	check.current = fingerprintCacheRequest(req, toolScope, messages[:systemEnd], history)

	g.mu.Lock()
	element := g.entries[key]
	var prev cacheGuardEntry
	if element != nil {
		prev = element.Value.(cacheGuardEntry)
		g.lru.MoveToFront(element)
	}
	g.mu.Unlock()
	if element == nil {
		return check
	}

	check.hasPrev = true
	check.prevAt, check.prevInputTokens = prev.at, prev.inputTokens
	check.modelStable = prev.model == req.Model
	check.toolScopeStable = prev.toolScope == toolScope
	if compacted || !check.modelStable {
		return check
	}

	curr := check.current
	toolsStable := prev.toolsHash == curr.toolsHash
	if !toolsStable && check.toolScopeStable {
		anomaly := check.anomaly(contracts.CacheAnomalyToolsMutated, key, prev.toolScope)
		classifyCacheTools(prev.cacheFingerprint, curr, &anomaly)
		check.anomalies = append(check.anomalies, anomaly)
	}
	systemStable := prev.systemHash == curr.systemHash
	if !systemStable {
		anomaly := check.anomaly(contracts.CacheAnomalySystemMutated, key, prev.toolScope)
		anomaly.PrevSystemBytes, anomaly.CurrSystemBytes = prev.systemBytes, curr.systemBytes
		anomaly.SystemDiffOffset = systemDiffOffset(prev.systemChunks, curr.systemChunks)
		check.anomalies = append(check.anomalies, anomaly)
	}
	historyStable := true
	for i := range min(len(prev.history), len(curr.history)) {
		if prev.history[i] != curr.history[i] {
			anomaly := check.anomaly(contracts.CacheAnomalyHistoryPrefixMutated, key, prev.toolScope)
			anomaly.MutatedHistoryIndex = i
			check.anomalies = append(check.anomalies, anomaly)
			historyStable = false
			break
		}
	}
	check.localPrefixStable = toolsStable && systemStable && historyStable
	return check
}

func (g *promptCacheGuard) recordAfter(key string, check cacheGuardCheck, usage contracts.TokenUsage, usageSeen bool, callErr error, now time.Time) *PromptCacheAnomaly {
	if key == "" || callErr != nil {
		return nil
	}
	entry := cacheGuardEntry{key: key, cacheFingerprint: check.current, at: now}
	if usageSeen {
		entry.inputTokens = usage.InputTokens
	}

	g.mu.Lock()
	if g.entries == nil {
		g.entries = make(map[string]*list.Element)
	}
	if element := g.entries[key]; element != nil {
		element.Value = entry
		g.lru.MoveToFront(element)
	} else {
		g.entries[key] = g.lru.PushFront(entry)
		if g.lru.Len() > cacheGuardCapacity {
			oldest := g.lru.Back()
			delete(g.entries, oldest.Value.(cacheGuardEntry).key)
			g.lru.Remove(oldest)
		}
	}
	g.mu.Unlock()

	elapsed := now.Sub(check.prevAt)
	if usageSeen && check.hasPrev && !check.compacted && check.modelStable && check.toolScopeStable &&
		check.localPrefixStable && elapsed >= 0 && elapsed <= 2*time.Minute &&
		check.prevInputTokens >= 4096 && usage.InputTokens >= 4096 && usage.CacheReadTokens == 0 {
		anomaly := check.anomaly(contracts.CacheAnomalyUnexpectedMiss, key, check.current.toolScope)
		anomaly.InputTokens, anomaly.CacheReadTokens = usage.InputTokens, usage.CacheReadTokens
		anomaly.PrevInputTokens, anomaly.Elapsed = check.prevInputTokens, elapsed
		return &anomaly
	}
	return nil
}

func fingerprintCacheRequest(req tukemodel.Request, scope string, system, history []tukemodel.Message) cacheFingerprint {
	fp := cacheFingerprint{model: req.Model, toolScope: scope}
	// Fingerprint each system message and hash its text in fixed-size chunks
	// across message boundaries for byte-offset diagnostics.
	systemHash := sha256.New()
	var chunk [systemChunkSize]byte
	var used int
	for _, m := range system {
		sum := cacheMessageHash(m)
		systemHash.Write(sum[:])
		fp.systemBytes += len(m.Content)
		for remaining := m.Content; len(remaining) > 0; {
			n := copy(chunk[used:], remaining)
			used += n
			remaining = remaining[n:]
			if used == len(chunk) {
				fp.systemChunks = append(fp.systemChunks, cacheDigest16(sha256.Sum256(chunk[:])))
				used = 0
			}
		}
	}
	if used > 0 {
		fp.systemChunks = append(fp.systemChunks, cacheDigest16(sha256.Sum256(chunk[:used])))
	}
	fp.systemHash = [32]byte(systemHash.Sum(nil))

	toolsHash := sha256.New()
	if count := len(req.HostedTools) + len(req.Tools); count > 0 {
		fp.toolNames = make([]string, 0, count)
		fp.toolSchemaHashes = make(map[string][16]byte, count)
	}
	addTool := func(name string, schema hash.Hash) {
		sum := [32]byte(schema.Sum(nil))
		fp.toolNames = append(fp.toolNames, name)
		fp.toolSchemaHashes[name] = cacheDigest16(sum)
		cacheHashText(toolsHash, name)
		toolsHash.Write(sum[:])
	}
	for _, tool := range req.HostedTools {
		schema := sha256.New()
		cacheHashBool(schema, tool.EnableImageUnderstanding)
		cacheHashBool(schema, tool.EnableImageSearch)
		cacheHashBool(schema, tool.EnableVideoUnderstanding)
		addTool("h"+string(tool.Type), schema)
	}
	for _, tool := range req.Tools {
		schema := sha256.New()
		cacheHashText(schema, tool.Description)
		cacheHashBool(schema, tool.Strict)
		cacheHashBytes(schema, tool.Parameters)
		addTool("f"+tool.Name, schema)
	}
	fp.toolsHash = [32]byte(toolsHash.Sum(nil))

	if len(history) > 1 {
		fp.history = make([][32]byte, len(history)-1)
		for i := range fp.history {
			fp.history[i] = cacheMessageHash(history[i])
		}
	}
	return fp
}

func systemDiffOffset(prev, curr [][16]byte) int {
	n := min(len(prev), len(curr))
	for i := range n {
		if prev[i] != curr[i] {
			return i * systemChunkSize
		}
	}
	if len(prev) != len(curr) {
		return n * systemChunkSize
	}
	return -1
}

func classifyCacheTools(prev, curr cacheFingerprint, anomaly *PromptCacheAnomaly) {
	var prevCommon, currCommon []string
	for _, name := range prev.toolNames {
		if _, exists := curr.toolSchemaHashes[name]; exists {
			prevCommon = append(prevCommon, name)
		} else {
			anomaly.RemovedTools = append(anomaly.RemovedTools, name[1:])
		}
	}
	for _, name := range curr.toolNames {
		if old, exists := prev.toolSchemaHashes[name]; exists {
			currCommon = append(currCommon, name)
			if old != curr.toolSchemaHashes[name] {
				anomaly.SchemaChangedTools = append(anomaly.SchemaChangedTools, name[1:])
			}
		} else {
			anomaly.AddedTools = append(anomaly.AddedTools, name[1:])
		}
	}
	anomaly.ToolsReordered = !slices.Equal(prevCommon, currCommon)
	slices.Sort(anomaly.AddedTools)
	slices.Sort(anomaly.RemovedTools)
	slices.Sort(anomaly.SchemaChangedTools)
}

func cacheMessageHash(m tukemodel.Message) [32]byte {
	h := sha256.New()
	cacheHashText(h, m.Role)
	cacheHashText(h, m.Content)
	cacheHashText(h, m.Thinking)
	cacheHashText(h, m.ToolCallID)
	cacheHashText(h, m.Name)
	cacheHashBool(h, m.CacheBreakpoint)
	cacheHashSize(h, len(m.ToolCalls))
	for _, call := range m.ToolCalls {
		cacheHashText(h, call.ID)
		cacheHashText(h, call.Name)
		cacheHashBytes(h, call.Arguments)
	}
	cacheHashBytes(h, m.RawItems)
	cacheHashSize(h, len(m.Images))
	for _, image := range m.Images {
		cacheHashText(h, image.URL)
		cacheHashText(h, image.MIMEType)
		cacheHashSize(h, len(image.Data))
		sum := sha256.Sum256(image.Data)
		h.Write(sum[:])
	}
	cacheHashSize(h, len(m.Files))
	for _, file := range m.Files {
		cacheHashText(h, file.Name)
		cacheHashText(h, file.URL)
		cacheHashText(h, file.MIMEType)
	}
	return [32]byte(h.Sum(nil))
}

func cacheDigest16(sum [32]byte) [16]byte {
	return [16]byte(sum[:16])
}

func cacheHashText(h hash.Hash, s string) {
	cacheHashBytes(h, []byte(s))
}

func cacheHashBytes(h hash.Hash, b []byte) {
	cacheHashSize(h, len(b))
	h.Write(b)
}

func cacheHashSize(h hash.Hash, n int) {
	var buf [8]byte
	binary.LittleEndian.PutUint64(buf[:], uint64(n))
	h.Write(buf[:])
}

func cacheHashBool(h hash.Hash, b bool) {
	var value byte
	if b {
		value = 1
	}
	h.Write([]byte{value})
}
