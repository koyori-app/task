import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia, type Pinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent } from 'vue';

import { useResolvedTenantId } from '@/composables/useResolvedTenantId';
import { apiClient } from '@/lib/api';
import { useTenantStore, type Tenant } from '@/stores/tenant';

// createTenant の POST だけ差し替える。一覧は本物の api-vue-query（fetch）で取る
vi.mock('@/lib/api', () => ({
  apiClient: { GET: vi.fn(), POST: vi.fn() },
}));

enableAutoUnmount(afterEach);

const tenant = (n: number, displayId: string): Tenant => ({
  id: `tenant-${n}`,
  display_id: displayId,
  name: displayId,
  description: '',
  icon_url: '',
  owner_id: 'owner-1',
  require_2fa: false,
  membership: 'Owner',
});
const tenants = [tenant(1, 'alpha'), tenant(2, 'beta')];

type Reply = { resolve: (list: unknown, status?: number) => void; reject: (e: unknown) => void };
let replies: Reply[];
let fetchMock: ReturnType<typeof vi.fn>;
let pinia: Pinia;
let queryClient: QueryClient;

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

/** 一覧の GET を保留し、試験から 1 件ずつ返す */
function deferList() {
  fetchMock.mockImplementation(
    (request: Request) =>
      new Promise<Response>((resolve, reject) => {
        expect(new URL(request.url).pathname).toMatch(/\/v1\/tenants$/);
        replies.push({ resolve: (list, status) => resolve(json(list, status)), reject });
      }),
  );
}
/** 一覧の GET に毎回同じ応答を返す */
function replyList(list: unknown, status = 200) {
  fetchMock.mockImplementation(async () => json(list, status));
}
const listCalls = () => fetchMock.mock.calls.length;

/** 画面の部品と同じく、アプリ（pinia と QueryClient）の中で setup を走らせる */
function mountHost(setup: () => void = () => {}) {
  return mount(
    defineComponent({
      setup() {
        setup();
        return () => null;
      },
    }),
    { global: { plugins: [pinia, [VueQueryPlugin, { queryClient }]] } },
  );
}
function storeInApp() {
  mountHost();
  return useTenantStore();
}

