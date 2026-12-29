//! MariaDB execution layer mapping MariaDB query results back to PostgreSQL wire rows.

use crate::pg_wire::{
    ColumnMeta, PG_OID_BOOL, PG_OID_BYTEA, PG_OID_DATE, PG_OID_FLOAT4, PG_OID_FLOAT8, PG_OID_INT2,
    PG_OID_INT4, PG_OID_INT8, PG_OID_JSONB, PG_OID_TEXT, PG_OID_TIMESTAMP, PG_OID_TIMESTAMPTZ,
    PG_OID_UUID,
};
use crate::translator::TranslatedSql;
use chrono::{Duration, NaiveDate};
use sqlx::{
    AssertSqlSafe, Column, Executor, MySqlConnection, Row, SqlSafeStr, Statement, TypeInfo,
    ValueRef,
};

#[derive(Debug)]
pub struct QueryResultSet {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<Option<String>>>,
    pub command_tag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeError {
    pub sqlstate: &'static str,
    pub message: String,
}

impl BridgeError {
    pub fn from_sqlx(err: sqlx::Error) -> Self {
        let message = err.to_string();
        let sqlstate = if let Some(db_err) = err.as_database_error() {
            map_mysql_error_to_pg_sqlstate(db_err.code().as_deref(), db_err.message())
        } else {
            "08006"
        };
        Self { sqlstate, message }
    }
}

pub fn map_mysql_error_to_pg_sqlstate(code: Option<&str>, message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    match code.unwrap_or_default() {
        "1062" => "23505",
        "1451" | "1452" => "23503",
        "1048" => "23502",
        "1213" | "40001" => "40P01",
        "1205" => "55P03",
        "4025" => "23514",
        "23000" => {
            if lower.contains("duplicate") {
                "23505"
            } else if lower.contains("foreign key") {
                "23503"
            } else if lower.contains("cannot be null") {
                "23502"
            } else {
                "23000"
            }
        }
        "42S02" => "42P01",
        "42S22" => "42703",
        _ => "42000",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecodedParam {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
}

fn pg_epoch_date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2000, 1, 1).expect("2000-01-01 is a valid date")
}

fn format_uuid_bytes(bytes: &[u8; 16]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(36);
    for (idx, b) in bytes.iter().enumerate() {
        if matches!(idx, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn decode_pg_param(raw: &Option<Vec<u8>>, format: i16, type_oid: i32) -> DecodedParam {
    let Some(bytes) = raw.as_ref() else {
        return DecodedParam::Null;
    };
    if format == 0 {
        return DecodedParam::Text(String::from_utf8_lossy(bytes).into_owned());
    }
    match type_oid {
        PG_OID_UUID if bytes.len() == 16 => {
            let mut arr = [0u8; 16];
            arr.copy_from_slice(bytes);
            DecodedParam::Text(format_uuid_bytes(&arr))
        }
        PG_OID_BOOL if bytes.len() == 1 => DecodedParam::Bool(bytes[0] != 0),
        PG_OID_INT2 if bytes.len() == 2 => {
            DecodedParam::Int(i64::from(i16::from_be_bytes([bytes[0], bytes[1]])))
        }
        PG_OID_INT4 if bytes.len() == 4 => DecodedParam::Int(i64::from(i32::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3],
        ]))),
        PG_OID_INT8 if bytes.len() == 8 => DecodedParam::Int(i64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        PG_OID_FLOAT4 if bytes.len() == 4 => DecodedParam::Float(f64::from(f32::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3],
        ]))),
        PG_OID_FLOAT8 if bytes.len() == 8 => DecodedParam::Float(f64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        PG_OID_TIMESTAMPTZ | PG_OID_TIMESTAMP if bytes.len() == 8 => {
            let micros = i64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            let epoch = pg_epoch_date()
                .and_hms_opt(0, 0, 0)
                .expect("00:00:00 is a valid time");
            let dt = epoch + Duration::microseconds(micros);
            DecodedParam::Text(dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string())
        }
        PG_OID_DATE if bytes.len() == 4 => {
            let days = i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let date = pg_epoch_date() + Duration::days(i64::from(days));
            DecodedParam::Text(date.format("%Y-%m-%d").to_string())
        }
        PG_OID_JSONB if !bytes.is_empty() => {
            let slice = if bytes[0] == 1 { &bytes[1..] } else { &bytes[..] };
            DecodedParam::Text(String::from_utf8_lossy(slice).into_owned())
        }
        PG_OID_BYTEA => DecodedParam::Bytes(bytes.clone()),
        _ => {
            if bytes.len() == 16 && std::str::from_utf8(bytes).is_err() {
                let mut arr = [0u8; 16];
                arr.copy_from_slice(bytes);
                DecodedParam::Text(format_uuid_bytes(&arr))
            } else {
                DecodedParam::Text(String::from_utf8_lossy(bytes).into_owned())
            }
        }
    }
}

