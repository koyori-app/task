// テストケースの一覧（docs/dev/features/account-settings.md から移した）
// - `profileHref` を渡したときだけ投稿者がプロフィールへのリンクになること

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { enableAutoUnmount, flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { nextTick, watch } from 'vue';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia, setActivePinia } from 'pinia';
import TaskComments from '../TaskComments.vue';
import { useAuthStore } from '@/stores/auth';
import { resetCommentDrafts } from '@/composables/useCommentDrafts';
import { stubRenderServer } from '@/composables/__tests__/render-server-stub';
import { resetRenderedComments } from '@/composables/useRenderedComment';
import { openMentionPickerSpy } from './comment-editor-stub';
import { failEndpoints } from '@/test-setup/failing-endpoints';
import type { CommentThread } from '@/composables/useTaskComments';
import type { ActivityItem } from '@/lib/task-activity';

// 実物の入力欄は CodeMirror で happy-dom では起動できない。配線だけを見る代役に替える
// （札・候補・IME の実物の挙動は stories/components/CommentEditor.stories.ts が実ブラウザで見る）
vi.mock('@/components/tasks/CommentEditor.vue', async () => ({
  default: (await import('./comment-editor-stub')).default,
}));

enableAutoUnmount(afterEach);
// happy-dom に ResizeObserver が無い（HoverCard が位置の追従に使う）
globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
};
let pinia: ReturnType<typeof createPinia>;
beforeEach(() => {
  resetCommentDrafts();
  pinia = createPinia();
  setActivePinia(pinia);
  signInAs('user-1');
  // 描画の口（POST /internal/render-description）は通信の失敗で答え、素の本文に倒す。
  // 描画の結果を見る試験は stubRenderServer で差し替える
  failEndpoints('/internal/render-description');
});
afterEach(() => vi.unstubAllGlobals());

function signInAs(id: string) {
  useAuthStore().setUser({
    id,
    email: `${id}@example.com`,
    username: id,
    email_verified: true,
    is_admin: false,
    is_suspended: false,
    totp_enabled: false,
  });
}

const user = { id: 'user-1', name: '田中太郎' };

function thread(id: string, body: string | null, overrides: Partial<CommentThread> = {}) {
  return {
    id,
    body,
    is_deleted: false,
    created_at: '2026-08-19T00:00:00Z',
    updated_at: '2026-08-19T00:00:00Z',
    user,
    replies: [],
    reactions: [],
    ...overrides,
  } satisfies CommentThread;
}

/** コメントの操作はメニューの中にある。パネルは閉じていても DOM に残る */
function menuItems(wrapper: VueWrapper, label: string) {
  return wrapper.findAll('[role="menuitem"]').filter((item) => item.text() === label);
}

// 欄の欠けた行も作るので、種別と payload は型で縛らない
type ActivityOverrides = Partial<Omit<ActivityItem, 'event_type' | 'payload'>> & {
  event_type?: string;
  payload?: unknown;
};

function activity(id: string, created_at: string, overrides: ActivityOverrides = {}) {
  return {
    id,
    created_at,
    event_type: 'status_changed',
    payload: { from: 'Todo', to: 'Done' },
    user,
    ...overrides,
  } as ActivityItem;
}

function mountComments(props: Partial<InstanceType<typeof TaskComments>['$props']> = {}) {
  return mount(TaskComments, {
    // 札のある本文は MentionHoverCard を置く（プロフィールの取得に QueryClient を使う）
    global: { plugins: [pinia, [VueQueryPlugin, { queryClient: new QueryClient() }]] },
    props: {
      threads: [],
      onSubmit: vi.fn(async () => true),
      onUpdate: vi.fn(async () => true),
      onDelete: vi.fn(async () => true),
      ...props,
    },
  });
}

describe('TaskComments の下書き（タスクごと）', () => {
  const box = (w: VueWrapper) => w.get('textarea[aria-label="コメントを入力"]');

  it('タスク A の下書きをタスク B の入力欄に出さず、A へ戻ると復元する', async () => {
    const wrapper = mountComments({ taskId: 'a' });
    await box(wrapper).setValue('A の下書き');
    await wrapper.setProps({ taskId: 'b' });
    expect((box(wrapper).element as HTMLTextAreaElement).value).toBe('');
    await wrapper.setProps({ taskId: 'a' });
    expect((box(wrapper).element as HTMLTextAreaElement).value).toBe('A の下書き');
  });

  it('別テナントの同じ表示用 ID（ENG-42）のタスクには下書きを出さない', async () => {
    const first = mountComments({ tenantId: 't-a', projectId: 'p-a', taskId: 'ENG-42' });
    await first.find('textarea').setValue('テナント A 向け');
    first.unmount();
    const other = mountComments({ tenantId: 't-b', projectId: 'p-b', taskId: 'ENG-42' });
    expect((other.find('textarea').element as HTMLTextAreaElement).value).toBe('');
    other.unmount();
    const back = mountComments({ tenantId: 't-a', projectId: 'p-a', taskId: 'ENG-42' });
    expect((back.find('textarea').element as HTMLTextAreaElement).value).toBe('テナント A 向け');
  });

  it('開き直し（再マウント）でも同じタスクの下書きが戻る', async () => {
    const first = mountComments({ taskId: 'a' });
    await box(first).setValue('書きかけ');
    first.unmount();
    const second = mountComments({ taskId: 'a' });
    expect((box(second).element as HTMLTextAreaElement).value).toBe('書きかけ');
  });

  it('利用者 A の下書きは同じタスクでも利用者 B の入力欄に復元しない', async () => {
    const first = mountComments({ taskId: 'a' });
    await box(first).setValue('A の書きかけ');
    first.unmount();
    signInAs('user-2');
    const second = mountComments({ taskId: 'a' });
    expect((box(second).element as HTMLTextAreaElement).value).toBe('');
    second.unmount();
    signInAs('user-1');
    const back = mountComments({ taskId: 'a' });
    expect((box(back).element as HTMLTextAreaElement).value).toBe('A の書きかけ');
  });

  it('clearUser（/me の一時障害でも呼ばれる）では下書きを消さない', async () => {
    const first = mountComments({ taskId: 'a' });
    await box(first).setValue('残る');
    first.unmount();
    useAuthStore().clearUser();
    signInAs('user-1');
    const second = mountComments({ taskId: 'a' });
    expect((box(second).element as HTMLTextAreaElement).value).toBe('残る');
  });

  it('投稿に成功したら下書きを消す（再マウントしても戻らない）', async () => {
    const wrapper = mountComments({ taskId: 'a' });
    await box(wrapper).setValue('送る');
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    wrapper.unmount();
    const again = mountComments({ taskId: 'a' });
    expect((box(again).element as HTMLTextAreaElement).value).toBe('');
  });
});

