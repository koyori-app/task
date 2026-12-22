//! GitHub 連携行の作成・付け替え・解除と、連携行の読み取り。
//!
//! 作成・付け替え・解除は、同じ `installation_id` を鍵にした advisory lock で直列化する。
//! 認可、Redis の state、ジョブの投入はハンドラーに残す。

use crate::db_handle::DbConn;
use common::error::AppError;
use common::settings::GithubAppSettings;
use sea_orm::prelude::Uuid;
use sea_orm::{
    ColumnTrait, DbErr, EntityTrait, QueryFilter, QueryOrder, TransactionSession, TransactionTrait,
};

use crate::forge::integration::{self, GithubIntegration, Integration};
use crate::github::github_app;
use entity::{forge_integrations, github_issue_links, projects, tenants};

/// インストール完了後に戻す frontend の設定ページ URL。
/// frontend のルートは display_id / プロジェクトキー基準（`/{display_id}/projects/{key}/settings`）
/// のため、UUID から引き直して組み立てる（UUID 直書きの旧 URL は実在せず 404 になっていた）。
pub async fn settings_redirect_url<C: DbConn>(
    db: &C,
    frontend_base_url: &str,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<String, AppError> {
    let db = db.conn();
    let tenant = tenants::Entity::find_by_id(tenant_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let project = projects::Entity::find_by_id(project_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let base = frontend_base_url.trim_end_matches('/');
    Ok(format!(
        "{base}/{}/projects/{}/settings?section=integrations",
        tenant.display_id, project.key
    ))
}

/// 連携行を作る、または付け替える。
///
/// 解除（[`disconnect`]）と同じ installation_id キーの advisory lock を
/// 取ってから書き込む。解除側が「共有判定 → アンインストール → 行削除」を行う間に
/// ここが連携行を増減させると、アンインストール済みの installation を指す行だけが
/// 残る（またはその逆の）競合が成立するため、installation の全変更経路で直列化する。
///
/// 内側の `Err` はロック内での Installation Access Token の取り直しの失敗（GitHub 側の
/// 消滅か一時障害）。呼び出し元ごとに復旧の仕方が違う（callback は設定画面へ理由付きで
/// 戻す、選択確定 API はステータスで返す）ので、DB などの失敗（外側の `Err`）と分けて返す。
#[allow(clippy::too_many_arguments)]
pub async fn upsert<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    http: &reqwest::Client,
    github: &GithubAppSettings,
    project_id: Uuid,
    user_id: Uuid,
    installation_id: i64,
    repo_owner: &str,
    repo_name: &str,
) -> Result<Result<(), anyhow::Error>, AppError> {
    let db = db.conn();
    let app = github_app(http, github);
    let now = chrono::Utc::now();

    // ロックすべき「現在行の installation_id」は読むまで分からないので、
    // 事前読み → ロック → 読み直しで確定し、ずれていたら取り直す。
    let mut previous_installation_id = integration::find_github_for_project(db, project_id)
        .await?
        .map(|m| m.installation_id);

    loop {
        let txn = db.begin().await?;

        // 別の installation へ付け替える場合は新旧両方を昇順でロックする
        // （複数ロックの取得順を固定しないとデッドロックし得る）。
        // transaction-scoped advisory lock なので commit / rollback 時に必ず解放される。
        let mut lock_ids = vec![installation_id];
        if let Some(old) = previous_installation_id
            && old != installation_id
        {
            lock_ids.push(old);
        }
        lock_ids.sort_unstable();
        for id in &lock_ids {
            common::db::execute_bound(&txn, "SELECT pg_advisory_xact_lock(?)", vec![(*id).into()])
                .await?;
        }

        // ロック待ちの間に行が変わっていたら、その installation_id のロックを取り直す。
        // 1 プロジェクトに連携は 1 つなので、Forgejo と連携中なら行に触らずに断る。
        let existing = match integration::lock_for_project(&txn, project_id).await? {
            Some(Integration::Github(row)) => Some(row),
            Some(Integration::Forgejo(_) | Integration::Gitlab(_)) => {
                return Err(integration_already_connected());
            }
            None => None,
        };
        if let Some(current) = existing.as_ref().map(|m| m.installation_id)
            && !lock_ids.contains(&current)
        {
            previous_installation_id = Some(current);
            txn.rollback().await?;
            continue;
        }

        // インストールがまだ使えることはロックの内側で確かめ、そのトークンを保存する。
        // ロックの外で済ませると、その後に最後の参照の解除がアンインストールまで終えた
        // installation へ連携行を作ってしまう（解除は同じロック下で GitHub 側を消す）。
        let access = match app.installation_access_token(installation_id).await {
            Ok(access) => access,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    installation_id,
                    "github installation access token failed while connecting"
                );
                return Ok(Err(e));
            }
        };
        let token_enc =
            auth_core::crypto::encrypt_token(&github.github_token_encryption_key, &access.token)
                .map_err(AppError::Internal)?;

        if let Some(model) = existing {
            // 再連携: created_by / created_at は変更しない
            let repo_changed = model.repo_owner != repo_owner || model.repo_name != repo_name;
            if repo_changed {
                // 旧リポジトリの Issue に紐づくリンクを残すと、書き戻しや再インポートが
                // 新リポジトリの同番号 Issue を上書きする。連携先変更と同一トランザクションで消す。
                // 消す前に ID 順で取る（書き戻しの一括の要求と取る順を揃え、デッドロックしないため）。
                common::db::execute_bound(
                    &txn,
                    "SELECT id FROM github_issue_links WHERE project_id = $1 ORDER BY id FOR UPDATE",
                    vec![project_id.into()],
                )
                .await?;
                github_issue_links::Entity::delete_many()
                    .filter(github_issue_links::Column::ProjectId.eq(project_id))
                    .exec(&txn)
                    .await?;
            }
            integration::update_github(
                &txn,
                model.id,
                project_id,
                installation_id,
                repo_owner,
                repo_name,
                token_enc,
                access.expires_at,
            )
            .await?;
        } else {
            // 同時の接続（ほかのホストを含む）とは project_id の UNIQUE で 1 本だけが通る
            integration::insert_github(
                &txn,
                project_id,
                installation_id,
                repo_owner,
                repo_name,
                token_enc,
                access.expires_at,
                user_id,
                now.into(),
            )
            .await
            .map_err(|e| {
                if common::db::is_postgres_unique_violation(&e) {
                    integration_already_connected()
                } else {
                    e.into()
                }
            })?;
        }
        txn.commit().await?;
        return Ok(Ok(()));
    }
}

