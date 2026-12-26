# 04. Review: xem file thay đổi và review code sau khi agent xong

Đây là đích đến của toàn bộ thiết kế. Một màn duy nhất thay cho tám bề mặt hiện tại ([01](01-hien-trang.md) mục 5).

## 1. Nguyên tắc

1. **Phạm vi mặc định là toàn bộ việc agent đã làm**: từ base tới trạng thái hiện tại của worktree, gồm cả đã commit, chưa commit và file mới chưa được theo dõi.
2. **Git quyết định có gì thay đổi; transcript chỉ giải thích vì sao.** Sửa qua Bash, formatter, generator đều hiện.
3. **Tiến độ review được nhớ.** File đã xem, comment, vòng review tồn tại qua các lần mở app.
4. **Vòng lặp khép kín trên một màn**: đọc → góp ý → gửi lại → xem phần mới sửa → duyệt → merge → dọn.
5. **Không có bước stage.** Thứ không muốn nhận thì Discard hoặc gửi lại; thứ còn lại được commit khi duyệt.

## 2. Bố cục

```
┌ Fix login redirect   ⎇ feat/…_fix-login-redirect → develop   ● Needs review                     ┐
│ 12 files  +182 −40 · 3 turns · 14 min · $0.82          [ Send back (2) ]  [ Approve & merge ▾ ] │
├─[ Review 12 ]─[ Files ]─[ Terminal ]────────────────────────────────────────────────┬──────────┤
│ Scope: All changes vs develop ▾     Unified | Split     ☐ Hide viewed   5 / 12 viewed│ Chat     │
├──────────────────────┬───────────────────────────────────────────────────────────────┤          │
│ ⌕ Filter files       │ ┌ SUMMARY ─────────────────────────────────────────────────┐ │          │
│                      │ │ Asked: Fix the redirect loop after login when …          │ │          │
│ ▾ src/auth           │ │ Agent: Moved the redirect check into the session guard … │ │          │
│  ☑ M guard.ts  +42 −8│ │ Checks: ✓ pnpm test auth (41 passed)   ✗ pnpm lint       │ │          │
│  ☐ M login.ts ●+31 −9│ │ ⚠ 1 file deleted · lockfile changed · develop +3 commits │ │          │
│  ☐ A session.ts  +58 │ └──────────────────────────────────────────────────────────┘ │          │
│ ▾ src/routes         │ ┌ ☐ Viewed  src/auth/login.ts   M  +31 −9   💬 2   ⋯ ───────┐ │          │
│  ☐ M index.ts  +6 −2 │ │ Why: "The loop came from reading the cookie before …"    │ │          │
│ ▾ test               │ │ @@ -38,7 +38,12 @@ export async function login(           │ │          │
│  ☐ A auth.test.ts +44│ │  38  38    const session = await create(user)            │ │          │
│  ☐ D old.test.ts  −21│ │  39      − localStorage.setItem('token', session.token)  │ │          │
│                      │ │      39  + setSessionCookie(res, session)                │ │          │
│ pnpm-lock.yaml (gập) │ │  ┌ You · draft ─────────────────────────────────────┐    │ │          │
│                      │ │  │ Cookie cần httpOnly và sameSite=lax              │    │ │          │
│                      │ │  └──────────────────────────────────────────────────┘    │ │          │
└──────────────────────┴───────────────────────────────────────────────────────────────┴──────────┘
```

Ba vùng: **danh sách file** (trái), **luồng diff** (giữa, cuộn liên tục, mở đầu bằng thẻ Summary), **Chat** (phải, ẩn được).

## 3. Thẻ Summary

Trả lời nhanh "agent đã làm gì và mình cần để ý gì" trước khi đọc dòng diff nào.

| Dòng | Nguồn | Hiển thị |
|---|---|---|
| **Asked** | prompt đầu tiên; từ vòng 2 là góp ý đã gửi | 2 dòng, bấm để mở rộng |
| **Agent** | tin nhắn cuối của agent ở lượt gần nhất (`last_assistant_message` của hook Stop) | Markdown, 6 dòng, bấm để mở rộng |
| **Checks** | (a) các lệnh test, build, lint agent đã chạy trong lượt cuối, lấy từ bước Bash trong transcript cùng kết quả; (b) Check command của repo nếu đã cấu hình | ✓ hoặc ✗ kèm tên lệnh; bấm để xem output |
| **Flags** | tính từ git | xem bảng dưới |
| **Số liệu** | git và AI Hub | file, `+/−`, số lượt, thời gian, chi phí |

Flags (mỗi cờ bấm được để lọc danh sách file):

