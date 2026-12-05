import { afterEach, beforeEach, describe, expect, it, vi, beforeAll } from 'vitest';
import {
  LazyTaskDetailPane,
  LazyTaskDetailOverlay,
  LazyCreateTaskDialog,
  preloadLazyComponents,
} from '@/components/lazy-components';
import { enableAutoUnmount, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia, setActivePinia, type Pinia } from 'pinia';
import { navigate } from 'vike/client/router';
import ProjectPage from '../+Page.vue';
import { usePreferencesStore } from '@/stores/preferences';

vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
enableAutoUnmount(afterEach);
afterEach(() => {
  vi.unstubAllGlobals();
  vi.mocked(navigate).mockClear();
});
beforeEach(() => window.history.replaceState(null, '', '/acme/projects/ENG/tasks'));

const tenant = { id: 'tenant-1', display_id: 'acme', name: '会社', membership: 'Owner' };
const project = {
  id: 'project-1',
  tenant_id: tenant.id,
  key: 'ENG',
  name: '開発',
  is_personal: false,
};
const status = (id: string, name: string, position: number) => ({
  id,
  project_id: project.id,
  name,
  color: '#64748b',
  position,
  is_default: position === 0,
  is_done_state: false,
  is_default_done: false,
  is_review_state: false,
  is_in_progress_state: false,
});
const statuses = [status('status-1', '未着手', 0), status('status-2', '進行中', 1)];
const task = {
  id: 'task-1',
  seq_id: 1,
  title: 'OAuth 対応を実装する',
  priority: 'High',
  status_id: 'status-1',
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
  blockers: [{ id: 'task-52', seq_id: 52 }],
  blocking_count: 2,
};
const projectBase = `/v1/tenants/${tenant.id}/projects/${project.id}`;

/** 一覧の要求。`is:blocked`（肯定）の limit=1 は隠した件数の要求 */
function stubFetch(hiddenTotal = 3) {
  const replies = new Map<string, unknown>([
    ['/v1/auth/me', { id: 'user-1', email: 'a@example.com', username: 'a', email_verified: true }],
    ['/v1/tenants', [tenant]],
    [`/v1/tenants/${tenant.id}/projects`, [project]],
    [`${projectBase}/statuses`, statuses],
    [`${projectBase}/labels`, []],
    [`${projectBase}/assignable-users`, []],
  ]);
  vi.stubGlobal(
    'fetch',
    vi.fn(async (request: Request) => {
      const url = new URL(request.url, 'http://localhost');
      const pathname = url.pathname.replace(/^\/api/, '');
      if (pathname === `${projectBase}/tasks`) {
        const terms = (url.searchParams.get('q') ?? '').split(' ');
        if (terms.includes('is:blocked'))
          return Response.json({ tasks: [], total: hiddenTotal, next_cursor: null });
        const statusId = url.searchParams.get('status_id');
        const tasks = !statusId || statusId === 'status-1' ? [task] : [];
        return Response.json({ tasks, total: tasks.length, next_cursor: null });
      }
      return Response.json(replies.get(pathname) ?? { message: 'Forbidden' }, {
        status: replies.has(pathname) ? 200 : 403,
      });
    }),
  );
}

const listRequests = () =>
  vi
    .mocked(fetch)
    .mock.calls.map(([r]) => new URL((r as Request).url, 'http://localhost'))
    .filter((u) => u.pathname.endsWith(`${projectBase}/tasks`));

