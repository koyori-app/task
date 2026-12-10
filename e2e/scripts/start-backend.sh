#!/usr/bin/env bash
# Apply migration-crate schema, then start backend.
# Playwright starts webServers before globalSetup, so migration must run here.
set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=resolve-database-url.sh
source "$SCRIPT_DIR/resolve-database-url.sh"
export_e2e_database_urls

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
