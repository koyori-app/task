//! ホスト上のログイン名を Task の利用者へ解決する。
//!
//! 由来によって使ってよい範囲が違う:
//! - コミットの作者（`author_handle`）はホストがコミットのメールアドレスから解決した値で、
//!   署名の無いコミットなら偽装できる。**表示にだけ**使い、通知や権限の根拠にしない
//! - PR の作者はホストの API が返す login なので、**通知の宛先**に使ってよい

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, prelude::Uuid};

use entity::oauth_connections;

/// ホスト上のログイン名（小文字）を控えた接続がちょうど 1 件のときだけ、その利用者を返す。
///
/// ログイン名の一意性は保存側の付け替えで保っているので、競合で 2 件あっても決め打ちしない。
pub async fn user_id_for_login<C: ConnectionTrait>(
    db: &C,
    host: &str,
    host_url: &str,
    login: &str,
) -> Result<Option<Uuid>, sea_orm::DbErr> {
    if login.is_empty() {
        return Ok(None);
    }
    // クラウド版の GitHub は instance_url が NULL の接続、セルフホストの Forgejo は
    // 連携先の host_url と同じ instance_url の接続だけを見る（別のインスタンスの同名を拾わない）
    let mut query = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::ProviderLogin.eq(login.to_lowercase()));
    query = match host {
        "github" if host_url == crate::forge::integration::GITHUB_HOST_URL => query
            .filter(oauth_connections::Column::Provider.eq("github"))
            .filter(oauth_connections::Column::InstanceUrl.is_null()),
        "forgejo" if !host_url.is_empty() => query
            .filter(oauth_connections::Column::Provider.eq("forgejo"))
            .filter(oauth_connections::Column::InstanceUrl.eq(host_url)),
        _ => return Ok(None),
    };
    let user_ids: Vec<Uuid> = query
        .select_only()
        .column(oauth_connections::Column::UserId)
        .limit(2)
        .into_tuple()
        .all(db)
        .await?;
    Ok(match user_ids.as_slice() {
        [user_id] => Some(*user_id),
        _ => None,
    })
}
