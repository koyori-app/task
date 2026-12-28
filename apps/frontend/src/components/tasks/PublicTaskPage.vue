<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { Alert } from '@koyori-app/ui-vue';
import type { components } from '@/generated/api';
import { publicClient } from '@/lib/api';
import { lookup, toPlainText, type MentionTable } from '@/lib/comment-mention';
import { collectPages } from '@/lib/cursor-pages';
import { activityLine, timelineDateTime } from '@/lib/activity-timeline';
import { activityText, type ActivityItem } from '@/lib/task-activity';
import { signInUrl } from '@/composables/useRedirectAfter';
import type {
  ErrorData,
  PublicTaskData,
} from '@/pages/@tenant/projects/@projectKey/tasks/@taskId/+data';

type CommentThread = components['schemas']['CommentThread'];
type Attachment = components['schemas']['TaskAttachmentResponse'];
type ReviewedPullRequest = components['schemas']['ReviewedPullRequest'];
type ReviewRound = components['schemas']['ReviewResponse'];
type ReviewFinding = components['schemas']['FindingResponse'];
type TaskForge = components['schemas']['TaskForgeResponse'];
type TaskRelations = components['schemas']['TaskRelationsResponse'];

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
const mentions = ref<MentionTable>({});
const activities = ref<ActivityItem[]>([]);
// 公開では利用者やステータスの表を引けないので lookups は渡さない（無くても文になる）
const activityLines = computed(() =>
  activities.value.map((item) => {
    const line = activityLine(item);
    // 公開では操作した人の名前を行の頭に出さないので、短い形でなく主語の通る文で出す
    const text = activityText(item).replace(/^自分の担当分/, '担当者が担当分');
    return {
      id: item.id,
      at: item.created_at,
      line: line.kind === 'text' ? { ...line, text } : line,
    };
  }),
);
const relations = ref<TaskRelations | null>(null);
const attachments = ref<Attachment[]>([]);
const reviews = ref<ReviewedPullRequest[]>([]);
const reviewRounds = ref<Record<string, ReviewRound[]>>({});
const reviewFindings = ref<Record<string, ReviewFinding[]>>({});
const forge = ref<TaskForge | null>(null);
const loadError = ref<string | null>(null);
const loadErrorStatus = ref<number | null>(null);
const loading = ref(false);

// レビューはプロジェクト内の PR 集計なので、このタスクに結び付いた PR だけに絞る
const taskReviews = computed(() => {
  const prs = forge.value?.pull_requests ?? [];
  return reviews.value.filter((review) =>
    prs.some(
      (pr) =>
        pr.number === review.pr_number && review.repository === `${pr.repo_owner}/${pr.repo_name}`,
    ),
  );
});

function reviewKey(review: ReviewedPullRequest): string {
  return `${review.repository}-${review.pr_number}`;
}

/** 対象 PR のラウンド（総評）と指摘を読み取り専用で取る。 */
async function loadReviewDetails(
  tenantId: string,
  projectId: string,
  signal: AbortSignal,
): Promise<void> {
  const path = { tenant_id: tenantId, project_id: projectId };
  await Promise.all(
    taskReviews.value.map(async (review) => {
      if (!review.repository) return;
      const query = {
        pr: review.pr_number,
        repo: review.repository,
        ...(review.host ? { host: review.host } : {}),
        ...(review.host_url ? { host_url: review.host_url } : {}),
      };
      const key = reviewKey(review);
      const rounds = await collectPages(async (cursor) => {
        const res = await publicClient.GET(
          '/v1/tenants/{tenant_id}/projects/{project_id}/reviews',
          {
            params: { path, query: cursor ? { ...query, cursor } : query },
            signal,
          },
        );
        throwOnError(res);
        return { data: res.data!, response: res.response };
      }, signal);
      const findingsRes = await publicClient.GET(
        '/v1/tenants/{tenant_id}/projects/{project_id}/review-findings',
        { params: { path, query }, signal },
      );
      if (signal.aborted) return;
      throwOnError(findingsRes);
      reviewRounds.value = { ...reviewRounds.value, [key]: rounds.flat() };
      reviewFindings.value = { ...reviewFindings.value, [key]: findingsRes.data ?? [] };
    }),
  );
}

const signInHref = computed(() =>
  signInUrl(
    `/${encodeURIComponent(props.data.route.tenant)}/projects/${encodeURIComponent(props.data.route.projectKey)}/tasks/${encodeURIComponent(props.data.route.taskId)}`,
  ),
);

function plainBody(body: string | null | undefined): string {
  if (!body) return '';
  return toPlainText(body, (id) => lookup(mentions.value, id));
}

let controller: AbortController | null = null;
let generation = 0;

function apiBase() {
  return import.meta.env.VITE_API_BASE ?? '/api';
}

