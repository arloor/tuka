package api

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"image"
	"math"
	"net/url"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

var (
	rawCitationMarkerPattern   = regexp.MustCompile("cite[^]*")
	exactCitationMarkerPattern = regexp.MustCompile("^(?:cite[^]*)+$")
)

type SessionSummary struct {
	ProjectID      string   `json:"projectId,omitempty"`
	WorkspaceRoots []string `json:"workspaceRoots,omitempty"`
	ID             string   `json:"id"`
	Title          string   `json:"title"`
	Source         string   `json:"source,omitempty"`
	Model          string   `json:"model,omitempty"`
	UpdatedAt      string   `json:"updatedAt"`
	EventCount     int      `json:"eventCount"`
	Preview        string   `json:"preview,omitempty"`
}

// SessionListItem is deliberately independent from event history. The list
// endpoint returns id/title/updatedAt, plus optional model, source, and navigation flags.
type SessionListItem struct {
	ProjectID string `json:"projectId,omitempty"`
	ID        string `json:"id"`
	Title     string `json:"title"`
	Source    string `json:"source,omitempty"`
	Model     string `json:"model,omitempty"`
	UpdatedAt string `json:"updatedAt"`
	Pinned    bool   `json:"pinned,omitempty"`
	Archived  bool   `json:"archived,omitempty"`
	Unread    bool   `json:"unread,omitempty"`
}

type EventPart struct {
	Type     string `json:"type"`
	Text     string `json:"text,omitempty"`
	Name     string `json:"name,omitempty"`
	CallID   string `json:"callId,omitempty"`
	Status   string `json:"status,omitempty"`
	Args     any    `json:"args,omitempty"`
	Result   any    `json:"result,omitempty"`
	Data     string `json:"data,omitempty"`
	URL      string `json:"url,omitempty"`
	MIMEType string `json:"mimeType,omitempty"`
	Width    int    `json:"width,omitempty"`
	Height   int    `json:"height,omitempty"`
}

type UsageView struct {
	InputTokens          int32                                `json:"inputTokens,omitempty"`
	OutputTokens         int32                                `json:"outputTokens,omitempty"`
	ThinkingTokens       int32                                `json:"thinkingTokens,omitempty"`
	CachedTokens         int32                                `json:"cachedTokens,omitempty"`
	CacheWriteTokens     int64                                `json:"cacheWriteTokens,omitempty"`
	TotalTokens          int32                                `json:"totalTokens,omitempty"`
	EstimatedInputTokens int32                                `json:"estimatedInputTokens,omitempty"`
	ProviderWindowTokens int32                                `json:"providerWindowTokens,omitempty"`
	CacheAnomalies       []contracts.PromptCacheAnomalyRecord `json:"cacheAnomalies,omitempty"`
}

type EventView struct {
	ID           string      `json:"id"`
	ResponseID   string      `json:"responseId,omitempty"`
	InvocationID string      `json:"invocationId,omitempty"`
	Author       string      `json:"author"`
	Partial      bool        `json:"partial,omitempty"`
	Reset        bool        `json:"reset,omitempty"`
	Timestamp    string      `json:"timestamp"`
	Parts        []EventPart `json:"parts"`
	Usage        *UsageView  `json:"usage,omitempty"`
	Error        *ErrorView  `json:"error,omitempty"`
}

type projector struct {
	sequences             map[string]int
	restoreHostedSearches bool
	media                 *localmedia.Store
	mediaDims             map[string][2]int
	lastCompactionSpan    string
}

func newProjector() *projector {
	return &projector{sequences: make(map[string]int)}
}

func (s *Server) projector() *projector {
	var media *localmedia.Store
	if s != nil {
		media = s.cfg.Media
	}
	return &projector{
		sequences: make(map[string]int),
		media:     media,
	}
}

func (p *projector) lookupMediaDimensions(ref string) (int, int) {
	if p == nil || p.media == nil || strings.TrimSpace(ref) == "" {
		return 0, 0
	}
	if p.mediaDims != nil {
		if dims, ok := p.mediaDims[ref]; ok {
			return dims[0], dims[1]
		}
	}
	w, h, ok := p.media.Dimensions(context.Background(), ref)
	if p.mediaDims == nil {
		p.mediaDims = make(map[string][2]int)
	}
	if ok {
		p.mediaDims[ref] = [2]int{w, h}
		return w, h
	}
	p.mediaDims[ref] = [2]int{0, 0}
	return 0, 0
}

