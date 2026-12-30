<script setup lang="ts">
import { SmilePlus } from '@lucide/vue';
import { useForm } from '@tanstack/vue-form';
import { type } from 'arktype';
import { useQueryClient } from '@tanstack/vue-query';
import { computed, ref, useId, watch } from 'vue';
import { Button, Dialog, Field, Input, Textarea } from '@koyori-app/ui-vue';
import AnchoredPanel from '@/components/reactions/AnchoredPanel.vue';
import EmojiPicker from '@/components/reactions/EmojiPicker.vue';
import { apiClient } from '@/lib/api-vue-query';
import type { components } from '@/generated/api';

type LabelResponse = components['schemas']['LabelResponse'];

const LABELS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/labels' as const;
const LABEL_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/labels/{id}' as const;

/** ラベル色のプリセット（自由入力も可） */
const LABEL_COLOR_PRESETS = [
  '#ef4444',
  '#f97316',
  '#f59e0b',
  '#22c55e',
  '#06b6d4',
  '#3b82f6',
  '#8b5cf6',
  '#ec4899',
  '#64748b',
] as const;

const COLOR_PATTERN = /^#[0-9a-fA-F]{6}$/;

/**
 * ラベルの作成・編集ダイアログ。`label` が null なら作成、あれば編集。
 * フォーム初期値を props から取るため、親は開くたびに `v-if` でマウントし直すこと。
 */
const props = defineProps<{
  tenantId: string;
  projectId: string;
  label: LabelResponse | null;
}>();

const emit = defineEmits<{ close: [] }>();
// 閉じた Dialog も DOM に残るため、送信ボタンを結ぶ form の id はインスタンスごとに分ける
const formId = useId();

const queryClient = useQueryClient();
const submitError = ref<string | null>(null);

// backend の CreateLabelRequest / UpdateLabelRequest（length(min=1, max=100)）と同じ制約。
// validator crate は chars().count()（コードポイント単位）で数えるため、UTF-16 単位の
// String.length / maxlength ではなく Array.from で数える（絵文字を 2 と数えない）。
// 編集では変えた欄だけを検証して送る（上限を超えた既存の値があっても、ほかの欄は保存できる）
const nonBlankName = type('string').narrow((name) => {
  const length = Array.from(name.trim()).length;
  return name === props.label?.name || (length >= 1 && length <= 100);
});

// 説明の上限も同じ DTO（length(max=1000)）に合わせる
const limitedDescription = type('string').narrow(
  (description) =>
    description === props.label?.description || Array.from(description.trim()).length <= 1_000,
);

const validColor = type('string').narrow(
  (color) => color === props.label?.color || COLOR_PATTERN.test(color),
);

const schema = type({
  name: nonBlankName,
  color: validColor,
  description: limitedDescription,
  icon_emoji: 'string | null',
});

const createMutation = apiClient.useMutation('post', LABELS_PATH);
const updateMutation = apiClient.useMutation('put', LABEL_PATH);

const isPending = computed(() => createMutation.isPending.value || updateMutation.isPending.value);

const form = useForm({
  defaultValues: {
    name: props.label?.name ?? '',
    color: props.label?.color ?? LABEL_COLOR_PRESETS[0],
    description: props.label?.description ?? '',
    icon_emoji: (props.label?.icon_emoji ?? null) as string | null,
  },
  validators: { onSubmit: schema },
  onSubmit: async ({ value }) => {
    submitError.value = null;
    const body = {
      name: value.name.trim(),
      color: value.color,
      description: value.description.trim(),
    };
    try {
      if (props.label) {
        // 絵文字は変えたときだけ送る。外したときは clear_icon_emoji で色の丸に戻す
        const original = props.label.icon_emoji ?? null;
        const emojiChange =
          value.icon_emoji === original
            ? {}
            : value.icon_emoji
              ? { icon_emoji: value.icon_emoji }
              : { clear_icon_emoji: true };
        await updateMutation.mutateAsync({
          params: {
            path: { tenant_id: props.tenantId, project_id: props.projectId, id: props.label.id },
          },
          body: {
            ...(value.name !== props.label.name ? { name: body.name } : {}),
            ...(value.color !== props.label.color ? { color: body.color } : {}),
            ...(value.description !== props.label.description
              ? { description: body.description }
              : {}),
            ...emojiChange,
          },
        });
      } else {
        await createMutation.mutateAsync({
          params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
          body: value.icon_emoji ? { ...body, icon_emoji: value.icon_emoji } : body,
        });
      }
      await queryClient.invalidateQueries({ queryKey: ['get', LABELS_PATH] });
      emit('close');
    } catch {
      submitError.value = 'ラベルを保存できませんでした';
    }
  },
});

// 絵文字があるあいだは色がどこにも出ないので、色の欄を隠す（値は保つ）
const iconEmoji = form.useStore((state) => state.values.icon_emoji);

// 不正な色のまま色の欄を隠すと、送信時の検証で止まっても理由がどこにも出ない。
// 絵文字を選ぶときは、直前の有効な色（無ければ既定色）へ戻してから隠す
const color = form.useStore((state) => state.values.color);
let lastValidColor: string = COLOR_PATTERN.test(color.value) ? color.value : LABEL_COLOR_PRESETS[0];
watch(color, (value) => {
  if (COLOR_PATTERN.test(value)) lastValidColor = value;
});

