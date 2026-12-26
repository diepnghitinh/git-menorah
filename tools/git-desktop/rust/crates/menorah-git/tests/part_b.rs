//! Phần thêm của bản thiết kế lại: worktree của agent, checkpoint, mốc so sánh, bản ghi review,
//! merge thử, `ship` với `into`, `discard-hunk`, `archive-agent` / `restore-agent`.

mod common;

use common::*;
use serde_json::{json, Value};

fn paths(changes: &Value) -> Vec<String> {
    changes["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap().to_string()).collect()
}

fn file<'a>(changes: &'a Value, path: &str) -> &'a Value {
    changes["files"].as_array().unwrap().iter().find(|f| f["path"] == json!(path)).unwrap_or_else(|| panic!("{path} not in {changes}"))
}

/// Mọi thứ một checkpoint không được đụng: HEAD, nhánh, index thật, trạng thái working tree.
fn fingerprint(cwd: &str) -> (String, String, String, String, Vec<u8>) {
    let status = git(cwd, &["status", "--porcelain=v1", "--untracked-files=all"]);
    let index = std::fs::read(git(cwd, &["rev-parse", "--path-format=absolute", "--git-path", "index"])).unwrap();
    (git(cwd, &["rev-parse", "HEAD"]), git(cwd, &["for-each-ref", "refs/heads", "refs/tags", "refs/remotes"]), status, git(cwd, &["ls-files", "-s"]), index)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_wt_creates_branch_worktree_and_record() {
    let f = fx(true).await;
    write(&f.dir, ".env.local", "TOKEN=1\n");
    f.post("/api/git/settings", json!({ "repo": f.id, "settings": { "copyFiles": [".env.local", "missing.env"] } })).await;
    let develop = git(&f.dir, &["rev-parse", "develop"]);

    // Đúng dạng app desktop gửi: repo là đường dẫn, kèm `path`, không dryRun / expect.
    let r = f
        .post("/api/git/run", json!({ "op": "agent-wt", "repo": f.dir, "path": f.dir, "base": "develop", "kind": "feat", "slug": "fix-login", "prompt": "Fix the login redirect", "agentId": "agent-k3x9-0a1b2c" }))
        .await;
    assert_eq!(r["wt"], json!(".worktrees/fix-login"));
    let cwd = r["cwd"].as_str().unwrap().to_string();
    assert_eq!(cwd, format!("{}/.worktrees/fix-login", f.dir));
    assert!(exists(&cwd, "src/a.txt"));
    let branch = r["branch"].as_str().unwrap();
    let (kind, rest) = branch.split_once('/').unwrap();
    assert_eq!(kind, "feat");
    let (stamp, slug) = rest.split_once('_').unwrap();
    assert_eq!(slug, "fix-login");
    assert!(stamp.len() == 16 && stamp.split('-').count() == 5 && stamp.split('-').all(|p| p.bytes().all(|b| b.is_ascii_digit())), "{branch}");
    assert_eq!(r["base"], json!({ "branch": "develop", "sha": develop }));
    let setup: Vec<&str> = r["setup"].as_array().unwrap().iter().map(|x| x.as_str().expect("setup lines are strings")).collect();
    assert_eq!(setup[0], format!("Created worktree .worktrees/fix-login from develop @ {}", &develop[..7]));
    assert!(setup.contains(&"Copied .env.local"), "{setup:?} {}", r["warn"]);
    assert_eq!(read(&cwd, ".env.local"), "TOKEN=1\n");
    assert_eq!(r["agentId"], json!("agent-k3x9-0a1b2c"));
    assert_eq!(r["key"], json!("fix-login"));

    assert_eq!(git(&cwd, &["rev-parse", "--abbrev-ref", "HEAD"]), branch);
    assert_eq!(git(&cwd, &["rev-parse", "HEAD"]), develop);
    assert_eq!(git(&f.dir, &["rev-parse", "refs/menorah/agent-k3x9-0a1b2c/0"]), develop);
    assert!(read(&f.dir, ".git/info/exclude").lines().any(|l| l.trim() == ".worktrees" || l.trim() == ".worktrees/" || l.trim() == "/.worktrees"), "{}", read(&f.dir, ".git/info/exclude"));
    assert_eq!(git(&f.dir, &["status", "--porcelain"]), "", "the main checkout stays clean");
    // Nhánh mới không theo dõi base (không push nhầm lên develop).
    assert!(!git_try(&cwd, &["rev-parse", "--abbrev-ref", "@{upstream}"]).0);

    let rec: Value = serde_json::from_str(&read(&f.dir, ".git/menorah/review/fix-login.json")).unwrap();
    assert_eq!(rec["agentId"], json!("agent-k3x9-0a1b2c"));
    assert_eq!(rec["base"], json!({ "branch": "develop", "sha": develop }));
    assert_eq!(rec["checkpoints"][0]["n"], json!(0));
    assert_eq!(rec["checkpoints"][0]["sha"], json!(develop));
    assert_eq!(rec["wt"], json!(".worktrees/fix-login"));

    let h = f.get("/api/git/history").await;
    assert_eq!(h[0]["title"], json!("Create agent worktree fix-login"));
    assert_eq!(h[0]["ok"], json!(true));
    assert!(h[0]["steps"][0]["cmd"].as_str().unwrap().starts_with("git worktree add .worktrees/fix-login -b feat/"));
    assert_eq!(f.get(&format!("/api/git/progress?repo={}", f.id)).await, json!({ "running": null }), "the repo lock is released");

    // Trùng slug → thêm -2; agentId đã dùng thì từ chối; không gửi agentId thì server tự đặt.
    let again = f.agent("fix-login", "develop", None).await;
    assert_eq!(again["wt"], json!(".worktrees/fix-login-2"));
    assert_eq!(again["agentId"], json!("@fix-login-2"));
    assert!(again["branch"].as_str().unwrap().ends_with("_fix-login-2"));
    let e = f.post_err("/api/git/run", json!({ "op": "agent-wt", "repo": f.id, "slug": "third", "agentId": "agent-k3x9-0a1b2c" })).await;
    assert_eq!(e.message, "Agent id agent-k3x9-0a1b2c is already in use in this repository.");
    assert!(!exists(&f.dir, ".worktrees/third"));

    // Bảng lỗi của 03: base không có, slug sai, repo ngoài danh sách — không tạo gì.
    let e = f.post_err("/api/git/run", json!({ "op": "agent-wt", "repo": f.id, "slug": "x", "base": "nope" })).await;
    assert_eq!((e.status, e.message.as_str()), (400, "Branch nope not found — fetch and try again."));
    let e = f.post_err("/api/git/run", json!({ "op": "agent-wt", "repo": f.id, "slug": "../x", "base": "develop" })).await;
    assert_eq!(e.message, "Short name may only contain letters, digits, . _ - and must not start with . or -.");
    let outside = f.root.to_string_lossy().to_string();
    let e = f.post_err("/api/git/run", json!({ "op": "agent-wt", "repo": outside, "path": outside, "slug": "x" })).await;
    assert_eq!(e.message, "Repository not found — click Refresh.");
    assert!(!exists(&f.dir, ".worktrees/x"));

    // Slug rút từ prompt (bỏ dấu), base mặc định, loại hotfix.
    let auto = f.post("/api/git/run", json!({ "op": "agent-wt", "repo": f.id, "kind": "hotfix", "prompt": "Sửa lỗi đăng nhập\nchi tiết" })).await;
    assert_eq!(auto["wt"], json!(".worktrees/sua-loi-dang-nhap"));
    assert!(auto["branch"].as_str().unwrap().starts_with("hotfix/"));
    assert_eq!(auto["base"]["branch"], json!("develop"));

    // Trang nhìn thấy worktree mới qua detail.
    let d = f.get(&format!("/api/git/detail?{}", f.q(".worktrees/fix-login"))).await;
    assert_eq!(d["status"]["branch"], json!(branch));
    assert_eq!(d["worktrees"].as_array().unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkpoint_snapshots_without_touching_the_checkout() {
    let f = fx(true).await;
    let a = f.agent("cp", "develop", Some("agent-cp-000001")).await;
    let (wt, cwd) = (a["wt"].as_str().unwrap(), a["cwd"].as_str().unwrap().to_string());
    let base = git(&cwd, &["rev-parse", "HEAD"]);

    // Chưa đổi gì: không tạo checkpoint.
    let none = f.post("/api/git/checkpoint", json!({ "repo": f.id, "wt": wt, "kind": "turn" })).await;
    assert_eq!((none["changed"].clone(), none["n"].clone(), none["sha"].clone()), (json!(false), json!(0), json!(base)));

    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO\n"));
    write(&cwd, "src/new.txt", "brand new\n");
    write(&cwd, "staged.txt", "staged\n");
    git(&cwd, &["add", "staged.txt"]);
    write(&cwd, "id_rsa", "PRIVATE\n");
    write(&cwd, "keys/server.pem", "CERT\n");
    let before = fingerprint(&cwd);
    let main_before = fingerprint(&f.dir);

    // Đúng dạng app desktop gửi: repo là đường dẫn, kèm path + agentId.
    let cp = f
        .post("/api/git/checkpoint", json!({ "repo": f.dir, "path": f.dir, "wt": wt, "agentId": "agent-cp-000001", "kind": "turn", "summary": "Turn 1" }))
        .await;
    assert_eq!(cp["changed"], json!(true));
    assert_eq!(cp["n"], json!(1));
    assert_eq!(cp["ref"], json!("refs/menorah/agent-cp-000001/1"));
    let sha = cp["sha"].as_str().unwrap();
    assert_eq!(git(&f.dir, &["rev-parse", "refs/menorah/agent-cp-000001/1"]), sha);
    assert_eq!(git(&f.dir, &["rev-parse", &format!("{sha}^1")]), base, "the checkpoint commit hangs off HEAD");

    assert!(fingerprint(&cwd) == before, "HEAD, branches, index and working tree of the worktree are untouched");
    assert!(fingerprint(&f.dir) == main_before, "the main checkout is untouched");

    let tree = git(&f.dir, &["ls-tree", "-r", "--name-only", sha]);
    let names: Vec<&str> = tree.lines().collect();
    assert!(names.contains(&"src/new.txt") && names.contains(&"staged.txt") && names.contains(&"src/a.txt"), "{names:?}");
    assert!(!names.contains(&"id_rsa") && !names.contains(&"keys/server.pem"), "untracked secret files stay out: {names:?}");
    assert!(!names.iter().any(|n| n.starts_with(".env")), "ignored files stay out: {names:?}");
    assert_eq!(git(&f.dir, &["show", &format!("{sha}:src/a.txt")]).lines().nth(1), Some("TWO"));
    let skipped: Vec<&str> = cp["skipped"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(skipped.contains(&"id_rsa") && skipped.contains(&"keys/server.pem"), "{skipped:?}");

    // Cây giống hệt checkpoint trước → bỏ qua.
    let same = f.post("/api/git/checkpoint", json!({ "repo": f.id, "wt": wt, "kind": "turn", "summary": "Turn 2" })).await;
    assert_eq!((same["changed"].clone(), same["n"].clone(), same["sha"].clone()), (json!(false), json!(1), json!(sha)));
    assert!(!git_try(&f.dir, &["rev-parse", "-q", "--verify", "refs/menorah/agent-cp-000001/2"]).0);

    write(&cwd, "src/new.txt", "brand new\nline two\n");
    let cp2 = f.post("/api/git/checkpoint", json!({ "repo": f.id, "wt": wt })).await;
    assert_eq!((cp2["changed"].clone(), cp2["n"].clone(), cp2["kind"].clone()), (json!(true), json!(2), json!("turn")));

    let rec = f.get(&format!("/api/git/review?{}", f.q(wt))).await;
    let cps = rec["review"]["checkpoints"].as_array().unwrap();
    assert_eq!(cps.iter().map(|c| c["n"].as_i64().unwrap()).collect::<Vec<_>>(), vec![0, 1, 2]);
    assert_eq!(cps[1]["summary"], json!("Turn 1"));
    assert_eq!(cps[1]["kind"], json!("turn"));

    // Checkout chính (agent không có worktree, app gửi wt: null) cũng chụp được.
    write(&f.dir, "README.md", "# changed\n");
    let main_fp = fingerprint(&f.dir);
    let m = f.post("/api/git/checkpoint", json!({ "repo": f.id, "path": f.dir, "wt": null, "agentId": "agent-main-000001", "kind": "turn", "summary": "" })).await;
    assert_eq!(m["changed"], json!(true));
    assert_eq!(m["ref"], json!("refs/menorah/@main/1"));
    assert!(fingerprint(&f.dir) == main_fp);

    let e = f.post_err("/api/git/checkpoint", json!({ "repo": f.id, "wt": wt, "kind": "bogus" })).await;
    assert_eq!(e.status, 400);
    // Ref checkpoint không lọt vào danh sách nhánh.
    assert!(!git(&f.dir, &["branch", "-a"]).contains("menorah"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_and_diff_between_marks() {
    let f = fx(true).await;
    let a = f.agent("marks", "develop", None).await;
    let (wt, cwd) = (a["wt"].as_str().unwrap(), a["cwd"].as_str().unwrap().to_string());
    let base = git(&cwd, &["rev-parse", "HEAD"]);

    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO\n"));
    git(&cwd, &["mv", "README.md", "docs.md"]);
    git(&cwd, &["commit", "-q", "-am", "agent commit"]);
    let head = git(&cwd, &["rev-parse", "HEAD"]);
    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO\n").replace("nineteen\n", "19\n"));
    write(&cwd, "pnpm-lock.yaml", "lock\n");
    write(&cwd, "img.bin", "\u{0}\u{1}\u{2}binary\u{0}");
    write(&cwd, "id_rsa", "PRIVATE\n");
    let refs_before = git(&f.dir, &["for-each-ref"]);
    let fp = fingerprint(&cwd);

    // Mặc định: base → work (gồm commit của agent + thay đổi chưa commit + tệp chưa theo dõi).
    let all = f.get(&format!("/api/git/changes?{}", f.q(wt))).await;
    assert_eq!(all["from"], json!({ "mark": "base", "sha": base }));
    assert_eq!(all["to"]["mark"], json!("work"));
    let mut got = paths(&all);
    got.sort();
    assert_eq!(got, vec!["docs.md", "img.bin", "pnpm-lock.yaml", "src/a.txt"]);
    let a_txt = file(&all, "src/a.txt");
    assert_eq!((a_txt["status"].clone(), a_txt["add"].clone(), a_txt["del"].clone()), (json!("M"), json!(2), json!(2)));
    assert_eq!(a_txt["sha"], json!(git(&cwd, &["hash-object", "src/a.txt"])));
    assert_eq!(a_txt["oldSha"], json!(git(&cwd, &["rev-parse", &format!("{base}:src/a.txt")])));
    assert_eq!((a_txt["binary"].clone(), a_txt["secret"].clone(), a_txt["generated"].clone()), (json!(false), json!(false), json!(false)));
    let moved = file(&all, "docs.md");
    assert_eq!((moved["status"].clone(), moved["from"].clone()), (json!("R"), json!("README.md")));
    assert_eq!(file(&all, "pnpm-lock.yaml")["generated"], json!(true));
    assert_eq!(file(&all, "pnpm-lock.yaml")["status"], json!("A"));
    assert_eq!(file(&all, "img.bin")["binary"], json!(true));
    assert_eq!(all["total"]["files"], json!(4));
    assert_eq!(all["skipped"], json!(["id_rsa"]));
    assert_eq!(all["truncated"], json!(false));

    // `work` chỉ dừng ở write-tree: không commit, không ref, không đụng index.
    assert_eq!(git(&f.dir, &["for-each-ref"]), refs_before);
    assert!(fingerprint(&cwd) == fp);

    let committed = f.get(&format!("/api/git/changes?{}&from=base&to=head", f.q(wt))).await;
    assert_eq!(committed["to"], json!({ "mark": "head", "sha": head }));
    let mut got = paths(&committed);
    got.sort();
    assert_eq!(got, vec!["docs.md", "src/a.txt"]);
    let pending = f.get(&format!("/api/git/changes?{}&from=head&to=work", f.q(wt))).await;
    let mut got = paths(&pending);
    got.sort();
    assert_eq!(got, vec!["img.bin", "pnpm-lock.yaml", "src/a.txt"]);

    // Mốc checkpoint và SHA.
    let cp = f.post("/api/git/checkpoint", json!({ "repo": f.id, "wt": wt, "kind": "turn" })).await;
    assert_eq!(cp["n"], json!(1));
    assert_eq!(f.get(&format!("/api/git/changes?{}&from=cp%3A1&to=work", f.q(wt))).await["files"], json!([]));
    write(&cwd, "later.txt", "after the checkpoint\n");
    let since = f.get(&format!("/api/git/changes?{}&from=cp%3A1&to=work", f.q(wt))).await;
    assert_eq!(paths(&since), vec!["later.txt"]);
    let by_sha = f.get(&format!("/api/git/changes?{}&from={}&to={}", f.q(wt), &base[..12], head)).await;
    assert_eq!(by_sha["from"]["sha"], json!(base));
    assert_eq!(paths(&by_sha).len(), 2);
    let e = f.get_err(&format!("/api/git/changes?{}&from=cp%3A9&to=work", f.q(wt))).await;
    assert_eq!(e.status, 400);
    let e = f.get_err(&format!("/api/git/changes?{}&from=--output%3Dx&to=work", f.q(wt))).await;
    assert_eq!(e.status, 400);

    // diff theo mốc, với số dòng ngữ cảnh.
    let d = f.get(&format!("/api/git/diff?{}&path=src%2Fa.txt&from=base&to=work&ctx=0", f.q(wt))).await;
    let text = d["text"].as_str().unwrap();
    assert!(text.contains("@@ -2 +2 @@") && text.contains("@@ -19 +19 @@"), "{text}");
    assert!(text.contains("-two\n+TWO\n") && text.contains("-nineteen\n+19\n"), "{text}");
    assert_eq!((d["secret"].clone(), d["cut"].clone()), (json!(false), json!(false)));
    let d3 = f.get(&format!("/api/git/diff?{}&path=src%2Fa.txt&from=head&to=work", f.q(wt))).await;
    let text = d3["text"].as_str().unwrap();
    assert!(text.contains("@@ -16,5 +16,5 @@") && !text.contains("+TWO"), "{text}");
    let whole = f.get(&format!("/api/git/diff?{}&path=src%2Fa.txt&from=base&to=head&ctx=100000", f.q(wt))).await;
    assert!(whole["text"].as_str().unwrap().contains("@@ -1,20 +1,20 @@"), "{}", whole["text"]);
    let renamed = f.get(&format!("/api/git/diff?{}&path=docs.md&from=base&to=work", f.q(wt))).await;
    assert_eq!(renamed["from"], json!("README.md"));
    let e = f.get_err(&format!("/api/git/diff?{}&path=later.txt&from=base&to=head", f.q(wt))).await;
    assert_eq!(e.message, "No changes in that file between these two points.");

    // Tham số cũ vẫn chạy như trước.
    let old = f.get(&format!("/api/git/diff?{}&path=src%2Fa.txt", f.q(wt))).await;
    assert!(old["text"].as_str().unwrap().contains("+19"));
    let old = f.get(&format!("/api/git/diff?{}&path=src%2Fa.txt&sha={head}", f.q(wt))).await;
    assert!(old["text"].as_str().unwrap().contains("+TWO"));

    // Tệp bí mật đã vào commit: có trong danh sách với cờ secret, diff không trả nội dung.
    git(&cwd, &["add", "-f", "id_rsa"]);
    git(&cwd, &["commit", "-q", "-m", "oops"]);
    let all = f.get(&format!("/api/git/changes?{}", f.q(wt))).await;
    assert_eq!(file(&all, "id_rsa")["secret"], json!(true));
    let d = f.get(&format!("/api/git/diff?{}&path=id_rsa&from=base&to=work", f.q(wt))).await;
    assert_eq!((d["secret"].clone(), d["text"].clone()), (json!(true), json!("")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_record_round_trip_and_summary() {
    let f = fx(true).await;
    let a = f.agent("rev", "develop", Some("agent-rev-000001")).await;
    let (wt, cwd) = (a["wt"].as_str().unwrap(), a["cwd"].as_str().unwrap().to_string());

    // Chưa có thay đổi.
    let sum = f.post("/api/git/review/summary", json!({ "items": [{ "repo": f.id, "wt": wt }] })).await;
    let it = &sum["items"][0];
    assert_eq!((it["state"].clone(), it["files"].clone(), it["add"].clone(), it["del"].clone()), (json!("clean"), json!(0), json!(0), json!(0)));
    assert_eq!((it["drafts"].clone(), it["viewed"].clone(), it["round"].clone(), it["verdict"].clone(), it["merged"].clone()), (json!(0), json!(0), json!(1), json!(null), json!(false)));
    assert_eq!((it["baseAhead"].clone(), it["baseMoved"].clone()), (json!(0), json!(false)));

    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO\n"));
    write(&cwd, "new.txt", "n\n");
    let ch = f.get(&format!("/api/git/changes?{}", f.q(wt))).await;
    let blob = file(&ch, "src/a.txt")["sha"].as_str().unwrap().to_string();

    let got = f.get(&format!("/api/git/review?{}", f.q(wt))).await;
    assert_eq!((got["key"].clone(), got["exists"].clone()), (json!("rev"), json!(true)));
    assert_eq!(got["review"]["agentId"], json!("agent-rev-000001"));
    assert_eq!(got["review"]["comments"], json!([]));

    // Trang Review gửi đích ở cả query lẫn body; chỉ query cũng được.
    let saved = f
        .post(
            &format!("/api/git/review?{}", f.q(wt)),
            json!({
                "repo": f.id, "wt": wt,
                "viewed": { "src/a.txt": blob, "new.txt": "0000000000000000000000000000000000000000" },
                "comments": [
                    { "id": "c_lx1abc9f", "path": "src/a.txt", "side": "new", "line": 2, "endLine": null, "quote": "TWO", "body": "Why upper case?", "state": "draft" },
                    { "path": "new.txt", "line": 1, "body": "Second" },
                ],
                "general": "Looks close.",
            }),
        )
        .await;
    let rev = &saved["review"];
    assert_eq!(rev["viewed"]["src/a.txt"], json!(blob));
    assert_eq!(rev["comments"][0]["id"], json!("c_lx1abc9f"));
    assert_eq!((rev["comments"][0]["round"].clone(), rev["comments"][0]["state"].clone()), (json!(1), json!("draft")));
    assert_eq!(rev["comments"][1]["side"], json!("new"));
    assert!(rev["comments"][1]["id"].is_string());
    assert_eq!(rev["general"], json!("Looks close."));
    let on_disk: Value = serde_json::from_str(&read(&f.dir, ".git/menorah/review/rev.json")).unwrap();
    assert_eq!(&on_disk, rev, "GET/POST return exactly what is stored under <git-common-dir>/menorah/review/<key>.json");
    assert!(std::fs::read_dir(format!("{}/.git/menorah/review", f.dir)).unwrap().flatten().all(|e| e.file_name().to_string_lossy().ends_with(".json")), "no temp file is left behind");
    assert_eq!(git(&cwd, &["status", "--porcelain"]), " M src/a.txt\n?? new.txt", "the record never shows up in the working tree");

    // Chỉ query, sửa + xoá theo id, bỏ dấu đã xem.
    let second_id = rev["comments"][1]["id"].as_str().unwrap().to_string();
    let saved = f
        .post(&format!("/api/git/review?{}", f.q(wt)), json!({ "viewed": { "new.txt": null }, "comments": [{ "id": "c_lx1abc9f", "body": "Edited" }, { "id": second_id, "delete": true }] }))
        .await;
    assert_eq!(saved["review"]["comments"].as_array().unwrap().len(), 1);
    assert_eq!(saved["review"]["comments"][0]["body"], json!("Edited"));
    assert_eq!(saved["review"]["comments"][0]["quote"], json!("TWO"));
    assert!(saved["review"]["viewed"].get("new.txt").is_none());
    assert_eq!(f.get(&format!("/api/git/review?{}", f.q(wt))).await["review"], saved["review"]);

    // Một giá trị sai → 400, không ghi gì.
    let e = f.post_err("/api/git/review", json!({ "repo": f.id, "wt": wt, "general": "x", "bogus": 1 })).await;
    assert_eq!((e.status, e.message.as_str()), (400, "Unknown review field: bogus"));
    let e = f.post_err("/api/git/review", json!({ "repo": f.id, "wt": wt, "general": "changed", "viewed": { "../x": "abc" } })).await;
    assert_eq!(e.status, 400);
    assert_eq!(f.get(&format!("/api/git/review?{}", f.q(wt))).await["review"]["general"], json!("Looks close."));

    // Tóm tắt: giữ thứ tự request, trả lại đúng `repo` đã gửi (id hoặc đường dẫn), mục lỗi không làm hỏng mục khác.
    let sum = f
        .post("/api/git/review/summary", json!({ "items": [{ "repo": f.dir, "wt": wt }, { "repo": f.id, "wt": "" }, { "repo": "nope", "wt": "" }, { "repo": f.id, "wt": ".worktrees/ghost" }] }))
        .await;
    let items = sum["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    let it = &items[0];
    assert_eq!((it["repo"].clone(), it["repoId"].clone(), it["wt"].clone()), (json!(f.dir), json!(f.id), json!(wt)));
    assert_eq!((it["files"].clone(), it["add"].clone(), it["del"].clone()), (json!(2), json!(2), json!(1)));
    assert_eq!((it["state"].clone(), it["drafts"].clone(), it["viewed"].clone(), it["round"].clone()), (json!("unreviewed"), json!(1), json!(1), json!(1)));
    assert_eq!((it["verdict"].clone(), it["merged"].clone(), it["baseMoved"].clone()), (json!(null), json!(false), json!(false)));
    assert_eq!((items[1]["repo"].clone(), items[1]["state"].clone(), items[1]["key"].clone()), (json!(f.id), json!("clean"), json!("~")));
    assert_eq!(items[2]["error"], json!("Repository not found — click Refresh."));
    assert_eq!(items[3]["error"], json!("Worktree .worktrees/ghost not found."));
    assert!(!exists(&f.dir, ".git/menorah/review/~.json"), "summary never creates a record");

    // Send back: checkpoint kind "review" → draft thành sent, mở vòng mới, state = sent-back.
    let cp = f.post("/api/git/checkpoint", json!({ "repo": f.id, "wt": wt, "kind": "review", "summary": "Review feedback, round 1" })).await;
    assert_eq!((cp["changed"].clone(), cp["n"].clone(), cp["kind"].clone(), cp["round"].clone()), (json!(true), json!(1), json!("review"), json!(1)));
    let rev = f.get(&format!("/api/git/review?{}", f.q(wt))).await["review"].clone();
    assert_eq!((rev["round"].clone(), rev["reviewedCheckpoint"].clone(), rev["comments"][0]["state"].clone()), (json!(2), json!(1), json!("sent")));
    let it = f.post("/api/git/review/summary", json!({ "items": [{ "repo": f.id, "wt": wt }] })).await["items"][0].clone();
    assert_eq!((it["state"].clone(), it["drafts"].clone(), it["round"].clone()), (json!("sent-back"), json!(0), json!(2)));

    // Agent sửa tiếp → unreviewed, dấu "đã xem" của tệp đã đổi không còn tính.
    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "Two\n"));
    let it = f.post("/api/git/review/summary", json!({ "items": [{ "repo": f.id, "wt": wt }] })).await["items"][0].clone();
    assert_eq!((it["state"].clone(), it["viewed"].clone()), (json!("unreviewed"), json!(0)));
    assert_eq!(file(&f.get(&format!("/api/git/changes?{}", f.q(wt))).await, "src/a.txt")["viewed"], json!(false));

    // Approve; lượt mới của agent (checkpoint turn có thay đổi) rút lại approve.
    f.post("/api/git/review", json!({ "repo": f.id, "wt": wt, "verdict": "approved" })).await;
    let it = f.post("/api/git/review/summary", json!({ "items": [{ "repo": f.id, "wt": wt }] })).await["items"][0].clone();
    assert_eq!((it["state"].clone(), it["verdict"].clone()), (json!("approved"), json!("approved")));
    write(&cwd, "new.txt", "n\nmore\n");
    f.post("/api/git/checkpoint", json!({ "repo": f.id, "wt": wt, "kind": "turn" })).await;
    assert_eq!(f.get(&format!("/api/git/review?{}", f.q(wt))).await["review"]["verdict"], json!(null));

    // Base có commit mới → baseMoved.
    write(&f.dir, "other.txt", "o\n");
    git(&f.dir, &["add", "other.txt"]);
    git(&f.dir, &["commit", "-q", "-m", "develop moves on"]);
    let it = f.post("/api/git/review/summary", json!({ "items": [{ "repo": f.id, "wt": wt }] })).await["items"][0].clone();
    assert_eq!((it["baseAhead"].clone(), it["baseMoved"].clone()), (json!(1), json!(true)));
    assert_eq!(it["files"], json!(2), "changes are still counted from the merge-base, not from the moved base");

    // Checkout chính: khoá "~"; GET không ghi, POST mới tạo bản ghi.
    let main = f.get(&format!("/api/git/review?{}", f.q(""))).await;
    assert_eq!((main["key"].clone(), main["exists"].clone()), (json!("~"), json!(false)));
    assert!(!exists(&f.dir, ".git/menorah/review/~.json"));
    let main = f.post("/api/git/review", json!({ "repo": f.id, "wt": "", "general": "main notes" })).await;
    assert_eq!((main["exists"].clone(), main["review"]["agentId"].clone()), (json!(true), json!("@main")));
    assert!(exists(&f.dir, ".git/menorah/review/~.json"));

    let list = f.get(&format!("/api/git/review/list?repo={}", f.id)).await;
    let keys: Vec<&str> = list["items"].as_array().unwrap().iter().filter_map(|x| x["key"].as_str()).collect();
    assert_eq!(keys, vec!["rev", "~"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mergeable_reports_conflicts_without_touching_anything() {
    let f = fx(true).await;
    let a = f.agent("mrg", "develop", None).await;
    let (wt, cwd) = (a["wt"].as_str().unwrap(), a["cwd"].as_str().unwrap().to_string());

    // Hai bên sửa hai chỗ khác nhau: merge được.
    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO (agent)\n"));
    write(&f.dir, "src/a.txt", &A_TXT.replace("nineteen\n", "19 (develop)\n"));
    git(&f.dir, &["commit", "-q", "-am", "develop edits the end"]);
    let fp = (fingerprint(&cwd), fingerprint(&f.dir));
    let refs = git(&f.dir, &["for-each-ref"]);
    let refs_hidden = git(&f.dir, &["for-each-ref", "refs/menorah", "refs/tags", "refs/remotes"]);
    let m = f.get(&format!("/api/git/mergeable?{}", f.q(wt))).await;
    assert_eq!((m["mergeable"].clone(), m["conflicts"].clone()), (json!(true), json!([])), "{m}");
    assert!((fingerprint(&cwd), fingerprint(&f.dir)) == fp, "a trial merge of a dirty worktree touches neither checkout");
    assert_eq!(git(&f.dir, &["for-each-ref"]), refs, "and creates no ref");
    assert_eq!((m["base"].clone(), m["behind"].clone(), m["dirty"].clone()), (json!("develop"), json!(1), json!(true)));

    // Cả hai sửa cùng một dòng: xung đột, kể cả khi thay đổi của agent chưa commit.
    write(&f.dir, "src/a.txt", &A_TXT.replace("two\n", "TWO (develop)\n"));
    write(&f.dir, "README.md", "# develop\n");
    git(&f.dir, &["commit", "-q", "-am", "develop edits line two"]);
    let m = f.get(&format!("/api/git/mergeable?{}", f.q(wt))).await;
    assert_eq!((m["mergeable"].clone(), m["conflicts"].clone()), (json!(false), json!(["src/a.txt"])), "{m}");
    assert_eq!(m["behind"], json!(2));

    // Đã commit rồi cũng vậy; `into` chọn nhánh khác để thử.
    git(&cwd, &["commit", "-q", "-am", "agent edits line two"]);
    let fp2 = (fingerprint(&cwd), fingerprint(&f.dir));
    let m = f.get(&format!("/api/git/mergeable?{}", f.q(wt))).await;
    assert_eq!((m["mergeable"].clone(), m["conflicts"].clone(), m["dirty"].clone(), m["ahead"].clone()), (json!(false), json!(["src/a.txt"]), json!(false), json!(1)));
    let m = f.get(&format!("/api/git/mergeable?{}&into=main", f.q(wt))).await;
    assert_eq!((m["mergeable"].clone(), m["base"].clone()), (json!(true), json!("main")));
    let e = f.get_err(&format!("/api/git/mergeable?{}&into=nope", f.q(wt))).await;
    assert_eq!(e.message, "Base branch nope not found.");

    // Không có gì bị đụng: working tree, index, HEAD, nhánh — của cả hai checkout; không ref nào mới.
    assert!((fingerprint(&cwd), fingerprint(&f.dir)) == fp2);
    assert_eq!(git(&f.dir, &["for-each-ref", "refs/menorah", "refs/tags", "refs/remotes"]), refs_hidden);
    assert!(!exists(&f.dir, ".git/MERGE_HEAD") && !exists(&cwd, "src/a.txt.orig"));
    assert!(!read(&cwd, "src/a.txt").contains("<<<<<<<"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ship_into_the_agent_base() {
    let f = fx(true).await;
    // Base của agent là một nhánh khác develop, đang mở ở một worktree riêng.
    git(&f.dir, &["branch", "release-next", "develop"]);
    git(&f.dir, &["worktree", "add", "-q", ".worktrees/rel", "release-next"]);
    let a = f.agent("ship", "release-next", None).await;
    let (wt, cwd) = (a["wt"].as_str().unwrap(), a["cwd"].as_str().unwrap().to_string());
    let branch = a["branch"].as_str().unwrap().to_string();
    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO\n"));
    write(&cwd, "feature.txt", "feature\n");
    write(&cwd, "id_rsa", "PRIVATE\n");

    // Luật gitflow giữ nguyên: không merge vào main từ trang; nhánh không có thì báo.
    let p = f.plan(wt, "ship", json!({ "into": "main", "mode": "all", "summary": "Add feature" })).await;
    assert_eq!(p["block"], json!("main only accepts changes through a pull request."));
    let e = f.post_err("/api/git/run", json!({ "repo": f.id, "wt": wt, "op": "ship", "into": "nope", "dryRun": true })).await;
    assert_eq!(e.message, "Branch nope not found — refresh and try again.");
    let e = f.post_err("/api/git/run", json!({ "repo": f.id, "wt": wt, "op": "ship", "into": "release-next", "mode": "all", "summary": "Add feature" })).await;
    assert_eq!(e.message, "Missing confirmation step — call dryRun first.");

    let p = f.plan(wt, "ship", json!({ "into": "release-next", "mode": "all", "summary": "Add feature", "description": "Details." })).await;
    assert!(p["block"].is_null(), "{p}");
    assert_eq!(p["title"], json!(format!("Commit & merge {branch} into release-next")));
    assert_eq!(p["into"], json!("release-next"));
    assert_eq!(p["devWt"], json!(".worktrees/rel"));
    let cmds: Vec<&str> = p["steps"].as_array().unwrap().iter().filter_map(|s| s["cmd"].as_str()).collect();
    assert_eq!(cmds[0], "git add -A -- src/a.txt feature.txt", "the untracked secret file is left out: {cmds:?}");
    assert!(cmds[1].starts_with("git commit -m"));
    assert_eq!(cmds[2], format!("git merge --no-ff --no-edit {branch}"));
    assert!(p["warn"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("Skipping 1 untracked secret file(s): id_rsa")), "{p}");

    let done = f.run(wt, "ship", json!({ "into": "release-next", "mode": "all", "summary": "Add feature", "description": "Details." })).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    let rel = format!("{}/.worktrees/rel", f.dir);
    assert_eq!(git(&rel, &["log", "-1", "--format=%s"]), format!("Merge branch '{branch}' into release-next"));
    assert_eq!(read(&rel, "feature.txt"), "feature\n");
    assert!(!exists(&rel, "id_rsa"));
    assert_eq!(git(&cwd, &["log", "-1", "--format=%s"]), "Add feature");
    // develop và main không bị đụng.
    assert_eq!(git(&f.dir, &["log", "--format=%s", "develop"]), "first commit");
    assert_eq!(git(&f.dir, &["log", "--format=%s", "main"]), "first commit");

    let rev = f.get(&format!("/api/git/review?{}", f.q(wt))).await["review"].clone();
    assert_eq!(rev["merged"]["into"], json!("release-next"));
    assert_eq!(rev["merged"]["sha"], json!(git(&rel, &["rev-parse", "HEAD"])));
    let it = f.post("/api/git/review/summary", json!({ "items": [{ "repo": f.id, "wt": wt }] })).await["items"][0].clone();
    assert_eq!((it["state"].clone(), it["merged"].clone()), (json!("merged"), json!(true)));

    // Không còn gì để ship.
    let p = f.plan(wt, "ship", json!({ "into": "release-next", "mode": "staged" })).await;
    assert_eq!(p["block"], json!(format!("release-next already contains every commit of {branch} — nothing to commit or merge.")));

    // Không gửi `into` = develop như trước.
    let b = f.agent("old-style", "develop", None).await;
    let (wt2, cwd2) = (b["wt"].as_str().unwrap(), b["cwd"].as_str().unwrap().to_string());
    write(&cwd2, "two.txt", "2\n");
    let p = f.plan(wt2, "ship", json!({ "mode": "all", "summary": "Second" })).await;
    assert!(p["block"].is_null(), "{p}");
    assert!(p["title"].as_str().unwrap().ends_with("into develop"));
    assert!(p.get("into").is_none());
    let done = f.run(wt2, "ship", json!({ "mode": "all", "summary": "Second" })).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_eq!(read(&f.dir, "two.txt"), "2\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discard_hunk_reverts_one_hunk_after_a_checkpoint() {
    let f = fx(true).await;
    let a = f.agent("hunk", "develop", Some("agent-hunk-000001")).await;
    let (wt, cwd) = (a["wt"].as_str().unwrap(), a["cwd"].as_str().unwrap().to_string());
    let edited = A_TXT.replace("two\n", "TWO\n").replace("nineteen\n", "19\n");
    write(&cwd, "src/a.txt", &edited);

    let d = f.get(&format!("/api/git/diff?{}&path=src%2Fa.txt&from=base&to=work", f.q(wt))).await;
    let text = d["text"].as_str().unwrap();
    // Trang cắt diff thành từng hunk: dòng "@@ …" + các dòng của hunk.
    let hunks: Vec<String> = text.split("\n@@ ").skip(1).map(|h| format!("@@ {h}")).collect();
    assert_eq!(hunks.len(), 2, "{text}");
    let first = hunks[0].trim_end_matches('\n').to_string() + "\n";
    assert!(first.contains("+TWO"));

    let p = f.plan(wt, "discard-hunk", json!({ "path": "src/a.txt", "hunk": first })).await;
    assert!(p["block"].is_null(), "{p}");
    assert_eq!(p["title"], json!("Discard hunk in src/a.txt"));
    assert!(p["patch"].as_str().unwrap().starts_with("diff --git a/src/a.txt b/src/a.txt\n"));
    assert_eq!(read(&cwd, "src/a.txt"), edited, "a dry run changes nothing");

    let index_before = git(&cwd, &["ls-files", "-s"]);
    let done = f.run(wt, "discard-hunk", json!({ "path": "src/a.txt", "hunk": first })).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_eq!(done["steps"][0]["cmd"], json!("Save checkpoint 1"));
    assert_eq!(done["steps"][1]["cmd"], json!("git apply -R --whitespace=nowarn -"));
    assert_eq!(read(&cwd, "src/a.txt"), A_TXT.replace("nineteen\n", "19\n"), "only the first hunk went back");
    assert_eq!(git(&cwd, &["ls-files", "-s"]), index_before, "the index is not touched");
    // Checkpoint chụp trước khi bỏ còn giữ bản cũ.
    assert_eq!(git(&f.dir, &["show", "refs/menorah/agent-hunk-000001/1:src/a.txt"]) + "\n", edited);
    let rec = f.get(&format!("/api/git/review?{}", f.q(wt))).await["review"].clone();
    assert_eq!(rec["checkpoints"][1]["kind"], json!("discard"));

    // Hunk không còn khớp tệp → chặn, không đổi gì.
    let p = f.plan(wt, "discard-hunk", json!({ "path": "src/a.txt", "hunk": first })).await;
    assert_eq!(p["block"], json!("This hunk no longer matches the file — refresh the diff and try again."));
    let e = f.post_err("/api/git/run", json!({ "repo": f.id, "wt": wt, "op": "discard-hunk", "path": "src/a.txt", "hunk": "not a hunk", "dryRun": true })).await;
    assert_eq!(e.status, 400);
    let e = f.post_err("/api/git/run", json!({ "repo": f.id, "wt": wt, "op": "discard-hunk", "path": "../x", "hunk": first, "dryRun": true })).await;
    assert_eq!(e.message, "Invalid path.");
    write(&cwd, "id_rsa", "PRIVATE\n");
    let p = f.plan(wt, "discard-hunk", json!({ "path": "id_rsa", "hunk": "@@ -0,0 +1 @@\n+PRIVATE\n" })).await;
    assert_eq!(p["block"], json!("id_rsa is a secret file — this page will not change it."));

    // discard cả tệp (op cũ) vẫn chạy với `paths`.
    std::fs::remove_file(format!("{cwd}/id_rsa")).unwrap();
    let done = f.run(wt, "discard", json!({ "paths": ["src/a.txt"] })).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_eq!(read(&cwd, "src/a.txt"), A_TXT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_discard_and_restore_an_agent() {
    let f = fx(true).await;

    // Archive: worktree sạch, nhánh không có commit riêng → bỏ worktree, nhánh, ref checkpoint, bản ghi.
    let a = f.agent("done", "develop", Some("agent-done-000001")).await;
    let (wt, cwd, branch) = (a["wt"].as_str().unwrap(), a["cwd"].as_str().unwrap().to_string(), a["branch"].as_str().unwrap().to_string());
    write(&cwd, "wip.txt", "wip\n");
    let p = f.plan(wt, "archive-agent", json!({})).await;
    assert!(p["block"].is_string(), "uncommitted files block Archive: {p}");
    std::fs::remove_file(format!("{cwd}/wip.txt")).unwrap();
    let e = f.post_err("/api/git/run", json!({ "repo": f.id, "wt": wt, "op": "archive-agent" })).await;
    assert_eq!(e.message, "Missing confirmation step — call dryRun first.");
    // Trang Review gửi đúng thế này: chỉ repo + wt.
    let done = f.run(wt, "archive-agent", json!({})).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_eq!(done["removedWt"], json!(wt));
    assert!(!exists(&f.dir, ".worktrees/done"));
    assert!(!git_try(&f.dir, &["rev-parse", "-q", "--verify", &format!("refs/heads/{branch}")]).0);
    assert_eq!(git(&f.dir, &["for-each-ref", "refs/menorah/agent-done-000001"]), "");
    assert!(!exists(&f.dir, ".git/menorah/review/done.json"));
    let p = f.plan("", "archive-agent", json!({})).await;
    assert_eq!(p["block"], json!("The main worktree cannot be removed."));

    // Discard: có commit riêng + thay đổi chưa commit + tệp mới → mất hết khỏi đĩa, còn khôi phục được.
    let a = f.agent("gone", "develop", Some("agent-gone-000001")).await;
    let (wt, cwd, branch) = (a["wt"].as_str().unwrap().to_string(), a["cwd"].as_str().unwrap().to_string(), a["branch"].as_str().unwrap().to_string());
    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO\n"));
    git(&cwd, &["commit", "-q", "-am", "agent work"]);
    let head = git(&cwd, &["rev-parse", "HEAD"]);
    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO\n").replace("ten\n", "10\n"));
    write(&cwd, "draft/new.txt", "untracked\n");

    let p = f.plan(&wt, "archive-agent", json!({ "discard": true })).await;
    assert!(p["block"].is_null(), "{p}");
    assert!(p["title"].as_str().unwrap().starts_with("Discard agent gone and branch"), "{p}");
    assert!(p["ack"].is_string(), "commits found only on the branch need the tick box: {p}");
    let unticked = f.post("/api/git/run", json!({ "repo": f.id, "wt": wt, "op": "archive-agent", "discard": true, "expect": p["expect"] })).await;
    assert_eq!(unticked["block"], json!("Tick the confirmation box in the dialog before running."));
    assert!(exists(&cwd, "draft/new.txt"));

    let done = f.run(&wt, "archive-agent", json!({ "discard": true })).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_eq!(done["steps"][0]["cmd"], json!("Save checkpoint 1"));
    assert!(!exists(&f.dir, ".worktrees/gone"));
    assert!(!git_try(&f.dir, &["rev-parse", "-q", "--verify", &format!("refs/heads/{branch}")]).0);
    let list = f.get(&format!("/api/git/review/list?repo={}", f.id)).await;
    let item = list["items"].as_array().unwrap().iter().find(|x| x["key"] == json!("gone")).expect("the discarded agent is listed");
    assert_eq!(item["discarded"]["branch"], json!(branch));
    assert_eq!(item["discarded"]["head"], json!(head));
    assert_eq!(item["missing"], json!(false));
    assert_eq!(f.get(&format!("/api/git/review?repo={}&key=gone", f.id)).await["review"]["agentId"], json!("agent-gone-000001"));

    // Restore: worktree, nhánh, commit, thay đổi chưa commit và tệp mới đều về lại.
    let p = f.plan("", "restore-agent", json!({ "key": "gone" })).await;
    assert!(p["block"].is_null(), "{p}");
    assert_eq!(p["title"], json!("Restore agent gone"));
    let done = f.run("", "restore-agent", json!({ "key": "gone" })).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_eq!((done["newWt"].clone(), done["branchName"].clone()), (json!(".worktrees/gone"), json!(branch)));
    assert_eq!(git(&cwd, &["rev-parse", "--abbrev-ref", "HEAD"]), branch);
    assert_eq!(git(&cwd, &["rev-parse", "HEAD"]), head);
    assert_eq!(read(&cwd, "src/a.txt"), A_TXT.replace("two\n", "TWO\n").replace("ten\n", "10\n"));
    assert_eq!(read(&cwd, "draft/new.txt"), "untracked\n");
    let rev = f.get(&format!("/api/git/review?{}", f.q(&wt))).await;
    assert_eq!((rev["exists"].clone(), rev["review"]["discarded"].clone()), (json!(true), json!(null)));
    let p = f.plan("", "restore-agent", json!({ "key": "gone" })).await;
    assert_eq!(p["block"], json!("Nothing to restore for gone."));
    let p = f.plan("", "restore-agent", json!({ "key": "never" })).await;
    assert_eq!(p["block"], json!("Nothing to restore for never."));

    // Worktree bị xoá ngoài app ("Worktree missing"): dọn theo khoá.
    std::fs::remove_dir_all(&cwd).unwrap();
    f.get("/api/git/repos?refresh=1").await;
    let list = f.get(&format!("/api/git/review/list?repo={}", f.id)).await;
    let item = list["items"].as_array().unwrap().iter().find(|x| x["key"] == json!("gone")).unwrap();
    assert_eq!(item["missing"], json!(true));
    let done = f.run("", "archive-agent", json!({ "key": "gone" })).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert!(!exists(&f.dir, ".git/menorah/review/gone.json"));
    assert_eq!(git(&f.dir, &["for-each-ref", "refs/menorah/agent-gone-000001"]), "");
    // Nhánh có commit chỉ nằm ở nó thì được giữ lại.
    assert!(git_try(&f.dir, &["rev-parse", "-q", "--verify", &format!("refs/heads/{branch}")]).0);
}

/// Clean: worktree bẩn vẫn gỡ được (phải tick), không để lại checkpoint; nhánh còn commit riêng thì giữ.
/// Agent đã Discard thì dọn theo khoá, sau đó hết Restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clean_an_agent_for_good() {
    let f = fx(true).await;
    let clean = || json!({ "clean": true });
    let a = f.agent("dirty", "develop", Some("agent-dirty-000001")).await;
    let (wt, cwd, branch) = (a["wt"].as_str().unwrap().to_string(), a["cwd"].as_str().unwrap().to_string(), a["branch"].as_str().unwrap().to_string());
    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO\n"));
    git(&cwd, &["commit", "-q", "-am", "agent work"]);
    write(&cwd, "wip.txt", "wip\n");

    let p = f.plan(&wt, "archive-agent", clean()).await;
    assert!(p["block"].is_null() && p["ack"].is_string(), "{p}");
    assert_eq!(p["title"], json!("Clean agent dirty"));
    let run = |expect: Value, ack: bool| json!({ "repo": f.id, "wt": wt, "op": "archive-agent", "clean": true, "expect": expect, "ack": ack });
    let unticked = f.post("/api/git/run", run(p["expect"].clone(), false)).await;
    assert_eq!(unticked["block"], json!("Tick the confirmation box in the dialog before running."));
    // Có thêm tệp sau khi xác nhận: hỏi lại chứ không xoá luôn.
    write(&cwd, "later.txt", "later\n");
    let stale = f.post("/api/git/run", run(p["expect"].clone(), true)).await;
    assert!(stale["block"].is_string() && exists(&cwd, "later.txt"), "{stale}");

    let done = f.run(&wt, "archive-agent", clean()).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert!(!exists(&f.dir, ".worktrees/dirty"));
    assert!(!exists(&f.dir, ".git/menorah/review/dirty.json"));
    assert_eq!(git(&f.dir, &["for-each-ref", "refs/menorah/agent-dirty-000001"]), "");
    assert!(git_try(&f.dir, &["rev-parse", "-q", "--verify", &format!("refs/heads/{branch}")]).0, "a branch with commits of its own is kept");

    let a = f.agent("bin", "develop", Some("agent-bin-000001")).await;
    let done = f.run(a["wt"].as_str().unwrap(), "archive-agent", json!({ "discard": true })).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_ne!(git(&f.dir, &["for-each-ref", "refs/menorah/agent-bin-000001"]), "");
    let done = f.run("", "archive-agent", json!({ "key": "bin", "clean": true })).await;
    assert_eq!((done["ok"].clone(), done["title"].clone()), (json!(true), json!("Clean agent bin")), "{done}");
    assert_eq!(git(&f.dir, &["for-each-ref", "refs/menorah/agent-bin-000001"]), "");
    let p = f.plan("", "restore-agent", json!({ "key": "bin" })).await;
    assert_eq!(p["block"], json!("Nothing to restore for bin."));
}

/// Một thư mục project có nhiều repo con: repo gốc `shop`, `shop/backend/api`, và `api` của project
/// khác. Worktree và checkpoint phải nằm đúng repo con mà `path` chỉ, kể cả khi `repo` là id cũ
/// (id đặt theo tên thư mục) đang trỏ sang repo trùng tên.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_wt_goes_to_the_sub_project_named_by_path() {
    let f = fx(false).await;
    let mk = |rel: &str| {
        let dir = f.root.join(rel).to_string_lossy().to_string();
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        write(&dir, "name.txt", rel);
        write(&dir, ".gitignore", "backend/\n");
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", rel]);
        dir
    };
    let (other, shop, api) = (mk("other/api"), mk("shop"), mk("shop/backend/api"));
    let hidden = mk("hidden/api");
    let conf = json!({ "groups": [
        { "id": "g1", "name": "Other", "path": f.root.join("other").to_string_lossy(), "repos": [other] },
        { "id": "g2", "name": "Shop", "path": shop, "repos": [shop, api] },
    ] });
    std::fs::write(&f.conf, conf.to_string()).unwrap();
    let opts = menorah_git::Options { ports: vec![0], tools_dir: f.root.join("tools"), conf_path: Some(f.conf.clone()), ..Default::default() };
    let srv = menorah_git::start(opts).await.unwrap();

    let rows = srv.api("GET", "/api/git/repos?refresh=1", None).await.unwrap();
    let row = |dir: &str| rows.as_array().unwrap().iter().find(|r| r["dir"] == json!(dir)).unwrap_or_else(|| panic!("{dir} is not listed: {rows}")).clone();
    assert_eq!((row(&other)["id"].clone(), row(&api)["id"].clone()), (json!("api"), json!("api-2")));
    assert_eq!((row(&api)["groupName"].clone(), row(&api)["groupPath"].clone()), (json!("Shop"), json!(shop)));

    // Id "api" là repo của project khác; path chỉ repo con của Shop.
    let made = |repo: &str, path: &str, slug: &str| json!({ "op": "agent-wt", "repo": repo, "path": path, "base": "main", "kind": "feat", "slug": slug, "prompt": "x", "agentId": format!("agent-{slug}") });
    let r = srv.api("POST", "/api/git/run", Some(made("api", &api, "one"))).await.unwrap();
    assert_eq!(r["cwd"], json!(format!("{api}/.worktrees/one")));
    assert_eq!(read(&format!("{api}/.worktrees/one"), "name.txt"), "shop/backend/api");
    for d in [&other, &shop] {
        assert!(!exists(d, ".worktrees"), "{d} must stay untouched");
        assert_eq!(git(d, &["branch", "--format=%(refname:short)"]), "main");
    }

    // Repo gốc của thư mục project vẫn chọn được riêng.
    let r = srv.api("POST", "/api/git/run", Some(made(&shop, &shop, "two"))).await.unwrap();
    assert_eq!(r["cwd"], json!(format!("{shop}/.worktrees/two")));

    // Checkpoint theo cùng quy tắc.
    write(&format!("{api}/.worktrees/one"), "name.txt", "changed");
    srv.api("POST", "/api/git/checkpoint", Some(json!({ "repo": "api", "path": api, "wt": ".worktrees/one", "agentId": "agent-one", "label": "t" }))).await.unwrap();
    assert!(git(&api, &["for-each-ref", "--format=%(refname)", "refs/menorah/agent-one"]).lines().count() >= 2);
    assert_eq!(git(&other, &["for-each-ref", "--format=%(refname)", "refs/menorah"]), "");

    // Path ngoài danh sách: báo lỗi, không lùi về id trùng tên.
    let e = match srv.api("POST", "/api/git/run", Some(made("api", &hidden, "three"))).await {
        Ok(v) => panic!("should fail, got {v}"),
        Err(e) => e,
    };
    assert_eq!(e.message, "Repository not found — click Refresh.");
    assert!(!exists(&other, ".worktrees") && !exists(&hidden, ".worktrees"));
    srv.shutdown();
}

// Approve & merge khi cây chính còn tệp sửa dở: chỉ chặn khi merge đụng đúng tệp đó.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ship_next_to_uncommitted_files_in_the_base() {
    let f = fx(true).await;
    write(&f.dir, "notes.txt", "one\n");
    git(&f.dir, &["add", "notes.txt"]);
    git(&f.dir, &["commit", "-qm", "notes"]);
    let a = f.agent("beside", "develop", None).await;
    let (wt, cwd) = (a["wt"].as_str().unwrap(), a["cwd"].as_str().unwrap().to_string());
    write(&cwd, "src/a.txt", &A_TXT.replace("two\n", "TWO\n"));
    let body = || json!({ "into": "develop", "mode": "all", "summary": "Edit a" });

    // Cùng tệp: chặn, nêu tên tệp.
    write(&f.dir, "src/a.txt", &A_TXT.replace("nineteen\n", "19\n"));
    let p = f.plan(wt, "ship", body()).await;
    assert!(p["block"].as_str().unwrap_or("").contains("this merge also changes: src/a.txt"), "{p}");
    git(&f.dir, &["checkout", "-q", "--", "src/a.txt"]);

    // Đã stage: git không merge được nên vẫn chặn.
    write(&f.dir, "notes.txt", "mine\n");
    git(&f.dir, &["add", "notes.txt"]);
    let p = f.plan(wt, "ship", body()).await;
    assert!(p["block"].as_str().unwrap_or("").contains("staged file(s): notes.txt"), "{p}");
    git(&f.dir, &["reset", "-q"]);

    // Tệp khác, chưa stage: merge chạy và tệp sửa dở còn nguyên.
    let p = f.plan(wt, "ship", body()).await;
    assert!(p["block"].is_null(), "{p}");
    assert!(p["warn"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("stay as they are: notes.txt")), "{p}");
    let done = f.run(wt, "ship", body()).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert!(read(&f.dir, "src/a.txt").contains("TWO"));
    assert_eq!(read(&f.dir, "notes.txt"), "mine\n");
}

// Link node_modules của app không vào commit, dù .gitignore ghi `node_modules/` (chỉ khớp thư mục).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_linked_node_modules_is_never_committed() {
    let f = fx(true).await;
    write(&f.dir, "node_modules/dep/index.js", "1\n");
    let a = f.agent("linked", "develop", None).await;
    let (wt, cwd) = (a["wt"].as_str().unwrap(), a["cwd"].as_str().unwrap().to_string());
    // Worktree của bản cũ: có link, chưa có dòng exclude.
    if !exists(&cwd, "node_modules") {
        std::os::unix::fs::symlink(format!("{}/node_modules", f.dir), format!("{cwd}/node_modules")).unwrap();
    }
    assert!(git(&cwd, &["status", "--porcelain"]).contains("node_modules"));
    write(&cwd, "new.txt", "new\n");
    let body = json!({ "into": "develop", "mode": "all", "summary": "New" });
    let p = f.plan(wt, "ship", body.clone()).await;
    assert_eq!(p["steps"][0]["cmd"], json!("git add -A -- new.txt"), "{p}");
    let done = f.run(wt, "ship", body).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_eq!(git(&f.dir, &["ls-files", "node_modules"]), "");
    assert_eq!(read(&f.dir, "node_modules/dep/index.js"), "1\n");
    // Cây chính sạch, nên lần duyệt sau không bị chặn.
    assert_eq!(git(&f.dir, &["status", "--porcelain", "--untracked-files=no"]), "");
}

// Link đã lỡ vào nhánh gốc từ bản cũ, node_modules thật nằm đè lên: nhánh không đụng tới nó thì vẫn merge;
// nhánh gỡ nó thì báo đúng lệnh cần chạy, chạy xong là merge được.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ship_when_the_base_already_tracks_the_link() {
    let f = fx(true).await;
    std::os::unix::fs::symlink("/nowhere", format!("{}/node_modules", f.dir)).unwrap();
    git(&f.dir, &["add", "-f", "node_modules"]);
    git(&f.dir, &["commit", "-qm", "link by mistake"]);
    std::fs::remove_file(format!("{}/node_modules", f.dir)).unwrap();
    write(&f.dir, "node_modules/dep/index.js", "1\n");

    let a = f.agent("plain", "develop", None).await;
    write(a["cwd"].as_str().unwrap(), "one.txt", "1\n");
    let body = json!({ "into": "develop", "mode": "all", "summary": "One" });
    let done = f.run(a["wt"].as_str().unwrap(), "ship", body.clone()).await;
    assert_eq!(done["ok"], json!(true), "{done}");

    let b = f.agent("cleaner", "develop", None).await;
    let (wt, cwd) = (b["wt"].as_str().unwrap(), b["cwd"].as_str().unwrap().to_string());
    git(&cwd, &["rm", "-q", "--cached", "node_modules"]);
    write(&cwd, "two.txt", "2\n");
    let p = f.plan(wt, "ship", body.clone()).await;
    assert!(p["block"].as_str().unwrap_or("").contains("git rm --cached node_modules"), "{p}");
    git(&f.dir, &["rm", "-q", "--cached", "node_modules"]);
    git(&f.dir, &["commit", "-qm", "stop tracking node_modules"]);
    let done = f.run(wt, "ship", body).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_eq!(read(&f.dir, "node_modules/dep/index.js"), "1\n");
    assert_eq!(git(&f.dir, &["ls-files", "node_modules"]), "");
}
