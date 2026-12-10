use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::Database;

#[tokio::main]
async fn main() {
    cli::run_cli_with_connection(migration::Migrator, |options| async move {
        let db = Database::connect(options).await?;
        // fresh は記録ごと落とすので引き継がない。値が "fresh" の引数で誤って飛ばしても、
        // 続く Migrator が「file is missing」で止める
        if !std::env::args().any(|arg| arg == "fresh") {
            // Err で返すと CLI が「接続に失敗」として panic するので、ここで終える
            if let Err(err) = migration::adopt_squashed_history(&db).await {
                eprintln!("{err}");
                std::process::exit(1);
            }
        }
        Ok(db)
    })
    .await;
}
