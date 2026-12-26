# 06. Lộ trình

Mỗi giai đoạn tự dùng được và phát hành được. IDE mode hiện tại chạy song song cho tới khi Review mới đạt đủ tính năng (cuối giai đoạn 2), rồi mới gỡ.

## Giai đoạn 0: spike (trước khi viết tính năng)

Mỗi spike trả lời một câu hỏi mà thiết kế đang giả định.

| # | Câu hỏi | Cách thử | Nếu kết quả xấu |
|---|---|---|---|
| S1 | Claude Code có nạp `hooks` từ file truyền qua `--settings` không? | Mở một session với file settings có hook `Stop` ghi ra file; chạy `/hooks` | Ghi hook vào `.claude/settings.local.json` của worktree, hoặc cài mức người dùng theo mẫu AI Hub |
| S2 | `codex -c 'notify=[…]'` có ghi đè theo lần chạy và trả payload `agent-turn-complete` không? | Cài Codex, chạy một lượt với chương trình notify ghi argv ra file | Dùng phương án transcript + PTY im cho Codex |
| S3 | Chụp checkpoint tốn bao lâu trên repo lớn (trên 50.000 file, có `node_modules`)? | Đo `git add -A` với index tạm đã mồi, trước và sau một lượt sửa nhỏ | Chỉ chụp ở `Stop` và Send back; đệm mốc `work` |
| S4 | `claude --resume <id>` có chạy đúng khi `cwd` là worktree trong `.worktrees/`, sau khi thoát app? | Tạo, thoát, mở lại, resume | Rà lại cách tìm transcript theo `cwd` trong `agentd/transcript.go` |
| S5 | Dán prompt ngay sau khi CLI khởi động có ổn định không (prompt dài, nhiều dòng, có ảnh)? | Thử `resumeSend` với prompt 5.000 ký tự trên cả hai CLI | Chờ tín hiệu sẵn sàng rõ ràng hơn (hook `SessionStart`) trước khi dán |
| S6 | `git merge-tree --write-tree --merge-base` có trên phiên bản git tối thiểu app hỗ trợ không? | Kiểm tra phiên bản; thử trên git 2.38 và 2.40 | Ẩn cờ Conflicts khi git quá cũ |

## Giai đoạn 1: Agent và tự tạo worktree

Giải P1, P2, P3, P9.

**Giao**

- Bản ghi agent (`agents.json`, `ws/agents.cjs`), chuyển đổi từ node canvas cũ.
- `op: 'agent-wt'` và cài đặt theo repo (copy files, link node_modules, setup command, default base).
- Composer New agent (`⌘T`), gửi prompt ban đầu, chọn model và permission mode.
- Hook báo trạng thái cho Claude; `notify` cho Codex; phương án dự phòng.
- View Agents: sidebar nhóm theo Needs you / Working / Idle / Done, header, cột Chat, tab Terminal.
- Thông báo: huy hiệu rail, toast, thông báo hệ điều hành, notch dẫn tới agent.
- Tab giữa tạm thời nhúng tab Review hiện có của IDE mode cho worktree của agent.

**Nghiệm thu**

1. Từ bất kỳ view nào: `⌘T`, gõ prompt, `⌘↵`. Trong 5 s có worktree `.worktrees/<slug>`, nhánh đúng quy ước, agent đang chạy với prompt đã gửi; không có hộp thoại nào khác.
2. Tạo liên tiếp 3 agent trong cùng một repo không lỗi, không trùng slug.
3. Worktree mới có đủ file trong danh sách Copy files; lệnh setup chạy và hiện kết quả.
4. Agent hỏi quyền → nhãn *Needs input* trong 2 s. Agent xong lượt → *Needs review* (nếu có thay đổi) hoặc *Idle*.
5. Đóng node trên canvas không dừng agent. Thoát và mở lại app: agent có thay đổi chưa review vẫn nằm ở Needs you.
6. Tắt hook: trạng thái vẫn đúng theo phương án dự phòng, không phát thông báo hệ điều hành.
7. Dữ liệu canvas cũ mở lên không mất node, không mất session resume được.

## Giai đoạn 2: Review cốt lõi

Giải P4, P5, P6, P8.

**Giao**

- Server: `changes`, `diff` với `from` / `to`, mốc `base` / `head` / `work`, bản ghi review (viewed, verdict), `review/summary`, `ship` với đích tuỳ ý, `archive-agent`.
- Tách module dùng chung khỏi `git.html` (`tools/ui/`): bộ vẽ diff, tô màu, client `gitAct`, cây file.
- `tools/review.html`: scope (All changes, Uncommitted only, Commit), danh sách file dạng cây, luồng diff cuộn có dựng lười, thẻ Summary (Asked, Agent, số liệu, cờ từ git), Viewed, bộ lọc, phím tắt.
- Diff: tô màu cú pháp, diff mức từ, mở rộng ngữ cảnh, xử lý file lớn, nhị phân, bí mật.
- Approve & merge: Merge into base, Push & open PR (mở trang so sánh), Commit only; tuỳ chọn Archive.
- Tab Files trong workspace của agent (cây file + Monaco).
- Gỡ IDE mode, tab Review cũ, timeline, session pane khỏi `git.html`; Files mode nhận editor.

**Nghiệm thu**

