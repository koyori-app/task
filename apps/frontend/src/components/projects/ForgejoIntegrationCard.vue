<script setup lang="ts">
import { OpenApiVueQueryError } from '@koyori-app/openapi-vue-query';
import { useQueryClient } from '@tanstack/vue-query';
import { PhGitFork } from '@phosphor-icons/vue';
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { Button, Dialog, Field, Input, Picker } from '@koyori-app/ui-vue';
import type { components } from '@/generated/api';
import { apiClient, fetchClient } from '@/lib/api-vue-query';
import {
  forgetForgejoSelectToken,
  stashSelectTokenFromUrl,
  takeForgejoSelectToken,
} from '@/lib/github-select-token';

const FORGEJO_INTEGRATION_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/forgejo/integration' as const;
const FORGEJO_AUTHORIZE_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/forgejo/authorize' as const;
const FORGEJO_REPOSITORIES_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/forgejo/repositories' as const;
const FORGEJO_CONNECT_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/forgejo/connect' as const;
const FORGEJO_IMPORT_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/forgejo/import' as const;
/** 202 は「ジョブを積んだ」だけなので、成功後はしばらくボタンを塞ぐ（GitHub と同じ） */
const IMPORT_COOLDOWN_MS = 60_000;

const CALLBACK_ERRORS: Record<string, string> = {
  authorization_denied: 'Forgejo での確認を完了できませんでした。もう一度お試しください。',
  forgejo_unavailable: 'Forgejo と通信できませんでした。時間をおいて、もう一度お試しください。',
  internal_error: '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
};

const props = defineProps<{
  tenantId: string;
  projectId: string;
  integration: components['schemas']['ForgejoIntegrationResponse'];
  /** GitHub と連携中なら、こちらは繋げない（連携は 1 プロジェクトに 1 つ） */
  githubConnected: boolean;
}>();

const queryClient = useQueryClient();
const disconnectMutation = apiClient.useMutation('delete', FORGEJO_INTEGRATION_PATH);
const importMutation = apiClient.useMutation('post', FORGEJO_IMPORT_PATH);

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
const repositories = ref<{ owner: string; name: string }[]>([]);
const repositoryFilter = ref('');
const selectPending = ref(false);
const connectPending = ref(false);
const selectError = ref<string | null>(null);
const isDisconnectOpen = ref(false);
const disconnectError = ref<string | null>(null);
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

const filteredRepositories = computed(() => {
  const keyword = repositoryFilter.value.trim().toLowerCase();
  if (!keyword) return repositories.value;
  return repositories.value.filter((repo) =>
    `${repo.owner}/${repo.name}`.toLowerCase().includes(keyword),
  );
});

function forgetSelectToken() {
  selectToken.value = null;
  repositories.value = [];
  repositoryFilter.value = '';
  forgetForgejoSelectToken(props.projectId);
}

/** callback が付けたエラー理由を URL から落とす（リロードでエラーが蘇らない） */
function clearCallbackQuery() {
  const url = new URL(window.location.href);
  if (!url.searchParams.has('forgejo_error')) return;
  url.searchParams.delete('forgejo_error');
  window.history.replaceState(window.history.state, '', url);
}

onMounted(() => {
  // 通常は client entry が退避済み。セクションだけが立ち上がる経路の保険
  stashSelectTokenFromUrl();
  selectToken.value = takeForgejoSelectToken(props.projectId);
  callbackError.value =
    CALLBACK_ERRORS[new URLSearchParams(window.location.search).get('forgejo_error') ?? ''] ?? null;
  clearCallbackQuery();
  void loadRepositories();
});

async function startAuthorize() {
  if (!canManage.value || props.githubConnected || !instance.value) return;
  authorizeError.value = null;
  authorizePending.value = true;
  try {
    const { data, error } = await fetchClient.GET(FORGEJO_AUTHORIZE_PATH, {
      params: {
        path: { tenant_id: props.tenantId, project_id: props.projectId },
        query: { instance_url: instance.value },
      },
    });
    if (error || !data) throw new Error('authorize-url-unavailable');
    // Forgejo の認可画面（外部 URL）へ遷移する
    window.location.assign(data.url);
  } catch {
    authorizeError.value = 'Forgejo の確認画面の URL を取得できませんでした';
    authorizePending.value = false;
  }
}

