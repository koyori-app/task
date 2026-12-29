// テストケースの一覧（docs/dev/features/account-settings.md から移した）
// - パスワードあり／なしの出し分け、初回設定に現在のパスワード欄を出さないこと、確認不一致で送信しないこと
// - 現在のパスワード不一致の表示、変更後のサインイン画面への遷移
// - 連携一覧と追加候補、self-hosted は未連携の instance だけを表示名で候補に出すこと（URL は入力させない）
// - 成功通知がマーカーを根拠にすること（URL だけでは出ないこと）
// - 確認を挟む解除と `instance_url` の付与、最後の認証方法の拒否表示
// - 本人確認: 連携の追加と初回のパスワードの前に問い、要れば dialog で確かめてから押し直さずに続けること、
//   連携で確かめて戻った後に続けること、確かめられずに戻った時に出し直すこと、GitHub App は問わないこと
// - 連携の開始: 連携一覧を取得できるまで候補を出さないこと、移る直前に、一覧の取得に失敗して
//   いないことと連携済みでないことを確かめ直すこと、「連携へ進みます」は移る時だけ出すこと

import { describe, it, expect, afterEach, vi } from 'vitest';
import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import AuthMethodsSection from '../AuthMethodsSection.vue';
import { useReauthGate } from '@/composables/useReauthGate';
import { OAUTH_LINK_NOTICE, REAUTH_RESUME_NOTICE } from '@/lib/one-time-notice';
import type { components } from '@/generated/api';

const USER_ID = '00000000-0000-0000-0000-000000000001';
const INSTANCE_URL = 'https://gitlab.example.com';
const OTHER_INSTANCE_URL = 'https://gitlab.example.org';
/** 汎用 OIDC の連携は issuer 込みで保存される（backend の `db_provider_key`）。 */
const OIDC_CONNECTION = 'oidc:https://idp.example.com';

function user(hasPassword: boolean): components['schemas']['UserResponse'] {
  return {
    id: USER_ID,
    username: 'tester',
    email: 'tester@example.com',
    email_verified: true,
    is_admin: false,
    is_suspended: false,
    totp_enabled: false,
    has_password: hasPassword,
    bio: null,
    avatar_url: null,
  };
}

type Connection = components['schemas']['OAuthConnectionItem'];
type Provider = components['schemas']['OAuthProviderItem'];

type MockState = {
  connections: Connection[];
  providers: Provider[];
  passkeyCount?: number;
  /** DELETE /oauth/connections/{provider} の返り値。未指定なら 204。 */
  disconnectError?: { status: number; message: string };
  /** POST /password と /password/change の返り値。未指定なら成功。 */
  passwordError?: { status: number; message: string };
  /** POST /password が先に何度 reauth-required を返すか（打っている間に期間が切れた形）。 */
  passwordReauthRequired?: number;
  /** GET /v1/auth/reauth の返り値。未指定なら印あり（関所を素通りする）。'offline' は通信の切れ。 */
  reauth?: ReauthStatus | { status: number } | 'offline';
  /** POST /v1/auth/reauth/password の正しいパスワード。合えば印を立てる。 */
  reauthPassword?: string;
};

type ReauthStatus = components['schemas']['ReauthStatusResponse'];

const FRESH: ReauthStatus = {
  fresh: true,
  expires_at: '2999-01-01T00:00:00Z',
  remaining_secs: 300,
  window_secs: 300,
  methods: { password: true, passkey: false, oauth: [] },
};

function stale(methods: Partial<ReauthStatus['methods']> = {}): ReauthStatus {
  return {
    fresh: false,
    expires_at: null,
    remaining_secs: null,
    window_secs: 300,
    methods: { password: true, passkey: false, oauth: [], ...methods },
  };
}

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

function stubFetch(state: MockState) {
  const deleted: string[] = [];
  const passwordBodies: unknown[] = [];
  const reauthQueries: number[] = [];
  let reauthRequired = state.passwordReauthRequired ?? 0;

  const fetchMock = vi.fn(async (req: Request | string, init?: RequestInit) => {
    const rawUrl = typeof req === 'string' ? req : req.url;
    const method = typeof req === 'string' ? (init?.method ?? 'GET') : req.method;
    const url = new URL(rawUrl, 'http://localhost');
    const pathname = url.pathname;

    // 強度判定はサーバー側 API。debounce 越しに飛んでも落ちないようにしておく。
    if (pathname.endsWith('/internal/password-strength')) {
      return jsonResponse({ strength: 'high' });
    }
    if (method === 'GET' && pathname.endsWith('/v1/auth/oauth/connections')) {
      return jsonResponse({ connections: state.connections });
    }
    if (method === 'GET' && pathname.endsWith('/v1/auth/oauth/providers')) {
      return jsonResponse({ providers: state.providers });
    }
    if (method === 'GET' && pathname.endsWith('/v1/auth/passkeys')) {
      return jsonResponse({
        passkeys: Array.from({ length: state.passkeyCount ?? 0 }, (_, i) => ({
          id: `passkey-${i}`,
          name: `key ${i}`,
          created_at: '2026-09-01T00:00:00Z',
          last_used_at: null,
        })),
      });
    }
    if (method === 'GET' && pathname.endsWith('/v1/auth/reauth')) {
      reauthQueries.push(1);
      const reauth = state.reauth ?? FRESH;
      if (reauth === 'offline') throw new TypeError('Failed to fetch');
      if ('status' in reauth) return jsonResponse({ message: 'internal' }, reauth.status);
      return jsonResponse(reauth);
    }
    if (method === 'POST' && pathname.endsWith('/v1/auth/reauth/password')) {
      const body = (await (req as Request).clone().json()) as { password: string };
      if (body.password !== state.reauthPassword) {
        return jsonResponse({ message: 'invalid-current-password' }, 400);
      }
      state.reauth = FRESH;
      return new Response(null, { status: 204 });
    }
    if (method === 'DELETE' && pathname.includes('/v1/auth/oauth/connections/')) {
      deleted.push(`${pathname}${url.search}`);
      if (state.disconnectError) {
        return jsonResponse(
          { message: state.disconnectError.message },
          state.disconnectError.status,
        );
      }
      const provider = pathname.split('/').pop();
      state.connections = state.connections.filter((c) => c.provider !== provider);
      return new Response(null, { status: 204 });
    }
    if (method === 'POST' && pathname.endsWith('/v1/auth/password')) {
      passwordBodies.push(typeof req === 'string' ? init?.body : await req.clone().json());
      if (reauthRequired > 0) {
        reauthRequired -= 1;
        state.reauth = stale();
        return jsonResponse({ message: 'reauth-required' }, 403);
      }
      if (state.passwordError) {
        return jsonResponse({ message: state.passwordError.message }, state.passwordError.status);
      }
      return new Response(null, { status: 204 });
    }
    if (method === 'POST' && pathname.endsWith('/v1/auth/password/change')) {
      passwordBodies.push(typeof req === 'string' ? init?.body : await req.clone().json());
      if (state.passwordError) {
        return jsonResponse({ message: state.passwordError.message }, state.passwordError.status);
      }
      return jsonResponse({ message: 'ok' });
    }
    return jsonResponse({ message: 'not-found' }, 404);
  });

  vi.stubGlobal('fetch', fetchMock);
  return { deleted, passwordBodies, reauthQueries };
}