1. Agent sửa file bằng Edit, bằng Bash (`sed`, formatter), tạo file mới, xoá file, rồi commit một phần: Review hiện đủ tất cả ở scope mặc định.
2. Review một agent 20 file chỉ bằng bàn phím (`J`, `K`, `N`, `P`, `V`).
3. Đánh dấu Viewed, thoát app, mở lại: dấu còn. Sửa file đó: dấu tự bỏ.
4. Agent đổi 300 file: danh sách hiện trong 1 s, cuộn mượt.
5. Approve & merge → Merge into `develop` kèm Archive: commit, merge, worktree và nhánh biến mất, agent sang *Done*; mọi lệnh đã hiện trong hộp xác nhận.
6. Repo không có `develop` được checkout: lựa chọn Merge bị vô hiệu kèm lý do; Push & PR hoạt động.
7. Không còn bề mặt nào khác hiển thị diff của agent ngoài Review và các bước tool trong Chat.

## Giai đoạn 3: vòng góp ý

Giải P7 và hoàn thiện P6.

**Giao**

- Checkpoint (chụp ở `Stop`, Send back, trước Discard), scope Since last review và Turn n.
- Comment theo dòng và General feedback; bản xem trước tin nhắn; Send back; đếm vòng.
- Khối Round n feedback: outdated / still open, Resolve, Send again.
- Discard hunk và Discard file có khôi phục; Discard agent có Restore trong 7 ngày.
- Chấm "changed since last review" trên danh sách file.

**Nghiệm thu**

1. Viết 3 comment trên 2 file, Send back: agent nhận một tin nhắn có đường dẫn, dòng và đoạn trích đúng; trạng thái thành *Working · round 2*.
2. Agent xong: scope mặc định chỉ hiện phần mới sửa; comment có dòng đã đổi được đánh dấu outdated; file không đổi vẫn giữ Viewed.
3. Send back khi session đã dừng: session tự resume rồi nhận tin nhắn.
4. Discard hunk rồi hoàn tác: nội dung trở lại đúng như trước.
5. Discard agent, rồi Restore: nhánh, worktree và thay đổi chưa commit trở lại.
6. Hoạt động với Codex ở mức: Send back, checkpoint, Since last review.

## Giai đoạn 4: hoàn thiện

**Giao**

- Diff Split; Focus review; `[` `]` chuyển agent.
- Cờ Base moved và Conflicts with base; Update from base; Ask agent to resolve.
- Checks: nhận diện lệnh test và lint agent đã chạy; Check command của repo.
- Cờ Outside the worktree, Dependencies changed, Large change.
- Canvas: node hiện nhãn trạng thái mới, Remove from canvas / Archive, nút Review.
- Git view: nhãn agent trên dòng worktree, Start agent from here.
- Rà Windows (đường dẫn, hook, xoá worktree).
- Cập nhật README, changelog và ảnh chụp.

**Nghiệm thu**

1. Base có commit mới gây xung đột: cờ hiện trước khi bấm merge; Update from base và Ask agent to resolve chạy đúng.
2. Agent chạy `pnpm test` thất bại ở lượt cuối: Summary hiện ✗ kèm output.
3. Toàn bộ hành trình (tạo, làm, review, send back, duyệt, merge, archive) chạy được trên Windows.

## Về sau (ngoài phạm vi)

- Chạy song song nhiều biến thể của một prompt và so sánh kết quả.
- Tạo PR qua API của GitHub / GitLab kèm mô tả sinh từ tóm tắt của agent.
- Review từ điện thoại (trang `review.html` ở chế độ chỉ đọc cộng comment).
- Agent reviewer: một agent thứ hai đọc diff và viết comment nháp cho người duyệt.
- Một agent làm việc trên nhiều repo trong một project group.

## Kiểm thử

| Lớp | Cách |
|---|---|
| `agentd` (Go) | Mở rộng bộ test hiện có: phân tích payload hook, `codex-notify`, dựng lệnh từ tham số, máy trạng thái |
| `git-server` | Test bằng `node:test` trên repo tạm: `agent-wt` (trùng slug, base remote, repo chỉ đọc), `checkpoint` (file chưa theo dõi, file bí mật, cây không đổi), `changes` / `diff` giữa các mốc, `discard-hunk`, `ship` với đích tuỳ ý, `archive-agent`, `restore-agent` |
| `agents.cjs` | Test máy trạng thái và hàng đợi tạo agent với agentd và git-server giả |
| UI | Danh sách kiểm tay theo tiêu chí nghiệm thu từng giai đoạn; chạy thật với Claude Code và Codex |

Hiện repo chỉ có test Go cho agentd; test cho git-server là phần mới cần dựng ở giai đoạn 1.

## Rủi ro

| Rủi ro | Mức | Giảm thiểu |
|---|---|---|
| Hook không nạp qua `--settings` | cao nếu xảy ra | S1 trước tiên; đã có hai phương án thay thế |
| Checkpoint chậm trên repo lớn | trung bình | S3; chụp thưa hơn; đệm mốc `work` |
| Tách `git.html` (5.140 dòng, một file) gây hồi quy cho Git view | trung bình | Tách từng module, giữ hành vi; Git view dùng chính module đã tách ngay từ giai đoạn 2 |
| Người dùng mất thói quen với IDE mode | trung bình | Chạy song song hết giai đoạn 1; workspace của agent giữ đủ Explorer, editor, Chat |
| Dữ liệu `.git/menorah/` bị công cụ khác xoá | thấp | Bản ghi review dựng lại được (mất viewed và comment, không mất code); checkpoint là ref git thông thường |
| Sao chép `.env` vào worktree làm lộ bí mật qua agent | thấp | Chỉ theo danh sách đã duyệt; file vẫn bị gitignore; Review không hiện nội dung |
| Nhiều worktree làm đầy đĩa (`node_modules` mỗi worktree) | trung bình | Link node_modules; nhắc Archive cho agent đã merge; hiện dung lượng worktree ở nhóm Done |
| Báo "xong" nhầm ở phương án dự phòng | thấp | Không phát thông báo hệ điều hành khi thiếu hook |