func isCompactionEvent(event *session.Event) bool {
	return event != nil && event.Actions.Compaction != nil
}

func isInternalEvent(event *session.Event) bool {
	return usermemory.IsSnapshot(event) || workspace.IsSnapshot(event)
}

func compactionStatusMetadata(event *session.Event) (map[string]any, bool) {
	if event == nil || event.CustomMetadata == nil {
		return nil, false
	}
	raw, ok := event.CustomMetadata[contracts.CompactionStatusMetadataKey].(map[string]any)
	return raw, ok && raw != nil
}

func compactionRecordMetadata(event *session.Event) (map[string]any, bool) {
	if event == nil || event.CustomMetadata == nil {
		return nil, false
	}
	raw, ok := event.CustomMetadata[contracts.CompactionRecordMetadataKey].(map[string]any)
	return raw, ok && raw != nil
}

func compactionSummaryText(comp *session.EventCompaction) string {
	if comp == nil || comp.CompactedContent == nil {
		return ""
	}
	var parts []string
	for _, part := range comp.CompactedContent.Parts {
		if part != nil && !part.Thought && strings.TrimSpace(part.Text) != "" {
			parts = append(parts, strings.TrimSpace(part.Text))
		}
	}
	return strings.Join(parts, "\n\n")
}

func (p *projector) projectStoredCompaction(event *session.Event) EventView {
	comp := event.Actions.Compaction
	if comp == nil {
		return EventView{}
	}
	if !comp.StartTimestamp.IsZero() && !comp.EndTimestamp.IsZero() {
		spanKey := comp.StartTimestamp.UTC().Format(time.RFC3339Nano) + "|" + comp.EndTimestamp.UTC().Format(time.RFC3339Nano)
		if p.lastCompactionSpan == spanKey {
			return EventView{}
		}
		p.lastCompactionSpan = spanKey
	}
	details := make(map[string]any, 6)
	if !comp.StartTimestamp.IsZero() && !comp.EndTimestamp.IsZero() {
		details["startTimestamp"] = comp.StartTimestamp.UTC().Format(time.RFC3339Nano)
		details["endTimestamp"] = comp.EndTimestamp.UTC().Format(time.RFC3339Nano)
	}
	if rec, ok := compactionRecordMetadata(event); ok {
		if trigger, _ := rec["trigger"].(string); strings.TrimSpace(trigger) != "" {
			details["trigger"] = strings.TrimSpace(trigger)
		}
		if v := parseMetadataInt(rec["budget_before"]); v > 0 {
			details["budgetBefore"] = v
		}
		if v := parseMetadataInt(rec["budget_after"]); v > 0 {
			details["budgetAfter"] = v
		}
		if v := parseMetadataInt(rec["event_count"]); v > 0 {
			details["eventCount"] = v
		}
	}
	var result any
	if len(details) > 0 {
		result = details
	}
	return EventView{
		ID:           event.ID,
		InvocationID: event.InvocationID,
		Author:       "system",
		Partial:      false,
		Timestamp:    event.Timestamp.UTC().Format(time.RFC3339Nano),
		Parts: []EventPart{{
			Type:   "compaction",
			CallID: event.ID,
			Status: contracts.CompactionStatusCompleted,
			Text:   compactionSummaryText(comp),
			Result: result,
		}},
	}
}

