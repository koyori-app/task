import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import { expect, fn, userEvent, waitFor } from 'storybook/test';
import { provide, ref } from 'vue';

import TaskBlockHoverCard from '@/components/tasks/TaskBlockHoverCard.vue';
import TaskBlockMark from '@/components/tasks/TaskBlockMark.vue';
import { TASK_RELATIONS_PATH } from '@/composables/useTaskSubtasks';
import type { components } from '@/generated/api';

type StatusResponse = components['schemas']['ProjectStatusResponse'];

const status = (id: string, name: string, color: string, done = false): StatusResponse => ({
  id,
  name,
  color,
  position: 0,
  is_default: false,
  is_done_state: done,
  is_default_done: false,
  category: done ? ('done' as const) : ('todo' as const),
  project_id: 'project-1',
  created_at: '2026-06-01T00:00:00Z',
});
const STATUSES = [
  status('todo', '未着手', '#94a3b8'),
  status('doing', '進行中', '#3b82f6'),
  status('done', '完了', '#22c55e', true),
];
const TITLES = ['認証の土台を作る', 'API の型を直す', 'ログイン画面のエラー表示を直す'];

const entry = (seq: number, statusId: string) => ({
  relation_id: `relation-${seq}`,
  id: `task-${seq}`,
  project_id: 'project-1',
  seq_id: seq,
  title: TITLES[seq % TITLES.length]!,
  description: null,
  status_id: statusId,
  priority: 'Medium',
  progress_pct: 0,
  is_archived: false,
  assignees: [],
  labels: [],
  created_at: '2026-06-01T00:00:00Z',
  updated_at: '2026-06-01T00:00:00Z',
});

/** 待っている側は blocker が 12 件（カードの中でスクロールする）、うち 1 件は完了で数えない */
const relations = {
  parent: null,
  subtasks: [],
  blocked_by: [
    ...Array.from({ length: 12 }, (_, i) => entry(52 + i, i % 2 ? 'doing' : 'todo')),
    entry(90, 'done'),
  ],
  blocks: [entry(70, 'todo'), entry(71, 'doing')],
};

const ROWS = [
  { name: '1 件待ち', taskId: 'task-1', seqId: 1, blockers: [52] },
  { name: '複数件待ち', taskId: 'task-2', seqId: 2, blockers: [52, 53, 54, 55, 56, 57, 58, 59] },
  { name: '止めている', taskId: 'task-3', seqId: 3, blockingCount: 5 },
  { name: '両方', taskId: 'task-4', seqId: 4, blockers: [52], blockingCount: 2 },
].map((row) => ({
  ...row,
  blockers: (row.blockers ?? []).map((seq) => ({ id: `task-${seq}`, seq_id: seq })),
}));

const onEdit = fn();
const onEditBlocking = fn();

const meta = {
  title: 'Components/Tasks/TaskBlockMark',
  decorators: [
    (story) => ({
      components: { story },
      setup() {
        // 取り直さずにキャッシュだけで描く（Storybook には API が無い）
        const queryClient = new QueryClient({
          defaultOptions: { queries: { staleTime: Infinity, retry: false } },
        });
        for (const row of ROWS)
          queryClient.setQueryData(
            [
              'get',
              TASK_RELATIONS_PATH,
              {
                params: {
                  path: { tenant_id: 'tenant-1', project_id: 'project-1', id: row.taskId },
                },
              },
            ],
            relations,
          );
        provide(VUE_QUERY_CLIENT, queryClient);
      },
      template: '<story />',
    }),
  ],
  render: () => ({
    components: { TaskBlockMark, TaskBlockHoverCard },
    setup: () => ({
      rows: ROWS,
      statuses: STATUSES,
      container: ref<HTMLElement | null>(null),
      onEdit,
      onEditBlocking,
    }),
    template: `
      <div ref="container" class="flex w-96 flex-col gap-2 p-4">
        <div v-for="row in rows" :key="row.taskId" class="flex items-center gap-2" :data-case="row.name">
          <span class="w-24 text-xs text-muted-foreground">{{ row.name }}</span>
          <TaskBlockMark
            :task-id="row.taskId"
            :seq-id="row.seqId"
            project-key="ENG"
            :blockers="row.blockers"
            :blocking-count="row.blockingCount"
            @edit="onEdit"
          />
        </div>
        <TaskBlockHoverCard
          :container="container"
          tenant-id="tenant-1"
          project-id="project-1"
          project-key="ENG"
          tenant-display-id="acme"
          :statuses="statuses"
          @edit-blocking="onEditBlocking"
        />
      </div>`,
  }),
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

/** 1 件待ち・複数件待ち・止めている・両方 */
export const Default: Story = {
  play: async ({ canvasElement }) => {
    const text = (name: string) =>
      canvasElement.querySelector(`[data-case="${name}"]`)!.textContent;
    await expect(text('1 件待ち')).toContain('ENG-52 待ち');
    await expect(text('複数件待ち')).toContain('ENG-52 ほか 7 件待ち');
    await expect(text('止めている')).toContain('5 件を止めている');
    await expect(
      canvasElement.querySelectorAll('[data-case="両方"] [data-task-block-mark]'),
    ).toHaveLength(2);
  },
};

/**
 * 待っている側のホバーカード。完了の相手を除いた 12 件をカードの中でスクロールして出し、
 * 末尾の「ブロック関係を編集」はスクロールの外に残る
 */
export const HoverCardScroll: Story = {
  play: async ({ canvasElement }) => {
    onEditBlocking.mockClear();
    const mark = canvasElement.querySelector<HTMLElement>(
      '[data-case="複数件待ち"] [data-task-block-mark]',
    )!;
    await userEvent.hover(mark);
    const card = await waitFor(
      () => {
        const el = document.querySelector<HTMLElement>('[data-task-block-card]');
        if (!el || el.getBoundingClientRect().height === 0) throw new Error('カードが出ていない');
        return el;
      },
      { timeout: 3000 },
    );
    const list = card.querySelector<HTMLElement>('[data-task-block-card-list]')!;
    await expect(list.querySelectorAll('button')).toHaveLength(12);
    await expect(list.scrollHeight).toBeGreaterThan(list.clientHeight);
    await expect(card.textContent).not.toContain('ENG-90');
    const edit = card.querySelector<HTMLElement>('[data-task-block-edit]')!;
    await expect(edit.getBoundingClientRect().top).toBeGreaterThanOrEqual(
      list.getBoundingClientRect().bottom - 0.5,
    );
    await userEvent.click(edit);
    await expect(onEditBlocking).toHaveBeenCalledWith(2);
  },
};
