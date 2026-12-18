import { QueryClient, useQuery, VueQueryPlugin } from '@tanstack/vue-query';
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, getActivePinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, defineComponent, h, type MaybeRefOrGetter } from 'vue';

import { useTenantStore, type Tenant } from '@/stores/tenant';
import { useReauthGate } from '@/composables/useReauthGate';
import { REAUTH_RESUME_NOTICE } from '@/lib/one-time-notice';
import DeleteTenantDialog from '../DeleteTenantDialog.vue';

const { deleteTenant, fetchTenants, getReauthStatus, navigate, pageContext } = vi.hoisted(() => ({
  getReauthStatus: vi.fn(),
  deleteTenant: vi.fn(),
  fetchTenants: vi.fn(),
  navigate: vi.fn(),
  pageContext: { routeParams: { tenant: 'alpha' } as Record<string, string> },
}));

vi.mock('@/lib/api-vue-query', () => {
  const tenantsQueryOptions = () => ({
    queryKey: ['get', '/v1/tenants'],
    queryFn: fetchTenants,
    staleTime: Infinity,
  });
  return {
    apiClient: {
      useMutation: () => ({ mutateAsync: deleteTenant, isPending: { value: false } }),
    },
    fetchClient: { GET: getReauthStatus },
    tenantsQueryOptions,
    useTenantsQuery: (options?: { enabled?: MaybeRefOrGetter<boolean> }) =>
      useQuery({ ...tenantsQueryOptions(), enabled: options?.enabled ?? true }),
  };
});
vi.mock('@/lib/api', () => ({ apiClient: { GET: vi.fn() } }));
vi.mock('vike/client/router', () => ({ navigate }));
vi.mock('vike-vue/usePageContext', () => ({ usePageContext: () => pageContext }));

const tenant = (id: string): Tenant => ({
  id: `${id}-uuid`,
  display_id: id,
  name: id,
  description: '',
  icon_url: '',
  owner_id: 'owner',
  require_2fa: false,
  membership: 'Owner',
});
const alpha = tenant('alpha');
const beta = tenant('beta');
const gamma = tenant('gamma');
const listKey = ['get', '/v1/tenants'];

const Dialog = defineComponent({ template: '<div><slot /><slot name="actions" /></div>' });
const Button = defineComponent({
  props: { label: String, disabled: Boolean },
  template: '<button :disabled="disabled">{{ label }}</button>',
});
const Field = defineComponent({ template: '<div><slot /></div>' });
const Input = defineComponent({
  props: { onValueChange: Function },
  template: '<input @input="onValueChange?.($event.target.value)" />',
});

/** 設定画面と同じく、一覧に対象があるあいだだけダイアログを描画する。 */
const Page = defineComponent({
  setup() {
    const query = useQuery({ queryKey: listKey, queryFn: fetchTenants, staleTime: Infinity });
    const current = computed(() =>
      (query.data.value as Tenant[] | undefined)?.find((item) => item.id === alpha.id),
    );
    return () =>
      current.value ? h(DeleteTenantDialog, { open: true, tenant: current.value }) : null;
  },
});

