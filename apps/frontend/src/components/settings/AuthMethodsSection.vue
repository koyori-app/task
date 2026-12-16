<script setup lang="ts">
import { useQueryClient } from '@tanstack/vue-query';
import {
  PhCheckCircle,
  PhDiscordLogo,
  PhGitFork,
  PhGithubLogo,
  PhGitlabLogoSimple,
  PhGoogleLogo,
  PhInfo,
  PhKey,
  PhPlus,
  PhShieldCheck,
  PhWarningCircle,
  PhX,
} from '@phosphor-icons/vue';
import { computed, onMounted, ref, watch, type Component } from 'vue';
import { Button, Field, Input, Skeleton } from '@koyori-app/ui-vue';
import PasswordMethodRow from '@/components/settings/PasswordMethodRow.vue';
import ReauthDialog from '@/components/settings/ReauthDialog.vue';
import { requireRecentAuth, ReauthStatusError } from '@/composables/useReauthGate';
import {
  meQueryOptions,
  oauthConnectionsQueryOptions,
  useDisconnectOAuthMutation,
  useOAuthConnectionsQuery,
  useOAuthProvidersQuery,
  usePasskeysQuery,
} from '@/lib/api-vue-query';
import {
  countAuthMethods,
  formatConnectedAt,
  type OAuthConnection,
  type OAuthProvider,
} from '@/lib/auth-methods';
import {
  consumeNotice,
  markNotice,
  OAUTH_LINK_NOTICE,
  REAUTH_RESUME_NOTICE,
} from '@/lib/one-time-notice';
import {
  connectionProviderLabel,
  connectionProviderSlug,
  isKnownProvider,
  instanceUrlPlaceholder,
  providerLabel,
  startOAuth,
} from '@/lib/oauth-providers';
import { parseReauthMarker, type ReauthResume } from '@/lib/reauth';
import type { components } from '@/generated/api';

const props = defineProps<{ user: components['schemas']['UserResponse'] }>();

/** 承認のあとこの画面へ戻す。 */
const SECURITY_PATH = '/settings/security';

const queryClient = useQueryClient();
const connectionsQuery = useOAuthConnectionsQuery();
const providersQuery = useOAuthProvidersQuery();
const passkeysQuery = usePasskeysQuery();
const disconnect = useDisconnectOAuthMutation();

const flash = ref<string | null>(null);
const oauthFailed = ref(false);
const confirmingKey = ref<string | null>(null);
const rowError = ref<Record<string, string>>({});
const instanceDrafts = ref<Record<string, string>>({});
const reauthError = ref<string | null>(null);
/** 本人確認の後に続ける連携の追加。プロバイダーの一覧が届くまで待つ。 */
const resumeLink = ref<Extract<ReauthResume, { kind: 'link' }> | null>(null);
/** 本人確認の後に、初回のパスワードの欄を開く。 */
const resumeSetPassword = ref(false);

/**
 * 連携を開始した接続。連携一覧に現れるまで通知を保留する。
 *
 * プロバイダー名だけでは足りない。GitLab セルフホストはインスタンスごとに別の連携なので、
 * インスタンス A を連携済みのまま B の承認を中断しても、A を見て成功と判定してしまう。
 * OIDC は開始用 slug（`oidc`）と連携一覧の識別子（`oidc:{issuer}`）が違うため、
 * 突き合わせ用の識別子も一緒に持つ。
 */
type PendingLink = {
  /** 開始用 slug。通知文の表示名に使う。 */
  provider: string;
  /** 連携一覧で同じ連携を指す識別子。 */
  connectionProvider: string;
  /** インスタンス URL を取らないプロバイダーでは空文字。 */
  instanceUrl: string;
};

const pendingLinked = ref<PendingLink | null>(null);

function parsePendingLink(raw: string | null): PendingLink | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<PendingLink>;
    if (typeof parsed.provider !== 'string' || !isKnownProvider(parsed.provider)) return null;
    if (typeof parsed.connectionProvider !== 'string' || !parsed.connectionProvider) return null;
    return {
      provider: parsed.provider,
      connectionProvider: parsed.connectionProvider,
      instanceUrl: typeof parsed.instanceUrl === 'string' ? parsed.instanceUrl : '',
    };
  } catch {
    return null;
  }
}

