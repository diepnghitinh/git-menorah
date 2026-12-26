// Tên các agent tự viết của Claude Code: trường name trong frontmatter của <dir>/*.md.

use std::fs;
use std::path::Path;

use crate::js::{head_utf16, js_trim};

pub(crate) fn agent_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".md"))
        .take(200)
        .map(|e| {
            let text = fs::read(e.path()).map(|b| head_utf16(&String::from_utf8_lossy(&b), 8192)).unwrap_or_default();
            agent_name(&text)
        })
        .filter(|n| !n.is_empty())
        .collect()
}

/// `/^\uFEFF?---\r?\n([\s\S]*?)\r?\n---/`: khối frontmatter ở đầu tệp.
fn front_matter(text: &str) -> Option<&str> {
    let t = text.strip_prefix('\u{feff}').unwrap_or(text);
    let t = t.strip_prefix("---")?;
    let t = t.strip_prefix("\r\n").or_else(|| t.strip_prefix('\n'))?;
    let body = &t[..t.find("\n---")?];
    Some(body.strip_suffix('\r').unwrap_or(body))
}

/// `/^name:[ \t]*["']?([^"'\r\n]*?)["']?[ \t]*$/m` trên frontmatter: dòng `name:` đầu tiên khớp mẫu.
fn agent_name(text: &str) -> String {
    let Some(front) = front_matter(text) else { return String::new() };
    let blank = |c: char| c == ' ' || c == '\t';
    let quote = |c: char| c == '"' || c == '\'';
    for line in front.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let Some(rest) = line.strip_prefix("name:") else { continue };
        let rest = rest.trim_start_matches(blank).trim_end_matches(blank);
        let rest = rest.strip_prefix(quote).unwrap_or(rest);
        let rest = rest.strip_suffix(quote).unwrap_or(rest);
        if !rest.contains(quote) {
            return js_trim(rest).to_string();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_front_matter() {
        assert_eq!(agent_name("---\nname: code-reviewer\ndescription: x\n---\nbody"), "code-reviewer");
        assert_eq!(agent_name("\u{feff}---\r\nname: \"db.migrator\"  \r\ntools: Read\r\n---\r\n"), "db.migrator");
        assert_eq!(agent_name("---\ndescription: x\nname:   'spaced name'\t\n---"), "spaced name");
        assert_eq!(agent_name("---\nname: \" padded \"\n---"), "padded");
        // Dòng name hỏng kiểu thì xét dòng name sau.
        assert_eq!(agent_name("---\nname: a\"b\"c\nname: ok\n---"), "ok");
        // Không có frontmatter, hoặc name nằm ngoài frontmatter.
        assert_eq!(agent_name("name: nope\n---\n"), "");
        assert_eq!(agent_name("---\ndescription: x\n---\nname: nope\n"), "");
        assert_eq!(agent_name("---\n---\nname: nope"), "");
        assert_eq!(agent_name("---\n  name: indented\n---"), "");
        assert_eq!(agent_name("---\nname:\n---"), "");
    }

    #[test]
    fn reads_md_files_only() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.md"), "---\nname: alpha\n---\n").unwrap();
        fs::write(dir.path().join("b.txt"), "---\nname: beta\n---\n").unwrap();
        fs::write(dir.path().join("c.md"), "no front matter").unwrap();
        assert_eq!(agent_files(dir.path()), vec!["alpha".to_string()]);
        assert!(agent_files(&dir.path().join("missing")).is_empty());
    }
}
