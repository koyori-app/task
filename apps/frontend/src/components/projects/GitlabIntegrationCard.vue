<script setup lang="ts">
import { OpenApiVueQueryError } from '@koyori-app/openapi-vue-query';
import { useQueryClient } from '@tanstack/vue-query';
import { PhGitlabLogo } from '@phosphor-icons/vue';
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { Button, Dialog, Field, Input, Picker } from '@koyori-app/ui-vue';
import type { components } from '@/generated/api';
import { apiClient, fetchClient } from '@/lib/api-vue-query';
import {
  forgetGitlabSelectToken,
  stashSelectTokenFromUrl,
  takeGitlabSelectToken,
} from '@/lib/github-select-token';

const GITLAB_INTEGRATION_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/gitlab/integration' as const;
const GITLAB_AUTHORIZE_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/gitlab/authorize' as const;
const GITLAB_PROJECTS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/gitlab/projects' as const;
const GITLAB_CONNECT_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/gitlab/connect' as const;
const GITLAB_LEFT_WEBHOOK_AUTHORIZE_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/gitlab/left-webhook/authorize' as const;
const GITLAB_IMPORT_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/gitlab/import' as const;
/** 202 は「ジョブを積んだ」だけなので、成功後はしばらくボタンを塞ぐ（GitHub と同じ） */
const IMPORT_COOLDOWN_MS = 60_000;

const CALLBACK_ERRORS: Record<string, string> = {
  authorization_denied: 'GitLab での確認を完了できませんでした。もう一度お試しください。',
  gitlab_unavailable: 'GitLab と通信できませんでした。時間をおいて、もう一度お試しください。',
  webhook_not_removed:
    'GitLab の Webhook を消せませんでした。別の GitLab のアカウントでログインしていないか、そのプロジェクトで Maintainer 以上かを確かめるか、GitLab のプロジェクトの設定から消してください。',
  forbidden: 'この操作を行う権限がありません。プロジェクトの管理者に確認してください。',
  internal_error: '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
};

const props = defineProps<{
  tenantId: string;
  projectId: string;
  integration: components['schemas']['GitlabIntegrationResponse'];
  /** GitHub か Forgejo と連携中なら、こちらは繋げない（連携は 1 プロジェクトに 1 つ） */
  otherHostConnected: boolean;
}>();

const queryClient = useQueryClient();
const disconnectMutation = apiClient.useMutation('delete', GITLAB_INTEGRATION_PATH);
const importMutation = apiClient.useMutation('post', GITLAB_IMPORT_PATH);

const canManage = computed(() => props.integration.can_manage);
const instances = computed(() => props.integration.instances);
const chosenInstance = ref<string | null>(null);
/** 1 件なら選ばせずにそれを使う */
const instance = computed(() =>
  instances.value.length === 1 ? instances.value[0] : chosenInstance.value,
);
const instanceItems = computed(() => instances.value.map((url) => ({ value: url, label: url })));

const authorizePending = ref(false);
const authorizeError = ref<string | null>(null);
const callbackError = ref<string | null>(null);
const selectToken = ref<string | null>(null);
const projects = ref<{ id: number; owner: string; name: string }[]>([]);
const projectFilter = ref('');
const selectPending = ref(false);
const connectPending = ref(false);
const selectError = ref<string | null>(null);
const isDisconnectOpen = ref(false);
const disconnectError = ref<string | null>(null);
/** 解除のときに消せなかった Webhook（backend が覚えている間だけ返る） */
const leftWebhook = computed(() => props.integration.left_webhook ?? null);
const removeWebhookPending = ref(false);
const removeWebhookError = ref<string | null>(null);
/** callback が Webhook を消して戻ってきた */
const webhookRemoved = ref(false);
/**
 * 解除で Webhook を消せず、backend が消す先を記録できなかったとき（`left_webhook` が返らない）の、
 * 解除した連携のプロジェクト。解除の応答だけが知らせるので、画面を読み直すと消える
 */
const unrecordedLeftWebhook = ref<{ host_url: string; repo_path: string } | null>(null);
const importStarted = ref(false);
const importError = ref<string | null>(null);
const importCoolingDown = ref(false);
let importCooldownTimer: ReturnType<typeof setTimeout> | null = null;

