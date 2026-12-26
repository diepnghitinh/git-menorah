//! `pick-repo` với một `claude` giả: tệp riêng vì CLAUDE_BIN là biến môi trường của cả tiến trình.
#![cfg(unix)]
mod common;
use common::*;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn picks_only_among_the_given_repositories() {
    let f = fx(false).await;
    let mk = |rel: &str| {
        let dir = f.root.join(rel).to_string_lossy().to_string();
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        write(&dir, "README.md", &format!("readme of {rel}"));
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", &format!("commit in {rel}")]);
        dir
    };
    let (shop, api, web, out) = (mk("shop"), mk("shop/api"), mk("shop/web"), mk("unlisted"));
    let conf = json!({ "groups": [{ "id": "g", "name": "Shop", "path": shop, "repos": [shop, api, web] }] });
    std::fs::write(&f.conf, conf.to_string()).unwrap();
    let opts = menorah_git::Options { ports: vec![0], tools_dir: f.root.join("tools"), conf_path: Some(f.conf.clone()), ..Default::default() };
    let srv = menorah_git::start(opts).await.unwrap();

    // claude giả: ghi lại đầu vào, trả nội dung tệp `answer`.
    let (bin, seen, answer) = (f.root.join("claude"), f.root.join("seen.txt"), f.root.join("answer.json"));
    std::fs::write(&bin, format!("#!/bin/sh\ncat > '{}'\ncat '{}'\n", seen.display(), answer.display())).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("CLAUDE_BIN", &bin);
    let say = |v: Value| std::fs::write(&answer, json!({ "is_error": false, "structured_output": v }).to_string()).unwrap();
    let ask = |prompt: &str, repos: Value| srv.api("POST", "/api/git/pick-repo", Some(json!({ "prompt": prompt, "repos": repos })));

    say(json!({ "repo": 2, "reason": "The  login\nroute is here." }));
    let r = ask("fix the login route", json!([shop, api, web, out])).await.unwrap();
    assert_eq!(r, json!({ "path": api, "reason": "The login route is here." }));
    let input = std::fs::read_to_string(&seen).unwrap();
    for want in ["[1] shop (project Shop)", "[2] api (project Shop)", "[3] web (project Shop)", "readme of shop/api", "commit in shop/web", "fix the login route"] {
        assert!(input.contains(want), "{want} is missing from: {input}");
    }
    assert!(!input.contains("unlisted"), "a folder outside the list is never read: {input}");

    // Không đủ căn cứ, hoặc số ngoài danh sách → không chọn bừa.
    for n in [0, 4, -1] {
        say(json!({ "repo": n, "reason": "Which app?" }));
        assert_eq!(ask("fix it", json!([shop, api, web])).await.unwrap(), json!({ "path": null, "reason": "Which app?" }));
    }
    // Một repo thì không cần hỏi; không có việc hoặc không có repo thì báo lỗi.
    std::fs::remove_file(&seen).unwrap();
    assert_eq!(ask("x", json!([web])).await.unwrap()["path"], json!(web));
    assert!(ask("  ", json!([api, web])).await.is_err());
    assert!(ask("x", json!([out])).await.is_err());
    assert!(!seen.exists());
    // CLI hỏng → lỗi rõ ràng.
    std::fs::write(&answer, json!({ "is_error": true, "result": "Not logged in" }).to_string()).unwrap();
    assert_eq!(ask("x", json!([api, web])).await.unwrap_err().message, "Not logged in");
    srv.shutdown();
}
