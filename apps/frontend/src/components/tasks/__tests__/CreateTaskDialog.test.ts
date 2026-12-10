// 似ているタスクのテストケース（docs/dev/design/task-similarity-search.md から移した）:
// - 入力後に候補が描画される。空入力では問い合わせない
// - 候補クリックで遷移（表示用 tenant ID の URL）してダイアログが閉じる
// - 入力消去の後から旧応答が到着しても表示しない（1 ケース。閉じる・タスク切替は同じ key の仕組みなので重ねない）
// - 取得失敗でも作成ボタンが押せる
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { ref, nextTick, type Plugin } from 'vue';
import { createPinia, setActivePinia } from 'pinia';
import { mount, flushPromises, DOMWrapper } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import type { components } from '@/generated/api';

const isHydrated = ref(true);
const isPending = ref(false);
const mutateAsync = vi.fn();
const { navigate } = vi.hoisted(() => ({ navigate: vi.fn() }));

vi.mock('vike/client/router', () => ({ navigate }));

vi.mock('@/composables/useHydrated', () => ({
  useHydrated: () => isHydrated,
}));

vi.mock('@/lib/task-display', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/lib/task-display')>()),
  PRIORITY_CONFIG: {
    CriticalFire: { label: '緊急', color: '#dc2626', icon: {} },
    Critical: { label: '重大', color: '#ef4444', icon: {} },
    High: { label: '高', color: '#f97316', icon: {} },
    Medium: { label: '中', color: '#eab308', icon: {} },
    Low: { label: '低', color: '#6b7280', icon: {} },
    Trivial: { label: '些細', color: '#9ca3af', icon: {} },
  },
}));

vi.mock('@/lib/api-vue-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/api-vue-query')>();
  return {
    ...actual,
    apiClient: {
      ...actual.apiClient,
      useMutation: vi.fn(() => ({
        isPending,
        mutateAsync,
      })),
    },
  };
});

/*
 * MarkdownEditor (CodeMirror) は happy-dom では起動できないため textarea の
 * 代役に差し替える (説明は stub 側)。実物は story が実ブラウザで見る。
 */
vi.mock('@/components/markdown/MarkdownEditor.vue', async () => ({
  default: (await import('@/components/markdown/__tests__/markdown-editor-stub')).default,
}));

import CreateTaskDialog from '../CreateTaskDialog.vue';
import {
  accessibleText,
  pickerOption,
  pickerOptions,
  pickerTrigger,
} from '@/components/__tests__/picker';
import { PRIORITY_CONFIG } from '@/lib/task-display';
import { DEADLINE_ORDER_MESSAGE } from '@/lib/task-date';
import { usePreferencesStore } from '@/stores/preferences';
import { failEndpoints } from '@/test-setup/failing-endpoints';
import { useAuthStore } from '@/stores/auth';

// 「続けて作成」はブラウザに覚えさせるので、テストの間で持ち越さない
beforeEach(() => localStorage.clear());
afterEach(() => localStorage.clear());
// 似たタスクの検索は通信の失敗で答え、候補なしに倒す。候補を見る試験は自分の fetch に差し替える
beforeEach(() => {
  failEndpoints(/\/tasks\/similar$/);
});
afterEach(() => vi.unstubAllGlobals());

const statuses = [
  {
    id: 'status-1',
    name: 'Todo',
    color: '#2563eb',
    is_default: true,
    is_done_state: false,
    is_default_done: false,
    is_review_state: false,
    is_in_progress_state: false,
    created_at: '2026-01-01T00:00:00.000Z',
    position: 0,
    project_id: 'project-uuid',
  },
];

const createdTask = {
  id: 'task-1',
  seq_id: 1,
  title: 'New task',
  status_id: 'status-1',
  priority: 'Medium',
};

const labels = [
  {
    id: 'label-bug',
    name: 'bug',
    description: '',
    color: '#e11d48',
    icon_url: null,
    project_id: 'project-uuid',
  },
  {
    id: 'label-feature',
    name: 'feature',
    description: '',
    color: '#3b82f6',
    icon_url: null,
    project_id: 'project-uuid',
  },
];

const taskTypes = [
  { id: 'type-task', project_id: 'project-uuid', name: 'タスク', color: '#64748b', position: 0 },
  { id: 'type-bug', project_id: 'project-uuid', name: 'バグ', color: '#ef4444', position: 1 },
];

/** 担当者の候補。`assignable-users` はメンバー行ではなく利用者そのものを返す */
type AssignableUser = components['schemas']['AssignableUserResponse'];
const members: AssignableUser[] = [
  { id: 'user-1', username: 'yupix', avatar_url: null },
  { id: 'user-2', username: 'sousuke', avatar_url: null },
];

type MountOptions = {
  open?: boolean;
  labels?: InstanceType<typeof CreateTaskDialog>['$props']['labels'];
  labelsLoading?: boolean;
  labelsError?: boolean;
  taskTypes?: typeof taskTypes;
  taskTypesLoading?: boolean;
  taskTypesError?: boolean;
  members?: typeof members;
  membersLoading?: boolean;
  membersError?: boolean;
  initialTitle?: string;
  initialAssigneeIds?: string[];
  /** 追加で入れる plugin（pinia など） */
  plugins?: Plugin[];
};

function mountDialog(queryClient: QueryClient, options: MountOptions = {}) {
  return mount(CreateTaskDialog, {
    props: {
      open: options.open ?? true,
      tenantId: 'tenant-uuid',
      projectId: 'project-uuid',
      projectKey: 'PROJ',
      statuses,
      labels: options.labels,
      labelsLoading: options.labelsLoading,
      labelsError: options.labelsError,
      taskTypes: options.taskTypes,
      taskTypesLoading: options.taskTypesLoading,
      taskTypesError: options.taskTypesError,
      members: options.members,
      membersLoading: options.membersLoading,
      membersError: options.membersError,
      initialTitle: options.initialTitle,
      initialAssigneeIds: options.initialAssigneeIds,
    },
    global: {
      plugins: [[VueQueryPlugin, { queryClient }], ...(options.plugins ?? [])],
      // 似ているタスクのリンクは表示用のテナント ID（ルートの tenant）で組む
      provide: { 'vike-vue:usePageContext': { routeParams: { tenant: 'acme' } } },
    },
    attachTo: document.body,
  });
}

function labelOption(name: string) {
  return pickerOption(pickerTrigger(document.body, 'ラベル'), name);
}

function getTitleInput() {
  const input = document.body.querySelector('input[name="title"]');
  if (!input) throw new Error('title input not found');
  return input as HTMLInputElement;
}

function getForm() {
  const form = document.body.querySelector('form');
  if (!form) throw new Error('form not found');
  return form;
}

function getDialog() {
  const dialog = document.body.querySelector('dialog');
  if (!dialog) throw new Error('dialog not found');
  return dialog;
}

function findButton(label: string) {
  return [...document.body.querySelectorAll('button')].find(
    (b) => b.textContent?.trim() === label || b.getAttribute('aria-label') === label,
  );
}

function clickButton(label: string) {
  const button = findButton(label);
  if (!button) throw new Error(`button "${label}" not found`);
  button.click();
}

/** Esc は dialog の cancel として届く */
function pressEscape() {
  getDialog().dispatchEvent(new Event('cancel', { cancelable: true }));
}

describe('CreateTaskDialog double-submit guard', () => {
  let queryClient: QueryClient;
  let resolveMutation: ((value: typeof createdTask) => void) | undefined;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    resolveMutation = undefined;
    mutateAsync.mockImplementation(
      () =>
        new Promise<typeof createdTask>((resolve) => {
          isPending.value = true;
          resolveMutation = resolve;
        }),
    );
    queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false },
        mutations: { retry: false },
      },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

  it('does not fire a second mutation while create is pending (submit + Enter)', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();

    const titleInput = new DOMWrapper(getTitleInput());
    await titleInput.setValue('New task');
    const form = new DOMWrapper(getForm());

    await form.trigger('submit');
    await nextTick();

    expect(mutateAsync).toHaveBeenCalledTimes(1);
    expect(isPending.value).toBe(true);

    await form.trigger('submit');

    const enter = new KeyboardEvent('keydown', {
      key: 'Enter',
      bubbles: true,
      cancelable: true,
    });
    form.element.dispatchEvent(enter);
    await form.trigger('submit');
    await nextTick();

    expect(mutateAsync).toHaveBeenCalledTimes(1);

    resolveMutation?.(createdTask);
    await flushPromises();

    wrapper.unmount();
  });
});