const importLabel = computed(() => {
  if (importMutation.isPending.value) return '開始中…';
  if (importCoolingDown.value) return '取り込み中…';
  return 'Issue を取り込む';
});

const repoFullName = computed(() => {
  const { connected, repo_owner, repo_name } = props.integration;
  return connected && repo_owner && repo_name ? `${repo_owner}/${repo_name}` : null;
});

const connectedAtLabel = computed(() => {
  const at = props.integration.connected_at;
  return at
    ? new Date(at).toLocaleDateString('ja-JP', { year: 'numeric', month: 'long', day: 'numeric' })
    : null;
});

const filteredProjects = computed(() => {
  const keyword = projectFilter.value.trim().toLowerCase();
  if (!keyword) return projects.value;
  return projects.value.filter((project) =>
    `${project.owner}/${project.name}`.toLowerCase().includes(keyword),
  );
});

function forgetSelectToken() {
  selectToken.value = null;
  projects.value = [];
  projectFilter.value = '';
  forgetGitlabSelectToken(props.projectId);
}

/** callback が付けた結果を URL から落とす（リロードで結果が蘇らない） */
function clearCallbackQuery() {
  const url = new URL(window.location.href);
  if (!url.searchParams.has('gitlab_error') && !url.searchParams.has('gitlab_webhook')) return;
  url.searchParams.delete('gitlab_error');
  url.searchParams.delete('gitlab_webhook');
  window.history.replaceState(window.history.state, '', url);
}

onMounted(() => {
  // 通常は client entry が退避済み。セクションだけが立ち上がる経路の保険
  stashSelectTokenFromUrl();
  selectToken.value = takeGitlabSelectToken(props.projectId);
  const search = new URLSearchParams(window.location.search);
  callbackError.value = CALLBACK_ERRORS[search.get('gitlab_error') ?? ''] ?? null;
  webhookRemoved.value = search.get('gitlab_webhook') === 'removed';
  clearCallbackQuery();
  void loadProjects();
});

async function startAuthorize() {
  if (!canManage.value || props.otherHostConnected || !instance.value) return;
  authorizeError.value = null;
  authorizePending.value = true;
  try {
    const { data, error } = await fetchClient.GET(GITLAB_AUTHORIZE_PATH, {
      params: {
        path: { tenant_id: props.tenantId, project_id: props.projectId },
        query: { instance_url: instance.value },
      },
    });
    if (error || !data) throw new Error('authorize-url-unavailable');
    // GitLab の認可画面（外部 URL）へ遷移する
    window.location.assign(data.url);
  } catch {
    authorizeError.value = 'GitLab の確認画面の URL を取得できませんでした';
    authorizePending.value = false;
  }
}

