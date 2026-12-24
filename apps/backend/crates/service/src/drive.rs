//! Drive クォータ・設定ヘルパー。

use crate::db_handle::DbConn;
use std::env;
use std::path::Path;
use std::time::Duration;

use common::cache::redis::RedisConnection;
use sea_orm::prelude::Uuid;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, ExprTrait, QueryFilter, QuerySelect};
use sha2::{Digest, Sha256};

use crate::error::AppError;
use entity::{drive_files, tenants};

/// Drive 関連の環境変数設定。
#[derive(Clone, Debug)]
pub struct DriveConfig {
    pub upload_max_bytes: u64,
    /// `0` = 無制限（デフォルトクォータ未設定時）
    pub default_quota_bytes: i64,
    /// `0` = 天井なし
    pub system_max_quota_bytes: i64,
    /// 共同編集の SSE が認可をやり直す間隔（`DRIVE_COLLAB_REAUTH_SECS`、既定 30 秒）
    pub collab_reauth_interval: Duration,
    /// 共同編集の flush が同じ版を上書きする窓（`DRIVE_REVISION_ROLL_SECS`、既定 10 分）
    pub revision_roll_window: Duration,
}

impl DriveConfig {
    pub fn from_env() -> Self {
        let upload_max_mb = env_u64("UPLOAD_MAX_SIZE_MB", 100);
        Self {
            upload_max_bytes: upload_max_mb.saturating_mul(1024 * 1024),
            default_quota_bytes: env_i64(LEGACY_QUOTA_ENV[0].1, 10 * 1024 * 1024 * 1024),
            system_max_quota_bytes: env_i64(LEGACY_QUOTA_ENV[1].1, 50 * 1024 * 1024 * 1024),
            collab_reauth_interval: Duration::from_secs(env_u64("DRIVE_COLLAB_REAUTH_SECS", 30)),
            revision_roll_window: Duration::from_secs(env_u64(
                "DRIVE_REVISION_ROLL_SECS",
                crate::drive_revisions::ROLL_WINDOW.as_secs(),
            )),
        }
    }

    pub fn system_max_bytes_opt(&self) -> Option<i64> {
        if self.system_max_quota_bytes == 0 {
            None
        } else {
            Some(self.system_max_quota_bytes)
        }
    }
}

