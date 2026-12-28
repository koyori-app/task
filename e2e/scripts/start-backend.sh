#!/usr/bin/env bash
# Apply migration-crate schema, then start backend.
# Playwright starts webServers before globalSetup, so migration must run here.
# `migration fresh` drops every table, so the target comes only from e2e/env.ts
# (E2E_DATABASE_URL / E2E_REDIS_URL or defaults, loopback-checked), never from DATABASE_URL or apps/backend/.env.
set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
endpoints="$(node "$SCRIPT_DIR/../env.ts")"
E2E_DATABASE_URL="$(printf '%s\n' "$endpoints" | sed -n 1p)"
E2E_REDIS_URL="$(printf '%s\n' "$endpoints" | sed -n 2p)"
E2E_LISTEN_ADDR="$(printf '%s\n' "$endpoints" | sed -n 3p)"
: "${E2E_DATABASE_URL:?e2e/env.ts printed no database URL}" "${E2E_REDIS_URL:?e2e/env.ts printed no Redis URL}"
: "${E2E_LISTEN_ADDR:?e2e/env.ts printed no listen address}"
# The URL carries host, port, user and DB name, so PG* cannot move the target; drop the rest (PGSSLMODE, PGOPTIONS, ...). env.ts already put PGPASSWORD into the URL if it had none.
unset "${!PG@}"
# Both cases: backend's dotenvy would otherwise add apps/backend/.env's lowercase names, which win.
export E2E_DATABASE_URL DATABASE_URL="$E2E_DATABASE_URL" database_url="$E2E_DATABASE_URL"
export E2E_REDIS_URL REDIS_URL="$E2E_REDIS_URL" redis_url="$E2E_REDIS_URL"
# Playwright waits on this port, so neither an inherited LISTEN_ADDR nor .env's listen_addr may move it.
export LISTEN_ADDR="$E2E_LISTEN_ADDR" listen_addr="$E2E_LISTEN_ADDR"

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
MIGRATION_DIR="$ROOT/apps/backend/migration"

if [ -n "${MIGRATION_BIN:-}" ]; then
  "$MIGRATION_BIN" fresh
else
  cargo run --manifest-path "$MIGRATION_DIR/Cargo.toml" -- fresh
fi

if [ -n "${BACKEND_BIN:-}" ]; then
  exec "$BACKEND_BIN"
fi

cd "$ROOT/apps/backend"
exec cargo run --bin backend
