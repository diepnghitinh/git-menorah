# 05. Kiến trúc và thay đổi kỹ thuật

Chỉ mô tả thiết kế; chưa có dòng code nào được viết. Các điểm cần kiểm chứng bằng spike được đánh dấu **[spike]** và liệt kê ở [06-lo-trinh.md](06-lo-trinh.md).

## 1. Thành phần và trách nhiệm

```
Shell (menorah://app)                              Trang Review (http://127.0.0.1:499x/review.html, iframe)
  agents.js     sidebar, composer, header agent      review.js   scope, danh sách file, luồng diff,
  chat.js/dock  cột Chat (giữ)                                   comment, Send back, Approve & merge
  terminal      tab Terminal (giữ TerminalView)      files       cây file + Monaco (tách từ IDE mode)
  canvas.js     node = view của agent                ui/*.js     module dùng chung với git.html
        │ IPC ws:*            ▲ postMessage menorah:*      │ fetch /api/git/*
        ▼                     │                            ▼
  main: agents.cjs (mới) ─────┴──── HTTP ────────►  git-server.mjs
        backend.cjs                                   agent-wt, checkpoint, changes, diff from/to,
        │ stdio                                       review record, mergeable, ship (đích tuỳ ý)
        ▼
  menorah-agentd: PTY, transcript, limits, context, + nhận hook (mới)
```

| Thành phần | Sở hữu | Thay đổi |
|---|---|---|
| `ws/agents.cjs` (mới, tiến trình main) | Bản ghi agent, máy trạng thái, điều phối tạo agent, thông báo | mới |
| `agentd` | PTY, transcript, **sự kiện lượt** | thêm lệnh con `hook`, endpoint `/hook`, sự kiện `turn` |
| `git-server.mjs` | Mọi thao tác git, **bản ghi review, checkpoint** | thêm op và endpoint (mục 3) |
| `tools/review.html` + `tools/ui/` (mới) | UI Review và Files | mới; tách module dùng chung khỏi `git.html` |
| `app/agents.js` (mới) | View Agents trong shell | mới |
| `app/canvas.js` | Bố cục canvas | node tham chiếu agent; không còn sở hữu vòng đời PTY của agent |
| `git.html` | Git client | bỏ IDE mode, tab Review, timeline, session pane sau khi Review mới đạt đủ tính năng |

**Vì sao Review là một trang do git-server phục vụ, nhúng bằng iframe?** Giữ nguyên mô hình đang chạy của IDE mode: trang phía git có sẵn Monaco, đường ống ghi an toàn, kiểm tra `X-Dev-Runner` và origin cố định. Trang này cũng mở được bằng trình duyệt khi không có app, và là nền cho việc review từ điện thoại sau này. Đổi lại cần một giao thức postMessage nhỏ, nêu ở mục 6.

## 2. Lưu trữ

### Bản ghi agent: `<userData>/workspace/agents.json`

```jsonc
{
  "version": 1,
  "agents": [{
    "id": "n_8f2k1",                 // cũng là nodeId của PTY trong agentd
    "title": "Fix login redirect",
    "cli": "claude",                 // claude | codex
    "sessionId": "7b0e…",            // UUID; Codex: điền khi dò được
    "model": "opus",
    "permissionMode": "auto",
    "repo": "/Users/me/src/web-app", // đường dẫn checkout chính
    "worktree": ".worktrees/fix-login-redirect",   // null = không có worktree riêng
    "cwd": "/Users/me/src/web-app/.worktrees/fix-login-redirect",
    "branch": "feat/2026-12-25-10-30_fix-login-redirect",
    "base": { "branch": "develop", "sha": "4c1e9a2…" },
    "prompt": "Fix the redirect loop after login…",
    "run": "done",                   // setup | working | asking | done | error | stopped
    "turns": 3,
    "lastMessage": "Moved the redirect check into…",
    "createdAt": 1766629800000,
    "updatedAt": 1766630640000,
    "archivedAt": null,
    "discardedAt": null
  }]
}
```

- Ghi bởi tiến trình main (một nơi ghi duy nhất, không phụ thuộc cửa sổ nào sở hữu canvas). Ghi nguyên tử: file tạm rồi đổi tên.
- Node canvas tham chiếu agent qua `id` trùng nhau; file canvas không cần thêm trường.

### Bản ghi review: `<git-common-dir>/menorah/review/<khoá>.json`

