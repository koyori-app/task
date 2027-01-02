import { readdirSync } from 'node:fs';
import * as Sentry from '@sentry/vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { App } from 'vue';
import { PAGE_ROUTES, routeNameForPath, UNKNOWN_ROUTE_NAME } from '@/lib/sentry-route-names';
import { sentryBrowserConfig } from '../../sentry.browser.config';

// 本物の SDK を使い、送り先だけ偽の transport に差し替える（Sentry へは何も送らない）
const sent = vi.hoisted(() => ({ envelopes: [] as unknown[] }));

vi.mock('@sentry/vue', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@sentry/vue')>();
  return {
    ...actual,
    init: (options: Parameters<typeof actual.init>[0]) =>
      actual.init({
        ...options,
        transport: () => ({
          send: async (envelope: unknown) => {
            sent.envelopes.push(envelope);
            return {};
          },
          flush: async () => true,
        }),
      }),
  };
});

type TransactionBody = {
  transaction: string;
  transaction_info?: { source?: string };
};

const transactionsSent = (): TransactionBody[] =>
  sent.envelopes.flatMap((envelope) => {
    const items = (envelope as [unknown, [{ type: string }, TransactionBody][]])[1];
    return items.filter(([header]) => header.type === 'transaction').map(([, body]) => body);
  });

/** envelope の中で、文字列が needle に当たる所の鍵の道（配列の添字は * にならす）。 */
const leakLocations = (value: unknown, needle: RegExp, path = '', out = new Set<string>()) => {
  if (typeof value === 'string') {
    if (needle.test(value)) out.add(path.replace(/\.\d+(?=\.|$)/g, '.*'));
  } else if (value && typeof value === 'object') {
    for (const [key, child] of Object.entries(value)) {
      leakLocations(child, needle, `${path}.${key}`, out);
    }
  }
  return out;
};

describe('PAGE_ROUTES', () => {
  it('src/pages の頁（+Page.vue）の dir と一致する', () => {
    const fromDisk = readdirSync('src/pages', { recursive: true, encoding: 'utf8' })
      .map((entry) => entry.replaceAll('\\', '/'))
      .filter((entry) => entry.endsWith('/+Page.vue') && !entry.startsWith('_error/'))
      .map((entry) => `/${entry.slice(0, -'/+Page.vue'.length)}`.replace(/^\/index$/, '/'));
    expect([...PAGE_ROUTES].sort()).toEqual([...fromDisk].sort());
  });
});

describe('routeNameForPath', () => {
  it.each([
    ['/', '/'],
    ['/acme', '/:tenant'],
    ['/acme/gantt', '/:tenant/gantt'],
    ['/acme/projects/DEMO/tasks', '/:tenant/projects/:projectKey/tasks'],
    ['/acme/projects/DEMO/tasks/DEMO-1', '/:tenant/projects/:projectKey/tasks/:taskId'],
    ['/acme/projects/DEMO/tasks/DEMO-1/', '/:tenant/projects/:projectKey/tasks/:taskId'],
    ['/acme/projects/DEMO/reviews/12', '/:tenant/projects/:projectKey/reviews/:prNumber'],
    ['/acme/projects/new', '/:tenant/projects/new'],
    ['/acme/settings/members', '/:tenant/settings/members'],
    // 静的な segment が param より先に当たる（vike と同じ）
    ['/settings/profile', '/settings/profile'],
    ['/signin', '/signin'],
    ['/admin/users/u1', '/admin/users/:userId'],
    ['/acme/users/u1', '/:tenant/users/:userId'],
  ])('%s -> %s', (path, expected) => {
    expect(routeNameForPath(path)).toBe(expected);
  });

  it.each([
    '/acme/projects/DEMO/nonexistent',
    '/acme/projects/DEMO',
    '/acme/a/b/c/d/e/f',
    '/secret-tenant/secret-page/secret-id-123',
  ])('route が引けぬ %s は path を残さぬ固定の名になる', (path) => {
    expect(routeNameForPath(path)).toBe(UNKNOWN_ROUTE_NAME);
    expect(routeNameForPath(path)).not.toMatch(/acme|DEMO|secret/);
  });
});

