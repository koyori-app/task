import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { createPinia } from 'pinia';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Tenant } from '@/stores/tenant';
import TenantAuditLogs from '../TenantAuditLogs.vue';

enableAutoUnmount(afterEach);
afterEach(() => vi.unstubAllGlobals());

const alpha: Tenant = {
  id: 'alpha-uuid',
  display_id: 'alpha',
  name: 'Alpha',
  description: '',
  icon_url: '',
  owner_id: 'owner',
  require_2fa: false,
  membership: 'Owner',
};

const log = (id: string, overrides = {}) => ({
  id,
  actor_id: 'u-1',
  actor_type: 'user',
  actor: { id: 'u-1', username: 'sato', avatar_url: null },
  action: 'tenant.member.role.change',
  resource_type: 'user',
  resource_id: 'u-2',
  resource_user: null,
  tenant_id: alpha.id,
  metadata: { username: 'tanaka', before: 'Member', after: 'Admin' },
  ip_address: '203.0.113.42',
  user_agent: 'Mozilla/5.0',
  created_at: '2026-12-16T01:02:03Z',
  ...overrides,
});
const page = (logs: unknown[], next_cursor?: string) => Response.json({ logs, next_cursor });
const failure = () => Response.json({ message: 'error' }, { status: 500 });
const forbidden = (message: string) => Response.json({ message }, { status: 403 });

/** `responses` を呼ばれた順に返す。 */
async function render(
  responses: (Response | Promise<Response>)[],
  tenant: Partial<Tenant> = {},
  queryClient = new QueryClient(),
) {
  const request = vi.fn((_req: Request) => Promise.resolve(responses.shift() ?? failure()));
  vi.stubGlobal('fetch', request);
  const wrapper = mount(TenantAuditLogs, {
    props: { tenant: { ...alpha, ...tenant } },
    global: { plugins: [createPinia(), [VueQueryPlugin, { queryClient }]] },
  });
  await flushPromises();
  return { wrapper, request };
}

const button = (wrapper: VueWrapper, label: string) =>
  wrapper.findAll('button').find((item) => item.text() === label);
async function click(wrapper: VueWrapper, label: string) {
  await button(wrapper, label)!.trigger('click');
  await flushPromises();
}