const reauthStatus = (fresh: boolean) => ({
  data: {
    fresh,
    expires_at: null,
    remaining_secs: fresh ? 300 : null,
    window_secs: 300,
    methods: { password: true, passkey: false, oauth: [] },
  },
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((ok, ng) => {
    resolve = ok;
    reject = ng;
  });
  return { promise, resolve, reject };
}

let wrapper: VueWrapper;
let queryClient: QueryClient;

function mountPage(tenants: Tenant[]) {
  queryClient.setQueryData(listKey, tenants);
  wrapper = mount(Page, {
    global: {
      plugins: [getActivePinia()!, [VueQueryPlugin, { queryClient }]],
      stubs: { Dialog, Button, Field, Input, ReauthDialog: true },
    },
  });
  // store は一覧を QueryClient から読むので、アプリに入れた後に作る
  const store = useTenantStore();
  store.selectTenant(alpha);
  return store;
}

const deleteButton = () =>
  wrapper.findAll('button').find((item) => item.text() === 'テナントを削除')!;

async function submit(confirmation = 'alpha') {
  await wrapper.get('input').setValue(confirmation);
  await deleteButton().trigger('click');
  await flushPromises();
}

const cachedIds = () => queryClient.getQueryData<Tenant[]>(listKey)?.map((item) => item.id);

describe('DeleteTenantDialog', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    setActivePinia(createPinia());
    queryClient = new QueryClient();
    pageContext.routeParams = { tenant: 'alpha' };
    deleteTenant.mockResolvedValue(undefined);
    getReauthStatus.mockResolvedValue(reauthStatus(true));
    navigate.mockResolvedValue(undefined);
    fetchTenants.mockResolvedValue([beta, gamma]);
  });

  afterEach(() => {
    wrapper?.unmount();
    queryClient.clear();
    vi.restoreAllMocks();
  });

  it('removes the tenant and leaves the page although the list update unmounts the dialog', async () => {
    const store = mountPage([alpha, beta, gamma]);
    // 一覧に対象がまだ残っているうちに遷移する
    navigate.mockImplementation(async () => {
      expect(cachedIds()).toContain(alpha.id);
    });

    await submit();

    expect(deleteTenant).toHaveBeenCalledWith({ params: { path: { id: alpha.id } } });
    expect(store.tenants.map((item) => item.id)).toEqual([beta.id, gamma.id]);
    expect(store.selectedTenantId).toBe(beta.id);
    expect(navigate).toHaveBeenCalledExactlyOnceWith('/beta/my-tasks', {
      overwriteLastHistoryEntry: true,
    });
    expect(cachedIds()).toEqual([beta.id, gamma.id]);
    expect(wrapper.find('input').exists()).toBe(false);
  });

  it('finishes when a list refetch unmounts the dialog while the request is pending', async () => {
    const request = deferred<void>();
    deleteTenant.mockReturnValue(request.promise);
    const store = mountPage([alpha, beta]);
    await submit();

    queryClient.setQueryData(listKey, [beta]);
    await flushPromises();
    expect(wrapper.find('input').exists()).toBe(false);
    request.resolve();
    await flushPromises();

    // store はキャッシュ（削除後の取り直し）と同じ一覧を見る
    expect(store.tenants.map((item) => item.id)).toEqual(cachedIds());
    expect(cachedIds()).not.toContain(alpha.id);
    expect(navigate).toHaveBeenCalledExactlyOnceWith('/beta/my-tasks', {
      overwriteLastHistoryEntry: true,
    });
  });

  it('goes to the profile settings when no tenant is left', async () => {
    fetchTenants.mockResolvedValue([]);
    const store = mountPage([alpha]);

    await submit();

    expect(store.tenants).toEqual([]);
    expect(store.selectedTenantId).toBeNull();
    expect(navigate).toHaveBeenCalledExactlyOnceWith('/settings/profile', {
      overwriteLastHistoryEntry: true,
    });
  });

  it('does not move the user when they already left the deleted tenant', async () => {
    const request = deferred<void>();
    deleteTenant.mockReturnValue(request.promise);
    const store = mountPage([alpha, beta]);
    await submit();

    pageContext.routeParams = { tenant: 'gamma' };
    request.resolve();
    await flushPromises();

    expect(store.tenants.map((item) => item.id)).toEqual(cachedIds());
    expect(navigate).not.toHaveBeenCalled();
    expect(cachedIds()).not.toContain(alpha.id);
  });

  it('asks for a reauth first, and sends nothing when it is cancelled', async () => {
    getReauthStatus.mockResolvedValue(reauthStatus(false));
    mountPage([alpha, beta]);
    await submit();

    const gate = useReauthGate();
    expect(gate.state.resume).toEqual({ kind: 'delete-tenant', tenantId: alpha.id });
    expect(deleteTenant).not.toHaveBeenCalled();
    gate.finish(false);
    await flushPromises();

    // 入力を残したまま、閉じず、エラーも出さない
    expect(deleteTenant).not.toHaveBeenCalled();
    expect(wrapper.getComponent(DeleteTenantDialog).emitted('update:open')).toBeUndefined();
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    expect((wrapper.get('input').element as HTMLInputElement).value).toBe('alpha');

    await deleteButton().trigger('click');
    await flushPromises();
    gate.finish(true);
    await flushPromises();
    expect(deleteTenant).toHaveBeenCalledOnce();
  });

  it('sends nothing when the reauth status is unavailable', async () => {
    getReauthStatus.mockRejectedValue(new TypeError('Failed to fetch'));
    mountPage([alpha, beta]);
    await submit();

    expect(deleteTenant).not.toHaveBeenCalled();
    expect(wrapper.get('[role="alert"]').text()).toBe(
      '本人確認の状態を確かめられませんでした。時間をおいて再度お試しください。',
    );
  });

  it('reopens without deleting after a reauth through an external provider', async () => {
    window.sessionStorage.setItem(
      REAUTH_RESUME_NOTICE,
      JSON.stringify({ kind: 'delete-tenant', tenantId: alpha.id, via: 'github' }),
    );
    mountPage([alpha, beta]);
    await flushPromises();

    expect(wrapper.getComponent(DeleteTenantDialog).emitted('update:open')).toEqual([[true]]);
    expect(deleteTenant).not.toHaveBeenCalled();
  });

  it('does not send a request until the confirmation matches', async () => {
    mountPage([alpha, beta]);

    await submit('alph');

    expect(deleteButton().attributes()).toHaveProperty('disabled');
    expect(deleteTenant).not.toHaveBeenCalled();
  });

  it('keeps the tenant and the page when the request fails, and can retry', async () => {
    deleteTenant.mockRejectedValueOnce(new Error('offline'));
    const store = mountPage([alpha, beta]);

    await submit();

    expect(wrapper.text()).toContain('テナントを削除できませんでした');
    expect(store.tenants).toHaveLength(2);
    expect(store.selectedTenantId).toBe(alpha.id);
    expect(cachedIds()).toEqual([alpha.id, beta.id]);
    expect(navigate).not.toHaveBeenCalled();

    await deleteButton().trigger('click');
    await flushPromises();
    expect(navigate).toHaveBeenCalledOnce();
  });

  it('sends the request once and stays busy until the navigation ends', async () => {
    const request = deferred<void>();
    const navigation = deferred<void>();
    deleteTenant.mockReturnValue(request.promise);
    navigate.mockReturnValue(navigation.promise);
    mountPage([alpha, beta]);
    await submit();

    expect(deleteButton().attributes()).toHaveProperty('disabled');
    request.resolve();
    await flushPromises();
    expect(deleteButton().attributes()).toHaveProperty('disabled');

    navigation.resolve();
    await flushPromises();
    expect(deleteTenant).toHaveBeenCalledOnce();
  });

  it('reloads the destination when the client-side navigation fails', async () => {
    navigate.mockRejectedValue(new Error('chunk'));
    const replace = vi.spyOn(window.location, 'replace').mockImplementation(() => {});
    mountPage([alpha, beta]);

    await submit();

    expect(replace).toHaveBeenCalledExactlyOnceWith('/beta/my-tasks');
    expect(wrapper.text()).not.toContain('テナントを削除できませんでした');
  });

  it('does not wait for the list and drops a response that started before the deletion', async () => {
    const before = deferred<Tenant[]>();
    const after = deferred<Tenant[]>();
    mountPage([alpha, beta]);
    fetchTenants.mockReset();
    fetchTenants.mockReturnValueOnce(before.promise).mockReturnValue(after.promise);
    void queryClient.refetchQueries({ queryKey: listKey });

    await submit();
    expect(navigate).toHaveBeenCalledOnce();
    before.resolve([alpha, beta]);
    await flushPromises();

    expect(cachedIds()).toEqual([beta.id]);
    after.reject(new Error('offline'));
    await flushPromises();
    expect(cachedIds()).toEqual([beta.id]);
  });
});
