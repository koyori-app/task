<script setup lang="ts">
import UserAvatar from '@/components/UserAvatar.vue';
import ReauthDialog from '@/components/settings/ReauthDialog.vue';
import TenantBotsSection from '@/components/tenants/TenantBotsSection.vue';
import { ReauthStatusError } from '@/composables/useReauthGate';
import { REAUTH_STATUS_FAILURE, useTenantReauth } from '@/composables/useTenantReauth';
import { rolesForAccount } from '@/lib/bot-roles';
import { useQueryClient } from '@tanstack/vue-query';
import { PhArrowClockwise, PhEnvelopeSimple, PhPaperPlaneTilt, PhX } from '@phosphor-icons/vue';
import { computed, ref, useId } from 'vue';

import { Button, Dialog, Field, Input, Picker } from '@koyori-app/ui-vue';
import {
  ASSIGNABLE_USERS_PATH,
  LIST_PROJECTS_PATH,
  TENANT_INVITATIONS_PATH,
  apiClient,
  useMeQuery,
  useTenantInvitationsQuery,
} from '@/lib/api-vue-query';
import { userProfileHref } from '@/lib/task-display';
import { MEMBER_AVATAR_COLORS } from '@/lib/user-avatar';
import type { components } from '@/generated/api';
import { useAuthStore } from '@/stores/auth';

type TenantResponse = Pick<
  components['schemas']['TenantListItemResponse'],
  'id' | 'display_id' | 'name' | 'owner_id'
>;
type TenantMemberResponse = components['schemas']['TenantMemberResponse'];
type TenantRole = components['schemas']['TenantRole'];
type TenantInvitationResponse = components['schemas']['TenantInvitationResponse'];

const MEMBERS_PATH = '/v1/tenants/{tenant_id}/members' as const;
const MEMBER_PATH = '/v1/tenants/{tenant_id}/members/{user_id}' as const;
const INVITATION_PATH = '/v1/tenants/{tenant_id}/invitations/{invitation_id}' as const;
const INVITATION_RESEND_PATH =
  '/v1/tenants/{tenant_id}/invitations/{invitation_id}/resend' as const;

/**
 * ロールを見ているのは今のところテナントメンバー管理 API だけで、Viewer と Member に
 * 書き込みの差は無い（`docs/dev/design/tenant-project-authz.md`）。読み取り専用が
 * 全経路で効くまでは、権限が絞られたと誤解させない書き方にしておく。
 */
/** `Owner` はテナントの作成者だけが持ち、選ばせない。行の説明にだけ出す。 */
const OWNER_DESCRIPTION = 'テナントの設定と削除を含む、すべての操作ができる';

const ROLES: { value: TenantRole; label: string; description: string }[] = [
  { value: 'Admin', label: 'Admin', description: 'Member と Viewer の追加・変更・削除ができる' },
  { value: 'Member', label: 'Member', description: 'タスクの作成と編集ができる' },
  {
    value: 'Viewer',
    label: 'Viewer',
    description: '今は Member と同じ（読み取り専用は未実装）',
  },
];

const props = defineProps<{ tenant: TenantResponse }>();
// 閉じた Dialog も DOM に残るため、送信ボタンを結ぶ form の id はインスタンスごとに分ける
const formId = useId();

const queryClient = useQueryClient();
const authStore = useAuthStore();

const membersQuery = apiClient.useQuery(
  'get',
  MEMBERS_PATH,
  {
    params: { path: { tenant_id: props.tenant.id } },
  },
  {
    staleTime: 60_000,
    retry: false,
  },
);
const meQuery = useMeQuery();
const currentUser = computed(() => meQuery.data.value ?? authStore.user);

const updateMutation = apiClient.useMutation('put', MEMBER_PATH);
const removeMutation = apiClient.useMutation('delete', MEMBER_PATH);

/** オーナーも `Owner` の所属行を持つので、一覧はそのまま出す。 */
const members = computed<TenantMemberResponse[]>(() => membersQuery.data.value ?? []);
const memberCount = computed(() => members.value.length);

const canManageMembers = computed(() => {
  const userId = currentUser.value?.id;
  if (!userId) return false;
  return members.value.some(
    (member) => member.user_id === userId && (member.role === 'Owner' || member.role === 'Admin'),
  );
});

