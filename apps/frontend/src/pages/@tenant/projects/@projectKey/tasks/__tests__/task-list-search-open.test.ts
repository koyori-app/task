import { afterEach, describe, expect, it, vi, beforeAll } from 'vitest';
import {
  LazyTaskDetailOverlay,
  LazyCreateTaskDialog,
  preloadLazyComponents,
} from '@/components/lazy-components';
import { enableAutoUnmount, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia } from 'pinia';
import { navigate } from 'vike/client/router';
import ProjectPage from '../+Page.vue';

vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
enableAutoUnmount(afterEach);
afterEach(() => {
  vi.unstubAllGlobals();
  vi.mocked(navigate).mockClear();
});

const tenant = {
  id: 'tenant-1',
  display_id: 'acme',
  name: '会社',
  membership: 'Owner',
  description: '',
  icon_url: '',
};
const project = {
  id: 'project-1',
  tenant_id: tenant.id,
  key: 'ENG',
  name: '開発プロジェクト',
  description: '',
  is_personal: false,
};
const status = {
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
};
const task = {
  id: 'task-1',
  seq_id: 1,
  title: 'OAuth 対応を実装する',
  priority: 'High',
  status_id: status.id,
  project_id: project.id,
  soft_deadline: null,
  hard_deadline: null,
  is_archived: false,
  labels: [],
  progress_pct: 0,
  created_at: '2026-06-01T00:00:00Z',
  updated_at: '2026-06-15T00:00:00Z',
  created_by: { id: 'user-1', username: 'a', avatar_url: null },
  assignees: [],
};
const projectBase = `/v1/tenants/${tenant.id}/projects/${project.id}`;

function stubFetch(
  queryFailure?: { status: number; body: unknown },
  multiStatus = false,
  labelsReply?: Promise<unknown>,
) {
  const replies = new Map<string, unknown>([
    ['/v1/auth/me', { id: 'user-1', email: 'a@example.com', username: 'a', email_verified: true }],
    ['/v1/tenants', [tenant]],
    [`/v1/tenants/${tenant.id}/projects`, [project]],
    [
      `${projectBase}/statuses`,
      multiStatus ? [status, { ...status, id: 'status-2', name: 'Done', position: 1 }] : [status],
    ],
    [`${projectBase}/tasks`, { tasks: [task], total: 1, next_cursor: null }],
    [`${projectBase}/labels`, []],
    [`${projectBase}/assignable-users`, []],
  ]);
  vi.stubGlobal(
    'fetch',
    vi.fn(async (request: Request) => {
      const requestUrl = new URL(request.url, 'http://localhost');
      const pathname = requestUrl.pathname.replace(/^\/api/, '');
      if (queryFailure && pathname === `${projectBase}/tasks` && requestUrl.searchParams.has('q'))
        return Response.json(queryFailure.body, { status: queryFailure.status });
      if (labelsReply && pathname === `${projectBase}/labels`)
        return Response.json(await labelsReply);
      if (multiStatus && pathname === `${projectBase}/tasks`)
        return Response.json({
          tasks: [],
          total: requestUrl.searchParams.get('status_id') === 'status-2' ? 3 : 2,
          next_cursor: null,
        });
      return Response.json(replies.get(pathname) ?? { message: 'Forbidden' }, {
        status: replies.has(pathname) ? 200 : 403,
      });
    }),
  );
}