fn env_u64(key: &str, default: u64) -> u64 {
    env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_i64(key: &str, default: i64) -> i64 {
    env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// (古い名前, 新しい名前)。`from_env` が読む名前は右側
const LEGACY_QUOTA_ENV: [(&str, &str); 2] = [
    ("DRIVE_DEFAULT_QUOTA_MB", "DRIVE_DEFAULT_QUOTA_BYTES"),
    ("DRIVE_SYSTEM_MAX_QUOTA_MB", "DRIVE_SYSTEM_MAX_QUOTA_BYTES"),
];

/// 古い名前（MB）の環境変数が残っていれば、置き換え方を書いたエラーを返す。
/// 黙って無視すると容量が既定に戻るので、起動を止めるために使う
pub fn reject_legacy_quota_env() -> Result<(), String> {
    legacy_quota_env_error(|key| env::var(key).ok()).map_or(Ok(()), Err)
}

/// 空文字・空白だけの古い名前は「無い」と扱う（compose は未設定を空文字で渡す）
fn legacy_quota_env_error(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    let lines: Vec<String> = LEGACY_QUOTA_ENV
        .iter()
        .filter_map(|(old, new)| {
            let value = get(old)?.trim().to_string();
            if value.is_empty() {
                return None;
            }
            Some(
                match value
                    .parse::<i64>()
                    .ok()
                    .and_then(|mb| mb.checked_mul(1024 * 1024))
                {
                    Some(bytes) => {
                        format!("`{old}={value}` は廃止した。消して `{new}={bytes}` を置く")
                    }
                    None => {
                        format!("`{old}={value}` は廃止した。消して `{new}` に bytes の値を置く")
                    }
                },
            )
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("; "))
}

/// テナントの有効クォータ（バイト）。`None` = 無制限。
/// システム上限（`system_max_quota_bytes`）が設定されている場合は常にその値でキャップする。
pub fn effective_quota(tenant: &tenants::Model, config: &DriveConfig) -> Option<i64> {
    let requested = tenant
        .drive_quota_bytes
        .unwrap_or(config.default_quota_bytes);
    let requested_opt = if requested == 0 {
        None
    } else {
        Some(requested)
    };
    let system_max_opt = config.system_max_bytes_opt();
    match (requested_opt, system_max_opt) {
        (Some(q), Some(max)) => Some(std::cmp::Ord::min(q, max)),
        (None, Some(max)) => Some(max),
        (Some(q), None) => Some(q),
        (None, None) => None,
    }
}

pub async fn tenant_used_bytes<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
) -> Result<i64, AppError> {
    // Postgres の SUM(bigint) は NUMERIC を返すため、そのまま i64 で受け取ると
    // 「NUMERIC は INT8 と互換でない」というデコードエラーになる。行が 0 件のときは
    // SUM が NULL になり素通りするので、テナントにファイルが 1 件でもあると再現する。
    // BIGINT へキャストしてから受け取る。
    let sum = drive_files::Entity::find()
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .select_only()
        .column_as(
            sea_orm::sea_query::Expr::col(drive_files::Column::Size)
                .sum()
                .cast_as("bigint"),
            "total",
        )
        .into_tuple::<Option<i64>>()
        .one(db)
        .await?;

    Ok(sum.flatten().unwrap_or(0))
}

pub fn current_storage_type() -> entity::drive_files::StorageType {
    match env::var("STORAGE_BACKEND")
        .unwrap_or_else(|_| "local".into())
        .as_str()
    {
        "s3" => entity::drive_files::StorageType::S3,
        _ => entity::drive_files::StorageType::Local,
    }
}

/// テナントオーナー判定（drive_files / drive_folders の共通ヘルパー）。
pub async fn is_tenant_owner<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let db = db.conn();
    tenants::Entity::find_by_id(tenant_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(crate::access::tenant_role(db, tenant_id, user_id)
        .await?
        .is_some_and(|role| role.is_owner()))
}

/// `mime_guess` がソースコードとして解決できない拡張子の上書き表。
///
/// `mime_guess` は `.ts` を MPEG-TS（`video/vnd.dlna.mpeg-tts`）に解決し、
/// `.go` や `.rb` などは未定義のため `application/octet-stream` に落ちる。
/// そのままだとテキストとして扱えず編集エンドポイントが弾いてしまうため、
/// ここで `text/*` に寄せる。`mime_guess` が既に text 系を返す拡張子
/// （`.rs` / `.py` / `.c` / `.lua` など）は重複させない。
const SOURCE_MIME_OVERRIDES: &[(&str, &str)] = &[
    ("cjs", "text/javascript"),
    ("clj", "text/x-clojure"),
    ("dart", "text/x-dart"),
    ("erl", "text/x-erlang"),
    ("ex", "text/x-elixir"),
    ("exs", "text/x-elixir"),
    ("go", "text/x-go"),
    ("graphql", "text/x-graphql"),
    ("java", "text/x-java"),
    ("kt", "text/x-kotlin"),
    ("nim", "text/x-nim"),
    ("proto", "text/x-protobuf"),
    ("rb", "text/x-ruby"),
    ("scala", "text/x-scala"),
    ("svelte", "text/x-svelte"),
    ("swift", "text/x-swift"),
    ("ts", "text/typescript"),
    ("tsx", "text/typescript"),
    ("vue", "text/x-vue"),
    ("zig", "text/x-zig"),
];

/// 上書き表に載っているソースコード拡張子の MIME を返す。
///
/// クライアントが申告する Content-Type よりこちらを優先したい場面があるため、
/// [`guess_mime`] とは別に公開している。ブラウザは `.ts` を `video/mp2t` の
/// ように申告することがあり、そのまま保存すると本文編集エンドポイントが弾く。
pub fn source_mime_override(filename: &str) -> Option<&'static str> {
    let extension = Path::new(filename)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)?;

    SOURCE_MIME_OVERRIDES
        .iter()
        .find(|(ext, _)| *ext == extension)
        .map(|(_, mime)| *mime)
}