describe('CreateTaskDialog の Ctrl+Enter で作成', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockImplementation(() => {
      isPending.value = true;
      return new Promise(() => {});
    });
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

  function titleKeydown(init: KeyboardEventInit) {
    const event = new KeyboardEvent('keydown', {
      key: 'Enter',
      bubbles: true,
      cancelable: true,
      ...init,
    });
    getTitleInput().dispatchEvent(event);
    return event;
  }

  it.each([
    ['Ctrl', { ctrlKey: true }],
    ['⌘', { metaKey: true }],
  ])('タイトルで %s+Enter を押すと作成する', async (_, modifier) => {
    mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('キーで作る');

    const event = titleKeydown(modifier);
    await flushPromises();

    expect(event.defaultPrevented).toBe(true);
    expect(mutateAsync).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['変換中（isComposing）', { isComposing: true }],
    ['変換中（keyCode 229）', { keyCode: 229 }],
    ['押しっぱなし', { repeat: true }],
    ['Shift を足した', { shiftKey: true }],
    ['Alt を足した', { altKey: true }],
  ])('%s の Ctrl+Enter では作成しない', async (_, init) => {
    mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('キーで作る');

    const event = titleKeydown({ ctrlKey: true, ...init });
    await flushPromises();

    expect(event.defaultPrevented).toBe(false);
    expect(mutateAsync).not.toHaveBeenCalled();
  });

  it('修飾キー無しの Enter は止めない（form の暗黙の送信に任せる）', async () => {
    mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('キーで作る');

    expect(titleKeydown({}).defaultPrevented).toBe(false);
  });

  it('説明の submit（Ctrl+Enter）で作成する', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('説明から作る');

    wrapper.getComponent({ name: 'MarkdownEditorStub' }).vm.$emit('submit');
    await flushPromises();

    expect(mutateAsync).toHaveBeenCalledTimes(1);
  });

  it('作成中はタイトルの Ctrl+Enter でも説明の submit でも 2 回目を送らない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('一度だけ');

    titleKeydown({ ctrlKey: true });
    await flushPromises();
    expect(isPending.value).toBe(true);

    titleKeydown({ ctrlKey: true });
    wrapper.getComponent({ name: 'MarkdownEditorStub' }).vm.$emit('submit');
    await flushPromises();

    expect(mutateAsync).toHaveBeenCalledTimes(1);
  });
});

describe('CreateTaskDialog a11y and cache invalidation', () => {
  let queryClient: QueryClient;
  let invalidateSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false },
        mutations: { retry: false },
      },
    });
    invalidateSpy = vi
      .spyOn(queryClient, 'invalidateQueries')
      .mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

  it('closes on Escape from a focused field', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    getTitleInput().focus();

    pressEscape();
    await nextTick();

    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);
    wrapper.unmount();
  });

  // × がタイトル欄より前にあるので、showModal の自動フォーカスに任せると × に当たる
  it('focuses the title field (not the close button) when opened', async () => {
    const wrapper = mountDialog(queryClient);
    await flushPromises();

    expect(document.activeElement).toBe(getTitleInput());
    wrapper.unmount();
  });

  it('説明の入力欄が貼り付けたファイルを上げている間は作成を止め、終われば作成できる', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('画像つきのタスク');
    const editor = wrapper.getComponent({ name: 'MarkdownEditorStub' });
    expect(typeof editor.props('uploadFile')).toBe('function');
    const created = () =>
      invalidateSpy.mock.calls.some(
        ([filters]: unknown[]) =>
          JSON.stringify(filters) ===
          JSON.stringify({
            queryKey: ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks'],
          }),
      );

    editor.vm.$emit('update:uploading', true);
    await nextTick();
    await new DOMWrapper(getForm()).trigger('submit');
    await flushPromises();
    expect(created()).toBe(false);

    editor.vm.$emit('update:uploading', false);
    await nextTick();
    await new DOMWrapper(getForm()).trigger('submit');
    await vi.waitFor(() => expect(created()).toBe(true));
    wrapper.unmount();
  });

  it('always invalidates the task list after successful create', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    const titleInput = new DOMWrapper(getTitleInput());
    await titleInput.setValue('New task');
    await new DOMWrapper(getForm()).trigger('submit');

    await vi.waitFor(() => {
      expect(invalidateSpy).toHaveBeenCalledWith({
        queryKey: ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks'],
      });
      expect(invalidateSpy).toHaveBeenCalledWith({
        queryKey: ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/search'],
      });
    });
    expect(wrapper.emitted('created')?.[0]).toEqual([createdTask, { keepOpen: false }]);
    wrapper.unmount();
  });

  /**
   * 作成に成功すると親が created を受けて open を false にする。その経路は
   * onClose を通らないので、成功表示を閉じるときに捨てないと次に開いた
   * 瞬間に前回の「タスクを作成しました」が出る。
   */
  it('閉じて開き直したとき、前回の成功表示が残らない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();

    await new DOMWrapper(getTitleInput()).setValue('New task');
    await new DOMWrapper(getForm()).trigger('submit');
    await flushPromises();

    expect(document.body.textContent).toContain('タスクを作成しました');

    // 親が閉じる（created を受けた側の挙動）
    await wrapper.setProps({ open: false });
    await nextTick();
    await wrapper.setProps({ open: true });
    await nextTick();

    expect(document.body.textContent).not.toContain('タスクを作成しました');
  });

  it('閉じて開き直したとき、前回の入力が残らない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();

    await new DOMWrapper(getTitleInput()).setValue('書きかけ');
    expect(getTitleInput().value).toBe('書きかけ');

    await wrapper.setProps({ open: false });
    await nextTick();
    await wrapper.setProps({ open: true });
    await nextTick();

    expect(getTitleInput().value).toBe('');
  });

  it('resets form when the dialog closes', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('Draft title');

    pressEscape();
    await nextTick();
    clickButton('破棄する');
    await nextTick();

    expect(getTitleInput().value).toBe('');
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);
    wrapper.unmount();
  });
});

describe('CreateTaskDialog 続けて作成', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

  function keepOpenCheckbox() {
    const input = [
      ...document.body.querySelectorAll<HTMLInputElement>('input[type="checkbox"]'),
    ].find((el) => el.closest('label')?.textContent?.includes('続けて作成'));
    if (!input) throw new Error('keep-open checkbox not found');
    return input;
  }
  const confirmOpen = () => !!findButton('破棄する')?.closest('dialog[open]');
  const createdLink = () => document.body.querySelector<HTMLAnchorElement>('[role="status"] a');

  async function create(title: string) {
    await new DOMWrapper(getTitleInput()).setValue(title);
    await new DOMWrapper(getForm()).trigger('submit');
    await flushPromises();
  }

  it('入れて作成すると開いたまま入力を空に戻し、タイトルに戻って作ったタスクへのリンクを出す', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(keepOpenCheckbox()).setValue(true);
    await wrapper
      .getComponent({ name: 'MarkdownEditorStub' })
      .vm.$emit('update:modelValue', '説明');
    keepOpenCheckbox().focus();

    await create('1 件目');

    expect(wrapper.emitted('created')).toEqual([[createdTask, { keepOpen: true }]]);
    expect(wrapper.emitted('update:open')).toBeUndefined();
    expect(getTitleInput().value).toBe('');
    expect(document.activeElement).toBe(getTitleInput());
    expect(createdLink()?.closest('[role="status"]')?.textContent).toContain(
      'タスクを作成しました',
    );
    expect(createdLink()?.textContent).toBe('PROJ-1');
    expect(createdLink()?.getAttribute('href')).toBe('/acme/projects/PROJ/tasks/PROJ-1');
    expect(createdLink()?.getAttribute('target')).toBe('_blank');
    // 空に戻したので、閉じても破棄の確認は出ない
    clickButton('取り消す');
    await nextTick();
    expect(confirmOpen()).toBe(false);
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);
  });

  it('入れずに作成すると keepOpen: false を上げる', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    expect(keepOpenCheckbox().checked).toBe(false);
    await create('1 件目');
    expect(wrapper.emitted('created')).toEqual([[createdTask, { keepOpen: false }]]);
  });

  it('続けて 2 件作ると created が 2 回上がり、表示のキーが 2 件目に替わる', async () => {
    const second = { ...createdTask, id: 'task-2', seq_id: 2 };
    mutateAsync.mockResolvedValueOnce(createdTask).mockResolvedValueOnce(second);
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(keepOpenCheckbox()).setValue(true);

    await create('1 件目');
    expect(createdLink()?.textContent).toBe('PROJ-1');
    await create('2 件目');

    expect(wrapper.emitted('created')).toEqual([
      [createdTask, { keepOpen: true }],
      [second, { keepOpen: true }],
    ]);
    expect(mutateAsync.mock.calls.map(([vars]) => vars.body.title)).toEqual(['1 件目', '2 件目']);
    expect(createdLink()?.textContent).toBe('PROJ-2');
  });

  it('initialTitle で開いて続けて作成したあと、何も入れずに閉じても確認しない', async () => {
    const wrapper = mountDialog(queryClient, { initialTitle: '選択範囲' });
    await nextTick();
    await new DOMWrapper(keepOpenCheckbox()).setValue(true);
    await new DOMWrapper(getForm()).trigger('submit');
    await flushPromises();
    expect(mutateAsync.mock.calls[0]![0].body.title).toBe('選択範囲');
    expect(getTitleInput().value).toBe('');

    pressEscape();
    await nextTick();
    expect(confirmOpen()).toBe(false);
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);
  });

  it('入り切りはブラウザに残り、開き直しても入っている', async () => {
    const first = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(keepOpenCheckbox()).setValue(true);
    expect(localStorage.getItem('create-task-keep-open')).toBe('true');
    first.unmount();
    document.body.innerHTML = '';

    const second = mountDialog(queryClient);
    await nextTick();
    expect(keepOpenCheckbox().checked).toBe(true);
    await create('覚えた設定で作る');
    expect(second.emitted('created')?.[0]).toEqual([createdTask, { keepOpen: true }]);
  });
});

