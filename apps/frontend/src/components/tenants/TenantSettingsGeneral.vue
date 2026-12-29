<script setup lang="ts">
import { useQueryClient } from '@tanstack/vue-query';
import { computed, onBeforeUnmount, reactive, ref, shallowRef, watch } from 'vue';

import TenantIconPicker from '@/components/tenants/TenantIconPicker.vue';
import { Button, Field, Input, Picker, Textarea } from '@koyori-app/ui-vue';
import DeleteTenantDialog from '@/components/tenants/DeleteTenantDialog.vue';
import { apiClient, fetchClient } from '@/lib/api-vue-query';
import type { components } from '@/generated/api';
import { isTenantAdmin, isTenantOwner } from '@/lib/tenant-permissions';
import { useTenantStore } from '@/stores/tenant';

type TenantResponse = Omit<components['schemas']['TenantListItemResponse'], 'membership'>;

const LIST_TENANTS_PATH = '/v1/tenants' as const;
const TENANT_PATH = '/v1/tenants/{id}' as const;
const apiBase = (import.meta.env.VITE_API_BASE ?? '/api').replace(/\/$/, '');

const props = defineProps<{ tenant: components['schemas']['TenantListItemResponse'] }>();

const queryClient = useQueryClient();
const tenantStore = useTenantStore();
const submitError = ref<string | null>(null);
const isDeleteOpen = ref(false);

const canEditGeneral = computed(() => isTenantAdmin(props.tenant));
const isOwner = computed(() => isTenantOwner(props.tenant));

function editableValues(tenant: TenantResponse) {
  return {
    name: tenant.name,
    description: tenant.description,
    iconUrl: tenant.icon_url ?? '',
    emoji: tenant.icon_emoji ?? null,
  };
}

const saved = shallowRef(editableValues(props.tenant));
const draft = reactive({ ...saved.value });
const image = shallowRef<{ file: File; preview: string } | null>(null);
const imageError = ref<string>();
const saving = ref(false);
let editSession = 0;

function releaseImage() {
  if (image.value) URL.revokeObjectURL(image.value.preview);
  image.value = null;
  imageError.value = undefined;
}

function selectImage(file: File) {
  if (!canEditGeneral.value || saving.value) return;
  if (file.size > 2 * 1024 * 1024) {
    imageError.value = '画像のサイズは 2 MiB までです。';
    return;
  }
  releaseImage();
  image.value = { file, preview: URL.createObjectURL(file) };
  submitError.value = null;
}

function removeImage() {
  if (!canEditGeneral.value || saving.value) return;
  releaseImage();
  draft.iconUrl = '';
}

function receiveSaved(tenant: TenantResponse) {
  const next = editableValues(tenant);
  for (const field of ['name', 'description'] as const) {
    if (draft[field] === saved.value[field]) draft[field] = next[field];
  }
  if (draft.iconUrl === saved.value.iconUrl && draft.emoji === saved.value.emoji) {
    draft.iconUrl = next.iconUrl;
    draft.emoji = next.emoji;
  }
  saved.value = next;
}

watch(
  () => props.tenant,
  (tenant, previous) => {
    if (tenant.id !== previous.id) {
      editSession++;
      saving.value = false;
      saved.value = editableValues(tenant);
      discard();
    } else if (!saving.value) {
      receiveSaved(tenant);
    }
  },
);

onBeforeUnmount(() => {
  editSession++;
  releaseImage();
});

const changes = computed<components['schemas']['UpdateTenantRequest']>(() => {
  const body: components['schemas']['UpdateTenantRequest'] = {};
  if (draft.name !== saved.value.name) body.name = draft.name.trim();
  if (draft.description !== saved.value.description) body.description = draft.description;
  if (!image.value) {
    if (draft.iconUrl !== saved.value.iconUrl) body.icon_url = draft.iconUrl;
    if (draft.emoji !== saved.value.emoji) {
      if (!draft.iconUrl) body.icon_url = '';
      if (draft.emoji) body.icon_emoji = draft.emoji;
      else body.clear_icon_emoji = true;
    }
  }
  return body;
});
const isDirty = computed(() => !!image.value || Object.keys(changes.value).length > 0);

// backend の UpdateTenantRequest と同じ上限（文字数）。
// validator crate はコードポイント単位で数えるので、String.length ではなく Array.from で数える
const NAME_MAX = 255;
const DESCRIPTION_MAX = 10_000;

