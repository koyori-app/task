//! テナントへのメール招待（docs/dev/design/tenant-project-authz.md の「招待」）。
//!
//! トークンは保存しない。招待 id と世代（`generation`）からサーバーの鍵で導く
//! （`{招待 id}.{HMAC}`）。同じ世代なら何度作っても同じ値なので、送信ジョブの再試行が
//! 配信済みのリンクを壊さない。再送・再招待で世代を上げたときだけ前のリンクが通らなくなる。
//! 平文のトークンは DB にも apalis.jobs にも残らない。

use crate::db_handle::DbConn;
use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration, Utc};
use hmac::{Hmac, KeyInit, Mac};
use sea_orm::prelude::{DateTimeUtc, DateTimeWithTimeZone, Uuid};
use sea_orm::{
    ActiveEnum, ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, ConnectionTrait,
    DatabaseConnection, DbBackend, EntityTrait, FromQueryResult, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::audit::{self, AuditOrigin};
use crate::notification_email::escape;
use crate::settings::Settings;
use crate::smtp::SmtpClient;
use common::cache::redis::RedisConnection;
use common::cursor::{decode_cursor, encode_cursor};
use common::db::is_postgres_unique_violation;
use common::error::AppError;
use entity::tenant_members::TenantRole;
use entity::{tenant_invitations, tenant_members, tenants, users};
use payload::tenant_invitations::{
    DEFAULT_RECEIVED_INVITATIONS_LIMIT, InvitationPreviewResponse, ListReceivedInvitationsQuery,
    MAX_RECEIVED_INVITATIONS_LIMIT, ReceivedTenantInvitationListResponse,
    ReceivedTenantInvitationResponse, TenantInvitationListResponse,
};

/// 招待の有効期限（日）。再送で発行し直すと、そこからまた数える。
pub const TTL_DAYS: i64 = 7;
/// 同じ宛先への送信の間隔（秒）。再送ボタンの連打で受け手にメールが積もらないようにする。
pub const SEND_COOLDOWN_SECS: u64 = 60;
/// テナントごと・招待者ごとの送信の上限（1 時間 / 1 日）。テナントは誰でも作れるので、
/// 宛先を変えながら送り続けてサービスの送信ドメインの評判を落とせないようにする。
pub const HOURLY_SEND_LIMIT: u32 = 50;
pub const DAILY_SEND_LIMIT: u32 = 200;

const KEY_COOLDOWN: &str = "tenant_invite:rl:";
const KEY_QUOTA: &str = "tenant_invite:quota:";

/// 窓ごとの数を 4 つ（テナント / 招待者 × 時 / 日）まとめて見て、どれも上限に届いていなければ
/// すべて 1 つ進める。1 つでも届いていれば何も進めずに 0 を返す。
/// KEYS: テナント時・テナント日・招待者時・招待者日。ARGV: 時の上限・日の上限・時の TTL・日の TTL
static CONSUME_QUOTA_SCRIPT: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r#"
        local limits = { tonumber(ARGV[1]), tonumber(ARGV[2]), tonumber(ARGV[1]), tonumber(ARGV[2]) }
        local ttls = { ARGV[3], ARGV[4], ARGV[3], ARGV[4] }
        for i = 1, 4 do
            if tonumber(redis.call('GET', KEYS[i]) or '0') >= limits[i] then
                return 0
            end
        end
        for i = 1, 4 do
            if redis.call('INCR', KEYS[i]) == 1 then
                redis.call('EXPIRE', KEYS[i], ttls[i])
            end
        end
        return 1
        "#,
    )
});

/// 値が自分の取った枠のときだけ消す。枠が期限切れになった後に別のリクエストが取り直した枠を、
/// 遅れて失敗した前のリクエストが消さないようにする。
static RELEASE_SLOT_SCRIPT: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r#"
        if redis.call('GET', KEYS[1]) == ARGV[1] then
            return redis.call('DEL', KEYS[1])
        end
        return 0
        "#,
    )
});

pub fn expires_at_from_now() -> DateTimeWithTimeZone {
    (Utc::now() + Duration::days(TTL_DAYS)).into()
}

