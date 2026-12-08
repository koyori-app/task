import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, describe, expect, it, vi } from 'vitest';

import DeveloperModeSection from '../DeveloperModeSection.vue';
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
};

/** PATCH /v1/auth/me を受け、release を呼ぶまで応答を止める。GET /me は応答しない（キャッシュから読む） */
function stubPatchMe(status = 200) {
  const bodies: unknown[] = [];
  let release = () => {};
  const gate = new Promise<void>((resolve) => (release = resolve));
  vi.stubGlobal(
    'fetch',
    vi.fn(async (req: Request) => {
      if (req.method !== 'PATCH') return new Promise<Response>(() => {});
      const body = (await req.clone().json()) as { developer_mode?: boolean };
      bodies.push(body);
      await gate;
      return new Response(
        JSON.stringify(status === 200 ? { ...user, ...body } : { message: 'internal' }),
        { status, headers: { 'Content-Type': 'application/json' } },
      );
    }),
  );
  return { bodies, release };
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
  const wrapper = mount(DeveloperModeSection, {
    global: { plugins: [pinia, [VueQueryPlugin, { queryClient }]] },
  });
  return { wrapper, queryClient, toggle: () => wrapper.get('[role="switch"]') };
}

describe('DeveloperModeSection', () => {
  it('me の値を表示し、取得前は操作できない', async () => {
    stubPatchMe();
    const on = mountSection({ ...user, developer_mode: true });
    await flushPromises();
    expect(on.toggle().attributes('aria-checked')).toBe('true');

    const loading = mountSection(undefined);
    await flushPromises();
    expect(loading.toggle().attributes('disabled')).toBeDefined();
  });

  it('切り替えると developer_mode だけを送り、応答で me と authStore を更新する', async () => {
    const { bodies, release } = stubPatchMe();
    const { toggle, queryClient } = mountSection(user);
    await flushPromises();

    await toggle().trigger('click');
    await flushPromises();
    // 送信中は操作できず、表示も変えない（楽観更新しない）
    expect(toggle().attributes('disabled')).toBeDefined();
    expect(toggle().attributes('aria-checked')).toBe('false');

    release();
    await flushPromises();
    expect(bodies).toEqual([{ developer_mode: true }]);
    expect(queryClient.getQueryData<typeof user>(meQueryOptions().queryKey)?.developer_mode).toBe(
      true,
    );
    expect(useAuthStore().user?.developer_mode).toBe(true);
    expect(toggle().attributes('aria-checked')).toBe('true');
    expect(toggle().attributes('disabled')).toBeUndefined();
  });

  it('失敗したら表示は元のままで、エラーを出す', async () => {
    const { release } = stubPatchMe(500);
    const { wrapper, toggle } = mountSection(user);
    await flushPromises();

    await toggle().trigger('click');
    release();
    await flushPromises();

    expect(toggle().attributes('aria-checked')).toBe('false');
    expect(useAuthStore().user?.developer_mode).toBe(false);
    expect(wrapper.get('[role="alert"]').text()).toBe(
      '保存できませんでした。時間をおいて再度お試しください。',
    );
  });
});
