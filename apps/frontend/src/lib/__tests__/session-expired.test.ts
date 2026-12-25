import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import createFetchClient from 'openapi-fetch';
import type { paths } from '@/generated/api';
import {
  cancelSessionExpiredRedirect,
  holdSessionRedirect,
  isSessionRejected,
  meRetry,
  publicViewActive,
  redirectToSignIn,
  sessionExpired,
  sessionExpiredMiddleware,
  sessionRedirectHeld,
  sessionRedirectOnHold,
  sessionRestored,
  SESSION_EXPIRED_REDIRECT_DELAY_MS,
} from '../api-vue-query';

function clientReturning(status: number, message: string) {
  const client = createFetchClient<paths>({
    baseUrl: 'http://test.local/api',
    fetch: async () =>
      new Response(JSON.stringify({ message }), {
        status,
        headers: { 'Content-Type': 'application/json' },
      }),
  });
  client.use(sessionExpiredMiddleware);
  return client;
}

describe('sessionExpiredMiddleware', () => {
  let assignSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    vi.useFakeTimers();
    sessionRestored();
    publicViewActive.value = false;
    assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
  });

  afterEach(() => {
    sessionRestored();
    vi.useRealTimers();
    assignSpy.mockRestore();
    window.history.replaceState(null, '', '/');
  });

  it('shows the notice, then sends the user to /signin on an in-session 401', async () => {
    await clientReturning(401, 'unauthorized').GET('/v1/tenants');
    expect(sessionExpired.value).toBe(true);
    expect(assignSpy).not.toHaveBeenCalled();
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS);
    expect(assignSpy).toHaveBeenCalledWith('/signin');
  });

  it('未保存を持つ画面が止めている間は移動せず、止めなくなった次の見直しで移動する', async () => {
    let held = true;
    const release = holdSessionRedirect(() => held);
    await clientReturning(401, 'unauthorized').GET('/v1/tenants');
    expect(sessionRedirectOnHold.value).toBe(true);
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS * 5);
    expect(assignSpy).not.toHaveBeenCalled();
    expect(sessionExpired.value).toBe(true);
    expect(sessionRedirectOnHold.value).toBe(true);

    held = false;
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS);
    expect(sessionRedirectOnHold.value).toBe(false);
    expect(assignSpy).toHaveBeenCalledExactlyOnceWith('/signin');
    release();
  });

  it('予約が既にあれば、行き先だけを後の呼び出しのものに替える', async () => {
    let held = true;
    const release = holdSessionRedirect(() => held);
    await clientReturning(401, 'unauthorized').GET('/v1/tenants');
    // /me が半認証（403）と分かった後の useAuthSession の予約
    redirectToSignIn(() => '/auth/2fa', 0);
    held = false;
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS);
    expect(assignSpy).toHaveBeenCalledExactlyOnceWith('/auth/2fa');
    release();
  });

  it('止めている間にセッションが戻ったら、表示を戻して移動しない。次の 401 でまた予約できる', async () => {
    const release = holdSessionRedirect(() => true);
    await clientReturning(401, 'unauthorized').GET('/v1/tenants');
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS);

    sessionRestored();
    expect(sessionExpired.value).toBe(false);
    expect(sessionRedirectOnHold.value).toBe(false);
    release();
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS * 5);
    expect(assignSpy).not.toHaveBeenCalled();

    await clientReturning(401, 'unauthorized').GET('/v1/tenants');
    expect(sessionExpired.value).toBe(true);
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS);
    expect(assignSpy).toHaveBeenCalledExactlyOnceWith('/signin');
  });

  it('外した後は止めない', async () => {
    const release = holdSessionRedirect(() => true);
    expect(sessionRedirectHeld()).toBe(true);
    release();
    expect(sessionRedirectHeld()).toBe(false);
    await clientReturning(401, 'unauthorized').GET('/v1/tenants');
    expect(sessionRedirectOnHold.value).toBe(false);
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS);
    expect(assignSpy).toHaveBeenCalledWith('/signin');
  });

  it('401 が 2 回続いても、移動は 1 回', async () => {
    const client = clientReturning(401, 'unauthorized');
    await client.GET('/v1/tenants');
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS / 2);
    await client.GET('/v1/tenants');
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS * 5);
    expect(assignSpy).toHaveBeenCalledTimes(1);
  });

  it('cancels the pending redirect and notice when the public page takes over', async () => {
    await clientReturning(401, 'unauthorized').GET('/v1/tenants');
    expect(sessionExpired.value).toBe(true);
    cancelSessionExpiredRedirect();
    expect(sessionExpired.value).toBe(false);
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS);
    expect(assignSpy).not.toHaveBeenCalled();
  });

  it('does not reschedule a redirect for a 401 that arrives after switching to the public page', async () => {
    let resolveResponse!: (response: Response) => void;
    const client = createFetchClient<paths>({
      baseUrl: 'http://test.local/api',
      fetch: () =>
        new Promise<Response>((resolve) => {
          resolveResponse = resolve;
        }),
    });
    client.use(sessionExpiredMiddleware);
    const pending = client.GET('/v1/tenants');
    publicViewActive.value = true;
    cancelSessionExpiredRedirect();
    resolveResponse(
      new Response(JSON.stringify({ message: 'unauthorized' }), {
        status: 401,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
    await pending;
    expect(sessionExpired.value).toBe(false);
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS);
    expect(assignSpy).not.toHaveBeenCalled();
  });

  it.each(['invalid-credentials', 'invalid-2fa-code'])('ignores sign-in failure %s', async (m) => {
    await clientReturning(401, m).GET('/v1/tenants');
    expect(sessionExpired.value).toBe(false);
  });

  it('ignores non-401 responses', async () => {
    await clientReturning(500, 'unauthorized').GET('/v1/tenants');
    expect(sessionExpired.value).toBe(false);
  });

  it('leaves /v1/auth/me to useAuthSession', async () => {
    await clientReturning(401, 'unauthorized').GET('/v1/auth/me');
    expect(sessionExpired.value).toBe(false);
  });

  // 2FA 画面は 401 を自分で「セッション切れ」として見せる。2 秒後に /signin へ飛ばさない
  it('leaves a 401 on /auth/2fa to the page', async () => {
    window.history.replaceState(null, '', '/auth/2fa');

    await clientReturning(401, 'unauthorized').GET('/v1/tenants');
    vi.advanceTimersByTime(SESSION_EXPIRED_REDIRECT_DELAY_MS);

    expect(sessionExpired.value).toBe(false);
    expect(assignSpy).not.toHaveBeenCalled();
  });
});

describe('meRetry', () => {
  it('retries 5xx and network errors twice, never 401 or 403', () => {
    expect(meRetry(0, { response: { status: 500 } })).toBe(true);
    expect(meRetry(1, new TypeError('Failed to fetch'))).toBe(true);
    expect(meRetry(2, { response: { status: 500 } })).toBe(false);
    expect(meRetry(0, { response: { status: 401 } })).toBe(false);
    expect(meRetry(0, { response: { status: 403 } })).toBe(false);
  });
});

describe('isSessionRejected', () => {
  it.each([
    [{ response: { status: 401 } }, true],
    [{ response: { status: 403 } }, true],
    [{ response: { status: 429 } }, false],
    [{ response: { status: 502 } }, false],
    [new TypeError('Load failed'), false],
    [null, false],
  ])('%o -> %s', (error, expected) => {
    expect(isSessionRejected(error)).toBe(expected);
  });
});
