import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { mount, flushPromises, DOMWrapper, enableAutoUnmount } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';

const { updateMutateAsync, deleteMutateAsync, navigateMock } = vi.hoisted(() => ({
  updateMutateAsync: vi.fn(),
  deleteMutateAsync: vi.fn(),
  navigateMock: vi.fn(),
}));

vi.mock('vike/client/router', () => ({
  navigate: navigateMock,
}));

vi.mock('@/lib/api-vue-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/api-vue-query')>();
  return {
    ...actual,
    apiClient: {
      ...actual.apiClient,
      useMutation: vi.fn((method: string) => ({
        mutateAsync: method === 'put' ? updateMutateAsync : deleteMutateAsync,
        isPending: { value: false },
      })),
    },
  };
});

import EmojiIconPicker from '../EmojiIconPicker.vue';
import ProjectSettingsView from '../ProjectSettingsView.vue';
import type { components } from '@/generated/api';

type ProjectResponse = components['schemas']['ProjectResponse'];

enableAutoUnmount(afterEach);

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';

const sampleProject: ProjectResponse = {
  id: '00000000-0000-4000-8000-000000000010',
  tenant_id: TENANT_UUID,
  name: 'Team Alpha',
  description: 'Shared project',
  key: 'ALPHA',
  is_personal: false,
  inherit_tenant_members: true,
  auto_progress_on_done: false,
  icon_emoji: '🎨',
  icon_url: null,
  personal_owner_id: null,
};

function mountView(
  options: { searchSection?: string; canManage?: boolean; project?: ProjectResponse } = {},
) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return mount(ProjectSettingsView, {
    props: {
      tenantId: TENANT_UUID,
      tenantSlug: 'acme',
      project: options.project ?? sampleProject,
      canManage: options.canManage ?? true,
    },
    global: {
      plugins: [[VueQueryPlugin, { queryClient }]],
      provide:
        options.searchSection !== undefined
          ? {
              'vike-vue:usePageContext': {
                urlParsed: { search: { section: options.searchSection } },
              },
            }
          : {},
    },
    attachTo: document.body,
  });
}

function input(id: string) {
  const el = document.body.querySelector<HTMLInputElement>(`#${id}`);
  if (!el) throw new Error(`input #${id} not found`);
  return new DOMWrapper(el);
}

function formEl() {
  const el = document.body.querySelector('form');
  if (!el) throw new Error('form not found');
  return new DOMWrapper(el);
}

function clickBodyButton(label: string) {
  const button = [...document.body.querySelectorAll('button')].find(
    (b) => b.textContent?.trim() === label,
  );
  if (!button) throw new Error(`button "${label}" not found`);
  button.click();
}

function iconTrigger() {
  const trigger = document.body.querySelector<HTMLButtonElement>('button[aria-haspopup="dialog"]');
  if (!trigger) throw new Error('icon picker trigger not found');
  return trigger;
}

/** アイコンのパネルを開き、開いたパネルを返す。 */
async function openIconPanel() {
  iconTrigger().click();
  const panel = await vi.waitFor(() => {
    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"]');
    if (!dialog || dialog.hidden) throw new Error('icon panel is not open');
    return dialog;
  });
  await flushPromises();
  return panel;
}

