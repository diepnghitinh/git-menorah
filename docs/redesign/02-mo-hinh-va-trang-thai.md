# 02. Mô hình Agent, trạng thái và bố cục ứng dụng

## 1. Agent là đối tượng trung tâm

Một **Agent** là một việc được giao cho một CLI (Claude Code hoặc Codex), chạy trong worktree riêng, trên nhánh riêng, có base để so sánh và có trạng thái review.

```
Agent
 ├─ việc:      title, prompt đầu tiên
 ├─ chạy:      cli (claude | codex), sessionId, model, permissionMode   → 1 PTY trong agentd
 ├─ nơi làm:   repo, worktree (.worktrees/<slug>), branch
 ├─ so sánh:   base.branch, base.sha (commit lúc tạo)
 └─ review:    checkpoint mỗi lượt, comment, viewed, vòng review, kết quả   (lưu theo worktree)
```

Quy tắc:

- **1 agent = 1 worktree = 1 nhánh = 1 session** (resume được). Mọi thay đổi trong worktree thuộc về agent đó, nên không còn bài toán "ai sửa file này" (P10).
- Agent **không phụ thuộc canvas**. Bản ghi agent sống trong `agents.json`; node canvas chỉ là một cách hiển thị. Đóng node không dừng agent.
- `id` của agent chính là `nodeId` mà agentd đang dùng, nên `MENORAH_NODE_ID`, `menorah-context`, wire và giới hạn tài nguyên chạy như cũ.
- Thư mục worktree không đổi sau khi tạo (transcript Claude gắn với `cwd`).
- Cho phép **agent không worktree**: chạy trong checkout chính hoặc một worktree có sẵn, dùng cho câu hỏi hoặc sửa nhanh. Base của nó là `HEAD` lúc tạo. Nếu hai agent chung một checkout, màn Review hiện cảnh báo "shares a checkout with …" vì diff không tách được.
- Terminal thường (shell) không phải agent: vẫn là node canvas hoặc tab Terminal như hiện nay.

Lược đồ lưu trữ chi tiết ở [05-kien-truc.md](05-kien-truc.md).

## 2. Trạng thái

Hai trục độc lập, gộp lại thành một nhãn cho người dùng.

**Trục chạy** (từ hook của CLI, xem [05](05-kien-truc.md) mục 4):

| Giá trị | Nghĩa | Tín hiệu |
|---|---|---|
| `setup` | Đang tạo worktree, chuẩn bị môi trường | app tự biết |
| `working` | Đang trong một lượt | `UserPromptSubmit`, hoặc app vừa gửi tin nhắn |
| `asking` | Đang hỏi quyền hoặc hỏi người dùng | `Notification` (`permission_prompt`, `elicitation_dialog`, `agent_needs_input`) |
| `done` | Vừa xong một lượt | `Stop` |
| `error` | Lượt kết thúc vì lỗi, hoặc setup hỏng | `StopFailure`, lỗi setup |
| `stopped` | Không còn PTY (thoát app, bị dừng), resume được | agentd |

**Trục review** (từ git và bản ghi review):

| Giá trị | Nghĩa |
|---|---|
| `clean` | Không có khác biệt so với base |
| `unreviewed` | Có thay đổi mới hơn lần review gần nhất |
| `sent-back` | Đã gửi góp ý, đang chờ agent sửa (vòng n) |
| `approved` | Đã duyệt, chưa merge |
| `merged` | Đã vào base (hoặc đã push kèm PR) |

**Nhãn hiển thị** (xét theo thứ tự, lấy dòng đầu tiên khớp):

| Nhãn | Điều kiện | Màu | Nhóm sidebar |
|---|---|---|---|
| Needs input | chạy = `asking` | `--warn` | Needs you |
| Failed | chạy = `error` | `--danger` | Needs you |
| Setting up | chạy = `setup` | `--ok` | Working |
| Working · round n | chạy = `working` | `--ok`, chấm nhấp nháy | Working |
| Needs review | review = `unreviewed` và chạy ∈ {`done`, `stopped`} | `--accent` | Needs you |
| Ready to merge | review = `approved` | `--ok` đặc | Needs you |
| Merged | review = `merged` | `--faint` | Done |
| Idle | review = `clean` và chạy = `done` | `--faint` | Idle |
| Stopped | chạy = `stopped`, không còn gì để review | `--faint` | Idle |

