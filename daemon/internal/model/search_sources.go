package model

import (
	"encoding/json"
	"net/url"
	"strings"
)

// SearchSource is independent of citation offsets: a consulted page need not be cited.
type SearchSource struct {
	URL   string `json:"url"`
	Title string `json:"title,omitempty"`
}

// SearchSources keeps stable first-seen order across repeated stream snapshots.
type SearchSources []SearchSource

func (s *SearchSources) Add(raw, title string) {
	raw = strings.TrimSpace(raw)
	if len(raw) == 0 || len(raw) > 4096 || strings.ContainsAny(raw, " \t\r\n") {
		return
	}
	u, err := url.Parse(raw)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Hostname() == "" || u.User != nil {
		return
	}
	title = strings.Join(strings.Fields(title), " ")
	if r := []rune(title); len(r) > 160 {
		title = string(r[:160])
	}
	for i, source := range *s {
		if source.URL == raw {
			if source.Title == "" {
				(*s)[i].Title = title
			}
			return
		}
	}
	if len(*s) < 64 {
		*s = append(*s, SearchSource{URL: raw, Title: title})
	}
}

// Bound the extra history per response, accounting for JSON escaping.
func (s SearchSources) Bounded() SearchSources {
	remaining := 16 << 10
	var out SearchSources
	for _, source := range s {
		b, _ := json.Marshal(source)
		if len(b)+1 < remaining {
			remaining -= len(b) + 1
			out = append(out, source)
		}
	}
	return out
}