describe('CreateTaskDialog discard confirmation', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

  // 閉じた Dialog も DOM に残るので、ボタンの有無ではなく dialog の open で見る
  const confirmOpen = () => !!findButton('破棄する')?.closest('dialog[open]');

  const closers: [string, () => void][] = [
    ['Esc', () => pressEscape()],
    [
      '背景クリック',
      () => getDialog().dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })),
    ],
    ['× ボタン', () => clickButton('閉じる')],
    ['取り消す', () => clickButton('取り消す')],
  ];

  it.each(closers)('タイトルがあるとき %s は確認を出し、戻ると入力が残る', async (name, close) => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('書きかけ');

    close();
    await nextTick();
    expect(confirmOpen(), name).toBe(true);
    expect(wrapper.emitted('update:open')).toBeUndefined();

    clickButton('戻る');
    await nextTick();

    expect(confirmOpen()).toBe(false);
    expect(wrapper.emitted('update:open')).toBeUndefined();
    expect(getTitleInput().value).toBe('書きかけ');
    wrapper.unmount();
  });

  const estimateInput = () =>
    document.body.querySelector<HTMLInputElement>('input[name="estimated_minutes"]')!;

  // タイトル・説明が空でも、他の項目に入力があれば捨てる前に確認する
  it.each(closers)(
    '見積もりだけ入力して %s で閉じようとすると確認し、戻ると値が残る',
    async (name, close) => {
      const wrapper = mountDialog(queryClient);
      await nextTick();
      await new DOMWrapper(estimateInput()).setValue('90');

      close();
      await nextTick();
      expect(confirmOpen(), name).toBe(true);
      expect(wrapper.emitted('update:open')).toBeUndefined();

      clickButton('戻る');
      await nextTick();

      expect(confirmOpen()).toBe(false);
      expect(estimateInput().value).toBe('90');
      wrapper.unmount();
    },
  );

  it('優先度だけ変えても確認し、破棄すると閉じる', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    pickerOption(pickerTrigger(document.body, '優先度'), '高').click();
    await nextTick();

    pressEscape();
    await nextTick();
    expect(confirmOpen()).toBe(true);

    clickButton('破棄する');
    await nextTick();
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);
    wrapper.unmount();
  });

  it('ラベルだけ選んでも確認する', async () => {
    const wrapper = mountDialog(queryClient, { labels });
    await nextTick();
    labelOption('bug').click();
    await nextTick();

    pressEscape();
    await nextTick();
    expect(confirmOpen()).toBe(true);
    wrapper.unmount();
  });

  it('説明だけでも確認を出す', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(document.body.querySelector('textarea') as HTMLTextAreaElement).setValue(
      '説明',
    );

    pressEscape();
    await nextTick();

    expect(confirmOpen()).toBe(true);
    wrapper.unmount();
  });

  it('入力が無ければ確認せずに閉じる', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();

    pressEscape();
    await nextTick();

    expect(confirmOpen()).toBe(false);
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);
    wrapper.unmount();
  });

  it('initialTitle のままなら確認せずに閉じ、書き換えたら確認する', async () => {
    const wrapper = mountDialog(queryClient, { initialTitle: '選択範囲' });
    await nextTick();

    pressEscape();
    await nextTick();
    expect(confirmOpen()).toBe(false);
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);
    wrapper.unmount();

    document.body.innerHTML = '';
    const second = mountDialog(queryClient, { initialTitle: '選択範囲' });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('選択範囲に追記');
    pressEscape();
    await nextTick();
    expect(confirmOpen()).toBe(true);
    second.unmount();
  });

  it('日本語入力の変換中の Esc は既定動作を止めて閉じさせない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();

    const composing = new KeyboardEvent('keydown', {
      key: 'Escape',
      isComposing: true,
      bubbles: true,
      cancelable: true,
    });
    getTitleInput().dispatchEvent(composing);
    expect(composing.defaultPrevented).toBe(true);

    const plain = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    getTitleInput().dispatchEvent(plain);
    expect(plain.defaultPrevented).toBe(false);
    wrapper.unmount();
  });
});

describe('CreateTaskDialog pre-hydration form values', () => {
  it('keeps selected status and priority in native FormData before hydration', async () => {
    isHydrated.value = false;
    isPending.value = false;
    mutateAsync.mockReset();
    const queryClient = new QueryClient();

    const wrapper = mountDialog(queryClient);
    await nextTick();

    const form = getForm();
    const formData = new FormData(form);

    expect(form.getAttribute('onsubmit')).toBe('return false;');
    expect(formData.get('status_id')).toBe('status-1');
    expect(formData.get('priority')).toBe('Medium');

    wrapper.unmount();
    isHydrated.value = true;
  });
});

describe('CreateTaskDialog estimate', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  function getEstimateInput() {
    const input = document.body.querySelector('input[name="estimated_minutes"]');
    if (!input) throw new Error('estimate input not found');
    return input as HTMLInputElement;
  }

  it('見積もり（分）を estimated_minutes として送る', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('見積もり付き');
    await new DOMWrapper(getEstimateInput()).setValue('90');

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.estimated_minutes).toBe(90);
    // 入力側にも上限を出す（送信時の検証と同じ値）
    expect(getEstimateInput().getAttribute('max')).toBe('2147483647');
    wrapper.unmount();
  });

  it('見積もりが空なら estimated_minutes を送らない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('見積もりなし');

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.estimated_minutes).toBeUndefined();
    wrapper.unmount();
  });

  /*
   * 境界: 1 分と i32 の上限は通し、0・小数・上限超えは送らずに止める。
   * 上限を超えた値を送ると backend の estimated_minutes（i32）のデシリアライズで
   * 落ち、利用者には入力の誤りではなく「作成に失敗しました」しか出ない。
   */
  it.each([
    ['0', null],
    ['1.5', null],
    ['1', 1],
    ['2147483647', 2147483647],
    ['2147483648', null],
  ])('見積もり %s は %s として送る（null は送らない）', async (value, sent) => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('境界');
    await new DOMWrapper(getEstimateInput()).setValue(value);

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    if (sent !== null) {
      expect(mutateAsync.mock.calls[0][0].body.estimated_minutes).toBe(sent);
    } else {
      expect(mutateAsync).not.toHaveBeenCalled();
      expect(document.body.textContent).toContain(
        '見積もりは 1 以上 2147483647 以下の整数（分）で入力してください',
      );
    }
    wrapper.unmount();
  });

  /*
   * 数値にならない入力は、ブラウザでは value が空・badInput が true で届く（happy-dom は
   * 文字列を value に残すので状態を与える）。止めないと未入力と同じ扱いで見積もりが消える
   */
  it('数値にならない見積もりは未入力として扱わず、送らずに止める', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('見積もりの打ち間違い');
    Object.defineProperty(getEstimateInput(), 'validity', {
      value: { badInput: true, valid: false },
    });

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain(
      '見積もりは 1 以上 2147483647 以下の整数（分）で入力してください',
    );
    wrapper.unmount();
  });
});

describe('CreateTaskDialog progress', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  const progressInput = () => {
    const input = document.body.querySelector('input[name="progress_pct"]');
    if (!input) throw new Error('progress input not found');
    return input as HTMLInputElement;
  };
  const submitForm = async () => {
    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();
  };
  const PROGRESS_ERROR = '進捗は 0 以上 100 以下の整数（%）で入力してください';

  it('進捗（%）を progress_pct として送る', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('進捗付き');
    await new DOMWrapper(progressInput()).setValue('30');

    await submitForm();

    expect(mutateAsync.mock.calls[0][0].body.progress_pct).toBe(30);
    expect(progressInput().getAttribute('max')).toBe('100');
    wrapper.unmount();
  });

  it('進捗が空なら progress_pct を送らない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('進捗なし');

    await submitForm();

    expect(mutateAsync.mock.calls[0][0].body).not.toHaveProperty('progress_pct');
    wrapper.unmount();
  });

  it.each([
    ['0', 0],
    ['100', 100],
    ['101', null],
    ['-1', null],
    ['1.5', null],
  ])('進捗 %s は %s として送る（null は送らない）', async (value, sent) => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('境界');
    await new DOMWrapper(progressInput()).setValue(value);

    await submitForm();

    if (sent !== null) {
      expect(mutateAsync.mock.calls[0][0].body.progress_pct).toBe(sent);
    } else {
      expect(mutateAsync).not.toHaveBeenCalled();
      expect(document.body.textContent).toContain(PROGRESS_ERROR);
    }
    wrapper.unmount();
  });

  it('数値にならない進捗は送らずに止める', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('進捗の打ち間違い');
    Object.defineProperty(progressInput(), 'validity', {
      value: { badInput: true, valid: false },
    });

    await submitForm();

    expect(mutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain(PROGRESS_ERROR);
    wrapper.unmount();
  });

  it('進捗だけ入れても破棄を確認し、閉じて開き直すと空に戻る', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(progressInput()).setValue('30');

    pressEscape();
    await nextTick();
    expect(!!findButton('破棄する')?.closest('dialog[open]')).toBe(true);
    clickButton('破棄する');
    await nextTick();
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);

    await wrapper.setProps({ open: false });
    await wrapper.setProps({ open: true });
    await nextTick();
    expect(progressInput().value).toBe('');
    wrapper.unmount();
  });
});

