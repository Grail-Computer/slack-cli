package commands

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/howar31/slk/internal/api"
)

func TestWatch_FlagsRegistered(t *testing.T) {
	cmd := newWatchCommand(&GlobalFlags{})
	for _, name := range []string{"channel", "thread", "since", "match", "case-sensitive", "from", "include-self", "interval", "timeout"} {
		if cmd.Flags().Lookup(name) == nil {
			t.Errorf("missing --%s on watch", name)
		}
	}
}

func TestWatch_DryRun(t *testing.T) {
	var buf bytes.Buffer
	cmd := newWatchCommand(&GlobalFlags{DryRun: true})
	cmd.SetOut(&buf)
	cmd.SetArgs([]string{"--channel", "C0123456789", "--thread", "1700000000.000100", "--match", "done|shipped", "--since", "1700000000.000200"})
	if err := cmd.Execute(); err != nil {
		t.Fatalf("dry-run: %v", err)
	}
	for _, s := range []string{"[dry-run] watch", "channel=C0123456789", "thread=1700000000.000100", "since=1700000000.000200", "done|shipped"} {
		if !strings.Contains(buf.String(), s) {
			t.Errorf("dry-run output %q missing %q", buf.String(), s)
		}
	}
}

func TestWatch_RejectsBadInput(t *testing.T) {
	cases := [][]string{
		{"--channel", "C0123456789", "--interval", "1s"},
		{"--channel", "C0123456789", "--since", "yesterday"},
		{"--channel", "C0123456789", "--thread", "abc"},
		{"--channel", "C0123456789", "--match", "("},
		{"--channel", "C0123456789", "--timeout", "-1s"},
	}
	for _, args := range cases {
		cmd := newWatchCommand(&GlobalFlags{DryRun: true})
		cmd.SetOut(io.Discard)
		cmd.SetErr(io.Discard)
		cmd.SetArgs(args)
		if err := cmd.Execute(); err == nil {
			t.Errorf("expected error for %v", args)
		}
	}
}

func TestTSAfter(t *testing.T) {
	cases := []struct {
		a, b string
		want bool
	}{
		{"1700000000.000200", "1700000000.000100", true},
		{"1700000000.000100", "1700000000.000100", false},
		{"1700000000.000100", "1700000000.000200", false},
		{"1700000001.000000", "1700000000.999999", true},
		{"999999999.000000", "1000000000.000000", false}, // string order would say true
		{"1700000000.1", "1700000000.099999", true},
		{"1700000000", "1699999999.999999", true},
	}
	for _, c := range cases {
		if got := tsAfter(c.a, c.b); got != c.want {
			t.Errorf("tsAfter(%s, %s) = %v, want %v", c.a, c.b, got, c.want)
		}
	}
	if got := formatSlackTS(time.Unix(1700000000, 1500)); got != "1700000000.000001" {
		t.Errorf("formatSlackTS = %s", got)
	}
}

func TestCompileWatchPatterns(t *testing.T) {
	res, err := compileWatchPatterns([]string{"approved", "LGTM"}, false)
	if err != nil {
		t.Fatal(err)
	}
	if !res[0].MatchString("Approved, ship it") || !res[1].MatchString("lgtm") {
		t.Error("patterns should be case-insensitive by default")
	}
	res, _ = compileWatchPatterns([]string{"LGTM"}, true)
	if res[0].MatchString("lgtm") {
		t.Error("--case-sensitive should keep case")
	}
}

func TestFilterWatch(t *testing.T) {
	msg := func(user, text, ts, subtype string) watchMessage {
		m := watchMessage{Subtype: subtype}
		m.User, m.Text, m.TS = user, text, ts
		return m
	}
	msgs := []watchMessage{
		msg("U0123456789", "my own note", "1.000001", ""),
		msg("U0000000002", "", "1.000002", "channel_join"),
		msg("U0000000002", "looks good, approved", "1.000003", ""),
		msg("U0000000003", "not yet", "1.000004", ""),
		msg("", "CI passed", "1.000005", "bot_message"),
	}
	pats, _ := compileWatchPatterns([]string{"approved|passed"}, false)
	ids := func(hs []watchHit) string {
		var s []string
		for _, h := range hs {
			s = append(s, h.TS)
		}
		return strings.Join(s, ",")
	}
	cases := []struct {
		name string
		spec watchSpec
		want string
	}{
		{"any non-self content", watchSpec{SelfID: "U0123456789"}, "1.000003,1.000004,1.000005"},
		{"include self", watchSpec{SelfID: "U0123456789", IncludeSelf: true}, "1.000001,1.000003,1.000004,1.000005"},
		{"pattern", watchSpec{SelfID: "U0123456789", Patterns: pats}, "1.000003,1.000005"},
		{"from", watchSpec{SelfID: "U0123456789", From: map[string]bool{"U0000000003": true}}, "1.000004"},
	}
	for _, c := range cases {
		if got := ids(filterWatch(msgs, c.spec, nil)); got != c.want {
			t.Errorf("%s: got %s, want %s", c.name, got, c.want)
		}
	}
	h := filterWatch(msgs[2:3], watchSpec{Channel: "C0123456789"}, nil)[0]
	if h.Channel != "C0123456789" || h.UserID != "U0000000002" || h.User != "U0000000002" {
		t.Errorf("hit fields: %+v", h)
	}
}

