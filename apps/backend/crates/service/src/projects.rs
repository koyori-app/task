//! プロジェクト本体の作成・一覧・更新・削除。

use crate::db_handle::DbConn;
use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use sea_orm::prelude::Uuid;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbErr, EntityTrait, PaginatorTrait, QueryFilter, RuntimeErr, Statement,
    TransactionTrait,
};

use crate::access::{listable_projects, visible_among_projects};
use crate::db::is_postgres_unique_violation;
use crate::error::AppError;
use crate::forge::integration::{ForgejoIntegration, GitlabIntegration};
use crate::project_icon;
use crate::project_members::{lock_membership_changes, require_project_admin};
use crate::project_responses::{build_project_response, build_project_responses};
use crate::storage::StorageBackend;
use entity::{drive_folders, project_members, project_statuses, projects};
use payload::projects::*;

fn generate_project_key(name: &str) -> String {
    let upper: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .take(10)
        .collect();
    if upper.is_empty() {
        "PROJ".to_string()
    } else {
        upper
    }
}

fn validate_project_key(key: &str) -> bool {
    let chars: Vec<char> = key.chars().collect();
    (chars.len() >= 2 && chars.len() <= 10)
        && chars[0].is_ascii_uppercase()
        && chars[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() && (c.is_ascii_uppercase() || c.is_ascii_digit()))
}

const INVALID_PROJECT_KEY_MESSAGE: &str = "key は 2〜10 文字で、先頭は大文字英字、残りは大文字英字または数字で入力してください（例: ENG, BACK）";