pub fn guess_mime(filename: &str) -> String {
    if let Some(mime) = source_mime_override(filename) {
        return mime.to_string();
    }

    mime_guess::from_path(filename)
        .first_raw()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "application/octet-stream".into())
}

/// エディタで本文を差し替えられるテキスト系 MIME か判定する。
///
/// `text/*` に加えて、構造化サフィックス（`+json` / `+xml`。`application/ld+json` や
/// `image/svg+xml` が該当）と、テキストでありながら `application/*` に置かれている
/// 形式を許可する。`text/plain; charset=utf-8` のようなパラメータ付きの値も受け付ける。
pub fn is_editable_mime(mime: &str) -> bool {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    if essence.starts_with("text/") || essence.ends_with("+json") || essence.ends_with("+xml") {
        return true;
    }

    matches!(
        essence.as_str(),
        "application/ecmascript"
            | "application/graphql"
            | "application/javascript"
            | "application/json"
            | "application/toml"
            | "application/x-httpd-php"
            | "application/x-sh"
            | "application/x-sql"
            | "application/x-toml"
            | "application/x-yaml"
            | "application/xml"
            | "application/yaml"
    )
}

/// テナントの Drive 階層を直列化するアドバイザリロック。
///
/// 移動・作成をトランザクションへ入れるだけでは足りない。ACL と親の `project_id` を
/// 読んでから書くまでの間に別のリクエストが割り込めるため、たとえば一般フォルダを
/// プロジェクト配下へ移動している最中にそのフォルダへ子を作ると、子は移動前の
/// `project_id = NULL` を継承したまま残る。同期の対象を集めた後に挿入されれば
/// プロジェクト配下に一般フォルダが残り、直したはずの ACL 漏れが再発する。
///
/// フォルダの作成・移動、ファイルの作成・移動をテナント単位で直列化して塞ぐ。
/// キーはテナント UUID の先頭 8 バイト。別テナントと衝突しても余分に直列化される
/// だけで、誤って通ることはない。
///
/// `pg_advisory_xact_lock` はトランザクション終了で自動的に解放される
/// （明示的な unlock を忘れて詰まらせない）。
pub async fn lock_tenant_drive<C: ConnectionTrait>(
    txn: &C,
    tenant_id: Uuid,
) -> Result<(), AppError> {
    let key = tenant_drive_lock_key(tenant_id);
    common::db::execute_bound(txn, "SELECT pg_advisory_xact_lock(?)", vec![key.into()]).await?;
    Ok(())
}

/// [`lock_tenant_drive`] が使うロックキー。テスト側から同じ鍵で押さえるために公開する。
pub fn tenant_drive_lock_key(tenant_id: Uuid) -> i64 {
    let head: [u8; 8] = tenant_id.as_bytes()[..8]
        .try_into()
        .expect("uuid は 16 バイト");
    i64::from_be_bytes(head)
}

/// プロジェクト作成時に自動生成されたルートフォルダか。
///
/// `create_project` が「1 プロジェクト = 1 ルートフォルダ」で作るもの（`project_id` 付き・
/// 親なし）。これを直接削除・移動できると、プロジェクトとドライブの対応が壊れる。
/// 破棄はプロジェクト削除の CASCADE に任せる。
pub fn is_project_root_folder(folder: &entity::drive_folders::Model) -> bool {
    folder.project_id.is_some() && folder.parent_id.is_none()
}

/// フォルダの子孫フォルダ ID を集める（自身は含まない）。
///
/// 移動時に配下の `project_id` を揃えるために使う。再帰 CTE の 1 文で辿る。段ごとに
/// 問い合わせると、深い木では段の数だけ往復が増え、テナントの Drive のロックを握った
/// 移動のトランザクションがその分長くなる。深さは前提にしない。
pub async fn descendant_folder_ids<C: ConnectionTrait>(
    conn: &C,
    folder_id: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    use sea_orm::{DbBackend, Statement};
    // 循環は validate_parent_folder が作らせないが、万一混ざっても止まるように、
    // UNION（UNION ALL でなく）で既に出た ID を捨てる。起点が循環に入っていても起点は返さない
    let rows = conn
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            r#"WITH RECURSIVE descendants(id) AS (
                SELECT id FROM drive_folders WHERE parent_id = $1
                UNION
                SELECT child.id
                FROM drive_folders AS child
                JOIN descendants ON child.parent_id = descendants.id
            )
            SELECT id FROM descendants WHERE id <> $1"#,
            [folder_id.into()],
        ))
        .await?;
    rows.into_iter()
        .map(|row| Ok(row.try_get("", "id")?))
        .collect()
}