function stubNarrowScreen() {
  vi.stubGlobal('matchMedia', (media: string) => ({
    media,
    matches: false,
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
}

function mountPage(search: Record<string, string>) {
  const pathname = '/acme/projects/ENG/tasks';
  return mount(ProjectPage, {
    attachTo: document.body,
    global: {
      plugins: [
        createPinia(),
        [
          VueQueryPlugin,
          { queryClient: new QueryClient({ defaultOptions: { queries: { retry: false } } }) },
        ],
      ],
      provide: {
        'vike-vue:usePageContext': {
          urlPathname: pathname,
          urlOriginal: pathname,
          urlParsed: { search },
          routeParams: { tenant: 'acme', projectKey: 'ENG' },
        },
      },
      stubs: {
        CreateTaskDialog: true,
        ClientOnly: true,
        TaskDetailOverlay: true,
      },
    },
  });
}

async function findTaskLink(wrapper: ReturnType<typeof mountPage>) {
  const link = () => wrapper.find('a[data-task-seq-key="ENG-1"], [data-task-title-open]');
  await vi.waitFor(() => expect(link().exists()).toBe(true));
  return link().element;
}

/**
 * vike のリンク横取りは document の click で、defaultPrevented を見ない。そこまで届くと
 * 開いたオーバーレイごと詳細ページへ遷移するので、navigate のモックだけでは検出できない
 */
function click(link: Element) {
  const event = new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 });
  const reachedDocument = vi.fn();
  document.addEventListener('click', reachedDocument);
  link.dispatchEvent(event);
  document.removeEventListener('click', reachedDocument);
  return { event, reachedDocument };
}

// 開くまで読まない部品を先に読み、開いたその描画で出す（遅延読み込みそのものは別の試験で見る）
beforeAll(() => preloadLazyComponents(LazyTaskDetailOverlay, LazyCreateTaskDialog));

describe('タスク一覧のリンクからタスクを開く', () => {
  it('広い画面の List 表示で検索結果を開くと、オーバーレイに出してページ遷移しない', async () => {
    stubFetch();
    const wrapper = mountPage({ q: 'OAuth' });

    const { event } = click(await findTaskLink(wrapper));

    expect(event.defaultPrevented || event.target instanceof HTMLButtonElement).toBe(true);
    expect(navigate).not.toHaveBeenCalled();
    await vi.waitFor(() => {
      const overlay = wrapper.getComponent({ name: 'TaskDetailOverlay' });
      expect(overlay.props('open')).toBe(true);
      expect(overlay.props('taskId')).toBe('ENG-1');
    });
  });

  it.each([
    ['検索結果', { view: 'table', q: 'OAuth' }],
    ['通常一覧', { view: 'table' }],
  ])(
    '広い画面の Table 表示で%sを開くと、オーバーレイに出してページ遷移しない',
    async (_, search) => {
      stubFetch();
      const wrapper = mountPage(search);
      if ('q' in search && search.q) {
        await vi.waitFor(() =>
          expect(
            vi
              .mocked(fetch)
              .mock.calls.some(
                ([r]) =>
                  String((r as Request).url).includes('/tasks?') &&
                  new URL((r as Request).url).searchParams.get('q') === 'OAuth',
              ),
          ).toBe(true),
        );
        expect(
          vi
            .mocked(fetch)
            .mock.calls.some(([r]) => String((r as Request).url).includes('/tasks/search')),
        ).toBe(false);
      }

      const { event, reachedDocument } = click(await findTaskLink(wrapper));

      expect(event.defaultPrevented).toBe(true);
      expect(reachedDocument).not.toHaveBeenCalled();
      expect(navigate).not.toHaveBeenCalled();
      await vi.waitFor(() => {
        const overlay = wrapper.getComponent({ name: 'TaskDetailOverlay' });
        expect(overlay.props('open')).toBe(true);
        expect(overlay.props('taskId')).toBe('ENG-1');
      });
      expect(wrapper.findComponent({ name: 'TaskDetailPane' }).exists()).toBe(false);
    },
  );

  it('Table 表示のオーバーレイで子タスクを開くと親を積み、閉じると親へ戻る', async () => {
    stubFetch();
    const wrapper = mountPage({ view: 'table' });
    const overlay = () => wrapper.getComponent({ name: 'TaskDetailOverlay' });

    click(await findTaskLink(wrapper));
    await vi.waitFor(() => expect(overlay().props('taskId')).toBe('ENG-1'));

    overlay().vm.$emit('open-task', { seq_id: 2 });
    await vi.waitFor(() => expect(overlay().props('taskId')).toBe('ENG-2'));

    overlay().vm.$emit('update:open', false);
    await vi.waitFor(() => {
      expect(overlay().props('open')).toBe(true);
      expect(overlay().props('taskId')).toBe('ENG-1');
    });
  });

  it('狭い画面で検索結果を開くと、詳細ページへ遷移してオーバーレイは出さない', async () => {
    stubNarrowScreen();
    stubFetch();
    const wrapper = mountPage({ q: 'OAuth' });

    click(await findTaskLink(wrapper));

    expect(navigate).toHaveBeenCalledExactlyOnceWith('/acme/projects/ENG/tasks/ENG-1');
    expect(wrapper.findComponent({ name: 'TaskDetailOverlay' }).exists()).toBe(false);
  });
});

describe('条件式のエラーと消去', () => {
  it('400 は一度だけ説明し、再試行を出さず、条件を消して復帰する', async () => {
    stubFetch({
      status: 400,
      body: {
        message: 'invalid-task-query',
        errors: [{ code: 'unknown-value', key: 'status', value: '無い', term: 'status:無い' }],
      },
    });
    const wrapper = mountPage({ view: 'table', q: 'status:無い' });
    await vi.waitFor(() =>
      expect(wrapper.find('[role="alert"]').text()).toContain(
        '「無い」というステータスはありません',
      ),
    );
    expect(wrapper.findAll('button').some((b) => b.text() === '再試行')).toBe(false);
    await wrapper.get('[role="alert"] button').trigger('click');
    await findTaskLink(wrapper);
    // 条件をすべて消した状態（既定の -is:blocked も外した全件表示）は ?q= として残す
    expect(new URL(window.location.href).searchParams.get('q')).toBe('');
  });
  it('500 は通常の一覧の再試行を出す', async () => {
    stubFetch({ status: 500, body: { message: 'server-error' } });
    const wrapper = mountPage({ view: 'table', q: '通知' });
    await vi.waitFor(() =>
      expect(wrapper.findAll('button').some((b) => b.text() === '再試行')).toBe(true),
    );
    expect(wrapper.text()).not.toContain('というステータスはありません');
  });
});

it('sums counts across all status groups', async () => {
  stubNarrowScreen();
  stubFetch(undefined, true);
  const wrapper = mountPage({ q: '通知' });
  await vi.waitFor(() => expect(wrapper.text()).toContain('5 件'));
});

describe('旧 ?label= の移行', () => {
  it('ラベルを取得して式へ移すまで label とページを URL に残し、移したあとで label を消す', async () => {
    stubNarrowScreen();
    let resolveLabels!: (labels: unknown) => void;
    stubFetch(
      undefined,
      false,
      new Promise((resolve) => {
        resolveLabels = resolve;
      }),
    );
    window.history.replaceState(null, '', '/acme/projects/ENG/tasks?label=label-1&page=3');
    const wrapper = mountPage({ label: 'label-1', page: '3' });
    await vi.waitFor(() =>
      expect(wrapper.find('input[aria-label="タスクを検索"]').exists()).toBe(true),
    );
    // 取得前: 絞り込みもページも消さない
    expect(new URL(window.location.href).searchParams.get('label')).toBe('label-1');
    expect(new URL(window.location.href).searchParams.get('page')).toBe('3');
    resolveLabels([{ id: 'label-1', name: 'bug', color: '#e11d48' }]);
    await vi.waitFor(() => expect(wrapper.text()).toContain('label:bug'));
    await vi.waitFor(() => {
      const params = new URL(window.location.href).searchParams;
      // q の無い URL なので、既定の -is:blocked に合成する
      expect(params.get('q')).toBe('-is:blocked label:bug');
      expect(params.has('label')).toBe(false);
    });
  });
});
