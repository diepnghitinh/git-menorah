//! Các luật chặn dùng chung: nhánh được bảo vệ, tệp bí mật, tên worktree, SHA.
//!
//! Luật gitflow chặn ở server chứ không chỉ ở trang:
//!   • không bao giờ force push — không có đường nào ghép ra `--force` hay refspec `+`;
//!   • không merge `develop` vào main/staging/prod; ở repo sản phẩm, các nhánh đó chỉ nhận qua
//!     pull request nên trang cũng không merge vào, không push lên chúng;
//!   • rebase chỉ khi mọi commit bị viết lại chưa lên remote nào;
//!   • merge/pull/rebase cần cây sạch (tệp đã theo dõi);
//!   • commit không đi thẳng vào main/staging/prod của repo sản phẩm; không có amend;
//!   • diff không hiện nội dung tệp bí mật (`SECRET_RE`) — chỉ báo tên tệp.

use crate::util::re;

pub(crate) fn is_protected(name: &str) -> bool {
    matches!(name, "main" | "master" | "staging" | "prod" | "production")
}

pub(crate) fn is_shared(name: &str) -> bool {
    name == "develop" || is_protected(name)
}

// Nhận diện theo tên tệp — chỉ là lưới thô, không thay được .gitignore. Mẫu `.env.example`
// (và sample/template/dist) là tệp mẫu để commit, không tính là bí mật.
pub(crate) fn is_secret(p: &str) -> bool {
    let secret = re!(r"(?i)(^|/)(\.env(rc|\.[^/]*)?|\.npmrc|\.pgpass|\.netrc|\.htpasswd|id_(rsa|dsa|ecdsa|ed25519)(\.pub)?|tokens?\.json|\.docker/config\.json|[^/]*(secret|credential)[^/]*)$|\.(pem|key|p8|p12|pfx|ppk|crt|cer|der|jks|keystore|kdbx|tfvars|tfvars\.json|tfstate|tfstate\.backup)$");
    let ok = re!(r"(?i)(^|/)\.env\.(example|sample|template|dist)$");
    secret.is_match(p) && !ok.is_match(p)
}

/// `/^[0-9a-f]{7,40}$/`
pub(crate) fn is_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Tên thư mục worktree: `/^(?![.-])[A-Za-z0-9._-]+$/` — không mở đầu bằng `.` hay `-`.
pub(crate) fn is_worktree_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(['.', '-'])
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Một phần đường dẫn tương đối không hợp lệ: rỗng, `.`, `..`, `.git`, có NUL hay `\`.
pub(crate) fn bad_part(x: &str) -> bool {
    x.is_empty() || x == "." || x == ".." || x == ".git" || x.contains('\0') || x.contains('\\')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets() {
        for p in [".env", "a/.env.local", ".envrc", "x/.npmrc", "id_rsa", "id_ed25519.pub", "token.json", "tokens.json",
            ".docker/config.json", "my-secret.txt", "a/Credentials.yml", "cert.PEM", "x.key", "prod.tfvars", "a.tfstate.backup"] {
            assert!(is_secret(p), "{p}");
        }
        for p in [".env.example", "a/.env.sample", ".env.template", ".env.dist", "src/main.rs", "environment.ts", "keys.txt", "secret/readme.md"] {
            assert!(!is_secret(p), "{p}");
        }
    }

    #[test]
    fn names() {
        assert!(is_worktree_name("a.b_c-1"));
        for n in ["", ".a", "-a", "a/b", "a b", "a\n"] {
            assert!(!is_worktree_name(n), "{n:?}");
        }
        assert!(is_sha("abcdef1"));
        assert!(!is_sha("ABCDEF1"));
        assert!(!is_sha("abc"));
    }
}