/** `Admin` を付ける・外すのはオーナーだけ（backend の `TenantRole::can_manage_role` と同じ規則）。 */
const canManageAdmins = computed(() => {
  const userId = currentUser.value?.id;
  if (!userId) return false;
  return members.value.some((member) => member.user_id === userId && member.role === 'Owner');
});

/** 自分が他人に付けられるロール。 */
const assignableRoles = computed(() =>
  canManageAdmins.value ? ROLES : ROLES.filter((role) => role.value !== 'Admin'),
);

async function invalidateMembers() {
  await Promise.all([
    queryClient.invalidateQueries({ queryKey: ['get', MEMBERS_PATH] }),
    // 継承するプロジェクトの担当者の候補はテナントのメンバーから作る
    queryClient.invalidateQueries({ queryKey: ['get', ASSIGNABLE_USERS_PATH] }),
    // 自分のロールを変えると、載っていない閉じたプロジェクトに入れるかが変わる
    queryClient.invalidateQueries({ queryKey: ['get', LIST_PROJECTS_PATH] }),
  ]);
}

// 招待の一覧は管理者にしか開かない（API も 403 を返す）
const invitationsQuery = useTenantInvitationsQuery(props.tenant.id, { enabled: canManageMembers });
const invitations = computed<TenantInvitationResponse[]>(
  () => invitationsQuery.data.value?.pages.flatMap((page) => page.invitations) ?? [],
);
const invitationTotal = computed(() => invitationsQuery.data.value?.pages[0]?.total ?? 0);

const createInvitationMutation = apiClient.useMutation('post', TENANT_INVITATIONS_PATH);
const resendInvitationMutation = apiClient.useMutation('post', INVITATION_RESEND_PATH);
const deleteInvitationMutation = apiClient.useMutation('delete', INVITATION_PATH);

async function invalidateInvitations() {
  await queryClient.invalidateQueries({ queryKey: ['get', TENANT_INVITATIONS_PATH] });
}

function errorStatus(e: unknown) {
  return (e as { response?: { status?: number } }).response?.status;
}

/** オーナーは外せず、ロールも変えられない。行の見た目もそこで分ける。 */
function isOwner(member: TenantMemberResponse) {
  return member.role === 'Owner';
}

function isSelf(member: TenantMemberResponse) {
  return member.user_id === currentUser.value?.id;
}

/** 他人の `Admin` の行。オーナーでなければロールを変えられず、外せもしない。 */
function isLockedAdmin(member: TenantMemberResponse) {
  return member.role === 'Admin' && !canManageAdmins.value && !isSelf(member);
}

/** 行に出すロール。`Admin` の行には、今の値を表示するために `Admin` を残す。 */
function roleOptions(member: TenantMemberResponse) {
  return rolesForAccount(
    member.role === 'Admin' ? ROLES : assignableRoles.value,
    member.user.account_kind,
  );
}

function roleDescription(role: TenantRole) {
  if (role === 'Owner') return OWNER_DESCRIPTION;
  return ROLES.find((entry) => entry.value === role)?.description ?? '';
}

/** 頭文字から色を決める。同じ人はいつも同じ色になる。 */
function avatarColor(member: TenantMemberResponse) {
  const sum = [...member.user.username].reduce((acc, char) => acc + char.charCodeAt(0), 0);
  return MEMBER_AVATAR_COLORS[sum % MEMBER_AVATAR_COLORS.length];
}

/**
 * 同じメンバーへの PUT が並ぶと、後から完了した古い要求が最後の選択を上書きする。
 * Admin の付与・剥奪が絡むので、変更が終わる（再取得まで含む）まで全操作を止める。
 */
const busy = ref(false);

// --- Admin を付ける操作の前の本人確認 ---

const membersPath = `/${props.tenant.display_id}/settings/members`;
const reauthNotice = ref<string | null>(null);
const { withReauth } = useTenantReauth(
  { kind: 'grant-tenant-admin', tenantId: props.tenant.id },
  membersPath,
  () => {
    reauthNotice.value = '本人確認ができました。もう一度操作してください。';
  },
);

/** `Admin` を付けるときだけ、直近の本人確認を通してから送る。取り消したら送らずに false */
async function sendWithRole(role: TenantRole, send: () => Promise<unknown>): Promise<boolean> {
  reauthNotice.value = null;
  if (role === 'Admin') return withReauth(send);
  await send();
  return true;
}

// --- 招待 ---

/** 送る前の粗い形の確認。最終的な判定は API（validator の email）に任せる。 */
const EMAIL_PATTERN = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

