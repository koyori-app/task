//! ホスト上のログイン名を Task の利用者へ解決する。
//!
//! 由来によって使ってよい範囲が違う:
//! - コミットの作者（`author_handle`）はホストがコミットのメールアドレスから解決した値で、
//!   署名の無いコミットなら偽装できる。**表示にだけ**使い、通知や権限の根拠にしない
//! - PR の作者はホストの API が返す login なので、**通知の宛先**に使ってよい
//!
//! GitLab のコミットの作者は git の名前しか無く login ではないので、呼び側は `author_handle` を
//! 空にする。GitLab の MR の作者の login は、API の `author.username` と、配信の `user.username`
//! （`user` が作者本人のときだけ。`user` は event を起こした人）。

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, prelude::Uuid};

use common::settings::canonical_instance_url;
use entity::oauth_connections;

use super::integration::GITLAB_HOST;

const GITLAB_COM_URL: &str = "https://gitlab.com";

/// ホスト上のログイン名（小文字）を控えた接続がちょうど 1 件のときだけ、その利用者を返す。
///
/// 同じ `instance_url` の同じ名前は索引（`idx_oauth_connections_provider_login`）が 1 件に保つ。
/// self-hosted の GitLab は `instance_url` の綴りが違う行が残りうるので、2 件あれば決め打ちしない。
pub async fn user_id_for_login<C: ConnectionTrait>(
    db: &C,
    host: &str,
    host_url: &str,
    login: &str,
) -> Result<Option<Uuid>, sea_orm::DbErr> {
    if login.is_empty() {
        return Ok(None);
    }
    let login = login.to_lowercase();
    if host == GITLAB_HOST {
        return gitlab_user_id(db, host_url, &login).await;
    }
    // クラウド版の GitHub は instance_url が NULL の接続、セルフホストの Forgejo は
    // 連携先の host_url と同じ instance_url の接続だけを見る（別のインスタンスの同名を拾わない）
    let mut query = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::ProviderLogin.eq(login));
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

/// gitlab.com の接続は `gitlab`（instance_url は NULL）、self-hosted は `gitlab_selfhosted`。
///
/// self-hosted の接続の instance_url は、連携の `host_url` と正規化の仕方が違う（host の大小と
/// 既定の port が残りうる）ので、`host_url` と同じ形に揃えてから比べる。
async fn gitlab_user_id<C: ConnectionTrait>(
    db: &C,
    host_url: &str,
    login: &str,
) -> Result<Option<Uuid>, sea_orm::DbErr> {
    let cloud = host_url == GITLAB_COM_URL;
    let provider = if cloud { "gitlab" } else { "gitlab_selfhosted" };
    let connections: Vec<(Uuid, Option<String>)> = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::Provider.eq(provider))
        .filter(oauth_connections::Column::ProviderLogin.eq(login))
        .select_only()
        .column(oauth_connections::Column::UserId)
        .column(oauth_connections::Column::InstanceUrl)
        .into_tuple()
        .all(db)
        .await?;
    let mut matched = connections
        .into_iter()
        .filter(|(_, instance)| match instance {
            None => cloud,
            Some(url) => !cloud && canonical_instance_url(url).is_ok_and(|url| url == host_url),
        });
    Ok(match (matched.next(), matched.next()) {
        (Some((user_id, _)), None) => Some(user_id),
        _ => None,
    })
}
