import { describe, it, expect, afterEach, vi } from 'vitest';
import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import OAuthButtons from '../OAuthButtons.vue';

type Provider = {
  provider: string;
  instance_url?: string | null;
  display_name?: string | null;
  sign_in: boolean;
};

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

function stubProviders(providers: Provider[], options: { signedIn?: boolean } = {}) {
  const fetchMock = vi.fn(async (req: Request | string) => {
    const url = typeof req === 'string' ? req : req.url;
    const pathname = new URL(url, 'http://localhost').pathname;
    if (pathname.endsWith('/v1/auth/oauth/providers')) {
      return jsonResponse({ providers });
    }
    if (pathname.endsWith('/v1/auth/me')) {
      return options.signedIn
        ? jsonResponse({ id: 'u1', username: 'alice', email: 'alice@example.com' })
        : jsonResponse({ message: 'unauthorized' }, 401);
    }
    return jsonResponse({ message: 'not-found' }, 404);
  });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

function mountButtons(props: Record<string, unknown> = {}) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return mount(OAuthButtons, {
    props,
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  });
}

function bodyButton(label: string) {
  return [...document.body.querySelectorAll('button')].find((b) => b.textContent?.trim() === label);
}

enableAutoUnmount(afterEach);

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('OAuthButtons', () => {
  it('有効なプロバイダーごとにボタンを描画する', async () => {
    stubProviders([
      { provider: 'github', sign_in: true },
      { provider: 'gitlab', sign_in: true },
    ]);
    mountButtons();
    await flushPromises();

    expect(bodyButton('GitHub で続ける')).toBeTruthy();
    expect(bodyButton('GitLab で続ける')).toBeTruthy();
    // アイコンは全てのプロバイダーに出す
    expect(bodyButton('GitHub で続ける')!.querySelector('svg')).toBeTruthy();
  });

  it('サインインに使えない連携専用のプロバイダー（PR 承認用の GitHub と Discord）は出さない', async () => {
    stubProviders([
      { provider: 'github', sign_in: true },
      { provider: 'github_app', sign_in: false },
      { provider: 'discord', sign_in: false },
    ]);
    mountButtons();
    await flushPromises();

    expect(bodyButton('GitHub で続ける')).toBeTruthy();
    expect(bodyButton('GitHub（PR 承認用） で続ける')).toBeUndefined();
    expect(document.body.textContent).not.toContain('PR 承認用');
    expect(document.body.textContent).not.toContain('Discord');
  });

  it('連携専用のプロバイダーしか無ければ区切りも描画しない', async () => {
    stubProviders([{ provider: 'github_app', sign_in: false }]);
    mountButtons();
    await flushPromises();

    expect(document.body.textContent).not.toContain('または');
  });

  it('プロバイダーが無ければ区切りもボタンも描画しない', async () => {
    stubProviders([]);
    mountButtons();
    await flushPromises();

    expect(document.body.textContent).not.toContain('または');
    expect(bodyButton('GitHub で続ける')).toBeUndefined();
  });

  it('gitlab.com ボタンで OAuth 開始 URL へフルページ遷移する', async () => {
    stubProviders([{ provider: 'gitlab', sign_in: true }]);
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountButtons();
    await flushPromises();

    bodyButton('GitLab で続ける')!.click();
    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith(
      '/api/v1/auth/oauth/gitlab?redirect_after=%2F&error_redirect_after=%2F',
    );
  });

  it('別のタブで既にログインしていれば、OAuth を始めずに戻り先へ進む', async () => {
    stubProviders([{ provider: 'github', sign_in: true }], {
      signedIn: true,
    });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const replaceSpy = vi.spyOn(window.location, 'replace').mockImplementation(() => {});
    mountButtons({ redirectAfter: '/acme/projects/APP/reviews/10' });
    await flushPromises();

    bodyButton('GitHub で続ける')!.click();
    await flushPromises();

    expect(replaceSpy).toHaveBeenCalledWith('/acme/projects/APP/reviews/10');
    expect(assignSpy).not.toHaveBeenCalled();
  });

  it('redirect-after prop を遷移 URL に反映する', async () => {
    stubProviders([{ provider: 'github', sign_in: true }]);
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountButtons({ redirectAfter: '/dashboard' });
    await flushPromises();

    bodyButton('GitHub で続ける')!.click();
    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith(
      '/api/v1/auth/oauth/github?redirect_after=%2Fdashboard&error_redirect_after=%2F',
    );
  });

  it('error-redirect-after prop を遷移 URL に反映する', async () => {
    stubProviders([{ provider: 'gitlab', sign_in: true }]);
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountButtons({ errorRedirectAfter: '/signin' });
    await flushPromises();

    bodyButton('GitLab で続ける')!.click();
    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith(
      '/api/v1/auth/oauth/gitlab?redirect_after=%2F&error_redirect_after=%2Fsignin',
    );
  });

  const SELF_HOSTED: Provider[] = [
    {
      provider: 'gitlab_selfhosted',
      instance_url: 'https://gitlab.example.com',
      display_name: '社内 GitLab',
      sign_in: true,
    },
    {
      provider: 'gitlab_selfhosted',
      instance_url: 'https://gitlab.example.org',
      display_name: 'gitlab.example.org',
      sign_in: true,
    },
    {
      provider: 'forgejo',
      instance_url: 'https://example.org/git',
      display_name: 'Koyori Forgejo',
      sign_in: true,
    },
  ];

  it('self-hosted は URL の入力欄を出さず、instance ごとのボタンを表示名で出す', async () => {
    stubProviders(SELF_HOSTED);
    const wrapper = mountButtons();
    await flushPromises();

    expect(wrapper.find('input').exists()).toBe(false);
    expect(wrapper.findAll('button').map((b) => b.text())).toEqual([
      '社内 GitLab で続ける',
      'gitlab.example.org で続ける',
      'Koyori Forgejo で続ける',
    ]);
  });

  it('ボタンを押すと、その instance の URL を付けて開始する', async () => {
    stubProviders(SELF_HOSTED);
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountButtons();
    await flushPromises();

    bodyButton('gitlab.example.org で続ける')!.click();
    await flushPromises();
    await flushPromises();

    expect(assignSpy).toHaveBeenCalledWith(
      '/api/v1/auth/oauth/gitlab_selfhosted?redirect_after=%2F&error_redirect_after=%2F&instance_url=https%3A%2F%2Fgitlab.example.org',
    );
  });
});
