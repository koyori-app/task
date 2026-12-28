// Run with `pnpm test:env` (node:test). Not picked up by Playwright (testDir is ./tests).
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { registerHooks } from 'node:module';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { after, describe, test } from 'node:test';
import {
  DEFAULT_E2E_DATABASE_URL,
  DEFAULT_E2E_REDIS_URL,
  checkE2eEndpoint,
  resolveE2eEndpoints,
} from './env.ts';

const E2E_DIR = resolve(import.meta.dirname);
const tmp = mkdtempSync(join(tmpdir(), 'e2e-env-test-'));
after(() => rmSync(tmp, { recursive: true, force: true }));

const MISSING = join(tmp, 'no-such.env');
const DEFAULTS = { databaseUrl: DEFAULT_E2E_DATABASE_URL, redisUrl: DEFAULT_E2E_REDIS_URL };

function envFile(name: string, body: string): string {
  const path = join(tmp, name);
  writeFileSync(path, body);
  return path;
}

describe('resolveE2eEndpoints', () => {
  test('returns defaults with no env and no env file', () => {
    assert.deepEqual(resolveE2eEndpoints({}, MISSING), DEFAULTS);
  });

  test('ignores DATABASE_URL / database_url / REDIS_URL in the environment', () => {
    const env = {
      DATABASE_URL: 'postgresql://x@localhost/other',
      database_url: 'postgresql://x@localhost/task_dev',
      REDIS_URL: 'redis://localhost:6379/7',
      redis_url: 'redis://localhost:6379/9',
    };
    assert.deepEqual(resolveE2eEndpoints(env, MISSING), DEFAULTS);
  });

  test('ignores DATABASE_URL / database_url in the env file', () => {
    const file = envFile('generic.env', 'DATABASE_URL=postgresql://x@localhost/a\ndatabase_url=postgresql://x@localhost/b\n');
    assert.deepEqual(resolveE2eEndpoints({}, file), DEFAULTS);
  });

  test('environment E2E_* wins over the env file; empty values are skipped', () => {
    const file = envFile(
      'e2e.env',
      'E2E_DATABASE_URL=postgresql://x@localhost/from_file\nE2E_REDIS_URL=redis://localhost:6379/3\n',
    );
    assert.deepEqual(resolveE2eEndpoints({ E2E_DATABASE_URL: 'postgresql://x@localhost/from_env' }, file), {
      databaseUrl: 'postgresql://x@localhost/from_env',
      redisUrl: 'redis://localhost:6379/3',
    });
    assert.deepEqual(resolveE2eEndpoints({ E2E_DATABASE_URL: '', E2E_REDIS_URL: '' }, file), {
      databaseUrl: 'postgresql://x@localhost/from_file',
      redisUrl: 'redis://localhost:6379/3',
    });
  });

  test('reads `export`-prefixed and quoted keys in the env file', () => {
    const file = envFile('export.env', 'export E2E_DATABASE_URL="postgresql://x@localhost/my_e2e?a=1&b=2"\n');
    assert.equal(resolveE2eEndpoints({}, file).databaseUrl, 'postgresql://x@localhost/my_e2e?a=1&b=2');
  });

  test('a missing DB name is refused even with E2E_ALLOW_NON_LOOPBACK=1', () => {
    const env = { E2E_DATABASE_URL: 'postgresql://test:test@postgres:5432', E2E_ALLOW_NON_LOOPBACK: '1' };
    assert.throws(() => resolveE2eEndpoints(env, MISSING), /database/);
  });

  test('rejects a non-loopback target unless E2E_ALLOW_NON_LOOPBACK=1', () => {
    const env = { E2E_DATABASE_URL: 'postgresql://test:test@postgres:5432/task_e2e' };
    assert.throws(() => resolveE2eEndpoints(env, MISSING), /postgres/);
    assert.throws(() => resolveE2eEndpoints({ ...env, E2E_ALLOW_NON_LOOPBACK: 'true' }, MISSING));
    assert.throws(() => resolveE2eEndpoints({ ...env, E2E_ALLOW_NON_LOOPBACK: '0' }, MISSING));
    assert.equal(
      resolveE2eEndpoints({ ...env, E2E_ALLOW_NON_LOOPBACK: '1' }, MISSING).databaseUrl,
      env.E2E_DATABASE_URL,
    );
    assert.throws(() => resolveE2eEndpoints({ E2E_REDIS_URL: 'redis://redis:6379' }, MISSING), /redis/);
  });
});