// fakeSlack serves conversations.history / conversations.replies from a
// message list that tests can append to between polls.
type fakeSlack struct {
	mu       sync.Mutex
	messages []map[string]any
	calls    []map[string]string
	fail     int // number of upcoming calls to fail with a Slack error
	failWith string
}

func (f *fakeSlack) add(m map[string]any) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.messages = append(f.messages, m)
}

func (f *fakeSlack) server(t *testing.T) *httptest.Server {
	return httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_ = r.ParseForm()
		f.mu.Lock()
		defer f.mu.Unlock()
		params := map[string]string{"method": r.URL.Path[strings.LastIndex(r.URL.Path, "/")+1:]}
		for k := range r.PostForm {
			params[k] = r.PostForm.Get(k)
		}
		f.calls = append(f.calls, params)
		if f.fail > 0 {
			f.fail--
			_ = json.NewEncoder(w).Encode(map[string]any{"ok": false, "error": f.failWith})
			return
		}
		// Page size 2 with a cursor, to exercise pagination.
		start := 0
		if c := params["cursor"]; c != "" {
			start = int(c[0] - '0')
		}
		var page []map[string]any
		next := ""
		for i := start; i < len(f.messages); i++ {
			if len(page) == 2 {
				next = string(rune('0' + i))
				break
			}
			page = append(page, f.messages[i])
		}
		_ = json.NewEncoder(w).Encode(map[string]any{
			"ok": true, "messages": page,
			"response_metadata": map[string]any{"next_cursor": next},
		})
	}))
}

func fakeClock() (func() time.Time, func(time.Duration), *time.Duration) {
	var elapsed time.Duration
	base := time.Unix(1700000000, 0)
	return func() time.Time { return base.Add(elapsed) },
		func(d time.Duration) { elapsed += d },
		&elapsed
}

func TestRunWatch_ReturnsOnMatchAcrossPagesOldestFirst(t *testing.T) {
	f := &fakeSlack{}
	// The thread parent and an older reply must be ignored (ts <= since).
	f.add(map[string]any{"user": "U0000000002", "text": "parent", "ts": "1700000000.000100"})
	f.add(map[string]any{"user": "U0000000002", "text": "old", "ts": "1700000000.000150"})
	f.add(map[string]any{"user": "U0123456789", "text": "self", "ts": "1700000000.000300"})
	f.add(map[string]any{"user": "U0000000002", "text": "second", "ts": "1700000000.000500"})
	f.add(map[string]any{"user": "U0000000003", "text": "first", "ts": "1700000000.000400"})
	srv := f.server(t)
	defer srv.Close()
	c := api.New("xoxp-test")
	c.BaseURL = srv.URL
	now, sleep, _ := fakeClock()
	hits, err := runWatch(c, watchSpec{
		Channel: "C0123456789", Thread: "1700000000.000100", Since: "1700000000.000200",
		SelfID: "U0123456789", Interval: 30 * time.Second, Log: io.Discard, Now: now, Sleep: sleep,
	}, nil)
	if err != nil {
		t.Fatalf("runWatch: %v", err)
	}
	if len(hits) != 2 || hits[0].Text != "first" || hits[1].Text != "second" {
		t.Fatalf("hits: %+v", hits)
	}
	if f.calls[0]["method"] != "conversations.replies" || f.calls[0]["ts"] != "1700000000.000100" || f.calls[0]["oldest"] != "1700000000.000200" {
		t.Errorf("first call: %v", f.calls[0])
	}
	if len(f.calls) != 3 {
		t.Errorf("expected 3 paged calls, got %d", len(f.calls))
	}
}