describe('CreateTaskDialog layout', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('パンくずにプロジェクトキーを出し、作成は取り消すの後ろ（右）に置く', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();

    const header = document.body.querySelector('form header');
    expect(header?.textContent).toContain('PROJ');
    expect(header?.textContent).toContain('新規タスク');

    const labels = [...document.body.querySelectorAll('form button')]
      .map((b) => b.textContent?.trim())
      .filter((t) => t === '取り消す' || t === '作成');
    expect(labels).toEqual(['取り消す', '作成']);
    wrapper.unmount();
  });
});

describe('CreateTaskDialog dates', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
    // カレンダーは今日の月で開く。選ぶ日が同じ月に出るよう今日を固定する
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date('2026-10-15T12:00:00+09:00'));
  });

  afterEach(() => {
    vi.useRealTimers();
    document.body.innerHTML = '';
  });

  const DATE_PANEL = '[role="dialog"][aria-label="日付"]';
  const datesChip = () => document.getElementById('task-dates')!;

  /** 日付チップを開き、行を選んで日を押す。パネルは開いている間だけ DOM にある */
  async function pickDate(field: 'plannedStartOn' | 'softDeadline' | 'hardDeadline', date: string) {
    if (!document.body.querySelector(DATE_PANEL)) {
      datesChip().click();
      await nextTick();
    }
    const row = document.body.querySelector<HTMLElement>(`[data-date-field="${field}"]`);
    if (!row) throw new Error(`${field} row not found`);
    row.click();
    await nextTick();
    const day = document.body.querySelector<HTMLElement>(`[data-date="${date}"]`);
    if (!day) throw new Error(`${date} not found in the calendar of ${field}`);
    day.click();
    await nextTick();
  }

  async function submitForm() {
    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();
  }

  it('開始予定日は日付のまま、期限と最終期限は UTC の日時にして送る', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('日付付き');
    await pickDate('plannedStartOn', '2026-10-19');
    await pickDate('softDeadline', '2026-10-23');
    await pickDate('hardDeadline', '2026-10-31');

    await submitForm();

    expect(mutateAsync.mock.calls[0][0].body).toMatchObject({
      planned_start_on: '2026-10-19',
      soft_deadline: '2026-10-23T00:00:00.000Z',
      hard_deadline: '2026-10-31T00:00:00.000Z',
    });
    wrapper.unmount();
  });

  it('選ばなかった日付は送らない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('期限だけ');
    await pickDate('softDeadline', '2026-10-23');

    await submitForm();

    const { body } = mutateAsync.mock.calls[0][0];
    expect(body.soft_deadline).toBe('2026-10-23T00:00:00.000Z');
    expect(body).not.toHaveProperty('planned_start_on');
    expect(body).not.toHaveProperty('hard_deadline');
    wrapper.unmount();
  });

  it('行の × で、その日付だけ消える', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('期限を消す');
    await pickDate('plannedStartOn', '2026-10-19');
    await pickDate('softDeadline', '2026-10-23');
    await pickDate('hardDeadline', '2026-10-31');

    document.body.querySelector<HTMLElement>('[aria-label="期限を消す"]')!.click();
    await nextTick();
    // 消した行は値が無くなり、その行の × も無くなる
    expect(document.body.querySelector('[aria-label="期限を消す"]')).toBeNull();
    await submitForm();

    const { body } = mutateAsync.mock.calls[0][0];
    expect(body).not.toHaveProperty('soft_deadline');
    expect(body.planned_start_on).toBe('2026-10-19');
    expect(body.hard_deadline).toBe('2026-10-31T00:00:00.000Z');
    wrapper.unmount();
  });

  it('行の × を押したあと、フォーカスは同じ行の日付ボタンに残り、Esc はパネルだけ閉じる', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await pickDate('softDeadline', '2026-10-23');

    const clear = document.body.querySelector<HTMLElement>('[aria-label="期限を消す"]')!;
    clear.focus();
    clear.click();
    await nextTick();

    const row = document.body.querySelector<HTMLElement>('[data-date-field="softDeadline"]');
    expect(document.activeElement).toBe(row);
    // 実際のフォーカス先から Esc を送る（パネルへ直接送ると、フォーカスが body に落ちる不具合を捉えない）
    const event = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    document.activeElement!.dispatchEvent(event);
    await nextTick();

    expect(document.body.querySelector(DATE_PANEL)).toBeNull();
    expect(event.defaultPrevented).toBe(true);
    expect(wrapper.emitted('update:open')).toBeUndefined();
    wrapper.unmount();
  });

  it('チップは設定した日付を矢印でつないで出し、未設定なら「日付」と出す', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    expect(datesChip().textContent?.trim()).toBe('日付');

    await pickDate('plannedStartOn', '2026-10-19');
    await pickDate('softDeadline', '2026-10-23');
    expect(datesChip().textContent).toContain('10/19');
    expect(datesChip().textContent).toContain('10/23');
    expect(datesChip().textContent).not.toContain('10/31');

    await pickDate('hardDeadline', '2026-10-31');
    expect(datesChip().textContent).toContain('10/31');
    wrapper.unmount();
  });

  it('日付のパネルで Esc を押すと、パネルだけ閉じてダイアログは閉じない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    datesChip().click();
    await nextTick();

    const event = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    document.body.querySelector(DATE_PANEL)!.dispatchEvent(event);
    await nextTick();

    expect(document.body.querySelector(DATE_PANEL)).toBeNull();
    expect(event.defaultPrevented).toBe(true);
    expect(wrapper.emitted('update:open')).toBeUndefined();
    wrapper.unmount();
  });

  // WebKit ではフォーカスが dialog へ移ると lightDismiss がパネルを閉じ、月送りとクリアが効かない
  it('カレンダーのボタンを押すと、そのボタンにフォーカスする', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    datesChip().click();
    await nextTick();

    const nextMonth = document.body.querySelector('[aria-label="次の月"]');
    if (!nextMonth) throw new Error('next month button not found');
    nextMonth.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));

    expect(document.activeElement).toBe(nextMonth);
    wrapper.unmount();
  });

  it('ボタン以外（見出し・余白・警告文）を押しても、フォーカスは動かさない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    datesChip().click();
    await nextTick();

    const panel = document.body.querySelector(DATE_PANEL)!;
    const focused = document.activeElement;
    for (const target of [panel, panel.querySelector('.border-t')!]) {
      const event = new MouseEvent('mousedown', { bubbles: true, cancelable: true });
      target.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(true);
    }
    expect(document.activeElement).toBe(focused);
    // 日のセル（td[tabindex]）はフォーカスを受けるので、既定の動作に任せる
    const cell = document.body.querySelector<HTMLElement>('td[tabindex]');
    if (!cell) throw new Error('day cell not found');
    const event = new MouseEvent('mousedown', { bubbles: true, cancelable: true });
    cell.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(false);
    wrapper.unmount();
  });

  /*
   * type="date" は見た目と value が食い違う。WebKit は空欄に今日の日付を出し、途中までの
   * 入力も見た目には残るのに value は空で、何も送られないまま作成が通っていた
   */
  it('未設定の行は「未設定」と出し、見た目と送信内容が食い違う type="date" を置かない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    datesChip().click();
    await nextTick();

    expect(document.body.querySelector('input[type="date"]')).toBeNull();
    for (const field of ['plannedStartOn', 'softDeadline', 'hardDeadline']) {
      const row = document.body.querySelector(`[data-date-field="${field}"]`);
      expect(row?.textContent, field).toContain('未設定');
    }
    wrapper.unmount();
  });

  it('開始予定日が期限より後なら送らずに警告する', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('逆転');
    await pickDate('plannedStartOn', '2026-10-24');
    await pickDate('softDeadline', '2026-10-23');
    expect(datesChip().getAttribute('aria-invalid')).toBe('true');

    await submitForm();

    expect(mutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('開始予定日は期限以前の日付にしてください');
    wrapper.unmount();
  });

  it.each([
    ['と同じ日', '2026-10-23'],
    ['より後の日', '2026-10-24'],
  ])('期限が最終期限%sなら送らずに警告する', async (_, soft) => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('期限の矛盾');
    await pickDate('softDeadline', soft);
    await pickDate('hardDeadline', '2026-10-23');
    expect(datesChip().getAttribute('aria-invalid')).toBe('true');
    expect(document.body.querySelector(DATE_PANEL)?.textContent).toContain(DEADLINE_ORDER_MESSAGE);

    await submitForm();

    expect(mutateAsync).not.toHaveBeenCalled();
    const alerts = [...document.body.querySelectorAll('[role="alert"]')].map((a) => a.textContent);
    expect(alerts.some((text) => text?.includes(DEADLINE_ORDER_MESSAGE))).toBe(true);
    wrapper.unmount();
  });

  it('開始予定日と期限の矛盾が重なると、パネルと送信の警告は同じ開始予定日の文言を出す', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('二重の矛盾');
    await pickDate('plannedStartOn', '2026-10-24');
    await pickDate('softDeadline', '2026-10-23');
    await pickDate('hardDeadline', '2026-10-23');
    const panel = document.body.querySelector(DATE_PANEL)?.textContent ?? '';
    expect(panel).toContain('開始予定日が期限より後になっています');
    expect(panel).not.toContain(DEADLINE_ORDER_MESSAGE);

    await submitForm();

    expect(mutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('開始予定日は期限以前の日付にしてください');
    wrapper.unmount();
  });

  it('期限が最終期限の前日なら送る', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('期限の順');
    await pickDate('softDeadline', '2026-10-22');
    await pickDate('hardDeadline', '2026-10-23');
    expect(datesChip().getAttribute('aria-invalid')).toBeNull();

    await submitForm();

    expect(mutateAsync.mock.calls[0][0].body).toMatchObject({
      soft_deadline: '2026-10-22T00:00:00.000Z',
      hard_deadline: '2026-10-23T00:00:00.000Z',
    });
    expect(document.body.textContent).not.toContain(DEADLINE_ORDER_MESSAGE);
    wrapper.unmount();
  });

  /** 行を押さずに、今の行のカレンダーで日を押す */
  async function clickDay(date: string) {
    const day = document.body.querySelector<HTMLElement>(`${DATE_PANEL} [data-date="${date}"]`);
    if (!day) throw new Error(`${date} not found in the calendar`);
    day.click();
    await nextTick();
    await nextTick();
  }

  const activeRow = () =>
    document.body
      .querySelector('[data-date-field][aria-pressed="true"]')
      ?.getAttribute('data-date-field');

  it('環境設定が既定（有効）なら、開始予定日から行を押さずに 3 つ続けて選んで送れる', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('続けて選ぶ');
    datesChip().click();
    await nextTick();
    document.body.querySelector<HTMLElement>('[data-date-field="plannedStartOn"]')!.click();
    await nextTick();
    await clickDay('2026-10-19');
    await clickDay('2026-10-23');
    await clickDay('2026-10-31');

    await submitForm();

    expect(mutateAsync.mock.calls[0][0].body).toMatchObject({
      planned_start_on: '2026-10-19',
      soft_deadline: '2026-10-23T00:00:00.000Z',
      hard_deadline: '2026-10-31T00:00:00.000Z',
    });
    wrapper.unmount();
  });

  it('環境設定で切ると、開始予定日を選んでも行は進まない', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    try {
      usePreferencesStore().set('advanceDateRowOnPick', false);
      const wrapper = mountDialog(queryClient, { plugins: [pinia] });
      await nextTick();
      datesChip().click();
      await nextTick();
      document.body.querySelector<HTMLElement>('[data-date-field="plannedStartOn"]')!.click();
      await nextTick();
      await clickDay('2026-10-19');

      expect(activeRow()).toBe('plannedStartOn');
      wrapper.unmount();
    } finally {
      setActivePinia(undefined);
    }
  });
});

