import { QueryClient, useQuery, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, defineComponent, h } from 'vue';

import { ReauthStatusError } from '@/composables/useReauthGate';
import type { Tenant } from '@/stores/tenant';
import TenantSettingsSecurity from '../TenantSettingsSecurity.vue';

const mocks = vi.hoisted(() => ({
  require2fa: vi.fn(),
  revoke: vi.fn(),
  withReauth: vi.fn(),
  useTenantReauth: vi.fn(),
}));

vi.mock('@/lib/api-vue-query', () => ({
  apiClient: {
    useMutation: (_method: string, path: string) => ({
      mutateAsync: path.endsWith('/require-2fa') ? mocks.require2fa : mocks.revoke,
    }),
  },
}));
vi.mock('@/composables/useTenantReauth', async (orig) => ({
  ...(await orig<typeof import('@/composables/useTenantReauth')>()),
  useTenantReauth: mocks.useTenantReauth,
}));

enableAutoUnmount(afterEach);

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
const beta: Tenant = { ...alpha, id: 'beta-uuid', display_id: 'beta', name: 'Beta' };
const listKey = ['get', '/v1/tenants'];

const admin = { membership: 'Member', member_role: 'Admin' } as const;

let wrapper: VueWrapper;
let queryClient: QueryClient;

/** 実際のページと同じく、一覧のキャッシュの行を prop に渡す。 */
function render(tenant: Partial<Tenant> = {}) {
  queryClient = new QueryClient();
  queryClient.setQueryData(listKey, [{ ...alpha, ...tenant }, beta]);
  const Page = defineComponent({
    setup() {
      const query = useQuery<Tenant[]>({
        queryKey: listKey,
        queryFn: () => new Promise(() => {}),
        staleTime: Infinity,
      });
      const current = computed(() => query.data.value!.find((item) => item.id === alpha.id)!);
      return () => h(TenantSettingsSecurity, { tenant: current.value });
    },
  });
  wrapper = mount(Page, {
    attachTo: document.body,
    global: {
      plugins: [[VueQueryPlugin, { queryClient }]],
      stubs: { ReauthDialog: true },
    },
  });
}

const toggle = () => wrapper.get('[role="switch"]');
const checked = () => toggle().attributes('aria-checked');
const button = (label: string, root: string) =>
  wrapper
    .get(root)
    .findAll('button')
    .find((item) => item.text() === label)!;
const openDialog = () => wrapper.find('dialog[open]');
const alert = () => wrapper.find('[role="alert"]');
const status = () => wrapper.find('[role="status"]');

async function click(target: { trigger: (event: string) => Promise<void> }) {
  await target.trigger('click');
  await flushPromises();
}
const confirm = (label: string) => click(button(label, 'dialog[open]'));
const askRevoke = () => click(button('すべて失効', 'section:last-of-type'));

const apiError = (code: number, message: string) => ({
  message: 'OpenAPI request failed',
  error: { message },
  response: { status: code },
});

beforeEach(() => {
  vi.resetAllMocks();
  mocks.useTenantReauth.mockReturnValue({ withReauth: mocks.withReauth });
  mocks.withReauth.mockImplementation(async (op: () => Promise<unknown>) => {
    await op();
    return true;
  });
  mocks.require2fa.mockImplementation(async ({ body }: { body: { enabled: boolean } }) => ({
    ...alpha,
    require_2fa: body.enabled,
  }));
  mocks.revoke.mockResolvedValue(undefined);
});

