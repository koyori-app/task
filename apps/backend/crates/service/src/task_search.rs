//! タスクの全文検索と類似タスク候補。

use crate::db_handle::DbConn;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Statement, prelude::Uuid,
};
use std::collections::HashMap;

use common::error::AppError;
use entity::tasks;
use payload::task_extensions::{
    SearchTaskHit, SearchTasksResponse, SimilarTaskHit, SimilarTasksResponse,
};
use payload::tasks::TaskResponse;

fn use_pg_bigm_search() -> bool {
    matches!(
        std::env::var("USE_PG_BIGM").as_deref(),
        Ok("1") | Ok("true") | Ok("True") | Ok("TRUE")
    )
}

/// 検索語の文字数の上限（タスクの title と同じ）。
pub const MAX_QUERY_CHARS: usize = 255;
/// 空白で分けた語の数の上限。抜粋づくりは語ごとに本文の全体を走査する。
pub const MAX_QUERY_TERMS: usize = 30;
/// `@名` の語の数の上限。SQL の条件は `@名` の語ごとに増える。
pub const MAX_MENTION_TERMS: usize = 10;

/// 検索語を trim し、[`search`] に渡せる形かを確かめる。
pub fn normalize_query(raw: &str) -> Result<&str, AppError> {
    let query = raw.trim();
    // NUL は Postgres の text に束縛できず、DB のエラー（500）になる
    if query.is_empty() || query.chars().count() > MAX_QUERY_CHARS || query.contains('\0') {
        return Err(AppError::BadRequest);
    }
    if query.split_whitespace().count() > MAX_QUERY_TERMS {
        return Err(AppError::BadRequestDetail(format!(
            "検索語は {MAX_QUERY_TERMS} 語以内で入力してください"
        )));
    }
    if mention_names(query).len() > MAX_MENTION_TERMS {
        return Err(AppError::BadRequestDetail(format!(
            "検索語の @名 は {MAX_MENTION_TERMS} 語以内で入力してください"
        )));
    }
    Ok(query)
}

/// 検索語（[`normalize_query`] を通した物）でプロジェクト内のタスクを全文検索する。
pub async fn search<C: DbConn>(
    db: &C,
    project_id: Uuid,
    query: &str,
    limit: u64,
    offset: u64,
    read: &crate::access::ProjectRead,
) -> Result<SearchTasksResponse, AppError> {
    let db = db.conn();
    // i64 を超えると負の OFFSET になり、DB のエラー（500）になる
    let offset = offset.min(i64::MAX as u64);
    let public = read.is_public();
    let mentions = mention_search_terms(db, project_id, query).await?;

    // pg_bigm は LIKE + gin_bigm_ops で使う拡張であり tsvector 設定名ではない。
    // USE_PG_BIGM=true の場合は ILIKE + gin_bigm_ops index 経路を使う。
    if use_pg_bigm_search() {
        search_tasks_ilike(
            db,
            project_id,
            query,
            mentions.as_ref(),
            limit,
            offset,
            public,
        )
        .await
    } else {
        search_tasks_tsvector(
            db,
            project_id,
            query,
            mentions.as_ref(),
            limit,
            offset,
            public,
        )
        .await
    }
}

/// title が似ているタスクを類似度の高い順に返す（`title` は trim 済み・非空）。
pub async fn similar<C: DbConn>(
    db: &C,
    project_id: Uuid,
    title: &str,
    exclude_task_id: Option<Uuid>,
    limit: u64,
) -> Result<SimilarTasksResponse, AppError> {
    let db = db.conn();
    let hits = crate::tasks::find_similar(db, project_id, title, exclude_task_id, limit).await?;
    let models = tasks::Entity::find()
        .filter(tasks::Column::Id.is_in(hits.iter().map(|hit| hit.id)))
        .filter(tasks::Column::DeletedAt.is_null())
        .all(db)
        .await?;
    let mut by_id: HashMap<Uuid, TaskResponse> =
        crate::task_responses::build_task_responses(db, models)
            .await?
            .into_iter()
            .map(|task| (task.id, task))
            .collect();
    // 類似度の順（find_similar の順）を保つ。2 本のクエリの間に消えたタスクは落とす
    let tasks = hits
        .into_iter()
        .filter_map(|hit| {
            by_id.remove(&hit.id).map(|task| SimilarTaskHit {
                task,
                score: hit.score,
            })
        })
        .collect();

    Ok(SimilarTasksResponse { tasks })
}