async function loadRepositories() {
  const token = selectToken.value;
  if (!token) return;
  selectError.value = null;
  selectPending.value = true;
  try {
    // トークンはクエリではなくヘッダーに載せる（アクセスログに残さない）
    const { data, error, response } = await fetchClient.GET(FORGEJO_REPOSITORIES_PATH, {
      params: {
        path: { tenant_id: props.tenantId, project_id: props.projectId },
        header: { 'X-Forgejo-Select-Token': token },
      },
    });
    if (error || !data) {
      // 400 / 403 はトークンが無効（期限切れ・使用済み・Forgejo 側で失効）
      if (response.status === 400 || response.status === 403) {
        forgetSelectToken();
        selectError.value = '選択の有効期限が切れました。もう一度「連携する」を押してください。';
        return;
      }
      throw new Error('repositories-unavailable');
    }
    repositories.value = data.repositories;
  } catch {
    selectError.value = 'リポジトリ一覧を取得できませんでした';
  } finally {
    selectPending.value = false;
  }
}

async function connectRepository(owner: string, name: string) {
  const token = selectToken.value;
  if (!canManage.value || !token) return;
  selectError.value = null;
  connectPending.value = true;
  try {
    const { error, response } = await fetchClient.POST(FORGEJO_CONNECT_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
      body: { select_token: token, repo_owner: owner, repo_name: name },
    });
    if (error) {
      const reason = (error as { message?: unknown }).message;
      // 以下はトークンを使わずに断っているので、別のリポジトリを選び直せる
      if (reason === 'forgejo-bot-access-missing') {
        selectError.value =
          'Bot アカウントがこのリポジトリに書き込めません。Bot アカウントをこのリポジトリに書き込み権限で招いてから、もう一度選んでください。';
        return;
      }
      if (reason === 'forgejo-repo-admin-required') {
        selectError.value =
          'このリポジトリの管理者権限が必要です。別のリポジトリを選んでください。';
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
    await queryClient.invalidateQueries({ queryKey: ['get', FORGEJO_INTEGRATION_PATH] });
  } catch {
    selectError.value = 'リポジトリを連携できませんでした';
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
    await disconnectMutation.mutateAsync({
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    });
    await queryClient.invalidateQueries({ queryKey: ['get', FORGEJO_INTEGRATION_PATH] });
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
        <PhGitFork class="size-5" />
      </span>
      <div class="min-w-0 flex-1">
        <p class="text-sm font-medium">Forgejo</p>
        <p class="mt-0.5 truncate text-xs text-muted-foreground">
          <template v-if="repoFullName">
            <span class="font-mono">{{ integration.host_url }}/{{ repoFullName }}</span>
            を連携中<template v-if="connectedAtLabel">（{{ connectedAtLabel }} から）</template>
          </template>
          <template v-else>コミットや Pull Request をタスクに紐付けます。</template>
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
        :disabled="!canManage || githubConnected || !instance || authorizePending"
        :label="authorizePending ? '接続中…' : '連携する'"
        @click="startAuthorize"
      />
    </div>

    <p v-if="!integration.connected && githubConnected" class="text-sm text-muted-foreground">
      GitHub と連携中です。Forgejo に切り替えるには、先に GitHub の連携を解除してください。
    </p>
    <div
      v-if="canManage && !integration.connected && !githubConnected && instances.length > 1"
      class="max-w-md"
    >
      <Field id="forgejo-instance" label="Forgejo のインスタンス">
        <Picker
          label="Forgejo のインスタンス"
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

    <!-- Forgejo で確かめた、利用者が管理者のリポジトリから 1 件選ばせる -->
    <div v-if="canManage && (selectToken || selectError)" class="rounded-[10px] border p-4">
      <p class="text-sm font-medium">連携する Forgejo のリポジトリを選択</p>
      <p class="mt-0.5 text-xs text-muted-foreground">
        あなたが管理者のリポジトリから 1 つをプロジェクトに紐付けます。
      </p>
      <p
        v-if="selectToken && !repositories.length"
        :role="selectPending ? 'status' : 'alert'"
        class="mt-3 text-sm text-muted-foreground"
      >
        {{ selectPending ? 'リポジトリを読み込み中…' : '選択できるリポジトリがありません' }}
      </p>
      <template v-else-if="repositories.length">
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
              :disabled="selectPending || connectPending"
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
          :disabled="selectPending"
          label="再試行"
          @click="loadRepositories"
        />
      </div>
    </div>

    <Dialog
      :open="isDisconnectOpen"
      title="Forgejo 連携を解除しますか？"
      :description="
        (repoFullName
          ? `「${repoFullName}」との連携を解除します。`
          : 'Forgejo との連携を解除します。') +
        'コミットや Pull Request の紐付けは更新されなくなります。Forgejo 側に Webhook が残ることがあります。残ったものはリポジトリの設定から消せます。'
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
