<script setup lang="ts">
import { useForm } from '@tanstack/vue-form';
import { type } from 'arktype';
import { useQueryClient } from '@tanstack/vue-query';
import {
  PhGear,
  PhGlobe,
  PhKanban,
  PhPlugsConnected,
  PhShapes,
  PhTag,
  PhTextbox,
  PhUsers,
  PhWarning,
  PhWebhooksLogo,
} from '@phosphor-icons/vue';
import { navigate } from 'vike/client/router';
import { usePageContext } from 'vike-vue/usePageContext';
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch, type Component } from 'vue';
import { Button, Field, Input, NavList, SidebarLink, Switch, Textarea } from '@koyori-app/ui-vue';
import DeleteProjectDialog from '@/components/sidebar/DeleteProjectDialog.vue';
import CustomFieldsSection from '@/components/projects/CustomFieldsSection.vue';
import EmojiIconPicker from '@/components/projects/EmojiIconPicker.vue';
import IntegrationsSection from '@/components/projects/IntegrationsSection.vue';
import LabelsSection from '@/components/projects/LabelsSection.vue';
import MembersSection from '@/components/projects/MembersSection.vue';
import TaskTypesSection from '@/components/projects/TaskTypesSection.vue';
import WebhooksSection from '@/components/projects/WebhooksSection.vue';
import WorkflowStatusesEditor from '@/components/projects/WorkflowStatusesEditor.vue';
import { apiClient, fetchClient, queryErrorStatus } from '@/lib/api-vue-query';
import type { components } from '@/generated/api';

type ProjectResponse = components['schemas']['ProjectResponse'];

const LIST_PROJECTS_PATH = '/v1/tenants/{tenant_id}/projects' as const;
const PROJECT_PATH = '/v1/tenants/{tenant_id}/projects/{id}' as const;
const apiBase = (import.meta.env.VITE_API_BASE ?? '/api').replace(/\/$/, '');
const MAX_ICON_BYTES = 2 * 1024 * 1024;

/** 設定セクション。残りは増分で追加 */
type SettingsSection =
  | 'general'
  | 'public'
  | 'members'
  | 'workflow'
  | 'labels'
  | 'types'
  | 'fields'
  | 'integrations'
  | 'webhooks'
  | 'danger';

const props = defineProps<{
  tenantId: string;
  tenantSlug: string;
  project: ProjectResponse;
  /** 名前・説明・アイコンの更新とプロジェクトの削除ができる人か（テナントのオーナーと Admin） */
  canManage: boolean;
}>();

const queryClient = useQueryClient();
const pageContext = usePageContext();
const submitError = ref<string | null>(null);
const saveDone = ref(false);
const isDeleteOpen = ref(false);
const icon = ref<string | null>(props.project.icon_emoji ?? null);
/** 保存済みの画像の URL。画像を外すと null にし、保存で clear_icon_url を送る */
const iconUrl = ref<string | null>(props.project.icon_url ?? null);
/** 選んだがまだ送っていない画像。保存のときに PUT の後でアップロードする */
const image = shallowRef<{ file: File; preview: string } | null>(null);
const imageError = ref<string>();
const uploading = ref(false);
/** 「完了時に進捗を100%にする」の入力。最後に分かった保存済みの値と違うときだけ PUT で送る */
const autoProgress = ref(props.project.auto_progress_on_done);
const savedAutoProgress = ref(props.project.auto_progress_on_done);

function resetAutoProgress(value: boolean) {
  autoProgress.value = value;
  savedAutoProgress.value = value;
}

function releaseImage() {
  if (image.value) URL.revokeObjectURL(image.value.preview);
  image.value = null;
  imageError.value = undefined;
}

function selectImage(file: File) {
  if (file.size > MAX_ICON_BYTES) {
    imageError.value = '画像のサイズは 2 MiB までです。';
    return;
  }
  releaseImage();
  image.value = { file, preview: URL.createObjectURL(file) };
}