const emojiButtonRef = ref<HTMLButtonElement | null>(null);
const emojiPickerOpen = ref(false);

function closeEmojiPicker(restoreFocus: boolean) {
  emojiPickerOpen.value = false;
  if (restoreFocus) emojiButtonRef.value?.focus();
}

function selectEmoji(emoji: string) {
  if (!COLOR_PATTERN.test(form.getFieldValue('color'))) {
    form.setFieldValue('color', lastValidColor);
  }
  form.setFieldValue('icon_emoji', emoji);
  closeEmojiPicker(true);
}

function onClose() {
  // 保存リクエスト進行中はダイアログを閉じない（結果の見逃し防止）
  if (isPending.value) return;
  emit('close');
}
</script>

<template>
  <Dialog
    :open="true"
    :title="label ? 'ラベルを編集' : 'ラベルを作成'"
    description="タスクの分類に使う名前・絵文字または色・説明を設定します。"
    :on-close="onClose"
  >
    <form :id="formId" class="flex flex-col gap-4" @submit.prevent="form.handleSubmit">
      <form.Field name="name">
        <template #default="{ field }">
          <Field
            id="label-name"
            label="名前"
            :error="field.state.meta.errors.length ? '名前は 1〜100 文字で入力してください' : ''"
          >
            <Input
              placeholder="bug"
              :value="field.state.value"
              :on-value-change="field.handleChange"
              :on-blur="field.handleBlur"
            />
          </Field>
        </template>
      </form.Field>

      <form.Field name="icon_emoji">
        <template #default="{ field }">
          <Field id="label-emoji" label="絵文字">
            <div class="flex items-center gap-2">
              <button
                ref="emojiButtonRef"
                type="button"
                class="inline-flex size-9 items-center justify-center rounded-md border text-lg leading-none hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring"
                :aria-label="
                  field.state.value ? `絵文字 ${field.state.value} を変更` : '絵文字を選ぶ'
                "
                aria-haspopup="dialog"
                :aria-expanded="emojiPickerOpen"
                @click="emojiPickerOpen = !emojiPickerOpen"
              >
                <span v-if="field.state.value" aria-hidden="true">{{ field.state.value }}</span>
                <SmilePlus v-else :size="16" aria-hidden="true" />
              </button>
              <Button
                v-if="field.state.value"
                type="button"
                variant="ghost"
                label="絵文字なし"
                @click="field.handleChange(null)"
              />
            </div>
          </Field>
          <AnchoredPanel
            v-if="emojiPickerOpen"
            :anchor="emojiButtonRef"
            light-dismiss
            @dismiss="closeEmojiPicker(false)"
          >
            <!-- ラベルは版で絞らない（タスクの例の 🫟 は Unicode 16） -->
            <EmojiPicker
              all-versions
              :selected="field.state.value ? [field.state.value] : []"
              @select="selectEmoji"
              @close="closeEmojiPicker(true)"
            />
          </AnchoredPanel>
        </template>
      </form.Field>

      <form.Field v-if="!iconEmoji" name="color">
        <template #default="{ field }">
          <Field
            id="label-color"
            label="色"
            :error="field.state.meta.errors.length ? '色は #RRGGBB 形式で入力してください' : ''"
          >
            <div class="flex flex-wrap items-center gap-1.5" role="group" aria-label="色プリセット">
              <button
                v-for="preset in LABEL_COLOR_PRESETS"
                :key="preset"
                type="button"
                class="size-6 rounded-full border"
                :class="
                  field.state.value.toLowerCase() === preset
                    ? 'ring-2 ring-ring ring-offset-2 ring-offset-background'
                    : ''
                "
                :style="{ backgroundColor: preset }"
                :aria-label="`色 ${preset}`"
                :aria-pressed="field.state.value.toLowerCase() === preset"
                @click="field.handleChange(preset)"
              />
            </div>
            <!-- 文字数は送信時に COLOR_PATTERN で検証する -->
            <Input
              class="max-w-[120px] [&_input]:font-mono"
              :value="field.state.value"
              :on-value-change="field.handleChange"
              :on-blur="field.handleBlur"
            />
          </Field>
        </template>
      </form.Field>

      <form.Field name="description">
        <template #default="{ field }">
          <Field
            id="label-description"
            label="説明"
            :error="field.state.meta.errors.length ? '説明は 1,000 文字以内で入力してください' : ''"
          >
            <Textarea
              :rows="2"
              placeholder="このラベルの用途（任意）"
              :value="field.state.value"
              :on-value-change="field.handleChange"
            />
          </Field>
        </template>
      </form.Field>

      <p v-if="submitError" role="alert" class="text-sm text-destructive">{{ submitError }}</p>
    </form>

    <template #actions>
      <Button
        type="button"
        variant="tertiary"
        :disabled="isPending"
        label="キャンセル"
        @click="emit('close')"
      />
      <form.Subscribe>
        <template #default="{ canSubmit, isSubmitting }">
          <Button
            type="submit"
            :form="formId"
            :disabled="!canSubmit || isSubmitting || isPending"
            :label="isSubmitting || isPending ? '保存中…' : label ? '変更を保存' : 'ラベルを作成'"
          />
        </template>
      </form.Subscribe>
    </template>
  </Dialog>
</template>
