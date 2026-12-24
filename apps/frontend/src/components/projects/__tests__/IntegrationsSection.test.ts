import { describe, it, expect, afterEach, vi } from 'vitest';
import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import IntegrationsSection from '../IntegrationsSection.vue';
import {
  forgetAuthorizeToken,
  forgetForgejoSelectToken,
  forgetGitlabSelectToken,
  forgetSelectToken,
  keepSelectToken,
  stashSelectTokenFromUrl,
  takeAuthorizeToken,
} from '@/lib/github-select-token';

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';
const PROJECT_UUID = '00000000-0000-4000-8000-000000000010';
const INSTALL_URL = 'https://github.com/apps/test-app/installations/new?state=abc';

type MockState = {
  connected: boolean;
  /** GET /github/integration の can_manage（省略時は true） */
  canManage?: boolean;
  /** 400 以上を設定すると GET /github/integration が失敗する */
  integrationStatus?: number;
  /** GET /github/integration が失敗するときの message（省略時は 'error'） */
  integrationMessage?: string;
  /** 400 以上を設定すると GET /github/install が失敗する */
  installStatus?: number;
  /** 400 以上を設定すると DELETE /github/integration が失敗する */
  deleteStatus?: number;
  /** true にすると DELETE /github/integration が解決せず、mutation が pending のままになる */
  hangDelete?: boolean;
  /** 400 以上を設定すると GET /github/repositories が失敗する（選択トークンの期限切れ相当） */
  repositoriesStatus?: number;
  /** 400 以上を設定すると POST /github/connect が失敗する */
  connectStatus?: number;
  /** GET /github/repositories が返す一覧（省略時は DEFAULT_REPOSITORIES） */
  repositories?: { owner: string; name: string }[];
  /** 400 以上を設定すると POST /github/import が失敗する */
  importStatus?: number;
  /** true にすると POST /github/import が解決せず、mutation が pending のままになる */
  hangImport?: boolean;
  /** 連携先リポジトリ名（差し替えると連携先が変わった状況を作れる） */
  repoName?: string;
  /** GET /github/installations が返す再利用候補（省略時は 0 件） */
  installations?: { source_integration_id: string; account_login: string }[];
  /** 400 以上を設定すると GET /github/installations が失敗する */
  installationsStatus?: number;
  /** 400 以上を設定すると POST /github/reuse が失敗する */
  reuseStatus?: number;
  /** このトークンの GET /github/repositories だけ、response が解決するまで返さない */
  holdRepositories?: { token: string; response: Promise<Response> };
  /** GET /github/install を、この Promise が解決するまで返さない */
  holdInstall?: Promise<Response>;
  /** POST /github/connect を、この Promise が解決するまで返さない */
  holdConnect?: Promise<Response>;
  /** POST /github/reuse を、この Promise が解決するまで返さない */
  holdReuse?: Promise<Response>;
  /** 400 以上を設定すると GET /github/authorize が失敗する */
  authorizeStatus?: number;
  /** GET /github/authorized-installations が返す候補（省略時は AUTHORIZED_CANDIDATE の 1 件） */
  authorizedInstallations?: { candidate_id: string; account_login: string }[];
  /** 400 以上を設定すると GET /github/authorized-installations が失敗する */
  authorizedInstallationsStatus?: number;
  /** 400 以上を設定すると POST /github/authorized-installations/select が失敗する */
  authorizedSelectStatus?: number;
  /** 上の失敗の本文の message（省略時は 'error'） */
  authorizedSelectMessage?: string;
  /** Forgejo の連携。省略時は GET /forgejo/integration が 404（Forgejo を設定していない環境） */
  forgejo?: ForgejoMock;
  /** GitLab の連携。省略時は GET /gitlab/integration が 404（GitLab を設定していない環境） */
  gitlab?: GitlabMock;
};

type ForgejoMock = {
  connected: boolean;
  /** 400 以上を設定すると GET /forgejo/integration が失敗する */
  integrationStatus?: number;
  instances?: string[];
  canManage?: boolean;
  /** POST /forgejo/connect の失敗（status と本文の message） */
  connectError?: { status: number; message: string };
  /** POST /forgejo/import の状態コード（省略時は 202） */
  importStatus?: number;
  /** 連携先の instance（省略時は FORGEJO_URL） */
  hostUrl?: string;
};

type GitlabMock = {
  connected: boolean;
  /** 400 以上を設定すると GET /gitlab/integration が失敗する */
  integrationStatus?: number;
  instances?: string[];
  canManage?: boolean;
  /** POST /gitlab/connect の失敗（status と本文の message） */
  connectError?: { status: number; message: string };
  /** DELETE /gitlab/integration が返す `webhook_removed`（省略時は true）。false なら残った Webhook を覚える */
  webhookRemoved?: boolean;
  /** `webhookRemoved: false` の解除で、backend が消す先を記録できたか（省略時は true） */
  leftWebhookRecorded?: boolean;
  /** 連携の状態が返す、解除のときに消せなかった Webhook */
  leftWebhook?: { host_url: string; repo_path: string; webhook_url: string } | null;
  /** POST /gitlab/import の状態コード（省略時は 202） */
  importStatus?: number;
};

const AUTHORIZE_URL = 'https://github.com/login/oauth/authorize?client_id=Iv1.test&state=abc';
const AUTHORIZE_TOKEN = 'authorize-token-1';
const AUTHORIZED_CANDIDATE = {
  candidate_id: '00000000-0000-4000-8000-0000000000bb',
  account_login: 'other-tenant-org',
};
const AUTHORIZED_SELECT_TOKEN = 'authorized-select-token-1';
const AUTHORIZE_BUTTON = 'インストール済みのアカウント・組織を GitHub で確認';
const AUTHORIZE_EXPIRED = '確認の有効期限が切れました';

const FORGEJO_URL = 'https://example.org/git';
const FORGEJO_AUTHORIZE_URL = `${FORGEJO_URL}/login/oauth/authorize?client_id=c&state=s`;

const GITLAB_URL = 'https://gitlab.example.org/gitlab';
const GITLAB_AUTHORIZE_URL = `${GITLAB_URL}/oauth/authorize?client_id=c&state=s`;
const LEFT_WEBHOOK = {
  host_url: GITLAB_URL,
  repo_path: 'group/sub/app',
  webhook_url: 'https://task.example.org/api/v1/gitlab/webhook/hook-1',
};

const DEFAULT_REPOSITORIES = [
  { owner: 'koyori-app', name: 'koyori' },
  { owner: 'koyori-app', name: 'docs' },
];

const REUSE_CANDIDATE = {
  source_integration_id: '00000000-0000-4000-8000-0000000000aa',
  account_login: 'acme-org',
};
const REUSE_TOKEN = 'reuse-token-1';

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

