# 03. Tạo agent và tự tạo worktree

Mục tiêu: `⌘T`, gõ việc cần làm, `⌘↵`. Agent bắt đầu chạy trong worktree riêng sau vài giây, không có hộp thoại nào khác.

## 1. Lối vào

| Lối vào | Giá trị điền sẵn |
|---|---|
| `⌘T` ở bất kỳ view nào, nút **+ New agent** ở sidebar | repo đang xem, base mặc định của repo, Claude |
| `⇧⌘T` | như trên, chọn sẵn Codex |
| Toolbar canvas "Claude" / "Codex" | repo của canvas tab; agent tạo xong được ghim vào canvas |
| Git view: chuột phải nhánh, commit, worktree → **Start agent from here…** | base là nhánh hoặc commit đó |
| Review của một agent → ⋯ → **New agent from this branch** | base là nhánh của agent đó (việc nối tiếp) |
| `⌥⌘T` | terminal thường như cũ, không qua composer |

## 2. Composer

```
┌─ New agent ───────────────────────────────────────────────────────────┐
│ ┌───────────────────────────────────────────────────────────────────┐ │
│ │ What should the agent do?                                         │ │
│ │                                                                   │ │
│ │ (thả ảnh hoặc file vào đây · ↑ để lấy lại prompt cũ)              │ │
│ └───────────────────────────────────────────────────────────────────┘ │
│  ▣ web-app ▾    ⎇ from develop ▾    C Claude · Opus ▾     ⋯ More      │
│  ☑ New worktree   .worktrees/fix-login-redirect  ✎                    │
│                                             Cancel   [ Start  ⌘↵ ]    │
└───────────────────────────────────────────────────────────────────────┘
```

| Trường | Mặc định | Ghi chú |
|---|---|---|
| Prompt | trống | Được phép để trống: tạo worktree rồi mở Chat chờ gõ. Nhận ảnh và file đính kèm như chat hiện nay |
| Repo | repo đang xem; thư mục project có nhiều repo con thì **Auto**: Claude chọn repo theo nội dung việc (`POST /api/git/pick-repo`), báo lại repo và lý do (`repoWhy` trong bản ghi agent); không đủ căn cứ thì hỏi, không đoán | Danh sách repo trong `git.json`, nhóm theo project, tên là đường dẫn trong project (`backend/api`) |
| From (base) | cài đặt theo repo; lần đầu: `develop` nếu repo theo gitflow, nếu không thì nhánh của checkout chính | Nhánh local, nhánh remote, hoặc một commit |
| CLI và model | lựa chọn lần trước | Claude: Opus, Sonnet, Haiku, Fable, mặc định của tài khoản, hoặc ID tuỳ ý. Codex: model mặc định của Codex |
| New worktree | bật | Tắt: chọn chạy ở checkout chính hoặc một worktree có sẵn |
| Tên (slug) | sinh từ prompt, sửa được bằng ✎ | Xem mục 3 |
| ⋯ More | ẩn | Loại nhánh (`feat` / `hotfix`), permission mode (Auto, Ask, Accept edits, Plan first), ghim vào canvas |

Composer là một hộp nổi giữa màn hình, mở được từ mọi view và không làm đổi view đang xem. `Esc` đóng và giữ lại bản nháp.

## 3. Đặt tên

- **Slug** sinh ngay tại máy, không gọi model: bỏ dấu tiếng Việt, chữ thường, lấy tối đa 5 từ có nghĩa đầu tiên, nối bằng `-`, tối đa 40 ký tự, khớp `WORKTREE_RE`. Ví dụ "Sửa lỗi redirect sau khi đăng nhập" → `sua-loi-redirect-sau-khi`. Prompt trống → `agent-<HHmm>`.
- **Trùng tên**: nếu `.worktrees/<slug>` đã tồn tại thì thêm `-2`, `-3`… Kiểm tra phía server ngay trong thao tác tạo.
- **Nhánh**: giữ quy ước hiện có `<feat|hotfix>/<yyyy-mm-dd-hh-mm>_<slug>`. Mẫu tên nhánh thành cài đặt theo repo (`branchTemplate`) cho nhóm có quy ước khác.
- **Tiêu đề** hiển thị ban đầu là dòng đầu của prompt (cắt ở 60 ký tự). Sau lượt đầu tiên, app đề xuất tiêu đề gọn hơn từ câu trả lời của agent; đổi tiêu đề không đụng tới nhánh hay thư mục.
- Thư mục worktree và tên nhánh **không đổi** sau khi tạo.

