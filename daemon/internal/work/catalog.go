package work

import (
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"path/filepath"
	"strings"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/session"
)

// Keep one immutable reference per event, so ADK rollback also rewinds the catalog.
const versionKey = "workArtifactVersionV1"

type entry struct {
	legacyEvent, legacyCall string
	version
	Ticket   string `json:"ticket,omitempty"`
	Approved bool   `json:"approved,omitempty"`
}
type catalog []entry

func (c catalog) find(id string, rev int) *entry {
	for i := len(c) - 1; i >= 0; i-- {
		if c[i].ID == id && (rev == 0 || c[i].Revision == rev) {
			return &c[i]
		}
	}
	return nil
}
func (c catalog) byWork(work, kind string) *entry {
	for i := len(c) - 1; i >= 0; i-- {
		if c[i].WorkID == work && c[i].Type == kind {
			return &c[i]
		}
	}
	return nil
}
func (c catalog) pending(ticket string) *entry {
	if ticket == "" {
		return nil
	}
	for i := len(c) - 1; i >= 0; i-- {
		e := &c[i]
		if e.Ticket == ticket && !e.Approved && c.find(e.ID, 0) == e {
			return e
		}
	}
	return nil
}
func (c catalog) page(offset int) string {
	seen := map[string]bool{}
	var lines []string
	for i := len(c) - 1; i >= 0; i-- {
		e := c[i]
		if seen[e.ID] {
			continue
		}
		seen[e.ID] = true
		if len(seen) <= offset {
			continue
		}
		if len(lines) == 8 {
			lines = append(lines, fmt.Sprintf("更多：read_artifact(page=%d)", offset/8+2))
			break
		}
		status := "未批准"
		if e.Approved {
			status = "已批准"
		} else if e.Type == "walkthrough" {
			status = "完工说明"
		}
		lines = append(lines, fmt.Sprintf("%s v%d %s %.70q", e.ID, e.Revision, status, e.Title))
	}
	return strings.Join(lines, "\n")
}
func (f Files) Catalog(stored session.Session) catalog {
	var c catalog
	if stored == nil {
		return nil
	}
	calls := map[string]Document{}
	for ev := range stored.Events().All() {
		if ev.Partial {
			continue
		}
		if f.root != "" && ev.Content != nil {
			for _, part := range ev.Content.Parts {
				if part == nil {
					continue
				}
				if call := part.FunctionCall; call != nil && call.Name == "write_artifact" && call.ID != "" {
					b, _ := json.Marshal(call.Args)
					var doc Document
					if json.Unmarshal(b, &doc) == nil {
						calls[ev.InvocationID+"\x00"+call.ID] = doc
					}
				}
				if res := part.FunctionResponse; res != nil && res.Name == "write_artifact" {
					key := ev.InvocationID + "\x00" + res.ID
					doc, ok := calls[key]
					delete(calls, key)
					if !ok || res.Response["artifact_id"] != nil || res.Response["error"] != nil || ev.Actions.StateDelta[versionKey] != nil {
						continue
					}
					if e, ok := f.migrate(stored.ID(), ev, res.ID, res.Response, doc); ok {
						c = append(c, e)
					}
				}
			}
		}

		if raw, _ := ev.Actions.StateDelta[versionKey].(string); raw != "" {
			var e entry
			if json.Unmarshal([]byte(raw), &e) == nil && e.ID != "" {
				_ = f.Confirm(ev)
				c = append(c, e)
			}
		}
		if ev.Author == "user" && ev.Content != nil && len(ev.Content.Parts) > 0 && ev.Content.Parts[0] != nil {
			fields := strings.Fields(ev.Content.Parts[0].Text)
			if len(fields) > 0 && fields[0] == "/keep" {
				for i := range c {
					if c[i].legacyEvent != "" {
						c[i].Ticket = ""
					}
				}
			}
			if len(fields) >= 2 && fields[0] == "/approve" {
				if e := c.pending(fields[1]); e != nil {
					e.Approved = true
					e.Ticket = ""
				}
			}
		}
	}
	return c
}