describe('TenantSettingsSecurity', () => {
  it.each([
    ['オーナー', { membership: 'Owner' }],
    ['Admin', admin],
  ] as const)('%s に 2 つの操作を出す', (_name, role) => {
    render(role);
    expect(wrapper.findAll('h2').map((item) => item.text())).toEqual(
      expect.arrayContaining(['2 段階認証の必須化', 'API トークンの一括失効']),
    );
    expect(toggle().attributes()).not.toHaveProperty('disabled');
    expect(wrapper.text()).not.toContain('オーナーと Admin だけです');
  });

  it.each([
    ['Member', { membership: 'Member', member_role: 'Member' }],
    ['Viewer', { membership: 'Member', member_role: 'Viewer' }],
    ['ゲスト', { membership: 'Guest', require_2fa: null }],
  ] as const)('%s には注記だけを出す', (_name, role) => {
    render(role);
    expect(status().text()).toContain('テナントのオーナーと Admin だけです');
    expect(wrapper.findAll('section, button, dialog')).toHaveLength(0);
  });

  it('有効化は確認で押すまで送らず、応答の値を一覧のその行にだけ反映する', async () => {
    render();
    await click(toggle());
    expect(mocks.withReauth).not.toHaveBeenCalled();
    expect(checked()).toBe('false');
    await confirm('キャンセル');
    expect(openDialog().exists()).toBe(false);
    expect(mocks.require2fa).not.toHaveBeenCalled();

    await click(toggle());
    await confirm('必須にする');

    expect(mocks.require2fa).toHaveBeenCalledExactlyOnceWith({
      params: { path: { tenant_id: alpha.id } },
      body: { enabled: true },
    });
    expect(queryClient.getQueryData<Tenant[]>(listKey)!.map((item) => item.require_2fa)).toEqual([
      true,
      false,
    ]);
    expect(checked()).toBe('true');
    expect(openDialog().exists()).toBe(false);
    expect(status().text()).toBe('2 段階認証を必須にしました。');
  });

  it('無効化は確認を挟まずに送る', async () => {
    render({ require_2fa: true });
    await click(toggle());

    expect(mocks.withReauth).toHaveBeenCalledOnce();
    expect(mocks.require2fa).toHaveBeenCalledExactlyOnceWith({
      params: { path: { tenant_id: alpha.id } },
      body: { enabled: false },
    });
    expect(checked()).toBe('false');
    expect(status().text()).toBe('2 段階認証の必須化をやめました。');
  });

  it('本人確認を取り消したら送らず、何も知らせず、確認に戻る', async () => {
    mocks.withReauth.mockResolvedValue(false);
    render();
    await click(toggle());
    await confirm('必須にする');

    expect(mocks.require2fa).not.toHaveBeenCalled();
    expect(checked()).toBe('false');
    expect(alert().exists()).toBe(false);
    expect(status().exists()).toBe(false);
    expect(openDialog().text()).toContain('2 段階認証を必須にしますか？');
    expect(button('必須にする', 'dialog[open]').attributes()).not.toHaveProperty('disabled');
  });

  it('無効化の本人確認を取り消すと、スイッチは入ったまま', async () => {
    mocks.withReauth.mockResolvedValue(false);
    render({ require_2fa: true });
    await click(toggle());

    expect(mocks.require2fa).not.toHaveBeenCalled();
    expect(checked()).toBe('true');
    expect(alert().exists()).toBe(false);
    expect(status().exists()).toBe(false);
  });

  it('一括失効は確認で押すまで送らず、このテナントの ID を渡す', async () => {
    render(admin);
    await askRevoke();
    await confirm('キャンセル');
    expect(mocks.withReauth).not.toHaveBeenCalled();

    await askRevoke();
    await confirm('すべて失効');

    expect(mocks.withReauth).toHaveBeenCalledOnce();
    expect(mocks.revoke).toHaveBeenCalledExactlyOnceWith({
      body: { confirm_tenant_id: alpha.id },
    });
    expect(openDialog().exists()).toBe(false);
    expect(status().text()).toBe('API トークンを失効しました。');
  });

  const operations = [
    [
      '有効化',
      false,
      async () => {
        await click(toggle());
        await confirm('必須にする');
      },
      '2 段階認証の設定を変更できたか、確かめられませんでした。',
    ],
    [
      '無効化',
      true,
      () => click(toggle()),
      '2 段階認証の設定を変更できたか、確かめられませんでした。',
    ],
    [
      '一括失効',
      true,
      async () => {
        await askRevoke();
        await confirm('すべて失効');
      },
      'API トークンを失効できませんでした。',
    ],
  ] as const;

  it.each(operations)(
    '%s が 2fa-setup-required なら、2 段階認証の設定へ案内する',
    async (_name, require2fa, operate) => {
      const error = apiError(403, '2fa-setup-required');
      mocks.require2fa.mockRejectedValue(error);
      mocks.revoke.mockRejectedValue(error);
      render({ require_2fa: require2fa });
      await operate();

      expect(alert().text()).toContain('あなた自身の 2 段階認証の設定が必要です');
      expect(alert().get('a').attributes('href')).toBe('/settings/security');
      expect(checked()).toBe(String(require2fa));
      expect(openDialog().exists()).toBe(false);
    },
  );

  it.each(
    operations.flatMap(([name, require2fa, operate, text]) =>
      [apiError(403, 'forbidden'), apiError(500, 'x'), new TypeError('Failed to fetch')].map(
        (error) => ({ name, require2fa, operate, text, error }),
      ),
    ),
  )('$name のほかの失敗は汎用の文だけを出す', async ({ require2fa, operate, text, error }) => {
    mocks.require2fa.mockRejectedValue(error);
    mocks.revoke.mockRejectedValue(error);
    render({ require_2fa: require2fa });
    await operate();

    expect(alert().text()).toContain(text);
    expect(alert().find('a').exists()).toBe(false);
    expect(checked()).toBe(String(require2fa));
    expect(openDialog().exists()).toBe(false);
    expect(toggle().attributes()).not.toHaveProperty('disabled');
  });

  it('本人確認の状態を確かめられなければ、そう知らせる', async () => {
    mocks.withReauth.mockRejectedValue(new ReauthStatusError());
    render({ require_2fa: true });
    await click(toggle());

    expect(alert().text()).toBe(
      '本人確認の状態を確かめられませんでした。時間をおいて再度お試しください。',
    );
  });

  it('送っている間は押せず、確認も閉じず、1 回しか送らない', async () => {
    let resolve!: () => void;
    mocks.revoke.mockReturnValue(new Promise<void>((ok) => (resolve = ok)));
    render();
    await askRevoke();
    const submit = button('すべて失効', 'dialog[open]');
    // 描き直しの前の 2 度押し
    submit.element.click();
    submit.element.click();
    await flushPromises();

    expect(toggle().attributes()).toHaveProperty('disabled');
    expect(button('すべて失効', 'section:last-of-type').attributes()).toHaveProperty('disabled');
    expect(submit.attributes()).toHaveProperty('disabled');
    await wrapper.get('dialog[open]').trigger('cancel');
    expect(openDialog().exists()).toBe(true);

    resolve();
    await flushPromises();
    expect(mocks.revoke).toHaveBeenCalledOnce();
    expect(toggle().attributes()).not.toHaveProperty('disabled');
  });

  it('連携で確かめて戻ったら、案内だけを出して何も送らない', async () => {
    render();
    expect(mocks.useTenantReauth).toHaveBeenCalledExactlyOnceWith(
      { kind: 'tenant-security', tenantId: alpha.id },
      '/alpha/settings/security',
      expect.any(Function),
    );
    mocks.useTenantReauth.mock.calls[0]![2]();
    await flushPromises();

    expect(status().text()).toBe('本人確認ができました。もう一度操作してください。');
    expect(openDialog().exists()).toBe(false);
    expect(mocks.withReauth).not.toHaveBeenCalled();
  });
});