onMounted(() => {
  const params = new URLSearchParams(window.location.search);
  // コールバックが失敗すると backend が ?oauth_error= を付けてここへ戻す。
  oauthFailed.value = params.has('oauth_error');
  // 通知の根拠は URL ではなく、連携を始めたときにこのタブへ置いた印。
  const started = parsePendingLink(consumeNotice(OAUTH_LINK_NOTICE));
  if (!oauthFailed.value) pendingLinked.value = started;
  if (oauthFailed.value) {
    // 再読み込みで同じ通知が出ないよう、印だけ URL から落とす。
    // state は引き継ぐ（null を渡すと vike のクライアントルーターの state を捨てる）
    window.history.replaceState(window.history.state, '', SECURITY_PATH);
  }
  // 本人確認のために連携の画面へ移り、戻ってきた。根拠は URL ではなく、移る前にこのタブへ置いた印
  const marker = parseReauthMarker(consumeNotice(REAUTH_RESUME_NOTICE));
  // テナントの操作の印は、途中でやめたタブに残ったもの。ここでは続けない
  if (marker && (marker.resume.kind === 'link' || marker.resume.kind === 'set-password')) {
    if (oauthFailed.value) {
      // 確かめられずに戻った（照合の違い・プロバイダーの拒否）。本人確認を出し直し、知らせはそこに出す
      oauthFailed.value = false;
      const via = marker.via ? providerLabel(marker.via) : '連携';
      void resumeAfterReauth(
        marker.resume,
        `${via} で確かめられませんでした。連携しているアカウントで確かめるか、ほかの方法を選んでください。`,
      );
    } else {
      void resumeAfterReauth(marker.resume);
    }
  }
});

/**
 * 直近の本人確認が要る操作の前に呼ぶ。要らなければすぐ true、要れば dialog で確かめて true。
 * 取り消すか、要否を問えなければ false（問えずに撃てば、連携の開始は 403 の頁で止まる）。
 */
async function gate(resume: ReauthResume, notice?: string): Promise<boolean> {
  reauthError.value = null;
  try {
    return await requireRecentAuth(resume, { notice });
  } catch (e) {
    if (!(e instanceof ReauthStatusError)) throw e;
    reauthError.value = '本人確認の状態を確かめられませんでした。時間をおいて再度お試しください。';
    return false;
  }
}

/** 連携で確かめて戻った後、押し直さずに元の操作を続ける。 */
async function resumeAfterReauth(
  resume: Extract<ReauthResume, { kind: 'link' | 'set-password' }>,
  notice?: string,
) {
  if (notice && !(await gate(resume, notice))) return;
  if (resume.kind === 'set-password') {
    if (!notice) flash.value = '本人確認ができました。パスワードを設定してください。';
    resumeSetPassword.value = true;
    return;
  }
  if (!notice)
    flash.value = `本人確認ができました。${providerLabel(resume.provider)} の連携へ進みます。`;
  resumeLink.value = resume;
}

const connections = computed<OAuthConnection[]>(
  () => connectionsQuery.data.value?.connections ?? [],
);
// 開始したその接続が一覧へ入ったことまで確かめてから通知する。開始の印だけを見ると、
// 承認の途中で失敗してこの画面に戻らなかったとき、次にここを開いた時点で誤って出る
watch(
  [pendingLinked, connections],
  () => {
    const pending = pendingLinked.value;
    if (!pending) return;
    const linked = connections.value.some(
      (connection) =>
        connection.provider === pending.connectionProvider &&
        normalizeInstance(connection.instance_url ?? '') === normalizeInstance(pending.instanceUrl),
    );
    if (!linked) return;
    flash.value = `${providerLabel(pending.provider)} を連携しました。`;
    pendingLinked.value = null;
  },
  { immediate: true },
);

const providers = computed(() => providersQuery.data.value?.providers ?? []);

watch(
  [resumeLink, providers],
  () => {
    const pending = resumeLink.value;
    if (!pending) return;
    const provider = providers.value.find((candidate) => candidate.provider === pending.provider);
    if (!provider) return;
    resumeLink.value = null;
    if (pending.instanceUrl) instanceDrafts.value[provider.provider] = pending.instanceUrl;
    void onLink(provider, pending.instanceUrl);
  },
  { immediate: true },
);
const passkeyCount = computed(() => passkeysQuery.data.value?.passkeys?.length ?? 0);

const methodCount = computed(() =>
  countAuthMethods({
    hasPassword: props.user.has_password,
    // 連携専用（サインインに使えない）連携は数えない。判定は連携ごとに backend が返す
    // （プロバイダー一覧から引くと、設定が外れたプロバイダーの連携をログイン手段に数える）
    connectionCount: connections.value.filter((connection) => connection.sign_in).length,
    passkeyCount: passkeyCount.value,
  }),
);

