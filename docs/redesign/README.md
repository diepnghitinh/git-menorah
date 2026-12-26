# GitMenorah 2.0: thiết kế lại quanh "giao việc cho agent → review → nhận kết quả"

Trạng thái: **bản thiết kế, chưa code**. Khảo sát code tại HEAD `5b23f0a` (v1.1.0).

## Mục tiêu

1. **Tạo agent là tự có worktree.** Gõ việc cần làm, bấm Start. App tự tạo nhánh và worktree, chuẩn bị môi trường, mở agent trong đó và gửi prompt.
2. **Review dễ sau khi agent xong.** Biết ngay agent nào đã xong, mở ra thấy toàn bộ file đã đổi, đọc diff nhanh, góp ý theo dòng, gửi lại cho agent hoặc nhận kết quả (commit, merge, PR), tất cả trên một màn.

## Ý tưởng lõi

| Hôm nay | Sau khi thiết kế lại |
|---|---|
| Agent là một node terminal trên canvas, `cwd` do canvas quyết định | **Agent** là bản ghi hạng nhất: prompt, CLI, worktree, nhánh, base, trạng thái review |
| Tạo worktree và tạo agent là hai thao tác rời nhau | Một thao tác: **New agent** tạo cả hai |
| Trạng thái chỉ có running / idle / stopped, đoán từ output terminal | Trạng thái thật từ hook: Working, Needs input, **Needs review**, Ready to merge, Merged |
| 8 màn hiển thị thay đổi, hai nguồn dữ liệu lệch nhau (git và transcript) | **Một màn Review**, nguồn sự thật là git so với base; transcript chỉ để chú thích |
| Không có "đã xem", không comment theo dòng, không gửi lại | Viewed theo file, comment theo dòng, **Send back** thành vòng review có đánh số |
| Merge và dọn worktree nằm ở menu chuột phải trong Graph | **Approve & merge** và Archive ngay trên màn Review |

## Hành trình mới

```
 ⌘T  New agent            tự động                  agent làm việc           Stop hook
 gõ prompt ──────► worktree + nhánh + setup ────► Working ───────────────► Needs review
                                                     ▲                         │
                                                     │ Send back (comment)     ▼
                                                     └──────────────────── Review ──► Approve & merge ──► Archive
```

## Nguyên tắc thiết kế

1. **Một agent, một worktree, một nhánh.** Nhờ đó mọi thay đổi trong worktree đều thuộc về agent đó, không cần đoán tác giả.
2. **Git là sự thật.** Tập file thay đổi và nội dung diff luôn lấy từ git (base → hiện tại). Sửa bằng Bash, formatter hay commit của agent đều hiện đủ.
3. **Một nơi cho mỗi việc.** Review ở một màn. Cùng một diff không xuất hiện dưới nhiều tên.
4. **Chú ý có hàng đợi.** Thứ cần bạn (hỏi quyền, cần review, lỗi) nổi lên đầu danh sách và đi kèm thông báo; bấm thông báo là tới đúng chỗ cần xử lý.
5. **Thêm thì tự động, xoá thì hỏi.** Tạo worktree là thao tác cộng thêm nên chạy ngay (có ghi lịch sử lệnh). Merge, discard, xoá worktree vẫn qua hộp "xem lệnh trước khi chạy" như hiện nay.
6. **Bàn phím trước.** Review hết một agent không cần chuột.
7. **Giữ local-first và các lớp bảo vệ hiện có** (token, allowlist, gitflow guard, không đụng file bí mật).

## Bộ tài liệu

