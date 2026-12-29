import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { defineComponent } from 'vue';
import { mount, flushPromises } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import {
  createTestApiClient,
  holdSessionRedirect,
  sessionExpired,
  sessionRestored,
} from '@/lib/api-vue-query';
import { resetCommentDrafts } from '@/composables/useCommentDrafts';
import { useOperationStates } from '@/composables/useOperationStates';
import { useAuthSession } from '../useAuthSession';
import { useAuthStore } from '@/stores/auth';

const mockUser = {
  id: '00000000-0000-0000-0000-000000000001',
  email: 'test@example.com',
  username: 'testuser',
  email_verified: true,
  is_admin: false,
  is_suspended: false,
  totp_enabled: false,
};

const { mockPagePathname, meQueryMockState } = vi.hoisted(() => ({
  mockPagePathname: { value: '/' as string },
  meQueryMockState: {
    controlled: false,
    data: { value: null as Record<string, unknown> | null },
    isError: { value: false },
    error: { value: null as unknown },
    isFetching: { value: false },
  },
}));

vi.mock('vike-vue/usePageContext', () => ({
  usePageContext: () => ({ urlPathname: mockPagePathname.value }),
}));

const fetchMock = vi.fn(async (input: Request) => {
  const url = input.url;
  const method = input.method.toUpperCase();

  if (method === 'GET' && url.includes('/v1/auth/me')) {
    return new Response(JSON.stringify(mockUser), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  }

  if (method === 'POST' && url.includes('/v1/auth/logout')) {
    return new Response(null, { status: 204 });
  }

  return new Response(JSON.stringify({ message: 'not found' }), {
    status: 404,
    headers: { 'Content-Type': 'application/json' },
  });
});

const testApi = createTestApiClient(fetchMock);

vi.mock('@/lib/api-vue-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/api-vue-query')>();
  return {
    ...actual,
    useMeQuery: (options?: { enabled?: import('vue').MaybeRefOrGetter<boolean> }) => {
      if (meQueryMockState.controlled) {
        return {
          data: meQueryMockState.data,
          isError: meQueryMockState.isError,
          error: meQueryMockState.error,
          isFetching: meQueryMockState.isFetching,
        };
      }
      return testApi.useQuery('get', '/v1/auth/me', undefined, {
        retry: false,
        ...(options?.enabled !== undefined ? { enabled: options.enabled } : {}),
      });
    },
    useLogoutMutation: () => testApi.useMutation('post', '/v1/auth/logout'),
    meQueryOptions: () => testApi.queryOptions('get', '/v1/auth/me', undefined, { retry: false }),
  };
});