/** 同じプロバイダーでもインスタンスが違えば別の連携なので、両方で1件を指す。 */
function connectionKey(connection: OAuthConnection): string {
  return `${connection.provider}:${connection.instance_url ?? ''}`;
}

const linkedProviders = computed(() =>
  connections.value.map((connection) => ({
    key: connectionKey(connection),
    connection,
    label: connectionProviderLabel(connection.provider),
    signIn: connection.sign_in,
  })),
);

/**
 * 「追加できる連携」に出すプロバイダー。
 *
 * インスタンス URL を取るプロバイダー（GitLab セルフホスト）は、1 件連携済みでも候補に残す。
 * backend は (provider, provider_user_id, instance_url) で接続を識別していて、インスタンスが
 * 違えば別の連携として足せる。プロバイダー名だけで消すと、2 つ目のインスタンスを画面から
 * 追加できなくなる。
 *
 * 突き合わせは開始用 slug ではなく `connection_provider` で行う。OIDC は連携一覧が
 * `oidc:{issuer}` を返すため、slug で比べると連携済みでも候補に残り続ける。
 */
const availableProviders = computed(() => {
  const linked = new Set(connections.value.map((connection) => connection.provider));
  return providers.value.filter(
    (provider) => provider.requires_instance_url || !linked.has(provider.connection_provider),
  );
});

/**
 * 同じインスタンスを指しているかの判定用。
 *
 * backend の `normalize_instance_url`（前後の空白と末尾のスラッシュを落とすだけ）と同じ規則で
 * 揃える。重複の判定は backend も保存した文字列の完全一致なので、ここで origin に正規化して
 * ホスト名の大小や既定ポートまで同一視すると、backend では足せるインスタンスを画面が
 * 止めてしまう。
 */
function normalizeInstance(url: string): string {
  return url.trim().replace(/\/+$/, '');
}

/** プロバイダーごとの、連携済みインスタンス。 */
const linkedInstances = computed(() => {
  const byProvider = new Map<string, string[]>();
  for (const connection of connections.value) {
    if (!connection.instance_url) continue;
    const list = byProvider.get(connection.provider) ?? [];
    list.push(normalizeInstance(connection.instance_url));
    byProvider.set(connection.provider, list);
  }
  return byProvider;
});

/** 入力中のインスタンスが既に連携済みか。承認画面へ飛ばす前に気づけるようにする。 */
function instanceAlreadyLinked(provider: OAuthProvider): boolean {
  const draft = instanceDrafts.value[provider.provider]?.trim();
  if (!draft) return false;
  return (linkedInstances.value.get(provider.connection_provider) ?? []).includes(
    normalizeInstance(draft),
  );
}

const PROVIDER_ICONS: Record<string, Component> = {
  github: PhGithubLogo,
  gitlab: PhGitlabLogoSimple,
  gitlab_selfhosted: PhGitlabLogoSimple,
  forgejo: PhGitFork,
  google: PhGoogleLogo,
  oidc: PhShieldCheck,
  discord: PhDiscordLogo,
};

function providerIcon(provider: string): Component {
  return Object.hasOwn(PROVIDER_ICONS, provider) ? PROVIDER_ICONS[provider] : PhKey;
}

function providerHint(provider: OAuthProvider): string {
  if (provider.provider === 'discord') return 'Discord アカウントを連携します';
  if (!provider.requires_instance_url) {
    return `${providerLabel(provider.provider)} アカウントでサインインできるようにします`;
  }
  return linkedInstances.value.has(provider.connection_provider)
    ? '別のインスタンス URL を指定して、もう1つ連携できます'
    : 'インスタンス URL を指定して連携します';
}

async function onLink(provider: OAuthProvider, resumedInstanceUrl?: string) {
  const instanceUrl = provider.requires_instance_url
    ? (resumedInstanceUrl ?? instanceDrafts.value[provider.provider])?.trim()
    : undefined;
  if (provider.requires_instance_url && (!instanceUrl || instanceAlreadyLinked(provider))) return;
  // ログインに使える連携を足すには、直近の本人確認が要る。全画面で移る前に問い、要れば先に確かめる
  // （連携専用のプロバイダーは再認証の手段にならないので要らない）
  if (
    provider.sign_in &&
    !(await gate({
      kind: 'link',
      provider: provider.provider,
      ...(instanceUrl ? { instanceUrl } : {}),
    }))
  ) {
    return;
  }

  // 戻ってきたときの通知はこの印だけを根拠にする（URL には何も足さない）
  markNotice(
    OAUTH_LINK_NOTICE,
    JSON.stringify({
      provider: provider.provider,
      connectionProvider: provider.connection_provider,
      instanceUrl: instanceUrl ?? '',
    } satisfies PendingLink),
  );
  startOAuth(provider.provider, {
    redirectAfter: SECURITY_PATH,
    errorRedirectAfter: SECURITY_PATH,
    instanceUrl,
  });
}