Khoá là slug của worktree (`~` cho checkout chính). Đặt trong `.git` của repo: chỉ ở máy này, không bao giờ vào commit, đi cùng repo, do git-server quản lý.

```jsonc
{
  "version": 1,
  "agentId": "n_8f2k1",
  "base": { "branch": "develop", "sha": "4c1e9a2…" },
  "checkpoints": [
    { "n": 0, "sha": "4c1e9a2…", "kind": "base" },
    { "n": 1, "sha": "a91f…", "kind": "turn", "at": 1766630100000, "summary": "Moved the redirect…" },
    { "n": 2, "sha": "c07d…", "kind": "review", "round": 1, "at": 1766630700000 }
  ],
  "round": 2,
  "reviewedCheckpoint": 2,
  "viewed": { "src/auth/guard.ts": "9bd1…" },      // path → blob sha lúc đánh dấu
  "comments": [{
    "id": "c_1", "path": "src/auth/login.ts", "side": "new", "line": 39, "endLine": 41,
    "quote": "setSessionCookie(res, session)", "body": "Cookie cần httpOnly…",
    "state": "sent",                               // draft | sent | resolved | outdated
    "round": 1, "createdAt": 1766630650000
  }],
  "general": "",
  "verdict": null,                                 // null | "approved"
  "merged": null                                   // { "into": "develop", "sha": "…", "at": … } | { "pushed": "origin/…" }
}
```

### Cài đặt theo repo: thêm vào `~/.config/gitmenorah/git.json`

```jsonc
"repoSettings": {
  "/Users/me/src/web-app": {
    "defaultBase": "develop",
    "branchTemplate": "{kind}/{stamp}_{slug}",
    "copyFiles": [".env.local", "apps/api/.env"],
    "linkNodeModules": false,
    "setupCommand": "pnpm install --frozen-lockfile",
    "waitForSetup": false,
    "checkCommand": "pnpm lint && pnpm test",
    "acceptDefault": "merge"                       // merge | pr | commit
  }
}
```

Khoá toàn cục `linkNodeModules` hiện có vẫn được đọc làm mặc định khi repo chưa có cài đặt riêng.

## 3. Git server: bổ sung

Mọi đường dẫn mới nằm dưới `/api/git/` nên không phải nới allowlist cho API. Cần thêm `/review.html` và `/ui/` vào `ALLOWED` (`main.cjs:38`) và vào bộ định tuyến của server.

| Bổ sung | Dạng | Việc làm |
|---|---|---|
| `op: 'agent-wt'` | `POST /api/git/run`, thuộc nhóm chạy ngay | Tính slug và nhánh không trùng, fetch base nếu là remote, `git worktree add`, thêm exclude, ghi `base.sha`, sao chép file và link theo cài đặt repo, tạo bản ghi review với checkpoint 0. Trả `{wt, cwd, branch, base, setup:[…]}`. Ghi vào Command history |
| `POST /api/git/checkpoint` | `{repo, wt, kind, summary?}` | Chụp working tree thành một commit ẩn (mục 5). Trả `{n, sha, changed}` |
| `GET /api/git/changes` | `?repo&wt&from&to` | Danh sách file giữa hai mốc: trạng thái, đường dẫn cũ nếu đổi tên, `+/−`, blob sha, cờ nhị phân / bí mật / sinh tự động |
| `GET /api/git/diff` (mở rộng) | thêm `from`, `to`, `ctx` | Diff một file giữa hai mốc. Giữ nguyên các tham số cũ |
| `GET` / `POST /api/git/review` | `?repo&wt` | Đọc và cập nhật bản ghi review (viewed, comment, verdict, round). POST là cập nhật từng phần |
| `POST /api/git/review/summary` | `{items:[{repo, wt}]}` | Tóm tắt cho sidebar: số file, `+/−`, trạng thái review, số comment nháp, base moved |
| `GET /api/git/mergeable` | `?repo&wt` | Merge thử với base, trả danh sách file xung đột; không đụng working tree |
| `op: 'ship'` (mở rộng) | thêm `into` | Đích merge là base của agent thay vì cố định `develop`. Mọi kiểm tra và gitflow guard hiện có giữ nguyên |
| `op: 'discard-hunk'` | qua xác nhận | Đảo một hunk trong working tree (`git apply -R` với patch của hunk) |
| `op: 'archive-agent'` | qua xác nhận | `remove-wt` + xoá nhánh đã merge + xoá ref checkpoint |
| `op: 'restore-agent'` | qua xác nhận | Tạo lại nhánh và worktree từ checkpoint cuối |

