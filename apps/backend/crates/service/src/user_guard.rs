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
//! ロックは、`users` を書くなら [`lock_user`]、参照する行を足すだけなら外部キーの検査と同じ強さの
//! [`lock_user_ref`]。[`lock_user`] は他の行を持たない先頭で取り、[`lock_user_ref`] は先頭か、
//! 外部キーの検査が同じ行を取る位置で取る。どちらでもない位置に置くと、ロックの循環が増える。

use entity::users;
use sea_orm::prelude::Uuid;
use sea_orm::sea_query::LockType;
use sea_orm::{ConnectionTrait, DatabaseTransaction, DbErr, EntityTrait, QuerySelect};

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
