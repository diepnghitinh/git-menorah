# 01. Hiện trạng

Khảo sát bằng cách đọc code tại HEAD `5b23f0a`, không chạy app. Số dòng có thể lệch sau các commit tiếp theo.

Ký hiệu: `git.html` = `tools/git.html`, `server` = `tools/git-server.mjs`, `app/` = `tools/git-desktop/app/`, `ws/` = `tools/git-desktop/workspace/`, `agentd/` = `tools/git-desktop/agentd/`.

## 1. Cấu trúc hiện tại

```
Electron shell (app/)                         Trang Git (git.html, iframe #git-frame)
  rail: Project · Canvas · AI Hub · Plugins     Graph | Files | IDE
  canvas.js   node = terminal/agent/note        IDE: Explorer · Changes · Agents
  dock.js     chat dock (chỉ ở IDE mode)             tab Review, timeline, session pane
  chat.js     đọc transcript mỗi 1 s                 Monaco (chỉ editor, không diff)
        │  postMessage menorah:*  ◄────────────►        │ fetch /api/git/*
        ▼ IPC                                           ▼
  main (ws/backend.cjs) ──stdio──► menorah-agentd     git-server.mjs (127.0.0.1)
                                   PTY, transcript,    mọi lệnh ghi qua POST /api/git/run
                                   limits, context
```

## 2. Tạo agent

- Mọi lối vào đều gọi `newNode(kind, cwd, at)` (`app/app.js:346`): toolbar canvas, `⌘T` / `⇧⌘T` / `⌥⌘T`, chuột phải canvas, nút `+` trên dòng worktree ở trang Git (`git.html:2018`, message `menorah:new-agent`).
- `newNode` luôn chuyển sang view Canvas rồi thêm node. PTY khởi động khi view của node được gắn (`app/canvas.js:774`).
- `cwd` mặc định là thư mục của canvas tab, nếu không có thì của project (`app/canvas.js:79`). Chỉ `menorah:new-agent` truyền `cwd` tường minh. Không có UI đổi `cwd` của node.
- Lệnh chạy (`agentd/session.go:156`): `claude --permission-mode auto [--settings <file>] --session-id <uuid>` (hoặc `--resume <uuid>`), `codex` hoặc `codex resume <id>`. **Không có prompt ban đầu, không chọn model.**
- CLI được bọc trong shell (`$SHELL -l -i -c '<cmd>; exec "$SHELL" -l'`), nên khi CLI thoát, PTY vẫn sống dưới dạng shell.
- Chat dock nút `+` chỉ mở agent đã có, không tạo mới (`app/dock.js:232`).

## 3. Worktree

- Tạo qua `gkBranchDialog` (`git.html:4272`) → `op:'create'` (`server:1029`): nhánh `<feat|hotfix>/<YYYY-MM-DD-HH-mm>_<slug>`, thư mục `.worktrees/<slug>`, lệnh `git worktree add .worktrees/<slug> -b <nhánh> --no-track <base>`. `.worktrees` được thêm vào `.git/info/exclude`.
- Sau khi tạo: trang chọn worktree mới, **không mở agent**. Không sao chép `.env`, không cài dependency; chỉ có tuỳ chọn `linkNodeModules` (tắt mặc định).
- Liên kết agent ↔ worktree **không được lưu**. Trang Git gán agent vào worktree có tiền tố đường dẫn dài nhất khớp với `cwd` (`git.html:1851`).
- Xoá (`remove-wt`, `server:1228`): chặn khi còn file chưa commit hoặc còn tiến trình (không phải shell) có `cwd` bên trong (dò bằng `lsof`). Nhánh dùng chung (`develop`, `main`, `master`, `staging`, `prod`, `production`) không bao giờ bị xoá.
- "Commit & merge into develop" (`ship`, `server:1313`): đích cố định là `develop`, luôn `--no-ff`, không push, yêu cầu `develop` đang được checkout sạch ở một worktree. Xong thì worktree và nhánh vẫn còn.
- Không có hỗ trợ tạo pull request.

## 4. Trạng thái agent

- `status()` (`agentd/session.go:124`): `stopped` khi không có session, `running` khi PTY có output trong 1,5 s gần nhất, còn lại là `idle`.
- Hệ quả: **"xong lượt", "đang hỏi quyền" và "đang chờ lệnh" trông giống hệt nhau.** README mô tả trạng thái "finished" nhưng code không có.
- Trạng thái được hỏi vòng: node canvas 1,5 s, huy hiệu rail 2 s, trang Git và dock 3 s.
- Tín hiệu "xong" duy nhất là notch peek trên macOS, chỉ khi app không ở tiền cảnh và lượt chạy dài hơn 6 s (`app/notch.js:35`). Bấm vào thì tới node canvas, không tới thay đổi.
- `⌘3` (Agents) giờ mở trang Git với tab Agents, chỉ liệt kê agent **của repo đang mở**, không phải mọi project như README viết.

## 5. Review

Các bề mặt đang hiển thị cùng một công việc:

| # | Bề mặt | Nguồn | Hành động |
|---|---|---|---|
| 1 | Cột Changes (IDE) / khung WIP (Graph) | git | Stage, Unstage, Discard, Commit |
| 2 | Tab Review, "All changes" | git, tối đa 60 file | Stage, Discard, Commit |
| 3 | Tab Review, "Latest" | lọc file theo lượt gần nhất trong transcript | như trên |
| 4 | Timeline, một lượt của agent | transcript | chỉ đọc |
| 5 | Session pane (bấm vào agent) | transcript, gộp mọi lượt | chỉ đọc |
| 6 | Lịch sử một file ("3 turns") | transcript + commit | chỉ đọc |
| 7 | Tab WIP diff / diff commit | git | tuỳ tab |
| 8 | Bước tool trong chat | transcript | mở diff |

