// +data.ts (タスク説明の SSR KFM 描画と公開フォールバック) の契約テスト。
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PageContextServer } from 'vike/types';

import { renderDescription } from '@/lib/markup-renderer';
import { data } from '../+data';

const TENANT_UUID = '11111111-2222-3333-4444-555555555555';
const PROJECT_UUID = '66666666-7777-8888-9999-aaaaaaaaaaaa';
const TASK_UUID = 'bbbbbbbb-cccc-dddd-eeee-ffffffffffff';
const TASK_PATH = '/v1/tenants/by-display-id/acme/projects/by-key/ENG/tasks/ENG-42';
const PUBLIC_TASK_PATH = '/v1/public/acme/tasks/ENG-42';
const PUBLIC_PROJECT_PATH = '/v1/public/acme/projects/ENG';
const RESOLVED = {
  tenantDisplayId: 'acme',
  projectKey: 'ENG',
  tenantId: TENANT_UUID,
  projectId: PROJECT_UUID,
};
const ROUTE = { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-42' };
const DESCRIPTION = ['# 見出し', '', '**強調** と `code`', '', '関連: ENG-7'].join('\n');

function jsonResponse(body: unknown, status = 200, headers: Record<string, string> = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

type FetchCall = { url: string; cookie: string | null; authorization: string | null };

function stubBackend(
  overrides: {
    meStatus?: number;
    taskStatus?: number;
    publicStatus?: number;
    publicMessage?: string;
    description?: string | null;
    publicHeaders?: Record<string, string>;
  } = {},
) {
  const calls: FetchCall[] = [];
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = input instanceof Request ? input.url : input.toString();
      const path = new URL(url).pathname;
      const headers = new Headers(init?.headers);
      calls.push({
        url,
        cookie: headers.get('cookie'),
        authorization: headers.get('authorization'),
      });
      if (path === '/v1/auth/me') {
        return jsonResponse({ id: 'u1' }, overrides.meStatus ?? 200);
      }
      if (path === TASK_PATH) {
        if (overrides.taskStatus) return jsonResponse({}, overrides.taskStatus);
        return jsonResponse({
          id: TASK_UUID,
          tenant_id: TENANT_UUID,
          project_id: PROJECT_UUID,
          description: overrides.description === undefined ? DESCRIPTION : overrides.description,
        });
      }
      if (path === PUBLIC_TASK_PATH) {
        if (overrides.publicStatus)
          return jsonResponse(
            overrides.publicMessage ? { message: overrides.publicMessage } : {},
            overrides.publicStatus,
          );
        return jsonResponse(
          {
            id: TASK_UUID,
            tenant_id: TENANT_UUID,
            project_id: PROJECT_UUID,
            seq_id: 42,
            description: overrides.description === undefined ? DESCRIPTION : overrides.description,
          },
          200,
          overrides.publicHeaders ?? {},
        );
      }
      if (path === PUBLIC_PROJECT_PATH) {
        return jsonResponse(
          {
            id: PROJECT_UUID,
            tenant_id: TENANT_UUID,
            key: 'ENG',
            name: 'Engineering',
          },
          200,
          overrides.publicHeaders ?? {},
        );
      }
      if (path.startsWith('/v1/tenants/')) {
        if (overrides.publicStatus) return jsonResponse({}, overrides.publicStatus);
        return jsonResponse(
          {
            id: TASK_UUID,
            tenant_id: TENANT_UUID,
            project_id: PROJECT_UUID,
            seq_id: 42,
            description: overrides.description === undefined ? DESCRIPTION : overrides.description,
          },
          200,
        );
      }
      return jsonResponse({ message: 'not-found' }, 404);
    }),
  );
  return calls;
}

