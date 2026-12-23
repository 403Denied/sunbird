//! One host-selected SQLite database per plugin, separate from Phoenix's cache.

use std::{
   path::Path,
   time::{
      Duration,
      Instant,
   },
};

use rusqlite::{
   Batch,
   Connection,
   OpenFlags,
   ToSql,
   config::DbConfig,
   fallible_iterator::FallibleIterator as _,
   hooks::{
      AuthAction,
      AuthContext,
      Authorization,
   },
   limits::Limit,
   params_from_iter,
   types::{
      ToSqlOutput,
      ValueRef,
   },
};
use wasmtime::component::{
   Accessor,
   HasSelf,
};

use super::{
   Guest,
   bindings::sunbird::plugin::database::{
      self,
      Rows,
      Statement,
      Value,
   },
   imports::owner,
   lock,
   session::off_thread,
};

const MAX_RESULT: usize = 8 << 20;

impl ToSql for Value {
   fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
      Ok(ToSqlOutput::Borrowed(match self {
         Self::Null => ValueRef::Null,
         Self::Integer(n) => ValueRef::Integer(*n),
         Self::Real(n) => ValueRef::Real(*n),
         Self::Text(s) => ValueRef::Text(s.as_bytes()),
         Self::Blob(b) => ValueRef::Blob(b),
      }))
   }
}

fn open(home: &Path, name: &str) -> Result<Connection, String> {
   let dir = home.join("databases");
   std::fs::create_dir_all(&dir).map_err(|_| "cannot create plugin database directory")?;
   // A digest keeps plugin names distinct even on case-insensitive filesystems.
   let path = dir.join(format!("{}.sqlite", crate::repos::sha256(name.as_bytes())));
   let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
      | OpenFlags::SQLITE_OPEN_CREATE
      | OpenFlags::SQLITE_OPEN_NO_MUTEX
      | OpenFlags::SQLITE_OPEN_NOFOLLOW;
   let conn =
      Connection::open_with_flags(path, flags).map_err(|_| "cannot open plugin database")?;
   conn
      .busy_timeout(Duration::from_secs(2))
      .map_err(sql_error)?;
   conn
      .set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
      .map_err(sql_error)?;
   conn
      .set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)
      .map_err(sql_error)?;
   conn
      .execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
      .map_err(sql_error)?;
   for (limit, n) in [
      (Limit::SQLITE_LIMIT_ATTACHED, 0),
      (Limit::SQLITE_LIMIT_LENGTH, 4 << 20),
      (Limit::SQLITE_LIMIT_SQL_LENGTH, 128 << 10),
      (Limit::SQLITE_LIMIT_COLUMN, 128),
      (Limit::SQLITE_LIMIT_VARIABLE_NUMBER, 1024),
      (Limit::SQLITE_LIMIT_EXPR_DEPTH, 100),
   ] {
      conn.set_limit(limit, n).map_err(sql_error)?;
   }
   Ok(conn)
}

const fn authorize(ctx: AuthContext<'_>) -> Authorization {
   match ctx.action {
      AuthAction::Read { .. }
      | AuthAction::Select
      | AuthAction::Recursive
      | AuthAction::CreateTable { .. }
      | AuthAction::DropTable { .. }
      | AuthAction::CreateIndex { .. }
      | AuthAction::DropIndex { .. }
      | AuthAction::AlterTable { .. }
      | AuthAction::Reindex { .. }
      | AuthAction::Insert { .. }
      | AuthAction::Update { .. }
      | AuthAction::Delete { .. } => Authorization::Allow,
      AuthAction::Function { function_name }
         if !function_name.eq_ignore_ascii_case("load_extension") =>
      {
         Authorization::Allow
      },
      _ => Authorization::Deny,
   }
}

fn sql_error(err: rusqlite::Error) -> String {
   // SQL and bound data must stay out of diagnostics.
   match err {
      rusqlite::Error::SqliteFailure(_, Some(message)) => message,
      rusqlite::Error::SqlInputError { msg, .. } => msg,
      other => other.to_string(),
   }
}

