use crate::db_handle::DbConn;
use crate::error::AppError;
// DTO 型（CustomFieldDefinitionSummary 等）は payload 側へ移動済み。ここはロジックのみ。
use chrono::NaiveDate;
use common::ids::ProjectId;
use entity::{project_custom_fields, task_custom_field_values, tasks};
use payload::custom_fields::{
    CreateCustomFieldRequest, CustomFieldDefinitionSummary, CustomFieldValueInput,
    MAX_CUSTOM_FIELD_URL_LEN, MAX_CUSTOM_FIELD_VALUE_LEN, TaskCustomFieldValueResponse,
    UpdateCustomFieldRequest,
};
use sea_orm::sea_query::{Expr, LockType, Query};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, ConnectionTrait,
    DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
    prelude::Uuid,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// 使用中の選択肢を外す更新の 409 の文言の先頭。画面が名前の重複の 409 と見分けるのに使う
/// （`custom-field-types.ts` の `OPTION_IN_USE_PREFIX`）
const OPTION_IN_USE_MESSAGE: &str = "使用中の選択肢は外せません";

pub fn validate_select_options(options: &Option<Value>) -> Result<(), AppError> {
    let Some(options) = options else {
        return Err(AppError::BadRequest);
    };
    let arr = options.as_array().ok_or(AppError::BadRequest)?;
    if arr.is_empty() {
        return Err(AppError::BadRequest);
    }
    let mut seen_values = HashSet::new();
    for item in arr {
        let obj = item.as_object().ok_or(AppError::BadRequest)?;
        let label = obj.get("label").and_then(|v| v.as_str());
        let value = obj.get("value").and_then(|v| v.as_str());
        if label.map(|s| s.trim().is_empty()).unwrap_or(true)
            || value.map(|s| s.trim().is_empty()).unwrap_or(true)
        {
            return Err(AppError::BadRequest);
        }
        // value に前後の空白があると lookup 時に不一致が起きるため拒否
        if value.map(|s| s != s.trim()).unwrap_or(false) {
            return Err(AppError::BadRequest);
        }
        // タスクの値の上限を超える選択肢は、定義できてもタスクに設定できない
        if value.is_some_and(|s| s.chars().count() as u64 > MAX_CUSTOM_FIELD_VALUE_LEN) {
            return Err(AppError::BadRequestDetail(
                "options: 選択肢の value は 10,000 文字以内で指定してください".into(),
            ));
        }
        if !seen_values.insert(value.unwrap()) {
            return Err(AppError::BadRequest);
        }
    }
    Ok(())
}

pub fn validate_custom_field_value(
    field: &project_custom_fields::Model,
    value: &str,
) -> Result<(), AppError> {
    if value.is_empty() {
        return Err(AppError::BadRequest);
    }
    match field.field_type {
        project_custom_fields::CustomFieldType::Text => Ok(()),
        project_custom_fields::CustomFieldType::Number => {
            let n = value.parse::<f64>().map_err(|_| AppError::BadRequest)?;
            if n.is_finite() {
                Ok(())
            } else {
                Err(AppError::BadRequest)
            }
        }
        project_custom_fields::CustomFieldType::Select => {
            let options = field.options.as_ref().ok_or(AppError::BadRequest)?;
            let arr = options.as_array().ok_or(AppError::BadRequest)?;
            let allowed: Vec<&str> = arr
                .iter()
                .filter_map(|o| o.get("value").and_then(|v| v.as_str()))
                .collect();
            if allowed.contains(&value) {
                Ok(())
            } else {
                Err(AppError::BadRequest)
            }
        }
        project_custom_fields::CustomFieldType::Date => {
            NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .map(|_| ())
                .map_err(|_| AppError::BadRequest)
        }
        project_custom_fields::CustomFieldType::Url => {
            if value.chars().count() > MAX_CUSTOM_FIELD_URL_LEN {
                return Err(AppError::BadRequestDetail(
                    "custom_field_values: url 型の値は 2,048 文字以内で指定してください".into(),
                ));
            }
            let parsed = url::Url::parse(value).map_err(|_| AppError::BadRequest)?;
            if matches!(parsed.scheme(), "http" | "https") {
                Ok(())
            } else {
                Err(AppError::BadRequest)
            }
        }
        project_custom_fields::CustomFieldType::Checkbox => {
            if value == "true" || value == "false" {
                Ok(())
            } else {
                Err(AppError::BadRequest)
            }
        }
    }
}