Ghi chú:

- **Needs review không cần PTY còn sống.** Thoát app rồi mở lại, agent có thay đổi chưa review vẫn nằm ở "Needs you".
- Bảng màu giữ quy ước hiện có trong `app.css`: chạy = `--ok`, chờ người = `--accent`, dừng = `--faint`, lỗi = `--danger`. Thêm `--warn` cho "agent đang hỏi" để phân biệt với "cần review".
- Mỗi nhãn luôn đi kèm chữ, không chỉ dùng màu.

```
            ┌──────── Send back ─────────┐
            ▼                            │
 setup ─► working ─► done ─► Needs review ─► approved ─► merged ─► archived
            │  ▲                 │
            ▼  │ trả lời         └─► discard agent (xoá worktree, có thể khôi phục trong 7 ngày)
          asking
```

## 3. Bố cục ứng dụng

### Rail

| Mục | Phím | Nội dung |
|---|---|---|
| **Agents** (mới, mặc định) | `⌘1` | Danh sách agent mọi repo và workspace của agent đang chọn |
| **Git** (trước là Project) | `⌘2` | Git client: Graph và Files. IDE mode giải thể |
| **Canvas** | `⌘3` | Bố cục không gian của agent, note, wire |
| AI Hub, Plugins, Settings | | Không đổi |

Huy hiệu trên nút Agents = số agent trong nhóm "Needs you".

### View Agents

```
┌────┬──────────────────┬────────────────────────────────────────────────────────────┐
│rail│ Agents           │ Fix login redirect   ⎇ feat/…_fix-login → develop          │
│    │ [+ New agent ⌘T] │ ● Needs review · 12 files +182 −40     [Send back] [Approve │
│    │ ⌕ filter  repo ▾ │                                                    & merge]│
│    │                  ├───────────────────────────────────────────────┬────────────┤
│    │ NEEDS YOU      2 │  [ Review 12 ]  [ Files ]  [ Terminal ]       │ Chat       │
│    │ ◆ Fix login r…   │                                               │            │
│    │   Needs review   │   nội dung tab (xem 04-review.md)             │ hội thoại  │
│    │ ◆ API cache      │                                               │ với agent  │
│    │   Needs input    │                                               │            │
│    │ WORKING        3 │                                               │ [ô nhập]   │
│    │ ● Add tests r2   │                                               │            │
│    │ IDLE           1 │                                               │            │
│    │ DONE          14 │                                               │            │
└────┴──────────────────┴───────────────────────────────────────────────┴────────────┘
```

**Sidebar danh sách agent**

- Nhóm theo mức cần chú ý: *Needs you*, *Working*, *Idle*, *Done* (thu gọn mặc định). Trong mỗi nhóm, mới nhất lên đầu.
- Mỗi dòng: dấu CLI (C hoặc X), tiêu đề, nhãn trạng thái, repo · nhánh rút gọn, số file và `+/−`, thời gian. Agent đang chạy hiện thêm bước tool mới nhất.
- **Dòng con của agent.** Một agent chạy ở repo A có thể tự tạo nhiều worktree ở nhiều sub project trong A. Dưới dòng agent là một dòng tóm tắt (`2 running · 8 worktrees · 1 repo`, bấm để gập/mở), rồi tới từng worktree hoặc repo con (tên repo › sub project, nhánh, lần hoạt động gần nhất) và từng sub agent, lồng dưới nơi nó làm việc (mô tả, Running / Done / Stalled, bước tool mới nhất).
  - Nguồn: op `children` của agentd đọc transcript của phiên và của sub agent (cwd, thư mục có tệp được sửa, thời điểm chạy `git worktree add`) rồi đối chiếu với `.git/worktrees`. Không chạy lệnh git nào. Trang hỏi 3 giây một lần khi view đang hiện.
  - Mỗi agent hiện tối đa 5 worktree (đang chạy trước, rồi mới nhất), phần còn lại sau *Show n more*. Sub agent xong thì ở lại 15 phút; worktree đã xoá thì mất dòng.
  - Bấm worktree: mở ở Git view (repo không nằm trong project nào đang mở thì mở Finder). Bấm sub agent: cột Chat hiện transcript của nó, chỉ xem.