/// 検索語のうち、`@名` を印のメンションにも当てる形に引いた物。
///
/// 説明文のメンションは本文に `<@利用者ID>` の印で入り、名は入らぬ。ゆえに `@名` の語は、
/// 検索の時に名を利用者 id へ引き（`crate::mentions::resolve_names`。名を返す境と同じ）、
/// その者の印を含む説明文にも当てる。名は検索の時に引くゆえ、改名の後は今の名で当たり、
/// 前の名では当たらぬ。`@` だけの語と、境の中の誰の名でもない語は、今どおり文字として当てる。
struct MentionSearch {
    /// `@名` の語ごとに、その語の文字と、印で当てる利用者 id（境の中に誰もいなければ空）
    terms: Vec<(String, Vec<Uuid>)>,
    /// `@名` の語を除いた残りの語（空なら無い）
    rest: String,
}

/// `@名` の語（`@` の後に空白までの一続きの字。`@` だけの語は含めない）。
fn mention_names(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .filter_map(|word| word.strip_prefix('@'))
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

async fn mention_search_terms<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    query: &str,
) -> Result<Option<MentionSearch>, AppError> {
    let names = mention_names(query);
    if names.is_empty() {
        return Ok(None);
    }
    let resolved = crate::mentions::resolve_names(db, project_id, &names).await?;
    if resolved.is_empty() {
        // 誰の名でもない。今どおり、検索語の文字だけで当てる
        return Ok(None);
    }
    let terms = names
        .into_iter()
        .map(|name| {
            let ids = resolved
                .get(&name.to_lowercase())
                .cloned()
                .unwrap_or_default();
            (name, ids)
        })
        .collect();
    let rest = query
        .split_whitespace()
        .filter(|word| !(word.starts_with('@') && word.len() > 1))
        .collect::<Vec<_>>()
        .join(" ");
    Ok(Some(MentionSearch { terms, rest }))
}

/// 説明文がその者の印を含むかを LIKE で見る形（id は 16 進と `-` だけで、LIKE の特殊字を含まぬ）。
fn marker_pattern(id: &Uuid) -> String {
    format!("%<@{id}>%")
}

/// 検索語を、前後に `%` を付けた ILIKE のパターンにする。
/// 語の中の `%` `_` `\` は、共通の `common::db::escape_like` で字義どおりに当てる。
fn ilike_pattern(text: &str) -> String {
    format!("%{}%", common::db::escape_like(text))
}

fn ilike_text(text: &str) -> sea_orm::sea_query::SimpleExpr {
    let pattern = ilike_pattern(text);
    Expr::cust_with_values(
        "(COALESCE(title, '') ILIKE $1 ESCAPE '\\' OR COALESCE(description, '') ILIKE $1 ESCAPE '\\')",
        [pattern],
    )
}

