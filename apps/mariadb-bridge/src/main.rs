mod mariadb;
mod pg_wire;
mod translator;

use bytes::BytesMut;
use pg_wire::{
    handle_startup, read_frontend_message, write_bind_complete, write_close_complete,
    write_command_complete, write_data_row, write_error_response, write_no_data,
    write_parameter_description, write_parse_complete, write_ready_for_query,
    write_row_description, ColumnMeta, FrontendMessage, PG_OID_BOOL, PG_OID_TEXT,
};
use sqlx::mysql::MySqlPoolOptions;
use sqlx::pool::PoolConnection;
use sqlx::{MySql, MySqlPool};
use std::collections::HashMap;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use translator::{classify_and_translate, BridgeAction};

struct PreparedStmt {
    query: String,
    param_types: Vec<i32>,
}

struct BoundPortal {
    query: String,
    param_types: Vec<i32>,
    param_formats: Vec<i16>,
    params: Vec<Option<Vec<u8>>>,
    described: bool,
}

struct SessionState {
    pool: MySqlPool,
    tx_conn: Option<PoolConnection<MySql>>,
    tx_status: u8,
}

impl SessionState {
    fn new(pool: MySqlPool) -> Self {
        Self {
            pool,
            tx_conn: None,
            tx_status: b'I',
        }
    }

    async fn cleanup(&mut self) {
        if let Some(mut conn) = self.tx_conn.take() {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
        }
        self.tx_status = b'I';
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "kanbrix_mariadb_bridge=info".into()),
        )
        .init();

    let listen_addr =
        std::env::var("BRIDGE_LISTEN_ADDR").unwrap_or_else(|_| "127.0.0.1:5433".to_string());
    let mariadb_url = std::env::var("MARIADB_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .unwrap_or_else(|_| "mysql://kanbrix:kanbrixpassword@127.0.0.1:3306/kanbrix".to_string())
        .replacen("mariadb://", "mysql://", 1);

    let max_conns: u32 = std::env::var("MARIADB_MAX_CONNECTIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);

    tracing::info!("Connecting to MariaDB backend...");
    let pool = MySqlPoolOptions::new()
        .max_connections(max_conns)
        .connect(&mariadb_url)
        .await?;

    let listener = TcpListener::bind(&listen_addr).await?;
    tracing::info!("kanbrix-mariadb-bridge listening on postgres://{listen_addr} -> MariaDB");

    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (socket, peer) = accepted?;
                let pool = pool.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_connection(socket, pool).await {
                        tracing::debug!("client {peer} disconnected: {err}");
                    }
                });
            }
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("Shutting down kanbrix-mariadb-bridge");
                break;
            }
        }
    }

    Ok(())
}

