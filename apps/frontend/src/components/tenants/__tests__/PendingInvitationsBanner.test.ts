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
const page = (
  invitations = [invitation],
  next_cursor: string | null = null,
  total = invitations.length,
) => ({
  invitations,
  total,
  next_cursor,
});
const firstPage = page(
  Array.from({ length: 20 }, (_, index) => ({
    ...invitation,
    id: String(index),
  })),
  'c1',
  21,
);

async function renderBanner(list: unknown = page(), respond?: () => Response | Promise<Response>) {
  const request = vi.fn((req: Request) => {
    if (req.method === 'GET') return Promise.resolve(list instanceof Response ? list : json(list));
    return Promise.resolve(respond?.() ?? json({}, 201));
  });
  vi.stubGlobal('fetch', request);
  const pinia = createPinia();
  const queryClient = new QueryClient({ defaultOptions: { queries: { gcTime: 0 } } });
  const wrapper = mount(PendingInvitationsBanner, {
    attachTo: document.body,
    global: { plugins: [pinia, [VueQueryPlugin, { queryClient }]] },
  });
  // store は QueryClient を読むので、アプリに入った後のものを差し替える
  const refreshTenants = vi
    .spyOn(useTenantStore(pinia), 'refreshTenants')
    .mockResolvedValue(undefined);
  await flushPromises();
  return {
    wrapper,
    refreshTenants,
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
  it('複数の招待を折りたたみ、展開して次の招待を読み込める', async () => {
    const assign = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const { wrapper, request, button, setList } = await renderBanner(firstPage);
    expect(wrapper.findAll('li')).toHaveLength(1);
    const toggle = button('他 20 件の招待を表示');
    expect(toggle.attributes('aria-expanded')).toBe('false');
    await toggle.trigger('click');
    expect(toggle.attributes('aria-expanded')).toBe('true');
    expect(wrapper.findAll('li')).toHaveLength(20);
    expect(wrapper.get('ul').classes()).toEqual(
      expect.arrayContaining(['max-h-64', 'overflow-y-auto']),
    );
    setList(page([firstPage.invitations[0]!, invitation], null, 21));
    await button('もっと見る').trigger('click');
    await flushPromises();
    const next = new URL(request.mock.calls[1]![0].url);
    expect(next.pathname).toBe('/api/v1/invitations');
    expect(next.searchParams.get('cursor')).toBe('c1');
    expect(next.searchParams.get('limit')).toBe('20');
    expect(wrapper.findAll('li')).toHaveLength(21);
    expect(wrapper.text()).not.toContain('もっと見る');
    await wrapper.findAll('li')[20]!.get('button').trigger('click');
    await flushPromises();
    expect(request.mock.calls.map(([req]) => req.method)).toEqual(['GET', 'GET', 'POST']);
    expect(new URL(request.mock.calls[2]![0].url).pathname).toBe(
      `/api/v1/invitations/${invitation.id}/accept`,
    );
    expect(assign).toHaveBeenCalledWith('/arctic');
  });

  it('次のページを読み込めないときは既存の招待を残し、同じ位置から再試行できる', async () => {
    const { wrapper, request, button, setList } = await renderBanner(firstPage);
    await button('他 20 件の招待を表示').trigger('click');
    setList(json({ message: 'unavailable' }, 500));
    await button('もっと見る').trigger('click');
    await flushPromises();
    expect(wrapper.findAll('li')).toHaveLength(20);
    expect(wrapper.get('[role="alert"]').text()).toBe('続きを読み込めませんでした。');
    setList(page([invitation], null, 21));
    await button('もう一度読み込む').trigger('click');
    await flushPromises();
    expect(
      request.mock.calls.slice(1).map(([req]) => new URL(req.url).searchParams.get('cursor')),
    ).toEqual(['c1', 'c1']);
    expect(wrapper.findAll('li')).toHaveLength(21);
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
  });

  it('承諾中は展開中のすべての操作を止める', async () => {
    const response = Promise.withResolvers<Response>();
    const { wrapper, button } = await renderBanner(firstPage, () => response.promise);
    await button('他 20 件の招待を表示').trigger('click');
    await button('参加する').trigger('click');
    expect(button('折りたたむ').element.disabled).toBe(true);
    expect(button('もっと見る').element.disabled).toBe(true);
    expect(wrapper.findAll('button').every((control) => control.element.disabled)).toBe(true);
    response.resolve(json({}, 500));
    await flushPromises();
    expect(button('もっと見る').element.disabled).toBe(false);
  });

  it.each([[page([])], [{ message: 'unexpected' }]])(
    '使える招待が無いときは表示しない（%j）',
    async (list) => {
      const { wrapper } = await renderBanner(list);
      expect(wrapper.text()).toBe('');
      expect(wrapper.find('ul').exists()).toBe(false);
    },
  );

  it('招待を表示し、承諾すると参加先へ移動する', async () => {
    const assign = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const withImage = { ...invitation, tenant_icon_url: 'https://example.com/tenant-icon.png' };
    const { wrapper, button, request } = await renderBanner(page([withImage]));
    expect(wrapper.text()).toContain('北極チーム に招待されています');
    expect(wrapper.text()).toContain('sato さんから · Admin');
    expect(wrapper.text()).toContain('🧊');
    expect(wrapper.find('img').exists()).toBe(false);
    expect(wrapper.find('button[aria-expanded]').exists()).toBe(false);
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
    const { wrapper, button, setList, refreshTenants, request } = await renderBanner(page(), () =>
      json({}, status),
    );
    setList(page([]));
    await button('参加する').trigger('click');
    await flushPromises();
    expect(request.mock.calls.map(([req]) => req.method)).toEqual(['GET', 'POST', 'GET']);
    expect(wrapper.find('li').exists()).toBe(false);
    const alert = wrapper.get('[role="alert"]');
    expect(alert.text()).toContain(message);
    expect(refreshTenants).toHaveBeenCalledTimes(status === 409 ? 1 : 0);
    await wrapper.get('button[aria-label="閉じる"]').trigger('click');
    expect(wrapper.text()).toBe('');
  });

  it('承諾の一時障害では一覧から再試行できる', async () => {
    const assign = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const respond = vi.fn().mockReturnValueOnce(json({}, 500)).mockReturnValueOnce(json({}, 201));
    const { wrapper, request, button } = await renderBanner(page(), respond);
    await button('参加する').trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('参加できませんでした。');
    await button('参加する').trigger('click');
    await flushPromises();
    expect(request.mock.calls.map(([req]) => req.method)).toEqual(['GET', 'POST', 'POST']);
    expect(assign).toHaveBeenCalledWith('/arctic');
  });

  it.each([204, 404])('辞退が %s なら確認を閉じ、一覧を更新する', async (status) => {
    const { wrapper, button, setList, request } = await renderBanner(page(), () =>
      status === 204 ? new Response(null, { status }) : json({}, status),
    );
    await button('辞退').trigger('click');
    expect(wrapper.get('dialog').text()).toContain('「北極チーム」への招待を辞退します。');
    setList(page([]));
    await button('辞退する').trigger('click');
    await flushPromises();
    expect(request.mock.calls.map(([req]) => req.method)).toEqual(['GET', 'DELETE', 'GET']);
    expect(new URL(request.mock.calls[1]![0].url).pathname).toBe(
      `/api/v1/invitations/${invitation.id}`,
    );
    expect(wrapper.find('dialog').exists()).toBe(false);
    expect(wrapper.find('li').exists()).toBe(false);
  });

  it('展開中に辞退して残りが 1 件になると一覧を折りたたむ', async () => {
    const remaining = { ...invitation, id: 'second', tenant_name: '南極チーム' };
    const { wrapper, button, setList } = await renderBanner(
      page([invitation, remaining]),
      () => new Response(null, { status: 204 }),
    );
    await button('他 1 件の招待を表示').trigger('click');
    await button('辞退').trigger('click');
    setList(page([remaining]));
    await button('辞退する').trigger('click');
    await flushPromises();
    expect(wrapper.findAll('li')).toHaveLength(1);
    expect(wrapper.get('li').text()).toContain('南極チーム');
    expect(wrapper.get('ul').classes()).not.toContain('max-h-64');
    expect(wrapper.find('button[aria-expanded]').exists()).toBe(false);
  });

  it('辞退中は操作を止め、一時障害は確認ダイアログに表示する', async () => {
    const response = Promise.withResolvers<Response>();
    const { wrapper, button, request } = await renderBanner(firstPage, () => response.promise);
    await button('他 20 件の招待を表示').trigger('click');
    await button('辞退').trigger('click');
    await button('辞退する').trigger('click');
    expect(button('折りたたむ').element.disabled).toBe(true);
    expect(button('もっと見る').element.disabled).toBe(true);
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
