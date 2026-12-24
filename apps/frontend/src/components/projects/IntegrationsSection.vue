<script setup lang="ts">
import { useQuery, useQueryClient } from '@tanstack/vue-query';
import { PhGithubLogo } from '@phosphor-icons/vue';
import { OpenApiVueQueryError } from '@koyori-app/openapi-vue-query';
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { Button, Dialog, Input } from '@koyori-app/ui-vue';
import { apiClient, fetchClient } from '@/lib/api-vue-query';
import ForgejoIntegrationCard from '@/components/projects/ForgejoIntegrationCard.vue';
import GitlabIntegrationCard from '@/components/projects/GitlabIntegrationCard.vue';
import {
  forgetAuthorizeToken as discardAuthorizeToken,
  forgetSelectToken as discardSelectToken,
  keepSelectToken,
  stashSelectTokenFromUrl,
  takeAuthorizeToken,
  takeSelectToken,
} from '@/lib/github-select-token';

const GITHUB_INTEGRATION_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/github/integration' as const;
const GITHUB_INSTALL_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/github/install' as const;
const GITHUB_REPOSITORIES_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/github/repositories' as const;
const GITHUB_CONNECT_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/github/connect' as const;
const GITHUB_IMPORT_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/github/import' as const;
const GITHUB_INSTALLATIONS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/github/installations' as const;
const GITHUB_REUSE_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/github/reuse' as const;
const GITHUB_AUTHORIZE_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/github/authorize' as const;
const GITHUB_AUTHORIZED_INSTALLATIONS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/github/authorized-installations' as const;
const GITHUB_AUTHORIZED_SELECT_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/github/authorized-installations/select' as const;
const FORGEJO_INTEGRATION_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/forgejo/integration' as const;
const GITLAB_INTEGRATION_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/gitlab/integration' as const;

/** 認可トークンが切れた（または使えなくなった）ときの案内 */
const AUTHORIZE_EXPIRED_MESSAGE =
  '確認の有効期限が切れました。もう一度「インストール済みのアカウント・組織を GitHub で確認」を押してください。';

/** 取り込み開始が成功したあと、再度押せるようになるまでの待ち時間（ミリ秒） */
const IMPORT_COOLDOWN_MS = 60_000;

const props = defineProps<{
  tenantId: string;
  projectId: string;
}>();

const queryClient = useQueryClient();

const CALLBACK_ERRORS: Record<string, string> = {
  no_repositories:
    'インストールにリポジトリが 1 件も含まれていません。GitHub 側でリポジトリを追加してから、もう一度お試しください。',
  installation_rejected:
    'このインストールでは連携できませんでした。GitHub の設定から一度アンインストールしてから、もう一度お試しください。',
  // 消えている相手にアンインストールは促せないので、installation_rejected とは分ける
  installation_gone:
    'このインストールは GitHub 側で削除されています。「別の GitHub アカウント・組織を追加」から、もう一度連携してください。',
  installation_forbidden:
    'このインストールはあなたのアカウントからは操作できません。ご自身がアクセスできるアカウントまたは Organization に、もう一度インストールしてください。',
  installation_authorization_required:
    'GitHub App の設定でユーザー認可が有効になっていないため、連携できませんでした。管理者に設定の確認を依頼してください。',
  github_unavailable: 'GitHub と通信できませんでした。時間をおいて、もう一度お試しください。',
  authorization_denied: 'GitHub での確認を完了できませんでした。もう一度お試しください。',
  no_installations:
    'あなたの GitHub アカウントから使えるインストールがありません。「別の GitHub アカウント・組織を追加」からインストールしてください。',
  integration_already_connected:
    'このプロジェクトはすでに連携しています。別のホストと連携している場合は、先にその連携を解除してください。',
  installation_missing:
    'GitHub からインストールの情報が届きませんでした。「別の GitHub アカウント・組織を追加」から、もう一度インストールしてください。',
  internal_error: '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
};
const FORGEJO_CALLBACK_ERRORS: Record<string, string> = {
  authorization_denied: 'Forgejo での確認を完了できませんでした。もう一度お試しください。',
  forgejo_unavailable: 'Forgejo と通信できませんでした。時間をおいて、もう一度お試しください。',
  internal_error: '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
};
const GITLAB_CALLBACK_ERRORS: Record<string, string> = {
  authorization_denied: 'GitLab での確認を完了できませんでした。もう一度お試しください。',
  gitlab_unavailable: 'GitLab と通信できませんでした。時間をおいて、もう一度お試しください。',
  webhook_not_removed:
    'GitLab の Webhook を消せませんでした。別の GitLab のアカウントでログインしていないか、そのプロジェクトで Maintainer 以上かを確かめるか、GitLab のプロジェクトの設定から消してください。',
  forbidden: 'この操作を行う権限がありません。プロジェクトの管理者に確認してください。',
  internal_error: '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
};

