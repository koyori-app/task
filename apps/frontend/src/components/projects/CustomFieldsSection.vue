<script setup lang="ts">
import { useForm } from '@tanstack/vue-form';
import { type } from 'arktype';
import { useQuery, useQueryClient } from '@tanstack/vue-query';
import { PhArrowDown, PhArrowUp, PhPencilSimple, PhPlus, PhTrash } from '@phosphor-icons/vue';
import { computed, ref, useId } from 'vue';
import { Button, Dialog, Field, Input, Picker, Textarea } from '@koyori-app/ui-vue';
import {
  buildSelectOptions,
  CUSTOM_FIELD_TYPES,
  customFieldTypeMeta,
  moveSelectOptionRow,
  OPTION_IN_USE_PREFIX,
  parseSelectOptions,
  selectOptionsError,
  toSelectOptionRows,
  type CustomFieldSelectOption,
  type CustomFieldType,
  type SelectOptionRow,
} from '@/components/projects/custom-field-types';
import { apiClient } from '@/lib/api-vue-query';
import type { components } from '@/generated/api';

type CustomFieldResponse = components['schemas']['ProjectCustomFieldResponse'];

const FIELDS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/custom-fields' as const;
const FIELD_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/custom-fields/{field_id}' as const;

const props = defineProps<{
  tenantId: string;
  projectId: string;
}>();
// 閉じた Dialog も DOM に残るため、送信ボタンを結ぶ form の id はインスタンスごとに分ける
const formId = useId();

const queryClient = useQueryClient();

// options は computed にして props に追従させる。素のオブジェクトだと setup 時の値で
// 固定され、プロジェクトを切り替えたときに一覧だけが前のプロジェクトのまま残る
const listQuery = useQuery(
  computed(() =>
    apiClient.queryOptions('get', FIELDS_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    }),
  ),
);
const fields = computed(() => listQuery.data.value?.fields ?? []);

const createMutation = apiClient.useMutation('post', FIELDS_PATH);
const updateMutation = apiClient.useMutation('patch', FIELD_PATH);
const deleteMutation = apiClient.useMutation('delete', FIELD_PATH);

const isFormOpen = ref(false);
const editingField = ref<CustomFieldResponse | null>(null);
const formError = ref<string | null>(null);
// 編集中の選択肢。新しい行は value が無く、添字は入れ替えでずれるので、v-for の key は連番で持つ
let nextRowKey = 0;
const withRowKey = (row: SelectOptionRow) => ({ ...row, key: nextRowKey++ });
const optionRows = ref<ReturnType<typeof withRowKey>[]>([]);
const deleteTarget = ref<CustomFieldResponse | null>(null);
const deleteError = ref<string | null>(null);

// backend の CreateCustomFieldRequest / UpdateCustomFieldRequest（length(min=1, max=100)）と同じ制約。
// validator crate は chars().count()（コードポイント単位）で数えるため、UTF-16 単位の
// String.length / maxlength ではなく Array.from で数える（絵文字を 2 と数えない）
const nonBlankName = type('string').narrow((name) => {
  const length = Array.from(name.trim()).length;
  return length >= 1 && length <= 100;
});

const schema = type({
  name: nonBlankName,
  fieldType: "'text'|'number'|'select'|'date'|'url'|'checkbox'",
  optionsText: 'string',
});

