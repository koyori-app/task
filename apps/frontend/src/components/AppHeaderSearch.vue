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
import { useTenantStore } from '@/stores/tenant';

/**
 * ヘッダーのタスク検索（見た目の試作）。今のテナントのプロジェクトを横断して題を引き、選ぶとそのタスクを開く。
 * タスク一覧のページは、一覧を絞り込む検索欄をヘッダーの同じ場所へ出すので、こちらは隠れる（+Layout.vue）。
 */
// shortcut: テナント横断の検索 API が無いので、プロジェクトごとの検索を並べて呼ぶ。数が多いテナントでは
// 先頭の MAX_PROJECTS 件しか引かない。横断の API ができたら 1 回の呼び出しに替える
const MAX_PROJECTS = 8;
const PER_PROJECT = 5;
const TASK_SEARCH_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/search' as const;

type Project = components['schemas']['ProjectResponse'];
type Hit = components['schemas']['SearchTaskHit'];

const tenantStore = useTenantStore();
const tenant = computed(() => tenantStore.selectedTenant);
// 一覧から選んだテナントの id（API が返した UUID）
const tenantId = computed(() => (tenant.value?.id as TenantUuid | undefined) ?? null);
// 一覧から選んだテナントの id（API が返した UUID）
const projectsQuery = useProjectsQuery(tenantId);
const projects = computed<Project[]>(() => (projectsQuery.data.value ?? []).slice(0, MAX_PROJECTS));
const projectIds = computed(() => projects.value.map((project) => project.id));

const text = ref('');
const term = refDebounced(
  computed(() => text.value.trim()),
  200,
);

// プロジェクトごとの検索を 1 つの問い合わせにまとめる。失敗したプロジェクトは飛ばし、引けた分だけ出す
const search = useQuery({
  queryKey: computed(() => ['header-task-search', tenantId.value, projectIds.value, term.value]),
  enabled: computed(() => !!tenant.value && term.value.length > 0 && projects.value.length > 0),
  staleTime: 30_000,
  retry: false,
  queryFn: () =>
    Promise.all(
      projects.value.map(async (project) => {
        const { data } = await fetchClient.GET(TASK_SEARCH_PATH, {
          params: {
            path: { tenant_id: tenantId.value ?? '', project_id: project.id },
            query: { q: term.value, limit: PER_PROJECT },
          },
        });
        return { project, hits: (data?.tasks ?? []) as Hit[] };
      }),
    ),
});

/** 候補の value（`プロジェクトの key/連番`）から開く先を引く */
const hrefs = new Map<string, string>();

const options = computed<ComboboxSection[]>(() => {
  hrefs.clear();
  const slug = tenant.value?.display_id;
  if (!slug || !term.value) return [];
  return (search.data.value ?? [])
    .filter(({ hits }) => hits.length > 0)
    .map(({ project, hits }) => ({
      heading: project.name,
      options: hits.map((hit) => {
        const value = `${project.key}/${hit.seq_id}`;
        hrefs.set(value, taskDetailHref(slug, project.key, hit.seq_id));
        return { value, label: hit.title, meta: taskSeqKey(project.key, hit.seq_id) };
      }),
    }));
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
  </Combobox>
</template>
