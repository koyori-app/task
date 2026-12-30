#!/usr/bin/env bash
# Mark a user's email verified in the dev DB (DATABASE_URL, else apps/backend/.env's database_url).
set -euo pipefail

cd "$(dirname "$0")/.."
if [[ -z "${DATABASE_URL:-}" ]]; then
  # Parse as dotenv, not `source`: a URL with `&` would run as shell, and a parent database_url must not count.
  DATABASE_URL="$(bun -e 'import { existsSync, readFileSync } from "node:fs"; import { parseEnv } from "node:util";
const file = process.argv.at(-1);
console.log(existsSync(file) ? parseEnv(readFileSync(file, "utf8")).database_url ?? "" : "")' apps/backend/.env)"
  : "${DATABASE_URL:?set DATABASE_URL or database_url in apps/backend/.env}"
  export DATABASE_URL
fi

exec bun e2e/scripts/verify-email.ts "$@"
