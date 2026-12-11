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

/// `@` の後ろに挟む、見えない幅ゼロの空白（U+200B）。
const BREAK: char = '\u{200B}';

/// `@` を指す実体参照なら、その長さ。数値の参照は `;` が無くても HTML の解し方では `@` になる。
fn at_entity(rest: &str) -> Option<usize> {
    if rest.starts_with("&commat;") {
        return Some("&commat;".len());
    }
    let number = rest.strip_prefix("&#")?;
    let (number, radix, digits) = match number.strip_prefix(['x', 'X']) {
        Some(hex) => (hex, 16, "40"),
        None => (number, 10, "64"),
    };
    let after = number.trim_start_matches('0').strip_prefix(digits)?;
    if after.chars().next().is_some_and(|c| c.is_digit(radix)) {
        return None;
    }
    let after = after.strip_prefix(';').unwrap_or(after);
    Some(rest.len() - after.len())
}

/// この `@` が mention にならないと言い切れるか。言い切れない形は `false`（挟む側に倒す）。
///
/// 直後が無い・空白・ASCII でない字なら、名前（ASCII の字で始まる）が続かない。ASCII の記号は
/// Markdown や HTML の解し方で名前の字とつながりうる。それ以外は email の形だけを通す
fn never_mentions(before: &str, after: &str) -> bool {
    after
        .chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || !c.is_ascii())
        || is_email(before, after)
}

/// `@` の前後が、解した後も 1 つの字の並びに残る email の形か。
///
/// GitLab は Markdown と HTML を解き、参照を link にした後の DOM の字ごとに mention を照らす
/// （v19.1.0-ee の `lib/banzai/filter/references/reference_filter.rb`）。直前の英数字が実体参照
/// （`&#32`）の一部だったり、参照や link になって別の node に移ったりすると、`(?<!\w)` は効かない。
/// そこで、前の部分は記号の列から始まらず参照にも見えない並び、後ろは `.` を含む domain に限る
fn is_email(before: &str, after: &str) -> bool {
    let head = before.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || "._+-".contains(c));
    let local = &before[head.len()..];
    if !local.ends_with(|c: char| c.is_ascii_alphanumeric())
        || head
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii() && !c.is_whitespace() && c != '(')
        // 自動の link が `@` の手前で切れうる
        || local.to_ascii_lowercase().contains("www.")
        || looks_like_reference(local)
    {
        return false;
    }
    let end = after
        .find(|c: char| !(c.is_ascii_alphanumeric() || "._-/".contains(c)))
        .unwrap_or(after.len());
    let domain = after[..end].trim_end_matches('.');
    domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// 記号なしで link になる参照: commit の SHA と、外部の課題管理の番号（`ABC-12`）。
fn looks_like_reference(word: &str) -> bool {
    let sha = word.len() >= 7 && word.chars().all(|c| c.is_ascii_hexdigit());
    let key = word.rsplit_once('-').is_some_and(|(key, number)| {
        key.starts_with(|c: char| c.is_ascii_uppercase())
            && !number.is_empty()
            && number.chars().all(|c| c.is_ascii_digit())
    });
    sha || key
}

/// `@` が通知にならないようにする。mention になりうる `@`（と `@` を指す実体参照）の直後に
/// U+200B を挟む。
///
/// GitLab の mention は `@` の直後に名前の字（ASCII の英数字・`_`・`.`）が続く時だけ当たる
/// （v19.1.0-ee の `app/models/user.rb` の `reference_pattern` と `lib/gitlab/path_regex.rb`）。
/// Markdown の `\@` は、raw HTML の block の中では解かれず当たるので使わない。この形は、
/// どの文脈でも字を足すだけで効き、元から `\` の付いた `@` も当たらないままになる。
fn silence_mentions(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(c) = rest.chars().next() {
        let at = if c == '@' { Some(1) } else { at_entity(rest) };
        let len = at.unwrap_or(c.len_utf8());
        let before = &body[..body.len() - rest.len()];
        out.push_str(&rest[..len]);
        rest = &rest[len..];
        if at.is_some() && !rest.starts_with(BREAK) && !never_mentions(before, rest) {
            out.push(BREAK);
        }
    }
    out
}