async fn handle_connection(mut stream: TcpStream, pool: MySqlPool) -> std::io::Result<()> {
    if !handle_startup(&mut stream).await? {
        return Ok(());
    }

    let mut session = SessionState::new(pool);
    let mut statements: HashMap<String, PreparedStmt> = HashMap::new();
    let mut portals: HashMap<String, BoundPortal> = HashMap::new();
    let mut out = BytesMut::with_capacity(4096);

    while let Some(msg) = read_frontend_message(&mut stream).await? {
        match msg {
            FrontendMessage::SimpleQuery(query) => {
                run_query_and_write(&mut session, &query, &[], &[], &[], true, &mut out).await;
                write_ready_for_query(&mut out, session.tx_status);
                stream.write_all(&out).await?;
                stream.flush().await?;
                out.clear();
            }
            FrontendMessage::Parse {
                statement,
                query,
                param_types,
            } => {
                statements.insert(statement, PreparedStmt { query, param_types });
                write_parse_complete(&mut out);
            }
            FrontendMessage::Bind {
                portal,
                statement,
                param_formats,
                params,
            } => {
                let (query, param_types) = statements
                    .get(&statement)
                    .map(|s| (s.query.clone(), s.param_types.clone()))
                    .unwrap_or_default();
                portals.insert(
                    portal,
                    BoundPortal {
                        query,
                        param_types,
                        param_formats,
                        params,
                        described: false,
                    },
                );
                write_bind_complete(&mut out);
            }
            FrontendMessage::Describe { kind, name } => {
                let query = if kind == b'S' {
                    if let Some(stmt) = statements.get(&name) {
                        let oids = if stmt.param_types.is_empty() {
                            let max_param = translator::translate_sql(&stmt.query)
                                .param_order
                                .into_iter()
                                .max()
                                .unwrap_or(0);
                            vec![PG_OID_TEXT; max_param]
                        } else {
                            stmt.param_types.clone()
                        };
                        write_parameter_description(&mut out, &oids);
                        Some(stmt.query.clone())
                    } else {
                        write_parameter_description(&mut out, &[]);
                        None
                    }
                } else if let Some(portal) = portals.get_mut(&name) {
                    portal.described = true;
                    Some(portal.query.clone())
                } else {
                    None
                };

                describe_query(&mut session, query.as_deref(), &mut out).await;
            }
            FrontendMessage::Execute { portal, .. } => {
                if let Some(bound) = portals.get(&portal) {
                    run_query_and_write(
                        &mut session,
                        &bound.query,
                        &bound.params,
                        &bound.param_formats,
                        &bound.param_types,
                        !bound.described,
                        &mut out,
                    )
                    .await;
                } else {
                    write_command_complete(&mut out, "OK");
                }
            }
            FrontendMessage::Close { kind, name } => {
                if kind == b'S' {
                    statements.remove(&name);
                } else {
                    portals.remove(&name);
                }
                write_close_complete(&mut out);
            }
            FrontendMessage::Flush => {
                stream.write_all(&out).await?;
                stream.flush().await?;
                out.clear();
            }
            FrontendMessage::Sync => {
                write_ready_for_query(&mut out, session.tx_status);
                stream.write_all(&out).await?;
                stream.flush().await?;
                out.clear();
            }
            FrontendMessage::Terminate => break,
        }
    }

    session.cleanup().await;
    Ok(())
}

async fn describe_query(session: &mut SessionState, query: Option<&str>, out: &mut BytesMut) {
    let Some(query) = query else {
        write_no_data(out);
        return;
    };
    match classify_and_translate(query) {
        BridgeAction::CatalogTimezoneCheck { .. } => {
            write_row_description(
                out,
                &[ColumnMeta {
                    name: "exists".into(),
                    type_oid: PG_OID_BOOL,
                }],
            );
        }
        BridgeAction::Execute(translated) => {
            let cols = if let Some(conn) = session.tx_conn.as_mut() {
                mariadb::describe_columns(conn, &translated).await
            } else if let Ok(mut conn) = session.pool.acquire().await {
                mariadb::describe_columns(&mut conn, &translated).await
            } else {
                None
            };
            if let Some(cols) = cols {
                write_row_description(out, &cols);
            } else {
                write_no_data(out);
            }
        }
        BridgeAction::Noop { .. } => write_no_data(out),
    }
}

fn is_begin_sql(upper: &str) -> bool {
    upper == "BEGIN"
        || upper.starts_with("BEGIN ")
        || upper == "START TRANSACTION"
        || upper.starts_with("START TRANSACTION ")
}

fn is_commit_sql(upper: &str) -> bool {
    upper == "COMMIT" || upper.starts_with("COMMIT ")
}

fn is_top_level_rollback_sql(upper: &str) -> bool {
    (upper == "ROLLBACK" || upper.starts_with("ROLLBACK "))
        && !upper.starts_with("ROLLBACK TO")
        && !upper.starts_with("ROLLBACK WORK TO")
        && !upper.starts_with("ROLLBACK TRANSACTION TO")
}