fn prepare<'a>(conn: &'a Connection, sql: &str) -> Result<rusqlite::Statement<'a>, String> {
   let mut batch = Batch::new(conn, sql);
   let stmt = batch
      .next()
      .map_err(sql_error)?
      .ok_or("empty SQL statement")?;
   if batch.next().map_err(sql_error)?.is_some() {
      return Err("expected one SQL statement".into());
   }
   Ok(stmt)
}

fn query(conn: &Connection, sql: &str, args: &[Value]) -> Result<Rows, String> {
   let mut stmt = prepare(conn, sql)?;
   if !stmt.readonly() || stmt.column_count() == 0 {
      return Err("expected a read-only query".into());
   }
   let columns = stmt.column_names().map(str::to_owned).collect::<Vec<_>>();
   let mut cursor = stmt.query(params_from_iter(args)).map_err(sql_error)?;
   let mut rows = Vec::new();
   let mut size = 0;
   while let Some(row) = cursor.next().map_err(sql_error)? {
      let mut cells = Vec::with_capacity(columns.len());
      for index in 0..columns.len() {
         let cell = row.get_ref(index).map_err(sql_error)?;
         size += size_of::<Value>()
            + match cell {
               ValueRef::Text(b) | ValueRef::Blob(b) => b.len(),
               _ => 0,
            };
         if size > MAX_RESULT || rows.len() >= 10_000 {
            return Err("query result too large, use LIMIT".into());
         }
         cells.push(match cell {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(n) => Value::Integer(n),
            ValueRef::Real(n) => Value::Real(n),
            ValueRef::Text(b) => {
               Value::Text(
                  std::str::from_utf8(b)
                     .map_err(|_| "invalid UTF-8")?
                     .to_owned(),
               )
            },
            ValueRef::Blob(b) => Value::Blob(b.to_vec()),
         });
      }
      rows.push(cells);
   }
   Ok(Rows { columns, rows })
}

fn execute(conn: &Connection, statement: &Statement) -> Result<u64, String> {
   let mut stmt = prepare(conn, &statement.sql)?;
   if stmt.column_count() != 0 {
      return Err("expected a write without returned rows".into());
   }
   stmt
      .execute(params_from_iter(&statement.args))
      .map(|n| n as u64)
      .map_err(sql_error)
}

// Only the host opens and commits transactions. Drop the connection on any
// error so even a failed commit rolls back before the next caller runs.
fn run<R>(
   conn: &mut Connection,
   write: bool,
   operation: impl FnOnce(&Connection) -> Result<R, String>,
) -> Result<R, String> {
   if write {
      conn.execute_batch("BEGIN IMMEDIATE").map_err(sql_error)?;
   }
   let start = Instant::now();
   conn
      .progress_handler(
         10_000,
         Some(move || start.elapsed() >= Duration::from_secs(2)),
      )
      .map_err(sql_error)?;
   conn.authorizer(Some(authorize)).map_err(sql_error)?;
   let result = operation(conn)?;
   conn
      .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
      .map_err(sql_error)?;
   conn
      .progress_handler(0, None::<fn() -> bool>)
      .map_err(sql_error)?;
   if write {
      conn.execute_batch("COMMIT").map_err(sql_error)?;
   }
   Ok(result)
}

async fn dispatch<T: Send, R: Send + 'static>(
   accessor: &Accessor<T, HasSelf<Guest>>,
   write: bool,
   operation: impl FnOnce(&Connection) -> Result<R, String> + Send + 'static,
) -> Result<R, String> {
   let plugin = owner(accessor);
   let home = &crate::state().ok_or("runtime not started")?.home;
   let worker = std::sync::Arc::clone(&plugin);
   off_thread(&plugin, move || {
      let mut slot = lock(&worker.database);
      let mut conn = match slot.take() {
         Some(conn) => conn,
         None => open(home, &worker.name)?,
      };
      let result = run(&mut conn, write, operation)?;
      *slot = Some(conn);
      drop(slot);
      Ok(result)
   })
   .await
   .ok_or("no I/O worker")?
}