describe('tenant store', () => {
  beforeEach(() => {
    pinia = createPinia();
    setActivePinia(pinia);
    queryClient = new QueryClient();
    replies = [];
    fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    vi.mocked(apiClient.POST).mockReset();
  });

  afterEach(() => {
    queryClient.clear();
    vi.unstubAllGlobals();
  });

  it('creates a tenant without refetching the list before navigation', async () => {
    vi.mocked(apiClient.POST).mockResolvedValue({
      data: tenants[1],
      response: new Response(null, { status: 201 }),
    });
    const store = storeInApp();

    const created = await store.createTenant({ name: 'Beta', display_id: 'beta' });

    expect(apiClient.POST).toHaveBeenCalledWith('/v1/tenants', {
      body: { name: 'Beta', display_id: 'beta' },
    });
    expect(listCalls()).toBe(0);
    expect(created).toEqual(tenants[1]);
  });

  it('surfaces a display id conflict based on the 409 response status', async () => {
    vi.mocked(apiClient.POST).mockResolvedValue({
      error: { message: 'backend wording may change' },
      response: new Response(null, { status: 409 }),
    });
    const store = storeInApp();

    await expect(store.createTenant({ name: 'Alpha', display_id: 'alpha' })).rejects.toThrow(
      'この表示IDはすでに使用されています',
    );
  });

  it('does not treat an internal conflict message as a duplicate without a 409 status', async () => {
    vi.mocked(apiClient.POST).mockResolvedValue({
      error: { message: 'conflict' },
      response: new Response(null, { status: 500 }),
    });
    const store = storeInApp();

    await expect(store.createTenant({ name: 'Alpha', display_id: 'alpha' })).rejects.toThrow(
      'テナントを作成できませんでした',
    );
  });

  it('loads /v1/tenants and selects the tenant from the route', async () => {
    replyList(tenants);
    const store = storeInApp();

    await store.loadTenants('beta');

    expect(listCalls()).toBe(1);
    expect(store.tenants).toEqual(tenants);
    expect(store.selectedTenant?.display_id).toBe('beta');
    expect(store.error).toBeNull();
  });

  it('does not fall back to another tenant when the route tenant does not exist', async () => {
    replyList(tenants);
    const store = storeInApp();
    store.selectTenant(tenants[0]);

    await store.loadTenants('missing');

    expect(store.tenants).toEqual(tenants);
    expect(store.selectedTenantId).toBeNull();
  });

  it.each(['beta', 'tenant-2', 'missing', undefined])(
    'uses the latest route %s while sharing an in-flight tenant request',
    async (latestRoute) => {
      deferList();
      const store = storeInApp();

      const firstRequest = store.loadTenants('alpha');
      store.selectTenant(tenants[1]);
      const latest = store.loadTenants(latestRoute);
      await flushPromises();
      expect(store.isLoading).toBe(true);
      expect(replies).toHaveLength(1);

      replies[0].resolve(tenants);
      await Promise.all([firstRequest, latest]);
      expect(store.selectedTenant?.display_id ?? null).toBe(
        latestRoute === 'missing' ? null : 'beta',
      );
      expect(store.isLoading).toBe(false);
    },
  );

  it('shares one GET between the rail, a later sidebar and the URL resolver', async () => {
    deferList();
    // レールと URL の解決は同時に、サイドバーは後から mount される
    mountHost(() => void useTenantStore().loadTenants('alpha'));
    let resolved!: ReturnType<typeof useResolvedTenantId>;
    mountHost(() => {
      resolved = useResolvedTenantId('alpha');
    });
    await flushPromises();
    replies[0].resolve(tenants);
    await flushPromises();
    mountHost(() => void useTenantStore().loadTenants('alpha'));
    await flushPromises();

    expect(listCalls()).toBe(1);
    expect(resolved.tenantId.value).toBe('tenant-1');
    expect(useTenantStore().selectedTenantId).toBe('tenant-1');
  });

  it('follows a URL change without refetching a fresh list', async () => {
    replyList(tenants);
    const store = storeInApp();
    await store.loadTenants('alpha');

    await store.loadTenants('beta');

    expect(listCalls()).toBe(1);
    expect(store.selectedTenant?.display_id).toBe('beta');
  });

  it('uses the first tenant when there is no route or persisted selection', async () => {
    replyList(tenants);
    const store = storeInApp();

    await store.loadTenants();

    expect(store.selectedTenantId).toBe('tenant-1');
  });

  it('drops a selection persisted by another account', async () => {
    replyList([tenant(3, 'gamma')]);
    const store = storeInApp();
    store.selectedTenantId = 'tenant-1';

    await store.loadTenants();

    expect(store.tenants.map((item) => item.id)).toEqual(['tenant-3']);
    expect(store.selectedTenantId).toBe('tenant-3');
  });

  it('represents an empty tenant membership without throwing', async () => {
    replyList([]);
    const store = storeInApp();

    await store.loadTenants();

    expect(store.tenants).toEqual([]);
    expect(store.selectedTenantId).toBeNull();
    expect(store.error).toBeNull();
  });

  it('clears tenant context on API failure and retries on the next load', async () => {
    replyList({ message: 'unauthorized' }, 401);
    const store = storeInApp();

    await store.loadTenants('alpha');

    expect(store.tenants).toEqual([]);
    expect(store.selectedTenantId).toBeNull();
    expect(store.error).toBe('テナント一覧を取得できませんでした');

    replyList(tenants);
    await store.loadTenants('alpha');

    expect(listCalls()).toBe(2);
    expect(store.error).toBeNull();
    expect(store.selectedTenant?.display_id).toBe('alpha');
  });

  it('shows a tenant joined through an invitation after refreshTenants', async () => {
    replyList(tenants);
    const store = storeInApp();
    await store.loadTenants('alpha');

    replyList([...tenants, tenant(3, 'gamma')]);
    await store.refreshTenants();

    expect(listCalls()).toBe(2);
    expect(store.tenants.map((item) => item.id)).toContain('tenant-3');
    expect(store.selectedTenantId).toBe('tenant-1');
  });

  it('does not touch a persisted selection until the list is used', async () => {
    replyList({ message: 'down' }, 503);
    const store = storeInApp();
    store.selectedTenantId = 'tenant-2';

    await queryClient
      .fetchQuery({
        queryKey: ['get', '/v1/tenants'],
        queryFn: () => Promise.reject(new Error('down')),
      })
      .catch(() => undefined);

    expect(store.selectedTenantId).toBe('tenant-2');
  });

  describe('removeTenant', () => {
    async function loaded(selected: number) {
      replyList(tenants);
      const store = storeInApp();
      await store.loadTenants();
      store.selectTenant(tenants[selected]);
      return store;
    }

    it.each([
      { remove: 'tenant-1', selected: 0, left: ['tenant-2'], next: 'tenant-2' },
      { remove: 'tenant-1', selected: 1, left: ['tenant-2'], next: 'tenant-2' },
      { remove: 'missing', selected: 0, left: ['tenant-1', 'tenant-2'], next: 'tenant-1' },
    ])(
      'removes $remove with tenant $selected selected',
      async ({ remove, selected, left, next }) => {
        const store = await loaded(selected);

        store.removeTenant(remove);

        expect(store.tenants.map((item) => item.id)).toEqual(left);
        expect(store.selectedTenantId).toBe(next);
      },
    );

    it('clears the selection when the last tenant is removed', async () => {
      replyList([tenants[0]]);
      const store = storeInApp();
      await store.loadTenants();

      store.removeTenant('tenant-1');

      expect(store.tenants).toEqual([]);
      expect(store.selectedTenantId).toBeNull();
    });

    it.each(['success', 'failure'])(
      'ignores a %s that started before the removal and follows the latest route',
      async (outcome) => {
        replyList(tenants);
        const store = storeInApp();
        await store.loadTenants('alpha');
        deferList();
        const refetch = queryClient.refetchQueries({ queryKey: ['get', '/v1/tenants'] });
        await flushPromises();
        store.removeTenant('tenant-1');
        const loading = store.loadTenants('beta');

        if (outcome === 'success') replies[0].resolve(tenants);
        else replies[0].resolve({ message: 'offline' }, 503);
        await Promise.all([refetch, loading]);

        // 再取得の失敗では前の一覧を出し続ける
        expect(store.tenants.map((item) => item.id)).toEqual(['tenant-2']);
        expect(store.selectedTenant?.display_id).toBe('beta');
        expect(store.error).toBeNull();
        expect(store.isLoading).toBe(false);
      },
    );
  });
});