// Project only persisted responses. Resolve paths here, not in stored model history.
func (f Files) Project(raw map[string]any, c catalog) map[string]any {
	id, _ := raw["artifact_id"].(string)
	file, _ := raw["file"].(string)
	if id == "" || file == "" {
		return raw
	}
	out := make(map[string]any, len(raw)+1)
	for k, v := range raw {
		out[k] = v
	}
	for _, e := range c {
		if e.ID == id && e.File == file {
			if err := f.commit(e.version); err == nil {
				if _, err = f.read(e.version, false); err == nil {
					if f.allowPath {
						out["file_path"] = filepath.Join(f.root, id, file)
					}
					return out
				}
			}
			break
		}
	}
	out["file_unavailable"] = true
	delete(out, "approval")
	return out
}
func (f Files) Confirm(ev *session.Event) error {
	if ev == nil || ev.Partial {
		return nil
	}
	raw, _ := ev.Actions.StateDelta[versionKey].(string)
	if raw == "" {
		return nil
	}
	var e entry
	if err := json.Unmarshal([]byte(raw), &e); err != nil {
		return err
	}
	return f.commit(e.version)
}
func (t *turn) state(s snapshot) (string, error) {
	if t.files.root != "" {
		if t.docs.byWork(s.ID, "implementation_plan") != nil {
			s.Plan = nil
		}
		if t.docs.byWork(s.ID, "walkthrough") != nil {
			s.Report = nil
		}
	}
	b, err := json.Marshal(s)
	return string(b), err
}
func (t *turn) restore(s *snapshot, kind string) error {
	e := t.docs.byWork(s.ID, kind)
	if e == nil {
		return nil
	}
	latest := e.Revision
	if kind == "implementation_plan" && s.Review && s.BaseRev > 0 {
		e = t.docs.find(e.ID, s.BaseRev)
		if e == nil {
			return unavailable
		}
	}
	r, err := t.files.read(e.version, false)
	if err != nil {
		return err
	}
	d := &Document{Type: r.Type, Title: r.Title, Content: r.Content, Summary: r.Summary}
	if kind == "implementation_plan" {
		s.Plan = d
		s.PlanRev = latest
	} else {
		s.Report = d
		s.ReportRev = e.Revision
	}
	return nil
}
func (t *turn) saveVersion(s snapshot, doc Document, r *receipt) (entry, error) {
	id := ""
	if prev := t.docs.byWork(s.ID, doc.Type); prev != nil {
		id = prev.ID
	}
	if (doc.ID != "" && doc.ID != id) || (doc.ExpectedRevision != 0 && doc.ExpectedRevision != r.Revision-1) {
		return entry{}, errors.New("目标方案或版本已变更，请重新读取")
	}
	if doc.Source != "" {
		v, err := t.files.resolve(doc.Source)
		if err != nil {
			return entry{}, err
		}
		if _, err = t.files.read(v, true); err != nil {
			return entry{}, err
		}
		if v.WorkID == s.ID {
			return entry{}, errors.New("仅导入其他工作时指定来源")
		}
		doc.Source = v.ID + "/" + v.File
	}
	v, err := t.files.stage(s.ID, id, r.Revision, doc)
	if err != nil {
		return entry{}, err
	}
	r.ID = v.ID
	r.File = v.File
	r.Hash = v.Hash
	r.Source = v.Source
	e := entry{version: v}
	if doc.Type == "implementation_plan" {
		e.Ticket = s.Ticket
	}
	return e, nil
}
func (t *turn) lookup(req ReadRequest) (ReadResult, error) {
	if req.Page > 0 && req.ID == "" && req.Path == "" && req.Revision == 0 && req.Type == "" && req.Page <= 100000 {
		return ReadResult{Content: t.docs.page((req.Page - 1) * 8)}, nil
	}
	if req.Page != 0 || req.Type != "" || req.Revision < 0 {
		return ReadResult{}, errors.New("请单独指定 path、id + revision 或 page")
	}
	if req.Path != "" && req.ID == "" && req.Revision == 0 {
		v, err := t.files.resolve(req.Path)
		if err != nil {
			return ReadResult{}, err
		}
		return t.files.read(v, true)
	}
	if req.Path != "" || req.ID == "" {
		return ReadResult{}, unavailable
	}
	e := t.docs.find(req.ID, req.Revision)
	if e == nil {
		return ReadResult{}, unavailable
	}
	r, err := t.files.read(e.version, false)
	r.Approved = e.Approved
	r.ReviewRequired = t.docs.pending(e.Ticket) != nil
	return r, err
}

// Mode changes carry no user/model content and participate in rollback.
const ModeKey = "workModeChangeV1"

