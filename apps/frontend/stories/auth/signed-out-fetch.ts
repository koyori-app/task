/**
 * サインイン・サインアップの画面を、ログインしていない利用者として開くための fetch の差し替え。
 *
 * 画面は開いた時に二つの要求を出す。ログイン済みかの確かめ（`GET /v1/auth/me`）と、OAuth の釦の
 * 一覧（`GET /v1/auth/oauth/providers`）。これまで物語はこの二つを差し替えず、試験では vite の proxy
 * 経由で居ない backend へ出ていた（TASK-729）。`/me` は未ログインの 401 で答える。OAuth の一覧は
 * 失敗（404）で答え、釦を出さない。CI の VRT が撮る静的な Storybook でも `/api/…` は 404 なので、
 * 撮られる見え方はこれまでと変わらない。ほかの要求は元の fetch（未登録の通信を断る守り）へ渡す。
 */
export function signedOutFetch() {
  const original = globalThis.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const raw = input instanceof Request ? input.url : String(input);
    const method = (
      init?.method ?? (input instanceof Request ? input.method : 'GET')
    ).toUpperCase();
    const { pathname } = new URL(raw, location.href);
    if (method === 'GET' && pathname.endsWith('/v1/auth/me')) {
      return new Response(JSON.stringify({ message: 'Unauthorized' }), {
        status: 401,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    if (method === 'GET' && pathname.endsWith('/v1/auth/oauth/providers')) {
      return new Response(JSON.stringify({ message: 'not found' }), { status: 404 });
    }
    return original(input, init);
  }) as typeof fetch;
  return () => {
    globalThis.fetch = original;
  };
}
