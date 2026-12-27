import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';

import TaskComments from '@/components/tasks/TaskComments.vue';
import type { CommentThread } from '@/composables/useTaskComments';
import type { ActivityItem } from '@/lib/task-activity';

/**
 * タスク詳細の右列（幅 304px）の実ブラウザでの挙動。高さを固定して、スクロールの
 * 位置を確かめる（単体テストの DOM にはレイアウトが無い）。
 */
const yupix = { id: 'user-1', name: 'yupix' };
const tanaka = { id: 'user-2', name: '田中' };

function status(id: string, created_at: string, to: string): ActivityItem {
  return {
    id,
    created_at,
    event_type: 'status_changed',
    payload: { from: 'Todo', to },
    user: yupix,
  } as ActivityItem;
}

function comment(id: string, created_at: string, body: string): CommentThread {
  return {
    id,
    body,
    is_deleted: false,
    created_at,
    updated_at: created_at,
    user: tanaka,
    replies: [],
    reactions: [],
  } as CommentThread;
}

const meta = {
  title: 'Tasks/TaskActivityColumn',
  component: TaskComments,
  render: (args) => ({
    components: { TaskComments },
    setup: () => ({ args }),
    template: `
      <div class="flex h-[640px] w-[304px] flex-col border-l px-4">
        <TaskComments v-bind="args" />
      </div>
    `,
  }),
  args: {
    threads: [],
    onSubmit: async () => true,
    onUpdate: async () => true,
    onDelete: async () => true,
  },
} satisfies Meta<typeof TaskComments>;

export default meta;
type Story = StoryObj<typeof meta>;

/** 束ねられないよう 1 時間ずつ離す。index が小さいほど新しい（API の順） */
const longHistory = Array.from({ length: 40 }, (_, index) =>
  status(
    `long-${index}`,
    new Date(Date.UTC(2026, 5, 20, 12) - index * 3_600_000).toISOString(),
    `状態 ${40 - index}`,
  ),
);

export const LongHistory: Story = {
  name: '長い履歴でも先頭に届く',
  args: {
    activities: longHistory,
    threads: [comment('c-1', '2026-06-20T06:30:00Z', '途中のコメントです')],
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('状態 40')).resolves.toBeInTheDocument();
    const feed = canvasElement.querySelector('[data-activity-feed]') as HTMLElement;
    await expect(feed.scrollHeight).toBeGreaterThan(feed.clientHeight);

    // 開いた時は最新（下端）にいる
    await waitFor(() =>
      expect(feed.scrollHeight - feed.scrollTop - feed.clientHeight).toBeLessThan(2),
    );

    // 上端までスクロールすると、最も古い行が枠の中に入る
    feed.scrollTop = 0;
    const oldest = canvas.getByText('状態 1').getBoundingClientRect();
    const box = feed.getBoundingClientRect();
    await expect(oldest.top).toBeGreaterThanOrEqual(box.top);
    await expect(oldest.bottom).toBeLessThanOrEqual(box.bottom);
  },
};

export const ShortHistory: Story = {
  name: '少ないときは入力欄の側へ寄せる',
  args: {
    activities: [status('h1', '2026-06-20T01:00:00Z', 'Done')],
    threads: [comment('c-1', '2026-06-20T02:00:00Z', 'コメントです')],
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('コメントです')).resolves.toBeInTheDocument();
    const feed = canvasElement.querySelector('[data-activity-feed]') as HTMLElement;
    const last = canvasElement.querySelector('[data-task-comment]') as HTMLElement;
    await expect(feed.scrollHeight).toBe(feed.clientHeight);
    await expect(
      feed.getBoundingClientRect().bottom - last.getBoundingClientRect().bottom,
    ).toBeLessThan(16);
  },
};

export const SubmitFailures: Story = {
  name: '投稿と返信の失敗を入力欄の下に出す',
  args: {
    threads: [comment('c-1', '2026-06-20T02:00:00Z', 'コメントです')],
    submitError: 'コメントを投稿できませんでした（forbidden）',
    replyErrors: { 'c-1': '返信を投稿できませんでした（thread deleted）' },
    onDismissSubmitError: () => {},
    onDismissReplyError: () => {},
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const alerts = await canvas.findAllByRole('alert');
    await expect(alerts).toHaveLength(2);
    // 304px の列からはみ出さず、文言も潰れない
    const form = canvasElement.querySelector('form') as HTMLElement;
    await expect(form.scrollWidth).toBeLessThanOrEqual(form.clientWidth);
    for (const alert of alerts) await expect(alert.clientWidth).toBeGreaterThan(80);

    await userEvent.click(canvas.getByRole('button', { name: 'スレッドを開く' }));
    await expect(canvas.findByText('田中 のスレッド')).resolves.toBeInTheDocument();
    await expect(canvas.getByRole('alert')).toHaveTextContent('返信を投稿できませんでした');
    await userEvent.click(canvas.getByRole('button', { name: 'コメント一覧へ戻る' }));
    await expect(canvas.findAllByRole('alert')).resolves.toHaveLength(2);
  },
};

const operationFailure = {
  updating: false,
  deleting: false,
  visibilityPending: false,
  updateError: null,
  deleteError: null,
  visibilityError: null,
};

