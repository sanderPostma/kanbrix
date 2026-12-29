#!/usr/bin/env node
/**
 * Generates a complete MariaDB 10.11+ / 11.x schema (deploy/mariadb/schema.sql)
 * from all PostgreSQL migrations in apps/api/migrations/*.sql.
 *
 * Usage:
 *   node scripts/generate-mariadb-schema.mjs
 *   node scripts/generate-mariadb-schema.mjs --check
 */

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const migrationsDir = path.join(repoRoot, "apps", "api", "migrations");
const outputPath = path.join(repoRoot, "deploy", "mariadb", "schema.sql");

function stripDollarQuotedBlocks(sql) {
  // Remove PostgreSQL DO $$ ... $$; and CREATE [OR REPLACE] FUNCTION ... AS $$ ... $$ LANGUAGE ...;
  let result = "";
  let i = 0;
  while (i < sql.length) {
    if (sql[i] === "'") {
      // Single-quoted literal
      result += "'";
      i += 1;
      while (i < sql.length) {
        result += sql[i];
        if (sql[i] === "'") {
          if (sql[i + 1] === "'") {
            result += "'";
            i += 2;
            continue;
          }
          i += 1;
          break;
        }
        i += 1;
      }
      continue;
    }
    if (sql[i] === "-" && sql[i + 1] === "-") {
      while (i < sql.length && sql[i] !== "\n") {
        result += sql[i++];
      }
      continue;
    }
    if (sql[i] === "$") {
      const m = sql.slice(i).match(/^\$([A-Za-z_][A-Za-z0-9_]*)?\$/);
      if (m) {
        const tag = m[0];
        const end = sql.indexOf(tag, i + tag.length);
        if (end !== -1) {
          result += "''";
          i = end + tag.length;
          continue;
        }
      }
    }
    result += sql[i++];
  }
  return result;
}

function splitStatements(sql) {
  const statements = [];
  let current = "";
  let inSingle = false;
  let inLineComment = false;
  let inBlockComment = false;
  for (let i = 0; i < sql.length; i += 1) {
    const c = sql[i];
    const next = sql[i + 1];
    if (inLineComment) {
      if (c === "\n") {
        inLineComment = false;
        current += "\n";
      }
      continue;
    }
    if (inBlockComment) {
      if (c === "*" && next === "/") {
        inBlockComment = false;
        i += 1;
      }
      continue;
    }
    if (!inSingle && c === "-" && next === "-") {
      inLineComment = true;
      i += 1;
      continue;
    }
    if (!inSingle && c === "/" && next === "*") {
      inBlockComment = true;
      i += 1;
      continue;
    }
    if (c === "'") {
      current += c;
      if (inSingle && next === "'") {
        current += next;
        i += 1;
      } else {
        inSingle = !inSingle;
      }
      continue;
    }
    if (!inSingle && c === ";") {
      const trimmed = current.trim();
      if (trimmed) statements.push(trimmed);
      current = "";
      continue;
    }
    current += c;
  }
  if (current.trim()) statements.push(current.trim());
  return statements;
}

