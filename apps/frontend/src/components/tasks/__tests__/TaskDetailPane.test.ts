import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, nextTick, ref } from 'vue';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import type { components } from '@/generated/api';

type TaskDetail = components['schemas']['TaskDetailResponse'];

const task: TaskDetail = {
  assignees: [],
  created_at: '2026-07-16T00:00:00Z',
  custom_field_values: [],
  reactions: [],
  attachments: [],
  id: 'task-id',
  is_archived: false,
  labels: [],
  priority: 'Medium',
  progress_pct: 30,
  project_id: 'project-id',
  seq_id: 42,
  status_id: 'status-id',
  title: 'ペイン用タスク',
  updated_at: '2026-07-16T00:00:00Z',
  // 説明の KFM 描画のテストで差し替える
  description: null as string | null,
};

const confirmDelete = vi.fn();
const deleteErrorRef = ref<string | null>(null);
const dismissDeleteError = vi.fn(() => {
  deleteErrorRef.value = null;
});
const saveFailuresRef = ref<{ field: string; message: string }[]>([]);
const dismissSaveFailure = vi.fn((field: string) => {
  saveFailuresRef.value = saveFailuresRef.value.filter((failure) => failure.field !== field);
});
const notFoundRef = ref(false);
const onChangeParent = vi.fn();
const onSaveDescription = vi.fn();
const savedFieldRef = ref<string | null>(null);
// 既定は未解決（他のテストで取得を走らせない）。似ているタスクのテストだけ値を入れる
const resolvedIds = {
  tenantId: ref<string | undefined>(undefined),
  projectId: ref<string | undefined>(undefined),
};
// useTaskDetail に渡された引数を捕捉し、onAfterDelete などの配線を検証する。
let capturedParams: {
  tenantDisplayId: () => string;
  projectKey: () => string;
  taskId: () => string;
  onAfterDelete?: (listHref: string) => void;
} | null = null;

vi.mock('@/composables/useTaskDetail', () => ({
  useTaskDetail: vi.fn((params) => {
    capturedParams = params;
    return {
      tenantId: resolvedIds.tenantId,
      projectId: resolvedIds.projectId,
      displayTask: computed(() => task),
      statuses: computed(() => []),
      projectLabels: computed(() => []),
      selectedStatusId: ref(task.status_id),
      statusUpdating: computed(() => false),
      statusError: ref(null),
      labelsUpdating: computed(() => false),
      labelsError: ref(null),
      parentUpdating: computed(() => false),
      parentError: ref(null),
      onChangeParent,
      fieldUpdating: computed(() => ({})),
      fieldErrors: ref({}),
      savedField: savedFieldRef,
      isLoading: computed(() => false),
      isNotFound: notFoundRef,
      isError: computed(() => false),
      onStatusChange: vi.fn(),
      onSaveTitle: vi.fn(),
      onSaveDescription,
      onSaveProgressPct: vi.fn(),
      onSaveSoftDeadline: vi.fn(),
      onSaveHardDeadline: vi.fn(),
      onSaveLabels: vi.fn(),
      deleteError: deleteErrorRef,
      dismissDeleteError,
      saveFailures: saveFailuresRef,
      dismissSaveFailure,
      deletePending: computed(() => false),
      confirmDelete,
    };
  }),
}));

import TaskDetailPane from '../TaskDetailPane.vue';
import TaskDescriptionHistory from '../TaskDescriptionHistory.vue';
import TaskBlockingPanel from '../TaskBlockingPanel.vue';
import TaskDetailHub from '../TaskDetailHub.vue';
import TaskSubtaskPanel from '../TaskSubtaskPanel.vue';
import { failEndpoints } from '@/test-setup/failing-endpoints';

enableAutoUnmount(afterEach);

/** 説明の KFM 描画はサーバへ投げる。宛先はここだけで持つ。 */
const RENDER_DESCRIPTION_PATH = '/internal/render-description';

