import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { defineComponent, h } from 'vue';

import { useOperationStates } from '@/composables/useOperationStates';
import { forgeOperationScope } from '@/composables/useTaskForge';
import TaskForgeSection from '../TaskForgeSection.vue';
import TaskImplementationPullRequests from '../TaskImplementationPullRequests.vue';

afterEach(() => {
  vi.unstubAllGlobals();
});

const pullRequest = {
  id: 'pr-1',
  host: 'github',
  host_url: 'https://github.com',
  repo_owner: 'acme',
  repo_name: 'backend',
  number: 87,
  title: 'feat: OAuth 対応 TASK-1',
  author_handle: 'yupix',
  state: 'merged',
  html_url: 'https://github.com/acme/backend/pull/87',
  merged_at: '2026-10-01T00:00:00Z',
  merge_effects_processed_at: null,
  commits_complete: false,
  sources: ['body', 'title'],
  closes: false,
  role: 'mention',
  head_branch: 'feat/oauth',
  unresolved: null,
};
// 題の末尾の (KEY-N) やクローズキーワードで、このタスクの実装と判定された PR
const implementation = { ...pullRequest, id: 'pr-impl', number: 231, role: 'implementation' };

const commit = {
  id: 'commit-1',
  host: 'github',
  host_url: 'https://github.com',
  repo_owner: 'acme',
  repo_name: 'backend',
  sha: 'a3f92c1e7b81d4000000000000000000000000aa',
  message: 'fix: トークン期限切れを修正',
  author_handle: '',
  author_name: 'Yupix',
  committed_at: '2026-10-01T00:00:00Z',
  html_url: 'https://github.com/acme/backend/commit/a3f92c1',
  body: '',
  pull_requests: [],
};

const repository = {
  host: 'github',
  host_url: 'https://github.com',
  repo_owner: 'acme',
  repo_name: 'backend',
  html_url: 'https://github.com/acme/backend',
};

const branch = {
  id: 'branch-1',
  host: 'github',
  host_url: 'https://github.com',
  repo_owner: 'acme',
  repo_name: 'backend',
  branch: 'feat/TASK-1-oauth',
  html_url: 'https://github.com/acme/backend/tree/feat/TASK-1-oauth',
  created_at: '2026-10-01T00:00:00Z',
  pull_requests: [],
};

const issue = {
  host: 'github',
  repo_owner: 'acme',
  repo_name: 'backend',
  number: 12,
  html_url: 'https://github.com/acme/backend/issues/12',
  state: 'open',
  last_synced_at: null,
  pending_push: false,
};

const sectionProps = {
  tenantId: 'tenant-1',
  projectId: 'project-1',
  taskId: 'TASK-1',
  tenantDisplayId: 'acme',
  projectKey: 'TASK',
};

type Wrapper = Awaited<ReturnType<typeof mountWith>>;
const tabs = (wrapper: Wrapper) => wrapper.findAll('[role="tab"]');
const selectedTab = (wrapper: Wrapper) =>
  tabs(wrapper)
    .find((tab) => tab.attributes('aria-selected') === 'true')!
    .text();
/** 選んでいるタブの中身（ほかのタブの中身は hidden） */
const panel = (wrapper: Wrapper) =>
  wrapper.findAll('[role="tabpanel"]').find((el) => el.attributes('hidden') === undefined)!;
const menuItem = (root: { findAll: Wrapper['findAll'] }, text: string) =>
  root.findAll('[role="menuitem"]').find((item) => item.text() === text)!;

async function mountWith(forge: Record<string, unknown>) {
  vi.stubGlobal('fetch', async (request: Request | string) => {
    const url = typeof request === 'string' ? request : request.url;
    if (url.endsWith('/tasks/TASK-1/forge')) {
      return Response.json({ pull_requests: [], commits: [], branches: [], ...forge });
    }
    return Response.json({ message: 'not found' }, { status: 404 });
  });
  const wrapper = mount(TaskForgeSection, {
    props: {
      tenantId: 'tenant-1',
      projectId: 'project-1',
      taskId: 'TASK-1',
      tenantDisplayId: 'acme',
      projectKey: 'TASK',
    },
    global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] },
  });
  await flushPromises();
  return wrapper;
}

