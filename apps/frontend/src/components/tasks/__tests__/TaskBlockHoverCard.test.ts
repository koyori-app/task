import { afterEach, expect, it, vi } from 'vitest';
import { defineComponent, h } from 'vue';
import { enableAutoUnmount, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';

import TaskBlockHoverCard from '../TaskBlockHoverCard.vue';

enableAutoUnmount(afterEach);
afterEach(() => vi.unstubAllGlobals());

// HoverCard の開閉通知だけを代行し、起点の data 属性から取得して描くところを確かめる
const HoverCard = defineComponent({
  props: ['onOpenChange', 'disabled'],
  setup(props, { slots }) {
    return () =>
      h('div', { 'data-disabled': String(!!props.disabled) }, [
        h(
          'button',
          {
            'data-open': '',
            onClick: (event: MouseEvent) => {
              const kind = (event.currentTarget as HTMLElement).dataset.kind ?? 'blocked';
              const el = document.createElement('button');
              Object.assign(el.dataset, { taskId: 't-1', taskSeqId: '1', taskBlockMark: kind });
              props.onOpenChange(true, el);
            },
          },
          'open',
        ),
        slots.content?.(),
      ]);
  },
});

const statuses = [
  { id: 'todo', name: '未着手', color: '#ff0000', is_done_state: false },
  { id: 'done', name: '完了', color: '#00ff00', is_done_state: true },
];
const entry = (seq: number, status: string, archived = false) => ({
  relation_id: `r-${seq}`,
  id: `t-${seq}`,
  seq_id: seq,
  title: `タスク ${seq}`,
  status_id: status,
  is_archived: archived,
});

function mountCard(response: () => Response) {
  const fetch = vi.fn(async () => response());
  vi.stubGlobal('fetch', fetch);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = mount(TaskBlockHoverCard, {
    props: {
      container: null,
      tenantId: 'tenant',
      projectId: 'project',
      projectKey: 'ENG',
      tenantDisplayId: 'acme',
      statuses: statuses as never,
    },
    global: { plugins: [[VueQueryPlugin, { queryClient: client }]], stubs: { HoverCard } },
  });
  return { wrapper, fetch, client };
}

const ok = () =>
  new Response(
    JSON.stringify({
      parent: null,
      subtasks: [],
      blocked_by: [
        entry(52, 'todo'),
        entry(53, 'done'),
        entry(54, 'todo', true),
        entry(60, 'todo'),
      ],
      blocks: [entry(70, 'todo')],
    }),
    { status: 200, headers: { 'Content-Type': 'application/json' } },
  );

it('開く前は通信しない', async () => {
  const { fetch } = mountCard(ok);
  await new Promise((resolve) => setTimeout(resolve, 20));
  expect(fetch).not.toHaveBeenCalled();
});

it('ホバーで relations を取り、完了・アーカイブ済みを除いた相手を状態の色・ID・題・状態名で出す', async () => {
  const { wrapper, fetch } = mountCard(ok);
  await wrapper.get('[data-open]').trigger('click');
  await vi.waitFor(() =>
    expect(wrapper.findAll('[data-task-block-card-list] button')).toHaveLength(2),
  );
  const url = String((fetch.mock.calls[0] as unknown as [Request])[0].url);
  expect(url).toContain('/tenants/tenant/projects/project/tasks/t-1/relations');
  const rows = wrapper.findAll('[data-task-block-card-list] button');
  expect(rows.map((r) => r.text())).toEqual(['ENG-52タスク 52未着手', 'ENG-60タスク 60未着手']);
  expect(rows[0]!.get('span').attributes('style')).toContain('background-color');
  expect(wrapper.get('[data-task-block-card-list]').classes()).toEqual(
    expect.arrayContaining(['max-h-56', 'overflow-y-auto']),
  );
  expect(wrapper.text()).toContain('ENG-1 が待っているタスク');
  // 相手の行は詳細を開く
  await rows[1]!.trigger('click');
  expect(wrapper.emitted('openTask')).toEqual([[60]]);
  // 末尾の「ブロック関係を編集」
  const edit = wrapper.get('[data-task-block-edit]');
  expect(edit.attributes('href')).toBe('/acme/projects/ENG/tasks/ENG-1#blocking');
  await edit.trigger('click', { button: 0 });
  expect(wrapper.emitted('editBlocking')).toEqual([[1]]);
});

it('取得に失敗しても再試行と「ブロック関係を編集」を出す', async () => {
  const { wrapper } = mountCard(
    () => new Response(JSON.stringify({ message: 'not-found' }), { status: 404 }),
  );
  await wrapper.get('[data-open]').trigger('click');
  await vi.waitFor(() => expect(wrapper.find('[role="alert"]').exists()).toBe(true));
  expect(wrapper.text()).toContain('再試行');
  await wrapper.get('[data-task-block-edit]').trigger('click', { button: 0 });
  expect(wrapper.emitted('editBlocking')).toEqual([[1]]);
});

it('修飾キー付きのクリックはリンクに任せる', async () => {
  const { wrapper } = mountCard(ok);
  await wrapper.get('[data-open]').trigger('click');
  await wrapper.get('[data-task-block-edit]').trigger('click', { button: 0, metaKey: true });
  expect(wrapper.emitted('editBlocking')).toBeUndefined();
});

it('閉じた後は無効化されてもプロジェクトが替わっても取り直さない', async () => {
  const { wrapper, fetch, client } = mountCard(ok);
  await wrapper.get('[data-open]').trigger('click');
  await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
  const onOpenChange = wrapper.findComponent(HoverCard).props('onOpenChange');
  onOpenChange(false, document.createElement('button'));
  await client.invalidateQueries();
  await wrapper.setProps({ projectId: 'other' });
  await new Promise((resolve) => setTimeout(resolve, 20));
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('disabled を HoverCard へ渡す', () => {
  const { wrapper } = mountCard(ok);
  expect(wrapper.get('[data-disabled]').attributes('data-disabled')).toBe('false');
});
