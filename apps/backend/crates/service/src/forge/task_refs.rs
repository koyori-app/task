//! コミットメッセージ・PR タイトル・ブランチ名からの `KEY-N` 抽出と解決
//! （docs/dev/features/tasks/github-tasks/index.md の「タスクへの自動リンク」）。

// 受け入れ条件（docs/dev/features/tasks/github-tasks/index.md から移した。テストの無い条件はページの「未実装と既知の制限」に残す）
// - `TASK-140` / `task-140` / `[TASK-140]` / `feat/TASK-140-foo` / 複数キー / 別プロジェクト混在
// - `TASK-1400` が `TASK-140` に誤マッチしない
// - `SHA256-1` のような偽陽性の扱い（KEY として解決できなければ捨てるだけなので許容。解決時に捨てる部分は forge_commit_links_integration.rs の push_links_each_reference_within_the_tenant）
// - クローズキーワードの有無で `closes` が変わる

use std::collections::{HashMap, hash_map::Entry};
use std::sync::LazyLock;

use regex::Regex;
use sea_orm::{ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, prelude::Uuid};

use entity::{projects, tasks};

/// `KEY-N` と、その直前のクローズキーワード（任意）。
///
/// 境界は ASCII の `\b` で取る。Unicode の `\b` だと日本語の直後（`修正TASK-1`）が
/// 語の途中とみなされて取りこぼす。KEY は大小文字不問で拾い、照合前に大文字へ揃える。
static TASK_REF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:(?-u:\b)(?i:(close[sd]?|fix(?:e[sd])?|resolve[sd]?|implement(?:s|ed)?))\s*:?\s+)?(?-u:\b)([A-Za-z][A-Za-z0-9]{1,9})-([0-9]+)(?-u:\b)",
    )
    .expect("task ref regex")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRef {
    /// 大文字に正規化したプロジェクトキー
    pub key: String,
    pub seq_id: i32,
    /// クローズキーワード付きで書かれていたか
    pub closes: bool,
}

/// テキスト中の参照を初出順に返す。同じ参照が複数回出たら 1 つにまとめ、
/// どれか 1 つでもクローズキーワード付きなら `closes` にする。
///
/// `SHA256-1` のようなキーでないものも拾うが、[`resolve`] で解決できずに捨てられる。
pub fn extract(text: &str) -> Vec<TaskRef> {
    extract_limited(text, usize::MAX)
}

/// [`extract`] と同じだが、一意な参照が `limit` 件に達した時点で走査を止める。
///
/// 上限を抽出の後にかけると、大量の参照を持つ本文で切り詰める前の処理量が
/// 参照数に比例して膨らむ（Drive の本文は保存トランザクションの中で拾う）。
pub fn extract_limited(text: &str, limit: usize) -> Vec<TaskRef> {
    let mut refs: Vec<TaskRef> = Vec::new();
    let mut index: HashMap<(String, i32), usize> = HashMap::new();
    for cap in TASK_REF_RE.captures_iter(text) {
        if refs.len() >= limit {
            break;
        }
        // i32 に収まらない番号のタスクは存在しない
        let Ok(seq_id) = cap[3].parse::<i32>() else {
            continue;
        };
        let key = cap[2].to_ascii_uppercase();
        let closes = cap.get(1).is_some();
        match index.entry((key, seq_id)) {
            Entry::Occupied(entry) => refs[*entry.get()].closes |= closes,
            Entry::Vacant(entry) => {
                let key = entry.key().0.clone();
                entry.insert(refs.len());
                refs.push(TaskRef {
                    key,
                    seq_id,
                    closes,
                });
            }
        }
    }
    refs
}

/// ホストから届く 1 つの本文から拾う参照の上限。現れた順で数え、超えた分は捨てる。
pub const MAX_REFS_PER_HOST_TEXT: usize = 50;

/// ホストから届く本文（PR の題・本文・ブランチ名、コミットメッセージ）から、
/// [`MAX_REFS_PER_HOST_TEXT`] 件まで参照を拾う。`origin` は超えたときの警告に載せる出どころ。
///
/// 数えるのは解決する前の一意な参照なので、`SHA256-1` のような解決できない参照も 1 件に数える。
/// 上限を超えたところで走査を止めるので、それより後ろの `Closes KEY-1` は、前で拾った同じ参照の
/// `closes` に反映されない。
pub fn extract_from_host(text: &str, origin: &dyn std::fmt::Display) -> Vec<TaskRef> {
    // 上限ちょうどと超過を見分けるため、1 件多く拾う
    let mut refs = extract_limited(text, MAX_REFS_PER_HOST_TEXT + 1);
    if refs.len() > MAX_REFS_PER_HOST_TEXT {
        refs.truncate(MAX_REFS_PER_HOST_TEXT);
        tracing::warn!(
            %origin,
            limit = MAX_REFS_PER_HOST_TEXT,
            "task references beyond the limit were dropped"
        );
    }
    refs
}

