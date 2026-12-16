package commands

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/howar31/slk/internal/api"
	"github.com/howar31/slk/internal/output"
	"github.com/howar31/slk/internal/resolve"
	"github.com/spf13/cobra"
)

// ExitWatchTimeout is the exit code when watch reaches --timeout without a
// matching message, so a caller can tell "nothing yet" from a failure.
const ExitWatchTimeout = 6

// WatchTimeoutError reports that watch gave up without a match.
type WatchTimeoutError struct {
	Since   string
	Timeout time.Duration
}

func (e *WatchTimeoutError) Error() string {
	return fmt.Sprintf("watch: no matching message within %s (since %s); rerun with the same --since to keep waiting", e.Timeout, e.Since)
}

// ExitCode lets main map the error to ExitWatchTimeout.
func (e *WatchTimeoutError) ExitCode() int { return ExitWatchTimeout }

// watchHit is one message that satisfied the watch.
type watchHit struct {
	Channel  string `json:"channel"`
	TS       string `json:"ts"`
	ThreadTS string `json:"thread_ts,omitempty"`
	UserID   string `json:"user_id,omitempty"`
	User     string `json:"user"`
	Text     string `json:"text"`
}

func (h watchHit) Concise() string {
	who := h.User
	if h.UserID != "" && h.UserID != h.User {
		who = fmt.Sprintf("%s (%s)", h.User, h.UserID)
	}
	return fmt.Sprintf("%s %s: %s", h.TS, who, h.Text)
}

// watchMessage is the subset of a history/replies message watch inspects.
type watchMessage struct {
	slackMessage
	Subtype string `json:"subtype"`
}

// watchContentSubtypes are message subtypes that carry something a person or
// bot said. Others (joins, topic changes, …) never satisfy a watch.
var watchContentSubtypes = map[string]bool{
	"":                 true,
	"bot_message":      true,
	"thread_broadcast": true,
	"file_share":       true,
	"me_message":       true,
}

// watchSpec is everything one watch run needs, separated from flag parsing
// so the polling loop can be tested with a fake clock.
type watchSpec struct {
	Channel     string
	Thread      string
	Since       string
	Patterns    []*regexp.Regexp
	From        map[string]bool
	SelfID      string // excluded unless IncludeSelf
	IncludeSelf bool
	Interval    time.Duration
	Timeout     time.Duration // 0 = no limit
	Log         io.Writer     // progress lines (stderr)
	Now         func() time.Time
	Sleep       func(time.Duration)
}