function removeImage() {
  releaseImage();
  iconUrl.value = null;
}

/** 絵文字を選ぶ・なしにすると画像は外れる（表示は画像が優先なので、残すと絵文字が見えない） */
function selectEmoji(emoji: string | null) {
  removeImage();
  icon.value = emoji;
}

onBeforeUnmount(releaseImage);

/**
 * アイコンは section ごとに持たせる。テンプレート側で key を条件分岐していたときは
 * 当てはまらない節が全部フォールバックの 1 つに落ち、一般・ラベル・カスタムフィールド・
 * 連携の 4 つが同じ絵になっていた。ここで必須にすれば足し忘れが型で分かる。
 */
const allSections: {
  key: SettingsSection;
  label: string;
  icon: Component;
  danger?: boolean;
}[] = [
  { key: 'general', label: '一般', icon: PhGear },
  { key: 'public', label: '公開', icon: PhGlobe },
  { key: 'members', label: 'メンバー', icon: PhUsers },
  { key: 'workflow', label: 'ワークフロー', icon: PhKanban },
  { key: 'labels', label: 'ラベル', icon: PhTag },
  { key: 'types', label: '種別', icon: PhShapes },
  { key: 'fields', label: 'カスタムフィールド', icon: PhTextbox },
  { key: 'integrations', label: '連携', icon: PhPlugsConnected },
  { key: 'webhooks', label: 'Webhook', icon: PhWebhooksLogo },
  { key: 'danger', label: '削除', icon: PhWarning, danger: true },
];

// 削除は管理できる人にだけ出す。それ以外の節（ワークフロー・ラベルなど）は
// API がプロジェクトに入れる人へ許しているので、入口は残す
type PublicAccess = components['schemas']['ProjectPublicAccessResponse'];
const publicAccess = ref<PublicAccess | null>(null);
const publicAccessState = ref<'loading' | 'ok' | 'hidden' | 'error'>('loading');
const publicSaving = ref(false);
const publicError = ref<string | null>(null);

async function loadPublicAccess() {
  publicAccessState.value = 'loading';
  publicError.value = null;
  try {
    const { data, error, response } = await fetchClient.GET(
      '/v1/tenants/{tenant_id}/projects/{id}/public-access',
      { params: { path: { tenant_id: props.tenantId, id: props.project.id } } },
    );
    if (response.status === 403) {
      publicAccessState.value = 'hidden';
      publicAccess.value = null;
      return;
    }
    if (error || !data) {
      publicAccessState.value = 'error';
      return;
    }
    publicAccess.value = data;
    publicAccessState.value = 'ok';
  } catch {
    publicAccessState.value = 'error';
  }
}

async function savePublicAccess(
  next: Partial<Pick<PublicAccess, 'is_public' | 'public_attachments' | 'public_reviews'>>,
) {
  if (!publicAccess.value || publicSaving.value) return;
  publicSaving.value = true;
  publicError.value = null;
  try {
    const { data, error } = await fetchClient.PUT(
      '/v1/tenants/{tenant_id}/projects/{id}/public-access',
      {
        params: { path: { tenant_id: props.tenantId, id: props.project.id } },
        body: {
          is_public: next.is_public ?? publicAccess.value.is_public,
          public_attachments: next.public_attachments ?? publicAccess.value.public_attachments,
          public_reviews: next.public_reviews ?? publicAccess.value.public_reviews,
        },
      },
    );
    if (error || !data) throw error ?? new Error('failed');
    publicAccess.value = data;
  } catch {
    publicError.value = '保存できませんでした。';
  } finally {
    publicSaving.value = false;
  }
}

onMounted(() => {
  if (props.project.is_personal) publicAccessState.value = 'hidden';
});

const activeSection = ref<SettingsSection>('general');