// callback が付けた値は、読んだらすぐ URL から落とす（下の clearCallbackQuery）。
// 選択トークンはフラグメントで渡ってくる（クエリだと frontend / CDN のアクセスログと
// Referer に残るため）。フラグメントはハイドレーションの history 書き換えで消えるので、
// 読み取りと退避は `@/lib/github-select-token` に寄せてある。
const selectToken = ref<string | null>(null);
const repositories = ref<{ owner: string; name: string }[]>([]);
const repositoryFilter = ref('');
const callbackError = ref<string | null>(null);
// カードは連携状態を取得できたときだけ出る。取得に失敗しても理由を出せるよう、ここで読む
const forgejoCallbackError = ref<string | null>(null);
const gitlabCallbackError = ref<string | null>(null);
const selectError = ref<string | null>(null);
const selectPending = ref(false);
const isDisconnectOpen = ref(false);
const disconnectError = ref<string | null>(null);
const installError = ref<string | null>(null);
const installPending = ref(false);
/** 同じテナントで利用中の GitHub アカウント・組織（null は「連携する」を押す前） */
const candidates = ref<{ source_integration_id: string; account_login: string }[] | null>(null);
const candidatesPending = ref(false);
const candidatesError = ref<string | null>(null);
/** 再利用を開始している候補（二重押し防止と表示用） */
const reusePendingId = ref<string | null>(null);
/** 接続の確定中。一覧の取得中（`selectPending`）とは別に持つ */
const connectPending = ref(false);
/**
 * 選択 UI の更新が走っている間は、候補の選び直しと確定を互いに止める。
 * 同時に始められると、先に終わった方の後片付け（確定後の `forgetSelectToken` など）が
 * もう一方の選択状態を消してしまう。
 */
const selectionBusy = computed(
  () =>
    selectPending.value ||
    connectPending.value ||
    reusePendingId.value !== null ||
    authorizedSelectPendingId.value !== null,
);
/**
 * 認可トークン。GitHub のユーザー認可から戻ったときに callback がフラグメントで渡す。
 * 他のテナントで連携済みのアカウント・組織は「利用中」の候補に出ないので、GitHub に
 * 利用者が見えるインストールを答えさせ、その候補をこのトークンで引く。
 */
const authorizeToken = ref<string | null>(null);
/** GitHub で確認したアカウント・組織（null は未取得） */
const authorizedInstallations = ref<{ candidate_id: string; account_login: string }[] | null>(null);
const authorizedPending = ref(false);
const authorizedError = ref<string | null>(null);
/** 選択を確かめている候補（二重押し防止と表示用） */
const authorizedSelectPendingId = ref<string | null>(null);
const authorizeError = ref<string | null>(null);
const authorizePending = ref(false);
const addAccessError = ref<string | null>(null);
const importError = ref<string | null>(null);
const importStarted = ref(false);
const importCoolingDown = ref(false);
let importCooldownTimer: ReturnType<typeof setTimeout> | null = null;

// options は computed にして props に追従させる。素のオブジェクトだと setup 時の値で
// 固定され、プロジェクトを切り替えたときに連携状態だけが前のプロジェクトのまま残る
const integrationQuery = useQuery(
  computed(() =>
    apiClient.queryOptions('get', GITHUB_INTEGRATION_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    }),
  ),
);

const disconnectMutation = apiClient.useMutation('delete', GITHUB_INTEGRATION_PATH);
const importMutation = apiClient.useMutation('post', GITHUB_IMPORT_PATH);

const integration = computed(() => integrationQuery.data.value);

function isNotFound(error: unknown): boolean {
  return error instanceof OpenApiVueQueryError && error.response?.status === 404;
}

function isGithubAppDisabled(error: unknown): boolean {
  if (isNotFound(error)) return true;
  if (!(error instanceof OpenApiVueQueryError) || error.response?.status !== 503) return false;
  const body = error.error;
  return (
    typeof body === 'object' &&
    body !== null &&
    'message' in body &&
    (body as { message?: unknown }).message === 'feature-disabled'
  );
}

// Forgejo を設定していない環境では 404 になり、カードを出さない
const forgejoQuery = useQuery(
  computed(() => ({
    ...apiClient.queryOptions('get', FORGEJO_INTEGRATION_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    }),
    retry: (count: number, error: unknown) => !isNotFound(error) && count < 3,
  })),
);
const forgejoIntegration = computed(() => forgejoQuery.data.value);
/** 連携は 1 プロジェクトに 1 つ。Forgejo と連携中なら GitHub は繋げない */
const forgejoConnected = computed(() => forgejoIntegration.value?.connected === true);

// GitLab を設定していない環境でも 404 になり、カードを出さない
const gitlabQuery = useQuery(
  computed(() => ({
    ...apiClient.queryOptions('get', GITLAB_INTEGRATION_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    }),
    retry: (count: number, error: unknown) => !isNotFound(error) && count < 3,
  })),
);
const gitlabIntegration = computed(() => gitlabQuery.data.value);
/** Forgejo か GitLab と連携中なら GitHub は繋げない */
const gitlabConnected = computed(() => gitlabIntegration.value?.connected === true);
const otherForgeConnected = computed(() => forgejoConnected.value || gitlabConnected.value);

/**
 * 連携を変えられるか。式は backend が持ち、ここでは答えだけを使う。
 * 未取得の間は変えられない側に倒す（操作のボタンはその間は出ない）。
 */
const canManage = computed(() => integration.value?.can_manage === true);

const importDisabled = computed(() => importMutation.isPending.value || importCoolingDown.value);

const importLabel = computed(() => {
  if (importMutation.isPending.value) return '開始中…';
  if (importCoolingDown.value) return '取り込み中…';
  return 'Issue を取り込む';
});

