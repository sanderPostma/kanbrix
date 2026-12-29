#!/usr/bin/env node
/**
 * Verification tests for the generated MariaDB 10.11+ / 11.x schema.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { buildMariaDbSchema } from "./generate-mariadb-schema.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const schemaPath = path.join(repoRoot, "deploy", "mariadb", "schema.sql");

const generated = buildMariaDbSchema();
const onDisk = fs.readFileSync(schemaPath, "utf8");

assert.equal(onDisk, generated.sql, "deploy/mariadb/schema.sql matches generator output");
assert.ok(generated.migrationCount >= 53, `expected >= 53 migrations, got ${generated.migrationCount}`);
assert.ok(generated.tableCount >= 79, `expected >= 79 tables, got ${generated.tableCount}`);

// Verify zero PostgreSQL-only types/syntax remain outside comments
const forbidden = [
  [/\bTIMESTAMPTZ\b/i, "TIMESTAMPTZ"],
  [/\bJSONB\b/i, "JSONB"],
  [/\bTEXT\[\]/i, "TEXT[]"],
  [/::[a-z]/i, "PostgreSQL ::type cast"],
  [/uuid_generate_v4/i, "uuid_generate_v4()"],
  [/gen_random_uuid/i, "gen_random_uuid()"],
  [/\bBIGSERIAL\b/i, "BIGSERIAL"],
  [/\bDOUBLE\s+PRECISION\b/i, "DOUBLE PRECISION"],
  [/\bNOW\(\)/i, "NOW()"],
  [/\bUSING\s+GIN\b/i, "USING GIN"],
  [/\bALTER\s+COLUMN\b/i, "ALTER COLUMN"],
];

for (const [lineIdx, line] of onDisk.split("\n").entries()) {
  if (line.trim().startsWith("--")) continue;
  for (const [pattern, label] of forbidden) {
    assert.ok(!pattern.test(line), `Line ${lineIdx + 1} still contains ${label}: ${line}`);
  }
}

// Verify InnoDB TEXT columns are never placed in PRIMARY KEY / UNIQUE / INDEX without length
const textCols = new Map();
for (const stmt of onDisk.split(/;\s*\n/)) {
  const m = stmt.match(/CREATE TABLE IF NOT EXISTS (\w+)\s*\(([\s\S]*)\)\s*ENGINE=/i);
  if (m) {
    const tbl = m[1];
    const cols = new Set();
    for (const line of m[2].split("\n")) {
      const cm = line.trim().match(/^(\w+)\s+TEXT\b/i);
      if (cm) cols.add(cm[1]);
    }
    textCols.set(tbl, cols);
    for (const u of m[2].matchAll(/(?:UNIQUE|PRIMARY KEY)\s*\(([^)]+)\)/gi)) {
      for (const col of u[1].split(",").map((x) => x.trim().split(/\s+/)[0])) {
        assert.ok(!cols.has(col), `InnoDB error: TEXT column ${tbl}.${col} in table key constraint`);
      }
    }
  }
  const im = stmt.match(/CREATE\s+(?:UNIQUE\s+)?INDEX\s+IF NOT EXISTS\s+\w+\s+ON\s+(\w+)\s*\(([^)]+)\)/i);
  if (im) {
    const cols = textCols.get(im[1]);
    if (cols) {
      for (const col of im[2].split(",").map((x) => x.trim().split(/\s+/)[0])) {
        assert.ok(!cols.has(col), `InnoDB error: TEXT column ${im[1]}.${col} in index`);
      }
    }
  }
}

// Verify core tables and MariaDB stored function exist
for (const coreTable of [
  "users",
  "sessions",
  "workspaces",
  "projects",
  "issue_statuses",
  "sprints",
  "issues",
  "labels",
  "comments",
  "attachments",
  "project_docs",
  "repositories",
  "pull_requests",
  "ci_runners",
  "registry_packages",
  "_sqlx_migrations",
]) {
  assert.ok(
    onDisk.includes(`CREATE TABLE IF NOT EXISTS ${coreTable} (`),
    `Missing core table ${coreTable}`,
  );
}
assert.ok(
  onDisk.includes("CREATE FUNCTION workflow_category_bucket("),
  "Missing MariaDB workflow_category_bucket stored function",
);

console.log(
  `PASS: MariaDB schema verified (${generated.tableCount} tables across ${generated.migrationCount} migrations, 0 InnoDB/PG incompatibilities).`,
);
