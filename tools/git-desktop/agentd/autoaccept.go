package main

// Auto-accept: node bật "Auto" thì agentd tự trả lời "Yes" cho hộp hỏi quyền của Claude Code /
// Codex ("Do you want to proceed?", "Would you like to run the following command?"…). Chạy ở
// agentd nên đóng cửa sổ, đổi tab vẫn tự chấp nhận.
//
// Cách nhận ra: bỏ mã ANSI khỏi đuôi output, tìm câu hỏi rồi "1. Yes" ở gần cuối màn hình. Lựa
// chọn 1 luôn được tô sẵn khi hộp hỏi vừa hiện, nên gửi Enter là chọn Yes — dùng chung cho cả
// hai CLI, khỏi phụ thuộc phím số.

import (
	"regexp"
	"time"
)

const (
	autoTailMax  = 4096                    // ký tự (đã bỏ ANSI) giữ lại để dò
	autoNearEnd  = 700                     // "1. Yes" phải nằm trong đoạn cuối này — hộp hỏi cũ đã trôi qua thì thôi
	autoDelay    = 250 * time.Millisecond  // đợi TUI gắn xong bộ bắt phím
	autoCooldown = 1500 * time.Millisecond // một hộp hỏi vẽ lại nhiều lần chỉ trả lời một lần
)

var (
	ansiRe  = regexp.MustCompile(`\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[P^_][^\x1b]*\x1b\\|\x1b[@-Z\\-_]`)
	spaceRe = regexp.MustCompile(`[\s\x00-\x1f\x7f]+`)
	askRe   = regexp.MustCompile(`(?:Do you want to|Would you like to)[^?]{1,400}\?`)
	yesRe   = regexp.MustCompile(`(?:[❯›>▶]\s?)?1\.\s?Yes\b`)
)

// Văn bản thuần của một đoạn output: mã ANSI (kể cả di chuyển con trỏ) thành dấu cách, gộp khoảng trắng.
func flatText(b []byte) string {
	s := ansiRe.ReplaceAllString(string(b), " ")
	return spaceRe.ReplaceAllString(s, " ")
}

// Đuôi văn bản đang có một hộp hỏi quyền chờ trả lời không.
func pendingPrompt(tail string) bool {
	locs := askRe.FindAllStringIndex(tail, -1)
	if len(locs) == 0 {
		return false
	}
	ask := locs[len(locs)-1]
	y := yesRe.FindStringIndex(tail[ask[1]:])
	if y == nil {
		return false
	}
	end := ask[1] + y[1]
	return len(tail)-end <= autoNearEnd && y[0] <= 2000
}

func (s *session) setAutoAccept(on bool) {
	s.autoMu.Lock()
	s.autoOn = on
	s.autoTail = ""
	if on {
		// Bật lúc hộp hỏi đang hiện: dò ngay trên đuôi bộ đệm.
		s.mu.Lock()
		raw := keepTail(s.buf, 16*1024)
		s.mu.Unlock()
		s.autoTail = trimTail(flatText(raw))
	}
	s.autoMu.Unlock()
	if on {
		s.autoCheck(nil)
	}
}

func trimTail(t string) string {
	if len(t) <= autoTailMax {
		return t
	}
	t = t[len(t)-autoTailMax:]
	// Đừng cắt giữa ký tự UTF-8.
	for i := 0; i < len(t) && i < 4; i++ {
		if t[i]&0xC0 != 0x80 {
			return t[i:]
		}
	}
	return t
}

// Gọi với mỗi đoạn output mới từ PTY (nil = chỉ dò lại đuôi đang có).
func (s *session) autoCheck(chunk []byte) {
	s.autoMu.Lock()
	defer s.autoMu.Unlock()
	if !s.autoOn {
		return
	}
	if chunk != nil {
		s.autoTail = trimTail(s.autoTail + flatText(chunk))
	}
	if time.Since(s.autoLast) < autoCooldown || !pendingPrompt(s.autoTail) {
		return
	}
	s.autoLast = time.Now()
	s.autoTail = ""
	time.AfterFunc(autoDelay, func() {
		s.autoMu.Lock()
		on := s.autoOn
		s.autoMu.Unlock()
		if !on {
			return
		}
		select {
		case s.writes <- []byte("\r"):
			s.autoCount.Add(1)
			logf("%s: auto-accepted a permission prompt", s.nodeID)
			emit("auto-accept", map[string]any{"nodeId": s.nodeID, "count": s.autoCount.Load()})
		case <-s.done:
		default:
		}
	})
}

// Cờ auto-accept trước khi phiên mở (node đang lưu cờ) hoặc trong lúc chạy.
func setAutoAccept(nodeID string, on bool) bool {
	s := getSession(nodeID)
	if s == nil {
		return false
	}
	s.setAutoAccept(on)
	return true
}

func (s *session) autoAcceptOn() bool {
	s.autoMu.Lock()
	defer s.autoMu.Unlock()
	return s.autoOn
}