/// テナントのプロジェクトを 1 件読む。無ければ `NotFound`。
pub async fn find_project<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    id: Uuid,
) -> Result<projects::Model, AppError> {
    let db = db.conn();
    projects::Entity::find_by_id(id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// プロジェクトを、ドライブのフォルダー・既定のステータス・既定の種別ごと作る。
pub async fn create_project(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    user_id: Uuid,
    payload: CreateProjectRequest,
) -> Result<ProjectResponse, AppError> {
    let db = db.conn();
    let explicit_key = payload.key;
    let mut key = match explicit_key.as_ref() {
        Some(k) if validate_project_key(k) => k.clone(),
        Some(_) => {
            return Err(AppError::BadRequestDetail(
                INVALID_PROJECT_KEY_MESSAGE.into(),
            ));
        }
        None => {
            let generated = generate_project_key(&payload.name);
            if validate_project_key(&generated) {
                generated
            } else {
                "PROJ".to_string()
            }
        }
    };
    let (txn, model) = loop {
        // UNIQUE 違反で Postgres がトランザクションを中止するので、試行ごとに張り直す
        let txn = db.begin().await?;
        let project = projects::ActiveModel {
            id: Set(Uuid::new_v4()),
            name: Set(payload.name.clone()),
            description: Set(payload.description.clone()),
            tenant_id: Set(tenant_id),
            icon_emoji: Set(payload.icon_emoji.clone()),
            icon_url: Set(payload.icon_url.clone()),
            icon_storage_key: Set(None),
            key: Set(key.clone()),
            personal_owner_id: Set(None),
            inherit_tenant_members: Set(true),
            default_status_id: Set(None),
            default_done_status_id: Set(None),
            is_public: Set(false),
            public_attachments: Set(false),
            public_reviews: Set(false),
            auto_progress_on_done: Set(false),
        };
        match project.insert(&txn).await {
            Ok(model) => break (txn, model),
            Err(e) if explicit_key.is_none() && is_postgres_unique_violation(&e) => {
                txn.rollback().await?;
                let suffix = Uuid::new_v4().simple().to_string().to_ascii_uppercase();
                let suffix = &suffix[..4];
                let max_base = 10usize.saturating_sub(suffix.len()).max(2);
                key = format!("{}{}", &key[..key.len().min(max_base)], suffix);
                if !validate_project_key(&key) {
                    return Err(AppError::Conflict);
                }
            }
            Err(e) => return Err(e.into()),
        }
    };

    let drive_folder = drive_folders::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set(model.name.clone()),
        parent_id: Set(None),
        tenant_id: Set(tenant_id),
        project_id: Set(Some(model.id)),
        created_by: Set(user_id),
        created_at: Set(chrono::Utc::now().into()),
    };
    drive_folder.insert(&txn).await?;
    seed_default_statuses(&txn, model.id).await?;
    crate::task_types::seed_default_task_types(&txn, model.id).await?;
    txn.commit().await?;

    build_project_response(db, model).await
}

/// 新規プロジェクトに既定のワークフローステータスを seed する（#368）。
/// personal project 側（my_tasks の seed_personal_project_defaults）と異なり、
/// 通常プロジェクトはカンバン前提の 5 ステータスを用意する。
async fn seed_default_statuses(
    txn: &sea_orm::DatabaseTransaction,
    project_id: Uuid,
) -> Result<(), AppError> {
    use project_statuses::StatusCategory::{Done, InProgress, Review, Todo};
    let defaults = [
        ("Backlog", "#94a3b8", Todo),
        ("Todo", "#3b82f6", Todo),
        ("In Progress", "#f59e0b", InProgress),
        ("In Review", "#a855f7", Review),
        ("Done", "#22c55e", Done),
    ];
    let (mut default_status, mut default_done) = (None, None);
    for (position, (name, color, category)) in defaults.into_iter().enumerate() {
        let id = Uuid::new_v4();
        project_statuses::ActiveModel {
            id: Set(id),
            project_id: Set(project_id),
            name: Set(name.into()),
            color: Set(color.into()),
            position: Set(position as i16),
            category: Set(category),
            created_at: Set(chrono::Utc::now().into()),
        }
        .insert(txn)
        .await?;
        match name {
            "Todo" => default_status = Some(id),
            "Done" => default_done = Some(id),
            _ => {}
        }
    }
    projects::Entity::update_many()
        .col_expr(
            projects::Column::DefaultStatusId,
            Expr::value(default_status),
        )
        .col_expr(
            projects::Column::DefaultDoneStatusId,
            Expr::value(default_done),
        )
        .filter(projects::Column::Id.eq(project_id))
        .exec(txn)
        .await?;
    Ok(())
}

/// 利用者に見せるプロジェクトの一覧（個人プロジェクトを除く）。
pub async fn list_projects<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    guest_project_ids: Option<HashSet<Uuid>>,
) -> Result<Vec<ProjectResponse>, AppError> {
    let db = db.conn();
    // project-only の客分には、明示 member の project だけに絞って返す（公開 project は
    // 含めぬ）。frontend の project 解決（projectKey→UUID）がこの一覧に依存するため、
    // 403 ではなく絞って開く（docs/dev/design/tenant-project-authz.md）
    if let Some(guest_project_ids) = guest_project_ids {
        let list = listable_projects(tenant_id)
            .filter(projects::Column::Id.is_in(guest_project_ids.into_iter().collect::<Vec<_>>()))
            .all(db)
            .await?;
        return build_project_responses(db, list).await;
    }

    // テナントメンバーには、今入れるプロジェクトを返す（`access::tenant_member_can_enter`）
    let candidates = listable_projects(tenant_id).all(db).await?;

    let visible_ids = visible_among_projects(db, tenant_id, &candidates, user_id).await?;
    let visible: Vec<_> = candidates
        .into_iter()
        .filter(|p| visible_ids.contains(&p.id))
        .collect();
    build_project_responses(db, visible).await
}

