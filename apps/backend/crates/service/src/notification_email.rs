//! 通知メールの件名・本文の組み立て。
//!
//! 通知の行（`notifications`）と、それが指すタスク / プロジェクト / テナントだけから
//! 組み立てる。送信は `job::notification_email` の掃き出しループが行う。

use entity::{notifications, projects, tasks, tenants};

use common::notifications::{
    TYPE_ASSIGNED, TYPE_COMMENT_ADDED, TYPE_DEADLINE_SOON, TYPE_MENTIONED, TYPE_PR_MERGED,
    TYPE_REVIEW_FINDING_CHANGED, TYPE_REVIEW_ROUND_CREATED, TYPE_STATUS_CHANGED,
};

/// 件名に載せるタスクタイトルの長さ。長い件名はクライアント側で切られるので、
/// こちらで char 境界を守って切る（バイト境界で切るとタイトルが壊れる）。
const TITLE_MAX_CHARS: usize = 60;

pub struct Mail {
    pub subject: String,
    pub text: String,
    pub html: String,
}

pub(crate) fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn truncate(value: &str) -> String {
    let mut out: String = value.chars().take(TITLE_MAX_CHARS).collect();
    if value.chars().count() > TITLE_MAX_CHARS {
        out.push('…');
    }
    out
}

/// payload の文字列フィールド。無ければ空文字（本題は出す）。
fn field<'a>(payload: &'a serde_json::Value, key: &str) -> &'a str {
    payload
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
}

fn number(payload: &serde_json::Value, key: &str) -> i64 {
    payload
        .get(key)
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0)
}

fn severity_counts(payload: &serde_json::Value) -> String {
    let counts = payload.get("counts");
    let count = |key: &str| {
        counts
            .and_then(|c| c.get(key))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
    };
    format!(
        "high {} / medium {} / low {} / nit {}",
        count("high"),
        count("medium"),
        count("low"),
        count("nit")
    )
}

/// タスクの表示名（`#12 タイトル`）。タスクが引けない通知では種別だけを出す。
fn task_label(task: Option<&tasks::Model>) -> String {
    match task {
        Some(task) => format!("#{} {}", task.seq_id, truncate(&task.title)),
        None => String::new(),
    }
}

/// 画面の URL。タスク系はタスク詳細、レビュー系は指摘一覧
/// （フロントの `taskDetailHref` / 要約コメントのリンクと同じ形）。
fn link(
    notification: &notifications::Model,
    task: Option<&tasks::Model>,
    project: &projects::Model,
    tenant: &tenants::Model,
    app_url: &str,
) -> Option<String> {
    let base = app_url.trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    match notification.notification_type.as_str() {
        TYPE_REVIEW_ROUND_CREATED | TYPE_REVIEW_FINDING_CHANGED => Some(format!(
            "{base}/{}/projects/{}/reviews?pr={}",
            tenant.display_id,
            project.key,
            number(&notification.payload, "pr_number")
        )),
        // レビュワー宛ての `pr_merged` はタスクに結ばれていない。レビュー画面のその PR へ
        TYPE_PR_MERGED if task.is_none() => Some(format!(
            "{base}/{}/projects/{}/reviews?pr={}",
            tenant.display_id,
            project.key,
            number(&notification.payload, "number")
        )),
        _ => task.map(|task| {
            format!(
                "{base}/{}/projects/{}/tasks/{}-{}",
                tenant.display_id, project.key, project.key, task.seq_id
            )
        }),
    }
}