func (p *projector) projectLiveCompaction(event *session.Event, raw map[string]any) EventView {
	attemptID, _ := raw["id"].(string)
	attemptID = strings.TrimSpace(attemptID)
	status, _ := raw["status"].(string)
	status = strings.TrimSpace(status)
	if attemptID == "" || status == "" {
		return EventView{}
	}
	eventID, _ := raw["event_id"].(string)
	eventID = strings.TrimSpace(eventID)
	viewID := attemptID
	if status == contracts.CompactionStatusCompleted && eventID != "" {
		viewID = eventID
	}
	summaryText, _ := raw["text"].(string)
	summaryText = strings.TrimSpace(summaryText)
	details := make(map[string]any, 5)
	if trigger, _ := raw["trigger"].(string); strings.TrimSpace(trigger) != "" {
		details["trigger"] = strings.TrimSpace(trigger)
	}
	if v := parseMetadataInt(raw["budget_before"]); v > 0 {
		details["budgetBefore"] = v
	}
	if v := parseMetadataInt(raw["budget_after"]); v > 0 {
		details["budgetAfter"] = v
	}
	if v := parseMetadataInt(raw["threshold"]); v > 0 {
		details["threshold"] = v
	}
	if v := parseMetadataInt(raw["event_count"]); v > 0 {
		details["eventCount"] = v
	}
	var result any
	if len(details) > 0 {
		result = details
	}
	return EventView{
		ID:           viewID,
		ResponseID:   attemptID,
		InvocationID: event.InvocationID,
		Author:       "system",
		Partial:      status == contracts.CompactionStatusCompacting,
		Timestamp:    event.Timestamp.UTC().Format(time.RFC3339Nano),
		Parts: []EventPart{{
			Type:   "compaction",
			CallID: attemptID,
			Status: status,
			Text:   summaryText,
			Result: result,
		}},
	}
}