pub fn is_expired(invitation: &tenant_invitations::Model) -> bool {
    invitation.expires_at <= Utc::now()
}

#[derive(FromQueryResult)]
struct ReceivedInvitationRow {
    id: Uuid,
    tenant_id: Uuid,
    tenant_name: String,
    tenant_display_id: String,
    tenant_icon_emoji: Option<String>,
    role: TenantRole,
    invited_by: String,
    expires_at: DateTimeUtc,
    created_at: DateTimeUtc,
}

#[derive(Serialize, Deserialize)]
struct ReceivedInvitationCursor {
    created_at: DateTimeUtc,
    id: Uuid,
}

#[derive(FromQueryResult)]
struct CountRow {
    total: i64,
}

pub async fn list_received_invitations<C: DbConn>(
    db: &C,
    user_id: Uuid,
    email: &str,
    query: &ListReceivedInvitationsQuery,
) -> Result<ReceivedTenantInvitationListResponse, AppError> {
    let db = db.conn();
    let limit = query
        .limit
        .unwrap_or(DEFAULT_RECEIVED_INVITATIONS_LIMIT)
        .clamp(1, MAX_RECEIVED_INVITATIONS_LIMIT);
    let cursor = query
        .cursor
        .as_deref()
        .map(decode_cursor::<ReceivedInvitationCursor>)
        .transpose()?;
    // 招待者の条件は `TenantRole::can_manage_role` と同じ規則（`$4` は `Admin`）
    let filters = r#"
        FROM tenant_invitations i
        JOIN tenants t ON t.id = i.tenant_id
        JOIN users u ON u.id = i.invited_by
        WHERE i.email = $1 AND i.expires_at > $2
          AND NOT EXISTS (
              SELECT 1 FROM tenant_members m
              WHERE m.tenant_id = i.tenant_id AND m.user_id = $3
          )
          AND EXISTS (
              SELECT 1 FROM tenant_members m
              WHERE m.tenant_id = i.tenant_id AND m.user_id = i.invited_by
                AND (m.role = 'Owner' OR (m.role = $4 AND i.role <> $4))
          )
        "#;
    let filter_values = [
        crate::email::normalize_email(email).into(),
        Utc::now().into(),
        user_id.into(),
        TenantRole::Admin.to_value().into(),
    ];
    let mut page_values = filter_values.to_vec();
    page_values.push(((limit + 1) as i64).into());
    let boundary = if let Some(cursor) = &cursor {
        page_values.extend([cursor.created_at.into(), cursor.id.into()]);
        "AND (i.created_at, i.id) < ($6, $7)"
    } else {
        ""
    };
    let mut rows = ReceivedInvitationRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "SELECT i.id, i.tenant_id, t.name AS tenant_name, t.display_id AS tenant_display_id,
                    t.icon_emoji AS tenant_icon_emoji, i.role, u.username AS invited_by,
                    i.expires_at, i.created_at
             {filters}
             {boundary}
             ORDER BY i.created_at DESC, i.id DESC LIMIT $5"
        ),
        page_values,
    ))
    .all(db)
    .await?;

    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = rows.last().filter(|_| has_more).map(|row| {
        encode_cursor(&ReceivedInvitationCursor {
            created_at: row.created_at,
            id: row.id,
        })
    });
    let total = if cursor.is_none() && !has_more {
        rows.len() as u64
    } else {
        let count = CountRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("SELECT COUNT(*) AS total {filters}"),
            filter_values,
        ))
        .one(db)
        .await?
        .ok_or(sea_orm::DbErr::RecordNotFound("invitation count".into()))?;
        count.total.max(0) as u64
    };

    let invitations = rows
        .into_iter()
        .map(|row| ReceivedTenantInvitationResponse {
            id: row.id,
            tenant_id: row.tenant_id,
            tenant_name: row.tenant_name,
            tenant_display_id: row.tenant_display_id,
            tenant_icon_emoji: row.tenant_icon_emoji,
            role: row.role,
            invited_by: row.invited_by,
            expires_at: row.expires_at,
            created_at: row.created_at,
        })
        .collect();
    Ok(ReceivedTenantInvitationListResponse {
        invitations,
        total,
        next_cursor,
    })
}