/// プロジェクトが別のホストと連携中（または同時の接続に負けた）
pub fn integration_already_connected() -> AppError {
    AppError::ConflictDetail("integration-already-connected".into())
}

/// プロジェクトの連携行を解除し、確定した `installation_id` を返す。
///
/// `installation_id` は呼び手が入口で読んだ値。ロック待ちの間に付け替えられていれば
/// 新しい値で取り直す。`may_uninstall` が真で、ほかのプロジェクトが使っていなければ、
/// GitHub 側のインストールも消す。
pub async fn disconnect<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    http: &reqwest::Client,
    github: &GithubAppSettings,
    project_id: Uuid,
    mut installation_id: i64,
    may_uninstall: bool,
) -> Result<i64, AppError> {
    let db = db.conn();
    loop {
        let txn = db.begin().await?;

        // 同じ installation の変更を直列化する（連携側 [`upsert`] と同じキー）。
        // 共有する 2 プロジェクトを同時に解除して両方が shared=true と判断し
        // GitHub App だけ残す競合や、共有判定の後に連携行が増減する競合を防ぐ。
        // transaction-scoped advisory lock なので commit / rollback 時に必ず解放される。
        common::db::execute_bound(
            &txn,
            "SELECT pg_advisory_xact_lock(?)",
            vec![installation_id.into()],
        )
        .await?;

        // ロック待ちの間に再連携で installation が変わっていたら、新しい ID のロックを
        // 取り直す。古い ID のロック下で新しい installation を解除してはいけない。
        let Some(Integration::Github(locked_row)) =
            integration::lock_for_project(&txn, project_id).await?
        else {
            return Err(AppError::NotFound);
        };
        if locked_row.installation_id != installation_id {
            installation_id = locked_row.installation_id;
            txn.rollback().await?;
            continue;
        }

        // ロック取得後の最新状態で共有判定する。アンインストールはアカウント単位なので、
        // 他プロジェクトが使っている間は GitHub 側を消さない。
        let shared = integration::github()
            .filter(forge_integrations::Column::InstallationId.eq(installation_id))
            .filter(forge_integrations::Column::ProjectId.ne(project_id))
            .one(&txn)
            .await?
            .is_some();

        // GitHub 側を先に解除する（404/410 は冪等成功として処理済み）。DB を先に消すと、
        // GitHub 側の失敗時に installation_id が失われ再試行不能になる。
        //
        // アンインストールは GitHub 側の組織の全対象リポジトリから App を外すので、
        // テナントの信頼で任せられる人に限る。プロジェクト `Admin` の ACE だけで通る人は、
        // プロジェクトの連携行だけを解除し、App は GitHub 側に残す。
        if !shared && may_uninstall {
            github_app(http, github)
                .delete_installation(installation_id)
                .await
                .map_err(|e| {
                    tracing::error!(error = %e, installation_id, "github delete_installation failed");
                    AppError::Internal(e)
                })?;
        }

        integration::delete(&txn, locked_row.id).await?;
        txn.commit().await?;
        return Ok(installation_id);
    }
}

