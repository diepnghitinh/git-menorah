package main

import "testing"

func TestPendingPrompt(t *testing.T) {
	claude := "\x1b[2K\x1b[1G╭───╮\r\n│ Bash command\x1b[0m\r\n│   npm test\r\n│ Do you want to proceed?\r\n│ \x1b[36m❯\x1b[39m \x1b[36m1. Yes\x1b[39m\r\n│   2. Yes, and don't ask again for npm test commands\r\n│   3. No, and tell Claude what to do differently (esc)\r\n╰───╯"
	codex := "Would you like to run the following command?\r\n  $ ls -la\r\n› 1. Yes, proceed (y)\r\n  2. Yes, and don't ask again for this command (p)\r\n  3. No, and tell Codex what to do differently (esc)"
	cases := []struct {
		name string
		out  string
		want bool
	}{
		{"claude bash", claude, true},
		{"claude edit", "Do you want to make this edit to \x1b[1mmain.go\x1b[22m?\r\n ❯ 1. Yes\r\n   2. Yes, allow all edits during this session (shift+tab)\r\n   3. No", true},
		{"codex", codex, true},
		{"plain chat", "Here is the plan. 1. Yes we can do it. Do you want me to continue", false},
		{"question without yes", "Do you want to proceed?\r\n ❯ 1. Option A\r\n 2. Option B", false},
		{"old prompt scrolled away", claude + "\r\n" + repeat("⏺ Running tests… all good\r\n", 60), false},
	}
	for _, c := range cases {
		if got := pendingPrompt(flatText([]byte(c.out))); got != c.want {
			t.Errorf("%s: got %v want %v (text %q)", c.name, got, c.want, flatText([]byte(c.out)))
		}
	}
}

func repeat(s string, n int) string {
	out := ""
	for i := 0; i < n; i++ {
		out += s
	}
	return out
}