function stubFetch(state: MockState) {
  const fetchMock = vi.fn(async (req: Request | string) => {
    const url = typeof req === 'string' ? req : req.url;
    const method = typeof req === 'string' ? 'GET' : req.method;
    const pathname = new URL(url, 'http://localhost').pathname;

    if (method === 'GET' && pathname.endsWith('/github/install')) {
      if (state.holdInstall) return state.holdInstall;
      if (state.installStatus) return jsonResponse({ message: 'error' }, state.installStatus);
      return jsonResponse({ url: INSTALL_URL });
    }
    if (method === 'GET' && pathname.endsWith('/github/authorize')) {
      if (state.authorizeStatus) return jsonResponse({ message: 'error' }, state.authorizeStatus);
      return jsonResponse({ url: AUTHORIZE_URL });
    }
    if (method === 'GET' && pathname.endsWith('/github/authorized-installations')) {
      if (state.authorizedInstallationsStatus)
        return jsonResponse({ message: 'error' }, state.authorizedInstallationsStatus);
      return jsonResponse({
        installations: state.authorizedInstallations ?? [AUTHORIZED_CANDIDATE],
      });
    }
    if (method === 'POST' && pathname.endsWith('/github/authorized-installations/select')) {
      if (state.authorizedSelectStatus)
        return jsonResponse(
          { message: state.authorizedSelectMessage ?? 'error' },
          state.authorizedSelectStatus,
        );
      return jsonResponse({ select_token: AUTHORIZED_SELECT_TOKEN });
    }
    if (method === 'GET' && pathname.endsWith('/github/integration')) {
      if (state.integrationStatus)
        return jsonResponse(
          { message: state.integrationMessage ?? 'error' },
          state.integrationStatus,
        );
      return jsonResponse(
        state.connected
          ? {
              connected: true,
              repo_owner: 'koyori-app',
              repo_name: state.repoName ?? 'koyori',
              connected_at: '2026-07-01T00:00:00Z',
              can_manage: state.canManage ?? true,
            }
          : {
              connected: false,
              repo_owner: null,
              repo_name: null,
              connected_at: null,
              can_manage: state.canManage ?? true,
            },
      );
    }
    if (method === 'GET' && pathname.endsWith('/github/repositories')) {
      const held = state.holdRepositories;
      if (
        held &&
        typeof req !== 'string' &&
        req.headers.get('X-Github-Select-Token') === held.token
      )
        return held.response;
      if (state.repositoriesStatus)
        return jsonResponse({ message: 'error' }, state.repositoriesStatus);
      return jsonResponse({ repositories: state.repositories ?? DEFAULT_REPOSITORIES });
    }
    if (method === 'GET' && pathname.endsWith('/github/installations')) {
      if (state.installationsStatus)
        return jsonResponse({ message: 'error' }, state.installationsStatus);
      return jsonResponse({ installations: state.installations ?? [] });
    }
    if (method === 'POST' && pathname.endsWith('/github/reuse')) {
      if (state.holdReuse) return state.holdReuse;
      if (state.reuseStatus) return jsonResponse({ message: 'error' }, state.reuseStatus);
      return jsonResponse({ select_token: REUSE_TOKEN });
    }
    if (method === 'POST' && pathname.endsWith('/github/connect')) {
      if (state.holdConnect) return state.holdConnect;
      if (state.connectStatus) return jsonResponse({ message: 'error' }, state.connectStatus);
      state.connected = true;
      return new Response(null, { status: 204 });
    }
    if (method === 'POST' && pathname.endsWith('/github/import')) {
      if (state.hangImport) return new Promise<Response>(() => {}); // 解決しない → isPending を保持
      if (state.importStatus)
        return jsonResponse(
          { message: state.importStatus === 409 ? 'conflict' : 'error' },
          state.importStatus,
        );
      return new Response(null, { status: 202 });
    }
    if (method === 'DELETE' && pathname.endsWith('/github/integration')) {
      if (state.hangDelete) return new Promise<Response>(() => {}); // 解決しない → isPending を保持
      if (state.deleteStatus) return jsonResponse({ message: 'error' }, state.deleteStatus);
      state.connected = false;
      return new Response(null, { status: 204 });
    }
    const forgejo = state.forgejo;
    if (forgejo && method === 'GET' && pathname.endsWith('/forgejo/integration')) {
      if (forgejo.integrationStatus)
        return jsonResponse({ message: 'error' }, forgejo.integrationStatus);
      return jsonResponse({
        connected: forgejo.connected,
        host_url: forgejo.connected ? (forgejo.hostUrl ?? FORGEJO_URL) : null,
        repo_owner: forgejo.connected ? 'org' : null,
        repo_name: forgejo.connected ? 'app' : null,
        connected_at: forgejo.connected ? '2026-12-01T00:00:00Z' : null,
        can_manage: forgejo.canManage ?? true,
        instances: forgejo.instances ?? [FORGEJO_URL],
      });
    }
    if (forgejo && method === 'GET' && pathname.endsWith('/forgejo/authorize')) {
      return jsonResponse({ url: FORGEJO_AUTHORIZE_URL });
    }
    if (forgejo && method === 'GET' && pathname.endsWith('/forgejo/repositories')) {
      return jsonResponse({ repositories: [{ owner: 'org', name: 'app' }] });
    }
    if (forgejo && method === 'POST' && pathname.endsWith('/forgejo/connect')) {
      if (forgejo.connectError)
        return jsonResponse({ message: forgejo.connectError.message }, forgejo.connectError.status);
      forgejo.connected = true;
      return new Response(null, { status: 204 });
    }
    if (forgejo && method === 'POST' && pathname.endsWith('/forgejo/import')) {
      const status = forgejo.importStatus ?? 202;
      return status === 202
        ? new Response(null, { status })
        : jsonResponse({ message: 'error' }, status);
    }
    if (forgejo && method === 'DELETE' && pathname.endsWith('/forgejo/integration')) {
      forgejo.connected = false;
      return new Response(null, { status: 204 });
    }
    const gitlab = state.gitlab;
    if (gitlab && method === 'GET' && pathname.endsWith('/gitlab/integration')) {
      if (gitlab.integrationStatus)
        return jsonResponse({ message: 'error' }, gitlab.integrationStatus);
      return jsonResponse({
        connected: gitlab.connected,
        host_url: gitlab.connected ? GITLAB_URL : null,
        repo_owner: gitlab.connected ? 'group/sub' : null,
        repo_name: gitlab.connected ? 'app' : null,
        connected_at: gitlab.connected ? '2026-12-01T00:00:00Z' : null,
        can_manage: gitlab.canManage ?? true,
        instances: gitlab.instances ?? [GITLAB_URL],
        ...(gitlab.leftWebhook ? { left_webhook: gitlab.leftWebhook } : {}),
      });
    }
    if (gitlab && method === 'GET' && pathname.endsWith('/gitlab/left-webhook/authorize')) {
      return gitlab.leftWebhook
        ? jsonResponse({ url: GITLAB_AUTHORIZE_URL })
        : jsonResponse({ message: 'not-found' }, 404);
    }
    if (gitlab && method === 'GET' && pathname.endsWith('/gitlab/authorize')) {
      return jsonResponse({ url: GITLAB_AUTHORIZE_URL });
    }
    if (gitlab && method === 'GET' && pathname.endsWith('/gitlab/projects')) {
      return jsonResponse({ projects: [{ id: 42, owner: 'group/sub', name: 'app' }] });
    }
    if (gitlab && method === 'POST' && pathname.endsWith('/gitlab/connect')) {
      if (gitlab.connectError)
        return jsonResponse({ message: gitlab.connectError.message }, gitlab.connectError.status);
      gitlab.connected = true;
      return new Response(null, { status: 204 });
    }
    if (gitlab && method === 'POST' && pathname.endsWith('/gitlab/import')) {
      const status = gitlab.importStatus ?? 202;
      return status === 202
        ? new Response(null, { status })
        : jsonResponse({ message: 'error' }, status);
    }
    if (gitlab && method === 'DELETE' && pathname.endsWith('/gitlab/integration')) {
      gitlab.connected = false;
      if (gitlab.webhookRemoved === false && gitlab.leftWebhookRecorded !== false)
        gitlab.leftWebhook = LEFT_WEBHOOK;
      return jsonResponse({ webhook_removed: gitlab.webhookRemoved ?? true });
    }
    return jsonResponse({ message: 'not-found' }, 404);
  });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

function mountSection(
  options: {
    selectToken?: string;
    callbackError?: string;
    /** GitLab の callback が付けた失敗の理由（`gitlab_error`） */
    gitlabCallbackError?: string;
    /** Forgejo の callback が付けた失敗の理由（`forgejo_error`） */
    forgejoCallbackError?: string;
    /** GitLab の callback が Webhook を消して戻った印（`gitlab_webhook`） */
    gitlabWebhook?: string;
    stashedToken?: string;
    /** GitHub のユーザー認可から戻ったときの認可トークン（フラグメント） */
    authorizeToken?: string;
  } = {},
) {
  // callback からの戻りは URL で表現される。選択トークンだけはフラグメント
  // （クエリだとアクセスログ・Referer に残るため）。
  const search = new URLSearchParams();
  if (options.callbackError !== undefined) search.set('github_error', options.callbackError);
  if (options.gitlabCallbackError !== undefined)
    search.set('gitlab_error', options.gitlabCallbackError);
  if (options.forgejoCallbackError !== undefined)
    search.set('forgejo_error', options.forgejoCallbackError);
  if (options.gitlabWebhook !== undefined) search.set('gitlab_webhook', options.gitlabWebhook);
  const hash = new URLSearchParams();
  if (options.selectToken !== undefined) hash.set('github_select', options.selectToken);
  if (options.authorizeToken !== undefined)
    hash.set('github_installations', options.authorizeToken);
  const query = search.toString();
  const fragment = hash.toString();
  const url = `/settings${query ? `?${query}` : ''}`;

  // client entry が退避したあと、ハイドレーションの history 書き換えで
  // フラグメントが消えた状態を作る（本番で起きていた順序）。
  if (options.stashedToken !== undefined) {
    window.history.replaceState({}, '', `${url}#github_select=${options.stashedToken}`);
    stashSelectTokenFromUrl();
    window.history.replaceState({}, '', url);
  }

  window.history.replaceState({}, '', `${url}${fragment ? `#${fragment}` : ''}`);

  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const wrapper = mount(IntegrationsSection, {
    props: { tenantId: TENANT_UUID, projectId: PROJECT_UUID },
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  });
  return { wrapper, queryClient };
}

/**
 * 取り込み成功後のクールダウン（60 秒）を明けさせる。
 * 境界ちょうどで隠れるバグを避けるため、明ける側は 60 秒より後まで進める
 */
async function passImportCooldown() {
  await vi.advanceTimersByTimeAsync(61_000);
  await flushPromises();
}

/** パスの末尾で絞る（`/github/install` と `/github/installations` を取り違えない） */
function requestsTo(fetchMock: ReturnType<typeof stubFetch>, suffix: string) {
  return fetchMock.mock.calls
    .map(([req]) => req)
    .filter((req): req is Request => typeof req !== 'string')
    .filter((req) => new URL(req.url, 'http://localhost').pathname.endsWith(suffix));
}

function bodyButton(label: string) {
  return [...document.body.querySelectorAll('button')].find((b) => b.textContent?.trim() === label);
}

function clickSelectButton(index: number) {
  const buttons = [...document.body.querySelectorAll('button')].filter(
    (b) => b.textContent?.trim() === '選択',
  );
  const button = buttons[index];
  if (!button) throw new Error(`select button #${index} not found`);
  button.click();
}

/** 開いているダイアログ。閉じたダイアログも DOM に残るので open で絞る */
function openDialog() {
  return document.body.querySelector<HTMLDialogElement>('dialog[open]');
}

function clickBodyButton(label: string) {
  const button = bodyButton(label);
  if (!button) throw new Error(`button "${label}" not found`);
  button.click();
}

enableAutoUnmount(afterEach);

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  // 選択トークンはタブ内に退避されるので、テスト間で持ち越さない
  // （sessionStorage が使えないとき用のメモリ退避も含めて捨てる）
  window.sessionStorage.clear();
  forgetSelectToken(PROJECT_UUID);
  forgetAuthorizeToken(PROJECT_UUID);
  forgetForgejoSelectToken(PROJECT_UUID);
  forgetGitlabSelectToken(PROJECT_UUID);
});

