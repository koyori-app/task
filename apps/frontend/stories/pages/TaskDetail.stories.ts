import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, screen, userEvent, waitFor, within } from 'storybook/test';
import { provide, ref } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import { createPinia, setActivePinia } from 'pinia';
import TaskDetailPage from '@/pages/@tenant/projects/@projectKey/tasks/@taskId/+Page.vue';
import { KFM_STORY_INPUTS } from '@/lib/kfm-story-fixtures/inputs';
import kfmChecklistHtml from '@/lib/kfm-story-fixtures/rendered/gfm-task-list.html?raw';
import kfmDescriptionHtml from '@/lib/kfm-story-fixtures/rendered/task-detail-description.html?raw';
import TaskDetailOverlay from '@/components/tasks/TaskDetailOverlay.vue';
import { useOperationStates } from '@/composables/useOperationStates';
import { forgeOperationScope } from '@/composables/useTaskForge';
import type { MentionTable } from '@/lib/comment-mention';
import { applyReaction, type ReactionSummary, type ReactionUser } from '@/lib/reactions';

const PAGE_CONTEXT_KEY = 'vike-vue:usePageContext';
// vike-vue の useData は inject('vike-vue:useData') の素通し。+data.ts の戻り値と
// 同形のオブジェクトを provide すると +Page.vue の SSR データ枝 (KFM 表示) が通る。
const DATA_KEY = 'vike-vue:useData';

const mockContext = {
  urlPathname: '/tenant-123/projects/ENG/tasks/ENG-1',
  routeParams: { tenant: 'tenant-123', projectKey: 'ENG', taskId: 'ENG-1' },
};

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';

/** 見ている人のテナントでの関わり方。他人のコメント・添付の操作を出すかが変わる */
type Viewer = 'Owner' | 'Admin' | 'Member';

const sampleTenants = (displayId: string, viewer: Viewer = 'Member') => [
  {
    id: TENANT_UUID,
    display_id: displayId,
    name: 'テストテナント',
    description: '',
    icon_url: '',
    owner_id: '00000000-0000-0000-0000-000000000002',
    require_2fa: false,
    membership: viewer === 'Owner' ? 'Owner' : 'Member',
    member_role: viewer === 'Owner' ? null : viewer,
  },
];

const isListTenantsUrl = (url: string) => {
  try {
    const pathname = new URL(url, 'http://localhost').pathname;
    return /\/v1\/tenants\/?$/.test(pathname);
  } catch {
    return /\/v1\/tenants\/?(?:\?|$)/.test(url) && !/\/v1\/tenants\/[^/?]/.test(url);
  }
};

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

const mockUsers = {
  alpha: {
    id: '11111111-1111-4111-8111-111111111101',
    username: '田中太郎',
    avatar_url: null,
  },
  beta: {
    id: '11111111-1111-4111-8111-111111111102',
    username: '佐藤花子',
    avatar_url: null,
  },
} as const;

const sampleProjects = [
  {
    id: 'proj-eng',
    key: 'ENG',
    name: 'エンジニアリング',
    description: '',
    tenant_id: 'tenant-123',
    is_personal: false,
  },
];

const sampleStatuses = [
  {
    id: 's-backlog',
    name: 'Backlog',
    color: '#94a3b8',
    position: 0,
    is_default: true,
    is_done_state: false,
    is_default_done: false,
    category: 'todo',
    project_id: 'proj-eng',
    created_at: '2026-01-01T00:00:00Z',
  },
  {
    id: 's-progress',
    name: 'In Progress',
    color: '#3b82f6',
    position: 1,
    is_default: false,
    is_done_state: false,
    is_default_done: false,
    category: 'todo',
    project_id: 'proj-eng',
    created_at: '2026-01-01T00:00:00Z',
  },
  {
    id: 's-done',
    name: 'Done',
    color: '#22c55e',
    position: 2,
    is_default: false,
    is_done_state: true,
    is_default_done: true,
    category: 'done',
    project_id: 'proj-eng',
    created_at: '2026-01-01T00:00:00Z',
  },
];

const sampleTaskTypes = [
  { id: 'type-task', project_id: 'proj-eng', name: 'タスク', color: '#64748b', position: 0 },
  { id: 'type-bug', project_id: 'proj-eng', name: 'バグ', color: '#ef4444', position: 1 },
  { id: 'type-feature', project_id: 'proj-eng', name: '機能', color: '#3b82f6', position: 2 },
];

const sampleTaskDetail = {
  id: 'task-1',
  seq_id: 1,
  title: 'OAuth 対応を実装する',
  description: 'OIDC フローとセッション管理を実装する。' as string | null,
  priority: 'High' as const,
  status_id: 's-progress',
  project_id: 'proj-eng',
  parent_task_id: null as string | null,
  soft_deadline: '2026-07-02T00:00:00Z' as string | null,
  hard_deadline: null as string | null,
  is_archived: false,
  progress_pct: 30,
  created_at: '2026-06-01T00:00:00Z',
  updated_at: '2026-06-15T00:00:00Z',
  created_by: mockUsers.alpha,
  require_all_assignees_done: false as boolean,
  assignees: [
    { role: 'assignee', user: mockUsers.alpha },
    { role: 'assignee', user: mockUsers.beta },
  ] as {
    role: string;
    user: (typeof mockUsers)[keyof typeof mockUsers];
    completed_at?: string | null;
  }[],
  labels: [
    {
      id: 'label-bug',
      name: 'bug',
      description: '',
      color: '#e11d48',
      icon_url: null,
      project_id: 'proj-eng',
    },
  ],
  custom_field_values: [],
  reactions: [] as ReactionSummary[],
  /** 種別は任意。既定は未設定（引き金は「未設定」） */
  task_type: null as (typeof sampleTaskTypes)[number] | null,
};

const sampleSubtask = {
  ...sampleTaskDetail,
  id: 'task-2',
  seq_id: 2,
  title: 'PKCE の検証を追加する',
  description: null,
  parent_task_id: sampleTaskDetail.id,
  assignees: [],
  labels: [],
  custom_field_values: [],
};

const sampleLabels = [
  ...sampleTaskDetail.labels,
  {
    id: 'label-feature',
    name: 'feature',
    description: '',
    color: '#3b82f6',
    icon_url: null,
    project_id: 'proj-eng',
  },
];

type MockComment = {
  id: string;
  body: string | null;
  is_deleted: boolean;
  created_at: string;
  updated_at: string;
  user: { id: string; name: string };
  reactions?: ReactionSummary[];
  replies: Omit<MockComment, 'replies'>[];
};

const sampleComments: MockComment[] = [
  {
    id: 'comment-1',
    body: '最初のコメントです。\n改行も保たれます。',
    is_deleted: false,
    created_at: '2026-06-10T00:00:00Z',
    updated_at: '2026-06-10T00:00:00Z',
    user: { id: mockUsers.alpha.id, name: mockUsers.alpha.username },
    replies: [
      {
        id: 'comment-1-reply-1',
        body: 'スレッドへの返信です。',
        is_deleted: false,
        created_at: '2026-06-11T00:00:00Z',
        updated_at: '2026-06-11T00:00:00Z',
        user: { id: mockUsers.beta.id, name: mockUsers.beta.username },
      },
    ],
  },
];

type MockOptions = {
  /** 既定は Member（他人のコメントの削除・他人が付けた添付の解除は出ない） */
  viewer?: Viewer;
  task?: typeof sampleTaskDetail | null;
  /** 最初に付いている種別。`task` と違い GET で固定せず、PUT の結果を返す */
  taskType?: (typeof sampleTaskTypes)[number] | null;
  rejectAll?: boolean;
  rejectTenantsList?: boolean;
  rejectPut?: number;
  rejectDelete?: number;
  deleteResponse?: Promise<Response>;
  hang?: boolean;
  onPut?: (body: unknown) => void;
  onDelete?: () => void;
  comments?: MockComment[];
  /** `GET /tasks/{id}/activities` の応答。新しい順に渡す */
  activities?: Record<string, unknown>[];
  /** コメント一覧 API が本文の印を解くために返す表 */
  commentMentions?: MentionTable;
  /** コメント一覧 GET だけを 500 で落とす（ページ本体は生かす） */
  rejectCommentsList?: boolean;
  /** コメント投稿 POST を { message } 付きで拒否する */
  rejectCommentPost?: { status: number; message: string };
  /** コメントを投稿した後の、コメント一覧と履歴の GET に応答しない（取り直しが止まった状態） */
  stallRefetchAfterCommentPost?: boolean;
  attachments?: {
    id: string;
    drive_file_id: string;
    name: string;
    mime_type: string;
    size: number;
    url: string;
    created_at: string;
    /** 添付した人。解除を出すかの判定に使う */
    created_by?: string;
  }[];
  /** `GET /tasks/{id}/relations` の blocked_by / blocks */
  relations?: { blocked_by?: unknown[]; blocks?: unknown[] };
  /** `GET /tasks/similar` の候補 */
  similar?: unknown[];
  /** タスク本体のリアクション */
  taskReactions?: ReactionSummary[];
  /** リアクションの PUT / DELETE を { message } 付きで拒否する */
  rejectReaction?: { status: number; message: string };
  /** リアクションの PUT / DELETE の URL を受け取る */
  onReaction?: (request: { method: string; url: string }) => void;
  /** `GET /tasks/{id}/forge` の応答。省略時は空 */
  forge?: Record<string, unknown>;
};

function applyPutBody(
  task: typeof sampleTaskDetail,
  body: Record<string, unknown>,
): typeof sampleTaskDetail {
  const next = { ...task };

  if (body.clear_description) next.description = null;
  else if (typeof body.description === 'string') next.description = body.description;

  if (body.clear_soft_deadline) next.soft_deadline = null;
  else if (typeof body.soft_deadline === 'string') next.soft_deadline = body.soft_deadline;

  if (body.clear_hard_deadline) next.hard_deadline = null;
  else if (typeof body.hard_deadline === 'string') next.hard_deadline = body.hard_deadline;

  if (typeof body.progress_pct === 'number') next.progress_pct = body.progress_pct;
  if (typeof body.title === 'string') next.title = body.title;
  if (typeof body.status_id === 'string') next.status_id = body.status_id;
  if (typeof body.require_all_assignees_done === 'boolean') {
    next.require_all_assignees_done = body.require_all_assignees_done;
    if (!body.require_all_assignees_done) {
      next.assignees = next.assignees.map((a) => ({ ...a, completed_at: null }));
    }
  }

  if (body.clear_task_type_id) next.task_type = null;
  else if (typeof body.task_type_id === 'string') {
    next.task_type = sampleTaskTypes.find((type) => type.id === body.task_type_id) ?? null;
  }

  if (Array.isArray(body.label_ids)) {
    next.labels = sampleLabels.filter((label) => (body.label_ids as string[]).includes(label.id));
  }

  return next;
}

/** サムネイル用の 1x1 の PNG */
const THUMBNAIL_PNG_BASE64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==';

let mutableTaskDetail = { ...sampleTaskDetail };
let mutableComments: MockComment[] = [];
/** 投稿された本文（POST の順）。モックが本文を読むので、Request からは読み直せない */
let postedCommentBodies: string[] = [];

