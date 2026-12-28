# E2E Notes

Specs run on Chromium, Desktop Safari (`webkit`) and iPhone (`mobile-safari`). To run one target with its authenticated specs: `pnpm test --project=webkit --project=webkit-authenticated`.

**Every run wipes the target database**: `e2e/scripts/start-backend.sh` runs `migration fresh`, which drops and recreates all tables.

The targets resolve in `e2e/env.ts` (`resolveE2eEndpoints()`), shared by Playwright and `start-backend.sh`:

1. `E2E_DATABASE_URL` / `E2E_REDIS_URL` from the process environment
2. The same keys from `e2e/.env`
3. Defaults `postgresql://test:test@localhost:5432/task_e2e` and `redis://localhost:6379/15` (DB 15, apart from the dev DB 0)

`DATABASE_URL` / `database_url` / `REDIS_URL` / `redis_url` and the repo or `apps/backend` `.env` files are never read, so the dev DB is never touched. A non-loopback target is refused before `fresh` unless `E2E_ALLOW_NON_LOOPBACK=1` is set (Forgejo CI sets it for its `postgres` / `redis` service hosts). `E2E_DATABASE_URL` must name the database in its path and must not use `dbname` / `hostaddr` (SQLx and `pg` read them differently). `pnpm test:env` tests this resolution.

Playwright always starts its own backend on 3400 and its own frontend on 3000 (proxying to that backend, whatever `apps/frontend/.env` says), so keep both ports free (stop the dev servers first).

`scripts/verify-email.sh` is a dev tool: it marks a user verified in the dev DB (`DATABASE_URL`, else `database_url` from `apps/backend/.env`), not the e2e DB.