describe('ProjectSettingsView', () => {
  describe('公開セクション', () => {
    type Access = {
      is_public: boolean;
      public_attachments: boolean;
      public_reviews: boolean;
      allow_public_projects: boolean;
    };
    const baseAccess: Access = {
      is_public: false,
      public_attachments: false,
      public_reviews: false,
      allow_public_projects: false,
    };

    function stubPublicApi(
      initial: Access,
      options: { getStatus?: number; putFails?: boolean } = {},
    ) {
      const calls: { method: string; path: string; body?: unknown }[] = [];
      let current = initial;
      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          const req = input instanceof Request ? input : new Request(input, init);
          const url = new URL(req.url, 'http://localhost');
          const path = url.pathname.replace(/^\/api/, '');
          const method = req.method.toUpperCase();
          const body = method === 'PUT' ? await req.clone().json() : undefined;
          calls.push({ method, path, body });
          if (path.endsWith('/public-access') && method === 'GET') {
            const status = options.getStatus ?? 200;
            return new Response(
              JSON.stringify(status === 200 ? current : { message: 'forbidden' }),
              { status, headers: { 'Content-Type': 'application/json' } },
            );
          }
          if (path.endsWith('/public-access') && method === 'PUT') {
            if (options.putFails) {
              return new Response(JSON.stringify({ message: 'failed' }), {
                status: 500,
                headers: { 'Content-Type': 'application/json' },
              });
            }
            current = { ...current, ...(body as Partial<Access>) };
            return new Response(JSON.stringify(current), {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            });
          }
          return new Response(JSON.stringify({ message: 'not found' }), { status: 404 });
        }),
      );
      return calls;
    }

    function switches() {
      return [...document.body.querySelectorAll<HTMLButtonElement>('button[role="switch"]')];
    }

    it('権限があれば読み込み、切り替えを PUT して保存済みの値に従う', async () => {
      const calls = stubPublicApi({ ...baseAccess, allow_public_projects: true });
      mountView({ searchSection: 'public' });
      await flushPromises();
      await vi.waitFor(() => expect(switches()).toHaveLength(3));
      expect(switches().map((s) => s.getAttribute('aria-label'))).toEqual([
        '公開',
        '添付も公開',
        'レビューも公開',
      ]);
      expect(switches().every((s) => s.getAttribute('aria-checked') === 'false')).toBe(true);

      switches()[0]!.click();
      await flushPromises();
      await vi.waitFor(() => expect(switches()[0]!.getAttribute('aria-checked')).toBe('true'));
      const put = calls.find((c) => c.method === 'PUT');
      expect(put?.body).toEqual({
        is_public: true,
        public_attachments: false,
        public_reviews: false,
      });
    });

    it('テナントが公開を許可していなければ注記を出す', async () => {
      stubPublicApi({ ...baseAccess, is_public: true });
      mountView({ searchSection: 'public' });
      await flushPromises();
      await vi.waitFor(() =>
        expect(document.body.textContent).toContain(
          '許可すると、この設定に従ってそのまま再公開されます',
        ),
      );
    });

    it('保存に失敗したら元の値を保ち、エラーを出す', async () => {
      stubPublicApi({ ...baseAccess, allow_public_projects: true }, { putFails: true });
      mountView({ searchSection: 'public' });
      await flushPromises();
      await vi.waitFor(() => expect(switches()).toHaveLength(3));
      switches()[0]!.click();
      await flushPromises();
      await vi.waitFor(() => expect(document.body.textContent).toContain('保存できませんでした。'));
      expect(switches()[0]!.getAttribute('aria-checked')).toBe('false');
    });

    it('読み込みが終わるまで公開タブを出さない', async () => {
      let release!: () => void;
      const pending = new Promise<void>((resolve) => (release = resolve));
      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL) => {
          const url = input instanceof Request ? input.url : input.toString();
          if (new URL(url, 'http://localhost').pathname.endsWith('/public-access')) {
            await pending;
            return new Response(JSON.stringify({ ...baseAccess, allow_public_projects: true }), {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            });
          }
          return new Response(JSON.stringify({ message: 'not found' }), { status: 404 });
        }),
      );
      mountView();
      await flushPromises();
      const hasPublicTab = () =>
        [...document.body.querySelectorAll('nav[aria-label="設定セクション"] a')].some(
          (b) => b.textContent?.trim() === '公開',
        );
      expect(hasPublicTab()).toBe(false);
      release();
      await vi.waitFor(() => expect(hasPublicTab()).toBe(true));
    });

    it('公開設定の取得に失敗して再試行しても公開の節に留まる', async () => {
      let fail = true;
      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL) => {
          const url = input instanceof Request ? input.url : input.toString();
          if (new URL(url, 'http://localhost').pathname.endsWith('/public-access')) {
            if (fail) {
              return new Response(JSON.stringify({ message: 'failed' }), {
                status: 500,
                headers: { 'Content-Type': 'application/json' },
              });
            }
            return new Response(JSON.stringify({ ...baseAccess, allow_public_projects: true }), {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            });
          }
          return new Response(JSON.stringify({ message: 'not found' }), { status: 404 });
        }),
      );
      mountView({ searchSection: 'public' });
      await flushPromises();
      await vi.waitFor(() =>
        expect(document.body.textContent).toContain('公開設定を読み込めませんでした。'),
      );
      fail = false;
      const retry = [...document.body.querySelectorAll('button')].find(
        (b) => b.textContent?.trim() === '再試行',
      )!;
      retry.click();
      await flushPromises();
      await vi.waitFor(() => expect(switches()).toHaveLength(3));
      expect(document.body.textContent).toContain('添付も公開');
    });

    it('403 のときは公開セクションを出さない', async () => {
      stubPublicApi(baseAccess, { getStatus: 403 });
      mountView({ searchSection: 'public' });
      await flushPromises();
      await vi.waitFor(() => expect(document.body.textContent).not.toContain('公開設定を読み込め'));
      expect(
        [...document.body.querySelectorAll('nav[aria-label="設定セクション"] a')].some(
          (b) => b.textContent?.trim() === '公開',
        ),
      ).toBe(false);
    });

    it('個人プロジェクトでは公開セクションを出さない', async () => {
      const calls = stubPublicApi(baseAccess);
      mountView({
        searchSection: 'public',
        project: { ...sampleProject, is_personal: true, personal_owner_id: 'owner-1' },
      });
      await flushPromises();
      expect(calls).toHaveLength(0);
      expect(
        [...document.body.querySelectorAll('nav[aria-label="設定セクション"] a')].some(
          (b) => b.textContent?.trim() === '公開',
        ),
      ).toBe(false);
    });
  });

  beforeEach(() => {
    updateMutateAsync.mockReset();
    deleteMutateAsync.mockReset();
    navigateMock.mockReset();
    document.body.innerHTML = '';
    // IconPicker はパネルを開くと絵文字データを fetch で読む。単体テストから外へ要求を出さない
    vi.stubGlobal(
      'fetch',
      vi.fn(() => Promise.reject(new Error('fetch is disabled in unit tests'))),
    );
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('一般セクション: 既存値をプリフィルし、保存で PUT を送る', async () => {
    updateMutateAsync.mockResolvedValue({ ...sampleProject, name: 'Renamed' });
    mountView();
    await flushPromises();

    expect((input('name').element as HTMLInputElement).value).toBe('Team Alpha');

    await input('name').setValue('Renamed');
    await formEl().trigger('submit');
    await flushPromises();

    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_UUID, id: sampleProject.id } },
      body: { name: 'Renamed' },
    });
    expect(document.body.textContent).toContain('変更を保存しました');
  });

  /**
   * プロジェクトが差し替わったら一般タブの入力値も追従する。
   *
   * vike-vue はサイドバーからのプロジェクト切り替えでこの画面を作り直さない。
   * 一般タブの値だけは props から一度コピーして持つので、追従しないと A の名前と
   * 説明を表示したまま B へ保存できてしまう。親の `:key` でも防いでいるが、
   * それが外れたときにこの一番重い経路が静かに壊れないよう、ここでも固定する。
   */
  it('project が差し替わったら入力値とアイコンが追従する', async () => {
    const other: ProjectResponse = {
      ...sampleProject,
      id: '00000000-0000-4000-8000-000000000020',
      name: 'Team Beta',
      description: 'Another project',
      key: 'BETA',
      icon_emoji: '🚀',
    };
    updateMutateAsync.mockResolvedValue(other);
    const wrapper = mountView();
    await flushPromises();
    expect((input('name').element as HTMLInputElement).value).toBe('Team Alpha');

    await wrapper.setProps({ project: other });
    await flushPromises();

    expect((input('name').element as HTMLInputElement).value).toBe('Team Beta');
    const description = document.body.querySelector<HTMLTextAreaElement>('#description');
    expect(description?.value).toBe('Another project');

    // 保存先も表示中のプロジェクトになる（A の値を B へ書かない）
    await input('name').setValue('Renamed');
    await formEl().trigger('submit');
    await flushPromises();
    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_UUID, id: other.id } },
      body: { name: 'Renamed' },
    });
  });

  it.each([
    { id: 'name', max: 255, message: '名前は 255 文字以内で入力してください' },
    { id: 'description', max: 10_000, message: '説明は 10,000 文字以内で入力してください' },
  ])('$id は $max 文字まで送信できる', async ({ id, max, message }) => {
    mountView();
    await flushPromises();

    await input(id).setValue('😀'.repeat(max + 1));
    await formEl().trigger('submit');
    await flushPromises();
    expect(updateMutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain(message);

    // 送る値（trim 後）で数え、絵文字は 1 字を 1 文字と数える
    await input(id).setValue(` ${'😀'.repeat(max)} `);
    await formEl().trigger('submit');
    await flushPromises();
    expect(updateMutateAsync.mock.calls[0]![0].body).toEqual({ [id]: '😀'.repeat(max) });
  });

  it('上限を超えた既存の説明があっても、名前だけの変更を続けて保存できる', async () => {
    mountView({ project: { ...sampleProject, description: 'あ'.repeat(10_001) } });
    await flushPromises();

    for (const name of ['Renamed', 'Team Alpha']) {
      await input('name').setValue(name);
      await formEl().trigger('submit');
      await flushPromises();
      expect(updateMutateAsync.mock.lastCall![0].body).toEqual({ name });
    }
    expect(updateMutateAsync).toHaveBeenCalledTimes(2);
  });

  it('アイコンを外して保存すると clear_icon_emoji を送る', async () => {
    updateMutateAsync.mockResolvedValue({ ...sampleProject, icon_emoji: null });
    mountView();
    await flushPromises();

    const panel = await openIconPanel();
    const clearButton = [...panel.querySelectorAll('button')].find(
      (b) => b.textContent?.trim() === 'なしにする',
    );
    expect(clearButton).toBeTruthy();
    clearButton!.click();
    await flushPromises();
    expect(iconTrigger().getAttribute('aria-label')).toBe('アイコンを選択: 未設定');

    await formEl().trigger('submit');
    await flushPromises();

    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_UUID, id: sampleProject.id } },
      body: { clear_icon_emoji: true },
    });
  });

  it('おすすめから選んで保存すると icon_emoji を送る', async () => {
    updateMutateAsync.mockResolvedValue({ ...sampleProject, icon_emoji: '🚀' });
    mountView();
    await flushPromises();

    const panel = await openIconPanel();
    const heading = [...panel.querySelectorAll('[role="group"]')].find(
      (group) =>
        document.getElementById(group.getAttribute('aria-labelledby') ?? '')?.textContent ===
        'おすすめ',
    );
    expect(heading).toBeTruthy();
    // セルの名前はデータの読み込み前後で変わるので、中の文字（絵文字）で探す
    const rocket = [...heading!.querySelectorAll('button')].find(
      (b) => b.textContent?.trim() === '🚀',
    );
    expect(rocket).toBeTruthy();
    rocket!.click();
    await flushPromises();
    expect(panel.hidden).toBe(true);

    await formEl().trigger('submit');
    await flushPromises();

    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_UUID, id: sampleProject.id } },
      body: { icon_emoji: '🚀' },
    });
  });

  it('外側の「アイコンなし」ボタンは無い（外す操作はパネルの「なしにする」）', async () => {
    mountView();
    await flushPromises();

    const buttons = [...document.body.querySelectorAll('button')].filter(
      (b) => b.textContent?.trim() === 'アイコンなし',
    );
    expect(buttons).toHaveLength(0);
    expect(iconTrigger().getAttribute('aria-label')).toMatch(/^アイコンを選択: /);
  });

  it('キーは読み取り専用で表示される', async () => {
    mountView();
    await flushPromises();

    const keyInput = document.body.querySelector<HTMLInputElement>('#project-key-readonly');
    expect(keyInput).not.toBeNull();
    expect(keyInput!.disabled).toBe(true);
    expect(keyInput!.value).toBe('ALPHA');
  });

  it('ナビで削除セクションに切り替え、確認ダイアログから DELETE できる', async () => {
    deleteMutateAsync.mockResolvedValue(undefined);
    mountView();
    await flushPromises();

    // ナビの「削除」でセクション切替
    const nav = document.body.querySelector('nav[aria-label="設定セクション"]')!;
    const dangerNav = [...nav.querySelectorAll('a')].find((b) => b.textContent?.includes('削除'));
    expect(dangerNav).toBeTruthy();
    dangerNav!.click();
    await flushPromises();

    expect(document.body.textContent).toContain(
      'このプロジェクトとすべてのタスクを完全に削除します',
    );

    // Danger セクションの削除 → 確認ダイアログ → 削除する
    const sectionDelete = document.body.querySelector<HTMLButtonElement>(
      'button[aria-label="プロジェクトを削除"]',
    );
    expect(sectionDelete).not.toBeNull();
    sectionDelete!.click();
    await flushPromises();
    clickBodyButton('削除する');
    await flushPromises();

    expect(deleteMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_UUID, id: sampleProject.id } },
    });
    expect(navigateMock).toHaveBeenCalledWith('/acme/my-tasks');
  });

  it('保存失敗時はエラーを表示する', async () => {
    updateMutateAsync.mockRejectedValue(new Error('forbidden'));
    mountView();
    await flushPromises();

    await formEl().trigger('submit');
    await flushPromises();

    expect(document.body.textContent).toContain('プロジェクトを更新できませんでした');
  });

  it('?section=integrations で連携セクションを初期表示する（GitHub callback の戻り先）', async () => {
    mountView({ searchSection: 'integrations' });
    await flushPromises();

    const nav = document.body.querySelector('nav[aria-label="設定セクション"]')!;
    const activeNav = nav.querySelector('a[aria-current="page"]');
    expect(activeNav?.textContent).toContain('連携');
    // 一般セクションのフォームは表示されない
    expect(document.body.querySelector('#name')).toBeNull();
  });

  it('節のリンクは修飾キー付きクリックを止めず、通常クリックで節を切り替える', async () => {
    mountView();
    await flushPromises();
    const link = document.body.querySelector<HTMLAnchorElement>(
      'nav[aria-label="設定セクション"] a[href="?section=workflow"]',
    )!;

    const modified = new MouseEvent('click', { bubbles: true, cancelable: true, ctrlKey: true });
    link.dispatchEvent(modified);
    await flushPromises();
    expect(modified.defaultPrevented).toBe(false);
    expect(link.getAttribute('aria-current')).toBeNull();

    const plain = new MouseEvent('click', { bubbles: true, cancelable: true });
    link.dispatchEvent(plain);
    await flushPromises();
    expect(plain.defaultPrevented).toBe(true);
    expect(
      document.body.querySelector('nav[aria-label="設定セクション"] a[aria-current="page"]')
        ?.textContent,
    ).toContain('ワークフロー');
  });

  it('?section が未知の値なら一般セクションを表示する', async () => {
    mountView({ searchSection: 'unknown-section' });
    await flushPromises();

    const nav = document.body.querySelector('nav[aria-label="設定セクション"]')!;
    const activeNav = nav.querySelector('a[aria-current="page"]');
    expect(activeNav?.textContent).toContain('一般');
  });

  it('403 は権限不足と明記する', async () => {
    updateMutateAsync.mockRejectedValue({ response: { status: 403 } });
    mountView();
    await flushPromises();

    await formEl().trigger('submit');
    await flushPromises();

    expect(document.body.querySelector('[role="alert"]')?.textContent).toContain(
      'プロジェクトの設定を変更できるのは、テナントのオーナーと Admin だけです。',
    );
    expect(document.body.textContent).not.toContain('プロジェクトを更新できませんでした');
  });

  describe('完了時に進捗を100%にする', () => {
    const on: ProjectResponse = { ...sampleProject, auto_progress_on_done: true };
    const body = {};

    function toggle() {
      const el = document.body.querySelector<HTMLElement>('#auto-progress-on-done');
      if (!el) throw new Error('switch not found');
      return el;
    }
    const checked = () => toggle().getAttribute('aria-checked');
    async function submit() {
      await formEl().trigger('submit');
      await flushPromises();
    }
    const sentBody = () => updateMutateAsync.mock.lastCall![0].body;

    it('保存済みの値を出し、変えたときだけ PUT に載せる', async () => {
      const wrapper = mountView();
      await flushPromises();
      expect(checked()).toBe('false');

      // オンにして保存
      updateMutateAsync.mockResolvedValue(on);
      toggle().click();
      await flushPromises();
      await submit();
      expect(sentBody()).toEqual({ ...body, auto_progress_on_done: true });
      // 一覧の取り直しが届く前でも保存した値を出し、もう一度保存しても送らない
      expect(checked()).toBe('true');
      await submit();
      expect(sentBody()).toEqual(body);

      // 解除
      await wrapper.setProps({ project: on });
      expect(checked()).toBe('true');
      updateMutateAsync.mockResolvedValue(sampleProject);
      toggle().click();
      await flushPromises();
      await submit();
      expect(sentBody()).toEqual({ ...body, auto_progress_on_done: false });
      expect(checked()).toBe('false');
    });

    it('保存していない間に外で変わった値へ追従し、名前の保存で巻き戻さない', async () => {
      updateMutateAsync.mockResolvedValue(sampleProject);
      const wrapper = mountView();
      await flushPromises();
      await submit();
      await wrapper.setProps({ project: on });
      expect(checked()).toBe('true');
      // 名前を変えて保存しても、進捗の設定は載せない（外で変わった値を巻き戻さない）
      await input('name').setValue('Renamed');
      await submit();
      expect(sentBody()).toEqual({ name: 'Renamed' });
    });

    it('失敗したら入力を残し、もう一度保存できる', async () => {
      updateMutateAsync.mockRejectedValueOnce(new Error('offline'));
      mountView();
      await flushPromises();
      toggle().click();
      await flushPromises();
      await submit();
      expect(document.body.textContent).toContain('プロジェクトを更新できませんでした');
      expect(checked()).toBe('true');

      updateMutateAsync.mockResolvedValue(on);
      await submit();
      expect(sentBody()).toEqual({ ...body, auto_progress_on_done: true });
    });

    it('プロジェクトを切り替えると入力を捨て、前の保存の遅い応答も反映しない', async () => {
      const other: ProjectResponse = {
        ...sampleProject,
        id: '00000000-0000-4000-8000-000000000020',
        name: 'Team Beta',
      };
      let finish!: (project: ProjectResponse) => void;
      updateMutateAsync.mockReturnValue(new Promise((resolve) => (finish = resolve)));
      const wrapper = mountView();
      await flushPromises();
      toggle().click();
      await flushPromises();
      await submit();

      await wrapper.setProps({ project: other });
      await flushPromises();
      expect(checked()).toBe('false');
      finish(on);
      await flushPromises();
      expect(checked()).toBe('false');
      expect(document.body.textContent).not.toContain('変更を保存しました');
    });

    it.each([
      [on, 'オン'],
      [sampleProject, 'オフ'],
    ])('管理できない人には値だけを出す', async (project, text) => {
      mountView({ canManage: false, project });
      await flushPromises();
      expect(document.body.querySelector('#auto-progress-on-done')).toBeNull();
      const term = [...document.body.querySelectorAll('dt')].find((dt) =>
        dt.textContent?.includes('完了時に進捗を100%にする'),
      );
      expect(term?.nextElementSibling?.textContent).toBe(text);
    });
  });

  describe('プロジェクトを管理できない人（canManage: false）', () => {
    function navLabels() {
      const nav = document.body.querySelector('nav[aria-label="設定セクション"]')!;
      return [...nav.querySelectorAll('a')].map((b) => b.textContent?.trim());
    }

    it('一般は読み取りだけで、保存の入力も保存ボタンも出さず、案内文を出す', async () => {
      mountView({ canManage: false });
      await flushPromises();

      expect(document.body.querySelector('form')).toBeNull();
      expect(document.body.querySelector('#name')).toBeNull();
      expect(
        [...document.body.querySelectorAll('button')].some((b) =>
          b.textContent?.includes('変更を保存'),
        ),
      ).toBe(false);
      const main = document.body.textContent ?? '';
      expect(main).toContain('Team Alpha');
      expect(main).toContain('Shared project');
      expect(main).toContain('ALPHA');
      expect(document.body.querySelector('[role="status"]')?.textContent).toContain(
        '名前・説明・アイコン・完了時の進捗を変更できるのは、テナントのオーナーと Admin だけです。',
      );
    });

    it('ナビに「削除」が無く、削除の確認も出せない', async () => {
      mountView({ canManage: false });
      await flushPromises();

      expect(navLabels()).not.toContain('削除');
      expect(navLabels()).toContain('ワークフロー');
      expect(document.body.querySelector('button[aria-label="プロジェクトを削除"]')).toBeNull();
    });

    it('他の節（ワークフローなど）へは切り替えられる', async () => {
      mountView({ canManage: false });
      await flushPromises();

      const nav = document.body.querySelector('nav[aria-label="設定セクション"]')!;
      const workflow = [...nav.querySelectorAll('a')].find((b) =>
        b.textContent?.includes('ワークフロー'),
      );
      workflow!.click();
      await flushPromises();

      expect(nav.querySelector('a[aria-current="page"]')?.textContent).toContain('ワークフロー');
    });

    it('?section=danger で来ても、削除ではなく一般を出す', async () => {
      mountView({ canManage: false, searchSection: 'danger' });
      await flushPromises();

      const nav = document.body.querySelector('nav[aria-label="設定セクション"]')!;
      expect(nav.querySelector('a[aria-current="page"]')?.textContent).toContain('一般');
      expect(document.body.textContent).not.toContain(
        'このプロジェクトとすべてのタスクを完全に削除します',
      );
    });

    it('削除の節を開いたまま canManage が false になったら、一般へ戻る', async () => {
      const wrapper = mountView({ canManage: true });
      await flushPromises();
      const nav = document.body.querySelector('nav[aria-label="設定セクション"]')!;
      [...nav.querySelectorAll('a')].find((b) => b.textContent?.includes('削除'))!.click();
      await flushPromises();
      expect(document.body.textContent).toContain(
        'このプロジェクトとすべてのタスクを完全に削除します',
      );

      await wrapper.setProps({ canManage: false });
      await flushPromises();

      expect(nav.querySelector('a[aria-current="page"]')?.textContent).toContain('一般');
      expect(document.body.textContent).not.toContain(
        'このプロジェクトとすべてのタスクを完全に削除します',
      );
    });

    it('対照: canManage が true なら、保存の入力と「削除」が出る', async () => {
      mountView({ canManage: true });
      await flushPromises();

      expect(document.body.querySelector('#name')).not.toBeNull();
      expect(navLabels()).toContain('削除');
    });
  });
  describe('アイコンの画像', () => {
    const uploadedUrl = 'https://task.example/api/v1/project-icons/project-icon-1.png';
    const file = new File(['image'], 'icon.png', { type: 'image/png' });
    let upload: ReturnType<typeof vi.fn>;

    function picker(wrapper: ReturnType<typeof mountView>) {
      return wrapper.getComponent(EmojiIconPicker);
    }

    beforeEach(() => {
      upload = vi.fn(async () =>
        Response.json({ ...sampleProject, icon_emoji: null, icon_url: uploadedUrl }),
      );
      // 画面を開いたときの公開設定の読み取りは別の口へ返す（画像のアップロードだけを数える）
      vi.stubGlobal(
        'fetch',
        vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
          const url = input instanceof Request ? input.url : input.toString();
          if (new URL(url, 'http://localhost').pathname.endsWith('/public-access')) {
            return Promise.resolve(Response.json({ message: 'forbidden' }, { status: 403 }));
          }
          return (upload as (...args: unknown[]) => Promise<Response>)(input, init);
        }),
      );
      vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:preview');
      vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
      updateMutateAsync.mockResolvedValue(sampleProject);
    });

    afterEach(() => {
      vi.restoreAllMocks();
    });

    it('選んだ画像は保存のときに PUT の後で multipart で送り、PUT では絵文字を変えない', async () => {
      const wrapper = mountView();
      await flushPromises();
      picker(wrapper).props('onImageSelect')!(file);
      await flushPromises();
      expect(picker(wrapper).props('imageUrl')).toBe('blob:preview');
      expect(upload).not.toHaveBeenCalled();

      await formEl().trigger('submit');
      await flushPromises();

      expect(updateMutateAsync).toHaveBeenCalledWith({
        params: { path: { tenant_id: TENANT_UUID, id: sampleProject.id } },
        body: {},
      });
      const [url, request] = upload.mock.calls[0]!;
      expect(url).toMatch(
        new RegExp(`/v1/tenants/${TENANT_UUID}/projects/${sampleProject.id}/icon$`),
      );
      expect(request.method).toBe('POST');
      expect(request.body.get('file')).toBe(file);
      expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:preview');
      expect(picker(wrapper).props('imageUrl')).toBe(uploadedUrl);
      expect(document.body.textContent).toContain('変更を保存しました');
    });

    it('画像を外して保存すると clear_icon_url を送る', async () => {
      const wrapper = mountView({ project: { ...sampleProject, icon_url: uploadedUrl } });
      await flushPromises();
      expect(picker(wrapper).props('imageUrl')).toBe(uploadedUrl);
      picker(wrapper).props('onImageRemove')!();
      await formEl().trigger('submit');
      await flushPromises();
      expect(updateMutateAsync).toHaveBeenCalledWith({
        params: { path: { tenant_id: TENANT_UUID, id: sampleProject.id } },
        body: { clear_icon_url: true },
      });
      expect(upload).not.toHaveBeenCalled();
    });

    it('絵文字を選ぶと、選んでいた画像と保存済みの画像を外す', async () => {
      const wrapper = mountView({ project: { ...sampleProject, icon_url: uploadedUrl } });
      await flushPromises();
      picker(wrapper).props('onImageSelect')!(file);
      picker(wrapper).vm.$emit('update:modelValue', '🚀');
      await flushPromises();
      expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:preview');
      expect(picker(wrapper).props('imageUrl')).toBeNull();

      await formEl().trigger('submit');
      await flushPromises();
      expect(updateMutateAsync).toHaveBeenCalledWith({
        params: { path: { tenant_id: TENANT_UUID, id: sampleProject.id } },
        body: {
          icon_emoji: '🚀',
          clear_icon_url: true,
        },
      });
      expect(upload).not.toHaveBeenCalled();
    });

    it('2 MiB ちょうどは選べ、1 バイトでも超えると選べない', async () => {
      const wrapper = mountView();
      await flushPromises();
      const limit = 2 * 1024 * 1024;
      picker(wrapper).props('onImageSelect')!(new File([new Uint8Array(limit + 1)], 'big.png'));
      await flushPromises();
      expect(document.body.textContent).toContain('画像のサイズは 2 MiB までです。');
      expect(picker(wrapper).props('imageUrl')).toBeNull();

      picker(wrapper).props('onImageSelect')!(new File([new Uint8Array(limit)], 'ok.png'));
      await flushPromises();
      expect(document.body.textContent).not.toContain('画像のサイズは 2 MiB までです。');
      expect(picker(wrapper).props('imageUrl')).toBe('blob:preview');
    });

    it('アップロードが 413 なら形式と大きさを案内し、保存済みとは出さない', async () => {
      upload.mockResolvedValueOnce(new Response(null, { status: 413 }));
      const wrapper = mountView();
      await flushPromises();
      picker(wrapper).props('onImageSelect')!(file);
      await formEl().trigger('submit');
      await flushPromises();
      expect(document.body.textContent).toContain(
        'PNG・JPEG（2 MiB まで）の画像を選んでください。',
      );
      expect(document.body.textContent).not.toContain('変更を保存しました');
      // 選んだ画像は残し、もう一度保存できる
      expect(picker(wrapper).props('imageUrl')).toBe('blob:preview');
    });
  });
});