**Mốc `from` / `to`** nhận một trong các dạng: `base` (merge-base của `base.branch` và `HEAD`, rơi về `base.sha` nếu nhánh base không còn), `head`, `work` (ảnh chụp hiện tại), `cp:<n>`, hoặc một SHA.

Lệnh git tương ứng:

```
git merge-base <base.branch> HEAD                         # mốc base
git diff -M --numstat -z <from> <to>                      # danh sách file và +/−
git diff -M --name-status -z <from> <to>                  # trạng thái A/M/D/R
git diff -M -U<ctx> <from> <to> -- <path>                 # diff một file
git merge-tree --write-tree --name-only --merge-base=<mb> <base> <ảnh chụp>   # merge thử (git ≥ 2.40)
```

Mốc `work` được tính bằng ảnh chụp tạm (mục 5, không tạo ref), nên mọi so sánh đều là cây với cây và file chưa được theo dõi luôn có mặt. Giới hạn kích thước hiện có (diff 400 KB, quy tắc `isSecret`) giữ nguyên.

**Khoá repo**: `agent-wt` cần khoá vì có ghi ref. `checkpoint`, `changes`, `diff`, `review`, `mergeable` không đụng index, `HEAD` hay nhánh nào nên chạy ngoài khoá. Hàng đợi tạo agent nằm ở `agents.cjs`.

## 4. Tín hiệu trạng thái

Thay phỏng đoán "PTY im 1,5 s" bằng sự kiện do chính CLI phát ra.

### Claude Code

File `--settings` theo từng session (đang dùng cho env của router, `ws/ai-hub.cjs:787`) có thêm khối `hooks`:

```jsonc
{
  "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:…/t/…/p/…" },
  "hooks": {
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "\"<agentd>\" hook", "timeout": 5 }] }],
    "Stop":             [{ "hooks": [{ "type": "command", "command": "\"<agentd>\" hook", "timeout": 5 }] }],
    "StopFailure":      [{ "hooks": [{ "type": "command", "command": "\"<agentd>\" hook", "timeout": 5 }] }],
    "Notification":     [{ "matcher": "permission_prompt|elicitation_dialog|agent_needs_input",
                           "hooks": [{ "type": "command", "command": "\"<agentd>\" hook", "timeout": 5 }] }],
    "SessionEnd":       [{ "hooks": [{ "type": "command", "command": "\"<agentd>\" hook", "timeout": 5 }] }]
  }
}
```

- `menorah-agentd hook` đọc JSON từ stdin (`hook_event_name`, `session_id`, `cwd`, `last_assistant_message`…), gửi tới endpoint `/hook` của agentd trên `127.0.0.1` bằng `MENORAH_CTX_URL`, `MENORAH_CTX_TOKEN`, `MENORAH_NODE_ID` đã có trong env của session, rồi thoát mã 0. Không in gì ra stdout, không bao giờ chặn lượt của agent.
- Dùng lại binary agentd nên chạy được trên cả macOS và Windows, không phụ thuộc `curl`.
- Hook chỉ áp cho session do GitMenorah mở; `~/.claude/settings.json` của người dùng không bị đụng.
- Tên sự kiện và giá trị matcher lấy từ tài liệu hook của Claude Code (đã kiểm tra với bản 2.1.358 đang cài). Tài liệu không nói rõ `hooks` trong file truyền qua `--settings` có được nạp không **[spike S1]**. Phương án dự phòng: ghi vào `.claude/settings.local.json` của worktree (thư mục riêng của agent), hoặc cài ở mức người dùng theo mẫu hook `SubagentStart` của AI Hub, khi đó hook tự bỏ qua nếu thiếu `MENORAH_NODE_ID`.

| Sự kiện | Chuyển trạng thái | Việc kèm theo |
|---|---|---|
| `UserPromptSubmit` | → `working` | bắt đầu lượt mới |
| `Notification` (khớp matcher) | → `asking` | thông báo Needs input |
| `Stop` | → `done` | lưu `last_assistant_message`; tạo checkpoint; tính lại tóm tắt review; thông báo Needs review nếu có thay đổi |
| `StopFailure` | → `error` | thông báo Failed |
| `SessionEnd` hoặc PTY thoát | → `stopped` | |
| PTY có output trở lại sau khi người dùng trả lời | `asking` → `working` | dùng lại phép đo hoạt động hiện có |

### Codex

