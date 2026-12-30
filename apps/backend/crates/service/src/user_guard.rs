//! 停止・強制削除（[`crate::admin_users`]）と重なった書き込みを直列にする、利用者の行のロック。
//!
//! 停止と強制削除は、対象の `users` の行を `FOR UPDATE` で持ったまま、PAT・2FA・パスキー・OAuth 連携・
//! 所属・担当・作成したタスク・`users` の認証とプロフィールの列を掃除する。認証はその前に通っているので、
//! 掃除する集合へ行を足す・値を書く経路は、書くのと同じトランザクションで `users` の行をロックし、
//! **ロックを取った文が返した行**で判定する。ロックなしで読んだ行や、引数で渡された行では判定しない。
//! 対象は、書き込みが掃除より先に確定していれば掃除が消した（戻した）はずのもの。オーナーの所属・
//! `project_members`・コメントのように掃除が残すものは対象にしない。
//!
//! 判定は 2 つだけ。
//! - 本人として認証した要求は、停止中（`is_suspended`。強制削除した行も停止中）なら拒否する
//! - 他人による名指しとメールのトークンは、強制削除した行（`is_tombstone()`）だけ拒否する。
//!   通常の停止中の利用者は、メンバーや担当にでき、パスワードの再設定もできる
//!
//! ロックは、`users` を書くなら [`lock_user`]（2FA の状態を書く経路は [`lock_user_2fa`]）、参照する行を足すだけなら外部キーの検査と同じ強さの
//! [`lock_user_ref`]・[`lock_user_refs`]。どれも、掃除する集合の表（`tasks`・`task_assignees` など）の
//! 既存の行を取る前に呼ぶ。強制削除は利用者の行 → それらの行の順に取るので、外部キーの検査と同じ位置
//! （タスクの行の後）で取ると互いを待つ。
//!
//! 活動の記録が参照する操作者の行も、外部キーの検査が `KEY SHARE` で取る。対象の利用者が自分の作った
//! タスクを更新すると、その検査はタスクの行の後に来て、強制削除と互いを待つ。そこで、タスクの行を取って
//! 操作者を記録する経路は、最初に [`ensure_active_actor`]（または操作者を混ぜた [`lock_user_refs`]）で
//! 操作者の行を取る。通知の宛先の行は、まだこの決まりの対象ではない。

use std::collections::HashMap;

use common::error::AppError;
use entity::users;
use sea_orm::prelude::Uuid;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseTransaction, DbErr, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect,
};

/// 利用者の行を `FOR UPDATE` で読む。`users` を書く経路が、トランザクションの最初に呼ぶ。
pub(crate) async fn lock_user(
    txn: &DatabaseTransaction,
    id: Uuid,
) -> Result<Option<users::Model>, DbErr> {
    users::Entity::find_by_id(id)
        .lock_exclusive()
        .one(txn)
        .await
}

/// 利用者の行を `FOR NO KEY UPDATE` で読む。2FA の状態を書く経路（2FA の有効化・無効化・リカバリーコードの
/// 作り直し・管理者の強制リセット）が、トランザクションの最初に呼び、互いをこの行で直列にする。
///
/// [`lock_user`] にしないのは、`recovery_codes` の INSERT の外部キーの検査（`FOR KEY SHARE`）を待たせないため
/// （`FOR NO KEY UPDATE` は `FOR KEY SHARE` とぶつからない）。停止と強制削除の `FOR UPDATE` とはぶつかるので、
/// それらとも直列になる。一方、[`lock_user_ref`] の `FOR KEY SHARE` はこれを待たないので、2FA の状態を書く経路は
/// [`lock_user_ref`] で取らない。
pub(crate) async fn lock_user_2fa(
    txn: &DatabaseTransaction,
    id: Uuid,
) -> Result<Option<users::Model>, DbErr> {
    users::Entity::find_by_id(id)
        .lock(LockType::NoKeyUpdate)
        .one(txn)
        .await
}

/// 利用者の行を `FOR KEY SHARE` で読む。利用者を参照する行を足す経路が、足す前に呼ぶ。
pub(crate) async fn lock_user_ref<C: ConnectionTrait>(
    txn: &C,
    id: Uuid,
) -> Result<Option<users::Model>, DbErr> {
    users::Entity::find_by_id(id)
        .lock(LockType::KeyShare)
        .one(txn)
        .await
}

/// [`lock_user_ref`] の複数版。id の昇順に取り、居た利用者の行を id で引けるようにして返す。
pub(crate) async fn lock_user_refs<C: ConnectionTrait>(
    txn: &C,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, users::Model>, DbErr> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = users::Entity::find()
        .filter(users::Column::Id.is_in(ids.iter().copied()))
        .order_by_asc(users::Column::Id)
        .lock(LockType::KeyShare)
        .all(txn)
        .await?;
    Ok(rows.into_iter().map(|user| (user.id, user)).collect())
}

/// 本人として認証した操作者の行を [`lock_user_ref`] で取り、停止中（強制削除した行も停止中）なら拒否する。
pub(crate) async fn ensure_active_actor<C: ConnectionTrait>(
    txn: &C,
    actor_id: Uuid,
) -> Result<(), AppError> {
    let actor = lock_user_ref(txn, actor_id)
        .await?
        .ok_or(AppError::Forbidden)?;
    if actor.is_suspended {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
