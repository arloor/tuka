package subagentrun

import "testing"

func TestJournalWriteFailure(t *testing.T) {
	run, err := New(t.TempDir(), "alice", "disk-error")
	if err != nil {
		t.Fatal(err)
	}
	if err := run.file.Close(); err != nil {
		t.Fatal(err)
	}
	run.Record("tool_start", map[string]any{"step": 1})
	if err := run.Close(); err == nil {
		t.Fatal("journal write failure must not be silently reported as complete")
	}
}

func TestPrefixedMacInputRedaction(t *testing.T) {
	args := []string{" mac-ctl ", "fill", "@e1", "example input"}
	if got := CLIArgs(args); len(got) != 3 || got[2] != "<redacted>" || !PrivateCLIOutput(args) {
		t.Fatal("unredacted prefixed fill")
	}
}
