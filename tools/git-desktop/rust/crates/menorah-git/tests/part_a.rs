//! Phần chuyển từ git-server.mjs: các route đọc, luồng dry run → xác nhận → `expect`, luật gitflow,
//! chặn tệp bí mật, và các lớp chặn của HTTP (Host, X-Dev-Runner, cỡ body, tệp tĩnh).

mod common;

use common::*;
use serde_json::{json, Value};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_routes_on_a_temp_repo() {
    let f = fx(false).await;
    write(&f.dir, "src/a.txt", &A_TXT.replace("two\n", "two\n2.5\n"));
    write(&f.dir, "notes.txt", "hello\n");

    let repos = f.get("/api/git/repos").await;
    let r = &repos[0];
    assert_eq!(r["dir"], json!(f.dir));
    assert_eq!(r["real"], json!(f.dir));
    assert_eq!(r["status"]["branch"], json!("main"));
    assert_eq!(r["gitflow"], json!(false));
    assert_eq!(r["extra"], json!(true));

    let d = f.get(&format!("/api/git/detail?{}", f.q(""))).await;
    assert_eq!(d["status"]["branch"], json!("main"));
    assert_eq!(d["branches"]["local"][0]["name"], json!("main"));
    assert_eq!(d["defaultBase"], json!("main"));
    assert_eq!(d["mainPath"], json!(f.dir));
    assert_eq!(d["canPush"], json!(true));
    let files: Vec<(String, String)> = d["status"]["files"].as_array().unwrap().iter().map(|x| (x["xy"].as_str().unwrap().to_string(), x["path"].as_str().unwrap().to_string())).collect();
    assert!(files.contains(&(".M".into(), "src/a.txt".into())), "{files:?}");
    assert!(files.contains(&("??".into(), "notes.txt".into())), "{files:?}");

    // Repo chọn bằng đường dẫn tuyệt đối của chính nó cũng được; đường dẫn ngoài danh sách thì không.
    let by_path = f.get(&format!("/api/git/detail?repo={}&wt=", enc(&f.dir))).await;
    assert_eq!(by_path["id"], json!(f.id));
    let outside = f.get_err(&format!("/api/git/detail?repo={}&wt=", enc(&f.root.to_string_lossy()))).await;
    assert_eq!((outside.status, outside.message.as_str()), (400, "Repository not found — click Refresh."));
    let none = f.get_err("/api/git/detail?repo=nope&wt=").await;
    assert_eq!(none.message, "Repository not found — click Refresh.");
    let bad_wt = f.get_err(&format!("/api/git/detail?{}", f.q(".worktrees/ghost"))).await;
    assert_eq!(bad_wt.message, "Worktree .worktrees/ghost not found.");

    let g = f.get(&format!("/api/git/graph?{}&head=1&n=300", f.q(""))).await;
    let commits = g["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0]["s"], json!("first commit"));
    assert_eq!(commits[0]["h"], json!(git(&f.dir, &["rev-parse", "HEAD"])));
    assert_eq!(commits[0]["p"], json!([]));
    assert_eq!(g["more"], json!(false));

    let diff = f.get(&format!("/api/git/diff?{}&path=src%2Fa.txt", f.q(""))).await;
    let text = diff["text"].as_str().unwrap();
    assert!(text.contains("\n+2.5\n"), "{text}");
    assert!(text.contains("@@ -1,5 +1,6 @@"), "{text}");
    let new = f.get(&format!("/api/git/diff?{}&path=notes.txt", f.q(""))).await;
    assert!(new["text"].as_str().unwrap().contains("+hello"));
    let gone = f.get_err(&format!("/api/git/diff?{}&path=README.md", f.q(""))).await;
    assert_eq!(gone.message, "The file no longer has changes — click Refresh.");

    let file = f.get(&format!("/api/git/file?{}&path=src%2Fa.txt", f.q(""))).await;
    assert!(file["text"].as_str().unwrap().starts_with("one\ntwo\n2.5\n"));

    let sha = git(&f.dir, &["rev-parse", "HEAD"]);
    let c = f.get(&format!("/api/git/commit?{}&sha={sha}", f.q(""))).await;
    assert!(c.to_string().contains("README.md"), "{c}");

    assert_eq!(f.get("/api/git/history").await, json!([]));
    assert_eq!(f.get(&format!("/api/git/progress?repo={}", f.id)).await, json!({ "running": null }));
    let v = f.get("/api/git/version").await;
    assert_eq!(v["mergeTree"], json!(true), "these tests need git 2.40 or newer: {v}");
    assert!(menorah_git::git_version(&[]).is_some());

    let no_route = f.get_err("/api/git/nope").await;
    assert_eq!((no_route.status, no_route.message.as_str()), (404, "No such route."));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stage_and_commit_through_dry_run_and_confirm() {
    let f = fx(false).await;
    write(&f.dir, "src/a.txt", &A_TXT.replace("two\n", "TWO\n"));
    write(&f.dir, "notes.txt", "hello\n");
    let before = git(&f.dir, &["rev-parse", "HEAD"]);

    // Lệnh ghi không có `expect` thì không chạy.
    let e = f.post_err("/api/git/run", json!({ "repo": f.id, "wt": "", "op": "commit", "summary": "x" })).await;
    assert_eq!((e.status, e.message.as_str()), (400, "Missing confirmation step — call dryRun first."));
    let e = f.post_err("/api/git/run", json!({ "repo": f.id, "wt": "", "op": "nope", "dryRun": true })).await;
    assert!(e.message.starts_with("Unknown operation"), "{}", e.message);

    // Chưa stage gì: dry run báo chặn, không có gì chạy.
    let p = f.plan("", "commit", json!({ "summary": "x" })).await;
    assert_eq!(p["block"], json!("Nothing staged — move files to Staged first."));

    // stage là việc vặt: chạy thẳng không cần expect.
    let s = f.post("/api/git/run", json!({ "repo": f.id, "wt": "", "op": "stage", "paths": ["src/a.txt"] })).await;
    assert_eq!(s["ok"], json!(true), "{s}");
    assert_eq!(s["steps"][0]["cmd"], json!("git add -A -- src/a.txt"));
    assert_eq!(git(&f.dir, &["diff", "--cached", "--name-only"]), "src/a.txt");
    // Việc vặt chạy êm không vào Command history.
    assert_eq!(f.get("/api/git/history").await, json!([]));

    let p = f.plan("", "commit", json!({ "summary": "Change two", "description": "Because." })).await;
    assert!(p["block"].is_null(), "{p}");
    assert_eq!(p["dryRun"], json!(true));
    assert_eq!(p["title"], json!("Commit to main"));
    let cmd = p["steps"][0]["cmd"].as_str().unwrap();
    assert!(cmd.starts_with("git commit -m"), "{cmd}");
    let expect = p["expect"].as_str().unwrap().to_string();
    assert_eq!(git(&f.dir, &["rev-parse", "HEAD"]), before, "a dry run must not commit");

    // Tệp stage đổi sau lúc xem hộp xác nhận → `expect` cũ không còn đúng, không commit.
    f.post("/api/git/run", json!({ "repo": f.id, "wt": "", "op": "stage", "paths": ["notes.txt"] })).await;
    let stale = f.post("/api/git/run", json!({ "repo": f.id, "wt": "", "op": "commit", "summary": "Change two", "description": "Because.", "expect": expect })).await;
    assert!(stale["block"].as_str().unwrap().starts_with("The repository changed branch or commit"), "{stale}");
    assert!(stale.get("ok").is_none());
    assert_eq!(git(&f.dir, &["rev-parse", "HEAD"]), before);

    let done = f.run("", "commit", json!({ "summary": "Change two", "description": "Because." })).await;
    assert_eq!(done["ok"], json!(true), "{done}");
    assert_eq!(done["title"], json!("Commit to main"));
    assert_eq!(git(&f.dir, &["log", "-1", "--format=%s|%an"]), "Change two|Test User");
    assert_eq!(git(&f.dir, &["log", "-1", "--format=%b"]).trim(), "Because.");
    assert_eq!(git(&f.dir, &["show", "--name-only", "--format=", "HEAD"]), "notes.txt\nsrc/a.txt");
    let h = f.get("/api/git/history").await;
    assert_eq!(h[0]["title"], json!("Commit to main"));
    assert_eq!(h[0]["ok"], json!(true));

    // unstage / discard cũng qua cùng luồng.
    write(&f.dir, "src/a.txt", "changed\n");
    let d = f.run("", "discard", json!({ "paths": ["src/a.txt"] })).await;
    assert_eq!(d["ok"], json!(true), "{d}");
    assert!(read(&f.dir, "src/a.txt").starts_with("one\nTWO\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gitflow_guard_blocks_protected_branches() {
    let f = fx(true).await;
    git(&f.dir, &["switch", "-q", "main"]);
    f.get("/api/git/repos?refresh=1").await;
    assert_eq!(f.get("/api/git/repos").await[0]["gitflow"], json!(true));
    write(&f.dir, "README.md", "# changed\n");
    f.post("/api/git/run", json!({ "repo": f.id, "wt": "", "op": "stage", "all": true })).await;
    let p = f.plan("", "commit", json!({ "summary": "straight to main" })).await;
    assert_eq!(p["block"], json!("main only accepts changes through a pull request — create a feat branch and commit there."));
    // Gửi `expect` cũng không qua được: lúc chạy thật server lập lại kế hoạch và vẫn chặn.
    let run = f.post("/api/git/run", json!({ "repo": f.id, "wt": "", "op": "commit", "summary": "straight to main", "expect": p["expect"] })).await;
    assert_eq!(run["block"], p["block"]);
    assert_eq!(git(&f.dir, &["log", "--format=%s"]), "first commit");
    let d = f.get(&format!("/api/git/detail?{}", f.q(""))).await;
    assert_eq!(d["protectedBranch"], json!(true));
    assert_eq!(d["defaultBase"], json!("develop"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secret_files_are_never_staged_or_shown() {
    let f = fx(false).await;
    // .gitignore của repo mẫu bỏ qua .env* — dùng tên bí mật khác để nó hiện thành tệp chưa theo dõi.
    write(&f.dir, "id_rsa", "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n");
    write(&f.dir, "config/server.pem", "-----BEGIN CERTIFICATE-----\n");
    write(&f.dir, "notes.txt", "hello\n");

    let d = f.get(&format!("/api/git/detail?{}", f.q(""))).await;
    let key = d["status"]["files"].as_array().unwrap().iter().find(|x| x["path"] == json!("id_rsa")).expect("id_rsa is listed");
    assert_eq!(key["secret"], json!(true));

    let p = f.plan("", "stage", json!({ "paths": ["id_rsa"] })).await;
    assert_eq!(p["block"], json!("id_rsa is a secret file — add it to .gitignore; this page will not stage it."));
    let run = f.post("/api/git/run", json!({ "repo": f.id, "wt": "", "op": "stage", "paths": ["id_rsa"] })).await;
    assert_eq!(run["block"], p["block"]);
    assert_eq!(git(&f.dir, &["diff", "--cached", "--name-only"]), "");

    // "Stage tất cả" bỏ qua tệp bí mật và báo lại.
    let all = f.post("/api/git/run", json!({ "repo": f.id, "wt": "", "op": "stage", "all": true })).await;
    assert_eq!(all["ok"], json!(true), "{all}");
    assert!(all["warn"][0].as_str().unwrap().starts_with("Skipping 2 untracked secret file(s)"), "{all}");
    assert_eq!(git(&f.dir, &["diff", "--cached", "--name-only"]), "notes.txt");

    // Nội dung tệp bí mật không đi qua route nào.
    let diff = f.get(&format!("/api/git/diff?{}&path=id_rsa", f.q(""))).await;
    assert_eq!(diff["secret"], json!(true));
    assert!(!diff.to_string().contains("OPENSSH"), "{diff}");
    let file = f.srv.api("GET", &format!("/api/git/file?{}&path=id_rsa", f.q("")), None).await;
    assert!(!format!("{file:?}").contains("OPENSSH"), "{file:?}");
    let view = http(f.port(), "GET", &format!("/git-view/{}/~/work/id_rsa", f.id), &[], None).await;
    assert_eq!(view.status, 403);
    assert_eq!(view.text(), "Secret file (.env, key, certificate…) — not shown here.");
    assert!(view.header("content-type").unwrap().starts_with("text/plain"));
    let view = http(f.port(), "GET", &format!("/git-view/{}/~/work/config/server.pem", f.id), &[], None).await;
    assert_eq!(view.status, 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_guards_and_static_files() {
    let f = fx(false).await;
    let port = f.port();
    let body = json!({ "items": [{ "repo": f.id, "wt": "" }] }).to_string();

    // POST phải mang X-Dev-Runner (trang web lạ không tự đặt được header này nếu không qua preflight).
    let r = http(port, "POST", "/api/git/review/summary", &[("Content-Type", "application/json")], Some(body.as_bytes())).await;
    assert_eq!(r.status, 403);
    assert_eq!(r.json(), json!({ "error": "Missing X-Dev-Runner header." }));
    let r = http(port, "POST", "/api/git/run", &[("X-Dev-Runner", "")], Some(b"{}")).await;
    assert_eq!(r.status, 403);
    let r = http(port, "POST", "/api/git/review/summary", &[("X-Dev-Runner", "1")], Some(body.as_bytes())).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-type").as_deref(), Some("application/json; charset=utf-8"));
    assert_eq!(r.header("cache-control").as_deref(), Some("no-store"));
    assert!(r.header("access-control-allow-origin").is_none());
    assert_eq!(r.json()["items"][0]["state"], json!("clean"));

    // Host lạ (DNS rebinding) bị từ chối, kể cả GET.
    for host in ["evil.example", "127.0.0.1", &format!("127.0.0.1:{}", port.wrapping_add(1)), &format!("evil.example:{port}")] {
        let r = http(port, "GET", "/api/git/repos", &[("Host", host)], None).await;
        assert_eq!(r.status, 403, "Host {host}");
        assert_eq!(r.json(), json!({ "error": "Host not allowed." }));
    }
    let r = http(port, "GET", "/api/git/repos", &[("Host", &format!("localhost:{port}"))], None).await;
    assert_eq!(r.status, 200);

    // Body quá cỡ và JSON hỏng → 400.
    let big = vec![b' '; 200_001];
    let r = http(port, "POST", "/api/git/run", &[("X-Dev-Runner", "1")], Some(&big)).await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json(), json!({ "error": "Request body too large." }));
    let r = http(port, "POST", "/api/git/run", &[("X-Dev-Runner", "1")], Some(b"{not json")).await;
    assert_eq!(r.status, 400);
    let r = http(port, "POST", "/api/git/nope", &[("X-Dev-Runner", "1")], Some(b"{}")).await;
    assert_eq!(r.status, 404);
    assert_eq!(r.json(), json!({ "error": "No such route." }));

    // Tệp tĩnh: git.html, review.html, ui/<tên>.(js|css) — không gì khác trong thư mục tools.
    for p in ["/", "/git.html", "/review.html"] {
        let r = http(port, "GET", p, &[], None).await;
        assert_eq!(r.status, 200, "{p}");
        assert_eq!(r.header("content-type").as_deref(), Some("text/html; charset=utf-8"), "{p}");
        assert_eq!(r.header("cache-control").as_deref(), Some("no-store"), "{p}");
        // Trang Review chạy trong khung của app (menorah://app): không được gửi header cấm nhúng.
        assert!(r.header("x-frame-options").is_none(), "{p}");
        assert!(!r.header("content-security-policy").unwrap_or_default().contains("frame-ancestors"), "{p}");
    }
    assert!(http(port, "GET", "/review.html", &[], None).await.text().contains("<title>review</title>"));
    let r = http(port, "GET", "/ui/app.js", &[], None).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type").as_deref(), Some("text/javascript; charset=utf-8"));
    assert_eq!(r.header("x-content-type-options").as_deref(), Some("nosniff"));
    assert_eq!(r.header("cache-control").as_deref(), Some("no-store"));
    assert_eq!(r.text(), "export const x = 1;\n");
    let r = http(port, "GET", "/ui/app.css", &[], None).await;
    assert_eq!((r.status, r.header("content-type").as_deref()), (200, Some("text/css; charset=utf-8")));
    for p in ["/ui/missing.js", "/ui/../secret.txt", "/ui/..%2Fsecret.txt", "/ui/.hidden.js", "/ui/sub/app.js", "/secret.txt", "/ui/app.js.map", "/xterm/xterm.js", "/vs/loader.js"] {
        let r = http(port, "GET", p, &[], None).await;
        assert_eq!(r.status, 404, "{p}");
    }

    // git-view: bản trên đĩa và bản trong một commit; luôn kèm CSP sandbox.
    write(&f.dir, "docs/page.html", "<h1>hi</h1>\n");
    let r = http(port, "GET", &format!("/git-view/{}/~/work/docs/page.html", f.id), &[], None).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.text(), "<h1>hi</h1>\n");
    assert!(r.header("content-security-policy").unwrap().starts_with("sandbox"));
    assert_eq!(r.header("x-content-type-options").as_deref(), Some("nosniff"));
    let sha = git(&f.dir, &["rev-parse", "HEAD"]);
    let r = http(port, "GET", &format!("/git-view/{}/~/{sha}/src/a.txt", f.id), &[], None).await;
    assert_eq!((r.status, r.text()), (200, A_TXT.to_string()));
    let r = http(port, "GET", &format!("/git-view/{}/~/{sha}/docs/page.html", f.id), &[], None).await;
    assert_eq!(r.status, 404);
    let r = http(port, "GET", &format!("/git-view/{}/~/work/.git/config", f.id), &[], None).await;
    assert!(r.status == 400 || r.status == 404, "{}", r.status);
    let r = http(port, "GET", &format!("/git-view/{}/~/work/..%2F..%2Fconf%2Fgit.json", f.id), &[], None).await;
    assert!(r.status == 400 || r.status == 404, "{}", r.status);
    assert!(!r.text().contains("extra"));

    // Server::api chạy cùng handler như một POST có X-Dev-Runner.
    let via_api = f.post("/api/git/review/summary", serde_json::from_str::<Value>(&body).unwrap()).await;
    assert_eq!(via_api["items"][0]["state"], json!("unreviewed"));
    assert_eq!(via_api["items"][0]["files"], json!(1));
    assert_eq!(f.srv.origin(), format!("http://127.0.0.1:{port}"));

    // Sau shutdown cổng không còn nhận kết nối mới.
    f.srv.shutdown();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_file_and_repo_settings() {
    let f = fx(true).await;
    let s = f.get(&format!("/api/git/settings?repo={}", f.id)).await;
    assert_eq!(s["effective"]["defaultBase"], json!("develop"));
    assert_eq!(s["effective"]["branchTemplate"], json!("{kind}/{stamp}_{slug}"));
    assert_eq!(s["settings"], json!({}));
    let s = f.post("/api/git/settings", json!({ "repo": f.id, "settings": { "defaultBase": "main", "copyFiles": [".env.local"], "acceptDefault": "pr" } })).await;
    assert_eq!(s["effective"]["defaultBase"], json!("main"));
    assert_eq!(s["settings"]["copyFiles"], json!([".env.local"]));
    // Ghi vào đúng tệp cấu hình tạm, dưới khoá là đường dẫn repo.
    let conf: Value = serde_json::from_str(&std::fs::read_to_string(&f.conf).unwrap()).unwrap();
    assert_eq!(conf["repoSettings"][&f.dir]["acceptDefault"], json!("pr"));
    assert_eq!(conf["extra"], json!([f.dir]));
    let e = f.post_err("/api/git/settings", json!({ "repo": f.id, "settings": { "copyFiles": ["../outside"] } })).await;
    assert_eq!(e.status, 400);
    let s = f.post("/api/git/settings", json!({ "repo": f.id, "settings": { "defaultBase": null } })).await;
    assert_eq!(s["effective"]["defaultBase"], json!("develop"));
    assert!(s["settings"].get("defaultBase").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn locate_maps_a_local_file_to_its_repo_and_worktree() {
    let f = fx(false).await;
    write(&f.dir, "docs/page.html", "<h1>hi</h1>\n");
    let fr = &f;
    let loc = |p: String| async move { fr.get(&format!("/api/git/locate?path={}", enc(&p))).await };
    assert_eq!(loc(format!("{}/docs/page.html", f.dir)).await, json!({ "repo": f.id, "wt": "", "path": "docs/page.html" }));

    // Worktree trong .worktrees/ của cây chính: gốc dài nhất (worktree) thắng.
    git(&f.dir, &["worktree", "add", "-q", "-b", "feat", ".worktrees/feat"]);
    let wt = format!("{}/.worktrees/feat", f.dir);
    write(&wt, "out/report.html", "<p>r</p>\n");
    assert_eq!(loc(format!("{wt}/out/report.html")).await, json!({ "repo": f.id, "wt": ".worktrees/feat", "path": "out/report.html" }));
    // Đường dẫn chưa chuẩn (`..`) vẫn ra đúng tệp.
    assert_eq!(loc(format!("{wt}/out/../out/report.html")).await["path"], json!("out/report.html"));

    // Ngoài mọi repo, không có, trong .git, tệp bí mật: {}.
    std::fs::write(f.root.join("loose.html"), "x").unwrap();
    assert_eq!(loc(f.root.join("loose.html").to_string_lossy().into_owned()).await, json!({}));
    assert_eq!(loc(format!("{}/docs/missing.html", f.dir)).await, json!({}));
    assert_eq!(loc(format!("{}/.git/HEAD", f.dir)).await, json!({}));
    write(&f.dir, ".env.html", "SECRET=1\n");
    assert_eq!(loc(format!("{}/.env.html", f.dir)).await, json!({}));
    assert_eq!(loc(format!("{}/docs", f.dir)).await, json!({}));

    let bad = f.get_err("/api/git/locate?path=docs%2Fpage.html").await;
    assert_eq!((bad.status, bad.message.as_str()), (400, "Invalid path."));
}