/** 解除のときに消せなかった Webhook を、GitLab の認可を通して消す（消す先は backend が決める） */
async function startWebhookRemoval() {
  if (!canManage.value || !leftWebhook.value) return;
  removeWebhookError.value = null;
  removeWebhookPending.value = true;
  try {
    const { data, error } = await fetchClient.GET(GITLAB_LEFT_WEBHOOK_AUTHORIZE_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    if (error || !data) throw new Error('authorize-url-unavailable');
    // GitLab の認可画面（外部 URL）へ遷移する
    window.location.assign(data.url);
  } catch {
    removeWebhookError.value = 'GitLab の確認画面の URL を取得できませんでした';
    removeWebhookPending.value = false;
  }
}

async function loadProjects() {
  const token = selectToken.value;
  if (!token) return;
  selectError.value = null;
  selectPending.value = true;
  try {
    // トークンはクエリではなくヘッダーに載せる（アクセスログに残さない）
    const { data, error, response } = await fetchClient.GET(GITLAB_PROJECTS_PATH, {
      params: {
        path: { tenant_id: props.tenantId, project_id: props.projectId },
        header: { 'X-Gitlab-Select-Token': token },
      },
    });
    if (error || !data) {
      // 400 / 403 はトークンが無効（期限切れ・使用済み・GitLab 側で失効）
      if (response.status === 400 || response.status === 403) {
        forgetSelectToken();
        selectError.value = '選択の有効期限が切れました。もう一度「連携する」を押してください。';
        return;
      }
      throw new Error('projects-unavailable');
    }
    projects.value = data.projects;
  } catch {
    selectError.value = 'プロジェクト一覧を取得できませんでした';
  } finally {
    selectPending.value = false;
  }
}

async function connectProject(id: number) {
  const token = selectToken.value;
  if (!canManage.value || !token) return;
  selectError.value = null;
  connectPending.value = true;
  try {
    const { error, response } = await fetchClient.POST(GITLAB_CONNECT_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
      body: { select_token: token, project_id: id },
    });
    if (error) {
      const reason = (error as { message?: unknown }).message;
      // 以下はトークンを使わずに断っているので、別のプロジェクトを選び直せる
      if (reason === 'gitlab-bot-access-missing') {
        selectError.value =
          'bot アカウントがこのプロジェクトに書き込めません。bot アカウントをこのプロジェクトに Developer 以上の役で招いてから、もう一度選んでください。';
        return;
      }
      if (reason === 'gitlab-project-maintainer-required') {
        selectError.value =
          'このプロジェクトの Maintainer 以上の権限が必要です。別のプロジェクトを選んでください。';
        return;
      }
      if (reason === 'gitlab-project-path-unsupported') {
        selectError.value =
          'このプロジェクトのパスには対応していません。グループの下にあるプロジェクトを選んでください。';
        return;
      }
      if (reason === 'gitlab-version-unsupported') {
        selectError.value =
          'この GitLab の版は連携に対応していません。GitLab 19.1 以降に更新してください。';
        return;
      }
      if (reason === 'gitlab-signing-token-unsupported') {
        selectError.value =
          'この GitLab は Webhook の署名に対応していません。GitLab 19.1 以降に更新してください。';
        return;
      }
      if (reason === 'gitlab-webhook-rejected') {
        selectError.value =
          'GitLab が Webhook の登録を断りました。GitLab は既定で、private の address への Webhook を断ります。運用者に確認してください。';
        return;
      }
      if (reason === 'integration-already-connected') {
        selectError.value =
          'このプロジェクトは別のホストと連携しています。先にその連携を解除してください。';
        return;
      }
      if (response.status === 400 || response.status === 403) {
        forgetSelectToken();
        selectError.value = '選択の有効期限が切れました。もう一度「連携する」を押してください。';
        return;
      }
      throw new Error('connect-failed');
    }
    forgetSelectToken();
    webhookRemoved.value = false;
    await queryClient.invalidateQueries({ queryKey: ['get', GITLAB_INTEGRATION_PATH] });
  } catch {
    selectError.value = 'プロジェクトを連携できませんでした';
  } finally {
    connectPending.value = false;
  }
}

function resetImport() {
  if (importCooldownTimer !== null) clearTimeout(importCooldownTimer);
  importCooldownTimer = null;
  importCoolingDown.value = false;
  importStarted.value = false;
  importError.value = null;
}

// 解除・繋ぎ直しは別タブからも起きるので、連携先の変化で前の結果表示を捨てる
watch(() => `${props.integration.host_url}/${repoFullName.value}`, resetImport);
onBeforeUnmount(resetImport);