function mountSection(
  hasPassword = true,
  queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  }),
) {
  return mount(AuthMethodsSection, {
    props: { user: user(hasPassword) },
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  });
}

function bodyButton(label: string) {
  return [...document.body.querySelectorAll('button')].find((b) => b.textContent?.trim() === label);
}

function clickBodyButton(label: string) {
  const button = bodyButton(label);
  if (!button) throw new Error(`button "${label}" not found`);
  button.click();
}

/** `/oauth/providers` の 1 件。OIDC だけ連携一覧の識別子が slug と違う。 */
function provider(slug: string, connectionProvider = slug): Provider {
  return {
    provider: slug,
    connection_provider: connectionProvider,
    instance_url: null,
    display_name: null,
    sign_in: slug !== 'github_app' && slug !== 'discord',
  };
}

/** self-hosted の instance 1 つ分の入口。 */
function instance(url: string, name: string, slug = 'gitlab_selfhosted'): Provider {
  return { ...provider(slug), instance_url: url, display_name: name };
}

function selfHostedStart(url: string): string {
  return `/api/v1/auth/oauth/gitlab_selfhosted?redirect_after=%2Fsettings%2Fsecurity&error_redirect_after=%2Fsettings%2Fsecurity&instance_url=${encodeURIComponent(url)}`;
}

function connection(overrides: Partial<Connection> = {}): Connection {
  return {
    provider: 'github',
    provider_email: 'tester@example.com',
    instance_url: null,
    connected_at: '2026-09-01T10:00:00Z',
    sign_in: true,
    ...overrides,
  };
}

enableAutoUnmount(afterEach);

afterEach(() => {
  // 本人確認の関所は画面をまたいで一つなので、開いたまま次の試験へ持ち越さない
  useReauthGate().finish(false);
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  // 通知の印はタブに残るので、テスト間で持ち越さない
  window.sessionStorage.clear();
});

describe('AuthMethodsSection のパスワード', () => {
  it('設定済みならメールアドレスと変更ボタンを出す', async () => {
    stubFetch({ connections: [], providers: [] });
    mountSection(true);
    await flushPromises();

    expect(document.body.textContent).toContain('設定済み');
    expect(document.body.textContent).toContain('tester@example.com');
    expect(bodyButton('パスワードを変更')).toBeTruthy();
    expect(bodyButton('パスワードを設定')).toBeUndefined();
  });

  it('未設定なら OAuth のみである旨と設定ボタンを出す', async () => {
    stubFetch({ connections: [connection()], providers: [] });
    mountSection(false);
    await flushPromises();

    expect(document.body.textContent).toContain('未設定');
    expect(document.body.textContent).toContain('OAuth 連携のみでサインインしています');
    expect(bodyButton('パスワードを設定')).toBeTruthy();
  });

  it('初回設定では現在のパスワード欄を出さず、設定すると通知を出す', async () => {
    const { passwordBodies } = stubFetch({ connections: [connection()], providers: [] });
    const wrapper = mountSection(false);
    await flushPromises();

    clickBodyButton('パスワードを設定');
    await flushPromises();
    expect(document.body.querySelector('#password-current')).toBeNull();

    await wrapper.find('#password-next').setValue('NewPassword123');
    await wrapper.find('#password-confirm').setValue('NewPassword123');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(passwordBodies).toEqual([{ password: 'NewPassword123' }]);
    expect(document.body.textContent).toContain('パスワードを設定しました。');
  });

  it('確認が一致しなければ送信しない', async () => {
    const { passwordBodies } = stubFetch({ connections: [], providers: [] });
    const wrapper = mountSection(true);
    await flushPromises();

    clickBodyButton('パスワードを変更');
    await flushPromises();

    await wrapper.find('#password-current').setValue('OldPassword123');
    await wrapper.find('#password-next').setValue('NewPassword123');
    await wrapper.find('#password-confirm').setValue('NewPassword124');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(passwordBodies).toEqual([]);
    expect(document.body.textContent).toContain('パスワードが一致しません。');
  });

  it('現在のパスワードが違えばサーバーの拒否を伝える', async () => {
    stubFetch({
      connections: [],
      providers: [],
      passwordError: { status: 400, message: 'invalid-current-password' },
    });
    const wrapper = mountSection(true);
    await flushPromises();

    clickBodyButton('パスワードを変更');
    await flushPromises();

    await wrapper.find('#password-current').setValue('WrongPassword123');
    await wrapper.find('#password-next').setValue('NewPassword123');
    await wrapper.find('#password-confirm').setValue('NewPassword123');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(document.body.textContent).toContain('現在のパスワードが違います。');
  });

  /** 変更でセッションと PAT が失効するので、そのままの状態で留まらせない。 */
  it('変更に成功したらサインイン画面へフルページ遷移する', async () => {
    stubFetch({ connections: [], providers: [] });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();

    clickBodyButton('パスワードを変更');
    await flushPromises();

    await wrapper.find('#password-current').setValue('OldPassword123');
    await wrapper.find('#password-next').setValue('NewPassword123');
    await wrapper.find('#password-confirm').setValue('NewPassword123');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith('/signin');
  });
});