beforeEach(() => {
  // コメント欄が auth store（下書きの持ち主）を読む
  setActivePinia(createPinia());
  // ログイン中の利用者の取得は通信の失敗で答え、未ログインに倒す。通信を見る試験は自分の fetch に差し替える
  failEndpoints('/api/v1/auth/me');
});

afterEach(() => {
  vi.unstubAllGlobals();
});

let queryClient: QueryClient;

// ペインはアクティビティ（コメント）も説明の KFM 描画も自分で取りに行くので QueryClient が要る
function mountPane() {
  return mount(TaskDetailPane, {
    props: {
      tenantDisplayId: 'acme',
      projectKey: 'ENG',
      taskId: 'ENG-42',
    },
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
  });
}

describe('TaskDetailPane', () => {
  beforeEach(() => {
    confirmDelete.mockReset();
    deleteErrorRef.value = null;
    dismissDeleteError.mockClear();
    saveFailuresRef.value = [];
    dismissSaveFailure.mockClear();
    notFoundRef.value = false;
    capturedParams = null;
    savedFieldRef.value = null;
    task.description = null;
    resolvedIds.tenantId.value = undefined;
    resolvedIds.projectId.value = undefined;
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
  });

  it('選択タスクのタイトルを描画する', () => {
    const wrapper = mountPane();
    expect(wrapper.text()).toContain('ペイン用タスク');
  });

  it('useTaskDetail に props を getter で渡す', () => {
    mountPane();
    expect(capturedParams).not.toBeNull();
    expect(capturedParams!.tenantDisplayId()).toBe('acme');
    expect(capturedParams!.projectKey()).toBe('ENG');
    expect(capturedParams!.taskId()).toBe('ENG-42');
  });

  it('自前の閉じるボタンは描かない（閉じるのは器のオーバーレイ）', () => {
    const wrapper = mountPane();
    expect(wrapper.find('button[aria-label="詳細を閉じる"]').exists()).toBe(false);
  });

  // ペインを描くのはオーバーレイなので、ここの配線でオーバーレイを見る
  it('savedField が parent_task_id のときだけサブタスク欄へ parentSaved を渡す', async () => {
    const wrapper = mountPane();
    expect(wrapper.getComponent(TaskSubtaskPanel).props('parentSaved')).toBe(false);

    savedFieldRef.value = 'parent_task_id';
    await nextTick();
    expect(wrapper.getComponent(TaskSubtaskPanel).props('parentSaved')).toBe(true);

    savedFieldRef.value = 'priority';
    await nextTick();
    expect(wrapper.getComponent(TaskSubtaskPanel).props('parentSaved')).toBe(false);
  });

  it('サブタスク欄からの親の変更を useTaskDetail へ渡す', () => {
    onChangeParent.mockReset();
    const wrapper = mountPane();
    wrapper.getComponent(TaskSubtaskPanel).vm.$emit('change-parent', 'parent-id');
    expect(onChangeParent).toHaveBeenCalledWith('parent-id');
  });

  it('ブロック関係欄で開いたタスクを open-task として emit する', () => {
    const wrapper = mountPane();
    wrapper.getComponent(TaskBlockingPanel).vm.$emit('open', { id: 'other-id' });
    expect(wrapper.emitted('open-task')?.[0]).toEqual([{ id: 'other-id' }]);
  });

  /*
   * 分割ビューは選択がクライアント操作なので、詳細ページのような server data hook
   * （@taskId/+data.ts）が選択中タスクに追従できず、説明が素の markdown のまま
   * 出ていた。KFM をクライアントへ載せない（+417.5 KB）ため、描画はサーバの
   * /internal/render-description に置いて結果だけを取る配線にしてある。
   */
  describe('説明の KFM 描画', () => {
    it('サーバの描画結果を v-html で出す（素の markdown を出さない）', async () => {
      task.description = '# 見出し';
      const fetchMock = vi.fn(
        async (_input: RequestInfo | URL, _init?: RequestInit) =>
          new Response(JSON.stringify({ html: '<h1>見出し</h1>' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
      );
      vi.stubGlobal('fetch', fetchMock);

      const wrapper = mountPane();
      await flushPromises();

      const rendered = wrapper.get('[data-task-description-html]');
      expect(rendered.html()).toContain('<h1>見出し</h1>');
      // 記法がそのまま見えていたのが直したい症状
      expect(rendered.text()).not.toContain('# 見出し');

      // 描画元は本文と、詳細ページの +data.ts と同じ組み立ての scope（task-<UUID>）・テナント。
      // ペインはコメント・履歴・担当者も取りに行くので、順番ではなく宛先で拾う
      const call = fetchMock.mock.calls.find(([input]) => input === RENDER_DESCRIPTION_PATH);
      expect(call).toBeTruthy();
      expect(JSON.parse(call![1]!.body as string)).toEqual({
        scope: 'task-task-id',
        tenant: 'acme',
        description: '# 見出し',
        // 説明文のメンションの表（このタスクには印が無いので空）
        mentions: {},
      });
    });

    it('描画に失敗したらプレーン表示へ倒す（v-html には入れない）', async () => {
      task.description = '# 見出し';
      vi.stubGlobal(
        'fetch',
        vi.fn(async () => new Response('boom', { status: 500 })),
      );

      const wrapper = mountPane();
      await flushPromises();

      expect(wrapper.find('[data-task-description-html]').exists()).toBe(false);
      expect(wrapper.text()).toContain('# 見出し');
    });
  });

  /*
   * 説明の KEY-N は v-html の素のリンクなので、そのままだとオーバーレイの上でも詳細ページへ
   * 遷移していた（TASK-303）。器（オーバーレイ・分割ビュー）の中で開けるよう横取りする。
   */
  describe('説明の KEY-N のクリック', () => {
    async function mountWithTaskRef(href: string) {
      task.description = 'ENG-7 を見る';
      vi.stubGlobal(
        'fetch',
        vi.fn(
          async () =>
            new Response(
              JSON.stringify({ html: `<p><a href="${href}" class="kfm-task-ref">ENG-7</a></p>` }),
              { status: 200, headers: { 'Content-Type': 'application/json' } },
            ),
        ),
      );
      const wrapper = mount(TaskDetailPane, {
        props: { tenantDisplayId: 'acme', projectKey: 'ENG', taskId: 'ENG-42' },
        global: { plugins: [[VueQueryPlugin, { queryClient }]] },
        attachTo: document.body,
      });
      await flushPromises();
      return { wrapper, link: wrapper.get('a.kfm-task-ref').element };
    }

    /** vike のリンク横取りは document の click なので、そこまで届いたかも見る */
    function click(link: Element, init: MouseEventInit = {}) {
      const event = new MouseEvent('click', { bubbles: true, cancelable: true, ...init });
      const reachedDocument = vi.fn();
      document.addEventListener('click', reachedDocument);
      link.dispatchEvent(event);
      document.removeEventListener('click', reachedDocument);
      return { event, reachedDocument };
    }

    it('左クリックは遷移させず open-task-ref を emit する', async () => {
      const { wrapper, link } = await mountWithTaskRef('/acme/projects/ENG/tasks/ENG-7');
      const { event, reachedDocument } = click(link);
      expect(event.defaultPrevented).toBe(true);
      expect(reachedDocument).not.toHaveBeenCalled();
      expect(wrapper.emitted('open-task-ref')).toEqual([
        [{ projectKey: 'ENG', seqKey: 'ENG-7', href: '/acme/projects/ENG/tasks/ENG-7' }],
      ]);
    });

    it('本文の容れ物の外のカードリンクも開く', async () => {
      const { wrapper } = await mountWithTaskRef('/acme/projects/ENG/tasks/ENG-7');
      const link = document.createElement('a');
      link.className = 'kfm-task-ref';
      link.href = '/acme/projects/ENG/tasks/ENG-7';
      wrapper.element.appendChild(link);
      click(link);
      expect(wrapper.emitted('open-task-ref')?.[0]?.[0]).toMatchObject({ seqKey: 'ENG-7' });
    });

    it('別プロジェクトの KEY-N もプロジェクトを添えて渡す（扱いは器が決める）', async () => {
      const { wrapper, link } = await mountWithTaskRef('/acme/projects/OPS/tasks/OPS-3');
      click(link);
      expect(wrapper.emitted('open-task-ref')?.[0]?.[0]).toMatchObject({
        projectKey: 'OPS',
        seqKey: 'OPS-3',
      });
    });

    it.each([
      ['Cmd', { metaKey: true }],
      ['Ctrl', { ctrlKey: true }],
      ['Shift', { shiftKey: true }],
      ['中クリック', { button: 1 }],
    ])('%s 付きは横取りしない（新しいタブはブラウザの既定）', async (_, init) => {
      const { wrapper, link } = await mountWithTaskRef('/acme/projects/ENG/tasks/ENG-7');
      const { event, reachedDocument } = click(link, init);
      expect(event.defaultPrevented).toBe(false);
      expect(reachedDocument).toHaveBeenCalled();
      expect(wrapper.emitted('open-task-ref')).toBeUndefined();
    });
  });

  describe('似ているタスク', () => {
    const similarRequests: URL[] = [];

    function mountWithSimilar(tasks: unknown[]) {
      resolvedIds.tenantId.value = 'tenant-uuid';
      resolvedIds.projectId.value = 'project-uuid';
      similarRequests.length = 0;
      // ペインはコメント・履歴・添付なども取りに行く。似ているタスク以外は 404 で各欄の失敗表示に倒す
      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL) => {
          const url = new URL(input instanceof Request ? input.url : String(input), 'http://x');
          const similar = url.pathname.endsWith('/tasks/similar');
          if (similar) similarRequests.push(url);
          return new Response(JSON.stringify(similar ? { tasks } : { message: 'not-found' }), {
            status: similar ? 200 : 404,
            headers: { 'Content-Type': 'application/json' },
          });
        }),
      );
      return mount(TaskDetailPane, {
        props: { tenantDisplayId: 'acme', projectKey: 'ENG', taskId: 'ENG-42' },
        global: { plugins: [[VueQueryPlugin, { queryClient }]] },
        attachTo: document.body,
      });
    }

    it('現在のタイトルで自分を除いて問い合わせ、0 件なら欄ごと出さない', async () => {
      const wrapper = mountWithSimilar([]);
      await vi.waitFor(() => expect(similarRequests).toHaveLength(1));
      await flushPromises();

      expect(similarRequests[0]?.searchParams.get('title')).toBe('ペイン用タスク');
      expect(similarRequests[0]?.searchParams.get('exclude_task_id')).toBe('task-id');
      expect(wrapper.find('[data-similar-tasks]').exists()).toBe(false);
    });

    it('候補は一覧の行で出し、左クリックは遷移させずペインの中で開く（open-task）', async () => {
      // 応答はタスクの応答を平らに持つ（行に出すステータス・担当・ラベルなど）
      const hit = {
        id: 'task-7',
        seq_id: 7,
        title: '似ているペイン用タスク',
        status_id: 'status-id',
        priority: 'High',
        assignees: [],
        labels: [],
        is_archived: false,
        score: 0.6,
      };
      const wrapper = mountWithSimilar([hit]);
      await vi.waitFor(() => expect(wrapper.find('[data-similar-tasks] a').exists()).toBe(true));

      const row = wrapper.get('[data-similar-tasks] [data-task-row]');
      expect(row.attributes('data-task-seq-key')).toBe('ENG-7');
      expect(row.get('[data-task-row-card]').attributes('data-task-id')).toBe('task-7');

      const event = new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 });
      const reachedDocument = vi.fn();
      document.addEventListener('click', reachedDocument);
      wrapper.get('[data-similar-tasks] a').element.dispatchEvent(event);
      document.removeEventListener('click', reachedDocument);

      expect(event.defaultPrevented).toBe(true);
      // vike のリンク横取り（document の click）まで届くと詳細ページへ遷移してしまう
      expect(reachedDocument).not.toHaveBeenCalled();
      expect(wrapper.emitted('open-task')).toEqual([[hit]]);
    });
  });

  describe('説明の変更履歴', () => {
    async function openHistory() {
      resolvedIds.tenantId.value = 'tenant-uuid';
      resolvedIds.projectId.value = 'project-uuid';
      onSaveDescription.mockReset();
      // 履歴以外の欄は 404 で各欄の失敗表示に倒す
      vi.stubGlobal(
        'fetch',
        vi.fn(async () => Response.json({ message: 'not-found' }, { status: 404 })),
      );
      const wrapper = mount(TaskDetailPane, {
        props: { tenantDisplayId: 'acme', projectKey: 'ENG', taskId: 'ENG-42' },
        global: { plugins: [[VueQueryPlugin, { queryClient }]] },
        attachTo: document.body,
      });
      expect(wrapper.findComponent(TaskDescriptionHistory).exists()).toBe(false);
      await wrapper.get('button[aria-label="説明の変更履歴"]').trigger('click');
      const history = wrapper.getComponent(TaskDescriptionHistory);
      expect(history.props('open')).toBe(true);
      expect(history.props('taskId')).toBe('ENG-42');
      // 履歴の表示は遅延読み込み（defineAsyncComponent）。読み込みの途中で外すと後片付けで通信が切れる。
      // 読み込みの初回は 1 秒を越えうる（負荷の下では vi.waitFor の既定の 1 秒に収まらなかった）ので、
      // 時間で待たず、同じ module の読み込みが済むのを待ってから描画を流す
      await import('@/components/documents/DocumentHistory.vue');
      await flushPromises();
      expect(wrapper.find('#document-history').exists()).toBe(true);
      return { wrapper, history };
    }

    it('履歴ボタンでダイアログを開き、戻すと版の原文を説明として保存して閉じる', async () => {
      const { history } = await openHistory();
      history.vm.$emit('restore', '  前の本文\n');
      await nextTick();
      expect(onSaveDescription).toHaveBeenCalledWith('  前の本文\n', { preserveWhitespace: true });
      expect(history.props('open')).toBe(false);
    });

    it('空の版に戻すと説明を消す（clear_description になる null で保存する）', async () => {
      const { history } = await openHistory();
      history.vm.$emit('restore', '');
      expect(onSaveDescription).toHaveBeenCalledWith(null, { preserveWhitespace: true });
    });
  });

  it.each([
    ['別のタスク', { taskId: 'ENG-43' }],
    ['別のテナントの同じ表示 ID のタスク', { tenantDisplayId: 'other' }],
  ])('%sへ移ったら、開いていた削除の確認ダイアログを閉じる', async (_, moved) => {
    const wrapper = mountPane();
    const dialog = wrapper.get<HTMLDialogElement>(
      'dialog[aria-labelledby="delete-task-pane-dialog-title"]',
    ).element;
    dialog.open = true;

    await wrapper.setProps(moved);
    expect(dialog.open).toBe(false);
  });

  describe('削除の失敗', () => {
    const message = 'タスクの削除に失敗しました';

    /** 帯と確認ダイアログのそれぞれに失敗が出ているか */
    function mountWithFailure() {
      const wrapper = mountPane();
      const dialog = wrapper.get<HTMLDialogElement>(
        'dialog[aria-labelledby="delete-task-pane-dialog-title"]',
      );
      return {
        wrapper,
        dialog,
        banner: () =>
          wrapper.findAll('[role="alert"]').some((alert) => alert.text().includes(message)),
        open: async () => {
          wrapper.getComponent(TaskDetailHub).vm.$emit('delete-request');
          await nextTick();
        },
      };
    }

    it('確認ダイアログを開いていなくても帯に出し、閉じると消す', async () => {
      const { wrapper, banner } = mountWithFailure();
      expect(banner()).toBe(false);

      deleteErrorRef.value = message;
      await nextTick();
      expect(banner()).toBe(true);
      await wrapper.get('button[aria-label="削除の失敗を閉じる"]').trigger('click');
      expect(dismissDeleteError).toHaveBeenCalledTimes(1);
      expect(banner()).toBe(false);
    });

    it('詳細を描かない間（見つからないなど）は帯を出さない', async () => {
      deleteErrorRef.value = message;
      const { banner } = mountWithFailure();
      expect(banner()).toBe(true);
      notFoundRef.value = true;
      await nextTick();
      expect(banner()).toBe(false);
    });

    type Dialog = ReturnType<typeof mountWithFailure>['dialog'];
    it.each([
      [
        'キャンセル',
        (dialog: Dialog) =>
          dialog
            .findAll('button')
            .find((b) => b.text() === 'キャンセル')!
            .trigger('click'),
      ],
      ['Esc', (dialog: Dialog) => dialog.trigger('cancel')],
    ])('確認を開いている間は中だけに出し、%sで閉じると消す', async (_, close) => {
      deleteErrorRef.value = message;
      const { dialog, banner, open } = mountWithFailure();
      await open();
      expect(dialog.element.open).toBe(true);
      expect(banner()).toBe(false);
      expect(dialog.text()).toContain(message);
      expect(dismissDeleteError).not.toHaveBeenCalled();

      await close(dialog);
      expect(dialog.element.open).toBe(false);
      expect(dismissDeleteError).toHaveBeenCalledTimes(1);
      expect(banner()).toBe(false);
    });

    it('別のタスクへ移って確認が閉じただけでは消さない', async () => {
      deleteErrorRef.value = message;
      const { wrapper, dialog, banner, open } = mountWithFailure();
      await open();
      await wrapper.setProps({ taskId: 'ENG-43' });
      await flushPromises();
      expect(dialog.element.open).toBe(false);
      expect(dismissDeleteError).not.toHaveBeenCalled();

      await wrapper.setProps({ taskId: 'ENG-42' });
      expect(banner()).toBe(true);
    });

    it('確認を開いたまま詳細の描画が替わって戻っても、帯に出す', async () => {
      deleteErrorRef.value = message;
      const { banner, open } = mountWithFailure();
      await open();
      notFoundRef.value = true;
      await flushPromises();
      notFoundRef.value = false;
      await flushPromises();
      expect(banner()).toBe(true);
    });
  });

  // 見ていない間に届いた保存の失敗（useTaskDetail の saveFailures）。置き場へ載せる流れは composable の試験が見る
  it('見ていない間に届いた保存の失敗を欄ごとに帯で出し、閉じるとその欄の分を消す', async () => {
    saveFailuresRef.value = [
      { field: 'title', message: 'タイトルの更新に失敗しました' },
      { field: 'priority', message: '優先度の更新に失敗しました' },
    ];
    const wrapper = mountPane();
    await flushPromises();
    const alerts = () => wrapper.findAll('[role="alert"]').map((alert) => alert.text());
    // Alert は読み上げ用の「エラー」を頭に付ける
    expect(alerts()).toEqual([
      'エラータイトルの更新に失敗しました',
      'エラー優先度の更新に失敗しました',
    ]);

    await wrapper.findAll('button[aria-label="保存の失敗を閉じる"]')[0].trigger('click');
    expect(dismissSaveFailure).toHaveBeenCalledExactlyOnceWith('title');
    expect(alerts()).toEqual(['エラー優先度の更新に失敗しました']);
  });

  it('削除成功（onAfterDelete）でペインを閉じる', async () => {
    const wrapper = mountPane();
    expect(typeof capturedParams!.onAfterDelete).toBe('function');
    capturedParams!.onAfterDelete!('/acme/projects/ENG/tasks');
    await nextTick();
    expect(wrapper.emitted('close')).toBeTruthy();
  });
});