function createMockFetch(overrides: MockOptions = {}) {
  mutableTaskDetail = { ...(overrides.task ?? sampleTaskDetail) };
  if (overrides.taskReactions) mutableTaskDetail.reactions = overrides.taskReactions;
  if (overrides.taskType !== undefined) mutableTaskDetail.task_type = overrides.taskType;
  mutableComments = (overrides.comments ?? []).map((thread) => ({
    ...thread,
    replies: thread.replies.map((reply) => ({ ...reply })),
  }));
  const original = globalThis.fetch;
  let commentPosted = false;
  postedCommentBodies = [];
  const stalled = () => !!overrides.stallRefetchAfterCommentPost && commentPosted;
  globalThis.fetch = fn().mockImplementation(async (req: Request) => {
    const url = typeof req === 'string' ? req : req?.url;
    // KFM の遅延 chunk 読み込みなど、API mock の対象でない呼び出しは元の fetch へ渡す。
    if (!url) return original(req);
    // ログイン中ユーザーは alpha。コメントの編集ボタンの出し分け（投稿者本人のみ）が
    // ストーリーでも実挙動どおりになる
    if (url.includes('/v1/auth/me')) {
      return jsonResponse({
        id: mockUsers.alpha.id,
        username: mockUsers.alpha.username,
        email: 'alpha@example.com',
        email_verified: true,
        avatar_url: null,
        bio: null,
        is_admin: false,
        is_suspended: false,
        totp_enabled: false,
      });
    }
    if (isListTenantsUrl(url)) {
      if (overrides.rejectTenantsList) {
        return jsonResponse({ message: 'server error' }, 500);
      }
      return jsonResponse(sampleTenants(mockContext.routeParams.tenant, overrides.viewer));
    }
    if (overrides.rejectAll) throw new TypeError('Failed to fetch');
    if (overrides.hang) return new Promise(() => {});

    const method = typeof req === 'string' ? 'GET' : req.method;
    if (url.includes('/statuses')) {
      return jsonResponse(sampleStatuses);
    }
    if (url.includes('/labels')) {
      return jsonResponse(sampleLabels);
    }
    if (url.includes('/task-types')) {
      return jsonResponse(sampleTaskTypes);
    }
    // 担当者候補はメンバー一覧とは別の口（管理者でなくても読める）
    if (url.includes('/assignable-users')) {
      return jsonResponse([mockUsers.alpha, mockUsers.beta]);
    }
    if (url.includes('/activities')) {
      if (stalled()) return new Promise(() => {});
      const activities = overrides.activities ?? [];
      return jsonResponse({ activities, total: activities.length, next_cursor: null });
    }
    if (method === 'GET' && url.includes('/relations')) {
      return jsonResponse({
        parent: mutableTaskDetail.parent_task_id ? sampleTaskDetail : null,
        subtasks: mutableTaskDetail.id === sampleTaskDetail.id ? [sampleSubtask] : [],
        blocks: overrides.relations?.blocks ?? [],
        blocked_by: overrides.relations?.blocked_by ?? [],
      });
    }
    if (method === 'GET' && url.includes('/tasks/similar')) {
      return jsonResponse({ tasks: overrides.similar ?? [] });
    }
    // 添付の中身。画像のタイルのサムネイルに使う（1x1 の PNG）
    if (
      method === 'GET' &&
      /\/drive\/files\/[^/]+\/content$/.test(new URL(url, 'http://x').pathname)
    ) {
      return new Response(
        Uint8Array.from(atob(THUMBNAIL_PNG_BASE64), (char) => char.charCodeAt(0)),
        { headers: { 'Content-Type': 'image/png' } },
      );
    }
    if (method === 'GET' && url.includes('/forge')) {
      return jsonResponse({ pull_requests: [], commits: [], branches: [], ...overrides.forge });
    }
    if (method === 'GET' && url.includes('/attachments')) {
      return jsonResponse({ attachments: overrides.attachments ?? [] });
    }
    // コメントのリアクションも含むので /comments と /tasks/ の分岐より先に受ける
    const reactionMatch = new URL(url, 'http://localhost').pathname.match(
      /\/tasks\/[^/]+(?:\/comments\/([^/]+))?\/reactions\/([^/]+)(\/users)?$/,
    );
    if (reactionMatch) {
      const [, cid, encodedEmoji, users] = reactionMatch;
      const emoji = decodeURIComponent(encodedEmoji!);
      const comment = mutableComments
        .flatMap((thread) => [thread, ...thread.replies])
        .find((item) => item.id === cid);
      const current = (cid ? comment?.reactions : mutableTaskDetail.reactions) ?? [];
      const summary = current.find((reaction) => reaction.emoji === emoji);
      if (users) {
        return jsonResponse({
          emoji,
          count: summary?.count ?? 0,
          users: Array.from({ length: summary?.count ?? 0 }, (_, index): ReactionUser => {
            return { id: `reaction-user-${index}`, name: `メンバー ${index}`, avatar_url: null };
          }),
        });
      }
      overrides.onReaction?.({ method, url });
      if (overrides.rejectReaction) {
        return jsonResponse(
          { message: overrides.rejectReaction.message },
          overrides.rejectReaction.status,
        );
      }
      const next = applyReaction(current, emoji, method === 'PUT', {
        id: mockUsers.alpha.id,
        name: mockUsers.alpha.username,
        avatar_url: null,
      });
      if (cid && comment) comment.reactions = next;
      else mutableTaskDetail.reactions = next;
      return jsonResponse(
        next.find((reaction) => reaction.emoji === emoji) ?? {
          emoji,
          count: 0,
          reacted: false,
          users: [],
        },
      );
    }
    // /tasks/{id}/comments は /tasks/ の分岐より先に受ける
    if (url.includes('/comments')) {
      if (method === 'GET') {
        if (overrides.rejectCommentsList) {
          return jsonResponse({ message: 'server error' }, 500);
        }
        if (stalled()) return new Promise(() => {});
        return jsonResponse({
          comments: mutableComments.map((thread) => ({
            ...thread,
            reactions: thread.reactions ?? [],
            replies: thread.replies.map((reply) => ({
              ...reply,
              reactions: reply.reactions ?? [],
            })),
          })),
          mentions: overrides.commentMentions ?? {},
        });
      }
      if (method === 'POST') {
        if (overrides.rejectCommentPost) {
          return jsonResponse(
            { message: overrides.rejectCommentPost.message },
            overrides.rejectCommentPost.status,
          );
        }
        const body = (await req.json()) as { body: string; parent_comment_id?: string | null };
        commentPosted = true;
        postedCommentBodies.push(body.body);
        const posted = {
          id: `comment-new-${mutableComments.length + 1}`,
          body: body.body,
          is_deleted: false,
          created_at: '2026-06-15T00:00:00Z',
          updated_at: '2026-06-15T00:00:00Z',
          user: { id: mockUsers.alpha.id, name: mockUsers.alpha.username },
        };
        if (body.parent_comment_id) {
          const parent = mutableComments.find((thread) => thread.id === body.parent_comment_id);
          parent?.replies.push(posted);
        } else {
          mutableComments.push({ ...posted, replies: [] });
        }
        return jsonResponse(
          {
            id: posted.id,
            task_id: mutableTaskDetail.id,
            user_id: posted.user.id,
            body: posted.body,
            parent_comment_id: body.parent_comment_id ?? null,
            created_at: posted.created_at,
            updated_at: posted.updated_at,
          },
          201,
        );
      }
      if (method === 'PUT' || method === 'DELETE') {
        const cid = new URL(url, 'http://localhost').pathname.split('/').pop()!;
        for (const thread of mutableComments) {
          for (const comment of [thread, ...thread.replies]) {
            if (comment.id !== cid) continue;
            if (method === 'PUT') {
              const body = (await req.json()) as { body: string };
              comment.body = body.body;
              comment.updated_at = '2026-06-16T00:00:00Z';
              return jsonResponse({
                id: comment.id,
                task_id: mutableTaskDetail.id,
                user_id: comment.user.id,
                body: comment.body,
                parent_comment_id: comment.id === thread.id ? null : thread.id,
                created_at: comment.created_at,
                updated_at: comment.updated_at,
              });
            }
            comment.is_deleted = true;
            comment.body = null;
            return new Response(null, { status: 204 });
          }
        }
        return jsonResponse({ message: 'not-found' }, 404);
      }
    }
    // 担当者ごとの完了。全員がそろったら backend と同じく既定の完了ステータスへ移す
    const assigneeCompletion = new URL(url, 'http://localhost').pathname.match(
      /\/assignees\/([^/]+)\/(complete|reopen)$/,
    );
    if (method === 'POST' && assigneeCompletion) {
      const [, userId, action] = assigneeCompletion;
      mutableTaskDetail = {
        ...mutableTaskDetail,
        assignees: mutableTaskDetail.assignees.map((a) =>
          a.user.id === userId
            ? { ...a, completed_at: action === 'complete' ? '2026-06-16T00:00:00Z' : null }
            : a,
        ),
      };
      if (action === 'complete' && mutableTaskDetail.assignees.every((a) => a.completed_at)) {
        mutableTaskDetail = { ...mutableTaskDetail, status_id: 's-done' };
      }
      return jsonResponse(mutableTaskDetail);
    }
    if (method === 'PUT' && url.includes('/tasks/')) {
      if (overrides.rejectPut) {
        return jsonResponse({ message: 'update failed' }, overrides.rejectPut);
      }
      const body = (await req.json()) as Record<string, unknown>;
      overrides.onPut?.(body);
      mutableTaskDetail = applyPutBody(mutableTaskDetail, body);
      return jsonResponse(mutableTaskDetail);
    }
    if (method === 'DELETE' && url.includes('/tasks/')) {
      if (overrides.deleteResponse) return overrides.deleteResponse;
      if (overrides.rejectDelete) {
        return jsonResponse({ message: 'delete failed' }, overrides.rejectDelete);
      }
      overrides.onDelete?.();
      return new Response(null, { status: 204 });
    }
    if (url.includes('/tasks/')) {
      if (overrides.task === null) {
        return jsonResponse({ message: 'not-found' }, 404);
      }
      return jsonResponse(overrides.task ?? mutableTaskDetail);
    }
    // tasks 一覧はこのストーリーでは未使用。projects の分岐に吸われないようここで受ける
    if (url.includes('/tasks')) {
      return jsonResponse({});
    }
    // 残ったプロジェクト系だけを最後に受ける
    if (url.includes('/v1/tenants/') && url.includes('/projects')) {
      return jsonResponse(sampleProjects);
    }
    return jsonResponse({});
  });
  return () => {
    globalThis.fetch = original;
  };
}

function mockFetch() {
  return createMockFetch();
}

function storyDecorator(
  context: { urlPathname: string; routeParams: Record<string, string> } = mockContext,
  pageData?: { descriptionHtml: string | null; descriptionSource: string | null },
) {
  return () => ({
    setup() {
      // 札のプロフィールのカードが、閲覧者の関わり方をテナントのストア（Pinia）から引く
      setActivePinia(createPinia());
      const queryClient = new QueryClient({
        defaultOptions: {
          queries: { retry: false, gcTime: 0, staleTime: 0 },
          mutations: { retry: false },
        },
      });
      provide(VUE_QUERY_CLIENT, queryClient);
      provide(PAGE_CONTEXT_KEY, context);
      if (pageData) provide(DATA_KEY, pageData);
    },
    template: '<story />',
  });
}

async function openDeleteDialogFromKebabMenu(
  canvas: ReturnType<typeof within>,
  user: ReturnType<typeof userEvent.setup>,
) {
  await user.click(canvas.getByRole('button', { name: 'タスク操作' }));
  const menu = within(document.body);
  await user.click(await menu.findByRole('menuitem', { name: '削除' }));
}

const meta = {
  title: 'Pages/TaskDetail',
  component: TaskDetailPage,
  tags: ['autodocs'],
  parameters: {
    layout: 'padded',
    docs: {
      description: {
        component:
          'タスク詳細ハブ（増分2）。GET 表示・ステータス/フィールドのインライン編集・ソフト削除・loading/404/error を fetch モックで検証。',
      },
    },
  },
  decorators: [storyDecorator()],
} satisfies Meta<typeof TaskDetailPage>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  name: '詳細表示',
  beforeEach: mockFetch,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();
    await expect(canvas.findByText('ENG-1')).resolves.toBeInTheDocument();
    // 種別が無いタスクの引き金は「未設定」（以前の固定の「タスク」ではない）
    await expect(canvas.findByRole('button', { name: '種別' })).resolves.toHaveTextContent(
      '未設定',
    );
    await expect(
      canvas.findByText('OIDC フローとセッション管理を実装する。'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.findByText('PKCE の検証を追加する')).resolves.toBeInTheDocument();
    // 担当者はアバター（頭文字）と、その横のプロフィールへの名前リンクで表示する。
    // 頭文字は koyori の Avatar が決める（区切りの無い名は先頭の 1 文字。田中太郎 → 田）
    const assigneeLinks = await waitFor(() => {
      const found = canvasElement.querySelector<HTMLElement>('[data-assignee-profile-links]');
      if (!found) throw new Error('担当者のリンクがまだ無い');
      return found;
    });
    // 選び直しの一覧の行にも同じ頭文字が出るので、一つ以上あることを見る
    await expect(within(assigneeLinks.parentElement!).getAllByText('田')).not.toHaveLength(0);
    await expect(within(assigneeLinks).getByRole('link', { name: '田中太郎' })).toBeInTheDocument();

    const user = userEvent.setup();
    await user.click(await canvas.findByRole('button', { name: 'サブタスクを追加' }));
    const input = await canvas.findByRole('textbox', { name: 'サブタスク名' });
    await user.type(input, 'リダイレクト検証{Enter}');
    // 入力欄が空になるのは POST（モック）の完了後。即時に見ると先に走って落ちる
    await waitFor(() => expect(input).toHaveValue(''));
  },
};

