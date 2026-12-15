// SSR が表示用 ID から解いた UUID（`resolvedIds`）を渡したとき、テナント一覧・プロジェクト一覧の
// 解決を待たずにタスクを引くこと。一覧の解決は止めた代役にし、要求の URL と読み込み中の旗で見る。
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { defineComponent, ref } from 'vue';
import { mount, flushPromises } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import type { paths } from '@/generated/api';
import { useTaskDetail } from '../useTaskDetail';

const { TENANT_UUID, PROJECT_UUID, requests, fetchMock } = vi.hoisted(() => {
  const TENANT_UUID = '11111111-2222-3333-4444-555555555555';
  const PROJECT_UUID = '66666666-7777-8888-9999-aaaaaaaaaaaa';
  const requests: string[] = [];
  const fetchMock = async (input: Request) => {
    requests.push(new URL(input.url).pathname);
    const json = (body: unknown) =>
      new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } });
    if (input.url.endsWith('/tasks/ENG-1')) {
      return json({ id: 'task-1', title: 'タスク', status_id: 's', labels: [], description: null });
    }
    return json([]);
  };
  return { TENANT_UUID, PROJECT_UUID, requests, fetchMock };
});

vi.mock('@/lib/api-vue-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/api-vue-query')>();
  const { default: createFetchClient } = await import('openapi-fetch');
  const { createClient } = await import('@koyori-app/openapi-vue-query');
  const testFetchClient = createFetchClient<paths>({
    baseUrl: 'http://test.local/api',
    fetch: (req: Request) => fetchMock(req),
  });
  return {
    ...actual,
    fetchClient: testFetchClient,
    apiClient: createClient<paths>(testFetchClient),
  };
});

// 一覧の解決は終わらない（遅い一覧の代役）
vi.mock('@/composables/useResolvedTenantId', () => ({
  useResolvedTenantId: () => ({
    tenantId: ref(null),
    resolvedTenant: ref(null),
    isTenantNotFound: ref(false),
    isResolving: ref(true),
    isError: ref(false),
  }),
}));
vi.mock('@/composables/useResolvedProjectId', () => ({
  useResolvedProjectId: () => ({
    projectId: ref(null),
    isProjectNotFound: ref(false),
    isResolving: ref(true),
    isError: ref(false),
  }),
}));

const RESOLVED = {
  tenantDisplayId: 'acme',
  projectKey: 'ENG',
  tenantId: TENANT_UUID,
  projectId: PROJECT_UUID,
};
const TASK_PATH = `/api/v1/tenants/${TENANT_UUID}/projects/${PROJECT_UUID}/tasks/ENG-1`;

function mountWith(resolvedIds: typeof RESOLVED | null) {
  let detail!: ReturnType<typeof useTaskDetail>;
  const Host = defineComponent({
    setup() {
      detail = useTaskDetail({
        tenantDisplayId: 'acme',
        projectKey: 'ENG',
        taskId: 'ENG-1',
        resolvedIds: () => resolvedIds,
      });
      return () => null;
    },
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  mount(Host, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
  return () => detail;
}

describe('useTaskDetail の resolvedIds', () => {
  beforeEach(() => {
    requests.length = 0;
  });

  it('SSR が解いた UUID があれば、一覧の解決を待たずにタスクを引いて出す', async () => {
    const detail = mountWith(RESOLVED);
    await flushPromises();
    expect(requests).toContain(TASK_PATH);
    expect(detail().tenantId.value).toBe(TENANT_UUID);
    expect(detail().projectId.value).toBe(PROJECT_UUID);
    expect(detail().isLoading.value).toBe(false);
    expect(detail().displayTask.value?.title).toBe('タスク');
  });

  it('別の表示用 ID から解いた UUID は使わない', async () => {
    const detail = mountWith({ ...RESOLVED, tenantDisplayId: 'other' });
    await flushPromises();
    expect(requests).not.toContain(TASK_PATH);
    expect(detail().tenantId.value).toBeNull();
    expect(detail().isLoading.value).toBe(true);
  });

  it('渡さなければ、今までどおり一覧の解決を待つ', async () => {
    const detail = mountWith(null);
    await flushPromises();
    expect(requests).toHaveLength(0);
    expect(detail().isLoading.value).toBe(true);
  });
});