## 4. Điều gì xảy ra khi bấm Start

Dòng agent xuất hiện ngay trong nhóm *Working* với nhãn *Setting up*; các bước dưới đây hiện thành dòng hệ thống ở đầu Chat của agent.

```
 1. Đặt chỗ slug và nhánh                          (server, trong khoá repo)
 2. git fetch <remote> <base>                      (chỉ khi base là nhánh remote; lỗi mạng không chặn)
 3. git worktree add .worktrees/<slug> -b <nhánh> --no-track <base>
 4. Thêm .worktrees vào .git/info/exclude nếu thiếu
 5. Ghi base.sha, tạo checkpoint 0
 6. Setup môi trường: sao chép file, link node_modules   (mục 5)
 7. Tạo bản ghi agent, khởi động PTY với cwd = worktree
 8. Chạy lệnh setup của repo, nếu có                 (mục 5)
 9. Dán prompt vào CLI và gửi
```

Dòng hệ thống mẫu trong Chat:

```
✓ Created worktree .worktrees/fix-login-redirect from develop @ 4c1e9a2
✓ Copied .env.local, apps/api/.env
✓ Linked node_modules (3 packages)
● Running `pnpm install --frozen-lockfile` …
✓ Started Claude Code (Opus) · prompt sent
```

Chi tiết:

- Bước 1 đến 5 là **một thao tác server mới** (`op: 'agent-wt'`), chạy ngay không qua hộp xác nhận vì chỉ cộng thêm: không sửa nhánh nào đang có, không đụng working tree nào đang có. Lệnh vẫn được ghi vào Command history. Đây là ngoại lệ duy nhất mới thêm vào nguyên tắc "xem lệnh trước khi chạy".
- Server tự tính tên ngay lúc chạy, nên không còn vấn đề `expect` hết hạn khi sang phút mới.
- Nhiều lần tạo trong cùng một repo được **xếp hàng** ở phía app (khoá repo hiện tại từ chối chứ không chờ).
- Bước 9 dùng lại cơ chế `resumeSend`: chờ CLI yên, dán theo kiểu bracketed paste, Enter. Prompt không đi qua dòng lệnh nên không gặp vấn đề quoting.
- PTY do tiến trình main khởi động, không cần view canvas được gắn.
- Lệnh chạy cho Claude: `claude --permission-mode <mode> --settings <file> --session-id <uuid> [--model <m>] -n "<title>"`. File settings chứa env của router (như hiện nay) và hook báo trạng thái ([05](05-kien-truc.md) mục 4).
- Repo của agent xác định bằng **đường dẫn**, không bằng id: id đặt theo tên thư mục (`api`, `api-2`) nên đổi khi danh sách đổi, và repo con trùng tên ở hai project sẽ bị lẫn.
- Cờ chặn giữ nguyên từ `op:'create'`: repo chỉ đọc, đang có thao tác git dở, base không tồn tại.

### Khi có lỗi

| Lỗi ở bước | Kết quả | Người dùng thấy |
|---|---|---|
| 1 đến 3 (git) | Không có gì được tạo | Composer mở lại với prompt còn nguyên và thông báo lỗi của git |
| 6 (sao chép, link) | Worktree vẫn dùng được | Dòng cảnh báo trong Chat, agent vẫn khởi động |
| 7 (PTY) | Worktree đã có | Agent ở *Failed* với nút **Retry** và **Remove worktree** |
| 8 (lệnh setup) | Tuỳ cài đặt | Mặc định: cảnh báo, agent chạy tiếp. Nếu bật "Wait for setup": agent ở *Failed*, có nút Retry |
| 9 (gửi prompt) | Agent đang chạy, chưa có prompt | Prompt nằm sẵn trong ô nhập của Chat để gửi lại |

## 5. Setup môi trường cho worktree mới

Worktree mới chỉ có file được git theo dõi. Thiếu `.env` và dependency thì agent không chạy được test (P9). Cài đặt theo từng repo, lưu trong `git.json` (không commit):