- Lọc theo repo hoặc project; ô tìm theo tiêu đề, prompt và tên worktree, sub agent. Mặc định hiện **mọi repo** (đúng như README đang mô tả).
- Chuột phải: Open review, Show on canvas, Reveal worktree in Finder, Stop, Archive, Discard agent. Dòng ở *Done* có thêm nút **Clean** màu đỏ: xoá hẳn worktree và bỏ agent khỏi danh sách.
- `⌘B` ẩn hoặc hiện sidebar.

**Header của agent**: tiêu đề (đổi tên tại chỗ), nhánh → base (bấm base để đổi base so sánh), nhãn trạng thái, tóm tắt thay đổi, và hai hành động chính của trạng thái hiện tại:

| Trạng thái | Hành động chính |
|---|---|
| Working | Stop |
| Needs input | Answer (đưa con trỏ vào Chat hoặc Terminal tại câu hỏi) |
| Needs review | Send back (n) · Approve & merge ▾ |
| Ready to merge | Merge ▾ |
| Merged | Archive |
| Stopped | Resume |

**Vùng giữa**, ba tab:

- **Review**: file thay đổi và diff. Mặc định khi agent ở Needs review. Khi agent đang chạy, tab này cập nhật trực tiếp (Follow). Chi tiết ở [04-review.md](04-review.md).
- **Files**: cây file của worktree và editor Monaco (lấy từ IDE mode hiện tại).
- **Terminal**: PTY thật của CLI, cho lúc cần thao tác trực tiếp.

**Cột Chat** bên phải: `ChatView` hiện có. Co giãn được, `⌘J` ẩn hoặc hiện. Mặc định mở rộng khi agent đang chạy, thu hẹp khi vào Review.

**Màn hình hẹp**: dưới 1.400 px, bật diff side-by-side sẽ tự ẩn Chat. Phím `F` (Focus review) ẩn cả sidebar lẫn Chat, bấm lần nữa để trả lại.

### Thông báo

Khi một agent chuyển sang *Needs review*, *Needs input* hoặc *Failed*:

| Kênh | Khi nào | Bấm vào thì |
|---|---|---|
| Sidebar "Needs you" và huy hiệu rail | luôn luôn | mở agent |
| Toast trong app | app đang ở tiền cảnh nhưng đang xem agent khác | mở tab Review (hoặc Chat nếu là Needs input) |
| Thông báo hệ điều hành, huy hiệu Dock | app không ở tiền cảnh | như trên |
| Notch (macOS) | như hiện nay | **đổi đích: tới Review thay vì canvas** |

Bỏ ngưỡng "lượt chạy phải dài hơn 6 s" đối với sidebar và huy hiệu; giữ ngưỡng cho toast và thông báo hệ điều hành để tránh ồn.

### Canvas

- Node agent trở thành một cách hiển thị của bản ghi agent. Menu node đổi "Close" thành hai lựa chọn: *Remove from canvas* (agent chạy tiếp) và *Archive agent*.
- Agent tạo từ toolbar canvas được ghim vào canvas đang mở. Agent tạo từ view Agents không tự ghim; dùng *Show on canvas* khi cần.
- Node hiện nhãn trạng thái mới và nút *Review* dẫn về view Agents.
- Wire, note, ảnh, `menorah-context` không đổi.

### Git view

- Còn hai chế độ **Graph** và **Files**. Files nhận editor Monaco từ IDE mode.
- Tab Agents ở sidebar trái được thay bằng nhãn agent trên từng dòng worktree; bấm nhãn là sang view Agents.
- Menu chuột phải của nhánh, commit và worktree có thêm **Start agent from here…** (mở New agent với base tương ứng).
- Cột Changes (stage, unstage, commit thủ công) giữ nguyên cho công việc git bằng tay.

## 4. Chuyển đổi từ dữ liệu cũ

- Mỗi node terminal có `agent` là `claude` hoặc `codex` trong các file canvas trở thành một bản ghi agent với cùng `id`, `sessionId`, `cwd`.
- Worktree được suy ra theo tiền tố đường dẫn dài nhất (cách trang Git đang làm). Base không biết, nên lấy `merge-base` với nhánh mặc định của repo; người dùng đổi được ở header.
- Node vẫn nằm trên canvas như cũ. Không file canvas nào bị viết lại trong lúc chuyển đổi.