describe('TaskForgeSection', () => {
  it('PR もコミットも無ければその旨を出し、Pull Requests のタブを開く', async () => {
    const wrapper = await mountWith({});
    expect(selectedTab(wrapper)).toBe('Pull Requests 0');
    expect(panel(wrapper).text()).toContain('まだ PR もコミットもありません');
    expect(wrapper.find('[data-forge-pull-request]').exists()).toBe(false);
  });

  it('タブに件数を出す（Pull Requests は言及だけの PR の数）', async () => {
    const wrapper = await mountWith({
      pull_requests: [pullRequest, implementation],
      commits: [commit, { ...commit, id: 'commit-2' }],
      branches: [branch],
    });
    expect(tabs(wrapper).map((tab) => tab.text())).toEqual([
      'Pull Requests 1',
      'コミット 2',
      'ブランチ 1',
    ]);
  });

  it('実装の PR は一覧に出さず、言及だけの PR を並べる', async () => {
    const wrapper = await mountWith({ pull_requests: [implementation, pullRequest] });

    const rows = wrapper.findAll('[data-forge-pull-request]');
    expect(rows).toHaveLength(1);
    expect(rows[0].text()).toContain('#87');
    expect(wrapper.text()).not.toContain('#231');
  });

  it('実装の PR しか無ければ、一覧は空で「触れているだけの PR はありません」を出す', async () => {
    const wrapper = await mountWith({ pull_requests: [implementation] });
    expect(panel(wrapper).get('[data-forge-empty]').text()).toBe(
      '触れているだけの PR はありません',
    );
  });

  it('PR の行は題・番号・作者を出し、参照元の札と状態の文字は出さない', async () => {
    const wrapper = await mountWith({ pull_requests: [pullRequest] });
    const row = wrapper.get('[data-forge-pull-request]');

    const link = row.get('a');
    expect(link.text()).toBe('feat: OAuth 対応 TASK-1');
    expect(link.classes()).toContain('font-medium');
    expect(link.attributes('href')).toBe(pullRequest.html_url);
    expect(link.attributes('rel')).toBe('noopener noreferrer');
    expect(row.text()).toContain('#87');
    expect(row.text()).toContain('yupix');

    // 状態は色とアイコンで出す。名前は読み上げ専用
    expect(row.get('.sr-only').text()).toBe('Merged');
    const visible = row.element.cloneNode(true) as HTMLElement;
    for (const el of visible.querySelectorAll('.sr-only, [role="menu"], [popover]')) el.remove();
    for (const text of ['Merged', '本文', 'タイトル', '手動', 'コミット一覧は一部のみ']) {
      expect(visible.textContent).not.toContain(text);
    }
  });

  it('GitLab の PR は Merge Requests とタブに出す', async () => {
    const wrapper = await mountWith({ pull_requests: [{ ...pullRequest, host: 'gitlab' }] });
    expect(tabs(wrapper)[0].text()).toBe('Merge Requests 1');
  });

  it('状態が分からない PR も出し、http(s) 以外の URL はリンクにしない', async () => {
    const wrapper = await mountWith({
      pull_requests: [{ ...pullRequest, state: 'unknown', html_url: 'javascript:alert(1)' }],
    });
    const row = wrapper.get('[data-forge-pull-request]');
    expect(row.get('.sr-only').text()).toBe('状態不明');
    expect(row.find('a').exists()).toBe(false);
    expect(row.text()).toContain('feat: OAuth 対応 TASK-1');
  });

  describe('既定のタブ', () => {
    it.each([
      [
        '言及の PR があれば Pull Requests',
        { pull_requests: [pullRequest], commits: [commit] },
        'Pull Requests 1',
      ],
      [
        'PR が実装だけならコミット',
        { pull_requests: [implementation], commits: [commit] },
        'コミット 1',
      ],
      ['コミットも無ければブランチ', { branches: [branch] }, 'ブランチ 1'],
      ['全部 0 件なら Pull Requests', {}, 'Pull Requests 0'],
    ])('%s', async (_name, forge, expected) => {
      expect(selectedTab(await mountWith(forge))).toBe(expected);
    });

    it('利用者が選んだ後は、件数が変わっても動かさない', async () => {
      let forge: Record<string, unknown> = { commits: [commit] };
      vi.stubGlobal('fetch', async () =>
        Response.json({ pull_requests: [], commits: [], branches: [], ...forge }),
      );
      const queryClient = new QueryClient();
      const wrapper = mount(TaskForgeSection, {
        props: {
          tenantId: 'tenant-1',
          projectId: 'project-1',
          taskId: 'TASK-1',
          tenantDisplayId: 'acme',
          projectKey: 'TASK',
        },
        global: { plugins: [[VueQueryPlugin, { queryClient }]] },
      });
      await flushPromises();
      expect(selectedTab(wrapper)).toBe('コミット 1');

      await tabs(wrapper)[2].trigger('click');
      expect(selectedTab(wrapper)).toBe('ブランチ 0');

      // 言及の PR が増えても、選んだタブのまま
      forge = { commits: [commit], pull_requests: [pullRequest] };
      await queryClient.invalidateQueries();
      await flushPromises();
      expect(selectedTab(wrapper)).toBe('ブランチ 0');
    });

    it('別のテナントの同じ表示 ID のタスクへ移ったら、選んだタブを残さない', async () => {
      const wrapper = await mountWith({ commits: [commit] });
      await tabs(wrapper)[2].trigger('click');
      expect(selectedTab(wrapper)).toBe('ブランチ 0');

      await wrapper.setProps({
        tenantId: 'tenant-2',
        projectId: 'project-2',
        tenantDisplayId: 'other',
      });
      await flushPromises();
      expect(selectedTab(wrapper)).toBe('コミット 1');
    });
  });

  it('コミットのタブは先頭行・短縮 SHA・作者（無ければ git の author 名）を出す', async () => {
    const wrapper = await mountWith({ commits: [commit] });
    expect(selectedTab(wrapper)).toBe('コミット 1');
    const row = wrapper.get('[data-forge-commit]');
    expect(row.get('a').text()).toBe('a3f92c1');
    expect(row.get('a').attributes('href')).toBe(commit.html_url);
    expect(row.get('.font-medium').text()).toBe('fix: トークン期限切れを修正');
    expect(row.text()).toContain('Yupix');
  });

  it('連携が無ければ「PR をリンク」を止めて理由を出す', async () => {
    const wrapper = await mountWith({ repository: null });
    const button = wrapper.get('button[aria-describedby="forge-link-disabled-reason"]');
    expect(button.text()).toContain('PR をリンク');
    expect(button.attributes('disabled')).toBeDefined();
    expect(wrapper.text()).toContain('プロジェクト設定でリポジトリを連携してください');
  });

  it('連携していればボタンを止めない', async () => {
    const wrapper = await mountWith({ repository });
    const button = wrapper.findAll('button').find((b) => b.text().includes('PR をリンク'))!;
    expect(button.attributes('disabled')).toBeUndefined();
    expect(wrapper.text()).not.toContain('リポジトリを連携してください');
  });

  it('別のタスクへ移ったら、PR をリンクするダイアログを閉じる', async () => {
    const wrapper = await mountWith({ repository });
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('PR をリンク'))!
      .trigger('click');
    expect(wrapper.find('form').exists()).toBe(true);

    await wrapper.setProps({ taskId: 'TASK-2' });
    expect(wrapper.find('form').exists()).toBe(false);
  });

  it.each([
    ['成功したら閉じる', 200],
    ['失敗したら知らせる', 500],
  ])('PR のリンクの応答を待つ間に移って戻ると二重に送らず、%s', async (_, status) => {
    const wrapper = await mountWith({ repository });
    const base = globalThis.fetch as unknown as (request: Request) => Promise<Response>;
    const sent: string[] = [];
    let respond!: (response: Response) => void;
    vi.stubGlobal('fetch', (request: Request) => {
      if (request.method !== 'POST') return base(request);
      sent.push(new URL(request.url).pathname);
      return new Promise<Response>((resolve) => (respond ??= resolve));
    });
    const button = (text: string) => wrapper.findAll('button').find((b) => b.text() === text);
    const open = async () => {
      await wrapper
        .findAll('button')
        .find((b) => b.text().includes('PR をリンク'))!
        .trigger('click');
      await flushPromises();
    };
    const submit = async () => {
      await wrapper.get('#forge-pr-number').setValue('87');
      await wrapper.get('form').trigger('submit');
      await flushPromises();
    };
    const pathOf = (task: string) =>
      `/api/v1/tenants/tenant-1/projects/project-1/tasks/${task}/forge/pull-requests`;
    await open();
    await submit();
    expect(sent).toEqual([pathOf('TASK-1')]);

    await wrapper.setProps({ taskId: 'TASK-2' });
    await open();
    expect(button('リンクする')!.attributes('disabled')).toBeUndefined();
    await submit();
    expect(sent).toEqual([pathOf('TASK-1'), pathOf('TASK-2')]);

    await wrapper.setProps({ taskId: 'TASK-1' });
    await open();
    expect(button('リンク中…')!.attributes('disabled')).toBeDefined();
    expect(button('キャンセル')!.attributes('disabled')).toBeDefined();
    await submit();
    expect(sent).toHaveLength(2);

    respond(Response.json({}, { status }));
    await flushPromises();
    if (status === 200) {
      expect(wrapper.find('form').exists()).toBe(false);
      return;
    }
    expect(wrapper.get('form [role="alert"]').text()).toBe('PR をリンクできませんでした');
    expect(button('リンクする')!.attributes('disabled')).toBeUndefined();
    // 閉じたら、開き直したダイアログに前の失敗を残さない
    await button('キャンセル')!.trigger('click');
    await open();
    expect(wrapper.find('form [role="alert"]').exists()).toBe(false);
  });

  it('PR の行の操作メニューに「実装 PR にする」と「リンクを外す」を出す', async () => {
    const wrapper = await mountWith({ pull_requests: [pullRequest], repository });
    const row = wrapper.get('[data-forge-pull-request]');
    expect(row.find('button[aria-label="#87 の操作"]').exists()).toBe(true);
    // Dropdown は空のときの文言も menuitem として持つ（項目があれば隠れる）
    expect(
      row
        .findAll('[role="menuitem"]')
        .map((item) => item.text())
        .filter((text) => text !== '項目がありません'),
    ).toEqual(['実装 PR にする', 'リンクを外す']);
  });

  it('PR の操作メニューはタスク詳細のスクロール領域で切れないようトップレイヤーに出す', async () => {
    const wrapper = await mountWith({ pull_requests: [pullRequest], repository });
    const trigger = wrapper.get('button[aria-label="#87 の操作"]');
    expect(trigger.element.closest('[data-menu-top-layer]')).not.toBeNull();
  });

  describe('「実装 PR にする」', () => {
    /** PUT の応答を差し替えられる fetch。成功したら次の取得から役割が変わる */
    function stubRole(respond: () => Response) {
      const calls: { method: string; path: string; body: unknown }[] = [];
      let role = 'mention';
      vi.stubGlobal('fetch', async (request: Request) => {
        const path = new URL(request.url).pathname;
        calls.push({
          method: request.method,
          path,
          body: request.method === 'PUT' ? await request.clone().json() : null,
        });
        if (request.method === 'PUT') {
          const response = respond();
          if (response.ok) role = 'implementation';
          return response;
        }
        if (path.endsWith('/forge')) {
          return Response.json({
            pull_requests: [{ ...pullRequest, role }],
            commits: [],
            branches: [],
            repository,
          });
        }
        return Response.json({ items: [] });
      });
      return calls;
    }

    function mountSection(queryClient: QueryClient) {
      return mount(TaskForgeSection, {
        props: {
          tenantId: 'tenant-1',
          projectId: 'project-1',
          taskId: 'TASK-1',
          tenantDisplayId: 'acme',
          projectKey: 'TASK',
        },
        global: { plugins: [[VueQueryPlugin, { queryClient }]] },
      });
    }

    // 失敗の寿命は操作の種類ごとに違う。PR の操作はタスクを離れたら消し、削除とコメントは閉じるまで残す
    it.each([
      [
        '別のタスクへ移る',
        (wrapper: ReturnType<typeof mountSection>) => wrapper.setProps({ taskId: 'TASK-2' }),
      ],
      ['欄を閉じる', (wrapper: ReturnType<typeof mountSection>) => wrapper.unmount()],
    ])('%sと PR の操作の失敗は消し、同じタスクの削除とコメントの失敗は残す', async (_, leave) => {
      stubRole(() => Response.json({}));
      const queryClient = new QueryClient();
      let operations!: ReturnType<typeof useOperationStates>;
      mount(
        {
          setup() {
            operations = useOperationStates();
            return () => null;
          },
        },
        { global: { plugins: [[VueQueryPlugin, { queryClient }]] } },
      );
      const wrapper = mountSection(queryClient);
      await flushPromises();
      const scope = forgeOperationScope('tenant-1', 'project-1', 'TASK-1');
      // `branch-unlink/` は PR の `unlink/` と前方一致しない
      const kept = [
        'delete/',
        'comment/new/',
        'comment/reply/c-1/',
        'comment/update/c-1/',
        'comment/delete/c-1/',
        'save/title/1/',
        'branch-unlink/branch-1/',
        'detach/attachment-1/',
      ];
      for (const kind of ['role/pr-1/', 'unlink/pr-1/', ...kept]) {
        await operations.run(`${scope}${kind}`, () => Promise.reject(new Error('失敗')));
      }

      await leave(wrapper);
      expect(operations.state(`${scope}role/pr-1/`)).toBeUndefined();
      expect(operations.state(`${scope}unlink/pr-1/`)).toBeUndefined();
      for (const kind of kept) {
        expect(operations.state(`${scope}${kind}`)?.status).toBe('failed');
      }
    });

    it('PUT …/role を送り、forge とアクティビティを取り直す', async () => {
      const calls = stubRole(() => Response.json({ ...pullRequest, role: 'implementation' }));
      const queryClient = new QueryClient();
      const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
      const wrapper = mountSection(queryClient);
      await flushPromises();

      await menuItem(wrapper.get('[data-forge-pull-request]'), '実装 PR にする').trigger('click');
      await flushPromises();

      expect(calls.filter((call) => call.method === 'PUT')).toEqual([
        {
          method: 'PUT',
          path: '/api/v1/tenants/tenant-1/projects/project-1/tasks/TASK-1/forge/pull-requests/pr-1/role',
          body: { role: 'implementation' },
        },
      ]);
      expect(
        invalidate.mock.calls.map(([filters]) => (filters as { queryKey?: unknown }).queryKey),
      ).toEqual([
        ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge'],
        ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/activities'],
      ]);
      // 取り直した後は実装の PR なので、一覧から消える
      expect(wrapper.find('[data-forge-pull-request]').exists()).toBe(false);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    });

    it('応答を待つ間は、同じ PR の役割だけを止める', async () => {
      const wrapper = await mountWith({
        pull_requests: [pullRequest, { ...pullRequest, id: 'pr-2', number: 88 }],
      });
      const base = globalThis.fetch as unknown as (request: Request) => Promise<Response>;
      const sent: string[] = [];
      vi.stubGlobal('fetch', (request: Request) => {
        if (request.method !== 'PUT') return base(request);
        sent.push(new URL(request.url).pathname.split('/').at(-2)!);
        return new Promise<Response>(() => {});
      });
      const item = (index: number) =>
        menuItem(wrapper.findAll('[data-forge-pull-request]')[index]!, '実装 PR にする');
      await item(0).trigger('click');
      await flushPromises();
      expect(item(0).attributes('aria-disabled')).toBeDefined();
      expect(item(1).attributes('aria-disabled')).toBeUndefined();
      await item(1).trigger('click');
      await flushPromises();
      expect(sent).toEqual(['pr-1', 'pr-2']);
    });

    it('応答が返るまで表示は変えず、失敗したら取り直して一覧の下に出す', async () => {
      const calls = stubRole(() => Response.json({ message: 'not-found' }, { status: 404 }));
      const queryClient = new QueryClient();
      const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
      const wrapper = mountSection(queryClient);
      await flushPromises();

      await menuItem(wrapper.get('[data-forge-pull-request]'), '実装 PR にする').trigger('click');
      // 楽観更新しない
      expect(wrapper.findAll('[data-forge-pull-request]')).toHaveLength(1);
      await flushPromises();

      expect(calls.some((call) => call.method === 'PUT')).toBe(true);
      expect(wrapper.get('[role="alert"]').text()).toBe('PR の役割を変えられませんでした');
      expect(wrapper.findAll('[data-forge-pull-request]')).toHaveLength(1);
      expect(invalidate).toHaveBeenCalledWith({
        queryKey: ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge'],
      });
    });
  });

  it('ブランチだけでも空表示にせず、名前とホストのリンクを出す', async () => {
    const wrapper = await mountWith({ branches: [branch] });
    expect(wrapper.text()).not.toContain('まだ PR もコミットもありません');
    expect(selectedTab(wrapper)).toBe('ブランチ 1');
    const link = wrapper.get('[data-forge-branch] a');
    expect(link.text()).toBe('feat/TASK-1-oauth');
    expect(link.attributes('href')).toBe(branch.html_url);
  });

  it('解除するとリンクを外す API を呼び、一覧を取り直す', async () => {
    let branches = [branch];
    const calls: string[] = [];
    vi.stubGlobal('fetch', async (request: Request) => {
      calls.push(`${request.method} ${new URL(request.url).pathname}`);
      if (request.method === 'DELETE') {
        branches = [];
        return new Response(null, { status: 204 });
      }
      return Response.json({ pull_requests: [], commits: [], branches });
    });
    const wrapper = mount(TaskForgeSection, {
      props: {
        tenantId: 'tenant-1',
        projectId: 'project-1',
        taskId: 'TASK-1',
        tenantDisplayId: 'acme',
        projectKey: 'TASK',
      },
      global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] },
    });
    await flushPromises();

    await wrapper.get('button[aria-label="feat/TASK-1-oauth のリンクを外す"]').trigger('click');
    await flushPromises();

    expect(calls).toContain(
      'DELETE /api/v1/tenants/tenant-1/projects/project-1/tasks/TASK-1/forge/branches/branch-1',
    );
    expect(wrapper.find('[data-forge-branch]').exists()).toBe(false);
  });

  it('別のタスクにいる間に PR の解除が失敗したら、戻ると一覧の下に出す', async () => {
    let respond!: () => void;
    const gate = new Promise<void>((resolve) => (respond = resolve));
    vi.stubGlobal('fetch', async (request: Request) => {
      if (request.method === 'DELETE') {
        await gate;
        return Response.json({ message: 'boom' }, { status: 500 });
      }
      if (request.url.endsWith('/forge')) {
        return Response.json({ pull_requests: [pullRequest], commits: [], branches: [] });
      }
      return Response.json({ items: [] });
    });
    const wrapper = mount(TaskForgeSection, {
      props: sectionProps,
      global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] },
    });
    await flushPromises();
    await menuItem(wrapper.get('[data-forge-pull-request]'), 'リンクを外す').trigger('click');
    await wrapper
      .findAll('button')
      .find((button) => button.text() === 'リンクを外す' && !button.attributes('role'))!
      .trigger('click');
    await flushPromises();

    await wrapper.setProps({ taskId: 'TASK-2' });
    await flushPromises();
    respond();
    await flushPromises();
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);

    await wrapper.setProps({ taskId: 'TASK-1' });
    await flushPromises();
    expect(wrapper.get('[role="alert"]').text()).toBe('PR のリンクを外せませんでした');
  });

  describe('ブランチの解除の処理中と失敗を宛先（タスク）ごとに持つ', () => {
    const branchOf = (taskId: string) => ({
      ...branch,
      id: `branch-${taskId}`,
      branch: `feat/${taskId}`,
    });
    const unlinkButton = (wrapper: ReturnType<typeof mount>, taskId: string) =>
      wrapper.get(`button[aria-label="feat/${taskId} のリンクを外す"]`);
    /** タスクごとに 1 本のブランチを返し、DELETE は `respond` を呼ぶまで保留する */
    function stubBranches() {
      const deletes: { path: string; respond: (status: number) => Promise<void> }[] = [];
      vi.stubGlobal('fetch', (request: Request) => {
        const path = new URL(request.url).pathname;
        if (request.method === 'DELETE') {
          return new Promise<Response>((resolve) => {
            deletes.push({
              path,
              respond: async (status) => {
                resolve(
                  status === 204 ? new Response(null, { status }) : Response.json({}, { status }),
                );
                await flushPromises();
              },
            });
          });
        }
        const taskId = path.split('/tasks/')[1]?.split('/')[0] ?? '';
        return Promise.resolve(
          Response.json({ pull_requests: [], commits: [], branches: [branchOf(taskId)] }),
        );
      });
      return deletes;
    }
    /**
     * 先に TASK-2 を開いて `/forge` をキャッシュに入れておく。取得中はブランチが 0 本になって
     * ブランチの欄が作り直され、同じ欄のままタスクが替わる経路を通らないため
     */
    async function mountSection(queryClient = new QueryClient()) {
      const wrapper = mount(TaskForgeSection, {
        props: sectionProps,
        global: { plugins: [[VueQueryPlugin, { queryClient }]] },
      });
      for (const taskId of ['TASK-2', 'TASK-1']) {
        await flushPromises();
        await wrapper.setProps({ taskId });
      }
      await flushPromises();
      return wrapper;
    }

    it('応答待ちの間に別のタスクへ移っても、移った先のブランチは解除できる', async () => {
      const deletes = stubBranches();
      const wrapper = await mountSection();
      await flushPromises();
      await unlinkButton(wrapper, 'TASK-1').trigger('click');
      await flushPromises();

      await wrapper.setProps({ taskId: 'TASK-2' });
      await flushPromises();
      expect(unlinkButton(wrapper, 'TASK-2').attributes('disabled')).toBeUndefined();
      await unlinkButton(wrapper, 'TASK-2').trigger('click');
      await flushPromises();

      expect(deletes.map((entry) => entry.path.split('/tasks/')[1])).toEqual([
        'TASK-1/forge/branches/branch-TASK-1',
        'TASK-2/forge/branches/branch-TASK-2',
      ]);
    });

    it('欄を作り直しても、応答待ちのブランチは解除を止めたままにする', async () => {
      const deletes = stubBranches();
      const queryClient = new QueryClient();
      const before = await mountSection(queryClient);
      await flushPromises();
      await unlinkButton(before, 'TASK-1').trigger('click');
      await flushPromises();
      before.unmount();

      const wrapper = await mountSection(queryClient);
      await flushPromises();
      expect(unlinkButton(wrapper, 'TASK-1').attributes('disabled')).toBeDefined();
      await unlinkButton(wrapper, 'TASK-1').trigger('click');
      await flushPromises();
      expect(deletes).toHaveLength(1);
    });

    it('見ている間の失敗は文言を出し、表には残さない', async () => {
      const deletes = stubBranches();
      const queryClient = new QueryClient();
      let operations!: ReturnType<typeof useOperationStates>;
      mount(
        {
          setup() {
            operations = useOperationStates();
            return () => null;
          },
        },
        { global: { plugins: [[VueQueryPlugin, { queryClient }]] } },
      );
      const wrapper = await mountSection(queryClient);
      await flushPromises();
      await unlinkButton(wrapper, 'TASK-1').trigger('click');
      await flushPromises();
      await deletes[0].respond(403);

      expect(wrapper.get('[role="alert"]').text()).toBe('ブランチのリンクを外す権限がありません');
      expect(
        operations.state(
          `${forgeOperationScope('tenant-1', 'project-1', 'TASK-1')}branch-unlink/branch-TASK-1/`,
        ),
      ).toBeUndefined();
      expect(unlinkButton(wrapper, 'TASK-1').attributes('disabled')).toBeUndefined();

      // 出ている失敗は、別のタスクへ移ると消える
      await wrapper.setProps({ taskId: 'TASK-2' });
      await flushPromises();
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    });

    it.each([
      ['移った先', ['TASK-2']],
      ['戻った後', ['TASK-2', 'TASK-1']],
    ])('移る前に送った解除の失敗を、%sに出さない', async (_, moves) => {
      const deletes = stubBranches();
      const wrapper = await mountSection();
      await flushPromises();
      await unlinkButton(wrapper, 'TASK-1').trigger('click');
      await flushPromises();
      for (const taskId of moves) {
        await wrapper.setProps({ taskId });
        await flushPromises();
      }

      await deletes[0].respond(500);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    });
  });

  it('取り込み元はタブの行（タブの器の中）に置く', async () => {
    const wrapper = await mountWith({ commits: [commit], issue });

    const source = wrapper.get('[data-forge-issue-source]');
    expect(source.get('a').text()).toBe('acme/backend#12');
    // タブと同じ器の中に置く。横に並べるかは画面の幅ではなく、器の幅（コンテナクエリ）で決める
    const container = wrapper.get('[role="tablist"]').element.closest('[data-forge-tabs]')!;
    expect(container.contains(source.element)).toBe(true);
    expect(container.classList.contains('@container')).toBe(true);
    expect(source.classes()).toEqual(expect.arrayContaining(['@xl:absolute', '@xl:right-0']));
    expect(source.classes().some((name) => name.startsWith('sm:'))).toBe(false);
  });

  describe('取り込み元の取り直し', () => {
    const FORGE = '/api/v1/tenants/tenant-1/projects/project-1/tasks/TASK-1/forge';
    const props = {
      tenantId: 'tenant-1',
      projectId: 'project-1',
      taskId: 'TASK-1',
      tenantDisplayId: 'acme',
      projectKey: 'TASK',
    };
    const synced = { ...issue, last_synced_at: '2026-10-01T00:00:00Z' };
    const pending = { ...synced, pending_push: true };
    const failed = {
      ...synced,
      push_failed_at: '2026-10-02T00:00:00Z',
      push_failure_status: 403,
    };
    const forgeOf = (issue: unknown) =>
      Response.json({ pull_requests: [], commits: [], branches: [], issue });

    const mounted: { unmount: () => void }[] = [];
    beforeEach(() => {
      vi.useFakeTimers();
    });
    afterEach(() => {
      mounted.splice(0).forEach((wrapper) => wrapper.unmount());
      vi.useRealTimers();
    });

    /** `/forge` の GET は respond、再試行の POST は push で答える */
    async function mountPolling(
      respond: () => Response,
      push: () => Response | Promise<Response> = () => new Response(null, { status: 202 }),
    ) {
      const get = vi.fn(respond);
      const posted: string[] = [];
      vi.stubGlobal('fetch', async (request: Request) => {
        const { pathname } = new URL(request.url);
        if (request.method === 'GET' && pathname.endsWith('/forge')) return get();
        posted.push(`${request.method} ${pathname} ${await request.clone().text()}`);
        return push();
      });
      const queryClient = new QueryClient();
      const Host = defineComponent({
        props: {
          taskId: String,
          taskUpdatedAt: String,
          tenantId: { type: String, default: props.tenantId },
          shown: { type: Boolean, default: true },
        },
        setup: (hostProps) => () =>
          hostProps.shown
            ? [
                h(TaskImplementationPullRequests, {
                  ...props,
                  tenantId: hostProps.tenantId,
                  taskId: hostProps.taskId!,
                }),
                h(TaskForgeSection, {
                  ...props,
                  tenantId: hostProps.tenantId,
                  taskId: hostProps.taskId!,
                  taskUpdatedAt: hostProps.taskUpdatedAt,
                }),
              ]
            : [],
      });
      const wrapper = mount(Host, {
        props: { taskId: 'TASK-1', taskUpdatedAt: 'v1' },
        global: { plugins: [[VueQueryPlugin, { queryClient }]] },
      });
      mounted.push(wrapper);
      await vi.advanceTimersByTimeAsync(100);
      return { wrapper, get, posted, queryClient };
    }
    const source = (wrapper: { get: Wrapper['get'] }) =>
      wrapper.get('[data-forge-issue-source]').text();
    const retryButton = (wrapper: { findAll: Wrapper['findAll'] }) =>
      wrapper.findAll('button').find((button) => button.text() === 'もう一度反映');

    it('最終同期を表示した後でも、反映待ちと結果が周期で届く', async () => {
      let current: unknown = synced;
      const { wrapper, get } = await mountPolling(() => forgeOf(current));
      expect(source(wrapper)).toContain('最終同期');
      expect(get).toHaveBeenCalledTimes(1);

      current = pending;
      await vi.advanceTimersByTimeAsync(15_000);
      expect(source(wrapper)).toContain('GitHub への反映待ち');
      // 題の上のピルと並べても、1 周期の要求は 1 回
      expect(get).toHaveBeenCalledTimes(2);

      current = failed;
      await vi.advanceTimersByTimeAsync(3000);
      expect(source(wrapper)).toContain('GitHub へ反映できませんでした');
      expect(get).toHaveBeenCalledTimes(3);
    });

    it('取り直しが 1 回失敗しても、前の内容を出したまま次の周期で追いつく', async () => {
      const responses = [
        () => forgeOf(synced),
        () => Response.json({ message: 'bad gateway' }, { status: 502 }),
        () => forgeOf(failed),
      ];
      const { wrapper } = await mountPolling(() => responses.shift()!());
      await vi.advanceTimersByTimeAsync(15_000);
      expect(responses).toHaveLength(1);
      expect(source(wrapper)).toContain('最終同期');
      expect(wrapper.text()).not.toContain('リポジトリの情報を読み込めませんでした');
      await vi.advanceTimersByTimeAsync(15_000);
      expect(source(wrapper)).toContain('GitHub へ反映できませんでした');
    });

    it('4xx が返ったら取り直しを止め、読み込めなかったと出す', async () => {
      let respond = () => forgeOf(pending);
      const { wrapper, get } = await mountPolling(() => respond());
      respond = () => Response.json({ message: 'not-found' }, { status: 404 });
      await vi.advanceTimersByTimeAsync(3000);
      expect(get).toHaveBeenCalledTimes(2);
      expect(wrapper.text()).toContain('リポジトリの情報を読み込めませんでした');
      await vi.advanceTimersByTimeAsync(60_000);
      expect(get).toHaveBeenCalledTimes(2);
    });

    it('Issue と結び付いていないタスクは取り直さない', async () => {
      const { get } = await mountPolling(() => forgeOf(null));
      await vi.advanceTimersByTimeAsync(60_000);
      expect(get).toHaveBeenCalledTimes(1);
    });

    it('タスクの版が変わったら周期を待たずに 1 回取り直し、別のタスクへ移ったときは重ねない', async () => {
      const { wrapper, get } = await mountPolling(() => forgeOf(null));
      await wrapper.setProps({ taskUpdatedAt: 'v2' });
      await vi.advanceTimersByTimeAsync(100);
      expect(get).toHaveBeenCalledTimes(2);

      await wrapper.setProps({ taskId: 'TASK-2', taskUpdatedAt: 'v9' });
      await vi.advanceTimersByTimeAsync(100);
      expect(get).toHaveBeenCalledTimes(3);
    });

    it('「もう一度反映」は内容を送らずに再試行を要求し、送信中は押せず、forge だけを取り直す', async () => {
      let current: unknown = failed;
      let respondPush!: (response: Response) => void;
      const { wrapper, posted, queryClient } = await mountPolling(
        () => forgeOf(current),
        () => new Promise((resolve) => (respondPush = resolve)),
      );
      const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
      const write = vi.spyOn(queryClient, 'setQueryData');

      await retryButton(wrapper)!.trigger('click');
      await vi.advanceTimersByTimeAsync(0);
      expect(retryButton(wrapper)!.attributes('disabled')).toBeDefined();
      expect(posted).toEqual([`POST ${FORGE}/issue/push `]);

      current = pending;
      respondPush(new Response(null, { status: 202 }));
      await vi.advanceTimersByTimeAsync(100);
      expect(source(wrapper)).toContain('GitHub への反映待ち');
      expect(retryButton(wrapper)).toBeUndefined();
      expect(invalidate.mock.calls.map(([filters]) => filters)).toEqual([
        { queryKey: ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge'] },
      ]);
      expect(write).not.toHaveBeenCalled();
    });

    it('再試行が失敗したら理由を出して、もう一度押せる。別のタスクへは持ち越さない', async () => {
      const { wrapper, posted } = await mountPolling(
        () => forgeOf(failed),
        () => Response.json({ message: 'forbidden' }, { status: 403 }),
      );
      await retryButton(wrapper)!.trigger('click');
      await vi.advanceTimersByTimeAsync(100);
      expect(wrapper.get('[role="alert"]').text()).toBe('もう一度反映できませんでした');
      expect(retryButton(wrapper)!.attributes('disabled')).toBeUndefined();
      await retryButton(wrapper)!.trigger('click');
      await vi.advanceTimersByTimeAsync(100);
      expect(posted).toHaveLength(2);

      await wrapper.setProps({ taskId: 'TASK-2' });
      await vi.advanceTimersByTimeAsync(100);
      expect(retryButton(wrapper)).toBeDefined();
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    });

    /** 再試行の POST を 1 件ずつ待たせ、送った順に答えられるようにする */
    function heldPushes() {
      const held: ((response: Response) => void)[] = [];
      return {
        push: () => new Promise<Response>((resolve) => held.push(resolve)),
        reject: (index: number) =>
          held[index]!(Response.json({ message: 'forbidden' }, { status: 403 })),
      };
    }

    it('応答待ちの間に別のタスクで再試行して戻っても、元のタスクは応答待ちのまま、届いた失敗を出す', async () => {
      const pushes = heldPushes();
      const { wrapper } = await mountPolling(() => forgeOf(failed), pushes.push);
      await retryButton(wrapper)!.trigger('click');
      await vi.advanceTimersByTimeAsync(0);

      await wrapper.setProps({ taskId: 'TASK-2' });
      await vi.advanceTimersByTimeAsync(100);
      expect(retryButton(wrapper)!.attributes('disabled')).toBeUndefined();
      await retryButton(wrapper)!.trigger('click');
      await vi.advanceTimersByTimeAsync(0);

      await wrapper.setProps({ taskId: 'TASK-1' });
      await vi.advanceTimersByTimeAsync(100);
      expect(retryButton(wrapper)!.attributes('disabled')).toBeDefined();
      pushes.reject(0);
      await vi.advanceTimersByTimeAsync(100);
      expect(wrapper.get('[role="alert"]').text()).toBe('もう一度反映できませんでした');
      expect(retryButton(wrapper)!.attributes('disabled')).toBeUndefined();
    });

    it('閉じて開き直しても処理中と閉じていた間の失敗を出し、別のテナントの同じタスクへは持ち越さない', async () => {
      const pushes = heldPushes();
      const { wrapper } = await mountPolling(() => forgeOf(failed), pushes.push);
      await retryButton(wrapper)!.trigger('click');
      await vi.advanceTimersByTimeAsync(0);

      await wrapper.setProps({ tenantId: 'tenant-2' });
      await vi.advanceTimersByTimeAsync(100);
      expect(retryButton(wrapper)!.attributes('disabled')).toBeUndefined();
      await wrapper.setProps({ tenantId: 'tenant-1', shown: false });
      await vi.advanceTimersByTimeAsync(0);
      await wrapper.setProps({ shown: true });
      await vi.advanceTimersByTimeAsync(100);
      expect(retryButton(wrapper)!.attributes('disabled')).toBeDefined();

      await wrapper.setProps({ shown: false });
      pushes.reject(0);
      await vi.advanceTimersByTimeAsync(100);
      await wrapper.setProps({ shown: true });
      await vi.advanceTimersByTimeAsync(100);
      expect(wrapper.get('[role="alert"]').text()).toBe('もう一度反映できませんでした');
    });

    const failedAgain = { ...failed, push_failed_at: '2026-10-03T00:00:00Z' };
    it.each([
      ['反映待ち', { ...failed, pending_push: true }],
      ['成功', synced],
      ['次の失敗', failedAgain],
    ])('断られた再試行の文は、%sへ進んだ後の別の失敗の横に出さない', async (_name, next) => {
      let current: unknown = failed;
      const { wrapper } = await mountPolling(
        () => forgeOf(current),
        () => Response.json({ message: 'unavailable' }, { status: 503 }),
      );
      await retryButton(wrapper)!.trigger('click');
      await vi.advanceTimersByTimeAsync(100);
      expect(wrapper.find('[role="alert"]').exists()).toBe(true);
      // 状態が変わらない取り直しでは消さない
      await vi.advanceTimersByTimeAsync(15_000);
      expect(wrapper.find('[role="alert"]').exists()).toBe(true);

      current = next;
      await vi.advanceTimersByTimeAsync(15_000);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
      current = failedAgain;
      await vi.advanceTimersByTimeAsync(15_000);
      expect(source(wrapper)).toContain('GitHub へ反映できませんでした');
      expect(retryButton(wrapper)!.attributes('disabled')).toBeUndefined();
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);

      // 新しい失敗でも、押して断られたら出す
      await retryButton(wrapper)!.trigger('click');
      await vi.advanceTimersByTimeAsync(100);
      expect(wrapper.find('[role="alert"]').exists()).toBe(true);
    });
  });

  it('取り込み元が無ければ行を出さない', async () => {
    const wrapper = await mountWith({ commits: [commit] });
    expect(wrapper.find('[data-forge-issue-source]').exists()).toBe(false);
  });

  it('未解決のレビュー指摘の件数は行に出さず、ホバーカードへ回す', async () => {
    const wrapper = await mountWith({
      pull_requests: [
        { ...pullRequest, id: 'pr-1', number: 87, unresolved: 2 },
        { ...pullRequest, id: 'pr-2', number: 88, unresolved: 0 },
        { ...pullRequest, id: 'pr-3', number: 89, unresolved: null },
      ],
    });
    // カードの中身は HoverCard の panel に描かれる。レビューのある PR だけリンクを持つ
    const badges = wrapper.findAll('[data-forge-pull-request-card] [data-forge-unresolved]');
    expect(badges.map((b) => b.text())).toEqual(['レビュー 2 件が未解決', '未解決なし']);
    expect(badges[0]!.attributes('href')).toBe('/acme/projects/TASK/reviews/87');
    expect(badges[1]!.attributes('href')).toBe('/acme/projects/TASK/reviews/88');
    // 行そのもの（カードの外）には出さない
    for (const row of wrapper.findAll('[data-forge-pull-request]')) {
      const outside = row.element.cloneNode(true) as HTMLElement;
      for (const card of outside.querySelectorAll('[data-forge-pull-request-card]')) card.remove();
      expect(outside.textContent).not.toContain('未解決');
    }
  });
});