| Cài đặt | Mặc định | Tác dụng |
|---|---|---|
| **Copy files** | danh sách phát hiện lần đầu | Sao chép file bị gitignore từ checkout chính sang worktree, giữ nguyên đường dẫn tương đối. Ví dụ `.env`, `.env.local`, `apps/*/.env` |
| **Link node_modules** | tắt | Tính năng `linkNodeModules` hiện có, chuyển thành cài đặt theo repo |
| **Setup command** | trống | Lệnh chạy trong worktree sau khi tạo, ví dụ `pnpm install --frozen-lockfile` |
| **Wait for setup** | tắt | Bật: chờ lệnh setup xong mới gửi prompt |
| **Default base** | phát hiện lần đầu | Nhánh điền sẵn vào From |
| **Branch template** | `{kind}/{stamp}_{slug}` | Mẫu tên nhánh |
| **Check command** | trống | Lệnh kiểm tra chạy khi agent xong, kết quả hiện ở Review ([04](04-review.md) mục 3) |

**Lần đầu tạo agent trong một repo**, composer hiện thêm một dải gợi ý, không chặn:

```
 This repo has files a new worktree won't get:
   ☑ .env.local        ☑ apps/api/.env        ☐ node_modules (link instead of install)
   Setup command:  [ pnpm install --frozen-lockfile        ]
   Saved for this repo · change later in Settings › Repositories
```

- Phát hiện bằng `git status --ignored` ở checkout chính, lọc theo mẫu file môi trường; lệnh setup gợi ý theo lockfile tìm thấy.
- File sao chép vẫn bị gitignore trong worktree, nên không lọt vào commit. Review không hiển thị nội dung file bí mật (quy tắc `isSecret` hiện có).
- Lệnh setup chạy trong một terminal riêng gắn với agent (xem được ở tab Terminal), chịu giới hạn CPU và RAM như mọi tiến trình khác.

## 6. Vòng đời worktree sau đó

| Sự kiện | Worktree | Nhánh | Session |
|---|---|---|---|
| Agent xong lượt | giữ | giữ | giữ |
| Thoát app | giữ | giữ | dừng; resume khi mở Chat hoặc Send back |
| **Archive** (sau merge, hoặc thủ công) | xoá bằng `remove-wt` hiện có | xoá nếu đã merge và không phải nhánh dùng chung | dừng trước khi xoá |
| **Discard agent** | xoá (kể cả thay đổi chưa commit) | xoá | dừng |
| **Clean** (nút đỏ trên dòng ở nhóm *Done*) | xoá (kể cả thay đổi chưa commit, phải tick) | như Archive | dừng; bản ghi agent và checkpoint mất hẳn, không Restore được |
| Worktree bị xoá từ bên ngoài app | bản ghi agent hiện "Worktree missing" | | không khởi động được; đề nghị Archive |

- Archive và Discard đi qua hộp xác nhận hiện lệnh, và liệt kê thứ sẽ mất: số commit không còn ở đâu khác, số file chưa commit, file bị gitignore trong thư mục.
- App **dừng session của agent trước** rồi mới gọi `remove-wt`, vì kiểm tra hiện tại chặn khi còn tiến trình trong thư mục.
- Discard khôi phục được trong 7 ngày nhờ checkpoint ([05](05-kien-truc.md) mục 5): mục *Done* có nhóm "Discarded" với nút **Restore** (tạo lại nhánh và worktree từ checkpoint cuối).
- Bản ghi agent đã archive vẫn nằm trong nhóm *Done* để xem lại hội thoại; chỉ mất khi người dùng xoá.

## 7. Khác biệt giữa Claude Code và Codex

| | Claude Code | Codex |
|---|---|---|
| Session id | App cấp sẵn bằng `--session-id` | Dò từ file rollout theo `cwd` (như hiện nay). Mỗi agent một worktree nên việc dò chính xác hơn |
| Tín hiệu trạng thái | Hook qua `--settings` | `notify` cho lượt xong; các trạng thái khác suy từ transcript và PTY |
| Model | `--model` | Theo cấu hình Codex |
| Permission mode | `--permission-mode` | Theo cấu hình Codex |
| Prompt đầu | Dán vào CLI | Dán vào CLI |

Claude Code có sẵn cờ `--worktree`, nhưng app **tự tạo worktree** để dùng chung một quy ước tên, một nơi đặt và một quy trình setup cho cả hai CLI, và để ghi được base cho Review.
