import * as Sentry from '@sentry/vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { App } from 'vue';
import { scrubUrls, sentryBrowserConfig } from '../../sentry.browser.config';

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

const SECRET_QUERY = '?token=secret-token';
const SECRET_FRAGMENT = '#secret-fragment';

const transactionsSent = () =>
  sent.envelopes.flatMap((envelope) => {
    const items = (envelope as [unknown, [{ type: string }, unknown][]])[1];
    return items.filter(([header]) => header.type === 'transaction').map(([, body]) => body);
  });

describe('sentryBrowserConfig のトランザクション（本物の SDK）', () => {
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

  it('トランザクションは捨てられずに送られ、URL のクエリとフラグメントは落ちる', async () => {
    sentryBrowserConfig({ config: {}, mixin: () => {} } as unknown as App);
    const client = Sentry.getClient();
    expect(client).toBeDefined();
    const dropped = vi.spyOn(client!, 'recordDroppedEvent');

    // init 直後は browserTracingIntegration の pageload span（idle span）が根として動いている
    const pageload = Sentry.getActiveSpan();
    expect(pageload).toBeDefined();
    const root = Sentry.getRootSpan(pageload!);
    root.updateName(`/auth/reset-password${SECRET_QUERY}${SECRET_FRAGMENT}`);
    Sentry.startSpan(
      {
        name: 'GET /api/v1/x',
        op: 'http.client',
        attributes: {
          'http.url': `https://task.example.com/api/v1/x${SECRET_QUERY}${SECRET_FRAGMENT}`,
          'http.query': SECRET_QUERY,
        },
      },
      () => {},
    );
    root.end();
    await Sentry.flush(2000);

    expect(dropped).not.toHaveBeenCalledWith('callback_error', 'transaction', expect.anything());
    const transactions = transactionsSent();
    expect(transactions).toHaveLength(1);
    // envelope のヘッダ（dynamicSamplingContext の trace）も送られるので、全体を見る
    const text = JSON.stringify(sent.envelopes);
    expect(text).toContain('/auth/reset-password');
    expect(text).toContain('/api/v1/x');
    expect(text).not.toContain('secret-token');
    expect(text).not.toContain('secret-fragment');
  });
});

describe('scrubUrls が降りる物', () => {
  it('素の object と配列の中の URL は掃き、class の実体・Map・関数には降りない', () => {
    class Holder {
      readonly config = Object.freeze({ url: `/a${SECRET_QUERY}` });
    }
    const holder = new Holder();
    const map = new Map([['k', `/a${SECRET_QUERY}`]]);
    const event = {
      request: { url: `https://task.example.com/p${SECRET_QUERY}${SECRET_FRAGMENT}` },
      breadcrumbs: [{ data: { to: `/x${SECRET_QUERY}` } }],
      bare: Object.assign(Object.create(null), { url: `/n${SECRET_QUERY}` }),
      sdkProcessingMetadata: {
        dynamicSamplingContext: { transaction: `/auth/reset-password${SECRET_QUERY}` },
        capturedSpanScope: holder,
        map,
      },
    };
    const scrubbed = scrubUrls(event);
    expect(scrubbed.request.url).toBe('https://task.example.com/p');
    expect(scrubbed.breadcrumbs[0]?.data.to).toBe('/x');
    expect(scrubbed.bare.url).toBe('/n');
    // envelope のヘッダに載る dynamicSamplingContext は掃く
    expect(scrubbed.sdkProcessingMetadata.dynamicSamplingContext.transaction).toBe(
      '/auth/reset-password',
    );
    // 凍った object に書けば TypeError になる。降りぬので投げず、中身も変わらぬ
    expect(scrubbed.sdkProcessingMetadata.capturedSpanScope).toBe(holder);
    expect(holder.config.url).toBe(`/a${SECRET_QUERY}`);
    expect(map.get('k')).toBe(`/a${SECRET_QUERY}`);
  });

  it('循環があっても止まる', () => {
    const node: Record<string, unknown> = { url: `/c${SECRET_QUERY}` };
    node.self = node;
    expect(scrubUrls(node).url).toBe('/c');
  });
});