func (p *projector) project(event *session.Event) EventView {
	if isInternalEvent(event) {
		return EventView{}
	}
	if isCompactionEvent(event) {
		return p.projectStoredCompaction(event)
	}
	if raw, ok := compactionStatusMetadata(event); ok {
		return p.projectLiveCompaction(event, raw)
	}
	responseKey := strings.Join([]string{event.InvocationID, event.Branch, event.IsolationScope, event.Author}, "|")
	responseID := responseKey + ":" + strconv.Itoa(p.sequences[responseKey])
	if event.CustomMetadata != nil {
		if providerResponseID, ok := event.CustomMetadata[contracts.ResponseIDMetadataKey].(string); ok && strings.TrimSpace(providerResponseID) != "" {
			responseID = strings.TrimSpace(providerResponseID)
		}
	}
	view := EventView{
		ID:           event.ID,
		InvocationID: event.InvocationID,
		Author:       event.Author,
		Partial:      event.Partial,
		Timestamp:    event.Timestamp.UTC().Format(time.RFC3339Nano),
		Parts:        make([]EventPart, 0),
	}
	if event.ErrorCode != "" || event.ErrorMessage != "" {
		view.Error = &ErrorView{Code: event.ErrorCode, Message: event.ErrorMessage}
	}
	var orderedHosted []positionedHostedToolStatus
	if event.CustomMetadata != nil {
		view.Reset, _ = event.CustomMetadata[contracts.StreamResetMetadataKey].(bool)
		if raw, ok := event.CustomMetadata[contracts.HostedToolStatusMetadataKey].(map[string]any); ok {
			name, _ := raw["name"].(string)
			callID, _ := raw["call_id"].(string)
			status, _ := raw["status"].(string)
			if name != "" && callID != "" && status != "" {
				view.Parts = append(view.Parts, EventPart{
					Type: "hosted_tool_status", Name: name, CallID: callID, Status: status,
				})
			}
		}
		orderedHosted = extractOrderedHostedToolStatuses(event.CustomMetadata[contracts.HostedToolStatusesMetadataKey])
	}
	if p.restoreHostedSearches && !event.Partial {
		for _, search := range adkbridge.StoredWebSearchStatuses(event.Content) {
			var existing *EventPart
			if index := slices.IndexFunc(view.Parts, func(part EventPart) bool {
				return part.Type == "hosted_tool_status" && part.Name == search.Name && part.CallID == search.CallID
			}); index >= 0 {
				existing = &view.Parts[index]
			} else if index := slices.IndexFunc(orderedHosted, func(item positionedHostedToolStatus) bool {
				return item.part.Name == search.Name && item.part.CallID == search.CallID
			}); index >= 0 {
				existing = &orderedHosted[index].part
			}
			if existing != nil {
				if existing.Status == "searching" || existing.Status == "in_progress" {
					switch search.Status {
					case "completed", "succeeded", "success", "failed", "error", "incomplete", "expired", "cancelled", "canceled":
						existing.Status = search.Status
					}
				}
				continue
			}
			view.Parts = append(view.Parts, EventPart{
				Type: "hosted_tool_status", Name: search.Name, CallID: search.CallID, Status: search.Status,
			})
		}
	}
	hasResponsePart := len(view.Parts) > 0 || len(orderedHosted) > 0
	citationRenderer := newCitationMarkdownRenderer(event.CitationMetadata, event.Content)
	var visibleTextOffset int32
	if event.Content != nil {
		for partIdx, part := range event.Content.Parts {
			for _, item := range orderedHosted {
				if item.partIndex == partIdx {
					view.Parts = append(view.Parts, item.part)
				}
			}
			if part == nil {
				continue
			}
			switch {
			case part.InlineData != nil && strings.HasPrefix(part.InlineData.MIMEType, "image/"):
				hasResponsePart = true
				w, h := 0, 0
				if cfg, _, err := image.DecodeConfig(bytes.NewReader(part.InlineData.Data)); err == nil && cfg.Width > 0 && cfg.Height > 0 {
					w, h = cfg.Width, cfg.Height
				}
				view.Parts = append(view.Parts, EventPart{
					Type: "image", Data: base64.StdEncoding.EncodeToString(part.InlineData.Data),
					Name: part.InlineData.DisplayName, MIMEType: part.InlineData.MIMEType,
					Width: w, Height: h,
				})
			case part.FileData != nil && strings.HasPrefix(part.FileData.MIMEType, "image/"):
				hasResponsePart = true
				w, h := p.lookupMediaDimensions(part.FileData.FileURI)
				view.Parts = append(view.Parts, EventPart{
					Type: "image", URL: localmedia.ToDisplayURL(part.FileData.FileURI),
					Name: part.FileData.DisplayName, MIMEType: part.FileData.MIMEType,
					Width: w, Height: h,
				})
			case part.FileData != nil:
				hasResponsePart = true
				view.Parts = append(view.Parts, EventPart{
					Type: "file", URL: localmedia.ToDisplayURL(part.FileData.FileURI),
					Name: part.FileData.DisplayName, MIMEType: part.FileData.MIMEType,
				})
			case part.FunctionCall != nil:
				hasResponsePart = true
				view.Parts = append(view.Parts, EventPart{
					Type: "tool_call", Name: part.FunctionCall.Name,
					CallID: part.FunctionCall.ID, Args: part.FunctionCall.Args,
				})
			case part.FunctionResponse != nil:
				view.Parts = append(view.Parts, EventPart{
					Type: "tool_result", Name: part.FunctionResponse.Name,
					CallID: part.FunctionResponse.ID, Result: part.FunctionResponse.Response,
				})
			case part.Text != "" && part.Thought:
				if event.Partial || strings.TrimSpace(part.Text) != "" {
					hasResponsePart = true
					view.Parts = append(view.Parts, EventPart{Type: "thinking", Text: part.Text})
				}
			case part.Text != "":
				rendered := citationRenderer.render(part.Text, visibleTextOffset)
				visibleTextOffset += int32(len([]rune(part.Text)))
				if rendered != "" && (event.Partial || strings.TrimSpace(rendered) != "") {
					hasResponsePart = true
					view.Parts = append(view.Parts, EventPart{Type: "text", Text: rendered})
				}
			}
		}
	}
	contentLen := 0
	if event.Content != nil {
		contentLen = len(event.Content.Parts)
	}
	for _, item := range orderedHosted {
		if item.partIndex >= contentLen {
			view.Parts = append(view.Parts, item.part)
		}
	}
	if usage := event.UsageMetadata; usage != nil {
		view.Usage = &UsageView{
			InputTokens: usage.PromptTokenCount, OutputTokens: usage.CandidatesTokenCount,
			ThinkingTokens: usage.ThoughtsTokenCount, CachedTokens: usage.CachedContentTokenCount,
			TotalTokens: usage.TotalTokenCount,
		}
		if cacheWriteTokens, ok := contracts.MetadataTokenCount(event.CustomMetadata, contracts.UsageCacheWriteTokensMetadataKey); ok {
			view.Usage.CacheWriteTokens = cacheWriteTokens
		}
	}
	estimated, _ := contracts.MetadataTokenCount(event.CustomMetadata, contracts.EstimatedInputTokensMetadataKey)
	window, _ := contracts.MetadataTokenCount(event.CustomMetadata, contracts.ContextWindowTokensMetadataKey)
	if estimated > 0 || window > 0 {
		if view.Usage == nil {
			view.Usage = &UsageView{}
		}
		view.Usage.EstimatedInputTokens = int32(min(estimated, math.MaxInt32))
		view.Usage.ProviderWindowTokens = int32(min(window, math.MaxInt32))
	}
	if anomalies := extractPromptCacheAnomalies(event.CustomMetadata); len(anomalies) > 0 {
		if view.Usage == nil {
			view.Usage = &UsageView{}
		}
		view.Usage.CacheAnomalies = anomalies
	}
	if hasResponsePart || view.Reset {
		view.ResponseID = responseID
		if !event.Partial {
			p.sequences[responseKey]++
		}
	}
	return view
}

