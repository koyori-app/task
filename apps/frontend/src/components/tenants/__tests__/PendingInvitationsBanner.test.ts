import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { createPinia } from 'pinia';
import { afterEach, describe, expect, it, vi } from 'vitest';

import PendingInvitationsBanner from '../PendingInvitationsBanner.vue';
import { useTenantStore } from '@/stores/tenant';

enableAutoUnmount(afterEach);
afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const invitation = {
  id: '11111111-1111-4111-8111-111111111111',
  tenant_name: '北極チーム',
  tenant_display_id: 'arctic',
  tenant_icon_emoji: '🧊',
  invited_by: 'sato',
  role: 'Admin',
};

const json = (body: unknown, status = 200) => Response.json(body, { status });

async function renderBanner(
  list: unknown = [invitation],
  respond?: () => Response | Promise<Response>,
) {
  const request = vi.fn((req: Request) => {
    if (req.method === 'GET') return Promise.resolve(list instanceof Response ? list : json(list));
    return Promise.resolve(respond?.() ?? json({}, 201));
  });
  vi.stubGlobal('fetch', request);
  const pinia = createPinia();
  const loadTenants = vi.spyOn(useTenantStore(pinia), 'loadTenants').mockResolvedValue(undefined);
  const queryClient = new QueryClient({ defaultOptions: { queries: { gcTime: 0 } } });
  const wrapper = mount(PendingInvitationsBanner, {
    attachTo: document.body,
    global: { plugins: [pinia, [VueQueryPlugin, { queryClient }]] },
  });
  await flushPromises();
  return {
    wrapper,
    loadTenants,
    queryClient,
    request,
    setList: (value: unknown) => {
      list = value;
    },
    button: (label: string) => {
      const button = wrapper.findAll('button').find((button) => button.text() === label);
      if (!button) throw new Error(`Button not found: ${label}`);
      return button;
    },
  };
}

describe('PendingInvitationsBanner', () => {
  it.each([[[]], [{ message: 'unexpected' }]])(
    '使える招待が無いときは表示しない（%j）',
    async (list) => {
      const { wrapper } = await renderBanner(list);
      expect(wrapper.text()).toBe('');
      expect(wrapper.find('ul').exists()).toBe(false);
    },
  );

  it('招待を表示し、承諾すると参加先へ移動する', async () => {
    const assign = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const { wrapper, button, request } = await renderBanner([
      { ...invitation, tenant_icon_url: 'https://example.com/tenant-icon.png' },
    ]);
    expect(wrapper.text()).toContain('北極チーム に招待されています');
    expect(wrapper.text()).toContain('sato さんから · Admin');
    expect(wrapper.text()).toContain('🧊');
    expect(wrapper.find('img').exists()).toBe(false);
    await button('参加する').trigger('click');
    await flushPromises();
    const req = request.mock.calls[1]![0];
    expect(req.method).toBe('POST');
    expect(new URL(req.url).pathname).toBe(`/api/v1/invitations/${invitation.id}/accept`);
    expect(assign).toHaveBeenCalledWith('/arctic');
  });

  it('一覧を取得できなければ案内を出さず、自動で再試行しない', async () => {
    const { wrapper, request, queryClient } = await renderBanner(
      json({ message: 'unavailable' }, 500),
    );
    expect(wrapper.text()).toBe('');
    expect(queryClient.isFetching()).toBe(0);
    expect(request).toHaveBeenCalledTimes(1);
  });

  it.each([
    [404, 'この招待は使えなくなっています。'],
    [409, '既にこのテナントのメンバーです。'],
    [410, '招待の期限が切れています。'],
  ])('承諾が %s なら一覧を更新し、理由は閉じるまで残す', async (status, message) => {
    const { wrapper, button, setList, loadTenants, request } = await renderBanner(
      [invitation],
      () => json({}, status),
    );
    setList([]);
    await button('参加する').trigger('click');
    await flushPromises();
    expect(request.mock.calls.map(([req]) => req.method)).toEqual(['GET', 'POST', 'GET']);
    expect(wrapper.find('li').exists()).toBe(false);
    const alert = wrapper.get('[role="alert"]');
    expect(alert.text()).toContain(message);
    expect(loadTenants).toHaveBeenCalledTimes(status === 409 ? 1 : 0);
    await wrapper.get('button[aria-label="閉じる"]').trigger('click');
    expect(wrapper.text()).toBe('');
  });

  it('承諾の一時障害では一覧から再試行できる', async () => {
    const assign = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const respond = vi.fn().mockReturnValueOnce(json({}, 500)).mockReturnValueOnce(json({}, 201));
    const { wrapper, request, button } = await renderBanner([invitation], respond);
    await button('参加する').trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('参加できませんでした。');
    await button('参加する').trigger('click');
    await flushPromises();
    expect(request.mock.calls.map(([req]) => req.method)).toEqual(['GET', 'POST', 'POST']);
    expect(assign).toHaveBeenCalledWith('/arctic');
  });

  it.each([204, 404])('辞退が %s なら確認を閉じ、一覧を更新する', async (status) => {
    const { wrapper, button, setList, request } = await renderBanner([invitation], () =>
      status === 204 ? new Response(null, { status }) : json({}, status),
    );
    await button('辞退').trigger('click');
    expect(wrapper.get('dialog').text()).toContain('「北極チーム」への招待を辞退します。');
    setList([]);
    await button('辞退する').trigger('click');
    await flushPromises();
    expect(request.mock.calls.map(([req]) => req.method)).toEqual(['GET', 'DELETE', 'GET']);
    expect(new URL(request.mock.calls[1]![0].url).pathname).toBe(
      `/api/v1/invitations/${invitation.id}`,
    );
    expect(wrapper.find('dialog').exists()).toBe(false);
    expect(wrapper.find('li').exists()).toBe(false);
  });

  it('辞退中は操作を止め、一時障害は確認ダイアログに表示する', async () => {
    const response = Promise.withResolvers<Response>();
    const { wrapper, button, request } = await renderBanner(
      [invitation, { ...invitation, id: 'second' }],
      () => response.promise,
    );
    await button('辞退').trigger('click');
    await button('辞退する').trigger('click');
    expect(wrapper.findAll('button').every((button) => button.element.disabled)).toBe(true);
    const dialog = wrapper.get('dialog');
    await dialog.trigger('cancel');
    await dialog.trigger('pointerdown');
    expect(dialog.element.open).toBe(true);
    response.resolve(json({}, 500));
    await flushPromises();
    expect(dialog.get('[role="alert"]').text()).toContain('招待を辞退できませんでした。');
    expect(button('辞退する').element.disabled).toBe(false);
    await button('キャンセル').trigger('click');
    expect(dialog.element.open).toBe(false);
    expect(request.mock.calls.map(([req]) => req.method)).toEqual(['GET', 'DELETE']);
  });
});