/// プロジェクトの名前・説明・アイコン・継承を更新する。`project` は [`find_project`] で読んだ行。
/// 本体を変えてよい人かは呼び出し側が先に確かめる。継承の切り替えはここでロックの中で確かめる。
pub async fn update_project(
    db: &impl DbConn<Conn = DatabaseConnection>,
    storage: &dyn StorageBackend,
    project: &projects::Model,
    user_id: Uuid,
    payload: UpdateProjectRequest,
) -> Result<ProjectResponse, AppError> {
    let db = db.conn();
    let (tenant_id, id) = (project.tenant_id, project.id);
    let txn = db.begin().await?;
    if let Some(inherit) = payload.inherit_tenant_members {
        // 個人プロジェクトは継承の対象外（本人だけが入れる）
        if project.is_personal() {
            return Err(AppError::BadRequestDetail(
                "personal-project-inheritance".into(),
            ));
        }
        // 入れる人を変える操作なので、メンバーの追加や削除と同じロックの中で、同じ人に許す
        lock_membership_changes(&txn, tenant_id).await?;
        require_project_admin(&txn, tenant_id, id, user_id).await?;
        // メンバーが一人も載っていないのに継承を切ると、オーナーと Admin のほかは誰も入れなくなる
        if !inherit
            && project_members::Entity::find()
                .filter(project_members::Column::ProjectId.eq(id))
                .count(&txn)
                .await?
                == 0
        {
            return Err(AppError::BadRequestDetail(
                "inheritance-needs-members".into(),
            ));
        }
    }
    // テナントの行（上の lock_membership_changes）の後に取る。テナントの削除と同じ順
    let project = project_icon::lock_project(&txn, tenant_id, id).await?;
    let old_icon_url = project.icon_url.clone();
    let old_icon_key = project.icon_storage_key.clone();
    let mut active: projects::ActiveModel = project.into();
    if let Some(inherit) = payload.inherit_tenant_members {
        active.inherit_tenant_members = Set(inherit);
    }
    if let Some(auto_progress) = payload.auto_progress_on_done {
        active.auto_progress_on_done = Set(auto_progress);
    }
    if let Some(name) = payload.name {
        active.name = Set(name);
    }
    if let Some(description) = payload.description {
        active.description = Set(description);
    }
    if payload.clear_icon_emoji {
        active.icon_emoji = Set(None);
    } else if let Some(icon_emoji) = payload.icon_emoji {
        active.icon_emoji = Set(Some(icon_emoji));
    }
    let icon_url = if payload.clear_icon_url {
        None
    } else {
        payload.icon_url.or_else(|| old_icon_url.clone())
    };
    // 画像を外すか別の URL にしたら、アップロードした画像は確定の後に消す
    let mut stale_icon_key = None;
    if icon_url != old_icon_url {
        active.icon_url = Set(icon_url);
        active.icon_storage_key = Set(None);
        stale_icon_key = old_icon_key;
    }
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    if let Some(key) = stale_icon_key {
        project_icon::delete_object(storage, &key).await;
    }
    build_project_response(db, updated).await
}

/// プロジェクトを消し、アップロードした画像も消す。消す前に読んだ Forgejo / GitLab の連携行を返す
/// （Webhook の片付けは呼び出し側がする）。使用中の行に当たったら譲ってやり直す（[`delete_yielding`]）。
pub async fn delete_project(
    db: &impl DbConn<Conn = DatabaseConnection>,
    storage: &dyn StorageBackend,
    tenant_id: Uuid,
    id: Uuid,
) -> Result<(Option<ForgejoIntegration>, Option<GitlabIntegration>), AppError> {
    let db = db.conn();
    let (icon_key, forgejo, gitlab) =
        delete_yielding(|lock_timeout| delete_project_once(db, tenant_id, id, lock_timeout))
            .await?;
    if let Some(key) = icon_key {
        project_icon::delete_object(storage, &key).await;
    }
    Ok((forgejo, gitlab))
}

type DeletedProject = (
    Option<String>,
    Option<ForgejoIntegration>,
    Option<GitlabIntegration>,
);

