package work

import (
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/google/uuid"
)

// Files is scoped to an authenticated principal. Never accept a storage root from a tool.
type Files struct {
	root      string
	allowPath bool
}

func NewFiles(dataDir, app, user string, allowPath bool) Files {
	if dataDir == "" {
		return Files{}
	}
	owner := sha256.Sum256([]byte(app + "\x00" + user))
	return Files{filepath.Join(dataDir, "artifacts", "v1", fmt.Sprintf("%x", owner[:16])), allowPath}
}

type version struct {
	ID       string    `json:"artifact_id"`
	WorkID   string    `json:"work_id"`
	Revision int       `json:"revision"`
	Type     string    `json:"type"`
	Title    string    `json:"title"`
	Summary  string    `json:"summary,omitempty"`
	File     string    `json:"file"`
	Hash     string    `json:"sha256"`
	Header   int       `json:"header,omitempty"`
	Created  time.Time `json:"created"`
	Source   string    `json:"source,omitempty"`
}

var unavailable = errors.New("Artifact 文件不可用，请核对目标和版本")

func digest(b []byte) string { return fmt.Sprintf("%x", sha256.Sum256(b)) }
func (f Files) open(id string, create bool) (*os.Root, error) {
	if f.root == "" || !filepath.IsAbs(f.root) || uuid.Validate(id) != nil || len(id) != 36 {
		return nil, unavailable
	}
	if create {
		if err := os.MkdirAll(f.root, 0700); err != nil {
			return nil, err
		}
	}
	root, err := os.OpenRoot(f.root)
	if err != nil {
		return nil, unavailable
	}
	defer root.Close()
	if create {
		if err := root.Mkdir(id, 0700); err != nil && !os.IsExist(err) {
			return nil, err
		}
	}
	if st, err := root.Lstat(id); err != nil || !st.IsDir() {
		return nil, unavailable
	}
	return root.OpenRoot(id)
}

// Hard-link only after sync: unlike rename this cannot overwrite a prior version.
func publish(root *os.Root, name string, b []byte) error {
	tmp := ".writing-" + uuid.NewString()
	file, err := root.OpenFile(tmp, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		return err
	}
	defer root.Remove(tmp)
	if _, err = file.Write(b); err == nil {
		err = file.Sync()
	}
	closeErr := file.Close()
	if err != nil {
		return err
	}
	if closeErr != nil {
		return closeErr
	}
	return root.Link(tmp, name)
}
func (f Files) stage(workID, id string, rev int, doc Document) (version, error) {
	if id == "" {
		id = uuid.NewString()
	}
	root, err := f.open(id, true)
	if err != nil {
		return version{}, err
	}
	defer root.Close()
	return stageBody(root, workID, id, rev, doc, uuid.NewString(), time.Now().UTC())
}
func stageBody(root *os.Root, workID, id string, rev int, doc Document, key string, created time.Time) (version, error) {
	header := "# " + doc.Title + "\n\n"
	if strings.TrimSpace(strings.SplitN(doc.Content, "\n", 2)[0]) == "# "+doc.Title {
		header = ""
	}
	body := []byte(header + doc.Content)
	v := version{ID: id, WorkID: workID, Revision: rev, Type: doc.Type, Title: doc.Title, Summary: doc.Summary, Source: doc.Source, Created: created, Header: len(header), Hash: digest(body), File: fmt.Sprintf("%s-v%04d-%s.md", doc.Type, rev, key)}
	if _, err := root.Lstat(v.File + ".json"); err == nil {
		return v, nil
	}
	err := publish(root, v.File, body)
	if os.IsExist(err) {
		b, readErr := readFile(root, v.File, 66560)
		if readErr == nil && digest(b) == v.Hash {
			return v, nil
		}
	}
	return v, err
}
func readFile(root *os.Root, name string, limit int64) ([]byte, error) {
	if filepath.Base(name) != name || strings.ContainsAny(name, `/\:`) {
		return nil, unavailable
	}
	st, err := root.Lstat(name)
	if err != nil || !st.Mode().IsRegular() || st.Size() > limit {
		return nil, unavailable
	}
	file, err := root.Open(name)
	if err != nil {
		return nil, unavailable
	}
	defer file.Close()
	current, err := file.Stat()
	if err != nil || !os.SameFile(st, current) {
		return nil, unavailable
	}
	b, err := io.ReadAll(io.LimitReader(file, limit+1))
	if err != nil || int64(len(b)) > limit || !utf8.Valid(b) {
		return nil, unavailable
	}
	return b, nil
}

// A sidecar is a publication marker, written only for a persisted event. It contains no approval.
func (f Files) commit(v version) error {
	root, err := f.open(v.ID, false)
	if err != nil {
		return err
	}
	defer root.Close()
	if filepath.Base(v.File) != v.File || !strings.HasSuffix(v.File, ".md") {
		return unavailable
	}
	if st, err := root.Lstat(v.File + ".json"); err == nil && st.Mode().IsRegular() {
		return nil
	}
	b, err := readFile(root, v.File, 66560)
	if err != nil || digest(b) != v.Hash {
		return unavailable
	}
	meta, err := json.Marshal(v)
	if err != nil {
		return err
	}
	return publish(root, v.File+".json", meta)
}
func (f Files) resolve(path string) (version, error) {
	if !f.allowPath || !filepath.IsAbs(path) || path != filepath.Clean(path) || filepath.Dir(filepath.Dir(path)) != f.root || !strings.HasSuffix(path, ".md") {
		return version{}, unavailable
	}
	id, name := filepath.Base(filepath.Dir(path)), filepath.Base(path)
	root, err := f.open(id, false)
	if err != nil {
		return version{}, err
	}
	defer root.Close()
	b, err := readFile(root, name+".json", 32768)
	var v version
	if err != nil || json.Unmarshal(b, &v) != nil || v.File != name || v.ID != id {
		return version{}, unavailable
	}
	return v, nil
}
func (f Files) read(v version, reference bool) (ReadResult, error) {
	root, err := f.open(v.ID, false)
	if err != nil {
		return ReadResult{}, err
	}
	defer root.Close()
	b, err := readFile(root, v.File, 66560)
	if err != nil {
		return ReadResult{}, err
	}
	changed := digest(b) != v.Hash
	if changed && !reference {
		return ReadResult{}, errors.New("Artifact 文件已修改，不能按原版本批准，请重新审阅")
	}
	if !changed {
		if v.Header < 0 || v.Header > len(b) {
			return ReadResult{}, unavailable
		}
		b = b[v.Header:]
	}
	return ReadResult{ID: v.ID, WorkID: v.WorkID, Type: v.Type, Revision: v.Revision, Title: v.Title, Summary: v.Summary, Content: string(b), Modified: changed}, nil
}
