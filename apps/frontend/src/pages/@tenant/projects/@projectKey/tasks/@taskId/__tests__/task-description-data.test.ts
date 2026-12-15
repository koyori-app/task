// +data.ts (タスク説明の SSR KFM 描画) の契約テスト。
// 最重要は「descriptionHtml が必ず renderDescription の出力そのものであること」——
// v-html へ入る値の唯一の供給源がサニタイズ済みサーバ描画であることの機械的な証明。
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PageContextServer } from 'vike/types';

import { renderDescription } from '@/lib/markup-renderer';
import { data } from '../+data';

const TENANT_UUID = '11111111-2222-3333-4444-555555555555';
const PROJECT_UUID = '66666666-7777-8888-9999-aaaaaaaaaaaa';
const TASK_UUID = 'bbbbbbbb-cccc-dddd-eeee-ffffffffffff';
const TASK_PATH = '/v1/tenants/by-display-id/acme/projects/by-key/ENG/tasks/ENG-42';
const RESOLVED = {
  tenantDisplayId: 'acme',
  projectKey: 'ENG',
  tenantId: TENANT_UUID,
  projectId: PROJECT_UUID,
};
const EMPTY = { descriptionHtml: null, descriptionSource: null, resolved: null };

const DESCRIPTION = [
  '# 見出し',
  '',
  '**強調** と `code`',
  '',
  '> [!NOTE]',
  '> callout 本文',
  '',
  '脚注あり[^1]',
  '',
  '[^1]: 脚注本文',
  '',
  '関連: ENG-7',
].join('\n');

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

type FetchCall = { url: string; cookie: string | null; signal: unknown };

/**
 * 表示用 ID で一度に引く口を返す fetch モック。backend は入れない・見えない・在らぬを 404 で返す。
 * 呼び出しの URL・cookie ヘッダ・signal を記録する。
 */
function stubBackend(overrides: { taskStatus?: number; description?: string | null } = {}) {
  const calls: FetchCall[] = [];
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = input instanceof Request ? input.url : input.toString();
      const headers = new Headers(init?.headers);
      calls.push({ url, cookie: headers.get('cookie'), signal: init?.signal });
      if (url.endsWith(TASK_PATH)) {
        if (overrides.taskStatus) return jsonResponse({}, overrides.taskStatus);
        return jsonResponse({
          id: TASK_UUID,
          tenant_id: TENANT_UUID,
          project_id: PROJECT_UUID,
          description: overrides.description === undefined ? DESCRIPTION : overrides.description,
        });
      }
      return jsonResponse({ message: 'not-found' }, 404);
    }),
  );
  return calls;
}