const repoFullName = computed(() => {
  const data = integration.value;
  if (!data?.connected || !data.repo_owner || !data.repo_name) return null;
  return `${data.repo_owner}/${data.repo_name}`;
});

const connectedAtLabel = computed(() => {
  const at = integration.value?.connected_at;
  if (!at) return null;
  return new Date(at).toLocaleDateString('ja-JP', {
    year: 'numeric',
    month: 'long',
    day: 'numeric',
  });
});

/** 選択トークン自体が無効になったことを示すステータスか（それ以外は一時障害扱い） */
function isSelectTokenDead(status: number) {
  return status === 400 || status === 403;
}

/** callback が付けたエラー理由を URL から落とす（リロードでエラーが蘇らない）。
 * 選択トークンのフラグメントは stashSelectTokenFromUrl が落とす。 */
function clearCallbackQuery() {
  const url = new URL(window.location.href);
  const keys = ['github_error', 'forgejo_error', 'gitlab_error'];
  if (!keys.some((key) => url.searchParams.has(key))) return;
  for (const key of keys) url.searchParams.delete(key);
  window.history.replaceState(window.history.state, '', url);
}

/**
 * 一覧取得の世代。再読み込みや候補の選び直しで次の取得が始まったら、前の応答は捨てる
 * （古いトークンの期限切れ応答が遅れて届き、新しいトークンと一覧を消さないように）。
 */
let repositoriesRequest = 0;

/** 選択トークンが切れていたら選択 UI を畳んで未連携表示に戻す */
async function loadRepositories() {
  const token = selectToken.value;
  if (!token) return;
  const request = ++repositoriesRequest;
  selectError.value = null;
  selectPending.value = true;
  try {
    // トークンはクエリではなくヘッダーに載せる。クエリだと backend とその手前の
    // プロキシのアクセスログに残り、フラグメントで渡した手当てが台無しになる。
    const { data, error, response } = await fetchClient.GET(GITHUB_REPOSITORIES_PATH, {
      params: {
        path: { tenant_id: props.tenantId, project_id: props.projectId },
        header: { 'X-Github-Select-Token': token },
      },
    });
    if (request !== repositoriesRequest) return;
    if (error || !data) {
      // 4xx はトークンが無効（期限切れ・使用済み）。それ以外は一時障害なので
      // トークンを捨てず、再試行させる。
      // トークンが無効なのは 400 / 403 のときだけ。401（セッション切れ）や
      // 5xx でトークンを捨てると、まだ使えるのにやり直しになる。
      if (isSelectTokenDead(response.status)) {
        forgetSelectToken();
        // 再利用の途中なら候補が出ているので、そこから同じものを選び直せば再開できる
        selectError.value = candidates.value
          ? '選択の有効期限が切れました。もう一度アカウント・組織を選んでください。'
          : '選択の有効期限が切れました。もう一度「連携する」を押してください。';
        return;
      }
      throw new Error('repositories-unavailable');
    }
    repositories.value = data.repositories;
  } catch {
    if (request === repositoriesRequest) selectError.value = 'リポジトリ一覧を取得できませんでした';
  } finally {
    if (request === repositoriesRequest) selectPending.value = false;
  }
}

function forgetSelectToken() {
  selectToken.value = null;
  repositories.value = [];
  repositoryFilter.value = '';
  discardSelectToken(props.projectId);
}

onMounted(() => {
  const search = new URLSearchParams(window.location.search);
  // 通常は client entry が退避済み。ここでも呼ぶのは、entry を通らずに
  // このセクションだけが立ち上がる経路（テスト・将来のマウント順の変更）の保険。
  stashSelectTokenFromUrl();
  selectToken.value = takeSelectToken(props.projectId);
  authorizeToken.value = takeAuthorizeToken(props.projectId);
  callbackError.value = CALLBACK_ERRORS[search.get('github_error') ?? ''] ?? null;
  forgejoCallbackError.value = FORGEJO_CALLBACK_ERRORS[search.get('forgejo_error') ?? ''] ?? null;
  gitlabCallbackError.value = GITLAB_CALLBACK_ERRORS[search.get('gitlab_error') ?? ''] ?? null;
  clearCallbackQuery();
  void loadRepositories();
  void loadAuthorizedInstallations();
});

/** 数百リポジトリの org でも目的のものへ辿り着けるよう、owner/name の部分一致で絞る。 */
const filteredRepositories = computed(() => {
  const keyword = repositoryFilter.value.trim().toLowerCase();
  if (!keyword) return repositories.value;
  return repositories.value.filter((repo) =>
    `${repo.owner}/${repo.name}`.toLowerCase().includes(keyword),
  );
});