export const WithAttachments: Story = {
  name: '添付ファイルあり',
  beforeEach: () =>
    createMockFetch({
      attachments: [
        {
          id: 'attachment-1',
          drive_file_id: 'file-1',
          name: '仕様書.pdf',
          mime_type: 'application/pdf',
          size: 131072,
          url: '/v1/drive/files/file-1/content',
          created_at: '2026-10-01T00:00:00Z',
          created_by: mockUsers.alpha.id,
        },
        {
          id: 'attachment-2',
          drive_file_id: 'file-2',
          name: '画面案.png',
          mime_type: 'image/png',
          size: 46080,
          url: '/v1/drive/files/file-2/content',
          created_at: '2026-10-01T00:00:00Z',
          created_by: mockUsers.beta.id,
        },
      ],
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('仕様書.pdf')).resolves.toBeInTheDocument();
    // 「添付ファイル」の節は無い。入口は説明の見出しの 📎（✏ の左）
    await expect(canvas.queryByRole('heading', { name: '添付ファイル' })).toBeNull();
    const attach = canvas.getByRole('button', { name: 'ファイルを添付' });
    const heading = canvas.getByRole('heading', { name: '説明' });
    const attachRect = attach.getBoundingClientRect();
    const headingRect = heading.getBoundingClientRect();
    await expect(attachRect.left).toBeGreaterThan(headingRect.right);
    await expect(attachRect.top).toBeLessThan(headingRect.bottom);
    await expect(attachRect.bottom).toBeGreaterThan(headingRect.top);
    // タイルは 164×152 で、説明の本文の下に並ぶ
    const tiles = [...canvasElement.querySelectorAll<HTMLElement>('[data-task-attachment-tile]')];
    await expect(tiles).toHaveLength(2);
    for (const tile of tiles) {
      const rect = tile.getBoundingClientRect();
      await expect([rect.width, rect.height]).toEqual([164, 152]);
    }
    const description = canvasElement.querySelector('[data-task-description-html]');
    if (description) {
      await expect(tiles[0].getBoundingClientRect().top).toBeGreaterThanOrEqual(
        description.getBoundingClientRect().bottom,
      );
    }
    // 画像はサムネイル、それ以外は種類のアイコンと拡張子。サイズは出さない
    await waitFor(() =>
      expect(tiles[1].querySelector('[data-task-attachment-thumbnail]')).not.toBeNull(),
    );
    await expect(within(tiles[0]).getByText('pdf')).toBeVisible();
    await expect(canvas.queryByText(/KB/)).toBeNull();
    // 解除を出すのは自分が付けた添付だけ（見ている人は alpha・オーナーでない）
    await expect(
      canvas.findByRole('button', { name: '仕様書.pdf の添付を解除' }),
    ).resolves.toBeInTheDocument();
    await expect(canvas.queryByRole('button', { name: '画面案.png の添付を解除' })).toBeNull();
  },
};