fn token_mac(id: Uuid, generation: i32, secret: &str) -> Result<Hmac<Sha256>, anyhow::Error> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|e| anyhow::anyhow!("invitation hmac init: {e}"))?;
    // 他の用途の HMAC（PAT のハッシュなど）と同じ鍵を使うので、用途の前置きで分ける
    mac.update(format!("tenant-invitation:{id}:{generation}").as_bytes());
    Ok(mac)
}

/// 招待リンクのトークン（`{招待 id}.{HMAC}`）。
pub fn invitation_token(id: Uuid, generation: i32, secret: &str) -> Result<String, anyhow::Error> {
    let tag = token_mac(id, generation, secret)?.finalize().into_bytes();
    Ok(format!("{id}.{}", URL_SAFE_NO_PAD.encode(tag)))
}

/// トークンがこの招待の今の世代のものか（定数時間で比べる）。形が崩れていれば false。
pub fn token_matches(
    invitation: &tenant_invitations::Model,
    token: &str,
    secret: &str,
) -> Result<bool, anyhow::Error> {
    let Some((id, tag)) = token.split_once('.') else {
        return Ok(false);
    };
    if id != invitation.id.to_string() {
        return Ok(false);
    }
    let Ok(tag) = URL_SAFE_NO_PAD.decode(tag) else {
        return Ok(false);
    };
    Ok(token_mac(invitation.id, invitation.generation, secret)?
        .verify_slice(&tag)
        .is_ok())
}

/// このアドレスの利用者が既にテナントに居るか（オーナーを含む）。テナントが無ければ `false`。
/// 発行・再送・承諾のほか、送信ジョブも送る前に確かめる（投入の後にメンバー追加 API で
/// 入った人へ、承諾が already-member になるリンクを送らない）。
pub async fn is_member_email<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    email: &str,
) -> Result<bool, sea_orm::DbErr> {
    let db = db.conn();
    let Some(user) = users::Entity::find()
        .filter(users::Column::Email.eq(email))
        .one(db)
        .await?
    else {
        return Ok(false);
    };
    Ok(tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.eq(user.id))
        .one(db)
        .await?
        .is_some())
}

/// 招待者が今もこの招待のロールを付けられるか（`Admin` の招待はオーナーだけ、ほかは `Admin` も）。
///
/// 発行時は `require_invitation_admin` と `require_can_manage_role` で確かめるが、降格・除名は保留中の招待に手を付けない。
/// 承諾・プレビュー・送信の側で確かめないと、外される前に（自分の別アドレスへ）出しておいた招待で、
/// 外された後に戻れてしまう。テナントが無ければ `false`。
pub async fn inviter_still_admin<C: ConnectionTrait>(
    db: &C,
    invitation: &tenant_invitations::Model,
) -> Result<bool, sea_orm::DbErr> {
    check_inviter(db, invitation, false).await
}

/// [`inviter_still_admin`] を、テナント行と招待者のメンバー行を `FOR SHARE` で押さえてから行う。
/// 承諾のトランザクション内で使う。確かめた直後の降格・除名は、承諾が
/// 確定するまで待たされるので、外された直後の招待者の招待で入ることはない。
pub async fn lock_and_check_inviter<C: ConnectionTrait>(
    txn: &C,
    invitation: &tenant_invitations::Model,
) -> Result<bool, sea_orm::DbErr> {
    check_inviter(txn, invitation, true).await
}

async fn check_inviter<C: ConnectionTrait>(
    db: &C,
    invitation: &tenant_invitations::Model,
    lock: bool,
) -> Result<bool, sea_orm::DbErr> {
    let mut tenant = tenants::Entity::find_by_id(invitation.tenant_id);
    if lock {
        tenant = tenant.lock_shared();
    }
    if tenant.one(db).await?.is_none() {
        return Ok(false);
    }
    // ロールで絞らずに行を引く。Admin の行だけを押さえると、Member の行は押さえず、
    // 判定と並んだ昇格・降格の扱いが食い違うため
    let mut member = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(invitation.tenant_id))
        .filter(tenant_members::Column::UserId.eq(invitation.invited_by));
    if lock {
        member = member.lock_shared();
    }
    Ok(member
        .one(db)
        .await?
        .is_some_and(|member| member.role.can_manage_role(&invitation.role)))
}

