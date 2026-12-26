use super::*;
use std::env;

pub(crate) fn target() -> Value {
    json!({
        "host": env::var("PGHOST").unwrap_or_else(|_| "127.0.0.1".into()),
        "port": env::var("PGPORT").unwrap_or_else(|_| "5432".into()),
        "user": env::var("PGUSER").unwrap(),
        "database": env::var("PGDATABASE").unwrap(),
        "password": env::var("PGPASSWORD").unwrap_or_default(),
        "ssl": env::var("PGSSLMODE").unwrap_or_else(|_| "disable".into())
    })
}

#[test]
fn output_budget_caps_rows_and_bytes() {
    let mut budget = OutputBudget::default();
    for _ in 0..MAX_ROWS {
        budget.record(&Value::Null).unwrap();
    }
    assert!(budget.record(&Value::Null).is_err());
    let mut budget = OutputBudget {
        bytes: MAX_BYTES - 3,
        rows: 1,
    };
    assert!(budget.record(&Value::Null).is_err());
}

#[tokio::test]
#[ignore = "Requires a PostgreSQL database (PGUSER, PGDATABASE, PGPASSWORD)"]
async fn text_binds_and_binary_results() {
    let data = target();
    validate_credential(&data).unwrap();
    let sql = r#"
        SELECT $1::int AS id, $2::text AS message, $3::jsonb AS payload,
               $4::numeric AS amount, $5::date AS day, $6::boolean AS enabled,
               $7::uuid AS guid, $8::text[] AS tags, $9::int[] AS list,
               $10::bigint AS total, $11::bytea AS bytes, $12::timestamptz AS time,
               $13::varchar AS missing
    "#;
    let params = vec![
        json!(123),
        json!("' ; SELECT 'x,y'--"),
        json!({"name":"雷","arr":[false, 3]}),
        json!("98765432101234567890.00011"),
        json!("2024-01-02"),
        json!(true),
        json!("fedcba98-7654-4321-9abc-099999999999"),
        json!([null, "a,b", "NULL", "a'", "\\", "\"", "汉字"]),
        json!([1, 2, null]),
        json!("9223372036854775807"),
        json!(r"\x0001ff"),
        json!("2025-02-03T00:00:00Z"),
        Value::Null,
    ];
    let rows = execute(&data, sql, std::slice::from_ref(&params), false, false)
        .await
        .unwrap();
    let keys = [
        "id", "message", "payload", "amount", "day", "enabled", "guid", "tags", "list", "total",
        "bytes", "time", "missing",
    ];
    for (key, expected) in keys.iter().zip(&params) {
        assert_eq!(&rows[0][0][key], expected, "{key}");
    }

    let rows = execute(
        &data,
        "SELECT $1::numeric AS n, $2::bigint AS b",
        &[vec![json!("1.25"), json!(2)]],
        true,
        true,
    )
    .await
    .unwrap();
    assert_eq!(rows, vec![vec![json!({"n": 1.25, "b": 2})]]);
    let invalid_json = r#"SELECT '{"nested":["\u0000"]}'::json AS bad"#;
    assert!(
        execute(&data, invalid_json, &[vec![]], true, false)
            .await
            .is_err()
    );
    let err = execute(
        &data,
        "SELECT $1::int",
        &[vec![json!("secret")]],
        false,
        true,
    )
    .await
    .unwrap_err();
    assert!(err.contains("22P02") && !err.contains("secret"));
    assert!(
        execute(&data, "SELECT 1; SELECT 2", &[vec![]], false, true)
            .await
            .is_err()
    );
    let err = execute(
        &data,
        "SELECT generate_series(1, 5001)",
        &[vec![]],
        false,
        true,
    )
    .await
    .unwrap_err();
    assert!(err.contains("5000"));
}

#[tokio::test]
#[ignore = "Requires a PostgreSQL database (PGUSER, PGDATABASE, PGPASSWORD)"]
async fn batch_rollback_and_returning() {
    let (cfg, tls) = credentials::config(&target()).unwrap();
    let (mut db, driver) = cfg.connect(tls).await.unwrap();
    let task = tokio::spawn(driver);
    db.batch_execute("CREATE TEMP TABLE items (id INT PRIMARY KEY)")
        .await
        .unwrap();
    let sql = "INSERT INTO items VALUES ($1)";
    let invalid = [vec![json!(1)], vec![json!(1)]];
    let insert = run(&mut db, sql, &invalid, true, false).await.unwrap_err();
    assert!(insert.contains("23505"));
    let empty = run(&mut db, "SELECT * FROM items", &[vec![]], false, false)
        .await
        .unwrap();
    assert!(empty[0].is_empty());
    let insert = run(&mut db, sql, &invalid, false, false).await.unwrap_err();
    assert!(insert.contains("23505"));
    let read = run(&mut db, "SELECT * FROM items", &[vec![]], false, false)
        .await
        .unwrap();
    assert_eq!(read, vec![vec![json!({"id":1})]]);
    let skipped = run(
        &mut db,
        "INSERT INTO items VALUES (1) ON CONFLICT DO NOTHING RETURNING *",
        &[vec![]],
        true,
        false,
    )
    .await
    .unwrap();
    assert!(skipped[0].is_empty());
    let writes = run(&mut db, sql, &[vec![json!(2)], vec![json!(3)]], true, false)
        .await
        .unwrap();
    assert_eq!(writes, vec![vec![json!({"success":true})]; 2]);
    drop(db);
    task.await.unwrap().unwrap();
}

#[tokio::test]
#[ignore = "Requires a PostgreSQL database (PGUSER, PGDATABASE, PGPASSWORD)"]
async fn abort_interrupts_query() {
    let (cfg, tls) = credentials::config(&target()).unwrap();
    let (db, driver) = cfg.connect(tls).await.unwrap();
    let task = tokio::spawn(driver);
    let sql = format!("SELECT pg_sleep(30) /* {} */", uuid::Uuid::new_v4());
    let query = sql.clone();
    let work =
        tokio::spawn(async move { execute(&target(), &query, &[vec![]], true, false).await });
    for expected in [true, false] {
        timeout(Duration::from_secs(5), async {
            loop {
                let running: bool = db.query_one(
                    "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE state = 'active' AND query = $1)",
                    &[&sql],
                ).await.unwrap().get(0);
                if running == expected {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.unwrap();
        if expected {
            work.abort();
        }
    }
    assert!(work.await.unwrap_err().is_cancelled());
    drop(db);
    task.await.unwrap().unwrap();
}
