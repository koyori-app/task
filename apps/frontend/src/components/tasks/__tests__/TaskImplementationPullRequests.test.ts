import { afterEach, describe, expect, it, vi } from 'vitest';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { defineComponent, h, shallowReactive } from 'vue';

import TaskForgeSection from '../TaskForgeSection.vue';
import TaskImplementationPullRequests from '../TaskImplementationPullRequests.vue';

enableAutoUnmount(afterEach);
afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const pullRequest = (overrides: Record<string, unknown> = {}) => ({
  id: 'pr-231',
  project_id: 'project-1',
  host: 'github',
  host_url: 'https://github.com',
  repo_owner: 'acme',
  repo_name: 'backend',
  number: 231,
  title: 'feat: タスク詳細のリデザイン (TASK-1)',
  author_handle: 'yupix',
  state: 'open',
  html_url: 'https://github.com/acme/backend/pull/231',
  merged_at: null,
  merge_effects_processed_at: null,
  commits_complete: true,
  sources: ['title'],
  closes: false,
  role: 'implementation',
  head_branch: 'feat/task-detail',
  unresolved: 2,
  ...overrides,
});

const props = {
  tenantId: 'tenant-1',
  projectId: 'project-1',
  taskId: 'TASK-1',
  tenantDisplayId: 'acme',
  projectKey: 'TASK',
};

/** forge の応答を持つ fetch。書き込みは `write` で受ける */
function stubForge(
  pullRequests: () => object[],
  write: (request: Request) => Response = () => new Response(null, { status: 204 }),
) {
  const calls: { method: string; path: string; body: unknown }[] = [];
  vi.stubGlobal('fetch', async (request: Request) => {
    const path = new URL(request.url).pathname;
    const body = request.method === 'PUT' ? await request.clone().json() : null;
    calls.push({ method: request.method, path, body });
    if (request.method !== 'GET') return write(request);
    if (path.endsWith('/forge')) {
      return Response.json({ pull_requests: pullRequests(), commits: [], branches: [] });
    }
    return Response.json({ items: [] });
  });
  return calls;
}

async function mountPills(
  queryClient = new QueryClient(),
  component = TaskImplementationPullRequests,
  hostProps = props,
) {
  // 複数の根を持つ（メタ行の flex にピルを直に並べる）ので、器で包んで引く
  const Host = defineComponent({
    render: () => h('div', { 'data-host': '' }, [h(component, { ...hostProps })]),
  });
  const wrapper = mount(Host, {
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  });
  await flushPromises();
  return wrapper;
}

type Wrapper = Awaited<ReturnType<typeof mountPills>>;
const pills = (wrapper: Wrapper) => wrapper.findAll('[data-implementation-pull-request]');
const menuItems = (root: { findAll: Wrapper['findAll'] }) =>
  root
    .findAll('[role="menuitem"]')
    .map((item) => item.text())
    .filter((text) => text !== '項目がありません');
const menuItem = (root: { findAll: Wrapper['findAll'] }, text: string) =>
  root.findAll('[role="menuitem"]').find((item) => item.text() === text)!;