fn param_format_at(formats: &[i16], idx: usize) -> i16 {
    if formats.is_empty() {
        0
    } else if formats.len() == 1 {
        formats[0]
    } else {
        formats.get(idx).copied().unwrap_or(0)
    }
}

fn mysql_type_to_pg_oid(col_name: &str, type_name: &str) -> i32 {
    let upper = type_name.to_ascii_uppercase();
    if matches!(upper.as_str(), "CHAR" | "VARCHAR")
        && (col_name == "id" || col_name.ends_with("_id"))
    {
        return PG_OID_UUID;
    }
    match upper.as_str() {
        "BOOLEAN" | "BOOL" | "TINYINT(1)" => PG_OID_BOOL,
        "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "INTEGER" => PG_OID_INT4,
        "BIGINT" => PG_OID_INT8,
        "FLOAT" | "DOUBLE" | "DECIMAL" | "NUMERIC" => PG_OID_FLOAT8,
        "DATE" => PG_OID_DATE,
        "DATETIME" | "TIMESTAMP" => PG_OID_TIMESTAMPTZ,
        "JSON" => PG_OID_JSONB,
        "BLOB" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" | "BINARY" | "VARBINARY" => PG_OID_BYTEA,
        _ => PG_OID_TEXT,
    }
}

fn decode_cell(row: &sqlx::mysql::MySqlRow, idx: usize) -> Option<String> {
    let raw = row.try_get_raw(idx).ok()?;
    if raw.is_null() {
        return None;
    }
    let type_name = raw.type_info().name().to_ascii_uppercase();
    match type_name.as_str() {
        "TINYINT(1)" | "BOOLEAN" | "BOOL" => row
            .try_get::<bool, _>(idx)
            .ok()
            .map(|b| if b { "t".to_string() } else { "f".to_string() }),
        "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "INTEGER" => {
            row.try_get::<i32, _>(idx).ok().map(|v| v.to_string())
        }
        "BIGINT" => row.try_get::<i64, _>(idx).ok().map(|v| v.to_string()),
        "FLOAT" => row.try_get::<f32, _>(idx).ok().map(|v| v.to_string()),
        "DOUBLE" => row.try_get::<f64, _>(idx).ok().map(|v| v.to_string()),
        "DATETIME" | "TIMESTAMP" => row
            .try_get::<chrono::NaiveDateTime, _>(idx)
            .ok()
            .map(|dt| format!("{}+00", dt.format("%Y-%m-%d %H:%M:%S%.6f"))),
        "DATE" => row
            .try_get::<chrono::NaiveDate, _>(idx)
            .ok()
            .map(|d| d.format("%Y-%m-%d").to_string()),
        "JSON" => row
            .try_get::<serde_json::Value, _>(idx)
            .ok()
            .map(|v| v.to_string())
            .or_else(|| row.try_get::<String, _>(idx).ok()),
        _ => row.try_get::<String, _>(idx).ok().or_else(|| {
            row.try_get::<Vec<u8>, _>(idx)
                .ok()
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        }),
    }
}