| Cờ | Điều kiện |
|---|---|
| Files deleted | có file bị xoá |
| Dependencies changed | manifest hoặc lockfile thay đổi |
| Large change | một file đổi quá 400 dòng |
| Binary / generated | file nhị phân, hoặc file sinh tự động (lockfile, `dist/`, snapshot); các file này gập mặc định |
| Outside the worktree | agent đã ghi file ngoài worktree (từ transcript, qua `abs-info`); liệt kê riêng vì git của worktree không thấy |
| Secrets touched | file khớp `isSecret` thay đổi; không hiện nội dung |
| Base moved | base có commit mới kể từ lúc tạo nhánh |
| Conflicts with base | merge thử báo xung đột ([05](05-kien-truc.md) mục 3) |
| Shares a checkout | agent không có worktree riêng và có agent khác cùng thư mục |

## 4. Phạm vi (Scope)

Một bộ chọn duy nhất thay cho All changes / Latest / timeline / session pane / commit pane:

| Scope | So sánh | Dùng khi |
|---|---|---|
| **All changes vs `<base>`** (mặc định vòng 1) | merge-base(base, HEAD) → hiện tại | Review lần đầu |
| **Since last review** (mặc định từ vòng 2) | checkpoint lúc Send back → hiện tại | Xem agent đã sửa gì theo góp ý |
| **Uncommitted only** | HEAD → hiện tại | Agent đã commit một phần |
| **Turn n: "…"** | checkpoint n−1 → checkpoint n | Xem một lượt cụ thể |
| **Commit `abc123`** | cha → commit | Xem một commit của agent |

- "Hiện tại" luôn là ảnh chụp working tree, gồm cả file chưa được theo dõi.
- Đổi scope chỉ đổi phạm vi so sánh. Viewed và comment gắn với file và dòng nên vẫn hiện đúng chỗ.
- Bấm vào tên base ở header để so với nhánh khác (ví dụ `main` thay cho `develop`).
- Danh sách Turn và Commit nằm trong cùng menu, mới nhất lên đầu, mỗi lượt kèm một dòng tóm tắt.

## 5. Danh sách file

- Dạng cây theo thư mục (mặc định) hoặc danh sách phẳng. Thư mục chỉ có một con được gộp dòng.
- Mỗi file: ô **Viewed**, chữ trạng thái (A, M, D, R), tên, `+/−`, số comment, chấm ● nếu file **thay đổi kể từ lần review trước**.
- Ô lọc theo tên. Bộ lọc nhanh: *Unviewed*, *Changed since last review*, *Has comments*, và các cờ ở Summary.
- Bấm file: luồng diff cuộn tới thẻ của file đó. Cuộn luồng diff: file đang xem được tô sáng trong danh sách.
- File sinh tự động và lockfile xếp cuối, gập sẵn.
- Thanh tiến độ "5 / 12 viewed" ở đầu.

**Viewed** hoạt động như GitHub: đánh dấu thì thẻ gập lại. App nhớ hash nội dung lúc đánh dấu; nếu agent sửa file sau đó, dấu tự bỏ và file hiện chấm ●.

## 6. Diff

Mỗi file là một thẻ gập được trong luồng cuộn.

**Đầu thẻ**: Viewed · đường dẫn (bấm để mở ở tab Files) · trạng thái · `+/−` · số comment · menu ⋯ (Edit file, Discard file, Copy path, Open terminal here, File history).

**Dòng "Why"**: câu agent giải thích về file này, lấy từ transcript (`tlWhy` hiện có). Có thì hiện, không có thì bỏ qua. Bấm để nhảy tới đoạn đó trong Chat.

**Nội dung diff**, nâng cấp từ `gkDiffHtml`:

| Tính năng | Mô tả |
|---|---|
| Unified / Split | Nút đổi ở thanh trên, nhớ theo người dùng |
| Tô màu cú pháp | Dùng bộ tô màu sẵn có của trang (`exHl`) cho cả hai phía |
| Diff mức từ | Trong cặp dòng xoá và thêm, tô đậm phần thực sự khác |
| Mở rộng ngữ cảnh | Nút ↕ giữa các hunk để xem thêm 20 dòng hoặc cả đoạn |
| Chuyển chỗ và đổi tên | File đổi tên hiện "old → new"; chỉ đổi tên không đổi nội dung thì gập |
| File lớn | Trên 400 KB diff hoặc 2.000 dòng: gập, nút "Load diff" |
| Nhị phân | Ảnh hiện trước và sau cạnh nhau; loại khác chỉ hiện kích thước |
| File bí mật | Chỉ hiện "changed", không hiện nội dung |

**Thao tác trên hunk** (hiện khi rê chuột hoặc khi hunk được chọn bằng phím):

