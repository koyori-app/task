<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { Alert, Button } from '@koyori-app/ui-vue';
import { publicClient } from '@/lib/api';
import { collectPages } from '@/lib/cursor-pages';
import type {
  ErrorData,
  PublicTaskData,
} from '@/pages/@tenant/projects/@projectKey/tasks/@taskId/+data';

type CommentThread = {
  id: string;
  user: { name: string };
  body: string | null;
  is_deleted: boolean;
  replies: { id: string; user: { name: string }; body: string | null; is_deleted: boolean }[];
};
type Attachment = { id: string; drive_file_id: string; name?: string };
type ReviewRow = {
  id: string;
  round: number;
  summary?: string | null;
  reviewer?: { name?: string };
};

const props = defineProps<{ data: PublicTaskData | ErrorData }>();

const task = computed(() => (props.data.mode === 'public' ? props.data.task : null));
const publicAccess = computed(() =>
  props.data.mode === 'public' ? props.data.publicAccess : { attachments: false, reviews: false },
);
const descriptionHtml = computed(() =>
  task.value &&
  props.data.descriptionHtml &&
  props.data.descriptionSource === (task.value.description ?? null)
    ? props.data.descriptionHtml
    : null,
);
const descriptionText = computed(
  () => task.value?.description ?? props.data.descriptionSource ?? '',
);

const statusName = ref<string | null>(null);
const comments = ref<CommentThread[]>([]);
const activities = ref<{ id: string; event_type: string; created_at: string }[]>([]);
const relations = ref<{
  subtasks: { id: string; title: string }[];
  blocks: { task: { id: string; title: string } }[];
  blocked_by: { task: { id: string; title: string } }[];
} | null>(null);
const attachments = ref<Attachment[]>([]);
const reviews = ref<ReviewRow[]>([]);
const forge = ref<{
  pull_requests: { id: string; number: number; title?: string | null; state: string }[];
} | null>(null);
const loadError = ref<string | null>(null);
const loading = ref(false);

let controller: AbortController | null = null;
let generation = 0;

function apiBase() {
  return import.meta.env.VITE_API_BASE ?? '/api';
}

function errorMessage(status: number): string {
  if (status === 404) return 'このタスクは閲覧できません。';
  if (status === 401) return '認証が必要です。';
  if (status === 403) return 'このタスクは閲覧できません。';
  if (status === 429) return 'アクセスが集中しています。しばらくしてから再試行してください。';
  return 'タスクを読み込めませんでした。';
}

/** openapi-fetch のエラーは本文だけで応答を持たないので、状態コードを読める形で投げる。 */
function throwOnError(res: { error?: unknown; response?: Response }) {
  if (res.error) throw { response: res.response, error: res.error };
}

async function load() {
  if (props.data.mode !== 'public') return;
  const current = ++generation;
  controller?.abort();
  controller = new AbortController();
  const signal = controller.signal;
  const { tenantId, projectId } = props.data.resolved ?? {};
  const taskId = props.data.task.id;
  if (!tenantId || !projectId) return;
  loading.value = true;
  loadError.value = null;
  try {
    const path = { tenant_id: tenantId, project_id: projectId, id: taskId };
    const [statusRes, commentsRes, activitiesRes, relationsRes] = await Promise.all([
      publicClient.GET('/v1/tenants/{tenant_id}/projects/{project_id}/statuses', {
        params: { path: { tenant_id: tenantId, project_id: projectId } },
        signal,
      }),
      collectPages(async (cursor) => {
        const res = await publicClient.GET(
          '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/comments',
          { params: { path, query: cursor ? { cursor } : {} }, signal },
        );
        throwOnError(res);
        return { data: res.data!, response: res.response };
      }, signal),
      publicClient.GET('/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/activities', {
        params: { path },
        signal,
      }),
      publicClient.GET('/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/relations', {
        params: { path },
        signal,
      }),
    ]);
    if (current !== generation) return;
    throwOnError(statusRes);
    statusName.value =
      statusRes.data?.find((status) => status.id === task.value?.status_id)?.name ?? null;
    comments.value = commentsRes.flatMap((page) => page.comments as CommentThread[]);
    throwOnError(activitiesRes);
    activities.value = (activitiesRes.data?.activities ?? []) as typeof activities.value;
    throwOnError(relationsRes);
    relations.value = (relationsRes.data ?? null) as unknown as typeof relations.value;

    if (publicAccess.value.attachments) {
      const attachmentRes = await publicClient.GET(
        '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/attachments',
        { params: { path }, signal },
      );
      if (current !== generation) return;
      throwOnError(attachmentRes);
      attachments.value = (attachmentRes.data?.attachments ?? []) as Attachment[];
    }
    const forgeRes = await publicClient.GET(
      '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge',
      { params: { path }, signal },
    );
    if (current !== generation) return;
    if (!forgeRes.error) forge.value = forgeRes.data as unknown as typeof forge.value;
    if (publicAccess.value.reviews) {
      const reviewsRes = await publicClient.GET(
        '/v1/tenants/{tenant_id}/projects/{project_id}/reviews/pull-requests',
        { params: { path: { tenant_id: tenantId, project_id: projectId } }, signal },
      );
      if (current !== generation) return;
      if (!reviewsRes.error) reviews.value = (reviewsRes.data ?? []) as unknown as ReviewRow[];
    }
  } catch (error) {
    if (current !== generation || signal.aborted) return;
    const status = (error as { response?: Response } | null)?.response?.status ?? 0;
    loadError.value = errorMessage(status);
  } finally {
    if (current === generation) loading.value = false;
  }
}