describe('checkE2eEndpoint', () => {
  for (const url of [
    'postgresql://t:t@localhost:5432/db',
    'postgresql://t:t@LOCALHOST:5432/db',
    'postgresql://t:t@127.0.0.1:5432/db',
    'postgresql://t:t@127.0.0.2:5432/db',
    'postgresql://t:t@[::1]:5432/db',
    'postgresql:///db?host=/var/run/postgresql',
    'redis://localhost:6379',
  ]) {
    test(`allows ${url}`, () => checkE2eEndpoint('E2E_DATABASE_URL', url, false));
  }

  for (const url of [
    'postgresql://t:t@postgres:5432/db',
    'postgresql://t:t@10.0.0.5:5432/db',
    'postgresql://t:t@127.0.0.1,10.0.0.1:5432/db',
    'postgresql://t:t@localhost:5432/db?host=db.example.com',
    'postgresql://t:t@localhost:5432/db?hostaddr=10.0.0.1',
    'postgresql:///db?hostaddr=127.0.0.1',
    'postgresql://t:t@localhost:5432/db?dbname=task_dev',
    'postgresql://t:t@localhost:5432',
    'postgresql://t:t@localhost:5432/',
    'postgresql://t:t@localhost:5432/db\nredis://evil.example:6379',
    'postgresql:///db',
    'not a url',
    'redis://redis:6379',
  ]) {
    test(`rejects ${url}`, () => assert.throws(() => checkE2eEndpoint('E2E_DATABASE_URL', url, false)));
  }

  test('error message does not leak the password', () => {
    for (const url of ['postgresql://u:s3cretpw@db.example.com/db', 's3cretpw not a url']) {
      assert.throws(
        () => checkE2eEndpoint('E2E_DATABASE_URL', url, false),
        (err: Error) => err.message.includes('E2E_DATABASE_URL') && !err.message.includes('s3cretpw'),
      );
    }
  });
});

