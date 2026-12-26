// menorah-agentd — tệp chạy: bọc thư viện bằng giao thức của bản Go để thay thẳng được nó.
//
// stdin / stdout, mỗi dòng một JSON:
//
//   vào:  {"id":1,"op":"pty-start","a":{…}}   → ra: {"id":1,"result":…} | {"id":1,"error":"…"}
//   vào:  {"op":"pty-write","a":{…}}          (không có id = không trả lời)
//   ra:   {"ev":"data"|"exit"|"session"|"alert"|"ready"|"auto-accept"|"turn"|"status",…}
//
// stdin đóng (app thoát, crash, Force Quit) = tắt mọi phiên rồi thoát — không để agent mồ côi.
//
// Lệnh con (chạy bên trong phiên, xem hooks.rs):
//   menorah-agentd hook                    hook của Claude Code, payload ở stdin
//   menorah-agentd statusline              statusLine của Claude Code, payload ở stdin; không in gì
//   menorah-agentd codex-notify <payload>  notify của Codex, payload là tham số cuối

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use menorah_agentd::{run_subcommand, Agentd, Options};
use serde_json::{json, Value};

// Mọi dòng ra stdout đi qua đây — một dòng một lần ghi, không xen nhau giữa các luồng.
fn send(v: &Value) {
    let Ok(mut line) = serde_json::to_string(v) else { return };
    line.push('\n');
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

fn reply(agentd: &Agentd, id: i64, op: &str, a: Value) {
    let res = agentd.call_gated(op, a);
    if id != 0 {
        match res {
            Ok(result) => send(&json!({ "id": id, "result": result })),
            Err(error) => send(&json!({ "id": id, "error": error })),
        }
    }
    // Người xem gắn vào khi nhận trả lời pty-start; dữ liệu của phiên mới chỉ được đi sau đó.
    if op == "pty-start" {
        agentd.open_gates();
    }
}

// Op nhanh (ghi, đổi cỡ) chạy ngay trên vòng đọc để giữ thứ tự gõ phím; op đọc tệp chạy riêng
// để transcript lớn không chặn phím gõ của phiên khác.
fn dispatch(agentd: &Agentd, id: i64, op: String, a: Value) {
    match op.as_str() {
        "pty-write" | "pty-resize" | "pty-kill" | "pty-start" | "pty-peek" | "pty-auto" | "status" | "canvas" | "canvas-drop" | "init" | "limits-set" | "limits" => reply(agentd, id, &op, a),
        _ => {
            let agentd = agentd.clone();
            std::thread::spawn(move || reply(&agentd, id, &op, a));
        }
    }
}

fn parse_request(line: &[u8]) -> Option<(i64, String, Value)> {
    let v: Value = serde_json::from_slice(line).or_else(|_| serde_json::from_str(&String::from_utf8_lossy(line))).ok()?;
    let Value::Object(mut m) = v else { return None };
    let id = match m.get("id") {
        None | Some(Value::Null) => 0,
        Some(v) => v.as_i64()?,
    };
    let op = match m.get("op") {
        None | Some(Value::Null) => String::new(),
        Some(v) => v.as_str()?.to_string(),
    };
    Some((id, op, m.remove("a").unwrap_or(Value::Null)))
}

fn main() {
    let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    if let Some(code) = run_subcommand(&args) {
        std::process::exit(code);
    }

    let state_dir = std::env::var_os("MENORAH_AGENTD_STATE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("menorah-agentd"));
    let (agentd, events) = Agentd::start(Options {
        bin_dir: PathBuf::new(), // op `init` đặt sau
        hook_exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("menorah-agentd")),
        state_dir,
    });
    // Không mở được cổng context thì bản Go thoát 1 (lý do đã ghi ra stderr).
    if agentd.ready()["ctx"]["url"].as_str().unwrap_or("").is_empty() {
        std::process::exit(1);
    }
    // Sự kiện đầu tiên trên kênh là "ready".
    std::thread::spawn(move || {
        for ev in events {
            send(&ev.data);
        }
    });

    let mut input = BufReader::with_capacity(1 << 20, std::io::stdin().lock());
    let mut line = Vec::new();
    loop {
        line.clear();
        let res = input.read_until(b'\n', &mut line);
        if line.len() > 1 {
            match parse_request(&line) {
                Some((id, op, a)) => dispatch(&agentd, id, op, a),
                None => eprintln!("agentd: unreadable line: {}", String::from_utf8_lossy(&line[..line.len().min(80)])),
            }
        }
        match res {
            Ok(n) if n > 0 => {}
            Ok(_) => break,
            Err(e) => {
                eprintln!("agentd: stdin: {e}");
                break;
            }
        }
    }
    agentd.shutdown();
    std::process::exit(0);
}