async function connectRepository(owner: string, name: string) {
  if (!canManage.value) return;
  const token = selectToken.value;
  if (!token) return;
  selectError.value = null;
  connectPending.value = true;
  try {
    const { error, response } = await fetchClient.POST(GITHUB_CONNECT_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
      body: { select_token: token, repo_owner: owner, repo_name: name },
    });
    if (error) {
      if (isSelectTokenDead(response.status)) {
        // トークン切れか、その間にリポジトリが外れたか。一覧を取り直せばどちらか分かる
        // （トークンが死んでいれば loadRepositories が期限切れとして畳む）。
        await loadRepositories();
        if (selectToken.value) {
          selectError.value = 'このリポジトリは選べませんでした。別のものを選んでください。';
        }
        return;
      }
      throw new Error('connect-failed');
    }
    forgetSelectToken();
    forgetAuthorizeToken();
    authorizedError.value = null;
    candidates.value = null;
    candidatesError.value = null;
    addAccessError.value = null;
    await queryClient.invalidateQueries({ queryKey: ['get', GITHUB_INTEGRATION_PATH] });
  } catch {
    selectError.value = 'リポジトリを連携できませんでした';
  } finally {
    connectPending.value = false;
  }
}

function clearImportCooldown() {
  if (importCooldownTimer !== null) {
    clearTimeout(importCooldownTimer);
    importCooldownTimer = null;
  }
  importCoolingDown.value = false;
}

// 202 は「ジョブを積んだ」だけなので、連打すると同じ全 Issue クロールが
// その回数だけ積まれる。成功後は一定時間ボタンを塞ぐ
function startImportCooldown() {
  clearImportCooldown();
  importCoolingDown.value = true;
  importCooldownTimer = setTimeout(() => {
    importCooldownTimer = null;
    importCoolingDown.value = false;
  }, IMPORT_COOLDOWN_MS);
}

function isImportConflict(error: unknown): boolean {
  return error instanceof OpenApiVueQueryError && error.response?.status === 409;
}

onBeforeUnmount(clearImportCooldown);

function resetImportState() {
  importStarted.value = false;
  importError.value = null;
  clearImportCooldown();
}

// 解除は別タブ・別ユーザーからも起きるので、自分の解除操作ではなく連携状態の変化で捨てる。
// 表示を隠すだけだと、再連携で connected が true に戻った瞬間に前回の結果表示が戻る
watch(
  () => (integration.value?.connected ? repoFullName.value : null),
  () => resetImportState(),
);

let installGeneration = 0;

// 別タブ等で連携が完了した時点で古いインストール失敗を破棄する。
// 解除後に古いエラーが戻ることと、連携前に開始した失敗応答が遅れて表示されるのを防ぐ
watch(
  () => integration.value?.connected,
  (connected) => {
    if (connected) {
      installGeneration += 1;
      installError.value = null;
    }
  },
);

