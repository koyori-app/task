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
import { after, before, describe, test } from 'node:test';
import {
  DEFAULT_E2E_DATABASE_URL,
  DEFAULT_E2E_REDIS_URL,
  E2E_API_PORT,
  E2E_LISTEN_ADDR,
  parsePostgresTarget,
  parseRedisTarget,
  resolveE2eEndpoints,
} from './env.ts';

const E2E_DIR = resolve(import.meta.dirname);
const tmp = mkdtempSync(join(tmpdir(), 'e2e-env-test-'));
after(() => rmSync(tmp, { recursive: true, force: true }));

const MISSING = join(tmp, 'no-such.env');
const DEFAULT_DB = { host: 'localhost', port: 5432, user: 'test', password: 'test', database: 'task_e2e' };
const DEFAULTS = { database: DEFAULT_DB, databaseUrl: DEFAULT_E2E_DATABASE_URL, redisUrl: DEFAULT_E2E_REDIS_URL };
const urls = (env: NodeJS.ProcessEnv, file = MISSING) => {
  const { databaseUrl, redisUrl } = resolveE2eEndpoints(env, file);
  return { databaseUrl, redisUrl };
};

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
      'E2E_DATABASE_URL=postgresql://x@localhost:5432/from_file\nE2E_REDIS_URL=redis://localhost:6379/3\n',
    );
    assert.deepEqual(urls({ E2E_DATABASE_URL: 'postgresql://x@localhost:5432/from_env' }, file), {
      databaseUrl: 'postgresql://x@localhost:5432/from_env',
      redisUrl: 'redis://localhost:6379/3',
    });
    assert.deepEqual(urls({ E2E_DATABASE_URL: '', E2E_REDIS_URL: '' }, file), {
      databaseUrl: 'postgresql://x@localhost:5432/from_file',
      redisUrl: 'redis://localhost:6379/3',
    });
  });

  test('reads `export`-prefixed and quoted keys in the env file', () => {
    const file = envFile('export.env', 'export E2E_DATABASE_URL="postgresql://x:y@localhost:5432/my_e2e"\n');
    assert.equal(resolveE2eEndpoints({}, file).databaseUrl, 'postgresql://x:y@localhost:5432/my_e2e');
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

  test('passes the GitHub and Forgejo CI targets', () => {
    assert.deepEqual(
      urls({ E2E_DATABASE_URL: 'postgresql://test:test@localhost:5432/task_e2e', E2E_REDIS_URL: 'redis://localhost:6379' }),
      { databaseUrl: 'postgresql://test:test@localhost:5432/task_e2e', redisUrl: 'redis://localhost:6379/0' },
    );
    assert.deepEqual(
      urls({
        E2E_DATABASE_URL: 'postgresql://test:test@postgres:5432/task_e2e',
        E2E_REDIS_URL: 'redis://redis:6379',
        E2E_ALLOW_NON_LOOPBACK: '1',
      }),
      { databaseUrl: 'postgresql://test:test@postgres:5432/task_e2e', redisUrl: 'redis://redis:6379/0' },
    );
  });

  test('rebuilds the URLs with the port and DB number always present', () => {
    const { database, databaseUrl } = resolveE2eEndpoints(
      { E2E_DATABASE_URL: 'postgresql://test:test@localhost/task_e2e' },
      MISSING,
    );
    assert.equal(databaseUrl, 'postgresql://test:test@localhost:5432/task_e2e');
    assert.equal(database.port, 5432);
    assert.equal(
      resolveE2eEndpoints({ E2E_DATABASE_URL: 'postgres://test:test@localhost:5432/task_e2e' }, MISSING).databaseUrl,
      'postgresql://test:test@localhost:5432/task_e2e',
    );
    assert.equal(parseRedisTarget('E2E_REDIS_URL', 'redis://redis:6379'), 'redis://redis:6379/0');
  });

  test('the pg parts and the SQLx URL name the same target', () => {
    for (const raw of [DEFAULT_E2E_DATABASE_URL, 'postgresql://e2e%2Buser:p%40ss@127.0.0.1:5433/task_e2e']) {
      const { database, databaseUrl } = resolveE2eEndpoints({ E2E_DATABASE_URL: raw }, MISSING);
      const url = new URL(databaseUrl);
      assert.deepEqual(
        {
          host: url.hostname,
          port: Number(url.port),
          user: decodeURIComponent(url.username),
          password: decodeURIComponent(url.password),
          database: url.pathname.slice(1),
        },
        database,
      );
    }
    assert.equal(parsePostgresTarget('X', 'postgresql://u:p%40ss@localhost/db').password, 'p@ss');
  });

  test('fills a password left out of the URL from PGPASSWORD; the URL password wins', () => {
    const noPass = resolveE2eEndpoints(
      { E2E_DATABASE_URL: 'postgresql://test@127.0.0.1:5432/task_e2e', PGPASSWORD: 'p@ss' },
      MISSING,
    );
    assert.equal(noPass.database.password, 'p@ss');
    assert.equal(noPass.databaseUrl, 'postgresql://test:p%40ss@127.0.0.1:5432/task_e2e');
    const emptyPass = resolveE2eEndpoints(
      { E2E_DATABASE_URL: 'postgresql://test:@127.0.0.1:5432/task_e2e', PGPASSWORD: 'secret' },
      MISSING,
    );
    assert.equal(emptyPass.database.password, 'secret');
    assert.equal(emptyPass.databaseUrl, 'postgresql://test:secret@127.0.0.1:5432/task_e2e');
    assert.equal(
      resolveE2eEndpoints({ E2E_DATABASE_URL: 'postgresql://test:@127.0.0.1:5432/task_e2e' }, MISSING).databaseUrl,
      'postgresql://test@127.0.0.1:5432/task_e2e',
    );
    assert.equal(
      resolveE2eEndpoints({ E2E_DATABASE_URL: DEFAULT_E2E_DATABASE_URL, PGPASSWORD: 'other' }, MISSING).databaseUrl,
      DEFAULT_E2E_DATABASE_URL,
    );
    const none = resolveE2eEndpoints({ E2E_DATABASE_URL: 'postgresql://test@127.0.0.1:5432/task_e2e' }, MISSING);
    assert.equal(none.database.password, undefined);
    assert.equal(none.databaseUrl, 'postgresql://test@127.0.0.1:5432/task_e2e');
  });
});