async fn delete_project_once(
    db: &DatabaseConnection,
    tenant_id: Uuid,
    id: Uuid,
    lock_timeout: Option<Duration>,
) -> Result<DeletedProject, AppError> {
    let txn = begin_delete(db, lock_timeout).await?;
    // 画像の差し替えと競っても、消す行が持っていた画像を消せるよう、行をロックして読み直す
    let project = project_icon::lock_project(&txn, tenant_id, id).await?;
    // Forgejo の hook は消した後に片付ける（連携行は CASCADE で消える）
    let forgejo = crate::forge::integration::find_forgejo_for_project(&txn, id).await?;
    // GitLab の Webhook は消した後に片付ける（連携行は CASCADE で消える）
    let gitlab = crate::forge::integration::find_gitlab_for_project(&txn, id).await?;
    projects::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    Ok((project.icon_storage_key, forgejo, gitlab))
}

/// 削除がロックを待つ上限。デッドロックの検出（既定の 1 秒）より短くし、削除の側が先に諦める
const DELETE_LOCK_TIMEOUT: Duration = Duration::from_millis(200);
const DELETE_RETRY_INTERVAL: Duration = Duration::from_millis(100);
/// 上限つきで試す回数。使い切ったら、上限を付けずにもう 1 回だけ試す
const DELETE_BOUNDED_ATTEMPTS: usize = 5;

/// プロジェクト・テナントの削除を、使用中の行に譲りながら試す。
///
/// 削除はプロジェクト行（テナント行）を専有したまま、配下の 20 あまりの表の行を `CASCADE` で取る。
/// ほかの経路はそれらの行を先に持ってから外部キーの検査でプロジェクト行を待つので、どの順に揃えても
/// 逆向きが残る。そこで削除の側が譲る。`attempt` には待ちの上限を渡し、上限を越えた（55P03）か
/// デッドロック（40P01）なら全部巻き戻して間を空け、やり直す。最後の 1 回は `None`（上限なし）を渡し、
/// 待ち続ける。それ以外のエラー（404・403 など）はそのまま返す。
/// `attempt` は 1 つのトランザクションで完結させ、確定後の処理（画像の削除など）は入れない。
pub(crate) async fn delete_yielding<T, F, Fut>(attempt: F) -> Result<T, AppError>
where
    F: Fn(Option<Duration>) -> Fut,
    Fut: Future<Output = Result<T, AppError>>,
{
    for _ in 0..DELETE_BOUNDED_ATTEMPTS {
        match attempt(Some(DELETE_LOCK_TIMEOUT)).await {
            Err(err) if is_lock_contention(&err) => {
                tokio::time::sleep(DELETE_RETRY_INTERVAL).await;
            }
            result => return result,
        }
    }
    attempt(None).await
}

/// [`delete_yielding`] の 1 回分のトランザクションを開く。上限があれば最初の文で `lock_timeout` を打つ
pub(crate) async fn begin_delete(
    db: &DatabaseConnection,
    lock_timeout: Option<Duration>,
) -> Result<DatabaseTransaction, DbErr> {
    let txn = db.begin().await?;
    if let Some(limit) = lock_timeout {
        // SET は値を bind で受けないので、数をそのまま書く
        txn.execute_raw(Statement::from_string(
            txn.get_database_backend(),
            format!("SET LOCAL lock_timeout = '{}ms'", limit.as_millis()),
        ))
        .await?;
    }
    Ok(txn)
}

/// ロックの待ちの上限切れ（55P03）かデッドロック（40P01）か
fn is_lock_contention(err: &AppError) -> bool {
    has_sql_state(err, &["55P03", "40P01"])
}

/// SERIALIZABLE で走る書き込みを試す回数。使い切ったら 409
const SERIALIZABLE_ATTEMPTS: usize = 3;