| File | Nội dung |
|---|---|
| [01-hien-trang.md](01-hien-trang.md) | Hiện trạng và các điểm nghẽn, có dẫn chiếu code |
| [02-mo-hinh-va-trang-thai.md](02-mo-hinh-va-trang-thai.md) | Mô hình Agent, trạng thái, bố cục ứng dụng mới |
| [03-tao-agent-va-worktree.md](03-tao-agent-va-worktree.md) | Luồng New agent, tự tạo worktree, setup môi trường |
| [04-review.md](04-review.md) | Màn Review: file thay đổi, diff, comment, Send back, Approve & merge |
| [05-kien-truc.md](05-kien-truc.md) | Thay đổi kỹ thuật: lưu trữ, API, hook, checkpoint, bảo mật |
| [06-lo-trinh.md](06-lo-trinh.md) | Các giai đoạn, spike cần làm trước, tiêu chí nghiệm thu, rủi ro |
| [mockup.html](mockup.html) | Mockup tĩnh: màn Agents ở tab Review và ba hộp thoại New agent, Send back, Approve & merge (mở bằng trình duyệt, sáng và tối) |

## Chỉ số thành công

| Hành trình | Hôm nay | Mục tiêu |
|---|---|---|
| Giao một việc mới cho agent trong worktree riêng | Tạo worktree (hộp thoại + xác nhận), sang Agents, bấm +, chuyển canvas, gõ prompt | `⌘T`, gõ prompt, `⌘↵` |
| Từ lúc agent xong tới lúc thấy diff | Không có tín hiệu khi app đang mở; notch dẫn về canvas | 1 click từ thông báo hoặc sidebar |
| Xem hết thay đổi của agent | Tuỳ agent đã commit hay chưa, phải ghép nhiều màn | Luôn đủ ở một màn, kể cả sửa qua Bash và đã commit |
| Góp ý và yêu cầu sửa | Gõ lại bằng lời trong chat | Comment tại dòng, Send back một lần |
| Nhận kết quả và dọn dẹp | Rời Review, sang Graph, chuột phải worktree | Nút Approve & merge trên màn Review |

## Phạm vi

**Giữ nguyên:** AI Hub và Inference Router, Plugins, Accounts, Remote access, giới hạn tài nguyên, `menorah-context`, Git client (Graph và Files), đường ống ghi an toàn `dry run → xác nhận → expect`.

**Thay đổi:** thêm view **Agents** làm màn chính; canvas thành một cách nhìn khác lên cùng danh sách agent; IDE mode trong tab Project giải thể, các phần của nó (explorer, editor, chat, review) chuyển vào workspace của agent.

**Ngoài phạm vi đợt này:** một agent làm việc trên nhiều repo, chạy song song nhiều biến thể của cùng một prompt, tạo PR qua API (đợt đầu chỉ mở trang so sánh trên trình duyệt), review trên điện thoại.

## Quyết định còn mở

Mỗi mục có đề xuất; tài liệu được viết theo phương án đề xuất.

| # | Câu hỏi | Đề xuất | Phương án khác |
|---|---|---|---|
| 1 | Canvas có còn không? | **Giữ làm view phụ.** Wire, note và `menorah-context` vẫn có giá trị; agent không còn phụ thuộc node | Bỏ hẳn canvas để gọn sản phẩm |
| 2 | Worktree đặt ở đâu? | **`.worktrees/<slug>` trong repo** như hiện nay (đã có exclude, kiểm tra xoá, khớp đường dẫn) | Thư mục ngoài repo, ví dụ `~/.gitmenorah/worktrees/<repo>/<slug>` |
| 3 | Cách nhận kết quả mặc định? | **Merge vào base tại máy** nếu base đang được checkout ở một worktree; nếu không thì Push & mở PR. Nhớ lựa chọn theo repo | Luôn Push & PR |
| 4 | Stage / unstage trong Review? | **Bỏ.** Review dùng Viewed và Discard; commit lấy mọi thứ còn lại. Ai cần stage từng phần thì sang Git view | Giữ nút Stage trên từng file |
| 5 | Tên đối tượng trong UI | **Agent** | Task |
| 6 | Bộ vẽ diff | **Mở rộng bộ vẽ HTML hiện có** (`gkDiffHtml`), Monaco chỉ dùng khi sửa file | Monaco diff editor cho mọi diff |
