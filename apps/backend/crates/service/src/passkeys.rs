//! パスキー DB ↔ webauthn-rs `Passkey` 変換

use crate::db_handle::DbConn;
use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, PaginatorTrait, QueryFilter, QuerySelect, TransactionTrait,
};
use uuid::Uuid;
use webauthn_rs::prelude::{AttestationMetadata, AuthenticationResult, Credential, Passkey};

use crate::auth::AuthError;
use entity::oauth_connections;
use entity::passkeys::{self, Entity as PasskeyEntity};
use entity::users;

pub const MAX_PASSKEYS_PER_USER: u64 = 20;

/// credential ID の長さの上限（WebAuthn Level 3 §7.1 の 25）。
pub const MAX_CREDENTIAL_ID_BYTES: usize = 1023;

/// credential ID の長さが仕様の上限に収まっているか。
pub fn credential_id_len_ok(credential_id: &[u8]) -> bool {
    credential_id.len() <= MAX_CREDENTIAL_ID_BYTES
}

/// `clientDataJSON` が別の origin の frame から来た印（`crossOrigin: true` か `topOrigin`）を
/// 持たず、読めるか。
///
/// webauthn-rs 0.5.5 は `crossOrigin` を登録でしか検めず、認証では見ない（仕様の §7.2 の 13・14 は
/// 認証でも検めるよう求める）。task は自前の frame の中で WebAuthn を呼ばないので、
/// この印が付いた応答はすべて断る。読めない JSON も断る。
pub fn client_data_is_same_origin(client_data_json: &[u8]) -> bool {
    let Ok(serde_json::Value::Object(client_data)) = serde_json::from_slice(client_data_json)
    else {
        return false;
    };
    if client_data.contains_key("topOrigin") {
        return false;
    }
    matches!(
        client_data.get("crossOrigin"),
        None | Some(serde_json::Value::Bool(false))
    )
}

/// `Passkey` の attestation メタデータから AAGUID（16 バイト）を抽出する。
/// 取得不可・ゼロ AAGUID の場合は `None`。
pub fn extract_aaguid(passkey: &Passkey) -> Option<Vec<u8>> {
    let credential: Credential = passkey.clone().into();
    let uuid = match credential.attestation.metadata {
        AttestationMetadata::Packed { aaguid } | AttestationMetadata::Tpm { aaguid, .. } => aaguid,
        AttestationMetadata::None => return None,
        _ => return None,
    };
    if uuid.is_nil() {
        return None;
    }
    Some(uuid.as_bytes().to_vec())
}

/// (credential_id, public_key, aaguid, sign_count)
pub type PasskeyModelFields = (Vec<u8>, Vec<u8>, Option<Vec<u8>>, i64);

pub fn passkey_to_model_fields(passkey: &Passkey) -> Result<PasskeyModelFields, anyhow::Error> {
    let credential_id = passkey.cred_id().to_vec();
    let public_key = serde_json::to_vec(passkey)?;
    let credential: Credential = passkey.clone().into();
    let sign_count = credential.counter as i64;
    let aaguid = extract_aaguid(passkey);
    Ok((credential_id, public_key, aaguid, sign_count))
}

/// 認証結果の sign counter を検証する（リプレイ・クローン検知）。
pub fn verify_sign_counter(
    auth_result: &AuthenticationResult,
    stored_sign_count: i64,
) -> Result<(), AuthError> {
    verify_sign_counter_values(auth_result.counter(), stored_sign_count)
}

