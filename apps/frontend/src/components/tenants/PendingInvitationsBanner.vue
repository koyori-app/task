<script setup lang="ts">
import { Alert, Button, Dialog } from '@koyori-app/ui-vue';
import { useQueryClient } from '@tanstack/vue-query';
import { computed, ref } from 'vue';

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
const invitations = computed(() =>
  Array.isArray(listQuery.data.value) ? listQuery.data.value : [],
);
const busy = ref(false);
const actionError = ref<string | null>(null);
const declineError = ref<string | null>(null);
const declineTarget = ref<Invitation | null>(null);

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
        void tenantStore.loadTenants();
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
  <div v-if="invitations.length > 0 || actionError || declineTarget" class="flex flex-col gap-2">
    <Alert v-if="actionError" :message="actionError" :on-dismiss="() => (actionError = null)" />
    <ul v-if="invitations.length" class="flex flex-col gap-2">
      <li
        v-for="invitation in invitations"
        :key="invitation.id"
        class="koyori-card flex flex-wrap items-center gap-3"
      >
        <TenantIcon
          :tenant="{
            name: invitation.tenant_name,
            icon_url: invitation.tenant_icon_url,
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