impl database::Host for Guest {}

impl<T: Send> database::HostWithStore<T> for HasSelf<Guest> {
   async fn query(
      accessor: &Accessor<T, Self>,
      sql: String,
      args: Vec<Value>,
   ) -> Result<Rows, String> {
      dispatch(accessor, false, move |conn| query(conn, &sql, &args)).await
   }

   async fn execute(
      accessor: &Accessor<T, Self>,
      sql: String,
      args: Vec<Value>,
   ) -> Result<u64, String> {
      dispatch(accessor, true, move |conn| {
         execute(conn, &Statement { sql, args })
      })
      .await
   }

   async fn transaction(
      accessor: &Accessor<T, Self>,
      statements: Vec<Statement>,
   ) -> Result<(), String> {
      dispatch(accessor, true, move |conn| {
         for statement in statements {
            execute(conn, &statement)?;
         }
         Ok(())
      })
      .await
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   fn statement(sql: &str, args: Vec<Value>) -> Statement {
      Statement {
         sql: sql.to_owned(),
         args,
      }
   }

   #[test]
   fn typed_parameters_are_private_and_failed_batches_roll_back() {
      let dir = std::env::temp_dir().join(format!("sunbird-private-db-{}", std::process::id()));
      let mut conn = open(&dir, "one").unwrap();
      let insert = statement("INSERT INTO sample VALUES (?, ?, ?, ?, ?)", vec![
         Value::Integer(42),
         Value::Real(0.25),
         Value::Null,
         Value::Blob(vec![0, 255]),
         Value::Text("it's ?;".into()),
      ]);
      run(&mut conn, true, |db| {
         execute(
            db,
            &statement(
               "CREATE TABLE sample (id INTEGER PRIMARY KEY, n, missing, data, text)",
               vec![],
            ),
         )?;
         execute(db, &statement("CREATE INDEX by_n ON sample(n)", vec![]))?;
         execute(db, &insert)
      })
      .unwrap();
      let result = run(&mut conn, true, |db| {
         execute(db, &statement("DELETE FROM sample", vec![]))?;
         execute(db, &statement("INSERT INTO absent VALUES (1)", vec![]))
      });
      assert!(result.is_err());
      drop(conn);
      let mut conn = open(&dir, "one").unwrap();
      let read = |db: &Connection| {
         query(db, "SELECT * FROM sample WHERE id = ?", &[Value::Integer(
            42,
         )])
      };
      let rows = run(&mut conn, false, read).unwrap();
      assert_eq!(rows.columns, ["id", "n", "missing", "data", "text"]);
      assert!(
         matches!(&rows.rows[0][..], [Value::Integer(42), Value::Real(0.25), Value::Null, Value::Blob(b), Value::Text(s)] if b == &[0,255] && s == "it's ?;")
      );
      assert!(run(&mut open(&dir, "One").unwrap(), false, read).is_err());
      drop(conn);
      std::fs::remove_dir_all(dir).unwrap();
   }

   #[test]
   fn only_host_controls_connections_and_transaction_boundaries() {
      for sql in [
         "ATTACH ':memory:' AS other",
         "PRAGMA user_version = 1",
         "COMMIT",
         "ROLLBACK",
         "SAVEPOINT other",
         "CREATE TABLE x(a); CREATE TABLE y(b)",
      ] {
         let mut conn = Connection::open_in_memory().unwrap();
         assert!(
            run(&mut conn, true, |db| execute(db, &statement(sql, vec![]))).is_err(),
            "{sql}"
         );
      }
      for sql in [
         "CREATE TABLE x(a)",
         "SELECT 1; SELECT 2",
         "PRAGMA database_list",
         "SELECT zeroblob(4194304), zeroblob(4194304)",
         "WITH RECURSIVE n(x) AS (VALUES (1) UNION ALL SELECT x+1 FROM n) SELECT * FROM n",
      ] {
         let mut conn = Connection::open_in_memory().unwrap();
         assert!(
            run(&mut conn, false, |db| query(db, sql, &[])).is_err(),
            "{sql}"
         );
      }
   }
}