function convertTypesAndDefaults(stmt) {
  let s = stmt;

  // Convert PostgreSQL array defaults: ARRAY['a', 'b'] -> '["a","b"]'
  s = s.replace(/DEFAULT\s+ARRAY\[([^\]]*)\]/gi, (_, items) => {
    const parsed = items
      .split(",")
      .map((x) => x.trim().replace(/^'|'$/g, ""))
      .filter(Boolean);
    return `DEFAULT ('${JSON.stringify(parsed).replace(/'/g, "''")}')`;
  });

  // Convert jsonb defaults: DEFAULT '{}'::jsonb -> DEFAULT ('{}')
  s = s.replace(/DEFAULT\s+'([^']*)'::jsonb/gi, (_, json) => `DEFAULT ('${json}')`);
  s = s.replace(/DEFAULT\s+'([^']*)'::text/gi, (_, txt) => `DEFAULT '${txt}'`);

  // Strip remaining ::type casts
  s = s.replace(/::(?:jsonb|uuid|timestamptz|text|varchar|boolean|int|integer|bigint|float8|double precision)(\[\])?/gi, "");

  // Replace PostgreSQL-specific column types
  s = s.replace(/\bUUID\b/gi, "CHAR(36)");
  s = s.replace(/\bTIMESTAMP\s+WITH\s+TIME\s+ZONE\b/gi, "DATETIME(6)");
  s = s.replace(/\bTIMESTAMPTZ\b/gi, "DATETIME(6)");
  s = s.replace(/\bJSONB\b/gi, "JSON");
  s = s.replace(/\bTEXT\[\]/gi, "JSON");
  s = s.replace(/\bBIGSERIAL\b/gi, "BIGINT AUTO_INCREMENT");
  s = s.replace(/\bSERIAL\b/gi, "INT AUTO_INCREMENT");
  s = s.replace(/\bDOUBLE\s+PRECISION\b/gi, "DOUBLE");
  s = s.replace(/\bFLOAT8\b/gi, "DOUBLE");
  s = s.replace(/\bBOOLEAN\b/gi, "TINYINT(1)");

  // Defaults
  s = s.replace(/DEFAULT\s+uuid_generate_v4\(\)/gi, "DEFAULT (UUID())");
  s = s.replace(/DEFAULT\s+gen_random_uuid\(\)/gi, "DEFAULT (UUID())");
  s = s.replace(/DEFAULT\s+NOW\(\)/gi, "DEFAULT CURRENT_TIMESTAMP(6)");
  s = s.replace(/DEFAULT\s+CURRENT_TIMESTAMP\b(?!\s*\()/gi, "DEFAULT CURRENT_TIMESTAMP(6)");
  s = s.replace(/\bDEFAULT\s+TRUE\b/gi, "DEFAULT 1");
  s = s.replace(/\bDEFAULT\s+FALSE\b/gi, "DEFAULT 0");

  // Clean PostgreSQL-only CHECK clauses that reference JSONB functions or unsupported regexes
  s = s.replace(/\bON\s+DELETE\s+SET\s+NULL\b/gi, "ON DELETE SET NULL");

  // InnoDB cannot index or FK-constrain unbounded TEXT columns; promote known key/index columns
  s = s.replace(/\bTEXT(\s+(?:NOT\s+NULL\s+)?UNIQUE)\b/gi, "VARCHAR(255)$1");
  s = s.replace(/\bTEXT(\s+PRIMARY\s+KEY)\b/gi, "VARCHAR(255)$1");
  s = s.replace(
    /\b(client_id|issuer|subject|actor_uri|trigger|token_hash|external_source|external_id|source_issue_id|source_file_id|account_id|state|share_token|slug|email)\s+TEXT\b/gi,
    "$1 VARCHAR(255)",
  );
  s = s.replace(
    /^(\s*name)\s+TEXT\b/gim,
    "$1 VARCHAR(255)",
  );

  // MariaDB TEXT/JSON columns with non-parenthesized literal defaults -> drop or wrap default
  s = s.replace(/\bTEXT\s+NOT\s+NULL\s+DEFAULT\s+''/gi, "TEXT NOT NULL DEFAULT ('')");
  s = s.replace(/\bTEXT\s+DEFAULT\s+''/gi, "TEXT DEFAULT ('')");

  return s;
}