pub fn display_value_for(field: &project_custom_fields::Model, value: &str) -> String {
    if field.field_type != project_custom_fields::CustomFieldType::Select {
        return value.to_string();
    }
    let Some(options) = field.options.as_ref() else {
        return value.to_string();
    };
    let Some(arr) = options.as_array() else {
        return value.to_string();
    };
    for item in arr {
        if item.get("value").and_then(|v| v.as_str()) == Some(value) {
            return item
                .get("label")
                .and_then(|l| l.as_str())
                .unwrap_or(value)
                .to_string();
        }
    }
    value.to_string()
}

pub async fn load_task_custom_field_values<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
) -> Result<Vec<TaskCustomFieldValueResponse>, AppError> {
    Ok(load_tasks_custom_field_values(db, project_id, &[task_id])
        .await?
        .remove(&task_id)
        .unwrap_or_default())
}

/// 複数タスクのカスタムフィールド値を、フィールド定義 1 回・値 1 回の問い合わせでまとめて引く。
/// 返すのはタスク id ごとの一覧（各一覧の並びは 1 件ずつ引いた時と同じ）。
/// タスクが 0 件なら問い合わせない。
pub async fn load_tasks_custom_field_values<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<TaskCustomFieldValueResponse>>, AppError> {
    if task_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let fields = project_custom_fields::Entity::find()
        .filter(project_custom_fields::Column::ProjectId.eq(project_id))
        .order_by_asc(project_custom_fields::Column::Position)
        .order_by_asc(project_custom_fields::Column::CreatedAt)
        .all(db)
        .await?;
    let values = task_custom_field_values::Entity::find()
        .filter(task_custom_field_values::Column::TaskId.is_in(task_ids.iter().copied()))
        .all(db)
        .await?;
    let mut value_maps: HashMap<Uuid, HashMap<Uuid, String>> = HashMap::new();
    for v in values {
        if let Some(val) = v.value {
            value_maps
                .entry(v.task_id)
                .or_default()
                .insert(v.field_id, val);
        }
    }
    Ok(task_ids
        .iter()
        .map(|task_id| {
            let value_map = value_maps.get(task_id);
            let responses = fields
                .iter()
                .map(|field| {
                    let value = value_map.and_then(|m| m.get(&field.id)).cloned();
                    let display_value = value.as_deref().map(|v| display_value_for(field, v));
                    TaskCustomFieldValueResponse {
                        field: CustomFieldDefinitionSummary::from(field),
                        value,
                        display_value,
                    }
                })
                .collect();
            (*task_id, responses)
        })
        .collect())
}