/// SERIALIZABLE で走る書き込み（`attempt` は 1 回分のトランザクション）を、直列化の失敗（40001）や
/// デッドロック（40P01）なら全部巻き戻して最初からやり直す（書き込みは確定した 1 回分だけ残る）。
/// 間は空けない（40001 はすぐのやり直しが Postgres の推奨。デッドロックは相手が進むので待てば通る）。
/// `operation` と `task_id` は、使い切ったときのログでどの要求かを辿るためだけに使う
pub(crate) async fn retry_serializable<T, F, Fut>(
    operation: &'static str,
    task_id: Uuid,
    mut attempt: F,
) -> Result<T, AppError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, AppError>>,
{
    let mut attempts = 0;
    loop {
        attempts += 1;
        match attempt().await {
            Err(err) if has_sql_state(&err, &["40001", "40P01"]) => {
                if attempts == SERIALIZABLE_ATTEMPTS {
                    // 循環の 409 と見分けられるよう、本文を分けて元のエラーをログに残す
                    tracing::warn!(
                        operation,
                        %task_id,
                        error = %err,
                        "serializable write kept failing to serialize"
                    );
                    return Err(AppError::ConflictDetail(
                        "ほかの更新と重なりました。もう一度お試しください".to_string(),
                    ));
                }
            }
            result => return result,
        }
    }
}

