//! Database backend detection and PostgreSQL-to-MariaDB SQL compatibility translator.
//!
//! Kanbrix uses PostgreSQL natively via `sqlx::PgPool`. For operators standardized on
//! MariaDB 10.11+ / 11.x, Kanbrix ships a standalone PostgreSQL-v3-to-MariaDB
//! compatibility bridge (`apps/mariadb-bridge`) and a complete MariaDB schema
//! (`deploy/mariadb/schema.sql`).
//!
//! Configure MariaDB mode with:
//! - `DATABASE_URL=mariadb://user:pass@host:3306/kanbrix` (or `mysql://...`)
//! - `MARIADB_BRIDGE_URL=postgres://kanbrix:kanbrix@127.0.0.1:5433/kanbrix`
//! - or `DB_BACKEND=mariadb`

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseBackend {
    Postgres,
    MariaDb,
}

impl DatabaseBackend {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "postgres" | "postgresql" | "pg" => Some(Self::Postgres),
            "mariadb" | "mysql" | "mariadb-bridge" => Some(Self::MariaDb),
            _ => None,
        }
    }

    pub fn from_url(url: &str) -> Self {
        let lower = url.trim().to_ascii_lowercase();
        if lower.starts_with("mariadb://") || lower.starts_with("mysql://") {
            Self::MariaDb
        } else {
            Self::Postgres
        }
    }

    pub fn detect(explicit_backend: Option<&str>, database_url: &str) -> Self {
        explicit_backend
            .and_then(Self::parse)
            .unwrap_or_else(|| Self::from_url(database_url))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgresql",
            Self::MariaDb => "mariadb-bridge",
        }
    }
}