/// トークンに対応する招待。期限切れも返す（呼び出し側で 410 と 404 を分けるため）。
/// 世代が古い（再送・再招待の前のリンク）・取り消し・承諾済みなら `None`。
pub async fn find_by_token<C: ConnectionTrait>(
    db: &C,
    token: &str,
    secret: &str,
) -> Result<Option<tenant_invitations::Model>, anyhow::Error> {
    let Some(id) = token
        .split_once('.')
        .and_then(|(id, _)| Uuid::parse_str(id).ok())
    else {
        return Ok(None);
    };
    let Some(invitation) = tenant_invitations::Entity::find_by_id(id).one(db).await? else {
        return Ok(None);
    };
    Ok(token_matches(&invitation, token, secret)?.then_some(invitation))
}

/// テナントの保留中の招待。期限切れも返す。作成日時と ID の降順。
pub async fn list_pending<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    query: &ListReceivedInvitationsQuery,
) -> Result<TenantInvitationListResponse, AppError> {
    use tenant_invitations::Column;

    let db = db.conn();
    let limit = query
        .limit
        .unwrap_or(DEFAULT_RECEIVED_INVITATIONS_LIMIT)
        .clamp(1, MAX_RECEIVED_INVITATIONS_LIMIT);
    let cursor = query
        .cursor
        .as_deref()
        .map(decode_cursor::<ReceivedInvitationCursor>)
        .transpose()?;
    let in_tenant = tenant_invitations::Entity::find().filter(Column::TenantId.eq(tenant_id));
    let mut page = in_tenant.clone();
    if let Some(cursor) = &cursor {
        page = page.filter(
            Condition::any()
                .add(Column::CreatedAt.lt(cursor.created_at))
                .add(
                    Condition::all()
                        .add(Column::CreatedAt.eq(cursor.created_at))
                        .add(Column::Id.lt(cursor.id)),
                ),
        );
    }
    let mut rows = page
        .order_by_desc(Column::CreatedAt)
        .order_by_desc(Column::Id)
        .limit(limit + 1)
        .all(db)
        .await?;

    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = rows.last().filter(|_| has_more).map(|row| {
        encode_cursor(&ReceivedInvitationCursor {
            created_at: row.created_at.into(),
            id: row.id,
        })
    });
    let total = if cursor.is_none() && !has_more {
        rows.len() as u64
    } else {
        in_tenant.count(db).await?
    };
    Ok(TenantInvitationListResponse {
        invitations: rows.into_iter().map(Into::into).collect(),
        total,
        next_cursor,
    })
}