/** 自分が付けた添付の × を押すと、確認を挟む。キャンセルなら DELETE を送らない */
export const AttachmentDetachConfirm: Story = {
  name: '添付の解除（確認ダイアログ）',
  beforeEach: () =>
    createMockFetch({
      attachments: [
        {
          id: 'attachment-1',
          drive_file_id: 'file-1',
          name: '仕様書.pdf',
          mime_type: 'application/pdf',
          size: 131072,
          url: '/v1/drive/files/file-1/content',
          created_at: '2026-10-01T00:00:00Z',
          created_by: mockUsers.alpha.id,
        },
        {
          id: 'attachment-2',
          drive_file_id: 'file-2',
          name: '画面案.png',
          mime_type: 'image/png',
          size: 46080,
          url: '/v1/drive/files/file-2/content',
          created_at: '2026-10-01T00:00:00Z',
          created_by: mockUsers.beta.id,
        },
      ],
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();
    await user.click(await canvas.findByRole('button', { name: '仕様書.pdf の添付を解除' }));
    await expect(
      page.findByRole('heading', { name: '添付を解除しますか？' }),
    ).resolves.toBeInTheDocument();
    await expect(
      page.findByText('「仕様書.pdf」をこのタスクから外します。ファイルは Drive に残ります。'),
    ).resolves.toBeInTheDocument();
    await expect(page.getByRole('button', { name: '解除する' })).toBeInTheDocument();
  },
};

const forgePullRequest = (number: number, overrides: Record<string, unknown> = {}) => ({
  id: `pr-${number}`,
  project_id: 'project-1',
  host: 'github',
  host_url: 'https://github.com',
  repo_owner: 'acme',
  repo_name: 'backend',
  number,
  title: 'feat: OAuth 対応',
  author_handle: 'yupix',
  state: 'open',
  html_url: `https://github.com/acme/backend/pull/${number}`,
  merged_at: null,
  merge_effects_processed_at: null,
  commits_complete: true,
  sources: ['title'],
  closes: false,
  role: 'mention',
  head_branch: 'feat/oauth',
  unresolved: null,
  ...overrides,
});

const forgeCommit = (overrides: Record<string, unknown> = {}) => ({
  id: 'commit-1',
  host: 'github',
  host_url: 'https://github.com',
  repo_owner: 'acme',
  repo_name: 'backend',
  sha: 'a3f92c1e7b81d4000000000000000000000000aa',
  message: 'fix: トークン期限切れを修正',
  body: '期限の比較が逆だった。\n更新トークンも同じ判定に寄せる。',
  author_handle: 'yupix',
  author_name: 'Yupix',
  committed_at: '2026-10-01T00:00:00Z',
  html_url: 'https://github.com/acme/backend/commit/a3f92c1',
  pull_requests: [
    { number: 231, state: 'open', html_url: 'https://github.com/acme/backend/pull/231' },
  ],
  ...overrides,
});

const forgeBranch = {
  id: 'branch-1',
  host: 'github',
  host_url: 'https://github.com',
  repo_owner: 'acme',
  repo_name: 'backend',
  branch: 'feat/TASK-1-oauth',
  html_url: 'https://github.com/acme/backend/tree/feat/TASK-1-oauth',
  created_at: '2026-10-01T00:00:00Z',
  pull_requests: [
    { number: 231, state: 'open', html_url: 'https://github.com/acme/backend/pull/231' },
  ],
};

/**
 * 実装の PR は題の上のピルに、触れているだけの PR はリポジトリ欄の一覧に出る（TASK-525）。
 * 題の末尾が `(KEY-N)` の #231 が実装、本文で触れているだけの #91 が言及。
 */
export const WithForge: Story = {
  name: '実装の PR（題の上のピル）と言及の PR（リポジトリ欄）',
  beforeEach: () =>
    createMockFetch({
      forge: {
        pull_requests: [
          forgePullRequest(231, {
            title: 'feat: OAuth 対応 (ENG-1)',
            role: 'implementation',
            unresolved: 0,
          }),
          forgePullRequest(91, {
            title: 'fix: エラーハンドリング',
            author_handle: 'beta',
            sources: ['body'],
            unresolved: 2,
          }),
        ],
        commits: [forgeCommit()],
        branches: [forgeBranch],
      },
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    // 実装の PR は題の上の行に、状態のアイコン・番号・状態の文字で出る（枠で囲わない）
    const pill = await canvas.findByRole('button', { name: '#231 の操作' });
    const title = canvas.getByRole('heading', { level: 1 });
    await expect(pill.getBoundingClientRect().bottom).toBeLessThanOrEqual(
      title.getBoundingClientRect().top,
    );
    await expect(within(pill).getByText('Open')).toBeVisible();
    // リポジトリ欄の一覧には出ない。言及の PR だけが並ぶ
    const section = canvasElement.querySelector<HTMLElement>('[data-task-forge-section]')!;
    const forge = within(section);
    await expect(forge.getByRole('tab', { name: 'Pull Requests 1' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await expect(forge.getByRole('link', { name: 'fix: エラーハンドリング' })).toBeVisible();
    await expect(forge.queryByRole('link', { name: 'feat: OAuth 対応 (ENG-1)' })).toBeNull();
    // 参照元の札（本文・タイトル）は出さない
    await expect(forge.queryByText('本文')).toBeNull();
    await expect(forge.getByRole('tab', { name: 'コミット 1' })).toBeVisible();
    await expect(forge.getByRole('tab', { name: 'ブランチ 1' })).toBeVisible();

    // ピルのホバーで PR のカード（未解決のレビューはここに出る）
    await userEvent.hover(pill);
    const card = await page.findByRole('dialog', { name: '#231 の PR' });
    await waitFor(() => expect(within(card).getByText('feat: OAuth 対応 (ENG-1)')).toBeVisible());
    await expect(within(card).getByRole('link', { name: '未解決なし' })).toBeVisible();
    await userEvent.unhover(pill);
    await waitFor(() => expect(page.queryByRole('dialog', { name: '#231 の PR' })).toBeNull());

    // 押すとメニュー（ホストで開く・言及に戻す・リンクを外す）
    await userEvent.click(pill);
    for (const name of ['GitHub で開く', '言及に戻す', 'リンクを外す']) {
      const item = await page.findByRole('menuitem', { name });
      // メニューは現れきるまで見えない
      await waitFor(() => expect(item).toBeVisible());
    }
    await userEvent.keyboard('{Escape}');
  },
};

export const WithIssueSource: Story = {
  name: '取り込み元 Issue あり（反映待ち）',
  beforeEach: () =>
    createMockFetch({
      forge: {
        issue: {
          host: 'github',
          repo_owner: 'acme',
          repo_name: 'backend',
          number: 42,
          html_url: 'https://github.com/acme/backend/issues/42',
          state: 'closed',
          // 1 日以上前にして、相対時刻ではなく日付で出す（VRT を安定させる）
          last_synced_at: '2026-10-01T00:00:00Z',
          pending_push: true,
        },
      },
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const link = await canvas.findByRole('link', { name: 'acme/backend#42' });
    await expect(link).toHaveAttribute('href', 'https://github.com/acme/backend/issues/42');
    // 取り込み元はタブの行にあり、反映待ちはホバーしなくても見える（カードの中にもある）
    const source = canvasElement.querySelector<HTMLElement>('[data-forge-issue-source]')!;
    const tabs = canvas.getByRole('tablist').getBoundingClientRect();
    const rect = source.getBoundingClientRect();
    await expect(rect.top).toBeLessThan(tabs.bottom);
    await expect(rect.bottom).toBeGreaterThan(tabs.top);
    // 行の中の文言（ホバーカードの中のものを除く）
    const inRow = (text: string) =>
      within(source)
        .getAllByText(text)
        .filter((el) => !el.closest('[data-forge-issue-card]'));
    await expect(inRow('GitHub への反映待ち')).toHaveLength(1);
    await expect(inRow('GitHub への反映待ち')[0]).toBeVisible();
    // 状態は色とアイコンで出し、文字は読み上げ専用
    await expect(inRow('Closed')[0]).toHaveClass('sr-only');
  },
};

export const WithForgeBranches: Story = {
  name: 'ブランチ名で結ばれた PR（言及）とブランチのタブ',
  beforeEach: () =>
    createMockFetch({
      forge: {
        pull_requests: [forgePullRequest(87, { sources: ['branch'] })],
        branches: [forgeBranch],
      },
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    // ブランチ名だけで結ばれた PR は言及。題の上のピルにはならない
    await expect(canvas.findByRole('link', { name: 'feat: OAuth 対応' })).resolves.toBeVisible();
    await expect(canvasElement.querySelector('[data-implementation-pull-request]')).toBeNull();
    await user.click(canvas.getByRole('tab', { name: 'ブランチ 1' }));
    await expect(canvas.findByRole('link', { name: 'feat/TASK-1-oauth' })).resolves.toBeVisible();
    await expect(canvas.queryByText('コミット一覧は一部のみ', { exact: false })).toBeNull();
  },
};

/** マージ済みなのに自動完了を行っていない実装の PR。ピルに点が付き、メニューから確認を開ける */
export const ImplementationMergeEffectsPending: Story = {
  name: '実装の PR の自動完了が未適用（ピルの点とメニュー）',
  beforeEach: () =>
    createMockFetch({
      forge: {
        pull_requests: [
          forgePullRequest(231, {
            role: 'implementation',
            state: 'merged',
            merged_at: '2026-10-01T00:00:00Z',
          }),
        ],
      },
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const pill = await canvas.findByRole('button', { name: '#231 の操作' });
    await expect(canvasElement.querySelector('[data-merge-effects-dot]')).not.toBeNull();
    await userEvent.click(pill);
    await userEvent.click(await page.findByRole('menuitem', { name: '自動完了の未適用を確認' }));
    const heading = await page.findByRole('heading', { name: '#231 の自動完了は未適用です' });
    await waitFor(() => expect(heading).toBeVisible());
  },
};

/** ブロック関係の小さなガントと、サブタスク・似ているタスクの行（ホバーでタスクのカード） */
export const WithRelationsAndSimilar: Story = {
  name: 'ブロック関係の図・似ているタスクの行',
  beforeEach: () =>
    createMockFetch({
      relations: {
        blocked_by: [
          {
            ...sampleSubtask,
            id: 'task-30',
            seq_id: 30,
            title: 'OAuth のクライアント登録を済ませる',
            parent_task_id: null,
            relation_id: 'relation-30',
            planned_start_on: '2026-07-13',
            hard_deadline: '2026-07-21T00:00:00.000Z',
          },
        ],
        blocks: [
          {
            ...sampleSubtask,
            id: 'task-31',
            seq_id: 31,
            title: 'ログイン画面を差し替える',
            parent_task_id: null,
            relation_id: 'relation-31',
          },
        ],
      },
      similar: [
        {
          ...sampleSubtask,
          id: 'task-40',
          seq_id: 40,
          title: 'OAuth 対応の検証',
          parent_task_id: null,
          description: '検証の手順をまとめる。\n環境ごとの差も書く。',
          score: 0.6,
        },
      ],
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    // ブロック関係: 待たせている相手 → このタスク → 待っている相手
    // タスクを読み込むまで節は無い
    await canvas.findByText('OAuth のクライアント登録を済ませる');
    const blocking = canvasElement.querySelector<HTMLElement>('[data-task-blocking]')!;
    await expect(
      [...blocking.querySelectorAll('[data-blocking-role]')].map((row) =>
        row.getAttribute('data-blocking-role'),
      ),
    ).toEqual(['blocked_by', 'self', 'blocks']);
    await waitFor(() => expect(blocking.querySelector('svg')).not.toBeNull());

    // 似ているタスクは一覧の行。題と ID のブロックにホバーするとタスクのカード
    const link = await canvas.findByRole('link', { name: 'OAuth 対応の検証' });
    const similar = canvasElement.querySelector<HTMLElement>('[data-similar-tasks]')!;
    await expect(similar.contains(link)).toBe(true);
    await userEvent.hover(link);
    const card = await page.findByRole('dialog', { name: 'ENG-40 のタスク' });
    await waitFor(() => expect(within(card).getByText(/検証の手順をまとめる/)).toBeVisible());
    await userEvent.unhover(link);

    // サブタスクも同じ行の形（ステータスのアイコンのメニューと、行のホバーカード）
    const subtasks = canvasElement.querySelector<HTMLElement>('[data-task-subtasks]')!;
    await expect(
      within(subtasks).getByRole('button', { name: /^ENG-2 のステータス/ }),
    ).toBeVisible();
    // 並びは サブタスク → ブロック関係 → 似ているタスク → リポジトリ
    const order = [
      '[data-task-subtasks]',
      '[data-task-blocking]',
      '[data-similar-tasks]',
      '[data-task-forge-section]',
    ].map((selector) => canvasElement.querySelector(selector)!.getBoundingClientRect().top);
    await expect(order).toEqual([...order].sort((a, b) => a - b));
  },
};

export const Subtask: Story = {
  name: '子タスク詳細では孫の作成UIを出さない',
  beforeEach: () => createMockFetch({ task: sampleSubtask }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByRole('heading', { name: sampleSubtask.title }),
    ).resolves.toBeInTheDocument();
    await expect(
      canvas.findByRole('button', { name: /親タスク.*OAuth 対応を実装する/ }),
    ).resolves.toBeInTheDocument();
    await expect(
      canvas.queryByRole('button', { name: 'サブタスクを追加' }),
    ).not.toBeInTheDocument();
    await expect(canvas.queryByRole('textbox', { name: 'サブタスク名' })).not.toBeInTheDocument();
  },
};

// KFM 表示 story の入力対。本番では +data.ts (サーバ) の renderDescription 出力だが、
// story は同期描画のため事前生成 fixture (kfm-story-fixtures) を使う。入力は
// inputs.ts の単一ソース、HTML は rendered/task-detail-description.html で、
// kfm-story-fixtures.test.ts の drift 検査が「renderDescription の現在出力と一致」を
// CI で強制する (手書き HTML だと実出力とズレても気づけない)。
// descriptionSource は task.description と厳密一致させる (照合が成立する条件)。
const KFM_DESCRIPTION = KFM_STORY_INPUTS['task-detail-description'];
const KFM_DESCRIPTION_HTML = kfmDescriptionHtml;

export const DescriptionKfmRendered: Story = {
  name: '説明 KFM 描画（useData 接続）',
  decorators: [
    storyDecorator(mockContext, {
      descriptionHtml: KFM_DESCRIPTION_HTML,
      descriptionSource: KFM_DESCRIPTION,
    }),
  ],
  beforeEach: () =>
    createMockFetch({ task: { ...sampleTaskDetail, description: KFM_DESCRIPTION } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    // 照合成立 (descriptionSource === task.description) → KFM 枝が v-html 描画される
    const strong = await canvas.findByText('強調');
    expect(strong.tagName).toBe('STRONG');
    // プレーン枝 (生テキストのマーカー記法そのまま) が出ていない
    expect(canvas.queryByText(KFM_DESCRIPTION)).toBeNull();
  },
};

const CHECKLIST_DESCRIPTION = KFM_STORY_INPUTS['gfm-task-list'];
/** DescriptionChecklistToggle が PUT の本文を受け取る箱（beforeEach が差し替える） */
let putBodies: Record<string, unknown>[] = [];

export const DescriptionChecklistProgress: Story = {
  name: '説明のチェックリスト達成率',
  decorators: [
    storyDecorator(mockContext, {
      descriptionHtml: kfmChecklistHtml,
      descriptionSource: CHECKLIST_DESCRIPTION,
    }),
  ],
  beforeEach: () =>
    createMockFetch({ task: { ...sampleTaskDetail, description: CHECKLIST_DESCRIPTION } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const badge = await canvas.findByText('2 / 5');
    await expect(badge.closest('[data-checklist-progress]')).not.toBeNull();
    const description = canvasElement.querySelector('[data-task-description-html]');
    await expect(description?.querySelectorAll('input[type="checkbox"]')).toHaveLength(5);
    // 「進捗」行（progress_pct）は別の値のまま
    await expect(canvas.findByText('30%')).resolves.toBeInTheDocument();
  },
};

export const DescriptionChecklistToggle: Story = {
  name: '説明のチェックボックスを閲覧表示のまま切り替える',
  decorators: [
    storyDecorator(mockContext, {
      descriptionHtml: kfmChecklistHtml,
      descriptionSource: CHECKLIST_DESCRIPTION,
    }),
  ],
  beforeEach: () => {
    const puts: Record<string, unknown>[] = [];
    const restore = createMockFetch({
      task: { ...sampleTaskDetail, description: CHECKLIST_DESCRIPTION },
      onPut: (body) => puts.push(body as Record<string, unknown>),
    });
    putBodies = puts;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await canvas.findByText('2 / 5');
    const description = canvasElement.querySelector('[data-task-description-html]');
    const checkbox = await canvas.findByRole('checkbox', { name: '未了タスク' });
    await expect(checkbox).toBeEnabled();
    await expect(checkbox).not.toBeChecked();

    await user.click(checkbox);

    await expect(canvas.findByText('3 / 5')).resolves.toBeInTheDocument();
    // 保存が終わると、説明は KFM 表示のまま、チェックが残り、全項目が押せる
    await waitFor(() => expect(putBodies).toHaveLength(1));
    await expect(String(putBodies[0].description)).toContain('- [x] 未了タスク');
    await expect(
      canvasElement.querySelector('[data-task-description-html] input[type="checkbox"]'),
    ).not.toBeNull();
    await expect(canvas.findByRole('checkbox', { name: '未了タスク' })).resolves.toBeChecked();
    await waitFor(() =>
      expect(
        [
          ...(description?.querySelectorAll<HTMLInputElement>('input[type="checkbox"]') ?? []),
        ].every((input) => !input.disabled),
      ).toBe(true),
    );
    await expect(canvasElement.querySelector('p.whitespace-pre-wrap')).toBeNull();
  },
};

export const DescriptionChecklistToggleKeyboard: Story = {
  name: '説明のチェックボックスをキーボードで続けて切り替える',
  decorators: [
    storyDecorator(mockContext, {
      descriptionHtml: kfmChecklistHtml,
      descriptionSource: CHECKLIST_DESCRIPTION,
    }),
  ],
  beforeEach: () =>
    createMockFetch({ task: { ...sampleTaskDetail, description: CHECKLIST_DESCRIPTION } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await canvas.findByText('2 / 5');
    (await canvas.findByRole('checkbox', { name: '未了タスク' })).focus();

    await user.keyboard(' ');

    // 保存中に説明の表示が作り直されても、フォーカスは同じ項目にあり、保存が終わると押せる
    await waitFor(async () => {
      const box = await canvas.findByRole('checkbox', { name: '未了タスク' });
      await expect(box).toBeChecked();
      await expect(box).toHaveFocus();
      await expect(box).not.toHaveAttribute('aria-disabled');
    });
    await expect(canvas.findByText('3 / 5')).resolves.toBeInTheDocument();

    // そのまま次の項目へ移って切り替えられる
    await user.tab();
    await expect(canvas.findByRole('checkbox', { name: '親タスク' })).resolves.toHaveFocus();
    await user.keyboard(' ');
    await expect(canvas.findByText('4 / 5')).resolves.toBeInTheDocument();
  },
};

export const DescriptionChecklistToggleFailure: Story = {
  name: '説明のチェックボックスの切り替えに失敗',
  decorators: [
    storyDecorator(mockContext, {
      descriptionHtml: kfmChecklistHtml,
      descriptionSource: CHECKLIST_DESCRIPTION,
    }),
  ],
  beforeEach: () =>
    createMockFetch({
      task: { ...sampleTaskDetail, description: CHECKLIST_DESCRIPTION },
      rejectPut: 500,
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await canvas.findByText('2 / 5');
    const checkbox = await canvas.findByRole('checkbox', { name: '未了タスク' });

    await user.click(checkbox);

    await expect(canvas.findByText('更新に失敗しました')).resolves.toBeInTheDocument();
    // 失敗したらチェックも達成率も元へ戻る。書き直せる下書きは無いので「編集を再開」は出さない
    await expect(canvas.findByRole('checkbox', { name: '未了タスク' })).resolves.not.toBeChecked();
    await expect(canvas.findByText('2 / 5')).resolves.toBeInTheDocument();
    await expect(canvas.queryByText('編集を再開')).toBeNull();
  },
};

export const NotFound: Story = {
  name: 'タスクなし',
  beforeEach: () => createMockFetch({ task: null }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('タスクが見つかりません')).resolves.toBeInTheDocument();
  },
};

export const ApiError: Story = {
  name: 'API エラー',
  beforeEach: () => createMockFetch({ rejectAll: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('タスクの読み込みに失敗しました')).resolves.toBeInTheDocument();
  },
};

export const TenantResolveError: Story = {
  name: 'テナント解決エラー',
  beforeEach: () => createMockFetch({ rejectTenantsList: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('タスクの読み込みに失敗しました')).resolves.toBeInTheDocument();
    expect(canvas.queryByText('タスクが見つかりません')).toBeNull();
  },
};

export const Loading: Story = {
  name: 'ロード中',
  beforeEach: () => createMockFetch({ hang: true }),
};

export const StatusChange: Story = {
  name: 'ステータス変更',
  beforeEach: () => createMockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    // ステータスはモックに合わせて枠付きピル + メニューにした（素の select ではない）
    const trigger = await canvas.findByRole('button', { name: 'ステータス' });
    await user.click(trigger);
    await user.click(await screen.findByRole('menuitemradio', { name: /Done/ }));
    await expect(trigger).toHaveTextContent('Done');
  },
};

/** 担当者全員の完了が必要なタスクで、beta だけが完了にしている。alpha（ログイン中）が最後の 1 人 */
const requireAllPendingTask = {
  ...sampleTaskDetail,
  require_all_assignees_done: true,
  assignees: [
    { role: 'assignee', user: mockUsers.alpha, completed_at: null },
    { role: 'assignee', user: mockUsers.beta, completed_at: '2026-06-15T00:00:00Z' },
  ],
};

/**
 * 担当者の完了で状態が変わる story 用。`createMockFetch({ task })` の `task` は GET で固定の値を
 * 返し続けるので、書き換えを GET に反映させるには `mutableTaskDetail` へ据え直す。
 */
function withTask(task: typeof sampleTaskDetail) {
  const restore = createMockFetch();
  mutableTaskDetail = { ...task };
  return restore;
}

export const RequireAllPending: Story = {
  name: '完了条件（自分が最後の 1 人）',
  beforeEach: () => withTask(requireAllPendingTask),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    // 担当者は 1 人 1 行。自分の行が先頭で、件数（1 / 2 人が完了）は出さない
    const rule = await waitFor(() => {
      const found = canvasElement.querySelector<HTMLElement>('[data-completion-assignees]');
      if (!found) throw new Error('担当者の一覧がまだ無い');
      return found;
    });
    await expect(rule.firstElementChild).toHaveAttribute('data-completion-mine');
    await expect(canvas.queryByText(/\d\s*\/\s*\d\s*人が完了/)).toBeNull();
    await expect(canvas.queryByText('完了条件')).toBeNull();
    await expect(canvas.getByRole('switch', { name: '全員の完了が必要' })).toBeChecked();
    // 未完了の担当者が残る間は、✓ は薄くして押せず、理由を出す
    const done = canvas.getByRole('button', { name: 'Done にする（完了）' });
    await expect(done).toHaveAttribute('aria-disabled', 'true');
    await expect(canvas.getByText('担当者があと 1 人残っています')).toBeInTheDocument();

    await user.click(await canvas.findByRole('button', { name: '自分の分を完了にする' }));

    // 最後の 1 人が完了にすると、タスクが Done へ移る。完了済みの間は取り消しも ✓ も出さない
    const trigger = await canvas.findByRole('button', { name: 'ステータス' });
    await waitFor(() => expect(trigger).toHaveTextContent('Done'));
    await waitFor(() =>
      expect(canvas.queryByRole('button', { name: 'Done にする（完了）' })).toBeNull(),
    );
    await expect(
      canvas.queryByRole('button', { name: '自分の完了を取り消す' }),
    ).not.toBeInTheDocument();
  },
};

export const RequireAllBlocked: Story = {
  name: '完了条件（誰も完了にしていない）',
  beforeEach: () =>
    withTask({
      ...requireAllPendingTask,
      assignees: requireAllPendingTask.assignees.map((a) => ({ ...a, completed_at: null })),
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    // 誰も済んでいない。✓ は押せず、残りの人数を理由に出す
    const done = await canvas.findByRole('button', { name: 'Done にする（完了）' });
    await expect(done).toHaveAttribute('aria-disabled', 'true');
    await expect(canvas.getByText('担当者があと 2 人残っています')).toBeInTheDocument();
    await user.click(done);
    await expect(canvas.getByRole('button', { name: 'ステータス' })).not.toHaveTextContent('Done');

    // ステータスのメニューでも Done は選べない
    await user.click(await canvas.findByRole('button', { name: 'ステータス' }));
    await expect(await screen.findByRole('menuitemradio', { name: /Done/ })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
  },
};

/** 種別があるタスク（バグ）。引き金に色の点と名前を出す */
const bugType = sampleTaskTypes[1];

export const TaskTypeSet: Story = {
  name: '種別あり',
  beforeEach: () => createMockFetch({ taskType: bugType }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const trigger = await canvas.findByRole('button', { name: '種別' });
    await expect(trigger).toHaveTextContent('バグ');
    await expect(trigger.querySelector('[style*="background-color"]')).not.toBeNull();
  },
};

export const TaskTypeMenuOpen: Story = {
  name: '種別のメニューを開いた状態',
  beforeEach: () => createMockFetch({ taskType: bugType }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await user.click(await canvas.findByRole('button', { name: '種別' }));
    // 「種別なし」と各種別が並び、選択中の種別だけに印が付く
    await expect(await screen.findByRole('menuitemradio', { name: '種別なし' })).toHaveAttribute(
      'aria-checked',
      'false',
    );
    await expect(screen.getByRole('menuitemradio', { name: 'バグ' })).toHaveAttribute(
      'aria-checked',
      'true',
    );
    await expect(screen.getByRole('menuitemradio', { name: '機能' })).toBeInTheDocument();
  },
};

export const TaskTypeChange: Story = {
  name: '種別の付け替え',
  beforeEach: () => createMockFetch({ taskType: bugType }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const trigger = await canvas.findByRole('button', { name: '種別' });
    await expect(trigger).toHaveTextContent('バグ');
    await user.click(trigger);
    await user.click(await screen.findByRole('menuitemradio', { name: '機能' }));
    await expect(trigger).toHaveTextContent('機能');
    await expect(canvas.findByText('保存しました')).resolves.toBeInTheDocument();
  },
};

export const TaskTypeChangeFailure: Story = {
  name: '種別の保存失敗',
  beforeEach: () => createMockFetch({ taskType: bugType, rejectPut: 500 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const trigger = await canvas.findByRole('button', { name: '種別' });
    await user.click(trigger);
    await user.click(await screen.findByRole('menuitemradio', { name: '機能' }));
    await expect(canvas.findByText('種別の更新に失敗しました')).resolves.toBeInTheDocument();
    // 失敗したら元の表示へ戻る
    await expect(trigger).toHaveTextContent('バグ');
  },
};

export const StatusChangeFailure500: Story = {
  name: 'ステータス変更失敗（500）',
  beforeEach: () => createMockFetch({ rejectPut: 500 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    const trigger = await canvas.findByRole('button', { name: 'ステータス' });
    await expect(trigger).toHaveTextContent('In Progress');
    await user.click(trigger);
    await user.click(await screen.findByRole('menuitemradio', { name: /Done/ }));
    await expect(canvas.findByText('ステータスの更新に失敗しました')).resolves.toBeInTheDocument();
    // 失敗したら元の表示へ戻る
    await expect(trigger).toHaveTextContent('In Progress');
  },
};

export const StatusChangeFailure413: Story = {
  name: 'ステータス変更失敗（413）',
  beforeEach: () => createMockFetch({ rejectPut: 413 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    const trigger = await canvas.findByRole('button', { name: 'ステータス' });
    await expect(trigger).toHaveTextContent('In Progress');
    await user.click(trigger);
    await user.click(await screen.findByRole('menuitemradio', { name: /Done/ }));
    await expect(canvas.findByText('ステータスの更新に失敗しました')).resolves.toBeInTheDocument();
    // 失敗したら元の表示へ戻る
    await expect(trigger).toHaveTextContent('In Progress');
  },
};

export const TitleEdit: Story = {
  name: 'タイトル編集',
  beforeEach: () => {
    const puts: unknown[] = [];
    const restore = createMockFetch({
      onPut: (body) => puts.push(body),
    });
    (TitleEdit as { puts?: unknown[] }).puts = puts;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    await user.click(canvas.getByRole('heading', { name: 'OAuth 対応を実装する' }));
    const input = await canvas.findByRole('textbox', { name: 'タイトル' });
    await user.clear(input);
    await user.type(input, '新しいタイトル');
    await user.tab();

    await expect(
      canvas.findByRole('heading', { name: '新しいタイトル' }),
    ).resolves.toBeInTheDocument();
    const puts = (TitleEdit as { puts?: unknown[] }).puts ?? [];
    await expect(puts).toContainEqual({ title: '新しいタイトル' });
    await expect(canvas.findByText('保存しました')).resolves.toBeInTheDocument();
  },
};

export const DescriptionEdit: Story = {
  name: '説明編集',
  beforeEach: () => {
    const puts: unknown[] = [];
    const restore = createMockFetch({
      onPut: (body) => puts.push(body),
    });
    (DescriptionEdit as { puts?: unknown[] }).puts = puts;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByText('OIDC フローとセッション管理を実装する。'),
    ).resolves.toBeInTheDocument();

    await user.click(canvas.getByText('OIDC フローとセッション管理を実装する。'));
    // 編集器は CodeMirror (contenteditable)。form 要素ではないので user.clear は使えず、
    // 全選択して打ち直す。role=textbox / 名前「説明」は contentAttributes 経由で付く
    const editor = await canvas.findByRole('textbox', { name: '説明' });
    await expect(editor).toHaveAttribute('contenteditable', 'true');
    await expect(editor.textContent).toBe('OIDC フローとセッション管理を実装する。');
    await user.click(editor);
    // user.type は既定で対象をクリックし直して選択を潰すため、全選択のあとは
    // keyboard で直接打つ
    await user.keyboard('{Control>}a{/Control}');
    await user.keyboard('更新後の説明');
    // blur では保存されない。「保存」ボタンで確定する
    await user.click(canvas.getByRole('button', { name: '保存' }));

    await expect(canvas.findByText('更新後の説明')).resolves.toBeInTheDocument();
    const puts = (DescriptionEdit as { puts?: unknown[] }).puts ?? [];
    await expect(puts).toContainEqual({ description: '更新後の説明' });
    await expect(canvas.findByText('保存しました')).resolves.toBeInTheDocument();
  },
};

export const DescriptionEditorMarkdown: Story = {
  name: '説明編集（markdown の着色）',
  beforeEach: () => createMockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByText('OIDC フローとセッション管理を実装する。'),
    ).resolves.toBeInTheDocument();

    await user.click(canvas.getByText('OIDC フローとセッション管理を実装する。'));
    const editor = await canvas.findByRole('textbox', { name: '説明' });
    await user.click(editor);
    await user.keyboard('{Control>}a{/Control}');
    await user.keyboard('# 見出し{Enter}**強調** と `コード`');

    // 見出しと強調が地の文と違う描かれ方になる (= markdown として解釈されている)。
    // 実値ではなく相対比較にして、テーマの色替えで壊れないようにする
    const heading = editor.querySelector('.cm-line:first-child span');
    await expect(heading).not.toBeNull();
    await expect(getComputedStyle(heading as Element).fontWeight).toBe('600');
    // 行の折り返しが有効 (長い 1 行が器を押し広げない)
    await expect(editor.scrollWidth).toBeLessThanOrEqual(editor.clientWidth + 1);
  },
};

export const DescriptionEditorTab: Story = {
  name: '説明編集（Tab はリスト内でだけ字下げ）',
  beforeEach: () => createMockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByText('OIDC フローとセッション管理を実装する。'),
    ).resolves.toBeInTheDocument();

    await user.click(canvas.getByText('OIDC フローとセッション管理を実装する。'));
    const editor = await canvas.findByRole('textbox', { name: '説明' });
    await user.click(editor);
    await user.keyboard('{Control>}a{/Control}');

    // リスト項目の中では字下げになる (入れ子リストが打てないと markdown が書けない)。
    // Enter でリスト記号は自動で継がれるので、2 行目は本文だけ打つ
    await user.keyboard('- 親{Enter}子');
    await user.keyboard('{Tab}');
    await expect(editor).toHaveFocus();
    await expect(editor.textContent).toContain('  - 子');

    // 地の文では字下げにせず、既定どおりフォーカスを次へ渡す
    // (常に奪うと blur で確定する inline 編集から出られなくなる)
    await user.keyboard('{Control>}a{/Control}');
    await user.keyboard('ただの本文');
    await user.keyboard('{Tab}');
    await expect(editor).not.toHaveFocus();
  },
};

export const DescriptionEditorSubmitShortcut: Story = {
  name: '説明編集（Mod-Enter で確定）',
  beforeEach: () => {
    const puts: unknown[] = [];
    const restore = createMockFetch({
      onPut: (body) => puts.push(body),
    });
    (DescriptionEditorSubmitShortcut as { puts?: unknown[] }).puts = puts;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByText('OIDC フローとセッション管理を実装する。'),
    ).resolves.toBeInTheDocument();

    await user.click(canvas.getByText('OIDC フローとセッション管理を実装する。'));
    const editor = await canvas.findByRole('textbox', { name: '説明' });
    await user.click(editor);
    await user.keyboard('{Control>}a{/Control}');
    // リストの中は Tab が字下げに使われる = Tab では抜けられない文脈。
    // そこからキーボードだけで確定して抜けられることを示す
    await user.keyboard('- 一覧の項目');
    await user.keyboard('{Control>}{Enter}{/Control}');

    // 編集器が閉じて本文が確定する (SSR 済み HTML が無い story なので素のまま出る)
    await expect(canvas.findByText('- 一覧の項目')).resolves.toBeInTheDocument();
    const puts = (DescriptionEditorSubmitShortcut as { puts?: unknown[] }).puts ?? [];
    await expect(puts).toContainEqual({ description: '- 一覧の項目' });
  },
};

export const DescriptionEditEscape: Story = {
  name: '説明編集の取り消し（Escape）',
  beforeEach: () => {
    const puts: unknown[] = [];
    const restore = createMockFetch({
      onPut: (body) => puts.push(body),
    });
    (DescriptionEditEscape as { puts?: unknown[] }).puts = puts;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByText('OIDC フローとセッション管理を実装する。'),
    ).resolves.toBeInTheDocument();

    await user.click(canvas.getByText('OIDC フローとセッション管理を実装する。'));
    const editor = await canvas.findByRole('textbox', { name: '説明' });
    await user.click(editor);
    await user.keyboard('{Control>}a{/Control}');
    await user.keyboard('捨てられるはずの下書き');
    await user.keyboard('{Escape}');
    // 変更ありの Escape は破棄の確認を挟む。確認で「破棄する」を押して破棄する
    await user.click(await screen.findByRole('button', { name: '破棄する' }));

    // 編集器が閉じ、元の本文が戻る
    await expect(
      canvas.findByText('OIDC フローとセッション管理を実装する。'),
    ).resolves.toBeInTheDocument();
    // 取り消しなので保存は 1 度も飛ばない。編集器の破棄で blur → 確定へ落ちると
    // 下書き (や空文字) が保存されてしまうため、そこをここで塞ぐ
    const puts = (DescriptionEditEscape as { puts?: unknown[] }).puts ?? [];
    await expect(puts).toEqual([]);
  },
};

export const DescriptionEmptySave: Story = {
  name: '説明を空にして保存',
  beforeEach: () => {
    const puts: unknown[] = [];
    const restore = createMockFetch({
      onPut: (body) => puts.push(body),
    });
    (DescriptionEmptySave as { puts?: unknown[] }).puts = puts;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByText('OIDC フローとセッション管理を実装する。'),
    ).resolves.toBeInTheDocument();

    await user.click(canvas.getByText('OIDC フローとセッション管理を実装する。'));
    // 説明を消す専用のボタンは無い。本文を全部消して「保存」すると説明が空になる
    const editor = await canvas.findByRole('textbox', { name: '説明' });
    await expect(editor).toHaveAttribute('contenteditable', 'true');
    await user.click(editor);
    await user.keyboard('{Control>}a{/Control}');
    await user.keyboard('{Backspace}');
    // 空の文書では CodeMirror が本文の中に placeholder を描く（textContent は空にならない）
    await expect(editor.querySelector('.cm-placeholder')).not.toBeNull();
    await user.click(canvas.getByRole('button', { name: '保存' }));

    await expect(canvas.findByText('説明を追加')).resolves.toBeInTheDocument();
    const puts = (DescriptionEmptySave as { puts?: unknown[] }).puts ?? [];
    await expect(puts).toContainEqual({ clear_description: true });
  },
};

export const ProgressEdit: Story = {
  name: '進捗編集',
  beforeEach: () => {
    const puts: unknown[] = [];
    const restore = createMockFetch({
      onPut: (body) => puts.push(body),
    });
    (ProgressEdit as { puts?: unknown[] }).puts = puts;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(canvas.findByText('30%')).resolves.toBeInTheDocument();

    await user.click(canvas.getByText('30%'));
    const input = await canvas.findByRole('spinbutton', { name: '進捗率' });
    await user.clear(input);
    await user.type(input, '75');
    await user.tab();

    await expect(canvas.findByText('75%')).resolves.toBeInTheDocument();
    const puts = (ProgressEdit as { puts?: unknown[] }).puts ?? [];
    await expect(puts).toContainEqual({ progress_pct: 75 });
  },
};

export const SoftDeadlineSet: Story = {
  name: 'ソフト期限設定',
  beforeEach: () => {
    const puts: unknown[] = [];
    const restore = createMockFetch({
      task: { ...sampleTaskDetail, soft_deadline: null },
      onPut: (body) => puts.push(body),
    });
    (SoftDeadlineSet as { puts?: unknown[] }).puts = puts;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    await user.click(await canvas.findByRole('button', { name: 'ソフト期限を編集' }));
    const input = await canvas.findByLabelText('ソフト期限');
    await user.type(input, '2026-08-23');
    await user.tab();

    const puts = (SoftDeadlineSet as { puts?: unknown[] }).puts ?? [];
    await expect(puts).toContainEqual({ soft_deadline: '2026-08-23T00:00:00.000Z' });
  },
};

export const SoftDeadlineClear: Story = {
  name: 'ソフト期限クリア',
  beforeEach: () => {
    const puts: unknown[] = [];
    const restore = createMockFetch({
      onPut: (body) => puts.push(body),
    });
    (SoftDeadlineClear as { puts?: unknown[] }).puts = puts;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    // 参照デザインではソフト期限とハード期限が「日付」行に並ぶので、
    // 行の見出しではなく操作そのもの（aria-label）を掴む
    const trigger = await canvas.findByRole('button', { name: 'ソフト期限を編集' });
    await user.click(trigger);

    const input = await canvas.findByLabelText('ソフト期限');
    await user.clear(input);
    await user.tab();

    // 未設定のソフト期限は「—」に戻る
    await expect(
      canvas.findByRole('button', { name: 'ソフト期限を編集' }),
    ).resolves.toHaveTextContent('—');
    const puts = (SoftDeadlineClear as { puts?: unknown[] }).puts ?? [];
    await expect(puts).toContainEqual({ clear_soft_deadline: true });
  },
};

export const FieldEditFailureRollback: Story = {
  name: 'フィールド編集失敗ロールバック',
  beforeEach: () => createMockFetch({ rejectPut: 500 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(canvas.findByText('30%')).resolves.toBeInTheDocument();

    await user.click(canvas.getByText('30%'));
    const input = await canvas.findByRole('spinbutton', { name: '進捗率' });
    await user.clear(input);
    await user.type(input, '80');
    await user.tab();

    await expect(canvas.findByText('更新に失敗しました')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('30%')).resolves.toBeInTheDocument();
  },
};

export const DeleteConfirmAndNavigate: Story = {
  name: '削除確認→204→一覧遷移',
  decorators: [
    () => ({
      setup() {
        const queryClient = new QueryClient({
          defaultOptions: {
            queries: { retry: false, gcTime: 0, staleTime: 0 },
            mutations: { retry: false },
          },
        });
        const spaNavigateSpy = fn();
        provide(VUE_QUERY_CLIENT, queryClient);
        provide(PAGE_CONTEXT_KEY, mockContext);
        // KFM の SSR データは無し。プレーンテキスト表示へ倒れる枝を撮る
        // （KFM 表示そのものは pageData を渡す上の decorator 側で守る）。
        provide(DATA_KEY, { descriptionHtml: null, descriptionSource: null });
        provide('navigateAfterDelete', (href: string) => {
          spaNavigateSpy(href);
        });
        (DeleteConfirmAndNavigate as { spaNavigateSpy?: ReturnType<typeof fn> }).spaNavigateSpy =
          spaNavigateSpy;
      },
      template: '<story />',
    }),
  ],
  beforeEach: () => {
    let deleted = false;
    const restore = createMockFetch({
      onDelete: () => {
        deleted = true;
      },
    });
    (DeleteConfirmAndNavigate as { wasDeleted?: () => boolean }).wasDeleted = () => deleted;
    return restore;
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    await openDeleteDialogFromKebabMenu(canvas, user);
    const dialog = await canvas.findByRole('dialog');
    await expect(
      within(dialog).findByRole('heading', { name: 'タスクを削除しますか？' }),
    ).resolves.toBeInTheDocument();
    await user.click(within(dialog).getByRole('button', { name: '削除する' }));

    const spaNavigateSpy = (DeleteConfirmAndNavigate as { spaNavigateSpy?: ReturnType<typeof fn> })
      .spaNavigateSpy;
    await expect(spaNavigateSpy).toHaveBeenCalledWith('/tenant-123/projects/ENG/tasks');
    expect((DeleteConfirmAndNavigate as { wasDeleted?: () => boolean }).wasDeleted?.()).toBe(true);
  },
};

export const DeleteInFlightEscapeGuard: Story = {
  name: '削除中は Escape で閉じず失敗を表示',
  beforeEach: () => {
    let resolveDelete: ((response: Response) => void) | undefined;
    const deleteResponse = new Promise<Response>((resolve) => {
      resolveDelete = resolve;
    });
    (DeleteInFlightEscapeGuard as { rejectDelete?: () => void }).rejectDelete = () => {
      resolveDelete?.(jsonResponse({ message: 'delete failed' }, 500));
    };
    return createMockFetch({ deleteResponse });
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    await openDeleteDialogFromKebabMenu(canvas, user);
    const dialog = await canvas.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: '削除する' }));
    await expect(within(dialog).findByRole('button', { name: '削除中…' })).resolves.toBeDisabled();

    const cancelEvent = new Event('cancel', { cancelable: true });
    dialog.dispatchEvent(cancelEvent);
    expect(cancelEvent.defaultPrevented).toBe(true);
    expect(dialog).toHaveAttribute('open');

    (DeleteInFlightEscapeGuard as { rejectDelete?: () => void }).rejectDelete?.();
    await expect(
      within(dialog).findByText('タスクの削除に失敗しました'),
    ).resolves.toBeInTheDocument();
    expect(dialog).toHaveAttribute('open');
  },
};

export const DeleteCancel: Story = {
  name: '削除キャンセル',
  beforeEach: () => createMockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    await openDeleteDialogFromKebabMenu(canvas, user);
    const dialog = await canvas.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'キャンセル' }));

    // ダイアログは閉じるアニメーションの後に消える
    await waitFor(() => expect(canvas.queryByRole('dialog')).toBeNull());
    await expect(canvas.getByRole('heading', { name: 'OAuth 対応を実装する' })).toBeInTheDocument();
  },
};