describe('CreateTaskDialog label selection', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false },
        mutations: { retry: false },
      },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('ラベルの画像・絵文字・色の丸を選択肢に表示し、選択後はチップにも表示する', async () => {
    const iconUrl = '/label.png';
    const wrapper = mountDialog(queryClient, {
      labels: [
        { ...labels[0], icon_emoji: '🐛' },
        { ...labels[1], icon_url: iconUrl },
        { ...labels[1], id: 'label-docs', name: 'docs' },
      ],
    });
    await nextTick();

    const bug = labelOption('bug');
    const feature = labelOption('feature');
    const docs = labelOption('docs');
    expect(
      [...bug.querySelectorAll('[aria-hidden="true"]')].map((element) => element.textContent),
    ).toContain('🐛');
    expect(feature.querySelector('img[aria-hidden="true"]')?.getAttribute('src')).toBe(iconUrl);
    expect(docs.querySelectorAll('[style*="background-color"]')).toHaveLength(1);
    expect(docs.querySelector('[style*="background-color"]')?.getAttribute('aria-hidden')).toBe(
      'true',
    );
    expect(bug.querySelector('[style*="background-color"]')).toBeNull();
    expect(feature.querySelector('[style*="background-color"]')).toBeNull();
    expect([bug, feature, docs].map(accessibleText)).toEqual(['bug', 'feature', 'docs']);

    bug.click();
    await nextTick();
    labelOption('feature').click();
    await nextTick();
    expect(labelOption('bug').getAttribute('aria-selected')).toBe('true');
    expect(labelOption('feature').getAttribute('aria-selected')).toBe('true');
    const chip = document.getElementById('task-labels-value')!;
    expect(chip.querySelector('img')?.getAttribute('src')).toBe(iconUrl);
    expect(chip.textContent).toContain('🐛');
    wrapper.unmount();
  });

  it('選択したラベルの label_ids を作成リクエストに含める', async () => {
    const wrapper = mountDialog(queryClient, { labels });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('ラベル付きで作成');
    expect(document.getElementById('task-labels-value')?.textContent?.trim()).toBe('ラベル');

    labelOption('feature').click();
    await nextTick();
    expect(labelOption('feature').getAttribute('aria-selected')).toBe('true');
    // 選んだラベルは欄の中にも出る
    expect(document.getElementById('task-labels-value')?.textContent).toContain('feature');

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync).toHaveBeenCalledTimes(1);
    expect(mutateAsync.mock.calls[0][0].body.label_ids).toEqual(['label-feature']);
    wrapper.unmount();
  });

  it('未選択なら label_ids をリクエストに含めない', async () => {
    const wrapper = mountDialog(queryClient, { labels });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('ラベルなしで作成');

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync).toHaveBeenCalledTimes(1);
    expect(mutateAsync.mock.calls[0][0].body.label_ids).toBeUndefined();
    wrapper.unmount();
  });

  it('トグル解除でラベルの選択が外れる', async () => {
    const wrapper = mountDialog(queryClient, { labels });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('トグル確認');

    labelOption('bug').click();
    await nextTick();
    labelOption('bug').click();
    await nextTick();
    expect(labelOption('bug').getAttribute('aria-selected')).toBe('false');

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.label_ids).toBeUndefined();
    wrapper.unmount();
  });

  it('projectId が変わったら旧プロジェクトのラベル選択を持ち越さない', async () => {
    const wrapper = mountDialog(queryClient, { labels });
    await nextTick();
    labelOption('bug').click();
    await nextTick();

    const otherLabels = [
      {
        id: 'label-campaign',
        name: 'campaign',
        description: '',
        color: '#8b5cf6',
        icon_url: null,
        project_id: 'other-project-uuid',
      },
    ];
    await wrapper.setProps({ projectId: 'other-project-uuid', labels: otherLabels });
    await nextTick();

    expect(labelOption('campaign').getAttribute('aria-selected')).toBe('false');
    await new DOMWrapper(getTitleInput()).setValue('切替後の作成');
    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync).toHaveBeenCalledTimes(1);
    expect(mutateAsync.mock.calls[0][0].params.path.project_id).toBe('other-project-uuid');
    expect(mutateAsync.mock.calls[0][0].body.label_ids).toBeUndefined();
    wrapper.unmount();
  });

  it('ラベル一覧の再取得で消えた ID は選択から外れて送信されない', async () => {
    const wrapper = mountDialog(queryClient, { labels });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('削除済みラベル');
    labelOption('bug').click();
    await nextTick();
    labelOption('feature').click();
    await nextTick();

    await wrapper.setProps({ labels: labels.filter((label) => label.id !== 'label-bug') });
    await nextTick();

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.label_ids).toEqual(['label-feature']);
    wrapper.unmount();
  });

  it('labels が undefined（ロード中・エラー）になっても選択は保持される', async () => {
    const wrapper = mountDialog(queryClient, { labels });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('取得中の選択保持');
    labelOption('feature').click();
    await nextTick();

    await wrapper.setProps({ labels: undefined, labelsLoading: true });
    await nextTick();
    await wrapper.setProps({ labels, labelsLoading: false });
    await nextTick();

    expect(labelOption('feature').getAttribute('aria-selected')).toBe('true');
    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.label_ids).toEqual(['label-feature']);
    wrapper.unmount();
  });
});