func (f Files) ChangeMode(stored session.Session, mode, expected string) (map[string]any, error) {
	var s snapshot
	if raw, _ := stored.State().Get(stateKey); raw != nil {
		text, ok := raw.(string)
		if !ok || json.Unmarshal([]byte(text), &s) != nil {
			return nil, unavailable
		}
	}
	if mode != "auto" && mode != "plan" {
		return nil, errors.New("未知工作模式")
	}
	if expected != "" && expected != s.Ticket {
		return nil, errors.New("方案已更新，请刷新")
	}
	if s.Review == (mode == "plan") {
		return nil, errors.New("模式已变更，请刷新")
	}
	if mode == "plan" {
		if hasOpenTodos(s.Todos) {
			return nil, errors.New("请先完成当前清单")
		}
		s = snapshot{Review: true}
	} else {
		s.Review = false
		s.BaseRev = 0
		s.Approved = false
	}
	raw, err := json.Marshal(s)
	return map[string]any{stateKey: string(raw), ModeKey: mode}, err
}
func (f Files) ProjectEvent(raw map[string]any, ev *session.Event) map[string]any {
	text, _ := ev.Actions.StateDelta[versionKey].(string)
	var e entry
	if json.Unmarshal([]byte(text), &e) != nil {
		return raw
	}
	return f.Project(raw, catalog{e})
}

// Require a matching call, success receipt and original state delta. Never infer
// an approval from the Markdown or from a retained legacy snapshot alone.
func (f Files) migrate(sid string, ev *session.Event, call string, raw map[string]any, d Document) (entry, bool) {
	var r receipt
	b, _ := json.Marshal(raw)
	var s snapshot
	state, _ := ev.Actions.StateDelta[stateKey].(string)
	if ev.ID == "" || json.Unmarshal(b, &r) != nil || r.WorkID == "" || r.Revision < 1 || json.Unmarshal([]byte(state), &s) != nil || s.ID != r.WorkID {
		return entry{}, false
	}
	var original *Document
	var ticket string
	switch d.Type {
	case "implementation_plan":
		if s.PlanRev != r.Revision {
			return entry{}, false
		}
		original = s.Plan
		if s.Review && r.Approval == "/approve "+s.Ticket {
			ticket = s.Ticket
		}
	case "walkthrough":
		if s.ReportRev != r.Revision {
			return entry{}, false
		}
		original = s.Report
	default:
		return entry{}, false
	}
	if original == nil || original.Title != d.Title || original.Content != d.Content || d.Content == "" || len(d.Content) > 65536 || len(d.Title) > 512 {
		return entry{}, false
	}
	id := uuid.NewSHA1(uuid.NameSpaceOID, []byte(sid+"\x00"+s.ID+"\x00"+d.Type))
	key := uuid.NewSHA1(id, []byte(ev.ID+"\x00"+call))
	root, err := f.open(id.String(), true)
	if err != nil {
		return entry{}, false
	}
	defer root.Close()
	v, err := stageBody(root, s.ID, id.String(), r.Revision, d, key.String(), ev.Timestamp.UTC())
	if err != nil || f.commit(v) != nil {
		return entry{}, false
	}
	return entry{version: v, Ticket: ticket, legacyEvent: ev.ID, legacyCall: call}, true
}
func (c catalog) ProjectLegacy(f Files, eventID, callID string, raw map[string]any) map[string]any {
	if raw["artifact_id"] != nil || eventID == "" {
		return raw
	}
	for _, e := range c {
		if e.legacyEvent == eventID && e.legacyCall == callID {
			out := maps.Clone(raw)
			out["artifact_id"] = e.ID
			out["file"] = e.File
			out["sha256"] = e.Hash
			if e.Ticket == "" && !e.Approved {
				delete(out, "approval")
			}
			return f.Project(out, catalog{e})
		}
	}
	return raw
}

// RestoreCopy publishes only bytes matching an already committed session version.
// The new reference has no ticket and cannot replace the original approval target.
func (f Files) RestoreCopy(stored session.Session, id, file, body string) (string, error) {
	if !f.allowPath || body == "" || len(body) > 65536 {
		return "", unavailable
	}
	for _, e := range f.Catalog(stored) {
		if e.ID != id || e.File != file {
			continue
		}
		if _, err := f.read(e.version, false); err == nil {
			return "", errors.New("文件仍可用，请刷新会话")
		}
		original := body
		if e.Header != 0 {
			original = "# " + e.Title + "\n\n" + body
		}
		if digest([]byte(original)) != e.Hash {
			return "", unavailable
		}
		v, err := f.stage(e.WorkID, id, e.Revision, Document{Type: e.Type, Title: e.Title, Summary: e.Summary, Content: body, Source: id + "/" + file})
		if err != nil || v.Hash != e.Hash || f.commit(v) != nil {
			return "", unavailable
		}
		return filepath.Join(f.root, id, v.File), nil
	}
	return "", unavailable
}
