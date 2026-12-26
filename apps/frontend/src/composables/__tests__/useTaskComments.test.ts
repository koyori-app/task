import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { defineComponent, ref, type MaybeRefOrGetter } from 'vue';
import { mount, flushPromises } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient, onlineManager } from '@tanstack/vue-query';
import type { paths } from '@/generated/api';
import { useTaskComments } from '../useTaskComments';
import { useTaskActivities } from '../useTaskActivities';

const TASK_SEQ_KEY = 'ENG-1';
const OTHER_TASK_SEQ_KEY = 'ENG-2';

// vi.mock の factory から参照するため hoisted に置く
const { control, requestLog, fetchMock } = vi.hoisted(() => {
  const TASK_SEQ_KEY = 'ENG-1';

  function jsonResponse(body: unknown, status = 200) {
    return new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  }

  // 応答モードをテストごとに切り替える。reject は API 拒否 ({ message }) を返す
  const control: {
    listMode: 'success' | 'error';
    threads: Record<string, unknown>[];
    rejectPost?: { status: number; message: string };
    rejectPut?: { status: number; message: string };
    rejectDelete?: { status: number; message: string };
    /** 在る間は一覧の GET の応答をこれの解決まで待たせる */
    listGate?: Promise<void>;
    /** 在る間は POST の応答をこれの解決まで待たせる */
    postGate?: Promise<void>;
    /** 在る間は PUT・DELETE の応答をこれの解決まで待たせる */
    writeGate?: Promise<void>;
    /** true の間はどの要求も通信エラー（オフライン）で落とす */
    networkDown?: boolean;
    /** POST の応答を返す直前に呼ぶ */
    onPost?: () => void;
  } = { listMode: 'success', threads: [] };

  const requestLog: { method: string; url: string; body?: unknown }[] = [];

  const fetchMock = async (input: Request) => {
    const url = input.url;
    const method = input.method.toUpperCase();
    if (control.networkDown) throw new TypeError('Failed to fetch');
    const entry: { method: string; url: string; body?: unknown } = { method, url };
    if (method === 'POST' || method === 'PUT') entry.body = await input.clone().json();
    requestLog.push(entry);

    if (method === 'GET' && url.includes('/activities')) {
      return jsonResponse({ activities: [] });
    }
    if (method === 'GET' && url.endsWith(`/tasks/${TASK_SEQ_KEY}/comments`)) {
      if (control.listGate) await control.listGate;
      if (control.listMode === 'error') return jsonResponse({ message: 'boom' }, 500);
      return jsonResponse({ comments: control.threads });
    }
    // 移った先のタスクのコメントは空
    if (method === 'GET' && url.endsWith('/tasks/ENG-2/comments')) {
      return jsonResponse({ comments: [] });
    }
    if (method === 'POST' && url.endsWith(`/tasks/${TASK_SEQ_KEY}/comments`)) {
      if (control.postGate) await control.postGate;
      if (control.rejectPost) {
        return jsonResponse({ message: control.rejectPost.message }, control.rejectPost.status);
      }
      control.onPost?.();
      return jsonResponse(
        {
          id: 'c-new',
          task_id: 'task-1',
          user_id: 'user-1',
          body: (entry.body as { body: string }).body,
          parent_comment_id: (entry.body as { parent_comment_id?: string | null })
            .parent_comment_id,
          created_at: '2026-08-20T00:00:00Z',
          updated_at: '2026-08-20T00:00:00Z',
        },
        201,
      );
    }
    if (method === 'PUT' && /\/comments\/[^/]+\/visibility$/.test(url)) {
      if (control.writeGate) await control.writeGate;
      if (control.rejectPut) {
        return jsonResponse({ message: control.rejectPut.message }, control.rejectPut.status);
      }
      return jsonResponse({ members_only: (entry.body as { members_only: boolean }).members_only });
    }
    if (method === 'PUT' && /\/comments\/[^/]+$/.test(url)) {
      if (control.writeGate) await control.writeGate;
      if (control.rejectPut) {
        return jsonResponse({ message: control.rejectPut.message }, control.rejectPut.status);
      }
      return jsonResponse({
        id: url.split('/').pop(),
        task_id: 'task-1',
        user_id: 'user-1',
        body: (entry.body as { body: string }).body,
        parent_comment_id: null,
        created_at: '2026-08-20T00:00:00Z',
        updated_at: '2026-08-20T01:00:00Z',
      });
    }
    if (method === 'DELETE' && /\/comments\/[^/]+$/.test(url)) {
      if (control.writeGate) await control.writeGate;
      if (control.rejectDelete) {
        return jsonResponse({ message: control.rejectDelete.message }, control.rejectDelete.status);
      }
      // 本番の delete_comment は soft-delete: 行は残り、一覧では
      // is_deleted=true / body=null になる（comment_body が None を返す）。
      // モックも同じ形に倒し、削除済み表示経路を invalidate 後の一覧で踏めるようにする
      const cid = url.split('/').pop();
      for (const thread of control.threads) {
        if (thread.id === cid) {
          thread.is_deleted = true;
          thread.body = null;
        }
        for (const reply of (thread.replies as Record<string, unknown>[] | undefined) ?? []) {
          if (reply.id === cid) {
            reply.is_deleted = true;
            reply.body = null;
          }
        }
      }
      return new Response(null, { status: 204 });
    }
    return jsonResponse({ message: 'not found' }, 404);
  };

  return { control, requestLog, fetchMock };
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

const sampleUser = { id: 'user-1', name: '田中太郎' };

function sampleThread(id: string, body: string, replies: Record<string, unknown>[] = []) {
  return {
    id,
    body,
    is_deleted: false,
    created_at: '2026-08-19T00:00:00Z',
    updated_at: '2026-08-19T00:00:00Z',
    user: sampleUser,
    replies,
  };
}

describe('useTaskComments', () => {
  let queryClient: QueryClient;
  let comments: ReturnType<typeof useTaskComments>;

  function mountHost(taskId: MaybeRefOrGetter<string> = TASK_SEQ_KEY) {
    const Host = defineComponent({
      setup() {
        comments = useTaskComments({
          tenantId: 'tenant-1',
          projectId: 'project-1',
          taskId,
        });
        // 履歴も一緒に開く。invalidate は表示中のクエリしか取り直さないので、
        // 「コメントを操作したら履歴も取り直す」の配線はこの形でしか確かめられない
        useTaskActivities({
          tenantId: 'tenant-1',
          projectId: 'project-1',
          taskId: TASK_SEQ_KEY,
        });
        return () => null;
      },
    });
    return mount(Host, {
      global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    });
  }

  beforeEach(() => {
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    control.listMode = 'success';
    control.threads = [];
    control.rejectPost = undefined;
    control.rejectPut = undefined;
    control.rejectDelete = undefined;
    control.listGate = undefined;
    control.postGate = undefined;
    control.writeGate = undefined;
    control.networkDown = undefined;
    control.onPost = undefined;
    requestLog.length = 0;
  });

  afterEach(() => {
    onlineManager.setOnline(true);
  });

  it('一覧を取得して threads として公開する', async () => {
    control.threads = [sampleThread('c-1', '最初のコメント')];
    mountHost();
    await flushPromises();

    expect(comments.commentsLoading.value).toBe(false);
    expect(comments.commentsError.value).toBe(false);
    expect(comments.threads.value).toHaveLength(1);
    expect(comments.threads.value[0].body).toBe('最初のコメント');
  });

  it('一覧の取得失敗は commentsError として公開する（threads は空のまま）', async () => {
    control.listMode = 'error';
    mountHost();
    await flushPromises();

    expect(comments.commentsError.value).toBe(true);
    expect(comments.threads.value).toEqual([]);
  });

  it('投稿は POST body を送り、成功で true を返して一覧を取り直す', async () => {
    mountHost();
    await flushPromises();

    control.threads = [sampleThread('c-new', '新しいコメント')];
    const posted = await comments.submitComment('新しいコメント');
    await flushPromises();

    expect(posted).toBe(true);
    const post = requestLog.find((r) => r.method === 'POST');
    expect(post?.body).toEqual({
      body: '新しいコメント',
      parent_comment_id: null,
      members_only: false,
    });
    // invalidate による取り直しで新しい一覧が threads へ反映される
    expect(comments.threads.value.map((t) => t.id)).toEqual(['c-new']);
  });

  /** 結果が出たかを、待たずに見られるようにする（出ないまま止まる経路を await で固めない） */
  function track<T>(promise: Promise<T>) {
    const state: { settled: boolean; value?: T } = { settled: false };
    void promise.then((value) => {
      state.settled = true;
      state.value = value;
    });
    return state;
  }

  it('投稿は POST の応答で true を返し、一覧の取り直しを待たない', async () => {
    mountHost();
    await flushPromises();

    // 一覧の取り直しを止めたままにする
    let release!: () => void;
    control.listGate = new Promise<void>((resolve) => (release = resolve));
    control.threads = [sampleThread('c-new', '新しいコメント')];
    const posting = track(comments.submitComment('新しいコメント'));
    expect(comments.submitPending.value).toBe(true);
    await flushPromises();

    expect(posting).toEqual({ settled: true, value: true });
    expect(comments.submitPending.value).toBe(false);

    // 取り直しが進めば一覧に出る
    release();
    await flushPromises();
    expect(comments.threads.value.map((t) => t.id)).toEqual(['c-new']);
  });

  it('投稿の後の一覧の取り直しが失敗しても、投稿は成功として返す', async () => {
    mountHost();
    await flushPromises();

    control.listMode = 'error';
    await expect(comments.submitComment('新しいコメント')).resolves.toBe(true);
    await flushPromises();
    expect(comments.submitError.value).toBe(null);
    expect(comments.submitPending.value).toBe(false);
  });

  it('投稿の応答の時点でオフラインなら、取り直しは止まったまま投稿は返り、復帰で一覧に出る', async () => {
    mountHost();
    await flushPromises();

    control.threads = [sampleThread('c-new', '新しいコメント')];
    control.onPost = () => onlineManager.setOnline(false);
    const posting = track(comments.submitComment('新しいコメント'));
    await flushPromises();

    expect(posting).toEqual({ settled: true, value: true });
    expect(comments.submitPending.value).toBe(false);
    expect(comments.threads.value).toEqual([]);

    onlineManager.setOnline(true);
    await vi.waitFor(() => expect(comments.threads.value.map((t) => t.id)).toEqual(['c-new']));
  });

  describe('オフラインで送る（復帰を待たずに失敗にする）', () => {
    beforeEach(() => {
      onlineManager.setOnline(false);
      control.networkDown = true;
    });

    it('投稿は false を返し、submitError を出す', async () => {
      mountHost();
      await flushPromises();

      const posting = track(comments.submitComment('オフラインの投稿'));
      await flushPromises();

      expect(posting).toEqual({ settled: true, value: false });
      expect(comments.submitError.value).toContain('コメントを投稿できませんでした');
      expect(comments.submitPending.value).toBe(false);
    });

    /** 一覧を読み終えてから回線を切る。失敗は一覧にあるコメントの中に出すので、一覧が要る */
    async function mountLoadedThenOffline() {
      onlineManager.setOnline(true);
      control.networkDown = false;
      mountHost();
      await flushPromises();
      onlineManager.setOnline(false);
      control.networkDown = true;
    }

    it('編集は false を返し、updateError を出す', async () => {
      control.threads = [sampleThread('c-1', '元の本文')];
      await mountLoadedThenOffline();

      const saving = track(comments.updateComment('c-1', '直した本文'));
      await flushPromises();

      expect(saving).toEqual({ settled: true, value: false });
      expect(comments.commentOperations.value['c-1'].updateError).toContain(
        'コメントを更新できませんでした',
      );
      expect(comments.commentOperations.value['c-1'].updating).toBe(false);
    });

    it('削除は false を返し、deleteError を出す', async () => {
      control.threads = [sampleThread('c-1', '消すコメント')];
      await mountLoadedThenOffline();

      const deleting = track(comments.deleteComment('c-1'));
      await flushPromises();

      expect(deleting).toEqual({ settled: true, value: false });
      expect(comments.commentOperations.value['c-1'].deleteError).toContain(
        'コメントを削除できませんでした',
      );
      expect(comments.commentOperations.value['c-1'].deleting).toBe(false);
    });
  });

  it('返信は parent_comment_id を付けて POST する', async () => {
    control.threads = [sampleThread('c-1', '親コメント')];
    mountHost();
    await flushPromises();

    const posted = await comments.submitComment('返信です', 'c-1');
    await flushPromises();

    expect(posted).toBe(true);
    const post = requestLog.find((r) => r.method === 'POST');
    expect(post?.body).toEqual({ body: '返信です', parent_comment_id: 'c-1', members_only: false });
  });

  it('投稿が API に拒否されたら false を返し、サーバの message を拒まれた通りに見せる', async () => {
    control.rejectPost = { status: 403, message: 'forbidden' };
    mountHost();
    await flushPromises();

    const posted = await comments.submitComment('拒否されるコメント');

    expect(posted).toBe(false);
    expect(comments.submitError.value).toBe('コメントを投稿できませんでした（forbidden）');
    // 新規投稿の失敗は返信側のエラーには入らない
    expect(comments.replyErrors.value).toEqual({});
  });

  it('返信が API に拒否されたら replyErrors に対象スレッドの分を入れる（submitError には入れない）', async () => {
    control.threads = [sampleThread('c-1', '親コメント')];
    control.rejectPost = { status: 400, message: 'thread deleted' };
    mountHost();
    await flushPromises();

    const posted = await comments.submitComment('返信です', 'c-1');

    expect(posted).toBe(false);
    expect(comments.replyErrors.value).toEqual({
      'c-1': '返信を投稿できませんでした（thread deleted）',
    });
    expect(comments.submitError.value).toBe(null);
  });

  describe.each([
    ['新規投稿', undefined],
    ['返信', 'c-1'],
  ])('%sの失敗と別のタスクへの移動', (_, parentId) => {
    /** 失敗の表示先をまとめて見る */
    const errors = () => ({
      submit: comments.submitError.value,
      replies: comments.replyErrors.value,
    });
    const noErrors = { submit: null, replies: {} };
    const failed = parentId
      ? { submit: null, replies: { [parentId]: '返信を投稿できませんでした（boom）' } }
      : { submit: 'コメントを投稿できませんでした（boom）', replies: {} };
    /** 投稿の応答を止めて送る。戻り値を呼ぶと失敗が届く */
    async function submitHeld() {
      let release!: () => void;
      control.postGate = new Promise<void>((resolve) => (release = resolve));
      const posting = comments.submitComment('本文', parentId);
      await flushPromises();
      return async () => {
        release();
        // 下書きを元の宛先に残すため、戻り値は失敗のまま
        await expect(posting).resolves.toBe(false);
        await flushPromises();
      };
    }

    beforeEach(() => {
      control.threads = [sampleThread('c-1', '親コメント')];
      control.rejectPost = { status: 500, message: 'boom' };
    });

    it('失敗してから移ったら移った先には出さず、戻るとまた出す', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      await comments.submitComment('本文', parentId);
      expect(errors()).toEqual(failed);

      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      expect(errors()).toEqual(noErrors);

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(errors()).toEqual(failed);
    });

    it('移った先で失敗が届いても、元のタスクへ戻ると出す', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      const fail = await submitHeld();
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      await fail();
      expect(errors()).toEqual(noErrors);

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(errors()).toEqual(failed);
    });

    it('画面を閉じた後に失敗が届いても、同じタスクを開き直すと出す', async () => {
      const host = mountHost();
      await flushPromises();
      const fail = await submitHeld();
      host.unmount();
      await fail();

      mountHost(OTHER_TASK_SEQ_KEY);
      await flushPromises();
      expect(errors()).toEqual(noErrors);
      mountHost();
      await flushPromises();
      expect(errors()).toEqual(failed);
    });

    it('同じ宛先へ送り直して成功すると、true を返して失敗を消す', async () => {
      mountHost();
      await flushPromises();
      await comments.submitComment('本文', parentId);
      expect(errors()).toEqual(failed);

      control.rejectPost = undefined;
      await expect(comments.submitComment('本文', parentId)).resolves.toBe(true);
      expect(errors()).toEqual(noErrors);
    });

    it.each([
      ['移った先にはエラーを出さない', [OTHER_TASK_SEQ_KEY], noErrors],
      ['元のタスクへ戻っていればエラーを出す', [OTHER_TASK_SEQ_KEY, TASK_SEQ_KEY], failed],
    ])('移ってから失敗したとき、%s', async (_name, moves, expected) => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      const fail = await submitHeld();
      expect(comments.submitPending.value).toBe(true);
      for (const id of moves) {
        taskId.value = id;
        await flushPromises();
        // 進行中なのは移る前のタスクへの投稿だけ
        expect(comments.submitPending.value).toBe(id === TASK_SEQ_KEY);
      }

      await fail();
      expect(errors()).toEqual(expected);
    });
  });

  it('新規と返信の失敗は別々に残り、閉じた分だけ消える', async () => {
    control.threads = [sampleThread('c-1', '親1'), sampleThread('c-2', '親2')];
    control.rejectPost = { status: 500, message: 'boom' };
    mountHost();
    await flushPromises();
    await comments.submitComment('返信です', 'c-1');
    await comments.submitComment('返信です', 'c-2');
    await comments.submitComment('新規です');
    expect(Object.keys(comments.replyErrors.value)).toEqual(['c-1', 'c-2']);

    comments.dismissReplyError('c-1');
    expect(Object.keys(comments.replyErrors.value)).toEqual(['c-2']);
    expect(comments.submitError.value).not.toBeNull();

    comments.dismissSubmitError();
    expect(comments.submitError.value).toBeNull();
    expect(Object.keys(comments.replyErrors.value)).toEqual(['c-2']);
  });

  it('一覧に無いスレッドへの返信の失敗は出さない', async () => {
    control.rejectPost = { status: 400, message: 'thread deleted' };
    mountHost();
    await flushPromises();
    await expect(comments.submitComment('返信です', 'c-gone')).resolves.toBe(false);
    expect(comments.replyErrors.value).toEqual({});
    expect(comments.submitError.value).toBeNull();
  });

  it('編集は PUT body を送り、成功で true を返して一覧を取り直す', async () => {
    control.threads = [sampleThread('c-1', '元の本文')];
    mountHost();
    await flushPromises();

    control.threads = [sampleThread('c-1', '直した本文')];
    const saved = await comments.updateComment('c-1', '直した本文');
    await flushPromises();

    expect(saved).toBe(true);
    // 成功の後は、処理中も失敗も残さない
    expect(comments.commentOperations.value).toEqual({});
    const put = requestLog.find((r) => r.method === 'PUT');
    expect(put?.url.endsWith('/comments/c-1')).toBe(true);
    expect(put?.body).toEqual({ body: '直した本文' });
    expect(comments.threads.value[0].body).toBe('直した本文');
  });

  it('編集が API に拒否されたら false を返し、サーバの message を見せる', async () => {
    control.threads = [sampleThread('c-1', '元の本文')];
    control.rejectPut = { status: 403, message: 'not your comment' };
    mountHost();
    await flushPromises();

    const saved = await comments.updateComment('c-1', '直した本文');

    expect(saved).toBe(false);
    // 処理中は消えるが、失敗は対象のコメントの分として残る
    expect(comments.commentOperations.value).toEqual({
      'c-1': {
        updating: false,
        deleting: false,
        visibilityPending: false,
        updateError: 'コメントを更新できませんでした（not your comment）',
        deleteError: null,
        visibilityError: null,
      },
    });
  });

  it('削除は DELETE を送り、成功で true を返して一覧を取り直す（soft-delete の形で残る）', async () => {
    control.threads = [sampleThread('c-1', '消すコメント')];
    mountHost();
    await flushPromises();

    const deleted = await comments.deleteComment('c-1');
    await flushPromises();

    expect(deleted).toBe(true);
    expect(comments.commentOperations.value).toEqual({});
    const del = requestLog.find((r) => r.method === 'DELETE');
    expect(del?.url.endsWith('/comments/c-1')).toBe(true);
    // 本番は行を消さず soft-delete するため、取り直した一覧にも
    // is_deleted=true / body=null の形で残る（削除済み表示経路の前提）
    expect(comments.threads.value).toHaveLength(1);
    expect(comments.threads.value[0].is_deleted).toBe(true);
    expect(comments.threads.value[0].body).toBe(null);
  });

  // backend はコメントの追加・編集・削除でも task_activities を積む。
  // 取り直さないとアクティビティ欄だけが古いまま残る
  it('コメントを投稿したら履歴も取り直す', async () => {
    mountHost();
    await flushPromises();
    const activityRequests = () =>
      requestLog.filter((r) => r.method === 'GET' && r.url.includes('/activities')).length;
    const before = activityRequests();
    expect(before).toBeGreaterThan(0);

    await comments.submitComment('新しいコメント');
    await flushPromises();

    expect(activityRequests()).toBeGreaterThan(before);
  });

  it('削除が API に拒否されたら false を返し、サーバの message を見せる', async () => {
    control.threads = [sampleThread('c-1', '消せないコメント')];
    control.rejectDelete = { status: 409, message: 'conflict' };
    mountHost();
    await flushPromises();

    const deleted = await comments.deleteComment('c-1');

    expect(deleted).toBe(false);
    expect(comments.commentOperations.value).toEqual({
      'c-1': {
        updating: false,
        deleting: false,
        visibilityPending: false,
        updateError: null,
        deleteError: 'コメントを削除できませんでした（conflict）',
        visibilityError: null,
      },
    });
  });

  it('削除の 403 は、投稿者とテナントのオーナー・Admin だけと明記する', async () => {
    control.threads = [sampleThread('c-1', '消せないコメント')];
    control.rejectDelete = { status: 403, message: 'forbidden' };
    mountHost();
    await flushPromises();

    await comments.deleteComment('c-1');

    expect(comments.commentOperations.value['c-1'].deleteError).toBe(
      'コメントを削除できるのは、投稿者とテナントのオーナー・Admin だけです。',
    );
  });

  it('削除が 500 のときは、サーバの message を見せる', async () => {
    control.threads = [sampleThread('c-1', '消せないコメント')];
    control.rejectDelete = { status: 500, message: 'boom' };
    mountHost();
    await flushPromises();

    await comments.deleteComment('c-1');

    expect(comments.commentOperations.value['c-1'].deleteError).toBe(
      'コメントを削除できませんでした（boom）',
    );
  });

  describe.each([
    {
      name: '編集',
      send: () => comments.updateComment('c-1', '直した本文'),
      reject: () => (control.rejectPut = { status: 500, message: 'boom' }),
      message: () => comments.commentOperations.value['c-1']?.updateError ?? null,
      expected: 'コメントを更新できませんでした（boom）',
    },
    {
      name: '削除',
      send: () => comments.deleteComment('c-1'),
      reject: () => (control.rejectDelete = { status: 500, message: 'boom' }),
      message: () => comments.commentOperations.value['c-1']?.deleteError ?? null,
      expected: 'コメントを削除できませんでした（boom）',
    },
    {
      name: '表示制限の変更',
      send: () => comments.setCommentVisibility('c-1', true),
      reject: () => (control.rejectPut = { status: 500, message: 'boom' }),
      message: () => comments.commentOperations.value['c-1']?.visibilityError ?? null,
      expected: '表示制限を変更できませんでした（boom）',
    },
    {
      name: '削除（403）',
      send: () => comments.deleteComment('c-1'),
      reject: () => (control.rejectDelete = { status: 403, message: 'forbidden' }),
      message: () => comments.commentOperations.value['c-1']?.deleteError ?? null,
      expected: 'コメントを削除できるのは、投稿者とテナントのオーナー・Admin だけです。',
    },
  ])('$name の失敗をタスクごとに持つ', ({ send, reject, message, expected }) => {
    /** 応答を止めて送る。戻り値を呼ぶと失敗が届く */
    async function sendHeld() {
      let release!: () => void;
      control.writeGate = new Promise<void>((resolve) => (release = resolve));
      const sending = send();
      await flushPromises();
      return async () => {
        release();
        await expect(sending).resolves.toBe(false);
        await flushPromises();
      };
    }

    beforeEach(() => {
      control.threads = [sampleThread('c-1', '元の本文')];
      reject();
    });

    it('移った先で失敗が届いたら移った先には出さず、元のタスクへ戻ると出す', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      const fail = await sendHeld();
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      await fail();
      expect(comments.commentOperations.value).toEqual({});

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(message()).toBe(expected);
    });

    it('画面を閉じた後に失敗が届いても、同じタスクを開き直すと出す', async () => {
      const host = mountHost();
      await flushPromises();
      const fail = await sendHeld();
      host.unmount();
      await fail();

      mountHost();
      await flushPromises();
      expect(message()).toBe(expected);
    });

    it('別のタスクで別のコメントを編集・削除しても、元のタスクの失敗は消えない', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      await send();
      expect(message()).toBe(expected);

      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      await comments.updateComment('c-9', '別のタスクのコメント');
      await comments.deleteComment('c-9');

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(message()).toBe(expected);
    });
  });

  it('同じコメントの編集の応答待ちの間は、2 回目を送らず false を返す', async () => {
    control.threads = [sampleThread('c-1', '元の本文')];
    mountHost();
    await flushPromises();
    let release!: () => void;
    control.writeGate = new Promise<void>((resolve) => (release = resolve));

    const first = comments.updateComment('c-1', '1 回目');
    await flushPromises();
    expect(comments.commentOperations.value['c-1'].updating).toBe(true);
    await expect(comments.updateComment('c-1', '2 回目')).resolves.toBe(false);
    // 別のコメントは止めない
    expect(comments.commentOperations.value['c-2']).toBeUndefined();

    release();
    await expect(first).resolves.toBe(true);
    expect(requestLog.filter((r) => r.method === 'PUT')).toHaveLength(1);
  });

  it('編集・削除の失敗は、そのコメントの分だけ閉じられる', async () => {
    control.threads = [sampleThread('c-1', '元の本文', [sampleThread('r-1', '返信')])];
    control.rejectPut = { status: 500, message: 'boom' };
    control.rejectDelete = { status: 500, message: 'boom' };
    mountHost();
    await flushPromises();
    await comments.updateComment('c-1', '直した本文');
    await comments.deleteComment('c-1');
    await comments.updateComment('r-1', '直した返信');

    comments.clearUpdateError('c-1');
    expect(comments.commentOperations.value['c-1'].updateError).toBeNull();
    expect(comments.commentOperations.value['c-1'].deleteError).not.toBeNull();
    // スレッドの中の返信の分も出す
    expect(comments.commentOperations.value['r-1'].updateError).not.toBeNull();

    comments.clearDeleteError('c-1');
    expect(comments.commentOperations.value['c-1']).toBeUndefined();
  });
});