Giới hạn của từng nguồn:

- **Transcript** (`app/timeline.js`): chỉ thấy lệnh Edit / MultiEdit / Write / NotebookEdit. Thay đổi qua Bash (sed, formatter, generator, `rm`) không hiện. Codex chỉ có tên file. Diff là chuỗi các lần sửa, không phải diff ròng. Giới hạn 150 lượt mỗi agent, 4.000 dòng mỗi file mỗi lượt.
- **Git** (`gitDiff`, `server:497`): chỉ có chưa stage, đã stage, hoặc một commit so với cha. **Không có diff nhánh so với base.** Khi agent commit, phần việc đó biến mất khỏi "All changes".
- Liên kết lượt → commit là phỏng đoán (commit đầu tiên chạm file sau khi lượt kết thúc, `git.html:3606`).

Chất lượng đọc diff (`gkDiffHtml`, `git.html:2566`): unified, có số dòng. Thiếu tô màu cú pháp, side-by-side, diff mức từ, thao tác theo hunk, comment theo dòng, đánh dấu đã xem, phím tắt chuyển file hoặc hunk.

Không tồn tại: trạng thái needs-review / reviewed / approved, theo dõi file đã xem, comment, vòng yêu cầu sửa. Kênh duy nhất gửi phản hồi cho agent là gõ vào chat (dán văn bản vào terminal, `app/chat.js:179`).

## 6. Vấn đề cần giải quyết

| # | Vấn đề | Giải ở |
|---|---|---|
| P1 | Tạo agent và tạo worktree tách rời; phải làm 5 đến 6 bước tay | [03](03-tao-agent-va-worktree.md) |
| P2 | Agent chỉ tồn tại như node canvas; đóng node là mất session | [02](02-mo-hinh-va-trang-thai.md) |
| P3 | Không biết agent xong hay đang hỏi; không có hàng đợi việc cần mình | [02](02-mo-hinh-va-trang-thai.md) |
| P4 | Tám bề mặt, hai nguồn dữ liệu không khớp | [04](04-review.md) |
| P5 | Không có diff "toàn bộ việc agent làm" (nhánh so với base) | [04](04-review.md), [05](05-kien-truc.md) |
| P6 | Đọc diff yếu, không theo dõi tiến độ review | [04](04-review.md) |
| P7 | Không có vòng gửi lại có ngữ cảnh file và dòng | [04](04-review.md) |
| P8 | Nhận kết quả và dọn dẹp nằm rải ở ba chỗ, đích merge cố định `develop` | [04](04-review.md) |
| P9 | Worktree mới thiếu `.env` và dependency nên agent không chạy được test | [03](03-tao-agent-va-worktree.md) |
| P10 | Hai agent chung một checkout thì không tách được thay đổi của ai | [02](02-mo-hinh-va-trang-thai.md) |

## 7. Thứ đáng giữ

- Đường ống ghi an toàn `gitAct → gitConfirm → gitExec` cùng các kiểm tra phía server cho ship, remove, discard.
- `/api/git/diff`, `/api/git/abs-info`, `/api/git/abs-file`, `/api/git/save` (phát hiện xung đột bằng hash).
- `gkDiffHtml` và thẻ `.rv-file` làm nền để mở rộng; tích hợp Monaco cho việc sửa file.
- `Timeline.collect` và `tlWhy` (`git.html:3302`): lời giải thích của agent cho từng file, dùng làm chú thích.
- `ChatView` / `AgentDock`; hàm `send` là kênh chuyển phản hồi review.
- `resumeSend` (`app/canvas.js:558`): khởi động PTY không cần view, chờ yên rồi dán prompt. Đây là cơ chế gửi prompt ban đầu.
- `gkGenerate` (sinh commit message), `gkShipDialog`, `gkBranchDialog`.
- Mẫu cài hook của AI Hub (`ws/ai-hub.cjs:877`) và file `--settings` theo từng session.

## 8. Ràng buộc phải tôn trọng

1. Mọi lệnh git ghi đi qua `POST /api/git/run`; mỗi repo một khoá và khoá **từ chối** chứ không xếp hàng (`gitBusy`).
2. `expect` chứa tên nhánh có dấu phút, nên kế hoạch tạo nhánh hết hạn khi sang phút mới.
3. Thư mục worktree chỉ là slug, trùng slug là va chạm dù tên nhánh khác.
4. Một node = một PTY = một session id; transcript Claude gắn với `cwd`, nên **không được di chuyển thư mục worktree** sau khi tạo.
5. `cwd` không tồn tại thì agentd lặng lẽ rơi về `$HOME` (`agentd/session.go:268`).
6. Canvas lưu cả tài liệu, chỉ cửa sổ sở hữu project được ghi; main không thể tự thêm node sau lưng renderer.
7. Dữ liệu agent chỉ tới trang Git khi view Git đang hiển thị (`app/app.js:849`).
8. Bảo mật: kiểm tra người gửi IPC, header `X-Dev-Runner` cho POST, allowlist đường dẫn ở `main.cjs:38` (chỉ `/api/git/*`), token cho `menorah-context`, truy cập từ điện thoại không được khởi động tiến trình.
9. Windows: ConPTY chưa được kiểm thử thật, không có notch, so khớp đường dẫn đang giả định dấu `/`.
10. Thoát app là dừng mọi agent.
