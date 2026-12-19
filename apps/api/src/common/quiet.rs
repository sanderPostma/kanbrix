//! Quiet transactions: the writes of an import run queue nothing for webhooks, automations or
//! notifications.
//!
//! The functions that queue those (see `20261219110000_quiet_imports.sql`) return at once while
//! the setting `kanbrix.import` is `on`. It is set with `set_config(.., true)`, which is
//! `SET LOCAL`: it ends with the transaction, however that ends, and so cannot reach the next user
//! of a pooled connection. Everything else that follows an issue change (its history, the live
//! update of open boards) is not affected.

use sqlx::{PgPool, Postgres, Transaction};

/// How a transaction that writes issues and what hangs on them is begun.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writes {
    /// As every request of a person does: events are queued.
    Normal,
    /// As the transactions of an import run do: nothing is queued.
    Quiet,
}

impl Writes {
    pub async fn begin(self, pool: &PgPool) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
        match self {
            Writes::Normal => pool.begin().await,
            Writes::Quiet => begin(pool).await,
        }
    }
}

/// Begins a transaction that is quiet until it ends. Every transaction of an import run that
/// writes issues, sprints, comments or files goes through this.
pub async fn begin(pool: &PgPool) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT set_config('kanbrix.import', 'on', true)")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
