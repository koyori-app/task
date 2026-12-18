import { describe, it, expect, afterEach, vi } from 'vitest';
import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import SignInForm from '../SignInForm.vue';
import { PASSWORD_CHANGED_NOTICE } from '@/lib/one-time-notice';

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

function stubLogin(status: number, body: unknown) {
  const fetchMock = vi.fn(async (req: Request | string) => {
    const url = typeof req === 'string' ? req : req.url;
    const pathname = new URL(url, 'http://localhost').pathname;
    if (pathname.endsWith('/v1/auth/login')) {
      return jsonResponse(body, status);
    }
    if (pathname.endsWith('/v1/auth/oauth/providers')) {
      return jsonResponse({ providers: [] });
    }
    return jsonResponse({ message: 'not-found' }, 404);
  });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

async function mountForm() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const wrapper = mount(SignInForm, {
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  });
  await flushPromises();
  return wrapper;
}

async function mountAndSubmit() {
  const wrapper = await mountForm();
  await wrapper.find('#email').setValue('test@example.com');
  await wrapper.find('#password').setValue('devpass123');
  await wrapper.find('form').trigger('submit');
  await flushPromises();
  return wrapper;
}

enableAutoUnmount(afterEach);

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  // 通知の印はタブに残るので、テスト間で持ち越さない
  window.sessionStorage.clear();
});

describe('SignInForm', () => {
  it('中身のない画像の面を出さない', async () => {
    stubLogin(200, {});
    const wrapper = await mountForm();

    expect(wrapper.find('img').exists()).toBe(false);
  });

  it('メール形式のエラーは、フォーカスを外さなくても入力を直した時点で消える', async () => {
    stubLogin(200, {});
    const wrapper = await mountForm();

    const email = wrapper.find('#email');
    await email.setValue('not-an-email');
    await email.trigger('blur');
    await flushPromises();
    expect(document.body.textContent).toContain('メールアドレスの形式が正しくありません');

    // blur せずに入力を直すだけでエラーが消える（onChange 検証が効いていること）
    await email.setValue('test@example.com');
    await flushPromises();
    expect(document.body.textContent).not.toContain('メールアドレスの形式が正しくありません');
  });

  it('入力途中（まだフォーカスを外していない）ではメール形式のエラーを出さない', async () => {
    stubLogin(200, {});
    const wrapper = await mountForm();

    await wrapper.find('#email').setValue('tes');
    await flushPromises();

    expect(document.body.textContent).not.toContain('メールアドレスの形式が正しくありません');
  });

  it('一度もフォーカスを外していない不正なメールでも、送信ボタンは押せて理由が表示される', async () => {
    const fetchMock = stubLogin(200, {});
    const wrapper = await mountForm();

    await wrapper.find('#password').setValue('devpass123');
    await wrapper.find('#email').setValue('tes');
    await flushPromises();

    // 入力途中でボタンを無効化しない（無効なボタンは押しても blur せず、行き止まりになる）
    expect(wrapper.find('button[type="submit"]').attributes('disabled')).toBeUndefined();

    // form に novalidate がないと、type="email" のネイティブ制約検証が submit を
    // 先に止めて handleSubmit が呼ばれず、下のエラーが出なくなる。
    // happy-dom は制約検証をしないので、この属性の検査が唯一の回帰ガードになる
    expect(wrapper.find('form').attributes('novalidate')).toBeDefined();

    await wrapper.find('button[type="submit"]').trigger('click');
    await flushPromises();

    expect(document.body.textContent).toContain('メールアドレスの形式が正しくありません');
    const loginCalls = fetchMock.mock.calls.filter(([req]) =>
      (typeof req === 'string' ? req : req.url).includes('/v1/auth/login'),
    );
    expect(loginCalls).toHaveLength(0);
  });

  it('パスワードのエラーを出した後に直せば、フォーカスを外さなくても 1 回目の送信が通る', async () => {
    const fetchMock = stubLogin(200, {});
    const wrapper = await mountForm();

    const password = wrapper.find('#password');
    await wrapper.find('#email').setValue('test@example.com');
    await password.setValue('pass');
    await password.trigger('blur');
    await flushPromises();
    expect(document.body.textContent).toContain('8文字以上で入力してください');

    // blur せずに直してそのまま送信（フィールド内で Enter を押した場合の経路）
    await password.setValue('devpass123');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    const loginCalls = fetchMock.mock.calls.filter(([req]) =>
      (typeof req === 'string' ? req : req.url).includes('/v1/auth/login'),
    );
    expect(loginCalls).toHaveLength(1);
    expect(document.body.textContent).not.toContain('8文字以上で入力してください');
  });

  it('email-not-verified の 403 ではメール未認証画面を表示する', async () => {
    stubLogin(403, { message: 'email-not-verified' });
    await mountAndSubmit();

    expect(document.body.textContent).toContain('メールアドレスを確認してください');
  });

  it('メール未認証以外の 403（CSRF 拒否など）では未認証画面を出さずエラーを表示する', async () => {
    stubLogin(403, { message: 'forbidden' });
    await mountAndSubmit();

    expect(document.body.textContent).not.toContain('メールアドレスを確認してください');
    expect(document.body.textContent).toContain(
      'メールアドレスまたはパスワードが正しくありません。',
    );
  });

  it('429 では試行回数の上限を伝え、パスワードの誤りとは言わない', async () => {
    stubLogin(429, { message: 'too-many-requests' });
    await mountAndSubmit();

    expect(document.body.textContent).toContain('試行回数が上限に達しました。');
    expect(document.body.textContent).not.toContain(
      'メールアドレスまたはパスワードが正しくありません。',
    );
  });

  it('401 ではエラーメッセージを表示する', async () => {
    stubLogin(401, { message: 'invalid-credentials' });
    await mountAndSubmit();

    expect(document.body.textContent).toContain(
      'メールアドレスまたはパスワードが正しくありません。',
    );
  });
});

