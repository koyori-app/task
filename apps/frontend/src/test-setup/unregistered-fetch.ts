/**
 * unit の試験で、偽の fetch に登録されていない通信を試験の失敗にする（TASK-690）。
 *
 * 試験は通信を `vi.stubGlobal('fetch', …)` で差し替えて組む。差し替え忘れや、差し替えの中で
 * 元の fetch へ素通しした通信は、happy-dom の本物の fetch で既定の origin（127.0.0.1:3000）へ出て、
 * `ECONNREFUSED` や `socket hang up` を log に残すだけで試験は通っていた。どの試験の通信かが log の
 * 混ざった出力から読めず、本物の通信の待ちが負荷の下での落ちの種にもなる。
 *
 * ここで元の fetch を、呼ばれたら記録して断る fetch に替える。`vi.stubGlobal` はこれを元の値として
 * 覚え、`vi.unstubAllGlobals` でもこれに戻る。記録が残った試験は後片付けで落とし、通信の中身を出す。
 *
 * 替えるのは happy-dom の試験（画面の部品）だけ。`@vitest-environment node` の試験（server/**）には、
 * 自分で立てた偽の backend へ本物の fetch を出して確かめるものがある（api-proxy.test.ts）。
 */
import { afterEach, beforeEach } from 'vitest';

const unregistered: string[] = [];

function describeRequest(input: RequestInfo | URL, init?: RequestInit): string {
  if (typeof input === 'string' || input instanceof URL) {
    return `${init?.method ?? 'GET'} ${String(input)}`;
  }
  return `${init?.method ?? input.method} ${input.url}`;
}

if (typeof window !== 'undefined') {
  globalThis.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = describeRequest(input, init);
    unregistered.push(request);
    throw new TypeError(`未登録の通信（偽の fetch に登録していない）: ${request}`);
  };

  beforeEach(() => {
    unregistered.length = 0;
  });

  afterEach(() => {
    if (unregistered.length === 0) return;
    const requests = unregistered.splice(0);
    throw new Error(
      `偽の fetch に登録していない通信が ${requests.length} 件あった。試験の fetch の差し替えに足す:\n` +
        requests.map((r) => `  ${r}`).join('\n'),
    );
  });
}