/// 件名と本文 1 行目。未知の種別は種別名と payload をそのまま出す
/// （送らないより、何が起きたかを伝える方がよい）。
///
/// Webhook の Discord 整形（`service::webhooks::discord_message`）もレビュー系の要約に使う。
pub fn subject_and_line(
    notification_type: &str,
    payload: &serde_json::Value,
    task: Option<&tasks::Model>,
) -> (String, String) {
    let label = task_label(task);
    match notification_type {
        TYPE_ASSIGNED => (
            format!("[Koyori] {label} の担当になりました"),
            format!(
                "{} があなたを {label} の担当（{}）に追加しました。",
                field(payload, "assigned_by"),
                field(payload, "role")
            ),
        ),
        TYPE_MENTIONED => {
            // 説明文のメンションは `source` を持つ（コメントのメンションは `comment_id`）
            let place = if payload.get("source").and_then(|v| v.as_str())
                == Some(crate::notifications::PAYLOAD_SOURCE_TASK_DESCRIPTION)
            {
                "の説明文"
            } else {
                "のコメント"
            };
            (
                format!("[Koyori] {label} でメンションされました"),
                format!(
                    "{} が {label} {place}であなたにメンションしました。",
                    field(payload, "author")
                ),
            )
        }
        TYPE_COMMENT_ADDED => (
            format!("[Koyori] {label} にコメントが追加されました"),
            format!(
                "{} が {label} にコメントしました。",
                field(payload, "author")
            ),
        ),
        TYPE_STATUS_CHANGED => (
            format!(
                "[Koyori] {label} のステータスが {} → {}",
                field(payload, "from"),
                field(payload, "to")
            ),
            format!(
                "{} が {label} のステータスを {} から {} へ変更しました。",
                field(payload, "changed_by"),
                field(payload, "from"),
                field(payload, "to")
            ),
        ),
        TYPE_DEADLINE_SOON => {
            let which = match field(payload, "kind") {
                "soft" => "の仮締めは",
                "hard" => "の Deadline は",
                _ => "の期限は",
            };
            // payload は RFC 3339 の UTC。読める形にするだけで時差は足さない（宛先の時間帯を持っていない）
            let raw = field(payload, "deadline");
            let deadline = chrono::DateTime::parse_from_rfc3339(raw)
                .map(|d| {
                    d.with_timezone(&chrono::Utc)
                        .format("%Y-%m-%d %H:%M UTC")
                        .to_string()
                })
                .unwrap_or_else(|_| raw.to_string());
            (
                format!("[Koyori] {label} の期限が近づいています"),
                format!("{label} {which} {deadline} です。"),
            )
        }
        TYPE_REVIEW_ROUND_CREATED => (
            format!(
                "[Koyori] PR #{} のレビュー R{}（{}）",
                number(payload, "pr_number"),
                number(payload, "round"),
                severity_counts(payload)
            ),
            format!(
                "{} が PR #{} のレビュー R{} を起票しました。\n{}",
                field(payload, "reviewer"),
                number(payload, "pr_number"),
                number(payload, "round"),
                field(payload, "summary_excerpt")
            ),
        ),
        TYPE_REVIEW_FINDING_CHANGED => (
            format!(
                "[Koyori] 指摘「{}」が {} → {}",
                truncate(field(payload, "title")),
                field(payload, "from"),
                field(payload, "to")
            ),
            format!(
                "{} が PR #{} の指摘「{}」を {} から {} へ変更しました。",
                field(payload, "actor"),
                number(payload, "pr_number"),
                truncate(field(payload, "title")),
                field(payload, "from"),
                field(payload, "to")
            ),
        ),
        TYPE_PR_MERGED => (
            format!(
                "[Koyori] PR #{} がマージされました",
                number(payload, "number")
            ),
            format!(
                "{}/{} の PR #{}「{}」がマージされました。",
                field(payload, "repo_owner"),
                field(payload, "repo_name"),
                number(payload, "number"),
                truncate(field(payload, "title"))
            ),
        ),
        other => (format!("[Koyori] {other}"), format!("{other}: {payload}")),
    }
}