function stubNarrowScreen() {
  vi.stubGlobal('matchMedia', (media: string) => ({
    media,
    matches: false,
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
}

function mountPage(search: Record<string, string>, pinia: Pinia = createPinia()) {
  const pathname = '/acme/projects/ENG/tasks';
  return mount(ProjectPage, {
    attachTo: document.body,
    global: {
      plugins: [
        pinia,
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
        TaskDetailPane: true,
      },
    },
  });
}

/** 検索欄の条件式（条件はタグとして出る） */
const searchQuery = (w: ReturnType<typeof mountPage>) =>
  w.getComponent({ name: 'TaskQueryField' }).props('modelValue') as string;
const urlQ = () => new URL(window.location.href).searchParams.get('q');
const banner = (w: ReturnType<typeof mountPage>) => w.find('[data-hidden-blocked]');
const marks = (w: ReturnType<typeof mountPage>) => w.findAll('[data-task-block-mark]');

// 開くまで読まない部品を先に読み、開いたその描画で出す（遅延読み込みそのものは別の試験で見る）
beforeAll(() =>
  preloadLazyComponents(LazyTaskDetailPane, LazyTaskDetailOverlay, LazyCreateTaskDialog),
);

describe('開いた時点でブロック中を隠す', () => {
  it('URL に q が無ければ -is:blocked を検索欄に出し、URL には書かない', async () => {
    stubFetch();
    const w = mountPage({});
    await vi.waitFor(() => expect(searchQuery(w)).toBe('-is:blocked'));
    expect(urlQ()).toBeNull();
    await vi.waitFor(() =>
      expect(listRequests().some((u) => u.searchParams.get('q') === '-is:blocked')).toBe(true),
    );
  });

  it('隠した件数を limit=1 の is:blocked で数えて出し、「表示する」で外して ?q= を残す', async () => {
    stubFetch(3);
    const w = mountPage({});
    await vi.waitFor(() => expect(banner(w).text()).toContain('ブロック中の 3 件を隠しています'));
    const count = listRequests().find((u) => u.searchParams.get('q') === 'is:blocked')!;
    expect(count.searchParams.get('limit')).toBe('1');
    await banner(w).get('button').trigger('click');
    await vi.waitFor(() => expect(searchQuery(w)).toBe(''));
    expect(urlQ()).toBe('');
    expect(banner(w).exists()).toBe(false);
  });

  it('隠したタスクが 0 件ならバナーを出さない', async () => {
    stubFetch(0);
    const w = mountPage({});
    await vi.waitFor(() =>
      expect(listRequests().some((u) => u.searchParams.get('q') === 'is:blocked')).toBe(true),
    );
    await vi.waitFor(() => expect(marks(w).length).toBeGreaterThan(0));
    expect(banner(w).exists()).toBe(false);
  });

  it('再読み込み（?q=）では全件表示のまま', async () => {
    stubFetch(3);
    window.history.replaceState(null, '', '/acme/projects/ENG/tasks?q=');
    const w = mountPage({ q: '' });
    await vi.waitFor(() => expect(marks(w).length).toBeGreaterThan(0));
    expect(searchQuery(w)).toBe('');
    expect(urlQ()).toBe('');
    expect(banner(w).exists()).toBe(false);
    expect(listRequests().some((u) => u.searchParams.get('q')?.includes('is:blocked'))).toBe(false);
  });

  it('既定の -is:blocked だけでは List を平らにせず、空のステータス群も残す', async () => {
    stubFetch();
    const w = mountPage({});
    await vi.waitFor(() => expect(marks(w).length).toBeGreaterThan(0));
    const groupRequests = listRequests().filter((u) => u.searchParams.has('status_id'));
    expect(groupRequests.length).toBeGreaterThan(0);
    expect(groupRequests.every((u) => u.searchParams.get('root_only') === 'true')).toBe(true);
    // 0 件の「進行中」の群も見出しを出す
    expect(w.text()).toContain('進行中');
    expect(w.text()).not.toContain('条件をすべて消す');
  });
});

describe('ブロック関係のチップと環境設定', () => {
  it.each([
    ['List', {}],
    ['Table', { view: 'table' }],
  ])('%s の行にチップを出す', async (_, search) => {
    stubFetch();
    const w = mountPage(search);
    await vi.waitFor(() => expect(marks(w).length).toBeGreaterThan(0));
    expect(w.text()).toContain('ENG-52 待ち');
    expect(w.text()).toContain('2 件を止めている');
  });

  it.each([
    ['List', {}],
    ['Table', { view: 'table' }],
  ])(
    '環境設定をオフにすると %s のチップだけを消し、既定の条件とバナーは残す',
    async (_, search) => {
      stubFetch(3);
      const pinia = createPinia();
      setActivePinia(pinia);
      usePreferencesStore(pinia).set('taskListBlockMarks', false);
      const w = mountPage(search, pinia);
      await vi.waitFor(() => expect(w.text()).toContain('OAuth 対応を実装する'));
      await vi.waitFor(() => expect(banner(w).exists()).toBe(true));
      expect(marks(w)).toHaveLength(0);
      expect(searchQuery(w)).toBe('-is:blocked');
      expect(w.text()).toContain('ブロック関係');
    },
  );
});

describe('ブロック関係を編集', () => {
  it('広い List ではオーバーレイで開き、ブロック関係へ送る', async () => {
    stubFetch();
    const w = mountPage({});
    await vi.waitFor(() => expect(marks(w).length).toBeGreaterThan(0));
    await marks(w)[0]!.trigger('click');
    await vi.waitFor(() => {
      const overlay = w.getComponent({ name: 'TaskDetailOverlay' });
      expect(overlay.props('taskId')).toBe('ENG-1');
      expect(overlay.props('focusBlockingNonce')).toBeGreaterThan(0);
    });
    expect(navigate).not.toHaveBeenCalled();
  });

  it('子タスクへ移ってから戻ると、ブロック関係へは送り直さない', async () => {
    stubFetch();
    const w = mountPage({});
    await vi.waitFor(() => expect(marks(w).length).toBeGreaterThan(0));
    await marks(w)[0]!.trigger('click');
    const overlay = () => w.getComponent({ name: 'TaskDetailOverlay' });
    await vi.waitFor(() => expect(overlay().props('focusBlockingNonce')).toBeGreaterThan(0));
    overlay().vm.$emit('open-task', { seq_id: 2 });
    await vi.waitFor(() => expect(overlay().props('taskId')).toBe('ENG-2'));
    overlay().vm.$emit('update:open', false);
    await vi.waitFor(() => expect(overlay().props('taskId')).toBe('ENG-1'));
    expect(overlay().props('focusBlockingNonce')).toBe(0);
  });

  it('広い Table では右ペインで開き、ブロック関係へ送る', async () => {
    stubFetch();
    const w = mountPage({ view: 'table' });
    await vi.waitFor(() => expect(marks(w).length).toBeGreaterThan(0));
    await marks(w)[0]!.trigger('click');
    await vi.waitFor(() => {
      const pane = w.getComponent({ name: 'TaskDetailPane' });
      expect(pane.props('taskId')).toBe('ENG-1');
      expect(pane.props('focusBlockingNonce')).toBeGreaterThan(0);
    });
  });

  it('狭い画面では詳細ページの #blocking へ遷移する', async () => {
    stubNarrowScreen();
    stubFetch();
    const w = mountPage({});
    await vi.waitFor(() => expect(marks(w).length).toBeGreaterThan(0));
    await marks(w)[0]!.trigger('click');
    expect(navigate).toHaveBeenCalledExactlyOnceWith('/acme/projects/ENG/tasks/ENG-1#blocking');
  });
});
