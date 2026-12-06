import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia } from 'pinia';
import ProjectPage from '../+Page.vue';

vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
enableAutoUnmount(afterEach);
afterEach(() => vi.unstubAllGlobals());
beforeEach(() => window.history.replaceState(null, '', '/acme/projects/ENG/tasks'));

const tenant = { id: 'tenant-1', display_id: 'acme', name: '会社', membership: 'Owner' };
const project = {
  id: 'project-1',
  tenant_id: tenant.id,
  key: 'ENG',
  name: '開発',
  is_personal: false,
};
const projectBase = `/v1/tenants/${tenant.id}/projects/${project.id}`;
const statuses = [
  {
    id: 'status-1',
    project_id: project.id,
    name: '未着手',
    color: '#64748b',
    position: 0,
    is_default: true,
    is_done_state: false,
    is_default_done: false,
    is_review_state: false,
    is_in_progress_state: false,
  },
];

function stubFetch() {
  const replies = new Map<string, unknown>([
    ['/v1/auth/me', { id: 'user-1', email: 'a@example.com', username: 'a', email_verified: true }],
    ['/v1/tenants', [tenant]],
    [`/v1/tenants/${tenant.id}/projects`, [project]],
    [`${projectBase}/statuses`, statuses],
    [`${projectBase}/labels`, []],
    [`${projectBase}/task-types`, []],
    [`${projectBase}/assignable-users`, []],
  ]);
  vi.stubGlobal(
    'fetch',
    vi.fn(async (request: Request) => {
      const pathname = new URL(request.url, 'http://localhost').pathname.replace(/^\/api/, '');
      if (pathname === `${projectBase}/tasks`)
        return Response.json({ tasks: [], total: 0, next_cursor: null });
      return Response.json(replies.get(pathname) ?? { message: 'Forbidden' }, {
        status: replies.has(pathname) ? 200 : 403,
      });
    }),
  );
}

const requests = (suffix: string) =>
  vi
    .mocked(fetch)
    .mock.calls.filter(
      ([r]) =>
        new URL((r as Request).url, 'http://localhost').pathname === `/api${projectBase}${suffix}`,
    ).length;

function mountPage(queryClient: QueryClient) {
  const pathname = '/acme/projects/ENG/tasks';
  return mount(ProjectPage, {
    attachTo: document.body,
    global: {
      plugins: [createPinia(), [VueQueryPlugin, { queryClient }]],
      provide: {
        'vike-vue:usePageContext': {
          urlPathname: pathname,
          urlOriginal: pathname,
          urlParsed: { search: {} },
          routeParams: { tenant: 'acme', projectKey: 'ENG' },
        },
      },
      stubs: {
        CreateTaskDialog: true,
        ClientOnly: true,
        TaskDetailOverlay: true,
        TaskDetailPane: true,
      },
    },
  });
}

describe('タスク一覧のマスタ系の取得', () => {
  let queryClient: QueryClient;
  beforeEach(() => {
    stubFetch();
    queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  });

  it('種別は作成ダイアログを開くまで取らない', async () => {
    const wrapper = mountPage(queryClient);
    await flushPromises();
    expect(requests('/statuses')).toBe(1);
    expect(requests('/task-types')).toBe(0);

    await wrapper
      .findAll('button')
      .find((b) => b.text() === '新規タスク')!
      .trigger('click');
    await flushPromises();

    expect(requests('/task-types')).toBe(1);
  });

  it('開き直しでは 60 秒以内に取り直さず、設定の変更（invalidate）ではすぐ取り直す', async () => {
    const first = mountPage(queryClient);
    await flushPromises();
    first.unmount();
    mountPage(queryClient);
    await flushPromises();
    expect(requests('/statuses')).toBe(1);
    expect(requests('/labels')).toBe(1);

    // 設定の画面（WorkflowStatusesEditor / LabelsSection）と同じキーで落とす
    await queryClient.invalidateQueries({
      queryKey: ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/statuses'],
    });
    await queryClient.invalidateQueries({
      queryKey: ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/labels'],
    });
    await flushPromises();

    expect(requests('/statuses')).toBe(2);
    expect(requests('/labels')).toBe(2);
  });
});