/// 題の末尾の `(KEY-N)` が指す参照。このリポジトリの PR の題の決まり（`feat: … (TASK-123)`）を
/// 「この PR はそのタスクの実装」と読むために使う。
///
/// 題（末尾の空白を除く）が `(…)` で終わり、括弧の中が `KEY-N` をカンマ・読点・空白で区切った
/// 並びだけのときに、その参照を返す。それ以外（`(see TASK-1)`、題の途中の `TASK-1`）は空。
pub fn title_tail_refs(title: &str) -> Vec<TaskRef> {
    let Some(inner) = title
        .trim_end()
        .strip_suffix(')')
        .and_then(|rest| rest.rfind('(').map(|open| &rest[open + 1..]))
    else {
        return Vec::new();
    };
    // 参照そのもの（キーワードを除く KEY-N の範囲）を取り除いた残りが区切りだけか
    let mut rest = String::new();
    let mut last = 0;
    for cap in TASK_REF_RE.captures_iter(inner) {
        let (Some(key), Some(number)) = (cap.get(2), cap.get(3)) else {
            continue;
        };
        rest.push_str(&inner[last..key.start()]);
        last = number.end();
    }
    rest.push_str(&inner[last..]);
    if !rest
        .chars()
        .all(|c| c.is_whitespace() || matches!(c, ',' | '、' | '，'))
    {
        return Vec::new();
    }
    extract(inner)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTaskRef {
    pub task_id: Uuid,
    pub project_id: Uuid,
    pub closes: bool,
    /// 解決した参照のプロジェクトのキーとタスクの番号（複数の本文の参照をまとめて解決した後、
    /// どの本文の参照かへ割り戻すのに使う）。まとめて解決したときの `closes` は、渡した参照の
    /// 値であって、割り戻した先の本文ごとの値ではない（`commits::apply_push` は `closes` を読まない）
    pub key: String,
    pub seq_id: i32,
}

/// 参照をテナント内のタスクへ解決する。キーやタスクが見つからない参照は黙って捨てる。
///
/// 探すのは `tenant_id` のプロジェクトだけ。別テナントに同じキーがあっても解決しない
/// （webhook を送れるだけの外部から、他テナントのタスクへ行を足させない）。
pub async fn resolve<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    refs: &[TaskRef],
) -> Result<Vec<ResolvedTaskRef>, DbErr> {
    if refs.is_empty() {
        return Ok(Vec::new());
    }
    let projects = projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .filter(projects::Column::Key.is_in(refs.iter().map(|r| r.key.as_str())))
        .all(db)
        .await?;

    let mut resolved = Vec::new();
    for project in projects {
        let wanted: Vec<&TaskRef> = refs.iter().filter(|r| r.key == project.key).collect();
        let found = tasks::Entity::find()
            .filter(tasks::Column::ProjectId.eq(project.id))
            .filter(tasks::Column::SeqId.is_in(wanted.iter().map(|r| r.seq_id)))
            .filter(tasks::Column::DeletedAt.is_null())
            .all(db)
            .await?;
        for task in found {
            let closes = wanted.iter().any(|r| r.seq_id == task.seq_id && r.closes);
            resolved.push(ResolvedTaskRef {
                task_id: task.id,
                project_id: project.id,
                closes,
                key: project.key.clone(),
                seq_id: task.seq_id,
            });
        }
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(key: &str, seq_id: i32, closes: bool) -> TaskRef {
        TaskRef {
            key: key.to_string(),
            seq_id,
            closes,
        }
    }

    fn numbered_refs(count: i32) -> String {
        (1..=count).map(|n| format!("APP-{n} ")).collect()
    }

    #[test]
    fn extract_from_host_keeps_the_first_refs_up_to_the_limit() {
        // 上限より後ろのクローズの語は、前で拾った参照に反映されない
        let refs = extract_from_host(&format!("{}Closes APP-1", numbered_refs(51)), &"test");
        assert_eq!(refs.len(), 50);
        assert_eq!(refs[0], r("APP", 1, false));
        assert_eq!(refs[49], r("APP", 50, false));
    }

    #[test]
    fn extract_from_host_keeps_every_ref_at_the_limit() {
        assert_eq!(extract_from_host(&numbered_refs(50), &"test").len(), 50);
    }

    #[test]
    fn extract_from_host_counts_a_repeated_ref_once() {
        assert_eq!(
            extract_from_host(&format!("{}APP-2", "APP-1 ".repeat(60)), &"test"),
            vec![r("APP", 1, false), r("APP", 2, false)]
        );
    }

    #[test]
    fn plain_reference() {
        assert_eq!(extract("TASK-140"), vec![r("TASK", 140, false)]);
    }

    #[test]
    fn lowercase_key_is_normalized() {
        assert_eq!(extract("task-140"), vec![r("TASK", 140, false)]);
    }

    #[test]
    fn bracketed_reference() {
        assert_eq!(
            extract("[TASK-140] ログイン修正"),
            vec![r("TASK", 140, false)]
        );
    }

    #[test]
    fn branch_name() {
        assert_eq!(extract("feat/TASK-140-foo"), vec![r("TASK", 140, false)]);
    }

    #[test]
    fn directly_after_japanese_text() {
        assert_eq!(
            extract("ログイン修正TASK-140を対応"),
            vec![r("TASK", 140, false)]
        );
    }

    #[test]
    fn multiple_references_in_order() {
        assert_eq!(
            extract("feat: OAuth TASK-42 TASK-43"),
            vec![r("TASK", 42, false), r("TASK", 43, false)]
        );
    }

    #[test]
    fn references_to_different_projects() {
        assert_eq!(
            extract("feat: OAuth ENG-42 BACK-7"),
            vec![r("ENG", 42, false), r("BACK", 7, false)]
        );
    }

    #[test]
    fn longer_number_is_not_a_shorter_reference() {
        assert_eq!(extract("TASK-1400"), vec![r("TASK", 1400, false)]);
    }

    #[test]
    fn digits_or_letters_glued_after_number_do_not_match() {
        assert_eq!(extract("TASK-140a"), vec![]);
        assert_eq!(extract("ATASK-140"), vec![r("ATASK", 140, false)]);
    }

    #[test]
    fn key_longer_than_ten_characters_does_not_match() {
        assert_eq!(extract("ABCDEFGHIJK-1"), vec![]);
    }

    #[test]
    fn extract_limited_stops_at_the_first_unique_refs() {
        let text: String = (1..=500).map(|i| format!("APP-{i} ")).collect();
        let refs = extract_limited(&text, 200);
        assert_eq!(refs.len(), 200);
        assert_eq!(refs[0], r("APP", 1, false));
        assert_eq!(refs[199], r("APP", 200, false));
        assert!(extract_limited(&text, 0).is_empty());
    }

    #[test]
    fn extract_limited_does_not_count_duplicates() {
        let refs = extract_limited("APP-1 app-1 closes APP-1 APP-2 APP-3", 2);
        assert_eq!(refs, [r("APP", 1, true), r("APP", 2, false)]);
    }

    /// キーに見えるだけのものも拾う。解決できなければ捨てるので許容する。
    #[test]
    fn false_positive_is_extracted_and_left_to_resolution() {
        assert_eq!(extract("SHA256-1"), vec![r("SHA256", 1, false)]);
    }

    #[test]
    fn number_overflowing_i32_is_skipped() {
        assert_eq!(extract("TASK-99999999999"), vec![]);
    }

    #[test]
    fn close_keywords_set_closes() {
        for text in [
            "Closes TASK-1",
            "close TASK-1",
            "Closed TASK-1",
            "Fix TASK-1",
            "fixes TASK-1",
            "FIXED TASK-1",
            "Resolve TASK-1",
            "resolves TASK-1",
            "Resolved TASK-1",
            "Implement TASK-1",
            "implements TASK-1",
            "Implemented TASK-1",
            "Closes: TASK-1",
        ] {
            assert_eq!(extract(text), vec![r("TASK", 1, true)], "{text}");
        }
    }

    #[test]
    fn keyword_inside_another_word_does_not_close() {
        assert_eq!(extract("prefixes TASK-1"), vec![r("TASK", 1, false)]);
        assert_eq!(extract("Closes the TASK-1"), vec![r("TASK", 1, false)]);
    }

    #[test]
    fn keyword_applies_only_to_the_following_reference() {
        assert_eq!(
            extract("Closes TASK-1 TASK-2"),
            vec![r("TASK", 1, true), r("TASK", 2, false)]
        );
    }

    #[test]
    fn duplicate_references_merge_and_keep_closes() {
        assert_eq!(extract("TASK-1 と Fixes task-1"), vec![r("TASK", 1, true)]);
    }

    #[test]
    fn title_tail_refs_reads_only_a_trailing_parenthesized_list() {
        for (title, expected) in [
            ("feat: x (TASK-1)", vec![r("TASK", 1, false)]),
            (
                "x (TASK-1, ENG-2)",
                vec![r("TASK", 1, false), r("ENG", 2, false)],
            ),
            (
                "x (TASK-1、ENG-2 TASK-3)",
                vec![r("TASK", 1, false), r("ENG", 2, false), r("TASK", 3, false)],
            ),
            ("x (task-1)", vec![r("TASK", 1, false)]),
            ("x (TASK-1)  ", vec![r("TASK", 1, false)]),
            ("x (see TASK-1)", vec![]),
            ("x (Closes TASK-1)", vec![]),
            ("x TASK-1", vec![]),
            ("(TASK-1) x", vec![]),
            ("x (#12)", vec![]),
            ("x (TASK-1", vec![]),
            ("x ()", vec![]),
            ("x (TASK-99999999999)", vec![]),
            ("", vec![]),
        ] {
            assert_eq!(title_tail_refs(title), expected, "{title:?}");
        }
    }
}