func newWatchCommand(g *GlobalFlags) *cobra.Command {
	var channel, thread, since string
	var matches, from []string
	var includeSelf, caseSensitive bool
	var interval, timeout time.Duration
	cmd := &cobra.Command{
		Use:   "watch",
		Short: "Block until a new message (optionally matching a pattern) arrives in a channel, DM or thread",
		Annotations: map[string]string{
			"slackMethod": "conversations.history",
			"userScopes":  "channels:history,groups:history,im:history,mpim:history",
			"botScopes":   "channels:history,groups:history,im:history,mpim:history",
			"botCapable":  "true",
		},
		Long: `Poll a channel, DM or thread and exit as soon as a new message arrives that
passes the filters. Built for agents: run it as a background command and get
woken up when it exits.

Watches top-level messages of --channel, or the replies of --thread. A user ID
(U…) as --channel watches your existing DM with that person. Only messages
newer than --since count (default: when the command starts). Pass the ts of
the message you are waiting on a reply to, so replies that arrive before the
watch starts are not missed.

Your own messages are ignored unless --include-self, so the message you just
sent does not end the watch. Joins, topic changes and similar events never
count. --match (repeatable, RE2, case-insensitive unless --case-sensitive)
requires the text to match at least one pattern; --from (repeatable) limits it
to those user IDs.

On a match it prints every matching message from that poll, oldest first, and
exits 0. To keep watching, rerun with --since set to the last printed ts.
On --timeout it prints nothing and exits 6; rerun with the same --since.
Auth errors exit 3 and an unknown channel or thread exits 4.`,
		RunE: func(cmd *cobra.Command, args []string) error {
			if interval < 5*time.Second {
				return fmt.Errorf("--interval must be at least 5s")
			}
			if timeout < 0 {
				return fmt.Errorf("--timeout must not be negative")
			}
			patterns, err := compileWatchPatterns(matches, caseSensitive)
			if err != nil {
				return err
			}
			if since == "" || since == "now" {
				since = formatSlackTS(time.Now())
			} else if _, _, ok := parseSlackTS(since); !ok {
				return fmt.Errorf("--since must be a Slack ts like 1700000000.000100 or \"now\", got %q", since)
			}
			if thread != "" {
				if _, _, ok := parseSlackTS(thread); !ok {
					return fmt.Errorf("--thread must be a Slack ts, got %q", thread)
				}
			}
			if g.DryRun {
				fmt.Fprintf(cmd.OutOrStdout(), "[dry-run] watch channel=%s thread=%s since=%s match=%v from=%v include_self=%v interval=%s timeout=%s\n",
					channel, thread, since, matches, from, includeSelf, interval, timeout)
				return nil
			}
			client, err := buildClient(cmd, g)
			if err != nil {
				return err
			}
			if isUserID(channel) {
				dm, err := findDMChannel(client, channel)
				if err != nil {
					return err
				}
				channel = dm
			}
			spec := watchSpec{
				Channel:     channel,
				Thread:      thread,
				Since:       since,
				Patterns:    patterns,
				IncludeSelf: includeSelf,
				Interval:    interval,
				Timeout:     timeout,
				Log:         cmd.ErrOrStderr(),
				Now:         time.Now,
				Sleep:       time.Sleep,
			}
			if len(from) > 0 {
				spec.From = map[string]bool{}
				for _, f := range from {
					spec.From[f] = true
				}
			}
			if !includeSelf {
				if spec.SelfID, err = selfUserID(client); err != nil {
					return err
				}
			}
			hits, err := runWatch(client, spec, newResolver(g, client))
			if err != nil {
				return err
			}
			return output.Emit(cmd.OutOrStdout(), g.Format, hits)
		},
	}
	cmd.Flags().StringVar(&channel, "channel", "", "channel or DM ID, or a user ID (U…) for your existing DM with them")
	cmd.Flags().StringVar(&thread, "thread", "", "watch replies to this parent message ts instead of the channel")
	cmd.Flags().StringVar(&since, "since", "now", "only messages newer than this ts (default: when the watch starts)")
	cmd.Flags().StringArrayVar(&matches, "match", nil, "regex the text must match (repeatable; any one matches)")
	cmd.Flags().BoolVar(&caseSensitive, "case-sensitive", false, "make --match case-sensitive")
	cmd.Flags().StringArrayVar(&from, "from", nil, "only messages from this user ID (repeatable)")
	cmd.Flags().BoolVar(&includeSelf, "include-self", false, "also count messages posted by this token's own user")
	cmd.Flags().DurationVar(&interval, "interval", 30*time.Second, "poll interval (minimum 5s)")
	cmd.Flags().DurationVar(&timeout, "timeout", 0, "give up after this long and exit 6 (0 = wait indefinitely)")
	cmd.MarkFlagRequired("channel")
	return cmd
}

func compileWatchPatterns(raw []string, caseSensitive bool) ([]*regexp.Regexp, error) {
	var out []*regexp.Regexp
	for _, p := range raw {
		expr := p
		if !caseSensitive {
			expr = "(?i)" + p
		}
		re, err := regexp.Compile(expr)
		if err != nil {
			return nil, fmt.Errorf("--match %q: %w", p, err)
		}
		out = append(out, re)
	}
	return out, nil
}

// runWatch polls until a message passes the filters, the timeout expires or
// a non-transient error occurs.
func runWatch(client *api.Client, s watchSpec, r *resolve.Resolver) ([]watchHit, error) {
	target := s.Channel
	if s.Thread != "" {
		target += " thread " + s.Thread
	}
	limit := "none"
	if s.Timeout > 0 {
		limit = s.Timeout.String()
	}
	fmt.Fprintf(s.Log, "slk watch: watching %s for messages after %s (every %s, timeout %s)\n", target, s.Since, s.Interval, limit)
	start := s.Now()
	failures := 0
	for {
		msgs, err := fetchSince(client, s.Channel, s.Thread, s.Since)
		if err != nil {
			if !isTransient(err) {
				return nil, err
			}
			failures++
			if failures >= 10 {
				return nil, fmt.Errorf("watch: giving up after %d consecutive failed polls: %w", failures, err)
			}
			fmt.Fprintf(s.Log, "slk watch: poll failed (%v); retrying\n", err)
		} else {
			failures = 0
			if hits := filterWatch(msgs, s, r); len(hits) > 0 {
				return hits, nil
			}
		}
		wait := s.Interval
		if s.Timeout > 0 {
			remaining := s.Timeout - s.Now().Sub(start)
			if remaining <= 0 {
				return nil, &WatchTimeoutError{Since: s.Since, Timeout: s.Timeout}
			}
			// Sleep only to the deadline, then make one last poll there.
			if remaining < wait {
				wait = remaining
			}
		}
		s.Sleep(wait)
	}
}