const sections = computed(() => {
  let list = props.canManage
    ? allSections
    : allSections.filter((section) => section.key !== 'danger');
  if (
    props.project.is_personal ||
    publicAccessState.value === 'hidden' ||
    // 最初の読み込み中は公開タブを出さない。公開の節を開いている間（?section=public・再試行）は残す
    (publicAccessState.value === 'loading' && activeSection.value !== 'public')
  ) {
    list = list.filter((section) => section.key !== 'public');
  }
  return list;
});

/** `?section=` から初期表示セクションを決める（GitHub callback の戻り先が利用。#386） */
function initialSection(): SettingsSection {
  const search = (pageContext as { urlParsed?: { search?: Record<string, string> } } | undefined)
    ?.urlParsed?.search;
  const requested = search?.section;
  // 公開は読み込み中はタブに出さないが、?section=public で開いたなら読み込んで判定する
  if (requested === 'public' && !props.project.is_personal) return 'public';
  return sections.value.some((section) => section.key === requested)
    ? (requested as SettingsSection)
    : 'general';
}

activeSection.value = initialSection();

// 削除の節を開いたまま管理できなくなったら（権限の変更を取り込んだとき）一般へ戻す
watch(sections, (next) => {
  if (!next.some((section) => section.key === activeSection.value)) activeSection.value = 'general';
});

// backend の UpdateProjectRequest と同じ上限（文字数）。
// validator crate はコードポイント単位で数えるので、String.length ではなく Array.from で数える
const NAME_MAX = 255;
const DESCRIPTION_MAX = 10_000;

/** 保存済みの入力値。変えた欄だけを検証して送る（上限を超えた既存の値があっても、ほかの欄は保存できる） */
const saved = shallowRef({
  name: props.project.name,
  description: props.project.description,
});

const limitedName = type('string').narrow((name) => {
  const length = Array.from(name.trim()).length;
  return name === saved.value.name || (length >= 1 && length <= NAME_MAX);
});
const limitedDescription = type('string').narrow(
  (description) =>
    description === saved.value.description ||
    Array.from(description.trim()).length <= DESCRIPTION_MAX,
);

// 読み込み中は公開タブを出さないため、設定を開いたときに管理用の値を先に読む
// （権限の無い人には 403 で節を隠す）
watch(
  () => [props.project.id, props.project.is_personal] as const,
  () => {
    if (!props.project.is_personal && publicAccessState.value === 'loading') {
      void loadPublicAccess();
    }
  },
  { immediate: true },
);

const schema = type({
  name: limitedName,
  description: limitedDescription,
});

const updateMutation = apiClient.useMutation('put', PROJECT_PATH);