async fn search_tasks_ilike<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    query: &str,
    mentions: Option<&MentionSearch>,
    limit: u64,
    offset: u64,
    public: bool,
) -> Result<SearchTasksResponse, AppError> {
    // 今どおりの「検索語の全体を一続きの文字として含む」に、`@名` を印にも当てる形を OR で足す
    let mut matched = Condition::any().add(ilike_text(query));
    if let Some(mentions) = mentions {
        let mut all = Condition::all();
        for (name, ids) in &mentions.terms {
            let mut term = Condition::any().add(ilike_text(&format!("@{name}")));
            for id in ids {
                term = term.add(Expr::cust_with_values(
                    "COALESCE(description, '') LIKE $1",
                    [marker_pattern(id)],
                ));
            }
            all = all.add(term);
        }
        if !mentions.rest.is_empty() {
            all = all.add(ilike_text(&mentions.rest));
        }
        matched = matched.add(all);
    }
    let mut base = tasks::Entity::find()
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        .filter(matched);
    if public {
        base = base.filter(tasks::Column::MembersOnly.eq(false));
    }

    let total = base.clone().count(db).await?;
    let rows = base
        .order_by_desc(tasks::Column::UpdatedAt)
        // 同じ更新時刻が並ぶと offset のページ境界で行が重複・欠落する
        .order_by_asc(tasks::Column::Id)
        .limit(limit)
        .offset(offset)
        .all(db)
        .await?;

    // 説明文のメンションの印は id を含むので、一覧の抜粋に出す前に `@今の名` に戻す
    let mention_map = crate::mentions::resolve_in_bodies(
        db,
        project_id,
        rows.iter().filter_map(|t| t.description.as_deref()),
    )
    .await?;
    let hits = rows
        .into_iter()
        .map(|t| SearchTaskHit {
            id: t.id,
            seq_id: t.seq_id,
            title: t.title.clone(),
            highlight: highlight_ilike(
                &t.title,
                t.description
                    .as_deref()
                    .map(|d| payload::mentions::to_plain(d, &mention_map))
                    .as_deref(),
                query,
            ),
            score: 1.0,
        })
        .collect();

    Ok(SearchTasksResponse { tasks: hits, total })
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn chars_eq_ignore_case(a: char, b: char) -> bool {
    a.to_lowercase().eq(b.to_lowercase())
}

fn find_match_char_range(text: &str, query: &str) -> Option<(usize, usize)> {
    let query_chars: Vec<char> = query.chars().collect();
    if query_chars.is_empty() {
        return None;
    }
    let text_chars: Vec<char> = text.chars().collect();
    let q_len = query_chars.len();
    // 近似一致（`<%`）や空白の連続する検索語では、対象より検索語の方が長いことがある
    if q_len > text_chars.len() {
        return None;
    }
    for start in 0..=text_chars.len().saturating_sub(q_len) {
        if text_chars[start..start + q_len]
            .iter()
            .zip(query_chars.iter())
            .all(|(a, b)| chars_eq_ignore_case(*a, *b))
        {
            return Some((start, start + q_len));
        }
    }
    None
}

fn chars_slice(s: &str, start: usize, end: usize) -> String {
    s.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

fn highlight_ilike(title: &str, description: Option<&str>, query: &str) -> String {
    let text = format!("{} {}", title, description.unwrap_or_default());
    // 検索語の全体が見つからねば、語ごと（`@名` の語は印を戻した `@今の名` に当たる）に探す
    let found = find_match_char_range(&text, query).or_else(|| {
        query
            .split_whitespace()
            .find_map(|word| find_match_char_range(&text, word))
    });
    if let Some((start_char, end_char)) = found {
        let total_chars = text.chars().count();
        let display_start = start_char.saturating_sub(60);
        let display_end = (end_char + 60).min(total_chars);
        let prefix_marker = if display_start > 0 { "…" } else { "" };
        let suffix_marker = if display_end < total_chars { "…" } else { "" };
        format!(
            "{prefix_marker}{}<em>{}</em>{}{suffix_marker}",
            html_escape(&chars_slice(&text, display_start, start_char)),
            html_escape(&chars_slice(&text, start_char, end_char)),
            html_escape(&chars_slice(&text, end_char, display_end)),
        )
    } else {
        html_escape(&text.chars().take(120).collect::<String>())
    }
}

/// tsvector の道の FROM 句（`$2` は検索語の全体、`tsq` はその全体の tsquery）。
const TSVECTOR_FROM: &str = "FROM tasks CROSS JOIN plainto_tsquery('pg_catalog.simple', $2) AS tsq";

/// tsvector の道の WHERE の当て方と、その値（`$1` は project_id、`$2` は検索語の全体、`$3` はその ILIKE のパターン）。
///
/// 今どおりの「検索語の全体を tsvector、部分一致（ILIKE）、表記ゆれ（`<%`）のどれかで当てる」に、
/// `@名` の語ごとに「その語の文字か、境の中のその名の者の印を含む」を AND で束ね、
/// 残りの語の当てと合わせた形を OR で足す。
/// 語の文字の当て方は、検索語の全体と同じ三つの OR に揃える（語の当て方だけが狭いと、
/// メンションを含む検索だけ当たり方が変わるため）。
fn tsvector_match(
    project_id: Uuid,
    query: &str,
    mentions: Option<&MentionSearch>,
) -> (String, Vec<sea_orm::Value>) {
    fn placeholder(value: sea_orm::Value, values: &mut Vec<sea_orm::Value>) -> String {
        values.push(value);
        format!("${}", values.len())
    }
    /// 一語を、tsvector、部分一致、表記ゆれのどれかで当てる形（値を二つ使う）。
    fn text_match(text: &str, values: &mut Vec<sea_orm::Value>) -> String {
        let t = placeholder(text.into(), values);
        let p = placeholder(ilike_pattern(text).into(), values);
        format!(
            "(search_vector @@ plainto_tsquery('pg_catalog.simple', {t}) \
             OR title ILIKE {p} ESCAPE '\\' \
             OR COALESCE(description, '') ILIKE {p} ESCAPE '\\' \
             OR {t} <% title)"
        )
    }
    let mut values: Vec<sea_orm::Value> =
        vec![project_id.into(), query.into(), ilike_pattern(query).into()];
    let mut matched = "(search_vector @@ tsq \
         OR title ILIKE $3 ESCAPE '\\' \
         OR COALESCE(description, '') ILIKE $3 ESCAPE '\\' \
         OR $2 <% title)"
        .to_string();
    if let Some(mentions) = mentions {
        let mut all = Vec::new();
        for (name, ids) in &mentions.terms {
            let mut any = vec![text_match(&format!("@{name}"), &mut values)];
            for id in ids {
                let marker = placeholder(marker_pattern(id).into(), &mut values);
                any.push(format!("COALESCE(description, '') LIKE {marker}"));
            }
            all.push(format!("({})", any.join(" OR ")));
        }
        if !mentions.rest.is_empty() {
            all.push(text_match(&mentions.rest, &mut values));
        }
        matched = format!("({matched} OR ({}))", all.join(" AND "));
    }
    (
        format!("project_id = $1 AND deleted_at IS NULL AND {matched}"),
        values,
    )
}

async fn search_tasks_tsvector<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    query: &str,
    mentions: Option<&MentionSearch>,
    limit: u64,
    offset: u64,
    public: bool,
) -> Result<SearchTasksResponse, AppError> {
    let (where_clause, values) = tsvector_match(project_id, query, mentions);
    let where_clause = if public {
        format!("{where_clause} AND members_only = false")
    } else {
        where_clause
    };
    let count_sql = format!("SELECT COUNT(*)::bigint AS cnt {TSVECTOR_FROM} WHERE {where_clause}");
    let count_result = db
        .query_one_raw(Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Postgres,
            count_sql,
            values.clone(),
        ))
        .await?;
    let total: i64 = count_result
        .and_then(|r| r.try_get_by_index(0).ok())
        .unwrap_or(0);

    let mut values = values;
    values.push((limit as i64).into());
    let limit_at = values.len();
    values.push((offset as i64).into());
    let offset_at = values.len();
    // ts_rank（0.1 前後）と word_similarity（0.6〜1.0）は値域が揃わないので、
    // タイトル一致を第 1 キーにして大小比較を同じ一致種別の中に閉じる。
    // score は同値が頻発する。並びが一意でないと offset のページ境界で行が重複・欠落する
    let search_sql = format!(
        "SELECT id, seq_id, title, description, \
                GREATEST(ts_rank(search_vector, tsq), word_similarity($2, title))::real AS score \
         {TSVECTOR_FROM} WHERE {where_clause} \
         ORDER BY (title ILIKE $3 ESCAPE '\\' OR $2 <% title) DESC, score DESC, id ASC \
         LIMIT ${limit_at} OFFSET ${offset_at}"
    );
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Postgres,
            search_sql,
            values,
        ))
        .await?;
    let mention_map = crate::mentions::resolve_in_bodies(
        db,
        project_id,
        rows.iter()
            .filter_map(|row| row.try_get_by_index::<Option<String>>(3).ok().flatten())
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str),
    )
    .await?;
    let hits = rows
        .into_iter()
        .filter_map(|row| {
            let title: String = row.try_get_by_index(2).ok()?;
            let description: Option<String> = row
                .try_get_by_index::<Option<String>>(3)
                .ok()
                .flatten()
                .map(|d| payload::mentions::to_plain(&d, &mention_map));
            let highlight = highlight_ilike(&title, description.as_deref(), query);
            Some(SearchTaskHit {
                id: row.try_get_by_index(0).ok()?,
                seq_id: row.try_get_by_index(1).ok()?,
                title,
                score: row.try_get_by_index(4).ok()?,
                highlight,
            })
        })
        .collect();

    Ok(SearchTasksResponse {
        tasks: hits,
        total: total as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ilike_pattern_matches_wildcards_and_backslashes_literally() {
        assert_eq!(ilike_pattern("50%_\\"), "%50\\%\\_\\\\%");
        assert_eq!(ilike_pattern("@alice 仕様"), "%@alice 仕様%");
    }

    #[test]
    fn mention_names_takes_words_after_at_sign() {
        assert_eq!(
            mention_names("@alice 仕様 @Bob @ メール@x"),
            vec!["alice".to_string(), "Bob".to_string()]
        );
        assert!(mention_names("@ 仕様").is_empty());
    }

    #[test]
    fn normalize_query_trims_and_rejects_over_limits() {
        let words = |prefix: &str, count: usize| {
            (1..=count)
                .map(|n| format!("{prefix}{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(matches!(normalize_query("  仕様  "), Ok("仕様")));
        // 上限はバイト数ではなく文字数
        for ok in [
            "あ".repeat(MAX_QUERY_CHARS),
            words("w", MAX_QUERY_TERMS),
            words("@u", MAX_MENTION_TERMS),
            // `@` だけの語は `@名` に数えない
            format!("{} @ @", words("@u", MAX_MENTION_TERMS)),
        ] {
            assert!(matches!(normalize_query(&ok), Ok(q) if q == ok), "{ok}");
        }
        for ng in [
            " \t\n　".to_string(),
            "a\0b".to_string(),
            "あ".repeat(MAX_QUERY_CHARS + 1),
        ] {
            assert!(matches!(normalize_query(&ng), Err(AppError::BadRequest)));
        }
        for (ng, limit) in [
            (words("w", MAX_QUERY_TERMS + 1), "30 語"),
            (words("@u", MAX_MENTION_TERMS + 1), "10 語"),
        ] {
            assert!(
                matches!(normalize_query(&ng), Err(AppError::BadRequestDetail(m)) if m.contains(limit)),
                "{ng}"
            );
        }
    }

    #[test]
    fn tsvector_match_numbers_values_after_query() {
        let id = Uuid::nil();
        let mentions = MentionSearch {
            terms: vec![("alice".into(), vec![id])],
            rest: "仕様".into(),
        };
        let (clause, values) = tsvector_match(Uuid::nil(), "@alice 仕様", Some(&mentions));
        // $1 project_id、$2 検索語の全体、$3 そのパターン、$4 $5 `@alice` の語とそのパターン、
        // $6 印、$7 $8 残りの語とそのパターン
        assert_eq!(values.len(), 8);
        assert!(clause.contains("plainto_tsquery('pg_catalog.simple', $4)"));
        assert!(clause.contains("title ILIKE $5"));
        assert!(clause.contains("$4 <% title"));
        assert!(clause.contains("LIKE $6"));
        assert!(clause.contains("plainto_tsquery('pg_catalog.simple', $7)"));
        assert_eq!(values[4], sea_orm::Value::from("%@alice%".to_string()));
        assert_eq!(values[5], sea_orm::Value::from(format!("%<@{id}>%")));
        assert_eq!(values[7], sea_orm::Value::from("%仕様%".to_string()));
    }

    #[test]
    fn tsvector_match_without_mentions_keeps_plain_query() {
        let (clause, values) = tsvector_match(Uuid::nil(), "仕様", None);
        assert_eq!(values.len(), 3);
        assert_eq!(values[2], sea_orm::Value::from("%仕様%".to_string()));
        assert!(!clause.contains("description, '') LIKE"));
        assert!(clause.contains("search_vector @@ tsq"));
    }

    #[test]
    fn highlight_falls_back_to_each_word() {
        let highlight = highlight_ilike("題", Some("@alice さんに頼む"), "@alice 仕様");
        assert!(highlight.contains("@alice"), "{highlight}");
    }

    #[test]
    fn find_match_char_range_is_none_when_the_query_is_longer_than_the_text() {
        assert_eq!(find_match_char_range("T @alice", "@alice @alice"), None);
        assert_eq!(find_match_char_range("", "a"), None);
        assert_eq!(find_match_char_range("あ", "あい"), None);
    }

    #[test]
    fn find_match_char_range_still_finds_a_query_as_long_as_the_text() {
        assert_eq!(find_match_char_range("@alice", "@ALICE"), Some((0, 6)));
        assert_eq!(find_match_char_range("T @alice", "@alice"), Some((2, 8)));
    }

    #[test]
    fn highlight_does_not_panic_when_the_whole_query_is_longer_than_the_text() {
        // 説明文が印だけのタスクを `@alice @alice` で探した時。印を戻した表示本文 `T @alice`
        // は 8 文字で、検索語の全体は 13 文字ある。語ごとの探しへ進めること。
        let highlight = highlight_ilike("T", Some("@alice"), "@alice @alice");
        assert!(highlight.contains("<em>@alice</em>"), "{highlight}");
    }

    #[test]
    fn highlight_returns_the_plain_text_when_a_long_query_matches_nothing() {
        let highlight = highlight_ilike("題", Some("説明"), "どこにも無い長い検索語");
        assert_eq!(highlight, "題 説明");
    }

    #[test]
    fn find_match_char_range_returns_none_when_query_is_longer_than_text() {
        // 範囲外スライスで panic していた（検索語 8 文字 > 対象 4 文字）
        assert_eq!(find_match_char_range("a b ", "a      b"), None);
        assert_eq!(find_match_char_range("", "a"), None);
    }

    #[test]
    fn find_match_char_range_matches_by_char_index() {
        assert_eq!(
            find_match_char_range("認証ログイン画面", "ログイン"),
            Some((2, 6))
        );
        assert_eq!(find_match_char_range("OAuth", "oauth"), Some((0, 5)));
        assert_eq!(find_match_char_range("abc", "abc"), Some((0, 3)));
        assert_eq!(find_match_char_range("abc", "abd"), None);
    }
}