type positionedHostedToolStatus struct {
	part      EventPart
	partIndex int
}

func extractPromptCacheAnomalies(metadata map[string]any) []contracts.PromptCacheAnomalyRecord {
	if metadata == nil {
		return nil
	}
	raw := metadata[contracts.PromptCacheAnomaliesMetadataKey]
	if raw == nil {
		return nil
	}
	var out []contracts.PromptCacheAnomalyRecord
	switch typed := raw.(type) {
	case []contracts.PromptCacheAnomalyRecord:
		for _, item := range typed {
			if strings.TrimSpace(item.Code) == "" {
				continue
			}
			out = append(out, item)
		}
	case []any:
		for _, item := range typed {
			m, ok := item.(map[string]any)
			if !ok {
				continue
			}
			code, _ := m["code"].(string)
			summary, _ := m["summary"].(string)
			code = strings.TrimSpace(code)
			if code == "" {
				continue
			}
			out = append(out, contracts.PromptCacheAnomalyRecord{Code: code, Summary: strings.TrimSpace(summary)})
		}
	}
	return out
}

func extractOrderedHostedToolStatuses(raw any) []positionedHostedToolStatus {
	if raw == nil {
		return nil
	}
	var entries []map[string]any
	switch typed := raw.(type) {
	case []map[string]any:
		entries = typed
	case []any:
		entries = make([]map[string]any, 0, len(typed))
		for _, item := range typed {
			if m, ok := item.(map[string]any); ok {
				entries = append(entries, m)
			}
		}
	default:
		return nil
	}
	out := make([]positionedHostedToolStatus, 0, len(entries))
	for _, entry := range entries {
		name, _ := entry["name"].(string)
		callID, _ := entry["call_id"].(string)
		status, _ := entry["status"].(string)
		if name == "" || callID == "" || status == "" {
			continue
		}
		partIndex := parseMetadataInt(entry["part_index"])
		if partIndex < 0 {
			partIndex = 0
		}
		out = append(out, positionedHostedToolStatus{
			part: EventPart{
				Type: "hosted_tool_status", Name: name, CallID: callID, Status: status,
			},
			partIndex: partIndex,
		})
	}
	return out
}

func parseMetadataInt(raw any) int {
	switch v := raw.(type) {
	case int:
		return v
	case int32:
		return int(v)
	case int64:
		return int(v)
	case float64:
		return int(v)
	case json.Number:
		if n, err := v.Int64(); err == nil {
			return int(n)
		}
	}
	return 0
}

type citationMarkdownItem struct {
	start  int32
	end    int32
	title  string
	url    string
	number int
}

type citationMarkdownRenderer struct {
	items      []citationMarkdownItem
	linkedURLs map[string]bool
}