describe('TenantAuditLogs', () => {
  it.each([
    ['the owner', {}],
    ['an Admin', { membership: 'Member', member_role: 'Admin' }],
  ] as const)('shows who did what, when and from where to %s', async (_name, role) => {
    const { wrapper, request } = await render([page([log('1')])], role);

    const row = wrapper.get('li');
    expect(row.get('time').attributes('datetime')).toBe('2026-12-16T01:02:03Z');
    expect(row.get('time').text()).toBe(new Date('2026-12-16T01:02:03Z').toLocaleString('ja-JP'));
    for (const text of [
      'sato',
      'ロールを変更',
      'tanaka',
      'Member → Admin',
      '203.0.113.42',
      'Mozilla/5.0',
    ]) {
      expect(row.text()).toContain(text);
    }
    expect(request.mock.calls[0]![0].url).toContain('/v1/tenants/alpha-uuid/audit-logs?limit=50');
    expect(button(wrapper, 'さらに読み込む')).toBeUndefined();
  });

  it('names the system when there is no actor, and omits a missing origin', async () => {
    const { wrapper } = await render([
      page([log('1', { actor_id: null, actor: null, ip_address: null, user_agent: null })]),
    ]);

    expect(wrapper.get('li').text()).toContain('システム');
    expect(wrapper.text()).not.toContain('IP アドレス');
    expect(wrapper.text()).not.toContain('User-Agent');
  });

  it.each([
    ['a Member', { membership: 'Member', member_role: 'Member' }],
    ['a Viewer', { membership: 'Member', member_role: 'Viewer' }],
    ['a guest', { membership: 'Guest' }],
  ] as const)('only explains the restriction to %s', async (_name, role) => {
    const { wrapper, request } = await render([page([log('1')])], role);

    expect(wrapper.get('[role="status"]').text()).toContain('オーナーと Admin だけ');
    expect(wrapper.find('li').exists()).toBe(false);
    expect(request).not.toHaveBeenCalled();
  });

  it('says there is nothing yet', async () => {
    const { wrapper } = await render([page([])]);
    expect(wrapper.text()).toContain('記録はまだありません。');
  });

  it('retries after a failure', async () => {
    const { wrapper } = await render([failure(), page([log('1')])]);
    expect(wrapper.get('[role="alert"]').text()).toContain('読み込めませんでした');

    await click(wrapper, '再試行');

    expect(wrapper.findAll('li')).toHaveLength(1);
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
  });

  it.each([
    ['rows', [log('1')]],
    ['an empty list', []],
  ])('reports a failed refresh of %s from the cache, and retries it', async (_name, cached) => {
    const queryClient = new QueryClient();
    const first = await render([page(cached)], {}, queryClient);
    first.wrapper.unmount();

    const responses = [failure(), page([log('2'), log('1')])];
    const { wrapper } = await render(responses, {}, queryClient);
    expect(wrapper.get('[role="alert"]').text()).toContain('最新の記録を読み込めませんでした');
    expect(wrapper.findAll('li')).toHaveLength(cached.length);
    expect(wrapper.text()).not.toContain('記録はまだありません。');

    await click(wrapper, '再試行');
    expect(wrapper.findAll('li')).toHaveLength(2);
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
  });

  it('does not load older rows on top of a stale list', async () => {
    const queryClient = new QueryClient();
    const first = await render([page([log('1')], 'c1')], {}, queryClient);
    first.wrapper.unmount();

    const { wrapper } = await render([failure(), page([log('2')], 'c2')], {}, queryClient);
    expect(button(wrapper, 'さらに読み込む')).toBeUndefined();

    await click(wrapper, '再試行');
    expect(wrapper.findAll('li')).toHaveLength(1);
    expect(button(wrapper, 'さらに読み込む')).toBeDefined();
  });

  it.each([
    ['forbidden', 'オーナーと Admin だけ', undefined],
    ['2fa-setup-required', '2 段階認証の設定が必要です', '/settings/security'],
  ])('explains a 403 %s instead of offering a retry', async (message, text, href) => {
    const queryClient = new QueryClient();
    for (const cached of [false, true]) {
      if (cached) {
        queryClient.clear();
        (await render([page([log('1')])], {}, queryClient)).wrapper.unmount();
      }
      const { wrapper } = await render([forbidden(message)], {}, queryClient);
      expect(wrapper.get('[role="status"]').text()).toContain(text);
      const links = wrapper.findAll('[role="status"] a').map((a) => a.attributes('href'));
      expect(links).toEqual(href ? [href] : []);
      expect(button(wrapper, '再試行')).toBeUndefined();
      expect(wrapper.find('li').exists()).toBe(false);
      wrapper.unmount();
    }
  });

  it('does not report a pending refresh as failed after the next page failed', async () => {
    const queryClient = new QueryClient();
    const pending = new Promise<Response>(() => {});
    const { wrapper } = await render([page([log('1')], 'c1'), failure(), pending], {}, queryClient);
    await click(wrapper, 'さらに読み込む');

    void queryClient.invalidateQueries();
    await flushPromises();
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    expect(wrapper.findAll('li')).toHaveLength(1);
  });

  it('appends the next page until there is none', async () => {
    let respond!: (response: Response) => void;
    const next = new Promise<Response>((resolve) => (respond = resolve));
    const { wrapper, request } = await render([page([log('1')], 'c1'), next]);

    await click(wrapper, 'さらに読み込む');
    expect(button(wrapper, '読み込み中…')!.attributes('disabled')).toBeDefined();
    respond(page([log('2')]));
    await flushPromises();

    expect(new URL(request.mock.calls[1]![0].url).searchParams.get('cursor')).toBe('c1');
    expect(wrapper.findAll('li')).toHaveLength(2);
    expect(button(wrapper, 'さらに読み込む')).toBeUndefined();
  });

  it('keeps the rows when the next page fails, and retries it', async () => {
    const { wrapper } = await render([page([log('1')], 'c1'), failure(), page([log('2')])]);

    await click(wrapper, 'さらに読み込む');
    expect(wrapper.findAll('li')).toHaveLength(1);
    expect(wrapper.get('[role="alert"]').text()).toContain('続きを読み込めませんでした');

    await click(wrapper, '再試行');
    expect(wrapper.findAll('li')).toHaveLength(2);
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
  });
});
