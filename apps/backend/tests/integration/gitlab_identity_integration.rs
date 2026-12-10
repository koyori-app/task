//! ホストの login から Task の利用者を引く照合の、GitLab の規則（TASK-211）。

use entity::oauth_connections;
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use service::forge::identity::user_id_for_login;
use uuid::Uuid;

use crate::common::TestApp;

/// OAuth のログインの代わりに接続の行を直に入れる。`provider_login` は保存側と同じく小文字。
async fn connect(app: &TestApp, provider: &str, instance_url: Option<&str>, login: &str) -> Uuid {
    let user_id = app.insert_user(false, false).await.id;
    let now = chrono::Utc::now();
    oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        provider: Set(provider.into()),
        provider_user_id: Set(Uuid::new_v4().to_string()),
        provider_email: Set(None),
        instance_url: Set(instance_url.map(str::to_string)),
        access_token_enc: Set(None),
        refresh_token_enc: Set(None),
        token_expires_at: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        provider_login: Set(Some(login.into())),
    }
    .insert(&app.state.db)
    .await
    .expect("insert oauth connection");
    user_id
}

async fn find(app: &TestApp, host: &str, host_url: &str, login: &str) -> Option<Uuid> {
    user_id_for_login(&app.state.db, host, host_url, login)
        .await
        .expect("lookup")
}

/// DB は試験で共有するので、login は試験ごとに変える。
fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4().simple())
}

#[tokio::test]
async fn gitlab_com_matches_only_the_cloud_connection() {
    let app = TestApp::new().await;
    let login = unique("alice");
    connect(
        &app,
        "gitlab_selfhosted",
        Some("https://gitlab.com"),
        &login,
    )
    .await;
    connect(&app, "github", None, &login).await;
    // 保存側は作らない形だが、instance_url を持つ行は gitlab.com の接続として数えない
    connect(&app, "gitlab", Some("https://gitlab.example.org"), &login).await;
    assert_eq!(
        find(&app, "gitlab", "https://gitlab.com", &login).await,
        None
    );

    let cloud = connect(&app, "gitlab", None, &login).await;
    // 配信と API の login は大小が混ざりうる
    assert_eq!(
        find(&app, "gitlab", "https://gitlab.com", &login.to_uppercase()).await,
        Some(cloud)
    );
}

#[tokio::test]
async fn self_hosted_matches_only_the_same_instance() {
    let app = TestApp::new().await;
    let host = format!("{}.example.org", Uuid::new_v4().simple());
    let host_url = format!("https://{host}/gl");
    let login = unique("bob");
    connect(&app, "gitlab", None, &login).await;
    connect(
        &app,
        "gitlab_selfhosted",
        Some(&format!("https://{host}")),
        &login,
    )
    .await;
    connect(
        &app,
        "gitlab_selfhosted",
        Some(&format!("https://{host}/gl2")),
        &login,
    )
    .await;
    connect(
        &app,
        "gitlab_selfhosted",
        Some(&format!("http://{host}/gl")),
        &login,
    )
    .await;
    connect(&app, "forgejo", Some(&host_url), &login).await;
    assert_eq!(find(&app, "gitlab", &host_url, &login).await, None);

    // 接続の URL は host の大小と既定の port が残った形でも、同じインスタンス
    let stored = format!("https://{}:443/gl", host.to_uppercase());
    let user = connect(&app, "gitlab_selfhosted", Some(&stored), &login).await;
    assert_eq!(find(&app, "gitlab", &host_url, &login).await, Some(user));

    // 同じインスタンスに候補が 2 件あれば、決め打ちしない
    connect(&app, "gitlab_selfhosted", Some(&host_url), &login).await;
    assert_eq!(find(&app, "gitlab", &host_url, &login).await, None);
}

#[tokio::test]
async fn github_and_forgejo_lookups_are_unchanged() {
    let app = TestApp::new().await;
    let login = unique("carol");
    let forgejo_url = format!("https://{}.example.org", Uuid::new_v4().simple());
    let github = connect(&app, "github", None, &login).await;
    let forgejo = connect(&app, "forgejo", Some(&forgejo_url), &login).await;
    connect(&app, "gitlab", None, &login).await;
    assert_eq!(
        find(&app, "github", "https://github.com", &login.to_uppercase()).await,
        Some(github)
    );
    assert_eq!(
        find(&app, "forgejo", &forgejo_url, &login).await,
        Some(forgejo)
    );
    assert_eq!(find(&app, "github", &forgejo_url, &login).await, None);
}