const form = useForm({
  defaultValues: { ...saved.value },
  validators: { onSubmit: schema },
  onSubmit: async ({ value }) => {
    submitError.value = null;
    saveDone.value = false;
    const { id } = props.project;
    const file = image.value?.file;
    const originalIcon = props.project.icon_emoji ?? null;
    // 画像を送るときは絵文字と URL を PUT で変えない。アップロードが絵文字を外し、URL を差し替える
    // （アップロードだけ失敗したときに、絵文字も画像も無くならないようにする）
    const iconChanges = file
      ? {}
      : {
          ...(icon.value && icon.value !== originalIcon ? { icon_emoji: icon.value } : {}),
          ...(!icon.value && originalIcon ? { clear_icon_emoji: true } : {}),
          ...(!iconUrl.value && props.project.icon_url ? { clear_icon_url: true } : {}),
        };
    try {
      const updated = await updateMutation.mutateAsync({
        params: { path: { tenant_id: props.tenantId, id } },
        body: {
          ...(value.name !== saved.value.name ? { name: value.name.trim() } : {}),
          ...(value.description !== saved.value.description
            ? { description: value.description.trim() }
            : {}),
          ...iconChanges,
          ...(autoProgress.value !== savedAutoProgress.value
            ? { auto_progress_on_done: autoProgress.value }
            : {}),
        },
      });
      // 送っている間に別のプロジェクトへ替わったら、そちらの保存済みの値を上書きしない
      if (id === props.project.id) saved.value = { ...value };
      // 一覧の取り直しが props に届くのを待たずに、保存できた値へ揃える
      if (id === props.project.id) resetAutoProgress(updated.auto_progress_on_done);
      if (file) {
        uploading.value = true;
        const form = new FormData();
        form.append('file', file);
        const response = await fetch(
          `${apiBase}/v1/tenants/${props.tenantId}/projects/${id}/icon`,
          { method: 'POST', credentials: 'include', body: form },
        );
        if (!response.ok) {
          submitError.value =
            response.status === 400 || response.status === 413
              ? 'PNG・JPEG（2 MiB まで）の画像を選んでください。'
              : 'アイコンの画像をアップロードできませんでした';
          return;
        }
        const updated = (await response.json()) as ProjectResponse;
        if (id !== props.project.id) return;
        releaseImage();
        iconUrl.value = updated.icon_url ?? null;
        icon.value = updated.icon_emoji ?? null;
      }
      // 保存の間に別のプロジェクトへ切り替わったら、結果をそちらへ出さない
      if (id !== props.project.id) return;
      saveDone.value = true;
    } catch (error) {
      if (id !== props.project.id) return;
      submitError.value =
        queryErrorStatus(error) === 403
          ? 'プロジェクトの設定を変更できるのは、テナントのオーナーと Admin だけです。'
          : 'プロジェクトを更新できませんでした';
    } finally {
      uploading.value = false;
      // アップロードだけ失敗しても、PUT で保存できた変更はサイドバーへ反映する
      await queryClient.invalidateQueries({ queryKey: ['get', LIST_PROJECTS_PATH] });
    }
  },
});

/**
 * プロジェクトが差し替わったらフォームとアイコンを引き直す。
 *
 * 一般タブの入力値だけは props から一度コピーして持つので、追従しないと A の
 * 名前と説明を表示したまま B へ保存できてしまう。親の `:key` でも作り直されるが、
 * 各セクションと同じくここだけでも成立させる（`:key` を外した人が
 * この一番重い経路を静かに壊せる状態にしない）。
 */
watch(
  () => props.project.id,
  () => {
    submitError.value = null;
    saveDone.value = false;
    icon.value = props.project.icon_emoji ?? null;
    resetAutoProgress(props.project.auto_progress_on_done);
    iconUrl.value = props.project.icon_url ?? null;
    releaseImage();
    saved.value = { name: props.project.name, description: props.project.description };
    form.reset({ ...saved.value });
  },
);

// 保存済みの値が外から変わったら追従する。編集中の入力は残す
watch(
  () => props.project.auto_progress_on_done,
  (value) => {
    if (autoProgress.value === savedAutoProgress.value) autoProgress.value = value;
    savedAutoProgress.value = value;
  },
);

const isPending = computed(() => updateMutation.isPending.value || uploading.value);

function onDeleted() {
  void navigate(`/${props.tenantSlug}/my-tasks`);
}

/** 節はページの中で切り替える。修飾キー付きのクリックは新しいタブで開けるよう素のリンクに任せる */
function onSectionClick(section: SettingsSection, event: MouseEvent) {
  if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey)
    return;
  event.preventDefault();
  event.stopPropagation();
  activeSection.value = section;
}
</script>