/// カスタムフィールド値を upsert する。
/// **必ずトランザクション内で呼ぶこと。** 複数行を個別に INSERT/UPDATE/DELETE するため、
/// トランザクション外で呼ぶと並行リクエストで中途半端な状態が残るリスクがある。
/// 定義の行は `FOR SHARE` で持つ。検証してから書き終えるまでに選択肢が外されないようにする。
pub async fn upsert_task_custom_field_values<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    inputs: &[CustomFieldValueInput],
) -> Result<(), AppError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let field_ids: Vec<Uuid> = inputs.iter().map(|i| i.field_id).collect();
    let unique_ids: HashSet<Uuid> = field_ids.iter().copied().collect();
    if unique_ids.len() != field_ids.len() {
        return Err(AppError::BadRequest);
    }
    let fields = project_custom_fields::Entity::find()
        .filter(project_custom_fields::Column::ProjectId.eq(project_id))
        .filter(project_custom_fields::Column::Id.is_in(field_ids))
        .lock(LockType::Share)
        .all(db)
        .await?;
    if fields.len() != unique_ids.len() {
        return Err(AppError::BadRequest);
    }
    let field_map: HashMap<Uuid, project_custom_fields::Model> =
        fields.into_iter().map(|f| (f.id, f)).collect();
    for input in inputs {
        let field = field_map.get(&input.field_id).ok_or(AppError::BadRequest)?;
        match input.value.as_deref() {
            None | Some("") => {
                if field.is_required {
                    return Err(AppError::BadRequest);
                }
                task_custom_field_values::Entity::delete_many()
                    .filter(task_custom_field_values::Column::TaskId.eq(task_id))
                    .filter(task_custom_field_values::Column::FieldId.eq(input.field_id))
                    .exec(db)
                    .await?;
            }
            Some(value) => {
                validate_custom_field_value(field, value)?;
                let existing = task_custom_field_values::Entity::find()
                    .filter(task_custom_field_values::Column::TaskId.eq(task_id))
                    .filter(task_custom_field_values::Column::FieldId.eq(input.field_id))
                    .one(db)
                    .await?;
                if let Some(row) = existing {
                    let mut active: task_custom_field_values::ActiveModel = row.into();
                    active.value = Set(Some(value.to_string()));
                    active.update(db).await?;
                } else {
                    task_custom_field_values::ActiveModel {
                        task_id: Set(task_id),
                        field_id: Set(input.field_id),
                        value: Set(Some(value.to_string())),
                    }
                    .insert(db)
                    .await?;
                }
            }
        }
    }
    Ok(())
}

/// 必須カスタムフィールドが全て埋まっているか検証する。
/// `pending` に upsert 予定の値を渡すことで、DB への保存前でも正しく検証できる。
/// 新規作成時は DB 上に値がないため、`pending` で全値を渡す必要がある。
pub async fn ensure_required_custom_fields<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    pending: Option<&[CustomFieldValueInput]>,
) -> Result<(), AppError> {
    let required_fields = project_custom_fields::Entity::find()
        .filter(project_custom_fields::Column::ProjectId.eq(project_id))
        .filter(project_custom_fields::Column::IsRequired.eq(true))
        .all(db)
        .await?;
    if required_fields.is_empty() {
        return Ok(());
    }
    let existing = task_custom_field_values::Entity::find()
        .filter(task_custom_field_values::Column::TaskId.eq(task_id))
        .all(db)
        .await?;
    let mut value_map: HashMap<Uuid, Option<String>> = existing
        .into_iter()
        .map(|v| (v.field_id, v.value))
        .collect();
    if let Some(pending_values) = pending {
        for input in pending_values {
            value_map.insert(input.field_id, input.value.clone());
        }
    }
    for field in required_fields {
        let value = value_map.get(&field.id);
        let valid = matches!(value, Some(Some(v)) if !v.is_empty());
        if !valid {
            return Err(AppError::BadRequest);
        }
    }
    Ok(())
}

async fn next_position<C: ConnectionTrait>(db: &C, project_id: ProjectId) -> Result<i16, AppError> {
    let max = project_custom_fields::Entity::find()
        .filter(project_custom_fields::Column::ProjectId.eq(project_id))
        .order_by_desc(project_custom_fields::Column::Position)
        .one(db)
        .await?
        .map(|f| f.position)
        .unwrap_or(-1);
    Ok(max.saturating_add(1))
}

pub async fn list_custom_fields<C: DbConn>(
    db: &C,
    project_id: ProjectId,
) -> Result<Vec<project_custom_fields::Model>, AppError> {
    let db = db.conn();
    Ok(project_custom_fields::Entity::find()
        .filter(project_custom_fields::Column::ProjectId.eq(project_id))
        .order_by_asc(project_custom_fields::Column::Position)
        .order_by_asc(project_custom_fields::Column::CreatedAt)
        .all(db)
        .await?)
}

pub async fn create_custom_field<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    payload: CreateCustomFieldRequest,
) -> Result<project_custom_fields::Model, AppError> {
    let db = db.conn();
    if payload.field_type == project_custom_fields::CustomFieldType::Select {
        validate_select_options(&payload.options)?;
    } else if payload.options.is_some() {
        return Err(AppError::BadRequest);
    }
    let position = payload
        .position
        .unwrap_or(next_position(db, project_id).await?);
    Ok(project_custom_fields::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id.into()),
        name: Set(payload.name),
        field_type: Set(payload.field_type),
        options: Set(payload.options),
        is_required: Set(payload.is_required),
        position: Set(position),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await?)
}

