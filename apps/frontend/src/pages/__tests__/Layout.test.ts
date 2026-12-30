import { describe, it, expect, afterEach, beforeEach, vi } from 'vitest';
import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import { createPinia } from 'pinia';
import { h, ref } from 'vue';

import ExternalLinkGuard from '@/components/ExternalLinkGuard.vue';
import { pendingExternal } from '@/composables/useExternalLinkGuard';
import { useOperationStates } from '@/composables/useOperationStates';
import {
  holdSessionRedirect,
  sessionExpired,
  sessionRedirectOnHold,
  sessionRestored,
} from '@/lib/api-vue-query';
import { useTenantStore } from '@/stores/tenant';
import Layout from '../+Layout.vue';

enableAutoUnmount(afterEach);

const mockUser = {
  id: '00000000-0000-0000-0000-000000000001',
  email: 'test@example.com',
  username: 'testuser',
  email_verified: true,
  is_admin: false,
  is_suspended: false,
  totp_enabled: false,
};

// 認証ガードが有効なページでは /v1/auth/me が飛ぶ。応答は返さず未解決のままにして
// 「解決を待っている」状態を再現する
beforeEach(() => {
  vi.stubGlobal(
    'fetch',
    vi.fn(() => new Promise<Response>(() => {})),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

// サインイン前に開くページは認証ガードを通さず、そのまま中身を描画する。
// ここから漏れると /signin へリダイレクトされ、メール確認・パスワード再設定が完了できない。
// /desktop/authorize は未ログインなら自分でサインインへ送る（戻り先を覚えるため）。
const PRE_AUTH_PATHS = [
  '/signin',
  '/signup',
  '/auth/reset-password',
  '/verify-email',
  '/desktop/authorize',
];

function newQueryClient() {
  return new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
}

function mountLayout(
  urlPathname: string,
  queryClient = newQueryClient(),
  pageContext: Record<string, unknown> = {},
  slot: () => unknown = () => h('div', 'ページ本体'),
) {
  return mount(Layout, {
    attachTo: document.body,
    slots: { default: slot as never },
    global: {
      plugins: [createPinia(), [VueQueryPlugin, { queryClient }]],
      provide: {
        'vike-vue:usePageContext': { urlPathname, urlParsed: { search: {} }, ...pageContext },
      },
      // vike のランタイム前提のコンポーネントは単体マウントできない
      stubs: {
        ClientOnly: true,
        AppTenantRail: true,
        AppSidebar: true,
        AppSidebarSkeleton: true,
        AppBreadcrumbs: true,
        AppHeader: true,
        PendingInvitationsBanner: true,
      },
    },
  });
}

/** 狭い画面（max-width: 768px）かどうかを matchMedia で決める */
function stubViewport(mobile: boolean) {
  vi.stubGlobal(
    'matchMedia',
    vi.fn((query: string) => ({
      matches: mobile && query.includes('max-width: 768px'),
      media: query,
      onchange: null,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  );
}

function stubSignedIn() {
  vi.stubGlobal(
    'fetch',
    vi.fn(
      async () =>
        new Response(JSON.stringify(mockUser), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
    ),
  );
}

describe('+Layout', () => {
  it('テナントを切り替えたら、前のテナントの操作の失敗を捨てる', async () => {
    const queryClient = newQueryClient();
    mountLayout('/my-tasks', queryClient);
    let operations!: ReturnType<typeof useOperationStates>;
    mount(
      {
        setup() {
          operations = useOperationStates();
          return () => null;
        },
      },
      { global: { plugins: [[VueQueryPlugin, { queryClient }]] } },
    );
    const tenantStore = useTenantStore();
    tenantStore.selectedTenantId = 'tenant-1';
    await flushPromises();
    await operations.run('tenant-1/a/', () => Promise.reject(new Error('失敗')));
    expect(operations.state('tenant-1/a/')?.status).toBe('failed');

    tenantStore.selectedTenantId = 'tenant-2';
    await flushPromises();
    expect(operations.state('tenant-1/a/')).toBeUndefined();
  });

  it.each(PRE_AUTH_PATHS)('%s は認証ガードを通さずページを描画する', async (path) => {
    const wrapper = mountLayout(path);
    await flushPromises();

    expect(wrapper.text()).toContain('ページ本体');
    expect(wrapper.text()).not.toContain('読み込み中…');
    expect(wrapper.find('pending-invitations-banner-stub').exists()).toBe(false);
  });

  it('通常のページは認証の解決を待つ', async () => {
    const wrapper = mountLayout('/my-tasks');
    await flushPromises();

    expect(wrapper.text()).not.toContain('ページ本体');
  });

  it('帯（検索・設定・ユーザー）とレールとサイドバーを本文の外に並べて本文だけをスクロールさせる', async () => {
    stubSignedIn();

    const wrapper = mountLayout('/my-tasks');
    await flushPromises();

    // 画面の高さに固定した外枠が、ナビと本文の列を横に並べる。本文の列は、帯を本文の上に重ねる
    const scrollContainer = wrapper.get('main');
    expect(scrollContainer.find('pending-invitations-banner-stub').exists()).toBe(true);
    const column = scrollContainer.element.parentElement!;
    expect([...column.classList]).toEqual(expect.arrayContaining(['flex', 'flex-col', 'min-h-0']));
    const header = wrapper.get('app-header-stub').element;
    expect(header.parentElement).toBe(column);
    expect(scrollContainer.element.contains(header)).toBe(false);
    const shell = column.parentElement!;
    expect([...shell.classList]).toEqual(
      expect.arrayContaining(['flex', 'h-svh', 'overflow-hidden']),
    );
    expect([...shell.classList]).not.toContain('flex-col');
    expect(scrollContainer.classes()).toEqual(
      expect.arrayContaining(['min-h-0', 'min-w-0', 'overflow-y-auto']),
    );

    const rail = wrapper.get('app-tenant-rail-stub').element;
    expect(shell.contains(rail)).toBe(true);
    expect(scrollContainer.element.contains(rail)).toBe(false);
    // レールはサイドバーの左に並ぶ
    const navigation = wrapper.get('[data-slot="app-navigation"]').element;
    expect(navigation.firstElementChild).toBe(rail);
    expect(navigation.contains(wrapper.get('app-sidebar-stub').element)).toBe(true);
  });

  describe('本文の上の帯', () => {
    it('広い画面ではパンくずを出し、今のテナントのボタンは出さない', async () => {
      stubViewport(false);
      stubSignedIn();
      const wrapper = mountLayout('/my-tasks');
      await flushPromises();

      expect(wrapper.find('app-breadcrumbs-stub').exists()).toBe(true);
      expect(wrapper.find('[data-slot="current-tenant"]').exists()).toBe(false);
    });

    it('狭い画面ではパンくずの代わりに今のテナントを出し、押すと Drawer を開く', async () => {
      stubViewport(true);
      stubSignedIn();
      const wrapper = mountLayout('/my-tasks');
      await flushPromises();

      expect(wrapper.find('app-breadcrumbs-stub').exists()).toBe(false);
      const current = wrapper.get('[data-slot="current-tenant"]');
      expect(current.attributes('aria-haspopup')).toBe('dialog');
      expect(current.attributes('aria-controls')).toBe('app-sidebar');
      // テナント一覧はまだ無いので、サイドバーの見出しと同じ文言になる
      expect(current.text()).toBe('所属テナントなし');

      const toggle = wrapper.get('button[aria-label="サイドバーを開閉"]');
      expect(toggle.attributes('aria-expanded')).toBe('false');
      await current.trigger('click');
      expect(toggle.attributes('aria-expanded')).toBe('true');
    });
  });

  // 広い画面はサイドバーの下端のボタンと Ctrl/⌘+B でアイコンだけの表示（rail）を切り替え、旧サイドバーと同じ cookie に残す。
  // 値の意味も引き継ぐ（sidebar_state=false が畳んだ状態）ので、既存の利用者の状態がそのまま効く
  describe('広い画面のサイドバーの縮小', () => {
    afterEach(() => {
      document.cookie = 'sidebar_state=; path=/; max-age=0';
    });
    const isRail = (wrapper: ReturnType<typeof mountLayout>) =>
      wrapper.get('app-sidebar-stub').attributes('rail');
    const pressToggle = () =>
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'b', ctrlKey: true }));

    it('本文の上に開閉ボタンを出さない（サイドバーの下端のボタンに任せる）', async () => {
      stubSignedIn();
      const wrapper = mountLayout('/my-tasks');
      await flushPromises();

      expect(wrapper.find('button[aria-label="サイドバーを開閉"]').exists()).toBe(false);
    });

    it('rail を切り替えて cookie に残す', async () => {
      stubSignedIn();
      const wrapper = mountLayout('/my-tasks');
      await flushPromises();
      expect(isRail(wrapper)).toBe('false');

      pressToggle();
      await flushPromises();
      expect(isRail(wrapper)).toBe('true');
      expect(document.cookie).toContain('sidebar_state=false');

      pressToggle();
      await flushPromises();
      expect(isRail(wrapper)).toBe('false');
      expect(document.cookie).toContain('sidebar_state=true');
    });

    it('cookie が sidebar_state=false なら rail で開く', async () => {
      document.cookie = 'sidebar_state=false; path=/';
      stubSignedIn();
      const wrapper = mountLayout('/my-tasks');
      await flushPromises();

      expect(isRail(wrapper)).toBe('true');
    });
  });

  it('メール未認証の案内は、/me の再取得が失敗しても維持する', async () => {
    const unverified = { ...mockUser, email_verified: false };
    let fail = false;
    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        fail
          ? new Response(JSON.stringify({ message: 'boom' }), {
              status: 500,
              headers: { 'Content-Type': 'application/json' },
            })
          : new Response(JSON.stringify(unverified), {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            }),
      ),
    );
    const queryClient = newQueryClient();
    const wrapper = mountLayout('/my-tasks', queryClient);
    await flushPromises();
    expect(wrapper.text()).toContain(unverified.email);
    expect(wrapper.find('pending-invitations-banner-stub').exists()).toBe(false);
    expect(wrapper.find('app-tenant-rail-stub').exists()).toBe(false);

    // 再試行の待ち（指数バックオフ）を飛ばして、最終的な失敗まで進める
    vi.useFakeTimers({ toFake: ['setTimeout'] });
    fail = true;
    void queryClient.refetchQueries({ queryKey: ['get', '/v1/auth/me'] });
    await vi.advanceTimersByTimeAsync(10_000);
    await flushPromises();
    vi.useRealTimers();

    expect(queryClient.getQueryState(['get', '/v1/auth/me'])?.status).toBe('error');
    expect(wrapper.text()).toContain(unverified.email);
    expect(wrapper.find('app-tenant-rail-stub').exists()).toBe(false);
  });

  // 共同編集が未保存を残して元のアカウントを待つ間に、別のタブでメール未確認のアカウントへ替わった
  it('移動を止める画面がある間は、/me がメール未確認に替わっても本文を差し替えない', async () => {
    let user = mockUser;
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () =>
          new Response(JSON.stringify(user), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
      ),
    );
    const queryClient = newQueryClient();
    const wrapper = mountLayout('/my-tasks', queryClient);
    await flushPromises();
    expect(wrapper.text()).toContain('ページ本体');

    const release = holdSessionRedirect(() => true);
    user = { ...mockUser, email: 'other@example.com', email_verified: false };
    await queryClient.refetchQueries({ queryKey: ['get', '/v1/auth/me'] });
    await flushPromises();
    expect(wrapper.text()).toContain('ページ本体');
    expect(wrapper.text()).not.toContain('other@example.com');

    // 止める画面が無くなれば、メール未確認の案内に替える
    release();
    await flushPromises();
    expect(wrapper.text()).not.toContain('ページ本体');
    expect(wrapper.text()).toContain('other@example.com');
  });

  // 登録したままの画面の hold が偽に替わる（共同編集が送り直せない終わりの状態に入った）
  it('移動を止める画面の hold が偽に替われば、登録が残っていてもメール未確認の案内に替える', async () => {
    const user = { ...mockUser, email: 'other@example.com', email_verified: false };
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () =>
          new Response(JSON.stringify(user), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
      ),
    );
    const held = ref(true);
    const release = holdSessionRedirect(() => held.value);
    const wrapper = mountLayout('/my-tasks');
    await flushPromises();
    expect(wrapper.text()).toContain('ページ本体');

    held.value = false;
    await flushPromises();
    expect(wrapper.text()).not.toContain('ページ本体');
    expect(wrapper.text()).toContain('other@example.com');
    release();
  });

  it('セッション切れの帯は、移動を止めている間だけサインインを促す文言と新しいタブのリンクになる', async () => {
    stubSignedIn();
    const wrapper = mountLayout('/my-tasks');
    await flushPromises();
    sessionExpired.value = true;
    sessionRedirectOnHold.value = true;
    await flushPromises();
    expect(wrapper.text()).toContain('別のタブでサインインし直すと、未保存の変更を保存します');
    expect(wrapper.text()).not.toContain('サインイン画面へ移動します');
    const link = wrapper.get('a[href="/signin"]');
    expect(link.attributes('target')).toBe('_blank');
    expect(link.text()).toBe('サインイン画面を開く');

    sessionRedirectOnHold.value = false;
    await flushPromises();
    expect(wrapper.text()).toContain('セッションが切れました。サインイン画面へ移動します。');
    expect(wrapper.find('a[href="/signin"]').exists()).toBe(false);
    sessionRestored();
  });

  // 未保存の共同編集が止めている間は、/me の 401 でも移動しない（下の [401, '/signin'] の対照）
  it('/me が 401 でも、移動を止める画面がある間は移動せず、止めなくなったら移動する', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    let held = true;
    const release = holdSessionRedirect(() => held);
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () =>
          new Response(JSON.stringify({ message: 'rejected' }), {
            status: 401,
            headers: { 'Content-Type': 'application/json' },
          }),
      ),
    );

    const wrapper = mountLayout('/my-tasks');
    await vi.advanceTimersByTimeAsync(10_000);
    expect(assignSpy).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('別のタブでサインインし直すと、未保存の変更を保存します');

    held = false;
    await vi.advanceTimersByTimeAsync(2_000);
    expect(assignSpy).toHaveBeenCalledExactlyOnceWith('/signin');

    release();
    sessionRestored();
    vi.useRealTimers();
    assignSpy.mockRestore();
  });

  // 2FA の途中や停止中のセッションは /me が 403 を返す。接続エラーと誤認して留めない
  it.each([
    [401, '/signin'],
    [403, expect.stringContaining('/auth/2fa')],
  ])('/me が %i なら再試行せずに移動し、接続エラーを出さない', async (status, destination) => {
    vi.useFakeTimers({ toFake: ['setTimeout'] });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const fetchMock = vi.fn(
      async () =>
        new Response(JSON.stringify({ message: 'rejected' }), {
          status,
          headers: { 'Content-Type': 'application/json' },
        }),
    );
    vi.stubGlobal('fetch', fetchMock);

    const wrapper = mountLayout('/my-tasks');
    await vi.advanceTimersByTimeAsync(10_000);
    vi.useRealTimers();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(assignSpy).toHaveBeenCalledWith(destination);
    expect(wrapper.text()).not.toContain('サーバーに接続できませんでした');
    assignSpy.mockRestore();
  });

  describe('公開タスクの画面', () => {
    const route = { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-42' };
    const publicTaskData = {
      mode: 'public',
      route,
      descriptionHtml: '<p>公開の説明</p>',
      descriptionSource: '公開の説明',
      resolved: {
        tenantDisplayId: 'acme',
        projectKey: 'ENG',
        tenantId: '11111111-2222-3333-4444-555555555555',
        projectId: '66666666-7777-8888-9999-aaaaaaaaaaaa',
      },
      publicAccess: { attachments: false, reviews: false },
      task: {
        id: 'bbbbbbbb-cccc-dddd-eeee-ffffffffffff',
        seq_id: 42,
        title: '公開タスク',
        description: '公開の説明',
        status_id: 's1',
        members_only: false,
      },
    };

    function stubPublicBackend() {
      vi.stubGlobal(
        'fetch',
        vi.fn(async (input: RequestInfo | URL) => {
          const url = input instanceof Request ? input.url : input.toString();
          const path = new URL(url, 'http://localhost').pathname;
          let body: unknown = {};
          if (path.endsWith('/statuses')) body = [{ id: 's1', name: '進行中' }];
          else if (path.endsWith('/comments')) body = { comments: [], mentions: {} };
          else if (path.endsWith('/activities'))
            body = { activities: [], total: 0, next_cursor: null };
          else if (path.endsWith('/relations'))
            body = { parent: null, subtasks: [], blocks: [], blocked_by: [] };
          else if (path.endsWith('/forge')) body = { pull_requests: [] };
          else return new Response(JSON.stringify({ message: 'not found' }), { status: 404 });
          return new Response(JSON.stringify(body), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }),
      );
    }

    it('ルートと全パラメーターが一致するときだけ公開画面を直接描画し、通常レイアウトを組まない', async () => {
      stubPublicBackend();
      const wrapper = mountLayout('/acme/projects/ENG/tasks/ENG-42', newQueryClient(), {
        data: publicTaskData,
        routeParams: { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-42' },
      });
      await flushPromises();
      await vi.waitFor(() => expect(wrapper.text()).toContain('公開タスク'));
      expect(wrapper.text()).toContain('進行中');
      expect(wrapper.html()).toContain('<p>公開の説明</p>');
      expect(wrapper.find('app-tenant-rail-stub').exists()).toBe(false);
      expect(wrapper.text()).not.toContain('ページ本体');
    });

    describe('外部リンクの確認', () => {
      afterEach(() => {
        pendingExternal.value = null;
        localStorage.clear();
      });

      /** ExternalLinkGuard.test.ts の click と同じ送り方で、既定の動作を止めたかを返す */
      function click(target: Element): boolean {
        let prevented = false;
        window.addEventListener(
          'click',
          (seen) => {
            prevented = seen.defaultPrevented;
            seen.preventDefault();
          },
          { once: true },
        );
        target.dispatchEvent(
          new MouseEvent('click', { bubbles: true, cancelable: true, composed: true, button: 0 }),
        );
        return prevented;
      }

      it('公開の画面でも説明の外部リンクを押すと確認を出す', async () => {
        stubPublicBackend();
        const wrapper = mountLayout('/acme/projects/ENG/tasks/ENG-42', newQueryClient(), {
          data: {
            ...publicTaskData,
            descriptionHtml: '<p><a href="https://example.com/x">例</a></p>',
          },
          routeParams: { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-42' },
        });
        await flushPromises();
        expect(click(wrapper.get('.kfm-content a').element)).toBe(true);
        expect(pendingExternal.value).toEqual({
          url: 'https://example.com/x',
          host: 'example.com',
        });
        expect(wrapper.findAllComponents(ExternalLinkGuard)).toHaveLength(1);
      });

      it('通常の画面でも本文の外部リンクを押すと確認を出す', async () => {
        stubSignedIn();
        const wrapper = mountLayout('/my-tasks', newQueryClient(), {}, () =>
          h('div', { class: 'kfm-content' }, [h('a', { href: 'https://example.com/x' }, '例')]),
        );
        await vi.waitFor(() => expect(wrapper.find('.kfm-content a').exists()).toBe(true));
        expect(click(wrapper.get('.kfm-content a').element)).toBe(true);
        expect(pendingExternal.value).toEqual({
          url: 'https://example.com/x',
          host: 'example.com',
        });
        expect(wrapper.findAllComponents(ExternalLinkGuard)).toHaveLength(1);
      });
    });

    it('拒否・障害の data も公開画面でメッセージと再試行を出す', async () => {
      const wrapper = mountLayout('/acme/projects/ENG/tasks/ENG-42', newQueryClient(), {
        data: {
          mode: 'error',
          route,
          descriptionHtml: null,
          descriptionSource: null,
          resolved: null,
          status: 404,
          message: 'このタスクは閲覧できません。',
        },
        routeParams: { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-42' },
      });
      await flushPromises();
      expect(wrapper.text()).toContain('このタスクは閲覧できません。');
      expect(wrapper.text()).toContain('再試行');
      expect(wrapper.find('app-tenant-rail-stub').exists()).toBe(false);
    });

    it('ルートのパラメーターが食い違うときは公開画面に切り替えない', async () => {
      stubSignedIn();
      const wrapper = mountLayout('/acme/projects/ENG/tasks/ENG-42', newQueryClient(), {
        data: publicTaskData,
        routeParams: { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-99' },
      });
      await flushPromises();
      expect(wrapper.text()).toContain('ページ本体');
      expect(wrapper.text()).not.toContain('公開タスク');
      expect(wrapper.find('app-tenant-rail-stub').exists()).toBe(true);
    });
  });
});