export const DeleteFailure: Story = {
  name: '削除失敗',
  beforeEach: () => createMockFetch({ rejectDelete: 500 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();

    await openDeleteDialogFromKebabMenu(canvas, user);
    const dialog = await canvas.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: '削除する' }));

    await expect(
      within(dialog).findByText('タスクの削除に失敗しました'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.getByRole('heading', { name: 'OAuth 対応を実装する' })).toBeInTheDocument();
  },
};

/** 別のタスクへ移っている間に届いた削除の失敗。戻ると、確認を開いていなくても帯に出る */
export const DeleteFailureAfterReturn: Story = {
  name: '離れている間に届いた削除の失敗',
  beforeEach: () => createMockFetch(),
  decorators: [
    () => ({
      setup() {
        const scope = forgeOperationScope(TENANT_UUID, 'proj-eng', 'ENG-1');
        void useOperationStates().run(`${scope}delete/`, () => Promise.reject(new Error('失敗')));
      },
      template: '<story />',
    }),
    storyDecorator(),
  ],
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    // 閉じた確認ダイアログの中にも同じ文言があるので、見えている alert で引く
    await waitFor(() =>
      expect(canvas.getAllByRole('alert').map((alert) => alert.textContent)).toContainEqual(
        expect.stringContaining('タスクの削除に失敗しました'),
      ),
    );
    await expect(canvas.queryByRole('dialog')).toBeNull();
  },
};