describe('SignInForm のパスワード変更の案内', () => {
  const NOTICE = 'すべてのセッションとパーソナルアクセストークンが失効したため';

  it('設定画面が置いた印があるときだけ出す', async () => {
    stubLogin(200, {});
    window.sessionStorage.setItem(PASSWORD_CHANGED_NOTICE, '1');
    const wrapper = await mountForm();

    expect(wrapper.text()).toContain(NOTICE);
  });

  // URL を開かせるだけでこの案内を出せると、変えていない人にパスワードが変わったと
  // 思わせられる。根拠は本人のタブに置いた印だけにする
  it('印が無ければ URL に印を付けても出さない', async () => {
    stubLogin(200, {});
    window.history.replaceState(null, '', '/signin?password_changed=1');
    const wrapper = await mountForm();

    expect(wrapper.text()).not.toContain(NOTICE);
  });

  it('印は一度きりで、開き直しても出ない', async () => {
    stubLogin(200, {});
    window.sessionStorage.setItem(PASSWORD_CHANGED_NOTICE, '1');
    await mountForm();

    const second = await mountForm();

    expect(second.text()).not.toContain(NOTICE);
  });

  describe('redirect_after', () => {
    afterEach(() => window.history.replaceState({}, '', '/'));

    it('メール未認証の案内からサインインへ戻るリンクも redirect_after を持ち越す', async () => {
      window.history.replaceState(
        {},
        '',
        '/signin?redirect_after=%2Finvitations%2Faccept%3Ftoken%3Dabc',
      );
      stubLogin(403, { message: 'email-not-verified' });
      const wrapper = await mountAndSubmit();
      const back = wrapper.findAll('a').find((a) => a.text().includes('サインインページへ戻る'));
      expect(back!.attributes('href')).toBe(
        '/signin?redirect_after=%2Finvitations%2Faccept%3Ftoken%3Dabc',
      );
    });

    it('パスワードでサインインすると redirect_after へ戻る', async () => {
      window.history.replaceState(
        {},
        '',
        '/signin?redirect_after=%2Ft%2Fx%2Ftasks%2FP-1%3Ffoo%3D1',
      );
      stubLogin(200, {});
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      await mountAndSubmit();
      expect(assignSpy).toHaveBeenCalledWith('/t/x/tasks/P-1?foo=1');
    });

    it('OAuth の redirect_after にも同じ値が渡る', async () => {
      window.history.replaceState(
        {},
        '',
        '/signin?redirect_after=%2Finvitations%2Faccept%3Ftoken%3Dabc',
      );
      vi.stubGlobal(
        'fetch',
        vi.fn(async (req: Request | string) => {
          const url = typeof req === 'string' ? req : req.url;
          if (new URL(url, 'http://localhost').pathname.endsWith('/v1/auth/oauth/providers')) {
            return jsonResponse({
              providers: [{ provider: 'github', requires_instance_url: false, sign_in: true }],
            });
          }
          return jsonResponse({ message: 'not-found' }, 404);
        }),
      );
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      await mountForm();
      await flushPromises();
      const button = [...document.body.querySelectorAll('button')].find((b) =>
        b.textContent?.includes('GitHub'),
      );
      button!.click();
      await flushPromises();
      const url = new URL(String(assignSpy.mock.calls[0]![0]), 'http://localhost');
      expect(url.searchParams.get('redirect_after')).toBe('/invitations/accept?token=abc');
    });

    it('OAuth 開始に渡す戻り先は backend が拒否する形（@ : ..）を含まず / になる', async () => {
      window.history.replaceState(
        {},
        '',
        `/signin?redirect_after=${encodeURIComponent('/acme/projects/APP/tasks?q=alice@example.com')}`,
      );
      vi.stubGlobal(
        'fetch',
        vi.fn(async (req: Request | string) => {
          const url = typeof req === 'string' ? req : req.url;
          if (new URL(url, 'http://localhost').pathname.endsWith('/v1/auth/oauth/providers')) {
            return jsonResponse({
              providers: [{ provider: 'github', requires_instance_url: false, sign_in: true }],
            });
          }
          return jsonResponse({ message: 'not-found' }, 404);
        }),
      );
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      await mountForm();
      await flushPromises();
      [...document.body.querySelectorAll('button')]
        .find((b) => b.textContent?.includes('GitHub'))!
        .click();
      await flushPromises();
      const url = new URL(String(assignSpy.mock.calls[0]![0]), 'http://localhost');
      expect(url.searchParams.get('redirect_after')).toBe('/');
      expect(url.searchParams.get('error_redirect_after')).toBe('/signin');
    });

    it('ログイン中に開くと、サインインさせずに redirect_after へ進む', async () => {
      window.history.replaceState(
        {},
        '',
        '/signin?redirect_after=%2Facme%2Fprojects%2FAPP%2Freviews%2F10',
      );
      vi.stubGlobal(
        'fetch',
        vi.fn(async (req: Request | string) => {
          const url = typeof req === 'string' ? req : req.url;
          const pathname = new URL(url, 'http://localhost').pathname;
          if (pathname.endsWith('/v1/auth/me')) {
            return jsonResponse({ id: 'u1', username: 'alice', email: 'alice@example.com' });
          }
          if (pathname.endsWith('/v1/auth/oauth/providers')) {
            return jsonResponse({ providers: [] });
          }
          return jsonResponse({ message: 'not-found' }, 404);
        }),
      );
      const replaceSpy = vi.spyOn(window.location, 'replace').mockImplementation(() => {});
      await mountForm();

      expect(replaceSpy).toHaveBeenCalledWith('/acme/projects/APP/reviews/10');
    });

    it('未ログインなら開いてもどこへも進まない', async () => {
      window.history.replaceState({}, '', '/signin?redirect_after=%2Ft%2Fx');
      stubLogin(200, {});
      const replaceSpy = vi.spyOn(window.location, 'replace').mockImplementation(() => {});
      await mountForm();

      expect(replaceSpy).not.toHaveBeenCalled();
    });

    it('外部 URL は / にする', async () => {
      window.history.replaceState({}, '', '/signin?redirect_after=https%3A%2F%2Fevil.example');
      stubLogin(200, {});
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      await mountAndSubmit();
      expect(assignSpy).toHaveBeenCalledWith('/');
    });
  });
});

describe('SignInForm 2FA', () => {
  it.each([
    ['requires_2fa', { requires_2fa: true, requires_2fa_setup: false }],
    ['requires_2fa_setup', { requires_2fa: false, requires_2fa_setup: true }],
  ])('%s を受けたらログアウトせず /auth/2fa へ進む', async (_name, body) => {
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const fetchMock = stubLogin(200, body);

    await mountAndSubmit();

    expect(assignSpy).toHaveBeenCalledWith('/auth/2fa');
    const urls = fetchMock.mock.calls.map(([req]) => (typeof req === 'string' ? req : req.url));
    expect(urls.some((u) => u.includes('/v1/auth/logout'))).toBe(false);
    expect(document.body.textContent).not.toContain('サポートされていません');
  });

  it('2FA が要らない 200（両方 false）は通常どおり / へ進む', async () => {
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    stubLogin(200, { requires_2fa: false, requires_2fa_setup: false });

    await mountAndSubmit();

    expect(assignSpy).toHaveBeenCalledWith('/');
  });
});
