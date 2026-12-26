//! Isolated, parameterized SQL sessions for the n8n Postgres node.
//! The target database never shares a pool or transaction with the queue.
mod codec;
mod credentials;

use std::time::Duration;

use futures_util::TryStreamExt;
use serde_json::{Value, json};
use tokio::time::timeout;
use tokio_postgres::{CancelToken, Client, Error, error::ErrorPosition};
use tokio_postgres_rustls::MakeRustlsConnect;

const MAX_ROWS: usize = 5_000;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const TOO_LARGE: &str = "Postgres node output exceeds 4 MiB. Limit rows and column sizes";

pub fn validate_credential(data: &Value) -> Result<(), String> {
    credentials::config(data).map(|_| ())
}

// A worker can lose a lease or be asked to stop while polling a query. Drop
// the driver with the query and also try to interrupt the server immediately.
// The server-side statement_timeout remains in effect on network failure.
struct CancelOnDrop(Option<(CancelToken, MakeRustlsConnect)>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some((token, tls)) = self.0.take() {
            tokio::spawn(async move {
                let _ = timeout(Duration::from_secs(3), token.cancel_query(tls)).await;
            });
        }
    }
}

pub async fn execute(
    credential: &Value,
    sql: &str,
    params: &[Vec<Value>],
    transaction: bool,
    large_numbers_as_numbers: bool,
) -> Result<Vec<Vec<Value>>, String> {
    if params.is_empty() {
        return Ok(vec![]);
    }
    let (config, tls) = credentials::config(credential)?;
    let node = async {
        let (mut client, driver) = timeout(Duration::from_secs(10), config.connect(tls.clone()))
            .await
            .map_err(|_| "Postgres connection timed out after 10 seconds")?
            .map_err(|e| match e.code() {
                Some(code) => format!("Postgres connection failed (SQLSTATE {})", code.code()),
                None => {
                    "Postgres connection failed. Check network, host, port and TLS settings".into()
                }
            })?;
        let mut guard = CancelOnDrop(Some((client.cancel_token(), tls)));
        let result = tokio::select! {
            result = run(&mut client, sql, params, transaction, large_numbers_as_numbers) => result,
            _ = driver => Err("Postgres connection closed during execution".into()),
        };
        guard.0 = None;
        result
    };
    timeout(Duration::from_secs(120), node)
        .await
        .map_err(|_| "Postgres node timed out after 120 seconds")?
}

async fn run(
    client: &mut Client,
    sql: &str,
    params: &[Vec<Value>],
    transaction: bool,
    numbers: bool,
) -> Result<Vec<Vec<Value>>, String> {
    let statement = client.prepare(sql).await.map_err(sql_error)?;
    for (i, values) in params.iter().enumerate() {
        if values.len() != statement.params().len() {
            return Err(format!(
                "Postgres item {i} expected {} parameters, received {}",
                statement.params().len(),
                values.len()
            ));
        }
    }

    // Each independent batch commits after its output has been decoded. In
    // transaction mode all batches share a commit, including empty result sets.
    let chunk_size = if transaction { params.len() } else { 1 };
    let mut batches = Vec::new();
    let mut budget = OutputBudget::default();
    for group in params.chunks(chunk_size) {
        let tx = client.transaction().await.map_err(sql_error)?;
        for values in group {
            let item = batches.len();
            let fail = |e| format!("Postgres item {item}: {}", sql_error(e));
            let mut rows = Vec::new();
            let stream = tx
                .query_raw(&statement, values.iter().map(codec::Param))
                .await
                .map_err(fail)?;
            tokio::pin!(stream);
            while let Some(row) = stream.try_next().await.map_err(fail)? {
                if row.raw_size_bytes() > MAX_BYTES {
                    return Err(TOO_LARGE.into());
                }
                let value = codec::row_to_json(&row, numbers)?;
                budget.record(&value)?;
                rows.push(value);
            }
            if statement.columns().is_empty() && rows.is_empty() {
                let success = json!({"success": true});
                budget.record(&success)?;
                rows.push(success);
            }
            batches.push(rows);
        }
        tx.commit().await.map_err(sql_error)?;
    }
    Ok(batches)
}

#[derive(Default)]
struct OutputBudget {
    rows: usize,
    bytes: usize,
}

impl OutputBudget {
    fn record(&mut self, row: &Value) -> Result<(), String> {
        self.rows += 1;
        if self.rows > MAX_ROWS {
            return Err("Postgres node output exceeds 5000 rows. Use LIMIT or pagination".into());
        }
        self.bytes += serde_json::to_vec(row)
            .map_err(|_| "Invalid Postgres row")?
            .len();
        if self.bytes > MAX_BYTES {
            return Err(TOO_LARGE.into());
        }
        Ok(())
    }
}

// PostgreSQL error text and DETAIL can contain submitted values, including
// passwords. Return only a stable SQLSTATE, location and a local description.
fn sql_error(error: Error) -> String {
    let Some(db) = error.as_db_error() else {
        return "Postgres query or parameter binding failed".into();
    };
    let code = db.code().code();
    let message = match code {
        "22012" => "division by zero",
        "22P02" => "invalid input syntax for target type",
        "23502" => "not-null violation",
        "23503" => "foreign key violation",
        "23505" => "unique constraint violation",
        "23514" => "check constraint violation",
        "40001" => "serialization failure",
        "40P01" => "deadlock detected",
        "42501" => "insufficient privilege",
        "42601" => "invalid SQL syntax or multiple statements",
        "42703" => "undefined column",
        "42883" => "undefined function or operator",
        "42P01" => "undefined table",
        "42P18" => "could not determine parameter type, add an explicit cast",
        "57014" => "query canceled or statement timeout",
        _ => "query failed",
    };
    let location = match db.position() {
        Some(ErrorPosition::Original(pos)) => format!(" at character {pos}"),
        _ => String::new(),
    };
    format!("SQLSTATE {code} {message}{location}")
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::target as test_target;