describe('IntegrationsSection', () => {
  it('未連携なら GitHub カードと「連携する」ボタンを表示する', async () => {
    stubFetch({ connected: false });
    mountSection();
    await flushPromises();

    expect(document.body.textContent).toContain('GitHub');
    expect(document.body.textContent).toContain('コミットや Pull Request をタスクに紐付けます');
    expect(bodyButton('連携する')).toBeTruthy();
    expect(bodyButton('連携を解除')).toBeUndefined();
  });

  it('連携済みならリポジトリ名と「連携を解除」ボタンを表示する', async () => {
    stubFetch({ connected: true });
    mountSection();
    await flushPromises();

    expect(document.body.textContent).toContain('koyori-app/koyori');
    expect(document.body.textContent).toContain('を連携中');
    expect(bodyButton('連携を解除')).toBeTruthy();
    expect(bodyButton('連携する')).toBeUndefined();
  });

  it('連携済みなら「Issue を取り込む」で POST /github/import を呼び、開始を伝える', async () => {
    const fetchMock = stubFetch({ connected: true });
    mountSection();
    await flushPromises();

    clickBodyButton('Issue を取り込む');
    await flushPromises();

    const importCall = fetchMock.mock.calls
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.url.includes('/github/import'));
    expect(importCall).toBeTruthy();
    expect(importCall!.method).toBe('POST');
    expect(importCall!.url).toContain(`/tenants/${TENANT_UUID}/projects/${PROJECT_UUID}/`);
    expect(document.body.textContent).toContain('Issue の取り込みを開始しました');
  });

  it('取り込みの開始に失敗したらエラーを表示し、成功メッセージは消えて再度押せる', async () => {
    vi.useFakeTimers();
    const state: MockState = { connected: true };
    stubFetch(state);
    mountSection();
    await flushPromises();

    // 一度成功させてから失敗させ、前回の成功メッセージが残らないことを見る
    clickBodyButton('Issue を取り込む');
    await flushPromises();
    expect(document.body.textContent).toContain('Issue の取り込みを開始しました');

    await passImportCooldown();
    state.importStatus = 403;
    clickBodyButton('Issue を取り込む');
    await flushPromises();

    expect(document.body.textContent).toContain('Issue の取り込みを開始できませんでした');
    expect(document.body.textContent).not.toContain('Issue の取り込みを開始しました');
    expect(bodyButton('Issue を取り込む')?.disabled).toBe(false);
  });

  it('取り込みの開始中はボタンを押せなくする', async () => {
    stubFetch({ connected: true, hangImport: true });
    mountSection();
    await flushPromises();

    clickBodyButton('Issue を取り込む');
    await flushPromises();

    expect(bodyButton('Issue を取り込む')).toBeUndefined();
    expect(bodyButton('開始中…')?.disabled).toBe(true);
  });

  it('取り込みの開始に成功したら一定時間ボタンを押せなくする', async () => {
    vi.useFakeTimers();
    const fetchMock = stubFetch({ connected: true });
    mountSection();
    await flushPromises();

    clickBodyButton('Issue を取り込む');
    await flushPromises();

    const importCalls = () =>
      fetchMock.mock.calls
        .map(([req]) => req)
        .filter((req): req is Request => typeof req !== 'string')
        .filter((req) => req.url.includes('/github/import')).length;
    expect(importCalls()).toBe(1);

    // 成功直後はラベルが変わり、押しても POST が増えない
    expect(bodyButton('Issue を取り込む')).toBeUndefined();
    expect(bodyButton('取り込み中…')?.disabled).toBe(true);
    clickBodyButton('取り込み中…');
    await flushPromises();
    expect(importCalls()).toBe(1);

    // クールダウン中はまだ押せない
    await vi.advanceTimersByTimeAsync(59_000);
    await flushPromises();
    expect(bodyButton('取り込み中…')?.disabled).toBe(true);

    // 明けたら再び押せて、POST も届く
    await passImportCooldown();
    expect(bodyButton('取り込み中…')).toBeUndefined();
    expect(bodyButton('Issue を取り込む')?.disabled).toBe(false);
    clickBodyButton('Issue を取り込む');
    await flushPromises();
    expect(importCalls()).toBe(2);
  });

  it('取り込みの開始に失敗したらクールダウンを置かず、すぐ再試行できる', async () => {
    vi.useFakeTimers();
    const state: MockState = { connected: true, importStatus: 500 };
    stubFetch(state);
    mountSection();
    await flushPromises();

    clickBodyButton('Issue を取り込む');
    await flushPromises();

    expect(document.body.textContent).toContain('Issue の取り込みを開始できませんでした');
    expect(bodyButton('Issue を取り込む')?.disabled).toBe(false);
  });

  it('取り込みが既に実行中なら専用のメッセージを表示する', async () => {
    stubFetch({ connected: true, importStatus: 409 });
    mountSection();
    await flushPromises();

    clickBodyButton('Issue を取り込む');
    await flushPromises();

    expect(document.body.textContent).toContain('Issue の取り込みは既に実行中です');
    expect(document.body.textContent).not.toContain('Issue の取り込みを開始できませんでした');
    expect(bodyButton('Issue を取り込む')?.disabled).toBe(false);
  });

  it('取り込み後に連携を解除したら取り込みの結果表示を残さない', async () => {
    vi.useFakeTimers();
    const state: MockState = { connected: true };
    stubFetch(state);
    mountSection();
    await flushPromises();

    clickBodyButton('Issue を取り込む');
    await flushPromises();
    expect(document.body.textContent).toContain('Issue の取り込みを開始しました');

    await passImportCooldown();
    state.importStatus = 500;
    clickBodyButton('Issue を取り込む');
    await flushPromises();
    expect(document.body.textContent).toContain('Issue の取り込みを開始できませんでした');

    clickBodyButton('連携を解除');
    await flushPromises();
    clickBodyButton('解除する');
    await flushPromises();
    await flushPromises();

    expect(bodyButton('連携する')).toBeTruthy();
    expect(document.body.textContent).not.toContain('Issue の取り込みを開始しました');
    expect(document.body.textContent).not.toContain('Issue の取り込みを開始できませんでした');
  });

  it('別タブで解除・再連携されても取り込みの結果表示とエラーが戻らない', async () => {
    // この画面では解除操作をしない。連携状態の変化だけで状態が捨てられることを見る
    const state: MockState = { connected: true, importStatus: 500 };
    stubFetch(state);
    const { queryClient } = mountSection();
    await flushPromises();

    clickBodyButton('Issue を取り込む');
    await flushPromises();
    expect(document.body.textContent).toContain('Issue の取り込みを開始できませんでした');

    // 別タブで解除された
    state.connected = false;
    await queryClient.refetchQueries();
    await flushPromises();
    expect(bodyButton('連携する')).toBeTruthy();

    // 別タブで再連携された
    state.connected = true;
    state.importStatus = undefined;
    await queryClient.refetchQueries();
    await flushPromises();

    expect(bodyButton('Issue を取り込む')).toBeTruthy();
    expect(document.body.textContent).not.toContain('Issue の取り込みを開始できませんでした');
  });

  it('連携先のリポジトリが変わったら取り込みの結果表示を引き継がない', async () => {
    const state: MockState = { connected: true };
    stubFetch(state);
    const { queryClient } = mountSection();
    await flushPromises();

    clickBodyButton('Issue を取り込む');
    await flushPromises();
    expect(document.body.textContent).toContain('Issue の取り込みを開始しました');

    state.repoName = 'another-repo';
    await queryClient.refetchQueries();
    await flushPromises();

    expect(document.body.textContent).toContain('koyori-app/another-repo');
    expect(document.body.textContent).not.toContain('Issue の取り込みを開始しました');
  });

  it('未連携なら「Issue を取り込む」を表示しない', async () => {
    stubFetch({ connected: false });
    mountSection();
    await flushPromises();

    expect(bodyButton('Issue を取り込む')).toBeUndefined();
  });

  it('候補が無ければ理由を出し、「別の GitHub アカウント・組織を追加」で GitHub へ遷移する', async () => {
    const fetchMock = stubFetch({ connected: false });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();

    expect(document.body.textContent).toContain('利用中の GitHub アカウント・組織はありません');
    // 「連携する」を押しただけでは GitHub へ進まない
    expect(assignSpy).not.toHaveBeenCalled();

    clickBodyButton('別の GitHub アカウント・組織を追加');
    await flushPromises();

    const [installCall] = requestsTo(fetchMock, '/github/install');
    expect(installCall!.url).toContain(`/tenants/${TENANT_UUID}/projects/${PROJECT_UUID}/`);
    expect(assignSpy).toHaveBeenCalledWith(INSTALL_URL);
  });

  it('インストール URL の取得に失敗したらエラーを表示し、連携完了を観測したら解除後も残さない', async () => {
    const state: MockState = { connected: false, installStatus: 500 };
    stubFetch(state);
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const { queryClient } = mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    clickBodyButton('別の GitHub アカウント・組織を追加');
    await flushPromises();

    expect(document.body.textContent).toContain('GitHub のインストール URL を取得できませんでした');
    expect(assignSpy).not.toHaveBeenCalled();
    // 失敗後は再度押せる
    expect(bodyButton('別の GitHub アカウント・組織を追加')?.disabled).toBe(false);

    // 未連携のまま再取得されても最新の失敗は消えない
    await queryClient.refetchQueries();
    await flushPromises();
    expect(document.body.textContent).toContain('GitHub のインストール URL を取得できませんでした');

    // 別タブ等で連携が完了した
    state.connected = true;
    await queryClient.refetchQueries();
    await flushPromises();
    expect(bodyButton('連携を解除')).toBeTruthy();
    expect(document.body.textContent).not.toContain(
      'GitHub のインストール URL を取得できませんでした',
    );

    // その後に解除されても古いエラーは戻らない
    state.connected = false;
    await queryClient.refetchQueries();
    await flushPromises();
    expect(bodyButton('連携する')).toBeTruthy();
    expect(document.body.textContent).not.toContain(
      'GitHub のインストール URL を取得できませんでした',
    );

    // 解除後の新しい試行が失敗すれば再び表示される
    clickBodyButton('別の GitHub アカウント・組織を追加');
    await flushPromises();
    expect(document.body.textContent).toContain('GitHub のインストール URL を取得できませんでした');
  });

  it('連携完了前に開始したインストール URL 取得が遅延して失敗してもエラーを出さない', async () => {
    let releaseInstall!: (response: Response) => void;
    const state: MockState = {
      connected: false,
      holdInstall: new Promise((resolve) => {
        releaseInstall = resolve;
      }),
    };
    stubFetch(state);
    const { queryClient } = mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    clickBodyButton('別の GitHub アカウント・組織を追加');
    await flushPromises();
    expect(bodyButton('接続中…')?.disabled).toBe(true);

    // 応答を待つ間に別タブ等で連携・解除が起きた
    state.connected = true;
    await queryClient.refetchQueries();
    await flushPromises();
    expect(bodyButton('連携を解除')).toBeTruthy();

    state.connected = false;
    await queryClient.refetchQueries();
    await flushPromises();
    expect(bodyButton('連携する')).toBeTruthy();

    // 連携前の試行が遅れて失敗してもエラーは出さず、処理中状態は解除される
    releaseInstall(jsonResponse({ message: 'error' }, 500));
    await flushPromises();

    expect(document.body.textContent).not.toContain(
      'GitHub のインストール URL を取得できませんでした',
    );
    expect(bodyButton('別の GitHub アカウント・組織を追加')?.disabled).toBe(false);
  });

  it('「連携する」→ 候補取得 → 再利用 → リポジトリ選択 → 接続を、GitHub へ遷移せずに通す', async () => {
    const fetchMock = stubFetch({ connected: false, installations: [REUSE_CANDIDATE] });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const openSpy = vi.spyOn(window, 'open').mockImplementation(() => null);
    mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    expect(document.body.textContent).toContain('acme-org');
    // 候補を選ぶ間も、別のアカウント・組織を足す経路は残す
    expect(bodyButton('別の GitHub アカウント・組織を追加')).toBeTruthy();

    clickBodyButton('これを使う');
    await flushPromises();

    const [reuseCall] = requestsTo(fetchMock, '/github/reuse');
    expect(reuseCall!.method).toBe('POST');
    await expect(reuseCall!.clone().json()).resolves.toEqual({
      source_integration_id: REUSE_CANDIDATE.source_integration_id,
    });
    const [listCall] = requestsTo(fetchMock, '/github/repositories');
    expect(listCall!.headers.get('X-Github-Select-Token')).toBe(REUSE_TOKEN);
    expect(document.body.textContent).toContain('koyori-app/docs');

    clickSelectButton(1);
    await flushPromises();

    const [connectCall] = requestsTo(fetchMock, '/github/connect');
    await expect(connectCall!.clone().json()).resolves.toEqual({
      select_token: REUSE_TOKEN,
      repo_owner: 'koyori-app',
      repo_name: 'docs',
    });

    // 接続後は連携状態を取り直し、候補と選択 UI を片付ける
    await flushPromises();
    expect(document.body.textContent).toContain('を連携中');
    expect(document.body.textContent).not.toContain('GitHub アカウント・組織を選択');
    expect(document.body.textContent).not.toContain('連携するリポジトリを選択');

    expect(requestsTo(fetchMock, '/github/install')).toHaveLength(0);
    expect(assignSpy).not.toHaveBeenCalled();
    expect(openSpy).not.toHaveBeenCalled();
  });

  it('候補の取得に失敗しても GitHub へ転送せず、再試行で回復する', async () => {
    const state: MockState = {
      connected: false,
      installations: [REUSE_CANDIDATE],
      installationsStatus: 500,
    };
    stubFetch(state);
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();

    expect(document.body.textContent).toContain(
      '利用中の GitHub アカウント・組織を取得できませんでした',
    );
    // 0 件と取り違えない
    expect(document.body.textContent).not.toContain('利用中の GitHub アカウント・組織はありません');
    expect(assignSpy).not.toHaveBeenCalled();
    expect(bodyButton('別の GitHub アカウント・組織を追加')).toBeTruthy();

    state.installationsStatus = undefined;
    clickBodyButton('再試行');
    await flushPromises();

    expect(document.body.textContent).toContain('acme-org');
    expect(document.body.textContent).not.toContain('取得できませんでした');
  });

  it('再利用元の連携が解除されていたら（404）候補を取り直す', async () => {
    const state: MockState = {
      connected: false,
      installations: [REUSE_CANDIDATE],
      reuseStatus: 404,
    };
    const fetchMock = stubFetch(state);
    mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    state.installations = [];
    clickBodyButton('これを使う');
    await flushPromises();

    expect(requestsTo(fetchMock, '/github/installations')).toHaveLength(2);
    expect(document.body.textContent).toContain('候補を読み込み直した');
    expect(document.body.textContent).toContain('利用中の GitHub アカウント・組織はありません');
    expect(document.body.textContent).not.toContain('連携するリポジトリを選択');
  });

  it('GitHub 側で削除済みのインストール（410）は、別のアカウント・組織の追加を案内する', async () => {
    stubFetch({ connected: false, installations: [REUSE_CANDIDATE], reuseStatus: 410 });
    mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    clickBodyButton('これを使う');
    await flushPromises();

    expect(document.body.textContent).toContain('GitHub App が削除されています');
    expect(document.body.textContent).not.toContain('連携するリポジトリを選択');
    expect(bodyButton('別の GitHub アカウント・組織を追加')).toBeTruthy();
  });

  it('再利用の開始が一時障害（5xx）なら候補を残し、押し直せば続けられる', async () => {
    const state: MockState = {
      connected: false,
      installations: [REUSE_CANDIDATE],
      reuseStatus: 502,
    };
    stubFetch(state);
    mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    clickBodyButton('これを使う');
    await flushPromises();
    expect(document.body.textContent).toContain('もう一度お試しください');

    state.reuseStatus = undefined;
    clickBodyButton('これを使う');
    await flushPromises();
    expect(document.body.textContent).toContain('koyori-app/docs');
  });

  it('リポジトリが無ければ GitHub を別タブで開き、callback を待たずに再読み込みで続けられる', async () => {
    const state: MockState = {
      connected: false,
      installations: [REUSE_CANDIDATE],
      repositories: [],
    };
    stubFetch(state);
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    const tab = { opener: window as Window | null, location: { href: '' }, close: vi.fn() };
    const openSpy = vi.spyOn(window, 'open').mockImplementation(() => tab as unknown as Window);
    mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    clickBodyButton('これを使う');
    await flushPromises();
    expect(document.body.textContent).toContain('選択できるリポジトリがありません');

    clickBodyButton('GitHub でアクセス対象を追加');
    await flushPromises();
    expect(openSpy).toHaveBeenCalledWith('', '_blank');
    expect(tab.opener).toBeNull();
    expect(tab.location.href).toBe(INSTALL_URL);
    // 元のタブは移動しない（選択状態を残す）
    expect(assignSpy).not.toHaveBeenCalled();

    // GitHub 側でリポジトリを追加した
    state.repositories = DEFAULT_REPOSITORIES;
    clickBodyButton('再読み込み');
    await flushPromises();
    expect(document.body.textContent).toContain('koyori-app/docs');

    clickSelectButton(0);
    await flushPromises();
    await flushPromises();
    expect(document.body.textContent).toContain('を連携中');
  });

  it('一覧の再読み込み中は候補を選び直せず、遅れて届いた応答で選び直しの導線が残る', async () => {
    let releaseReload!: (response: Response) => void;
    const state: MockState = { connected: false, installations: [REUSE_CANDIDATE] };
    const fetchMock = stubFetch(state);
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();
    expect(document.body.textContent).toContain('koyori-app/docs');

    // 再読み込みの応答が返らないうちに、候補から選び直そうとする
    state.holdRepositories = {
      token: 'select-token-1',
      response: new Promise((resolve) => {
        releaseReload = resolve;
      }),
    };
    clickBodyButton('再読み込み');
    await flushPromises();
    clickBodyButton('連携する');
    await flushPromises();

    expect(bodyButton('これを使う')?.disabled).toBe(true);
    clickBodyButton('これを使う');
    await flushPromises();
    expect(requestsTo(fetchMock, '/github/reuse')).toHaveLength(0);

    // 期限切れが遅れて届いたら、そのトークンの選択だけを畳んで候補からやり直させる
    releaseReload(jsonResponse({ message: 'error' }, 400));
    await flushPromises();

    expect(document.body.textContent).toContain('もう一度アカウント・組織を選んでください');
    expect(bodyButton('これを使う')?.disabled).toBe(false);

    clickBodyButton('これを使う');
    await flushPromises();
    const [reuseCall] = requestsTo(fetchMock, '/github/reuse');
    expect(reuseCall).toBeTruthy();
    expect(document.body.textContent).toContain('koyori-app/docs');
  });

  it('接続の確定中は候補を選び直せない（確定の完了が新しい選択状態を消さない）', async () => {
    let releaseConnect!: (response: Response) => void;
    const state: MockState = {
      connected: false,
      installations: [REUSE_CANDIDATE],
      holdConnect: new Promise((resolve) => {
        releaseConnect = resolve;
      }),
    };
    const fetchMock = stubFetch(state);
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();
    clickBodyButton('連携する');
    await flushPromises();

    clickSelectButton(0);
    await flushPromises();

    expect(bodyButton('これを使う')?.disabled).toBe(true);
    clickBodyButton('これを使う');
    await flushPromises();
    expect(requestsTo(fetchMock, '/github/reuse')).toHaveLength(0);

    state.connected = true;
    releaseConnect(new Response(null, { status: 204 }));
    await flushPromises();
    await flushPromises();
    expect(document.body.textContent).toContain('を連携中');
  });

  it('候補の確認中はリポジトリを選べない', async () => {
    let releaseReuse!: (response: Response) => void;
    const state: MockState = {
      connected: false,
      installations: [REUSE_CANDIDATE],
      holdReuse: new Promise((resolve) => {
        releaseReuse = resolve;
      }),
    };
    const fetchMock = stubFetch(state);
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();
    clickBodyButton('連携する');
    await flushPromises();

    clickBodyButton('これを使う');
    await flushPromises();

    const selectButtons = [...document.body.querySelectorAll('button')].filter(
      (button) => button.textContent?.trim() === '選択',
    );
    expect(selectButtons.length).toBeGreaterThan(0);
    expect(selectButtons.every((button) => button.disabled)).toBe(true);
    clickSelectButton(0);
    await flushPromises();
    expect(requestsTo(fetchMock, '/github/connect')).toHaveLength(0);

    // 候補が決まれば、そのトークンで選べるようになる
    releaseReuse(jsonResponse({ select_token: REUSE_TOKEN }));
    await flushPromises();
    clickSelectButton(0);
    await flushPromises();
    const [connectCall] = requestsTo(fetchMock, '/github/connect');
    await expect(connectCall!.clone().json()).resolves.toMatchObject({
      select_token: REUSE_TOKEN,
    });
  });

  it('再利用の選択中に別のアカウント・組織を追加して戻ったら、callback のトークンで選択 UI を出す', async () => {
    // 再利用で受け取ったトークン（もう期限切れ）をタブ内に持ったまま、callback から戻ってきた
    keepSelectToken(PROJECT_UUID, 'reuse-expired');
    const fetchMock = stubFetch({
      connected: false,
      holdRepositories: {
        token: 'reuse-expired',
        response: Promise.resolve(jsonResponse({ message: 'error' }, 400)),
      },
    });
    mountSection({ stashedToken: 'callback-token' });
    await flushPromises();

    expect(document.body.textContent).not.toContain('選択の有効期限が切れました');
    expect(document.body.textContent).toContain('koyori-app/docs');
    expect(
      requestsTo(fetchMock, '/github/repositories').map((req) =>
        req.headers.get('X-Github-Select-Token'),
      ),
    ).toEqual(['callback-token']);

    clickSelectButton(1);
    await flushPromises();
    const [connectCall] = requestsTo(fetchMock, '/github/connect');
    await expect(connectCall!.clone().json()).resolves.toMatchObject({
      select_token: 'callback-token',
    });
  });

  it('再利用の選択トークンが切れたら、同じ候補から選び直して再開できる', async () => {
    const state: MockState = {
      connected: false,
      installations: [REUSE_CANDIDATE],
      repositoriesStatus: 400,
    };
    const fetchMock = stubFetch(state);
    mountSection();
    await flushPromises();

    clickBodyButton('連携する');
    await flushPromises();
    clickBodyButton('これを使う');
    await flushPromises();
    expect(document.body.textContent).toContain('もう一度アカウント・組織を選んでください');
    expect(document.body.textContent).toContain('acme-org');

    state.repositoriesStatus = undefined;
    clickBodyButton('これを使う');
    await flushPromises();

    expect(requestsTo(fetchMock, '/github/reuse')).toHaveLength(2);
    expect(document.body.textContent).toContain('koyori-app/docs');
    expect(document.body.textContent).not.toContain('選択の有効期限が切れました');
  });

  it('GitHub 側で削除済みのインストールで戻されたら、別のアカウント・組織の追加を促す', async () => {
    stubFetch({ connected: false });
    mountSection({ callbackError: 'installation_gone' });
    await flushPromises();

    expect(document.body.textContent).toContain('GitHub 側で削除されています');
    // 消えている相手にはできない「アンインストールしてから」を促さない
    expect(document.body.textContent).not.toContain('一度アンインストール');
    expect(bodyButton('連携する')).toBeTruthy();
  });

  it('別のホストと連携済みで戻されたら、先に解除するよう案内する', async () => {
    stubFetch({ connected: false });
    mountSection({ callbackError: 'integration_already_connected' });
    await flushPromises();

    expect(document.body.textContent).toContain('このプロジェクトはすでに連携しています');
  });

  it.each([
    ['installation_missing', 'GitHub からインストールの情報が届きませんでした'],
    ['internal_error', '連携の処理中にエラーが発生しました'],
  ])('%s で戻されたら理由を出す', async (reason, message) => {
    stubFetch({ connected: false });
    mountSection({ callbackError: reason });
    await flushPromises();

    expect(document.body.textContent).toContain(message);
  });

  describe('連携を変えられない人（can_manage: false）', () => {
    const REASON =
      '連携の設定を変えられるのは、テナントのオーナーと Admin、プロジェクトの Admin です。';

    /** disabled を外して押しても、関数の先頭で止まることまで確かめる */
    function forceClick(label: string) {
      const button = bodyButton(label);
      if (!button) throw new Error(`button "${label}" not found`);
      button.disabled = false;
      button.click();
    }

    it('未連携: 「連携する」を押せず、理由を出し、候補も取りに行かない', async () => {
      const fetchMock = stubFetch({ connected: false, canManage: false });
      mountSection();
      await flushPromises();

      expect(bodyButton('連携する')?.disabled).toBe(true);
      expect(document.body.textContent).toContain(REASON);

      forceClick('連携する');
      await flushPromises();
      expect(requestsTo(fetchMock, '/github/installations')).toHaveLength(0);
      expect(document.body.textContent).not.toContain('GitHub アカウント・組織を選択');
    });

    it('連携済み: 状態は見えるが、取り込みと解除は押せず、API も呼ばない', async () => {
      const fetchMock = stubFetch({ connected: true, canManage: false });
      mountSection();
      await flushPromises();

      expect(document.body.textContent).toContain('koyori-app/koyori');
      expect(document.body.textContent).toContain(REASON);
      expect(bodyButton('Issue を取り込む')?.disabled).toBe(true);
      expect(bodyButton('連携を解除')?.disabled).toBe(true);

      forceClick('Issue を取り込む');
      forceClick('連携を解除');
      await flushPromises();
      expect(requestsTo(fetchMock, '/github/import')).toHaveLength(0);
      expect(openDialog()).toBeNull();
    });

    it('変えられる人には理由を出さない', async () => {
      stubFetch({ connected: true });
      mountSection();
      await flushPromises();

      expect(document.body.textContent).not.toContain(REASON);
      expect(bodyButton('Issue を取り込む')?.disabled).toBe(false);
      expect(bodyButton('連携を解除')?.disabled).toBe(false);
    });

    it('選択トークン付きで戻っても、リポジトリ選択のパネルを出さない', async () => {
      stubFetch({ connected: false, canManage: false });
      mountSection({ selectToken: 'select-token-1' });
      await flushPromises();

      expect(document.body.textContent).not.toContain('連携するリポジトリを選択');
      expect(bodyButton('選択')).toBeUndefined();
      expect(bodyButton('連携する')?.disabled).toBe(true);
    });

    it('認可トークン付きで戻っても、GitHub で確認した候補のパネルを出さない', async () => {
      stubFetch({ connected: false, canManage: false });
      mountSection({ authorizeToken: 'authorize-token-1' });
      await flushPromises();

      expect(document.body.textContent).not.toContain('GitHub で確認したアカウント・組織');
      expect(bodyButton('これを使う')).toBeUndefined();
    });

    it('取り直しで変えられなくなったら、開いていた操作を塞ぐ', async () => {
      const state: MockState = { connected: true };
      const fetchMock = stubFetch(state);
      const { queryClient } = mountSection();
      await flushPromises();

      clickBodyButton('連携を解除');
      await flushPromises();
      expect(openDialog()).not.toBeNull();

      state.canManage = false;
      await queryClient.invalidateQueries();
      await flushPromises();

      expect(bodyButton('Issue を取り込む')?.disabled).toBe(true);
      expect(bodyButton('連携を解除')?.disabled).toBe(true);
      expect(bodyButton('解除する')?.disabled).toBe(true);
      forceClick('解除する');
      await flushPromises();
      expect(
        fetchMock.mock.calls
          .map(([req]) => req)
          .filter((req): req is Request => typeof req !== 'string')
          .filter((req) => req.method === 'DELETE'),
      ).toHaveLength(0);

      // 閉じる側は止めない
      clickBodyButton('キャンセル');
      await flushPromises();
      expect(openDialog()).toBeNull();
    });
  });

  it('解除フロー: 確認ダイアログ → 解除する → DELETE 後に未連携表示へ戻る', async () => {
    const state: MockState = { connected: true };
    const fetchMock = stubFetch(state);
    mountSection();
    await flushPromises();

    clickBodyButton('連携を解除');
    await flushPromises();
    expect(openDialog()?.textContent).toContain('GitHub 連携を解除しますか？');
    expect(document.body.textContent).toContain('「koyori-app/koyori」との連携を解除します。');

    clickBodyButton('解除する');
    await flushPromises();

    const deleteCall = fetchMock.mock.calls
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.method === 'DELETE');
    expect(deleteCall).toBeTruthy();
    expect(deleteCall!.url).toContain(
      `/tenants/${TENANT_UUID}/projects/${PROJECT_UUID}/github/integration`,
    );

    // invalidate による再取得後は未連携カードに戻り、ダイアログは閉じる
    await flushPromises();
    expect(openDialog()).toBeNull();
    expect(bodyButton('連携する')).toBeTruthy();
  });

  it('解除に失敗したらダイアログ内にエラーを表示して開いたままにする', async () => {
    stubFetch({ connected: true, deleteStatus: 500 });
    mountSection();
    await flushPromises();

    clickBodyButton('連携を解除');
    await flushPromises();
    clickBodyButton('解除する');
    await flushPromises();

    expect(document.body.textContent).toContain('連携を解除できませんでした');
    expect(openDialog()?.textContent).toContain('GitHub 連携を解除しますか？');
  });

  it('解除リクエスト進行中は確認ダイアログのクローズ要求を無視する', async () => {
    // DELETE を hang させ、mutation が pending の間に Esc（dialog の cancel）を
    // 発火してもダイアログが閉じないことを検証する
    stubFetch({ connected: true, hangDelete: true });
    mountSection();
    await flushPromises();

    clickBodyButton('連携を解除');
    await flushPromises();
    expect(openDialog()?.textContent).toContain('GitHub 連携を解除しますか？');

    // 解除を開始（DELETE は never-resolve なので isPending が true のまま）
    clickBodyButton('解除する');
    await flushPromises();

    openDialog()!.dispatchEvent(new Event('cancel', { cancelable: true }));
    await flushPromises();

    expect(openDialog()?.textContent).toContain('GitHub 連携を解除しますか？');
  });

  it.each([
    {
      host: 'GitHub',
      state: { integrationStatus: 500 },
      callback: { callbackError: 'internal_error' },
      statusError: '連携状態を取得できませんでした',
      message: '連携の処理中にエラーが発生しました',
    },
    {
      host: 'Forgejo',
      state: { forgejo: { connected: false, integrationStatus: 500 } },
      callback: { forgejoCallbackError: 'internal_error' },
      statusError: 'Forgejo の連携状態を取得できませんでした',
      message: '連携の処理中にエラーが発生しました',
    },
    {
      host: 'GitLab',
      state: { gitlab: { connected: false, integrationStatus: 500 } },
      callback: { gitlabCallbackError: 'authorization_denied' },
      statusError: 'GitLab の連携状態を取得できませんでした',
      message: 'GitLab での確認を完了できませんでした',
    },
  ])(
    '$host の状態取得に失敗しても callback の理由を出し、再試行の後も残す',
    async ({ state, callback, statusError, message }) => {
      const mock: MockState = { connected: false, ...state };
      stubFetch(mock);
      vi.useFakeTimers();
      mountSection(callback);
      // Forgejo・GitLab の状態取得は 3 回やり直してから失敗になる（1 + 2 + 4 秒）
      await vi.advanceTimersByTimeAsync(8_000);
      vi.useRealTimers();
      await flushPromises();

      expect(document.body.textContent).toContain(statusError);
      expect(document.body.textContent).toContain(message);
      expect(window.location.search).not.toContain('_error');

      mock.integrationStatus = undefined;
      if (mock.forgejo) mock.forgejo.integrationStatus = undefined;
      if (mock.gitlab) mock.gitlab.integrationStatus = undefined;
      clickBodyButton('再試行');
      await flushPromises();

      expect(document.body.textContent).not.toContain(statusError);
      expect(document.body.textContent).toContain(message);
    },
  );

  it('状態取得に失敗したらエラーと「再試行」を表示し、再試行で回復する', async () => {
    const state: MockState = { connected: false, integrationStatus: 500 };
    stubFetch(state);
    mountSection();
    await flushPromises();

    expect(document.body.textContent).toContain('連携状態を取得できませんでした');

    state.integrationStatus = undefined;
    clickBodyButton('再試行');
    await flushPromises();

    expect(document.body.textContent).not.toContain('連携状態を取得できませんでした');
    expect(bodyButton('連携する')).toBeTruthy();
  });

  it('API 未実装の Slack / Figma は描画しない', async () => {
    stubFetch({ connected: false });
    mountSection();
    await flushPromises();

    expect(document.body.textContent).not.toContain('Slack');
    expect(document.body.textContent).not.toContain('Figma');
  });

  /**
   * このセクションは、設定ページがテナント / プロジェクトの ID を API で解決し終わるまで
   * マウントされない。その間にハイドレーションの history 書き換えでフラグメントが落ちるため、
   * 自分で `window.location.hash` を読むと間に合わず、選択 UI が出ないまま
   * 「連携する」ボタンだけが残っていた。トークンは client entry が退避しておく。
   */
  it('ハイドレーションでフラグメントが消えていても、退避したトークンで選択 UI を出す', async () => {
    const fetchMock = stubFetch({ connected: false });
    mountSection({ stashedToken: 'select-token-1' });
    await flushPromises();

    // マウント時点で URL にトークンは残っていない
    expect(window.location.hash).toBe('');
    expect(document.body.textContent).toContain('連携するリポジトリを選択');
    expect(document.body.textContent).toContain('koyori-app/docs');

    const listCall = fetchMock.mock.calls
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.url.includes('/github/repositories'));
    expect(listCall!.headers.get('X-Github-Select-Token')).toBe('select-token-1');
  });

  /**
   * sessionStorage はプライベートモードや容量超過で書き込みが例外になる。
   * トークンは退避したあと URL から落とすので、そこで取りこぼすと復旧できない。
   */
  it('sessionStorage へ書けない環境でも、退避したトークンで選択 UI を出す', async () => {
    vi.spyOn(window.sessionStorage, 'setItem').mockImplementation(() => {
      throw new Error('QuotaExceededError');
    });
    const fetchMock = stubFetch({ connected: false });
    mountSection({ stashedToken: 'select-token-1' });
    await flushPromises();

    expect(window.location.hash).toBe('');
    expect(document.body.textContent).toContain('連携するリポジトリを選択');
    expect(document.body.textContent).toContain('koyori-app/docs');

    const listCall = fetchMock.mock.calls
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.url.includes('/github/repositories'));
    expect(listCall!.headers.get('X-Github-Select-Token')).toBe('select-token-1');
  });

  it('選択トークン付きで戻ってきたらリポジトリ一覧を出し、選んだ 1 件を連携する', async () => {
    const fetchMock = stubFetch({ connected: false });
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();

    expect(document.body.textContent).toContain('連携するリポジトリを選択');
    expect(document.body.textContent).toContain('koyori-app/docs');

    const listCall = fetchMock.mock.calls
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.url.includes('/github/repositories'));
    // トークンはクエリではなくヘッダーで送る（クエリだと backend / プロキシの
    // アクセスログに残り、フラグメントで渡した意味が無くなる）。
    expect(listCall!.url).not.toContain('select_token');
    expect(listCall!.headers.get('X-Github-Select-Token')).toBe('select-token-1');

    // 2 件目（koyori-app/docs）の「選択」を押す
    const buttons = [...document.body.querySelectorAll('button')].filter(
      (b) => b.textContent?.trim() === '選択',
    );
    expect(buttons).toHaveLength(2);
    buttons[1]!.click();
    await flushPromises();

    const connectCall = fetchMock.mock.calls
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.url.includes('/github/connect'));
    expect(connectCall).toBeTruthy();
    await expect(connectCall!.clone().json()).resolves.toEqual({
      select_token: 'select-token-1',
      repo_owner: 'koyori-app',
      repo_name: 'docs',
    });

    await flushPromises();
    expect(document.body.textContent).not.toContain('連携するリポジトリを選択');
    expect(document.body.textContent).toContain('koyori-app/koyori');
  });

  it('選択トークンが切れていたら理由を出し、未連携表示に戻る', async () => {
    stubFetch({ connected: false, repositoriesStatus: 400 });
    mountSection({ selectToken: 'expired-token' });
    await flushPromises();

    expect(document.body.textContent).toContain('選択の有効期限が切れました');
    // 期限切れに再試行は無意味なのでボタンは出さない
    expect(bodyButton('再試行')).toBeUndefined();
    expect(bodyButton('連携する')).toBeTruthy();
  });

  it('連携が 4xx でもトークンが生きていれば一覧を取り直して選び直させる', async () => {
    stubFetch({ connected: false, connectStatus: 400 });
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();

    clickSelectButton(0);
    await flushPromises();

    expect(document.body.textContent).toContain('このリポジトリは選べませんでした');
    expect(document.body.textContent).toContain('koyori-app/koyori');
  });

  it('連携が 4xx でトークンも切れていたら期限切れとして畳む', async () => {
    const state: MockState = { connected: false, connectStatus: 400 };
    stubFetch(state);
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();

    // 連携要求と同時にトークンが失効した状況
    state.repositoriesStatus = 400;
    clickSelectButton(0);
    await flushPromises();

    expect(document.body.textContent).toContain('選択の有効期限が切れました');
    expect(bodyButton('連携する')).toBeTruthy();
  });

  it('連携が 5xx なら選択 UI を残してエラーを表示する', async () => {
    stubFetch({ connected: false, connectStatus: 500 });
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();

    clickSelectButton(0);
    await flushPromises();

    expect(document.body.textContent).toContain('リポジトリを連携できませんでした');
    expect(document.body.textContent).toContain('koyori-app/koyori');
  });

  it('一覧取得が 5xx なら選択 UI を残し、再試行で回復する', async () => {
    const state: MockState = { connected: false, repositoriesStatus: 500 };
    stubFetch(state);
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();

    expect(document.body.textContent).toContain('リポジトリ一覧を取得できませんでした');
    expect(document.body.textContent).toContain('連携するリポジトリを選択');
    // 取得失敗を「0 件」と取り違えさせない
    expect(document.body.textContent).not.toContain('選択できるリポジトリがありません');

    state.repositoriesStatus = undefined;
    clickBodyButton('再試行');
    await flushPromises();

    expect(document.body.textContent).toContain('koyori-app/docs');
  });

  it('所有者確認に落ちた場合は、アンインストールではなく入れ直しを促す', async () => {
    stubFetch({ connected: false });
    mountSection({ callbackError: 'installation_forbidden' });
    await flushPromises();

    expect(document.body.textContent).toContain('あなたのアカウントからは操作できません');
    // 一時障害やアンインストール案内と取り違えない
    expect(document.body.textContent).not.toContain('一度アンインストール');
    expect(bodyButton('連携する')).toBeTruthy();
  });

  it('ユーザー認可が無効な App では、入れ直しではなく設定の確認を促す', async () => {
    stubFetch({ connected: false });
    mountSection({ callbackError: 'installation_authorization_required' });
    await flushPromises();

    expect(document.body.textContent).toContain('管理者に設定の確認を依頼してください');
    // 所有者違い（入れ直しで直る）と取り違えない
    expect(document.body.textContent).not.toContain('もう一度インストールしてください');
  });

  it('リポジトリが多いときは入力欄で絞り込める', async () => {
    stubFetch({
      connected: false,
      repositories: [
        { owner: 'koyori-app', name: 'koyori' },
        { owner: 'koyori-app', name: 'docs' },
        { owner: 'other-org', name: 'infra' },
      ],
    });
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();

    const filter = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="リポジトリを絞り込む"]',
    );
    expect(filter).toBeTruthy();

    filter!.value = 'other-org/inf';
    filter!.dispatchEvent(new Event('input'));
    await flushPromises();

    expect(document.body.textContent).toContain('other-org/infra');
    expect(document.body.textContent).not.toContain('koyori-app/docs');

    // 一致しないときは空リストではなく理由を出す
    filter!.value = 'no-such-repo';
    filter!.dispatchEvent(new Event('input'));
    await flushPromises();
    expect(document.body.textContent).toContain('一致するリポジトリはありません');
    expect(bodyButton('選択')).toBeUndefined();
  });

  it('リポジトリ 0 件で戻された場合は理由を表示する', async () => {
    stubFetch({ connected: false });
    mountSection({ callbackError: 'no_repositories' });
    await flushPromises();

    expect(document.body.textContent).toContain('リポジトリが 1 件も含まれていません');
    expect(bodyButton('連携する')).toBeTruthy();
  });

  it('連携後にセクションを開き直しても、消費済みトークンで再取得しない（退避も消す）', async () => {
    const fetchMock = stubFetch({ connected: false });
    const { wrapper: first } = mountSection({ selectToken: 'select-token-1' });
    await flushPromises();
    clickSelectButton(0);
    await flushPromises();
    first.unmount();

    // 再マウント（セクション切り替え相当）。URL からトークンは落ちている
    expect(window.location.hash).not.toContain('github_select');
    fetchMock.mockClear();
    mountSection();
    await flushPromises();

    const refetched = fetchMock.mock.calls
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .some((req) => req.url.includes('/github/repositories'));
    expect(refetched).toBe(false);
    expect(document.body.textContent).not.toContain('選択の有効期限が切れました');
  });

  it('セクションを開き直しても、選択中のトークンは失われない', async () => {
    stubFetch({ connected: false });
    const { wrapper: first } = mountSection({ selectToken: 'select-token-1' });
    await flushPromises();
    expect(document.body.textContent).toContain('koyori-app/docs');
    first.unmount();

    // 再マウント（セクション切り替え相当）。URL にトークンは無いが選択は続けられる
    mountSection();
    await flushPromises();
    expect(document.body.textContent).toContain('koyori-app/docs');

    clickSelectButton(0);
    await flushPromises();
    expect(document.body.textContent).toContain('koyori-app/koyori');
  });

  it('セッション切れ（401）では選択トークンを捨てない', async () => {
    const state: MockState = { connected: false, repositoriesStatus: 401 };
    stubFetch(state);
    mountSection({ selectToken: 'select-token-1' });
    await flushPromises();

    expect(document.body.textContent).not.toContain('選択の有効期限が切れました');
    expect(document.body.textContent).toContain('リポジトリ一覧を取得できませんでした');

    state.repositoriesStatus = undefined;
    clickBodyButton('再試行');
    await flushPromises();
    expect(document.body.textContent).toContain('koyori-app/docs');
  });

  /**
   * projectId が変わったら連携状態も取り直す。
   *
   * vike-vue はサイドバーからのプロジェクト切り替えでこのコンポーネントを作り直さない
   * ので、setup 時の props でクエリを組むと前のプロジェクトの連携状態が残り、
   * 未連携のプロジェクトを「連携済み」と見せてしまう。
   */
  it('projectId が変わったら連携状態を取り直す', async () => {
    const OTHER_PROJECT_UUID = '00000000-0000-4000-8000-000000000020';
    const state: MockState = { connected: true };
    const fetchMock = stubFetch(state);
    const { wrapper } = mountSection();
    await flushPromises();
    expect(document.body.textContent).toContain('koyori-app/koyori');

    // 切り替え先は未連携のプロジェクト
    state.connected = false;
    await wrapper.setProps({ projectId: OTHER_PROJECT_UUID });
    await flushPromises();

    const requested = fetchMock.mock.calls
      .map(([req]) => (typeof req === 'string' ? req : req.url))
      .filter((url) => url.includes('/github/integration'));
    expect(
      requested.some((url) => url.includes(OTHER_PROJECT_UUID)),
      `切り替え後のプロジェクトへ取りに行く: ${requested.join(', ')}`,
    ).toBe(true);
    // 「を連携中」で見る。リポジトリ選択の一覧にも同じ名前が出るため
    expect(document.body.textContent).not.toContain('を連携中');
    expect(bodyButton('連携する')).toBeTruthy();
  });

  // 他のテナントで連携済みのアカウント・組織は「利用中」の候補に出ない。インストール画面へ
  // 進んでも GitHub は既存のインストールの設定画面を出すだけなので、GitHub のユーザー認可で
  // 利用者が見えるインストールを確かめ、そこから選ぶ（TASK-593）。
  describe('GitHub で確認したアカウント・組織', () => {
    it('「インストール済みのアカウント・組織を GitHub で確認」で GitHub のユーザー認可へ遷移する', async () => {
      const fetchMock = stubFetch({ connected: false });
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      mountSection();
      await flushPromises();

      clickBodyButton('連携する');
      await flushPromises();
      expect(document.body.textContent).toContain(
        '他のテナントで連携済みのアカウント・組織は、GitHub',
      );
      expect(assignSpy).not.toHaveBeenCalled();

      clickBodyButton(AUTHORIZE_BUTTON);
      await flushPromises();

      const [authorizeCall] = requestsTo(fetchMock, '/github/authorize');
      expect(authorizeCall!.url).toContain(`/tenants/${TENANT_UUID}/projects/${PROJECT_UUID}/`);
      expect(assignSpy).toHaveBeenCalledWith(AUTHORIZE_URL);
      // インストール画面の URL は取りに行かない
      expect(requestsTo(fetchMock, '/github/install')).toHaveLength(0);
    });

    it('確認画面の URL の取得に失敗したらエラーを表示し、再度押せる', async () => {
      stubFetch({ connected: false, authorizeStatus: 500 });
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      mountSection();
      await flushPromises();

      clickBodyButton('連携する');
      await flushPromises();
      clickBodyButton(AUTHORIZE_BUTTON);
      await flushPromises();

      expect(document.body.textContent).toContain('GitHub の確認画面の URL を取得できませんでした');
      expect(assignSpy).not.toHaveBeenCalled();
      expect(bodyButton(AUTHORIZE_BUTTON)?.disabled).toBe(false);
    });

    it('認可トークンを持って戻ると、候補をヘッダー付きで取得して表示し、URL からトークンを落とす', async () => {
      const fetchMock = stubFetch({ connected: false });
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      const [listCall] = requestsTo(fetchMock, '/github/authorized-installations');
      expect(listCall!.headers.get('X-Github-Authorize-Token')).toBe(AUTHORIZE_TOKEN);
      // トークンはクエリに載せない
      expect(listCall!.url).not.toContain(AUTHORIZE_TOKEN);
      expect(window.location.hash).toBe('');
      expect(document.body.textContent).toContain('GitHub で確認したアカウント・組織');
      expect(document.body.textContent).toContain('other-tenant-org');
      expect(bodyButton('これを使う')).toBeTruthy();
    });

    it('候補を選ぶと選択トークンを受け取り、リポジトリ選択 → 接続へ進む', async () => {
      const fetchMock = stubFetch({ connected: false });
      const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      clickBodyButton('これを使う');
      await flushPromises();

      const [selectCall] = requestsTo(fetchMock, '/github/authorized-installations/select');
      expect(await selectCall!.clone().json()).toEqual({
        authorize_token: AUTHORIZE_TOKEN,
        candidate_id: AUTHORIZED_CANDIDATE.candidate_id,
      });
      const [repositoriesCall] = requestsTo(fetchMock, '/github/repositories');
      expect(repositoriesCall!.headers.get('X-Github-Select-Token')).toBe(AUTHORIZED_SELECT_TOKEN);
      expect(document.body.textContent).toContain('koyori-app/docs');

      clickSelectButton(1);
      await flushPromises();

      const [connectCall] = requestsTo(fetchMock, '/github/connect');
      expect(await connectCall!.clone().json()).toEqual({
        select_token: AUTHORIZED_SELECT_TOKEN,
        repo_owner: 'koyori-app',
        repo_name: 'docs',
      });
      expect(document.body.textContent).toContain('を連携中');
      // 連携が済んだら認可トークンも捨てる
      expect(takeAuthorizeToken(PROJECT_UUID)).toBeNull();
      expect(document.body.textContent).not.toContain('GitHub で確認したアカウント・組織');
      expect(assignSpy).not.toHaveBeenCalled();
    });

    // 連携済みのプロジェクトでも、インストール画面から戻った人が GitHub のユーザー認可へ
    // 回されることがある（プロジェクトの Admin だけの人）。認可トークン付きで着地する。
    it('連携済みでも、認可トークンを持って戻ると候補を出し、選ぶとリポジトリ選択へ進む', async () => {
      const fetchMock = stubFetch({ connected: true });
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      expect(document.body.textContent).toContain('GitHub で確認したアカウント・組織');
      expect(document.body.textContent).toContain('other-tenant-org');

      clickBodyButton('これを使う');
      await flushPromises();

      const [selectCall] = requestsTo(fetchMock, '/github/authorized-installations/select');
      expect(await selectCall!.clone().json()).toEqual({
        authorize_token: AUTHORIZE_TOKEN,
        candidate_id: AUTHORIZED_CANDIDATE.candidate_id,
      });
      const [repositoriesCall] = requestsTo(fetchMock, '/github/repositories');
      expect(repositoriesCall!.headers.get('X-Github-Select-Token')).toBe(AUTHORIZED_SELECT_TOKEN);
      expect(document.body.textContent).toContain('koyori-app/docs');
    });

    it.each([400, 403])(
      '候補の取得が %i なら認可トークンを捨て、期限切れを伝えてやり直しの入口を出す',
      async (status) => {
        stubFetch({ connected: false, authorizedInstallationsStatus: status });
        mountSection({ authorizeToken: AUTHORIZE_TOKEN });
        await flushPromises();

        expect(document.body.textContent).toContain(AUTHORIZE_EXPIRED);
        expect(takeAuthorizeToken(PROJECT_UUID)).toBeNull();
        expect(bodyButton('再試行')).toBeUndefined();
        // 案内しているボタンが押せる状態で出ている
        expect(bodyButton(AUTHORIZE_BUTTON)).toBeTruthy();
      },
    );

    it('候補の取得が一時障害ならトークンを捨てず、再試行で取り直せる', async () => {
      const state: MockState = { connected: false, authorizedInstallationsStatus: 503 };
      const fetchMock = stubFetch(state);
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      expect(document.body.textContent).toContain(
        'GitHub で確認したアカウント・組織を取得できませんでした',
      );
      expect(takeAuthorizeToken(PROJECT_UUID)).toBe(AUTHORIZE_TOKEN);

      state.authorizedInstallationsStatus = undefined;
      clickBodyButton('再試行');
      await flushPromises();

      expect(requestsTo(fetchMock, '/github/authorized-installations')).toHaveLength(2);
      expect(document.body.textContent).toContain('other-tenant-org');
      expect(document.body.textContent).not.toContain('取得できませんでした');
    });

    it('選択が 400 なら認可トークンを捨て、期限切れを伝える', async () => {
      stubFetch({ connected: false, authorizedSelectStatus: 400 });
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      clickBodyButton('これを使う');
      await flushPromises();

      expect(document.body.textContent).toContain(AUTHORIZE_EXPIRED);
      expect(takeAuthorizeToken(PROJECT_UUID)).toBeNull();
      expect(bodyButton('これを使う')).toBeUndefined();
      expect(document.body.textContent).not.toContain('連携するリポジトリを選択');
    });

    it('選択が 403（forbidden）なら 400 と同じく期限切れとして扱う', async () => {
      stubFetch({
        connected: false,
        authorizedSelectStatus: 403,
        authorizedSelectMessage: 'forbidden',
      });
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      clickBodyButton('これを使う');
      await flushPromises();

      expect(document.body.textContent).toContain(AUTHORIZE_EXPIRED);
      expect(takeAuthorizeToken(PROJECT_UUID)).toBeNull();
    });

    it('選択が 403（管理者権限が足りない）なら理由を伝え、トークンと候補は残す', async () => {
      stubFetch({
        connected: false,
        authorizedSelectStatus: 403,
        authorizedSelectMessage: 'github-installation-admin-required',
      });
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      clickBodyButton('これを使う');
      await flushPromises();

      expect(document.body.textContent).toContain(
        'GitHub App が見えるすべてのリポジトリの管理者権限が必要です',
      );
      expect(document.body.textContent).not.toContain(AUTHORIZE_EXPIRED);
      expect(takeAuthorizeToken(PROJECT_UUID)).toBe(AUTHORIZE_TOKEN);
      expect(bodyButton('これを使う')?.disabled).toBe(false);
      expect(document.body.textContent).not.toContain('連携するリポジトリを選択');
    });

    it('選択が 409 ならリポジトリが無いことを伝え、トークンは残す', async () => {
      stubFetch({
        connected: false,
        authorizedSelectStatus: 409,
        authorizedSelectMessage: 'github-installation-no-repositories',
      });
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      clickBodyButton('これを使う');
      await flushPromises();

      expect(document.body.textContent).toContain(
        'このインストールにはリポジトリが 1 件も含まれていません',
      );
      expect(takeAuthorizeToken(PROJECT_UUID)).toBe(AUTHORIZE_TOKEN);
    });

    it('選択が 409（全件を確認できない）ならその理由を伝え、トークンは残す', async () => {
      stubFetch({
        connected: false,
        authorizedSelectStatus: 409,
        authorizedSelectMessage: 'github-installation-repositories-incomplete',
      });
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      clickBodyButton('これを使う');
      await flushPromises();

      expect(document.body.textContent).toContain(
        'このインストールのリポジトリを全件確認できませんでした',
      );
      expect(document.body.textContent).not.toContain('リポジトリが 1 件も含まれていません');
      expect(takeAuthorizeToken(PROJECT_UUID)).toBe(AUTHORIZE_TOKEN);
      expect(document.body.textContent).not.toContain('連携するリポジトリを選択');
    });

    it('選択が 410 なら GitHub App が削除されていることを伝える', async () => {
      stubFetch({ connected: false, authorizedSelectStatus: 410 });
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      clickBodyButton('これを使う');
      await flushPromises();

      expect(document.body.textContent).toContain(
        'このアカウント・組織では GitHub App が削除されています',
      );
      expect(takeAuthorizeToken(PROJECT_UUID)).toBe(AUTHORIZE_TOKEN);
    });

    it('選択が一時障害ならトークンを捨てず、同じ候補を選び直せる', async () => {
      const state: MockState = { connected: false, authorizedSelectStatus: 502 };
      stubFetch(state);
      mountSection({ authorizeToken: AUTHORIZE_TOKEN });
      await flushPromises();

      clickBodyButton('これを使う');
      await flushPromises();

      expect(document.body.textContent).toContain(
        'このアカウント・組織を選べませんでした。もう一度お試しください。',
      );
      expect(takeAuthorizeToken(PROJECT_UUID)).toBe(AUTHORIZE_TOKEN);

      state.authorizedSelectStatus = undefined;
      clickBodyButton('これを使う');
      await flushPromises();

      expect(document.body.textContent).toContain('連携するリポジトリを選択');
      expect(document.body.textContent).not.toContain('選べませんでした');
    });

    it.each([
      ['authorization_denied', 'GitHub での確認を完了できませんでした'],
      ['no_installations', 'あなたの GitHub アカウントから使えるインストールがありません'],
    ])('callback の理由 %s を文言にする', async (reason, message) => {
      stubFetch({ connected: false });
      mountSection({ callbackError: reason });
      await flushPromises();

      expect(document.body.textContent).toContain(message);
      expect(window.location.search).not.toContain('github_error');
    });
  });
});