describe('accepted forms', () => {
  for (const url of [
    'postgresql://test:test@localhost:5432/task_e2e',
    'postgresql://t:t@LOCALHOST:5432/db',
    'postgresql://t:t@127.0.0.1:5432/db',
    'postgresql://t:t@127.0.0.2/db',
    'postgresql://t@localhost:5432/db',
  ]) {
    test(`allows ${url}`, () => resolveE2eEndpoints({ E2E_DATABASE_URL: url }, MISSING));
  }

  for (const url of [
    'postgresql://t:t@localhost:5432',
    'postgresql://t:t@localhost:5432/',
    'postgresql://t:t@localhost:5432//',
    'postgresql://t:t@localhost:5432///task_e2e',
    'postgresql://t:t@localhost:5432/a%2Fb',
    'postgresql://t:t@localhost:5432/task_e2e?sslmode=disable',
    'postgresql://t:t@localhost:5432/task_e2e?dbname=task_dev',
    'postgresql://t:t@localhost:5432/task_e2e?hostaddr=10.0.0.1',
    'postgresql://t:t@localhost:5432/task_e2e?host=/tmp&host=127.0.0.1',
    'postgresql://t:t@[::1]:5432/task_e2e',
    'postgresql:///task_e2e?host=/var/run/postgresql',
    'postgresql://t:t@localhost,127.0.0.1/task_e2e',
    'postgresql://t:t@localhost:0/task_e2e',
    'postgresql://t:t@localhost:65536/task_e2e',
    'postgresql://t:t@localhost:5432/task_e2e\nredis://evil.example:6379',
    'postgresql://t:t@localhost:5432/task_e2e ',
    'postgresql://t:t@localhost:5432/task_e2e#x',
    'postgresql:///task_e2e',
    'not a url',
  ]) {
    test(`rejects ${JSON.stringify(url)} even with E2E_ALLOW_NON_LOOPBACK=1`, () =>
      assert.throws(() => resolveE2eEndpoints({ E2E_DATABASE_URL: url, E2E_ALLOW_NON_LOOPBACK: '1' }, MISSING), /form|port/));
  }

  for (const url of ['redis://localhost:6379?db=1', 'redis://[::1]:6379', 'redis://localhost:6379/1/2', 'redis://localhost:0']) {
    test(`rejects ${url}`, () =>
      assert.throws(() => resolveE2eEndpoints({ E2E_REDIS_URL: url, E2E_ALLOW_NON_LOOPBACK: '1' }, MISSING)));
  }

  test('error message does not leak the password', () => {
    for (const url of ['postgresql://u:s3cretpw@db.example.com/db', 's3cretpw not a url', 'postgresql://u:s3cretpw@localhost/a?b']) {
      assert.throws(
        () => resolveE2eEndpoints({ E2E_DATABASE_URL: url }, MISSING),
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
  writeFileSync(join(repo, '.env'), 'DATABASE_URL=postgresql://x@localhost/task_root\nlisten_addr=127.0.0.1:3411\n');
  writeFileSync(
    stub,
    `#!/bin/sh\necho "$(basename "$0") $* pwd=$(pwd) PG=[$(env | grep '^PG' | cut -d= -f1 | tr '\\n' ,)] LISTEN_ADDR=$LISTEN_ADDR listen_addr=$listen_addr DATABASE_URL=$DATABASE_URL database_url=$database_url REDIS_URL=$REDIS_URL redis_url=$redis_url" >> "${record}"\n`,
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

  test('a `//` path stops before fresh', () => {
    const denied = run({ E2E_DATABASE_URL: 'postgresql://test:test@localhost:5432//' });
    assert.notEqual(denied.status, 0);
    assert.deepEqual(denied.lines, []);
  });

  const PG_ENV = { PGDATABASE: 'task_dev', PGPORT: '5999', PGHOST: 'dev.example', PGSSLMODE: 'disable' };
  const expectPinned = (line: string) => {
    assert.ok(line.includes(' PG=[] '), line);
    assert.ok(line.includes(`LISTEN_ADDR=${E2E_LISTEN_ADDR} listen_addr=${E2E_LISTEN_ADDR} `), line);
  };

  test('inherited PG* and LISTEN_ADDR do not reach fresh or the backend', () => {
    const { status, lines, stderr } = run({
      ...PG_ENV,
      LISTEN_ADDR: '127.0.0.1:3410',
      E2E_DATABASE_URL: 'postgresql://test:test@localhost/task_e2e',
    });
    assert.equal(status, 0, stderr);
    assert.equal(lines.length, 2);
    for (const line of lines) {
      expectPinned(line);
      expectAll(line, 'postgresql://test:test@localhost:5432/task_e2e', DEFAULT_E2E_REDIS_URL);
    }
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

  test('without BACKEND_BIN, inherited PG* and LISTEN_ADDR are pinned too', () => {
    const { status, lines, stderr } = run({ ...PG_ENV, LISTEN_ADDR: '127.0.0.1:3410' }, false);
    assert.equal(status, 0, stderr);
    assert.equal(lines.length, 2);
    for (const line of lines) expectPinned(line);
  });
});

describe('playwright.config.ts', () => {
  // The config and global-setup import `./global-setup` / `./env` without an extension the way Playwright's loader
  // allows; node needs `.ts`. Registered before every test so each one also runs alone (`--test-name-pattern`).
  before(() => {
    registerHooks({
      resolve: (specifier, context, next) =>
        specifier.startsWith('./') && !specifier.endsWith('.ts') && !context.parentURL?.includes('/node_modules/')
          ? next(`${specifier}.ts`, context)
          : next(specifier, context),
    });
  });

  test('the frontend is started fresh and proxies only to the e2e backend', async () => {
    const { default: config } = await import('./playwright.config.ts');
    const [backend, frontend] = config.webServer as { url: string; reuseExistingServer: boolean; env: Record<string, string> }[];
    assert.equal(backend.reuseExistingServer, false);
    assert.equal(frontend.reuseExistingServer, false);
    assert.ok(backend.url.startsWith(frontend.env.API_BASE), frontend.env.API_BASE);
    assert.equal(frontend.env.VITE_API_BASE, '/api');
    assert.equal(config.use?.baseURL, frontend.url);
    assert.equal(frontend.env.PORT, new URL(frontend.url).port);
    assert.equal(new URL(backend.url).port, String(E2E_API_PORT));
  });

  test('the pg client of the seeds reads no inherited PGSSLMODE / PGOPTIONS', async () => {
    const { DB, e2eClient } = await import('./global-setup.ts');
    const inherited = { PGSSLMODE: 'require', PGOPTIONS: '-c search_path=elsewhere', PGAPPNAME: 'dev' };
    const saved = { ...process.env };
    Object.assign(process.env, inherited);
    try {
      const client = e2eClient() as unknown as { connectionParameters: Record<string, unknown> };
      const params = client.connectionParameters;
      assert.equal(params.ssl, false);
      assert.equal(params.options, undefined);
      assert.equal(params.application_name, undefined);
      assert.equal(params.host, DB.host);
      assert.equal(params.database, DB.database);
      for (const [key, value] of Object.entries(inherited)) assert.equal(process.env[key], value);
    } finally {
      process.env = saved;
    }
  });
});