function pageContext(
  routeParams: Record<string, string> = { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-42' },
): PageContextServer {
  return {
    routeParams,
    headers: { cookie: 'session=secret-cookie' },
  } as unknown as PageContextServer;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('task description +data', () => {
  it('descriptionHtml は renderDescription(text, { scope: task-<uuid>, taskRef }) の出力そのもの', async () => {
    stubBackend();
    const result = await data(pageContext());
    const expected = await renderDescription(DESCRIPTION, {
      scope: `task-${TASK_UUID}`,
      taskRef: { tenant: 'acme' },
    });
    expect(result.descriptionHtml).toBe(expected);
    // scope が効いている証拠（脚注 id に task-<uuid> が付く）
    expect(result.descriptionHtml).toContain(`user-content-task-${TASK_UUID}-fn-`);
    // taskRef が効いている証拠（KEY-N が URL のテナントのタスク詳細へのリンクになる）
    expect(result.descriptionHtml).toContain(
      '<a href="/acme/projects/ENG/tasks/ENG-7" class="kfm-task-ref">ENG-7</a>',
    );
  });

  it('descriptionSource は renderDescription へ渡した本文そのもの (stale 照合キー)', async () => {
    stubBackend();
    const result = await data(pageContext());
    expect(result.descriptionSource).toBe(DESCRIPTION);
  });

  it('表示用 ID で引く口を 1 本だけ撃ち、リクエストの cookie を転送する', async () => {
    const calls = stubBackend();
    await data(pageContext());
    expect(calls.map((call) => new URL(call.url).pathname)).toEqual([TASK_PATH]);
    expect(calls[0]!.cookie).toBe('session=secret-cookie');
  });

  it('解いた UUID を client へ渡す（説明が無いときも）', async () => {
    stubBackend();
    expect((await data(pageContext())).resolved).toEqual(RESOLVED);

    stubBackend({ description: null });
    expect(await data(pageContext())).toEqual({
      descriptionHtml: null,
      descriptionSource: null,
      resolved: RESOLVED,
    });
  });

  it('表示用 ID は path の片として符号化する', async () => {
    const calls = stubBackend();
    await data(pageContext({ tenant: 'a/b', projectKey: 'E?G', taskId: 'E#1' }));
    expect(new URL(calls[0]!.url).pathname).toBe(
      '/v1/tenants/by-display-id/a%2Fb/projects/by-key/E%3FG/tasks/E%231',
    );
  });

  it('取得失敗・見えない (404) は null (プレーン表示へフォールバック)', async () => {
    stubBackend({ taskStatus: 500 });
    expect(await data(pageContext())).toEqual(EMPTY);

    stubBackend({ taskStatus: 404 });
    expect(await data(pageContext())).toEqual(EMPTY);

    // fetch 自体の失敗 (backend down) でも throw しない
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        throw new Error('ECONNREFUSED');
      }),
    );
    expect(await data(pageContext())).toEqual(EMPTY);
  });

  it('取得には SSR 予算 (3 秒) の signal を渡す', async () => {
    const budgetSignal = AbortSignal.timeout(999_999);
    const timeoutSpy = vi.spyOn(AbortSignal, 'timeout').mockReturnValue(budgetSignal);
    const calls = stubBackend();

    await data(pageContext());

    expect(timeoutSpy).toHaveBeenCalledTimes(1);
    expect(timeoutSpy).toHaveBeenCalledWith(3000);
    expect(calls).toHaveLength(1);
    expect(calls[0]!.signal).toBe(budgetSignal);
    timeoutSpy.mockRestore();
  });

  it('SSR 予算超過 (タイムアウト) は null へ倒す', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        throw new DOMException('The operation was aborted due to timeout', 'TimeoutError');
      }),
    );

    expect(await data(pageContext())).toEqual(EMPTY);
  });

  it('fetch 失敗は console.error で記録し null へ倒す', async () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        throw new Error('ECONNREFUSED');
      }),
    );
    expect(await data(pageContext())).toEqual(EMPTY);
    expect(errorSpy).toHaveBeenCalledWith(
      '[task-description-data] SSR data failed',
      expect.any(Error),
    );
    errorSpy.mockRestore();
  });

  it('本文長上限 (backend の MAX_DESCRIPTION_LEN): 100000 文字ちょうどは描画し、超過は null (プレーン表示) へ倒す', async () => {
    stubBackend({ description: 'a'.repeat(100_000) });
    const atLimit = await data(pageContext());
    expect(atLimit.descriptionHtml).not.toBeNull();
    expect(atLimit.descriptionSource).toHaveLength(100_000);

    stubBackend({ description: 'a'.repeat(100_001) });
    expect(await data(pageContext())).toEqual({
      descriptionHtml: null,
      descriptionSource: null,
      resolved: RESOLVED,
    });
  });

  it('tenant / project が見つからない (backend が 404) 場合は null', async () => {
    stubBackend();
    expect(
      await data(pageContext({ tenant: 'unknown', projectKey: 'ENG', taskId: 'ENG-42' })),
    ).toEqual(EMPTY);
    expect(
      await data(pageContext({ tenant: 'acme', projectKey: 'NOPE', taskId: 'ENG-42' })),
    ).toEqual(EMPTY);
  });
});
