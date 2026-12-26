<script setup lang="ts">
import { useForm } from '@tanstack/vue-form';
import { useQueryClient } from '@tanstack/vue-query';
import { OpenApiVueQueryError } from '@koyori-app/openapi-vue-query';
import { type } from 'arktype';
import { computed, useId, watch } from 'vue';

import { Button, Checkbox, Dialog, Field, Input } from '@koyori-app/ui-vue';
import { useOperationStates } from '@/composables/useOperationStates';
import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import { forgeOperationScope } from '@/composables/useTaskForge';
import { apiClient } from '@/lib/api-vue-query';

/**
 * タスクに PR を手でリンクするダイアログ（docs/dev/features/tasks/github-tasks/index.md の「API」と「画面」）。
 * リポジトリはプロジェクトの連携先で決まるので、表示するだけで選ばせない。
 * 開くたびに `v-if` でマウントし直すこと（フォームの初期化のため）。
 */
const LINK_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge/pull-requests' as const;
const FORGE_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge' as const;

const props = defineProps<{
  tenantId: string;
  projectId: string;
  taskId: string;
  /** `owner/repo`。連携先を読めない（権限が無い等）ときは null */
  repoFullName: string | null;
}>();

const emit = defineEmits<{ close: [] }>();
// 閉じた Dialog も DOM に残るため、送信ボタンを結ぶ form の id はインスタンスごとに分ける
const formId = useId();

const queryClient = useQueryClient();
const linkMutation = apiClient.useMutation('post', LINK_PATH);
// 送信中に別のタスクへ移って戻ると、前のダイアログの送信がまだ終わっていないことがある。
// 処理中と結果は宛先ごとに持ち、どのダイアログから見ても同じにする
const operations = useOperationStates();
const linkKey = computed(
  () => `${forgeOperationScope(props.tenantId, props.projectId, props.taskId)}link/`,
);
const linkState = computed(() => operations.state(linkKey.value));
const linkPending = computed(() => linkState.value?.status === 'pending');
const submitError = computed(() => {
  if (linkState.value?.status !== 'failed') return null;
  const { error } = linkState.value;
  return error instanceof OpenApiVueQueryError && error.response?.status === 409
    ? 'このプロジェクトはリポジトリと連携していません'
    : 'PR をリンクできませんでした';
});
watch(linkState, (state, before) => {
  if (before?.status === 'pending' && !state) emit('close');
});

const schema = type({
  number: /^\s*[1-9]\d{0,8}\s*$/,
  closes: 'boolean',
});

const form = useForm({
  defaultValues: { number: '', closes: false },
  validators: { onSubmit: schema },
  onSubmit: async ({ value }) => {
    const path = { tenant_id: props.tenantId, project_id: props.projectId, id: props.taskId };
    await operations.run(linkKey.value, async () => {
      await linkMutation.mutateAsync({
        params: { path },
        body: { number: Number(value.number.trim()), closes: value.closes },
      });
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['get', FORGE_PATH] }),
        queryClient.invalidateQueries({ queryKey: ['get', ACTIVITIES_PATH] }),
      ]);
    });
  },
});

function onClose() {
  // 送信中に閉じると結果を見逃す
  if (linkPending.value) return;
  operations.dismiss(linkKey.value);
  emit('close');
}
</script>

<template>
  <Dialog
    :open="true"
    title="PR をリンク"
    :description="
      repoFullName
        ? `${repoFullName} の PR をこのタスクに結びます。`
        : 'プロジェクトに連携したリポジトリの PR をこのタスクに結びます。'
    "
    :on-close="onClose"
  >
    <form :id="formId" class="flex flex-col gap-4" @submit.prevent="form.handleSubmit">
      <form.Field name="number">
        <template #default="{ field }">
          <Field
            id="forge-pr-number"
            label="PR 番号"
            :error="field.state.meta.errors.length ? 'PR 番号を数字で入力してください' : ''"
          >
            <Input
              input-mode="numeric"
              placeholder="87"
              autocomplete="off"
              :value="field.state.value"
              :on-value-change="field.handleChange"
              :on-blur="field.handleBlur"
            />
          </Field>
        </template>
      </form.Field>

      <form.Field name="closes">
        <template #default="{ field }">
          <Checkbox
            label="マージしたらこのタスクを完了にする"
            :checked="field.state.value"
            :on-checked-change="field.handleChange"
          />
        </template>
      </form.Field>

      <p v-if="submitError" role="alert" class="text-sm text-destructive">{{ submitError }}</p>
    </form>

    <template #actions>
      <Button
        type="button"
        variant="tertiary"
        :disabled="linkPending"
        label="キャンセル"
        @click="onClose"
      />
      <form.Subscribe>
        <template #default="{ canSubmit, isSubmitting }">
          <Button
            type="submit"
            :form="formId"
            :disabled="!canSubmit || isSubmitting || linkPending"
            :label="isSubmitting || linkPending ? 'リンク中…' : 'リンクする'"
          />
        </template>
      </form.Subscribe>
    </template>
  </Dialog>
</template>
