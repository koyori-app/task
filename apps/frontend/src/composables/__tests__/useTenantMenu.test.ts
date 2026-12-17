import { defineComponent } from 'vue';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { toast } from '@koyori-app/ui-vue';
import { navigate } from 'vike/client/router';
import { useAuthStore } from '@/stores/auth';
import { useTenantStore, type Tenant } from '@/stores/tenant';
import { useTenantMenu } from '../useTenantMenu';

vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
vi.mock('@koyori-app/ui-vue', async (orig) => ({
  ...(await orig<typeof import('@koyori-app/ui-vue')>()),
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), dismiss: vi.fn() },
}));

enableAutoUnmount(afterEach);

const alpha: Tenant = {
  id: 'tenant-1',
  display_id: 'alpha',
  name: 'Alpha',
  description: '',
  icon_url: '',
  owner_id: 'owner-1',
  require_2fa: false,
  membership: 'Owner',
};
const beta: Tenant = { ...alpha, id: 'tenant-2', display_id: 'beta', name: 'Beta' };

/** `authUserId` を渡すと、その人でログイン済みの状態を作る。 */
function setup(
  tenant: Tenant | null,
  authUserId?: string,
  routeTenant = 'alpha',
  developerMode = false,
) {
  const pinia = createPinia();
  setActivePinia(pinia);
  if (authUserId) {
    useAuthStore().setUser({
      id: authUserId,
      email: 'owner@example.com',
      username: 'owner',
      email_verified: true,
      is_admin: false,
      is_suspended: false,
      totp_enabled: false,
      ...(developerMode ? { developer_mode: true } : {}),
    });
  }
  let menu!: ReturnType<typeof useTenantMenu>;
  mount(
    defineComponent({
      setup() {
        menu = useTenantMenu(() => tenant);
        return () => null;
      },
    }),
    {
      global: {
        plugins: [
          pinia,
          [
            VueQueryPlugin,
            {
              queryClient: new QueryClient({
                defaultOptions: { queries: { retry: false, gcTime: 0 } },
              }),
            },
          ],
        ],
        provide: {
          'vike-vue:usePageContext': {
            urlPathname: `/${routeTenant}`,
            routeParams: { tenant: routeTenant },
          },
        },
      },
    },
  );
  return menu;
}

const values = (menu: ReturnType<typeof useTenantMenu>) => menu.items.value.map((i) => i.value);

describe('useTenantMenu', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.stubGlobal(
      'fetch',
      vi.fn(() => new Promise(() => {})),
    );
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('has no items without a tenant', () => {
    expect(values(setup(null, 'owner-1'))).toEqual([]);
  });

  it('hides the members link from a project-only guest', () => {
    // Guest はメンバー一覧 API が 403 になるので、押せば必ず失敗する導線は出さない
    expect(values(setup({ ...alpha, membership: 'Guest' }, 'member-1'))).toEqual(['copy-id']);
  });

  it('keeps the members link for a tenant member', () => {
    expect(
      values(setup({ ...alpha, membership: 'Member', member_role: 'Member' }, 'member-1')),
    ).toEqual(['members', 'copy-id']);
  });

  it.each([
    ['the owner', { membership: 'Owner' }],
    ['an Admin', { membership: 'Member', member_role: 'Admin' }],
  ] as const)('shows the tenant settings, security and audit log links to %s', (_name, role) => {
    expect(values(setup({ ...alpha, ...role }))).toEqual([
      'settings',
      'security',
      'audit-logs',
      'members',
      'copy-id',
    ]);
  });

  it.each([
    ['a Member', { membership: 'Member', member_role: 'Member' }],
    ['a Viewer', { membership: 'Member', member_role: 'Viewer' }],
    ['a guest', { membership: 'Guest' }],
  ] as const)('hides the tenant settings, security and audit log links from %s', (_name, role) => {
    const items = values(setup({ ...alpha, ...role }, 'owner-1'));
    expect(items).not.toContain('settings');
    expect(items).not.toContain('security');
    expect(items).not.toContain('audit-logs');
  });

  it('navigates within the app for the tenant in the URL', () => {
    const assign = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const menu = setup(alpha, 'owner-1');

    menu.onSelect('settings');
    menu.onSelect('members');
    menu.onSelect('security');
    menu.onSelect('audit-logs');

    expect(navigate).toHaveBeenNthCalledWith(1, '/alpha/settings');
    expect(navigate).toHaveBeenNthCalledWith(2, '/alpha/settings/members');
    expect(navigate).toHaveBeenNthCalledWith(3, '/alpha/settings/security');
    expect(navigate).toHaveBeenNthCalledWith(4, '/alpha/settings/audit-logs');
    expect(assign).not.toHaveBeenCalled();
  });

  it.each([
    ['settings', '/beta/settings'],
    ['members', '/beta/settings/members'],
    ['security', '/beta/settings/security'],
    ['audit-logs', '/beta/settings/audit-logs'],
  ])('switches the tenant with client navigation for %s', (item, href) => {
    const assign = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const menu = setup(beta, 'owner-1');

    menu.onSelect(item);

    // 選択を更新し、共通レイアウトを保ったまま移動する
    expect(useTenantStore().selectedTenantId).toBe('tenant-2');
    expect(navigate).toHaveBeenCalledExactlyOnceWith(href);
    expect(assign).not.toHaveBeenCalled();
  });

  it('copies the display id and says so', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } });
    const menu = setup({ ...alpha, membership: 'Guest' }, 'member-1');

    menu.onSelect('copy-id');
    await flushPromises();

    expect(writeText).toHaveBeenCalledWith('alpha');
    expect(toast.success).toHaveBeenCalledWith('コピーしました');
    expect(toast.error).not.toHaveBeenCalled();
  });

  it('says the copy failed when the clipboard rejects', async () => {
    const writeText = vi.fn().mockRejectedValue(new Error('denied'));
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } });
    const menu = setup(alpha, 'owner-1');

    menu.onSelect('copy-id');
    await flushPromises();

    expect(toast.error).toHaveBeenCalledWith('コピーできませんでした');
    expect(toast.success).not.toHaveBeenCalled();
  });

  it('says the copy failed without the clipboard API', async () => {
    // 非 secure context では navigator.clipboard が無い
    vi.stubGlobal('navigator', { ...navigator, clipboard: undefined });
    const menu = setup(alpha, 'owner-1');

    menu.onSelect('copy-id');
    await flushPromises();

    expect(toast.error).toHaveBeenCalledWith('コピーできませんでした');
  });

  it('adds the tenant UUID copy only in developer mode', () => {
    expect(values(setup(alpha, 'owner-1'))).not.toContain('copy-uuid');
    expect(setup(alpha, 'owner-1', 'alpha', true).items.value.at(-1)).toEqual({
      value: 'copy-uuid',
      label: 'テナント ID をコピー',
    });
  });

  it.each([
    ['copy-uuid', 'tenant-1'],
    ['copy-id', 'alpha'],
  ])('copies the right id for %s', async (item, copied) => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } });
    const menu = setup(alpha, 'owner-1', 'alpha', true);

    menu.onSelect(item);
    await flushPromises();

    expect(writeText).toHaveBeenCalledExactlyOnceWith(copied);
  });
});