export const EditDeleteFailures: Story = {
  name: '編集と削除の失敗をコメントの中に出し、返信の分は入力欄の下にも出す',
  args: {
    threads: [
      {
        ...comment('c-1', '2026-06-20T02:00:00Z', 'コメントです'),
        replies: [
          {
            id: 'r-1',
            body: '返信です',
            is_deleted: false,
            created_at: '2026-06-20T03:00:00Z',
            updated_at: '2026-06-20T03:00:00Z',
            user: yupix,
            reactions: [],
          },
        ],
      },
    ],
    commentOperations: {
      'c-1': {
        ...operationFailure,
        updateError: 'コメントを更新できませんでした（forbidden）',
      },
      'r-1': {
        ...operationFailure,
        deleteError: 'コメントを削除できるのは、投稿者とテナントのオーナー・Admin だけです。',
      },
    },
    onClearUpdateError: () => {},
    onClearDeleteError: () => {},
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    // コメントの中の 1 件と、入力欄の下の返信の 1 件。既定の書体のまま測る
    const alerts = await canvas.findAllByRole('alert');
    await expect(alerts).toHaveLength(2);
    await expect(
      canvas.getByRole('button', { name: 'コメントの更新の失敗を閉じる' }),
    ).toBeInTheDocument();
    const feed = canvasElement.querySelector('[data-activity-feed]') as HTMLElement;
    const form = canvasElement.querySelector('form') as HTMLElement;
    // 304px の列からはみ出さず、文言も潰れない
    await expect(feed.scrollWidth).toBeLessThanOrEqual(feed.clientWidth);
    await expect(form.scrollWidth).toBeLessThanOrEqual(form.clientWidth);
    for (const alert of alerts) await expect(alert.clientWidth).toBeGreaterThan(80);

    await userEvent.click(canvas.getByRole('button', { name: 'スレッドを開く' }));
    await expect(canvas.findByText('田中 のスレッド')).resolves.toBeInTheDocument();
    // スレッドの中では、親と返信のそれぞれの中に出る
    await expect(canvas.findAllByRole('alert')).resolves.toHaveLength(2);
    await expect(
      canvas.getByRole('button', { name: 'コメントの削除の失敗を閉じる' }),
    ).toBeInTheDocument();
  },
};

/**
 * コメントと履歴でアバターの大きさ（20px）と本文までの間をそろえ、本文の開始位置を 1 本にする。
 * 既定の書体のまま測る。
 */
export const AlignedAvatars: Story = {
  name: 'コメントと履歴のアバターと本文の開始位置がそろう',
  args: {
    activities: [status('activity-1', '2026-10-22T03:00:00Z', 'In Progress')],
    threads: [comment('comment-1', '2026-10-22T04:00:00Z', '確認しました。')],
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByText('確認しました。');
    const history = canvasElement.querySelector<HTMLElement>('[data-activity-history]')!;
    const commentEl = canvasElement.querySelector<HTMLElement>('[data-task-comment]')!;
    const avatarOf = (root: HTMLElement) => root.querySelector<HTMLElement>(':scope > span')!;
    const historyAvatar = avatarOf(history).getBoundingClientRect();
    const commentAvatar = avatarOf(commentEl).getBoundingClientRect();
    // アバターの幅は 24px で、左端も同じ
    await expect(historyAvatar.width).toBe(24);
    await expect(commentAvatar.width).toBe(24);
    await expect(commentAvatar.left).toBe(historyAvatar.left);
    // 本文（アバターの隣の箱）の開始位置がそろう
    const bodyLeft = (root: HTMLElement) =>
      avatarOf(root).nextElementSibling!.getBoundingClientRect().left;
    await expect(bodyLeft(commentEl)).toBe(bodyLeft(history));
  },
};

export const WorstCase: Story = {
  name: '長い文字列でも列からはみ出さない',
  args: {
    lookups: {
      statuses: [{ name: 'AwaitingAccessibilityVerification', color: '#594867' }],
      members: [{ id: 'u1', username: 'bartholomew.fitzgerald-northwind-industries' }],
      labels: [{ id: 'l1', name: 'needs-design-review-before-release', color: '#e11d48' }],
    },
    activities: [
      {
        id: 'p1',
        created_at: '2026-06-20T01:05:00Z',
        event_type: 'forge_pull_request_linked',
        payload: {
          number: 123456,
          title:
            'fix(frontend): サインインと新規登録の空の紺色の面を消して、カードの幅をパスワード再設定と揃える',
          html_url: 'https://example.com/pr',
        },
        user: { id: 'u2', name: 'Aleksandra Wiśniewska-Kowalczyk' },
      },
      {
        id: 'l1',
        created_at: '2026-06-20T01:04:00Z',
        event_type: 'label_added',
        payload: { label_id: 'l1', name: 'needs-design-review-before-release' },
        user: { id: 'u2', name: 'Aleksandra Wiśniewska-Kowalczyk' },
      },
      {
        id: 'a1',
        created_at: '2026-06-20T01:03:00Z',
        event_type: 'assignee_added',
        payload: { user_id: 'u1' },
        user: { id: 'u2', name: 'Aleksandra Wiśniewska-Kowalczyk' },
      },
      {
        id: 's1',
        created_at: '2026-06-20T01:02:00Z',
        event_type: 'status_changed',
        payload: {
          from: 'AwaitingAccessibilityVerification',
          to: 'AwaitingAccessibilityVerification',
        },
        user: { id: 'u2', name: 'Aleksandra Wiśniewska-Kowalczyk' },
      },
    ] as ActivityItem[],
    threads: [
      comment(
        'c-1',
        '2026-06-20T02:00:00Z',
        'bartholomew.fitzgerald@northwind-industries-holdings.example.com へ送ります',
      ),
    ],
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText(/needs-design-review/)).resolves.toBeInTheDocument();
    const feed = canvasElement.querySelector('[data-activity-feed]') as HTMLElement;
    await expect(feed.scrollWidth).toBeLessThanOrEqual(feed.clientWidth);
  },
};