describe('CreateTaskDialog labels query states', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false },
        mutations: { retry: false },
      },
    });
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  function labelsGroup() {
    return document.body.querySelector('[role="group"][aria-labelledby="task-labels-label"]');
  }

  it('ロード中はラベル欄にロード中表示を出す', async () => {
    const wrapper = mountDialog(queryClient, { labelsLoading: true });
    await nextTick();

    const group = labelsGroup();
    expect(group).not.toBeNull();
    expect(group?.textContent).toContain('ラベルを読み込み中');
    expect(group?.querySelector('button')).toBeNull();
    wrapper.unmount();
  });

  it('取得エラーはエラー表示と再試行を出し、正常な空一覧と区別する', async () => {
    const wrapper = mountDialog(queryClient, { labelsError: true });
    await nextTick();

    const group = labelsGroup();
    expect(group?.textContent).toContain('ラベルの取得に失敗しました');
    const retry = Array.from(group?.querySelectorAll('button') ?? []).find(
      (el) => el.textContent?.trim() === '再試行',
    );
    if (!retry) throw new Error('retry button not found');
    retry.click();
    await nextTick();
    expect(wrapper.emitted('retryLabels')).toHaveLength(1);
    wrapper.unmount();
  });

  it('優先度・ステータス・担当者・ラベルの一覧をトップレイヤーに出す', async () => {
    const wrapper = mountDialog(queryClient, { members, labels });
    await nextTick();

    for (const name of ['優先度', 'ステータス', '担当者', 'ラベル']) {
      // 選択中の値があると読み上げ名は「優先度: 中」の形になる
      const trigger = document.body.querySelector(`button[aria-label^="${name}"]`);
      expect(trigger, name).not.toBeNull();
      expect(trigger!.closest('[data-menu-top-layer]'), name).not.toBeNull();
    }
    wrapper.unmount();
  });

  it('優先度メニューの各行に PRIORITY_CONFIG の色の旗が出て、行の名前に旗は混ざらない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();

    const trigger = pickerTrigger(document.body, '優先度');
    expect(pickerOptions(trigger)).toHaveLength(Object.keys(PRIORITY_CONFIG).length);
    for (const config of Object.values(PRIORITY_CONFIG)) {
      const option = pickerOption(trigger, config.label);
      // 色を持つ svg が旗。選択中のチェック印（色を持たない）とは区別する
      const flags = [...option.querySelectorAll<SVGElement>('svg')].filter(
        (svg) => svg.style.color,
      );
      expect(flags, config.label).toHaveLength(1);
      // 旗は飾りなので読み上げから外れる。行の名前は項目名だけ
      expect(flags[0].getAttribute('aria-hidden'), config.label).toBe('true');
      const probe = document.createElement('span');
      probe.style.color = config.color;
      expect(flags[0].style.color, config.label).toBe(probe.style.color);
      // 色の点（color）と旗を二重に出さない
      expect(option.querySelector('[style*="background-color"]'), config.label).toBeNull();
      expect(accessibleText(option), config.label).toBe(config.label);
    }
    wrapper.unmount();
  });

  it('正常な 0 件ではラベル欄を表示しない', async () => {
    const wrapper = mountDialog(queryClient, { labels: [] });
    await nextTick();

    expect(labelsGroup()).toBeNull();
    wrapper.unmount();
  });

  it('ラベル欄は role=group で「ラベル」見出しに関連付く', async () => {
    const wrapper = mountDialog(queryClient, { labels });
    await nextTick();

    const group = labelsGroup();
    expect(group).not.toBeNull();
    const heading = document.getElementById('task-labels-label');
    expect(heading?.textContent).toContain('ラベル');
    expect(group?.contains(heading)).toBe(true);
    wrapper.unmount();
  });
});

describe('CreateTaskDialog assignee selection', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false },
        mutations: { retry: false },
      },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  /** 担当者のチップ（Picker のトリガー） */
  function assigneeTrigger() {
    return pickerTrigger(document.body, '担当者');
  }

  /** 担当者の候補（Picker の option）を名で引く。閉じていても DOM にある */
  function memberButton(name: string) {
    return pickerOption(assigneeTrigger(), name);
  }

  /**
   * 担当者は作成後にしか付けられなかった。作成時に選べると、割り当て済みの状態で
   * 一覧に出せる。role は詳細から付けるときと同じ primary に揃える。
   */
  it('選択した担当者を assignees として作成リクエストに含める', async () => {
    const wrapper = mountDialog(queryClient, { members });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('担当者付きで作成');

    expect(assigneeTrigger().textContent).toContain('担当者');
    memberButton('yupix').click();
    await nextTick();
    expect(memberButton('yupix').getAttribute('aria-selected')).toBe('true');
    // 選んだ人は欄の中にも出る
    expect(assigneeTrigger().textContent).toContain('yupix');

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.assignees).toEqual([
      { user_id: 'user-1', role: 'primary' },
    ]);
    wrapper.unmount();
  });

  it('部署を選ぶと属する全員を assignees として作成リクエストに含める', async () => {
    const wrapper = mountDialog(queryClient, {
      members: [
        { id: 'user-1', username: 'yupix', avatar_url: null, department: '開発' },
        { id: 'user-2', username: 'sousuke', avatar_url: null, department: '開発' },
        { id: 'user-3', username: 'kousuke', avatar_url: null, department: '営業' },
      ],
    });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('部署でまとめて作成');

    memberButton('部署「開発」の全員').click();
    await nextTick();
    // チップには先頭の 1 人と残りの人数だけ出す
    expect(assigneeTrigger().textContent).toContain('yupix +1');
    expect(memberButton('sousuke').getAttribute('aria-selected')).toBe('true');

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.assignees).toEqual([
      { user_id: 'user-1', role: 'primary' },
      { user_id: 'user-2', role: 'primary' },
    ]);
    wrapper.unmount();
  });

  it('担当者を選ばなければ assignees を送らない', async () => {
    const wrapper = mountDialog(queryClient, { members });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('未割当で作成');

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.assignees).toBeUndefined();
    wrapper.unmount();
  });

  it('トグル解除で担当者の選択が外れる', async () => {
    const wrapper = mountDialog(queryClient, { members });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('選んで外す');

    memberButton('yupix').click();
    await nextTick();
    memberButton('yupix').click();
    await nextTick();

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.assignees).toBeUndefined();
    wrapper.unmount();
  });

  // 候補の再取得で消えた利用者を送ると、backend が 404 で弾く（ラベルと同じ理由）
  it('候補の再取得で消えた ID は選択から外れて送信されない', async () => {
    const wrapper = mountDialog(queryClient, { members });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('抜けた人を送らない');

    memberButton('yupix').click();
    memberButton('sousuke').click();
    await nextTick();

    await wrapper.setProps({ members: [members[1]] });
    await nextTick();

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.assignees).toEqual([
      { user_id: 'user-2', role: 'primary' },
    ]);
    wrapper.unmount();
  });

  it('members が undefined（ロード中・エラー）になっても選択は保持される', async () => {
    const wrapper = mountDialog(queryClient, { members });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('取得が揺れても保つ');

    memberButton('yupix').click();
    await nextTick();

    await wrapper.setProps({ members: undefined, membersLoading: true });
    await nextTick();
    await wrapper.setProps({ members, membersLoading: false });
    await nextTick();

    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();

    expect(mutateAsync.mock.calls[0][0].body.assignees).toEqual([
      { user_id: 'user-1', role: 'primary' },
    ]);
    wrapper.unmount();
  });
});

describe('CreateTaskDialog assignable-users query states', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('ロード中は担当者欄にロード中表示を出す', async () => {
    const wrapper = mountDialog(queryClient, { membersLoading: true });
    await nextTick();

    expect(document.body.textContent).toContain('担当者');
    expect(document.body.textContent).toContain('メンバーを読み込み中...');
    wrapper.unmount();
  });

  it('取得エラーはエラー表示と再試行を出し、正常な空一覧と区別する', async () => {
    const wrapper = mountDialog(queryClient, { membersError: true });
    await nextTick();

    expect(document.body.textContent).toContain('メンバーの取得に失敗しました');
    const retry = [...document.body.querySelectorAll('button')].find(
      (el) => el.textContent?.trim() === '再試行',
    );
    expect(retry).toBeDefined();
    retry!.click();
    await nextTick();
    expect(wrapper.emitted('retryMembers')).toHaveLength(1);
    wrapper.unmount();
  });

  // 候補が 0 人なのは正常な状態。節ごと出さない（ラベルと同じ）
  it('正常な 0 件では担当者欄を表示しない', async () => {
    const wrapper = mountDialog(queryClient, { members: [] });
    await nextTick();

    expect(document.body.textContent).not.toContain('担当者');
    wrapper.unmount();
  });

  it('担当者欄は role=group で「担当者」見出しに関連付く', async () => {
    const wrapper = mountDialog(queryClient, { members });
    await nextTick();

    const group = document.body.querySelector('[aria-labelledby="task-assignees-label"]');
    expect(group).not.toBeNull();
    expect(group!.getAttribute('role')).toBe('group');
    expect(document.getElementById('task-assignees-label')?.textContent).toContain('担当者');
    wrapper.unmount();
  });
});

describe('CreateTaskDialog initialTitle', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    queryClient = new QueryClient();
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('開いたときにタイトルの初期値を入れる', async () => {
    const wrapper = mountDialog(queryClient, { initialTitle: '選択した文' });
    await nextTick();

    expect(getTitleInput().value).toBe('選択した文');
    wrapper.unmount();
  });

  it('閉じて開き直すと、その時点の初期値を入れ直す', async () => {
    const wrapper = mountDialog(queryClient, { open: false, initialTitle: '一度目' });
    await wrapper.setProps({ open: true });
    await nextTick();
    getTitleInput().value = '書き換えた';
    getTitleInput().dispatchEvent(new Event('input'));

    await wrapper.setProps({ open: false });
    await wrapper.setProps({ initialTitle: '二度目', open: true });
    await nextTick();

    expect(getTitleInput().value).toBe('二度目');
    wrapper.unmount();
  });

  it('指定しなければ空のまま（既存の呼び出し元）', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();

    expect(getTitleInput().value).toBe('');
    wrapper.unmount();
  });
});