function translateStatement(rawStmt) {
  const stmt = rawStmt.trim();
  const upper = stmt.toUpperCase();

  // Skip PostgreSQL-only extensions, functions, triggers, anonymous blocks, and data backfills
  // that depend on PostgreSQL PL/pgSQL or functions.
  if (
    upper.startsWith("CREATE EXTENSION") ||
    upper.startsWith("CREATE FUNCTION") ||
    upper.startsWith("CREATE OR REPLACE FUNCTION") ||
    upper.startsWith("CREATE TRIGGER") ||
    upper.startsWith("DROP TRIGGER") ||
    upper.startsWith("DROP FUNCTION") ||
    upper.startsWith("DO ") ||
    upper.startsWith("DO'") ||
    upper.startsWith("UPDATE ") ||
    upper.startsWith("INSERT INTO ") ||
    upper.startsWith("DELETE FROM ") ||
    upper.startsWith("DROP INDEX")
  ) {
    return null;
  }

  // CREATE TABLE
  if (upper.startsWith("CREATE TABLE")) {
    let translated = convertTypesAndDefaults(stmt);
    // Ensure IF NOT EXISTS
    translated = translated.replace(/^CREATE\s+TABLE\s+(?!IF\s+NOT\s+EXISTS)/i, "CREATE TABLE IF NOT EXISTS ");
    // Replace inline generated columns if any PostgreSQL syntax appears
    translated = translated.replace(/GENERATED\s+ALWAYS\s+AS\s*\(([^)]+)\)\s+STORED/gi, "AS ($1) STORED");
    // Remove unsupported inline CHECKs referencing jsonb_typeof / array_length / ~*
    translated = translated.replace(/,?\s*CHECK\s*\([^)]*(?:jsonb_typeof|array_length|~\*|pg_typeof)[^)]*\)/gi, "");
    // Ensure InnoDB + utf8mb4_unicode_ci
    return `${translated}\n  ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;`;
  }

  // ALTER TABLE
  if (upper.startsWith("ALTER TABLE")) {
    // Skip constraint drops or Postgres-specific constraint checks that reference functions
    if (
      /DROP\s+CONSTRAINT/i.test(stmt) ||
      /VALIDATE\s+CONSTRAINT/i.test(stmt) ||
      /jsonb_typeof|~\*/i.test(stmt)
    ) {
      return null;
    }
    let translated = convertTypesAndDefaults(stmt);
    // Convert ALTER COLUMN <col> TYPE <type> -> MODIFY COLUMN <col> <type>
    translated = translated.replace(
      /ALTER\s+COLUMN\s+([a-zA-Z0-9_]+)\s+TYPE\s+([^,;]+)/gi,
      "MODIFY COLUMN $1 $2",
    );
    // Convert ALTER COLUMN <col> DROP/SET DEFAULT -> MariaDB ALTER <col> DROP/SET DEFAULT
    translated = translated.replace(
      /ALTER\s+COLUMN\s+([a-zA-Z0-9_]+)\s+(DROP\s+DEFAULT|SET\s+DEFAULT\s+[^,;]+)/gi,
      "ALTER $1 $2",
    );
    // Skip ALTER COLUMN <col> DROP NOT NULL / SET NOT NULL (no direct MariaDB equivalent without full column type)
    if (/ALTER\s+COLUMN\s+[a-zA-Z0-9_]+\s+(?:DROP\s+NOT\s+NULL|SET\s+NOT\s+NULL)/i.test(translated)) {
      return null;
    }
    // MariaDB supports ADD COLUMN IF NOT EXISTS natively since 10.0.2!
    translated = translated.replace(/ADD\s+COLUMN\s+(?!IF\s+NOT\s+EXISTS)/gi, "ADD COLUMN IF NOT EXISTS ");
    return `${translated};`;
  }

  // CREATE [UNIQUE] INDEX
  if (/^CREATE\s+(?:UNIQUE\s+)?INDEX/i.test(upper)) {
    // Skip GIN / full-text / expression-only / partial unique indexes that cannot be directly
    // expressed as standard B-tree indexes in MariaDB without virtual columns.
    if (/USING\s+GIN/i.test(stmt) || /to_tsvector/i.test(stmt)) {
      return null;
    }
    // Partial UNIQUE indexes (`WHERE ...`) would enforce global uniqueness if WHERE is stripped,
    // which would break multi-row NULL/inactive semantics — convert to a non-unique lookup index.
    let translated = stmt;
    const hasWhere = /\bWHERE\b/i.test(translated);
    if (hasWhere) {
      translated = translated.replace(/^CREATE\s+UNIQUE\s+INDEX/i, "CREATE INDEX");
      translated = translated.replace(/\s+WHERE\s+[\s\S]*$/i, "");
    }
    // Skip expression indexes like (LOWER(email)) or ((payload->>'key'))
    if (/\(\s*(?:LOWER|COALESCE|UPPER)\s*\(/i.test(translated)) {
      return null;
    }
    translated = translated.replace(/^CREATE\s+(UNIQUE\s+)?INDEX\s+(?!IF\s+NOT\s+EXISTS)/i, "CREATE $1INDEX IF NOT EXISTS ");
    translated = translated.replace(/\bNULLS\s+LAST\b/gi, "");
    translated = translated.replace(/\bNULLS\s+FIRST\b/gi, "");
    translated = translated.replace(/\s+CONCURRENTLY\b/gi, "");
    return `${translated.trim()};`;
  }

  return null;
}

export function buildMariaDbSchema() {
  const files = fs
    .readdirSync(migrationsDir)
    .filter((f) => f.endsWith(".sql"))
    .sort();

  const header = `-- ============================================================================
-- Kanbrix Complete MariaDB 10.11+ / 11.x Compatibility Schema
-- Auto-generated from ${files.length} PostgreSQL migrations in apps/api/migrations/
-- Regenerate with: node scripts/generate-mariadb-schema.mjs
-- ============================================================================

SET NAMES utf8mb4;
SET time_zone = '+00:00';
SET foreign_key_checks = 0;
SET sql_mode = 'STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION,ANSI_QUOTES';

-- SQLx migrations ledger (pre-populated so kanbrix-api via kanbrix-mariadb-bridge
-- recognizes all ${files.length} schema revisions as applied).
CREATE TABLE IF NOT EXISTS _sqlx_migrations (
    version BIGINT PRIMARY KEY,
    description TEXT NOT NULL,
    installed_on DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    success TINYINT(1) NOT NULL,
    checksum BLOB NOT NULL,
    execution_time BIGINT NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
`;

  const sections = [header];
  const migrationInserts = [];
  const tableNames = [];

  for (const file of files) {
    const raw = fs.readFileSync(path.join(migrationsDir, file), "utf8");
    const normalized = raw.replace(/\r\n/g, "\n");
    const checksumHex = crypto.createHash("sha384").update(normalized, "utf8").digest("hex");
    const match = file.match(/^(\d+)_(.+)\.sql$/);
    if (match) {
      const version = match[1];
      const description = match[2].replace(/_/g, " ").replace(/'/g, "''");
      migrationInserts.push(
        `INSERT IGNORE INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (${version}, '${description}', 1, UNHEX('${checksumHex}'), 0);`,
      );
    }

    const stripped = stripDollarQuotedBlocks(normalized);
    const statements = splitStatements(stripped);
    const translated = [];
    for (const stmt of statements) {
      const m = stmt.match(/^CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?([a-zA-Z0-9_]+)/i);
      if (m) tableNames.push(m[1]);
      const out = translateStatement(stmt);
      if (out) translated.push(out);
    }
    if (translated.length > 0) {
      sections.push(`-- Migration: ${file}\n${translated.join("\n\n")}\n`);
    }
  }

  // MariaDB native equivalent of Kanbrix's workflow_category_bucket stored function
  sections.push(`-- ============================================================================
-- MariaDB Stored Functions (PostgreSQL compatibility equivalents)
-- ============================================================================

DROP FUNCTION IF EXISTS workflow_category_bucket;
DELIMITER //
CREATE FUNCTION workflow_category_bucket(p_project_id CHAR(36), p_category VARCHAR(64))
RETURNS VARCHAR(64)
DETERMINISTIC
READS SQL DATA
BEGIN
    DECLARE v_bucket VARCHAR(64) DEFAULT NULL;
    DECLARE v_config JSON DEFAULT NULL;

    SELECT cr.configuration
      INTO v_config
      FROM projects p
      JOIN configuration_revisions cr ON cr.workspace_id = p.workspace_id
     WHERE p.id = p_project_id
     ORDER BY cr.revision DESC
     LIMIT 1;

    IF v_config IS NOT NULL AND JSON_TYPE(JSON_EXTRACT(v_config, '$.categories')) = 'ARRAY' THEN
        SELECT jt.bucket
          INTO v_bucket
          FROM JSON_TABLE(
              JSON_EXTRACT(v_config, '$.categories'),
              '$[*]' COLUMNS (
                  name VARCHAR(64) PATH '$.name',
                  bucket VARCHAR(64) PATH '$.bucket'
              )
          ) AS jt
         WHERE jt.name = p_category
           AND jt.bucket IN ('Backlog', 'Todo', 'InProgress', 'InReview', 'Done')
         LIMIT 1;
    END IF;

    IF v_bucket IS NOT NULL THEN
        RETURN v_bucket;
    END IF;

    IF p_category IN ('Backlog', 'Todo', 'InProgress', 'InReview', 'Done') THEN
        RETURN p_category;
    END IF;

    RETURN 'Todo';
END//
DELIMITER ;

-- ============================================================================
-- Seed _sqlx_migrations ledger
-- ============================================================================
${migrationInserts.join("\n")}

SET foreign_key_checks = 1;
`);

  return {
    sql: `${sections.join("\n").replace(/\r\n/g, "\n")}`,
    tableCount: tableNames.length,
    tableNames,
    migrationCount: files.length,
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { sql, tableCount, migrationCount } = buildMariaDbSchema();
  if (process.argv.includes("--check")) {
    const existing = fs.existsSync(outputPath) ? fs.readFileSync(outputPath, "utf8") : "";
    if (existing !== sql) {
      console.error("deploy/mariadb/schema.sql is out of date. Run: node scripts/generate-mariadb-schema.mjs");
      process.exit(1);
    }
    console.log(`OK: deploy/mariadb/schema.sql matches ${migrationCount} migrations (${tableCount} tables).`);
  } else {
    fs.mkdirSync(path.dirname(outputPath), { recursive: true });
    fs.writeFileSync(outputPath, sql, "utf8");
    console.log(`Generated ${outputPath} from ${migrationCount} migrations (${tableCount} tables).`);
  }
}