/// 認証成功後に DB 上のパスキー行を更新する（通常認証・discoverable 認証共通）。
/// 行を `FOR UPDATE` でロックしてからカウンターを検査・更新し、同時の認証で検査と更新が
/// 分かれないようにする（ロックした最新の行に対して `update_credential` も行う）。
pub async fn update_passkey_after_authentication(
    db: &impl DbConn<Conn = DatabaseConnection>,
    passkey_id: Uuid,
    auth_result: &AuthenticationResult,
) -> Result<(), AuthError> {
    let txn = db.conn().begin().await?;
    let stored = PasskeyEntity::find_by_id(passkey_id)
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    verify_sign_counter(auth_result, stored.sign_count)?;

    let mut passkey = model_to_passkey(&stored).map_err(AuthError::Internal)?;
    let now = Utc::now();

    if let Some(true) = passkey.update_credential(auth_result) {
        let (credential_id, public_key, aaguid, sign_count) =
            passkey_to_model_fields(&passkey).map_err(AuthError::Internal)?;
        let mut active: passkeys::ActiveModel = stored.into();
        active.credential_id = Set(credential_id);
        active.public_key = Set(public_key);
        active.aaguid = Set(aaguid);
        active.sign_count = Set(sign_count);
        active.last_used_at = Set(Some(now.into()));
        active.update(&txn).await?;
    } else {
        let mut active: passkeys::ActiveModel = stored.into();
        active.sign_count = Set(auth_result.counter() as i64);
        active.last_used_at = Set(Some(now.into()));
        active.update(&txn).await?;
    }

    txn.commit().await?;
    Ok(())
}

/// `verify_sign_counter` のコアロジック（テスト可能）。
pub(crate) fn verify_sign_counter_values(
    counter: u32,
    stored_sign_count: i64,
) -> Result<(), AuthError> {
    if counter > 0 {
        if counter <= stored_sign_count as u32 {
            return Err(AuthError::InvalidCredentials);
        }
        return Ok(());
    }
    // counter=0: 同期型パスキー等。以前に非ゼロ counter が記録されていればクローン疑い
    if stored_sign_count > 0 {
        return Err(AuthError::PossibleCredentialClone);
    }
    Ok(())
}

pub fn model_to_passkey(model: &passkeys::Model) -> Result<Passkey, anyhow::Error> {
    serde_json::from_slice(&model.public_key)
        .map_err(|e| anyhow::anyhow!("passkey deserialize: {e}"))
}

pub async fn load_user_passkeys(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user_id: uuid::Uuid,
) -> Result<Vec<Passkey>, anyhow::Error> {
    let db = db.conn();
    let rows = PasskeyEntity::find()
        .filter(passkeys::Column::UserId.eq(user_id))
        .all(db)
        .await?;

    rows.iter().map(model_to_passkey).collect()
}

/// 登録するパスキー。
pub struct NewPasskey {
    pub credential_id: Vec<u8>,
    pub public_key: Vec<u8>,
    pub aaguid: Option<Vec<u8>>,
    pub sign_count: i64,
    pub name: String,
}

/// ユーザ行を `FOR UPDATE` でロックしたうえで件数上限を確認し、パスキーを INSERT する。
/// TTL 切れ直後の並行 finish による上限超過挿入を防ぐ。
pub async fn insert_passkey_under_user_lock(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user_id: Uuid,
    passkey: NewPasskey,
) -> Result<(), AuthError> {
    let db = db.conn();
    use crate::db::is_postgres_unique_violation;
    use entity::users;

    let txn = db.begin().await?;
    let user = users::Entity::find_by_id(user_id)
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    // 認証の後に停止・強制削除された利用者に、認証情報を足さない
    if user.is_suspended {
        return Err(AuthError::Suspended);
    }

    let count = count_user_passkeys(&txn, user_id).await?;
    if count >= MAX_PASSKEYS_PER_USER {
        txn.rollback().await?;
        return Err(AuthError::PasskeyLimitExceeded);
    }

    let model = passkeys::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        credential_id: Set(passkey.credential_id),
        public_key: Set(passkey.public_key),
        aaguid: Set(passkey.aaguid),
        sign_count: Set(passkey.sign_count),
        name: Set(passkey.name),
        last_used_at: Set(None),
        created_at: Set(Utc::now().into()),
    };
    match model.insert(&txn).await {
        Ok(_) => {
            txn.commit().await?;
            Ok(())
        }
        Err(err) if is_postgres_unique_violation(&err) => {
            txn.rollback().await?;
            Err(AuthError::BadRequest)
        }
        Err(err) => {
            txn.rollback().await?;
            Err(err.into())
        }
    }
}

