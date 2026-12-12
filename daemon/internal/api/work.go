package api

import (
	"context"
	"net/http"

	"github.com/arloor/tuka/daemon/internal/work"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/session"
)

func (s *Server) workFiles(ctx context.Context, user string) work.Files {
	return work.NewFiles(s.cfg.WorkDataDir, s.cfg.AppName, user, !s.cfg.Headless && user == s.cfg.DefaultUserID && AuthScopeFromContext(ctx) == ScopeLocalAdmin)
}
func projectWork(files work.Files, event *session.Event, view *EventView) {
	if mode, _ := event.Actions.StateDelta[work.ModeKey].(string); mode != "" && event.Author == "system" {
		view.Parts = []EventPart{{Type: "work_mode", Status: mode}}
		return
	}
	for i, p := range view.Parts {
		if p.Type == "tool_result" && p.Name == "write_artifact" {
			if raw, ok := p.Result.(map[string]any); ok {
				view.Parts[i].Result = files.ProjectEvent(raw, event)
			}
		}
	}
}
func (s *Server) changeWorkMode(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	id := r.PathValue("sessionID")
	var input struct {
		Mode   string `json:"mode"`
		Ticket string `json:"ticket"`
	}
	if !safeIdentity.MatchString(id) || decodeJSON(r.Body, 4096, &input) != nil {
		writeError(w, 400, "invalid_argument", "无效工作模式")
		return
	}
	release, ok := s.turns.tryAcquire(user, id)
	if !ok {
		writeError(w, 409, "session_busy", "请先等待当前回答结束")
		return
	}
	defer release()
	stored, err := s.storedSession(r.Context(), user, id)
	if err != nil {
		s.writeSessionLookupError(w, "work mode", err)
		return
	}
	delta, err := s.workFiles(r.Context(), user).ChangeMode(stored, input.Mode, input.Ticket)
	if err != nil {
		writeError(w, 409, "invalid_work_command", err.Error())
		return
	}
	if _, err = s.persistMode(r.Context(), stored, input.Mode, delta); err != nil {
		s.internalError(w, "work mode", err)
		return
	}
	s.getSession(w, r)
}
func (s *Server) persistMode(ctx context.Context, stored session.Session, mode string, delta map[string]any) (EventView, error) {
	ev := session.NewEvent(ctx, "work-mode-"+uuid.NewString())
	ev.Author = "system"
	ev.Actions.StateDelta = delta
	if err := s.cfg.Sessions.AppendEvent(ctx, stored, ev); err != nil {
		return EventView{}, err
	}
	view := s.projector().project(ev)
	projectWork(work.Files{}, ev, &view)
	if s.cfg.Events != nil {
		s.cfg.Events.Publish("work_mode_changed", map[string]any{"sessionId": stored.ID(), "mode": mode, "event": view})
	}
	return view, nil
}

func (s *Server) restoreArtifact(w http.ResponseWriter, r *http.Request) {
	if !s.requireLocalAdmin(w, r) {
		return
	}
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	sid := r.PathValue("sessionID")
	var input struct {
		ID      string `json:"id"`
		File    string `json:"file"`
		Content string `json:"content"`
	}
	if !safeIdentity.MatchString(sid) || decodeJSON(r.Body, 410000, &input) != nil {
		writeError(w, 400, "invalid_argument", "无效文件引用")
		return
	}
	release, ok := s.turns.tryAcquire(user, sid)
	if !ok {
		writeError(w, 409, "session_busy", "请先等待当前回答结束")
		return
	}
	defer release()
	stored, err := s.storedSession(r.Context(), user, sid)
	if err != nil {
		s.writeSessionLookupError(w, "restore artifact", err)
		return
	}
	path, err := s.workFiles(r.Context(), user).RestoreCopy(stored, input.ID, input.File, input.Content)
	if err != nil {
		writeError(w, 409, "artifact_unavailable", err.Error())
		return
	}
	writeJSON(w, 200, map[string]string{"file_path": path})
}