watch(
  () => [
    props.data.mode,
    props.data.route.tenant,
    props.data.route.projectKey,
    props.data.route.taskId,
  ],
  () => {
    controller?.abort();
    comments.value = [];
    activities.value = [];
    relations.value = null;
    attachments.value = [];
    reviews.value = [];
    forge.value = null;
    statusName.value = null;
    loadError.value = null;
    void load();
  },
  { immediate: true },
);

onBeforeUnmount(() => {
  generation++;
  controller?.abort();
});

function retry() {
  window.location.reload();
}
</script>

<template>
  <div v-if="data.mode === 'error'" class="mx-auto flex min-h-svh max-w-xl flex-col gap-4 p-6">
    <Alert :message="data.message" />
    <div>
      <button type="button" class="rounded border px-2 py-1 text-sm" @click="retry">再試行</button>
    </div>
  </div>
  <div v-else-if="task" class="mx-auto flex min-h-svh max-w-3xl flex-col gap-4 p-6">
    <header class="flex flex-col gap-1">
      <p class="text-muted-foreground text-sm">
        {{ data.route.projectKey }}-{{ task.seq_id }}
        <span v-if="statusName"> · {{ statusName }}</span>
      </p>
      <h1 class="font-semibold text-xl">{{ task.title }}</h1>
    </header>
    <div v-if="loadError" class="flex items-center gap-2">
      <Alert :message="loadError" />
      <button type="button" class="rounded border px-2 py-1 text-sm" @click="retry">再試行</button>
    </div>
    <section v-if="descriptionHtml" class="kfm-content" v-html="descriptionHtml" />
    <section v-else-if="descriptionText" class="whitespace-pre-wrap text-sm">
      {{ descriptionText }}
    </section>
    <p v-if="loading" class="text-muted-foreground text-sm">読み込み中…</p>

    <section v-if="attachments.length" class="flex flex-col gap-2">
      <h2 class="font-medium">添付ファイル</h2>
      <ul class="flex flex-col gap-1 text-sm">
        <li v-for="attachment in attachments" :key="attachment.id">
          <a
            class="underline"
            :href="`${apiBase()}/v1/drive/files/${attachment.drive_file_id}/content`"
            >{{ attachment.name ?? attachment.drive_file_id }}</a
          >
        </li>
      </ul>
    </section>

    <section class="flex flex-col gap-2">
      <h2 class="font-medium">コメント</h2>
      <p v-if="!comments.length" class="text-muted-foreground text-sm">コメントはありません。</p>
      <ul v-for="thread in comments" :key="thread.id" class="flex flex-col gap-1 text-sm">
        <li>
          <strong>{{ thread.user.name }}</strong>
          <p class="whitespace-pre-wrap">{{ thread.body }}</p>
        </li>
        <li v-for="reply in thread.replies" :key="reply.id" class="ml-4 border-l pl-3">
          <strong>{{ reply.user.name }}</strong>
          <p class="whitespace-pre-wrap">{{ reply.body }}</p>
        </li>
      </ul>
    </section>

    <section v-if="relations" class="flex flex-col gap-2">
      <h2 class="font-medium">関連タスク</h2>
      <ul class="flex flex-col gap-1 text-sm">
        <li v-for="item in relations.subtasks" :key="item.id">{{ item.title }}</li>
        <li v-for="item in relations.blocks" :key="`b-${item.task.id}`">{{ item.task.title }}</li>
        <li v-for="item in relations.blocked_by" :key="`bb-${item.task.id}`">
          {{ item.task.title }}
        </li>
      </ul>
    </section>

    <section v-if="forge?.pull_requests?.length" class="flex flex-col gap-2">
      <h2 class="font-medium">プルリクエスト</h2>
      <ul class="flex flex-col gap-1 text-sm">
        <li v-for="pr in forge.pull_requests" :key="pr.id">
          #{{ pr.number }} {{ pr.title ?? '' }} ({{ pr.state }})
        </li>
      </ul>
    </section>

    <section v-if="publicAccess.reviews && reviews.length" class="flex flex-col gap-2">
      <h2 class="font-medium">レビュー</h2>
      <ul class="flex flex-col gap-1 text-sm">
        <li v-for="review in reviews" :key="review.id">R{{ review.round }}</li>
      </ul>
    </section>

    <section v-if="activities.length" class="flex flex-col gap-2">
      <h2 class="font-medium">活動</h2>
      <ul class="flex flex-col gap-1 text-muted-foreground text-xs">
        <li v-for="activity in activities" :key="activity.id">
          {{ activity.event_type }} · {{ activity.created_at }}
        </li>
      </ul>
    </section>
  </div>
</template>