describe('TaskComments', () => {
  it('スレッドと返信を素テキストで表示し、HTML はエスケープされたまま出す', async () => {
    const wrapper = mountComments({
      threads: [
        thread('c-1', '一行目\n<script>alert(1)</script>', {
          replies: [
            {
              id: 'r-1',
              body: '返信本文',
              is_deleted: false,
              created_at: '2026-08-19T01:00:00Z',
              updated_at: '2026-08-19T01:00:00Z',
              user,
              reactions: [],
            },
          ],
        }),
      ],
    });

    // 一覧は親コメントだけを出す（返信はスレッド表示で見る）
    const listBodies = wrapper.findAll('[data-task-comment] p.whitespace-pre-wrap');
    expect(listBodies).toHaveLength(1);
    // v-html ではないため、タグはテキストとしてそのまま残る
    expect(listBodies[0].text()).toContain('<script>alert(1)</script>');
    expect(wrapper.find('script').exists()).toBe(false);

    // 返信件数のボタンでスレッドへ切り替えると、親と返信が並ぶ
    const openThread = wrapper.findAll('button').find((b) => b.text() === '1件の返信');
    expect(openThread).toBeDefined();
    await openThread!.trigger('click');
    const threadBodies = wrapper.findAll('[data-task-comment] p.whitespace-pre-wrap');
    expect(threadBodies).toHaveLength(2);
    expect(threadBodies[1].text()).toBe('返信本文');
    expect(wrapper.find('script').exists()).toBe(false);
  });

  it('profileHref を渡したときだけ投稿者をプロフィールへのリンクにする', () => {
    const linked = mountComments({
      threads: [thread('c-1', '本文')],
      profileHref: (userId: string) => `/acme/users/${userId}`,
    });
    const author = linked.find('[data-comment-author]');
    expect(author.element.tagName).toBe('A');
    expect(author.attributes('href')).toBe('/acme/users/user-1');
    expect(author.text()).toContain('田中太郎');

    const plain = mountComments({ threads: [thread('c-1', '本文')] });
    expect(plain.find('[data-comment-author]').element.tagName).toBe('SPAN');
    expect(plain.find('[data-comment-author]').attributes('href')).toBeUndefined();
  });

  it('コメントが無いときは空メッセージを出す', () => {
    const wrapper = mountComments();
    expect(wrapper.text()).toContain('アクティビティはまだありません');
  });

  it('一覧の読み込み失敗はリスト位置でエラー表示しつつ、投稿フォームは出したままにする', async () => {
    const onRetry = vi.fn();
    const wrapper = mountComments({ listError: true, onRetry });
    expect(wrapper.text()).toContain('コメントを読み込めませんでした');
    // 一覧の GET が失敗しても POST は独立に成功しうるため、書く導線は残す
    expect(wrapper.find('form').exists()).toBe(true);

    const retryButton = wrapper.findAll('button').find((button) => button.text() === '再試行');
    expect(retryButton).toBeDefined();
    await retryButton!.trigger('click');
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it('投稿は onSubmit を呼び、成功したら下書きを消す', async () => {
    const onSubmit = vi.fn(async () => true);
    const wrapper = mountComments({ onSubmit });

    const textarea = wrapper.get('textarea[aria-label="コメントを入力"]');
    await textarea.setValue('新しいコメント');
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    expect(onSubmit).toHaveBeenCalledWith('新しいコメント', undefined, false);
    expect((textarea.element as HTMLTextAreaElement).value).toBe('');
  });

  describe('本文の上限（65,536 字）', () => {
    const limit = 'a'.repeat(65_536);
    const message = '65,536文字以内で入力してください。';
    const submitButton = (wrapper: VueWrapper) =>
      wrapper.get('button[type="submit"]').element as HTMLButtonElement;

    it('上限ちょうどの投稿は送り、1 字超えたら理由を出して送らない', async () => {
      const onSubmit = vi.fn(async () => true);
      const wrapper = mountComments({ onSubmit });
      const textarea = wrapper.get('textarea[aria-label="コメントを入力"]');

      await textarea.setValue(`${limit}b`);
      expect(wrapper.text()).toContain(message);
      expect(submitButton(wrapper).disabled).toBe(true);
      await wrapper.get('form').trigger('submit');
      await flushPromises();
      expect(onSubmit).not.toHaveBeenCalled();

      // 前後の空白は送らないので数えない
      await textarea.setValue(`  ${limit}\n`);
      expect(wrapper.text()).not.toContain(message);
      expect(submitButton(wrapper).disabled).toBe(false);
      await wrapper.get('form').trigger('submit');
      await flushPromises();
      expect(onSubmit).toHaveBeenCalledWith(limit, undefined, false);
    });

    it('編集も 1 字超えたら理由を出して保存しない', async () => {
      const onUpdate = vi.fn(async () => true);
      const wrapper = mountComments({
        threads: [thread('c-1', '元の本文')],
        currentUserId: user.id,
        onUpdate,
      });
      await menuItems(wrapper, 'コメントを編集')[0]!.trigger('click');
      const editArea = wrapper.get('textarea[aria-label="コメントを編集"]');
      const saveButton = () =>
        wrapper.findAll('button').find((button) => button.text() === '保存')!;

      await editArea.setValue(`${limit}b`);
      expect(wrapper.text()).toContain(message);
      expect((saveButton().element as HTMLButtonElement).disabled).toBe(true);

      await editArea.setValue(limit);
      expect(wrapper.text()).not.toContain(message);
      await saveButton().trigger('click');
      await flushPromises();
      expect(onUpdate).toHaveBeenCalledWith('c-1', limit);
    });

    it('U+0085 だけの本文は API と同じく空白だけとみなして送らない', async () => {
      const onSubmit = vi.fn(async () => true);
      const wrapper = mountComments({ onSubmit });
      await wrapper.get('textarea[aria-label="コメントを入力"]').setValue('\u0085');
      expect(submitButton(wrapper).disabled).toBe(true);
      await wrapper.get('form').trigger('submit');
      await flushPromises();
      expect(onSubmit).not.toHaveBeenCalled();
    });
  });

  describe('貼り付けたファイルのアップロード中', () => {
    const editors = (w: VueWrapper) => w.findAllComponents({ name: 'CommentEditorStub' });

    it('入力欄が上げている間は送信を止め、終われば送れる', async () => {
      const onSubmit = vi.fn(async () => true);
      const wrapper = mountComments({ onSubmit });
      await wrapper.get('textarea[aria-label="コメントを入力"]').setValue('画像つきのコメント');
      const send = wrapper.get('button[type="submit"]');
      expect(send.attributes('disabled')).toBeUndefined();

      editors(wrapper)[0]!.vm.$emit('update:uploading', true);
      await nextTick();
      expect(send.attributes('disabled')).toBeDefined();
      // ボタンを押さずに form を submit しても送らない（途中の本文を送らない）
      await wrapper.get('form').trigger('submit');
      await flushPromises();
      expect(onSubmit).not.toHaveBeenCalled();

      editors(wrapper)[0]!.vm.$emit('update:uploading', false);
      await nextTick();
      expect(send.attributes('disabled')).toBeUndefined();
      await wrapper.get('form').trigger('submit');
      await flushPromises();
      expect(onSubmit).toHaveBeenCalledWith('画像つきのコメント', undefined, false);
    });

    it('編集の入力欄が上げている間は保存を止め、終われば保存できる', async () => {
      const onUpdate = vi.fn(async () => true);
      const wrapper = mountComments({
        threads: [thread('c-1', '元の本文')],
        currentUserId: user.id,
        onUpdate,
      });
      await menuItems(wrapper, 'コメントを編集')[0]!.trigger('click');
      await wrapper.get('textarea[aria-label="コメントを編集"]').setValue('直した本文');
      const save = wrapper.findAll('button').find((button) => button.text() === '保存')!;
      const editor = editors(wrapper).find((e) => e.props('ariaLabel') === 'コメントを編集')!;

      editor.vm.$emit('update:uploading', true);
      await nextTick();
      expect(save.attributes('disabled')).toBeDefined();
      await save.trigger('click');
      await flushPromises();
      expect(onUpdate).not.toHaveBeenCalled();

      editor.vm.$emit('update:uploading', false);
      await nextTick();
      expect(save.attributes('disabled')).toBeUndefined();
      await save.trigger('click');
      await flushPromises();
      expect(onUpdate).toHaveBeenCalledWith('c-1', '直した本文');
    });

    it('入力欄の submit（Ctrl+Enter）で送り、空の間とアップロード中は送らない', async () => {
      const onSubmit = vi.fn(async () => true);
      const wrapper = mountComments({ onSubmit });
      const composer = () => editors(wrapper)[0]!;

      composer().vm.$emit('submit');
      await flushPromises();
      expect(onSubmit).not.toHaveBeenCalled();

      await wrapper.get('textarea[aria-label="コメントを入力"]').setValue('キーで送る');
      composer().vm.$emit('update:uploading', true);
      await nextTick();
      composer().vm.$emit('submit');
      await flushPromises();
      expect(onSubmit).not.toHaveBeenCalled();

      composer().vm.$emit('update:uploading', false);
      await nextTick();
      composer().vm.$emit('submit');
      await flushPromises();
      expect(onSubmit).toHaveBeenCalledWith('キーで送る', undefined, false);
    });

    it('編集の入力欄の submit（Ctrl+Enter）で保存し、アップロード中と保存中は保存しない', async () => {
      const onUpdate = vi.fn(async () => true);
      const wrapper = mountComments({
        threads: [thread('c-1', '元の本文')],
        currentUserId: user.id,
        onUpdate,
      });
      await menuItems(wrapper, 'コメントを編集')[0]!.trigger('click');
      await wrapper.get('textarea[aria-label="コメントを編集"]').setValue('直した本文');
      const editor = () => editors(wrapper).find((e) => e.props('ariaLabel') === 'コメントを編集')!;

      editor().vm.$emit('update:uploading', true);
      await nextTick();
      editor().vm.$emit('submit');
      await flushPromises();
      expect(onUpdate).not.toHaveBeenCalled();
      editor().vm.$emit('update:uploading', false);

      await wrapper.setProps({
        commentOperations: {
          'c-1': {
            updating: true,
            deleting: false,
            visibilityPending: false,
            updateError: null,
            deleteError: null,
            visibilityError: null,
          },
        },
      });
      editor().vm.$emit('submit');
      await flushPromises();
      expect(onUpdate).not.toHaveBeenCalled();

      await wrapper.setProps({ commentOperations: {} });
      editor().vm.$emit('submit');
      await flushPromises();
      expect(onUpdate).toHaveBeenCalledWith('c-1', '直した本文');
    });

    it('テナントとプロジェクトが分かる時だけ、入力欄と編集の入力欄へ uploadFile を渡す', async () => {
      const without = mountComments({ threads: [thread('c-1', '本文')], currentUserId: user.id });
      await menuItems(without, 'コメントを編集')[0]!.trigger('click');
      expect(editors(without).map((e) => e.props('uploadFile'))).toEqual([undefined, undefined]);
      without.unmount();

      const wrapper = mountComments({
        threads: [thread('c-1', '本文')],
        currentUserId: user.id,
        tenantId: 't-1',
        projectId: 'p-1',
        taskId: 'ENG-1',
      });
      await menuItems(wrapper, 'コメントを編集')[0]!.trigger('click');
      expect(editors(wrapper).map((e) => typeof e.props('uploadFile'))).toEqual([
        'function',
        'function',
      ]);
      // 宛先（タスクとスレッド）ごとに貼り付けを分ける。コメントの編集はコメントごと
      const scopes = editors(wrapper).map((e) => e.props('uploadScope'));
      expect(scopes).toContain('t-1/p-1/ENG-1/');
      expect(scopes).toContain('c-1');
    });
  });

  it('投稿が失敗（拒否）したら下書きを残し、submitError を表示する', async () => {
    const onSubmit = vi.fn(async () => false);
    const wrapper = mountComments({ onSubmit });

    const textarea = wrapper.get('textarea[aria-label="コメントを入力"]');
    await textarea.setValue('拒否されるコメント');
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    expect((textarea.element as HTMLTextAreaElement).value).toBe('拒否されるコメント');

    await wrapper.setProps({ submitError: 'コメントを投稿できませんでした（forbidden）' });
    expect(wrapper.text()).toContain('コメントを投稿できませんでした（forbidden）');
  });

  it('返信フォームは parent としてスレッド ID を渡す', async () => {
    const onSubmit = vi.fn(async () => true);
    const wrapper = mountComments({ threads: [thread('c-1', '親コメント')], onSubmit });

    // 返信は列をスレッド表示へ切り替えてから、下端の入力欄で送る
    const replyOpenButton = wrapper.findAll('button').find((button) => button.text() === '返信');
    expect(replyOpenButton).toBeDefined();
    await replyOpenButton!.trigger('click');
    const replyArea = wrapper.get('textarea[aria-label="返信を入力"]');
    await replyArea.setValue('返信します');
    // 送信ボタンは type=submit なので、フォームの submit で確定させる
    expect(wrapper.find('button[aria-label="返信する"]').exists()).toBe(true);
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    expect(onSubmit).toHaveBeenCalledWith('返信します', 'c-1', false);
    // 成功で下書きは消える（スレッド表示は続けて返信できるよう開いたまま）
    expect(
      wrapper.get<HTMLTextAreaElement>('textarea[aria-label="返信を入力"]').element.value,
    ).toBe('');
  });

  // 送信中も「コメント一覧へ戻る」は押せる。await の後に openThreadId を読み直すと、
  // 消す先が返信ではなく一覧の下書きになり、利用者の入力が消える
  it('返信の送信中に一覧へ戻っても、消えるのは返信の下書きだけ', async () => {
    let resolveSubmit: ((posted: boolean) => void) | undefined;
    const onSubmit = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveSubmit = resolve;
        }),
    );
    const wrapper = mountComments({ threads: [thread('c-1', '親コメント')], onSubmit });

    // 先に一覧側の下書きを書いておく
    await wrapper.get('textarea[aria-label="コメントを入力"]').setValue('一覧の書きかけ');

    // スレッドを開いて返信を送る（まだ解決させない）
    const replyOpenButton = wrapper.findAll('button').find((button) => button.text() === '返信');
    await replyOpenButton!.trigger('click');
    await wrapper.get('textarea[aria-label="返信を入力"]').setValue('返信します');
    await wrapper.get('form').trigger('submit');

    // 送信中に一覧へ戻る
    await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');
    resolveSubmit!(true);
    await flushPromises();

    // 一覧の下書きは残る
    expect(
      wrapper.get<HTMLTextAreaElement>('textarea[aria-label="コメントを入力"]').element.value,
    ).toBe('一覧の書きかけ');

    // 送信済みの返信の下書きは消えている
    await wrapper
      .findAll('button')
      .find((button) => button.text() === '返信')!
      .trigger('click');
    expect(
      wrapper.get<HTMLTextAreaElement>('textarea[aria-label="返信を入力"]').element.value,
    ).toBe('');
  });

  describe('送信中の入力欄（POST の結果だけで解く）', () => {
    const composer = (w: VueWrapper) =>
      w.get<HTMLTextAreaElement>('textarea[aria-label="コメントを入力"]').element;

    function deferredSubmit() {
      const pending: ((posted: boolean) => void)[] = [];
      const onSubmit = vi.fn(() => new Promise<boolean>((resolve) => pending.push(resolve)));
      return { onSubmit, resolve: (posted: boolean) => pending.shift()!(posted) };
    }

    it('送信中は入力欄と送信を止め、成功で空になって打てる。下書きを残したまま打てる瞬間を作らない', async () => {
      const { onSubmit, resolve } = deferredSubmit();
      const wrapper = mountComments({ taskId: 'a', onSubmit });
      await wrapper.get('textarea[aria-label="コメントを入力"]').setValue('送る本文');
      await wrapper.get('form').trigger('submit');

      expect(composer(wrapper).disabled).toBe(true);
      expect(wrapper.get('button[type="submit"]').attributes('disabled')).toBeDefined();
      // 送信中の再送（Ctrl+Enter）は呼ばない
      wrapper.findComponent({ name: 'CommentEditorStub' }).vm.$emit('submit');
      await flushPromises();
      expect(onSubmit).toHaveBeenCalledTimes(1);

      // 入力欄の状態の移り変わりを同期で記録する
      const editor = wrapper.findComponent({ name: 'CommentEditorStub' });
      const seen: [boolean, string][] = [];
      const stop = watch(
        () => [editor.props('disabled') as boolean, editor.props('modelValue') as string] as const,
        ([disabled, value]) => seen.push([disabled, value]),
        { flush: 'sync' },
      );
      resolve(true);
      await flushPromises();
      stop();

      expect(composer(wrapper).disabled).toBe(false);
      expect(composer(wrapper).value).toBe('');
      expect(seen.some(([disabled, value]) => !disabled && value === '送る本文')).toBe(false);
    });

    it('失敗したら下書きを残して打てるようにする', async () => {
      const { onSubmit, resolve } = deferredSubmit();
      const wrapper = mountComments({ taskId: 'a', onSubmit });
      await wrapper.get('textarea[aria-label="コメントを入力"]').setValue('失敗する本文');
      await wrapper.get('form').trigger('submit');
      expect(composer(wrapper).disabled).toBe(true);

      resolve(false);
      await flushPromises();
      expect(composer(wrapper).disabled).toBe(false);
      expect(composer(wrapper).value).toBe('失敗する本文');
    });

    it('送信中に作り直した入力欄も送信中で、送り直せない。成功で空になる', async () => {
      const first = deferredSubmit();
      const before = mountComments({ taskId: 'a', onSubmit: first.onSubmit });
      await before.get('textarea[aria-label="コメントを入力"]').setValue('一度だけ送る');
      await before.get('form').trigger('submit');
      before.unmount();

      const again = vi.fn(async () => true);
      const after = mountComments({ taskId: 'a', onSubmit: again });
      expect(composer(after).value).toBe('一度だけ送る');
      expect(composer(after).disabled).toBe(true);
      await after.get('form').trigger('submit');
      after.findComponent({ name: 'CommentEditorStub' }).vm.$emit('submit');
      await flushPromises();
      expect(again).not.toHaveBeenCalled();

      first.resolve(true);
      await flushPromises();
      expect(composer(after).disabled).toBe(false);
      expect(composer(after).value).toBe('');
    });
  });

  // 送信中の宛先の入力欄は止まるので、利用者は送信済みの下書きを書き換えられない。
  // 書き換わっていた場合に消さないことは useCommentDrafts の単体テストが見る
  it('送信中に離れて同じスレッドへ戻ると、その入力欄も送信中で止まり、成功で空になる', async () => {
    let resolveSubmit: ((posted: boolean) => void) | undefined;
    const onSubmit = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveSubmit = resolve;
        }),
    );
    const wrapper = mountComments({ threads: [thread('c-1', '親コメント')], onSubmit });

    const openThread = async () =>
      wrapper
        .findAll('button')
        .find((button) => button.text() === '返信')!
        .trigger('click');

    await openThread();
    await wrapper.get('textarea[aria-label="返信を入力"]').setValue('返信します');
    await wrapper.get('form').trigger('submit');
    // 本物の useTaskComments と同じく、POST の間はこのペインの submitPending が true
    await wrapper.setProps({ submitPending: true });

    // 同じペインでは一覧の入力欄も止まる（1 つの composable で POST を重ねない）。
    // 同じスレッドを開き直すと、そこも送信中
    await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');
    expect(
      wrapper.get<HTMLTextAreaElement>('textarea[aria-label="コメントを入力"]').element.disabled,
    ).toBe(true);
    await openThread();
    const reply = () =>
      wrapper.get<HTMLTextAreaElement>('textarea[aria-label="返信を入力"]').element;
    expect(reply().disabled).toBe(true);
    expect(reply().value).toBe('返信します');

    await wrapper.setProps({ submitPending: false });
    resolveSubmit!(true);
    await flushPromises();

    expect(reply().disabled).toBe(false);
    expect(reply().value).toBe('');
  });

  it('編集は onUpdate をコメント ID と新本文で呼ぶ', async () => {
    const onUpdate = vi.fn(async () => true);
    const wrapper = mountComments({
      threads: [thread('c-1', '元の本文')],
      currentUserId: user.id,
      onUpdate,
    });

    await menuItems(wrapper, 'コメントを編集')[0]!.trigger('click');
    const editArea = wrapper.get('textarea[aria-label="コメントを編集"]');
    expect((editArea.element as HTMLTextAreaElement).value).toBe('元の本文');
    await editArea.setValue('直した本文');
    const saveButton = wrapper.findAll('button').find((button) => button.text() === '保存');
    await saveButton!.trigger('click');
    await flushPromises();

    expect(onUpdate).toHaveBeenCalledWith('c-1', '直した本文');
    // 成功で編集 UI は閉じ、表示に戻る
    expect(wrapper.find('textarea[aria-label="コメントを編集"]').exists()).toBe(false);
  });

  it('削除は確認を挟んでから onDelete を呼ぶ', async () => {
    const onDelete = vi.fn(async () => true);
    const wrapper = mountComments({
      threads: [thread('c-1', '消すコメント')],
      currentUserId: user.id,
      onDelete,
    });

    await menuItems(wrapper, 'コメントを削除')[0]!.trigger('click');
    expect(onDelete).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('このコメントを削除しますか？');

    const confirmButton = wrapper.findAll('button').find((button) => button.text() === '削除する');
    await confirmButton!.trigger('click');
    await flushPromises();

    expect(onDelete).toHaveBeenCalledTimes(1);
    // 成功（backend が許可）したら確認 UI を閉じる
    expect(wrapper.text()).not.toContain('このコメントを削除しますか？');
  });

  it('削除が backend に拒否されたら確認 UI を残し、拒否理由を対象コメントの中に出す', async () => {
    const onDelete = vi.fn(async () => false);
    const wrapper = mountComments({
      threads: [thread('c-1', '消せないコメント')],
      currentUserId: user.id,
      onDelete,
    });

    await menuItems(wrapper, 'コメントを削除')[0]!.trigger('click');
    const confirmButton = wrapper.findAll('button').find((button) => button.text() === '削除する');
    await confirmButton!.trigger('click');
    await flushPromises();

    expect(onDelete).toHaveBeenCalledTimes(1);
    // 失敗時は確認 UI を残す（成功系の「閉じる」との対照）
    expect(wrapper.text()).toContain('このコメントを削除しますか？');

    await wrapper.setProps({
      commentOperations: {
        'c-1': {
          updating: false,
          deleting: false,
          visibilityPending: false,
          visibilityError: null,
          updateError: null,
          deleteError: 'コメントを削除できませんでした（forbidden）',
        },
      },
    });
    expect(wrapper.get('[data-task-comment]').text()).toContain(
      'コメントを削除できませんでした（forbidden）',
    );
  });

  it('スレッドを開いたまま削除に成功したら一覧へ戻す', async () => {
    const onDelete = vi.fn(async () => true);
    const wrapper = mountComments({
      threads: [thread('c-1', '消すスレッド')],
      currentUserId: user.id,
      onDelete,
    });

    const replyOpenButton = wrapper.findAll('button').find((button) => button.text() === '返信');
    await replyOpenButton!.trigger('click');
    expect(wrapper.find('button[aria-label="コメント一覧へ戻る"]').exists()).toBe(true);

    await menuItems(wrapper, 'コメントを削除')[0]!.trigger('click');
    const confirmButton = wrapper.findAll('button').find((button) => button.text() === '削除する');
    await confirmButton!.trigger('click');
    await flushPromises();

    // 削除済みスレッドへは返信できない（backend が 400 で弾く）ため、一覧へ戻す
    expect(wrapper.find('button[aria-label="コメント一覧へ戻る"]').exists()).toBe(false);
  });

  it('削除済みコメントはプレースホルダを出し、編集・削除ボタンを出さない', () => {
    const wrapper = mountComments({
      threads: [thread('c-1', null, { is_deleted: true })],
    });

    expect(wrapper.text()).toContain('削除されたコメント');
    expect(wrapper.text()).not.toContain('(編集済み)');
    expect(wrapper.find('[role="menuitem"]').exists()).toBe(false);
  });

  it('削除済みでも updated_at が異なっていても (編集済み) は出さない', () => {
    const wrapper = mountComments({
      threads: [
        thread('c-1', null, {
          is_deleted: true,
          updated_at: '2026-08-19T02:00:00Z',
        }),
      ],
    });
    expect(wrapper.text()).not.toContain('(編集済み)');
  });

  it('編集済みコメントには (編集済み) を出す', () => {
    const wrapper = mountComments({
      threads: [thread('c-1', '本文', { updated_at: '2026-08-19T02:00:00Z' })],
    });
    expect(wrapper.text()).toContain('(編集済み)');
  });

  it('削除済みスレッドには返信ボタンを出さない（backend が必ず 400 で弾く導線）', () => {
    const wrapper = mountComments({
      threads: [thread('c-1', null, { is_deleted: true }), thread('c-2', '生きているスレッド')],
    });

    // 返信ボタンは生きているスレッドの 1 つだけ
    const replyButtons = wrapper.findAll('button').filter((button) => button.text() === '返信');
    expect(replyButtons).toHaveLength(1);
  });

  it('編集ボタンは投稿者本人のコメントにだけ出す（backend が本人以外を必ず 403 にする）', () => {
    const other = { id: 'user-2', name: '佐藤花子' };
    const wrapper = mountComments({
      threads: [thread('c-1', '自分のコメント'), thread('c-2', '他人のコメント', { user: other })],
      currentUserId: user.id,
    });

    const editButtons = menuItems(wrapper, 'コメントを編集');
    expect(editButtons).toHaveLength(1);
    // 削除は投稿者本人とテナントのオーナー・Admin だけ。どちらでもなければ他人のコメントには出さない
    expect(menuItems(wrapper, 'コメントを削除')).toHaveLength(1);
  });

  it('テナントのオーナーと Admin には、他人のコメントの削除も出す（編集は出さない）', () => {
    const other = { id: 'user-2', name: '佐藤花子' };
    const wrapper = mountComments({
      threads: [thread('c-1', '自分のコメント'), thread('c-2', '他人のコメント', { user: other })],
      currentUserId: user.id,
      isTenantAdmin: true,
    });

    expect(menuItems(wrapper, 'コメントを編集')).toHaveLength(1);
    expect(menuItems(wrapper, 'コメントを削除')).toHaveLength(2);
  });

  it('返信の失敗はスレッド表示の中に出す', async () => {
    const wrapper = mountComments({
      threads: [thread('c-1', '親コメント')],
      onSubmit: vi.fn(async () => false),
    });

    const replyOpenButton = wrapper.findAll('button').find((button) => button.text() === '返信');
    await replyOpenButton!.trigger('click');
    await wrapper.setProps({
      replyErrors: { 'c-1': '返信を投稿できませんでした（bad-request）' },
    });

    // スレッド表示のまま、その場に拒否理由を出す
    expect(wrapper.find('textarea[aria-label="返信を入力"]').exists()).toBe(true);
    expect(wrapper.text()).toContain('返信を投稿できませんでした（bad-request）');
  });

  // 別のタスクへ移って戻るとスレッドは閉じているので、一覧にも出す
  it('返信の失敗は一覧にも出し、そこからスレッドを開いても閉じるまで残す', async () => {
    const onDismissReplyError = vi.fn();
    const onSubmit = vi.fn(async () => true);
    const wrapper = mountComments({
      threads: [thread('c-1', '親1'), thread('c-2', '親2')],
      onDismissReplyError,
      onSubmit,
      replyErrors: { 'c-1': '返信を投稿できませんでした（bad-request）' },
    });
    const button = (text: string) => wrapper.findAll('button').find((b) => b.text() === text);
    expect(wrapper.get('form').text()).toContain('返信を投稿できませんでした（bad-request）');

    await button('スレッドを開く')!.trigger('click');
    expect(wrapper.text()).toContain('親1');
    expect(wrapper.text()).not.toContain('親2');
    expect(wrapper.findAll('[role="alert"]')).toHaveLength(1);
    expect(wrapper.text()).toContain('返信を投稿できませんでした（bad-request）');
    expect(wrapper.find('button[aria-label="返信の失敗を閉じる"]').exists()).toBe(true);
    await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');
    expect(wrapper.text()).toContain('返信を投稿できませんでした（bad-request）');
    expect(onDismissReplyError).not.toHaveBeenCalled();

    await wrapper.get('form button[aria-label="返信の失敗を閉じる"]').trigger('click');
    expect(onDismissReplyError).toHaveBeenCalledExactlyOnceWith('c-1');
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it('返信の失敗を閉じる手段を渡さないときは、閉じるボタンを出さない', async () => {
    const wrapper = mountComments({
      threads: [thread('c-1', '親1')],
      replyErrors: { 'c-1': '返信を投稿できませんでした' },
    });
    const dismissButton = () => wrapper.find('button[aria-label$="閉じる"]');
    expect(wrapper.find('[role="alert"]').exists()).toBe(true);
    expect(dismissButton().exists()).toBe(false);

    const open = wrapper.findAll('button').find((b) => b.text() === 'スレッドを開く');
    await open!.trigger('click');
    expect(wrapper.find('[role="alert"]').exists()).toBe(true);
    expect(dismissButton().exists()).toBe(false);
  });

  // 消費側はコメントと履歴を別の query で取っていて「片方が落ちてももう片方は読める」形。
  // 表示側で入れ子にすると、コメントの GET が失敗しただけで取れている履歴まで消える
  it('コメント一覧が失敗しても履歴は出し続ける', () => {
    const wrapper = mountComments({
      listError: true,
      onRetry: vi.fn(),
      activities: [activity('h1', '2026-08-19T00:00:00Z')],
    });

    expect(wrapper.text()).toContain('コメントを読み込めませんでした');
    expect(wrapper.find('[data-activity-history]').text()).toContain('Done');
  });

  it('履歴が失敗してもコメントと入力欄は出し続け、履歴だけ再試行できる', async () => {
    const onRetryActivities = vi.fn();
    const wrapper = mountComments({
      threads: [thread('c-1', 'コメント')],
      activitiesError: true,
      onRetryActivities,
    });

    expect(wrapper.text()).toContain('履歴を読み込めませんでした');
    expect(wrapper.find('[data-task-comment]').exists()).toBe(true);
    expect(wrapper.find('form').exists()).toBe(true);
    await wrapper
      .findAll('button')
      .find((button) => button.text() === '再試行')!
      .trigger('click');
    expect(onRetryActivities).toHaveBeenCalledTimes(1);
  });

  it('コメント一覧の読み込み中でも履歴は出す', () => {
    const wrapper = mountComments({
      loading: true,
      activities: [activity('h1', '2026-08-19T00:00:00Z')],
    });

    expect(wrapper.find('[data-activity-history]').exists()).toBe(true);
    expect(wrapper.findAll('[data-activity-skeleton]')).toHaveLength(1);
  });

  it('両方の読み込み中は骨組みを出し、空のメッセージは出さない', () => {
    const wrapper = mountComments({ loading: true, activitiesLoading: true });

    expect(wrapper.findAll('[data-activity-skeleton]')).toHaveLength(3);
    expect(wrapper.text()).not.toContain('まだありません');
  });

  describe('タイムライン', () => {
    const entries = (wrapper: VueWrapper) =>
      wrapper
        .findAll('[data-activity-history], [data-task-comment]')
        .map((entry) => (entry.attributes('data-comment-id') ? 'comment' : 'history'));

    it('履歴とコメントを古い順に混ぜ、投稿の履歴を重ねない', () => {
      const wrapper = mountComments({
        threads: [thread('c-1', 'コメント', { created_at: '2026-08-19T01:00:00Z' })],
        activities: [
          activity('h2', '2026-08-19T02:00:00Z'),
          activity('added', '2026-08-19T01:00:00Z', { event_type: 'comment_added', payload: {} }),
          activity('h1', '2026-08-19T00:00:00Z'),
        ],
      });

      expect(entries(wrapper)).toEqual(['history', 'comment', 'history']);
      expect(wrapper.text()).not.toContain('コメントしました');
    });

    it('絞り込みに応じて出す物を変える', async () => {
      const wrapper = mountComments({
        threads: [thread('c-1', 'コメント', { created_at: '2026-08-19T01:00:00Z' })],
        activities: [activity('h1', '2026-08-19T00:00:00Z')],
        filter: 'comments',
      });
      expect(entries(wrapper)).toEqual(['comment']);

      await wrapper.setProps({ filter: 'history' });
      expect(entries(wrapper)).toEqual(['history']);
    });

    it('絞り込みの結果が空なら、その種類の空メッセージを出す', async () => {
      const wrapper = mountComments({ filter: 'comments' });
      expect(wrapper.text()).toContain('コメントはまだありません');

      await wrapper.setProps({ filter: 'history' });
      expect(wrapper.text()).toContain('履歴はありません');
    });

    it('絞り込みを変えたらスレッドから一覧へ戻す', async () => {
      const wrapper = mountComments({ threads: [thread('c-1', 'コメント')] });
      await wrapper
        .findAll('button')
        .find((button) => button.text() === '返信')!
        .trigger('click');
      expect(wrapper.find('button[aria-label="コメント一覧へ戻る"]').exists()).toBe(true);

      await wrapper.setProps({ filter: 'comments' });
      expect(wrapper.find('button[aria-label="コメント一覧へ戻る"]').exists()).toBe(false);
    });

    it('続きの履歴があるあいだは、上端に導線を出して古いコメントを隠す', async () => {
      const onLoadMoreActivities = vi.fn();
      const wrapper = mountComments({
        threads: [
          thread('old', '古いコメント', { created_at: '2026-08-18T00:00:00Z' }),
          thread('new', '新しいコメント', { created_at: '2026-08-20T00:00:00Z' }),
        ],
        activities: [activity('h1', '2026-08-19T00:00:00Z')],
        hasMoreActivities: true,
        onLoadMoreActivities,
      });
      expect(wrapper.text()).not.toContain('古いコメント');

      const button = wrapper
        .findAll('button')
        .find((b) => b.text() === '以前のアクティビティを見る')!;
      // 導線は最初のエントリーより前にある
      const first = wrapper.find('[data-activity-section]').element;
      expect(
        button.element.compareDocumentPosition(first) & Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
      await button.trigger('click');
      expect(onLoadMoreActivities).toHaveBeenCalledTimes(1);

      await wrapper.setProps({ hasMoreActivities: false });
      expect(wrapper.text()).toContain('古いコメント');
      expect(wrapper.text()).not.toContain('以前のアクティビティを見る');
    });

    it('続きの取得中は導線を押せない', () => {
      const wrapper = mountComments({
        activities: [activity('h1', '2026-08-19T00:00:00Z')],
        hasMoreActivities: true,
        activitiesFetchingMore: true,
        onLoadMoreActivities: () => {},
      });
      const button = wrapper.findAll('button').find((b) => b.text() === '読み込み中…');
      expect(button!.attributes('disabled')).toBeDefined();
    });

    it('開いたまま日付が変わると見出しも進む', async () => {
      vi.useFakeTimers();
      try {
        vi.setSystemTime(new Date(2026, 7, 19, 23, 59));
        const wrapper = mountComments({
          activities: [activity('h1', new Date(2026, 7, 19, 10, 0).toISOString())],
        });
        expect(wrapper.find('[data-activity-section] h3').text()).toBe('今日');

        // useNow の間隔（30 秒）を越えて日付をまたぐ
        vi.advanceTimersByTime(120_000);
        await nextTick();
        expect(wrapper.find('[data-activity-section] h3').text()).toBe('昨日');
      } finally {
        vi.useRealTimers();
      }
    });

    describe('タスクの切り替えとスクロール位置', () => {
      // 単体テストの DOM にはレイアウトが無いので、溢れた列の寸法を与える
      function overflowingFeed(wrapper: VueWrapper) {
        const feed = wrapper.get('[data-activity-feed]');
        const el = feed.element as HTMLElement;
        Object.defineProperty(el, 'scrollHeight', { configurable: true, value: 1000 });
        Object.defineProperty(el, 'clientHeight', { configurable: true, value: 100 });
        return { feed, el };
      }

      it.each([
        ['別のタスク', { taskId: 'b' }],
        ['別のテナントの同じ表示 ID のタスク', { tenantId: 't-b', projectId: 'p-b' }],
      ])('上へ読み進めた後に%sへ切り替えたら、最新の位置へ移る', async (_, moved) => {
        const wrapper = mountComments({
          tenantId: 't-a',
          projectId: 'p-a',
          taskId: 'a',
          threads: [thread('c-a', 'タスク A')],
        });
        const { feed, el } = overflowingFeed(wrapper);
        el.scrollTop = 0;
        await feed.trigger('scroll');

        await wrapper.setProps({ ...moved, threads: [thread('c-b', 'タスク B')] });
        await nextTick();

        expect(el.scrollTop).toBe(1000);
      });

      it('以前の分を取っている途中で切り替えたら、前のタスクの位置を持ち越さない', async () => {
        const wrapper = mountComments({
          taskId: 'a',
          activities: [activity('h1', '2026-08-19T00:00:00Z')],
          hasMoreActivities: true,
          onLoadMoreActivities: () => {},
        });
        const { feed, el } = overflowingFeed(wrapper);
        el.scrollTop = 0;
        await feed.trigger('scroll');
        await wrapper
          .findAll('button')
          .find((b) => b.text() === '以前のアクティビティを見る')!
          .trigger('click');

        await wrapper.setProps({
          taskId: 'b',
          activities: [activity('h2', '2026-08-20T00:00:00Z')],
        });
        await nextTick();

        expect(el.scrollTop).toBe(1000);
      });

      it('同じタスクで増えただけなら、上へ読み進めている位置を動かさない', async () => {
        const wrapper = mountComments({ taskId: 'a', threads: [thread('c-1', '古いコメント')] });
        const { feed, el } = overflowingFeed(wrapper);
        el.scrollTop = 0;
        await feed.trigger('scroll');

        await wrapper.setProps({
          threads: [
            thread('c-1', '古いコメント'),
            thread('c-2', '新しいコメント', { created_at: '2026-08-20T00:00:00Z' }),
          ],
        });
        await nextTick();

        expect(el.scrollTop).toBe(0);
      });
    });

    it('上へ溢れた分へスクロールできるよう、justify-end で下寄せしない', () => {
      const wrapper = mountComments();
      expect(wrapper.get('[data-activity-feed]').classes()).not.toContain('justify-end');
      expect(wrapper.get('[data-activity-feed] > div').classes()).toContain('mt-auto');
    });
  });

  describe('入力欄', () => {
    const toolbar = (wrapper: VueWrapper) =>
      wrapper.get('button[aria-label="コメントする"]').element.parentElement as HTMLElement;

    it('ふだんは操作を隠し、フォーカスで出し、離れたら隠す', async () => {
      const wrapper = mountComments();
      expect(toolbar(wrapper).style.display).toBe('none');

      await wrapper.get('form').trigger('focusin');
      expect(toolbar(wrapper).style.display).not.toBe('none');

      await wrapper.get('form').trigger('focusout', { relatedTarget: null });
      expect(toolbar(wrapper).style.display).toBe('none');
    });

    it('下書きがあれば離れても操作を出したままにする', async () => {
      const wrapper = mountComments();
      await wrapper.get('textarea').setValue('書きかけ');
      await wrapper.get('form').trigger('focusout', { relatedTarget: null });
      expect(toolbar(wrapper).style.display).not.toBe('none');
    });

    it('押せない操作を置かない', () => {
      const wrapper = mountComments();
      expect(wrapper.find('button[aria-label="追加"]').exists()).toBe(false);
      expect(wrapper.find('button[aria-label="ファイルを添付"]').exists()).toBe(false);
    });
  });

  // 入力欄は一覧とスレッドで 1 つを共有するので、単一の下書きだと
  // 覗くだけ・戻るだけで書きかけが消える
  describe('下書きは文脈ごとに持つ', () => {
    const threads = [thread('c-1', '親1', { replies: [] }), thread('c-2', '親2', { replies: [] })];

    async function openThread(wrapper: ReturnType<typeof mountComments>, index: number) {
      const buttons = wrapper.findAll('button').filter((b) => b.text() === '返信');
      await buttons[index].trigger('click');
    }

    it('スレッドを覗いて戻っても一覧の下書きが残る', async () => {
      const wrapper = mountComments({ threads });
      const input = () => wrapper.get<HTMLTextAreaElement>('textarea[aria-label="コメントを入力"]');

      await input().setValue('書きかけの新規コメント');
      await openThread(wrapper, 0);
      expect(
        wrapper.get<HTMLTextAreaElement>('textarea[aria-label="返信を入力"]').element.value,
      ).toBe('');

      await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');
      expect(input().element.value).toBe('書きかけの新規コメント');
    });

    it('返信の下書きはスレッドごとに分かれる', async () => {
      const wrapper = mountComments({ threads });
      const reply = () => wrapper.get<HTMLTextAreaElement>('textarea[aria-label="返信を入力"]');

      await openThread(wrapper, 0);
      await reply().setValue('c-1 への返信');
      await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');

      await openThread(wrapper, 1);
      // 別スレッドの下書きを引き継がない
      expect(reply().element.value).toBe('');
      await reply().setValue('c-2 への返信');
      await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');

      await openThread(wrapper, 0);
      expect(reply().element.value).toBe('c-1 への返信');
    });

    it('投稿に成功したら、その文脈の下書きだけ消える', async () => {
      const wrapper = mountComments({ threads, onSubmit: vi.fn(async () => true) });

      await wrapper.get('textarea[aria-label="コメントを入力"]').setValue('一覧の下書き');
      await openThread(wrapper, 0);
      await wrapper.get('textarea[aria-label="返信を入力"]').setValue('返信の下書き');
      await wrapper.get('form').trigger('submit');
      await flushPromises();

      expect(
        wrapper.get<HTMLTextAreaElement>('textarea[aria-label="返信を入力"]').element.value,
      ).toBe('');
      await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');
      expect(
        wrapper.get<HTMLTextAreaElement>('textarea[aria-label="コメントを入力"]').element.value,
      ).toBe('一覧の下書き');
    });
  });

  // 入力欄は一覧とスレッドで共有なので、新規投稿の失敗をそのまま出すと
  // スレッドを開いた瞬間「まだ送っていない返信が失敗した」ように見える
  it('新規投稿の失敗を返信の入力欄へ持ち越さない', async () => {
    const threads = [thread('c-1', '親1')];
    const onDismissSubmitError = vi.fn();
    const wrapper = mountComments({
      threads,
      submitError: 'コメントを投稿できませんでした（403）',
      onDismissSubmitError,
    });

    expect(wrapper.text()).toContain('コメントを投稿できませんでした（403）');

    // スレッドを開くと、その失敗は出さない
    const reply = wrapper.findAll('button').find((b) => b.text() === '返信');
    await reply!.trigger('click');
    expect(wrapper.text()).not.toContain('コメントを投稿できませんでした（403）');

    // 一覧へ戻ると、下書きと同じでまた読める（消してはいない）
    await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');
    expect(wrapper.text()).toContain('コメントを投稿できませんでした（403）');
    expect(onDismissSubmitError).not.toHaveBeenCalled();
    await wrapper.get('form button[aria-label="投稿の失敗を閉じる"]').trigger('click');
    expect(onDismissSubmitError).toHaveBeenCalledTimes(1);
  });

  it('返信の失敗は別のスレッドの中には出さない', async () => {
    const threads = [thread('c-1', '親1'), thread('c-2', '親2')];
    const wrapper = mountComments({
      threads,
      replyErrors: { 'c-1': '返信を投稿できませんでした' },
    });

    const replies = wrapper.findAll('button').filter((b) => b.text() === '返信');
    await replies[1].trigger('click');
    expect(wrapper.text()).not.toContain('返信を投稿できませんでした');

    await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');
    await replies[0].trigger('click');
    expect(wrapper.text()).toContain('返信を投稿できませんでした');
  });

  it('更新・削除の失敗は対象コメントの中に出す', async () => {
    const onClearUpdateError = vi.fn();
    const other = { id: 'user-2', name: '佐藤花子' };
    const wrapper = mountComments({
      threads: [thread('c-1', '対象'), thread('c-2', '無関係', { user: other })],
      onClearUpdateError,
      commentOperations: {
        'c-1': {
          updating: false,
          deleting: false,
          visibilityPending: false,
          visibilityError: null,
          updateError: 'コメントを更新できませんでした（forbidden）',
          deleteError: null,
        },
      },
    });

    const items = wrapper.findAll('[data-task-comment]');
    expect(items[0].text()).toContain('コメントを更新できませんでした（forbidden）');
    expect(items[1].text()).not.toContain('コメントを更新できませんでした');
    // 最上位のコメントの失敗は、一覧の入力欄の下には重ねて出さない
    expect(wrapper.get('form').text()).not.toContain('コメントを更新できませんでした');

    await items[0].get('button[aria-label="コメントの更新の失敗を閉じる"]').trigger('click');
    expect(onClearUpdateError).toHaveBeenCalledExactlyOnceWith('c-1');
  });

  it.each([
    ['一覧へ戻る', null],
    ['別のスレッドを開く', 'c-2'],
  ])(
    'スレッドの親コメントの保存の応答待ちに%sと、成功しても消すのは保存したコメントの失敗だけ',
    async (_, nextThreadId) => {
      let respond!: (saved: boolean) => void;
      const onUpdate = vi.fn(() => new Promise<boolean>((resolve) => (respond = resolve)));
      const onClearUpdateError = vi.fn();
      const wrapper = mountComments({
        threads: [thread('c-1', '親1'), thread('c-2', '親2')],
        currentUserId: user.id,
        openThreadId: 'c-1',
        onUpdate,
        onClearUpdateError,
      });
      await menuItems(wrapper, 'コメントを編集')[0]!.trigger('click');
      await wrapper.get('textarea[aria-label="コメントを編集"]').setValue('直した本文');
      await wrapper
        .findAll('button')
        .find((button) => button.text() === '保存')!
        .trigger('click');
      onClearUpdateError.mockClear();

      await wrapper.setProps({ openThreadId: nextThreadId });
      respond(true);
      await flushPromises();

      expect(onClearUpdateError.mock.calls).toEqual([['c-1']]);
      // 切り替えた先のコメントへ、編集中の入力欄を持ち越さない
      expect(wrapper.find('textarea[aria-label="コメントを編集"]').exists()).toBe(false);
    },
  );

  it('絞り込みが「履歴」のときは、親コメントの失敗も入力欄の下に出し、スレッドを開ける', async () => {
    const onClearDeleteError = vi.fn();
    const wrapper = mountComments({
      threads: [thread('c-1', '親1'), thread('c-2', '親2')],
      filter: 'history',
      onClearDeleteError,
      commentOperations: {
        'c-1': {
          updating: false,
          deleting: false,
          visibilityPending: false,
          visibilityError: null,
          updateError: null,
          deleteError: 'コメントを削除できませんでした（boom）',
        },
      },
    });
    expect(wrapper.get('form').text()).toContain('コメントを削除できませんでした（boom）');
    await wrapper.get('form button[aria-label="コメントの削除の失敗を閉じる"]').trigger('click');
    expect(onClearDeleteError).toHaveBeenCalledExactlyOnceWith('c-1');

    const open = wrapper.findAll('button').find((b) => b.text() === 'スレッドを開く');
    await open!.trigger('click');
    expect(wrapper.findAll('[data-task-comment]')[0].text()).toContain(
      'コメントを削除できませんでした（boom）',
    );

    // 絞り込みを戻せば行の中に出るので、入力欄の下には重ねない
    await wrapper.get('button[aria-label="コメント一覧へ戻る"]').trigger('click');
    await wrapper.setProps({ filter: 'all' });
    expect(wrapper.get('form').text()).not.toContain('コメントを削除できませんでした');
  });

  it.each([
    ['更新', 'updateError', 'onClearUpdateError', 'コメントを更新できませんでした（boom）'],
    ['削除', 'deleteError', 'onClearDeleteError', 'コメントを削除できませんでした（boom）'],
    [
      '表示制限の変更',
      'visibilityError',
      'onClearVisibilityError',
      '表示制限を変更できませんでした（boom）',
    ],
  ] as const)(
    '返信の%sの失敗は一覧にも出し、スレッドを開けて、閉じるとその返信の分を消す',
    async (name, errorKey, handlerKey, message) => {
      const handler = vi.fn();
      const reply = { ...thread('r-1', '返信'), replies: undefined };
      const wrapper = mountComments({
        threads: [thread('c-1', '親1', { replies: [reply] }), thread('c-2', '親2')],
        [handlerKey]: handler,
        commentOperations: {
          'r-1': {
            updating: false,
            deleting: false,
            visibilityPending: false,
            visibilityError: null,
            updateError: null,
            deleteError: null,
            [errorKey]: message,
          },
        },
      });
      const label =
        errorKey === 'visibilityError'
          ? '表示制限の変更の失敗を閉じる'
          : `コメントの${name}の失敗を閉じる`;
      expect(wrapper.get('form').text()).toContain(message);

      // 一覧の帯を閉じる
      await wrapper.get(`form button[aria-label="${label}"]`).trigger('click');
      expect(handler).toHaveBeenCalledExactlyOnceWith('r-1');

      // スレッドを開くと、帯は消えて返信の中に出る
      const open = wrapper.findAll('button').find((b) => b.text() === 'スレッドを開く');
      await open!.trigger('click');
      expect(wrapper.text()).not.toContain('親2');
      expect(wrapper.get('form').text()).not.toContain(message);
      const replyItem = wrapper.findAll('[data-task-comment]')[1];
      expect(replyItem.text()).toContain(message);
      await replyItem.get(`button[aria-label="${label}"]`).trigger('click');
      expect(handler).toHaveBeenCalledTimes(2);
      expect(handler).toHaveBeenLastCalledWith('r-1');
    },
  );
});

describe('TaskComments のメンション', () => {
  const ALICE = '11111111-1111-4111-8111-111111111111';
  // 本文の描画はサーバの口で行う。同じ描画で答える代役に替える
  beforeEach(() => {
    resetRenderedComments();
    stubRenderServer();
  });
  afterEach(() => vi.unstubAllGlobals());

  it('本文の <@id> を、対応表の名の札に描く（一覧でも返信でも id は出さない）', async () => {
    const wrapper = mountComments({
      threads: [
        thread('c-1', `<@${ALICE}> さん確認を`, {
          replies: [
            {
              id: 'r-1',
              body: `<@${ALICE}> 返信`,
              is_deleted: false,
              created_at: '2026-08-19T01:00:00Z',
              updated_at: '2026-08-19T01:00:00Z',
              user,
              reactions: [],
            },
          ],
        }),
      ],
      mentions: { [ALICE]: { status: 'member', name: 'alice' } },
    });
    await vi.waitFor(
      () => expect(wrapper.find('[data-task-comment] .koyori-mention').exists()).toBe(true),
      { timeout: 10_000 },
    );
    expect(wrapper.get('[data-task-comment] .koyori-mention').text()).toBe('@alice');
    expect(wrapper.text()).not.toContain(ALICE);

    await wrapper
      .findAll('button')
      .find((b) => b.text() === '1件の返信')!
      .trigger('click');
    await vi.waitFor(
      () => expect(wrapper.findAll('[data-task-comment] .koyori-mention')).toHaveLength(2),
      { timeout: 10_000 },
    );
    const chips = wrapper.findAll('[data-task-comment] .koyori-mention');
    expect(chips).toHaveLength(2);
    expect(chips.every((c) => c.text() === '@alice')).toBe(true);
  }, 30_000);

  it('既存の素の @username は札にせず今のまま描く', () => {
    const wrapper = mountComments({ threads: [thread('c-1', '@alice 旧い形')] });
    expect(wrapper.find('[data-mention]').exists()).toBe(false);
    expect(wrapper.get('[data-task-comment] p.whitespace-pre-wrap').text()).toBe('@alice 旧い形');
  });

  it('メンションのボタンは入力欄の候補を開き、候補を入力欄へ渡す', async () => {
    const wrapper = mountComments({
      mentionCandidates: [
        { id: ALICE, username: 'alice' },
        { id: 'u-2', username: 'bob' },
      ],
    });
    expect(wrapper.get('textarea[aria-label="コメントを入力"]').attributes('data-candidates')).toBe(
      '2',
    );
    const before = openMentionPickerSpy.calls;
    const button = wrapper.get('button[aria-label="メンション"]');
    expect(button.attributes('disabled')).toBeUndefined();
    await button.trigger('click');
    expect(openMentionPickerSpy.calls).toBe(before + 1);
  });

  it('送信中はメンションのボタンも押せない', () => {
    const wrapper = mountComments({ submitPending: true });
    expect(wrapper.get('button[aria-label="メンション"]').attributes('disabled')).toBeDefined();
  });
});
