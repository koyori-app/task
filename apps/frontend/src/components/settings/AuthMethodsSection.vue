<script setup lang="ts">
import { useQueryClient } from '@tanstack/vue-query';
import { PhCheckCircle, PhInfo, PhPlus, PhWarningCircle, PhX } from '@phosphor-icons/vue';
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { Button, Skeleton } from '@koyori-app/ui-vue';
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
  providerIcon,
  providerItemLabel,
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
const reauthError = ref<string | null>(null);
/** 本人確認の後に続ける連携の追加。プロバイダーの一覧と連携一覧が届くまで待つ。 */
const resumeLink = ref<Extract<ReauthResume, { kind: 'link' }> | null>(null);
/** 本人確認の後に、初回のパスワードの欄を開く。 */
const resumeSetPassword = ref(false);
/** 連携の開始を受けてから画面を移るまで true。手動と再開が重なっても、開始は 1 回にする。 */
let linking = false;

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

/** 連携の画面からブラウザーの「戻る」で画面ごと復元された。取り消しと同じに扱い、開始し直せるようにする。 */
function onPageShow(event: PageTransitionEvent) {
  if (!event.persisted) return;
  linking = false;
  flash.value = null;
}
onUnmounted(() => window.removeEventListener('pageshow', onPageShow));

onMounted(() => {
  window.addEventListener('pageshow', onPageShow);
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

// 本人確認の間に、別のタブで連携されたり、許可の一覧から外れたりしうる。両方の一覧が届いてから判じる
watch(
  [
    resumeLink,
    providersQuery.data,
    connectionsQuery.data,
    providersQuery.isError,
    connectionsQuery.isError,
  ],
  () => {
    const pending = resumeLink.value;
    if (!pending) return;
    if (!providersQuery.data.value || !connectionsQuery.data.value) {
      if (!providersQuery.isError.value && !connectionsQuery.isError.value) return;
      resumeLink.value = null;
      reauthError.value =
        '連携の状態を確かめられなかったため、連携を始めませんでした。時間をおいて再度お試しください。';
      return;
    }
    resumeLink.value = null;
    // 印は書き換えられるので、印の URL は一覧の入口を選ぶのにだけ使い、送るのは一覧の値にする
    const provider = providers.value.find(
      (candidate) =>
        candidate.provider === pending.provider &&
        normalizeInstance(candidate.instance_url ?? '') ===
          normalizeInstance(pending.instanceUrl ?? ''),
    );
    if (!provider) {
      reauthError.value = `${providerLabel(pending.provider)} の連携先が見つかりませんでした。追加できる連携から選び直してください。`;
      return;
    }
    if (connections.value.some((connection) => isLinkedVia(connection, provider))) {
      flash.value = `本人確認ができました。${providerItemLabel(provider)} は既に連携しています。`;
      return;
    }
    void onLink(provider, true);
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
  connections.value.map((connection) => {
    const provider = providers.value.find((candidate) => isLinkedVia(connection, candidate));
    return {
      key: connectionKey(connection),
      connection,
      label: provider ? providerItemLabel(provider) : connectionProviderLabel(connection.provider),
      signIn: connection.sign_in,
    };
  }),
);

/** その連携が、一覧のこの入口（プロバイダーと instance の組）のものか。 */
function isLinkedVia(connection: OAuthConnection, provider: OAuthProvider): boolean {
  return (
    connection.provider === provider.connection_provider &&
    normalizeInstance(connection.instance_url ?? '') ===
      normalizeInstance(provider.instance_url ?? '')
  );
}

/**
 * 「追加できる連携」に出す入口。
 *
 * self-hosted は instance ごとに別の連携なので、instance まで比べて連携済みのものだけを外す。
 *
 * 突き合わせは開始用 slug ではなく `connection_provider` で行う。OIDC は連携一覧が
 * `oidc:{issuer}` を返すため、slug で比べると連携済みでも候補に残り続ける。
 *
 * 連携一覧を取得できるまでは、連携済みかどうかが分からないので何も出さない。
 */
const availableProviders = computed(() =>
  connectionsQuery.isSuccess.value
    ? providers.value.filter(
        (provider) => !connections.value.some((connection) => isLinkedVia(connection, provider)),
      )
    : [],
);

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

function providerHint(provider: OAuthProvider): string {
  if (provider.provider === 'discord') return 'Discord アカウントを連携します';
  return `${providerItemLabel(provider)} アカウントでサインインできるようにします`;
}

/** 「連携する」と再認証の後の再開が共に通る。失敗か取り消しで画面を移らなければ、次を受け付ける。 */
async function onLink(provider: OAuthProvider, resumed = false) {
  if (linking) return;
  linking = true;
  let leaving = false;
  try {
    leaving = await startLink(provider, resumed);
  } finally {
    linking = leaving;
  }
}

/** 連携の画面へ移れば true。 */
async function startLink(provider: OAuthProvider, resumed: boolean): Promise<boolean> {
  const instanceUrl = provider.instance_url ?? undefined;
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
    return false;
  }
  // 本人確認の間に、別のタブで連携されて一覧が変わりうる
  if (connections.value.some((connection) => isLinkedVia(connection, provider))) {
    flash.value = `${providerItemLabel(provider)} は既に連携しています。`;
    return false;
  }
  if (resumed) {
    flash.value = `本人確認ができました。${providerItemLabel(provider)} の連携へ進みます。`;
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
  return true;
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
        <div
          v-for="provider in availableProviders"
          :key="`${provider.provider}:${provider.instance_url ?? ''}`"
          class="flex flex-col"
        >
          <div class="flex flex-wrap items-center gap-3 p-4">
            <span class="bg-secondary flex size-9 shrink-0 items-center justify-center rounded-lg">
              <component :is="providerIcon(provider.provider)" class="size-5" />
            </span>
            <div class="min-w-48 flex-1">
              <div class="flex flex-wrap items-center gap-2">
                <span class="text-sm font-medium">{{ providerItemLabel(provider) }}</span>
                <span class="text-muted-foreground font-mono text-xs">{{ provider.provider }}</span>
              </div>
              <p class="text-muted-foreground text-xs">{{ providerHint(provider) }}</p>
            </div>
            <Button type="button" variant="tertiary" label="連携する" @click="onLink(provider)">
              <template #icon><PhPlus class="size-4" /></template>
            </Button>
          </div>
        </div>
      </template>
    </div>
    <ReauthDialog :return-path="SECURITY_PATH" />
  </div>
</template>