function pageContext(routeParams: Record<string, string> = ROUTE): PageContextServer {
  return {
    routeParams,
    headers: { cookie: 'session=secret-cookie' },
  } as unknown as PageContextServer;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('task description +data', () => {
  it('認証済みは by-display-id で引き、KFM を描画する', async () => {
    const calls = stubBackend();
    const result = await data(pageContext());
    const expected = await renderDescription(DESCRIPTION, {
      scope: `task-${TASK_UUID}`,
      taskRef: { tenant: 'acme' },
    });
    expect(result.mode).toBe('member');
    expect(result.descriptionHtml).toBe(expected);
    expect(result.descriptionSource).toBe(DESCRIPTION);
    expect(result.resolved).toEqual(RESOLVED);
    expect(new URL(calls[1]!.url).pathname).toBe(TASK_PATH);
    expect(calls[1]!.cookie).toBe('session=secret-cookie');
  });

  it('未認証は /public のタスクを読み、追加設定をヘッダーから取る', async () => {
    const calls = stubBackend({
      meStatus: 401,
      publicHeaders: { 'x-public-attachments': 'true', 'x-public-reviews': 'false' },
    });
    const result = await data(pageContext());
    expect(result.mode).toBe('public');
    if (result.mode !== 'public') return;
    expect(result.publicAccess).toEqual({ attachments: true, reviews: false });
    expect(result.task.id).toBe(TASK_UUID);
    expect(new URL(calls.at(-1)!.url).pathname).toBe(PUBLIC_TASK_PATH);
  });

  it('認証済みで by-display-id が 404 なら公開へ倒す', async () => {
    stubBackend({ taskStatus: 404 });
    const result = await data(pageContext());
    expect(result.mode).toBe('public');
  });

  it('認証済みで by-display-id が 403 なら匿名再試行しない', async () => {
    const calls = stubBackend({ taskStatus: 403 });
    const result = await data(pageContext());
    expect(result.mode).toBe('member');
    expect(calls.some((call) => call.url.includes('/v1/public/'))).toBe(false);
  });

  it('me が 500・429 なら公開へ倒さずエラーを返す', async () => {
    const calls = stubBackend({ meStatus: 500 });
    const result = await data(pageContext());
    expect(result.mode).toBe('error');
    expect(calls.some((call) => call.url.includes('/v1/public/'))).toBe(false);
  });

  it('UUID のタスクは公開のプロジェクトで解決してから get_task を使う', async () => {
    stubBackend({ meStatus: 401 });
    const result = await data(
      pageContext({ tenant: 'acme', projectKey: 'ENG', taskId: TASK_UUID }),
    );
    expect(result.mode).toBe('public');
  });

  describe('外部リンクの favicon', () => {
    // favicon の API は認証を要し、公開の画面では 401 になるので画像を出さない
    const LINKED = '[例](https://example.com/x)';

    it('未認証の公開（連番キーと UUID の両方の経路）では favicon を出さない', async () => {
      for (const taskId of ['ENG-42', TASK_UUID]) {
        stubBackend({ meStatus: 401, description: LINKED });
        const result = await data(pageContext({ tenant: 'acme', projectKey: 'ENG', taskId }));
        expect(result.mode).toBe('public');
        expect(result.descriptionHtml).toContain('href="https://example.com/x"');
        expect(result.descriptionHtml).not.toContain('kfm-link-favicon');
        expect(result.descriptionHtml).not.toContain('/api/v1/favicons/');
      }
    });

    it('対照: 認証済みの member の描画には favicon を出す', async () => {
      stubBackend({ description: LINKED });
      const result = await data(pageContext());
      expect(result.mode).toBe('member');
      expect(result.descriptionHtml).toContain('kfm-link-favicon');
    });
  });

  it('空・ドットセグメント・キー不一致は 404 のエラーにする', async () => {
    stubBackend();
    for (const params of [
      { tenant: '', projectKey: 'ENG', taskId: 'ENG-42' },
      { tenant: '..', projectKey: 'ENG', taskId: 'ENG-42' },
      { tenant: 'acme', projectKey: 'NOPE', taskId: 'ENG-42' },
    ]) {
      const result = await data(pageContext(params));
      expect(result.mode).toBe('error');
      if (result.mode === 'error') expect(result.status).toBe(404);
    }
  });

  it('公開の拒否はステータスを保つ', async () => {
    stubBackend({ meStatus: 401, publicStatus: 429 });
    const result = await data(pageContext());
    expect(result.mode).toBe('error');
    if (result.mode === 'error') expect(result.status).toBe(429);
  });

  it('未認証で非公開タスクが 404 でもサインインの導線を出すため unauthenticated を付ける', async () => {
    stubBackend({ meStatus: 401, publicStatus: 404 });
    const result = await data(pageContext());
    expect(result.mode).toBe('error');
    if (result.mode !== 'error') return;
    expect(result.status).toBe(404);
    expect(result.message).toBe('このタスクは閲覧できません。');
    expect(result.unauthenticated).toBe(true);
  });

  it('停止中のアカウントにはサインインの導線を付けない', async () => {
    stubBackend({ meStatus: 403, publicStatus: 403, publicMessage: 'account-suspended' });
    const result = await data(pageContext());
    expect(result.mode).toBe('error');
    if (result.mode !== 'error') return;
    expect(result.message).toBe('このアカウントは停止されています。');
    expect(result.unauthenticated).toBeUndefined();
  });

  it('認証済みの 403 には unauthenticated を付けない', async () => {
    stubBackend({ taskStatus: 404, publicStatus: 403 });
    const result = await data(pageContext());
    expect(result.mode).toBe('error');
    if (result.mode !== 'error') return;
    expect(result.unauthenticated).toBeUndefined();
  });

  it('本文長上限: 100000 文字ちょうどは描画し、超過は null', async () => {
    stubBackend({ description: 'a'.repeat(100_000) });
    const atLimit = await data(pageContext());
    expect(atLimit.descriptionHtml).not.toBeNull();

    stubBackend({ description: 'a'.repeat(100_001) });
    const over = await data(pageContext());
    expect(over.descriptionHtml).toBeNull();
    expect(over.descriptionSource).toBeNull();
  });

  it('取得には SSR 予算 (3 秒) の signal を渡す', async () => {
    const budgetSignal = AbortSignal.timeout(999_999);
    const timeoutSpy = vi.spyOn(AbortSignal, 'timeout').mockReturnValue(budgetSignal);
    stubBackend();
    await data(pageContext());
    expect(timeoutSpy).toHaveBeenCalledWith(3000);
    timeoutSpy.mockRestore();
  });
});
