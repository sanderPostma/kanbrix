//! PostgreSQL-to-MariaDB SQL dialect translator for `kanbrix-mariadb-bridge`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeAction {
    /// Handle directly in the bridge without hitting MariaDB (e.g., `SET`, `LISTEN`, `DEALLOCATE`).
    Noop { command_tag: &'static str },
    /// Return a synthetic single-column boolean/text result for PostgreSQL catalog probes.
    CatalogTimezoneCheck { tz_param_index: Option<usize> },
    /// Execute a standard translated SQL query on MariaDB.
    Execute(TranslatedSql),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedSql {
    pub sql: String,
    /// 1-based PostgreSQL parameter indices matching each `?` in `sql`.
    pub param_order: Vec<usize>,
    /// True if the original statement was `UPDATE ... RETURNING ...`.
    pub update_returning: Option<UpdateReturningPlan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReturningPlan {
    pub update_sql: String,
    pub select_sql: String,
    pub update_param_order: Vec<usize>,
    pub select_param_order: Vec<usize>,
}

pub fn classify_and_translate(input: &str) -> BridgeAction {
    let trimmed = input.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return BridgeAction::Noop {
            command_tag: "EMPTY",
        };
    }

    let upper = trimmed.to_ascii_uppercase();

    // Session/protocol statements emitted by sqlx::PgPool and PgListener
    if upper.starts_with("SET ") || upper.starts_with("RESET ") {
        return BridgeAction::Noop { command_tag: "SET" };
    }
    if upper.starts_with("LISTEN ") {
        return BridgeAction::Noop {
            command_tag: "LISTEN",
        };
    }
    if upper.starts_with("UNLISTEN ") {
        return BridgeAction::Noop {
            command_tag: "UNLISTEN",
        };
    }
    if upper.starts_with("DEALLOCATE") {
        return BridgeAction::Noop {
            command_tag: "DEALLOCATE",
        };
    }
    if upper.starts_with("DISCARD ") {
        return BridgeAction::Noop {
            command_tag: "DISCARD ALL",
        };
    }
    if upper.contains("PG_NOTIFY(") {
        return BridgeAction::Noop {
            command_tag: "SELECT 1",
        };
    }

    // Timezone validation query used by workspaces/configuration.rs:
    // SELECT EXISTS(SELECT 1 FROM pg_timezone_names WHERE name=$1)
    if upper.contains("PG_TIMEZONE_NAMES") {
        let translated = translate_sql(trimmed);
        return BridgeAction::CatalogTimezoneCheck {
            tz_param_index: translated.param_order.first().copied(),
        };
    }

    BridgeAction::Execute(translate_sql(trimmed))
}

pub fn translate_sql(input: &str) -> TranslatedSql {
    let mut out = String::with_capacity(input.len() + 16);
    let mut param_order = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let ch = bytes[i];

        // Single-quoted string literal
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

        // Line comment
        if ch == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            while i < len && bytes[i] != b'\n' {
                out.push(bytes[i] as char);
                i += 1;
            }
            continue;
        }

        // Block comment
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

        // Double-quoted identifier -> MariaDB backticks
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

        // Positional parameter $N -> ?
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

        // Strip ::type casts (e.g. ::jsonb, ::uuid, ::bigint, ::uuid[])
        if ch == b':' && i + 1 < len && bytes[i + 1] == b':' {
            i += 2;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if i + 1 < len && bytes[i] == b'[' && bytes[i + 1] == b']' {
                i += 2;
            }
            continue;
        }

        if let Some(c) = input[i..].chars().next() {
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
    sql = sql.trim().to_string();

    let update_returning = plan_update_returning(&sql, &param_order);

    TranslatedSql {
        sql,
        param_order,
        update_returning,
    }
}

/// Splits `UPDATE <table> SET ... WHERE <cond> RETURNING <cols>` into an `UPDATE`
/// statement plus a follow-up `SELECT <cols> FROM <table> WHERE <cond>` statement
/// executed inside the same connection/transaction on MariaDB.
fn plan_update_returning(sql: &str, param_order: &[usize]) -> Option<UpdateReturningPlan> {
    let upper = sql.to_ascii_uppercase();
    if !upper.starts_with("UPDATE ") {
        return None;
    }
    let ret_pos = find_word_ci(sql, "RETURNING")?;
    let before_ret = sql[..ret_pos].trim_end();
    let returning_cols = sql[ret_pos + "RETURNING".len()..].trim();

    let set_pos = find_word_ci(before_ret, "SET")?;
    let table_expr = before_ret["UPDATE ".len()..set_pos].trim();
    let where_pos = find_word_ci(before_ret, "WHERE")?;
    let where_clause = before_ret[where_pos..].trim();

    let params_before_where = count_qmarks(&before_ret[..where_pos]);
    let params_in_where = count_qmarks(where_clause);
    if params_before_where + params_in_where > param_order.len() {
        return None;
    }

    let update_param_order = param_order[..params_before_where + params_in_where].to_vec();
    let select_param_order =
        param_order[params_before_where..params_before_where + params_in_where].to_vec();

    Some(UpdateReturningPlan {
        update_sql: before_ret.to_string(),
        select_sql: format!("SELECT {returning_cols} FROM {table_expr} {where_clause}"),
        update_param_order,
        select_param_order,
    })
}

fn count_qmarks(sql: &str) -> usize {
    let mut count = 0usize;
    let mut in_single = false;
    for b in sql.bytes() {
        if b == b'\'' {
            in_single = !in_single;
        } else if !in_single && b == b'?' {
            count += 1;
        }
    }
    count
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_word_ci(haystack: &str, word: &str) -> Option<usize> {
    let upper = haystack.to_ascii_uppercase();
    let needle = word.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut in_single = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single && upper[i..].starts_with(&needle) {
            let before_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let after = i + needle.len();
            let after_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
            if before_ok && after_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn replace_word_ci(input: &str, target: &str, replacement: &str) -> String {
    let upper = input.to_ascii_uppercase();
    let needle = target.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut result = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut in_single = false;

    while i < input.len() {
        if bytes[i] == b'\'' {
            in_single = !in_single;
            result.push('\'');
            i += 1;
            continue;
        }
        if !in_single && upper[i..].starts_with(&needle) {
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
    let mut in_single = false;

    while i < input.len() {
        if input.as_bytes()[i] == b'\'' {
            in_single = !in_single;
            result.push('\'');
            i += 1;
            continue;
        }
        if !in_single && upper[i..].starts_with(&needle) {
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
            let before = input[..pos].trim_end();
            let after = &input[pos + do_nothing_rel + "DO NOTHING".len()..];
            let trimmed = before.trim_start();
            if trimmed.to_ascii_uppercase().starts_with("INSERT INTO") {
                return format!("INSERT IGNORE INTO{}{after}", &trimmed[11..]);
            }
            return format!("{before}{after}");
        }
        if let Some(do_update_rel) = tail_upper.find("DO UPDATE SET") {
            let before = input[..pos].trim_end();
            let after_set = &input[pos + do_update_rel + "DO UPDATE SET".len()..];
            if let Some(ret_pos) = find_word_ci(after_set, "RETURNING") {
                let set_part = rewrite_excluded_refs(after_set[..ret_pos].trim_end());
                let ret_part = &after_set[ret_pos..];
                return format!("{before} ON DUPLICATE KEY UPDATE{set_part} {ret_part}");
            }
            let rewritten = rewrite_excluded_refs(after_set);
            return format!("{before} ON DUPLICATE KEY UPDATE{rewritten}");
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
            let start = i + "EXCLUDED.".len();
            let mut end = start;
            while end < input.len() && is_ident_byte(input.as_bytes()[end]) {
                end += 1;
            }
            if end > start {
                result.push_str("VALUES(");
                result.push_str(&input[start..end]);
                result.push(')');
                i = end;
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
    fn rewrites_update_returning_plan() {
        let t = translate_sql(
            "UPDATE projects SET name = $1, updated_at = NOW() WHERE id = $2 RETURNING id, name",
        );
        let plan = t.update_returning.expect("expected update returning plan");
        assert_eq!(
            plan.update_sql,
            "UPDATE projects SET name = ?, updated_at = UTC_TIMESTAMP(6) WHERE id = ?"
        );
        assert_eq!(plan.select_sql, "SELECT id, name FROM projects WHERE id = ?");
        assert_eq!(plan.update_param_order, vec![1, 2]);
        assert_eq!(plan.select_param_order, vec![2]);
    }

    #[test]
    fn classifies_pg_session_statements() {
        assert_eq!(
            classify_and_translate("SET TIME ZONE 'UTC'"),
            BridgeAction::Noop { command_tag: "SET" }
        );
        assert_eq!(
            classify_and_translate("LISTEN kanbrix_board"),
            BridgeAction::Noop {
                command_tag: "LISTEN"
            }
        );
    }
}