<template>
  <div class="w-full">
    <div class="mb-6">
      <h1 class="mb-1 text-3xl font-bold tracking-tight">プロジェクト設定</h1>
      <p class="text-sm text-muted-foreground">
        {{ project.name }} ·
        <span class="font-mono text-xs">{{ project.key }}</span>
      </p>
    </div>

    <!-- 狭い画面は縦積み、md 以上で横並び -->
    <div class="flex flex-col gap-6 md:flex-row md:items-start md:gap-8">
      <!-- セクションナビ。アカウント設定と同じ NavList と SidebarLink で並べる -->
      <aside class="md:sticky md:top-2 md:w-[200px] md:shrink-0">
        <NavList label="設定セクション">
          <template v-for="section in sections" :key="section.key">
            <hr v-if="section.danger" class="koyori-separator my-1" />
            <!--
              節はページの中で切り替える。href は ?section= で同じ節を指し、新しいタブでも開ける。
              stop が無いと Vike のルーターがクリックを拾ってページ遷移にし、入力中の内容とスクロール位置を失う
            -->
            <SidebarLink
              :label="section.label"
              :href="`?section=${section.key}`"
              :current="activeSection === section.key"
              :tone="section.danger ? 'danger' : undefined"
              @click="onSectionClick(section.key, $event)"
            >
              <template #icon><component :is="section.icon" class="size-4" /></template>
            </SidebarLink>
          </template>
        </NavList>
      </aside>

      <!-- セクション本体 -->
      <div class="w-full min-w-0 flex-1">
        <!-- 一般（管理できない人には読み取りだけ） -->
        <div v-if="activeSection === 'general' && !canManage">
          <h2 class="mb-6 border-b pb-4 text-xl font-semibold">一般</h2>
          <dl class="mb-5 flex flex-col gap-4 text-sm">
            <div v-if="project.icon_url || project.icon_emoji">
              <dt class="mb-1 text-xs font-medium text-muted-foreground">アイコン</dt>
              <dd class="text-2xl leading-none">
                <img
                  v-if="project.icon_url"
                  :src="project.icon_url"
                  alt=""
                  class="size-8 rounded-md object-cover"
                />
                <template v-else>{{ project.icon_emoji }}</template>
              </dd>
            </div>
            <div>
              <dt class="mb-1 text-xs font-medium text-muted-foreground">名前</dt>
              <dd>{{ project.name }}</dd>
            </div>
            <div>
              <dt class="mb-1 text-xs font-medium text-muted-foreground">キー</dt>
              <dd class="font-mono text-xs">{{ project.key }}</dd>
            </div>
            <div>
              <dt class="mb-1 text-xs font-medium text-muted-foreground">説明</dt>
              <dd class="whitespace-pre-wrap">{{ project.description || '説明はありません' }}</dd>
            </div>
            <div>
              <dt class="mb-1 text-xs font-medium text-muted-foreground">
                完了時に進捗を100%にする
              </dt>
              <dd>{{ project.auto_progress_on_done ? 'オン' : 'オフ' }}</dd>
            </div>
          </dl>
          <p role="status" class="text-sm text-muted-foreground">
            名前・説明・アイコン・完了時の進捗を変更できるのは、テナントのオーナーと Admin
            だけです。
          </p>
        </div>

        <!-- 一般 -->
        <form v-else-if="activeSection === 'general'" @submit.prevent="form.handleSubmit">
          <h2 class="mb-6 border-b pb-4 text-xl font-semibold">一般</h2>

          <div class="mb-5 flex items-start gap-4">
            <div class="shrink-0">
              <span class="mb-1.5 block text-sm font-medium">アイコン</span>
              <EmojiIconPicker
                :model-value="icon"
                :image-url="image?.preview ?? iconUrl"
                :disabled="isPending"
                :on-image-select="selectImage"
                :on-image-remove="removeImage"
                @update:model-value="selectEmoji"
              />
            </div>
            <div class="min-w-0 flex-1">
              <form.Field name="name">
                <template #default="{ field }">
                  <Field
                    :id="field.name"
                    label="名前"
                    description="サイドバーとパンくずに表示されます。"
                    :error="
                      field.state.meta.isTouched && field.state.meta.errors.length
                        ? field.state.value.trim()
                          ? `名前は ${NAME_MAX} 文字以内で入力してください`
                          : '名前は必須です'
                        : ''
                    "
                  >
                    <Input
                      placeholder="プロジェクト名"
                      :value="field.state.value"
                      :on-value-change="field.handleChange"
                      :on-blur="field.handleBlur"
                    />
                  </Field>
                </template>
              </form.Field>
            </div>
          </div>

          <p v-if="imageError" role="alert" class="mb-4 text-sm text-destructive">
            {{ imageError }}
          </p>

          <div class="mb-5 max-w-[220px]">
            <Field
              id="project-key-readonly"
              label="キー"
              :description="`タスク番号（例: ${project.key + '-1'}）の基準のため変更できません`"
            >
              <Input class="[&_input]:font-mono" :value="project.key" disabled />
            </Field>
          </div>

          <div class="mb-5">
            <form.Field name="description">
              <template #default="{ field }">
                <Field
                  :id="field.name"
                  label="説明"
                  :error="
                    field.state.meta.errors.length
                      ? `説明は ${DESCRIPTION_MAX.toLocaleString('ja-JP')} 文字以内で入力してください`
                      : ''
                  "
                >
                  <Textarea
                    :rows="3"
                    placeholder="このプロジェクトは何のためのものですか？"
                    :value="field.state.value"
                    :on-value-change="field.handleChange"
                  />
                </Field>
              </template>
            </form.Field>
          </div>

          <div class="mb-5 flex items-start justify-between gap-4">
            <div class="flex min-w-0 flex-col gap-1">
              <label for="auto-progress-on-done" class="text-sm font-medium"
                >完了時に進捗を100%にする</label
              >
              <p id="auto-progress-on-done-description" class="text-sm text-muted-foreground">
                タスクを完了にしたとき、進捗を100%にします。未完了に戻すと、完了する前の進捗に戻ります。既に完了しているタスクの進捗は変わりません。
              </p>
            </div>
            <Switch
              id="auto-progress-on-done"
              label="完了時に進捗を100%にする"
              hideLabel
              :checked="autoProgress"
              :disabled="isPending"
              ariaDescribedBy="auto-progress-on-done-description"
              class="mt-0.5"
              :on-checked-change="(value: boolean) => (autoProgress = value)"
            />
          </div>

          <p v-if="submitError" role="alert" class="mb-4 text-sm text-destructive">
            {{ submitError }}
          </p>
          <p v-else-if="saveDone" role="status" class="mb-4 text-sm text-muted-foreground">
            変更を保存しました
          </p>

          <div class="border-t pt-4">
            <form.Subscribe>
              <template #default="{ canSubmit, isSubmitting }">
                <Button
                  type="submit"
                  :disabled="!canSubmit || isSubmitting || isPending"
                  :label="isSubmitting ? '保存中…' : '変更を保存'"
                />
              </template>
            </form.Subscribe>
          </div>
        </form>

        <!-- 公開 -->
        <div v-else-if="activeSection === 'public'">
          <h2 class="mb-6 border-b pb-4 text-xl font-semibold">公開</h2>
          <p v-if="publicAccessState === 'loading'" class="text-sm text-muted-foreground">
            読み込み中…
          </p>
          <div v-else-if="publicAccessState === 'error'" class="flex items-center gap-2">
            <p class="text-sm text-destructive">公開設定を読み込めませんでした。</p>
            <Button variant="tertiary" label="再試行" @click="loadPublicAccess" />
          </div>
          <template v-else-if="publicAccess && publicAccessState === 'ok'">
            <p class="mb-4 text-sm text-muted-foreground">
              公開すると、プロジェクトのキーからタスク一覧・連番・詳細・コメントまで、アカウントの無い閲覧者が読めるようになります（連番で列挙できます）。添付も公開すると、このプロジェクトのタスクに添付されたファイルを読めます。レビューも公開すると、指摘・ラウンド・要約を読めます（旧レビューや本文に書かれたコードも含まれます）。表示制限を付けたタスク・コメントは公開されません。
            </p>
            <p
              v-if="!publicAccess.allow_public_projects"
              class="mb-4 rounded-md border p-3 text-sm text-muted-foreground"
            >
              テナントのオーナーが「インターネットへの公開を許可」を有効にしていないため、現在は公開されていません。許可すると、この設定に従ってそのまま再公開されます。
            </p>
            <div class="flex flex-col">
              <div
                v-for="item in [
                  { key: 'is_public', label: '公開', desc: 'プロジェクトの読み取りを公開します。' },
                  {
                    key: 'public_attachments',
                    label: '添付も公開',
                    desc: 'このプロジェクトのタスクの添付ファイルを公開します。',
                  },
                  {
                    key: 'public_reviews',
                    label: 'レビューも公開',
                    desc: 'PR レビューの指摘・ラウンド・要約を公開します。',
                  },
                ] as const"
                :key="item.key"
                class="flex items-start gap-3 border-b py-3"
              >
                <span class="min-w-0 flex-1 leading-snug">
                  <span class="block text-sm font-medium">{{ item.label }}</span>
                  <span class="block text-xs text-muted-foreground">{{ item.desc }}</span>
                </span>
                <button
                  type="button"
                  role="switch"
                  :aria-checked="publicAccess[item.key]"
                  :aria-label="item.label"
                  :disabled="publicSaving"
                  class="relative mt-0.5 h-5 w-9 shrink-0 rounded-full border transition-colors disabled:opacity-50"
                  :class="
                    publicAccess[item.key]
                      ? 'border-primary bg-primary'
                      : 'border-input bg-secondary'
                  "
                  @click="savePublicAccess({ [item.key]: !publicAccess[item.key] })"
                >
                  <span
                    class="absolute top-px size-4 rounded-full bg-white transition-[left]"
                    :class="publicAccess[item.key] ? 'left-[17px]' : 'left-px'"
                  />
                </button>
              </div>
            </div>
            <p v-if="publicError" role="alert" class="mt-3 text-sm text-destructive">
              {{ publicError }}
            </p>
          </template>
        </div>

        <!-- メンバー -->
        <MembersSection
          v-else-if="activeSection === 'members'"
          :tenant-id="tenantId"
          :project-id="project.id"
        />

        <!-- ワークフロー -->
        <WorkflowStatusesEditor
          v-else-if="activeSection === 'workflow'"
          :tenant-id="tenantId"
          :project-id="project.id"
        />

        <!-- ラベル -->
        <LabelsSection
          v-else-if="activeSection === 'labels'"
          :tenant-id="tenantId"
          :project-id="project.id"
        />

        <!-- 種別 -->
        <TaskTypesSection
          v-else-if="activeSection === 'types'"
          :tenant-id="tenantId"
          :project-id="project.id"
        />

        <!-- カスタムフィールド -->
        <CustomFieldsSection
          v-else-if="activeSection === 'fields'"
          :tenant-id="tenantId"
          :project-id="project.id"
        />

        <!-- 連携 -->
        <IntegrationsSection
          v-else-if="activeSection === 'integrations'"
          :tenant-id="tenantId"
          :project-id="project.id"
        />

        <!-- Webhook -->
        <WebhooksSection
          v-else-if="activeSection === 'webhooks'"
          :tenant-id="tenantId"
          :project-id="project.id"
        />

        <!-- 削除 -->
        <div v-else-if="activeSection === 'danger'">
          <h2 class="mb-5 border-b pb-4 text-xl font-semibold text-destructive">削除</h2>
          <div class="overflow-hidden rounded-[10px] border border-destructive/30">
            <div class="flex items-center justify-between gap-4 p-4">
              <div>
                <p class="text-sm font-medium">プロジェクトを削除</p>
                <p class="mt-0.5 text-xs text-muted-foreground">
                  このプロジェクトとすべてのタスクを完全に削除します。
                </p>
              </div>
              <Button
                type="button"
                variant="danger"
                class="shrink-0"
                ariaLabel="プロジェクトを削除"
                label="削除"
                @click="isDeleteOpen = true"
              />
            </div>
          </div>
        </div>
      </div>
    </div>

    <DeleteProjectDialog
      v-if="canManage"
      :open="isDeleteOpen"
      :tenant-id="tenantId"
      :project="project"
      @update:open="isDeleteOpen = $event"
      @deleted="onDeleted"
    />
  </div>
</template>
