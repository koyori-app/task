<script setup lang="ts">
import { Combobox, type ComboboxSection } from '@koyori-app/ui-vue';
import { useQuery } from '@tanstack/vue-query';
import { refDebounced } from '@vueuse/core';
import { Search } from '@lucide/vue';
import { navigate } from 'vike/client/router';
import { computed, ref } from 'vue';

import type { components } from '@/generated/api';
import type { TenantUuid } from '@/lib/api-ids';
import { fetchClient, useProjectsQuery } from '@/lib/api-vue-query';
import { taskDetailHref, taskSeqKey } from '@/lib/task-display';
import { taskSearchLimitError, trimTaskSearchQuery } from '@/lib/task-search';
import { useTenantStore } from '@/stores/tenant';

/**
 * ヘッダーのタスク検索（見た目の試作）。今のテナントのプロジェクトを横断して題を引き、選ぶとそのタスクを開く。
 * タスク一覧のページは、一覧を絞り込む検索欄をヘッダーの同じ場所へ出すので、こちらは隠れる（+Layout.vue）。
 */
// shortcut: テナント横断の検索 API が無いので、プロジェクトごとの検索を並べて呼ぶ。
// 横断の API ができたら 1 回の呼び出しに替える
const PER_PROJECT = 5;
const TASK_SEARCH_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/search' as const;

type Project = components['schemas']['ProjectResponse'];
type Hit = components['schemas']['SearchTaskHit'];

const tenantStore = useTenantStore();
const tenant = computed(() => tenantStore.selectedTenant);
// 一覧から選んだテナントの id（API が返した UUID）
const tenantId = computed(() => (tenant.value?.id as TenantUuid | undefined) ?? null);
const projectsQuery = useProjectsQuery(tenantId);
const projects = computed<Project[]>(() => projectsQuery.data.value ?? []);
const projectIds = computed(() => projects.value.map((project) => project.id));

const text = ref('');
const term = refDebounced(
  computed(() => trimTaskSearchQuery(text.value)),
  200,
);
const limitError = computed(() => taskSearchLimitError(term.value));

// プロジェクトごとの検索を 1 つの問い合わせにまとめる。失敗したプロジェクトは飛ばして引けた分を出し、
// 失敗は一覧の案内で知らせる（黙って 0 件と見せない）
const search = useQuery({
  queryKey: computed(() => ['header-task-search', tenantId.value, projectIds.value, term.value]),
  enabled: computed(
    () => !!tenant.value && term.value.length > 0 && !limitError.value && projects.value.length > 0,
  ),
  // 失敗を含む結果は古いものとして扱い、同じ語を打ち直せばすぐ再検索できるようにする
  staleTime: (query) => (query.state.data?.some((result) => result.failed) ? 0 : 30_000),
  retry: false,
  queryFn: () =>
    Promise.all(
      projects.value.map(async (project) => {
        try {
          const { data, error } = await fetchClient.GET(TASK_SEARCH_PATH, {
            params: {
              path: { tenant_id: tenantId.value ?? '', project_id: project.id },
              query: { q: term.value, limit: PER_PROJECT },
            },
          });
          return { project, hits: error ? [] : ((data?.tasks ?? []) as Hit[]), failed: !!error };
        } catch {
          return { project, hits: [] as Hit[], failed: true };
        }
      }),
    ),
});

const failureNote = computed(() => {
  if (limitError.value) return limitError.value;
  if (!term.value || !projects.value.length) return null;
  const results = search.data.value ?? [];
  if (search.isError.value || (results.length > 0 && results.every((result) => result.failed))) {
    return '検索に失敗しました。もう一度お試しください';
  }
  return results.some((result) => result.failed)
    ? '一部のプロジェクトを検索できませんでした'
    : null;
});
const hasHits = computed(() => (search.data.value ?? []).some((result) => result.hits.length > 0));

/** 候補の value（`プロジェクトの key/連番`）から開く先を引く */
const hrefs = new Map<string, string>();

const options = computed<ComboboxSection[]>(() => {
  hrefs.clear();
  const slug = tenant.value?.display_id;
  if (!slug || !term.value) return [];
  const sections = (search.data.value ?? [])
    .filter(({ hits }) => hits.length > 0)
    .map(({ project, hits }) => ({
      heading: project.name,
      options: hits.map((hit) => {
        const value = `${project.key}/${hit.seq_id}`;
        hrefs.set(value, taskDetailHref(slug, project.key, hit.seq_id));
        return { value, label: hit.title, meta: taskSeqKey(project.key, hit.seq_id) };
      }),
    }));
  if (!sections.length && failureNote.value) {
    return [{ options: [{ value: '', label: failureNote.value, disabled: true }] }];
  }
  return sections;
});

function open(value: string) {
  const href = hrefs.get(value);
  if (!href) return;
  text.value = '';
  void navigate(href);
}
</script>

<template>
  <Combobox
    aria-label="タスクを検索"
    placeholder="タスクを検索..."
    list-label="一致するタスク"
    :value="text"
    :options="options"
    auto-highlight
    :disabled="!tenant"
    :on-value-change="(value: string) => (text = value)"
    :on-select="open"
  >
    <template #prefix><Search class="size-4 shrink-0" /></template>
    <template v-if="failureNote && hasHits" #footer>
      <span class="text-xs text-muted-foreground">{{ failureNote }}</span>
    </template>
  </Combobox>
</template>
