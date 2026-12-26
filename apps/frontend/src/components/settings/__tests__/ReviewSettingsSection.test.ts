import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, describe, expect, it, vi } from 'vitest';

import ReviewSettingsSection from '../ReviewSettingsSection.vue';
import type { components } from '@/generated/api';
import { meQueryOptions } from '@/lib/api-vue-query';
import { useAuthStore } from '@/stores/auth';

enableAutoUnmount(afterEach);
afterEach(() => vi.unstubAllGlobals());

const user: components['schemas']['UserResponse'] = {
  id: '00000000-0000-0000-0000-000000000001',
  username: 'tester',
  email: 'tester@example.com',
  email_verified: true,
  is_admin: false,
  is_suspended: false,
  totp_enabled: false,
  has_password: true,
  bio: null,
  avatar_url: null,
  developer_mode: false,
  review_auto_approve: true,
  review_auto_request_changes: true,
};

const json = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

/** GET /v1/auth/me はその時点の値を返し、PATCH は release を呼ぶまで止める。 */
function stubMe(options: { patchStatus?: number; initial?: Partial<typeof user> } = {}) {
  const bodies: Record<string, unknown>[] = [];
  let current = { ...user, ...options.initial };
  let release = () => {};
  const gate = new Promise<void>((resolve) => (release = resolve));
  vi.stubGlobal(
    'fetch',
    vi.fn(async (req: Request) => {
      if (req.method === 'PATCH') {
        const body = (await req.clone().json()) as Record<string, unknown>;
        bodies.push(body);
        await gate;
        if (options.patchStatus && options.patchStatus !== 200) {
          return json({ message: 'internal' }, options.patchStatus);
        }
        current = { ...current, ...body } as typeof user;
        return json(current);
      }
      return json(current);
    }),
  );
  return { bodies, release, current: () => current };
}

function mountSection(me: components['schemas']['UserResponse'] | undefined) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity }, mutations: { retry: false } },
  });
  if (me) {
    queryClient.setQueryData(meQueryOptions().queryKey, me);
    useAuthStore().setUser(me);
  }
  const wrapper = mount(ReviewSettingsSection, {
    global: { plugins: [pinia, [VueQueryPlugin, { queryClient }]] },
  });
  const toggles = () => wrapper.findAll('[role="switch"]');
  return {
    wrapper,
    queryClient,
    requestToggle: () => toggles()[0],
    approveToggle: () => toggles()[1],
  };
}