func TestRunWatch_WaitsThenWakes(t *testing.T) {
	f := &fakeSlack{}
	srv := f.server(t)
	defer srv.Close()
	c := api.New("xoxp-test")
	c.BaseURL = srv.URL
	now, _, elapsed := fakeClock()
	polls := 0
	sleep := func(d time.Duration) {
		*elapsed += d
		polls++
		if polls == 3 {
			f.add(map[string]any{"user": "U0000000002", "text": "Deploy done", "ts": "1700000100.000001"})
		}
	}
	pats, _ := compileWatchPatterns([]string{"done"}, false)
	hits, err := runWatch(c, watchSpec{
		Channel: "C0123456789", Since: "1700000000.000000", Patterns: pats,
		Interval: 30 * time.Second, Timeout: time.Hour, Log: io.Discard, Now: now, Sleep: sleep,
	}, nil)
	if err != nil || len(hits) != 1 || hits[0].TS != "1700000100.000001" {
		t.Fatalf("hits=%+v err=%v", hits, err)
	}
	if f.calls[0]["method"] != "conversations.history" {
		t.Errorf("channel watch should use conversations.history: %v", f.calls[0])
	}
	if *elapsed != 90*time.Second {
		t.Errorf("woke after %s, want 90s", *elapsed)
	}
}

func TestRunWatch_TimeoutPollsAtDeadline(t *testing.T) {
	f := &fakeSlack{}
	srv := f.server(t)
	defer srv.Close()
	c := api.New("xoxp-test")
	c.BaseURL = srv.URL
	now, sleep, elapsed := fakeClock()
	_, err := runWatch(c, watchSpec{
		Channel: "C0123456789", Since: "1700000000.000000",
		Interval: 30 * time.Second, Timeout: 45 * time.Second, Log: io.Discard, Now: now, Sleep: sleep,
	}, nil)
	var te *WatchTimeoutError
	if !errors.As(err, &te) || te.ExitCode() != ExitWatchTimeout {
		t.Fatalf("want WatchTimeoutError, got %v", err)
	}
	// Polls at 0s, 30s and the 45s deadline.
	if len(f.calls) != 3 || *elapsed != 45*time.Second {
		t.Errorf("calls=%d elapsed=%s", len(f.calls), *elapsed)
	}
}

func TestRunWatch_RetriesTransientAndStopsOnFatal(t *testing.T) {
	f := &fakeSlack{fail: 2, failWith: "internal_error"}
	f.add(map[string]any{"user": "U0000000002", "text": "hi", "ts": "1700000000.000500"})
	srv := f.server(t)
	defer srv.Close()
	c := api.New("xoxp-test")
	c.BaseURL = srv.URL
	now, sleep, _ := fakeClock()
	var log bytes.Buffer
	hits, err := runWatch(c, watchSpec{Channel: "C0123456789", Since: "1700000000.000000",
		Interval: 5 * time.Second, Log: &log, Now: now, Sleep: sleep}, nil)
	if err != nil || len(hits) != 1 {
		t.Fatalf("transient errors should be retried: hits=%v err=%v", hits, err)
	}
	if strings.Count(log.String(), "poll failed") != 2 {
		t.Errorf("log: %s", log.String())
	}

	f2 := &fakeSlack{fail: 1, failWith: "channel_not_found"}
	srv2 := f2.server(t)
	defer srv2.Close()
	c.BaseURL = srv2.URL
	_, err = runWatch(c, watchSpec{Channel: "C0123456789", Since: "1700000000.000000",
		Interval: 5 * time.Second, Log: io.Discard, Now: now, Sleep: sleep}, nil)
	var apiErr *api.APIError
	if !errors.As(err, &apiErr) || apiErr.ExitCode() != 4 {
		t.Fatalf("channel_not_found should stop with exit 4, got %v", err)
	}
}

func TestFindDMChannel(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasSuffix(r.URL.Path, "conversations.list") {
			t.Errorf("must only list conversations, called %s", r.URL.Path)
		}
		_ = json.NewEncoder(w).Encode(map[string]any{
			"ok":                true,
			"channels":          []map[string]any{{"id": "D0123456789", "is_im": true, "user": "U0123456789"}},
			"response_metadata": map[string]any{"next_cursor": ""},
		})
	}))
	defer srv.Close()
	c := api.New("xoxp-test")
	c.BaseURL = srv.URL
	if id, err := findDMChannel(c, "U0123456789"); err != nil || id != "D0123456789" {
		t.Fatalf("got %q, %v", id, err)
	}
	_, err := findDMChannel(c, "U0000000009")
	var apiErr *api.APIError
	if !errors.As(err, &apiErr) || apiErr.ExitCode() != 4 {
		t.Fatalf("missing DM should be not-found, got %v", err)
	}
}