// 送る値（変えた欄だけ）で数える。上限を超えた既存の値があっても、ほかの欄は保存できる
const nameTooLong = computed(() => Array.from(changes.value.name ?? '').length > NAME_MAX);
const descriptionTooLong = computed(
  () => Array.from(changes.value.description ?? '').length > DESCRIPTION_MAX,
);

const canSave = computed(
  () =>
    canEditGeneral.value &&
    !saving.value &&
    isDirty.value &&
    draft.name.trim().length > 0 &&
    !nameTooLong.value &&
    !descriptionTooLong.value,
);

const updateMutation = apiClient.useMutation('put', TENANT_PATH);

function discard() {
  releaseImage();
  Object.assign(draft, saved.value);
  submitError.value = null;
}

async function save() {
  if (!canSave.value) return;
  const { id } = props.tenant;
  const session = editSession;
  const isCurrent = () => session === editSession && id === props.tenant.id;
  const body = changes.value;
  const file = image.value?.file;
  saving.value = true;
  submitError.value = null;
  // 後の画像のアップロードが失敗しても、保存できた変更は一覧へ反映する
  let persisted = false;
  try {
    if (Object.keys(body).length > 0) {
      const updated = await updateMutation.mutateAsync({ params: { path: { id } }, body });
      persisted = true;
      if (!isCurrent()) return;
      saved.value = editableValues(updated);
      Object.assign(draft, saved.value);
    }
    if (file) {
      const form = new FormData();
      form.append('file', file);
      const response = await fetch(`${apiBase}/v1/tenants/${id}/icon`, {
        method: 'POST',
        credentials: 'include',
        body: form,
      });
      if (!response.ok) {
        if (isCurrent() && (response.status === 400 || response.status === 413)) {
          submitError.value = 'PNG・JPEG（2 MiB まで）の画像を選んでください。';
          return;
        }
        throw new Error(`Icon upload failed (${response.status})`);
      }
      const updated = (await response.json()) as TenantResponse;
      persisted = true;
      if (!isCurrent()) return;
      saved.value = editableValues(updated);
      Object.assign(draft, saved.value);
      releaseImage();
    }
  } catch {
    if (isCurrent()) submitError.value = 'テナントを更新できませんでした';
  } finally {
    if (persisted) {
      try {
        await queryClient.invalidateQueries({ queryKey: ['get', LIST_TENANTS_PATH] });
        if (isCurrent()) await tenantStore.loadTenants();
      } catch {
        if (isCurrent()) submitError.value ??= 'テナントを更新できませんでした';
      }
    }
    if (isCurrent()) saving.value = false;
  }
}

/**
 * 既定値とアクセス。API に持ち場がまだ無いので、画面の形だけを先に作る。
 * 保存対象には含めない。
 */
const defaults = reactive({
  timezone: 'Asia/Tokyo (JST)',
  weekStart: '月曜',
  priority: 'Medium',
  visibility: 'テナントのメンバー',
});

const DEFAULT_FIELDS = [
  {
    key: 'timezone',
    label: 'タイムゾーン',
    choices: ['Asia/Tokyo (JST)', 'UTC', 'America/Los_Angeles (PT)', 'Europe/Berlin (CET)'],
  },
  { key: 'weekStart', label: '週の開始', choices: ['月曜', '日曜', '土曜'] },
  { key: 'priority', label: 'タスクの既定の優先度', choices: ['High', 'Medium', 'Low'] },
  {
    key: 'visibility',
    label: 'プロジェクトの既定の公開範囲',
    choices: ['テナントのメンバー', 'プロジェクトのメンバーのみ'],
  },
] as const;

const flags = reactive({
  openJoin: true,
  requireVerify: true,
});

const ACCESS_FLAGS = [
  {
    key: 'openJoin',
    label: 'メールのドメインで参加を許す',
    desc: '同じドメインのアドレスを持つ人が、招待なしで参加できます。',
  },
  {
    key: 'requireVerify',
    label: 'メールの確認を必須にする',
    desc: 'アドレスを確認するまでタスクを開けません。',
  },
] as const;

// インターネットへの公開の許可。オーナーだけが切り替えられる
const allowPublic = ref(props.tenant.allow_public_projects ?? false);
const publicSaving = ref(false);
const publicError = ref<string | null>(null);
watch(
  () => [props.tenant.id, props.tenant.allow_public_projects] as const,
  ([, value]) => {
    allowPublic.value = value ?? false;
    publicError.value = null;
  },
);