async function startInstall() {
  if (!canManage.value) return;
  const generation = installGeneration;
  installError.value = null;
  installPending.value = true;
  try {
    const { data, error } = await fetchClient.GET(GITHUB_INSTALL_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    if (error || !data) throw new Error('install-url-unavailable');
    // GitHub App のインストール画面（外部 URL）へ遷移する
    window.location.assign(data.url);
  } catch {
    if (generation === installGeneration) {
      installError.value = 'GitHub のインストール URL を取得できませんでした';
    }
    installPending.value = false;
  }
}

/**
 * 「連携する」: まず同じテナントで利用中のアカウント・組織を出す。
 * 既にインストール済みの Organization で GitHub へ進むと、GitHub の管理画面から
 * callback に戻らず連携を完了できないことがあるため、再利用は Task 内で完結させる。
 * 取得に失敗しても GitHub へは自動で転送しない。
 */
async function loadCandidates() {
  if (!canManage.value || otherForgeConnected.value) return;
  await fetchCandidates();
}

/**
 * 候補を取る。認可トークンの期限切れ（`expireAuthorizeToken`）は連携状態の取得より先に
 * 起きることがあるので、そこからはこちらを直に呼ぶ。変えられない人には API が 403 を返す。
 */
async function fetchCandidates() {
  candidatesError.value = null;
  candidatesPending.value = true;
  try {
    const { data, error } = await fetchClient.GET(GITHUB_INSTALLATIONS_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    if (error || !data) throw new Error('installations-unavailable');
    candidates.value = data.installations;
  } catch {
    candidatesError.value = '利用中の GitHub アカウント・組織を取得できませんでした';
  } finally {
    candidatesPending.value = false;
  }
}

async function reuseInstallation(sourceIntegrationId: string) {
  if (!canManage.value) return;
  candidatesError.value = null;
  selectError.value = null;
  reusePendingId.value = sourceIntegrationId;
  try {
    const { data, error, response } = await fetchClient.POST(GITHUB_REUSE_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
      body: { source_integration_id: sourceIntegrationId },
    });
    if (error || !data) {
      if (response.status === 404) {
        // 選んでいる間に再利用元の連携が解除された
        await loadCandidates();
        candidatesError.value ??=
          'このアカウント・組織は使えなくなりました。候補を読み込み直したので、もう一度選んでください。';
        return;
      }
      if (response.status === 410) {
        candidatesError.value =
          'このアカウント・組織では GitHub App が削除されています。「別の GitHub アカウント・組織を追加」から連携してください。';
        return;
      }
      throw new Error('reuse-failed');
    }
    keepSelectToken(props.projectId, data.select_token);
    selectToken.value = data.select_token;
    repositories.value = [];
    repositoryFilter.value = '';
    await loadRepositories();
  } catch {
    candidatesError.value = 'このアカウント・組織を選べませんでした。もう一度お試しください。';
  } finally {
    reusePendingId.value = null;
  }
}

/**
 * 「インストール済みのアカウント・組織を GitHub で確認」: GitHub のユーザー認可へ進む。
 * インストール済みのアカウント・組織でインストール画面へ進むと、GitHub は既存の
 * インストールの設定画面を出すだけで連携を完了できない。認可から戻ると、利用者が
 * 見えるインストールが候補に出る。
 */
async function startAuthorize() {
  if (!canManage.value) return;
  authorizeError.value = null;
  authorizePending.value = true;
  try {
    const { data, error } = await fetchClient.GET(GITHUB_AUTHORIZE_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    if (error || !data) throw new Error('authorize-url-unavailable');
    // GitHub のユーザー認可の画面（外部 URL）へ遷移する
    window.location.assign(data.url);
  } catch {
    authorizeError.value = 'GitHub の確認画面の URL を取得できませんでした';
    authorizePending.value = false;
  }
}

function forgetAuthorizeToken() {
  authorizeToken.value = null;
  authorizedInstallations.value = null;
  discardAuthorizeToken(props.projectId);
}

/**
 * 認可トークンが使えなくなった。捨てて、やり直しの入口を出す。
 * 案内するボタンは候補のパネルにあるので、まだ開いていなければ開く。
 */
function expireAuthorizeToken() {
  forgetAuthorizeToken();
  authorizedError.value = AUTHORIZE_EXPIRED_MESSAGE;
  if (!candidates.value && !candidatesPending.value) void fetchCandidates();
}

/** GitHub で確認したアカウント・組織を、認可トークンで引く */
async function loadAuthorizedInstallations() {
  const token = authorizeToken.value;
  if (!token) return;
  authorizedError.value = null;
  authorizedPending.value = true;
  try {
    // 選択トークンと同じく、クエリではなくヘッダーに載せる（アクセスログに残さない）。
    const { data, error, response } = await fetchClient.GET(GITHUB_AUTHORIZED_INSTALLATIONS_PATH, {
      params: {
        path: { tenant_id: props.tenantId, project_id: props.projectId },
        header: { 'X-Github-Authorize-Token': token },
      },
    });
    if (error || !data) {
      // トークンが無効なのは 400 / 403 のときだけ。401 や 5xx では捨てずに再試行させる。
      if (response.status === 400 || response.status === 403) {
        expireAuthorizeToken();
        return;
      }
      throw new Error('authorized-installations-unavailable');
    }
    authorizedInstallations.value = data.installations;
  } catch {
    authorizedError.value = 'GitHub で確認したアカウント・組織を取得できませんでした';
  } finally {
    authorizedPending.value = false;
  }
}

async function selectAuthorizedInstallation(candidateId: string) {
  if (!canManage.value) return;
  const token = authorizeToken.value;
  if (!token) return;
  authorizedError.value = null;
  selectError.value = null;
  authorizedSelectPendingId.value = candidateId;
  try {
    const { data, error, response } = await fetchClient.POST(GITHUB_AUTHORIZED_SELECT_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
      body: { authorize_token: token, candidate_id: candidateId },
    });
    if (error || !data) {
      const reason = (error as { message?: unknown } | undefined)?.message;
      if (response.status === 403 && reason === 'github-installation-admin-required') {
        // 利用者の権限が足りないだけで、トークンは生きている（別の候補は選べる）
        authorizedError.value =
          'このアカウント・組織を連携するには、GitHub App が見えるすべてのリポジトリの管理者権限が必要です。Organization のオーナーに連携を依頼してください。';
        return;
      }
      if (response.status === 400 || response.status === 403) {
        expireAuthorizeToken();
        return;
      }
      if (response.status === 409 && reason === 'github-installation-repositories-incomplete') {
        // リポジトリが多すぎて全件の権限を確かめられない。トークンは生きている
        authorizedError.value =
          'このインストールのリポジトリを全件確認できませんでした。リポジトリが 10,000 件を超える場合は、この方法では連携できません。';
        return;
      }
      if (response.status === 409) {
        authorizedError.value =
          'このインストールにはリポジトリが 1 件も含まれていません。GitHub 側でリポジトリを追加してから、もう一度お試しください。';
        return;
      }
      if (response.status === 410) {
        authorizedError.value =
          'このアカウント・組織では GitHub App が削除されています。「別の GitHub アカウント・組織を追加」から連携してください。';
        return;
      }
      throw new Error('authorized-select-failed');
    }
    // 以降は再利用と同じ（選択トークンでリポジトリを選ぶ）
    keepSelectToken(props.projectId, data.select_token);
    selectToken.value = data.select_token;
    repositories.value = [];
    repositoryFilter.value = '';
    await loadRepositories();
  } catch {
    // 一時障害。トークンは捨てず、同じ候補を選び直せるようにする
    authorizedError.value = 'このアカウント・組織を選べませんでした。もう一度お試しください。';
  } finally {
    authorizedSelectPendingId.value = null;
  }
}

/**
 * 目的のリポジトリが無いとき、GitHub 側でアクセス対象を足してもらう。
 * 戻りの callback には頼らず、この画面の「再読み込み」で続けられるよう別タブで開く。
 */
async function openGithubAccessSettings() {
  if (!canManage.value) return;
  addAccessError.value = null;
  // URL の取得を待ってから開くとポップアップブロックに掛かるので、先に空のタブを開いておく
  const tab = window.open('', '_blank');
  if (tab) tab.opener = null;
  try {
    const { data, error } = await fetchClient.GET(GITHUB_INSTALL_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    if (error || !data || !tab) throw new Error('install-url-unavailable');
    tab.location.href = data.url;
  } catch {
    tab?.close();
    addAccessError.value = 'GitHub の設定画面を開けませんでした';
  }
}

async function startImport() {
  if (!canManage.value) return;
  importError.value = null;
  importStarted.value = false;
  try {
    await importMutation.mutateAsync({
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    // 取り込みはジョブなので、完了は待たずに開始だけを伝える
    importStarted.value = true;
    startImportCooldown();
  } catch (error) {
    importError.value = isImportConflict(error)
      ? 'Issue の取り込みは既に実行中です'
      : 'Issue の取り込みを開始できませんでした';
  }
}

function onDisconnectOpenChange(open: boolean) {
  // 解除リクエスト進行中はダイアログを閉じない（結果の見逃し防止）
  if (!open && disconnectMutation.isPending.value) return;
  // 閉じる側は止めない（開いたままロールを外されても閉じられる）
  if (open && !canManage.value) return;
  if (open) disconnectError.value = null;
  isDisconnectOpen.value = open;
}

async function confirmDisconnect() {
  if (!canManage.value) return;
  disconnectError.value = null;
  try {
    await disconnectMutation.mutateAsync({
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    await queryClient.invalidateQueries({ queryKey: ['get', GITHUB_INTEGRATION_PATH] });
    isDisconnectOpen.value = false;
  } catch {
    disconnectError.value = '連携を解除できませんでした';
  }
}
</script>

<template>
  <div>
    <h2 class="mb-6 border-b pb-4 text-xl font-semibold">連携</h2>

    <p v-if="integrationQuery.isPending.value" role="status" class="text-sm text-muted-foreground">
      連携状態を読み込み中…
    </p>

    <!-- GitHub App を設定していない環境は 503（feature-disabled、旧 404）。GitHub の欄ごと出さない -->
    <template v-else-if="isGithubAppDisabled(integrationQuery.error.value)" />

    <div v-else-if="integrationQuery.isError.value">
      <p v-if="callbackError" role="alert" class="mb-3 text-sm text-destructive">
        {{ callbackError }}
      </p>
      <div class="flex items-center gap-3">
        <p role="alert" class="text-sm text-destructive">連携状態を取得できませんでした</p>
        <Button
          type="button"
          variant="tertiary"
          label="再試行"
          @click="() => integrationQuery.refetch()"
        />
      </div>
    </div>

    <div v-else class="flex flex-col gap-3">
      <!-- GitHub カード（Slack / Figma は API 実装後に追加） -->
      <div class="flex items-center gap-3.5 rounded-[10px] border p-4">
        <span
          class="flex size-10 shrink-0 items-center justify-center rounded-lg bg-secondary"
          aria-hidden="true"
        >
          <PhGithubLogo class="size-5" />
        </span>
        <div class="min-w-0 flex-1">
          <p class="text-sm font-medium">GitHub</p>
          <p class="mt-0.5 truncate text-xs text-muted-foreground">
            <template v-if="repoFullName">
              <span class="font-mono">{{ repoFullName }}</span> を連携中<template
                v-if="connectedAtLabel"
                >（{{ connectedAtLabel }} から）</template
              >
            </template>
            <template v-else>コミットや Pull Request をタスクに紐付けます。</template>
          </p>
        </div>
        <div v-if="integration?.connected" class="flex shrink-0 gap-2">
          <Button
            type="button"
            variant="tertiary"
            :disabled="!canManage || importDisabled"
            :label="importLabel"
            @click="startImport"
          />
          <Button
            type="button"
            variant="tertiary"
            :disabled="!canManage"
            label="連携を解除"
            @click="onDisconnectOpenChange(true)"
          />
        </div>
        <Button
          v-else
          type="button"
          class="shrink-0"
          :disabled="!canManage || candidatesPending || otherForgeConnected"
          :label="candidatesPending ? '読み込み中…' : '連携する'"
          @click="loadCandidates"
        />
      </div>
      <p v-if="!integration?.connected && forgejoConnected" class="text-sm text-muted-foreground">
        Forgejo と連携中です。GitHub に切り替えるには、先に Forgejo の連携を解除してください。
      </p>
      <p v-if="!integration?.connected && gitlabConnected" class="text-sm text-muted-foreground">
        GitLab と連携中です。GitHub に切り替えるには、先に GitLab の連携を解除してください。
      </p>
      <p v-if="!canManage" class="text-sm text-muted-foreground">
        連携の設定を変えられるのは、テナントのオーナーと Admin、プロジェクトの Admin です。
      </p>
      <p v-if="callbackError" role="alert" class="text-sm text-destructive">{{ callbackError }}</p>

      <!-- 同じテナントで利用中のアカウント・組織を選ばせる。無ければ新しくインストールする -->
      <div
        v-if="canManage && !integration?.connected && (candidates || candidatesError)"
        class="rounded-[10px] border p-4"
      >
        <p class="text-sm font-medium">GitHub アカウント・組織を選択</p>
        <p class="mt-0.5 text-xs text-muted-foreground">
          このテナントの他のプロジェクトで連携中のアカウント・組織を使えます。他のテナントで連携済みのアカウント・組織は、GitHub
          で確認すると選べます。
        </p>
        <p v-if="candidates && !candidates.length" class="mt-3 text-sm text-muted-foreground">
          利用中の GitHub アカウント・組織はありません。
        </p>
        <ul v-else-if="candidates" class="mt-3 flex flex-col gap-1.5">
          <li
            v-for="candidate in candidates"
            :key="candidate.source_integration_id"
            class="flex items-center gap-3 rounded-md border p-2.5"
          >
            <span class="min-w-0 flex-1 truncate font-mono text-sm">{{
              candidate.account_login
            }}</span>
            <Button
              type="button"
              variant="tertiary"
              class="shrink-0"
              :disabled="selectionBusy"
              :label="reusePendingId === candidate.source_integration_id ? '確認中…' : 'これを使う'"
              @click="reuseInstallation(candidate.source_integration_id)"
            />
          </li>
        </ul>
        <div v-if="candidatesError" class="mt-3 flex items-center gap-3">
          <p role="alert" class="text-sm text-destructive">{{ candidatesError }}</p>
          <Button
            v-if="!candidates"
            type="button"
            variant="tertiary"
            :disabled="candidatesPending"
            label="再試行"
            @click="loadCandidates"
          />
        </div>
        <div class="mt-3 flex flex-wrap gap-2">
          <Button
            type="button"
            variant="tertiary"
            :disabled="installPending"
            :label="installPending ? '接続中…' : '別の GitHub アカウント・組織を追加'"
            @click="startInstall"
          />
          <Button
            type="button"
            variant="tertiary"
            :disabled="authorizePending"
            :label="
              authorizePending ? '接続中…' : 'インストール済みのアカウント・組織を GitHub で確認'
            "
            @click="startAuthorize"
          />
        </div>
        <p v-if="installError" role="alert" class="mt-3 text-sm text-destructive">
          {{ installError }}
        </p>
        <p v-if="authorizeError" role="alert" class="mt-3 text-sm text-destructive">
          {{ authorizeError }}
        </p>
      </div>

      <!-- GitHub のユーザー認可で確かめた、利用者が見えるアカウント・組織（他のテナントで連携済みのものを含む） -->
      <div
        v-if="canManage && (authorizeToken || authorizedError)"
        class="rounded-[10px] border p-4"
      >
        <p class="text-sm font-medium">GitHub で確認したアカウント・組織</p>
        <p class="mt-0.5 text-xs text-muted-foreground">
          あなたの GitHub アカウントから使える、GitHub App
          をインストール済みのアカウント・組織です。
        </p>
        <p
          v-if="authorizeToken && authorizedPending && !authorizedInstallations"
          role="status"
          class="mt-3 text-sm text-muted-foreground"
        >
          アカウント・組織を読み込み中…
        </p>
        <ul v-else-if="authorizedInstallations" class="mt-3 flex flex-col gap-1.5">
          <li
            v-for="installation in authorizedInstallations"
            :key="installation.candidate_id"
            class="flex items-center gap-3 rounded-md border p-2.5"
          >
            <span class="min-w-0 flex-1 truncate font-mono text-sm">{{
              installation.account_login
            }}</span>
            <Button
              type="button"
              variant="tertiary"
              class="shrink-0"
              :disabled="selectionBusy"
              :label="
                authorizedSelectPendingId === installation.candidate_id ? '確認中…' : 'これを使う'
              "
              @click="selectAuthorizedInstallation(installation.candidate_id)"
            />
          </li>
        </ul>
        <div v-if="authorizedError" class="mt-3 flex items-center gap-3">
          <p role="alert" class="text-sm text-destructive">{{ authorizedError }}</p>
          <Button
            v-if="authorizeToken && !authorizedInstallations"
            type="button"
            variant="tertiary"
            :disabled="authorizedPending"
            label="再試行"
            @click="loadAuthorizedInstallations"
          />
        </div>
      </div>

      <!-- インストールに複数リポジトリが含まれるとき、連携先を 1 件選ばせる -->
      <div v-if="canManage && (selectToken || selectError)" class="rounded-[10px] border p-4">
        <p class="text-sm font-medium">連携するリポジトリを選択</p>
        <p class="mt-0.5 text-xs text-muted-foreground">
          このインストールから 1 つのリポジトリをプロジェクトに紐付けます。
        </p>
        <p
          v-if="selectToken && !selectError && !repositories.length"
          :role="selectPending ? 'status' : 'alert'"
          class="mt-3 text-sm text-muted-foreground"
        >
          {{ selectPending ? 'リポジトリを読み込み中…' : '選択できるリポジトリがありません' }}
        </p>
        <template v-else-if="repositories.length">
          <!-- 数百リポジトリの org では全件を並べても選べないので、手元で絞り込む -->
          <Input
            class="mt-3"
            type="search"
            aria-label="リポジトリを絞り込む"
            placeholder="owner/name で絞り込む"
            :value="repositoryFilter"
            :on-value-change="(v: string) => (repositoryFilter = v)"
          />
          <p
            v-if="!filteredRepositories.length"
            role="status"
            class="mt-3 text-sm text-muted-foreground"
          >
            「{{ repositoryFilter }}」に一致するリポジトリはありません
          </p>
          <ul v-else class="mt-3 flex max-h-72 flex-col gap-1.5 overflow-y-auto">
            <li
              v-for="repo in filteredRepositories"
              :key="`${repo.owner}/${repo.name}`"
              class="flex items-center gap-3 rounded-md border p-2.5"
            >
              <span class="min-w-0 flex-1 truncate font-mono text-sm"
                >{{ repo.owner }}/{{ repo.name }}</span
              >
              <Button
                type="button"
                variant="tertiary"
                class="shrink-0"
                :disabled="selectionBusy"
                label="選択"
                @click="connectRepository(repo.owner, repo.name)"
              />
            </li>
          </ul>
        </template>
        <div v-if="selectError" class="mt-3 flex items-center gap-3">
          <p role="alert" class="text-sm text-destructive">{{ selectError }}</p>
          <Button
            v-if="selectToken && !repositories.length"
            type="button"
            variant="tertiary"
            :disabled="selectionBusy"
            label="再試行"
            @click="loadRepositories"
          />
        </div>
        <!-- 目的のリポジトリが無いとき。GitHub 側の保存後に callback は来ないので、ここで取り直す -->
        <div v-if="selectToken" class="mt-3 flex flex-col gap-2">
          <p class="text-xs text-muted-foreground">
            目的のリポジトリが無いときは、GitHub
            で対象のアカウント・組織の「Configure」を開いてリポジトリを追加・保存し、「再読み込み」を押してください。
          </p>
          <div class="flex gap-2">
            <Button
              type="button"
              variant="tertiary"
              label="GitHub でアクセス対象を追加"
              @click="openGithubAccessSettings"
            />
            <Button
              type="button"
              variant="tertiary"
              :disabled="selectionBusy"
              label="再読み込み"
              @click="loadRepositories"
            />
          </div>
          <p v-if="addAccessError" role="alert" class="text-sm text-destructive">
            {{ addAccessError }}
          </p>
        </div>
      </div>

      <!-- 連携解除後に取り込みの結果表示が残らないよう、連携中だけ出す -->
      <p
        v-if="integration?.connected && importStarted"
        role="status"
        class="text-sm text-muted-foreground"
      >
        Issue の取り込みを開始しました。タスクに反映されるまで少し時間がかかります。
      </p>
      <p v-if="integration?.connected && importError" role="alert" class="text-sm text-destructive">
        {{ importError }}
      </p>
    </div>

    <!-- GitHub の取得の成否（未設定の 503 / 旧 404 や一時的な障害）に関わらず出す -->
    <ForgejoIntegrationCard
      v-if="forgejoIntegration"
      class="mt-3"
      :tenant-id="tenantId"
      :project-id="projectId"
      :integration="forgejoIntegration"
      :github-connected="integration?.connected === true"
      :callback-error="forgejoCallbackError"
    />
    <div
      v-else-if="forgejoQuery.isError.value && !isNotFound(forgejoQuery.error.value)"
      class="mt-3"
    >
      <p v-if="forgejoCallbackError" role="alert" class="mb-3 text-sm text-destructive">
        {{ forgejoCallbackError }}
      </p>
      <div class="flex items-center gap-3">
        <p role="alert" class="text-sm text-destructive">
          Forgejo の連携状態を取得できませんでした
        </p>
        <Button
          type="button"
          variant="tertiary"
          label="再試行"
          @click="() => forgejoQuery.refetch()"
        />
      </div>
    </div>

    <GitlabIntegrationCard
      v-if="gitlabIntegration"
      class="mt-3"
      :tenant-id="tenantId"
      :project-id="projectId"
      :integration="gitlabIntegration"
      :other-host-connected="integration?.connected === true || forgejoConnected"
      :callback-error="gitlabCallbackError"
    />
    <div v-else-if="gitlabQuery.isError.value && !isNotFound(gitlabQuery.error.value)" class="mt-3">
      <p v-if="gitlabCallbackError" role="alert" class="mb-3 text-sm text-destructive">
        {{ gitlabCallbackError }}
      </p>
      <div class="flex items-center gap-3">
        <p role="alert" class="text-sm text-destructive">GitLab の連携状態を取得できませんでした</p>
        <Button
          type="button"
          variant="tertiary"
          label="再試行"
          @click="() => gitlabQuery.refetch()"
        />
      </div>
    </div>

    <Dialog
      :open="isDisconnectOpen"
      title="GitHub 連携を解除しますか？"
      :description="
        (repoFullName
          ? `「${repoFullName}」との連携を解除します。`
          : 'GitHub との連携を解除します。') +
        'コミットや Pull Request の紐付けは更新されなくなります。'
      "
      :on-close="() => onDisconnectOpenChange(false)"
    >
      <p v-if="disconnectError" role="alert" class="text-sm text-destructive">
        {{ disconnectError }}
      </p>
      <template #actions>
        <Button
          type="button"
          variant="tertiary"
          :disabled="disconnectMutation.isPending.value"
          label="キャンセル"
          @click="onDisconnectOpenChange(false)"
        />
        <Button
          type="button"
          variant="danger"
          :disabled="!canManage || disconnectMutation.isPending.value"
          :label="disconnectMutation.isPending.value ? '解除中…' : '解除する'"
          @click="confirmDisconnect"
        />
      </template>
    </Dialog>
  </div>
</template>