function unlinkWarning(connection: OAuthConnection): string {
  if (connection.sign_in) {
    return `${connectionProviderLabel(connection.provider)} でサインインできなくなります。`;
  }
  return connection.provider === 'discord'
    ? 'Discord アカウントとの紐づけを解除します。'
    : 'レビューした PR を、あなたの名義で Approve・変更要求しなくなります。';
}

function askUnlink(key: string) {
  confirmingKey.value = key;
  delete rowError.value[key];
}

function messageOf(e: unknown): string | undefined {
  return (e as { error?: { message?: string } }).error?.message;
}

async function onUnlink(connection: OAuthConnection) {
  const key = connectionKey(connection);
  confirmingKey.value = null;
  delete rowError.value[key];

  try {
    await disconnect.mutateAsync({
      params: {
        path: { provider: connection.provider },
        ...(connection.instance_url ? { query: { instance_url: connection.instance_url } } : {}),
      },
      parseAs: 'text',
    });
    flash.value = `${connectionProviderLabel(connection.provider)} の連携を解除しました。`;
    await queryClient.invalidateQueries({ queryKey: oauthConnectionsQueryOptions().queryKey });
  } catch (e) {
    rowError.value[key] =
      messageOf(e) === 'oauth-last-auth-method'
        ? 'これが最後の認証方法のため解除できません。先にパスワードを設定するか、別のプロバイダーを追加してください。'
        : '解除に失敗しました。時間をおいて再度お試しください。';
  }
}

async function onPasswordSet() {
  flash.value = 'パスワードを設定しました。';
  await queryClient.invalidateQueries({ queryKey: meQueryOptions().queryKey });
}
</script>