// isTransient reports whether a poll error is worth retrying: network
// failures and rate limits are; auth, missing channel and other Slack
// errors are not.
func isTransient(err error) bool {
	var apiErr *api.APIError
	if errors.As(err, &apiErr) {
		return apiErr.ExitCode() == 5 || apiErr.SlackError == "internal_error" || apiErr.SlackError == "fatal_error"
	}
	return true
}

// fetchSince returns every message newer than since, oldest first: top-level
// channel messages, or replies when thread is set.
func fetchSince(client *api.Client, channel, thread, since string) ([]watchMessage, error) {
	method := "conversations.history"
	params := map[string]string{"channel": channel, "oldest": since, "limit": "200"}
	if thread != "" {
		method = "conversations.replies"
		params["ts"] = thread
	}
	var all []watchMessage
	const maxPages = 10
	for page := 0; page < maxPages; page++ {
		raw, err := client.Call(method, params, nil)
		if err != nil {
			return nil, err
		}
		var resp struct {
			Messages         []watchMessage `json:"messages"`
			ResponseMetadata struct {
				NextCursor string `json:"next_cursor"`
			} `json:"response_metadata"`
		}
		if err := json.Unmarshal(raw, &resp); err != nil {
			return nil, err
		}
		for _, m := range resp.Messages {
			// oldest is exclusive, but conversations.replies always returns
			// the parent; filter on ts so neither can leak through.
			if tsAfter(m.TS, since) {
				all = append(all, m)
			}
		}
		if resp.ResponseMetadata.NextCursor == "" {
			break
		}
		params["cursor"] = resp.ResponseMetadata.NextCursor
	}
	sort.SliceStable(all, func(i, j int) bool { return tsAfter(all[j].TS, all[i].TS) })
	return all, nil
}

func filterWatch(msgs []watchMessage, s watchSpec, r *resolve.Resolver) []watchHit {
	var hits []watchHit
	for _, m := range msgs {
		if !watchContentSubtypes[m.Subtype] {
			continue
		}
		if !s.IncludeSelf && s.SelfID != "" && m.User == s.SelfID {
			continue
		}
		if len(s.From) > 0 && !s.From[m.User] {
			continue
		}
		if len(s.Patterns) > 0 {
			ok := false
			for _, re := range s.Patterns {
				if re.MatchString(m.Text) {
					ok = true
					break
				}
			}
			if !ok {
				continue
			}
		}
		hits = append(hits, watchHit{
			Channel:  s.Channel,
			TS:       m.TS,
			ThreadTS: m.ThreadTS,
			UserID:   m.User,
			User:     messageDisplay(r, m.slackMessage),
			Text:     m.Text,
		})
	}
	return hits
}

// selfUserID returns the token owner's user ID.
func selfUserID(client *api.Client) (string, error) {
	raw, err := client.Call("auth.test", nil, nil)
	if err != nil {
		return "", err
	}
	var resp struct {
		UserID string `json:"user_id"`
	}
	if err := json.Unmarshal(raw, &resp); err != nil {
		return "", err
	}
	return resp.UserID, nil
}

func isUserID(id string) bool {
	return len(id) > 1 && (id[0] == 'U' || id[0] == 'W')
}

// findDMChannel returns the ID of the existing DM with user. It only lists
// conversations and never opens a new DM.
func findDMChannel(client *api.Client, user string) (string, error) {
	hits, err := fetchChannelsWith(client, channelListOpts{Types: "im"})
	if err != nil {
		return "", err
	}
	for _, h := range hits {
		if h.User == user {
			return h.ID, nil
		}
	}
	return "", &api.APIError{Method: "watch", SlackError: "channel_not_found"}
}

// parseSlackTS splits a Slack ts ("1700000000.000100") into seconds and
// microseconds. Slack always uses six fractional digits; shorter fractions
// are right-padded so comparisons stay numeric.
func parseSlackTS(ts string) (int64, int64, bool) {
	secPart, fracPart, _ := strings.Cut(ts, ".")
	sec, err := strconv.ParseInt(secPart, 10, 64)
	if err != nil || sec < 0 {
		return 0, 0, false
	}
	if len(fracPart) > 6 {
		return 0, 0, false
	}
	var micro int64
	if fracPart != "" {
		if micro, err = strconv.ParseInt(fracPart+strings.Repeat("0", 6-len(fracPart)), 10, 64); err != nil {
			return 0, 0, false
		}
	}
	return sec, micro, true
}

// tsAfter reports whether Slack ts a is strictly later than b.
func tsAfter(a, b string) bool {
	as, au, okA := parseSlackTS(a)
	bs, bu, okB := parseSlackTS(b)
	if !okA || !okB {
		return a > b
	}
	return as > bs || (as == bs && au > bu)
}

func formatSlackTS(t time.Time) string {
	return fmt.Sprintf("%d.%06d", t.Unix(), t.Nanosecond()/1000)
}