async function startImport() {
  if (!canManage.value) return;
  resetImport();
  try {
    await importMutation.mutateAsync({
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    // 取り込みはジョブなので、完了は待たずに開始だけを伝える
    importStarted.value = true;
    importCoolingDown.value = true;
    importCooldownTimer = setTimeout(() => {
      importCooldownTimer = null;
      importCoolingDown.value = false;
    }, IMPORT_COOLDOWN_MS);
  } catch (error) {
    importError.value =
      error instanceof OpenApiVueQueryError && error.response?.status === 409
        ? 'Issue の取り込みは既に実行中です'
        : 'Issue の取り込みを開始できませんでした';
  }
}

function onDisconnectOpenChange(open: boolean) {
  // 解除リクエスト進行中はダイアログを閉じない（結果の見逃し防止）
  if (!open && disconnectMutation.isPending.value) return;
  if (open && !canManage.value) return;
  if (open) disconnectError.value = null;
  isDisconnectOpen.value = open;
}

async function confirmDisconnect() {
  if (!canManage.value) return;
  disconnectError.value = null;
  try {
    // 解除すると連携の状態から消えるので、先に控える
    const hostUrl = props.integration.host_url;
    const repoPath = repoFullName.value;
    const result = await disconnectMutation.mutateAsync({
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    webhookRemoved.value = false;
    unrecordedLeftWebhook.value =
      result?.webhook_removed === false && hostUrl && repoPath
        ? { host_url: hostUrl, repo_path: repoPath }
        : null;
    await queryClient.invalidateQueries({ queryKey: ['get', GITLAB_INTEGRATION_PATH] });
    isDisconnectOpen.value = false;
  } catch {
    disconnectError.value = '連携を解除できませんでした';
  }
}
</script>

<template>
  <div class="flex flex-col gap-3">
    <div class="flex items-center gap-3.5 rounded-[10px] border p-4">
      <span
        class="flex size-10 shrink-0 items-center justify-center rounded-lg bg-secondary"
        aria-hidden="true"
      >
        <PhGitlabLogo class="size-5" />
      </span>
      <div class="min-w-0 flex-1">
        <p class="text-sm font-medium">GitLab</p>
        <p class="mt-0.5 truncate text-xs text-muted-foreground">
          <template v-if="repoFullName">
            <span class="font-mono">{{ integration.host_url }}/{{ repoFullName }}</span>
            を連携中<template v-if="connectedAtLabel">（{{ connectedAtLabel }} から）</template>
          </template>
          <template v-else>コミットや PR をタスクに紐付けます。</template>
        </p>
      </div>
      <div v-if="integration.connected" class="flex shrink-0 gap-2">
        <Button
          type="button"
          variant="tertiary"
          :disabled="!canManage || importMutation.isPending.value || importCoolingDown"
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
        :disabled="!canManage || otherHostConnected || !instance || authorizePending"
        :label="authorizePending ? '接続中…' : '連携する'"
        @click="startAuthorize"
      />
    </div>

    <p v-if="!integration.connected && otherHostConnected" class="text-sm text-muted-foreground">
      別のホストと連携中です。GitLab に切り替えるには、先にその連携を解除してください。
    </p>
    <div
      v-if="canManage && !integration.connected && !otherHostConnected && instances.length > 1"
      class="max-w-md"
    >
      <Field id="gitlab-instance" label="GitLab のインスタンス">
        <Picker
          label="GitLab のインスタンス"
          :searchable="false"
          :items="instanceItems"
          :selected-values="chosenInstance ? [chosenInstance] : []"
          :on-selection-change="(values: string[]) => (chosenInstance = values[0] ?? null)"
        />
      </Field>
    </div>
    <p v-if="authorizeError" role="alert" class="text-sm text-destructive">
      {{ authorizeError }}
    </p>
    <p v-if="callbackError" role="alert" class="text-sm text-destructive">{{ callbackError }}</p>
    <p
      v-if="integration.connected && importStarted"
      role="status"
      class="text-sm text-muted-foreground"
    >
      Issue の取り込みを開始しました。タスクに反映されるまで少し時間がかかります。
    </p>
    <p v-if="integration.connected && importError" role="alert" class="text-sm text-destructive">
      {{ importError }}
    </p>
    <p v-if="webhookRemoved && !leftWebhook" role="status" class="text-sm">
      GitLab の Webhook を消しました。
    </p>
    <!-- 解除で消せず、backend に記録も無い Webhook。消す道は無いので、手で消す場所だけを出す -->
    <div
      v-if="unrecordedLeftWebhook && !leftWebhook"
      role="alert"
      class="rounded-[10px] border p-4"
    >
      <p class="text-sm font-medium">GitLab 側に Webhook が残っています</p>
      <p class="mt-1 text-sm">
        連携を解除したときに消せませんでした。GitLab の
        <span class="font-mono"
          >{{ unrecordedLeftWebhook.host_url }}/{{ unrecordedLeftWebhook.repo_path }}</span
        >
        の設定（Webhooks）で、このサービスへ送る Webhook を消してください。
      </p>
      <p class="mt-1 text-xs text-muted-foreground">
        この案内は記録できなかったため、画面を読み直すと消えます。
      </p>
    </div>
    <!-- 解除のときに bot で消せなかった Webhook。消すか、期限（7 日）が過ぎるまで出し続ける -->
    <div v-if="leftWebhook" role="alert" class="rounded-[10px] border p-4">
      <p class="text-sm font-medium">GitLab 側に Webhook が残っています</p>
      <p class="mt-1 text-sm">
        連携を解除したときに消せませんでした。GitLab の
        <span class="font-mono">{{ leftWebhook.host_url }}/{{ leftWebhook.repo_path }}</span>
        の設定（Webhooks）で、URL が
        <span class="font-mono break-all">{{ leftWebhook.webhook_url }}</span>
        の Webhook を消してください。
      </p>
      <p class="mt-1 text-xs text-muted-foreground">
        そのプロジェクトで Maintainer 以上なら、GitLab で確かめてここから消せます。
      </p>
      <Button
        type="button"
        class="mt-3"
        variant="tertiary"
        :disabled="!canManage || removeWebhookPending"
        :label="removeWebhookPending ? '接続中…' : 'GitLab で確かめて Webhook を消す'"
        @click="startWebhookRemoval"
      />
      <p v-if="removeWebhookError" role="alert" class="mt-2 text-sm text-destructive">
        {{ removeWebhookError }}
      </p>
    </div>

    <!-- GitLab で確かめた、利用者が Maintainer 以上のプロジェクトから 1 件選ばせる -->
    <div v-if="canManage && (selectToken || selectError)" class="rounded-[10px] border p-4">
      <p class="text-sm font-medium">連携する GitLab のプロジェクトを選択</p>
      <p class="mt-0.5 text-xs text-muted-foreground">
        あなたが Maintainer 以上のプロジェクトから 1 つをプロジェクトに紐付けます。
      </p>
      <p
        v-if="selectToken && !projects.length"
        :role="selectPending ? 'status' : 'alert'"
        class="mt-3 text-sm text-muted-foreground"
      >
        {{ selectPending ? 'プロジェクトを読み込み中…' : '選択できるプロジェクトがありません' }}
      </p>
      <template v-else-if="projects.length">
        <Input
          class="mt-3"
          type="search"
          aria-label="プロジェクトを絞り込む"
          placeholder="group/project で絞り込む"
          :value="projectFilter"
          :on-value-change="(v: string) => (projectFilter = v)"
        />
        <p v-if="!filteredProjects.length" role="status" class="mt-3 text-sm text-muted-foreground">
          「{{ projectFilter }}」に一致するプロジェクトはありません
        </p>
        <ul v-else class="mt-3 flex max-h-72 flex-col gap-1.5 overflow-y-auto">
          <li
            v-for="project in filteredProjects"
            :key="project.id"
            class="flex items-center gap-3 rounded-md border p-2.5"
          >
            <span class="min-w-0 flex-1 truncate font-mono text-sm"
              >{{ project.owner }}/{{ project.name }}</span
            >
            <Button
              type="button"
              variant="tertiary"
              class="shrink-0"
              :disabled="selectPending || connectPending"
              label="選択"
              @click="connectProject(project.id)"
            />
          </li>
        </ul>
      </template>
      <div v-if="selectError" class="mt-3 flex items-center gap-3">
        <p role="alert" class="text-sm text-destructive">{{ selectError }}</p>
        <Button
          v-if="selectToken && !projects.length"
          type="button"
          variant="tertiary"
          :disabled="selectPending"
          label="再試行"
          @click="loadProjects"
        />
      </div>
    </div>

    <Dialog
      :open="isDisconnectOpen"
      title="GitLab 連携を解除しますか？"
      :description="
        (repoFullName
          ? `「${repoFullName}」との連携を解除します。`
          : 'GitLab との連携を解除します。') +
        'コミットや PR の紐付けは更新されなくなります。GitLab 側の Webhook は解除のときに消します。消せなかったときは、この画面に消し方を出します。'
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
