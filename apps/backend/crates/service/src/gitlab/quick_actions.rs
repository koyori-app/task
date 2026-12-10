//! GitLab へ送る本文と題から、quick action として実行される形を無くす。
//!
//! GitLab は API で説明を更新するときや note を投稿するときも quick action を実行する
//! （v19.1.0-ee の `app/services/issuable_base_service.rb`）。そのまま送ると、タスクを編集できる
//! 人が `/move` や `/make_confidential` を Bot の権限で実行できる。利用者の字を GitLab へ送る所は
//! どれもここを通す。
//!
//! GitLab の抽出（`lib/gitlab/quick_actions/extractor.rb`）は、`\r` を全て消してから、行頭の
//! `/名前`（直後が空白か行末）を最上位の段落の中で拾う。Markdown の解し方が食い違うと穴になるので、
//! code block や引用の中かは見分けず、字下げした行も逃がす。命令の一覧でも絞らない。
//! `/usr/bin` のような path は、名前の直後が空白でも行末でもないので当たらない。

/// 行が「空白、`\` の並び、`/`、名前（`/` と空白以外の並び）、空白か行末」なら、`\` の始まる位置と
/// 数を返す。今の GitLab の名前は英字と `_` だけだが、後の版で数字や `-` が入っても穴にならない
/// ように広く取る。
fn command_line(line: &str) -> Option<(usize, usize)> {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    let slashes = rest.len() - rest.trim_start_matches('\\').len();
    let command = rest[slashes..].strip_prefix('/')?;
    let end = command
        .find(|c: char| c == '/' || c.is_whitespace())
        .unwrap_or(command.len());
    let terminated = command[end..]
        .chars()
        .next()
        .is_none_or(char::is_whitespace);
    (end > 0 && terminated).then_some((indent, slashes))
}

fn map_lines(body: &str, f: impl Fn(&str) -> String) -> String {
    body.split('\n').map(f).collect::<Vec<_>>().join("\n")
}

/// 本文を GitLab へ送る形にする。改行は LF に揃え、残る `\r` と他の制御文字（tab を除く）を落とし
/// てから、命令の形の行に `\` を 1 つ足す（Markdown の表示は変わらない）。
pub fn escape_body(body: &str) -> String {
    let body: String = body
        .replace("\r\n", "\n")
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect();
    map_lines(&body, |line| match command_line(line) {
        Some((indent, _)) => format!("{}\\{}", &line[..indent], &line[indent..]),
        None => line.to_string(),
    })
}

/// [`escape_body`] で足した `\` を 1 つ外す。
pub fn unescape_body(body: &str) -> String {
    map_lines(body, |line| match command_line(line) {
        Some((indent, slashes)) if slashes > 0 => {
            format!("{}{}", &line[..indent], &line[indent + 1..])
        }
        _ => line.to_string(),
    })
}

/// 題は 1 行にする。改行と他の制御文字は空白にする。
pub fn single_line(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GitLab の抽出の写し（`\r` を消し、行頭の `/名前` を拾う）。段落の中かは問わない。
    fn gitlab_would_run(body: &str) -> bool {
        body.replace('\r', "").split('\n').any(|line| {
            line.strip_prefix('/').is_some_and(|command| {
                let name = command
                    .split(char::is_whitespace)
                    .next()
                    .unwrap_or_default();
                !name.is_empty() && !name.contains('/')
            })
        })
    }

    #[test]
    fn commands_are_neutralised_and_restored_byte_for_byte() {
        let body = "/make_confidential\n/Move group/other\n/assign @x\n/CLOSE\n  /close\n\
                    ```\n/label ~a\n```\n> /due tomorrow\n\\/close\n\\\\/reopen now\n\
                    /usr/bin\n// comment\n/ alone\n／close\ntext /close\n/target_branch\tmain\n\
                    /v2-next now\n/1up\n";
        let escaped = escape_body(body);
        assert_eq!(
            escaped,
            "\\/make_confidential\n\\/Move group/other\n\\/assign @x\n\\/CLOSE\n  \\/close\n\
             ```\n\\/label ~a\n```\n> /due tomorrow\n\\\\/close\n\\\\\\/reopen now\n\
             /usr/bin\n// comment\n/ alone\n／close\ntext /close\n\\/target_branch\tmain\n\
             \\/v2-next now\n\\/1up\n"
        );
        assert!(gitlab_would_run(body));
        assert!(!gitlab_would_run(&escaped), "{escaped}");
        assert_eq!(unescape_body(&escaped), body);
        // 戻してから逃がしても同じ字になる（跳ね返りの比べが止まる）
        assert_eq!(escape_body(&unescape_body(&escaped)), escaped);
    }

    #[test]
    fn carriage_returns_and_control_characters_cannot_hide_a_command() {
        for hidden in [
            "/mo\rve a/b",
            "/\rmove a/b",
            "\r/move a/b",
            "text\r\n/move a/b\r\n",
            "/mo\u{0}ve a/b",
            "/mo\u{b}ve a/b",
            "\u{c}/move a/b",
        ] {
            let escaped = escape_body(hidden);
            assert!(!gitlab_would_run(&escaped), "{hidden:?} -> {escaped:?}");
            assert!(
                !escaped
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t'),
                "{escaped:?}"
            );
        }
        assert_eq!(escape_body("a\r\nb\tc"), "a\nb\tc");
    }

    #[test]
    fn a_title_is_a_single_line() {
        assert_eq!(single_line("a\r\n/close\u{0}b"), "a  /close b");
        assert_eq!(single_line("題 /close"), "題 /close");
    }
}