describe('useAuthSession', () => {
  let queryClient: QueryClient;

  beforeEach(() => {
    setActivePinia(createPinia());
    mockPagePathname.value = '/';
    queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false },
        mutations: { retry: false },
      },
    });
    fetchMock.mockClear();
  });

  afterEach(() => {
    // 戻り先はページの URL から作るので、テストが変えた場所を次のテストへ持ち越さない
    window.history.replaceState(null, '', '/');
    queryClient.clear();
    meQueryMockState.controlled = false;
    meQueryMockState.data.value = null;
    meQueryMockState.isError.value = false;
    meQueryMockState.error.value = null;
    meQueryMockState.isFetching.value = false;
  });

  it('hydrates auth store from /v1/auth/me', async () => {
    let authStore!: ReturnType<typeof useAuthStore>;

    mount(
      defineComponent({
        setup() {
          useAuthSession();
          authStore = useAuthStore();
          return {};
        },
        template: '<div />',
      }),
      {
        global: {
          plugins: [[VueQueryPlugin, { queryClient }], createPinia()],
        },
      },
    );

    await flushPromises();

    expect(authStore.user).toEqual(mockUser);
  });

  it('logout clears store and redirects to /signin', async () => {
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    let logoutFn!: () => Promise<void>;
    let operations!: ReturnType<typeof useOperationStates>;

    mount(
      defineComponent({
        setup() {
          ({ logout: logoutFn } = useAuthSession());
          operations = useOperationStates();
          return {};
        },
        template: '<div />',
      }),
      {
        global: {
          plugins: [[VueQueryPlugin, { queryClient }], createPinia()],
        },
      },
    );

    await flushPromises();
    await operations.run('tenant-1/failed/', () => Promise.reject(new Error('失敗')));
    let reject!: (error: Error) => void;
    const running = operations.run(
      'tenant-1/pending/',
      () => new Promise<void>((_, r) => (reject = r)),
    );
    await logoutFn();
    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith('/signin');
    // 操作の失敗を消し、応答待ちだったものが後から失敗しても載せない
    reject(new Error('遅れた失敗'));
    await running;
    expect(operations.state('tenant-1/failed/')).toBeUndefined();
    expect(operations.state('tenant-1/pending/')).toBeUndefined();
    assignSpy.mockRestore();
  });

  it('ガードは元の URL（path + search + hash）を redirect_after に載せてサインインへ送る', async () => {
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    window.history.replaceState({}, '', '/t/x/projects/P/tasks/P-1?foo=1#c');
    meQueryMockState.controlled = true;
    meQueryMockState.isError.value = true;
    meQueryMockState.error.value = { response: { status: 401 } };
    try {
      mount(
        defineComponent({
          setup() {
            useAuthSession({ guard: true });
            return {};
          },
          template: '<div />',
        }),
        { global: { plugins: [[VueQueryPlugin, { queryClient }], createPinia()] } },
      );
      await flushPromises();
      expect(assignSpy).toHaveBeenCalledWith(
        '/signin?redirect_after=' + encodeURIComponent('/t/x/projects/P/tasks/P-1?foo=1#c'),
      );
    } finally {
      meQueryMockState.controlled = false;
      meQueryMockState.isError.value = false;
      meQueryMockState.error.value = null;
      window.history.replaceState({}, '', '/');
      assignSpy.mockRestore();
    }
  });

  it('does not fetch /me when guard is false', async () => {
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});

    mount(
      defineComponent({
        setup() {
          useAuthSession({ guard: false });
          return {};
        },
        template: '<div />',
      }),
      {
        global: {
          plugins: [[VueQueryPlugin, { queryClient }], createPinia()],
        },
      },
    );

    await flushPromises();

    const meCalls = fetchMock.mock.calls.filter((call) => call[0].url.includes('/v1/auth/me'));
    expect(meCalls).toHaveLength(0);
    expect(assignSpy).not.toHaveBeenCalled();
    assignSpy.mockRestore();
  });

  function mountSession(opts?: { guard?: boolean }) {
    let session!: ReturnType<typeof useAuthSession>;
    mount(
      defineComponent({
        setup() {
          session = useAuthSession(opts);
          return {};
        },
        template: '<div />',
      }),
      { global: { plugins: [[VueQueryPlugin, { queryClient }], createPinia()] } },
    );
    return session;
  }

  // 未保存を持つ画面（共同編集）が /signin への移動を止めている間の /me の拒否
  describe('移動を止める画面がある間', () => {
    let assignSpy: ReturnType<typeof vi.spyOn>;
    let release: () => void;
    let held: boolean;

    beforeEach(() => {
      vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
      held = true;
      release = holdSessionRedirect(() => held);
      assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    });

    afterEach(() => {
      release();
      sessionRestored();
      vi.useRealTimers();
      assignSpy.mockRestore();
      fetchMock.mockReset();
    });

    function rejectMe(status: number) {
      meQueryMockState.controlled = true;
      meQueryMockState.isError.value = true;
      meQueryMockState.error.value = { response: { status } };
    }

    /** 利用者の入った store を、マウントするコンポーネントと共有する */
    function mountSignedIn(opts?: { guard?: boolean }) {
      const pinia = createPinia();
      setActivePinia(pinia);
      const store = useAuthStore();
      store.setUser(mockUser as never);
      mount(
        defineComponent({
          setup() {
            useAuthSession(opts);
            return {};
          },
          template: '<div />',
        }),
        { global: { plugins: [[VueQueryPlugin, { queryClient }], pinia] } },
      );
      return store;
    }

    it.each([
      [401, '/signin'],
      [403, expect.stringContaining('/auth/2fa')],
    ])(
      '/me が %i でも利用者を消さず、移動もしない。止めなくなったら消して移動する',
      async (status, destination) => {
        rejectMe(status);
        const store = mountSignedIn({ guard: true });
        await vi.advanceTimersByTimeAsync(10_000);
        expect(assignSpy).not.toHaveBeenCalled();
        expect(store.user).not.toBeNull();
        expect(sessionExpired.value).toBe(true);

        held = false;
        await vi.advanceTimersByTimeAsync(2_000);
        expect(store.user).toBeNull();
        expect(assignSpy).toHaveBeenCalledExactlyOnceWith(destination);
      },
    );

    // サイドバーはガード無しで同じ store を使う。レイアウトが待つ間に消すと、名前とアバターが消える
    it('ガードの無い呼び出しも、止まっている間は利用者を消さず、移動も予約もしない', async () => {
      rejectMe(401);
      const store = mountSignedIn();
      await vi.advanceTimersByTimeAsync(10_000);
      expect(store.user).not.toBeNull();
      expect(sessionExpired.value).toBe(false);
      expect(assignSpy).not.toHaveBeenCalled();
    });

    it('止める画面が無ければ、ガードの無い呼び出しは利用者をすぐ消し、移動も予約もしない', async () => {
      held = false;
      rejectMe(401);
      const store = mountSignedIn();
      await vi.advanceTimersByTimeAsync(10_000);
      expect(store.user).toBeNull();
      expect(sessionExpired.value).toBe(false);
      expect(assignSpy).not.toHaveBeenCalled();
    });

    it('/signin の上では、今までどおり利用者をすぐ消し、移動も予約もしない', async () => {
      mockPagePathname.value = '/signin';
      rejectMe(401);
      const store = mountSignedIn({ guard: true });
      await vi.advanceTimersByTimeAsync(10_000);
      expect(store.user).toBeNull();
      expect(sessionExpired.value).toBe(false);
      expect(assignSpy).not.toHaveBeenCalled();
    });

    it('セッションが戻ったら /me を取り直し、利用者を保ったまま移動しない', async () => {
      let signedIn = false;
      fetchMock.mockImplementation(
        async () =>
          new Response(JSON.stringify(signedIn ? mockUser : { message: 'unauthorized' }), {
            status: signedIn ? 200 : 401,
            headers: { 'Content-Type': 'application/json' },
          }),
      );
      const store = mountSignedIn({ guard: true });
      await vi.advanceTimersByTimeAsync(3_000);
      expect(sessionExpired.value).toBe(true);
      expect(assignSpy).not.toHaveBeenCalled();
      const before = fetchMock.mock.calls.length;

      signedIn = true;
      sessionRestored();
      await vi.advanceTimersByTimeAsync(0);
      await flushPromises();
      // 前の試験のコンポーネントも同じ sessionExpired を見て取り直すので、回数は固定しない
      expect(fetchMock.mock.calls.length).toBeGreaterThan(before);
      expect(store.user).not.toBeNull();

      held = false;
      await vi.advanceTimersByTimeAsync(10_000);
      expect(assignSpy).not.toHaveBeenCalled();
    });
  });

  it('/me が 401 で clearUser が呼ばれてもコメントの下書きは残る', async () => {
    resetCommentDrafts();
    window.sessionStorage.setItem('task:comment-draft:u:t:list', 'x');
    fetchMock.mockImplementation(
      async () =>
        new Response(JSON.stringify({ message: 'unauthorized' }), {
          status: 401,
          headers: { 'Content-Type': 'application/json' },
        }),
    );
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSession({ guard: true });
    await flushPromises();
    expect(assignSpy).toHaveBeenCalledWith('/signin'); // 認証エラー経路（clearUser）を通った
    expect(window.sessionStorage.getItem('task:comment-draft:u:t:list')).toBe('x');
    assignSpy.mockRestore();
  });

  it('明示的なログアウトではコメントの下書きを消す', async () => {
    window.sessionStorage.setItem('task:comment-draft:u:t:list', 'x');
    fetchMock.mockImplementation(async (input: Request) =>
      input.method.toUpperCase() === 'GET'
        ? new Response(JSON.stringify(mockUser), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        : new Response(null, { status: 204 }),
    );
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const session = mountSession();
    await flushPromises();
    await session.logout();
    expect(window.sessionStorage.getItem('task:comment-draft:u:t:list')).toBeNull();
    assignSpy.mockRestore();
  });

  it('redirects unauthenticated users when guard is enabled', async () => {
    fetchMock.mockImplementation(async (input: Request) => {
      if (input.method.toUpperCase() === 'GET' && input.url.includes('/v1/auth/me')) {
        return new Response(JSON.stringify({ message: 'unauthorized' }), {
          status: 401,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      return new Response(null, { status: 204 });
    });

    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});

    mount(
      defineComponent({
        setup() {
          useAuthSession({ guard: true });
          return {};
        },
        template: '<div />',
      }),
      {
        global: {
          plugins: [[VueQueryPlugin, { queryClient }], createPinia()],
        },
      },
    );

    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith('/signin');
    assignSpy.mockRestore();
  });

  it('半認証（/me が 403）のときは /signin ではなく /auth/2fa へ進める', async () => {
    fetchMock.mockImplementation(async (input: Request) => {
      if (input.method.toUpperCase() === 'GET' && input.url.includes('/v1/auth/me')) {
        return new Response(JSON.stringify({ message: 'forbidden' }), {
          status: 403,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(null, { status: 204 });
    });
    window.history.replaceState(null, '', '/foo?x=1');
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});

    mount(
      defineComponent({
        setup() {
          useAuthSession({ guard: true });
          return {};
        },
        template: '<div />',
      }),
      { global: { plugins: [[VueQueryPlugin, { queryClient }], createPinia()] } },
    );
    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith('/auth/2fa?redirect_after=%2Ffoo%3Fx%3D1');
    expect(assignSpy).not.toHaveBeenCalledWith('/signin');
    assignSpy.mockRestore();
  });

  it('rejects invalid /me payload and clears user without setUser', async () => {
    fetchMock.mockImplementation(async (input: Request) => {
      if (input.method.toUpperCase() === 'GET' && input.url.includes('/v1/auth/me')) {
        return new Response(JSON.stringify({ id: 123, email: 'not-an-email' }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      return new Response(null, { status: 204 });
    });

    let authStore!: ReturnType<typeof useAuthStore>;

    mount(
      defineComponent({
        setup() {
          useAuthSession();
          authStore = useAuthStore();
          return {};
        },
        template: '<div />',
      }),
      {
        global: {
          plugins: [[VueQueryPlugin, { queryClient }], createPinia()],
        },
      },
    );

    await flushPromises();

    expect(authStore.user).toBeNull();
  });

  it('does not redirect on auth error when already on /signin', async () => {
    mockPagePathname.value = '/signin';

    fetchMock.mockImplementation(async (input: Request) => {
      if (input.method.toUpperCase() === 'GET' && input.url.includes('/v1/auth/me')) {
        return new Response(JSON.stringify({ message: 'unauthorized' }), {
          status: 401,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(null, { status: 204 });
    });

    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});

    mount(
      defineComponent({
        setup() {
          useAuthSession({ guard: true });
          return {};
        },
        template: '<div />',
      }),
      {
        global: {
          plugins: [[VueQueryPlugin, { queryClient }], createPinia()],
        },
      },
    );

    await flushPromises();

    expect(assignSpy).not.toHaveBeenCalled();
    assignSpy.mockRestore();
    mockPagePathname.value = '/';
  });

  it('does not clear user or redirect while me query error is in-flight', async () => {
    meQueryMockState.controlled = true;
    meQueryMockState.isError.value = true;
    meQueryMockState.isFetching.value = true;

    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const pinia = createPinia();
    setActivePinia(pinia);
    const authStore = useAuthStore();
    authStore.setUser(mockUser);

    mount(
      defineComponent({
        setup() {
          useAuthSession({ guard: true });
          return {};
        },
        template: '<div />',
      }),
      {
        global: {
          plugins: [[VueQueryPlugin, { queryClient }], pinia],
        },
      },
    );

    await flushPromises();

    expect(authStore.user).toEqual(mockUser);
    expect(assignSpy).not.toHaveBeenCalled();
    assignSpy.mockRestore();
  });

  it('clears user and redirects when me query error is settled', async () => {
    meQueryMockState.controlled = true;
    meQueryMockState.isError.value = true;
    meQueryMockState.error.value = { response: { status: 401 } };
    meQueryMockState.isFetching.value = false;

    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const pinia = createPinia();
    setActivePinia(pinia);
    const authStore = useAuthStore();
    authStore.setUser(mockUser);

    mount(
      defineComponent({
        setup() {
          useAuthSession({ guard: true });
          return {};
        },
        template: '<div />',
      }),
      {
        global: {
          plugins: [[VueQueryPlugin, { queryClient }], pinia],
        },
      },
    );

    await flushPromises();

    expect(authStore.user).toBeNull();
    expect(assignSpy).toHaveBeenCalledWith('/signin');
    assignSpy.mockRestore();
  });

  // 2FA の途中や停止中のセッションは /me が 403 を返す。接続エラーと誤認して留めない
  it('leaves the page instead of offering retry when /me is rejected with 403', async () => {
    meQueryMockState.controlled = true;
    meQueryMockState.isError.value = true;
    meQueryMockState.error.value = { response: { status: 403 } };
    meQueryMockState.isFetching.value = false;

    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const pinia = createPinia();
    setActivePinia(pinia);
    const authStore = useAuthStore();
    authStore.setUser(mockUser);
    let session!: ReturnType<typeof useAuthSession>;

    mount(
      defineComponent({
        setup() {
          session = useAuthSession({ guard: true });
          return {};
        },
        template: '<div />',
      }),
      { global: { plugins: [[VueQueryPlugin, { queryClient }], pinia] } },
    );

    await flushPromises();

    expect(authStore.user).toBeNull();
    expect(assignSpy).toHaveBeenCalledWith(expect.stringContaining('/auth/2fa'));
    expect(session.isTransientError.value).toBe(false);
    assignSpy.mockRestore();
  });

  it.each([
    ['500', { response: { status: 500 } }],
    ['network error', new TypeError('Failed to fetch')],
  ])('keeps the session and offers retry on %s', async (_name, error) => {
    meQueryMockState.controlled = true;
    meQueryMockState.isError.value = true;
    meQueryMockState.isFetching.value = false;
    meQueryMockState.error.value = error;

    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const pinia = createPinia();
    setActivePinia(pinia);
    const authStore = useAuthStore();
    authStore.setUser(mockUser);
    let session!: ReturnType<typeof useAuthSession>;

    mount(
      defineComponent({
        setup() {
          session = useAuthSession({ guard: true });
          return {};
        },
        template: '<div />',
      }),
      { global: { plugins: [[VueQueryPlugin, { queryClient }], pinia] } },
    );

    await flushPromises();

    expect(authStore.user).toEqual(mockUser);
    expect(assignSpy).not.toHaveBeenCalled();
    expect(session.isTransientError.value).toBe(true);
    assignSpy.mockRestore();
  });
});
