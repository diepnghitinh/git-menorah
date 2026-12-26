//! Remote SSH trên host đã đăng nhập: fetch dùng tài khoản trước, bị từ chối mới về SSH của máy.
//! `git` giả đứng đầu PATH ghi lại tham số của các lệnh nối mạng — không chạm mạng.
#![cfg(unix)]
mod common;

use menorah_git::{start, Options, Server};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;

const FAKE: &str = r#"#!/bin/sh
net=; acct=
for a in "$@"; do
  case "$a" in
    fetch|clone) net=1 ;;
    url.https://me@git.test/*.insteadOf=git@git.test:*) acct=1 ;;
  esac
done
if [ -n "$net" ]; then
  if [ -n "$acct" ]; then
    echo account >> "$0.log"
    [ -e "$0.deny" ] || exit 0
    echo "remote: Repository not found." >&2
    echo "fatal: repository 'https://git.test/o/r.git/' not found" >&2
    exit 128
  fi
  echo plain >> "$0.log"
  echo "git@git.test: Permission denied (publickey)." >&2
  exit 128
fi
PATH="${PATH#*:}" exec git "$@"
"#;

async fn server(f: &common::Fx, bin: &std::path::Path) -> Server {
    let conf = f.root.join("conf2.json");
    let account = json!({ "id": "a1", "service": "other", "host": "git.test", "username": "me", "email": "", "name": "", "protocol": "ssh", "addedAt": 1 });
    std::fs::write(&conf, json!({ "extra": [f.dir], "accounts": [account] }).to_string()).unwrap();
    start(Options { ports: vec![0], tools_dir: f.root.join("tools"), conf_path: Some(conf), path_extra: vec![bin.to_path_buf()], ..Default::default() }).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_remote_uses_the_signed_in_account() {
    let f = common::fx(false).await;
    common::git(&f.dir, &["remote", "add", "origin", "git@git.test:o/r.git"]);
    let bin = f.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("git");
    std::fs::write(&exe, FAKE).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let log = || {
        let t = std::fs::read_to_string(bin.join("git.log")).unwrap_or_default();
        let _ = std::fs::remove_file(bin.join("git.log"));
        t
    };
    let srv = server(&f, &bin).await;
    let post = |path: &'static str, b: Value| srv.api("POST", path, Some(b));

    let r = post("/api/git/run", json!({ "repo": f.id, "op": "fetch" })).await.unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(log(), "account\n");

    // Tài khoản không có quyền: chạy lại bằng SSH, output nói rõ cả hai lần.
    std::fs::write(bin.join("git.deny"), "").unwrap();
    let r = post("/api/git/run", json!({ "repo": f.id, "op": "fetch" })).await.unwrap();
    let out = r["steps"][0]["out"].as_str().unwrap();
    assert_eq!(r["ok"], false);
    assert_eq!(log(), "account\nplain\n");
    assert!(out.contains("me on git.test") && out.contains("Permission denied (publickey)"), "{out}");

    // Clone URL SSH đi cùng đường.
    let job = post("/api/git/clone", json!({ "url": "git@git.test:o/r.git", "parent": f.root.to_string_lossy(), "name": "c" })).await.unwrap();
    let path = format!("/api/git/clone?job={}", job["id"].as_str().unwrap());
    let mut j = Value::Null;
    for _ in 0..100 {
        j = srv.api("GET", &path, None).await.unwrap();
        if j["done"] == true {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(j["done"], true);
    assert_eq!(log(), "account\nplain\n");
    assert!(j["error"].as_str().unwrap().contains("me on git.test"), "{j}");

    // Cấu hình repo giữ nguyên.
    assert_eq!(common::git(&f.dir, &["remote", "get-url", "origin"]), "git@git.test:o/r.git");
    srv.shutdown();
}