describe('Forgejo の連携カード', () => {
  /** Forgejo のカードの中のボタン（GitHub のカードにも同じラベルがある） */
  function forgejoButton(label: string) {
    const card = [...document.body.querySelectorAll('p')]
      .find((p) => p.textContent?.trim() === 'Forgejo')
      ?.closest('.rounded-\\[10px\\]');
    return [...(card?.querySelectorAll('button') ?? [])].find(
      (b) => b.textContent?.trim() === label,
    );
  }

  it('Forgejo を設定していない環境（404）ではカードを出さない', async () => {
    stubFetch({ connected: false });
    mountSection();
    await flushPromises();

    expect(document.body.textContent).toContain('GitHub');
    expect(document.body.textContent).not.toContain('Forgejo');
    expect(document.body.textContent).not.toContain('連携状態を取得できませんでした');
  });

  it.each([
    { label: '404（旧未設定応答）', status: 404, message: undefined, githubError: false },
    {
      label: '503 feature-disabled（未設定）',
      status: 503,
      message: 'feature-disabled',
      githubError: false,
    },
    {
      label: '503 その他（一時障害）',
      status: 503,
      message: 'service-unavailable',
      githubError: true,
    },
    {
      label: '500 feature-disabled（サーバー障害）',
      status: 500,
      message: 'feature-disabled',
      githubError: true,
    },
    { label: '500（サーバー障害）', status: 500, message: undefined, githubError: true },
  ])(
    'GitHub の取得が $label でも Forgejo のカードを出す',
    async ({ status, message, githubError }) => {
      const state: MockState = {
        connected: false,
        integrationStatus: status,
        integrationMessage: message,
        forgejo: { connected: false },
      };
      stubFetch(state);
      mountSection();
      await flushPromises();

      const githubCard = () =>
        [...document.body.querySelectorAll('p')]
          .find((p) => p.textContent?.trim() === 'GitHub')
          ?.closest('.rounded-\\[10px\\]');

      expect(forgejoButton('連携する')).toBeTruthy();
      expect(document.body.textContent?.includes('連携状態を取得できませんでした')).toBe(
        githubError,
      );
      if (githubError) {
        expect(bodyButton('再試行')).toBeTruthy();
        state.integrationStatus = undefined;
        state.integrationMessage = undefined;
        clickBodyButton('再試行');
        await flushPromises();
        expect(document.body.textContent).not.toContain('連携状態を取得できませんでした');
        expect(githubCard()).toBeTruthy();
      } else {
        expect(githubCard()).toBeUndefined();
        expect(bodyButton('再試行')).toBeUndefined();
      }
    },
  );

  it('「連携する」でインスタンスを渡して Forgejo の認可画面へ進む', async () => {
    const fetchMock = stubFetch({ connected: false, forgejo: { connected: false } });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection();
    await flushPromises();

    forgejoButton('連携する')!.click();
    await flushPromises();

    const [call] = requestsTo(fetchMock, '/forgejo/authorize');
    expect(new URL(call!.url, 'http://localhost').searchParams.get('instance_url')).toBe(
      FORGEJO_URL,
    );
    expect(assignSpy).toHaveBeenCalledWith(FORGEJO_AUTHORIZE_URL);
  });

  it('callback から戻ったら選択トークンでリポジトリを選び、ヘッダーで送って連携する', async () => {
    const forgejo: ForgejoMock = { connected: false };
    const fetchMock = stubFetch({ connected: false, forgejo });
    window.history.replaceState({}, '', '/settings#forgejo_select=fj-token');
    stashSelectTokenFromUrl();
    mountSection();
    await flushPromises();

    expect(document.body.textContent).toContain('org/app');
    const [list] = requestsTo(fetchMock, '/forgejo/repositories');
    expect(list!.headers.get('X-Forgejo-Select-Token')).toBe('fj-token');
    expect(list!.url).not.toContain('fj-token');

    clickSelectButton(0);
    await flushPromises();

    const [connect] = requestsTo(fetchMock, '/forgejo/connect');
    expect(await connect!.json()).toEqual({
      select_token: 'fj-token',
      repo_owner: 'org',
      repo_name: 'app',
    });
    expect(document.body.textContent).toContain(`${FORGEJO_URL}/org/app を連携中`);
  });

  it('Bot が書き込めないリポジトリは案内を出し、選び直せる', async () => {
    stubFetch({
      connected: false,
      forgejo: {
        connected: false,
        connectError: { status: 409, message: 'forgejo-bot-access-missing' },
      },
    });
    window.history.replaceState({}, '', '/settings#forgejo_select=fj-token');
    stashSelectTokenFromUrl();
    mountSection();
    await flushPromises();

    clickSelectButton(0);
    await flushPromises();

    expect(document.body.textContent).toContain(
      'Bot アカウントをこのリポジトリに書き込み権限で招いてから',
    );
    // トークンは捨てず、一覧はそのまま
    expect(document.body.textContent).toContain('org/app');
  });

  it('callback の内部の失敗を文言にし、URL から落とす', async () => {
    stubFetch({ connected: false, forgejo: { connected: false } });
    mountSection({ forgejoCallbackError: 'internal_error' });
    await flushPromises();

    expect(document.body.textContent).toContain('連携の処理中にエラーが発生しました');
    expect(window.location.search).not.toContain('forgejo_error');
  });

  it('片方と連携中なら、もう片方の「連携する」を押せず理由を出す', async () => {
    stubFetch({ connected: true, forgejo: { connected: false } });
    mountSection();
    await flushPromises();

    expect(forgejoButton('連携する')!.disabled).toBe(true);
    expect(document.body.textContent).toContain(
      'GitHub と連携中です。Forgejo に切り替えるには、先に GitHub の連携を解除してください。',
    );
  });

  it('Forgejo と連携中なら GitHub の「連携する」を押せない', async () => {
    stubFetch({ connected: false, forgejo: { connected: true } });
    mountSection();
    await flushPromises();

    const github = [...document.body.querySelectorAll('button')].filter(
      (b) => b.textContent?.trim() === '連携する',
    );
    expect(github).toHaveLength(1);
    expect(github[0]!.disabled).toBe(true);
    expect(document.body.textContent).toContain('Forgejo と連携中です');
  });

  it('連携中なら「Issue を取り込む」で POST /forgejo/import を呼び、開始を伝えてしばらく塞ぐ', async () => {
    const fetchMock = stubFetch({ connected: false, forgejo: { connected: true } });
    mountSection();
    await flushPromises();

    forgejoButton('Issue を取り込む')!.click();
    await flushPromises();

    expect(requestsTo(fetchMock, '/forgejo/import').map((r) => r.method)).toEqual(['POST']);
    expect(requestsTo(fetchMock, '/github/import')).toHaveLength(0);
    expect(document.body.textContent).toContain('Issue の取り込みを開始しました');
    expect(forgejoButton('取り込み中…')!.disabled).toBe(true);
  });

  it('同じ owner/name の別の instance へ繋ぎ直されたら、取り込みの表示と待ちを捨てる', async () => {
    const forgejo: ForgejoMock = { connected: true };
    stubFetch({ connected: false, forgejo });
    const { queryClient } = mountSection();
    await flushPromises();

    forgejoButton('Issue を取り込む')!.click();
    await flushPromises();
    expect(document.body.textContent).toContain('Issue の取り込みを開始しました');

    forgejo.hostUrl = 'https://other.example.org';
    await queryClient.refetchQueries();
    await flushPromises();

    expect(document.body.textContent).not.toContain('Issue の取り込みを開始しました');
    expect(forgejoButton('Issue を取り込む')!.disabled).toBe(false);
  });

  it('取り込みが実行中（409）ならその旨を出す', async () => {
    stubFetch({ connected: false, forgejo: { connected: true, importStatus: 409 } });
    mountSection();
    await flushPromises();

    forgejoButton('Issue を取り込む')!.click();
    await flushPromises();

    expect(document.body.textContent).toContain('Issue の取り込みは既に実行中です');
    expect(forgejoButton('Issue を取り込む')!.disabled).toBe(false);
  });

  it('解除のダイアログで Webhook が残りうることを伝え、解除する', async () => {
    const forgejo: ForgejoMock = { connected: true };
    const fetchMock = stubFetch({ connected: false, forgejo });
    mountSection();
    await flushPromises();

    forgejoButton('連携を解除')!.click();
    await flushPromises();
    expect(openDialog()?.textContent).toContain('Forgejo 側に Webhook が残ることがあります');

    clickBodyButton('解除する');
    await flushPromises();
    expect(requestsTo(fetchMock, '/forgejo/integration').map((r) => r.method)).toContain('DELETE');
    expect(forgejoButton('連携する')).toBeTruthy();
  });
});