const STORY_REACTION: ReactionSummary = {
  emoji: '👍',
  count: 8,
  reacted: false,
  users: Array.from({ length: 5 }, (_, index) => ({
    id: `reaction-user-${index}`,
    name: `メンバー ${index}`,
    avatar_url: null,
  })),
};

export const ReactionsOnComment: Story = {
  name: 'コメントのリアクション',
  beforeEach: () => {
    const requests: { method: string; url: string }[] = [];
    (ReactionsOnComment as { requests?: typeof requests }).requests = requests;
    return createMockFetch({
      comments: sampleComments.map((thread) => ({ ...thread, reactions: [STORY_REACTION] })),
      onReaction: (request) => requests.push(request),
    });
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const chip = await canvas.findByRole('button', { name: /8 件/ });
    await expect(chip.closest('[data-task-comment]')).not.toBeNull();
    await expect(chip).toHaveAttribute('aria-pressed', 'false');

    await user.click(chip);
    await waitFor(() =>
      expect(canvas.getByRole('button', { name: /9 件、押しています/ })).toBeInTheDocument(),
    );
    const requests = (ReactionsOnComment as { requests?: { method: string; url: string }[] })
      .requests!;
    await expect(requests).toHaveLength(1);
    await expect(requests[0]!.method).toBe('PUT');
    // 絵文字は 1 回だけエンコードして送る（二重だと %25 が混ざる）
    await expect(requests[0]!.url).toMatch(/\/comments\/comment-1\/reactions\/%F0%9F%91%8D$/);
  },
};

