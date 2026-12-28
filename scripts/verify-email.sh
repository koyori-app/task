#!/usr/bin/env bash
# Mark a user's email verified in the dev DB (DATABASE_URL, else apps/backend/.env's database_url).
set -euo pipefail

cd "$(dirname "$0")/.."
if [[ -z "${DATABASE_URL:-}" ]]; then
  if [[ -f apps/backend/.env ]]; then
    set -a
    # shellcheck disable=SC1091
    source apps/backend/.env
    set +a
  fi
  : "${database_url:?set DATABASE_URL or database_url in apps/backend/.env}"
  export DATABASE_URL="$database_url"
fi

exec bun e2e/scripts/verify-email.ts "$@"