- Lượt xong: cấu hình `notify` của Codex gọi một chương trình với payload JSON có `type: "agent-turn-complete"`, `cwd`, `last-assistant-message`. Truyền theo lần chạy bằng `codex -c 'notify=["<agentd>","codex-notify"]'` **[spike S2]**; máy khảo sát không cài Codex nên chưa thử. Nếu người dùng đã có `notify` riêng, `codex-notify` gọi tiếp chương trình đó.
- Đang hỏi: nhận diện mẫu câu hỏi trong đuôi output của PTY (bộ nhận diện của `autoaccept.go`).
- Bắt đầu lượt: lúc app gửi tin nhắn, hoặc PTY có output sau khi nhận Enter.

### Dự phòng chung

Khi không có hook (CLI cũ, hook bị tắt): lượt được coi là xong khi bản ghi cuối trong transcript là tin nhắn của assistant không còn tool đang chờ **và** PTY im ít nhất 3 s. Nhãn hiển thị vẫn là *Needs review* nhưng không phát thông báo hệ điều hành, để tránh báo nhầm.

### Phân phối

`agentd` đẩy sự kiện `turn {id, event, at, lastMessage?}` (cùng kênh với `data`, `exit`, `session` hiện có) → `agents.cjs` cập nhật bản ghi → phát `ws:agents` tới mọi cửa sổ, notch, và trang điện thoại (chỉ đọc). Việc hỏi vòng trạng thái mỗi 1,5 đến 3 s được thay bằng sự kiện đẩy; còn giữ một vòng hỏi chậm 30 s để tự sửa sai lệch.

## 5. Checkpoint

Mục đích: có mốc chính xác cho "Since last review", "Turn n", khôi phục sau Discard, và khôi phục agent đã bỏ. Không dùng transcript để dựng diff.

**Cách chụp** (không đụng index, `HEAD`, nhánh hay working tree của người dùng):

```
idx=$(git rev-parse --git-path index)        # index thật của worktree
cp "$idx" "$TMP"                             # mồi để tận dụng stat cache, chỉ băm file đã đổi
GIT_INDEX_FILE=$TMP git add -A -- . <loại trừ các mẫu isSecret>
tree=$(GIT_INDEX_FILE=$TMP git write-tree)
sha=$(git commit-tree $tree -p HEAD -m "menorah checkpoint <n>")
git update-ref refs/menorah/<agentId>/<n> $sha
```

- Tôn trọng `.gitignore`, nên `node_modules` và `.env` đã sao chép không bị chụp. File bí mật chưa được theo dõi bị loại trừ theo `isSecret`.
- Cha của commit checkpoint là `HEAD` lúc chụp (giống `git stash create`), nên khôi phục được cả phần đã commit lẫn chưa commit.
- Nếu cây trùng với checkpoint trước thì không tạo checkpoint mới.
- Ảnh chụp tạm cho mốc `work` dừng sau `write-tree`: không commit, không ref.
- Ref nằm ngoài `refs/heads` và `refs/remotes`, không hiện trong danh sách nhánh; lệnh push của app dùng refspec tường minh nên không đẩy chúng lên remote.

**Thời điểm chụp**: checkpoint 0 khi tạo agent, sau mỗi `Stop`, lúc Send back (mốc review), trước mỗi Discard (hunk, file, agent).

**Dọn dẹp**: xoá ref khi Archive sau merge; với agent bị Discard, xoá sau 7 ngày (quét lúc mở app). Giữ tối đa 50 checkpoint mỗi agent, bỏ các mốc `turn` cũ nhất trước.

**Chi phí** trên repo lớn **[spike S3]**: nếu quá 500 ms, chỉ chụp ở `Stop` và Send back, còn mốc `work` dùng bộ đệm theo `HEAD` và `git status`.

## 6. Giao thức shell ↔ trang Review

Kiểm tra nguồn và origin của frame như `bindGitFrame` hiện nay.