describe('route の形の名のトランザクション（本物の SDK）', () => {
  beforeEach(() => {
    vi.stubEnv('PROD', true);
    vi.stubEnv('PUBLIC_ENV__SENTRY_DSN', 'https://public@example.invalid/1');
    vi.stubEnv('PUBLIC_ENV__SENTRY_TRACES_SAMPLE_RATE', '1');
    sent.envelopes.length = 0;
  });

  afterEach(async () => {
    await Sentry.close();
    vi.unstubAllEnvs();
  });

  const endActiveSpan = async () => {
    Sentry.getRootSpan(Sentry.getActiveSpan()!).end();
    await Sentry.flush(2000);
  };

  it('pageload と頁の移りは route の形の名（source は route）で送られ、scope の名も揃う', async () => {
    window.history.pushState({}, '', '/acme/projects/DEMO/tasks/DEMO-1?token=secret-token#frag');
    sentryBrowserConfig({ config: {}, mixin: () => {} } as unknown as App);
    expect(Sentry.getCurrentScope().getScopeData().transactionName).toBe(
      '/:tenant/projects/:projectKey/tasks/:taskId',
    );
    await endActiveSpan();

    window.history.pushState({}, '', '/acme/projects/DEMO/reviews/12?token=secret-token#frag');
    expect(Sentry.getCurrentScope().getScopeData().transactionName).toBe(
      '/:tenant/projects/:projectKey/reviews/:prNumber',
    );
    await endActiveSpan();

    const transactions = transactionsSent();
    expect(transactions.map((t) => t.transaction)).toEqual([
      '/:tenant/projects/:projectKey/tasks/:taskId',
      '/:tenant/projects/:projectKey/reviews/:prNumber',
    ]);
    expect(transactions.map((t) => t.transaction_info?.source)).toEqual(['route', 'route']);
  });

  it('テナントの名・プロジェクトのキー・課題のキーは、名・ヘッダの trace・span の名に残らぬ', async () => {
    window.history.pushState({}, '', '/acme/projects/DEMO/tasks/DEMO-1?token=secret-token#frag');
    sentryBrowserConfig({ config: {}, mixin: () => {} } as unknown as App);
    await endActiveSpan();
    window.history.pushState({}, '', '/acme/projects/DEMO/tasks/DEMO-2?token=secret-token#frag');
    await endActiveSpan();

    const leaks = leakLocations(sent.envelopes, /acme|DEMO|secret-token|secret-fragment/);
    // 名前の直しの範囲の外で、path がそのまま残る所。ここに載らぬ所（transaction の名・
    // ヘッダの trace・span の名）に残ったら落ちる。この一覧が縮めば、直った所を外す。
    expect([...leaks].sort()).toEqual(
      [
        '.*.*.*.*.breadcrumbs.*.data.from',
        '.*.*.*.*.breadcrumbs.*.data.to',
        '.*.*.*.*.contexts.trace.data.url.full',
        '.*.*.*.*.contexts.trace.data.url.path',
        '.*.*.*.*.request.url',
      ].sort(),
    );
  });

  it('route が引けぬ頁は path を残さぬ固定の名（source は custom）になる', async () => {
    window.history.pushState({}, '', '/acme/projects/DEMO/nonexistent');
    sentryBrowserConfig({ config: {}, mixin: () => {} } as unknown as App);
    await endActiveSpan();
    window.history.pushState({}, '', '/secret-tenant/secret-page/secret-id-123');
    await endActiveSpan();

    const transactions = transactionsSent();
    expect(transactions.map((t) => t.transaction)).toEqual([
      UNKNOWN_ROUTE_NAME,
      UNKNOWN_ROUTE_NAME,
    ]);
    expect(transactions.map((t) => t.transaction_info?.source)).toEqual(['custom', 'custom']);
  });
});
