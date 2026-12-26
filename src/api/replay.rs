use super::*;
use deadpool_postgres::Transaction;

/// The handler runs in the same transaction that records the public response.
/// A failed handler leaves no idempotency entry, including on master failure.
pub(super) async fn write<F>(db: &Db, headers: &HeaderMap, path: &str, v: Value, f: F) -> Reply
where
    F: AsyncFnOnce(&Transaction<'_>, Value) -> Reply,
{
    let key = idempotency(headers)?;
    let mut c = db.pool.get().await?;
    let tx = c.transaction().await?;
    let Some(key) = key else {
        let result = f(&tx, v).await?;
        tx.commit().await?;
        return Ok(result);
    };
    let locked: bool = tx
        .query_one(
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 917))",
            &[&key],
        )
        .await?
        .get(0);
    if !locked {
        return Err(ApiError::conflict("Request already in progress"));
    }
    let fingerprint = db.fingerprint(path, &v)?;
    tx.execute("DELETE FROM rf_replays WHERE expires_at<=now()", &[])
        .await?;
    if let Some(r) = tx
        .query_opt(
            "SELECT fingerprint,response FROM rf_replays WHERE key=$1",
            &[&key],
        )
        .await?
    {
        let existing: &[u8] = r.get(0);
        if !bool::from(existing.ct_eq(&fingerprint)) {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Idempotency-Key already used for a different request".into(),
            ));
        }
        let response = r.get(1);
        tx.commit().await?;
        return Ok(Json(response));
    }
    let result = f(&tx, v).await?;
    tx.execute(
        "INSERT INTO rf_replays(key,fingerprint,response) VALUES($1,$2,$3)",
        &[&key, &fingerprint, &result.0],
    )
    .await?;
    tx.commit().await?;
    Ok(result)
}