pub async fn load<C: DbConn>(
    db: &C,
    invitation_id: Uuid,
) -> Result<tenant_invitations::Model, AppError> {
    let db = db.conn();
    // 書き込みを確定した直後に読むので、無ければ（間で取り消された）404
    tenant_invitations::Entity::find_by_id(invitation_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

pub async fn find_in_tenant<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    invitation_id: Uuid,
) -> Result<tenant_invitations::Model, AppError> {
    let db = db.conn();
    tenant_invitations::Entity::find_by_id(invitation_id)
        .filter(tenant_invitations::Column::TenantId.eq(tenant_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// 招待を取り消す。無ければ 404。
pub async fn revoke(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    invitation_id: Uuid,
    actor_id: Uuid,
    origin: AuditOrigin,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // 監査ログの外部キーがテナント行を取る。招待の行より先に取らないと、テナントの削除と逆順になる
    crate::project_members::lock_membership_changes(&txn, tenant_id).await?;
    let invitation = find_in_tenant(&txn, tenant_id, invitation_id).await?;
    let deleted = tenant_invitations::Entity::delete_by_id(invitation.id)
        .exec(&txn)
        .await?;
    // 辞退はテナント行を取らないので、読んだ後に消えうる
    if deleted.rows_affected == 0 {
        return Err(AppError::NotFound);
    }
    audit::record(
        &txn,
        actor_id,
        "tenant.invitation.revoke",
        "tenant_invitation",
        &invitation.id.to_string(),
        Some(tenant_id),
        Some(serde_json::json!({
            "tenant_id": tenant_id,
            "email": invitation.email,
            "role": invitation.role,
        })),
        origin,
    )
    .await?;
    txn.commit().await?;
    Ok(())
}

pub async fn ensure_pending<C: ConnectionTrait>(
    db: &C,
    invitation: &tenant_invitations::Model,
) -> Result<(), AppError> {
    if is_expired(invitation) {
        return Err(AppError::Gone);
    }
    if !inviter_still_admin(db, invitation).await? {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// トークンから保留中の招待を引く。無ければ 404（取り消し・承諾済み・発行し直し・招待者が
/// そのロールを付けられなくなったものを含む）、期限切れなら 410。
pub async fn pending_by_token<C: DbConn>(
    db: &C,
    token: &str,
    secret: &str,
) -> Result<tenant_invitations::Model, AppError> {
    let db = db.conn();
    let invitation = find_by_token(db, token, secret)
        .await?
        .ok_or(AppError::NotFound)?;
    ensure_pending(db, &invitation).await?;
    Ok(invitation)
}

/// 承諾画面に出す招待の中身。
pub async fn preview<C: DbConn>(
    db: &C,
    token: &str,
    secret: &str,
) -> Result<InvitationPreviewResponse, AppError> {
    let db = db.conn();
    let invitation = pending_by_token(db, token, secret).await?;
    let tenant = tenants::Entity::find_by_id(invitation.tenant_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("invitation {} has no tenant row", invitation.id))?;
    let inviter = users::Entity::find_by_id(invitation.invited_by)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("invitation {} has no inviter row", invitation.id))?;
    Ok(InvitationPreviewResponse {
        tenant_id: tenant.id,
        tenant_name: tenant.name,
        tenant_display_id: tenant.display_id,
        email: invitation.email,
        role: invitation.role,
        invited_by: inviter.username,
        expires_at: invitation.expires_at.into(),
    })
}

/// 宛先のアドレスで引いた保留中の招待。宛先が違えば 404。
pub async fn pending_received<C: DbConn>(
    db: &C,
    invitation_id: Uuid,
    email: &str,
) -> Result<tenant_invitations::Model, AppError> {
    let db = db.conn();
    let invitation = tenant_invitations::Entity::find_by_id(invitation_id)
        .filter(tenant_invitations::Column::Email.eq(email))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    ensure_pending(db, &invitation).await?;
    Ok(invitation)
}

/// 自分宛ての招待を辞退する。無ければ 404。
pub async fn decline<C: DbConn>(db: &C, invitation_id: Uuid, email: &str) -> Result<(), AppError> {
    let db = db.conn();
    let deleted = tenant_invitations::Entity::delete_many()
        .filter(tenant_invitations::Column::Id.eq(invitation_id))
        .filter(tenant_invitations::Column::Email.eq(email))
        .exec(db)
        .await?;
    if deleted.rows_affected == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// 招待を消して、利用者をテナントのメンバーに入れる。
pub async fn accept(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user: &users::Model,
    invitation: tenant_invitations::Model,
    origin: AuditOrigin,
) -> Result<tenant_members::Model, AppError> {
    let db = db.conn();
    if is_member_email(db, invitation.tenant_id, &invitation.email).await? {
        return Err(AppError::ConflictDetail("already-member".into()));
    }

    let txn = db.begin().await?;
    // 認証の後に停止・強制削除された利用者を、メンバーに入れない
    let current = crate::user_guard::lock_user_ref(&txn, user.id)
        .await?
        .ok_or(AppError::Forbidden)?;
    if current.is_suspended {
        return Err(AppError::Forbidden);
    }
    // 確かめた後に招待者が外されていないか、書き込みと同じトランザクションで見直す。
    // 権限の行を FOR SHARE で押さえるので、ここから確定までの降格・除名は承諾を待つ
    if !lock_and_check_inviter(&txn, &invitation).await? {
        return Err(AppError::NotFound);
    }
    // 承諾が並んだとき、確認した世代を消せた 1 つだけを通す。
    // 間に辞退・取り消し・発行し直しが入った場合も消せないので 404 になる
    let consumed = tenant_invitations::Entity::delete_many()
        .filter(tenant_invitations::Column::Id.eq(invitation.id))
        .filter(tenant_invitations::Column::Generation.eq(invitation.generation))
        .exec(&txn)
        .await?;
    if consumed.rows_affected == 0 {
        return Err(AppError::NotFound);
    }
    let member = match (tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(invitation.tenant_id),
        user_id: Set(user.id),
        role: Set(invitation.role),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    })
    .insert(&txn)
    .await
    {
        Ok(member) => member,
        // 確認の後に別経路（メンバー追加 API）で入っていた。招待は残す（ロールバック）
        Err(e) if is_postgres_unique_violation(&e) => {
            return Err(AppError::ConflictDetail("already-member".into()));
        }
        Err(e) => return Err(e.into()),
    };
    audit::record(
        &txn,
        user.id,
        "tenant.member.add",
        "user",
        &user.id.to_string(),
        Some(member.tenant_id),
        Some(serde_json::json!({
            "tenant_id": member.tenant_id,
            "username": user.username,
            "before": null,
            "after": member.role,
            "invitation_id": invitation.id,
            "invited_by": invitation.invited_by,
        })),
        origin,
    )
    .await?;
    txn.commit().await?;

    Ok(member)
}

pub fn send_slot_key(tenant_id: Uuid, email: &str) -> String {
    format!("{KEY_COOLDOWN}{tenant_id}:{email}")
}

/// 宛先ごとの送信の枠を取り、返すときに使う持ち主の印を返す。
/// 取れなければ `None`（間隔を空けずに送ろうとした）。
pub async fn try_acquire_send_slot(
    redis: &RedisConnection,
    tenant_id: Uuid,
    email: &str,
) -> Result<Option<String>, anyhow::Error> {
    let owner = Uuid::new_v4().to_string();
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire failed: {e}"))?;
    let set_ok: Option<String> = redis::cmd("SET")
        .arg(send_slot_key(tenant_id, email))
        .arg(&owner)
        .arg("NX")
        .arg("EX")
        .arg(SEND_COOLDOWN_SECS)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis SET NX invitation cooldown: {e}"))?;
    Ok(set_ok.map(|_| owner))
}

/// 取った送信の枠を返す。招待の更新やジョブの投入に失敗して、メールを送らずに終わったときに使う
/// （返さないと、直後のやり直しが 429 になる）。`owner` は [`try_acquire_send_slot`] が返した印で、
/// 枠がもう別のリクエストのものになっていれば何もしない。
pub async fn release_send_slot(
    redis: &RedisConnection,
    tenant_id: Uuid,
    email: &str,
    owner: &str,
) -> Result<(), anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire failed: {e}"))?;
    RELEASE_SLOT_SCRIPT
        .key(send_slot_key(tenant_id, email))
        .arg(owner)
        .invoke_async::<i64>(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis release invitation cooldown: {e}"))?;
    Ok(())
}

/// テナントごと・招待者ごとの送信の上限を 1 通ぶん使う。上限に届いていれば `false`。
/// 窓は時刻で区切る固定窓（毎時・毎日 UTC で切り替わる）。
pub async fn try_consume_send_quota(
    redis: &RedisConnection,
    tenant_id: Uuid,
    inviter_id: Uuid,
) -> Result<bool, anyhow::Error> {
    const HOUR: i64 = 60 * 60;
    const DAY: i64 = 24 * HOUR;
    let now = Utc::now().timestamp();
    let (hour, day) = (now / HOUR, now / DAY);
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire failed: {e}"))?;
    let consumed: i64 = CONSUME_QUOTA_SCRIPT
        .key(format!("{KEY_QUOTA}t:{tenant_id}:h:{hour}"))
        .key(format!("{KEY_QUOTA}t:{tenant_id}:d:{day}"))
        .key(format!("{KEY_QUOTA}u:{inviter_id}:h:{hour}"))
        .key(format!("{KEY_QUOTA}u:{inviter_id}:d:{day}"))
        .arg(HOURLY_SEND_LIMIT)
        .arg(DAILY_SEND_LIMIT)
        .arg(HOUR)
        .arg(DAY)
        .invoke_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis consume invitation quota: {e}"))?;
    Ok(consumed == 1)
}

pub fn build_accept_url(settings: &Settings, token: &str) -> String {
    format!(
        "{}/invitations/accept?token={}",
        settings.email_verification_app_url.trim_end_matches('/'),
        urlencoding::encode(token)
    )
}

pub struct InvitationMail<'a> {
    pub to: &'a str,
    pub tenant_name: &'a str,
    pub inviter: &'a str,
    pub role: &'a TenantRole,
    pub token: &'a str,
}

pub async fn send_invitation_email(
    smtp: &SmtpClient,
    settings: &Settings,
    mail: InvitationMail<'_>,
) -> Result<(), anyhow::Error> {
    let url = build_accept_url(settings, mail.token);
    let role = format!("{:?}", mail.role);
    // 件名は固定にする。テナント名は誰でも好きに付けられるので、件名に出すと
    // 偽の請求などの文面をサービスの送信元から送れてしまう（本文ではエスケープして出す）
    let subject = "テナントへの招待が届きました";
    let text = format!(
        "{inviter} さんがあなたを {tenant} に {role} として招待しました。\n\
         以下のリンクから参加してください（有効期限は {TTL_DAYS} 日です）。\n\n{url}\n\n\
         アカウントをお持ちでない場合は、このメールアドレス（{to}）で登録してから同じリンクを開いてください。\n\
         心当たりのない場合は、このメールを無視してください。",
        inviter = mail.inviter,
        tenant = mail.tenant_name,
        to = mail.to,
    );
    let html = format!(
        "<p>{inviter} さんがあなたを <strong>{tenant}</strong> に {role} として招待しました。</p>\
         <p>以下のリンクから参加してください（有効期限は {TTL_DAYS} 日です）。</p>\
         <p><a href=\"{url}\">{url}</a></p>\
         <p>アカウントをお持ちでない場合は、このメールアドレス（{to}）で登録してから同じリンクを開いてください。</p>",
        inviter = escape(mail.inviter),
        tenant = escape(mail.tenant_name),
        url = escape(&url),
        to = escape(mail.to),
    );
    smtp.send_email(mail.to, subject, &text, Some(&html))
        .await
        .map_err(|e| anyhow::anyhow!("send tenant invitation email: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invitation(generation: i32) -> tenant_invitations::Model {
        tenant_invitations::Model {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            email: "a@example.com".into(),
            role: TenantRole::Member,
            generation,
            invited_by: Uuid::new_v4(),
            expires_at: expires_at_from_now(),
            created_at: Utc::now().into(),
        }
    }

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn same_generation_yields_the_same_token() {
        let inv = invitation(3);
        let a = invitation_token(inv.id, inv.generation, SECRET).unwrap();
        let b = invitation_token(inv.id, inv.generation, SECRET).unwrap();
        assert_eq!(a, b, "再試行で同じリンクを送る");
        assert!(token_matches(&inv, &a, SECRET).unwrap());
    }

    #[test]
    fn other_generation_id_or_secret_does_not_match() {
        let inv = invitation(3);
        let old = invitation_token(inv.id, 2, SECRET).unwrap();
        assert!(
            !token_matches(&inv, &old, SECRET).unwrap(),
            "前の世代のリンクは通らない"
        );
        let other = invitation_token(Uuid::new_v4(), 3, SECRET).unwrap();
        assert!(!token_matches(&inv, &other, SECRET).unwrap());
        let forged = invitation_token(inv.id, 3, "another-secret-another-secret-xx").unwrap();
        assert!(!token_matches(&inv, &forged, SECRET).unwrap());
        for broken in [
            "",
            "no-dot",
            &format!("{}.", inv.id),
            &format!("{}.!!!", inv.id),
        ] {
            assert!(!token_matches(&inv, broken, SECRET).unwrap(), "{broken}");
        }
    }
}