function errorMessage(status: number, detail?: string | null): string {
  if (status === 403 && detail === 'account-suspended') return 'このアカウントは停止されています。';
  if (status === 404) return 'このタスクは閲覧できません。';
  if (status === 401) return 'このタスクを見るにはサインインが必要です。';
  if (status === 403) return 'このアカウントでは閲覧できません。';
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
    for (const page of commentsRes) {
      Object.assign(mentions.value, page.mentions ?? {});
    }
    comments.value = commentsRes.flatMap((page) => page.comments);
    throwOnError(activitiesRes);
    activities.value = activitiesRes.data?.activities ?? [];
    throwOnError(relationsRes);
    relations.value = relationsRes.data ?? null;

    if (publicAccess.value.attachments) {
      const attachmentRes = await publicClient.GET(
        '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/attachments',
        { params: { path }, signal },
      );
      if (current !== generation) return;
      throwOnError(attachmentRes);
      attachments.value = attachmentRes.data?.attachments ?? [];
    }
    const forgeRes = await publicClient.GET(
      '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge',
      { params: { path }, signal },
    );
    if (current !== generation) return;
    if (!forgeRes.error) forge.value = forgeRes.data ?? null;
    if (publicAccess.value.reviews) {
      const reviewsRes = await publicClient.GET(
        '/v1/tenants/{tenant_id}/projects/{project_id}/reviews/pull-requests',
        { params: { path: { tenant_id: tenantId, project_id: projectId } }, signal },
      );
      if (current !== generation) return;
      if (!reviewsRes.error) {
        reviews.value = reviewsRes.data ?? [];
        await loadReviewDetails(tenantId, projectId, signal);
      }
    }
  } catch (error) {
    if (current !== generation || signal.aborted) return;
    const caught = error as { response?: Response; error?: { message?: unknown } } | null;
    const status = caught?.response?.status ?? 0;
    const detail = typeof caught?.error?.message === 'string' ? caught.error.message : null;
    loadErrorStatus.value = status;
    loadError.value = errorMessage(status, detail);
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
    mentions.value = {};
    activities.value = [];
    relations.value = null;
    attachments.value = [];
    reviews.value = [];
    reviewRounds.value = {};
    reviewFindings.value = {};
    forge.value = null;
    statusName.value = null;
    loadError.value = null;
    loadErrorStatus.value = null;
    void load();
  },
);

// 最初の取得はマウント後に行う（SSR では走らせず、初期描画の loading も SSR と揃える）
onMounted(() => {
  void load();
});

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
    <div class="flex items-center gap-2">
      <button type="button" class="rounded border px-2 py-1 text-sm" @click="retry">再試行</button>
      <a
        v-if="data.status === 401 || data.unauthenticated"
        class="text-sm underline"
        :href="signInHref"
        >サインイン</a
      >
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
      <a v-if="loadErrorStatus === 401" class="text-sm underline" :href="signInHref">サインイン</a>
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
          <p v-if="thread.is_deleted" class="text-muted-foreground text-sm">削除されたコメント</p>
          <p v-else class="whitespace-pre-wrap">{{ plainBody(thread.body) }}</p>
        </li>
        <li v-for="reply in thread.replies" :key="reply.id" class="ml-4 border-l pl-3">
          <strong>{{ reply.user.name }}</strong>
          <p v-if="reply.is_deleted" class="text-muted-foreground text-sm">削除されたコメント</p>
          <p v-else class="whitespace-pre-wrap">{{ plainBody(reply.body) }}</p>
        </li>
      </ul>
    </section>

    <section v-if="relations" class="flex flex-col gap-2">
      <h2 class="font-medium">関連タスク</h2>
      <ul class="flex flex-col gap-1 text-sm">
        <li v-for="item in relations.subtasks" :key="item.id">{{ item.title }}</li>
        <li v-for="item in relations.blocks" :key="`b-${item.id}`">{{ item.title }}</li>
        <li v-for="item in relations.blocked_by" :key="`bb-${item.id}`">
          {{ item.title }}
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

    <section v-if="publicAccess.reviews && taskReviews.length" class="flex flex-col gap-2">
      <h2 class="font-medium">レビュー</h2>
      <ul class="flex flex-col gap-2 text-sm">
        <li v-for="review in taskReviews" :key="reviewKey(review)">
          <div>
            PR #{{ review.pr_number }}
            {{ review.rounds > 0 ? `R${review.rounds}` : '-' }}
            {{ review.pr_title ?? '' }}
          </div>
          <ul class="ml-4 flex flex-col gap-1 border-l pl-3">
            <li v-for="round in reviewRounds[reviewKey(review)] ?? []" :key="round.id">
              <strong>R{{ round.round }}</strong> {{ round.reviewer.username }}
              <p v-if="round.summary" class="whitespace-pre-wrap">{{ round.summary }}</p>
            </li>
          </ul>
          <ul class="ml-4 flex flex-col gap-1 border-l pl-3">
            <li v-for="finding in reviewFindings[reviewKey(review)] ?? []" :key="finding.id">
              <strong>[{{ finding.severity }} / {{ finding.state }}]</strong>
              {{ finding.title }}
              <p v-if="finding.body" class="whitespace-pre-wrap">{{ finding.body }}</p>
            </li>
          </ul>
        </li>
      </ul>
    </section>

    <section v-if="activities.length" class="flex flex-col gap-2">
      <h2 class="font-medium">活動</h2>
      <ul class="flex flex-col gap-1 text-muted-foreground text-xs wrap-anywhere">
        <li v-for="{ id, at, line } in activityLines" :key="id" data-public-activity>
          <template v-if="line.kind === 'text'">{{ line.text }}</template>
          <template v-else-if="line.kind === 'change'"
            >{{ line.label }}: {{ line.from ? `${line.from.text} → ` : ''
            }}{{ line.to.text }}</template
          >
          <template v-else-if="line.kind === 'membership'"
            >{{ line.label }}を{{ line.added ? '追加' : '解除' }}: {{ line.value.text }}</template
          >
          <template v-else>
            {{ line.label }}
            <a
              v-if="line.url"
              :href="line.url"
              target="_blank"
              rel="noopener noreferrer"
              class="underline"
              >{{ line.text }}</a
            >
            <template v-else>{{ line.text }}</template>
            <template v-if="line.verb">{{ ' ' + line.verb }}</template>
            <template v-if="line.note">{{ ' ' + line.note }}</template>
          </template>
          · <time :datetime="at">{{ timelineDateTime(at) }}</time>
        </li>
      </ul>
    </section>
  </div>
</template>