describe('ReviewSettingsSection', () => {
  it('me の値を表示し、取得前と旧応答では操作できない', async () => {
    // 取得前の状態を見るため、GET は応答させない
    vi.stubGlobal(
      'fetch',
      vi.fn(() => new Promise(() => {})),
    );
    const { requestToggle, approveToggle } = mountSection({
      ...user,
      review_auto_approve: false,
    });
    await flushPromises();
    expect(requestToggle().attributes('aria-checked')).toBe('true');
    expect(approveToggle().attributes('aria-checked')).toBe('false');
    expect(approveToggle().attributes('disabled')).toBeUndefined();

    const loading = mountSection(undefined);
    await flushPromises();
    for (const toggle of loading.wrapper.findAll('[role="switch"]')) {
      expect(toggle.attributes('disabled')).toBeDefined();
    }

    // 旧サーバーの応答には 2 値が無い。設定できたように見せない
    const legacy = { ...user } as Partial<typeof user>;
    delete legacy.review_auto_approve;
    delete legacy.review_auto_request_changes;
    const old = mountSection(legacy as components['schemas']['UserResponse']);
    await flushPromises();
    for (const toggle of old.wrapper.findAll('[role="switch"]')) {
      expect(toggle.attributes('disabled')).toBeDefined();
    }
  });

  it('切り替えたキーだけを送り、応答で me と authStore を更新する', async () => {
    const { bodies, release } = stubMe();
    const { requestToggle, approveToggle, queryClient } = mountSection({
      ...user,
      review_auto_approve: false,
    });
    await flushPromises();

    // 承認を ON にする
    await approveToggle().trigger('click');
    await flushPromises();
    // 送信中は操作できず、表示も変えない（楽観更新しない）
    expect(approveToggle().attributes('disabled')).toBeDefined();
    expect(requestToggle().attributes('disabled')).toBeDefined();
    expect(approveToggle().attributes('aria-checked')).toBe('false');

    release();
    await flushPromises();
    expect(bodies).toEqual([{ review_auto_approve: true }]);
    expect(
      queryClient.getQueryData<typeof user>(meQueryOptions().queryKey)?.review_auto_approve,
    ).toBe(true);
    expect(useAuthStore().user?.review_auto_approve).toBe(true);
    expect(approveToggle().attributes('aria-checked')).toBe('true');
    expect(approveToggle().attributes('disabled')).toBeUndefined();

    // 逆方向: 変更要求を OFF にする
    await requestToggle().trigger('click');
    await flushPromises();
    expect(bodies).toEqual([{ review_auto_approve: true }, { review_auto_request_changes: false }]);
    expect(
      queryClient.getQueryData<typeof user>(meQueryOptions().queryKey)?.review_auto_request_changes,
    ).toBe(false);
    expect(useAuthStore().user?.review_auto_request_changes).toBe(false);
    expect(requestToggle().attributes('aria-checked')).toBe('false');
  });

  it('保存中の連打で二重送信しない', async () => {
    const { bodies, release } = stubMe();
    const { approveToggle, requestToggle } = mountSection(user);
    await flushPromises();

    await approveToggle().trigger('click');
    await approveToggle().trigger('click');
    await requestToggle().trigger('click');
    await flushPromises();
    expect(bodies).toHaveLength(1);

    release();
    await flushPromises();
    expect(bodies).toHaveLength(1);
  });

  it('失敗したら表示は元のままでエラーを出し、me を再取得する', async () => {
    const { bodies, release } = stubMe({ patchStatus: 500 });
    const { wrapper, approveToggle, queryClient } = mountSection(user);
    await flushPromises();
    const fetchMock = globalThis.fetch as ReturnType<typeof vi.fn>;
    const getsBefore = fetchMock.mock.calls.filter(
      ([req]) => (req as Request).method === 'GET',
    ).length;

    await approveToggle().trigger('click');
    release();
    await flushPromises();

    expect(bodies).toEqual([{ review_auto_approve: false }]);
    expect(approveToggle().attributes('aria-checked')).toBe('true');
    expect(useAuthStore().user?.review_auto_approve).toBe(true);
    expect(
      queryClient.getQueryData<typeof user>(meQueryOptions().queryKey)?.review_auto_approve,
    ).toBe(true);
    expect(wrapper.get('[role="alert"]').text()).toBe(
      '保存できませんでした。時間をおいて再度お試しください。',
    );
    const getsAfter = fetchMock.mock.calls.filter(
      ([req]) => (req as Request).method === 'GET',
    ).length;
    expect(getsAfter).toBeGreaterThan(getsBefore);
  });

  it('保存前から飛んでいた古い me 取得の応答で、保存結果を上書きさせない', async () => {
    const { release } = stubMe();
    const { approveToggle, queryClient } = mountSection({ ...user, review_auto_approve: false });
    await flushPromises();

    let resolveStaleGet = (_: Response) => {};
    const staleGet = new Promise<Response>((resolve) => (resolveStaleGet = resolve));
    const fetchMock = globalThis.fetch as ReturnType<typeof vi.fn>;
    const original = fetchMock.getMockImplementation() as (req: Request) => Promise<Response>;
    fetchMock.mockImplementation(async (req: Request) => {
      if (req.method === 'GET') return staleGet;
      return original(req);
    });

    // 古い取得を飛ばし、その応答が届く前に保存を成功させる
    void queryClient.invalidateQueries({ queryKey: meQueryOptions().queryKey });
    await approveToggle().trigger('click');
    release();
    await flushPromises();

    // 古い応答（承認 OFF のまま）を後から届かせる
    resolveStaleGet(json({ ...user, review_auto_approve: false }));
    await flushPromises();

    expect(
      queryClient.getQueryData<typeof user>(meQueryOptions().queryKey)?.review_auto_approve,
    ).toBe(true);
    expect(approveToggle().attributes('aria-checked')).toBe('true');
  });
});
