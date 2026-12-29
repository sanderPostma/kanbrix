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
use sqlx::MySqlPool;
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
    params: Vec<Option<Vec<u8>>>,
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
    tracing::info!(
        "kanbrix-mariadb-bridge listening on postgres://{listen_addr} -> MariaDB"
    );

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

    let mut statements: HashMap<String, PreparedStmt> = HashMap::new();
    let mut portals: HashMap<String, BoundPortal> = HashMap::new();
    let mut out = BytesMut::with_capacity(4096);

    while let Some(msg) = read_frontend_message(&mut stream).await? {
        match msg {
            FrontendMessage::SimpleQuery(query) => {
                run_query_and_write(&pool, &query, &[], &mut out).await;
                write_ready_for_query(&mut out, b'I');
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
                params,
            } => {
                let query = statements
                    .get(&statement)
                    .map(|s| s.query.clone())
                    .unwrap_or_default();
                portals.insert(portal, BoundPortal { query, params });
                write_bind_complete(&mut out);
            }
            FrontendMessage::Describe { kind, name } => {
                if kind == b'S' {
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
                    } else {
                        write_parameter_description(&mut out, &[]);
                    }
                }
                write_no_data(&mut out);
            }
            FrontendMessage::Execute { portal, .. } => {
                if let Some(bound) = portals.get(&portal) {
                    run_query_and_write(&pool, &bound.query, &bound.params, &mut out).await;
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
                write_ready_for_query(&mut out, b'I');
                stream.write_all(&out).await?;
                stream.flush().await?;
                out.clear();
            }
            FrontendMessage::Terminate => break,
        }
    }
    Ok(())
}

async fn run_query_and_write(
    pool: &MySqlPool,
    query: &str,
    params: &[Option<Vec<u8>>],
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
            write_row_description(
                out,
                &[ColumnMeta {
                    name: "exists".into(),
                    type_oid: PG_OID_BOOL,
                }],
            );
            write_data_row(out, &[Some(if valid { "t" } else { "f" }.into())]);
            write_command_complete(out, "SELECT 1");
        }
        BridgeAction::Execute(translated) => {
            match mariadb::execute_translated(pool, &translated, params).await {
                Ok(result) => {
                    if !result.columns.is_empty() {
                        write_row_description(out, &result.columns);
                        for row in &result.rows {
                            write_data_row(out, row);
                        }
                    }
                    write_command_complete(out, &result.command_tag);
                }
                Err(err) => {
                    tracing::warn!("MariaDB query error: {err} | SQL: {}", translated.sql);
                    write_error_response(out, "42000", &err);
                }
            }
        }
    }
}
