/**
 * Storybook の物語で、偽の応答に登録していない backend への通信を物語の失敗にする（TASK-729）。
 *
 * 物語は通信を `globalThis.fetch` の差し替えで組む。差し替え忘れや、差し替えの中で元の fetch へ
 * 素通しした `/api/…` の要求は、vite の proxy（`/api` → localhost:3400）へ出て、試験では backend が
 * 居ないので `ECONNREFUSED 127.0.0.1:3400` を log に残すだけで通っていた。どの物語の通信かが log から
 * 読めず、本物の通信の待ちが負荷の下での落ちの種にもなる。単体試験の
 * `src/test-setup/unregistered-fetch.ts` と同じ考えで、元の fetch を、同じ origin の `/api/` への
 * 要求を記録して断る fetch に替える。物語の差し替えはこれを元の値として掴むので、素通しもここで止まる。
 * 記録が残った物語は `afterEach`（play の後の確かめ）で落とす。
 *
 * `/api/` の下でも `staticDirs`（`.storybook/static`）が配る固定の file（外部リンクの favicon・
 * Drive の見本の本文）は backend へ出ないので通す。
 *
 * もう一つ、KFM の描画（starry-night）はブラウザでは onig.wasm を `https://esm.sh/…` から fetch する。
 * 試験が外の網に頼らぬよう、同じ版の写し（`main.ts` の `staticDirs` が配る）へ回す。
 */

/** `.storybook/static` が配る、`/api/` の下の固定の file */
const STATIC_API_PREFIXES = ['/api/v1/favicons/', '/api/v1/drive/files/'];

/** starry-night（`lib/get-oniguruma.default.js`）が既定で取りに行く WASM と、その手元の写し */
const ONIG_WASM_REMOTE = 'https://esm.sh/vscode-oniguruma@2/release/onig.wasm';
export const ONIG_WASM_LOCAL = '/vendor/vscode-oniguruma/onig.wasm';

const unregistered: string[] = [];

function requestOf(input: RequestInfo | URL, init?: RequestInit): { url: URL; method: string } {
  const raw = input instanceof Request ? input.url : String(input);
  const method = init?.method ?? (input instanceof Request ? input.method : 'GET');
  return { url: new URL(raw, location.href), method };
}

const realFetch = globalThis.fetch.bind(globalThis);

globalThis.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
  const { url, method } = requestOf(input, init);
  if (url.href === ONIG_WASM_REMOTE) return realFetch(ONIG_WASM_LOCAL);
  const backend =
    url.origin === location.origin &&
    url.pathname.startsWith('/api/') &&
    !STATIC_API_PREFIXES.some((prefix) => url.pathname.startsWith(prefix));
  if (backend) {
    const request = `${method} ${url.pathname}${url.search}`;
    unregistered.push(request);
    throw new TypeError(`未登録の通信（偽の応答に登録していない）: ${request}`);
  }
  return realFetch(input, init);
};

/** 物語の始めに記録を空にする（前の物語の遅れた通信を持ち越さない） */
export function resetUnregisteredFetch(): void {
  unregistered.length = 0;
}

/** play の後に、記録が残っておれば物語を落とす */
export function assertNoUnregisteredFetch(): void {
  if (unregistered.length === 0) return;
  const requests = [...new Set(unregistered.splice(0))];
  throw new Error(
    `偽の応答に登録していない backend への通信があった（物語の fetch の差し替えに足す）:\n${requests.join('\n')}`,
  );
}