async function setAllowPublic(next: boolean) {
  if (!isOwner.value || publicSaving.value) return;
  const previous = allowPublic.value;
  publicSaving.value = true;
  publicError.value = null;
  try {
    const { data, error } = await fetchClient.PUT('/v1/tenants/{id}/public-projects', {
      params: { path: { id: props.tenant.id } },
      body: { allow_public_projects: next },
    });
    if (error || !data) throw error ?? new Error('failed');
    allowPublic.value = data.allow_public_projects;
    void queryClient.invalidateQueries({ queryKey: ['get', LIST_TENANTS_PATH] });
    void tenantStore.loadTenants();
  } catch {
    allowPublic.value = previous;
    publicError.value = '保存できませんでした。';
  } finally {
    publicSaving.value = false;
  }
}
</script>

<template>
  <div class="flex min-h-0 flex-1 flex-col">
    <div class="-mx-2 min-h-0 flex-1 overflow-auto px-2">
      <div class="mx-auto w-full max-w-5xl py-6">
        <div class="mb-6">
          <h1 class="m-0 text-2xl font-bold tracking-tight">一般</h1>
        </div>

        <!-- Identity -->
        <section class="mb-5 rounded-[10px] border p-4">
          <h2 class="mb-3.5 text-sm font-semibold">基本情報</h2>

          <div class="mb-4 flex items-start gap-4">
            <div class="shrink-0">
              <div class="mb-1.5 text-[13px] font-medium">アイコン</div>
              <TenantIconPicker
                v-model:emoji="draft.emoji"
                :image-url="image?.preview ?? draft.iconUrl"
                :disabled="!canEditGeneral || saving"
                :on-image-select="selectImage"
                :on-image-remove="removeImage"
              />
            </div>
            <Field
              id="tenant-name"
              label="テナント名"
              class="min-w-0 flex-1"
              :error="nameTooLong ? `テナント名は ${NAME_MAX} 文字以内で入力してください` : ''"
            >
              <Input
                placeholder="Acme Inc"
                :disabled="!canEditGeneral || saving"
                :value="draft.name"
                :on-value-change="(v: string) => (draft.name = v)"
              />
            </Field>
          </div>
          <p v-if="imageError" role="alert" class="mb-4 text-sm text-destructive">
            {{ imageError }}
          </p>

          <Field
            id="tenant-slug"
            label="URL"
            description="URL は作成時に決まり、あとから変えられません。"
            class="mb-4"
          >
            <Input class="[&_input]:font-mono" :value="props.tenant.display_id" disabled>
              <template #prefix><span class="font-mono">task.app/</span></template>
            </Input>
          </Field>

          <Field
            id="tenant-description"
            label="説明"
            :error="
              descriptionTooLong
                ? `説明は ${DESCRIPTION_MAX.toLocaleString('ja-JP')} 文字以内で入力してください`
                : ''
            "
          >
            <Textarea
              :rows="2"
              placeholder="このテナントの用途"
              :disabled="!canEditGeneral || saving"
              :value="draft.description"
              :on-value-change="(v: string) => (draft.description = v)"
            />
          </Field>
        </section>

        <p
          v-if="!canEditGeneral"
          class="mb-5 rounded-[10px] border border-dashed p-3 text-sm text-muted-foreground"
          role="status"
        >
          基本情報を変更できるのは、テナントのオーナーと Admin だけです。
        </p>

        <!-- Defaults -->
        <section class="mb-5 rounded-[10px] border p-4">
          <h2 class="mb-1 text-sm font-semibold">既定値</h2>
          <p class="mb-3.5 text-xs text-muted-foreground">
            この設定は API 未実装のため、現在は表示のみです。変更は保存されません。
          </p>
          <div class="grid grid-cols-2 gap-3">
            <Field
              v-for="field in DEFAULT_FIELDS"
              :id="`tenant-default-${field.key}`"
              :key="field.key"
              :label="field.label"
              class="min-w-0"
            >
              <Picker
                :label="field.label"
                :searchable="false"
                disabled
                :items="field.choices.map((choice) => ({ value: choice, label: choice }))"
                :selected-values="[defaults[field.key]]"
              />
            </Field>
          </div>
        </section>

        <!-- Access -->
        <section class="mb-5 rounded-[10px] border">
          <h2 class="px-4 pt-4 text-sm font-semibold">アクセス</h2>
          <div v-if="isOwner" class="px-4 pb-1.5 pt-2.5">
            <div class="flex items-start gap-3 border-b py-2.5">
              <span class="min-w-0 flex-1 leading-snug">
                <span class="block text-sm font-medium">インターネットへの公開を許可</span>
                <span class="block text-xs text-muted-foreground">
                  公開されたプロジェクトのタスク・コメントを、アカウントの無い閲覧者も読めるようにします。オフにすると配下の公開がすべて止まります（プロジェクト側の設定は残ります）。オンに戻すと、残っているプロジェクト側の設定に従ってそのまま再公開されます。
                </span>
              </span>
              <button
                type="button"
                role="switch"
                :aria-checked="allowPublic"
                aria-label="インターネットへの公開を許可"
                :disabled="publicSaving"
                class="relative mt-0.5 h-5 w-9 shrink-0 rounded-full border transition-colors disabled:opacity-50"
                :class="allowPublic ? 'border-primary bg-primary' : 'border-input bg-secondary'"
                @click="setAllowPublic(!allowPublic)"
              >
                <span
                  class="absolute top-px size-4 rounded-full bg-white transition-[left]"
                  :class="allowPublic ? 'left-[17px]' : 'left-px'"
                />
              </button>
            </div>
            <p v-if="publicError" class="pt-1.5 text-xs text-destructive">{{ publicError }}</p>
          </div>
          <p class="px-4 pt-2 text-xs text-muted-foreground">
            下の設定は API 未実装のため、現在は表示のみです。変更は保存されません。
          </p>
          <div class="px-4 pb-1.5 pt-2.5">
            <div
              v-for="flag in ACCESS_FLAGS"
              :key="flag.key"
              class="flex items-start gap-3 border-b py-2.5 last:border-b-0"
            >
              <span class="min-w-0 flex-1 leading-snug">
                <span class="block text-sm font-medium">{{ flag.label }}</span>
                <span class="block text-xs text-muted-foreground">{{ flag.desc }}</span>
              </span>
              <button
                type="button"
                role="switch"
                :aria-checked="flags[flag.key]"
                :aria-label="flag.label"
                disabled
                class="relative mt-0.5 h-5 w-9 shrink-0 cursor-not-allowed rounded-full border opacity-50 transition-colors"
                :class="flags[flag.key] ? 'border-primary bg-primary' : 'border-input bg-secondary'"
              >
                <span
                  class="absolute top-px size-4 rounded-full bg-white transition-[left]"
                  :class="flags[flag.key] ? 'left-[17px]' : 'left-px'"
                />
              </button>
            </div>
          </div>
        </section>

        <!-- Danger zone -->
        <section v-if="isOwner" class="rounded-[10px] border p-4">
          <h2 class="mb-3.5 text-sm font-semibold">危険な操作</h2>

          <div class="flex items-center gap-3 border-b pb-3.5">
            <span class="min-w-0 flex-1 leading-snug">
              <span class="block text-sm font-medium">オーナーを移す</span>
              <span class="block text-xs text-muted-foreground">
                このテナントを別の管理者に渡します。自分はメンバーとして残ります。
              </span>
            </span>
            <Button variant="tertiary" class="shrink-0" disabled title="未実装" label="移す" />
          </div>

          <div class="flex items-center gap-3 pt-3.5">
            <span class="min-w-0 flex-1 leading-snug">
              <span class="block text-sm font-medium">テナントを削除</span>
              <span class="block text-xs text-muted-foreground">
                プロジェクト・タスク・メンバーの権限をすべて消します。
              </span>
            </span>
            <Button
              variant="danger"
              class="shrink-0"
              label="削除"
              :disabled="saving"
              @click="isDeleteOpen = true"
            />
          </div>
        </section>
      </div>
    </div>

    <!-- 保存バー。変更があるときだけ出す -->
    <div
      v-if="isDirty && canEditGeneral"
      class="flex shrink-0 items-center gap-3 border-t bg-background px-6 py-3"
    >
      <span
        class="flex-1 text-[13px]"
        :class="submitError ? 'text-destructive' : 'text-muted-foreground'"
      >
        {{ submitError ?? '保存されていない変更があります' }}
      </span>
      <Button variant="tertiary" label="取り消す" :disabled="saving" @click="discard" />
      <Button :disabled="!canSave" label="変更を保存" @click="save" />
    </div>

    <DeleteTenantDialog v-if="isOwner" v-model:open="isDeleteOpen" :tenant="props.tenant" />
  </div>
</template>