func newCitationMarkdownRenderer(metadata *genai.CitationMetadata, content *genai.Content) citationMarkdownRenderer {
	if metadata == nil {
		return citationMarkdownRenderer{}
	}
	var visibleText strings.Builder
	if content != nil {
		for _, part := range content.Parts {
			if part != nil && !part.Thought {
				visibleText.WriteString(part.Text)
			}
		}
	}
	linkedURLs := make(map[string]bool)
	sourceNumbers := make(map[string]int)
	items := make([]citationMarkdownItem, 0, len(metadata.Citations))
	for _, citation := range metadata.Citations {
		if citation == nil || citation.StartIndex < 0 || citation.EndIndex <= citation.StartIndex {
			continue
		}
		citationURL, ok := safeCitationURL(citation.URI)
		if !ok {
			continue
		}
		number, exists := sourceNumbers[citationURL]
		if !exists {
			number = len(sourceNumbers) + 1
			sourceNumbers[citationURL] = number
			linkedURLs[citationURL] = spanContainsMarkdownLinkTo(visibleText.String(), citationURL)
		}
		items = append(items, citationMarkdownItem{
			start: citation.StartIndex, end: citation.EndIndex,
			title: compactText(citation.Title, 120), url: citationURL, number: number,
		})
	}
	sort.SliceStable(items, func(i, j int) bool {
		if items[i].start != items[j].start {
			return items[i].start < items[j].start
		}
		if items[i].end != items[j].end {
			return items[i].end < items[j].end
		}
		return items[i].number < items[j].number
	})
	return citationMarkdownRenderer{items: items, linkedURLs: linkedURLs}
}

func safeCitationURL(raw string) (string, bool) {
	parsed, err := url.ParseRequestURI(strings.TrimSpace(raw))
	if err != nil || (parsed.Scheme != "http" && parsed.Scheme != "https") || parsed.Host == "" || parsed.User != nil {
		return "", false
	}
	return parsed.String(), true
}

func spanContainsMarkdownLinkTo(span, targetURL string) bool {
	for searchFrom := 0; searchFrom < len(span); {
		relativeStart := strings.Index(span[searchFrom:], "](")
		if relativeStart < 0 {
			return false
		}
		destinationStart := searchFrom + relativeStart + 2
		destination := strings.TrimLeft(span[destinationStart:], " \t\r\n")
		var candidate string
		if strings.HasPrefix(destination, "<") {
			if end := strings.IndexByte(destination[1:], '>'); end >= 0 {
				candidate = destination[1 : end+1]
			}
		} else {
			end := strings.IndexAny(destination, " \t\r\n)")
			if end < 0 {
				end = len(destination)
			}
			candidate = destination[:end]
		}
		if normalized, ok := safeCitationURL(candidate); ok && normalized == targetURL {
			return true
		}
		searchFrom = destinationStart
	}
	return false
}

func (r citationMarkdownRenderer) render(text string, base int32) string {
	runes := []rune(text)
	limit := base + int32(len(runes))
	var builder strings.Builder
	cursor := int32(0)
	for index := 0; index < len(r.items); {
		item := r.items[index]
		if item.start < base || item.end > limit {
			index++
			continue
		}
		localStart, localEnd := item.start-base, item.end-base
		if localStart < cursor {
			index++
			continue
		}
		builder.WriteString(string(runes[cursor:localStart]))
		span := string(runes[localStart:localEnd])
		isMarker := exactCitationMarkerPattern.MatchString(strings.TrimSpace(span))
		groupEnd := index + 1
		for groupEnd < len(r.items) && r.items[groupEnd].start == item.start && r.items[groupEnd].end == item.end {
			groupEnd++
		}
		links := make([]string, 0, groupEnd-index)
		seenURLs := make(map[string]struct{}, groupEnd-index)
		for _, source := range r.items[index:groupEnd] {
			if _, duplicate := seenURLs[source.url]; duplicate {
				continue
			}
			seenURLs[source.url] = struct{}{}
			// Compatible providers can report offsets that omit a preamble.
			// Search the entire visible response, not the potentially shifted
			// span, before inserting a duplicate link into existing Markdown.
			// Real citation markers still need links at their own locations.
			if !isMarker && r.linkedURLs[source.url] {
				continue
			}
			links = append(links, source.markdown())
		}
		if isMarker {
			builder.WriteString(strings.Join(links, " "))
		} else {
			builder.WriteString(span)
			if len(links) > 0 {
				builder.WriteByte(' ')
				builder.WriteString(strings.Join(links, " "))
			}
		}
		cursor = localEnd
		index = groupEnd
	}
	builder.WriteString(string(runes[cursor:]))
	// Events written before citation metadata was persisted cannot recover their
	// source URLs. Hide the provider-private marker instead of exposing garbage.
	return rawCitationMarkerPattern.ReplaceAllString(builder.String(), "")
}

