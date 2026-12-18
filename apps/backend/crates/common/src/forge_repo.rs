//! 連携先のリポジトリを指す `owner/name` の字の分け方と、owner の検め。
//!
//! owner の形はホストで違う。GitHub と Forgejo の owner は一段（`/` を含まない）。
//! GitLab の owner は入れ子の group を含む名前空間の全体（`group/sub`）で、多段になりうる。
//! どちらも「最後の `/` の前が owner、後ろが name」で分ける。一段のホストでは owner に
//! `/` が残れば断るので、二段の字の扱いは最初の `/` で分けていた頃と変わらない。
//!
//! 大文字小文字は変えずに保つ（比べ方は使う側が決める）。

/// GitLab の `host` の値。
pub const GITLAB_HOST: &str = "gitlab";

/// 多段の owner の段の数の上限。
///
/// task の側で選んだ保守的な値で、GitLab の上限そのものではない。
pub const MAX_NESTED_OWNER_SEGMENTS: usize = 20;

/// 多段の owner の全体（`/` を含む）の字の数の上限。task の側で選んだ値。
pub const MAX_NESTED_OWNER_LEN: usize = 255;

/// owner の形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerShape {
    /// 一段（GitHub・Forgejo。ホストを指定しないときも一段として扱う）。
    Single,
    /// 入れ子の名前空間（GitLab）。
    Nested,
}

impl OwnerShape {
    /// `host` の値から owner の形を決める。`gitlab` だけが多段で、ほか（未指定を含む）は一段。
    pub fn for_host(host: Option<&str>) -> Self {
        match host {
            Some(GITLAB_HOST) => Self::Nested,
            _ => Self::Single,
        }
    }

    /// owner がこの形として正しいか。
    pub fn accepts_owner(self, owner: &str) -> bool {
        match self {
            Self::Single => !owner.is_empty() && !owner.contains('/'),
            Self::Nested => is_valid_nested_owner(owner),
        }
    }
}

/// 多段の owner（GitLab の名前空間）として正しいか。
///
/// - 全体が空でなく、[`MAX_NESTED_OWNER_LEN`] 字以下、段は [`MAX_NESTED_OWNER_SEGMENTS`] 以下。
/// - `/` で割った各段が空でなく、`.` と `..` でない。
/// - 各段の字は ASCII の英数字と `_`・`-`・`.` だけ（`?`・`#`・`%`・空白・制御文字・
///   非 ASCII を断る）。GitLab のパスの規則そのものではなく、task の側の保守的な縛り。
pub fn is_valid_nested_owner(owner: &str) -> bool {
    if owner.is_empty() || owner.chars().count() > MAX_NESTED_OWNER_LEN {
        return false;
    }
    let mut segments = 0;
    for segment in owner.split('/') {
        segments += 1;
        if segments > MAX_NESTED_OWNER_SEGMENTS
            || segment.is_empty()
            || segment == "."
            || segment == ".."
            || !segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return false;
        }
    }
    true
}

/// `owner/name` を最後の `/` で owner と name に分ける。
///
/// name が空・owner が `shape` として正しくない・`/` が無いときは `None`。
/// 一段（[`OwnerShape::Single`]）では、二段でない字（`a/b/c` など）は `None`。
pub fn split_repo(raw: &str, shape: OwnerShape) -> Option<(&str, &str)> {
    let (owner, name) = raw.rsplit_once('/')?;
    (!name.is_empty() && shape.accepts_owner(owner)).then_some((owner, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_is_nested_only_for_gitlab() {
        assert_eq!(OwnerShape::for_host(Some("gitlab")), OwnerShape::Nested);
        for host in [
            None,
            Some("github"),
            Some("forgejo"),
            Some(""),
            Some("GitLab"),
        ] {
            assert_eq!(OwnerShape::for_host(host), OwnerShape::Single, "{host:?}");
        }
    }

    /// 一段のホストでは、最初の `/` で分けていた頃と同じ答えになる。
    #[test]
    fn single_owner_splits_like_before() {
        // 以前の検め: split_once('/') の後、owner と name が空でなく、name に `/` が無い。
        fn before(raw: &str) -> Option<(&str, &str)> {
            let (owner, name) = raw.split_once('/')?;
            (!owner.is_empty() && !name.is_empty() && !name.contains('/')).then_some((owner, name))
        }
        for raw in [
            "acme/app",
            "Acme/App.rs",
            "a/b",
            "acme",
            "acme/",
            "/app",
            "/",
            "",
            "a/b/c",
            "a//b",
            "//",
            "acme/app/",
            " acme/app ",
        ] {
            assert_eq!(split_repo(raw, OwnerShape::Single), before(raw), "{raw:?}");
        }
    }

    #[test]
    fn nested_owner_splits_at_the_last_slash() {
        assert_eq!(
            split_repo("group/sub/app", OwnerShape::Nested),
            Some(("group/sub", "app"))
        );
        assert_eq!(
            split_repo("group/app", OwnerShape::Nested),
            Some(("group", "app"))
        );
        // 大文字小文字は保つ。
        assert_eq!(
            split_repo("Group/Sub.x/App", OwnerShape::Nested),
            Some(("Group/Sub.x", "App"))
        );
        for raw in [
            "app",
            "group/",
            "/app",
            "group//app",
            "group/./app",
            "group/../app",
            "",
        ] {
            assert_eq!(split_repo(raw, OwnerShape::Nested), None, "{raw:?}");
        }
    }

    #[test]
    fn nested_owner_rejects_bad_segments_and_characters() {
        for owner in ["a/b", "a.b/c_d/e-f", "a/.hidden", "a/b..c", "0/9"] {
            assert!(is_valid_nested_owner(owner), "{owner:?}");
        }
        for owner in [
            "", "/a", "a/", "a//b", ".", "..", "a/./b", "a/../b", "a/b?c", "a/b#c", "a/b%2Fc",
            "a/b c", "a/b\tc", "a/b\nc", "a/日本", "a\\b",
        ] {
            assert!(!is_valid_nested_owner(owner), "{owner:?}");
        }
    }

    #[test]
    fn nested_owner_limits_segments_and_length() {
        let at_limit = vec!["g"; MAX_NESTED_OWNER_SEGMENTS].join("/");
        assert!(is_valid_nested_owner(&at_limit));
        let over = vec!["g"; MAX_NESTED_OWNER_SEGMENTS + 1].join("/");
        assert!(!is_valid_nested_owner(&over));

        let long = "a".repeat(MAX_NESTED_OWNER_LEN);
        assert!(is_valid_nested_owner(&long));
        assert!(!is_valid_nested_owner(&format!("{long}a")));
        let long_split = format!("{}/{}", "a".repeat(127), "b".repeat(128));
        assert_eq!(long_split.len(), MAX_NESTED_OWNER_LEN + 1);
        assert!(!is_valid_nested_owner(&long_split));
    }

    #[test]
    fn single_owner_accepts_any_non_empty_owner_without_slash() {
        // 一段の字の細かい検め（GitHub の owner の規則など）はホストごとの読み手が持つ。
        // ここでは以前の handler と同じく `/` の有無と空だけを見る。
        assert!(OwnerShape::Single.accepts_owner("acme"));
        assert!(OwnerShape::Single.accepts_owner("a b"));
        assert!(!OwnerShape::Single.accepts_owner(""));
        assert!(!OwnerShape::Single.accepts_owner("a/b"));
    }
}