/// Resolves the active backend and the PostgreSQL-wire connection URL passed to `PgPool`.
///
/// When `DatabaseBackend::MariaDb` is selected, `PgPool` connects through the
/// `kanbrix-mariadb-bridge` compatibility proxy configured via `MARIADB_BRIDGE_URL`.
pub fn resolve_pool_url(
    explicit_backend: Option<&str>,
    database_url: &str,
    mariadb_bridge_url: Option<&str>,
) -> Result<(DatabaseBackend, String), String> {
    let backend = DatabaseBackend::detect(explicit_backend, database_url);
    match backend {
        DatabaseBackend::Postgres => Ok((backend, database_url.to_string())),
        DatabaseBackend::MariaDb => {
            let trimmed_url = mariadb_bridge_url.map(str::trim).unwrap_or("");
            if !trimmed_url.is_empty() {
                Ok((backend, trimmed_url.to_string()))
            } else if database_url.starts_with("postgres://")
                || database_url.starts_with("postgresql://")
            {
                Ok((backend, database_url.to_string()))
            } else {
                Err(
                    "MariaDB backend selected via DATABASE_URL/DB_BACKEND, but MARIADB_BRIDGE_URL is not set. \
                     Start kanbrix-mariadb-bridge pointing at your MariaDB server and set \
                     MARIADB_BRIDGE_URL=postgres://kanbrix:kanbrix@127.0.0.1:5433/kanbrix \
                     (see docs/MARIADB.md)."
                        .to_string(),
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedQuery {
    pub sql: String,
    /// 1-based PostgreSQL parameter indices in the exact order each `?` appears.
    pub param_order: Vec<usize>,
    /// True when the query is an `UPDATE ... RETURNING` statement (MariaDB supports
    /// `INSERT/DELETE ... RETURNING` natively since 10.5, while `UPDATE ... RETURNING`
    /// is rewritten by the bridge inside a transaction).
    pub is_update_returning: bool,
}

/// Translates a PostgreSQL SQL statement into MariaDB 10.11+ compatible SQL while
/// preserving string literals and comments.
pub fn translate_pg_to_mariadb(input: &str) -> TranslatedQuery {
    let mut out = String::with_capacity(input.len() + 16);
    let mut param_order = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let ch = bytes[i];

        // Single-quoted string literal ('...' with '' escapes)
        if ch == b'\'' {
            out.push('\'');
            i += 1;
            while i < len {
                let c = bytes[i];
                out.push(c as char);
                i += 1;
                if c == b'\'' {
                    if i < len && bytes[i] == b'\'' {
                        out.push('\'');
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            continue;
        }

        // Line comment (-- ...\n)
        if ch == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            while i < len && bytes[i] != b'\n' {
                out.push(bytes[i] as char);
                i += 1;
            }
            continue;
        }

        // Block comment (/* ... */)
        if ch == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            out.push_str("/*");
            i += 2;
            while i < len {
                if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    out.push_str("*/");
                    i += 2;
                    break;
                }
                out.push(bytes[i] as char);
                i += 1;
            }
            continue;
        }

        // Double-quoted identifier -> MariaDB backtick identifier
        if ch == b'"' {
            out.push('`');
            i += 1;
            while i < len {
                let c = bytes[i];
                i += 1;
                if c == b'"' {
                    if i < len && bytes[i] == b'"' {
                        out.push_str("``");
                        i += 1;
                    } else {
                        out.push('`');
                        break;
                    }
                } else {
                    out.push(c as char);
                }
            }
            continue;
        }

        // Positional parameter ($1, $2, ...) -> ?
        if ch == b'$' && i + 1 < len && bytes[i + 1].is_ascii_digit() {
            let start = i + 1;
            let mut end = start;
            while end < len && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if let Ok(idx) = input[start..end].parse::<usize>() {
                param_order.push(idx);
                out.push('?');
                i = end;
                continue;
            }
        }

        // PostgreSQL ::type cast -> strip cast suffix (including array brackets [])
        if ch == b':' && i + 1 < len && bytes[i + 1] == b':' {
            i += 2;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            // Handle optional "double precision" or "timestamp with time zone" or "[]"
            if i + 1 < len && bytes[i] == b'[' && bytes[i + 1] == b']' {
                i += 2;
            }
            continue;
        }

        // Copy UTF-8 character safely
        let rest = &input[i..];
        if let Some(c) = rest.chars().next() {
            out.push(c);
            i += c.len_utf8();
        } else {
            break;
        }
    }

    let mut sql = replace_word_ci(&out, "ILIKE", "LIKE");
    sql = replace_phrase_ci(&sql, "FOR KEY SHARE", "LOCK IN SHARE MODE");
    sql = replace_phrase_ci(&sql, "FOR SHARE", "LOCK IN SHARE MODE");
    sql = replace_phrase_ci(&sql, "NULLS LAST", "");
    sql = replace_phrase_ci(&sql, "NULLS FIRST", "");
    sql = replace_phrase_ci(&sql, "gen_random_uuid()", "UUID()");
    sql = replace_phrase_ci(&sql, "uuid_generate_v4()", "UUID()");
    sql = replace_phrase_ci(&sql, "NOW()", "UTC_TIMESTAMP(6)");
    sql = rewrite_on_conflict(&sql);

    let upper = sql.trim_start().to_ascii_uppercase();
    let is_update_returning = upper.starts_with("UPDATE ") && contains_word_ci(&sql, "RETURNING");

    TranslatedQuery {
        sql: sql.trim().to_string(),
        param_order,
        is_update_returning,
    }
}

fn contains_word_ci(haystack: &str, word: &str) -> bool {
    let h = haystack.to_ascii_uppercase();
    let w = word.to_ascii_uppercase();
    let bytes = h.as_bytes();
    let mut start = 0;
    while let Some(pos) = h[start..].find(&w) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let after = abs + w.len();
        let after_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + w.len();
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn replace_word_ci(input: &str, target: &str, replacement: &str) -> String {
    let upper = input.to_ascii_uppercase();
    let needle = target.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut result = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut in_single_quote = false;

    while i < input.len() {
        let b = bytes[i];
        if b == b'\'' {
            in_single_quote = !in_single_quote;
            result.push('\'');
            i += 1;
            continue;
        }
        if !in_single_quote && upper[i..].starts_with(&needle) {
            let before_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let after = i + needle.len();
            let after_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
            if before_ok && after_ok {
                result.push_str(replacement);
                i = after;
                continue;
            }
        }
        if let Some(c) = input[i..].chars().next() {
            result.push(c);
            i += c.len_utf8();
        } else {
            break;
        }
    }
    result
}

fn replace_phrase_ci(input: &str, phrase: &str, replacement: &str) -> String {
    let upper = input.to_ascii_uppercase();
    let needle = phrase.to_ascii_uppercase();
    let mut result = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut in_single_quote = false;

    while i < input.len() {
        if input.as_bytes()[i] == b'\'' {
            in_single_quote = !in_single_quote;
            result.push('\'');
            i += 1;
            continue;
        }
        if !in_single_quote && upper[i..].starts_with(&needle) {
            result.push_str(replacement);
            i += needle.len();
            continue;
        }
        if let Some(c) = input[i..].chars().next() {
            result.push(c);
            i += c.len_utf8();
        } else {
            break;
        }
    }
    result
}

fn rewrite_on_conflict(input: &str) -> String {
    let upper = input.to_ascii_uppercase();
    if let Some(pos) = upper.find("ON CONFLICT") {
        let tail_upper = &upper[pos..];
        if let Some(do_nothing_rel) = tail_upper.find("DO NOTHING") {
            let mut sql = String::with_capacity(input.len() + 8);
            let before = input[..pos].trim_end();
            let after = &input[pos + do_nothing_rel + "DO NOTHING".len()..];
            if before.to_ascii_uppercase().starts_with("INSERT INTO") {
                sql.push_str("INSERT IGNORE INTO");
                sql.push_str(&before["INSERT INTO".len()..]);
            } else {
                sql.push_str(before);
            }
            sql.push_str(after);
            return sql;
        }
        if let Some(do_update_rel) = tail_upper.find("DO UPDATE SET") {
            let before = input[..pos].trim_end();
            let after_set = &input[pos + do_update_rel + "DO UPDATE SET".len()..];
            let rewritten_tail = rewrite_excluded_refs(after_set);
            return format!("{before} ON DUPLICATE KEY UPDATE{rewritten_tail}");
        }
    }
    input.to_string()
}

fn rewrite_excluded_refs(input: &str) -> String {
    let upper = input.to_ascii_uppercase();
    let mut result = String::with_capacity(input.len() + 16);
    let mut i = 0usize;
    while i < input.len() {
        if upper[i..].starts_with("EXCLUDED.") {
            let col_start = i + "EXCLUDED.".len();
            let mut col_end = col_start;
            while col_end < input.len() && is_ident_byte(input.as_bytes()[col_end]) {
                col_end += 1;
            }
            if col_end > col_start {
                result.push_str("VALUES(");
                result.push_str(&input[col_start..col_end]);
                result.push(')');
                i = col_end;
                continue;
            }
        }
        if let Some(c) = input[i..].chars().next() {
            result.push(c);
            i += c.len_utf8();
        } else {
            break;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_detection_handles_schemes_and_overrides() {
        assert_eq!(
            DatabaseBackend::detect(None, "postgres://user:pass@localhost:5432/kanbrix"),
            DatabaseBackend::Postgres
        );
        assert_eq!(
            DatabaseBackend::detect(None, "mariadb://user:pass@localhost:3306/kanbrix"),
            DatabaseBackend::MariaDb
        );
        assert_eq!(
            DatabaseBackend::detect(None, "mysql://user:pass@localhost:3306/kanbrix"),
            DatabaseBackend::MariaDb
        );
        assert_eq!(
            DatabaseBackend::detect(Some("mariadb"), "postgres://127.0.0.1:5433/kanbrix"),
            DatabaseBackend::MariaDb
        );
    }

    #[test]
    fn resolve_pool_url_uses_bridge_for_mariadb() {
        let (backend, url) = resolve_pool_url(
            None,
            "mariadb://kanbrix:secret@127.0.0.1:3306/kanbrix",
            Some("postgres://kanbrix:kanbrix@127.0.0.1:5433/kanbrix"),
        )
        .unwrap();
        assert_eq!(backend, DatabaseBackend::MariaDb);
        assert_eq!(url, "postgres://kanbrix:kanbrix@127.0.0.1:5433/kanbrix");

        let err = resolve_pool_url(
            None,
            "mariadb://kanbrix:secret@127.0.0.1:3306/kanbrix",
            None,
        )
        .unwrap_err();
        assert!(err.contains("MARIADB_BRIDGE_URL"));
    }

    #[test]
    fn translates_positional_params_casts_and_ilike() {
        let q = translate_pg_to_mariadb(
            "SELECT id FROM issues WHERE project_id = $1 AND title ILIKE $2 AND meta = $1::jsonb AND note = '$3 is literal'",
        );
        assert_eq!(
            q.sql,
            "SELECT id FROM issues WHERE project_id = ? AND title LIKE ? AND meta = ? AND note = '$3 is literal'"
        );
        assert_eq!(q.param_order, vec![1, 2, 1]);
        assert!(!q.is_update_returning);
    }

    #[test]
    fn translates_on_conflict_and_detects_update_returning() {
        let ignore = translate_pg_to_mariadb(
            "INSERT INTO project_labels (project_id, label_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        );
        assert_eq!(
            ignore.sql,
            "INSERT IGNORE INTO project_labels (project_id, label_id) VALUES (?, ?)"
        );

        let upsert = translate_pg_to_mariadb(
            "INSERT INTO labels (workspace_id, name, color) VALUES ($1, $2, $3) ON CONFLICT (workspace_id, name) DO UPDATE SET color = EXCLUDED.color",
        );
        assert_eq!(
            upsert.sql,
            "INSERT INTO labels (workspace_id, name, color) VALUES (?, ?, ?) ON DUPLICATE KEY UPDATE color = VALUES(color)"
        );

        let update_ret = translate_pg_to_mariadb(
            "UPDATE projects SET issue_counter = issue_counter + 1, updated_at = NOW() WHERE id = $1 RETURNING issue_counter",
        );
        assert!(update_ret.is_update_returning);
        assert!(update_ret.sql.contains("UTC_TIMESTAMP(6)"));
    }
}