fn bind_ordered<'q>(
    mut q: sqlx::query::Query<'q, sqlx::MySql, sqlx::mysql::MySqlArguments>,
    param_order: &[usize],
    params: &[Option<Vec<u8>>],
    param_formats: &[i16],
    param_types: &[i32],
) -> sqlx::query::Query<'q, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    for &one_based in param_order {
        let idx = one_based.saturating_sub(1);
        let raw = params.get(idx).cloned().flatten();
        let format = param_format_at(param_formats, idx);
        let oid = param_types.get(idx).copied().unwrap_or(0);
        q = match decode_pg_param(&raw, format, oid) {
            DecodedParam::Null => q.bind(Option::<String>::None),
            DecodedParam::Bool(v) => q.bind(v),
            DecodedParam::Int(v) => q.bind(v),
            DecodedParam::Float(v) => q.bind(v),
            DecodedParam::Text(v) => q.bind(v),
            DecodedParam::Bytes(v) => q.bind(v),
        };
    }
    q
}

fn rows_to_result(rows: Vec<sqlx::mysql::MySqlRow>, verb: &str) -> QueryResultSet {
    let columns = rows
        .first()
        .map(|row| {
            row.columns()
                .iter()
                .map(|col| ColumnMeta {
                    name: col.name().to_string(),
                    type_oid: mysql_type_to_pg_oid(col.name(), col.type_info().name()),
                })
                .collect()
        })
        .unwrap_or_default();

    let decoded_rows: Vec<Vec<Option<String>>> = rows
        .iter()
        .map(|row| (0..row.len()).map(|i| decode_cell(row, i)).collect())
        .collect();

    let count = decoded_rows.len();
    QueryResultSet {
        columns,
        rows: decoded_rows,
        command_tag: format!("{verb} {count}"),
    }
}

pub async fn describe_columns(
    conn: &mut MySqlConnection,
    translated: &TranslatedSql,
) -> Option<Vec<ColumnMeta>> {
    let sql = if let Some(plan) = &translated.update_returning {
        &plan.select_sql
    } else {
        let upper = translated.sql.trim_start().to_ascii_uppercase();
        if !(upper.starts_with("SELECT ")
            || upper.starts_with("WITH ")
            || upper.starts_with("SHOW "))
        {
            return None;
        }
        &translated.sql
    };

    let stmt = conn
        .prepare(AssertSqlSafe(sql.clone()).into_sql_str())
        .await
        .ok()?;
    let cols: Vec<ColumnMeta> = stmt
        .columns()
        .iter()
        .map(|col| ColumnMeta {
            name: col.name().to_string(),
            type_oid: mysql_type_to_pg_oid(col.name(), col.type_info().name()),
        })
        .collect();
    if cols.is_empty() {
        None
    } else {
        Some(cols)
    }
}