<template>
  <div class="flex flex-col gap-4">
    <div class="flex flex-col gap-1">
      <h3 class="text-base font-semibold">認証方法</h3>
      <p class="text-muted-foreground text-sm">
        Task にサインインできる方法です。少なくとも1つは残しておく必要があります。
      </p>
    </div>

    <div
      v-if="flash"
      class="flex items-center gap-2 rounded-lg border border-green-600/40 bg-green-600/5 p-3"
    >
      <PhCheckCircle class="size-4 shrink-0 text-green-700 dark:text-green-500" />
      <p class="flex-1 text-sm">{{ flash }}</p>
      <Button type="button" variant="ghost" ariaLabel="通知を閉じる" @click="flash = null">
        <template #icon><PhX class="size-4" /></template>
      </Button>
    </div>

    <p v-if="oauthFailed" role="alert" class="text-destructive text-sm">
      外部プロバイダーでの連携に失敗しました。もう一度お試しください。
    </p>
    <p v-if="reauthError" role="alert" class="text-destructive text-sm">{{ reauthError }}</p>

    <div class="divide-y overflow-hidden rounded-lg border">
      <PasswordMethodRow
        :has-password="user.has_password"
        :email="user.email"
        :resume-open="resumeSetPassword"
        @set="onPasswordSet"
      />

      <div v-if="connectionsQuery.isLoading.value" class="flex flex-col gap-2 p-4">
        <Skeleton height="2.25rem" />
      </div>

      <p
        v-else-if="connectionsQuery.isError.value"
        role="alert"
        class="text-destructive p-4 text-sm"
      >
        連携済みのプロバイダーを取得できませんでした。
      </p>

      <div v-for="item in linkedProviders" :key="item.key" class="flex flex-col">
        <div class="flex flex-wrap items-center gap-3 p-4">
          <span class="bg-secondary flex size-9 shrink-0 items-center justify-center rounded-lg">
            <component
              :is="providerIcon(connectionProviderSlug(item.connection.provider))"
              class="size-5"
            />
          </span>
          <div class="min-w-52 flex-1 overflow-hidden">
            <div class="flex flex-wrap items-center gap-2">
              <span class="text-sm font-medium">{{ item.label }}</span>
              <span class="text-muted-foreground font-mono text-xs">{{
                item.connection.provider
              }}</span>
            </div>
            <p v-if="item.connection.provider_email" class="text-muted-foreground text-xs">
              {{ item.connection.provider_email }}
            </p>
            <p
              v-if="item.connection.provider === 'discord' && item.connection.provider_login"
              class="text-muted-foreground text-xs"
            >
              {{ item.connection.provider_login }}
            </p>
            <p class="text-muted-foreground text-xs">
              接続日時 {{ formatConnectedAt(item.connection.connected_at) }}
            </p>
            <p
              v-if="item.connection.instance_url"
              class="text-muted-foreground font-mono text-xs break-all"
            >
              {{ item.connection.instance_url }}
            </p>
            <p
              v-if="item.signIn && methodCount <= 1"
              class="text-muted-foreground flex items-center gap-1 text-xs"
            >
              <PhInfo class="size-3.5 shrink-0" />
              これが最後の認証方法の可能性があります。解除するとサインインできなくなります。
            </p>
          </div>
          <Button
            type="button"
            variant="tertiary"
            class="text-(--koyori-color-danger)"
            label="解除"
            @click="askUnlink(item.key)"
          />
        </div>

        <div v-if="confirmingKey === item.key" class="px-4 pb-4 md:pl-16">
          <div class="flex flex-wrap items-center gap-3 rounded-md border p-3">
            <p class="min-w-52 flex-1 text-sm">
              <strong class="font-semibold">{{ item.label }}</strong>
              の連携を解除しますか？
              {{ unlinkWarning(item.connection) }}
            </p>
            <Button
              type="button"
              variant="danger"
              :disabled="disconnect.isPending.value"
              label="解除する"
              @click="onUnlink(item.connection)"
            />
            <Button
              type="button"
              variant="tertiary"
              label="キャンセル"
              @click="confirmingKey = null"
            />
          </div>
        </div>

        <div v-if="rowError[item.key]" class="px-4 pb-4 md:pl-16">
          <div class="border-destructive flex items-start gap-2 rounded-md border p-3">
            <PhWarningCircle class="text-destructive mt-0.5 size-4 shrink-0" />
            <p role="alert" class="flex-1 text-sm">{{ rowError[item.key] }}</p>
            <Button
              type="button"
              variant="ghost"
              ariaLabel="エラーを閉じる"
              @click="delete rowError[item.key]"
            >
              <template #icon><PhX class="size-4" /></template>
            </Button>
          </div>
        </div>
      </div>

      <template v-if="availableProviders.length > 0">
        <p class="bg-secondary text-muted-foreground px-4 py-3 text-xs font-medium">
          追加できる連携
        </p>
        <div v-for="provider in availableProviders" :key="provider.provider" class="flex flex-col">
          <div class="flex flex-wrap items-center gap-3 p-4">
            <span class="bg-secondary flex size-9 shrink-0 items-center justify-center rounded-lg">
              <component :is="providerIcon(provider.provider)" class="size-5" />
            </span>
            <div class="min-w-48 flex-1">
              <div class="flex flex-wrap items-center gap-2">
                <span class="text-sm font-medium">{{ providerLabel(provider.provider) }}</span>
                <span class="text-muted-foreground font-mono text-xs">{{ provider.provider }}</span>
              </div>
              <p class="text-muted-foreground text-xs">{{ providerHint(provider) }}</p>
            </div>
            <Button
              type="button"
              variant="tertiary"
              :disabled="
                provider.requires_instance_url &&
                (!instanceDrafts[provider.provider]?.trim() || instanceAlreadyLinked(provider))
              "
              label="連携する"
              @click="onLink(provider)"
            >
              <template #icon><PhPlus class="size-4" /></template>
            </Button>
          </div>

          <div v-if="provider.requires_instance_url" class="px-4 pb-4 md:pl-16">
            <Field
              :id="`instance-${provider.provider}`"
              label="インスタンス URL"
              :description="
                instanceAlreadyLinked(provider)
                  ? undefined
                  : 'インスタンス URL の入力が必要なプロバイダーです。承認前に指定してください。'
              "
              :error="
                instanceAlreadyLinked(provider)
                  ? 'このインスタンスは連携済みです。別のインスタンス URL を入力してください。'
                  : ''
              "
            >
              <Input
                type="url"
                input-mode="url"
                :placeholder="instanceUrlPlaceholder(provider.provider)"
                class="max-w-md [&_input]:font-mono"
                :value="instanceDrafts[provider.provider] ?? ''"
                :on-value-change="(v: string) => (instanceDrafts[provider.provider] = v)"
              />
            </Field>
          </div>
        </div>
      </template>
    </div>
    <ReauthDialog :return-path="SECURITY_PATH" />
  </div>
</template>
