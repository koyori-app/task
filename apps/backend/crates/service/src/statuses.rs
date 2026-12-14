//! プロジェクトの既定のステータスと、区分ごとの先頭のステータスを引く。

use entity::project_statuses::{self, StatusCategory};
use entity::projects;
use sea_orm::sea_query::Query;
use sea_orm::{ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QueryOrder};
use uuid::Uuid;

// ポインターとステータスを 1 文で読む。2 文に分けると、付け替えの COMMIT をまたいで古い行を掴める
async fn pointed<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    pointer: projects::Column,
) -> Result<Option<project_statuses::Model>, DbErr> {
    project_statuses::Entity::find()
        .filter(
            project_statuses::Column::Id.in_subquery(
                Query::select()
                    .column(pointer)
                    .from(projects::Entity)
                    .and_where(projects::Column::Id.eq(project_id))
                    .to_owned(),
            ),
        )
        .one(db)
        .await
}

/// プロジェクトの既定のステータス。無ければ `None`
pub async fn default_status<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<project_statuses::Model>, DbErr> {
    pointed(db, project_id, projects::Column::DefaultStatusId).await
}

/// プロジェクトの既定の完了ステータス。無ければ `None`
pub async fn default_done_status<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<project_statuses::Model>, DbErr> {
    pointed(db, project_id, projects::Column::DefaultDoneStatusId).await
}

/// 区分の中で並び順が最初のステータス。無ければ `None`
pub async fn first_in_category<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    category: StatusCategory,
) -> Result<Option<project_statuses::Model>, DbErr> {
    project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .filter(project_statuses::Column::Category.eq(category))
        .order_by_asc(project_statuses::Column::Position)
        .order_by_asc(project_statuses::Column::Id)
        .one(db)
        .await
}