describe('CreateTaskDialog similar tasks', () => {
  let queryClient: QueryClient;

  const similarHit = { id: 'task-7', seq_id: 7, title: 'ログイン画面の修正', score: 0.5 };
  const json = (data: unknown, status = 200) =>
    new Response(JSON.stringify(data), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  /** 似ているタスクの問い合わせ（GET /tasks/similar）だけを拾う */
  const similarRequests = (fetchMock: ReturnType<typeof vi.fn>) =>
    fetchMock.mock.calls
      .map(([request]) => new URL((request as Request).url))
      .filter((url) => url.pathname.endsWith('/tasks/similar'));
  const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
  /** debounce（300ms）を確実に過ぎるまで待つ */
  const afterDebounce = () => sleep(400);

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    navigate.mockReset();
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    document.body.innerHTML = '';
  });

  it('入力後に似ているタスクを描画する', async () => {
    const fetchMock = vi.fn(async () => json({ tasks: [similarHit] }));
    vi.stubGlobal('fetch', fetchMock);
    const wrapper = mountDialog(queryClient);
    await nextTick();

    await new DOMWrapper(getTitleInput()).setValue('  ログイン画面  ');

    await vi.waitFor(() => {
      expect(document.body.querySelector('[data-similar-tasks]')?.textContent).toContain(
        'ログイン画面の修正',
      );
    });
    const [url] = similarRequests(fetchMock);
    expect(url?.pathname).toBe('/api/v1/tenants/tenant-uuid/projects/project-uuid/tasks/similar');
    expect(url?.searchParams.get('title')).toBe('ログイン画面');
    expect(url?.searchParams.get('limit')).toBe('5');
    expect(url?.searchParams.has('exclude_task_id')).toBe(false);
    wrapper.unmount();
  });

  it.each([
    ['空白のみ', '   '],
    ['1 文字', ' ロ '],
  ])('%s では問い合わせない', async (_, value) => {
    const fetchMock = vi.fn(async () => json({ tasks: [similarHit] }));
    vi.stubGlobal('fetch', fetchMock);
    const wrapper = mountDialog(queryClient);
    await nextTick();

    await new DOMWrapper(getTitleInput()).setValue(value);
    await afterDebounce();
    await flushPromises();

    expect(similarRequests(fetchMock)).toHaveLength(0);
    expect(document.body.querySelector('[data-similar-tasks]')).toBeNull();
    wrapper.unmount();
  });

  it('候補を押すと別タブで詳細を開き、ダイアログも入力も残す', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => json({ tasks: [similarHit] })),
    );
    const open = vi.fn();
    vi.stubGlobal('open', open);
    const wrapper = mountDialog(queryClient);
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('ログイン画面');

    const link = await vi.waitFor(() => {
      const el = document.body.querySelector<HTMLAnchorElement>('[data-similar-tasks] a');
      if (!el) throw new Error('候補がまだ出ていない');
      return el;
    });
    expect(link.getAttribute('href')).toBe('/acme/projects/PROJ/tasks/PROJ-7');
    link.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }));
    await nextTick();

    expect(open).toHaveBeenCalledWith('/acme/projects/PROJ/tasks/PROJ-7', '_blank', 'noopener');
    expect(navigate).not.toHaveBeenCalled();
    expect(wrapper.emitted('update:open')).toBeUndefined();
    expect(getTitleInput().value).toBe('ログイン画面');
    wrapper.unmount();
  });

  it('入力を消した後に旧タイトルの応答が届いても表示しない', async () => {
    let resolveOld: ((response: Response) => void) | undefined;
    const fetchMock = vi.fn(
      () =>
        new Promise<Response>((resolve) => {
          resolveOld = resolve;
        }),
    );
    vi.stubGlobal('fetch', fetchMock);
    const wrapper = mountDialog(queryClient);
    await nextTick();
    const titleInput = new DOMWrapper(getTitleInput());

    await titleInput.setValue('ログイン画面');
    await vi.waitFor(() => expect(similarRequests(fetchMock)).toHaveLength(1));
    await titleInput.setValue('');
    // debounce が追いつく前（問い合わせの key がまだ旧タイトル）に旧応答が届く
    resolveOld?.(json({ tasks: [similarHit] }));
    await flushPromises();

    expect(document.body.querySelector('[data-similar-tasks]')).toBeNull();
    await afterDebounce();
    await flushPromises();
    expect(document.body.querySelector('[data-similar-tasks]')).toBeNull();
    wrapper.unmount();
  });

  it('似ているタスクの取得に失敗しても作成できる', async () => {
    const fetchMock = vi.fn(async () => json({ message: 'internal-error' }, 500));
    vi.stubGlobal('fetch', fetchMock);
    const wrapper = mountDialog(queryClient);
    await nextTick();

    await new DOMWrapper(getTitleInput()).setValue('ログイン画面');
    await vi.waitFor(() => expect(similarRequests(fetchMock)).toHaveLength(1));
    await flushPromises();

    expect(document.body.querySelector('[data-similar-tasks]')).toBeNull();
    const submit = document.body.querySelector<HTMLButtonElement>('button[type="submit"]');
    expect(submit?.disabled).toBe(false);
    await new DOMWrapper(getForm()).trigger('submit');
    await flushPromises();
    expect(mutateAsync).toHaveBeenCalledTimes(1);
    expect(wrapper.emitted('created')?.[0]).toEqual([createdTask, { keepOpen: false }]);
    wrapper.unmount();
  });
});