pub async fn count_user_passkeys<C: DbConn>(
    db: &C,
    user_id: uuid::Uuid,
) -> Result<u64, sea_orm::DbErr> {
    let db = db.conn();
    PasskeyEntity::find()
        .filter(passkeys::Column::UserId.eq(user_id))
        .count(db)
        .await
}

pub async fn find_by_credential_id(
    db: &impl DbConn<Conn = DatabaseConnection>,
    credential_id: &[u8],
) -> Result<Option<passkeys::Model>, sea_orm::DbErr> {
    let db = db.conn();
    PasskeyEntity::find()
        .filter(passkeys::Column::CredentialId.eq(credential_id))
        .one(db)
        .await
}

/// 最後の認証手段削除ガード（仕様書 §7）
pub async fn is_last_auth_method<C: ConnectionTrait>(
    db: &C,
    user_id: uuid::Uuid,
    passkey_count: u64,
) -> Result<bool, anyhow::Error> {
    if passkey_count != 1 {
        return Ok(false);
    }

    let user = entity::users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("user not found"))?;

    if user.password_hash.is_some() {
        return Ok(false);
    }

    Ok(oauth_connection_count(db, user_id).await? == 0)
}

async fn oauth_connection_count<C: ConnectionTrait>(
    db: &C,
    user_id: uuid::Uuid,
) -> Result<u64, anyhow::Error> {
    // FOR UPDATE で oauth_connections 行をロックし、このトランザクション中に
    // 別リクエストが同じ行を削除するのを防ぐ。
    // COUNT(*) は FOR UPDATE と組み合わせられないため all() でロック取得後にカウントする。
    //
    // 連携解除の側（handler の `disconnect_connection`）にも最後の認証手段のガードがある。
    // 解除が先にコミットすれば、このロックはその完了を待ち、消えた行を数えないので検出できる。
    //
    // ⚠ TOCTOU 注意: 解除の側は利用者の行をロックするが、パスキー削除の側は取らないので、
    // 2 つの判定は直列にならない。パスキー削除のコミット前に解除の側がパスキーの件数を読むと、
    // 判定を通ったあと、このロックの解放を待って連携を削除し、認証手段がゼロになる余地が残る。
    //
    // 連携専用のプロバイダーはログイン手段に数えない
    let rows = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user_id))
        .filter(oauth_connections::Column::Provider.is_not_in(crate::oauth::LINK_ONLY_PROVIDERS))
        .lock_exclusive()
        .all(db)
        .await?;
    Ok(rows.len() as u64)
}

/// メール指定時: ユーザー不在・未確認・パスキー無しでも同一形状のダミーチャレンジを返す。
pub async fn passkeys_for_email_auth(
    db: &impl DbConn<Conn = DatabaseConnection>,
    email: &str,
) -> Result<Vec<Passkey>, AuthError> {
    let db = db.conn();
    let user = users::Entity::find()
        .filter(users::Column::Email.eq(email))
        .one(db)
        .await?;

    let Some(user) = user.filter(|u| u.email_verified && !u.is_bot()) else {
        return Ok(vec![]);
    };

    let passkeys = load_user_passkeys(db, user.id)
        .await
        .map_err(AuthError::Internal)?;
    Ok(passkeys)
}

/// パスキーでログインする利用者を引く。不在・未確認は `InvalidCredentials`、bot・停止は `Suspended`。
pub async fn load_passkey_login_user<C: DbConn>(
    db: &C,
    user_id: Uuid,
) -> Result<users::Model, AuthError> {
    let db = db.conn();
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    if !user.email_verified {
        return Err(AuthError::InvalidCredentials);
    }

    if user.is_bot() || user.is_suspended {
        return Err(AuthError::Suspended);
    }

    Ok(user)
}

pub async fn list_user_passkeys<C: DbConn>(
    db: &C,
    user_id: Uuid,
) -> Result<Vec<passkeys::Model>, DbErr> {
    let db = db.conn();
    PasskeyEntity::find()
        .filter(passkeys::Column::UserId.eq(user_id))
        .all(db)
        .await
}