async fn run_query_and_write(
    session: &mut SessionState,
    query: &str,
    params: &[Option<Vec<u8>>],
    param_formats: &[i16],
    param_types: &[i32],
    emit_row_description: bool,
    out: &mut BytesMut,
) {
    match classify_and_translate(query) {
        BridgeAction::Noop { command_tag } => {
            write_command_complete(out, command_tag);
        }
        BridgeAction::CatalogTimezoneCheck { tz_param_index } => {
            let tz = tz_param_index
                .and_then(|idx| params.get(idx.saturating_sub(1)))
                .and_then(|v| v.as_ref())
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_else(|| "UTC".to_string());
            let valid = !tz.trim().is_empty() && tz.len() <= 64 && !tz.contains(';');
            if emit_row_description {
                write_row_description(
                    out,
                    &[ColumnMeta {
                        name: "exists".into(),
                        type_oid: PG_OID_BOOL,
                    }],
                );
            }
            write_data_row(out, &[Some(if valid { "t" } else { "f" }.into())]);
            write_command_complete(out, "SELECT 1");
        }
        BridgeAction::Execute(translated) => {
            let upper = translated.sql.trim_start().to_ascii_uppercase();

            if is_begin_sql(&upper) {
                if session.tx_conn.is_none() {
                    match session.pool.acquire().await {
                        Ok(conn) => session.tx_conn = Some(conn),
                        Err(err) => {
                            let berr = mariadb::BridgeError::from_sqlx(err);
                            write_error_response(out, berr.sqlstate, &berr.message);
                            return;
                        }
                    }
                }
                let conn = session.tx_conn.as_mut().expect("tx_conn initialized");
                match mariadb::execute_translated(
                    conn,
                    false,
                    &translated,
                    params,
                    param_formats,
                    param_types,
                )
                .await
                {
                    Ok(result) => {
                        session.tx_status = b'T';
                        write_command_complete(out, &result.command_tag);
                    }
                    Err(err) => {
                        session.tx_conn = None;
                        session.tx_status = b'I';
                        write_error_response(out, err.sqlstate, &err.message);
                    }
                }
                return;
            }

            if is_commit_sql(&upper) || is_top_level_rollback_sql(&upper) {
                let Some(mut conn) = session.tx_conn.take() else {
                    session.tx_status = b'I';
                    let tag = if is_commit_sql(&upper) {
                        "COMMIT"
                    } else {
                        "ROLLBACK"
                    };
                    write_command_complete(out, tag);
                    return;
                };
                match mariadb::execute_translated(
                    &mut conn,
                    true,
                    &translated,
                    params,
                    param_formats,
                    param_types,
                )
                .await
                {
                    Ok(result) => {
                        session.tx_status = b'I';
                        write_command_complete(out, &result.command_tag);
                    }
                    Err(err) => {
                        let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                        session.tx_status = b'I';
                        write_error_response(out, err.sqlstate, &err.message);
                    }
                }
                return;
            }

            let exec_result = if let Some(conn) = session.tx_conn.as_mut() {
                mariadb::execute_translated(
                    conn,
                    true,
                    &translated,
                    params,
                    param_formats,
                    param_types,
                )
                .await
            } else {
                match session.pool.acquire().await {
                    Ok(mut conn) => {
                        mariadb::execute_translated(
                            &mut conn,
                            false,
                            &translated,
                            params,
                            param_formats,
                            param_types,
                        )
                        .await
                    }
                    Err(err) => Err(mariadb::BridgeError::from_sqlx(err)),
                }
            };

            match exec_result {
                Ok(result) => {
                    if !result.columns.is_empty() {
                        if emit_row_description {
                            write_row_description(out, &result.columns);
                        }
                        for row in &result.rows {
                            write_data_row(out, row);
                        }
                    }
                    write_command_complete(out, &result.command_tag);
                }
                Err(err) => {
                    if session.tx_conn.is_some() {
                        session.tx_status = b'E';
                    }
                    tracing::warn!(
                        "MariaDB query error ({}): {} | SQL: {}",
                        err.sqlstate,
                        err.message,
                        translated.sql
                    );
                    write_error_response(out, err.sqlstate, &err.message);
                }
            }
        }
    }
}
