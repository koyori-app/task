<script setup lang="ts">
import { useQueryClient } from '@tanstack/vue-query';
import { navigate } from 'vike/client/router';
import { usePageContext } from 'vike-vue/usePageContext';
import { computed, ref, watch } from 'vue';

import { Button, Dialog, Field, Input } from '@koyori-app/ui-vue';
import ReauthDialog from '@/components/settings/ReauthDialog.vue';
import { ReauthStatusError } from '@/composables/useReauthGate';
import { REAUTH_STATUS_FAILURE, useTenantReauth } from '@/composables/useTenantReauth';
import { apiClient } from '@/lib/api-vue-query';
import type { components } from '@/generated/api';
import { useTenantStore } from '@/stores/tenant';

type TenantResponse = Pick<components['schemas']['TenantResponse'], 'id' | 'name' | 'display_id'>;

const LIST_TENANTS_PATH = '/v1/tenants' as const;
const TENANT_PATH = '/v1/tenants/{id}' as const;

const props = defineProps<{
  open: boolean;
  tenant: TenantResponse;
}>();

const emit = defineEmits<{
  'update:open': [open: boolean];
}>();

const pageContext = usePageContext();
const queryClient = useQueryClient();
const tenantStore = useTenantStore();
const isDeleting = ref(false);
const deleteError = ref<string | null>(null);
const confirmText = ref('');

const deleteMutation = apiClient.useMutation('delete', TENANT_PATH);

const settingsPath = `/${props.tenant.display_id}/settings`;
const { withReauth } = useTenantReauth(
  { kind: 'delete-tenant', tenantId: props.tenant.id },
  settingsPath,
  // 打ち込みの確認からやり直してもらう
  () => emit('update:open', true),
);

/** 打ち間違いで消えないよう、URL と同じ文字列を打たせる。 */
const canDelete = computed(() => confirmText.value === props.tenant.display_id);

watch(
  () => props.open,
  (open) => {
    if (open) {
      deleteError.value = null;
      confirmText.value = '';
    }
  },
);

function onClose() {
  // 削除の最中は閉じない（結果を見逃さないため）
  if (isDeleting.value) return;
  emit('update:open', false);
}

async function confirmDelete() {
  if (!canDelete.value || isDeleting.value) return;
  const { id, display_id: displayId } = props.tenant;
  deleteError.value = null;
  isDeleting.value = true;
  try {
    const deleted = await withReauth(() =>
      deleteMutation.mutateAsync({ params: { path: { id } } }),
    );
    if (!deleted) {
      isDeleting.value = false;
      return;
    }
  } catch (e) {
    deleteError.value =
      e instanceof ReauthStatusError ? REAUTH_STATUS_FAILURE : 'テナントを削除できませんでした';
    isDeleting.value = false;
    return;
  }

  tenantStore.removeTenant(id);
  // 一覧のキャッシュを先に変えると、このダイアログごと画面が「見つかりません」に替わる
  if (pageContext.routeParams.tenant === displayId) await leaveDeletedTenant();
  await dropFromCachedList(id);
  emit('update:open', false);
  isDeleting.value = false;
}

async function leaveDeletedTenant() {
  const next = tenantStore.tenants[0];
  const destination = next ? `/${next.display_id}/my-tasks` : '/settings/profile';
  try {
    await navigate(destination, { overwriteLastHistoryEntry: true });
  } catch {
    window.location.replace(destination);
  }
}

async function dropFromCachedList(id: string) {
  const queryKey = ['get', LIST_TENANTS_PATH];
  await queryClient.cancelQueries({ queryKey });
  queryClient.setQueriesData<{ id: string }[]>({ queryKey }, (list) =>
    list?.filter((tenant) => tenant.id !== id),
  );
  void queryClient.invalidateQueries({ queryKey });
}
</script>

<template>
  <div class="contents [--koyori-dialog-width:440px]">
    <Dialog
      :open="open"
      :title="`「${tenant.name}」を削除しますか？`"
      description="この操作は取り消せません。このテナントのプロジェクト・タスク・ラベル・招待がすべて完全に削除されます。"
      :on-close="onClose"
    >
      <div class="grid gap-4">
        <Field
          id="delete-tenant-confirm"
          :label="`確認のため ${tenant.display_id} と入力してください`"
        >
          <Input
            class="[&_input]:font-mono"
            :placeholder="tenant.display_id"
            :value="confirmText"
            :on-value-change="(v: string) => (confirmText = v)"
          />
        </Field>

        <p v-if="deleteError" role="alert" class="text-sm text-destructive">{{ deleteError }}</p>
      </div>

      <template #actions>
        <Button variant="tertiary" :disabled="isDeleting" label="キャンセル" @click="onClose" />
        <Button
          variant="danger"
          :disabled="!canDelete || isDeleting"
          label="テナントを削除"
          @click="confirmDelete"
        />
      </template>
    </Dialog>
  </div>
  <ReauthDialog :return-path="settingsPath" />
</template>