export const ReactionsOnDescription: Story = {
  name: '概要のリアクション',
  beforeEach: () => createMockFetch({ taskReactions: [STORY_REACTION] }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const chip = await canvas.findByRole('button', { name: /8 件/ });
    await expect(chip.closest('[data-task-comment]')).toBeNull();
    await expect(canvas.getByRole('button', { name: 'リアクションを追加' })).toBeVisible();

    // 編集中は札を隠す
    await user.click(canvas.getByText('OIDC フローとセッション管理を実装する。'));
    await canvas.findByRole('textbox', { name: '説明' });
    await expect(canvas.queryByRole('button', { name: /8 件/ })).toBeNull();
  },
};

export const ReactionLimitExceeded: Story = {
  name: 'リアクションの上限超過',
  beforeEach: () =>
    createMockFetch({
      taskReactions: [STORY_REACTION],
      rejectReaction: { status: 400, message: 'reaction-limit-exceeded' },
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await user.click(await canvas.findByRole('button', { name: /8 件/ }));
    await expect(canvas.findByText('これ以上種類を増やせません')).resolves.toBeInTheDocument();
    // 楽観更新を戻す
    await expect(canvas.getByRole('button', { name: /8 件/ })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
  },
};

const reactionDialogRender = () => ({
  components: { TaskDetailOverlay },
  setup: () => ({ open: ref(true) }),
  template: `
    <TaskDetailOverlay
      v-model:open="open"
      tenant-display-id="tenant-123"
      project-key="ENG"
      task-id="ENG-1"
    />`,
});

/** Dialog を開いただけの状態。実際のキー入力とマウスで Esc と背景の押下を確かめる時の入口にもなる */
export const ReactionInDialogIdle: Story = {
  name: 'Dialog の中のリアクション（操作前）',
  beforeEach: () => createMockFetch({ taskReactions: [STORY_REACTION] }),
  render: reactionDialogRender,
};

/**
 * Dialog の中では本文とアクティビティの列だけがスクロールし、Dialog 自体はスクロールしない。
 * CodeMirror がメンション候補の器を Dialog 直下に置くので、器が高さを持つと Dialog が
 * 2 倍の高さにスクロールして下に空白が出る（TASK-505）。
 */
export const DialogScrollsOnlyInsideColumns: Story = {
  name: 'Dialog 自体はスクロールしない',
  beforeEach: () => createMockFetch({ comments: sampleComments }),
  render: reactionDialogRender,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
    ).resolves.toBeInTheDocument();
    // コメント欄（CodeMirror）が起動し、候補の器が dialog に載ってから測る
    await expect(
      canvas.findByRole('textbox', { name: 'コメントを入力' }),
    ).resolves.toBeInTheDocument();
    const dialog = canvasElement.querySelector('dialog')!;
    await waitFor(() => expect(dialog.scrollHeight).toBe(dialog.clientHeight));
  },
};

/** 本文・ブロック関係・60 行の履歴がそろい、列の奥まで描き終わるのを待つ */
async function waitForLongContent(canvasElement: HTMLElement) {
  const canvas = within(canvasElement);
  await expect(
    canvas.findByRole('heading', { name: 'OAuth 対応を実装する' }),
  ).resolves.toBeInTheDocument();
  await canvas.findByText('OAuth のクライアント登録を済ませる');
  await waitFor(() =>
    expect(canvasElement.querySelectorAll('[data-activity-line]')).toHaveLength(60),
  );
}

/**
 * 本文と履歴が列の高さを越えて長くても、Dialog 自体はスクロールしない。履歴の行やブロック関係の札は
 * 読み上げ用の `sr-only`（position: absolute）を持ち、列の外の要素を基準に置かれると、列の奥に
 * あるものが Dialog のはみ出しになって Dialog ごとスクロールする（TASK-615）。
 */
export const DialogScrollsOnlyInsideColumnsWithLongContent: Story = {
  name: 'Dialog 自体はスクロールしない（長い本文と履歴）',
  beforeEach: () =>
    createMockFetch({
      task: {
        ...sampleTaskDetail,
        description: Array.from({ length: 80 }, (_, i) => `${i + 1} 行目の説明`).join('\n\n'),
      },
      relations: {
        blocked_by: [
          {
            ...sampleSubtask,
            id: 'task-30',
            seq_id: 30,
            title: 'OAuth のクライアント登録を済ませる',
            parent_task_id: null,
            relation_id: 'relation-30',
          },
        ],
      },
      activities: Array.from({ length: 60 }, (_, i) =>
        sampleActivity(`a${i}`, '2026-06-12T05:03:00Z', 'status_changed', {
          from: 'Todo',
          to: 'Done',
        }),
      ),
    }),
  render: reactionDialogRender,
  play: async ({ canvasElement }) => {
    await waitForLongContent(canvasElement);
    // 既定の幅（1200px）は 2 列（lg）。外側の器は overflow: hidden で、列だけがスクロールする。
    // 器がはみ出すと、フォーカスの移動や scrollIntoView で 2 列がまとめて上へずれる
    const outer = canvasElement.querySelector<HTMLElement>('[data-task-detail-hub] > div')!;
    await expect(getComputedStyle(outer).overflowY).toBe('hidden');
    await expect(outer.scrollHeight).toBe(outer.clientHeight);
    const dialog = canvasElement.querySelector('dialog')!;
    await expect(dialog.scrollHeight).toBe(dialog.clientHeight);
  },
};

/** 同じ確かめを 1 列（lg 未満）の幅で行う。外側の器がスクロールし、absolute の要素を収める */
export const DialogScrollsOnlyInsideColumnsWithLongContentNarrow: Story = {
  ...DialogScrollsOnlyInsideColumnsWithLongContent,
  name: 'Dialog 自体はスクロールしない（長い本文と履歴・1 列）',
  parameters: {
    viewport: {
      options: { narrow390: { name: '390', styles: { width: '390px', height: '844px' } } },
    },
  },
  globals: { viewport: { value: 'narrow390', isRotated: false } },
  play: async ({ canvasElement }) => {
    await waitForLongContent(canvasElement);
    const outer = canvasElement.querySelector<HTMLElement>('[data-task-detail-hub] > div')!;
    // VRT は iframe.html を固定幅で直接開き、globals.viewport が効かない。実際の幅で期待値を分ける（lg = 1024px）
    await expect(getComputedStyle(outer).overflowY).toBe(
      window.innerWidth < 1024 ? 'auto' : 'hidden',
    );
    const dialog = canvasElement.querySelector('dialog')!;
    await expect(dialog.scrollHeight).toBe(dialog.clientHeight);
  },
};

/**
 * ピッカーと一覧はタスク詳細の Dialog（`<dialog showModal>`）の中でも、自分だけを閉じる。
 * play の keydown は合成イベントで Chromium の cancel を起こさないので、Dialog を止めている
 * 根拠の `defaultPrevented` を確かめ、札の無い場所の Esc が止まらないことを対照に置く。
 */
export const ReactionPickerInDialog: Story = {
  name: 'Dialog の中のリアクション',
  beforeEach: () => createMockFetch({ taskReactions: [STORY_REACTION] }),
  render: reactionDialogRender,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const dialog = canvasElement.querySelector('dialog')!;
    const pressEscape = (target: Element | Document) => {
      const event = new KeyboardEvent('keydown', {
        key: 'Escape',
        bubbles: true,
        cancelable: true,
      });
      target.dispatchEvent(event);
      return event;
    };
    const pressBackdrop = () =>
      dialog.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
    const add = await canvas.findByRole('button', { name: 'リアクションを追加' });
    const openPicker = async () => {
      await user.click(add);
      return canvas.findByRole('searchbox', { name: '絵文字を検索' });
    };
    const pickerClosed = () =>
      waitFor(() => expect(canvas.queryByRole('dialog', { name: '絵文字を選ぶ' })).toBeNull());

    // 検索欄が空でも Esc はピッカーだけを閉じる（空の入力欄は Dialog の Esc の守りが効かない）
    const search = await openPicker();
    // ホバーできない環境（VRT のヘッドレス Chromium も）では、キーボードを出さないようパネルに入る
    const focused = window.matchMedia('(hover: none)').matches
      ? canvas.getByRole('dialog', { name: '絵文字を選ぶ' })
      : search;
    await waitFor(() => expect(focused).toHaveFocus());
    await expect(pressEscape(search).defaultPrevented).toBe(true);
    await pickerClosed();
    await expect(add).toHaveFocus();
    await expect(dialog.open).toBe(true);

    // Dialog の中の外側クリック
    await openPicker();
    await user.click(canvas.getByRole('heading', { name: 'OAuth 対応を実装する' }));
    await pickerClosed();
    await expect(dialog.open).toBe(true);

    // Dialog の背景を押した 1 回目はピッカーだけを閉じる
    await openPicker();
    pressBackdrop();
    await pickerClosed();
    await expect(dialog.open).toBe(true);

    // 押した人のカードの Esc
    const chip = canvas.getByRole('button', { name: /8 件/ });
    await user.hover(chip);
    const showAll = await canvas.findByRole('button', { name: 'すべて見る（8 人）' });
    await expect(pressEscape(document).defaultPrevented).toBe(true);
    await waitFor(() => expect(showAll).not.toBeInTheDocument());
    await expect(dialog.open).toBe(true);

    // 全員の一覧の Esc
    await user.unhover(chip);
    await user.hover(chip);
    await user.click(await canvas.findByRole('button', { name: 'すべて見る（8 人）' }));
    const panel = await canvas.findByRole('dialog', { name: 'リアクション' });
    await expect(pressEscape(panel).defaultPrevented).toBe(true);
    await waitFor(() => expect(canvas.queryByRole('dialog', { name: 'リアクション' })).toBeNull());
    await expect(dialog.open).toBe(true);

    // 対照: パネルが無ければ Esc は止まらず、背景を押せば Dialog は閉じる
    await user.unhover(chip);
    await expect(pressEscape(add).defaultPrevented).toBe(false);
    pressBackdrop();
    await waitFor(() => expect(dialog.open).toBe(false));
  },
};

export const Comments: Story = {
  name: 'コメント表示',
  beforeEach: () => createMockFetch({ comments: sampleComments }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    // comment profile は空行を挟まない改行を <br> にする
    await expect(
      canvas.findByText(/最初のコメントです。\s*改行も保たれます。/),
    ).resolves.toBeInTheDocument();

    // 一覧では返信を展開せず件数だけ出す。返信は押してスレッドへ入ってから読む
    await expect(canvas.queryByText('スレッドへの返信です。')).not.toBeInTheDocument();
    await user.click(await canvas.findByRole('button', { name: '1件の返信' }));

    await expect(canvas.findByText('スレッドへの返信です。')).resolves.toBeInTheDocument();
    // 佐藤花子は担当者欄の名前リンクにも出るので、コメントの投稿者に絞って確かめる
    const authorNames = await canvas.findAllByText('佐藤花子');
    await expect(authorNames.some((el) => el.closest('[data-comment-author]'))).toBe(true);
  },
};

