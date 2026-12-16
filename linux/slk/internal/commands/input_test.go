package commands

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestReadContent_Inline(t *testing.T) {
	got, err := readContent("hello", "", "--text", "--text-file")
	if err != nil || got != "hello" {
		t.Fatalf("inline: got=%q err=%v", got, err)
	}
}

func TestReadContent_File(t *testing.T) {
	dir := t.TempDir()
	p := filepath.Join(dir, "x.md")
	if err := os.WriteFile(p, []byte("multi\nline"), 0o600); err != nil {
		t.Fatal(err)
	}
	got, err := readContent("", p, "--markdown", "--markdown-file")
	if err != nil || got != "multi\nline" {
		t.Fatalf("file: got=%q err=%v", got, err)
	}
}

func TestReadContent_NeitherIsError(t *testing.T) {
	if _, err := readContent("", "", "--text", "--text-file"); err == nil {
		t.Fatal("expected error when neither provided")
	}
}

func TestReadContent_BothIsError(t *testing.T) {
	if _, err := readContent("x", "y", "--text", "--text-file"); err == nil {
		t.Fatal("expected error when both provided")
	}
}

func TestReadContent_FileMissing(t *testing.T) {
	if _, err := readContent("", "/nonexistent/path/xxx", "--text", "--text-file"); err == nil {
		t.Fatal("expected error for missing file")
	}
}

func TestReadContent_FileStripWithStrings(t *testing.T) {
	// just a sanity check the helper preserves bytes verbatim
	dir := t.TempDir()
	p := filepath.Join(dir, "y.md")
	body := "line1\nline2\n\nline4"
	if err := os.WriteFile(p, []byte(body), 0o600); err != nil {
		t.Fatal(err)
	}
	got, err := readContent("", p, "--markdown", "--markdown-file")
	if err != nil {
		t.Fatal(err)
	}
	if got != body {
		t.Fatalf("body roundtrip: got %q want %q", got, body)
	}
	if !strings.Contains(got, "\n\n") {
		t.Fatal("blank line lost")
	}
}

func TestWithAgentFooter(t *testing.T) {
	if got := withAgentFooter("hello"); got != "hello\n\n_Sent by Agent_" {
		t.Fatalf("got %q", got)
	}
	if got := withAgentFooter("hello\n\n_Sent by Agent_\n"); got != "hello\n\n_Sent by Agent_\n" {
		t.Fatalf("footer duplicated or whitespace changed: %q", got)
	}
}

// TestAgentFooter_AllWriteCommands runs every command that sends or edits
// message text in dry-run mode and checks the footer is added by default and
// left off with --no-agent-footer.
func TestAgentFooter_AllWriteCommands(t *testing.T) {
	cases := [][]string{
		{"msg", "send", "--channel", "C0123456789", "--text", "hello"},
		{"msg", "update", "--channel", "C0123456789", "--ts", "1700000000.000100", "--text", "hello"},
		{"msg", "schedule", "--channel", "C0123456789", "--at", "1900000000", "--text", "hello"},
		{"msg", "ephemeral", "--channel", "C0123456789", "--user", "U0123456789", "--text", "hello"},
		{"msg", "draft", "--channel", "C0123456789", "--text", "hello"},
		{"thread", "reply", "--channel", "C0123456789", "--thread", "1700000000.000100", "--text", "hello"},
		{"api", "chat.postMessage", "--params", `{"channel":"C0123456789","text":"hello"}`},
	}
	for _, args := range cases {
		for _, optOut := range []bool{false, true} {
			full := append([]string{"--dry-run"}, args...)
			if optOut {
				full = append(full, "--no-agent-footer")
			}
			var buf bytes.Buffer
			root := NewRootCommand("test")
			root.SetOut(&buf)
			root.SetErr(&buf)
			root.SetArgs(full)
			if err := root.Execute(); err != nil {
				t.Fatalf("%v: %v (%s)", full, err, buf.String())
			}
			has := strings.Contains(buf.String(), "Sent by Agent")
			if has == optOut {
				t.Errorf("%v: footer present=%v, want %v; output %q", full, has, !optOut, buf.String())
			}
			if !strings.Contains(buf.String(), "hello") {
				t.Errorf("%v: text missing from dry-run output %q", full, buf.String())
			}
		}
	}
}