const inviteEmail = ref('');
const inviteRole = ref<TenantRole>('Member');
const inviting = ref(false);
const inviteError = ref<string | null>(null);
const inviteNotice = ref<string | null>(null);

const inviteEmailValid = computed(() => EMAIL_PATTERN.test(inviteEmail.value.trim()));

/** 送信と再送で共通の失敗理由。 */
function sendFailure(e: unknown, fallback: string) {
  if (e instanceof ReauthStatusError) return REAUTH_STATUS_FAILURE;
  switch (errorStatus(e)) {
    case 400:
      return 'メールアドレスの形が正しくありません。';
    case 409:
      return 'このアドレスの人は既にメンバーです。';
    case 429:
      return '同じアドレスへは 1 分ほど空けてから送ってください。';
    default:
      return fallback;
  }
}

async function onInvite() {
  if (!canManageMembers.value || inviting.value || !inviteEmailValid.value) return;
  const email = inviteEmail.value.trim();
  const role = inviteRole.value;
  inviteError.value = null;
  inviteNotice.value = null;
  inviting.value = true;
  try {
    const sent = await sendWithRole(role, () =>
      createInvitationMutation.mutateAsync({
        params: { path: { tenant_id: props.tenant.id } },
        body: { email, role },
      }),
    );
    if (!sent) return;
    inviteEmail.value = '';
    inviteNotice.value = `${email} に招待を送りました。`;
    await invalidateInvitations();
  } catch (e) {
    inviteError.value = sendFailure(e, '招待を送れませんでした。');
  } finally {
    inviting.value = false;
  }
}

// --- 保留中の招待 ---

const invitationError = ref<string | null>(null);
const invitationNotice = ref<string | null>(null);

function isExpired(invitation: TenantInvitationResponse) {
  return new Date(invitation.expires_at) <= new Date();
}

function formatDate(value: string) {
  return new Date(value).toLocaleDateString('ja-JP');
}

/** `Admin` の招待を送り直せるのはオーナーだけ（取り消しは Admin もできる）。 */
function canResend(invitation: TenantInvitationResponse) {
  return canManageMembers.value && (invitation.role !== 'Admin' || canManageAdmins.value);
}

async function onResendInvitation(invitation: TenantInvitationResponse) {
  if (!canResend(invitation) || busy.value) return;
  invitationError.value = null;
  invitationNotice.value = null;
  busy.value = true;
  try {
    const sent = await sendWithRole(invitation.role, () =>
      resendInvitationMutation.mutateAsync({
        params: { path: { tenant_id: props.tenant.id, invitation_id: invitation.id } },
      }),
    );
    if (!sent) return;
    invitationNotice.value = `${invitation.email} に招待を送り直しました。`;
    await invalidateInvitations();
  } catch (e) {
    invitationError.value = sendFailure(e, '招待を送り直せませんでした。');
  } finally {
    busy.value = false;
  }
}

async function onRevokeInvitation(invitation: TenantInvitationResponse) {
  if (!canManageMembers.value || busy.value) return;
  invitationError.value = null;
  invitationNotice.value = null;
  busy.value = true;
  try {
    await deleteInvitationMutation.mutateAsync({
      params: { path: { tenant_id: props.tenant.id, invitation_id: invitation.id } },
    });
    await invalidateInvitations();
  } catch {
    invitationError.value = '招待を取り消せませんでした。';
    await invalidateInvitations();
  } finally {
    busy.value = false;
  }
}

// --- ロール変更 ---

const roleError = ref<string | null>(null);
/** 自分の Admin を落とす選択。確定すると管理操作をこの画面で取り戻せない */
const demoteTarget = ref<{ member: TenantMemberResponse; role: TenantRole } | null>(null);

function isSelfDemotion(member: TenantMemberResponse, role: TenantRole) {
  return isSelf(member) && member.role === 'Admin' && role !== 'Admin';
}

const demoteDescription = computed(() => {
  const target = demoteTarget.value;
  if (!target) return '';
  return `自分のロールを Admin から ${target.role} に変えます。メンバーの招待・ロール変更・所属の編集・除外、BOT の管理、共有プロジェクトの作成・設定変更・削除とメンバー・Webhook の管理、テナントの設定の変更、2FA 強制の切り替えと PAT の一括失効、他人のコメントや添付などの整理ができなくなります。テナントのメンバーを継承しないプロジェクトのうち、自分がメンバーに載っていないものには入れなくなります。自分で Admin に戻すこともできません（プロジェクトの Admin に個別に指定されているプロジェクトでは、メンバーと Webhook の管理だけは続けられます）。Admin に戻せるのはテナントオーナーだけです。自分が送った保留中の招待は、自分が Admin に戻るか、テナントオーナーか他の Admin が再送するまで承諾できなくなります。`;
});