export const CommentsKfmRendered: Story = {
  name: 'コメント KFM・メンション・sanitize',
  beforeEach: () =>
    createMockFetch({
      comments: [
        {
          id: 'comment-kfm-1',
          body: [
            '# KFM コメント',
            '- **強調**',
            '- `const safe = true`',
            '',
            '[安全なリンク](https://example.com/comment)',
            '',
            `<@${mockUsers.alpha.id}> <@33333333-3333-4333-8333-333333333333> <@44444444-4444-4444-8444-444444444444>`,
            '',
            '<script>alert(1)</script>',
            '[危険なリンク](javascript:alert(2))',
          ].join('\n'),
          is_deleted: false,
          created_at: '2026-06-10T00:00:00Z',
          updated_at: '2026-06-10T00:00:00Z',
          user: { id: mockUsers.alpha.id, name: mockUsers.alpha.username },
          replies: [],
        },
      ],
      commentMentions: {
        [mockUsers.alpha.id]: { status: 'member', name: mockUsers.alpha.username },
        '33333333-3333-4333-8333-333333333333': {
          status: 'outside',
          name: 'プロジェクト外',
        },
        '44444444-4444-4444-8444-444444444444': { status: 'gone', name: '退会済み' },
      },
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const heading = await canvas.findByRole('heading', { name: 'KFM コメント' });
    const body = heading.closest<HTMLElement>('[data-comment-body]')!;

    await expect(within(body).getByText('強調').tagName).toBe('STRONG');
    await expect(within(body).getByText('const safe = true').tagName).toBe('CODE');
    await expect(within(body).getByRole('link', { name: '安全なリンク' })).toHaveAttribute(
      'href',
      'https://example.com/comment',
    );
    // コメントの見出しは説明文（h1 は 2em）より詰める: 14px の器の 1.25em で 20px を超えぬ
    await expect(parseFloat(getComputedStyle(heading).fontSize)).toBeLessThanOrEqual(20);
    await expect(body.querySelector('.koyori-mention-self')).not.toBeNull();
    // 全画面でも、いま入れる者の札はプロフィールへの link になる（分割ビューと同じ）。
    // 外の者と退会済みの札は link にしない。
    await expect(body.querySelector('.koyori-mention-self')?.tagName).toBe('A');
    await expect(body.querySelector('.koyori-mention-self')).toHaveAttribute(
      'href',
      `/tenant-123/users/${mockUsers.alpha.id}`,
    );
    await expect(body.querySelector('.koyori-mention-outside')?.tagName).toBe('SPAN');
    await expect(body.querySelector('.koyori-mention-gone')?.tagName).toBe('SPAN');
    await expect(body.querySelector('.koyori-mention-outside')?.textContent).toBe(
      '@プロジェクト外',
    );
    await expect(body.querySelector('.koyori-mention-gone')?.textContent).toBe('@退会済み');
    // 生の HTML は要素にならず、字として見える
    await expect(body.querySelector('script')).toBeNull();
    await expect(body.textContent).toContain('<script>alert(1)</script>');
    await expect(within(body).getByText('危険なリンク')).not.toHaveAttribute('href');
    await expect(body.innerHTML).not.toContain('javascript:');
  },
};

const commentsByMeAndOthers: MockComment[] = [
  {
    id: 'comment-mine',
    body: '自分のコメントです。',
    is_deleted: false,
    created_at: '2026-06-10T00:00:00Z',
    updated_at: '2026-06-10T00:00:00Z',
    user: { id: mockUsers.alpha.id, name: mockUsers.alpha.username },
    replies: [],
  },
  {
    id: 'comment-others',
    body: '他の人のコメントです。',
    is_deleted: false,
    created_at: '2026-06-10T01:00:00Z',
    updated_at: '2026-06-10T01:00:00Z',
    user: { id: mockUsers.beta.id, name: mockUsers.beta.username },
    replies: [],
  },
];

/** Member は自分のコメントにだけ ⋯（編集・削除）が出る。他人のコメントには出ない */
export const CommentMenuByOthers: Story = {
  name: '他人のコメントの操作（Member は出ない）',
  beforeEach: () => createMockFetch({ comments: commentsByMeAndOthers }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('他の人のコメントです。')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('自分のコメントです。')).resolves.toBeInTheDocument();
    await expect(await canvas.findAllByRole('button', { name: 'コメントの操作' })).toHaveLength(1);
  },
};

/** テナントオーナーは、他人のコメントにも ⋯（削除だけ）が出る */
export const CommentMenuByOthersAsOwner: Story = {
  name: '他人のコメントの操作（オーナーは削除だけ出る）',
  beforeEach: () => createMockFetch({ comments: commentsByMeAndOthers, viewer: 'Owner' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(canvas.findByText('他の人のコメントです。')).resolves.toBeInTheDocument();
    const menus = await canvas.findAllByRole('button', { name: 'コメントの操作' });
    await expect(menus).toHaveLength(2);
    await user.click(menus[1]!);
    const page = within(canvasElement.ownerDocument.body);
    await expect(
      page.findByRole('menuitem', { name: 'コメントを削除' }),
    ).resolves.toBeInTheDocument();
    await expect(page.queryByRole('menuitem', { name: 'コメントを編集' })).toBeNull();
  },
};

/** テナント Admin も、オーナーと同じく他人のコメントを削除だけできる */
export const CommentMenuByOthersAsAdmin: Story = {
  name: '他人のコメントの操作（Admin は削除だけ出る）',
  beforeEach: () => createMockFetch({ comments: commentsByMeAndOthers, viewer: 'Admin' }),
  play: CommentMenuByOthersAsOwner.play,
};

export const CommentPost: Story = {
  name: 'コメント投稿',
  beforeEach: () => createMockFetch({ comments: sampleComments }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const textarea = await canvas.findByRole('textbox', { name: 'コメントを入力' });
    await user.type(textarea, '新しく投稿するコメント');
    await user.click(await canvas.findByRole('button', { name: 'コメントする' }));

    // submitComment は POST の応答で true（取り直しは待たない）。submitDraft はその時に下書きを消し、
    // 新しいコメントは取り直しが届いた時に一覧へ出る。
    // canvas 全体の findByText だと入力欄の文字に先に当たり、再取得を待たず assert してしまう。
    // storybook/test の expect 自体は再試行しないため、下書きの消去を waitFor で待つ。
    // 入力欄は CodeMirror（contenteditable）なので、value ではなく中の文字で見る
    await waitFor(() => expect(textarea.textContent).not.toContain('新しく投稿するコメント'));

    const commentList = await waitFor(() => {
      const list = canvasElement.querySelector('[data-activity-feed]');
      if (!list) throw new Error('comment list not ready');
      return list as HTMLElement;
    });
    await expect(
      within(commentList).findByText('新しく投稿するコメント'),
    ).resolves.toBeInTheDocument();
  },
};

export const CommentPostWithCtrlEnter: Story = {
  name: 'コメント投稿（Ctrl+Enter）',
  beforeEach: () => createMockFetch({ comments: sampleComments }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const textarea = await canvas.findByRole('textbox', { name: 'コメントを入力' });
    await user.type(textarea, 'キーで投稿するコメント');
    await user.keyboard('{Control>}{Enter}{/Control}');

    // 下書きの消去を待つ（CommentPost と同じ理由で waitFor）
    await waitFor(() => expect(textarea.textContent).not.toContain('キーで投稿するコメント'));
    const commentList = await waitFor(() => {
      const list = canvasElement.querySelector('[data-activity-feed]');
      if (!list) throw new Error('comment list not ready');
      return list as HTMLElement;
    });
    await expect(
      within(commentList).findByText('キーで投稿するコメント'),
    ).resolves.toBeInTheDocument();
    // 送信中もフォーカスは入力欄に残り、続けて打てる
    await waitFor(() =>
      expect(textarea.closest('.cm-editor')!.contains(document.activeElement)).toBe(true),
    );
  },
};

/** POST が通ったら、一覧の取り直しが止まっていても入力欄は空で打てる。次の投稿に前の本文が混ざらない */
export const CommentPostWhileRefetchStalls: Story = {
  name: 'コメント投稿（取り直しが止まっている間）',
  beforeEach: () =>
    createMockFetch({ comments: sampleComments, stallRefetchAfterCommentPost: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const textarea = await canvas.findByRole('textbox', { name: 'コメントを入力' });
    await user.type(textarea, 'キーで投稿するコメント');
    await user.keyboard('{Control>}{Enter}{/Control}');

    // 取り直しを待たずに、下書きが消えて読み取り専用が解ける。フォーカスは入力欄のまま
    await waitFor(() => expect(textarea.textContent).not.toContain('キーで投稿するコメント'));
    await waitFor(() => expect(textarea.getAttribute('aria-readonly')).toBeNull());
    await expect(textarea.closest('.cm-editor')!.contains(document.activeElement)).toBe(true);

    await user.keyboard('次');
    await waitFor(() => expect(textarea.textContent).toBe('次'));
    await user.keyboard('{Control>}{Enter}{/Control}');

    await waitFor(() => expect(postedCommentBodies).toEqual(['キーで投稿するコメント', '次']));
  },
};

const sampleActivity = (
  id: string,
  created_at: string,
  event_type: string,
  payload: Record<string, unknown>,
) => ({ id, created_at, event_type, payload, user: { id: 'user-alpha', name: 'yupix' } });

export const ActivityTimeline: Story = {
  name: 'アクティビティ（1 本のタイムライン）',
  beforeEach: () =>
    createMockFetch({
      comments: sampleComments,
      activities: [
        sampleActivity('a4', '2026-06-12T05:03:00Z', 'status_changed', {
          from: 'Todo',
          to: 'Done',
        }),
        sampleActivity('a3', '2026-06-12T04:58:00Z', 'forge_pull_request_linked', {
          number: 1065,
          title: 'サインイン画面の修正',
          html_url: 'https://github.com/acme/backend/pull/1065',
          source: 'manual',
        }),
        sampleActivity('a2', '2026-06-01T01:13:00Z', 'priority_changed', {
          from: 'medium',
          to: 'high',
        }),
        sampleActivity('a1', '2026-06-01T01:12:00Z', 'task_created', {}),
      ],
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('タスクを作成')).resolves.toBeInTheDocument();

    // 古い順の 1 本に並ぶ。作成の履歴はコメントより前、ステータスの変更は後
    const feed = canvasElement.querySelector('[data-activity-feed]') as HTMLElement;
    const text = feed.textContent ?? '';
    await expect(text.indexOf('タスクを作成')).toBeLessThan(text.indexOf('最初のコメントです'));
    await expect(text.indexOf('最初のコメントです')).toBeLessThan(text.indexOf('ステータス'));
    // 優先度は内部の値を出さない
    await expect(text).not.toContain('medium');
  },
};

export const ActivityTimelineFilter: Story = {
  name: 'アクティビティ（絞り込み）',
  beforeEach: () =>
    createMockFetch({
      comments: sampleComments,
      activities: [
        sampleActivity('a4', '2026-06-12T05:03:00Z', 'status_changed', {
          from: 'Todo',
          to: 'Done',
        }),
        sampleActivity('a3', '2026-06-12T04:58:00Z', 'forge_pull_request_linked', {
          number: 1065,
          title: 'サインイン画面の修正',
          html_url: 'https://github.com/acme/backend/pull/1065',
          source: 'manual',
        }),
        sampleActivity('a2', '2026-06-01T01:13:00Z', 'priority_changed', {
          from: 'medium',
          to: 'high',
        }),
        sampleActivity('a1', '2026-06-01T01:12:00Z', 'task_created', {}),
      ],
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(canvas.findByText('タスクを作成')).resolves.toBeInTheDocument();
    const feed = canvasElement.querySelector('[data-activity-feed]') as HTMLElement;

    await user.click(canvas.getByRole('button', { name: /アクティビティの絞り込み/ }));
    await user.click(await canvas.findByRole('menuitemradio', { name: 'コメント' }));
    await waitFor(() => expect(feed.textContent).not.toContain('タスクを作成'));
    await expect(feed.textContent).toContain('最初のコメントです');
  },
};

export const CommentPostRejected: Story = {
  name: 'コメント投稿拒否（403）',
  beforeEach: () =>
    createMockFetch({
      comments: sampleComments,
      rejectCommentPost: { status: 403, message: 'forbidden' },
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const textarea = await canvas.findByRole('textbox', { name: 'コメントを入力' });
    await user.type(textarea, '拒否されるコメント');
    await user.click(canvas.getByRole('button', { name: 'コメントする' }));

    // 拒否理由（サーバの message）を拒まれた通りに表示し、下書きは残す
    await expect(
      canvas.findByText('コメントを投稿できませんでした（forbidden）'),
    ).resolves.toBeInTheDocument();
    await expect(textarea.textContent).toContain('拒否されるコメント');
  },
};

export const CommentsListError: Story = {
  name: 'コメント一覧エラー（ページ本体は生きる）',
  beforeEach: () => createMockFetch({ rejectCommentsList: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    // コメント節の中だけで倒れ、タスク詳細本体は表示され続ける
    await expect(canvas.findByText('コメントを読み込めませんでした')).resolves.toBeInTheDocument();
    await expect(canvas.getByRole('heading', { name: 'OAuth 対応を実装する' })).toBeInTheDocument();
    // 一覧が読めなくても書く導線（投稿フォーム）と再試行は残る
    await expect(canvas.getByRole('textbox', { name: 'コメントを入力' })).toBeInTheDocument();
    await expect(canvas.getByRole('button', { name: '再試行' })).toBeInTheDocument();
  },
};