describe('GitLab の連携カード', () => {
  /** GitLab のカードの中のボタン（ほかのカードにも同じラベルがある） */
  function gitlabButton(label: string) {
    const card = [...document.body.querySelectorAll('p')]
      .find((p) => p.textContent?.trim() === 'GitLab')
      ?.closest('.rounded-\\[10px\\]');
    return [...(card?.querySelectorAll('button') ?? [])].find(
      (b) => b.textContent?.trim() === label,
    );
  }

  function returnWithSelectToken() {
    window.history.replaceState({}, '', '/settings#gitlab_select=gl-token');
    stashSelectTokenFromUrl();
  }

  it('GitLab を設定していない環境（404）ではカードを出さない', async () => {
    stubFetch({ connected: false });
    mountSection();
    await flushPromises();

    expect(document.body.textContent).toContain('GitHub');
    expect(document.body.textContent).not.toContain('GitLab');
    expect(document.body.textContent).not.toContain('連携状態を取得できませんでした');
  });

  it('「連携する」でインスタンスを渡して GitLab の認可画面へ進む', async () => {
    const fetchMock = stubFetch({ connected: false, gitlab: { connected: false } });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection();
    await flushPromises();

    gitlabButton('連携する')!.click();
    await flushPromises();

    const [call] = requestsTo(fetchMock, '/gitlab/authorize');
    expect(new URL(call!.url, 'http://localhost').searchParams.get('instance_url')).toBe(
      GITLAB_URL,
    );
    expect(assignSpy).toHaveBeenCalledWith(GITLAB_AUTHORIZE_URL);
  });

  it('callback から戻ったら選択トークンをヘッダーで送ってプロジェクトを選び、id で連携する', async () => {
    const gitlab: GitlabMock = { connected: false };
    const fetchMock = stubFetch({ connected: false, gitlab });
    returnWithSelectToken();
    mountSection();
    await flushPromises();

    expect(document.body.textContent).toContain('group/sub/app');
    const [list] = requestsTo(fetchMock, '/gitlab/projects');
    expect(list!.headers.get('X-Gitlab-Select-Token')).toBe('gl-token');
    expect(list!.url).not.toContain('gl-token');

    clickSelectButton(0);
    await flushPromises();

    const [connect] = requestsTo(fetchMock, '/gitlab/connect');
    expect(await connect!.json()).toEqual({ select_token: 'gl-token', project_id: 42 });
    expect(document.body.textContent).toContain(`${GITLAB_URL}/group/sub/app を連携中`);
    expect(gitlabButton('Issue を取り込む')).toBeTruthy();
  });

  it.each([
    ['gitlab-project-maintainer-required', 403, 'Maintainer 以上の権限が必要です'],
    ['gitlab-bot-access-missing', 409, 'Developer 以上の役で招いてから'],
    ['gitlab-version-unsupported', 409, 'GitLab 19.1 以降に更新してください'],
    ['gitlab-signing-token-unsupported', 409, 'Webhook の署名に対応していません'],
    ['gitlab-webhook-rejected', 409, 'private の address への Webhook を断ります'],
    ['gitlab-project-path-unsupported', 400, 'パスには対応していません'],
    ['integration-already-connected', 409, '別のホストと連携しています'],
  ])('連携の拒否 %s は理由を出し、トークンを捨てずに選び直せる', async (message, status, text) => {
    stubFetch({
      connected: false,
      gitlab: { connected: false, connectError: { status, message } },
    });
    returnWithSelectToken();
    mountSection();
    await flushPromises();

    clickSelectButton(0);
    await flushPromises();

    expect(document.body.textContent).toContain(text);
    // 一覧はそのまま残る
    expect(document.body.textContent).toContain('group/sub/app');
  });

  it('理由の無い 400 はトークンの期限切れとして畳む', async () => {
    stubFetch({
      connected: false,
      gitlab: { connected: false, connectError: { status: 400, message: 'bad-request' } },
    });
    returnWithSelectToken();
    mountSection();
    await flushPromises();

    clickSelectButton(0);
    await flushPromises();

    expect(document.body.textContent).toContain('選択の有効期限が切れました');
    expect(document.body.textContent).not.toContain('group/sub/app');
  });

  it('callback の失敗の理由を出し、URL から落とす', async () => {
    stubFetch({ connected: false, gitlab: { connected: false } });
    mountSection({ gitlabCallbackError: 'gitlab_unavailable' });
    await flushPromises();

    expect(document.body.textContent).toContain('GitLab と通信できませんでした');
    expect(window.location.search).not.toContain('gitlab_error');
  });

  it.each([
    ['internal_error', '連携の処理中にエラーが発生しました'],
    ['forbidden', 'この操作を行う権限がありません'],
  ])('callback の理由 %s を文言にする', async (reason, message) => {
    stubFetch({ connected: false, gitlab: { connected: false } });
    mountSection({ gitlabCallbackError: reason });
    await flushPromises();

    expect(document.body.textContent).toContain(message);
  });

  it('ほかのホストと連携中なら GitLab の「連携する」を押せず理由を出す', async () => {
    stubFetch({ connected: true, gitlab: { connected: false } });
    mountSection();
    await flushPromises();

    expect(gitlabButton('連携する')!.disabled).toBe(true);
    expect(document.body.textContent).toContain(
      '別のホストと連携中です。GitLab に切り替えるには、先にその連携を解除してください。',
    );
  });

  it('GitLab と連携中なら GitHub の「連携する」を押せない', async () => {
    stubFetch({ connected: false, gitlab: { connected: true } });
    mountSection();
    await flushPromises();

    const github = [...document.body.querySelectorAll('button')].filter(
      (b) => b.textContent?.trim() === '連携する',
    );
    expect(github).toHaveLength(1);
    expect(github[0]!.disabled).toBe(true);
    expect(document.body.textContent).toContain('GitLab と連携中です');
  });

  it('連携を変えられない人は「連携する」も「連携を解除」も押せない', async () => {
    stubFetch({ connected: false, gitlab: { connected: false, canManage: false } });
    mountSection();
    await flushPromises();
    expect(gitlabButton('連携する')!.disabled).toBe(true);
  });

  it('「Issue を取り込む」で POST /gitlab/import を呼び、開始を伝えてしばらく塞ぐ', async () => {
    const fetchMock = stubFetch({ connected: false, gitlab: { connected: true } });
    mountSection();
    await flushPromises();

    gitlabButton('Issue を取り込む')!.click();
    await flushPromises();

    expect(requestsTo(fetchMock, '/gitlab/import').map((r) => r.method)).toEqual(['POST']);
    expect(document.body.textContent).toContain('Issue の取り込みを開始しました');
    expect(gitlabButton('取り込み中…')!.disabled).toBe(true);
  });

  it.each([
    [409, 'Issue の取り込みは既に実行中です'],
    [500, 'Issue の取り込みを開始できませんでした'],
  ])('取り込みの開始が %s なら理由を出して押し直せる', async (importStatus, text) => {
    stubFetch({ connected: false, gitlab: { connected: true, importStatus } });
    mountSection();
    await flushPromises();

    gitlabButton('Issue を取り込む')!.click();
    await flushPromises();

    expect(document.body.textContent).toContain(text);
    expect(gitlabButton('Issue を取り込む')!.disabled).toBe(false);
  });

  it('連携を変えられない人は「Issue を取り込む」を押せない', async () => {
    stubFetch({ connected: false, gitlab: { connected: true, canManage: false } });
    mountSection();
    await flushPromises();
    expect(gitlabButton('Issue を取り込む')!.disabled).toBe(true);
  });

  it('解除のダイアログで Webhook を消す旨を伝え、解除する', async () => {
    const gitlab: GitlabMock = { connected: true };
    const fetchMock = stubFetch({ connected: false, gitlab });
    mountSection();
    await flushPromises();

    gitlabButton('連携を解除')!.click();
    await flushPromises();
    expect(openDialog()?.textContent).toContain('GitLab 側の Webhook は解除のときに消します');

    clickBodyButton('解除する');
    await flushPromises();
    expect(requestsTo(fetchMock, '/gitlab/integration').map((r) => r.method)).toContain('DELETE');
    expect(gitlabButton('連携する')).toBeTruthy();
    expect(document.body.textContent).not.toContain('Webhook を消せなかった');
  });

  /** 残った Webhook の案内（無ければ null） */
  function leftWebhookNotice() {
    return (
      [...document.body.querySelectorAll('[role="alert"]')].find((el) =>
        el.textContent?.includes('GitLab 側に Webhook が残っています'),
      ) ?? null
    );
  }

  it('Webhook を消せなかった解除では、どこのどれを消すかと、GitLab で確かめて消す道を出す', async () => {
    const gitlab: GitlabMock = { connected: true, webhookRemoved: false };
    const fetchMock = stubFetch({ connected: false, gitlab });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection();
    await flushPromises();
    expect(leftWebhookNotice()).toBeNull();

    gitlabButton('連携を解除')!.click();
    await flushPromises();
    clickBodyButton('解除する');
    await flushPromises();

    const notice = leftWebhookNotice();
    expect(notice?.textContent).toContain(`${GITLAB_URL}/group/sub/app`);
    expect(notice?.textContent).toContain(LEFT_WEBHOOK.webhook_url);
    const remove = [...(notice?.querySelectorAll('button') ?? [])].find(
      (b) => b.textContent?.trim() === 'GitLab で確かめて Webhook を消す',
    );
    remove!.click();
    await flushPromises();
    // 消す先は送らない（backend の控えで決める）
    const authorize = requestsTo(fetchMock, '/gitlab/left-webhook/authorize');
    expect(authorize).toHaveLength(1);
    expect(new URL(authorize[0]!.url, 'http://localhost').search).toBe('');
    expect(assignSpy).toHaveBeenCalledWith(GITLAB_AUTHORIZE_URL);
  });

  it('消す先を記録できなかった解除でも、解除の応答から手で消す場所を出す', async () => {
    const gitlab: GitlabMock = {
      connected: true,
      webhookRemoved: false,
      leftWebhookRecorded: false,
    };
    const fetchMock = stubFetch({ connected: false, gitlab });
    mountSection();
    await flushPromises();

    gitlabButton('連携を解除')!.click();
    await flushPromises();
    clickBodyButton('解除する');
    await flushPromises();

    expect(requestsTo(fetchMock, '/gitlab/integration').map((r) => r.method)).toContain('DELETE');
    const notice = leftWebhookNotice();
    expect(notice?.textContent).toContain(`${GITLAB_URL}/group/sub/app`);
    expect(notice?.textContent).toContain('設定（Webhooks）');
    expect(notice?.textContent).toContain('画面を読み直すと消えます');
    // 記録が無いので、GitLab で確かめて消す道は出さない
    expect(notice?.querySelector('button')).toBeNull();
    expect(gitlabButton('連携する')).toBeTruthy();
  });

  it('読み直しても、残った Webhook の案内を出し続ける', async () => {
    stubFetch({ connected: false, gitlab: { connected: false, leftWebhook: LEFT_WEBHOOK } });
    mountSection();
    await flushPromises();
    expect(leftWebhookNotice()?.textContent).toContain(LEFT_WEBHOOK.webhook_url);
    expect(gitlabButton('連携する')).toBeTruthy();
  });

  it('Webhook を消して戻ったら伝え、URL から印を落とす', async () => {
    stubFetch({ connected: false, gitlab: { connected: false } });
    mountSection({ gitlabWebhook: 'removed' });
    await flushPromises();
    expect(document.body.textContent).toContain('GitLab の Webhook を消しました');
    expect(leftWebhookNotice()).toBeNull();
    expect(window.location.search).not.toContain('gitlab_webhook');
  });

  it('利用者の権限でも消せなかったら、理由と案内を出す', async () => {
    stubFetch({ connected: false, gitlab: { connected: false, leftWebhook: LEFT_WEBHOOK } });
    mountSection({ gitlabCallbackError: 'webhook_not_removed' });
    await flushPromises();
    expect(document.body.textContent).toContain('GitLab の Webhook を消せませんでした');
    expect(leftWebhookNotice()).not.toBeNull();
    expect(document.body.textContent).not.toContain('GitLab の Webhook を消しました');
  });

  it('消す道の URL を取れなければ、理由を出して遷移しない', async () => {
    const gitlab: GitlabMock = { connected: false, leftWebhook: LEFT_WEBHOOK };
    stubFetch({ connected: false, gitlab });
    const assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    mountSection();
    await flushPromises();
    gitlab.leftWebhook = null;
    [...(leftWebhookNotice()?.querySelectorAll('button') ?? [])][0]!.click();
    await flushPromises();
    expect(document.body.textContent).toContain('GitLab の確認画面の URL を取得できませんでした');
    expect(assignSpy).not.toHaveBeenCalled();
  });
});
