//! n8n MySQL executeQuery. Only rewrite placeholders, never interpolate values.
use mysql_async::{Conn, OptsBuilder, SslOpts, Value as Cell, prelude::Queryable};
use serde_json::{Value, json};
use std::time::Duration;

pub fn config(data: &Value) -> Result<OptsBuilder, String> {
    let required = |key: &str| {
        data[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("missing {key}"))
    };
    let ssl = match &data["ssl"] {
        Value::Null | Value::Bool(false) => None,
        Value::Bool(true) => Some(SslOpts::default()),
        s if s == "disable" => None,
        s if s == "require" => Some(SslOpts::default()),
        _ => return Err("invalid MySQL TLS mode".into()),
    };
    if data["sshTunnel"] == true || data["allowUnauthorizedCerts"] == true {
        return Err("SSH and insecure TLS are unsupported".into());
    }
    let port = match data.get("port") {
        None => 3306,
        Some(n) => n
            .as_u64()
            .or_else(|| n.as_str()?.parse().ok())
            .filter(|n| (1..=65535).contains(n))
            .ok_or("invalid MySQL port")? as u16,
    };
    Ok(OptsBuilder::default()
        .ip_or_hostname(required("host")?)
        .prefer_socket(false)
        .tcp_port(port)
        .ssl_opts(ssl)
        .user(Some(required("user")?))
        .db_name(Some(required("database")?))
        .pass(data["password"].as_str())
        .max_allowed_packet(Some(8 << 20)))
}
fn placeholders(sql: &str) -> Result<(String, Vec<usize>), String> {
    let mut indices = vec![];
    let mut s = sql.chars().peekable();
    let mut out = String::new();
    let mut native = false;
    while let Some(ch) = s.next() {
        match ch {
            '\'' | '"' | '`' => {
                out.push(ch);
                while let Some(c) = s.next() {
                    out.push(c);
                    if c == ch {
                        break;
                    }
                    if c == '\\'
                        && let Some(c) = s.next()
                    {
                        out.push(c);
                    }
                }
            }
            '#' | '-' if ch == '#' || s.peek() == Some(&'-') => {
                out.push(ch);
                for c in s.by_ref() {
                    out.push(c);
                    if c == '\n' {
                        break;
                    }
                }
            }
            '/' if s.peek() == Some(&'*') => {
                out.push(ch);
                while let Some(c) = s.next() {
                    out.push(c);
                    if c == '*' && s.peek() == Some(&'/') {
                        out.push(s.next().unwrap());
                        break;
                    }
                }
            }
            '$' if s.peek().is_some_and(char::is_ascii_digit) => {
                let mut digits = String::new();
                while s.peek().is_some_and(char::is_ascii_digit) {
                    digits.push(s.next().unwrap());
                }
                let index = digits
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("invalid MySQL placeholder")?;
                indices.push(index - 1);
                out.push('?');
            }
            _ => {
                native |= ch == '?';
                out.push(ch);
            }
        }
    }
    if indices.len() > 256 || native && !indices.is_empty() {
        return Err("use at most 256 numbered parameters or native ? placeholders".into());
    }
    Ok((out, indices))
}
fn parameter(v: &Value) -> Cell {
    match v {
        Value::Null => Cell::NULL,
        Value::Bool(b) => Cell::Int(*b as i64),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Cell::Int(i)
            } else if let Some(i) = n.as_u64() {
                Cell::UInt(i)
            } else {
                Cell::Double(n.as_f64().unwrap())
            }
        }
        Value::String(s) => Cell::Bytes(s.as_bytes().to_vec()),
        _ => Cell::Bytes(v.to_string().into_bytes()),
    }
}
fn decode(v: Cell, numbers: bool) -> Value {
    match v {
        Cell::NULL => Value::Null,
        Cell::Bytes(b) => json!(String::from_utf8_lossy(&b)),
        Cell::Int(i) if !numbers && i.unsigned_abs() > 9007199254740991 => json!(i.to_string()),
        Cell::UInt(i) if !numbers && i > 9007199254740991 => json!(i.to_string()),
        Cell::Int(i) => json!(i),
        Cell::UInt(i) => json!(i),
        Cell::Float(n) => json!(n),
        Cell::Double(n) => json!(n),
        other => json!(other.as_sql(false).trim_matches('\'')),
    }
}
fn error(e: mysql_async::Error) -> String {
    match e {
        mysql_async::Error::Server(e) => format!("MySQL error {} ({})", e.code, e.state),
        _ => "MySQL connection, parameter or protocol error".into(),
    }
}
pub async fn execute(
    data: &Value,
    sql: &str,
    params: &[Vec<Value>],
    transaction: bool,
    numbers: bool,
) -> Result<Vec<Vec<Value>>, String> {
    let opts = config(data)?;
    let (text, indices) = placeholders(sql)?;
    tokio::time::timeout(Duration::from_secs(120),async{
        let mut conn=Conn::new(opts).await.map_err(error)?;
        let stmt=conn.prep(text).await.map_err(error)?;
        if transaction{conn.query_drop("START TRANSACTION").await.map_err(error)?;}
        let mut output=vec![];
        let mut count=0;
        let mut bytes=0;
        for values in params{
            let bindings=if indices.is_empty(){values.iter().map(parameter).collect::<Vec<_>>()}
                else{
                    let mut remaining=8*1024*1024usize;
                    let mut binds=vec![];
                    for i in &indices{
                        let v=values.get(*i).ok_or("missing MySQL parameter")?;
                        remaining=remaining.checked_sub(v.to_string().len()).ok_or("MySQL parameters exceed 8 MiB")?;
                        binds.push(parameter(v));
                    }
                    binds
                };
            let mut result=conn.exec_iter(&stmt,bindings).await.map_err(error)?;
            let mut rows=vec![];
            if result.columns_ref().is_empty(){rows.push(json!({"success":true,"affectedRows":result.affected_rows(),"insertId":result.last_insert_id()}));}
            while let Some(row)=result.next().await.map_err(error)?{
                let mut v=json!({});
                let columns=row.columns();
                for (column,cell) in columns.iter().zip(row.unwrap()){v[column.name_str().as_ref()]=decode(cell,numbers);}
                count+=1;
                bytes+=v.to_string().len();
                if count>5000||bytes>4*1024*1024{return Err("MySQL output exceeds 5000 rows or 4 MiB".to_string());}
                rows.push(v);
            }
            output.push(rows);
        }
        if transaction{conn.query_drop("COMMIT").await.map_err(error)?;}
        Ok(output)
    }).await.map_err(|_|"MySQL node timed out")?
}
#[test]
fn numbered_bindings_do_not_replace_quoted_text() {
    assert_eq!(
        placeholders("SELECT '$3', $2, $1, $2 /* $4 */").unwrap(),
        ("SELECT '$3', ?, ?, ? /* $4 */".into(), vec![1, 0, 1])
    );
    assert!(placeholders("SELECT ?, $1").is_err());
}
