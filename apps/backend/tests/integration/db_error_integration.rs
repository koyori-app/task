//! `AppError::from(DbErr)` がエラー文言ではなく SQLSTATE で 409 / 500 を振り分ける回帰テスト（TASK-790）。

use axum::http::StatusCode;
use axum::response::IntoResponse;
use sea_orm::{ConnectionTrait, SqlErr};

use crate::common::TestApp;

#[tokio::test]
async fn db_error_uses_sqlstate_regardless_of_language() {
    let app = TestApp::new().await;

    let unique_message = "重複したキー値は一意性制約に違反しています";
    let unique_err = app
        .state
        .db
        .execute_unprepared(
            "DO $$ BEGIN RAISE EXCEPTION USING ERRCODE = '23505', MESSAGE = '重複したキー値は一意性制約に違反しています'; END; $$;",
        )
        .await
        .expect_err("SQLSTATE 23505 should fail");

    match unique_err.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(msg)) => {
            assert_eq!(msg, unique_message);
        }
        other => panic!("expected UniqueConstraintViolation, got {other:?} (err: {unique_err})"),
    }
    assert_eq!(
        common::error::AppError::from(unique_err)
            .into_response()
            .status(),
        StatusCode::CONFLICT,
    );

    let fk_err = app
        .state
        .db
        .execute_unprepared(
            "DO $$ BEGIN RAISE EXCEPTION USING ERRCODE = '23503', MESSAGE = 'duplicate key'; END; $$;",
        )
        .await
        .expect_err("SQLSTATE 23503 should fail");

    assert!(
        matches!(
            fk_err.sql_err(),
            Some(SqlErr::ForeignKeyConstraintViolation(_))
        ),
        "expected ForeignKeyConstraintViolation, got {:?} (err: {fk_err})",
        fk_err.sql_err()
    );
    assert_eq!(
        common::error::AppError::from(fk_err)
            .into_response()
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR,
    );
}