describe('AuthMethodsSection の OAuth 連携', () => {
  it('連携済みプロバイダーの内訳を出す', async () => {
    stubFetch({
      connections: [
        connection({
          provider: 'gitlab_selfhosted',
          provider_email: 'dev@example.com',
          instance_url: INSTANCE_URL,
        }),
      ],
      providers: [],
    });
    mountSection(true);
    await flushPromises();

    expect(document.body.textContent).toContain('GitLab (セルフホスト)');
    expect(document.body.textContent).toContain('dev@example.com');
    expect(document.body.textContent).toContain('接続日時');
    expect(document.body.textContent).toContain(INSTANCE_URL);
  });

  it('連携済みの instance は候補から外し、未連携の instance だけを表示名で出す', async () => {
    stubFetch({
      connections: [connection({ provider: 'gitlab_selfhosted', instance_url: INSTANCE_URL })],
      providers: [
        instance(INSTANCE_URL, '社内 GitLab'),
        instance(OTHER_INSTANCE_URL, '開発用 GitLab'),
      ],
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();

    expect(wrapper.find('input').exists()).toBe(false);
    const candidates = wrapper.text().split('追加できる連携')[1];
    expect(candidates).toContain('開発用 GitLab');
    expect(candidates).not.toContain('社内 GitLab');

    clickBodyButton('連携する');
    await flushPromises();
    expect(assignSpy).toHaveBeenCalledWith(selfHostedStart(OTHER_INSTANCE_URL));
  });

  // 重複の判定は backend も保存した文字列の完全一致。画面が origin まで正規化して
  // ホスト名の大小を同一視すると、backend では足せるインスタンスを止めてしまう
  it('保存した URL の綴りが違う連携は、別の入口として候補に残る', async () => {
    stubFetch({
      connections: [
        connection({ provider: 'gitlab_selfhosted', instance_url: 'https://GitLab.example.com' }),
      ],
      providers: [instance(INSTANCE_URL, '社内 GitLab')],
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();

    expect(wrapper.text().split('追加できる連携')[1]).toContain('社内 GitLab');
    clickBodyButton('連携する');
    await flushPromises();
    expect(assignSpy).toHaveBeenCalledWith(selfHostedStart(INSTANCE_URL));
  });

  it('連携済みの行は、一覧に在る instance なら表示名で出し、無ければプロバイダー名で出す', async () => {
    stubFetch({
      connections: [
        connection({ provider: 'gitlab_selfhosted', instance_url: INSTANCE_URL }),
        connection({ provider: 'forgejo', instance_url: 'https://old.example.com' }),
      ],
      providers: [
        instance(INSTANCE_URL, '社内 GitLab'),
        instance('https://code.example.com', 'Koyori Forgejo', 'forgejo'),
      ],
    });
    const wrapper = mountSection(true);
    await flushPromises();

    const linked = wrapper.text().split('追加できる連携')[0];
    expect(linked).toContain('社内 GitLab');
    expect(linked).not.toContain('GitLab (セルフホスト)');
    expect(linked).toContain('Forgejo');
    expect(linked).not.toContain('Koyori Forgejo');
  });

  it('未連携のプロバイダーだけ追加候補に出す', async () => {
    stubFetch({
      connections: [connection({ provider: 'github' })],
      providers: [provider('github'), provider('google')],
    });
    mountSection(true);
    await flushPromises();

    expect(document.body.textContent).toContain('追加できる連携');
    expect(document.body.textContent).toContain('Google');
  });

  it('確認してから解除し、instance_url を添えて送る', async () => {
    const { deleted } = stubFetch({
      connections: [
        connection({ provider: 'gitlab_selfhosted', instance_url: INSTANCE_URL }),
        connection({ provider: 'github' }),
      ],
      providers: [provider('gitlab_selfhosted'), provider('github')],
    });
    mountSection(true);
    await flushPromises();

    // 確認を挟むまでは何も送らない
    [...document.body.querySelectorAll('button')]
      .filter((b) => b.textContent?.trim() === '解除')[0]
      .click();
    await flushPromises();
    expect(deleted).toEqual([]);

    clickBodyButton('解除する');
    await flushPromises();

    expect(deleted).toEqual([
      `/api/v1/auth/oauth/connections/gitlab_selfhosted?instance_url=${encodeURIComponent(INSTANCE_URL)}`,
    ]);
    expect(document.body.textContent).toContain('GitLab (セルフホスト) の連携を解除しました。');
  });

  it('最後の認証方法はサーバーの拒否をそのまま伝える', async () => {
    stubFetch({
      connections: [connection({ provider: 'github' })],
      providers: [provider('github')],
      disconnectError: { status: 403, message: 'oauth-last-auth-method' },
    });
    mountSection(false);
    await flushPromises();

    clickBodyButton('解除');
    await flushPromises();
    clickBodyButton('解除する');
    await flushPromises();

    expect(document.body.textContent).toContain('これが最後の認証方法のため解除できません。');
  });

  it('認証方法が1つだけなら解除前に注意を出す', async () => {
    stubFetch({
      connections: [connection({ provider: 'github' })],
      providers: [provider('github')],
    });
    mountSection(false);
    await flushPromises();

    expect(document.body.textContent).toContain('これが最後の認証方法の可能性があります。');
  });

  // backend は OIDC の連携を `oidc:{issuer}` で保存する。開始用 slug の `oidc` で
  // 突き合わせると、連携済みでも候補に残り続ける
  it('OIDC は連携済みなら追加候補に出さない', async () => {
    stubFetch({
      connections: [connection({ provider: OIDC_CONNECTION })],
      providers: [provider('oidc', OIDC_CONNECTION)],
    });
    mountSection(true);
    await flushPromises();

    // issuer 付きの生の識別子ではなく表示名で出る
    expect(document.body.textContent).toContain('OIDC');
    expect(document.body.textContent).not.toContain('追加できる連携');
  });

  /** PR 承認用の GitHub 連携はサインインに使えないので、認証方法に数えない。 */
  it('PR 承認用の連携があっても、ログイン用の連携が 1 つなら注意を出す', async () => {
    stubFetch({
      connections: [
        connection({ provider: 'github' }),
        connection({ provider: 'github_app', provider_email: null, sign_in: false }),
      ],
      providers: [provider('github'), provider('github_app')],
    });
    mountSection(false);
    await flushPromises();

    expect(document.body.textContent).toContain('GitHub（PR 承認用）');
    // 注意はログイン用の連携の行にだけ出る（承認用の連携を解除してもサインインは困らない）
    expect(
      document.body.textContent?.split('これが最後の認証方法の可能性があります。').length,
    ).toBe(2);
  });

  it('Discord の連携は名前を出し、認証方法に数えず、紐づけの解除として確かめる', async () => {
    const { deleted } = stubFetch({
      connections: [
        connection({ provider: 'github' }),
        connection({
          provider: 'discord',
          provider_email: null,
          provider_login: 'nelly',
          sign_in: false,
        }),
      ],
      providers: [provider('github'), provider('discord')],
    });
    mountSection(false);
    await flushPromises();

    expect(document.body.textContent).toContain('nelly');
    // 注意はログイン用の GitHub の行にだけ出る
    expect(
      document.body.textContent?.split('これが最後の認証方法の可能性があります。').length,
    ).toBe(2);

    const unlinkButtons = [...document.body.querySelectorAll('button')].filter(
      (b) => b.textContent?.trim() === '解除',
    );
    unlinkButtons[1].click();
    await flushPromises();
    expect(document.body.textContent).toContain('Discord アカウントとの紐づけを解除します。');
    expect(document.body.textContent).not.toContain('Approve・変更要求しなくなります');

    clickBodyButton('解除する');
    await flushPromises();
    expect(deleted).toHaveLength(1);
    expect(deleted[0]).toContain('/auth/oauth/connections/discord');
  });

  /** 連携専用かは連携ごとの値で決める。プロバイダー一覧から引くと、設定が外れた後に数え直してしまう。 */
  it('GitHub App の設定が外れても、残った PR 承認用の連携を認証方法に数えない', async () => {
    stubFetch({
      connections: [
        connection({ provider: 'github' }),
        connection({ provider: 'github_app', provider_email: null, sign_in: false }),
      ],
      providers: [provider('github')],
    });
    mountSection(false);
    await flushPromises();

    expect(
      document.body.textContent?.split('これが最後の認証方法の可能性があります。').length,
    ).toBe(2);
  });

  /** パスキーも認証方法。数え落とすと最後でないのに注意が出る。 */
  it('パスキーがあれば最後の認証方法の注意を出さない', async () => {
    stubFetch({
      connections: [connection({ provider: 'github' })],
      providers: [provider('github')],
      passkeyCount: 1,
    });
    mountSection(false);
    await flushPromises();

    expect(document.body.textContent).not.toContain('これが最後の認証方法の可能性があります。');
  });
});

describe('AuthMethodsSection の成功通知', () => {
  /** 連携から戻った直後の URL を作る。history.state も載せて引き継ぎを見る。 */
  function enterWith(search: string, state: unknown = { vike: 'routed' }) {
    window.history.replaceState(state, '', `/settings/security${search}`);
  }

  /** 「連携する」を押した側が置く印。連携一覧で突き合わせる識別子まで含む。 */
  function markStarted(slug: string, connectionProvider = slug, instanceUrl = '') {
    window.sessionStorage.setItem(
      OAUTH_LINK_NOTICE,
      JSON.stringify({ provider: slug, connectionProvider, instanceUrl }),
    );
  }

  it('自分で始めた連携が一覧に入っていれば通知を出す', async () => {
    stubFetch({ connections: [connection()], providers: [] });
    markStarted('github');
    enterWith('');
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).toContain('GitHub を連携しました。');
  });

  // URL を開かせるだけで正規の成功通知を出せると、連携していない人に
  // 連携できたと思わせられる。通知の根拠は本人のタブに置いた印だけにする
  it('印が無ければ URL に linked を付けても通知を出さない', async () => {
    stubFetch({ connections: [connection()], providers: [] });
    enterWith('?linked=github');
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).not.toContain('を連携しました。');
  });

  // 承認の途中で失敗するとこの画面には戻らない。印だけを根拠にすると、
  // 次にここを開いた時点で連携できたことになってしまう
  it('印があっても一覧に入っていなければ通知を出さない', async () => {
    stubFetch({ connections: [], providers: [] });
    markStarted('github');
    enterWith('');
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).not.toContain('を連携しました。');
  });

  // 開始用 slug は `oidc` だが、連携一覧は `oidc:{issuer}` を返す。slug で突き合わせると
  // 連携できていても通知が出ない
  it('OIDC は issuer 付きの識別子で一覧と突き合わせる', async () => {
    stubFetch({ connections: [connection({ provider: OIDC_CONNECTION })], providers: [] });
    markStarted('oidc', OIDC_CONNECTION);
    enterWith('');
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).toContain('OIDC を連携しました。');
  });

  // インスタンス A を連携済みのまま B の承認を中断して開き直すと、B は連携していない。
  // プロバイダー名だけで突き合わせると A を見て成功と判定してしまう
  it('別のインスタンスが連携済みでも、開始した方が入るまで通知しない', async () => {
    stubFetch({
      connections: [connection({ provider: 'gitlab_selfhosted', instance_url: INSTANCE_URL })],
      providers: [],
    });
    markStarted('gitlab_selfhosted', 'gitlab_selfhosted', 'https://gitlab.internal.example.com');
    enterWith('');
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).not.toContain('を連携しました。');
  });

  it('開始したインスタンスが一覧に入っていれば通知を出す', async () => {
    stubFetch({
      connections: [connection({ provider: 'gitlab_selfhosted', instance_url: INSTANCE_URL })],
      providers: [],
    });
    // 末尾のスラッシュ違いは同じインスタンスとして扱う
    markStarted('gitlab_selfhosted', 'gitlab_selfhosted', `${INSTANCE_URL}/`);
    enterWith('');
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).toContain('GitLab (セルフホスト) を連携しました。');
  });

  it('印は一度きりで、開き直しても通知は出ない', async () => {
    stubFetch({ connections: [connection()], providers: [] });
    markStarted('github');
    enterWith('');
    mountSection();
    await flushPromises();

    const second = mountSection();
    await flushPromises();

    expect(second.text()).not.toContain('を連携しました。');
  });

  it('プロバイダー側の失敗は通知に変えない', async () => {
    stubFetch({ connections: [connection()], providers: [] });
    markStarted('github');
    enterWith('?oauth_error=access_denied');
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).not.toContain('を連携しました。');
    expect(wrapper.text()).toContain('外部プロバイダーでの連携に失敗しました。');
    expect(window.location.search).toBe('');
  });

  it('失敗の印を落とすときに history.state を捨てない', async () => {
    stubFetch({ connections: [connection()], providers: [] });
    enterWith('?oauth_error=access_denied', { vike: 'routed' });
    mountSection();
    await flushPromises();

    expect(window.history.state).toEqual({ vike: 'routed' });
  });
});