pub async fn execute_translated(
    conn: &mut MySqlConnection,
    in_tx: bool,
    translated: &TranslatedSql,
    params: &[Option<Vec<u8>>],
    param_formats: &[i16],
    param_types: &[i32],
) -> Result<QueryResultSet, BridgeError> {
    // Handle UPDATE ... RETURNING via UPDATE + SELECT on the same pinned connection.
    if let Some(plan) = &translated.update_returning {
        let started_local_tx = !in_tx;
        if started_local_tx {
            sqlx::query("BEGIN")
                .execute(&mut *conn)
                .await
                .map_err(BridgeError::from_sqlx)?;
        }

        let update_res = bind_ordered(
            sqlx::query(AssertSqlSafe(plan.update_sql.clone())),
            &plan.update_param_order,
            params,
            param_formats,
            param_types,
        )
        .execute(&mut *conn)
        .await;
        if let Err(err) = update_res {
            if started_local_tx {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            }
            return Err(BridgeError::from_sqlx(err));
        }

        let select_res = bind_ordered(
            sqlx::query(AssertSqlSafe(plan.select_sql.clone())),
            &plan.select_param_order,
            params,
            param_formats,
            param_types,
        )
        .fetch_all(&mut *conn)
        .await;
        let rows = match select_res {
            Ok(rows) => rows,
            Err(err) => {
                if started_local_tx {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                }
                return Err(BridgeError::from_sqlx(err));
            }
        };

        if started_local_tx {
            sqlx::query("COMMIT")
                .execute(&mut *conn)
                .await
                .map_err(BridgeError::from_sqlx)?;
        }
        return Ok(rows_to_result(rows, "UPDATE"));
    }

    let upper = translated.sql.trim_start().to_ascii_uppercase();
    let returns_rows = upper.starts_with("SELECT ")
        || upper.starts_with("WITH ")
        || upper.starts_with("SHOW ")
        || upper.contains(" RETURNING ");

    if returns_rows {
        let rows = bind_ordered(
            sqlx::query(AssertSqlSafe(translated.sql.clone())),
            &translated.param_order,
            params,
            param_formats,
            param_types,
        )
        .fetch_all(&mut *conn)
        .await
        .map_err(BridgeError::from_sqlx)?;

        let verb = if upper.starts_with("INSERT") {
            "INSERT 0"
        } else if upper.starts_with("DELETE") {
            "DELETE"
        } else {
            "SELECT"
        };
        return Ok(rows_to_result(rows, verb));
    }

    let done = bind_ordered(
        sqlx::query(AssertSqlSafe(translated.sql.clone())),
        &translated.param_order,
        params,
        param_formats,
        param_types,
    )
    .execute(&mut *conn)
    .await
    .map_err(BridgeError::from_sqlx)?;

    let affected = done.rows_affected();
    let command_tag = if upper.starts_with("INSERT") {
        format!("INSERT 0 {affected}")
    } else if upper.starts_with("UPDATE") {
        format!("UPDATE {affected}")
    } else if upper.starts_with("DELETE") {
        format!("DELETE {affected}")
    } else if upper.starts_with("BEGIN") || upper.starts_with("START TRANSACTION") {
        "BEGIN".to_string()
    } else if upper.starts_with("COMMIT") {
        "COMMIT".to_string()
    } else if upper.starts_with("ROLLBACK") {
        "ROLLBACK".to_string()
    } else if upper.starts_with("SAVEPOINT") {
        "SAVEPOINT".to_string()
    } else if upper.starts_with("RELEASE") {
        "RELEASE".to_string()
    } else {
        "OK".to_string()
    };

    Ok(QueryResultSet {
        columns: Vec::new(),
        rows: Vec::new(),
        command_tag,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_binary_pg_params() {
        let uuid_bytes = [
            0x55, 0x0e, 0x84, 0x00, 0xe2, 0x9b, 0x41, 0xd4, 0xa7, 0x16, 0x44, 0x66, 0x55, 0x44,
            0x00, 0x00,
        ];
        assert_eq!(
            decode_pg_param(&Some(uuid_bytes.to_vec()), 1, PG_OID_UUID),
            DecodedParam::Text("550e8400-e29b-41d4-a716-446655440000".into())
        );
        assert_eq!(
            decode_pg_param(&Some(42i32.to_be_bytes().to_vec()), 1, PG_OID_INT4),
            DecodedParam::Int(42)
        );
        assert_eq!(
            decode_pg_param(&Some(vec![1]), 1, PG_OID_BOOL),
            DecodedParam::Bool(true)
        );
        assert_eq!(
            decode_pg_param(&Some(b"\x01{\"a\":1}".to_vec()), 1, PG_OID_JSONB),
            DecodedParam::Text("{\"a\":1}".into())
        );
        assert_eq!(
            decode_pg_param(&Some(0i64.to_be_bytes().to_vec()), 1, PG_OID_TIMESTAMPTZ),
            DecodedParam::Text("2000-01-01 00:00:00.000000".into())
        );
    }

    #[test]
    fn maps_mysql_errors_to_pg_sqlstates() {
        assert_eq!(
            map_mysql_error_to_pg_sqlstate(Some("1062"), "Duplicate entry"),
            "23505"
        );
        assert_eq!(
            map_mysql_error_to_pg_sqlstate(Some("1452"), "Cannot add foreign key"),
            "23503"
        );
        assert_eq!(
            map_mysql_error_to_pg_sqlstate(Some("1213"), "Deadlock found"),
            "40P01"
        );
    }
}