describe('CreateTaskDialog initialAssigneeIds', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    setActivePinia(undefined);
    document.body.innerHTML = '';
  });

  const confirmOpen = () => !!findButton('破棄する')?.closest('dialog[open]');
  const assigneeTrigger = () => pickerTrigger(document.body, '担当者');
  const submit = async () => {
    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();
  };

  function selfAssignmentPinia(enabled: boolean) {
    const pinia = createPinia();
    useAuthStore(pinia).setUser({
      id: 'user-1',
      username: 'yupix',
      email: 'yupix@example.com',
      email_verified: true,
      is_admin: false,
      is_suspended: false,
      totp_enabled: false,
    });
    usePreferencesStore(pinia).set('assignSelfOnCreate', enabled);
    return pinia;
  }

  it('環境設定が有効なら hydrate 後に自分を選び、続けて作成しても自分を送る', async () => {
    isHydrated.value = false;
    const wrapper = mountDialog(queryClient, { members, plugins: [selfAssignmentPinia(true)] });
    await nextTick();
    expect(assigneeTrigger().textContent).not.toContain('yupix');
    isHydrated.value = true;
    await nextTick();
    expect(assigneeTrigger().textContent).toContain('yupix');
    const keepOpen = [
      ...document.body.querySelectorAll<HTMLInputElement>('input[type="checkbox"]'),
    ].find((input) => input.closest('label')?.textContent?.includes('続けて作成'))!;
    await new DOMWrapper(keepOpen).setValue(true);

    for (const title of ['1 件目', '2 件目']) {
      await new DOMWrapper(getTitleInput()).setValue(title);
      await submit();
    }

    expect(wrapper.emitted('created')).toHaveLength(2);
    expect(mutateAsync.mock.calls.map(([input]) => input.body.assignees)).toEqual([
      [{ user_id: 'user-1', role: 'primary' }],
      [{ user_id: 'user-1', role: 'primary' }],
    ]);
    wrapper.unmount();
  });

  it.each([
    { enabled: false, candidates: members, initialAssigneeIds: undefined },
    { enabled: true, candidates: members.slice(1), initialAssigneeIds: undefined },
    { enabled: true, candidates: undefined, initialAssigneeIds: undefined },
    { enabled: true, candidates: members, initialAssigneeIds: [] },
  ])('環境設定・候補・明示指定に従って未割当で作成できる %#', async (options) => {
    const wrapper = mountDialog(queryClient, {
      members: options.candidates,
      initialAssigneeIds: options.initialAssigneeIds,
      plugins: [selfAssignmentPinia(options.enabled)],
    });
    await new DOMWrapper(getTitleInput()).setValue('未割当');
    await submit();
    expect(mutateAsync.mock.calls[0][0].body.assignees).toBeUndefined();
    wrapper.unmount();
  });

  it('初期担当者を assignees として送る', async () => {
    const wrapper = mountDialog(queryClient, { members, initialAssigneeIds: ['user-1'] });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('自分に割り当て');
    expect(assigneeTrigger().textContent).toContain('yupix');

    await submit();

    expect(mutateAsync.mock.calls[0][0].body.assignees).toEqual([
      { user_id: 'user-1', role: 'primary' },
    ]);
    wrapper.unmount();
  });

  it('初期担当者のままなら確認せずに閉じる', async () => {
    const wrapper = mountDialog(queryClient, { members, plugins: [selfAssignmentPinia(true)] });
    await nextTick();
    expect(assigneeTrigger().textContent).toContain('yupix');

    pressEscape();
    await nextTick();

    expect(confirmOpen()).toBe(false);
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);
    wrapper.unmount();
  });

  it('初期担当者を外すと確認し、送信では assignees を送らない', async () => {
    const wrapper = mountDialog(queryClient, { members, plugins: [selfAssignmentPinia(true)] });
    await nextTick();
    pickerOption(assigneeTrigger(), 'yupix（自分）').click();
    await wrapper.setProps({ members: [...members] });
    expect(assigneeTrigger().textContent).not.toContain('yupix');

    pressEscape();
    await nextTick();
    expect(confirmOpen()).toBe(true);
    clickButton('戻る');
    await nextTick();

    await new DOMWrapper(getTitleInput()).setValue('未割当で作成');
    await submit();
    expect(mutateAsync.mock.calls[0][0].body.assignees).toBeUndefined();
    wrapper.unmount();
  });

  it('候補に無い初期担当者は入れず、確認も出さない', async () => {
    const wrapper = mountDialog(queryClient, { members, initialAssigneeIds: ['stranger'] });
    await nextTick();

    pressEscape();
    await nextTick();
    expect(confirmOpen()).toBe(false);
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);

    await new DOMWrapper(getTitleInput()).setValue('候補外');
    await submit();
    expect(mutateAsync.mock.calls[0][0].body.assignees).toBeUndefined();
    wrapper.unmount();
  });

  it('閉じて開き直すと初期担当者が入り直す', async () => {
    const wrapper = mountDialog(queryClient, { members, initialAssigneeIds: ['user-1'] });
    await nextTick();
    pickerOption(assigneeTrigger(), 'yupix').click();
    await nextTick();
    expect(assigneeTrigger().textContent).not.toContain('yupix');

    await wrapper.setProps({ open: false });
    await wrapper.setProps({ open: true });
    await nextTick();

    expect(assigneeTrigger().textContent).toContain('yupix');
    wrapper.unmount();
  });

  it('候補が未取得の間は初期担当者を入れず、送信でも assignees を送らない', async () => {
    const wrapper = mountDialog(queryClient, { initialAssigneeIds: ['user-1'] });
    await nextTick();
    await new DOMWrapper(getTitleInput()).setValue('候補の取得前');

    await submit();

    expect(mutateAsync.mock.calls[0][0].body.assignees).toBeUndefined();
    wrapper.unmount();
  });

  it('候補が後から届くと初期担当者が入り、確認せずに閉じる', async () => {
    const wrapper = mountDialog(queryClient, {
      membersLoading: true,
      initialAssigneeIds: ['user-1'],
    });
    await nextTick();

    await wrapper.setProps({ members, membersLoading: false });
    await nextTick();
    expect(assigneeTrigger().textContent).toContain('yupix');

    pressEscape();
    await nextTick();
    expect(confirmOpen()).toBe(false);
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false]);
    wrapper.unmount();
  });

  it('候補が届いたあとに外した担当者は、候補が再取得されても入れ直さない', async () => {
    // 候補が届く前は担当者の欄が出ず、利用者が触れない。触れるのは届いたあとなので、
    // 触ったあとに候補の配列が差し替わる（再取得）場合で上書きされないことを確かめる
    const wrapper = mountDialog(queryClient, {
      membersLoading: true,
      initialAssigneeIds: ['user-1'],
    });
    await wrapper.setProps({ members, membersLoading: false });
    await nextTick();
    pickerOption(assigneeTrigger(), 'yupix').click();
    await nextTick();
    expect(assigneeTrigger().textContent).not.toContain('yupix');

    await wrapper.setProps({ members: members.map((user) => ({ ...user })) });
    await nextTick();

    expect(assigneeTrigger().textContent).not.toContain('yupix');
    await new DOMWrapper(getTitleInput()).setValue('外したまま');
    await submit();
    expect(mutateAsync.mock.calls[0][0].body.assignees).toBeUndefined();
    wrapper.unmount();
  });
});

describe('CreateTaskDialog の種別', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    isHydrated.value = true;
    isPending.value = false;
    mutateAsync.mockReset();
    mutateAsync.mockResolvedValue(createdTask);
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  function typeTrigger() {
    return pickerTrigger(document.body, '種別');
  }

  async function submitWithTitle(title: string) {
    await new DOMWrapper(getTitleInput()).setValue(title);
    getForm().dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await flushPromises();
  }

  it('チップ列の先頭に種別を出し、選択肢は「種別なし」と各種別で、色の点が付く', async () => {
    const wrapper = mountDialog(queryClient, { taskTypes });
    await nextTick();

    const chips = document.body.querySelector('[data-task-chips]')!;
    expect(chips.firstElementChild?.querySelector('button[aria-label^="種別"]')).not.toBeNull();
    const trigger = typeTrigger();
    expect(trigger.textContent?.trim()).toBe('種別');
    expect(pickerOptions(trigger).map((option) => accessibleText(option))).toEqual([
      '種別なし',
      'タスク',
      'バグ',
    ]);
    expect(
      pickerOption(trigger, 'バグ').querySelector('[style*="background-color"]'),
    ).not.toBeNull();
    expect(trigger.closest('[data-menu-top-layer]')).not.toBeNull();
    wrapper.unmount();
  });

  it('選んだ種別を task_type_id として作成リクエストに含め、引き金に名前と色を出す', async () => {
    const wrapper = mountDialog(queryClient, { taskTypes });
    await nextTick();

    pickerOption(typeTrigger(), 'バグ').click();
    await nextTick();
    expect(typeTrigger().textContent).toContain('バグ');
    expect(typeTrigger().querySelector('[style*="background-color"]')).not.toBeNull();
    expect(document.body.querySelector<HTMLInputElement>('input[name="task_type_id"]')?.value).toBe(
      'type-bug',
    );

    await submitWithTitle('種別つき');

    expect(mutateAsync).toHaveBeenCalledTimes(1);
    expect(mutateAsync.mock.calls[0][0].body.task_type_id).toBe('type-bug');
    wrapper.unmount();
  });

  it('選ばなければ、「種別なし」に戻しても task_type_id を送らない', async () => {
    const wrapper = mountDialog(queryClient, { taskTypes });
    await nextTick();
    await submitWithTitle('種別なし');
    expect(mutateAsync.mock.calls[0][0].body).not.toHaveProperty('task_type_id');

    pickerOption(typeTrigger(), 'バグ').click();
    await nextTick();
    pickerOption(typeTrigger(), '種別なし').click();
    await nextTick();
    await submitWithTitle('戻した');

    expect(mutateAsync.mock.calls[1][0].body).not.toHaveProperty('task_type_id');
    wrapper.unmount();
  });

  it('種別だけ選んでも確認し、作成後は未選択に戻る', async () => {
    const wrapper = mountDialog(queryClient, { taskTypes });
    await nextTick();
    pickerOption(typeTrigger(), 'バグ').click();
    await nextTick();

    pressEscape();
    await nextTick();
    expect(!!findButton('破棄する')?.closest('dialog[open]')).toBe(true);
    clickButton('戻る');
    await nextTick();

    await submitWithTitle('作成する');
    expect(typeTrigger().textContent?.trim()).toBe('種別');
    wrapper.unmount();
  });

  it('候補が渡されなければ（未指定・0 件）チップを出さない', async () => {
    const wrapper = mountDialog(queryClient);
    await nextTick();
    expect(document.body.querySelector('button[aria-label^="種別"]')).toBeNull();

    await wrapper.setProps({ taskTypes: [] });
    expect(document.body.querySelector('button[aria-label^="種別"]')).toBeNull();
    wrapper.unmount();
  });

  it('取得中は読み込み中を、失敗は再試行つきのエラーを出す', async () => {
    const wrapper = mountDialog(queryClient, { taskTypesLoading: true });
    await nextTick();
    const group = () =>
      document.body.querySelector('[role="group"][aria-labelledby="task-type-label"]');
    expect(group()?.textContent).toContain('種別を読み込み中');

    await wrapper.setProps({ taskTypesLoading: false, taskTypesError: true });
    expect(group()?.textContent).toContain('種別の取得に失敗しました');
    [...group()!.querySelectorAll('button')]
      .find((b) => b.textContent?.trim() === '再試行')!
      .click();
    await nextTick();
    expect(wrapper.emitted('retryTaskTypes')).toHaveLength(1);
    wrapper.unmount();
  });

  it('候補の取得し直しで選んだ種別が消えていたら外し、取得中（undefined）は保持する', async () => {
    const wrapper = mountDialog(queryClient, { taskTypes });
    await nextTick();
    pickerOption(typeTrigger(), 'バグ').click();
    await nextTick();

    await wrapper.setProps({ taskTypes: undefined, taskTypesLoading: true });
    await wrapper.setProps({ taskTypes, taskTypesLoading: false });
    expect(typeTrigger().textContent).toContain('バグ');

    await wrapper.setProps({ taskTypes: taskTypes.filter((t) => t.id !== 'type-bug') });
    await submitWithTitle('消えた種別');
    expect(mutateAsync.mock.calls[0][0].body).not.toHaveProperty('task_type_id');
    wrapper.unmount();
  });
});