/// MR の note として送る形にする。quick action を逃がし、`@` の通知を無くす。
///
/// Issue の書き戻しには使わない（利用者が GitLab の人を呼ぶ書き方を本文に持つことがある）。
pub fn escape_note(body: &str) -> String {
    silence_mentions(&escape_body(body))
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

    /// GitLab の mention の照合の写し。実体参照を戻し、前が語の字でない `@` の後の名前の字を見る。
    fn gitlab_would_mention(body: &str) -> bool {
        let decoded = ["&commat;", "&#64;", "&#064;", "&#x40;", "&#X040;", "&#64"]
            .iter()
            .fold(body.to_string(), |s, entity| s.replace(entity, "@"));
        let chars: Vec<char> = decoded.chars().collect();
        (0..chars.len()).any(|i| {
            chars[i] == '@'
                && (i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_'))
                && chars
                    .get(i + 1)
                    .is_some_and(|&c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        })
    }

    #[test]
    fn mentions_are_silenced_in_every_form() {
        for body in [
            "@all",
            "文中の @all と @group/sub と @user.",
            "（@all）全角＠の隣の@all。",
            "\\@all",
            "\\\\@all",
            "`@all`",
            "<div>\n\\@all\n</div>",
            "&#64;all &#064;all &#x40;all &#X040;all &commat;all",
            "<div>&#64all</div>",
        ] {
            assert!(gitlab_would_mention(body), "{body:?}");
            let sent = escape_note(body);
            assert!(!gitlab_would_mention(&sent), "{body:?} -> {sent:?}");
            // 足すのは U+200B だけ（元の `\` を増減せず、画面の字は変わらない）
            assert_eq!(sent.replace('\u{200B}', ""), body);
            assert_eq!(escape_note(&sent), sent, "重ねて通しても増えない");
        }
        // 言い切れない形は挟む側: 区切りや URL の後、記号が続く
        for body in [
            "_x_@all",
            "www.example.com@all",
            "http://example.com@all",
            "@**all**",
            "@\\_all",
            "@&#97;ll",
        ] {
            assert!(escape_note(body).contains('\u{200B}'), "{body:?}");
        }
        // 直前の字が、解した後に英数字でなくなる・別の node に移る形は挟む
        for body in [
            "<div>&#32@all</div>",
            "&#32@all",
            "&#32;@all",
            "&#x20@all",
            "&#x20;@all",
            "&#10@all",
            "&#10;@all",
            "&#9@all.example",
            "&nbsp@all",
            "&nbsp;@all",
            "&nbsp@all.example",
            "<b>x</b>@all",
            "<br>x@all",
            "<br>x@all.example",
            "*x*@all",
            "foo@bar.com@all.example",
            "#1@all",
            "!12@all.example",
            "~bug@all",
            "deadbeef@all",
            "deadbeef@all.example",
            "ABC-12@all.example",
            "x@all",
            "x@all.",
            "x@group.example/sub",
            "user1@host",
        ] {
            let sent = escape_note(body);
            assert!(
                sent.contains("@\u{200B}all")
                    || sent.contains("@\u{200B}group")
                    || sent.contains("@\u{200B}host"),
                "{body:?} -> {sent:?}"
            );
            assert_eq!(sent.replace('\u{200B}', ""), body);
        }
        // mention にならないと言い切れる形は触らない
        for body in [
            "a@example.com に送る",
            "(a.b+c@example.co.jp)",
            "宛先はuser_1@my-host.example。",
            "末尾は a@example.com.",
            "末尾の @",
            "@ 単独",
            "@全員",
            "&#640; &#x400; &#65;",
        ] {
            assert_eq!(escape_note(body), body);
        }
        // quick action の逃がしも同じ口で掛かる
        assert_eq!(escape_note("/assign @bob"), "\\/assign @\u{200B}bob");
        // Issue の書き戻しの本文は変えない
        assert_eq!(escape_body("@all"), "@all");
    }

    #[test]
    fn a_title_is_a_single_line() {
        assert_eq!(single_line("a\r\n/close\u{0}b"), "a  /close b");
        assert_eq!(single_line("題 /close"), "題 /close");
    }
}