func (item citationMarkdownItem) markdown() string {
	if item.title == "" {
		return fmt.Sprintf("[来源 %d](<%s>)", item.number, item.url)
	}
	title := strings.ReplaceAll(item.title, "\\", "\\\\")
	title = strings.ReplaceAll(title, "\"", "\\\"")
	return fmt.Sprintf("[来源 %d](<%s> \"%s\")", item.number, item.url, title)
}

func sessionSummary(value session.Session) SessionSummary {
	title := "新对话"
	if stateTitle, err := value.State().Get(sessionTitleKey); err == nil {
		if text, ok := stateTitle.(string); ok && strings.TrimSpace(text) != "" {
			title = strings.TrimSpace(text)
		}
	}
	preview := ""
	eventCount := 0
	for event := range value.Events().All() {
		if !isInternalEvent(event) && !isCompactionEvent(event) {
			eventCount++
		}
	}
	model := sessionStateModel(value)
	for index := value.Events().Len() - 1; index >= 0 && preview == ""; index-- {
		event := value.Events().At(index)
		if event == nil || event.Content == nil || event.Author != "user" {
			continue
		}
		for _, part := range event.Content.Parts {
			if part != nil && part.Text != "" && !part.Thought {
				preview = compactText(part.Text, 72)
				break
			}
		}
	}
	return SessionSummary{
		ProjectID: workspace.SessionProject(value.State()), WorkspaceRoots: workspace.SessionRoots(value.State(), ""),
		ID: value.ID(), Title: title, Source: sessionStateSource(value), Model: model,
		UpdatedAt:  formatSessionActivityTime(sessionActivityTime(value)),
		EventCount: eventCount, Preview: preview,
	}
}

func sessionListItem(value session.Session) SessionListItem {
	title := "新对话"
	if stateTitle, err := value.State().Get(sessionTitleKey); err == nil {
		if text, ok := stateTitle.(string); ok && strings.TrimSpace(text) != "" {
			title = strings.TrimSpace(text)
		}
	}
	return SessionListItem{
		ProjectID: workspace.SessionProject(value.State()),
		ID:        value.ID(),
		Title:     title,
		Source:    sessionStateSource(value),
		Model:     sessionStateModel(value),
		UpdatedAt: formatSessionActivityTime(sessionActivityTime(value)),
	}
}

func sessionActivityTime(value session.Session) time.Time {
	stateValue, err := value.State().Get(sessioncatalog.ActivityTimeStateKey)
	if err != nil {
		return value.LastUpdateTime()
	}
	var millis int64
	switch typed := stateValue.(type) {
	case float64:
		millis = int64(typed)
	case int:
		millis = int64(typed)
	case int32:
		millis = int64(typed)
	case int64:
		millis = typed
	default:
		return value.LastUpdateTime()
	}
	if millis == 0 {
		return value.LastUpdateTime()
	}
	return time.UnixMilli(millis)
}

func formatSessionActivityTime(value time.Time) string {
	return value.UTC().Format("2006-01-02T15:04:05.000Z")
}

func sessionStateSource(value session.Session) string {
	stateSource, err := value.State().Get(sessionSourceKey)
	if err != nil {
		return ""
	}
	source, _ := stateSource.(string)
	source = strings.TrimSpace(source)
	if source == sessionSourceSchedule || source == sessionSourceFeishu {
		return source
	}
	return ""
}

func sessionStateModel(value session.Session) string {
	stateModel, err := value.State().Get(sessionModelKey)
	if err != nil {
		return ""
	}
	model, _ := stateModel.(string)
	return strings.TrimSpace(model)
}

func deriveTitle(message string) string {
	title := compactText(message, 28)
	if title == "" {
		return "新对话"
	}
	return title
}

func compactText(input string, maxRunes int) string {
	text := strings.Join(strings.Fields(strings.TrimSpace(input)), " ")
	runes := []rune(text)
	if len(runes) <= maxRunes {
		return text
	}
	if maxRunes < 2 {
		return string(runes[:maxRunes])
	}
	return fmt.Sprintf("%s…", string(runes[:maxRunes-1]))
}