/// `start` から親を辿った列（`start` 自身を含む）に `target` が居るか。
///
/// フォルダを `start` の下へ移す前に、`start` が移すフォルダ（`target`）自身やその子孫で
/// ないことを確かめるために使う。再帰 CTE の 1 文で辿る。段ごとに読むと、深い移動先ほど
/// 往復が増え、テナントの Drive のロックを握ったトランザクションがその分長くなる。
pub async fn ancestors_include<C: ConnectionTrait>(
    conn: &C,
    start: Uuid,
    target: Uuid,
) -> Result<bool, AppError> {
    use sea_orm::{DbBackend, Statement};
    // 循環は作らせないが、万一混ざっても止まるように、UNION（UNION ALL でなく）で
    // 既に出た行を捨てる。一段ずつ辿る作りは、target を含まない循環で戻らなかった
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            r#"WITH RECURSIVE ancestors(id, parent_id) AS (
                SELECT id, parent_id FROM drive_folders WHERE id = $1
                UNION
                SELECT parent.id, parent.parent_id
                FROM drive_folders AS parent
                JOIN ancestors ON parent.id = ancestors.parent_id
            )
            SELECT EXISTS (SELECT 1 FROM ancestors WHERE id = $2) AS found"#,
            [start.into(), target.into()],
        ))
        .await?;
    match row {
        Some(row) => Ok(row.try_get("", "found")?),
        None => Ok(false),
    }
}

/// フォルダとその配下（フォルダ・ファイル）の `project_id` を揃える。
///
/// 移動でプロジェクト境界を跨いだとき、配下だけ古い `project_id` を持つと
/// 「プロジェクトファイルなのに別プロジェクトの配下に居る」状態になり、
/// 配信の認可（`project_id` で判定する）が階層と食い違う。
/// 呼び出し側がトランザクションを渡し、移動と同一トランザクションで揃える。
pub async fn sync_subtree_project_id<C: ConnectionTrait>(
    txn: &C,
    folder_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<(), AppError> {
    let mut folder_ids = vec![folder_id];
    folder_ids.extend(descendant_folder_ids(txn, folder_id).await?);

    entity::drive_folders::Entity::update_many()
        .col_expr(
            entity::drive_folders::Column::ProjectId,
            sea_orm::sea_query::Expr::value(project_id),
        )
        .filter(entity::drive_folders::Column::Id.is_in(folder_ids.clone()))
        .exec(txn)
        .await?;

    entity::drive_files::Entity::update_many()
        .col_expr(
            entity::drive_files::Column::ProjectId,
            sea_orm::sea_query::Expr::value(project_id),
        )
        .filter(entity::drive_files::Column::FolderId.is_in(folder_ids.clone()))
        .exec(txn)
        .await?;

    if let Some(project_id) = project_id {
        crate::drive_task_links::unlink_body_outside_project(
            txn,
            entity::drive_files::Column::FolderId.is_in(folder_ids),
            project_id,
        )
        .await?;
    }

    Ok(())
}

const KEY_PUBLIC_SHARE_RL: &str = "drive:share_rl:";
/// 公開共有の 1 組（接続元 × トークン）あたりの上限。フォルダを開いて一覧と数十ファイルを読む利用が通る数
const PUBLIC_SHARE_RATE_LIMIT: i64 = 120;
const PUBLIC_SHARE_RATE_WINDOW_SECS: i64 = 60;

/// 認証不要の公開共有 API の固定窓レート制限。超過は `TooManyRequestsRetryAfter(窓の残り秒)`。
/// キーは平文トークンを避け、SHA-256 の先頭 16 hex を使う。
pub async fn try_acquire_public_share_request(
    redis: &RedisConnection,
    client_key: &str,
    token: &str,
) -> Result<(), AppError> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let fingerprint = hex::encode(Sha256::digest(token.as_bytes()));
    let key = format!("{KEY_PUBLIC_SHARE_RL}{client_key}:{}", &fingerprint[..16]);
    let (count, _, ttl): (i64, i64, i64) = redis::pipe()
        .atomic()
        .cmd("INCR")
        .arg(&key)
        .cmd("EXPIRE")
        .arg(&key)
        .arg(PUBLIC_SHARE_RATE_WINDOW_SECS)
        .arg("NX")
        .cmd("TTL")
        .arg(&key)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis drive public share rate limit: {e}"))?;
    if count <= PUBLIC_SHARE_RATE_LIMIT {
        return Ok(());
    }
    // TTL は四捨五入で 0 になりうるので、すぐ再試行させないよう 1 秒以上にする
    Err(AppError::TooManyRequestsRetryAfter(
        ttl.clamp(1, PUBLIC_SHARE_RATE_WINDOW_SECS) as u64,
    ))
}

