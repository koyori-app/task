# E2E Notes

Specs run on Chromium, Desktop Safari (`webkit`) and iPhone (`mobile-safari`). To run one target with its authenticated specs: `pnpm test --project=webkit --project=webkit-authenticated`.

**Every run wipes the target database**: `e2e/scripts/start-backend.sh` runs `migration fresh`, which drops and recreates all tables.

The targets resolve in `e2e/env.ts` (`resolveE2eEndpoints()`), shared by Playwright and `start-backend.sh`:

1. `E2E_DATABASE_URL` / `E2E_REDIS_URL` from the process environment
2. The same keys from `e2e/.env`
3. Defaults `postgresql://test:test@localhost:5432/task_e2e` and `redis://localhost:6379/15` (DB 15, apart from the dev DB 0)

`DATABASE_URL` / `database_url` / `REDIS_URL` / `redis_url` and the repo or `apps/backend` `.env` files are never read to decide the DB and Redis targets, so the dev DB is never touched. When it is started from source with cargo (no `BACKEND_BIN`, the local default), the backend runs in `apps/backend` and fills the other settings from `apps/backend/.env`; with `BACKEND_BIN` (as in CI) it is started from `e2e` instead. A non-loopback target is refused before `fresh` unless `E2E_ALLOW_NON_LOOPBACK=1` is set (Forgejo CI sets it for its `postgres` / `redis` service hosts). `E2E_DATABASE_URL` must have the form `postgresql://user[:password]@host[:port]/dbname` (one host name or IPv4 address over TCP, DB name of letters, digits, `_` and `-`). Query parameters, Unix sockets, IPv6 and host lists are refused, so SQLx (`fresh` and the backend) and `pg` (seeding) cannot read different targets; if you connected through a socket, use `127.0.0.1` instead. This is narrower than `TEST_DATABASE_URL` of the backend integration tests. `E2E_REDIS_URL` must have the form `redis[s]://[user:password@]host[:port][/db]`. Both are rebuilt from their parts (port and DB number filled in) before use, and `start-backend.sh` drops every inherited `PG*` variable (a password left out of `E2E_DATABASE_URL` is taken from `PGPASSWORD` first). The seeds in Playwright build their `pg` client with `PG*` hidden and SSL off (`e2eClient()` in `global-setup.ts`), so `PGSSLMODE` / `PGOPTIONS` reach neither side. `pnpm test:env` tests this resolution.

Playwright always starts its own backend on 3400 and its own frontend on 3000 (fixed: an inherited `PORT` / `LISTEN_ADDR` or `listen_addr` in `apps/backend/.env` does not move them) (proxying to that backend, whatever `apps/frontend/.env` says), so keep both ports free (stop the dev servers first).

`scripts/verify-email.sh` is a dev tool: it marks a user verified in the dev DB (`DATABASE_URL`, else `database_url` from `apps/backend/.env`), not the e2e DB.
