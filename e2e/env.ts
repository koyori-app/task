import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { isIP } from 'node:net';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseEnv } from 'node:util';

export const DEFAULT_E2E_DATABASE_URL =
  'postgresql://test:test@localhost:5432/task_e2e';
// DB 15, not 0: a dev Valkey on localhost:6379 uses DB 0 (apps/backend/.env.example).
export const DEFAULT_E2E_REDIS_URL = 'redis://localhost:6379/15';

// Ports Playwright waits on; start-backend.sh pins the backend's listen address to E2E_LISTEN_ADDR.
export const E2E_API_PORT = 3400;
export const E2E_APP_PORT = 3000;
export const E2E_LISTEN_ADDR = `0.0.0.0:${E2E_API_PORT}`;

const E2E_DIR = resolve(import.meta.dirname);

export type PostgresTarget = { host: string; port: number; user: string; password?: string; database: string };

// Only the single-host TCP form: no query, socket, IPv6 or host list that SQLx and pg could read differently.
const HOST = '([A-Za-z0-9](?:[A-Za-z0-9.-]*[A-Za-z0-9])?)';
const POSTGRES_RE = new RegExp(
  `^postgres(?:ql)?://([A-Za-z0-9_.~%-]+)(?::([A-Za-z0-9_.~%!$*-]*))?@${HOST}(?::([0-9]{1,5}))?/([A-Za-z0-9_-]+)$`,
);
const REDIS_RE = new RegExp(`^(rediss?)://(?:([^:@/?#\\s]*):([^@/?#\\s]*)@)?${HOST}(?::([0-9]{1,5}))?(?:/([0-9]{1,2}))?$`);

function readEnvFile(path: string): Record<string, string | undefined> {
  return existsSync(path) ? parseEnv(readFileSync(path, 'utf8')) : {};
}

function isLoopback(host: string): boolean {
  return host.toLowerCase() === 'localhost' || (isIP(host) === 4 && host.startsWith('127.'));
}

function parsePort(name: string, raw: string | undefined, fallback: number): number {
  const port = raw === undefined ? fallback : Number(raw);
  if (port < 1 || port > 65535) {
    throw new Error(`${name} port must be 1-65535`);
  }
  return port;
}

/** Split E2E_DATABASE_URL into the parts handed to SQLx (rebuilt URL) and pg (config object). */
export function parsePostgresTarget(name: string, raw: string): PostgresTarget {
  const m = POSTGRES_RE.exec(raw);
  if (!m) {
    // Never echo the value: it may carry a password.
    throw new Error(`${name} must have the form postgresql://user[:password]@host[:port]/dbname`);
  }
  const [, user, password, host, port, database] = m;
  try {
    return {
      host,
      port: parsePort(name, port, 5432),
      user: decodeURIComponent(user),
      // An empty `user:@` counts as omitted, as SQLx reads it, so PGPASSWORD fills it for both clients.
      ...(password ? { password: decodeURIComponent(password) } : {}),
      database,
    };
  } catch (err) {
    if (err instanceof URIError) throw new Error(`${name} has a malformed percent-encoding`);
    throw err;
  }
}

export function postgresUrl(t: PostgresTarget): string {
  const auth = encodeURIComponent(t.user) + (t.password === undefined ? '' : `:${encodeURIComponent(t.password)}`);
  return `postgresql://${auth}@${t.host}:${t.port}/${t.database}`;
}

function parseRedis(name: string, raw: string): { host: string; url: string } {
  const m = REDIS_RE.exec(raw);
  if (!m) {
    throw new Error(`${name} must have the form redis[s]://[user:password@]host[:port][/db]`);
  }
  const [, scheme, user, password, host, port, db] = m;
  const auth = user === undefined ? '' : `${user}:${password}@`;
  return { host, url: `${scheme}://${auth}${host}:${parsePort(name, port, 6379)}/${db ?? '0'}` };
}

/** Rebuilt Redis URL with the port and DB number always present. */
export function parseRedisTarget(name: string, raw: string): string {
  return parseRedis(name, raw).url;
}

/**
 * Single source of truth for e2e PostgreSQL / Redis targets.
 * Only E2E_DATABASE_URL / E2E_REDIS_URL (environment, then e2e/.env) count;
 * DATABASE_URL / database_url and other .env files are ignored so the dev DB is never wiped.
 * The returned values are rebuilt from the checked parts, never the raw strings.
 */
export function resolveE2eEndpoints(
  env: NodeJS.ProcessEnv = process.env,
  envFile: string = resolve(E2E_DIR, '.env'),
): { database: PostgresTarget; databaseUrl: string; redisUrl: string } {
  const fileEnv = readEnvFile(envFile);
  const pick = (key: string, fallback: string) => env[key] || fileEnv[key] || fallback;
  const database = parsePostgresTarget('E2E_DATABASE_URL', pick('E2E_DATABASE_URL', DEFAULT_E2E_DATABASE_URL));
  // start-backend.sh drops PG*, so hand a URL-less password from PGPASSWORD to SQLx and pg alike.
  if (database.password === undefined && env.PGPASSWORD) database.password = env.PGPASSWORD;
  const redis = parseRedis('E2E_REDIS_URL', pick('E2E_REDIS_URL', DEFAULT_E2E_REDIS_URL));

  // start-backend.sh runs `migration fresh` on this target, so refuse anything off this machine.
  if (env.E2E_ALLOW_NON_LOOPBACK !== '1') {
    for (const [name, host] of [
      ['E2E_DATABASE_URL', database.host],
      ['E2E_REDIS_URL', redis.host],
    ]) {
      if (!isLoopback(host)) {
        throw new Error(
          `${name} host ${host} is not loopback. Point it at a disposable local DB, or set E2E_ALLOW_NON_LOOPBACK=1 for a test-only target.`,
        );
      }
    }
  }
  return { database, databaseUrl: postgresUrl(database), redisUrl: redis.url };
}

// `node e2e/env.ts` prints the DB URL, the Redis URL and the backend listen address, one per line
// (used by start-backend.sh). All three are built from regex-checked parts, so none holds whitespace.
// realpath: argv[1] keeps symlinks in the path, import.meta.url does not.
if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const { databaseUrl, redisUrl } = resolveE2eEndpoints();
    console.log(`${databaseUrl}\n${redisUrl}\n${E2E_LISTEN_ADDR}`);
  } catch (err) {
    console.error((err as Error).message);
    process.exit(1);
  }
}