/// ファイル名・フォルダ名の長さの上限（Unicode の字の数）。
///
/// 多くの OS のファイル名の上限（255）に合わせる。ダウンロードやデスクトップ同期で、
/// そのまま名前に使える長さに留める。
pub const MAX_ENTRY_NAME_CHARS: usize = 255;

/// ファイル名・フォルダ名を検める。アップロード・ファイルの改名・フォルダの作成と改名の
/// 全ての口がこの関数を通す。
///
/// - 空は `400`
/// - [`MAX_ENTRY_NAME_CHARS`] 字を超えると `400`
/// - 制御の字（`char::is_control`。C0 の改行とタブ、DEL、C1）を含むと `400`。
///   ヘッダーにも一覧にも、そのままでは出せない
pub fn validate_entry_name(name: &str) -> Result<(), AppError> {
    if name.is_empty()
        || name.chars().count() > MAX_ENTRY_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(AppError::BadRequest);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_name_accepts_ordinary_names_up_to_the_limit() {
        for name in [
            "a.txt",
            "仕様書.md",
            "名前 に 空白.pdf",
            "back\\slash \"quote\".txt",
            "\u{1F4C4} 資料.md",
        ] {
            assert!(validate_entry_name(name).is_ok(), "{name}");
        }
        let at_limit = "あ".repeat(MAX_ENTRY_NAME_CHARS);
        assert!(validate_entry_name(&at_limit).is_ok());
    }

    #[test]
    fn entry_name_rejects_empty_too_long_and_control_characters() {
        assert!(validate_entry_name("").is_err());
        let over = "あ".repeat(MAX_ENTRY_NAME_CHARS + 1);
        assert!(validate_entry_name(&over).is_err());
        for c in [
            '\u{0000}', '\u{0001}', '\t', '\n', '\r', '\u{001F}', '\u{007F}', '\u{0085}',
            '\u{009F}',
        ] {
            assert!(
                validate_entry_name(&format!("a{c}b.txt")).is_err(),
                "{:?}",
                c
            );
        }
    }

    fn legacy(pairs: &[(&str, &str)]) -> Option<String> {
        legacy_quota_env_error(|key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn legacy_quota_env_is_rejected_with_bytes() {
        let one = legacy(&[("DRIVE_DEFAULT_QUOTA_MB", "10240")]).expect("reject");
        assert!(
            one.contains("DRIVE_DEFAULT_QUOTA_BYTES=10737418240"),
            "{one}"
        );
        assert!(!one.contains("DRIVE_SYSTEM_MAX_QUOTA"), "{one}");

        let both = legacy(&[
            ("DRIVE_DEFAULT_QUOTA_MB", "10240"),
            ("DRIVE_SYSTEM_MAX_QUOTA_MB", "51200"),
        ])
        .expect("reject");
        assert!(
            both.contains("DRIVE_DEFAULT_QUOTA_BYTES=10737418240"),
            "{both}"
        );
        assert!(
            both.contains("DRIVE_SYSTEM_MAX_QUOTA_BYTES=53687091200"),
            "{both}"
        );

        assert!(
            legacy(&[
                ("DRIVE_DEFAULT_QUOTA_MB", "10240"),
                ("DRIVE_DEFAULT_QUOTA_BYTES", "10737418240"),
            ])
            .is_some()
        );

        let zero = legacy(&[("DRIVE_SYSTEM_MAX_QUOTA_MB", "0")]).expect("reject");
        assert!(zero.contains("DRIVE_SYSTEM_MAX_QUOTA_BYTES=0"), "{zero}");
    }

    #[test]
    fn legacy_quota_env_without_conversion_names_the_new_key_only() {
        for value in ["abc", "8796093022208"] {
            let msg = legacy(&[("DRIVE_DEFAULT_QUOTA_MB", value)]).expect("reject");
            assert!(msg.contains("DRIVE_DEFAULT_QUOTA_BYTES"), "{msg}");
            assert!(!msg.contains("DRIVE_DEFAULT_QUOTA_BYTES="), "{msg}");
        }
        let edge = legacy(&[("DRIVE_DEFAULT_QUOTA_MB", "8796093022207")]).expect("reject");
        assert!(
            edge.contains("DRIVE_DEFAULT_QUOTA_BYTES=9223372036853727232"),
            "{edge}"
        );
    }

    #[test]
    fn legacy_quota_env_absent_or_blank_passes() {
        assert_eq!(legacy(&[("DRIVE_DEFAULT_QUOTA_BYTES", "1")]), None);
        assert_eq!(legacy(&[]), None);
        assert_eq!(
            legacy(&[
                ("DRIVE_DEFAULT_QUOTA_MB", ""),
                ("DRIVE_SYSTEM_MAX_QUOTA_MB", "  "),
                ("DRIVE_DEFAULT_QUOTA_BYTES", "1"),
            ]),
            None
        );
    }

    /// `mime_guess` 単体では誤り（`.ts` = MPEG-TS）または未定義になる拡張子が、
    /// 上書き表によってテキストとして解決されることの回帰ガード。
    #[test]
    fn guess_mime_resolves_source_extensions_as_text() {
        for name in [
            "main.ts",
            "App.tsx",
            "main.go",
            "app.rb",
            "Main.java",
            "main.kt",
            "schema.graphql",
            "Component.vue",
        ] {
            let mime = guess_mime(name);
            assert!(
                is_editable_mime(&mime),
                "{name} は編集可能なテキストとして解決されるべき (実際: {mime})"
            );
        }
        assert_eq!(guess_mime("main.ts"), "text/typescript");
        assert_eq!(guess_mime("MAIN.GO"), "text/x-go");
    }

    /// 上書き表に無い拡張子は従来どおり `mime_guess` の結果を返す。
    #[test]
    fn guess_mime_falls_back_to_mime_guess() {
        assert_eq!(guess_mime("lib.rs"), "text/x-rust");
        assert_eq!(guess_mime("notes.md"), "text/markdown");
        assert_eq!(guess_mime("data.json"), "application/json");
        assert_eq!(guess_mime("photo.png"), "image/png");
        assert_eq!(guess_mime("archive"), "application/octet-stream");
    }

    #[test]
    fn is_editable_mime_accepts_text_and_text_like_types() {
        for mime in [
            "text/plain",
            "text/plain; charset=utf-8",
            "  TEXT/Markdown  ",
            "text/x-rust",
            "application/json",
            "application/ld+json",
            "image/svg+xml",
            "application/x-sh",
            "application/x-yaml",
        ] {
            assert!(is_editable_mime(mime), "{mime} は編集可能であるべき");
        }
    }

    #[test]
    fn is_editable_mime_rejects_binary_types() {
        for mime in [
            "image/png",
            "application/pdf",
            "application/octet-stream",
            "video/vnd.dlna.mpeg-tts",
            "application/zip",
            "",
        ] {
            assert!(!is_editable_mime(mime), "{mime} は編集不可であるべき");
        }
    }
}