const form = useForm({
  defaultValues: { name: '', fieldType: 'text' as CustomFieldType, optionsText: '' },
  validators: { onSubmit: schema },
  onSubmit: async ({ value }) => {
    formError.value = null;
    const target = editingField.value;
    try {
      if (target) {
        // field_type は PATCH で変更できないが、select 型は選択肢を更新できる
        const body: { name: string; options?: CustomFieldSelectOption[] } = {
          name: value.name.trim(),
        };
        if (target.field_type === 'select') {
          // 選択肢に触れていなければ options を送らない（backend は未指定なら既存値を保持する）
          const originalRows = toSelectOptionRows(target.options);
          const built = buildSelectOptions(optionRows.value, originalRows);
          const original = buildSelectOptions(originalRows, originalRows);
          if (JSON.stringify(built) !== JSON.stringify(original)) {
            if ('error' in built) {
              formError.value = built.error;
              return;
            }
            body.options = built.options;
          }
        }
        await updateMutation.mutateAsync({
          params: {
            path: { tenant_id: props.tenantId, project_id: props.projectId, field_id: target.id },
          },
          body,
        });
      } else {
        const options = parseSelectOptions(value.optionsText);
        if (value.fieldType === 'select') {
          formError.value = selectOptionsError(options);
          if (formError.value) return;
        }
        await createMutation.mutateAsync({
          params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
          body: {
            name: value.name.trim(),
            field_type: value.fieldType,
            // select 以外に options を送ると backend が 400 を返す
            ...(value.fieldType === 'select' ? { options } : {}),
          },
        });
      }
      await queryClient.invalidateQueries({ queryKey: ['get', FIELDS_PATH] });
      isFormOpen.value = false;
    } catch (error) {
      // useMutation は OpenApiVueQueryError を投げ、サーバーの本文は `.error` に入る
      const message = (error as { error?: { message?: unknown } }).error?.message;
      if (target && typeof message === 'string' && message.startsWith(OPTION_IN_USE_PREFIX)) {
        formError.value = message;
        // 別の人が足した選択肢が理由のことがあるので、開き直したときに最新の行が出るようにする
        void queryClient.invalidateQueries({ queryKey: ['get', FIELDS_PATH] });
        return;
      }
      formError.value = target
        ? 'カスタムフィールドを更新できませんでした'
        : 'カスタムフィールドを追加できませんでした';
    }
  },
});

const formFieldType = form.useStore((state) => state.values.fieldType);

const isSaving = computed(() => createMutation.isPending.value || updateMutation.isPending.value);

const submitLabel = computed(() => {
  if (isSaving.value) return editingField.value ? '保存中…' : '追加中…';
  return editingField.value ? '保存する' : '追加する';
});

function openAdd() {
  editingField.value = null;
  formError.value = null;
  form.reset();
  isFormOpen.value = true;
}

function openEdit(field: CustomFieldResponse) {
  editingField.value = field;
  formError.value = null;
  form.reset();
  form.setFieldValue('name', field.name);
  form.setFieldValue('fieldType', field.field_type);
  optionRows.value = toSelectOptionRows(field.options).map(withRowKey);
  isFormOpen.value = true;
}

function optionRowName(row: SelectOptionRow, index: number) {
  const label = row.label.trim();
  return label ? `選択肢「${label}」` : `選択肢 ${index + 1} `;
}

function onFormClose() {
  // 保存リクエスト進行中はダイアログを閉じない（結果の見逃し防止）
  if (isSaving.value) return;
  isFormOpen.value = false;
}

function openDelete(field: CustomFieldResponse) {
  deleteError.value = null;
  deleteTarget.value = field;
}

function onDeleteClose() {
  if (deleteMutation.isPending.value) return;
  deleteTarget.value = null;
}

async function confirmDelete() {
  const target = deleteTarget.value;
  if (!target) return;
  deleteError.value = null;
  try {
    await deleteMutation.mutateAsync({
      params: {
        path: { tenant_id: props.tenantId, project_id: props.projectId, field_id: target.id },
      },
    });
    await queryClient.invalidateQueries({ queryKey: ['get', FIELDS_PATH] });
    deleteTarget.value = null;
  } catch {
    deleteError.value = 'カスタムフィールドを削除できませんでした';
  }
}
</script>

