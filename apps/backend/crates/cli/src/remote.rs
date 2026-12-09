//! git の `origin` と、プロジェクトの連携先（GitHub・Forgejo）の照合。
//!
//! `task init` が候補を出すのにだけ使う。解釈できない形は「一致なし」で、エラーにしない。
//! owner / name だけで比べると、別のホストの同名のリポジトリを連携と取り違えるので、
//! ホスト（とポート・Web のサブパス）を連携の `host_url` と突き合わせる。

use std::path::Path;

use payload::forge::TaskForgeRepository;
use reqwest::Url;

/// `origin` の URL を、ホストとパスに分けたもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRemote {
    /// 小文字にしたホスト名
    pub host: String,
    /// HTTPS の既定（443）でないポート。SCP 形式は `None`
    pub port: Option<u16>,
    /// 先頭の `/` と、末尾の `/` 1 つ・`.git` 1 つを落としたパス（`git/o/n` のように丸ごと）
    pub path: String,
    /// `git@host:path` の形か
    pub scp: bool,
}

fn is_name(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_host(value: &str) -> bool {
    !value.is_empty()
        && value.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// 末尾の `/` 1 つと `.git` 1 つを落とす。2 要素以上で、どの要素も名前の形でなければ `None`。
fn repo_path(path: &str) -> Option<String> {
    let path = path.strip_suffix('/').unwrap_or(path);
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments: Vec<&str> = path.split('/').collect();
    (segments.len() >= 2 && segments.iter().all(|s| is_name(s))).then(|| path.to_string())
}

/// `https://{host[:port]}/{path}(.git)` と `git@{host}:{path}(.git)` だけを読む。
pub fn parse_git_remote(url: &str) -> Option<GitRemote> {
    if let Some((host, path)) = url
        .strip_prefix("git@")
        .and_then(|rest| rest.split_once(':'))
    {
        if !is_host(host) {
            return None;
        }
        return Some(GitRemote {
            host: host.to_ascii_lowercase(),
            port: None,
            path: repo_path(path)?,
            scp: true,
        });
    }
    // ホストは文字列の前方一致ではなく、URL として解釈して比べる
    // （`https://github.com@evil.example/o/n` の host は `evil.example`）
    let parsed = Url::parse(url).ok()?;
    if parsed.scheme() != "https" || parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    Some(GitRemote {
        host: parsed.host_str()?.to_ascii_lowercase(),
        port: parsed.port(),
        path: repo_path(parsed.path().strip_prefix('/')?)?,
        scp: false,
    })
}

/// プロジェクトの連携先が、その remote のリポジトリか。owner / name は大文字小文字を区別しない。
///
/// HTTPS はホスト・ポートが `host_url` と同じで、パスが `host_url` のパスの下のちょうど
/// `owner/name` のときだけ一致する。SCP 形式はホストが同じで、パスがちょうど `owner/name`
/// のとき一致する（SSH のパスに Web のサブパスは付かない）。
pub fn matches(remote: &GitRemote, candidate: &TaskForgeRepository) -> bool {
    if !matches!(candidate.host.as_str(), "github" | "forgejo") {
        return false;
    }
    let Ok(host_url) = Url::parse(&candidate.host_url) else {
        return false;
    };
    if !host_url
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case(&remote.host))
    {
        return false;
    }
    let rest = if remote.scp {
        remote.path.as_str()
    } else {
        if host_url.scheme() != "https" || host_url.port() != remote.port {
            return false;
        }
        let base = host_url.path().trim_matches('/');
        let rest = if base.is_empty() {
            Some(remote.path.as_str())
        } else {
            remote
                .path
                .strip_prefix(base)
                .and_then(|rest| rest.strip_prefix('/'))
        };
        let Some(rest) = rest else {
            return false;
        };
        rest
    };
    // 最後の `/` で分ける。名前空間は一段とは限らない（GitLab の入れ子の group は
    // `group/sub` が owner になる）。GitHub と Forgejo の owner は一段なので、段が多い path は
    // owner が合わず一致しない
    rest.rsplit_once('/').is_some_and(|(owner, name)| {
        owner.eq_ignore_ascii_case(&candidate.repo_owner)
            && name.eq_ignore_ascii_case(&candidate.repo_name)
    })
}

/// `origin` の URL。git が無い・origin が無い・失敗は `None`。シェルは通さない。
pub fn origin_url(git_root: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(git_root)
        .args(["remote", "get-url", "origin"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!url.is_empty()).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn https(host: &str, port: Option<u16>, path: &str) -> GitRemote {
        GitRemote {
            host: host.into(),
            port,
            path: path.into(),
            scp: false,
        }
    }

    fn scp(host: &str, path: &str) -> GitRemote {
        GitRemote {
            host: host.into(),
            port: None,
            path: path.into(),
            scp: true,
        }
    }

    #[test]
    fn reads_the_https_and_scp_forms_of_any_host() {
        for url in [
            "https://github.com/o/n",
            "https://github.com/o/n.git",
            "https://github.com/o/n/",
            "https://user:pw@github.com/o/n.git",
            "https://GitHub.com/o/n",
        ] {
            assert_eq!(
                parse_git_remote(url),
                Some(https("github.com", None, "o/n")),
                "{url}"
            );
        }
        for url in ["git@github.com:o/n.git", "git@github.com:o/n"] {
            assert_eq!(
                parse_git_remote(url),
                Some(scp("github.com", "o/n")),
                "{url}"
            );
        }
        assert_eq!(
            parse_git_remote("https://code.koyori.app/o/n.git"),
            Some(https("code.koyori.app", None, "o/n"))
        );
        assert_eq!(
            parse_git_remote("https://code.koyori.app:8443/o/n.git"),
            Some(https("code.koyori.app", Some(8443), "o/n"))
        );
        assert_eq!(
            parse_git_remote("git@code.koyori.app:o/n.git"),
            Some(scp("code.koyori.app", "o/n"))
        );
        // パスは丸ごと持つ（Web のサブパスはまだ分けない）
        assert_eq!(
            parse_git_remote("https://example.org/git/o/n.git"),
            Some(https("example.org", None, "git/o/n"))
        );
    }

    #[test]
    fn refuses_other_shapes() {
        for url in [
            "http://github.com/o/n",
            "ssh://git@github.com/o/n",
            "git://github.com/o/n",
            "https://github.com/o",
            "https://github.com/o/n?x=1",
            "https://github.com/o/n#x",
            "https://github.com/o/.git",
            "https://github.com/../n",
            "git@github.com:o",
            "git@github.com:../n",
            "git@github.com:o/n x",
            "git@github.com:/o/n",
            "git@evil/example:o/n",
            "git@:o/n",
            "",
            "../o/n",
            "o/n",
        ] {
            assert_eq!(parse_git_remote(url), None, "{url}");
        }
    }

    fn linked(host: &str, host_url: &str, owner: &str, name: &str) -> TaskForgeRepository {
        TaskForgeRepository {
            host: host.into(),
            host_url: host_url.into(),
            repo_owner: owner.into(),
            repo_name: name.into(),
            html_url: format!("{host_url}/{owner}/{name}"),
        }
    }

    fn matches_url(url: &str, candidate: &TaskForgeRepository) -> bool {
        matches(&parse_git_remote(url).expect(url), candidate)
    }

    #[test]
    fn matches_owner_and_name_without_case_only_on_the_same_host() {
        let github = linked("github", "https://github.com", "koyori-app", "task");
        assert!(matches_url(
            "https://github.com/Koyori-App/Task.git",
            &github
        ));
        assert!(matches_url("git@github.com:koyori-app/task.git", &github));
        assert!(!matches_url("https://github.com/koyori-app/other", &github));
        for url in [
            "https://github.com.evil.example/koyori-app/task",
            "https://github.com@evil.example/koyori-app/task",
            "https://evil.example/github.com/koyori-app/task",
            "https://www.github.com/koyori-app/task",
            "https://github.com:8443/koyori-app/task",
            "https://github.com/koyori-app/task/extra",
            "git@github.com.evil.example:koyori-app/task",
            "git@gitlab.com:koyori-app/task",
        ] {
            assert!(!matches_url(url, &github), "{url}");
        }
        assert!(!matches_url(
            "https://github.com/koyori-app/task",
            &linked("gitlab", "https://github.com", "koyori-app", "task")
        ));
        assert!(!matches_url(
            "https://github.com/koyori-app/task",
            &linked("github", "https://github.example.com", "koyori-app", "task")
        ));
    }

    #[test]
    fn matches_forgejo_by_host_port_and_subpath() {
        let root = linked("forgejo", "https://code.koyori.app", "o", "n");
        assert!(matches_url("https://code.koyori.app/o/n.git", &root));
        assert!(matches_url("git@code.koyori.app:o/n.git", &root));
        assert!(!matches_url("https://code.koyori.app:8443/o/n.git", &root));
        assert!(!matches_url("https://other.koyori.app/o/n.git", &root));
        let port = linked("forgejo", "https://code.koyori.app:8443", "o", "n");
        assert!(matches_url("https://code.koyori.app:8443/o/n.git", &port));
        assert!(!matches_url("https://code.koyori.app/o/n.git", &port));

        // サブパス配置
        let sub = linked("forgejo", "https://example.org/git", "o", "n");
        assert!(matches_url("https://example.org/git/o/n.git", &sub));
        assert!(!matches_url("https://example.org/o/n.git", &sub));
        assert!(!matches_url("https://example.org/gitx/o/n.git", &sub));
        // SSH のパスに Web のサブパスは付かない
        assert!(matches_url("git@example.org:o/n.git", &sub));
        assert!(!matches_url("git@example.org:git/o/n.git", &sub));
        // ルート配置の連携には、サブパスの下の URL は一致しない
        assert!(!matches_url(
            "https://example.org/git/o/n.git",
            &linked("forgejo", "https://example.org", "o", "n")
        ));
        assert!(!matches_url(
            "https://example.org/git/o/n.git",
            &linked("forgejo", "https://example.org/git", "git", "o")
        ));
        // 対照: ルート配置
        assert!(matches_url(
            "https://example.org/o/n.git",
            &linked("forgejo", "https://example.org", "o", "n")
        ));
    }

    /// 決まった種から作る擬似乱数（xorshift）。失敗した組を再現できるよう種を固定する。
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn pick(&mut self, alphabet: &[u8], len: std::ops::RangeInclusive<usize>) -> String {
            let span = (len.end() - len.start() + 1) as u64;
            let n = len.start() + (self.next() % span) as usize;
            (0..n)
                .map(|_| alphabet[(self.next() % alphabet.len() as u64) as usize] as char)
                .collect()
        }
    }

    #[test]
    fn random_remotes_round_trip() {
        const LABEL: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789-";
        const TLD: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
        const NAME: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..500 {
            let labels = (rng.next() % 3) as usize;
            let mut host: Vec<String> = (0..labels).map(|_| rng.pick(LABEL, 1..=8)).collect();
            // 数字だけの最後のラベルは IPv4 として読まれるので、英字にする
            host.push(rng.pick(TLD, 2..=6));
            let host = host.join(".");
            let port = match rng.next() % 3 {
                0 => None,
                _ => Some(1024 + (rng.next() % 60000) as u16),
            };
            let owner = rng.pick(NAME, 1..=12);
            let name = rng.pick(NAME, 1..=12);
            let candidate = linked(
                "forgejo",
                &match port {
                    Some(port) => format!("https://{host}:{port}"),
                    None => format!("https://{host}"),
                },
                &owner,
                &name,
            );

            let authority = match port {
                Some(port) => format!("{host}:{port}"),
                None => host.clone(),
            };
            let url = format!("https://{authority}/{owner}/{name}.git");
            assert_eq!(
                parse_git_remote(&url),
                Some(https(&host, port, &format!("{owner}/{name}"))),
                "{url}"
            );
            assert!(matches_url(&url, &candidate), "{url}");

            let url = format!("git@{host}:{owner}/{name}.git");
            assert_eq!(
                parse_git_remote(&url),
                Some(scp(&host, &format!("{owner}/{name}"))),
                "{url}"
            );
            assert!(matches_url(&url, &candidate), "{url}");
        }
    }
}