describe('TaskImplementationPullRequests', () => {
  it('implementation の PR だけがピルになる（状態のアイコンと番号。状態の文字は読み上げ専用）', async () => {
    stubForge(() => [
      pullRequest(),
      pullRequest({ id: 'pr-87', number: 87, role: 'mention' }),
      pullRequest({ id: 'pr-240', number: 240, state: 'merged', merge_effects_processed_at: 'x' }),
    ]);
    const wrapper = await mountPills();

    expect(pills(wrapper)).toHaveLength(2);
    const triggers = pills(wrapper).map((pill) => pill.get('button[aria-label$="の操作"]'));
    expect(triggers.map((trigger) => trigger.text().replace(/\s+/g, ''))).toEqual([
      '#231Open',
      '#240Merged',
    ]);
    expect(wrapper.text()).not.toContain('#87');
  });

  it('0 件は何も描かない', async () => {
    stubForge(() => [pullRequest({ role: 'mention' })]);
    const wrapper = await mountPills();

    expect(pills(wrapper)).toHaveLength(0);
    const host = wrapper.get('[data-host]').element.cloneNode(true) as HTMLElement;
    for (const dialog of host.querySelectorAll('dialog')) dialog.remove();
    expect(host.textContent!.trim()).toBe('');
  });

  it('ホバーカードに PR の題・作者・ブランチ・未解決のレビューを出す', async () => {
    stubForge(() => [pullRequest()]);
    const card = (await mountPills()).get('[data-forge-pull-request-card]');

    expect(card.text()).toContain('feat: タスク詳細のリデザイン (TASK-1)');
    expect(card.text()).toContain('yupix');
    expect(card.text()).toContain('feat/task-detail');
    const review = card.get('[data-forge-unresolved]');
    expect(review.text()).toBe('レビュー 2 件が未解決');
    expect(review.attributes('href')).toBe('/acme/projects/TASK/reviews/231');
  });

  it('レビューの無い PR のカードは区切りから下を出さず、ブランチ名の無い PR はブランチを出さない', async () => {
    stubForge(() => [pullRequest({ unresolved: null, head_branch: null })]);
    const card = (await mountPills()).get('[data-forge-pull-request-card]');

    expect(card.find('[data-forge-unresolved]').exists()).toBe(false);
    expect(card.find('.border-t').exists()).toBe(false);
    expect(card.text()).not.toContain('feat/task-detail');
  });

  it('メニューは ホストで開く・言及に戻す・リンクを外す', async () => {
    stubForge(() => [pullRequest()]);
    const wrapper = await mountPills();

    expect(menuItems(pills(wrapper)[0])).toEqual(['GitHub で開く', '言及に戻す', 'リンクを外す']);

    const open = vi.spyOn(window, 'open').mockReturnValue(null);
    await menuItem(wrapper, 'GitHub で開く').trigger('click');
    expect(open).toHaveBeenCalledWith(
      'https://github.com/acme/backend/pull/231',
      '_blank',
      'noopener,noreferrer',
    );
  });

  it('http(s) でない URL の PR には「開く」を出さない', async () => {
    stubForge(() => [pullRequest({ html_url: 'javascript:alert(1)' })]);
    expect(menuItems(await mountPills())).toEqual(['言及に戻す', 'リンクを外す']);
  });

  it('「言及に戻す」は PUT …/role を送り、取り直すとピルが消える', async () => {
    let role = 'implementation';
    const calls = stubForge(
      () => [pullRequest({ role })],
      () => {
        role = 'mention';
        return Response.json(pullRequest({ role }));
      },
    );
    const queryClient = new QueryClient();
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
    const wrapper = await mountPills(queryClient);

    await menuItem(wrapper, '言及に戻す').trigger('click');
    // 応答まで表示は変えない
    expect(pills(wrapper)).toHaveLength(1);
    await flushPromises();

    expect(calls.filter((call) => call.method === 'PUT')).toEqual([
      {
        method: 'PUT',
        path: '/api/v1/tenants/tenant-1/projects/project-1/tasks/TASK-1/forge/pull-requests/pr-231/role',
        body: { role: 'mention' },
      },
    ]);
    expect(
      invalidate.mock.calls.map(([filters]) => (filters as { queryKey?: unknown }).queryKey),
    ).toEqual([
      ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge'],
      ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/activities'],
    ]);
    expect(pills(wrapper)).toHaveLength(0);
  });

  it('役割を変えられなければピルを残して知らせる', async () => {
    stubForge(
      () => [pullRequest()],
      () => Response.json({ message: 'forbidden' }, { status: 403 }),
    );
    const wrapper = await mountPills();

    await menuItem(wrapper, '言及に戻す').trigger('click');
    await flushPromises();

    expect(wrapper.get('[role="alert"]').text()).toBe('PR の役割を変えられませんでした');
    expect(pills(wrapper)).toHaveLength(1);
  });

  it('「リンクを外す」は確認してから DELETE を送る', async () => {
    let linked = true;
    const calls = stubForge(
      () => (linked ? [pullRequest()] : []),
      () => {
        linked = false;
        return new Response(null, { status: 204 });
      },
    );
    const wrapper = await mountPills();

    await menuItem(wrapper, 'リンクを外す').trigger('click');
    expect(calls.some((call) => call.method === 'DELETE')).toBe(false);
    expect(wrapper.text()).toContain('#231 とこのタスクのリンクをすべて外します');

    await wrapper
      .findAll('button')
      // メニューの項目ではなく、確認のダイアログのボタン
      .find((button) => button.text() === 'リンクを外す' && !button.attributes('role'))!
      .trigger('click');
    await flushPromises();

    expect(calls.filter((call) => call.method === 'DELETE').map((call) => call.path)).toEqual([
      '/api/v1/tenants/tenant-1/projects/project-1/tasks/TASK-1/forge/pull-requests/pr-231',
    ]);
    expect(pills(wrapper)).toHaveLength(0);
  });

  describe('別のタスクへ移ったとき', () => {
    const confirmButton = (wrapper: Wrapper) =>
      wrapper
        .findAll('button')
        .find(
          (button) =>
            /^(リンクを外す|外しています…)$/.test(button.text()) && !button.attributes('role'),
        )!;
    const dialogText = '#231 とこのタスクのリンクをすべて外します';

    it.each([
      ['別のタスク', { taskId: 'TASK-2' }],
      ['別のテナントの同じ表示 ID のタスク', { tenantId: 'tenant-2', projectId: 'project-2' }],
    ])('%sへ移ったら、リンクを外す確認を閉じる', async (_, moved) => {
      const calls = stubForge(() => [pullRequest()]);
      const current = shallowReactive({ ...props });
      const wrapper = await mountPills(undefined, undefined, current);
      await menuItem(wrapper, 'リンクを外す').trigger('click');
      expect(wrapper.text()).toContain(dialogText);

      Object.assign(current, moved);
      await flushPromises();
      expect(wrapper.text()).not.toContain(dialogText);
      await confirmButton(wrapper).trigger('click');
      await flushPromises();
      expect(calls.some((call) => call.method === 'DELETE')).toBe(false);
    });

    it.each([
      ['成功', 204],
      ['失敗', 500],
    ])('移る前の解除が後から%sしても、移った先で開いた確認に触らない', async (_, status) => {
      let respond!: () => void;
      const gate = new Promise<void>((resolve) => (respond = resolve));
      stubForge(() => [pullRequest()]);
      const base = globalThis.fetch as unknown as (request: Request) => Promise<Response>;
      vi.stubGlobal('fetch', async (request: Request) => {
        if (request.method !== 'DELETE') return base(request);
        await gate;
        return status === 204 ? new Response(null, { status }) : Response.json({}, { status });
      });
      const current = shallowReactive({ ...props });
      const wrapper = await mountPills(undefined, undefined, current);
      await menuItem(wrapper, 'リンクを外す').trigger('click');
      await confirmButton(wrapper).trigger('click');
      current.taskId = 'TASK-2';
      await flushPromises();
      await menuItem(wrapper, 'リンクを外す').trigger('click');

      respond();
      await flushPromises();
      expect(wrapper.text()).toContain(dialogText);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    });

    it.each([
      ['別のタスク', { taskId: 'TASK-2' }, 'tenant-1/projects/project-1/tasks/TASK-2'],
      [
        '別のテナントの同じ表示 ID のタスク',
        { tenantId: 'tenant-2', projectId: 'project-2' },
        'tenant-2/projects/project-2/tasks/TASK-1',
      ],
    ])(
      '移る前の解除と役割の変更の応答を待つ間も、%sの操作を止めない',
      async (_, moved, movedPath) => {
        const sent: string[] = [];
        stubForge(() => [pullRequest()]);
        const base = globalThis.fetch as unknown as (request: Request) => Promise<Response>;
        vi.stubGlobal('fetch', (request: Request) => {
          if (request.method === 'GET') return base(request);
          sent.push(`${request.method} ${new URL(request.url).pathname}`);
          return new Promise<Response>(() => {});
        });
        const sentTo = (task: string) => [
          `PUT /api/v1/tenants/${task}/forge/pull-requests/pr-231/role`,
          `DELETE /api/v1/tenants/${task}/forge/pull-requests/pr-231`,
        ];
        const current = shallowReactive({ ...props });
        const wrapper = await mountPills(undefined, undefined, current);
        const operate = async () => {
          await menuItem(wrapper, '言及に戻す').trigger('click');
          await menuItem(wrapper, 'リンクを外す').trigger('click');
          await confirmButton(wrapper).trigger('click');
          await flushPromises();
        };
        await operate();
        const before = sentTo('tenant-1/projects/project-1/tasks/TASK-1');
        expect(sent).toEqual(before);
        expect(confirmButton(wrapper).text()).toBe('外しています…');

        Object.assign(current, moved);
        await flushPromises();
        await menuItem(wrapper, 'リンクを外す').trigger('click');
        expect(confirmButton(wrapper).text()).toBe('リンクを外す');
        await operate();
        expect(sent).toEqual([...before, ...sentTo(movedPath)]);

        // 元のタスクへ戻ると応答待ちのままなので、同じ宛先へ二重に送らない
        Object.assign(current, props);
        await flushPromises();
        await operate();
        expect(confirmButton(wrapper).text()).toBe('外しています…');
        expect(sent).toHaveLength(4);
      },
    );

    it('解除の応答を待つ間に移って戻っても、別の PR の解除は止めず、同じ PR には二重に送らない', async () => {
      const sent: string[] = [];
      stubForge(() => [pullRequest(), pullRequest({ id: 'pr-87', number: 87 })]);
      const base = globalThis.fetch as unknown as (request: Request) => Promise<Response>;
      vi.stubGlobal('fetch', (request: Request) => {
        if (request.method === 'GET') return base(request);
        sent.push(new URL(request.url).pathname.split('/').at(-1)!);
        return new Promise<Response>(() => {});
      });
      const current = shallowReactive({ ...props });
      const wrapper = await mountPills(undefined, undefined, current);
      const requestUnlink = async (index: number) => {
        await menuItem(pills(wrapper)[index], 'リンクを外す').trigger('click');
        await flushPromises();
      };
      await requestUnlink(0);
      await confirmButton(wrapper).trigger('click');
      await flushPromises();
      expect(sent).toEqual(['pr-231']);

      current.taskId = 'TASK-2';
      await flushPromises();
      current.taskId = 'TASK-1';
      await flushPromises();
      await requestUnlink(1);
      expect(confirmButton(wrapper).text()).toBe('リンクを外す');
      const cancel = wrapper.findAll('button').find((b) => b.text() === 'キャンセル')!;
      await cancel.trigger('click');
      expect(wrapper.text()).not.toContain('#87 とこのタスクのリンクをすべて外します');

      await requestUnlink(0);
      expect(confirmButton(wrapper).text()).toBe('外しています…');
      await confirmButton(wrapper).trigger('click');
      expect(sent).toEqual(['pr-231']);
      await requestUnlink(1);
      await confirmButton(wrapper).trigger('click');
      await flushPromises();
      expect(sent).toEqual(['pr-231', 'pr-87']);
    });

    it.each([
      ['失敗してから移った', false],
      ['移った後に失敗した', true],
    ])('役割の変更が%sとき、移った先にエラーを出さない', async (_, late) => {
      let respond!: () => void;
      const gate = new Promise<void>((resolve) => (respond = resolve));
      stubForge(() => [pullRequest()]);
      const base = globalThis.fetch as unknown as (request: Request) => Promise<Response>;
      vi.stubGlobal('fetch', async (request: Request) => {
        if (request.method !== 'PUT') return base(request);
        await gate;
        return Response.json({}, { status: 500 });
      });
      const current = shallowReactive({ ...props });
      const wrapper = await mountPills(undefined, undefined, current);
      await menuItem(wrapper, '言及に戻す').trigger('click');
      if (!late) {
        respond();
        await flushPromises();
        expect(wrapper.find('[role="alert"]').exists()).toBe(true);
      }

      current.taskId = 'TASK-2';
      await flushPromises();
      respond();
      await flushPromises();
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    });

    /** GET 以外の応答を保留する fetch。送った順に `writes` に並び、`respond` で返す */
    function holdWrites() {
      const base = globalThis.fetch as unknown as (request: Request) => Promise<Response>;
      const writes: { target: string; respond: (status: number) => Promise<void> }[] = [];
      vi.stubGlobal('fetch', (request: Request) => {
        if (request.method === 'GET') return base(request);
        return new Promise<Response>((resolve) => {
          writes.push({
            target: `${request.method} ${new URL(request.url).pathname.split('/pull-requests/')[1]}`,
            respond: async (status) => {
              resolve(
                status === 204 ? new Response(null, { status }) : Response.json({}, { status }),
              );
              await flushPromises();
            },
          });
        });
      });
      return writes;
    }
    async function unlink(wrapper: Wrapper, index: number) {
      await menuItem(pills(wrapper)[index], 'リンクを外す').trigger('click');
      await confirmButton(wrapper).trigger('click');
      await flushPromises();
    }
    async function moveAndBack(current: { taskId: string }) {
      current.taskId = 'TASK-2';
      await flushPromises();
      current.taskId = 'TASK-1';
      await flushPromises();
    }

    it('2 つの解除が送った順と逆に成功しても、先に送った PR の確認は閉じ、再送できない', async () => {
      let linked = [pullRequest({ id: 'pr-87', number: 87 }), pullRequest()];
      stubForge(() => linked);
      const writes = holdWrites();
      const current = shallowReactive({ ...props });
      const wrapper = await mountPills(undefined, undefined, current);
      await unlink(wrapper, 1);
      await moveAndBack(current);
      await unlink(wrapper, 0);
      linked = [pullRequest()];
      await writes[1].respond(204);

      await menuItem(pills(wrapper)[0], 'リンクを外す').trigger('click');
      expect(wrapper.text()).toContain(dialogText);
      expect(confirmButton(wrapper).text()).toBe('外しています…');

      linked = [];
      await writes[0].respond(204);
      expect(wrapper.text()).not.toContain(dialogText);
      await confirmButton(wrapper).trigger('click');
      await flushPromises();
      expect(writes.map(({ target }) => target)).toEqual(['DELETE pr-231', 'DELETE pr-87']);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    });

    it('解除の応答を待つ間に作り直された画面の確認にも、失敗を出す', async () => {
      stubForge(() => [pullRequest()]);
      const writes = holdWrites();
      const queryClient = new QueryClient();
      const before = await mountPills(queryClient);
      await unlink(before, 0);
      before.unmount();

      const wrapper = await mountPills(queryClient);
      await menuItem(wrapper, 'リンクを外す').trigger('click');
      expect(confirmButton(wrapper).text()).toBe('外しています…');
      await writes[0].respond(500);
      expect(wrapper.get('[role="alert"]').text()).toBe('リンクを外せませんでした');
      expect(confirmButton(wrapper).text()).toBe('リンクを外す');
    });

    it('別のタスクにいる間に解除が失敗したら、戻ると 1 行で出し、確認を開き直すと消える', async () => {
      stubForge(() => [pullRequest()]);
      const writes = holdWrites();
      const current = shallowReactive({ ...props });
      const wrapper = await mountPills(undefined, undefined, current);
      await unlink(wrapper, 0);
      current.taskId = 'TASK-2';
      await flushPromises();
      await writes[0].respond(500);
      // 移った先には出さない
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);

      current.taskId = 'TASK-1';
      await flushPromises();
      expect(wrapper.get('[role="alert"]').text()).toBe('PR のリンクを外せませんでした');

      // 送る前の確認の中に、前回の失敗を出さない
      await menuItem(wrapper, 'リンクを外す').trigger('click');
      expect(wrapper.text()).toContain(dialogText);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    });

    it('別のタスクにいる間に役割の変更が失敗したら、戻ると出す', async () => {
      stubForge(() => [pullRequest()]);
      const writes = holdWrites();
      const current = shallowReactive({ ...props });
      const wrapper = await mountPills(undefined, undefined, current);
      await menuItem(wrapper, '言及に戻す').trigger('click');
      current.taskId = 'TASK-2';
      await flushPromises();
      await writes[0].respond(500);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);

      current.taskId = 'TASK-1';
      await flushPromises();
      expect(wrapper.get('[role="alert"]').text()).toBe('PR の役割を変えられませんでした');
    });

    it('見ている間の解除の失敗は確認の中だけに出し、1 行は出さない', async () => {
      stubForge(() => [pullRequest()]);
      const writes = holdWrites();
      const wrapper = await mountPills();
      await unlink(wrapper, 0);
      await writes[0].respond(500);

      expect(wrapper.findAll('[role="alert"]').map((alert) => alert.text())).toEqual([
        'リンクを外せませんでした',
      ]);
    });

    it('別のタスクにいる間に解除が成功したら、戻って取り直しを待つ間も外した PR を出さない', async () => {
      stubForge(() => [pullRequest()]);
      const writes = holdWrites();
      const current = shallowReactive({ ...props });
      const wrapper = await mountPills(undefined, undefined, current);
      await unlink(wrapper, 0);
      current.taskId = 'TASK-2';
      await flushPromises();
      await writes[0].respond(204);

      const base = globalThis.fetch as unknown as (request: Request) => Promise<Response>;
      vi.stubGlobal('fetch', (request: Request) =>
        request.url.endsWith('/tasks/TASK-1/forge') ? new Promise(() => {}) : base(request),
      );
      expect(pills(wrapper)).toHaveLength(1);
      current.taskId = 'TASK-1';
      await flushPromises();
      expect(pills(wrapper)).toHaveLength(0);
    });

    it('解除より前に始まった一覧の取得が後から届いても、外した PR を戻さない', async () => {
      stubForge(() => [pullRequest()]);
      const writes = holdWrites();
      const base = globalThis.fetch as unknown as (request: Request) => Promise<Response>;
      const queryClient = new QueryClient();
      const wrapper = await mountPills(queryClient);
      await unlink(wrapper, 0);

      const reads: ((response: Response) => void)[] = [];
      vi.stubGlobal('fetch', (request: Request) =>
        request.url.endsWith('/forge')
          ? new Promise<Response>((resolve) => reads.push(resolve))
          : base(request),
      );
      void queryClient.invalidateQueries();
      await flushPromises();
      expect(reads).toHaveLength(1);
      await writes[0].respond(204);
      reads[0](Response.json({ pull_requests: [pullRequest()], commits: [], branches: [] }));
      await flushPromises();
      expect(pills(wrapper)).toHaveLength(0);
    });

    it('役割の変更の応答を待つ間も、同じタスクの別の PR の役割は変えられる', async () => {
      stubForge(() => [pullRequest(), pullRequest({ id: 'pr-87', number: 87 })]);
      const writes = holdWrites();
      const wrapper = await mountPills();
      const item = (index: number) => menuItem(pills(wrapper)[index], '言及に戻す');
      await item(0).trigger('click');
      await flushPromises();
      expect(item(0).attributes('aria-disabled')).toBeDefined();
      expect(item(1).attributes('aria-disabled')).toBeUndefined();

      await item(1).trigger('click');
      await flushPromises();
      expect(writes.map(({ target }) => target)).toEqual(['PUT pr-231/role', 'PUT pr-87/role']);
    });

    it('移った後に役割の変更が失敗したら、元のタスクへ戻ったときに知らせ、見て離れたら消す', async () => {
      stubForge(() => [pullRequest()]);
      const writes = holdWrites();
      const current = shallowReactive({ ...props });
      const wrapper = await mountPills(undefined, undefined, current);
      await menuItem(wrapper, '言及に戻す').trigger('click');
      current.taskId = 'TASK-2';
      await flushPromises();
      await writes[0].respond(500);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);

      current.taskId = 'TASK-1';
      await flushPromises();
      expect(wrapper.get('[role="alert"]').text()).toBe('PR の役割を変えられませんでした');
      await moveAndBack(current);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    });

    it('解除が失敗と返っても、取り直した一覧に PR が無ければ確認を閉じ、再びリンクされても開かない', async () => {
      let linked = [pullRequest()];
      stubForge(() => linked);
      const writes = holdWrites();
      const queryClient = new QueryClient();
      const wrapper = await mountPills(queryClient);
      await unlink(wrapper, 0);
      linked = [];
      await writes[0].respond(404);
      expect(wrapper.text()).not.toContain(dialogText);
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
      expect(pills(wrapper)).toHaveLength(0);

      linked = [pullRequest()];
      await queryClient.invalidateQueries();
      await flushPromises();
      expect(pills(wrapper)).toHaveLength(1);
      expect(wrapper.text()).not.toContain(dialogText);
    });
  });

  it('自動完了が未適用の PR はピルに点を付け、メニューから確認を開ける', async () => {
    stubForge(() => [
      pullRequest({ state: 'merged', merged_at: '2026-10-01T00:00:00Z' }),
      pullRequest({ id: 'pr-240', number: 240 }),
    ]);
    const wrapper = await mountPills();

    const [pending, plain] = pills(wrapper);
    expect(pending.find('[data-merge-effects-dot]').exists()).toBe(true);
    expect(plain.find('[data-merge-effects-dot]').exists()).toBe(false);
    expect(menuItems(pending)).toContain('自動完了の未適用を確認');
    expect(menuItems(plain)).not.toContain('自動完了の未適用を確認');
    // 札そのものは描かない（ダイアログだけを持つ）
    expect(wrapper.find('[data-merge-effects-badge]').exists()).toBe(false);
    expect(pending.get('[data-forge-card-merge-effects]').text()).toBe(
      'マージ済み（自動完了は未適用）',
    );

    await menuItem(pending, '自動完了の未適用を確認').trigger('click');
    expect(wrapper.text()).toContain('#231 の自動完了は未適用です');
  });

  it('リポジトリ欄と同じクエリキーを使い、forge の取得は 1 回で済む', async () => {
    const calls = stubForge(() => [pullRequest()]);
    const Both = defineComponent({
      props: Object.keys(props),
      setup: (p) => () => [
        h(TaskImplementationPullRequests, p as never),
        h(TaskForgeSection, p as never),
      ],
    });
    const wrapper = await mountPills(new QueryClient(), Both as never);

    expect(calls.filter((call) => call.path.endsWith('/forge'))).toHaveLength(1);
    expect(pills(wrapper)).toHaveLength(1);
    // 実装の PR はリポジトリ欄の一覧には出ない
    expect(wrapper.find('[data-forge-pull-request]').exists()).toBe(false);
  });
});
