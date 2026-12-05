<script setup lang="ts">
import { Alert, Button, Dialog } from '@koyori-app/ui-vue';
import { useQueryClient } from '@tanstack/vue-query';
import { computed, ref, useId, watch } from 'vue';

import TenantIcon from '@/components/tenant-rail/TenantIcon.vue';
import type { components } from '@/generated/api';
import {
  MY_INVITATIONS_PATH,
  queryErrorStatus,
  useAcceptMyInvitationMutation,
  useDeclineInvitationMutation,
  useMyInvitationsQuery,
} from '@/lib/api-vue-query';
import { useTenantStore } from '@/stores/tenant';

type Invitation = components['schemas']['ReceivedTenantInvitationResponse'];

const queryClient = useQueryClient();
const tenantStore = useTenantStore();
const listQuery = useMyInvitationsQuery();
const acceptMutation = useAcceptMyInvitationMutation();
const declineMutation = useDeclineInvitationMutation();
const pages = computed(() => listQuery.data.value?.pages ?? []);
const invitations = computed(() => {
  const unique = new Map<string, Invitation>();
  for (const page of pages.value) {
    if (!Array.isArray(page?.invitations)) continue;
    for (const invitation of page.invitations) {
      if (!unique.has(invitation.id)) unique.set(invitation.id, invitation);
    }
  }
  return [...unique.values()];
});
const expanded = ref(false);
const listId = useId();
const nextPageError = listQuery.isFetchNextPageError;
const loadingMore = listQuery.isFetchingNextPage;
const hasMore = computed(() => listQuery.hasNextPage.value && !nextPageError.value);
const canExpand = computed(
  () => invitations.value.length > 1 || hasMore.value || nextPageError.value,
);
const visibleInvitations = computed(() =>
  expanded.value ? invitations.value : invitations.value.slice(0, 1),
);
const expandLabel = computed(() => {
  const total = pages.value.at(-1)?.total;
  const hiddenCount = Math.max(invitations.value.length, typeof total === 'number' ? total : 0) - 1;
  return hiddenCount > 0 ? `他 ${hiddenCount} 件の招待を表示` : '他の招待を表示';
});
const busy = ref(false);
const actionError = ref<string | null>(null);
const declineError = ref<string | null>(null);
const declineTarget = ref<Invitation | null>(null);

watch(canExpand, (canOpen) => {
  if (!canOpen) expanded.value = false;
});

function loadMore() {
  if (busy.value || listQuery.isFetching.value) return;
  void listQuery.fetchNextPage({ cancelRefetch: false });
}

function refreshInvitations() {
  return queryClient.invalidateQueries({ queryKey: ['get', MY_INVITATIONS_PATH] });
}

async function accept(invitation: Invitation) {
  if (busy.value) return;
  busy.value = true;
  actionError.value = null;
  try {
    await acceptMutation.mutateAsync({ params: { path: { invitation_id: invitation.id } } });
  } catch (error) {
    const status = queryErrorStatus(error);
    switch (status) {
      case 404:
        actionError.value = 'この招待は使えなくなっています。';
        break;
      case 409:
        actionError.value = '既にこのテナントのメンバーです。';
        void tenantStore.refreshTenants();
        break;
      case 410:
        actionError.value = '招待の期限が切れています。招待した人に送り直してもらってください。';
        break;
      default:
        actionError.value = '参加できませんでした。時間をおいてやり直してください。';
    }
    if (status === 404 || status === 409 || status === 410) await refreshInvitations();
    busy.value = false;
    return;
  }
  window.location.assign(`/${invitation.tenant_display_id}`);
}

function closeDecline() {
  if (busy.value) return;
  declineTarget.value = null;
  declineError.value = null;
}

async function decline() {
  if (busy.value || !declineTarget.value) return;
  busy.value = true;
  actionError.value = null;
  declineError.value = null;
  try {
    await declineMutation.mutateAsync({
      params: { path: { invitation_id: declineTarget.value.id } },
    });
  } catch (error) {
    if (queryErrorStatus(error) !== 404) {
      declineError.value = '招待を辞退できませんでした。時間をおいてやり直してください。';
      busy.value = false;
      return;
    }
  }
  declineTarget.value = null;
  await refreshInvitations();
  busy.value = false;
}
</script>

<template>
  <div
    v-if="invitations.length > 0 || actionError || declineTarget"
    class="flex shrink-0 flex-col gap-2"
  >
    <Alert
      v-if="actionError"
      :message="actionError"
      :on-dismiss="busy ? undefined : () => (actionError = null)"
    />
    <div class="flex gap-2" :class="expanded ? 'flex-col' : 'flex-wrap items-center'">
      <ul
        v-if="visibleInvitations.length"
        :id="listId"
        class="flex min-w-0 flex-col gap-2"
        :class="expanded ? 'max-h-64 overflow-y-auto' : 'flex-1'"
      >
        <li
          v-for="invitation in visibleInvitations"
          :key="invitation.id"
          class="koyori-card flex shrink-0 flex-wrap items-center gap-3"
        >
          <TenantIcon
            :tenant="{
              name: invitation.tenant_name,
              icon_url: '',
              icon_emoji: invitation.tenant_icon_emoji,
            }"
            :size="24"
          />
          <div class="min-w-0 flex-1 basis-48 wrap-anywhere">
            <p class="text-sm font-medium">{{ invitation.tenant_name }} に招待されています</p>
            <p class="text-muted-foreground text-xs">
              {{ invitation.invited_by }} さんから · {{ invitation.role }}
            </p>
          </div>
          <div class="flex flex-wrap gap-2">
            <Button type="button" label="参加する" :disabled="busy" @click="accept(invitation)" />
            <Button
              type="button"
              variant="ghost"
              label="辞退"
              aria-has-popup="dialog"
              :disabled="busy"
              @click="declineTarget = invitation"
            />
          </div>
        </li>
      </ul>
      <div v-if="canExpand" class="flex flex-wrap items-center gap-2">
        <Button
          type="button"
          variant="ghost"
          :label="expanded ? '折りたたむ' : expandLabel"
          :aria-expanded="expanded"
          :aria-controls="listId"
          :disabled="busy"
          @click="expanded = !expanded"
        />
        <template v-if="expanded">
          <Button
            v-if="hasMore"
            type="button"
            variant="tertiary"
            :label="loadingMore ? '読み込み中…' : 'もっと見る'"
            :disabled="busy || listQuery.isFetching.value"
            @click="loadMore"
          />
          <template v-if="nextPageError">
            <p role="alert" class="text-destructive text-xs">続きを読み込めませんでした。</p>
            <Button
              type="button"
              variant="tertiary"
              label="もう一度読み込む"
              :disabled="busy || listQuery.isFetching.value"
              @click="loadMore"
            />
          </template>
        </template>
      </div>
    </div>
    <Dialog
      :open="declineTarget !== null"
      title="招待を辞退しますか？"
      :description="
        declineTarget
          ? `「${declineTarget.tenant_name}」への招待を辞退します。参加するには、もう一度招待してもらう必要があります。`
          : undefined
      "
      :on-close="closeDecline"
    >
      <p v-if="declineError" role="alert" class="text-destructive text-sm">{{ declineError }}</p>
      <template #actions>
        <Button
          type="button"
          variant="tertiary"
          label="キャンセル"
          :disabled="busy"
          autofocus
          @click="closeDecline"
        />
        <Button
          type="button"
          variant="danger"
          :label="busy ? '辞退しています…' : '辞退する'"
          :disabled="busy"
          @click="decline"
        />
      </template>
    </Dialog>
  </div>
</template>