/// Postgres のエラーで、SQLSTATE が `codes` のどれかか
pub(crate) fn has_sql_state(err: &AppError, codes: &[&str]) -> bool {
    let AppError::Internal(err) = err else {
        return false;
    };
    let Some(DbErr::Exec(RuntimeErr::SqlxError(err)) | DbErr::Query(RuntimeErr::SqlxError(err))) =
        err.downcast_ref::<DbErr>()
    else {
        return false;
    };
    err.as_database_error()
        .and_then(|err| err.code())
        .is_some_and(|code| codes.contains(&code.as_ref()))
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::Mutex;

    use sea_orm::sqlx::error::{DatabaseError, ErrorKind};

    use super::*;

    /// SQLSTATE だけを持つ偽のデータベースのエラー
    #[derive(Debug)]
    struct FakeDbError(&'static str);

    impl std::fmt::Display for FakeDbError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "sqlstate {}", self.0)
        }
    }

    impl std::error::Error for FakeDbError {}

    impl DatabaseError for FakeDbError {
        fn message(&self) -> &str {
            self.0
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.0))
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    fn sqlx_err(code: &'static str) -> std::sync::Arc<sea_orm::sqlx::Error> {
        sea_orm::sqlx::Error::Database(Box::new(FakeDbError(code))).into()
    }

    fn exec_err(code: &'static str) -> AppError {
        DbErr::Exec(RuntimeErr::SqlxError(sqlx_err(code))).into()
    }

    fn query_err(code: &'static str) -> AppError {
        DbErr::Query(RuntimeErr::SqlxError(sqlx_err(code))).into()
    }

    #[test]
    fn lock_contention_is_lock_timeout_or_deadlock_from_exec_or_query() {
        for code in ["55P03", "40P01"] {
            assert!(is_lock_contention(&exec_err(code)), "Exec {code}");
            assert!(is_lock_contention(&query_err(code)), "Query {code}");
        }
        // 直列化の失敗・一意制約などは譲らない
        for code in ["40001", "23505", "23503"] {
            assert!(!is_lock_contention(&exec_err(code)), "Exec {code}");
            assert!(!is_lock_contention(&query_err(code)), "Query {code}");
        }
        // SqlxError でない DbErr、Internal でないエラーも譲らない
        assert!(!is_lock_contention(
            &DbErr::Exec(RuntimeErr::Internal("55P03".into())).into()
        ));
        assert!(!is_lock_contention(&DbErr::Custom("40P01".into()).into()));
        assert!(!is_lock_contention(&AppError::NotFound));
        assert!(!is_lock_contention(&AppError::Conflict));
    }

    /// `results` を先頭から順に返す `attempt` で `delete_yielding` を回し、渡された上限を記録する
    async fn run_yielding(
        results: Vec<Result<u32, AppError>>,
    ) -> (Result<u32, AppError>, Vec<Option<Duration>>) {
        let results = Mutex::new(results.into_iter());
        let calls = Mutex::new(Vec::new());
        let result = delete_yielding(|limit| {
            calls.lock().unwrap().push(limit);
            let next = results.lock().unwrap().next().expect("呼ばれすぎ");
            async move { next }
        })
        .await;
        (result, calls.into_inner().unwrap())
    }

    #[tokio::test]
    async fn yielding_returns_success_at_once() {
        let (result, calls) = run_yielding(vec![Ok(7)]).await;
        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls, vec![Some(DELETE_LOCK_TIMEOUT)]);
    }

    #[tokio::test]
    async fn yielding_returns_non_contention_error_at_once() {
        let (result, calls) = run_yielding(vec![Err(AppError::NotFound)]).await;
        assert!(matches!(result, Err(AppError::NotFound)));
        assert_eq!(calls.len(), 1);
        let (result, calls) = run_yielding(vec![Err(exec_err("23503"))]).await;
        assert!(matches!(result, Err(AppError::Internal(_))));
        assert_eq!(calls.len(), 1);
    }

    #[tokio::test]
    async fn yielding_retries_contention_until_success() {
        let (result, calls) =
            run_yielding(vec![Err(exec_err("55P03")), Err(query_err("40P01")), Ok(3)]).await;
        assert_eq!(result.unwrap(), 3);
        assert_eq!(calls, vec![Some(DELETE_LOCK_TIMEOUT); 3]);
    }

    #[tokio::test]
    async fn yielding_makes_last_attempt_without_limit() {
        let mut results: Vec<_> = (0..DELETE_BOUNDED_ATTEMPTS)
            .map(|_| Err(exec_err("55P03")))
            .collect();
        results.push(Err(exec_err("40P01")));
        let (result, calls) = run_yielding(results).await;
        // 上限なしの最後の 1 回の結果は、競合でもそのまま返す
        assert!(is_lock_contention(&result.unwrap_err()));
        let mut expected = vec![Some(DELETE_LOCK_TIMEOUT); DELETE_BOUNDED_ATTEMPTS];
        expected.push(None);
        assert_eq!(calls, expected);
    }

    /// `results` を先頭から順に返す `attempt` で `retry_serializable` を回し、呼ばれた回数を返す
    async fn run_serializable(
        results: Vec<Result<u32, AppError>>,
    ) -> (Result<u32, AppError>, usize) {
        let results = Mutex::new(results.into_iter());
        let calls = Mutex::new(0);
        let result = retry_serializable("test", Uuid::nil(), || {
            *calls.lock().unwrap() += 1;
            let next = results.lock().unwrap().next().expect("呼ばれすぎ");
            async move { next }
        })
        .await;
        (result, calls.into_inner().unwrap())
    }

    #[tokio::test]
    async fn serializable_retries_serialization_failure_and_deadlock_until_success() {
        let (result, calls) =
            run_serializable(vec![Err(exec_err("40001")), Err(query_err("40P01")), Ok(5)]).await;
        assert_eq!(result.unwrap(), 5);
        assert_eq!(calls, 3);
    }

    #[tokio::test]
    async fn serializable_returns_other_error_at_once() {
        let (result, calls) = run_serializable(vec![Err(exec_err("55P03"))]).await;
        assert!(matches!(result, Err(AppError::Internal(_))));
        assert_eq!(calls, 1);
        let (result, calls) = run_serializable(vec![Err(AppError::Conflict)]).await;
        assert!(matches!(result, Err(AppError::Conflict)));
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn serializable_gives_conflict_detail_after_last_attempt() {
        let results = (0..SERIALIZABLE_ATTEMPTS)
            .map(|i| Err(exec_err(if i % 2 == 0 { "40001" } else { "40P01" })))
            .collect();
        let (result, calls) = run_serializable(results).await;
        assert!(matches!(result, Err(AppError::ConflictDetail(_))));
        assert_eq!(calls, SERIALIZABLE_ATTEMPTS);
    }
}