- **Comment**: bấm dấu `+` ở lề của một dòng, kéo để chọn nhiều dòng.
- **Discard hunk**: trả đoạn đó về như base. Qua xác nhận; khôi phục được từ checkpoint gần nhất.
- **Edit**: mở file trong editor Monaco tại đúng dòng (trong tab Files) để tự sửa. Lưu xong, diff cập nhật.

**Hiệu năng**: chỉ dựng thẻ ở gần vùng nhìn thấy; tải diff theo file, 6 yêu cầu song song (như hiện nay); bỏ giới hạn cứng 60 file, thay bằng tải dần khi cuộn.

**Khi agent đang chạy**: tab Review vẫn dùng được và tự làm mới. Nút **Follow** (mắt) cuộn tới file agent vừa sửa. Comment tạo lúc này là bản nháp, chờ gửi.

## 7. Comment và Send back

### Viết comment

- Comment gắn với file, phía (cũ hoặc mới), khoảng dòng, và lưu kèm đoạn code được trích để định vị lại khi file thay đổi.
- Trạng thái: **draft** → **sent** (vòng n) → **resolved** hoặc **outdated**.
- Có ô **General feedback** cho góp ý không gắn với dòng nào.
- Trên mỗi comment có nút nhanh **Fix it myself** (mở editor tại dòng đó) và **Delete**.

### Gửi lại cho agent

Nút **Send back (n)** hiện số comment nháp. Bấm để mở bản xem trước tin nhắn, sửa được trước khi gửi:

```
Review feedback, round 2. Please address each item, then summarize what you changed.

1. src/auth/login.ts:39-41
   > setSessionCookie(res, session)
   Cookie cần httpOnly và sameSite=lax.

2. test/auth.test.ts:12
   > it('redirects after login', …
   Thêm case token hết hạn.

General:
- pnpm lint đang fail, sửa luôn.

☑ Include failing check output (pnpm lint, 14 lines)
                                              [ Cancel ]  [ Send  ⌘↵ ]
```

Khi gửi:

1. Tin nhắn đi qua kênh chat hiện có (dán vào CLI). Session đã dừng thì tự resume trước, kể cả bước `/compact` khi cache nguội như hiện nay.
2. App lưu một checkpoint làm mốc "last review" và tăng số vòng.
3. Comment chuyển sang **sent**; agent chuyển sang *Working · round 2*.

Định dạng là văn bản thường nên dùng được cho cả Claude Code và Codex.

### Khi agent xong vòng sửa

- Agent trở lại *Needs review*; scope mặc định là **Since last review**.
- Thẻ Summary có thêm khối **Round 1 feedback**: danh sách comment đã gửi, mỗi mục có trạng thái.
  - Dòng được comment đã thay đổi → đánh dấu *outdated*, kèm liên kết tới diff mới ở đúng chỗ.
  - Dòng chưa đổi → *still open*, nổi bật.
  - Mỗi mục có **Resolve** và **Send again**.
- Các file không đổi từ lần trước giữ dấu Viewed, nên chỉ phải đọc phần mới.

## 8. Nhận kết quả

Nút chính **Approve & merge ▾**. Lựa chọn được nhớ theo repo.

| Lựa chọn | Việc thực hiện | Điều kiện |
|---|---|---|
| **Merge into `<base>`** | Commit phần chưa commit → merge nhánh vào base (`--no-ff`) trong worktree đang giữ base | Base đang được checkout sạch ở một worktree (ràng buộc hiện có của `ship`) |
| **Push & open pull request** | Commit → `git push -u` → mở trang so sánh của GitHub, GitLab hoặc Bitbucket trên trình duyệt | Repo có remote |
| **Commit only** | Commit, giữ nhánh và worktree | luôn có |
| **Approve, merge later** | Chỉ đánh dấu *Ready to merge* | luôn có |

Hộp thoại (mở rộng `gkShipDialog`) gồm:

- **Commit message** điền sẵn từ `gkGenerate`, có tham khảo tóm tắt của agent. Sửa được.
- **Danh sách lệnh sẽ chạy**, như mọi thao tác ghi hiện nay.
- Cảnh báo nếu còn file chưa Viewed hoặc comment *still open* (không chặn).
- ☑ **Archive agent after merging**: dừng session, xoá worktree, xoá nhánh đã merge. Bật mặc định cho Merge, tắt cho Push & PR.

Trước khi merge:

- Nếu **Base moved**, header có nút **Update from `<base>`** (merge base vào nhánh của agent, chạy trong worktree của agent).
- Nếu **Conflicts with base**, có hai lựa chọn: **Ask agent to resolve** (gửi tin nhắn soạn sẵn) hoặc **Resolve myself** (mở Git view tại worktree đó, dùng luồng Continue / Abort hiện có).
- Gitflow guard giữ nguyên: không merge thẳng vào `main`, `master`, `staging`, `prod` trong repo có `develop`; khi đó chỉ còn Push & PR.