pub async fn rename_passkey<C: DbConn>(
    db: &C,
    user_id: Uuid,
    id: Uuid,
    name: String,
) -> Result<(), AuthError> {
    let db = db.conn();
    let row = PasskeyEntity::find_by_id(id)
        .filter(passkeys::Column::UserId.eq(user_id))
        .one(db)
        .await?
        .ok_or(AuthError::PasskeyNotFound)?;

    let mut active: passkeys::ActiveModel = row.into();
    active.name = Set(name);
    active.update(db).await?;

    Ok(())
}

/// パスキーを消す。最後の認証の手段なら `LastAuthMethod`。
pub async fn delete_passkey(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user_id: Uuid,
    id: Uuid,
) -> Result<(), AuthError> {
    let db = db.conn();
    db.transaction::<_, (), AuthError>(|txn| {
        Box::pin(async move {
            let row = PasskeyEntity::find_by_id(id)
                .filter(passkeys::Column::UserId.eq(user_id))
                .one(txn)
                .await?
                .ok_or(AuthError::PasskeyNotFound)?;

            // count と削除を同一トランザクション内に収め、並行削除による
            // 「全パスキー削除」競合を防止する。
            let count = count_user_passkeys(txn, user_id).await?;
            if is_last_auth_method(txn, user_id, count)
                .await
                .map_err(AuthError::Internal)?
            {
                return Err(AuthError::LastAuthMethod);
            }

            PasskeyEntity::delete_by_id(row.id).exec(txn).await?;

            Ok(())
        })
    })
    .await
    .map_err(|e| match e {
        sea_orm::TransactionError::Connection(db_err) => AuthError::from(db_err),
        sea_orm::TransactionError::Transaction(auth_err) => auth_err,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_id_up_to_1023_bytes_is_accepted() {
        assert!(credential_id_len_ok(&[0u8; 16]));
        assert!(credential_id_len_ok(&vec![0u8; MAX_CREDENTIAL_ID_BYTES]));
    }

    #[test]
    fn credential_id_over_1023_bytes_is_rejected() {
        assert!(!credential_id_len_ok(&vec![
            0u8;
            MAX_CREDENTIAL_ID_BYTES + 1
        ]));
    }

    #[test]
    fn client_data_without_cross_origin_marks_is_accepted() {
        let plain =
            br#"{"type":"webauthn.get","challenge":"x","origin":"https://task.example.com"}"#;
        assert!(client_data_is_same_origin(plain));
        let explicit_false = br#"{"type":"webauthn.get","challenge":"x","origin":"https://task.example.com","crossOrigin":false}"#;
        assert!(client_data_is_same_origin(explicit_false));
    }

    #[test]
    fn client_data_with_cross_origin_true_is_rejected() {
        let framed = br#"{"type":"webauthn.get","challenge":"x","origin":"https://task.example.com","crossOrigin":true}"#;
        assert!(!client_data_is_same_origin(framed));
    }

    #[test]
    fn client_data_with_top_origin_is_rejected() {
        let top = br#"{"type":"webauthn.get","challenge":"x","origin":"https://task.example.com","crossOrigin":false,"topOrigin":"https://evil.example"}"#;
        assert!(!client_data_is_same_origin(top));
    }

    #[test]
    fn client_data_that_is_not_json_is_rejected() {
        assert!(!client_data_is_same_origin(b"not json"));
        assert!(!client_data_is_same_origin(b"[]"));
    }

    #[test]
    fn sign_counter_rejects_replay_when_counter_increments_normally() {
        assert!(verify_sign_counter_values(5, 4).is_ok());
    }

    #[test]
    fn sign_counter_rejects_equal_or_lower_counter() {
        assert!(matches!(
            verify_sign_counter_values(4, 4),
            Err(AuthError::InvalidCredentials)
        ));
        assert!(matches!(
            verify_sign_counter_values(3, 4),
            Err(AuthError::InvalidCredentials)
        ));
    }

    #[test]
    fn sign_counter_detects_possible_clone_when_counter_resets_to_zero() {
        assert!(matches!(
            verify_sign_counter_values(0, 10),
            Err(AuthError::PossibleCredentialClone)
        ));
    }

    #[test]
    fn sign_counter_allows_zero_counter_for_new_credentials() {
        assert!(verify_sign_counter_values(0, 0).is_ok());
    }
}
