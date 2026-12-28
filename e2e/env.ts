import { existsSync, readFileSync } from 'node:fs';
import { isIP } from 'node:net';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export const DEFAULT_E2E_DATABASE_URL =
  'postgresql://test:test@localhost:5432/task_e2e';
export const DEFAULT_E2E_REDIS_URL = 'redis://localhost:6379';

const E2E_DIR = resolve(import.meta.dirname);

function readEnvFile(path: string): Record<string, string> {
  if (!existsSync(path)) {
    return {};
  }

  return Object.fromEntries(
    readFileSync(path, 'utf8')
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => line && !line.startsWith('#') && line.includes('='))
      .map((line) => {
        const index = line.indexOf('=');
        const key = line.slice(0, index).trim();
        const rawValue = line.slice(index + 1).trim();
        return [key, rawValue.replace(/^['"]|['"]$/g, '')];
      }),
  );
}

function isLoopback(host: string): boolean {
  return host.toLowerCase() === 'localhost' || (isIP(host) === 4 && host.startsWith('127.')) || host === '::1';
}

/**
 * Refuse a target that is not on this machine: start-backend.sh runs `migration fresh` on it.
 * Same rules as `check_test_endpoint` in apps/backend/tests/common/mod.rs.
 */
export function checkE2eEndpoint(name: string, raw: string, allowNonLoopback: boolean): void {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    throw new Error(`${name} is not a valid URL`);
  }

  const hosts: string[] = [];
  let sockets = 0;
  const hostname = url.hostname.replace(/^\[|\]$/g, '');
  if (hostname) {
    hosts.push(...hostname.split(','));
  }
  for (const key of ['host', 'hostaddr']) {
    for (const value of url.searchParams.getAll(key)) {
      if (value.startsWith('/')) {
        sockets += 1;
      } else {
        hosts.push(...value.split(','));
      }
    }
  }

  if (allowNonLoopback) {
    return;
  }
  // No host at all leaves the target to libpq defaults / PGHOST, so treat it as non-loopback.
  const offender = hosts.find((host) => !isLoopback(host)) ?? (hosts.length + sockets === 0 ? '(none)' : undefined);
  if (offender !== undefined) {
    throw new Error(
      `${name} host ${offender} is not loopback. Point it at a disposable local DB, or set E2E_ALLOW_NON_LOOPBACK=1 for a test-only target.`,
    );
  }
}

/**
 * Single source of truth for e2e PostgreSQL / Redis targets.
 * Only E2E_DATABASE_URL / E2E_REDIS_URL (environment, then e2e/.env) count;
 * DATABASE_URL / database_url and other .env files are ignored so the dev DB is never wiped.
 */
export function resolveE2eEndpoints(
  env: NodeJS.ProcessEnv = process.env,
  envFile: string = resolve(E2E_DIR, '.env'),
): { databaseUrl: string; redisUrl: string } {
  const fileEnv = readEnvFile(envFile);
  const pick = (key: string, fallback: string) => env[key] || fileEnv[key] || fallback;
  const databaseUrl = pick('E2E_DATABASE_URL', DEFAULT_E2E_DATABASE_URL);
  const redisUrl = pick('E2E_REDIS_URL', DEFAULT_E2E_REDIS_URL);

  const allow = env.E2E_ALLOW_NON_LOOPBACK === '1';
  checkE2eEndpoint('E2E_DATABASE_URL', databaseUrl, allow);
  checkE2eEndpoint('E2E_REDIS_URL', redisUrl, allow);
  return { databaseUrl, redisUrl };
}

// `node e2e/env.ts` prints the DB URL then the Redis URL, one per line (used by start-backend.sh).
if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    const { databaseUrl, redisUrl } = resolveE2eEndpoints();
    console.log(`${databaseUrl}\n${redisUrl}`);
  } catch (err) {
    console.error((err as Error).message);
    process.exit(1);
  }
}
