//! MariaDB execution layer mapping MariaDB query results back to PostgreSQL wire rows.

use crate::pg_wire::{
    ColumnMeta, PG_OID_BOOL, PG_OID_BYTEA, PG_OID_DATE, PG_OID_FLOAT8, PG_OID_INT4, PG_OID_INT8,
    PG_OID_JSONB, PG_OID_TEXT, PG_OID_TIMESTAMPTZ, PG_OID_UUID,
};
use crate::translator::TranslatedSql;
use sqlx::{Column, MySqlPool, Row, TypeInfo, ValueRef};

#[derive(Debug)]
pub struct QueryResultSet {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<Option<String>>>,
    pub command_tag: String,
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

fn decode_param(raw: &Option<Vec<u8>>) -> Option<String> {
    raw.as_ref()
        .map(|b| String::from_utf8_lossy(b).into_owned())
}

fn bind_ordered<'q>(
    mut q: sqlx::query::Query<'q, sqlx::MySql, sqlx::mysql::MySqlArguments>,
    param_order: &[usize],
    params: &'q [Option<Vec<u8>>],
) -> sqlx::query::Query<'q, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    for &one_based in param_order {
        let val = params.get(one_based.saturating_sub(1)).and_then(decode_param);
        q = q.bind(val);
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

pub async fn execute_translated(
    pool: &MySqlPool,
    translated: &TranslatedSql,
    params: &[Option<Vec<u8>>],
) -> Result<QueryResultSet, String> {
    // Handle UPDATE ... RETURNING via transactional UPDATE + SELECT
    if let Some(plan) = &translated.update_returning {
        let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
        bind_ordered(
            sqlx::query(&plan.update_sql),
            &plan.update_param_order,
            params,
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        let rows = bind_ordered(
            sqlx::query(&plan.select_sql),
            &plan.select_param_order,
            params,
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(rows_to_result(rows, "UPDATE"));
    }

    let upper = translated.sql.trim_start().to_ascii_uppercase();
    let returns_rows = upper.starts_with("SELECT ")
        || upper.starts_with("WITH ")
        || upper.starts_with("SHOW ")
        || upper.contains(" RETURNING ");

    if returns_rows {
        let rows = bind_ordered(
            sqlx::query(&translated.sql),
            &translated.param_order,
            params,
        )
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;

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
        sqlx::query(&translated.sql),
        &translated.param_order,
        params,
    )
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;

    let affected = done.rows_affected();
    let command_tag = if upper.starts_with("INSERT") {
        format!("INSERT 0 {affected}")
    } else if upper.starts_with("UPDATE") {
        format!("UPDATE {affected}")
    } else if upper.starts_with("DELETE") {
        format!("DELETE {affected}")
    } else if upper.starts_with("BEGIN") {
        "BEGIN".to_string()
    } else if upper.starts_with("COMMIT") {
        "COMMIT".to_string()
    } else if upper.starts_with("ROLLBACK") {
        "ROLLBACK".to_string()
    } else {
        "OK".to_string()
    };

    Ok(QueryResultSet {
        columns: Vec::new(),
        rows: Vec::new(),
        command_tag,
    })
}