<template>
  <div>
    <div class="mb-5 flex items-center justify-between gap-4 border-b pb-4">
      <h2 class="text-xl font-semibold">カスタムフィールド</h2>
      <Button
        type="button"
        variant="tertiary"
        class="shrink-0"
        label="フィールドを追加"
        @click="openAdd"
      >
        <template #icon><PhPlus class="size-4" /></template>
      </Button>
    </div>
    <p class="mb-4 text-sm text-muted-foreground">
      このプロジェクトのすべてのタスクに表示される追加の属性です。
    </p>

    <p v-if="listQuery.isPending.value" class="text-sm text-muted-foreground">読み込み中…</p>
    <p v-else-if="listQuery.isError.value" role="alert" class="text-sm text-destructive">
      カスタムフィールドを読み込めませんでした
    </p>
    <p v-else-if="fields.length === 0" class="text-sm text-muted-foreground">
      カスタムフィールドはまだありません
    </p>
    <ul v-else class="overflow-hidden rounded-lg border" aria-label="カスタムフィールド一覧">
      <li
        v-for="field in fields"
        :key="field.id"
        class="flex items-center gap-3 border-b px-3.5 py-3 last:border-b-0"
      >
        <component
          :is="customFieldTypeMeta(field.field_type).icon"
          class="size-4 shrink-0 text-muted-foreground"
          aria-hidden="true"
        />
        <span class="min-w-0 flex-1 truncate text-sm font-medium">{{ field.name }}</span>
        <span
          class="shrink-0 rounded-full border px-2.5 py-0.5 text-[11px] font-medium text-muted-foreground"
        >
          {{ customFieldTypeMeta(field.field_type).label }}
        </span>
        <!-- 編集は押した時点の行を写すので、一覧の取り直し中（通信断での一時停止も含む）は古い選択肢で開かせない -->
        <button
          type="button"
          class="inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground disabled:opacity-50"
          :disabled="listQuery.fetchStatus.value !== 'idle'"
          :aria-label="`${field.name} を編集`"
          @click="openEdit(field)"
        >
          <PhPencilSimple class="size-4" />
        </button>
        <button
          type="button"
          class="inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-destructive"
          :aria-label="`${field.name} を削除`"
          @click="openDelete(field)"
        >
          <PhTrash class="size-4" />
        </button>
      </li>
    </ul>

    <!-- 追加・編集ダイアログ -->
    <Dialog
      :open="isFormOpen"
      :title="editingField ? 'フィールドを編集' : 'フィールドを追加'"
      :description="
        editingField
          ? '名前を変更できます。型は変更できません。'
          : 'タスクに表示されるフィールドの名前と型を設定します。'
      "
      :on-close="onFormClose"
    >
      <form :id="formId" class="flex flex-col gap-4" @submit.prevent="form.handleSubmit">
        <form.Field name="name">
          <template #default="{ field }">
            <Field
              :id="field.name"
              label="名前"
              :error="
                field.state.meta.isTouched && field.state.meta.errors.length
                  ? '名前は 1〜100 文字で入力してください'
                  : ''
              "
            >
              <Input
                placeholder="例: 見積もり"
                :value="field.state.value"
                :on-value-change="field.handleChange"
                :on-blur="field.handleBlur"
              />
            </Field>
          </template>
        </form.Field>

        <!-- 型は作成時のみ選択可（PATCH で変更できないため編集時は非表示） -->
        <form.Field v-if="!editingField" name="fieldType">
          <template #default="{ field }">
            <Field id="custom-field-type" label="型">
              <Picker
                top-layer
                label="型"
                :searchable="false"
                :items="CUSTOM_FIELD_TYPES"
                :selected-values="[field.state.value]"
                :on-selection-change="
                  (values: string[]) => field.handleChange(values[0] as CustomFieldType)
                "
              />
            </Field>
          </template>
        </form.Field>

        <!-- 編集は行ごと。表示名を書き換えても、タスクが持つ value は変わらない -->
        <fieldset v-if="editingField?.field_type === 'select'" class="min-w-0">
          <legend class="mb-2 text-sm font-medium">選択肢</legend>
          <ul v-if="optionRows.length > 0" class="mb-2 flex flex-col gap-2">
            <li v-for="(row, index) in optionRows" :key="row.key" class="flex items-center gap-2">
              <div class="min-w-0 flex-1">
                <Input
                  :aria-label="`選択肢 ${index + 1} の表示名`"
                  :value="row.label"
                  :on-value-change="(label: string) => (row.label = label)"
                />
              </div>
              <span class="w-14 shrink-0 truncate text-xs text-muted-foreground sm:w-20">
                <span
                  v-if="row.value !== null && row.value !== row.label"
                  :title="`値: ${row.value}`"
                  ><span class="sr-only">値: </span>{{ row.value }}</span
                >
              </span>
              <div class="flex shrink-0">
                <Button
                  type="button"
                  variant="ghost"
                  :disabled="index === 0"
                  :ariaLabel="`${optionRowName(row, index)}を上へ`"
                  @click="optionRows = moveSelectOptionRow(optionRows, index, -1)"
                >
                  <template #icon><PhArrowUp class="size-4" /></template>
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  :disabled="index === optionRows.length - 1"
                  :ariaLabel="`${optionRowName(row, index)}を下へ`"
                  @click="optionRows = moveSelectOptionRow(optionRows, index, 1)"
                >
                  <template #icon><PhArrowDown class="size-4" /></template>
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  :ariaLabel="`${optionRowName(row, index)}を外す`"
                  @click="optionRows.splice(index, 1)"
                >
                  <template #icon><PhTrash class="size-4" /></template>
                </Button>
              </div>
            </li>
          </ul>
          <Button
            type="button"
            variant="tertiary"
            label="選択肢を追加"
            @click="optionRows.push(withRowKey({ value: null, label: '' }))"
          >
            <template #icon><PhPlus class="size-4" /></template>
          </Button>
        </fieldset>

        <form.Field v-else-if="formFieldType === 'select'" name="optionsText">
          <template #default="{ field }">
            <Field :id="field.name" label="選択肢（1行に1つ）">
              <Textarea
                :rows="4"
                placeholder="高&#10;中&#10;低"
                :value="field.state.value"
                :on-value-change="field.handleChange"
              />
            </Field>
          </template>
        </form.Field>

        <p v-if="formError" role="alert" class="text-sm break-words text-destructive">
          {{ formError }}
        </p>
      </form>
      <template #actions>
        <Button
          type="button"
          variant="tertiary"
          :disabled="isSaving"
          label="キャンセル"
          @click="onFormClose"
        />
        <form.Subscribe>
          <template #default="{ canSubmit, isSubmitting }">
            <Button
              type="submit"
              :form="formId"
              :disabled="!canSubmit || isSubmitting || isSaving"
              :label="submitLabel"
            />
          </template>
        </form.Subscribe>
      </template>
    </Dialog>

    <!-- 削除確認ダイアログ -->
    <Dialog
      :open="deleteTarget !== null"
      title="カスタムフィールドを削除しますか？"
      :description="
        deleteTarget
          ? `「${deleteTarget.name}」を削除します。タスクに設定された値も失われます。この操作は取り消せません。`
          : ''
      "
      :on-close="onDeleteClose"
    >
      <p v-if="deleteError" role="alert" class="text-sm text-destructive">{{ deleteError }}</p>
      <template #actions>
        <Button
          type="button"
          variant="tertiary"
          :disabled="deleteMutation.isPending.value"
          label="キャンセル"
          @click="onDeleteClose"
        />
        <Button
          type="button"
          variant="danger"
          :disabled="deleteMutation.isPending.value"
          :label="deleteMutation.isPending.value ? '削除中…' : '削除する'"
          @click="confirmDelete"
        />
      </template>
    </Dialog>
  </div>
</template>