| Hướng | Message | Nội dung |
|---|---|---|
| shell → trang | `menorah:agent` | Bản ghi agent đang chọn (id, repo, worktree, base, trạng thái, vòng) |
| shell → trang | `menorah:turn` | Agent vừa đổi trạng thái; trang làm mới |
| shell → trang | `menorah:touched` | File agent vừa sửa (cho Follow) |
| shell → trang | `menorah:reveal` | Mở Review tại một file (từ liên kết trong Chat, từ thông báo) |
| shell → trang | `menorah:review-cmd` | `{cmd: 'send-back' \| 'approve'}`: người dùng bấm nút trên header |
| shell → trang | `menorah:bar-cmd` | `{cmd, x}`: bấm một nút của thanh Review trên hàng tab (`scope`, `unified`, `split`, `filter`, `follow`, `refresh`, `keys`); `x` là chỗ mở menu |
| trang → shell | `menorah:bar` | `{scope, split, filter, follow, files, viewed}`: để shell vẽ thanh Review trên hàng tab; chỉ gửi khi URL có `bar=app` |
| trang → shell | `menorah:send` | `{agentId, text}`: gửi tin nhắn Send back qua kênh chat |
| trang → shell | `menorah:review-state` | Số file, số đã xem, số comment nháp, verdict: cập nhật header và sidebar |
| trang → shell | `menorah:agent-archived` | Sau Archive hoặc Discard thành công |
| trang → shell | `menorah:full` | `{on}`: trang HTML đang xem Full size; shell kéo iframe trùm sidebar và Chat |
| trang → shell | `menorah:chat-at` | Cuộn Chat tới tin nhắn tương ứng (dòng "Why") |

Trang tự gọi `/api/git/*` cho mọi dữ liệu git và review. Shell không làm trung gian cho dữ liệu git, và trang không điều khiển PTY. Tin nhắn Send back đi qua shell vì chỉ shell có quyền ghi vào session, giống cách tray terminal dùng tiền tố `gk-term:` hiện nay.

Nút **Send back** và **Approve & merge** hiển thị trên header do shell vẽ, nhưng trang Review mới là nơi xử lý: shell lấy số comment nháp và trạng thái nút từ `menorah:review-state`, và chuyển cú bấm cho trang bằng `menorah:review-cmd`. Hộp xem trước tin nhắn và hộp xác nhận merge do trang mở.

## 7. agentd và backend

- `pty-start` nhận thêm `model`, `permissionMode`, `name`, `hooks`. `agentCommand` (`agentd/session.go:156`) dựng lệnh từ các tham số này thay cho hằng số `claudeFlags`.
- Thêm lệnh con `hook` và `codex-notify`; thêm endpoint `/hook` cạnh `/ctx`, cùng kiểm tra `x-menorah-token`.
- `agents.cjs`: `ws:agent-create`, `ws:agent-list`, `ws:agent-update`, `ws:agent-stop`, `ws:agent-archive`; sự kiện `ws:agents`. Kiểm tra người gửi bằng `fromApp()` như các kênh hiện có.
- PTY của agent do main khởi động (không chờ view canvas gắn vào). `TerminalView` của canvas và tab Terminal chỉ **gắn vào** session đang có; đường `ptyStart` vốn đã hỗ trợ gắn lại.
- Lỗi `cwd` không tồn tại: với agent, `pty-start` trả lỗi thay vì rơi về `$HOME`.

## 8. Bảo mật

| Điểm | Thiết kế |
|---|---|
| Endpoint `/hook` | Chỉ `127.0.0.1`, cần token theo session; payload chỉ dùng làm dữ liệu (văn bản được escape khi hiển thị) |
| Tin nhắn Send back | Nội dung do người dùng viết; đoạn trích code lấy từ diff đã hiển thị |
| Sao chép file môi trường | Chỉ file trong danh sách người dùng đã duyệt, chỉ từ checkout chính sang worktree cùng repo; đích vẫn bị gitignore |
| Checkpoint | Loại trừ file bí mật chưa được theo dõi; ref không bao giờ bị push |
| Thao tác ghi mới | Trừ `agent-wt` và `checkpoint` (chỉ cộng thêm), tất cả qua dry run → xác nhận → `expect` |
| Truy cập từ điện thoại | Không đổi: không tạo agent, không gọi endpoint ghi của git |
| Trang mới | `/review.html` và `/ui/` thêm vào allowlist; POST vẫn cần `X-Dev-Runner` |

## 9. Windows

- So khớp đường dẫn qua một hàm chuẩn hoá dùng chung (`\` → `/`, không phân biệt hoa thường ổ đĩa) ở shell, trang và server.
- Lệnh hook bọc đường dẫn agentd trong dấu nháy kép; không dựa vào shell POSIX.
- Kiểm tra tiến trình khi xoá worktree hiện dùng `lsof`: trên Windows, app dừng session của agent trước rồi thử xoá; nếu thư mục còn bị khoá thì báo lỗi của git.
- Không có notch: dùng toast và thông báo hệ điều hành.