Từ chối toàn bộ: ⋯ → **Discard agent…** ([03](03-tao-agent-va-worktree.md) mục 6).

## 8b. AI review

Nút **AI review** trên thanh công cụ (phím `A`) gửi diff của scope hiện tại cho Claude
(`POST /api/git/review-advise`, `advise.rs`). Thẻ kết quả đứng ngay dưới thẻ Summary:

- Tổng quan ngắn, tối đa 3 điểm "Done well", tối đa 6 gợi ý. Mỗi gợi ý: impact (high/medium/low),
  tiêu đề, pattern, loại (design pattern / refactoring / maintainability / extensibility / smell /
  testing), effort, danh sách file (bấm để nhảy tới file), lý do; **How** mở các bước và đoạn code mẫu.
- **Ask agent** gửi gợi ý cho agent qua hộp thoại xem trước, giống Send back nhưng không ghi vào
  vòng review. **Copy** sao chép cùng văn bản đó. **Hide** ẩn một gợi ý; **Close** ẩn cả thẻ.
- Kết quả giữ theo cặp mark (from|to). Đổi scope rồi quay lại vẫn còn; khi working tree đã đổi,
  thẻ hiện dòng "The changes moved on since this review" và nút **Review again**.
- File bí mật chỉ được nêu tên; file nhị phân, generated, submodule bị bỏ qua. Vượt giới hạn kích
  thước thì toast nói Claude đọc được bao nhiêu file và footer liệt kê các file bị bỏ.
- Thanh công cụ của app (`bar=app`) nhận `ai: 'busy' | 'done' | ''` trong `menorah:bar` để hiện
  "Reviewing…" hoặc sáng nút.

## 9. Bàn phím

| Phím | Tác dụng |
|---|---|
| `J` / `K` | File sau / trước |
| `N` / `P` | Hunk sau / trước |
| `V` | Đánh dấu Viewed và sang file sau |
| `C` | Comment vào hunk đang chọn |
| `E` | Sửa file tại hunk đang chọn |
| `X` | Gập hoặc mở thẻ file |
| `S` | Đổi Unified / Split |
| `F` | Focus review (ẩn sidebar và Chat) |
| `/` | Lọc file |
| `⌘↵` | Send back |
| `⇧⌘↵` | Approve & merge |
| `[` / `]` | Agent trước / sau trong nhóm Needs you |
| `⌘J` | Ẩn hoặc hiện Chat |
| `?` | Bảng phím tắt |

Phím đơn chỉ có tác dụng khi con trỏ không nằm trong ô nhập. `[` và `]` cho phép review liên tiếp nhiều agent mà không quay về sidebar.

## 10. Trạng thái rỗng và trường hợp biên

| Tình huống | Hiển thị |
|---|---|
| Agent xong nhưng không đổi file nào | "No changes. The agent answered without editing files." Nhãn *Idle*, tab mặc định là Chat |
| Agent đã commit hết | Scope mặc định vẫn hiện đủ (so với base); dòng phụ "3 commits, nothing uncommitted" |
| Worktree bị xoá ngoài app | "Worktree missing", chỉ còn Chat và nút Archive |
| Base bị xoá | So với `base.sha` đã ghi lúc tạo; gợi ý chọn base khác |
| Hơn 300 file thay đổi | Danh sách file tải đủ; diff tải dần; Summary gợi ý lọc theo thư mục |
| Agent không worktree | Scope mặc định là "Uncommitted only" so với `HEAD` lúc tạo; có cờ *Shares a checkout* nếu trùng |
| Người dùng tự sửa trong lúc review | Hiện trong diff như mọi thay đổi khác; không cần phân biệt tác giả |
| Agent đang chạy lại (vòng 2) trong khi đang đọc | Banner "Agent is working · showing live changes"; Viewed tự bỏ ở file vừa bị sửa |

## 11. Những thứ được gộp hoặc bỏ

| Hôm nay | Sau thiết kế lại |
|---|---|
| Tab Review (All changes / Latest) trong IDE mode | Tab Review của agent, scope "All changes" / "Turn n" |
| Timeline (Now, lượt, commit) | Menu Scope |
| Session pane (bấm vào agent) | Chính là màn Review |
| Lịch sử file "3 turns" | ⋯ → File history trên thẻ file |
| Tab WIP diff, overlay diff ở Graph | Giữ trong Git view cho việc git thủ công |
| Bước tool có diff trong Chat | Giữ; thêm liên kết "Open in Review" nhảy tới đúng file |
| Stage / Unstage trong Review | Bỏ khỏi Review (còn ở Git view) |
| "Commit & merge into develop" ở menu chuột phải | Approve & merge trên header; đích là base của agent |