/// 外す選択肢（`removed`）を生きているタスクが使っていれば 409 にする。使われていなければ、
/// 削除済みのタスクに残る値を消す。定義の行を `FOR UPDATE` で持ったトランザクションで呼ぶ
async fn ensure_removed_options_unused<C: ConnectionTrait>(
    db: &C,
    field_id: Uuid,
    removed: &[(&str, &str)],
) -> Result<(), AppError> {
    let values: Vec<String> = removed.iter().map(|(value, _)| value.to_string()).collect();
    // 選択肢の数に上限が無く、is_in では Postgres の 1 文の束縛値の上限（65535）を越えうる
    let holds_removed = Condition::all()
        .add(task_custom_field_values::Column::FieldId.eq(field_id))
        .add(Expr::cust_with_values("value = ANY($1)", [values]));
    let counts: HashMap<String, i64> = task_custom_field_values::Entity::find()
        .filter(holds_removed.clone())
        .filter(
            task_custom_field_values::Column::TaskId.in_subquery(
                Query::select()
                    .column(tasks::Column::Id)
                    .from(tasks::Entity)
                    .and_where(tasks::Column::DeletedAt.is_null())
                    .to_owned(),
            ),
        )
        .select_only()
        .column(task_custom_field_values::Column::Value)
        .column_as(task_custom_field_values::Column::TaskId.count(), "count")
        .group_by(task_custom_field_values::Column::Value)
        .into_tuple()
        .all(db)
        .await?
        .into_iter()
        .collect();
    if !counts.is_empty() {
        let used: Vec<String> = removed
            .iter()
            .filter_map(|(value, label)| Some(format!("{label}: {} 件", counts.get(*value)?)))
            .collect();
        return Err(AppError::ConflictDetail(format!(
            "{OPTION_IN_USE_MESSAGE}（{}）",
            used.join("、")
        )));
    }
    task_custom_field_values::Entity::delete_many()
        .filter(holds_removed)
        .exec(db)
        .await?;
    Ok(())
}

/// `options` の `(value, label)` を並び順に返す
fn option_pairs(options: Option<&Value>) -> Vec<(&str, &str)> {
    options
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|option| {
            let value = option.get("value")?.as_str()?;
            let label = option.get("label").and_then(Value::as_str);
            Some((value, label.unwrap_or(value)))
        })
        .collect()
}

pub async fn update_custom_field(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: ProjectId,
    field_id: Uuid,
    payload: UpdateCustomFieldRequest,
) -> Result<project_custom_fields::Model, AppError> {
    let txn = db.conn().begin().await?;
    let field = project_custom_fields::Entity::find_by_id(field_id)
        .filter(project_custom_fields::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if let Some(ref options) = payload.options {
        if field.field_type == project_custom_fields::CustomFieldType::Select {
            validate_select_options(&Some(options.clone()))?;
            let kept: HashSet<&str> = option_pairs(Some(options))
                .into_iter()
                .map(|(value, _)| value)
                .collect();
            let mut removed = option_pairs(field.options.as_ref());
            removed.retain(|(value, _)| !kept.contains(value));
            if !removed.is_empty() {
                ensure_removed_options_unused(&txn, field.id, &removed).await?;
            }
        } else {
            return Err(AppError::BadRequest);
        }
    }
    let mut active: project_custom_fields::ActiveModel = field.into();
    if let Some(name) = payload.name {
        active.name = Set(name);
    }
    if let Some(options) = payload.options {
        active.options = Set(Some(options));
    }
    if let Some(is_required) = payload.is_required {
        active.is_required = Set(is_required);
    }
    if let Some(position) = payload.position {
        active.position = Set(position);
    }
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

pub async fn delete_custom_field<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    field_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let result = project_custom_fields::Entity::delete_many()
        .filter(project_custom_fields::Column::Id.eq(field_id))
        .filter(project_custom_fields::Column::ProjectId.eq(project_id))
        .exec(db)
        .await?;
    if result.rows_affected == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}