function onRoleChange(member: TenantMemberResponse, role: TenantRole) {
  if (!canManageMembers.value || isOwner(member) || isLockedAdmin(member) || busy.value) return;
  if (role === member.role) return;
  if (isSelfDemotion(member, role)) {
    roleError.value = null;
    demoteTarget.value = { member, role };
    return;
  }
  void changeRole(member, role);
}

/** PUT を送って一覧を取り直す。成功なら true */
async function changeRole(member: TenantMemberResponse, role: TenantRole): Promise<boolean> {
  roleError.value = null;
  busy.value = true;
  try {
    const sent = await sendWithRole(role, () =>
      updateMutation.mutateAsync({
        params: { path: { tenant_id: props.tenant.id, user_id: member.user_id } },
        body: { role },
      }),
    );
    if (!sent) return false;
    await invalidateMembers();
    return true;
  } catch (e) {
    roleError.value =
      e instanceof ReauthStatusError ? REAUTH_STATUS_FAILURE : 'ロールを変更できませんでした。';
    // 表示は membersQuery のデータに束縛しているので、再取得で元のロールへ戻る
    await invalidateMembers();
    return false;
  } finally {
    busy.value = false;
  }
}

function onDemoteClose() {
  if (!busy.value) demoteTarget.value = null;
}

async function confirmDemote() {
  const target = demoteTarget.value;
  if (!target || busy.value) return;
  if (await changeRole(target.member, target.role)) demoteTarget.value = null;
}

// --- 所属（部署・役職・チーム） ---

const ORG_FIELDS = [
  { key: 'department', label: '部署' },
  { key: 'position', label: '役職' },
  { key: 'team', label: 'チーム' },
] as const;
type OrgField = (typeof ORG_FIELDS)[number]['key'];

function orgProfileText(member: TenantMemberResponse) {
  return ORG_FIELDS.map((field) => member[field.key])
    .filter(Boolean)
    .join(' · ');
}

const editingMember = ref<TenantMemberResponse | null>(null);
const orgDraft = ref<Record<OrgField, string>>({ department: '', position: '', team: '' });
const orgError = ref<string | null>(null);

/**
 * 管理者がメンバーの所属を直せる。オーナーの所属を直せるのは本人だけで、
 * ロール変更と除外は本人でも開かない（API も同じ）。
 */
function canEditOrg(member: TenantMemberResponse) {
  return canManageMembers.value && (!isOwner(member) || isSelf(member));
}

function openOrgEditor(member: TenantMemberResponse) {
  if (!canEditOrg(member) || busy.value) return;
  orgError.value = null;
  orgDraft.value = {
    department: member.department ?? '',
    position: member.position ?? '',
    team: member.team ?? '',
  };
  editingMember.value = member;
}

function onOrgEditorClose() {
  // 保存の最中は閉じない（結果を見逃さないため）
  if (!busy.value) editingMember.value = null;
}

/**
 * 所属の 3 欄だけを送る。`role` を送り返すと、開いている間に別の管理者が
 * 変えたロールを古い値で巻き戻してしまう。空欄は API 側で未設定（NULL）に戻る。
 */
async function onSaveOrg() {
  const member = editingMember.value;
  if (!member || !canEditOrg(member) || busy.value) return;
  orgError.value = null;
  busy.value = true;
  try {
    await updateMutation.mutateAsync({
      params: { path: { tenant_id: props.tenant.id, user_id: member.user_id } },
      body: { ...orgDraft.value },
    });
    editingMember.value = null;
    await invalidateMembers();
  } catch {
    orgError.value = '所属を保存できませんでした。';
  } finally {
    busy.value = false;
  }
}

// --- 削除 ---

const removeError = ref<string | null>(null);

/**
 * 自分自身は外せない。除名した本人はテナントへの口を失うのに、この画面と
 * テナント一覧・ストアはそのまま残り、再取得が 403 になって取り残される。
 * 退出の導線（一覧とストアを取り直して別テナントへ移す）ができるまでは塞ぐ。
 */