/// そのテナントのプロジェクトのうち、このインストールを使っているもの。
pub async fn project_ids_using_installation<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    installation_id: i64,
) -> Result<Vec<Uuid>, DbErr> {
    let db = db.conn();
    Ok(integration::github()
        .filter(forge_integrations::Column::InstallationId.eq(installation_id))
        .inner_join(projects::Entity)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .all(db)
        .await?
        .into_iter()
        .map(|row| row.project_id)
        .collect())
}

/// テナントの GitHub 連携行（古い順）。
pub async fn list_for_tenant<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
) -> Result<Vec<GithubIntegration>, DbErr> {
    let db = db.conn();
    integration::github_all(
        db,
        integration::github()
            .inner_join(projects::Entity)
            .filter(projects::Column::TenantId.eq(tenant_id))
            .order_by_asc(forge_integrations::Column::CreatedAt)
            .order_by_asc(forge_integrations::Column::Id),
    )
    .await
}

/// テナントの GitHub 連携行を ID で 1 件引く。
pub async fn find_in_tenant<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    integration_id: Uuid,
) -> Result<Option<GithubIntegration>, DbErr> {
    let db = db.conn();
    integration::github_one(
        db,
        integration::github()
            .filter(forge_integrations::Column::Id.eq(integration_id))
            .inner_join(projects::Entity)
            .filter(projects::Column::TenantId.eq(tenant_id)),
    )
    .await
}

/// webhook の宛先になる連携行。`repo`（owner, name）が無ければ installation 配下の全件。
pub async fn for_webhook<C: DbConn>(
    db: &C,
    installation_id: i64,
    repo: Option<(&str, &str)>,
) -> Result<Vec<forge_integrations::Model>, DbErr> {
    let db = db.conn();
    let mut query = integration::github()
        .filter(forge_integrations::Column::InstallationId.eq(installation_id));

    if let Some((owner, name)) = repo {
        query = query.filter(forge_integrations::Column::RepositoryId.in_subquery(
            crate::forge::repository::ids_by_name(
                integration::GITHUB_HOST,
                integration::GITHUB_HOST_URL,
                owner,
                name,
                false,
            ),
        ));
    }

    query.all(db).await
}