describe('AuthMethodsSection の本人確認', () => {
  /** 題と説明は Dialog の見出しにあるので、dialog 全体を見る。 */
  function dialog() {
    return document.body.querySelector('[data-testid="reauth-dialog"]')?.closest('dialog') ?? null;
  }
  function testid(id: string) {
    const el = document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
    if (!el) throw new Error(`${id} not found`);
    return el;
  }
  async function typeReauthPassword(value: string) {
    testid('reauth-method-password').click();
    await flushPromises();
    const input = document.body.querySelector<HTMLInputElement>('#reauth-password');
    if (!input) throw new Error('reauth password input not found');
    input.value = value;
    input.dispatchEvent(new Event('input'));
    await flushPromises();
  }
  const GOOGLE_LINK =
    '/api/v1/auth/oauth/google?redirect_after=%2Fsettings%2Fsecurity&error_redirect_after=%2Fsettings%2Fsecurity';

  it('印が無ければ連携の画面へ移らずに確かめさせ、確かめると押し直さずに移る', async () => {
    stubFetch({
      connections: [connection()],
      providers: [provider('google')],
      reauth: stale(),
      reauthPassword: 'Correct123!',
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    expect(assignSpy).not.toHaveBeenCalled();
    expect(dialog()?.textContent).toContain(
      'Google の連携を追加する前に、本人であることを確かめます。',
    );
    expect(dialog()?.textContent).toContain('5 分間');

    await typeReauthPassword('Correct123!');
    testid('reauth-password-submit').click();
    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith(GOOGLE_LINK);
  });

  it('パスワードが違えば欄の下に出し、移らない', async () => {
    stubFetch({
      connections: [connection()],
      providers: [provider('google')],
      reauth: stale(),
      reauthPassword: 'Correct123!',
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    await typeReauthPassword('Wrong123!');
    testid('reauth-password-submit').click();
    await flushPromises();

    expect(dialog()?.textContent).toContain('パスワードが違います。もう一度入力してください。');
    expect(assignSpy).not.toHaveBeenCalled();
  });

  it('取り消すと移らない', async () => {
    stubFetch({ connections: [connection()], providers: [provider('google')], reauth: stale() });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    const cancel = [...(dialog()?.querySelectorAll('button') ?? [])].find(
      (b) => b.textContent?.trim() === 'キャンセル',
    );
    cancel?.click();
    await flushPromises();

    expect(assignSpy).not.toHaveBeenCalled();
  });

  it('印があれば確かめさせずに移る', async () => {
    const { reauthQueries } = stubFetch({
      connections: [connection()],
      providers: [provider('google')],
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();

    expect(reauthQueries).toHaveLength(1);
    expect(assignSpy.mock.calls).toEqual([[GOOGLE_LINK]]);
  });

  it('切れる間際の印は無いものとして確かめさせる', async () => {
    stubFetch({
      connections: [connection()],
      providers: [provider('google')],
      reauth: { ...FRESH, remaining_secs: 5 },
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();

    expect(assignSpy).not.toHaveBeenCalled();
    expect(dialog()?.textContent).toContain('本人確認');
  });

  it('端末の時計が server より進んでいても遅れていても、残りの秒数で判じて移る', async () => {
    // server の時刻で 2 分後に切れる印。端末の時計だけをずらす
    const serverNow = new Date('2026-11-18T00:00:00Z').getTime();
    for (const skew of [10 * 60_000, 285_000, -10 * 60_000]) {
      vi.useFakeTimers({ toFake: ['Date'] });
      vi.setSystemTime(serverNow + skew);
      stubFetch({
        connections: [connection()],
        providers: [provider('google')],
        reauth: {
          ...FRESH,
          expires_at: new Date(serverNow + 120_000).toISOString(),
          remaining_secs: 120,
        },
      });
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      const wrapper = mountSection(true);
      await flushPromises();

      clickBodyButton('連携する');
      await flushPromises();

      expect(assignSpy, `skew ${skew}`).toHaveBeenCalledWith(GOOGLE_LINK);
      // Dialog は閉じていても <dialog> を描くので、開いておらぬことを見る
      expect(document.body.querySelector('dialog[open]'), `skew ${skew}`).toBeNull();
      wrapper.unmount();
      assignSpy.mockRestore();
      vi.useRealTimers();
    }
  });

  it('要否を問う通信が切れたら、移らずに知らせる', async () => {
    stubFetch({ connections: [connection()], providers: [provider('google')], reauth: 'offline' });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();

    expect(assignSpy).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('本人確認の状態を確かめられませんでした。');
  });

  it('Discord の連携は本人確認を問わずに移り、サインイン用の文言を出さない', async () => {
    const { reauthQueries } = stubFetch({
      connections: [connection()],
      providers: [provider('discord')],
      reauth: stale(),
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    expect(document.body.textContent).toContain('Discord アカウントを連携します');
    expect(document.body.textContent).not.toContain('Discord アカウントでサインイン');

    clickBodyButton('連携する');
    await flushPromises();

    expect(reauthQueries).toHaveLength(0);
    expect(assignSpy).toHaveBeenCalledWith(
      '/api/v1/auth/oauth/discord?redirect_after=%2Fsettings%2Fsecurity&error_redirect_after=%2Fsettings%2Fsecurity',
    );
  });

  it('GitHub App の連携は本人確認を問わずに移る', async () => {
    const { reauthQueries } = stubFetch({
      connections: [connection()],
      providers: [provider('github_app')],
      reauth: stale(),
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();

    expect(reauthQueries).toHaveLength(0);
    expect(assignSpy).toHaveBeenCalledTimes(1);
  });

  it('要否を問えなければ移らずに知らせる', async () => {
    stubFetch({
      connections: [connection()],
      providers: [provider('google')],
      reauth: { status: 500 },
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();

    expect(assignSpy).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('本人確認の状態を確かめられませんでした。');
  });

  it('連携で確かめに移る時は、続ける操作を印に置き、reauth を付けて移る', async () => {
    stubFetch({
      connections: [connection()],
      providers: [provider('google')],
      reauth: stale({
        password: false,
        oauth: [{ provider: 'github', connection_provider: 'github', instance_url: null }],
      }),
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(false);
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    testid('reauth-method-oauth').click();
    await flushPromises();
    expect(testid('reauth-oauth-note').textContent).toContain(
      'GitHub の画面へ移ります。確かめた後この画面へ戻り、Google の連携を追加する操作を続けます。',
    );
    testid('reauth-oauth-submit').click();
    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith(
      '/api/v1/auth/oauth/github?redirect_after=%2Fsettings%2Fsecurity&error_redirect_after=%2Fsettings%2Fsecurity&reauth=true',
    );
    expect(JSON.parse(window.sessionStorage.getItem(REAUTH_RESUME_NOTICE) ?? 'null')).toEqual({
      kind: 'link',
      provider: 'google',
      via: 'github',
      attempt: expect.any(String),
    });
  });

  it('連携で確かめて戻ると、押し直さずに元の連携へ移る', async () => {
    stubFetch({ connections: [connection()], providers: [provider('google')] });
    window.sessionStorage.setItem(
      REAUTH_RESUME_NOTICE,
      JSON.stringify({ kind: 'link', provider: 'google', via: 'github' }),
    );
    window.history.replaceState({}, '', '/settings/security');
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();

    expect(wrapper.text()).toContain('本人確認ができました。Google の連携へ進みます。');
    expect(assignSpy).toHaveBeenCalledWith(GOOGLE_LINK);
    // 印は一度きり
    expect(window.sessionStorage.getItem(REAUTH_RESUME_NOTICE)).toBeNull();
  });

  // 印は sessionStorage に在り、書き換えられる。送る URL は一覧の値だけにする
  it.each([
    {
      name: '印の instance が一覧に在れば、一覧の URL で開始する',
      marked: `${OTHER_INSTANCE_URL}/`,
      started: true,
    },
    {
      name: '印の instance が一覧に無ければ開始しない',
      marked: 'https://evil.example.com',
      started: false,
    },
    { name: '印に URL が無ければ開始しない', marked: undefined, started: false },
  ])('再認証の後の再開: $name', async ({ marked, started }) => {
    stubFetch({
      connections: [connection()],
      providers: [
        instance(INSTANCE_URL, '社内 GitLab'),
        instance(OTHER_INSTANCE_URL, '開発用 GitLab'),
      ],
    });
    window.sessionStorage.setItem(
      REAUTH_RESUME_NOTICE,
      JSON.stringify({
        kind: 'link',
        provider: 'gitlab_selfhosted',
        instanceUrl: marked,
        via: 'github',
      }),
    );
    window.history.replaceState({}, '', '/settings/security');
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    expect(assignSpy.mock.calls).toEqual(started ? [[selfHostedStart(OTHER_INSTANCE_URL)]] : []);
  });

  function markSelfHostedResume() {
    window.sessionStorage.setItem(
      REAUTH_RESUME_NOTICE,
      JSON.stringify({
        kind: 'link',
        provider: 'gitlab_selfhosted',
        instanceUrl: INSTANCE_URL,
        via: 'github',
      }),
    );
    window.history.replaceState({}, '', '/settings/security');
  }

  it('再認証の間に連携済みになっていれば、開始せずに連携済みと知らせる', async () => {
    stubFetch({
      connections: [
        connection(),
        connection({ provider: 'gitlab_selfhosted', instance_url: INSTANCE_URL }),
      ],
      providers: [
        instance(INSTANCE_URL, '社内 GitLab'),
        instance(OTHER_INSTANCE_URL, '開発用 GitLab'),
      ],
    });
    markSelfHostedResume();
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();

    expect(assignSpy).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('本人確認ができました。社内 GitLab は既に連携しています。');
    expect(wrapper.text()).not.toContain('連携へ進みます');
  });

  it('再認証の間に一覧から外れていれば、開始せずに連携できないと知らせる', async () => {
    stubFetch({
      connections: [connection()],
      providers: [instance(OTHER_INSTANCE_URL, '開発用 GitLab')],
    });
    markSelfHostedResume();
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();

    expect(assignSpy).not.toHaveBeenCalled();
    expect(wrapper.find('[role="alert"]').text()).toBe(
      'GitLab (セルフホスト) の連携先が見つかりませんでした。追加できる連携から選び直してください。',
    );
    expect(wrapper.text()).not.toContain('連携へ進みます');
  });

  it.each(['connections', 'providers'])(
    '再認証の後の再開は、%s が届くまで判定せず、届いてから開始する',
    async (late) => {
      stubFetch({
        connections: [connection()],
        providers: [instance(INSTANCE_URL, '社内 GitLab')],
      });
      const respond = globalThis.fetch;
      let release = () => {};
      const released = new Promise<void>((resolve) => {
        release = resolve;
      });
      vi.stubGlobal('fetch', async (req: Request) => {
        if (req.url.endsWith(`/v1/auth/oauth/${late}`)) await released;
        return respond(req);
      });
      markSelfHostedResume();
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      const wrapper = mountSection(true);
      await flushPromises();
      expect(assignSpy).not.toHaveBeenCalled();
      expect(wrapper.text()).not.toContain('本人確認ができました');

      release();
      await vi.waitFor(() =>
        expect(assignSpy.mock.calls).toEqual([[selfHostedStart(INSTANCE_URL)]]),
      );
      expect(wrapper.text()).toContain('本人確認ができました。社内 GitLab の連携へ進みます。');
    },
  );

  it.each(['connections', 'providers'])(
    '再認証の後に %s を取得できなければ、開始せずに知らせる',
    async (failing) => {
      stubFetch({
        connections: [connection()],
        providers: [instance(INSTANCE_URL, '社内 GitLab')],
      });
      const respond = globalThis.fetch;
      vi.stubGlobal('fetch', async (req: Request) =>
        req.url.endsWith(`/v1/auth/oauth/${failing}`)
          ? jsonResponse({ message: 'internal' }, 500)
          : respond(req),
      );
      markSelfHostedResume();
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      const wrapper = mountSection(true);
      await flushPromises();

      expect(assignSpy).not.toHaveBeenCalled();
      expect(wrapper.text()).toContain(
        '連携の状態を確かめられなかったため、連携を始めませんでした。時間をおいて再度お試しください。',
      );
    },
  );

  /** 該当する GET を、release を呼ぶまで返さない。 */
  function holdFetch(path: string) {
    const respond = globalThis.fetch;
    let release = () => {};
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.stubGlobal('fetch', async (req: Request) => {
      if (req.url.endsWith(path)) await released;
      return respond(req);
    });
    return () => release();
  }

  it.each([
    { name: '未連携なら 1 回だけ開始する', linked: false },
    { name: '連携済みなら開始しない', linked: true },
  ])('連携一覧を待つ間は候補を出さず、届いた後の再開は$name', async ({ linked }) => {
    stubFetch({
      connections: linked
        ? [connection({ provider: 'gitlab_selfhosted', instance_url: INSTANCE_URL })]
        : [connection()],
      providers: [instance(INSTANCE_URL, '社内 GitLab')],
    });
    const releaseReauth = holdFetch('/v1/auth/reauth');
    const releaseConnections = holdFetch('/v1/auth/oauth/connections');
    markSelfHostedResume();
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();
    expect(bodyButton('連携する')).toBeUndefined();

    releaseConnections();
    if (linked) {
      await vi.waitFor(() =>
        expect(wrapper.text()).toContain('社内 GitLab は既に連携しています。'),
      );
      expect(bodyButton('連携する')).toBeUndefined();
    } else {
      await vi.waitFor(() => expect(bodyButton('連携する')).toBeTruthy());
      expect(wrapper.text()).not.toContain('連携へ進みます');
    }
    releaseReauth();
    await flushPromises();
    await flushPromises();

    expect(assignSpy.mock.calls).toEqual(linked ? [] : [[selfHostedStart(INSTANCE_URL)]]);
  });

  it('連携一覧を取得できなければ、追加できる連携を出さない', async () => {
    stubFetch({ connections: [], providers: [provider('google')] });
    const respond = globalThis.fetch;
    vi.stubGlobal('fetch', async (req: Request) =>
      req.url.endsWith('/v1/auth/oauth/connections')
        ? jsonResponse({ message: 'internal' }, 500)
        : respond(req),
    );
    const wrapper = mountSection(true);
    await flushPromises();

    expect(wrapper.text()).toContain('連携済みのプロバイダーを取得できませんでした。');
    expect(bodyButton('連携する')).toBeUndefined();
  });

  it.each([
    { name: '手動の開始', resumed: false, search: '' },
    { name: '再開', resumed: true, search: '' },
    { name: '確かめられずに戻った後の再開', resumed: true, search: '?oauth_error=access_denied' },
  ])(
    '本人確認の間に連携一覧の取り直しに失敗すれば、移らずに知らせる: $name',
    async ({ resumed, search }) => {
      stubFetch({
        connections: [connection()],
        providers: [instance(INSTANCE_URL, '社内 GitLab')],
        reauth: stale(),
        reauthPassword: 'Correct123!',
      });
      const respond = globalThis.fetch;
      let failing = false;
      vi.stubGlobal('fetch', async (req: Request) =>
        failing && req.url.endsWith('/v1/auth/oauth/connections')
          ? jsonResponse({ message: 'internal' }, 500)
          : respond(req),
      );
      if (resumed) markSelfHostedResume();
      window.history.replaceState({}, '', `/settings/security${search}`);
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      const wrapper = mountSection(true, queryClient);
      await flushPromises();
      if (!resumed) clickBodyButton('連携する');
      await flushPromises();
      expect(dialog()?.hasAttribute('open')).toBe(true);

      failing = true;
      await queryClient.invalidateQueries();
      await flushPromises();
      await typeReauthPassword('Correct123!');
      testid('reauth-password-submit').click();
      await flushPromises();

      expect(assignSpy).not.toHaveBeenCalled();
      expect(wrapper.text()).toContain('連携の状態を確かめられなかったため');
      expect(wrapper.text()).not.toContain('連携へ進みます');
      expect(window.sessionStorage.getItem(OAUTH_LINK_NOTICE)).toBeNull();
    },
  );

  it('本人確認の間に連携済みになれば、確かめた後も開始せずに知らせる', async () => {
    const state: MockState = {
      connections: [connection()],
      providers: [provider('google')],
      reauth: stale(),
      reauthPassword: 'Correct123!',
    };
    stubFetch(state);
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const wrapper = mountSection(true, queryClient);
    await flushPromises();
    clickBodyButton('連携する');
    await flushPromises();

    // 別のタブで連携され、一覧が取り直された
    state.connections = [connection(), connection({ provider: 'google' })];
    await queryClient.invalidateQueries();
    await flushPromises();
    await typeReauthPassword('Correct123!');
    testid('reauth-password-submit').click();
    await flushPromises();

    expect(assignSpy).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('Google は既に連携しています。');
    expect(window.sessionStorage.getItem(OAUTH_LINK_NOTICE)).toBeNull();
  });

  it('再開の途中で本人確認の状態を取得できなければ、進む通知を出さず、押し直せる', async () => {
    const state: MockState = {
      connections: [connection()],
      providers: [instance(INSTANCE_URL, '社内 GitLab')],
      reauth: { status: 500 },
    };
    stubFetch(state);
    markSelfHostedResume();
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();

    expect(wrapper.text()).toContain('本人確認の状態を確かめられませんでした。');
    expect(wrapper.text()).not.toContain('連携へ進みます');
    expect(assignSpy).not.toHaveBeenCalled();

    state.reauth = FRESH;
    clickBodyButton('連携する');
    await flushPromises();
    expect(assignSpy.mock.calls).toEqual([[selfHostedStart(INSTANCE_URL)]]);
  });

  it('移るのを中断した後の押し直しに失敗すれば、前の進む通知を残さない', async () => {
    const state: MockState = {
      connections: [connection()],
      providers: [instance(INSTANCE_URL, '社内 GitLab')],
    };
    stubFetch(state);
    markSelfHostedResume();
    // 移動が起きず、画面がそのまま残る（読み込みの中止・ブラウザーの「戻る」）
    vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();
    expect(wrapper.text()).toContain('連携へ進みます');

    state.reauth = { status: 500 };
    clickBodyButton('連携する');
    await flushPromises();

    expect(wrapper.text()).toContain('本人確認の状態を確かめられませんでした。');
    expect(wrapper.text()).not.toContain('連携へ進みます');
  });

  it('再開で開いた本人確認を取り消せば、進む通知を出さず、押し直せる', async () => {
    const state: MockState = {
      connections: [connection()],
      providers: [instance(INSTANCE_URL, '社内 GitLab')],
      reauth: stale(),
    };
    stubFetch(state);
    markSelfHostedResume();
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();
    expect(dialog()?.hasAttribute('open')).toBe(true);
    useReauthGate().finish(false);
    await flushPromises();

    expect(wrapper.text()).not.toContain('連携へ進みます');
    expect(assignSpy).not.toHaveBeenCalled();

    state.reauth = FRESH;
    clickBodyButton('連携する');
    await flushPromises();
    expect(assignSpy.mock.calls).toEqual([[selfHostedStart(INSTANCE_URL)]]);
  });

  it('テナントの操作の印では、何も始めない', async () => {
    stubFetch({ connections: [connection()], providers: [provider('google')] });
    window.sessionStorage.setItem(
      REAUTH_RESUME_NOTICE,
      JSON.stringify({ kind: 'delete-tenant', tenantId: 'tenant-1', via: 'github' }),
    );
    window.history.replaceState({}, '', '/settings/security');
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();

    expect(wrapper.text()).not.toContain('本人確認ができました');
    expect(dialog()?.hasAttribute('open') ?? false).toBe(false);
    expect(assignSpy).not.toHaveBeenCalled();
    expect(window.sessionStorage.getItem(REAUTH_RESUME_NOTICE)).toBeNull();
  });

  it('印が無ければ、戻ったように見える URL でも続けない', async () => {
    stubFetch({ connections: [connection()], providers: [provider('google')] });
    window.history.replaceState({}, '', '/settings/security');
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection(true);
    await flushPromises();

    expect(assignSpy).not.toHaveBeenCalled();
  });

  it('連携で確かめられずに戻ると、本人確認を出し直して知らせる', async () => {
    stubFetch({
      connections: [connection()],
      providers: [provider('google')],
      reauth: stale({
        oauth: [{ provider: 'github', connection_provider: 'github', instance_url: null }],
      }),
    });
    window.sessionStorage.setItem(
      REAUTH_RESUME_NOTICE,
      JSON.stringify({ kind: 'link', provider: 'google', via: 'github' }),
    );
    window.history.replaceState({}, '', '/settings/security?oauth_error=1');
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const wrapper = mountSection(true);
    await flushPromises();

    expect(dialog()?.textContent).toContain(
      'GitHub で確かめられませんでした。連携しているアカウントで確かめるか、ほかの方法を選んでください。',
    );
    expect(wrapper.text()).not.toContain('外部プロバイダーでの連携に失敗しました。');
    expect(assignSpy).not.toHaveBeenCalled();
  });

  it('初回のパスワードは、欄を開く前に確かめさせ、確かめると欄が開く', async () => {
    stubFetch({
      connections: [connection()],
      providers: [],
      reauth: stale({ password: false, passkey: false, oauth: [] }),
    });
    mountSection(false);
    await flushPromises();

    clickBodyButton('パスワードを設定');
    await flushPromises();
    expect(document.body.querySelector('#password-next')).toBeNull();
    // 手段が無ければ、サインインし直す道だけを示す
    expect(dialog()?.textContent).toContain('使える方法がありません');
    expect(testid('reauth-sign-in-again')).toBeTruthy();
  });

  it('初回のパスワードを確かめた後は、押し直さずに欄が開く', async () => {
    stubFetch({
      connections: [connection()],
      providers: [],
      reauth: stale(),
      reauthPassword: 'Correct123!',
    });
    mountSection(false);
    await flushPromises();

    clickBodyButton('パスワードを設定');
    await flushPromises();
    await typeReauthPassword('Correct123!');
    testid('reauth-password-submit').click();
    await flushPromises();

    expect(document.body.querySelector('#password-next')).not.toBeNull();
  });

  it('連携で確かめて戻ると、初回のパスワードの欄を開く', async () => {
    stubFetch({ connections: [connection()], providers: [] });
    window.sessionStorage.setItem(
      REAUTH_RESUME_NOTICE,
      JSON.stringify({ kind: 'set-password', via: 'github' }),
    );
    window.history.replaceState({}, '', '/settings/security');
    const wrapper = mountSection(false);
    await flushPromises();

    expect(wrapper.text()).toContain('本人確認ができました。パスワードを設定してください。');
    expect(document.body.querySelector('#password-next')).not.toBeNull();
  });

  it('保存の前に期間が切れたら、確かめ直して打った字のまま撃ち直す', async () => {
    const { passwordBodies } = stubFetch({
      connections: [connection()],
      providers: [],
      passwordReauthRequired: 1,
      reauthPassword: 'Correct123!',
    });
    const wrapper = mountSection(false);
    await flushPromises();

    clickBodyButton('パスワードを設定');
    await flushPromises();
    await wrapper.find('#password-next').setValue('NewPassword123');
    await wrapper.find('#password-confirm').setValue('NewPassword123');
    await wrapper.find('form').trigger('submit');
    await flushPromises();
    // 撃った後に 403 を受け、本人確認を開いた
    expect(dialog()?.textContent).toContain('パスワードを設定する前に');

    await typeReauthPassword('Correct123!');
    testid('reauth-password-submit').click();
    await flushPromises();

    expect(passwordBodies).toEqual([
      { password: 'NewPassword123' },
      { password: 'NewPassword123' },
    ]);
    expect(document.body.textContent).toContain('パスワードを設定しました。');
  });
});