pub fn render(
    notification: &notifications::Model,
    task: Option<&tasks::Model>,
    project: &projects::Model,
    tenant: &tenants::Model,
    app_url: &str,
) -> Mail {
    let (subject, line) =
        subject_and_line(&notification.notification_type, &notification.payload, task);
    let url = link(notification, task, project, tenant, app_url);

    let text = match &url {
        Some(url) => format!("{line}\n{url}\n"),
        None => format!("{line}\n"),
    };
    let html = match &url {
        Some(url) => format!(
            "<p>{}</p><p><a href=\"{}\">{}</a></p>",
            escape(&line),
            escape(url),
            escape(url)
        ),
        None => format!("<p>{}</p>", escape(&line)),
    };
    Mail {
        subject,
        text,
        html,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::prelude::Uuid;

    fn notification(notification_type: &str, payload: serde_json::Value) -> notifications::Model {
        notifications::Model {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            task_id: None,
            project_id: Some(Uuid::new_v4()),
            notification_type: notification_type.into(),
            payload,
            read_at: None,
            created_at: chrono::Utc::now().into(),
            email_queued_at: Some(chrono::Utc::now().into()),
            emailed_at: None,
            email_attempts: 0,
        }
    }

    fn task(title: &str) -> tasks::Model {
        tasks::Model {
            id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            seq_id: 12,
            title: title.into(),
            description: None,
            status_id: Uuid::new_v4(),
            priority: entity::tasks::TaskPriority::Medium,
            progress_pct: 0,
            progress_before_done: None,
            parent_task_id: None,
            milestone_id: None,
            soft_deadline: None,
            hard_deadline: None,
            planned_start_on: None,
            require_all_assignees_done: false,
            task_type_id: None,
            estimated_minutes: None,
            is_archived: false,
            created_by: Uuid::new_v4(),
            created_at: chrono::Utc::now().into(),
            updated_at: chrono::Utc::now().into(),
            deleted_at: None,
            sprint_id: None,
            completed_at: None,
            members_only: false,
            created_via: None,
            search_vector: None,
        }
    }

    fn project() -> projects::Model {
        projects::Model {
            id: Uuid::new_v4(),
            name: "Koyori".into(),
            description: String::new(),
            tenant_id: Uuid::new_v4(),
            icon_emoji: None,
            icon_url: None,
            icon_storage_key: None,
            key: "KOY".into(),
            personal_owner_id: None,
            inherit_tenant_members: true,
            default_status_id: None,
            default_done_status_id: None,
            is_public: false,
            public_attachments: false,
            public_reviews: false,
            auto_progress_on_done: false,
        }
    }

    fn tenant() -> tenants::Model {
        tenants::Model {
            id: Uuid::new_v4(),
            display_id: "acme".into(),
            name: "Acme".into(),
            description: String::new(),
            icon_url: None,
            icon_emoji: None,
            icon_storage_key: None,
            drive_quota_bytes: None,
            require_2fa: false,
            allow_public_projects: false,
        }
    }

    #[test]
    fn task_types_carry_seq_id_and_detail_url() {
        let task = task("OAuth 対応");
        let mail = render(
            &notification(
                TYPE_ASSIGNED,
                serde_json::json!({"assigned_by": "田中", "role": "primary"}),
            ),
            Some(&task),
            &project(),
            &tenant(),
            "http://localhost:3000/",
        );
        assert_eq!(mail.subject, "[Koyori] #12 OAuth 対応 の担当になりました");
        assert!(
            mail.text
                .contains("http://localhost:3000/acme/projects/KOY/tasks/KOY-12"),
            "text: {}",
            mail.text
        );
    }

    #[test]
    fn review_types_carry_pr_number() {
        let mail = render(
            &notification(
                TYPE_REVIEW_ROUND_CREATED,
                serde_json::json!({"pr_number": 618, "round": 2, "counts": {"high": 1, "medium": 2}}),
            ),
            None,
            &project(),
            &tenant(),
            "http://localhost:3000",
        );
        assert_eq!(
            mail.subject,
            "[Koyori] PR #618 のレビュー R2（high 1 / medium 2 / low 0 / nit 0）"
        );
        assert!(mail.text.contains("/projects/KOY/reviews?pr=618"));
    }

    /// レビュワー宛て（タスク無し）の `pr_merged` はレビュー画面のその PR へ、タスク宛てはタスクへ。
    #[test]
    fn pr_merged_links_to_review_or_task() {
        let payload = serde_json::json!({
            "number": 87, "title": "feat: OAuth", "html_url": "https://github.com/acme/api/pull/87",
            "repo_owner": "acme", "repo_name": "api",
        });
        let mail = render(
            &notification(TYPE_PR_MERGED, payload.clone()),
            None,
            &project(),
            &tenant(),
            "http://localhost:3000",
        );
        assert_eq!(mail.subject, "[Koyori] PR #87 がマージされました");
        assert!(mail.text.contains("acme/api の PR #87「feat: OAuth」"));
        assert!(mail.text.contains("/projects/KOY/reviews?pr=87"));

        let mail = render(
            &notification(TYPE_PR_MERGED, payload),
            Some(&task("t")),
            &project(),
            &tenant(),
            "http://localhost:3000",
        );
        assert!(
            mail.text.contains("/projects/KOY/tasks/KOY-"),
            "{}",
            mail.text
        );
    }

    /// 期限の通知は kind を日本語にし、期限を UTC の読める形で出す（生の payload を出さない）。
    #[test]
    fn deadline_soon_names_kind_and_deadline() {
        let task = task("OAuth 対応");
        let mail = render(
            &notification(
                TYPE_DEADLINE_SOON,
                serde_json::json!({"kind": "hard", "deadline": "2026-11-02T03:04:05.123456Z"}),
            ),
            Some(&task),
            &project(),
            &tenant(),
            "http://localhost:3000",
        );
        assert_eq!(
            mail.subject,
            "[Koyori] #12 OAuth 対応 の期限が近づいています"
        );
        assert!(
            mail.text
                .starts_with("#12 OAuth 対応 の Deadline は 2026-11-02 03:04 UTC です。\n"),
            "text: {}",
            mail.text
        );
        assert!(mail.text.contains("/projects/KOY/tasks/KOY-12"));

        let (_, line) = subject_and_line(
            TYPE_DEADLINE_SOON,
            &serde_json::json!({"kind": "soft", "deadline": "2026-11-02T03:04:05Z"}),
            Some(&task),
        );
        assert_eq!(
            line,
            "#12 OAuth 対応 の仮締めは 2026-11-02 03:04 UTC です。"
        );
    }

    /// payload が空でも、種別ごとの件名は出して落ちない。
    #[test]
    fn empty_payload_does_not_panic() {
        for notification_type in [
            TYPE_ASSIGNED,
            TYPE_MENTIONED,
            TYPE_COMMENT_ADDED,
            TYPE_STATUS_CHANGED,
            TYPE_DEADLINE_SOON,
            TYPE_REVIEW_ROUND_CREATED,
            TYPE_REVIEW_FINDING_CHANGED,
            TYPE_PR_MERGED,
            "unknown_type",
        ] {
            let mail = render(
                &notification(notification_type, serde_json::json!({})),
                None,
                &project(),
                &tenant(),
                "",
            );
            assert!(mail.subject.starts_with("[Koyori]"));
            assert!(!mail.text.is_empty());
        }
    }

    /// 件名は char 境界で切る（マルチバイトのタイトルで panic しない）。
    #[test]
    fn long_multibyte_title_is_truncated_on_char_boundary() {
        let task = task(&"あ".repeat(200));
        let mail = render(
            &notification(TYPE_ASSIGNED, serde_json::json!({})),
            Some(&task),
            &project(),
            &tenant(),
            "http://localhost:3000",
        );
        assert!(mail.subject.contains(&"あ".repeat(TITLE_MAX_CHARS)));
        assert!(mail.subject.contains('…'));
    }

    /// HTML 本文に生のタグを通さない。
    #[test]
    fn html_escapes_payload() {
        let mail = render(
            &notification(
                TYPE_COMMENT_ADDED,
                serde_json::json!({"author": "<script>alert(1)</script>"}),
            ),
            Some(&task("t")),
            &project(),
            &tenant(),
            "http://localhost:3000",
        );
        assert!(!mail.html.contains("<script>"), "html: {}", mail.html);
        assert!(mail.html.contains("&lt;script&gt;"));
    }
}
