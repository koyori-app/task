import { vi } from 'vitest';

/** 元の fetch（`unregistered-fetch.ts` が置いた、未登録の通信を断る fetch） */
const unregistered = globalThis.fetch;

/**
 * 名指しの口だけを、通信の失敗（`TypeError`）で答える fetch に差し替える。他の口は未登録として断る。
 *
 * 試験が見ない口（描画の口・似たタスクの検索・ログイン中の利用者など）を、これまでと同じ「通信が
 * 失敗した」形で答えて、部品を失敗の表示に倒す。これまでは本物の fetch が 127.0.0.1:3000 へ出て
 * 断られていた（TASK-690）。応答の中身を見る試験は、この上から自分の fetch を差し替える。
 *
 * 何も返さない。`beforeEach` に返した関数は後片付けとして呼ばれるので、差し替えた fetch を返すと
 * 引数なしで呼ばれてしまう。
 */
export function failEndpoints(...pathnames: (string | RegExp)[]): void {
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const raw = input instanceof Request ? input.url : String(input);
    const { pathname } = new URL(raw, 'http://localhost:3000');
    if (pathnames.some((p) => (typeof p === 'string' ? pathname === p : p.test(pathname)))) {
      throw new TypeError(`Failed to fetch（試験で失敗に倒した口）: ${pathname}`);
    }
    return unregistered(input, init);
  });
  vi.stubGlobal('fetch', fetchMock);
}
