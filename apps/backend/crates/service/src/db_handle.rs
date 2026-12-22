//! handler へ渡す不透明な DB 接続。

use sea_orm::{ConnectionTrait, DatabaseConnection};

/// `AppState` が持つ DB 接続。service / job の関数へ渡すことだけができる。
///
/// `ConnectionTrait` を実装せず、中の接続も取り出せないので、これを持つ側では SQL を発行できない。
/// `Deref` や接続を返すメソッドを足すと、handler から DB を直接操作できてしまう。
///
/// 包むことはできる。
///
/// ```
/// fn wrap(db: sea_orm::DatabaseConnection) -> service::DbHandle {
///     db.into()
/// }
/// ```
///
/// 中の接続は取り出せない（`Deref`・フィールド・`TransactionTrait`・`DbConn::conn`）。
///
/// ```compile_fail
/// fn raw(db: &service::DbHandle) -> &sea_orm::DatabaseConnection {
///     db
/// }
/// ```
///
/// ```compile_fail
/// fn raw(db: &service::DbHandle) -> &sea_orm::DatabaseConnection {
///     &db.0
/// }
/// ```
///
/// ```compile_fail
/// fn txn(_: &impl sea_orm::TransactionTrait) {}
/// fn begin(db: &service::DbHandle) {
///     txn(db)
/// }
/// ```
///
/// ```compile_fail
/// use service::db_handle::DbConn;
/// ```
///
/// ```compile_fail
/// use service::DbConn;
/// ```
#[derive(Clone)]
pub struct DbHandle(DatabaseConnection);

impl From<DatabaseConnection> for DbHandle {
    fn from(db: DatabaseConnection) -> Self {
        Self(db)
    }
}

/// [`DbHandle`]・生の接続・トランザクションのどれでも受ける、service の関数の引数の境界。
///
/// クレートの外へ再公開しない。公開すると、handler が `conn()` を呼んで中の接続を取り出せる。
pub trait DbConn: Sync {
    type Conn: ConnectionTrait;

    fn conn(&self) -> &Self::Conn;
}

impl<C: ConnectionTrait> DbConn for C {
    type Conn = C;

    fn conn(&self) -> &C {
        self
    }
}

// `DbHandle` に `ConnectionTrait` を実装すると、上の実装と重なってコンパイルできなくなる
impl DbConn for DbHandle {
    type Conn = DatabaseConnection;

    fn conn(&self) -> &DatabaseConnection {
        &self.0
    }
}