describe('start-backend.sh end to end (stubbed migration/backend)', () => {
  const repo = join(tmp, 'repo');
  const record = join(tmp, 'record.log');
  const stub = join(tmp, 'stub.sh');
  mkdirSync(join(repo, 'apps/backend'), { recursive: true });
  mkdirSync(join(tmp, 'bin'));
  cpSync(join(E2E_DIR, 'env.ts'), join(repo, 'e2e/env.ts'));
  cpSync(join(E2E_DIR, 'scripts'), join(repo, 'e2e/scripts'), { recursive: true });
  writeFileSync(
    join(repo, 'apps/backend/.env'),
    'database_url=postgresql://x@localhost/task_dev\nredis_url=redis://localhost:6379/9\n',
  );
  writeFileSync(join(repo, '.env'), 'DATABASE_URL=postgresql://x@localhost/task_root\n');
  writeFileSync(
    stub,
    `#!/bin/sh\necho "$(basename "$0") $* pwd=$(pwd) DATABASE_URL=$DATABASE_URL database_url=$database_url REDIS_URL=$REDIS_URL redis_url=$redis_url" >> "${record}"\n`,
  );
  chmodSync(stub, 0o755);
  cpSync(stub, join(tmp, 'bin/cargo'));
  chmodSync(join(tmp, 'bin/cargo'), 0o755);

  function run(extra: Record<string, string>, useBins = true, root = repo) {
    rmSync(record, { force: true });
    const env: Record<string, string> = {
      PATH: useBins ? (process.env.PATH ?? '') : `${join(tmp, 'bin')}:${process.env.PATH ?? ''}`,
      HOME: tmp,
      ...(useBins ? { MIGRATION_BIN: stub, BACKEND_BIN: stub } : {}),
      ...extra,
    };
    const result = spawnSync('bash', [join(root, 'e2e/scripts/start-backend.sh')], { env, encoding: 'utf8' });
    const lines = existsSync(record) ? readFileSync(record, 'utf8').trim().split('\n') : [];
    return { status: result.status, stderr: result.stderr, lines };
  }

  const expectAll = (line: string, db: string, redis: string) => {
    assert.ok(line.includes(`DATABASE_URL=${db} database_url=${db} `), line);
    assert.ok(line.endsWith(`REDIS_URL=${redis} redis_url=${redis}`), line);
  };

  test('no env: both stubs see defaults under all four names', () => {
    const { status, lines, stderr } = run({});
    assert.equal(status, 0, stderr);
    assert.equal(lines.length, 2);
    assert.ok(lines[0].includes(' fresh '), lines[0]);
    for (const line of lines) expectAll(line, DEFAULT_E2E_DATABASE_URL, DEFAULT_E2E_REDIS_URL);
  });

  test('a checkout reached through a symlink still gets the defaults', () => {
    const link = join(tmp, 'repo-link');
    symlinkSync(repo, link);
    const { status, lines, stderr } = run({}, true, link);
    assert.equal(status, 0, stderr);
    assert.equal(lines.length, 2);
    for (const line of lines) expectAll(line, DEFAULT_E2E_DATABASE_URL, DEFAULT_E2E_REDIS_URL);
  });

  test('an E2E_DATABASE_URL with a line break stops before fresh', () => {
    const denied = run({ E2E_DATABASE_URL: 'postgresql://x@localhost\n/task_e2e' });
    assert.notEqual(denied.status, 0);
    assert.deepEqual(denied.lines, []);
  });

  test('inherited DATABASE_URL / REDIS_URL are overridden by defaults', () => {
    const { status, lines, stderr } = run({
      DATABASE_URL: 'postgresql://x@localhost/other',
      REDIS_URL: 'redis://localhost:6379/7',
    });
    assert.equal(status, 0, stderr);
    for (const line of lines) expectAll(line, DEFAULT_E2E_DATABASE_URL, DEFAULT_E2E_REDIS_URL);
  });

  test('non-loopback E2E_DATABASE_URL stops before fresh unless allowed', () => {
    const url = 'postgresql://test:test@postgres:5432/task_e2e';
    const denied = run({ E2E_DATABASE_URL: url });
    assert.notEqual(denied.status, 0);
    assert.deepEqual(denied.lines, []);

    const allowed = run({ E2E_DATABASE_URL: url, E2E_ALLOW_NON_LOOPBACK: '1' });
    assert.equal(allowed.status, 0, allowed.stderr);
    assert.equal(allowed.lines.length, 2);
    for (const line of allowed.lines) expectAll(line, url, DEFAULT_E2E_REDIS_URL);
  });

  test('without BACKEND_BIN, cargo runs in apps/backend with lowercase names set to defaults', () => {
    const { status, lines, stderr } = run({}, false);
    assert.equal(status, 0, stderr);
    const backend = lines.find((line) => line.includes('--bin backend'));
    assert.ok(backend, lines.join('\n'));
    assert.ok(backend.includes(`pwd=${join(repo, 'apps/backend')} `), backend);
    expectAll(backend, DEFAULT_E2E_DATABASE_URL, DEFAULT_E2E_REDIS_URL);
  });
});

describe('playwright.config.ts', () => {
  test('the frontend is started fresh and proxies only to the e2e backend', async () => {
    // The config imports `./global-setup` without an extension the way Playwright's loader allows; node needs `.ts`.
    registerHooks({
      resolve: (specifier, context, next) =>
        specifier.startsWith('./') && !specifier.endsWith('.ts') && !context.parentURL?.includes('/node_modules/')
          ? next(`${specifier}.ts`, context)
          : next(specifier, context),
    });
    const { default: config } = await import('./playwright.config.ts');
    const [backend, frontend] = config.webServer as { url: string; reuseExistingServer: boolean; env: Record<string, string> }[];
    assert.equal(backend.reuseExistingServer, false);
    assert.equal(frontend.reuseExistingServer, false);
    assert.ok(backend.url.startsWith(frontend.env.API_BASE), frontend.env.API_BASE);
    assert.equal(frontend.env.VITE_API_BASE, '/api');
    assert.equal(config.use?.baseURL, frontend.url);
  });
});