function canRemove(member: TenantMemberResponse) {
  return canManageMembers.value && !isOwner(member) && !isLockedAdmin(member) && !isSelf(member);
}

const removeTarget = ref<TenantMemberResponse | null>(null);

function openRemove(member: TenantMemberResponse) {
  if (!canRemove(member) || busy.value) return;
  removeError.value = null;
  removeTarget.value = member;
}

// 警告も説明に含める。説明（aria-describedby）に入れないと、開いたときに読み上げられない
const removeDescription = computed(() => {
  const target = removeTarget.value;
  if (!target) return '';
  return `「${target.user.username}」をこのテナントから外します。テナントのプロジェクトとタスクは開けなくなります（プロジェクトのメンバーに直接指定されている場合、そのプロジェクトだけは引き続き開けます）。戻すには招待し直す必要があります。`;
});

function onRemoveClose() {
  // 削除の最中は閉じない（結果を見逃さないため）
  if (!busy.value) removeTarget.value = null;
}

async function confirmRemove() {
  const target = removeTarget.value;
  if (!target || !canRemove(target) || busy.value) return;
  removeError.value = null;
  busy.value = true;
  try {
    await removeMutation.mutateAsync({
      params: { path: { tenant_id: props.tenant.id, user_id: target.user_id } },
    });
    await invalidateMembers();
    removeTarget.value = null;
  } catch {
    removeError.value = 'メンバーを外せませんでした。';
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <div class="-mx-2 min-h-0 flex-1 overflow-auto px-2">
    <div class="mx-auto w-full max-w-5xl py-6">
      <div class="mb-6">
        <h1 class="m-0 text-2xl font-bold tracking-tight">メンバー</h1>
      </div>
      <p v-if="reauthNotice" role="status" class="mb-4 text-sm">{{ reauthNotice }}</p>

      <!-- 招待 -->
      <TenantBotsSection v-if="canManageMembers" :key="tenant.id" :tenant-id="tenant.id" />
      <section v-if="canManageMembers" class="mb-7 rounded-[10px] border p-4">
        <h2 class="mb-3 text-sm font-semibold">人を招待する</h2>
        <form class="flex flex-wrap items-stretch gap-2" @submit.prevent="onInvite">
          <div class="relative min-w-[220px] flex-1">
            <PhEnvelopeSimple
              class="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
            />
            <input
              v-model="inviteEmail"
              type="email"
              required
              :disabled="inviting"
              aria-label="招待するメールアドレス"
              placeholder="name@example.com"
              class="h-9 w-full rounded-md border bg-background pl-8 pr-3 text-sm shadow-sm outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50"
            />
          </div>
          <Picker
            label="招待するロール"
            class="w-[130px]"
            :searchable="false"
            :disabled="inviting"
            :items="assignableRoles"
            :selected-values="[inviteRole]"
            :on-selection-change="(values: string[]) => (inviteRole = values[0] as TenantRole)"
          />
          <Button
            type="submit"
            :disabled="inviting || !inviteEmailValid"
            :label="inviting ? '送信中…' : '招待'"
          >
            <template #icon><PhPaperPlaneTilt class="size-4" /></template>
          </Button>
        </form>
        <p v-if="inviteError" role="alert" class="mt-2.5 text-sm text-destructive">
          {{ inviteError }}
        </p>
        <p v-else-if="inviteNotice" role="status" class="mt-2.5 text-sm">{{ inviteNotice }}</p>
        <p class="mt-2.5 text-xs text-muted-foreground">
          招待メールのリンクは 7
          日間有効です。参加できるのは、招待したアドレスでログインした人だけです。
        </p>
      </section>

      <!-- 保留中の招待 -->
      <section
        v-if="canManageMembers && (invitationTotal > 0 || invitationsQuery.isError.value)"
        class="mb-7"
      >
        <div class="mb-2.5 flex items-baseline gap-2">
          <h2 class="text-sm font-semibold">保留中の招待</h2>
          <span class="text-xs text-muted-foreground">{{ invitationTotal }}</span>
        </div>
        <p
          v-if="invitationsQuery.isError.value && !invitationsQuery.isFetchNextPageError.value"
          role="alert"
          class="text-sm text-destructive"
        >
          招待を読み込めませんでした
        </p>
        <p v-if="invitationError" role="alert" class="mb-2 text-sm text-destructive">
          {{ invitationError }}
        </p>
        <p v-else-if="invitationNotice" role="status" class="mb-2 text-sm">
          {{ invitationNotice }}
        </p>
        <ul v-if="invitations.length > 0" class="rounded-[10px] border">
          <li
            v-for="invitation in invitations"
            :key="invitation.id"
            class="flex items-center gap-3 border-b px-3.5 py-2.5 last:border-b-0"
          >
            <span
              class="flex size-[34px] shrink-0 items-center justify-center rounded-lg border border-dashed text-muted-foreground"
              aria-hidden="true"
            >
              <PhEnvelopeSimple class="size-4" />
            </span>
            <span class="min-w-0 flex-1 overflow-hidden leading-snug">
              <span class="block truncate text-sm font-medium">{{ invitation.email }}</span>
              <span class="block truncate text-xs text-muted-foreground">
                {{ invitation.role }} ·
                <span v-if="isExpired(invitation)" class="text-destructive">期限切れ</span>
                <template v-else>{{ formatDate(invitation.expires_at) }} まで有効</template>
              </span>
            </span>
            <Button
              v-if="canResend(invitation)"
              variant="ghost"
              :disabled="busy"
              class="shrink-0"
              :ariaLabel="`${invitation.email}へ招待を送り直す`"
              label="再送"
              @click="onResendInvitation(invitation)"
            >
              <template #icon><PhArrowClockwise class="size-3.5" /></template>
            </Button>
            <Button
              variant="ghost"
              :disabled="busy"
              class="shrink-0"
              :ariaLabel="`${invitation.email}への招待を取り消す`"
              @click="onRevokeInvitation(invitation)"
            >
              <template #icon><PhX class="size-3.5" /></template>
            </Button>
          </li>
        </ul>
        <p
          v-if="invitationsQuery.isFetchNextPageError.value"
          role="alert"
          class="mt-2 text-sm text-destructive"
        >
          続きを読み込めませんでした。
        </p>
        <Button
          v-if="invitationsQuery.hasNextPage.value"
          type="button"
          variant="tertiary"
          class="mt-2"
          :label="invitationsQuery.isFetchingNextPage.value ? '読み込み中…' : 'もっと見る'"
          :disabled="busy || invitationsQuery.isFetching.value"
          @click="invitationsQuery.fetchNextPage({ cancelRefetch: false })"
        />
      </section>

      <!-- メンバー -->
      <section>
        <div class="mb-2.5 flex items-baseline gap-2">
          <h2 class="text-sm font-semibold">メンバー</h2>
          <span class="text-xs text-muted-foreground">{{ memberCount }}</span>
        </div>

        <p v-if="membersQuery.isPending.value" class="text-sm text-muted-foreground">
          メンバーを読み込み中…
        </p>
        <p v-else-if="membersQuery.isError.value" role="alert" class="text-sm text-destructive">
          メンバーを読み込めませんでした
        </p>

        <template v-else>
          <p v-if="!canManageMembers" class="mb-2 text-sm text-muted-foreground" role="status">
            メンバーの招待・ロール変更・除外ができるのは、テナントオーナーと Admin だけです。
          </p>

          <p
            v-if="roleError && demoteTarget === null"
            role="alert"
            class="mb-2 text-sm text-destructive"
          >
            {{ roleError }}
          </p>

          <ul class="rounded-[10px] border">
            <li
              v-for="member in members"
              :key="member.id"
              class="flex items-center gap-3 border-b px-3.5 py-2.5 last:border-b-0"
            >
              <UserAvatar
                :user="{
                  id: member.user.id,
                  username: member.user.username,
                  avatar_url: member.user.avatar_url,
                  account_kind: member.user.account_kind,
                }"
                shape="lg"
                class="text-white"
                :style="{ background: avatarColor(member) }"
                aria-hidden="true"
              />
              <span class="min-w-0 flex-1 overflow-hidden leading-snug">
                <span class="block truncate text-sm font-medium">
                  <a
                    :href="userProfileHref(tenant.display_id, member.user_id)"
                    class="hover:underline"
                  >
                    {{ member.user.username }}
                  </a>
                  <span v-if="isSelf(member)" class="text-xs font-normal text-muted-foreground">
                    (あなた)
                  </span>
                </span>
                <!--
                  参照デザインはここにメールを出すが、`UserSummary` は
                  id / username / avatar_url しか返さない。UUID を出しても読めないので、
                  API がメールを持つまでは説明にロールの意味を出す。
                -->
                <span class="block truncate text-xs text-muted-foreground">
                  {{ roleDescription(member.role) }}
                </span>
                <span
                  v-if="orgProfileText(member)"
                  class="block truncate text-xs text-muted-foreground"
                >
                  {{ orgProfileText(member) }}
                </span>
              </span>

              <Button
                v-if="canEditOrg(member)"
                variant="ghost"
                :disabled="busy"
                class="shrink-0"
                :ariaLabel="`${member.user.username}の所属を編集`"
                label="所属を編集"
                @click="openOrgEditor(member)"
              />

              <span
                v-if="isOwner(member)"
                class="shrink-0 px-2.5 text-[13px] text-muted-foreground"
              >
                オーナー
              </span>

              <span
                v-else-if="isLockedAdmin(member)"
                class="shrink-0 px-2.5 text-[13px] text-muted-foreground"
              >
                Admin
              </span>

              <template v-else>
                <Picker
                  :label="`${member.user.username}のロール`"
                  class="w-[110px] shrink-0"
                  :searchable="false"
                  :disabled="!canManageMembers || busy"
                  :items="roleOptions(member)"
                  :selected-values="[member.role]"
                  :on-selection-change="
                    (values: string[]) => onRoleChange(member, values[0] as TenantRole)
                  "
                />
                <Button
                  variant="ghost"
                  :disabled="!canRemove(member) || busy"
                  class="shrink-0"
                  :ariaLabel="`${member.user.username}を外す`"
                  @click="openRemove(member)"
                >
                  <template #icon><PhX class="size-3.5" /></template>
                </Button>
              </template>
            </li>
          </ul>

          <p v-if="members.length === 0" class="py-6 text-center text-sm text-muted-foreground">
            メンバーがいません
          </p>
        </template>
      </section>

      <div class="contents [--koyori-dialog-width:440px]">
        <Dialog
          :open="editingMember !== null"
          :title="editingMember ? `${editingMember.user.username}の所属` : ''"
          description="このテナントでの部署・役職・チームです。空欄にすると未設定に戻ります。"
          :on-close="onOrgEditorClose"
        >
          <form :id="formId" class="flex flex-col gap-3" @submit.prevent="onSaveOrg">
            <Field
              v-for="field in ORG_FIELDS"
              :id="`org-profile-${field.key}`"
              :key="field.key"
              :label="field.label"
            >
              <Input
                :max-length="100"
                :disabled="busy"
                :value="orgDraft[field.key]"
                :on-value-change="(v: string) => (orgDraft[field.key] = v)"
              />
            </Field>
            <p v-if="orgError" role="alert" class="text-sm text-destructive">{{ orgError }}</p>
          </form>
          <template #actions>
            <Button
              type="button"
              variant="tertiary"
              :disabled="busy"
              label="キャンセル"
              @click="onOrgEditorClose"
            />
            <Button type="submit" :form="formId" :disabled="busy" label="保存" />
          </template>
        </Dialog>
        <Dialog
          :open="removeTarget !== null"
          title="メンバーを外しますか？"
          :description="removeDescription"
          :on-close="onRemoveClose"
        >
          <p v-if="removeError && removeTarget" role="alert" class="text-sm text-destructive">
            {{ removeError }}
          </p>
          <template #actions>
            <Button
              type="button"
              variant="tertiary"
              :disabled="busy"
              label="キャンセル"
              @click="onRemoveClose"
            />
            <Button
              type="button"
              variant="danger"
              :disabled="busy"
              :label="busy ? '外しています…' : '外す'"
              @click="confirmRemove"
            />
          </template>
        </Dialog>
        <Dialog
          :open="demoteTarget !== null"
          title="自分のロールを変えますか？"
          :description="demoteDescription"
          :on-close="onDemoteClose"
        >
          <p v-if="roleError && demoteTarget" role="alert" class="text-sm text-destructive">
            {{ roleError }}
          </p>
          <template #actions>
            <Button
              type="button"
              variant="tertiary"
              :disabled="busy"
              label="キャンセル"
              @click="onDemoteClose"
            />
            <Button
              type="button"
              variant="danger"
              :disabled="busy"
              :label="busy ? '変更中…' : '変更する'"
              @click="confirmDemote"
            />
          </template>
        </Dialog>
      </div>
    </div>
    <ReauthDialog :return-path="membersPath" />
  </div>
</template>
